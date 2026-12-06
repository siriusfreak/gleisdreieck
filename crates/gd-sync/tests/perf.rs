//! Timing budgets (DESIGN.md §2.4.10, §5.0): `index_from_graph`, `TargetIndex::finish` and one `next_shard` call
//! each ≤ 200 ms for 50 000 targets; plus the per-tick S8 work (300 info files parsed and reduced) and the graph
//! construction. `#[ignore]`d, run by `scripts/perf.sh gd-sync` (release); each asserts 3× its budget and prints the
//! measured value.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

mod common;

use std::time::{Duration, Instant};

const BUDGET: Duration = Duration::from_millis(200);

fn check(name: &str, budget: Duration, took: Duration) {
    println!(
        "{name}: {:.1} ms (budget {} ms, asserted ≤ {} ms)",
        took.as_secs_f64() * 1e3,
        budget.as_millis(),
        3 * budget.as_millis()
    );
    assert!(took <= 3 * budget, "{name}: {took:?} > 3 × {budget:?}");
}

fn graph() -> gd_sync::graph::TargetGraph {
    let n = common::TARGETS;
    gd_sync::graph::TargetGraph::new(common::summaries(n), gd_sync::graph::Roots::Bep(common::roots(n)))
}

#[test]
#[ignore]
fn perf_index_from_graph() {
    let g = graph();
    let imported = g.imported(-1);
    let t = Instant::now();
    let idx = gd_sync::index_from_graph(&g, &imported, &|pkg: &str| Some(format!("{pkg}/BUILD.bazel")));
    check("index_from_graph (50 000 targets, incl. finish)", BUDGET, t.elapsed());
    assert_eq!(idx.targets.len(), common::TARGETS);
}

#[test]
#[ignore]
fn perf_target_index_finish() {
    let g = graph();
    let imported = g.imported(-1);
    let mut idx = gd_sync::index_from_graph(&g, &imported, &|pkg: &str| Some(format!("{pkg}/BUILD.bazel")));
    idx.targets.reverse();
    let t = Instant::now();
    idx.finish();
    check("TargetIndex::finish (50 000 aspect targets)", BUDGET, t.elapsed());
}

#[test]
#[ignore]
fn perf_next_shard() {
    let (summaries, roots) = graph().into_parts();
    let snap = common::snapshot(summaries, roots, gd_sync::model::ProjectModel::default());
    let mut w = gd_sync::snapshot::ShardWriter::new(gd_sync::snapshot::MAX_SHARD_BYTES);
    let mut worst = Duration::ZERO;
    let mut shards = 0;
    loop {
        let t = Instant::now();
        let Some(s) = w.next_shard(&snap) else { break };
        worst = worst.max(t.elapsed());
        shards += 1;
        assert!(s.len() <= gd_sync::snapshot::MAX_SHARD_BYTES);
    }
    println!("{shards} shards");
    check("ShardWriter::next_shard (slowest 8 MiB shard)", BUDGET, worst);
}

#[test]
#[ignore]
fn perf_shard_reader() {
    let (summaries, roots) = graph().into_parts();
    let snap = common::snapshot(summaries, roots, gd_sync::model::ProjectModel::default());
    let mut w = gd_sync::snapshot::ShardWriter::new(gd_sync::snapshot::MAX_SHARD_BYTES);
    let mut shards = Vec::new();
    while let Some(s) = w.next_shard(&snap) {
        shards.push(s);
    }
    let mut r = gd_sync::snapshot::ShardReader::new();
    let mut worst = Duration::ZERO;
    for s in &shards {
        let t = Instant::now();
        r.feed(s).unwrap();
        worst = worst.max(t.elapsed());
    }
    assert_eq!(r.finish().unwrap(), snap);
    check("ShardReader::feed (slowest 8 MiB shard)", BUDGET, worst);
}

#[test]
#[ignore]
fn perf_parse_reduce_per_tick() {
    // S8: ≤ 300 info files per tick.
    let n = common::TARGETS;
    let texts: Vec<String> = (0..300).map(|i| common::info_json(i * 97 % n, n)).collect();
    let r = common::resolver();
    let t = Instant::now();
    for text in &texts {
        let info = gd_sync::info::parse_json(text).unwrap();
        std::hint::black_box(gd_sync::reduce::reduce(&info, &r));
    }
    check("parse_json + reduce (300 infos = one S8 tick)", BUDGET, t.elapsed());
}

#[test]
#[ignore]
fn perf_graph_and_imported() {
    let n = common::TARGETS;
    let summaries = common::summaries(n);
    let roots = common::roots(n);
    let t = Instant::now();
    let g = gd_sync::graph::TargetGraph::new(summaries, gd_sync::graph::Roots::Bep(roots));
    check("TargetGraph::new (50 000 targets)", BUDGET, t.elapsed());
    let t = Instant::now();
    let imported = g.imported(-1);
    check("TargetGraph::imported(-1) (50 000 targets)", BUDGET, t.elapsed());
    assert_eq!(imported.len(), n);
    let t = Instant::now();
    for i in (0..n).step_by(500) {
        std::hint::black_box(g.executables_for(&common::label(i), 5));
    }
    check("TargetGraph::executables_for × 100", BUDGET, t.elapsed());
}
