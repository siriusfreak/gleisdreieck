//! The handler table (§4.2, §4.9): typed handlers registered per method, run on the query pool inside
//! `catch_unwind` (E-29), with the request's [`CancelToken`] and deadline (§4.7). Session-class methods and
//! `events.poll` are built into the dispatcher; every other method of the catalogue is served by whatever the
//! daemon's packages register here (WP21/WP23 read handlers, WP22b/WP24b jobs, …). A catalogue method without a
//! handler answers `unknown_method` ("not available in this daemon build").

use super::Shared;
use super::cursors::CursorTable;
use super::session::SessionShared;
use gd_proto::methods::{Method, MethodInfo};
use gd_proto::{ErrorCode, ReplyMeta, RpcError, WireRequest};
use gd_store::CancelToken;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// What a handler sees of its request.
pub struct RequestCx {
    /// Request id (frame header).
    pub id: u64,
    /// Catalogue entry.
    pub method: &'static MethodInfo,
    /// Session id.
    pub session: u64,
    /// Effective reply limit (`min(MAX_REPLY, x)`).
    pub reply_limit: u32,
    /// Cancellation flag + server deadline; scans check it every 4096 items.
    pub token: Arc<CancelToken>,
    /// Server deadline.
    pub deadline: Instant,
    pub(crate) shared: Arc<Shared>,
    pub(crate) session_shared: Arc<SessionShared>,
    computed_gen: AtomicU64,
    computed_ag: AtomicU64,
}

impl RequestCx {
    pub(crate) fn new(
        id: u64,
        method: &'static MethodInfo,
        reply_limit: u32,
        token: Arc<CancelToken>,
        deadline: Instant,
        shared: Arc<Shared>,
        session_shared: Arc<SessionShared>,
    ) -> RequestCx {
        RequestCx {
            id,
            method,
            session: session_shared.id,
            reply_limit,
            token,
            deadline,
            shared,
            session_shared,
            computed_gen: AtomicU64::new(u64::MAX),
            computed_ag: AtomicU64::new(u64::MAX),
        }
    }

    /// Records the index/aspect generation the answer was computed on (reply header `g`/`ag`); default = the
    /// daemon's current ones.
    pub fn computed_on(&self, generation: u64, aspect_gen: u64) {
        self.computed_gen.store(generation, Ordering::Relaxed);
        self.computed_ag.store(aspect_gen, Ordering::Relaxed);
    }

    /// Pinned cursor snapshots (§4.9, S-9).
    pub fn cursors(&self) -> &CursorTable {
        &self.shared.cursors
    }

    /// Consent of one of this session's roots (§8.5): `None` when the session has not opened it.
    pub fn root(&self, root: &str) -> Option<super::session::RootConsent> {
        self.shared.roots.consent(self.session, root)
    }

    /// The daemon's shared state (paths, phase, generations).
    pub fn state(&self) -> &super::DaemonState {
        &self.shared.state
    }

    /// The reply meta of this request.
    pub(crate) fn meta(&self) -> ReplyMeta {
        let g = self.computed_gen.load(Ordering::Relaxed);
        let ag = self.computed_ag.load(Ordering::Relaxed);
        ReplyMeta {
            g: if g == u64::MAX { self.shared.state.generation() } else { g },
            ag: if ag == u64::MAX { self.shared.state.aspect_generation() } else { ag },
            e: self.session_shared.last_seq(),
        }
    }
}

/// An erased handler: decodes params, runs, encodes the whole response frame into `out`.
pub(crate) type Erased = Box<dyn Fn(&RequestCx, &WireRequest<'_>, &mut Vec<u8>) -> Result<(), RpcError> + Send + Sync>;

/// Method name → handler.
#[derive(Default)]
pub struct HandlerTable {
    map: HashMap<&'static str, Erased>,
}

/// `BadParams` with a message.
pub fn bad_params(msg: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::BadParams, msg)
}

impl HandlerTable {
    /// An empty table.
    pub fn new() -> HandlerTable {
        HandlerTable::default()
    }

    /// Registers the typed handler of `M` (replaces an earlier one). Params that do not decode → `BadParams`; a
    /// reply larger than `min(MAX_REPLY, x)` → `TooLarge` (pageable handlers stop at `cx.reply_limit` themselves).
    pub fn register<M, F>(&mut self, f: F)
    where
        M: Method + 'static,
        F: Fn(&RequestCx, M::Params) -> Result<M::Reply, RpcError> + Send + Sync + 'static,
    {
        let erased: Erased = Box::new(move |cx, req, out| {
            let params = gd_proto::decode_params::<M>(req).map_err(|e| bad_params(format!("{}: {e}", M::NAME)))?;
            let reply = f(cx, params)?;
            let start = out.len();
            gd_proto::encode_reply::<M>(cx.id, cx.meta(), req.x, &reply, out).map(|_| ()).map_err(|e| {
                out.truncate(start);
                match e {
                    gd_proto::ProtoError::TooLarge { len, limit } => RpcError::new(
                        ErrorCode::TooLarge,
                        format!("{} reply of more than {limit} bytes ({len})", M::NAME),
                    ),
                    other => RpcError::new(ErrorCode::Internal, format!("encoding {}: {other}", M::NAME)),
                }
            })
        });
        self.map.insert(M::NAME, erased);
    }

    /// The method has a handler.
    pub fn contains(&self, name: &str) -> bool {
        self.map.contains_key(name)
    }

    /// Registered method names.
    pub fn names(&self) -> Vec<&'static str> {
        let mut v: Vec<_> = self.map.keys().copied().collect();
        v.sort_unstable();
        v
    }

    pub(crate) fn get(&self, name: &str) -> Option<&Erased> {
        self.map.get(name)
    }
}

/// Maps a store error to the RPC error of §4.8 (`Cancelled`, `Deadline`, else `Internal`).
pub fn store_error(e: gd_store::StoreError) -> RpcError {
    match e {
        gd_store::StoreError::Cancelled => RpcError::new(ErrorCode::Cancelled, "cancelled"),
        gd_store::StoreError::Deadline => RpcError::new(ErrorCode::Deadline, "server deadline passed"),
        other => RpcError::new(ErrorCode::Internal, format!("index: {other:?}")),
    }
}
