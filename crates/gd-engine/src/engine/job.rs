//! The job abstraction shared by every engine job (WP11a core; WP11b syncs and WP11c builds/commands implement it).
//!
//! A job is a state machine driven by the engine's per-root tick. It never touches processes itself: it returns a
//! [`Step::Run`] describing one Bazel invocation, and the runner spawns it (only inside that root's tick, so the
//! process is bound to the root's window, §3.4), polls it, drains lossless output, forwards stdout/stderr and BEP text
//! to the job callbacks, releases the handle on exit, retries exit 39 once and finally calls [`Job::on_exit`]. CPU work
//! is done in [`Job::step`] in slices (return [`Step::Continue`] or [`Step::Yield`] after ≈ one unit of work).
//!
//! Extension rule for WP11b/WP11c: implement [`Job`] in your module and return it from `Engine::make_job`
//! (`engine.rs`) for your `Request` variants; use [`JobCx`] for every side effect.

use crate::persist::{self, Meta};
use crate::{Effect, Exit, HostIo, IoError, JobId, JobKind, Level, Limits, ProjectState, Settings, UiAction};
use gd_bazel_cli::{BazelStatus, Cmd};
use std::collections::BTreeSet;

use super::hooks::Hooks;

/// What a job wants next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Run one Bazel process; the job's callbacks receive its output and exit, then `step` is called again.
    Run(BazelRun),
    /// More CPU work is ready: call `step` again within this tick if the time slice allows.
    #[allow(dead_code, reason = "used by WP11b/WP11c state machines")]
    Continue,
    /// Stop for this tick (e.g. one snapshot shard per tick); `step` is called again at the next tick (250 ms).
    #[allow(dead_code, reason = "used by WP11b/WP11c state machines")]
    Yield,
    /// The job is finished.
    Done(JobEnd),
}

/// How a job ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JobEnd {
    /// Reported in `Effect::JobFinished`.
    pub ok: bool,
    /// Final status item `(text, tooltip)`; `None` = the resting status of the project.
    pub status: Option<(String, String)>,
}

impl JobEnd {
    /// Ends with the project's resting status.
    pub fn new(ok: bool) -> Self {
        Self { ok, status: None }
    }
}

/// One Bazel invocation requested by a job.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code, reason = "fields are the extension surface for WP11b/WP11c jobs")]
pub(crate) struct BazelRun {
    /// Everything after the program: startup options, the command, its arguments.
    pub args: Vec<String>,
    /// Command class for `status_of` (exit-code interpretation).
    pub cmd: Cmd,
    /// `Some(max bytes)`: lossless stream with backpressure (query stdout); `None`: tail mode.
    pub lossless: Option<u32>,
    /// Output channel for the command line, stderr and the exit line: `"Bazel"` or `"Bazel Build"`.
    pub channel: &'static str,
    /// Also append stdout to the channel (false for data streams such as query NDJSON).
    pub stdout_to_channel: bool,
    /// Status-item verb (e.g. `"syncing"` → "Bazel: syncing 120/400"); empty = Bazel's own phase.
    pub label: String,
    /// Data-dir BEP file name: truncated before the spawn, read every 2 s while running if it grew and once after exit.
    pub bep: Option<String>,
    /// Data-dir files written before the spawn (pattern files, query expressions): `(name, contents)`.
    pub files: Vec<(String, String)>,
    /// Extra environment variables.
    pub env: Vec<(String, String)>,
    /// Retry once on exit 39 (remote cache eviction, §3.4).
    pub retry_on_eviction: bool,
    /// Stop the process after this many ms (time spent waiting for the Bazel server lock does not count); the job
    /// sees [`RunExit::timed_out`]. `None`: no limit (builds, queries, gazelle).
    pub timeout_ms: Option<u64>,
}

impl BazelRun {
    /// A tail-mode run on channel "Bazel" with stdout logged, no BEP, retry on eviction.
    pub fn new(args: Vec<String>, cmd: Cmd) -> Self {
        Self {
            args,
            cmd,
            lossless: None,
            channel: CHANNEL_BAZEL,
            stdout_to_channel: true,
            label: String::new(),
            bep: None,
            files: Vec::new(),
            env: Vec::new(),
            retry_on_eviction: true,
            timeout_ms: None,
        }
    }
}

/// Output channel names (Appendix A).
pub(crate) const CHANNEL_BAZEL: &str = "Bazel";
/// Build output channel.
pub(crate) const CHANNEL_BUILD: &str = "Bazel Build";

/// Maps a free-form channel name to one of the two declared channels.
pub(crate) fn channel_of(name: &str) -> &'static str {
    if name == CHANNEL_BUILD { CHANNEL_BUILD } else { CHANNEL_BAZEL }
}

/// The end of one Bazel process.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code, reason = "fields are the extension surface for WP11b/WP11c jobs")]
pub(crate) struct RunExit {
    /// Process exit.
    pub exit: Exit,
    /// `status_of(exit, cmd)`.
    pub status: BazelStatus,
    /// Wall time since the (last) spawn.
    pub elapsed_ms: u64,
    /// The process printed a `BUSY_LOCK_MARKERS` line (waited for another command).
    pub waited_for_lock: bool,
    /// The runner stopped it after [`BazelRun::timeout_ms`] (`exit` is `Exit::Killed`).
    pub timed_out: bool,
}

/// BEP JSON delivered to [`Job::on_bep`]: the **whole** file each time (feed it to `BepReader::feed_full_text`, which
/// skips the consumed prefix).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code, reason = "payloads are read by WP11b/WP11c jobs")]
pub(crate) enum BepRead<'a> {
    /// Current file text; `last` = read after the process exited.
    Text { text: &'a str, last: bool },
    /// The file exceeds the host's 16 MiB read limit (delivered once; no more reads for this run).
    TooLarge { size: u64 },
    /// The file could not be read after exit.
    Unreadable(IoError),
}

/// Why a job was stopped by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code, reason = "payloads are read by WP11b/WP11c jobs")]
pub(crate) enum Abort {
    /// `Request::Cancel` (the process was killed).
    Cancelled,
    /// `close_project` (the process was killed).
    Closed,
    /// The host refused to start the process.
    SpawnFailed(IoError),
    /// `poll` failed (e.g. lossless cap exceeded); the process was killed.
    PollFailed(IoError),
}

/// A unit of engine work for one root. All methods run inside that root's tick (or `submit`/`close_project` for
/// aborts) and must stay within the time slice.
pub(crate) trait Job: std::fmt::Debug {
    /// The kind reported in `JobFinished` and `ProjectState::active_job`.
    fn kind(&self) -> JobKind;
    /// User-visible title ("Sync", "Build //a:b", "bazel query …").
    fn title(&self) -> String;
    /// Whether `meta.job_in_progress` records this job (syncs: interrupted-job recovery, §4.1).
    fn tracked(&self) -> bool {
        false
    }
    /// Advances the job (CPU work or the next Bazel run).
    fn step(&mut self, cx: &mut JobCx<'_>) -> Step;
    /// New output of the running process (either may be empty; partial lines are possible).
    fn on_output(&mut self, _cx: &mut JobCx<'_>, _stdout: &str, _stderr: &str) {}
    /// BEP text of the running process (see [`BazelRun::bep`]).
    fn on_bep(&mut self, _cx: &mut JobCx<'_>, _bep: BepRead<'_>) {}
    /// The process exited (after its final BEP read); `step` is called next.
    fn on_exit(&mut self, _cx: &mut JobCx<'_>, _exit: &RunExit) {}
    /// The same run is about to be retried (exit 39): reset per-run parse state.
    fn on_retry(&mut self, _cx: &mut JobCx<'_>) {}
    /// The engine stops the job (cancel, close, spawn/poll failure); the job is dropped afterwards.
    fn on_abort(&mut self, _cx: &mut JobCx<'_>, _why: &Abort) {}
}

/// Per-root UI bookkeeping shared by the runner and jobs.
#[derive(Debug, Default)]
pub(crate) struct ProjectUi {
    /// Last emitted status `(text, tooltip)` (status effects are de-duplicated).
    pub last_status: Option<(String, String)>,
    /// Keys of "once per project and session" notifications already shown.
    pub once: BTreeSet<String>,
    /// Next BEP slot (`bep-<h>-<slot>.json`, round-robin).
    pub bep_slot: u8,
    /// Set by [`JobCx::drop_queued_syncs`]: when the active job ends, queued quick and full syncs of the root are
    /// dropped.
    pub drop_queued_syncs: bool,
}

/// Everything a job may touch while it runs.
#[allow(dead_code, reason = "fields are the extension surface for WP11b/WP11c jobs")]
pub(crate) struct JobCx<'a> {
    /// Host access (no spawning: return [`Step::Run`] instead).
    pub io: &'a mut dyn HostIo,
    /// Project root.
    pub root: &'a str,
    /// `persist::root_hash(root)`.
    pub h: &'a str,
    /// Settings of this root.
    pub settings: &'a Settings,
    /// Project data.
    pub state: &'a mut ProjectState,
    /// Project meta (persist with [`JobCx::save_meta`] or `persist::SnapshotCommit`).
    pub meta: &'a mut Meta,
    /// This job's id.
    pub job: JobId,
    /// Parsers of the dependency crates.
    pub hooks: Hooks,
    /// Host constants and in-IDE guards of the engine.
    pub limits: Limits,
    /// Set by [`JobCx::stop_run`] during `on_output`: the runner kills the running process.
    pub(super) stop: Option<String>,
    pub(super) ui: &'a mut ProjectUi,
    pub(super) data_dir: &'a mut Option<String>,
    pub(super) out: &'a mut Vec<Effect>,
}

#[allow(dead_code, reason = "helpers are the extension surface for WP11b/WP11c jobs")]
impl JobCx<'_> {
    /// Current time.
    pub fn now(&self) -> u64 {
        self.io.now_ms()
    }

    /// Emits an effect (notifications are rate-limited when the tick is returned).
    pub fn emit(&mut self, e: Effect) {
        self.out.push(e);
    }

    /// Sets the root's status item (skipped when unchanged).
    pub fn status(&mut self, text: &str, tooltip: &str) {
        push_status(self.ui, self.out, self.root, text, tooltip);
    }

    /// Appends text to an output channel.
    pub fn output(&mut self, channel: &'static str, text: &str) {
        if !text.is_empty() {
            self.out.push(Effect::Output { channel, text: text.to_string() });
        }
    }

    /// Emits a notification for this root.
    pub fn notify(&mut self, level: Level, title: &str, body: &str, actions: Vec<UiAction>) {
        self.out.push(notify(self.root, level, title, body, actions));
    }

    /// Emits a notification at most once per project and session (`key` identifies it).
    pub fn notify_once(&mut self, key: &str, level: Level, title: &str, body: &str, actions: Vec<UiAction>) {
        if self.ui.once.insert(key.to_string()) {
            self.notify(level, title, body, actions);
        }
    }

    /// Writes the meta record.
    pub fn save_meta(&mut self) -> Result<(), IoError> {
        self.meta.save(self.io)
    }

    /// Absolute path of a data-dir file (the data dir is resolved once per engine).
    pub fn data_path(&mut self, name: &str) -> Result<String, IoError> {
        let dir = data_dir(self.io, self.data_dir)?;
        Ok(persist::data_path(&dir, name))
    }

    /// From `on_output`: stop the running process now (`why` is logged). The runner kills and releases it without
    /// reading more output, then calls [`Job::on_exit`] with `Exit::Killed` (an in-IDE guard tripped, §7.1).
    pub fn stop_run(&mut self, why: &str) {
        self.stop = Some(why.to_string());
    }

    /// When this job ends, drop the root's queued quick and full syncs (they would hit the same in-IDE guard; the
    /// user re-syncs after narrowing the project view). Each dropped job is reported `JobFinished { ok: false }`.
    pub fn drop_queued_syncs(&mut self) {
        self.ui.drop_queued_syncs = true;
    }

    /// Next round-robin BEP file name of this root (`bep-<h>-<slot>.json`).
    pub fn next_bep_name(&mut self) -> String {
        let slot = self.ui.bep_slot % persist::BEP_SLOTS;
        self.ui.bep_slot = (slot + 1) % persist::BEP_SLOTS;
        persist::names::bep(self.h, slot)
    }
}

/// Resolves (and caches) the data dir.
pub(crate) fn data_dir(io: &mut dyn HostIo, cache: &mut Option<String>) -> Result<String, IoError> {
    if let Some(d) = cache {
        return Ok(d.clone());
    }
    let d = io.data_dir()?;
    *cache = Some(d.clone());
    Ok(d)
}

/// Pushes a status effect unless it equals the last one.
pub(crate) fn push_status(ui: &mut ProjectUi, out: &mut Vec<Effect>, root: &str, text: &str, tooltip: &str) {
    let same = ui.last_status.as_ref().is_some_and(|(t, tt)| t == text && tt == tooltip);
    if !same {
        ui.last_status = Some((text.to_string(), tooltip.to_string()));
        out.push(Effect::Status { root: root.to_string(), text: text.to_string(), tooltip: tooltip.to_string() });
    }
}

/// A notification effect for `root`.
pub(crate) fn notify(root: &str, level: Level, title: &str, body: &str, actions: Vec<UiAction>) -> Effect {
    Effect::Notify { root: Some(root.to_string()), level, title: title.to_string(), body: body.to_string(), actions }
}
