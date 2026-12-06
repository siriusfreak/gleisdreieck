use super::*;
use crate::paths::Place;
use crate::reduce::{DepKind, DepSummary, JarSummary, JvmSummary};

fn t(label: &str, kind: &str, deps: &[(&str, DepKind)]) -> InfoSummary {
    InfoSummary {
        label: label.into(),
        kind: kind.into(),
        external: !label.starts_with("//"),
        deps: deps.iter().map(|(l, k)| DepSummary { label: (*l).into(), kind: *k }).collect(),
        ..Default::default()
    }
}

fn set(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn bep(v: &[&str]) -> Roots {
    Roots::Bep(v.iter().map(|s| s.to_string()).collect())
}

use DepKind::{Compile as C, ExportedCompile as X, Other as O, Runtime as R};

/// app → lib (compile) → util (compile) → base (exported); app → rt (runtime); lib → jdk (toolchain);
/// app → missing (not in the graph); test → app.
fn sample() -> TargetGraph {
    TargetGraph::new(
        vec![
            t("//app:app", "java_binary", &[("//lib:lib", C), ("//rt:rt", R), ("//missing:x", C)]),
            t("//lib:lib", "java_library", &[("//util:util", C), ("@@rules_java+//toolchains:jdk", O)]),
            t("//util:util", "java_library", &[("//base:base", X)]),
            t("//base:base", "java_library", &[]),
            t("//rt:rt", "java_library", &[("//rtdep:rtdep", C)]),
            t("//rtdep:rtdep", "java_library", &[]),
            t("@@rules_java+//toolchains:jdk", "java_runtime", &[]),
            t("//app:test", "java_test", &[("//app:app", C)]),
        ],
        bep(&["//app:app", "//app:test", "//.bazelbsp/config:module_container", "//not:built"]),
    )
}

#[test]
fn imported_depths() {
    let g = sample();
    assert_eq!(g.roots(), ["//app:app", "//app:test"]);
    assert_eq!(g.imported(0), set(&["//app:app", "//app:test"]));
    assert_eq!(g.imported(1), set(&["//app:app", "//app:test", "//lib:lib"]));
    assert_eq!(g.imported(2), set(&["//app:app", "//app:test", "//lib:lib", "//util:util"]));
    // exported deps are followed like compile deps
    assert_eq!(g.imported(3), set(&["//app:app", "//app:test", "//lib:lib", "//util:util", "//base:base"]));
    assert_eq!(g.imported(100), g.imported(3));
    // < 0: unbounded over every dep kind (runtime, toolchain), as HG
    assert_eq!(
        g.imported(-1),
        set(&[
            "//app:app",
            "//app:test",
            "//lib:lib",
            "//util:util",
            "//base:base",
            "//rt:rt",
            "//rtdep:rtdep",
            "@@rules_java+//toolchains:jdk"
        ])
    );
}

#[test]
fn imported_shortest_depth_wins() {
    // a → b → c → d and a → d directly: with depth 1 d is imported through the direct edge; with depth 2 c too.
    let g = TargetGraph::new(
        vec![
            t("//a:a", "x", &[("//b:b", C), ("//d:d", C)]),
            t("//b:b", "x", &[("//c:c", C)]),
            t("//c:c", "x", &[("//d:d", C)]),
            t("//d:d", "x", &[("//e:e", C)]),
            t("//e:e", "x", &[("//a:a", C)]), // cycle back to the root
        ],
        bep(&["//a:a"]),
    );
    assert_eq!(g.imported(1), set(&["//a:a", "//b:b", "//d:d"]));
    assert_eq!(g.imported(2), set(&["//a:a", "//b:b", "//c:c", "//d:d", "//e:e"]));
    assert_eq!(g.imported(-1).len(), 5);
    let empty = TargetGraph::new(vec![], bep(&[]));
    assert!(empty.imported(-1).is_empty() && empty.is_empty());
}

#[test]
fn roots_and_aspect_targets() {
    let g = TargetGraph::new(
        vec![
            t("@@//a:a", "x", &[("//.bazelbsp/config:module_container", C), ("//sub/.bazelbsp/x:y", C)]),
            t("//.bazelbsp/config:module_container", "x", &[]),
            t("//sub/.bazelbsp/intellij:x", "x", &[]),
            t("@@r+//.bazelbsp:kept", "x", &[]),
            t("//a", "x", &[]),
        ],
        bep(&["@@//a:a", "//a", "//sub/.bazelbsp/intellij:x"]),
    );
    // `@@//a:a` and `//a` are the same label (display form `//a:a`): merged.
    assert_eq!(g.len(), 2);
    assert!(g.get("//.bazelbsp/config:module_container").is_none());
    assert!(g.get("@@r+//.bazelbsp:kept").is_some());
    assert!(g.get("//a:a").unwrap().deps.is_empty());
    assert_eq!(g.get("@@//a:a").unwrap().label, "//a:a");
    assert_eq!(g.roots(), ["//a:a"]);
}

#[test]
fn macro_target_behind_alias_root() {
    // `//pkg:tool` is an alias root (no info); the macro `tool` generated `//pkg:tool_impl`.
    let mut impl_ = t("//pkg:tool_impl", "java_binary", &[]);
    impl_.generator_name = Some("tool".into());
    let mut other = t("//pkg:helper", "java_library", &[]);
    other.generator_name = Some("lib".into()); // generator `//pkg:lib` is in the graph → nothing to link
    let lib = t("//pkg:lib", "java_library", &[]);
    let g = TargetGraph::new(vec![impl_, other, lib], bep(&["//pkg:tool", "//pkg:lib"]));
    assert_eq!(g.roots(), ["//pkg:lib", "//pkg:tool_impl"]);
}

fn jar(path: &str) -> JvmSummary {
    JvmSummary { jars: vec![JarSummary { class_jar: Some(path.into()), ..Default::default() }], ..Default::default() }
}

#[test]
fn same_label_infos_are_merged() {
    let mut target = t("//tools:stamp", "genrule", &[("//a:a", C)]);
    target.srcs = vec![Place::Workspace("tools/stamp.sh".into())];
    target.jvm = Some(jar("/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin/tools/stamp.jar"));
    let mut exec = t("//tools:stamp", "genrule", &[("//a:a", C), ("//b:b", O)]);
    exec.srcs = vec![Place::Workspace("tools/stamp.sh".into()), Place::Workspace("tools/extra.sh".into())];
    exec.jvm = Some(jar("/ob/execroot/_main/bazel-out/darwin_arm64-opt-exec-ST-1234/bin/tools/stamp.jar"));
    exec.executable = true;
    exec.python = Some(Default::default());
    for summaries in [vec![target.clone(), exec.clone()], vec![exec.clone(), target.clone()]] {
        let g = TargetGraph::new(summaries, bep(&["//tools:stamp"]));
        assert_eq!(g.len(), 1);
        let s = g.get("//tools:stamp").unwrap();
        // the target configuration wins for jars, whatever the order
        assert_eq!(s.jvm, target.jvm);
        assert_eq!(s.deps.len(), 2);
        assert_eq!(s.srcs.len(), 2);
        assert!(s.executable);
        assert!(s.python.is_some());
    }
    // Two infos without outputs (same configuration, two output directories): the first wins, gaps are filled.
    let mut a = t("@@rules_cc+//cc:tc", "", &[]);
    a.tags = vec![];
    let mut b = t("@@rules_cc+//cc:tc", "cc_toolchain_alias", &[]);
    b.tags = vec!["x".into()];
    b.build_file = Some("/ob/external/rules_cc+/cc/BUILD".into());
    let g = TargetGraph::new(vec![a, b], bep(&[]));
    let s = g.get("@@rules_cc+//cc:tc").unwrap();
    assert_eq!(s.kind, "cc_toolchain_alias");
    assert_eq!(s.tags, vec!["x"]);
    assert!(s.build_file.is_some());
}

#[test]
fn executables() {
    let g = TargetGraph::new(
        vec![
            t("//lib:lib", "java_library", &[]),
            t("//lib:lib_test", "java_test", &[("//lib:lib", C)]),
            t("//lib:other_bin", "java_binary", &[("//lib:lib", C)]),
            t("//app:app", "java_binary", &[("//lib:lib", C)]),
            t("//core:core", "java_library", &[]),
            t("//mid:mid", "java_library", &[("//core:core", C)]),
            t("//mid2:mid2", "java_library", &[("//core:core", R)]),
            t("//x:bin1", "java_binary", &[("//mid:mid", C)]),
            t("//x:bin2", "java_binary", &[("//mid:mid", C)]),
            t("//y:test1", "sh_test", &[("//mid2:mid2", C)]),
            t("//y:tool", "genrule", &[("//mid2:mid2", C)]),
            t("//z:runner", "custom_rule", &[("//mid2:mid2", C)]),
        ]
        .into_iter()
        .map(|mut s| {
            if s.label == "//z:runner" {
                s.executable = true; // executable_info promotes a custom rule
            }
            s
        })
        .collect(),
        bep(&[]),
    );
    // runnable itself
    assert_eq!(g.executables_for("//app:app", 5), vec!["//app:app"]);
    // same-package runnable dependents are preferred (//app:app is in another package)
    assert_eq!(g.executables_for("//lib:lib", 5), vec!["//lib:lib_test", "//lib:other_bin"]);
    // transitive through dependents of other packages
    assert_eq!(g.executables_for("@@//core:core", 5), vec!["//x:bin1", "//x:bin2", "//y:test1", "//z:runner"]);
    // cap
    assert_eq!(g.executables_for("//core:core", 2).len(), 2);
    assert_eq!(g.executables_for("//unknown:x", 5), Vec::<String>::new());
    assert_eq!(g.executables_for("//y:tool", 5), Vec::<String>::new());
    assert_eq!(g.rdeps("//core:core"), ["//mid2:mid2", "//mid:mid"]);
    assert!(g.rdeps("//x:bin1").is_empty());
    assert_eq!(g.rdeps("@@//core:core"), ["//mid2:mid2", "//mid:mid"]);
}

#[test]
fn executables_cycles_and_long_chains() {
    let mut v = vec![
        t("//a:a", "lib", &[("//b:b", C)]),
        t("//b:b", "lib", &[("//a:a", C)]),
        t("//c:c", "sh_binary", &[("//b:b", C)]),
    ];
    // a 20 000-long chain must not overflow the stack
    for i in 0..20_000 {
        v.push(t(&format!("//chain{i}:t"), "lib", &[(&format!("//chain{}:t", i + 1), C)]));
    }
    v.push(t("//chain20000:t", "lib", &[]));
    v.push(t("//top:bin", "go_binary", &[("//chain0:t", C)]));
    let g = TargetGraph::new(v, bep(&[]));
    assert_eq!(g.executables_for("//a:a", 5), vec!["//c:c"]);
    assert_eq!(g.executables_for("//chain20000:t", 5), vec!["//top:bin"]);
}

#[test]
fn unknown_repos() {
    let g = TargetGraph::new(
        vec![
            t(
                "//a:a",
                "x",
                &[
                    ("@@maven+//:guava", C),
                    ("@@local_lib+//x:y", C),
                    ("@@bazel_tools//tools:z", O),
                    ("@apparent//:x", C),
                ],
            ),
            t("@@known_remote+//:r", "x", &[("@@zeta+//:z", C)]),
            t("@@local_lib+//x:y", "x", &[]),
            t("@@//b:b", "x", &[]),
        ],
        bep(&["//a:a"]),
    );
    let mut m = gd_label::RepoMapping::main_only("/ws");
    m.mode = gd_label::RepoMode::Bzlmod;
    m.local_repos.insert("local_lib+".into());
    m.canonical_to_path.insert("known_remote+".into(), "/ob/external/known_remote+".into());
    assert_eq!(g.unknown_repos(&m), vec!["maven+", "zeta+"]);
    m.mode = gd_label::RepoMode::Workspace;
    assert!(g.unknown_repos(&m).is_empty());
}

#[test]
fn accessors() {
    let g = sample();
    assert_eq!(g.len(), 8);
    assert!(!g.is_empty());
    assert_eq!(g.iter().count(), 8);
    assert!(g.iter().map(|s| &s.label).is_sorted());
    assert!(g.get("//lib").is_some());
    let (summaries, roots) = g.into_parts();
    assert_eq!(summaries.len(), 8);
    assert_eq!(roots, vec!["//app:app", "//app:test"]);
}

#[test]
fn input_order_does_not_matter() {
    let mut v: Vec<InfoSummary> = (0..500).map(|i| t(&format!("//p{}:t{i}", i % 17), "java_library", &[])).collect();
    for i in 0..500usize {
        let j = (i * 7919) % 500;
        v.swap(i, j);
    }
    let shuffled = TargetGraph::new(v.clone(), bep(&["//p0:t0"]));
    v.sort_by(|a, b| a.label.cmp(&b.label));
    let sorted = TargetGraph::new(v, bep(&["//p0:t0"]));
    assert_eq!(shuffled, sorted);
    assert!(shuffled.iter().map(|s| &s.label).is_sorted());
    assert_eq!(shuffled.len(), 500);
}

#[test]
fn duplicate_edges_and_self_edges() {
    // the same dep as runtime and compile: one edge, followed at bounded depth (compile wins)
    let g = TargetGraph::new(
        vec![
            t("//a:a", "x", &[("//b:b", R), ("//b:b", C), ("//a:a", C)]),
            t("//b:b", "x", &[("//c:c", R)]),
            t("//c:c", "x", &[]),
        ],
        bep(&["//a:a"]),
    );
    assert_eq!(g.imported(1), set(&["//a:a", "//b:b"]));
    assert_eq!(g.imported(5), set(&["//a:a", "//b:b"]));
    assert_eq!(g.imported(-1), set(&["//a:a", "//b:b", "//c:c"]));
    assert_eq!(g.rdeps("//b:b"), ["//a:a"]);
    assert!(g.rdeps("//a:a").is_empty(), "self edges are dropped");
}
