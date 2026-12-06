//! JUnit XML samples: Bazel JUnit4 runner, rules_go (with `GO_TEST_WRAP_TESTV=1`), gtest and Bazel's generated
//! fallback (sh, py) are real `test.xml` files from Bazel 8.2.0; pytest xunit1 is hand-written in pytest's format.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_bep::junit::{Failure, TestCase, TestSuite, parse};

fn sample(name: &str) -> Vec<TestSuite> {
    let path = format!("{}/tests/data/junit/{name}", env!("CARGO_MANIFEST_DIR"));
    parse(&std::fs::read_to_string(&path).unwrap()).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn bazel_junit4() {
    let s = sample("bazel-junit4.xml");
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].name, "com.example.FailingTest");
    assert_eq!(s[0].time_s, Some(0.004));
    assert!(s[0].suites.is_empty());
    assert_eq!(s[0].cases.len(), 2);
    assert_eq!(
        s[0].cases[0],
        TestCase {
            name: "passes".into(),
            class_name: Some("com.example.FailingTest".into()),
            time_s: Some(0.003),
            stdout: None,
            ..TestCase::default()
        }
    );
    let fails = &s[0].cases[1];
    assert_eq!(fails.name, "fails");
    let f = fails.failure.as_ref().unwrap();
    assert_eq!(f.message, "expected failure expected:<1> but was:<2>");
    assert_eq!(f.kind.as_deref(), Some("java.lang.AssertionError"));
    assert!(!f.is_error);
    assert!(f.details.starts_with(
        "java.lang.AssertionError: expected failure expected:<1> but was:<2>\n\tat org.junit.Assert.fail"
    ));
    assert!(f.details.contains("at com.example.FailingTest.fails(FailingTest.java:6)"));

    let pass = sample("bazel-junit4-pass.xml");
    assert_eq!(pass[0].name, "com.example.CalcTest");
    assert!(pass[0].cases.iter().all(|c| c.failure.is_none()));
}

#[test]
fn rules_go() {
    let s = sample("rules_go.xml");
    let names: Vec<&str> = s.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["go/calc_test.TestAdd", "go/calc_test.TestOther"]);
    let cases: Vec<(&str, bool)> = s[0].cases.iter().map(|c| (c.name.as_str(), c.failure.is_some())).collect();
    assert_eq!(cases, vec![("TestAdd", true), ("TestAdd/big_one", true), ("TestAdd/small", false)]);
    let f = s[0].cases[1].failure.as_ref().unwrap();
    assert_eq!(
        f,
        &Failure {
            message: "Failed".into(),
            kind: None,
            details:
                "=== RUN   TestAdd/big_one\n    calc_test.go:7: expected failure\n--- FAIL: TestAdd/big_one (0.00s)\n"
                    .into(),
            is_error: false,
        }
    );
    assert_eq!(s[0].cases[0].class_name.as_deref(), Some("calc_test"));
    assert_eq!(s[1].cases.len(), 1);
}

#[test]
fn gtest() {
    let s = sample("gtest.xml");
    let names: Vec<&str> = s.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["Calc", "Vals/P"]);
    let add = &s[0].cases[0];
    assert_eq!(
        (add.name.as_str(), add.file.as_deref(), add.line, add.time_s),
        ("Add", Some("cc/calc_test.cc"), Some(2), Some(0.0))
    );
    let fails = &s[0].cases[1];
    let f = fails.failure.as_ref().unwrap();
    assert_eq!(f.message, "cc/calc_test.cc:3\nExpected equality of these values:\n  1\n  2\nexpected failure\n");
    assert_eq!(f.details, f.message);
    assert_eq!(f.kind, None);
    let p: Vec<(&str, Option<u32>)> = s[1].cases.iter().map(|c| (c.name.as_str(), c.line)).collect();
    assert_eq!(p, vec![("Positive/0", Some(5)), ("Positive/1", Some(5))]);
}

#[test]
fn pytest_xunit1() {
    let s = sample("pytest-xunit1.xml");
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].name, "pytest");
    assert_eq!(s[0].time_s, Some(0.052));
    let c = &s[0].cases;
    assert_eq!(c.len(), 5);
    assert_eq!(
        (c[0].class_name.as_deref(), c[0].name.as_str(), c[0].file.as_deref(), c[0].line),
        (Some("py.calc_test.TestCalc"), "test_add", Some("py/calc_test.py"), Some(5))
    );
    let f = c[1].failure.as_ref().unwrap();
    assert_eq!(f.message, "assert 3 == 4\n +  where 3 = add(1, 2)");
    assert!(f.details.starts_with(
        "self = <calc_test.TestCalc object at 0x1>\n\n    def test_fail(self):\n>       assert add(1, 2) == 4"
    ));
    assert!(!f.is_error);
    assert_eq!(c[2].skipped.as_deref(), Some("not on this platform"));
    assert!(c[2].failure.is_none());
    let e = c[3].failure.as_ref().unwrap();
    assert!(e.is_error);
    assert_eq!(e.message, "failed on setup with \"fixture 'db' not found\"");
    assert_eq!(c[3].name, "test_param[1-2]");
    assert_eq!(c[4].stdout.as_deref(), Some("hello from test\nsecond line"));
}

#[test]
fn bazel_generated_fallback() {
    for (file, name, needle) in [
        ("bazel-fallback-sh.xml", "tests/fail_test.sh", "case b ... FAIL"),
        ("bazel-fallback-py.xml", "py/calc_test", "FAIL: test_fail (__main__.CalcTest.test_fail)"),
    ] {
        let s = sample(file);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, name);
        assert_eq!(s[0].cases.len(), 1);
        let case = &s[0].cases[0];
        assert_eq!(case.name, name);
        assert_eq!(
            case.failure,
            Some(Failure {
                message: "exited with error code 1".into(),
                kind: None,
                details: String::new(),
                is_error: true
            })
        );
        // The suite's system-out (test.log) is attached to the single test case.
        let out = case.stdout.as_deref().unwrap();
        assert!(out.contains("Generated test.log"), "{file}");
        assert!(out.contains(needle), "{file}");
    }
}

#[test]
fn truncated_report_keeps_what_was_read() {
    let full =
        std::fs::read_to_string(format!("{}/tests/data/junit/rules_go.xml", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let cut = full.find("<testcase classname=\"calc_test\" name=\"TestAdd/small\"").unwrap();
    let s = parse(full.get(..cut).unwrap()).unwrap();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].cases.len(), 2);
}
