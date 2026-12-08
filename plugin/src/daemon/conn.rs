//! `DaemonConn` (docs/DESIGN-v3-daemon.md §4.1, §4.6, §6.0): one host `ipc` connection behind the [`Transport`]
//! seam, its [`FrameDecoder`], request ids, the flow-control credit and send queue, and dead-connection detection.
//! [`DaemonConn::read_bounded`] is the only `read` call site of the plugin and [`DaemonConn::flush`] the only `write`
//! call site; both charge the time they spend to the caller's [`IpcBudget`] (measured with the connection's monotonic
//! clock) and to the per-entry-point [`meter`].
//!
//! Rules enforced here (§6.0):
//! - **Total IPC wait per plugin call** ≤ the budget: a read never waits longer than what the budget has left.
//! - **Writes never block**: at most `max_unacked` (4 KiB) bytes are written beyond the newest `Ack`; the rest waits in
//!   the send queue (≤ 1 MiB) for later calls. Frames are split at any byte (the daemon acks partial frames every
//!   2 KiB). Editor requests (≤ 2 KiB) are written only when they fit the credit at once (else *unknown*).
//! - **IPC pressure** ([`pressure`], gate G3-4): reads that overshoot their timeout switch editor calls and ticks to
//!   reading only what has arrived, without waiting.
//! - **Dead connection** (rule 5): a failed or cancelled `write`; a read error other than `cancelled`; a framing error;
//!   two reads with a timeout ≥ 5 ms that return empty in < 1 ms (presumed EOF: [`DaemonConn::suspect_eof`], confirmed
//!   by the client's `ping`). A cancelled **read** keeps the connection.

use super::sys::Transport;
use gd_proto::frame::{Frame, FrameDecoder, FrameKind, MAX_FRAME};
use openidea_plugin::Error;
use std::collections::VecDeque;

/// Unacknowledged bytes allowed before the daemon's `hello` reply says otherwise (§4.6).
pub const DEFAULT_MAX_UNACKED: u64 = 4096;
/// Smallest credit accepted from `hello` (the daemon's partial-frame ack interval, §4.6).
pub const MIN_MAX_UNACKED: u64 = 2048;
/// Largest editor-class request (§4.6).
pub const MAX_EDITOR_REQUEST: usize = 2048;
/// Send queue cap per connection (§6.7).
pub const MAX_QUEUE: usize = 1 << 20;
/// Bytes asked from one `read` at least (the host allocates `min(max_bytes, 1 MiB)` per read, §4.1).
pub const READ_CHUNK: usize = 16 * 1024;
/// A read with at least this timeout that returns empty faster than [`FAST_EMPTY_US`] counts towards presumed EOF.
pub const EOF_PROBE_TIMEOUT_MS: u32 = 5;
/// "Returned empty in < 1 ms".
pub const FAST_EMPTY_US: u64 = 1000;

/// The IPC wait one plugin call may still spend (§6.0 rule 1), measured in µs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcBudget {
    limit_us: u64,
    spent_us: u64,
}

impl IpcBudget {
    /// A budget of `ms` milliseconds.
    pub const fn ms(ms: u32) -> Self {
        IpcBudget { limit_us: ms as u64 * 1000, spent_us: 0 }
    }
    /// Editor providers: 8 ms, fixed (§4.5).
    pub const fn editor() -> Self {
        Self::ms(8)
    }
    /// Ticks, event handlers, exports, non-search providers: 10 ms (D25).
    pub const fn tick() -> Self {
        Self::ms(10)
    }
    /// User commands and view render/detail: 1 s.
    pub const fn command() -> Self {
        Self::ms(1000)
    }
    /// The client wait of a call class (§4.5).
    pub const fn of_class(c: gd_proto::CallClass) -> Self {
        Self::ms(c.budget().client_wait_ms)
    }
    /// No waiting at all (reads with timeout 0 still cost their syscall).
    pub const fn none() -> Self {
        Self::ms(0)
    }
    /// µs spent so far.
    pub fn spent_us(&self) -> u64 {
        self.spent_us
    }
    /// The limit in µs.
    pub fn limit_us(&self) -> u64 {
        self.limit_us
    }
    /// Whole milliseconds left (what a read may still wait).
    pub fn left_ms(&self) -> u32 {
        u32::try_from(self.limit_us.saturating_sub(self.spent_us) / 1000).unwrap_or(u32::MAX)
    }
    /// Nothing left to wait.
    pub fn exhausted(&self) -> bool {
        self.left_ms() == 0
    }
    /// Charges `us`.
    pub fn charge(&mut self, us: u64) {
        self.spent_us = self.spent_us.saturating_add(us);
        meter::charge(us);
    }
}

/// Per-entry-point IPC wait recording (§13.2 "MockHost records the IPC wait of every entry point"). Every hook of the
/// daemon client opens an [`meter::Entry`]; every IPC operation charges its measured time. The largest total per entry
/// point is kept for assertions.
pub mod meter {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Meter {
        depth: u32,
        current: u64,
        entry: &'static str,
        max: BTreeMap<&'static str, u64>,
        calls: BTreeMap<&'static str, u64>,
    }

    thread_local! {
        static METER: RefCell<Meter> = RefCell::new(Meter::default());
    }

    /// An open entry point; recorded when dropped.
    pub struct Entry {
        _private: (),
    }

    /// Opens entry point `name` (nested entries are charged to the outermost one).
    pub fn enter(name: &'static str) -> Entry {
        METER.with(|m| {
            let mut m = m.borrow_mut();
            if m.depth == 0 {
                m.current = 0;
                m.entry = name;
            }
            m.depth += 1;
        });
        Entry { _private: () }
    }

    impl Drop for Entry {
        fn drop(&mut self) {
            METER.with(|m| {
                let mut m = m.borrow_mut();
                m.depth = m.depth.saturating_sub(1);
                if m.depth == 0 {
                    let (entry, cur) = (m.entry, m.current);
                    let slot = m.max.entry(entry).or_insert(0);
                    *slot = (*slot).max(cur);
                    *m.calls.entry(entry).or_insert(0) += 1;
                }
            });
        }
    }

    /// Charges `us` of IPC wait to the open entry point.
    pub fn charge(us: u64) {
        METER.with(|m| {
            let mut m = m.borrow_mut();
            m.current = m.current.saturating_add(us);
        });
    }

    /// Largest IPC wait (µs) of one call per entry point, and the number of calls.
    pub fn report() -> BTreeMap<&'static str, (u64, u64)> {
        METER.with(|m| {
            let m = m.borrow();
            m.max.iter().map(|(k, v)| (*k, (*v, m.calls.get(k).copied().unwrap_or(0)))).collect()
        })
    }

    /// Forgets everything recorded.
    pub fn reset() {
        METER.with(|m| *m.borrow_mut() = Meter::default());
    }
}

/// Host IPC latency (gate G3-4). The host answers `read(max, timeout)` on a shared async runtime: under CPU load
/// (Bazel analysis at R1M) waking the plugin's thread takes far longer than the timeout — reads with an 8 ms timeout
/// were seen to return after 40–80 ms, reads with timeout 0 after up to 30 ms. Each such read holds the instance's
/// single call queue, and the provider calls queued behind it miss the host's 50 ms soft deadline. When a read or
/// write overshoots its timeout by more than [`pressure::OVERSHOOT_US`], the plugin is *under pressure* for
/// [`pressure::HOLD_US`]: editor calls make no blocking RPC (cache or *unknown*, the reply fills the cache for the next
/// call), and ticks read only what has arrived (no waits).
pub mod pressure {
    use std::cell::Cell;

    /// Overshoot beyond a read's timeout that marks pressure.
    pub const OVERSHOOT_US: u64 = 4_000;
    /// How long pressure lasts after the last overshoot (overshoots come in bursts while Bazel analyses; a shorter
    /// hold paid the next burst's first overshoot in a blocking editor wait, 17–63 ms, every few seconds at R1M).
    pub const HOLD_US: u64 = 30_000_000;

    thread_local! {
        /// Pressure lasts until this time (connection clock, µs; 0 = none seen).
        static UNTIL_US: Cell<u64> = const { Cell::new(0) };
        /// Overshooting IPC operations seen (tests, diagnostics).
        static SEEN: Cell<u64> = const { Cell::new(0) };
        /// Test seam: `false` ignores pressure (the behaviour before gate G3-4, for before/after comparisons).
        static ENABLED: Cell<bool> = const { Cell::new(true) };
    }

    /// Records one host IPC operation of `timeout_ms` that took `took_us`, ending at `now_us`.
    pub fn note(timeout_ms: u32, took_us: u64, now_us: u64) {
        if took_us > u64::from(timeout_ms) * 1000 + OVERSHOOT_US {
            UNTIL_US.with(|u| u.set(now_us.saturating_add(HOLD_US)));
            SEEN.with(|s| s.set(s.get() + 1));
        }
    }

    /// Whether the plugin is under pressure at `now_us`.
    pub fn active(now_us: u64) -> bool {
        ENABLED.with(Cell::get) && UNTIL_US.with(|u| now_us < u.get())
    }

    /// Test seam: whether pressure changes anything (default `true`).
    #[cfg(test)]
    pub fn set_enabled(on: bool) {
        ENABLED.with(|e| e.set(on));
    }

    /// Whether the read-saving rules of gate G3-4 apply (always, except in before/after comparisons of tests).
    pub fn rules() -> bool {
        ENABLED.with(Cell::get)
    }

    /// Overshooting operations seen so far.
    pub fn seen() -> u64 {
        SEEN.with(Cell::get)
    }

    /// Forgets the pressure state (tests).
    pub fn reset() {
        UNTIL_US.with(|u| u.set(0));
        SEEN.with(|s| s.set(0));
    }
}

/// Why a connection is dead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dead {
    /// A `write` failed (incl. `cancelled`: a partial frame may be on the wire).
    Write(String),
    /// A `read` failed (not `cancelled`).
    Read(String),
    /// Bad magic/kind/length from the daemon.
    Framing(String),
    /// EOF confirmed (presumed EOF and the confirming `ping` failed or stayed unanswered).
    Eof,
    /// The daemon stopped answering (overdue requests and an unanswered `ping`).
    Unresponsive,
    /// Closed by the plugin.
    Closed,
}

/// Outcome of one bounded read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOutcome {
    /// Bytes arrived (count).
    Data(usize),
    /// Nothing within the timeout (or EOF; see [`DaemonConn::suspect_eof`]).
    Empty,
    /// The host cancelled the read (typing superseded the call); the connection is kept.
    Cancelled,
    /// The connection is dead.
    Dead,
}

/// One connection to a daemon.
pub struct DaemonConn {
    t: Box<dyn Transport>,
    dec: FrameDecoder,
    next_id: u64,
    /// Bytes written in total.
    written: u64,
    /// Newest `Ack` (bytes the daemon consumed).
    acked: u64,
    max_unacked: u64,
    queue: VecDeque<Vec<u8>>,
    /// Bytes of `queue.front()` already written.
    head_off: usize,
    queued: usize,
    dead: Option<Dead>,
    fast_empty: u32,
    /// Bytes read in total.
    received: u64,
}

impl std::fmt::Debug for DaemonConn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonConn")
            .field("written", &self.written)
            .field("acked", &self.acked)
            .field("queued", &self.queued)
            .field("dead", &self.dead)
            .finish()
    }
}

impl DaemonConn {
    /// A fresh connection over `t`.
    pub fn new(t: Box<dyn Transport>) -> Self {
        DaemonConn {
            t,
            dec: FrameDecoder::new(MAX_FRAME),
            next_id: 1,
            written: 0,
            acked: 0,
            max_unacked: DEFAULT_MAX_UNACKED,
            queue: VecDeque::new(),
            head_off: 0,
            queued: 0,
            dead: None,
            fast_empty: 0,
            received: 0,
        }
    }

    /// The next request id.
    pub fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// The connection's monotonic clock (µs).
    pub fn now_us(&self) -> u64 {
        self.t.now_us()
    }

    /// Sets the credit from `hello` (`WireLimits::max_unacked`; 0 = keep the default). Clamped to
    /// [`MIN_MAX_UNACKED`]`..=`[`DEFAULT_MAX_UNACKED`]: the daemon acks partial frames every 2 KiB, so a smaller
    /// credit could stall, and §6.0 keeps unacknowledged bytes ≤ 4 KiB whatever the daemon offers (a larger credit
    /// could block a write once the socket buffer is full, and a blocked write traps the instance).
    pub fn set_max_unacked(&mut self, n: u32) {
        if n > 0 {
            self.max_unacked = u64::from(n).clamp(MIN_MAX_UNACKED, DEFAULT_MAX_UNACKED);
        }
    }

    /// Why the connection is dead, if it is.
    pub fn dead(&self) -> Option<&Dead> {
        self.dead.as_ref()
    }

    /// Marks the connection dead (the client's EOF/unresponsive rules) and closes it.
    pub fn kill(&mut self, why: Dead) {
        if self.dead.is_none() {
            self.dead = Some(why);
        }
        self.t.close();
        self.queue.clear();
        self.queued = 0;
        self.head_off = 0;
    }

    /// Two fast empty reads with a real timeout: presumed EOF (§6.0 rule 5); the client confirms with a `ping`.
    pub fn suspect_eof(&self) -> bool {
        self.fast_empty >= 2
    }

    /// Bytes written beyond the newest `Ack`.
    pub fn unacked(&self) -> u64 {
        self.written.saturating_sub(self.acked)
    }

    /// Credit left (bytes that may be written now).
    pub fn credit(&self) -> u64 {
        self.max_unacked.saturating_sub(self.unacked())
    }

    /// Bytes waiting in the send queue.
    pub fn queued(&self) -> usize {
        self.queued
    }

    /// Bytes written in total.
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Stream offset just after everything written or queued so far (a request is on the wire once
    /// [`DaemonConn::written`] reaches the offset its frame ended at).
    pub fn stream_end(&self) -> u64 {
        self.written + self.queued as u64
    }

    /// Bytes buffered in the decoder (partial or unconsumed frames).
    pub fn buffered(&self) -> usize {
        self.dec.buffered()
    }

    /// Bytes read in total.
    pub fn received(&self) -> u64 {
        self.received
    }

    /// Whether host IPC on this thread is under pressure now ([`pressure`]).
    pub fn under_pressure(&self) -> bool {
        pressure::active(self.t.now_us())
    }

    /// Appends a whole frame to the send queue (`false` when the queue is full or the connection dead).
    pub fn enqueue(&mut self, frame: Vec<u8>) -> bool {
        if self.dead.is_some() || self.queued + frame.len() > MAX_QUEUE {
            return false;
        }
        self.queued += frame.len();
        self.queue.push_back(frame);
        true
    }

    /// Writes an editor request at once if the queue is empty and it fits the credit (§4.6); `false` = not sent (the
    /// provider answers *unknown*).
    pub fn send_now(&mut self, frame: Vec<u8>, budget: &mut IpcBudget) -> bool {
        if self.dead.is_some()
            || !self.queue.is_empty()
            || frame.len() > MAX_EDITOR_REQUEST
            || frame.len() as u64 > self.credit()
        {
            return false;
        }
        self.write_raw(&frame, budget)
    }

    fn write_raw(&mut self, bytes: &[u8], budget: &mut IpcBudget) -> bool {
        let _s = crate::prof::span("ipc.write");
        let start = self.t.now_us();
        let r = self.t.write(bytes);
        let end = self.t.now_us();
        budget.charge(end.saturating_sub(start));
        pressure::note(0, end.saturating_sub(start), end);
        match r {
            Ok(()) => {
                self.written += bytes.len() as u64;
                true
            }
            Err(e) => {
                let msg = match e {
                    Error::Cancelled => "write cancelled (partial frame possible)".to_string(),
                    other => other.to_string(),
                };
                self.kill(Dead::Write(msg));
                false
            }
        }
    }

    /// Writes queued bytes as far as the credit allows (never blocks: ≤ `max_unacked` beyond the newest `Ack`).
    /// Returns whether the queue is empty afterwards.
    pub fn flush(&mut self, budget: &mut IpcBudget) -> bool {
        while self.dead.is_none() {
            let credit = usize::try_from(self.credit()).unwrap_or(usize::MAX);
            if credit == 0 {
                break;
            }
            let off = self.head_off;
            let Some(front) = self.queue.front() else { break };
            let rest = front.get(off..).unwrap_or(&[]);
            let n = rest.len().min(credit);
            let chunk: Vec<u8> = rest.get(..n).unwrap_or(&[]).to_vec();
            let whole = n == rest.len();
            if !self.write_raw(&chunk, budget) {
                break;
            }
            self.queued = self.queued.saturating_sub(n);
            if whole {
                self.queue.pop_front();
                self.head_off = 0;
            } else {
                self.head_off += n;
            }
        }
        self.queue.is_empty()
    }

    /// One read waiting at most `min(timeout_ms, budget left)`; bytes go to the decoder.
    pub fn read_bounded(&mut self, budget: &mut IpcBudget, timeout_ms: u32) -> ReadOutcome {
        if self.dead.is_some() {
            return ReadOutcome::Dead;
        }
        let timeout = timeout_ms.min(budget.left_ms());
        let max = self.dec.need().clamp(READ_CHUNK, MAX_FRAME);
        let _s = crate::prof::span(if timeout == 0 { "ipc.read0" } else { "ipc.read" });
        let start = self.t.now_us();
        let r = self.t.read(u32::try_from(max).unwrap_or(u32::MAX), timeout);
        let end = self.t.now_us();
        let took = end.saturating_sub(start);
        budget.charge(took);
        pressure::note(timeout, took, end);
        match r {
            Ok(bytes) if bytes.is_empty() => {
                if timeout >= EOF_PROBE_TIMEOUT_MS && took < FAST_EMPTY_US {
                    self.fast_empty += 1;
                } else if timeout >= EOF_PROBE_TIMEOUT_MS {
                    // The read really waited: the peer is not at EOF ("two reads … in < 1 ms" are consecutive).
                    self.fast_empty = 0;
                }
                ReadOutcome::Empty
            }
            Ok(bytes) => {
                self.fast_empty = 0;
                self.received += bytes.len() as u64;
                self.dec.push(&bytes);
                ReadOutcome::Data(bytes.len())
            }
            Err(Error::Cancelled) => ReadOutcome::Cancelled,
            Err(e) => {
                self.kill(Dead::Read(e.to_string()));
                ReadOutcome::Dead
            }
        }
    }

    /// The next complete response/event frame; `Ack` frames are consumed here (credit), and the send queue is not
    /// touched. A framing error kills the connection.
    pub fn next_frame(&mut self) -> Option<Frame> {
        loop {
            match self.dec.next_frame() {
                Ok(Some(f)) if f.header.kind == FrameKind::Ack => {
                    self.acked = self.acked.max(f.header.id).min(self.written);
                }
                Ok(Some(f)) if f.header.kind == FrameKind::Request => {} // never sent to clients; ignore
                Ok(Some(f)) => return Some(f),
                Ok(None) => return None,
                Err(e) => {
                    self.kill(Dead::Framing(e.to_string()));
                    return None;
                }
            }
        }
    }

    /// Closes the connection (the plugin's choice).
    pub fn close(&mut self) {
        self.kill(Dead::Closed);
    }
}

impl Drop for DaemonConn {
    fn drop(&mut self) {
        self.t.close();
    }
}

#[cfg(test)]
mod tests;
