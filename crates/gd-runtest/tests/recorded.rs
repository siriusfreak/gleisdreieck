//! The test tree on the recorded Bazel 8.2.0 transcripts (WP12a, copied under `tests/data/recorded/`): valid trees
//! (parents first, unique ids), correct statuses, the U-15 caveats of §4.4.4, and equal results for whole-line,
//! random-chunk and stream-separated feeding.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

mod common;

use std::path::Path;

use common::{FixtureLookup, data_dir, parse_chunks, parse_lines, render, validate};
use gd_runtest::testtree::TestEvent;

const VARIANTS: &[(&str, &str)] = &[
    ("ws-minimal", "custom"),
    ("ws-minimal", "custom-all"),
    ("ws-minimal", "custom-cached"),
    ("ws-minimal", "custom-failed-to-build"),
    ("ws-minimal", "custom-flaky"),
    ("ws-minimal", "custom-sharded"),
    ("ws-minimal", "custom-skipped"),
    ("ws-minimal", "custom-timeout"),
    ("ws-multilang", "cpp"),
    ("ws-multilang", "cpp-failed-to-build"),
    ("ws-multilang", "cpp-sharded"),
    ("ws-multilang", "go"),
    ("ws-multilang", "go-testv"),
    ("ws-multilang", "java"),
    ("ws-multilang", "kotlin"),
    ("ws-multilang", "python"),
];

fn console(ws: &str, variant: &str) -> String {
    let p = data_dir().join(ws).join("test-output").join(format!("{variant}.txt"));
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn lookup(ws: &str, variant: &str, grant: bool) -> FixtureLookup {
    FixtureLookup::new(data_dir().join(ws).join("testlogs").join(variant), grant)
}

fn tree(ws: &str, variant: &str, grant: bool) -> (Vec<TestEvent>, String) {
    let ev = parse_lines(&console(ws, variant), &mut lookup(ws, variant, grant));
    validate(&ev);
    let r = render(&ev);
    (ev, r)
}

#[test]
fn recorded_trees_golden() {
    for (ws, variant) in VARIANTS {
        for grant in [true, false] {
            let (_, r) = tree(ws, variant, grant);
            let suffix = if grant { "" } else { "-nogrant" };
            gd_core::golden::assert_golden(&format!("tests/golden/tree/{ws}-{variant}{suffix}.txt"), &r);
        }
    }
}

#[test]
fn chunking_does_not_change_the_tree() {
    for (ws, variant) in VARIANTS {
        let text = console(ws, variant);
        let whole = render(&parse_lines(&text, &mut lookup(ws, variant, true)));
        for seed in 1..=5 {
            let ev = parse_chunks(&text, seed, &mut lookup(ws, variant, true));
            validate(&ev);
            assert_eq!(render(&ev), whole, "{ws}/{variant} seed {seed}");
        }
        // One call with everything.
        let mut p = gd_runtest::testtree::TestStreamParser::new();
        let mut l = lookup(ws, variant, true);
        let mut ev = p.feed(&text, &mut l);
        ev.extend(p.finish(&mut l));
        assert_eq!(render(&ev), whole, "{ws}/{variant} single chunk");
    }
}

/// The transcripts deliver stderr and stdout as separate streams; the host merges them line by line in arrival
/// order. Feeding each chunk's stderr before its stdout must give the same tree as the merged console file.
#[test]
fn stream_separated_transcripts() {
    for ws in ["ws-minimal", "ws-multilang"] {
        let dir = data_dir().join(ws).join("transcripts");
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        files.sort();
        assert!(!files.is_empty());
        for f in files {
            let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            let bep = json["argv"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|a| a.as_str())
                .find_map(|a| a.strip_prefix("--build_event_json_file=$DATA/bep-test-"))
                .and_then(|a| a.strip_suffix(".json"))
                .unwrap()
                .to_string();
            let mut l = lookup(ws, &bep, true);
            let mut p = gd_runtest::testtree::TestStreamParser::new();
            let mut ev = Vec::new();
            for c in json["chunks"].as_array().unwrap() {
                for stream in ["stderr", "stdout"] {
                    if let Some(t) = c[stream].as_str() {
                        ev.extend(p.feed(t, &mut l));
                    }
                }
            }
            ev.extend(p.finish(&mut l));
            validate(&ev);
            let merged = render(&parse_lines(&console(ws, &bep), &mut lookup(ws, &bep, true)));
            assert_eq!(render(&ev), merged, "{}", f.display());
        }
    }
}

fn status_of(ev: &[TestEvent], id: &str) -> String {
    let mut s = String::from("-");
    for e in ev {
        match e {
            TestEvent::Passed { id: i, .. } if i == id => s = "PASSED".into(),
            TestEvent::Failed { id: i, message, .. } if i == id => s = format!("FAILED {message}"),
            TestEvent::Skipped { id: i, reason } if i == id => {
                s = format!("SKIPPED {}", reason.clone().unwrap_or_default())
            }
            _ => {}
        }
    }
    s
}

fn started_names(ev: &[TestEvent]) -> Vec<String> {
    ev.iter()
        .filter_map(|e| match e {
            TestEvent::TestStarted { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn target_statuses_from_summary_lines() {
    let cases: &[(&str, &str, &str, &str)] = &[
        ("ws-minimal", "custom", "//tests:pass_test", "PASSED"),
        ("ws-minimal", "custom", "//tests:fail_test", "FAILED FAILED in 0.1s\nexited with error code 1"),
        ("ws-minimal", "custom-timeout", "//tests:timeout_test", "FAILED TIMEOUT in 2.1s\nexited with error code 142"),
        ("ws-minimal", "custom-skipped", "//tests:skipped_test", "SKIPPED SKIPPED"),
        ("ws-minimal", "custom-flaky", "//tests:flaky_test", "PASSED"),
        ("ws-minimal", "custom-cached", "//tests:pass_test", "PASSED"),
        ("ws-minimal", "custom-sharded", "//tests:sharded_test", "PASSED"),
        ("ws-multilang", "cpp-failed-to-build", "//broken:cpp_test", "FAILED FAILED TO BUILD"),
        ("ws-multilang", "java", "//java:failing_test", "FAILED FAILED in 0.3s"),
    ];
    for (ws, variant, label, want) in cases {
        let (ev, _) = tree(ws, variant, true);
        assert_eq!(status_of(&ev, &format!("T:{label}")), *want, "{ws}/{variant} {label}");
    }
    let (ev, _) = tree("ws-minimal", "custom-failed-to-build", true);
    let roots: Vec<String> = ev
        .iter()
        .filter_map(|e| match e {
            TestEvent::SuiteStarted { id, parent: None, .. } => Some(status_of(&ev, id)),
            _ => None,
        })
        .collect();
    assert!(roots.iter().any(|s| s.starts_with("FAILED") || s.starts_with("SKIPPED NO STATUS")), "{roots:?}");
}

/// U-15 Java: the console has only dots and failures; passing cases come from test.xml alone.
#[test]
fn java_cases_only_from_xml() {
    let (with, _) = tree("ws-multilang", "java", true);
    let mut names = started_names(&with);
    names.sort();
    assert_eq!(names, ["addsNumbers", "fails", "joinsParts", "passes"]);
    let fails = "C://java:failing_test:com.example.multilang.FailingTest:fails";
    assert!(status_of(&with, fails).starts_with("FAILED deliberate failure expected:<5> but was:<4>"));
    let (without, _) = tree("ws-multilang", "java", false);
    assert_eq!(started_names(&without), ["fails"]);
    assert!(status_of(&without, fails).starts_with("FAILED java.lang.AssertionError: deliberate failure"));
    // Kotlin backtick names reach the tree verbatim.
    let (kt, _) = tree("ws-multilang", "kotlin", true);
    assert!(started_names(&kt).contains(&"fails on purpose".to_string()));
}

/// U-15 Python: Bazel's generic one-testcase XML never replaces text-derived unittest cases.
#[test]
fn generic_xml_never_replaces_text_cases() {
    for grant in [true, false] {
        let (ev, _) = tree("ws-multilang", "python", grant);
        let names = started_names(&ev);
        for n in ["test_add", "test_add_negative", "test_fails", "test_passes", "test_add_param[1-1-2]", "test_skipped"]
        {
            assert!(names.contains(&n.to_string()), "{n} missing ({grant}): {names:?}");
        }
        assert!(!names.iter().any(|n| n.contains("python/")), "generic case added: {names:?}");
    }
    // sh tests: the generic XML adds no case either.
    let (ev, _) = tree("ws-minimal", "custom", true);
    assert!(started_names(&ev).is_empty());
}

/// Flaky attempts repeat an identical header: blocks are counted to number attempts.
#[test]
fn flaky_attempts_are_numbered() {
    let (ev, _) = tree("ws-minimal", "custom-flaky", true);
    let outputs: Vec<&str> = ev
        .iter()
        .filter_map(|e| match e {
            TestEvent::Output { id, text } if id == "T://tests:flaky_test" => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(outputs.contains(&"attempt 2"), "{outputs:?}");
    assert!(outputs.iter().any(|o| o.starts_with("FLAKY")), "{outputs:?}");
}

/// Sharded runs: every shard's cases end up in one suite; the test.xml of each (shard, run) is read once.
#[test]
fn sharded_targets() {
    let mut l = lookup("ws-multilang", "cpp-sharded", true);
    let ev = parse_lines(&console("ws-multilang", "cpp-sharded"), &mut l);
    validate(&ev);
    let mut names = started_names(&ev);
    names.sort();
    assert_eq!(names, ["AddsBase", "Large", "Positive/0", "Positive/1", "Small", "Zero", "Zero"]);
    let mut calls = l.calls.clone();
    calls.sort();
    calls.dedup();
    assert_eq!(calls.len(), l.calls.len(), "test.xml read twice: {:?}", l.calls);
    assert_eq!(calls, [("//cpp:test".to_string(), 1, 1), ("//cpp:test".to_string(), 2, 1)]);

    let mut l = lookup("ws-minimal", "custom-sharded", true);
    let ev = parse_lines(&console("ws-minimal", "custom-sharded"), &mut l);
    validate(&ev);
    let mut calls = l.calls.clone();
    calls.sort();
    assert_eq!(calls.iter().map(|(_, s, r)| (*s, *r)).collect::<Vec<_>>(), [(1, 1), (1, 2), (2, 1), (2, 2)]);
}

/// Go with `GO_TEST_WRAP_TESTV=1`: passing cases visible in text; subtests below their test's suite.
#[test]
fn go_subtests() {
    let (ev, r) = tree("ws-multilang", "go-testv", false);
    assert!(r.contains("S TestFailing — FAILED"), "{r}");
    assert_eq!(
        status_of(&ev, "C://go:failing_test:TestFailing:big_one"),
        "FAILED failing_test.go:9: deliberate failure"
    );
    assert_eq!(status_of(&ev, "C://go:failing_test:TestFailing:small"), "PASSED");
    assert_eq!(status_of(&ev, "C://go:failing_test::TestPassing"), "PASSED");
    assert_eq!(status_of(&ev, "C://go:test::TestOther"), "PASSED");
    // Without -test.v only failures are printed (parent before subtests); same ids.
    let (ev, _) = tree("ws-multilang", "go", false);
    let ids: Vec<&str> = ev.iter().filter(|e| matches!(e, TestEvent::TestStarted { .. })).map(TestEvent::id).collect();
    assert!(ids.iter().all(|i| !i.ends_with(":TestFailing") && !i.ends_with(":TestAdd")), "{ids:?}");
}

/// Every transcript under `fixtures/recorded/` (all versions) gives a valid tree with targets for all summaries.
#[test]
fn sweep_fixture_tree_when_present() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/recorded");
    let Ok(versions) = std::fs::read_dir(&root) else {
        eprintln!("no fixtures under {}", root.display());
        return;
    };
    let mut n = 0;
    for v in versions.flatten() {
        let Ok(wss) = std::fs::read_dir(v.path()) else { continue };
        for ws in wss.flatten() {
            let Ok(outs) = std::fs::read_dir(ws.path().join("test-output")) else { continue };
            for o in outs.flatten() {
                let variant = o.path().file_stem().unwrap().to_string_lossy().to_string();
                let text = std::fs::read_to_string(o.path()).unwrap();
                let mut l = FixtureLookup::new(ws.path().join("testlogs").join(&variant), true);
                let ev = parse_lines(&text, &mut l);
                validate(&ev);
                let summaries = text
                    .lines()
                    .map(gd_core::strip_ansi)
                    .filter(|l| matches!(gd_bep::console::classify(l), gd_bep::console::ConsoleLine::Summary { .. }))
                    .count();
                let roots = ev.iter().filter(|e| matches!(e, TestEvent::SuiteStarted { parent: None, .. })).count();
                assert!(roots >= summaries, "{}: {roots} roots < {summaries} summaries", o.path().display());
                n += 1;
            }
        }
    }
    eprintln!("swept {n} recorded test outputs");
}

/// Robustness: mutated transcripts never panic and keep the tree valid.
#[test]
fn mutated_transcripts_keep_valid_trees() {
    for (i, (ws, variant)) in VARIANTS.iter().enumerate() {
        let text = console(ws, variant);
        for m in gd_core::testutil::mutate(&text, i as u64 + 7, 40) {
            let ev = parse_lines(&m, &mut lookup(ws, variant, true));
            validate(&ev);
        }
    }
}
