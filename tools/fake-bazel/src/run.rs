//! The worker: resolves workspace, output base, scenario and rule, then runs the command against the emulated server.

use crate::bep::{self, BepIndex, BepWriter, Plan};
use crate::cli::{self, Invocation};
use crate::ctx::{Ctx, Stop, log_line, now_ms, watch_cancel};
use crate::exits;
use crate::gendata::{self, Gen};
use crate::md5;
use crate::query::{self, Eval, OutOpts};
use crate::replay;
use crate::scenario::{DEFAULT_ANALYSIS_AFFECTING, Loaded, Rule};
use crate::server::{self, LockFail};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// Env: cancel file path (set by the relay shell's parent).
pub const CANCEL_ENV: &str = "FAKE_BAZEL_CANCEL";
/// Env: pid of the client (the relay shell).
pub const CLIENT_PID_ENV: &str = "FAKE_BAZEL_CLIENT_PID";
/// Env: invocation log path (overrides the scenario's).
pub const LOG_ENV: &str = "FAKE_BAZEL_LOG";
/// Env: generator directory (when the scenario names none).
pub const GEN_ENV: &str = "FAKE_BAZEL_GENERATOR";

const VERSION_TEXT: &str = "Build label: {V}\n\
Build target: @@//src/main/java/com/google/devtools/build/lib/bazel:BazelServer\n\
Build time: Mon Apr 14 16:20:01 2025 (1744647601)\n\
Build timestamp: 1744647601\n\
Build timestamp as int: 1744647601\n";

fn err(s: &str) {
    let _ = std::io::stderr().write_all(s.as_bytes());
}

/// Finds the workspace root (a directory with `MODULE.bazel`, `REPO.bazel`, `WORKSPACE` or `WORKSPACE.bazel`).
pub fn find_workspace(cwd: &Path) -> Option<PathBuf> {
    let mut d = Some(cwd);
    while let Some(dir) = d {
        if ["MODULE.bazel", "REPO.bazel", "WORKSPACE", "WORKSPACE.bazel"].iter().any(|f| dir.join(f).is_file()) {
            return Some(dir.to_path_buf());
        }
        d = dir.parent();
    }
    None
}

fn resolve_version(loaded: &Loaded, ws: Option<&Path>) -> String {
    if let Some(v) = &loaded.scenario.version {
        return v.clone();
    }
    if let Ok(v) = std::env::var("USE_BAZEL_VERSION")
        && !v.trim().is_empty()
    {
        return v.trim().to_string();
    }
    if let Some(ws) = ws
        && let Ok(t) = std::fs::read_to_string(ws.join(".bazelversion"))
        && let Some(l) = t.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'))
    {
        return l.to_string();
    }
    "8.2.0".to_string()
}

fn canonical_dir(p: &Path) -> PathBuf {
    let _ = std::fs::create_dir_all(p);
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn fnv_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Matches the scenario's rules (counting every matching invocation per rule); returns the first rule that fires.
fn match_rule(ctx: &Ctx) -> Option<(usize, Rule)> {
    let rules = &ctx.loaded.scenario.rules;
    if rules.is_empty() {
        return None;
    }
    let patterns = ctx.patterns_text();
    let args: Vec<&String> = ctx.inv.options.iter().chain(ctx.inv.residue.iter()).collect();
    let _ = std::fs::create_dir_all(&ctx.state_dir);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(ctx.state_dir.join("rules.lock"))
        .ok();
    if let Some(l) = &lock {
        let _ = l.lock();
    }
    let path = ctx.state_dir.join("rules.json");
    let mut counts: BTreeMap<String, u64> =
        std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let mut fired = None;
    for (i, r) in rules.iter().enumerate() {
        let w = &r.when;
        let ok = (w.command.is_empty() || w.command.contains(&ctx.inv.command))
            && w.lane.as_deref().is_none_or(|l| l == ctx.lane())
            && w.version.as_deref().is_none_or(|v| v == ctx.version)
            && w.args_contain.iter().all(|s| args.iter().any(|a| a.contains(s.as_str())))
            && w.startup_contain.iter().all(|s| ctx.startup.iter().any(|a| a.contains(s.as_str())))
            && w.patterns_contain.iter().all(|s| patterns.contains(s.as_str()));
        if !ok {
            continue;
        }
        let key = if r.name.is_empty() { format!("#{i}") } else { r.name.clone() };
        let n = counts.entry(key).or_insert(0);
        *n += 1;
        let n = *n;
        let fires = w.nth.is_none_or(|k| k == n) && w.times.is_none_or(|k| n <= k);
        if fires && fired.is_none() {
            fired = Some((i, r.clone()));
        }
    }
    let _ = std::fs::write(&path, serde_json::to_string(&counts).unwrap_or_default());
    drop(lock);
    fired
}

fn base_log(ctx: &Ctx) -> serde_json::Value {
    serde_json::json!({
        "pid": std::process::id(),
        "client_pid": ctx.client_pid,
        "argv": ctx.inv.argv,
        "command": ctx.inv.command,
        "lane": ctx.lane(),
        "output_base": ctx.ob.to_string_lossy(),
        "workspace": ctx.workspace.to_string_lossy(),
        "version": ctx.version,
        "rule": ctx.rule.as_ref().map(|(i, r)| if r.name.is_empty() { format!("#{i}") } else { r.name.clone() }),
    })
}

fn log_path(loaded: &Loaded) -> Option<PathBuf> {
    if let Ok(p) = std::env::var(LOG_ENV)
        && !p.is_empty()
    {
        return Some(PathBuf::from(p));
    }
    loaded.scenario.log.as_deref().and_then(|p| loaded.path(p).ok())
}

/// Entry of the worker process; returns the exit code.
pub fn worker(args: Vec<String>) -> i32 {
    let inv = Invocation::parse(&args);
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let loaded = match Loaded::from_env(&cwd) {
        Ok(l) => l,
        Err(e) => {
            err(&format!("ERROR: fake-bazel: {e}\n"));
            return 2;
        }
    };
    let ws = find_workspace(&cwd).map(|w| std::fs::canonicalize(&w).unwrap_or(w));
    let version = resolve_version(&loaded, ws.as_deref());
    if inv.startup.iter().any(|s| s == "--version") {
        println!("bazel {version}");
        return 0;
    }
    match inv.command.as_str() {
        "" | "help" => {
            println!(
                "Usage: bazel <command> <options> ...\n\n(fake-bazel {version}: docs/DESIGN-v3-daemon.md §12.1 WP27b)"
            );
            return 0;
        }
        "version" => {
            print!("{}", VERSION_TEXT.replace("{V}", &version));
            return 0;
        }
        _ => {}
    }
    let Some(workspace) = ws else {
        err(&format!(
            "ERROR: The '{}' command is only supported from within a workspace (below a directory having a MODULE.bazel \
             file).\nSee documentation at https://bazel.build/concepts/build-ref#workspace\n",
            inv.command
        ));
        return 2;
    };
    let mut startup = cli::rc_startup(&workspace, &inv.startup);
    startup.extend(inv.startup.iter().cloned());
    let our = match cli::startup_value(&startup, "output_user_root") {
        Some(p) => canonical_dir(&cwd.join(p)),
        None => match loaded.scenario.output_user_root.as_deref().map(|p| loaded.path(p)) {
            Some(Ok(p)) => canonical_dir(&p),
            Some(Err(e)) => {
                err(&format!("ERROR: fake-bazel: {e}\n"));
                return 2;
            }
            None => canonical_dir(&std::env::temp_dir().join("fake-bazel-out")),
        },
    };
    let ob = match cli::startup_value(&startup, "output_base") {
        Some(p) => canonical_dir(&cwd.join(p)),
        None => canonical_dir(&our.join(md5::hex(workspace.to_string_lossy().as_bytes()))),
    };
    let qob_name = loaded.scenario.qob_dir_name.clone().unwrap_or_else(|| "qob".into());
    let is_qob = ob.file_name().is_some_and(|n| n.to_string_lossy() == qob_name);
    let gen_dir = match loaded.scenario.generator.as_deref().map(|g| loaded.path(g)) {
        Some(Ok(p)) => Some(p),
        Some(Err(e)) => {
            err(&format!("ERROR: fake-bazel: {e}\n"));
            return 2;
        }
        None => std::env::var(GEN_ENV)
            .ok()
            .filter(|g| !g.is_empty())
            .map(PathBuf::from)
            .or_else(|| workspace.parent().filter(|p| gendata::is_gen_dir(p)).map(Path::to_path_buf)),
    };
    let state_dir = match loaded.scenario.state_dir.as_deref().map(|p| loaded.path(p)) {
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            err(&format!("ERROR: fake-bazel: {e}\n"));
            return 2;
        }
        None => our.join(format!("fake-bazel-{}", fnv_hex(&loaded.text))),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let gone = Arc::new(AtomicBool::new(false));
    let relay_client: Option<u32> = std::env::var(CLIENT_PID_ENV).ok().and_then(|p| p.parse().ok());
    // Only a worker started by the relay has the client as its parent.
    let watched = relay_client.filter(|c| *c == std::os::unix::process::parent_id());
    watch_cancel(
        std::env::var(CANCEL_ENV).ok().filter(|p| !p.is_empty()).map(PathBuf::from),
        cancel.clone(),
        watched,
        gone.clone(),
    );
    let client_pid = relay_client.unwrap_or_else(std::process::id);
    let mut ctx = Ctx {
        inv,
        loaded,
        workspace,
        startup,
        our,
        ob,
        is_qob,
        version,
        gen_dir,
        state_dir,
        rule: None,
        cancel,
        gone,
        client_pid,
        started: Instant::now(),
        started_ms: now_ms(),
        out: std::io::BufWriter::with_capacity(1 << 20, std::io::stdout()),
        units: 0,
        source: String::new(),
        notes: Vec::new(),
    };
    ctx.rule = match_rule(&ctx);
    let log = log_path(&ctx.loaded);
    let mut start = base_log(&ctx);
    start["event"] = "start".into();
    start["t_ms"] = ctx.started_ms.into();
    log_line(log.as_deref(), &start);
    let code = execute(&mut ctx);
    let _ = ctx.flush();
    let mut end = base_log(&ctx);
    end["event"] = "end".into();
    end["t_ms"] = now_ms().into();
    end["exit"] = code.into();
    end["duration_ms"] = (ctx.started.elapsed().as_millis() as u64).into();
    end["units"] = ctx.units.into();
    end["source"] = ctx.source.clone().into();
    for (k, v) in std::mem::take(&mut ctx.notes) {
        end[k] = v;
    }
    log_line(log.as_deref(), &end);
    code
}

fn lane_violation(ctx: &Ctx) -> Option<String> {
    if ctx.loaded.scenario.lane_assertions == Some(false) {
        return None;
    }
    if ctx.is_qob && matches!(ctx.inv.command.as_str(), "build" | "test" | "run" | "coverage") {
        return Some(format!(
            "'{}' must never run in the query output base (docs/DESIGN-v3-daemon.md §5.3.6, R-10)",
            ctx.inv.command
        ));
    }
    if !ctx.is_qob {
        for f in ["--notrack_incremental_state", "--nokeep_state_after_build"] {
            if ctx.inv.options.iter().any(|o| o == f) {
                return Some(format!(
                    "{f} must never be sent to the main output base (docs/DESIGN-v3-daemon.md §5.3.6)"
                ));
            }
        }
    }
    None
}

const LOCKLESS: &[&str] = &["version", "help", "license"];

/// Runs the command; returns the exit code.
fn execute(ctx: &mut Ctx) -> i32 {
    if let Some(v) = lane_violation(ctx) {
        ctx.note("lane_violation", v.clone());
        ctx.eprint(&format!("ERROR: fake-bazel: lane assertion: {v}\n"));
        return 2;
    }
    // Replay selection first: a transcript carries its own console (incl. the server start message).
    let mut transcript = None;
    if let Some(r) = ctx.loaded.scenario.replay.clone() {
        let loaded = ctx.loaded.clone();
        match replay::load(&r, &ctx.version, &|p| loaded.path(p)) {
            Ok(all) => {
                let best = r.select.as_deref() == Some("best-match");
                if let Some(i) = replay::select(ctx, &all, best) {
                    transcript = all.get(i).cloned();
                }
            }
            Err(e) => {
                ctx.eprint(&format!("ERROR: fake-bazel: replay: {e}\n"));
                return 2;
            }
        }
    }
    let command = ctx.inv.command.clone();
    if LOCKLESS.contains(&command.as_str()) {
        return 0;
    }
    let server_pid = match server::ensure_server(ctx, transcript.is_some()) {
        Ok(p) => p,
        Err(s) => return stopped(ctx, s, None, &command),
    };
    let linger = ctx
        .rule
        .as_ref()
        .and_then(|(_, r)| r.then.linger_after_kill_ms)
        .unwrap_or(ctx.loaded.scenario.server.linger_after_kill_ms);
    let lock = match server::acquire(ctx, linger) {
        Ok(l) => l,
        Err(LockFail::Busy) => return 9,
        Err(LockFail::Stop(s)) => return stopped(ctx, s, None, &command),
    };
    let then = ctx.rule.as_ref().map(|(_, r)| r.then.clone()).unwrap_or_default();
    if let Some(s) = &then.stderr_start {
        ctx.eprint(s);
    }
    if let Err(s) = ctx.sleep(then.delay_ms) {
        return stopped(ctx, s, None, &command);
    }
    let mut bep_out: Option<BepWriter> = None;
    let natural: Result<i32, Stop> = if then.work == Some(false) {
        ctx.source = "rule".into();
        Ok(0)
    } else if let Some(t) = transcript {
        ctx.source = format!("replay:{}", t.id);
        let derive = ctx.loaded.scenario.replay.as_ref().is_some_and(|r| r.derive_action_stderr);
        match replay::play(ctx, &t, derive) {
            Ok(Some(c)) => Ok(c),
            Ok(None) => {
                drop(lock);
                kill_self(ctx);
                return 137;
            }
            Err(s) => Err(s),
        }
    } else {
        dispatch(ctx, &command, server_pid, &mut bep_out)
    };
    let natural = match natural {
        Ok(c) => c,
        Err(s) => return stopped(ctx, s, bep_out.as_mut(), &command),
    };
    if let Err(s) = ctx.sleep(then.hold_ms) {
        return stopped(ctx, s, bep_out.as_mut(), &command);
    }
    let mut code = then.exit.unwrap_or(natural);
    // Heap accounting and OOM.
    let oom = account(ctx, &command, code);
    if oom && then.exit.is_none() {
        code = 33;
    }
    if let Some(s) = &then.stdout {
        let _ = ctx.print(s.as_bytes());
        let _ = ctx.flush();
    }
    if then.exit.is_some() || oom {
        let text = then.stderr.clone().unwrap_or_else(|| {
            if code == natural && !oom { String::new() } else { exits::default_text(code, &command) }
        });
        ctx.eprint(&text);
    } else if let Some(s) = &then.stderr {
        ctx.eprint(s);
    }
    let crash = then.crash_server.unwrap_or(exits::crashes_server(code));
    if let Some(w) = bep_out.as_mut() {
        if crash {
            w.abandon();
        } else {
            let _ = w.finish(code, ctx.units);
        }
    }
    if crash {
        server::kill_server(&ctx.ob);
        ctx.note("server_crashed", true);
    }
    drop(lock);
    code
}

/// Updates the server state after a command; returns `true` when the heap exceeded the max (OOM).
fn account(ctx: &mut Ctx, command: &str, code: i32) -> bool {
    let heap = &ctx.loaded.scenario.heap;
    let per = match command {
        "query" | "cquery" | "aquery" => heap.query_kb_per_record.unwrap_or(1.7),
        "build" | "test" | "run" | "coverage" => heap.build_kb_per_target.unwrap_or(50.0),
        _ => 0.0,
    };
    let delta = ctx.units as f64 * per / 1024.0;
    let max = server::max_heap_mb(ctx);
    let base = server::base_heap_mb(ctx);
    let discard =
        ctx.inv.flag("keep_state_after_build") == Some(false) || ctx.inv.flag("track_incremental_state") == Some(false);
    let forced = ctx.rule.as_ref().and_then(|(_, r)| r.then.heap_mb);
    let mut oom = false;
    let _ = server::with_state(&ctx.ob.clone(), |st| {
        if let Some(s) = st.as_mut() {
            s.commands += 1;
            s.last_end_ms = now_ms();
            let peak = s.heap_mb + delta;
            if peak > max {
                oom = true;
            }
            s.heap_mb = if discard { base } else { peak.min(max) };
            if discard {
                s.last_config = None;
            }
            if let Some(h) = forced {
                s.heap_mb = h;
            }
        }
    });
    let _ = code;
    if oom {
        ctx.note("oom", true);
    }
    oom
}

/// Handles an early stop; returns the exit code.
fn stopped(ctx: &mut Ctx, s: Stop, bep_out: Option<&mut BepWriter>, command: &str) -> i32 {
    match s {
        Stop::Interrupted => {
            ctx.note("interrupted", true);
            if ctx.gone.load(std::sync::atomic::Ordering::Relaxed) {
                ctx.note("client_gone", true);
            }
            ctx.eprint("\nBazel caught interrupt signal; cancelling pending invocation.\n");
            let delay = ctx
                .rule
                .as_ref()
                .and_then(|(_, r)| r.then.sigint_delay_ms)
                .or(ctx.loaded.scenario.sigint.delay_ms)
                .unwrap_or(200);
            std::thread::sleep(ctx.scaled(delay));
            let code = ctx.loaded.scenario.sigint.exit.unwrap_or(8);
            let mut text = format!("\nERROR: {command} interrupted\n");
            if matches!(command, "build" | "test" | "run" | "coverage") {
                text.push_str("ERROR: Build did NOT complete successfully\n");
            }
            ctx.eprint(&text);
            if let Some(w) = bep_out {
                let _ = w.finish(code, ctx.units);
            }
            code
        }
        Stop::Limit => {
            let then = ctx.rule.as_ref().map(|(_, r)| r.then.clone()).unwrap_or_default();
            let code = then.exit.unwrap_or(1);
            let _ = ctx.flush();
            ctx.eprint(&then.stderr.clone().unwrap_or_else(|| exits::default_text(code, command)));
            let crash = then.crash_server.unwrap_or(exits::crashes_server(code));
            if let Some(w) = bep_out {
                if crash {
                    w.abandon();
                } else {
                    let _ = w.finish(code, ctx.units);
                }
            }
            if crash {
                server::kill_server(&ctx.ob);
                ctx.note("server_crashed", true);
            }
            ctx.note("stopped_after", ctx.units);
            code
        }
        Stop::Io(e) => {
            ctx.note("io_error", e.clone());
            ctx.eprint(&format!("ERROR: fake-bazel: {e}\n"));
            36
        }
    }
}

fn kill_self(ctx: &Ctx) {
    let _ = ctx;
    let me = std::process::id().to_string();
    let client = ctx.client_pid.to_string();
    let _ = std::process::Command::new("/bin/kill").args(["-KILL", &client, &me]).status();
}

fn dispatch(ctx: &mut Ctx, command: &str, server_pid: u32, bep_out: &mut Option<BepWriter>) -> Result<i32, Stop> {
    let unmatched_error =
        ctx.loaded.scenario.unmatched.as_deref() == Some("error") && ctx.loaded.scenario.replay.is_some();
    match command {
        "info" => info(ctx, server_pid),
        "shutdown" => {
            ctx.source = "generic".into();
            server::kill_server(&ctx.ob);
            Ok(0)
        }
        "clean" => {
            ctx.source = "generic".into();
            ctx.eprint("INFO: Starting clean (this may take a while). Consider using --async if the clean takes more than several minutes.\n");
            let _ = std::fs::remove_dir_all(ctx.exec_root());
            if ctx.inv.flag("expunge") == Some(true) {
                server::kill_server(&ctx.ob);
            }
            Ok(0)
        }
        _ if unmatched_error => {
            ctx.source = "unmatched".into();
            ctx.eprint(&format!("ERROR: fake-bazel: no transcript matches {:?}\n", ctx.inv.command_argv()));
            Ok(2)
        }
        "query" => query_cmd(ctx),
        "build" | "test" | "coverage" | "run" => build_cmd(ctx, command, server_pid, bep_out),
        "cquery" | "aquery" | "fetch" | "sync" => {
            ctx.source = "generic".into();
            analysis_cache(ctx);
            ctx.sleep(ctx.pacing().command_ms)?;
            Ok(0)
        }
        "mod" => {
            ctx.source = "unsupported".into();
            ctx.eprint("ERROR: fake-bazel: 'mod' is only answered from replayed transcripts (scenario `replay`)\n");
            Ok(2)
        }
        other => {
            ctx.source = "unsupported".into();
            ctx.eprint(&format!("Command '{other}' not found. Try 'bazel help'.\n"));
            Ok(2)
        }
    }
}

/// Every `bazel info` key the fake knows, in Bazel's order.
pub const INFO_KEYS: &[&str] = &[
    "bazel-bin",
    "bazel-genfiles",
    "bazel-testlogs",
    "character-encoding",
    "command_log",
    "committed-heap-size",
    "execution_root",
    "gc-count",
    "gc-time",
    "install_base",
    "java-home",
    "java-runtime",
    "java-vm",
    "local_resources",
    "max-heap-size",
    "output_base",
    "output_path",
    "package_path",
    "peak-heap-size",
    "release",
    "repository_cache",
    "server_log",
    "server_pid",
    "starlark-semantics",
    "used-heap-size",
    "used-heap-size-after-gc",
    "workspace",
];

fn info_value(ctx: &Ctx, key: &str, server_pid: u32, heap: f64, max: f64) -> Option<String> {
    if let Some(v) = ctx.loaded.scenario.info.get(key) {
        return Some(v.clone());
    }
    let er = ctx.exec_root();
    let out = er.join("bazel-out");
    let cfg = out.join(ctx.config_dir());
    let s = |p: PathBuf| p.to_string_lossy().into_owned();
    Some(match key {
        "bazel-bin" | "bazel-genfiles" => s(cfg.join("bin")),
        "bazel-testlogs" => s(cfg.join("testlogs")),
        "character-encoding" => "file.encoding = ISO-8859-1, defaultCharset = ISO-8859-1".into(),
        "command_log" => s(ctx.ob.join("command.log")),
        "committed-heap-size" => format!("{}MB", (heap * 1.5).max(heap + 16.0).min(max) as u64),
        "execution_root" => s(er),
        "gc-count" => "12".into(),
        "gc-time" => "345ms".into(),
        "install_base" => s(ctx.our.join("install").join("fakebazel0000000000000000000000000")),
        "java-home" => s(ctx.our.join("install/embedded_tools/jdk")),
        "java-runtime" => "OpenJDK Runtime Environment (build 21.0.4+7-LTS) by Azul Systems, Inc.".into(),
        "java-vm" => "OpenJDK 64-Bit Server VM (build 21.0.4+7-LTS, mixed mode) by Azul Systems, Inc.".into(),
        "local_resources" => "RAM=32768MB, CPU=10.0".into(),
        "max-heap-size" => format!("{}MB", max as u64),
        "output_base" => s(ctx.ob.clone()),
        "output_path" => s(out),
        "package_path" => "%workspace%".into(),
        "peak-heap-size" => format!("{}MB", heap as u64),
        "release" => format!("release {}", ctx.version),
        "repository_cache" => s(ctx.our.join("cache/repos/v1")),
        "server_log" => s(ctx.ob.join("java.log")),
        "server_pid" => server_pid.to_string(),
        "starlark-semantics" => "StarlarkSemantics{internal_bazel_only_utf_8_byte_strings=true}".into(),
        "used-heap-size" | "used-heap-size-after-gc" => format!("{}MB", heap.round() as u64),
        "workspace" => s(ctx.workspace.clone()),
        _ => return None,
    })
}

fn info(ctx: &mut Ctx, server_pid: u32) -> Result<i32, Stop> {
    ctx.source = "generic".into();
    ctx.sleep(ctx.pacing().command_ms)?;
    let heap = server::read_state(&ctx.ob).map(|s| s.heap_mb).unwrap_or_else(|| server::base_heap_mb(ctx));
    let max = server::max_heap_mb(ctx);
    let keys: Vec<String> = if ctx.inv.residue.is_empty() {
        INFO_KEYS.iter().map(|k| k.to_string()).collect()
    } else {
        ctx.inv.residue.clone()
    };
    let mut text = String::new();
    for k in &keys {
        let Some(v) = info_value(ctx, k, server_pid, heap, max) else {
            ctx.eprint(&format!("ERROR: unknown key: '{k}'\n"));
            return Ok(2);
        };
        if keys.len() == 1 {
            text.push_str(&format!("{v}\n"));
        } else {
            text.push_str(&format!("{k}: {v}\n"));
        }
    }
    ctx.print(text.as_bytes())?;
    Ok(0)
}

fn extra_broken(ctx: &Ctx) -> Vec<String> {
    let mut v = ctx.loaded.scenario.broken_packages.clone();
    if let Some((_, r)) = &ctx.rule {
        v.extend(r.then.fail_packages.iter().cloned());
    }
    v
}

fn query_cmd(ctx: &mut Ctx) -> Result<i32, Stop> {
    ctx.source = "generator".into();
    let expr = match ctx.inv.opt("query_file") {
        Some(f) => match std::fs::read_to_string(ctx.cwd_path(f)) {
            Ok(t) => t,
            Err(e) => {
                ctx.eprint(&format!("ERROR: I/O error reading from {f}: {e}\n"));
                return Ok(2);
            }
        },
        None => ctx.inv.residue.join(" "),
    };
    if expr.trim().is_empty() {
        ctx.eprint("ERROR: missing query expression. Type 'bazel help query' for syntax and help.\n");
        return Ok(2);
    }
    let output = ctx.inv.opt("output").unwrap_or("label").to_string();
    if !matches!(output.as_str(), "streamed_jsonproto" | "label" | "label_kind" | "package") {
        ctx.eprint(&format!("ERROR: fake-bazel: --output={output} is not supported\n"));
        return Ok(2);
    }
    let parsed = match query::parse(&expr) {
        Ok(e) => e,
        Err(msg) => {
            ctx.eprint(&format!("ERROR: Error while parsing '{}': {msg}\n", expr.trim()));
            return Ok(2);
        }
    };
    let data = match ctx.gen_dir.as_deref().map(Gen::open) {
        Some(Ok(g)) => Some(g),
        Some(Err(e)) => {
            ctx.eprint(&format!("ERROR: fake-bazel: generator data: {e}\n"));
            return Ok(2);
        }
        None => None,
    };
    let ws = ctx.workspace.to_string_lossy().to_string();
    let broken = extra_broken(ctx);
    let mut eval = Eval::new(data.as_ref(), &ws, &broken);
    let res = eval.eval(&parsed);
    let keep_going = ctx.inv.flag("keep_going") == Some(true);
    ctx.eprint("Loading: 0 packages loaded\n");
    let errors = std::mem::take(&mut eval.errors);
    ctx.note("failed_packages", errors.iter().filter_map(|e| e.pkg.clone()).collect::<Vec<_>>());
    if !errors.is_empty() && !keep_going {
        if let Some(e) = errors.first() {
            ctx.eprint(&e.text);
        }
        ctx.eprint(&format!(
            "ERROR: Evaluation of query \"{}\" failed: preloading transitive closure failed: errors were encountered \
             while computing transitive closure\n",
            expr.trim()
        ));
        return Ok(7);
    }
    for e in &errors {
        ctx.eprint(&e.text);
    }
    for t in std::mem::take(&mut eval.trailing) {
        ctx.eprint(&t);
    }
    ctx.sleep(ctx.pacing().query_start_ms)?;
    let mut huge = ctx.loaded.scenario.huge_records.clone();
    if let Some((_, r)) = &ctx.rule {
        huge.extend(r.then.huge_records.iter().cloned());
    }
    let opts = OutOpts {
        output,
        relative: ctx.inv.flag("relative_locations") == Some(true),
        consistent: ctx.inv.flag("consistent_labels") == Some(true),
        attrs: query::attr_filter(ctx.inv.opt("proto:output_rule_attrs")),
        workspace: ws,
        output_base: ctx.ob.to_string_lossy().into_owned(),
        stop_after: ctx.rule.as_ref().and_then(|(_, r)| r.then.stop_after),
        huge,
    };
    let n = query::write(ctx, &mut eval, &res, &opts)?;
    ctx.note("records", n);
    if errors.is_empty() {
        Ok(0)
    } else {
        ctx.eprint("WARNING: --keep_going specified, ignoring errors. Results may be inaccurate\n");
        Ok(3)
    }
}

/// Analysis-affecting options of this command (sorted).
fn config_key(ctx: &Ctx) -> Vec<String> {
    let affecting: Vec<String> = ctx
        .loaded
        .scenario
        .analysis_affecting
        .clone()
        .unwrap_or_else(|| DEFAULT_ANALYSIS_AFFECTING.iter().map(|s| s.to_string()).collect());
    let mut v: Vec<String> = ctx
        .inv
        .options
        .iter()
        .filter(|o| {
            let body = o.trim_start_matches('-');
            if body.starts_with("//") || body.starts_with('@') {
                return true;
            }
            let name = body.split('=').next().unwrap_or_default();
            affecting.iter().any(|a| a == name || name.strip_prefix("no").is_some_and(|n| n == a))
        })
        .cloned()
        .collect();
    v.sort();
    v
}

fn option_name(o: &str) -> String {
    let body = o.trim_start_matches('-');
    let name = body.split('=').next().unwrap_or_default();
    format!("--{}", name.strip_prefix("no").filter(|_| !body.contains('=')).unwrap_or(name))
}

/// Compares the analysis-affecting options with the server's last ones; prints Bazel's "discarding analysis cache"
/// warning on a change and stores the new key.
fn analysis_cache(ctx: &mut Ctx) {
    let key = config_key(ctx);
    let ob = ctx.ob.clone();
    let base = server::base_heap_mb(ctx);
    let changed = server::with_state(&ob, |st| {
        let s = st.as_mut()?;
        let prev = s.last_config.replace(key.clone());
        match prev {
            Some(p) if p != key => {
                let a: BTreeSet<&String> = p.iter().collect();
                let b: BTreeSet<&String> = key.iter().collect();
                let first = a.symmetric_difference(&b).next().map(|o| option_name(o));
                s.heap_mb = base;
                first
            }
            _ => None,
        }
    })
    .ok()
    .flatten();
    if let Some(name) = changed {
        ctx.note("discarded_analysis_cache", name.clone());
        ctx.eprint(&format!(
            "WARNING: Build option {name} has changed, discarding analysis cache (this can be expensive, see \
             https://bazel.build/advanced/performance/iteration-speed).\n"
        ));
    }
}

/// Target patterns of a build-like invocation: residue (before `--`; only the first for `run`) and the lines of
/// `--target_pattern_file`.
pub fn patterns(ctx: &Ctx) -> Vec<String> {
    let end = ctx.inv.after_dashdash.unwrap_or(ctx.inv.residue.len());
    let mut v: Vec<String> = ctx.inv.residue.get(..end).unwrap_or_default().to_vec();
    if ctx.inv.command == "run" {
        v.truncate(1);
    }
    if let Some(f) = ctx.inv.opt("target_pattern_file")
        && let Ok(t) = std::fs::read_to_string(ctx.cwd_path(f))
    {
        v.extend(t.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string));
    }
    v
}

fn norm_label(p: &str) -> String {
    let p = p
        .strip_prefix("@@//")
        .or_else(|| p.strip_prefix("@//"))
        .map(|r| format!("//{r}"))
        .unwrap_or_else(|| p.to_string());
    if p.starts_with("//") || p.starts_with('@') { p } else { format!("//{p}") }
}

/// Targets a build can name explicitly although the generator's `//...` build did not request them (so they have no
/// events in `sync.json`): `manual`-tagged and non-aspect targets of the main repository and every target of an
/// external repository. Real Bazel builds them when named; the fake synthesises their events (bep::synthetic_events)
/// and attaches the named set that holds their info file, if the generator wrote one (a dependency's set).
struct Known<'g> {
    data: Option<&'g Gen>,
    /// Main package → (name → rule class).
    main: HashMap<String, BTreeMap<String, String>>,
    /// External repository (base name) → its records.
    ext: HashMap<String, Option<gendata::ExtRepo>>,
    /// `//pkg:name` → named set holding its info file (built on first use).
    owners: Option<HashMap<String, String>>,
}

impl Known<'_> {
    fn main_targets(&mut self, pkg: &str) -> &BTreeMap<String, String> {
        let data = self.data;
        self.main.entry(pkg.to_string()).or_insert_with(|| {
            let mut m = BTreeMap::new();
            if let Some(g) = data {
                let _ = g.for_each_line(pkg, &mut |line| {
                    if let (Some((_, _, n)), Some(c)) =
                        (gendata::record_label(line).and_then(gendata::split_label), gendata::record_class(line))
                    {
                        m.insert(n.to_string(), c.to_string());
                    }
                    Ok(())
                });
            }
            m
        })
    }

    fn ext_repo(&mut self, repo: &str) -> Option<&gendata::ExtRepo> {
        let base = repo.trim_start_matches('@').trim_end_matches(['+', '~']).to_string();
        let data = self.data;
        self.ext.entry(base.clone()).or_insert_with(|| data.and_then(|g| g.ext_repo(&base))).as_ref()
    }

    fn owner_set(&mut self, idx: &BepIndex, label: &str) -> Option<String> {
        let owners = self.owners.get_or_insert_with(|| {
            idx.sets.iter().filter(|(_, s)| !s.owner.is_empty()).map(|(id, s)| (s.owner.clone(), id.clone())).collect()
        });
        owners.get(label).cloned()
    }
}

/// Index of the synthetic target `label` in `idx.targets` (appended on first use).
fn synthetic(
    idx: &mut BepIndex,
    by_label: &mut HashMap<String, usize>,
    known: &mut Known<'_>,
    label: &str,
    kind: &str,
) -> usize {
    if let Some(i) = by_label.get(label) {
        return *i;
    }
    let own_sets = known.owner_set(idx, label).into_iter().collect();
    idx.targets.push(bep::TargetEntry {
        label: label.to_string(),
        own_sets,
        synthetic: true,
        kind: kind.to_string(),
        ..bep::TargetEntry::default()
    });
    let i = idx.targets.len() - 1;
    by_label.insert(label.to_string(), i);
    i
}

/// Expands build patterns over the BEP index (plus synthetic entries for explicitly named targets that exist in the
/// generator's query data but not in `sync.json`); returns (selected target indices in file order, error texts).
fn expand(
    ctx: &Ctx,
    data: Option<&Gen>,
    idx: &mut BepIndex,
    pats: &[String],
    broken: &BTreeSet<String>,
) -> (Vec<usize>, Vec<String>) {
    let mut sel: BTreeSet<usize> = BTreeSet::new();
    let mut errors = Vec::new();
    let mut by_label: HashMap<String, usize> =
        idx.targets.iter().enumerate().map(|(i, t)| (t.label.clone(), i)).collect();
    let mut known = Known { data, main: HashMap::new(), ext: HashMap::new(), owners: None };
    let ws = ctx.workspace.to_string_lossy().to_string();
    let mut reported = BTreeSet::new();
    let mut broken_err = |pkg: &str, errors: &mut Vec<String>| {
        if reported.insert(pkg.to_string()) {
            let (file, l, c) = query::locate_error(&ws, pkg);
            errors.push(format!(
                "ERROR: {ws}/{pkg}/{file}:{l}:{c}: name 'UNDEFINED_SOURCES' is not defined\n\
                 ERROR: package contains errors: {pkg}: name 'UNDEFINED_SOURCES' is not defined\n"
            ));
        }
    };
    for raw in pats {
        let (neg, p) = match raw.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, raw.as_str()),
        };
        let p = norm_label(p);
        let pkg_of = |l: &str| gendata::split_label(l).map(|(_, pk, _)| pk.to_string()).unwrap_or_default();
        let matched: Vec<usize> = if p.starts_with('@') {
            // External repository (no events in sync.json: all synthetic).
            let Some((repo, rest)) = p.trim_start_matches('@').split_once("//") else { continue };
            let Some(r) = known.ext_repo(repo).cloned() else {
                if !neg {
                    errors.push(format!(
                        "ERROR: Skipping '{raw}': No repository visible as '@{}' from main repository\n",
                        repo.trim_end_matches(['+', '~'])
                    ));
                }
                continue;
            };
            let mut found: Vec<(String, String)> = Vec::new();
            let records = |pkg: &str, out: &mut Vec<(String, String)>, only: Option<&str>| {
                for line in r.pkgs.get(pkg).map(Vec::as_slice).unwrap_or_default() {
                    let b = line.as_bytes();
                    if let (Some(label), Some(class)) = (gendata::record_label(b), gendata::record_class(b))
                        && gendata::split_label(label).is_some_and(|(_, _, n)| only.is_none_or(|o| o == n))
                    {
                        out.push((label.to_string(), class.to_string()));
                    }
                }
            };
            if let Some(prefix) = rest.strip_suffix("...") {
                let prefix = prefix.trim_end_matches('/');
                for pkg in r
                    .pkgs
                    .keys()
                    .filter(|pk| prefix.is_empty() || pk.as_str() == prefix || pk.starts_with(&format!("{prefix}/")))
                {
                    records(pkg, &mut found, None);
                }
            } else {
                let (pkg, name) = match rest.split_once(':') {
                    Some((pk, n)) => (pk, n),
                    None => (rest, rest.rsplit('/').next().unwrap_or_default()),
                };
                let all = matches!(name, "all" | "*" | "all-targets");
                if !r.pkgs.contains_key(pkg) {
                    if !neg {
                        errors.push(format!(
                            "ERROR: Skipping '{raw}': no such package '@@{}//{pkg}': BUILD file not found in any of \
                             the following directories. Add a BUILD file to a directory to mark it as a package.\n",
                            r.canonical
                        ));
                    }
                    continue;
                }
                records(pkg, &mut found, (!all).then_some(name));
                if found.is_empty() && !all && !neg {
                    errors.push(format!(
                        "ERROR: Skipping '{raw}': no such target '@@{}//{pkg}:{name}': target '{name}' not declared \
                         in package '{pkg}'\n",
                        r.canonical
                    ));
                }
            }
            found.into_iter().map(|(label, class)| synthetic(idx, &mut by_label, &mut known, &label, &class)).collect()
        } else if let Some(prefix) = p.strip_prefix("//").and_then(|r| r.strip_suffix("...")) {
            let prefix = prefix.trim_end_matches('/');
            let under = |pk: &str| prefix.is_empty() || pk == prefix || pk.starts_with(&format!("{prefix}/"));
            for b in broken.iter().filter(|b| under(b)) {
                if !neg {
                    broken_err(b, &mut errors);
                }
            }
            idx.targets
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.synthetic && under(&pkg_of(&t.label)))
                .map(|(i, _)| i)
                .collect()
        } else {
            let (pkg, name) = match p.strip_prefix("//").unwrap_or(&p).split_once(':') {
                Some((pk, n)) => (pk.to_string(), Some(n.to_string())),
                None => {
                    let pk = p.strip_prefix("//").unwrap_or(&p).to_string();
                    let n = pk.rsplit('/').next().unwrap_or_default().to_string();
                    (pk, Some(n))
                }
            };
            if broken.contains(&pkg) {
                if !neg {
                    broken_err(&pkg, &mut errors);
                }
                continue;
            }
            match name.as_deref() {
                Some("all" | "*" | "all-targets") => idx
                    .targets
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| !t.synthetic && pkg_of(&t.label) == pkg)
                    .map(|(i, _)| i)
                    .collect(),
                Some(n) => {
                    let label = format!("//{pkg}:{n}");
                    if let Some(i) = by_label.get(&label) {
                        vec![*i]
                    } else if let Some(class) = known.main_targets(&pkg).get(n).cloned() {
                        // Named explicitly: built even when `manual`-tagged (wildcards skip those).
                        vec![synthetic(idx, &mut by_label, &mut known, &label, &class)]
                    } else {
                        if !neg {
                            errors.push(format!(
                                "ERROR: Skipping '{raw}': no such target '//{pkg}:{n}': target '{n}' not declared in \
                                 package '{pkg}'\n"
                            ));
                        }
                        Vec::new()
                    }
                }
                None => Vec::new(),
            }
        };
        if neg {
            for i in matched {
                sel.remove(&i);
            }
        } else {
            sel.extend(matched);
        }
    }
    (sel.into_iter().collect(), errors)
}

fn build_cmd(ctx: &mut Ctx, command: &str, server_pid: u32, bep_out: &mut Option<BepWriter>) -> Result<i32, Stop> {
    // Bazel fails the command (before loading) when the pattern file cannot be read.
    if let Some(f) = ctx.inv.opt("target_pattern_file")
        && let Err(e) = std::fs::read(ctx.cwd_path(f))
    {
        ctx.eprint(&format!("ERROR: I/O error reading from {f}: {e}\n"));
        return Ok(2);
    }
    analysis_cache(ctx);
    let pats = patterns(ctx);
    let bep_path = ctx.inv.opt("build_event_json_file").map(|p| ctx.cwd_path(p));
    let nobuild = ctx.inv.flag("build") == Some(false);
    let sync = ctx.gen_dir.as_ref().map(|g| g.join("bep").join("sync.json")).filter(|p| p.is_file());
    let use_gen = command == "build" && sync.is_some() && !nobuild;
    let pacing = ctx.pacing();
    ctx.eprint("Computing main repo mapping: \nLoading: \nLoading: 0 packages loaded\n");
    ctx.sleep(pacing.build_start_ms)?;
    let mut code = 0;
    let mut targets_n: u64 = 0;
    if use_gen && let Some(sync) = sync {
        ctx.source = "generator".into();
        let mut idx = match BepIndex::load(&sync, &ctx.state_dir) {
            Ok(i) => i,
            Err(e) => {
                ctx.eprint(&format!("ERROR: fake-bazel: BEP index: {e}\n"));
                return Ok(2);
            }
        };
        let data = ctx.gen_dir.as_deref().and_then(|g| Gen::open(g).ok());
        let mut broken: BTreeSet<String> = data.as_ref().map(|g| g.broken.clone()).unwrap_or_default();
        broken.extend(extra_broken(ctx));
        let (sel, errors) = expand(ctx, data.as_ref(), &mut idx, &pats, &broken);
        ctx.note("failed_packages", errors.len() as u64);
        let labels: Vec<String> = sel.iter().filter_map(|i| idx.targets.get(*i)).map(|t| t.label.clone()).collect();
        let n = labels.len();
        ctx.eprint(&format!(
            "INFO: Analyzed {n} targets ({n} packages loaded, {n} targets configured).\nINFO: Found {n} targets...\n"
        ));
        for e in &errors {
            ctx.eprint(e);
        }
        *bep_out = Some(BepWriter::create(bep_path));
        if let Some(w) = bep_out.as_mut() {
            bep::header(ctx, w, &pats, &labels, server_pid)?;
            let aspects = !ctx.inv.opts("aspects").is_empty();
            let plan = Plan { idx: &idx, targets: sel, aspects };
            let infos = ctx.gen_dir.clone().unwrap_or_default().join("infos");
            targets_n = bep::write_targets(ctx, w, &plan, &sync, &infos)?;
        }
        if !errors.is_empty() {
            code = 1;
        }
    } else {
        ctx.source = "generic".into();
        *bep_out = Some(BepWriter::create(bep_path));
        if let Some(w) = bep_out.as_mut() {
            bep::header(ctx, w, &pats, &[], server_pid)?;
        }
        if command == "run"
            && let Some(script) = ctx.inv.opt("script_path").map(|p| ctx.cwd_path(p))
        {
            let label = pats.first().cloned().unwrap_or_default();
            if let Some(d) = script.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(&script, format!("#!/bin/sh\n# fake-bazel run {label}\nexit 0\n"))?;
        }
        ctx.units = pats.len() as u64;
    }
    if !nobuild && !ctx.is_qob && ctx.loaded.scenario.convenience_symlinks != Some(false) {
        symlinks(ctx);
    }
    let secs = ctx.started.elapsed().as_secs_f64();
    if code == 0 {
        let actions = targets_n.max(1);
        ctx.eprint(&format!(
            "INFO: Elapsed time: {secs:.3}s, Critical Path: 0.00s\nINFO: 1 process: 1 internal.\n\
             INFO: Build completed successfully, {actions} total action{}\n",
            if actions == 1 { "" } else { "s" }
        ));
    } else {
        ctx.eprint(&format!(
            "INFO: Elapsed time: {secs:.3}s, Critical Path: 0.00s\nERROR: Build did NOT complete successfully\n"
        ));
    }
    Ok(code)
}

fn symlinks(ctx: &Ctx) {
    let er = ctx.exec_root();
    let out = er.join("bazel-out");
    let cfg = out.join(ctx.config_dir());
    let name = ctx.workspace.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "main".into());
    for (link, target) in [
        ("bazel-bin".to_string(), cfg.join("bin")),
        ("bazel-testlogs".to_string(), cfg.join("testlogs")),
        ("bazel-out".to_string(), out.clone()),
        (format!("bazel-{name}"), er.clone()),
    ] {
        let _ = std::fs::create_dir_all(&target);
        let l = ctx.workspace.join(link);
        if std::fs::read_link(&l).is_ok_and(|t| t == target) {
            continue;
        }
        let _ = std::fs::remove_file(&l);
        let _ = std::os::unix::fs::symlink(&target, &l);
    }
}
