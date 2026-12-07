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

/// A plugin whose root's meta carries a `TooLarge` marker (the state after a sync stopped at an in-IDE guard and a
/// restart), with the sample index kept.
fn too_large_plugin() -> (crate::state::Gleisdreieck, gd_engine::TooLarge) {
    use gd_engine::persist::{Meta, SnapshotCommit, root_hash};
    let t = gd_engine::TooLarge::new(gd_engine::Guard::Targets, 40_000, 40_001);
    let mut p = crate::state::Gleisdreieck {
        caps: crate::state::CapSet::from_capabilities(&ALL_CAPS.iter().map(|c| (*c).to_string()).collect::<Vec<_>>()),
        ..Default::default()
    };
    p.roots.insert(ROOT.to_string(), crate::state::ProjectUi::default());
    let mut index = gd_index::TargetIndex::default();
    index.targets = crate::run::testutil::sample_targets();
    index.finish();
    let mut io = gd_engine::fake::FakeIo::new();
    let mut c = SnapshotCommit::new(&root_hash(ROOT));
    c.write_shard(&mut io, "{}").unwrap();
    c.write_index(&mut io, &index).unwrap();
    c.write_runconfigs(&mut io, "[]").unwrap();
    let mut meta = Meta::new(ROOT);
    meta.too_large = Some(t);
    c.commit(&mut io, &mut meta, 1, gd_sync::snapshot::Outcome::Complete).unwrap();
    assert!(p.engine.preload(&mut io, ROOT, u32::MAX));
    assert_eq!(p.engine.project(ROOT).unwrap().too_large, Some(t));
    (p, t)
}

#[test]
fn a_too_large_root_shows_the_large_repository_row_above_the_kept_targets() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    host.add_file("/project/MODULE.bazel", "");
    let (mut p, _) = too_large_plugin();
    let ctx = host.invocation();
    let v = render(&mut p, VIEW, None, &ctx).unwrap();
    let t = tree(&v);
    assert_eq!(t[0], (LARGE_KEY.to_string(), None, gd_engine::TooLarge::ROW.to_string()));
    // The previous targets stay (editing and the tree keep working).
    assert_eq!(&keys(&v)[1..], ["p:", "p:cc", "d:go", "d:java", "p:py", "d:tools"]);
    let status = v.status.as_deref().unwrap();
    assert!(status.contains("too large for in-IDE mode"), "{status}");
    // Activating the row opens (here: creates) the project view.
    handle(&mut p, VIEW, ViewEvent::Activate(LARGE_KEY.into()), &ctx).unwrap();
    assert_eq!(host.opened_locations(), [("/project/.bazelbsp/.bazelproject".to_string(), 0, 0)]);
    // Without the marker there is no such row.
    let mut q = plugin(ALL_CAPS);
    assert!(!keys(&render(&mut q, VIEW, None, &ctx).unwrap()).iter().any(|k| k == LARGE_KEY));
}

#[test]
fn the_too_large_marker_does_not_hide_a_later_failure() {
    use gd_engine::SyncStatus;
    let (_, t) = too_large_plugin();
    // The failure that set the marker reads "too large" once.
    assert_eq!(local_when(&SyncStatus::Failed(t.reason()), Some(&t), 0), "too large for in-IDE mode");
    // A later failure (a partial sync) keeps its own word; the marker is named next to it.
    let later = SyncStatus::Failed("bazel query failed (exit 7)".into());
    assert_eq!(local_when(&later, Some(&t), 0), "sync failed · too large for in-IDE mode");
    assert_eq!(local_when(&later, None, 0), "sync failed");
    assert_eq!(local_when(&SyncStatus::OutOfDate, Some(&t), 0), "out of date · too large for in-IDE mode");
    let synced = SyncStatus::Synced { at_ms: 0, partial: false };
    assert_eq!(local_when(&synced, Some(&t), 30_000), "synced just now · too large for in-IDE mode");
    assert_eq!(local_when(&synced, None, 30_000), "synced just now");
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
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let targets: Vec<TargetSummary> = (0..25_000)
        .map(|i| TargetSummary::new(&format!("//pkg{}:t{i}", i % 3), "java_library", gd_index::IndexSource::Query))
        .collect();
    let mut p = crate::run::testutil::plugin_with(ALL_CAPS, targets);
    let ctx = host.invocation();
    for k in ["p:pkg0", "p:pkg1", "p:pkg2"] {
        handle(&mut p, VIEW, ViewEvent::Expand(k.into()), &ctx).unwrap();
    }
    let v = render(&mut p, VIEW, None, &ctx).unwrap();
    assert!(v.status.as_deref().unwrap().starts_with("25,000 targets"), "{:?}", v.status);
    assert_eq!(keys(&v).len(), MAX_ITEMS);
    assert!(p.ui.get(ROOT).unwrap().cached_items() <= MAX_CACHED_ITEMS + 8_334);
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

/// `perf_`: the fallback view at the in-IDE guard (40 000 targets, 4 000 packages, 20 expanded nodes): first render
/// (fills the page cache) and a re-render from the cache. Budget: a view render stays well below the host's 5 s;
/// asserted ≤ 3 × 100 ms native.
#[test]
#[ignore = "perf: scripts/perf.sh"]
fn perf_targets_view_fallback_at_the_in_ide_guard() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let targets: Vec<TargetSummary> = (0..40_000)
        .map(|i| {
            let pkg = format!("a{}/b{}/c{}", i % 10, (i / 10) % 20, (i / 200) % 20);
            let kind = ["java_library", "java_test", "java_binary"][i % 3];
            TargetSummary::new(&format!("//{pkg}:t{i}"), kind, gd_index::IndexSource::Query)
        })
        .collect();
    let mut p = crate::run::testutil::plugin_with(ALL_CAPS, targets);
    let ctx = host.invocation();
    for a in 0..4 {
        for k in [format!("d:a{a}"), format!("d:a{a}/b{a}"), format!("p:a{a}/b{a}/c{a}"), format!("p:a{a}/b{a}/c1{a}")]
        {
            handle(&mut p, VIEW, ViewEvent::Expand(k), &ctx).unwrap();
        }
    }
    let t = std::time::Instant::now();
    let v = render(&mut p, VIEW, None, &ctx).unwrap();
    let first = t.elapsed();
    let t = std::time::Instant::now();
    let again = render(&mut p, VIEW, None, &ctx).unwrap();
    let cached = t.elapsed();
    assert_eq!(v.body, again.body);
    println!(
        "perf_targets_view_fallback_at_the_in_ide_guard: first {first:?}, cached {cached:?}, {} items",
        keys(&v).len()
    );
    assert!(first.as_millis() <= 300 && cached.as_millis() <= 300, "{first:?} / {cached:?}");
}

// ------------------------------------------------------------------------------------------------ daemon mode (WP26)

mod daemon {
    use super::*;
    use crate::run::launch::remote::testkit::{
        DaemonPlugin, daemon_plugin, mirror_peer, peer, sample_index, synthetic_peer, synthetic_targets,
    };
    use gd_proto::methods::{self as m, Method};
    use gd_proto::testkit::Script;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn expand(d: &mut DaemonPlugin, key: &str) {
        let ctx = d.host.invocation();
        handle(&mut d.p, VIEW, ViewEvent::Expand(key.into()), &ctx).unwrap();
    }

    fn view(d: &mut DaemonPlugin) -> View {
        let ctx = d.host.invocation();
        render(&mut d.p, VIEW, None, &ctx).unwrap()
    }

    #[test]
    fn the_daemon_tree_matches_the_fallback_tree() {
        // Same index behind the daemon and in memory: same items (keys, parents, labels, details).
        let host = MockHost::install().with_capabilities(ALL_CAPS);
        let mut local = plugin(ALL_CAPS);
        let ctx = host.invocation();
        let opened = ["d:java", "d:java/com", "p:java/com/x", "p:", "d:tools", "d:tools/gen", "p:tools/gen"];
        for k in opened {
            handle(&mut local, VIEW, ViewEvent::Expand(k.into()), &ctx).unwrap();
        }
        let want = render(&mut local, VIEW, None, &ctx).unwrap();
        drop(host);
        let mut d = daemon_plugin(mirror_peer(sample_index()), 10);
        for k in opened {
            expand(&mut d, k);
        }
        let got = view(&mut d);
        let (Body::Tree(a), Body::Tree(b)) = (&want.body, &got.body) else { panic!("{got:?}") };
        assert_eq!(a, b);
        // One page request per visible expanded node (`d:tools/gen` is a package, so no such node) and the top level
        // (+ package.targets for the rule classes of a package's first page).
        assert_eq!(d.sent(m::TreeChildren::NAME), opened.len());
        assert_eq!(d.sent(m::PackageTargets::NAME), 3);
        // Cached: a second render asks nothing.
        let before = d.peer.requests().len();
        let again = view(&mut d);
        assert_eq!(again.body, got.body);
        assert_eq!(d.peer.requests().len(), before);
        let ids: Vec<&str> = got.toolbar.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["sync", "sync-build", "filter", "scope", "collapse", "open-pv"]);
        let status = got.status.unwrap();
        assert!(status.starts_with("10 targets · indexed · filter: all"), "{status}");
        assert!(DaemonPlugin::waited_us("view") <= 1_000_000);
    }

    #[test]
    fn a_new_generation_refetches_and_the_filter_is_sent() {
        let mut d = daemon_plugin(mirror_peer(sample_index()), 10);
        expand(&mut d, "d:java");
        view(&mut d);
        let n = d.sent(m::TreeChildren::NAME);
        d.client.with(|c| c.meta.g += 1);
        view(&mut d);
        assert_eq!(d.sent(m::TreeChildren::NAME), 2 * n);
        let ctx = d.host.invocation();
        handle(&mut d.p, VIEW, ViewEvent::Button("filter".into()), &ctx).unwrap();
        let v = view(&mut d);
        assert!(v.status.unwrap().contains("filter: runnable"));
        let last = d.peer.requests().into_iter().rfind(|r| r.method == m::TreeChildren::NAME).unwrap();
        let params = last.params::<m::TreeChildren>().unwrap();
        assert_eq!(params.filter.kind, gd_proto::KindFilterWire::Runnable);
        assert!(!params.filter.scope_only, "10 targets: below largeRepoTargets");
    }

    #[test]
    fn scope_only_defaults_on_for_large_indexes_and_toggles() {
        let mut d = daemon_plugin(mirror_peer(sample_index()), 2_000_000);
        let v = view(&mut d);
        assert!(v.status.as_deref().unwrap().contains("project scope"), "{:?}", v.status);
        let scope = v.toolbar.iter().find(|b| b.id == "scope").unwrap();
        assert_eq!(scope.label, "Scope: project view");
        let req = d.peer.requests().into_iter().rfind(|r| r.method == m::TreeChildren::NAME).unwrap();
        assert!(req.params::<m::TreeChildren>().unwrap().filter.scope_only);
        let ctx = d.host.invocation();
        handle(&mut d.p, VIEW, ViewEvent::Button("scope".into()), &ctx).unwrap();
        let v = view(&mut d);
        assert!(!v.status.as_deref().unwrap().contains("project scope"));
        let req = d.peer.requests().into_iter().rfind(|r| r.method == m::TreeChildren::NAME).unwrap();
        assert!(!req.params::<m::TreeChildren>().unwrap().filter.scope_only);
    }

    #[test]
    fn big_packages_page_with_more_nodes_expanded_in_place() {
        let mut d = daemon_plugin(synthetic_peer(Arc::default()), synthetic_targets());
        d.p.ui.get_mut(ROOT).scope_only = Some(false);
        let v = view(&mut d);
        let k = keys(&v);
        assert_eq!(k.len(), 51);
        assert_eq!(k.last().map(String::as_str), Some("p:huge"));
        expand(&mut d, "p:huge");
        let t = tree(&view(&mut d));
        let kids: Vec<_> = t.iter().filter(|(_, p, _)| p.as_deref() == Some("p:huge")).collect();
        assert_eq!(kids.len(), 500);
        assert_eq!(kids.last().unwrap().0, "m:huge#499");
        assert_eq!(kids.last().unwrap().2, "more…");
        // Rule classes from `package.targets` (first page); the "more…" page shows kind words.
        let first = t.iter().position(|(k, ..)| k == "tt://huge:t000000").unwrap();
        let Body::Tree(items) = view(&mut d).body else { panic!() };
        assert_eq!(items[first].detail.as_deref(), Some("sh_test"));
        expand(&mut d, "m:huge#499");
        let t = tree(&view(&mut d));
        let kids: Vec<_> = t.iter().filter(|(_, p, _)| p.as_deref() == Some("p:huge")).collect();
        assert_eq!(kids.len(), 999, "the next 499 replace the more… node, followed by the next more…");
        assert!(kids.iter().any(|(k, ..)| k == "tb://huge:t000997"));
        assert_eq!(kids.last().unwrap().0, "m:huge#998");
        // A directory with more than 500 children pages with a continuation node.
        expand(&mut d, "d:d00");
        expand(&mut d, "d:d00/s00");
        let t = tree(&view(&mut d));
        let pk: Vec<_> = t.iter().filter(|(_, p, _)| p.as_deref() == Some("d:d00/s00")).collect();
        assert_eq!(pk.len(), 100);
        assert!(d.p.ui.get(ROOT).unwrap().cached_items() <= MAX_CACHED_ITEMS);
    }

    #[test]
    fn late_pages_render_loading_and_the_tick_refreshes() {
        let peer = mirror_peer(sample_index());
        // The first top-level page takes longer than the render budget (1 s).
        let calls = Arc::new(AtomicU64::new(0));
        let c = calls.clone();
        let index = Arc::new(sample_index());
        peer.on(m::TreeChildren::NAME, move |r| {
            let p = r.params::<m::TreeChildren>().unwrap();
            let mut q: &gd_index::TargetIndex = &index;
            let page: gd_proto::Page<gd_proto::TreeNodeWire> =
                q.tree_children(&NodeKey(p.node), &p.filter.into(), &p.page.into()).ready().unwrap().into();
            let n = c.fetch_add(1, Ordering::Relaxed);
            if n == 0 { Script::reply(&page).after(1500) } else { Script::reply(&page) }
        });
        let mut d = daemon_plugin(peer, 10);
        let v = view(&mut d);
        let t = tree(&v);
        assert_eq!(t, [("…:".to_string(), None, LOADING.to_string())]);
        assert!(v.status.unwrap().contains("Loading…"));
        let waited = DaemonPlugin::waited_us("view");
        assert!((900_000..=1_000_000).contains(&waited), "{waited}");
        assert!(d.p.ui.get(ROOT).unwrap().loading());
        // The tick claims the page when it arrives (no waiting) and refreshes the view.
        assert!(on_tick(&mut d.p, ROOT));
        assert!(d.host.refreshed_views().is_empty());
        d.advance(600);
        assert!(!on_tick(&mut d.p, ROOT));
        assert_eq!(d.host.refreshed_views(), [VIEW]);
        assert!(DaemonPlugin::waited_us("view_tick") <= 10_000);
        let v = view(&mut d);
        assert_eq!(keys(&v), ["p:", "p:cc", "d:go", "d:java", "p:py", "d:tools"]);
        assert_eq!(calls.load(Ordering::Relaxed), 1, "served from the late page");
    }

    #[test]
    fn a_late_or_busy_page_arms_the_root_tick_which_refreshes_the_view() {
        // The root's tick may be idle (stopped 30 s after the last busy status): a render that leaves a page in
        // flight, or a busy page to ask again, must arm it, or the "Loading…" row stays.
        let index = Arc::new(sample_index());
        let calls = Arc::new(AtomicU64::new(0));
        let c = calls.clone();
        let peer = mirror_peer(sample_index());
        peer.on(m::TreeChildren::NAME, move |r| {
            let p = r.params::<m::TreeChildren>().unwrap();
            let mut q: &gd_index::TargetIndex = &index;
            let page: gd_proto::Page<gd_proto::TreeNodeWire> =
                q.tree_children(&NodeKey(p.node), &p.filter.into(), &p.page.into()).ready().unwrap().into();
            match c.fetch_add(1, Ordering::Relaxed) {
                0 => Script::reply(&page).after(1500),
                1 => Script::error(gd_proto::ErrorCode::Busy, "busy"),
                _ => Script::reply(&page),
            }
        });
        let mut d = daemon_plugin(peer, 10);
        let timer = crate::events::tick_timer(ROOT);
        let _ = d.host.fire_timer(&timer);
        assert!(!d.host.timers().contains_key(&timer));
        assert_eq!(tree(&view(&mut d)), [("…:".to_string(), None, LOADING.to_string())]);
        assert!(d.host.timers().contains_key(&timer), "late page: tick armed {:?}", d.host.timers());
        d.advance(600);
        assert!(!on_tick(&mut d.p, ROOT));
        assert_eq!(d.host.refreshed_views(), [VIEW]);
        // Expanding a node whose page comes back busy: "Loading…", the tick armed, and the next tick re-renders.
        expand(&mut d, "d:java");
        let _ = d.host.fire_timer(&timer);
        let before = d.host.refreshed_views().len();
        let t = tree(&view(&mut d));
        assert!(t.iter().any(|(k, _, l)| k == "…:d:java" && l == LOADING), "{t:?}");
        assert!(!d.p.ui.get(ROOT).unwrap().loading());
        assert!(d.host.timers().contains_key(&timer));
        assert!(!on_tick(&mut d.p, ROOT));
        assert_eq!(d.host.refreshed_views().len(), before + 1, "the tick asks for a new render");
        let t = tree(&view(&mut d));
        assert!(t.iter().any(|(k, ..)| k.starts_with("d:java/") || k.starts_with("p:java/")), "{t:?}");
        assert!(!on_tick(&mut d.p, ROOT));
        assert_eq!(d.host.refreshed_views().len(), before + 1, "no further refresh once loaded");
    }

    #[test]
    fn a_silent_daemon_costs_one_second_at_most_and_errors_show() {
        let peer = peer();
        peer.fallback(|r| if r.method == m::HelloM::NAME { Script::Default } else { Script::Silence });
        let mut d = daemon_plugin(peer, 10);
        for k in ["d:a", "d:b", "p:c"] {
            expand(&mut d, k);
        }
        view(&mut d);
        assert!(DaemonPlugin::waited_us("view") <= 1_000_000);
        // Errors other than busy are shown in place of the children.
        let peer = super::super::super::super::run::launch::remote::testkit::peer();
        peer.on(m::TreeChildren::NAME, |_| Script::error(gd_proto::ErrorCode::Internal, "boom"));
        let mut d = daemon_plugin(peer, 10);
        let t = tree(&view(&mut d));
        assert_eq!(t.len(), 1);
        assert!(t[0].2.contains("boom"), "{t:?}");
        // Not connected.
        d.client.with(|c| c.disconnect(crate::daemon::conn::Dead::Closed));
        let v = view(&mut d);
        assert!(matches!(v.body, Body::Message(_)));
    }

    #[test]
    fn daemon_details_use_target_info_and_graph_edges() {
        let mut d = daemon_plugin(mirror_peer(sample_index()), 10);
        d.host.add_file(
            "java/com/x/BUILD.bazel",
            "java_library(\n    name = \"lib\",\n)\n\njava_test(\n    name = \"FooTest\",\n    srcs = [\"FooTest.java\"],\n)\n",
        );
        let ctx = d.host.invocation();
        let tabs = detail(&mut d.p, VIEW, "tt://java/com/x:FooTest", &ctx).unwrap();
        let Pane::Text(info) = &tabs[0].body else { panic!() };
        for want in
            ["Kind: java_test", "Test class: com.x.FooTest", "Direct dependencies: 1", "java/com/x/FooTest.java"]
        {
            assert!(info.contains(want), "{want} in {info}");
        }
        let Pane::Text(build) = &tabs[1].body else { panic!() };
        assert!(build.starts_with("java_test("));
        assert!(matches!(&tabs[2].body, Pane::Log(_)));
        let Pane::Text(deps) = &tabs[3].body else { panic!("{:?}", tabs[3].body) };
        assert!(deps.contains("//java/com/x:lib"), "{deps}");
        assert_eq!(d.sent(m::TargetInfo::NAME), 1);
        assert_eq!(d.sent(m::GraphEdges::NAME), 1);
        let tabs = detail(&mut d.p, VIEW, "p:java/com/x", &ctx).unwrap();
        let Pane::Text(t) = &tabs[0].body else { panic!() };
        assert!(t.contains("4 targets (2 tests, 1 binaries)"), "{t}");
        let tabs = detail(&mut d.p, VIEW, "d:java", &ctx).unwrap();
        let Pane::Text(t) = &tabs[0].body else { panic!() };
        assert!(t.contains("4 targets below"), "{t}");
        assert!(DaemonPlugin::waited_us("detail") <= 1_000_000);
        // Reveal: ancestors from `package.lookup`.
        reveal(&mut d.p, ROOT, "//java/com/x:app");
        let e = &d.p.ui.get(ROOT).unwrap().expanded;
        assert!(e.contains("p:java/com/x") && e.contains("d:java/com") && e.contains("d:java"), "{e:?}");
    }

    #[test]
    fn long_child_lists_continue_page_by_page() {
        let peer = peer();
        peer.on_typed::<m::TreeChildren>(|p| {
            let all: Vec<gd_proto::TreeNodeWire> = (0..1200)
                .map(|i| gd_proto::TreeNodeWire {
                    key: format!("d:dir{i:04}"),
                    label: format!("dir{i:04}"),
                    kind: gd_proto::TreeKindWire::Dir,
                    expandable: true,
                    ..Default::default()
                })
                .collect();
            let from: usize = p.page.cursor.as_deref().and_then(|c| c.parse().ok()).unwrap_or(0);
            let end = (from + p.page.limit as usize).min(all.len());
            Ok(gd_proto::Page {
                items: all[from..end].to_vec(),
                next: (end < all.len()).then(|| end.to_string()),
                ..Default::default()
            })
        });
        let mut d = daemon_plugin(peer, 10);
        let k = keys(&view(&mut d));
        assert_eq!(k.len(), 501);
        assert_eq!(k.last().map(String::as_str), Some("+:#1"));
        expand(&mut d, "+:#1");
        let k = keys(&view(&mut d));
        assert_eq!(k.len(), 1001);
        assert_eq!((k[999].as_str(), k[1000].as_str()), ("d:dir0999", "+:#2"));
        expand(&mut d, "+:#2");
        let k = keys(&view(&mut d));
        assert_eq!(k.len(), 1200);
        assert_eq!(d.sent(m::TreeChildren::NAME), 3);
        let cursors: Vec<Option<String>> = d
            .peer
            .requests()
            .into_iter()
            .filter(|r| r.method == m::TreeChildren::NAME)
            .map(|r| r.params::<m::TreeChildren>().unwrap().page.cursor)
            .collect();
        assert_eq!(cursors, [None, Some("500".into()), Some("1000".into())]);
    }

    /// One expansion of a 5 M-target workspace, plugin side (render minus the scripted daemon's handler time).
    fn expansion_us(d: &mut DaemonPlugin, key: &str, peer_us: &AtomicU64) -> u64 {
        expand(d, key);
        let before = peer_us.load(Ordering::Relaxed);
        let t = std::time::Instant::now();
        let v = view(d);
        let total = u64::try_from(t.elapsed().as_micros()).unwrap();
        assert!(matches!(v.body, Body::Tree(_)));
        total.saturating_sub(peer_us.load(Ordering::Relaxed) - before)
    }

    #[test]
    fn expansions_of_a_five_million_target_workspace_fetch_only_the_visible_nodes() {
        let peer_us = Arc::new(AtomicU64::new(0));
        let mut d = daemon_plugin(synthetic_peer(peer_us.clone()), synthetic_targets());
        view(&mut d);
        for k in ["d:d07", "d:d07/s13", "p:d07/s13/p042", "p:huge"] {
            expansion_us(&mut d, k, &peer_us);
        }
        // Requests: top level + 4 expanded nodes (+ 2 package.targets); nothing proportional to the 5 M targets.
        assert_eq!(d.sent(m::TreeChildren::NAME), 5);
        assert_eq!(d.sent(m::PackageTargets::NAME), 2);
        let st = d.p.ui.get(ROOT).unwrap();
        assert!(st.cached_items() < 1_000, "{}", st.cached_items());
    }

    /// `perf_`: ≤ 20 ms plugin side per expansion with a 5 M-target peer (asserted at 3×; release, native).
    #[test]
    #[ignore = "perf: scripts/perf.sh"]
    fn perf_targets_view_expansion_at_five_million_targets() {
        let peer_us = Arc::new(AtomicU64::new(0));
        let mut d = daemon_plugin(synthetic_peer(peer_us.clone()), synthetic_targets());
        d.p.ui.get_mut(ROOT).scope_only = Some(false);
        view(&mut d);
        let mut worst = 0u64;
        let mut all = Vec::new();
        for t in 0..10u32 {
            for k in [format!("d:d{t:02}"), format!("d:d{t:02}/s{t:02}"), format!("p:d{t:02}/s{t:02}/p{t:03}")] {
                let us = expansion_us(&mut d, &k, &peer_us);
                worst = worst.max(us);
                all.push(us);
            }
        }
        let us = expansion_us(&mut d, "p:huge", &peer_us);
        let huge = us;
        let us2 = expansion_us(&mut d, "m:huge#499", &peer_us);
        worst = worst.max(huge).max(us2);
        all.sort_unstable();
        let p50 = all[all.len() / 2];
        println!(
            "perf_targets_view_expansion_at_five_million_targets: p50 {p50} µs, worst {worst} µs (huge package {huge} µs, more… {us2} µs), {} items cached",
            d.p.ui.get(ROOT).unwrap().cached_items()
        );
        assert!(worst <= 60_000, "{worst} µs > 3 × 20 ms");
    }
}

// ------------------------------------------------------------------------------------------------ IndexQuery lint (WP26)

/// §6.3 lint extended to the UI and run modules (WP26 acceptance): no whole-index scans (`targets.iter()`, unpaged
/// `packages()`) and no direct fallback-index reads (`run::index`, `run::target`, `engine.project`, `.index`) outside
/// the seam in WP26's modules; each remaining occurrence is a fallback-only read listed here with its reason.
#[test]
fn ui_and_run_modules_read_the_index_through_the_seam() {
    const PATTERNS: &[&str] = &[
        "targets.iter()",
        ".packages()",
        "run::index(",
        "super::index(",
        "run::target(",
        "super::target(",
        "kind_of_label(",
        "engine.project(",
        ".index.",
        ".index)",
        "&s.index",
    ];
    let allowed: BTreeMap<(&str, &str), usize> = BTreeMap::from([
        // Fallback status line + the page-cache fingerprint (sync status, target count).
        (("ui/targets.rs", "engine.project("), 1),
        (("ui/targets.rs", ".index."), 1),
        // Fallback only: the in-IDE engine computes the run configurations from its whole (≤ 40 000) index.
        (("run/configs.rs", "super::index("), 1),
        // `bazel info` facts of the fallback engine (execution root, bazel-testlogs), not index reads.
        (("run/launch.rs", "engine.project("), 1),
        (("run/tests.rs", "engine.project("), 1),
        // The BUILD index's packages (the file-system view, not the target index).
        (("editor/projectview.rs", ".packages()"), 1),
    ]);
    let files = [
        "ui/targets.rs",
        "ui/search.rs",
        "ui/mcp.rs",
        "run/anything.rs",
        "run/configs.rs",
        "run/gutter.rs",
        "run/launch.rs",
        "run/launch/remote.rs",
        "run/tests.rs",
        "editor/projectview.rs",
        "editor/projectview/common.rs",
    ];
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for f in files {
        let text = std::fs::read_to_string(src.join(f)).unwrap();
        for pat in PATTERNS {
            let n: usize = text
                .lines()
                .map(str::trim_start)
                .filter(|l| !l.starts_with("//"))
                .map(|l| l.split(" // ").next().unwrap_or(l).matches(pat).count())
                .sum();
            let ok = allowed.get(&(f, *pat)).copied().unwrap_or(0);
            assert!(n <= ok, "{f}: {n} × `{pat}` (allowed {ok}): read through daemon::backend::with_index (§6.3)");
        }
    }
}
