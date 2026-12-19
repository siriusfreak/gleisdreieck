//! `Client` (docs/DESIGN-v3-daemon.md §6.2): the typed RPC layer over one [`DaemonConn`] — `send::<M>` (fire and
//! forget with a pending id), `call::<M>` (send + bounded wait), `collect` (reads and sorts frames by header id
//! without decoding JSON, except editor-class cache fills), the pending map, the reply stash, the newest `g`/`ag`/`e`
//! and the "slow vs dead" bookkeeping of §6.0 rule 5 (overdue streak + confirming `ping`).
//!
//! The client is one per workspace daemon (≤ 4 per instance, §3.8). It is a cheap handle (`Rc<RefCell<Core>>`): the
//! plugin state keeps it in `Gleisdreieck::daemons`, and the roots it serves are routed to it (`super::route_for`)
//! so editor worlds can reach it without the plugin state.

use super::cache::{Caches, FillKey};
use super::conn::{DaemonConn, Dead, IpcBudget, ReadOutcome};
use gd_proto::frame::{FLAG_EDITOR, Frame, FrameKind, STASH_MAX};
use gd_proto::methods::{self, Method};
use gd_proto::{CallClass, ErrorCode, HelloReply, ProtoError, ReplyMeta, RpcError};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// Most requests pending per connection (§6.7).
pub const MAX_PENDING: usize = 256;
/// Most editor-class requests in flight (the daemon answers `Busy` past `max_inflight` = 16).
pub const MAX_EDITOR_INFLIGHT: usize = 8;
/// Overdue grace beyond a request's deadline `d` (§6.0 rule 5).
pub const OVERDUE_GRACE_MS: u64 = 50;
/// Overdue replies in a row that trigger the confirming `ping`.
pub const OVERDUE_STREAK: u32 = 3;
/// The confirming `ping` must be answered within this time.
pub const PING_TIMEOUT_MS: u64 = 1000;
/// A ticking client polls events at least this often (µs).
pub const POLL_EVERY_US: u64 = 1_000_000;
/// A tick this late (µs) is presumed lost for [`Core::provider_may_read`].
pub const TICK_LATE_US: u64 = 100_000;
/// An abandoned request keeps its slot at least this long (ms) after it was sent, or 4× its deadline.
pub const ABANDONED_SLOT_MS: u64 = 10_000;
/// Deadline assumed for overdue checks of requests sent with `d = 0` (no server deadline).
pub const DEFAULT_OVERDUE_MS: u64 = 1000;

/// Why a call did not produce a reply.
#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    /// No reply within the caller's budget (the reply is skipped by id when it arrives).
    Timeout,
    /// An editor request did not fit the flow-control credit (§4.6): answer *unknown*.
    NoCredit,
    /// No live connection.
    Disconnected,
    /// Too many pending requests or the send queue is full.
    Full,
    /// The daemon answered with an error.
    Rpc(RpcError),
    /// The reply did not decode.
    Decode(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Timeout => f.write_str("the daemon did not answer in time"),
            CallError::NoCredit => f.write_str("the daemon connection is busy"),
            CallError::Disconnected => f.write_str("not connected to gleisdreieck-daemon"),
            CallError::Full => f.write_str("gleisdreieck-daemon is busy (too many requests in flight)"),
            CallError::Rpc(e) => {
                write!(f, "{}", if e.msg.is_empty() { format!("{:?}", e.code) } else { e.msg.clone() })
            }
            CallError::Decode(e) => write!(f, "bad daemon reply: {e}"),
        }
    }
}

impl From<ProtoError> for CallError {
    fn from(e: ProtoError) -> Self {
        match e {
            ProtoError::Rpc(r) => CallError::Rpc(r),
            other => CallError::Decode(other.to_string()),
        }
    }
}

/// What a pending request's reply is for.
#[derive(Debug, Clone, PartialEq)]
pub enum Purpose {
    /// A caller waits for it ([`Core::call`]); claimed with [`Core::take`].
    Wait,
    /// Nobody waits any more (timed out): skipped by id without decoding.
    Discard,
    /// `hello` (the session handshake).
    Hello,
    /// `root.open` / `root.update` of a root.
    RootOpen(String),
    /// `events.poll`.
    Poll,
    /// The confirming `ping` of §6.0 rule 5.
    Ping,
    /// An editor cache fill (decoded as soon as it arrives, also in provider calls).
    Fill(FillKey),
    /// Anything else a tick handles (`Other(root, tag)`): job submissions, status, prefetches.
    Other(String, &'static str),
}

#[derive(Debug)]
struct Pending {
    method: &'static str,
    purpose: Purpose,
    editor: bool,
    /// When the request was completely written (or queued, until it is); overdue counts from here.
    sent_us: u64,
    /// Stream offset at the end of the request's frame.
    end: u64,
    d_ms: u64,
    overdue: bool,
}

/// A decoded reply a tick has to act on ([`Core::completed`]).
#[derive(Debug)]
pub struct Completed {
    /// Request id.
    pub id: u64,
    /// Method name.
    pub method: &'static str,
    /// What it was for.
    pub purpose: Purpose,
    /// The raw response payload (decode with [`decode_payload`]).
    pub payload: Vec<u8>,
}

/// Decodes the typed reply of `M` from a response payload.
pub fn decode_payload<M: Method>(payload: &[u8]) -> Result<(ReplyMeta, M::Reply), CallError> {
    let (meta, r) = gd_proto::decode_reply_payload::<M>(payload).map_err(|e| CallError::Decode(e.to_string()))?;
    r.map(|v| (meta, v)).map_err(CallError::from)
}

/// The state behind a [`Client`] handle.
#[derive(Default)]
pub struct Core {
    /// The connection (`None` before connecting and after it died).
    pub conn: Option<DaemonConn>,
    pending: BTreeMap<u64, Pending>,
    /// Responses read but not consumed yet, by id (never JSON-decoded while stashed).
    ready: BTreeMap<u64, (Purpose, &'static str, Frame)>,
    ready_bytes: usize,
    /// Newest `g`/`ag`/`e` seen in any reply.
    pub meta: ReplyMeta,
    /// Events acknowledged (`events.poll{after}`).
    pub last_seen: u64,
    /// The handshake reply of the current connection.
    pub hello: Option<HelloReply>,
    /// Editor caches (§6.4).
    pub caches: Caches,
    overdue_streak: u32,
    /// The confirming ping: (id, sent µs).
    ping: Option<(u64, u64)>,
    /// The client key (`w12` of the daemon's workspace; empty while probing).
    pub key: String,
    /// Statistics for tests and the status tooltip.
    pub stats: ClientStats,
    /// The newest `target.search` id (cancelled when the next search starts, S-19).
    pub last_search: Option<u64>,
    /// When the last `events.poll` was sent (connection clock, µs).
    pub last_poll_us: u64,
    /// When the next tick of a root of this client is due (connection clock, µs), as its newest tick asked for.
    pub tick_due_us: Option<u64>,
}

/// Counters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientStats {
    /// Requests sent (written or queued).
    pub sent: u64,
    /// Editor requests refused for lack of credit.
    pub no_credit: u64,
    /// Replies skipped by id (timed out / unknown id).
    pub skipped: u64,
    /// Overdue replies counted.
    pub overdue: u64,
    /// Abandoned requests whose slot was freed before their reply ([`Core::evict_abandoned`]).
    pub evicted: u64,
    /// Confirming pings sent.
    pub pings: u64,
    /// Cache fills applied.
    pub fills: u64,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core")
            .field("key", &self.key)
            .field("conn", &self.conn)
            .field("pending", &self.pending.len())
            .field("ready", &self.ready.len())
            .field("meta", &self.meta)
            .finish()
    }
}

impl Core {
    /// A client over a fresh connection.
    pub fn with_conn(conn: DaemonConn) -> Self {
        Core { conn: Some(conn), ..Default::default() }
    }

    /// A live connection exists.
    pub fn connected(&self) -> bool {
        self.conn.as_ref().is_some_and(|c| c.dead().is_none())
    }

    /// The handshake is done on a live connection.
    pub fn ready(&self) -> bool {
        self.connected() && self.hello.is_some()
    }

    /// Why the connection died (`None` while alive or never connected).
    pub fn dead(&self) -> Option<Dead> {
        self.conn.as_ref().and_then(|c| c.dead().cloned())
    }

    /// Pending requests.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Whether anything is pending or stashed (the tick re-arms at 250 ms, §6.5).
    pub fn has_outstanding(&self) -> bool {
        !self.pending.is_empty()
            || !self.ready.is_empty()
            || self.conn.as_ref().is_some_and(|c| c.queued() > 0 || c.credit() == 0)
    }

    /// Whether the daemon may still send something on this connection: a reply to a pending request, or an `Ack` for
    /// written bytes. The plugin never asks for pushed events (§4.1), so without either a read can only return empty
    /// (or EOF, which the next request or health ping detects).
    pub fn expects_bytes(&self) -> bool {
        !self.pending.is_empty() || self.conn.as_ref().is_some_and(|c| c.unacked() > 0)
    }

    /// Whether host IPC is under pressure ([`super::conn::pressure`]): editor calls make no blocking RPC, ticks do
    /// not wait for bytes.
    pub fn under_pressure(&self) -> bool {
        self.conn.as_ref().is_some_and(DaemonConn::under_pressure)
    }

    /// Whether a provider call should read what has arrived before answering from the caches. Under IPC pressure
    /// with a tick due within [`super::TICK_FAST_MS`], no: a read with timeout 0 alone took up to 46 ms there (gate
    /// G3-4), and that tick collects the replies (fills included). With the tick further away (slow cadence, stopped,
    /// or overdue) the provider reads, else its fills would wait seconds for a tick.
    pub fn provider_may_read(&self) -> bool {
        let Some(conn) = self.conn.as_ref() else { return true };
        let now = conn.now_us();
        let tick_soon = self
            .tick_due_us
            .is_some_and(|due| due + TICK_LATE_US >= now && due <= now + u64::from(super::TICK_FAST_MS) * 1000);
        !(tick_soon && conn.under_pressure())
    }

    /// Bytes of stashed replies.
    pub fn stashed_bytes(&self) -> usize {
        self.ready_bytes
    }

    /// Whether the tick should poll events: a reply announced newer events, or the last poll is ≥ 1 s old (a
    /// connection without other traffic learns about new events only from poll replies).
    pub fn should_poll(&self) -> bool {
        let Some(conn) = self.conn.as_ref() else { return false };
        self.ready()
            && self.pending_of(methods::EventsPollM::NAME) == 0
            && (self.meta.e > self.last_seen || conn.now_us().saturating_sub(self.last_poll_us) >= POLL_EVERY_US)
    }

    /// Whether a fill for `key` is pending, or its reply waits in the stash for the tick.
    pub fn pending_fill(&self, key: &FillKey) -> bool {
        self.pending.values().any(|p| matches!(&p.purpose, Purpose::Fill(k) if k == key))
            || self.ready.values().any(|(p, _, _)| matches!(p, Purpose::Fill(k) if k == key))
    }

    /// Age of the oldest request on the wire (ms; 0 without one).
    pub fn oldest_pending_ms(&self) -> u64 {
        let Some(conn) = self.conn.as_ref() else { return 0 };
        let now = conn.now_us();
        let written = conn.written();
        self.pending
            .values()
            .filter(|p| written >= p.end)
            .map(|p| now.saturating_sub(p.sent_us) / 1000)
            .max()
            .unwrap_or(0)
    }

    /// Pending requests of `method`.
    pub fn pending_of(&self, method: &str) -> usize {
        self.pending.values().filter(|p| p.method == method).count()
    }

    /// Sends request `M` for `purpose` (fire and forget). Editor-class requests are written at once only if they fit
    /// the credit (else [`CallError::NoCredit`]); others are queued and written as credit permits.
    pub fn send<M: Method>(
        &mut self,
        params: &M::Params,
        purpose: Purpose,
        budget: &mut IpcBudget,
    ) -> Result<u64, CallError> {
        let editor = M::CLASS == CallClass::Editor;
        self.evict_abandoned();
        if self.pending.len() >= MAX_PENDING
            || (editor && self.pending.values().filter(|p| p.editor).count() >= MAX_EDITOR_INFLIGHT)
        {
            return Err(CallError::Full);
        }
        let Some(conn) = self.conn.as_mut().filter(|c| c.dead().is_none()) else {
            return Err(CallError::Disconnected);
        };
        let class = M::CLASS.budget();
        let x = class.max_reply.min(M::MAX_REPLY);
        let id = conn.next_id();
        let mut frame = Vec::new();
        gd_proto::encode_request::<M>(id, params, class.server_deadline_ms, x, &mut frame)
            .map_err(|e| CallError::Decode(e.to_string()))?;
        let ok = if editor {
            conn.send_now(frame, budget)
        } else {
            let queued = conn.enqueue(frame);
            conn.flush(budget);
            queued
        };
        if !ok {
            if conn.dead().is_some() {
                return Err(CallError::Disconnected);
            }
            if editor {
                self.stats.no_credit += 1;
                return Err(CallError::NoCredit);
            }
            return Err(CallError::Full);
        }
        let sent_us = conn.now_us();
        let end = conn.stream_end();
        self.stats.sent += 1;
        let d_ms = match class.server_deadline_ms {
            0 => DEFAULT_OVERDUE_MS,
            d => u64::from(d),
        };
        if matches!(purpose, Purpose::Poll) {
            self.last_poll_us = sent_us;
        }
        self.pending.insert(id, Pending { method: M::NAME, purpose, editor, sent_us, end, d_ms, overdue: false });
        Ok(id)
    }

    /// 0.2.1: requests nobody waits for (abandoned after their caller's budget) whose reply is far overdue no longer
    /// hold a slot of [`MAX_PENDING`] / [`MAX_EDITOR_INFLIGHT`]. On the user's large repository, editor lookups
    /// abandoned while the daemon's handlers waited for a long Bazel command piled up until every new request failed
    /// with "too many requests to the daemon". A late reply is skipped by id (`on_response`).
    pub fn evict_abandoned(&mut self) {
        let Some(conn) = self.conn.as_ref() else { return };
        let now = conn.now_us();
        let before = self.pending.len();
        self.pending.retain(|_, p| {
            !(matches!(p.purpose, Purpose::Discard)
                && now.saturating_sub(p.sent_us) > p.d_ms.saturating_mul(4).max(ABANDONED_SLOT_MS) * 1000)
        });
        self.stats.evicted += (before - self.pending.len()) as u64;
    }

    /// Sends `M` and waits up to the budget for its reply. A full queue is drained (replies read, abandoned requests
    /// evicted) and the request sent once more before [`CallError::Full`] reaches the caller.
    pub fn call<M: Method>(&mut self, params: &M::Params, budget: &mut IpcBudget) -> Result<M::Reply, CallError> {
        let id = match self.send::<M>(params, Purpose::Wait, budget) {
            Err(CallError::Full | CallError::NoCredit) => {
                self.collect(budget, None);
                self.evict_abandoned();
                self.send::<M>(params, Purpose::Wait, budget)?
            }
            r => r?,
        };
        self.collect(budget, Some(id));
        match self.take::<M>(id) {
            Some(r) => r,
            None => {
                self.abandon(id);
                Err(if self.connected() { CallError::Timeout } else { CallError::Disconnected })
            }
        }
    }

    /// Nobody waits for `id` any more: its reply is skipped by id.
    pub fn abandon(&mut self, id: u64) {
        if let Some(p) = self.pending.get_mut(&id) {
            p.purpose = Purpose::Discard;
        }
        if let Some((_, _, f)) = self.ready.remove(&id) {
            self.ready_bytes = self.ready_bytes.saturating_sub(f.payload.len());
        }
    }

    /// The decoded reply of `id` if it arrived.
    pub fn take<M: Method>(&mut self, id: u64) -> Option<Result<M::Reply, CallError>> {
        let (_, _, f) = self.ready.remove(&id)?;
        self.ready_bytes = self.ready_bytes.saturating_sub(f.payload.len());
        Some(decode_payload::<M>(&f.payload).map(|(meta, r)| {
            self.note_meta(meta);
            r
        }))
    }

    fn note_meta(&mut self, m: ReplyMeta) {
        self.meta.g = self.meta.g.max(m.g);
        self.meta.ag = self.meta.ag.max(m.ag);
        self.meta.e = self.meta.e.max(m.e);
    }

    /// Reads and sorts frames within `budget`: until `want` has arrived (waiting up to the budget), or — without
    /// `want` — until nothing more is available right now (reads with timeout 0). Editor cache fills are applied as
    /// they arrive; everything else is stashed by id (≤ [`STASH_MAX`] bytes; beyond that nothing more is read).
    /// Returns whether `want` arrived.
    pub fn collect(&mut self, budget: &mut IpcBudget, want: Option<u64>) -> bool {
        self.collect_with(budget, want, 0)
    }

    /// [`Core::collect`] that waits up to `wait_ms` (within the budget) for more bytes even without `want` (ticks
    /// give a just-sent `events.poll` "reads of 0–2 ms").
    pub fn collect_with(&mut self, budget: &mut IpcBudget, want: Option<u64>, wait_ms: u32) -> bool {
        if want.is_none() && wait_ms == 0 && !self.expects_bytes() {
            // Nothing can arrive (no request pending, every written byte acked): skip the host `read`. Even with
            // timeout 0 it is not free — the host waits on a timer for it, ≈ 3–14 ms seen on the real nightly while
            // Bazel loads the machine — and editor calls start with this collect (gate items 2/9).
            self.drain_decoder();
            return false;
        }
        let mut empties = 0u32;
        let mut got = false;
        loop {
            self.drain_decoder();
            if let Some(id) = want
                && !self.pending.contains_key(&id)
            {
                return true;
            }
            if self.ready_bytes >= STASH_MAX {
                return false;
            }
            let Some(conn) = self.conn.as_mut() else { return false };
            let timeout = match want {
                Some(_) => budget.left_ms(),
                None if empties == 0 && !(got && super::conn::pressure::rules()) => wait_ms.min(budget.left_ms()),
                None => 0,
            };
            match conn.read_bounded(budget, timeout) {
                // Without `want`, the wait is for the first bytes only; the rest is read as far as it has arrived, and
                // not at all once nothing more can arrive (each read costs a host wake-up, gate G3-4).
                ReadOutcome::Data(_) => {
                    got = true;
                    if want.is_none() && super::conn::pressure::rules() {
                        self.drain_decoder();
                        if !self.expects_bytes() {
                            break;
                        }
                    }
                }
                ReadOutcome::Empty => {
                    empties += 1;
                    if want.is_none() || timeout == 0 || empties >= 2 {
                        break;
                    }
                }
                ReadOutcome::Cancelled | ReadOutcome::Dead => break,
            }
        }
        self.drain_decoder();
        want.is_some_and(|id| !self.pending.contains_key(&id))
    }

    fn drain_decoder(&mut self) {
        loop {
            let Some(conn) = self.conn.as_mut() else { return };
            let Some(f) = conn.next_frame() else { return };
            if f.header.kind != FrameKind::Response {
                continue; // pushed events: the plugin never asks for push (§4.1)
            }
            self.on_response(f);
        }
    }

    fn on_response(&mut self, f: Frame) {
        let id = f.header.id;
        let Some(p) = self.pending.remove(&id) else {
            self.stats.skipped += 1;
            return;
        };
        if !p.overdue {
            self.overdue_streak = 0;
        }
        match p.purpose {
            Purpose::Discard => self.stats.skipped += 1,
            Purpose::Ping => {
                self.ping = None;
                self.overdue_streak = 0;
                if let Ok((meta, _)) = decode_payload::<methods::Ping>(&f.payload) {
                    self.note_meta(meta);
                }
            }
            Purpose::Fill(key) if f.header.flags & FLAG_EDITOR != 0 || p.editor => {
                if let Some(meta) = self.caches.fill(&key, &f.payload) {
                    self.note_meta(meta);
                    self.stats.fills += 1;
                }
            }
            purpose => {
                self.ready_bytes += f.payload.len();
                self.ready.insert(id, (purpose, p.method, f));
            }
        }
    }

    /// Takes every stashed reply a tick acts on (`Wait` replies stay for their caller), oldest first.
    pub fn completed(&mut self) -> Vec<Completed> {
        let ids: Vec<u64> =
            self.ready.iter().filter(|(_, (p, _, _))| !matches!(p, Purpose::Wait)).map(|(id, _)| *id).collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some((purpose, method, f)) = self.ready.remove(&id) {
                self.ready_bytes = self.ready_bytes.saturating_sub(f.payload.len());
                if let Ok(resp) = gd_proto::decode_response(&f.payload) {
                    self.note_meta(ReplyMeta::of(&resp));
                }
                out.push(Completed { id, method, purpose, payload: f.payload });
            }
        }
        out
    }

    /// §6.0 rule 5 from ticks: counts overdue requests, sends the confirming `ping` after [`OVERDUE_STREAK`] overdue
    /// replies in a row or a presumed EOF, and kills the connection when that `ping` stays unanswered for
    /// [`PING_TIMEOUT_MS`]. Returns whether the connection is (still) alive.
    pub fn check_health(&mut self, budget: &mut IpcBudget) -> bool {
        let Some(conn) = self.conn.as_ref() else { return false };
        if conn.dead().is_some() {
            return false;
        }
        let now = conn.now_us();
        let suspect = conn.suspect_eof();
        let written = conn.written();
        for (id, p) in self.pending.iter_mut() {
            // A request still in the send queue is not late: its clock starts when it is on the wire. Except the
            // confirming ping of a presumed EOF: a daemon that died with the credit exhausted never acks again, so
            // that ping can never be written and its timeout must run from when it was queued (E-7).
            if written < p.end {
                p.sent_us = now;
                if let Some((pid, sent)) = self.ping.as_mut()
                    && pid == id
                    && !suspect
                {
                    *sent = now;
                }
                continue;
            }
            if !p.overdue && now.saturating_sub(p.sent_us) > (p.d_ms + OVERDUE_GRACE_MS) * 1000 {
                p.overdue = true;
                if !matches!(p.purpose, Purpose::Ping) {
                    self.overdue_streak += 1;
                    self.stats.overdue += 1;
                }
            }
        }
        if let Some((_, sent)) = self.ping {
            if now.saturating_sub(sent) > PING_TIMEOUT_MS * 1000 {
                let why = if suspect { Dead::Eof } else { Dead::Unresponsive };
                if let Some(c) = self.conn.as_mut() {
                    c.kill(why);
                }
                return false;
            }
        } else if self.overdue_streak >= OVERDUE_STREAK || suspect {
            match self.send::<methods::Ping>(&methods::NoParams {}, Purpose::Ping, budget) {
                Ok(id) => {
                    self.ping = Some((id, now));
                    self.stats.pings += 1;
                }
                Err(_) => return self.connected(),
            }
        }
        self.connected()
    }

    /// Flushes the send queue within the credit.
    pub fn flush(&mut self, budget: &mut IpcBudget) {
        if let Some(c) = self.conn.as_mut() {
            c.flush(budget);
        }
    }

    /// Drops the connection and everything that depended on it (pending requests fail as *unknown*).
    pub fn disconnect(&mut self, why: Dead) {
        if let Some(c) = self.conn.as_mut() {
            c.kill(why);
        }
        self.conn = None;
        self.pending.clear();
        self.ready.clear();
        self.ready_bytes = 0;
        self.hello = None;
        self.ping = None;
        self.overdue_streak = 0;
    }

    /// Installs a fresh connection (reconnect); caches stay (validity is per package and generation).
    pub fn attach(&mut self, conn: DaemonConn) {
        self.disconnect(Dead::Closed);
        self.conn = Some(conn);
    }

    /// The error of a `RpcError` reply, if `payload` carries one.
    pub fn rpc_error(payload: &[u8]) -> Option<RpcError> {
        gd_proto::decode_response(payload).ok().and_then(|r| r.err)
    }
}

/// `true` when the error means "retry later" rather than a hard failure.
pub fn is_transient(e: &CallError) -> bool {
    match e {
        CallError::Rpc(r) => matches!(r.code, ErrorCode::Busy | ErrorCode::NotReady | ErrorCode::Deadline),
        CallError::Timeout | CallError::NoCredit | CallError::Full => true,
        _ => false,
    }
}

/// A shared handle to one workspace daemon's [`Core`].
#[derive(Clone, Default)]
pub struct Client(pub Rc<RefCell<Core>>);

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0.try_borrow() {
            Ok(c) => c.fmt(f),
            Err(_) => f.write_str("Client(<borrowed>)"),
        }
    }
}

impl Client {
    /// A client over `conn`.
    pub fn new(conn: DaemonConn) -> Self {
        Client(Rc::new(RefCell::new(Core::with_conn(conn))))
    }

    /// Runs `f` with the core (not re-entrant).
    pub fn with<R>(&self, f: impl FnOnce(&mut Core) -> R) -> R {
        f(&mut self.0.borrow_mut())
    }

    /// Same client (pointer equality).
    pub fn same(&self, other: &Client) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

#[cfg(test)]
mod tests;
