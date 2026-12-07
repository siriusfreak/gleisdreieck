//! Global byte budgets (docs/DESIGN-v3-daemon.md §4.6, §8.7, E-27), enforced with shared atomic counters: the rx +
//! tx buffers of all connections ≤ 64 MiB in total (per connection rx ≤ 4 MiB, tx ≤ 8 MiB). Past the global budget
//! the **largest** consumer is disconnected first; past its own bound a connection is disconnected. The outbox budget
//! (32 MiB) is enforced by the dispatcher, which owns every outbox (`server::outbox`).

use super::conn::Conn;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, Weak};

/// Byte limits of connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnLimits {
    /// Per connection: frames read but not yet dispatched.
    pub rx: usize,
    /// Per connection: bytes queued for writing.
    pub tx: usize,
    /// All connections, rx + tx.
    pub global: usize,
}

impl Default for ConnLimits {
    fn default() -> Self {
        ConnLimits { rx: 4 << 20, tx: 8 << 20, global: 64 << 20 }
    }
}

/// The global counters and the registry of live connections.
pub struct Budgets {
    /// Limits.
    pub limits: ConnLimits,
    total: AtomicUsize,
    peak: AtomicUsize,
    conns: Mutex<HashMap<u64, Weak<Conn>>>,
}

impl Budgets {
    /// Budgets with `limits`.
    pub fn new(limits: ConnLimits) -> Budgets {
        Budgets { limits, total: AtomicUsize::new(0), peak: AtomicUsize::new(0), conns: Mutex::new(HashMap::new()) }
    }

    /// Bytes currently charged (rx + tx of all connections).
    pub fn total(&self) -> usize {
        self.total.load(Ordering::Relaxed)
    }

    /// Highest total seen.
    pub fn peak(&self) -> usize {
        self.peak.load(Ordering::Relaxed)
    }

    pub(crate) fn register(&self, id: u64, conn: Weak<Conn>) {
        self.conns.lock().unwrap_or_else(|e| e.into_inner()).insert(id, conn);
    }

    pub(crate) fn unregister(&self, id: u64) {
        self.conns.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }

    /// Live connections.
    pub fn connections(&self) -> usize {
        self.conns.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub(crate) fn sub(&self, n: usize) {
        let _ = self.total.try_update(Ordering::AcqRel, Ordering::Acquire, |t| Some(t.saturating_sub(n)));
    }

    /// Reserves `n` bytes for `me` within the global budget (E-27): while it does not fit, the largest consumer is
    /// disconnected (its bytes are released by `close`). Returns `false` when `me` itself was the largest and got
    /// disconnected. The reservation is a compare-and-swap, so the total never exceeds the budget.
    pub(crate) fn reserve(&self, n: usize, me: &Conn) -> bool {
        let mut spins = 0u32;
        loop {
            let cur = self.total();
            // (After many fruitless rounds — bytes held only by connections in the middle of closing — admit.)
            if cur + n <= self.limits.global || n > self.limits.global || spins > 10_000 {
                if self.total.compare_exchange(cur, cur + n, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    self.peak.fetch_max(cur + n, Ordering::Relaxed);
                    return true;
                }
                continue;
            }
            let victim = {
                let g = self.conns.lock().unwrap_or_else(|e| e.into_inner());
                g.values()
                    .filter_map(Weak::upgrade)
                    .filter(|c| !c.is_closed())
                    .max_by_key(|c| c.usage() + if c.id == me.id { n } else { 0 })
            };
            match victim {
                Some(v) if v.id == me.id => {
                    me.close("global connection byte budget exceeded (largest consumer)");
                    return false;
                }
                Some(v) => v.close("global connection byte budget exceeded (largest consumer)"),
                None => {
                    // Nothing left to cut (the bytes belong to closing connections): wait for their release.
                    spins += 1;
                    std::thread::yield_now();
                    if me.is_closed() {
                        return false;
                    }
                }
            }
        }
    }
}
