use super::*;
use crate::state::ProjectUi;
use gd_bep::diagnostics::BuildDiag;
use openidea_plugin::Severity;
use openidea_plugin::mock::MockHost;

const ROOT: &str = "/project";
const CAPS: &[&str] = &["project.read", "project.write", "storage", "events", "process:bazel", "lsp:jdtls"];

fn plugin() -> Gleisdreieck {
    let mut p = Gleisdreieck {
        caps: crate::state::CapSet::from_capabilities(&CAPS.iter().map(|c| (*c).to_string()).collect::<Vec<_>>()),
        ..Default::default()
    };
    p.roots.insert(ROOT.to_string(), ProjectUi { adopted: true, ..ProjectUi::default() });
    p
}

fn diag(path: &str, line: u32, column: Option<u32>, message: &str) -> BuildDiag {
    BuildDiag {
        path: path.to_string(),
        line,
        column,
        severity: gd_core::Severity::Error,
        message: message.to_string(),
        label: Some("//a:b".to_string()),
    }
}

fn diagnostics(set: DiagSet, files: Vec<(&str, Vec<BuildDiag>)>) -> Effect {
    Effect::Diagnostics {
        root: ROOT.to_string(),
        set,
        files: files.into_iter().map(|(path, diags)| FileDiags { path: path.to_string(), diags }).collect(),
        replace: true,
    }
}

#[test]
fn notifications_go_to_the_invoking_window_or_the_roots_window() {
    let host = MockHost::install().with_capabilities(CAPS);
    host.add_project("/other");
    let mut p = plugin();
    let actions = vec![
        UiAction::new("Sync", "sync"),
        UiAction { label: "Retry".into(), command: "build-target".into(), arg: Some("//a:b".into()) },
        UiAction::new("Show log", "show-log"),
        UiAction::new("Open settings", "open-settings"),
    ];
    let effects = vec![Effect::Notify {
        root: Some(ROOT.to_string()),
        level: Level::Error,
        title: "Build failed: 1 error".into(),
        body: "x".into(),
        actions: actions.clone(),
    }];
    apply(&mut p, ROOT, effects, &host.invocation());
    let sent = host.notifications_with_actions();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].notification.level, NotificationLevel::Error);
    assert_eq!(sent[0].actions.len(), 3, "the host allows three actions");
    assert_eq!(sent[0].actions[1].argument.as_deref(), Some("//a:b"));
    // A notification for another root (not the invoking window) goes to that project's window.
    let effects = vec![Effect::Notify {
        root: Some("/other".to_string()),
        level: Level::Warning,
        title: "t".into(),
        body: "b".into(),
        actions: vec![UiAction::new("Sync", "sync")],
    }];
    apply(&mut p, ROOT, effects, &host.invocation());
    let by_project = host.project_notifications();
    assert_eq!(by_project.len(), 1);
    assert_eq!(by_project[0].0, "/other");
    assert_eq!(host.notifications_with_actions().len(), 1);
    // A root that is no longer open falls back to a plain notification.
    notify(Some("/gone"), false, Level::Info, "late", "body", &[]);
    assert!(host.notifications().iter().any(|n| n.title == "late"));
}

#[test]
fn status_is_shown_only_in_the_roots_window_and_kept_otherwise() {
    let host = MockHost::install().with_capabilities(CAPS);
    let mut p = plugin();
    p.roots.insert("/other".to_string(), ProjectUi { adopted: true, ..ProjectUi::default() });
    let st = |root: &str, text: &str| Effect::Status { root: root.into(), text: text.into(), tooltip: "tip".into() };
    apply(&mut p, ROOT, vec![st(ROOT, "Bazel: synced")], &host.invocation());
    assert_eq!(host.status_items()["bazel"].text, "Bazel: synced");
    assert_eq!(host.status_items()["bazel"].tooltip.as_deref(), Some("tip"));
    assert!(
        host.status_menu("bazel")
            .iter()
            .any(|e| matches!(e, openidea_plugin::StatusMenuEntry::Action { command, .. } if command == "sync"))
    );
    apply(&mut p, ROOT, vec![st("/other", "Bazel: out of date")], &host.invocation());
    assert_eq!(host.status_items()["bazel"].text, "Bazel: synced", "not shown in the wrong window");
    assert_eq!(p.roots["/other"].status, Some(("Bazel: out of date".to_string(), "tip".to_string())));
    // Badge follows the text.
    apply(&mut p, ROOT, vec![st(ROOT, "Bazel: out of date")], &host.invocation());
    assert_eq!(host.view_badges().get("targets").map(String::as_str), Some("!"));
}

#[test]
fn output_is_appended_to_its_channel() {
    let host = MockHost::install().with_capabilities(CAPS);
    let mut p = plugin();
    let out = |t: &str| Effect::Output { channel: "Bazel", text: t.to_string() };
    apply(&mut p, ROOT, vec![out("[gleisdreieck] $ bazel info\n"), out("x\n")], &host.invocation());
    assert_eq!(host.output()["Bazel"], "[gleisdreieck] $ bazel info\nx\n");
}

/// One drained event page appends each channel's consecutive chunks with one host call (gate G3-4), in order.
#[test]
fn consecutive_output_chunks_are_appended_at_once() {
    let out = |c: &'static str, t: &str| Effect::Output { channel: c, text: t.to_string() };
    let st = Effect::Status { root: ROOT.into(), text: "s".into(), tooltip: String::new() };
    let merged = coalesce_output(vec![
        out("Bazel", "a"),
        out("Bazel", "b"),
        st.clone(),
        out("Bazel", "c"),
        out("Bazel Build", "d"),
    ]);
    assert_eq!(merged, vec![out("Bazel", "ab"), st, out("Bazel", "c"), out("Bazel Build", "d")]);
}

#[test]
fn diagnostic_sets_are_replaced_as_a_whole_and_merged_per_file() {
    let host = MockHost::install().with_capabilities(CAPS);
    let mut p = plugin();
    let ctx = host.invocation();
    let a = "/project/a/A.java";
    let b = "/project/a/BUILD";
    apply(
        &mut p,
        ROOT,
        vec![diagnostics(
            DiagSet::Sync,
            vec![(a, vec![diag(a, 3, Some(5), "sync warn")]), (b, vec![diag(b, 1, None, "n")])],
        )],
        &ctx,
    );
    apply(&mut p, ROOT, vec![diagnostics(DiagSet::Build, vec![(a, vec![diag(a, 7, None, "build error")])])], &ctx);
    let published = host.diagnostics();
    let msgs: Vec<&str> = published[a].iter().map(|d| d.message.as_str()).collect();
    assert_eq!(msgs, ["sync warn", "build error"], "both sets of a file are shown");
    assert_eq!(p.published[&(ROOT.to_string(), 0)], [a.to_string(), b.to_string()]);
    assert_eq!(p.published[&(ROOT.to_string(), 1)], [a.to_string()]);
    // The next build replaces its set: A.java keeps only the sync warning.
    apply(&mut p, ROOT, vec![diagnostics(DiagSet::Build, vec![])], &ctx);
    let published = host.diagnostics();
    assert_eq!(published[a].len(), 1);
    assert_eq!(published[a][0].message, "sync warn");
    assert!(!p.published.contains_key(&(ROOT.to_string(), 1)));
    // A partial (non-replacing) update only touches the files it lists.
    apply(
        &mut p,
        ROOT,
        vec![Effect::Diagnostics {
            root: ROOT.into(),
            set: DiagSet::Sync,
            files: vec![FileDiags { path: b.into(), diags: vec![diag(b, 2, None, "n2")] }],
            replace: false,
        }],
        &ctx,
    );
    assert_eq!(host.diagnostics()[b][0].message, "n2");
    assert_eq!(host.diagnostics()[a][0].message, "sync warn");
    // Closing the project clears everything that was published for it.
    clear_root(&mut p, ROOT);
    assert!(host.diagnostics().is_empty());
    assert!(p.published.is_empty());
    assert!(published_for(a).is_empty());
}

#[test]
fn build_diagnostics_become_zero_based_ranges() {
    let d = to_diagnostic(&diag("/p/x.cc", 3, Some(5), "boom"));
    assert_eq!(d.range, Range::new(Position::new(2, 4), Position::new(2, 5)));
    assert_eq!(d.severity, Severity::Error);
    assert_eq!(d.source.as_deref(), Some("bazel"));
    assert_eq!(d.code.as_deref(), Some("//a:b"));
    let d = to_diagnostic(&diag("/p/x.cc", 1, None, "whole line"));
    assert_eq!(d.range, Range::new(Position::new(0, 0), Position::new(1, 0)));
    let d = to_diagnostic(&diag("/p/x.cc", 0, Some(0), "clamped"));
    assert_eq!(d.range.start, Position::new(0, 0));
}

#[test]
fn file_notes_are_added_and_dropped_when_the_index_covers_the_file() {
    let host = MockHost::install().with_capabilities(CAPS);
    let mut p = plugin();
    let ctx = host.invocation();
    host.add_file("a/New.java", "class New {}");
    host.add_file("a/Other.java", "class Other {}");
    let notes = Effect::FileNotes {
        root: ROOT.into(),
        unsynced: vec!["/project/a/New.java".into(), "/project/a/Other.java".into()],
    };
    apply(&mut p, ROOT, vec![notes], &ctx);
    assert_eq!(notes_of(ROOT), ["/project/a/New.java", "/project/a/Other.java"]);
    let tree = host.file_notes();
    assert_eq!(tree.len(), 2);
    assert!(tree.values().all(|(note, _)| note == NOTE_TEXT));
    // A sync adds New.java to the index: its note goes away, Other.java keeps one.
    let mut t = gd_index::TargetSummary::new("//a:a", "java_library", gd_index::IndexSource::Aspect);
    t.srcs = vec!["a/New.java".into()];
    crate::run::testutil::load_index(&mut p, ROOT, vec![t]);
    apply(&mut p, ROOT, vec![Effect::IndexChanged { root: ROOT.into() }], &ctx);
    assert_eq!(notes_of(ROOT), ["/project/a/Other.java"]);
    assert_eq!(host.file_notes().len(), 1);
    assert!(host.refreshed_views().contains(&"targets".to_string()));
    clear_notes();
    assert!(notes_of(ROOT).is_empty());
    assert!(host.file_notes().is_empty());
}

#[test]
fn index_changes_feed_the_build_index() {
    let host = MockHost::install().with_capabilities(CAPS);
    let mut p = plugin();
    let mut t = gd_index::TargetSummary::new("//java/x:lib", "java_library", gd_index::IndexSource::Query);
    t.build_file = Some("java/x/BUILD.bazel".into());
    crate::run::testutil::load_index(&mut p, ROOT, vec![t]);
    apply(&mut p, ROOT, vec![Effect::IndexChanged { root: ROOT.into() }], &host.invocation());
    let (known, name) = p.build_index.get(ROOT).unwrap().build_file_in("/project/java/x");
    assert_eq!((known, name), (crate::buildindex::Known::Yes, Some("BUILD.bazel")));
}

#[test]
fn finished_syncs_nudge_jdtls_when_we_wrote_the_classpath() {
    let host = MockHost::install().with_capabilities(CAPS);
    host.set_language_server_response("jdtls", "java/buildWorkspace", "0");
    let mut p = plugin();
    let finished = |kind| Effect::JobFinished { root: ROOT.into(), job: 1, kind, ok: true };
    apply(&mut p, ROOT, vec![finished(JobKind::Sync)], &host.invocation());
    assert!(host.language_server_notifications().is_empty(), "no meta, no .classpath of ours");
    let mut meta = gd_engine::persist::Meta::new(ROOT);
    meta.written.insert(".classpath".into(), "0".into());
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    meta.save(&mut io).unwrap();
    apply(&mut p, ROOT, vec![finished(JobKind::Build)], &host.invocation());
    assert!(host.language_server_notifications().is_empty(), "builds do not write model files");
    apply(&mut p, ROOT, vec![finished(JobKind::Sync)], &host.invocation());
    let sent = host.language_server_notifications();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].server.as_str(), sent[0].method.as_str()), ("jdtls", "java/projectConfigurationUpdate"));
    assert_eq!(sent[0].params.as_deref(), Some(r#"{"uri":"file:///project/.project"}"#));
    assert!(host.refreshed_views().iter().all(|v| v == "targets"));
}

#[test]
fn run_config_changes_need_nothing_from_the_plugin() {
    let host = MockHost::install().with_capabilities(CAPS);
    let mut p = plugin();
    apply(&mut p, ROOT, vec![Effect::RunConfigsChanged { root: ROOT.into() }], &host.invocation());
    assert!(host.refreshed_views().is_empty());
    apply(&mut p, ROOT, Vec::new(), &host.invocation());
}

#[test]
fn file_uris_are_percent_encoded() {
    assert_eq!(file_uri("/a b/c#d.java"), "file:///a%20b/c%23d.java");
    assert_eq!(file_uri("C:/x/y"), "file:///C:/x/y");
    assert_eq!(file_uri("/ä"), "file:///%C3%A4");
}

#[test]
fn set_keys_are_stable() {
    assert_eq!(set_key(DiagSet::Sync), 0);
    assert_eq!(set_key(DiagSet::Build), 1);
}

fn build_effect(files: Vec<(&str, Vec<BuildDiag>)>) -> Effect {
    diagnostics(DiagSet::Build, files)
}

fn records(host: &MockHost, suffix: &str) -> Vec<String> {
    host.storage().into_keys().filter(|k| k.ends_with(suffix)).collect()
}

#[test]
fn a_build_after_an_idle_reclaim_clears_the_errors_of_the_previous_instance() {
    let host = MockHost::install().with_capabilities(CAPS);
    let a = "/project/a/Foo.java";
    let b = "/project/a/BUILD";
    let mut p = plugin();
    apply(
        &mut p,
        ROOT,
        vec![diagnostics(DiagSet::Sync, vec![(b, vec![diag(b, 1, None, "sync error")])])],
        &host.invocation(),
    );
    apply(
        &mut p,
        ROOT,
        vec![build_effect(vec![(a, vec![diag(a, 3, Some(5), "cannot find symbol")])])],
        &host.invocation(),
    );
    assert_eq!(host.diagnostics()[a][0].message, "cannot find symbol");
    assert_eq!(records(&host, "/diags").len(), 1, "what was published is stored");
    // Idle reclaim: the instance (and its memory) is gone, the host keeps the problems.
    forget_instance();
    let mut p = plugin();
    // The fixed file builds: the engine publishes an empty Build set.
    apply(&mut p, ROOT, vec![build_effect(vec![])], &host.invocation());
    assert!(!host.diagnostics().contains_key(a), "the old error is cleared");
    assert_eq!(host.diagnostics()[b][0].message, "sync error", "the Sync set of the earlier instance stays");
    assert_eq!(published_for(b).len(), 1);
    // A Build error on that file is merged with the Sync set of the earlier instance; a new sync clears that set.
    apply(&mut p, ROOT, vec![build_effect(vec![(b, vec![diag(b, 2, None, "build error")])])], &host.invocation());
    let msgs: Vec<String> = host.diagnostics()[b].iter().map(|d| d.message.clone()).collect();
    assert_eq!(msgs, ["sync error", "build error"]);
    forget_instance();
    let mut p = plugin();
    apply(&mut p, ROOT, vec![diagnostics(DiagSet::Sync, vec![])], &host.invocation());
    assert_eq!(host.diagnostics()[b].len(), 1);
    assert_eq!(host.diagnostics()[b][0].message, "build error");
    // Closing the project clears everything and drops the stored record.
    clear_root(&mut p, ROOT);
    assert!(host.diagnostics().is_empty());
    assert!(records(&host, "/diags").is_empty());
}

#[test]
fn unsynced_notes_of_a_reclaimed_instance_are_dropped_by_the_next_index_change() {
    let host = MockHost::install().with_capabilities(CAPS);
    host.add_file("a/New.java", "class New {}");
    let mut p = plugin();
    let notes = || Effect::FileNotes { root: ROOT.into(), unsynced: vec!["/project/a/New.java".into()] };
    apply(&mut p, ROOT, vec![notes()], &host.invocation());
    assert_eq!(host.file_notes().len(), 1);
    assert_eq!(records(&host, "/notes").len(), 1);
    forget_instance();
    let mut p = plugin();
    let mut t = gd_index::TargetSummary::new("//a:a", "java_library", gd_index::IndexSource::Aspect);
    t.srcs = vec!["a/New.java".into()];
    crate::run::testutil::load_index(&mut p, ROOT, vec![t]);
    apply(&mut p, ROOT, vec![Effect::IndexChanged { root: ROOT.into() }], &host.invocation());
    assert!(host.file_notes().is_empty(), "the note of the earlier instance is gone");
    assert!(records(&host, "/notes").is_empty());
}

#[test]
fn stored_notes_are_shown_again_after_a_restart() {
    let host = MockHost::install().with_capabilities(CAPS);
    host.add_file("a/New.java", "class New {}");
    let mut p = plugin();
    let notes = || Effect::FileNotes { root: ROOT.into(), unsynced: vec!["/project/a/New.java".into()] };
    apply(&mut p, ROOT, vec![notes()], &host.invocation());
    // IDE restart: the host shows no notes any more, the stored record remains.
    host::clear_file_decorations(NOTE_SET).unwrap();
    forget_instance();
    let mut p = plugin();
    assert_eq!(notes_of(ROOT), ["/project/a/New.java"]);
    apply(&mut p, ROOT, vec![notes()], &host.invocation());
    assert_eq!(host.file_notes().len(), 1, "a file the record lists gets its note again");
    // Turning the notes off drops the records too.
    clear_notes();
    assert!(records(&host, "/notes").is_empty());
}

#[test]
fn a_status_the_host_refuses_is_kept_for_the_next_call() {
    let host = MockHost::install().with_capabilities(CAPS);
    let mut p = plugin();
    let st = |text: &str| Effect::Status { root: ROOT.into(), text: text.into(), tooltip: "tip".into() };
    // A view render: window-bound, but not interactive.
    STATUS_REFUSED.with(|r| r.set(true));
    apply(&mut p, ROOT, vec![st("Bazel: not synced")], &host.invocation());
    assert!(!host.status_items().contains_key("bazel"));
    assert_eq!(p.roots[ROOT].status, Some(("Bazel: not synced".to_string(), "tip".to_string())));
    // The next call fails as well (another render): it is kept again.
    let (text, tooltip) = p.roots.get_mut(ROOT).unwrap().status.take().unwrap();
    show_status(&mut p, ROOT, &text, &tooltip);
    assert_eq!(p.roots[ROOT].status.as_ref().map(|s| s.0.as_str()), Some("Bazel: not synced"));
    // A command or event shows it.
    STATUS_REFUSED.with(|r| r.set(false));
    let (text, tooltip) = p.roots.get_mut(ROOT).unwrap().status.take().unwrap();
    show_status(&mut p, ROOT, &text, &tooltip);
    assert_eq!(host.status_items()["bazel"].text, "Bazel: not synced");
    assert!(p.roots[ROOT].status.is_none());
    // A status shown later drops an older kept one.
    p.roots.get_mut(ROOT).unwrap().status = Some(("Bazel: syncing".into(), String::new()));
    apply(&mut p, ROOT, vec![st("Bazel: synced")], &host.invocation());
    assert!(p.roots[ROOT].status.is_none());
    assert_eq!(host.status_items()["bazel"].text, "Bazel: synced");
}

#[test]
fn adoption_in_a_view_render_shows_the_status_item_at_the_next_event() {
    let host = MockHost::install().with_capabilities(&["project.read", "project.write", "events", "storage"]);
    host.add_file("MODULE.bazel", "module(name = \"ws\")\n");
    let mut p = Gleisdreieck::default();
    crate::events::activate(&mut p, &host.context("gleisdreieck.bazel")).unwrap();
    // First window-bound call: the targets view render (not interactive).
    STATUS_REFUSED.with(|r| r.set(true));
    crate::events::adopt_invoking(&mut p, &host.invocation());
    assert!(!host.status_items().contains_key("bazel"));
    // Next call: an editor event.
    STATUS_REFUSED.with(|r| r.set(false));
    crate::events::route(&mut p, &[], &host.invocation());
    assert_eq!(host.status_items()["bazel"].text, "Bazel: no permission");
    assert!(
        host.status_menu("bazel").iter().any(
            |e| matches!(e, openidea_plugin::StatusMenuEntry::Action { command, .. } if command == "open-permissions")
        ),
        "without a Bazel grant the menu offers Grant permissions"
    );
}
