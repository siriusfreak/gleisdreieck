//! Daemon RPC protocol (docs/DESIGN-v3-daemon.md §4): 16-byte-header frames ([`frame`]), JSON envelopes
//! ([`WireRequest`], [`WireResponse`]), the method catalogue ([`methods`], §4.9), every wire type ([`types`],
//! [`events`]; D27: gd-proto owns them, no internal type is re-exported), `From` conversions to the internal crates
//! ([`convert`]) and socket paths ([`paths`]).
//!
//! `iface-v3` (WP19) freezes the *shape*: the method list, call classes and `MAX_REPLY`s, and the bootstrap subset
//! (frame header, `hello`/`ping`/`daemon.shutdown`, the `ensure` JSON line). Parameters and replies stay editable under
//! the proto 0.x rule until the first daemon release (§4.11).
//!
//! Serde rules (§4.11, enforced by the lint test in `src/tests/lint.rs`): every struct is `#[serde(default)]` without
//! `deny_unknown_fields`; every string enum has `#[serde(other)] Unknown`; every data enum is internally tagged
//! (`"t"`) with a unit `Unknown` catch-all and `#[serde(default)]` on every variant field; heterogeneous lists are
//! `Vec<Box<RawValue>>`, decoded item by item ([`decode_events`]).
//!
//! Typed helpers: the client side uses [`encode_request`] / [`decode_response`] / [`decode_reply`]; the server side
//! [`decode_request`] / [`decode_params`] / [`encode_reply`] / [`encode_error`] / [`encode_event`]. [`compat`] checks
//! payloads of any version against the current types (golden harness, `fixtures/proto/<version>/`), [`ensure`] holds
//! the frozen `ensure` argv and JSON line, and the `testkit` feature adds `testkit::ScriptedPeer` and sample values.

pub mod compat;
pub mod convert;
pub mod ensure;
pub mod events;
pub mod frame;
pub mod methods;
pub mod paths;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
pub mod types;

#[cfg(test)]
mod tests;

pub use events::*;
pub use frame::{FrameKind, HEADER_LEN, MAGIC, MAX_FRAME};
pub use methods::Method;
pub use types::*;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// The protocol version of this build (0.x = exact match + `build_id` until the first daemon release, §4.11).
pub const PROTO: ProtoVersion = ProtoVersion { major: 0, minor: 1 };

/// The build id of this build, the same string on both sides of the socket (§4.11 proto 0.x): `GD_BUILD_ID` at
/// compile time, else the workspace version. The plugin sends it in `hello.client.build_id`, the daemon reports it in
/// `hello.daemon.build_id`; both take it from here so a plugin and a daemon built from one tree always match.
pub const BUILD_ID: &str = match option_env!("GD_BUILD_ID") {
    Some(s) if !s.is_empty() => s,
    _ => env!("CARGO_PKG_VERSION"),
};

/// The proto 0.x build-id rule (§4.11), used by the daemon for plugin clients: an empty client id (a tool that does
/// not know its build) is accepted, otherwise the ids must be equal. From proto 1.0 on, the protocol version alone
/// decides (always `true`).
pub fn build_id_compatible(proto: ProtoVersion, client: &str, daemon: &str) -> bool {
    proto.major != 0 || client.is_empty() || client == daemon
}

/// A protocol version.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ProtoVersion {
    /// Incompatible changes.
    pub major: u16,
    /// Additive changes (new fields, variants, methods).
    pub minor: u16,
}

/// Wire request payload: `{"m":"target.search","d":1000,"x":262144,"p":{…}}` (the id is in the frame header).
#[derive(Serialize, Deserialize, Debug)]
pub struct WireRequest<'a> {
    /// Method name ([`Method::NAME`]).
    pub m: &'a str,
    /// Server deadline in ms from receipt; 0 = class default.
    #[serde(default)]
    pub d: u32,
    /// Maximum reply payload bytes; 0 = class default; clamped to [`Method::MAX_REPLY`].
    #[serde(default)]
    pub x: u32,
    /// Parameters, decoded by the handler of `m`.
    #[serde(borrow)]
    pub p: &'a RawValue,
}

/// Wire response payload: `{"g":42,"e":118,"r":{…}}` or `{"g":42,"e":118,"err":{"code":"busy","msg":"…"}}`.
#[derive(Serialize, Deserialize, Debug)]
pub struct WireResponse<'a> {
    /// T1 index generation the answer was computed on.
    #[serde(default)]
    pub g: u64,
    /// Aspect generation (S-9: aspect commits never bump `g`).
    #[serde(default)]
    pub ag: u64,
    /// Latest event seq queued for this session (poll hint, §4.4).
    #[serde(default)]
    pub e: u64,
    /// The reply, decoded by [`decode_reply`].
    #[serde(borrow, default)]
    pub r: Option<&'a RawValue>,
    /// The error instead of a reply.
    #[serde(default)]
    pub err: Option<RpcError>,
}

/// An RPC error (§4.8).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct RpcError {
    /// Machine-readable code.
    pub code: ErrorCode,
    /// Human-readable text (`NotReady`: the phase).
    pub msg: String,
    /// Retry hint.
    pub retry_ms: Option<u32>,
}

/// Error codes (§4.8). `Unknown` = a code newer than this client.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// No such method in this daemon (never a disconnect).
    UnknownMethod,
    /// Parameters did not decode or violate a limit.
    BadParams,
    /// The index (or another resource) is not ready; `msg` = phase.
    NotReady,
    /// Too many requests in flight / queue full.
    Busy,
    /// The server deadline passed.
    Deadline,
    /// Cancelled by `cancel` or a newer search.
    Cancelled,
    /// A non-pageable reply exceeds `MAX_REPLY`.
    TooLarge,
    /// Consent missing (no trust, no `project.write`, no Bazel grant).
    Denied,
    /// Root not reported trusted.
    Untrusted,
    /// Unknown root / label / job.
    NotFound,
    /// Method not available in this minor or handshake mismatch.
    Version,
    /// Internal error (logged with an id).
    #[default]
    Internal,
    /// A code newer than this client.
    #[serde(other)]
    Unknown,
}

/// Call classes (§4.5): exactly one per method (E-28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallClass {
    /// `hello`, `root.*`, `ping`, `cancel`, `daemon.shutdown`.
    Session,
    /// Editor providers (8 ms client wait, 5 ms server deadline, 16 KiB).
    Editor,
    /// Run Anything suggest, run-config completion.
    Interactive,
    /// Search provider.
    Search,
    /// `execution_configurations` export.
    Export,
    /// User commands, view render/detail.
    Command,
    /// MCP tool calls.
    Mcp,
    /// Job submission (returns a job id).
    Job,
    /// Timer drain (`events.poll`, `run.bep_poll`).
    Poll,
}

/// Budget of a call class (§4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassBudget {
    /// Total client IPC wait per plugin call, in ms (ticks: the smaller tick value).
    pub client_wait_ms: u32,
    /// Server deadline `d`, in ms (0 = none).
    pub server_deadline_ms: u32,
    /// Default maximum reply payload bytes.
    pub max_reply: u32,
}

impl CallClass {
    /// The §4.5 table.
    pub const fn budget(self) -> ClassBudget {
        const KIB: u32 = 1024;
        match self {
            CallClass::Session => ClassBudget { client_wait_ms: 10, server_deadline_ms: 800, max_reply: 16 * KIB },
            CallClass::Editor => ClassBudget { client_wait_ms: 8, server_deadline_ms: 5, max_reply: 16 * KIB },
            CallClass::Interactive => ClassBudget { client_wait_ms: 150, server_deadline_ms: 120, max_reply: 64 * KIB },
            CallClass::Search => ClassBudget { client_wait_ms: 300, server_deadline_ms: 250, max_reply: 64 * KIB },
            CallClass::Export => ClassBudget { client_wait_ms: 500, server_deadline_ms: 400, max_reply: 256 * KIB },
            CallClass::Command => ClassBudget { client_wait_ms: 1000, server_deadline_ms: 800, max_reply: 256 * KIB },
            CallClass::Mcp => ClassBudget { client_wait_ms: 1000, server_deadline_ms: 900, max_reply: 256 * KIB },
            CallClass::Job => ClassBudget { client_wait_ms: 10, server_deadline_ms: 500, max_reply: 4 * KIB },
            CallClass::Poll => ClassBudget { client_wait_ms: 10, server_deadline_ms: 0, max_reply: 256 * KIB },
        }
    }
}

/// Encoding/decoding errors of the typed helpers.
#[derive(Debug, Clone, PartialEq)]
pub enum ProtoError {
    /// Frame-level error.
    Frame(frame::FrameError),
    /// JSON (de)serialisation failed.
    Json(String),
    /// The response carried an error.
    Rpc(RpcError),
    /// The response had neither `r` nor `err` (and the reply type has no `null` form).
    Empty,
    /// A reply (`r`) exceeds `min(MAX_REPLY, x)` (server side: page smaller or answer `TooLarge`).
    TooLarge {
        /// Reply bytes when known; `limit + 1` when serialisation stopped at the limit.
        len: usize,
        /// The limit.
        limit: u32,
    },
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::Frame(e) => write!(f, "frame: {e}"),
            ProtoError::Json(e) => write!(f, "json: {e}"),
            ProtoError::Rpc(e) => write!(f, "{:?}: {}", e.code, e.msg),
            ProtoError::Empty => write!(f, "response without result or error"),
            ProtoError::TooLarge { len, limit } => write!(f, "reply of {len} bytes exceeds {limit}"),
        }
    }
}

impl std::error::Error for ProtoError {}

impl From<frame::FrameError> for ProtoError {
    fn from(e: frame::FrameError) -> Self {
        ProtoError::Frame(e)
    }
}

impl From<serde_json::Error> for ProtoError {
    fn from(e: serde_json::Error) -> Self {
        ProtoError::Json(e.to_string())
    }
}

fn encode_err(e: frame::EncodeError<serde_json::Error>) -> ProtoError {
    match e {
        frame::EncodeError::Frame(f) => ProtoError::Frame(f),
        frame::EncodeError::Body(j) => ProtoError::from(j),
    }
}

impl RpcError {
    /// An error with `code` and `msg`.
    pub fn new(code: ErrorCode, msg: impl Into<String>) -> Self {
        RpcError { code, msg: msg.into(), retry_ms: None }
    }

    /// With a retry hint.
    pub fn retry(mut self, ms: u32) -> Self {
        self.retry_ms = Some(ms);
        self
    }
}

/// The meta fields every response carries (§4.2, §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReplyMeta {
    /// T1 index generation.
    pub g: u64,
    /// Aspect generation.
    pub ag: u64,
    /// Newest event seq queued for the session (poll hint).
    pub e: u64,
}

impl ReplyMeta {
    /// The meta fields of a decoded response.
    pub fn of(resp: &WireResponse<'_>) -> Self {
        ReplyMeta { g: resp.g, ag: resp.ag, e: resp.e }
    }
}

/// Upper bound of the response envelope around `r` (`{"g":…,"ag":…,"e":…,"r":` + `}` with three 20-digit numbers is
/// 82 bytes). `MAX_REPLY` / `x` bound the reply `r` itself; a response payload is at most `limit + REPLY_ENVELOPE_MAX`.
pub const REPLY_ENVELOPE_MAX: u32 = 96;

/// Effective reply limit of a request: `x = 0` → `max_reply`, else `min(x, max_reply)` (§4.2).
pub const fn reply_limit(max_reply: u32, x: u32) -> u32 {
    if x == 0 || x > max_reply { max_reply } else { x }
}

/// Effective server deadline of a request: `d = 0` → the class default (§4.5).
pub const fn server_deadline_ms(class: CallClass, d: u32) -> u32 {
    if d == 0 { class.budget().server_deadline_ms } else { d }
}

/// Frame flags of a reply in `class` ([`frame::FLAG_EDITOR`] for editor-class replies).
pub const fn reply_flags(class: CallClass) -> u8 {
    if matches!(class, CallClass::Editor) { frame::FLAG_EDITOR } else { 0 }
}

/// Encodes a request frame for method `M` with id `id` into `out` (§4.2): payload
/// `{"m":NAME,"d":deadline_ms,"x":max,"p":params}`, serialised directly into `out` (no intermediate buffer). On error
/// `out` is unchanged.
pub fn encode_request<M: Method>(
    id: u64,
    p: &M::Params,
    deadline_ms: u32,
    max: u32,
    out: &mut Vec<u8>,
) -> Result<(), ProtoError> {
    encode_request_named(M::NAME, id, p, deadline_ms, max, out)
}

/// [`encode_request`] by method name (tests, tools, unknown-method probes).
pub fn encode_request_named<P: Serialize + ?Sized>(
    name: &str,
    id: u64,
    p: &P,
    deadline_ms: u32,
    max: u32,
    out: &mut Vec<u8>,
) -> Result<(), ProtoError> {
    frame::encode_with(FrameKind::Request, 0, id, out, |buf| {
        buf.extend_from_slice(b"{\"m\":");
        serde_json::to_writer(&mut *buf, name)?;
        buf.extend_from_slice(format!(",\"d\":{deadline_ms},\"x\":{max},\"p\":").as_bytes());
        serde_json::to_writer(&mut *buf, p)?;
        buf.push(b'}');
        Ok(())
    })
    .map_err(encode_err)
}

/// Server side: decodes a request payload (the params stay raw until [`decode_params`]).
pub fn decode_request(payload: &[u8]) -> Result<WireRequest<'_>, ProtoError> {
    Ok(serde_json::from_slice(payload)?)
}

/// Server side: the typed parameters of a request for `M` (unknown fields are ignored, missing ones default).
pub fn decode_params<M: Method>(req: &WireRequest<'_>) -> Result<M::Params, ProtoError> {
    Ok(serde_json::from_str(req.p.get())?)
}

/// Server side: encodes the response frame carrying `reply` for request `id` of method `M`. The flags follow
/// `M::CLASS`; the serialised reply (`r`) must fit [`reply_limit`]`(M::MAX_REPLY, x)` (else `TooLarge`, `out`
/// unchanged); the whole payload is at most that plus [`REPLY_ENVELOPE_MAX`]. Returns the payload length.
pub fn encode_reply<M: Method>(
    id: u64,
    meta: ReplyMeta,
    x: u32,
    reply: &M::Reply,
    out: &mut Vec<u8>,
) -> Result<usize, ProtoError> {
    encode_reply_raw(id, reply_flags(M::CLASS), meta, reply_limit(M::MAX_REPLY, x), reply, out)
}

/// [`encode_reply`] without a method type (generated dispatch tables, tests): `limit` is the payload limit.
pub fn encode_reply_raw<R: Serialize + ?Sized>(
    id: u64,
    flags: u8,
    meta: ReplyMeta,
    limit: u32,
    reply: &R,
    out: &mut Vec<u8>,
) -> Result<usize, ProtoError> {
    let start = out.len();
    let mut over = None;
    frame::encode_with(FrameKind::Response, flags, id, out, |buf| {
        write_meta(buf, meta);
        buf.extend_from_slice(b",\"r\":");
        // Bounded: serialisation stops as soon as `r` passes the limit, so an oversize non-pageable reply never
        // materialises a second, unbounded copy of itself in `out` (§4.2; 1M–5M-target workspaces).
        let cap = (limit as usize).min(frame::MAX_PAYLOAD);
        let mut w = LimitWriter { buf: &mut *buf, left: cap, over: false };
        let res = serde_json::to_writer(&mut w, reply);
        if w.over {
            over = Some(cap + 1);
        }
        res?;
        buf.push(b'}');
        Ok(())
    })
    .map_err(|e| match over {
        Some(len) if len <= limit as usize => ProtoError::Frame(frame::FrameError::TooLarge(len as u32)),
        Some(len) => ProtoError::TooLarge { len, limit },
        None => encode_err(e),
    })?;
    Ok(out.len() - start - HEADER_LEN)
}

/// Appends to `buf` and fails once more than `left` bytes would be written ([`encode_reply_raw`]).
struct LimitWriter<'a> {
    buf: &'a mut Vec<u8>,
    left: usize,
    over: bool,
}

impl std::io::Write for LimitWriter<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() > self.left {
            self.over = true;
            return Err(std::io::Error::other("reply exceeds its limit"));
        }
        self.left -= data.len();
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Server side: encodes an error response for request `id` (`flags` = [`reply_flags`] of the method's class, 0 for
/// unknown methods).
pub fn encode_error(id: u64, flags: u8, meta: ReplyMeta, err: &RpcError, out: &mut Vec<u8>) -> Result<(), ProtoError> {
    frame::encode_with(FrameKind::Response, flags, id, out, |buf| {
        write_meta(buf, meta);
        buf.extend_from_slice(b",\"err\":");
        serde_json::to_writer(&mut *buf, err)?;
        buf.push(b'}');
        Ok(())
    })
    .map_err(encode_err)
}

fn write_meta(buf: &mut Vec<u8>, meta: ReplyMeta) {
    buf.extend_from_slice(format!("{{\"g\":{},\"ag\":{},\"e\":{}", meta.g, meta.ag, meta.e).as_bytes());
}

/// Server side: encodes a pushed event frame (kind 3, id = seq; only for sessions with `push`).
pub fn encode_event(ev: &EventFrame, out: &mut Vec<u8>) -> Result<(), ProtoError> {
    frame::encode_with(FrameKind::Event, 0, ev.seq, out, |buf| serde_json::to_writer(&mut *buf, ev)).map_err(encode_err)
}

/// Client side: decodes a response payload (the reply stays raw until [`decode_reply`]).
pub fn decode_response(payload: &[u8]) -> Result<WireResponse<'_>, ProtoError> {
    Ok(serde_json::from_slice(payload)?)
}

/// Decodes the typed reply of method `M` from a response envelope (§4.2). `err` → [`ProtoError::Rpc`]; a missing or
/// `null` `r` decodes as JSON `null` (the `()` and `Option` replies), otherwise [`ProtoError::Empty`].
pub fn decode_reply<M: Method>(resp: &WireResponse<'_>) -> Result<M::Reply, ProtoError> {
    if let Some(err) = &resp.err {
        return Err(ProtoError::Rpc(err.clone()));
    }
    match resp.r {
        Some(raw) => Ok(serde_json::from_str(raw.get())?),
        None => serde_json::from_str("null").map_err(|_| ProtoError::Empty),
    }
}

/// Client side: [`decode_response`] + [`decode_reply`] of one payload. The outer error means the envelope itself is
/// broken (fatal for the connection, §4.1); the inner one is the call's result.
pub fn decode_reply_payload<M: Method>(
    payload: &[u8],
) -> Result<(ReplyMeta, Result<M::Reply, ProtoError>), ProtoError> {
    let resp = decode_response(payload)?;
    Ok((ReplyMeta::of(&resp), decode_reply::<M>(&resp)))
}
