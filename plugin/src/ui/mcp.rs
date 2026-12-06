//! `McpProvider`: read-only tools `bazel_targets`, `bazel_target_info`, `bazel_owners`, and `bazel_query`
//! (docs/DESIGN.md §4.11; 13b). `bazel_query` starts Bazel in the project, so it is declared `readOnly = false`: the
//! host hides it in Restricted Mode and checks trust before each call.
//!
//! MCP calls are non-interactive (no `start_run`, no prompts, C4) with a 5 s budget. The first three tools answer
//! from the index of the last sync. `bazel_query` runs `bazel --noblock_for_lock query <expr> --output=<o>` as one
//! blocking `Project::run_process` (the host returns `Err` when the call budget runs out); it refuses while a job of
//! the root runs, and exit 9 (`BazelStatus::LockHeld`, U-23) means another command holds the server lock.

use crate::run;
use crate::state::Gleisdreieck;
use gd_index::TargetSummary;
use openidea_plugin::{Error, Invocation, host};
use serde_json::{Value, json};

/// Default and maximum `limit` of `bazel_targets`.
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 500;
/// Largest result text (the host accepts 4 MiB).
const MAX_RESULT_BYTES: usize = 3 << 20;
/// Busy answer (§4.11).
pub const BUSY: &str = "Bazel is busy (a sync or build is running); try again later";
/// Restricted Mode answer of `bazel_query` (§4.11 "requires trust").
pub const UNTRUSTED: &str = "bazel_query runs Bazel in the project, which needs a trusted project (Restricted Mode)";
/// Timeout answer (§4.11).
pub const TIMEOUT: &str = "query did not finish within 5 s; run it in a terminal";

pub fn call(p: &mut Gleisdreieck, tool: &str, arguments: &str, ctx: &Invocation) -> Result<String, Error> {
    let args: Value = if arguments.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(arguments).map_err(|e| Error::Invalid(format!("{tool}: arguments: {e}")))?
    };
    let root = run::ctx_or_only_root(p, ctx).ok_or_else(|| Error::Failed("no Bazel project is open".into()))?;
    match tool {
        "bazel_targets" => targets(p, &root, &args),
        "bazel_target_info" => target_info(p, &root, &args),
        "bazel_owners" => owners(p, &root, &args),
        "bazel_query" => query(p, ctx, &root, &args),
        _ => Err(Error::NotFound(format!("tool {tool}"))),
    }
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn index<'a>(p: &'a Gleisdreieck, root: &str) -> Result<&'a gd_index::TargetIndex, Error> {
    run::index(p, root)
        .filter(|i| !i.targets.is_empty())
        .ok_or_else(|| Error::Failed("the project has not been synced yet; run 'Bazel: Sync Project'".into()))
}

fn kind_name(t: &TargetSummary) -> &'static str {
    if t.is_test {
        "test"
    } else if t.is_executable {
        "binary"
    } else {
        "library"
    }
}

/// `bazel_targets {query?, package?, kind?: test|binary|any, limit? ≤ 500}` → `[{label, kind, tags}]`.
fn targets(p: &Gleisdreieck, root: &str, args: &Value) -> Result<String, Error> {
    let index = index(p, root)?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_LIMIT, |l| usize::try_from(l).unwrap_or(MAX_LIMIT).clamp(1, MAX_LIMIT));
    let kind = str_arg(args, "kind").unwrap_or("any");
    if !matches!(kind, "test" | "binary" | "any") {
        return Err(Error::Invalid(format!("kind must be test, binary or any (got {kind})")));
    }
    let package = str_arg(args, "package").map(|p| {
        let p = p.strip_prefix("@@//").or_else(|| p.strip_prefix("//")).unwrap_or(p);
        p.trim_end_matches('/').trim_end_matches("/...").to_string()
    });
    let query = str_arg(args, "query").unwrap_or("");
    let keep = |t: &TargetSummary| {
        let k = match kind {
            "test" => t.is_test,
            "binary" => t.is_executable,
            _ => true,
        };
        let pk = package.as_deref().is_none_or(|pkg| t.package() == pkg || gd_core::paths::is_within(pkg, t.package()));
        k && pk
    };
    let hits: Vec<Value> = index
        .search(query, usize::MAX)
        .into_iter()
        .filter(|t| keep(t))
        .take(limit)
        .map(|t| json!({"label": t.label, "kind": t.kind, "tags": t.tags}))
        .collect();
    Ok(Value::Array(hits).to_string())
}

/// `bazel_target_info {label}` → the `TargetSummary` JSON plus the BUILD location.
fn target_info(p: &Gleisdreieck, root: &str, args: &Value) -> Result<String, Error> {
    let label = str_arg(args, "label").ok_or_else(|| Error::Invalid("label is required".into()))?;
    let index = index(p, root)?;
    let t = index
        .get(&run::norm_label(label))
        .ok_or_else(|| Error::NotFound(format!("{label} is not in the last sync (check the spelling or sync)")))?;
    let mut v = serde_json::to_value(t).map_err(|e| Error::Failed(e.to_string()))?;
    let location = t.build_file.as_deref().map(|f| {
        json!({
            "path": gd_core::paths::join(&run::workspace_root(p, root), f),
            "line": t.build_line,
        })
    });
    if let Value::Object(m) = &mut v {
        m.insert("type".into(), json!(kind_name(t)));
        m.insert("build_location".into(), location.unwrap_or(Value::Null));
        m.insert("direct_deps".into(), json!(index.deps_of(&t.label)));
    }
    Ok(v.to_string())
}

/// `bazel_owners {path}` → `{direct: [...], executables: [...]}`.
fn owners(p: &Gleisdreieck, root: &str, args: &Value) -> Result<String, Error> {
    let path = str_arg(args, "path").ok_or_else(|| Error::Invalid("path is required".into()))?;
    let rel = if path.starts_with('/') {
        run::ws_rel(p, root, path).ok_or_else(|| Error::Invalid(format!("{path} is outside the Bazel workspace")))?
    } else {
        gd_core::paths::normalize(path.trim_start_matches("./"))
    };
    let index = index(p, root)?;
    let entry = |t: &&TargetSummary| json!({"label": t.label, "kind": t.kind, "type": kind_name(t)});
    let direct: Vec<Value> = index.targets_for_file(&rel).iter().map(entry).collect();
    let executables: Vec<Value> = index.executables_for_file(&rel).iter().map(entry).collect();
    Ok(json!({"path": rel, "direct": direct, "executables": executables}).to_string())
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
    if p.engine.busy(root) {
        return Err(Error::Failed(BUSY.into()));
    }
    let program = run::program_for(p, root).map_err(Error::Denied)?;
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

/// The last `n` non-empty lines of `s`.
fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines.get(lines.len().saturating_sub(n)..).unwrap_or(&[]).join("\n")
}

#[cfg(test)]
mod tests;
