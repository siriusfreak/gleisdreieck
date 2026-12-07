use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, plugin};
use openidea_plugin::mock::MockHost;

#[test]
fn search_ranks_labels_and_points_at_the_build_definition() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let page = search(&mut p, CATEGORY, "footest", 50, &host.invocation()).unwrap();
    assert!(!page.has_more);
    let titles: Vec<&str> = page.items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["//java/com/x:FooTest"]);
    let item = &page.items[0];
    assert_eq!(item.description.as_deref(), Some("java_test"));
    let SearchTarget::Location(l) = &item.target else { panic!("{:?}", item.target) };
    assert_eq!((l.path.as_str(), l.range.start.line), ("/project/java/com/x/BUILD.bazel", 4));
    // Paging: has_more when more hits than the limit.
    let page = search(&mut p, CATEGORY, "test", 2, &host.invocation()).unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.has_more);
    // Without a known line: the jump-to-build command.
    let mut q = crate::run::testutil::plugin_with(ALL_CAPS, {
        let mut t = crate::run::testutil::summary("//a:b", "java_library", 1, &[]);
        t.build_line = None;
        vec![t]
    });
    let page = search(&mut q, CATEGORY, "b", 10, &host.invocation()).unwrap();
    assert_eq!(page.items[0].target, SearchTarget::Command { id: "jump-to-build".into(), arg: Some("//a:b".into()) });
    let _ = ROOT;
}

#[test]
fn other_categories_and_unsynced_projects() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    assert!(search(&mut p, "files", "x", 10, &host.invocation()).is_err());
    let mut empty = crate::state::Gleisdreieck::default();
    assert_eq!(search(&mut empty, CATEGORY, "x", 10, &host.invocation()).unwrap(), SearchPage::default());
}

mod daemon {
    use super::*;
    use crate::run::launch::remote::testkit::{DaemonPlugin, daemon_plugin, mirror_peer, peer, sample_index};
    use gd_proto::methods::{self as m, Method};
    use gd_proto::testkit::Script;

    #[test]
    fn one_target_search_per_call_with_the_fallback_items() {
        let host = MockHost::install().with_capabilities(ALL_CAPS);
        let mut local = plugin(ALL_CAPS);
        let want = search(&mut local, CATEGORY, "test", 2, &host.invocation()).unwrap();
        drop(host);
        let mut d = daemon_plugin(mirror_peer(sample_index()), 10);
        let ctx = d.host.invocation();
        let got = search(&mut d.p, CATEGORY, "test", 2, &ctx).unwrap();
        assert_eq!(got, want);
        assert!(got.has_more);
        assert_eq!(d.sent(m::TargetSearch::NAME), 1);
        let req = d.peer.requests().into_iter().find(|r| r.method == m::TargetSearch::NAME).unwrap();
        assert_eq!(req.params::<m::TargetSearch>().unwrap().page.limit, 2);
        let page = search(&mut d.p, CATEGORY, "footest", 50, &ctx).unwrap();
        let SearchTarget::Location(l) = &page.items[0].target else { panic!() };
        assert_eq!((l.path.as_str(), l.range.start.line), ("/project/java/com/x/BUILD.bazel", 4));
        assert_eq!(d.sent(m::TargetSearch::NAME), 2);
        assert!(DaemonPlugin::waited_us("search") <= 300_000);
    }

    #[test]
    fn a_slow_search_is_given_up_at_300_ms_and_cancelled_by_the_next() {
        let peer = peer();
        peer.on(m::TargetSearch::NAME, |_| Script::Silence);
        let mut d = daemon_plugin(peer, 10);
        let ctx = d.host.invocation();
        assert_eq!(search(&mut d.p, CATEGORY, "a", 50, &ctx).unwrap(), SearchPage::default());
        let first = DaemonPlugin::waited_us("search");
        assert!((290_000..=300_000).contains(&first), "{first}");
        search(&mut d.p, CATEGORY, "ab", 50, &ctx).unwrap();
        let ids: Vec<u64> =
            d.peer.requests().into_iter().filter(|r| r.method == m::TargetSearch::NAME).map(|r| r.id).collect();
        let cancels: Vec<m::CancelParams> = d
            .peer
            .requests()
            .into_iter()
            .filter(|r| r.method == m::Cancel::NAME)
            .map(|r| r.params::<m::Cancel>().unwrap())
            .collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(cancels, [m::CancelParams { ids: vec![ids[0]] }]);
        assert!(DaemonPlugin::waited_us("search") <= 300_000);
    }
}
