//! Wall time of plugin calls (gate G3-4: late editor results). The instance has one thread, and the host queues every
//! call behind the running one, so a long tick, event or render delays the next provider call past the host's 50 ms
//! soft deadline. Every SDK entry point opens an [`entry`]; long steps inside it open a [`span`]. A call that takes
//! [`LOG_CALL_MS`] or longer is logged once with its spans (`gleisdreieck: slow call …`), so the runtime harness can
//! name the step that held the queue, and with its split (gate G4-1): `ipc=` the time spent in host IPC operations
//! (`ipc.*` spans: reads, waits for the daemon, writes) and `other=` the rest of the call — the plugin's own work plus
//! any time the host thread was descheduled inside the call (WASI has no thread CPU clock to tell those apart).
//!
//! Every [`SUMMARY_US`] a summary line lists each entry point's count, total and longest time and the busiest spans
//! (`gleisdreieck: prof …`): the share of the queue the plugin itself held. Both lines are `debug` (the runtime
//! harness logs `ide_plugin=debug`).
//!
//! Cost: one monotonic clock read per entry/span boundary and a small `Vec` per slow call.

use std::cell::RefCell;

/// Calls at least this long are logged (half the host's 50 ms soft deadline: a call this long already delays the
/// next provider call by a visible share of its budget).
pub const SLOW_CALL_MS: u64 = 25;
/// Calls at least this long are logged with their spans and split (gate G4-1 asked for every call over 20 ms).
pub const LOG_CALL_MS: u64 = 20;
/// Spans kept per call (the longest ones are reported).
const MAX_SPANS: usize = 24;

#[derive(Default)]
struct Book {
    depth: u32,
    entry: &'static str,
    start_us: u64,
    spans: Vec<(&'static str, u64)>,
    /// Slow calls logged (tests).
    slow: u64,
    /// Longest call so far per entry name (µs; tests and `perf_*` probes).
    longest: Vec<(&'static str, u64)>,
    #[cfg(test)]
    last_line: Option<String>,
    /// Calls of the summary window: (entry, count, total µs, longest µs).
    agg: Vec<(&'static str, u64, u64, u64)>,
    /// Spans of the summary window: (name, count, total µs).
    span_agg: Vec<(&'static str, u64, u64)>,
    /// Start of the summary window (µs; 0 before the first call).
    window_start_us: u64,
}

/// Summary window (µs).
pub const SUMMARY_US: u64 = 10_000_000;

fn add(v: &mut Vec<(&'static str, u64, u64, u64)>, name: &'static str, us: u64) {
    match v.iter_mut().find(|x| x.0 == name) {
        Some(x) => {
            x.1 += 1;
            x.2 += us;
            x.3 = x.3.max(us);
        }
        None => v.push((name, 1, us, us)),
    }
}

thread_local! {
    static BOOK: RefCell<Book> = RefCell::new(Book::default());
}

fn now_us() -> u64 {
    crate::daemon::sys::mono_us()
}

/// An open entry point; measured when dropped.
pub struct Entry(());

thread_local! {
    /// When the last editor provider call ended (`sys::now_ms`; 0 = none yet).
    static LAST_EDITOR_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// An open editor provider entry point: measured like [`entry`], and its end marks the editor as active.
pub struct EditorEntry(Entry);

impl Drop for EditorEntry {
    fn drop(&mut self) {
        LAST_EDITOR_MS.with(|l| l.set(crate::daemon::sys::now_ms()));
    }
}

/// Opens editor provider entry point `name` (completion, hover, diagnostics, gutters, …).
pub fn editor_entry(name: &'static str) -> EditorEntry {
    EditorEntry(entry(name))
}

/// Whether no editor provider call ended within the last `ms`: work that can wait (host storage and file writes of
/// ticks) is done in such pauses, so it does not delay the next provider call (gate G3-4).
pub fn editor_quiet(ms: u64) -> bool {
    let last = LAST_EDITOR_MS.with(std::cell::Cell::get);
    last == 0 || crate::daemon::sys::now_ms().saturating_sub(last) >= ms
}

/// Marks an editor provider call as just ended (tests).
#[cfg(test)]
pub fn note_editor_call() {
    LAST_EDITOR_MS.with(|l| l.set(crate::daemon::sys::now_ms()));
}

/// Host file system calls made by the background paths of ticks (deferred storage writes, the run-config cache file;
/// gate G4-5). Tests count them and can give each a simulated cost ([`set_sim_io`]): the host's own cost is file
/// system latency (24–37 ms per storage write, 21–25 ms per cache write at R1M while the host validated its index).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SimIo {
    /// Simulated cost of one write / read (ms of real time).
    pub write_ms: u64,
    pub read_ms: u64,
    /// Writes / reads made so far.
    pub writes: u64,
    pub reads: u64,
}

#[cfg(test)]
thread_local! {
    static SIM_IO: std::cell::Cell<SimIo> = const {
        std::cell::Cell::new(SimIo { write_ms: 0, read_ms: 0, writes: 0, reads: 0 })
    };
}

/// A host storage set or file write of a tick path is about to be made.
#[inline]
pub fn host_write() {
    #[cfg(test)]
    sim(true);
}

/// A host storage get or file read of a tick path is about to be made.
#[inline]
pub fn host_read() {
    #[cfg(test)]
    sim(false);
}

#[cfg(test)]
fn sim(write: bool) {
    let mut s = SIM_IO.with(std::cell::Cell::get);
    let ms = if write {
        s.writes += 1;
        s.write_ms
    } else {
        s.reads += 1;
        s.read_ms
    };
    SIM_IO.with(|c| c.set(s));
    // A spin, not a sleep: macOS stretches short sleeps of a loaded test process (30 ms → 90–107 ms seen).
    let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    while std::time::Instant::now() < until {
        std::hint::spin_loop();
    }
}

/// Sets the simulated cost of host writes and reads and zeroes the counters (tests).
#[cfg(test)]
pub fn set_sim_io(write_ms: u64, read_ms: u64) {
    SIM_IO.with(|c| c.set(SimIo { write_ms, read_ms, writes: 0, reads: 0 }));
}

/// The counters of [`host_write`] / [`host_read`] (tests).
#[cfg(test)]
pub fn sim_io() -> SimIo {
    SIM_IO.with(std::cell::Cell::get)
}

/// Opens SDK entry point `name` (nested entries count towards the outermost one).
pub fn entry(name: &'static str) -> Entry {
    BOOK.with(|b| {
        let mut b = b.borrow_mut();
        if b.depth == 0 {
            b.entry = name;
            b.start_us = now_us();
            b.spans.clear();
        }
        b.depth += 1;
    });
    Entry(())
}

impl Drop for Entry {
    fn drop(&mut self) {
        let lines = BOOK.with(|b| {
            let mut b = b.borrow_mut();
            b.depth = b.depth.saturating_sub(1);
            if b.depth > 0 {
                return [None, None];
            }
            let now = now_us();
            let took = now.saturating_sub(b.start_us);
            let name = b.entry;
            add(&mut b.agg, name, took);
            match b.longest.iter_mut().find(|(n, _)| *n == name) {
                Some((_, v)) => *v = (*v).max(took),
                None => b.longest.push((name, took)),
            }
            let summary = summary_line(&mut b, now);
            if took < LOG_CALL_MS * 1000 {
                return [summary, None];
            }
            b.slow += 1;
            let mut spans = std::mem::take(&mut b.spans);
            // `ipc.*` spans are leaves (never nested in each other): their sum is the call's IPC time.
            let ipc: u64 = spans.iter().filter(|(n, _)| n.starts_with("ipc.")).map(|(_, us)| *us).sum();
            spans.sort_by_key(|x| std::cmp::Reverse(x.1));
            let parts: Vec<String> = spans.iter().take(8).map(|(n, us)| format!("{n}={}", ms(*us))).collect();
            let line = format!(
                "gleisdreieck: slow call {name} {} ms [{}] split ipc={} other={}",
                ms(took),
                parts.join(" "),
                ms(ipc),
                ms(took.saturating_sub(ipc))
            );
            #[cfg(test)]
            {
                b.last_line = Some(line.clone());
            }
            [summary, Some(line)]
        });
        for line in lines.into_iter().flatten() {
            log(&line);
        }
    }
}

fn ms(us: u64) -> String {
    format!("{:.1}", us as f64 / 1000.0)
}

/// The summary of the window that ends at `now` (`None` while it is shorter than [`SUMMARY_US`]).
fn summary_line(b: &mut Book, now: u64) -> Option<String> {
    if b.window_start_us == 0 {
        b.window_start_us = now;
        return None;
    }
    let span = now.saturating_sub(b.window_start_us);
    if span < SUMMARY_US {
        return None;
    }
    b.window_start_us = now;
    let mut calls = std::mem::take(&mut b.agg);
    calls.sort_by_key(|x| std::cmp::Reverse(x.2));
    let calls: Vec<String> =
        calls.iter().map(|(n, c, t, m)| format!("{n}:n={c},sum={},max={}", ms(*t), ms(*m))).collect();
    let mut spans = std::mem::take(&mut b.span_agg);
    spans.sort_by_key(|x| std::cmp::Reverse(x.2));
    let spans: Vec<String> = spans.iter().take(14).map(|(n, c, t)| format!("{n}:n={c},sum={}", ms(*t))).collect();
    Some(format!(
        "gleisdreieck: prof {:.1}s calls [{}] spans [{}]",
        span as f64 / 1e6,
        calls.join(" "),
        spans.join(" ")
    ))
}

#[cfg(not(test))]
fn log(line: &str) {
    openidea_plugin::host::log(openidea_plugin::LogLevel::Debug, line);
}

#[cfg(test)]
fn log(_: &str) {}

/// An open span; its time is added to the call's span of the same name when dropped.
pub struct Span {
    name: &'static str,
    start_us: u64,
}

/// Opens span `name` inside the current entry point (a no-op outside one).
pub fn span(name: &'static str) -> Span {
    Span { name, start_us: now_us() }
}

impl Drop for Span {
    fn drop(&mut self) {
        let took = now_us().saturating_sub(self.start_us);
        BOOK.with(|b| {
            let mut b = b.borrow_mut();
            if b.depth == 0 {
                return;
            }
            match b.span_agg.iter_mut().find(|x| x.0 == self.name) {
                Some(x) => {
                    x.1 += 1;
                    x.2 += took;
                }
                None => b.span_agg.push((self.name, 1, took)),
            }
            if let Some(s) = b.spans.iter_mut().find(|(n, _)| *n == self.name) {
                s.1 += took;
            } else if b.spans.len() < MAX_SPANS {
                b.spans.push((self.name, took));
            }
        });
    }
}

/// Longest call per entry name so far (µs).
pub fn longest() -> Vec<(&'static str, u64)> {
    BOOK.with(|b| b.borrow().longest.clone())
}

/// Number of slow calls logged so far.
pub fn slow_calls() -> u64 {
    BOOK.with(|b| b.borrow().slow)
}

/// Forgets everything recorded (tests).
pub fn reset() {
    BOOK.with(|b| *b.borrow_mut() = Book::default());
}

/// The last slow-call line (tests).
#[cfg(test)]
pub fn last_line() -> Option<String> {
    BOOK.with(|b| b.borrow().last_line.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_entries_count_once_and_slow_calls_name_their_spans() {
        reset();
        {
            let _e = entry("outer");
            {
                let _s = span("a");
            }
            {
                let _inner = entry("inner");
                let _s = span("a");
            }
        }
        let l = longest();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].0, "outer");
        assert_eq!(slow_calls(), 0);
        // A span outside an entry is ignored.
        drop(span("x"));
        {
            let _e = entry("tick");
            let _s = span("wait");
            std::thread::sleep(std::time::Duration::from_millis(SLOW_CALL_MS + 1));
        }
        assert_eq!(slow_calls(), 1);
        let line = last_line().unwrap();
        assert!(line.starts_with("gleisdreieck: slow call tick "), "{line}");
        assert!(line.contains("[wait="), "{line}");
        assert!(line.contains("] split ipc=0.0 other="), "{line}");
    }

    /// Gate G4-1: a call of 20 ms or more is logged with its IPC wait apart from the rest.
    #[test]
    fn calls_over_twenty_ms_log_their_ipc_split() {
        reset();
        {
            let _e = entry("gutter_actions");
            {
                let _s = span("ipc.read");
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            let _s = span("gutter.build");
            std::thread::sleep(std::time::Duration::from_millis(LOG_CALL_MS));
        }
        assert_eq!(slow_calls(), 1);
        let line = last_line().unwrap();
        let num = |key: &str| -> f64 {
            let rest = line.split(key).nth(1).unwrap();
            rest.split([' ', ']']).next().unwrap().parse().unwrap()
        };
        let (ipc, other) = (num(" ipc="), num(" other="));
        assert!(ipc >= 8.0, "{line}");
        assert!(other >= LOG_CALL_MS as f64, "{line}");
        assert!(line.starts_with("gleisdreieck: slow call gutter_actions "), "{line}");
    }
}
