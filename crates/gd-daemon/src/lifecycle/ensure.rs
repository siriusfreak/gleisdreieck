//! `gleisdreieckd ensure` (docs/DESIGN-v3-daemon.md §3.3): make sure the workspace daemon runs and print one JSON
//! line (the frozen bootstrap contract, `gd_proto::ensure`). All waits share `--deadline-ms` (default and hard cap
//! 3000 ms); when it runs out `ensure` prints `starting` (the server keeps starting) instead of blocking.
//!
//! 1. Resolve the workspace (walk up from `--project`).
//! 2. Paths, run-dir choice, hardening, path length, crash loop.
//! 3. Connect + `hello` (bootstrap subset) → compatible: refresh the alias, print, exit 0.
//! 4. Otherwise `flock` `run/<w12>.lock`: held by another host → `other_host`; held here → poll-connect every
//!    20 ms; acquired → remove a stale socket and start the server **passing the locked fd** (no unlocked gap; 20
//!    concurrent `ensure`s start exactly one server).
//! 5. Poll until the socket answers.
//! 6. Print the line.

use super::{crashloop, lock};
use crate::config::{ConfigError, DaemonPaths, DaemonToml, Env, STRIPPED_ENV, resolve_workspace};
use crate::security::dirs::{self, DirError};
use crate::server::client::{Client, ClientError};
use crate::server::session::ensure_compatible;
use gd_proto::ensure::{DEADLINE_MS, EnsureCode, EnsureLine};
use gd_proto::methods;
use gd_proto::{ClientKind, ErrorCode, PROTO};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Poll period while a server starts.
pub const POLL: Duration = Duration::from_millis(20);

/// Parsed `ensure` arguments (unknown flags are ignored by the parser, §4.11).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnsureArgs {
    /// `--project` exactly as the host reports it (`p12` is its raw hash).
    pub project: String,
    /// `--proto <major>` of the caller.
    pub proto: Option<u16>,
    /// `--client`.
    pub client: String,
    /// `--deadline-ms` (capped at 3000).
    pub deadline_ms: u32,
    /// `--force`: forget a crash loop.
    pub force: bool,
}

fn err(code: EnsureCode, msg: impl Into<String>) -> EnsureLine {
    EnsureLine { retry_ms: Some(if code.leads_to_fallback() { 0 } else { 250 }), ..EnsureLine::error(code, msg) }
}

/// Creates/checks the private directories of `paths` (§8.2): `~/.cache/gleisdreieck` and the run directory, the
/// state directory and its sub-directories.
pub fn prepare_dirs(paths: &DaemonPaths, uid: u32) -> Result<(), DirError> {
    let from = paths.private_parents.first().cloned().unwrap_or_else(|| paths.run_dir.clone());
    dirs::ensure_private_chain(&paths.run_dir, &from, uid)?;
    dirs::ensure_private_chain(&paths.state_dir, &dirs::state_private_root(&paths.state_dir), uid)?;
    for sub in ["log", "jobs", "index", "bep", "runs", "shards", "data"] {
        dirs::ensure_private(&paths.state_dir.join(sub), uid)?;
    }
    Ok(())
}

/// Paths for `env` and the canonical workspace (network-home check on `~/.cache` or `~`).
pub fn paths_for(env: &Env, ws: &Path) -> Result<DaemonPaths, ConfigError> {
    let cache = Path::new(&env.home).join(".cache");
    let probe = if cache.exists() { cache } else { Path::new(&env.home).to_path_buf() };
    DaemonPaths::compute(env, ws, crate::sys::is_network_fs(&probe))
}

/// Maps a configuration error to its line.
pub fn config_error(e: &ConfigError) -> EnsureLine {
    match e {
        ConfigError::NoWorkspace(_) => err(EnsureCode::NoWorkspace, e.to_string()),
        ConfigError::PathTooLong { limit, .. } => {
            EnsureLine { limit: Some(*limit), ..err(EnsureCode::PathTooLong, e.to_string()) }
        }
        ConfigError::NoHome => err(EnsureCode::BadArgs, e.to_string()),
    }
}

/// `ensure` (engine side). Returns the line to print; exit code 0 when `ok`, else 3.
pub fn ensure(env: &Env, a: &EnsureArgs) -> EnsureLine {
    let budget = if a.deadline_ms == 0 { DEADLINE_MS } else { a.deadline_ms.min(DEADLINE_MS) };
    let deadline = Instant::now() + Duration::from_millis(u64::from(budget));
    if a.project.is_empty() {
        return err(EnsureCode::BadArgs, "missing --project");
    }
    let ws = match resolve_workspace(Path::new(&a.project)) {
        Ok(w) => w,
        Err(e) => return config_error(&e),
    };
    let paths = match paths_for(env, &ws) {
        Ok(p) => p,
        Err(e) => return config_error(&e),
    };
    if let Err(e) = prepare_dirs(&paths, crate::sys::getuid()) {
        return err(EnsureCode::UnsafeDir, e.to_string());
    }
    let now = crate::config::now_ms();
    if a.force {
        crashloop::clear(&paths.state_dir);
    } else if crashloop::in_loop(&paths.state_dir, now) {
        return err(
            EnsureCode::CrashLoop,
            format!(
                "the daemon exited abnormally {} times in 10 minutes; see {}",
                crashloop::recent(&paths.state_dir, now).len(),
                paths.log_file().display()
            ),
        );
    }
    // 3. A running daemon answers.
    if let Some(line) = probe(&paths, a, deadline, false) {
        return line;
    }
    // 4. The lock.
    let lf = match lock::open(&paths.lock) {
        Ok(f) => f,
        Err(e) => return err(EnsureCode::LockFailed, format!("{}: {e}", paths.lock.display())),
    };
    let host = env.host_id();
    match lock::try_lock(&lf) {
        Err(e) => err(EnsureCode::LockFailed, format!("{}: {e}", paths.lock.display())),
        Ok(lock::TryLock::Held) => {
            if let Some(c) = lock::read_content(&paths.lock).filter(|c| lock::names_other_host(c, &host)) {
                return other_host(&c.host_id);
            }
            drop(lf);
            wait_for_server(&paths, a, deadline, None, false)
        }
        Ok(lock::TryLock::Acquired) => {
            if let Some(c) = lock::read_content(&paths.lock).filter(|c| lock::names_other_host(c, &host)) {
                return other_host(&c.host_id);
            }
            // Only now, under the lock, may a stale socket go.
            let _ = std::fs::remove_file(&paths.socket);
            let child = match spawn_server(env, &paths, a, &lf) {
                Ok(c) => c,
                Err(e) => return err(EnsureCode::LockFailed, format!("starting the daemon: {e}")),
            };
            // The child holds the lock through its fd 3 now.
            drop(lf);
            wait_for_server(&paths, a, deadline, Some(child), true)
        }
    }
}

fn other_host(host: &str) -> EnsureLine {
    EnsureLine {
        host: Some(host.to_string()),
        ..err(
            EnsureCode::OtherHost,
            format!("the workspace daemon runs on another machine ({host}) that shares this home directory"),
        )
    }
}

/// Polls the socket every 20 ms until the deadline; watches the started child for an early death.
fn wait_for_server(
    paths: &DaemonPaths,
    a: &EnsureArgs,
    deadline: Instant,
    mut child: Option<Child>,
    started: bool,
) -> EnsureLine {
    loop {
        if let Some(line) = probe(paths, a, deadline, started) {
            return line;
        }
        if let Some(c) = child.as_mut()
            && let Ok(Some(status)) = c.try_wait()
        {
            let pid = c.id();
            let tail = super::log::tail(&paths.log_file(), 400);
            crashloop::record(&paths.state_dir, pid, crate::config::now_ms(), &format!("{status}; log: {tail}"));
            if crashloop::in_loop(&paths.state_dir, crate::config::now_ms()) {
                return err(
                    EnsureCode::CrashLoop,
                    format!("the daemon keeps exiting ({status}); see {}", paths.log_file().display()),
                );
            }
            child = None;
        }
        if Instant::now() + POLL >= deadline {
            return err(EnsureCode::Starting, "the daemon is starting");
        }
        std::thread::sleep(POLL);
    }
}

/// Connects and says `hello`; `Some(line)` when a daemon answered (ok or a definitive error).
fn probe(paths: &DaemonPaths, a: &EnsureArgs, deadline: Instant, started: bool) -> Option<EnsureLine> {
    let mut c = Client::connect(&paths.socket).ok()?;
    let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(50));
    let client = if a.client.is_empty() { "gleisdreieckd-ensure" } else { a.client.as_str() };
    let id = c.send::<methods::HelloM>(&hello(client)).ok()?;
    let reply = match c.wait_reply(id, left).and_then(|f| Client::decode::<methods::HelloM>(&f)) {
        Ok((_, r)) => r,
        Err(ClientError::Rpc(e)) if e.code == ErrorCode::Version => {
            return Some(err(EnsureCode::Incompatible, format!("the running daemon refused this engine: {}", e.msg)));
        }
        Err(_) => return None,
    };
    let want = a.proto.unwrap_or(PROTO.major);
    if !ensure_compatible(want, reply.proto) {
        let side = if reply.proto.major > want { "the plugin" } else { "the daemon (gleisdreieckd)" };
        return Some(err(
            EnsureCode::Incompatible,
            format!(
                "the running daemon speaks protocol {}.{}, the plugin {want}.x; update {side}",
                reply.proto.major, reply.proto.minor
            ),
        ));
    }
    let state_dir = paths.state_dir.to_string_lossy().to_string();
    if reply.daemon.state_dir != state_dir {
        return Some(EnsureLine {
            pid: Some(reply.daemon.pid),
            state_dir: Some(reply.daemon.state_dir.clone()),
            ..err(
                EnsureCode::AlreadyRunning,
                format!(
                    "a daemon for this workspace already runs with state directory {} (this one would use {state_dir})",
                    reply.daemon.state_dir
                ),
            )
        });
    }
    let alias = c
        .call_meta::<methods::RootAlias>(&methods::RootAliasParams { project_root: a.project.clone() }, left)
        .ok()
        .map(|(_, r)| r.alias);
    Some(EnsureLine {
        ok: true,
        socket: Some(paths.socket.to_string_lossy().to_string()),
        alias,
        workspace: Some(reply.daemon.workspace),
        pid: Some(reply.daemon.pid),
        version: Some(reply.daemon.version),
        proto: Some(reply.proto),
        started: Some(started),
        upgrade_pending: Some(reply.daemon.upgrade_pending),
        ..Default::default()
    })
}

fn hello(client: &str) -> gd_proto::Hello {
    gd_proto::Hello {
        proto: PROTO,
        client: gd_proto::ClientInfo {
            kind: ClientKind::Cli,
            version: client.to_string(),
            build_id: crate::config::BUILD_ID.to_string(),
            api: String::new(),
            instance: format!("ensure-{}", std::process::id()),
        },
        ..Default::default()
    }
}

/// Starts `serve --from-ensure --lock-fd 3` detached (§3.3 step 4).
fn spawn_server(env: &Env, paths: &DaemonPaths, a: &EnsureArgs, lock: &std::fs::File) -> std::io::Result<Child> {
    let exe = std::env::current_exe()?;
    let log = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(paths.log_file())?
    };
    let mut cmd = Command::new(exe);
    cmd.arg("serve").arg("--workspace").arg(&paths.workspace).args(["--from-ensure", "--lock-fd", "3"]);
    if paths.alias_for(&a.project).is_some() {
        cmd.args(["--alias", &a.project]);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(log)).current_dir(&paths.state_dir);
    for k in STRIPPED_ENV {
        cmd.env_remove(k);
    }
    if let Some(l) = &env.launcher {
        cmd.env("GLEISDREIECK_LAUNCHER", l);
    }
    let toml_env = match DaemonToml::load(&paths.config_file) {
        Ok(t) => t.env,
        Err(e) => {
            super::log::line(&format!("ensure: {e}"));
            Default::default()
        }
    };
    crate::config::apply_allocator_env(&mut cmd, &toml_env);
    cmd.envs(&toml_env);
    crate::sys::spawn_detached(&mut cmd, lock)
}
