//! WP8c timing and memory on the synthetic 50 000-target set of `common` (DESIGN.md §2.4.10: the model step of
//! S8b runs between the index and the shards). `#[ignore]`d `perf_*` tests, run by `scripts/perf.sh gd-sync`
//! (release); the timing asserts 3× its budget (200 ms, as the other S8b steps) and prints the measured value.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

mod common;

use gd_sync::model::{self, ModelInputs};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const BUDGET: Duration = Duration::from_millis(200);

#[test]
#[ignore]
fn perf_model_build() {
    let n = common::TARGETS;
    let g = gd_sync::graph::TargetGraph::new(common::summaries(n), gd_sync::graph::Roots::Bep(common::roots(n)));
    let imported = g.imported(-1);
    let r = common::resolver();
    let view = gd_projectview::ProjectView::default();
    let inputs = ModelInputs { graph: &g, imported: &imported, resolver: &r, view: &view };
    let t = Instant::now();
    let reads = model::package_reads_needed(&inputs);
    let m = model::build(&inputs, &BTreeMap::new());
    let took = t.elapsed();
    println!(
        "package_reads_needed + model::build (50 000 targets): {:.1} ms (budget {} ms, asserted ≤ {} ms)",
        took.as_secs_f64() * 1e3,
        BUDGET.as_millis(),
        3 * BUDGET.as_millis()
    );
    assert!(took <= 3 * BUDGET, "model: {took:?} > 3 × {BUDGET:?}");
    assert!(reads.is_empty(), "the synthetic sources follow the `src/` convention");
    let j = m.java.unwrap();
    assert_eq!(j.source_roots.len(), 2_500);
    // `imports = ["."]` on every Python target: one import root per package, plus `bazel-bin`
    assert_eq!(m.python.unwrap().extra_paths.len(), 2_501);
    assert_eq!(m.go.unwrap().packages.len(), 2_500);
}
