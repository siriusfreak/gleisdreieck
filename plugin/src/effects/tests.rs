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
