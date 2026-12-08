//! `start_run` helpers (ad-hoc vs per-target config) and pending-run bookkeeping; `run-started`, `run-exited`,
//! `run-output` events (docs/DESIGN.md §4.4.3, §3.6; 13b).
//!
//! Launch order (§4.4.3): a single test/binary label whose `bz-t-`/`bz-r-` id was returned by the last export →
//! `start_run(id, filter flags)`; otherwise the ad-hoc config `bz-adhoc-<mode>` with the full argv (its own
//! `bep-run-adhoc-<n>.json`); `NotFound` (list not loaded yet) → the ad-hoc id; that failing too → an engine
//! `Request::Command` job (console output in "Bazel Build", diagnostics, summary notification, no test tree).
//!
//! Every launched run is recorded in [`Pending`] under its operation id. While a `bz-*` run is live its BEP file is
//! re-read at most every 2 s ([`poll_live`], called from the root's tick and from `run-output` events) for the
//! test.xml locations of the test tree ([`super::tests::XmlMap`]; the test tree's lookup also reads it on demand,
//! [`read_run_bep`]); after `run-exited` it is read once more and the compiler diagnostics of failed actions are
//! published (`DiagSet::Build`).
//!
//! Run events carry only the config id, which is the same in every window for one label (`bz-t-<hash(label)>`), so
//! a run's project root is the window the event comes from (never "the first root exporting that id"), and the test
//! state is keyed by root and id ([`super::tests::run_key`]).
//!
//! Daemon mode (docs/DESIGN-v3-daemon.md §6.6; WP26): runs write their BEP to `<runs_dir>/<root hash>-…json` (the
//! daemon's run directory from `hello`), and the root's tick polls it with `run.bep_poll` (Poll class, fire and
//! collect: no plugin call waits for it) — test.xml contents arrive parsed, so neither an `fs.read` grant nor the
//! 16 MiB cap is needed; compiler diagnostics of failed actions arrive with the final page. Runs whose BEP the daemon
//! cannot see (daemon gone) fall back to the v2.1 path. The daemon-mode helpers shared by `ui/**` and `run/**` live in
//! [`remote`].

pub mod remote;

use std::collections::BTreeMap;

use crate::daemon::backend::with_index;
use crate::daemon::conn::{IpcBudget, meter};
use crate::state::Gleisdreieck;
use gd_bep::diagnostics::{BuildDiag, StreamParser};
use gd_bep::{BepModel, BepReader};
use gd_engine::persist::{self, names};
use gd_proto::methods as m;
use gd_runtest::argv::{self, Mode, Request};
use gd_runtest::filter::FilterArgs;
use gd_runtest::ids::{self, ConfigKind};
use openidea_plugin::{Error, Invocation, host};
use remote::{Inflight, Polled};

/// Most runs kept (the host allows 32 active operations per plugin).
const MAX_PENDING: usize = 32;
/// Minimum interval between two reads of a live run's BEP file.
const BEP_READ_INTERVAL_MS: u64 = 2_000;
/// Recently used labels kept in `v1/p/<h>/recent`.
const MAX_RECENT: usize = 50;
/// Most `run-output` diagnostics streams kept (the oldest is dropped; `run-exited` normally drops them).
const MAX_STREAMS: usize = 32;
/// How long a `select_tests` argv of an ad-hoc config waits for its rerun's `run-started`.
const SELECTION_TTL_MS: u64 = 60_000;
/// Output channel of plugin builds (fallback runs).
pub const BUILD_CHANNEL: &str = "Bazel Build";
/// Minimum interval between two `run.bep_poll` requests of a live daemon-mode run.
const REMOTE_POLL_INTERVAL_MS: u64 = 500;
/// How long after `run-exited` a daemon-mode run's BEP is still polled for its final page.
const REMOTE_AFTER_EXIT_MS: u64 = 30_000;

/// `run.bep_poll` state of a daemon-mode run.
#[derive(Debug, Clone, Default)]
pub struct RemoteBep {
    /// Byte offset of the next poll.
    pub next: u64,
    /// The poll in flight.
    pub inflight: Option<Inflight>,
    /// The daemon saw the end of the BEP stream.
    pub finished: bool,
    /// When `run-exited` arrived (ms since the epoch).
    pub exited_ms: Option<u64>,
    /// When the last poll was sent.
    pub last_ms: u64,
    /// Compiler diagnostics reported so far (published at `run-exited`).
    pub diags: Vec<gd_proto::FileDiags>,
    /// The diagnostics were published.
    pub published: bool,
}

/// One run started by (or for) the plugin.
#[derive(Debug, Clone, Default)]
pub struct PendingRun {
    /// Insertion order (newest = largest).
    pub seq: u64,
    /// Project root.
    pub root: String,
    /// Short config id (`bz-t-…`, `bz-adhoc-test`).
    pub config: String,
    /// Labels of the run (display form).
    pub labels: Vec<String>,
    /// Command.
    pub mode: Option<Mode>,
    /// Absolute BEP JSON file of the run.
    pub bep: Option<String>,
    /// The effective argv after the program (ad-hoc: what was passed to `start_run`).
    pub args: Vec<String>,
    /// Between `run-started` (or the launch) and `run-exited`.
    pub live: bool,
    /// Daemon mode: the BEP lies in the daemon's run directory and is read with `run.bep_poll`.
    pub remote: Option<RemoteBep>,
    reader: BepReader,
    model: BepModel,
    last_read_ms: u64,
}

/// A Run Anything line waiting for its `gd.ra` timer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaLine {
    /// Project root of the window that ran it.
    pub root: String,
    /// The line without the `bazel` prefix.
    pub line: String,
}

#[derive(Default)]
struct OutputStream {
    seq: u64,
    root: String,
    parser: Option<StreamParser>,
    diags: Vec<BuildDiag>,
}

/// op-id ↔ (root, labels, filter, bep path), Run Anything line.
#[derive(Default)]
pub struct Pending {
    runs: BTreeMap<String, PendingRun>,
    seq: u64,
    /// The stashed Run Anything line (§4.4.6).
    pub run_anything: Option<RaLine>,
    adhoc_slot: u8,
    /// `run-output` diagnostics streams per run id.
    streams: BTreeMap<String, OutputStream>,
    /// The last `select_tests` argv of an ad-hoc config: (root, config, argv, when).
    selection: Option<(String, String, Vec<String>, u64)>,
}

impl Pending {
    /// The run with operation id `op`.
    pub fn get(&self, op: &str) -> Option<&PendingRun> {
        self.runs.get(op)
    }

    /// The newest run of a config (labels of ad-hoc runs, §4.4.4).
    pub fn newest_of(&self, config: &str) -> Option<&PendingRun> {
        self.runs.values().filter(|r| r.config == config).max_by_key(|r| r.seq)
    }

    /// The newest run of a config in `root`.
    pub fn newest_in(&self, root: &str, config: &str) -> Option<&PendingRun> {
        self.newest_matching(root, config, |_| true)
    }

    /// The newest run of a config in `root` that satisfies `pred`.
    pub fn newest_matching(&self, root: &str, config: &str, pred: impl Fn(&PendingRun) -> bool) -> Option<&PendingRun> {
        self.runs.values().filter(|r| r.root == root && r.config == config && pred(r)).max_by_key(|r| r.seq)
    }

    /// The run whose BEP the test tree of (`root`, `config`) reads: the newest live run, else the newest run (a rerun
    /// the host announced with no `run-started` writes the same BEP file).
    pub fn bep_source(&mut self, root: &str, config: &str) -> Option<&mut PendingRun> {
        let key = self
            .runs
            .iter()
            .filter(|(_, r)| r.root == root && r.config == config && r.bep.is_some())
            .max_by_key(|(_, r)| (r.live, r.seq))
            .map(|(k, _)| k.clone())?;
        self.runs.get_mut(&key)
    }

    /// Remembers the argv `select_tests` returned for an ad-hoc config.
    pub fn remember_selection(&mut self, root: &str, config: &str, args: Vec<String>) {
        self.selection = Some((root.to_string(), config.to_string(), args, super::now_ms()));
    }

    /// The argv `select_tests` returned for (`root`, `config`) within the last minute, once.
    fn take_selection(&mut self, root: &str, config: &str) -> Option<Vec<String>> {
        let fresh = self.selection.as_ref().is_some_and(|(r, c, _, at)| {
            r == root && c == config && super::now_ms().saturating_sub(*at) <= SELECTION_TTL_MS
        });
        if !fresh {
            return None;
        }
        self.selection.take().map(|(_, _, a, _)| a)
    }

    /// All recorded runs, oldest first.
    pub fn runs(&self) -> Vec<(&str, &PendingRun)> {
        let mut v: Vec<(&str, &PendingRun)> = self.runs.iter().map(|(k, r)| (k.as_str(), r)).collect();
        v.sort_by_key(|(_, r)| r.seq);
        v
    }

    fn insert(&mut self, op: &str, mut run: PendingRun) {
        self.seq += 1;
        run.seq = self.seq;
        // Daemon mode: an earlier run of the same BEP file (a rerun within the after-exit window) stops polling, so
        // it never reads the new run's file from its old offset into the same test tree (a poll still in flight is
        // claimed and dropped).
        if run.remote.is_some()
            && let Some(bep) = run.bep.as_deref()
        {
            for r in self.runs.values_mut() {
                if r.root == run.root
                    && r.bep.as_deref() == Some(bep)
                    && let Some(rb) = r.remote.as_mut()
                {
                    rb.finished = true;
                }
            }
        }
        self.runs.insert(op.to_string(), run);
        while self.runs.len() > MAX_PENDING {
            let oldest = self.runs.iter().min_by_key(|(_, r)| r.seq).map(|(k, _)| k.clone());
            match oldest {
                Some(k) => self.runs.remove(&k),
                None => break,
            };
        }
    }

    fn next_adhoc_slot(&mut self) -> u8 {
        let s = self.adhoc_slot % persist::BEP_SLOTS;
        self.adhoc_slot = (s + 1) % persist::BEP_SLOTS;
        s
    }

    /// Drops every run of a root (project closed).
    pub fn forget_root(&mut self, root: &str) {
        self.runs.retain(|_, r| r.root != root);
        self.streams.retain(|_, s| s.root != root);
        if self.run_anything.as_ref().is_some_and(|l| l.root == root) {
            self.run_anything = None;
        }
        if self.selection.as_ref().is_some_and(|(r, ..)| r == root) {
            self.selection = None;
        }
    }
}

/// What to launch (§4.4.3 step 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// Project root.
    pub root: String,
    /// Command.
    pub mode: Mode,
    /// Target patterns.
    pub labels: Vec<String>,
    /// Test filter / args / env.
    pub filter: FilterArgs,
    /// Extra Bazel flags of this launch.
    pub bazel_flags: Vec<String>,
    /// `bazel run … -- <args>`.
    pub program_args: Vec<String>,
    /// Run Anything: the user's argv verbatim (command first); `labels`/`filter` are informative only.
    pub raw: Option<Vec<String>>,
}

impl Launch {
    /// A plain launch of `labels` in `mode`.
    pub fn new(root: &str, mode: Mode, labels: Vec<String>) -> Self {
        Self {
            root: root.to_string(),
            mode,
            labels,
            filter: FilterArgs::default(),
            bazel_flags: Vec::new(),
            program_args: Vec::new(),
            raw: None,
        }
    }

    /// With a test filter.
    pub fn with_filter(mut self, f: FilterArgs) -> Self {
        self.filter = f;
        self
    }
}

/// How a launch went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launched {
    /// `start_run` accepted: operation id and the short config id used.
    Run { op: String, config: String },
    /// Fallback plugin job (no Run window, no test tree).
    Job(gd_engine::JobId),
}

/// Launches per §4.4.3. Must be called from a window-bound call (command, event, timer).
pub fn launch(p: &mut Gleisdreieck, ctx: &Invocation, l: Launch) -> Result<Launched, Error> {
    let root = l.root.clone();
    super::program_for(p, &root).map_err(Error::Failed)?;
    let labels: Vec<String> = l.labels.iter().map(|x| super::norm_label(x)).collect();
    prefetch_briefs(p, &root, &labels);
    // Step 2: a listed per-target configuration.
    if l.raw.is_none()
        && l.bazel_flags.is_empty()
        && l.program_args.is_empty()
        && let [label] = labels.as_slice()
        && let Some(kind) = match l.mode {
            Mode::Test => Some(ConfigKind::Test),
            Mode::Run => Some(ConfigKind::Run),
            _ => None,
        }
    {
        let id = ids::config_id(kind, label);
        if let Some((_, cfg_args)) = p.exported.args_of(Some(&root), &id) {
            let extra = argv::extra_args(&l.filter, cfg_args);
            let args = [cfg_args, extra.as_slice()].concat();
            let bep = bep_of_args(&args);
            super::tests::new_run(p, &id, &root);
            clear_stale_bep(p, &root, bep.as_deref());
            match host::start_run(&id, &extra, false) {
                Ok(op) => {
                    record(p, ctx, &op, &root, &id, &labels, l.mode, bep, args);
                    return Ok(Launched::Run { op, config: id });
                }
                Err(Error::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }
    // Step 3: the ad-hoc configuration with the full argv.
    let adhoc = adhoc_id(l.mode);
    let slot = p.pending.next_adhoc_slot();
    let bep = adhoc_bep(p, &root, slot);
    let args = adhoc_args(p, &l, &labels, bep.as_deref(), true);
    super::tests::new_run(p, adhoc, &root);
    clear_stale_bep(p, &root, bep.as_deref());
    match host::start_run(adhoc, &args, false) {
        Ok(op) => {
            record(p, ctx, &op, &root, adhoc, &labels, l.mode, bep, args);
            Ok(Launched::Run { op, config: adhoc.to_string() })
        }
        // Step 4: the export was never loaded → plugin job.
        Err(Error::NotFound(_)) => {
            let args = adhoc_args(p, &l, &labels, None, false);
            let title = format!("bazel {}", args.iter().take(3).cloned().collect::<Vec<_>>().join(" "));
            let req =
                gd_engine::Request::Command { args, title, channel: BUILD_CHANNEL.to_string(), diagnostics: true };
            let id = submit(p, ctx, &root, req)?;
            push_recent(p, ctx, &root, &labels);
            Ok(Launched::Job(id))
        }
        Err(e) => Err(e),
    }
}

/// `bz-adhoc-<mode>` (coverage uses the test config).
pub fn adhoc_id(mode: Mode) -> &'static str {
    match mode {
        Mode::Test | Mode::Coverage => ids::ADHOC_TEST,
        Mode::Run => ids::ADHOC_RUN,
        Mode::Build => ids::ADHOC_BUILD,
    }
}

/// The BEP file of an ad-hoc run in `slot`: `<runs_dir>/<root hash>-adhoc-<slot>.json` in daemon mode (the daemon
/// reads it for `run.bep_poll`, §6.6), else the v2.1 name in the plugin data dir.
fn adhoc_bep(p: &Gleisdreieck, root: &str, slot: u8) -> Option<String> {
    if let Some(dir) = remote::runs_dir(p, root) {
        return Some(format!("{dir}/{}-adhoc-{slot}.json", persist::root_hash(root)));
    }
    super::data_dir().map(|d| persist::data_path(&d, &names::bep_run_adhoc(slot)))
}

/// The BEP file of a per-target configuration in daemon mode: `<runs_dir>/<root hash>-<hex16 of id>.json`.
pub fn remote_config_bep(runs_dir: &str, root: &str, id: &str) -> String {
    format!("{runs_dir}/{}-{}.json", persist::root_hash(root), gd_core::hex16(gd_core::fnv1a64(id.as_bytes())))
}

/// Whether `bep` lies in the daemon's run directory of `root` (read with `run.bep_poll`).
fn is_remote_bep(p: &Gleisdreieck, root: &str, bep: Option<&str>) -> bool {
    match (bep, remote::runs_dir(p, root)) {
        (Some(b), Some(dir)) => gd_core::paths::is_within(&dir, b),
        _ => false,
    }
}

/// The summary of `label` in `root`'s index (§6.3 seam; daemon mode: one RPC within the class's budget).
pub fn summary(
    p: &Gleisdreieck,
    root: &str,
    label: &str,
    class: gd_proto::CallClass,
) -> Option<gd_index::TargetSummary> {
    with_index(p, root, class, |q| q.get(&super::norm_label(label)).ready().flatten())
}

/// The execution root of the fallback engine's last `bazel info` (empty in daemon mode: test results arrive parsed).
pub(crate) fn exec_root(p: &Gleisdreieck, root: &str) -> String {
    if remote::is_daemon(p, root) {
        return String::new();
    }
    p.engine.project(root).and_then(|s| s.info.as_ref()).map(|i| i.execution_root.clone()).unwrap_or_default()
}

/// Daemon mode: `target.brief` of the launched labels into the editor caches, so the test tree's lookups
/// (`test-results.parse`, Editor class) hit (§6.4 table, last row). Fire and forget.
fn prefetch_briefs(p: &Gleisdreieck, root: &str, labels: &[String]) {
    let Some(c) = remote::client(p, root) else { return };
    let labels: Vec<String> =
        labels.iter().filter(|l| l.starts_with("//") || l.starts_with('@')).take(64).cloned().collect();
    if labels.is_empty() {
        return;
    }
    let mut b = IpcBudget::none();
    c.with(|core| crate::daemon::cache::prefetch(core, crate::daemon::cache::FillKey::Briefs(labels), &mut b));
}

/// Empties a BEP file before a launch writes it again, so a run whose Bazel fails before writing its own BEP never
/// reads the previous run's results; a file another live run is writing is left alone.
fn clear_stale_bep(p: &Gleisdreieck, root: &str, bep: Option<&str>) {
    let Some(bep) = bep else { return };
    // The daemon's run directory is not the plugin's to touch (no grant); Bazel truncates the file at its start.
    if is_remote_bep(p, root, Some(bep)) {
        return;
    }
    if p.pending.runs.values().any(|r| r.live && r.bep.as_deref() == Some(bep)) {
        return;
    }
    if host::fs::stat(bep).is_ok_and(|st| st.size > 0) {
        let _ = host::fs::write_file(bep, "");
    }
}

/// The argv of a new ad-hoc run of `labels` in `root` (settings, language env, a fresh BEP slot), for reruns of
/// selected tests that have no run to start from.
pub(crate) fn fresh_adhoc_args(p: &mut Gleisdreieck, root: &str, mode: Mode, labels: Vec<String>) -> Vec<String> {
    let slot = p.pending.next_adhoc_slot();
    let bep = adhoc_bep(p, root, slot);
    let l = Launch::new(root, mode, labels);
    adhoc_args(p, &l, &l.labels, bep.as_deref(), true)
}

/// The full argv of an ad-hoc launch (`raw` verbatim plus the BEP flag before `--`).
fn adhoc_args(p: &Gleisdreieck, l: &Launch, labels: &[String], bep: Option<&str>, color: bool) -> Vec<String> {
    if let Some(raw) = &l.raw {
        let mut out = raw.clone();
        if let Some(b) = bep
            && !out.iter().any(|a| a.starts_with("--build_event_json_file"))
        {
            let at = out.iter().position(|a| a == "--").unwrap_or(out.len());
            out.insert(at, format!("--build_event_json_file={b}"));
        }
        return out;
    }
    let s = super::settings(p, &l.root);
    let mut req = Request::new(l.mode, labels.to_vec());
    req.filter = l.filter.clone();
    if req.filter.test_env.is_empty()
        && matches!(l.mode, Mode::Test | Mode::Coverage)
        && let [label] = labels
        && let Some(lang) =
            summary(p, &l.root, label, gd_proto::CallClass::Editor).and_then(|t| t.langs.first().copied())
    {
        req.filter.test_env = gd_runtest::filter::lang_env(lang);
    }
    req.bazel_flags = l.bazel_flags.clone();
    req.program_args = l.program_args.clone();
    req.bep_json = bep.map(str::to_string);
    req.test_output = argv::TestOutput::parse(&s.test_output).unwrap_or_default();
    req.version = super::bazel_version(p, &l.root);
    argv::args(&req, &super::common(p, &l.root, color))
}

#[allow(clippy::too_many_arguments)]
fn record(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    op: &str,
    root: &str,
    config: &str,
    labels: &[String],
    mode: Mode,
    bep: Option<String>,
    args: Vec<String>,
) {
    p.test_xml.set_token(&super::tests::run_key(Some(root), config), op);
    let remote = is_remote_bep(p, root, bep.as_deref()).then(RemoteBep::default);
    let run = PendingRun {
        root: root.to_string(),
        config: config.to_string(),
        labels: labels.to_vec(),
        mode: Some(mode),
        bep,
        args,
        live: true,
        remote,
        ..PendingRun::default()
    };
    p.pending.insert(op, run);
    push_recent(p, ctx, root, labels);
}

/// Queues an engine request for `root` from a window-bound call, applies its effects and arms the root's tick
/// (§3.4: processes are spawned in that root's own `gd.tick.<h>`).
pub fn submit(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    req: gd_engine::Request,
) -> Result<gd_engine::JobId, Error> {
    let s = super::settings(p, root);
    let mut io = crate::hostio::SdkHostIo::default();
    let (id, tick) = p.engine.submit(&mut io, root, &s, req).map_err(Error::Failed)?;
    crate::effects::apply(p, root, tick.effects, ctx);
    // §3.4: only a call from the root's own window arms its tick; otherwise the next call from that window does
    // (`events::adopt_invoking` re-arms the tick of a busy root).
    if super::ctx_root(ctx).as_deref() == Some(root) {
        crate::events::arm_tick(p, root, tick.next_tick_ms.unwrap_or(250));
    }
    Ok(id)
}

// ---------------------------------------------------------------- MRU (`v1/p/<h>/recent`)

/// Recently used labels of `root`, newest first.
pub fn recent(root: &str) -> Vec<String> {
    let key = persist::keys::recent(&persist::root_hash(root));
    let Ok(Some(text)) = host::storage::get(&key) else { return Vec::new() };
    serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
}

/// Moves runnable labels to the front of the MRU list and lets the engine re-export (§3.5, WP11c).
pub fn push_recent(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, labels: &[String]) {
    // Editor class: the launched labels' briefs were just prefetched (one blocking RPC at most, ≤ 8 ms).
    let runnable: Vec<String> = with_index(p, root, gd_proto::CallClass::Editor, |q| {
        labels
            .iter()
            .filter(|l| {
                q.get(&super::norm_label(l)).ready().flatten().is_some_and(|t| gd_index::TargetSummary::is_runnable(&t))
            })
            .cloned()
            .collect()
    });
    if runnable.is_empty() {
        return;
    }
    let mut list = recent(root);
    let before = list.clone();
    for l in runnable.iter().rev() {
        list.retain(|x| x != l);
        list.insert(0, l.clone());
    }
    list.truncate(MAX_RECENT);
    if list == before {
        return;
    }
    let key = persist::keys::recent(&persist::root_hash(root));
    if host::storage::set(&key, &serde_json::to_string(&list).unwrap_or_else(|_| "[]".into())).is_err() {
        return;
    }
    if remote::is_daemon(p, root) {
        // The daemon orders its run configurations by the MRU it gets with `root.update` (§3.8); the export's cache
        // file is refreshed by the next tick (`runconfigs.list`).
        if let Some(c) = remote::client(p, root) {
            let params = crate::daemon::bootstrap::root_open_params(p, root);
            let mut b = IpcBudget::none();
            let purpose = crate::daemon::client::Purpose::RootOpen(root.to_string());
            let _ = c.with(|core| core.send::<m::RootUpdate>(&params, purpose, &mut b));
        }
        super::configs::invalidate(p, root);
        crate::daemon::want_tick(p, root, ctx, crate::daemon::TICK_FAST_MS);
        return;
    }
    let s = super::settings(p, root);
    let mut io = crate::hostio::SdkHostIo::default();
    let tick = p.engine.refresh_run_configs(&mut io, root, &s);
    if !tick.effects.is_empty() {
        crate::effects::apply(p, root, tick.effects, ctx);
    }
}

// ---------------------------------------------------------------- run events

/// `kind` = `run-started` | `run-exited` | `run-output`; `data` = the event JSON.
pub fn on_run_event(p: &mut Gleisdreieck, kind: &str, data: &str, ctx: &Invocation) {
    match kind {
        "run-started" => {
            if let Ok(e) = serde_json::from_str::<openidea_plugin::RunStarted>(data) {
                run_started(p, ctx, &e.id, &e.config);
            }
        }
        "run-exited" => {
            if let Ok(e) = serde_json::from_str::<openidea_plugin::RunExited>(data) {
                run_exited(p, ctx, &e.id, &e.config);
            }
        }
        "run-output" => {
            if let Ok(e) = serde_json::from_str::<openidea_plugin::RunOutputEvent>(data) {
                run_output(p, ctx, &e);
            }
        }
        _ => {}
    }
}

/// Whether `short` is one of our configurations (dynamic `bz-*` or a saved `bazel` one).
fn ours(config: &str) -> Option<&str> {
    let full = config.starts_with("plugin:");
    let short = super::short_config_id(config);
    let mine = !full || short != config;
    (mine && (short.starts_with(ids::PREFIX) || short.starts_with("bazel"))).then_some(short)
}

/// The only root whose last export lists `short` (`None` when none or several do).
pub(crate) fn exported_root(p: &Gleisdreieck, short: &str) -> Option<String> {
    let mut roots = p.exported.roots_of(short);
    let first = roots.next()?.to_string();
    roots.next().is_none().then_some(first)
}

/// The root of a run event: the window it comes from, else the only root that knows the config.
fn event_root(p: &Gleisdreieck, ctx: &Invocation, short: &str) -> Option<String> {
    super::ctx_root(ctx).or_else(|| exported_root(p, short))
}

fn run_started(p: &mut Gleisdreieck, ctx: &Invocation, op: &str, config: &str) {
    let Some(short) = ours(config) else { return };
    let short = short.to_string();
    if let Some(r) = p.pending.runs.get_mut(op) {
        r.live = true;
        return;
    }
    let root = event_root(p, ctx, &short);
    // A run the user started (Run button, rerun): a new tree for that config of that root.
    let key = super::tests::run_key(root.as_deref(), &short);
    if !p.test_xml.is_token(&key, op) {
        p.tests.remove(&key);
        p.test_xml.reset_config(&key, root.as_deref());
        p.test_xml.set_token(&key, op);
    }
    let Some(root) = root else { return };
    // Ad-hoc configurations are exported with empty args: a rerun of selected tests runs the argv `select_tests`
    // just returned; a plain rerun (Rerun button) repeats the newest launch of that config in this root, so inherit
    // its context (argv, BEP file).
    let args = if short.starts_with("bz-adhoc-") {
        p.pending.take_selection(&root, &short).or_else(|| p.pending.newest_in(&root, &short).map(|r| r.args.clone()))
    } else {
        p.exported.args_of(Some(&root), &short).map(|(_, a)| a.to_vec())
    };
    if let Some(args) = args {
        let bep = bep_of_args(&args);
        let labels = super::prepare::labels_of_args(&args);
        let mode = args.first().and_then(|c| Mode::parse(c));
        let remote = is_remote_bep(p, &root, bep.as_deref()).then(RemoteBep::default);
        p.pending.insert(
            op,
            PendingRun { root, config: short, labels, mode, bep, args, live: true, remote, ..PendingRun::default() },
        );
    }
}

/// The `--build_event_json_file=<path>` of an argv (before `--`).
fn bep_of_args(args: &[String]) -> Option<String> {
    args.iter()
        .take_while(|a| a.as_str() != "--")
        .find_map(|a| a.strip_prefix("--build_event_json_file="))
        .filter(|b| !b.is_empty())
        .map(str::to_string)
}

fn run_exited(p: &mut Gleisdreieck, ctx: &Invocation, op: &str, config: &str) {
    p.pending.streams.remove(op);
    let key = if p.pending.runs.contains_key(op) {
        Some(op.to_string())
    } else {
        let short = ours(config).map(str::to_string);
        let window = super::ctx_root(ctx);
        short.and_then(|s| {
            p.pending
                .runs
                .iter()
                .filter(|(_, r)| r.config == s && r.live && window.as_deref().is_none_or(|w| w == r.root))
                .max_by_key(|(_, r)| r.seq)
                .map(|(k, _)| k.clone())
        })
    };
    let Some(key) = key else { return };
    let remote_root = p.pending.runs.get(&key).filter(|r| r.remote.is_some()).map(|r| r.root.clone());
    if remote_root.is_some_and(|r| remote::client(p, &r).is_some()) {
        remote_exited(p, ctx, &key);
        return;
    }
    read_bep(p, &key, true);
    // The finished run stays recorded (not live, BEP state dropped): `select_tests` reruns failed tests of an ad-hoc
    // run after it ended and needs its argv; `MAX_PENDING` bounds the list.
    let Some(run) = p.pending.runs.get_mut(&key) else { return };
    let model = std::mem::take(&mut run.model);
    run.reader = BepReader::default();
    let root = run.root.clone();
    publish_bep_diagnostics(p, ctx, &root, &model);
}

fn run_output(p: &mut Gleisdreieck, ctx: &Invocation, e: &openidea_plugin::RunOutputEvent) {
    let Some(config) = e.config_id.as_deref() else { return };
    let Some(short) = ours(config).map(str::to_string) else { return };
    if e.stream == "system" {
        return;
    }
    let root = p
        .pending
        .get(&e.run_id)
        .map(|r| r.root.clone())
        .or_else(|| super::ctx_root(ctx))
        .or_else(|| exported_root(p, &short));
    let Some(root) = root else { return };
    let ws = remote::ws_root(p, &root);
    let exec_root = Some(exec_root(p, &root)).filter(|e| !e.is_empty());
    if !p.pending.streams.contains_key(&e.run_id) {
        while p.pending.streams.len() >= MAX_STREAMS {
            let oldest = p.pending.streams.iter().min_by_key(|(_, s)| s.seq).map(|(k, _)| k.clone());
            let Some(k) = oldest else { break };
            p.pending.streams.remove(&k);
        }
        p.pending.seq += 1;
    }
    let seq = p.pending.seq;
    let stream =
        p.pending.streams.entry(e.run_id.clone()).or_insert_with(|| OutputStream { seq, ..OutputStream::default() });
    stream.root.clone_from(&root);
    let parser = stream.parser.get_or_insert_with(|| StreamParser::new(&ws, exec_root.as_deref().unwrap_or("")));
    let new = parser.feed(&e.text);
    let changed = !new.is_empty();
    if changed {
        stream.diags.extend(new);
        gd_bep::diagnostics::dedup(&mut stream.diags);
    }
    let diags = if changed { Some(stream.diags.clone()) } else { None };
    if let Some(d) = diags {
        let effect = diagnostics_effect(&root, d);
        crate::effects::apply(p, &root, vec![effect], ctx);
    }
    poll_live(p, &root);
}

/// Root tick work of the run and UI modules (called from the root's tick, §3.6): re-reads the BEP files of live
/// fallback runs of `root` (at most every 2 s each), polls daemon-mode runs with `run.bep_poll`, collects targets-view
/// pages and refreshes the export's cache file (daemon mode). Returns whether anything of `root` is still in progress
/// (13c keeps the root's tick armed while it is, §3.6 `RunStarted`/`RunExited`).
pub fn poll_live(p: &mut Gleisdreieck, root: &str) -> bool {
    let view = {
        let _s = crate::prof::span("live.view");
        crate::ui::targets::on_tick(p, root)
    };
    let configs = {
        let _s = crate::prof::span("live.configs");
        super::configs::on_tick(p, root)
    };
    let remote_runs = {
        let _s = crate::prof::span("live.remote");
        poll_remote(p, root)
    };
    let now = super::now_ms();
    // Daemon-mode runs are read by the daemon; their file is read here only when the daemon is gone (v2.1 path).
    let connected = remote::client(p, root).is_some();
    let due: Vec<String> = p
        .pending
        .runs
        .iter()
        .filter(|(_, r)| {
            r.root == root
                && r.live
                && !(r.remote.is_some() && connected)
                && now.saturating_sub(r.last_read_ms) >= BEP_READ_INTERVAL_MS
        })
        .map(|(k, _)| k.clone())
        .collect();
    for k in due {
        read_bep(p, &k, false);
    }
    let live = p.pending.runs.values().any(|r| r.root == root && r.live);
    live || view || configs || remote_runs
}

/// Whether a daemon-mode run still needs `run.bep_poll`.
fn remote_active(r: &PendingRun, now: u64) -> bool {
    r.remote.as_ref().is_some_and(|rb| {
        !rb.finished && (r.live || rb.exited_ms.is_some_and(|t| now.saturating_sub(t) < REMOTE_AFTER_EXIT_MS))
    })
}

/// Whether a daemon-mode run has a `run.bep_poll` in flight: its reply must still be claimed (or the request given
/// up) after the run stopped polling, else the reply would stay in the client's stash for good (it is bounded, and a
/// full stash stops all reading).
fn remote_inflight(r: &PendingRun) -> bool {
    r.remote.as_ref().is_some_and(|rb| rb.inflight.is_some())
}

/// One `run.bep_poll` step of a daemon-mode run: claims the reply in flight, sends the next poll when due (or when
/// `wait` is given: at once, then waits for it within that budget). Returns the new test results.
fn remote_step(
    core: &mut crate::daemon::client::Core,
    run: &mut PendingRun,
    now: u64,
    wait: Option<&mut IpcBudget>,
) -> Vec<gd_proto::TestResultWire> {
    let Some(path) = run.bep.clone() else { return Vec::new() };
    let root = run.root.clone();
    let active = remote_active(run, now);
    let Some(rb) = run.remote.as_mut() else { return Vec::new() };
    let mut out = Vec::new();
    let claim = |rb: &mut RemoteBep, core: &mut crate::daemon::client::Core, out: &mut Vec<_>| {
        let Some(inf) = rb.inflight.clone() else { return };
        match inf.poll::<m::RunBepPoll>(core) {
            Polled::Waiting => {}
            Polled::Gone => rb.inflight = None,
            // Superseded by a newer run of the same BEP file (or already complete): the page is dropped.
            Polled::Done(_) if rb.finished => rb.inflight = None,
            Polled::Done(Ok(page)) => {
                rb.inflight = None;
                rb.next = rb.next.max(page.next);
                rb.finished |= page.finished;
                rb.diags.extend(page.diags);
                out.extend(page.results);
            }
            Polled::Done(Err(e)) => {
                rb.inflight = None;
                if !crate::daemon::client::is_transient(&e) {
                    // The daemon cannot read this BEP (outside its run directory, unknown root): stop polling.
                    rb.finished = true;
                }
            }
        }
    };
    claim(rb, core, &mut out);
    let due = active
        && rb.inflight.is_none()
        && !rb.finished
        && (wait.is_some() || now.saturating_sub(rb.last_ms) >= REMOTE_POLL_INTERVAL_MS);
    if due {
        let params = m::BepPollParams { root, path, after: rb.next };
        let mut b = IpcBudget::none();
        if let Ok(inf) = Inflight::send::<m::RunBepPoll>(core, &params, &mut b) {
            rb.inflight = Some(inf);
            rb.last_ms = now;
        }
    }
    if let Some(budget) = wait
        && let Some(id) = rb.inflight.as_ref().map(|i| i.id)
    {
        core.collect(budget, Some(id));
        claim(rb, core, &mut out);
    }
    out
}

/// Records daemon-reported test results of a run in the test.xml map (parsed suites, §6.6).
pub(crate) fn record_results(p: &mut Gleisdreieck, root: &str, config: &str, results: Vec<gd_proto::TestResultWire>) {
    let key = super::tests::run_key(Some(root), config);
    for r in results {
        if let Some(xml) = r.xml {
            p.test_xml.insert_inline(&key, &super::norm_label(&r.label), r.shard, r.run, r.attempt, xml);
        }
    }
}

/// Ticks: one `run.bep_poll` step for every active daemon-mode run of `root` (no waiting: replies are collected by
/// the next tick). Returns whether a run still needs polling.
fn poll_remote(p: &mut Gleisdreieck, root: &str) -> bool {
    let now = super::now_ms();
    let ops: Vec<String> = p
        .pending
        .runs
        .iter()
        .filter(|(_, r)| r.root == root && (remote_active(r, now) || remote_inflight(r)))
        .map(|(k, _)| k.clone())
        .collect();
    if ops.is_empty() {
        return false;
    }
    let Some(c) = remote::client(p, root) else { return false };
    let _m = meter::enter("bep_poll");
    c.with(remote::collect_now);
    for op in ops {
        let Some(run) = p.pending.runs.get_mut(&op) else { continue };
        let results = c.with(|core| remote_step(core, run, now, None));
        let config = run.config.clone();
        record_results(p, root, &config, results);
    }
    p.pending.runs.values().any(|r| r.root == root && (remote_active(r, now) || remote_inflight(r)))
}

/// Synchronous `run.bep_poll` of one daemon-mode run within `budget` (the test tree's lookup when a summary needs a
/// test.xml that has not arrived yet; `run-exited`). Returns the new results.
pub(crate) fn poll_remote_now(
    c: &crate::daemon::Client,
    run: &mut PendingRun,
    budget: &mut IpcBudget,
) -> Vec<gd_proto::TestResultWire> {
    c.with(|core| poll_remote_step(core, run, budget))
}

/// [`poll_remote_now`] on a borrowed client core.
pub(crate) fn poll_remote_step(
    core: &mut crate::daemon::client::Core,
    run: &mut PendingRun,
    budget: &mut IpcBudget,
) -> Vec<gd_proto::TestResultWire> {
    let now = super::now_ms();
    if !remote_active(run, now) && !run.remote.as_ref().is_some_and(|rb| rb.inflight.is_some()) {
        return Vec::new();
    }
    remote_step(core, run, now, Some(budget))
}

/// `run-exited` of a daemon-mode run: one last poll within the event's budget (≤ 10 ms, §6.0), then the compiler
/// diagnostics the daemon reported for its failed actions (`DiagSet::Build`); later pages still bring test results
/// (the tick polls for up to 30 s more).
fn remote_exited(p: &mut Gleisdreieck, ctx: &Invocation, op: &str) {
    let _m = meter::enter("run_exited");
    let Some(run) = p.pending.runs.get_mut(op) else { return };
    run.live = false;
    let root = run.root.clone();
    let config = run.config.clone();
    if let Some(rb) = run.remote.as_mut() {
        rb.exited_ms = Some(super::now_ms());
    }
    let Some(c) = remote::client(p, &root) else { return };
    let mut budget = IpcBudget::tick();
    let Some(run) = p.pending.runs.get_mut(op) else { return };
    let results = poll_remote_now(&c, run, &mut budget);
    let diags = run.remote.as_mut().and_then(|rb| {
        let ready = rb.finished || !rb.diags.is_empty();
        (ready && !rb.published).then(|| {
            rb.published = true;
            std::mem::take(&mut rb.diags)
        })
    });
    record_results(p, &root, &config, results);
    if let Some(files) = diags
        && !files.is_empty()
    {
        let effects = crate::daemon::events::to_effects(
            &root,
            &gd_proto::Event::Diagnostics { set: gd_proto::DiagSet::Build, files, replace: true, part: 0, parts: 1 },
        );
        crate::effects::apply(p, &root, effects, ctx);
    }
}

/// Reads one run's BEP file (whole text; the reader skips what it consumed) and records its test.xml locations.
fn read_bep(p: &mut Gleisdreieck, op: &str, last: bool) {
    let Some(run) = p.pending.runs.get(op) else { return };
    let root = run.root.clone();
    let exec_root = exec_root(p, &root);
    let Some(run) = p.pending.runs.get_mut(op) else { return };
    if last {
        run.live = false;
    }
    let key = super::tests::run_key(Some(&root), &run.config);
    for (label, shard, run_no, attempt, path) in read_run_bep(run, &exec_root) {
        p.test_xml.insert(&key, &super::norm_label(&label), shard, run_no, attempt, &path);
    }
}

/// Reads `run`'s BEP file (new events only; a rewritten file starts over, its `started` event resets the model) and
/// returns the test.xml locations seen so far. Also used by the test tree when a summary needs a test.xml the map
/// does not have yet.
pub(crate) fn read_run_bep(run: &mut PendingRun, exec_root: &str) -> Vec<(String, u32, u32, u32, String)> {
    run.last_read_ms = super::now_ms();
    let Some(path) = run.bep.clone() else { return Vec::new() };
    let Ok(text) = host::fs::read_file(&path) else { return Vec::new() };
    let events = run.reader.feed_full_text(&text);
    if events.is_empty() {
        return Vec::new();
    }
    for ev in &events {
        run.model.apply(ev);
    }
    run.model.test_xml_locations(exec_root)
}

/// Compiler diagnostics of the run's failed actions (stderr files need an `fs.read` grant) → `DiagSet::Build`.
fn publish_bep_diagnostics(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, model: &BepModel) {
    if model.exit().is_none() {
        return;
    }
    let ws = remote::ws_root(p, root);
    let exec_root = exec_root(p, root);
    let er = exec_root.clone();
    let read = move |f: &gd_bep::BepFile| -> Option<String> {
        let path = gd_bep::file_path(f, &er)?;
        let st = host::fs::stat(&path).ok()?;
        (st.size <= 1 << 20).then(|| host::fs::read_file(&path).ok()).flatten()
    };
    let diags = model.action_diagnostics(&read, &ws, &exec_root);
    // Failed actions whose stderr could not be read: keep the current problems rather than clearing them.
    if diags.is_empty() && !model.failed_actions().is_empty() {
        return;
    }
    let effect = diagnostics_effect(root, diags);
    crate::effects::apply(p, root, vec![effect], ctx);
}

/// `Effect::Diagnostics { set: Build, replace: true }` grouped by file.
fn diagnostics_effect(root: &str, diags: Vec<BuildDiag>) -> gd_engine::Effect {
    let mut files: BTreeMap<String, Vec<BuildDiag>> = BTreeMap::new();
    for d in diags {
        files.entry(d.path.clone()).or_default().push(d);
    }
    gd_engine::Effect::Diagnostics {
        root: root.to_string(),
        set: gd_engine::DiagSet::Build,
        files: files.into_iter().map(|(path, diags)| gd_engine::FileDiags { path, diags }).collect(),
        replace: true,
    }
}

#[cfg(test)]
mod tests;
