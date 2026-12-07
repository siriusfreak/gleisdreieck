//! The query pool (docs/DESIGN-v3-daemon.md §4.6, §4.7, §5.2): `clamp(cores/2, 2, 8)` threads run the registered
//! handlers inside `catch_unwind`. Queue rules: more than 64 queued → editor/interactive requests get `Busy` at
//! once (the client's async fill retries), command/search requests wait until their deadline; per session only the
//! newest pending `target.search*` is kept (older pending ones are answered `Cancelled`, S-19). A request whose token
//! was cancelled or whose deadline passed while queued is answered without running.

use super::Shared;
use super::conn::Conn;
use super::session::SessionShared;
use super::table::RequestCx;
use gd_proto::methods::MethodInfo;
use gd_proto::{CallClass, ErrorCode, ReplyMeta, RpcError};
use gd_store::CancelToken;
use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

/// The rx bytes of a request frame, released when dropped. A request queued for or running in the pool keeps its
/// payload charged to its connection's rx bound and to the global budget (§4.6, E-27), so queued payloads cannot
/// grow past the budgets (32 sessions × 16 in flight × 1 MiB frames would otherwise go uncounted).
pub(crate) struct RxHold {
    pub conn: Arc<Conn>,
    pub bytes: usize,
}

impl Drop for RxHold {
    fn drop(&mut self) {
        self.conn.release_rx(self.bytes);
    }
}

/// One request for the pool.
pub(crate) struct Work {
    /// Released when the work item is dropped (answered or discarded); held only for its `Drop`.
    pub _rx: RxHold,
    pub conn: Arc<Conn>,
    pub session: Arc<SessionShared>,
    pub id: u64,
    pub method: &'static MethodInfo,
    pub payload: Vec<u8>,
    pub token: Arc<CancelToken>,
    pub deadline: Instant,
    pub reply_limit: u32,
}

/// Pool size for `cores` CPUs.
pub fn pool_size(cores: usize) -> usize {
    (cores / 2).clamp(2, 8)
}

pub(crate) struct Pool {
    q: Mutex<VecDeque<Work>>,
    cv: Condvar,
    stop: AtomicBool,
    queue_max: usize,
    /// Handler panics caught.
    pub panics: AtomicU64,
}

fn is_search(m: &MethodInfo) -> bool {
    m.name.starts_with("target.search")
}

/// Encodes and queues an error response.
pub(crate) fn reply_error(conn: &Conn, id: u64, class: CallClass, meta: ReplyMeta, err: &RpcError) {
    let mut out = Vec::new();
    if gd_proto::encode_error(id, gd_proto::reply_flags(class), meta, err, &mut out).is_ok() {
        conn.send(out, class == CallClass::Editor);
    }
}

impl Pool {
    pub(crate) fn start(threads: usize, queue_max: usize, shared: Arc<Shared>) -> std::io::Result<Arc<Pool>> {
        let pool = Arc::new(Pool {
            q: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
            queue_max,
            panics: AtomicU64::new(0),
        });
        for i in 0..threads {
            let p = pool.clone();
            let s = shared.clone();
            std::thread::Builder::new().name(format!("gd-query-{i}")).spawn(move || p.worker(&s))?;
        }
        Ok(pool)
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.cv.notify_all();
    }

    /// Queues `w`, or answers it at once (`Busy`, superseded searches `Cancelled`).
    pub(crate) fn submit(&self, w: Work, shared: &Shared) {
        let mut cancelled = Vec::new();
        {
            let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
            if q.len() >= self.queue_max && matches!(w.method.class, CallClass::Editor | CallClass::Interactive) {
                drop(q);
                let meta = shared.meta(&w.session);
                reply_error(
                    &w.conn,
                    w.id,
                    w.method.class,
                    meta,
                    &RpcError::new(ErrorCode::Busy, "query queue full").retry(20),
                );
                w.session.finish(w.id);
                return;
            }
            if is_search(w.method) {
                let mut keep = VecDeque::with_capacity(q.len());
                for x in q.drain(..) {
                    if is_search(x.method) && x.session.id == w.session.id {
                        cancelled.push(x);
                    } else {
                        keep.push_back(x);
                    }
                }
                *q = keep;
            }
            q.push_back(w);
        }
        self.cv.notify_one();
        for x in cancelled {
            let meta = shared.meta(&x.session);
            reply_error(
                &x.conn,
                x.id,
                x.method.class,
                meta,
                &RpcError::new(ErrorCode::Cancelled, "superseded by a newer search"),
            );
            x.session.finish(x.id);
        }
    }

    fn worker(&self, shared: &Arc<Shared>) {
        loop {
            let w = {
                let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if self.stop.load(Ordering::Acquire) {
                        return;
                    }
                    if let Some(w) = q.pop_front() {
                        break w;
                    }
                    q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            };
            self.run(shared, w);
        }
    }

    fn run(&self, shared: &Arc<Shared>, w: Work) {
        let class = w.method.class;
        let mut out = Vec::new();
        let result = if w.conn.is_closed() {
            Err(RpcError::new(ErrorCode::Cancelled, "connection closed"))
        } else if let Err(e) = w.token.check() {
            Err(super::table::store_error(e))
        } else {
            match (shared.table.get(w.method.name), gd_proto::decode_request(&w.payload)) {
                (Some(h), Ok(req)) => {
                    let cx = RequestCx::new(
                        w.id,
                        w.method,
                        w.reply_limit,
                        w.token.clone(),
                        w.deadline,
                        shared.clone(),
                        w.session.clone(),
                    );
                    match std::panic::catch_unwind(AssertUnwindSafe(|| h(&cx, &req, &mut out))) {
                        Ok(r) => r,
                        Err(p) => {
                            self.panics.fetch_add(1, Ordering::Relaxed);
                            let msg = p
                                .downcast_ref::<&str>()
                                .map(|s| s.to_string())
                                .or_else(|| p.downcast_ref::<String>().cloned())
                                .unwrap_or_default();
                            let lid = crate::lifecycle::log::line(&format!("panic in {}: {msg}", w.method.name));
                            out.clear();
                            Err(RpcError::new(ErrorCode::Internal, format!("internal error (log id {lid})")))
                        }
                    }
                }
                (None, _) => Err(RpcError::new(
                    ErrorCode::UnknownMethod,
                    format!("{} is not available in this daemon build", w.method.name),
                )),
                (_, Err(e)) => Err(RpcError::new(ErrorCode::BadParams, e.to_string())),
            }
        };
        match result {
            Ok(()) => {
                w.conn.send(out, class == CallClass::Editor);
            }
            Err(e) => reply_error(&w.conn, w.id, class, shared.meta(&w.session), &e),
        }
        w.session.finish(w.id);
    }
}
