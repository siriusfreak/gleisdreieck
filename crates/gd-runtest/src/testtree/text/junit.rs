//! Bazel's JUnit4 runner text (`JUnit4 Test Runner`, progress dots, `There was 1 failure:` /
//! `There were 2 failures:`, `1) method(com.x.Class)` + message and stack, `FAILURES!!!`, `Tests run: …`,
//! `OK (n tests)`). Passing tests are not printed (WP0.5 U-15): passes come from test.xml only.

use super::{CaseResult, Emitter, Outcome, TestEvent, TextParser};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct JunitParser {
    in_failures: bool,
    /// (class, method, detail lines)
    pending: Option<(String, String, String)>,
}

/// `12) method(com.x.Class)` → (class, method).
fn failure_header(t: &str) -> Option<(String, String)> {
    let (num, rest) = t.split_once(") ")?;
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let body = rest.trim_end().strip_suffix(')')?;
    let open = body.rfind('(')?;
    let method = body.get(..open)?.trim();
    let class = body.get(open + 1..)?.trim();
    if method.is_empty() || class.is_empty() || class.contains(' ') {
        return None;
    }
    Some((class.to_string(), method.to_string()))
}

impl JunitParser {
    fn flush(&mut self, label: &str, out: &mut Vec<TestEvent>) {
        let Some((class, method, details)) = self.pending.take() else { return };
        let message = details.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("FAILED").to_string();
        let cr = CaseResult { outcome: Outcome::Failed { message }, duration_ms: None, output: details };
        Emitter::default().result(label, Some(&class), &method, &cr, out);
    }
}

impl TextParser for JunitParser {
    fn feed_line(&mut self, label: &str, line: &str) -> Vec<TestEvent> {
        let mut out = Vec::new();
        let t = line.trim_end();
        if t.starts_with("There was 1 failure:") || (t.starts_with("There were ") && t.ends_with(" failures:")) {
            self.flush(label, &mut out);
            self.in_failures = true;
            return out;
        }
        if t.starts_with("FAILURES!!!") || t.starts_with("Tests run: ") || t.starts_with("OK (") {
            self.flush(label, &mut out);
            self.in_failures = false;
            return out;
        }
        if !self.in_failures {
            return out;
        }
        if let Some((class, method)) = failure_header(t) {
            self.flush(label, &mut out);
            self.pending = Some((class, method, String::new()));
        } else if let Some((_, _, details)) = self.pending.as_mut()
            && details.len() < super::MAX_OUTPUT
        {
            details.push_str(t);
            details.push('\n');
        }
        out
    }

    fn finish(&mut self, label: &str) -> Vec<TestEvent> {
        let mut out = Vec::new();
        self.flush(label, &mut out);
        self.in_failures = false;
        out
    }
}
