//! Java/Kotlin language-server support against the MockHost: kotlin-lsp reload, ignored model files and their
//! negations, competing build files, files outside the synced targets, servers that do not run.

use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, abs, plugin};
use gd_engine::persist::Meta;
use openidea_plugin::NotificationLevel;
use openidea_plugin::mock::{ActionNotification, MockHost};

fn caps(extra: &[&'static str]) -> Vec<&'static str> {
    let mut c = ALL_CAPS.to_vec();
    c.extend_from_slice(extra);
    c
}

fn host(caps: &[&str]) -> MockHost {
    reset();
    let h = MockHost::install().with_capabilities(caps);
    h.add_file("/project/MODULE.bazel", "module(name = \"x\")\n");
    h
}

/// Records `files` as written by the plugin (what S10 or the daemon's `ModelWritten` leaves in the meta).
fn mark_written(p: &Gleisdreieck, files: &[&str]) {
    let mut io = SdkHostIo::new(&p.caps);
    let mut meta = Meta::load(&mut io, ROOT).unwrap_or_else(|| Meta::new(ROOT));
    for f in files {
        meta.written.insert((*f).to_string(), "0".into());
    }
    meta.save(&mut io).unwrap();
}

fn titled(h: &MockHost, title: &str) -> Vec<ActionNotification> {
    h.notifications_with_actions().into_iter().filter(|n| n.notification.title == title).collect()
}

#[test]
fn kotlin_lsp_is_asked_once_to_reload_the_generated_workspace_json() {
    let h = host(&caps(&["lsp:kotlin-lsp"]));
    h.set_language_server_response(KOTLIN_LSP, RELOAD_METHOD, "null");
    let p = plugin(&caps(&["lsp:kotlin-lsp"]));
    after_model_job(&p, ROOT);
    assert!(h.language_server_requests().is_empty(), "no workspace.json of ours yet");
    mark_written(&p, &[kotlin_lsp::WORKSPACE_JSON]);
    after_model_job(&p, ROOT);
    after_model_job(&p, ROOT);
    let sent = h.language_server_requests();
    assert_eq!(sent.len(), 1, "once per session: later rewrites are picked up by kotlin-lsp itself");
    assert_eq!((sent[0].server.as_str(), sent[0].method.as_str()), (KOTLIN_LSP, RELOAD_METHOD));
    assert_eq!(sent[0].params.as_deref(), Some(r#"{"initializationOptions":{}}"#));
}

#[test]
fn no_reload_without_the_capability_or_a_running_server() {
    let h = host(ALL_CAPS);
    let p = plugin(ALL_CAPS);
    mark_written(&p, &[kotlin_lsp::WORKSPACE_JSON]);
    after_model_job(&p, ROOT);
    assert!(h.language_server_requests().is_empty());
    // Granted, but kotlin-lsp is not running: nothing to send, it reads the file when it starts.
    let h = host(&caps(&["lsp:kotlin-lsp"]));
    let p = plugin(&caps(&["lsp:kotlin-lsp"]));
    mark_written(&p, &[kotlin_lsp::WORKSPACE_JSON]);
    after_model_job(&p, ROOT);
    assert!(h.language_server_requests().is_empty());
}

#[test]
fn ignored_language_server_files_are_reported_and_negated() {
    let h = host(ALL_CAPS);
    h.add_file("/project/.gitignore", "# IDE files\n.project\n.classpath\n.settings/\n");
    let mut p = plugin(ALL_CAPS);
    mark_written(&p, &[".project", ".classpath", ".settings/org.eclipse.jdt.core.prefs"]);
    after_model_job(&p, ROOT);
    after_model_job(&p, ROOT);
    let warn = titled(&h, IGNORED_TITLE);
    assert_eq!(warn.len(), 1, "once per session");
    assert_eq!(warn[0].notification.level, NotificationLevel::Warning);
    let body = &warn[0].notification.body;
    assert!(body.contains(".classpath (by \".classpath\")") && body.contains("(by \".settings/\")"), "{body}");
    assert!(body.contains("lsp:jdtls"), "suggests the reload grant: {body}");
    assert_eq!(warn[0].actions[0].command, UNIGNORE_CMD);
    // The action.
    let r = crate::commands::route(&mut p, UNIGNORE_CMD, &h.invocation(), None).unwrap();
    assert_eq!(r.as_deref(), Some(".gitignore"));
    let text = SdkHostIo::new(&p.caps).read_project_file(ROOT, ".gitignore").unwrap();
    assert!(text.starts_with("# IDE files\n.project\n"), "{text}");
    assert!(
        text.contains("\n!/.project\n!/.classpath\n!/.settings/\n!/.settings/org.eclipse.jdt.core.prefs\n"),
        "{text}"
    );
    for f in gd_engine::gd_model_writers::WATCHED_MODEL_FILES {
        assert_eq!(gd_engine::gd_model_writers::gitignore_ignoring(&text, f), None, "{f}");
    }
    // Again: nothing to do.
    crate::commands::route(&mut p, UNIGNORE_CMD, &h.invocation(), None).unwrap();
    assert_eq!(titled(&h, ".gitignore is fine").len(), 1);
}

#[test]
fn our_own_workspace_json_entry_is_not_reported() {
    let h = host(ALL_CAPS);
    h.add_file("/project/.gitignore", "# gleisdreieck (Bazel)\n/.bazelbsp/\n/bazel-ide-out/\n/workspace.json\n");
    let p = plugin(ALL_CAPS);
    mark_written(&p, &[".project", ".classpath", kotlin_lsp::WORKSPACE_JSON]);
    after_model_job(&p, ROOT);
    assert!(titled(&h, IGNORED_TITLE).is_empty(), "{:?}", h.notifications());
}

#[test]
fn competing_build_files_are_reported() {
    let h = host(ALL_CAPS);
    h.add_file("/project/pom.xml", "<project/>");
    h.add_file("/project/tools/legacy/build.gradle", "");
    let p = plugin(ALL_CAPS);
    mark_written(&p, &[".classpath"]);
    after_model_job(&p, ROOT);
    let warn = titled(&h, COMPETING_TITLE);
    assert_eq!(warn.len(), 1);
    let body = &warn[0].notification.body;
    assert!(body.starts_with("pom.xml, tools/legacy/build.gradle found"), "{body}");
}

#[test]
fn a_java_file_outside_the_project_view_offers_to_add_its_directory() {
    let h = host(ALL_CAPS);
    h.add_file("/project/.bazelproject", "directories:\n  java\n\nderive_targets_from_directories: true\n");
    let mut p = plugin(ALL_CAPS);
    // Owned by //java/com/x:lib: nothing.
    on_editor_focused_at(&mut p, &abs("java/com/x/Lib.java"), 1_000);
    assert!(h.notifications_with_actions().iter().all(|n| n.notification.title != UNSYNCED_TITLE));
    // Not owned: once per directory.
    on_editor_focused_at(&mut p, &abs("legacy/src/main/java/com/y/Old.java"), 1_000);
    on_editor_focused_at(&mut p, &abs("legacy/src/main/java/com/y/Other.java"), 1_000);
    let n = titled(&h, UNSYNCED_TITLE);
    assert_eq!(n.len(), 1);
    let body = &n[0].notification.body;
    assert!(body.contains("Old.java") && body.contains("legacy/src/main/java/com/y") && body.contains(".bazelproject"));
    let add = &n[0].actions[0];
    assert_eq!((add.label.as_str(), add.command.as_str()), ("Add to project view", "pv-add-dir"));
    assert_eq!(add.argument.as_deref(), Some("/project/legacy/src/main/java/com/y"));
    // Not again after a sync while nothing changed.
    after_model_job(&p, ROOT);
    on_editor_focused_at(&mut p, &abs("legacy/src/main/java/com/y/Old.java"), 1_000);
    assert_eq!(titled(&h, UNSYNCED_TITLE).len(), 1);
    // Other files are not JVM files.
    on_editor_focused_at(&mut p, &abs("tools/x.py"), 1_000);
    assert_eq!(titled(&h, UNSYNCED_TITLE).len(), 1);
    assert!(titled(&h, NO_TARGET_TITLE).is_empty() && titled(&h, EXCLUDED_TITLE).is_empty());
}

/// 0.1.2 verification: with `directories: .` "Add to project view" was offered for every file without a target,
/// although the view already covered it (and the action then only said "already included").
#[test]
fn a_file_the_view_covers_but_no_target_owns_is_explained_without_the_project_view_action() {
    for view in [Some("directories:\n  .\n\nderive_targets_from_directories: true\n"), None] {
        let h = host(ALL_CAPS);
        if let Some(v) = view {
            h.add_file("/project/.bazelproject", v);
        }
        let mut p = plugin(ALL_CAPS);
        // In a package (//java/com/x) but in no target's srcs.
        on_editor_focused_at(&mut p, &abs("java/com/x/Orphan.java"), 1_000);
        // Not in a package at all.
        on_editor_focused_at(&mut p, &abs("legacy/Old.kt"), 1_000);
        assert!(titled(&h, UNSYNCED_TITLE).is_empty(), "{view:?}: {:?}", h.notifications());
        let n = titled(&h, NO_TARGET_TITLE);
        assert_eq!(n.len(), 2, "{view:?}");
        let body = &n[0].notification.body;
        assert!(body.contains("Orphan.java") && body.contains("already part of the project view"), "{body}");
        assert!(body.contains(". in directories:"), "{body}");
        assert!(body.contains("in java/com/x/BUILD.bazel"), "names the package's BUILD file: {body}");
        assert!(n[0].actions.is_empty(), "no command creates a BUILD target: {:?}", n[0].actions);
        assert!(n[1].notification.body.contains("in a BUILD file"), "{}", n[1].notification.body);
        assert!(titled(&h, EXCLUDED_TITLE).is_empty());
    }
}

/// The daemon's index has every package: a file whose target lies outside the view's directories is owned, but not
/// synced.
#[test]
fn an_owned_file_outside_the_derived_view_offers_to_add_its_directory() {
    for (view, shown) in [
        ("directories:\n  go\n\nderive_targets_from_directories: true\n", true),
        ("directories:\n  go\n\nderive_targets_from_directories: true\n\ntargets:\n  //java/...\n", false),
        ("directories:\n  go\n\ntargets:\n  //java/...\n", false),
    ] {
        let h = host(ALL_CAPS);
        h.add_file("/project/.bazelproject", view);
        let mut p = plugin(ALL_CAPS);
        on_editor_focused_at(&mut p, &abs("java/com/x/Lib.java"), 1_000);
        let n = titled(&h, UNSYNCED_TITLE);
        assert_eq!(n.len(), usize::from(shown), "{view}: {:?}", h.notifications());
        if shown {
            let body = &n[0].notification.body;
            assert!(body.starts_with("Lib.java belongs to //java/com/x:lib, but its directory"), "{body}");
            assert!(!body.contains("srcs"), "{body}");
            assert_eq!(n[0].actions[0].argument.as_deref(), Some("/project/java/com/x"));
        }
        assert!(titled(&h, NO_TARGET_TITLE).is_empty() && titled(&h, EXCLUDED_TITLE).is_empty());
    }
}

#[test]
fn without_derived_targets_the_targets_section_is_named() {
    let h = host(ALL_CAPS);
    h.add_file("/project/.bazelproject", "directories:\n  .\n\ntargets:\n  //java/...\n");
    let mut p = plugin(ALL_CAPS);
    on_editor_focused_at(&mut p, &abs("legacy/Old.java"), 1_000);
    let n = titled(&h, NO_TARGET_TITLE);
    assert_eq!(n.len(), 1);
    assert!(n[0].notification.body.contains("derive_targets_from_directories is off"), "{}", n[0].notification.body);
}

/// 0.1.2 verification: a file in a `-dir` of the project view with an owning target got no notification at all.
#[test]
fn a_file_in_an_excluded_directory_offers_to_remove_the_exclusion() {
    let h = host(ALL_CAPS);
    let view = "directories:\n  .\n  -java/com\n\nderive_targets_from_directories: true\n";
    h.add_file("/project/.bazelproject", view);
    // The editor command addresses the view project-relatively (the mock keeps both spellings apart).
    h.add_file(".bazelproject", view);
    let mut p = plugin(ALL_CAPS);
    on_editor_focused_at(&mut p, &abs("java/com/x/Lib.java"), 1_000);
    on_editor_focused_at(&mut p, &abs("java/com/x/App.java"), 1_000);
    let n = titled(&h, EXCLUDED_TITLE);
    assert_eq!(n.len(), 1, "once per directory: {:?}", h.notifications());
    let body = &n[0].notification.body;
    assert!(body.contains("Lib.java lies in java/com") && body.contains("(-java/com in directories:)"), "{body}");
    assert!(body.contains("It belongs to //java/com/x:lib"), "{body}");
    let remove = &n[0].actions[0];
    assert_eq!((remove.label.as_str(), remove.command.as_str()), ("Remove exclusion", "pv-add-dir"));
    assert_eq!(remove.argument.as_deref(), Some("/project/java/com"));
    assert_eq!(n[0].actions[1].command, "open-project-view");
    assert!(titled(&h, UNSYNCED_TITLE).is_empty() && titled(&h, NO_TARGET_TITLE).is_empty());
    // The action removes the `-java/com` line (`.` already covers the directory).
    let r = crate::commands::route(&mut p, "pv-add-dir", &h.invocation(), remove.argument.as_deref()).unwrap();
    assert_eq!(r.as_deref(), Some(".bazelproject"));
    let text = openidea_plugin::host::invoking_project().unwrap().read_file(".bazelproject").unwrap();
    assert_eq!(text, "directories:\n  .\n\nderive_targets_from_directories: true\n");
    // After the sync the file is checked again and is fine.
    after_model_job(&p, ROOT);
    on_editor_focused_at(&mut p, &abs("java/com/x/Lib.java"), 1_000);
    assert_eq!(titled(&h, EXCLUDED_TITLE).len(), 1);
    // A file without a target in an excluded directory (the in-IDE index has none there) gets the same reason.
    for path in ["/project/.bazelproject", ".bazelproject"] {
        h.add_file(path, "directories:\n  .\n  -legacy\n");
    }
    after_model_job(&p, ROOT);
    on_editor_focused_at(&mut p, &abs("legacy/a/Old.java"), 1_000);
    let n = titled(&h, EXCLUDED_TITLE);
    assert_eq!(n.len(), 2, "{:?}", h.notifications());
    assert!(n[1].notification.body.contains("). The sources there"), "{}", n[1].notification.body);
}

#[test]
fn a_server_that_does_not_start_is_reported_after_the_grace_period() {
    let c = caps(&["lsp:jdtls", "lsp:kotlin-lsp"]);
    let h = host(&c);
    // jdtls runs, kotlin-lsp does not.
    h.set_language_server_response(JDTLS, "java/buildWorkspace", "0");
    let mut p = plugin(&c);
    on_editor_focused_at(&mut p, &abs("java/com/x/Lib.java"), 1_000);
    on_editor_focused_at(&mut p, &abs("java/com/x/Lib.kt"), 2_000);
    on_editor_focused_at(&mut p, &abs("java/com/x/Lib.java"), 1_000 + PROBE_GRACE_MS - 1);
    assert!(h.notifications().iter().all(|n| !n.title.contains("not running")), "still within the grace period");
    on_editor_focused_at(&mut p, &abs("java/com/x/App.java"), 2_000 + PROBE_GRACE_MS);
    on_editor_focused_at(&mut p, &abs("java/com/x/App.java"), 9_000 + PROBE_GRACE_MS);
    let kt = titled(&h, not_running(KOTLIN_LSP).0);
    assert_eq!(kt.len(), 1, "once");
    assert!(kt[0].notification.body.contains("Language Servers"));
    assert!(titled(&h, not_running(JDTLS).0).is_empty(), "jdtls is running");
    let probes: Vec<_> = h.language_server_notifications().into_iter().filter(|m| m.method == PROBE_METHOD).collect();
    assert_eq!(probes.len(), 1, "one probe of the running jdtls; kotlin-lsp was not found");
}

#[test]
fn without_the_lsp_capability_nothing_is_probed() {
    let h = host(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    on_editor_focused_at(&mut p, &abs("java/com/x/Lib.java"), 0);
    on_editor_focused_at(&mut p, &abs("java/com/x/Lib.java"), PROBE_GRACE_MS * 2);
    assert!(h.notifications().iter().all(|n| !n.title.contains("not running")));
    assert!(h.language_server_notifications().is_empty());
}

#[test]
fn jdtls_text_names_the_java_requirement() {
    let (title, body) = not_running(JDTLS);
    assert_eq!(title, "Java language server is not running");
    assert!(body.contains("JDK 25") && body.contains("No language server available"));
}

#[test]
fn gopls_running_without_the_packages_driver_is_reported_once() {
    let c = caps(&["lsp:gopls"]);
    let h = host(&c);
    h.set_language_server_response(GOPLS, "x/ping", "null"); // gopls runs
    h.add_file("/project/.bazelbsp/gopackagesdriver.sh", "#!/bin/sh\n");
    let mut p = plugin(&c);
    let t0 = 2_000_000_000u64; // ms
    on_editor_focused_at(&mut p, &abs("go/app/app.go"), t0);
    on_editor_focused_at(&mut p, &abs("go/app/app.go"), t0 + PROBE_GRACE_MS);
    on_editor_focused_at(&mut p, &abs("go/app/app.go"), t0 + 2 * PROBE_GRACE_MS);
    assert_eq!(titled(&h, GOPLS_NO_DRIVER_TITLE).len(), 1, "no driver run at all: once");

    // The driver ran after the file was focused: nothing to say.
    let h = host(&c);
    h.set_language_server_response(GOPLS, "x/ping", "null");
    h.add_file("/project/.bazelbsp/gopackagesdriver.sh", "#!/bin/sh\n");
    h.add_file(
        "/project/.bazelbsp/gopackagesdriver.state",
        &format!("pid=1\nstart={}\nend={}\nexit=0\nargs=./...\nerror=\n", t0 / 1000 + 3, t0 / 1000 + 40),
    );
    let mut p = plugin(&c);
    on_editor_focused_at(&mut p, &abs("go/app/app.go"), t0);
    on_editor_focused_at(&mut p, &abs("go/app/app.go"), t0 + PROBE_GRACE_MS);
    assert!(titled(&h, GOPLS_NO_DRIVER_TITLE).is_empty());
}
