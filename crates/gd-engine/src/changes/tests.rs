//! WP11c file-change scenarios over `FakeIo` (§4.2.4–§4.2.5).

use super::*;
use crate::build::testkit::*;
use crate::fake::{FakeIo, Transcript};
use crate::persist::names;
use crate::{Engine, JobKind};
use gd_sync::model::ProjectModel;
use gd_sync::snapshot::Outcome;

fn settings(auto_sync: &str) -> Settings {
    Settings { auto_sync: auto_sync.to_string(), ..Settings::default() }
}

fn abs(rel: &str) -> String {
    format!("{ROOT}/{rel}")
}

/// A synced project (committed sync preloaded) with `MODULE.bazel`.
fn synced() -> (FakeIo, Engine) {
    let mut io = FakeIo::new();
    add_workspace(&mut io);
    commit_sync(&mut io, ProjectModel::default(), Outcome::Complete, &sample_index());
    let e = synced_engine(&mut io);
    assert!(matches!(e.project(ROOT).unwrap().status, SyncStatus::Synced { .. }));
    (io, e)
}

fn status_of(e: &Engine) -> SyncStatus {
    e.project(ROOT).unwrap().status.clone()
}

/// Acceptance: BUILD change with `autoSync = notify` → out of date (status), no Bazel process, no notification.
#[test]
fn build_change_with_notify_marks_out_of_date() {
    let (mut io, mut e) = synced();
    let s = settings("notify");
    let t = e.files_changed(&mut io, ROOT, &s, &[abs("app/BUILD.bazel")]);
    assert_eq!(statuses(&t.effects), vec!["Bazel: out of date"]);
    assert!(notifications(&t.effects).is_empty());
    assert_eq!(t.next_tick_ms, None, "nothing to run");
    assert_eq!(status_of(&e), SyncStatus::OutOfDate);
    assert!(!e.busy(ROOT));
    assert!(io.spawned().is_empty());
    // `off`: BUILD changes are not tracked.
    let (mut io, mut e) = synced();
    let t = e.files_changed(&mut io, ROOT, &settings("off"), &[abs("app/BUILD.bazel")]);
    assert!(t.effects.is_empty());
    assert!(matches!(status_of(&e), SyncStatus::Synced { .. }));
}

/// Acceptance: BUILD change with `autoSync = partial` → one partial sync of the changed packages, 2 s after the last
/// change (debounce), coalescing every package changed meanwhile.
#[test]
fn build_change_with_partial_is_debounced_and_coalesced() {
    let (mut io, mut e) = synced();
    let s = settings("partial");
    io.add_project_file(ROOT, "app/BUILD.bazel", "");
    io.add_project_file(ROOT, "lib/sub/BUILD", "");
    let t = e.files_changed(&mut io, ROOT, &s, &[abs("app/BUILD.bazel")]);
    assert_eq!(t.next_tick_ms, Some(2_000));
    assert!(t.effects.is_empty(), "no out-of-date mark: the partial sync follows");
    io.advance(1_500);
    let t = e.files_changed(&mut io, ROOT, &s, &[abs("lib/sub/BUILD"), abs("app/BUILD.bazel")]);
    assert_eq!(t.next_tick_ms, Some(2_000), "the debounce restarts");
    io.advance(1_500);
    // 1.5 s after the last change: not yet.
    let t = e.tick(&mut io, ROOT, &s);
    assert!(!e.busy(ROOT));
    assert_eq!(t.next_tick_ms, Some(500));
    io.advance(500);
    // Due: the partial sync is queued and started (its first step loads the view and runs `bazel info`).
    io.push_transcript(Transcript::simple(&["info", "release"], &info_stdout(), "", 0).chunk(60_000, "", ""));
    let t = e.tick(&mut io, ROOT, &s);
    assert!(e.busy(ROOT));
    assert_eq!(e.project(ROOT).unwrap().active_job.map(|(_, k)| k), Some(JobKind::PartialSync));
    assert!(t.next_tick_ms.is_some());
    assert_eq!(io.spawned().len(), 1, "one job for both packages");
    // The job covers the two coalesced packages (`//app:all`, `//lib/sub:all`; see `due_request_takes_…`).
    let marker = stored_meta(&io).job_in_progress.unwrap();
    assert_eq!(marker.title, "Partial sync (2 patterns)");
    // Nothing is pending any more.
    let id = e.project(ROOT).unwrap().active_job.unwrap().0;
    e.submit(&mut io, ROOT, &s, crate::Request::Cancel(id)).unwrap();
    io.advance(5_000);
    let t = e.tick(&mut io, ROOT, &s);
    assert!(!e.busy(ROOT));
    assert_eq!(t.next_tick_ms, None);
}

/// A deleted BUILD file (package gone) cannot be partially synced: out of date instead, other packages still go.
#[test]
fn deleted_build_files_mark_out_of_date() {
    let (mut io, mut e) = synced();
    let s = settings("partial");
    let t = e.files_changed(&mut io, ROOT, &s, &[abs("gone/BUILD")]);
    assert_eq!(statuses(&t.effects), vec!["Bazel: out of date"]);
    assert_eq!(t.next_tick_ms, None, "no partial sync of a deleted package");
    io.add_project_file(ROOT, "app/BUILD.bazel", "");
    let t = e.files_changed(&mut io, ROOT, &s, &[abs("gone/BUILD"), abs("app/BUILD.bazel")]);
    assert_eq!(t.next_tick_ms, Some(2_000));
    let meta = crate::persist::Meta::new(ROOT);
    let c = classify(&mut io, ROOT, "", &meta, &[], &[abs("gone/BUILD"), abs("app/BUILD.bazel")]);
    assert_eq!(c.removed_builds, vec!["gone/BUILD"]);
    assert_eq!(c.build_patterns, vec!["//app:all"]);
    // `off`: not tracked.
    let (mut io, mut e) = synced();
    assert!(e.files_changed(&mut io, ROOT, &settings("off"), &[abs("gone/BUILD")]).effects.is_empty());
}

#[test]
fn due_request_takes_the_pending_patterns() {
    let mut w = Watch::default();
    let s = settings("partial");
    assert_eq!(due_request(&mut w, 10, &s), None);
    w.pending.insert("//b:all".into());
    w.pending.insert("//a:all".into());
    w.due_ms = Some(100);
    assert_eq!(due_request(&mut w, 99, &s), None);
    let r = due_request(&mut w, 100, &Settings { build_on_sync: true, ..s.clone() });
    assert_eq!(r, Some(Request::SyncPatterns { patterns: vec!["//a:all".into(), "//b:all".into()], build: true }));
    assert!(w.pending.is_empty() && w.due_ms.is_none());
    assert_eq!(due_request(&mut w, 1_000, &s), None);
}

/// BUILD changes are ignored while a full sync of the root is between S3 and S9 (gazelle; that sync covers them).
#[test]
fn build_changes_ignored_in_the_build_window() {
    for auto in ["notify", "partial"] {
        let (mut io, mut e) = synced();
        e.sync_session(ROOT).unwrap().borrow_mut().in_build_window = true;
        let t = e.files_changed(&mut io, ROOT, &settings(auto), &[abs("app/BUILD.bazel")]);
        assert!(t.effects.is_empty(), "{auto}");
        assert_eq!(t.next_tick_ms, None, "{auto}");
        assert!(matches!(status_of(&e), SyncStatus::Synced { .. }), "{auto}");
        // Configuration changes still count.
        let t = e.files_changed(&mut io, ROOT, &settings(auto), &[abs("MODULE.bazel")]);
        assert_eq!(status_of(&e), SyncStatus::OutOfDate);
        assert_eq!(notifications(&t.effects), vec!["Bazel configuration changed"]);
    }
}

#[test]
fn config_changes_notify_unless_off() {
    for path in [
        "MODULE.bazel",
        "MODULE.bazel.lock",
        "deps.MODULE.bazel",
        "WORKSPACE.bazel",
        ".bazelrc",
        "tools/ci.bazelrc",
        ".bazelversion",
        ".bazeliskrc",
        ".bazelignore",
        "REPO.bazel",
        ".bazelproject",
        "tools/imported.bazelproject",
    ] {
        let (mut io, mut e) = synced();
        let t = e.files_changed(&mut io, ROOT, &settings("partial"), &[abs(path)]);
        assert_eq!(status_of(&e), SyncStatus::OutOfDate, "{path}");
        let (level, _, actions) = notification(&t.effects, "Bazel configuration changed").unwrap();
        assert_eq!(level, Level::Info);
        assert_eq!(actions, vec![UiAction::new("Sync", "sync")], "never automatic: an action");
        assert_eq!(t.next_tick_ms, None, "{path}: no sync starts");
    }
    let (mut io, mut e) = synced();
    let t = e.files_changed(&mut io, ROOT, &settings("off"), &[abs("MODULE.bazel")]);
    assert_eq!(status_of(&e), SyncStatus::OutOfDate);
    assert!(notifications(&t.effects).is_empty());
    // A BUILD change in the same batch does not start a partial sync (a full one is needed).
    let (mut io, mut e) = synced();
    let t = e.files_changed(&mut io, ROOT, &settings("partial"), &[abs("a/BUILD"), abs(".bazelrc")]);
    assert_eq!(t.next_tick_ms, None);
}

#[test]
fn starlark_changes_mark_out_of_date_silently() {
    let (mut io, mut e) = synced();
    let t = e.files_changed(&mut io, ROOT, &settings("partial"), &[abs("tools/defs.bzl")]);
    assert_eq!(statuses(&t.effects), vec!["Bazel: out of date"]);
    assert!(notifications(&t.effects).is_empty());
    assert_eq!(t.next_tick_ms, None);
}

#[test]
fn own_files_are_ignored() {
    let (mut io, mut e) = synced();
    let s = settings("notify");
    let ours = [abs(".bazelbsp/config/aspect.bzl"), abs("bazel-bin/x/BUILD"), "/elsewhere/BUILD".into(), ROOT.into()];
    assert!(e.files_changed(&mut io, ROOT, &s, &ours).effects.is_empty());
    assert!(matches!(status_of(&e), SyncStatus::Synced { .. }));
    // A file whose content equals our last write (meta.written) is ignored; once edited it counts.
    let mut meta = crate::persist::Meta::load(&mut io, ROOT).unwrap();
    let text = "directories:\n  .\n";
    meta.written.insert("generated.bazelproject".into(), crate::model_write::content_hash(text));
    meta.save(&mut io).unwrap();
    io.add_project_file(ROOT, "generated.bazelproject", text);
    let mut e = synced_engine(&mut io);
    assert!(e.files_changed(&mut io, ROOT, &s, &[abs("generated.bazelproject")]).effects.is_empty());
    io.add_project_file(ROOT, "generated.bazelproject", "directories:\n  app\n");
    let t = e.files_changed(&mut io, ROOT, &s, &[abs("generated.bazelproject")]);
    assert_eq!(notifications(&t.effects), vec!["Bazel configuration changed"]);
}

/// The default project view lives under `.bazelbsp/` (which is otherwise ignored): the sync creating it is not a
/// change, a user edit is; imports of the loaded view count whatever their name.
#[test]
fn default_view_and_imports_are_project_view_files() {
    let (mut io, mut e) = synced();
    let s = settings("notify");
    let default = match gd_projectview::locate(None, &|_| false, &mut |_| None) {
        gd_projectview::Located::CreateDefault { contents, .. } => contents,
        gd_projectview::Located::Existing(p) => panic!("{p}"),
    };
    io.add_project_file(ROOT, gd_projectview::DEFAULT_PATH, &default);
    let changed = [abs(gd_projectview::DEFAULT_PATH)];
    assert!(e.files_changed(&mut io, ROOT, &s, &changed).effects.is_empty(), "created by the sync");
    assert!(matches!(status_of(&e), SyncStatus::Synced { .. }));
    io.add_project_file(ROOT, gd_projectview::DEFAULT_PATH, &format!("{default}build_flags:\n  --copt=-O2\n"));
    let t = e.files_changed(&mut io, ROOT, &s, &changed);
    assert_eq!(notifications(&t.effects), vec!["Bazel configuration changed"]);
    assert_eq!(status_of(&e), SyncStatus::OutOfDate);

    // An import named without the `.bazelproject` suffix (known from the loaded view).
    let mut io = FakeIo::new();
    let meta = crate::persist::Meta::new(ROOT);
    let view_files = vec![".bazelproject".to_string(), "tools/common.view".to_string()];
    let c = classify(&mut io, ROOT, "", &meta, &view_files, &[abs("tools/common.view"), abs("tools/other.view")]);
    assert_eq!(c.config, vec!["tools/common.view"]);
    assert_eq!(c.sources, vec![abs("tools/other.view")]);
}

#[test]
fn unsynced_source_files_give_file_notes() {
    let (mut io, mut e) = synced();
    let s = settings("notify");
    io.add_project_file(ROOT, "app/src/main/java/a/A.java", "class A {}");
    io.add_project_file(ROOT, "app/src/main/java/a/New.java", "class New {}");
    let paths = [
        abs("app/src/main/java/a/A.java"),
        abs("app/src/main/java/a/New.java"),
        abs("app/Gone.java"),
        abs(".idea/x.xml"),
    ];
    let t = e.files_changed(&mut io, ROOT, &s, &paths);
    assert_eq!(
        t.effects,
        vec![Effect::FileNotes { root: ROOT.into(), unsynced: vec![abs("app/src/main/java/a/New.java")] }]
    );
    assert!(matches!(status_of(&e), SyncStatus::Synced { .. }), "sources do not make the project out of date");
    // Setting off → nothing.
    let off = Settings { file_notes: false, ..s };
    assert!(e.files_changed(&mut io, ROOT, &off, &paths).effects.is_empty());
}

#[test]
fn never_synced_projects_are_not_marked() {
    let mut io = FakeIo::new();
    add_workspace(&mut io);
    let mut e = Engine::new();
    e.preload(&mut io, ROOT, 100);
    let s = settings("partial");
    let t = e.files_changed(&mut io, ROOT, &s, &[abs("MODULE.bazel"), abs("a/BUILD"), abs("a/A.java")]);
    assert!(t.effects.is_empty(), "{:?}", t.effects);
    let t = e.files_changed(&mut io, ROOT, &s, &[abs("a/BUILD")]);
    assert_eq!(t.next_tick_ms, None, "no partial sync before the first sync");
    assert_eq!(status_of(&e), SyncStatus::NeverSynced);
    // Unknown roots are ignored.
    assert!(e.files_changed(&mut io, "/unknown", &s, &[abs("a/BUILD")]).effects.is_empty());
}

/// Changes during a sync: the out-of-date mark is applied when the sync has ended (it would otherwise be overwritten
/// by the sync's "synced").
#[test]
fn out_of_date_waits_for_the_running_sync() {
    let (mut io, mut e) = synced();
    let s = settings("notify");
    // A quick sync whose `bazel info` runs for a while.
    io.push_transcript(Transcript::simple(&["info", "release"], "", "", 0).chunk(2_000, &info_stdout(), ""));
    io.push_transcript(Transcript::simple(&["query", "--query_file="], "", "", 0));
    e.submit(&mut io, ROOT, &s, crate::Request::QuickSync).unwrap();
    let _ = io.tick(&mut e, ROOT, &s);
    assert!(e.busy(ROOT));
    let t = e.files_changed(&mut io, ROOT, &s, &[abs("MODULE.bazel")]);
    assert!(t.effects.is_empty(), "deferred: {:?}", t.effects);
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(finished(&effects).first().map(|f| f.0), Some(JobKind::QuickSync));
    assert_eq!(status_of(&e), SyncStatus::OutOfDate);
    assert!(notifications(&effects).contains(&"Bazel configuration changed".to_string()));
    assert_eq!(statuses(&effects).last().map(String::as_str), Some("Bazel: out of date"));
}

#[test]
fn classify_maps_into_the_workspace() {
    let mut io = FakeIo::new();
    let meta = crate::persist::Meta::new("/ws/sub");
    let paths: Vec<String> = [
        "BUILD",
        "pkg/BUILD.bazel",
        "pkg/x.bzl",
        "MODULE.bazel",
        ".bazelbsp/BUILD",
        "pkg/A.java",
        "pkg/",
        "/other/BUILD",
    ]
    .iter()
    .map(|p| if p.starts_with('/') { p.to_string() } else { format!("/ws/sub/{p}") })
    .collect();
    io.add_project_file("/ws/sub", "BUILD", "");
    io.add_project_file("/ws/sub", "pkg/BUILD.bazel", "");
    let c = classify(&mut io, "/ws/sub", "sub/", &meta, &[], &paths);
    assert_eq!(c.build_patterns, vec!["//sub/pkg:all", "//sub:all"]);
    assert_eq!(c.starlark, vec!["sub/pkg/x.bzl"]);
    assert_eq!(c.config, vec!["sub/MODULE.bazel"]);
    assert_eq!(c.sources, vec!["/ws/sub/pkg/A.java"]);
}

/// Changed run-configuration settings rewrite `runconfigs-<h>.json` at the next idle tick.
#[test]
fn run_configs_follow_settings_changes() {
    let (mut io, mut e) = synced();
    let s = settings("notify");
    let name = names::runconfigs(&h());
    // The first tick only records the settings.
    let t = e.tick(&mut io, ROOT, &s);
    assert!(t.effects.is_empty());
    assert!(io.data_file(&name).is_none());
    let changed = Settings { extra_flags: vec!["--config=remote".into()], ..s.clone() };
    let t = e.tick(&mut io, ROOT, &changed);
    assert_eq!(t.effects, vec![Effect::RunConfigsChanged { root: ROOT.into() }]);
    assert!(io.data_file(&name).unwrap().contains("--config=remote"));
    assert!(e.tick(&mut io, ROOT, &changed).effects.is_empty(), "unchanged settings: nothing");
    // The explicit API does the same and reports nothing when the file is current.
    assert!(e.refresh_run_configs(&mut io, ROOT, &changed).effects.is_empty());
    let t = e.refresh_run_configs(&mut io, ROOT, &s);
    assert_eq!(t.effects, vec![Effect::RunConfigsChanged { root: ROOT.into() }]);
    assert!(!io.data_file(&name).unwrap().contains("--config=remote"));
}

/// `MODULE.bazel`, `WORKSPACE*`, `.bazelversion`, `.bazeliskrc`, `*.bazelrc` changes make the next job re-run
/// `bazel info` (syncs and builds reuse the session's info); never while a job uses it.
#[test]
fn workspace_changes_forget_bazel_info() {
    let (mut io, mut e) = synced();
    let s = settings("notify");
    let build = |p: &str| crate::Request::Build { patterns: vec![p.to_string()], title: String::new() };
    io.push_transcript(info_transcript());
    io.push_transcript(build_transcript("", 0, &bep_finished(0, "SUCCESS")));
    e.submit(&mut io, ROOT, &s, build("//a")).unwrap();
    let _ = run(&mut io, &mut e, &s);
    assert!(e.project(ROOT).unwrap().info.is_some());
    // A source or BUILD change keeps it.
    let _ = e.files_changed(&mut io, ROOT, &s, &[abs("a/BUILD"), abs("tools/x.bzl"), abs("MODULE.bazel.lock")]);
    assert!(e.project(ROOT).unwrap().info.is_some());
    for f in [".bazelversion", "MODULE.bazel", "tools/remote.bazelrc", "WORKSPACE.bzlmod", ".bazeliskrc"] {
        // A running job keeps using the info; it is forgotten once the root is idle.
        io.push_transcript(
            Transcript::simple(&["build", "--tool_tag="], "", "", 0)
                .chunk(2_000, "", "")
                .write_from_arg("--build_event_json_file", &bep_finished(0, "SUCCESS")),
        );
        io.push_transcript(info_transcript());
        e.submit(&mut io, ROOT, &s, build("//a")).unwrap();
        let _ = io.tick(&mut e, ROOT, &s);
        assert!(e.busy(ROOT), "{f}");
        let _ = e.files_changed(&mut io, ROOT, &s, &[abs(f)]);
        assert!(e.project(ROOT).unwrap().info.is_some(), "{f}: still in use");
        let _ = run(&mut io, &mut e, &s);
        assert!(e.project(ROOT).unwrap().info.is_none(), "{f}");
        // The next build runs `bazel info` again.
        io.push_transcript(build_transcript("", 0, &bep_finished(0, "SUCCESS")));
        let before = io.spawned().len();
        e.submit(&mut io, ROOT, &s, build("//a")).unwrap();
        let _ = run(&mut io, &mut e, &s);
        let args: Vec<&str> = io.spawned()[before..].iter().map(|r| r.args[0].as_str()).collect();
        assert_eq!(args, vec!["info", "build"], "{f}");
    }
}
