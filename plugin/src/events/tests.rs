//! MockHost tests of the host/engine glue (§5.3 acceptance 3, 13c): activation, warm-up, adoption, the per-root
//! tick, effect application, project close and missing-capability notifications. Orchestration itself is proven in
//! gd-engine with FakeIo; MockHost children print `started: <program>` and never exit (§6.2).

use super::*;
use crate::hostio::{live_handles, spawn_log};
use gd_engine::persist::{Meta, SnapshotCommit};
use gd_index::{IndexSource, TargetIndex, TargetSummary};
use openidea_plugin::mock::MockHost;
use openidea_plugin::{Event, StatusMenuEntry};

const ROOT: &str = "/project";
const ALL: &[&str] = &[
    "project.read",
    "project.write",
    "events",
    "storage",
    "process:bazel",
    "clipboard",
    "editor.read",
    "run.output",
    "fs.read:~/.cache/bazel",
    "fs.read:/private/var/tmp",
];
const NO_PROGRAM: &[&str] = &["project.read", "project.write", "events", "storage"];

fn host(caps: &[&str]) -> MockHost {
    let h = MockHost::install().with_capabilities(caps);
    h.on_own_command("open-label", |_| Ok(None));
    h.on_own_command("copy-label", |_| Ok(None));
    h.add_file("MODULE.bazel", "module(name = \"ws\")\n");
    h
}

/// A host whose invoking window has no project (the client-less warm-up timer armed in `activate`).
fn windowless(caps: &[&str], roots: &[&str]) -> MockHost {
    let h = MockHost::install().with_capabilities(caps);
    h.on_own_command("open-label", |_| Ok(None));
    h.on_own_command("copy-label", |_| Ok(None));
    h.set_project_root(None);
    for r in roots {
        h.add_project(r);
    }
    h
}

fn activated(h: &MockHost) -> Gleisdreieck {
    let mut p = Gleisdreieck::default();
    activate(&mut p, &h.context("gleisdreieck.bazel")).unwrap();
    p
}

/// Routes one event the way the SDK does.
fn send(p: &mut Gleisdreieck, h: &MockHost, e: Event) {
    route(p, &[e], &h.invocation());
}

/// Fires a pending timer and routes it; `false` when it was not pending.
fn fire(p: &mut Gleisdreieck, h: &MockHost, id: &str) -> bool {
    match h.fire_timer(id) {
        Some(e) => {
            send(p, h, e);
            true
        }
        None => false,
    }
}

fn command(p: &mut Gleisdreieck, h: &MockHost, id: &str) -> Result<Option<String>, Error> {
    crate::commands::route(p, id, &h.invocation(), None)
}

/// Runs the warm-up to completion (bounded).
fn warm(p: &mut Gleisdreieck, h: &MockHost) {
    for _ in 0..200 {
        if !fire(p, h, WARM_TIMER) {
            return;
        }
    }
    panic!("the warm-up does not finish");
}

/// Commits a synced snapshot with `labels` for `root` into the mock's storage and plugin dir.
fn commit_snapshot(root: &str, labels: &[&str], release: Option<&str>) {
    let mut index = TargetIndex::default();
    for l in labels {
        let mut t = TargetSummary::new(l, "java_library", IndexSource::Aspect);
        let pkg = t.package().to_string();
        t.build_file = Some(format!("{pkg}/BUILD.bazel"));
        index.targets.push(t);
    }
    index.finish();
    let mut io = SdkHostIo::new(&crate::state::CapSet::from_capabilities(&["storage".to_string()]));
    let mut c = SnapshotCommit::new(&root_hash(root));
    c.write_shard(&mut io, "{}").unwrap();
    c.write_index(&mut io, &index).unwrap();
    c.write_runconfigs(&mut io, "[]").unwrap();
    let mut meta = Meta::new(root);
    meta.bazel_release = release.map(str::to_string);
    c.commit(&mut io, &mut meta, 1_700_000_000_000, gd_sync::snapshot::Outcome::Complete).unwrap();
}

#[test]
fn activation_only_subscribes_and_arms_the_warm_up() {
    let h = host(ALL);
    let p = activated(&h);
    let subs = h.subscriptions();
    for k in SUBSCRIBED {
        assert!(subs.contains(&k), "{}", k.name());
    }
    assert!(subs.contains(&EventKind::FilesChanged));
    assert!(subs.contains(&EventKind::RunOutput), "run.output is granted");
    assert_eq!(h.path_subscriptions()["files-changed"], WATCHED_GLOBS.map(str::to_string));
    let links: Vec<(String, String)> = h.console_links().into_iter().map(|l| (l.pattern, l.command)).collect();
    let expected: Vec<(String, String)> = [
        (REPO_MAIN_LABEL_LINK_PATTERN, "open-label"),
        (EXTERNAL_LABEL_LINK_PATTERN, "copy-label"),
        (MAIN_LABEL_LINK_PATTERN, "open-label"),
    ]
    .iter()
    .map(|(p, c)| ((*p).to_string(), (*c).to_string()))
    .collect();
    assert_eq!(links, expected);
    assert_eq!(h.timers().into_iter().collect::<Vec<_>>(), [(WARM_TIMER.to_string(), MIN_TIMER_MS)]);
    // Nothing else: no adoption, no status, no notification, no process, no storage write.
    assert!(p.roots.is_empty());
    assert!(h.status_items().is_empty());
    assert!(h.notifications().is_empty());
    assert!(h.process_runs().is_empty());
    assert!(spawn_log().is_empty());
    assert!(h.storage().is_empty());
    assert!(h.output().is_empty());
    assert!(p.caps.has("process:bazel"));
    assert_eq!(p.global_settings, Settings::default());
}

#[test]
fn run_output_is_subscribed_only_when_granted() {
    let h = host(NO_PROGRAM);
    let _p = activated(&h);
    assert!(!h.subscriptions().contains(&EventKind::RunOutput));
    assert!(h.subscriptions().contains(&EventKind::ProjectClosed));
}

#[test]
fn settings_are_read_with_defaults_for_missing_or_invalid_values() {
    let h = host(ALL);
    assert_eq!(read_settings(), Settings::default());
    h.set_setting("bazelProgram", "\"bazelisk\"");
    h.set_setting("syncOnOpen", "\"sometimes\"");
    h.set_setting("buildOnSync", "true");
    h.set_setting("autoSync", "\"partial\"");
    h.set_setting("extraBazelFlags", r#"["--config=ci", "  ", " -c dbg "]"#);
    h.set_setting("javaDebugPort", "70000");
    h.set_setting("maxRunConfigurations", "5000");
    h.set_setting("projectViewFile", "\" tools/my.bazelproject \"");
    h.set_setting("unsyncedFileNotes", "false");
    h.set_setting("testOutput", "\"errors\"");
    let s = read_settings();
    assert_eq!(s.program, "bazelisk");
    assert_eq!(s.sync_on_open, "ifNeeded", "invalid enum value keeps the default");
    assert!(s.build_on_sync);
    assert_eq!(s.auto_sync, "partial");
    assert_eq!(s.extra_flags, ["--config=ci", "-c dbg"]);
    assert_eq!(s.java_debug_port, 5005, "out of range");
    assert_eq!(s.max_run_configs, 990, "clamped");
    assert_eq!(s.project_view_file, "tools/my.bazelproject");
    assert!(!s.file_notes);
    assert_eq!(s.test_output, "errors");
    h.set_setting("javaDebugPort", "5006");
    h.set_setting("maxRunConfigurations", "3");
    let s = read_settings();
    assert_eq!((s.java_debug_port, s.max_run_configs), (5006, 10));
}

#[test]
fn warm_up_preloads_the_index_the_build_index_and_the_builtins_without_any_window_api() {
    let h = windowless(ALL, &[ROOT]);
    h.add_file("/project/MODULE.bazel", "");
    h.add_file("/project/java/x/BUILD.bazel", "");
    h.add_file("/project/java/x/defs.bzl", "");
    commit_snapshot(ROOT, &["//java/x:lib"], Some("8.2.0"));
    let mut p = activated(&h);
    warm(&mut p, &h);
    assert!(p.warm.is_done());
    assert!(p.warm.roots.is_empty());
    let state = p.engine.project(ROOT).expect("preloaded");
    assert_eq!(state.index.targets.len(), 1);
    assert!(matches!(state.status, gd_engine::SyncStatus::Synced { partial: false, .. }));
    assert!(p.build_index.get(ROOT).is_some_and(crate::buildindex::RootIndex::loaded));
    assert_eq!(p.builtins_version, Some("8.2.0"));
    assert!(!p.roots.contains_key(ROOT), "no adoption from the client-less timer");
    assert!(h.status_items().is_empty());
    assert!(h.notifications().is_empty());
    assert!(spawn_log().is_empty());
    assert!(h.timers().is_empty(), "not re-armed once done");
    // A further (stray) warm-up timer does nothing.
    on_warm_timer(&mut p, &h.invocation());
    assert!(h.timers().is_empty());
}

/// With the `ipc:` grant the daemon will most likely serve the root: the client-less warm-up leaves its local index
/// and BUILD-index globs alone (220 ms at R100k in one call right where the first editor calls arrive, gate G3-4) and
/// only loads the builtins.
#[test]
fn warm_up_skips_roots_the_daemon_will_serve() {
    let mut caps = ALL.to_vec();
    caps.push(gd_proto::paths::IPC_GRANT);
    let h = windowless(&caps, &[ROOT]);
    h.add_file("/project/MODULE.bazel", "");
    h.add_file("/project/java/x/BUILD.bazel", "");
    commit_snapshot(ROOT, &["//java/x:lib"], Some("8.2.0"));
    let mut p = activated(&h);
    warm(&mut p, &h);
    assert!(p.warm.is_done());
    assert_eq!(p.warm.detected.get(ROOT), Some(&true));
    assert!(p.engine.project(ROOT).is_none(), "no local index load");
    assert!(p.build_index.get(ROOT).is_none(), "no BUILD-index globs");
    assert_eq!(p.builtins_version, Some("8.2.0"));
}

#[test]
fn warm_up_selects_builtins_from_bazelversion_and_skips_other_projects() {
    let h = windowless(ALL, &["/plain", "/ws"]);
    h.add_file("/ws/WORKSPACE.bazel", "");
    h.add_file("/ws/.bazelversion", "7.6.1\n");
    let mut p = activated(&h);
    warm(&mut p, &h);
    assert_eq!(p.warm.detected.get("/plain"), Some(&false));
    assert_eq!(p.warm.detected.get("/ws"), Some(&true));
    assert!(p.build_index.get("/ws").is_some());
    assert!(p.build_index.get("/plain").is_none());
    assert_eq!(p.builtins_version, Some("7.6.0"));
}

#[test]
fn adoption_reads_the_windows_settings_and_opens_the_project() {
    let h = host(ALL);
    h.set_setting("syncOnOpen", "\"never\"");
    let mut p = activated(&h);
    send(&mut p, &h, Event::EditorFocused(None));
    let ui = &p.roots[ROOT];
    assert!(ui.adopted);
    assert_eq!(ui.settings.sync_on_open, "never");
    assert_eq!(h.status_items()["bazel"].text, "Bazel: not synced");
    assert_eq!(h.context_keys().get("workspace"), Some(&openidea_plugin::ContextValue::Flag(true)));
    assert!(!h.timers().contains_key(&tick_timer(ROOT)), "nothing queued with syncOnOpen = never");
    // Adopted once: a second event does not open the project again.
    let before = h.status_items();
    send(&mut p, &h, Event::Other { kind: "project-tree-expanded".into(), data: "[\"/project/a\"]".into() });
    assert_eq!(h.status_items(), before);
}

/// Window-bound ticks re-read the settings (≈ 20 host calls) at most every `SETTINGS_REFRESH_MS`, not on every tick
/// (gate G3-4); a `settings-changed` event outside the root's window makes the next tick re-read them.
#[test]
fn ticks_re_read_the_settings_at_most_every_refresh_interval() {
    let h = host(ALL);
    let mut p = activated(&h);
    send(&mut p, &h, Event::Other { kind: "project-tree-expanded".into(), data: "[]".into() });
    assert_eq!(p.roots[ROOT].settings.program, "auto");
    h.set_setting("bazelProgram", "\"bazelisk\"");
    assert!(fire(&mut p, &h, &tick_timer(ROOT)));
    assert_eq!(p.roots[ROOT].settings.program, "auto", "read at adoption, less than the interval ago");
    // A change seen by another window (no root): the next tick of this root reads the settings again.
    h.set_project_root(None);
    send(&mut p, &h, Event::Other { kind: "settings-changed".into(), data: "[\"bazelProgram\"]".into() });
    h.set_project_root(Some(ROOT));
    assert_eq!(p.roots[ROOT].settings_read_ms, 0);
    if !h.timers().contains_key(&tick_timer(ROOT)) {
        arm_tick(&mut p, ROOT, MIN_TIMER_MS);
    }
    assert!(fire(&mut p, &h, &tick_timer(ROOT)));
    assert_eq!(p.roots[ROOT].settings.program, "bazelisk");
}

#[test]
fn adoption_with_sync_on_open_queues_the_first_sync_and_arms_only_that_roots_tick() {
    let h = host(ALL);
    let mut p = activated(&h);
    send(&mut p, &h, Event::Other { kind: "project-tree-expanded".into(), data: "[]".into() });
    assert!(p.engine.busy(ROOT), "quick sync + full sync queued");
    assert!(h.timers().contains_key(&tick_timer(ROOT)));
    assert!(p.roots[ROOT].tick_armed);
    assert!(spawn_log().is_empty(), "processes start in the root's tick, not in the adopting call");
}

#[test]
fn non_bazel_projects_are_never_adopted() {
    let h = MockHost::install().with_capabilities(ALL);
    h.on_own_command("open-label", |_| Ok(None));
    h.on_own_command("copy-label", |_| Ok(None));
    let mut p = activated(&h);
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(p.roots.is_empty());
    assert!(h.status_items().is_empty());
    assert!(matches!(command(&mut p, &h, "sync"), Err(Error::Invalid(_))));
    // A MODULE.bazel created later makes it a Bazel project.
    h.add_file("MODULE.bazel", "");
    let fc = FilesChanged {
        project: Some(ROOT.into()),
        generation: None,
        created: vec!["MODULE.bazel".into()],
        modified: vec![],
        removed: vec![],
    };
    send(&mut p, &h, Event::FilesChanged(fc));
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(p.roots[ROOT].adopted);
}

/// The argv the engine hands to its first spawn for a `sync` request, computed with FakeIo.
fn expected_first_sync_argv() -> Vec<String> {
    let mut io = gd_engine::fake::FakeIo::new();
    io.set_capabilities(ALL);
    io.push_transcript(gd_engine::fake::Transcript::simple(&["info"], "", "", 0));
    io.add_project_file(ROOT, "MODULE.bazel", "");
    let mut e = gd_engine::Engine::new();
    let s = Settings { sync_on_open: "never".into(), ..Settings::default() };
    let _ = e.open_project(&mut io, ROOT, &s);
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let _ = io.tick(&mut e, ROOT, &s);
    io.spawned().first().expect("a spawn").args.clone()
}

#[test]
fn sync_command_spawns_the_exact_argv_inside_the_roots_tick_and_applies_its_effects() {
    let h = host(ALL);
    h.set_setting("syncOnOpen", "\"never\"");
    let mut p = activated(&h);
    assert_eq!(command(&mut p, &h, "sync").unwrap(), None);
    assert!(spawn_log().is_empty(), "the command only queues");
    let id = tick_timer(ROOT);
    assert_eq!(h.timers().get(&id), Some(&MIN_TIMER_MS));
    assert!(fire(&mut p, &h, &id));
    let spawns = spawn_log();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].root, ROOT);
    assert_eq!(spawns[0].program, "bazel");
    assert_eq!(spawns[0].args, expected_first_sync_argv());
    assert_eq!(spawns[0].args.first().map(String::as_str), Some("info"));
    assert_eq!(live_handles().get(ROOT), Some(&1));
    // Effects of the tick: the job's command line in the "Bazel" channel, the busy status item with a Cancel entry,
    // and the timer re-armed for the next tick.
    let out = h.output();
    assert!(out.get("Bazel").is_some_and(|t| t.contains("$ bazel info")), "{out:?}");
    let status = &h.status_items()["bazel"];
    assert!(status.text.starts_with("Bazel:"), "{status:?}");
    assert!(
        h.status_menu("bazel")
            .iter()
            .any(|e| matches!(e, StatusMenuEntry::Action { command, .. } if command == "sync-cancel"))
    );
    assert!(h.timers().contains_key(&id));
    assert!(p.roots[ROOT].tick_armed);
    // The next tick polls the same child (the mock never exits it): no second spawn.
    assert!(fire(&mut p, &h, &id));
    assert_eq!(spawn_log().len(), 1);
}

#[test]
fn sync_cancel_kills_the_running_job() {
    let h = host(ALL);
    h.set_setting("syncOnOpen", "\"never\"");
    let mut p = activated(&h);
    command(&mut p, &h, "sync-cancel").unwrap();
    assert!(h.notifications().iter().any(|n| n.body == "No Bazel command is running."));
    command(&mut p, &h, "sync").unwrap();
    fire(&mut p, &h, &tick_timer(ROOT));
    assert_eq!(live_handles().get(ROOT), Some(&1));
    command(&mut p, &h, "sync-cancel").unwrap();
    assert!(!p.engine.busy(ROOT));
    assert!(live_handles().is_empty(), "killed and released");
}

#[test]
fn project_closed_kills_only_that_roots_jobs() {
    let h = MockHost::install().with_capabilities(ALL);
    h.on_own_command("open-label", |_| Ok(None));
    h.on_own_command("copy-label", |_| Ok(None));
    h.set_setting("syncOnOpen", "\"never\"");
    h.set_project_root(Some("/a"));
    h.add_project("/b");
    h.add_file("/a/MODULE.bazel", "");
    h.add_file("/b/MODULE.bazel", "");
    let mut p = activated(&h);
    command(&mut p, &h, "sync").unwrap();
    assert!(fire(&mut p, &h, &tick_timer("/a")));
    // The second window.
    h.set_project_root(Some("/b"));
    command(&mut p, &h, "sync").unwrap();
    assert!(fire(&mut p, &h, &tick_timer("/b")));
    let live = live_handles();
    assert_eq!((live.get("/a"), live.get("/b")), (Some(&1), Some(&1)));
    let roots: Vec<String> = spawn_log().iter().map(|s| s.root.clone()).collect();
    assert_eq!(roots, ["/a", "/b"]);
    assert!(h.timers().contains_key(&tick_timer("/a")) && h.timers().contains_key(&tick_timer("/b")));
    // /a's window closes (the event may arrive in another window).
    send(&mut p, &h, Event::ProjectClosed("/a".into()));
    let live = live_handles();
    assert_eq!(live.get("/a"), None);
    assert_eq!(live.get("/b"), Some(&1));
    assert!(!h.timers().contains_key(&tick_timer("/a")));
    assert!(h.timers().contains_key(&tick_timer("/b")));
    assert!(!p.roots.contains_key("/a"));
    assert!(p.engine.busy("/b") && !p.engine.busy("/a"));
    // /b keeps running.
    assert!(fire(&mut p, &h, &tick_timer("/b")));
    assert_eq!(live_handles().get("/b"), Some(&1));
}

#[test]
fn ticks_of_one_root_never_advance_another() {
    let h = MockHost::install().with_capabilities(ALL);
    h.on_own_command("open-label", |_| Ok(None));
    h.on_own_command("copy-label", |_| Ok(None));
    h.set_setting("syncOnOpen", "\"never\"");
    h.set_project_root(Some("/a"));
    h.add_project("/b");
    h.add_file("/a/MODULE.bazel", "");
    h.add_file("/b/MODULE.bazel", "");
    let mut p = activated(&h);
    command(&mut p, &h, "sync").unwrap();
    h.set_project_root(Some("/b"));
    command(&mut p, &h, "sync").unwrap();
    assert!(fire(&mut p, &h, &tick_timer("/b")));
    assert_eq!(spawn_log().iter().map(|s| s.root.clone()).collect::<Vec<_>>(), ["/b"]);
    // /a's timer fires in /a's window only.
    h.set_project_root(Some("/a"));
    assert!(fire(&mut p, &h, &tick_timer("/a")));
    assert_eq!(spawn_log().iter().map(|s| s.root.clone()).collect::<Vec<_>>(), ["/b", "/a"]);
    // An unknown hash is ignored.
    on_tick_timer(&mut p, "0000000000000000", &h.invocation());
}

#[test]
fn missing_program_grant_notifies_once_with_grant_access() {
    let h = host(NO_PROGRAM);
    let mut p = activated(&h);
    send(&mut p, &h, Event::EditorFocused(Some("/project/MODULE.bazel".into())));
    assert_eq!(h.status_items()["bazel"].text, "Bazel: no permission");
    let sent = h.notifications_with_actions();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].notification.title, "Bazel workspace detected");
    let cmds: Vec<&str> = sent[0].actions.iter().map(|a| a.command.as_str()).collect();
    assert_eq!(cmds, ["open-permissions", "open-project-view"]);
    assert!(
        h.status_menu("bazel")
            .iter()
            .any(|e| matches!(e, StatusMenuEntry::Action { command, .. } if command == "open-permissions"))
    );
    // An explicit sync explains the missing grant instead of failing silently; nothing is queued.
    assert_eq!(command(&mut p, &h, "sync").unwrap(), None);
    let sent = h.notifications_with_actions();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].notification.title, "Bazel is not allowed to run");
    assert_eq!(sent[1].actions[0].command, "open-permissions");
    assert!(!h.timers().contains_key(&tick_timer(ROOT)));
    assert!(spawn_log().is_empty());
    // [Grant access] opens the permissions page.
    command(&mut p, &h, "open-permissions").unwrap();
    assert_eq!(h.opened_permissions(), 1);
}

#[test]
fn a_lost_tick_timer_is_re_armed_by_the_next_call_from_the_window() {
    let h = host(ALL);
    let mut p = activated(&h);
    send(&mut p, &h, Event::EditorFocused(None));
    let id = tick_timer(ROOT);
    assert!(h.fire_timer(&id).is_some(), "fired but never delivered");
    p.roots.get_mut(ROOT).unwrap().tick_armed = false;
    assert!(!h.timers().contains_key(&id));
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(h.timers().contains_key(&id));
    assert!(p.roots[ROOT].tick_armed);
}

#[test]
fn status_produced_for_another_window_is_shown_at_its_next_call() {
    let h = MockHost::install().with_capabilities(ALL);
    h.on_own_command("open-label", |_| Ok(None));
    h.on_own_command("copy-label", |_| Ok(None));
    h.set_setting("syncOnOpen", "\"never\"");
    h.set_project_root(Some("/a"));
    h.add_project("/b");
    h.add_file("/a/MODULE.bazel", "");
    h.add_file("/b/MODULE.bazel", "");
    let mut p = activated(&h);
    send(&mut p, &h, Event::EditorFocused(None));
    h.set_project_root(Some("/b"));
    send(&mut p, &h, Event::EditorFocused(None));
    assert_eq!(h.status_items()["bazel"].text, "Bazel: not synced");
    let effect =
        gd_engine::Effect::Status { root: "/a".into(), text: "Bazel: out of date".into(), tooltip: "x".into() };
    effects::apply(&mut p, "/a", vec![effect], &h.invocation());
    assert_eq!(h.status_items()["bazel"].text, "Bazel: not synced", "window /b keeps its own status");
    h.set_project_root(Some("/a"));
    send(&mut p, &h, Event::EditorFocused(None));
    assert_eq!(h.status_items()["bazel"].text, "Bazel: out of date");
    assert!(p.roots["/a"].status.is_none());
}

#[test]
fn files_changed_reach_the_engine_of_the_adopted_root() {
    let h = host(ALL);
    h.set_setting("syncOnOpen", "\"never\"");
    commit_snapshot(ROOT, &["//java/x:lib"], None);
    let mut p = activated(&h);
    warm(&mut p, &h);
    send(&mut p, &h, Event::EditorFocused(None));
    assert_eq!(h.status_items()["bazel"].text, "Bazel: synced");
    let fc = FilesChanged {
        project: Some(ROOT.into()),
        generation: Some(2),
        created: vec![],
        modified: vec!["MODULE.bazel".into()],
        removed: vec![],
    };
    send(&mut p, &h, Event::FilesChanged(fc));
    assert_eq!(h.status_items()["bazel"].text, "Bazel: out of date");
    assert_eq!(h.view_badges().get("targets").map(String::as_str), Some("!"));
    let sent = h.notifications_with_actions();
    assert!(sent.iter().any(
        |n| n.notification.title == "Bazel configuration changed" && n.actions.iter().any(|a| a.command == "sync")
    ));
    assert!(spawn_log().is_empty(), "notify mode never syncs by itself");
}

#[test]
fn settings_changes_are_read_in_the_roots_window() {
    let h = host(ALL);
    h.set_setting("syncOnOpen", "\"never\"");
    let mut p = activated(&h);
    send(&mut p, &h, Event::EditorFocused(None));
    h.set_setting("autoSync", "\"off\"");
    h.set_setting("maxRunConfigurations", "50");
    send(
        &mut p,
        &h,
        Event::Other { kind: "settings-changed".into(), data: "[\"autoSync\",\"maxRunConfigurations\"]".into() },
    );
    let s = &p.roots[ROOT].settings;
    assert_eq!((s.auto_sync.as_str(), s.max_run_configs), ("off", 50));
    assert_eq!(p.global_settings.auto_sync, "notify", "global values come only from window-less calls");
}

#[test]
fn warm_up_and_adoption_fall_back_when_the_timer_never_came() {
    // U-25 fallback: adoption re-arms `gd.warm` from the window when the warm-up has not run.
    let h = host(ALL);
    h.set_setting("syncOnOpen", "\"never\"");
    let mut p = activated(&h);
    assert!(h.fire_timer(WARM_TIMER).is_some(), "lost");
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(h.timers().contains_key(WARM_TIMER));
    warm(&mut p, &h);
    assert!(p.warm.is_done());
    assert!(p.build_index.get(ROOT).is_some_and(crate::buildindex::RootIndex::loaded));
}

#[test]
fn tick_ids_use_the_root_hash() {
    assert_eq!(tick_timer("/a"), format!("gd.tick.{}", root_hash("/a")));
    assert!(tick_timer("/a").len() <= 128);
}

#[test]
fn a_tick_fired_in_another_window_spawns_nothing_and_is_re_armed_from_the_roots_window() {
    let h = MockHost::install().with_capabilities(ALL);
    h.on_own_command("open-label", |_| Ok(None));
    h.on_own_command("copy-label", |_| Ok(None));
    h.set_setting("syncOnOpen", "\"never\"");
    h.set_project_root(Some("/a"));
    h.add_project("/b");
    h.add_file("/a/MODULE.bazel", "");
    h.add_file("/b/MODULE.bazel", "");
    let mut p = activated(&h);
    command(&mut p, &h, "sync").unwrap();
    h.set_project_root(Some("/b"));
    assert!(fire(&mut p, &h, &tick_timer("/a")));
    assert!(spawn_log().is_empty(), "no /a process bound to /b's window");
    assert!(!p.roots["/a"].tick_armed);
    h.set_project_root(Some("/a"));
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(h.timers().contains_key(&tick_timer("/a")));
    assert!(fire(&mut p, &h, &tick_timer("/a")));
    assert_eq!(spawn_log().len(), 1);
}

#[test]
fn a_refused_start_is_reported_by_the_tick() {
    // The plugin was granted `process:bazel`, but the host refuses the program (e.g. its pin changed, §4.10).
    let h = host(NO_PROGRAM);
    h.set_setting("syncOnOpen", "\"never\"");
    let mut p = Gleisdreieck::default();
    let mut ctx = h.context("gleisdreieck.bazel");
    ctx.capabilities.push("process:bazel".into());
    activate(&mut p, &ctx).unwrap();
    command(&mut p, &h, "sync").unwrap();
    assert!(fire(&mut p, &h, &tick_timer(ROOT)));
    assert!(spawn_log().is_empty());
    assert!(live_handles().is_empty());
    let shown: Vec<String> = h.notifications().iter().map(|n| format!("{}: {}", n.title, n.body)).collect();
    assert!(shown.iter().any(|n| n.contains("process:bazel")), "{shown:?}");
    assert!(!p.engine.busy(ROOT), "the job ended");
    assert_eq!(h.status_items()["bazel"].text, "Bazel: cannot start");
    let sent = h.notifications_with_actions();
    let last = sent.last().unwrap();
    assert_eq!(last.notification.title, "Bazel cannot start");
    assert_eq!(last.actions[0].command, "open-permissions");
}

#[test]
fn a_tick_timer_the_host_dropped_is_re_armed_once_overdue() {
    let h = host(ALL);
    let mut p = activated(&h);
    send(&mut p, &h, Event::EditorFocused(None));
    let id = tick_timer(ROOT);
    assert!(p.engine.busy(ROOT) && p.roots[ROOT].tick_armed);
    // The host drops the pending timer without delivering it: `tick_armed` stays set.
    assert!(h.fire_timer(&id).is_some());
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(!h.timers().contains_key(&id), "not overdue yet: the timer may still come");
    ticks(|t| t.due.insert(ROOT.to_string(), 0));
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(h.timers().contains_key(&id), "overdue by more than the grace period: re-armed");
    assert!(p.roots[ROOT].tick_armed);
}

#[test]
fn a_debounced_partial_sync_from_another_window_is_armed_by_the_roots_next_call() {
    let h = MockHost::install().with_capabilities(ALL);
    h.on_own_command("open-label", |_| Ok(None));
    h.on_own_command("copy-label", |_| Ok(None));
    h.set_setting("syncOnOpen", "\"never\"");
    h.set_setting("autoSync", "\"partial\"");
    h.set_project_root(Some("/a"));
    h.add_project("/b");
    h.add_file("/a/MODULE.bazel", "");
    h.add_file("/a/java/x/BUILD.bazel", "");
    commit_snapshot("/a", &["//java/x:lib"], None);
    let mut p = activated(&h);
    warm(&mut p, &h);
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(!p.engine.busy("/a") && !p.roots["/a"].tick_armed);
    // The BUILD change arrives in /b's window: the engine wants a tick (2 s debounce) but /a's timer may not be armed
    // there, and the root is not `busy` yet.
    h.set_project_root(Some("/b"));
    let fc = FilesChanged {
        project: Some("/a".into()),
        generation: Some(2),
        created: vec![],
        modified: vec!["/a/java/x/BUILD.bazel".into()],
        removed: vec![],
    };
    send(&mut p, &h, Event::FilesChanged(fc));
    assert!(!h.timers().contains_key(&tick_timer("/a")));
    assert!(tick_wanted("/a"));
    assert!(!p.engine.busy("/a"));
    // The next call from /a's window arms the tick.
    h.set_project_root(Some("/a"));
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(h.timers().contains_key(&tick_timer("/a")));
    assert!(!tick_wanted("/a"));
}

#[test]
fn a_warm_up_timer_dropped_with_a_closed_window_is_re_armed_from_another_window() {
    let h = host(ALL);
    h.set_setting("syncOnOpen", "\"never\"");
    let mut p = activated(&h);
    assert!(p.warm.due_ms.is_some());
    // The pending `gd.warm` disappears (it was bound to a window whose project closed).
    assert!(h.fire_timer(WARM_TIMER).is_some());
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(!p.warm.is_done());
    h.fire_timer(WARM_TIMER);
    assert!(!h.timers().contains_key(WARM_TIMER));
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(!h.timers().contains_key(WARM_TIMER), "not overdue yet");
    p.warm.due_ms = Some(0);
    send(&mut p, &h, Event::EditorFocused(None));
    assert!(h.timers().contains_key(WARM_TIMER));
    warm(&mut p, &h);
    assert!(p.warm.is_done());
    assert_eq!(p.warm.due_ms, None);
}

/// One compiled atom of a link pattern: its character ranges, minimum and maximum count.
type LinkAtom = (Vec<(char, char)>, usize, usize);

/// The subset of `RegExp` the console link patterns use: literals, `[…]` classes with ranges and `\` escapes, and the
/// greedy quantifiers `?`, `*`, `+` on single atoms.
fn compile_link_pattern(pattern: &str) -> Vec<LinkAtom> {
    let mut out = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        let atom = match c {
            '[' => {
                let mut ranges = Vec::new();
                let mut prev: Option<char> = None;
                loop {
                    let c = chars.next().expect("unterminated class");
                    match c {
                        ']' => break,
                        '\\' => {
                            let e = chars.next().unwrap();
                            ranges.push((e, e));
                            prev = Some(e);
                        }
                        '-' if prev.is_some() && chars.peek() != Some(&']') => {
                            let hi = chars.next().unwrap();
                            let lo = prev.take().unwrap();
                            ranges.pop();
                            ranges.push((lo, hi));
                        }
                        c => {
                            ranges.push((c, c));
                            prev = Some(c);
                        }
                    }
                }
                ranges
            }
            '\\' => {
                let e = chars.next().unwrap();
                vec![(e, e)]
            }
            c => {
                assert!(!"()|.^$*+?{".contains(c), "unsupported {c:?} in {pattern}");
                vec![(c, c)]
            }
        };
        let (min, max) = match chars.peek() {
            Some('?') => (0, 1),
            Some('*') => (0, usize::MAX),
            Some('+') => (1, usize::MAX),
            _ => (1, 1),
        };
        if max != 1 || min == 0 {
            chars.next();
        }
        out.push((atom, min, max));
    }
    out
}

fn match_here(re: &[LinkAtom], text: &[char], at: usize) -> Option<usize> {
    let Some(((atom, min, max), rest)) = re.split_first() else { return Some(at) };
    let mut n = 0;
    while n < *max && text.get(at + n).is_some_and(|c| atom.iter().any(|(lo, hi)| (lo..=hi).contains(&c))) {
        n += 1;
    }
    (*min..=n).rev().find_map(|k| match_here(rest, text, at + k))
}

/// `src/ui/consoleRules.ts` `evaluateLinks`: each rule in order over the whole line, overlapping later matches dropped.
fn console_link_matches(line: &str) -> Vec<(String, String)> {
    let text: Vec<char> = line.chars().collect();
    let mut out: Vec<(usize, usize, String)> = Vec::new();
    for rule in console_links() {
        let re = compile_link_pattern(&rule.pattern);
        let mut at = 0;
        while at < text.len() {
            match match_here(&re, &text, at) {
                Some(end) if end > at => {
                    if !out.iter().any(|(s, e, _)| at < *e && *s < end) {
                        out.push((at, end, rule.command.clone()));
                    }
                    at = end;
                }
                _ => at += 1,
            }
        }
    }
    out.sort_by_key(|(s, ..)| *s);
    out.into_iter().map(|(s, e, c)| (text[s..e].iter().collect(), c)).collect()
}

#[test]
fn console_links_open_only_main_repository_labels_and_copy_the_others() {
    let lines = [
        (
            "[20 / 40] Stamping the manifest of @maven//:org_hamcrest_hamcrest_core; 0s darwin-sandbox",
            vec![("@maven//:org_hamcrest_hamcrest_core", "copy-label")],
        ),
        (
            "Analyzing: target //java:failing_test (0 packages loaded, 0 targets configured)",
            vec![("//java:failing_test", "open-label")],
        ),
        (
            "ERROR: no such target '@@rules_java+//java:x': and @//pkg:t @@//:root (@@protobuf~//:protobuf)",
            vec![
                ("@@rules_java+//java:x", "copy-label"),
                ("@//pkg:t", "open-label"),
                ("@@//:root", "open-label"),
                ("@@protobuf~//:protobuf", "copy-label"),
            ],
        ),
        ("//a:b //c/d:e+f", vec![("//a:b", "open-label"), ("//c/d:e+f", "open-label")]),
    ];
    for (line, want) in lines {
        let got = console_link_matches(line);
        let want: Vec<(String, String)> = want.into_iter().map(|(t, c)| (t.to_string(), c.to_string())).collect();
        assert_eq!(got, want, "{line}");
        for (text, command) in &got {
            // `open-label` refuses everything that is not a main-repository label (ui/commands.rs): no such link may
            // reach it, and every main-repository label must.
            let main = crate::run::norm_label(text).starts_with("//");
            assert_eq!(*command == "open-label", main, "{text}");
        }
    }
}

#[test]
fn a_click_on_an_external_label_link_copies_the_label() {
    let h = host(ALL);
    h.set_setting("syncOnOpen", "\"never\"");
    let mut p = activated(&h);
    let line = "[20 / 40] Stamping the manifest of @maven//:org_hamcrest_hamcrest_core; 0s";
    let (text, command) = console_link_matches(line).remove(0);
    // What `ConsoleView.tsx` hands the command on a click.
    let arg = serde_json::json!({ "text": text, "line": line, "argument": null }).to_string();
    let out = crate::commands::route(&mut p, &command, &h.invocation(), Some(&arg)).unwrap();
    assert_eq!(out.as_deref(), Some("@maven//:org_hamcrest_hamcrest_core"));
    assert_eq!(h.clipboard().as_deref(), Some("@maven//:org_hamcrest_hamcrest_core"));
}
