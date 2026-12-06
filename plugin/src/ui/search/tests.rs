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
