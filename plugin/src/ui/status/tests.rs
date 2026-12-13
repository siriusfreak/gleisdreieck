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

const MAIN_LINE: &str = "Index: uses your Bazel server (queryServer = main).";
const SEPARATE_LINE: &str = "Index: separate Bazel server (queryServer = separate).";

/// Puts `ROOT` in daemon mode with an answered `root.open` reporting `targets` and, with `qob`, the query lane.
fn daemon_root(p: &mut crate::state::Gleisdreieck, targets: u64, qob: bool) {
    let mut status = gd_proto::WorkspaceStatus::default();
    status.index.targets = targets;
    status.bazel.qob = qob.then(gd_proto::QobState::default);
    let ui = p.roots.entry(ROOT.to_string()).or_default();
    ui.mode = crate::state::Mode::Daemon;
    let link = ui.daemon.get_or_insert_with(Default::default);
    link.opened = true;
    link.state = Some(gd_proto::RootState { root: ROOT.to_string(), status, ..Default::default() });
}

#[test]
fn index_server_line_has_the_exact_section_7_4_texts() {
    assert_eq!(index_server_line(IndexServer::Main, 0), MAIN_LINE);
    assert_eq!(index_server_line(IndexServer::Main, MAIN_TAX_TARGETS), MAIN_LINE, "≤ 200 000: short form");
    assert_eq!(
        index_server_line(IndexServer::Main, 1_203_442),
        "Index: uses your Bazel server (queryServer = main). With 1,203,442 targets loaded, every Bazel command in \
         this workspace can start a few seconds later (about 2.5 s at 1 million targets). Set queryServer = separate \
         to avoid this; indexing then runs a second Bazel server."
    );
    assert!(index_server_line(IndexServer::Main, MAIN_TAX_TARGETS + 1).contains("With 200,001 targets loaded,"));
    assert_eq!(index_server_line(IndexServer::Separate, 0), SEPARATE_LINE);
    assert_eq!(index_server_line(IndexServer::Separate, 5_000_000), SEPARATE_LINE, "no tax on the separate lane");
}

#[test]
fn index_server_follows_the_daemon_resolved_lane_not_the_ide_setting() {
    let mut st = gd_proto::WorkspaceStatus::default();
    assert_eq!(index_server_of(&st), IndexServer::Main);
    st.bazel.qob = Some(gd_proto::QobState::default());
    assert_eq!(index_server_of(&st), IndexServer::Separate);
    // The IDE asked for `separate`, but the daemon (daemon.toml / first session) resolved `main`.
    let mut p = plugin(ALL_CAPS);
    daemon_root(&mut p, 10, false);
    p.roots.get_mut(ROOT).unwrap().daemon.as_mut().unwrap().v3.query_server = "separate".into();
    assert_eq!(daemon_index_line(&p, ROOT).as_deref(), Some(MAIN_LINE));
    // And the other way round.
    daemon_root(&mut p, 10, true);
    p.roots.get_mut(ROOT).unwrap().daemon.as_mut().unwrap().v3.query_server = "main".into();
    assert_eq!(daemon_index_line(&p, ROOT).as_deref(), Some(SEPARATE_LINE));
}

#[test]
fn daemon_mode_status_tooltip_always_carries_the_index_line() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    // In-IDE engine: tooltip unchanged, empty stays absent.
    show_status(&p, ROOT, "Bazel: synced", "").unwrap();
    assert_eq!(host.status_items()[BAZEL_ITEM].tooltip, None);
    show_status(&p, ROOT, "Bazel: synced", "BUILD files changed").unwrap();
    assert_eq!(host.status_items()[BAZEL_ITEM].tooltip.as_deref(), Some("BUILD files changed"));
    assert_eq!(daemon_index_line(&p, ROOT), None);

    // Daemon mode, small repo on the main server: the line is the last tooltip line, also for an empty tooltip.
    daemon_root(&mut p, 1_234, false);
    show_status(&p, ROOT, "Bazel: synced", "").unwrap();
    assert_eq!(host.status_items()[BAZEL_ITEM].tooltip.as_deref(), Some(MAIN_LINE));
    let engine = "Engine: daemon 3.0.0 (pid 4242) · 1,234 targets · index gen 3";
    show_status(&p, ROOT, "Bazel: connected to daemon", engine).unwrap();
    let want = format!("{engine}\n{MAIN_LINE}");
    assert_eq!(host.status_items()[BAZEL_ITEM].tooltip.as_deref(), Some(want.as_str()));
    // Not duplicated when the tooltip already carries it (a kept status re-shown), and the daemon's own
    // "Index: T0 skeleton …" line does not suppress it.
    show_status(&p, ROOT, "Bazel: synced", &want).unwrap();
    assert_eq!(host.status_items()[BAZEL_ITEM].tooltip.as_deref(), Some(want.as_str()));
    let daemon_tip = "Index: T0 skeleton (no Bazel), T1 targets from `bazel query`.";
    show_status(&p, ROOT, "Index: 1234 targets in 50 packages", daemon_tip).unwrap();
    let want = format!("{daemon_tip}\n{MAIN_LINE}");
    assert_eq!(host.status_items()[BAZEL_ITEM].tooltip.as_deref(), Some(want.as_str()));

    // Large repo on the main server: the tax is disclosed with the last T1 count.
    daemon_root(&mut p, 1_000_000, false);
    show_status(&p, ROOT, "Bazel: synced", "").unwrap();
    let tip = host.status_items()[BAZEL_ITEM].tooltip.clone().unwrap();
    assert!(tip.starts_with(MAIN_LINE) && tip.contains("With 1,000,000 targets loaded,"), "{tip}");

    // Separate lane.
    daemon_root(&mut p, 1_000_000, true);
    show_status(&p, ROOT, "Bazel: synced", "").unwrap();
    assert_eq!(host.status_items()[BAZEL_ITEM].tooltip.as_deref(), Some(SEPARATE_LINE));

    // Before `root.open` answered (no daemon view yet) and after falling back: no line.
    p.roots.get_mut(ROOT).unwrap().daemon.as_mut().unwrap().state = None;
    assert_eq!(daemon_index_line(&p, ROOT), None);
    daemon_root(&mut p, 10, false);
    p.roots.get_mut(ROOT).unwrap().mode = crate::state::Mode::Fallback(crate::state::FallbackReason::NotInstalled);
    show_status(&p, ROOT, "Bazel: synced", "x").unwrap();
    assert_eq!(host.status_items()[BAZEL_ITEM].tooltip.as_deref(), Some("x"));
}

#[test]
fn go_driver_tooltip_lines() {
    use gd_engine::gd_model_writers::go::DriverState;
    let run = DriverState { pid: 1, start: 1000, ..DriverState::default() };
    assert!(super::driver_line(&run, 1042).contains("loading packages through Bazel (42 s so far"));
    assert!(super::driver_line(&run, 5000).contains("did not finish"));
    let ok = DriverState { end: Some(1012), exit: Some(0), ..run.clone() };
    assert_eq!(super::driver_line(&ok, 1072), "Go: packages driver OK, 60 s ago (12 s)");
    let bad = DriverState { end: Some(1012), exit: Some(1), error: "found no labels".into(), ..run };
    let l = super::driver_line(&bad, 1012);
    assert!(l.contains("failed 0 s ago: found no labels") && l.contains("Self-Check"), "{l}");
}
