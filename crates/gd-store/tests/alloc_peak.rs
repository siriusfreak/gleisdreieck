//! Live-heap accounting of a base build (a test-only counting allocator): the commit of a huge package stays small
//! (F-5 of the v3 release gate), and `live_heap_of_a_build` (`#[ignore]`d, run by hand with
//! `GD_STORE_NDJSON=<gen-scale out>/query`) separates live data from allocator retention in RSS/footprint numbers.

use gd_index::{EdgeKind, TargetFlags};
use gd_store::{BaseMeta, PackageRecord, PkgState, Store, StoreConfig, TargetRecord};
use std::alloc::{GlobalAlloc, Layout, System};
use std::io::BufRead;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator; only counts bytes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let now = LIVE.fetch_add(l.size(), Ordering::Relaxed) + l.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, n) };
        if !q.is_null() {
            if n >= l.size() {
                let now = LIVE.fetch_add(n - l.size(), Ordering::Relaxed) + n - l.size();
                PEAK.fetch_max(now, Ordering::Relaxed);
            } else {
                LIVE.fetch_sub(l.size() - n, Ordering::Relaxed);
            }
        }
        q
    }
}

#[global_allocator]
static A: Counting = Counting;

/// The live-heap tests run one at a time (the counters are process-wide).
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn mib(b: usize) -> f64 {
    b as f64 / 1048576.0
}

#[test]
#[ignore = "manual: needs GD_STORE_NDJSON"]
fn live_heap_of_a_build() {
    let Ok(q) = std::env::var("GD_STORE_NDJSON") else { return };
    let dir = std::env::temp_dir().join(format!("gd-store-alloc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Store::open(StoreConfig::new(&dir)).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    let f = std::io::BufReader::new(std::fs::File::open(std::path::Path::new(&q).join("main.ndjson")).unwrap());
    let mut cur: Option<PackageRecord> = None;
    let mut n = 0u32;
    for line in f.lines() {
        let line = line.unwrap();
        let Ok(t) = gd_bazel_cli::query_out::parse_streamed_jsonproto_line(&line) else { continue };
        let pkg = t.label.trim_start_matches("@@//").split_once(':').map_or("", |x| x.0).to_string();
        let Some(r) = TargetRecord::from_query(&t, "") else { continue };
        if cur.as_ref().is_none_or(|p| p.pkg != pkg) {
            if let Some(p) = cur.take() {
                b.add_package(p, n / 3000, 0, 1).unwrap();
                n += 1;
                if n.is_multiple_of(3000) {
                    b.shard_done(n / 3000 - 1, 0).unwrap();
                }
            }
            cur = Some(PackageRecord {
                repo: String::new(),
                pkg,
                build_file: String::new(),
                build_hash: 0,
                state: PkgState::Ok,
                loads: vec![],
                targets: vec![],
            });
        }
        if let Some(p) = cur.as_mut() {
            p.targets.push(r);
        }
    }
    if let Some(p) = cur.take() {
        b.add_package(p, n / 3000, 0, 1).unwrap();
    }
    b.shard_done(n / 3000, 0).unwrap();
    println!(
        "fed: live {:.0} MiB, peak {:.0} MiB",
        mib(LIVE.load(Ordering::Relaxed)),
        mib(PEAK.load(Ordering::Relaxed))
    );
    PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
    s.commit_base(b).unwrap();
    println!(
        "committed: live {:.0} MiB, peak during commit {:.0} MiB",
        mib(LIVE.load(Ordering::Relaxed)),
        mib(PEAK.load(Ordering::Relaxed))
    );
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A commit streams a package's targets (run records of ≤ 512 targets): a 60 000-target package (≈ 30 MB encoded,
/// ≈ 60 MiB decoded) adds only the bounded buffers of the writer and the resident arrays of the new base, never the
/// package as a whole (the v3.0 commit decoded it from one run record, ≈ 90 MiB here).
#[test]
fn a_huge_package_is_streamed_at_the_commit() {
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!("gd-store-huge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = StoreConfig::new(&dir);
    cfg.block_cache_bytes = 1 << 20;
    cfg.run_buffer_bytes = 4 << 20;
    let mut s = Store::open(cfg).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    let pkg = "services/payments/ledger/impl/huge";
    let n = 60_000;
    let targets: Vec<TargetRecord> = (0..n)
        .map(|i| TargetRecord {
            name: format!("ledger_component_{i:06}"),
            kind: "java_library".into(),
            flags: TargetFlags(0),
            line: i,
            tags: vec!["team-payments".into()],
            srcs: (0..3).map(|k| format!("{pkg}/src/main/java/com/example/ledger/C{i}_{k}.java")).collect(),
            deps: (1..7)
                .map(|k| (format!("//{pkg}:ledger_component_{:06}", (i + k * 101) % n), EdgeKind::Compile))
                .collect(),
            main_class: None,
            test_class: None,
            main: None,
            importpath: None,
            generator: None,
        })
        .collect();
    b.add_package(
        PackageRecord {
            repo: String::new(),
            pkg: pkg.into(),
            build_file: format!("{pkg}/BUILD.bazel"),
            build_hash: 1,
            state: PkgState::Ok,
            loads: vec![],
            targets,
        },
        0,
        0,
        1,
    )
    .unwrap();
    b.shard_done(0, 0).unwrap();
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    s.commit_base(b).unwrap();
    let peak = PEAK.load(Ordering::Relaxed) - before;
    let after = LIVE.load(Ordering::Relaxed).saturating_sub(before);
    println!("commit of {n} targets: peak +{:.1} MiB, resident +{:.1} MiB", mib(peak), mib(after));
    assert_eq!(s.snapshot().stats().targets, u64::from(n));
    assert!(peak < 24 << 20, "commit peak +{:.1} MiB", mib(peak));
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// v3 release gate round 2 (steady memory at R1M): after a build and its commit, the store holds only the new base's
/// resident arrays and the block cache — no run, merge or edge buffers of the build. The footprint above that seen
/// by the gate (≈ 150 MiB at R1M, live heap 63 MiB) is freed memory the macOS allocator keeps (its large-block cache
/// and reusable small regions), not data of the store.
#[test]
fn a_commit_leaves_only_the_resident_base_and_the_cache() {
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!("gd-store-steady-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let before = LIVE.load(Ordering::Relaxed);
    let mut cfg = StoreConfig::new(&dir);
    cfg.block_cache_bytes = 2 << 20;
    cfg.run_buffer_bytes = 4 << 20;
    let cache = cfg.block_cache_bytes;
    let mut s = Store::open(cfg).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    let n_pkgs = 400u32;
    for p in 0..n_pkgs {
        let pkg = format!("svc/p{p:03}");
        let targets = (0..100u32)
            .map(|i| TargetRecord {
                name: format!("lib_{i:03}"),
                kind: "java_library".into(),
                flags: TargetFlags(0),
                line: i + 1,
                tags: vec![],
                srcs: vec![format!("{pkg}/src/L{i}.java")],
                deps: (1..4)
                    .map(|k| (format!("//svc/p{:03}:lib_{i:03}", (p + k) % n_pkgs), EdgeKind::Compile))
                    .collect(),
                main_class: None,
                test_class: None,
                main: None,
                importpath: None,
                generator: None,
            })
            .collect();
        let rec = PackageRecord {
            repo: String::new(),
            build_file: format!("{pkg}/BUILD.bazel"),
            pkg,
            build_hash: u64::from(p),
            state: PkgState::Ok,
            loads: vec![],
            targets,
        };
        b.add_package(rec, p / 100, 0, 1).unwrap();
        if p % 100 == 99 {
            b.shard_done(p / 100, 0).unwrap();
        }
    }
    let fed = LIVE.load(Ordering::Relaxed).saturating_sub(before);
    s.commit_base(b).unwrap();
    let snap = s.snapshot();
    assert_eq!(snap.stats().targets, 40_000);
    // Warm the cache, then compare.
    let tok = gd_store::CancelToken::new();
    for q in ["lib_0", "p1", "lib_099"] {
        snap.search(q, &Default::default(), 50, None, &tok).unwrap();
    }
    let live = LIVE.load(Ordering::Relaxed).saturating_sub(before);
    let resident = snap.resident_bytes();
    println!(
        "fed {:.1} MiB; after the commit: live {:.1} MiB, resident arrays {:.1} MiB, cache {:.1} MiB",
        mib(fed),
        mib(live),
        mib(resident),
        mib(cache)
    );
    assert!(fed >= 4 << 20, "the run buffer was in use while feeding ({:.1} MiB)", mib(fed));
    assert!(
        live <= resident + cache + (1 << 20),
        "after the commit {:.1} MiB live > resident {:.1} + cache {:.1} + 1 MiB",
        mib(live),
        mib(resident),
        mib(cache)
    );
    drop(snap);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}
