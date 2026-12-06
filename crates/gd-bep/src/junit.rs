//! JUnit XML test reports (`test.xml`): Bazel's JUnit4 runner, rules_go, gtest, pytest (`xunit1`/`xunit2`) and
//! Bazel's generated fallback (one test case per target, `test.log` in the suite's `system-out`).
//!
//! Data model of HG `run/testResults/TestXmlParser.kt` (`TestSuites`/`TestSuite`/`TestCase`/`TestResultDetail`):
//! `error` wins over `failure` (HG `testCase.error ?: testCase.failure`); a suite's `system-out` is attached to its
//! test case when the suite has exactly one case without its own output (HG's fallback for Bazel-generated XML).
//! The tree building (suite splitting, location hints) lives in `gd_runtest`.

use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

/// A `<testcase>`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TestCase {
    pub name: String,
    pub class_name: Option<String>,
    pub time_s: Option<f64>,
    pub failure: Option<Failure>,
    /// The `skipped` message (or text); `Some("")` for a bare `<skipped/>`.
    pub skipped: Option<String>,
    pub stdout: Option<String>,
    /// `file` attribute (gtest, pytest xunit1).
    pub file: Option<String>,
    pub line: Option<u32>,
}

/// A `<failure>` or `<error>` of a test case.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Failure {
    /// `message` attribute (empty when absent).
    pub message: String,
    /// `type` attribute (`java.lang.AssertionError`); `None` when absent or empty.
    pub kind: Option<String>,
    /// Element text (stack trace, captured output).
    pub details: String,
    /// `<error>` rather than `<failure>`.
    pub is_error: bool,
}

/// A `<testsuite>` with its cases and nested suites.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TestSuite {
    pub name: String,
    pub cases: Vec<TestCase>,
    pub suites: Vec<TestSuite>,
    pub time_s: Option<f64>,
}

/// Nesting limit for `<testsuite>` elements (bounded work on hostile input).
const MAX_DEPTH: usize = 64;

/// `<testsuites>`/`<testsuite>` nesting.
///
/// Returns the top-level suites (the children of `<testsuites>`, or the root `<testsuite>`). Errors for malformed XML
/// and for a root element that is neither `testsuites` nor `testsuite`. Unknown elements and attributes are ignored.
pub fn parse(xml: &str) -> Result<Vec<TestSuite>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut top: Vec<TestSuite> = Vec::new();
    let mut suites: Vec<SuiteBuilder> = Vec::new();
    let mut case: Option<TestCase> = None;
    // Element whose text is being collected, and the text so far.
    let mut text_target: Option<TextTarget> = None;
    let mut text = String::new();
    let mut depth_other = 0usize; // unknown elements inside a collected element
    let mut root_seen = false;

    loop {
        let ev =
            reader.read_event().map_err(|e| format!("invalid JUnit XML at byte {}: {e}", reader.error_position()))?;
        match ev {
            Event::Start(e) => {
                let name = local_name(&e);
                if text_target.is_some() {
                    depth_other += 1;
                    continue;
                }
                if !root_seen {
                    root_seen = true;
                    if name != "testsuites" && name != "testsuite" {
                        return Err(format!("not a JUnit XML report (root element <{name}>)"));
                    }
                }
                match name.as_str() {
                    "testsuite" => {
                        if suites.len() >= MAX_DEPTH {
                            return Err("JUnit XML nested too deeply".to_string());
                        }
                        suites.push(SuiteBuilder::new(&e));
                    }
                    "testcase" => case = Some(new_case(&e)),
                    "failure" | "error" if case.is_some() => {
                        text_target = Some(TextTarget::Failure(failure_attrs(&e, name == "error")));
                        text.clear();
                    }
                    "skipped" if case.is_some() => {
                        text_target = Some(TextTarget::Skipped(attr(&e, "message").filter(|m| !m.is_empty())));
                        text.clear();
                    }
                    "system-out" => {
                        text_target = Some(TextTarget::SystemOut);
                        text.clear();
                    }
                    _ => {}
                }
            }
            Event::Empty(e) => {
                let name = local_name(&e);
                if text_target.is_some() {
                    continue;
                }
                if !root_seen {
                    root_seen = true;
                    if name != "testsuites" && name != "testsuite" {
                        return Err(format!("not a JUnit XML report (root element <{name}>)"));
                    }
                }
                match name.as_str() {
                    "testsuite" => {
                        let s = SuiteBuilder::new(&e).finish();
                        match suites.last_mut() {
                            Some(parent) => parent.suite.suites.push(s),
                            None => top.push(s),
                        }
                    }
                    "testcase" => {
                        let c = new_case(&e);
                        if let Some(s) = suites.last_mut() {
                            s.suite.cases.push(c);
                        }
                    }
                    "failure" | "error" => {
                        if let Some(c) = case.as_mut() {
                            set_failure(c, failure_attrs(&e, name == "error"));
                        }
                    }
                    "skipped" => {
                        if let Some(c) = case.as_mut() {
                            c.skipped = Some(attr(&e, "message").unwrap_or_default());
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if let Some(target) = &text_target {
                    if depth_other > 0 {
                        depth_other -= 1;
                        continue;
                    }
                    let collected = std::mem::take(&mut text);
                    match target.clone() {
                        TextTarget::Failure(mut f) => {
                            f.details = collected;
                            if let Some(c) = case.as_mut() {
                                set_failure(c, f);
                            }
                        }
                        TextTarget::Skipped(msg) => {
                            if let Some(c) = case.as_mut() {
                                let t = collected.trim();
                                c.skipped = Some(msg.unwrap_or_else(|| t.to_string()));
                            }
                        }
                        TextTarget::SystemOut => {
                            let out = collected;
                            match case.as_mut() {
                                Some(c) => c.stdout = Some(out),
                                None => {
                                    if let Some(s) = suites.last_mut() {
                                        s.system_out = Some(out);
                                    }
                                }
                            }
                        }
                    }
                    text_target = None;
                    continue;
                }
                match name.as_str() {
                    "testcase" => {
                        if let Some(c) = case.take()
                            && let Some(s) = suites.last_mut()
                        {
                            s.suite.cases.push(c);
                        }
                    }
                    "testsuite" => {
                        if let Some(b) = suites.pop() {
                            let s = b.finish();
                            match suites.last_mut() {
                                Some(parent) => parent.suite.suites.push(s),
                                None => top.push(s),
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(t) => {
                if text_target.is_some() {
                    text.push_str(&String::from_utf8_lossy(&t).replace("\r\n", "\n"));
                }
            }
            Event::CData(t) => {
                if text_target.is_some() {
                    text.push_str(&String::from_utf8_lossy(&t));
                }
            }
            Event::GeneralRef(r) => {
                if text_target.is_some() {
                    match r.resolve_char_ref() {
                        Ok(Some(c)) => text.push(c),
                        _ => {
                            let name = String::from_utf8_lossy(&r).into_owned();
                            match predefined_entity(&name) {
                                Some(s) => text.push_str(s),
                                None => {
                                    text.push('&');
                                    text.push_str(&name);
                                    text.push(';');
                                }
                            }
                        }
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !root_seen {
        return Err("empty JUnit XML".to_string());
    }
    // Unclosed elements (truncated file): keep what was read.
    if let Some(c) = case.take()
        && let Some(s) = suites.last_mut()
    {
        s.suite.cases.push(c);
    }
    while let Some(b) = suites.pop() {
        let s = b.finish();
        match suites.last_mut() {
            Some(parent) => parent.suite.suites.push(s),
            None => top.push(s),
        }
    }
    Ok(top)
}

#[derive(Debug, Clone)]
enum TextTarget {
    Failure(Failure),
    Skipped(Option<String>),
    SystemOut,
}

#[derive(Debug)]
struct SuiteBuilder {
    suite: TestSuite,
    system_out: Option<String>,
}

impl SuiteBuilder {
    fn new(e: &BytesStart<'_>) -> Self {
        Self {
            suite: TestSuite {
                name: attr(e, "name").unwrap_or_default(),
                time_s: attr(e, "time").and_then(|t| parse_time(&t)),
                ..TestSuite::default()
            },
            system_out: None,
        }
    }

    fn finish(mut self) -> TestSuite {
        if let Some(out) = self.system_out.filter(|o| !o.trim().is_empty())
            && let [only] = self.suite.cases.as_mut_slice()
            && only.stdout.as_deref().is_none_or(|s| s.trim().is_empty())
        {
            only.stdout = Some(out);
        }
        self.suite
    }
}

fn new_case(e: &BytesStart<'_>) -> TestCase {
    TestCase {
        name: attr(e, "name").unwrap_or_default(),
        class_name: attr(e, "classname").filter(|s| !s.is_empty()),
        time_s: attr(e, "time").and_then(|t| parse_time(&t)),
        file: attr(e, "file").filter(|s| !s.is_empty()),
        line: attr(e, "line").and_then(|l| l.trim().parse().ok()),
        ..TestCase::default()
    }
}

fn failure_attrs(e: &BytesStart<'_>, is_error: bool) -> Failure {
    Failure {
        message: attr(e, "message").unwrap_or_default(),
        kind: attr(e, "type").filter(|s| !s.is_empty()),
        details: String::new(),
        is_error,
    }
}

/// `error` wins over `failure`; the first of each kind is kept.
fn set_failure(c: &mut TestCase, f: Failure) {
    match &c.failure {
        None => c.failure = Some(f),
        Some(existing) if !existing.is_error && f.is_error => c.failure = Some(f),
        Some(_) => {}
    }
}

fn local_name(e: &BytesStart<'_>) -> String {
    String::from_utf8_lossy(e.local_name().as_ref()).into_owned()
}

/// Attribute value with entity and character references resolved (invalid references are kept literally).
fn attr(e: &BytesStart<'_>, key: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == key.as_bytes())
        .map(|a| unescape(&String::from_utf8_lossy(&a.value)))
}

fn predefined_entity(name: &str) -> Option<&'static str> {
    match name {
        "lt" => Some("<"),
        "gt" => Some(">"),
        "amp" => Some("&"),
        "quot" => Some("\""),
        "apos" => Some("'"),
        _ => None,
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(rest.get(..i).unwrap_or(""));
        let after = rest.get(i + 1..).unwrap_or("");
        let resolved = after.find(';').filter(|&j| j <= 32).and_then(|j| {
            let name = after.get(..j)?;
            let value = if let Some(num) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                char::from_u32(u32::from_str_radix(num, 16).ok()?)?.to_string()
            } else if let Some(num) = name.strip_prefix('#') {
                char::from_u32(num.parse().ok()?)?.to_string()
            } else {
                predefined_entity(name)?.to_string()
            };
            Some((value, j))
        });
        match resolved {
            Some((value, j)) => {
                out.push_str(&value);
                rest = after.get(j + 1..).unwrap_or("");
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `"0.004"`, `"0."` (gtest), `"1,234.5"`; negative or non-finite values are dropped.
fn parse_time(t: &str) -> Option<f64> {
    let cleaned: String = t.trim().chars().filter(|c| *c != ',').collect();
    let v: f64 = cleaned.strip_suffix('s').unwrap_or(&cleaned).parse().ok()?;
    if v.is_finite() && v >= 0.0 { Some(v) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities_and_char_refs() {
        assert_eq!(unescape("a &lt;b&gt; &amp; &quot;c&quot; &apos;"), "a <b> & \"c\" '");
        assert_eq!(unescape("x&#xA;y&#10;z"), "x\ny\nz");
        assert_eq!(unescape("broken & stuff &unknown; &#xZZ;"), "broken & stuff &unknown; &#xZZ;");
        assert_eq!(unescape("&"), "&");
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("0.004"), Some(0.004));
        assert_eq!(parse_time("0."), Some(0.0));
        assert_eq!(parse_time("1,234.5"), Some(1234.5));
        assert_eq!(parse_time("2.5s"), Some(2.5));
        assert_eq!(parse_time("-1"), None);
        assert_eq!(parse_time("NaN"), None);
        assert_eq!(parse_time("x"), None);
    }

    #[test]
    fn single_suite_root_and_nesting() {
        let xml = r#"<testsuite name="outer" time="1.5">
            <testsuite name="inner"><testcase name="a" classname="C" time="0.5"/></testsuite>
            <testcase name="b"><skipped/></testcase>
          </testsuite>"#;
        let s = parse(xml).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, "outer");
        assert_eq!(s[0].time_s, Some(1.5));
        assert_eq!(s[0].suites.len(), 1);
        assert_eq!(s[0].suites[0].cases[0].name, "a");
        assert_eq!(s[0].suites[0].cases[0].class_name.as_deref(), Some("C"));
        assert_eq!(s[0].cases[0].skipped.as_deref(), Some(""));
    }

    #[test]
    fn error_wins_over_failure() {
        let xml = r#"<testsuites><testsuite name="s"><testcase name="t">
            <failure message="f">ftext</failure><error message="e" type="Boom">etext</error><failure message="f2"/>
          </testcase></testsuite></testsuites>"#;
        let s = parse(xml).unwrap();
        let f = s[0].cases[0].failure.clone().unwrap();
        assert_eq!(
            f,
            Failure { message: "e".into(), kind: Some("Boom".into()), details: "etext".into(), is_error: true }
        );
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse("").is_err());
        assert!(parse("not xml").is_err());
        assert!(parse("<html><body/></html>").is_err());
        assert!(parse("<testsuites><testsuite></testcase></testsuites>").is_err());
        assert_eq!(parse("<testsuites/>").unwrap(), Vec::new());
        assert_eq!(parse("<?xml version='1.0'?><testsuites></testsuites>").unwrap(), Vec::new());
    }

    #[test]
    fn skipped_with_message_and_text() {
        let xml = r#"<testsuites><testsuite name="s">
            <testcase name="a"><skipped message="not today"/></testcase>
            <testcase name="b"><skipped>reason text</skipped></testcase>
          </testsuite></testsuites>"#;
        let s = parse(xml).unwrap();
        assert_eq!(s[0].cases[0].skipped.as_deref(), Some("not today"));
        assert_eq!(s[0].cases[1].skipped.as_deref(), Some("reason text"));
    }

    #[test]
    fn deep_nesting_is_bounded() {
        let xml = format!("{}{}", "<testsuite name='x'>".repeat(100), "</testsuite>".repeat(100));
        assert!(parse(&xml).is_err());
    }
}
