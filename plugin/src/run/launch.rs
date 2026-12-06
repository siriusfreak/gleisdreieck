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

use std::collections::BTreeMap;

use crate::state::Gleisdreieck;
use gd_bep::diagnostics::{BuildDiag, StreamParser};
use gd_bep::{BepModel, BepReader};
use gd_engine::persist::{self, names};
use gd_runtest::argv::{self, Mode, Request};
use gd_runtest::filter::FilterArgs;
use gd_runtest::ids::{self, ConfigKind};
use openidea_plugin::{Error, Invocation, host};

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
            clear_stale_bep(p, bep.as_deref());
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
    let bep = super::data_dir().map(|d| persist::data_path(&d, &names::bep_run_adhoc(slot)));
    let args = adhoc_args(p, &l, &labels, bep.as_deref(), true);
    super::tests::new_run(p, adhoc, &root);
    clear_stale_bep(p, bep.as_deref());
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

/// Empties a BEP file before a launch writes it again, so a run whose Bazel fails before writing its own BEP never
/// reads the previous run's results; a file another live run is writing is left alone.
fn clear_stale_bep(p: &Gleisdreieck, bep: Option<&str>) {
    let Some(bep) = bep else { return };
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
    let bep = super::data_dir().map(|d| persist::data_path(&d, &names::bep_run_adhoc(slot)));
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
        && let Some(lang) = super::target(p, &l.root, label).and_then(|t| t.langs.first().copied())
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
    let run = PendingRun {
        root: root.to_string(),
        config: config.to_string(),
        labels: labels.to_vec(),
        mode: Some(mode),
        bep,
        args,
        live: true,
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
    let runnable: Vec<String> = labels
        .iter()
        .filter(|l| super::target(p, root, l).is_some_and(gd_index::TargetSummary::is_runnable))
        .cloned()
        .collect();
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
        p.pending.insert(
            op,
            PendingRun { root, config: short, labels, mode, bep, args, live: true, ..PendingRun::default() },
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
    let ws = super::workspace_root(p, &root);
    let exec_root = p.engine.project(&root).and_then(|s| s.info.as_ref()).map(|i| i.execution_root.clone());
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

/// Re-reads the BEP files of live runs of `root` (at most every 2 s each). Returns whether a run of `root` is
/// still live (13c keeps the root's tick armed while it is, §3.6 `RunStarted`/`RunExited`).
pub fn poll_live(p: &mut Gleisdreieck, root: &str) -> bool {
    let now = super::now_ms();
    let due: Vec<String> = p
        .pending
        .runs
        .iter()
        .filter(|(_, r)| r.root == root && r.live && now.saturating_sub(r.last_read_ms) >= BEP_READ_INTERVAL_MS)
        .map(|(k, _)| k.clone())
        .collect();
    for k in due {
        read_bep(p, &k, false);
    }
    p.pending.runs.values().any(|r| r.root == root && r.live)
}

/// Reads one run's BEP file (whole text; the reader skips what it consumed) and records its test.xml locations.
fn read_bep(p: &mut Gleisdreieck, op: &str, last: bool) {
    let Some(run) = p.pending.runs.get(op) else { return };
    let root = run.root.clone();
    let exec_root =
        p.engine.project(&root).and_then(|s| s.info.as_ref()).map(|i| i.execution_root.clone()).unwrap_or_default();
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
    let ws = super::workspace_root(p, root);
    let exec_root =
        p.engine.project(root).and_then(|s| s.info.as_ref()).map(|i| i.execution_root.clone()).unwrap_or_default();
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
