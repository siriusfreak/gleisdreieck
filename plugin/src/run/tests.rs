//! `TestResults`: one `TestStreamParser` per config id, `select_tests`, BEP test.xml map (docs/DESIGN.md §4.4.4; 13b).
//!
//! The host feeds whole console lines of a `framework = "plugin"` run (≤ 16 000 chars per chunk, 50 ms soft /
//! 500 ms hard budget, verify-run-test-ui §6). The parser state lives in `Gleisdreieck::tests` under [`run_key`]
//! (project root + short config id: per-target ids hash only the label, so two windows on worktrees of one repo share
//! ids); the root is the window the host serves the call for (`invoking_project`). A new run of a config starts a new
//! parser: at the launch, at `run-started` for runs the user started, and — for reruns the host announces with no
//! `run-started` — at the first line of a new Bazel invocation once the previous one printed its final
//! `Executed …` line ([`starts_invocation`]).
//! test.xml locations come from the run's own BEP ([`XmlMap`], filled by `launch::poll_live` in the root's tick, and
//! read synchronously by the lookup when a summary needs a test.xml the map does not have yet). Node locations are
//! answered from the index (targets) and from cached `detect::scan`s of the target's sources (suites/cases), only for
//! files inside the project root (the host rejects the whole batch otherwise).

use std::collections::{BTreeMap, HashMap};

use crate::state::Gleisdreieck;
use gd_bep::console::{self, ConsoleLine};
use gd_index::{Lang, TargetIndex};
use gd_runtest::detect::{self, Entry};
use gd_runtest::testtree::{TargetLookup, TestEvent};
use openidea_plugin::{
    Location, PluginTestEvent, Position, Range, TestFailed, TestOutput, TestPassed, TestSkipped, TestStart, host,
};

/// Largest test.xml read (§4.4.4).
const MAX_XML_BYTES: u64 = 1 << 20;
/// Largest source file scanned for test locations.
const MAX_SCAN_BYTES: usize = 512 << 10;
/// New source files one `parse` call may read for locations (§3.2: ≤ 2 small reads per provider call).
const READS_PER_CALL: u32 = 2;
/// Scans kept in the cache.
const MAX_SCANS: usize = 128;

/// Per-config run context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ConfigRun {
    root: Option<String>,
    /// Operation/run id the parser was started for.
    token: Option<String>,
    /// The run's final `Executed N out of M tests` line was seen.
    finished: bool,
}

/// `detect::scan` results by absolute path (key = FNV hash of the text), shared by gutters and test locations.
#[derive(Debug, Clone, Default)]
pub struct ScanCache {
    entries: HashMap<String, (u64, u64, std::rc::Rc<Vec<Entry>>)>,
    clock: u64,
}

impl ScanCache {
    /// The scan of `text` at `path` (computed once per content).
    pub fn scan(&mut self, path: &str, lang: Lang, text: &str) -> std::rc::Rc<Vec<Entry>> {
        let h = gd_core::fnv1a64(text.as_bytes());
        self.clock += 1;
        let now = self.clock;
        if let Some((hash, used, e)) = self.entries.get_mut(path)
            && *hash == h
        {
            *used = now;
            return e.clone();
        }
        let e = std::rc::Rc::new(detect::scan(lang, text));
        if self.entries.len() >= MAX_SCANS
            && let Some(oldest) = self.entries.iter().min_by_key(|(_, (_, u, _))| *u).map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(path.to_string(), (h, now, e.clone()));
        e
    }

    /// The cached scan of `path`, whatever its content.
    pub fn cached(&self, path: &str) -> Option<std::rc::Rc<Vec<Entry>>> {
        self.entries.get(path).map(|(_, _, e)| e.clone())
    }

    /// Number of cached scans.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// No scan cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// (run key, label, shard, run) → (attempt, absolute test.xml) from the run's BEP.
pub(crate) type XmlLocations = BTreeMap<(String, String, u32, u32), (u32, String)>;

/// Key of a config's run state (parser, test.xml map, token): the project root and the short config id. Per-target
/// ids hash only the label, so the root keeps two windows that run the same label apart.
pub fn run_key(root: Option<&str>, short: &str) -> String {
    match root {
        Some(r) => format!("{short}@{r}"),
        None => short.to_string(),
    }
}

/// Records a test.xml location; a later attempt of a flaky test replaces an earlier one.
pub(crate) fn insert_xml(
    xml: &mut XmlLocations,
    key: &str,
    label: &str,
    shard: u32,
    run: u32,
    attempt: u32,
    path: &str,
) {
    let k = (key.to_string(), label.to_string(), shard.max(1), run.max(1));
    match xml.get(&k) {
        Some((a, _)) if *a > attempt => {}
        _ => {
            xml.insert(k, (attempt, path.to_string()));
        }
    }
}

/// (run key, label, shard, run) → absolute test.xml from the run's BEP; run state per [`run_key`].
#[derive(Debug, Clone, Default)]
pub struct XmlMap {
    xml: XmlLocations,
    configs: HashMap<String, ConfigRun>,
    /// Source scans (gutters and test locations).
    pub scans: ScanCache,
}

impl XmlMap {
    /// Records a test.xml location; a later attempt of a flaky test replaces an earlier one.
    pub fn insert(&mut self, config: &str, label: &str, shard: u32, run: u32, attempt: u32, path: &str) {
        insert_xml(&mut self.xml, config, label, shard, run, attempt, path);
    }

    /// The test.xml of (config, label, shard, run), 1-based shard/run.
    pub fn get(&self, config: &str, label: &str, shard: u32, run: u32) -> Option<&str> {
        self.xml.get(&(config.to_string(), label.to_string(), shard, run)).map(|(_, p)| p.as_str())
    }

    /// A new run of `config` in `root`: forgets its test.xml locations and run state.
    pub fn reset_config(&mut self, config: &str, root: Option<&str>) {
        self.xml.retain(|(c, ..), _| c != config);
        self.configs.insert(config.to_string(), ConfigRun { root: root.map(str::to_string), ..ConfigRun::default() });
    }

    /// Like [`XmlMap::reset_config`] for a launch from the plugin (the parser is dropped by [`new_run`]).
    pub(crate) fn prepare_run(&mut self, config: &str, root: &str) {
        self.reset_config(config, Some(root));
    }

    /// Remembers which run (operation id) the config's parser belongs to.
    pub fn set_token(&mut self, config: &str, token: &str) {
        self.configs.entry(config.to_string()).or_default().token = Some(token.to_string());
    }

    /// Whether the config's parser was started for `token`.
    pub fn is_token(&self, config: &str, token: &str) -> bool {
        self.configs.get(config).and_then(|c| c.token.as_deref()) == Some(token)
    }

    /// Root of the config's current run.
    pub fn root_of(&self, config: &str) -> Option<&str> {
        self.configs.get(config).and_then(|c| c.root.as_deref())
    }

    /// Drops the run state of every key of `root` (project closed).
    pub fn forget_root(&mut self, root: &str) {
        let mine = |k: &str| k.split_once('@').is_some_and(|(_, r)| r == root);
        self.xml.retain(|(k, ..), _| !mine(k));
        self.configs.retain(|k, _| !mine(k));
    }
}

/// Starts a new test tree for `config` of `root` (launch from the plugin).
pub fn new_run(p: &mut Gleisdreieck, config: &str, root: &str) {
    let key = run_key(Some(root), config);
    p.tests.remove(&key);
    p.test_xml.prepare_run(&key, root);
}

/// Forgets the parsers and test.xml locations of a closed project (13c's `ProjectClosed` handler may call this next
/// to `Pending::forget_root`).
pub fn forget_root(p: &mut Gleisdreieck, root: &str) {
    p.tests.retain(|k, _| k.split_once('@').is_none_or(|(_, r)| r != root));
    p.test_xml.forget_root(root);
}

/// The project root of the window a window-less provider call (`parse`, `select_tests`) serves: the host passes the
/// run configuration's root as the invocation's workspace root.
fn invoking_root() -> Option<String> {
    host::invoking_project().and_then(|pr| pr.root().ok()).map(|r| super::norm_root(&r))
}

/// The root of a run of `short` when the host does not say: the newest recorded run, the only root exporting it,
/// the only adopted root.
fn guess_root(p: &Gleisdreieck, short: &str) -> Option<String> {
    p.pending
        .newest_of(short)
        .map(|r| r.root.clone())
        .or_else(|| super::launch::exported_root(p, short))
        .or_else(|| if p.roots.len() == 1 { p.roots.keys().next().cloned() } else { None })
}

/// `TestResults::parse` (§4.4.4).
pub fn parse(p: &mut Gleisdreieck, config: &str, chunk: &str) -> Vec<PluginTestEvent> {
    let short = super::short_config_id(config).to_string();
    let root = invoking_root().or_else(|| guess_root(p, &short));
    let key = run_key(root.as_deref(), &short);
    let restart = p.test_xml.configs.get(&key).is_some_and(|c| c.finished) && starts_invocation(chunk);
    if restart || !p.test_xml.configs.contains_key(&key) {
        p.tests.remove(&key);
        let token = p.test_xml.configs.get(&key).and_then(|c| c.token.clone());
        p.test_xml.reset_config(&key, root.as_deref());
        if let Some(t) = token {
            p.test_xml.set_token(&key, &t);
        }
    }
    let mut parser = p.tests.remove(&key).unwrap_or_default();
    let ends = ends_run(chunk);
    let events = {
        let Gleisdreieck { engine, test_xml, pending, .. } = &mut *p;
        let state = root.as_deref().and_then(|r| engine.project(r));
        let exec_root = state.and_then(|s| s.info.as_ref()).map(|i| i.execution_root.clone()).unwrap_or_default();
        let bep = root.as_deref().and_then(|r| pending.bep_source(r, &short));
        let XmlMap { xml, scans, .. } = test_xml;
        let mut lookup = Lookup {
            config: &key,
            root: root.as_deref(),
            ws_root: root.as_deref().map(|r| ws_root_of(state, r)),
            index: state.map(|s| &s.index),
            testlogs: state.and_then(|s| s.info.as_ref()).map(|i| i.bazel_testlogs.clone()).filter(|t| !t.is_empty()),
            xml,
            scans,
            reads_left: READS_PER_CALL,
            bep: bep.map(|run| BepSource { run, exec_root, read: false }),
        };
        let mut ev = parser.feed(chunk, &mut lookup);
        if ends {
            ev.extend(parser.finish(&mut lookup));
        }
        ev
    };
    p.tests.insert(key.clone(), parser);
    if ends && let Some(c) = p.test_xml.configs.get_mut(&key) {
        c.finished = true;
    }
    events.into_iter().map(to_sdk).collect()
}

fn ws_root_of(state: Option<&gd_engine::ProjectState>, root: &str) -> String {
    state
        .and_then(|s| s.workspace_root.clone().or_else(|| s.info.as_ref().map(|i| i.workspace.clone())))
        .filter(|w| !w.is_empty())
        .map_or_else(|| root.to_string(), |w| super::norm_root(&w))
}

/// The `Executed N out of M tests` line that ends a Bazel test invocation (after every summary line, also when
/// targets failed to build): the parser is finished there so postponed test.xml reads happen.
fn ends_run(chunk: &str) -> bool {
    chunk.lines().any(|l| {
        let s = gd_core::strip_ansi(l);
        let t = s.trim_start();
        t.starts_with("Executed ") && t.contains(" out of ") && t.contains(" test")
    })
}

/// Lines Bazel prints near the start of every invocation (Bazel 6–9; `(HH:MM:SS) ` of `--show_timestamps` is
/// skipped). A warm server prints neither `Invocation ID` nor `Starting local Bazel server`, but always the
/// loading/analysis progress and `INFO: Analyzed …` (`INFO: Found …`) before any test output.
const INVOCATION_MARKERS: [&str; 10] = [
    "INFO: Invocation ID:",
    "Starting local Bazel server",
    "Extracting Bazel installation",
    "Computing main repo mapping:",
    "Loading:",
    "Analyzing:",
    "INFO: Analyzed ",
    "INFO: Found ",
    "INFO: Build option ",
    "WARNING: Build option ",
];

/// Whether `chunk` belongs to a new Bazel invocation of a config whose previous invocation already printed its final
/// `Executed …` line: an invocation start line, or any test output header or summary line (a finished invocation
/// prints none after `Executed …`, so the next run's first test line restarts the tree even when Bazel's progress
/// output is filtered). The host sends no `run-started` for some reruns (a rerun that keeps the session's
/// `plugin.operation` parameter, OI `ops/run.rs`), so this is the only sign of a new run there.
fn starts_invocation(chunk: &str) -> bool {
    chunk.lines().any(|l| {
        let s = gd_core::strip_ansi(l);
        let t = strip_timestamp(s.trim_start());
        INVOCATION_MARKERS.iter().any(|m| t.starts_with(m))
            || matches!(console::classify(t), ConsoleLine::TestOutputHeader { .. } | ConsoleLine::Summary { .. })
    })
}

/// `(12:34:56) INFO: …` → `INFO: …` (`--show_timestamps`).
fn strip_timestamp(line: &str) -> &str {
    let Some(stamp) = line.get(..11) else { return line };
    let stamped = stamp.bytes().enumerate().all(|(i, c)| match i {
        0 => c == b'(',
        3 | 6 => c == b':',
        9 => c == b')',
        10 => c == b' ',
        _ => c.is_ascii_digit(),
    });
    if stamped { line.get(11..).unwrap_or(line) } else { line }
}

/// `TestEvent` → SDK event (`location` → a zero-width range at the start of the line).
pub fn to_sdk(e: TestEvent) -> PluginTestEvent {
    let loc = |l: Option<(String, u32)>| {
        l.map(|(path, line)| Location { path, range: Range::new(Position::new(line, 0), Position::new(line, 0)) })
    };
    match e {
        TestEvent::SuiteStarted { id, parent, name, location } => {
            PluginTestEvent::SuiteStarted(TestStart { id, parent, name, location: loc(location) })
        }
        TestEvent::TestStarted { id, parent, name, location } => {
            PluginTestEvent::TestStarted(TestStart { id, parent, name, location: loc(location) })
        }
        TestEvent::Passed { id, duration_ms } => PluginTestEvent::Passed(TestPassed { id, duration_ms }),
        TestEvent::Failed { id, duration_ms, message, expected, actual } => {
            PluginTestEvent::Failed(TestFailed { id, duration_ms, message, expected, actual, location: None })
        }
        TestEvent::Skipped { id, reason } => PluginTestEvent::Skipped(TestSkipped { id, reason }),
        TestEvent::Output { id, text } => PluginTestEvent::Output(TestOutput { id, text }),
    }
}

/// `TestResults::select_tests` (§4.4.4): the full argv `test <labels> <base flags of the config> <filters>`.
///
/// The base is the config's exported argv in the invoking window's root. Ad-hoc configs (`bz-adhoc-*`) are exported
/// with empty args and every gutter, targets-view or Run Anything test launch shares one, so the base is the newest
/// ad-hoc run of that root whose labels include every selected label; when none does (another window's run, a run
/// before a restart) the argv is built afresh for the selected labels with a new BEP slot, never another run's
/// `--test_arg`/`--test_env` flags. The result is remembered so the rerun's `run-started` records this argv.
pub fn select_tests(p: &mut Gleisdreieck, config: &str, tests: &[Vec<String>]) -> Option<Vec<String>> {
    let short = super::short_config_id(config).to_string();
    let root = invoking_root().or_else(|| guess_root(p, &short))?;
    let adhoc = short.starts_with("bz-adhoc-");
    let exported = (!adhoc).then(|| p.exported.args_of(Some(&root), &short).map(|(_, a)| a.to_vec())).flatten();
    let base = match exported {
        Some(a) => a,
        None if adhoc => adhoc_base(p, &root, &short, tests)?,
        None => p.pending.newest_in(&root, &short)?.args.clone(),
    };
    let index = super::index(p, &root);
    let lang_of = |label: &str| -> Option<Lang> {
        let t = index?.get(&super::norm_label(label))?;
        t.langs.first().copied()
    };
    let argv = gd_runtest::testtree::select_tests(&base, tests, &lang_of)?;
    if adhoc {
        p.pending.remember_selection(&root, &short, argv.clone());
    }
    Some(argv)
}

/// The base argv of a rerun of selected tests of an ad-hoc config (see [`select_tests`]).
fn adhoc_base(p: &mut Gleisdreieck, root: &str, short: &str, tests: &[Vec<String>]) -> Option<Vec<String>> {
    let mut labels: Vec<String> = Vec::new();
    for l in tests.iter().filter_map(|t| t.first()).map(|l| super::norm_label(l)) {
        if !labels.contains(&l) {
            labels.push(l);
        }
    }
    if labels.is_empty() {
        return None;
    }
    if let Some(run) = p.pending.newest_matching(root, short, |r| labels.iter().all(|l| r.labels.contains(l))) {
        return Some(run.args.clone());
    }
    let mode = if short == gd_runtest::ids::ADHOC_TEST { gd_runtest::argv::Mode::Test } else { return None };
    Some(super::launch::fresh_adhoc_args(p, root, mode, labels))
}

/// The run whose BEP a [`Lookup`] may read once per call when the map lacks a test.xml.
struct BepSource<'a> {
    run: &'a mut super::launch::PendingRun,
    exec_root: String,
    read: bool,
}

/// Answers the parser's questions from the index, the BEP map and cached scans.
struct Lookup<'a> {
    /// The [`run_key`] of the run.
    config: &'a str,
    root: Option<&'a str>,
    ws_root: Option<String>,
    index: Option<&'a TargetIndex>,
    testlogs: Option<String>,
    xml: &'a mut XmlLocations,
    scans: &'a mut ScanCache,
    reads_left: u32,
    bep: Option<BepSource<'a>>,
}

impl Lookup<'_> {
    /// Absolute path of a workspace-relative file, only inside the project root.
    fn abs(&self, ws_rel: &str) -> Option<String> {
        let root = self.root?;
        let ws = self.ws_root.as_deref().unwrap_or(root);
        let abs = gd_core::paths::normalize(&gd_core::paths::join(ws, ws_rel));
        gd_core::paths::is_within(root, &abs).then_some(abs)
    }

    /// The scan of a source file: cached, or read (≤ [`READS_PER_CALL`] per call).
    fn scan(&mut self, abs: &str) -> Option<std::rc::Rc<Vec<Entry>>> {
        if let Some(e) = self.scans.cached(abs) {
            return Some(e);
        }
        if self.reads_left == 0 {
            return None;
        }
        self.reads_left -= 1;
        let root = self.root?;
        let project = host::project_of(abs)?;
        let rel = gd_core::paths::strip_root(root, abs)?;
        let text = project.read_file(rel).ok()?;
        if text.len() > MAX_SCAN_BYTES {
            return None;
        }
        Some(self.scans.scan(abs, detect::lang_for_path(abs), &text))
    }

    /// Sources of `label` most likely to hold `suite` first.
    fn sources(&self, label: &str, suite: &str) -> Vec<String> {
        let Some(t) = self.index.and_then(|i| i.get(label)) else { return Vec::new() };
        // pytest suites name their file: `pkg/test_x.py` or `pkg/test_x.py::Class`.
        if let Some(file) = suite.split("::").next().filter(|f| f.ends_with(".py")) {
            return vec![file.to_string()];
        }
        let simple = suite.rsplit(['.', '$', '/']).next().unwrap_or(suite);
        let mut srcs: Vec<String> =
            t.srcs.iter().filter(|s| detect::lang_for_path(s) != Lang::Other).cloned().collect();
        srcs.sort_by_key(|s| {
            let stem = gd_core::paths::file_name(s).split('.').next().unwrap_or("");
            (stem != simple, s.clone())
        });
        srcs
    }
}

impl TargetLookup for Lookup<'_> {
    fn lang_of(&self, label: &str) -> Option<Lang> {
        self.index?.get(label)?.langs.first().copied()
    }

    fn test_xml(&mut self, label: &str, shard: u32, run: u32) -> Option<String> {
        let key = (self.config.to_string(), label.to_string(), shard, run);
        let mut from_bep = self.xml.get(&key).map(|(_, p)| p.clone());
        // The summary line can arrive before the root's tick (every 2 s) read the BEP event that names this test.xml:
        // read the run's BEP now, once per call.
        if from_bep.is_none()
            && let Some(src) = self.bep.as_mut().filter(|s| !s.read)
        {
            src.read = true;
            for (l, sh, r, attempt, path) in super::launch::read_run_bep(src.run, &src.exec_root) {
                insert_xml(self.xml, self.config, &super::norm_label(&l), sh, r, attempt, &path);
            }
            from_bep = self.xml.get(&key).map(|(_, p)| p.clone());
        }
        let path = from_bep.or_else(|| {
            // Fallback (wrong under -c opt/--config, §4.4.4): bazel-testlogs/<pkg>/<name>/test.xml.
            if shard != 1 || run != 1 {
                return None;
            }
            let logs = self.testlogs.as_deref()?;
            let (pkg, name) = label.strip_prefix("//")?.rsplit_once(':')?;
            Some(gd_core::paths::join(logs, &format!("{pkg}/{name}/test.xml")))
        })?;
        let st = host::fs::stat(&path).ok()?;
        if st.size > MAX_XML_BYTES {
            return None;
        }
        host::fs::read_file(&path).ok()
    }

    fn location(
        &mut self,
        label: &str,
        suite: Option<&str>,
        case: Option<&str>,
        hint: Option<(&str, u32)>,
    ) -> Option<(String, u32)> {
        let Some(suite) = suite else {
            let t = self.index?.get(label)?;
            let file = self.abs(t.build_file.as_deref()?)?;
            return Some((file, t.build_line.unwrap_or(1).saturating_sub(1)));
        };
        if let Some((file, line)) = hint
            && let Some(abs) = self.abs(file)
        {
            return Some((abs, line.saturating_sub(1)));
        }
        for src in self.sources(label, suite) {
            let Some(abs) = self.abs(&src) else { continue };
            let Some(entries) = self.scan(&abs) else { continue };
            if let Some(line) = detect::locate(&entries, suite, case) {
                return Some((abs, line));
            }
        }
        None
    }
}

#[cfg(test)]
mod unit;
