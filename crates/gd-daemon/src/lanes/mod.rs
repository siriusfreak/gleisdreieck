//! Bazel lanes (docs/DESIGN-v3-daemon.md §5.3, D23, D26, D28; WP22b): the daemon's own scheduler owns every Bazel
//! invocation. A **lane** is one output base with at most one running command — `main` (the user's output base) and
//! `qob` (`<state>/qob`, only with `queryServer = separate`, §16.6 item 4). Lanes run concurrently; within a lane
//! commands are serialised.
//!
//! - [`Lanes::submit`]: a daemon-native job (T1 shard/lazy/delta query, T2 shard, T3 batch, MCP query, …) whose
//!   [`JobBody`] builds one command per attempt from the gd-bazel-cli builders; the lane adds its startup options and
//!   the `qob` options (`lane.rs`), the runner spawns it in its own process group with a journal record
//!   (`runner.rs`), stdout/stderr stream back into the body, and the body decides at the end ([`After`]).
//! - [`Lanes::admit`]: the `DaemonHostIo` admission hook (§5.9): a P0 [`Ticket`] on main; gd-engine spawns the
//!   process itself once [`Ticket::admitted`] (until then its reads return nothing).
//! - Scheduling (`sched.rs`): P0 > P1 > P2; P2 only after 2 s without P0/P1 on the lane; a P2 T1 shard is
//!   interrupted after a 2 s P0 / 500 ms P1 wait, a T2 shard after a 5 s P0 wait (SIGINT, requeued at the head of P2);
//!   P1/P2 on main use `--noblock_for_lock` (exit 9: P1 T1 jobs reroute to `qob` when enabled, else park and retry
//!   every 5 s; P2 requeues after 15 s; only P0 waits for the lock); exit 39 is retried once; 250 ms gap between P2
//!   commands on main; SIGINT → SIGKILL after 5 s for cancellation.
//! - Heap policy (§5.3.5): a probe after every `qob` T1 shard (> 70 % → `qob` shutdown before the next one) and after
//!   T2 shards / a full T1 on main (`allowBazelShutdown`: `ask` notifies and never shuts main down without a reply;
//!   `always` only with no P0/P1 queued and the lock free; `never`).
//! - The stderr of every run is scanned for "discarding analysis cache" (one `Notify` per root and session).
//!
//! Threads: one scheduler thread (this module's driver, `recv_timeout` until the next deadline) plus two reader
//! threads per live child (§5.2).

pub mod clock;
pub mod heap;
pub mod lane;
pub mod runner;
pub mod sched;
#[cfg(test)]
mod tests;

pub use crate::security::argv::LaneKind;
pub use clock::{Clock, ManualClock, RealClock, ScaledClock};
pub use sched::{
    Audience, Disposition, HEAP_ACTION_COMMAND, HEAP_NOTIFY_KEY, JobClass, JobSpec, LaneChoice, LaneView, Policy, Prio,
    ShutdownWhy,
};

use crate::config::{AllowBazelShutdown, DaemonSettings, DaemonToml, QueryServer};
use crate::lifecycle::journal::Journal;
use crate::server::{DaemonState, Extension, Hub};
use gd_bazel_cli::startup::{self, QobStartup};
use gd_bazel_cli::{BazelStatus, Cmd, Invocation};
use gd_proto::{BazelState, Event, JobId, JobInfo, Phase, QobState, RootOpen, RootState, WorkspaceStatus};
use runner::{Report, RunHandle, Sink, SpawnReq, StderrNote};
use sched::{Action, Exit, Sched, Work};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// What the body wants after a [`Disposition::Final`] attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// The job is done.
    Done,
    /// Run another attempt (requeued at the head of its priority), e.g. WP23's retry of an OOM shard after the
    /// `qob` restart, or a halved shard.
    Again,
}

/// Facts of one attempt for [`JobBody::command`].
#[derive(Debug, Clone)]
pub struct AttemptCx<'a> {
    /// Job.
    pub job: JobId,
    /// 1-based attempt (preemptions, reroutes, parks and exit-39 retries each start a new attempt).
    pub attempt: u32,
    /// Lane the attempt runs on (`qob` options are added by the lane).
    pub lane: LaneKind,
    /// Workspace (cwd of the command).
    pub workspace: &'a Path,
    /// Daemon state directory (shard and BEP files go below it).
    pub state_dir: &'a Path,
}

/// The end of one attempt for [`JobBody::finished`].
#[derive(Debug, Clone, PartialEq)]
pub struct AttemptEnd {
    /// Job.
    pub job: JobId,
    /// Attempt (0 when the job was cancelled before it ran).
    pub attempt: u32,
    /// Lane.
    pub lane: LaneKind,
    /// Exit code (`None`: signal or not started).
    pub code: Option<i32>,
    /// Status per command.
    pub status: BazelStatus,
    /// What the scheduler did; only [`Disposition::Final`] asks the body for [`After`].
    pub disposition: Disposition,
    /// Cancelled (`job.cancel`, root untrusted/closed, daemon shutdown).
    pub cancelled: bool,
    /// Stopped by preemption (the job is requeued; partial output of this attempt is void).
    pub preempted: bool,
    /// Wall time of the process.
    pub wall: Duration,
    /// The command could not be built or spawned.
    pub error: Option<String>,
    /// Last few KiB of stderr.
    pub stderr_tail: String,
}

/// A daemon-native job. `command` and `finished` run on the scheduler thread, `stdout`/`stderr_line` on the run's
/// reader threads (never concurrently with each other for one job: the body sits behind a mutex).
pub trait JobBody: Send {
    /// The command of this attempt (builder output: command word, options, residue; startup options other than the
    /// lane's may be given). An error ends the attempt with [`BazelStatus::BadCommandLine`].
    fn command(&mut self, cx: &AttemptCx<'_>) -> Result<Invocation, String>;
    /// A stdout chunk of the current attempt.
    fn stdout(&mut self, _chunk: &[u8]) {}
    /// A stderr line of the current attempt.
    fn stderr_line(&mut self, _line: &str) {}
    /// The attempt ended. The return value counts only for [`Disposition::Final`] and not cancelled jobs.
    fn finished(&mut self, end: &AttemptEnd) -> After;
    /// Program override for this job (per-root `bazelProgram`); `None` = the lanes' program.
    fn program(&self) -> Option<PathBuf> {
        None
    }
}

/// Receives the lanes' events (`Status` while parked behind another client's lock, the heap and analysis-cache
/// notifications). Production: [`HubSink`].
pub trait EventSink: Send + Sync {
    /// Emits `ev` to `to`.
    fn emit(&self, to: Audience, ev: Event);
}

/// An [`EventSink`] that drops everything.
pub struct NullSink;

impl EventSink for NullSink {
    fn emit(&self, _to: Audience, _ev: Event) {}
}

/// The production sink: the server's [`Hub`] (set once the server runs, `ServeHooks::started`; earlier events are
/// dropped); `Status` events get the daemon's current phase.
#[derive(Default)]
pub struct HubSink {
    hub: Mutex<Option<Hub>>,
    state: Option<Arc<DaemonState>>,
}

impl HubSink {
    /// A sink without a hub yet.
    pub fn new(state: Option<Arc<DaemonState>>) -> HubSink {
        HubSink { hub: Mutex::new(None), state }
    }

    /// Connects the sink to the running server.
    pub fn set_hub(&self, hub: Hub) {
        *self.hub.lock().unwrap_or_else(|e| e.into_inner()) = Some(hub);
    }
}

impl EventSink for HubSink {
    fn emit(&self, to: Audience, mut ev: Event) {
        if let (Event::Status { phase, .. }, Some(st)) = (&mut ev, &self.state)
            && *phase == Phase::Unknown
        {
            *phase = st.status().phase;
        }
        let Some(hub) = self.hub.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        match to {
            Audience::All => hub.workspace(ev),
            Audience::Root(r) => hub.root(&r, ev),
            Audience::Session { session, root } => hub.session(session, root, ev),
        };
    }
}

/// Production wiring (one line each in `main.rs`, by the integrator): in `ServeHooks::wire`
/// `let w = lanes::Wiring::start(cx)?;` + `extensions.push(w.extension())`, keep `w.lanes` for the packages that submit
/// jobs (WP23, WP24b), and in `ServeHooks::started` `w.sink.set_hub(running.hub.clone())`.
pub struct Wiring {
    /// The lanes.
    pub lanes: Arc<Lanes>,
    /// Their event sink.
    pub sink: Arc<HubSink>,
    state: Arc<DaemonState>,
}

impl Wiring {
    /// Starts the lanes for the daemon (`daemon.toml`, the daemon's `PATH`, `<state>/qob`, journal).
    pub fn start(cx: &crate::lifecycle::serve::WireCx<'_>) -> std::io::Result<Wiring> {
        let cfg = LanesConfig::for_daemon(&cx.paths.workspace, &cx.paths.state_dir, cx.toml, &cx.env.path);
        let sink = Arc::new(HubSink::new(Some(cx.state.clone())));
        let lanes = Arc::new(Lanes::start(cfg, sink.clone())?);
        Ok(Wiring { lanes, sink, state: cx.state.clone() })
    }

    /// The server extension of the lanes.
    pub fn extension(&self) -> Arc<dyn Extension> {
        Arc::new(LanesExtension { lanes: self.lanes.clone(), state: Some(self.state.clone()) })
    }
}

/// Configuration of the lanes.
#[derive(Debug, Clone)]
pub struct LanesConfig {
    /// Canonical workspace (cwd of every command).
    pub workspace: PathBuf,
    /// Daemon state directory (`qob`, journal).
    pub state_dir: PathBuf,
    /// Bazel program.
    pub program: PathBuf,
    /// Environment overrides of Bazel children.
    pub env: Vec<(String, String)>,
    /// `qob` heap (MiB).
    pub qob_heap_mib: u64,
    /// `queryServer`.
    pub query_server: QueryServer,
    /// `allowBazelShutdown`.
    pub allow_shutdown: AllowBazelShutdown,
    /// Timing policy.
    pub policy: Policy,
    /// Write `jobs/journal.jsonl` records.
    pub journal: bool,
}

impl LanesConfig {
    /// Defaults: `queryServer = main`, `allowBazelShutdown = ask`, the §5.3 policy, journal on.
    pub fn new(workspace: impl Into<PathBuf>, state_dir: impl Into<PathBuf>, program: impl Into<PathBuf>) -> Self {
        LanesConfig {
            workspace: workspace.into(),
            state_dir: state_dir.into(),
            program: program.into(),
            env: Vec::new(),
            qob_heap_mib: heap::qob_heap_mib(None, heap::total_ram_bytes()),
            query_server: QueryServer::Main,
            allow_shutdown: AllowBazelShutdown::Ask,
            policy: Policy::default(),
            journal: true,
        }
    }

    /// From `daemon.toml` (`bazel`, `qob_heap_mib`, `[env]`, `[settings] query_server`) and the daemon's `PATH`.
    pub fn for_daemon(workspace: &Path, state_dir: &Path, toml: &DaemonToml, path_env: &str) -> Self {
        let program = resolve_program(toml.bazel.as_deref(), crate::config::BazelProgramSetting::Auto, path_env)
            .unwrap_or_else(|| PathBuf::from("bazel"));
        let mut c = LanesConfig::new(workspace, state_dir, program);
        c.env = toml.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        c.qob_heap_mib = heap::qob_heap_mib(toml.qob_heap_mib, heap::total_ram_bytes());
        if toml.settings.query_server.as_deref().is_some_and(|q| q.eq_ignore_ascii_case("separate")) {
            c.query_server = QueryServer::Separate;
        }
        c
    }

    /// The `qob` startup options.
    pub fn qob_startup(&self) -> QobStartup {
        QobStartup::new(lane::qob_dir(&self.state_dir).to_string_lossy(), self.qob_heap_mib)
    }
}

/// The Bazel program (§8.3): an absolute `daemon.toml bazel`, else `bazel`/`bazelisk` on the daemon's `PATH`
/// (`auto`: `bazel` first, then `bazelisk`, as `gd_bazel_cli::choose_program`).
pub fn resolve_program(
    toml_bazel: Option<&str>,
    setting: crate::config::BazelProgramSetting,
    path_env: &str,
) -> Option<PathBuf> {
    use crate::config::BazelProgramSetting as S;
    if let Some(p) = toml_bazel.filter(|p| p.starts_with('/')) {
        return Some(PathBuf::from(p));
    }
    let find = |name: &str| {
        std::env::split_paths(path_env).map(|d| d.join(name)).find(|p| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    };
    match setting {
        S::Bazel => find("bazel"),
        S::Bazelisk => find("bazelisk"),
        S::Auto => find("bazel").or_else(|| find("bazelisk")),
    }
}

// ------------------------------------------------------------------------------------------------ tickets

#[derive(Debug, Default)]
struct TicketSt {
    admitted: bool,
    cancelled: bool,
    released: bool,
}

struct TicketInner {
    st: Mutex<TicketSt>,
    cv: Condvar,
    wake: Option<Box<dyn Fn() + Send + Sync>>,
}

impl TicketInner {
    fn update(&self, f: impl FnOnce(&mut TicketSt)) {
        f(&mut self.st.lock().unwrap_or_else(|e| e.into_inner()));
        self.cv.notify_all();
        if let Some(w) = &self.wake {
            w();
        }
    }
}

/// Admission of an externally spawned process as a P0 job on main (the `DaemonHostIo` hook, §5.3.1, §5.9). Spawn
/// the process only once [`Ticket::admitted`]; report its pid with [`Ticket::spawned`] (journal, SIGINT on
/// `job.cancel`) and [`Ticket::release`] it (or drop the ticket) when it was reaped.
pub struct Ticket {
    job: JobId,
    inner: Arc<TicketInner>,
    tx: Sender<Msg>,
    released: bool,
}

impl Ticket {
    /// The job id.
    pub fn job(&self) -> JobId {
        self.job
    }

    /// The scheduler admitted the job: spawn now.
    pub fn admitted(&self) -> bool {
        self.inner.st.lock().unwrap_or_else(|e| e.into_inner()).admitted
    }

    /// The job was cancelled (before or after admission).
    pub fn cancelled(&self) -> bool {
        self.inner.st.lock().unwrap_or_else(|e| e.into_inner()).cancelled
    }

    /// Waits up to `timeout` for the admission; `true` when admitted (and not cancelled).
    pub fn wait_admitted(&self, timeout: Duration) -> bool {
        let g = self.inner.st.lock().unwrap_or_else(|e| e.into_inner());
        let (g, _) = self
            .inner
            .cv
            .wait_timeout_while(g, timeout, |s| !s.admitted && !s.cancelled)
            .unwrap_or_else(|e| e.into_inner());
        g.admitted && !g.cancelled
    }

    /// The process was spawned (its own process group is assumed when `pgid == pid`).
    pub fn spawned(&self, pid: u32) {
        let _ = self.tx.send(Msg::ExternalPid { job: self.job, pid: pid as i32 });
    }

    /// The process was reaped (or will never be spawned).
    pub fn release(mut self) {
        self.do_release();
    }

    fn do_release(&mut self) {
        if !self.released {
            self.released = true;
            self.inner.update(|s| s.released = true);
            let _ = self.tx.send(Msg::Release { job: self.job });
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.do_release();
    }
}

// ------------------------------------------------------------------------------------------------ driver

enum Msg {
    Submit { job: JobId, spec: JobSpec, body: Box<dyn JobBody> },
    Admit { job: JobId, spec: JobSpec, ticket: Arc<TicketInner> },
    ExternalPid { job: JobId, pid: i32 },
    Release { job: JobId },
    Cancel { job: JobId },
    CancelRoot { root: String, interactive_only: bool },
    Exited { job: JobId, run: u64, report: Report },
    Note { job: JobId, note: StderrNote },
    HeapReply(bool),
    QueryServer(QueryServer),
    AllowShutdown(AllowBazelShutdown),
    Stop,
}

/// A body behind its mutex, as the runner's [`Sink`].
struct BodySink(Mutex<Box<dyn JobBody>>);

impl BodySink {
    fn with<R>(&self, f: impl FnOnce(&mut Box<dyn JobBody>) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Sink for BodySink {
    fn stdout(&self, chunk: &[u8]) {
        self.with(|b| b.stdout(chunk));
    }
    fn stderr_line(&self, line: &str) {
        self.with(|b| b.stderr_line(line));
    }
}

struct Run {
    job: JobId,
    lane: LaneKind,
    cmd: Cmd,
    handle: Option<RunHandle>,
    probe: Option<Arc<heap::Buffer>>,
    external: Option<(i32, u64)>,
}

/// What `status` shows about the lanes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LanesSnapshot {
    /// Main lane.
    pub main: LaneView,
    /// `qob` lane.
    pub qob: LaneView,
    /// `queryServer = separate`.
    pub qob_enabled: bool,
    /// Running and queued jobs (internal maintenance jobs excluded).
    pub jobs: Vec<JobInfo>,
}

struct Shared {
    live: AtomicUsize,
    sched_busy: AtomicBool,
    next_id: AtomicU64,
    snapshot: Mutex<LanesSnapshot>,
    stopped: AtomicBool,
}

struct Driver {
    cfg: LanesConfig,
    qob: QobStartup,
    clock: Arc<dyn Clock>,
    sink: Arc<dyn EventSink>,
    sched: Sched,
    bodies: HashMap<JobId, Arc<BodySink>>,
    tickets: HashMap<JobId, Arc<TicketInner>>,
    runs: HashMap<u64, Run>,
    journal: Option<Arc<Journal>>,
    tx: Sender<Msg>,
    shared: Arc<Shared>,
    stopping: Option<Duration>,
}

/// The end of a job cancelled before it ran (attempt 0).
fn cancelled_end(job: JobId) -> AttemptEnd {
    AttemptEnd {
        job,
        attempt: 0,
        lane: LaneKind::Main,
        code: None,
        status: BazelStatus::Cancelled,
        disposition: Disposition::Final,
        cancelled: true,
        preempted: false,
        wall: Duration::ZERO,
        error: None,
        stderr_tail: String::new(),
    }
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default()
}

impl Driver {
    fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let now = self.clock.now();
            let actions = self.sched.poll(now);
            self.execute(actions);
            self.publish();
            if let Some(deadline) = self.stopping {
                if self.runs.is_empty() {
                    break;
                }
                if self.clock.now() >= deadline {
                    for r in self.runs.values() {
                        if let Some(h) = &r.handle {
                            h.signal(crate::sys::SIGKILL);
                        }
                    }
                    if self.clock.now() >= deadline + Duration::from_secs(2) {
                        break;
                    }
                }
            }
            let now = self.clock.now();
            let wait = match self.sched.next_deadline(now) {
                Some(d) => self.clock.real(d.saturating_sub(now)).max(Duration::from_millis(1)),
                None => Duration::from_secs(3600),
            };
            let wait = if self.stopping.is_some() { wait.min(Duration::from_millis(50)) } else { wait };
            match rx.recv_timeout(wait) {
                Ok(m) => {
                    self.handle(m);
                    // Drain what is already queued before the next poll (one poll per burst).
                    while let Ok(m) = rx.try_recv() {
                        self.handle(m);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    if self.stopping.is_none() {
                        self.begin_stop();
                    }
                }
            }
        }
        self.publish();
        self.shared.sched_busy.store(false, Ordering::SeqCst);
    }

    fn begin_stop(&mut self) {
        let now = self.clock.now();
        self.stopping = Some(now + self.sched.policy().kill_after + Duration::from_millis(500));
        let acts = self.sched.cancel_all(now);
        self.execute(acts);
    }

    fn handle(&mut self, m: Msg) {
        let now = self.clock.now();
        match m {
            Msg::Submit { job, spec, body } => {
                let body = Arc::new(BodySink(Mutex::new(body)));
                if self.stopping.is_some() {
                    self.drop_body(job, &body);
                    return;
                }
                self.bodies.insert(job, body);
                self.sched.submit(job, spec, Work::Body, now);
            }
            Msg::Admit { job, spec, ticket } => {
                if self.stopping.is_some() {
                    ticket.update(|s| s.cancelled = true);
                    self.shared.live.fetch_sub(1, Ordering::SeqCst);
                    return;
                }
                self.tickets.insert(job, ticket);
                let mut spec = spec;
                spec.priority = Prio::P0;
                spec.lane = LaneChoice::Main;
                self.sched.submit(job, spec, Work::External, now);
            }
            Msg::ExternalPid { job, pid } => {
                let Some(run) = Self::run_of(&self.runs, job) else { return };
                if let Some(r) = self.runs.get_mut(&run).filter(|r| r.external.is_some()) {
                    let start = crate::sys::process_start_time(pid).unwrap_or(0);
                    r.external = Some((pid, start));
                    if let Some(j) = &self.journal {
                        let _ = j.spawned(&crate::lifecycle::journal::JournalEntry {
                            job: run,
                            pid,
                            pgid: crate::sys::getpgid(pid).unwrap_or(pid),
                            start_time: start,
                            argv0: "gd-engine".into(),
                            lane: "main".into(),
                            started_ms: wall_ms(),
                        });
                    }
                }
            }
            Msg::Release { job } => {
                if let Some(run) = Self::run_of(&self.runs, job)
                    && let Some(r) = self.runs.remove(&run)
                    && r.external.is_some_and(|(pid, _)| pid != 0)
                    && let Some(j) = &self.journal
                {
                    let _ = j.done(run);
                }
                if self.tickets.remove(&job).is_some() {
                    self.shared.live.fetch_sub(1, Ordering::SeqCst);
                }
                self.sched.release_external(job, now);
            }
            Msg::Cancel { job } => {
                let (_, acts) = self.sched.cancel(job, now);
                self.execute(acts);
            }
            Msg::CancelRoot { root, interactive_only } => {
                let acts = self.sched.cancel_root(&root, interactive_only, now);
                self.execute(acts);
            }
            Msg::Exited { job, run, report } => self.exited(job, run, report, None),
            Msg::Note { job, note } => self.note(job, note),
            Msg::HeapReply(restart) => {
                self.sched.heap_reply(restart, now);
            }
            Msg::QueryServer(q) => self.sched.set_qob_enabled(q == QueryServer::Separate, now),
            Msg::AllowShutdown(a) => self.sched.set_allow_shutdown(a),
            Msg::Stop => {
                if self.stopping.is_none() {
                    self.begin_stop();
                }
            }
        }
    }

    fn run_of(runs: &HashMap<u64, Run>, job: JobId) -> Option<u64> {
        runs.iter().find(|(_, r)| r.job == job).map(|(id, _)| *id)
    }

    fn drop_body(&mut self, job: JobId, body: &BodySink) {
        let end = cancelled_end(job);
        body.with(|b| b.finished(&end));
        self.shared.live.fetch_sub(1, Ordering::SeqCst);
    }

    fn execute(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Start { job, run, lane, attempt, noblock, work } => {
                    self.start(job, run, lane, attempt, noblock, work);
                }
                Action::Admit { job, run } => {
                    self.runs.insert(
                        run,
                        Run {
                            job,
                            lane: LaneKind::Main,
                            cmd: Cmd::Other,
                            handle: None,
                            probe: None,
                            external: Some((0, 0)),
                        },
                    );
                    match self.tickets.get(&job).cloned() {
                        Some(t) => {
                            // Publish first: once the owner sees the admission, `status`/`job.list` show it running.
                            self.publish();
                            t.update(|s| s.admitted = true);
                        }
                        None => {
                            self.runs.remove(&run);
                            self.sched.release_external(job, self.clock.now());
                        }
                    }
                }
                Action::Interrupt { job, run } => self.signal(job, run, crate::sys::SIGINT),
                Action::Kill { job, run } => self.signal(job, run, crate::sys::SIGKILL),
                Action::Dropped { job, work } => match work {
                    Work::Body => {
                        if let Some(b) = self.bodies.remove(&job) {
                            self.drop_body(job, &b);
                        }
                    }
                    Work::External => {
                        if let Some(t) = self.tickets.remove(&job) {
                            t.update(|s| s.cancelled = true);
                            self.shared.live.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    Work::Probe | Work::Shutdown(_) => {}
                },
                Action::Emit { to, ev } => self.sink.emit(to, ev),
            }
        }
    }

    fn signal(&mut self, job: JobId, run: u64, sig: i32) {
        let Some(r) = self.runs.get(&run) else { return };
        if let Some(h) = &r.handle {
            h.signal(sig);
        }
        if let Some((pid, start)) = r.external {
            if let Some(t) = self.tickets.get(&job) {
                t.update(|s| s.cancelled = true);
            }
            // Only the exact process (pid + start time): the owner may have reaped it already.
            if pid > 0 && crate::sys::process_start_time(pid) == Some(start) {
                if crate::sys::getpgid(pid).ok() == Some(pid) {
                    let _ = crate::sys::kill_group(pid, sig);
                } else {
                    let _ = crate::sys::kill(pid, sig);
                }
            }
        }
    }

    fn start(&mut self, job: JobId, run: u64, lane: LaneKind, attempt: u32, noblock: bool, work: Work) {
        let cx = AttemptCx { job, attempt, lane, workspace: &self.cfg.workspace, state_dir: &self.cfg.state_dir };
        let body = self.bodies.get(&job).cloned();
        let (inv, program) = match work {
            Work::Body => match &body {
                Some(b) => b.with(|b| (b.command(&cx), b.program())),
                None => (Err("no job body".to_string()), None),
            },
            Work::Probe => (Ok(startup::heap_probe()), None),
            Work::Shutdown(_) => (Ok(startup::shutdown()), None),
            Work::External => (Err("external".to_string()), None),
        };
        let composed = inv.and_then(|inv| lane::compose(lane, inv, noblock, &self.qob));
        let inv = match composed {
            Ok(inv) => inv,
            Err(e) => {
                crate::lifecycle::log::line(&format!("lanes: job {job}: {e}"));
                self.runs.insert(run, Run { job, lane, cmd: Cmd::Other, handle: None, probe: None, external: None });
                let report = Report {
                    code: Some(2),
                    lock_holder: None,
                    lock_busy: false,
                    discarded: None,
                    stderr_tail: String::new(),
                    wall: Duration::ZERO,
                };
                self.exited(job, run, report, Some(e));
                return;
            }
        };
        let cmd = inv.cmd();
        let probe = (work == Work::Probe).then(|| Arc::new(heap::Buffer::default()));
        let sink: Arc<dyn Sink> = match (&probe, &body) {
            (Some(p), _) => p.clone(),
            (None, Some(b)) if work == Work::Body => b.clone(),
            _ => Arc::new(heap::Buffer::default()),
        };
        let argv = inv.argv();
        let req = SpawnReq {
            program: program.unwrap_or_else(|| self.cfg.program.clone()),
            argv,
            cwd: self.cfg.workspace.clone(),
            env: self.cfg.env.clone(),
            pattern_file: inv.pattern_file,
            run,
            lane,
        };
        let tx_note = Mutex::new(self.tx.clone());
        let tx_done = self.tx.clone();
        let res = runner::spawn(
            req,
            self.journal.clone(),
            sink,
            Arc::new(move |note| {
                let _ = tx_note.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Note { job, note });
            }),
            Box::new(move |report| {
                let _ = tx_done.send(Msg::Exited { job, run, report });
            }),
        );
        match res {
            Ok(h) => {
                self.runs.insert(run, Run { job, lane, cmd, handle: Some(h), probe, external: None });
            }
            Err(e) => {
                let msg = format!("cannot start {}: {e}", self.cfg.program.display());
                crate::lifecycle::log::line(&format!("lanes: job {job}: {msg}"));
                self.runs.insert(run, Run { job, lane, cmd, handle: None, probe: None, external: None });
                let report = Report {
                    code: None,
                    lock_holder: None,
                    lock_busy: false,
                    discarded: None,
                    stderr_tail: String::new(),
                    wall: Duration::ZERO,
                };
                self.exited(job, run, report, Some(msg));
            }
        }
    }

    fn exited(&mut self, job: JobId, run: u64, report: Report, error: Option<String>) {
        let now = self.clock.now();
        let Some(r) = self.runs.remove(&run) else { return };
        let status = match (&error, r.handle.is_some()) {
            (Some(_), false) if report.code == Some(2) => BazelStatus::BadCommandLine,
            (Some(_), _) => BazelStatus::Fatal,
            (None, _) => gd_bazel_cli::status_of(report.code, r.cmd),
        };
        let exit = Exit { status, code: report.code, lock_holder: report.lock_holder };
        let Some((outcome, acts)) = self.sched.on_exit(job, run, exit, now) else { return };
        self.execute(acts);
        let end = AttemptEnd {
            job,
            attempt: outcome.attempt,
            lane: outcome.lane,
            code: report.code,
            status,
            disposition: outcome.disposition,
            cancelled: outcome.cancelled,
            preempted: outcome.preempted,
            wall: report.wall,
            error,
            stderr_tail: report.stderr_tail,
        };
        match outcome.work {
            Work::Body => {
                let after = self.bodies.get(&job).map(|b| b.with(|b| b.finished(&end)));
                if outcome.disposition == Disposition::Final {
                    let again = after == Some(After::Again) && !outcome.cancelled;
                    self.sched.complete(job, again, now);
                    if !self.sched.contains(job) {
                        self.bodies.remove(&job);
                        self.shared.live.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            }
            Work::Probe => {
                if outcome.disposition == Disposition::Final {
                    if status == BazelStatus::Success
                        && let Some(p) = &r.probe
                    {
                        let probe = startup::parse_heap(&p.text());
                        let acts = self.sched.on_heap(r.lane, probe, now);
                        self.execute(acts);
                    }
                    self.sched.complete(job, false, now);
                }
            }
            Work::Shutdown(why) => {
                if outcome.disposition == Disposition::Final {
                    crate::lifecycle::log::line(&format!(
                        "lanes: {} server shutdown ({why:?}): {status:?}",
                        lane::name(r.lane)
                    ));
                    self.sched.complete(job, false, now);
                }
            }
            Work::External => {}
        }
    }

    fn note(&mut self, job: JobId, note: StderrNote) {
        match note {
            StderrNote::DiscardedAnalysisCache(flags) => {
                if let Some(a) = self.sched.on_discard(job, &flags) {
                    self.execute(vec![a]);
                }
            }
            StderrNote::LockBusy(pid) => {
                // Only P0 jobs wait for the lock (P1/P2 exit 9 and are handled on exit): "queued behind …".
                let Some(spec) = self.sched.spec(job) else { return };
                if spec.priority != Prio::P0 || spec.fail_on_lock {
                    return;
                }
                let who = pid.map(|p| format!(" (pid {p})")).unwrap_or_default();
                let to = spec.root.clone().map_or(Audience::All, Audience::Root);
                // 0.2.1: say which command blocks and offer to stop it (the user could not interrupt it).
                let what = pid
                    .and_then(|p| {
                        let out = std::process::Command::new("ps")
                            .args(["-o", "command=", "-p", &p.to_string()])
                            .output()
                            .ok()?;
                        let c = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        (!c.is_empty()).then(|| c.chars().take(160).collect::<String>())
                    })
                    .map(|c| format!(": {c}"))
                    .unwrap_or_default();
                let ev = Event::Status {
                    text: format!("queued behind another Bazel command{who}"),
                    tooltip: format!("\"{}\" waits for the Bazel server lock{what}.", spec.title),
                    phase: Phase::Unknown,
                    busy: true,
                };
                self.sink.emit(to.clone(), ev);
                self.sink.emit(
                    to,
                    Event::Notify {
                        level: gd_proto::Level::Info,
                        title: format!("Waiting for another Bazel command{who}"),
                        body: format!(
                            "\"{}\" waits until the Bazel command holding the server lock finishes{what}. \
                             \"Cancel running Bazel command\" can interrupt it.",
                            spec.title
                        ),
                        actions: vec![crate::sync::action("Cancel running Bazel command", "sync-cancel")],
                        key: Some("lock-busy".into()),
                    },
                );
            }
        }
    }

    fn publish(&mut self) {
        let now = self.clock.now();
        let snap = LanesSnapshot {
            main: self.sched.view(LaneKind::Main),
            qob: self.sched.view(LaneKind::Qob),
            qob_enabled: self.sched.qob_enabled(),
            jobs: self.sched.jobs(None, now, wall_ms()),
        };
        self.shared.sched_busy.store(self.sched.busy() || !self.runs.is_empty(), Ordering::SeqCst);
        *self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = snap;
    }
}

/// The lanes: a handle to the scheduler thread. Dropping it stops the lanes (running commands get SIGINT, then
/// SIGKILL after 5 s).
pub struct Lanes {
    tx: Mutex<Sender<Msg>>,
    shared: Arc<Shared>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Lanes {
    /// Starts the scheduler thread with the real clock.
    pub fn start(cfg: LanesConfig, sink: Arc<dyn EventSink>) -> std::io::Result<Lanes> {
        Self::start_with_clock(cfg, sink, Arc::new(RealClock::new()))
    }

    /// Starts the scheduler thread with `clock` (tests: [`ScaledClock`]).
    pub fn start_with_clock(
        cfg: LanesConfig,
        sink: Arc<dyn EventSink>,
        clock: Arc<dyn Clock>,
    ) -> std::io::Result<Lanes> {
        let journal = if cfg.journal { Some(Arc::new(Journal::open(&cfg.state_dir)?)) } else { None };
        let (tx, rx) = std::sync::mpsc::channel();
        let shared = Arc::new(Shared {
            live: AtomicUsize::new(0),
            sched_busy: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            snapshot: Mutex::new(LanesSnapshot::default()),
            stopped: AtomicBool::new(false),
        });
        let sched = Sched::new(cfg.policy.clone(), cfg.query_server == QueryServer::Separate, cfg.allow_shutdown);
        let driver = Driver {
            qob: cfg.qob_startup(),
            cfg,
            clock,
            sink,
            sched,
            bodies: HashMap::new(),
            tickets: HashMap::new(),
            runs: HashMap::new(),
            journal,
            tx: tx.clone(),
            shared: shared.clone(),
            stopping: None,
        };
        let thread = std::thread::Builder::new().name("gd-lanes".into()).spawn(move || driver.run(rx))?;
        Ok(Lanes { tx: Mutex::new(tx), shared, thread: Mutex::new(Some(thread)) })
    }

    fn send(&self, m: Msg) -> bool {
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(m).is_ok()
    }

    fn next_id(&self) -> JobId {
        self.shared.next_id.fetch_add(1, Ordering::SeqCst)
    }

    /// Queues a daemon-native job. After a stop the body gets a cancelled [`AttemptEnd`] at once.
    pub fn submit(&self, spec: JobSpec, body: Box<dyn JobBody>) -> JobId {
        let job = self.next_id();
        self.shared.live.fetch_add(1, Ordering::SeqCst);
        let sent = self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Submit { job, spec, body });
        if let Err(std::sync::mpsc::SendError(Msg::Submit { body, .. })) = sent {
            self.shared.live.fetch_sub(1, Ordering::SeqCst);
            let mut body = body;
            body.finished(&cancelled_end(job));
        }
        job
    }

    /// Admission of an external process (P0 on main, §5.9). `wake` is called when the ticket changes (admitted,
    /// cancelled).
    pub fn admit(&self, spec: JobSpec, wake: Option<Box<dyn Fn() + Send + Sync>>) -> Ticket {
        let job = self.next_id();
        let inner = Arc::new(TicketInner { st: Mutex::new(TicketSt::default()), cv: Condvar::new(), wake });
        self.shared.live.fetch_add(1, Ordering::SeqCst);
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if tx.send(Msg::Admit { job, spec, ticket: inner.clone() }).is_err() {
            self.shared.live.fetch_sub(1, Ordering::SeqCst);
            inner.update(|s| s.cancelled = true);
        }
        Ticket { job, inner, tx, released: false }
    }

    /// `job.cancel`: a queued job is dropped, a running one gets SIGINT (SIGKILL after 5 s).
    pub fn cancel(&self, job: JobId) {
        self.send(Msg::Cancel { job });
    }

    /// Cancels the jobs of a root (all of them, or only P0 ones).
    pub fn cancel_root(&self, root: &str, interactive_only: bool) {
        self.send(Msg::CancelRoot { root: root.to_string(), interactive_only });
    }

    /// The answer to the heap notification (`true` = [Restart Bazel]).
    pub fn heap_reply(&self, restart: bool) {
        self.send(Msg::HeapReply(restart));
    }

    /// `queryServer` changed.
    pub fn set_query_server(&self, q: QueryServer) {
        self.send(Msg::QueryServer(q));
    }

    /// `allowBazelShutdown` changed.
    pub fn set_allow_shutdown(&self, a: AllowBazelShutdown) {
        self.send(Msg::AllowShutdown(a));
    }

    /// Jobs are queued or running (idle exit and the upgrade re-exec wait for `false`).
    pub fn busy(&self) -> bool {
        self.shared.live.load(Ordering::SeqCst) > 0 || self.shared.sched_busy.load(Ordering::SeqCst)
    }

    /// The latest lane state.
    pub fn snapshot(&self) -> LanesSnapshot {
        self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `job.list`: running and queued jobs, of one root or all.
    pub fn jobs(&self, root: Option<&str>) -> Vec<JobInfo> {
        let s = self.snapshot();
        s.jobs.into_iter().filter(|j| root.is_none_or(|r| j.root == r)).collect()
    }

    /// Waits until nothing is queued or running (tests, graceful paths). `true` when idle.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let end = std::time::Instant::now() + timeout;
        loop {
            if !self.busy() {
                return true;
            }
            if std::time::Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Stops the lanes: queued jobs are dropped, running commands get SIGINT and SIGKILL after the policy's grace;
    /// returns when the scheduler thread ended.
    pub fn shutdown(&self) {
        if self.shared.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.send(Msg::Stop);
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
    }
}

impl Drop for Lanes {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The lanes as a server extension: idle/upgrade see queued work, closing the last session of a root cancels that
/// root's interactive jobs, an untrusted root's jobs are cancelled (§8.5), `status` shows the lanes and heaps, and a
/// graceful shutdown stops the lanes.
pub struct LanesExtension {
    /// The lanes.
    pub lanes: Arc<Lanes>,
    /// Workspace-level settings (`queryServer`).
    pub state: Option<Arc<DaemonState>>,
}

impl Extension for LanesExtension {
    fn busy(&self) -> bool {
        self.lanes.busy()
    }

    fn on_root_open(&self, _session: u64, open: &RootOpen, _previous: Option<&RootOpen>, _state: &mut RootState) {
        if !open.trusted {
            self.lanes.cancel_root(&open.root, false);
        }
        self.lanes.set_allow_shutdown(DaemonSettings::from(&open.settings).allow_bazel_shutdown);
        if let Some(ws) = self.state.as_ref().and_then(|s| s.workspace_settings()) {
            self.lanes.set_query_server(ws.query_server);
        }
    }

    fn on_root_closed(&self, _session: u64, root: &str, last: bool) {
        if last {
            self.lanes.cancel_root(root, true);
        }
    }

    fn fill_status(&self, _root: Option<&str>, status: &mut WorkspaceStatus) {
        fill_status(&self.lanes.snapshot(), status);
    }

    fn shutdown(&self) {
        self.lanes.shutdown();
    }
}

fn u32_mb(v: Option<u64>) -> Option<u32> {
    v.map(|m| m.min(u64::from(u32::MAX)) as u32)
}

/// At most this many queued jobs go into a `status` reply.
pub const STATUS_QUEUED_MAX: usize = 32;
/// Serialised bytes of queued jobs in a `status` reply: `status` is not pageable and its reply is capped at 16 KiB
/// (§4.9), while a full T1/T2 queues hundreds of shards; the rest is only counted (`job.list` pages them).
pub const STATUS_QUEUED_BYTES: usize = 6 * 1024;

/// The first queued jobs (start order) that fit [`STATUS_QUEUED_MAX`] / [`STATUS_QUEUED_BYTES`].
fn queued_for_status(jobs: &[JobInfo]) -> Vec<JobInfo> {
    let mut used = 0usize;
    let mut out = Vec::new();
    for j in jobs.iter().filter(|j| j.started_ms.is_none()) {
        let len = serde_json::to_vec(j).map_or(usize::MAX, |v| v.len() + 1);
        if out.len() >= STATUS_QUEUED_MAX || used.saturating_add(len) > STATUS_QUEUED_BYTES {
            break;
        }
        used += len;
        out.push(j.clone());
    }
    out
}

/// Adds the lanes to a `status` reply (fields other extensions already filled are kept; the queued list is bounded,
/// see [`STATUS_QUEUED_BYTES`]).
pub fn fill_status(s: &LanesSnapshot, status: &mut WorkspaceStatus) {
    if status.running.is_none() {
        status.running = s.jobs.iter().find(|j| j.started_ms.is_some()).cloned();
    }
    if status.queued.is_empty() {
        status.queued = queued_for_status(&s.jobs);
    }
    status.busy |= !s.jobs.is_empty();
    let b: &mut BazelState = &mut status.bazel;
    if let Some(h) = s.main.heap {
        b.heap_used_mb = b.heap_used_mb.or(u32_mb(h.used_mb));
        b.heap_max_mb = b.heap_max_mb.or(u32_mb(h.max_mb));
        b.server_pid = b.server_pid.or(h.server_pid);
    }
    if b.lock_holder.is_none() {
        b.lock_holder = s.main.lock_holder.map(|p| format!("pid {p}"));
    }
    if s.qob_enabled || s.qob.heap.is_some() {
        let q = b.qob.get_or_insert_with(QobState::default);
        if let Some(h) = s.qob.heap {
            q.heap_used_mb = q.heap_used_mb.or(u32_mb(h.used_mb));
            q.heap_max_mb = q.heap_max_mb.or(u32_mb(h.max_mb));
            q.server_pid = q.server_pid.or(h.server_pid);
        }
    }
}
