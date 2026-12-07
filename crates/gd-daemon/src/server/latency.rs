//! Daemon-side request latency (docs/DESIGN-v3-daemon.md §1.4 "editor-class request", §17.3): per call class, from
//! the dispatcher taking a request to the last byte of its reply written ("dispatch → written"), split into stages
//! (`inbox` frame read → dispatcher, outside the total; `queue` dispatcher → pool thread; `run` handler + encoding;
//! `write` reply queued → written). Lock-free bucket counters over [`gd_proto::LATENCY_BOUNDS_US`]; `status` reports
//! the totals since start ([`Latency::wire`]), the dispatcher logs a window per minute ([`Latency::take_window`])
//! with the slowest editor-class requests of that window and their stages.

use gd_proto::{CallClass, ClassLatency, LATENCY_BOUNDS_US, latency_bucket, latency_percentile_us};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const BUCKETS: usize = LATENCY_BOUNDS_US.len() + 1;
const CLASSES: usize = 9;
/// Slow editor-class requests kept per window for the log.
const SLOW_KEEP: usize = 8;
/// An editor-class request slower than this (total) is a slow sample (the 3 ms p99 budget, §1.4).
const SLOW_US: u64 = 3_000;

/// Index of a class in the tables.
pub(crate) fn class_index(c: CallClass) -> usize {
    match c {
        CallClass::Session => 0,
        CallClass::Editor => 1,
        CallClass::Interactive => 2,
        CallClass::Search => 3,
        CallClass::Export => 4,
        CallClass::Command => 5,
        CallClass::Mcp => 6,
        CallClass::Job => 7,
        CallClass::Poll => 8,
    }
}

/// Wire names of the classes, by [`class_index`].
pub(crate) const CLASS_NAMES: [&str; CLASSES] =
    ["session", "editor", "interactive", "search", "export", "command", "mcp", "job", "poll"];

fn us(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

fn clamp32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

struct Hist {
    b: [AtomicU64; BUCKETS],
    max: AtomicU64,
}

impl Hist {
    fn new() -> Hist {
        Hist { b: std::array::from_fn(|_| AtomicU64::new(0)), max: AtomicU64::new(0) }
    }

    fn record(&self, v: u64) {
        if let Some(b) = self.b.get(latency_bucket(v)) {
            b.fetch_add(1, Ordering::Relaxed);
        }
        self.max.fetch_max(v, Ordering::Relaxed);
    }

    fn counts(&self) -> [u64; BUCKETS] {
        std::array::from_fn(|i| self.b.get(i).map_or(0, |b| b.load(Ordering::Relaxed)))
    }
}

struct ClassHists {
    total: Hist,
    inbox: Hist,
    queue: Hist,
    run: Hist,
    write: Hist,
}

impl ClassHists {
    fn new() -> ClassHists {
        ClassHists { total: Hist::new(), inbox: Hist::new(), queue: Hist::new(), run: Hist::new(), write: Hist::new() }
    }
}

/// When a request passed each point of the request path.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stamp {
    pub class: CallClass,
    pub method: &'static str,
    /// The reader decoded the frame.
    pub read: Instant,
    /// The dispatcher took it.
    pub dispatched: Instant,
    /// A pool thread started it (= `dispatched` for requests the dispatcher answers itself).
    pub started: Instant,
    /// The encoded reply was queued on the connection.
    pub queued: Instant,
}

impl Stamp {
    /// A request answered on the dispatcher thread (built-ins, early errors): no pool stage.
    pub(crate) fn dispatcher(class: CallClass, method: &'static str, read: Instant, dispatched: Instant) -> Stamp {
        Stamp { class, method, read, dispatched, started: dispatched, queued: dispatched }
    }
}

/// One slow request of a window.
#[derive(Debug, Clone)]
struct Slow {
    method: &'static str,
    total: u64,
    inbox: u64,
    queue: u64,
    run: u64,
    write: u64,
}

struct Window {
    since: Instant,
    base: Vec<[u64; BUCKETS]>,
    slow: Vec<Slow>,
    /// [`Latency::writes`] at the start of the window.
    writes: ReplyWrites,
}

/// Who wrote the editor-class replies and the `Ack`s of fast-path requests (§4.5 editor fast path): every reply the
/// answering thread could not write itself waited for the connection's writer thread (a wake-up while Bazel saturates
/// the cores).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplyWrites {
    /// Editor-class replies written completely by the thread that answered them.
    pub editor_inline: u64,
    /// Editor-class replies (or their rest) left to the writer thread.
    pub editor_handoff: u64,
    /// `Ack` frames the writer thread wrote on their own.
    pub writer_acks: u64,
}

/// The latency tables of one server.
pub(crate) struct Latency {
    classes: [ClassHists; CLASSES],
    /// Requests the reader ran itself (editor fast path), for the dispatcher's per-minute request counts.
    arrivals: [AtomicU64; CLASSES],
    /// [`ReplyWrites`] counters: inline, hand-off, writer acks.
    writes: [AtomicU64; 3],
    window: Mutex<Window>,
}

impl Latency {
    pub(crate) fn new() -> Latency {
        Latency {
            classes: std::array::from_fn(|_| ClassHists::new()),
            arrivals: std::array::from_fn(|_| AtomicU64::new(0)),
            writes: std::array::from_fn(|_| AtomicU64::new(0)),
            window: Mutex::new(Window {
                since: Instant::now(),
                base: vec![[0; BUCKETS]; CLASSES],
                slow: Vec::new(),
                writes: ReplyWrites::default(),
            }),
        }
    }

    /// Counts an editor-class reply written by the thread that answered it (`true`) or left to the writer thread.
    pub(crate) fn editor_written(&self, inline: bool) {
        if let Some(c) = self.writes.get(usize::from(!inline)) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Counts an `Ack` the writer thread wrote on its own.
    pub(crate) fn writer_ack(&self) {
        if let Some(c) = self.writes.get(2) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The [`ReplyWrites`] counters since start.
    pub(crate) fn writes(&self) -> ReplyWrites {
        let at = |i: usize| self.writes.get(i).map_or(0, |c| c.load(Ordering::Relaxed));
        ReplyWrites { editor_inline: at(0), editor_handoff: at(1), writer_acks: at(2) }
    }

    /// Counts a request that does not pass the dispatcher.
    pub(crate) fn arrived(&self, c: CallClass) {
        if let Some(a) = self.arrivals.get(class_index(c)) {
            a.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The [`Latency::arrived`] counts since the previous call.
    pub(crate) fn take_arrivals(&self) -> [u64; CLASSES] {
        std::array::from_fn(|i| self.arrivals.get(i).map_or(0, |a| a.swap(0, Ordering::Relaxed)))
    }

    /// Records a request whose reply was completely written at `done`.
    pub(crate) fn record(&self, s: &Stamp, done: Instant) {
        let Some(h) = self.classes.get(class_index(s.class)) else { return };
        let total = us(done.saturating_duration_since(s.dispatched));
        let inbox = us(s.dispatched.saturating_duration_since(s.read));
        let queue = us(s.started.saturating_duration_since(s.dispatched));
        let run = us(s.queued.saturating_duration_since(s.started));
        let write = us(done.saturating_duration_since(s.queued));
        h.total.record(total);
        h.inbox.record(inbox);
        h.queue.record(queue);
        h.run.record(run);
        h.write.record(write);
        if s.class == CallClass::Editor && total > SLOW_US {
            let mut w = self.window.lock().unwrap_or_else(|e| e.into_inner());
            let slow = Slow { method: s.method, total, inbox, queue, run, write };
            if w.slow.len() < SLOW_KEEP {
                w.slow.push(slow);
            } else if let Some(min) = w.slow.iter_mut().min_by_key(|x| x.total)
                && min.total < total
            {
                *min = slow;
            }
        }
    }

    /// The totals since start (classes with requests only), for `status`.
    pub(crate) fn wire(&self) -> Vec<ClassLatency> {
        let mut out = Vec::new();
        for (i, h) in self.classes.iter().enumerate() {
            let total = h.total.counts();
            let count: u64 = total.iter().sum();
            if count == 0 {
                continue;
            }
            let over = |bound: u32| -> u64 {
                let from = LATENCY_BOUNDS_US.partition_point(|&b| b <= bound);
                total.iter().skip(from).sum()
            };
            let p99 = |x: &Hist| latency_percentile_us(&x.counts(), 99.0);
            let max = |x: &Hist| clamp32(x.max.load(Ordering::Relaxed));
            let mut buckets = total.to_vec();
            while buckets.last() == Some(&0) {
                buckets.pop();
            }
            out.push(ClassLatency {
                class: CLASS_NAMES.get(i).copied().unwrap_or("unknown").to_string(),
                count,
                p50_us: latency_percentile_us(&total, 50.0),
                p99_us: latency_percentile_us(&total, 99.0),
                max_us: max(&h.total),
                over_3ms: over(3_000),
                over_5ms: over(5_000),
                buckets,
                inbox_p99_us: p99(&h.inbox),
                inbox_max_us: max(&h.inbox),
                queue_p99_us: p99(&h.queue),
                queue_max_us: max(&h.queue),
                run_p99_us: p99(&h.run),
                run_max_us: max(&h.run),
                write_p99_us: p99(&h.write),
                write_max_us: max(&h.write),
            });
        }
        out
    }

    /// The log line of the window since the previous call (`None` when no request was answered), and starts a new
    /// window: per class count, p50/p99 and requests over 3 and 5 ms; then the slowest editor-class requests with
    /// their stages.
    pub(crate) fn take_window(&self) -> Option<String> {
        let mut w = self.window.lock().unwrap_or_else(|e| e.into_inner());
        let secs = w.since.elapsed().as_secs();
        w.since = Instant::now();
        let mut parts = Vec::new();
        for (i, h) in self.classes.iter().enumerate() {
            let now = h.total.counts();
            let Some(base) = w.base.get_mut(i) else { continue };
            let win: Vec<u64> = now.iter().zip(base.iter()).map(|(a, b)| a.saturating_sub(*b)).collect();
            *base = now;
            let n: u64 = win.iter().sum();
            if n == 0 {
                continue;
            }
            let over = |bound: u32| -> u64 {
                let from = LATENCY_BOUNDS_US.partition_point(|&b| b <= bound);
                win.iter().skip(from).sum()
            };
            parts.push(format!(
                "{} n={n} p50≤{} p99≤{} >3ms={} >5ms={}",
                CLASS_NAMES.get(i).copied().unwrap_or("?"),
                ms(latency_percentile_us(&win, 50.0)),
                ms(latency_percentile_us(&win, 99.0)),
                over(3_000),
                over(5_000)
            ));
        }
        let mut slow = std::mem::take(&mut w.slow);
        let writes = self.writes();
        let prev = std::mem::replace(&mut w.writes, writes);
        drop(w);
        if parts.is_empty() {
            return None;
        }
        let mut line = format!("latency ({secs} s): {}", parts.join("; "));
        let handoff = writes.editor_handoff.saturating_sub(prev.editor_handoff);
        if handoff > 0 {
            line.push_str(&format!(
                "; editor replies via the writer thread {handoff} of {}",
                handoff + writes.editor_inline.saturating_sub(prev.editor_inline)
            ));
        }
        slow.sort_by_key(|s| std::cmp::Reverse(s.total));
        for s in &slow {
            line.push_str(&format!(
                "\n  slow {} {:.2} ms: inbox {:.2} queue {:.2} run {:.2} write {:.2}",
                s.method,
                s.total as f64 / 1000.0,
                s.inbox as f64 / 1000.0,
                s.queue as f64 / 1000.0,
                s.run as f64 / 1000.0,
                s.write as f64 / 1000.0
            ));
        }
        Some(line)
    }
}

fn ms(us: u32) -> String {
    if us == u32::MAX { "inf".into() } else { format!("{:.2}ms", f64::from(us) / 1000.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(class: CallClass, t0: Instant, inbox: u64, queue: u64, run: u64) -> Stamp {
        let read = t0;
        let dispatched = read + Duration::from_micros(inbox);
        let started = dispatched + Duration::from_micros(queue);
        let queued = started + Duration::from_micros(run);
        Stamp { class, method: "file.owners", read, dispatched, started, queued }
    }

    #[test]
    fn stages_and_totals_are_recorded_per_class() {
        let l = Latency::new();
        let t0 = Instant::now();
        // 98 fast editor requests (0.2 ms), one at 4 ms (queue), one at 7 ms (run).
        for _ in 0..98 {
            let s = stamp(CallClass::Editor, t0, 10, 50, 100);
            l.record(&s, s.queued + Duration::from_micros(50));
        }
        let s = stamp(CallClass::Editor, t0, 10, 3_900, 50);
        l.record(&s, s.queued + Duration::from_micros(50));
        let s = stamp(CallClass::Editor, t0, 10, 50, 6_900);
        l.record(&s, s.queued + Duration::from_micros(50));
        let s = stamp(CallClass::Search, t0, 10, 10, 10);
        l.record(&s, s.queued);
        let w = l.wire();
        assert_eq!(w.len(), 2);
        let e = w.iter().find(|c| c.class == "editor").unwrap();
        assert_eq!(e.count, 100);
        assert_eq!(e.over_3ms, 2);
        assert_eq!(e.over_5ms, 1);
        assert_eq!(e.p50_us, 200);
        assert_eq!(e.p99_us, 4_000);
        assert_eq!(e.max_us, 7_000);
        assert_eq!(e.queue_max_us, 3_900);
        assert_eq!(e.run_max_us, 6_900);
        assert_eq!(e.buckets.iter().sum::<u64>(), 100);
        assert_eq!(e.buckets.len(), latency_bucket(7_000) + 1, "trailing zero buckets are trimmed");
        let line = l.take_window().unwrap();
        assert!(line.contains("editor n=100") && line.contains(">3ms=2 >5ms=1"), "{line}");
        assert!(line.contains("slow file.owners 7.00 ms") && line.contains("run 6.90"), "{line}");
        // A new window starts empty; the totals stay.
        assert!(l.take_window().is_none());
        assert_eq!(l.wire().iter().find(|c| c.class == "editor").unwrap().count, 100);
    }

    #[test]
    fn only_the_slowest_editor_requests_are_kept() {
        let l = Latency::new();
        let t0 = Instant::now();
        for i in 0..20u64 {
            let s = stamp(CallClass::Editor, t0, 0, 0, 4_000 + i * 100);
            l.record(&s, s.queued);
        }
        let line = l.take_window().unwrap();
        assert_eq!(line.matches("\n  slow ").count(), SLOW_KEEP);
        assert!(line.contains("5.90 ms") && !line.contains("4.00 ms"), "{line}");
    }
}
