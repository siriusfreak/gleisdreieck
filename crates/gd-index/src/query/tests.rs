//! `impl IndexQuery for TargetIndex` (fallback semantics) and the value types.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::*;
use crate::{IndexSource, TargetIndex, TargetSummary};

fn t(label: &str, kind: &str, srcs: &[&str]) -> TargetSummary {
    let mut s = TargetSummary::new(label, kind, IndexSource::Query);
    s.srcs = srcs.iter().map(|x| x.to_string()).collect();
    let pkg = s.package().to_string();
    s.build_file = Some(if pkg.is_empty() { "BUILD.bazel".into() } else { format!("{pkg}/BUILD.bazel") });
    s.build_line = Some(3);
    s
}

fn index() -> TargetIndex {
    let mut targets = vec![
        t("//:tool", "sh_binary", &["tool.sh"]),
        t("//java/com/x:lib", "java_library", &["java/com/x/Lib.java"]),
        t("//java/com/x:app", "java_binary", &["java/com/x/App.java"]),
        t("//java/com/x:FooTest", "java_test", &["java/com/x/FooTest.java"]),
        t("//java/com/x:BarTest", "java_test", &["java/com/x/BarTest.java"]),
        t("//py:py", "py_library", &["py/a.py"]),
        t("//tools/gen:gen", "genrule", &[]),
        t("@@maven//:guava", "java_import", &[]),
    ];
    let mut manual = t("//py:slow_test", "py_test", &["py/slow_test.py"]);
    manual.tags = vec!["manual".into()];
    targets.push(manual);
    let mut i = TargetIndex { targets, ..TargetIndex::default() };
    i.deps.insert("//java/com/x:app".into(), vec!["//java/com/x:lib".into(), "@@maven//:guava".into()]);
    i.deps.insert("//java/com/x:FooTest".into(), vec!["//java/com/x:lib".into()]);
    i.finish();
    i
}

fn ready<T>(l: Lookup<T>) -> T {
    match l {
        Lookup::Ready(v) => v,
        _ => panic!("fallback lookups are always ready"),
    }
}

#[test]
fn flags_of_summary() {
    let i = index();
    let f = TargetFlags::of_summary(i.get("//py:slow_test").unwrap());
    assert!(f.has(TargetFlags::TEST) && f.has(TargetFlags::MANUAL) && !f.has(TargetFlags::EXTERNAL));
    let g = TargetFlags::of_summary(i.get("@@maven//:guava").unwrap());
    assert!(g.has(TargetFlags::EXTERNAL) && !g.has(TargetFlags::TEST));
    assert!(TargetFlags(3).has(TargetFlags::TEST | TargetFlags::EXECUTABLE));
    assert!(!TargetFlags(1).has(TargetFlags::TEST | TargetFlags::EXECUTABLE));
    assert_eq!(TargetFlags(0).with(TargetFlags::HINT).0, 256);
}

#[test]
fn get_and_files() {
    let mut i = index();
    let q: &mut dyn IndexQuery = &mut i;
    assert_eq!(q.generation(), 0);
    assert_eq!(ready(q.get("@@//java/com/x:lib")).unwrap().kind, "java_library");
    assert!(ready(q.get("//nope:x")).is_none());
    let owners = ready(q.targets_for_file("java/com/x/Lib.java"));
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0].label, "//java/com/x:lib");
    assert_eq!(owners[0].build_file.as_deref(), Some("java/com/x/BUILD.bazel"));
    assert_eq!(owners[0].line, Some(3));
    let exes: Vec<String> = ready(q.executables_for_file("java/com/x/Lib.java")).into_iter().map(|b| b.label).collect();
    assert_eq!(exes, ["//java/com/x:FooTest", "//java/com/x:app"]);
}

#[test]
fn borrowed_index_is_a_query_too() {
    let i = index();
    let mut r = &i;
    let q: &mut dyn IndexQuery = &mut r;
    assert!(ready(q.get("//:tool")).is_some());
}

#[test]
fn package_pages_and_filters() {
    let mut i = index();
    let all = ready(IndexQuery::package(&mut i, "java/com/x", &KindFilter::Any, &PageReq::default()));
    let names: Vec<&str> = all.items.iter().map(TargetBrief::name).collect();
    assert_eq!(names, ["BarTest", "FooTest", "app", "lib"]);
    assert_eq!(all.total, Some(4));
    assert!(all.next.is_none());
    let p1 = ready(IndexQuery::package(&mut i, "//java/com/x", &KindFilter::Any, &PageReq::first(3)));
    assert_eq!(p1.items.len(), 3);
    assert_eq!(p1.next.as_deref(), Some("3"));
    let p2 = ready(IndexQuery::package(
        &mut i,
        "java/com/x",
        &KindFilter::Any,
        &PageReq { cursor: p1.next.clone(), limit: 3 },
    ));
    assert_eq!(p2.items.len(), 1);
    assert!(p2.next.is_none());
    let tests = ready(IndexQuery::package(&mut i, "java/com/x", &KindFilter::Test, &PageReq::default()));
    assert_eq!(tests.items.len(), 2);
    let runnable = ready(IndexQuery::package(&mut i, "java/com/x", &KindFilter::Runnable, &PageReq::default()));
    assert_eq!(runnable.items.len(), 3);
    let kind =
        ready(IndexQuery::package(&mut i, "java/com/x", &KindFilter::Kind("java_binary".into()), &PageReq::default()));
    assert_eq!(kind.items.len(), 1);
    let root = ready(IndexQuery::package(&mut i, "", &KindFilter::Any, &PageReq::default()));
    assert_eq!(root.items[0].label, "//:tool");
    // A garbage or past-the-end cursor is harmless.
    let past = ready(IndexQuery::package(
        &mut i,
        "java/com/x",
        &KindFilter::Any,
        &PageReq { cursor: Some("99".into()), limit: 2 },
    ));
    assert!(past.items.is_empty() && past.next.is_none());
}

#[test]
fn dir_state() {
    let mut i = index();
    assert_eq!(
        ready(IndexQuery::dir_state(&mut i, "java/com/x")),
        DirState::Package { build_file: "java/com/x/BUILD.bazel".into() }
    );
    assert_eq!(ready(IndexQuery::dir_state(&mut i, "java")), DirState::Dir { has_packages_below: true });
    assert_eq!(ready(IndexQuery::dir_state(&mut i, "java/com")), DirState::Dir { has_packages_below: true });
    assert_eq!(ready(IndexQuery::dir_state(&mut i, "")), DirState::Package { build_file: "BUILD.bazel".into() });
    // The index cannot prove absence.
    assert_eq!(ready(IndexQuery::dir_state(&mut i, "docs")), DirState::Unknown);
    assert_eq!(ready(IndexQuery::dir_state(&mut i, "jav")), DirState::Unknown);
}

#[test]
fn resolve() {
    let mut i = index();
    let r = ready(IndexQuery::resolve(&mut i, "java/com/x", ":lib"));
    assert_eq!(r, Resolution::Target { kind: "java_library".into(), flags: TargetFlags(0) });
    assert!(matches!(ready(IndexQuery::resolve(&mut i, "py", "//java/com/x:app")), Resolution::Target { .. }));
    assert!(matches!(ready(IndexQuery::resolve(&mut i, "java/com/x", "lib")), Resolution::Target { .. }));
    assert!(matches!(ready(IndexQuery::resolve(&mut i, "", "@@maven//:guava")), Resolution::Target { .. }));
    assert_eq!(ready(IndexQuery::resolve(&mut i, "java/com/x", "Lib.java")), Resolution::File);
    assert_eq!(ready(IndexQuery::resolve(&mut i, "x", "//java/com/x:Lib.java")), Resolution::File);
    // `//java/com/x` has no target `x`: names the package.
    assert_eq!(ready(IndexQuery::resolve(&mut i, "", "//java/com/x")), Resolution::Package);
    // `//py` is `//py:py` (Bazel's implicit target name): a target when it exists.
    let r = ready(IndexQuery::resolve(&mut i, "", "//py"));
    assert_eq!(r, Resolution::Target { kind: "py_library".into(), flags: TargetFlags(0) });
    assert!(matches!(ready(IndexQuery::resolve(&mut i, "x", "//tools/gen")), Resolution::Target { .. }));
    assert!(matches!(ready(IndexQuery::resolve(&mut i, "x", "@@//tools/gen")), Resolution::Target { .. }));
    // Implicit output (`app_deploy.jar`) and file-like names stay unknown; a plain unknown name is missing.
    assert_eq!(ready(IndexQuery::resolve(&mut i, "java/com/x", ":app_deploy.jar")), Resolution::Unknown);
    assert_eq!(ready(IndexQuery::resolve(&mut i, "java/com/x", ":libfoo")), Resolution::Unknown);
    assert_eq!(ready(IndexQuery::resolve(&mut i, "java/com/x", "data/x.txt")), Resolution::Unknown);
    assert_eq!(ready(IndexQuery::resolve(&mut i, "java/com/x", ":nothing")), Resolution::Missing);
    // Packages the index does not know.
    assert_eq!(ready(IndexQuery::resolve(&mut i, "", "//other:x")), Resolution::Unknown);
    assert_eq!(ready(IndexQuery::resolve(&mut i, "", "")), Resolution::Unknown);
    assert_eq!(ready(IndexQuery::resolve(&mut i, "", ":")), Resolution::Unknown);
}

#[test]
fn complete_labels() {
    let mut i = index();
    let c = ready(IndexQuery::complete(&mut i, ":", "java/com/x", CompleteMode::Labels, 100));
    let texts: Vec<&str> = c.items.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, [":BarTest", ":FooTest", ":app", ":lib"]);
    assert!(c.complete);
    assert_eq!(c.items[2].detail.as_deref(), Some("java_binary"));
    let c = ready(IndexQuery::complete(&mut i, "l", "java/com/x", CompleteMode::Labels, 100));
    assert_eq!(c.items.len(), 1);
    let c = ready(IndexQuery::complete(&mut i, "//java/com/x:F", "py", CompleteMode::Labels, 100));
    assert_eq!(c.items[0].text, "//java/com/x:FooTest");
    let c = ready(IndexQuery::complete(&mut i, "//ja", "", CompleteMode::Labels, 100));
    let texts: Vec<(&str, CompletionKind)> = c.items.iter().map(|c| (c.text.as_str(), c.kind)).collect();
    assert_eq!(
        texts,
        [
            ("//java", CompletionKind::Directory),
            ("//java/com", CompletionKind::Directory),
            ("//java/com/x", CompletionKind::Package)
        ]
    );
    let c = ready(IndexQuery::complete(&mut i, "@", "", CompleteMode::Labels, 100));
    assert_eq!(c.items[0].text, "@@maven//");
    assert_eq!(c.items[0].kind, CompletionKind::Repo);
    let c = ready(IndexQuery::complete(&mut i, ":", "java/com/x", CompleteMode::Labels, 2));
    assert_eq!(c.items.len(), 2);
    assert!(!c.complete);
}

#[test]
fn complete_packages_dirs_bzl() {
    let mut i = index();
    let c = ready(IndexQuery::complete(&mut i, "", "", CompleteMode::Packages, 100));
    let texts: Vec<&str> = c.items.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, ["//java/com/x", "//py", "//tools/gen"]);
    let c = ready(IndexQuery::complete(&mut i, "//t", "", CompleteMode::Directories, 100));
    let texts: Vec<&str> = c.items.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, ["tools", "tools/gen"]);
    let c = ready(IndexQuery::complete(&mut i, "", "", CompleteMode::Bzl, 100));
    assert!(c.items.is_empty() && !c.complete);
}

#[test]
fn search_keeps_v21_order_and_filters() {
    let mut i = index();
    let legacy: Vec<String> = i.search("test", 100).into_iter().map(|t| t.label.clone()).collect();
    let page = ready(IndexQuery::search(&mut i, "test", &SearchFilter::default(), &PageReq::default()));
    let labels: Vec<String> = page.items.iter().map(|h| h.target.label.clone()).collect();
    assert_eq!(labels, legacy);
    assert_eq!(page.items[0].score, 2);
    // matched range points at "test" in the label.
    let h = &page.items[0];
    let (a, b) = h.matched[0];
    assert_eq!(h.target.label.to_lowercase().get(a as usize..b as usize), Some("test"));
    let f = SearchFilter { kind: KindFilter::Test, repo: Some(String::new()), in_scope_only: false };
    let page = ready(IndexQuery::search(&mut i, "", &f, &PageReq::first(2)));
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.total, Some(3));
    let f = SearchFilter { repo: Some("maven".into()), ..SearchFilter::default() };
    let page = ready(IndexQuery::search(&mut i, "", &f, &PageReq::default()));
    assert_eq!(page.items.len(), 1);
    let exact = ready(IndexQuery::search(&mut i, "lib", &SearchFilter::default(), &PageReq::default()));
    assert_eq!(exact.items[0].score, 0);
    assert_eq!(exact.items[0].target.label, "//java/com/x:lib");
    // `@@//x` queries are normalised like `TargetIndex::search`: label-prefix rank and a match range.
    let canon = ready(IndexQuery::search(&mut i, "@@//java/com/x:a", &SearchFilter::default(), &PageReq::default()));
    assert_eq!(canon.items[0].target.label, "//java/com/x:app");
    assert_eq!(canon.items[0].score, 3);
    assert_eq!(canon.items[0].matched, vec![(0, 14)]);
}

#[test]
fn deps_of() {
    let mut i = index();
    let p = ready(IndexQuery::deps_of(&mut i, "//java/com/x:app", &PageReq::default()));
    let to: Vec<&str> = p.items.iter().map(|r| r.to.as_str()).collect();
    assert_eq!(to, ["//java/com/x:lib", "@@maven//:guava"]);
    assert!(p.items.iter().all(|r| r.from == "//java/com/x:app" && r.depth == 1));
    assert!(ready(IndexQuery::deps_of(&mut i, "//py:py", &PageReq::default())).items.is_empty());
}

fn keys(p: &Page<TreeNode>) -> Vec<&str> {
    p.items.iter().map(|n| n.key.0.as_str()).collect()
}

#[test]
fn tree_matches_v21_keys() {
    let mut i = index();
    let f = TreeFilter::default();
    let top = ready(IndexQuery::tree_children(&mut i, &NodeKey::default(), &f, &PageReq::default()));
    assert_eq!(keys(&top), ["p:", "d:java", "p:py", "d:tools"]);
    assert_eq!(top.items[0].label, "//");
    assert_eq!(top.items[2].count, Some(2));
    let java = ready(IndexQuery::tree_children(&mut i, &NodeKey("d:java".into()), &f, &PageReq::default()));
    assert_eq!(keys(&java), ["d:java/com"]);
    let com = ready(IndexQuery::tree_children(&mut i, &NodeKey("d:java/com".into()), &f, &PageReq::default()));
    assert_eq!(keys(&com), ["p:java/com/x"]);
    let x = ready(IndexQuery::tree_children(&mut i, &NodeKey("p:java/com/x".into()), &f, &PageReq::default()));
    assert_eq!(
        keys(&x),
        ["tt://java/com/x:BarTest", "tt://java/com/x:FooTest", "tb://java/com/x:app", "tl://java/com/x:lib"]
    );
    assert_eq!(x.items[0].kind, TreeKind::Test);
    assert_eq!(x.items[0].label, "BarTest");
    let root = ready(IndexQuery::tree_children(&mut i, &NodeKey("p:".into()), &f, &PageReq::default()));
    assert_eq!(keys(&root), ["tb://:tool"]);
    // Filter: only tests → packages without tests disappear.
    let tf = TreeFilter { kind: KindFilter::Test, scope_only: false };
    let top = ready(IndexQuery::tree_children(&mut i, &NodeKey::default(), &tf, &PageReq::default()));
    assert_eq!(keys(&top), ["d:java", "p:py"]);
    // Paging.
    let p1 = ready(IndexQuery::tree_children(&mut i, &NodeKey("p:java/com/x".into()), &f, &PageReq::first(3)));
    assert_eq!(p1.items.len(), 3);
    let p2 = ready(IndexQuery::tree_children(
        &mut i,
        &NodeKey("p:java/com/x".into()),
        &f,
        &PageReq { cursor: p1.next, limit: 3 },
    ));
    assert_eq!(keys(&p2), ["tl://java/com/x:lib"]);
    // Unknown keys have no children.
    assert!(
        ready(IndexQuery::tree_children(&mut i, &NodeKey("tt://x:y".into()), &f, &PageReq::default())).items.is_empty()
    );
}

#[test]
fn value_types_round_trip() {
    let b = TargetBrief {
        label: "//a:b".into(),
        kind: "java_test".into(),
        flags: TargetFlags(TargetFlags::TEST),
        build_file: Some("a/BUILD".into()),
        line: Some(4),
    };
    let s = serde_json::to_string(&b).unwrap();
    assert!(s.contains("\"flags\":1"), "{s}");
    assert_eq!(serde_json::from_str::<TargetBrief>(&s).unwrap(), b);
    let p: Page<TargetBrief> = Page { items: vec![b], next: Some("1".into()), ..Page::default() };
    assert_eq!(serde_json::from_str::<Page<TargetBrief>>(&serde_json::to_string(&p).unwrap()).unwrap(), p);
    assert_eq!(serde_json::to_string(&NodeKey("p:a".into())).unwrap(), "\"p:a\"");
    assert!(EdgeMask::ALL.contains(EdgeKind::Other) && !EdgeMask(1).contains(EdgeKind::Runtime));
    assert_eq!(EdgeKind::ALL.iter().map(|k| k.bit()).fold(0, |a, b| a | b), EdgeMask::ALL.0);
    assert_eq!(EdgeKind::of_attr("runtime_deps"), EdgeKind::Runtime);
    assert_eq!(PageReq::default().effective_limit(), 500);
    assert_eq!(Lookup::Ready(2).map(|x| x * 2), Lookup::Ready(4));
    assert_eq!(Lookup::<u8>::Pending.ready(), None);
}
