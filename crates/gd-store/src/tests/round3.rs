//! Regression tests of the v3 release gate round 2 (store fixes): the search workers run with the caller's scheduling
//! class (target.search p99 14.2 ms at R1M while Bazel's default-QoS threads were busy) and the calling thread takes
//! part in the scan.

use super::util::{package, target, tempdir};
use crate::*;
use gd_index::SearchFilter;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;

/// (state handed over, worker thread) of every [`WorkerHook::apply`] call in this test binary.
static APPLIED: Mutex<Vec<(u64, ThreadId)>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// A per-thread value standing in for the caller's QoS class.
    static MINE: u64 = NEXT.fetch_add(1, Ordering::Relaxed);
}

fn capture() -> u64 {
    MINE.with(|m| *m)
}

fn apply(state: u64) {
    if let Ok(mut v) = APPLIED.lock() {
        v.push((state, std::thread::current().id()));
    }
}

fn applied(state: u64) -> Vec<ThreadId> {
    APPLIED.lock().map(|v| v.iter().filter(|(s, _)| *s == state).map(|(_, t)| *t).collect()).unwrap_or_default()
}

/// A base above the parallel-scan size: every search hands the caller's state to each helper thread (never to the
/// caller itself), and the pages are those of the ranked scan.
#[test]
fn search_workers_run_with_the_callers_state() {
    set_worker_hook(WorkerHook { capture, apply });
    let dir = tempdir("r3-hook");
    let mut c = StoreConfig::new(&dir);
    c.block_cache_bytes = 1 << 20;
    c.run_buffer_bytes = 4 << 20;
    let mut s = Store::open(c).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    for p in 0..104 {
        let targets = (0..500).map(|i| target(&format!("target_{p:03}_{i:03}"), "java_library")).collect();
        b.add_package(package(&format!("pkg/p{p:03}"), targets), 0, 0, 1).unwrap();
    }
    b.shard_done(0, 0).unwrap();
    s.commit_base(b).unwrap();
    let snap = s.snapshot();
    assert_eq!(snap.stats().targets, 52_000);
    let tok = CancelToken::new();
    let me = capture();
    let workers = crate::search::threads();

    // Selective (plain chunk scan) and dense (pruned scan) queries.
    let page = snap.search("target_042_317", &SearchFilter::default(), 50, None, &tok).unwrap();
    assert_eq!(page.items.first().map(|h| h.target.label.as_str()), Some("//pkg/p042:target_042_317"));
    let dense = snap.search("target", &SearchFilter::default(), 50, None, &tok).unwrap();
    assert_eq!(dense.items.len(), 50);
    assert_eq!(dense.items.first().map(|h| h.target.label.as_str()), Some("//pkg/p000:target_000_000"));
    let sub = snap.search("_317", &SearchFilter::default(), 200, None, &tok).unwrap();
    assert_eq!(sub.total, Some(104));
    assert_eq!(sub.items.len(), 104);

    let threads = applied(me);
    if workers > 1 {
        // Each of the three scans started `workers − 1` helpers; the calling thread scans as well.
        assert!(threads.len() >= 3 * (workers - 1), "{} hook calls for {workers} workers", threads.len());
        assert!(threads.iter().all(|t| *t != std::thread::current().id()), "the hook ran on the caller");
    } else {
        assert!(threads.is_empty());
    }
    drop(snap);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}
