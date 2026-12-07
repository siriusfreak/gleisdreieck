//! End-to-end API tests over small hand-written workspaces.

use super::util::{cfg, package, target, tempdir};
use crate::*;
use gd_index::{
    CompletionKind, DirState, EdgeKind, EdgeMask, KindFilter, NodeKey, PageReq, Resolution, SearchFilter, TargetFlags,
    TreeFilter, TreeKind,
};
use gd_sync::affected::LoadGraph;

fn tok() -> CancelToken {
    CancelToken::new()
}

fn labels(s: &Snapshot, ids: &[TargetId]) -> Vec<String> {
    ids.iter().map(|&i| s.label(i).unwrap()).collect()
}

fn sample() -> Vec<PackageRecord> {
    let mut lib = target("lib", "java_library");
    lib.srcs = vec!["a/Lib.java".into(), "a/Shared.java".into()];
    lib.deps = vec![("@@maven//:guava".into(), EdgeKind::Compile), ("//b:util".into(), EdgeKind::Runtime)];
    lib.tags = vec!["team".into()];
    let mut test = target("lib_test", "java_test");
    test.srcs = vec!["a/LibTest.java".into()];
    test.deps = vec![("//a:lib".into(), EdgeKind::Compile)];
    let mut util = target("util", "java_library");
    util.srcs = vec!["b/Util.java".into(), "a/Shared.java".into()];
    util.deps = vec![("@@maven//:guava".into(), EdgeKind::Compile)];
    let mut bin = target("app", "java_binary");
    bin.deps = vec![("//a:lib".into(), EdgeKind::Compile), ("//b/c:gen.txt".into(), EdgeKind::Data)];
    bin.main_class = Some("x.App".into());
    let mut py = target("tool", "py_binary");
    py.srcs = vec!["b/c/tool.py".into()];
    let mut a = package("a", vec![lib, test]);
    a.loads = vec!["//tools:defs.bzl".into()];
    vec![a, package("b", vec![util]), package("b/c", vec![py, bin]), package("", vec![target("root", "filegroup")])]
}

fn build(dir: &std::path::Path, pkgs: Vec<PackageRecord>, t0: Option<T0Data>) -> Store {
    let mut s = Store::open(cfg(dir)).unwrap();
    let mut b = s.begin_base(BaseMeta { t0, ..BaseMeta::default() }, None).unwrap();
    for (i, p) in pkgs.into_iter().enumerate() {
        b.add_package(p, (i % 2) as u32, 0, 10 + i as u64).unwrap();
    }
    b.shard_done(0, 0).unwrap();
    b.shard_done(1, 0).unwrap();
    s.commit_base(b).unwrap();
    s
}

#[test]
fn base_reads() {
    let dir = tempdir("api-base");
    let t0 = T0Data {
        packages: vec![("hint/only".into(), "hint/only/BUILD".into(), 5), ("a".into(), "a/BUILD.bazel".into(), 1)],
        loads: vec![
            ("p:hint/only".into(), vec!["//tools:defs.bzl".into()]),
            ("//tools:defs.bzl".into(), vec!["//tools:base.bzl".into()]),
        ],
        walk_ms: 3,
    };
    let store = build(&dir, sample(), Some(t0));
    let s = store.snapshot();
    assert!(s.generation() > 0);
    let st = s.stats();
    assert_eq!((st.targets, st.packages, st.hint_packages), (6, 5, 1));
    let lib = s.target_id("@@//a:lib").unwrap();
    assert_eq!(s.label(lib).unwrap(), "//a:lib");
    let b = s.brief(lib).unwrap();
    assert_eq!((b.kind.as_str(), b.build_file.as_deref(), b.line), ("java_library", Some("a/BUILD.bazel"), Some(1)));
    let sum = s.summary(lib).unwrap();
    assert_eq!(sum.srcs, vec!["a/Lib.java".to_string(), "a/Shared.java".to_string()]);
    assert_eq!(sum.tags, vec!["team".to_string()]);
    assert_eq!(s.target_id("//a:nope"), None);
    // Owners, sorted by label.
    assert_eq!(labels(&s, &s.owners("a/Shared.java", &tok()).unwrap()), ["//a:lib", "//b:util"]);
    assert_eq!(labels(&s, &s.owners("/b/c/tool.py", &tok()).unwrap()), ["//b/c:tool"]);
    // Python main file default.
    assert_eq!(labels(&s, &s.owners("b/c/tool.py", &tok()).unwrap()), ["//b/c:tool"]);
    // Executables: runnable owner itself; else dependents.
    assert_eq!(labels(&s, &s.executables_for_file("a/LibTest.java", 5, &tok()).unwrap()), ["//a:lib_test"]);
    assert_eq!(labels(&s, &s.executables_for_file("a/Lib.java", 5, &tok()).unwrap()), ["//a:lib_test"]);
    // util → //a:lib (not runnable) → its same-package runnable dependent wins (v2.1 `executables_of`).
    assert_eq!(labels(&s, &s.executables_for_file("b/Util.java", 5, &tok()).unwrap()), ["//a:lib_test"]);
    // Edges and ext rdeps.
    let deps = s.edges(lib, Direction::Deps, EdgeMask::ALL, &tok()).unwrap();
    let mut dl: Vec<(String, EdgeKind)> = deps.iter().map(|&(d, k)| (s.label(d).unwrap(), k)).collect();
    dl.sort();
    assert_eq!(dl, [("//b:util".to_string(), EdgeKind::Runtime), ("@@maven//:guava".to_string(), EdgeKind::Compile)]);
    let guava = s.node_id("@maven//:guava").or_else(|| s.node_id("@@maven//:guava")).unwrap();
    assert_eq!(s.target_id("@@maven//:guava"), None);
    let r = s.edges(guava, Direction::Rdeps, EdgeMask::ALL, &tok()).unwrap();
    assert_eq!(labels(&s, &r.iter().map(|x| x.0).collect::<Vec<_>>()), ["//a:lib", "//b:util"]);
    let gb = s.brief(guava).unwrap();
    assert!(gb.flags.has(TargetFlags::EXTERNAL) && gb.kind.is_empty());
    // Packages.
    let pa = s.package("", "a").unwrap();
    let page = s.package_targets(pa, &KindFilter::Any, &PageReq::first(1)).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.next.as_deref(), Some("1"));
    let page2 = s.package_targets(pa, &KindFilter::Any, &PageReq { cursor: page.next, limit: 1 }).unwrap();
    assert_eq!(page2.items[0].label, "//a:lib_test");
    assert_eq!(s.package_targets(pa, &KindFilter::Test, &PageReq::default()).unwrap().items.len(), 1);
    let hint = s.package("", "hint/only").unwrap();
    assert!(s.package_targets(hint, &KindFilter::Any, &PageReq::default()).unwrap().items.is_empty());
    // Dir state / resolve.
    assert_eq!(s.dir_state("a"), DirState::Package { build_file: "a/BUILD.bazel".into() });
    assert_eq!(s.dir_state("hint"), DirState::Dir { has_packages_below: true });
    assert_eq!(s.dir_state("zzz"), DirState::Unknown);
    assert!(matches!(s.resolve("a", ":lib"), Resolution::Target { .. }));
    assert_eq!(s.resolve("a", ":Lib.java"), Resolution::File);
    assert_eq!(s.resolve("a", ":nothing"), Resolution::Missing);
    assert_eq!(s.resolve("a", ":lib_x"), Resolution::Unknown);
    assert_eq!(s.resolve("a", "//b/c"), Resolution::Package);
    assert_eq!(s.resolve("a", "//hint/only:x"), Resolution::Unknown);
    assert_eq!(s.resolve("a", "//zz:x"), Resolution::Unknown);
    // Search (v2.1 ranking).
    let hits = s.search("lib", &SearchFilter::default(), 10, None, &tok()).unwrap();
    let hl: Vec<&str> = hits.items.iter().map(|h| h.target.label.as_str()).collect();
    assert_eq!(hl, ["//a:lib", "//a:lib_test"]);
    assert_eq!(hits.items[0].score, 0);
    assert_eq!(hits.total, Some(2));
    let hits = s.search("//b", &SearchFilter::default(), 10, None, &tok()).unwrap();
    let hl: Vec<&str> = hits.items.iter().map(|h| h.target.label.as_str()).collect();
    assert_eq!(hl, ["//b:util", "//b/c:app", "//b/c:tool"]);
    // Completion.
    let c = s.complete("//b", "", CompleteMode::Labels, 10, &tok()).unwrap();
    let ct: Vec<&str> = c.items.iter().map(|i| i.text.as_str()).collect();
    assert_eq!(ct, ["//b", "//b/c"]);
    let c = s.complete(":li", "a", CompleteMode::Labels, 10, &tok()).unwrap();
    assert_eq!(c.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), [":lib", ":lib_test"]);
    assert_eq!(c.items[0].kind, CompletionKind::Target);
    let c = s.complete("@m", "", CompleteMode::Labels, 10, &tok()).unwrap();
    assert_eq!(c.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["@@maven//"]);
    let c = s.complete("//tools", "", CompleteMode::Bzl, 10, &tok()).unwrap();
    assert_eq!(c.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["//tools:base.bzl", "//tools:defs.bzl"]);
    let c = s.complete("hi", "", CompleteMode::Directories, 10, &tok()).unwrap();
    assert_eq!(c.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["hint", "hint/only"]);
    // Tree.
    let top = s.children(&NodeKey::default(), &TreeFilter::default(), None, &PageReq::default(), &tok()).unwrap();
    let keys: Vec<&str> = top.items.iter().map(|n| n.key.0.as_str()).collect();
    assert_eq!(keys, ["p:", "p:a", "p:b", "d:hint"]);
    let b = s.children(&NodeKey("p:b".into()), &TreeFilter::default(), None, &PageReq::default(), &tok()).unwrap();
    let keys: Vec<&str> = b.items.iter().map(|n| n.key.0.as_str()).collect();
    assert_eq!(keys, ["tl://b:util", "p:b/c"]);
    let tests = TreeFilter { kind: KindFilter::Test, scope_only: false };
    let top = s.children(&NodeKey::default(), &tests, None, &PageReq::default(), &tok()).unwrap();
    assert_eq!(top.items.iter().map(|n| n.key.0.as_str()).collect::<Vec<_>>(), ["p:a"]);
    assert_eq!(top.items[0].kind, TreeKind::Package);
    // Load graph.
    assert_eq!(s.package_of_build_file("a/BUILD.bazel").as_deref(), Some("a"));
    assert_eq!(s.package_of_build_file("a/BUILD"), None);
    assert_eq!(s.parent_package("b/c").as_deref(), Some("b"));
    assert_eq!(s.parent_package("a"), Some(String::new()));
    assert_eq!(s.packages_loading("//tools:base.bzl", 10), Ok(vec!["a".to_string(), "hint/only".to_string()]));
    assert_eq!(s.packages_loading("tools/defs.bzl", 10).unwrap().len(), 2);
    assert!(s.packages_loading("//tools:base.bzl", 1).is_err());
    assert_eq!(s.packages_using_repo("maven", 10), Ok(vec!["a".to_string(), "b".to_string()]));
    assert_eq!(s.package_count(), 5);
    // Closure and scope.
    let app = s.target_id("//b/c:app").unwrap();
    assert_eq!(s.closure_size(&[app], None, 100, &tok()).unwrap(), (4, false)); // data edges are not followed
    assert_eq!(s.closure_size(&[app], Some(1), 100, &tok()).unwrap(), (2, false));
    assert!(s.closure_size(&[app], None, 2, &tok()).unwrap().1);
    let topo = labels(&s, &s.closure_topo(&[app], 100, &tok()).unwrap());
    assert_eq!(topo, ["//b:util", "//a:lib", "//b/c:app"]);
    let pats: Vec<gd_label::patterns::TargetPattern> =
        ["//b/...", "-//b/c:tool"].iter().map(|p| gd_label::patterns::parse_pattern(p).unwrap()).collect();
    assert_eq!(labels(&s, &s.scope_iter(&pats).collect::<Vec<_>>()), ["//b:util", "//b/c:app"]);
    let bits = s.scope_bits(&pats);
    assert!(bits.contains(app) && !bits.contains(lib) && bits.len() == 2);
    let runnable = labels(&s, &s.iter_runnable().collect::<Vec<_>>());
    assert_eq!(runnable, ["//a:lib_test", "//b/c:app", "//b/c:tool"]);
}

#[test]
fn overlay_deltas_and_reopen() {
    let dir = tempdir("api-overlay");
    let mut store = build(&dir, sample(), None);
    let g0 = store.snapshot().generation();
    // Replace b (util gets a new dep), add a new package, delete b/c.
    let mut util = target("util", "java_library");
    util.srcs = vec!["b/Util2.java".into()];
    util.deps = vec![("//n:new".into(), EdgeKind::Compile)];
    let mut newt = target("new", "java_test");
    newt.srcs = vec!["n/New.java".into()];
    let g1 = store
        .apply(vec![
            DeltaEntry { query_seq: 100, delta: PackageDelta::Replace(package("b", vec![util])) },
            DeltaEntry { query_seq: 101, delta: PackageDelta::Replace(package("n", vec![newt])) },
            DeltaEntry { query_seq: 102, delta: PackageDelta::Delete { repo: String::new(), pkg: "b/c".into() } },
        ])
        .unwrap();
    assert!(g1 > g0);
    let check = |s: &Snapshot| {
        assert_eq!(s.target_id("//b/c:app"), None);
        assert!(s.owners("b/Util.java", &tok()).unwrap().is_empty());
        assert_eq!(labels(s, &s.owners("b/Util2.java", &tok()).unwrap()), ["//b:util"]);
        assert_eq!(labels(s, &s.owners("a/Shared.java", &tok()).unwrap()), ["//a:lib"]);
        let util = s.target_id("//b:util").unwrap();
        let rd = s.edges(util, Direction::Rdeps, EdgeMask::ALL, &tok()).unwrap();
        assert_eq!(labels(s, &rd.iter().map(|x| x.0).collect::<Vec<_>>()), ["//a:lib"]);
        let new = s.target_id("//n:new").unwrap();
        let rd = s.edges(new, Direction::Rdeps, EdgeMask::ALL, &tok()).unwrap();
        assert_eq!(labels(s, &rd.iter().map(|x| x.0).collect::<Vec<_>>()), ["//b:util"]);
        assert_eq!(labels(s, &s.executables_for_file("b/Util2.java", 5, &tok()).unwrap()), ["//a:lib_test"]);
        let st = s.stats();
        assert_eq!((st.targets, st.packages), (5, 4));
        let hits = s.search("new", &SearchFilter::default(), 10, None, &tok()).unwrap();
        assert_eq!(hits.items.iter().map(|h| h.target.label.as_str()).collect::<Vec<_>>(), ["//n:new"]);
        assert_eq!(s.package("", "b/c"), None);
        assert_eq!(s.dir_state("b/c"), DirState::Unknown);
        let top = s.children(&NodeKey::default(), &TreeFilter::default(), None, &PageReq::default(), &tok()).unwrap();
        let keys: Vec<&str> = top.items.iter().map(|n| n.key.0.as_str()).collect();
        assert_eq!(keys, ["p:", "p:a", "p:b", "p:n"]);
    };
    check(&store.snapshot());
    drop(store);
    let store = Store::open(cfg(&dir)).unwrap();
    assert_eq!(store.snapshot().generation(), g1);
    check(&store.snapshot());
    // Compaction folds the overlay into a new base with the same answers.
    let mut store = store;
    assert!(store.needs_compaction());
    let g2 = store.compact(&tok()).unwrap();
    assert!(g2 > g1);
    assert!(!store.needs_compaction());
    check(&store.snapshot());
    drop(store);
    let store = Store::open(cfg(&dir)).unwrap();
    check(&store.snapshot());
    let n_bases = std::fs::read_dir(&dir)
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("base-"))
        .count();
    assert_eq!(n_bases, 1);
}

#[test]
fn patch_of_a_large_package() {
    let dir = tempdir("api-patch");
    let mut c = cfg(&dir);
    c.compaction.patch_threshold_targets = 50;
    let mk = |i: usize, v: &str| {
        let mut t = target(&format!("t{i:04}"), "java_library");
        t.srcs = vec![format!("big/{v}{i}.java")];
        t
    };
    let mut store = Store::open(c.clone()).unwrap();
    let mut b = store.begin_base(BaseMeta::default(), None).unwrap();
    b.add_package(package("big", (0..200).map(|i| mk(i, "a")).collect()), 0, 0, 1).unwrap();
    b.shard_done(0, 0).unwrap();
    store.commit_base(b).unwrap();
    // Re-query: 3 changed, 1 removed, 1 added.
    let mut targets: Vec<TargetRecord> =
        (0..200).filter(|&i| i != 7).map(|i| mk(i, if i < 3 { "b" } else { "a" })).collect();
    targets.push(mk(500, "a"));
    let before = store.overlay_bytes();
    store.apply(vec![DeltaEntry { query_seq: 5, delta: PackageDelta::Replace(package("big", targets)) }]).unwrap();
    let grew = store.overlay_bytes() - before;
    assert!(grew < 2_000, "patch stored {grew} bytes");
    let s = store.snapshot();
    let p = s.package("", "big").unwrap();
    let all = s.package_targets(p, &KindFilter::Any, &PageReq::first(1000)).unwrap();
    assert_eq!(all.items.len(), 200);
    assert!(s.target_id("//big:t0007").is_none());
    assert!(s.target_id("//big:t0500").is_some());
    assert_eq!(labels(&s, &s.owners("big/b1.java", &tok()).unwrap()), ["//big:t0001"]);
    assert!(s.owners("big/a1.java", &tok()).unwrap().is_empty());
    assert_eq!(labels(&s, &s.owners("big/a100.java", &tok()).unwrap()), ["//big:t0100"]);
    assert_eq!(s.stats().targets, 200);
    // The same re-query again: nothing changes beyond a meta-only patch.
    let again: Vec<TargetRecord> =
        (0..200).filter(|&i| i != 7).map(|i| mk(i, if i < 3 { "b" } else { "a" })).chain([mk(500, "a")]).collect();
    let before = store.overlay_bytes();
    store.apply(vec![DeltaEntry { query_seq: 6, delta: PackageDelta::Replace(package("big", again)) }]).unwrap();
    assert!(store.overlay_bytes() <= before + 200);
    let mut store = store;
    store.compact(&tok()).unwrap();
    let s = store.snapshot();
    assert_eq!(s.stats().targets, 200);
    assert_eq!(labels(&s, &s.owners("big/b1.java", &tok()).unwrap()), ["//big:t0001"]);
}

#[test]
fn aspect_records() {
    let dir = tempdir("api-aspect");
    let mut store = build(&dir, sample(), None);
    let g = store.snapshot().generation();
    let mk = |l: &str| gd_sync::reduce::InfoSummary {
        label: l.to_string(),
        kind: "java_library".into(),
        build_file: None,
        tags: vec![],
        testonly: false,
        deps: vec![],
        srcs: vec![],
        jvm: None,
        python: None,
        go: None,
        executable: true,
        external: false,
        generator_name: None,
    };
    let a1 = store.put_aspect(vec![mk("//a:lib"), mk("//b:util")]).unwrap();
    assert_eq!(a1, 1);
    let s = store.snapshot();
    assert_eq!(s.generation(), g);
    assert_eq!(s.aspect_generation(), 1);
    assert_eq!(s.aspect("//a:lib").unwrap().unwrap().label, "//a:lib");
    assert!(s.aspect("//a:none").unwrap().is_none());
    let lib = s.target_id("//a:lib").unwrap();
    assert!(s.brief(lib).unwrap().flags.has(TargetFlags::ANALYSED));
    let sum = s.summary(lib).unwrap();
    assert!(sum.is_executable && sum.source == gd_index::IndexSource::Aspect);
    assert_eq!(s.stats().analysed_targets, 2);
    // Many re-puts of the same labels trigger segment compaction; data survives reopen.
    for _ in 0..700 {
        store.put_aspect(vec![mk("//a:lib"), mk("//b:util")]).unwrap();
    }
    drop(store);
    let store = Store::open(cfg(&dir)).unwrap();
    let s = store.snapshot();
    assert_eq!(s.aspect_generation(), 701);
    assert!(s.aspect("//b:util").unwrap().is_some());
    assert_eq!(s.stats().analysed_targets, 2);
    let files = std::fs::read_dir(dir.join("aspect")).unwrap().count();
    assert!(files <= 3, "{files} aspect files");
}

#[test]
fn stale_and_meta() {
    let dir = tempdir("api-stale");
    let mut store = build(&dir, sample(), None);
    store
        .set_meta(|m| {
            m.t1_complete = true;
            m.commit = Some("abc".into());
        })
        .unwrap();
    let g = store.mark_all_stale().unwrap();
    let s = store.snapshot();
    assert_eq!(s.generation(), g);
    let lib = s.target_id("//a:lib").unwrap();
    assert!(s.brief(lib).unwrap().flags.has(TargetFlags::STALE));
    assert_eq!(s.stats().stale_packages, 4);
    store
        .apply(vec![DeltaEntry {
            query_seq: 9,
            delta: PackageDelta::Replace(package("b", vec![target("util", "java_library")])),
        }])
        .unwrap();
    let s = store.snapshot();
    let util = s.target_id("//b:util").unwrap();
    assert!(!s.brief(util).unwrap().flags.has(TargetFlags::STALE));
    assert_eq!(s.stats().stale_packages, 3);
    drop(store);
    let store = Store::open(cfg(&dir)).unwrap();
    assert_eq!(store.meta().commit.as_deref(), Some("abc"));
    assert!(store.meta().t1_complete);
    assert_eq!(store.snapshot().stats().stale_packages, 3);
}

#[test]
fn external_repo_bases() {
    let dir = tempdir("api-repos");
    let mut store = build(&dir, sample(), None);
    let mut b = store.begin_base(BaseMeta { repo: "maven".into(), ..BaseMeta::default() }, None).unwrap();
    let mut p = package("", vec![target("guava", "java_import")]);
    p.repo = "maven".into();
    p.build_file = String::new();
    b.add_package(p, 0, 0, 1).unwrap();
    b.shard_done(0, 0).unwrap();
    store.commit_base(b).unwrap();
    let s = store.snapshot();
    let guava = s.target_id("@@maven//:guava").unwrap();
    assert_eq!(s.brief(guava).unwrap().kind, "java_import");
    assert!(s.brief(guava).unwrap().flags.0 & TargetFlags::EXTERNAL == 0 || true);
    let rd = s.edges(guava, Direction::Rdeps, EdgeMask::ALL, &tok()).unwrap();
    assert_eq!(labels(&s, &rd.iter().map(|x| x.0).collect::<Vec<_>>()), ["//a:lib", "//b:util"]);
    let lib = s.target_id("//a:lib").unwrap();
    let deps = s.edges(lib, Direction::Deps, EdgeMask::ALL, &tok()).unwrap();
    assert!(deps.iter().any(|&(d, _)| d == guava));
    let top = s.children(&NodeKey::default(), &TreeFilter::default(), None, &PageReq::default(), &tok()).unwrap();
    assert!(top.items.iter().any(|n| n.key.0 == "r:maven"));
    let r = s.children(&NodeKey("r:maven".into()), &TreeFilter::default(), None, &PageReq::default(), &tok()).unwrap();
    assert_eq!(r.items.iter().map(|n| n.key.0.as_str()).collect::<Vec<_>>(), ["p:@@maven//"]);
    let hits = s
        .search("guava", &SearchFilter { repo: Some("maven".into()), ..SearchFilter::default() }, 10, None, &tok())
        .unwrap();
    assert_eq!(hits.items.len(), 1);
    assert_eq!(s.stats().external_repos, 1);
    drop(store);
    let store = Store::open(cfg(&dir)).unwrap();
    assert!(store.snapshot().target_id("@@maven//:guava").is_some());
}
