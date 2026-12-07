//! Hook-level tests of the daemon client (docs/DESIGN-v3-daemon.md §6.0, §6.5, §7.2–7.4; WP25 acceptance): MockHost
//! for the plugin side, `ScriptedNet`/`ScriptedPeer` daemons behind the `Net` seam, scripted `ensure` runs, and the
//! IPC-wait meter of every entry point.

use super::*;
use crate::daemon::testkit::{EnsureScript, TestNet};
use crate::state::{CapSet, FallbackReason, ProjectUi, UpdateSide};
use gd_proto::testkit::{PeerConfig, Script, ScriptedPeer, default_hello_reply};
use openidea_plugin::mock::MockHost;

const ROOT: &str = "/project";
const T0: u64 = 10_000_000;

fn caps(extra: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = ["project.read", "project.write", "events", "storage", "process:bazel", "run.output"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    v.extend(extra.iter().map(|s| s.to_string()));
    v
}

const IPC: &str = gd_proto::paths::IPC_GRANT;
const PROC: &str = bootstrap::PROCESS_GRANT;

struct H {
    host: MockHost,
    net: TestNet,
    p: Gleisdreieck,
    now: u64,
}

fn peer_cfg() -> PeerConfig {
    let mut hello = default_hello_reply();
    hello.daemon.workspace = ROOT.into();
    hello.daemon.version = "3.0.0".into();
    PeerConfig { hello, ..Default::default() }
}

fn daemon_peer() -> ScriptedPeer {
    ScriptedPeer::new(peer_cfg())
}

fn sock() -> String {
    gd_proto::paths::socket_candidates(ROOT, false).remove(0)
}

impl H {
    fn new(extra_caps: &[&str]) -> H {
        let host = MockHost::install();
        sys::set_now_ms(Some(T0));
        meter::reset();
        ROUTES.with(|r| r.borrow_mut().clear());
        let net = TestNet::install();
        bootstrap::forget_pending_stores();
        let mut p = Gleisdreieck { caps: CapSet::from_capabilities(&caps(extra_caps)), ..Default::default() };
        p.roots.insert(ROOT.to_string(), ProjectUi { adopted: true, ..Default::default() });
        H { host, net, p, now: T0 }
    }

    fn listen(&self) {
        self.net.net.listen(&sock(), daemon_peer);
    }

    fn listen_with(&self, f: impl Fn() -> ScriptedPeer + Send + Sync + 'static) {
        self.net.net.listen(&sock(), f);
    }

    fn ctx(&self) -> openidea_plugin::Invocation<'static> {
        self.host.invocation()
    }

    fn adopt(&mut self) {
        let ctx = self.ctx();
        on_adopt(&mut self.p, ROOT, &ctx);
    }

    fn tick(&mut self) -> Option<u32> {
        let ctx = self.ctx();
        on_tick(&mut self.p, ROOT, &ctx)
    }

    fn advance(&mut self, ms: u64) {
        self.now += ms;
        sys::set_now_ms(Some(self.now));
        for (_, peer) in self.net.net.connections() {
            peer.advance(ms);
        }
    }

    fn mode(&self) -> Mode {
        mode(&self.p, ROOT)
    }

    fn peer(&self) -> ScriptedPeer {
        self.net.last_peer().expect("a connection")
    }

    /// Every notification shown (any API), as (title, body).
    fn notices(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = self.host.notifications().into_iter().map(|n| (n.title, n.body)).collect();
        v.extend(
            self.host.project_notifications().into_iter().map(|(_, n)| (n.notification.title, n.notification.body)),
        );
        v
    }

    fn status_text(&self) -> Option<String> {
        self.host
            .status_items()
            .get(crate::ui::status::BAZEL_ITEM)
            .map(|s| s.text.clone())
            .or_else(|| self.p.roots.get(ROOT).and_then(|u| u.status.clone()).map(|s| s.0))
    }
}

impl Drop for H {
    fn drop(&mut self) {
        sys::set_net(None);
        sys::set_now_ms(None);
        ROUTES.with(|r| r.borrow_mut().clear());
    }
}

fn assert_wait_within(entry: &str, max_us: u64) {
    if let Some((us, _)) = meter::report().get(entry) {
        assert!(*us <= max_us, "{entry}: {us} µs IPC wait > {max_us} µs");
    }
}

// ------------------------------------------------------------------------------------------------ §7.2 transitions

#[test]
fn reachable_daemon_becomes_the_engine_on_adoption() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    assert_eq!(h.mode(), Mode::Daemon);
    assert!(is_daemon(&h.p, ROOT));
    assert!(route_for(ROOT).is_some());
    assert_eq!(h.p.daemons.len(), 1);
    assert_eq!(h.peer().methods(), ["hello", "root.open"]);
    // `hello` and `root.open` were pipelined in one call.
    let open = h.peer().requests()[1].params::<gd_proto::methods::RootOpenM>().unwrap();
    assert_eq!(open.root, ROOT);
    assert!(open.grants.bazel && open.grants.project_write);
    assert_eq!(open.settings.engine, "auto");
    assert!(link(&mut h.p, ROOT).local_closed);
    assert_eq!(h.status_text().as_deref(), Some(messages::CONNECTED));
    assert!(engine_tooltip(&h.p, ROOT).starts_with("Engine: daemon 3.0.0 (pid 4242)"));
    assert_wait_within("adopt", 10_000);
    // The tick is armed while connected.
    assert!(h.host.timers().contains_key(&crate::events::tick_timer(ROOT)));
}

#[test]
fn engine_in_ide_is_forced_fallback() {
    let mut h = H::new(&[IPC, PROC]);
    h.listen();
    h.host.set_setting("engine", "\"inIde\"");
    h.adopt();
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::Forced));
    assert!(!is_daemon(&h.p, ROOT));
    assert!(h.net.connects().is_empty(), "inIde never connects");
    assert!(h.notices().is_empty(), "forced fallback is silent");
}

#[test]
fn windows_roots_and_missing_ipc_grant_fall_back() {
    let mut h = H::new(&[IPC]);
    let ctx = h.ctx();
    let win = "C:\\src\\ws";
    h.p.roots.insert(win.to_string(), ProjectUi::default());
    bootstrap::select(&mut h.p, win, &ctx, &mut IpcBudget::tick());
    assert_eq!(mode(&h.p, win), Mode::Fallback(FallbackReason::Windows));
    assert!(bootstrap::is_windows_root("\\\\server\\share"));
    assert!(!bootstrap::is_windows_root("/home/u/ws"));
    let mut h = H::new(&[]);
    h.listen();
    h.adopt();
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::NoIpcGrant));
    assert!(h.net.connects().is_empty());
}

#[test]
fn no_daemon_and_no_process_grant_falls_back() {
    let mut h = H::new(&[IPC]);
    h.adopt();
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::NoProcessGrant));
    assert_eq!(h.net.connects(), [sock()]);
    assert!(h.net.starts().is_empty());
    assert!(engine_tooltip(&h.p, ROOT).starts_with("Engine: in-IDE (small-repo mode) — "));
}

#[test]
fn ensure_from_the_tick_then_daemon() {
    let mut h = H::new(&[IPC, PROC]);
    h.net.set_factory(daemon_peer);
    h.net.script_ensure(EnsureScript::Exit {
        polls: 2,
        stdout: format!(
            "debug noise\n{{\"ok\":true,\"socket\":\"/u/.cache/gleisdreieck/run/x.sock\",\"workspace\":\"{ROOT}\",\"pid\":4242,\"started\":true}}\n"
        ),
        status: 0,
        listen: Some(sock()),
    });
    h.adopt();
    assert!(matches!(h.mode(), Mode::Ensuring { .. }));
    assert!(h.net.starts().is_empty(), "never started from adoption (providers, exports, events): only ticks/commands");
    assert_eq!(h.tick(), Some(TICK_FAST_MS));
    let argv = &h.net.starts()[0];
    assert_eq!(argv[..4], ["ensure", "--project", ROOT, "--proto"]);
    assert!(argv.contains(&"--json".to_string()) && argv.contains(&"--deadline-ms".to_string()));
    // Polled with wait(0) from later ticks, never blocking.
    h.tick();
    h.tick();
    assert!(matches!(h.mode(), Mode::Ensuring { .. }));
    h.tick(); // exits: connect + hello + root.open
    h.tick();
    assert_eq!(h.mode(), Mode::Daemon);
    assert_eq!(h.net.starts().len(), 1);
    assert_wait_within("tick", 10_000);
}

#[test]
fn ensure_retry_codes_stay_ensuring_with_backoff() {
    for script in [
        EnsureScript::Exit {
            polls: 0,
            stdout: r#"{"ok":false,"code":"starting","retry_ms":250}"#.into(),
            status: 3,
            listen: None,
        },
        EnsureScript::Exit { polls: 0, stdout: r#"{"ok":false,"code":"lock_failed"}"#.into(), status: 3, listen: None },
        EnsureScript::Exit {
            polls: 0,
            stdout: r#"{"ok":false,"code":"from_the_future"}"#.into(),
            status: 3,
            listen: None,
        },
        EnsureScript::Exit { polls: 0, stdout: "no json at all".into(), status: 3, listen: None },
        EnsureScript::Killed,
    ] {
        let mut h = H::new(&[IPC, PROC]);
        h.net.script_ensure(script.clone());
        h.adopt();
        h.tick(); // start
        h.tick(); // done → retry with backoff
        assert!(matches!(h.mode(), Mode::Ensuring { .. }), "{script:?}");
        let l = link(&mut h.p, ROOT);
        assert_eq!(l.attempt, 1, "{script:?}");
        assert_eq!(l.next_ms, h.now + 250);
        // Not before the backoff, then again.
        h.tick();
        assert_eq!(h.net.starts().len(), 1);
        h.advance(250);
        h.tick();
        assert_eq!(h.net.starts().len(), 2, "{script:?}");
    }
    assert_eq!(bootstrap::ensure_backoff(1), 250);
    assert_eq!(bootstrap::ensure_backoff(2), 1000);
    assert_eq!(bootstrap::ensure_backoff(3), 2000);
    assert_eq!(bootstrap::ensure_backoff(4), 4000);
    assert_eq!(bootstrap::ensure_backoff(100), 60_000);
}

#[test]
fn ensure_fallback_codes() {
    let cases: Vec<(&str, FallbackReason)> = vec![
        (r#"{"ok":false,"code":"no_workspace"}"#, FallbackReason::NoWorkspace),
        (r#"{"ok":false,"code":"path_too_long","limit":54}"#, FallbackReason::PathTooLong { limit: 54 }),
        (r#"{"ok":false,"code":"unsafe_dir"}"#, FallbackReason::UnsafeDir),
        (r#"{"ok":false,"code":"crash_loop"}"#, FallbackReason::CrashLoop),
        (
            r#"{"ok":false,"code":"incompatible","version":"9.0.0","proto":{"major":9,"minor":0}}"#,
            FallbackReason::Incompatible { daemon: "9.0.0".into(), side: UpdateSide::Plugin },
        ),
        (r#"{"ok":false,"code":"engine_missing"}"#, FallbackReason::NotInstalled),
        (r#"{"ok":false,"code":"other_host","host":"build-7"}"#, FallbackReason::OtherHost { host: "build-7".into() }),
        (
            r#"{"ok":false,"code":"already_running","pid":7,"state_dir":"/x"}"#,
            FallbackReason::AlreadyRunning { state_dir: "/x".into() },
        ),
    ];
    for (line, want) in cases {
        let mut h = H::new(&[IPC, PROC]);
        h.net.script_ensure(EnsureScript::Exit { polls: 0, stdout: line.into(), status: 3, listen: None });
        h.adopt();
        h.tick();
        h.tick();
        assert_eq!(h.mode(), Mode::Fallback(want.clone()), "{line}");
        // The §7.4 notice for it (where the table has one) was shown once.
        let expected = messages::fallback_notice(&want, false);
        let shown = h.notices();
        match expected {
            Some(n) => assert_eq!(shown, [(n.title, n.body)], "{line}"),
            None => assert!(shown.is_empty(), "{line}"),
        }
    }
}

#[test]
fn ensure_start_errors() {
    let cases = [
        (
            Error::Failed("program gleisdreieck-daemon was not found on PATH when this permission was allowed".into()),
            FallbackReason::Unpinned,
        ),
        (Error::Failed("gleisdreieck-daemon changed since it was approved".into()), FallbackReason::PinChanged),
        (Error::Denied("process:gleisdreieck-daemon".into()), FallbackReason::NoProcessGrant),
        (Error::NotFound("gleisdreieck-daemon".into()), FallbackReason::NotInstalled),
    ];
    for (err, want) in cases {
        let mut h = H::new(&[IPC, PROC]);
        h.net.script_ensure(EnsureScript::StartError(err));
        h.adopt();
        h.tick();
        assert_eq!(h.mode(), Mode::Fallback(want.clone()));
        if let Some(n) = messages::fallback_notice(&want, false) {
            assert_eq!(h.notices(), [(n.title, n.body)]);
        }
    }
    // Other start failures are retried a few times, then fall back.
    let mut h = H::new(&[IPC, PROC]);
    for _ in 0..bootstrap::START_FAILURES {
        h.net.script_ensure(EnsureScript::StartError(Error::Failed("at most 8 processes".into())));
    }
    h.adopt();
    for _ in 0..bootstrap::START_FAILURES {
        h.tick();
        h.advance(60_000);
    }
    assert!(matches!(h.mode(), Mode::Fallback(FallbackReason::Other(m)) if m.contains("at most 8")));
}

#[test]
fn dead_connection_reconnects_with_backoff_and_resume() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    assert_eq!(h.mode(), Mode::Daemon);
    let first = h.peer();
    first.close_now();
    // An idle connection is probed by the periodic `events.poll` (≥ 1 s): its write hits the broken pipe.
    h.tick();
    assert_eq!(h.mode(), Mode::Daemon);
    h.advance(1000);
    h.tick();
    assert_eq!(h.mode(), Mode::Reconnecting { attempt: 1, next_ms: h.now + 1000 });
    assert!(is_daemon(&h.p, ROOT), "jobs and index reads stay routed to the daemon while reconnecting");
    assert_eq!(h.status_text().as_deref(), Some(messages::CONNECTING));
    // Not before the backoff.
    let n = h.net.connects().len();
    h.tick();
    assert_eq!(h.net.connects().len(), n);
    h.advance(1000);
    h.tick();
    assert_eq!(h.mode(), Mode::Daemon);
    // The new hello resumes the session (token from host storage).
    let hello = h.peer().requests()[0].params::<gd_proto::methods::HelloM>().unwrap();
    let resume = hello.resume.expect("resume");
    assert_eq!(resume.session, 1);
    assert_eq!(resume.token, default_hello_reply().resume_token);
}

#[test]
fn failed_reconnects_run_ensure_after_the_second_failure() {
    let mut h = H::new(&[IPC, PROC]);
    h.listen();
    h.adopt();
    h.net.net.unlisten(&sock());
    h.peer().close_now();
    h.advance(1000);
    h.tick();
    assert!(matches!(h.mode(), Mode::Reconnecting { attempt: 1, .. }));
    h.advance(1000);
    h.tick(); // 1st reconnect fails
    assert!(matches!(h.mode(), Mode::Reconnecting { attempt: 2, .. }));
    assert_eq!(link(&mut h.p, ROOT).next_ms, h.now + 2000);
    h.advance(2000);
    h.tick(); // 2nd fails → ensure
    assert!(matches!(h.mode(), Mode::Ensuring { .. }), "{:?}", h.mode());
    assert!(h.net.starts().is_empty());
    h.tick();
    assert_eq!(h.net.starts().len(), 1);
    assert_eq!(bootstrap::reconnect_backoff(1), 1000);
    assert_eq!(bootstrap::reconnect_backoff(3), 4000);
    assert_eq!(bootstrap::reconnect_backoff(30), 60_000);
}

#[test]
fn three_deaths_within_ten_minutes_is_a_crash_loop() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    for i in 0..3 {
        assert_eq!(h.mode(), Mode::Daemon, "round {i}");
        h.peer().close_now();
        h.advance(1000);
        h.tick();
        h.advance(1000);
        h.tick();
    }
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::CrashLoop));
    assert!(!is_daemon(&h.p, ROOT));
    let n = messages::fallback_notice(&FallbackReason::CrashLoop, false).unwrap();
    assert_eq!(h.notices(), [(n.title.clone(), n.body.clone())]);
    // Once per root and reason: a second crash loop says nothing new.
    let ctx = h.ctx();
    bootstrap::to_fallback(&mut h.p, ROOT, FallbackReason::CrashLoop, &ctx);
    assert_eq!(h.notices().len(), 1);
    // `daemon-connect` (the [Retry] action) re-probes.
    super::commands::run(&mut h.p, messages::cmd::CONNECT, &ctx, None).unwrap();
    assert_eq!(h.mode(), Mode::Daemon);
}

#[test]
fn deaths_spread_over_more_than_ten_minutes_are_not_a_crash_loop() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    for _ in 0..4 {
        h.peer().close_now();
        h.advance(1000);
        h.tick();
        h.advance(301_000);
        h.tick();
        assert_eq!(h.mode(), Mode::Daemon);
    }
}

#[test]
fn engine_daemon_never_falls_back() {
    let mut h = H::new(&[]);
    h.host.set_setting("engine", "\"daemon\"");
    h.adopt();
    assert!(matches!(h.mode(), Mode::Reconnecting { .. }), "{:?}", h.mode());
    assert!(is_daemon(&h.p, ROOT), "editor-only: the local engine stays closed");
    assert!(link(&mut h.p, ROOT).local_closed);
    assert_eq!(h.status_text().as_deref(), Some(messages::UNAVAILABLE));
    // Jobs fail clearly instead of running locally.
    let ctx = h.ctx();
    assert!(submit(&mut h.p, &ctx, ROOT, Request::QuickSync).is_err());
}

#[test]
fn instance_rebuild_reconnects_on_the_first_tick() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    assert_eq!(h.mode(), Mode::Daemon);
    // The ticks after the connection write the roots list and the resume token (deferred, one per tick).
    for _ in 0..2 {
        h.advance(bootstrap::STORE_FLUSH_GAP_MS);
        h.tick();
    }
    // The instance goes away (idle reclaim): a fresh plugin state, same host storage, nothing queued.
    bootstrap::forget_pending_stores();
    let mut fresh = Gleisdreieck { caps: h.p.caps.clone(), ..Default::default() };
    ROUTES.with(|r| r.borrow_mut().clear());
    on_activate(&mut fresh);
    assert!(matches!(mode(&fresh, ROOT), Mode::Reconnecting { .. }));
    assert_eq!(h.host.timers().get(&crate::events::tick_timer(ROOT)), Some(&TICK_FAST_MS));
    let ctx = h.ctx();
    on_tick(&mut fresh, ROOT, &ctx);
    assert_eq!(mode(&fresh, ROOT), Mode::Daemon, "first tick after the rebuild");
    let hello = h.peer().requests()[0].params::<gd_proto::methods::HelloM>().unwrap();
    assert!(hello.resume.is_some(), "the resume token survived in host storage");
    // Adoption afterwards sends the window's settings with `root.update`.
    on_adopt(&mut fresh, ROOT, &ctx);
    assert!(h.peer().methods().contains(&"root.update".to_string()));
    assert_eq!(mode(&fresh, ROOT), Mode::Daemon);
    // A project closed while no instance ran is not restored.
    h.host.set_project_root(None);
    let mut other = Gleisdreieck::default();
    on_activate(&mut other);
    assert!(other.roots.is_empty());
}

#[test]
fn incompatible_daemon_and_wrong_workspace() {
    let mut h = H::new(&[IPC]);
    h.listen_with(|| {
        let mut cfg = peer_cfg();
        cfg.hello.proto = gd_proto::ProtoVersion { major: 0, minor: 9 };
        ScriptedPeer::new(cfg)
    });
    h.adopt();
    assert_eq!(
        h.mode(),
        Mode::Fallback(FallbackReason::Incompatible { daemon: "3.0.0".into(), side: UpdateSide::Plugin })
    );
    let n = messages::fallback_notice(
        &FallbackReason::Incompatible { daemon: "3.0.0".into(), side: UpdateSide::Plugin },
        false,
    )
    .unwrap();
    assert_eq!(h.notices(), [(n.title, n.body)]);
    assert!(bootstrap::compatible(gd_proto::PROTO));
    assert!(!bootstrap::compatible(gd_proto::ProtoVersion { major: 0, minor: 0 }));
    assert_eq!(bootstrap::incompatible_side(Some(gd_proto::ProtoVersion { major: 0, minor: 0 })), UpdateSide::Daemon);

    let mut h = H::new(&[IPC]);
    h.listen_with(|| {
        let p = daemon_peer();
        p.on("root.open", |_| Script::error(gd_proto::ErrorCode::NotFound, "different workspace"));
        p
    });
    h.adopt();
    assert!(matches!(h.mode(), Mode::Fallback(FallbackReason::Other(m)) if m.contains("different workspace")));
    assert!(h.p.daemons.values().all(|c| !c.with(|c| c.connected())) || h.p.daemons.is_empty());
}

#[test]
fn starting_daemon_keeps_root_open_retrying() {
    let mut h = H::new(&[IPC]);
    let n = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let n2 = n.clone();
    h.listen_with(move || {
        let p = daemon_peer();
        let n3 = n2.clone();
        p.on("root.open", move |r| {
            if n3.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Script::error(gd_proto::ErrorCode::NotReady, "opening_index")
            } else {
                Script::reply(&gd_proto::RootState {
                    root: r.params["root"].as_str().unwrap_or_default().into(),
                    ..Default::default()
                })
            }
        });
        p
    });
    h.adopt();
    assert_eq!(h.mode(), Mode::Probing);
    h.tick();
    assert_eq!(h.mode(), Mode::Daemon);
}

// ------------------------------------------------------------------------------------------------ §6.0 IPC discipline

/// WP25 acceptance: with a peer that never answers, every non-command, non-popup entry point waits ≤ 10 ms for IPC.
#[test]
fn a_silent_daemon_never_costs_more_than_10_ms_per_entry_point() {
    let mut h = H::new(&[IPC, PROC]);
    h.listen_with(|| {
        let p = daemon_peer();
        p.silence();
        p
    });
    h.adopt();
    assert_eq!(h.mode(), Mode::Probing);
    let ctx = h.ctx();
    for _ in 0..40 {
        h.tick();
        on_files_changed(&mut h.p, ROOT, &[format!("{ROOT}/a/BUILD")], &ctx);
        on_settings_changed(&mut h.p, ROOT, &[], &ctx);
        h.advance(250);
    }
    // The handshake never completed: the connection is given up after 3 s and retried with backoff.
    assert!(!matches!(h.mode(), Mode::Daemon));
    let report = meter::report();
    for entry in ["adopt", "tick", "files_changed", "settings_changed"] {
        let (us, calls) = report.get(entry).copied().unwrap_or_default();
        assert!(us <= 10_000, "{entry}: {us} µs");
        assert!(calls > 0 || entry != "tick");
    }
    on_project_closed(&mut h.p, ROOT);
    assert_wait_within("project_closed", 10_000);
    for (_, peer) in h.net.net.connections() {
        assert_eq!(peer.stats().blocked_writes, 0);
    }
}

#[test]
fn a_daemon_that_goes_silent_after_connecting() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    assert_eq!(h.mode(), Mode::Daemon);
    let peer = h.peer();
    peer.silence();
    let ctx = h.ctx();
    // kill -STOP: the editor keeps answering *unknown*, ticks stay within budget, then the connection is declared
    // dead (overdue + unanswered ping) and reconnects; no trap, no Failed state.
    let route = route_for(ROOT).unwrap();
    for i in 0..30 {
        let r = route.client.with(|core| {
            let mut ri = remote_index::RemoteIndex::new(core, ROOT, gd_proto::CallClass::Editor);
            let r = gd_index::IndexQuery::dir_state(&mut ri, &format!("d{i}"));
            assert!(ri.spent_us() <= 8_000);
            r
        });
        assert!(!matches!(r, gd_index::Lookup::Ready(_)));
        on_files_changed(&mut h.p, ROOT, &[format!("{ROOT}/x{i}.java")], &ctx);
        h.tick();
        h.advance(250);
    }
    assert!(matches!(h.mode(), Mode::Reconnecting { .. } | Mode::Ensuring { .. } | Mode::Daemon));
    assert!(peer.stats().blocked_writes == 0);
    assert_wait_within("tick", 10_000);
    assert_wait_within("files_changed", 10_000);
}

#[test]
fn a_daemon_that_stops_reading_never_makes_a_write_block() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    let peer = h.peer();
    peer.set_reading(false);
    let ctx = h.ctx();
    // 1 500 changed files ≈ 60 KiB of `files.changed` and a large build: far beyond the 8 KiB socket buffer.
    let paths: Vec<String> = (0..1500).map(|i| format!("{ROOT}/some/deep/package/path/File{i}.java")).collect();
    on_files_changed(&mut h.p, ROOT, &paths, &ctx);
    let patterns: Vec<String> = (0..300).map(|i| format!("//some/deep/package/path{i}/...")).collect();
    let _ = submit(&mut h.p, &ctx, ROOT, Request::Build { patterns, title: "build".into() });
    // A short stall (a GC pause, a debugger): nothing is overdue yet.
    for _ in 0..4 {
        h.tick();
        h.advance(100);
    }
    let st = peer.stats();
    assert_eq!(st.blocked_writes, 0, "no write ever blocked (credit ≤ 4 KiB)");
    assert!(st.max_unacked <= 4096, "{}", st.max_unacked);
    assert_wait_within("files_changed", 10_000);
    assert_wait_within("tick", 10_000);
    // The daemon reads again: everything arrives in order, chunked ≤ 4 KiB per request.
    peer.set_reading(true);
    for _ in 0..200 {
        h.tick();
        h.advance(50);
    }
    assert_eq!(h.mode(), Mode::Daemon);
    let reqs = peer.requests();
    let files: Vec<&gd_proto::testkit::Request> = reqs.iter().filter(|r| r.method == "files.changed").collect();
    assert!(files.len() >= 10, "{}", files.len());
    let total: usize = files.iter().map(|r| r.params["changes"].as_array().map_or(0, Vec::len)).sum();
    assert_eq!(total, 1500);
    for r in &files {
        assert!(serde_json::to_vec(&r.params).unwrap().len() <= 4096);
    }
    assert_eq!(files.last().unwrap().params["more"], false);
    assert_eq!(files[0].params["changes"][0]["path"], "some/deep/package/path/File0.java");
    assert!(reqs.iter().any(|r| r.method == "build.stage"));
    let start = reqs.iter().find(|r| r.method == "build.start").unwrap();
    assert!(start.params["stage_id"].as_u64().is_some());
}

#[test]
fn bursts_become_reconcile() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    let ctx = h.ctx();
    let paths: Vec<String> = (0..2500).map(|i| format!("{ROOT}/f{i}")).collect();
    on_files_changed(&mut h.p, ROOT, &paths, &ctx);
    h.tick();
    let r = h.peer().requests().into_iter().find(|r| r.method == "files.changed").unwrap();
    assert_eq!(r.params["reconcile"], true);
    assert!(r.params["changes"].as_array().unwrap().is_empty());
}

// ------------------------------------------------------------------------------------------------ jobs and events

#[test]
fn jobs_map_to_daemon_requests() {
    let mut h = H::new(&[IPC]);
    h.listen_with(|| {
        let p = daemon_peer();
        p.on_typed::<gd_proto::methods::SyncStart>(|_| Ok(41));
        p.on_typed::<gd_proto::methods::BuildStart>(|_| Ok(42));
        p.on_typed::<gd_proto::methods::BazelCommand>(|_| Ok(43));
        p.on_typed::<gd_proto::methods::ModelWriteM>(|_| Ok(44));
        p
    });
    h.adopt();
    let ctx = h.ctx();
    assert_eq!(submit(&mut h.p, &ctx, ROOT, Request::QuickSync).unwrap(), Some(41));
    assert_eq!(submit(&mut h.p, &ctx, ROOT, Request::Sync { build: true }).unwrap(), Some(41));
    assert_eq!(
        submit(&mut h.p, &ctx, ROOT, Request::SyncPatterns { patterns: vec!["//a/...".into()], build: false }).unwrap(),
        Some(41)
    );
    assert_eq!(
        submit(&mut h.p, &ctx, ROOT, Request::Build { patterns: vec!["//a:b".into()], title: "t".into() }).unwrap(),
        Some(42)
    );
    assert_eq!(
        submit(
            &mut h.p,
            &ctx,
            ROOT,
            Request::Command {
                args: vec!["query".into(), "//...".into()],
                title: "q".into(),
                channel: "Bazel".into(),
                diagnostics: false
            }
        )
        .unwrap(),
        Some(43)
    );
    assert_eq!(submit(&mut h.p, &ctx, ROOT, Request::WriteModel).unwrap(), Some(44));
    assert_eq!(submit(&mut h.p, &ctx, ROOT, Request::Cancel(41)).unwrap(), None);
    assert_eq!(submit(&mut h.p, &ctx, ROOT, Request::ApplyIdeSettings).unwrap(), None);
    assert_eq!(submit(&mut h.p, &ctx, ROOT, Request::AddGitignore).unwrap(), None);
    h.tick();
    let reqs = h.peer().requests();
    let modes: Vec<String> = reqs
        .iter()
        .filter(|r| r.method == "sync.start")
        .map(|r| r.params["mode"]["t"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(modes, ["Quick", "Full", "Patterns"]);
    for m in
        ["build.start", "bazel.command", "model.write", "job.cancel", "model.apply_ide_settings", "model.add_gitignore"]
    {
        assert!(reqs.iter().any(|r| r.method == m), "{m}");
    }
    assert_wait_within("submit", 1_000_000);
}

#[test]
fn denied_jobs_notify_with_grant_access() {
    let mut h = H::new(&[IPC]);
    h.listen_with(|| {
        let p = daemon_peer();
        p.on("sync.start", |_| Script::error(gd_proto::ErrorCode::Denied, "no Bazel grant reported for /project"));
        p
    });
    h.adopt();
    let ctx = h.ctx();
    assert_eq!(submit(&mut h.p, &ctx, ROOT, Request::QuickSync).unwrap(), None);
    assert!(h.notices().iter().any(|(t, _)| t == "Bazel is not allowed to run"));
}

#[test]
fn events_are_drained_into_effects() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    let peer = h.peer();
    peer.queue_event(
        Some(ROOT),
        gd_proto::Event::Status {
            text: "Bazel: indexing 40 %".into(),
            tooltip: "shard 2/5".into(),
            phase: gd_proto::Phase::Walking,
            busy: true,
        },
    );
    peer.queue_event(
        Some(ROOT),
        gd_proto::Event::ModelWritten { files: vec![gd_proto::WrittenFile { path: ".classpath".into(), hash: 7 }] },
    );
    peer.queue_event(
        None,
        gd_proto::Event::Notify {
            level: gd_proto::Level::Info,
            title: "Daemon says".into(),
            body: "hi".into(),
            actions: vec![],
            key: None,
        },
    );
    // The next reply's header announces the events; the tick polls them (wait_ms = 0).
    h.advance(1000);
    let next = h.tick();
    assert_eq!(h.status_text().as_deref(), Some("Bazel: indexing 40 %"));
    assert!(link(&mut h.p, ROOT).busy);
    assert!(next.is_some());
    assert!(h.notices().iter().any(|(t, _)| t == "Daemon says"));
    let poll = h.peer().requests().into_iter().find(|r| r.method == "events.poll").unwrap();
    assert_eq!(poll.params["wait_ms"], 0, "no long polls (§6.0 rule 2)");
    let mut io = crate::hostio::SdkHostIo::new(&h.p.caps);
    let meta = gd_engine::persist::Meta::load(&mut io, ROOT).unwrap();
    assert_eq!(meta.written.get(".classpath").map(String::as_str), Some("0000000000000007"));
    // Tick cadence (§6.5): 500 ms while busy, 2 s for 30 s after, then stop.
    let _ = h.tick();
    link(&mut h.p, ROOT).busy = true;
    h.advance(2000);
    h.tick();
    assert_eq!(next_delay(&h.p, ROOT), Some(TICK_BUSY_MS));
    link(&mut h.p, ROOT).busy = false;
    link(&mut h.p, ROOT).last_busy_ms = h.now;
    assert_eq!(next_delay(&h.p, ROOT), Some(TICK_SLOW_MS));
    h.advance(31_000);
    h.tick();
    // Queued storage writes (resume token, roots) keep the slow tick until they are written, one per gap.
    while bootstrap::stores_pending() {
        assert_eq!(next_delay(&h.p, ROOT), Some(TICK_SLOW_MS));
        h.advance(bootstrap::STORE_FLUSH_GAP_MS);
        h.tick();
    }
    assert_eq!(next_delay(&h.p, ROOT), None, "idle: the tick stops so the instance can be reclaimed");
}

/// Empty liveness polls leave the stored resume token alone; a page that moves the resume point stores it.
#[test]
fn the_resume_token_is_stored_only_when_the_resume_point_moves() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    let key = link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.key.clone());
    assert!(!key.is_empty() && bootstrap::stored_resume(&key).is_some());
    let sentinel = gd_proto::Resume { session: 999, token: "sentinel".into(), after: 0 };
    bootstrap::store_resume(&key, &sentinel);
    let polls = |h: &H| h.peer().requests().iter().filter(|r| r.method == "events.poll").count();
    let before = polls(&h);
    for _ in 0..3 {
        h.advance(1500);
        h.tick();
    }
    assert!(polls(&h) > before, "liveness polls were sent");
    assert_eq!(bootstrap::stored_resume(&key).unwrap().token, "sentinel", "empty pages write nothing");
    h.peer().queue_event(Some(ROOT), gd_proto::Event::FileNotes { unsynced: vec![] });
    for _ in 0..3 {
        h.advance(1500);
        h.tick();
    }
    let stored = bootstrap::stored_resume(&key).unwrap();
    assert_ne!(stored.token, "sentinel");
    assert!(stored.after > 0);
}

#[test]
fn closing_the_project_closes_the_root_and_the_connection() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    let peer = h.peer();
    on_project_closed(&mut h.p, ROOT);
    assert!(peer.methods().contains(&"root.close".to_string()));
    assert!(h.p.daemons.is_empty());
    assert!(route_for(ROOT).is_none());
    assert!(peer.closed_by_client());
}

#[test]
fn settings_changes_switch_engines_and_update_the_root() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    let ctx = h.ctx();
    h.host.set_setting("queryServer", "\"separate\"");
    on_settings_changed(&mut h.p, ROOT, &["queryServer".into()], &ctx);
    h.tick();
    let upd = h.peer().requests().into_iter().find(|r| r.method == "root.update").unwrap();
    assert_eq!(upd.params["settings"]["query_server"], "separate");
    h.host.set_setting("engine", "\"inIde\"");
    on_settings_changed(&mut h.p, ROOT, &["engine".into()], &ctx);
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::Forced));
    assert!(!link(&mut h.p, ROOT).local_closed, "the local engine is open again");
    assert!(route_for(ROOT).is_none());
    h.host.set_setting("engine", "\"auto\"");
    on_settings_changed(&mut h.p, ROOT, &["engine".into()], &ctx);
    h.tick();
    assert_eq!(h.mode(), Mode::Daemon);
}

#[test]
fn v3_settings_are_read_with_defaults_and_bounds() {
    let h = H::new(&[]);
    let d = bootstrap::read_v3_settings();
    assert_eq!(d, bootstrap::V3Settings::default());
    assert_eq!(d.query_server, "auto", "qob is opt-in (§16.6 item 4)");
    h.host.set_setting("daemonIdleExitMinutes", "1");
    h.host.set_setting("largeRepoTargets", "5000.7");
    h.host.set_setting("targetShardSize", "99999");
    h.host.set_setting("analysisOnOpen", "\"auto\"");
    h.host.set_setting("allowBazelShutdown", "\"bogus\"");
    h.host.set_setting("indexExternalRepos", "\"never\"");
    let s = bootstrap::read_v3_settings();
    assert_eq!(s.idle_exit_min, 5);
    assert_eq!(s.large_repo_targets, 5000);
    assert_eq!(s.target_shard_size, 10_000);
    assert_eq!(s.analysis_on_open, "auto");
    assert_eq!(s.allow_bazel_shutdown, "ask");
    assert!(!s.index_external_repos);
    // The schema has the same keys, defaults and enums.
    let schema: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/settings.schema.json")).unwrap(),
    )
    .unwrap();
    let p = &schema["properties"];
    let d = bootstrap::V3Settings::default();
    assert_eq!(p["engine"]["default"], "auto");
    assert_eq!(p["daemonIdleExitMinutes"]["default"], d.idle_exit_min);
    assert_eq!(p["largeRepoTargets"]["default"], d.large_repo_targets);
    assert_eq!(p["targetShardSize"]["default"], d.target_shard_size);
    assert_eq!(p["analysisOnOpen"]["default"], d.analysis_on_open.as_str());
    assert_eq!(p["allowBazelShutdown"]["default"], d.allow_bazel_shutdown.as_str());
    assert_eq!(p["indexExternalRepos"]["default"], "onDemand");
    assert_eq!(p["queryServer"]["default"], d.query_server.as_str());
    let enums = |k: &str| -> Vec<String> {
        p[k]["enum"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect()
    };
    assert_eq!(enums("engine"), ["auto", "daemon", "inIde"]);
    assert_eq!(enums("analysisOnOpen"), ["off", "ask", "auto"]);
    assert_eq!(enums("allowBazelShutdown"), ["never", "ask", "always"]);
    assert_eq!(enums("indexExternalRepos"), ["onDemand", "never"]);
    assert_eq!(enums("queryServer"), ["auto", "main", "separate"]);
}

#[test]
fn manifest_declares_the_daemon_grants() {
    let m: toml::Value =
        toml::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")).unwrap()).unwrap();
    let optional: Vec<&str> =
        m["capabilities"]["optional"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    for g in [gd_proto::paths::IPC_GRANT, gd_proto::paths::IPC_GRANT_XDG, bootstrap::PROCESS_GRANT] {
        assert!(optional.contains(&g), "{g}");
        assert!(m["capabilities"]["reasons"].get(g).is_some(), "reason for {g}");
    }
    assert_eq!(m["engines"]["openidea"].as_str(), Some("^1.21"));
}

#[test]
fn ws_root_from_the_root_state() {
    let c = Client::default();
    let st = |rel: &str| gd_proto::RootState { workspace_rel: rel.into(), ..Default::default() };
    assert_eq!(ws_root_of("/src/mono/sub/dir", Some(&st("sub/dir/")), &c), "/src/mono");
    assert_eq!(ws_root_of("/src/mono", Some(&st("")), &c), "/src/mono");
    assert_eq!(ws_root_of("/src/mono", None, &c), "/src/mono");
    assert_eq!(
        chunk_by_bytes(&["aaaa".into(), "bb".into(), "cccccc".into()], 8, 1),
        vec![vec!["aaaa".to_string(), "bb".to_string()], vec!["cccccc".to_string()]]
    );
    assert!(chunk_by_bytes(&[], 8, 1).is_empty());
}

#[test]
fn a_cancelled_write_reconnects_a_cancelled_read_does_not() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    let peer = h.peer();
    // Typing supersedes a completion: the host cancels the read. The connection stays.
    peer.cancel_next_read();
    let route = route_for(ROOT).unwrap();
    route.client.with(|core| {
        let mut ri = remote_index::RemoteIndex::new(core, ROOT, gd_proto::CallClass::Editor);
        let _ = gd_index::IndexQuery::dir_state(&mut ri, "a");
    });
    h.tick();
    assert_eq!(h.mode(), Mode::Daemon);
    assert_eq!(peer.stats().cancelled_reads, 1);
    // A cancelled write may have left a partial frame on the wire: the connection is closed and reconnected.
    peer.cancel_next_write(5);
    let ctx = h.ctx();
    on_files_changed(&mut h.p, ROOT, &[format!("{ROOT}/x.java")], &ctx);
    h.tick();
    assert!(matches!(h.mode(), Mode::Reconnecting { .. }), "{:?}", h.mode());
    h.advance(1000);
    h.tick();
    assert_eq!(h.mode(), Mode::Daemon);
    assert_eq!(h.net.net.connections().len(), 2);
}

#[test]
fn status_menu_entries() {
    let mut h = H::new(&[IPC]);
    assert!(status_menu(&h.p, "/nope").is_empty());
    h.listen();
    h.adopt();
    let m = status_menu(&h.p, ROOT);
    let commands: Vec<String> = m
        .iter()
        .filter_map(|e| match e {
            openidea_plugin::StatusMenuEntry::Action { command, .. } => Some(command.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(commands, [messages::cmd::STATUS, messages::cmd::RESTART, messages::cmd::LOG]);
    assert!(matches!(&m[1], openidea_plugin::StatusMenuEntry::Header(t) if t.starts_with("Engine: daemon")));
    let ctx = h.ctx();
    bootstrap::to_fallback(&mut h.p, ROOT, FallbackReason::NotInstalled, &ctx);
    let m = status_menu(&h.p, ROOT);
    assert!(
        matches!(m.last(), Some(openidea_plugin::StatusMenuEntry::Action { command, .. }) if command == messages::cmd::CONNECT)
    );
}

#[test]
fn a_file_change_on_a_dead_idle_connection_rearms_the_tick() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    assert_eq!(h.mode(), Mode::Daemon);
    // Idle: the tick stopped (§6.5); then the connection died (e.g. an editor request hit EPIPE).
    host::cancel_schedule(&crate::events::tick_timer(ROOT));
    assert!(!h.host.timers().contains_key(&crate::events::tick_timer(ROOT)));
    route_for(ROOT).unwrap().client.with(|c| c.conn.as_mut().unwrap().kill(Dead::Write("Broken pipe".into())));
    let ctx = h.ctx();
    on_files_changed(&mut h.p, ROOT, &[format!("{ROOT}/a/BUILD")], &ctx);
    assert!(h.host.timers().contains_key(&crate::events::tick_timer(ROOT)), "the reconnect must be scheduled");
    h.tick();
    assert!(matches!(h.mode(), Mode::Reconnecting { .. }), "{:?}", h.mode());
}

// ------------------------------------------------------------------------------ gate G2-1 / G2-2: the plugin's one thread

/// Adoption that heads for the daemon closes the local engine at once and takes the root out of the BUILD-index
/// warm-up (workspace-wide globs of 50–500 ms that delayed the editor calls queued behind them); a fallback brings both
/// back.
#[test]
fn the_daemon_path_stands_the_local_engine_and_warm_up_aside_until_a_fallback() {
    let mut h = H::new(&[IPC, PROC]);
    h.p.warm.roots = vec![ROOT.to_string(), "/other".to_string()];
    h.p.warm.done = false;
    h.net.script_ensure(EnsureScript::Exit {
        polls: 1,
        stdout: r#"{"ok":false,"code":"no_workspace"}"#.into(),
        status: 3,
        listen: None,
    });
    h.adopt();
    assert!(matches!(h.mode(), Mode::Ensuring { .. }));
    assert!(link(&mut h.p, ROOT).local_closed, "no local engine work while the daemon is being reached");
    assert!(is_daemon(&h.p, ROOT), "the root's tick runs no local engine tick");
    assert_eq!(h.p.warm.roots, ["/other"], "only this root leaves the warm-up");
    assert!(h.p.warm.started, "the warm-up's project listing will not queue it again");
    assert!(bootstrap::defers_local_warm(&h.p, ROOT));
    assert!(!h.host.timers().contains_key(crate::events::WARM_TIMER));
    h.tick(); // ensure started
    h.tick(); // still running
    h.tick(); // no_workspace → fallback
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::NoWorkspace));
    assert!(!link(&mut h.p, ROOT).local_closed);
    assert!(!bootstrap::defers_local_warm(&h.p, ROOT));
    assert_eq!(h.p.warm.roots, ["/other", ROOT], "the fallback root is warmed up again");
    assert!(!h.p.warm.is_done());
    assert!(h.host.timers().contains_key(crate::events::WARM_TIMER), "the warm-up timer is armed");
}

/// A root whose `ensure` keeps failing gets its local engine back after the grace period (still `Ensuring`); the
/// connection closes it again.
#[test]
fn a_root_still_ensuring_after_the_grace_period_gets_its_local_engine_back() {
    let mut h = H::new(&[IPC, PROC]);
    h.net.set_factory(daemon_peer);
    h.adopt();
    h.tick();
    h.tick();
    assert!(matches!(h.mode(), Mode::Ensuring { .. }));
    assert!(link(&mut h.p, ROOT).local_closed);
    h.advance(bootstrap::LOCAL_GRACE_MS);
    h.tick();
    assert!(matches!(h.mode(), Mode::Ensuring { .. }), "ensure keeps retrying");
    assert!(!link(&mut h.p, ROOT).local_closed);
    assert!(!is_daemon(&h.p, ROOT), "jobs run locally meanwhile");
    assert!(h.p.warm.roots.iter().any(|r| r == ROOT));
    // The daemon comes up: the local engine stands aside again.
    h.listen();
    for _ in 0..4 {
        h.advance(2000);
        h.tick();
    }
    assert_eq!(h.mode(), Mode::Daemon);
    assert!(link(&mut h.p, ROOT).local_closed);
    assert!(h.p.warm.roots.is_empty());
}

/// The first warm-up step runs before any window call: roots that adoption will most likely give to the daemon are
/// left alone there too (router hook `events::on_warm_timer`).
#[test]
fn unadopted_roots_defer_the_warm_up_when_the_daemon_is_likely() {
    let h = H::new(&[IPC]);
    let mut p = Gleisdreieck { caps: h.p.caps.clone(), ..Default::default() };
    assert!(bootstrap::defers_local_warm(&p, "/ws"));
    assert!(!bootstrap::defers_local_warm(&p, "C:\\ws"));
    h.host.set_setting("engine", "\"inIde\"");
    assert!(!bootstrap::defers_local_warm(&p, "/ws"));
    h.host.set_setting("engine", "\"auto\"");
    p.caps = CapSet::from_capabilities(&caps(&[]));
    assert!(!bootstrap::defers_local_warm(&p, "/ws"), "no ipc grant: in-IDE engine");
}

/// The connect tick writes no host storage (each `storage.set` is 5–60 ms on the plugin's thread): the roots list and
/// the resume token are written by later ticks, one per tick and at most one per `STORE_FLUSH_GAP_MS`, and the tick
/// keeps running until they are.
#[test]
fn the_connection_defers_its_storage_writes_to_later_ticks() {
    let mut h = H::new(&[IPC]);
    h.listen();
    let before = h.host.storage();
    h.adopt();
    assert_eq!(h.mode(), Mode::Daemon);
    assert_eq!(h.host.storage(), before, "adoption and handshake wrote nothing");
    let key = link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.key.clone());
    assert!(bootstrap::stored_resume(&key).is_some(), "queued values are read back");
    assert_eq!(bootstrap::persisted_roots(), [ROOT]);
    let mut writes = Vec::new();
    for _ in 0..6 {
        h.advance(bootstrap::STORE_FLUSH_GAP_MS / 2);
        let was = h.host.storage();
        assert!(next_delay(&h.p, ROOT).is_some() || !bootstrap::stores_pending(), "ticks run until flushed");
        h.tick();
        let now = h.host.storage();
        writes.push(now.iter().filter(|(k, v)| was.get(*k) != Some(v)).count());
    }
    assert!(writes.iter().all(|n| *n <= 1), "one write per tick: {writes:?}");
    assert!(!bootstrap::stores_pending());
    let stored = h.host.storage();
    assert!(stored.keys().any(|k| k == "v3/daemon/roots"));
    assert!(stored.keys().any(|k| k.ends_with("/resume")));
    // A rebuilt instance (nothing queued survives) finds both.
    bootstrap::forget_pending_stores();
    assert_eq!(bootstrap::persisted_roots(), [ROOT]);
    assert!(bootstrap::stored_resume(&key).is_some());
}

/// While events stream in (T2), the resume token moves every tick but is written at most once per
/// `STORE_FLUSH_GAP_MS`; when the stream stops the newest point is written.
#[test]
fn a_stream_of_events_writes_the_resume_token_at_most_every_two_seconds() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    let key = link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.key.clone());
    let resume_key = format!("v3/daemon/{key}/resume");
    let mut changes = 0;
    let mut last = h.host.storage().get(&resume_key).cloned();
    for i in 0..24 {
        h.peer().queue_event(Some(ROOT), gd_proto::Event::FileNotes { unsynced: vec![format!("f{i}")] });
        h.advance(250);
        h.tick();
        let now = h.host.storage().get(&resume_key).cloned();
        if now != last {
            changes += 1;
            last = now;
        }
    }
    // 6 s of ticks every 250 ms: one resume write instead of one per tick.
    assert_eq!(changes, 1, "{changes} resume writes in 6 s");
    for _ in 0..3 {
        h.advance(bootstrap::STORE_FLUSH_GAP_MS);
        h.tick();
    }
    let seen = link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.last_seen);
    assert_eq!(bootstrap::stored_resume(&key).unwrap().after, seen);
    bootstrap::forget_pending_stores();
    assert_eq!(bootstrap::stored_resume(&key).unwrap().after, seen, "written to host storage");
}
