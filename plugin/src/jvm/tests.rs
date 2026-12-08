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
fn a_java_file_outside_the_synced_targets_offers_the_project_view() {
    let h = host(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    // Owned by //java/com/x:lib: nothing.
    on_editor_focused_at(&mut p, &abs("java/com/x/Lib.java"), 1_000);
    assert!(titled(&h, UNSYNCED_TITLE).is_empty());
    // Not owned: once per directory.
    on_editor_focused_at(&mut p, &abs("legacy/src/main/java/com/y/Old.java"), 1_000);
    on_editor_focused_at(&mut p, &abs("legacy/src/main/java/com/y/Other.java"), 1_000);
    let n = titled(&h, UNSYNCED_TITLE);
    assert_eq!(n.len(), 1);
    assert!(
        n[0].notification.body.contains("Old.java") && n[0].notification.body.contains("legacy/src/main/java/com/y")
    );
    let add = &n[0].actions[0];
    assert_eq!((add.label.as_str(), add.command.as_str()), ("Add to project view", "pv-add-dir"));
    assert_eq!(add.argument.as_deref(), Some("/project/legacy/src/main/java/com/y"));
    // Other files are not JVM files.
    on_editor_focused_at(&mut p, &abs("tools/x.py"), 1_000);
    assert_eq!(titled(&h, UNSYNCED_TITLE).len(), 1);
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
