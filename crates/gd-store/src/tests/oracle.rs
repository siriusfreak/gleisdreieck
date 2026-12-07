//! The WP21 oracle (§12.1, kind CI): for 200 random workspaces (≤ 20 000 targets each) every query agrees with
//! `gd_index::TargetIndex` — `get`, `targets_for_file`, `executables_for_file`, `package`, **ordered** search top-50
//! (and the next page) — on the committed base, after random overlay deltas (`Replace`, large `Replace` turned into
//! patches, explicit `Patch`, `Delete`, new packages), after a reopen (overlay replay) and after compaction.

use super::util::{cfg, package, random_workspace, target, tempdir};
use crate::record::{edges_of, summary_of};
use crate::*;
use gd_core::testutil::Lcg;
use gd_index::{EdgeKind, KindFilter, PageReq, SearchFilter, TargetIndex};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

type Model = BTreeMap<String, PackageRecord>;

/// Non-trivial answers seen (the oracle must not pass vacuously): owners, executables via dependents, search hits,
/// second pages.
static SEEN: [AtomicU64; 4] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

fn seen(i: usize) {
    if let Some(c) = SEEN.get(i) {
        c.fetch_add(1, Ordering::Relaxed);
    }
}

fn index_of(model: &Model) -> TargetIndex {
    let mut idx = TargetIndex::default();
    for p in model.values() {
        for t in &p.targets {
            let s = summary_of(&p.repo, &p.pkg, &p.build_file, t);
            let mut deps: Vec<String> = Vec::new();
            for (l, k) in edges_of(t) {
                if k != EdgeKind::Data && !deps.contains(&l) {
                    deps.push(l);
                }
            }
            if !deps.is_empty() {
                idx.deps.insert(s.label.clone(), deps);
            }
            idx.targets.push(s);
        }
    }
    idx.finish();
    idx
}

fn queries(rng: &mut Lcg, idx: &TargetIndex) -> Vec<String> {
    let mut q: Vec<String> =
        ["", "a", "ab", "AB", "lib", "Test", "//a", ":x", "core/", "_1", "-", "zzz", "@@//util", "ap"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    for _ in 0..2 {
        // Exact labels (class 0 through the label) and a label prefix spanning package and name.
        if let Some(t) = idx.targets.get(rng.below(idx.targets.len().max(1))) {
            q.push(t.label.clone());
            let cut = t.label.len() - t.name().len() / 2;
            q.push(t.label.get(2..cut).unwrap_or_default().to_string());
        }
    }
    for _ in 0..8 {
        if idx.targets.is_empty() {
            break;
        }
        let t = &idx.targets[rng.below(idx.targets.len())];
        let src = if rng.below(2) == 0 { t.label.clone() } else { t.name().to_string() };
        let bytes = src.as_bytes();
        let len = 1 + rng.below(12.min(bytes.len()));
        let start = rng.below(bytes.len() - len + 1);
        if let Ok(s) = std::str::from_utf8(&bytes[start..start + len]) {
            q.push(if rng.below(3) == 0 { s.to_uppercase() } else { s.to_string() });
        }
    }
    q
}

fn compare(s: &Snapshot, model: &Model, rng: &mut Lcg, ctx: &str) {
    let idx = index_of(model);
    let tok = CancelToken::new();
    // get: every target (and a few misses).
    for t in &idx.targets {
        let id = s.target_id(&t.label).unwrap_or_else(|| panic!("{ctx}: missing {}", t.label));
        assert_eq!(&s.summary(id).unwrap(), t, "{ctx}: summary of {}", t.label);
        let b = s.brief(id).unwrap();
        assert_eq!((b.label.as_str(), b.kind.as_str()), (t.label.as_str(), t.kind.as_str()), "{ctx}");
    }
    if s.stats().targets != idx.targets.len() as u64 {
        let visible: Vec<String> = s.all_targets().map(|t| s.label(t).unwrap()).collect();
        let mut by_pkg: BTreeMap<String, (i64, i64)> = BTreeMap::new();
        for l in &visible {
            by_pkg.entry(l.rsplit_once(':').unwrap().0.to_string()).or_default().0 += 1;
        }
        for t in &idx.targets {
            by_pkg.entry(t.label.rsplit_once(':').unwrap().0.to_string()).or_default().1 += 1;
        }
        for p in s.ov.pkgs.values() {
            eprintln!(
                "ov {} visible {} base_n {} body {:?}",
                p.pkg,
                p.visible,
                p.base_n,
                match &p.body {
                    crate::overlay::OvBody::Patch { upserts, removes, .. } => format!(
                        "patch ups {:?} rem {:?}",
                        upserts.iter().map(|t| &t.rec.name).collect::<Vec<_>>(),
                        removes
                    ),
                    crate::overlay::OvBody::Full { targets, .. } => format!("full {}", targets.len()),
                    _ => "deleted".into(),
                }
            );
        }
        for (p, (a, b)) in by_pkg {
            if a != b {
                eprintln!("{ctx}: package {p}: store {a} index {b}");
            }
        }
    }
    assert_eq!(s.stats().targets, idx.targets.len() as u64, "{ctx}: target count");
    for miss in ["//nope:x", "//core:missing0"] {
        assert_eq!(s.target_id(miss).is_some(), idx.get(miss).is_some(), "{ctx}: {miss}");
    }
    // Files: owners and executables.
    let mut files: BTreeSet<String> = BTreeSet::new();
    for t in &idx.targets {
        files.extend(t.srcs.iter().cloned());
        files.extend(t.main_file.iter().cloned());
    }
    files.insert("no/such/file.java".into());
    let files: Vec<String> = files.into_iter().collect();
    for (i, f) in files.iter().enumerate() {
        let want: Vec<&str> = idx.targets_for_file(f).iter().map(|t| t.label.as_str()).collect();
        let got: Vec<String> = s.owners(f, &tok).unwrap().iter().map(|&i| s.label(i).unwrap()).collect();
        assert_eq!(got, want, "{ctx}: owners of {f}");
        if !got.is_empty() {
            seen(0);
        }
        if i % 3 == 0 || files.len() < 300 {
            let want: Vec<&str> = idx.executables_for_file(f).iter().map(|t| t.label.as_str()).collect();
            let got: Vec<String> =
                s.executables_for_file(f, 5, &tok).unwrap().iter().map(|&i| s.label(i).unwrap()).collect();
            assert_eq!(got, want, "{ctx}: executables of {f}");
            if !want.is_empty() && idx.targets_for_file(f).iter().all(|t| !t.is_runnable()) {
                seen(1);
            }
        }
    }
    // Packages.
    for p in model.keys() {
        let want: Vec<&str> = idx.package(p).iter().map(|t| t.label.as_str()).collect();
        let pid = s.package("", p).unwrap_or_else(|| panic!("{ctx}: package {p}"));
        let got: Vec<String> = s
            .package_targets(pid, &KindFilter::Any, &PageReq::first(100_000))
            .unwrap()
            .items
            .into_iter()
            .map(|b| b.label)
            .collect();
        assert_eq!(got, want, "{ctx}: package {p}");
    }
    // Ordered search, first and second page.
    for q in queries(rng, &idx) {
        let want: Vec<&str> = idx.search(&q, 100).iter().map(|t| t.label.as_str()).collect();
        let page = s.search(&q, &SearchFilter::default(), 50, None, &tok).unwrap();
        let got: Vec<&str> = page.items.iter().map(|h| h.target.label.as_str()).collect();
        assert_eq!(got, want[..want.len().min(50)], "{ctx}: search {q:?}");
        if !got.is_empty() && !q.is_empty() {
            seen(2);
        }
        if want.len() > 50 {
            let next = page.next.clone().unwrap_or_else(|| panic!("{ctx}: search {q:?} without next"));
            let page2 = s.search(&q, &SearchFilter::default(), 50, Some(&next), &tok).unwrap();
            let got2: Vec<&str> = page2.items.iter().map(|h| h.target.label.as_str()).collect();
            assert_eq!(got2, want[50..], "{ctx}: search {q:?} page 2");
            seen(3);
        }
        if let Some(total) = page.total {
            assert_eq!(total, idx.search(&q, usize::MAX).len() as u64, "{ctx}: total of {q:?}");
        }
    }
}

/// Random deltas, applied to the store and the model alike.
fn deltas(rng: &mut Lcg, model: &mut Model, seq: &mut u64) -> Vec<DeltaEntry> {
    let mut out = Vec::new();
    let keys: Vec<String> = model.keys().cloned().collect();
    for _ in 0..1 + rng.below(6) {
        *seq += 1;
        let choice = rng.below(10);
        if choice < 4 && !keys.is_empty() {
            // Replace an existing package: drop some targets, change some, add some.
            let k = &keys[rng.below(keys.len())];
            let Some(old) = model.get(k).cloned() else { continue };
            let mut p = old.clone();
            p.targets.retain(|_| rng.below(5) != 0);
            for t in p.targets.iter_mut() {
                if rng.below(4) == 0 {
                    t.srcs.push(format!("{}/changed{}.java", k, rng.below(5)));
                    t.deps.push((
                        format!("//{}:{}", k, old.targets[rng.below(old.targets.len())].name),
                        EdgeKind::Compile,
                    ));
                }
                if rng.below(9) == 0 {
                    t.kind = "java_test".into();
                    t.flags = gd_index::TargetFlags(gd_index::TargetFlags::TEST);
                }
            }
            for i in 0..rng.below(4) {
                let mut t =
                    target(&format!("added{}_{i}", *seq), ["java_binary", "py_test", "java_library"][rng.below(3)]);
                t.srcs.push(format!("{k}/added{i}.java"));
                if let Some(o) = old.targets.first() {
                    t.deps.push((format!("//{k}:{}", o.name), EdgeKind::Runtime));
                }
                p.targets.push(t);
            }
            p.targets.sort_by(|a, b| a.name.cmp(&b.name));
            p.targets.dedup_by(|a, b| a.name == b.name);
            model.insert(k.clone(), p.clone());
            out.push(DeltaEntry { query_seq: *seq, delta: PackageDelta::Replace(p) });
        } else if choice < 6 && !keys.is_empty() {
            // Explicit patch.
            let k = &keys[rng.below(keys.len())];
            let Some(mut p) = model.get(k).cloned() else { continue };
            let mut removes = Vec::new();
            if !p.targets.is_empty() && rng.below(2) == 0 {
                removes.push(p.targets[rng.below(p.targets.len())].name.clone());
            }
            let mut up = target(&format!("patched{}", *seq), "java_test");
            up.srcs.push(format!("{k}/patched.java"));
            up.deps.push(("//core:missing0".into(), EdgeKind::Compile));
            p.targets.retain(|t| !removes.contains(&t.name));
            p.targets.push(up.clone());
            p.targets.sort_by(|a, b| a.name.cmp(&b.name));
            model.insert(k.clone(), p);
            out.push(DeltaEntry {
                query_seq: *seq,
                delta: PackageDelta::Patch { repo: String::new(), pkg: k.clone(), upserts: vec![up], removes },
            });
        } else if choice < 8 {
            // A new package depending on an existing target.
            let k = format!("new/p{}", *seq);
            let mut t = target("fresh", "java_binary");
            t.srcs.push(format!("{k}/Fresh.java"));
            if let Some(o) = keys
                .first()
                .and_then(|k| model.get(k))
                .and_then(|p| p.targets.first().map(|t| (p.pkg.clone(), t.name.clone())))
            {
                t.deps.push((format!("//{}:{}", o.0, o.1), EdgeKind::Compile));
            }
            let mut lib = target("freshlib", "java_library");
            lib.srcs.push(format!("{k}/FreshLib.java"));
            let p = package(&k, vec![t, lib]);
            model.insert(k, p.clone());
            out.push(DeltaEntry { query_seq: *seq, delta: PackageDelta::Replace(p) });
        } else if !keys.is_empty() {
            let k = keys[rng.below(keys.len())].clone();
            if model.remove(&k).is_some() {
                out.push(DeltaEntry { query_seq: *seq, delta: PackageDelta::Delete { repo: String::new(), pkg: k } });
            }
        }
    }
    out
}

fn one_workspace(seed: u64) {
    // Durability is the crash tests' subject; the oracle skips fsync on its threads.
    crate::fsutil::NO_SYNC.with(|c| c.set(true));
    let mut rng = Lcg::new(seed);
    let big = seed.is_multiple_of(20);
    let n_pkgs = 1 + rng.below(if big { 600 } else { 100 });
    let max_t = 1 + rng.below(if big { 60 } else { 20 });
    let pkgs = random_workspace(&mut rng, n_pkgs, max_t);
    let mut model: Model = pkgs.iter().map(|p| (p.pkg.clone(), p.clone())).collect();
    let n_targets: usize = model.values().map(|p| p.targets.len()).sum();
    assert!(n_targets <= 20_000);
    let dir = tempdir(&format!("oracle-{seed}"));
    let mut c = cfg(&dir);
    c.compaction.patch_threshold_targets = 8;
    let mut store = Store::open(c.clone()).unwrap();
    let mut b = store.begin_base(BaseMeta::default(), None).unwrap();
    for (i, p) in pkgs.into_iter().enumerate() {
        b.add_package(p, (i % 3) as u32, 0, 1 + i as u64).unwrap();
    }
    for s in 0..3 {
        b.shard_done(s, 0).unwrap();
    }
    store.commit_base(b).unwrap();
    compare(&store.snapshot(), &model, &mut rng, &format!("seed {seed} base"));
    let mut seq = 1_000_000u64;
    for round in 0..3 {
        let d = deltas(&mut rng, &mut model, &mut seq);
        store.apply(d).unwrap();
        if round == 1 {
            compare(&store.snapshot(), &model, &mut rng, &format!("seed {seed} overlay {round}"));
        }
    }
    drop(store);
    let mut store = Store::open(c).unwrap();
    compare(&store.snapshot(), &model, &mut rng, &format!("seed {seed} reopened"));
    store.compact(&CancelToken::new()).unwrap();
    compare(&store.snapshot(), &model, &mut rng, &format!("seed {seed} compacted"));
    let d = deltas(&mut rng, &mut model, &mut seq);
    store.apply(d).unwrap();
    compare(&store.snapshot(), &model, &mut rng, &format!("seed {seed} after compaction"));
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 200 workspaces on all cores (each seed is independent).
#[test]
fn oracle_200_workspaces() {
    // `GD_STORE_ORACLE_SEEDS=<first>:<count>` widens the run (default 1:200).
    let (first, count) = std::env::var("GD_STORE_ORACLE_SEEDS")
        .ok()
        .and_then(|v| v.split_once(':').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))))
        .unwrap_or((1u64, 200u64));
    let seeds: Vec<u64> = (first..first + count).collect();
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).min(8);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some(&seed) = seeds.get(i) else { break };
                    one_workspace(seed);
                }
            });
        }
    });
    let counts: Vec<u64> = SEEN.iter().map(|c| c.load(Ordering::Relaxed)).collect();
    eprintln!(
        "oracle: owners {}, executables via dependents {}, search hits {}, second pages {}",
        counts[0], counts[1], counts[2], counts[3]
    );
    assert!(counts.iter().all(|&c| c > 100), "{counts:?}");
}

#[test]
#[ignore = "diagnostic: GD_STORE_SEED=<n>"]
fn oracle_one_seed() {
    let seed = std::env::var("GD_STORE_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1);
    one_workspace(seed);
}

/// The parallel, pruned search path (bases ≥ 50 000 targets; shortest-label-first slices, seeded bound, label-tie
/// pruning): ordered pages equal `TargetIndex::search`, once with natural names and once with every label padded to
/// the same length (all ties decided by label bytes).
#[test]
fn oracle_parallel_search() {
    // `GD_STORE_PAR_SEEDS=<n>` runs n seed pairs (default 1).
    let rounds: u64 = std::env::var("GD_STORE_PAR_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    for (round, pad) in (0..rounds).flat_map(|r| [(r, false), (r, true)]) {
        crate::fsutil::NO_SYNC.with(|c| c.set(true));
        let mut rng = Lcg::new(77 + 2 * round + u64::from(pad));
        let mut pkgs = random_workspace(&mut rng, 2600, 45);
        if pad {
            for p in pkgs.iter_mut() {
                for t in p.targets.iter_mut() {
                    let want = 40usize.saturating_sub(p.pkg.len());
                    while t.name.len() < want {
                        t.name.push('x');
                    }
                }
                p.targets.sort_by(|a, b| a.name.cmp(&b.name));
                p.targets.dedup_by(|a, b| a.name == b.name);
            }
        }
        let model: Model = pkgs.iter().map(|p| (p.pkg.clone(), p.clone())).collect();
        let n: usize = model.values().map(|p| p.targets.len()).sum();
        assert!(n >= 50_000, "{n} targets: below the parallel threshold");
        let dir = tempdir("oracle-parallel");
        let mut store = Store::open(cfg(&dir)).unwrap();
        let mut b = store.begin_base(BaseMeta::default(), None).unwrap();
        for p in pkgs {
            b.add_package(p, 0, 0, 1).unwrap();
        }
        b.shard_done(0, 0).unwrap();
        store.commit_base(b).unwrap();
        let s = store.snapshot();
        let idx = index_of(&model);
        let tok = CancelToken::new();
        let mut pruned = 0;
        let mut qs = queries(&mut rng, &idx);
        qs.extend(["e", "er", "r_", "x", "xx", "core", "util/", "api", "Test_1", "ab-"].iter().map(|q| q.to_string()));
        for q in qs {
            let want: Vec<&str> = idx.search(&q, 100).iter().map(|t| t.label.as_str()).collect();
            let page = s.search(&q, &SearchFilter::default(), 50, None, &tok).unwrap();
            let got: Vec<&str> = page.items.iter().map(|h| h.target.label.as_str()).collect();
            assert_eq!(got, want[..want.len().min(50)], "pad {pad}: search {q:?}");
            if want.len() > 50 {
                let page2 = s.search(&q, &SearchFilter::default(), 50, page.next.as_deref(), &tok).unwrap();
                let got2: Vec<&str> = page2.items.iter().map(|h| h.target.label.as_str()).collect();
                assert_eq!(got2, want[50..], "pad {pad}: search {q:?} page 2");
            }
            match page.total {
                Some(total) => assert_eq!(total, idx.search(&q, usize::MAX).len() as u64, "pad {pad}: total of {q:?}"),
                None => pruned += 1,
            }
        }
        assert!(pruned >= 5, "pad {pad}: only {pruned} queries took the pruned path");
        drop(s);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Packages larger than a run record part (512 targets) are written as several parts and streamed into the base
/// (F-5 of the v3 release gate): unsorted targets with duplicated names (the last record of a name wins), competing
/// candidates of the same package (a higher `query_seq` wins; on a tie the later shard), the whole oracle after the
/// commit and after compaction (which rebuilds through the same parts).
#[test]
fn oracle_packages_in_parts() {
    crate::fsutil::NO_SYNC.with(|c| c.set(true));
    let mut rng = Lcg::new(4242);
    let mut pkgs = random_workspace(&mut rng, 12, 1400);
    let mut model: Model = BTreeMap::new();
    let dir = tempdir("oracle-parts");
    let mut store = Store::open(cfg(&dir)).unwrap();
    let mut b = store.begin_base(BaseMeta::default(), None).unwrap();
    let mut big: Vec<String> = Vec::new();
    for (i, p) in pkgs.iter_mut().enumerate() {
        let shard = (i % 3) as u32;
        let want = p.clone();
        if p.targets.len() > 600 {
            big.push(p.pkg.clone());
            // Unsorted, and every 7th name repeated earlier with another kind: the later (original) record wins.
            p.targets.reverse();
            let dups: Vec<TargetRecord> = p
                .targets
                .iter()
                .step_by(7)
                .map(|t| {
                    let mut d = t.clone();
                    d.kind = "genrule".into();
                    d.deps.clear();
                    d
                })
                .collect();
            p.targets.splice(0..0, dups);
            // A losing candidate first: an older query of the package with a different target set.
            let mut old = want.clone();
            old.targets.truncate(old.targets.len() / 2);
            old.targets.push(target("only_in_old", "java_library"));
            b.add_package(old, shard, 0, 1).unwrap();
        }
        b.add_package(p.clone(), shard, 0, 10 + i as u64).unwrap();
        model.insert(want.pkg.clone(), want);
    }
    assert!(big.len() >= 3, "{big:?}: packages in parts");
    // A tie on query_seq: the later shard's record wins.
    let first = model.get(&big[0]).unwrap().clone();
    let mut tie = first.clone();
    tie.targets.push(target("from_the_later_shard", "java_test"));
    b.add_package(first.clone(), 1, 0, 500).unwrap();
    b.add_package(tie.clone(), 2, 0, 500).unwrap();
    model.insert(tie.pkg.clone(), tie);
    for s in 0..3 {
        b.shard_done(s, 0).unwrap();
    }
    store.commit_base(b).unwrap();
    let snap = store.snapshot();
    for p in &big {
        assert!(snap.target_id(&format!("//{p}:only_in_old")).is_none(), "{p}");
    }
    compare(&snap, &model, &mut rng, "parts: base");
    store.compact(&CancelToken::new()).unwrap();
    compare(&store.snapshot(), &model, &mut rng, "parts: compacted");
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
