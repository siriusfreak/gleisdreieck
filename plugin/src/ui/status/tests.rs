use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, abs, make_busy, plugin};
use openidea_plugin::mock::MockHost;

fn commands(menu: &[StatusMenuEntry]) -> Vec<String> {
    menu.iter()
        .map(|e| match e {
            StatusMenuEntry::Action { command, argument, .. } => {
                format!("{command}{}", argument.as_deref().map(|a| format!(" {a}")).unwrap_or_default())
            }
            StatusMenuEntry::Separator => "--".into(),
            StatusMenuEntry::Header(h) => format!("# {h}"),
        })
        .collect()
}

#[test]
fn file_item_lists_direct_targets_and_executable_dependents() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    on_editor_focused(&mut p, Some(&abs("java/com/x/Lib.java")), &host.invocation());
    let item = &host.status_items()[FILE_ITEM];
    assert_eq!(item.text, "//java/com/x:lib");
    assert_eq!(item.tooltip.as_deref(), Some("Check targets available for the file"));
    let menu = commands(&host.status_menu(FILE_ITEM));
    assert_eq!(
        menu,
        [
            "# //java/com/x:lib",
            "build-target //java/com/x:lib",
            "copy-label //java/com/x:lib",
            "jump-to-build //java/com/x:lib",
            "--",
            "# Executable targets using this file",
            "test-target //java/com/x:FooTest",
            "run-target //java/com/x:app",
        ]
    );
    // A test file: Test entry; nothing depends on it.
    on_editor_focused(&mut p, Some(&abs("java/com/x/FooTest.java")), &host.invocation());
    let menu = commands(&host.status_menu(FILE_ITEM));
    assert!(menu.contains(&"test-target //java/com/x:FooTest".to_string()), "{menu:?}");
    assert!(!menu.contains(&"--".to_string()));
    // Unowned files and no editor hide the item.
    on_editor_focused(&mut p, Some(&abs("README.md")), &host.invocation());
    assert!(!host.status_items().contains_key(FILE_ITEM));
    on_editor_focused(&mut p, Some(&abs("java/com/x/App.java")), &host.invocation());
    assert!(host.status_items().contains_key(FILE_ITEM));
    on_editor_focused(&mut p, None, &host.invocation());
    assert!(!host.status_items().contains_key(FILE_ITEM));
}

#[test]
fn bazel_item_menu_follows_busy_and_grants_and_sets_the_badge() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    assert_eq!(
        commands(&bazel_menu(&p, ROOT)),
        ["# Bazel", "sync", "sync-build", "sync-quick", "--", "show-log", "open-project-view", "open-settings"]
    );
    make_busy(&mut p, ROOT);
    assert!(commands(&bazel_menu(&p, ROOT)).contains(&"sync-cancel".to_string()));
    let q = plugin(&["project.read"]);
    assert!(commands(&bazel_menu(&q, ROOT)).contains(&"open-permissions".to_string()));
    show_status(&p, ROOT, "Bazel: out of date", "BUILD files changed").unwrap();
    let item = &host.status_items()[BAZEL_ITEM];
    assert_eq!((item.text.as_str(), item.tooltip.as_deref()), ("Bazel: out of date", Some("BUILD files changed")));
    assert_eq!(host.view_badges().get(crate::ui::targets::VIEW).map(String::as_str), Some("!"));
    show_status(&p, ROOT, "Bazel: syncing 1/2", "").unwrap();
    assert_eq!(
        host.view_badges().get(crate::ui::targets::VIEW).map(String::as_str),
        Some("!"),
        "unchanged while syncing"
    );
    show_status(&p, ROOT, "Bazel: synced", "").unwrap();
    assert!(!host.view_badges().contains_key(crate::ui::targets::VIEW));
    assert_eq!(badge_for("Bazel: sync failed"), Some(Some("!")));
    assert_eq!(badge_for("Bazel: waiting for another command"), None);
}
