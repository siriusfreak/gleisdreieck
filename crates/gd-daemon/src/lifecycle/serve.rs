//! `gleisdreieckd serve` (docs/DESIGN-v3-daemon.md §3.3–§3.7): socket first, work later.
//!
//! Take or inherit `run/<w12>.lock` (without `--lock-fd`: first connect + `hello` and exit `already_running` if a
//! daemon answers) → write the lock content → bind `run/<w12>.t` under `umask(0o177)`, `rename` to `<w12>.sock` →
//! recreate aliases → write `daemon.json` → register in `daemons.json` → serve. Then the lifecycle loop: idle exit,
//! workspace/state directory gone, engine-change check (re-exec at idle), `daemon.shutdown`. Graceful exit: stop
//! accepting, extensions persist, remove `<w12>.sock` (aliases stay), `daemon.json` marks a clean exit, release the
//! lock.

use super::idle::{IdleInput, IdlePolicy, idle_due};
use super::registry::{self, Registry};
use super::upgrade::{self, UpgradeWatch};
use super::{aliases, crashloop, journal, lock, log, memory};
use crate::config::{self, DaemonPaths, DaemonToml, Env};
use crate::server::{
    Control, DaemonState, Extension, HandlerTable, Hub, RootRegistry, Server, ServerOptions, StatusLine,
};
use gd_proto::ensure::{EnsureCode, EnsureLine};
use gd_proto::{DaemonInfo, Event, PROTO, Phase};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Parsed `serve` arguments.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServeArgs {
    /// `--workspace` (a directory inside the workspace; resolved like `ensure --project`).
    pub workspace: String,
    /// `--alias <root>` (repeatable).
    pub aliases: Vec<String>,
    /// Started by `ensure`.
    pub from_ensure: bool,
    /// `--lock-fd <n>`: the workspace lock is inherited.
    pub lock_fd: Option<i32>,
    /// Re-exec after an engine upgrade.
    pub from_upgrade: bool,
    /// `--foreground` (service units; informational).
    pub foreground: bool,
    /// `--idle-exit <min>` (0 = never).
    pub idle_exit_min: Option<u32>,
    /// `--trust`: background work without an IDE session (§8.5).
    pub trust: bool,
}

/// `<state>/daemon.json`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct DaemonJson {
    /// Pid.
    pub pid: u32,
    /// Engine version.
    pub version: String,
    /// Build id.
    pub build_id: String,
    /// Protocol.
    pub proto: gd_proto::ProtoVersion,
    /// Workspace socket.
    pub socket: String,
    /// Canonical workspace root.
    pub workspace: String,
    /// State directory.
    pub state_dir: String,
    /// Host id.
    pub host_id: String,
    /// Boot id.
    pub boot_id: String,
    /// Start (ms since the epoch).
    pub started_ms: u64,
    /// Engine path.
    pub engine: String,
    /// Started by an upgrade re-exec.
    pub from_upgrade: bool,
    /// `None` while running; `clean` | `upgrade` after a graceful exit.
    pub exited: Option<String>,
}

/// What the packages wire into the server (main.rs builds it).
pub struct Wired {
    /// Method handlers.
    pub table: HandlerTable,
    /// Hooks.
    pub extensions: Vec<Arc<dyn Extension>>,
}

/// What the wiring function gets.
pub struct WireCx<'a> {
    /// Paths.
    pub paths: &'a DaemonPaths,
    /// Shared state (phase, generations, settings).
    pub state: Arc<DaemonState>,
    /// `daemon.toml`.
    pub toml: &'a DaemonToml,
    /// The environment.
    pub env: &'a Env,
}

/// Handed to extensions once the server runs (via [`ServeHooks::started`]).
pub struct Running {
    /// Event emission.
    pub hub: Hub,
    /// Shared state.
    pub state: Arc<DaemonState>,
    /// Consent mirror.
    pub roots: Arc<RootRegistry>,
}

/// Wiring callbacks of `serve`.
pub trait ServeHooks {
    /// Builds handlers and extensions.
    fn wire(&self, cx: &WireCx<'_>) -> Wired;
    /// The server accepts connections now.
    fn started(&self, _running: &Running) {}
}

/// A `serve` failure: the line printed and the exit code 3.
#[allow(clippy::result_large_err)] // one-shot CLI path: the line is printed and the process exits
fn fail(code: EnsureCode, msg: impl Into<String>) -> Result<i32, EnsureLine> {
    Err(EnsureLine::error(code, msg))
}

/// Why the lifecycle loop ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Exit {
    Idle,
    Shutdown,
    Gone(String),
    Upgrade,
}

/// Runs the server until it exits; returns the exit code or the error line to print.
#[allow(clippy::result_large_err)] // one-shot CLI path: the line is printed and the process exits
pub fn serve(env: &Env, a: &ServeArgs, hooks: &dyn ServeHooks) -> Result<i32, EnsureLine> {
    // Before any thread starts: the allocator settings `ensure`/the upgrade re-exec added are not for children.
    let (alloc_env, alloc_env_removed) = config::strip_allocator_env();
    let ws = config::resolve_workspace(Path::new(&a.workspace)).map_err(|e| super::ensure::config_error(&e))?;
    let paths = super::ensure::paths_for(env, &ws).map_err(|e| super::ensure::config_error(&e))?;
    let uid = crate::sys::getuid();
    if let Err(e) = super::ensure::prepare_dirs(&paths, uid) {
        return fail(EnsureCode::UnsafeDir, e.to_string());
    }
    let _ = log::init(&paths.log_file(), a.from_ensure || a.from_upgrade);
    if !alloc_env.is_empty() {
        let kept = if alloc_env_removed { "" } else { " (still in the environment: not single-threaded)" };
        log::line(&format!("allocator: {}{kept}", alloc_env.join(" ")));
    }
    let host_id = env.host_id();
    let toml = DaemonToml::load(&paths.config_file).unwrap_or_else(|e| {
        log::line(&format!("ignoring daemon.toml: {e}"));
        DaemonToml::default()
    });
    if !toml.ignored.is_empty() {
        log::line(&format!("daemon.toml: unknown keys ignored: {}", toml.ignored.join(", ")));
    }

    // The lock.
    let lock_file = match a.lock_fd {
        Some(fd) => {
            let f = crate::sys::file_from_inherited_fd(fd)
                .map_err(|e| EnsureLine::error(EnsureCode::LockFailed, format!("inherited lock fd {fd}: {e}")))?;
            // Re-locking through the same open file description succeeds only if we really hold it.
            if lock::try_lock(&f).ok() != Some(lock::TryLock::Acquired) {
                return fail(EnsureCode::LockFailed, "the inherited lock is not held");
            }
            f
        }
        None => {
            if let Some(line) = running_daemon(&paths) {
                return Err(line);
            }
            let f = lock::open(&paths.lock)
                .map_err(|e| EnsureLine::error(EnsureCode::LockFailed, format!("{}: {e}", paths.lock.display())))?;
            match lock::try_lock(&f) {
                Ok(lock::TryLock::Acquired) => {}
                Ok(lock::TryLock::Held) => {
                    let c = lock::read_content(&paths.lock).unwrap_or_default();
                    if !lock::names_other_host(&c, &host_id) {
                        // Another ensure/serve is starting the daemon: report it once it answers.
                        let end = Instant::now() + Duration::from_secs(2);
                        while Instant::now() < end {
                            if let Some(line) = running_daemon(&paths) {
                                return Err(line);
                            }
                            std::thread::sleep(super::ensure::POLL);
                        }
                    }
                    if lock::names_other_host(&c, &host_id) {
                        return Err(EnsureLine {
                            host: Some(c.host_id.clone()),
                            ..EnsureLine::error(EnsureCode::OtherHost, "the workspace daemon runs on another machine")
                        });
                    }
                    return Err(EnsureLine {
                        pid: Some(c.pid),
                        state_dir: Some(c.state_dir.clone()),
                        ..EnsureLine::error(
                            EnsureCode::AlreadyRunning,
                            "a daemon for this workspace is starting or running",
                        )
                    });
                }
                Err(e) => return fail(EnsureCode::LockFailed, e.to_string()),
            }
            if let Some(c) = lock::read_content(&paths.lock).filter(|c| lock::names_other_host(c, &host_id)) {
                return Err(EnsureLine {
                    host: Some(c.host_id.clone()),
                    ..EnsureLine::error(
                        EnsureCode::OtherHost,
                        "the lock names another machine; it is never broken (delete it only if that machine is gone)",
                    )
                });
            }
            f
        }
    };
    let pid = std::process::id();
    let started_ms = config::now_ms();
    let state_dir_s = paths.state_dir.to_string_lossy().to_string();
    let content = lock::LockContent {
        pid,
        host_id: host_id.clone(),
        boot_id: crate::sys::boot_id(),
        state_dir: state_dir_s.clone(),
        version: config::VERSION.to_string(),
        started_ms,
    };
    if let Err(e) = lock::write_content(&lock_file, &content) {
        log::line(&format!("writing the lock content: {e}"));
    }

    // A predecessor that did not exit cleanly counts towards the crash loop.
    let djson = paths.state("daemon.json");
    if let Some(prev) = std::fs::read_to_string(&djson).ok().and_then(|s| serde_json::from_str::<DaemonJson>(&s).ok())
        && prev.exited.is_none()
        && prev.pid != pid
        && !crate::sys::pid_alive(prev.pid as i32)
    {
        let tail = log::tail(&paths.log_file(), 400);
        crashloop::record(&paths.state_dir, prev.pid, started_ms, &format!("did not exit cleanly; log: {tail}"));
    }

    // Orphans of a crashed predecessor: take the journal now, before any lane can append to it (the signalling runs
    // in the background once the server is up).
    let orphans = journal::take_unfinished(&paths.state_dir);

    // Socket: bind the short temporary name under umask 0177, then rename into place.
    let _ = std::fs::remove_file(&paths.temp_bind);
    let old = crate::sys::umask(0o177);
    let bound = UnixListener::bind(&paths.temp_bind);
    crate::sys::umask(old);
    let listener = bound
        .map_err(|e| EnsureLine::error(EnsureCode::LockFailed, format!("bind {}: {e}", paths.temp_bind.display())))?;
    std::fs::rename(&paths.temp_bind, &paths.socket)
        .map_err(|e| EnsureLine::error(EnsureCode::LockFailed, format!("rename to {}: {e}", paths.socket.display())))?;
    let sock_ino = std::fs::symlink_metadata(&paths.socket).map(|m| (m.dev(), m.ino())).ok();
    let mut extra_aliases = a.aliases.clone();
    extra_aliases.extend(aliases::serve_roots(Path::new(&a.workspace)));
    aliases::restore(&paths, &extra_aliases);

    let engine = std::env::current_exe().unwrap_or_default();
    let watch = Arc::new(UpgradeWatch::new(engine.clone()));
    let info = DaemonInfo {
        version: config::VERSION.into(),
        build_id: config::BUILD_ID.into(),
        pid,
        started_ms,
        workspace: paths.workspace_str(),
        state_dir: state_dir_s.clone(),
        runs_dir: paths.runs_dir().to_string_lossy().to_string(),
        host_id: host_id.clone(),
        index_format: config::INDEX_FORMAT,
        features: Vec::new(),
        upgrade_pending: false,
        env_path: env.path.clone(),
        env_hash: env_hash(env, &toml),
    };
    let state = Arc::new(DaemonState::new(
        info,
        paths.workspace.clone(),
        paths.state_dir.clone(),
        Some(paths.log_file()),
        a.trust || toml.trust_all_from_cli,
    ));
    let dj = DaemonJson {
        pid,
        version: config::VERSION.into(),
        build_id: config::BUILD_ID.into(),
        proto: PROTO,
        socket: paths.socket.to_string_lossy().to_string(),
        workspace: paths.workspace_str(),
        state_dir: state_dir_s,
        host_id: host_id.clone(),
        boot_id: content.boot_id.clone(),
        started_ms,
        engine: engine.to_string_lossy().to_string(),
        from_upgrade: a.from_upgrade,
        exited: None,
    };
    write_daemon_json(&djson, &dj);
    let registry = Registry::new(paths.registry.clone(), host_id.clone());
    let _ = registry.register(registry::Entry {
        w12: paths.w12.clone(),
        pid,
        workspace: paths.workspace_str(),
        git_common_dir: registry::git_common_dir(&paths.workspace),
        last_active_ms: started_ms,
        host_id,
    });

    let wired = hooks.wire(&WireCx { paths: &paths, state: state.clone(), toml: &toml, env });
    let alias_paths = paths.clone();
    let w = watch.clone();
    let st = state.clone();
    let opts = ServerOptions {
        table: wired.table,
        extensions: wired.extensions,
        on_hello: Some(Arc::new(move || st.set_upgrade_pending(w.check()))),
        alias: Some(Arc::new(move |root: &str| aliases::create(&alias_paths, root, true).map_err(|e| e.to_string()))),
        overrides: toml.settings.clone(),
        ..Default::default()
    };
    let server = Server::start(listener, state.clone(), opts)
        .map_err(|e| EnsureLine::error(EnsureCode::LockFailed, format!("starting the server: {e}")))?;
    log::line(&format!(
        "gleisdreieckd {} (build {}) serving {} on {} (pid {pid}{})",
        config::VERSION,
        config::BUILD_ID,
        paths.workspace.display(),
        paths.socket.display(),
        if a.from_upgrade { ", after an upgrade" } else { "" }
    ));
    state.set_status(StatusLine { phase: Phase::Ready, text: "Bazel daemon: ready".into(), ..Default::default() });
    hooks.started(&Running { hub: server.hub(), state: state.clone(), roots: server.roots() });

    // Orphans of a crashed predecessor (SIGINT, SIGKILL after 5 s) without delaying the socket.
    let _ = std::thread::Builder::new().name("gd-journal".into()).spawn(move || {
        for r in journal::recover_entries(orphans, Duration::from_secs(5)) {
            log::line(&format!("journal: job {} ({}): {:?}", r.entry.job, r.entry.argv0, r.action));
        }
    });

    let policy = IdlePolicy { cli_min: a.idle_exit_min, test_ms: env.idle_exit_ms, toml_min: toml.idle_exit_min };
    let exit = lifecycle_loop(env, &paths, &server, &state, &watch, &registry, policy);
    log::line(&format!("exiting: {exit:?}"));

    server.shutdown_extensions();
    if exit == Exit::Upgrade {
        server.hub().workspace(Event::Restarting { reason: "upgrade".into() });
        server.flush(Duration::from_secs(1));
        write_daemon_json(&djson, &DaemonJson { exited: Some("upgrade".into()), ..dj.clone() });
        let mut extra = Vec::new();
        if let Some(m) = a.idle_exit_min {
            extra.extend(["--idle-exit".to_string(), m.to_string()]);
        }
        if a.trust {
            extra.push("--trust".into());
        }
        let launcher = env.launcher.as_deref().map(PathBuf::from);
        let mut cmd = upgrade::reexec_command(launcher.as_deref(), &engine, &paths.workspace, &extra);
        config::apply_allocator_env(&mut cmd, &toml.env);
        let e = crate::sys::exec_keeping_lock(&mut cmd, &lock_file);
        // Only reached when exec failed: keep serving is impossible (the server is stopping); exit cleanly.
        log::line(&format!("upgrade re-exec failed: {e}"));
    }
    // Replies already queued (the `daemon.shutdown` acknowledgement) go out before the connections close.
    server.flush(Duration::from_millis(500));
    server.stop();
    if sock_ino.is_some() && std::fs::symlink_metadata(&paths.socket).map(|m| (m.dev(), m.ino())).ok() == sock_ino {
        let _ = std::fs::remove_file(&paths.socket);
    }
    let _ = registry.remove(&paths.w12, pid);
    write_daemon_json(&djson, &DaemonJson { exited: Some("clean".into()), ..dj });
    drop(lock_file);
    Ok(0)
}

fn write_daemon_json(path: &Path, d: &DaemonJson) {
    if let Ok(b) = serde_json::to_vec_pretty(d) {
        let _ = super::write_atomic(path, &b);
    }
}

/// Hash of the daemon's Bazel-relevant environment (`PATH` + `daemon.toml [env]`), reported in `hello` (E-34).
fn env_hash(env: &Env, toml: &DaemonToml) -> u64 {
    let mut s = env.path.clone();
    for (k, v) in &toml.env {
        s.push('\0');
        s.push_str(k);
        s.push('=');
        s.push_str(v);
    }
    gd_core::fnv1a64(s.as_bytes())
}

/// `serve` without `--lock-fd`: a daemon that answers `hello` is never displaced (§3.4).
fn running_daemon(paths: &DaemonPaths) -> Option<EnsureLine> {
    let mut c = crate::server::client::Client::connect(&paths.socket).ok()?;
    let r = c.hello(gd_proto::ClientKind::Cli, "gleisdreieckd-serve", false).ok()?;
    Some(EnsureLine {
        pid: Some(r.daemon.pid),
        state_dir: Some(r.daemon.state_dir),
        ..EnsureLine::error(EnsureCode::AlreadyRunning, "a daemon for this workspace is already running")
    })
}

fn lifecycle_loop(
    env: &Env,
    paths: &DaemonPaths,
    server: &Server,
    state: &DaemonState,
    watch: &UpgradeWatch,
    registry: &Registry,
    policy: IdlePolicy,
) -> Exit {
    let start = Instant::now();
    let check_every = Duration::from_millis(env.engine_check_ms.unwrap_or(60_000).max(10));
    let tick = check_every.min(Duration::from_secs(1)).max(Duration::from_millis(10));
    let mut last_check = Instant::now();
    let mut last_touch = Instant::now();
    let mut lru: Option<(Instant, bool)> = None;
    let mut release = memory::ReleaseAfterJobs::default();
    loop {
        match server.control().recv_timeout(tick) {
            Ok(Control::Shutdown { reason, force }) => {
                log::line(&format!("daemon.shutdown ({reason:?}, force {force})"));
                return Exit::Shutdown;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Exit::Gone("server stopped".into()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !paths.workspace.is_dir() {
            return Exit::Gone(format!("workspace {} disappeared", paths.workspace.display()));
        }
        if !paths.state_dir.is_dir() {
            return Exit::Gone(format!("state directory {} was deleted", paths.state_dir.display()));
        }
        if last_check.elapsed() >= check_every {
            last_check = Instant::now();
            state.set_upgrade_pending(watch.check());
        }
        let Some(stats) = server.stats() else { return Exit::Gone("dispatcher gone".into()) };
        if stats.attached > 0 && last_touch.elapsed() >= Duration::from_secs(60) {
            last_touch = Instant::now();
            let _ = registry.touch(&paths.w12, std::process::id(), config::now_ms());
        }
        let busy = server.busy();
        if state.upgrade_pending() && !busy {
            return Exit::Upgrade;
        }
        if release.tick(busy, Instant::now()) {
            log::line(&memory::release(&|| server.busy()).line());
        }
        let victim = match lru {
            Some((t, v)) if t.elapsed() < Duration::from_secs(60) => v,
            _ => {
                let v = registry.is_lru_victim(&paths.w12);
                lru = Some((Instant::now(), v));
                v
            }
        };
        let input = IdleInput {
            attached: stats.attached,
            busy,
            since_last_detach: stats.since_last_detach,
            since_start: start.elapsed(),
        };
        if idle_due(&input, policy.period(stats.max_idle_exit_min, victim)) {
            return Exit::Idle;
        }
    }
}
