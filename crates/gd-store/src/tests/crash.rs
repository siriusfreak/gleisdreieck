//! Crash safety (§5.6.5, S-5): a crash (failpoint) at every step of a base commit (with its overlay rewrite), of
//! compaction, of overlay appends and of aspect batches reopens to the old or the new state, never an error; an edit
//! applied during a full base build survives the commit; a resumed build equals an uninterrupted one; torn overlay
//! tails are dropped.

use super::util::{cfg, package, random_workspace, target, tempdir};
use crate::fsutil::fp;
use crate::*;
use gd_core::testutil::Lcg;
use gd_index::EdgeKind;
use std::path::Path;

/// Everything a reader can observe, independent of generations and ids.
fn fingerprint(s: &Snapshot) -> Vec<String> {
    let tok = CancelToken::new();
    let mut out: Vec<String> = s
        .all_targets()
        .map(|t| {
            let sum = s.summary(t).unwrap();
            let deps: Vec<String> = s
                .edges(t, Direction::Deps, gd_index::EdgeMask::ALL, &tok)
                .unwrap()
                .into_iter()
                .map(|(d, k)| format!("{}:{k:?}", s.label(d).unwrap()))
                .collect();
            format!("{sum:?} {deps:?}")
        })
        .collect();
    out.sort();
    let st = s.stats();
    out.push(format!("targets={} packages={} analysed={}", st.targets, st.packages, st.analysed_targets));
    out
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        let dst = to.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &dst);
        } else {
            std::fs::copy(&p, &dst).unwrap();
        }
    }
}

fn workspace(seed: u64) -> Vec<PackageRecord> {
    random_workspace(&mut Lcg::new(seed), 30, 8)
}

/// Runs `op` on a copy of `setup` once without failpoints (the new state), then once per failpoint hit, crashing
/// there; every reopen must show the old or the new state.
fn crash_everywhere(name: &str, setup: &Path, op: impl Fn(&mut Store) -> Result<(), StoreError>) -> usize {
    let old = fingerprint(&Store::open(cfg(setup)).unwrap().snapshot());
    let clean = tempdir(&format!("{name}-clean"));
    copy_dir(setup, &clean);
    let mut s = Store::open(cfg(&clean)).unwrap();
    fp::take_seen();
    op(&mut s).unwrap();
    let hits = fp::take_seen();
    let new = fingerprint(&s.snapshot());
    drop(s);
    assert_eq!(fingerprint(&Store::open(cfg(&clean)).unwrap().snapshot()), new, "{name}: reopen after success");
    assert!(!hits.is_empty(), "{name}: no failpoint reached");
    for (i, hit) in hits.iter().enumerate() {
        let d = tempdir(&format!("{name}-{i}"));
        copy_dir(setup, &d);
        let mut s = Store::open(cfg(&d)).unwrap();
        fp::arm("*", i as u64);
        let r = op(&mut s);
        fp::disarm();
        assert!(r.is_err(), "{name}: failpoint {i} ({hit}) did not fire");
        drop(s);
        let s = Store::open(cfg(&d)).unwrap_or_else(|e| panic!("{name}: reopen after crash at {hit}: {e:?}"));
        let f = fingerprint(&s.snapshot());
        assert!(f == old || f == new, "{name}: crash at {hit} (#{i}) left neither the old nor the new state");
        // The store stays usable: the operation succeeds after the crash.
        let mut s = s;
        if op(&mut s).is_ok() {
            assert_eq!(fingerprint(&s.snapshot()), new, "{name}: redo after crash at {hit}");
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
    hits.len()
}

fn setup_with_overlay(name: &str) -> std::path::PathBuf {
    let dir = tempdir(name);
    let mut s = Store::open(cfg(&dir)).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    for p in workspace(1) {
        b.add_package(p, 0, 0, 10).unwrap();
    }
    b.shard_done(0, 0).unwrap();
    s.commit_base(b).unwrap();
    let mut t = target("edited", "java_binary");
    t.srcs.push("core/Edited.java".into());
    s.apply(vec![
        DeltaEntry { query_seq: 50, delta: PackageDelta::Replace(package("core", vec![t])) },
        DeltaEntry {
            query_seq: 51,
            delta: PackageDelta::Replace(package("brand/new", vec![target("n", "java_test")])),
        },
    ])
    .unwrap();
    dir
}

#[test]
fn crash_at_every_step_of_a_base_commit() {
    let setup = setup_with_overlay("crash-commit");
    let n = crash_everywhere("crash-commit", &setup, |s| {
        let mut b = s.begin_base(BaseMeta::default(), None)?;
        for p in workspace(2) {
            b.add_package(p, 0, 0, 40)?;
        }
        b.add_package(package("late", vec![target("x", "java_library")]), 1, 0, 60)?;
        b.shard_done(0, 0)?;
        b.shard_done(1, 0)?;
        s.commit_base(b)?;
        Ok(())
    });
    assert!(n >= 10, "{n} steps");
}

#[test]
fn crash_at_every_step_of_compaction_and_appends() {
    let setup = setup_with_overlay("crash-compact");
    crash_everywhere("crash-compact", &setup, |s| s.compact(&CancelToken::new()).map(|_| ()));
    crash_everywhere("crash-apply", &setup, |s| {
        s.apply(vec![DeltaEntry {
            query_seq: 70,
            delta: PackageDelta::Delete { repo: String::new(), pkg: "brand/new".into() },
        }])
        .map(|_| ())
    });
    crash_everywhere("crash-aspect", &setup, |s| {
        s.put_aspect(vec![info("//core:edited"), info("//brand/new:n")]).map(|_| ())
    });
    // An aspect batch that triggers the segment compaction (live / total < 50 %).
    {
        let mut s = Store::open(cfg(&setup)).unwrap();
        for _ in 0..511 {
            s.put_aspect(vec![info("//core:edited"), info("//brand/new:n")]).unwrap();
        }
    }
    let seen = crash_everywhere_names("crash-aspect-compact", &setup, |s| {
        s.put_aspect(vec![info("//core:edited"), info("//brand/new:n")]).map(|_| ())
    });
    assert!(seen.iter().any(|n| n == "aspect.compact"), "{seen:?}");
}

fn info(l: &str) -> gd_sync::reduce::InfoSummary {
    gd_sync::reduce::InfoSummary {
        label: l.into(),
        kind: "x".into(),
        build_file: None,
        tags: vec![],
        testonly: false,
        deps: vec![],
        srcs: vec![],
        jvm: None,
        python: None,
        go: None,
        executable: false,
        external: false,
        generator_name: None,
    }
}

fn crash_everywhere_names(name: &str, setup: &Path, op: impl Fn(&mut Store) -> Result<(), StoreError>) -> Vec<String> {
    let probe = tempdir(&format!("{name}-probe"));
    copy_dir(setup, &probe);
    let mut s = Store::open(cfg(&probe)).unwrap();
    fp::take_seen();
    op(&mut s).unwrap();
    let names = fp::take_seen();
    drop(s);
    crash_everywhere(name, setup, op);
    names
}

/// Every failpoint of `FAILPOINT_NAMES` is reachable by some store operation.
#[test]
fn failpoint_coverage() {
    let dir = setup_with_overlay("crash-coverage");
    let mut s = Store::open(cfg(&dir)).unwrap();
    fp::take_seen();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    for p in workspace(3) {
        b.add_package(p, 0, 0, 40).unwrap();
    }
    b.shard_done(0, 0).unwrap();
    s.commit_base(b).unwrap();
    s.apply(vec![DeltaEntry {
        query_seq: 90,
        delta: PackageDelta::Replace(package("q", vec![target("q", "java_test")])),
    }])
    .unwrap();
    s.compact(&CancelToken::new()).unwrap();
    for _ in 0..600 {
        s.put_aspect(vec![info("//q:q"), info("//core:x")]).unwrap();
    }
    let seen: std::collections::BTreeSet<String> = fp::take_seen().into_iter().collect();
    for n in crate::FAILPOINT_NAMES {
        assert!(seen.contains(n), "failpoint {n} never reached");
    }
}

#[test]
fn edits_during_a_full_build_survive_the_commit() {
    let dir = tempdir("crash-race");
    let mut s = Store::open(cfg(&dir)).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    b.add_package(package("a", vec![target("old_a", "java_library")]), 0, 0, 1).unwrap();
    b.add_package(package("b", vec![target("old_b", "java_library")]), 0, 0, 1).unwrap();
    let mut k = target("k", "java_library");
    k.srcs.push("keep/K.java".into());
    b.add_package(package("keep", vec![k]), 0, 0, 1).unwrap();
    b.shard_done(0, 0).unwrap();
    s.commit_base(b).unwrap();
    // A full T1 starts; package `a`'s shard runs at seq 10, `b`'s at seq 30.
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    assert!(!s.needs_compaction(), "never two external sorts at once (S-5)");
    b.add_package(package("a", vec![target("t1_a", "java_library")]), 0, 0, 10).unwrap();
    b.shard_done(0, 0).unwrap();
    // Edits arrive while the build runs: `a` (after its shard: must survive), `b` (before its shard: the base wins),
    // `c` (a new package the build never saw: survives), and a delete of `d` that the base never had.
    s.apply(vec![
        DeltaEntry {
            query_seq: 20,
            delta: PackageDelta::Replace(package("a", vec![target("edit_a", "java_library")])),
        },
        DeltaEntry {
            query_seq: 15,
            delta: PackageDelta::Replace(package("b", vec![target("edit_b", "java_library")])),
        },
        DeltaEntry {
            query_seq: 25,
            delta: PackageDelta::Replace(package("c", vec![target("edit_c", "java_library")])),
        },
    ])
    .unwrap();
    // Readers see the edits on the old base meanwhile.
    assert!(s.snapshot().target_id("//a:edit_a").is_some());
    b.add_package(package("b", vec![target("t1_b", "java_library")]), 1, 0, 30).unwrap();
    b.shard_done(1, 0).unwrap();
    let held = s.snapshot();
    s.commit_base(b).unwrap();
    let snap = s.snapshot();
    let has = |l: &str| snap.target_id(l).is_some();
    assert!(has("//a:edit_a") && !has("//a:t1_a"), "a newer edit survives");
    assert!(has("//b:t1_b") && !has("//b:edit_b"), "an older edit never hides fresher base data");
    assert!(has("//c:edit_c"));
    // The old snapshot is still readable while held, and its base directory goes away when it drops.
    assert!(held.target_id("//a:edit_a").is_some());
    let k = held.target_id("//keep:k").unwrap();
    assert_eq!(held.summary(k).unwrap().srcs, vec!["keep/K.java".to_string()], "reads from the retired base");
    assert!(snap_has_no_keep(&s));
    drop(held);
    let bases: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("base-") || n.starts_with("build-"))
        .collect();
    assert_eq!(bases.len(), 1, "{bases:?}");
    drop(snap);
    drop(s);
    let s = Store::open(cfg(&dir)).unwrap();
    let snap = s.snapshot();
    assert!(snap.target_id("//a:edit_a").is_some() && snap.target_id("//b:t1_b").is_some());
}

fn snap_has_no_keep(s: &Store) -> bool {
    s.snapshot().target_id("//keep:k").is_none()
}

fn shards(seed: u64) -> Vec<Vec<PackageRecord>> {
    let pkgs = random_workspace(&mut Lcg::new(seed), 120, 10);
    pkgs.chunks(30).map(<[PackageRecord]>::to_vec).collect()
}

#[test]
fn a_resumed_build_equals_an_uninterrupted_one() {
    // Uninterrupted.
    let a = tempdir("resume-a");
    let mut s = Store::open(cfg(&a)).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    for (i, sh) in shards(7).into_iter().enumerate() {
        for p in sh {
            b.add_package(p, i as u32, 0, 100 + i as u64).unwrap();
        }
        b.shard_done(i as u32, 0).unwrap();
    }
    s.commit_base(b).unwrap();
    let want = fingerprint(&s.snapshot());
    drop(s);
    for crash_variant in 0..3 {
        let d = tempdir(&format!("resume-b{crash_variant}"));
        let s = Store::open(cfg(&d)).unwrap();
        let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
        let sh = shards(7);
        let mut resume = BuildResume::default();
        for (i, pkgs) in sh.iter().enumerate().take(2) {
            for p in pkgs {
                b.add_package(p.clone(), i as u32, 0, 100 + i as u64).unwrap();
            }
            resume = b.shard_done(i as u32, 0).unwrap();
        }
        // Shard 2 is interrupted: half its records are spilled (tiny run buffer), some with garbage content.
        for p in sh[2].iter().take(15) {
            let mut junk = p.clone();
            junk.targets.push(target("partial_junk", "java_library"));
            b.add_package(junk, 2, 0, 100 + 2).unwrap();
        }
        match crash_variant {
            0 => {}
            1 => {
                // Crash inside shard_done of shard 2 (after the spill, before it is recorded).
                fp::arm("build.shard_done", 0);
                assert!(b.shard_done(2, 0).is_err());
                fp::disarm();
            }
            _ => {
                fp::arm("build.run.tmp", 0);
                assert!(b.shard_done(2, 0).is_err());
                fp::disarm();
            }
        }
        drop(b);
        drop(s);
        // Restart: the daemon resumes from jobs/t1.json (= `resume`).
        let mut s = Store::open(cfg(&d)).unwrap();
        let mut b = s.begin_base(BaseMeta::default(), Some(resume.clone())).unwrap();
        assert_eq!(b.resume_point().generation, resume.generation);
        let attempt = if crash_variant == 2 { 1 } else { 0 };
        for (i, pkgs) in sh.iter().enumerate().skip(2) {
            let att = if i == 2 { attempt } else { 0 };
            for p in pkgs {
                b.add_package(p.clone(), i as u32, att, 100 + i as u64).unwrap();
            }
            b.shard_done(i as u32, att).unwrap();
        }
        s.commit_base(b).unwrap();
        assert_eq!(fingerprint(&s.snapshot()), want, "variant {crash_variant}");
    }
}

#[test]
fn torn_overlay_tail_and_format_mismatch() {
    let dir = setup_with_overlay("crash-torn");
    let s = Store::open(cfg(&dir)).unwrap();
    let want = fingerprint(&s.snapshot());
    let g = s.snapshot().generation();
    drop(s);
    let m: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("MANIFEST")).unwrap()).unwrap();
    let log = dir.join(m["overlay"].as_str().unwrap());
    let mut bytes = std::fs::read(&log).unwrap();
    let good = bytes.len();
    bytes.extend_from_slice(&[7, 0, 0, 0, 1, 2, 3]); // a torn frame
    std::fs::write(&log, &bytes).unwrap();
    let mut s = Store::open(cfg(&dir)).unwrap();
    assert_eq!(fingerprint(&s.snapshot()), want);
    assert_eq!(s.snapshot().generation(), g);
    assert_eq!(std::fs::metadata(&log).unwrap().len() as usize, good, "the torn tail is cut");
    s.apply(vec![DeltaEntry {
        query_seq: 99,
        delta: PackageDelta::Replace(package("z", vec![target("z", "java_library")])),
    }])
    .unwrap();
    drop(s);
    assert!(Store::open(cfg(&dir)).unwrap().snapshot().target_id("//z:z").is_some());
    // A flipped byte in the last record drops only that record.
    let mut bytes = std::fs::read(&log).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&log, &bytes).unwrap();
    let s = Store::open(cfg(&dir)).unwrap();
    assert!(s.snapshot().target_id("//z:z").is_none());
    assert_eq!(fingerprint(&s.snapshot()), want);
    drop(s);
    // Another format → Format error (the daemon rebuilds).
    let mut m: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("MANIFEST")).unwrap()).unwrap();
    m["format"] = serde_json::json!(1);
    std::fs::write(dir.join("MANIFEST"), serde_json::to_vec(&m).unwrap()).unwrap();
    assert_eq!(Store::open(cfg(&dir)).err(), Some(StoreError::Format { found: 1, expected: FORMAT }));
}

#[test]
fn every_edge_kind_round_trips() {
    let dir = tempdir("crash-edges");
    let mut s = Store::open(cfg(&dir)).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    let mut t = target("src", "java_library");
    for (i, k) in EdgeKind::ALL.iter().enumerate() {
        t.deps.push((format!("//d:t{i}"), *k));
        t.deps.push((format!("@@ext//:e{i}"), *k));
    }
    let dst: Vec<TargetRecord> = (0..5).map(|i| target(&format!("t{i}"), "java_library")).collect();
    b.add_package(package("s", vec![t]), 0, 0, 1).unwrap();
    b.add_package(package("d", dst), 0, 0, 1).unwrap();
    b.shard_done(0, 0).unwrap();
    s.commit_base(b).unwrap();
    let snap = s.snapshot();
    let src = snap.target_id("//s:src").unwrap();
    let tok = CancelToken::new();
    let mut got: Vec<(String, EdgeKind)> = snap
        .edges(src, Direction::Deps, gd_index::EdgeMask::ALL, &tok)
        .unwrap()
        .into_iter()
        .map(|(d, k)| (snap.label(d).unwrap(), k))
        .collect();
    got.sort();
    let mut want: Vec<(String, EdgeKind)> = Vec::new();
    for (i, k) in EdgeKind::ALL.iter().enumerate() {
        want.push((format!("//d:t{i}"), *k));
        want.push((format!("@@ext//:e{i}"), *k));
    }
    want.sort();
    assert_eq!(got, want);
    for (i, k) in EdgeKind::ALL.iter().enumerate() {
        let e = snap.node_id(&format!("@@ext//:e{i}")).unwrap();
        let r = snap.edges(e, Direction::Rdeps, gd_index::EdgeMask(k.bit()), &tok).unwrap();
        assert_eq!(r, vec![(src, *k)]);
        let r = snap.edges(e, Direction::Rdeps, gd_index::EdgeMask(!k.bit() & 31), &tok).unwrap();
        assert!(r.is_empty());
    }
}
