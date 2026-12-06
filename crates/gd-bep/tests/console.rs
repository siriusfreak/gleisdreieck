//! Console transcripts recorded with Bazel 8.2.0 (`tests/data/console/*.txt`): test-output blocks with shard/run
//! variants, flaky attempts, summaries incl. FAILED TO BUILD; build stderr through the stream diagnostics parser.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_bep::TestStatus;
use gd_bep::console::{ConsoleLine, classify};
use gd_bep::diagnostics::StreamParser;
use gd_bep::progress;

fn transcript(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/data/console/{name}.txt", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn classified(name: &str) -> String {
    let text = transcript(name);
    let mut out = String::new();
    for line in text.lines() {
        let line = gd_core::strip_ansi(line);
        match classify(&line) {
            ConsoleLine::Other => {}
            c => out.push_str(&format!("{c:?}\n")),
        }
    }
    out
}

#[test]
fn transcripts_golden() {
    for name in ["test", "test-all", "test-ftb", "java-test", "langs-test"] {
        gd_core::golden::assert_golden(&format!("tests/golden/console/{name}.txt"), &classified(name));
    }
}

#[test]
fn sharded_runs_and_flaky_headers() {
    let text = transcript("test-all");
    let mut headers = Vec::new();
    let mut footers = 0;
    let mut summaries = Vec::new();
    let mut stats = 0;
    for line in text.lines() {
        match classify(line) {
            ConsoleLine::TestOutputHeader { label, shard, run } => headers.push((label.to_string(), shard, run)),
            ConsoleLine::TestOutputFooter => footers += 1,
            ConsoleLine::Summary { label, status, cached, seconds, failed_of } => {
                summaries.push((label.to_string(), status, cached, seconds.is_some(), failed_of))
            }
            ConsoleLine::StatsOverRuns { label: None } => stats += 1,
            _ => {}
        }
    }
    assert_eq!(headers.len(), footers);
    for (s, r) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
        assert!(headers.contains(&("//tests:sharded_test".into(), Some((s, 2)), Some((r, 2)))), "shard {s} run {r}");
    }
    // Flaky attempts repeat an identical header (no attempt marker): run 1 of 2 had three attempts.
    let flaky_run1 = headers.iter().filter(|h| h.0 == "//tests:flaky_test" && h.2 == Some((1, 2))).count();
    assert_eq!(flaky_run1, 3);
    assert_eq!(
        summaries,
        vec![
            ("//tests:pass_test".into(), TestStatus::Passed, false, true, None),
            ("//tests:fail_test".into(), TestStatus::Failed, false, true, Some((2, 2))),
            ("//tests:sharded_test".into(), TestStatus::Passed, false, true, None),
            ("//tests:flaky_test".into(), TestStatus::Flaky, false, true, Some((2, 4))),
        ]
    );
    assert_eq!(stats, 4);
}

#[test]
fn failed_to_build_and_cached() {
    let s: Vec<String> = transcript("test-ftb")
        .lines()
        .filter_map(|l| match classify(l) {
            ConsoleLine::Summary { label, status, cached, .. } => Some(format!("{label} {status:?} {cached}")),
            _ => None,
        })
        .collect();
    assert_eq!(s, vec!["//broken:needs_broken_test FailedToBuild false", "//tests:pass_test Passed false"]);
    let s: Vec<String> = transcript("test")
        .lines()
        .filter_map(|l| match classify(l) {
            ConsoleLine::Summary { label, status, cached, .. } if cached => Some(format!("{label} {status:?}")),
            _ => None,
        })
        .collect();
    assert!(s.is_empty() || s.iter().all(|l| l.ends_with("Passed")));
}

#[test]
fn progress_phases_in_recorded_build() {
    let text = transcript("build-fail");
    let phases: Vec<&str> = text.lines().filter_map(progress::phase).collect();
    assert!(phases.contains(&"Loading"));
    assert!(phases.contains(&"Analyzing"));
    assert!(phases.contains(&"Building"));
}

fn stream(name: &str, ws: &str) -> String {
    let text = transcript(name);
    let mut p = StreamParser::new(ws, "/OB/execroot/_main");
    let mut diags = Vec::new();
    // Feed in uneven chunks, as polled.
    let mut rng = gd_core::testutil::Lcg::new(7);
    let mut i = 0;
    while i < text.len() {
        let mut end = (i + 1 + rng.below(300)).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        diags.extend(p.feed(text.get(i..end).unwrap()));
        i = end;
    }
    diags.extend(p.finish());
    serde_json::to_string_pretty(&diags).unwrap() + "\n"
}

#[test]
fn stream_parser_on_recorded_build_stderr() {
    for name in ["build-fail", "java-compile", "langs-compile"] {
        gd_core::golden::assert_golden(&format!("tests/golden/stream/{name}.json"), &stream(name, "/WS"));
    }
    let java: Vec<gd_bep::diagnostics::BuildDiag> = serde_json::from_str(&stream("java-compile", "/WS")).unwrap();
    let tuples: Vec<(&str, u32, Option<u32>)> = java.iter().map(|d| (d.path.as_str(), d.line, d.column)).collect();
    assert_eq!(
        tuples,
        vec![
            ("/WS/BUILD.bazel", 2, Some(13)),
            ("/WS/src/main/java/com/example/Calc.java", 12, Some(85)),
            ("/WS/src/main/java/com/example/Calc.java", 5, Some(18)),
            ("/WS/src/main/java/com/example/Calc.java", 6, Some(12)),
        ]
    );
}
