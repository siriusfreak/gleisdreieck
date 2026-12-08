//! Server acceptance of WP22 (docs/DESIGN-v3-daemon.md §4, §8.2, §8.7) against an in-process server on a real Unix
//! socket: handshake and version matrix, peer-uid check, sessions/resume/outboxes/routing, long polls and pushes,
//! in-flight bound, cancellation, deadlines, `catch_unwind`, search coalescing, consent mirror and extensions, a
//! client that stops reading, global byte budgets with 32 sessions, frame fuzz.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

mod common;

use gd_daemon::server::budgets::ConnLimits;
use gd_daemon::server::client::{Client, ClientError};
use gd_daemon::server::{Control, DaemonState, Extension, HandlerTable, Limits, PeerCheck, Server, ServerOptions};
use gd_proto::frame::{self, FrameKind};
use gd_proto::methods::{self, Method};
use gd_proto::{
    ChangeScope, ClientInfo, ClientKind, ErrorCode, Event, EventsPage, EventsPoll, Grants, Hello, PROTO, Phase,
    ProtoVersion, Resume, RootOpen, RpcError, WireSettings, decode_events,
};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static N: AtomicU32 = AtomicU32::new(0);

struct TestServer {
    server: Option<Server>,
    socket: PathBuf,
    dir: PathBuf,
    ws: PathBuf,
}

impl TestServer {
    fn start(opts: ServerOptions) -> TestServer {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/gd22v{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ws/sub")).unwrap();
        std::fs::write(dir.join("ws/MODULE.bazel"), "").unwrap();
        let ws = std::fs::canonicalize(dir.join("ws")).unwrap();
        let socket = dir.join("s.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let info = gd_proto::DaemonInfo {
            version: gd_daemon::config::VERSION.into(),
            build_id: gd_daemon::config::BUILD_ID.into(),
            pid: std::process::id(),
            workspace: ws.to_string_lossy().to_string(),
            state_dir: dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let state = Arc::new(DaemonState::new(info, ws.clone(), dir.clone(), None, false));
        let server = Server::start(listener, state, opts).unwrap();
        TestServer { server: Some(server), socket, dir, ws }
    }

    fn server(&self) -> &Server {
        self.server.as_ref().unwrap()
    }

    fn raw(&self) -> Client {
        Client::connect(&self.socket).unwrap()
    }

    fn client(&self, kind: ClientKind) -> (Client, gd_proto::HelloReply) {
        let mut c = self.raw();
        let r = c.hello(kind, "test", false).unwrap();
        (c, r)
    }

    fn ws_str(&self) -> String {
        self.ws.to_string_lossy().to_string()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(s) = self.server.take() {
            s.stop();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn err_code<T: std::fmt::Debug>(r: Result<T, ClientError>) -> ErrorCode {
    match r {
        Err(ClientError::Rpc(e)) => e.code,
        other => panic!("expected an RPC error, got {other:?}"),
    }
}

fn hello(kind: ClientKind, proto: ProtoVersion, build_id: &str) -> Hello {
    Hello {
        proto,
        client: ClientInfo { kind, version: "t".into(), build_id: build_id.into(), ..Default::default() },
        ..Default::default()
    }
}

fn poll(c: &mut Client, after: u64) -> EventsPage {
    c.call::<methods::EventsPollM>(&EventsPoll { after, wait_ms: 0, max_bytes: 0 }).unwrap()
}

fn root_open(root: &str, trusted: bool) -> RootOpen {
    RootOpen { root: root.into(), trusted, grants: Grants { bazel: true, ..Default::default() }, ..Default::default() }
}

fn notify(title: &str) -> Event {
    Event::Notify { level: Default::default(), title: title.into(), body: String::new(), actions: vec![], key: None }
}

#[test]
fn handshake_basics_and_errors() {
    let t = TestServer::start(ServerOptions::default());
    // hello must be first: Version error, then the connection closes.
    let mut c = t.raw();
    assert_eq!(err_code(c.call::<methods::Ping>(&methods::NoParams {})), ErrorCode::Version);
    assert!(c.wait_closed(Duration::from_secs(2)));

    let (mut c, h) = t.client(ClientKind::Test);
    assert!(h.session >= 1);
    assert_eq!(h.resume_token.len(), 32, "128-bit token");
    assert_eq!(h.proto, PROTO);
    assert_eq!(h.limits.max_unacked, 4096);
    assert_eq!(h.limits.max_inflight, 16);
    assert_eq!(h.daemon.workspace, t.ws_str());
    assert!(c.call::<methods::Ping>(&methods::NoParams {}).unwrap().now_ms > 0);
    // Credit: every complete frame is acknowledged with the total bytes consumed.
    assert_eq!(c.last_ack, c.written);
    // Unknown method and a catalogue method nobody registered: unknown_method, never a disconnect.
    let id = c.send_named("no.such.method", &json!({}), 0, 0).unwrap();
    let f = c.wait_reply(id, Duration::from_secs(2)).unwrap();
    assert_eq!(err_code(Client::decode::<methods::Ping>(&f)), ErrorCode::UnknownMethod);
    assert_eq!(err_code(c.call::<methods::JobList>(&Default::default())), ErrorCode::UnknownMethod);
    // Defaults registered by the server.
    let st = c.call::<methods::Status>(&methods::RootRef::default()).unwrap();
    assert_eq!(st.daemon.version, gd_daemon::config::VERSION);
    assert_eq!(st.daemon.sessions, 1);
    assert_eq!(st.phase, Phase::Starting);
    let stats = c.call::<methods::IndexStatsM>(&methods::NoParams {}).unwrap();
    assert_eq!(stats.generation, 0);
    // A second hello on the same connection.
    assert_eq!(err_code(c.call::<methods::HelloM>(&hello(ClientKind::Test, PROTO, ""))), ErrorCode::BadParams);
    // Bad params.
    let id = c.send_named(methods::Cancel::NAME, &json!({"ids": "nope"}), 0, 0).unwrap();
    let f = c.wait_reply(id, Duration::from_secs(2)).unwrap();
    assert_eq!(err_code(Client::decode::<methods::Cancel>(&f)), ErrorCode::BadParams);
    // Envelope garbage closes the connection.
    let mut out = Vec::new();
    frame::encode(FrameKind::Request, 0, 99, b"{not json", &mut out).unwrap();
    c.write_raw(&out).unwrap();
    assert!(c.wait_closed(Duration::from_secs(2)));
    // Bad magic closes too.
    let (mut c, _) = t.client(ClientKind::Test);
    c.write_raw(b"XX\x01\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00").unwrap();
    assert!(c.wait_closed(Duration::from_secs(2)));
    // A response frame from a client is a protocol error.
    let (mut c, _) = t.client(ClientKind::Test);
    let mut out = Vec::new();
    frame::encode(FrameKind::Response, 0, 1, b"{}", &mut out).unwrap();
    c.write_raw(&out).unwrap();
    assert!(c.wait_closed(Duration::from_secs(2)));
}

/// §4.11: 0.x exact match (+ plugin build id); a refused hello closes the connection.
#[test]
fn version_matrix_in_hello() {
    let t = TestServer::start(ServerOptions::default());
    let cases = [
        (hello(ClientKind::Test, PROTO, ""), true),
        (hello(ClientKind::Plugin, PROTO, gd_daemon::config::BUILD_ID), true),
        (hello(ClientKind::Plugin, PROTO, ""), true),
        (hello(ClientKind::Cli, PROTO, "other-build"), true),
        (hello(ClientKind::Plugin, PROTO, "other-build"), false),
        (hello(ClientKind::Test, ProtoVersion { major: 0, minor: PROTO.minor + 1 }, ""), false),
        (hello(ClientKind::Test, ProtoVersion { major: 1, minor: 0 }, ""), false),
        (hello(ClientKind::Unknown, ProtoVersion { major: 0, minor: 0 }, ""), false),
    ];
    for (h, ok) in cases {
        let mut c = t.raw();
        let r = c.call::<methods::HelloM>(&h);
        if ok {
            assert!(r.is_ok(), "{h:?}: {r:?}");
        } else {
            assert_eq!(err_code(r), ErrorCode::Version, "{h:?}");
            assert!(c.wait_closed(Duration::from_secs(2)));
        }
    }
}

struct OtherUid;
impl PeerCheck for OtherUid {
    fn peer_uid(&self, _: &std::os::unix::net::UnixStream) -> std::io::Result<u32> {
        Ok(gd_daemon::sys::getuid() + 1)
    }
}

#[test]
fn peer_uid_mismatch_closes() {
    let t = TestServer::start(ServerOptions { peer: Arc::new(OtherUid), ..Default::default() });
    let mut c = t.raw();
    assert!(c.wait_closed(Duration::from_secs(2)), "a foreign uid must be disconnected at once");
    assert!(c.hello(ClientKind::Test, "t", false).is_err());
    assert_eq!(t.server().stats().unwrap().conns, 0);
}

#[derive(Default)]
struct Recorder {
    busy: AtomicBool,
    log: Mutex<Vec<String>>,
}

impl Extension for Recorder {
    fn busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed)
    }
    fn on_root_open(&self, s: u64, o: &RootOpen, prev: Option<&RootOpen>, st: &mut gd_proto::RootState) {
        st.src_exts = vec!["java".into()];
        self.log.lock().unwrap().push(format!("open {s} {} prev={}", o.root, prev.is_some()));
    }
    fn on_root_closed(&self, s: u64, root: &str, last: bool) {
        self.log.lock().unwrap().push(format!("close {s} {root} last={last}"));
    }
    fn on_session_detached(&self, s: u64) {
        self.log.lock().unwrap().push(format!("detached {s}"));
    }
    fn fill_status(&self, _root: Option<&str>, st: &mut gd_proto::WorkspaceStatus) {
        st.index.targets = 42;
    }
}

#[test]
fn sessions_roots_routing_resume_and_polls() {
    let rec = Arc::new(Recorder::default());
    let t = TestServer::start(ServerOptions {
        extensions: vec![rec.clone()],
        alias: Some(Arc::new(|root: &str| Ok(PathBuf::from(format!("/alias/{}", gd_proto::paths::hash12(root)))))),
        ..Default::default()
    });
    let hub = t.server().hub();
    let ws = t.ws_str();
    let sub = format!("{ws}/sub");
    let (mut a, ha) = t.client(ClientKind::Plugin);
    let (mut b, hb) = t.client(ClientKind::Plugin);
    assert_ne!(ha.session, hb.session);
    // root.open: inside the workspace only (hash collisions, §4.3).
    let st = a.call::<methods::RootOpenM>(&root_open(&ws, true)).unwrap();
    assert_eq!(st.workspace_rel, "");
    assert_eq!(st.src_exts, vec!["java".to_string()], "extensions fill the RootState");
    assert_eq!(st.status.index.targets, 42);
    assert_eq!(b.call::<methods::RootOpenM>(&root_open(&sub, false)).unwrap().workspace_rel, "sub/");
    assert_eq!(err_code(a.call::<methods::RootOpenM>(&root_open("/", true))), ErrorCode::NotFound);
    assert_eq!(err_code(a.call::<methods::RootOpenM>(&root_open("relative", true))), ErrorCode::NotFound);
    // Consent mirror.
    let roots = t.server().roots();
    assert!(roots.consent(ha.session, &ws).unwrap().may_run_bazel());
    assert!(!roots.consent(hb.session, &sub).unwrap().may_run_bazel());
    assert!(roots.background_allowed(false));
    // root.alias goes through the lifecycle hook.
    let al = a.call::<methods::RootAlias>(&methods::RootAliasParams { project_root: sub.clone() }).unwrap();
    assert!(al.alias.starts_with("/alias/"));
    assert_eq!(
        err_code(a.call::<methods::RootAlias>(&methods::RootAliasParams { project_root: "/".into() })),
        ErrorCode::NotFound
    );

    // Routing (§3.8).
    hub.workspace(Event::IndexChanged { generation: 1, scope: ChangeScope::All });
    hub.root(&ws, Event::FileNotes { unsynced: vec!["x".into()] });
    hub.session(hb.session, None, notify("only b"));
    std::thread::sleep(Duration::from_millis(50));
    let pa = decode_events(&poll(&mut a, 0));
    let pb = decode_events(&poll(&mut b, 0));
    let tags = |d: &gd_proto::DecodedEvents| d.frames.iter().map(|f| f.ev.tag()).collect::<Vec<_>>();
    assert_eq!(tags(&pa), ["IndexChanged", "FileNotes"]);
    assert_eq!(tags(&pb), ["IndexChanged", "Notify"]);
    // The reply header carries the newest seq (poll hint, D15).
    let (meta, _) = a.call_meta::<methods::Ping>(&methods::NoParams {}, Duration::from_secs(2)).unwrap();
    assert_eq!(meta.e, pa.max_seq);
    // Plugins never long-poll (F-B2).
    assert_eq!(
        err_code(a.call::<methods::EventsPollM>(&EventsPoll { after: 0, wait_ms: 10, max_bytes: 0 })),
        ErrorCode::BadParams
    );

    // Resume: a's connection dies, events keep coming, a reconnects with its token.
    let seen = pa.max_seq;
    drop(a);
    assert!(common::wait_until(Duration::from_secs(2), || t.server().stats().unwrap().detached == 1));
    hub.workspace(notify("while detached"));
    let mut a2 = t.raw();
    let mut h = hello(ClientKind::Plugin, PROTO, "");
    h.resume = Some(Resume { session: ha.session, token: ha.resume_token.clone(), after: seen });
    let r = a2.call::<methods::HelloM>(&h).unwrap();
    assert!(r.resumed);
    assert_eq!(r.session, ha.session);
    let p = decode_events(&poll(&mut a2, seen));
    assert_eq!(tags(&p), ["Notify"], "only the missed event");
    assert!(roots.consent(ha.session, &ws).is_some(), "roots survive the detach");
    // A wrong token gets a new session.
    let mut x = t.raw();
    h.resume = Some(Resume { session: ha.session, token: "00".repeat(16), after: 0 });
    let r = x.call::<methods::HelloM>(&h).unwrap();
    assert!(!r.resumed);
    assert_ne!(r.session, ha.session);
    // A stale `after` (from before a daemon restart) resets.
    let page = x.call::<methods::EventsPollM>(&EventsPoll { after: 999, wait_ms: 0, max_bytes: 0 }).unwrap();
    assert!(page.reset);

    // CLI long poll: parked, woken by an event.
    let (mut cli, _) = t.client(ClientKind::Cli);
    let id = cli.send::<methods::EventsPollM>(&EventsPoll { after: 0, wait_ms: 2000, max_bytes: 0 }).unwrap();
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_millis(100));
    hub.workspace(notify("wake"));
    let f = cli.wait_reply(id, Duration::from_secs(3)).unwrap();
    let dt = t0.elapsed();
    let (_, page) = Client::decode::<methods::EventsPollM>(&f).unwrap();
    assert_eq!(page.events.len(), 1);
    assert!(dt < Duration::from_millis(1000), "long poll not woken: {dt:?}");
    // … and answered empty at its deadline.
    let t0 = Instant::now();
    let p = cli.call_meta::<methods::EventsPollM>(
        &EventsPoll { after: page.next, wait_ms: 200, max_bytes: 0 },
        Duration::from_secs(3),
    );
    assert!(p.unwrap().1.events.is_empty());
    assert!(t0.elapsed() >= Duration::from_millis(190));

    // Push sessions get event frames.
    let mut push = t.raw();
    push.hello(ClientKind::Test, "push", true).unwrap();
    hub.workspace(notify("pushed"));
    let ev = push.next_event(Duration::from_secs(2)).unwrap();
    assert!(matches!(ev.ev, Event::Notify { ref title, .. } if title == "pushed"));

    // root.close: `last` only when no other session has the root.
    b.call::<methods::RootClose>(&methods::RootRef { root: sub.clone() }).unwrap();
    let log = rec.log.lock().unwrap().clone();
    assert!(log.iter().any(|l| l == &format!("close {} {sub} last=true", hb.session)), "{log:?}");
    assert!(log.iter().any(|l| l == &format!("detached {}", ha.session)), "{log:?}");
}

#[test]
fn workspace_level_settings_conflict_notifies_the_later_session() {
    let t = TestServer::start(ServerOptions::default());
    let ws = t.ws_str();
    let (mut a, _) = t.client(ClientKind::Plugin);
    let (mut b, _) = t.client(ClientKind::Plugin);
    let mut ro = root_open(&ws, true);
    a.call::<methods::RootOpenM>(&ro).unwrap();
    ro.settings = WireSettings { query_server: "separate".into(), ..Default::default() };
    b.call::<methods::RootOpenM>(&ro).unwrap();
    // Notified once only.
    b.call::<methods::RootUpdate>(&ro).unwrap();
    let pb = decode_events(&poll(&mut b, 0));
    assert_eq!(pb.frames.len(), 1);
    assert!(
        matches!(&pb.frames[0].ev, Event::Notify { body, .. } if body.contains("queryServer") && body.contains("keeps queryServer = main"))
    );
    assert!(decode_events(&poll(&mut a, 0)).frames.is_empty());
    let eff = t.server().state().workspace_settings().unwrap();
    assert_eq!(eff.query_server, gd_daemon::config::QueryServer::Main);
}

/// In-flight bound, cancellation, deadlines, `catch_unwind`, `TooLarge`, search coalescing.
#[test]
fn inflight_cancel_deadline_panic_and_coalescing() {
    let mut table = HandlerTable::new();
    // Blocks until cancelled or 3 s (checks the token like a scan, §4.7).
    table.register::<methods::JobList, _>(|cx, _| {
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            cx.token.check().map_err(gd_daemon::server::table::store_error)?;
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(vec![])
    });
    table.register::<methods::DiagnosticsGet, _>(|cx, _| {
        loop {
            cx.token.check().map_err(gd_daemon::server::table::store_error)?;
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    table.register::<methods::TargetInfo, _>(|_, _| -> Result<Vec<Option<gd_proto::TargetWire>>, RpcError> {
        panic!("handler bug")
    });
    table.register::<methods::ModelFiles, _>(|_, _| {
        Ok((0..2000).map(|i| gd_proto::GeneratedFile { path: format!("file-{i}.txt"), ..Default::default() }).collect())
    });
    table.register::<methods::TargetSearch, _>(|_, p| {
        std::thread::sleep(Duration::from_millis(20));
        Ok(gd_proto::Page { items: vec![], next: Some(p.query), ..Default::default() })
    });
    let limits = Limits { pool_threads: 2, ..Default::default() };
    let t = TestServer::start(ServerOptions { table, limits, ..Default::default() });
    let (mut c, _) = t.client(ClientKind::Test);

    // 16 in flight; the 17th is Busy at once.
    let ids: Vec<u64> = (0..16).map(|_| c.send::<methods::JobList>(&Default::default()).unwrap()).collect();
    let busy = c.send::<methods::JobList>(&Default::default()).unwrap();
    let f = c.wait_reply(busy, Duration::from_secs(2)).unwrap();
    let e = Client::decode::<methods::JobList>(&f).unwrap_err();
    assert!(matches!(&e, ClientError::Rpc(r) if r.code == ErrorCode::Busy && r.retry_ms.is_some()), "{e:?}");
    // Session-class requests are not counted: ping still works.
    assert!(c.call::<methods::Ping>(&methods::NoParams {}).is_ok());
    // cancel{ids}: running ones see their token, queued ones are answered without running.
    c.call::<methods::Cancel>(&methods::CancelParams { ids: ids.clone() }).unwrap();
    for id in ids {
        let f = c.wait_reply(id, Duration::from_secs(2)).unwrap();
        assert_eq!(err_code(Client::decode::<methods::JobList>(&f)), ErrorCode::Cancelled);
    }
    // Deadline `d` (ms from receipt).
    let t0 = Instant::now();
    let id = c.send_with::<methods::DiagnosticsGet>(&Default::default(), 50, 0).unwrap();
    let f = c.wait_reply(id, Duration::from_secs(2)).unwrap();
    assert_eq!(err_code(Client::decode::<methods::DiagnosticsGet>(&f)), ErrorCode::Deadline);
    assert!(t0.elapsed() < Duration::from_millis(500));
    // A panicking handler becomes Internal; the daemon keeps serving.
    let e = c.call::<methods::TargetInfo>(&Default::default()).unwrap_err();
    assert!(matches!(&e, ClientError::Rpc(r) if r.code == ErrorCode::Internal && r.msg.contains("log id")), "{e:?}");
    assert_eq!(t.server().panics(), 1);
    assert!(c.call::<methods::Ping>(&methods::NoParams {}).is_ok());
    // Non-pageable reply over MAX_REPLY (16 KiB).
    assert_eq!(err_code(c.call::<methods::ModelFiles>(&Default::default())), ErrorCode::TooLarge);

    // Search coalescing (S-19): occupy both pool threads, queue three searches; only the newest runs.
    let blockers: Vec<u64> = (0..2).map(|_| c.send::<methods::JobList>(&Default::default()).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(50));
    let s: Vec<u64> = ["a", "ab", "abc"]
        .iter()
        .map(|q| {
            c.send::<methods::TargetSearch>(&methods::SearchParams { query: q.to_string(), ..Default::default() })
                .unwrap()
        })
        .collect();
    std::thread::sleep(Duration::from_millis(50));
    c.call::<methods::Cancel>(&methods::CancelParams { ids: blockers.clone() }).unwrap();
    for id in &s[..2] {
        let f = c.wait_reply(*id, Duration::from_secs(2)).unwrap();
        assert_eq!(err_code(Client::decode::<methods::TargetSearch>(&f)), ErrorCode::Cancelled);
    }
    let f = c.wait_reply(s[2], Duration::from_secs(2)).unwrap();
    assert_eq!(Client::decode::<methods::TargetSearch>(&f).unwrap().1.next.as_deref(), Some("abc"));
    for id in blockers {
        let _ = c.wait_reply(id, Duration::from_secs(2));
    }
}

/// Editor-class requests overtake queued non-editor ones (a provider call must not wait behind a run-configuration
/// list or a search while the pool is busy, §4.7/S-18).
#[test]
fn editor_requests_overtake_queued_non_editor_requests() {
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let mut table = HandlerTable::new();
    table.register::<methods::JobList, _>(|cx, _| {
        while cx.token.check().is_ok() {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(vec![])
    });
    let o = order.clone();
    table.register::<methods::DiagnosticsGet, _>(move |_, _| {
        o.lock().unwrap().push("command");
        Ok(Default::default())
    });
    let o = order.clone();
    table.register::<methods::FileOwners, _>(move |_, _| {
        o.lock().unwrap().push("editor");
        Ok(vec![])
    });
    let limits = Limits { pool_threads: 1, ..Default::default() };
    let t = TestServer::start(ServerOptions { table, limits, ..Default::default() });
    let (mut c, _) = t.client(ClientKind::Test);
    let blocker = c.send::<methods::JobList>(&Default::default()).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let cmd = c.send::<methods::DiagnosticsGet>(&Default::default()).unwrap();
    let cmd2 = c.send::<methods::DiagnosticsGet>(&Default::default()).unwrap();
    // A long deadline: the editor class's own (tens of ms) would expire while the blocker holds the only thread.
    let ed = c.send_with::<methods::FileOwners>(&Default::default(), 5000, 0).unwrap();
    let ed2 = c.send_with::<methods::FileOwners>(&Default::default(), 5000, 0).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    c.call::<methods::Cancel>(&methods::CancelParams { ids: vec![blocker] }).unwrap();
    for id in [blocker, cmd, cmd2, ed, ed2] {
        c.wait_reply(id, Duration::from_secs(5)).unwrap();
    }
    assert_eq!(*order.lock().unwrap(), ["editor", "editor", "command", "command"]);
}

#[test]
fn shutdown_respects_busy_jobs_unless_forced() {
    let rec = Arc::new(Recorder::default());
    let t = TestServer::start(ServerOptions { extensions: vec![rec.clone()], ..Default::default() });
    let (mut c, _) = t.client(ClientKind::Cli);
    rec.busy.store(true, Ordering::Relaxed);
    let p = methods::ShutdownParams { reason: gd_proto::ShutdownReason::User, force: false };
    assert_eq!(err_code(c.call::<methods::DaemonShutdown>(&p)), ErrorCode::Busy);
    assert!(t.server().control().try_recv().is_err());
    c.call::<methods::DaemonShutdown>(&methods::ShutdownParams { force: true, ..p }).unwrap();
    assert_eq!(
        t.server().control().recv_timeout(Duration::from_secs(1)).unwrap(),
        Control::Shutdown { reason: gd_proto::ShutdownReason::User, force: true }
    );
}

/// A big-reply handler for the backpressure tests (~200 KiB per reply).
fn big_table() -> HandlerTable {
    let mut table = HandlerTable::new();
    table.register::<methods::DaemonLog, _>(|_, _| {
        Ok(gd_proto::TextPage { text: "x".repeat(200 * 1024), next: 0, eof: true })
    });
    table
}

fn send_big(c: &mut Client, n: usize) {
    for _ in 0..n {
        c.send::<methods::DaemonLog>(&methods::LogParams::default()).unwrap();
    }
}

fn ping_p99(c: &mut Client, n: usize) -> Duration {
    let mut lat: Vec<Duration> = (0..n)
        .map(|_| {
            let t0 = Instant::now();
            c.call::<methods::Ping>(&methods::NoParams {}).unwrap();
            t0.elapsed()
        })
        .collect();
    lat.sort();
    lat[(n * 99 / 100).min(n - 1)]
}

/// §4.6: a client that stops reading is disconnected (stall timeout, tx bound) without affecting others.
#[test]
fn a_client_that_stops_reading_is_disconnected_without_affecting_others() {
    let limits = Limits { stall_timeout: Duration::from_millis(800), ..Default::default() };
    let t = TestServer::start(ServerOptions { table: big_table(), limits, ..Default::default() });
    let (mut good, _) = t.client(ClientKind::Test);
    // Stall: ~3 MiB of replies (16 in flight) — more than the socket buffers, less than the 8 MiB tx bound.
    let (mut bad, _) = t.client(ClientKind::Test);
    send_big(&mut bad, 16);
    let t0 = Instant::now();
    let p99 = ping_p99(&mut good, 300);
    assert!(p99 < Duration::from_millis(50), "the stalled client slowed others: p99 {p99:?}");
    assert!(common::wait_until(Duration::from_secs(5), || t.server().stats().unwrap().conns == 1), "not disconnected");
    let dt = t0.elapsed();
    assert!(dt >= Duration::from_millis(700), "disconnected before the stall timeout: {dt:?}");
    // tx bound: a client that keeps asking without reading passes 8 MiB of queued replies.
    let limits = Limits { conn: ConnLimits { tx: 1 << 20, ..Default::default() }, ..Default::default() };
    let t = TestServer::start(ServerOptions { table: big_table(), limits, ..Default::default() });
    let (mut good, _) = t.client(ClientKind::Test);
    let (mut bad, _) = t.client(ClientKind::Test);
    send_big(&mut bad, 16);
    assert!(
        common::wait_until(Duration::from_secs(5), || t.server().stats().unwrap().conns == 1),
        "tx bound not enforced"
    );
    assert!(good.call::<methods::Ping>(&methods::NoParams {}).is_ok());
    assert!(t.server().conn_bytes().0 < 64 * 1024, "budget released: {:?}", t.server().conn_bytes());
}

/// E-27: global byte budgets hold with 32 sessions (connection rx+tx and outboxes); the largest consumer goes first
/// and a well-behaved session keeps working.
#[test]
fn global_byte_budgets_hold_with_32_sessions() {
    const GLOBAL: usize = 4 << 20;
    let limits = Limits {
        conn: ConnLimits { global: GLOBAL, ..Default::default() },
        outbox_global: 1 << 20,
        outbox_bytes: 256 << 10,
        ..Default::default()
    };
    let t = TestServer::start(ServerOptions { table: big_table(), limits, ..Default::default() });
    let (mut good, _) = t.client(ClientKind::Plugin);
    let mut bad: Vec<Client> = (0..31).map(|_| t.client(ClientKind::Plugin).0).collect();
    for c in &mut bad {
        send_big(c, 8);
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(good.call::<methods::Ping>(&methods::NoParams {}).is_ok());
    let (total, peak) = t.server().conn_bytes();
    // Reservations are compare-and-swap: the total never passes the budget.
    assert!(total <= GLOBAL, "total {total}");
    assert!(peak <= GLOBAL, "peak {peak}");
    let st = t.server().stats().unwrap();
    assert!(st.conns < 32, "nobody was disconnected: {st:?}");
    eprintln!("conn budget: peak {peak} of {GLOBAL}, {} connections left", st.conns);

    // Outboxes: 32 sessions that never poll; 3 MiB of non-coalescible events each.
    drop(bad);
    let t = TestServer::start(ServerOptions {
        limits: Limits { outbox_global: 1 << 20, outbox_bytes: 256 << 10, ..Default::default() },
        ..Default::default()
    });
    let mut sessions: Vec<Client> = (0..32).map(|_| t.client(ClientKind::Plugin).0).collect();
    let hub = t.server().hub();
    let body = "y".repeat(1000);
    for i in 0..3000 {
        hub.workspace(Event::Notify {
            level: Default::default(),
            title: format!("n{i}"),
            body: body.clone(),
            actions: vec![],
            key: None,
        });
    }
    // The dispatcher answers after the 96 000 queued pushes (seconds in a debug build on a loaded machine).
    let st = (0..12).find_map(|_| t.server().stats()).expect("dispatcher stats");
    assert!(st.outbox_bytes <= 1 << 20, "{st:?}");
    assert!(st.outbox_peak <= (1 << 20) + 2048, "{st:?}");
    assert!(st.events_dropped > 0);
    for c in &mut sessions {
        let d = decode_events(&poll(c, 0));
        assert!(d.frames.iter().any(|f| matches!(f.ev, Event::Overflow { .. })), "no Overflow event");
    }
}

/// Frame fuzz: random and mutated frames never panic the daemon (a smaller run than `perf_frame_fuzz_1m`).
#[test]
fn frame_fuzz_small() {
    fuzz(20_000);
}

/// §12.1 WP22: 1 M random frames never panic (release: `scripts/perf.sh gd-daemon`).
#[test]
#[ignore]
fn perf_frame_fuzz_1m() {
    let t0 = Instant::now();
    fuzz(1_000_000);
    eprintln!("perf_frame_fuzz_1m: 1000000 frames in {:?}", t0.elapsed());
}

/// A deterministic 64-bit generator over `gd_core::testutil::Lcg`.
struct Rng(gd_core::testutil::Lcg);
impl Rng {
    fn next(&mut self) -> u64 {
        (u64::from(self.0.next_u32()) << 32) | u64::from(self.0.next_u32())
    }
}

fn fuzz(frames: usize) {
    let t = TestServer::start(ServerOptions::default());
    let mut rng = Rng(gd_core::testutil::Lcg::new(0x5eed_2222));
    let names: Vec<&str> = gd_proto::methods::ALL.iter().map(|m| m.name).collect();
    let mut sent = 0usize;
    let mut conns = 0usize;
    while sent < frames {
        let mut c = t.raw();
        conns += 1;
        // Mostly a proper hello first so the stream reaches the dispatcher's method paths.
        if !rng.next().is_multiple_of(8) {
            let _ = c.hello(ClientKind::Test, "fuzz", rng.next().is_multiple_of(2));
        }
        let reader = {
            let mut r = Client::from_stream(c.stream().try_clone().unwrap());
            std::thread::spawn(move || while r.pump(Duration::from_millis(500)).is_ok() {})
        };
        let mut buf = Vec::new();
        loop {
            let kind = rng.next() % 1000;
            let id = rng.next();
            buf.clear();
            if kind < 970 {
                // A valid envelope: random known/unknown method, random JSON-ish params.
                let m = if kind.is_multiple_of(7) {
                    "no.such".to_string()
                } else {
                    names[(rng.next() as usize) % names.len()].to_string()
                };
                let p = match rng.next() % 6 {
                    0 => json!({}),
                    1 => json!(null),
                    2 => json!({"root": "/", "after": rng.next(), "wait_ms": 0, "ids": [1, 2]}),
                    3 => json!([1, "x", {"a": null}]),
                    4 => json!({"query": "a".repeat((rng.next() % 64) as usize), "limit": 5}),
                    _ => json!({"proto": {"major": 0, "minor": 1}, "client": {"kind": "test"}}),
                };
                let _ = gd_proto::encode_request_named(&m, id, &p, (rng.next() % 3) as u32, 0, &mut buf);
                if m == "daemon.shutdown" || m == "hello" {
                    buf.clear();
                    let _ = gd_proto::encode_request_named("ping", id, &json!({}), 0, 0, &mut buf);
                }
            } else if kind < 985 {
                // Random payload bytes behind a valid request header (invalid JSON → close).
                let len = (rng.next() % 200) as usize;
                let payload: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
                let _ = frame::encode(FrameKind::Request, (rng.next() % 4) as u8, id, &payload, &mut buf);
            } else {
                // A random header (bad magic/kind/length) and garbage.
                let len = 16 + (rng.next() % 64) as usize;
                buf.extend((0..len).map(|_| rng.next() as u8));
                if rng.next().is_multiple_of(2) {
                    buf[0] = b'G';
                    buf[1] = b'D';
                }
            }
            sent += 1;
            if c.write_raw(&buf).is_err() || kind >= 970 || sent >= frames {
                break;
            }
            // Keep the in-flight bound meaningful but do not wait for replies.
            if sent.is_multiple_of(64) {
                std::thread::sleep(Duration::from_micros(200));
            }
        }
        gd_daemon::sys::shutdown_write(c.stream());
        drop(c);
        let _ = reader.join();
    }
    // The daemon survived and still serves.
    let (mut c, _) = t.client(ClientKind::Test);
    assert!(c.call::<methods::Ping>(&methods::NoParams {}).is_ok());
    assert_eq!(t.server().panics(), 0);
    eprintln!("fuzz: {sent} frames over {conns} connections");
}

/// Ref (§1.4, WP22): request overhead (ping) p99 ≤ 0.5 ms with 16 concurrent sessions.
#[test]
#[ignore]
fn perf_ping_p99_16_sessions() {
    let t = TestServer::start(ServerOptions::default());
    let socket = t.socket.clone();
    let threads: Vec<_> = (0..16)
        .map(|_| {
            let socket = socket.clone();
            std::thread::spawn(move || {
                let mut c = Client::connect(&socket).unwrap();
                c.hello(ClientKind::Test, "perf", false).unwrap();
                for _ in 0..200 {
                    c.call::<methods::Ping>(&methods::NoParams {}).unwrap();
                }
                (0..5000)
                    .map(|_| {
                        let t0 = Instant::now();
                        c.call::<methods::Ping>(&methods::NoParams {}).unwrap();
                        t0.elapsed()
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut all: Vec<Duration> = threads.into_iter().flat_map(|h| h.join().unwrap()).collect();
    all.sort();
    let q = |p: usize| all[(all.len() * p / 100).min(all.len() - 1)];
    let (p50, p99) = (q(50), q(99));
    eprintln!("perf_ping_p99_16_sessions: n={} p50={p50:?} p99={p99:?} max={:?}", all.len(), all[all.len() - 1]);
    assert!(p99 <= Duration::from_micros(500), "p99 {p99:?} > 0.5 ms");
}

/// Connections that send `hello` at once (the plugin pipelines it with `root.open`) or close at once: no `hello` is
/// lost and no connection entry outlives its connection (the dispatcher must learn of a connection before its reader
/// can forward frames or report EOF).
#[test]
fn immediate_hello_and_immediate_close_are_not_lost() {
    let t = TestServer::start(ServerOptions::default());
    let mut hello_bytes = Vec::new();
    gd_proto::encode_request_named(
        methods::HelloM::NAME,
        1,
        &hello(ClientKind::Test, PROTO, ""),
        0,
        0,
        &mut hello_bytes,
    )
    .unwrap();
    // Load on every core widens the window between the reader thread's start and the listener's next step.
    let stop = Arc::new(AtomicBool::new(false));
    let spinners: Vec<_> = (0..std::thread::available_parallelism().map_or(4, |n| n.get()))
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut x = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                    std::hint::black_box(x);
                }
            })
        })
        .collect();
    let mut lost = 0;
    for i in 0..3000 {
        let mut c = t.raw();
        match i % 3 {
            0 => {
                c.write_raw(&hello_bytes).unwrap();
                if c.wait_reply(1, Duration::from_secs(2)).is_err() {
                    lost += 1;
                }
            }
            1 => {
                c.write_raw(&hello_bytes).unwrap();
                gd_daemon::sys::shutdown_write(c.stream());
            }
            _ => {}
        }
        drop(c);
    }
    stop.store(true, Ordering::Relaxed);
    for s in spinners {
        s.join().unwrap();
    }
    assert_eq!(lost, 0, "hello requests were dropped");
    let settled = (0..500).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        t.server().stats().is_some_and(|s| s.conns == 0 && s.attached == 0)
    });
    assert!(settled, "connection entries leaked: {:?}", t.server().stats());
}

/// §4.6, E-27: requests waiting for (or running in) the query pool keep their payload charged to the connection's rx
/// bound and the global budget until they are answered; a client that piles up large requests behind slow handlers
/// is disconnected instead of growing the daemon.
#[test]
fn queued_request_payloads_count_against_the_rx_bound() {
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let g = gate.clone();
    let mut table = HandlerTable::new();
    table.register::<methods::DaemonLog, _>(move |_, _| {
        let (m, cv) = &*g;
        let mut open = m.lock().unwrap();
        while !*open {
            open = cv.wait(open).unwrap();
        }
        Ok(gd_proto::TextPage::default())
    });
    let limits =
        Limits { conn: ConnLimits { rx: 256 << 10, ..Default::default() }, pool_threads: 2, ..Default::default() };
    let t = TestServer::start(ServerOptions { table, limits, ..Default::default() });
    let (mut good, _) = t.client(ClientKind::Test);
    let (mut bad, _) = t.client(ClientKind::Test);
    // 12 × ~40 KiB requests behind two blocked handlers: ~480 KiB pending > the 256 KiB rx bound.
    let pad = "p".repeat(40 << 10);
    for _ in 0..12 {
        if bad
            .send_named(methods::DaemonLog::NAME, &json!({"after_offset": 0, "max_bytes": 0, "pad": pad}), 0, 0)
            .is_err()
        {
            break;
        }
    }
    assert!(
        common::wait_until(Duration::from_secs(5), || t.server().stats().unwrap().conns == 1),
        "queued payloads were not charged: {:?}",
        t.server().conn_bytes()
    );
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(good.call::<methods::Ping>(&methods::NoParams {}).is_ok());
    assert!(
        common::wait_until(Duration::from_secs(5), || t.server().conn_bytes().0 < 4096),
        "budget released: {:?}",
        t.server().conn_bytes()
    );
}

/// Blocks the dispatcher thread in `root.open` for `delay` (an extension callback runs there).
struct SlowRootOpen {
    delay: Duration,
}

impl Extension for SlowRootOpen {
    fn on_root_open(&self, _: u64, _: &RootOpen, _: Option<&RootOpen>, _: &mut gd_proto::RootState) {
        std::thread::sleep(self.delay);
    }
}

/// Editor handlers that report the thread they ran on (`path`) and whether the session had opened the root named in
/// the request (`in_scope`).
fn editor_table() -> HandlerTable {
    let mut table = HandlerTable::new();
    table.register::<methods::JobList, _>(|cx, _| {
        while cx.token.check().is_ok() {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(vec![])
    });
    table.register::<methods::FileOwners, _>(|cx, p| {
        let root = p.paths.first().cloned().unwrap_or_default();
        Ok(vec![gd_proto::OwnersWire {
            path: std::thread::current().name().unwrap_or("").to_string(),
            in_scope: cx.root(&root).is_some(),
            ..Default::default()
        }])
    });
    // A handler that runs past its deadline unless it checks the token.
    table.register::<methods::FileExecutables, _>(|cx, _| {
        loop {
            cx.token.check().map_err(gd_daemon::server::table::store_error)?;
            std::thread::sleep(Duration::from_micros(200));
        }
    });
    table
}

fn owners(c: &mut Client, path: &str) -> gd_proto::OwnersWire {
    let q = methods::OwnersParams { paths: vec![path.into()], executables: false };
    c.call::<methods::FileOwners>(&q).unwrap().into_iter().next().unwrap()
}

/// §4.5, §1.4, §17.3 (gate F-2): an editor-class request with the class deadline is answered by the connection's
/// reader — not behind a blocked pool or a busy dispatcher (each thread hand-off cost up to 15 ms of wake-up latency
/// while Bazel saturated the cores during T2).
#[test]
fn editor_requests_bypass_a_busy_pool_and_dispatcher() {
    let ext: Arc<dyn Extension> = Arc::new(SlowRootOpen { delay: Duration::from_millis(1500) });
    let limits = Limits { pool_threads: 1, ..Default::default() };
    let t =
        TestServer::start(ServerOptions { table: editor_table(), limits, extensions: vec![ext], ..Default::default() });
    let (mut c, _) = t.client(ClientKind::Plugin);
    let (mut other, _) = t.client(ClientKind::Plugin);
    // The only pool thread is busy until cancelled; the dispatcher sleeps in the other session's root.open.
    let blocker = c.send::<methods::JobList>(&Default::default()).unwrap();
    let open = other.send::<methods::RootOpenM>(&root_open(&t.ws_str(), true)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let t0 = Instant::now();
    let o = owners(&mut c, "x");
    let dt = t0.elapsed();
    assert!(o.path.starts_with("gd-conn-r"), "ran on {:?}", o.path);
    assert!(dt < Duration::from_millis(500), "editor request waited for the dispatcher or the pool: {dt:?}");
    // The deadline still applies on the fast path (5 ms from receipt).
    let t0 = Instant::now();
    let e = c.call::<methods::FileExecutables>(&Default::default());
    assert_eq!(err_code(e), ErrorCode::Deadline);
    assert!(t0.elapsed() < Duration::from_millis(500));
    // Requests with a long deadline keep the pool path (the reader must not stop reading for long).
    let id = c.send_with::<methods::FileOwners>(&methods::OwnersParams::default(), 5000, 0).unwrap();
    other.wait_reply(open, Duration::from_secs(5)).unwrap();
    c.call::<methods::Cancel>(&methods::CancelParams { ids: vec![blocker] }).unwrap();
    let f = c.wait_reply(id, Duration::from_secs(5)).unwrap();
    let (_, r) = Client::decode::<methods::FileOwners>(&f).unwrap();
    assert!(r[0].path.starts_with("gd-query-"), "ran on {:?}", r[0].path);
    c.wait_reply(blocker, Duration::from_secs(5)).unwrap();
    // Both paths count in the daemon-side latency table (status).
    let st = c.call::<methods::Status>(&methods::RootRef::default()).unwrap();
    let ed = st.daemon.latency.iter().find(|l| l.class == "editor").expect("editor latency");
    assert_eq!(ed.count, 3);
    assert_eq!(ed.buckets.iter().sum::<u64>(), 3);
    assert_eq!(ed.over_5ms, 1, "{ed:?}"); // the deadline reply
    // The long one waited in the dispatcher's inbox (outside "dispatch → written").
    assert!(ed.inbox_max_us >= 1_000_000, "{ed:?}");
    assert!(st.daemon.latency.iter().any(|l| l.class == "command"), "{:?}", st.daemon.latency);
}

/// Gate round 2 (R1M T2: editor replies with 1–3 ms `write` stages): the `Ack` of a fast-path request goes out with
/// its reply on the answering thread — the writer thread is not woken for it (a woken writer writing the `Ack` alone
/// made the reply wait for the writer) — and every reply of a quiet connection is written by the reader itself.
/// Gate round 5 (G5-3, 13 of 60 runs failed under load): an inline write woke the writer every time, and a writer
/// that ran late took the `Ack` the reader had staged for the next request. Deterministic now: the writer is woken
/// only for work it has, never takes a held `Ack`, and the counters are read once the warm-up's frames (including its
/// `Ack`) have all been written.
#[test]
fn fast_path_acks_ride_with_the_reply_not_the_writer_thread() {
    let mut table = HandlerTable::new();
    // Long enough for a woken writer to take the `Ack` before the reply is ready.
    table.register::<methods::FileOwners, _>(|_, _| {
        std::thread::sleep(Duration::from_millis(1));
        Ok(vec![gd_proto::OwnersWire::default()])
    });
    let t = TestServer::start(ServerOptions { table, ..Default::default() });
    let (mut c, _) = t.client(ClientKind::Plugin);
    owners(&mut c, "warm-up");
    // The session's earlier frames (the `hello` reply and `Ack`s, possibly the warm-up's) may still be with the
    // writer: count from the point where everything sent so far is acknowledged.
    assert!(common::wait_until(Duration::from_secs(5), || {
        let _ = c.pump(Duration::from_millis(10));
        c.last_ack == c.written
    }));
    let before = t.server().stats().unwrap().reply_writes;
    for i in 0..100 {
        owners(&mut c, &format!("f{i}"));
    }
    assert!(common::wait_until(Duration::from_secs(5), || {
        let _ = c.pump(Duration::from_millis(10));
        c.last_ack == c.written
    }));
    let after = t.server().stats().unwrap().reply_writes;
    assert_eq!(after.writer_acks - before.writer_acks, 0, "{before:?} → {after:?}");
    assert_eq!(after.editor_handoff - before.editor_handoff, 0, "{before:?} → {after:?}");
    assert_eq!(after.editor_inline - before.editor_inline, 100, "{before:?} → {after:?}");
}

/// The fast path keeps the order of a connection's requests where it matters: an editor request pipelined after
/// `root.open` sees that root's consent although the dispatcher is still busy with the `root.open`.
#[test]
fn pipelined_editor_request_after_root_open_sees_the_root() {
    let ext: Arc<dyn Extension> = Arc::new(SlowRootOpen { delay: Duration::from_millis(300) });
    let t = TestServer::start(ServerOptions { table: editor_table(), extensions: vec![ext], ..Default::default() });
    let (mut c, _) = t.client(ClientKind::Plugin);
    let ws = t.ws_str();
    let open = c.send::<methods::RootOpenM>(&root_open(&ws, true)).unwrap();
    let q = methods::OwnersParams { paths: vec![ws.clone()], executables: false };
    let id = c.send::<methods::FileOwners>(&q).unwrap();
    c.wait_reply(open, Duration::from_secs(5)).unwrap();
    let f = c.wait_reply(id, Duration::from_secs(5)).unwrap();
    let (_, r) = Client::decode::<methods::FileOwners>(&f).unwrap();
    assert!(r[0].in_scope, "the editor request overtook root.open");
    // Once the dispatcher is done, editor requests take the fast path again.
    let o = owners(&mut c, &ws);
    assert!(o.in_scope && o.path.starts_with("gd-conn-r"), "{o:?}");
}

/// Replies written on the fast path stay whole frames when the socket takes only part of one (a client that is
/// slow to read): the rest goes to the writer thread before any other frame, interleaved with pool replies and acks.
#[test]
fn fast_path_replies_stay_whole_when_the_socket_is_full() {
    let mut table = HandlerTable::new();
    table.register::<methods::FileOwners, _>(|_, p| {
        let n = p.paths.first().map_or(0, |s| s.len());
        Ok(vec![gd_proto::OwnersWire { path: "o".repeat(14 * 1024 + n), ..Default::default() }])
    });
    table.register::<methods::DaemonLog, _>(|_, p| {
        Ok(gd_proto::TextPage { text: "l".repeat(60 * 1024), next: p.after_offset, eof: true })
    });
    let t = TestServer::start(ServerOptions { table, ..Default::default() });
    let (mut c, _) = t.client(ClientKind::Plugin);
    let mut ids = Vec::new();
    for i in 0..40u64 {
        let q = methods::OwnersParams { paths: vec!["p".repeat(i as usize)], executables: false };
        ids.push((i, true, c.send::<methods::FileOwners>(&q).unwrap()));
        if i % 4 == 0 {
            let q = methods::LogParams { after_offset: i, ..Default::default() };
            ids.push((i, false, c.send::<methods::DaemonLog>(&q).unwrap()));
        }
    }
    // Do not read for a while: ~1 MiB of replies against socket buffers of a few KiB.
    std::thread::sleep(Duration::from_millis(300));
    for (i, editor, id) in ids {
        let f = c.wait_reply(id, Duration::from_secs(10)).unwrap();
        if editor {
            let (_, r) = Client::decode::<methods::FileOwners>(&f).unwrap();
            assert_eq!(r[0].path.len(), 14 * 1024 + i as usize);
        } else {
            let (_, r) = Client::decode::<methods::DaemonLog>(&f).unwrap();
            assert_eq!((r.text.len(), r.next), (60 * 1024, i));
        }
    }
    assert!(common::wait_until(Duration::from_secs(5), || {
        let _ = c.pump(Duration::from_millis(10));
        c.last_ack == c.written
    }));
    assert!(
        common::wait_until(Duration::from_secs(5), || t.server().conn_bytes().0 < 4096),
        "{:?}",
        t.server().conn_bytes()
    );
}
