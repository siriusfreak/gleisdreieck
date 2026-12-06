//! Scanner goldens (§4.5.2): one source snippet per language under `tests/data/src/`, entries rendered one per line
//! as `<1-based line>: <kind>` next to the source line, so reviews see what each gutter points at.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_runtest::detect::{self, Lang};

fn render(file: &str) -> String {
    let path = format!("{}/tests/data/src/{file}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let lang = detect::lang_for_path(file);
    let lines: Vec<&str> = text.lines().collect();
    let mut out = format!("# {file} ({lang:?})\n");
    for e in detect::scan(lang, &text) {
        let src = lines.get(e.line as usize).map_or("", |l| l.trim());
        out.push_str(&format!("{:>3}: {:?}    | {src}\n", e.line + 1, e.kind));
    }
    out
}

fn golden(file: &str) {
    let name = file.replace('.', "_");
    gd_core::golden::assert_golden(&format!("tests/golden/scan/{name}.txt"), &render(file));
}

#[test]
fn java_nested_classes_and_junit_4_5() {
    golden("FooTest.java");
}

#[test]
fn java_junit3() {
    golden("LegacyTest.java");
}

#[test]
fn kotlin_backticks_nested_companion_main() {
    golden("LibTest.kt");
}

#[test]
fn go_tests_and_subtests() {
    golden("lib_test.go");
}

#[test]
fn go_main() {
    golden("main.go");
}

#[test]
fn python_pytest_unittest_main() {
    golden("test_calc.py");
}

#[test]
fn cpp_gtest_macros() {
    golden("calc_test.cc");
}

#[test]
fn unknown_languages_have_no_entries() {
    assert!(detect::scan(Lang::Shell, "echo test").is_empty());
    assert!(detect::scan(Lang::Proto, "message TestX {}").is_empty());
    assert_eq!(detect::lang_for_path("a/b/README.md"), Lang::Other);
}
