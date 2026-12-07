//! Unit tests of ids, detect matching, filters, argv, configs and the script parser. The test tree has its own
//! tests (`tests/testtree.rs`, `tests/recorded.rs`).

use crate::argv::{self, Debug, Mode, Request, TestOutput};
use crate::detect::{self, EntryKind, GtestKind, Lang};
use crate::filter::{self, FilterArgs};
use crate::{configs, ids, script};
use gd_core::testutil::Lcg;
use gd_index::{IndexSource, TargetIndex, TargetSummary};

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_string()).collect()
}

fn target(label: &str, kind: &str, srcs: &[&str]) -> TargetSummary {
    let mut t = TargetSummary::new(label, kind, IndexSource::Query);
    t.srcs = s(srcs);
    t
}

// ------------------------------------------------------------------------------------------------ ids

#[test]
fn ids_are_valid_for_random_labels() {
    let alphabet: Vec<char> = "abcXYZ019_-./:@+~= $()[]{}ÄÖ😀\t\n\"'\\".chars().collect();
    let mut rng = Lcg::new(10);
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..10_000 {
        let len = rng.below(80);
        let label: String = (0..len).map(|_| alphabet.get(rng.below(alphabet.len())).copied().unwrap_or('a')).collect();
        for kind in [ids::ConfigKind::Test, ids::ConfigKind::Run] {
            let id = ids::config_id(kind, &label);
            assert!(ids::is_valid_id(&id), "{label:?} → {id}");
            assert_eq!(ids::kind_of(&id), Some(kind));
            let bep = ids::bep_file_for(&id);
            assert!(bep.starts_with("bep-run-") && bep.ends_with(".json") && !bep.contains('/'), "{bep}");
            seen.insert(id);
        }
    }
    assert!(seen.len() > 19_000, "hash collisions: {}", seen.len());
    for adhoc in [ids::ADHOC_TEST, ids::ADHOC_RUN, ids::ADHOC_BUILD] {
        assert!(ids::is_valid_id(adhoc));
        assert_eq!(ids::kind_of(adhoc), None);
    }
}

#[test]
fn id_shape_and_validation() {
    let id = ids::config_id(ids::ConfigKind::Test, "//pkg:name");
    assert!(id.starts_with("bz-t-") && id.len() == 21, "{id}");
    assert_eq!(id, ids::config_id(ids::ConfigKind::Test, "@@//pkg:name"));
    assert_eq!(id, ids::config_id(ids::ConfigKind::Test, "@//pkg:name"));
    assert_ne!(id, ids::config_id(ids::ConfigKind::Run, "//pkg:name"));
    assert!(ids::config_id(ids::ConfigKind::Run, "//pkg:name").starts_with("bz-r-"));
    let h = gd_core::hex16(gd_core::fnv1a64(id.as_bytes()));
    assert_eq!(ids::bep_file_for(&id), format!("bep-run-{h}.json"));
    for bad in ["", "Bz-t", "-x", ".x", "a b", "a/b", "a:b", &"a".repeat(65), "é"] {
        assert!(!ids::is_valid_id(bad), "{bad:?}");
    }
    for good in ["a", "0", "a.b_c-d", &"a".repeat(64)] {
        assert!(ids::is_valid_id(good), "{good:?}");
    }
    assert_eq!(ids::kind_of("bz-t-xyz"), None);
}

// ------------------------------------------------------------------------------------------------ detect

#[test]
fn one_java_test_per_class_with_glob_gives_exactly_one_target() {
    let files = ["java/com/example/FooTest.java", "java/com/example/BarTest.java", "java/com/example/BazTest.java"];
    let targets: Vec<TargetSummary> = ["FooTest", "BarTest", "BazTest"]
        .iter()
        .map(|n| target(&format!("//java/com/example:{n}"), "java_test", &files))
        .collect();
    let cands: Vec<&TargetSummary> = targets.iter().collect();
    let entry = EntryKind::TestMethod { fqcn: "com.example.BarTest".into(), method: "testIt".into() };
    let got = detect::filter_candidates(cands.clone(), &entry, "java/com/example/BarTest.java");
    assert_eq!(got.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(), ["//java/com/example:BarTest"]);
    // Nested class of the matching one: still the one target.
    let entry = EntryKind::TestClass { fqcn: "com.example.BarTest$Inner".into() };
    assert_eq!(detect::filter_candidates(cands.clone(), &entry, "java/com/example/BarTest.java").len(), 1);
    // A class no target runs: nothing says YES → all are kept (HG).
    let entry = EntryKind::TestClass { fqcn: "com.example.Util".into() };
    assert_eq!(detect::filter_candidates(cands, &entry, "java/com/example/Util.java").len(), 3);
}

#[test]
fn entry_class_matches_like_jvm_entry_point_matcher() {
    let mut t = target("//java/com/example:all_tests", "java_test", &["java/com/example/FooTest.java"]);
    t.test_class = Some("com.example.FooTest".into());
    assert_eq!(detect::entry_class_matches(&t, "com.example.FooTest"), Some(true));
    assert_eq!(detect::entry_class_matches(&t, "com.example.FooTest$Inner"), Some(true));
    assert_eq!(detect::entry_class_matches(&t, "com.example.Other"), Some(false));
    // java_test with a custom runner in main_class and no test_class: no guess.
    let mut runner = target("//java/com/example:FooTest", "java_test", &["java/com/example/FooTest.java"]);
    runner.main_class = Some("com.example.Runner".into());
    assert_eq!(detect::entry_class_matches(&runner, "com.example.FooTest"), None);
    // java_binary: main_class, else derived.
    let mut bin = target("//src/main/java/com/x:Main", "java_binary", &["src/main/java/com/x/Main.java"]);
    assert_eq!(detect::entry_class_matches(&bin, "com.x.Main"), Some(true));
    bin.main_class = Some("com.x.App".into());
    assert_eq!(detect::entry_class_matches(&bin, "com.x.Main"), Some(false));
    // kt_jvm_test derived the rules_kotlin way.
    let kt = target("//src/test/kotlin/com/x:LibTest", "kt_jvm_test", &["src/test/kotlin/com/x/LibTest.kt"]);
    assert_eq!(detect::entry_class_matches(&kt, "com.x.LibTest"), Some(true));
    // Not JVM, or a library: cannot tell.
    assert_eq!(detect::entry_class_matches(&target("//go:t", "go_test", &[]), "x"), None);
    assert_eq!(detect::entry_class_matches(&target("//j:lib", "java_library", &[]), "x"), None);
}

#[test]
fn python_main_only_in_main_file() {
    let mut bin = target("//py:app", "py_binary", &["py/app.py", "py/util.py", "py/other.py"]);
    bin.main_file = Some("py/app.py".into());
    for (file, n) in [("py/app.py", 1), ("py/util.py", 0), ("py/other.py", 0)] {
        assert_eq!(detect::filter_candidates(vec![&bin], &EntryKind::Main, file).len(), n, "{file}");
    }
    // No main attribute recorded: `<name>.py`.
    let mut t = target("//py:tool", "py_binary", &["py/tool.py", "py/lib.py"]);
    t.main_file = None;
    assert_eq!(detect::filter_candidates(vec![&t], &EntryKind::Main, "py/tool.py").len(), 1);
    assert_eq!(detect::filter_candidates(vec![&t], &EntryKind::Main, "py/lib.py").len(), 0);
    // Test entries are not restricted to the main file.
    let e = EntryKind::PyTestFunc { class: None, func: "test_x".into() };
    assert_eq!(detect::filter_candidates(vec![&bin], &e, "py/util.py").len(), 1);
}

#[test]
fn candidates_from_the_index() {
    let mut idx = TargetIndex::default();
    let mut lib = target("//java/com/x:lib", "java_library", &["java/com/x/Foo.java"]);
    lib.langs = vec![Lang::Java];
    let mut test = target("//java/com/x:FooTest", "java_test", &["java/com/x/FooTest.java"]);
    test.langs = vec![Lang::Java];
    let mut other = target("//java/com/x:BarTest", "java_test", &["java/com/x/FooTest.java"]);
    other.test_class = Some("com.x.BarTest".into());
    idx.targets = vec![lib, test, other];
    idx.deps.insert("//java/com/x:FooTest".into(), vec!["//java/com/x:lib".into()]);
    idx.finish();
    let e = EntryKind::TestMethod { fqcn: "com.x.FooTest".into(), method: "a".into() };
    let c = detect::candidates(&idx, &e, "java/com/x/FooTest.java");
    assert_eq!(c.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(), ["//java/com/x:FooTest"]);
    // A library file: its test dependents.
    let c = detect::candidates(&idx, &e, "java/com/x/Foo.java");
    assert_eq!(c.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(), ["//java/com/x:FooTest"]);
    assert!(detect::candidates(&idx, &EntryKind::Main, "java/com/x/Foo.java").is_empty());
}

#[test]
fn locate_maps_tree_names_to_scan_lines() {
    let java = detect::scan(
        Lang::Java,
        "package a;\nclass T {\n  @Test void m() {}\n  static class N { @Test void k() {} }\n}\n",
    );
    assert_eq!(detect::locate(&java, "a.T", Some("m")), Some(2));
    assert_eq!(detect::locate(&java, "a.T$N", Some("k")), Some(3));
    assert_eq!(detect::locate(&java, "a.T.N", Some("k")), Some(3));
    assert_eq!(detect::locate(&java, "a.T", None), Some(1));
    let go = detect::scan(
        Lang::Go,
        "package a\nfunc TestA(t *testing.T) {\n t.Run(\"x y\", func(t *testing.T) {})\n}\nfunc TestB(t *testing.T) {}\n",
    );
    assert_eq!(detect::locate(&go, "TestA", Some("x_y")), Some(2));
    assert_eq!(detect::locate(&go, "TestA", None), Some(1));
    assert_eq!(detect::locate(&go, "", Some("TestB")), Some(4));
    let cc = detect::scan(Lang::Cc, "TEST_P(AddParam, Positive) {}\nTYPED_TEST(Typed, Zero) {}\n");
    assert_eq!(detect::locate(&cc, "Vals/AddParam", Some("Positive/1")), Some(0));
    assert_eq!(detect::locate(&cc, "Typed/0", Some("Zero")), Some(1));
    let py = detect::scan(Lang::Python, "class TestX:\n    def test_a(self):\n        pass\ndef test_b():\n    pass\n");
    assert_eq!(detect::locate(&py, "p/t.py::TestX", Some("test_a")), Some(1));
    assert_eq!(detect::locate(&py, "p/t.py", Some("test_b[1-2]")), Some(3));
    assert_eq!(detect::locate(&py, "p/t.py::TestX", None), Some(0));
    assert_eq!(detect::locate(&py, "p/t.py", Some("missing")), None);
}

#[test]
fn display_names() {
    assert_eq!(EntryKind::TestMethod { fqcn: "a.B$C".into(), method: "m".into() }.display_name(), "C.m");
    assert_eq!(EntryKind::GoSubtest { path: s(&["TestA", "b"]) }.display_name(), "TestA/b");
    assert_eq!(EntryKind::Main.display_name(), "main");
    assert!(!EntryKind::Main.is_test());
}

// ------------------------------------------------------------------------------------------------ filters

fn tf(f: &FilterArgs) -> &str {
    f.test_filter.as_deref().unwrap_or("<none>")
}

#[test]
fn entry_filters_hirschgarten_formats() {
    let j = filter::for_entry(
        Lang::Java,
        &EntryKind::TestMethod { fqcn: "com.x.FooTest".into(), method: "testBar".into() },
        "",
    );
    assert_eq!(tf(&j), "com.x.FooTest.testBar$");
    assert!(j.test_args.is_empty() && j.test_env.is_empty());
    let j = filter::for_entry(Lang::Java, &EntryKind::TestClass { fqcn: "com.x.Outer$Inner".into() }, "");
    assert_eq!(tf(&j), "com.x.Outer.Inner");
    let k = filter::for_entry(
        Lang::Kotlin,
        &EntryKind::TestMethod { fqcn: "a.T".into(), method: "fails on purpose".into() },
        "",
    );
    assert_eq!(tf(&k), "a.T.fails on purpose$");
    assert_eq!(filter::for_entry(Lang::Java, &EntryKind::Main, "x"), FilterArgs::default());

    // Go: each level anchored and escaped, spaces → `_` (correction 1).
    let g = filter::for_entry(Lang::Go, &EntryKind::GoTest { name: "TestX".into() }, "");
    assert_eq!(tf(&g), "^TestX$");
    assert_eq!(g.test_env, vec![("GO_TEST_WRAP_TESTV".to_string(), "1".to_string())]);
    let g = filter::for_entry(Lang::Go, &EntryKind::GoSubtest { path: s(&["TestX", "big one", "a.b(c)"]) }, "");
    assert_eq!(tf(&g), "^TestX$/^big_one$/^a\\.b\\(c\\)$");

    // Python: no --test_filter; pytest node ids / unittest names as test args.
    let p = filter::for_entry(
        Lang::Python,
        &EntryKind::PyTestFunc { class: None, func: "test_a".into() },
        "tests/foo_test.py",
    );
    assert_eq!((p.test_filter.clone(), p.test_args.clone()), (None, s(&["tests/foo_test.py::test_a"])));
    assert_eq!(p.test_env, vec![("PYTEST_ADDOPTS".to_string(), filter::PYTEST_JUNITXML.to_string())]);
    let p = filter::for_entry(
        Lang::Python,
        &EntryKind::PyTestFunc { class: Some("TestX".into()), func: "test_y".into() },
        "t.py",
    );
    assert_eq!(p.test_args, s(&["t.py::TestX::test_y"]));
    let p = filter::for_entry(Lang::Python, &EntryKind::PyTestClass { class: "TestX".into() }, "t.py");
    assert_eq!(p.test_args, s(&["t.py::TestX"]));
    let u = filter::for_entry(
        Lang::Python,
        &EntryKind::UnittestMethod { class: "CalcTest".into(), method: "test_add".into() },
        "t.py",
    );
    assert_eq!(u.test_args, s(&["CalcTest.test_add"]));
    let u = filter::for_entry(Lang::Python, &EntryKind::UnittestClass { class: "CalcTest".into() }, "t.py");
    assert_eq!(u.test_args, s(&["CalcTest"]));

    // gtest: instantiation-aware patterns (correction 2).
    let g = |suite: &str, name: Option<&str>, kind| {
        let e = EntryKind::Gtest { suite: suite.into(), name: name.map(str::to_string), kind };
        filter::for_entry(Lang::Cc, &e, "").test_filter.unwrap_or_default()
    };
    assert_eq!(g("Add", Some("Small"), GtestKind::Test), "Add.Small");
    assert_eq!(g("AddFixture", Some("AddsBase"), GtestKind::TestF), "AddFixture.AddsBase");
    assert_eq!(g("AddParam", Some("Positive"), GtestKind::TestP), "*/AddParam.Positive/*");
    assert_eq!(g("TypedAdd", Some("Zero"), GtestKind::TypedTest), "TypedAdd/*.Zero");
    assert_eq!(g("TypedP", Some("Works"), GtestKind::TypedTestP), "*/TypedP/*.Works");
    assert_eq!(g("AddFixture", None, GtestKind::TestF), "AddFixture.*");
    assert_eq!(g("TypedAdd", None, GtestKind::TypedTest), "TypedAdd/*.*");
}

#[test]
fn rerun_filters() {
    let p = |v: &[&[&str]]| -> Vec<Vec<String>> { v.iter().map(|x| s(x)).collect() };
    let j = filter::for_rerun(Lang::Java, &p(&[&["com.a.A", "b"], &["com.c.C", "d"], &["com.e.E"], &["com.a.A", "b"]]));
    assert_eq!(tf(&j), "com.a.A.b$|com.c.C.d$|com.e.E");
    let g = filter::for_rerun(Lang::Go, &p(&[&["TestA"], &["TestB", "sub"], &["TestA"]]));
    assert_eq!(tf(&g), "^TestA$|^TestB$");
    let g = filter::for_rerun(Lang::Go, &p(&[&["TestA", "s"]]));
    assert_eq!(tf(&g), "^TestA$/^s$");
    let g = filter::for_rerun(Lang::Go, &p(&[&["TestA", "x/s1"], &["TestA", "x/s2"]]));
    assert_eq!(tf(&g), "^TestA$/^x$/^s1$|^s2$");
    let g = filter::for_rerun(Lang::Go, &p(&[&["TestA", "s1"], &["TestA", "x/s2"]]));
    assert_eq!(tf(&g), "^TestA$");
    let c = filter::for_rerun(Lang::Cc, &p(&[&["Suite", "T"], &["Suite", "U"], &["Vals/P", "x/0"], &["Other"]]));
    assert_eq!(tf(&c), "Suite.T:Suite.U:Vals/P.x/0:Other.*");
    let py = filter::for_rerun(
        Lang::Python,
        &p(&[&["t/a_test.py", "test_x[1]"], &["t/a_test.py::TestC", "test_y"], &["CalcTest", "test_add"]]),
    );
    assert_eq!(py.test_args, s(&["t/a_test.py::test_x[1]", "t/a_test.py::TestC::test_y", "CalcTest.test_add"]));
    assert_eq!(py.test_filter, None);
    // The whole target: no filter, language env kept.
    let w = filter::for_rerun(Lang::Go, &p(&[&["TestA"], &[]]));
    assert_eq!(w.test_filter, None);
    assert_eq!(w.test_env.len(), 1);
    assert_eq!(filter::for_rerun(Lang::Shell, &p(&[&["a", "b"]])), FilterArgs::default());
}

#[test]
fn lang_env_and_merge() {
    assert_eq!(filter::lang_env(Lang::Go), vec![("GO_TEST_WRAP_TESTV".to_string(), "1".to_string())]);
    assert!(filter::lang_env(Lang::Java).is_empty());
    let base = filter::lang_env(Lang::Python);
    let user = vec![("PYTEST_ADDOPTS".to_string(), "-x".to_string()), ("A".to_string(), "1".to_string())];
    let m = filter::merge_env(&base, &user);
    assert_eq!(
        m,
        vec![("PYTEST_ADDOPTS".to_string(), format!("-x {}", filter::PYTEST_JUNITXML)), ("A".into(), "1".into())]
    );
    let own = vec![("PYTEST_ADDOPTS".to_string(), "--junitxml=out.xml".to_string())];
    assert_eq!(filter::merge_env(&base, &own), own);
    let go = filter::merge_env(&filter::lang_env(Lang::Go), &[("GO_TEST_WRAP_TESTV".into(), "0".into())]);
    assert_eq!(go, vec![("GO_TEST_WRAP_TESTV".to_string(), "0".to_string())]);
}

// ------------------------------------------------------------------------------------------------ argv

fn common() -> gd_bazel_cli::Common {
    gd_bazel_cli::Common {
        tool_tag: "gleisdreieck:0.1.0".into(),
        color: true,
        build_flags: s(&["--config=ci"]),
        sync_flags: s(&["--sync_only"]),
        debug_flags: s(&["--dbg"]),
        user_flags: s(&["--extra"]),
    }
}

#[test]
fn test_argv_shape() {
    let mut r = Request::new(Mode::Test, s(&["//go:test"]));
    r.bep_json = Some("/d/bep-run-1.json".into());
    r.filter = filter::for_entry(Lang::Go, &EntryKind::GoTest { name: "TestA".into() }, "");
    r.version = gd_core::BazelVersion::parse("8.2.0");
    r.env = vec![("K".into(), "V".into())];
    r.bazel_flags = s(&["--nocache_test_results"]);
    r.program_args = s(&["-v"]);
    assert_eq!(
        argv::args(&r, &common()),
        s(&[
            "test",
            "//go:test",
            "--build_event_json_file=/d/bep-run-1.json",
            "--test_output=all",
            "--curses=no",
            "--color=yes",
            "--test_env=GO_TEST_WRAP_TESTV=1",
            "--test_env=K=V",
            "--remote_download_regex=.*/test\\.log",
            "--remote_download_regex=.*/test\\.xml",
            "--remote_download_regex=.*/test\\.lcov",
            "--config=ci",
            "--extra",
            "--nocache_test_results",
            "--test_filter=^TestA$",
            "--test_arg=-v",
        ])
    );
    // Older or unknown version: no --remote_download_regex.
    r.version = gd_core::BazelVersion::parse("6.5.0");
    assert!(!argv::args(&r, &common()).iter().any(|a| a.starts_with("--remote_download_regex")));
    r.version = None;
    assert!(!argv::args(&r, &common()).iter().any(|a| a.starts_with("--remote_download_regex")));
}

#[test]
fn run_build_coverage_argv() {
    let mut r = Request::new(Mode::Run, s(&["//tools:hello"]));
    r.program_args = s(&["a b", "--x"]);
    r.env = vec![("K".into(), "V".into())];
    let mut c = common();
    c.color = false;
    assert_eq!(
        argv::args(&r, &c),
        s(&["run", "//tools:hello", "--curses=no", "--color=no", "--config=ci", "--extra", "--", "a b", "--x"])
    );
    assert_eq!(argv::process_env(&r), vec![("K".to_string(), "V".to_string())]);

    let mut b = Request::new(Mode::Build, s(&["//a/...", "-//a/skip/..."]));
    b.env = vec![("K".into(), "V".into())];
    assert_eq!(
        argv::args(&b, &common()),
        s(&[
            "build",
            "--keep_going",
            "--curses=no",
            "--color=yes",
            "--config=ci",
            "--extra",
            "--action_env=K=V",
            "--",
            "//a/...",
            "-//a/skip/..."
        ])
    );
    assert!(argv::process_env(&b).is_empty());

    let mut cov = Request::new(Mode::Coverage, s(&["//j:t"]));
    cov.test_output = TestOutput::Errors;
    let a = argv::args(&cov, &common());
    assert_eq!(
        a.get(..6),
        Some(
            &s(&["coverage", "//j:t", "--test_output=errors", "--curses=no", "--color=yes", "--combined_report=lcov"])
                [..]
        )
    );
}

#[test]
fn debug_patch_for_java_tests_and_binaries() {
    let mut r = Request::new(Mode::Test, s(&["//java:test"]));
    r.bep_json = Some("/d/b.json".into());
    r.bazel_flags = s(&["--java_debug", "--test_output=errors"]);
    r.debug = Some(Debug::JavaTest { port: 5015 });
    let a = argv::args(&r, &common());
    assert_eq!(
        a,
        s(&[
            "test",
            "//java:test",
            "--build_event_json_file=/d/b.json",
            "--curses=no",
            "--color=yes",
            "--config=ci",
            "--extra",
            "--test_arg=--wrapper_script_flag=--debug=5015",
            "--test_output=streamed",
            "--test_strategy=exclusive",
            "--test_timeout=9999",
            "--nocache_test_results",
            "--test_sharding_strategy=disabled",
        ])
    );
    assert!(!a.iter().any(|x| x == "--test_output=all" || x == "--java_debug"));
    // Idempotent; a new port replaces the old one.
    let again = argv::debug_patch(&a, &Debug::JavaTest { port: 6000 });
    assert_eq!(
        again.iter().filter(|x| x.contains("--debug=")).collect::<Vec<_>>(),
        ["--test_arg=--wrapper_script_flag=--debug=6000"]
    );
    assert_eq!(again.len(), a.len());
    // Labels after `--` stay after it.
    let p = argv::debug_patch(&s(&["test", "--test_output=all", "--", "//a", "-//b"]), &Debug::JavaTest { port: 1 });
    assert_eq!(p.iter().skip_while(|x| *x != "--").cloned().collect::<Vec<_>>(), s(&["--", "//a", "-//b"]));

    let bin = argv::debug_patch(&s(&["run", "//java:bin", "--color=yes"]), &Debug::JavaBinary { port: 5005 });
    assert_eq!(bin, s(&["run", "//java:bin", "--color=yes", "--", "--wrapper_script_flag=--debug=5005"]));
    let bin = argv::debug_patch(&s(&["run", "//java:bin", "--", "a", "b"]), &Debug::JavaBinary { port: 5006 });
    assert_eq!(bin, s(&["run", "//java:bin", "--", "--wrapper_script_flag=--debug=5006", "a", "b"]));
    assert_eq!(argv::debug_patch(&bin, &Debug::JavaBinary { port: 5006 }), bin);
}

#[test]
fn debug_argv_golden() {
    let mut out = String::new();
    for (mode, label, d) in [
        (Mode::Test, "//java:test", Debug::JavaTest { port: 5005 }),
        (Mode::Run, "//java:binary", Debug::JavaBinary { port: 5006 }),
    ] {
        let mut r = Request::new(mode, s(&[label]));
        r.bep_json = Some("$DATA/bep-run-0123456789abcdef.json".into());
        r.version = gd_core::BazelVersion::parse("8.2.0");
        r.program_args = s(&["a"]);
        r.debug = Some(d);
        out.push_str(&format!("{d:?}\n"));
        for a in argv::args(&r, &common()) {
            out.push_str(&format!("  {a}\n"));
        }
    }
    gd_core::golden::assert_golden("tests/golden/debug_argv.txt", &out);
}

#[test]
fn extra_args_skip_flags_of_the_config() {
    let f = filter::for_entry(Lang::Go, &EntryKind::GoTest { name: "TestA".into() }, "");
    let config = s(&["test", "//go:t", "--test_env=GO_TEST_WRAP_TESTV=1"]);
    assert_eq!(argv::extra_args(&f, &config), s(&["--test_filter=^TestA$"]));
    assert_eq!(f.flags(), s(&["--test_filter=^TestA$", "--test_env=GO_TEST_WRAP_TESTV=1"]));
    assert!(FilterArgs::default().is_empty());
}

#[test]
fn target_list_parser() {
    assert_eq!(argv::parse_target_list(""), Vec::<String>::new());
    assert_eq!(argv::parse_target_list("  //a:b   //c:d "), s(&["//a:b", "//c:d"]));
    assert_eq!(
        argv::parse_target_list("//a:with space @repo//x:y @@r+//z :local"),
        s(&["//a:with space", "@repo//x:y", "@@r+//z", ":local"])
    );
    assert_eq!(argv::parse_target_list("//a:b c d"), s(&["//a:b c d"]));
    assert_eq!(argv::parse_target_list("//a:b @notalabel"), s(&["//a:b @notalabel"]));
}

#[test]
fn mode_and_output_parse() {
    for m in [Mode::Build, Mode::Test, Mode::Run, Mode::Coverage] {
        assert_eq!(Mode::parse(m.command()), Some(m));
    }
    for o in [TestOutput::All, TestOutput::Errors, TestOutput::Streamed, TestOutput::Summary] {
        assert_eq!(TestOutput::parse(o.as_str()), Some(o));
    }
    assert_eq!(Mode::parse("debug"), None);
}

// ------------------------------------------------------------------------------------------------ configs

fn index() -> TargetIndex {
    let mut idx = TargetIndex::default();
    let mut go_test = target("//go:test", "go_test", &["go/lib_test.go"]);
    go_test.langs = vec![Lang::Go];
    let mut py_test = target("//python:test", "py_test", &["python/test.py"]);
    py_test.langs = vec![Lang::Python];
    let java_test = target("//java:test", "java_test", &[]);
    let bin = target("//tools:hello", "sh_binary", &[]);
    let lib = target("//lib:lib", "cc_library", &[]);
    let ext = target("@@rules_x+//t:test", "go_test", &[]);
    idx.targets = vec![go_test, py_test, java_test, bin, lib, ext];
    idx.finish();
    idx
}

#[test]
fn export_order_bep_files_and_limits() {
    let prefs = configs::Prefs {
        max: 3,
        recent: s(&["//tools:hello", "//nope:gone", &ids::config_id(ids::ConfigKind::Test, "//python:test")]),
        bep_dir: "/data".into(),
        test_output: TestOutput::Errors,
        version: gd_core::BazelVersion::parse("8.2.0"),
    };
    let list = configs::export(&index(), &common(), &prefs);
    let names: Vec<&str> = list.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Bazel test (plugin)",
            "Bazel run (plugin)",
            "Bazel build (plugin)",
            "run //tools:hello",
            "test //python:test",
            "test //go:test"
        ]
    );
    for c in &list {
        assert!(configs::is_valid(c), "{c:?}");
    }
    let go = list.iter().find(|c| c.name == "test //go:test").cloned().unwrap_or_else(|| panic!("go config"));
    assert!(go.test && go.plugin_tests);
    assert_eq!(go.id, ids::config_id(ids::ConfigKind::Test, "//go:test"));
    assert_eq!(
        go.args,
        s(&[
            "test",
            "//go:test",
            &format!("--build_event_json_file=/data/{}", ids::bep_file_for(&go.id)),
            "--test_output=errors",
            "--curses=no",
            "--color=yes",
            "--test_env=GO_TEST_WRAP_TESTV=1",
            "--remote_download_regex=.*/test\\.log",
            "--remote_download_regex=.*/test\\.xml",
            "--remote_download_regex=.*/test\\.lcov",
            "--config=ci",
            "--extra",
        ])
    );
    let run = list.iter().find(|c| c.name == "run //tools:hello").cloned().unwrap_or_else(|| panic!("run config"));
    assert!(!run.test && !run.plugin_tests);
    assert_eq!(
        run.args,
        s(&[
            "run",
            "//tools:hello",
            &format!("--build_event_json_file=/data/{}", ids::bep_file_for(&run.id)),
            "--curses=no",
            "--color=yes",
            "--config=ci",
            "--extra"
        ])
    );
    // Every per-target config has its own BEP file.
    let beps: std::collections::BTreeSet<&String> =
        list.iter().flat_map(|c| c.args.iter().filter(|a| a.starts_with("--build_event"))).collect();
    assert_eq!(beps.len(), list.len() - 3);

    // Without a limit: everything runnable of the main repository, tests before binaries, by label.
    let all = configs::export(&index(), &common(), &configs::Prefs { max: 100, ..prefs.clone() });
    let names: Vec<&str> = all.iter().skip(3).map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["run //tools:hello", "test //python:test", "test //go:test", "test //java:test"]);
    let none = configs::export(&index(), &common(), &configs::Prefs::default());
    assert_eq!(none.len(), 3);
}

#[test]
fn invalid_entries_are_dropped_individually() {
    let mut idx = TargetIndex::default();
    let long = format!("//a:{}", "x".repeat(200));
    let huge_flag = "y".repeat(5000);
    idx.targets = vec![target(&long, "sh_test", &[]), target("//ok:t", "sh_test", &[])];
    idx.finish();
    let list = configs::export(&idx, &common(), &configs::Prefs { max: 10, ..configs::Prefs::default() });
    assert_eq!(list.iter().skip(3).map(|c| c.name.as_str()).collect::<Vec<_>>(), ["test //ok:t"]);
    let mut c = common();
    c.user_flags = vec![huge_flag];
    let list = configs::export(&idx, &c, &configs::Prefs { max: 10, ..configs::Prefs::default() });
    assert_eq!(list.len(), 3);
    let bad = configs::ConfigSpec {
        id: "bz-x".into(),
        name: "a\u{7}b".into(),
        args: vec![],
        test: false,
        plugin_tests: false,
    };
    assert!(!configs::is_valid(&bad));
    let nul = configs::ConfigSpec {
        id: "bz-x".into(),
        name: "ok".into(),
        args: s(&["a\0"]),
        test: false,
        plugin_tests: false,
    };
    assert!(!configs::is_valid(&nul));
}

/// Regression (WP31): `manual` / `no-ide` tests must not land in the daemon's project-scope tier; the filter is
/// v2.1's tag regex `^((?!manual|no-ide).)*$`, which matches substrings of the tag list.
#[test]
fn v21_scope_tags_follow_the_sync_query_regex() {
    let ok = |tags: &[&str], allow_manual: bool| configs::v21_scope_tags_allowed(&s(tags), allow_manual);
    assert!(ok(&[], false) && ok(&["local", "requires-network"], false) && ok(&["exclusive"], false));
    for bad in [&["manual"][..], &["no-ide"], &["x", "manual-only"], &["no-ide-please"], &["notmanual"]] {
        assert!(!ok(bad, false), "{bad:?}");
    }
    // `allow_manual_targets_sync: true` drops only `manual` from the regex.
    assert!(ok(&["manual"], true) && ok(&["manual-only"], true) && !ok(&["no-ide"], true));
    // `.` matches no Java line terminator, so such a tag fails the whole-value match.
    for t in ["a\nb", "a\rb", "a\u{85}b", "a\u{2028}b", "a\u{2029}b"] {
        assert!(!ok(&[t], false) && !ok(&[t], true), "{t:?}");
    }
    assert!(ok(&["a\tb", "Manual", "no_ide"], false), "case- and spelling-exact");

    // Used as the daemon's tier: excluded tests rank after every in-scope target.
    let mut manual = target("//a:manual_test", "sh_test", &[]);
    manual.tags = s(&["manual"]);
    let mut no_ide = target("//a:hidden_test", "sh_test", &[]);
    no_ide.tags = s(&["no-ide-x"]);
    let targets = [manual, no_ide, target("//z:ok_test", "sh_test", &[]), target("//z:bin", "sh_binary", &[])];
    let tier = |t: &TargetSummary| u32::from(!configs::v21_scope_tags_allowed(&t.tags, false));
    let prefs = configs::Prefs { max: 3, ..configs::Prefs::default() };
    let list = configs::export_from_tiered(targets.iter(), &common(), &prefs, 3, &tier);
    let names: Vec<&str> = list.iter().skip(3).map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["test //z:ok_test", "run //z:bin", "test //a:hidden_test"]);
}

// ------------------------------------------------------------------------------------------------ script

#[test]
fn script_parser_binary_and_test() {
    let bin = "#!/bin/bash\ncd /ex/bazel-out/bin/tools/hello.sh.runfiles/_main && \\\n  exec env \\\n    -u JAVA_RUNFILES \\\n    BUILD_WORKSPACE_DIRECTORY=/ws \\\n    'QUOTED=a b' \\\n  /ex/bazel-out/bin/tools/hello.sh 'x y' \"$@\"";
    let i = script::parse_run_script(bin).unwrap_or_default();
    assert!(!i.is_test);
    assert_eq!(i.cwd, "/ex/bazel-out/bin/tools/hello.sh.runfiles/_main");
    assert_eq!(i.unset, s(&["JAVA_RUNFILES"]));
    assert_eq!(
        i.env,
        vec![("BUILD_WORKSPACE_DIRECTORY".to_string(), "/ws".to_string()), ("QUOTED".into(), "a b".into())]
    );
    assert_eq!(i.argv, s(&["/ex/bazel-out/bin/tools/hello.sh", "x y"]));

    let test = "#!/bin/bash\ncd /ex && \\\n  exec env \\\n    -u TEST_SRCDIR \\\n    PATH=/usr/bin \\\n    TEST_SRCDIR=bazel-out/bin/t/t.runfiles \\\n    TEST_TMPDIR=_tmp/abc \\\n    TEST_UNDECLARED_OUTPUTS_ZIP=bazel-out/testlogs/t/t/test.outputs/outputs.zip \\\n    TEST_WORKSPACE=_main \\\n    XML_OUTPUT_FILE=bazel-out/testlogs/t/t/test.xml \\\n  external/bazel_tools/tools/test/test-setup.sh t/t --flag \"$@\"\n";
    let i = script::parse_run_script(test).unwrap_or_default();
    assert!(i.is_test);
    assert_eq!(i.argv, s(&["/ex/bazel-out/bin/t/t.runfiles/_main/t/t", "--flag"]));
    assert_eq!(i.cwd, "/ex/bazel-out/bin/t/t.runfiles/_main");
    assert_eq!(i.env_var("PATH"), Some(".:/usr/bin"));
    assert_eq!(i.env_var("BAZEL_TEST"), Some("1"));
    assert_eq!(i.env_var("GTEST_TMP_DIR"), Some("/ex/_tmp/abc"));
    assert_eq!(i.env_var("TEST_UNDECLARED_OUTPUTS_ZIP"), None);
    assert_eq!(i.test_xml(), Some("/ex/bazel-out/testlogs/t/t/test.xml"));
    assert_eq!(i.dirs_to_create(), s(&["/ex/_tmp/abc", "/ex/bazel-out/testlogs/t/t"]));

    // External test binary, preserved cwd.
    let ext = test
        .replace("t/t --flag", "../repo/t/t")
        .replace("    TEST_WORKSPACE", "    RUNTEST_PRESERVE_CWD=1 \\\n    TEST_WORKSPACE");
    let i = script::parse_run_script(&ext).unwrap_or_default();
    assert_eq!(i.argv, s(&["/ex/bazel-out/bin/t/t.runfiles/repo/t/t"]));
    assert_eq!(i.cwd, "/ex");
}

#[test]
fn script_parser_errors_and_cmd_form() {
    assert!(script::parse_run_script("").is_err());
    assert!(script::parse_run_script("#!/bin/bash\ncd /x && \\\n exec env \\\n").is_err());
    assert!(script::parse_run_script("#!/bin/bash\nfoo /x && \\\n exec env \\\n  bin \"$@\"").is_err());
    assert!(script::parse_run_script("#!/bin/bash\ncd /x && \\\n exec env \\\n A B \\\n  bin \"$@\"").is_err());
    assert!(script::parse_run_script("#!/bin/bash\ncd /x && \\\n exec env \\\n 'A=1 \\\n  bin \"$@\"").is_err());
    let manifest = "#!/bin/bash\ncd /x && \\\n exec env \\\n    RUNFILES_MANIFEST_ONLY=1 \\\n    TEST_SRCDIR=r \\\n    TEST_WORKSPACE=_main \\\n  setup.sh t/t \"$@\"";
    let e = script::parse_run_script(manifest).err().unwrap_or_default();
    assert!(e.contains("/x/r/MANIFEST"), "{e}");
    let missing_ws = "#!/bin/bash\ncd /x && \\\n exec env \\\n    TEST_SRCDIR=r \\\n  setup.sh t/t \"$@\"";
    assert!(script::parse_run_script(missing_ws).is_err());
    let cmd = "@echo off\r\n  cd /d C:\\ex\r\n  SET A=\r\n  SET B=v\r\n  \"C:\\ex\\bin\\x.exe\" \"a \\\"b\\\"\" %*\r\n";
    let i = script::parse_run_script(cmd).unwrap_or_default();
    assert_eq!(i.cwd, "C:\\ex");
    assert_eq!(i.env, vec![("B".to_string(), "v".to_string())]);
    assert_eq!(i.unset, s(&["A"]));
    assert_eq!(i.argv, s(&["C:\\ex\\bin\\x.exe", "a \"b\""]));
}

#[test]
fn parsers_survive_mutations() {
    let samples = [
        include_str!("../tests/data/src/FooTest.java"),
        include_str!("../tests/data/src/LibTest.kt"),
        include_str!("../tests/data/src/lib_test.go"),
        include_str!("../tests/data/src/test_calc.py"),
        include_str!("../tests/data/src/calc_test.cc"),
    ];
    for (n, text) in samples.iter().enumerate() {
        for m in gd_core::testutil::mutate(text, n as u64 + 1, 200) {
            for lang in [Lang::Java, Lang::Kotlin, Lang::Scala, Lang::Go, Lang::Python, Lang::Cc] {
                let entries = detect::scan(lang, &m);
                assert!(entries.len() <= m.len() + 1);
                for e in &entries {
                    let _ = filter::for_entry(lang, &e.kind, "x.py");
                }
            }
            let _ = script::parse_run_script(&m);
            let _ = argv::parse_target_list(&m);
        }
    }
}

#[test]
fn kotlin_companion_and_anonymous_objects_keep_the_enclosing_class() {
    let text = "package com.x\nclass A {\n    companion object { fun f() {} }\n    val r = object { fun g() {} }\n    class N { @Test fun n() {} }\n    @Test fun t() {}\n}\n";
    let entries = detect::scan(Lang::Kotlin, text);
    let kinds: Vec<&EntryKind> = entries.iter().map(|e| &e.kind).collect();
    assert!(kinds.contains(&&EntryKind::TestMethod { fqcn: "com.x.A$N".into(), method: "n".into() }), "{kinds:?}");
    assert!(kinds.contains(&&EntryKind::TestMethod { fqcn: "com.x.A".into(), method: "t".into() }), "{kinds:?}");
    assert!(kinds.contains(&&EntryKind::TestClass { fqcn: "com.x.A".into() }), "{kinds:?}");
}

#[test]
fn target_list_parser_splits_before_exclusions() {
    assert_eq!(
        argv::parse_target_list("//app:main //lib/... -//lib/legacy/..."),
        s(&["//app:main", "//lib/...", "-//lib/legacy/..."])
    );
    assert_eq!(argv::parse_target_list("//a/... -@r//x:y -@@r+//z"), s(&["//a/...", "-@r//x:y", "-@@r+//z"]));
    // A `-` word that is not a pattern stays part of the name.
    assert_eq!(argv::parse_target_list("//a:b -c --//d"), s(&["//a:b -c --//d"]));
    // The exclusion reaches Bazel as its own argument, after `--`.
    let req = Request::new(Mode::Test, argv::parse_target_list("//app:main //lib/... -//lib/legacy/..."));
    let a = argv::args(&req, &common());
    let sep = a.iter().position(|x| x == "--").unwrap_or(a.len());
    assert_eq!(a.get(sep + 1..), Some(&s(&["//app:main", "//lib/...", "-//lib/legacy/..."])[..]));
}

#[test]
fn unsure_targets_stay_and_methods_do_not_match_nested_entry_points() {
    let files = ["java/com/x/FooTest.java"];
    let yes = target("//java/com/x:FooTest", "java_test", &files);
    // java_test with a custom runner and no test_class: UNSURE (HG keeps it next to the YES target).
    let mut unsure = target("//java/com/x:integration", "java_test", &files);
    unsure.main_class = Some("com.x.CustomRunner".into());
    let mut no = target("//java/com/x:other", "java_test", &files);
    no.test_class = Some("com.x.Other".into());
    let entry = EntryKind::TestMethod { fqcn: "com.x.FooTest".into(), method: "testA".into() };
    let got = detect::filter_candidates(vec![&yes, &unsure, &no], &entry, "java/com/x/FooTest.java");
    assert_eq!(
        got.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(),
        ["//java/com/x:FooTest", "//java/com/x:integration"]
    );
    // A method of Outer does not match a target running Outer$Inner; the class Outer (holding Inner) does.
    let mut inner = target("//java/com/x:inner", "java_test", &["java/com/x/Outer.java"]);
    inner.test_class = Some("com.x.Outer$Inner".into());
    let mut outer = target("//java/com/x:outer", "java_test", &["java/com/x/Outer.java"]);
    outer.test_class = Some("com.x.Outer".into());
    let method = EntryKind::TestMethod { fqcn: "com.x.Outer".into(), method: "testA".into() };
    let got = detect::filter_candidates(vec![&inner, &outer], &method, "java/com/x/Outer.java");
    assert_eq!(got.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(), ["//java/com/x:outer"]);
    let class = EntryKind::TestClass { fqcn: "com.x.Outer".into() };
    assert_eq!(detect::filter_candidates(vec![&inner, &outer], &class, "java/com/x/Outer.java").len(), 2);
    // A method of Outer$Inner still matches a target running the enclosing Outer.
    let in_inner = EntryKind::TestMethod { fqcn: "com.x.Outer$Inner".into(), method: "testB".into() };
    assert_eq!(detect::filter_candidates(vec![&inner, &outer], &in_inner, "java/com/x/Outer.java").len(), 2);
}
