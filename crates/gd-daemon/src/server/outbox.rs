//! Per-session event outbox (docs/DESIGN-v3-daemon.md §4.4): monotonically increasing `seq`, coalescing that keeps
//! the outbox small and slow clients cheap, bounds per session (4 MiB / 10 000 events) and shedding for the global
//! budget (32 MiB, E-27): the oldest coalescible events go first, then the oldest of any kind, and one
//! `Overflow{dropped}` is appended so the client re-fetches `status` and `diagnostics.get`.
//!
//! Coalescing rules (undelivered events only):
//! - `Status` per root: only the newest is kept.
//! - `JobProgress` per job: newest kept.
//! - `Output` per job: appended up to 64 KiB pending, then the last pending one is marked `truncated` and further
//!   text is dropped (the full text stays in the job log).
//! - `Diagnostics` with `replace: true` (first part) drops earlier undelivered parts of the same (root, set).
//! - `IndexChanged`: merged (union of package lists; > 1000 packages → `All`).
//! - `Overflow`: merged (sum of `dropped`).

use gd_proto::{ChangeScope, Event, EventFrame, EventsPage};
use serde_json::value::RawValue;
use std::collections::{BTreeSet, VecDeque};

/// Pending `Output` text per job before truncation.
pub const OUTPUT_PENDING_MAX: usize = 64 * 1024;
/// `IndexChanged` package lists longer than this become `All`.
pub const INDEX_CHANGED_MAX: usize = 1000;
/// JSON overhead per item in a page (comma).
const ITEM_OVERHEAD: usize = 1;
/// Page envelope (`{"events":[],"next":…,"more":false,"reset":false}`).
const PAGE_OVERHEAD: usize = 80;

struct Item {
    seq: u64,
    frame: EventFrame,
    raw: Box<RawValue>,
}

impl Item {
    fn size(&self) -> usize {
        self.raw.get().len()
    }

    fn coalescible(&self) -> bool {
        matches!(
            self.frame.ev,
            Event::Status { .. }
                | Event::JobProgress { .. }
                | Event::Output { .. }
                | Event::Diagnostics { .. }
                | Event::IndexChanged { .. }
        )
    }
}

fn raw(frame: &EventFrame) -> Box<RawValue> {
    frame.to_raw().unwrap_or_else(|_| {
        // Events are plain data; serialisation cannot fail. Keep the seq so the client still acknowledges it.
        serde_json::value::to_raw_value(&serde_json::json!({ "seq": frame.seq }))
            .unwrap_or_else(|_| RawValue::NULL.to_owned())
    })
}

/// One session's outbox.
pub struct Outbox {
    items: VecDeque<Item>,
    bytes: usize,
    next_seq: u64,
    /// Events dropped by shedding (statistics).
    pub dropped_total: u64,
}

impl Default for Outbox {
    fn default() -> Self {
        Outbox::new()
    }
}

/// Result of [`Outbox::push`]: the new seq and the change of the outbox size in bytes (may be negative).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pushed {
    /// Seq of the appended (or merged) event; 0 when the event was dropped (truncated output).
    pub seq: u64,
    /// Byte delta.
    pub delta: isize,
}

impl Outbox {
    /// An empty outbox whose first event gets seq 1.
    pub fn new() -> Outbox {
        Outbox { items: VecDeque::new(), bytes: 0, next_seq: 1, dropped_total: 0 }
    }

    /// Bytes held.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Events held.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// No events held.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Newest seq ever assigned (0 = none).
    pub fn last_seq(&self) -> u64 {
        self.next_seq - 1
    }

    /// The oldest held seq.
    pub fn first_seq(&self) -> Option<u64> {
        self.items.front().map(|i| i.seq)
    }

    fn remove_where(&mut self, mut pred: impl FnMut(&Item) -> bool) -> usize {
        let before = self.bytes;
        let mut kept = VecDeque::with_capacity(self.items.len());
        for it in self.items.drain(..) {
            if pred(&it) {
                self.bytes -= it.size();
            } else {
                kept.push_back(it);
            }
        }
        self.items = kept;
        before - self.bytes
    }

    fn append(&mut self, root: Option<String>, ev: Event) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        let frame = EventFrame { seq, root, ev };
        let raw = raw(&frame);
        self.bytes += raw.get().len();
        self.items.push_back(Item { seq, frame, raw });
        seq
    }

    /// Appends `ev` (for `root`), applying the coalescing rules.
    pub fn push(&mut self, root: Option<String>, ev: Event) -> Pushed {
        let before = self.bytes as isize;
        let seq = match ev {
            Event::Status { .. } => {
                self.remove_where(|i| matches!(i.frame.ev, Event::Status { .. }) && i.frame.root == root);
                self.append(root, ev)
            }
            Event::JobProgress { job, .. } => {
                self.remove_where(|i| matches!(i.frame.ev, Event::JobProgress { job: j, .. } if j == job));
                self.append(root, ev)
            }
            Event::Output { channel, job, text, truncated } => {
                let pending: usize = self
                    .items
                    .iter()
                    .filter_map(|i| match &i.frame.ev {
                        Event::Output { job: j, text, .. } if *j == job => Some(text.len()),
                        _ => None,
                    })
                    .sum();
                if job.is_some() && pending + text.len() > OUTPUT_PENDING_MAX {
                    self.truncate_output(job);
                    0
                } else {
                    self.append(root, Event::Output { channel, job, text, truncated })
                }
            }
            Event::Diagnostics { set, files, replace, part, parts } => {
                if replace && part == 0 {
                    self.remove_where(|i| {
                        matches!(i.frame.ev, Event::Diagnostics { set: s, .. } if s == set) && i.frame.root == root
                    });
                }
                self.append(root, Event::Diagnostics { set, files, replace, part, parts })
            }
            Event::IndexChanged { generation, scope } => {
                let mut merged_gen = generation;
                let mut scope = scope;
                let old: Vec<(u64, ChangeScope)> = self
                    .items
                    .iter()
                    .filter_map(|i| match &i.frame.ev {
                        Event::IndexChanged { generation, scope } if i.frame.root == root => {
                            Some((*generation, scope.clone()))
                        }
                        _ => None,
                    })
                    .collect();
                for (g, s) in old {
                    merged_gen = merged_gen.max(g);
                    scope = merge_scope(s, scope);
                }
                self.remove_where(|i| matches!(i.frame.ev, Event::IndexChanged { .. }) && i.frame.root == root);
                self.append(root, Event::IndexChanged { generation: merged_gen, scope })
            }
            Event::Overflow { dropped } => self.add_overflow(dropped),
            ev => self.append(root, ev),
        };
        Pushed { seq, delta: self.bytes as isize - before }
    }

    /// Marks the newest pending `Output` of `job` truncated (its text stays).
    fn truncate_output(&mut self, job: Option<u64>) {
        if let Some(it) =
            self.items.iter_mut().rev().find(|i| matches!(i.frame.ev, Event::Output { job: j, .. } if j == job))
            && let Event::Output { truncated, .. } = &mut it.frame.ev
            && !*truncated
        {
            *truncated = true;
            let old = it.size();
            it.raw = raw(&it.frame);
            self.bytes = self.bytes - old + it.size();
        }
    }

    fn add_overflow(&mut self, dropped: u64) -> u64 {
        let mut total = dropped;
        for i in &self.items {
            if let Event::Overflow { dropped } = i.frame.ev {
                total += dropped;
            }
        }
        self.remove_where(|i| matches!(i.frame.ev, Event::Overflow { .. }));
        self.append(None, Event::Overflow { dropped: total })
    }

    /// Acknowledges everything ≤ `after`; returns the bytes freed.
    pub fn ack(&mut self, after: u64) -> usize {
        let mut freed = 0;
        while self.items.front().is_some_and(|i| i.seq <= after) {
            if let Some(i) = self.items.pop_front() {
                freed += i.size();
            }
        }
        self.bytes -= freed;
        freed
    }

    /// Events after `after`, at most `max_bytes` of JSON (at least one event when any is pending, so a page always
    /// progresses; an event larger than `max_bytes` is still sent alone).
    pub fn page(&self, after: u64, max_bytes: usize) -> EventsPage {
        let mut page = EventsPage { next: after, ..Default::default() };
        let mut size = PAGE_OVERHEAD;
        for it in self.items.iter().filter(|i| i.seq > after) {
            let n = it.size() + ITEM_OVERHEAD;
            if size + n > max_bytes && !page.events.is_empty() {
                page.more = true;
                break;
            }
            size += n;
            page.next = it.seq;
            page.events.push(it.raw.clone());
        }
        page
    }

    /// Removes and returns every held event (push sessions: they go out as event frames).
    pub fn drain(&mut self) -> Vec<EventFrame> {
        self.bytes = 0;
        self.items.drain(..).map(|i| i.frame).collect()
    }

    /// Drops events until at most `target` bytes and `max_events` events are held: the oldest coalescible events
    /// first, then the oldest of any kind; appends one merged `Overflow{dropped}`. Returns the bytes freed (net of the
    /// `Overflow` event) and the number of events dropped.
    pub fn shed(&mut self, target: usize, max_events: usize) -> (usize, u64) {
        let before = self.bytes;
        let mut dropped = 0u64;
        // Leave room for the Overflow event itself.
        let over = |o: &Outbox| o.bytes > target.saturating_sub(64) || o.items.len() >= max_events;
        for pass in 0..2 {
            let mut idx = 0;
            while over(self) && idx < self.items.len() {
                let drop_it = self
                    .items
                    .get(idx)
                    .is_some_and(|i| !matches!(i.frame.ev, Event::Overflow { .. }) && (pass == 1 || i.coalescible()));
                if drop_it {
                    if let Some(i) = self.items.remove(idx) {
                        self.bytes -= i.size();
                        dropped += 1;
                    }
                } else {
                    idx += 1;
                }
            }
        }
        if dropped > 0 {
            self.dropped_total += dropped;
            self.add_overflow(dropped);
        }
        (before.saturating_sub(self.bytes), dropped)
    }
}

fn merge_scope(a: ChangeScope, b: ChangeScope) -> ChangeScope {
    match (a, b) {
        (ChangeScope::Packages { packages: x }, ChangeScope::Packages { packages: y }) => {
            let set: BTreeSet<String> = x.into_iter().chain(y).collect();
            if set.len() > INDEX_CHANGED_MAX {
                ChangeScope::All
            } else {
                ChangeScope::Packages { packages: set.into_iter().collect() }
            }
        }
        _ => ChangeScope::All,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gd_proto::{Channel, DiagSet, Phase, decode_events};

    fn status(text: &str) -> Event {
        Event::Status { text: text.into(), tooltip: String::new(), phase: Phase::Ready, busy: false }
    }

    fn output(job: u64, text: &str) -> Event {
        Event::Output { channel: Channel::Bazel, job: Some(job), text: text.into(), truncated: false }
    }

    fn kinds(o: &Outbox) -> Vec<String> {
        let page = o.page(0, usize::MAX);
        decode_events(&page).frames.iter().map(|f| f.ev.tag().to_string()).collect()
    }

    #[test]
    fn seqs_ack_and_pages() {
        let mut o = Outbox::new();
        assert_eq!(o.push(None, Event::Restarting { reason: "a".into() }).seq, 1);
        assert_eq!(o.push(None, Event::Restarting { reason: "b".into() }).seq, 2);
        assert_eq!(o.push(None, Event::Restarting { reason: "c".into() }).seq, 3);
        let p = o.page(1, usize::MAX);
        assert_eq!(p.events.len(), 2);
        assert_eq!(p.next, 3);
        assert!(!p.more);
        let one = o.page(0, 120);
        assert_eq!(one.events.len(), 1);
        assert!(one.more);
        assert_eq!(one.next, 1);
        let freed = o.ack(2);
        assert!(freed > 0);
        assert_eq!(o.len(), 1);
        assert_eq!(o.first_seq(), Some(3));
        assert_eq!(o.page(3, usize::MAX).events.len(), 0);
        assert_eq!(o.page(3, usize::MAX).next, 3);
        assert_eq!(o.last_seq(), 3);
        let total: usize = o.page(0, usize::MAX).events.iter().map(|r| r.get().len()).sum();
        assert_eq!(total, o.bytes());
    }

    #[test]
    fn coalescing() {
        let mut o = Outbox::new();
        o.push(Some("/a".into()), status("1"));
        o.push(Some("/b".into()), status("x"));
        o.push(Some("/a".into()), status("2"));
        let frames = decode_events(&o.page(0, usize::MAX)).frames;
        assert_eq!(frames.len(), 2);
        assert!(matches!(&frames[1].ev, Event::Status { text, .. } if text == "2"));
        o.drain();

        o.push(None, Event::JobProgress { job: 1, phase: "a".into(), done: 1, total: None });
        o.push(None, Event::JobProgress { job: 2, phase: "b".into(), done: 1, total: None });
        o.push(None, Event::JobProgress { job: 1, phase: "c".into(), done: 2, total: None });
        assert_eq!(o.len(), 2);
        o.drain();

        let pk = |v: &[&str]| ChangeScope::Packages { packages: v.iter().map(|s| s.to_string()).collect() };
        o.push(None, Event::IndexChanged { generation: 3, scope: pk(&["a", "b"]) });
        o.push(None, Event::IndexChanged { generation: 2, scope: pk(&["c", "a"]) });
        let f = decode_events(&o.page(0, usize::MAX)).frames;
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].ev, Event::IndexChanged { generation: 3, scope: pk(&["a", "b", "c"]) });
        let big: Vec<String> = (0..INDEX_CHANGED_MAX).map(|i| format!("p{i}")).collect();
        o.push(None, Event::IndexChanged { generation: 4, scope: ChangeScope::Packages { packages: big } });
        let f = decode_events(&o.page(0, usize::MAX)).frames;
        assert_eq!(f[0].ev, Event::IndexChanged { generation: 4, scope: ChangeScope::All });
        o.drain();

        let diag = |part: u16, replace: bool| Event::Diagnostics {
            set: DiagSet::Build,
            files: vec![],
            replace,
            part,
            parts: 2,
        };
        o.push(Some("/a".into()), diag(0, true));
        o.push(Some("/a".into()), diag(1, true));
        o.push(Some("/b".into()), diag(0, true));
        o.push(Some("/a".into()), diag(0, true));
        // The first replace of /a dropped both earlier /a parts; /b stays.
        assert_eq!(o.len(), 2);
        o.drain();

        o.push(None, Event::Overflow { dropped: 2 });
        o.push(None, Event::Overflow { dropped: 3 });
        assert_eq!(decode_events(&o.page(0, usize::MAX)).frames[0].ev, Event::Overflow { dropped: 5 });
    }

    #[test]
    fn output_truncation_per_job() {
        let mut o = Outbox::new();
        let chunk = "x".repeat(20 * 1024);
        for _ in 0..3 {
            assert_ne!(o.push(None, output(7, &chunk)).seq, 0);
        }
        // The fourth chunk would pass 64 KiB pending: dropped, last pending marked truncated.
        assert_eq!(o.push(None, output(7, &chunk)).seq, 0);
        assert_eq!(o.push(None, output(7, &chunk)).seq, 0);
        // Other jobs are unaffected.
        assert_ne!(o.push(None, output(8, "y")).seq, 0);
        let f = decode_events(&o.page(0, usize::MAX)).frames;
        let flags: Vec<bool> = f
            .iter()
            .filter_map(|f| match &f.ev {
                Event::Output { job: Some(7), truncated, .. } => Some(*truncated),
                _ => None,
            })
            .collect();
        assert_eq!(flags, vec![false, false, true]);
        let total: usize = o.page(0, usize::MAX).events.iter().map(|r| r.get().len()).sum();
        assert_eq!(total, o.bytes());
        // Delivered output frees the budget for more.
        o.ack(o.last_seq());
        assert_ne!(o.push(None, output(7, &chunk)).seq, 0);
    }

    #[test]
    fn shedding_drops_coalescible_first() {
        let mut o = Outbox::new();
        o.push(
            None,
            Event::Notify {
                level: Default::default(),
                title: "keep".into(),
                body: String::new(),
                actions: vec![],
                key: None,
            },
        );
        for i in 0..50 {
            o.push(None, output(i, &"z".repeat(1000)));
        }
        let (freed, dropped) = o.shed(10_000, 10_000);
        assert!(freed > 0 && dropped > 0);
        assert!(o.bytes() <= 10_000, "{}", o.bytes());
        let k = kinds(&o);
        assert_eq!(k.first().map(String::as_str), Some("Notify"));
        assert_eq!(k.last().map(String::as_str), Some("Overflow"));
        // Event-count bound.
        let mut o = Outbox::new();
        for _ in 0..20 {
            o.push(None, Event::Restarting { reason: String::new() });
        }
        let (_, dropped) = o.shed(usize::MAX, 10);
        assert_eq!(o.len(), 10);
        assert_eq!(dropped, 11);
        assert_eq!(kinds(&o).last().map(String::as_str), Some("Overflow"));
        let total: usize = o.page(0, usize::MAX).events.iter().map(|r| r.get().len()).sum();
        assert_eq!(total, o.bytes());
    }
}
