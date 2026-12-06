use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, export_to_host, make_busy, plugin};
use openidea_plugin::mock::MockHost;

fn tree(v: &View) -> Vec<(String, Option<String>, String)> {
    match &v.body {
        Body::Tree(items) => items.iter().map(|i| (i.key.clone(), i.parent.clone(), i.label.clone())).collect(),
        other => panic!("not a tree: {other:?}"),
    }
}

fn keys(v: &View) -> Vec<String> {
    tree(v).into_iter().map(|(k, ..)| k).collect()
}

#[test]
fn renders_top_level_nodes_lazily_and_expands_on_demand() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let ctx = host.invocation();
    let v = render(&mut p, VIEW, None, &ctx).unwrap();
    // Root package first, then top-level directories/packages (sorted); external targets omitted.
    assert_eq!(keys(&v), ["p:", "p:cc", "d:go", "d:java", "p:py", "d:tools"]);
    assert!(v.status.as_deref().unwrap().starts_with("9 targets · synced "), "{:?}", v.status);
    let ids: Vec<&str> = v.toolbar.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(ids, ["sync", "sync-build", "filter", "collapse", "open-pv"]);
    // Expanding java shows its sub-directory; expanding the package shows its targets sorted by name.
    handle(&mut p, VIEW, ViewEvent::Expand("d:java".into()), &ctx).unwrap();
    handle(&mut p, VIEW, ViewEvent::Expand("d:java/com".into()), &ctx).unwrap();
    handle(&mut p, VIEW, ViewEvent::Expand("p:java/com/x".into()), &ctx).unwrap();
    assert_eq!(host.refreshed_views(), [VIEW, VIEW, VIEW]);
    let v = render(&mut p, VIEW, None, &ctx).unwrap();
    let t = tree(&v);
    let pos = |k: &str| t.iter().position(|(key, ..)| key == k).unwrap_or_else(|| panic!("{k} missing: {t:?}"));
    assert!(pos("d:java") < pos("d:java/com") && pos("d:java/com") < pos("p:java/com/x"));
    let pkg_children: Vec<&str> =
        t.iter().filter(|(_, parent, _)| parent.as_deref() == Some("p:java/com/x")).map(|(k, ..)| k.as_str()).collect();
    assert_eq!(
        pkg_children,
        ["tt://java/com/x:BarTest", "tt://java/com/x:FooTest", "tb://java/com/x:app", "tl://java/com/x:lib"]
    );
    // Parents always precede children.
    for (i, (_, parent, _)) in t.iter().enumerate() {
        if let Some(pk) = parent {
            assert!(t[..i].iter().any(|(k, ..)| k == pk), "{pk} after its child");
        }
    }
    // Collapse.
    handle(&mut p, VIEW, ViewEvent::Collapse("d:java".into()), &ctx).unwrap();
    let v = render(&mut p, VIEW, None, &ctx).unwrap();
    assert!(!keys(&v).iter().any(|k| k.starts_with("d:java/")));
    handle(&mut p, VIEW, ViewEvent::Button("collapse".into()), &ctx).unwrap();
    assert!(p.ui.get(ROOT).unwrap().expanded.is_empty());
}

#[test]
fn the_filter_cycles_all_runnable_testable() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let ctx = host.invocation();
    for k in ["d:java", "d:java/com", "p:java/com/x", "p:", "d:tools", "d:tools/gen", "p:tools/gen"] {
        handle(&mut p, VIEW, ViewEvent::Expand(k.into()), &ctx).unwrap();
    }
    let all = keys(&render(&mut p, VIEW, None, &ctx).unwrap());
    assert!(all.contains(&"tl://java/com/x:lib".into()) && all.contains(&"p:tools/gen".into()));
    handle(&mut p, VIEW, ViewEvent::Button("filter".into()), &ctx).unwrap();
    let v = render(&mut p, VIEW, None, &ctx).unwrap();
    let runnable = keys(&v);
    assert!(v.status.as_deref().unwrap().ends_with("filter: runnable"));
    assert!(runnable.contains(&"tb://java/com/x:app".into()) && runnable.contains(&"tb://:tool".into()));
    assert!(!runnable.contains(&"tl://java/com/x:lib".into()));
    assert!(!runnable.iter().any(|k| k.contains("tools")), "packages without matching targets disappear");
    handle(&mut p, VIEW, ViewEvent::Button("filter".into()), &ctx).unwrap();
    let testable = keys(&render(&mut p, VIEW, None, &ctx).unwrap());
    assert!(testable.contains(&"tt://java/com/x:FooTest".into()));
    assert!(!testable.iter().any(|k| k.starts_with("tb:") || k == "p:"));
    handle(&mut p, VIEW, ViewEvent::Button("filter".into()), &ctx).unwrap();
    assert_eq!(p.ui.get(ROOT).unwrap().filter, Filter::All);
}

#[test]
fn activate_runs_tests_and_binaries_and_toggles_packages() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let ctx = host.invocation();
    handle(&mut p, VIEW, ViewEvent::Activate("tt://java/com/x:FooTest".into()), &ctx).unwrap();
    handle(&mut p, VIEW, ViewEvent::Activate("tb://java/com/x:app".into()), &ctx).unwrap();
    let runs: Vec<String> = host.configuration_runs().into_iter().map(|r| r.1).collect();
    assert!(runs[0].starts_with("bz-t-") && runs[1].starts_with("bz-r-"), "{runs:?}");
    handle(&mut p, VIEW, ViewEvent::Activate("tl://java/com/x:lib".into()), &ctx).unwrap();
    assert_eq!(host.opened_locations(), [("/project/java/com/x/BUILD.bazel".to_string(), 0, 0)]);
    handle(&mut p, VIEW, ViewEvent::Activate("p:py".into()), &ctx).unwrap();
    assert!(p.ui.get(ROOT).unwrap().expanded.contains("p:py"));
    handle(&mut p, VIEW, ViewEvent::Activate("p:py".into()), &ctx).unwrap();
    assert!(!p.ui.get(ROOT).unwrap().expanded.contains("p:py"));
}

#[test]
fn unsynced_and_foreign_views() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = crate::state::Gleisdreieck::default();
    let v = render(&mut p, VIEW, None, &host.invocation()).unwrap();
    assert!(matches!(v.body, Body::Message(_)));
    assert_eq!(v.status.as_deref(), Some("Not synced"));
    assert!(render(&mut p, "other", None, &host.invocation()).is_err());
    assert!(detail(&mut p, "other", "tt://a:b", &host.invocation()).unwrap().is_empty());
    host.set_project_root(None);
    let v = render(&mut p, VIEW, None, &host.invocation()).unwrap();
    assert!(matches!(v.body, Body::Message(_)));
}

#[test]
fn details_show_info_build_query_and_deps() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    host.add_file(
        "java/com/x/BUILD.bazel",
        "java_library(\n    name = \"lib\",\n)\n\njava_test(\n    name = \"FooTest\",\n    srcs = [\"FooTest.java\"],\n)\n",
    );
    let tabs = detail(&mut p, VIEW, "tt://java/com/x:FooTest", &host.invocation()).unwrap();
    let ids: Vec<&str> = tabs.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["info", "build", "query", "deps"]);
    let Pane::Text(info) = &tabs[0].body else { panic!() };
    assert!(info.starts_with("//java/com/x:FooTest\n"), "{info}");
    for want in [
        "Kind: java_test",
        "Test class: com.x.FooTest",
        "BUILD file: java/com/x/BUILD.bazel:5",
        "Direct dependencies: 1",
        "java/com/x/FooTest.java",
    ] {
        assert!(info.contains(want), "{want} in {info}");
    }
    let Pane::Text(build) = &tabs[1].body else { panic!() };
    assert_eq!(build, "java_test(\n    name = \"FooTest\",\n    srcs = [\"FooTest.java\"],\n)");
    let Pane::Log(q) = &tabs[2].body else { panic!() };
    assert_eq!(q.program, "bazel");
    assert_eq!(q.args, ["--noblock_for_lock", "query", "--output=build", "//java/com/x:FooTest"]);
    let Pane::Log(d) = &tabs[3].body else { panic!() };
    assert_eq!(d.args, ["--noblock_for_lock", "query", "deps(//java/com/x:FooTest)", "--output=label_kind"]);
    // Packages and directories get an Info tab.
    let tabs = detail(&mut p, VIEW, "p:java/com/x", &host.invocation()).unwrap();
    let Pane::Text(t) = &tabs[0].body else { panic!() };
    assert!(t.contains("4 targets (2 tests, 1 binaries)"), "{t}");
    let tabs = detail(&mut p, VIEW, "d:java", &host.invocation()).unwrap();
    let Pane::Text(t) = &tabs[0].body else { panic!() };
    assert!(t.contains("4 targets below"), "{t}");
}

#[test]
fn details_say_busy_while_a_job_runs_and_explain_a_missing_grant() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    make_busy(&mut p, ROOT);
    let tabs = detail(&mut p, VIEW, "tb://java/com/x:app", &host.invocation()).unwrap();
    assert_eq!(tabs[2].body, Pane::Message(BUSY_MESSAGE.to_string()));
    assert_eq!(tabs[3].body, Pane::Message(BUSY_MESSAGE.to_string()));
    let v = render(&mut p, VIEW, None, &host.invocation()).unwrap();
    assert!(v.status.as_deref().unwrap().contains("Bazel busy"), "{:?}", v.status);
    let mut q = plugin(&["project.read"]);
    let tabs = detail(&mut q, VIEW, "tb://java/com/x:app", &host.invocation()).unwrap();
    assert!(matches!(&tabs[2].body, Pane::Message(m) if m.contains("process:bazel")));
    // Unknown targets still get tabs.
    let tabs = detail(&mut q, VIEW, "tl://nowhere:x", &host.invocation()).unwrap();
    assert!(matches!(&tabs[0].body, Pane::Text(t) if t.contains("Not in the last sync")));
}

#[test]
fn reveal_expands_the_ancestors_and_shows_the_view() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    reveal(&mut p, ROOT, "//java/com/x:app");
    let e = &p.ui.get(ROOT).unwrap().expanded;
    assert!(e.contains("p:java/com/x") && e.contains("d:java/com") && e.contains("d:java"), "{e:?}");
    assert_eq!(host.revealed_views(), [VIEW]);
    reveal(&mut p, ROOT, "//:tool");
    assert!(p.ui.get(ROOT).unwrap().expanded.contains("p:"));
}

#[test]
fn item_count_is_capped() {
    let mut index = gd_index::TargetIndex::default();
    for i in 0..25_000 {
        index.targets.push(TargetSummary::new(
            &format!("//pkg{}:t{i}", i % 3),
            "java_library",
            gd_index::IndexSource::Query,
        ));
    }
    index.finish();
    let mut st = RootTree::default();
    for k in ["p:pkg0", "p:pkg1", "p:pkg2"] {
        st.expanded.insert(k.into());
    }
    let (items, count) = tree_items(&index, &st);
    assert_eq!(count, 25_000);
    assert_eq!(items.len(), MAX_ITEMS);
}

#[test]
fn helpers_format_counts_and_ages() {
    assert_eq!(thousands(0), "0");
    assert_eq!(thousands(1234), "1,234");
    assert_eq!(thousands(1_234_567), "1,234,567");
    assert_eq!(age(10_000, 9_000), "just now");
    assert_eq!(age(400_000, 100_000), "5 min ago");
    assert_eq!(age(3 * 3_600_000, 0), "3 h ago");
    assert_eq!(age(2 * 86_400_000, 0), "2 d ago");
}
