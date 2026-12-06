use super::*;
use crate::graph::{Roots, TargetGraph};
use crate::paths::Place;
use crate::reduce::{DepKind, DepSummary, GoSummary, JarSummary, JvmSummary, PySummary};

fn t(label: &str, kind: &str) -> InfoSummary {
    InfoSummary {
        label: label.into(),
        kind: kind.into(),
        external: !label.starts_with("//"),
        build_file: label.strip_prefix("//").map(|r| {
            let pkg = r.split(':').next().unwrap_or("");
            if pkg.is_empty() { "BUILD".to_string() } else { format!("{pkg}/BUILD") }
        }),
        ..Default::default()
    }
}

fn dep(l: &str, kind: DepKind) -> DepSummary {
    DepSummary { label: l.into(), kind }
}

fn graph() -> TargetGraph {
    let mut lib = t("//java:lib", "java_library");
    lib.srcs = vec![
        Place::Workspace("java/Lib.java".into()),
        Place::Output("/ob/execroot/_main/bazel-out/k8/bin/java/Gen.java".into()),
    ];
    lib.deps = vec![
        dep("@@maven+//:guava", DepKind::Compile),
        dep("@@rules_java+//toolchains:tc", DepKind::Other),
        dep("//java:rt", DepKind::Runtime),
        dep("//java:rt", DepKind::Compile),
    ];
    lib.jvm = Some(JvmSummary::default());
    lib.tags = vec!["manual".into()];
    let mut bin = t("//java:bin", "java_binary");
    bin.deps = vec![dep("//java:lib", DepKind::Compile)];
    bin.jvm = Some(JvmSummary { main_class: Some("a.Main".into()), ..Default::default() });
    let mut kt = t("//kotlin:test", "kt_jvm_test");
    kt.jvm = Some(JvmSummary { test_class: Some("a.T".into()), kotlin: true, ..Default::default() });
    kt.executable = true;
    let mut custom = t("//tools:hello", "script_binary_rule");
    custom.executable = true;
    custom.srcs = vec![Place::Workspace("tools/hello.sh".into())];
    let mut py = t("//python:main", "py_binary");
    py.python = Some(PySummary { main_file: Some("python/main.py".into()), ..Default::default() });
    py.srcs = vec![Place::Workspace("python/main.py".into())];
    let mut pylib = t("//python:lib", "py_library");
    pylib.python = Some(PySummary { main_file: Some("python/lib.py".into()), ..Default::default() });
    let mut go = t("//go:lib", "go_library");
    go.go = Some(GoSummary { importpath: Some("x".into()), ..Default::default() });
    let mut guava = t("@@maven+//:guava", "jvm_import");
    guava.jvm = Some(JvmSummary {
        jars: vec![JarSummary { class_jar: Some("/x.jar".into()), ..Default::default() }],
        ..Default::default()
    });
    let root = t("//:root", "filegroup");
    TargetGraph::new(
        vec![lib, bin, kt, custom, py, pylib, go, guava, t("//java:rt", "java_library"), root],
        Roots::Bep(vec![]),
    )
}

fn all(g: &TargetGraph) -> BTreeSet<String> {
    g.iter().map(|s| s.label.clone()).collect()
}

/// Fake BuildIndex: BUILD.bazel everywhere except `java/` (BUILD) and `tools/` (unknown); a bare name for `python`.
fn build_file_in(dir: &str) -> Option<String> {
    match dir {
        "java" => Some("java/BUILD".into()),
        "tools" => None,
        "python" => Some("BUILD.bazel".into()),
        "" => Some("BUILD.bazel".into()),
        d => Some(format!("{d}/BUILD.bazel")),
    }
}

#[test]
fn summaries_from_graph() {
    let g = graph();
    let idx = index_from_graph(&g, &all(&g), &build_file_in);
    assert_eq!(idx.targets.len(), 10);
    assert!(idx.targets.iter().all(|t| t.source == IndexSource::Aspect));

    let lib = idx.get("//java:lib").unwrap();
    assert_eq!(lib.kind, "java_library");
    assert_eq!(lib.srcs, vec!["java/Lib.java"]);
    assert_eq!(lib.build_file.as_deref(), Some("java/BUILD"));
    assert_eq!(lib.build_line, None);
    assert_eq!(lib.tags, vec!["manual"]);
    assert_eq!(lib.langs, vec![Lang::Java]);
    assert!(!lib.is_runnable() && !lib.external);
    // deps: compile/exported/runtime, no toolchain/tool edges, no duplicates
    assert_eq!(idx.deps_of("//java:lib"), ["@@maven+//:guava", "//java:rt"]);

    let bin = idx.get("//java:bin").unwrap();
    assert!(bin.is_executable && !bin.is_test);
    assert_eq!(bin.main_class.as_deref(), Some("a.Main"));
    let kt = idx.get("//kotlin:test").unwrap();
    assert!(kt.is_test && !kt.is_executable, "tests stay tests");
    assert_eq!(kt.langs, vec![Lang::Kotlin, Lang::Java]);
    assert_eq!(kt.test_class.as_deref(), Some("a.T"));
    assert_eq!(kt.build_file.as_deref(), Some("kotlin/BUILD.bazel"));
    let hello = idx.get("//tools:hello").unwrap();
    assert!(hello.is_executable, "executable_info promotes a custom rule");
    assert_eq!(hello.langs, vec![Lang::Shell]);
    assert_eq!(hello.build_file, None, "unknown BUILD file → left to the query location");
    let py = idx.get("//python:main").unwrap();
    assert_eq!(py.main_file.as_deref(), Some("python/main.py"));
    assert_eq!(py.build_file.as_deref(), Some("python/BUILD.bazel"));
    assert_eq!(py.langs, vec![Lang::Python]);
    assert_eq!(idx.get("//python:lib").unwrap().main_file, None, "libraries have no main file");
    assert_eq!(idx.get("//go:lib").unwrap().langs, vec![Lang::Go]);
    let guava = idx.get("@@maven+//:guava").unwrap();
    assert!(guava.external);
    assert_eq!(guava.build_file, None);
    assert_eq!(guava.langs, vec![Lang::Java]);
    assert_eq!(idx.get("//:root").unwrap().build_file.as_deref(), Some("BUILD.bazel"));

    // lookups work on the unfinished index too (fallback)
    assert_eq!(idx.targets_for_file("java/Lib.java").len(), 1);
    let ex: Vec<&str> = idx.executables_for_file("java/Lib.java").iter().map(|t| t.label.as_str()).collect();
    assert_eq!(ex, vec!["//java:bin"]);
}

#[test]
fn only_imported_targets() {
    let g = graph();
    let imported: BTreeSet<String> =
        ["//java:lib", "//java:bin", "//not:in_graph"].iter().map(|s| s.to_string()).collect();
    let idx = index_from_graph(&g, &imported, &|_| None);
    let labels: Vec<&str> = idx.targets.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(labels, vec!["//java:bin", "//java:lib"]);
    assert!(idx.targets.iter().all(|t| t.build_file.is_none()));
    assert!(index_from_graph(&g, &BTreeSet::new(), &build_file_in).targets.is_empty());
}

#[test]
fn merge_over_query_index() {
    // The query knows the BUILD line; the aspect knows the real kind flags and languages.
    let mut q = TargetIndex::default();
    let mut qt = TargetSummary::new("//tools:hello", "script_binary_rule", IndexSource::Query);
    qt.build_file = Some("tools/BUILD.bazel".into());
    qt.build_line = Some(12);
    q.targets.push(qt);
    q.finish();
    let g = graph();
    let aspect = index_from_graph(&g, &all(&g), &build_file_in);
    q.merge(aspect);
    let t = q.get("//tools:hello").unwrap();
    assert_eq!(t.source, IndexSource::Aspect);
    assert_eq!(t.build_file.as_deref(), Some("tools/BUILD.bazel"));
    assert_eq!(t.build_line, Some(12));
    assert!(t.is_executable);
}

#[test]
fn odd_build_file_answers() {
    let g = graph();
    for (answer, want) in [
        (Some("/abs/BUILD".to_string()), None),
        (Some("  ".to_string()), None),
        (Some("./java/BUILD.bazel".to_string()), Some("java/BUILD.bazel")),
    ] {
        let idx = index_from_graph(&g, &all(&g), &|_| answer.clone());
        assert_eq!(idx.get("//java:lib").unwrap().build_file.as_deref(), want);
    }
}

/// Review finding (memory): the aspect index is only ever merged, so it must not carry lookup maps from S8b to the
/// S9 merge. The maps are private to gd-index; their `Debug` form shows whether they were built. The memory test
/// (`tests/memory.rs`) bounds the retained size.
#[test]
fn aspect_index_is_not_finished_but_merges_and_looks_up() {
    let g = graph();
    let aspect = index_from_graph(&g, &all(&g), &build_file_in);
    assert!(format!("{aspect:?}").contains("built_for: None"), "lookup maps must not be built");
    // sorted by label without finish()
    let labels: Vec<&str> = aspect.targets.iter().map(|t| t.label.as_str()).collect();
    let mut sorted = labels.clone();
    sorted.sort_unstable();
    assert_eq!(labels, sorted);
    // finishing it changes nothing but the maps
    let mut finished = aspect.clone();
    finished.finish();
    assert_eq!(finished, aspect);
    assert_eq!(finished.targets, aspect.targets);
    assert_eq!(finished.deps, aspect.deps);
    // merged into an empty index (no query index): the result is finished and answers lookups
    let mut idx = TargetIndex::default();
    idx.merge(aspect);
    assert!(!format!("{idx:?}").contains("built_for: None"), "merge finishes the destination");
    let ex: Vec<&str> = idx.executables_for_file("java/Lib.java").iter().map(|t| t.label.as_str()).collect();
    assert_eq!(ex, vec!["//java:bin"]);
}
