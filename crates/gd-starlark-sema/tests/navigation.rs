//! `definition`, `document_highlights`, `document_links`, `hover`, `signature_help` (docs/DESIGN.md §4.7.3), including
//! every label form of HG `ResolveFileTargetToVirtualFileTest` and the `ExternalRepoResolveTest` scenarios.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::string_slice)]

mod common;
use common::*;
use gd_core::TextRange;
use gd_label::{RepoMapping, RepoMode};
use gd_starlark_sema::{DefTarget, definition, document_highlights, document_links, hover, signature_help};

fn defs_at(w: &TestWorld, needle: &str, delta: u32) -> Vec<DefTarget> {
    let (p, a) = w.parse();
    definition(&p, &a, w, at(&w.text, needle, delta))
}

fn file_start(path: &str) -> DefTarget {
    DefTarget { path: path.to_string(), range: None }
}

// --- HG ResolveFileTargetToVirtualFileTest label forms ------------------------------------------------------------

fn resolve_world(extra_colliding_file: bool) -> TestWorld {
    let text = r#"java_library(name = "target")
filegroup(
    name = "refs",
    srcs = [
        "//pkg:file.bzl",
        "//pkg:subdir",
        "//pkg:nonexistent",
        "//pkg:subdir/nested.bzl",
        "//pkg/file.bzl",
        ":file.bzl",
        ":subdir",
        "subdir",
        "subdir/nested.bzl",
        "//...",
        "//pkg:target",
    ],
)
load("//pkg:target", "x")
"#;
    let mut w = TestWorld::new("pkg/BUILD.bazel", text)
        .file("MODULE.bazel", "module(name = \"test\")")
        .file("pkg/file.bzl", "")
        .file("pkg/subdir/nested.bzl", "");
    if extra_colliding_file {
        w = w.file("pkg/target", "");
    }
    w
}

#[test]
fn label_forms_of_resolve_file_target_test() {
    let w = resolve_world(false);
    let build = "/ws/pkg/BUILD.bazel";
    let name_literal = |w: &TestWorld| {
        let s = at(&w.text, "\"target\"", 1);
        Some(TextRange::new(s, s + 6))
    };
    let cases: Vec<(&str, Vec<DefTarget>)> = vec![
        ("\"//pkg:file.bzl\"", vec![file_start("/ws/pkg/file.bzl")]),
        // A directory is no target: the BUILD file (HG fallback for macro-generated targets).
        ("\"//pkg:subdir\"", vec![file_start(build)]),
        ("\"//pkg:nonexistent\"", vec![file_start(build)]),
        ("\"//pkg:subdir/nested.bzl\"", vec![file_start("/ws/pkg/subdir/nested.bzl")]),
        // `pkg/file.bzl` is not a package.
        ("\"//pkg/file.bzl\"", vec![]),
        ("\":file.bzl\"", vec![file_start("/ws/pkg/file.bzl")]),
        ("\":subdir\"", vec![file_start(build)]),
        // A directory without BUILD file is neither a file nor a package (HG: null).
        ("\"subdir\"", vec![]),
        ("\"subdir/nested.bzl\"", vec![file_start("/ws/pkg/subdir/nested.bzl")]),
        // The root package has no BUILD file.
        ("\"//...\"", vec![]),
        ("\"//pkg:target\"", vec![DefTarget { path: build.to_string(), range: name_literal(&w) }]),
    ];
    for (needle, expected) in cases {
        assert_eq!(defs_at(&w, needle, 2), expected, "{needle}");
    }
}

#[test]
fn rule_target_wins_over_colliding_file_outside_load_only() {
    let w = resolve_world(true);
    let s = at(&w.text, "\"target\"", 1);
    let rule = DefTarget { path: "/ws/pkg/BUILD.bazel".to_string(), range: Some(TextRange::new(s, s + 6)) };
    assert_eq!(defs_at(&w, "\"//pkg:target\",", 2), vec![rule]);
    // Inside load() only files count.
    assert_eq!(defs_at(&w, "load(\"//pkg:target\"", 8), vec![file_start("/ws/pkg/target")]);
}

#[test]
fn name_and_visibility_strings_do_not_navigate() {
    let w = TestWorld::new(
        "BUILD",
        "filegroup(name = \"BUILD\", visibility = [\"//visibility:public\"])\nexports_files([\"WORKSPACE\"])\n",
    )
    .file("WORKSPACE", "");
    assert!(defs_at(&w, "\"BUILD\"", 2).is_empty());
    assert!(defs_at(&w, "//visibility", 2).is_empty());
    assert_eq!(defs_at(&w, "[\"WORKSPACE\"]", 3), vec![file_start("/ws/WORKSPACE")]);
}

// --- HG ExternalRepoResolveTest (starlarkResolveTest project) --------------------------------------------------------

const SRC_BUILD: &str = r#"load("@rules_java//java:java_library.bzl", "java_library")
load(":junit_test.bzl", "kt_test")

kt_test(
    name = "SimpleKotlinTest",
    size = "large",
    srcs = ["SimpleKotlinTest.kt"],
    classname = "SimpleKotlinTest",
)

java_library(
    name = "hello",
    srcs = ["nested_src/Hello.java"],
    deps = [
        ":junit_test.bzl",
        "//src/package_with_macros:my_java_library",
    ],
)

java_library(
    name = "junit_test.bzl",
    srcs = ["//src/package_with_macros:Hello.java"],
)
"#;

const JUNIT_TEST_BZL: &str = r#"load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_test")

def kt_test(name, classname = "", deps = [], runtime_deps = [], **kwargs):
    if (classname == ""):
        classname = _guess_classname(name)
    kt_jvm_test(name = name, **kwargs)

def _guess_classname(name):
    return name
"#;

const JVM_BZL: &str = r#"load(
    "//kotlin/internal:opts.bzl",
    _kt_javac_options = "kt_javac_options",
)

kt_jvm_test = rule(implementation = _impl)
kt_javac_options = _kt_javac_options
"#;

fn external_world(doc: &str, text: &str) -> TestWorld {
    let mut w = TestWorld::new(doc, text)
        .file("MODULE.bazel", "bazel_dep(name = \"rules_kotlin\", version = \"2.0.0\")")
        .file("BUILD", "")
        .file("src/BUILD", SRC_BUILD)
        .file("src/junit_test.bzl", JUNIT_TEST_BZL)
        .file("src/SimpleKotlinTest.kt", "")
        .file("src/nested_src/Hello.java", "")
        .file("src/package_with_macros/BUILD", "load(\":macro_that_changes_name.bzl\", \"my_java_library\")\nmy_java_library(name = \"java_library\", srcs = [\"Hello.java\"])\n")
        .file("src/package_with_macros/macro_that_changes_name.bzl", "def my_java_library(name, srcs):\n    pass\n")
        .file("src/package_with_macros/Hello.java", "")
        .abs_file("/ob/external/rules_kotlin+/MODULE.bazel", "module(name = \"rules_kotlin\")")
        .abs_file("/ob/external/rules_kotlin+/kotlin/BUILD.bazel", "")
        .abs_file("/ob/external/rules_kotlin+/kotlin/jvm.bzl", JVM_BZL)
        .abs_file("/ob/external/rules_kotlin+/kotlin/internal/BUILD.bazel", "")
        .abs_file("/ob/external/rules_kotlin+/kotlin/internal/opts.bzl", "def kt_javac_options():\n    pass\n")
        .abs_file("/ob/external/rules_java+/MODULE.bazel", "module(name = \"rules_java\")")
        .abs_file("/ob/external/rules_java+/java/BUILD", "")
        .abs_file(
            "/ob/external/rules_java+/java/java_library.bzl",
            "load(\"//java/common:x.bzl\", \"y\")\n\ndef java_library(**attrs):\n    pass\n",
        );
    let mut m = RepoMapping::main_only("/ws");
    m.mode = RepoMode::Bzlmod;
    for (a, c) in [("rules_kotlin", "rules_kotlin+"), ("rules_java", "rules_java+")] {
        m.apparent_to_canonical.insert(a.to_string(), c.to_string());
        m.canonical_to_path.insert(c.to_string(), format!("/ob/external/{c}"));
    }
    w.mapping = m;
    w.output_base = Some("/ob".to_string());
    w
}

#[test]
fn external_repo_resolve_scenarios() {
    let w = external_world("src/BUILD", SRC_BUILD);
    let junit = "/ws/src/junit_test.bzl";
    let kt_test_def = TextRange::new(at(JUNIT_TEST_BZL, "kt_test(", 0), at(JUNIT_TEST_BZL, "kt_test(", 7));
    // load(":junit_test.bzl", "kt_<caret>test") → def kt_test.
    assert_eq!(defs_at(&w, "\"kt_test\"", 4), vec![DefTarget { path: junit.into(), range: Some(kt_test_def) }]);
    // java_<caret>library( → def java_library in the external repository.
    let jl = "load(\"//java/common:x.bzl\", \"y\")\n\ndef ";
    let jl_start = jl.len() as u32;
    assert_eq!(
        defs_at(&w, "java_library(\n    name = \"hello\"", 5),
        vec![DefTarget {
            path: "/ob/external/rules_java+/java/java_library.bzl".into(),
            range: Some(TextRange::new(jl_start, jl_start + 12)),
        }]
    );
    // kt_<caret>test( → def kt_test.
    assert_eq!(defs_at(&w, "kt_test(\n", 3), vec![DefTarget { path: junit.into(), range: Some(kt_test_def) }]);
    // srcs = ["nested<caret>_src/Hello.java"] → the file.
    assert_eq!(defs_at(&w, "nested_src", 6), vec![file_start("/ws/src/nested_src/Hello.java")]);
    // ":junit<caret>_test.bzl" outside load → the rule target named like the file.
    let name_lit = at(SRC_BUILD, "name = \"junit_test.bzl\"", 8);
    assert_eq!(
        defs_at(&w, "\":junit_test.bzl\",\n", 6),
        vec![DefTarget { path: "/ws/src/BUILD".into(), range: Some(TextRange::new(name_lit, name_lit + 14)) }]
    );
    // "//src/package<caret>_with_macros:my_java_library" → macro target: the BUILD file.
    assert_eq!(defs_at(&w, "my_java_library\"", 3), vec![file_start("/ws/src/package_with_macros/BUILD")]);
    // srcs = ["//src/package<caret>_with_macros:Hello.java"] → the file.
    assert_eq!(defs_at(&w, "macros:Hello.java", 2), vec![file_start("/ws/src/package_with_macros/Hello.java")]);
}

#[test]
fn external_repo_load_symbol_and_internal_label() {
    // load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm<caret>_test") → kt_jvm_test in jvm.bzl.
    let w = external_world("src/junit_test.bzl", JUNIT_TEST_BZL);
    let start = at(JVM_BZL, "kt_jvm_test = ", 0);
    assert_eq!(
        defs_at(&w, "\"kt_jvm_test\"", 7),
        vec![DefTarget {
            path: "/ob/external/rules_kotlin+/kotlin/jvm.bzl".into(),
            range: Some(TextRange::new(start, start + 11)),
        }]
    );
    // Inside the external repository, "//kotlin/internal:opts.bzl" stays in that repository.
    let mut w = external_world("BUILD", "");
    w.path = "/ob/external/rules_kotlin+/kotlin/jvm.bzl".to_string();
    w.text = JVM_BZL.to_string();
    assert_eq!(defs_at(&w, "opts.bzl", 2), vec![file_start("/ob/external/rules_kotlin+/kotlin/internal/opts.bzl")]);
    // An alias load symbol in the external file navigates through the load to opts.bzl.
    let opts_def = TextRange::new(4, 20);
    assert_eq!(
        defs_at(&w, "= _kt_javac_options", 4),
        vec![DefTarget { path: "/ob/external/rules_kotlin+/kotlin/internal/opts.bzl".into(), range: Some(opts_def) }]
    );
}

// --- identifiers, structs, named arguments, overrides ---------------------------------------------------------------

#[test]
fn assignment_references_of_hg_test_data() {
    for file in ["AssignmentReference.bzl", "TupleAssignmentReference.bzl", "ParenthesizedTupleAssignmentReference.bzl"]
    {
        let text = std::fs::read_to_string(third_party(&format!("testdata/files/references/{file}"))).unwrap();
        let w = TestWorld::new("test.bzl", &text);
        let (p, a) = w.parse();
        let usage = text.rfind("foo").unwrap() as u32;
        let defs = definition(&p, &a, &w, usage + 1);
        assert_eq!(
            defs,
            vec![DefTarget {
                path: w.path.clone(),
                range: Some(TextRange::new(text.find("foo").unwrap() as u32, text.find("foo").unwrap() as u32 + 3))
            }],
            "{file}"
        );
    }
}

#[test]
fn named_arguments_resolve_to_parameters_or_kwargs() {
    let text = std::fs::read_to_string(third_party("testdata/files/references/ArgumentReference.bzl")).unwrap();
    let w = TestWorld::new("test.bzl", &text);
    let defs = defs_at(&w, "foo = 4", 1);
    assert_eq!(defs[0].range.unwrap().start, at(&text, "foo,", 0));
    let defs = defs_at(&w, "bar = 2", 1);
    assert_eq!(defs[0].range.unwrap().start, at(&text, "bar)", 0));
    let text =
        std::fs::read_to_string(third_party("testdata/files/references/KeywordVariadicArgumentReference.bzl")).unwrap();
    let w = TestWorld::new("test.bzl", &text);
    let defs = defs_at(&w, "bar = 2", 1);
    assert_eq!(defs[0].range.unwrap().start, at(&text, "kwargs", 0));
}

#[test]
fn module_override_navigates_to_bazel_dep() {
    let text = "bazel_dep(name = \"dep\", version=\"1.2.3\")\narchive_override(module_name = \"dep\")\n";
    let w = TestWorld::new("MODULE.bazel", text);
    let defs = defs_at(&w, "archive_override", 7);
    assert_eq!(defs.len(), 1);
    assert_eq!(range_text(text, defs[0].range.unwrap()), "bazel_dep(name = \"dep\", version=\"1.2.3\")");
    let w = TestWorld::new("MODULE.bazel", "archive_override(module_name = \"dep\")\n");
    assert!(defs_at(&w, "archive_override", 7).is_empty());
}

#[test]
fn struct_fields_resolve() {
    let text = "def _impl():\n    pass\ns = struct(impl = _impl, n = 1)\ns.impl()\ns.n\n";
    let w = TestWorld::new("defs.bzl", text);
    assert_eq!(defs_at(&w, "s.impl", 3)[0].range.unwrap().start, at(text, "_impl", 0));
    assert_eq!(defs_at(&w, "s.n", 2)[0].range.unwrap(), TextRange::new(at(text, "n = 1", 0), at(text, "n = 1", 1)));
}

#[test]
fn glob_callee_navigates_to_matched_files() {
    let w = TestWorld::new("pkg/BUILD", "filegroup(name = \"x\", srcs = glob([\"*.txt\"]))\n")
        .file("pkg/a.txt", "")
        .file("pkg/b.txt", "")
        .file("pkg/c.cc", "");
    let defs = defs_at(&w, "glob", 1);
    let paths: Vec<&str> = defs.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(paths, vec!["/ws/pkg/a.txt", "/ws/pkg/b.txt"]);
}

// --- highlights and links -----------------------------------------------------------------------------------------

#[test]
fn highlights_cover_bindings_and_reads_of_one_symbol() {
    let text = "x = 1\ndef f(x):\n    return x\nx = x + 1\nprint(x)\n";
    let w = TestWorld::new("a.bzl", text);
    let (p, a) = w.parse();
    let hl = document_highlights(&p, &a, 0);
    let got: Vec<(u32, bool)> = hl.iter().map(|(r, wr)| (r.start, *wr)).collect();
    // The parameter `x` and its use are another symbol.
    assert_eq!(got, vec![(0, true), (29, true), (33, false), (45, false)]);
    let param = document_highlights(&p, &a, at(text, "f(x", 2));
    assert_eq!(param.iter().map(|(r, _)| r.start).collect::<Vec<_>>(), vec![12, 27]);
    assert!(document_highlights(&p, &a, at(text, "1\n", 0)).is_empty());
}

#[test]
fn document_links_point_at_files() {
    let text = "load(\":defs.bzl\", \"x\")\nfilegroup(name = \"a.txt\", srcs = [\"a.txt\", \":b\", \"missing.txt\", \"sub/c.txt\"])\n";
    let w =
        TestWorld::new("pkg/BUILD", text).file("pkg/defs.bzl", "x = 1").file("pkg/a.txt", "").file("pkg/sub/c.txt", "");
    let (p, _) = w.parse();
    let links = document_links(&p, &w);
    let got: Vec<(&str, &str)> = links.iter().map(|(r, path)| (range_text(text, *r), path.as_str())).collect();
    assert_eq!(
        got,
        vec![(":defs.bzl", "/ws/pkg/defs.bzl"), ("a.txt", "/ws/pkg/a.txt"), ("sub/c.txt", "/ws/pkg/sub/c.txt")]
    );
}

// --- hover and signature help ------------------------------------------------------------------------------------

#[test]
fn hover_on_builtin_function_and_parameter() {
    let text = "cc_library(\n    name = \"x\",\n    srcs = [],\n)\n";
    let w = TestWorld::new("BUILD", text).real_builtins("9.3.0");
    let (p, a) = w.parse();
    let h = hover(&p, &a, &w, 2).unwrap();
    assert!(h.markdown.starts_with("```starlark\ncc_library("), "{}", h.markdown);
    assert_eq!(h.range, Some(TextRange::new(0, 10)));
    let h = hover(&p, &a, &w, at(text, "srcs", 1)).unwrap();
    assert!(h.markdown.contains("Parameter of `cc_library`"), "{}", h.markdown);
}

#[test]
fn hover_on_user_def_and_label() {
    let defs = "def my_macro(name, srcs = []):\n    \"\"\"Builds things.\n\n    More text.\n    \"\"\"\n    pass\n";
    let text = "load(\":defs.bzl\", \"my_macro\")\nmy_macro(name = \"a\")\nfilegroup(name = \"b\", srcs = [\":a\"])\n";
    let w = TestWorld::new("pkg/BUILD", text).file("pkg/defs.bzl", defs);
    let (p, a) = w.parse();
    let h = hover(&p, &a, &w, at(text, "my_macro(name", 2)).unwrap();
    assert_eq!(h.markdown, "```starlark\ndef my_macro(name, srcs = [])\n```\n\nBuilds things.\n\nMore text.");
    let h = hover(&p, &a, &w, at(text, "\":a\"", 2)).unwrap();
    assert!(h.markdown.contains("my_macro(name = \"a\")"), "{}", h.markdown);
    assert!(h.markdown.contains("`my_macro` in `/ws/pkg/BUILD`"), "{}", h.markdown);
    let h = hover(&p, &a, &w, at(text, "\"my_macro\"", 2)).unwrap();
    assert!(h.markdown.contains("def my_macro"), "{}", h.markdown);
}

#[test]
fn signature_help_for_builtins_and_defs() {
    let text = "def f(a, b = 1, *args, c, **kw):\n    pass\nf(1, c = 2, )\ncc_library(name = \"x\", srcs = [])\n";
    let w = TestWorld::new("BUILD", text).real_builtins("9.3.0");
    let (p, a) = w.parse();
    let s = signature_help(&p, &a, &w, at(text, "f(1", 2)).unwrap();
    assert_eq!(s.label, "f(a, b = 1, *args, c, **kw)");
    assert_eq!(s.active_param, Some(0));
    let s = signature_help(&p, &a, &w, at(text, "c = 2", 1)).unwrap();
    assert_eq!(s.active_param, Some(3));
    let s = signature_help(&p, &a, &w, at(text, ", )", 2)).unwrap();
    assert_eq!(s.active_param, None, "a slot after a keyword argument is not positional");
    let s = signature_help(&p, &a, &w, at(text, "srcs = []", 1)).unwrap();
    assert!(s.label.starts_with("cc_library("));
    let active = s.active_param.unwrap() as usize;
    assert_eq!(s.params[active].0, "srcs=[]");
    assert!(signature_help(&p, &a, &w, 0).is_none());
}
