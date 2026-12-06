//! googletest console output: `[ RUN      ] Suite.Name`, `[       OK ] Suite.Name (0 ms)`,
//! `[  FAILED  ] Suite.Name, where GetParam() = 2 (0 ms)`, `[  SKIPPED ] Suite.Name (0 ms)`. The list of failed
//! tests after `[==========] … ran.` repeats names and is ignored. `Suite` may hold `/` (`Inst/Fixture`,
//! `Typed/0`), so the split is at the first `.`.

use super::{CaseResult, Emitter, Outcome, TestEvent, TextParser};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct GtestParser {
    em: Emitter,
    /// (suite, case) of the running test and its output.
    current: Option<(String, String)>,
    output: String,
    done: bool,
}

fn split_name(full: &str) -> Option<(String, String)> {
    let full = full.split(", where ").next().unwrap_or(full).trim();
    let (s, c) = full.split_once('.')?;
    if s.is_empty() || c.is_empty() || s.contains(' ') {
        return None;
    }
    Some((s.to_string(), c.to_string()))
}

/// `Suite.Name (0 ms)` → (name part, ms).
fn name_and_ms(rest: &str) -> (&str, Option<u32>) {
    let rest = rest.trim();
    match rest.rsplit_once(" (") {
        Some((n, d)) if d.ends_with(" ms)") => (n, d.trim_end_matches(" ms)").trim().parse().ok()),
        _ => (rest, None),
    }
}

impl TextParser for GtestParser {
    fn feed_line(&mut self, label: &str, line: &str) -> Vec<TestEvent> {
        let mut out = Vec::new();
        let t = line.trim_end();
        let tag = t.strip_prefix('[').and_then(|r| r.split_once(']'));
        let Some((tag, rest)) = tag else {
            if self.current.is_some() && self.output.len() < super::MAX_OUTPUT {
                self.output.push_str(t);
                self.output.push('\n');
            }
            return out;
        };
        match tag.trim() {
            "RUN" if !self.done => {
                if let Some((s, c)) = split_name(rest) {
                    self.em.case(label, Some(&s), &c, &mut out);
                    self.current = Some((s, c));
                    self.output.clear();
                }
            }
            word @ ("OK" | "FAILED" | "SKIPPED") if !self.done => {
                let (name, ms) = name_and_ms(rest);
                let Some((s, c)) = split_name(name) else { return out };
                let output = std::mem::take(&mut self.output);
                let outcome = match word {
                    "OK" => Outcome::Passed,
                    "SKIPPED" => Outcome::Skipped {
                        reason: output.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string),
                    },
                    _ => {
                        let msg: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).take(8).collect();
                        Outcome::Failed { message: if msg.is_empty() { "FAILED".to_string() } else { msg.join("\n") } }
                    }
                };
                let cr = CaseResult { outcome, duration_ms: ms, output };
                self.em.result(label, Some(&s), &c, &cr, &mut out);
                self.current = None;
            }
            "==========" if rest.contains(" ran.") => {
                self.done = true;
                self.current = None;
            }
            _ => {
                if self.current.is_some() && self.output.len() < super::MAX_OUTPUT {
                    self.output.push_str(t);
                    self.output.push('\n');
                }
            }
        }
        out
    }

    fn finish(&mut self, _label: &str) -> Vec<TestEvent> {
        self.current = None;
        self.output.clear();
        Vec::new()
    }
}
