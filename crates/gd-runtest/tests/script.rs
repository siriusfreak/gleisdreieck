//! `--script_path` parser on the recorded scripts (Bazel 8.2.0; `$EXEC_ROOT`, `$WORKSPACE`, `$HOME` are the
//! recorder's placeholders and are kept verbatim).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_runtest::script::parse_run_script;

fn script(ws: &str, name: &str) -> String {
    let p = format!("{}/tests/data/recorded/{ws}/run-scripts/{name}.sh", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

#[test]
fn binaries() {
    let i = parse_run_script(&script("ws-minimal", "tools-hello")).unwrap();
    assert!(!i.is_test);
    assert_eq!(i.cwd, "$EXEC_ROOT/bazel-out/darwin_arm64-fastbuild/bin/tools/hello.sh.runfiles/_main");
    assert_eq!(i.argv, ["$EXEC_ROOT/bazel-out/darwin_arm64-fastbuild/bin/tools/hello.sh"]);
    assert_eq!(
        i.unset,
        ["JAVA_RUNFILES", "RUNFILES_DIR", "RUNFILES_MANIFEST_FILE", "RUNFILES_MANIFEST_ONLY", "TEST_SRCDIR"]
    );
    assert_eq!(i.env_var("BUILD_WORKSPACE_DIRECTORY"), Some("$WORKSPACE"));
    for name in ["java-binary", "kotlin-binary", "python-main", "go-binary", "cpp-binary"] {
        let i = parse_run_script(&script("ws-multilang", name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!i.is_test, "{name}");
        assert_eq!(i.argv.len(), 1, "{name}: {:?}", i.argv);
        assert!(i.argv[0].starts_with("$EXEC_ROOT/bazel-out/"), "{name}: {:?}", i.argv);
    }
}

#[test]
fn tests_apply_the_test_wrapper_environment() {
    let i = parse_run_script(&script("ws-multilang", "java-test")).unwrap();
    assert!(i.is_test);
    assert_eq!(i.argv, ["$EXEC_ROOT/bazel-out/darwin_arm64-fastbuild/bin/java/test.runfiles/_main/java/test"]);
    assert_eq!(i.cwd, "$EXEC_ROOT/bazel-out/darwin_arm64-fastbuild/bin/java/test.runfiles/_main");
    assert_eq!(i.test_xml(), Some("$EXEC_ROOT/bazel-out/darwin_arm64-fastbuild/testlogs/java/test/test.xml"));
    assert_eq!(i.env_var("BAZEL_TEST"), Some("1"));
    assert!(i.env_var("PATH").is_some_and(|p| p.starts_with(".:")));
    assert_eq!(i.env_var("TEST_UNDECLARED_OUTPUTS_MANIFEST"), None);
    assert_eq!(i.env_var("GTEST_TMP_DIR"), i.env_var("TEST_TMPDIR"));
    assert_eq!(i.env_var("TEST_TARGET"), Some("//java:test"));
    assert_eq!(i.dirs_to_create().len(), 4);
    for (ws, name, bin) in [
        ("ws-multilang", "go-test", "go/test_/test"),
        ("ws-multilang", "cpp-test", "cpp/test"),
        ("ws-minimal", "tests-pass_test", "tests/pass_test.sh"),
    ] {
        let i = parse_run_script(&script(ws, name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(i.is_test, "{name}");
        assert!(i.argv[0].ends_with(&format!(".runfiles/_main/{bin}")), "{name}: {:?}", i.argv);
    }
}
