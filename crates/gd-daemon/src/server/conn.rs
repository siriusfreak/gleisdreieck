//! One client connection (docs/DESIGN-v3-daemon.md §4.1, §4.6, §5.2): a reader thread that reads continuously
//! (the daemon never applies backpressure by not reading), decodes frames, sends `Ack` credit frames (after every
//! read that completed a frame and at least every 2 KiB of a partial one) and hands requests to the dispatcher; a
//! writer thread that writes whole frames, `Ack`s first, then editor-class replies, then everything else. A client
//! that does not read for `stall_timeout` (30 s) while the daemon has bytes for it is disconnected; so is one that
//! exceeds its rx (4 MiB) or tx (8 MiB) bound, or that sends a malformed frame.
//!
//! Editor fast path (§4.5, §1.4 "editor-class request p99 ≤ 3 ms", §17.3): every thread hand-off on the request path
//! costs a wake-up, and while Bazel saturates the cores each one took up to 10–15 ms (R100k/R1M T2: the handlers
//! themselves stayed ≤ 1.3 ms). So an editor-class request of an attached session is run by the reader itself (no
//! dispatcher, no pool; its handlers are bounded by the deadline, at most [`FAST_PATH_MAX_DEADLINE_MS`]) unless an
//! earlier session-changing built-in of the connection (`hello`, `root.*`, `daemon.shutdown`) is still with the
//! dispatcher. The reader runs at the highest QoS. An editor-class reply is written by the answering thread at once
//! (non-blocking `send`, together with a pending `Ack`) unless a frame is being written, a partial frame waits or an
//! earlier editor reply is queued — queued low-priority frames (events, other replies) are overtaken, as the writer
//! would; whatever the socket does not take goes to the writer thread. The `Ack` of a fast-path request is not handed
//! to the writer thread: it goes out with the reply (a woken writer writing it alone made the reply wait for the
//! writer — gate round 2, R1M T2: `write` stages of 1–3 ms). While the request runs the writer does not take that
//! `Ack` even when woken for another frame, and an inline write wakes the writer only when it left work for it (a
//! partial frame, queued frames, an unheld `Ack`, a pending close): waking it after every inline write let it take the
//! next fast-path request's `Ack` and write it alone (gate round 5, G5-3). The writer threads run at the readers' QoS
//! too: an editor reply the socket did not take, and the queue lock the fast path needs, wait for them.

use super::Shared;
use super::dispatch::{Msg, ordered_builtin};
use super::latency::Stamp;
use super::pool::{RxHold, Work, execute, reply_error};
use super::session::SessionShared;
use gd_proto::frame::{self, Frame, FrameDecoder, FrameKind};
use gd_proto::methods::MethodInfo;
use gd_proto::{CallClass, ErrorCode, RpcError};
use gd_store::CancelToken;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Ack at least every this many bytes of a partial frame (§4.6).
pub const ACK_EVERY: u64 = gd_proto::frame::ACK_EVERY as u64;
/// Read buffer.
const READ_CHUNK: usize = 64 * 1024;
/// The reader re-checks `closed` this often while the peer is silent.
const READ_WAKE: Duration = Duration::from_secs(1);
/// The editor fast path takes requests whose server deadline is at most this (the class's own is 5 ms): the reader
/// stops reading while it runs one, so a request that may run longer goes to the pool.
pub const FAST_PATH_MAX_DEADLINE_MS: u32 = 20;

/// A queued frame and, for replies, the request's path stamps (recorded once it is written).
type Queued = (Vec<u8>, Option<Stamp>);

/// The rest of a frame the fast path could write only in part: written next, before anything else.
struct Partial {
    bytes: Vec<u8>,
    /// Bytes of it charged to the tx bound (an `Ack` written along is not).
    counted: usize,
    stamp: Option<Stamp>,
}

#[derive(Default)]
struct TxQueue {
    ack: Option<u64>,
    hi: VecDeque<Queued>,
    lo: VecDeque<Queued>,
    partial: Option<Partial>,
    /// A thread is writing to the socket (the writer, or a fast-path sender).
    writing: bool,
    /// A fast-path request is running on the reader: its reply takes `ack` along, so the writer leaves it alone.
    hold_ack: bool,
}

impl TxQueue {
    /// Whether the thread that answered a request may write its reply itself now (taking the pending `Ack` along):
    /// only editor-class replies, and only when no frame is being written, no partial frame waits and no earlier
    /// editor reply is queued (replies of the class stay in order). Queued `lo` frames are overtaken — the writer
    /// would write the editor reply first, too.
    fn may_write_inline(&self, editor: bool) -> bool {
        editor && !self.writing && self.partial.is_none() && self.hi.is_empty()
    }

    /// The writer's next frame: a partial frame's rest, then an `Ack` (unless a fast-path reply will take it along),
    /// then editor replies, then the rest (`counted`: bytes charged to the tx bound; `true` = an `Ack`).
    fn next_for_writer(&mut self) -> Option<(Vec<u8>, usize, Option<Stamp>, bool)> {
        if let Some(p) = self.partial.take() {
            return Some((p.bytes, p.counted, p.stamp, false));
        }
        if !self.hold_ack
            && let Some(a) = self.ack.take()
        {
            let mut b = Vec::with_capacity(gd_proto::HEADER_LEN);
            frame::encode_ack(a, &mut b);
            return Some((b, 0, None, true));
        }
        let (b, s) = self.hi.pop_front().or_else(|| self.lo.pop_front())?;
        let n = b.len();
        Some((b, n, s, false))
    }

    /// Whether the writer thread has something to write ([`TxQueue::next_for_writer`] would return a frame).
    fn has_work_for_writer(&self) -> bool {
        self.partial.is_some() || (self.ack.is_some() && !self.hold_ack) || !self.hi.is_empty() || !self.lo.is_empty()
    }
}

/// How the reader routes a request frame.
enum Route {
    /// Run on the reader (editor fast path).
    Fast(&'static MethodInfo, Arc<SessionShared>, u32, u32),
    /// To the dispatcher; `true` = a session-changing built-in later frames must not overtake.
    Dispatch(bool),
}

/// A live connection.
pub struct Conn {
    /// Connection id (daemon-wide).
    pub id: u64,
    stream: UnixStream,
    q: Mutex<TxQueue>,
    cv: Condvar,
    closed: AtomicBool,
    /// Close once the queued frames are written (an error reply before a disconnect).
    closing: AtomicBool,
    rx: AtomicUsize,
    tx: AtomicUsize,
    written: AtomicU64,
    shared: Arc<Shared>,
    reason: Mutex<Option<String>>,
    /// The attached session (set by the dispatcher on `hello`), for the editor fast path.
    session: Mutex<Option<Arc<SessionShared>>>,
    /// Session-changing built-ins of this connection the dispatcher has not handled yet.
    ordered: AtomicUsize,
}

impl Conn {
    /// Announces an accepted (peer-checked) stream to the dispatcher, then starts its reader and writer threads.
    pub(crate) fn spawn(
        id: u64,
        stream: UnixStream,
        shared: Arc<Shared>,
        dispatch: Sender<Msg>,
    ) -> std::io::Result<Arc<Conn>> {
        let reader = stream.try_clone()?;
        // Wakes the reader of a closed connection even when the kernel does not (an fd still open in this thread
        // would keep the peer from ever seeing EOF).
        reader.set_read_timeout(Some(READ_WAKE))?;
        let writer = stream.try_clone()?;
        writer.set_write_timeout(Some(shared.limits.stall_timeout))?;
        let conn = Arc::new(Conn {
            id,
            stream,
            q: Mutex::new(TxQueue::default()),
            cv: Condvar::new(),
            closed: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            rx: AtomicUsize::new(0),
            tx: AtomicUsize::new(0),
            written: AtomicU64::new(0),
            shared: shared.clone(),
            reason: Mutex::new(None),
            session: Mutex::new(None),
            ordered: AtomicUsize::new(0),
        });
        shared.budgets.register(id, Arc::downgrade(&conn));
        // The dispatcher must know the connection before its reader can forward a frame or report EOF: the reader's
        // messages and this one come from different threads, so sending `Open` after the threads started let a
        // pipelined `hello` arrive first and be dropped (and an early `Closed` leave a dead entry behind).
        if dispatch.send(Msg::Open(conn.clone())).is_err() {
            conn.close("dispatcher gone");
            return Err(std::io::Error::other("dispatcher gone"));
        }
        let started = (|| {
            let c = conn.clone();
            std::thread::Builder::new().name(format!("gd-conn-w{id}")).spawn(move || {
                crate::sys::set_editor_qos();
                c.write_loop(writer)
            })?;
            let c = conn.clone();
            let d = dispatch.clone();
            std::thread::Builder::new().name(format!("gd-conn-r{id}")).spawn(move || {
                crate::sys::set_editor_qos();
                note_priority_cap();
                c.read_loop(reader, d)
            })?;
            Ok::<(), std::io::Error>(())
        })();
        if let Err(e) = started {
            conn.close("thread start failed");
            let _ = dispatch.send(Msg::Closed(id));
            return Err(e);
        }
        Ok(conn)
    }

    /// Closed (no more frames are sent or received).
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Why it was closed.
    pub fn close_reason(&self) -> Option<String> {
        self.reason.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// rx + tx bytes charged to this connection.
    pub fn usage(&self) -> usize {
        self.rx.load(Ordering::Relaxed) + self.tx.load(Ordering::Relaxed)
    }

    /// Bytes queued for writing.
    pub fn tx_bytes(&self) -> usize {
        self.tx.load(Ordering::Relaxed)
    }

    /// Bytes written so far.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }

    /// Closes the connection (idempotent): shuts the socket down, drops queued frames, releases its budget.
    pub fn close(&self, reason: &str) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        *self.reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason.to_string());
        if reason != "eof" {
            crate::lifecycle::log::line(&format!("conn {}: closed: {reason}", self.id));
        }
        crate::sys::shutdown_both(&self.stream);
        {
            let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
            q.hi.clear();
            q.lo.clear();
            q.ack = None;
            q.hold_ack = false;
            q.partial = None;
        }
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.release_tx(usize::MAX);
        self.release_rx(usize::MAX);
        self.shared.budgets.unregister(self.id);
        self.cv.notify_all();
    }

    /// Closes after the frames queued so far are written (bounded by the stall timeout); frames that arrive
    /// meanwhile are discarded.
    pub fn close_after_flush(&self, reason: &str) {
        *self.reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason.to_string());
        self.closing.store(true, Ordering::Release);
        self.cv.notify_all();
    }

    fn release_tx(&self, n: usize) {
        let mut taken = 0;
        let _ = self.tx.try_update(Ordering::AcqRel, Ordering::Acquire, |t| {
            taken = t.min(n);
            Some(t - taken)
        });
        self.shared.budgets.sub(taken);
    }

    /// Releases rx bytes of a frame the dispatcher has taken (no-op after `close`).
    pub(crate) fn release_rx(&self, n: usize) {
        let mut taken = 0;
        let _ = self.rx.try_update(Ordering::AcqRel, Ordering::Acquire, |t| {
            taken = t.min(n);
            Some(t - taken)
        });
        self.shared.budgets.sub(taken);
    }

    /// Queues one encoded frame. `editor` replies jump the queue at the next frame boundary. Returns `false` (and the
    /// frame is dropped) when the connection is closed or this frame breaks its tx bound.
    pub fn send(&self, bytes: Vec<u8>, editor: bool) -> bool {
        self.send_stamped(bytes, editor, None)
    }

    /// [`Conn::send`] of a reply: `stamp` (with `queued` set to now) goes to the latency tables once the frame is
    /// written (§17.3).
    pub(crate) fn send_reply(&self, bytes: Vec<u8>, editor: bool, stamp: Option<Stamp>) -> bool {
        self.send_stamped(bytes, editor, stamp.map(|s| Stamp { queued: Instant::now(), ..s }))
    }

    fn send_stamped(&self, bytes: Vec<u8>, editor: bool, stamp: Option<Stamp>) -> bool {
        if self.is_closed() {
            return false;
        }
        let n = bytes.len();
        if self.tx.load(Ordering::Acquire) + n > self.shared.budgets.limits.tx {
            self.close("tx queue exceeded (client does not read)");
            return false;
        }
        if !self.shared.budgets.reserve(n, self) {
            return false;
        }
        self.tx.fetch_add(n, Ordering::AcqRel);
        {
            let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
            if q.may_write_inline(editor) && !self.closing.load(Ordering::Acquire) {
                let ack = q.ack.take();
                q.writing = true;
                drop(q);
                return self.write_now(bytes, ack, stamp);
            }
            if editor {
                q.hi.push_back((bytes, stamp));
                self.shared.latency.editor_written(false);
            } else {
                q.lo.push_back((bytes, stamp));
            }
        }
        self.cv.notify_one();
        if self.is_closed() {
            // Closed concurrently: whatever close() did not see is released here (saturating).
            self.release_tx(n);
            return false;
        }
        true
    }

    /// The fast path's write (the caller set `writing`): `frame` (after the pending `ack`, if any) goes out on this
    /// thread as far as the socket takes it without blocking; the rest is left to the writer thread.
    fn write_now(&self, frame: Vec<u8>, ack: Option<u64>, stamp: Option<Stamp>) -> bool {
        let n = frame.len();
        let buf = match ack {
            Some(a) => {
                let mut b = Vec::with_capacity(gd_proto::HEADER_LEN + n);
                frame::encode_ack(a, &mut b);
                b.extend_from_slice(&frame);
                b
            }
            None => frame,
        };
        let head = buf.len() - n;
        let r = crate::sys::send_nowait(&self.stream, &buf);
        let done = match r {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => 0,
            Err(e) => {
                self.q.lock().unwrap_or_else(|p| p.into_inner()).writing = false;
                self.cv.notify_one();
                self.close(&format!("write: {e}"));
                return false;
            }
        };
        let sent = done.saturating_sub(head);
        self.written.fetch_add(done as u64, Ordering::Relaxed);
        self.release_tx(sent);
        let wake = {
            let mut q = self.q.lock().unwrap_or_else(|p| p.into_inner());
            q.writing = false;
            if done < buf.len() {
                let bytes = buf.get(done..).map(<[u8]>::to_vec).unwrap_or_default();
                q.partial = Some(Partial { bytes, counted: n - sent, stamp });
            }
            // Only for work this write left behind (G5-3): an unconditional wake-up let the writer take the `Ack`
            // the reader stages for its next fast-path request and write it alone.
            q.has_work_for_writer() || self.closing.load(Ordering::Acquire)
        };
        if wake {
            self.cv.notify_one();
        }
        self.shared.latency.editor_written(done == buf.len());
        if done == buf.len()
            && let Some(s) = stamp
        {
            self.shared.latency.record(&s, Instant::now());
        }
        if self.is_closed() {
            self.release_tx(n);
            return false;
        }
        true
    }

    /// Queues (or updates) the cumulative `Ack` for the writer.
    fn send_ack(&self, consumed: u64) {
        self.q.lock().unwrap_or_else(|e| e.into_inner()).ack = Some(consumed);
        self.cv.notify_one();
    }

    /// Records the cumulative `Ack` without waking the writer and holds it for the fast-path reply that follows (the
    /// writer does not take it until [`Conn::flush_ack`]).
    fn stage_ack(&self, consumed: u64) {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        q.ack = Some(consumed);
        q.hold_ack = true;
    }

    /// Releases the held `Ack` after a fast-path request and wakes the writer for it if no reply took it along (a
    /// request answered without a reply frame, or a reply handed to the writer).
    fn flush_ack(&self) {
        let pending = {
            let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
            q.hold_ack = false;
            q.ack.is_some()
        };
        if pending {
            self.cv.notify_one();
        }
    }

    fn write_loop(self: Arc<Self>, mut stream: UnixStream) {
        loop {
            let (bytes, counted, stamp) = {
                let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if self.is_closed() {
                        return;
                    }
                    if q.writing {
                        q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    if let Some((b, n, s, ack)) = q.next_for_writer() {
                        q.writing = true;
                        if ack {
                            self.shared.latency.writer_ack();
                        }
                        break (b, n, s);
                    }
                    if self.closing.load(Ordering::Acquire) {
                        drop(q);
                        let why = self.close_reason().unwrap_or_else(|| "closing".into());
                        self.close(&why);
                        return;
                    }
                    q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            };
            let r = stream.write_all(&bytes);
            self.release_tx(counted);
            self.q.lock().unwrap_or_else(|e| e.into_inner()).writing = false;
            match r {
                Ok(()) => {
                    self.written.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    if let Some(s) = stamp {
                        self.shared.latency.record(&s, Instant::now());
                    }
                }
                Err(e) => {
                    let why = if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
                        format!("client did not read for {:?}", self.shared.limits.stall_timeout)
                    } else {
                        format!("write: {e}")
                    };
                    self.close(&why);
                    return;
                }
            }
        }
    }

    fn read_loop(self: Arc<Self>, mut stream: UnixStream, dispatch: Sender<Msg>) {
        let mut buf = vec![0u8; READ_CHUNK];
        let mut dec = FrameDecoder::new(frame::MAX_FRAME);
        let (mut consumed, mut acked) = (0u64, 0u64);
        'outer: loop {
            let n = match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    if self.is_closed() {
                        break;
                    }
                    continue;
                }
                Err(_) => break,
            };
            consumed += n as u64;
            dec.push(buf.get(..n).unwrap_or_default());
            let mut completed = false;
            loop {
                match dec.next_frame() {
                    Ok(Some(f)) => {
                        completed = true;
                        if !self.accept(f, &dispatch, consumed, &mut acked) {
                            break 'outer;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        self.close(&format!("bad frame: {e}"));
                        break 'outer;
                    }
                }
            }
            if consumed > acked && (completed || consumed - acked >= ACK_EVERY) {
                self.send_ack(consumed);
                acked = consumed;
            }
        }
        self.close("eof");
        let _ = dispatch.send(Msg::Closed(self.id));
    }

    /// Charges one frame and runs it on the editor fast path or forwards it to the dispatcher; `false` ends the
    /// connection. `consumed`: bytes read so far (the `Ack` queued before a fast-path request runs).
    fn accept(self: &Arc<Self>, f: Frame, dispatch: &Sender<Msg>, consumed: u64, acked: &mut u64) -> bool {
        let read = Instant::now();
        if self.closing.load(Ordering::Acquire) {
            return true;
        }
        if f.header.kind != FrameKind::Request {
            self.close(&format!("unexpected {:?} frame from a client", f.header.kind));
            return false;
        }
        let n = f.wire_len();
        if self.rx.load(Ordering::Acquire) + n > self.shared.budgets.limits.rx {
            self.close("rx buffer exceeded");
            return false;
        }
        if !self.shared.budgets.reserve(n, self) {
            return false;
        }
        self.rx.fetch_add(n, Ordering::AcqRel);
        if self.is_closed() {
            self.release_rx(n);
            return false;
        }
        match self.route(&f) {
            Route::Fast(info, session, d, x) => {
                // The reply takes the `Ack` along (one write, no writer wake-up); `flush_ack` covers a request
                // answered without a frame.
                self.stage_ack(consumed);
                *acked = consumed;
                self.run_fast(f, n, read, info, session, d, x);
                self.flush_ack();
                true
            }
            Route::Dispatch(ordered) => {
                if ordered {
                    self.ordered.fetch_add(1, Ordering::AcqRel);
                }
                dispatch.send(Msg::Frame(self.id, f, read, ordered)).is_ok()
            }
        }
    }

    /// The dispatcher attached (`Some`) or detached a session.
    pub(crate) fn set_session(&self, s: Option<Arc<SessionShared>>) {
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    /// The dispatcher handled a session-changing built-in of this connection.
    pub(crate) fn ordered_done(&self) {
        let _ = self.ordered.try_update(Ordering::AcqRel, Ordering::Acquire, |n| Some(n.saturating_sub(1)));
    }

    fn route(&self, f: &Frame) -> Route {
        let Ok(req) = gd_proto::decode_request(&f.payload) else { return Route::Dispatch(false) };
        let info = gd_proto::compat::method_info(req.m);
        let Some(info) = info.filter(|i| i.class == CallClass::Editor && self.shared.table.contains(i.name)) else {
            return Route::Dispatch(ordered_builtin(req.m));
        };
        let ms = gd_proto::server_deadline_ms(info.class, req.d);
        if ms == 0 || ms > FAST_PATH_MAX_DEADLINE_MS || self.ordered.load(Ordering::Acquire) > 0 {
            return Route::Dispatch(false);
        }
        match self.session.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(s) => Route::Fast(info, s, req.d, req.x),
            None => Route::Dispatch(false),
        }
    }

    /// Runs an editor-class request on this (the reader) thread, as the pool would (§4.7 deadline from receipt,
    /// in-flight bound and cancellation through the session, `catch_unwind`).
    #[allow(clippy::too_many_arguments)]
    fn run_fast(
        self: &Arc<Self>,
        f: Frame,
        bytes: usize,
        read: Instant,
        info: &'static MethodInfo,
        session: Arc<SessionShared>,
        d: u32,
        x: u32,
    ) {
        self.shared.latency.arrived(info.class);
        let rx = RxHold { conn: self.clone(), bytes };
        let id = f.header.id;
        let deadline = read + Duration::from_millis(u64::from(gd_proto::server_deadline_ms(info.class, d)));
        let token = Arc::new(CancelToken::with_deadline(deadline));
        if !session.begin(id, token.clone(), self.shared.limits.max_inflight) {
            let e = RpcError::new(ErrorCode::Busy, "too many requests in flight").retry(20);
            let stamp = Stamp::dispatcher(info.class, info.name, read, read);
            reply_error(self, id, info.class, self.shared.meta(&session), &e, Some(stamp));
            return;
        }
        let work = Work {
            _rx: rx,
            conn: self.clone(),
            session,
            id,
            method: info,
            payload: f.payload,
            token,
            deadline,
            reply_limit: gd_proto::reply_limit(info.max_reply, x),
            read,
            dispatched: read,
        };
        execute(&self.shared, work);
    }
}

/// Logs once per process when the kernel caps the request threads below their QoS class (macOS: the process runs under
/// a QoS clamp inherited from a background-role ancestor, e.g. an agent harness). Then every thread — the editor fast
/// path, the indexer, Bazel's server started by this daemon — competes at the cap, and the QoS classes of S-18 order
/// nothing: latency measured in such a process says nothing about the classes (release gate round 5, G4-2).
fn note_priority_cap() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Some((cur, base, max)) = crate::sys::thread_priority()
            && max < EDITOR_PRIORITY
        {
            crate::lifecycle::log::line(&format!(
                "sched: request threads capped at priority {max} (cur {cur}, base {base}; USER_INTERACTIVE is \
                 {EDITOR_PRIORITY}): the process runs under a QoS clamp, every thread competes at that priority"
            ));
        }
    });
}

/// Mach priority of `QOS_CLASS_USER_INTERACTIVE` (the request threads' class, [`crate::sys::set_editor_qos`]).
const EDITOR_PRIORITY: i32 = 47;

/// Default write stall timeout (§4.6).
pub const STALL_TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(n: u8) -> Queued {
        (vec![n], None)
    }

    /// Gate round 2 (R1M T2, `write` stages of 1–3 ms): an editor reply is written by the answering thread although
    /// events or other replies are queued for the writer; it waits only for a frame in progress, a partial frame or an
    /// earlier editor reply.
    #[test]
    fn editor_replies_overtake_queued_low_priority_frames_inline() {
        let mut q = TxQueue::default();
        assert!(q.may_write_inline(true));
        assert!(!q.may_write_inline(false), "non-editor replies always go through the writer");
        q.lo.push_back(frame(1));
        q.ack = Some(7);
        assert!(q.may_write_inline(true), "queued events must not make the editor reply wait for the writer");
        q.writing = true;
        assert!(!q.may_write_inline(true));
        q.writing = false;
        q.partial = Some(Partial { bytes: vec![9], counted: 1, stamp: None });
        assert!(!q.may_write_inline(true), "a partial frame is finished first");
        q.partial = None;
        q.hi.push_back(frame(2));
        assert!(!q.may_write_inline(true), "editor replies stay in order");
    }

    /// G5-3: while a fast-path request runs, the writer leaves its `Ack` to the reply even when woken for other frames,
    /// and has nothing to do (no wake-up) when only that `Ack` is pending.
    #[test]
    fn a_held_ack_is_left_to_the_fast_path_reply() {
        let mut q = TxQueue { ack: Some(9), hold_ack: true, ..Default::default() };
        assert!(!q.has_work_for_writer());
        assert!(q.next_for_writer().is_none());
        q.lo.push_back(frame(1));
        assert!(q.has_work_for_writer());
        let (b, _, _, ack) = q.next_for_writer().unwrap();
        assert_eq!((b, ack), (vec![1], false));
        assert_eq!(q.ack, Some(9), "the held Ack stays for the reply");
        assert!(q.may_write_inline(true));
        q.hold_ack = false;
        assert!(q.has_work_for_writer());
        assert!(q.next_for_writer().unwrap().3);
        assert!(!q.has_work_for_writer());
    }

    /// The writer's order: a partial frame's rest, the `Ack`, editor replies, the rest.
    #[test]
    fn writer_order_is_partial_ack_editor_then_rest() {
        let mut q = TxQueue::default();
        q.lo.push_back(frame(1));
        q.hi.push_back(frame(2));
        q.ack = Some(5);
        q.partial = Some(Partial { bytes: vec![3], counted: 1, stamp: None });
        let order: Vec<(Vec<u8>, bool)> =
            std::iter::from_fn(|| q.next_for_writer()).map(|(b, _, _, ack)| (b, ack)).collect();
        let mut ack = Vec::new();
        frame::encode_ack(5, &mut ack);
        assert_eq!(order, vec![(vec![3], false), (ack, true), (vec![2], false), (vec![1], false)]);
    }
}
