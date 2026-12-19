//! 13c command handlers: argument → pattern mapping (§4.2.4, §4.3) and the queueing of engine requests.

use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, plugin};
use openidea_plugin::mock::MockHost;

fn host() -> MockHost {
    let h = MockHost::install().with_capabilities(ALL_CAPS);
    h.set_setting("syncOnOpen", "\"never\"");
    h.add_file("/project/MODULE.bazel", "");
    h.add_file("/project/BUILD.bazel", "");
    h.add_dir("/project/java");
    h.add_dir("/project/java/com/x");
    h.add_file("/project/java/com/x/BUILD.bazel", "java_library(name = \"lib\")\n");
    h.add_file("/project/java/com/x/Lib.java", "class Lib {}");
    h.add_file("/project/java/com/x/Untracked.java", "class U {}");
    h
}

fn run(p: &mut Gleisdreieck, h: &MockHost, id: &str, arg: Option<&str>) -> Result<Option<String>, Error> {
    route(p, id, &h.invocation(), arg)
}

fn tick_armed(h: &MockHost) -> bool {
    h.timers().contains_key(&events::tick_timer(ROOT))
}

#[test]
fn selection_patterns_follow_the_partial_sync_rules() {
    let h = host();
    let p = plugin(ALL_CAPS);
    let ctx = h.invocation();
    let tree = r#"{"path":"/project/java/com/x","paths":["/project/java/com/x","/project/java/com/x/BUILD.bazel","/project/java/com/x/Lib.java","/project/BUILD.bazel"]}"#;
    assert_eq!(
        selection_patterns(&p, &ctx, ROOT, Some(tree)).unwrap(),
        ["//java/com/x/...", "//java/com/x:all", "//:all"],
        "directory → //dir/..., BUILD file and source file → //pkg:all (deduplicated)"
    );
    assert_eq!(selection_patterns(&p, &ctx, ROOT, Some("p:java/com/x")).unwrap(), ["//java/com/x/..."]);
    assert_eq!(selection_patterns(&p, &ctx, ROOT, Some("d:java")).unwrap(), ["//java/..."]);
    assert_eq!(selection_patterns(&p, &ctx, ROOT, Some("p:")).unwrap(), ["//..."]);
    assert_eq!(selection_patterns(&p, &ctx, ROOT, Some("/project")).unwrap(), ["//..."]);
    assert_eq!(selection_patterns(&p, &ctx, ROOT, Some("//java/...")).unwrap(), ["//java/..."]);
    // A file no target owns falls back to its directory's package.
    assert_eq!(
        selection_patterns(&p, &ctx, ROOT, Some("/project/java/com/x/Untracked.java")).unwrap(),
        ["//java/com/x:all"]
    );
    // Without an argument: the selection, then the active editor.
    h.select_paths(&["/project/java"]);
    assert_eq!(selection_patterns(&p, &ctx, ROOT, None).unwrap(), ["//java/..."]);
    h.select_paths(&[]);
    assert!(matches!(selection_patterns(&p, &ctx, ROOT, None), Err(Error::Invalid(_))));
    h.open_editor("/project/java/com/x/Lib.java", "java", "class Lib {}", &[]);
    assert_eq!(selection_patterns(&p, &ctx, ROOT, None).unwrap(), ["//java/com/x:all"]);
    // Paths outside the project are ignored.
    assert!(selection_patterns(&p, &ctx, ROOT, Some(r#"["/elsewhere/x"]"#)).is_err());
}

#[test]
fn arg_paths_accepts_tree_json_arrays_and_plain_paths() {
    let h = host();
    let ctx = h.invocation();
    assert_eq!(arg_paths(&ctx, Some(r#"{"path":"/a/b"}"#)), ["/a/b"]);
    assert_eq!(arg_paths(&ctx, Some(r#"{"path":"/a","paths":["/a","/b"]}"#)), ["/a", "/b"]);
    assert_eq!(arg_paths(&ctx, Some(r#"["/x/"]"#)), ["/x"]);
    assert_eq!(arg_paths(&ctx, Some("/plain/path")), ["/plain/path"]);
    assert!(arg_paths(&ctx, Some("//a:b")).is_empty());
    assert!(arg_paths(&ctx, Some("{broken")).is_empty());
    h.select_paths(&["/s"]);
    assert_eq!(arg_paths(&ctx, None), ["/s"]);
    assert_eq!(arg_paths(&ctx, Some("  ")), ["/s"]);
}

#[test]
fn build_target_takes_labels_patterns_view_keys_or_a_pick() {
    let h = host();
    let p = plugin(ALL_CAPS);
    assert_eq!(
        build_target_arg(&p, ROOT, Some("tt://java/com/x:FooTest")).unwrap().as_deref(),
        Some("//java/com/x:FooTest")
    );
    assert_eq!(build_target_arg(&p, ROOT, Some("@@//java/com/x:lib")).unwrap().as_deref(), Some("//java/com/x:lib"));
    assert_eq!(build_target_arg(&p, ROOT, Some("//java/...")).unwrap().as_deref(), Some("//java/..."));
    assert_eq!(build_target_arg(&p, ROOT, Some("//java:all")).unwrap().as_deref(), Some("//java:all"));
    assert_eq!(
        build_target_arg(&p, ROOT, Some(r#"{"label":"//cc:foo_test"}"#)).unwrap().as_deref(),
        Some("//cc:foo_test")
    );
    assert_eq!(build_target_arg(&p, ROOT, None).unwrap(), None, "pick dismissed");
    h.answer_next_prompt(Some(&["//java/com/x:app"]));
    assert_eq!(build_target_arg(&p, ROOT, None).unwrap().as_deref(), Some("//java/com/x:app"));
    let empty = Gleisdreieck::default();
    assert!(matches!(build_target_arg(&empty, ROOT, None), Err(Error::Failed(_))));
}

#[test]
fn build_file_builds_the_files_targets_or_its_package() {
    let h = host();
    let p = plugin(ALL_CAPS);
    let ctx = h.invocation();
    h.open_editor("/project/java/com/x/Lib.java", "java", "class Lib {}", &[]);
    assert_eq!(
        file_patterns(&p, &ctx, ROOT, None).unwrap(),
        (vec!["//java/com/x:lib".to_string()], "java/com/x/Lib.java".to_string())
    );
    h.open_editor("/project/java/com/x/BUILD.bazel", "starlark", "", &[]);
    assert_eq!(file_patterns(&p, &ctx, ROOT, None).unwrap().0, ["//java/com/x:all"]);
    h.open_editor("/project/BUILD.bazel", "starlark", "", &[]);
    assert_eq!(file_patterns(&p, &ctx, ROOT, None).unwrap().0, ["//:all"]);
    h.open_editor("/project/java/com/x/Untracked.java", "java", "", &[]);
    assert!(matches!(file_patterns(&p, &ctx, ROOT, None), Err(Error::Failed(_))));
}

#[test]
fn build_all_uses_the_project_view_patterns() {
    let h = host();
    let p = plugin(ALL_CAPS);
    assert_eq!(project_view_patterns(&p, ROOT).unwrap(), ["//..."], "no project view");
    h.add_file(
        "/project/.bazelproject",
        "directories:\n  java\n  -java/old\n\nderive_targets_from_directories: true\n\ntargets:\n  //tools:gen\n",
    );
    let patterns = project_view_patterns(&p, ROOT).unwrap();
    assert!(patterns.contains(&"//java/...".to_string()), "{patterns:?}");
    assert!(patterns.contains(&"-//java/old/...".to_string()), "{patterns:?}");
    assert!(patterns.contains(&"//tools:gen".to_string()), "{patterns:?}");
    assert!(!patterns.first().unwrap().starts_with('-'), "includes first");
}

#[test]
fn sync_commands_queue_jobs_and_arm_the_roots_tick() {
    for (id, arg) in [
        ("sync", None),
        ("sync-build", None),
        ("sync-quick", None),
        ("sync-path", Some("p:java")),
        ("build-target", Some("//java/com/x:lib")),
        ("build-path", Some(r#"{"path":"/project/java"}"#)),
        ("build-all", None),
        ("write-model", None),
        ("gitignore-add", None),
    ] {
        let h = host();
        let mut p = plugin(ALL_CAPS);
        assert_eq!(run(&mut p, &h, id, arg).unwrap(), None, "{id}");
        assert!(p.engine.busy(ROOT), "{id}: a job is queued");
        assert!(tick_armed(&h), "{id}: the root's tick is armed");
        assert!(crate::hostio::spawn_log().is_empty(), "{id}: nothing spawns outside the tick");
    }
}

#[test]
fn builds_clear_and_reveal_the_build_channel() {
    let h = host();
    let mut p = plugin(ALL_CAPS);
    crate::effects::apply(
        &mut p,
        ROOT,
        vec![gd_engine::Effect::Output { channel: "Bazel Build", text: "old build\n".into() }],
        &h.invocation(),
    );
    run(&mut p, &h, "build-target", Some("//java/com/x:lib")).unwrap();
    assert_eq!(h.output().get("Bazel Build").map(String::as_str), Some(""));
    assert!(matches!(run(&mut p, &h, "build-path", Some(r#"{"path":"/elsewhere"}"#)), Err(Error::Invalid(_))));
    // A second build queued behind the first must not wipe the log the first one is about to write.
    crate::effects::apply(
        &mut p,
        ROOT,
        vec![gd_engine::Effect::Output { channel: "Bazel Build", text: "first build\n".into() }],
        &h.invocation(),
    );
    assert!(p.engine.busy(ROOT));
    run(&mut p, &h, "build-target", Some("//java/com/x:other")).unwrap();
    assert_eq!(h.output().get("Bazel Build").map(String::as_str), Some("first build\n"));
}

#[test]
fn open_project_view_opens_or_creates_the_view() {
    let h = host();
    let mut p = plugin(ALL_CAPS);
    run(&mut p, &h, "open-project-view", None).unwrap();
    let created = "/project/.bazelbsp/.bazelproject";
    assert_eq!(h.opened_locations(), [(created.to_string(), 0, 0)]);
    assert!(h.invocation().project().unwrap().read_file(created).unwrap().contains("directories"));
    // An existing view wins.
    h.add_file("/project/.bazelproject", "targets:\n  //...\n");
    run(&mut p, &h, "open-project-view", None).unwrap();
    assert_eq!(h.opened_locations().last().unwrap().0, "/project/.bazelproject");
}

#[test]
fn open_project_view_without_write_access_explains_the_grant() {
    let caps: Vec<&str> = ALL_CAPS.iter().copied().filter(|c| *c != "project.write").collect();
    let h = MockHost::install().with_capabilities(&caps);
    h.set_setting("syncOnOpen", "\"never\"");
    h.add_file("/project/MODULE.bazel", "");
    let mut p = plugin(&caps);
    run(&mut p, &h, "open-project-view", None).unwrap();
    assert!(h.opened_locations().is_empty());
    let sent = h.notifications_with_actions();
    assert!(
        sent.iter()
            .any(|n| n.notification.title == "No project view yet" && n.actions[0].command == "open-permissions")
    );
}

#[test]
fn load_project_view_stores_the_override() {
    let h = host();
    h.add_file("/project/tools/team.bazelproject", "directories:\n  .\n");
    let mut p = plugin(ALL_CAPS);
    let rel = run(&mut p, &h, "load-project-view", Some(r#"{"path":"/project/tools/team.bazelproject"}"#)).unwrap();
    assert_eq!(rel.as_deref(), Some("tools/team.bazelproject"));
    let key = gd_engine::persist::keys::pv(&gd_engine::persist::root_hash(ROOT));
    assert_eq!(h.storage().get(&key).map(String::as_str), Some("tools/team.bazelproject"));
    let sent = h.notifications_with_actions();
    // 0.2.1: the view takes effect at once: a sync starts with it (in-IDE here; in daemon mode after root.update).
    assert!(
        sent.iter().any(|n| n.notification.title == "Bazel project view changed"
            && n.notification.body.contains("tools/team.bazelproject")),
        "{sent:?}"
    );
    // A non-.bazelproject argument and no project view among the editor/selection: the project's views are offered.
    let _ = run(&mut p, &h, "load-project-view", Some("/project/BUILD.bazel"));
    assert!(matches!(run(&mut p, &h, "load-project-view", Some("/other/x.bazelproject")), Err(Error::Invalid(_))));
    assert!(matches!(run(&mut p, &h, "load-project-view", Some("/other/x.bazelproject")), Err(Error::Invalid(_))));
}

#[test]
fn apply_ide_settings_asks_first() {
    let h = host();
    let mut p = plugin(ALL_CAPS);
    run(&mut p, &h, "apply-ide-settings", None).unwrap();
    assert!(!p.engine.busy(ROOT), "dismissed: nothing is written");
    h.answer_next_prompt(Some(&["ok"]));
    run(&mut p, &h, "apply-ide-settings", None).unwrap();
    assert!(p.engine.busy(ROOT), "confirmed: the patch job is queued");
    assert!(tick_armed(&h));
}

#[test]
fn ui_only_commands_need_no_bazel_project() {
    let h = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = Gleisdreieck::default();
    assert_eq!(run(&mut p, &h, "show-log", None).unwrap(), None);
    assert!(h.output().contains_key(CHANNEL_BAZEL));
    run(&mut p, &h, "open-settings", None).unwrap();
    assert_eq!(h.opened_settings(), [None]);
    run(&mut p, &h, "open-permissions", None).unwrap();
    assert_eq!(h.opened_permissions(), 1);
    assert!(matches!(run(&mut p, &h, "sync", None), Err(Error::Invalid(_))));
    h.add_file("/project/MODULE.bazel", "");
    p.warm.detected.clear(); // a files-changed event would do this
    assert!(matches!(run(&mut p, &h, "no-such-command", None), Err(Error::NotFound(_))));
}
