//! Per-root mode selection (docs/DESIGN-v3-daemon.md §3.2, §3.3, §3.6, §3.7, §7.2): socket candidates, pipelined
//! `hello{resume}` + `root.open`, `ensure` started with `process.start` from ticks and polled with `wait(0)`, backoff,
//! reconnect, crash-loop detection, and the transitions between the local engine and the daemon.
//!
//! ```text
//! adoption / activate / re-probe:
//!   engine = inIde → Fallback(Forced);  Windows → Fallback(Windows);  no ipc grant → Fallback(NoIpcGrant)
//!   connect ok → hello + root.open (pipelined) → Daemon (when root.open answers)
//!   connect fails: process grant → Ensuring (ensure from the next tick; starting/lock_failed/no JSON/host kill →
//!                  stay Ensuring with backoff 250 ms, 1 s, 2 s, 4 s …; fallback codes → Fallback(code))
//!                  start error "…not found on PATH when this permission was allowed…" → Fallback(Unpinned) when a
//!                  daemon was seen (installed after the grant), else Fallback(NotOnPath)
//!                  start error "changed since it was approved" → Fallback(PinChanged)
//!                  start error: the approved file is missing → Fallback(NotInstalled)
//!                  (commands that submit a job while this is pending start `ensure` at once and are queued until
//!                  the decision when it is still pending, see `daemon::submit_pending`)
//!                  no process grant → Fallback(NoProcessGrant)
//! Daemon → dead connection → Reconnecting (1, 2, 4 … 60 s; ensure after the 2nd failure);
//!          3 deaths within 10 min or crash_loop → Fallback(CrashLoop)
//! engine = daemon: never Fallback — the root stays editor-only (local engine closed) with an error status.
//! ```

use super::client::{Client, Purpose};
use super::conn::{DaemonConn, Dead, IpcBudget};
use super::messages;
use super::sys::{self, EnsureChild};
use crate::state::{FallbackReason, Gleisdreieck, Mode, UpdateSide};
use gd_proto::ensure::{EnsureCode, EnsureLine};
use gd_proto::methods as m;
use gd_proto::{PROTO, paths};
use openidea_plugin::{Error, host};

/// The `process:` grant of the launcher.
pub const PROCESS_GRANT: &str = "process:gleisdreieck-daemon";
/// Host error text of an unpinned `process:` grant (`_ref/openidea/crates/ide-host/src/plugins/api.rs:1532-1540`).
pub const UNPINNED_TEXT: &str = "was not found on PATH when this permission was allowed";
/// Host error text of a changed pinned program.
pub const PIN_CHANGED_TEXT: &str = "changed since it was approved";
/// `ensure` retry delays (§7.2): 250 ms, 1 s, 2 s, 4 s … (capped).
pub const ENSURE_BACKOFF_MS: [u64; 8] = [250, 1000, 2000, 4000, 8000, 16_000, 32_000, 60_000];
/// Reconnect delays: 1, 2, 4 … 60 s.
pub const RECONNECT_MAX_MS: u64 = 60_000;
/// Connection deaths within [`CRASH_WINDOW_MS`] that make a crash loop.
pub const CRASH_DEATHS: usize = 3;
/// Crash-loop window (10 min).
pub const CRASH_WINDOW_MS: u64 = 600_000;
/// A launched `ensure` that has not exited after this long is killed and retried (its own deadline is 3 s).
pub const ENSURE_KILL_MS: u64 = 5_000;
/// The handshake must complete within this time after `connect`.
pub const HELLO_TIMEOUT_MS: u64 = 3_000;
/// Fallback roots re-probe at most this often from ticks (§7.2 "≤ once per 10 min").
pub const REPROBE_MS: u64 = 600_000;
/// Start failures of `ensure` (other than the pin texts) before the root falls back.
pub const START_FAILURES: u32 = 5;

/// Setting `engine` (§9.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EngineSetting {
    /// Daemon when reachable, else the local engine.
    #[default]
    Auto,
    /// Daemon only (never the local engine).
    Daemon,
    /// The local engine only.
    InIde,
}

impl EngineSetting {
    /// From the setting's value.
    pub fn parse(v: Option<&str>) -> Self {
        match v {
            Some("daemon") => EngineSetting::Daemon,
            Some("inIde") => EngineSetting::InIde,
            _ => EngineSetting::Auto,
        }
    }
}

/// The v3 settings of §9.3 (read in window-bound calls).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V3Settings {
    /// `engine`.
    pub engine: EngineSetting,
    /// `daemonIdleExitMinutes`.
    pub idle_exit_min: u32,
    /// `largeRepoTargets`.
    pub large_repo_targets: u64,
    /// `targetShardSize`.
    pub target_shard_size: u32,
    /// `analysisOnOpen`.
    pub analysis_on_open: String,
    /// `allowBazelShutdown`.
    pub allow_bazel_shutdown: String,
    /// `indexExternalRepos` (`onDemand` = true).
    pub index_external_repos: bool,
    /// `queryServer`.
    pub query_server: String,
    /// `daemonUpdate` = `ask` | `auto` | `never` (0.2.2): what to do when gleisdreieck-daemon is older than the plugin.
    pub daemon_update: String,
}

impl Default for V3Settings {
    fn default() -> Self {
        V3Settings {
            engine: EngineSetting::Auto,
            idle_exit_min: 30,
            large_repo_targets: 100_000,
            target_shard_size: 1_000,
            analysis_on_open: "ask".into(),
            allow_bazel_shutdown: "ask".into(),
            index_external_repos: true,
            query_server: "auto".into(),
            daemon_update: "ask".into(),
        }
    }
}

fn enum_setting(key: &str, allowed: &[&str], into: &mut String) {
    if let Some(v) = host::setting_string(key)
        && allowed.contains(&v.as_str())
    {
        *into = v;
    }
}

fn int_setting(key: &str, min: f64, max: f64) -> Option<f64> {
    host::setting_number(key).filter(|n| n.is_finite()).map(|n| n.clamp(min, max).trunc())
}

/// Reads the §9.3 keys as the host resolves them for this call (invalid values keep the default).
pub fn read_v3_settings() -> V3Settings {
    let mut s =
        V3Settings { engine: EngineSetting::parse(host::setting_string("engine").as_deref()), ..Default::default() };
    if let Some(n) = int_setting("daemonIdleExitMinutes", 5.0, 1440.0) {
        s.idle_exit_min = n as u32;
    }
    if let Some(n) = int_setting("largeRepoTargets", 1000.0, 1e12) {
        s.large_repo_targets = n as u64;
    }
    if let Some(n) = int_setting("targetShardSize", 100.0, 10_000.0) {
        s.target_shard_size = n as u32;
    }
    enum_setting("analysisOnOpen", &["off", "ask", "auto"], &mut s.analysis_on_open);
    enum_setting("allowBazelShutdown", &["never", "ask", "always"], &mut s.allow_bazel_shutdown);
    let mut ext = String::new();
    enum_setting("indexExternalRepos", &["onDemand", "never"], &mut ext);
    if ext == "never" {
        s.index_external_repos = false;
    }
    enum_setting("queryServer", &["auto", "main", "separate"], &mut s.query_server);
    enum_setting("daemonUpdate", &["ask", "auto", "never"], &mut s.daemon_update);
    s
}

struct EnsureRun {
    child: Box<dyn EnsureChild>,
    started_ms: u64,
    stdout: String,
}

/// A root's link to its daemon client (`ProjectUi::daemon`).
#[derive(Default)]
pub struct RootLink {
    /// v3 settings of the root.
    pub v3: V3Settings,
    /// The client serving the root (probe connection until the handshake is done).
    pub client: Option<Client>,
    /// When the current connection was made (ms since the epoch).
    pub connected_ms: u64,
    /// `root.open` was answered.
    pub opened: bool,
    /// The daemon's view of the root.
    pub state: Option<gd_proto::RootState>,
    ensure: Option<EnsureRun>,
    /// Retry counter of the current phase (ensure / reconnect).
    pub attempt: u32,
    /// Start failures of `ensure`.
    pub start_failures: u32,
    /// Next attempt not before (ms since the epoch).
    pub next_ms: u64,
    /// Connection deaths (ms) within the crash window.
    pub deaths: Vec<u64>,
    /// The local engine's project is closed (the daemon serves the root, or is supposed to).
    pub local_closed: bool,
    /// Last re-probe of a fallback root (ms).
    pub last_reprobe_ms: u64,
    /// Newest `Status.busy`.
    pub busy: bool,
    /// When the daemon last reported busy (ms).
    pub last_busy_ms: u64,
    /// `daemon-stop` was used: no automatic restart until `daemon-connect`.
    pub stopped: bool,
    /// The next `ensure` adds `--force` (`daemon-restart`).
    pub force_ensure: bool,
    /// `daemon-log` paging offset.
    pub log_offset: u64,
    /// The Bazel-program warning was shown.
    pub bazel_warned: bool,
    /// The fallback reason whose notice was shown in this instance.
    pub noticed: Option<String>,
    /// A connect found a daemon socket that refused the connection (a daemon ran here: it is installed).
    pub socket_seen: bool,
    /// Job requests of commands issued while the engine decision was pending (`Probing`/`Ensuring` with the local
    /// engine closed), submitted to the daemon or the local engine once the decision is made (≤ [`MAX_QUEUED`]).
    pub queued: Vec<gd_engine::Request>,
}

/// Most job requests queued while the engine decision is pending (repeated requests are kept once).
pub const MAX_QUEUED: usize = 8;

impl std::fmt::Debug for RootLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RootLink")
            .field("v3", &self.v3)
            .field("client", &self.client.is_some())
            .field("opened", &self.opened)
            .field("ensuring", &self.ensure.is_some())
            .field("attempt", &self.attempt)
            .field("next_ms", &self.next_ms)
            .field("local_closed", &self.local_closed)
            .finish()
    }
}

/// The link of `root` (created on first use).
pub fn link<'a>(p: &'a mut Gleisdreieck, root: &str) -> &'a mut RootLink {
    p.roots.entry(root.to_string()).or_default().daemon.get_or_insert_with(RootLink::default)
}

/// The mode of `root` (`Probing` for unknown roots).
pub fn mode(p: &Gleisdreieck, root: &str) -> Mode {
    p.roots.get(root).map(|u| u.mode.clone()).unwrap_or_default()
}

fn set_mode(p: &mut Gleisdreieck, root: &str, m: Mode) {
    p.roots.entry(root.to_string()).or_default().mode = m;
}

/// Whether the host path style is Windows (`C:\…`, `\\server\…`).
pub fn is_windows_root(root: &str) -> bool {
    root.starts_with("\\\\") || root.as_bytes().get(1) == Some(&b':')
}

/// The `ipc:` grants (either form) are present.
pub fn has_ipc_grant(p: &Gleisdreieck) -> bool {
    p.caps.has(paths::IPC_GRANT) || p.caps.has(paths::IPC_GRANT_XDG)
}

/// Socket names to try for `root` (§3.2): the `$XDG_RUNTIME_DIR` form when that grant exists (Linux), the
/// `~/.cache` form of the root's own hash, then those of the workspace root `bazel info workspace` reported, if any.
pub fn socket_candidates(p: &Gleisdreieck, root: &str) -> Vec<String> {
    let xdg = p.caps.has(paths::IPC_GRANT_XDG);
    let mut out = paths::socket_candidates(root, xdg);
    if let Some(ws) = p.engine.project(root).and_then(|s| s.workspace_root.clone())
        && ws != root
    {
        for c in paths::socket_candidates(&ws, xdg) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

fn persisted_roots_key() -> &'static str {
    "v3/daemon/roots"
}

fn resume_key(w12: &str) -> String {
    format!("v3/daemon/{w12}/resume")
}

// ------------------------------------------------------------------------------------- deferred storage writes
//
// A host `storage.set` costs 5–60 ms (it is written through to disk) and runs on the plugin's one thread: every editor
// call queued meanwhile waits (gate G2-1/G2-2: the connect tick wrote the roots list and the resume token, 50–85 ms in
// one tick; during T2 every tick with new events wrote the resume token). Writes of this module are therefore queued
// (latest value per key wins) and flushed by ticks, at most one key per tick and one write per
// [`STORE_FLUSH_GAP_MS`], in a pause of the editor providers. Reads see queued values first, and a value read from or
// written to the host is remembered, so writing it again costs nothing. A value still queued when the instance goes
// away is lost; the next instance then connects without resuming (a fresh session) or re-arms one root less — never
// wrong, and the ticks that follow a connection flush it within seconds.
//
// The resume token is written only when its session or token changes (a new session), not when only its resume point
// `after` moves (gate G4-5: during T2 that was one 24–37 ms write every 10 s at R1M). A lagging `after` costs nothing:
// the daemon drops the events a session acknowledged (every `events.poll` acknowledges up to its `after`), and a new
// instance polls from 0 with empty caches, so it receives exactly the events the daemon still holds either way.

/// Least time between two deferred storage writes (ms).
pub const STORE_FLUSH_GAP_MS: u64 = 10_000;
/// A deferred write waits for a pause of the editor providers this long (a write took 25–91 ms on the plugin's thread
/// while T2 ran at R1M; gate G3-4) …
pub const EDITOR_QUIET_MS: u64 = 1_000;
/// … but not longer than this after it was queued.
pub const STORE_MAX_DEFER_MS: u64 = 60_000;
/// Least time between two deferred host writes of any kind (storage values here, the run-config cache file in
/// `run::configs`): one tick never makes two of them, and the ticks of several roots do not stack theirs (gate G4-5:
/// one R1M tick spent 37.5 ms in a storage write, the tick 5 s earlier 25.3 ms in a cache-file write).
pub const WRITE_SPACING_MS: u64 = 2_000;

thread_local! {
    /// When the last deferred host write was made (ms; 0 = none yet).
    static LAST_DEFERRED_WRITE_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether a deferred host write queued at `queued_ms` may be made by this tick: the editor providers paused for
/// [`EDITOR_QUIET_MS`] (or it waited [`STORE_MAX_DEFER_MS`]), and no other deferred write was made within
/// [`WRITE_SPACING_MS`].
pub fn deferred_write_due(queued_ms: u64) -> bool {
    let now = sys::now_ms();
    let last = LAST_DEFERRED_WRITE_MS.with(std::cell::Cell::get);
    if last != 0 && now.saturating_sub(last) < WRITE_SPACING_MS {
        return false;
    }
    crate::prof::editor_quiet(EDITOR_QUIET_MS) || now.saturating_sub(queued_ms) >= STORE_MAX_DEFER_MS
}

/// Records that a deferred host write (or the read that replaced one) was just made.
pub fn note_deferred_write() {
    LAST_DEFERRED_WRITE_MS.with(|l| l.set(sys::now_ms().max(1)));
}

#[derive(Default)]
struct Stores {
    pending: std::collections::BTreeMap<String, String>,
    /// The value each key was last written with (or read as), to skip writes that change nothing.
    known: std::collections::BTreeMap<String, String>,
    last_flush_ms: u64,
    /// When the oldest value still queued was queued (ms; 0 = nothing queued).
    queued_since_ms: u64,
}

thread_local! {
    static STORES: std::cell::RefCell<Stores> = std::cell::RefCell::new(Stores::default());
}

fn stored(key: &str) -> Option<String> {
    if let Some(v) = STORES.with(|s| s.borrow().pending.get(key).cloned()) {
        return Some(v);
    }
    if let Some(v) = STORES.with(|s| s.borrow().known.get(key).cloned()) {
        return Some(v);
    }
    crate::prof::host_read();
    let v = host::storage::get(key).ok().flatten()?;
    STORES.with(|s| s.borrow_mut().known.insert(key.to_string(), v.clone()));
    Some(v)
}

/// Queues `key = value` for a later tick (nothing when that is the value already stored or queued).
fn store_later(key: &str, value: String) {
    STORES.with(|s| {
        let mut s = s.borrow_mut();
        if s.known.get(key) == Some(&value) {
            s.pending.remove(key);
        } else {
            if s.pending.is_empty() {
                s.queued_since_ms = sys::now_ms().max(1);
            }
            s.pending.insert(key.to_string(), value);
        }
    });
}

fn store_now(key: &str, value: &str) {
    STORES.with(|s| {
        let mut s = s.borrow_mut();
        s.pending.remove(key);
        s.known.insert(key.to_string(), value.to_string());
    });
    crate::prof::host_write();
    let _ = host::storage::set(key, value);
}

/// Whether deferred writes wait for a tick.
pub fn stores_pending() -> bool {
    STORES.with(|s| !s.borrow().pending.is_empty())
}

/// Writes one queued value when [`STORE_FLUSH_GAP_MS`] passed since the last write and the editor providers paused
/// for [`EDITOR_QUIET_MS`] (or the value waited [`STORE_MAX_DEFER_MS`]) and no other deferred host write was made
/// within [`WRITE_SPACING_MS`] (`all`: every queued value, now — for calls
/// that end a session, never for ticks).
pub fn flush_stores(all: bool) {
    let now = sys::now_ms();
    loop {
        let next = STORES.with(|s| {
            let mut s = s.borrow_mut();
            if !all && now.saturating_sub(s.last_flush_ms) < STORE_FLUSH_GAP_MS && s.last_flush_ms != 0 {
                return None;
            }
            if !all && !s.pending.is_empty() && !deferred_write_due(s.queued_since_ms) {
                return None;
            }
            let key = s.pending.keys().next().cloned()?;
            let value = s.pending.remove(&key)?;
            s.last_flush_ms = now.max(1);
            if s.pending.is_empty() {
                s.queued_since_ms = 0;
            } else {
                s.queued_since_ms = now.max(1);
            }
            Some((key, value))
        });
        let Some((key, value)) = next else { return };
        store_now(&key, &value);
        note_deferred_write();
        if !all {
            return;
        }
    }
}

/// Drops the queued writes (tests: an instance that goes away before its ticks flushed them).
#[cfg(test)]
pub fn forget_pending_stores() {
    STORES.with(|s| *s.borrow_mut() = Stores::default());
    LAST_DEFERRED_WRITE_MS.with(|l| l.set(0));
}

/// Roots that were in daemon mode when the instance went away (re-armed by `activate`, F-m1).
pub fn persisted_roots() -> Vec<String> {
    stored(persisted_roots_key()).and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok()).unwrap_or_default()
}

fn persist_roots(p: &Gleisdreieck) {
    let roots: Vec<&String> = p
        .roots
        .iter()
        .filter(|(_, u)| matches!(u.mode, Mode::Daemon | Mode::Reconnecting { .. }))
        .map(|(r, _)| r)
        .take(8)
        .collect();
    if let Ok(t) = serde_json::to_string(&roots) {
        store_later(persisted_roots_key(), t);
    }
}

/// The stored resume token of a workspace daemon (survives instance reclaim, §4.3).
pub fn stored_resume(w12: &str) -> Option<gd_proto::Resume> {
    stored(&resume_key(w12)).and_then(|t| serde_json::from_str(&t).ok())
}

/// Stores the resume token now.
pub fn store_resume(w12: &str, r: &gd_proto::Resume) {
    if let Ok(t) = serde_json::to_string(r) {
        store_now(&resume_key(w12), &t);
    }
}

/// Queues the resume token for a later tick when its session or token differs from the one stored or queued (a new
/// session); a token that differs only in its resume point `after` is not written (see the module notes above).
pub fn store_resume_later(w12: &str, r: &gd_proto::Resume) {
    let key = resume_key(w12);
    let current = STORES.with(|s| {
        let s = s.borrow();
        s.pending.get(&key).or_else(|| s.known.get(&key)).cloned()
    });
    // (Not read from the host here: the connect that led to this handshake read the token, and it is remembered.)
    let current = current.and_then(|t| serde_json::from_str::<gd_proto::Resume>(&t).ok());
    if current.is_some_and(|c| c.session == r.session && c.token == r.token) {
        return;
    }
    if let Ok(t) = serde_json::to_string(r) {
        store_later(&key, t);
    }
}

thread_local! {
    static INSTANCE: std::cell::OnceCell<String> = const { std::cell::OnceCell::new() };
}

fn instance_id() -> String {
    INSTANCE.with(|c| c.get_or_init(|| format!("{:x}-{:x}", sys::now_ms(), sys::mono_us())).clone())
}

/// The `hello` of this plugin (`resume` from host storage when known).
pub fn hello_params(resume: Option<gd_proto::Resume>, idle_exit_min: u32) -> gd_proto::Hello {
    gd_proto::Hello {
        proto: PROTO,
        client: gd_proto::ClientInfo {
            kind: gd_proto::ClientKind::Plugin,
            version: env!("CARGO_PKG_VERSION").to_string(),
            // One rule for both sides (gd_proto::BUILD_ID, §4.11 proto 0.x): the daemon compares it verbatim.
            build_id: gd_proto::BUILD_ID.to_string(),
            api: "openidea/1.21".to_string(),
            instance: instance_id(),
        },
        resume,
        idle_exit_min,
        push: false,
    }
}

/// The `root.open` parameters of `root` (trust, grants, settings, `meta.written`).
pub fn root_open_params(p: &mut Gleisdreieck, root: &str) -> gd_proto::RootOpen {
    let settings = crate::events::settings_of(p, root);
    let v3 = link(p, root).v3.clone();
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    let trusted = gd_engine::HostIo::trusted(&io, root);
    let written = super::events::written_of(&mut io, root);
    let h = gd_engine::persist::root_hash(root);
    let pv_override = host::storage::get(&gd_engine::persist::keys::pv(&h)).ok().flatten();
    let recent = host::storage::get(&gd_engine::persist::keys::recent(&h))
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default();
    gd_proto::RootOpen {
        root: root.to_string(),
        trusted,
        grants: gd_proto::Grants {
            bazel: p.caps.has("process:bazel"),
            bazelisk: p.caps.has("process:bazelisk"),
            project_write: p.caps.has("project.write"),
            run_output: p.caps.has("run.output"),
        },
        settings: gd_proto::WireSettings {
            bazel_program: settings.program.clone(),
            sync_on_open: settings.sync_on_open.clone(),
            info_source: settings.info_source.clone(),
            build_on_sync: settings.build_on_sync,
            auto_sync: settings.auto_sync.clone(),
            write_eclipse: settings.write_eclipse,
            write_pyright: settings.write_pyright,
            test_output: settings.test_output.clone(),
            extra_flags: settings.extra_flags.clone(),
            sync_flags: Vec::new(),
            java_debug_port: settings.java_debug_port,
            max_run_configs: u32::try_from(settings.max_run_configs).unwrap_or(u32::MAX),
            project_view_file: settings.project_view_file.clone(),
            file_notes: settings.file_notes,
            generated_sources: settings.generated_sources.clone(),
            library_jars: settings.library_jars.clone(),
            engine: match v3.engine {
                EngineSetting::Auto => "auto",
                EngineSetting::Daemon => "daemon",
                EngineSetting::InIde => "inIde",
            }
            .to_string(),
            idle_exit_min: v3.idle_exit_min,
            large_repo_targets: v3.large_repo_targets,
            target_shard_size: v3.target_shard_size,
            analysis_on_open: v3.analysis_on_open.clone(),
            allow_bazel_shutdown: v3.allow_bazel_shutdown.clone(),
            index_external_repos: v3.index_external_repos,
            query_server: v3.query_server.clone(),
            recent,
        },
        pv_override,
        written,
    }
}

/// An existing client whose daemon workspace contains `root` (a second root of the same workspace, §3.8).
fn client_for(p: &Gleisdreieck, root: &str) -> Option<Client> {
    p.daemons
        .values()
        .find(|c| {
            c.with(|core| {
                core.ready()
                    && core.hello.as_ref().is_some_and(|h| {
                        let ws = h.daemon.workspace.trim_end_matches('/');
                        root == ws || root.starts_with(&format!("{ws}/"))
                    })
            })
        })
        .cloned()
}

/// Sends `root.open` for `root` on `client` (queued within the credit).
fn send_root_open(p: &mut Gleisdreieck, root: &str, client: &Client, budget: &mut IpcBudget) -> bool {
    let params = root_open_params(p, root);
    client.with(|c| c.send::<m::RootOpenM>(&params, Purpose::RootOpen(root.to_string()), budget).is_ok())
}

/// Connects `root` (§3.2): reuse a client of the same workspace, else try the socket candidates and pipeline
/// `hello{resume}` + `root.open` in one write. Returns whether a connection is in use.
pub fn try_connect(p: &mut Gleisdreieck, root: &str, budget: &mut IpcBudget) -> bool {
    let _prof = crate::prof::span("b.try_connect");
    if let Some(c) = client_for(p, root) {
        let l = link(p, root);
        l.client = Some(c.clone());
        l.opened = false;
        l.connected_ms = sys::now_ms();
        return send_root_open(p, root, &c, budget);
    }
    let net = sys::net();
    for name in socket_candidates(p, root) {
        let start = net.now_us();
        let r = net.connect(&name);
        budget.charge(net.now_us().saturating_sub(start));
        let t = match r {
            Ok(t) => t,
            Err(e) => {
                if e.to_string().to_ascii_lowercase().contains("refused") {
                    link(p, root).socket_seen = true;
                }
                continue;
            }
        };
        let client = Client::new(DaemonConn::new(t));
        // The resume token is per workspace daemon: the candidate's hash is that workspace's `w12` when the
        // candidate is the workspace socket or a known alias; a wrong token is answered `resumed: false`.
        let key = name.rsplit('/').next().and_then(|n| n.strip_suffix(paths::SOCKET_SUFFIX)).unwrap_or("").to_string();
        let resume = stored_resume(&key).or_else(|| p.daemons.keys().find_map(|k| stored_resume(k)));
        let idle = link(p, root).v3.idle_exit_min;
        let hello = hello_params(resume, idle);
        let ok = client.with(|c| c.send::<m::HelloM>(&hello, Purpose::Hello, budget).is_ok());
        if !ok {
            continue;
        }
        let l = link(p, root);
        l.client = Some(client.clone());
        l.opened = false;
        l.connected_ms = sys::now_ms();
        if send_root_open(p, root, &client, budget) {
            return true;
        }
    }
    false
}

/// Starts `gleisdreieck-daemon ensure` (§3.3; only from ticks and commands). Returns `Err(reason)` when the root must
/// fall back.
pub fn start_ensure(p: &mut Gleisdreieck, root: &str) -> Result<(), FallbackReason> {
    let force = std::mem::take(&mut link(p, root).force_ensure);
    let mut argv = gd_proto::ensure::argv(
        root,
        PROTO.major,
        concat!("openidea/", env!("CARGO_PKG_VERSION")),
        gd_proto::ensure::DEADLINE_MS,
    );
    if force {
        argv.push("--force".to_string());
    }
    match sys::net().start_ensure(&argv) {
        Ok(child) => {
            let l = link(p, root);
            l.ensure = Some(EnsureRun { child, started_ms: sys::now_ms(), stdout: String::new() });
            l.start_failures = 0;
            Ok(())
        }
        Err(e) => {
            let text = e.to_string();
            if text.contains(UNPINNED_TEXT) {
                // The host cannot tell "not installed" from "installed after the grant" (the grant pins nothing in
                // both cases). Only a daemon seen before says it is installed.
                return Err(if daemon_seen(p, root) { FallbackReason::Unpinned } else { FallbackReason::NotOnPath });
            }
            if text.contains(PIN_CHANGED_TEXT) {
                return Err(FallbackReason::PinChanged);
            }
            match e {
                // The approved file is gone (uninstalled): `<path>: No such file or directory (os error 2)`.
                Error::Denied(_) if missing_file(&text) => Err(FallbackReason::NotInstalled),
                Error::Denied(_) => Err(FallbackReason::NoProcessGrant),
                Error::NotFound(_) => Err(FallbackReason::NotInstalled),
                _ if missing_file(&text) => Err(FallbackReason::NotInstalled),
                _ => {
                    let l = link(p, root);
                    l.start_failures += 1;
                    if l.start_failures >= START_FAILURES {
                        Err(FallbackReason::Other(format!("cannot start gleisdreieck-daemon: {text}")))
                    } else {
                        Ok(())
                    }
                }
            }
        }
    }
}

/// Whether a host error text says that a file is missing.
fn missing_file(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("not found") || t.contains("no such file") || t.contains("os error 2)")
}

/// Whether there is evidence that gleisdreieck-daemon is installed on this machine: a daemon served a root of this
/// instance, a connect found a daemon socket, or a session with the daemon of `root` was stored (a daemon started by
/// the user or a service, before or without the `process:` grant).
pub fn daemon_seen(p: &Gleisdreieck, root: &str) -> bool {
    if !p.daemons.is_empty() || p.roots.get(root).and_then(|u| u.daemon.as_ref()).is_some_and(|l| l.socket_seen) {
        return true;
    }
    socket_candidates(p, root).iter().any(|name| {
        let key = name.rsplit('/').next().and_then(|n| n.strip_suffix(paths::SOCKET_SUFFIX)).unwrap_or("");
        !key.is_empty() && stored_resume(key).is_some()
    }) || persisted_roots().iter().any(|r| r == root)
}

/// The fallback reason of an `ensure` error code (`None` = stay Ensuring and retry).
pub fn reason_of(line: &EnsureLine) -> Option<FallbackReason> {
    let code = line.code?;
    if !code.leads_to_fallback() {
        return None;
    }
    Some(match code {
        EnsureCode::NoWorkspace => FallbackReason::NoWorkspace,
        EnsureCode::PathTooLong => FallbackReason::PathTooLong {
            limit: line.limit.unwrap_or(u32::try_from(paths::max_home_len()).unwrap_or(54)),
        },
        EnsureCode::UnsafeDir => FallbackReason::UnsafeDir,
        EnsureCode::CrashLoop => FallbackReason::CrashLoop,
        EnsureCode::Incompatible => FallbackReason::Incompatible {
            daemon: line.version.clone().unwrap_or_else(|| "?".into()),
            side: incompatible_side(line.proto),
        },
        EnsureCode::EngineMissing => FallbackReason::NotInstalled,
        EnsureCode::OtherHost => FallbackReason::OtherHost { host: line.host.clone().unwrap_or_default() },
        EnsureCode::AlreadyRunning => {
            FallbackReason::AlreadyRunning { state_dir: line.state_dir.clone().unwrap_or_default() }
        }
        _ => return None,
    })
}

/// Which side must be updated when the daemon speaks `theirs`.
pub fn incompatible_side(theirs: Option<gd_proto::ProtoVersion>) -> UpdateSide {
    match theirs {
        Some(v) if (v.major, v.minor) > (PROTO.major, PROTO.minor) => UpdateSide::Plugin,
        _ => UpdateSide::Daemon,
    }
}

/// Proto check of a `hello` reply (§4.11): 0.x = exact `major.minor`; from 1.0 the daemon serves N and N−1.
pub fn compatible(theirs: gd_proto::ProtoVersion) -> bool {
    if PROTO.major == 0 || theirs.major == 0 {
        theirs.major == PROTO.major && theirs.minor == PROTO.minor
    } else {
        theirs.major.abs_diff(PROTO.major) <= 1
    }
}

/// Backoff of attempt `n` (≥ 1) of the `ensure` phase.
pub fn ensure_backoff(n: u32) -> u64 {
    let i = (n.max(1) as usize - 1).min(ENSURE_BACKOFF_MS.len() - 1);
    ENSURE_BACKOFF_MS.get(i).copied().unwrap_or(60_000)
}

/// Backoff of reconnect attempt `n` (≥ 1): 1, 2, 4 … 60 s.
pub fn reconnect_backoff(n: u32) -> u64 {
    1000u64.saturating_mul(1u64 << n.saturating_sub(1).min(16)).min(RECONNECT_MAX_MS)
}

/// What polling a running `ensure` found.
#[derive(Debug, Clone, PartialEq)]
pub enum EnsurePoll {
    /// Still running.
    Running,
    /// No `ensure` is running.
    Idle,
    /// It ended with this line (`None` = no JSON line: retry).
    Done(Option<Box<EnsureLine>>),
}

/// Polls the running `ensure` with `wait(0)` (≤ 1 ms, D25); kills it after [`ENSURE_KILL_MS`].
pub fn poll_ensure(p: &mut Gleisdreieck, root: &str) -> EnsurePoll {
    let now = sys::now_ms();
    let l = link(p, root);
    let Some(run) = l.ensure.as_mut() else { return EnsurePoll::Idle };
    match run.child.wait0() {
        Ok((out, status)) => {
            run.stdout.push_str(&out);
            if run.stdout.len() > gd_proto::ensure::LINE_MAX * 4 {
                let cut = run.stdout.len() - gd_proto::ensure::LINE_MAX * 2;
                let cut = (cut..run.stdout.len()).find(|i| run.stdout.is_char_boundary(*i)).unwrap_or(run.stdout.len());
                run.stdout = run.stdout.split_off(cut);
            }
            if status.is_some() {
                let line = EnsureLine::parse(&run.stdout).map(Box::new);
                l.ensure = None;
                return EnsurePoll::Done(line);
            }
            if now.saturating_sub(run.started_ms) > ENSURE_KILL_MS {
                run.child.kill();
                l.ensure = None;
                return EnsurePoll::Done(None);
            }
            EnsurePoll::Running
        }
        Err(_) => {
            // The host killed it (window closed, reclaim): run `ensure` again later.
            l.ensure = None;
            EnsurePoll::Done(None)
        }
    }
}

/// Records a connection death of `root` and returns whether that makes a crash loop (§7.2).
pub fn note_death(p: &mut Gleisdreieck, root: &str) -> bool {
    let now = sys::now_ms();
    let l = link(p, root);
    l.deaths.retain(|t| now.saturating_sub(*t) < CRASH_WINDOW_MS);
    l.deaths.push(now);
    l.deaths.len() >= CRASH_DEATHS
}

/// Closes the local engine's project of `root` (Fallback → Daemon, §7.2): kills local jobs, drops the local index
/// from memory (its files stay for a later fallback) and takes the root out of the in-WASM warm-up.
///
/// Also called as soon as adoption chose the daemon path (`Probing`/`Ensuring`, gate G2-1): until `root.open` answers,
/// the local engine's ticks and the BUILD-index warm-up (one workspace-wide host glob per step, 50–500 ms on large
/// repositories) only produce work that the switch throws away, and every editor call queued behind them on the
/// plugin's one thread is late. A root that falls back reopens both ([`open_local`]); one still `Ensuring` after
/// [`LOCAL_GRACE_MS`] reopens the local engine meanwhile.
pub fn close_local(p: &mut Gleisdreieck, root: &str, ctx: &openidea_plugin::Invocation) {
    let _prof = crate::prof::span("b.close_local");
    skip_warm(p, root);
    if link(p, root).local_closed {
        return;
    }
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    let tick = p.engine.close_project(&mut io, root);
    let keep: Vec<gd_engine::Effect> =
        tick.effects.into_iter().filter(|e| matches!(e, gd_engine::Effect::Output { .. })).collect();
    crate::effects::apply(p, root, keep, ctx);
    link(p, root).local_closed = true;
}

/// Reopens the local engine's project of `root` (Daemon → Fallback, §7.2): `preload` + `open_project` (the engine
/// honours `syncOnOpen` only for roots not marked large / `TooLarge`).
pub fn open_local(p: &mut Gleisdreieck, root: &str, ctx: &openidea_plugin::Invocation) {
    if !link(p, root).local_closed {
        return;
    }
    link(p, root).local_closed = false;
    let settings = crate::events::settings_of(p, root);
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    let _ = p.engine.preload(&mut io, root, 200);
    let tick = p.engine.open_project(&mut io, root, &settings);
    let next = tick.next_tick_ms;
    crate::effects::apply(p, root, tick.effects, ctx);
    if next.is_some() {
        super::want_tick(p, root, ctx, next.unwrap_or(crate::events::MIN_TIMER_MS));
    }
    requeue_warm(p, root);
}

/// A root still `Ensuring` this long after adoption (engine `auto`) gets its local engine back while `ensure` keeps
/// retrying, so a daemon that never comes up does not leave the root without Bazel jobs.
pub const LOCAL_GRACE_MS: u64 = 30_000;

/// Whether the in-WASM warm-up (engine preload and BUILD index) should leave `root` alone: its local engine is closed
/// for the daemon. For a root not adopted yet (the warm-up's first step lists the open projects before any window
/// call), whether adoption will most likely choose the daemon: `ipc:` granted, `engine` not `inIde`, not Windows —
/// also when `activate` already re-linked it to its daemon (a rebuilt instance reconnecting, gate G3-4: the warm-up's
/// BUILD-index globs of the R1M root took 2.7 s to over 5 s there, past the host's deadline for events, so every
/// rebuilt instance trapped again). (Router hook for `events::on_warm_timer`, gate G2-1.)
pub fn defers_local_warm(p: &Gleisdreieck, root: &str) -> bool {
    let likely_daemon = || {
        has_ipc_grant(p)
            && !is_windows_root(root)
            && EngineSetting::parse(host::setting_string("engine").as_deref()) != EngineSetting::InIde
    };
    let Some(u) = p.roots.get(root) else { return likely_daemon() };
    match u.daemon.as_ref() {
        Some(l) if l.local_closed => true,
        // Adopted with the local engine open (fallback, or still `Ensuring` past the grace period): it serves the root.
        Some(_) if u.adopted || matches!(u.mode, Mode::Fallback(_)) => false,
        _ => likely_daemon(),
    }
}

fn skip_warm(p: &mut Gleisdreieck, root: &str) {
    p.warm.roots.retain(|r| r != root);
}

/// Queues `root` for the warm-up again (it is served by the local engine now) unless its BUILD index is loaded.
fn requeue_warm(p: &mut Gleisdreieck, root: &str) {
    let loaded = p.build_index.get(root).is_some_and(crate::buildindex::RootIndex::loaded);
    if loaded || p.warm.roots.iter().any(|r| r == root) {
        return;
    }
    p.warm.roots.push(root.to_string());
    p.warm.done = false;
    if p.warm.due_ms.is_none() && host::schedule(crate::events::WARM_TIMER, crate::events::MIN_TIMER_MS).is_ok() {
        p.warm.due_ms = Some(sys::now_ms().saturating_add(u64::from(crate::events::MIN_TIMER_MS)));
    }
}

/// Switches `root` to the daemon (after `root.open` answered).
pub fn to_daemon(p: &mut Gleisdreieck, root: &str, ctx: &openidea_plugin::Invocation) {
    let _prof = crate::prof::span("b.to_daemon");
    close_local(p, root, ctx);
    let was = mode(p, root);
    set_mode(p, root, Mode::Daemon);
    let l = link(p, root);
    l.attempt = 0;
    l.next_ms = 0;
    l.stopped = false;
    l.noticed = None;
    if let Some(c) = l.client.clone() {
        super::register_route(root, &c);
    }
    persist_roots(p);
    if was != Mode::Daemon {
        let tooltip = super::engine_tooltip(p, root);
        crate::effects::show_status(p, root, messages::CONNECTED, &tooltip);
    }
    super::flush_queued(p, root, ctx);
}

/// Switches `root` to the local engine for `reason` (or, with `engine = daemon`, keeps it editor-only with an error
/// status and retries later). Shows the §7.4 notice once per root and reason.
pub fn to_fallback(p: &mut Gleisdreieck, root: &str, reason: FallbackReason, ctx: &openidea_plugin::Invocation) {
    let forced_daemon = link(p, root).v3.engine == EngineSetting::Daemon;
    drop_connection(p, root);
    if forced_daemon && reason != FallbackReason::Forced {
        // Never Fallback: editor-only, retry in a minute. Queued jobs are dropped (the status says why).
        link(p, root).queued.clear();
        close_local(p, root, ctx);
        let now = sys::now_ms();
        let attempt = link(p, root).attempt.max(1);
        set_mode(p, root, Mode::Reconnecting { attempt, next_ms: now + RECONNECT_MAX_MS });
        link(p, root).next_ms = now + RECONNECT_MAX_MS;
        let tooltip = format!("Engine: daemon (engine = daemon) — {}", messages::reason_text(&reason));
        crate::effects::show_status(p, root, messages::UNAVAILABLE, &tooltip);
        notify_once(p, root, &reason, ctx);
        return;
    }
    open_local(p, root, ctx);
    set_mode(p, root, Mode::Fallback(reason.clone()));
    link(p, root).last_reprobe_ms = sys::now_ms();
    super::unregister_route(root);
    persist_roots(p);
    if let FallbackReason::Incompatible { daemon, .. } = &reason {
        // 0.2.2: both versions and the update (per `daemonUpdate`) instead of the generic notice.
        super::update::on_mismatch(p, root, daemon);
    } else {
        notify_once(p, root, &reason, ctx);
    }
    super::flush_queued(p, root, ctx);
}

/// Whether the once-per-root notification of `reason` was shown already (in this or an earlier session).
pub fn notice_shown(p: &Gleisdreieck, root: &str, reason: &FallbackReason) -> bool {
    let large = p.engine.project(root).is_some_and(gd_engine::ProjectState::is_large);
    let key = messages::onboarding_key(reason, large);
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    gd_engine::persist::Meta::load(&mut io, root).is_some_and(|m| m.onboarding.get(&key).copied().unwrap_or(false))
}

fn notify_once(p: &mut Gleisdreieck, root: &str, reason: &FallbackReason, ctx: &openidea_plugin::Invocation) {
    let large = p.engine.project(root).is_some_and(gd_engine::ProjectState::is_large);
    let Some(n) = messages::fallback_notice(reason, large) else { return };
    let key = messages::onboarding_key(reason, large);
    if link(p, root).noticed.as_deref() == Some(key.as_str()) {
        return;
    }
    link(p, root).noticed = Some(key.clone());
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    let mut meta = gd_engine::persist::Meta::load(&mut io, root).unwrap_or_else(|| gd_engine::persist::Meta::new(root));
    if meta.onboarding.get(&key).copied().unwrap_or(false)
        || meta.onboarding.get("daemon.keep_in_ide") == Some(&true) && large
    {
        return;
    }
    meta.onboarding.insert(key, true);
    let _ = meta.save(&mut io);
    let bound = crate::effects::window_root(ctx).as_deref() == Some(root);
    crate::effects::notify(Some(root), bound, n.level, &n.title, &n.body, &n.actions);
}

/// Drops `root`'s connection link (the client is closed when no other root uses it).
pub fn drop_connection(p: &mut Gleisdreieck, root: &str) {
    let Some(client) = p.roots.get_mut(root).and_then(|u| u.daemon.as_mut()).and_then(|l| l.client.take()) else {
        return;
    };
    if let Some(l) = p.roots.get_mut(root).and_then(|u| u.daemon.as_mut()) {
        l.opened = false;
        l.state = None;
        if let Some(mut run) = l.ensure.take() {
            run.child.kill();
        }
    }
    super::unregister_route(root);
    let used =
        p.roots.values().any(|u| u.daemon.as_ref().and_then(|l| l.client.as_ref()).is_some_and(|c| c.same(&client)));
    if !used {
        client.with(|c| c.disconnect(Dead::Closed));
        p.daemons.retain(|_, c| !c.same(&client));
    }
}

/// §7.2 selection for `root` (adoption, `activate`, re-probe). `budget` = the calling entry point's IPC budget.
pub fn select(p: &mut Gleisdreieck, root: &str, ctx: &openidea_plugin::Invocation, budget: &mut IpcBudget) {
    let _prof = crate::prof::span("b.select");
    let engine = link(p, root).v3.engine;
    if engine == EngineSetting::InIde {
        to_fallback(p, root, FallbackReason::Forced, ctx);
        return;
    }
    if engine == EngineSetting::Daemon {
        close_local(p, root, ctx);
    }
    if is_windows_root(root) {
        to_fallback(p, root, FallbackReason::Windows, ctx);
        return;
    }
    if !has_ipc_grant(p) {
        to_fallback(p, root, FallbackReason::NoIpcGrant, ctx);
        return;
    }
    if try_connect(p, root, budget) {
        // Stays Probing/Reconnecting/Ensuring until `root.open` answers (collected now or on the next tick).
        if matches!(mode(p, root), Mode::Fallback(_)) {
            set_mode(p, root, Mode::Probing);
        }
        close_local(p, root, ctx);
        return;
    }
    if p.caps.has(PROCESS_GRANT) {
        let now = sys::now_ms();
        let l = link(p, root);
        l.attempt = 0;
        l.next_ms = now;
        set_mode(p, root, Mode::Ensuring { since_ms: now });
        close_local(p, root, ctx);
        return;
    }
    to_fallback(p, root, FallbackReason::NoProcessGrant, ctx);
}

/// A dead connection of a root in daemon mode: reconnect with backoff, or crash loop.
pub fn on_dead(p: &mut Gleisdreieck, root: &str, ctx: &openidea_plugin::Invocation) {
    let was_daemon = mode(p, root) == Mode::Daemon;
    drop_connection(p, root);
    if link(p, root).stopped {
        to_fallback(p, root, FallbackReason::Other("gleisdreieck-daemon was stopped".into()), ctx);
        return;
    }
    if was_daemon && note_death(p, root) {
        to_fallback(p, root, FallbackReason::CrashLoop, ctx);
        return;
    }
    let now = sys::now_ms();
    let l = link(p, root);
    l.attempt = 1;
    l.next_ms = now + reconnect_backoff(1);
    let next = l.next_ms;
    set_mode(p, root, Mode::Reconnecting { attempt: 1, next_ms: next });
    if was_daemon {
        crate::effects::show_status(p, root, messages::CONNECTING, "gleisdreieck-daemon connection lost; reconnecting");
    }
}

#[cfg(test)]
mod tests;
