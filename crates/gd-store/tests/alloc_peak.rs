//! Live-heap accounting of a base build (a test-only counting allocator; `#[ignore]`d, run by hand with
//! `GD_STORE_NDJSON=<gen-scale out>/query`): separates live data from allocator retention in RSS/footprint numbers.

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
