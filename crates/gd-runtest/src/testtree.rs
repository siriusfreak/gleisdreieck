//! Test output → test tree (DESIGN.md §4.4.4) and test selection → argv (`select_tests`).
//!
//! Node ids: `T:<label>` (one root per target, named by the label), `S:<label>:<suite>`, `C:<label>:<suite>:<case>`
//! (`C:<label>::<case>` for a case directly below the target, e.g. a Go test without subtests). Parents are always
//! emitted before their children and every id is started once.
//!
//! Sources of nodes, in order of arrival: console blocks `==================== Test output for //x:y[ (shard i of
//! n)| (run i of n)]:` parsed by the target language's [`text`] parser; test.xml (from [`TargetLookup::test_xml`])
//! read at each block footer and at the target's summary line (`//x:y  PASSED in 0.4s`, …), whose cases update or
//! extend the text-derived ones (Bazel's generic one-testcase XML never does); the summary line sets the target's
//! status. Flaky attempts repeat an identical header: blocks are counted per (label, shard, run) to number attempts.

pub mod text;
mod xml;

use std::collections::{BTreeMap, BTreeSet};

use gd_bep::TestStatus;
use gd_bep::console::{self, ConsoleLine};
use gd_index::Lang;

use text::{LangParser, TextParser};

/// One test-tree update (= the SDK's `PluginTestEvent` without the `location` range; the plugin converts).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TestEvent {
    /// A target or suite node (`parent` = `None` only for targets).
    SuiteStarted {
        id: String,
        parent: Option<String>,
        name: String,
        /// (absolute path, 0-based line).
        location: Option<(String, u32)>,
    },
    /// A case node.
    TestStarted { id: String, parent: Option<String>, name: String, location: Option<(String, u32)> },
    /// Status: passed.
    Passed { id: String, duration_ms: Option<u32> },
    /// Status: failed (`expected`/`actual` from `expected:<A> but was:<B>`).
    Failed { id: String, duration_ms: Option<u32>, message: String, expected: Option<String>, actual: Option<String> },
    /// Status: skipped / no status.
    Skipped { id: String, reason: Option<String> },
    /// Text attached to a node (failure details, test output).
    Output { id: String, text: String },
}

impl TestEvent {
    /// The node the event is about.
    pub fn id(&self) -> &str {
        match self {
            TestEvent::SuiteStarted { id, .. }
            | TestEvent::TestStarted { id, .. }
            | TestEvent::Passed { id, .. }
            | TestEvent::Failed { id, .. }
            | TestEvent::Skipped { id, .. }
            | TestEvent::Output { id, .. } => id,
        }
    }
}

/// `T:<label>`.
pub fn target_id(label: &str) -> String {
    format!("T:{label}")
}

/// `S:<label>:<suite>`.
pub fn suite_id(label: &str, suite: &str) -> String {
    format!("S:{label}:{suite}")
}

/// `C:<label>:<suite>:<case>` (`suite` empty for a case directly below the target).
pub fn case_id(label: &str, suite: &str, case: &str) -> String {
    format!("C:{label}:{suite}:{case}")
}

/// `test_xml` answers from an in-memory map the plugin fills from the run's BEP (`BepModel::test_xml_locations`,
/// read in the root's tick, §4.4.4), falling back to the `bazel-testlogs` path guess; it never reads BEP itself.
pub trait TargetLookup {
    /// Language of the target (selects the console parser); `None` sniffs the format.
    fn lang_of(&self, label: &str) -> Option<Lang>;
    /// XML text ≤ 1 MiB. `shard` and `run` are 1-based as in BEP and the console headers (an unsharded single run is
    /// `(1, 1)`); for flaky targets the newest attempt.
    fn test_xml(&mut self, label: &str, shard: u32, run: u32) -> Option<String>;
    /// Location (absolute path inside the project root, 0-based line) of a node: the target (`suite == None`), a
    /// suite (`case == None`) or a case (`suite == Some("")` for one directly below the target). `hint` is the
    /// test.xml `file`/`line` (workspace-relative, 1-based) when there is one. Default: none (interface change
    /// WP10-3; the plugin answers from the index and a cached [`crate::detect::scan`] + [`crate::detect::locate`]).
    fn location(
        &mut self,
        label: &str,
        suite: Option<&str>,
        case: Option<&str>,
        hint: Option<(&str, u32)>,
    ) -> Option<(String, u32)> {
        let _ = (label, suite, case, hint);
        None
    }
}

/// Most nodes one run may create (the host allows 100 000).
pub const MAX_NODES: usize = 50_000;
/// Longest partial line kept between chunks.
const MAX_PARTIAL: usize = 1 << 20;
/// Output bytes per `feed` call (the host accepts ≤ 4 MiB of events per call).
const MAX_OUTPUT_PER_CALL: usize = 3 << 20;
/// test.xml bytes one call starts reading; further reads wait for the next call (the summary lines of a large run
/// arrive in one chunk, and every summary may read a test.xml of up to 1 MiB: without a cap one call could exceed
/// the host's 500 ms hard limit and its 4 MiB event limit).
const XML_BYTES_PER_CALL: usize = 512 << 10;
/// Approximate event bytes after which one call starts no further test.xml read.
const EVENT_BYTES_PER_CALL: usize = 3 << 19;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Block {
    label: String,
    shard: u32,
    run: u32,
    parser: LangParser,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct TargetState {
    lang: Option<Lang>,
    /// Blocks seen per (shard, run): the attempt count.
    blocks: BTreeMap<(u32, u32), u32>,
    /// (shard, run) whose test.xml was read.
    xml_done: BTreeSet<(u32, u32)>,
    /// Failure message of Bazel's generic XML.
    generic_failure: Option<String>,
    /// Summary detail of a failed target whose status is already sent (a later generic XML amends the message).
    failure_detail: Option<String>,
    stats_probed: bool,
}

/// Partial line, current target block, emitted ids.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TestStreamParser {
    partial_line: String,
    current_label: Option<String>,
    emitted: BTreeSet<String>,
    block: Option<Block>,
    targets: BTreeMap<String, TargetState>,
    /// Last status signature per id (repeated identical statuses are not re-sent).
    statuses: BTreeMap<String, String>,
    /// Ids that already got output (test.xml details are not repeated for them).
    with_output: BTreeSet<String>,
    output_budget: usize,
    /// test.xml reads postponed by the per-call budget: (label, shard, run), oldest first.
    deferred: std::collections::VecDeque<(String, u32, u32)>,
    /// test.xml bytes read in this call.
    xml_used: usize,
    /// Approximate bytes of the events of this call (`counted` events measured so far).
    event_bytes: usize,
    counted: usize,
}

impl TestStreamParser {
    /// A parser for one run.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parents always before children.
    pub fn feed(&mut self, chunk: &str, lookup: &mut dyn TargetLookup) -> Vec<TestEvent> {
        self.begin_call();
        let mut out = Vec::new();
        self.drain_deferred(lookup, &mut out);
        self.partial_line.push_str(chunk);
        let buf = std::mem::take(&mut self.partial_line);
        let mut rest = buf.as_str();
        while let Some((line, tail)) = rest.split_once('\n') {
            self.line(line.trim_end_matches('\r'), lookup, &mut out);
            rest = tail;
        }
        self.partial_line = rest.to_string();
        if self.partial_line.len() > MAX_PARTIAL {
            let line = std::mem::take(&mut self.partial_line);
            self.line(&line, lookup, &mut out);
        }
        out
    }

    /// End of the run: the pending partial line and an open block are processed.
    ///
    /// test.xml reads that the per-call budget postponed are done first (as in every [`Self::feed`]); whatever still
    /// exceeds the budget stays queued for a later call.
    pub fn finish(&mut self, lookup: &mut dyn TargetLookup) -> Vec<TestEvent> {
        self.begin_call();
        let mut out = Vec::new();
        self.drain_deferred(lookup, &mut out);
        if !self.partial_line.is_empty() {
            let line = std::mem::take(&mut self.partial_line);
            self.line(line.trim_end_matches('\r'), lookup, &mut out);
        }
        self.close_block(lookup, &mut out);
        self.drain_deferred(lookup, &mut out);
        out
    }

    fn begin_call(&mut self) {
        self.output_budget = MAX_OUTPUT_PER_CALL;
        self.xml_used = 0;
        self.event_bytes = 0;
        self.counted = 0;
    }

    /// Whether this call may start another test.xml read (measures the events in `out` not yet counted).
    fn xml_allowed(&mut self, out: &[TestEvent]) -> bool {
        let new = out.get(self.counted..).unwrap_or(&[]);
        self.event_bytes = self.event_bytes.saturating_add(new.iter().map(approx_size).sum::<usize>());
        self.counted = out.len();
        self.xml_used < XML_BYTES_PER_CALL && self.event_bytes < EVENT_BYTES_PER_CALL
    }

    /// Postponed test.xml reads, oldest first, while the budget of this call lasts.
    fn drain_deferred(&mut self, lookup: &mut dyn TargetLookup, out: &mut Vec<TestEvent>) {
        while !self.deferred.is_empty() && self.xml_allowed(out) {
            let Some((label, shard, run)) = self.deferred.pop_front() else { break };
            self.merge_xml(&label, shard, run, lookup, out);
        }
    }

    fn line(&mut self, raw: &str, lookup: &mut dyn TargetLookup, out: &mut Vec<TestEvent>) {
        let stripped = gd_core::strip_ansi(raw);
        let line = stripped.as_ref();
        let class = console::classify(line);
        if self.block.is_some() {
            match class {
                ConsoleLine::TestOutputFooter => self.close_block(lookup, out),
                ConsoleLine::TestOutputHeader { label, shard, run } => {
                    self.close_block(lookup, out);
                    self.open_block(label, shard, run, lookup, out);
                }
                _ => {
                    if let Some(b) = self.block.as_mut() {
                        let label = b.label.clone();
                        let events = b.parser.feed_line(&label, line);
                        self.accept(&label, events, &BTreeMap::new(), lookup, out);
                    }
                }
            }
            return;
        }
        match class {
            ConsoleLine::TestOutputHeader { label, shard, run } => self.open_block(label, shard, run, lookup, out),
            ConsoleLine::Summary { label, status, cached, .. } => {
                let detail = line.trim_start().get(label.len()..).unwrap_or("").trim().to_string();
                self.summary(label, status, cached, &detail, lookup, out);
            }
            ConsoleLine::StatsOverRuns { label } => {
                let label = label.map(str::to_string).or_else(|| self.current_label.clone());
                let n = line
                    .split("Stats over ")
                    .nth(1)
                    .and_then(|r| r.split_whitespace().next())
                    .and_then(|n| n.parse::<u32>().ok())
                    .unwrap_or(0);
                if let Some(label) = label {
                    self.stats(&label, n, lookup, out);
                }
            }
            _ => {}
        }
    }

    fn target(&mut self, label: &str, lookup: &mut dyn TargetLookup, out: &mut Vec<TestEvent>) {
        if !self.targets.contains_key(label) {
            let lang = lookup.lang_of(label);
            self.targets.insert(label.to_string(), TargetState { lang, ..TargetState::default() });
        }
        let id = target_id(label);
        if !self.emitted.contains(&id) && self.emitted.len() < MAX_NODES {
            let location = lookup.location(label, None, None, None);
            self.emitted.insert(id.clone());
            out.push(TestEvent::SuiteStarted { id, parent: None, name: label.to_string(), location });
        }
    }

    fn open_block(
        &mut self,
        label: &str,
        shard: Option<(u32, u32)>,
        run: Option<(u32, u32)>,
        lookup: &mut dyn TargetLookup,
        out: &mut Vec<TestEvent>,
    ) {
        self.target(label, lookup, out);
        let shard = shard.map_or(1, |(i, _)| i);
        let run = run.map_or(1, |(i, _)| i);
        let mut lang = None;
        let mut attempt = 1;
        if let Some(ts) = self.targets.get_mut(label) {
            lang = ts.lang;
            let n = ts.blocks.entry((shard, run)).or_insert(0);
            *n += 1;
            attempt = *n;
            if attempt > 1 {
                // A later attempt of a flaky test: its test.xml is the newest one.
                ts.xml_done.remove(&(shard, run));
            }
        }
        if attempt > 1 {
            self.emit_output(&target_id(label), &format!("attempt {attempt}"), out);
        }
        self.current_label = Some(label.to_string());
        self.block = Some(Block { label: label.to_string(), shard, run, parser: LangParser::for_lang(lang) });
    }

    fn close_block(&mut self, lookup: &mut dyn TargetLookup, out: &mut Vec<TestEvent>) {
        let Some(mut b) = self.block.take() else { return };
        let events = b.parser.finish(&b.label);
        self.accept(&b.label, events, &BTreeMap::new(), lookup, out);
        self.merge_xml(&b.label, b.shard, b.run, lookup, out);
    }

    fn summary(
        &mut self,
        label: &str,
        status: TestStatus,
        cached: bool,
        detail: &str,
        lookup: &mut dyn TargetLookup,
        out: &mut Vec<TestEvent>,
    ) {
        self.target(label, lookup, out);
        self.current_label = Some(label.to_string());
        let skipped = detail.contains("SKIPPED");
        // A target that did not run in this invocation (FAILED TO BUILD, NO STATUS, SKIPPED, halted before testing)
        // has no test.xml of its own: the lookup's `bazel-testlogs` fallback would return the previous run's file,
        // whose cases are not results of this run. Blocks of this run were already merged when they closed.
        let ran =
            !matches!(status, TestStatus::FailedToBuild | TestStatus::NoStatus | TestStatus::ToolHaltedBeforeTesting)
                && !skipped;
        let keys: Vec<(u32, u32)> = match self.targets.get(label) {
            _ if !ran => Vec::new(),
            Some(ts) if !ts.blocks.is_empty() => ts.blocks.keys().copied().collect(),
            _ => vec![(1, 1)],
        };
        for (s, r) in keys {
            self.merge_xml(label, s, r, lookup, out);
        }
        let id = target_id(label);
        let generic = self.targets.get(label).and_then(|t| t.generic_failure.clone());
        let event = match status {
            TestStatus::Passed | TestStatus::Flaky => {
                if status == TestStatus::Flaky || cached {
                    self.emit_output(&id, detail, out);
                }
                TestEvent::Passed { id: id.clone(), duration_ms: summary_ms(detail) }
            }
            TestStatus::NoStatus => TestEvent::Skipped {
                id: id.clone(),
                reason: Some(if skipped { "SKIPPED" } else { "NO STATUS" }.to_string()),
            },
            _ => {
                let mut message = detail.to_string();
                if let Some(g) = generic {
                    message = format!("{message}\n{g}");
                }
                if let Some(ts) = self.targets.get_mut(label) {
                    ts.failure_detail = Some(detail.to_string());
                }
                TestEvent::Failed {
                    id: id.clone(),
                    duration_ms: summary_ms(detail),
                    message,
                    expected: None,
                    actual: None,
                }
            }
        };
        self.emit_status(event, out);
    }

    /// `Stats over N runs`: without console blocks (`--test_output=errors|summary`, debug) the other shards/runs are
    /// only reachable through test.xml, so they are probed (shards first, then runs; each stops at the first miss).
    fn stats(&mut self, label: &str, n: u32, lookup: &mut dyn TargetLookup, out: &mut Vec<TestEvent>) {
        let probe = match self.targets.get_mut(label) {
            Some(ts) if ts.blocks.is_empty() && !ts.stats_probed => {
                ts.stats_probed = true;
                true
            }
            _ => false,
        };
        if !probe {
            return;
        }
        let n = n.min(64);
        let mut shards = 1;
        while shards < n && self.merge_xml(label, shards + 1, 1, lookup, out) {
            shards += 1;
        }
        let mut runs = 1;
        while runs * shards < n && self.merge_xml(label, 1, runs + 1, lookup, out) {
            runs += 1;
        }
        for s in 2..=shards {
            for r in 2..=runs {
                self.merge_xml(label, s, r, lookup, out);
            }
        }
    }

    /// Reads and applies the test.xml of (label, shard, run) once; `true` when the lookup had one.
    fn merge_xml(
        &mut self,
        label: &str,
        shard: u32,
        run: u32,
        lookup: &mut dyn TargetLookup,
        out: &mut Vec<TestEvent>,
    ) -> bool {
        let Some(ts) = self.targets.get(label) else { return false };
        if ts.xml_done.contains(&(shard, run)) {
            return true;
        }
        let lang = ts.lang;
        if !self.xml_allowed(out) {
            // Over this call's budget: read it in a later call (assumed present, so shard/run probing goes on).
            let key = (label.to_string(), shard, run);
            if !self.deferred.contains(&key) {
                self.deferred.push_back(key);
            }
            return true;
        }
        let Some(text) = lookup.test_xml(label, shard, run) else { return false };
        self.xml_used = self.xml_used.saturating_add(text.len());
        if let Some(ts) = self.targets.get_mut(label) {
            ts.xml_done.insert((shard, run));
        }
        match xml::read(&text, lang) {
            Some(xml::XmlReport::Generic { failure }) => {
                let mut amend = None;
                if let Some(ts) = self.targets.get_mut(label) {
                    // The target's failure was already sent (this read was postponed): add the XML's message.
                    if let (Some(detail), Some(f)) = (&ts.failure_detail, &failure)
                        && ts.generic_failure.as_ref() != Some(f)
                    {
                        amend = Some(format!("{detail}\n{f}"));
                    }
                    ts.generic_failure = failure;
                }
                if let Some(message) = amend {
                    let id = target_id(label);
                    let duration_ms =
                        self.targets.get(label).and_then(|t| t.failure_detail.as_deref()).and_then(summary_ms);
                    self.emit_status(TestEvent::Failed { id, duration_ms, message, expected: None, actual: None }, out);
                }
            }
            Some(xml::XmlReport::Cases(cases)) => {
                let mut em = text::Emitter::default();
                for c in cases {
                    let mut events = Vec::new();
                    let mut hints = BTreeMap::new();
                    let id = match &c.case {
                        Some(case) => {
                            let id = em.case(label, c.suite.as_deref(), case, &mut events);
                            if let Some(h) = &c.hint {
                                hints.insert(id.clone(), h.clone());
                            }
                            id
                        }
                        None => em.suite(label, c.suite.as_deref().unwrap_or(""), &mut events),
                    };
                    if !self.with_output.contains(&id) {
                        text::push_output(&id, &c.result.output, &mut events);
                    }
                    events.push(text::status_event(id, &c.result.outcome, c.result.duration_ms));
                    self.accept(label, events, &hints, lookup, out);
                }
            }
            None => {}
        }
        true
    }

    /// Validates and de-duplicates events of `label` (from a text parser or test.xml) and resolves locations.
    fn accept(
        &mut self,
        label: &str,
        events: Vec<TestEvent>,
        hints: &BTreeMap<String, (String, u32)>,
        lookup: &mut dyn TargetLookup,
        out: &mut Vec<TestEvent>,
    ) {
        for e in events {
            match e {
                TestEvent::SuiteStarted { id, parent, name, location } => {
                    if let Some(location) = self.start(label, &id, parent.as_deref(), true, hints, lookup, location) {
                        out.push(TestEvent::SuiteStarted { id, parent, name, location });
                    }
                }
                TestEvent::TestStarted { id, parent, name, location } => {
                    if let Some(location) = self.start(label, &id, parent.as_deref(), false, hints, lookup, location) {
                        out.push(TestEvent::TestStarted { id, parent, name, location });
                    }
                }
                TestEvent::Output { id, text } => self.emit_output(&id, &text, out),
                status => self.emit_status(status, out),
            }
        }
    }

    /// `Some(location)` when the node may be started now (new id, known parent, below the node cap).
    #[allow(clippy::too_many_arguments)]
    fn start(
        &mut self,
        label: &str,
        id: &str,
        parent: Option<&str>,
        is_suite: bool,
        hints: &BTreeMap<String, (String, u32)>,
        lookup: &mut dyn TargetLookup,
        location: Option<(String, u32)>,
    ) -> Option<Option<(String, u32)>> {
        if self.emitted.contains(id) || self.emitted.len() >= MAX_NODES {
            return None;
        }
        let parent = parent?;
        if !self.emitted.contains(parent) {
            return None;
        }
        let location = location.or_else(|| {
            let suite_prefix = format!("S:{label}:");
            let (suite, case) = if is_suite {
                (id.strip_prefix(&suite_prefix).map(str::to_string), None)
            } else {
                let suite = parent.strip_prefix(&suite_prefix).unwrap_or("");
                let case = id.strip_prefix(&format!("C:{label}:{suite}:")).map(str::to_string);
                (Some(suite.to_string()), case)
            };
            let hint = hints.get(id).map(|(f, l)| (f.as_str(), *l));
            lookup.location(label, suite.as_deref(), case.as_deref(), hint)
        });
        self.emitted.insert(id.to_string());
        Some(location)
    }

    fn emit_status(&mut self, e: TestEvent, out: &mut Vec<TestEvent>) {
        let id = e.id().to_string();
        if !self.emitted.contains(&id) {
            return;
        }
        let sig = match &e {
            // A later duration (test.xml after text) is worth an update; a later "no duration" is not.
            TestEvent::Passed { duration_ms: None, .. }
                if self.statuses.get(&id).is_some_and(|s| s.starts_with('P')) =>
            {
                return;
            }
            TestEvent::Passed { duration_ms, .. } => format!("P{duration_ms:?}"),
            TestEvent::Failed { message, .. } => format!("F{message}"),
            TestEvent::Skipped { reason, .. } => format!("S{}", reason.as_deref().unwrap_or("")),
            _ => return,
        };
        if self.statuses.get(&id) == Some(&sig) {
            return;
        }
        self.statuses.insert(id, sig);
        out.push(e);
    }

    fn emit_output(&mut self, id: &str, text: &str, out: &mut Vec<TestEvent>) {
        if !self.emitted.contains(id) || text.trim().is_empty() {
            return;
        }
        let text = text::truncate(text, text::MAX_OUTPUT.min(self.output_budget));
        if text.len() > self.output_budget {
            return;
        }
        self.output_budget -= text.len();
        self.with_output.insert(id.to_string());
        out.push(TestEvent::Output { id: id.to_string(), text });
    }
}

/// Rough serialised size of an event (for the per-call budget).
fn approx_size(e: &TestEvent) -> usize {
    let loc = |l: &Option<(String, u32)>| l.as_ref().map_or(0, |(p, _)| p.len() + 16);
    64 + match e {
        TestEvent::SuiteStarted { id, parent, name, location }
        | TestEvent::TestStarted { id, parent, name, location } => {
            id.len() + parent.as_ref().map_or(0, String::len) + name.len() + loc(location)
        }
        TestEvent::Passed { id, .. } => id.len(),
        TestEvent::Failed { id, message, expected, actual, .. } => {
            id.len() + message.len() + expected.as_ref().map_or(0, String::len) + actual.as_ref().map_or(0, String::len)
        }
        TestEvent::Skipped { id, reason } => id.len() + reason.as_ref().map_or(0, String::len),
        TestEvent::Output { id, text } => id.len() + text.len(),
    }
}

/// `PASSED in 0.4s` / `FAILED in 2 out of 3 in 0.4s` → 400.
fn summary_ms(detail: &str) -> Option<u32> {
    let (_, secs) = detail.rsplit_once(" in ")?;
    text::seconds_ms(secs)
}

/// Whether `s` is a target label (`//x:y`, `@repo//x:y`).
fn is_label(s: &str) -> bool {
    s.starts_with("//") || (s.starts_with('@') && s.contains("//"))
}

/// What the word after a `--name` flag without `=` is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Value {
    /// Not a flag value.
    None,
    /// The value of a dropped flag (`--test_filter X`).
    Drop,
    /// Certainly the flag's value (a label-valued flag: `--platforms //p`).
    Keep,
    /// The flag's value unless it looks like a target pattern (`--config ci` vs `--keep_going //a:b`).
    Maybe,
}

/// Flags whose value is a label (the following word is kept although it looks like a target pattern).
const LABEL_VALUED: &[&str] = &[
    "--platforms",
    "--host_platform",
    "--extra_toolchains",
    "--extra_execution_platforms",
    "--run_under",
    "--crosstool_top",
    "--host_crosstool_top",
];

/// Common boolean flags (never followed by a value).
const BOOLEAN: &[&str] =
    &["--keep_going", "-k", "--verbose_failures", "--build_tests_only", "--announce_rc", "--subcommands", "-s"];

fn flag_value(name: &str, dropped: bool) -> Value {
    if dropped && matches!(name, "--test_filter" | "--test_arg") {
        Value::Drop
    } else if LABEL_VALUED.contains(&name) {
        Value::Keep
    } else if BOOLEAN.contains(&name) || name.starts_with("--no") {
        Value::None
    } else {
        Value::Maybe
    }
}

/// Whether a word of an argv looks like a target pattern rather than a flag value.
fn looks_like_pattern(w: &str) -> bool {
    !w.contains('=') && (is_label(w) || w.starts_with(':') || w.contains(':') || w.contains("..."))
}

/// A pytest selection argument (`path/x_test.py`, `path/x_test.py::Class::test`).
fn is_pytest_selection(arg: &str) -> bool {
    arg.ends_with(".py") || arg.contains(".py::")
}

/// Language family for combining filters across targets.
fn family(l: Lang) -> u8 {
    match l {
        Lang::Java | Lang::Kotlin | Lang::Scala => 1,
        Lang::Go => 2,
        Lang::Cc => 3,
        Lang::Python => 4,
        _ => 0,
    }
}

/// `select_tests(config, paths)` (§4.4.4): `paths` are display-name paths from the target node (`["//x:y",
/// "com.x.FooTest", "testBar"]`). Paths are grouped by label and turned into per-language filters
/// ([`crate::filter::for_rerun`]); the result is the full argv `test <labels> <base flags of the config> <filters>`.
/// `None` for selections that cannot be expressed: different filter languages, a whole target together with a
/// filtered one (one `--test_filter` applies to all targets), several Python targets with test arguments, filters
/// for a language without a filter syntax, or a path that does not start with a label.
pub fn select_tests(
    base_args: &[String],
    paths: &[Vec<String>],
    lang_of: &dyn Fn(&str) -> Option<Lang>,
) -> Option<Vec<String>> {
    let mut groups: Vec<(String, Vec<Vec<String>>)> = Vec::new();
    for p in paths {
        let (label, rest) = p.split_first()?;
        if !is_label(label) {
            return None;
        }
        match groups.iter_mut().find(|(l, _)| l == label) {
            Some((_, v)) => v.push(rest.to_vec()),
            None => groups.push((label.clone(), vec![rest.to_vec()])),
        }
    }
    if groups.is_empty() {
        return None;
    }
    let mut filtered: Vec<(Lang, crate::filter::FilterArgs)> = Vec::new();
    let mut whole = 0usize;
    for (label, rests) in &groups {
        if rests.iter().any(Vec::is_empty) {
            whole += 1;
            continue;
        }
        let lang = lang_of(label)?;
        if family(lang) == 0 {
            return None;
        }
        filtered.push((lang, crate::filter::for_rerun(lang, rests)));
    }
    let mut filter = crate::filter::FilterArgs::default();
    if let Some((first_lang, _)) = filtered.first() {
        let fam = family(*first_lang);
        if whole > 0 || filtered.iter().any(|(l, _)| family(*l) != fam) {
            return None;
        }
        if fam == 4 && filtered.len() > 1 {
            return None;
        }
        let sep = if fam == 3 { ":" } else { "|" };
        let mut parts: Vec<String> = Vec::new();
        for (_, f) in &filtered {
            if let Some(tf) = &f.test_filter {
                // Go filters with subtest levels cannot be combined with other targets' filters.
                if fam == 2 && filtered.len() > 1 && tf.contains('/') {
                    return None;
                }
                parts.push(tf.clone());
            }
            for a in &f.test_args {
                if !filter.test_args.contains(a) {
                    filter.test_args.push(a.clone());
                }
            }
            for e in &f.test_env {
                if !filter.test_env.contains(e) {
                    filter.test_env.push(e.clone());
                }
            }
        }
        if !parts.is_empty() {
            filter.test_filter = Some(parts.join(sep));
        }
    }
    // Base flags: the config argv without command, labels, earlier filters, and anything after `--`.
    let mut iter = base_args.iter();
    let cmd = match iter.next().map(String::as_str) {
        Some(c @ ("test" | "coverage")) => c.to_string(),
        _ => "test".to_string(),
    };
    let mut out = vec![cmd];
    out.extend(groups.iter().map(|(l, _)| l.clone()));
    let replace_args = !filter.test_args.is_empty();
    // A whole Python target drops an earlier run's pytest selection (`--test_arg=<path>.py[::…]`), which would
    // otherwise rerun only the old selection.
    let drop_py_selection = whole > 0 && groups.iter().any(|(l, _)| lang_of(l) == Some(Lang::Python));
    // The base's target patterns are dropped wherever they stand (Run Anything keeps the user's order, e.g.
    // `test --config=ci //a:b //c:d`): every word that is not a flag, unless it is the value of a preceding
    // `--name value` flag (a value never looks like a target pattern).
    let mut value = Value::None;
    for a in iter {
        if a == "--" {
            break;
        }
        match std::mem::replace(&mut value, Value::None) {
            Value::Drop => continue,
            Value::Keep if !a.starts_with('-') => {
                out.push(a.clone());
                continue;
            }
            Value::Maybe if !a.starts_with('-') && !looks_like_pattern(a) => {
                out.push(a.clone());
                continue;
            }
            Value::Keep | Value::Maybe | Value::None => {}
        }
        if !a.starts_with('-') {
            continue; // a target pattern of the base
        }
        if is_label(a.get(1..).unwrap_or("")) || a.starts_with("-:") {
            continue; // a negative target pattern
        }
        let (name, has_value) = match a.split_once('=') {
            Some((n, _)) => (n, true),
            None => (a.as_str(), false),
        };
        let dropped = name == "--test_filter"
            || (name == "--test_arg"
                && (replace_args
                    || (drop_py_selection && a.strip_prefix("--test_arg=").is_some_and(is_pytest_selection))));
        if !has_value {
            value = flag_value(name, dropped);
        }
        if !dropped {
            out.push(a.clone());
        }
    }
    for f in filter.flags() {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    Some(out)
}
