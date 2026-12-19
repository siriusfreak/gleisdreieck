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
        // No daemon was ever seen: "not on PATH when allowed" — not installed, or not on OpenIDEA's PATH (0.2.1: one
        // notice with the way to choose the file).
        (Error::Failed(UNPINNED_HOST_TEXT.into()), FallbackReason::NotOnPath),
        (Error::Failed("gleisdreieck-daemon changed since it was approved".into()), FallbackReason::PinChanged),
        (Error::Denied("process:gleisdreieck-daemon".into()), FallbackReason::NoProcessGrant),
        // The approved file was removed (stable 0.1.58: `pin.verify` → `Denied("<cap>: <path>: <io error>")`).
        (
            Error::Denied(
                "process:gleisdreieck-daemon: /u/.local/bin/gleisdreieck-daemon: No such file or directory (os error 2)"
                    .into(),
            ),
            FallbackReason::NotInstalled,
        ),
        (Error::NotFound("gleisdreieck-daemon".into()), FallbackReason::NotInstalled),
    ];
    for (err, want) in cases {
        let mut h = H::new(&[IPC, PROC]);
        h.net.script_ensure(EnsureScript::StartError(err));
        h.adopt();
        h.tick();
        assert_eq!(h.mode(), Mode::Fallback(want.clone()));
        match messages::fallback_notice(&want, false) {
            Some(n) => assert_eq!(h.notices(), [(n.title, n.body)]),
            None => assert!(h.notices().is_empty(), "{want:?}: {:?}", h.notices()),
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

/// The stable 0.1.58 host's start error of a `process:` grant made while the program was not on PATH
/// (`_ref/openidea/crates/ide-host/src/plugins/api.rs:1532-1540`).
const UNPINNED_HOST_TEXT: &str = "process:gleisdreieck-daemon: `gleisdreieck-daemon` was not found on PATH when this \
     permission was allowed. Restarting doesn't approve a program installed later: once `gleisdreieck-daemon` is on \
     PATH, clear process:gleisdreieck-daemon in Settings › Plugins and select it again";

/// The same host text with evidence of an installed daemon (it served this root before, or its socket exists) is
/// "installed after you allowed it" with [Open permissions]; without evidence it is "not installed".
#[test]
fn unpinned_is_installed_after_the_grant_only_when_a_daemon_was_seen() {
    // A daemon served the root in an earlier instance (persisted daemon roots).
    let mut h = H::new(&[IPC, PROC]);
    host::storage::set("v3/daemon/roots", &serde_json::to_string(&[ROOT]).unwrap()).unwrap();
    h.net.script_ensure(EnsureScript::StartError(Error::Failed(UNPINNED_HOST_TEXT.into())));
    h.adopt();
    h.tick();
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::Unpinned));
    let n = messages::fallback_notice(&FallbackReason::Unpinned, false).unwrap();
    assert_eq!(h.notices(), [(n.title, n.body)]);
    assert_eq!(n.actions.iter().map(|a| a.command.as_str()).collect::<Vec<_>>(), [messages::cmd::OPEN_PERMISSIONS]);
    drop(h);
    // Its socket exists but refuses connections (a daemon ran here and died).
    let mut h = H::new(&[IPC, PROC]);
    h.net.net.alias(&sock(), "/u/.cache/gleisdreieck/run/gone.sock"); // a stale socket: "Connection refused"
    h.net.script_ensure(EnsureScript::StartError(Error::Failed(UNPINNED_HOST_TEXT.into())));
    h.adopt();
    h.tick();
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::Unpinned));
    drop(h);
    // Nothing seen (the user's 0.2.0 log: installed in ~/.local/bin, which OpenIDEA's PATH lacked): one notice, also on
    // a small repository, that says how to choose the file; the tooltip says so too.
    let mut h = H::new(&[IPC, PROC]);
    h.net.script_ensure(EnsureScript::StartError(Error::Failed(UNPINNED_HOST_TEXT.into())));
    h.adopt();
    h.tick();
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::NotOnPath));
    let n = messages::fallback_notice(&FallbackReason::NotOnPath, false).unwrap();
    assert_eq!(h.notices(), [(n.title.clone(), n.body.clone())]);
    assert!(n.body.contains("Choose executable") && n.body.contains("~/.local/bin/gleisdreieck-daemon"));
    assert_eq!(
        n.actions.iter().map(|a| a.command.as_str()).collect::<Vec<_>>(),
        [messages::cmd::OPEN_PERMISSIONS, messages::cmd::INSTALL_HELP, messages::cmd::KEEP_IN_IDE]
    );
    assert!(engine_tooltip(&h.p, ROOT).contains("not on OpenIDEA's PATH"));
    // "Connect to daemon" answers again with the same notice (the once-per-root one was shown already).
    h.net.script_ensure(EnsureScript::StartError(Error::Failed(UNPINNED_HOST_TEXT.into())));
    let ctx = h.ctx();
    commands::run(&mut h.p, messages::cmd::CONNECT, &ctx, None).unwrap();
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::NotOnPath), "decided within the command");
    assert_eq!(h.notices(), [(n.title.clone(), n.body.clone()), (n.title.clone(), n.body.clone())]);
}

/// Post-release: with `process:gleisdreieck-daemon` and `ipc:` granted but the daemon not installed, "Bazel: Sync"
/// right after opening failed with "not connected to gleisdreieck-daemon (Bazel jobs run in gleisdreieck-daemon)"
/// (the decision waited for the first tick). The command decides at once and the sync runs in-IDE, without an error.
#[test]
fn a_sync_right_after_opening_without_an_installed_daemon_runs_in_ide() {
    let mut h = H::new(&[IPC, PROC]);
    h.net.script_ensure(EnsureScript::StartError(Error::Failed(UNPINNED_HOST_TEXT.into())));
    h.adopt();
    assert!(matches!(h.mode(), Mode::Ensuring { .. }));
    assert!(decision_pending(&h.p, ROOT));
    let ctx = h.ctx();
    let r = crate::events::submit(&mut h.p, &ctx, ROOT, Request::Sync { build: false });
    assert!(matches!(r, Ok(Some(_))), "a local job id: {r:?}");
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::NotOnPath));
    assert!(!is_daemon(&h.p, ROOT));
    assert!(h.p.engine.busy(ROOT), "the in-IDE engine runs the sync");
    assert_eq!(h.net.starts().len(), 1);
    let n = messages::fallback_notice(&FallbackReason::NotOnPath, false).unwrap();
    assert_eq!(h.notices(), [(n.title, n.body)], "no error, only the how-to-choose-the-file notice");
    assert_wait_within("submit", 1_000_000);
}

/// A Sync while `ensure` still runs is queued (no error) and goes to the daemon once it answers.
#[test]
fn a_sync_while_ensure_runs_is_queued_for_the_daemon() {
    let mut h = H::new(&[IPC, PROC]);
    h.net.set_factory(daemon_peer);
    h.net.script_ensure(EnsureScript::Exit {
        polls: 3,
        stdout: format!(
            "{{\"ok\":true,\"socket\":\"x.sock\",\"workspace\":\"{ROOT}\",\"pid\":4242,\"started\":true}}\n"
        ),
        status: 0,
        listen: Some(sock()),
    });
    h.adopt();
    let ctx = h.ctx();
    // The command starts `ensure` (no tick ran yet) and queues the sync.
    assert_eq!(crate::events::submit(&mut h.p, &ctx, ROOT, Request::Sync { build: false }).unwrap(), None);
    assert_eq!(h.net.starts().len(), 1, "started by the command");
    assert_eq!(crate::events::submit(&mut h.p, &ctx, ROOT, Request::Sync { build: false }).unwrap(), None);
    assert_eq!(link(&mut h.p, ROOT).queued, [Request::Sync { build: false }], "kept once");
    assert_eq!(h.status_text().as_deref(), Some(messages::CONNECTING));
    for _ in 0..8 {
        if h.mode() == Mode::Daemon {
            break;
        }
        h.advance(250);
        h.tick();
    }
    assert_eq!(h.mode(), Mode::Daemon);
    h.tick();
    let syncs: Vec<_> = h.peer().requests().into_iter().filter(|r| r.method == "sync.start").collect();
    assert_eq!(syncs.len(), 1);
    assert_eq!(syncs[0].params["mode"]["t"], "Full");
    assert!(link(&mut h.p, ROOT).queued.is_empty());
    assert!(h.notices().is_empty(), "{:?}", h.notices());
    assert_wait_within("tick", 10_000);
}

/// A Sync queued while `ensure` runs goes to the local engine when `ensure` ends in a fallback.
#[test]
fn a_queued_sync_runs_in_ide_when_ensure_falls_back() {
    let mut h = H::new(&[IPC, PROC]);
    h.net.script_ensure(EnsureScript::Exit {
        polls: 2,
        stdout: r#"{"ok":false,"code":"no_workspace"}"#.into(),
        status: 3,
        listen: None,
    });
    h.adopt();
    let ctx = h.ctx();
    assert_eq!(crate::events::submit(&mut h.p, &ctx, ROOT, Request::Sync { build: false }).unwrap(), None);
    assert!(!h.p.engine.busy(ROOT));
    for _ in 0..4 {
        h.tick();
    }
    assert_eq!(h.mode(), Mode::Fallback(FallbackReason::NoWorkspace));
    assert!(h.p.engine.busy(ROOT), "the queued sync runs in the in-IDE engine");
    assert!(link(&mut h.p, ROOT).queued.is_empty());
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

/// A22: "Configure Go" of a daemon-mode root is `model.configure_go` (the daemon writes the script with mode 0755);
/// the apply-ide-settings preview is the daemon's; an older daemon gets an "update" notification.
#[test]
fn configure_go_and_settings_preview_go_to_the_daemon() {
    let mut h = H::new(&[IPC]);
    h.listen_with(|| {
        let p = daemon_peer();
        p.on_typed::<gd_proto::methods::ModelConfigureGo>(|_| {
            Ok(gd_proto::WriteReport {
                written: vec![".bazelbsp/gopackagesdriver.sh".into(), ".openidea/settings.toml".into()],
                ..Default::default()
            })
        });
        p.on_typed::<gd_proto::methods::ModelIdeSettingsPreview>(|_| Ok(None));
        p
    });
    h.adopt();
    let ctx = h.ctx();
    let got = crate::commands::route(&mut h.p, "go-configure", &ctx, None).unwrap();
    assert_eq!(got.as_deref(), Some(".bazelbsp/gopackagesdriver.sh, .openidea/settings.toml"));
    crate::commands::route(&mut h.p, "apply-ide-settings", &ctx, None).unwrap();
    let reqs = h.peer().requests();
    for m in ["model.configure_go", "model.ide_settings_preview"] {
        assert!(reqs.iter().any(|r| r.method == m && r.params["root"] == ROOT), "{m}");
    }
    assert!(
        h.host.notifications().iter().any(|n| n.body.contains("already applied")),
        "the daemon's preview: {:?}",
        h.host.notifications()
    );
    assert!(h.host.process_runs().is_empty(), "no chmod in daemon mode");
}

#[test]
fn configure_go_with_an_older_daemon_asks_for_an_update() {
    let mut h = H::new(&[IPC]);
    h.listen_with(|| {
        let p = daemon_peer();
        p.on("model.configure_go", |_| Script::error(gd_proto::ErrorCode::UnknownMethod, "model.configure_go"));
        p
    });
    h.adopt();
    let ctx = h.ctx();
    assert_eq!(crate::commands::route(&mut h.p, "go-configure", &ctx, None).unwrap(), None);
    let n = h.host.notifications_with_actions();
    let n = n.iter().find(|n| n.notification.title == "Go packages driver not configured").unwrap();
    assert!(n.notification.body.contains("Update gleisdreieck-daemon"), "{}", n.notification.body);
    assert_eq!(n.actions[0].command, "daemon-install-help");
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

/// The resume token is stored for a new session only: neither empty liveness polls nor pages that move the resume
/// point write it (gate G4-5), and a reconnect that resumes the stored session writes nothing.
#[test]
fn the_resume_token_is_stored_for_a_new_session_only() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    let key = link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.key.clone());
    assert!(!key.is_empty() && bootstrap::stored_resume(&key).is_some());
    let hello = link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.hello.clone().unwrap());
    bootstrap::flush_stores(true);
    let polls = |h: &H| h.peer().requests().iter().filter(|r| r.method == "events.poll").count();
    let before = polls(&h);
    crate::prof::set_sim_io(0, 0);
    for i in 0..6 {
        if i == 3 {
            h.peer().queue_event(Some(ROOT), gd_proto::Event::FileNotes { unsynced: vec![] });
        }
        h.advance(1500);
        h.tick();
    }
    assert!(polls(&h) > before, "liveness polls were sent");
    assert!(link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.last_seen) > 0);
    assert!(!bootstrap::stores_pending(), "the moved resume point is not queued");
    // A token of the same session that differs only in `after` is not queued either …
    let same = gd_proto::Resume { session: hello.session, token: hello.resume_token.clone(), after: 77 };
    bootstrap::store_resume_later(&key, &same);
    assert!(!bootstrap::stores_pending());
    // … a reconnect that resumes it writes nothing …
    on_project_closed(&mut h.p, ROOT);
    h.adopt();
    assert_eq!(h.mode(), Mode::Daemon);
    assert!(!bootstrap::stores_pending());
    assert_eq!(crate::prof::sim_io().writes, 0);
    // … and a new session's token is.
    let new = gd_proto::Resume { session: hello.session + 1, token: "new".into(), after: 0 };
    bootstrap::store_resume_later(&key, &new);
    assert!(bootstrap::stores_pending());
    bootstrap::flush_stores(true);
    bootstrap::forget_pending_stores();
    assert_eq!(bootstrap::stored_resume(&key).unwrap().token, "new");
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
    assert_eq!(p["daemonUpdate"]["default"], d.daemon_update.as_str());
    let enums = |k: &str| -> Vec<String> {
        p[k]["enum"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect()
    };
    assert_eq!(enums("engine"), ["auto", "daemon", "inIde"]);
    assert_eq!(enums("analysisOnOpen"), ["off", "ask", "auto"]);
    assert_eq!(enums("allowBazelShutdown"), ["never", "ask", "always"]);
    assert_eq!(enums("indexExternalRepos"), ["onDemand", "never"]);
    assert_eq!(enums("queryServer"), ["auto", "main", "separate"]);
    assert_eq!(enums("daemonUpdate"), ["ask", "auto", "never"]);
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
    assert_eq!(m["engines"]["openidea"].as_str(), Some("^1.24"));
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

/// A rebuilt instance re-links the roots that were in daemon mode (`activate`, before any window call): the
/// warm-up leaves them alone too (gate G3-4: its BUILD-index globs of the R1M root ran past the host's 5 s deadline
/// for events, so every rebuilt instance trapped again). An adopted root whose local engine serves it is warmed.
#[test]
fn reactivated_daemon_roots_defer_the_warm_up() {
    let h = H::new(&[IPC]);
    let mut p = Gleisdreieck { caps: h.p.caps.clone(), ..Default::default() };
    let ui = p.roots.entry("/ws".into()).or_default();
    ui.mode = Mode::Reconnecting { attempt: 0, next_ms: 0 };
    ui.daemon = Some(RootLink::default());
    assert!(bootstrap::defers_local_warm(&p, "/ws"), "re-linked by activate, not adopted yet");
    let ui = p.roots.get_mut("/ws").unwrap();
    ui.adopted = true;
    assert!(!bootstrap::defers_local_warm(&p, "/ws"), "adopted with its local engine open");
    let ui = p.roots.get_mut("/ws").unwrap();
    ui.adopted = false;
    ui.mode = Mode::Fallback(FallbackReason::Forced);
    assert!(!bootstrap::defers_local_warm(&p, "/ws"));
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

/// Deferred storage writes wait for a pause of the editor providers (`EDITOR_QUIET_MS`), at most
/// `STORE_MAX_DEFER_MS` (gate G3-4: 25–91 ms per write while T2 ran at R1M).
#[test]
fn deferred_storage_writes_wait_for_a_pause_of_the_editor() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    assert!(bootstrap::stores_pending());
    let before = h.host.storage();
    // Typing: a provider call ends before every tick.
    for _ in 0..4 {
        h.advance(bootstrap::STORE_FLUSH_GAP_MS);
        crate::prof::note_editor_call();
        h.tick();
    }
    assert_eq!(h.host.storage(), before, "nothing written while typing");
    // A pause: the next tick writes one value.
    h.advance(bootstrap::EDITOR_QUIET_MS);
    h.tick();
    assert_ne!(h.host.storage(), before);
    // Typing never stops: written anyway once queued for `STORE_MAX_DEFER_MS`.
    bootstrap::forget_pending_stores();
    let key = link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.key.clone());
    bootstrap::store_resume_later(&key, &gd_proto::Resume { session: 1, token: "t".into(), after: 99 });
    let before = h.host.storage();
    let mut ticks = 0;
    while h.host.storage() == before {
        h.advance(bootstrap::STORE_FLUSH_GAP_MS);
        crate::prof::note_editor_call();
        h.tick();
        ticks += 1;
        assert!(ticks <= 7, "written within STORE_MAX_DEFER_MS");
    }
    assert!(ticks >= 5, "{ticks}");
}

/// A deferred storage write keeps `WRITE_SPACING_MS` from any other deferred host write (the run-config cache file of
/// this or another root), so one tick never makes two (gate G4-5).
#[test]
fn deferred_storage_writes_keep_their_distance_from_other_deferred_writes() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    assert!(bootstrap::stores_pending());
    h.advance(bootstrap::STORE_FLUSH_GAP_MS);
    let before = h.host.storage();
    bootstrap::note_deferred_write();
    h.tick();
    assert_eq!(h.host.storage(), before, "another deferred write was just made");
    h.advance(bootstrap::WRITE_SPACING_MS);
    h.tick();
    assert_ne!(h.host.storage(), before);
}

/// While events stream in (T2), the resume point moves every tick but nothing is written to host storage (gate G4-5:
/// one 24–37 ms write every 10 s at R1M); the stored token still resumes the session, and the next instance polls
/// from 0, so it receives what the daemon still holds.
#[test]
fn a_stream_of_events_writes_nothing_to_host_storage() {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    // The connection's own writes (roots list, the new session's token) first.
    while bootstrap::stores_pending() {
        h.advance(bootstrap::STORE_FLUSH_GAP_MS);
        h.tick();
    }
    let key = link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.key.clone());
    let stored = h.host.storage();
    crate::prof::set_sim_io(0, 0);
    for i in 0..240 {
        h.peer().queue_event(
            Some(ROOT),
            gd_proto::Event::Status {
                text: format!("Bazel: syncing {i}"),
                tooltip: String::new(),
                phase: Default::default(),
                busy: false,
            },
        );
        h.advance(250);
        h.tick();
    }
    let seen = link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.last_seen);
    assert!(seen >= 240, "{seen}");
    assert!(!bootstrap::stores_pending());
    assert_eq!(crate::prof::sim_io().writes, 0, "60 s of events: no storage write");
    assert_eq!(h.host.storage(), stored);
    // A rebuilt instance resumes the same session and polls from 0 (the daemon dropped what was acknowledged).
    bootstrap::forget_pending_stores();
    let r = bootstrap::stored_resume(&key).unwrap();
    let hello = link(&mut h.p, ROOT).client.as_ref().unwrap().with(|c| c.hello.clone().unwrap());
    assert_eq!((r.session, r.token.as_str()), (hello.session, hello.resume_token.as_str()));
    assert!(r.after < seen);
}

// ------------------------------------------------------------------------------------------------ IPC pressure (G3-4)

/// A daemon answering `label.complete` after `delay_ms` (one item per prefix) and everything else after 2 ms.
fn completing_peer(delay_ms: u64) -> ScriptedPeer {
    let p = daemon_peer();
    p.fallback(|_| Script::Default.after(2));
    p.on("label.complete", move |r| {
        let prefix = r.params::<m::LabelComplete>().map(|x| x.prefix).unwrap_or_default();
        Script::reply(&gd_proto::CompletionsWire {
            items: vec![gd_proto::CompletionWire {
                text: format!("{prefix}x"),
                kind: gd_proto::CompletionKindWire::Target,
                detail: None,
            }],
            complete: true,
        })
        .after(delay_ms)
    });
    p
}

/// One editor-class completion through the backend (as a provider call makes it).
fn complete_now(prefix: &str) -> gd_index::Lookup<gd_index::Completions> {
    backend::with_remote(ROOT, gd_proto::CallClass::Editor, |q| {
        q.complete(prefix, "a", gd_index::CompleteMode::Labels, 10)
    })
}

/// What the plugin's single call queue spent in a simulated T2 sync (virtual ms).
#[derive(Debug, Default)]
struct SyncSim {
    tick_max: u64,
    tick_sum: u64,
    ticks: u64,
    provider_max: u64,
    provider_sum: u64,
    providers: u64,
    /// Provider answers with the daemon's items.
    ready: u64,
    /// Provider calls that would miss the host's 50 ms soft deadline when queued right behind the tick before them.
    late: u64,
}

/// A T2 sync for `rounds` ticks of 250 ms: the daemon streams status/output events, and between two ticks the user
/// types (a completion with a new prefix, which misses the cache, then the previous round's prefix again). Every host
/// `read` that has to wait takes `overshoot_ms` longer than asked (the host's wake-up latency under CPU load).
fn simulate_sync(overshoot_ms: u64, pressure_on: bool, rounds: u32) -> SyncSim {
    conn::pressure::reset();
    conn::pressure::set_enabled(pressure_on);
    let mut h = H::new(&[IPC]);
    h.listen_with(|| completing_peer(3));
    h.adopt();
    for _ in 0..4 {
        if h.mode() == Mode::Daemon {
            break;
        }
        h.advance(250);
        h.tick();
    }
    assert_eq!(h.mode(), Mode::Daemon);
    h.net.overshoot_ms.set(overshoot_ms);
    let peer = h.peer();
    let mut s = SyncSim::default();
    for i in 0..rounds {
        peer.queue_event(
            Some(ROOT),
            gd_proto::Event::Status {
                text: format!("Bazel: analysing {i}"),
                tooltip: String::new(),
                phase: gd_proto::Phase::Walking,
                busy: true,
            },
        );
        peer.queue_event(
            Some(ROOT),
            gd_proto::Event::Output {
                channel: gd_proto::Channel::Bazel,
                text: format!("INFO: analysed {i}\n"),
                truncated: false,
                job: None,
            },
        );
        let t = peer.now_ms();
        h.tick();
        let tick = peer.now_ms() - t;
        s.tick_max = s.tick_max.max(tick);
        s.tick_sum += tick;
        s.ticks += 1;
        for prefix in [format!("//a/p{i}:"), format!("//a/p{}:", i.saturating_sub(1))] {
            let t = peer.now_ms();
            let r = complete_now(&prefix);
            let took = peer.now_ms() - t;
            s.provider_max = s.provider_max.max(took);
            s.provider_sum += took;
            s.providers += 1;
            if matches!(r, gd_index::Lookup::Ready(_)) {
                s.ready += 1;
            }
            // Worst case: the provider call was queued right behind this round's tick.
            if tick + took >= 50 {
                s.late += 1;
            }
        }
        let spent = peer.now_ms() - t;
        h.advance(250u64.saturating_sub(spent).max(1));
    }
    conn::pressure::set_enabled(true);
    s
}

/// Under IPC pressure a provider call makes no blocking RPC and reads nothing while the tick runs, and the tick does
/// not wait for bytes: neither holds the call queue for more than one overshooting read. The daemon's answers still
/// reach the cache (through the tick) for the next call.
#[test]
fn under_ipc_pressure_providers_and_ticks_do_not_wait() {
    let s = simulate_sync(20, true, 40);
    assert!(conn::pressure::seen() > 0);
    // The first overshoot is paid once (it is what reveals the pressure); after it nothing waits.
    assert!(s.tick_max <= 20, "a tick holds the queue for at most one late read: {s:?}");
    assert!(s.tick_sum <= 3 * 20, "{s:?}");
    assert_eq!(s.late, 0, "{s:?}");
    assert!(s.provider_sum <= 2 * 23, "providers neither wait nor read, except while pressure is not known: {s:?}");
    assert!(s.ready >= 38, "the tick fills the cache for the next call: {s:?}");
    // Without the pressure rules the same daemon costs every tick and every cache miss its waits plus the overshoot.
    let before = simulate_sync(20, false, 40);
    assert!(before.provider_max >= 20 && before.late > 0, "{before:?}");
    assert!(before.tick_sum >= 10 * s.tick_sum, "{before:?} vs {s:?}");
}

/// Under pressure a provider leaves the reading to a tick due within `TICK_FAST_MS`; with the tick further away (the
/// 2 s cadence after a busy period, or stopped) it reads what has arrived itself, so its fill is not left waiting.
#[test]
fn under_pressure_providers_read_only_when_no_tick_is_due_soon() {
    conn::pressure::reset();
    let mut h = H::new(&[IPC]);
    h.listen_with(|| completing_peer(3));
    h.adopt();
    for _ in 0..4 {
        if h.mode() == Mode::Daemon {
            break;
        }
        h.advance(250);
        h.tick();
    }
    let client = link(&mut h.p, ROOT).client.clone().unwrap();
    let peer = h.peer();
    let now_us = || peer.now_ms() * 1000;
    conn::pressure::note(0, 10_000, now_us());
    assert!(client.with(|c| c.under_pressure()));
    // Slow cadence: the next tick is 2 s away.
    client.with(|c| c.tick_due_us = Some(now_us() + 2_000_000));
    assert!(matches!(complete_now("//a:"), gd_index::Lookup::Pending), "no blocking RPC under pressure");
    h.advance(10);
    assert!(matches!(complete_now("//a:"), gd_index::Lookup::Ready(_)), "read by the next provider call");
    // A tick due within 250 ms collects the reply instead.
    client.with(|c| c.tick_due_us = Some(now_us() + 100_000));
    assert!(matches!(complete_now("//b:"), gd_index::Lookup::Pending));
    h.advance(10);
    assert!(matches!(complete_now("//b:"), gd_index::Lookup::Pending), "left to the tick");
    h.tick();
    assert!(matches!(complete_now("//b:"), gd_index::Lookup::Ready(_)));
}

/// On a quiet machine (no overshoot) nothing changes: one blocking RPC per provider call answers at once.
#[test]
fn without_pressure_a_cache_miss_is_answered_by_its_blocking_rpc() {
    let s = simulate_sync(0, true, 6);
    assert_eq!(conn::pressure::seen(), 0);
    assert_eq!(s.ready, s.providers, "{s:?}");
    assert!(s.provider_max <= 8, "{s:?}");
}

/// `cargo test -p gleisdreieck perf_ipc_pressure -- --ignored --nocapture`: the call-queue time of a simulated T2
/// sync with and without the pressure rules, for host read overshoots of 0–40 ms (gate G3-4).
#[test]
#[ignore = "perf report"]
fn perf_ipc_pressure_call_queue() {
    for overshoot in [0, 5, 10, 20, 40] {
        for on in [false, true] {
            let s = simulate_sync(overshoot, on, 120);
            println!(
                "overshoot {overshoot:>2} ms, pressure rules {}: ticks {} max {} ms, sum {} ms; providers {} max {} ms, \
                 mean {:.1} ms, ready {}/{}, late behind a tick {}",
                if on { "on " } else { "off" },
                s.ticks,
                s.tick_max,
                s.tick_sum,
                s.providers,
                s.provider_max,
                s.provider_sum as f64 / s.providers.max(1) as f64,
                s.ready,
                s.providers,
                s.late
            );
        }
    }
}

/// Storage writes and tick times of one simulated session at R1M (gate G4-5): connect, T2 streaming events while the
/// user types (60 s), the same stream with the editor quiet (30 s), project close + reopen (resumed session), then
/// idle until the tick stops. Every host storage write costs `write_ms` of real time.
struct StoreRun {
    /// Writes per phase: typing, quiet, reopen, idle.
    writes: [u64; 4],
    ticks: usize,
    /// Ticks of at least `SLOW_CALL_MS` (25 ms), and the longest (ms).
    slow: usize,
    longest_ms: u64,
}

fn simulate_store_session(write_ms: u64) -> StoreRun {
    let mut h = H::new(&[IPC]);
    h.listen();
    h.adopt();
    assert_eq!(h.mode(), Mode::Daemon);
    crate::prof::set_sim_io(write_ms, 0);
    let mut run = StoreRun { writes: [0; 4], ticks: 0, slow: 0, longest_ms: 0 };
    let timed = |h: &mut H, run: &mut StoreRun| {
        let t = std::time::Instant::now();
        h.tick();
        let ms = t.elapsed().as_millis() as u64;
        run.ticks += 1;
        run.longest_ms = run.longest_ms.max(ms);
        if ms >= crate::prof::SLOW_CALL_MS {
            run.slow += 1;
        }
    };
    let mut seq = 0;
    let mut phase = |h: &mut H, run: &mut StoreRun, i: usize, ticks: usize, typing: bool, every: usize| {
        let before = crate::prof::sim_io().writes;
        for n in 0..ticks {
            if every > 0 && n % every == 0 {
                seq += 1;
                h.peer().queue_event(
                    Some(ROOT),
                    gd_proto::Event::Status {
                        text: format!("Bazel: syncing {seq}"),
                        tooltip: String::new(),
                        phase: Default::default(),
                        busy: false,
                    },
                );
            }
            if typing {
                crate::prof::note_editor_call();
            }
            h.advance(250);
            timed(h, run);
        }
        run.writes[i] += crate::prof::sim_io().writes - before;
    };
    // T2 streams events (one page per tick) while the user types, then while the editor is quiet.
    phase(&mut h, &mut run, 0, 240, true, 1);
    phase(&mut h, &mut run, 1, 120, false, 1);
    // Close and reopen the project: the session is resumed with the stored token.
    let before = crate::prof::sim_io().writes;
    on_project_closed(&mut h.p, ROOT);
    h.adopt();
    assert_eq!(h.mode(), Mode::Daemon);
    run.writes[2] += crate::prof::sim_io().writes - before;
    phase(&mut h, &mut run, 2, 120, false, 4);
    // Idle: slow ticks until the tick stops (the instance can then be reclaimed).
    let before = crate::prof::sim_io().writes;
    for _ in 0..200 {
        if next_delay(&h.p, ROOT).is_none() {
            break;
        }
        h.advance(u64::from(TICK_SLOW_MS));
        timed(&mut h, &mut run);
    }
    assert_eq!(next_delay(&h.p, ROOT), None, "the tick stops when idle");
    run.writes[3] += crate::prof::sim_io().writes - before;
    crate::prof::set_sim_io(0, 0);
    run
}

/// `cargo test -p gleisdreieck perf_tick_storage_writes -- --ignored --nocapture`: host storage writes and slow ticks
/// of a simulated R1M session (gate G4-5) with each write costing 0 or 30 ms.
#[test]
#[ignore = "perf report"]
fn perf_tick_storage_writes() {
    for write_ms in [0, 30] {
        let r = simulate_store_session(write_ms);
        println!(
            "write {write_ms:>2} ms: storage writes typing/quiet/reopen/idle {:?} (total {}), ticks {}, ≥ 25 ms {}, \
             longest {} ms",
            r.writes,
            r.writes.iter().sum::<u64>(),
            r.ticks,
            r.slow,
            r.longest_ms
        );
    }
}

// ------------------------------------------------------------------------------------------------ 0.2.2 self-update

/// The user's report: plugin 0.2.1 against daemon 0.2.0 showed "OK engine … (incompatible gleisdreieck-daemon ?)".
/// Now: both versions, a warning, the update notification; "Update now" runs `self-update --to <plugin>` through the
/// launcher, its result is announced and the root is re-probed afterwards.
#[test]
fn build_mismatch_names_both_versions_and_updates_the_daemon() {
    let mut h = H::new(&[IPC, PROC]);
    h.listen_with(|| {
        let p = daemon_peer();
        p.on("hello", |_| {
            Script::error(
                gd_proto::ErrorCode::Version,
                "plugin build 0.2.2 does not match daemon build 0.2.0 (proto 0.x)",
            )
        });
        p
    });
    h.adopt();
    h.tick();
    assert_eq!(
        h.mode(),
        Mode::Fallback(FallbackReason::Incompatible { daemon: "0.2.0".into(), side: UpdateSide::Daemon })
    );
    let pv = super::update::PLUGIN_VERSION;
    let text =
        messages::reason_text(&FallbackReason::Incompatible { daemon: "0.2.0".into(), side: UpdateSide::Daemon });
    assert!(text.contains(&format!("plugin {pv}, daemon 0.2.0")), "{text}");
    let shown = h.notices();
    assert!(shown.iter().any(|(t, b)| t == "gleisdreieck-daemon is out of date" && b.contains("0.2.0")), "{shown:?}");
    // "Update now": the launcher runs self-update with the plugin's version only.
    h.net.script_ensure(EnsureScript::Exit {
        polls: 1,
        stdout: format!(
            "{{\"ok\":true,\"status\":\"updated\",\"from\":\"0.2.0\",\"to\":\"{pv}\",\"managed_by\":\"local\",\"message\":\"installed\"}}\n"
        ),
        status: 0,
        listen: None,
    });
    let ctx = h.ctx();
    commands::run(&mut h.p, super::update::CMD_UPDATE, &ctx, None).unwrap();
    let starts = h.net.starts();
    assert_eq!(starts.last().unwrap(), &vec!["self-update".to_string(), "--to".into(), pv.to_string()]);
    assert!(h.p.daemon_update.running());
    assert!(h.tick().is_some(), "ticks continue while the update runs");
    h.tick();
    assert!(!h.p.daemon_update.running());
    assert!(
        h.notices().iter().any(|(t, b)| t == "gleisdreieck-daemon updated" && b.contains(&format!("0.2.0 → {pv}")))
    );
    // Re-probed within the reconnect window (the daemon switches engines when idle).
    let before = h.net.connects().len();
    h.advance(super::update::RECONNECT_EVERY_MS + 1);
    h.tick();
    assert!(h.net.connects().len() > before, "re-probed after the update");
}

/// An engine older than 0.2.2 answers `self-update` with a usage error: the copyable bootstrap command.
#[test]
fn an_old_engine_gets_the_bootstrap_command() {
    let mut h = H::new(&[IPC, PROC]);
    h.net.script_ensure(EnsureScript::Exit {
        polls: 0,
        stdout: "{\"ok\":false,\"code\":\"bad_args\",\"message\":\"unknown subcommand \\\"self-update\\\"\"}\n".into(),
        status: 2,
        listen: None,
    });
    let ctx = h.ctx();
    commands::run(&mut h.p, super::update::CMD_UPDATE, &ctx, None).unwrap();
    super::update::tick(&mut h.p);
    let n = h.notices();
    assert!(
        n.iter().any(|(t, b)| t == "gleisdreieck-daemon cannot update itself yet"
            && b.contains("install.sh | sh -s -- --version")),
        "{n:?}"
    );
    commands::run(&mut h.p, super::update::CMD_COPY, &ctx, None).unwrap();
}
