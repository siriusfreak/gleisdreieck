//! Regression tests for defects found in the WP21 verification (client-controlled sizes, overlay log robustness,
//! S-5 compaction guard).

use super::util::{cfg, package, target, tempdir};
use crate::*;
use gd_index::SearchFilter;

fn base(dir: &std::path::Path, n: usize) -> Store {
    let mut s = Store::open(cfg(dir)).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    let targets: Vec<TargetRecord> = (0..n).map(|i| target(&format!("t{i:04}"), "java_library")).collect();
    b.add_package(package("big", targets), 0, 0, 1).unwrap();
    b.add_package(package("small", vec![target("s", "java_library")]), 0, 0, 1).unwrap();
    b.shard_done(0, 0).unwrap();
    s.commit_base(b).unwrap();
    s
}

fn overlay_log(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("overlay.log")))
        .unwrap()
}

/// The search cursor comes from the client: a huge offset must neither panic nor reserve memory for it.
#[test]
fn search_with_a_huge_cursor_is_an_empty_page() {
    let dir = tempdir("review-cursor");
    let s = base(&dir, 10).snapshot();
    let tok = CancelToken::new();
    for cursor in [usize::MAX.to_string(), (usize::MAX - 1).to_string(), "1000000000000".to_string()] {
        for q in ["", "t", "t0", "t00", "//big:"] {
            let page = s.search(q, &SearchFilter::default(), 50, Some(&cursor), &tok).unwrap();
            assert!(page.items.is_empty(), "{q:?} at {cursor}");
        }
        let page = s.search("t", &SearchFilter::default(), usize::MAX, Some(&cursor), &tok).unwrap();
        assert!(page.items.is_empty());
    }
    let page = s.search("t0", &SearchFilter::default(), usize::MAX, None, &tok).unwrap();
    assert_eq!(page.items.len(), 10);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A checksummed overlay frame that does not decode ends the replay; it must be cut off at open so that later
/// appends are not written behind it and lost at the next replay.
#[test]
fn appends_after_an_undecodable_frame_survive_reopen() {
    let dir = tempdir("review-frame");
    drop(base(&dir, 3));
    let log = overlay_log(&dir);
    let mut bytes = std::fs::read(&log).unwrap();
    bytes.extend(crate::codec::frame(&[5, 1]));
    std::fs::write(&log, &bytes).unwrap();
    let mut s = Store::open(cfg(&dir)).unwrap();
    s.apply(vec![DeltaEntry {
        query_seq: 50,
        delta: PackageDelta::Replace(package("fresh", vec![target("f", "java_library")])),
    }])
    .unwrap();
    assert!(s.snapshot().target_id("//fresh:f").is_some());
    drop(s);
    let s = Store::open(cfg(&dir)).unwrap();
    assert!(s.snapshot().target_id("//fresh:f").is_some(), "append behind the bad frame was lost");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Repeated saves of one package keep every superseded record in the log (replayed in full at open); the log size
/// must count as compaction pressure even though the live overlay stays tiny.
#[test]
fn a_growing_overlay_log_triggers_compaction() {
    let dir = tempdir("review-log");
    drop(base(&dir, 200));
    let mut c = cfg(&dir);
    c.compaction.overlay_hard_bytes = 16 << 10;
    let mut s = Store::open(c.clone()).unwrap();
    let mut seq = 10;
    let save = |s: &mut Store, seq: &mut u64| {
        *seq += 1;
        let mut t = target("s", "java_library");
        t.srcs = (0..20).map(|i| format!("small/src/File{i}_{seq}.java")).collect();
        s.apply(vec![DeltaEntry { query_seq: *seq, delta: PackageDelta::Replace(package("small", vec![t])) }]).unwrap();
    };
    save(&mut s, &mut seq);
    assert!(!s.needs_compaction(), "one small package: no pressure");
    assert!(s.overlay_bytes() < c.compaction.overlay_hard_bytes);
    for _ in 0..200 {
        save(&mut s, &mut seq);
    }
    assert!(s.overlay_bytes() < c.compaction.overlay_hard_bytes, "live overlay stays small");
    assert!(std::fs::metadata(overlay_log(&dir)).unwrap().len() > c.compaction.overlay_hard_bytes);
    assert!(s.needs_compaction(), "log above the hard cap");
    s.compact(&CancelToken::new()).unwrap();
    assert!(!s.needs_compaction());
    assert!(std::fs::metadata(overlay_log(&dir)).unwrap().len() < 1024);
    drop(s);
    // Reopen: the log length is known again.
    let mut s = Store::open(c).unwrap();
    assert!(!s.needs_compaction());
    save(&mut s, &mut seq);
    assert!(s.snapshot().target_id("//small:s").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// S-5: `compact` is a no-op while a `BaseBuilder` is open (an edit folded into a compacted base would leave the
/// overlay, and the build's later commit would replace that base with older data).
#[test]
fn compaction_waits_for_an_open_builder() {
    let dir = tempdir("review-compact");
    let mut s = base(&dir, 3);
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    b.add_package(package("small", vec![target("from_build", "java_library")]), 0, 0, 5).unwrap();
    b.shard_done(0, 0).unwrap();
    s.apply(vec![DeltaEntry {
        query_seq: 20,
        delta: PackageDelta::Replace(package("small", vec![target("edited", "java_library")])),
    }])
    .unwrap();
    let g = s.snapshot().generation();
    assert_eq!(s.compact(&CancelToken::new()).unwrap(), g, "no compaction while building");
    s.commit_base(b).unwrap();
    let snap = s.snapshot();
    assert!(snap.target_id("//small:edited").is_some(), "the edit newer than its shard survives");
    assert!(snap.target_id("//small:from_build").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Client-controlled strings, ids, cursors and limits never panic (the daemon passes them through unchanged).
#[test]
fn adversarial_inputs_never_panic() {
    use gd_index::{EdgeMask, KindFilter, NodeKey, PageReq, TreeFilter};
    let dir = tempdir("review-adversarial");
    let mut s = base(&dir, 600);
    s.apply(vec![DeltaEntry {
        query_seq: 9,
        delta: PackageDelta::Replace(package("ov/pkg", vec![target("o", "java_binary")])),
    }])
    .unwrap();
    let snap = s.snapshot();
    let tok = CancelToken::new();
    let max = usize::MAX.to_string();
    let strs = [
        "",
        " ",
        "/",
        "//",
        ":",
        "::",
        "@",
        "@@",
        "@@//",
        "@//:",
        "//:",
        "//big",
        "//big:",
        "//big:t0001",
        ":t0",
        "a//b",
        "../x",
        "/abs/path",
        "big/../big",
        "ü",
        "日本:語",
        "\0",
        "#",
        "m:",
        "m:#",
        "p:",
        "d:",
        "r:",
        "tt:",
        "\u{212A}",
    ];
    let long = "x/".repeat(5000);
    let mut all: Vec<String> = strs.iter().map(|s| s.to_string()).collect();
    all.push(long);
    all.push(format!("m:big#{max}"));
    all.push(format!("m:big#{}", usize::MAX - 10));
    all.push("m:big#499".into());
    for x in &all {
        let _ = snap.target_id(x);
        let _ = snap.node_id(x);
        let _ = snap.aspect(x);
        let _ = snap.package("", x);
        let _ = snap.package(x, x);
        let _ = snap.dir_state(x);
        let _ = snap.resolve(x, x);
        let _ = snap.resolve("big", x);
        let _ = snap.owners(x, &tok);
        let _ = snap.executables_for_file(x, usize::MAX, &tok);
        for mode in [CompleteMode::Labels, CompleteMode::Packages, CompleteMode::Directories, CompleteMode::Bzl] {
            let _ = snap.complete(x, x, mode, usize::MAX, &tok);
            let _ = snap.complete(x, "big", mode, 0, &tok);
        }
        let _ = snap.search(x, &SearchFilter::default(), usize::MAX, Some(x), &tok);
        let _ = snap.search(x, &SearchFilter::default(), 50, Some(&max), &tok);
        for f in [TreeFilter::default(), TreeFilter { kind: KindFilter::Test, ..TreeFilter::default() }] {
            for cursor in [None, Some(max.clone()), Some(x.clone())] {
                let page = PageReq { cursor, limit: u32::MAX };
                let _ = snap.children(&NodeKey(x.clone()), &f, None, &page, &tok);
            }
        }
    }
    for id in [0u32, 1, 599, 600, 601, 0x7FFF_FFFF, 0x8000_0000, 0x8000_0001, 0xBFFF_FFFF, 0xC000_0000, u32::MAX] {
        let id = TargetId(id);
        let _ = snap.label(id);
        let _ = snap.brief(id);
        let _ = snap.summary(id);
        for d in [Direction::Deps, Direction::Rdeps] {
            let _ = snap.edges(id, d, EdgeMask::ALL, &tok);
        }
        let _ = snap.closure_size(&[id], Some(u32::MAX), u64::MAX, &tok);
        let _ = snap.closure_topo(&[id], u64::MAX, &tok);
    }
    for pid in [0u32, 1, 2, 3, 0x7FFF_FFFF, 0x8000_0000, u32::MAX] {
        let page = PageReq { cursor: Some(max.clone()), limit: u32::MAX };
        let _ = snap.package_targets(PkgId(pid), &KindFilter::Any, &page);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every `shard_done` spills a run: a build with more shards than the merge fan-in (halved shards, small shards) is
/// merged in passes and still complete, also when resumed and when one attempt is dropped.
#[test]
fn a_build_with_many_shard_runs_is_complete() {
    let dir = tempdir("review-runs");
    let mut s = Store::open(cfg(&dir)).unwrap();
    let n = crate::extsort::MAX_FANIN * 2 + 7;
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    for i in 0..n {
        let p = package(&format!("p{i:04}"), vec![target("a", "java_library"), target("b", "java_test")]);
        b.add_package(p, i as u32, 0, 1 + i as u64).unwrap();
        b.shard_done(i as u32, 0).unwrap();
    }
    let resume = b.resume_point();
    drop(b);
    let mut b = s.begin_base(BaseMeta::default(), Some(resume)).unwrap();
    // A re-run attempt of shard 0 that never completes is dropped.
    b.add_package(package("p0000", vec![target("junk", "java_library")]), 0, 1, 10_000).unwrap();
    for i in n..n + 5 {
        b.add_package(package(&format!("p{i:04}"), vec![target("a", "java_library")]), i as u32, 0, 1).unwrap();
        b.shard_done(i as u32, 0).unwrap();
    }
    s.commit_base(b).unwrap();
    let snap = s.snapshot();
    assert_eq!(snap.stats().targets, (2 * n + 5) as u64);
    assert!(snap.target_id("//p0000:a").is_some() && snap.target_id("//p0000:junk").is_none());
    assert!(snap.target_id(&format!("//p{:04}:a", n + 4)).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}
