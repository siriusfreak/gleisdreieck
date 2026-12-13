//! "Bazel: Run Self-Check" (`selfcheck.start`): active checks of a root's language-server setup, run with what is
//! installed (the daemon, the generated files, the IDE's language servers), each PASS/FAIL/SKIP/INFO with its time,
//! the reason and a fix hint.
//!
//! 1. Environment: versions, grants and the servers the plugin sees running (from the plugin).
//! 2. Sync and model files: the language-server state, each generated file (size, counts) and which of them cover
//!    the checked file (a `.classpath` source folder, a `workspace.json` content root, a `java-analyzer.toml`
//!    module, the Go package list), plus its owning Bazel targets.
//! 3. Go: the `gopackagesdriver` shim gopls finds, then `.bazelbsp/gopackagesdriver.sh` run exactly as gopls runs
//!    it (`./... builtin` in the root, `file=<the .go file>`): exit, stdout size, packages, the error.
//! 4. Java/Kotlin: java-analyzer and kotlin-lsp from the IDE's tools directory (or PATH), started headless on the
//!    root (kotlin-lsp with its own `--system-path`), the checked file opened: error count, a definition of the
//!    first non-JDK import, import problems the server reported.
//! 5. The plugin's nudge results.
//!
//! Output: `.bazelbsp/self-check.md` (local, with names) and `.bazelbsp/self-check.txt` (to paste into a bug report:
//! ≤ 20 KB, no source text, no environment values, paths/labels/symbols hashed unless `reveal`).

use super::{Ctx, action};
use crate::lanes::Audience;
use gd_model_writers::{go, java_analyzer, kotlin_lsp};
use gd_proto::methods::SelfCheckParams;
use gd_proto::{JobKind, Level, Priority};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Report files (root-relative).
pub const REPORT_MD: &str = ".bazelbsp/self-check.md";
/// The redacted text to copy.
pub const REPORT_TXT: &str = ".bazelbsp/self-check.txt";
/// Upper bound of the copied text.
pub const MAX_TXT: usize = 20 * 1024;

/// A check's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Works.
    Pass,
    /// Broken: see the hint.
    Fail,
    /// Not checked (not applicable, or a prerequisite is missing).
    Skip,
    /// Facts only.
    Info,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Fail => "FAIL",
            Status::Skip => "SKIP",
            Status::Info => "INFO",
        }
    }
}

/// One check.
#[derive(Debug, Clone)]
pub struct Check {
    /// Title.
    pub title: String,
    /// Outcome.
    pub status: Status,
    /// Time taken.
    pub ms: u128,
    /// Facts (with real names; redacted for the text report).
    pub detail: Vec<String>,
    /// What to do when it failed.
    pub hint: String,
}

struct Run {
    checks: Vec<Check>,
}

impl Run {
    fn add(&mut self, title: &str, t0: Instant, status: Status, detail: Vec<String>, hint: &str) {
        self.checks.push(Check {
            title: title.to_string(),
            status,
            ms: t0.elapsed().as_millis(),
            detail,
            hint: hint.to_string(),
        });
    }
}

/// Starts the self-check as a job; the result is the report files and one notification.
pub fn start(ctx: &std::sync::Arc<Ctx>, p: SelfCheckParams) -> Result<u64, String> {
    let (job, _cancel) = ctx.jobs.add(
        JobKind::Command,
        "Bazel self-check",
        Priority::P0Interactive,
        &p.root,
        0,
        super::jobs::Owner::Native,
    );
    ctx.job_started(job, JobKind::Command, "Bazel self-check", Audience::Root(p.root.clone()), 0);
    let c = ctx.clone();
    std::thread::Builder::new()
        .name("gd-selfcheck".into())
        .spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&c, &p)));
            c.job_finished(
                job,
                JobKind::Command,
                res.is_ok(),
                if res.is_ok() {
                    gd_proto::Outcome::Complete
                } else {
                    gd_proto::Outcome::Failed { msg: "the self-check panicked".into() }
                },
                Audience::Root(p.root.clone()),
            );
            let (pass, fail) = res.unwrap_or((0, 1));
            c.notify(
                Audience::Root(p.root.clone()),
                if fail > 0 { Level::Warning } else { Level::Info },
                "Bazel self-check finished",
                &format!(
                    "{pass} passed, {fail} failed. \"Open report\" shows the details; \"Copy report\" copies a short \
                     version without source code{} for a bug report.",
                    if p.reveal { "" } else { " or names (paths and labels are hashed)" }
                ),
                vec![action("Open report", "self-check-open"), action("Copy report", "self-check-copy")],
                Some("self-check"),
            );
        })
        .map_err(|e| e.to_string())?;
    Ok(job)
}

/// Runs every check and writes the reports; returns (passed, failed).
pub fn run(ctx: &Ctx, p: &SelfCheckParams) -> (usize, usize) {
    let root = p.root.trim_end_matches('/').to_string();
    let mut r = Run { checks: Vec::new() };
    environment(ctx, p, &mut r);
    let file = p.file.as_deref().map(|f| f.trim_start_matches('/').to_string()).filter(|f| !f.is_empty());
    model_files(ctx, &root, &mut r);
    if let Some(f) = &file {
        coverage(ctx, &root, f, &mut r);
    }
    go_checks(ctx, &root, file.as_deref(), p.active, &mut r);
    if p.active {
        jvm_servers(&root, file.as_deref(), &mut r);
    }
    let t0 = Instant::now();
    if p.nudges.is_empty() {
        r.add("Language-server nudges", t0, Status::Skip, vec!["none sent in this session".into()], "");
    } else {
        r.add("Language-server nudges", t0, Status::Info, p.nudges.clone(), "");
    }
    let md = render(&r.checks, p, &root, true);
    let txt = render(&r.checks, p, &root, p.reveal);
    let txt = if txt.len() > MAX_TXT {
        let mut cut = MAX_TXT - 64;
        while !txt.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}\n… (truncated to {} KB)\n", txt.get(..cut).unwrap_or_default(), MAX_TXT / 1024)
    } else {
        txt
    };
    let _ = super::model::write_rel(Path::new(&root), REPORT_MD, &md);
    let _ = super::model::write_rel(Path::new(&root), REPORT_TXT, &txt);
    let pass = r.checks.iter().filter(|c| c.status == Status::Pass).count();
    let fail = r.checks.iter().filter(|c| c.status == Status::Fail).count();
    (pass, fail)
}

fn environment(ctx: &Ctx, p: &SelfCheckParams, r: &mut Run) {
    let t0 = Instant::now();
    let mut d = vec![
        format!(
            "plugin {} | daemon {} (build {}) | host API {}",
            p.plugin_version,
            crate::config::VERSION,
            crate::config::BUILD_ID,
            p.host
        ),
        format!("os {} {}", std::env::consts::OS, std::env::consts::ARCH),
        format!("bazel program {}", ctx.cfg.program.display()),
    ];
    if let Some(c) = ctx.meta(&p.root).config.as_ref() {
        d.push(format!("bazel release {}", c.bazel_release.as_deref().unwrap_or("?")));
    }
    if !p.grants.is_empty() {
        d.push(format!("grants: {}", p.grants.join(" ")));
    }
    if !p.servers.is_empty() {
        d.push(format!("servers: {}", p.servers.join(", ")));
    }
    let missing: Vec<&String> = p.grants.iter().filter(|g| g.starts_with('!')).collect();
    let hint = if missing.is_empty() {
        String::new()
    } else {
        "Settings › Plugins › Bazel (gleisdreieck): grant what is marked with ! to let the plugin reload and check \
         those servers"
            .to_string()
    };
    r.add("Environment", t0, Status::Info, d, &hint);
}

fn file_info(root: &str, rel: &str) -> Option<(u64, u64)> {
    let m = std::fs::metadata(Path::new(root).join(rel)).ok()?;
    let age = m.modified().ok().and_then(|t| t.elapsed().ok()).map_or(0, |d| d.as_secs());
    Some((m.len(), age))
}

fn read(root: &str, rel: &str) -> Option<String> {
    std::fs::read_to_string(Path::new(root).join(rel)).ok()
}

fn ago(s: u64) -> String {
    match s {
        0..=119 => format!("{s} s ago"),
        120..=7199 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3600),
    }
}

/// `.classpath` source folders.
fn classpath_srcs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in text.split("<classpathentry").skip(1) {
        if part.contains("kind=\"src\"")
            && let Some(p) = attr(part, "path")
        {
            out.push(p);
        }
    }
    out
}

fn attr(s: &str, name: &str) -> Option<String> {
    let k = format!("{name}=\"");
    let i = s.find(&k)? + k.len();
    let j = s.get(i..)?.find('"')? + i;
    Some(s.get(i..j)?.replace("&amp;", "&").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">"))
}

/// workspace.json: (module name, content root paths, source root paths, libraries count) per module.
fn ws_modules(v: &Value) -> Vec<(String, Vec<String>, usize)> {
    let mut out = Vec::new();
    for m in v.get("modules").and_then(Value::as_array).into_iter().flatten() {
        let name = m.get("name").and_then(Value::as_str).unwrap_or("").to_string();
        let mut roots = Vec::new();
        for c in m.get("contentRoots").and_then(Value::as_array).into_iter().flatten() {
            if let Some(p) = c.get("path").and_then(Value::as_str) {
                roots.push(p.trim_start_matches(kotlin_lsp::WORKSPACE_MACRO).trim_start_matches('/').to_string());
            }
        }
        let deps = m.get("dependencies").and_then(Value::as_array).map_or(0, Vec::len);
        out.push((name, roots, deps));
    }
    out
}

fn within(dir: &str, file: &str) -> bool {
    let d = dir.trim_matches('/');
    d.is_empty() || d == "." || file == d || file.starts_with(&format!("{d}/"))
}

fn model_files(ctx: &Ctx, root: &str, r: &mut Run) {
    let t0 = Instant::now();
    let meta = ctx.meta(root);
    let mut d = vec![meta.lsp.status_line()];
    for c in &meta.lsp.channels {
        if !c.reason.is_empty() || c.state != gd_sync::config::ChannelState::Fresh {
            d.push(format!("  {} [{}] {}", c.file, c.state.label(), c.reason));
        }
    }
    let status = if meta.lsp.generation == 0 { Status::Fail } else { Status::Info };
    r.add(
        "Last sync",
        t0,
        status,
        d,
        if status == Status::Fail {
            "Run Bazel: Sync Project; the language-server files are written by a sync"
        } else {
            ""
        },
    );
    let t0 = Instant::now();
    let mut d = Vec::new();
    let mut missing_java = false;
    let has_java = read(root, ".classpath").is_some() || read(root, kotlin_lsp::WORKSPACE_JSON).is_some();
    for rel in [
        ".classpath",
        kotlin_lsp::WORKSPACE_JSON,
        java_analyzer::FILE,
        "pyrightconfig.json",
        gd_sync::config::FLAGS_REL,
        go::DRIVER_REL,
        go::PACKAGES_REL,
    ] {
        let Some((size, age)) = file_info(root, rel) else {
            if rel == java_analyzer::FILE && has_java {
                missing_java = true;
            }
            continue;
        };
        let text = read(root, rel).unwrap_or_default();
        let counts = match rel {
            ".classpath" => format!(
                "{} source folders, {} libraries",
                classpath_srcs(&text).len(),
                text.matches("kind=\"lib\"").count()
            ),
            r if r == kotlin_lsp::WORKSPACE_JSON => match serde_json::from_str::<Value>(&text) {
                Ok(v) => format!(
                    "{} modules, {} libraries, {} content roots",
                    v.get("modules").and_then(Value::as_array).map_or(0, Vec::len),
                    v.get("libraries").and_then(Value::as_array).map_or(0, Vec::len),
                    ws_modules(&v).iter().map(|m| m.1.len()).sum::<usize>()
                ),
                Err(e) => format!("NOT VALID JSON: {e}"),
            },
            r if r == java_analyzer::FILE => {
                let (m, s, j) = java_analyzer::summary(&text);
                if java_analyzer::looks_generated(&text) {
                    format!("{m} modules (classpath worlds), {s} source roots, {j} jars")
                } else {
                    "the user's own file (not ours)".to_string()
                }
            }
            r if r == go::PACKAGES_REL => format!("{} Go packages", text.lines().filter(|l| !l.is_empty()).count()),
            r if r == gd_sync::config::FLAGS_REL => format!("{} flags", text.lines().filter(|l| !l.is_empty()).count()),
            _ => String::new(),
        };
        d.push(format!("{rel}: {size} bytes, written {}; {counts}", ago(age)));
    }
    for f in gd_model_writers::COMPETING_ROOT_FILES {
        if Path::new(root).join(f).exists() {
            d.push(format!("competing build file at the root: {f}"));
        }
    }
    let status = if d.is_empty() || missing_java { Status::Fail } else { Status::Pass };
    let hint = if missing_java {
        "java-analyzer.toml is missing although the project has Java: sync again with this daemon version"
    } else if d.is_empty() {
        "No language-server files: grant 'project.write' and sync"
    } else {
        ""
    };
    r.add("Model files", t0, status, d, hint);
}

fn coverage(ctx: &Ctx, root: &str, file: &str, r: &mut Run) {
    let t0 = Instant::now();
    let mut d = vec![format!("file {file}")];
    let mut covered_any = false;
    let mut problems = Vec::new();
    let ext = file.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    // Owning targets.
    if let Some(snap) = ctx.index.snapshot() {
        let consent = ctx.consent(root);
        let ws_rel = consent.map(|c| c.workspace_rel.clone()).unwrap_or_default();
        let t = gd_store::CancelToken::new();
        let owners: Vec<String> = snap
            .owners(&format!("{ws_rel}{file}"), &t)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|id| snap.label(id))
            .map(|l| gd_index::display_label(&l))
            .take(5)
            .collect();
        if owners.is_empty() {
            problems.push("no Bazel target has this file in its srcs (add it to a BUILD target)".to_string());
        } else {
            d.push(format!("owning targets: {}", owners.join(", ")));
        }
    }
    if matches!(ext, "java" | "kt") {
        if let Some(cp) = read(root, ".classpath") {
            let hits: Vec<String> = classpath_srcs(&cp).into_iter().filter(|s| within(s, file)).collect();
            if hits.is_empty() {
                d.push(".classpath: no source folder contains it".into());
            } else {
                covered_any = true;
                d.push(format!(".classpath source folder: {}", hits.join(", ")));
            }
        }
        if let Some(v) = read(root, kotlin_lsp::WORKSPACE_JSON).and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            let hits: Vec<String> = ws_modules(&v)
                .into_iter()
                .filter(|(_, roots, _)| roots.iter().any(|c| within(c, file)))
                .map(|(n, _, deps)| format!("{n} ({deps} dependencies)"))
                .collect();
            if hits.is_empty() {
                d.push("workspace.json: no module content root contains it".into());
                if ext == "kt" {
                    problems.push("kotlin-lsp has no module for this file: it gets no resolution".into());
                }
            } else {
                covered_any = true;
                d.push(format!("workspace.json module: {}", hits.join(", ")));
            }
        }
        if ext == "kt" {
            let exists = |rel: &str| Path::new(root).join(rel).is_file();
            match kotlin_lsp::kotlin_lsp_root(file, &exists) {
                (dir, Some(marker)) if !dir.is_empty() => problems.push(format!(
                    "OpenIDEA starts kotlin-lsp for this file in {dir} (because of {dir}/{marker}): there it imports \
                     that build, not workspace.json"
                )),
                (_, Some(marker)) => problems.push(format!(
                    "the project root has {marker}: kotlin-lsp imports that build and its JSON importer steps aside"
                )),
                _ => d.push("kotlin-lsp root: the project root (reads workspace.json)".into()),
            }
        }
        if ext == "java"
            && let Some(t) = read(root, java_analyzer::FILE)
            && let Ok(doc) = t.parse::<toml_edit::DocumentMut>()
        {
            let mut hits = Vec::new();
            for m in doc.get("module").and_then(|x| x.as_array_of_tables()).into_iter().flat_map(|a| a.iter()) {
                let srcs = ["sources", "test_sources"]
                    .iter()
                    .filter_map(|k| m.get(k).and_then(|x| x.as_array()))
                    .flat_map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)))
                    .collect::<Vec<_>>();
                if srcs.iter().any(|s| within(s, file)) {
                    hits.push(m.get("name").and_then(|x| x.as_str()).unwrap_or("?").to_string());
                }
            }
            if hits.is_empty() {
                d.push("java-analyzer.toml: no module source root contains it".into());
                problems.push("java-analyzer has no module for this file".into());
            } else {
                covered_any = true;
                d.push(format!("java-analyzer.toml module: {}", hits.join(", ")));
            }
        }
        if !covered_any {
            problems.push("no language-server model covers this file".into());
        }
    } else if ext == "go" {
        let dir = gd_core::paths::parent(file).unwrap_or_default().to_string();
        match read(root, go::PACKAGES_REL) {
            Some(t) if t.lines().any(|l| l == dir) => d.push(format!("{}: lists {dir}", go::PACKAGES_REL)),
            Some(_) => problems.push(format!("{} does not list {dir}: its package is not synced", go::PACKAGES_REL)),
            None => problems.push(format!("{} is missing (sync with this daemon version)", go::PACKAGES_REL)),
        }
    }
    let status = if problems.is_empty() { Status::Pass } else { Status::Fail };
    d.extend(problems.iter().map(|p| format!("problem: {p}")));
    r.add(
        "Coverage of the checked file",
        t0,
        status,
        d,
        if status == Status::Fail {
            "Add the file's directory to the project view (directories:) and sync, or give it a Bazel target"
        } else {
            ""
        },
    );
}

/// The Go load mode gopls asks for (name, files, compiled files, imports, deps, sizes, module, embed files).
const GOPLS_MODE: u32 = 1 | 2 | 4 | 8 | 16 | 512 | 2048 | 4096;

fn run_driver(root: &str, args: &[&str], timeout: Duration) -> (Option<i32>, usize, usize, String, u128) {
    let t0 = Instant::now();
    let script = Path::new(root).join(go::DRIVER_REL);
    let mut cmd = std::process::Command::new(&script);
    cmd.args(args)
        .current_dir(root)
        .env("PWD", root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let Ok(mut child) = cmd.spawn() else { return (None, 0, 0, "cannot start the driver script".into(), 0) };
    if let Some(mut i) = child.stdin.take() {
        use std::io::Write;
        let _ = i.write_all(json!({"mode": GOPLS_MODE, "tests": true}).to_string().as_bytes());
    }
    let out = child.stdout.take();
    let err = child.stderr.take();
    let (otx, orx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut o = Vec::new();
        let mut e = Vec::new();
        if let Some(mut s) = out {
            let _ = s.read_to_end(&mut o);
        }
        if let Some(mut s) = err {
            let _ = s.read_to_end(&mut e);
        }
        let _ = otx.send((o, e));
    });
    let (o, e) = match orx.recv_timeout(timeout) {
        Ok(x) => x,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return (None, 0, 0, format!("timed out after {} s", timeout.as_secs()), t0.elapsed().as_millis());
        }
    };
    let code = child.wait().ok().and_then(|s| s.code());
    let pkgs = serde_json::from_slice::<Value>(&o)
        .ok()
        .and_then(|v| v.get("Packages").and_then(Value::as_array).map(Vec::len))
        .unwrap_or(0);
    let stderr = String::from_utf8_lossy(&e);
    let tail: Vec<&str> = stderr.lines().rev().take(3).collect();
    let tail = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
    (code, o.len(), pkgs, tail, t0.elapsed().as_millis())
}

fn go_checks(ctx: &Ctx, root: &str, file: Option<&str>, active: bool, r: &mut Run) {
    let script = Path::new(root).join(go::DRIVER_REL);
    if !script.exists() {
        let t0 = Instant::now();
        r.add(
            "Go packages driver",
            t0,
            Status::Skip,
            vec!["no .bazelbsp/gopackagesdriver.sh (no Go in the last sync)".into()],
            "",
        );
        return;
    }
    // The shim gopls finds.
    let t0 = Instant::now();
    let settings = read(root, ".openidea/settings.toml");
    let configured = go::configured_driver(settings.as_deref());
    let (status, d, hint) = match (&configured, &ctx.cfg.go_shim) {
        (Some(v), _) => (Status::Pass, vec![format!("GOPACKAGESDRIVER = {v} (.openidea/settings.toml)")], ""),
        (None, Some((dirs, _))) => match crate::go_shim::find(dirs) {
            Some(p) if std::fs::read_to_string(&p).is_ok_and(|t| go::is_our_shim(&t)) => {
                (Status::Pass, vec![format!("gopls finds the gleisdreieck shim: {}", p.display())], "")
            }
            Some(p) => (
                Status::Fail,
                vec![format!("another gopackagesdriver comes first: {}", p.display())],
                "Remove or rename that program, or let the sync set GOPACKAGESDRIVER (then reopen the project once)",
            ),
            None => (
                Status::Fail,
                vec!["no gopackagesdriver on the language servers' PATH".into()],
                "Run `gleisdreieck-daemon install-gopackagesdriver`, then restart gopls (or reopen the project)",
            ),
        },
        (None, None) => (Status::Skip, vec!["not checked".into()], ""),
    };
    r.add("Go: gopls finds the packages driver", t0, status, d, hint);
    // The last run gopls made.
    let t0 = Instant::now();
    match read(root, go::STATE_REL).as_deref().and_then(go::DriverState::parse) {
        Some(s) => {
            let mut d = vec![format!(
                "last request '{}' {}: exit {:?}, {}",
                s.args,
                ago(std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |n| n.as_secs())
                    .saturating_sub(s.start)),
                s.exit,
                s.duration().map_or("still running or killed".into(), |x| format!("{x} s"))
            )];
            if !s.error.is_empty() {
                d.push(format!("error: {}", s.error));
            }
            r.add(
                "Go: last driver run by gopls",
                t0,
                if s.failed() { Status::Fail } else { Status::Pass },
                d,
                if s.failed() { "See .bazelbsp/gopackagesdriver.log; the error above is what gopls shows" } else { "" },
            );
        }
        None => r.add(
            "Go: last driver run by gopls",
            t0,
            Status::Info,
            vec!["gopls has not run the driver (no Go file opened yet, or gopls started without it)".into()],
            "If a Go file is open and imports are red: restart gopls (status bar) or reopen the project once",
        ),
    }
    if !active {
        return;
    }
    let mut runs: Vec<(String, Vec<String>)> = vec![("./... builtin".into(), vec!["./...".into(), "builtin".into()])];
    if let Some(f) = file.filter(|f| f.ends_with(".go")) {
        runs.push((format!("file={f}"), vec![format!("file={root}/{f}")]));
    }
    for (title, args) in runs {
        let t0 = Instant::now();
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let (code, bytes, pkgs, tail, ms) = run_driver(root, &a, Duration::from_secs(600));
        let ok = code == Some(0) && bytes > 0;
        let code_s = code.map_or_else(|| "signal".to_string(), |c| c.to_string());
        let mut d = vec![format!("exit {code_s}, {bytes} bytes, {pkgs} packages, {} s", ms / 1000)];
        if !ok && !tail.is_empty() {
            d.push(format!("stderr: {tail}"));
        }
        r.add(
            &format!("Go: driver run like gopls ({title})"),
            t0,
            if ok { Status::Pass } else { Status::Fail },
            d,
            if ok {
                ""
            } else {
                "The stderr line is the driver's own error; .bazelbsp/gopackagesdriver.log has the Bazel output"
            },
        );
    }
}

/// Where the IDE installs language servers (`<data>/ai.l0ng.openidea/tools`).
fn tools_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("GD_SELFCHECK_TOOLS") {
        v.push(PathBuf::from(d));
    }
    if let Some(d) = std::env::var_os("OPENIDEA_DATA_DIR") {
        v.push(Path::new(&d).join("ai.l0ng.openidea/tools"));
    }
    if let Some(h) = std::env::var_os("HOME") {
        let h = PathBuf::from(h);
        v.push(h.join("Library/Application Support/ai.l0ng.openidea/tools"));
        let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| h.join(".local/share"));
        v.push(xdg.join("ai.l0ng.openidea/tools"));
    }
    v
}

fn find_tool(candidates: &[&str]) -> Option<PathBuf> {
    for t in tools_dirs() {
        for c in candidates {
            if let Some((dir, rest)) = c.split_once("/*/") {
                // One version directory level (`kotlin-lsp/*/bin/intellij-server`).
                if let Ok(rd) = std::fs::read_dir(t.join(dir)) {
                    let mut subs: Vec<PathBuf> =
                        rd.flatten().map(|e| e.path().join(rest)).filter(|p| p.is_file()).collect();
                    subs.sort();
                    if let Some(p) = subs.pop() {
                        return Some(p);
                    }
                }
            } else if t.join(c).is_file() {
                return Some(t.join(c));
            }
        }
    }
    let name = candidates.first().map(|c| gd_core::paths::file_name(c).to_string()).unwrap_or_default();
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|d| d.join(&name)).find(|p| p.is_file()))
        .unwrap_or_default()
}

/// The position of the first use of the first non-JDK import's simple name (0-based line, character), and the name.
fn probe_position(text: &str, kotlin: bool) -> Option<(u32, u32, String)> {
    let mut name = None;
    let mut after = 0usize;
    for (i, l) in text.lines().enumerate() {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix("import ") {
            let q = rest.trim_end_matches(';').trim();
            let q = q.split(" as ").next().unwrap_or(q).trim();
            if q.starts_with("java.")
                || q.starts_with("javax.")
                || q.starts_with("kotlin.")
                || q.ends_with('*')
                || q.starts_with("static ")
            {
                continue;
            }
            if name.is_none() {
                // `import a.B as C` (Kotlin): the code uses the alias.
                let alias = rest.trim_end_matches(';').split(" as ").nth(1).map(|a| a.trim().to_string());
                name = alias.or_else(|| q.rsplit('.').next().map(str::to_string));
            }
            after = i + 1;
        }
    }
    let name = name?;
    let _ = kotlin;
    for (i, l) in text.lines().enumerate().skip(after) {
        let mut from = 0;
        while let Some(at) = l.get(from..).and_then(|s| s.find(&name)).map(|x| x + from) {
            let before = l.get(..at).and_then(|x| x.chars().last());
            let next = l.get(at + name.len()..).and_then(|x| x.chars().next());
            let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
            if !word(before) && !word(next) {
                let ch = l.get(..at).map_or(0, |x| x.encode_utf16().count()) as u32 + 1;
                return Some((i as u32, ch, name));
            }
            from = at + name.len();
        }
    }
    None
}

fn classify(uri: &str, root: &str) -> String {
    match super::lsp_client::uri_path(uri) {
        Some(p) if p.starts_with(&format!("{root}/.bazelbsp/gensrc/")) => "generated sources (.bazelbsp/gensrc)".into(),
        Some(p) if p.starts_with(&format!("{root}/")) => {
            format!("workspace {}", p.get(root.len() + 1..).unwrap_or_default())
        }
        Some(p) if p.contains("/external/") => "an external repository (Bazel output base)".into(),
        Some(p) if p.contains("src.zip") || p.contains("/jdk") => "the JDK".into(),
        Some(_) => "library sources (server cache)".into(),
        None => format!("a non-file location ({})", uri.split(':').next().unwrap_or("")),
    }
}

fn jvm_servers(root: &str, file: Option<&str>, r: &mut Run) {
    let ext = file.and_then(|f| f.rsplit_once('.')).map(|(_, e)| e).unwrap_or("");
    let java_present = Path::new(root).join(java_analyzer::FILE).exists();
    let kotlin_present = Path::new(root).join(kotlin_lsp::WORKSPACE_JSON).exists();
    // java-analyzer.
    let t0 = Instant::now();
    if !java_present {
        r.add("java-analyzer (headless)", t0, Status::Skip, vec!["no java-analyzer.toml".into()], "");
    } else if let Some(bin) = find_tool(&["java-analyzer/bin/java-analyzer", "java-analyzer/java-analyzer"]) {
        let f = file.filter(|_| ext == "java");
        server_probe(
            r,
            "java-analyzer (headless)",
            root,
            f,
            std::process::Command::new(&bin),
            json!({"newFileTemplate": false}),
            true,
        );
    } else {
        r.add(
            "java-analyzer (headless)",
            t0,
            Status::Skip,
            vec!["java-analyzer is not installed in the IDE's tools".into()],
            "",
        );
    }
    // kotlin-lsp.
    let t0 = Instant::now();
    if !kotlin_present {
        r.add("kotlin-lsp (headless)", t0, Status::Skip, vec!["no workspace.json".into()], "");
    } else if let Some(bin) =
        find_tool(&["kotlin-lsp/*/bin/intellij-server", "kotlin-lsp/bin/intellij-server", "kotlin-lsp/kotlin-lsp.sh"])
    {
        let sys = std::env::temp_dir().join(format!("gd-selfcheck-kotlin-{}", gd_proto::paths::hash16(root)));
        let mut cmd = std::process::Command::new(&bin);
        cmd.arg("--stdio").arg(format!("--system-path={}", sys.display()));
        let f = file.filter(|_| ext == "kt");
        server_probe(r, "kotlin-lsp (headless)", root, f, cmd, Value::Null, false);
    } else {
        r.add(
            "kotlin-lsp (headless)",
            t0,
            Status::Skip,
            vec!["kotlin-lsp is not installed in the IDE's tools".into()],
            "",
        );
    }
}

fn server_probe(
    r: &mut Run,
    title: &str,
    root: &str,
    file: Option<&str>,
    cmd: std::process::Command,
    init: Value,
    java_analyzer: bool,
) {
    let t0 = Instant::now();
    let mut d = Vec::new();
    let mut c = match super::lsp_client::Client::start(cmd, root, init, Duration::from_secs(180)) {
        Ok(c) => c,
        Err(e) => {
            r.add(
                title,
                t0,
                Status::Fail,
                vec![format!("did not start: {e}")],
                "Reinstall the server from the IDE's language-server status",
            );
            return;
        }
    };
    d.push(format!("started in {} ms", t0.elapsed().as_millis()));
    let Some(f) = file else {
        c.pump(Duration::from_secs(20));
        for (ty, m) in c.messages.iter().take(5) {
            d.push(format!("server {}: {m}", if *ty == 1 { "error" } else { "warning" }));
        }
        c.stop();
        r.add(title, t0, Status::Info, d, "Focus a file of this language and run the self-check again to probe it");
        return;
    };
    let abs = format!("{root}/{f}");
    let Ok(text) = std::fs::read_to_string(&abs) else {
        c.stop();
        r.add(title, t0, Status::Skip, vec!["cannot read the checked file".into()], "");
        return;
    };
    let lang = if f.ends_with(".kt") { "kotlin" } else { "java" };
    let uri = c.open(&abs, lang, &text);
    let mut failed = false;
    if java_analyzer {
        match c.request("java-analyzer/projectClasspath", json!({"uri": uri}), Duration::from_secs(180)) {
            Ok(v) => {
                let module = v.get("module").and_then(Value::as_str).unwrap_or("?");
                let cp = v.get("classPaths").and_then(Value::as_array).map_or(0, Vec::len);
                d.push(format!(
                    "module {module}: {cp} classpath entries, JDK {} (level {})",
                    v.get("jdkVersion").map(|x| x.to_string()).unwrap_or_default(),
                    v.get("languageLevel").map(|x| x.to_string()).unwrap_or_default()
                ));
                if cp == 0 {
                    failed = true;
                    d.push("problem: the file's module has no classpath: java-analyzer.toml was not used".into());
                }
            }
            Err(e) => d.push(format!("projectClasspath: {e}")),
        }
    }
    let wait = if java_analyzer { Duration::from_secs(120) } else { Duration::from_secs(420) };
    match c.settled_errors(&uri, Duration::from_secs(8), wait) {
        Some(errs) => {
            d.push(format!("{} errors in the file", errs.len()));
            for e in errs.iter().take(3) {
                let line = e.pointer("/range/start/line").and_then(Value::as_u64).unwrap_or(0) + 1;
                let msg: String = e.get("message").and_then(Value::as_str).unwrap_or("").chars().take(160).collect();
                d.push(format!("  line {line}: {msg}"));
            }
            failed |= !errs.is_empty();
        }
        None => d.push("no diagnostics published".into()),
    }
    if let Some((line, ch, name)) = probe_position(&text, lang == "kotlin") {
        let res = c.request(
            "textDocument/definition",
            json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": ch}}),
            Duration::from_secs(120),
        );
        match res.map(|v| super::lsp_client::locations(&v)) {
            Ok(l) if !l.is_empty() => d.push(format!(
                "definition of {name} (line {}): {}",
                line + 1,
                classify(l.first().map_or("", String::as_str), root)
            )),
            Ok(_) => {
                failed = true;
                d.push(format!("definition of {name} (line {}): not found", line + 1));
            }
            Err(e) => {
                failed = true;
                d.push(format!("definition of {name}: {e}"));
            }
        }
    }
    for (ty, m) in c.messages.iter().take(5) {
        d.push(format!("server {}: {m}", if *ty == 1 { "error" } else { "warning" }));
    }
    c.stop();
    r.add(
        title,
        t0,
        if failed { Status::Fail } else { Status::Pass },
        d,
        if failed {
            "Compare with the coverage check above; a module without the file or its libraries gives red imports"
        } else {
            ""
        },
    );
}

/// The report: Markdown-ish text. `reveal = false` hashes paths, labels and quoted names.
pub fn render(checks: &[Check], p: &SelfCheckParams, root: &str, reveal: bool) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut s = String::new();
    s.push_str("# gleisdreieck self-check\n\n");
    if !reveal {
        s.push_str("(paths, labels and names are hashed; Open report shows them)\n\n");
    }
    let pass = checks.iter().filter(|c| c.status == Status::Pass).count();
    let fail = checks.iter().filter(|c| c.status == Status::Fail).count();
    s.push_str(&format!(
        "{pass} passed, {fail} failed, {} checks{}\n\n",
        checks.len(),
        if p.active { "" } else { " (quick)" }
    ));
    // Every free-text field (title, detail, hint) goes through the same scrubbing: a title such as
    // `Go driver (file=cmd/server/main.go)` carries a project path too.
    let scrub = |l: &str| -> String {
        let l = if root.is_empty() { l.to_string() } else { l.replace(root, "<root>") };
        let l = if home.is_empty() { l } else { l.replace(&home, "~") };
        if reveal { l } else { redact(&l) }
    };
    for c in checks {
        s.push_str(&format!("## {} {} ({} ms)\n", c.status.label(), scrub(&c.title), c.ms));
        for l in &c.detail {
            s.push_str("- ");
            s.push_str(&scrub(l));
            s.push('\n');
        }
        if !c.hint.is_empty() {
            s.push_str(&format!("  fix: {}\n", scrub(&c.hint)));
        }
        s.push('\n');
    }
    s
}

/// Hashes every path-like or label-like word (keeping `<root>`, `~`, well-known generated file names and file
/// extensions), so that a report shows structure without names.
pub fn redact(line: &str) -> String {
    const KEEP: &[&str] = &[
        ".classpath",
        ".project",
        "workspace.json",
        "java-analyzer.toml",
        "pyrightconfig.json",
        ".bazelbsp/flags",
        ".bazelbsp/gopackagesdriver.sh",
        ".bazelbsp/go-packages",
        ".bazelbsp/gopackagesdriver.log",
        ".openidea/settings.toml",
        ".bazelbsp/gensrc",
        "./...",
    ];
    line.split(' ')
        .map(|w| {
            let core = w.trim_matches(|c: char| ",;:()[]'\"".contains(c));
            let sensitive = (core.contains('/') || core.starts_with('@') || core.contains("::"))
                && !KEEP.iter().any(|k| core == *k || core.ends_with(&format!("/{k}")) && core.starts_with("<root>"));
            if !sensitive || core.starts_with("http") {
                return w.to_string();
            }
            let (prefix, body) = if let Some(b) = core.strip_prefix("<root>/") {
                ("<root>/", b)
            } else if let Some(b) = core.strip_prefix("~/") {
                ("~/", b)
            } else if let Some(b) = core.strip_prefix("file=") {
                ("file=", b)
            } else {
                ("", core)
            };
            if KEEP.contains(&body) {
                return w.to_string();
            }
            let ext = body.rsplit_once('.').map(|(_, e)| e).filter(|e| e.len() <= 5 && !e.contains('/'));
            let h = format!("{:08x}", gd_core::fnv1a64(body.as_bytes()) as u32);
            let rep = match ext {
                Some(e) => format!("{prefix}#{h}.{e}"),
                None => format!("{prefix}#{h}"),
            };
            w.replace(core, &rep)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_hashes_names_and_keeps_structure() {
        let l = "file <root>/svc/secret/App.java owning targets: //svc/secret:app, @maven//:guava";
        let out = redact(l);
        assert!(!out.contains("secret") && !out.contains("guava"), "{out}");
        assert!(out.contains("<root>/#") && out.contains(".java"), "{out}");
        assert_eq!(redact(".classpath: 12 source folders"), ".classpath: 12 source folders");
        assert_eq!(redact("exit Some(0), 10 bytes"), "exit Some(0), 10 bytes");
        assert_eq!(redact("see <root>/.bazelbsp/gopackagesdriver.log"), "see <root>/.bazelbsp/gopackagesdriver.log");
        assert_eq!(redact(l), out, "stable");
    }

    #[test]
    fn render_redacts_titles_details_and_hints() {
        let c = Check {
            title: "Go driver (file=cmd/secret/main.go)".into(),
            detail: vec!["owning target //cmd/secret:main".into()],
            hint: "open <root>/cmd/secret/BUILD.bazel".into(),
            status: Status::Fail,
            ms: 1,
        };
        let p = SelfCheckParams::default();
        let out = render(std::slice::from_ref(&c), &p, "/nonexistent-root", false);
        assert!(!out.contains("secret"), "{out}");
        let shown = render(std::slice::from_ref(&c), &p, "/nonexistent-root", true);
        assert!(shown.contains("file=cmd/secret/main.go"), "{shown}");
    }

    #[test]
    fn probe_position_finds_the_first_non_jdk_import_use() {
        let text =
            "package a;\n\nimport java.util.List;\nimport com.x.Foo;\nimport com.y.Bar;\n\nclass A { Foo f; Bar b; }\n";
        assert_eq!(probe_position(text, false), Some((6, 11, "Foo".into())));
        let kt = "package a\nimport kotlinx.serialization.Json as J\nimport com.x.Foo\nfun f() = J.x + Foo()\n";
        assert_eq!(probe_position(kt, true).map(|x| (x.0, x.2)), Some((3, "J".into())));
        assert_eq!(probe_position("package a;\nclass A {}\n", false), None);
    }

    #[test]
    fn classpath_and_workspace_parsing() {
        let cp = "<classpath>\n<classpathentry kind=\"src\" path=\"java\"/>\n<classpathentry kind=\"lib\" path=\"/x.jar\"/>\n\
                  <classpathentry including=\"a\" kind=\"src\" path=\".bazelbsp/gensrc/jvm/1\"/>\n</classpath>";
        assert_eq!(classpath_srcs(cp), ["java", ".bazelbsp/gensrc/jvm/1"]);
        let ws = json!({"modules": [{"name": "m", "contentRoots": [{"path": "<WORKSPACE>/kotlin/app"}], "dependencies": [1, 2]}]});
        let m = ws_modules(&ws);
        assert_eq!(m, [("m".to_string(), vec!["kotlin/app".to_string()], 2)]);
        assert!(within("kotlin/app", "kotlin/app/A.kt") && !within("kotlin/ap", "kotlin/app/A.kt") && within("", "x"));
    }
}
