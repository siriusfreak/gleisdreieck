use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, abs, plugin};
use openidea_plugin::mock::MockHost;

fn cmd(p: &mut Gleisdreieck, host: &MockHost, id: &str, arg: Option<&str>) -> Result<Option<String>, Error> {
    crate::commands::route(p, id, &host.invocation(), arg)
}

#[test]
fn copy_label_copies_or_notifies_without_the_clipboard_grant() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    assert_eq!(
        cmd(&mut p, &host, "copy-label", Some("tb://java/com/x:app")).unwrap().as_deref(),
        Some("//java/com/x:app")
    );
    assert_eq!(host.clipboard().as_deref(), Some("//java/com/x:app"));
    // From the editor: the single owner of the file.
    host.open_editor(&abs("java/com/x/FooTest.java"), "java", "class FooTest {}", &[]);
    cmd(&mut p, &host, "copy-label", None).unwrap();
    assert_eq!(host.clipboard().as_deref(), Some("//java/com/x:FooTest"));
    let host = MockHost::install().with_capabilities(&["project.read"]);
    let mut p = plugin(&["project.read"]);
    cmd(&mut p, &host, "copy-label", Some("//java/com/x:app")).unwrap();
    assert!(format!("{:?}", host.notifications()).contains("//java/com/x:app"));
}

#[test]
fn jump_to_build_uses_the_index_line_or_finds_the_rule() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    cmd(&mut p, &host, "jump-to-build", Some("//java/com/x:app")).unwrap();
    assert_eq!(host.opened_locations(), [("/project/java/com/x/BUILD.bazel".to_string(), 19, 0)]);
    // Not in the index: BUILD.bazel/BUILD probed, the rule's line found.
    host.add_file("new/BUILD", "# header\n\nfilegroup(\n    name = \"files\",\n)\n");
    cmd(&mut p, &host, "jump-to-build", Some("//new:files")).unwrap();
    assert_eq!(host.opened_locations()[1], ("/project/new/BUILD".to_string(), 2, 0));
    assert!(cmd(&mut p, &host, "jump-to-build", Some("//missing:x")).is_err());
}

#[test]
fn open_label_accepts_console_links_and_plain_labels() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let link = serde_json::json!({"text": "//java/com/x:FooTest", "line": "FAIL: //java/com/x:FooTest (Exit 1)", "argument": null});
    cmd(&mut p, &host, "open-label", Some(&link.to_string())).unwrap();
    assert_eq!(host.opened_locations()[0], ("/project/java/com/x/BUILD.bazel".to_string(), 4, 0));
    // A source-file label opens the file.
    host.add_file("java/com/x/Lib.java", "class Lib {}");
    cmd(&mut p, &host, "open-label", Some("//java/com/x:Lib.java")).unwrap();
    assert_eq!(host.opened_locations()[1], ("/project/java/com/x/Lib.java".to_string(), 0, 0));
    // No argument: asks.
    host.answer_next_prompt(Some(&["//:tool"]));
    cmd(&mut p, &host, "open-label", None).unwrap();
    assert_eq!(host.opened_locations()[2], ("/project/BUILD.bazel".to_string(), 0, 0));
    host.answer_next_prompt(None);
    assert_eq!(cmd(&mut p, &host, "open-label", None).unwrap(), None);
    assert!(cmd(&mut p, &host, "open-label", Some("@rules_x//x:y")).is_err());
    assert_eq!(open_label_text(" //a:b "), "//a:b");
}

#[test]
fn status_menu_runs_the_chosen_command() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    host.answer_next_prompt(Some(&["open-project-view"]));
    // The chosen command is routed (13c's handler may not exist yet; any outcome but a panic is fine).
    let _ = cmd(&mut p, &host, "status-menu", None);
    host.answer_next_prompt(None);
    assert_eq!(cmd(&mut p, &host, "status-menu", None).unwrap(), None);
    cmd(&mut p, &host, "view.refresh", None).unwrap();
    assert_eq!(host.refreshed_views(), [crate::ui::targets::VIEW]);
    assert!(matches!(cmd(&mut p, &host, "view.nothing", None), Err(Error::NotFound(_))));
    let _ = ROOT;
}

#[test]
fn open_label_of_an_unindexed_rule_named_like_a_directory_opens_the_rule() {
    // Runtime m2-run: `//broken:java` with `broken/` excluded from the project view (not in the index) and a
    // directory `broken/java` opened the directory instead of the `java_library(name = "java")`.
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    host.add_file(
        "broken/BUILD",
        "load(\"@rules_java//java:defs.bzl\", \"java_library\")\n\njava_library(\n    name = \"java\",\n    srcs = glob([\"java/**/*.java\"]),\n)\n\ncc_library(\n    name = \"cpp\",\n)\n",
    );
    host.add_dir("broken/java");
    host.add_dir("broken/cpp");
    host.add_dir("broken/data");
    host.add_file("broken/java/A.java", "class A {}");
    cmd(&mut p, &host, "open-label", Some(r#"{"text":"//broken:java","line":"ERROR: ...","argument":null}"#)).unwrap();
    assert_eq!(host.opened_locations()[0], ("/project/broken/BUILD".to_string(), 2, 0));
    cmd(&mut p, &host, "open-label", Some("//broken:cpp")).unwrap();
    assert_eq!(host.opened_locations()[1], ("/project/broken/BUILD".to_string(), 7, 0));
    // A directory that is no rule never opens as a file: the package's BUILD file opens instead.
    cmd(&mut p, &host, "open-label", Some("//broken:data")).unwrap();
    assert_eq!(host.opened_locations()[2], ("/project/broken/BUILD".to_string(), 0, 0));
    // A source file in a sub-directory still opens the file.
    cmd(&mut p, &host, "open-label", Some("//broken:java/A.java")).unwrap();
    assert_eq!(host.opened_locations()[3], ("/project/broken/java/A.java".to_string(), 0, 0));
    assert!(host.opened_locations().iter().all(|(path, _, _)| !path.ends_with("/broken/java")));
}
