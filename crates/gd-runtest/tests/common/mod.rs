//! Shared helpers of the test-tree tests: a `TargetLookup` over recorded `testlogs/`, a tree validator and a
//! renderer for goldens.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gd_index::Lang;
use gd_runtest::testtree::{TargetLookup, TestEvent, TestStreamParser};

/// Language of a fixture label by package (ws-multilang layout; ws-minimal tests are custom rules).
pub fn fixture_lang(label: &str) -> Option<Lang> {
    let pkg = label.trim_start_matches("//").split(':').next().unwrap_or("");
    match pkg.split('/').next().unwrap_or("") {
        "java" => Some(Lang::Java),
        "kotlin" => Some(Lang::Kotlin),
        "go" => Some(Lang::Go),
        "python" => Some(Lang::Python),
        "cpp" | "broken" => Some(Lang::Cc),
        _ => None,
    }
}

/// test.xml files of one recorded variant (`testlogs/<variant>/<pkg>/<name>/…`).
pub struct FixtureLookup {
    pub root: PathBuf,
    pub grant: bool,
    pub calls: Vec<(String, u32, u32)>,
}

impl FixtureLookup {
    pub fn new(testlogs: PathBuf, grant: bool) -> Self {
        FixtureLookup { root: testlogs, grant, calls: Vec::new() }
    }

    fn dir_of(&self, label: &str) -> PathBuf {
        let l = label.trim_start_matches("//");
        let (pkg, name) = l.split_once(':').unwrap_or((l, l));
        self.root.join(pkg).join(name)
    }
}

fn find_dir(dir: &Path, shard: u32, run: u32) -> Option<PathBuf> {
    if shard == 1 && run == 1 && dir.join("test.xml").is_file() {
        return Some(dir.join("test.xml"));
    }
    let rd = std::fs::read_dir(dir).ok()?;
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        let mut s = None;
        let mut r = None;
        let parts: Vec<&str> = n.split('_').collect();
        let mut i = 0;
        while i + 3 < parts.len() + 1 {
            match (parts.get(i), parts.get(i + 1), parts.get(i + 2)) {
                (Some(&"shard"), Some(v), Some(&"of")) => s = v.parse::<u32>().ok(),
                (Some(&"run"), Some(v), Some(&"of")) => r = v.parse::<u32>().ok(),
                _ => {}
            }
            i += 1;
        }
        if s.unwrap_or(1) == shard && r.unwrap_or(1) == run && (s.is_some() || r.is_some()) {
            let p = e.path().join("test.xml");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

impl TargetLookup for FixtureLookup {
    fn lang_of(&self, label: &str) -> Option<Lang> {
        fixture_lang(label)
    }

    fn test_xml(&mut self, label: &str, shard: u32, run: u32) -> Option<String> {
        self.calls.push((label.to_string(), shard, run));
        if !self.grant {
            return None;
        }
        let p = find_dir(&self.dir_of(label), shard, run)?;
        std::fs::read_to_string(p).ok()
    }

    fn location(
        &mut self,
        label: &str,
        suite: Option<&str>,
        case: Option<&str>,
        hint: Option<(&str, u32)>,
    ) -> Option<(String, u32)> {
        // Only hinted cases and targets get a location in the fixtures, to show both paths.
        match (suite, case, hint) {
            (_, _, Some((f, l))) => Some((format!("/ws/{f}"), l.saturating_sub(1))),
            (None, None, _) => {
                Some((format!("/ws/{}/BUILD.bazel", label.trim_start_matches("//").split(':').next().unwrap_or("")), 0))
            }
            _ => None,
        }
    }
}

/// Checks the tree invariants: each id started once, parents before children, statuses/outputs only for started
/// ids. Returns the started ids.
pub fn validate(events: &[TestEvent]) -> BTreeSet<String> {
    let mut started = BTreeSet::new();
    for e in events {
        match e {
            TestEvent::SuiteStarted { id, parent, .. } | TestEvent::TestStarted { id, parent, .. } => {
                if let Some(p) = parent {
                    assert!(started.contains(p), "parent {p} of {id} not started before it");
                } else {
                    assert!(id.starts_with("T:"), "root {id} is not a target");
                }
                assert!(started.insert(id.clone()), "{id} started twice");
            }
            other => assert!(started.contains(other.id()), "event for unknown id {}", other.id()),
        }
    }
    started
}

#[derive(Default)]
struct Node {
    name: String,
    suite: bool,
    location: Option<(String, u32)>,
    status: String,
    outputs: usize,
    children: Vec<String>,
}

/// Renders the final tree: one line per node with its last status.
pub fn render(events: &[TestEvent]) -> String {
    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut roots = Vec::new();
    for e in events {
        match e {
            TestEvent::SuiteStarted { id, parent, name, location }
            | TestEvent::TestStarted { id, parent, name, location } => {
                let suite = matches!(e, TestEvent::SuiteStarted { .. });
                nodes.insert(
                    id.clone(),
                    Node {
                        name: name.clone(),
                        suite,
                        location: location.clone(),
                        status: "-".into(),
                        ..Node::default()
                    },
                );
                match parent {
                    Some(p) => nodes.get_mut(p).map(|n| n.children.push(id.clone())).unwrap_or(()),
                    None => roots.push(id.clone()),
                }
            }
            TestEvent::Passed { id, duration_ms } => {
                if let Some(n) = nodes.get_mut(id) {
                    n.status = format!("PASSED{}", duration_ms.map(|d| format!(" {d}ms")).unwrap_or_default());
                }
            }
            TestEvent::Failed { id, message, expected, actual, .. } => {
                if let Some(n) = nodes.get_mut(id) {
                    let first = message.lines().next().unwrap_or("");
                    let ea = match (expected, actual) {
                        (Some(e), Some(a)) => format!(" [expected {e:?}, actual {a:?}]"),
                        _ => String::new(),
                    };
                    n.status = format!("FAILED: {first}{ea}");
                }
            }
            TestEvent::Skipped { id, reason } => {
                if let Some(n) = nodes.get_mut(id) {
                    n.status = format!("SKIPPED{}", reason.as_ref().map(|r| format!(": {r}")).unwrap_or_default());
                }
            }
            TestEvent::Output { id, .. } => {
                if let Some(n) = nodes.get_mut(id) {
                    n.outputs += 1;
                }
            }
        }
    }
    let mut out = String::new();
    fn walk(nodes: &BTreeMap<String, Node>, id: &str, depth: usize, out: &mut String) {
        let Some(n) = nodes.get(id) else { return };
        let loc = n.location.as_ref().map(|(p, l)| format!(" @{p}:{l}")).unwrap_or_default();
        let outputs = if n.outputs > 0 { format!(" (+{} output)", n.outputs) } else { String::new() };
        out.push_str(&format!(
            "{}{} {} — {}{}{}   [{}]\n",
            "  ".repeat(depth),
            if n.suite { "S" } else { "C" },
            n.name,
            n.status,
            outputs,
            loc,
            id
        ));
        for c in &n.children {
            walk(nodes, c, depth + 1, out);
        }
    }
    for r in &roots {
        walk(&nodes, r, 0, &mut out);
    }
    out
}

/// Feeds `text` line by line and finishes.
pub fn parse_lines(text: &str, lookup: &mut dyn TargetLookup) -> Vec<TestEvent> {
    let mut p = TestStreamParser::new();
    let mut ev = Vec::new();
    for line in text.split_inclusive('\n') {
        ev.extend(p.feed(line, lookup));
    }
    ev.extend(p.finish(lookup));
    ev
}

/// Feeds `text` in pseudo-random chunks (cut anywhere, also inside lines and UTF-8 sequences are avoided).
pub fn parse_chunks(text: &str, seed: u64, lookup: &mut dyn TargetLookup) -> Vec<TestEvent> {
    let mut rng = gd_core::testutil::Lcg::new(seed);
    let mut p = TestStreamParser::new();
    let mut ev = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut n = 1 + rng.below(300);
        while n < rest.len() && !rest.is_char_boundary(n) {
            n += 1;
        }
        let n = n.min(rest.len());
        let (a, b) = rest.split_at(n);
        ev.extend(p.feed(a, lookup));
        rest = b;
    }
    ev.extend(p.finish(lookup));
    ev
}

pub fn data_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/recorded")
}
