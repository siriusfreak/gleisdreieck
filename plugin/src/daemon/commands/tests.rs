use super::*;
use crate::daemon::testkit::{EnsureScript, TestNet};
use crate::state::{CapSet, ProjectUi};
use gd_proto::testkit::{PeerConfig, ScriptedPeer, default_hello_reply};
use openidea_plugin::mock::MockHost;

const ROOT: &str = "/project";

fn peer() -> ScriptedPeer {
    let mut hello = default_hello_reply();
    hello.daemon.workspace = ROOT.into();
    let p = ScriptedPeer::new(PeerConfig { hello, ..Default::default() });
    p.on_typed::<m::Status>(|_| {
        Ok(gd_proto::WorkspaceStatus {
            text: "Bazel: ready".into(),
            index: gd_proto::IndexStats { targets: 1_203_442, generation: 57, ..Default::default() },
            bazel: gd_proto::BazelState {
                release: Some("8.2.0".into()),
                heap_used_mb: Some(900),
                heap_max_mb: Some(4096),
                ..Default::default()
            },
            ..Default::default()
        })
    });
    p.on_typed::<m::DaemonLog>(|p| {
        Ok(gd_proto::TextPage {
            text: format!("log from {}\n", p.after_offset),
            next: p.after_offset + 100,
            eof: p.after_offset > 0,
        })
    });
    p.on_typed::<m::SyncStart>(|_| Ok(7));
    p.on_typed::<m::AnalysisEnable>(|_| Ok(8));
    p.on_typed::<m::ScopeSuggest>(|_| {
        Ok(gd_proto::ScopeSuggestion {
            view_text: "directories:\n  a\n".into(),
            targets_estimate: 1200,
            closure_estimate: 9000,
        })
    });
    p.on_typed::<m::JobList>(|_| {
        Ok(vec![gd_proto::JobInfo { job: 5, started_ms: Some(1), title: "sync".into(), ..Default::default() }])
    });
    p
}

fn setup(caps: &[&str]) -> (MockHost, TestNet, Gleisdreieck) {
    let host = MockHost::install();
    super::super::sys::set_now_ms(Some(5_000_000));
    let net = TestNet::install();
    let sock = gd_proto::paths::socket_candidates(ROOT, false).remove(0);
    net.net.listen(&sock, peer);
    let mut all: Vec<String> = vec![gd_proto::paths::IPC_GRANT.into(), "storage".into(), "project.read".into()];
    all.extend(caps.iter().map(|s| s.to_string()));
    let mut p = Gleisdreieck { caps: CapSet::from_capabilities(&all), ..Default::default() };
    p.roots.insert(ROOT.into(), ProjectUi { adopted: true, ..Default::default() });
    let ctx = host.invocation();
    super::super::on_adopt(&mut p, ROOT, &ctx);
    assert_eq!(mode(&p, ROOT), Mode::Daemon);
    (host, net, p)
}

fn teardown() {
    super::super::sys::set_net(None);
    super::super::sys::set_now_ms(None);
    super::super::unregister_route(ROOT);
}

#[test]
fn routing() {
    let p = Gleisdreieck::default();
    for id in [
        cmd::STATUS,
        cmd::CONNECT,
        cmd::RESTART,
        cmd::STOP,
        cmd::LOG,
        cmd::ENABLE_ANALYSIS,
        cmd::INDEX_REBUILD,
        cmd::SUGGEST_SCOPE,
        cmd::INSTALL_HELP,
        cmd::KEEP_IN_IDE,
    ] {
        assert!(handles(&p, None, id), "{id}");
    }
    assert!(!handles(&p, None, "sync"));
    assert!(!handles(&p, Some(ROOT), "sync-cancel"), "fallback roots cancel locally");
}

#[test]
fn status_log_rebuild_analysis_scope_cancel() {
    let (host, _net, mut p) = setup(&[]);
    let ctx = host.invocation();
    let text = run(&mut p, cmd::STATUS, &ctx, None).unwrap().unwrap();
    assert!(text.contains("1,203,442 targets"), "{text}");
    assert!(text.contains("Bazel 8.2.0") && text.contains("heap 900/4096 MB"), "{text}");
    assert!(host.output().get("Bazel").is_some_and(|o| o.contains("daemon status")));
    // The log pages: one page per invocation.
    run(&mut p, cmd::LOG, &ctx, None).unwrap();
    run(&mut p, cmd::LOG, &ctx, None).unwrap();
    let out = host.output().get("Bazel").cloned().unwrap_or_default();
    assert!(out.contains("log from 0") && out.contains("log from 100"), "{out}");
    assert_eq!(run(&mut p, cmd::INDEX_REBUILD, &ctx, None).unwrap().as_deref(), Some("7"));
    assert!(run(&mut p, cmd::ENABLE_ANALYSIS, &ctx, Some("/project/a/X.java")).unwrap().is_some());
    let view = run(&mut p, cmd::SUGGEST_SCOPE, &ctx, None).unwrap().unwrap();
    assert!(view.starts_with("directories:"));
    // `sync-cancel` of a daemon root cancels the daemon's running job.
    assert!(handles(&p, Some(ROOT), "sync-cancel"));
    assert_eq!(run(&mut p, "sync-cancel", &ctx, None).unwrap().as_deref(), Some("5"));
    let client = link(&mut p, ROOT).client.clone().unwrap();
    client.with(|c| c.flush(&mut IpcBudget::tick()));
    let peer = _net.last_peer().unwrap();
    let methods = peer.methods();
    for m in ["status", "daemon.log", "sync.start", "analysis.enable", "scope.suggest", "job.list", "job.cancel"] {
        assert!(methods.contains(&m.to_string()), "{m}: {methods:?}");
    }
    let rebuild = peer.requests().into_iter().find(|r| r.method == "sync.start").unwrap();
    assert_eq!(rebuild.params["mode"]["t"], "Reindex");
    let analysis = peer.requests().into_iter().find(|r| r.method == "analysis.enable").unwrap();
    assert_eq!(analysis.params["files"][0], "a/X.java");
    assert!(meter::report().get("command").is_some_and(|(us, _)| *us <= 1_000_000));
    teardown();
}

#[test]
fn stop_keeps_the_local_engine_until_connect() {
    let (host, net, mut p) = setup(&[]);
    let ctx = host.invocation();
    let peer = net.last_peer().unwrap();
    run(&mut p, cmd::STOP, &ctx, None).unwrap();
    assert!(peer.methods().contains(&"daemon.shutdown".to_string()));
    assert!(matches!(mode(&p, ROOT), Mode::Fallback(_)));
    assert!(link(&mut p, ROOT).stopped);
    // No automatic re-probe while stopped.
    super::super::sys::set_now_ms(Some(5_000_000 + 3_600_000));
    super::super::on_tick(&mut p, ROOT, &ctx);
    assert!(matches!(mode(&p, ROOT), Mode::Fallback(_)));
    run(&mut p, cmd::CONNECT, &ctx, None).unwrap();
    assert_eq!(mode(&p, ROOT), Mode::Daemon);
    teardown();
}

#[test]
fn restart_shuts_down_and_runs_ensure_force() {
    let (host, net, mut p) = setup(&[bootstrap::PROCESS_GRANT]);
    let ctx = host.invocation();
    net.script_ensure(EnsureScript::Exit { polls: 0, stdout: r#"{"ok":true}"#.into(), status: 0, listen: None });
    run(&mut p, cmd::RESTART, &ctx, None).unwrap();
    assert!(net.last_peer().unwrap().methods().contains(&"daemon.shutdown".to_string()));
    let starts = net.starts();
    assert_eq!(starts.len(), 1);
    assert!(starts[0].contains(&"--force".to_string()));
    assert!(matches!(mode(&p, ROOT), Mode::Ensuring { .. }));
    // The next tick polls `ensure` and reconnects.
    super::super::on_tick(&mut p, ROOT, &ctx);
    super::super::on_tick(&mut p, ROOT, &ctx);
    assert_eq!(mode(&p, ROOT), Mode::Daemon);
    teardown();
}

#[test]
fn action_commands() {
    let host = MockHost::install();
    let ctx = host.invocation();
    let mut p = Gleisdreieck::default();
    run(&mut p, cmd::INSTALL_HELP, &ctx, None).unwrap();
    assert_eq!(host.opened_urls(), [messages::INSTALL_URL]);
    run(&mut p, cmd::KEEP_IN_IDE, &ctx, None).unwrap();
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    let meta = gd_engine::persist::Meta::load(&mut io, ROOT).unwrap();
    assert_eq!(meta.onboarding.get("daemon.keep_in_ide"), Some(&true));
    // Without a connection a daemon-only command says why in a notification (0.2.1: no "not connected" error that
    // the window may not show); status still answers.
    assert!(run(&mut p, cmd::LOG, &ctx, None).unwrap().is_none());
    let n = host.notifications();
    let last = n.last().expect("a notification");
    assert!(last.title.contains("Show Daemon Log needs gleisdreieck-daemon"), "{last:?}");
    for c in [cmd::INDEX_REBUILD, cmd::SUGGEST_SCOPE, cmd::ENABLE_ANALYSIS, cmd::BUILD_GENERATED] {
        let before = host.notifications().len();
        assert!(run(&mut p, c, &ctx, Some("//a:b")).unwrap().is_none(), "{c}");
        assert_eq!(host.notifications().len(), before + 1, "{c}: visible feedback");
    }
    assert!(run(&mut p, cmd::STATUS, &ctx, None).unwrap().is_some());
}

#[test]
fn status_text_format() {
    let st = gd_proto::WorkspaceStatus {
        text: "Bazel: synced".into(),
        tooltip: "a\nb".into(),
        running: Some(gd_proto::JobInfo { job: 3, title: "Sync".into(), ..Default::default() }),
        ..Default::default()
    };
    let t = format_status(&st, Some(&default_hello_reply()));
    assert!(t.contains("daemon 0.0.0-scripted (build scripted, pid 4242, proto 0.1)"), "{t}");
    assert!(t.contains("a · b"));
    assert!(t.contains("running: Sync (job 3)"));
}
