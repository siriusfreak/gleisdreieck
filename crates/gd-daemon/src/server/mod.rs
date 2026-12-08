//! Listener, connections (reader/writer threads, acks), sessions, outboxes, dispatch, global byte budgets, pinned
//! cursors (docs/DESIGN-v3-daemon.md §4, §5.2). Owner: WP22.
//!
//! Threads: one listener (`accept`, peer-uid check), a reader and a writer per connection ([`conn`]), one dispatcher
//! that owns the session table and every outbox ([`dispatch`]), and the query pool ([`pool`]) that runs registered
//! handlers ([`table`]). Session-class methods (`hello`, `ping`, `root.*`, `cancel`, `daemon.shutdown`) and
//! `events.poll` are built in; everything else is a [`HandlerTable`] entry registered by the daemon's packages.
//!
//! Other packages integrate through three seams:
//! - [`HandlerTable::register`] for their methods (run on the pool with a [`RequestCx`]);
//! - [`Extension`] callbacks (jobs busy for idle exit/upgrade, root open/close, status contributions, shutdown);
//! - [`Hub`] to emit events with the routing of §3.8, and [`DaemonState`] for phase and generations.

pub mod budgets;
pub mod client;
pub mod conn;
pub mod cursors;
pub mod dispatch;
pub(crate) mod latency;
pub mod listener;
pub mod outbox;
pub mod pool;
pub mod session;
pub mod table;

pub use dispatch::{Hub, Route};
pub use latency::ReplyWrites;
pub use session::{RootConsent, RootRegistry};
pub use table::{HandlerTable, RequestCx};

use crate::config::{WorkspaceOverrides, WorkspaceSettings};
use budgets::{Budgets, ConnLimits};
use cursors::CursorTable;
use gd_proto::{
    DaemonHealth, DaemonInfo, Phase, ReplyMeta, RootOpen, RootState, ShutdownReason, WireLimits, WorkspaceStatus,
};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Resource limits of the server (§4.6, §8.7). Tests shrink them.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Connection byte budgets.
    pub conn: ConnLimits,
    /// Connections (one reader + one writer thread each).
    pub max_conns: usize,
    /// Sessions (attached + detached).
    pub max_sessions: usize,
    /// Requests in progress per session.
    pub max_inflight: usize,
    /// Outbox bytes per session.
    pub outbox_bytes: usize,
    /// Outbox events per session.
    pub outbox_events: usize,
    /// All outboxes.
    pub outbox_global: usize,
    /// A client that does not read for this long while the daemon has bytes for it is disconnected.
    pub stall_timeout: Duration,
    /// Detached sessions are kept this long.
    pub detached_ttl: Duration,
    /// Query pool threads.
    pub pool_threads: usize,
    /// Queue length above which editor/interactive requests get `Busy`.
    pub pool_queue: usize,
    /// `SO_SNDBUF` of accepted sockets (F-m10).
    pub sndbuf: usize,
    /// Longest `events.poll` wait for CLI/test sessions.
    pub long_poll_max: Duration,
    /// Limits announced in `hello`.
    pub wire: WireLimits,
}

impl Default for Limits {
    fn default() -> Self {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        Limits {
            conn: ConnLimits::default(),
            max_conns: 40,
            max_sessions: 32,
            max_inflight: 16,
            outbox_bytes: 4 << 20,
            outbox_events: 10_000,
            outbox_global: 32 << 20,
            stall_timeout: conn::STALL_TIMEOUT,
            detached_ttl: session::DETACHED_TTL,
            pool_threads: pool::pool_size(cores),
            pool_queue: 64,
            sndbuf: 1 << 20,
            long_poll_max: Duration::from_millis(2000),
            wire: WireLimits::PROTOCOL,
        }
    }
}

/// The status line (phase + texts) the daemon shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StatusLine {
    /// Phase.
    pub phase: Phase,
    /// Status item text.
    pub text: String,
    /// Tooltip.
    pub tooltip: String,
    /// Work in progress.
    pub busy: bool,
}

/// Daemon-wide state shared by every module: facts for `hello`, phase, generations, workspace-level settings.
pub struct DaemonState {
    info: Mutex<DaemonInfo>,
    status: Mutex<StatusLine>,
    generation: AtomicU64,
    aspect_gen: AtomicU64,
    upgrade_pending: AtomicBool,
    sessions: AtomicU32,
    started: Instant,
    ws_settings: Mutex<Option<WorkspaceSettings>>,
    /// Canonical workspace root.
    pub workspace: PathBuf,
    /// State directory.
    pub state_dir: PathBuf,
    /// `log/daemon.log` (for `daemon.log`).
    pub log_file: Option<PathBuf>,
    /// `serve --trust` / `trust_all_from_cli` (§8.5).
    pub trust_all: bool,
}

impl DaemonState {
    /// State for `info` (its `workspace`/`state_dir` strings are the paths given here).
    pub fn new(
        info: DaemonInfo,
        workspace: PathBuf,
        state_dir: PathBuf,
        log_file: Option<PathBuf>,
        trust_all: bool,
    ) -> Self {
        DaemonState {
            info: Mutex::new(info),
            status: Mutex::new(StatusLine {
                phase: Phase::Starting,
                text: "Bazel: starting".into(),
                ..Default::default()
            }),
            generation: AtomicU64::new(0),
            aspect_gen: AtomicU64::new(0),
            upgrade_pending: AtomicBool::new(false),
            sessions: AtomicU32::new(0),
            started: Instant::now(),
            ws_settings: Mutex::new(None),
            workspace,
            state_dir,
            log_file,
            trust_all,
        }
    }

    /// `DaemonInfo` for `hello` (with the current `upgrade_pending`).
    pub fn info(&self) -> DaemonInfo {
        let mut i = self.info.lock().unwrap_or_else(|e| e.into_inner()).clone();
        i.upgrade_pending = self.upgrade_pending();
        i
    }

    /// The status line.
    pub fn status(&self) -> StatusLine {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replaces the status line (callers also emit `Event::Status` through the [`Hub`]).
    pub fn set_status(&self, s: StatusLine) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    /// T1 index generation.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Sets the T1 generation (store writer, at each commit).
    pub fn set_generation(&self, g: u64) {
        self.generation.store(g, Ordering::Relaxed);
    }

    /// Aspect generation.
    pub fn aspect_generation(&self) -> u64 {
        self.aspect_gen.load(Ordering::Relaxed)
    }

    /// Sets the aspect generation.
    pub fn set_aspect_generation(&self, g: u64) {
        self.aspect_gen.store(g, Ordering::Relaxed);
    }

    /// The engine binary changed on disk (§3.6).
    pub fn upgrade_pending(&self) -> bool {
        self.upgrade_pending.load(Ordering::Relaxed)
    }

    /// See [`DaemonState::upgrade_pending`].
    pub fn set_upgrade_pending(&self, v: bool) {
        self.upgrade_pending.store(v, Ordering::Relaxed);
    }

    /// Attached sessions.
    pub fn sessions(&self) -> u32 {
        self.sessions.load(Ordering::Relaxed)
    }

    pub(crate) fn set_sessions(&self, n: u32) {
        self.sessions.store(n, Ordering::Relaxed);
    }

    /// Seconds since start.
    pub fn uptime_s(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// The workspace-level settings in effect (`daemon.toml`, else the first session; §3.8).
    pub fn workspace_settings(&self) -> Option<WorkspaceSettings> {
        self.ws_settings.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Sets them if unset; returns the settings in effect.
    pub(crate) fn adopt_workspace_settings(&self, s: WorkspaceSettings) -> WorkspaceSettings {
        self.ws_settings.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(s).clone()
    }

    /// The base status (phase, texts, daemon health) before extensions add theirs.
    pub fn base_status(&self) -> WorkspaceStatus {
        let s = self.status();
        WorkspaceStatus {
            phase: s.phase,
            text: s.text,
            tooltip: s.tooltip,
            busy: s.busy,
            daemon: DaemonHealth {
                rss_mb: (crate::sys::rss_bytes() >> 20) as u32,
                uptime_s: self.uptime_s(),
                sessions: self.sessions(),
                version: crate::config::VERSION.to_string(),
                latency: Vec::new(),
            },
            ..Default::default()
        }
    }
}

/// Hooks of the daemon's packages into the server (§5.1). Every callback runs on the dispatcher thread and must be
/// quick (no I/O waits, no Bazel).
pub trait Extension: Send + Sync {
    /// Jobs are running or queued (idle exit and the upgrade re-exec wait for `false`).
    fn busy(&self) -> bool {
        false
    }
    /// A session opened or updated (`previous` = its earlier `RootOpen` of that root) a root; may fill `state`.
    fn on_root_open(&self, _session: u64, _open: &RootOpen, _previous: Option<&RootOpen>, _state: &mut RootState) {}
    /// A session closed a root (or its session expired); `last` = no session has it open any more (cancel that
    /// root's interactive jobs, §3.8).
    fn on_root_closed(&self, _session: u64, _root: &str, _last: bool) {}
    /// A session's connection went away (it stays detached for 10 min).
    fn on_session_detached(&self, _session: u64) {}
    /// Adds to a status reply (`root` = the requesting root, if any).
    fn fill_status(&self, _root: Option<&str>, _status: &mut WorkspaceStatus) {}
    /// Graceful shutdown or upgrade: persist queued work, stop.
    fn shutdown(&self) {}
}

/// Checks the uid of a connecting peer (§8.2); a stub in tests.
pub trait PeerCheck: Send + Sync {
    /// The peer's uid.
    fn peer_uid(&self, stream: &UnixStream) -> std::io::Result<u32>;
}

/// The real peer check (`getpeereid` / `SO_PEERCRED`).
pub struct SysPeerCheck;

impl PeerCheck for SysPeerCheck {
    fn peer_uid(&self, stream: &UnixStream) -> std::io::Result<u32> {
        crate::sys::peer_uid(stream)
    }
}

/// Requests from the server to the lifecycle loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// `daemon.shutdown` was accepted.
    Shutdown {
        /// Why.
        reason: ShutdownReason,
        /// Also with running jobs.
        force: bool,
    },
}

/// Creates the `<p12>.sock` alias of a project root (`root.alias`); provided by the lifecycle.
pub type AliasHook = Arc<dyn Fn(&str) -> Result<PathBuf, String> + Send + Sync>;

/// Everything [`Server::start`] needs besides the listener and the state.
pub struct ServerOptions {
    /// Limits.
    pub limits: Limits,
    /// Registered handlers.
    pub table: HandlerTable,
    /// Package hooks.
    pub extensions: Vec<Arc<dyn Extension>>,
    /// Peer uid check.
    pub peer: Arc<dyn PeerCheck>,
    /// The uid peers must have.
    pub uid: u32,
    /// Called on every `hello` (engine-change check, §3.6).
    pub on_hello: Option<Arc<dyn Fn() + Send + Sync>>,
    /// `root.alias`.
    pub alias: Option<AliasHook>,
    /// `daemon.toml [settings]`.
    pub overrides: WorkspaceOverrides,
}

impl Default for ServerOptions {
    fn default() -> Self {
        ServerOptions {
            limits: Limits::default(),
            table: HandlerTable::new(),
            extensions: Vec::new(),
            peer: Arc::new(SysPeerCheck),
            uid: crate::sys::getuid(),
            on_hello: None,
            alias: None,
            overrides: WorkspaceOverrides::default(),
        }
    }
}

/// State shared by every server thread.
pub(crate) struct Shared {
    pub state: Arc<DaemonState>,
    pub limits: Limits,
    pub budgets: Budgets,
    pub cursors: CursorTable,
    pub roots: Arc<RootRegistry>,
    pub table: HandlerTable,
    pub exts: Vec<Arc<dyn Extension>>,
    pub peer: Arc<dyn PeerCheck>,
    pub uid: u32,
    pub on_hello: Option<Arc<dyn Fn() + Send + Sync>>,
    pub alias: Option<AliasHook>,
    pub overrides: WorkspaceOverrides,
    pub ctl: Mutex<Sender<Control>>,
    /// Daemon-side request latency (§17.3).
    pub latency: latency::Latency,
    /// Handler panics caught.
    pub panics: AtomicU64,
}

impl Shared {
    /// Reply meta for `session` with the current generations.
    pub(crate) fn meta(&self, session: &session::SessionShared) -> ReplyMeta {
        ReplyMeta { g: self.state.generation(), ag: self.state.aspect_generation(), e: session.last_seq() }
    }

    /// Full status for `root` (base + extensions).
    pub(crate) fn status(&self, root: Option<&str>) -> WorkspaceStatus {
        let mut st = self.state.base_status();
        st.index.generation = self.state.generation();
        st.index.aspect_gen = self.state.aspect_generation();
        for e in &self.exts {
            e.fill_status(root, &mut st);
        }
        st
    }

    /// [`Shared::status`] with the daemon-side latency tables (the `status` method; not `root.open`).
    pub(crate) fn status_with_latency(&self, root: Option<&str>) -> WorkspaceStatus {
        let mut st = self.status(root);
        st.daemon.latency = self.latency.wire();
        st
    }

    pub(crate) fn busy(&self) -> bool {
        self.exts.iter().any(|e| e.busy())
    }
}

/// Snapshot of the server for the lifecycle loop and tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerStats {
    /// Sessions with a connection.
    pub attached: usize,
    /// Detached sessions.
    pub detached: usize,
    /// Open connections.
    pub conns: usize,
    /// Time since the last session lost its connection.
    pub since_last_detach: Option<Duration>,
    /// Largest `idle_exit_min` any session (attached or detached) asked for.
    pub max_idle_exit_min: Option<u32>,
    /// Bytes in all outboxes.
    pub outbox_bytes: usize,
    /// Peak of all outboxes.
    pub outbox_peak: usize,
    /// Events shed by overflow handling.
    pub events_dropped: u64,
    /// Who wrote editor-class replies and fast-path `Ack`s (§4.5).
    pub reply_writes: ReplyWrites,
}

/// A running server.
pub struct Server {
    shared: Arc<Shared>,
    dispatch: Sender<dispatch::Msg>,
    ctl_rx: Receiver<Control>,
    listener: listener::ListenerHandle,
    pool: Arc<pool::Pool>,
}

impl Server {
    /// Starts the listener, dispatcher and pool on a bound listener.
    pub fn start(listener: UnixListener, state: Arc<DaemonState>, opts: ServerOptions) -> std::io::Result<Server> {
        let (ctl_tx, ctl_rx) = std::sync::mpsc::channel();
        let mut table = opts.table;
        dispatch::register_builtins(&mut table);
        let shared = Arc::new(Shared {
            state,
            budgets: Budgets::new(opts.limits.conn),
            cursors: CursorTable::default(),
            roots: Arc::new(RootRegistry::default()),
            table,
            exts: opts.extensions,
            peer: opts.peer,
            uid: opts.uid,
            on_hello: opts.on_hello,
            alias: opts.alias,
            overrides: opts.overrides,
            ctl: Mutex::new(ctl_tx),
            latency: latency::Latency::new(),
            panics: AtomicU64::new(0),
            limits: opts.limits,
        });
        // Search workers run at the pool's class, the store writer's sort/build threads at the indexer's.
        crate::sys::install_store_worker_hook();
        let pool = pool::Pool::start(shared.limits.pool_threads, shared.limits.pool_queue, shared.clone())?;
        let dispatch = dispatch::Dispatcher::start(shared.clone(), pool.clone())?;
        let listener = listener::ListenerHandle::start(listener, shared.clone(), dispatch.clone())?;
        Ok(Server { shared, dispatch, ctl_rx, listener, pool })
    }

    /// Event emission handle.
    pub fn hub(&self) -> Hub {
        Hub::new(self.dispatch.clone())
    }

    /// The consent mirror.
    pub fn roots(&self) -> Arc<RootRegistry> {
        self.shared.roots.clone()
    }

    /// The shared daemon state.
    pub fn state(&self) -> Arc<DaemonState> {
        self.shared.state.clone()
    }

    /// Requests for the lifecycle loop.
    pub fn control(&self) -> &Receiver<Control> {
        &self.ctl_rx
    }

    /// Jobs are running or queued (any extension busy).
    pub fn busy(&self) -> bool {
        self.shared.busy()
    }

    /// Current connection budget total and peak (bytes).
    pub fn conn_bytes(&self) -> (usize, usize) {
        (self.shared.budgets.total(), self.shared.budgets.peak())
    }

    /// Handler panics caught so far.
    pub fn panics(&self) -> u64 {
        self.shared.panics.load(Ordering::Relaxed)
    }

    /// A snapshot from the dispatcher (`None` if it is gone).
    pub fn stats(&self) -> Option<ServerStats> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.dispatch.send(dispatch::Msg::Stats(tx)).ok()?;
        rx.recv_timeout(Duration::from_secs(5)).ok()
    }

    /// Waits until every connection's write queue is empty (or `timeout`).
    pub fn flush(&self, timeout: Duration) {
        let end = Instant::now() + timeout;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if self.dispatch.send(dispatch::Msg::Conns(tx)).is_err() {
            return;
        }
        let conns = rx.recv_timeout(timeout).unwrap_or_default();
        while Instant::now() < end && conns.iter().any(|c| !c.is_closed() && c.tx_bytes() > 0) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Stops accepting, closes every connection and stops the threads.
    pub fn stop(self) {
        self.listener.stop();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let _ = self.dispatch.send(dispatch::Msg::Stop(tx));
        let _ = rx.recv_timeout(Duration::from_secs(5));
        self.pool.stop();
    }
}

impl Server {
    /// Lets every extension persist queued work and stop (graceful exit, upgrade).
    pub fn shutdown_extensions(&self) {
        for e in &self.shared.exts {
            e.shutdown();
        }
    }
}
