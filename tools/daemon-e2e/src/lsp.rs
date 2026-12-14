//! `daemon-e2e lsp` — drives a running daemon through the v4 language-server steps (docs/DESIGN-v4-lsp.md M-A) on a
//! fixture copy, for `tools/lsp-probe/run.sh`: a full sync, the options check after an rc-file edit, the
//! generated-code check of a file and "Build generated sources", a no-op re-sync. Prints one JSON report on stdout.
//!
//! ```text
//! daemon-e2e lsp --socket S --workspace W --steps STEP[,STEP…] [--timeout-s 900] [--settings JSON]
//!   sync                    root.open, the first full T1, sync.start Full; status.lsp
//!   rc=<file>=<line>        appends <line> to <file> (workspace-relative), sends files.changed, waits for
//!                           stale(options); counts the Bazel commands run meanwhile (`$ bazel …` output lines)
//!   check=<file>            gensrc.check of a root-relative file
//!   build=<label>[+<label>] build.generated, waits for the job
//!   selfcheck[=<file>]  selfcheck.start (active), waits; .bazelbsp/self-check.{md,txt} written with the format
//!                       markers, txt ≤ 20 KB
//!   selfcheck-quick[=<file>]  the same without the active probes
//!   noop                    sync again; lists the language-server and generated files whose mtime changed
//!   go                      model.configure_go (the driver script and GOPACKAGESDRIVER/GOROOT in settings.toml)
//!   expect-stale / expect-fresh   asserts status.lsp.state
//! ```

use crate::rpc::{Session, plugin_root_open};
use gd_proto::methods as m;
use gd_proto::{Event, FileChange};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Usage text.
pub const USAGE: &str = "daemon-e2e lsp --socket S --workspace W --steps sync,rc=user.bazelrc=common --config=x,…";

fn arg<'a>(args: &'a [String], k: &str) -> Option<&'a str> {
    args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn status(s: &mut Session, ws: &str) -> Result<gd_proto::WorkspaceStatus, String> {
    s.call::<m::Status>(&m::RootRef { root: ws.to_string() })
}

fn lsp_json(st: &gd_proto::WorkspaceStatus) -> Value {
    match &st.lsp {
        Some(l) => json!({"state": l.state, "reason": l.reason, "line": l.line, "options_key": l.options_key}),
        None => Value::Null,
    }
}

/// `$ bazel …` lines of the job output seen since event index `from`.
fn bazel_commands(s: &Session, from: usize) -> Vec<String> {
    s.events
        .iter()
        .skip(from)
        .filter_map(|f| match &f.ev {
            Event::Output { text, .. } => Some(text.clone()),
            _ => None,
        })
        .flat_map(|t| t.lines().map(str::to_string).collect::<Vec<_>>())
        .filter_map(|l| l.strip_prefix("[gleisdreieck] $ bazel ").map(str::to_string))
        .collect()
}

/// mtimes of the generated files below `ws` (language-server files, `.bazelbsp/flags`, `.bazelbsp/gensrc/**`).
fn mtimes(ws: &Path) -> BTreeMap<String, SystemTime> {
    let mut out = BTreeMap::new();
    for rel in [".project", ".classpath", ".settings/org.eclipse.jdt.core.prefs", "workspace.json", ".bazelbsp/flags"] {
        if let Ok(t) = std::fs::metadata(ws.join(rel)).and_then(|m| m.modified()) {
            out.insert(rel.to_string(), t);
        }
    }
    fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, SystemTime>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let r = format!("{rel}/{}", e.file_name().to_string_lossy());
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path(), &r, out),
                Ok(_) => {
                    if let Ok(m) = e.metadata().and_then(|m| m.modified()) {
                        out.insert(r, m);
                    }
                }
                Err(_) => {}
            }
        }
    }
    walk(&ws.join(".bazelbsp/gensrc"), ".bazelbsp/gensrc", &mut out);
    out
}

fn full_sync(s: &mut Session, ws: &str, timeout: Duration) -> Result<Value, String> {
    s.drain()?;
    let t = Instant::now();
    let job = s.call::<m::SyncStart>(&m::SyncStartParams {
        root: ws.to_string(),
        mode: gd_proto::SyncMode::Full { build: false },
        interactive: true,
    })?;
    let fin = s.wait_job(job, timeout)?;
    let st = status(s, ws)?;
    Ok(json!({"ok": fin.ok, "outcome": format!("{:?}", fin.outcome), "secs": t.elapsed().as_secs_f64(),
        "lsp": lsp_json(&st)}))
}

/// `daemon-e2e lsp …`.
pub fn lsp(args: &[String]) -> Result<i32, String> {
    let socket = PathBuf::from(arg(args, "--socket").ok_or("--socket is required")?);
    let ws = arg(args, "--workspace").ok_or("--workspace is required")?.to_string();
    let steps = arg(args, "--steps").ok_or("--steps is required")?;
    let timeout = Duration::from_secs(arg(args, "--timeout-s").and_then(|v| v.parse().ok()).unwrap_or(900));
    let mut s = Session::connect(&socket)?;
    let mut open = plugin_root_open(&ws);
    if let Some(extra) = arg(args, "--settings") {
        let mut v = serde_json::to_value(&open.settings).map_err(|e| e.to_string())?;
        let patch: Value = serde_json::from_str(extra).map_err(|e| format!("--settings: {e}"))?;
        if let (Some(o), Some(p)) = (v.as_object_mut(), patch.as_object()) {
            for (k, val) in p {
                o.insert(k.clone(), val.clone());
            }
        }
        open.settings = serde_json::from_value(v).map_err(|e| e.to_string())?;
    }
    let mut report: Vec<Value> = Vec::new();
    let mut ok = true;
    s.call::<m::RootOpenM>(&open)?;
    for step in steps.split(',').map(str::trim).filter(|x| !x.is_empty()) {
        let (name, rest) = step.split_once('=').unwrap_or((step, ""));
        let r = match name {
            "sync" => {
                let t1 = s.wait_t1(&ws, timeout)?;
                let mut v = full_sync(&mut s, &ws, timeout)?;
                v["t1_targets"] = json!(t1.targets);
                ok &= v["ok"] == json!(true);
                v
            }
            "rc" => {
                let (file, line) = rest.split_once('=').ok_or("rc=<file>=<line>")?;
                let path = Path::new(&ws).join(file);
                let mut text = std::fs::read_to_string(&path).unwrap_or_default();
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(line.replace("\\n", "\n").as_str());
                text.push('\n');
                std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
                s.drain()?;
                let from = s.events.len();
                let t = Instant::now();
                s.call::<m::FilesChanged>(&m::FilesChangedParams {
                    root: ws.clone(),
                    changes: vec![FileChange { path: file.to_string(), kind: gd_proto::ChangeKind::Modified }],
                    more: false,
                    reconcile: false,
                })?;
                let mut st = status(&mut s, &ws)?;
                while st.lsp.as_ref().is_none_or(|l| l.state != "stale(options)")
                    && t.elapsed() < Duration::from_secs(180)
                {
                    std::thread::sleep(Duration::from_millis(300));
                    s.poll()?;
                    st = status(&mut s, &ws)?;
                }
                // Let any further command show up.
                std::thread::sleep(Duration::from_secs(2));
                s.poll()?;
                let cmds = bazel_commands(&s, from);
                let stale = st.lsp.as_ref().is_some_and(|l| l.state == "stale(options)");
                ok &= stale && cmds.len() == 1;
                json!({"stale": stale, "secs": t.elapsed().as_secs_f64(), "bazel_commands": cmds,
                    "sync_status": format!("{:?}", st.sync), "lsp": lsp_json(&st)})
            }
            "check" => {
                let labels =
                    s.call::<m::GensrcCheck>(&m::RootPathParams { root: ws.clone(), path: rest.to_string() })?;
                json!({"file": rest, "missing": labels})
            }
            "build" => {
                let labels: Vec<String> = rest.split('+').filter(|l| !l.is_empty()).map(str::to_string).collect();
                s.drain()?;
                let from = s.events.len();
                let job = s.call::<m::BuildGenerated>(&m::LabelsRootParams { root: ws.clone(), labels })?;
                let fin = s.wait_job(job, timeout)?;
                ok &= fin.ok;
                let st = status(&mut s, &ws)?;
                json!({"ok": fin.ok, "outcome": format!("{:?}", fin.outcome), "bazel_commands": bazel_commands(&s, from),
                    "lsp": lsp_json(&st)})
            }
            "noop" => {
                let before = mtimes(Path::new(&ws));
                std::thread::sleep(Duration::from_millis(1100));
                let v = full_sync(&mut s, &ws, timeout)?;
                let after = mtimes(Path::new(&ws));
                let changed: Vec<&String> =
                    after.iter().filter(|(k, t)| before.get(*k) != Some(*t)).map(|(k, _)| k).collect();
                let removed: Vec<&String> = before.keys().filter(|k| !after.contains_key(*k)).collect();
                ok &= changed.is_empty() && removed.is_empty();
                json!({"sync": v, "files": after.len(), "rewritten": changed, "removed": removed})
            }
            "selfcheck" | "selfcheck-quick" => {
                // selfcheck[=<root-relative file>]: selfcheck.start, wait for the job, report the summary line and
                // the failed checks of .bazelbsp/self-check.md; the report must exist and stay under 20 KB.
                let file = (!rest.is_empty()).then(|| rest.to_string());
                let params = m::SelfCheckParams {
                    root: ws.clone(),
                    file,
                    active: name == "selfcheck",
                    plugin_version: "daemon-e2e".into(),
                    ..Default::default()
                };
                let job = s.call::<m::SelfCheckStart>(&params)?;
                let fin = s.wait_job(job, timeout)?;
                let md = std::fs::read_to_string(Path::new(&ws).join(".bazelbsp/self-check.md")).unwrap_or_default();
                let txt = std::fs::read_to_string(Path::new(&ws).join(".bazelbsp/self-check.txt")).unwrap_or_default();
                let summary = md.lines().find(|l| l.contains(" passed, ")).unwrap_or("").to_string();
                let failed: Vec<&str> = md.lines().filter(|l| l.starts_with("## FAIL")).collect();
                let marked = m::self_check_report_is_current(&txt, m::SELF_CHECK_TXT_MARKER)
                    && m::self_check_report_is_current(&md, m::SELF_CHECK_MD_MARKER);
                ok &= fin.ok && !md.is_empty() && txt.len() <= 20 * 1024 && marked;
                json!({"summary": summary, "failed": failed, "txt_bytes": txt.len(), "format_marker": marked})
            }
            "go" => {
                let rep = s.call::<m::ModelConfigureGo>(&m::RootRef { root: ws.clone() })?;
                json!({"written": rep.written, "unchanged": rep.unchanged})
            }
            "expect-stale" | "expect-fresh" => {
                let st = status(&mut s, &ws)?;
                let want = if name == "expect-stale" { "stale(options)" } else { "fresh" };
                let got = st.lsp.as_ref().map(|l| l.state.clone()).unwrap_or_default();
                ok &= got == want;
                json!({"want": want, "got": got})
            }
            other => return Err(format!("unknown step {other}")),
        };
        eprintln!("daemon-e2e lsp: {step}: {r}");
        report.push(json!({"step": step, "result": r}));
    }
    println!("{}", json!({"ok": ok, "steps": report}));
    Ok(if ok { 0 } else { 1 })
}
