//! Memory of the document cache (docs/DESIGN.md D12): dense texts are not parsed, and editing a large document keeps
//! a bounded number of parses. Measured with a counting global allocator (this test binary only).

use gleisdreieck::doccache::{DocCache, MAX_PARSE_BYTES};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct Counting;
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator unchanged; only counts the sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let n = CURRENT.fetch_add(l.size(), Relaxed) + l.size();
        PEAK.fetch_max(n, Relaxed);
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        CURRENT.fetch_sub(l.size(), Relaxed);
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

const MB: usize = 1 << 20;

/// A generated `go_repository` file of about `bytes` bytes (~215 000 tokens per MiB).
fn go_repositories(bytes: usize, salt: usize) -> String {
    let mut s = String::new();
    let mut i = 0;
    while s.len() < bytes {
        s.push_str(&format!(
            "go_repository(\n    name = \"com_github_foo_bar{i}\",\n    importpath = \"github.com/foo/bar{i}\",\n    \
             sum = \"h1:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG=\",\n    version = \"v1.2.{salt}\",\n)\n\n"
        ));
        i += 1;
    }
    s
}

/// Runs `f`, returning (retained bytes after it, peak bytes during it) relative to the start. The cache is kept by
/// the caller, so "retained" is what the cache holds.
fn measure(f: impl FnOnce()) -> (usize, usize) {
    let base = CURRENT.load(Relaxed);
    PEAK.store(base, Relaxed);
    f();
    (CURRENT.load(Relaxed).saturating_sub(base), PEAK.load(Relaxed).saturating_sub(base))
}

// One test only: the counters are process-wide.
#[test]
fn dense_texts_and_edits_of_large_documents_stay_within_budget() {
    // 1 MiB of `,` (1 Mi syntax errors) and of `a\n` lines (512 Ki statements) used to retain 347 MB and 156 MB.
    for (name, text) in [("commas", ",".repeat(MB)), ("lines", "a\n".repeat(MB / 2))] {
        let mut c = DocCache::default();
        let (retained, peak) = measure(|| {
            let e = c.get("/p/BUILD", 1, &text);
            assert!(e.oversized, "{name}");
            assert!(e.parse().file.stmts.is_empty(), "{name}");
            drop(e);
            assert!(c.syntax(&text).src.1.file.stmts.is_empty(), "{name}");
        });
        assert!(retained < MB, "{name}: retained {retained}");
        assert!(peak < 32 * MB, "{name}: peak {peak}");
    }

    // Typing in a 1 MiB generated BUILD file: syntax provider and providers per version; only the newest parse stays.
    let mut c = DocCache::default();
    let base = go_repositories(MAX_PARSE_BYTES - 4096, 0);
    let (retained, peak) = measure(|| {
        for v in 0..6 {
            let text = format!("{base}# {v}\n");
            let s = c.syntax(&text);
            let d = c.get("/p/BUILD", v, &text);
            assert!(!d.oversized);
            assert!(std::rc::Rc::ptr_eq(&s.src, &d.src));
        }
    });
    assert_eq!(c.syntax_len(), 1);
    assert!(retained < 24 * MB, "edits: retained {retained}");
    assert!(peak < 48 * MB, "edits: peak {peak}");

    // The syntax provider alone, over many different large texts: bounded by the size budget, not just the count.
    let mut c = DocCache::default();
    let (retained, _) = measure(|| {
        for v in 0..8 {
            c.syntax(&go_repositories(MAX_PARSE_BYTES - 4096, v));
        }
    });
    assert!(c.syntax_len() < 8, "{} syntax entries", c.syntax_len());
    assert!(retained < 40 * MB, "syntax: retained {retained}");
}
