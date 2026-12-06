//! D12 memory of the WP8c model step (DESIGN.md §2.4.10): on top of the live graph and imported set of the synthetic
//! 50 000-target set, `package_reads_needed` + `model::build` must stay small (the graph and the index dominate the
//! S8b peak, see `memory.rs`). Measured with a counting global allocator; a separate test binary because the
//! allocator counts the whole process. The `unsafe` is the `GlobalAlloc` contract (forwarding to `System`), test-only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let now = CURRENT.fetch_add(by, Ordering::Relaxed) + by;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: every method forwards to `System` with the caller's arguments unchanged; the counters do not affect the
// returned memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded contract.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded contract.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded contract.
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded contract.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
            grew(new_size);
        }
        p
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const MIB: f64 = 1024.0 * 1024.0;

#[test]
fn model_step_memory_for_50k_targets() {
    let n = common::TARGETS;
    let g = gd_sync::graph::TargetGraph::new(common::summaries(n), gd_sync::graph::Roots::Bep(common::roots(n)));
    let imported = g.imported(-1);
    let r = common::resolver();
    let view = gd_projectview::ProjectView::default();
    let inputs = gd_sync::model::ModelInputs { graph: &g, imported: &imported, resolver: &r, view: &view };

    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let reads = gd_sync::model::package_reads_needed(&inputs);
    let m = gd_sync::model::build(&inputs, &BTreeMap::new());
    let peak = PEAK.load(Ordering::Relaxed) - base;
    let retained = CURRENT.load(Ordering::Relaxed) - base;
    println!(
        "model step (50 000 targets): transient peak {:.1} MiB, model retained {:.2} MiB",
        peak as f64 / MIB,
        retained as f64 / MIB
    );
    assert!(reads.is_empty());
    assert!(m.java.is_some());
    assert!(peak as f64 <= 16.0 * MIB, "model step peak {:.1} MiB > 16 MiB", peak as f64 / MIB);
    assert!(retained as f64 <= 4.0 * MIB, "model retained {:.1} MiB > 4 MiB", retained as f64 / MIB);
}
