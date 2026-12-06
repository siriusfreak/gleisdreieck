//! Classification of Bazel test console lines (`--test_output=all|errors|summary`): `Test output for` block
//! headers/footers, per-target summary lines and `Stats over N runs` lines.
//!
//! Formats (Bazel `TestSummaryPrinter`, `TestRunnerAction.getTestSuffix`; verified on 8.2.0, WP0.5 U-15 and WP7
//! recordings in `tests/data/console/`):
//! ```text
//! ==================== Test output for //x:y:
//! ==================== Test output for //x:y (shard 1 of 2, run 2 of 2):
//! ================================================================================
//! //x:y                                                    (cached) PASSED in 0.3s
//! //x:y                                                    FAILED in 2 out of 3 in 0.4s
//! //x:y                                                    FLAKY, failed in 1 out of 2 in 0.4s
//! //x:y                                                    NO STATUS | FAILED TO BUILD | SKIPPED | TIMEOUT in 60.0s
//!   Stats over 4 runs: max = 0.4s, min = 0.4s, avg = 0.4s, dev = 0.0s
//! ```

use super::TestStatus;

/// The kind of one console line (labels borrow from the line).
#[derive(Debug, Clone, PartialEq)]
pub enum ConsoleLine<'a> {
    /// `"(shard 2 of 4)"`, `"(run 1 of 3)"`, `"(shard 1 of 2, run 2 of 2)"`.
    TestOutputHeader {
        label: &'a str,
        shard: Option<(u32, u32)>,
        run: Option<(u32, u32)>,
    },
    TestOutputFooter,
    /// `failed_of`: `"FAILED in 2 out of 3"`, `"FLAKY, failed in 1 out of 2"`.
    ///
    /// `cached` only for a fully cached result (`(cached)`, not `(1/2 cached)`); `SKIPPED` maps to `NoStatus`,
    /// `… HALTED BEFORE TESTING` to `ToolHaltedBeforeTesting`.
    Summary {
        label: &'a str,
        status: TestStatus,
        cached: bool,
        seconds: Option<f64>,
        failed_of: Option<(u32, u32)>,
    },
    /// `"Stats over 4 runs: max = …"`.
    StatsOverRuns {
        label: Option<&'a str>,
    },
    Other,
}

/// Input ANSI-stripped; also FAILED TO BUILD, SKIPPED, NO STATUS.
pub fn classify(line: &str) -> ConsoleLine<'_> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.starts_with('=') {
        return header_or_footer(line);
    }
    if line.starts_with("//") || line.starts_with('@') {
        if let Some(s) = summary(line) {
            return s;
        }
        if let Some((label, rest)) = line.split_once(char::is_whitespace)
            && is_stats(rest.trim_start())
        {
            return ConsoleLine::StatsOverRuns { label: Some(label) };
        }
        return ConsoleLine::Other;
    }
    if is_stats(line.trim_start()) {
        return ConsoleLine::StatsOverRuns { label: None };
    }
    ConsoleLine::Other
}

fn is_stats(t: &str) -> bool {
    t.strip_prefix("Stats over ")
        .and_then(|r| r.split_once(' '))
        .is_some_and(|(n, rest)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) && rest.starts_with("runs:"))
}

fn header_or_footer(line: &str) -> ConsoleLine<'_> {
    let t = line.trim_end();
    // Bazel's footer is exactly 80 '=' (Python's unittest prints 70 inside the block).
    if t.len() == 80 && t.bytes().all(|b| b == b'=') {
        return ConsoleLine::TestOutputFooter;
    }
    let rest = t.trim_start_matches('=');
    let Some(rest) = rest.strip_prefix(" Test output for ") else { return ConsoleLine::Other };
    let Some(rest) = rest.strip_suffix(':') else { return ConsoleLine::Other };
    let (label, suffix) = match rest.split_once(' ') {
        Some((l, s)) => (l, Some(s.trim())),
        None => (rest, None),
    };
    if !is_label(label) {
        return ConsoleLine::Other;
    }
    let mut shard = None;
    let mut run = None;
    if let Some(s) = suffix.and_then(|s| s.strip_prefix('(')).and_then(|s| s.strip_suffix(')')) {
        for part in s.split(',') {
            let words: Vec<&str> = part.split_whitespace().collect();
            if let [kind, i, "of", n] = words.as_slice()
                && let (Ok(i), Ok(n)) = (i.parse::<u32>(), n.parse::<u32>())
            {
                match *kind {
                    "shard" => shard = Some((i, n)),
                    "run" => run = Some((i, n)),
                    _ => {}
                }
            }
        }
    }
    ConsoleLine::TestOutputHeader { label, shard, run }
}

fn is_label(s: &str) -> bool {
    (s.starts_with("//") || (s.starts_with('@') && s.contains("//"))) && s.len() > 2
}

const STATUSES: &[(&str, TestStatus)] = &[
    ("FAILED TO BUILD", TestStatus::FailedToBuild),
    ("NO STATUS", TestStatus::NoStatus),
    ("REMOTE FAILURE", TestStatus::RemoteFailure),
    ("PASSED", TestStatus::Passed),
    ("FLAKY", TestStatus::Flaky),
    ("FAILED", TestStatus::Failed),
    ("TIMEOUT", TestStatus::Timeout),
    ("INCOMPLETE", TestStatus::Incomplete),
    ("SKIPPED", TestStatus::NoStatus),
];

fn summary(line: &str) -> Option<ConsoleLine<'_>> {
    let (label, rest) = line.split_once(char::is_whitespace)?;
    if !is_label(label) {
        return None;
    }
    let mut rest = rest.trim_start();
    let mut cached = false;
    // `(<configuration mnemonic>)` (several configurations) and `(cached)` / `(1/2 cached)` before the status.
    while let Some(inner) = rest.strip_prefix('(') {
        let (token, after) = inner.split_once(')')?;
        if token == "cached" {
            cached = true;
        }
        rest = after.trim_start();
    }
    let (status, after) = status_prefix(rest)?;
    let mut after = after;
    let mut failed_of = None;
    if let Some(r) = after.strip_prefix(", failed in ") {
        let (pair, r2) = out_of(r)?;
        failed_of = Some(pair);
        after = r2;
    } else if let Some(r) = after.strip_prefix(" in ")
        && let Some((pair, r2)) = out_of(r)
    {
        failed_of = Some(pair);
        after = r2;
    }
    let mut seconds = None;
    if let Some(r) = after.strip_prefix(" in ") {
        let (secs, r2) = r.split_once('s')?;
        seconds = Some(secs.trim().parse::<f64>().ok().filter(|v| v.is_finite())?);
        after = r2;
    }
    if !after.trim().is_empty() {
        return None;
    }
    Some(ConsoleLine::Summary { label, status, cached, seconds, failed_of })
}

fn status_prefix(s: &str) -> Option<(TestStatus, &str)> {
    for (text, status) in STATUSES {
        if let Some(rest) = s.strip_prefix(text)
            && (rest.is_empty() || rest.starts_with(' ') || rest.starts_with(','))
        {
            return Some((*status, rest));
        }
    }
    // "BLAZE HALTED BEFORE TESTING" / "TOOL HALTED BEFORE TESTING" (enum name with '_' → ' ').
    let idx = s.find(" HALTED BEFORE TESTING")?;
    let word = s.get(..idx)?;
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_uppercase()) {
        return Some((TestStatus::ToolHaltedBeforeTesting, s.get(idx + " HALTED BEFORE TESTING".len()..)?));
    }
    None
}

/// `"<n> out of <m>…"` → ((n, m), rest).
fn out_of(s: &str) -> Option<((u32, u32), &str)> {
    let (n, r) = s.split_once(" out of ")?;
    let n: u32 = n.trim().parse().ok()?;
    let end = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
    let m: u32 = r.get(..end)?.parse().ok()?;
    Some(((n, m), r.get(end..)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary_of(line: &str) -> (String, TestStatus, bool, Option<f64>, Option<(u32, u32)>) {
        match classify(line) {
            ConsoleLine::Summary { label, status, cached, seconds, failed_of } => {
                (label.to_string(), status, cached, seconds, failed_of)
            }
            other => panic!("{line:?} → {other:?}"),
        }
    }

    #[test]
    fn headers() {
        assert_eq!(
            classify("==================== Test output for //tests:pass_test:"),
            ConsoleLine::TestOutputHeader { label: "//tests:pass_test", shard: None, run: None }
        );
        assert_eq!(
            classify("==================== Test output for //tests:sharded_test (shard 1 of 2):"),
            ConsoleLine::TestOutputHeader { label: "//tests:sharded_test", shard: Some((1, 2)), run: None }
        );
        assert_eq!(
            classify("==================== Test output for //tests:pass_test (run 2 of 2):"),
            ConsoleLine::TestOutputHeader { label: "//tests:pass_test", shard: None, run: Some((2, 2)) }
        );
        assert_eq!(
            classify("==================== Test output for //tests:sharded_test (shard 2 of 2, run 1 of 2):"),
            ConsoleLine::TestOutputHeader { label: "//tests:sharded_test", shard: Some((2, 2)), run: Some((1, 2)) }
        );
        assert_eq!(
            classify("==================== Test output for @@rules_x+//pkg:t_test:"),
            ConsoleLine::TestOutputHeader { label: "@@rules_x+//pkg:t_test", shard: None, run: None }
        );
        assert_eq!(classify("==================== Test output for nothing:"), ConsoleLine::Other);
        assert_eq!(classify("==================== Test output for //x:y"), ConsoleLine::Other);
    }

    #[test]
    fn footer() {
        assert_eq!(classify(&"=".repeat(80)), ConsoleLine::TestOutputFooter);
        assert_eq!(classify("==="), ConsoleLine::Other);
        assert_eq!(classify(&"=".repeat(70)), ConsoleLine::Other);
    }

    #[test]
    fn summaries() {
        let pad = " ".repeat(56);
        assert_eq!(
            summary_of(&format!("//tests:pass_test{pad}PASSED in 0.3s")),
            ("//tests:pass_test".into(), TestStatus::Passed, false, Some(0.3), None)
        );
        assert_eq!(
            summary_of(&format!("//tests:pass_test{pad}(cached) PASSED in 0.3s")),
            ("//tests:pass_test".into(), TestStatus::Passed, true, Some(0.3), None)
        );
        assert_eq!(
            summary_of(&format!("//tests:fail_test{pad}FAILED in 2 out of 2 in 0.4s")),
            ("//tests:fail_test".into(), TestStatus::Failed, false, Some(0.4), Some((2, 2)))
        );
        assert_eq!(
            summary_of(&format!("//tests:flaky_test{pad}FLAKY, failed in 1 out of 2 in 0.4s")),
            ("//tests:flaky_test".into(), TestStatus::Flaky, false, Some(0.4), Some((1, 2)))
        );
        assert_eq!(
            summary_of("//:CalcTest                                                              NO STATUS"),
            ("//:CalcTest".into(), TestStatus::NoStatus, false, None, None)
        );
        assert_eq!(
            summary_of("//:FailingTest                                                     FAILED TO BUILD"),
            ("//:FailingTest".into(), TestStatus::FailedToBuild, false, None, None)
        );
        assert_eq!(
            summary_of("//x:skipped_test                                                           SKIPPED"),
            ("//x:skipped_test".into(), TestStatus::NoStatus, false, None, None)
        );
        assert_eq!(
            summary_of("//x:slow_test                                                     TIMEOUT in 60.0s"),
            ("//x:slow_test".into(), TestStatus::Timeout, false, Some(60.0), None)
        );
        assert_eq!(
            summary_of("//x:t                                                          (1/2 cached) PASSED in 1.0s"),
            ("//x:t".into(), TestStatus::Passed, false, Some(1.0), None)
        );
        assert_eq!(
            summary_of("//x:t (darwin_arm64-fastbuild)                                  FAILED in 0.1s"),
            ("//x:t".into(), TestStatus::Failed, false, Some(0.1), None)
        );
        assert_eq!(
            summary_of("@@rules_go+//go:t                                           REMOTE FAILURE"),
            ("@@rules_go+//go:t".into(), TestStatus::RemoteFailure, false, None, None)
        );
        assert_eq!(
            summary_of("//x:t                                                       INCOMPLETE"),
            ("//x:t".into(), TestStatus::Incomplete, false, None, None)
        );
        assert_eq!(
            summary_of("//x:t                                           BLAZE HALTED BEFORE TESTING"),
            ("//x:t".into(), TestStatus::ToolHaltedBeforeTesting, false, None, None)
        );
    }

    #[test]
    fn non_summaries() {
        for l in [
            "//tests:pass_test is great",
            "//tests:pass_test PASSED in a while",
            "//x:t PASSEDX",
            "// comment PASSED",
            "@ PASSED",
            "//x:t (cached PASSED",
            "FAIL: //tests:fail_test (Exit 1) (see /OB/test.log)",
            "FLAKY: //tests:flaky_test (Summary)",
            "INFO: From Testing //tests:sharded_test (shard 1 of 2):",
            "Executed 4 out of 4 tests: 3 tests pass and 1 fails locally.",
            "",
        ] {
            assert_eq!(classify(l), ConsoleLine::Other, "{l:?}");
        }
    }

    #[test]
    fn stats() {
        assert_eq!(
            classify("  Stats over 4 runs: max = 0.4s, min = 0.4s, avg = 0.4s, dev = 0.0s"),
            ConsoleLine::StatsOverRuns { label: None }
        );
        assert_eq!(
            classify("//x:y   Stats over 2 runs: max = 0.1s"),
            ConsoleLine::StatsOverRuns { label: Some("//x:y") }
        );
        assert_eq!(classify("  Stats over many runs: x"), ConsoleLine::Other);
    }
}
