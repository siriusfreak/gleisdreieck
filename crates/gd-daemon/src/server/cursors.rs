//! Pinned cursors (docs/DESIGN-v3-daemon.md §4.9, S-9, S-20): a page cursor pins the snapshot it was created on, so
//! paging finishes on a consistent view while commits continue. TTL 60 s (refreshed on use), at most 8 distinct
//! pinned snapshots per daemon (the least recently used snapshot's cursors are evicted first). An evicted or expired
//! cursor is simply unknown: the handler restarts at the first page with `restarted: true`.
//!
//! The table is generic: the snapshot is any `Arc<S>` (`gd_store::Snapshot` in production) and the cursor carries an
//! opaque state (an offset, a BFS frontier, …) that the handler takes out and puts back with the next page.

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Cursor lifetime without use.
pub const CURSOR_TTL: Duration = Duration::from_secs(60);
/// Distinct pinned snapshots per daemon.
pub const MAX_PINNED: usize = 8;
/// Live cursors per session (a client that opens first pages without ever continuing them must not grow the table
/// without bound within the TTL; each cursor may carry a large state such as a BFS frontier). The session's least
/// recently used cursor goes first.
pub const MAX_PER_SESSION: usize = 64;

struct Entry {
    session: u64,
    snapshot: Arc<dyn Any + Send + Sync>,
    state: Box<dyn Any + Send>,
    used: Instant,
}

struct Inner {
    entries: HashMap<String, Entry>,
    counter: u64,
    salt: u64,
}

/// The daemon's cursor table.
pub struct CursorTable {
    inner: Mutex<Inner>,
    ttl: Duration,
    max_pinned: usize,
}

impl Default for CursorTable {
    fn default() -> Self {
        CursorTable::new(CURSOR_TTL, MAX_PINNED)
    }
}

fn key_of(a: &Arc<dyn Any + Send + Sync>) -> usize {
    Arc::as_ptr(a) as *const () as usize
}

impl CursorTable {
    /// A table with the given TTL and snapshot bound.
    pub fn new(ttl: Duration, max_pinned: usize) -> CursorTable {
        let salt = crate::lifecycle::random_u64();
        CursorTable { inner: Mutex::new(Inner { entries: HashMap::new(), counter: 0, salt }), ttl, max_pinned }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Pins `snapshot` with `state` for `session`; returns the opaque cursor string.
    pub fn pin<S: Any + Send + Sync, T: Any + Send>(&self, session: u64, snapshot: Arc<S>, state: T) -> String {
        let now = Instant::now();
        let mut g = self.lock();
        Self::expire(&mut g, now, self.ttl);
        let snapshot: Arc<dyn Any + Send + Sync> = snapshot;
        let key = key_of(&snapshot);
        let mut mine: Vec<(Instant, String)> =
            g.entries.iter().filter(|(_, e)| e.session == session).map(|(k, e)| (e.used, k.clone())).collect();
        if mine.len() >= MAX_PER_SESSION {
            mine.sort_unstable();
            for (_, k) in mine.iter().take(mine.len() + 1 - MAX_PER_SESSION) {
                g.entries.remove(k);
            }
        }
        // Bound the distinct snapshots: evict the least recently used snapshot's cursors.
        loop {
            let mut snaps: HashMap<usize, Instant> = HashMap::new();
            for e in g.entries.values() {
                let k = key_of(&e.snapshot);
                let t = snaps.entry(k).or_insert(e.used);
                *t = (*t).max(e.used);
            }
            if snaps.contains_key(&key) || snaps.len() < self.max_pinned {
                break;
            }
            let Some((&victim, _)) = snaps.iter().min_by_key(|(_, t)| **t) else { break };
            g.entries.retain(|_, e| key_of(&e.snapshot) != victim);
        }
        g.counter += 1;
        let id = format!("c{:x}.{:016x}", g.counter, crate::lifecycle::mix64(g.counter ^ g.salt));
        g.entries.insert(id.clone(), Entry { session, snapshot, state: Box::new(state), used: now });
        id
    }

    /// Takes the cursor out (single use; pin the next page again). `None` when unknown, expired, evicted, of another
    /// session, or of other types.
    pub fn take<S: Any + Send + Sync, T: Any + Send>(&self, session: u64, cursor: &str) -> Option<(Arc<S>, T)> {
        let now = Instant::now();
        let mut g = self.lock();
        Self::expire(&mut g, now, self.ttl);
        if g.entries.get(cursor).is_none_or(|e| e.session != session || !e.snapshot.is::<S>() || !e.state.is::<T>()) {
            return None;
        }
        let e = g.entries.remove(cursor)?;
        let snap = e.snapshot.downcast::<S>().ok()?;
        let state = e.state.downcast::<T>().ok()?;
        Some((snap, *state))
    }

    fn expire(g: &mut Inner, now: Instant, ttl: Duration) {
        g.entries.retain(|_, e| now.duration_since(e.used) < ttl);
    }

    /// Drops every cursor of `session` (session ended).
    pub fn drop_session(&self, session: u64) {
        self.lock().entries.retain(|_, e| e.session != session);
    }

    /// Expires old cursors (housekeeping) and returns (cursors, distinct snapshots).
    pub fn sweep(&self) -> (usize, usize) {
        let mut g = self.lock();
        Self::expire(&mut g, Instant::now(), self.ttl);
        let mut snaps: Vec<usize> = g.entries.values().map(|e| key_of(&e.snapshot)).collect();
        snaps.sort_unstable();
        snaps.dedup();
        (g.entries.len(), snaps.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_take_and_session_isolation() {
        let t = CursorTable::default();
        let snap = Arc::new(5u32);
        let c = t.pin(1, snap.clone(), 100usize);
        assert!(t.take::<u32, usize>(2, &c).is_none(), "other session");
        assert!(t.take::<u64, usize>(1, &c).is_none(), "wrong type (entry is kept)");
        let (s, st) = t.take::<u32, usize>(1, &c).unwrap();
        assert!(Arc::ptr_eq(&s, &snap));
        assert_eq!(st, 100);
        assert!(t.take::<u32, usize>(1, &c).is_none(), "single use");
        assert!(t.take::<u32, usize>(1, "c999.0").is_none());
        let c2 = t.pin(1, snap, ());
        t.drop_session(1);
        assert!(t.take::<u32, ()>(1, &c2).is_none());
    }

    #[test]
    fn at_most_eight_snapshots_lru() {
        let t = CursorTable::default();
        let snaps: Vec<Arc<u32>> = (0..10).map(Arc::new).collect();
        let mut cursors = Vec::new();
        for (i, s) in snaps.iter().enumerate() {
            cursors.push(t.pin(1, s.clone(), i));
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(t.sweep().1, MAX_PINNED);
        // The two oldest snapshots were evicted.
        assert!(t.take::<u32, usize>(1, &cursors[0]).is_none());
        assert!(t.take::<u32, usize>(1, &cursors[1]).is_none());
        assert_eq!(t.take::<u32, usize>(1, &cursors[9]).unwrap().1, 9);
        // Many cursors on one snapshot count once.
        let t = CursorTable::default();
        let s = Arc::new(1u8);
        for i in 0..20 {
            t.pin(1, s.clone(), i);
        }
        assert_eq!(t.sweep(), (20, 1));
    }

    #[test]
    fn per_session_bound() {
        let t = CursorTable::default();
        let s = Arc::new(1u8);
        let first = t.pin(1, s.clone(), 0usize);
        let other = t.pin(2, s.clone(), 0usize);
        for i in 1..(3 * MAX_PER_SESSION) {
            t.pin(1, s.clone(), i);
        }
        assert_eq!(t.sweep().0, MAX_PER_SESSION + 1, "session 1 is bounded, session 2 keeps its cursor");
        assert!(t.take::<u8, usize>(1, &first).is_none(), "the oldest cursor of the session went first");
        assert!(t.take::<u8, usize>(2, &other).is_some());
    }

    #[test]
    fn ttl() {
        let t = CursorTable::new(Duration::from_millis(20), MAX_PINNED);
        let c = t.pin(1, Arc::new(1u8), ());
        std::thread::sleep(Duration::from_millis(40));
        assert!(t.take::<u8, ()>(1, &c).is_none());
        assert_eq!(t.sweep(), (0, 0));
    }
}
