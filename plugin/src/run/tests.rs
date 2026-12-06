//! `TestResults`: one `TestStreamParser` per config id, `select_tests`, BEP test.xml map (docs/DESIGN.md §4.4.4; 13b).
//!
//! The host feeds whole console lines of a `framework = "plugin"` run (≤ 16 000 chars per chunk, 50 ms soft /
//! 500 ms hard budget, verify-run-test-ui §6). The parser state lives in `Gleisdreieck::tests` (key = short config
//! id); a new run of a config starts a new parser (at the launch, or at `run-started` for runs the user started).
//! test.xml locations come from the run's own BEP ([`XmlMap`], filled by `launch::poll_live` in the root's tick); the
//! parser never reads BEP itself. Node locations are answered from the index (targets) and from cached
//! `detect::scan`s of the target's sources (suites/cases), only for files inside the project root (the host rejects
//! the whole batch otherwise).

use std::collections::{BTreeMap, HashMap};

use crate::state::Gleisdreieck;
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
struct ConfigRun {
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

/// (config id, label, shard, run) → absolute test.xml from the run's BEP.
#[derive(Debug, Clone, Default)]
pub struct XmlMap {
    xml: BTreeMap<(String, String, u32, u32), (u32, String)>,
    configs: HashMap<String, ConfigRun>,
    /// Source scans (gutters and test locations).
    pub scans: ScanCache,
}

impl XmlMap {
    /// Records a test.xml location; a later attempt of a flaky test replaces an earlier one.
    pub fn insert(&mut self, config: &str, label: &str, shard: u32, run: u32, attempt: u32, path: &str) {
        let key = (config.to_string(), label.to_string(), shard.max(1), run.max(1));
        match self.xml.get(&key) {
            Some((a, _)) if *a > attempt => {}
            _ => {
                self.xml.insert(key, (attempt, path.to_string()));
            }
        }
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
}

/// Starts a new test tree for `config` (launch from the plugin).
pub fn new_run(p: &mut Gleisdreieck, config: &str, root: &str) {
    p.tests.remove(config);
    p.test_xml.prepare_run(config, root);
}

/// `TestResults::parse` (§4.4.4).
pub fn parse(p: &mut Gleisdreieck, config: &str, chunk: &str) -> Vec<PluginTestEvent> {
    let short = super::short_config_id(config).to_string();
    let root = p
        .test_xml
        .root_of(&short)
        .map(str::to_string)
        .or_else(|| p.pending.newest_of(&short).map(|r| r.root.clone()))
        .or_else(|| p.exported.args_of(None, &short).map(|(r, _)| r.to_string()))
        .or_else(|| if p.roots.len() == 1 { p.roots.keys().next().cloned() } else { None });
    let restart = p.test_xml.configs.get(&short).is_some_and(|c| c.finished) && starts_invocation(chunk);
    if restart || !p.test_xml.configs.contains_key(&short) {
        p.tests.remove(&short);
        let token = p.test_xml.configs.get(&short).and_then(|c| c.token.clone());
        p.test_xml.reset_config(&short, root.as_deref());
        if let Some(t) = token {
            p.test_xml.set_token(&short, &t);
        }
    }
    let mut parser = p.tests.remove(&short).unwrap_or_default();
    let ends = ends_run(chunk);
    let events = {
        let Gleisdreieck { engine, test_xml, .. } = &mut *p;
        let state = root.as_deref().and_then(|r| engine.project(r));
        let mut lookup = Lookup {
            config: &short,
            root: root.as_deref(),
            ws_root: root.as_deref().map(|r| ws_root_of(state, r)),
            index: state.map(|s| &s.index),
            testlogs: state.and_then(|s| s.info.as_ref()).map(|i| i.bazel_testlogs.clone()).filter(|t| !t.is_empty()),
            xml: &test_xml.xml,
            scans: &mut test_xml.scans,
            reads_left: READS_PER_CALL,
        };
        let mut ev = parser.feed(chunk, &mut lookup);
        if ends {
            ev.extend(parser.finish(&mut lookup));
        }
        ev
    };
    p.tests.insert(short.clone(), parser);
    if ends && let Some(c) = p.test_xml.configs.get_mut(&short) {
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

/// Lines that start a Bazel invocation (a rerun of a finished config in the same parser key).
fn starts_invocation(chunk: &str) -> bool {
    chunk.lines().any(|l| {
        let s = gd_core::strip_ansi(l);
        let t = s.trim_start();
        t.starts_with("INFO: Invocation ID:") || t.starts_with("Starting local Bazel server")
    })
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
pub fn select_tests(p: &mut Gleisdreieck, config: &str, tests: &[Vec<String>]) -> Option<Vec<String>> {
    let short = super::short_config_id(config);
    let (root, base): (String, Vec<String>) = match p.exported.args_of(None, short) {
        Some((r, a)) if !short.starts_with("bz-adhoc-") => (r.to_string(), a.to_vec()),
        _ => {
            let run = p.pending.newest_of(short)?;
            (run.root.clone(), run.args.clone())
        }
    };
    let index = super::index(p, &root);
    let lang_of = |label: &str| -> Option<Lang> {
        let t = index?.get(&super::norm_label(label))?;
        t.langs.first().copied()
    };
    gd_runtest::testtree::select_tests(&base, tests, &lang_of)
}

/// Answers the parser's questions from the index, the BEP map and cached scans.
struct Lookup<'a> {
    config: &'a str,
    root: Option<&'a str>,
    ws_root: Option<String>,
    index: Option<&'a TargetIndex>,
    testlogs: Option<String>,
    xml: &'a BTreeMap<(String, String, u32, u32), (u32, String)>,
    scans: &'a mut ScanCache,
    reads_left: u32,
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
        let from_bep = self.xml.get(&(self.config.to_string(), label.to_string(), shard, run)).map(|(_, p)| p.clone());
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
