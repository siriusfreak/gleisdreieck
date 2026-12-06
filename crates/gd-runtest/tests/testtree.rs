//! Hand-written test-tree cases (formats the recordings do not cover) and `select_tests`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

mod common;

use std::collections::BTreeMap;

use common::{render, validate};
use gd_index::Lang;
use gd_runtest::testtree::{self, TargetLookup, TestEvent, TestStreamParser, select_tests, text};

#[derive(Default)]
struct MapLookup {
    langs: BTreeMap<String, Lang>,
    xml: BTreeMap<(String, u32, u32), String>,
    calls: Vec<(String, u32, u32)>,
}

impl MapLookup {
    fn lang(mut self, label: &str, l: Lang) -> Self {
        self.langs.insert(label.into(), l);
        self
    }
    fn xml(mut self, label: &str, shard: u32, run: u32, x: &str) -> Self {
        self.xml.insert((label.into(), shard, run), x.into());
        self
    }
}

impl TargetLookup for MapLookup {
    fn lang_of(&self, label: &str) -> Option<Lang> {
        self.langs.get(label).copied()
    }
    fn test_xml(&mut self, label: &str, shard: u32, run: u32) -> Option<String> {
        self.calls.push((label.into(), shard, run));
        self.xml.get(&(label.to_string(), shard, run)).cloned()
    }
}

fn run(text: &str, l: &mut MapLookup) -> Vec<TestEvent> {
    let ev = common::parse_lines(text, l);
    validate(&ev);
    for seed in 1..4 {
        let mut fresh = MapLookup { langs: l.langs.clone(), xml: l.xml.clone(), calls: Vec::new() };
        assert_eq!(render(&common::parse_chunks(text, seed, &mut fresh)), render(&ev), "seed {seed}");
    }
    ev
}

fn block(label: &str, body: &str) -> String {
    format!("==================== Test output for {label}:\n{body}\n{}\n", "=".repeat(80))
}

#[test]
fn unittest_delayed_results_docstrings_and_errors() {
    let body = "test_a (__main__.T.test_a) ... printed\nok\ntest_b (pkg.mod.T)\nDoc line ... ERROR\ntest_c (__main__.T.test_c) ... skipped 'no db'\n\
test_d (__main__.T.test_d) ... expected failure\n\n======================================================================\n\
ERROR: test_b (pkg.mod.T)\n----------------------------------------------------------------------\nTraceback (most recent call last):\n  File \"x.py\", line 3\nValueError: boom\n\n\
----------------------------------------------------------------------\nRan 4 tests in 0.001s\n\nFAILED (errors=1)";
    let text = format!("{}//py:t   FAILED in 0.2s\n", block("//py:t", body));
    let mut l = MapLookup::default().lang("//py:t", Lang::Python);
    let ev = run(&text, &mut l);
    let r = render(&ev);
    assert!(r.contains("C test_a — PASSED"), "{r}");
    assert!(r.contains("S pkg.mod.T"), "{r}");
    assert!(r.contains("C test_b — FAILED: ValueError: boom (+1 output)"), "{r}");
    assert!(r.contains("C test_c — SKIPPED: no db"), "{r}");
    assert!(r.contains("C test_d — PASSED"), "{r}");
    assert!(r.contains("S //py:t — FAILED: FAILED in 0.2s"), "{r}");
}

#[test]
fn pytest_classes_params_and_summary_messages() {
    let body = "a/t_test.py::TestK::test_x PASSED                    [ 33%]\na/t_test.py::test_p[a b] FAILED   [ 66%]\n\
a/t_test.py::TestK::TestN::test_y XFAIL (why)  [100%]\n=================================== FAILURES ===================================\n\
______________________________ test_p[a b] ______________________________\n\n    def test_p(x):\n>       assert False\nE       assert False\n\n\
=========================== short test summary info ============================\nFAILED a/t_test.py::test_p[a b] - assert False\n";
    let text = format!("{}//py:t   FAILED in 0.2s\n", block("//py:t", body));
    let mut l = MapLookup::default().lang("//py:t", Lang::Python);
    let r = render(&run(&text, &mut l));
    assert!(r.contains("S a/t_test.py::TestK — -"), "{r}");
    assert!(r.contains("C test_x — PASSED"), "{r}");
    assert!(r.contains("S a/t_test.py::TestK::TestN"), "{r}");
    assert!(r.contains("C test_p[a b] — FAILED: assert False (+1 output)"), "{r}");
}

#[test]
fn pytest_xml_maps_to_text_suites() {
    let body = "a/t_test.py::TestK::test_x PASSED [ 50%]\na/t_test.py::test_y FAILED [100%]";
    let xml = r#"<testsuites><testsuite name="pytest"><testcase classname="a.t_test.TestK" name="test_x" file="a/t_test.py" line="3" time="0.1"/>
<testcase classname="a.t_test" name="test_y" file="a/t_test.py" line="9"><failure message="boom">trace</failure></testcase>
<testcase classname="a.t_test" name="test_z" file="a/t_test.py" line="12"><skipped message="later"/></testcase></testsuite></testsuites>"#;
    let text = format!("{}//py:t   FAILED in 0.2s\n", block("//py:t", body));
    let mut l = MapLookup::default().lang("//py:t", Lang::Python).xml("//py:t", 1, 1, xml);
    let ev = run(&text, &mut l);
    let started: Vec<&str> =
        ev.iter().filter(|e| matches!(e, TestEvent::TestStarted { .. })).map(TestEvent::id).collect();
    assert_eq!(
        started,
        ["C://py:t:a/t_test.py::TestK:test_x", "C://py:t:a/t_test.py:test_y", "C://py:t:a/t_test.py:test_z"]
    );
    let r = render(&ev);
    assert!(r.contains("C test_y — FAILED: boom"), "{r}");
    assert!(r.contains("C test_x — PASSED 100ms"), "{r}");
    assert!(r.contains("C test_z — SKIPPED"), "{r}");
    // test.xml is read once: at the footer; the summary line does not read it again.
    assert_eq!(l.calls, [("//py:t".to_string(), 1, 1)]);
}

#[test]
fn gtest_failure_list_after_summary_is_ignored() {
    let body = "[==========] Running 2 tests from 1 test suite.\n[ RUN      ] S.A\n[       OK ] S.A (1 ms)\n[ RUN      ] P/S.B/0\nx.cc:3: Failure\nboom\n\
[  FAILED  ] P/S.B/0, where GetParam() = 4 (2 ms)\n[==========] 2 tests from 1 test suite ran. (3 ms total)\n[  PASSED  ] 1 test.\n[  FAILED  ] 1 test, listed below:\n[  FAILED  ] P/S.B/0, where GetParam() = 4\n";
    let text = format!("{}//cc:t   FAILED in 0.1s\n", block("//cc:t", body));
    let mut l = MapLookup::default().lang("//cc:t", Lang::Cc);
    let ev = run(&text, &mut l);
    let r = render(&ev);
    assert!(r.contains("C A — PASSED 1ms"), "{r}");
    assert!(r.contains("C B/0 — FAILED: x.cc:3: Failure (+1 output)"), "{r}");
    assert_eq!(ev.iter().filter(|e| matches!(e, TestEvent::Failed { .. })).count(), 2, "{ev:?}");
}

#[test]
fn junit4_several_failures() {
    let body = "JUnit4 Test Runner\n..E.E\nTime: 0.01\nThere were 2 failures:\n1) a(com.x.T)\njava.lang.AssertionError: expected: <1> but was: <2>\n\tat com.x.T.a(T.java:3)\n\
2) b[0](com.x.T$Inner)\njava.lang.IllegalStateException\n\nFAILURES!!!\nTests run: 5,  Failures: 2\n";
    let text = format!("{}//j:t   FAILED in 0.1s\n", block("//j:t", body));
    let mut l = MapLookup::default().lang("//j:t", Lang::Java);
    let ev = run(&text, &mut l);
    let r = render(&ev);
    assert!(
        r.contains("C a — FAILED: java.lang.AssertionError: expected: <1> but was: <2> [expected \"1\", actual \"2\"]"),
        "{r}"
    );
    assert!(r.contains("S com.x.T$Inner"), "{r}");
    assert!(r.contains("C b[0] — FAILED: java.lang.IllegalStateException"), "{r}");
}

#[test]
fn errors_mode_probes_shards_through_test_xml() {
    // `--test_output=errors`, passing sharded gtest: no block, only the summary and the stats line.
    let x1 = r#"<testsuites><testsuite name="S"><testcase name="A" classname="S" file="c/t.cc" line="4"/></testsuite></testsuites>"#;
    let x2 = r#"<testsuites><testsuite name="S"><testcase name="B" classname="S"/></testsuite></testsuites>"#;
    let text = "//c:t   PASSED in 0.1s\n  Stats over 2 runs: max = 0.1s, min = 0.1s, avg = 0.1s, dev = 0.0s\n";
    let mut l = MapLookup::default().lang("//c:t", Lang::Cc).xml("//c:t", 1, 1, x1).xml("//c:t", 2, 1, x2);
    let ev = run(text, &mut l);
    let r = render(&ev);
    assert!(r.contains("C A — PASSED") && r.contains("C B — PASSED"), "{r}");
    // 2 runs = 2 shards × 1 run: no run probe.
    assert_eq!(l.calls, [("//c:t".to_string(), 1, 1), ("//c:t".to_string(), 2, 1)]);
    // runs_per_test without shards: shard 2 misses, runs are probed.
    let text = "//c:t   PASSED in 0.1s\n  Stats over 3 runs: max = 0.1s\n";
    let mut l = MapLookup::default()
        .lang("//c:t", Lang::Cc)
        .xml("//c:t", 1, 1, x1)
        .xml("//c:t", 1, 2, x2)
        .xml("//c:t", 1, 3, x2);
    let _ = run(text, &mut l);
    assert_eq!(
        l.calls,
        [
            ("//c:t".to_string(), 1, 1),
            ("//c:t".to_string(), 2, 1),
            ("//c:t".to_string(), 1, 2),
            ("//c:t".to_string(), 1, 3)
        ]
    );
}

#[test]
fn statuses_are_not_repeated_and_unknown_ids_are_dropped() {
    let body = "[ RUN      ] S.A\n[       OK ] S.A (1 ms)\n[ RUN      ] S.A\n[       OK ] S.A (1 ms)";
    let text = format!("{}{}//c:t   PASSED in 0.1s\n", block("//c:t", body), block("//c:t", body));
    let mut l = MapLookup::default().lang("//c:t", Lang::Cc);
    let ev = run(&text, &mut l);
    assert_eq!(ev.iter().filter(|e| matches!(e, TestEvent::Passed { id, .. } if id.starts_with("C:"))).count(), 1);
    assert!(ev.iter().any(|e| matches!(e, TestEvent::Output { text, .. } if text == "attempt 2")));
}

#[test]
fn locations_from_lookup_and_xml_hints() {
    struct Loc;
    impl TargetLookup for Loc {
        fn lang_of(&self, _: &str) -> Option<Lang> {
            Some(Lang::Cc)
        }
        fn test_xml(&mut self, _: &str, _: u32, _: u32) -> Option<String> {
            Some(r#"<testsuites><testsuite name="S"><testcase name="A" classname="S" file="c/t.cc" line="4"/></testsuite></testsuites>"#.into())
        }
        fn location(
            &mut self,
            label: &str,
            suite: Option<&str>,
            case: Option<&str>,
            hint: Option<(&str, u32)>,
        ) -> Option<(String, u32)> {
            Some((format!("{label}|{suite:?}|{case:?}|{hint:?}"), 0))
        }
    }
    let mut p = TestStreamParser::new();
    let ev = p.feed("//c:t   PASSED in 0.1s\n", &mut Loc);
    let locs: Vec<String> = ev
        .iter()
        .filter_map(|e| match e {
            TestEvent::SuiteStarted { location, .. } | TestEvent::TestStarted { location, .. } => {
                location.clone().map(|l| l.0)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        locs,
        ["//c:t|None|None|None", "//c:t|Some(\"S\")|None|None", "//c:t|Some(\"S\")|Some(\"A\")|Some((\"c/t.cc\", 4))"]
    );
}

#[test]
fn open_block_at_end_and_long_partial_lines() {
    let mut l = MapLookup::default().lang("//g:t", Lang::Go);
    let mut p = TestStreamParser::new();
    let mut ev =
        p.feed("==================== Test output for //g:t:\n--- FAIL: TestX (0.00s)\n    x_test.go:3: no", &mut l);
    ev.extend(p.finish(&mut l));
    validate(&ev);
    assert!(render(&ev).contains("C TestX — FAILED: x_test.go:3: no"), "{}", render(&ev));
    // A line longer than the partial-line cap is processed, not buffered forever.
    let mut p = TestStreamParser::new();
    let long = "x".repeat((1 << 20) + 10);
    assert!(p.feed(&long, &mut l).is_empty());
    assert!(p.finish(&mut l).is_empty());
}

#[test]
fn text_parser_trait_objects() {
    let mut p = text::parser_for(Lang::Go);
    assert!(p.feed_line("//g:t", "=== RUN   TestA").is_empty());
    assert!(p.feed_line("//g:t", "--- PASS: TestA (0.01s)").is_empty());
    let ev = p.finish("//g:t");
    assert_eq!(
        ev,
        [
            TestEvent::TestStarted {
                id: "C://g:t::TestA".into(),
                parent: Some("T://g:t".into()),
                name: "TestA".into(),
                location: None
            },
            TestEvent::Passed { id: "C://g:t::TestA".into(), duration_ms: Some(10) },
        ]
    );
    // Unknown language: the format is sniffed.
    let mut p = text::parser_for(Lang::Other);
    let ev = p.feed_line("//x:t", "[ RUN      ] S.A");
    assert_eq!(ev.len(), 2);
    assert_eq!(testtree::case_id("//x:t", "S", "A"), "C://x:t:S:A");
    assert_eq!(testtree::suite_id("//x:t", "S"), "S://x:t:S");
    assert_eq!(testtree::target_id("//x:t"), "T://x:t");
}

// ------------------------------------------------------------------------------------------------ select_tests

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_string()).collect()
}

fn lang_of(label: &str) -> Option<Lang> {
    match label.split(':').next().unwrap_or("") {
        "//java" | "//java2" => Some(Lang::Java),
        "//kt" => Some(Lang::Kotlin),
        "//go" => Some(Lang::Go),
        "//py" | "//py2" => Some(Lang::Python),
        "//cc" => Some(Lang::Cc),
        _ => None,
    }
}

fn base(label: &str) -> Vec<String> {
    s(&[
        "test",
        label,
        "--build_event_json_file=/d/b.json",
        "--test_output=all",
        "--curses=no",
        "--color=yes",
        "--config",
        "ci",
        "--test_filter=old",
    ])
}

#[test]
fn select_tests_jvm() {
    let paths = vec![s(&["//java:t", "com.x.FooTest", "testBar"]), s(&["//java:t", "com.x.Outer$Inner"])];
    let a = select_tests(&base("//java:t"), &paths, &lang_of).unwrap_or_default();
    assert_eq!(
        a,
        s(&[
            "test",
            "//java:t",
            "--build_event_json_file=/d/b.json",
            "--test_output=all",
            "--curses=no",
            "--color=yes",
            "--config",
            "ci",
            "--test_filter=com.x.FooTest.testBar$|com.x.Outer.Inner"
        ])
    );
    // Java + Kotlin targets share the filter syntax.
    let paths = vec![s(&["//java:t", "a.A", "x"]), s(&["//kt:t", "b.B", "fails on purpose"])];
    let a = select_tests(&base("//java:t"), &paths, &lang_of).unwrap_or_default();
    assert_eq!(a.get(..3), Some(&s(&["test", "//java:t", "//kt:t"])[..]));
    assert_eq!(a.last().map(String::as_str), Some("--test_filter=a.A.x$|b.B.fails on purpose$"));
}

#[test]
fn select_tests_go() {
    let paths = vec![s(&["//go:t", "TestA", "sub"])];
    let a = select_tests(&base("//go:t"), &paths, &lang_of).unwrap_or_default();
    assert_eq!(a.get(a.len() - 2..), Some(&s(&["--test_filter=^TestA$/^sub$", "--test_env=GO_TEST_WRAP_TESTV=1"])[..]));
    let paths = vec![s(&["//go:t", "TestA", "sub"]), s(&["//go:t", "TestB"])];
    let a = select_tests(&base("//go:t"), &paths, &lang_of).unwrap_or_default();
    assert!(a.contains(&"--test_filter=^TestA$|^TestB$".to_string()), "{a:?}");
}

#[test]
fn select_tests_python() {
    let paths = vec![s(&["//py:t", "a/t_test.py::TestK", "test_x"]), s(&["//py:t", "a/t_test.py", "test_y[1]"])];
    let a = select_tests(&base("//py:t"), &paths, &lang_of).unwrap_or_default();
    assert!(!a.iter().any(|x| x.starts_with("--test_filter")), "{a:?}");
    assert_eq!(
        a.iter().filter(|x| x.starts_with("--test_arg=")).cloned().collect::<Vec<_>>(),
        s(&["--test_arg=a/t_test.py::TestK::test_x", "--test_arg=a/t_test.py::test_y[1]"])
    );
    assert!(a.iter().any(|x| x.starts_with("--test_env=PYTEST_ADDOPTS=")));
    let unittest = vec![s(&["//py:t", "CalcTest", "test_add"])];
    let a = select_tests(&base("//py:t"), &unittest, &lang_of).unwrap_or_default();
    assert!(a.contains(&"--test_arg=CalcTest.test_add".to_string()), "{a:?}");
    // Two Python targets with test arguments cannot share them.
    let two = vec![s(&["//py:t", "CalcTest", "test_add"]), s(&["//py2:t", "CalcTest", "test_add"])];
    assert_eq!(select_tests(&base("//py:t"), &two, &lang_of), None);
}

#[test]
fn select_tests_gtest_and_limits() {
    let paths = vec![
        s(&["//cc:t", "Vals/AddParam", "Positive/0"]),
        s(&["//cc:t", "Add", "Small"]),
        s(&["//cc:t", "TypedAdd/1"]),
    ];
    let a = select_tests(&base("//cc:t"), &paths, &lang_of).unwrap_or_default();
    assert_eq!(a.last().map(String::as_str), Some("--test_filter=Vals/AddParam.Positive/0:Add.Small:TypedAdd/1.*"));
    // Whole targets: no filter at all, any language.
    let whole = vec![s(&["//cc:t"]), s(&["//sh:t"])];
    let a = select_tests(&base("//cc:t"), &whole, &lang_of).unwrap_or_default();
    assert_eq!(a.get(..3), Some(&s(&["test", "//cc:t", "//sh:t"])[..]));
    assert!(!a.iter().any(|x| x.starts_with("--test_filter")));
    // Inexpressible selections.
    assert_eq!(
        select_tests(&base("//cc:t"), &[s(&["//cc:t", "A", "b"]), s(&["//java:t", "a.A", "b"])], &lang_of),
        None
    );
    assert_eq!(select_tests(&base("//cc:t"), &[s(&["//cc:t", "A", "b"]), s(&["//cc:u"])], &lang_of), None);
    assert_eq!(select_tests(&base("//sh:t"), &[s(&["//sh:t", "case"])], &lang_of), None);
    assert_eq!(select_tests(&base("//cc:t"), &[s(&["Run cancelled"])], &lang_of), None);
    assert_eq!(select_tests(&base("//cc:t"), &[], &lang_of), None);
    assert_eq!(
        select_tests(&base("//go:t"), &[s(&["//go:t", "TestA", "x"]), s(&["//go:u", "TestB"])], &lang_of),
        None,
        "Go subtest levels cannot be shared"
    );
    // Labels after `--` in the base (negative patterns) are dropped; coverage stays coverage.
    let b = s(&["coverage", "--color=yes", "--", "//a/...", "-//a/x"]);
    assert_eq!(
        select_tests(&b, &[s(&["//cc:t", "A", "b"])], &lang_of),
        Some(s(&["coverage", "//cc:t", "--color=yes", "--test_filter=A.b"]))
    );
}

/// Summary lines of many targets arrive in one chunk (`--test_output=errors|summary`, debug): each would read a
/// test.xml of up to 1 MiB. One call reads only up to its budget; the rest follows in later calls (§3.2: 500 ms hard
/// limit, ≤ 4 MiB of events per call).
#[test]
fn summary_xml_reads_are_spread_over_calls() {
    let mut xml = String::from("<testsuites><testsuite name=\"com.x.T\">");
    for i in 0..3000 {
        xml.push_str(&format!("<testcase name=\"case{i}\" classname=\"com.x.T\" time=\"0.001\"/>"));
    }
    xml.push_str("</testsuite></testsuites>");
    let mut l = MapLookup::default();
    let mut summary = String::new();
    for t in 0..12 {
        let label = format!("//java:t{t}");
        l = l.lang(&label, Lang::Java).xml(&label, 1, 1, &xml);
        summary.push_str(&format!("{label}    PASSED in 0.4s\n"));
    }
    let mut p = TestStreamParser::new();
    let first = p.feed(&summary, &mut l);
    let reads_first = l.calls.len();
    assert!(reads_first < 12, "one call read {reads_first} test.xml files");
    // Every target status is sent at once, the cases follow.
    assert_eq!(first.iter().filter(|e| matches!(e, TestEvent::Passed { id, .. } if id.starts_with("T:"))).count(), 12);
    let mut all = first;
    let mut calls = 1;
    while l.calls.len() < 12 && calls < 50 {
        let ev = p.feed("INFO: Build completed successfully\n", &mut l);
        let bytes: usize = ev.iter().map(|e| format!("{e:?}").len()).sum();
        assert!(bytes < 4 << 20, "{bytes} bytes in one call");
        all.extend(ev);
        calls += 1;
    }
    all.extend(p.finish(&mut l));
    validate(&all);
    assert_eq!(l.calls.len(), 12);
    let cases = all.iter().filter(|e| matches!(e, TestEvent::TestStarted { .. })).count();
    assert_eq!(cases, 12 * 3000);
}

/// A postponed generic test.xml (sh/unittest) still adds its message to the failed target.
#[test]
fn postponed_generic_xml_amends_the_failure() {
    let big = format!(
        "<testsuites><testsuite name=\"com.x.T\">{}</testsuite></testsuites>",
        (0..9000).map(|i| format!("<testcase name=\"c{i}\" classname=\"com.x.T\"/>")).collect::<String>()
    );
    let generic = "<testsuites><testsuite name=\"sh/t\"><testcase name=\"sh/t\"><error message=\"exited with error code 1\"></error></testcase></testsuite></testsuites>";
    let mut l =
        MapLookup::default().lang("//java:big", Lang::Java).xml("//java:big", 1, 1, &big).xml("//sh:t", 1, 1, generic);
    let mut p = TestStreamParser::new();
    let mut ev = p.feed("//java:big   PASSED in 1s\n//sh:t   FAILED in 0.1s\n", &mut l);
    assert_eq!(l.calls.len(), 1, "the second read waits");
    ev.extend(p.feed("INFO: done\n", &mut l));
    validate(&ev);
    let last = ev.iter().rev().find(|e| e.id() == "T://sh:t").unwrap();
    assert!(
        matches!(last, TestEvent::Failed { message, .. } if message.contains("exited with error code 1")),
        "{last:?}"
    );
}

/// A target that did not run in this invocation has no test.xml of its own: the lookup's `bazel-testlogs` fallback
/// would hand back the previous run's file, whose cases must not appear as this run's results.
#[test]
fn targets_that_did_not_run_read_no_test_xml() {
    let old = r#"<testsuites><testsuite name="com.x.FooTest"><testcase name="testA" classname="com.x.FooTest" time="0.1"/></testsuite></testsuites>"#;
    for (line, failed) in [
        ("//x:foo_test   FAILED TO BUILD", true),
        ("//x:foo_test   NO STATUS", false),
        ("//x:foo_test   SKIPPED", false),
    ] {
        let mut l = MapLookup::default().lang("//x:foo_test", Lang::Java).xml("//x:foo_test", 1, 1, old);
        let ev = run(&format!("{line}\n"), &mut l);
        assert!(l.calls.is_empty(), "{line}: read {:?}", l.calls);
        assert!(!ev.iter().any(|e| e.id().starts_with("S:") || e.id().starts_with("C:")), "{line}: {ev:?}");
        let last = ev.iter().rev().find(|e| e.id() == "T://x:foo_test");
        if failed {
            assert!(matches!(last, Some(TestEvent::Failed { .. })), "{line}: {last:?}");
        } else {
            assert!(matches!(last, Some(TestEvent::Skipped { .. })), "{line}: {last:?}");
        }
    }
    // A target that ran still reads its test.xml at the summary (`--test_output=errors|summary`).
    let mut l = MapLookup::default().lang("//x:foo_test", Lang::Java).xml("//x:foo_test", 1, 1, old);
    let ev = run("//x:foo_test   PASSED in 0.4s\n", &mut l);
    assert!(render(&ev).contains("testA"), "{}", render(&ev));
}

/// Run Anything keeps the user's argv: target patterns after a flag are still the base's labels, not flags.
#[test]
fn select_tests_drops_base_labels_wherever_they_stand() {
    let b = s(&["test", "--config=ci", "//a:b", "//c:d", "--test_output=all", "-//c:legacy", "rel/pkg:t", "x/..."]);
    let a = select_tests(&b, &[s(&["//java:t", "com.x.A", "t"])], &lang_of);
    assert_eq!(a, Some(s(&["test", "//java:t", "--config=ci", "--test_output=all", "--test_filter=com.x.A.t$"])));
    // Values of `--name value` flags stay, also label values of label-valued flags; boolean flags take none.
    let b = s(&[
        "test",
        "--config",
        "ci",
        "-c",
        "opt",
        "--platforms",
        "//plat:linux",
        "--keep_going",
        "//a:b",
        "--nocache_test_results",
        "//c:d",
        "--test_filter",
        "old",
    ]);
    let a = select_tests(&b, &[s(&["//java:t", "com.x.A", "t"])], &lang_of);
    assert_eq!(
        a,
        Some(s(&[
            "test",
            "//java:t",
            "--config",
            "ci",
            "-c",
            "opt",
            "--platforms",
            "//plat:linux",
            "--keep_going",
            "--nocache_test_results",
            "--test_filter=com.x.A.t$"
        ]))
    );
}

/// Rerunning a whole Python target drops the pytest selection of the run it reruns (an ad-hoc gutter run).
#[test]
fn select_tests_whole_python_target_drops_old_pytest_selection() {
    let b = s(&[
        "test",
        "//py:t",
        "--test_arg=py/t_test.py::TestK::test_x",
        "--test_arg=py/u_test.py",
        "--test_arg=--verbose",
        "--test_env=PYTEST_ADDOPTS=--junitxml=${XML_OUTPUT_FILE} -o junit_family=xunit1",
    ]);
    let a = select_tests(&b, &[s(&["//py:t"])], &lang_of).unwrap_or_default();
    assert_eq!(a.iter().filter(|x| x.starts_with("--test_arg=")).collect::<Vec<_>>(), ["--test_arg=--verbose"]);
    // Other languages keep their test arguments.
    let b = s(&["test", "//cc:t", "--test_arg=py/x.py"]);
    let a = select_tests(&b, &[s(&["//cc:t"])], &lang_of).unwrap_or_default();
    assert!(a.contains(&"--test_arg=py/x.py".to_string()), "{a:?}");
}
