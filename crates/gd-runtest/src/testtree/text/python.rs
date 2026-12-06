//! Python console output of one block: `unittest -v` (`test_x (module.Class.test_x) ... ok`, failure sections
//! `FAIL: test_x (…)` + traceback) and `pytest -v` (`path.py::Class::test_x PASSED [ 20%]`, `____ test_x ____`
//! failure sections, `FAILED path.py::test_x - message` summary lines).
//!
//! Suite names: unittest → the class (`__main__.` dropped; HG reruns with `Class.method`), pytest → the node id
//! without the function (`path.py` or `path.py::Class`), so reruns can rebuild pytest node ids.

use super::{CaseResult, Emitter, Outcome, TestEvent, TextParser};

const PYTEST_WORDS: &[&str] = &["PASSED", "FAILED", "ERROR", "SKIPPED", "XFAIL", "XPASS"];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PyParser {
    em: Emitter,
    /// unittest header whose result is on a later line: (suite, case).
    pending: Option<(String, String)>,
    /// Open failure section: (case, text) — unittest `FAIL:`/`ERROR:` or pytest `___ name ___`.
    section: Option<(Option<(String, String)>, String)>,
    /// Cases seen in this block: (suite, case).
    cases: Vec<(String, String)>,
    case_set: std::collections::BTreeSet<(String, String)>,
    in_unittest_failure: bool,
}

/// Does `t` look like Python test output (for format sniffing)?
pub(crate) fn looks_like_python(t: &str) -> bool {
    unittest_line(t).is_some() || pytest_line(t).is_some()
}

/// `module.Class` → suite name.
fn unittest_suite(class_path: &str) -> String {
    class_path.strip_prefix("__main__.").unwrap_or(class_path).to_string()
}

/// `test_x (module.Class.test_x)` / `test_x (module.Class)` → (suite, case).
fn unittest_head(head: &str) -> Option<(String, String)> {
    let head = head.trim();
    let (name, rest) = head.split_once(" (")?;
    let path = rest.strip_suffix(')')?;
    if name.is_empty() || name.contains(' ') || path.contains(' ') || !path.contains('.') {
        return None;
    }
    let class = path.strip_suffix(name).and_then(|p| p.strip_suffix('.')).unwrap_or(path);
    Some((unittest_suite(class), name.to_string()))
}

/// `head ... result` → (suite, case, result).
fn unittest_line(t: &str) -> Option<(String, String, &str)> {
    let (head, result) = t.split_once(" ... ")?;
    let (s, c) = unittest_head(head)?;
    Some((s, c, result.trim()))
}

fn unittest_outcome(result: &str) -> Option<Outcome> {
    Some(match result {
        "ok" | "expected failure" => Outcome::Passed,
        "FAIL" | "ERROR" | "unexpected success" => Outcome::Failed { message: result.to_string() },
        r if r.starts_with("skipped") => {
            let reason =
                r.strip_prefix("skipped").map(|x| x.trim().trim_matches('\'').to_string()).filter(|x| !x.is_empty());
            Outcome::Skipped { reason }
        }
        _ => return None,
    })
}

/// pytest node id → (suite, case): `a.py::C::t[x]` → (`a.py::C`, `t[x]`).
pub(crate) fn pytest_node(nodeid: &str) -> Option<(String, String)> {
    let (base, params) = match nodeid.find('[') {
        Some(i) => (nodeid.get(..i)?, nodeid.get(i..)?),
        None => (nodeid, ""),
    };
    let (suite, func) = base.rsplit_once("::")?;
    if suite.is_empty() || func.is_empty() || !suite.contains(".py") {
        return None;
    }
    Some((suite.to_string(), format!("{func}{params}")))
}

/// `path::name STATUS [ 20%]` → (suite, case, status word, rest after the word).
fn pytest_line(t: &str) -> Option<(String, String, &'static str, String)> {
    let t = t.trim_end();
    let t = match t.rfind(" [") {
        Some(i) if t.ends_with("%]") => t.get(..i)?.trim_end(),
        _ => t,
    };
    for w in PYTEST_WORDS {
        let pat = format!(" {w}");
        let mut from = 0usize;
        while let Some(pos) = t.get(from..).and_then(|s| s.find(&pat)).map(|p| p + from) {
            let after = t.get(pos + pat.len()..).unwrap_or("");
            if after.is_empty() || after.starts_with(' ') {
                let nodeid = t.get(..pos)?.trim();
                // Parameter ids (`[a b]`) may hold spaces, the path and names may not.
                let base = nodeid.split('[').next().unwrap_or(nodeid);
                if !base.contains(' ')
                    && (base.len() == nodeid.len() || nodeid.ends_with(']'))
                    && let Some((s, c)) = pytest_node(nodeid)
                {
                    return Some((s, c, w, after.trim().to_string()));
                }
            }
            from = pos + pat.len();
        }
    }
    None
}

fn pytest_outcome(word: &str, rest: &str) -> Outcome {
    match word {
        "PASSED" | "XFAIL" => Outcome::Passed,
        "SKIPPED" => {
            let r = rest.trim().trim_start_matches('(').trim_end_matches(')').trim();
            Outcome::Skipped { reason: if r.is_empty() { None } else { Some(r.to_string()) } }
        }
        w => Outcome::Failed { message: w.to_string() },
    }
}

fn is_rule(t: &str, c: char, min: usize) -> bool {
    t.len() >= min && t.chars().all(|x| x == c)
}

impl PyParser {
    fn record(&mut self, label: &str, suite: &str, case: &str, outcome: &Outcome, out: &mut Vec<TestEvent>) {
        let cr = CaseResult { outcome: outcome.clone(), duration_ms: None, output: String::new() };
        self.em.result(label, Some(suite), case, &cr, out);
        let key = (suite.to_string(), case.to_string());
        if self.case_set.insert(key.clone()) {
            self.cases.push(key);
        }
    }

    /// Ends the open failure section: its text goes to the case as output, its last line becomes the message.
    fn close_section(&mut self, label: &str, out: &mut Vec<TestEvent>) {
        let Some((target, text)) = self.section.take() else { return };
        let Some((suite, case)) = target else { return };
        let message = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("FAILED").to_string();
        let cr = CaseResult { outcome: Outcome::Failed { message }, duration_ms: None, output: text };
        self.em.result(label, Some(&suite), &case, &cr, out);
    }

    /// The case of a pytest failure header `TestX.test_y` / `test_y[p]`.
    fn pytest_case_by_header(&self, name: &str) -> Option<(String, String)> {
        self.cases
            .iter()
            .find(|(s, c)| {
                c == name
                    || s.rsplit_once("::").is_some_and(|(_, cls)| format!("{}.{c}", cls.replace("::", ".")) == name)
            })
            .cloned()
    }
}

impl TextParser for PyParser {
    fn feed_line(&mut self, label: &str, line: &str) -> Vec<TestEvent> {
        let mut out = Vec::new();
        let t = line.trim_end();
        // unittest failure sections: "=====" / "FAIL: x (m.C.x)" / "-----" / traceback … until the next rule.
        if is_rule(t, '=', 70) {
            self.close_section(label, &mut out);
            self.in_unittest_failure = true;
            return out;
        }
        if self.in_unittest_failure {
            for kind in ["FAIL: ", "ERROR: "] {
                if let Some(head) = t.strip_prefix(kind) {
                    let target = unittest_head(head);
                    self.section = Some((target, String::new()));
                    self.in_unittest_failure = false;
                    return out;
                }
            }
            self.in_unittest_failure = false;
        }
        if let Some((_, text)) = self.section.as_mut() {
            let ends =
                (is_rule(t, '-', 70) && !text.is_empty()) || (t.starts_with('_') && t.ends_with('_') && t.len() > 8);
            let pytest_end = t.starts_with("====") && t.ends_with("====");
            if !(ends || pytest_end) {
                if is_rule(t, '-', 70) && text.is_empty() {
                    return out;
                }
                if text.len() < super::MAX_OUTPUT && !t.starts_with("- generated xml file") {
                    text.push_str(t);
                    text.push('\n');
                }
                return out;
            }
            self.close_section(label, &mut out);
        }
        // pytest failure section header: "____ TestX.test_y ____"
        if t.starts_with("___") && t.ends_with("___") {
            let name = t.trim_matches('_').trim();
            let target = self.pytest_case_by_header(name);
            self.section = Some((target, String::new()));
            return out;
        }
        // pytest short summary: "FAILED path::name - message"
        for word in ["FAILED ", "ERROR "] {
            if let Some(rest) = t.strip_prefix(word) {
                let (nodeid, msg) = rest.split_once(" - ").unwrap_or((rest, ""));
                if let Some((s, c)) = pytest_node(nodeid.trim()) {
                    let message = if msg.is_empty() { word.trim().to_string() } else { msg.trim().to_string() };
                    self.record(label, &s, &c, &Outcome::Failed { message }, &mut out);
                    return out;
                }
            }
        }
        if let Some((s, c, word, rest)) = pytest_line(t) {
            self.record(label, &s, &c, &pytest_outcome(word, &rest), &mut out);
            return out;
        }
        if let Some((s, c, result)) = unittest_line(t) {
            match unittest_outcome(result) {
                Some(o) => {
                    self.pending = None;
                    self.record(label, &s, &c, &o, &mut out);
                }
                None => {
                    // The test printed output after "... "; the result follows on a later line.
                    self.em.case(label, Some(&s), &c, &mut out);
                    self.pending = Some((s, c));
                }
            }
            return out;
        }
        if t.ends_with(')')
            && let Some((s, c)) = unittest_head(t)
        {
            // Docstring form: the header line alone, "first doc line ... ok" next.
            self.em.case(label, Some(&s), &c, &mut out);
            self.pending = Some((s, c));
            return out;
        }
        if let Some((s, c)) = self.pending.clone() {
            let result = t.rsplit_once(" ... ").map_or(t.trim(), |(_, r)| r.trim());
            if let Some(o) = unittest_outcome(result) {
                self.pending = None;
                self.record(label, &s, &c, &o, &mut out);
            }
        }
        out
    }

    fn finish(&mut self, label: &str) -> Vec<TestEvent> {
        let mut out = Vec::new();
        self.close_section(label, &mut out);
        self.pending = None;
        out
    }
}
