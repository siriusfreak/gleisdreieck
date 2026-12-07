//! `McpProvider`: read-only tools `bazel_targets`, `bazel_target_info`, `bazel_owners`, `bazel_rdeps` (v3) and
//! `bazel_query` (docs/DESIGN.md §4.11; 13b; v3: docs/DESIGN-v3-daemon.md §4.9 "MCP tools", §6.6, WP26). `bazel_query` starts Bazel in the project, so it is declared `readOnly = false`: the
//! host hides it in Restricted Mode and checks trust before each call.
//!
//! MCP calls are non-interactive (no `start_run`, no prompts, C4) with a 5 s budget. The first three tools answer
//! from the index of the last sync. `bazel_query` runs `bazel --noblock_for_lock query <expr> --output=<o>` as one
//! blocking `Project::run_process` (the host returns `Err` when the call budget runs out); it refuses while a job of
//! the root runs, and exit 9 (`BazelStatus::LockHeld`, U-23) means another command holds the server lock.
//!
//! Every index read goes through the `IndexQuery` seam, so the JSON shapes are the same in both modes. Daemon mode:
//! `bazel_targets` → `target.search` (paged) + `target.info` for the tags, `bazel_target_info` → `target.info` +
//! `graph.edges`, `bazel_owners` → `file.owners`/`file.executables`, all within one MCP-class budget (≤ 1 s of IPC
//! wait); `bazel_query` → `bazel.query` (run by the daemon: `--noblock_for_lock` on the main output base, `Busy` when
//! the lock is held), polled with ≤ 5 ms reads for ≤ 3 s; `bazel_rdeps {label, depth ≤ 3, limit ≤ 500}` →
//! `graph.edges{Rdeps}` (fallback: reverse edges of the in-IDE index).

use crate::daemon::backend::with_index;
use crate::daemon::client::CallError;
use crate::daemon::conn::meter;
use crate::run;
use crate::run::launch::remote;
use crate::state::Gleisdreieck;
use gd_index::{EdgeKind, IndexQuery, KindFilter, Lookup, PageReq, SearchFilter, TargetBrief, TargetFlags};
use gd_proto::CallClass;
use gd_proto::methods as m;
use openidea_plugin::{Error, Invocation, host};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Default and maximum `limit` of `bazel_targets` / `bazel_rdeps`.
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 500;
/// Largest result text (the host accepts 4 MiB).
const MAX_RESULT_BYTES: usize = 3 << 20;
/// Search pages scanned by `bazel_targets` when a package filter drops hits (bounded work in daemon mode).
const MAX_SEARCH_PAGES: usize = 20;
/// Search page size.
const SEARCH_PAGE: u32 = 200;
/// Most direct dependencies listed by `bazel_target_info`.
const MAX_DEPS: usize = 10_000;
/// IPC wait of `bazel_query` in daemon mode (§4.5 MCP class: ≤ 3 s, polled with ≤ 5 ms reads).
pub const QUERY_WAIT_MS: u32 = 3000;
/// Busy answer (§4.11).
pub const BUSY: &str = "Bazel is busy (a sync or build is running); try again later";
/// Restricted Mode answer of `bazel_query` (§4.11 "requires trust").
pub const UNTRUSTED: &str = "bazel_query runs Bazel in the project, which needs a trusted project (Restricted Mode)";
/// Timeout answer (§4.11).
pub const TIMEOUT: &str = "query did not finish within 5 s; run it in a terminal";
/// The daemon did not answer within the MCP budget.
pub const SLOW: &str = "gleisdreieck-daemon did not answer in time; try again";
/// Not synced / not indexed (§4.11).
pub const NOT_SYNCED: &str = "the project has not been synced yet; run 'Bazel: Sync Project'";

pub fn call(p: &mut Gleisdreieck, tool: &str, arguments: &str, ctx: &Invocation) -> Result<String, Error> {
    let args: Value = if arguments.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(arguments).map_err(|e| Error::Invalid(format!("{tool}: arguments: {e}")))?
    };
    let root = run::ctx_or_only_root(p, ctx).ok_or_else(|| Error::Failed("no Bazel project is open".into()))?;
    let _m = meter::enter("mcp");
    match tool {
        "bazel_targets" => targets(p, &root, &args),
        "bazel_target_info" => target_info(p, &root, &args),
        "bazel_owners" => owners(p, &root, &args),
        "bazel_rdeps" => rdeps(p, &root, &args),
        "bazel_query" => query(p, ctx, &root, &args),
        _ => Err(Error::NotFound(format!("tool {tool}"))),
    }
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn limit_arg(args: &Value) -> usize {
    args.get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_LIMIT, |l| usize::try_from(l).unwrap_or(MAX_LIMIT).clamp(1, MAX_LIMIT))
}

/// Fallback mode: the "not synced" answer of v2.1 for an empty in-IDE index (daemon mode answers from whatever is
/// indexed).
fn check_synced(p: &Gleisdreieck, root: &str, q: &mut dyn IndexQuery) -> Result<(), Error> {
    if remote::is_daemon(p, root) {
        return Ok(());
    }
    let empty = q.search("", &SearchFilter::default(), &PageReq::first(1)).ready().is_none_or(|pg| pg.items.is_empty());
    if empty { Err(Error::Failed(NOT_SYNCED.into())) } else { Ok(()) }
}

/// A seam answer that is not `Ready` as a tool error.
fn not_ready<T>(l: Lookup<T>) -> Result<T, Error> {
    match l {
        Lookup::Ready(v) => Ok(v),
        Lookup::Pending => Err(Error::Failed(SLOW.into())),
        Lookup::Unavailable(why) => Err(Error::Failed(why)),
    }
}

fn kind_name(flags: TargetFlags) -> &'static str {
    if flags.has(TargetFlags::TEST) {
        "test"
    } else if flags.has(TargetFlags::EXECUTABLE) {
        "binary"
    } else {
        "library"
    }
}

/// `bazel_targets {query?, package?, kind?: test|binary|any, limit? ≤ 500}` → `[{label, kind, tags}]`.
fn targets(p: &Gleisdreieck, root: &str, args: &Value) -> Result<String, Error> {
    let limit = limit_arg(args);
    let kind = str_arg(args, "kind").unwrap_or("any");
    let kind = match kind {
        "test" => KindFilter::Test,
        "binary" => KindFilter::Executable,
        "any" => KindFilter::Any,
        other => return Err(Error::Invalid(format!("kind must be test, binary or any (got {other})"))),
    };
    let package = str_arg(args, "package").map(|p| {
        let p = p.strip_prefix("@@//").or_else(|| p.strip_prefix("//")).unwrap_or(p);
        p.trim_end_matches('/').trim_end_matches("/...").to_string()
    });
    let query = str_arg(args, "query").unwrap_or("");
    // Without a query, a package narrows the search itself: `//pkg` is a label prefix of exactly the targets in and
    // below it (plus siblings such as `//pkgx`, dropped below), ranked like the empty query (label order).
    let q = match (query, package.as_deref()) {
        ("", Some(pkg)) if !pkg.is_empty() => format!("//{pkg}"),
        _ => query.to_string(),
    };
    let in_pkg = |t: &TargetBrief| {
        package.as_deref().is_none_or(|pkg| {
            let tp = gd_index::display_label(&t.label);
            let tp = tp.strip_prefix("//").and_then(|l| l.rsplit_once(':')).map(|(pk, _)| pk);
            tp.is_some_and(|tp| tp == pkg || gd_core::paths::is_within(pkg, tp)) || pkg.is_empty()
        })
    };
    with_index(p, root, CallClass::Mcp, |idx| {
        check_synced(p, root, idx)?;
        let filter = SearchFilter { kind, repo: None, in_scope_only: false };
        let mut hits: Vec<TargetBrief> = Vec::new();
        let mut page = PageReq::first(SEARCH_PAGE);
        for _ in 0..MAX_SEARCH_PAGES {
            let pg = not_ready(idx.search(&q, &filter, &page))?;
            hits.extend(pg.items.into_iter().map(|h| h.target).filter(|t| in_pkg(t)));
            match pg.next {
                Some(next) if hits.len() < limit => page = PageReq { cursor: Some(next), limit: SEARCH_PAGE },
                _ => break,
            }
        }
        hits.truncate(limit);
        let out: Vec<Value> = hits
            .into_iter()
            .map(|t| {
                // Tags are not in the search hits: the summary (fallback: in memory; daemon: `target.info`).
                let tags = idx.get(&t.label).ready().flatten().map(|s| s.tags).unwrap_or_default();
                json!({"label": t.label, "kind": t.kind, "tags": tags})
            })
            .collect();
        Ok(Value::Array(out).to_string())
    })
}

/// `bazel_target_info {label}` → the `TargetSummary` JSON plus the BUILD location.
fn target_info(p: &Gleisdreieck, root: &str, args: &Value) -> Result<String, Error> {
    let label = str_arg(args, "label").ok_or_else(|| Error::Invalid("label is required".into()))?;
    let ws = remote::ws_root(p, root);
    with_index(p, root, CallClass::Mcp, |idx| {
        check_synced(p, root, idx)?;
        let t = not_ready(idx.get(&run::norm_label(label)))?
            .ok_or_else(|| Error::NotFound(format!("{label} is not in the last sync (check the spelling or sync)")))?;
        let mut deps: Vec<String> = Vec::new();
        let mut page = PageReq::first(500);
        loop {
            let pg = not_ready(idx.deps_of(&t.label, &page))?;
            deps.extend(pg.items.into_iter().map(|r| r.to));
            match pg.next {
                Some(next) if deps.len() < MAX_DEPS => page = PageReq { cursor: Some(next), limit: 500 },
                _ => break,
            }
        }
        let mut v = serde_json::to_value(&t).map_err(|e| Error::Failed(e.to_string()))?;
        let location =
            t.build_file.as_deref().map(|f| json!({"path": gd_core::paths::join(&ws, f), "line": t.build_line}));
        if let Value::Object(m) = &mut v {
            m.insert("type".into(), json!(kind_name(TargetFlags::of_summary(&t))));
            m.insert("build_location".into(), location.unwrap_or(Value::Null));
            m.insert("direct_deps".into(), json!(deps));
        }
        Ok(v.to_string())
    })
}

/// `bazel_owners {path}` → `{direct: [...], executables: [...]}`.
fn owners(p: &Gleisdreieck, root: &str, args: &Value) -> Result<String, Error> {
    let path = str_arg(args, "path").ok_or_else(|| Error::Invalid("path is required".into()))?;
    let rel = if path.starts_with('/') {
        remote::ws_rel(p, root, path).ok_or_else(|| Error::Invalid(format!("{path} is outside the Bazel workspace")))?
    } else {
        gd_core::paths::normalize(path.trim_start_matches("./"))
    };
    with_index(p, root, CallClass::Mcp, |idx| {
        check_synced(p, root, idx)?;
        let entry = |t: &TargetBrief| json!({"label": t.label, "kind": t.kind, "type": kind_name(t.flags)});
        let direct: Vec<Value> = not_ready(idx.targets_for_file(&rel))?.iter().map(entry).collect();
        let executables: Vec<Value> = not_ready(idx.executables_for_file(&rel))?.iter().map(entry).collect();
        Ok(json!({"path": rel, "direct": direct, "executables": executables}).to_string())
    })
}

fn edge_name(k: EdgeKind) -> &'static str {
    match k {
        EdgeKind::Compile => "deps",
        EdgeKind::Runtime => "runtime_deps",
        EdgeKind::Data => "data",
        EdgeKind::Exports => "exports",
        EdgeKind::Other => "other",
    }
}

/// `bazel_rdeps {label, depth? 1–3, limit? ≤ 500}` → `[{label, depth, kind, via}]`: the targets that depend on
/// `label` directly (`depth` 1) or through `via` (BFS order; `kind` = the attribute of the edge to `via`).
fn rdeps(p: &Gleisdreieck, root: &str, args: &Value) -> Result<String, Error> {
    let label = run::norm_label(str_arg(args, "label").ok_or_else(|| Error::Invalid("label is required".into()))?);
    let depth = args.get("depth").and_then(Value::as_u64).map_or(1, |d| d.clamp(1, 3)) as u8;
    let limit = limit_arg(args);
    let rows: Vec<gd_index::EdgeRow> = if remote::is_daemon(p, root) {
        let c = remote::client(p, root).ok_or_else(|| Error::Failed(CallError::Disconnected.to_string()))?;
        let mut budget = crate::daemon::conn::IpcBudget::of_class(CallClass::Mcp);
        let params = m::GraphEdgesParams {
            label: label.clone(),
            dir: gd_proto::GraphDir::Rdeps,
            kinds: 0,
            depth,
            page: gd_proto::PageReq { cursor: None, limit: u32::try_from(limit).unwrap_or(500) },
        };
        match remote::call::<m::GraphEdges>(&c, &params, &mut budget) {
            Ok(pg) => gd_index::Page::<gd_index::EdgeRow>::from(pg).items,
            Err(e) if crate::daemon::client::is_transient(&e) => return Err(Error::Failed(SLOW.into())),
            Err(CallError::Rpc(r)) if r.code == gd_proto::ErrorCode::NotFound => {
                return Err(Error::NotFound(format!("{label} is not indexed")));
            }
            Err(e) => return Err(Error::Failed(e.to_string())),
        }
    } else {
        local_rdeps(p, root, &label, depth, limit)?
    };
    Ok(Value::Array(rdep_entries(&label, &rows, limit)).to_string())
}

/// The new end of each BFS row (either orientation): `[{label, depth, kind, via}]`, at most `limit`.
pub fn rdep_entries(start: &str, rows: &[gd_index::EdgeRow], limit: usize) -> Vec<Value> {
    let mut known: BTreeSet<String> = BTreeSet::from([start.to_string()]);
    let mut out = Vec::new();
    for r in rows {
        let (new, via) = if known.contains(&r.to) && !known.contains(&r.from) {
            (&r.from, &r.to)
        } else if known.contains(&r.from) && !known.contains(&r.to) {
            (&r.to, &r.from)
        } else {
            continue;
        };
        known.insert(new.clone());
        out.push(json!({"label": new, "depth": r.depth, "kind": edge_name(r.kind), "via": via}));
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Fallback: reverse edges of the in-IDE index (every target's direct deps, through the seam), BFS to `depth`.
fn local_rdeps(
    p: &Gleisdreieck,
    root: &str,
    label: &str,
    depth: u8,
    limit: usize,
) -> Result<Vec<gd_index::EdgeRow>, Error> {
    with_index(p, root, CallClass::Mcp, |idx| {
        check_synced(p, root, idx)?;
        if not_ready(idx.get(label))?.is_none() {
            return Err(Error::NotFound(format!("{label} is not in the last sync (check the spelling or sync)")));
        }
        let all = not_ready(idx.search("", &SearchFilter::default(), &PageReq::first(u32::MAX)))?;
        let mut rev: BTreeMap<String, Vec<(String, EdgeKind)>> = BTreeMap::new();
        for h in all.items {
            let from = h.target.label;
            for e in not_ready(idx.deps_of(&from, &PageReq::first(u32::MAX)))?.items {
                rev.entry(e.to).or_default().push((from.clone(), e.kind));
            }
        }
        let mut rows = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::from([label.to_string()]);
        let mut frontier = vec![label.to_string()];
        for d in 1..=depth {
            let mut next = Vec::new();
            for node in &frontier {
                for (dependent, kind) in rev.get(node).map(Vec::as_slice).unwrap_or(&[]) {
                    if seen.insert(dependent.clone()) {
                        rows.push(gd_index::EdgeRow {
                            from: dependent.clone(),
                            to: node.clone(),
                            depth: d,
                            kind: *kind,
                        });
                        next.push(dependent.clone());
                    }
                }
            }
            if rows.len() >= limit {
                break;
            }
            frontier = next;
        }
        Ok(rows)
    })
}

/// `bazel_query {expression, output?: label|label_kind}` (blocking, ≈ 5 s budget).
fn query(p: &Gleisdreieck, ctx: &Invocation, root: &str, args: &Value) -> Result<String, Error> {
    let expr = str_arg(args, "expression").ok_or_else(|| Error::Invalid("expression is required".into()))?;
    // An argv word starting with '-' would be parsed by Bazel as an option, not as the query expression.
    if expr.starts_with('-') {
        return Err(Error::Invalid(format!("not a query expression: {expr}")));
    }
    let output = str_arg(args, "output").unwrap_or("label_kind");
    if !matches!(output, "label" | "label_kind") {
        return Err(Error::Invalid(format!("output must be label or label_kind (got {output})")));
    }
    // The host gates this tool on trust (declared `readOnly = false`); refuse too when the root is known to be in
    // Restricted Mode, since `run_process` itself has no trust check (U-5).
    if !gd_engine::HostIo::trusted(&crate::hostio::SdkHostIo::default(), root) {
        return Err(Error::Denied(UNTRUSTED.into()));
    }
    let program = run::program_for(p, root).map_err(Error::Denied)?;
    if remote::is_daemon(p, root) {
        return remote_query(p, root, expr, output);
    }
    if p.engine.busy(root) {
        return Err(Error::Failed(BUSY.into()));
    }
    let project = ctx
        .project()
        .or_else(|| host::project_of(root))
        .ok_or_else(|| Error::Failed("no Bazel project is open".into()))?;
    let argv: Vec<String> = ["--noblock_for_lock", "query", expr, &format!("--output={output}"), "--keep_going"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let out = match project.run_process(program, &argv, None) {
        Ok(o) => o,
        Err(Error::Denied(c)) => {
            crate::hostio::note_refusal(root, &Error::Denied(c.clone()));
            return Err(Error::Denied(format!("{c} (Bazel needs the program grant and a trusted project)")));
        }
        Err(Error::Cancelled) => return Err(Error::Failed(TIMEOUT.into())),
        Err(Error::Failed(m)) if m.to_ascii_lowercase().contains("time") => return Err(Error::Failed(TIMEOUT.into())),
        Err(e) => return Err(e),
    };
    let status = gd_bazel_cli::status_of(out.status, gd_bazel_cli::Cmd::Query);
    match status {
        gd_bazel_cli::BazelStatus::LockHeld => Err(Error::Failed(BUSY.into())),
        gd_bazel_cli::BazelStatus::Success | gd_bazel_cli::BazelStatus::QueryPartial => {
            let mut text = out.stdout;
            if text.len() > MAX_RESULT_BYTES {
                let mut cut = MAX_RESULT_BYTES;
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
                text.push_str("\n… (output truncated)\n");
            }
            if status == gd_bazel_cli::BazelStatus::QueryPartial {
                text.push_str(&format!("\n(query finished with errors)\n{}", tail(&out.stderr, 20)));
            }
            Ok(text)
        }
        _ => Err(Error::Failed(format!("bazel query failed (exit {:?}):\n{}", out.status, tail(&out.stderr, 30)))),
    }
}

/// Daemon mode: `bazel.query` (the daemon runs it: P0 on the main output base with `--noblock_for_lock`, or in `qob`
/// when enabled), polled with ≤ 5 ms reads for ≤ 3 s (§4.5 MCP class).
fn remote_query(p: &Gleisdreieck, root: &str, expr: &str, output: &str) -> Result<String, Error> {
    let c = remote::client(p, root).ok_or_else(|| Error::Failed(CallError::Disconnected.to_string()))?;
    let params = m::BazelQueryParams {
        root: root.to_string(),
        expression: expr.to_string(),
        output: if output == "label" { gd_proto::QueryOutput::Label } else { gd_proto::QueryOutput::LabelKind },
        limit: 10_000,
        timeout_ms: QUERY_WAIT_MS - 200,
    };
    let got = c.with(|core| {
        let mut b = crate::daemon::conn::IpcBudget::none();
        let id = core.send::<m::BazelQuery>(&params, crate::daemon::client::Purpose::Wait, &mut b)?;
        let (done, _) = remote::gather(core, &[id], QUERY_WAIT_MS);
        if done.first().copied().unwrap_or(false) {
            core.take::<m::BazelQuery>(id).unwrap_or(Err(CallError::Timeout))
        } else {
            core.abandon(id);
            let _ = core.send::<m::Cancel>(
                &m::CancelParams { ids: vec![id] },
                crate::daemon::client::Purpose::Discard,
                &mut b,
            );
            Err(CallError::Timeout)
        }
    });
    let r = match got {
        Ok(r) => r,
        Err(CallError::Timeout) => return Err(Error::Failed(TIMEOUT.into())),
        Err(CallError::Rpc(e)) => {
            return Err(match e.code {
                gd_proto::ErrorCode::Busy => Error::Failed(BUSY.into()),
                gd_proto::ErrorCode::Deadline | gd_proto::ErrorCode::Cancelled => Error::Failed(TIMEOUT.into()),
                gd_proto::ErrorCode::Untrusted => Error::Denied(UNTRUSTED.into()),
                gd_proto::ErrorCode::Denied => {
                    Error::Denied(format!("{} (Bazel needs the program grant and a trusted project)", e.msg))
                }
                _ => Error::Failed(format!("bazel query failed: {}", e.msg)),
            });
        }
        Err(e) => return Err(Error::Failed(e.to_string())),
    };
    let status = gd_bazel_cli::status_of(Some(r.exit), gd_bazel_cli::Cmd::Query);
    match status {
        gd_bazel_cli::BazelStatus::LockHeld => Err(Error::Failed(BUSY.into())),
        gd_bazel_cli::BazelStatus::Success | gd_bazel_cli::BazelStatus::QueryPartial => {
            let mut text = String::new();
            for l in &r.lines {
                if text.len() + l.len() + 1 > MAX_RESULT_BYTES {
                    text.push_str("… (output truncated)\n");
                    break;
                }
                text.push_str(l);
                text.push('\n');
            }
            if r.truncated && !text.ends_with("truncated)\n") {
                text.push_str("… (output truncated)\n");
            }
            if status == gd_bazel_cli::BazelStatus::QueryPartial {
                text.push_str("\n(query finished with errors)\n");
            }
            Ok(text)
        }
        _ => Err(Error::Failed(format!("bazel query failed (exit {})", r.exit))),
    }
}

/// The last `n` non-empty lines of `s`.
fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines.get(lines.len().saturating_sub(n)..).unwrap_or(&[]).join("\n")
}

#[cfg(test)]
mod tests;
