//! `gd-cli testparse <transcript> [--xml-dir d] [--index index.json] [--events]` (§6.5): replays a recorded
//! `bazel test` transcript (§6.7 format) through `gd_runtest::testtree::TestStreamParser` chunk by chunk, exactly as
//! the plugin feeds the run console, and prints the resulting test tree for review.
//!
//! test.xml lookup (the plugin's order, §4.4.4): the transcript's BEP (`writes[from_arg = --build_event_json_file]`)
//! gives `test_xml_locations` (newest attempt per shard/run), resolved through the transcript's other `writes`
//! (`abs` → file in the recording directory); otherwise `--xml-dir d` is searched like `bazel-testlogs`
//! (`<pkg>/<name>/[shard_<s>_of_<n>[_run_<r>_of_<m>] | run_<r>_of_<m>]/test.xml`). `--index` (an `index.json` of
//! `gd-cli sync` or `index-<h>.json`) gives each target's language; without it the parser sniffs the format.

use crate::args::{Args, Spec};
use gd_engine::gd_bep::{BepModel, BepReader};
use gd_engine::gd_index::Lang;
use gd_engine::gd_runtest::testtree::{TargetLookup, TestEvent, TestStreamParser};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Usage line.
pub const USAGE: &str = "gd-cli testparse <transcript.json> [--xml-dir <dir>] [--index <index.json>] [--events]";

/// Placeholders of the recordings and the absolute stand-ins they get here: a BEP URI `file://$EXEC_ROOT/x` would
/// read as authority `$EXEC_ROOT` + path `/x`, so BEP text and `writes[].abs` are rewritten consistently first.
const PLACEHOLDERS: &[(&str, &str)] = &[("$EXEC_ROOT", "/gd-exec-root"), ("$OUTPUT_BASE", "/gd-output-base")];

fn absolutise(s: &str) -> String {
    PLACEHOLDERS.iter().fold(s.to_string(), |acc, (p, a)| acc.replace(p, a))
}

/// test.xml sources of one replay.
#[derive(Debug, Default)]
pub struct Lookup {
    langs: BTreeMap<String, Lang>,
    /// (label, shard, run) → absolute (placeholder) path of the newest attempt's test.xml.
    bep_xml: BTreeMap<(String, u32, u32), String>,
    /// Placeholder path → file in the recording directory.
    written: BTreeMap<String, PathBuf>,
    xml_dir: Option<PathBuf>,
    /// Paths answered, for the report: (label, shard, run, source).
    pub answered: Vec<(String, u32, u32, String)>,
}

impl Lookup {
    /// Builds the lookup from a transcript (JSON value) recorded in `rec_dir` (the parent of `transcripts/`).
    pub fn from_transcript(t: &serde_json::Value, rec_dir: &Path, xml_dir: Option<PathBuf>) -> Self {
        let mut l = Lookup { xml_dir, ..Lookup::default() };
        let writes = t.get("writes").and_then(|w| w.as_array()).cloned().unwrap_or_default();
        for w in &writes {
            let file = w.get("file").and_then(|f| f.as_str());
            if let (Some(abs), Some(file)) = (w.get("abs").and_then(|a| a.as_str()), file) {
                l.written.insert(absolutise(abs), rec_dir.join(file));
            }
            if w.get("from_arg").and_then(|f| f.as_str()) == Some("--build_event_json_file")
                && let Some(file) = file
                && let Ok(text) = std::fs::read_to_string(rec_dir.join(file))
            {
                let mut reader = BepReader::new();
                let mut model = BepModel::new();
                for e in reader.feed_full_text(&absolutise(&text)) {
                    model.apply(&e);
                }
                for (label, shard, run, _attempt, path) in model.test_xml_locations("/gd-exec-root") {
                    // Sorted by attempt: the last one wins (the newest attempt of a flaky test).
                    l.bep_xml.insert((label, shard, run), path);
                }
            }
        }
        l
    }

    /// Languages from an index JSON (`index.json` / `index-<h>.json`).
    pub fn with_index(mut self, index_json: &str) -> Result<Self, String> {
        let index = gd_engine::persist::index_from_json(index_json)?;
        for t in &index.targets {
            if let Some(lang) = t.langs.first() {
                self.langs.insert(t.label.clone(), *lang);
                self.langs.insert(display(&t.label), *lang);
            }
        }
        Ok(self)
    }

    fn guess(&self, label: &str, shard: u32, run: u32) -> Option<PathBuf> {
        let dir = self.xml_dir.as_ref()?;
        let l = display(label);
        let rest = l.strip_prefix("//")?;
        let (pkg, name) = rest.split_once(':').unwrap_or((rest, rest.rsplit('/').next().unwrap_or(rest)));
        let base = if pkg.is_empty() { dir.join(name) } else { dir.join(pkg).join(name) };
        if shard <= 1 && run <= 1 && base.join("test.xml").is_file() {
            return Some(base.join("test.xml"));
        }
        let rd = std::fs::read_dir(&base).ok()?;
        let mut names: Vec<String> =
            rd.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        let want_shard = format!("shard_{shard}_of_");
        let want_run = format!("run_{run}_of_");
        let fits = |n: &str| {
            let shard_ok = if n.starts_with("shard_") { n.starts_with(&want_shard) } else { shard <= 1 };
            let run_ok = match n.find("run_") {
                Some(i) => n.get(i..).is_some_and(|t| t.starts_with(&want_run)),
                None => run <= 1,
            };
            shard_ok && run_ok
        };
        names.iter().find(|n| fits(n)).map(|n| base.join(n).join("test.xml")).filter(|p| p.is_file())
    }
}

/// `@@//pkg:name` → `//pkg:name` (console labels of the main repository).
fn display(label: &str) -> String {
    label.strip_prefix("@@//").map_or_else(|| label.to_string(), |r| format!("//{r}"))
}

impl TargetLookup for Lookup {
    fn lang_of(&self, label: &str) -> Option<Lang> {
        self.langs.get(label).or_else(|| self.langs.get(&display(label))).copied()
    }

    fn test_xml(&mut self, label: &str, shard: u32, run: u32) -> Option<String> {
        let key = (display(label), shard.max(1), run.max(1));
        let from_bep = self
            .bep_xml
            .get(&key)
            .or_else(|| self.bep_xml.get(&(label.to_string(), key.1, key.2)))
            .and_then(|abs| self.written.get(abs).map(|f| (f.clone(), format!("BEP {abs}"))));
        let (path, source) = match from_bep {
            Some(found) => found,
            None => {
                let p = self.guess(label, key.1, key.2)?;
                let shown = format!("guess {}", p.display());
                (p, shown)
            }
        };
        let text = std::fs::read_to_string(&path).ok()?;
        if text.len() > 1 << 20 {
            return None;
        }
        self.answered.push((key.0, key.1, key.2, source));
        Some(text)
    }
}

/// Replays the chunks of a transcript through a fresh parser (stderr before stdout within a chunk: Bazel prints
/// the `FAIL:`/`INFO: From Testing` lines on stderr before the blocks on stdout).
pub fn replay(t: &serde_json::Value, lookup: &mut Lookup) -> Vec<TestEvent> {
    let mut parser = TestStreamParser::new();
    let mut events = Vec::new();
    let chunks = t.get("chunks").and_then(|c| c.as_array()).cloned().unwrap_or_default();
    for c in &chunks {
        for stream in ["stderr", "stdout"] {
            if let Some(text) = c.get(stream).and_then(|s| s.as_str())
                && !text.is_empty()
            {
                events.extend(parser.feed(text, lookup));
            }
        }
    }
    events.extend(parser.finish(lookup));
    events
}

#[derive(Debug, Default, Clone)]
struct Node {
    name: String,
    parent: Option<String>,
    suite: bool,
    status: Option<String>,
    output_bytes: usize,
}

/// The tree of an event list as indented text: `name [status]`, children in start order.
pub fn render_tree(events: &[TestEvent]) -> String {
    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for e in events {
        match e {
            TestEvent::SuiteStarted { id, parent, name, .. } | TestEvent::TestStarted { id, parent, name, .. } => {
                let suite = matches!(e, TestEvent::SuiteStarted { .. });
                if !nodes.contains_key(id) {
                    order.push(id.clone());
                }
                nodes.insert(id.clone(), Node { name: name.clone(), parent: parent.clone(), suite, ..Node::default() });
            }
            TestEvent::Passed { id, .. } => set_status(&mut nodes, id, "passed".into()),
            TestEvent::Failed { id, message, .. } => {
                let first = message.lines().next().unwrap_or_default();
                set_status(&mut nodes, id, if first.is_empty() { "FAILED".into() } else { format!("FAILED: {first}") });
            }
            TestEvent::Skipped { id, reason } => {
                set_status(&mut nodes, id, reason.as_ref().map_or("skipped".into(), |r| format!("skipped: {r}")));
            }
            TestEvent::Output { id, text } => {
                if let Some(n) = nodes.get_mut(id) {
                    n.output_bytes += text.len();
                }
            }
        }
    }
    let mut out = String::new();
    fn walk(out: &mut String, nodes: &BTreeMap<String, Node>, order: &[String], parent: Option<&str>, depth: usize) {
        for id in order.iter().filter(|id| nodes.get(*id).is_some_and(|n| n.parent.as_deref() == parent)) {
            let Some(n) = nodes.get(id) else { continue };
            let kind = if n.suite { "+" } else { "-" };
            let status = n.status.as_deref().unwrap_or("no status");
            let output = if n.output_bytes > 0 { format!(" ({} bytes output)", n.output_bytes) } else { String::new() };
            let _ = writeln!(out, "{}{kind} {} [{status}]{output}", "  ".repeat(depth), n.name);
            walk(out, nodes, order, Some(id), depth + 1);
        }
    }
    walk(&mut out, &nodes, &order, None, 0);
    out
}

fn set_status(nodes: &mut BTreeMap<String, Node>, id: &str, s: String) {
    if let Some(n) = nodes.get_mut(id) {
        n.status = Some(s);
    }
}

/// One line per event (`--events`).
pub fn render_events(events: &[TestEvent]) -> String {
    let mut out = String::new();
    for e in events {
        let line = match e {
            TestEvent::SuiteStarted { id, parent, name, .. } => format!("suite   {id} parent={parent:?} name={name:?}"),
            TestEvent::TestStarted { id, parent, name, .. } => format!("test    {id} parent={parent:?} name={name:?}"),
            TestEvent::Passed { id, duration_ms } => format!("passed  {id} {duration_ms:?}"),
            TestEvent::Failed { id, message, .. } => {
                format!("failed  {id} {:?}", message.lines().next().unwrap_or_default())
            }
            TestEvent::Skipped { id, reason } => format!("skipped {id} {reason:?}"),
            TestEvent::Output { id, text } => format!("output  {id} {} bytes", text.len()),
        };
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// `gd-cli testparse …`.
pub fn main(argv: &[String]) -> Result<ExitCode, String> {
    let a = Args::parse(argv, &Spec { values: &["xml-dir", "index"], switches: &["events"] })?;
    let [path] = a.positional.as_slice() else { return Err(format!("usage: {USAGE}")) };
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let t: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
    let tdir = Path::new(path).parent().unwrap_or(Path::new("."));
    let rec_dir = tdir.parent().unwrap_or(tdir);
    let mut lookup = Lookup::from_transcript(&t, rec_dir, a.value("xml-dir").map(PathBuf::from));
    if let Some(index) = a.value("index") {
        let text = std::fs::read_to_string(index).map_err(|e| format!("{index}: {e}"))?;
        lookup = lookup.with_index(&text)?;
    }
    let events = replay(&t, &mut lookup);
    if a.has("events") {
        print!("{}", render_events(&events));
    } else {
        print!("{}", render_tree(&events));
    }
    for (label, shard, run, source) in &lookup.answered {
        eprintln!("gd-cli: test.xml {label} shard {shard} run {run}: {source}");
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/recorded/bazel-8.2.0/ws-minimal");

    fn load(name: &str) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(format!("{REC}/transcripts/{name}")).unwrap()).unwrap()
    }

    #[test]
    fn sharded_runs_use_the_bep_test_xml() {
        let t = load("13-test.json");
        let mut l = Lookup::from_transcript(&t, Path::new(REC), None);
        let tree = render_tree(&replay(&t, &mut l));
        assert!(tree.starts_with("+ //tests:sharded_test [passed]"), "{tree}");
        assert!(!l.answered.is_empty());
        assert!(l.answered.iter().all(|(_, _, _, s)| s.starts_with("BEP /gd-exec-root/")), "{:?}", l.answered);
    }

    #[test]
    fn failing_target_and_xml_dir_guess() {
        let t = load("12-test.json");
        // Without BEP writes the --xml-dir guess answers.
        let mut stripped = t.clone();
        stripped["writes"] = serde_json::json!([]);
        let mut l = Lookup::from_transcript(&stripped, Path::new(REC), Some(Path::new(REC).join("testlogs/custom")));
        let tree = render_tree(&replay(&stripped, &mut l));
        assert!(tree.contains("//tests:fail_test [FAILED"), "{tree}");
        assert!(tree.contains("//tests:pass_test [passed]"), "{tree}");
        assert!(l.answered.iter().any(|(_, _, _, s)| s.starts_with("guess ")), "{:?}", l.answered);
    }

    #[test]
    fn guess_handles_shard_and_run_dirs() {
        let l = Lookup { xml_dir: Some(Path::new(REC).join("testlogs/custom-sharded")), ..Lookup::default() };
        let p = l.guess("//tests:sharded_test", 2, 1).unwrap();
        assert!(p.ends_with("tests/sharded_test/shard_2_of_2_run_1_of_2/test.xml"), "{}", p.display());
        assert!(l.guess("//tests:sharded_test", 3, 1).is_none());
        let l = Lookup { xml_dir: Some(Path::new(REC).join("testlogs/custom")), ..Lookup::default() };
        assert!(l.guess("@@//tests:pass_test", 1, 1).unwrap().ends_with("tests/pass_test/test.xml"));
    }

    #[test]
    fn index_gives_languages() {
        let idx = r#"{"targets":[{"label":"@@//go:test","kind":"go_test","langs":["Go"],"build_file":"go/BUILD","build_line":1,
            "srcs":[],"tags":[],"is_test":true,"is_executable":true,"external":false,"source":"Query"}]}"#;
        let l = Lookup::default().with_index(idx);
        match l {
            Ok(l) => assert_eq!(l.lang_of("//go:test"), Some(Lang::Go)),
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn events_render_one_line_each() {
        let ev = vec![
            TestEvent::SuiteStarted { id: "T:a".into(), parent: None, name: "a".into(), location: None },
            TestEvent::Failed {
                id: "T:a".into(),
                duration_ms: None,
                message: "x\ny".into(),
                expected: None,
                actual: None,
            },
        ];
        assert_eq!(render_events(&ev).lines().count(), 2);
        assert_eq!(render_tree(&ev), "+ a [FAILED: x]\n");
    }
}
