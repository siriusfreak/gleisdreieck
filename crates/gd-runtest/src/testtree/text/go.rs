//! `go test` output (rules_go). With `-test.v` (`GO_TEST_WRAP_TESTV=1`): `=== RUN`, `=== NAME`/`PAUSE`/`CONT`,
//! `--- PASS/FAIL/SKIP: Name (0.00s)`; without it only failing tests are printed, a parent's `--- FAIL` line
//! **before** its indented subtests. Results are therefore collected and emitted at the end of the block: a
//! top-level test with subtests becomes a suite (`S:<label>:TestX`, cases `sub`, `sub/deeper`), one without subtests
//! a case directly below the target (`C:<label>::TestX`) — the same shape the rules_go JUnit XML yields.
//! Framing lines of `-test.v=test2json` start with `\x16` (^V), which is dropped.

use super::{CaseResult, Emitter, Outcome, TestEvent, TextParser, push_output, seconds_ms, status_event};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Rec {
    name: String,
    outcome: Option<Outcome>,
    duration_ms: Option<u32>,
    output: String,
}

/// Output bytes one block may buffer in total (results are emitted at the end of the block, so the whole block is
/// held; the plugin has 256 MiB).
const MAX_BUFFERED: usize = 8 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct GoParser {
    recs: Vec<Rec>,
    by_name: std::collections::BTreeMap<String, usize>,
    current: Option<usize>,
    buffered: usize,
}

impl GoParser {
    /// The record of `name`; `None` once a block has [`crate::testtree::MAX_NODES`] tests.
    fn rec(&mut self, name: &str) -> Option<usize> {
        if let Some(&i) = self.by_name.get(name) {
            return Some(i);
        }
        if self.recs.len() >= crate::testtree::MAX_NODES {
            return None;
        }
        self.recs.push(Rec { name: name.to_string(), ..Rec::default() });
        let i = self.recs.len() - 1;
        self.by_name.insert(name.to_string(), i);
        Some(i)
    }
}

/// `--- PASS: Name (0.00s)` → (status word, name, duration).
fn result_line(t: &str) -> Option<(&str, &str, Option<u32>)> {
    let rest = t.strip_prefix("--- ")?;
    let (word, rest) = rest.split_once(": ")?;
    if !matches!(word, "PASS" | "FAIL" | "SKIP") {
        return None;
    }
    let (name, dur) = match rest.rsplit_once(" (") {
        Some((n, d)) if d.ends_with("s)") => (n, seconds_ms(d)),
        _ => (rest, None),
    };
    Some((word, name.trim(), dur))
}

impl TextParser for GoParser {
    fn feed_line(&mut self, _label: &str, line: &str) -> Vec<TestEvent> {
        // `-test.v=test2json` (rules_go with GO_TEST_WRAP_TESTV=1) marks framing lines with a leading ^V.
        let line = line.trim_start_matches('\u{16}');
        let t = line.trim_start();
        if let Some(name) = t.strip_prefix("=== RUN ") {
            self.current = self.rec(name.trim());
        } else if let Some(rest) =
            t.strip_prefix("=== NAME").or_else(|| t.strip_prefix("=== CONT")).or_else(|| t.strip_prefix("=== PAUSE"))
        {
            let name = rest.trim();
            self.current = if name.is_empty() { None } else { self.rec(name) };
        } else if let Some((word, name, dur)) = result_line(t) {
            let i = self.rec(name);
            if let Some(r) = i.and_then(|i| self.recs.get_mut(i)) {
                r.outcome = Some(match word {
                    "PASS" => Outcome::Passed,
                    "SKIP" => Outcome::Skipped { reason: None },
                    _ => Outcome::Failed { message: String::new() },
                });
                r.duration_ms = dur;
            }
            self.current = i;
        } else if matches!(t, "PASS" | "FAIL")
            || t.starts_with("ok ")
            || t.starts_with("FAIL\t")
            || t.starts_with("exit status ")
        {
            self.current = None;
        } else if let Some(r) = self.current.and_then(|i| self.recs.get_mut(i))
            && r.output.len() < super::MAX_OUTPUT
            && self.buffered < MAX_BUFFERED
        {
            let text = line.strip_prefix("    ").unwrap_or(line);
            r.output.push_str(text);
            r.output.push('\n');
            self.buffered = self.buffered.saturating_add(text.len() + 1);
        }
        Vec::new()
    }

    fn finish(&mut self, label: &str) -> Vec<TestEvent> {
        let recs = std::mem::take(&mut self.recs);
        self.by_name.clear();
        self.current = None;
        self.buffered = 0;
        let parents: std::collections::BTreeSet<&str> =
            recs.iter().filter_map(|r| r.name.split_once('/').map(|(p, _)| p)).collect();
        let mut em = Emitter::default();
        let mut out = Vec::new();
        for r in &recs {
            let Some(outcome) = &r.outcome else { continue };
            let outcome = match outcome {
                Outcome::Failed { .. } => {
                    let msg = r.output.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("FAIL");
                    Outcome::Failed { message: msg.to_string() }
                }
                Outcome::Skipped { .. } => {
                    let reason = r.output.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string);
                    Outcome::Skipped { reason }
                }
                Outcome::Passed => Outcome::Passed,
            };
            match r.name.split_once('/') {
                Some((top, sub)) => {
                    let cr = CaseResult { outcome, duration_ms: r.duration_ms, output: r.output.clone() };
                    em.result(label, Some(top), sub, &cr, &mut out);
                }
                None if parents.contains(&r.name.as_str()) => {
                    let id = em.suite(label, &r.name, &mut out);
                    push_output(&id, &r.output, &mut out);
                    out.push(status_event(id, &outcome, r.duration_ms));
                }
                None => {
                    let cr = CaseResult { outcome, duration_ms: r.duration_ms, output: r.output.clone() };
                    em.result(label, None, &r.name, &cr, &mut out);
                }
            }
        }
        out
    }
}
