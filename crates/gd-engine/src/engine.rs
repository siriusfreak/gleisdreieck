//! The engine (docs/DESIGN.md §2.4.13, §3.2–§3.6; WP11a): per-root job queues (one Bazel command at a time per
//! workspace), per-root time-sliced ticks, the spawn/poll/drain runner with kill/release discipline, BEP polling,
//! meta bookkeeping (`job_in_progress`), interrupted-job recovery, warm-up preload and notification rate limiting.
//!
//! Rules enforced here (normative for WP11):
//! - Processes are spawned **only** inside [`Engine::tick`] for that root (bound to its window, §3.4); `submit` only
//!   queues and asks for a tick.
//! - At most one Bazel process per root, at most [`Limits::max_live_handles`] live handles in total (host: 4 of the
//!   host's 8, counting exited but unreleased handles); every handle is released right after its exit is seen, or
//!   after `kill`/`interrupt`.
//! - Each tick spends ≤ ≈ [`Limits::slice_ms`] (200 ms, `now_ms`), loops `poll` while full 1 MiB chunks come back
//!   (lossless drain) and asks for the next tick after 250 ms while output or CPU work is pending, else 500 ms while a
//!   job runs.
//! - BEP JSON is read every 2 s while the file grows and once after exit; files over [`Limits::bep_max_bytes`]
//!   (host: 16 MiB) are reported, not read.
//! - Host constants come from the engine's [`Limits`] (`Engine::with_limits`; default [`Limits::host`]).
//! - Identical `(root, title)` notifications at most once per 60 s.
//!
//! Job state machines live in their owners' modules (WP11b `sync/**`, WP11c `build.rs` …) and implement
//! [`job::Job`]; [`Engine::make_job`] maps requests to them.

pub(crate) mod hooks;
pub(crate) mod job;

mod collapse;
mod command;
#[cfg(test)]
mod tests;

use crate::persist::{self, JobMarker, Meta};
use crate::{Effect, Exit, HostIo, IoError, JobId, Level, ProcId, ProjectState, Request, Settings, Spawn, SyncStatus};
use crate::{Limits, Tick, UiAction};
use gd_bazel_cli::{BUSY_LOCK_MARKERS, BazelStatus};
use hooks::Hooks;
use job::{Abort, BazelRun, BepRead, CHANNEL_BAZEL, Job, JobCx, JobEnd, ProjectUi, RunExit, Step};
use std::collections::{BTreeMap, VecDeque};

/// Safety bound when the clock does not advance within a tick (e.g. a stepped test clock): 64 MiB per stream.
const MAX_POLLS_PER_TICK: u32 = 64;
/// Safety bound on `Job::step` calls per tick.
const MAX_STEPS_PER_TICK: u32 = 10_000;
/// A chunk this large means "more is pending" (1 MiB per stream per poll; partial UTF-8 is held back by the host).
const POLL_FULL: usize = (1 << 20) - 4;
/// Engine-wide limit of live process handles of [`Limits::host`] (≤ 4 roots × 1 process; the host allows 8).
#[cfg(test)]
pub(crate) const MAX_LIVE_HANDLES: usize = Limits::host().max_live_handles;
/// Next tick while a process runs.
pub(crate) const TICK_RUNNING_MS: u32 = 500;
/// Next tick while output or CPU work is pending (the host minimum).
pub(crate) const TICK_PENDING_MS: u32 = 250;
/// BEP re-read interval while a process runs.
const BEP_POLL_MS: u64 = 2_000;
/// Identical notifications are suppressed for this long.
const NOTIFY_INTERVAL_MS: u64 = 60_000;
/// Bound of the partial-line buffer used to scan stderr.
const CARRY_MAX: usize = 64 << 10;
/// Host argv limits (verify-process-fs §0).
const MAX_ARGS: usize = 256;
const MAX_ARG_BYTES: usize = 4096;

/// Workspace markers at the project root (§4.1).
const WORKSPACE_MARKERS: &[&str] = &["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod"];
/// Files suggesting the root lies inside a workspace (§4.1).
const INSIDE_MARKERS: &[&str] = &["BUILD", "BUILD.bazel", ".bazelproject"];

/// Result of the open-project detection (§4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Detection {
    /// Not checked yet.
    Unknown,
    /// The root contains a workspace marker.
    Workspace,
    /// No marker, but BUILD files or a project view at the root: confirmed by `bazel info workspace`.
    MaybeInside,
    /// Not a Bazel project.
    NotBazel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Preload {
    Meta,
    /// Reading index part `n` of the committed snapshot (one part per step, into `Project::preload_index`).
    Index(u32),
    Done,
}

#[derive(Debug)]
struct Queued {
    id: JobId,
    request: Option<Request>,
    job: Box<dyn Job>,
}

/// The live process of the active job.
#[derive(Debug)]
struct LiveProc {
    id: ProcId,
    run: BazelRun,
    started_ms: u64,
    retried: bool,
    tooltip: String,
    carry: String,
    lock_now: bool,
    lock_seen: bool,
    phase: Option<&'static str>,
    progress: Option<(u64, u64)>,
    bep_abs: Option<String>,
    bep_size: u64,
    bep_next_ms: u64,
    bep_dead: bool,
    /// [`BazelRun::timeout_ms`] deadline, pushed back by the time spent waiting for the server lock.
    deadline_ms: Option<u64>,
    /// Time of the previous poll (lock-wait accounting).
    polled_ms: u64,
    /// Waiting for the server lock, for the timeout: set by a lock message, cleared by any other non-blank stderr line
    /// (`lock_now` is cleared only by a progress or phase line, so a command that got the lock and then prints only
    /// other lines, e.g. `no actions running`, would never time out).
    lock_clock_paused: bool,
    /// Console copy of stderr with repeated progress lines collapsed.
    collapse: collapse::LineCollapse,
}

#[derive(Debug)]
struct Active {
    id: JobId,
    /// The request that queued the job (`None` for engine-internal jobs); queued duplicates resolve to this job.
    request: Option<Request>,
    title: String,
    tracked: bool,
    job: Box<dyn Job>,
    proc: Option<LiveProc>,
    /// A run waiting for spawn (free handle slot); `bool` = this is the exit-39 retry.
    waiting: Option<(BazelRun, bool)>,
}

/// Per-root engine data.
#[derive(Debug)]
pub(crate) struct Project {
    pub(crate) root: String,
    pub(crate) h: String,
    pub(crate) state: ProjectState,
    pub(crate) meta: Meta,
    pub(crate) ui: ProjectUi,
    pub(crate) detection: Detection,
    /// Settings of the last call that passed them (used for aborts from `close_project`).
    pub(crate) settings: Settings,
    /// `open_project` has been called (the root is adopted).
    pub(crate) opened: bool,
    /// Session data shared by this root's sync jobs (WP11b, `crate::sync::SyncSession`).
    pub(crate) sync: crate::sync::SessionRef,
    /// File-change and idle bookkeeping (WP11c, `crate::changes`).
    pub(crate) changes: crate::changes::Watch,
    preload: Preload,
    /// The index parts read so far (preload).
    preload_index: Option<gd_index::TargetIndex>,
    recovered: bool,
    /// Recovery found an interrupted job this session: `syncOnOpen = ifNeeded` does not start a sync by itself (the
    /// notification offers [Sync]), so a sync that kills the instance is not restarted at every adoption.
    interrupted: bool,
    queue: VecDeque<Queued>,
    active: Option<Active>,
    notified: BTreeMap<String, u64>,
}

impl Project {
    fn new(root: &str) -> Self {
        Self {
            root: root.to_string(),
            h: persist::root_hash(root),
            state: ProjectState::new(root),
            meta: Meta::new(root),
            ui: ProjectUi::default(),
            detection: Detection::Unknown,
            settings: Settings::default(),
            opened: false,
            sync: crate::sync::SessionRef::default(),
            changes: crate::changes::Watch::default(),
            preload: Preload::Meta,
            preload_index: None,
            recovered: false,
            interrupted: false,
            queue: VecDeque::new(),
            active: None,
            notified: BTreeMap::new(),
        }
    }

    fn busy(&self) -> bool {
        self.active.is_some() || !self.queue.is_empty()
    }

    /// A sync job of this root is running or queued (WP11c: out-of-date marks wait for it).
    fn sync_pending(&self) -> bool {
        let is_sync = |k: crate::JobKind| {
            matches!(k, crate::JobKind::QuickSync | crate::JobKind::Sync | crate::JobKind::PartialSync)
        };
        self.active.as_ref().is_some_and(|a| is_sync(a.job.kind())) || self.queue.iter().any(|q| is_sync(q.job.kind()))
    }

    /// The WP11c change context over this project's parts.
    fn change_cx<'a>(&'a mut self, io: &'a mut dyn HostIo, settings: &'a Settings) -> crate::changes::ChangeCx<'a> {
        let busy = self.busy();
        let sync_pending = self.sync_pending();
        let in_build_window = self.sync.borrow().in_build_window;
        crate::changes::ChangeCx {
            io,
            root: &self.root,
            settings,
            state: &mut self.state,
            meta: &self.meta,
            ui: &mut self.ui,
            watch: &mut self.changes,
            busy,
            sync_pending,
            in_build_window,
        }
    }
}

/// Engine-level resources borrowed by the runner.
struct Env<'a> {
    settings: &'a Settings,
    hooks: Hooks,
    limits: Limits,
    data_dir: &'a mut Option<String>,
    live: &'a mut BTreeMap<ProcId, String>,
}

/// Builds a [`JobCx`] from the disjoint parts of a project.
macro_rules! cx {
    ($io:expr, $env:expr, $out:expr, $id:expr, $root:expr, $h:expr, $state:expr, $meta:expr, $ui:expr) => {
        JobCx {
            io: $io,
            root: $root,
            h: $h,
            settings: $env.settings,
            state: $state,
            meta: $meta,
            job: $id,
            hooks: $env.hooks,
            limits: $env.limits,
            stop: None,
            ui: $ui,
            data_dir: &mut *$env.data_dir,
            out: $out,
        }
    };
}

/// Projects, per-root job queues and process bookkeeping.
#[derive(Debug, Default)]
pub struct Engine {
    projects: BTreeMap<String, Project>,
    next_job: JobId,
    hooks: Hooks,
    data_dir: Option<String>,
    /// Live process handles → root.
    live: BTreeMap<ProcId, String>,
    /// Rate limiter for notifications without a root.
    notified: BTreeMap<String, u64>,
    /// Identity of the host session (see [`Engine::set_host_session`]).
    host_session: Option<String>,
    /// Host constants and in-IDE guards ([`Limits::host`] by default).
    limits: Limits,
}

impl Engine {
    /// Sets the identity of the host session (an opaque token that is the same for every plugin instance of one IDE
    /// run and differs between runs). With it, [`Engine::open_project`] runs the open logic (`syncOnOpen`, the
    /// once-per-session notifications) once per root and session, also across idle reclaims and plugin restarts:
    /// the token and the shown notification keys are kept in the root's meta. Without it (`None`, the default)
    /// every new engine treats its first adoption as the project being opened.
    pub fn set_host_session(&mut self, token: Option<&str>) {
        self.host_session = token.filter(|t| !t.is_empty()).map(str::to_string);
    }

    /// An engine without projects (same as `Engine::default()`, which the plugin state uses), with
    /// [`Limits::host`].
    pub fn new() -> Self {
        Self::default()
    }

    /// An engine without projects and with the given limits ([`Limits::native`] in the daemon, §5.9).
    pub fn with_limits(limits: Limits) -> Self {
        Self { limits, ..Self::default() }
    }

    /// The limits of this engine.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    #[cfg(test)]
    pub(crate) fn with_hooks(hooks: Hooks) -> Self {
        Self { hooks, ..Self::default() }
    }

    /// Cheap, spawn-free: reads `meta` and `index-<h>.json` for one root in slices (warm-up, §3.6). Returns true when
    /// done. A meta whose snapshot version is not current or whose shard files are missing is treated as "never
    /// synced" (the index is then not loaded).
    pub fn preload(&mut self, io: &mut dyn HostIo, root: &str, budget_ms: u32) -> bool {
        let hooks = self.hooks;
        let p = self.projects.entry(root.to_string()).or_insert_with(|| Project::new(root));
        preload_project(io, p, hooks, budget_ms)
    }

    /// Called once the root is "adopted" (first call from its window, §3.6): detect, maybe auto-sync.
    ///
    /// Emits the root's status item, the "no permission" / "restricted mode" notifications (once per session), the
    /// interrupted-job notification (if `recover` has not shown it), and queues the automatic sync of `syncOnOpen`.
    pub fn open_project(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings) -> Tick {
        let _ = self.preload(io, root, u32::MAX);
        let mut out = Vec::new();
        let program = (self.hooks.program)(&s.program, &|c: &str| io.has_capability(c));
        let trusted = io.trusted(root);
        let session = self.host_session.clone();
        let Some(p) = self.projects.get_mut(root) else { return Tick::default() };
        p.opened = true;
        p.settings.clone_from(s);
        if p.detection == Detection::Unknown {
            p.detection = detect(io, root);
        }
        if p.detection == Detection::NotBazel {
            return Tick::default();
        }
        // A new instance adopting a root this host session already opened (idle reclaim, plugin restart): the
        // project was not just opened, so no `syncOnOpen` and no repeated once-per-session notifications.
        let reopened = match session.as_deref() {
            Some(t) if p.meta.session.as_deref() == Some(t) => {
                p.ui.once.extend(p.meta.session_once.iter().cloned());
                true
            }
            Some(t) => {
                p.meta.session = Some(t.to_string());
                p.meta.session_once.clear();
                if let Err(e) = p.meta.save(io) {
                    out.push(Effect::Output {
                        channel: CHANNEL_BAZEL,
                        text: format!("[gleisdreieck] cannot save meta: {e}\n"),
                    });
                }
                false
            }
            None => false,
        };
        let now = io.now_ms();
        if !trusted {
            job::push_status(&mut p.ui, &mut out, root, "Bazel: restricted mode", "Trust the project to run Bazel");
            if p.ui.once.insert("restricted".into()) {
                out.push(job::notify(
                    root,
                    Level::Warning,
                    "Trust the project to run Bazel",
                    "Bazel jobs and run configurations are disabled in Restricted Mode.",
                    Vec::new(),
                ));
            }
        } else if program.is_none() {
            job::push_status(&mut p.ui, &mut out, root, "Bazel: no permission", "Allow running bazel or bazelisk");
            if p.ui.once.insert("no-program".into()) {
                out.push(job::notify(
                    root,
                    Level::Info,
                    "Bazel workspace detected",
                    "Allow running bazel to import targets.",
                    vec![
                        UiAction::new("Grant access", "open-permissions"),
                        UiAction::new("Open project view", "open-project-view"),
                    ],
                ));
            }
        } else if !p.busy() {
            let (text, tooltip) = resting_status(&p.state, now);
            job::push_status(&mut p.ui, &mut out, root, &text, &tooltip);
        }
        out.extend(self.recover_effects(io, root));

        // After an interrupted job, `ifNeeded` only notifies (§4.1 "Interrupted job recovery"); `always` still syncs.
        let interrupted = self.projects.get(root).is_some_and(|p| p.interrupted);
        if !reopened
            && trusted
            && program.is_some()
            && s.sync_on_open != "never"
            && !(interrupted && s.sync_on_open == "ifNeeded")
        {
            if let Some(p) = self.projects.get(root)
                && !p.busy()
                && !p.state.is_large()
                && s.sync_on_open == "ifNeeded"
                && matches!(p.state.status, SyncStatus::Synced { partial: false, .. })
            {
                // WP11b: `bazel info` decides whether the complete last sync is still current (§4.1).
                let job = crate::sync::if_needed_job(s.build_on_sync, &p.sync);
                self.push_job(root, None, job);
            }
            for r in self.open_sync_requests(io, root, s) {
                if let Err(e) = self.queue_request(io, root, s, r) {
                    out.push(Effect::Output {
                        channel: CHANNEL_BAZEL,
                        text: format!("[gleisdreieck] automatic sync not started: {e}\n"),
                    });
                }
            }
        }
        self.finish(io, root, out)
    }

    /// The automatic sync requests of `syncOnOpen` (§4.1): first open → quick sync, then a full sync (which ends as
    /// `QueryOnly`, with the grant notification, when `project.write` is missing); re-open → full sync for `always`,
    /// or for `ifNeeded` when the last outcome was not complete or the project is out of date. `ifNeeded` after a
    /// complete sync queues the `bazel info` check job instead (`open_project`, WP11b).
    fn open_sync_requests(&self, _io: &mut dyn HostIo, root: &str, s: &Settings) -> Vec<Request> {
        let Some(p) = self.projects.get(root) else { return Vec::new() };
        if p.busy() {
            return Vec::new();
        }
        let build = s.build_on_sync;
        // In-IDE guards (§7.1): after a `TooLarge` sync nothing starts by itself; a large root gets no automatic
        // full sync (the guarded quick sync of a first open still runs).
        if p.state.too_large.is_some() {
            return Vec::new();
        }
        let large = p.state.large_build_files.is_some();
        match &p.state.status {
            SyncStatus::NeverSynced if large => vec![Request::QuickSync],
            SyncStatus::NeverSynced => vec![Request::QuickSync, Request::Sync { build }],
            SyncStatus::Synced { partial: false, .. } if s.sync_on_open != "always" => Vec::new(),
            _ if large => Vec::new(),
            _ => vec![Request::Sync { build }],
        }
    }

    /// Kills and releases this root's processes explicitly (they may not be bound to the closing window) and forgets
    /// the root. Other roots are not touched. `meta.job_in_progress` is kept: the next open reports the interrupted
    /// sync.
    pub fn close_project(&mut self, io: &mut dyn HostIo, root: &str) -> Tick {
        let Some(mut p) = self.projects.remove(root) else { return Tick::default() };
        let mut out = Vec::new();
        let settings = p.settings.clone();
        let mut env = Env {
            settings: &settings,
            hooks: self.hooks,
            limits: self.limits,
            data_dir: &mut self.data_dir,
            live: &mut self.live,
        };
        abort_active(io, &mut p, &mut env, &mut out, Abort::Closed);
        for q in p.queue.drain(..) {
            out.push(Effect::JobFinished { root: root.to_string(), job: q.id, kind: q.job.kind(), ok: false });
        }
        // Any stray handle of this root (none expected) is killed as well.
        let stray: Vec<ProcId> = self.live.iter().filter(|(_, r)| r.as_str() == root).map(|(id, _)| *id).collect();
        for id in stray {
            let _ = io.kill(id);
            io.release(id);
            self.live.remove(&id);
        }
        Tick { effects: out, next_tick_ms: None }
    }

    /// Queues a request for this root (processes start at the root's next tick). `Cancel` acts immediately.
    /// `Err` = the request was refused (untrusted root, no program granted, unknown job, not available).
    pub fn submit(
        &mut self,
        io: &mut dyn HostIo,
        root: &str,
        s: &Settings,
        r: Request,
    ) -> Result<(JobId, Tick), String> {
        if let Request::Cancel(id) = r {
            return self.cancel(io, root, s, id).map(|t| (id, t));
        }
        let id = self.queue_request(io, root, s, r)?;
        Ok((id, self.finish(io, root, Vec::new())))
    }

    /// Validates and queues a request (no effects).
    fn queue_request(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings, r: Request) -> Result<JobId, String> {
        let needs_bazel = !matches!(r, Request::WriteModel | Request::ApplyIdeSettings | Request::AddGitignore);
        if needs_bazel {
            if !io.trusted(root) {
                return Err("Restricted Mode: trust the project to run Bazel".into());
            }
            if (self.hooks.program)(&s.program, &|c: &str| io.has_capability(c)).is_none() {
                return Err("running Bazel is not allowed: grant 'process:bazel' or 'process:bazelisk' \
                            (Settings › Plugins)"
                    .into());
            }
        }
        let p = self.projects.entry(root.to_string()).or_insert_with(|| Project::new(root));
        p.settings.clone_from(s);
        if let Some(q) = p.queue.iter().find(|q| q.request.as_ref() == Some(&r)) {
            return Ok(q.id);
        }
        // The same sync is already running (e.g. [Sync] of the interrupted-sync notification while the sync it asks
        // for runs): no second one behind it.
        if matches!(r, Request::Sync { .. } | Request::QuickSync)
            && let Some(a) = p.active.as_ref().filter(|a| a.request.as_ref() == Some(&r))
        {
            return Ok(a.id);
        }
        let job = Self::make_job(&r, &p.sync)?;
        Ok(self.push_job(root, Some(r), job))
    }

    /// Maps a request to its job. WP11b (syncs) and WP11c (builds, model requests) replace their arms.
    fn make_job(r: &Request, sync: &crate::sync::SessionRef) -> Result<Box<dyn Job>, String> {
        use crate::model_write::{self, ModelRequest};
        if let Some(job) = crate::sync::job_for(r, sync) {
            return job;
        }
        match r {
            // WP11c: commands that feed the stream diagnostics parser (the `start_run` fallback, §4.4.3).
            Request::Command { args, title, channel, diagnostics: true } => {
                crate::build::command_job(args, title, channel)
            }
            Request::Command { args, title, channel, diagnostics: false } => {
                if args.is_empty() {
                    return Err("empty Bazel command".into());
                }
                Ok(Box::new(command::CommandJob::new(args.clone(), title.clone(), channel, false)))
            }
            Request::QuickSync | Request::Sync { .. } | Request::SyncPatterns { .. } => {
                Err("internal: sync request without a sync job".into())
            }
            Request::Build { patterns, title } => crate::build::build_job(patterns, title),
            Request::WriteModel => Ok(model_write::job(ModelRequest::WriteModel)),
            Request::ApplyIdeSettings => Ok(model_write::job(ModelRequest::ApplyIdeSettings)),
            Request::AddGitignore => Ok(model_write::job(ModelRequest::AddGitignore)),
            Request::Cancel(_) => Err("cancel is not a job".into()),
        }
    }

    /// Queues a job for `root` (creating the project entry) and returns its id. Extension point for jobs that are
    /// not created from a `Request` (WP11b/WP11c follow-up jobs, tests).
    pub(crate) fn push_job(&mut self, root: &str, request: Option<Request>, job: Box<dyn Job>) -> JobId {
        self.next_job = self.next_job.saturating_add(1);
        let id = self.next_job;
        let p = self.projects.entry(root.to_string()).or_insert_with(|| Project::new(root));
        p.queue.push_back(Queued { id, request, job });
        id
    }

    fn cancel(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings, id: JobId) -> Result<Tick, String> {
        let Some(p) = self.projects.get_mut(root) else { return Err(format!("no job {id} for this project")) };
        let mut out = Vec::new();
        if p.active.as_ref().is_some_and(|a| a.id == id) {
            let mut env = Env {
                settings: s,
                hooks: self.hooks,
                limits: self.limits,
                data_dir: &mut self.data_dir,
                live: &mut self.live,
            };
            abort_active(io, p, &mut env, &mut out, Abort::Cancelled);
        } else if let Some(pos) = p.queue.iter().position(|q| q.id == id) {
            if let Some(q) = p.queue.remove(pos) {
                out.push(Effect::JobFinished { root: root.to_string(), job: q.id, kind: q.job.kind(), ok: false });
            }
        } else {
            return Err(format!("no job {id} for this project"));
        }
        Ok(self.finish(io, root, out))
    }

    /// Advances **only this root's** jobs (spawn, poll, parse, persist); ≤ ~200 ms CPU per call (time-sliced via
    /// `now_ms`). Within the slice it loops `poll` while full 1 MiB chunks come back (lossless drain).
    pub fn tick(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings) -> Tick {
        // WP11c: a debounced automatic partial sync whose time has come is queued first (§4.2.4).
        let now = io.now_ms();
        let Some(p) = self.projects.get_mut(root) else { return Tick::default() };
        let mut out = Vec::new();
        if let Some(r) = crate::changes::due_request(&mut p.changes, now, s)
            && let Err(e) = self.queue_request(io, root, s, r)
        {
            out.push(Effect::Output {
                channel: CHANNEL_BAZEL,
                text: format!("[gleisdreieck] automatic partial sync not started: {e}\n"),
            });
        }
        let Some(p) = self.projects.get_mut(root) else { return Tick::default() };
        p.settings.clone_from(s);
        let mut env = Env {
            settings: s,
            hooks: self.hooks,
            limits: self.limits,
            data_dir: &mut self.data_dir,
            live: &mut self.live,
        };
        let next = run_tick(io, p, &mut env, &mut out);
        // WP11c: deferred out-of-date marks, the "Build OK" revert, run-configuration refresh.
        let next = crate::changes::after_tick(&mut p.change_cx(io, s), next, &mut out);
        let mut t = self.finish(io, root, out);
        t.next_tick_ms = next;
        t
    }

    /// File-change classification (§4.2.5, WP11c `crate::changes`): configuration changes mark the root out of date
    /// (with a [Sync] notification unless `autoSync = off`), BUILD changes queue a debounced partial sync
    /// (`autoSync = partial`) or mark it out of date (`notify`), new source files outside the index give
    /// `FileNotes`. Our own files are ignored.
    pub fn files_changed(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings, abs_paths: &[String]) -> Tick {
        let Some(p) = self.projects.get_mut(root) else { return Tick::default() };
        p.settings.clone_from(s);
        let mut out = Vec::new();
        let wanted = crate::changes::files_changed(&mut p.change_cx(io, s), abs_paths, &mut out);
        let mut t = self.finish(io, root, out);
        t.next_tick_ms = match (t.next_tick_ms, wanted) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        t
    }

    /// The project data of a root (after `preload`, `open_project` or `submit`).
    pub fn project(&self, root: &str) -> Option<&ProjectState> {
        self.projects.get(root).map(|p| &p.state)
    }

    /// A Bazel job is queued or running.
    pub fn busy(&self, root: &str) -> bool {
        self.projects.get(root).is_some_and(Project::busy)
    }

    /// The plugin's BUILD file glob of `root` returned `count` files (a result of exactly [`crate::FIND_CAP`] means
    /// "at least"). At [`Limits::large_build_files`] or more the root is *large* (§7.1): status tooltip, no automatic
    /// full sync; below, the mark is cleared. The mark is persisted in the meta (so the next open knows it before the
    /// glob ran). Returns the updated resting status when it changed and the root is idle.
    pub fn note_build_files(&mut self, io: &mut dyn HostIo, root: &str, count: u32) -> Tick {
        let large = self.limits.is_large(count).then_some(count);
        let hooks = self.hooks;
        let p = self.projects.entry(root.to_string()).or_insert_with(|| Project::new(root));
        if p.preload == Preload::Meta {
            preload_project(io, p, hooks, 0);
        }
        if p.state.large_build_files.is_some() == large.is_some() {
            p.state.large_build_files = p.state.large_build_files.and(large);
            return Tick::default();
        }
        p.state.large_build_files = large;
        p.meta.large_build_files = large;
        let mut out = Vec::new();
        if let Err(e) = p.meta.save(io) {
            out.push(Effect::Output {
                channel: CHANNEL_BAZEL,
                text: format!("[gleisdreieck] cannot save meta: {e}\n"),
            });
        }
        if p.opened && !p.busy() {
            let (text, tooltip) = resting_status(&p.state, io.now_ms());
            job::push_status(&mut p.ui, &mut out, root, &text, &tooltip);
        }
        self.finish(io, root, out)
    }

    /// The sync session of a root (WP11b): e.g. whether a full sync is between S3 and S9 (WP11c, §4.2.5).
    #[allow(dead_code, reason = "read by WP11c's change classification and by tests")]
    pub(crate) fn sync_session(&self, root: &str) -> Option<crate::sync::SessionRef> {
        self.projects.get(root).map(|p| p.sync.clone())
    }

    /// Interrupted job (meta) → notify. Shown once per session: clears `meta.job_in_progress`, marks the project out
    /// of date and offers [Sync].
    pub fn recover(&mut self, io: &mut dyn HostIo, root: &str) -> Tick {
        let out = self.recover_effects(io, root);
        self.finish(io, root, out)
    }

    fn recover_effects(&mut self, io: &mut dyn HostIo, root: &str) -> Vec<Effect> {
        let p = self.projects.entry(root.to_string()).or_insert_with(|| Project::new(root));
        if p.preload == Preload::Meta {
            let _ = self.preload(io, root, u32::MAX);
        }
        let Some(p) = self.projects.get_mut(root) else { return Vec::new() };
        if p.recovered || p.active.is_some() {
            return Vec::new();
        }
        p.recovered = true;
        let Some(marker) = p.meta.job_in_progress.take() else { return Vec::new() };
        p.interrupted = true;
        let _ = p.meta.save(io);
        p.state.status = SyncStatus::OutOfDate;
        let mut out = vec![job::notify(
            root,
            Level::Warning,
            "The last Bazel sync was interrupted",
            &format!(
                "\"{}\" did not finish (the IDE or the plugin stopped while it ran). Sync again to update the targets.",
                marker.title
            ),
            vec![UiAction::new("Sync", "sync")],
        )];
        let (text, tooltip) = resting_status(&p.state, io.now_ms());
        job::push_status(&mut p.ui, &mut out, root, &text, &tooltip);
        out
    }

    /// Rate-limits notifications and computes the default `next_tick_ms` (250 ms while the root is busy).
    fn finish(&mut self, io: &mut dyn HostIo, root: &str, effects: Vec<Effect>) -> Tick {
        let now = io.now_ms();
        let Engine { projects, notified, host_session, .. } = self;
        let mut p = projects.get_mut(root);
        // Once-per-session notification keys survive a new instance of the same host session.
        if let Some(p) = p.as_deref_mut()
            && p.active.is_none()
            && host_session.is_some()
            && p.meta.session == *host_session
            && p.ui.once != p.meta.session_once
        {
            p.meta.session_once.clone_from(&p.ui.once);
            let _ = p.meta.save(io);
        }
        if effects.iter().any(|e| matches!(e, Effect::Notify { .. })) {
            // Expired entries are dropped so the maps stay bounded over a long session.
            let fresh = |_: &String, last: &mut u64| now.saturating_sub(*last) < NOTIFY_INTERVAL_MS;
            notified.retain(fresh);
            if let Some(p) = p.as_deref_mut() {
                p.notified.retain(fresh);
            }
        }
        let effects = effects
            .into_iter()
            .filter(|e| {
                let Effect::Notify { root: r, title, .. } = e else { return true };
                let map = match (r, p.as_deref_mut()) {
                    (Some(_), Some(p)) => &mut p.notified,
                    _ => &mut *notified,
                };
                let key = format!("{}\u{0}{title}", r.as_deref().unwrap_or_default());
                match map.get(&key) {
                    Some(&last) if now.saturating_sub(last) < NOTIFY_INTERVAL_MS => false,
                    _ => {
                        map.insert(key, now);
                        true
                    }
                }
            })
            .collect();
        let busy = p.is_some_and(|p| p.busy());
        Tick { effects, next_tick_ms: busy.then_some(TICK_PENDING_MS) }
    }
}

/// The preload steps of one project (see [`Engine::preload`]); also run to completion before the first job of a root
/// starts, so a job never saves (and thereby overwrites) a meta record that was not loaded.
fn preload_project(io: &mut dyn HostIo, p: &mut Project, hooks: Hooks, budget_ms: u32) -> bool {
    let start = io.now_ms();
    loop {
        match p.preload {
            Preload::Done => return true,
            Preload::Meta => {
                if let Some(meta) = Meta::load(io, &p.root) {
                    p.meta = meta;
                }
                p.state.too_large = p.meta.too_large;
                p.state.large_build_files = p.meta.large_build_files;
                if p.meta.claims_snapshot() && p.meta.shards_present(io) {
                    p.preload = Preload::Index(0);
                    p.preload_index = Some(gd_index::TargetIndex::default());
                } else {
                    p.meta.forget_snapshot();
                    p.preload = Preload::Done;
                }
            }
            Preload::Index(n) => {
                let names = p.meta.index_names();
                let part = names.get(n as usize).map(|name| {
                    let text = io.read_data(name);
                    match text.ok().flatten().map(|t| persist::index_from_json(&t)) {
                        Some(Ok(part)) => Ok(part),
                        _ => Err(()),
                    }
                });
                let last = n as usize + 1 >= names.len();
                match part {
                    Some(Ok(part)) if !last => {
                        if let Some(acc) = p.preload_index.as_mut() {
                            persist::append_index_part(acc, part);
                        }
                        p.preload = Preload::Index(n.saturating_add(1));
                    }
                    // Every part is written before the meta (commit order): without one the snapshot is unusable.
                    Some(Err(())) | None => {
                        p.preload = Preload::Done;
                        p.preload_index = None;
                        p.meta.forget_snapshot();
                    }
                    Some(Ok(part)) => {
                        p.preload = Preload::Done;
                        if let Some(acc) = p.preload_index.as_mut() {
                            persist::append_index_part(acc, part);
                        }
                        let mut index = p.preload_index.take().unwrap_or_default();
                        (hooks.finish_index)(&mut index);
                        p.state.index = index;
                        let partial = !matches!(p.meta.outcome, Some(gd_sync::snapshot::Outcome::Complete));
                        let at_ms = p.meta.last_sync_ms.unwrap_or_default();
                        if p.active.is_none() {
                            p.state.status = SyncStatus::Synced { at_ms, partial };
                        }
                    }
                }
            }
        }
        if p.preload != Preload::Done && io.now_ms().saturating_sub(start) >= u64::from(budget_ms) {
            return false;
        }
    }
}

/// Marker check at the project root (§4.1). Errors count as "absent".
fn detect(io: &mut dyn HostIo, root: &str) -> Detection {
    let mut exists = |rel: &str| matches!(io.project_exists(root, rel), Ok(true));
    if WORKSPACE_MARKERS.iter().any(|m| exists(m)) {
        Detection::Workspace
    } else if INSIDE_MARKERS.iter().any(|m| exists(m)) {
        Detection::MaybeInside
    } else {
        Detection::NotBazel
    }
}

/// The status item of a root without running job: `(text, tooltip)`.
pub(crate) fn resting_status(state: &ProjectState, now: u64) -> (String, String) {
    let tooltip = match &state.status {
        SyncStatus::NeverSynced => "This Bazel project has not been synced yet".to_string(),
        SyncStatus::Syncing => "A sync is running".to_string(),
        SyncStatus::Synced { at_ms, partial } => {
            let how = if *partial { " (partial: some targets are missing)" } else { "" };
            format!("Last sync {}{how}", age(now, *at_ms))
        }
        SyncStatus::OutOfDate => "Bazel files changed since the last sync".to_string(),
        SyncStatus::Failed(msg) => msg.clone(),
    };
    // In-IDE guards (§7.1): the `TooLarge` status replaces the resting one; a large root says so in the tooltip.
    // A later, different failure (say a partial sync, which keeps the marker) is not hidden behind it: the status
    // says "sync failed" with that message, and the marker's reason follows in the tooltip.
    if let Some(t) = &state.too_large
        && state.status != SyncStatus::Syncing
    {
        let reason = t.reason();
        return match &state.status {
            SyncStatus::Failed(msg) if *msg != reason => {
                (state.status.status_text().to_string(), format!("{tooltip}\n{reason}"))
            }
            SyncStatus::Failed(_) => (crate::TooLarge::STATUS.to_string(), reason),
            _ => (crate::TooLarge::STATUS.to_string(), format!("{reason} {tooltip}.")),
        };
    }
    if let Some(n) = state.large_build_files {
        let tip = format!(
            "{tooltip}\nLarge repository ({}+ BUILD files): no automatic full sync in in-IDE mode; install \
             gleisdreieck-daemon to index all targets",
            group_thousands(u64::from(n))
        );
        return (state.status.status_text().to_string(), tip);
    }
    (state.status.status_text().to_string(), tooltip)
}

/// "just now", "5 min ago", "3 h ago", "2 d ago".
pub(crate) fn age(now: u64, at: u64) -> String {
    let s = now.saturating_sub(at) / 1000;
    match s {
        0..60 => "just now".to_string(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86_400),
    }
}

/// "850 ms", "1.5 s", "2 min 5 s".
pub(crate) fn fmt_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{}.{} s", ms / 1000, (ms % 1000) / 100)
    } else {
        format!("{} min {} s", ms / 60_000, (ms % 60_000) / 1000)
    }
}

/// `1234567` → `"1,234,567"`.
pub(crate) fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Shell-style rendering of an argv for logs.
pub(crate) fn render_argv(program: &str, args: &[String]) -> String {
    let mut s = program.to_string();
    for a in args {
        s.push(' ');
        let plain = !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-~^".contains(c));
        if plain {
            s.push_str(a);
        } else {
            s.push('\'');
            s.push_str(&a.replace('\'', r"'\''"));
            s.push('\'');
        }
    }
    s
}

/// Cuts after at most `max` bytes on a char boundary and appends an ellipsis when something was cut.
fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let cut = s.floor_char_boundary(max);
    format!("{}…", s.get(..cut).unwrap_or_default())
}

enum Next {
    Continue,
    Return(Option<u32>),
    Abort(Abort),
    Finish(JobEnd),
}

/// One tick of a root: start queued jobs, spawn/poll/drain processes, step jobs; bounded by the time slice.
fn run_tick(io: &mut dyn HostIo, p: &mut Project, env: &mut Env<'_>, out: &mut Vec<Effect>) -> Option<u32> {
    let start = io.now_ms();
    let mut polls = 0u32;
    let mut steps = 0u32;
    loop {
        if p.active.is_none() {
            let q = p.queue.pop_front()?;
            if p.preload != Preload::Done {
                preload_project(io, p, env.hooks, u32::MAX);
            }
            start_job(io, p, out, q);
            continue;
        }
        if io.now_ms().saturating_sub(start) >= env.limits.slice_ms {
            return Some(TICK_PENDING_MS);
        }
        let next = {
            let Project { root, h, state, meta, ui, active, .. } = p;
            let Some(a) = active.as_mut() else { continue };
            if a.proc.is_some() {
                if polls >= MAX_POLLS_PER_TICK {
                    Next::Return(Some(TICK_PENDING_MS))
                } else {
                    polls += 1;
                    let mut cx = cx!(io, env, out, a.id, root, h, state, meta, ui);
                    poll_once(&mut cx, a, env.live)
                }
            } else if let Some((run, retried)) = a.waiting.take() {
                if env.live.len() >= env.limits.max_live_handles {
                    a.waiting = Some((run, retried));
                    let tip = format!(
                        "The plugin runs at most {} Bazel processes at a time; this job starts when one ends",
                        env.limits.max_live_handles
                    );
                    job::push_status(ui, out, root, "Bazel: waiting for a free process slot", &tip);
                    Next::Return(Some(TICK_RUNNING_MS))
                } else {
                    match spawn_run(io, a, root, state, ui, env, out, run, retried) {
                        Ok(()) => Next::Continue,
                        Err(e) => Next::Abort(Abort::SpawnFailed(e)),
                    }
                }
            } else if steps >= MAX_STEPS_PER_TICK {
                Next::Return(Some(TICK_PENDING_MS))
            } else {
                steps += 1;
                let mut cx = cx!(io, env, out, a.id, root, h, state, meta, ui);
                match a.job.step(&mut cx) {
                    Step::Run(run) => {
                        a.waiting = Some((run, false));
                        Next::Continue
                    }
                    Step::Continue => Next::Continue,
                    Step::Yield => Next::Return(Some(TICK_PENDING_MS)),
                    Step::Done(end) => Next::Finish(end),
                }
            }
        };
        match next {
            Next::Continue => {}
            Next::Return(n) => return n,
            Next::Abort(why) => abort_active(io, p, env, out, why),
            Next::Finish(end) => finish_active(io, p, out, end),
        }
    }
}

/// Makes a queued job the active one (no spawn yet).
fn start_job(io: &mut dyn HostIo, p: &mut Project, out: &mut Vec<Effect>, q: Queued) {
    let title = q.job.title();
    let tracked = q.job.tracked();
    p.state.active_job = Some((q.id, q.job.kind()));
    if tracked {
        p.meta.job_in_progress =
            Some(JobMarker { kind: q.job.kind().name().to_string(), title: title.clone(), started_ms: io.now_ms() });
        if let Err(e) = p.meta.save(io) {
            out.push(Effect::Output {
                channel: CHANNEL_BAZEL,
                text: format!("[gleisdreieck] cannot save meta: {e}\n"),
            });
        }
    }
    job::push_status(&mut p.ui, out, &p.root, "Bazel: running", &title);
    p.active = Some(Active { id: q.id, request: q.request, title, tracked, job: q.job, proc: None, waiting: None });
}

/// Writes the run's files, truncates its BEP file and spawns it.
#[allow(clippy::too_many_arguments)]
fn spawn_run(
    io: &mut dyn HostIo,
    a: &mut Active,
    root: &str,
    state: &mut ProjectState,
    ui: &mut ProjectUi,
    env: &mut Env<'_>,
    out: &mut Vec<Effect>,
    run: BazelRun,
    retried: bool,
) -> Result<(), IoError> {
    let program = (env.hooks.program)(&env.settings.program, &|c: &str| io.has_capability(c))
        .ok_or_else(|| IoError::Denied("no Bazel program granted (process:bazel or process:bazelisk)".into()))?;
    if run.args.len() > MAX_ARGS {
        return Err(IoError::Invalid(format!("too many arguments ({} > {MAX_ARGS})", run.args.len())));
    }
    if let Some(long) = run.args.iter().find(|a| a.len() > MAX_ARG_BYTES) {
        return Err(IoError::Invalid(format!("argument longer than {MAX_ARG_BYTES} bytes: {}", truncate(long, 60))));
    }
    for (name, text) in &run.files {
        io.write_data(name, text)?;
    }
    let mut bep_abs = None;
    if let Some(name) = &run.bep {
        io.write_data(name, "")?;
        let dir = job::data_dir(io, env.data_dir)?;
        bep_abs = Some(persist::data_path(&dir, name));
        state.last_bep_dir = dir;
    }
    let lossless = run.lossless.map(|n| n.min(env.limits.max_lossless_bytes));
    let spawn = Spawn { program: program.to_string(), args: run.args.clone(), env: run.env.clone(), lossless };
    let id = io.spawn(root, &spawn)?;
    env.live.insert(id, root.to_string());
    let argv = render_argv(program, &run.args);
    let header = format!("[gleisdreieck] $ {argv}\n");
    out.push(Effect::Output { channel: run.channel, text: header.clone() });
    if run.channel != CHANNEL_BAZEL {
        out.push(Effect::Output { channel: CHANNEL_BAZEL, text: header });
    }
    let tooltip = truncate(&format!("{}\n$ {argv}", a.title), 400);
    let text = if run.label.is_empty() { "Bazel: running".to_string() } else { format!("Bazel: {}", run.label) };
    job::push_status(ui, out, root, &text, &tooltip);
    let now = io.now_ms();
    let run_deadline = run.timeout_ms.map(|t| now.saturating_add(t));
    a.proc = Some(LiveProc {
        id,
        run,
        started_ms: now,
        retried,
        tooltip,
        carry: String::new(),
        lock_now: false,
        lock_seen: false,
        phase: None,
        progress: None,
        bep_abs,
        bep_size: 0,
        bep_next_ms: now.saturating_add(BEP_POLL_MS),
        bep_dead: false,
        deadline_ms: run_deadline,
        polled_ms: now,
        lock_clock_paused: false,
        collapse: collapse::LineCollapse::default(),
    });
    Ok(())
}

/// Scans complete stderr lines for lock markers, progress and phases.
fn scan_stderr(proc: &mut LiveProc, text: &str, hooks: Hooks, flush: bool) {
    proc.carry.push_str(text);
    let mut rest = std::mem::take(&mut proc.carry);
    let tail_start = if flush { rest.len() } else { rest.rfind('\n').map_or(0, |i| i + 1) };
    let tail = rest.split_off(tail_start);
    for line in rest.lines() {
        let line = line.trim_end_matches('\r');
        if BUSY_LOCK_MARKERS.iter().any(|m| line.contains(m)) {
            proc.lock_now = true;
            proc.lock_seen = true;
            proc.lock_clock_paused = true;
            continue;
        }
        if !line.trim().is_empty() {
            proc.lock_clock_paused = false;
        }
        if let Some(pr) = (hooks.progress)(line) {
            proc.progress = Some((pr.done, pr.total));
            proc.lock_now = false;
        }
        if let Some(ph) = (hooks.phase)(line) {
            proc.phase = Some(ph);
            proc.lock_now = false;
        }
    }
    proc.carry = if tail.len() > CARRY_MAX { String::new() } else { tail };
}

/// The status text of a running process.
fn run_status(proc: &LiveProc) -> (String, String) {
    if proc.lock_now {
        return (
            "Bazel: waiting for another command".to_string(),
            "Another Bazel command holds the server lock (possibly a cancelled command that the server is still \
             finishing); this job continues when it completes."
                .to_string(),
        );
    }
    let verb = if proc.run.label.is_empty() { proc.phase.unwrap_or("running") } else { proc.run.label.as_str() };
    let text = match proc.progress {
        Some((d, t)) => format!("Bazel: {verb} {}/{}", group_thousands(d), group_thousands(t)),
        None => format!("Bazel: {verb}"),
    };
    (text, proc.tooltip.clone())
}

/// Polls the active process once: forwards output, updates the status, polls the BEP and handles the exit.
fn poll_once(cx: &mut JobCx<'_>, a: &mut Active, live: &mut BTreeMap<ProcId, String>) -> Next {
    let Active { job, proc: proc_slot, waiting, .. } = a;
    let Some(proc) = proc_slot.as_mut() else { return Next::Continue };
    let chunk = match cx.io.poll(proc.id) {
        Ok(c) => c,
        Err(e) => return Next::Abort(Abort::PollFailed(e)),
    };
    let full = chunk.stdout.len() >= POLL_FULL || chunk.stderr.len() >= POLL_FULL;
    let now = cx.now();
    if !chunk.stderr.is_empty() {
        let shown = proc.collapse.feed(&chunk.stderr, now);
        cx.output(proc.run.channel, &shown);
    }
    if chunk.exit.is_some() {
        let rest = proc.collapse.finish();
        cx.output(proc.run.channel, &rest);
    }
    if !chunk.stdout.is_empty() && proc.run.stdout_to_channel {
        cx.output(proc.run.channel, &chunk.stdout);
    }
    // Time spent waiting for the server lock (another command runs) does not count toward the timeout.
    if proc.lock_clock_paused
        && let Some(d) = proc.deadline_ms.as_mut()
    {
        *d = d.saturating_add(now.saturating_sub(proc.polled_ms));
    }
    proc.polled_ms = now;
    scan_stderr(proc, &chunk.stderr, cx.hooks, chunk.exit.is_some());
    if chunk.exit.is_none() {
        let (text, tooltip) = run_status(proc);
        cx.status(&text, &tooltip);
    }
    if !chunk.stdout.is_empty() || !chunk.stderr.is_empty() {
        job.on_output(cx, &chunk.stdout, &chunk.stderr);
    }
    if let Some(why) = cx.stop.take() {
        return stop_run(cx, job.as_mut(), proc_slot, live, &why, false);
    }
    if chunk.exit.is_none()
        && let Some(timeout) = proc.run.timeout_ms
        && proc.deadline_ms.is_some_and(|d| now >= d)
    {
        let why = format!(
            "timed out after {} s; the Bazel server may still finish the command before it runs the next one",
            timeout / 1000
        );
        return stop_run(cx, job.as_mut(), proc_slot, live, &why, true);
    }
    let Some(exit) = chunk.exit else {
        read_bep(cx, job.as_mut(), proc, false);
        return if full { Next::Continue } else { Next::Return(Some(TICK_RUNNING_MS)) };
    };

    cx.io.release(proc.id);
    live.remove(&proc.id);
    read_bep(cx, job.as_mut(), proc, true);
    let code = match exit {
        Exit::Code(c) => Some(c),
        Exit::Killed => None,
    };
    let status = (cx.hooks.status_of)(code, proc.run.cmd);
    let elapsed_ms = cx.now().saturating_sub(proc.started_ms);
    let shown = code.map_or_else(|| "killed".to_string(), |c| c.to_string());
    let line = format!("[gleisdreieck] exit {shown} ({status:?}) after {}\n", fmt_duration(elapsed_ms));
    cx.output(proc.run.channel, &line);
    if proc.run.channel != CHANNEL_BAZEL {
        cx.output(CHANNEL_BAZEL, &line);
    }
    let Some(done) = proc_slot.take() else { return Next::Continue };
    if status == BazelStatus::RemoteCacheEvicted && done.run.retry_on_eviction && !done.retried {
        cx.output(done.run.channel, "[gleisdreieck] remote cache evicted (exit 39): retrying once\n");
        job.on_retry(cx);
        *waiting = Some((done.run, true));
        return Next::Continue;
    }
    job.on_exit(cx, &RunExit { exit, status, elapsed_ms, waited_for_lock: done.lock_seen, timed_out: false });
    Next::Continue
}

/// The job asked to stop its process ([`JobCx::stop_run`], e.g. an in-IDE guard), or its [`BazelRun::timeout_ms`]
/// passed (`timed_out`): kill (a timeout: interrupt, so a native host lets the server cancel the command) and release
/// it without reading more output or the BEP, then report the run as killed to [`Job::on_exit`] (no exit-39 retry).
fn stop_run(
    cx: &mut JobCx<'_>,
    job: &mut dyn Job,
    proc_slot: &mut Option<LiveProc>,
    live: &mut BTreeMap<ProcId, String>,
    why: &str,
    timed_out: bool,
) -> Next {
    let Some(mut done) = proc_slot.take() else { return Next::Continue };
    let _ = if timed_out { cx.io.interrupt(done.id) } else { cx.io.kill(done.id) };
    cx.io.release(done.id);
    let rest = done.collapse.finish();
    cx.output(done.run.channel, &rest);
    live.remove(&done.id);
    let elapsed_ms = cx.now().saturating_sub(done.started_ms);
    let line = format!("[gleisdreieck] stopped ({why}) after {}\n", fmt_duration(elapsed_ms));
    cx.output(done.run.channel, &line);
    if done.run.channel != CHANNEL_BAZEL {
        cx.output(CHANNEL_BAZEL, &line);
    }
    let status = (cx.hooks.status_of)(None, done.run.cmd);
    job.on_exit(cx, &RunExit { exit: Exit::Killed, status, elapsed_ms, waited_for_lock: done.lock_seen, timed_out });
    Next::Continue
}

/// BEP polling: every 2 s while the file grows; once after exit (`last`).
fn read_bep(cx: &mut JobCx<'_>, job: &mut dyn Job, proc: &mut LiveProc, last: bool) {
    let Some(name) = proc.run.bep.clone() else { return };
    if proc.bep_dead {
        return;
    }
    if !last {
        let now = cx.now();
        if now < proc.bep_next_ms {
            return;
        }
        proc.bep_next_ms = now.saturating_add(BEP_POLL_MS);
    }
    let size = proc.bep_abs.as_deref().map(|abs| cx.io.stat_external(abs));
    match size {
        Some(Ok(Some(n))) if n > cx.limits.bep_max_bytes => {
            proc.bep_dead = true;
            job.on_bep(cx, BepRead::TooLarge { size: n });
            return;
        }
        Some(Ok(Some(n))) if !last && n <= proc.bep_size => return,
        Some(Ok(None)) if !last => return,
        _ => {}
    }
    match cx.io.read_data(&name) {
        Ok(Some(text)) => {
            let len = u64::try_from(text.len()).unwrap_or(u64::MAX);
            if !last && len <= proc.bep_size {
                return;
            }
            proc.bep_size = len;
            job.on_bep(cx, BepRead::Text { text: &text, last });
        }
        Ok(None) if last => job.on_bep(cx, BepRead::Unreadable(IoError::NotFound(name))),
        Err(e) if last => job.on_bep(cx, BepRead::Unreadable(e)),
        Ok(None) | Err(_) => {}
    }
}

/// Stops the active job: kills and releases its process, calls `on_abort`, reports the outcome.
fn abort_active(io: &mut dyn HostIo, p: &mut Project, env: &mut Env<'_>, out: &mut Vec<Effect>, why: Abort) {
    let Some(mut a) = p.active.take() else { return };
    if let Some(mut proc) = a.proc.take() {
        let rest = proc.collapse.finish();
        if !rest.is_empty() {
            out.push(Effect::Output { channel: proc.run.channel, text: rest });
        }
        // A user cancel asks Bazel to stop (natively SIGINT, so the server cancels the command); closing a project
        // or a failed poll kills the client.
        let _ = if why == Abort::Cancelled { io.interrupt(proc.id) } else { io.kill(proc.id) };
        io.release(proc.id);
        env.live.remove(&proc.id);
        let what = match &why {
            Abort::Closed => "project closed".to_string(),
            Abort::Cancelled => "cancelled".to_string(),
            Abort::SpawnFailed(e) | Abort::PollFailed(e) => e.to_string(),
        };
        let after = fmt_duration(io.now_ms().saturating_sub(proc.started_ms));
        out.push(Effect::Output {
            channel: proc.run.channel,
            text: format!("[gleisdreieck] killed ({what}) after {after}\n"),
        });
    }
    {
        let Project { root, h, state, meta, ui, .. } = p;
        let mut cx = cx!(io, env, out, a.id, root, h, state, meta, ui);
        a.job.on_abort(&mut cx, &why);
    }
    if a.tracked && why != Abort::Closed && p.meta.job_in_progress.take().is_some() {
        let _ = p.meta.save(io);
    }
    p.state.active_job = None;
    let root = p.root.clone();
    match &why {
        Abort::Cancelled => job::push_status(
            &mut p.ui,
            out,
            &root,
            "Bazel: cancelled",
            &format!(
                "Cancelled \"{}\". The Bazel server may still finish the cancelled command before it runs the next one.",
                a.title
            ),
        ),
        Abort::Closed => {}
        Abort::SpawnFailed(e) => spawn_failure(p, out, e),
        Abort::PollFailed(e) => {
            out.push(job::notify(
                &root,
                Level::Error,
                &format!("{} failed", a.title),
                &format!("The Bazel process failed: {e}"),
                vec![UiAction::new("Show log", "show-log")],
            ));
            let (text, tooltip) = resting_status(&p.state, io.now_ms());
            job::push_status(&mut p.ui, out, &root, &text, &tooltip);
        }
    }
    out.push(Effect::JobFinished { root, job: a.id, kind: a.job.kind(), ok: false });
}

/// Status and notification for a refused spawn (§4.10).
fn spawn_failure(p: &mut Project, out: &mut Vec<Effect>, e: &IoError) {
    let root = p.root.clone();
    let restricted = matches!(e, IoError::Denied(m) | IoError::Invalid(m) if m.contains("Restricted"));
    if restricted {
        job::push_status(&mut p.ui, out, &root, "Bazel: restricted mode", "Trust the project to run Bazel");
        if p.ui.once.insert("restricted".into()) {
            out.push(job::notify(
                &root,
                Level::Warning,
                "Trust the project to run Bazel",
                "Bazel jobs and run configurations are disabled in Restricted Mode.",
                Vec::new(),
            ));
        }
        return;
    }
    job::push_status(&mut p.ui, out, &root, "Bazel: cannot start", &e.to_string());
    let actions = match e {
        IoError::Denied(_) => vec![UiAction::new("Grant access", "open-permissions")],
        _ => vec![UiAction::new("Show log", "show-log")],
    };
    out.push(job::notify(&root, Level::Error, "Bazel cannot start", &e.to_string(), actions));
}

/// Ends the active job normally.
fn finish_active(io: &mut dyn HostIo, p: &mut Project, out: &mut Vec<Effect>, end: JobEnd) {
    let Some(a) = p.active.take() else { return };
    if a.tracked && p.meta.job_in_progress.take().is_some() {
        let _ = p.meta.save(io);
    }
    p.state.active_job = None;
    let root = p.root.clone();
    let mut dropped: Vec<Queued> = Vec::new();
    if std::mem::take(&mut p.ui.drop_queued_syncs) {
        let is_sync = |q: &Queued| matches!(q.job.kind(), crate::JobKind::QuickSync | crate::JobKind::Sync);
        let kept: Vec<Queued>;
        (dropped, kept) = p.queue.drain(..).partition(is_sync);
        p.queue = kept.into();
    }
    match end.status {
        Some((text, tooltip)) => job::push_status(&mut p.ui, out, &root, &text, &tooltip),
        None if p.queue.is_empty() => {
            let (text, tooltip) = resting_status(&p.state, io.now_ms());
            job::push_status(&mut p.ui, out, &root, &text, &tooltip);
        }
        None => {}
    }
    out.push(Effect::JobFinished { root: root.clone(), job: a.id, kind: a.job.kind(), ok: end.ok });
    for q in dropped {
        out.push(Effect::JobFinished { root: root.clone(), job: q.id, kind: q.job.kind(), ok: false });
    }
}
