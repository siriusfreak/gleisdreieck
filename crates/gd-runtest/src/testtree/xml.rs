//! test.xml (JUnit) → cases of the test tree, named like the console parsers name them so that XML results update
//! text-derived nodes instead of duplicating them (§4.4.4 step 2).

use gd_bep::junit::{TestCase, TestSuite};
use gd_index::Lang;

use super::text::{CaseResult, Outcome};

/// One case (or, for Go, the status of a top-level test that has subtests: `case == None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct XmlCase {
    /// `None`: directly below the target.
    pub suite: Option<String>,
    pub case: Option<String>,
    pub result: CaseResult,
    /// `file`/`line` attributes (gtest, pytest xunit1): workspace-relative path, 1-based line.
    pub hint: Option<(String, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum XmlReport {
    /// Bazel's generated one-testcase XML (unittest without XML output, sh/custom tests): never turned into cases.
    Generic {
        failure: Option<String>,
    },
    Cases(Vec<XmlCase>),
}

fn flatten<'a>(suites: &'a [TestSuite], out: &mut Vec<(&'a TestSuite, &'a TestCase)>) {
    for s in suites {
        out.extend(s.cases.iter().map(|c| (s, c)));
        flatten(&s.suites, out);
    }
}

fn count_suites(suites: &[TestSuite]) -> usize {
    suites.iter().map(|s| 1 + count_suites(&s.suites)).sum()
}

fn ms(t: Option<f64>) -> Option<u32> {
    let v = t?;
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    Some((v * 1000.0).round().min(f64::from(u32::MAX)) as u32)
}

fn result_of(c: &TestCase) -> CaseResult {
    let mut output = String::new();
    let outcome = if let Some(f) = &c.failure {
        // rules_go writes `message="Failed"` and the test's output (framed by `=== RUN` / `--- FAIL`) as details.
        let generic = f.message.trim().is_empty() || f.message.trim() == "Failed";
        let from_details = f
            .details
            .lines()
            .map(|l| l.trim_start_matches('\u{16}').trim())
            .find(|l| !l.is_empty() && !l.starts_with("=== ") && !l.starts_with("--- "));
        let message = match (generic, from_details) {
            (true, Some(d)) => d.to_string(),
            (true, None) if f.message.trim().is_empty() => "FAILED".to_string(),
            _ => f.message.trim_end().to_string(),
        };
        output.push_str(&f.details);
        Outcome::Failed { message }
    } else if let Some(s) = &c.skipped {
        Outcome::Skipped { reason: Some(s.trim().to_string()).filter(|r| !r.is_empty()) }
    } else {
        Outcome::Passed
    };
    if let Some(o) = &c.stdout {
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(o);
    }
    CaseResult { outcome, duration_ms: ms(c.time_s), output }
}

/// pytest suite name from the `file` attribute and classname: `a/b.py` + `a.b.TestX` → `a/b.py::TestX`.
fn pytest_suite(file: &str, class_name: &str) -> String {
    let module = file.strip_suffix(".py").unwrap_or(file).replace('/', ".");
    if class_name == module || class_name.is_empty() {
        return file.to_string();
    }
    match class_name.strip_prefix(&format!("{module}.")) {
        Some(rest) => format!("{file}::{}", rest.replace('.', "::")),
        None => file.to_string(),
    }
}

/// Parses `xml` and maps its cases for a target of language `lang`. `None` when the XML is malformed.
pub(crate) fn read(xml: &str, lang: Option<Lang>) -> Option<XmlReport> {
    let suites = gd_bep::junit::parse(xml).ok()?;
    let mut flat = Vec::new();
    flatten(&suites, &mut flat);
    if let ([(s, c)], 1) = (flat.as_slice(), count_suites(&suites))
        && c.name == s.name
        && c.class_name.as_deref().is_none_or(str::is_empty)
    {
        let failure =
            c.failure.as_ref().map(|f| if f.message.is_empty() { "FAILED".to_string() } else { f.message.clone() });
        return Some(XmlReport::Generic { failure });
    }
    let go_parents: std::collections::BTreeSet<&str> = if lang == Some(Lang::Go) {
        flat.iter().filter_map(|(_, c)| c.name.split_once('/').map(|(p, _)| p)).collect()
    } else {
        std::collections::BTreeSet::new()
    };
    let mut out = Vec::new();
    for (s, c) in &flat {
        let class = c.class_name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| s.name.clone());
        let (suite, case) = match lang {
            Some(Lang::Go) => match c.name.split_once('/') {
                Some((top, sub)) => (Some(top.to_string()), Some(sub.to_string())),
                None if go_parents.contains(&c.name.as_str()) => (Some(c.name.clone()), None),
                None => (None, Some(c.name.clone())),
            },
            Some(Lang::Python) => {
                let suite = match &c.file {
                    Some(f) if !f.is_empty() => pytest_suite(f, c.class_name.as_deref().unwrap_or("")),
                    _ => class.strip_prefix("__main__.").unwrap_or(&class).to_string(),
                };
                (Some(suite), Some(c.name.clone()))
            }
            _ => (Some(class), Some(c.name.clone())),
        };
        let hint = match (&c.file, c.line) {
            (Some(f), Some(l)) if !f.is_empty() => Some((f.clone(), l)),
            _ => None,
        };
        out.push(XmlCase { suite, case, result: result_of(c), hint });
    }
    Some(XmlReport::Cases(out))
}
