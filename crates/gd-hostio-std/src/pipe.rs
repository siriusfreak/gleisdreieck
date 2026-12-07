//! One child pipe: a reader thread fills a [`StreamBuf`] that `poll` drains (tail mode drops old bytes, lossless mode
//! pauses the reader once [`Pipe::pause_at`] bytes are unread), and an optional wake-up callback.

use gd_engine::ProcId;
use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

/// Called from a reader thread after new output arrived on a stream of process `id`, and when the stream reached EOF.
/// It may be called often (once per pipe read of up to 64 KiB); it must be cheap and must not block (send on a
/// channel, set a flag). Set with [`crate::StdHostIo::set_wake`].
pub type Wake = Arc<dyn Fn(ProcId) + Send + Sync>;

/// One output event of a recorded run: (ms since spawn, stderr?, bytes).
pub type OutputEvent = (u64, bool, Vec<u8>);

/// Pipe read size of a reader thread.
pub(crate) const READ_CHUNK: usize = 64 << 10;

/// Locks a mutex, recovering the data of a poisoned one (a reader thread cannot leave it inconsistent).
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Output of one pipe, shared between its reader thread and `poll`.
#[derive(Debug, Default)]
pub(crate) struct StreamBuf {
    /// Unread bytes. A ring buffer: tail mode drops the oldest bytes and `poll` takes from the front, both without
    /// moving the rest (a `Vec` moved up to `tail_bytes` per pipe read once the tail was full).
    pub data: VecDeque<u8>,
    /// Bytes produced so far.
    pub total: u64,
    /// Bytes dropped by tail mode.
    pub dropped: u64,
    /// The pipe reached EOF (or failed).
    pub eof: bool,
    /// Milliseconds after the spawn at which EOF was seen (≈ the exit of a process that does not leak its pipes).
    pub eof_at: Option<u64>,
    /// The handle was released: the reader keeps draining the pipe until EOF (so a child that is still finishing,
    /// e.g. after SIGINT, never blocks on a full pipe) but discards what it reads.
    pub closed: bool,
}

pub(crate) struct Pipe {
    pub buf: Mutex<StreamBuf>,
    /// Signalled when `poll` drained bytes or the handle was released (wakes a paused reader).
    pub drained: Condvar,
    /// Tail mode: keep at most this many unread bytes (`None` = lossless).
    pub tail: Option<usize>,
    /// Lossless mode: stop reading while this many bytes are unread.
    pub pause_at: usize,
    pub started: Instant,
    pub events: Option<Arc<Mutex<Vec<OutputEvent>>>>,
    pub is_err: bool,
    pub wake: Option<(Wake, ProcId)>,
}

impl std::fmt::Debug for Pipe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipe")
            .field("buf", &self.buf)
            .field("tail", &self.tail)
            .field("pause_at", &self.pause_at)
            .field("is_err", &self.is_err)
            .field("wake", &self.wake.as_ref().map(|w| w.1))
            .finish_non_exhaustive()
    }
}

fn ms_since(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX)
}

impl Pipe {
    fn wake(&self) {
        if let Some((w, id)) = &self.wake {
            w(*id);
        }
    }

    /// Appends bytes read from the pipe; tail mode drops the oldest unread bytes beyond its bound. Discards them once
    /// the handle was released.
    pub fn push(&self, bytes: &[u8]) {
        {
            let mut b = lock(&self.buf);
            if b.closed {
                return;
            }
            if let Some(ev) = &self.events {
                lock(ev).push((ms_since(self.started), self.is_err, bytes.to_vec()));
            }
            b.total = b.total.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
            match self.tail {
                Some(keep) if b.data.len().saturating_add(bytes.len()) > keep => {
                    // Keep the last `keep` bytes of buffer + `bytes`; trim before appending so the buffer (and its
                    // capacity) never exceeds `keep`.
                    let drop = b.data.len().saturating_add(bytes.len()) - keep;
                    let from_buf = drop.min(b.data.len());
                    b.data.drain(..from_buf);
                    b.data.extend(bytes.get(drop - from_buf..).unwrap_or_default());
                    b.dropped = b.dropped.saturating_add(u64::try_from(drop).unwrap_or(u64::MAX));
                }
                _ => b.data.extend(bytes),
            }
        }
        self.wake();
    }

    /// Lossless backpressure: blocks the reader while the unread buffer is at its bound (until a poll drains it or
    /// the handle is released).
    pub fn wait_for_room(&self) {
        if self.tail.is_some() {
            return;
        }
        let mut b = lock(&self.buf);
        while b.data.len() >= self.pause_at && !b.closed {
            b = self.drained.wait(b).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Marks EOF.
    pub fn finish(&self) {
        let at = ms_since(self.started);
        let closed = {
            let mut b = lock(&self.buf);
            b.eof = true;
            b.eof_at = Some(at);
            b.closed
        };
        if !closed {
            self.wake();
        }
    }

    /// Released handle: frees the buffer; a paused reader resumes and discards the rest of the stream.
    pub fn close(&self) {
        {
            let mut b = lock(&self.buf);
            b.closed = true;
            b.data = VecDeque::new();
        }
        self.drained.notify_all();
    }
}

/// Starts the reader thread of one pipe.
pub(crate) fn spawn_reader(mut r: impl Read + Send + 'static, pipe: Arc<Pipe>) {
    std::thread::spawn(move || {
        let mut buf = vec![0u8; READ_CHUNK];
        loop {
            pipe.wait_for_room();
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => pipe.push(buf.get(..n).unwrap_or_default()),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        pipe.finish();
    });
}

/// Takes at most `max` bytes from the front of `data` as text, cut on a UTF-8 boundary. An incomplete trailing
/// sequence stays in `data` until more bytes (or EOF) arrive, even when invalid bytes precede it; invalid bytes become
/// U+FFFD.
pub(crate) fn take_text(data: &mut VecDeque<u8>, max: usize, eof: bool) -> String {
    let len = data.len();
    let n = len.min(max);
    let (text, cut) = {
        let head = data.make_contiguous().get(..n).unwrap_or_default();
        let cut = if eof && n == len { n } else { n - incomplete_tail(head) };
        (String::from_utf8_lossy(head.get(..cut).unwrap_or_default()).into_owned(), cut)
    };
    data.drain(..cut);
    text
}

/// Length of a UTF-8 sequence at the end of `b` that more bytes could still complete (0 when `b` ends on a boundary).
pub fn incomplete_tail(b: &[u8]) -> usize {
    for back in 1..=b.len().min(3) {
        let Some(&c) = b.get(b.len() - back) else { break };
        if c & 0xC0 == 0x80 {
            continue; // continuation byte: its lead byte is further back
        }
        let need = match c {
            0xF0.. => 4,
            0xE0.. => 3,
            0xC0.. => 2,
            _ => 1,
        };
        return if need > back { back } else { 0 };
    }
    0
}
