//! The dispatcher thread (docs/DESIGN-v3-daemon.md §4.3–§4.7, §5.2): owns the session table and every outbox,
//! answers the built-in methods (`hello`, `ping`, `root.*`, `cancel`, `daemon.shutdown`, `events.poll`), routes
//! everything else to the query pool (in-flight bound → `Busy`), routes events ([`Hub`]: workspace-level to every
//! session, root-level to the sessions that opened the root, job output to the submitting session; §3.8), enforces
//! the outbox budgets, parks CLI long polls and expires detached sessions.

use super::conn::Conn;
use super::latency::{CLASS_NAMES, Stamp, class_index};
use super::pool::{Pool, RxHold, Work, reply_error};
use super::session::{RootConsent, Session, Waiter, daemon_serves};
use super::table::HandlerTable;
use super::{Control, ServerStats, Shared};
use crate::config::{BUILD_ID, DaemonSettings, WorkspaceSettings};
use crate::security::validate;
use gd_proto::frame::Frame;
use gd_proto::methods::{self, Method, MethodInfo};
use gd_proto::{
    CallClass, ClientKind, ErrorCode, Event, EventsPoll, Hello, HelloReply, Level, PROTO, RootState, RpcError,
    WireRequest,
};
use gd_store::CancelToken;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender};
use std::time::{Duration, Instant};

/// Messages to the dispatcher.
pub(crate) enum Msg {
    Open(Arc<Conn>),
    /// A request frame, when the reader decoded it, and whether it is a session-changing built-in the reader's
    /// editor fast path waits for ([`ordered_builtin`]).
    Frame(u64, Frame, Instant, bool),
    Closed(u64),
    Emit(Route, Option<String>, Event),
    Stats(SyncSender<ServerStats>),
    Conns(SyncSender<Vec<Arc<Conn>>>),
    Stop(SyncSender<()>),
}

/// Who receives an event (§3.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Every session (workspace-level: index, status).
    All,
    /// Sessions that opened this root (diagnostics, notes, file notes).
    Root(String),
    /// One session (job output and results of the session that submitted the job).
    Session(u64),
}

/// Event emission handle (cheap to clone, usable from any thread).
#[derive(Clone)]
pub struct Hub {
    tx: Sender<Msg>,
}

impl Hub {
    pub(crate) fn new(tx: Sender<Msg>) -> Hub {
        Hub { tx }
    }

    /// Emits `ev` (for `root`, if root-level) to `route`. Returns `false` when the server is gone.
    pub fn emit(&self, route: Route, root: Option<String>, ev: Event) -> bool {
        self.tx.send(Msg::Emit(route, root, ev)).is_ok()
    }

    /// A workspace-level event for every session.
    pub fn workspace(&self, ev: Event) -> bool {
        self.emit(Route::All, None, ev)
    }

    /// A root-level event for the sessions that opened `root`.
    pub fn root(&self, root: &str, ev: Event) -> bool {
        self.emit(Route::Root(root.to_string()), Some(root.to_string()), ev)
    }

    /// An event for one session.
    pub fn session(&self, session: u64, root: Option<String>, ev: Event) -> bool {
        self.emit(Route::Session(session), root, ev)
    }
}

struct ConnEntry {
    conn: Arc<Conn>,
    session: Option<u64>,
}

pub(crate) struct Dispatcher {
    shared: Arc<Shared>,
    pool: Arc<Pool>,
    conns: HashMap<u64, ConnEntry>,
    sessions: HashMap<u64, Session>,
    next_session: u64,
    outbox_total: usize,
    outbox_peak: usize,
    dropped: u64,
    last_detach: Option<Instant>,
    /// Sessions already told that their workspace-level settings are ignored.
    notified_settings: BTreeSet<u64>,
    class_counts: [u64; 9],
    minute: Instant,
    /// The path stamps of the request being answered on this thread (replies sent while it is handled carry them).
    cur: Option<Stamp>,
}

/// Session-class methods built into the dispatcher.
fn builtin(name: &str) -> bool {
    matches!(
        name,
        "hello"
            | "ping"
            | "root.open"
            | "root.update"
            | "root.close"
            | "root.alias"
            | "cancel"
            | "daemon.shutdown"
            | "events.poll"
    )
}

/// Built-ins that change what later requests of the connection see (session, roots, consent): an editor-class
/// request after one of them waits for the dispatcher instead of taking the reader's fast path.
pub(crate) fn ordered_builtin(name: &str) -> bool {
    builtin(name) && !matches!(name, "ping" | "cancel" | "events.poll")
}

/// Constant-time string comparison (resume tokens).
fn token_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Registers the default `status`, `index.stats` and `daemon.log` handlers (packages may replace them).
pub(crate) fn register_builtins(table: &mut HandlerTable) {
    if !table.contains(methods::Status::NAME) {
        table.register::<methods::Status, _>(|cx, p| {
            let root = (!p.root.is_empty()).then(|| cx.shared.roots.known_root(&p.root));
            Ok(cx.shared.status_with_latency(root.as_deref()))
        });
    }
    if !table.contains(methods::IndexStatsM::NAME) {
        table.register::<methods::IndexStatsM, _>(|cx, _| Ok(cx.shared.status(None).index));
    }
    if !table.contains(methods::DaemonLog::NAME) {
        table.register::<methods::DaemonLog, _>(|cx, p| {
            let Some(path) = cx.state().log_file.clone() else {
                return Ok(gd_proto::TextPage { text: String::new(), next: p.after_offset, eof: true });
            };
            // JSON escaping may double the text; stay well below the reply limit.
            let limit = (cx.reply_limit as usize / 2).saturating_sub(256);
            let max = if p.max_bytes == 0 { limit } else { (p.max_bytes as usize).min(limit) };
            crate::lifecycle::log::read_page(&path, p.after_offset, max)
                .map_err(|e| RpcError::new(ErrorCode::NotFound, format!("daemon log: {e}")))
        });
    }
}

impl Dispatcher {
    pub(crate) fn start(shared: Arc<Shared>, pool: Arc<Pool>) -> std::io::Result<Sender<Msg>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let d = Dispatcher {
            shared,
            pool,
            conns: HashMap::new(),
            sessions: HashMap::new(),
            next_session: 1,
            outbox_total: 0,
            outbox_peak: 0,
            dropped: 0,
            last_detach: None,
            notified_settings: BTreeSet::new(),
            class_counts: [0; 9],
            minute: Instant::now(),
            cur: None,
        };
        std::thread::Builder::new().name("gd-dispatch".into()).spawn(move || {
            // The request path (reader → dispatcher → pool → writer) runs at one elevated QoS (S-18).
            crate::sys::set_interactive_qos();
            d.run(rx)
        })?;
        Ok(tx)
    }

    fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let wait = self.next_wake();
            match rx.recv_timeout(wait) {
                Ok(Msg::Stop(done)) => {
                    if let Some(l) = self.shared.latency.take_window() {
                        crate::lifecycle::log::line(&l);
                    }
                    for e in self.conns.values() {
                        e.conn.close("daemon stopping");
                    }
                    for s in self.sessions.values() {
                        s.shared.cancel_all();
                    }
                    let _ = done.send(());
                    return;
                }
                Ok(m) => self.handle(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.housekeeping();
        }
    }

    /// Sleep until the next waiter deadline, at most 1 s (detached-session expiry, push retries, stats).
    fn next_wake(&self) -> Duration {
        let now = Instant::now();
        let mut wait = Duration::from_secs(1);
        for s in self.sessions.values() {
            if let Some(w) = &s.waiter {
                wait = wait.min(w.deadline.saturating_duration_since(now));
            }
            if s.push && s.conn.is_some() && !s.outbox.is_empty() {
                wait = wait.min(Duration::from_millis(20));
            }
        }
        wait
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Open(c) => {
                self.conns.insert(c.id, ConnEntry { conn: c, session: None });
            }
            Msg::Frame(cid, f, read, ordered) => {
                self.on_frame(cid, f, read);
                self.cur = None;
                if ordered && let Some(e) = self.conns.get(&cid) {
                    e.conn.ordered_done();
                }
            }
            Msg::Closed(cid) => self.on_closed(cid),
            Msg::Emit(route, root, ev) => self.emit(route, root, ev),
            Msg::Stats(tx) => {
                let _ = tx.send(self.stats());
            }
            Msg::Conns(tx) => {
                let _ = tx.send(self.conns.values().map(|e| e.conn.clone()).collect());
            }
            Msg::Stop(_) => {}
        }
    }

    fn stats(&self) -> ServerStats {
        let attached = self.sessions.values().filter(|s| s.conn.is_some()).count();
        ServerStats {
            attached,
            detached: self.sessions.len() - attached,
            conns: self.conns.len(),
            since_last_detach: self.last_detach.map(|t| t.elapsed()),
            max_idle_exit_min: self.sessions.values().map(|s| s.idle_exit_min).filter(|m| *m > 0).max(),
            outbox_bytes: self.outbox_total,
            outbox_peak: self.outbox_peak,
            events_dropped: self.dropped,
            reply_writes: self.shared.latency.writes(),
        }
    }

    fn update_session_count(&self) {
        let n = self.sessions.values().filter(|s| s.conn.is_some()).count();
        self.shared.state.set_sessions(n as u32);
    }

    // -------------------------------------------------------------------------------------------- requests

    fn on_frame(&mut self, cid: u64, f: Frame, read: Instant) {
        let dispatched = Instant::now();
        let Some(entry) = self.conns.get(&cid) else { return };
        let conn = entry.conn.clone();
        let session = entry.session;
        // Released on every return below, or when the pool is done with the request.
        let rx = RxHold { conn: conn.clone(), bytes: f.wire_len() };
        if conn.is_closed() {
            return;
        }
        let id = f.header.id;
        let req = match gd_proto::decode_request(&f.payload) {
            Ok(r) => r,
            Err(e) => {
                conn.close(&format!("invalid request envelope: {e}"));
                return;
            }
        };
        let info = gd_proto::compat::method_info(req.m);
        if let Some(c) = info.and_then(|i| self.class_counts.get_mut(class_index(i.class))) {
            *c += 1;
        }
        self.cur = info.map(|i| Stamp::dispatcher(i.class, i.name, read, dispatched));
        let Some(sid) = session else {
            if req.m == methods::HelloM::NAME {
                self.on_hello(&conn, id, &req);
            } else {
                self.error(&conn, id, info, None, RpcError::new(ErrorCode::Version, "the first request must be hello"));
                conn.close_after_flush("first request was not hello");
            }
            return;
        };
        let Some(info) = info else {
            self.error(&conn, id, None, Some(sid), RpcError::new(ErrorCode::UnknownMethod, req.m));
            return;
        };
        if builtin(info.name) {
            self.on_builtin(&conn, sid, id, info, &req);
            return;
        }
        let Some(s) = self.sessions.get(&sid) else { return };
        let class = info.class;
        let deadline_ms = gd_proto::server_deadline_ms(class, req.d);
        let deadline =
            dispatched + Duration::from_millis(u64::from(if deadline_ms == 0 { 60_000 } else { deadline_ms }));
        let token = Arc::new(CancelToken::with_deadline(deadline));
        if !s.shared.begin(id, token.clone(), self.shared.limits.max_inflight) {
            let e = RpcError::new(ErrorCode::Busy, "too many requests in flight").retry(20);
            self.error(&conn, id, Some(info), Some(sid), e);
            return;
        }
        let work = Work {
            _rx: rx,
            conn,
            session: s.shared.clone(),
            id,
            method: info,
            reply_limit: gd_proto::reply_limit(info.max_reply, req.x),
            payload: f.payload,
            token,
            deadline,
            read,
            dispatched,
        };
        self.cur = None;
        self.pool.submit(work, &self.shared);
    }

    fn error(&self, conn: &Conn, id: u64, info: Option<&MethodInfo>, sid: Option<u64>, e: RpcError) {
        let meta = match sid.and_then(|s| self.sessions.get(&s)) {
            Some(s) => self.shared.meta(&s.shared),
            None => gd_proto::ReplyMeta { g: self.shared.state.generation(), ..Default::default() },
        };
        reply_error(conn, id, info.map_or(CallClass::Session, |i| i.class), meta, &e, self.cur);
    }

    fn reply<M: Method>(&self, conn: &Conn, id: u64, sid: u64, x: u32, reply: &M::Reply) {
        let meta = match self.sessions.get(&sid) {
            Some(s) => self.shared.meta(&s.shared),
            None => gd_proto::ReplyMeta::default(),
        };
        let mut out = Vec::new();
        match gd_proto::encode_reply::<M>(id, meta, x, reply, &mut out) {
            Ok(_) => {
                conn.send_reply(out, M::CLASS == CallClass::Editor, self.cur);
            }
            Err(e) => {
                let err = RpcError::new(ErrorCode::TooLarge, format!("{}: {e}", M::NAME));
                reply_error(conn, id, M::CLASS, meta, &err, self.cur);
            }
        }
    }

    fn params<M: Method>(&self, conn: &Conn, id: u64, sid: u64, req: &WireRequest<'_>) -> Option<M::Params> {
        match gd_proto::decode_params::<M>(req) {
            Ok(p) => Some(p),
            Err(e) => {
                let info = gd_proto::compat::method_info(M::NAME);
                self.error(conn, id, info, Some(sid), RpcError::new(ErrorCode::BadParams, format!("{}: {e}", M::NAME)));
                None
            }
        }
    }

    fn on_hello(&mut self, conn: &Arc<Conn>, id: u64, req: &WireRequest<'_>) {
        let info = gd_proto::compat::method_info(methods::HelloM::NAME);
        let h: Hello = match gd_proto::decode_params::<methods::HelloM>(req) {
            Ok(h) => h,
            Err(e) => {
                self.error(conn, id, info, None, RpcError::new(ErrorCode::BadParams, format!("hello: {e}")));
                conn.close_after_flush("bad hello");
                return;
            }
        };
        if !daemon_serves(h.proto, PROTO) {
            let msg = format!(
                "protocol {}.{} is not served by this daemon (protocol {}.{}, version {})",
                h.proto.major,
                h.proto.minor,
                PROTO.major,
                PROTO.minor,
                crate::config::VERSION
            );
            self.error(conn, id, info, None, RpcError::new(ErrorCode::Version, msg));
            conn.close_after_flush("protocol mismatch");
            return;
        }
        if h.client.kind == ClientKind::Plugin && !gd_proto::build_id_compatible(PROTO, &h.client.build_id, BUILD_ID) {
            let msg = format!("plugin build {} does not match daemon build {BUILD_ID} (proto 0.x)", h.client.build_id);
            self.error(conn, id, info, None, RpcError::new(ErrorCode::Version, msg));
            conn.close_after_flush("build id mismatch");
            return;
        }
        if let Some(hook) = &self.shared.on_hello {
            hook();
        }
        let resumable = h.resume.as_ref().and_then(|r| {
            let s = self.sessions.get(&r.session)?;
            token_eq(&s.token, &r.token).then_some((r.session, r.after))
        });
        let (sid, resumed) = match resumable {
            Some((sid, after)) => {
                // A session attached to another connection (a reconnect before the old EOF) moves here.
                if let Some(old) = self.sessions.get(&sid).and_then(|s| s.conn).filter(|c| *c != conn.id)
                    && let Some(e) = self.conns.get_mut(&old)
                {
                    e.session = None;
                    e.conn.set_session(None);
                    e.conn.close("session resumed on another connection");
                }
                if let Some(s) = self.sessions.get_mut(&sid) {
                    s.conn = Some(conn.id);
                    s.detached_at = None;
                    s.waiter = None;
                    let freed = s.outbox.ack(after);
                    s.acked = after;
                    self.outbox_total = self.outbox_total.saturating_sub(freed);
                }
                (sid, true)
            }
            None => {
                if self.sessions.len() >= self.shared.limits.max_sessions && !self.evict_detached() {
                    self.error(conn, id, info, None, RpcError::new(ErrorCode::Busy, "too many sessions").retry(1000));
                    conn.close_after_flush("too many sessions");
                    return;
                }
                let sid = self.next_session;
                self.next_session += 1;
                let token = crate::lifecycle::random_hex(16);
                self.sessions.insert(sid, Session::new(sid, token, h.client.clone(), h.push, h.idle_exit_min, conn.id));
                (sid, false)
            }
        };
        if let Some(s) = self.sessions.get_mut(&sid) {
            s.client = h.client;
            s.push = h.push;
            s.idle_exit_min = h.idle_exit_min;
        }
        if let Some(e) = self.conns.get_mut(&conn.id) {
            e.session = Some(sid);
        }
        conn.set_session(self.sessions.get(&sid).map(|s| s.shared.clone()));
        self.shared.roots.set_session(sid, None);
        self.update_session_count();
        let Some(s) = self.sessions.get(&sid) else { return };
        let reply = HelloReply {
            proto: PROTO,
            daemon: self.shared.state.info(),
            session: sid,
            resume_token: s.token.clone(),
            resumed,
            generation: self.shared.state.generation(),
            ev: s.outbox.last_seq(),
            limits: self.shared.limits.wire.clone(),
        };
        self.reply::<methods::HelloM>(conn, id, sid, req.x, &reply);
        self.flush_push(sid);
    }

    /// Drops the oldest detached session; `false` when none is detached.
    fn evict_detached(&mut self) -> bool {
        let victim = self.sessions.values().filter_map(|s| s.detached_at.map(|t| (t, s.id()))).min().map(|(_, id)| id);
        match victim {
            Some(id) => {
                self.end_session(id);
                true
            }
            None => false,
        }
    }

    fn on_builtin(&mut self, conn: &Arc<Conn>, sid: u64, id: u64, info: &'static MethodInfo, req: &WireRequest<'_>) {
        match info.name {
            "hello" => self.error(
                conn,
                id,
                Some(info),
                Some(sid),
                RpcError::new(ErrorCode::BadParams, "session already established"),
            ),
            "ping" => {
                self.reply::<methods::Ping>(conn, id, sid, req.x, &methods::Pong { now_ms: crate::config::now_ms() });
            }
            "root.open" | "root.update" => self.on_root_open(conn, sid, id, req, info.name == "root.update"),
            "root.close" => {
                let Some(p) = self.params::<methods::RootClose>(conn, id, sid, req) else { return };
                self.close_root(sid, &p.root);
                self.reply::<methods::RootClose>(conn, id, sid, req.x, &());
            }
            "root.alias" => {
                let Some(p) = self.params::<methods::RootAlias>(conn, id, sid, req) else { return };
                let r = validate::root_in_workspace(&p.project_root, &self.shared.state.workspace)
                    .map_err(|e| RpcError::new(ErrorCode::NotFound, e.0))
                    .and_then(|_| match &self.shared.alias {
                        Some(hook) => hook(&p.project_root).map_err(|e| RpcError::new(ErrorCode::Internal, e)),
                        None => Err(RpcError::new(ErrorCode::Internal, "aliases are not available")),
                    });
                match r {
                    Ok(path) => {
                        let reply = methods::AliasReply { alias: path.to_string_lossy().to_string() };
                        self.reply::<methods::RootAlias>(conn, id, sid, req.x, &reply);
                    }
                    Err(e) => self.error(conn, id, Some(info), Some(sid), e),
                }
            }
            "cancel" => {
                let Some(p) = self.params::<methods::Cancel>(conn, id, sid, req) else { return };
                if let Some(s) = self.sessions.get(&sid) {
                    s.shared.cancel(&p.ids);
                }
                self.reply::<methods::Cancel>(conn, id, sid, req.x, &());
            }
            "daemon.shutdown" => {
                let Some(p) = self.params::<methods::DaemonShutdown>(conn, id, sid, req) else { return };
                if !p.force && self.shared.busy() {
                    let e = RpcError::new(ErrorCode::Busy, "jobs are running; stop them or use force");
                    self.error(conn, id, Some(info), Some(sid), e);
                    return;
                }
                self.reply::<methods::DaemonShutdown>(conn, id, sid, req.x, &());
                let ctl = self.shared.ctl.lock().unwrap_or_else(|e| e.into_inner());
                let _ = ctl.send(Control::Shutdown { reason: p.reason, force: p.force });
            }
            "events.poll" => self.on_poll(conn, sid, id, req),
            _ => self.error(conn, id, Some(info), Some(sid), RpcError::new(ErrorCode::Internal, "unrouted built-in")),
        }
    }

    fn on_root_open(&mut self, conn: &Arc<Conn>, sid: u64, id: u64, req: &WireRequest<'_>, update: bool) {
        let info = gd_proto::compat::method_info(if update { "root.update" } else { "root.open" });
        let Some(ro) = self.params::<methods::RootOpenM>(conn, id, sid, req) else { return };
        let rel = match validate::root_in_workspace(&ro.root, &self.shared.state.workspace) {
            Ok(r) => r,
            Err(e) => {
                self.error(conn, id, info, Some(sid), RpcError::new(ErrorCode::NotFound, e.0));
                return;
            }
        };
        let settings = Arc::new(DaemonSettings::from(&ro.settings));
        // Workspace-level settings: daemon.toml wins, else the first session; others get one notification (E-26).
        let mine = WorkspaceSettings::from_wire(&ro.settings).with_overrides(&self.shared.overrides);
        let effective = self.shared.state.adopt_workspace_settings(mine.clone());
        let keys = effective.differing_keys(&mine);
        if !keys.is_empty() && self.notified_settings.insert(sid) {
            let body = format!(
                "Another IDE window uses different indexing settings for this workspace: {}. The daemon keeps {}.",
                keys.join(", "),
                effective.describe(&keys)
            );
            self.emit(
                Route::Session(sid),
                Some(ro.root.clone()),
                Event::Notify {
                    level: Level::Warning,
                    title: "Bazel daemon settings".into(),
                    body,
                    actions: vec![],
                    key: Some("ws-settings".into()),
                },
            );
        }
        let consent = RootConsent {
            root: ro.root.clone(),
            workspace_rel: rel.clone(),
            trusted: ro.trusted,
            grants: ro.grants.clone(),
            settings,
            written: Arc::new(ro.written.clone()),
            pv_override: ro.pv_override.clone(),
        };
        self.shared.roots.set(sid, consent);
        let previous = self.sessions.get_mut(&sid).and_then(|s| s.roots.insert(ro.root.clone(), ro.clone()));
        if update && previous.is_none() {
            crate::lifecycle::log::line(&format!(
                "session {sid}: root.update of a root it had not opened: {}",
                ro.root
            ));
        }
        let mut state = RootState {
            root: ro.root.clone(),
            workspace_rel: rel,
            status: self.shared.status(Some(&ro.root)),
            generation: self.shared.state.generation(),
            ..Default::default()
        };
        for e in &self.shared.exts {
            e.on_root_open(sid, &ro, previous.as_ref(), &mut state);
        }
        let x = req.x;
        if update {
            self.reply::<methods::RootUpdate>(conn, id, sid, x, &state);
        } else {
            self.reply::<methods::RootOpenM>(conn, id, sid, x, &state);
        }
    }

    fn close_root(&mut self, sid: u64, root: &str) {
        let had = self.sessions.get_mut(&sid).and_then(|s| s.roots.remove(root)).is_some();
        if !had {
            return;
        }
        self.shared.roots.remove(sid, root);
        let last = !self.sessions.values().any(|s| s.roots.contains_key(root));
        for e in &self.shared.exts {
            e.on_root_closed(sid, root, last);
        }
    }

    fn on_poll(&mut self, conn: &Arc<Conn>, sid: u64, id: u64, req: &WireRequest<'_>) {
        let info = gd_proto::compat::method_info(methods::EventsPollM::NAME);
        let Some(p) = self.params::<methods::EventsPollM>(conn, id, sid, req) else { return };
        let long_max = self.shared.limits.long_poll_max;
        let Some(kind) = self.sessions.get(&sid).map(|s| s.client.kind) else { return };
        if kind == ClientKind::Plugin && p.wait_ms > 0 {
            let e = RpcError::new(ErrorCode::BadParams, "events.poll: wait_ms must be 0 for plugins");
            self.error(conn, id, info, Some(sid), e);
            return;
        }
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let EventsPoll { after, wait_ms, max_bytes } = p;
        // An `after` beyond anything this session ever had: a stale client (new session or daemon restart).
        let reset = after > s.outbox.last_seq();
        let after = if reset { 0 } else { after };
        let freed = s.outbox.ack(after);
        s.acked = after;
        self.outbox_total = self.outbox_total.saturating_sub(freed);
        let limit = Self::poll_limit(max_bytes, req.x);
        let page = s.outbox.page(after, limit);
        if page.events.is_empty() && wait_ms > 0 && !reset {
            let wait = Duration::from_millis(u64::from(wait_ms)).min(long_max);
            s.waiter = Some(Waiter { conn: conn.id, id, after, max_bytes: limit, deadline: Instant::now() + wait });
            return;
        }
        let page = gd_proto::EventsPage { reset, ..page };
        self.reply::<methods::EventsPollM>(conn, id, sid, req.x, &page);
    }

    fn poll_limit(max_bytes: u32, x: u32) -> usize {
        let cap = gd_proto::reply_limit(methods::EventsPollM::MAX_REPLY, x);
        let m = if max_bytes == 0 { cap } else { max_bytes.min(cap) };
        (m as usize).saturating_sub(gd_proto::REPLY_ENVELOPE_MAX as usize)
    }

    // -------------------------------------------------------------------------------------------- events

    fn emit(&mut self, route: Route, root: Option<String>, ev: Event) {
        let targets: Vec<u64> = match &route {
            Route::All => self.sessions.keys().copied().collect(),
            Route::Root(r) => self.sessions.values().filter(|s| s.roots.contains_key(r)).map(Session::id).collect(),
            Route::Session(s) => self.sessions.contains_key(s).then_some(*s).into_iter().collect(),
        };
        for sid in targets {
            let Some(s) = self.sessions.get_mut(&sid) else { continue };
            let pushed = s.outbox.push(root.clone(), ev.clone());
            self.outbox_total = (self.outbox_total as isize + pushed.delta).max(0) as usize;
            s.shared.set_last_seq(s.outbox.last_seq());
            let (limit_b, limit_n) = (self.shared.limits.outbox_bytes, self.shared.limits.outbox_events);
            if s.outbox.bytes() > limit_b || s.outbox.len() > limit_n {
                let before = s.outbox.bytes();
                let (_, dropped) = s.outbox.shed(limit_b, limit_n);
                self.outbox_total = (self.outbox_total + s.outbox.bytes()).saturating_sub(before);
                self.dropped += dropped;
                s.shared.set_last_seq(s.outbox.last_seq());
            }
            self.wake_waiter(sid);
            self.flush_push(sid);
        }
        self.enforce_global_outbox();
        self.outbox_peak = self.outbox_peak.max(self.outbox_total);
    }

    /// Global outbox budget (E-27): shed the largest outbox until the total fits.
    fn enforce_global_outbox(&mut self) {
        let budget = self.shared.limits.outbox_global;
        let mut guard = 0;
        while self.outbox_total > budget && guard < 64 {
            guard += 1;
            let Some(sid) = self.sessions.values().max_by_key(|s| s.outbox.bytes()).map(Session::id) else { break };
            let Some(s) = self.sessions.get_mut(&sid) else { break };
            let before = s.outbox.bytes();
            let excess = self.outbox_total - budget;
            let target = before.saturating_sub(excess).min(before / 2);
            let (_, dropped) = s.outbox.shed(target, usize::MAX);
            self.outbox_total = (self.outbox_total + s.outbox.bytes()).saturating_sub(before);
            self.dropped += dropped;
            s.shared.set_last_seq(s.outbox.last_seq());
            if dropped == 0 {
                break;
            }
        }
    }

    /// Answers a parked long poll when events arrived.
    fn wake_waiter(&mut self, sid: u64) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let Some(w) = &s.waiter else { return };
        if s.outbox.page(w.after, w.max_bytes).events.is_empty() {
            return;
        }
        if let Some(w) = s.waiter.take() {
            self.answer_waiter(sid, w);
        }
    }

    fn answer_waiter(&mut self, sid: u64, w: Waiter) {
        let Some(s) = self.sessions.get(&sid) else { return };
        let page = s.outbox.page(w.after, w.max_bytes);
        if let Some(c) = self.conns.get(&w.conn).map(|e| e.conn.clone()) {
            // A parked long poll is not the request being handled now (and its wait is not latency).
            let cur = self.cur.take();
            self.reply::<methods::EventsPollM>(&c, w.id, sid, 0, &page);
            self.cur = cur;
        }
    }

    /// Push sessions (CLI/tests): events go out as event frames while the connection keeps up.
    fn flush_push(&mut self, sid: u64) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        if !s.push || s.outbox.is_empty() {
            return;
        }
        let Some(conn) = s.conn.and_then(|c| self.conns.get(&c)).map(|e| e.conn.clone()) else { return };
        while !s.outbox.is_empty() && conn.tx_bytes() < (1 << 20) {
            let page = s.outbox.page(s.acked, 256 << 10);
            for raw in &page.events {
                let mut out = Vec::new();
                if let Ok(f) = serde_json::from_str::<gd_proto::EventFrame>(raw.get())
                    && gd_proto::encode_event(&f, &mut out).is_ok()
                {
                    conn.send(out, false);
                }
            }
            s.acked = page.next;
            let freed = s.outbox.ack(page.next);
            self.outbox_total = self.outbox_total.saturating_sub(freed);
            if page.events.is_empty() {
                break;
            }
        }
    }

    // -------------------------------------------------------------------------------------------- lifecycle

    fn on_closed(&mut self, cid: u64) {
        let Some(e) = self.conns.remove(&cid) else { return };
        let Some(sid) = e.session else { return };
        let now = Instant::now();
        if let Some(s) = self.sessions.get_mut(&sid)
            && s.conn == Some(cid)
        {
            s.conn = None;
            s.detached_at = Some(now);
            s.waiter = None;
            s.shared.cancel_all();
            self.shared.roots.set_session(sid, Some(now));
            self.last_detach = Some(now);
            for x in &self.shared.exts {
                x.on_session_detached(sid);
            }
        }
        self.update_session_count();
    }

    fn end_session(&mut self, sid: u64) {
        let Some(s) = self.sessions.remove(&sid) else { return };
        self.outbox_total = self.outbox_total.saturating_sub(s.outbox.bytes());
        self.shared.roots.drop_session(sid);
        self.shared.cursors.drop_session(sid);
        self.notified_settings.remove(&sid);
        for root in s.roots.keys() {
            let last = !self.sessions.values().any(|o| o.roots.contains_key(root));
            for e in &self.shared.exts {
                e.on_root_closed(sid, root, last);
            }
        }
        self.update_session_count();
    }

    fn housekeeping(&mut self) {
        let now = Instant::now();
        // Long-poll deadlines.
        let due: Vec<u64> = self
            .sessions
            .values()
            .filter(|s| s.waiter.as_ref().is_some_and(|w| w.deadline <= now))
            .map(Session::id)
            .collect();
        for sid in due {
            if let Some(w) = self.sessions.get_mut(&sid).and_then(|s| s.waiter.take()) {
                self.answer_waiter(sid, w);
            }
        }
        // Detached sessions expire.
        let ttl = self.shared.limits.detached_ttl;
        let expired: Vec<u64> = self
            .sessions
            .values()
            .filter(|s| s.detached_at.is_some_and(|t| now.duration_since(t) >= ttl))
            .map(Session::id)
            .collect();
        for sid in expired {
            self.end_session(sid);
        }
        let push: Vec<u64> =
            self.sessions.values().filter(|s| s.push && !s.outbox.is_empty()).map(Session::id).collect();
        for sid in push {
            self.flush_push(sid);
        }
        if now.duration_since(self.minute) >= Duration::from_secs(60) {
            self.minute = now;
            let fast = self.shared.latency.take_arrivals();
            for (c, f) in self.class_counts.iter_mut().zip(fast) {
                *c += f;
            }
            let counts: Vec<String> = CLASS_NAMES
                .iter()
                .zip(self.class_counts)
                .filter(|(_, n)| *n > 0)
                .map(|(c, n)| format!("{c}={n}"))
                .collect();
            if !counts.is_empty() {
                crate::lifecycle::log::line(&format!("requests/min: {}", counts.join(" ")));
            }
            if let Some(l) = self.shared.latency.take_window() {
                crate::lifecycle::log::line(&l);
            }
            self.class_counts = [0; 9];
            self.shared.cursors.sweep();
        }
    }
}
