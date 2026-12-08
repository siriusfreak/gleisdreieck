//! `perf_*` timing tests (`scripts/perf.sh gd-store`; release; 3× budget asserted, the measured value printed).
//!
//! - `perf_r100k` (in-process, kind CI): a generated 100 k-target workspace — build, open, search, owners, tree.
//! - `perf_ref` (kind Ref, §12.1 WP21): over `cargo xtask gen-scale --emit query-ndjson` output named by
//!   `GD_STORE_NDJSON=<out>/query` (skipped without it). Runs two child processes of this test binary so RSS is the
//!   store's own: `ref_child_build` (build twice, the second time **with the old snapshot served** and queried; time
//!   and peak RSS of the second build) and `ref_child_query` (open time, steady RSS, search p50/p99 over a 1–12-byte
//!   query mix, owners/resolve cold and warm, tree pages, a `Patch` of the largest package, compaction time).
//!   `GD_STORE_SCALE` (`R1M`/`R5M`) picks the budgets; `GD_STORE_RESULTS=<file>` appends `daemon-e2e bench` TSV rows.

use super::util::{mem_mib, random_workspace, tempdir};
use crate::*;
use gd_core::testutil::Lcg;
use gd_index::{KindFilter, NodeKey, PageReq, SearchFilter, TreeFilter};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Samples memory every 100 ms until stopped: peak RSS (`ps`) and peak physical footprint (macOS `footprint`, the
/// number the OS charges; it excludes freed pages the allocator marked reusable, which `ps` RSS still counts).
struct MemSampler {
    stop: Arc<AtomicBool>,
    rss: Arc<AtomicU64>,
    fp: Arc<AtomicU64>,
    h: Option<std::thread::JoinHandle<()>>,
}

impl MemSampler {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let rss = Arc::new(AtomicU64::new(0));
        let fp = Arc::new(AtomicU64::new(0));
        let (s, r, f) = (stop.clone(), rss.clone(), fp.clone());
        let h = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                let (a, b) = mem_mib();
                r.fetch_max(a as u64, Ordering::Relaxed);
                f.fetch_max(b as u64, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        MemSampler { stop, rss, fp, h: Some(h) }
    }

    /// (peak RSS, peak footprint) in MiB.
    fn peak(mut self) -> (f64, f64) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.h.take() {
            let _ = h.join();
        }
        let (a, b) = mem_mib();
        self.rss.fetch_max(a as u64, Ordering::Relaxed);
        self.fp.fetch_max(b as u64, Ordering::Relaxed);
        (self.rss.load(Ordering::Relaxed) as f64, self.fp.load(Ordering::Relaxed) as f64)
    }
}

fn percentile(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let i = ((v.len() as f64 - 1.0) * p).round() as usize;
    v.get(i).copied().unwrap_or(0.0)
}

fn report(id: &str, scale: &str, value: f64, unit: &str, budget: f64, note: &str) {
    let ok = if value <= budget { "ok" } else { "MISS" };
    println!("PERF {id} {scale} {value:.3} {unit} (budget {budget} {unit}: {ok}) {note}");
    if let Ok(path) = std::env::var("GD_STORE_RESULTS")
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = writeln!(f, "{id}\t{scale}\t{value:.3}\t{unit}\t{note} (budget {budget}, {ok})");
    }
}

/// Asserts the 3× rule of v2.1 §6.1 (Ref acceptance is judged at 1× in the report).
fn check(id: &str, scale: &str, value: f64, unit: &str, budget: f64, note: &str) {
    report(id, scale, value, unit, budget, note);
    assert!(value <= 3.0 * budget, "{id}: {value} {unit} > 3 × {budget}");
}

// ------------------------------------------------------------------------------------------------ CI-sized

#[test]
#[ignore = "perf: scripts/perf.sh"]
fn perf_r100k() {
    let mut rng = Lcg::new(42);
    let pkgs = random_workspace(&mut rng, 5000, 40);
    let n: usize = pkgs.iter().map(|p| p.targets.len()).sum();
    let dir = tempdir("perf-r100k");
    let t0 = Instant::now();
    let mut s = Store::open(StoreConfig::new(&dir)).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    for (i, p) in pkgs.iter().enumerate() {
        b.add_package(p.clone(), (i / 1000) as u32, 0, 1).unwrap();
        if i % 1000 == 999 {
            b.shard_done((i / 1000) as u32, 0).unwrap();
        }
    }
    b.shard_done((pkgs.len() / 1000) as u32, 0).unwrap();
    s.commit_base(b).unwrap();
    // Budget: R1M build 20 s scaled linearly.
    check(
        "store_build_r100k",
        "R100k",
        t0.elapsed().as_secs_f64(),
        "s",
        2.0 * n as f64 / 100_000.0,
        &format!("{n} targets"),
    );
    drop(s);
    let t0 = Instant::now();
    let s = Store::open(StoreConfig::new(&dir)).unwrap();
    check("store_open_r100k", "R100k", ms(t0.elapsed()), "ms", 1000.0, "");
    let snap = s.snapshot();
    let tok = CancelToken::new();
    let mut lat = Vec::new();
    let mut per_q: std::collections::BTreeMap<&str, f64> = std::collections::BTreeMap::new();
    for i in 0..300 {
        let q = ["a", "co", "lib", "Test", "server_1", "core/api", "x", "data-12", "util", "proto"][i % 10];
        let t = Instant::now();
        snap.search(q, &SearchFilter::default(), 50, None, &tok).unwrap();
        let d = ms(t.elapsed());
        lat.push(d);
        let e = per_q.entry(q).or_default();
        *e = e.max(d);
    }
    println!("max per query (ms): {per_q:?}");
    check("store_search_p99_r100k", "R100k", percentile(&mut lat, 0.99), "ms", 10.0, "");
    let mut lat = Vec::new();
    for p in pkgs.iter().take(500) {
        if let Some(f) = p.targets.first().and_then(|t| t.srcs.first()) {
            let t = Instant::now();
            snap.owners(f, &tok).unwrap();
            lat.push(ms(t.elapsed()));
        }
    }
    check("store_owners_p99_r100k", "R100k", percentile(&mut lat, 0.99), "ms", 5.0, "");
    let t = Instant::now();
    snap.children(&NodeKey::default(), &TreeFilter::default(), None, &PageReq::default(), &tok).unwrap();
    check("store_tree_top_r100k", "R100k", ms(t.elapsed()), "ms", 5.0, "");
    drop(snap);
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

// ------------------------------------------------------------------------------------------------ Ref (NDJSON)

/// The package of a query line (`"name":"@@//<pkg>:` …) without parsing the JSON.
fn line_pkg(line: &str) -> Option<&str> {
    let i = line.find("\"name\":\"")? + 8;
    let rest = line.get(i..)?;
    let rest = rest.strip_prefix("@@").unwrap_or(rest);
    let s = rest.find("//")? + 2;
    let rest = rest.get(s..)?;
    let e = rest.find(':')?;
    rest.get(..e)
}

/// Streams `main.ndjson` into a builder: a reader cuts chunks at package boundaries, worker threads parse them,
/// the calling thread adds packages and marks a shard done every 3 000 packages.
fn feed(ndjson: &Path, b: &mut BaseBuilder, seq: u64) -> (u64, u64) {
    let (tx_chunk, rx_chunk) = std::sync::mpsc::sync_channel::<Vec<String>>(4);
    let (tx_pkg, rx_pkg) = std::sync::mpsc::sync_channel::<Vec<PackageRecord>>(4);
    let rx_chunk = Arc::new(std::sync::Mutex::new(rx_chunk));
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(2).max(2);
    let path = ndjson.to_path_buf();
    let mut pkgs = 0u64;
    let mut targets = 0u64;
    std::thread::scope(|s| {
        s.spawn(move || {
            let f = std::fs::File::open(&path).unwrap();
            let r = std::io::BufReader::with_capacity(1 << 20, f);
            let mut chunk: Vec<String> = Vec::new();
            let mut last = String::new();
            for line in r.lines() {
                let line = line.unwrap();
                let pkg = line_pkg(&line).unwrap_or("").to_string();
                if chunk.len() >= 2000 && pkg != last {
                    tx_chunk.send(std::mem::take(&mut chunk)).unwrap();
                }
                last = pkg;
                chunk.push(line);
            }
            if !chunk.is_empty() {
                tx_chunk.send(chunk).unwrap();
            }
        });
        for _ in 0..workers {
            let rx = rx_chunk.clone();
            let tx = tx_pkg.clone();
            s.spawn(move || {
                loop {
                    let chunk = match rx.lock().unwrap().recv() {
                        Ok(c) => c,
                        Err(_) => break,
                    };
                    let mut out: Vec<PackageRecord> = Vec::new();
                    for line in &chunk {
                        let Ok(q) = gd_bazel_cli::query_out::parse_streamed_jsonproto_line(line) else { continue };
                        let Some(t) = TargetRecord::from_query(&q, "") else { continue };
                        let pkg = line_pkg(line).unwrap_or("").to_string();
                        if out.last().is_none_or(|p| p.pkg != pkg) {
                            let build_file = q
                                .location
                                .as_deref()
                                .and_then(|l| crate::build_file_of_location(l, ""))
                                .unwrap_or_default();
                            out.push(PackageRecord {
                                repo: String::new(),
                                pkg,
                                build_file,
                                build_hash: 0,
                                state: PkgState::Ok,
                                loads: Vec::new(),
                                targets: Vec::new(),
                            });
                        }
                        if let Some(p) = out.last_mut() {
                            p.targets.push(t);
                        }
                    }
                    if tx.send(out).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx_pkg);
        let mut shard = 0u32;
        let mut in_shard = 0u32;
        for batch in rx_pkg {
            for p in batch {
                targets += p.targets.len() as u64;
                pkgs += 1;
                b.add_package(p, shard, 0, seq).unwrap();
                in_shard += 1;
                if in_shard >= 3000 {
                    b.shard_done(shard, 0).unwrap();
                    shard += 1;
                    in_shard = 0;
                }
            }
        }
        b.shard_done(shard, 0).unwrap();
    });
    (pkgs, targets)
}

fn ref_env() -> Option<(PathBuf, PathBuf, String)> {
    let q = PathBuf::from(std::env::var("GD_STORE_NDJSON").ok()?);
    let index = std::env::var("GD_STORE_INDEX").map(PathBuf::from).unwrap_or_else(|_| q.join("../gd-store-index"));
    let scale = std::env::var("GD_STORE_SCALE").unwrap_or_else(|_| "R1M".into());
    Some((q, index, scale))
}

fn big(scale: &str) -> bool {
    scale == "R5M"
}

fn store_cfg(index: &Path, scale: &str) -> StoreConfig {
    let mut c = StoreConfig::new(index);
    if big(scale) {
        c.block_cache_bytes = 192 << 20;
        c.run_buffer_bytes = 128 << 20;
        c.compaction.overlay_hard_bytes = 128 << 20;
    }
    c
}

/// Child 1: the first build (no old snapshot).
#[test]
#[ignore = "child of perf_ref"]
fn ref_child_build_first() {
    let Some((q, index, scale)) = ref_env() else { return };
    let _ = std::fs::remove_dir_all(&index);
    let mut s = Store::open(store_cfg(&index, &scale)).unwrap();
    let t0 = Instant::now();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    let (pkgs, targets) = feed(&q.join("main.ndjson"), &mut b, 1);
    crate::fsutil::trace("fed");
    s.commit_base(b).unwrap();
    crate::fsutil::trace("committed");
    let budget = if big(&scale) { 120.0 } else { 20.0 };
    report(
        "store_build_first",
        &scale,
        t0.elapsed().as_secs_f64(),
        "s",
        budget,
        &format!("{targets} targets, {pkgs} packages, empty store"),
    );
}

/// Child 2: a daemon that opened the existing index serves it (readers querying) while a full rebuild runs — time and
/// peak memory of the process.
#[test]
#[ignore = "child of perf_ref"]
fn ref_child_build() {
    let Some((q, index, scale)) = ref_env() else { return };
    let mut s = Store::open(store_cfg(&index, &scale)).unwrap();
    let old = s.snapshot();
    let tok = CancelToken::new();
    for w in ["core", "a", "metrics_1", "er"] {
        old.search(w, &SearchFilter::default(), 50, None, &tok).unwrap();
    }
    // Readers on the old snapshot while the build runs.
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let (old, stop) = (old.clone(), stop.clone());
        std::thread::spawn(move || {
            let tok = CancelToken::new();
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let _ =
                    old.search(["core", "a", "metrics_1"][(n % 3) as usize], &SearchFilter::default(), 50, None, &tok);
                n += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            n
        })
    };
    let (rss_before, fp_before) = mem_mib();
    let sampler = MemSampler::start();
    let t0 = Instant::now();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    let (_, targets) = feed(&q.join("main.ndjson"), &mut b, 2);
    let fed = t0.elapsed();
    s.commit_base(b).unwrap();
    let secs = t0.elapsed().as_secs_f64();
    let (peak_rss, peak) = sampler.peak();
    stop.store(true, Ordering::Relaxed);
    let reads = reader.join().unwrap_or(0);
    let budget_s = if big(&scale) { 120.0 } else { 20.0 };
    let budget_mib = if big(&scale) { 1536.0 } else { 512.0 };
    report(
        "store_build",
        &scale,
        secs,
        "s",
        budget_s,
        &format!(
            "{targets} targets; feed+sort {:.1} s, merge+write {:.1} s; old snapshot served ({reads} searches)",
            fed.as_secs_f64(),
            secs - fed.as_secs_f64()
        ),
    );
    report(
        "store_build_peak_rss",
        &scale,
        peak,
        "MiB",
        budget_mib,
        &format!(
            "physical footprint incl. the NDJSON parse pipeline; ps RSS peak {peak_rss:.0} MiB (counts reusable freed pages); before the build: footprint {fp_before:.0} / RSS {rss_before:.0} MiB (old snapshot open and queried)"
        ),
    );
    drop(old);
    let size: u64 = dir_size(&index);
    report(
        "store_index_bytes",
        &scale,
        size as f64 / 1e6,
        "MB",
        if big(&scale) { 2000.0 } else { 400.0 },
        "T1 base, no aspect records",
    );
    assert!(secs <= 3.0 * budget_s && peak <= 3.0 * budget_mib);
}

fn dir_size(p: &Path) -> u64 {
    std::fs::read_dir(p)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| {
                    let p = e.path();
                    if p.is_dir() { dir_size(&p) } else { e.metadata().map_or(0, |m| m.len()) }
                })
                .sum()
        })
        .unwrap_or(0)
}

/// Child: open, steady RSS, query latencies, a patch of the largest package, compaction.
#[test]
#[ignore = "child of perf_ref"]
fn ref_child_query() {
    let Some((_, index, scale)) = ref_env() else { return };
    let r5 = big(&scale);
    let (rss0, _) = mem_mib();
    let t0 = Instant::now();
    let mut store = Store::open(store_cfg(&index, &scale)).unwrap();
    let open_ms = ms(t0.elapsed());
    report("store_open", &scale, open_ms, "ms", if r5 { 3000.0 } else { 1000.0 }, "MANIFEST + resident arrays");
    let snap = store.snapshot();
    let tok = CancelToken::new();
    let st = snap.stats();
    println!(
        "index: {} targets, {} packages, {} files, resident arrays {:.1} MiB",
        st.targets,
        st.packages,
        st.files,
        snap.resident_bytes() as f64 / 1048576.0
    );
    // Query mix: random substrings (1–12 bytes) of random names and labels.
    let mut rng = Lcg::new(7);
    let ids: Vec<TargetId> = (0..2000).map(|_| TargetId(rng.below(st.targets as usize) as u32)).collect();
    let mut queries: Vec<String> = Vec::new();
    for (i, &id) in ids.iter().enumerate().take(1200) {
        let Some(l) = snap.label(id) else { continue };
        let src = if i % 4 == 0 { l.clone() } else { l.rsplit_once(':').map_or(l.clone(), |(_, n)| n.to_string()) };
        let len = 1 + (i % 12).min(src.len().saturating_sub(1));
        let start = rng.below(src.len() - len + 1);
        if let Some(q) = src.get(start..start + len) {
            queries.push(if i % 5 == 0 { q.to_uppercase() } else { q.to_string() });
        }
    }
    for q in queries.iter().take(50) {
        snap.search(q, &SearchFilter::default(), 50, None, &tok).unwrap();
    }
    let mut lat = Vec::new();
    let mut by_len: Vec<Vec<f64>> = vec![Vec::new(); 13];
    let mut slow: Vec<(f64, String, Option<u64>)> = Vec::new();
    for q in &queries {
        let t = Instant::now();
        let page = snap.search(q, &SearchFilter::default(), 50, None, &tok).unwrap();
        let d = ms(t.elapsed());
        slow.push((d, q.clone(), page.total));
        assert!(!page.items.is_empty() || q.contains(['/', ':']), "query {q:?} found nothing");
        lat.push(d);
        if let Some(v) = by_len.get_mut(q.len().min(12)) {
            v.push(d);
        }
    }
    slow.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    println!(
        "index: slowest queries {:?}",
        slow.iter().take(8).map(|(d, q, n)| format!("{q:?} {d:.1}ms total={n:?}")).collect::<Vec<_>>()
    );
    let p50 = percentile(&mut lat.clone(), 0.5);
    let p99 = percentile(&mut lat, 0.99);
    let per_len: Vec<String> = by_len
        .iter_mut()
        .enumerate()
        .filter(|(_, v)| !v.is_empty())
        .map(|(i, v)| format!("{i}B:{:.1}", percentile(v, 0.99)))
        .collect();
    check(
        "store_search_p50",
        &scale,
        p50,
        "ms",
        if r5 { 15.0 } else { 5.0 },
        &format!("{} queries, 50 hits", queries.len()),
    );
    check(
        "store_search_p99",
        &scale,
        p99,
        "ms",
        if r5 { 30.0 } else { 10.0 },
        &format!("p99 by query length {}", per_len.join(" ")),
    );
    // owners / resolve / package lookup: cold (block cache cleared before each) and warm.
    let mut files: Vec<String> = Vec::new();
    for &id in ids.iter().take(400) {
        if let Ok(s) = snap.summary(id)
            && let Some(f) = s.srcs.first()
        {
            files.push(f.clone());
        }
    }
    let mut cold = Vec::new();
    let mut warm = Vec::new();
    for f in &files {
        snap.clear_cache();
        let t = Instant::now();
        let o = snap.owners(f, &tok).unwrap();
        cold.push(ms(t.elapsed()));
        assert!(!o.is_empty());
        let t = Instant::now();
        snap.owners(f, &tok).unwrap();
        warm.push(ms(t.elapsed()));
    }
    check("store_owners_cold_p99", &scale, percentile(&mut cold, 0.99), "ms", 5.0, "block cache cleared before each");
    check("store_owners_warm_p99", &scale, percentile(&mut warm, 0.99), "ms", 1.0, "");
    let mut res = Vec::new();
    for &id in ids.iter().take(400) {
        let Some(l) = snap.label(id) else { continue };
        let (pkg, name) = l.trim_start_matches("//").split_once(':').unwrap_or(("", ""));
        snap.clear_cache();
        let t = Instant::now();
        let r = snap.resolve(pkg, &format!(":{name}"));
        res.push(ms(t.elapsed()));
        assert!(matches!(r, gd_index::Resolution::Target { .. }));
        let t = Instant::now();
        let _ = snap.package("", pkg);
        res.push(ms(t.elapsed()));
    }
    check("store_resolve_cold_p99", &scale, percentile(&mut res, 0.99), "ms", 5.0, "resolve + package.lookup, cold");
    let mut tree = Vec::new();
    let top = snap.children(&NodeKey::default(), &TreeFilter::default(), None, &PageReq::default(), &tok).unwrap();
    for n in top.items.iter().take(30) {
        let t = Instant::now();
        let p = snap.children(&n.key, &TreeFilter::default(), None, &PageReq::default(), &tok).unwrap();
        tree.push(ms(t.elapsed()));
        if let Some(c) = p.items.first() {
            let t = Instant::now();
            snap.children(&c.key, &TreeFilter::default(), None, &PageReq::default(), &tok).unwrap();
            tree.push(ms(t.elapsed()));
        }
    }
    // The largest package (first page of 500 + "more…").
    let (huge, huge_n) = (0..st.packages.min(u64::from(u32::MAX)) as u32)
        .filter_map(|p| {
            snap.package_targets(PkgId(p), &KindFilter::Any, &PageReq::first(1))
                .ok()
                .map(|pg| (p, pg.total.unwrap_or(0)))
        })
        .max_by_key(|x| x.1)
        .unwrap_or((0, 0));
    let (_, huge_path) = snap.pkg_key(PkgId(huge)).unwrap_or_default();
    let t = Instant::now();
    let page = snap
        .children(&NodeKey(format!("p:{huge_path}")), &TreeFilter::default(), None, &PageReq::default(), &tok)
        .unwrap();
    tree.push(ms(t.elapsed()));
    assert!(page.items.iter().any(|n| n.kind == gd_index::TreeKind::More));
    check(
        "store_tree_page_p99",
        &scale,
        percentile(&mut tree, 0.99),
        "ms",
        5.0,
        &format!("incl. the {huge_n}-target package's first page"),
    );
    let t = Instant::now();
    let d = snap.complete("//core/", "", CompleteMode::Labels, 100, &tok).unwrap();
    check("store_complete", &scale, ms(t.elapsed()), "ms", 5.0, &format!("{} items", d.items.len()));
    // Steady RSS: index open, idle, block cache warm.
    let (steady_rss, steady) = mem_mib();
    check(
        "store_rss_steady",
        &scale,
        steady,
        "MiB",
        if r5 { 768.0 } else { 256.0 },
        &format!("physical footprint; ps RSS {steady_rss:.0} MiB; at process start {rss0:.0} MiB"),
    );
    // Patch of the largest package: 10 targets changed, 1 removed (S-6).
    let rec = {
        let (r, _) = crate::store::logical_record_pub(&snap, PkgId(huge)).unwrap();
        r
    };
    let mut changed = rec.clone();
    for t in changed.targets.iter_mut().take(10) {
        t.tags.push("patched".into());
    }
    changed.targets.pop();
    drop(snap);
    let before = store.overlay_bytes();
    let t = Instant::now();
    store.apply(vec![DeltaEntry { query_seq: 1 << 40, delta: PackageDelta::Replace(changed) }]).unwrap();
    let patch_ms = ms(t.elapsed());
    let grew = (store.overlay_bytes() - before) as f64 / 1e6;
    check(
        "store_patch_huge",
        &scale,
        patch_ms,
        "ms",
        200.0,
        &format!("{} targets; overlay +{grew:.3} MB (budget 2 MB)", rec.targets.len()),
    );
    assert!(grew <= 2.0, "overlay grew {grew} MB");
    assert!(!store.needs_compaction());
    // Compaction time (decides §5.6.4 partitioning: > 60 s at R5M).
    let t = Instant::now();
    store.compact(&tok).unwrap();
    report("store_compaction", &scale, t.elapsed().as_secs_f64(), "s", 60.0, "full rewrite of base + overlay");
    // Closure over the whole graph from a few roots (T2 estimate, S-2).
    let snap = store.snapshot();
    let roots: Vec<TargetId> = ids.iter().take(20).copied().filter(|&i| snap.label(i).is_some()).collect();
    let t = Instant::now();
    let (n, capped) = snap.closure_size(&roots, None, 200_000, &tok).unwrap();
    report(
        "store_closure_size",
        &scale,
        ms(t.elapsed()),
        "ms",
        1000.0,
        &format!("{n} nodes from 20 roots, capped {capped}"),
    );
}

/// Ref: runs the two children (fresh processes, so RSS is the store's).
#[test]
#[ignore = "perf: scripts/perf.sh (needs GD_STORE_NDJSON)"]
fn perf_ref() {
    if ref_env().is_none() {
        println!("perf_ref: GD_STORE_NDJSON not set; skipped");
        return;
    }
    for child in ["tests::perf::ref_child_build_first", "tests::perf::ref_child_build", "tests::perf::ref_child_query"]
    {
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args(["--ignored", "--exact", child, "--nocapture", "--test-threads=1"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        for l in stdout.lines().filter(|l| l.starts_with("PERF") || l.starts_with("index:")) {
            println!("{l}");
        }
        assert!(out.status.success(), "{child} failed:\n{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
    }
}

/// Diagnostic (daemon steady state, v3 release gate round 2): the process that built the base serves it — a first
/// build into an empty store, the commit, a search suite, then steady footprint / RSS 10 s later. Prints the
/// snapshot's resident bytes and the memory at each step.
#[test]
#[ignore = "diagnostic (needs GD_STORE_NDJSON)"]
fn diag_steady_after_build() {
    let Some((q, index, scale)) = ref_env() else { return };
    let _ = std::fs::remove_dir_all(&index);
    let step = |what: &str| {
        let (r, f) = mem_mib();
        println!("DIAG {what}: footprint {f:.0} MiB, RSS {r:.0} MiB");
    };
    step("start");
    let mut s = Store::open(store_cfg(&index, &scale)).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    feed(&q.join("main.ndjson"), &mut b, 1);
    step("fed");
    s.commit_base(b).unwrap();
    step("committed");
    let snap = s.snapshot();
    println!("DIAG resident {:.1} MiB", snap.resident_bytes() as f64 / 1048576.0);
    let tok = CancelToken::new();
    let mut rng = Lcg::new(7);
    let n = snap.stats().targets as usize;
    let mut lat = Vec::new();
    for i in 0..2000usize {
        let Some(l) = snap.label(TargetId(rng.below(n) as u32)) else { continue };
        let len = 1 + (i % 12).min(l.len().saturating_sub(1));
        let start = rng.below(l.len() - len + 1);
        let Some(q) = l.get(start..start + len) else { continue };
        let t = Instant::now();
        snap.search(q, &SearchFilter::default(), 50, None, &tok).unwrap();
        lat.push(ms(t.elapsed()));
    }
    println!("DIAG search p50 {:.2} p99 {:.2} ms", percentile(&mut lat.clone(), 0.5), percentile(&mut lat, 0.99));
    step("suite");
    std::thread::sleep(Duration::from_secs(10));
    step("steady");
    // The allocator's regions (empty `Malloc Large` = freed blocks waiting for deferred reclaim).
    let pid = std::process::id().to_string();
    if let Ok(o) = std::process::Command::new("vmmap").args(["--summary", &pid]).output() {
        for l in
            String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.starts_with("Malloc") || l.starts_with("Physical"))
        {
            println!("DIAG {l}");
        }
    }
    drop(snap);
    drop(s);
    let _ = std::fs::remove_dir_all(&index);
}

/// Diagnostic: loops the search mix over `GD_STORE_INDEX` for `GD_STORE_LOOP_S` seconds (profile with `sample`).
#[test]
#[ignore = "diagnostic"]
fn diag_search_loop() {
    let Some((_, index, scale)) = ref_env() else { return };
    let store = Store::open(store_cfg(&index, &scale)).unwrap();
    let snap = store.snapshot();
    let tok = CancelToken::new();
    let secs: u64 = std::env::var("GD_STORE_LOOP_S").ok().and_then(|s| s.parse().ok()).unwrap_or(10);
    let qs: Vec<String> = std::env::var("GD_STORE_QUERIES")
        .map(|s| s.split(',').map(str::to_string).collect())
        .unwrap_or_else(|_| vec!["e".into(), "co".into(), "ler".into(), "metrics".into(), "core/".into()]);
    let t0 = Instant::now();
    let mut per: Vec<(String, f64, u32)> = qs.iter().map(|q| (q.clone(), 0.0, 0)).collect();
    while t0.elapsed().as_secs() < secs {
        for (q, tot, n) in per.iter_mut() {
            let t = Instant::now();
            let p = snap.search(q, &SearchFilter::default(), 50, None, &tok).unwrap();
            *tot += ms(t.elapsed());
            *n += 1;
            std::hint::black_box(p);
        }
    }
    for (q, tot, n) in per {
        println!("DIAG {q:?}: {:.2} ms avg over {n}", tot / f64::from(n.max(1)));
    }
}

/// T0 data shaped like the daemon's for the generated workspace (`packages.tsv` next to `main.ndjson`): every package
/// with its BUILD file and two `.bzl` loads.
fn t0_of(q: &Path) -> Option<T0Data> {
    let tsv = std::fs::read_to_string(q.join("packages.tsv")).ok()?;
    let mut packages = Vec::new();
    let mut loads = Vec::new();
    for (i, l) in tsv.lines().enumerate() {
        let pkg = l.split('\t').next().unwrap_or("").to_string();
        let build = if pkg.is_empty() { "BUILD.bazel".to_string() } else { format!("{pkg}/BUILD.bazel") };
        loads.push((
            format!("p:{pkg}"),
            vec![format!("//tools/bzl/l0:f{}.bzl", i % 1500), format!("//tools/bzl/l1:f{}.bzl", i % 7)],
        ));
        packages.push((pkg, build, i as u64 + 1));
    }
    Some(T0Data { packages, loads, walk_ms: 0 })
}

/// `file size hash` per file of the (single) `base-*` directory below `index`, sorted by name.
fn base_files_fingerprint(index: &Path) -> String {
    use std::hash::Hasher;
    let base = std::fs::read_dir(index)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("base-")))
        .unwrap();
    let mut names: Vec<PathBuf> = std::fs::read_dir(&base).unwrap().filter_map(|e| e.ok().map(|e| e.path())).collect();
    names.sort();
    let mut out = String::new();
    for p in names {
        let bytes = std::fs::read(&p).unwrap();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        h.write(&bytes);
        out.push_str(&format!(
            "FILE {} {} {:016x}\n",
            p.file_name().and_then(|n| n.to_str()).unwrap_or(""),
            bytes.len(),
            h.finish()
        ));
    }
    out
}

/// The store commit of a full T1 alone (§1.4 "T1 daemon share", WP23/G3-1): `main.ndjson` is fed once into a build
/// directory with a `shard_done` every 3 000 packages (kept in `GD_STORE_COMMIT_PREP`, default
/// `<ndjson>/../gd-store-commit-prep`); every repetition clones that store, resumes the build with all shards done and
/// times `commit_base` (`GD_STORE_COMMIT_REPS`, default 3; the median is reported). `GD_STORE_TRACE=1` prints the
/// phases.
#[test]
#[ignore = "perf (needs GD_STORE_NDJSON)"]
fn perf_commit_ref() {
    let Some((q, _, scale)) = ref_env() else {
        println!("perf_commit_ref: GD_STORE_NDJSON not set; skipped");
        return;
    };
    let prep =
        std::env::var("GD_STORE_COMMIT_PREP").map(PathBuf::from).unwrap_or_else(|_| q.join("../gd-store-commit-prep"));
    let meta = BaseMeta { t0: t0_of(&q), ..BaseMeta::default() };
    let resume_path = prep.join("resume.json");
    if !resume_path.exists() {
        let _ = std::fs::remove_dir_all(&prep);
        std::fs::create_dir_all(&prep).unwrap();
        let s = Store::open(store_cfg(&prep.join("index"), &scale)).unwrap();
        let mut b = s.begin_base(meta.clone(), None).unwrap();
        let t = Instant::now();
        let (pkgs, targets) = feed(&q.join("main.ndjson"), &mut b, 1);
        let r = b.resume_point();
        println!("prep: {pkgs} packages, {targets} targets fed in {:.1} s", t.elapsed().as_secs_f64());
        drop(b);
        drop(s);
        let done: Vec<String> = r.done.iter().map(|(s, a)| format!("{s},{a}")).collect();
        std::fs::write(&resume_path, format!("{}\n{}\n", r.generation, done.join(" "))).unwrap();
    }
    let text = std::fs::read_to_string(&resume_path).unwrap();
    let mut lines = text.lines();
    let generation: u64 = lines.next().unwrap().parse().unwrap();
    let done: Vec<(u32, u32)> = lines
        .next()
        .unwrap_or("")
        .split_whitespace()
        .map(|p| {
            let (s, a) = p.split_once(',').unwrap();
            (s.parse().unwrap(), a.parse().unwrap())
        })
        .collect();
    let reps: usize = std::env::var("GD_STORE_COMMIT_REPS").ok().and_then(|s| s.parse().ok()).unwrap_or(3);
    let mut times = Vec::new();
    let mut last_fp = String::new();
    for rep in 0..reps {
        let work = tempdir("commit-ref");
        let st = std::process::Command::new("cp")
            .args(["-c", "-R"])
            .arg(prep.join("index"))
            .arg(work.join("index"))
            .status()
            .unwrap();
        assert!(st.success());
        let mut s = Store::open(store_cfg(&work.join("index"), &scale)).unwrap();
        let b = s.begin_base(meta.clone(), Some(BuildResume { generation, done: done.clone() })).unwrap();
        crate::fsutil::trace("commit: begin");
        let t = Instant::now();
        s.commit_base(b).unwrap();
        let secs = t.elapsed().as_secs_f64();
        crate::fsutil::trace("commit: end");
        let snap = s.snapshot();
        let st = snap.stats();
        let fp = base_files_fingerprint(&work.join("index"));
        println!("rep {rep}: commit {secs:.2} s; {st:?}");
        if rep == 0 {
            println!("{fp}");
        }
        assert!(last_fp.is_empty() || last_fp == fp, "commit result differs between repetitions");
        last_fp = fp;
        times.push(secs);
        drop(snap);
        drop(s);
        let _ = std::fs::remove_dir_all(&work);
    }
    let med = percentile(&mut times, 0.5);
    report(
        "store_commit_full_t1",
        &scale,
        med,
        "s",
        4.5,
        &format!("median of {reps} commits of a resumed build, all shards done; all: {times:?}"),
    );
}
