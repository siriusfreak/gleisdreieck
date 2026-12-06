//! Per-language console parsers → TestEvent. Each parser reads the lines of one `Test output for` block of one
//! target (ANSI already stripped) and emits suites and cases below the target node `T:<label>`, which the caller
//! has emitted. Formats: `go test -v` (rules_go with `GO_TEST_WRAP_TESTV=1`) and plain `go test`, googletest,
//! Bazel's JUnit4 runner, `unittest -v` and `pytest -v`.

mod go;
mod gtest;
mod junit;
mod python;

use std::collections::BTreeSet;

use super::{TestEvent, case_id, suite_id, target_id};

/// A console parser for one block.
pub trait TextParser {
    /// One line (without the newline) of the block of `label`.
    fn feed_line(&mut self, label: &str, line: &str) -> Vec<super::TestEvent>;
    /// The block ended (footer, or end of the run).
    fn finish(&mut self, label: &str) -> Vec<super::TestEvent>;
}

/// go -v, gtest, junit4 text, pytest -v, unittest -v.
pub fn parser_for(lang: super::super::detect::Lang) -> Box<dyn TextParser> {
    Box::new(LangParser::for_lang(Some(lang)))
}

/// Longest output text attached to one node.
pub(crate) const MAX_OUTPUT: usize = 64 * 1024;

/// Outcome of one case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Passed,
    Failed { message: String },
    Skipped { reason: Option<String> },
}

/// Result of one case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaseResult {
    pub outcome: Outcome,
    pub duration_ms: Option<u32>,
    pub output: String,
}

/// Emits parent-first suite/case starts of one block (the caller de-duplicates across blocks).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Emitter {
    started: BTreeSet<String>,
}

impl Emitter {
    /// `S:<label>:<suite>` (started on first use).
    pub(crate) fn suite(&mut self, label: &str, suite: &str, out: &mut Vec<TestEvent>) -> String {
        let id = suite_id(label, suite);
        if self.started.insert(id.clone()) {
            out.push(TestEvent::SuiteStarted {
                id: id.clone(),
                parent: Some(target_id(label)),
                name: suite.to_string(),
                location: None,
            });
        }
        id
    }

    /// `C:<label>:<suite>:<case>`; `suite == None` puts the case directly below the target (`C:<label>::<case>`).
    pub(crate) fn case(&mut self, label: &str, suite: Option<&str>, case: &str, out: &mut Vec<TestEvent>) -> String {
        let parent = match suite {
            Some(s) => self.suite(label, s, out),
            None => target_id(label),
        };
        let id = case_id(label, suite.unwrap_or(""), case);
        if self.started.insert(id.clone()) {
            out.push(TestEvent::TestStarted {
                id: id.clone(),
                parent: Some(parent),
                name: case.to_string(),
                location: None,
            });
        }
        id
    }

    /// A finished case: start, optional output, status.
    pub(crate) fn result(
        &mut self,
        label: &str,
        suite: Option<&str>,
        case: &str,
        r: &CaseResult,
        out: &mut Vec<TestEvent>,
    ) {
        let id = self.case(label, suite, case, out);
        push_output(&id, &r.output, out);
        out.push(status_event(id, &r.outcome, r.duration_ms));
    }
}

pub(crate) fn push_output(id: &str, text: &str, out: &mut Vec<TestEvent>) {
    let t = text.trim_end();
    if t.trim().is_empty() {
        return;
    }
    out.push(TestEvent::Output { id: id.to_string(), text: truncate(t, MAX_OUTPUT) });
}

pub(crate) fn status_event(id: String, outcome: &Outcome, duration_ms: Option<u32>) -> TestEvent {
    match outcome {
        Outcome::Passed => TestEvent::Passed { id, duration_ms },
        Outcome::Failed { message } => {
            let (expected, actual) = expected_actual(message);
            TestEvent::Failed { id, duration_ms, message: truncate(message, MAX_OUTPUT), expected, actual }
        }
        Outcome::Skipped { reason } => TestEvent::Skipped { id, reason: reason.clone() },
    }
}

/// At most `max` bytes, cut at a char boundary, with a marker.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (truncated)", s.get(..end).unwrap_or(""))
}

/// `expected:<A> but was:<B>` (JUnit 4) / `expected: <A> but was: <B>` (JUnit 5, kotlin.test).
pub(crate) fn expected_actual(message: &str) -> (Option<String>, Option<String>) {
    for (exp, was) in [("expected:<", "> but was:<"), ("expected: <", "> but was: <")] {
        if let Some((_, rest)) = message.split_once(exp)
            && let Some((e, tail)) = rest.split_once(was)
            && let Some(end) = tail.rfind('>')
        {
            return (Some(e.to_string()), tail.get(..end).map(str::to_string));
        }
    }
    (None, None)
}

/// `(0.01s)` → 10 ms.
pub(crate) fn seconds_ms(s: &str) -> Option<u32> {
    let v: f64 = s.trim().trim_start_matches('(').trim_end_matches(')').trim_end_matches('s').trim().parse().ok()?;
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    Some((v * 1000.0).round().min(f64::from(u32::MAX)) as u32)
}

/// The parser of one block, chosen by the target's language (`Auto` sniffs the format).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum LangParser {
    #[default]
    Auto,
    Go(go::GoParser),
    Gtest(gtest::GtestParser),
    Junit(junit::JunitParser),
    Python(python::PyParser),
}

impl LangParser {
    pub(crate) fn for_lang(lang: Option<gd_index::Lang>) -> Self {
        use gd_index::Lang;
        match lang {
            Some(Lang::Go) => LangParser::Go(go::GoParser::default()),
            Some(Lang::Cc) => LangParser::Gtest(gtest::GtestParser::default()),
            Some(Lang::Java | Lang::Kotlin | Lang::Scala) => LangParser::Junit(junit::JunitParser::default()),
            Some(Lang::Python) => LangParser::Python(python::PyParser::default()),
            _ => LangParser::Auto,
        }
    }

    /// The format of a line, for `Auto`.
    fn sniff(line: &str) -> Option<LangParser> {
        let t = line.trim_start_matches('\u{16}').trim_start();
        if t.starts_with("=== RUN ") || t.starts_with("--- FAIL: ") || t.starts_with("--- PASS: ") {
            Some(LangParser::Go(go::GoParser::default()))
        } else if t.starts_with("[ RUN      ]") || t.starts_with("[==========]") {
            Some(LangParser::Gtest(gtest::GtestParser::default()))
        } else if t.starts_with("JUnit4 Test Runner") {
            Some(LangParser::Junit(junit::JunitParser::default()))
        } else if python::looks_like_python(t) {
            Some(LangParser::Python(python::PyParser::default()))
        } else {
            None
        }
    }
}

impl TextParser for LangParser {
    fn feed_line(&mut self, label: &str, line: &str) -> Vec<TestEvent> {
        if *self == LangParser::Auto {
            match LangParser::sniff(line) {
                Some(p) => *self = p,
                None => return Vec::new(),
            }
        }
        match self {
            LangParser::Auto => Vec::new(),
            LangParser::Go(p) => p.feed_line(label, line),
            LangParser::Gtest(p) => p.feed_line(label, line),
            LangParser::Junit(p) => p.feed_line(label, line),
            LangParser::Python(p) => p.feed_line(label, line),
        }
    }

    fn finish(&mut self, label: &str) -> Vec<TestEvent> {
        match self {
            LangParser::Auto => Vec::new(),
            LangParser::Go(p) => p.finish(label),
            LangParser::Gtest(p) => p.finish(label),
            LangParser::Junit(p) => p.finish(label),
            LangParser::Python(p) => p.finish(label),
        }
    }
}
