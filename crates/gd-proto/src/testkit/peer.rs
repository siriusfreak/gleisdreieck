//! [`ScriptedPeer`]: an in-memory daemon on the far side of one host `ipc` connection, with the host's semantics
//! (`_ref/openidea/crates/ide-host/src/plugins/ipc.rs`, `wit_host.rs:3399-3410`):
//!
//! - `read(max_bytes, timeout_ms)` returns what is available now, up to `min(max_bytes, 1 MiB,`
//!   [`PeerConfig::max_read_chunk`]`)` (macOS delivers ≤ 8 KiB per read with default buffers, U-35); with nothing
//!   available it waits up to the timeout and returns an **empty vector both on timeout and on EOF** (EOF without
//!   waiting); `max_bytes = 0` returns empty at once.
//! - `write(bytes)` refuses more than 1 MiB (`invalid`), fails with `failed("Broken pipe …")` after the peer closed,
//!   and — while the peer does not read ([`ScriptedPeer::set_reading`]) — accepts at most
//!   [`PeerConfig::rx_capacity`] unread bytes: a write beyond that is where the real host blocks until the call
//!   deadline and traps the instance, so the peer accepts the part that fits, counts a
//!   [`PeerStats::blocked_writes`] and answers `failed("IPC write timed out")`.
//! - Scripted faults: replies after a delay, split replies (partial frames over several reads), silence, close
//!   (EOF), raw bytes (garbage, stale replies, pushed events), cancelled writes (a partial frame stays on the wire)
//!   and cancelled reads, credit stalls (no `Ack` frames).
//!
//! The peer behaves like the daemon by default: `Ack` after every complete frame and every 2 KiB of a partial one
//! (§4.6), `hello` first or `Version` + close, built-in `hello`/`ping`/`events.poll`/`daemon.shutdown`/`root.*`, the
//! default value of the reply type for every other catalogue method, `unknown_method` for anything else, and close on
//! a framing or envelope error. Handlers ([`ScriptedPeer::on`], [`ScriptedPeer::on_typed`]) override any method.
//!
//! Time is virtual by default ([`Clock::Virtual`]: waits advance a counter and are reported in
//! [`PeerStats::waited_ms`], so tests are fast and deterministic) or real ([`Clock::Real`]: waits sleep).
//! The peer is a cheap clonable handle (`Arc<Mutex<…>>`): keep one clone to script and inspect, give another to the
//! code under test.

use crate::events::{EventFrame, EventsPage, EventsPoll};
use crate::frame::{FrameDecoder, FrameKind, MAX_FRAME, encode, encode_ack};
use crate::methods::{self, Method};
use crate::types::{DaemonInfo, HelloReply, RootState, WireLimits};
use crate::{ErrorCode, PROTO, ReplyMeta, RpcError, WireRequest};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The host's IPC error (`types.wit` `error`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcError {
    /// Not granted.
    Denied(String),
    /// Unknown connection (after `close`).
    NotFound(String),
    /// Invalid argument (write > 1 MiB, more than eight connections).
    Invalid(String),
    /// Cancelled by the user or plugin stop (a cancelled write may have left a partial frame).
    Cancelled,
    /// I/O failure (connect refused, broken pipe, write timed out).
    Failed(String),
}

/// How waits pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Clock {
    /// Waits advance a virtual clock (deterministic, no sleeping).
    #[default]
    Virtual,
    /// Waits sleep on the real clock.
    Real,
}

/// Peer behaviour.
#[derive(Debug, Clone)]
pub struct PeerConfig {
    /// Clock.
    pub clock: Clock,
    /// Maximum bytes one `read` returns (default 8 KiB, macOS AF_UNIX default buffers).
    pub max_read_chunk: usize,
    /// Unread bytes the peer's socket buffer holds while it does not read (default 8 KiB).
    pub rx_capacity: usize,
    /// Send `Ack` frames (§4.6). Off = a credit stall.
    pub auto_ack: bool,
    /// `Ack` at least every this many bytes of a partial frame (default 2 KiB).
    pub ack_every: usize,
    /// The first request must be `hello` (else `Version` error + close), like the daemon.
    pub require_hello: bool,
    /// The built-in `hello` reply.
    pub hello: HelloReply,
}

impl Default for PeerConfig {
    fn default() -> Self {
        PeerConfig {
            clock: Clock::Virtual,
            max_read_chunk: 8 * 1024,
            rx_capacity: 8 * 1024,
            auto_ack: true,
            ack_every: 2 * 1024,
            require_hello: true,
            hello: default_hello_reply(),
        }
    }
}

/// The built-in `hello` reply: proto [`PROTO`], session 1, the §4.6 limits.
pub fn default_hello_reply() -> HelloReply {
    HelloReply {
        proto: PROTO,
        daemon: DaemonInfo {
            version: "0.0.0-scripted".into(),
            build_id: "scripted".into(),
            pid: 4242,
            workspace: "/ws".into(),
            state_dir: "/state".into(),
            runs_dir: "/state/runs".into(),
            host_id: "scripted-host".into(),
            index_format: 2,
            ..Default::default()
        },
        session: 1,
        resume_token: "00112233445566778899aabbccddeeff".into(),
        resumed: false,
        generation: 0,
        ev: 0,
        limits: WireLimits {
            max_frame: MAX_FRAME as u32,
            max_inflight: 16,
            max_files_changed: 2000,
            max_unacked: 4096,
        },
    }
}

/// One request the peer received.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// Frame id.
    pub id: u64,
    /// Method name.
    pub method: String,
    /// `d`.
    pub d: u32,
    /// `x`.
    pub x: u32,
    /// Frame flags.
    pub flags: u8,
    /// Params as JSON.
    pub params: Value,
}

impl Request {
    /// The params decoded as `M::Params`.
    pub fn params<M: Method>(&self) -> Result<M::Params, String> {
        serde_json::from_value(self.params.clone()).map_err(|e| e.to_string())
    }
}

/// What the peer does with one request.
#[derive(Debug, Clone, PartialEq)]
pub enum Script {
    /// The built-in behaviour (see the module doc).
    Default,
    /// Reply with this `r`.
    Reply(Value),
    /// Reply with an error.
    Error(RpcError),
    /// Never answer.
    Silence,
    /// Close the connection (EOF) instead of answering.
    Close,
    /// Send these bytes instead of a reply.
    Raw(Vec<u8>),
    /// Run `then` after `ms`.
    Delayed {
        /// Delay.
        ms: u64,
        /// What then.
        then: Box<Script>,
    },
    /// The bytes of `then` in two pieces: the first `at` bytes now, the rest after `rest_after_ms`.
    Split {
        /// Split point (bytes of the frame).
        at: usize,
        /// Delay of the second piece.
        rest_after_ms: u64,
        /// What to send.
        then: Box<Script>,
    },
}

impl Script {
    /// A reply with the serialised `v`.
    pub fn reply<T: Serialize>(v: &T) -> Script {
        match serde_json::to_value(v) {
            Ok(v) => Script::Reply(v),
            Err(e) => Script::Error(RpcError::new(ErrorCode::Internal, e.to_string())),
        }
    }

    /// An error reply.
    pub fn error(code: ErrorCode, msg: &str) -> Script {
        Script::Error(RpcError::new(code, msg))
    }

    /// `self` after `ms`.
    pub fn after(self, ms: u64) -> Script {
        Script::Delayed { ms, then: Box::new(self) }
    }

    /// `self` split after `at` bytes, the rest `rest_after_ms` later.
    pub fn split(self, at: usize, rest_after_ms: u64) -> Script {
        Script::Split { at, rest_after_ms, then: Box::new(self) }
    }
}

/// Counters for assertions.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PeerStats {
    /// `read` calls.
    pub reads: u64,
    /// `write` calls.
    pub writes: u64,
    /// Bytes accepted from the client.
    pub bytes_written: u64,
    /// Bytes delivered to the client.
    pub bytes_read: u64,
    /// Total time spent waiting inside `read` (virtual or real ms).
    pub waited_ms: u64,
    /// Longest single wait inside one `read`.
    pub max_wait_ms: u64,
    /// Reads that returned empty after waiting (timeout).
    pub timeouts: u64,
    /// Reads that returned empty because of EOF.
    pub eof_reads: u64,
    /// Writes the real host would have blocked until the call deadline (instance trap).
    pub blocked_writes: u64,
    /// Writes answered `cancelled`.
    pub cancelled_writes: u64,
    /// Reads answered `cancelled`.
    pub cancelled_reads: u64,
    /// Largest number of bytes the client had written beyond the newest `Ack` it had read (credit check, §4.6).
    pub max_unacked: u64,
    /// `Ack` frames sent.
    pub acks_sent: u64,
    /// Framing/envelope errors that made the peer close.
    pub protocol_errors: u64,
}

type Handler = Box<dyn FnMut(&Request) -> Script + Send>;

/// One piece of the byte stream towards the client.
struct Chunk {
    ready_at: u64,
    bytes: Vec<u8>,
    pos: usize,
    /// `Ack` value completed by the end of this chunk.
    ack: Option<u64>,
    /// Must follow the previous chunk directly (second half of a split frame).
    continuation: bool,
}

struct Inner {
    cfg: PeerConfig,
    start: Instant,
    virtual_now: u64,
    closed_by_client: bool,
    /// The peer closes (EOF) at this time; chunks ready later are dropped.
    eof_at: Option<u64>,
    reading: bool,
    rx: Vec<u8>,
    decoder: FrameDecoder,
    consumed: u64,
    framed: u64,
    acked: u64,
    out: VecDeque<Chunk>,
    handlers: BTreeMap<String, Handler>,
    fallback: Option<Handler>,
    hello_seen: bool,
    outbox: VecDeque<EventFrame>,
    next_seq: u64,
    meta: ReplyMeta,
    stats: PeerStats,
    requests: Vec<Request>,
    cancel_next_write: Option<usize>,
    cancel_next_read: bool,
    client_known_ack: u64,
}

impl Inner {
    fn now(&self) -> u64 {
        match self.cfg.clock {
            Clock::Virtual => self.virtual_now,
            Clock::Real => self.start.elapsed().as_millis() as u64,
        }
    }

    fn peer_closed(&self) -> bool {
        self.eof_at.is_some_and(|t| t <= self.now())
    }

    fn push_chunk(&mut self, mut c: Chunk) {
        if let Some(eof) = self.eof_at
            && c.ready_at > eof
        {
            return;
        }
        if c.continuation {
            // Directly after the last chunk (its head was pushed just before).
            c.ready_at = c.ready_at.max(self.out.back().map_or(0, |b| b.ready_at));
            self.out.push_back(c);
            return;
        }
        let mut pos = self.out.iter().rposition(|x| x.ready_at <= c.ready_at).map_or(0, |p| p + 1);
        while self.out.get(pos).is_some_and(|x| x.continuation) {
            pos += 1;
        }
        // Never before a partially delivered chunk.
        if pos == 0 && self.out.front().is_some_and(|x| x.pos > 0) {
            pos = 1;
        }
        self.out.insert(pos, c);
    }

    fn send_bytes(&mut self, ready_at: u64, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.push_chunk(Chunk { ready_at, bytes, pos: 0, ack: None, continuation: false });
        }
    }

    fn send_ack(&mut self, value: u64) {
        let mut b = Vec::with_capacity(crate::HEADER_LEN);
        encode_ack(value, &mut b);
        let now = self.now();
        self.push_chunk(Chunk { ready_at: now, bytes: b, pos: 0, ack: Some(value), continuation: false });
        self.acked = value;
        self.stats.acks_sent += 1;
    }

    /// The peer reads what the client wrote (unless stalled) and reacts.
    fn process_rx(&mut self) {
        if !self.reading || self.rx.is_empty() || self.peer_closed() {
            return;
        }
        let rx = std::mem::take(&mut self.rx);
        self.consumed += rx.len() as u64;
        self.decoder.push(&rx);
        loop {
            match self.decoder.next_frame() {
                Ok(Some(f)) => {
                    self.framed += f.wire_len() as u64;
                    if self.cfg.auto_ack {
                        let v = self.framed;
                        self.send_ack(v);
                    }
                    if f.header.kind == FrameKind::Request {
                        self.on_request(f.header.id, f.header.flags, &f.payload);
                    }
                    if self.peer_closed() {
                        return;
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    self.stats.protocol_errors += 1;
                    self.eof_at = Some(self.now());
                    return;
                }
            }
        }
        if self.cfg.auto_ack && self.consumed - self.acked >= self.cfg.ack_every as u64 {
            let v = self.consumed;
            self.send_ack(v);
        }
    }

    fn on_request(&mut self, id: u64, flags: u8, payload: &[u8]) {
        let parsed: Result<WireRequest<'_>, _> = serde_json::from_slice(payload);
        let req = match parsed {
            Ok(w) => Request {
                id,
                method: w.m.to_string(),
                d: w.d,
                x: w.x,
                flags,
                params: serde_json::from_str(w.p.get()).unwrap_or(Value::Null),
            },
            Err(_) => {
                self.stats.protocol_errors += 1;
                self.eof_at = Some(self.now());
                return;
            }
        };
        self.requests.push(req.clone());
        if self.cfg.require_hello && !self.hello_seen && req.method != methods::HelloM::NAME {
            let now = self.now();
            self.exec(&req, Script::error(ErrorCode::Version, "the first request must be hello"), now);
            self.eof_at = Some(now);
            return;
        }
        if req.method == methods::HelloM::NAME {
            self.hello_seen = true;
        }
        let script = match self.handlers.get_mut(&req.method) {
            Some(h) => h(&req),
            None => match self.fallback.as_mut() {
                Some(h) => h(&req),
                None => Script::Default,
            },
        };
        let now = self.now();
        self.exec(&req, script, now);
    }

    fn exec(&mut self, req: &Request, script: Script, at: u64) {
        match script {
            Script::Default => {
                let s = self.builtin(req);
                self.exec(req, s, at);
            }
            Script::Silence => {}
            Script::Close => self.eof_at = Some(self.eof_at.map_or(at, |e| e.min(at))),
            Script::Delayed { ms, then } => self.exec(req, *then, at + ms),
            Script::Split { at: cut, rest_after_ms, then } => {
                let bytes = self.render(req, *then);
                let cut = cut.min(bytes.len());
                let (a, b) = bytes.split_at(cut);
                let (a, b) = (a.to_vec(), b.to_vec());
                self.send_bytes(at, a);
                if !b.is_empty() {
                    self.push_chunk(Chunk {
                        ready_at: at + rest_after_ms,
                        bytes: b,
                        pos: 0,
                        ack: None,
                        continuation: true,
                    });
                }
            }
            other => {
                let bytes = self.render(req, other);
                self.send_bytes(at, bytes);
            }
        }
    }

    /// The bytes of a reply/error/raw script (others render as nothing).
    fn render(&mut self, req: &Request, script: Script) -> Vec<u8> {
        let flags = crate::compat::method_info(&req.method).map_or(0, |m| crate::reply_flags(m.class));
        let mut meta = self.meta;
        meta.e = meta.e.max(self.next_seq.saturating_sub(1));
        let mut out = Vec::new();
        match script {
            Script::Reply(v) => {
                if crate::encode_reply_raw(req.id, flags, meta, u32::MAX, &v, &mut out).is_err() {
                    out.clear();
                    let _ = crate::encode_error(
                        req.id,
                        flags,
                        meta,
                        &RpcError::new(ErrorCode::TooLarge, "reply exceeds a frame"),
                        &mut out,
                    );
                }
            }
            Script::Error(e) => {
                let _ = crate::encode_error(req.id, flags, meta, &e, &mut out);
            }
            Script::Raw(b) => out = b,
            Script::Default => {
                let s = self.builtin(req);
                out = self.render(req, s);
            }
            Script::Delayed { then, .. } | Script::Split { then, .. } => out = self.render(req, *then),
            Script::Silence | Script::Close => {}
        }
        out
    }

    fn builtin(&mut self, req: &Request) -> Script {
        let name = req.method.as_str();
        if name == methods::HelloM::NAME {
            let mut h = self.cfg.hello.clone();
            h.ev = self.next_seq.saturating_sub(1);
            return Script::reply(&h);
        }
        if name == methods::Ping::NAME {
            return Script::reply(&methods::Pong { now_ms: self.now() });
        }
        if name == methods::EventsPollM::NAME {
            let p: EventsPoll = serde_json::from_value(req.params.clone()).unwrap_or_default();
            return self.poll(&p);
        }
        if name == methods::DaemonShutdown::NAME {
            let now = self.now();
            let bytes = self.render(req, Script::Reply(Value::Null));
            self.send_bytes(now, bytes);
            self.eof_at = Some(now);
            return Script::Silence;
        }
        if name == methods::RootOpenM::NAME || name == methods::RootUpdate::NAME {
            let root = req.params.get("root").and_then(Value::as_str).unwrap_or_default().to_string();
            return Script::reply(&RootState { root, ..Default::default() });
        }
        match default_reply(name) {
            Some(v) => Script::Reply(v),
            None => Script::error(ErrorCode::UnknownMethod, name),
        }
    }

    fn poll(&mut self, p: &EventsPoll) -> Script {
        while self.outbox.front().is_some_and(|e| e.seq <= p.after) {
            self.outbox.pop_front();
        }
        let max = if p.max_bytes == 0 { 256 * 1024 } else { p.max_bytes as usize };
        let mut page = EventsPage { next: p.after, ..Default::default() };
        let mut size = 0usize;
        for ev in &self.outbox {
            let Ok(raw) = ev.to_raw() else { continue };
            if size + raw.get().len() > max && !page.events.is_empty() {
                page.more = true;
                break;
            }
            size += raw.get().len() + 1;
            page.next = ev.seq;
            page.events.push(raw);
        }
        Script::reply(&page)
    }

    /// Bytes ready for the client now, up to `limit`.
    fn take_ready(&mut self, limit: usize) -> Vec<u8> {
        let now = self.now();
        let mut out = Vec::new();
        while out.len() < limit {
            let Some(c) = self.out.front_mut() else { break };
            if c.ready_at > now {
                break;
            }
            let rest = c.bytes.get(c.pos..).unwrap_or(&[]);
            let n = rest.len().min(limit - out.len());
            out.extend_from_slice(rest.get(..n).unwrap_or(&[]));
            c.pos += n;
            if c.pos >= c.bytes.len() {
                if let Some(a) = c.ack {
                    self.client_known_ack = self.client_known_ack.max(a);
                }
                self.out.pop_front();
            }
        }
        out
    }

    /// When the next chunk becomes ready (`None` = nothing scheduled).
    fn next_ready(&self) -> Option<u64> {
        self.out.front().map(|c| c.ready_at)
    }
}

/// Builds the default reply (the `Default` of the reply type) of a catalogue method.
macro_rules! default_replies {
    ($($m:path),* $(,)?) => {
        /// The JSON of the reply type's default value for catalogue method `name`.
        fn default_reply(name: &str) -> Option<Value> {
            $( if name == <$m as Method>::NAME {
                return serde_json::to_value(<<$m as Method>::Reply as Default>::default()).ok();
            } )*
            None
        }
    };
}
crate::for_each_method!(default_replies);

/// An in-memory daemon connection (see the module doc). Clone = another handle to the same connection.
#[derive(Clone)]
pub struct ScriptedPeer {
    inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for ScriptedPeer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.lock();
        f.debug_struct("ScriptedPeer").field("stats", &g.stats).field("requests", &g.requests.len()).finish()
    }
}

impl Default for ScriptedPeer {
    fn default() -> Self {
        ScriptedPeer::new(PeerConfig::default())
    }
}

impl ScriptedPeer {
    /// A peer with `cfg`.
    pub fn new(cfg: PeerConfig) -> Self {
        ScriptedPeer {
            inner: Arc::new(Mutex::new(Inner {
                cfg,
                start: Instant::now(),
                virtual_now: 0,
                closed_by_client: false,
                eof_at: None,
                reading: true,
                rx: Vec::new(),
                decoder: FrameDecoder::new(MAX_FRAME),
                consumed: 0,
                framed: 0,
                acked: 0,
                out: VecDeque::new(),
                handlers: BTreeMap::new(),
                fallback: None,
                hello_seen: false,
                outbox: VecDeque::new(),
                next_seq: 1,
                meta: ReplyMeta::default(),
                stats: PeerStats::default(),
                requests: Vec::new(),
                cancel_next_write: None,
                cancel_next_read: false,
                client_known_ack: 0,
            })),
        }
    }

    /// A default peer on the real clock.
    pub fn real_time() -> Self {
        ScriptedPeer::new(PeerConfig { clock: Clock::Real, ..Default::default() })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // ---------------------------------------------------------------------------------------- scripting

    /// Handles `method` with `h` (replaces the built-in behaviour).
    pub fn on(&self, method: &str, h: impl FnMut(&Request) -> Script + Send + 'static) -> &Self {
        self.lock().handlers.insert(method.to_string(), Box::new(h));
        self
    }

    /// Handles method `M` with a typed function (undecodable params → `BadParams`).
    pub fn on_typed<M: Method>(
        &self,
        mut h: impl FnMut(M::Params) -> Result<M::Reply, RpcError> + Send + 'static,
    ) -> &Self {
        self.on(M::NAME, move |req| match req.params::<M>() {
            Ok(p) => match h(p) {
                Ok(r) => Script::reply(&r),
                Err(e) => Script::Error(e),
            },
            Err(e) => Script::error(ErrorCode::BadParams, &e),
        })
    }

    /// Handles every method without its own handler.
    pub fn fallback(&self, h: impl FnMut(&Request) -> Script + Send + 'static) -> &Self {
        self.lock().fallback = Some(Box::new(h));
        self
    }

    /// Never answer anything again (every method, built-ins included).
    pub fn silence(&self) -> &Self {
        let mut g = self.lock();
        g.handlers.clear();
        g.fallback = Some(Box::new(|_| Script::Silence));
        g.cfg.require_hello = false;
        self
    }

    /// The meta fields stamped on replies (`e` is at least the newest queued event seq).
    pub fn set_meta(&self, meta: ReplyMeta) {
        self.lock().meta = meta;
    }

    /// Queues an event for `events.poll`; returns its seq.
    pub fn queue_event(&self, root: Option<&str>, ev: crate::Event) -> u64 {
        let mut g = self.lock();
        let seq = g.next_seq;
        g.next_seq += 1;
        g.outbox.push_back(EventFrame { seq, root: root.map(str::to_string), ev });
        seq
    }

    /// Bytes delivered to the client now (garbage, stale replies, pushed event frames, …).
    pub fn inject(&self, bytes: &[u8]) {
        let mut g = self.lock();
        let now = g.now();
        g.send_bytes(now, bytes.to_vec());
    }

    /// Bytes delivered to the client after `ms`.
    pub fn inject_after(&self, ms: u64, bytes: &[u8]) {
        let mut g = self.lock();
        let at = g.now() + ms;
        g.send_bytes(at, bytes.to_vec());
    }

    /// A frame delivered to the client now.
    pub fn inject_frame(&self, kind: FrameKind, flags: u8, id: u64, payload: &[u8]) {
        let mut b = Vec::new();
        if encode(kind, flags, id, payload, &mut b).is_ok() {
            self.inject(&b);
        }
    }

    /// Stop (`false`) or resume (`true`) reading what the client writes (credit stall, SIGSTOP'ed daemon).
    pub fn set_reading(&self, reading: bool) {
        let mut g = self.lock();
        g.reading = reading;
        g.process_rx();
    }

    /// Send `Ack` frames or not.
    pub fn set_auto_ack(&self, on: bool) {
        self.lock().cfg.auto_ack = on;
    }

    /// The peer closes now (the client sees EOF once the bytes already queued are read).
    pub fn close_now(&self) {
        let mut g = self.lock();
        let now = g.now();
        g.eof_at = Some(g.eof_at.map_or(now, |e| e.min(now)));
    }

    /// The peer closes after `ms`.
    pub fn close_after(&self, ms: u64) {
        let mut g = self.lock();
        let at = g.now() + ms;
        g.eof_at = Some(g.eof_at.map_or(at, |e| e.min(at)));
    }

    /// The next `write` accepts only its first `n` bytes and answers `cancelled` (partial frame on the wire).
    pub fn cancel_next_write(&self, n: usize) {
        self.lock().cancel_next_write = Some(n);
    }

    /// The next `read` answers `cancelled`.
    pub fn cancel_next_read(&self) {
        self.lock().cancel_next_read = true;
    }

    /// Advances the virtual clock (no-op on the real clock).
    pub fn advance(&self, ms: u64) {
        let mut g = self.lock();
        if g.cfg.clock == Clock::Virtual {
            g.virtual_now += ms;
        }
    }

    /// The peer's clock in ms.
    pub fn now_ms(&self) -> u64 {
        self.lock().now()
    }

    // ---------------------------------------------------------------------------------------- inspection

    /// Requests received so far.
    pub fn requests(&self) -> Vec<Request> {
        self.lock().requests.clone()
    }

    /// Methods received so far, in order.
    pub fn methods(&self) -> Vec<String> {
        self.lock().requests.iter().map(|r| r.method.clone()).collect()
    }

    /// Counters.
    pub fn stats(&self) -> PeerStats {
        self.lock().stats.clone()
    }

    /// Bytes queued for the client (ready or scheduled).
    pub fn pending_out(&self) -> usize {
        self.lock().out.iter().map(|c| c.bytes.len() - c.pos).sum()
    }

    /// Bytes the client wrote that the peer has not read (stalled).
    pub fn unread_in(&self) -> usize {
        self.lock().rx.len()
    }

    /// Total bytes the peer consumed (what its next `Ack` would say).
    pub fn consumed(&self) -> u64 {
        self.lock().consumed
    }

    /// The peer has closed (EOF reached).
    pub fn is_closed(&self) -> bool {
        self.lock().peer_closed()
    }

    /// The client called `close`.
    pub fn closed_by_client(&self) -> bool {
        self.lock().closed_by_client
    }

    // ---------------------------------------------------------------------------------------- client side

    /// Host `connection.write`.
    pub fn write(&self, bytes: &[u8]) -> Result<(), IpcError> {
        let mut g = self.lock();
        g.stats.writes += 1;
        if g.closed_by_client {
            return Err(IpcError::NotFound("IPC connection".into()));
        }
        if bytes.len() > 1 << 20 {
            return Err(IpcError::Invalid("at most 1 MiB per write".into()));
        }
        if g.peer_closed() {
            return Err(IpcError::Failed("Broken pipe (os error 32)".into()));
        }
        let (accept, result) = if let Some(n) = g.cancel_next_write.take() {
            g.stats.cancelled_writes += 1;
            (n.min(bytes.len()), Err(IpcError::Cancelled))
        } else if !g.reading && g.rx.len() + bytes.len() > g.cfg.rx_capacity {
            g.stats.blocked_writes += 1;
            (g.cfg.rx_capacity.saturating_sub(g.rx.len()), Err(IpcError::Failed("IPC write timed out".into())))
        } else {
            (bytes.len(), Ok(()))
        };
        g.rx.extend_from_slice(bytes.get(..accept).unwrap_or(&[]));
        g.stats.bytes_written += accept as u64;
        let unacked = g.stats.bytes_written.saturating_sub(g.client_known_ack);
        g.stats.max_unacked = g.stats.max_unacked.max(unacked);
        g.process_rx();
        result
    }

    /// Host `connection.read(max_bytes, timeout_ms)`.
    pub fn read(&self, max_bytes: u32, timeout_ms: u32) -> Result<Vec<u8>, IpcError> {
        let limit = {
            let mut g = self.lock();
            g.stats.reads += 1;
            if g.closed_by_client {
                return Err(IpcError::NotFound("IPC connection".into()));
            }
            if g.cancel_next_read {
                g.cancel_next_read = false;
                g.stats.cancelled_reads += 1;
                return Err(IpcError::Cancelled);
            }
            let limit = (max_bytes as usize).min(1 << 20).min(g.cfg.max_read_chunk.max(1));
            if limit == 0 {
                return Ok(Vec::new());
            }
            let got = g.take_ready(limit);
            if !got.is_empty() {
                g.stats.bytes_read += got.len() as u64;
                return Ok(got);
            }
            if g.peer_closed() {
                g.stats.eof_reads += 1;
                return Ok(Vec::new());
            }
            limit
        };
        // Wait for the next chunk, the peer's close or the timeout, whichever comes first.
        let (wait, clock) = {
            let g = self.lock();
            let now = g.now();
            let deadline = now + u64::from(timeout_ms);
            let next = [g.next_ready(), g.eof_at].into_iter().flatten().min();
            let until = next.map_or(deadline, |t| t.min(deadline));
            (until.saturating_sub(now), g.cfg.clock)
        };
        match clock {
            Clock::Virtual => self.lock().virtual_now += wait,
            Clock::Real => std::thread::sleep(Duration::from_millis(wait)),
        }
        let mut g = self.lock();
        g.stats.waited_ms += wait;
        g.stats.max_wait_ms = g.stats.max_wait_ms.max(wait);
        let got = g.take_ready(limit);
        if !got.is_empty() {
            g.stats.bytes_read += got.len() as u64;
        } else if g.peer_closed() {
            g.stats.eof_reads += 1;
        } else {
            g.stats.timeouts += 1;
        }
        Ok(got)
    }

    /// Host `connection.close`: later reads and writes fail with `not-found`.
    pub fn close(&self) -> Result<(), IpcError> {
        self.lock().closed_by_client = true;
        Ok(())
    }
}

type Factory = Arc<dyn Fn() -> ScriptedPeer + Send + Sync>;

#[derive(Default)]
struct NetInner {
    listeners: BTreeMap<String, Factory>,
    aliases: BTreeMap<String, String>,
    conns: Vec<(String, ScriptedPeer)>,
}

/// Socket names → scripted daemons, for `ipc.connect` (at most eight open connections, like the host).
#[derive(Clone, Default)]
pub struct ScriptedNet {
    inner: Arc<Mutex<NetInner>>,
}

impl std::fmt::Debug for ScriptedNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.lock();
        f.debug_struct("ScriptedNet")
            .field("listeners", &g.listeners.keys().collect::<Vec<_>>())
            .field("conns", &g.conns.len())
            .finish()
    }
}

impl ScriptedNet {
    /// No listeners.
    pub fn new() -> Self {
        ScriptedNet::default()
    }

    fn lock(&self) -> MutexGuard<'_, NetInner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A daemon listens on `name`; every `connect` gets a fresh peer from `factory`.
    pub fn listen(&self, name: &str, factory: impl Fn() -> ScriptedPeer + Send + Sync + 'static) {
        self.lock().listeners.insert(name.to_string(), Arc::new(factory));
    }

    /// The daemon on `name` is gone (connect is refused; open connections are unaffected).
    pub fn unlisten(&self, name: &str) {
        self.lock().listeners.remove(name);
    }

    /// `alias` is a symlink to `target` (`<p12>.sock` → `<w12>.sock`).
    pub fn alias(&self, alias: &str, target: &str) {
        self.lock().aliases.insert(alias.to_string(), target.to_string());
    }

    /// Host `ipc.connect(name)`.
    pub fn connect(&self, name: &str) -> Result<ScriptedPeer, IpcError> {
        let mut g = self.lock();
        let open = g.conns.iter().filter(|(_, p)| !p.closed_by_client()).count();
        if open >= 8 {
            return Err(IpcError::Invalid("at most eight IPC connections per plugin".into()));
        }
        let target = g.aliases.get(name).cloned().unwrap_or_else(|| name.to_string());
        let Some(f) = g.listeners.get(&target).cloned() else {
            return Err(IpcError::Failed(if g.aliases.contains_key(name) {
                "Connection refused (os error 61)".into()
            } else {
                "No such file or directory (os error 2)".into()
            }));
        };
        let peer = f();
        g.conns.push((name.to_string(), peer.clone()));
        Ok(peer)
    }

    /// Every connection made so far (name as passed to `connect`, peer).
    pub fn connections(&self) -> Vec<(String, ScriptedPeer)> {
        self.lock().conns.clone()
    }
}
