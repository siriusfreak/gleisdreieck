//! G3-3 (v3 release gate round 3): `file.owners{executables: true}` latency at Ref scale, and its diagnostic loop.
//!
//! `perf_owners_ref` reads the editor probe's file corpus (as `daemon-e2e scale` picks it) from
//! `GD_STORE_NDJSON=<gen>/query` (`cargo xtask gen-scale --emit query-ndjson`) and copies the index at
//! `GD_STORE_INDEX` (default `<ndjson>/../gd-store-index`; build it with `perf_ref` or its child
//! `ref_child_build_first`). `rdeps_across_bases_match_the_full_search` (CI) checks the cross-base dependents walk and
//! the editor memo the fixes added. G4-2 (round 4): the T2 phase runs paced with the sync's store readers;
//! `diag_owners_reads` / `diag_owners_os_cold` show the reads per call and the calls on an index the OS page cache no
//! longer holds (drop it first, e.g. `msync(MS_INVALIDATE)` over each file).

use crate::*;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn percentile(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let i = ((v.len() as f64 - 1.0) * p).round() as usize;
    v.get(i).copied().unwrap_or(0.0)
}

fn ref_env() -> Option<(PathBuf, PathBuf)> {
    let q = PathBuf::from(std::env::var("GD_STORE_NDJSON").ok()?);
    let index = std::env::var("GD_STORE_INDEX").map(PathBuf::from).unwrap_or_else(|_| q.join("../gd-store-index"));
    Some((q, index))
}

/// Prints the measured value; asserts the 3x rule (Ref acceptance is judged at 1x).
fn check(id: &str, value: f64, budget: f64, note: &str) {
    let ok = if value <= budget { "ok" } else { "MISS" };
    println!("PERF {id} R1M {value:.3} ms (budget {budget} ms: {ok}) {note}");
    assert!(value <= 3.0 * budget, "{id}: {value} ms > 3 x {budget}");
}

/// The probe's file corpus (`daemon-e2e` `bench::load_corpus(ndjson, 5000, 1)`): reservoir-sampled query records,
/// their `srcs` as workspace-relative paths.
fn probe_files(ndjson: &Path, max: usize, seed: u64) -> Vec<String> {
    fn lcg(s: &mut u64) -> u64 {
        *s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        *s >> 33
    }
    let f = std::fs::File::open(ndjson).unwrap();
    let mut rng = seed ^ 0x9e37_79b9_7f4a_7c15;
    let mut picked: Vec<String> = Vec::new();
    for (n, line) in std::io::BufReader::with_capacity(1 << 20, f).lines().enumerate() {
        let line = line.unwrap();
        let slot = if picked.len() < max { picked.len() } else { (lcg(&mut rng) % (n as u64 + 1)) as usize };
        if slot < max {
            if slot == picked.len() {
                picked.push(line);
            } else if let Some(p) = picked.get_mut(slot) {
                *p = line;
            }
        }
    }
    let mut out = Vec::new();
    for line in &picked {
        let Ok(q) = gd_bazel_cli::query_out::parse_streamed_jsonproto_line(line) else { continue };
        let Some(t) = TargetRecord::from_query(&q, "") else { continue };
        out.extend(t.srcs.iter().cloned());
    }
    out
}

/// What the daemon's `file.owners{executables: true}` handler reads per path (owners, briefs, executables, aspect).
fn owners_handler(snap: &Snapshot, path: &str, tok: &CancelToken) -> (usize, usize) {
    let ids = snap.owners(path, tok).unwrap();
    let mut n = 0;
    for &id in ids.iter().take(20) {
        let b = snap.brief(id).unwrap();
        let _ = snap.aspect(&b.label);
        n += 1;
    }
    let ex = snap.executables_for_file(path, 5, tok).unwrap();
    for &id in &ex {
        std::hint::black_box(snap.brief(id).unwrap());
    }
    (n, ex.len())
}

/// Per-call results of one pass.
struct Pass {
    ms: Vec<f64>,
    misses: Vec<u64>,
}

/// One pass of the handler's reads over `files`; the snapshot comes from `cur` per call (as the daemon's
/// `QueryContext::snapshot`).
fn pass(cur: &std::sync::RwLock<Arc<Snapshot>>, files: &[String], tok: &CancelToken, cold: bool) -> Pass {
    paced_pass(cur, files, tok, cold, Duration::ZERO)
}

/// [`pass`] with `gap` between the calls (the probe's pace).
fn paced_pass(
    cur: &std::sync::RwLock<Arc<Snapshot>>,
    files: &[String],
    tok: &CancelToken,
    cold: bool,
    gap: Duration,
) -> Pass {
    let first = cur.read().unwrap().clone();
    if cold {
        first.clear_cache();
    }
    let mut out = Pass { ms: Vec::with_capacity(files.len()), misses: Vec::with_capacity(files.len()) };
    for f in files {
        let t = Instant::now();
        let snap = cur.read().unwrap().clone();
        let m0 = snap.cache.counters().1;
        owners_handler(&snap, f, tok);
        out.ms.push(ms(t.elapsed()));
        out.misses.push(snap.cache.counters().1 - m0);
        if !gap.is_zero() {
            std::thread::sleep(gap);
        }
    }
    out
}

/// p50 / p99 / max / count over 3 ms of `v`.
fn stats(v: &[f64]) -> String {
    let over = v.iter().filter(|&&x| x > 3.0).count();
    let (p50, p99, max) =
        (percentile(&mut v.to_vec(), 0.5), percentile(&mut v.to_vec(), 0.99), percentile(&mut v.to_vec(), 1.0));
    format!("n={} p50 {p50:.3} p99 {p99:.3} max {max:.3} ms, {over} > 3 ms", v.len())
}

/// Summarises `reps` passes: every sample, and per file the minimum (its own cost without preemption by other
/// processes); returns (p99 of all, p99 of the per-file minimum).
fn summarise(label: &str, files: &[String], passes: &[Pass]) -> (f64, f64) {
    let all: Vec<f64> = passes.iter().flat_map(|p| p.ms.iter().copied()).collect();
    let min: Vec<f64> = (0..files.len())
        .map(|i| passes.iter().filter_map(|p| p.ms.get(i).copied()).fold(f64::INFINITY, f64::min))
        .collect();
    // Reads that missed the block cache (block loads and point reads) in the first pass.
    let misses: u64 = passes.first().map_or(0, |p| p.misses.iter().sum());
    let max_miss = passes.first().and_then(|p| p.misses.iter().max().copied()).unwrap_or(0);
    let cpu: f64 = min.iter().sum();
    println!("owners {label}: all {}", stats(&all));
    for (i, p) in passes.iter().enumerate() {
        println!("owners {label}: pass {} {}", i + 1, stats(&p.ms));
    }
    if let Some(p) = passes.first() {
        // Time by reads past the block cache (pass 1: on a fresh index copy, also past the OS page cache).
        for (lo, hi) in [(0, 0), (1, 4), (5, 19), (20, 49), (50, u64::MAX)] {
            let v: Vec<f64> =
                p.ms.iter().zip(&p.misses).filter(|(_, m)| (lo..=hi).contains(*m)).map(|(&t, _)| t).collect();
            if !v.is_empty() {
                println!("owners {label}: pass 1, {lo}..={hi} reads: {}", stats(&v));
            }
        }
    }
    println!(
        "owners {label}: per-file min {}; sum {cpu:.1} ms; reads past the block cache per pass {misses} (max {max_miss}/call)",
        stats(&min)
    );
    let mut worst: Vec<(f64, &String)> = min.iter().copied().zip(files.iter()).collect();
    worst.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    for (d, f) in worst.iter().take(3) {
        println!("  {d:.3} ms {f}");
    }
    (percentile(&mut all.clone(), 0.99), percentile(&mut min.clone(), 0.99))
}

/// Ref (G3-3): `file.owners{executables: true}` (the daemon handler's store reads) over the editor probe's corpus at
/// R1M, in probe order. The generator's 50 external repositories are added as bases first, as the daemon indexes
/// fetched repositories (`GD_STORE_OWNERS_EXT=0` skips them). Then `GD_STORE_OWNERS_REPS` (default 5) passes over the
/// first 600 files (about what the probe sends during one T2), each on a cold block cache and an empty editor memo
/// (the first T2 right after the first T1); the same, 1 ms between the calls, while a writer thread publishes a new
/// snapshot with an aspect batch every 50 ms (T2 shards) and two threads read target records through the shared block
/// cache (the sync's own reads); and a repeated pass over the whole corpus (warm cache, memo filled by the pass
/// before). Each call takes the current snapshot, as the daemon's handler does. Budgets: p99 3 ms (the §1.4 editor
/// row) cold and under the writer, 1 ms warm. The per-file minimum over the passes (the call's own cost, without
/// preemption by other processes) is printed next to them: it is the number to compare on a loaded machine.
#[test]
#[ignore = "perf: scripts/perf.sh (needs GD_STORE_NDJSON + a built index)"]
fn perf_owners_ref() {
    let Some((q, index)) = ref_env() else {
        println!("perf_owners_ref: GD_STORE_NDJSON not set; skipped");
        return;
    };
    let reps: usize = std::env::var("GD_STORE_OWNERS_REPS").ok().and_then(|s| s.parse().ok()).unwrap_or(5);
    let all = probe_files(&q.join("main.ndjson"), 5000, 1);
    let files: Vec<String> = all.iter().take(600).cloned().collect();
    // A private copy: the writer appends aspect records.
    let dir = index.with_extension("owners-perf");
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&index, &dir);
    let mut store = Store::open(StoreConfig::new(&dir)).unwrap();
    // The daemon indexes the fetched external repositories (`index_external_repos`) as bases of their own.
    let t = Instant::now();
    let with_ext = std::env::var("GD_STORE_OWNERS_EXT").map_or(true, |v| v != "0");
    let n_ext = if with_ext { add_ext_bases(&mut store, &q.join("ext")) } else { 0 };
    println!("index: {n_ext} external repository bases added in {:.1} s", t.elapsed().as_secs_f64());
    let cur = Arc::new(std::sync::RwLock::new(store.snapshot()));
    let tok = CancelToken::new();
    // Quiet: cold passes.
    let passes: Vec<Pass> = (0..reps).map(|_| pass(&cur, &files, &tok, true)).collect();
    let (cold_all, cold_min) = summarise("cold", &files, &passes);
    // Under T2: a writer publishes aspect batches (100 records of scope targets every 50 ms).
    let stop = Arc::new(AtomicBool::new(false));
    let labels: Vec<String> =
        (0..200_000u32).step_by(7).filter_map(|i| cur.read().unwrap().label(TargetId(i))).collect();
    let writer = {
        let (stop, cur) = (stop.clone(), cur.clone());
        std::thread::spawn(move || {
            let mut n = 0usize;
            while !stop.load(Ordering::Relaxed) {
                let batch: Vec<gd_sync::reduce::InfoSummary> = labels
                    .iter()
                    .skip(n * 100 % labels.len().max(1))
                    .take(100)
                    .map(|l| gd_sync::reduce::InfoSummary {
                        label: l.clone(),
                        kind: "lib".into(),
                        tags: vec!["t".into()],
                        ..Default::default()
                    })
                    .collect();
                store.put_aspect(batch).unwrap();
                *cur.write().unwrap() = store.snapshot();
                n += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            n
        })
    };
    // The sync's own store readers (G4-2): two threads reading target records (64 KiB block loads into the shared
    // cache, i.e. the block shards' locks and evictions) while the editor calls run.
    let readers: Vec<_> = (0..2u32)
        .map(|k| {
            let (stop, cur) = (stop.clone(), cur.clone());
            std::thread::spawn(move || {
                let (mut n, mut id) = (0u64, k * 7919);
                while !stop.load(Ordering::Relaxed) {
                    let snap = cur.read().unwrap().clone();
                    for _ in 0..64 {
                        id = (id + 104_729) % 1_000_000;
                        std::hint::black_box(snap.record(TargetId(id)).ok());
                        n += 1;
                    }
                }
                n
            })
        })
        .collect();
    // Paced (1 ms between calls) so the commits and the readers overlap the calls.
    let passes: Vec<Pass> = (0..reps).map(|_| paced_pass(&cur, &files, &tok, true, Duration::from_millis(1))).collect();
    stop.store(true, Ordering::Relaxed);
    let batches = writer.join().unwrap();
    let records: u64 = readers.into_iter().map(|r| r.join().unwrap()).sum();
    let (t2_all, t2_min) = summarise(
        &format!("cold, writer ({batches} aspect commits) + sync readers ({records} records)"),
        &files,
        &passes,
    );
    // Warm: the whole corpus, twice (the second pass is measured).
    let _ = pass(&cur, &all, &tok, false);
    let warm = [pass(&cur, &all, &tok, false)];
    let (warm_all, _) = summarise("warm (repeat)", &all, &warm);
    check(
        "store_owners_exec_cold_p99",
        cold_all,
        3.0,
        &format!("probe order, {reps} passes; per-file min p99 {cold_min:.3}"),
    );
    check("store_owners_exec_t2_p99", t2_all, 3.0, &format!("with aspect commits; per-file min p99 {t2_min:.3}"));
    check("store_owners_exec_warm_p99", warm_all, 1.0, &format!("{} files", all.len()));
    drop(cur);
    let _ = std::fs::remove_dir_all(&dir);
}

/// One base per `<ext>/*.ndjson` (the generator's external repositories), as the daemon's T1 of a fetched repository
/// commits them.
fn add_ext_bases(store: &mut Store, ext: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(ext) else { return 0 };
    let mut files: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    files.retain(|p| p.extension().is_some_and(|x| x == "ndjson"));
    files.sort();
    let mut n = 0;
    for f in files {
        let mut pkgs: Vec<PackageRecord> = Vec::new();
        let mut repo = String::new();
        for line in std::io::BufReader::new(std::fs::File::open(&f).unwrap()).lines() {
            let line = line.unwrap();
            let Ok(q) = gd_bazel_cli::query_out::parse_streamed_jsonproto_line(&line) else { continue };
            let Some(t) = TargetRecord::from_query(&q, "") else { continue };
            let Some((r, pkg, _)) = crate::record::split_label(&q.label) else { continue };
            repo = r;
            if pkgs.last().is_none_or(|p| p.pkg != pkg) {
                let build_file =
                    q.location.as_deref().and_then(|l| crate::build_file_of_location(l, "")).unwrap_or_default();
                pkgs.push(PackageRecord {
                    repo: repo.clone(),
                    pkg,
                    build_file,
                    build_hash: 0,
                    state: PkgState::Ok,
                    loads: Vec::new(),
                    targets: Vec::new(),
                });
            }
            if let Some(p) = pkgs.last_mut() {
                p.targets.push(t);
            }
        }
        if repo.is_empty() {
            continue;
        }
        let mut b = store.begin_base(BaseMeta { repo, ..BaseMeta::default() }, None).unwrap();
        for p in pkgs {
            b.add_package(p, 0, 0, 1).unwrap();
        }
        b.shard_done(0, 0).unwrap();
        store.commit_base(b).unwrap();
        n += 1;
    }
    n
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&p, &to.join(e.file_name()));
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

/// Diagnostic: per-part timings of `file.owners{executables}` for `GD_STORE_FILES` (comma-separated), looped
/// `GD_STORE_LOOP_S` seconds (profile with `sample`); without `GD_STORE_FILES` the loop runs the probe's first 600 files
/// on a cold block cache and memo, again and again.
#[test]
#[ignore = "diagnostic"]
fn diag_owners_loop() {
    let Some((_, index)) = ref_env() else { return };
    let store = Store::open(StoreConfig::new(&index)).unwrap();
    let snap = store.snapshot();
    let tok = CancelToken::new();
    let files: Vec<String> =
        std::env::var("GD_STORE_FILES").map(|s| s.split(',').map(str::to_string).collect()).unwrap_or_default();
    let secs: u64 = std::env::var("GD_STORE_LOOP_S").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    for f in &files {
        snap.clear_cache();
        for pass in ["cold", "warm"] {
            let t = Instant::now();
            let o = snap.owners(f, &tok).unwrap();
            let t_own = ms(t.elapsed());
            let t = Instant::now();
            let e = snap.executables_for_file(f, 5, &tok).unwrap();
            let t_exec = ms(t.elapsed());
            let t = Instant::now();
            for &id in o.iter().take(20).chain(e.iter()) {
                let b = snap.brief(id).unwrap();
                let _ = snap.aspect(&b.label);
            }
            let t_brief = ms(t.elapsed());
            println!(
                "DIAG {pass} {f}: owners {t_own:.3} exec {t_exec:.3} briefs {t_brief:.3} ms; exec={:?}",
                e.iter().filter_map(|&i| snap.label(i)).collect::<Vec<_>>()
            );
        }
    }
    // Without `GD_STORE_FILES`: the probe's first 600 files on a cold block cache, again and again.
    let (files, cold) = if files.is_empty() {
        let Some((q, _)) = ref_env() else { return };
        (probe_files(&q.join("main.ndjson"), 5000, 1).into_iter().take(600).collect(), true)
    } else {
        (files, false)
    };
    let t0 = Instant::now();
    let mut n = 0u64;
    while t0.elapsed().as_secs() < secs {
        if cold {
            snap.clear_cache();
        }
        for f in &files {
            std::hint::black_box(owners_handler(&snap, f, &tok));
            n += 1;
        }
    }
    if secs > 0 {
        println!("DIAG loop: {n} calls, {:.3} ms avg", ms(t0.elapsed()) / n as f64);
    }
}

/// The cross-base dependents walk before G3-3 (every base searched for an alias of the label, block-cache reads):
/// the reference [`Snapshot::rdeps_with`] must agree with.
fn rdeps_reference(s: &Snapshot, id: TargetId) -> Vec<(TargetId, gd_index::EdgeKind)> {
    let Some((r, p, n)) = s.key_of(id) else { return Vec::new() };
    let mut out = Vec::new();
    for (bi, b) in s.bases.list.iter().enumerate() {
        let alias =
            if b.repo() == r { b.find_pkg(&p).and_then(|pid| b.find_target(pid, &n)) } else { b.find_ext(&r, &p, &n) };
        let Some(a) = alias else { continue };
        for (src, k) in b.rdeps(a).unwrap() {
            if s.base_visible(b, bi, src) {
                out.push((TargetId(s.bases.global(bi, src)), k));
            }
        }
    }
    if let Some(v) = s.ov.rdeps_add.get(crate::record::display(&r, &p, &n).as_str()) {
        out.extend(v.iter().map(|&(src, k)| (TargetId(src), k)));
    }
    out.sort_unstable_by_key(|&(src, k)| (src, k));
    out.dedup();
    out
}

/// G3-3: the dependents walk of the editor path (point reads, bases without ext keys of the label's repository
/// skipped) finds what the full search finds: main ↔ external references in both directions, an external repository
/// referencing another, a node without dependents, before and after an overlay delta.
#[test]
fn rdeps_across_bases_match_the_full_search() {
    use super::util::{cfg, package, target, tempdir};
    use gd_index::EdgeKind;
    let dir = tempdir("owners-rdeps-bases");
    let mut store = Store::open(cfg(&dir)).unwrap();
    let mut lib = target("lib", "java_library");
    lib.srcs = vec!["a/Lib.java".into()];
    lib.deps = vec![("@@maven//:guava".into(), EdgeKind::Compile), ("//b:util".into(), EdgeKind::Runtime)];
    let mut t = target("lib_test", "java_test");
    t.deps = vec![("//a:lib".into(), EdgeKind::Compile)];
    let mut util = target("util", "java_library");
    util.srcs = vec!["b/Util.java".into()];
    let mut bin = target("bin", "java_binary");
    bin.deps = vec![("@@tools//x:y".into(), EdgeKind::Runtime), ("//b:util".into(), EdgeKind::Data)];
    let mut b = store.begin_base(BaseMeta::default(), None).unwrap();
    for (i, p) in
        [package("a", vec![lib, t]), package("b", vec![util]), package("c", vec![bin])].into_iter().enumerate()
    {
        b.add_package(p, 0, 0, i as u64 + 1).unwrap();
    }
    b.shard_done(0, 0).unwrap();
    store.commit_base(b).unwrap();
    // `maven` references the main repository and `tools`; `tools` references `maven`.
    for (repo, pkg, name, deps) in [
        ("maven", "", "guava", vec![("@@//b:util", EdgeKind::Compile), ("@@tools//x:y", EdgeKind::Runtime)]),
        ("tools", "x", "y", vec![("@@maven//:guava", EdgeKind::Compile)]),
        ("lonely", "", "z", vec![]),
    ] {
        let mut b = store.begin_base(BaseMeta { repo: repo.into(), ..BaseMeta::default() }, None).unwrap();
        let mut t = target(name, "java_import");
        t.deps = deps.into_iter().map(|(l, k)| (l.to_string(), k)).collect();
        let mut p = package(pkg, vec![t]);
        p.repo = repo.into();
        p.build_file = String::new();
        b.add_package(p, 0, 0, 1).unwrap();
        b.shard_done(0, 0).unwrap();
        store.commit_base(b).unwrap();
    }
    let check_all = |s: &Snapshot| {
        let mut n = 0;
        for (bi, b) in s.bases.list.iter().enumerate() {
            for local in 0..b.n_nodes() {
                let id = TargetId(s.bases.global(bi, local));
                let want = rdeps_reference(s, id);
                assert_eq!(s.rdeps_with(id, true).unwrap(), want, "{:?}", s.label(id));
                assert_eq!(s.rdeps_with(id, false).unwrap(), want, "{:?}", s.label(id));
                n += usize::from(!want.is_empty());
            }
        }
        n
    };
    let s = store.snapshot();
    assert!(s.bases.list.len() == 4 && check_all(&s) >= 5);
    let guava = s.target_id("@@maven//:guava").unwrap();
    let names: Vec<String> = s.rdeps_of(guava).unwrap().iter().filter_map(|&(i, _)| s.label(i)).collect();
    assert!(names.contains(&"//a:lib".to_string()) && names.contains(&"@@tools//x:y".to_string()), "{names:?}");
    let util = s.target_id("//b:util").unwrap();
    let names: Vec<String> = s.rdeps_of(util).unwrap().iter().filter_map(|&(i, _)| s.label(i)).collect();
    assert!(names.contains(&"@@maven//:guava".to_string()), "{names:?}");
    assert_eq!(
        s.executables_for_file("b/Util.java", 5, &CancelToken::new())
            .unwrap()
            .iter()
            .filter_map(|&i| s.label(i))
            .collect::<Vec<_>>(),
        // `//a:lib_test` through `//a:lib`; `//c:bin` through `@@maven//:guava` → `@@tools//x:y` (its `data` edge
        // to `//b:util` does not count).
        ["//a:lib_test", "//c:bin"]
    );
    // The editor memo answers again, identically.
    let tk = CancelToken::new();
    assert_eq!(s.owners("b/Util.java", &tk).unwrap(), [util]);
    let ex = s.executables_for_file("b/Util.java", 5, &tk).unwrap();
    assert_eq!(s.executables_for_file("b/Util.java", 5, &tk).unwrap(), ex);
    assert_eq!(s.executables_for_file("b/Util.java", 1, &tk).unwrap().len(), 1, "the limit is part of the key");
    // An overlay delta (a new dependent and owner of `b/Util.java`): the overlay path of the walk; the new snapshot
    // does not see the old snapshot's memo.
    let mut d = target("d", "java_binary");
    d.deps = vec![("//b:util".into(), EdgeKind::Compile)];
    d.srcs = vec!["b/Util.java".into()];
    store.apply(vec![DeltaEntry { query_seq: 1 << 40, delta: PackageDelta::Replace(package("d", vec![d])) }]).unwrap();
    let s = store.snapshot();
    check_all(&s);
    let util = s.target_id("//b:util").unwrap();
    let names: Vec<String> = s.rdeps_of(util).unwrap().iter().filter_map(|&(i, _)| s.label(i)).collect();
    assert!(names.contains(&"//d:d".to_string()), "{names:?}");
    let d = s.target_id("//d:d").unwrap();
    assert_eq!(s.owners("b/Util.java", &tk).unwrap(), [util, d], "sorted by label");
    assert_eq!(s.executables_for_file("b/Util.java", 5, &tk).unwrap(), [d], "a runnable owner");
    drop(s);
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// Diagnostic (G4-2): the positioned reads of the probe's first 600 files as exact point reads (the editor path before
/// G4-2): reads per backing file, the heaviest calls, and the page loads a page cache of each size would need over the
/// sequence (the I/Os of a call on an index the OS no longer caches).
#[test]
#[ignore = "diagnostic"]
fn diag_owners_reads() {
    let Some((q, index)) = ref_env() else { return };
    let store = Store::open(StoreConfig::new(&index)).unwrap();
    let snap = store.snapshot();
    let tok = CancelToken::new();
    let files: Vec<String> = probe_files(&q.join("main.ndjson"), 5000, 1).into_iter().take(600).collect();
    crate::cache::EXACT_AB.with(|x| x.set(true));
    let mut per_call: Vec<Vec<(String, u64, u64)>> = Vec::new();
    for f in &files {
        crate::cache::READS.with(|r| r.borrow_mut().clear());
        let o = snap.owners(f, &tok).unwrap();
        let ex = snap.executables_for_file(f, 5, &tok).unwrap();
        let reads = crate::cache::READS.with(|r| std::mem::take(&mut *r.borrow_mut()));
        if reads.len() >= 50 {
            println!("DIAG {f}: {} owners, {} executables, {} reads", o.len(), ex.len(), reads.len());
        }
        per_call.push(reads);
    }
    let mut by_file: std::collections::BTreeMap<&str, (u64, u64)> = Default::default();
    for (n, _, l) in per_call.iter().flatten() {
        let e = by_file.entry(n.as_str()).or_default();
        e.0 += 1;
        e.1 += l;
    }
    for (n, (c, b)) in by_file {
        println!("DIAG {n}: {c} reads, {b} bytes");
    }
    for size in [4096u64, 16384, 65536] {
        let mut seen: std::collections::HashSet<(&str, u64)> = Default::default();
        let (mut loads, mut any, mut three) = (0, 0, 0);
        for call in &per_call {
            let mut n = 0;
            for (f, o, l) in call {
                n += (o / size..=(o + l.max(&1) - 1) / size).filter(|&pg| seen.insert((f.as_str(), pg))).count();
            }
            loads += n;
            any += usize::from(n >= 1);
            three += usize::from(n >= 3);
        }
        println!("DIAG {size} B pages: {loads} loads; {any} calls load a page, {three} load >= 3");
    }
}

/// Diagnostic (G4-2): one pass of the handler's reads over the probe's first 600 files on `GD_STORE_INDEX` itself (no
/// copy, so the OS page cache state is the caller's: drop the index files from it first to see a T2 right after a T1
/// whose written pages the OS has dropped), `GD_STORE_GAP_MS` between the calls; `GD_STORE_EXACT=1`: exact point
/// reads (before G4-2).
#[test]
#[ignore = "diagnostic"]
fn diag_owners_os_cold() {
    let Some((q, index)) = ref_env() else { return };
    let store = Store::open(StoreConfig::new(&index)).unwrap();
    let cur = std::sync::RwLock::new(store.snapshot());
    let tok = CancelToken::new();
    let files: Vec<String> = probe_files(&q.join("main.ndjson"), 5000, 1).into_iter().take(600).collect();
    crate::cache::EXACT_AB.with(|x| x.set(std::env::var_os("GD_STORE_EXACT").is_some()));
    let gap = std::env::var("GD_STORE_GAP_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let p = paced_pass(&cur, &files, &tok, false, Duration::from_millis(gap));
    summarise("os-cold", &files, &[p]);
}
