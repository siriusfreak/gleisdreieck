//! One client connection (docs/DESIGN-v3-daemon.md §4.1, §4.6, §5.2): a reader thread that reads continuously
//! (the daemon never applies backpressure by not reading), decodes frames, sends `Ack` credit frames (after every
//! read that completed a frame and at least every 2 KiB of a partial one) and hands requests to the dispatcher; a
//! writer thread that writes whole frames, `Ack`s first, then editor-class replies, then everything else. A client
//! that does not read for `stall_timeout` (30 s) while the daemon has bytes for it is disconnected; so is one that
//! exceeds its rx (4 MiB) or tx (8 MiB) bound, or that sends a malformed frame.

use super::Shared;
use super::dispatch::Msg;
use gd_proto::frame::{self, Frame, FrameDecoder, FrameKind};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Ack at least every this many bytes of a partial frame (§4.6).
pub const ACK_EVERY: u64 = 2048;
/// Read buffer.
const READ_CHUNK: usize = 64 * 1024;
/// The reader re-checks `closed` this often while the peer is silent.
const READ_WAKE: Duration = Duration::from_secs(1);

#[derive(Default)]
struct TxQueue {
    ack: Option<u64>,
    hi: VecDeque<Vec<u8>>,
    lo: VecDeque<Vec<u8>>,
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
            std::thread::Builder::new().name(format!("gd-conn-w{id}")).spawn(move || c.write_loop(writer))?;
            let c = conn.clone();
            let d = dispatch.clone();
            std::thread::Builder::new().name(format!("gd-conn-r{id}")).spawn(move || c.read_loop(reader, d))?;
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
        }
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
            if editor { q.hi.push_back(bytes) } else { q.lo.push_back(bytes) }
        }
        self.cv.notify_one();
        if self.is_closed() {
            // Closed concurrently: whatever close() did not see is released here (saturating).
            self.release_tx(n);
            return false;
        }
        true
    }

    /// Queues (or updates) the cumulative `Ack`.
    fn send_ack(&self, consumed: u64) {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        q.ack = Some(consumed);
        drop(q);
        self.cv.notify_one();
    }

    fn write_loop(self: Arc<Self>, mut stream: UnixStream) {
        loop {
            let (bytes, counted) = {
                let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if self.is_closed() {
                        return;
                    }
                    if let Some(a) = q.ack.take() {
                        let mut b = Vec::with_capacity(gd_proto::HEADER_LEN);
                        frame::encode_ack(a, &mut b);
                        break (b, false);
                    }
                    if let Some(b) = q.hi.pop_front().or_else(|| q.lo.pop_front()) {
                        break (b, true);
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
            if counted {
                self.release_tx(bytes.len());
            }
            match r {
                Ok(()) => {
                    self.written.fetch_add(bytes.len() as u64, Ordering::Relaxed);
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
                        if !self.accept(f, &dispatch) {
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
            if completed || consumed - acked >= ACK_EVERY {
                self.send_ack(consumed);
                acked = consumed;
            }
        }
        self.close("eof");
        let _ = dispatch.send(Msg::Closed(self.id));
    }

    /// Charges and forwards one frame; `false` ends the connection.
    fn accept(&self, f: Frame, dispatch: &Sender<Msg>) -> bool {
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
        dispatch.send(Msg::Frame(self.id, f)).is_ok()
    }
}

/// Default write stall timeout (§4.6).
pub const STALL_TIMEOUT: Duration = Duration::from_secs(30);
