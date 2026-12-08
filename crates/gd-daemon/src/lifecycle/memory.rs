//! Steady memory (docs/DESIGN-v3-daemon.md §1.4 "memory steady", G3-2, G4-3): after a T1/T2 job the allocator still
//! holds the job's freed memory. The lifecycle loop asks it to return that memory once the jobs have ended and stayed
//! ended for [`SETTLE`]: `sys::release_free_memory` (`malloc_trim` on glibc, zone pressure relief on macOS, where
//! `config::ALLOCATOR_ENV` keeps the footprint down from process start), then on macOS
//! `sys::pages::return_reusable_pages`, which takes the freed pages out of the RSS (libmalloc only marks them
//! reusable; they stay resident until the system is short of memory).

use std::time::{Duration, Instant};

/// How long the daemon must stay without jobs before the release (a job that follows at once reuses the memory).
pub const SETTLE: Duration = Duration::from_secs(2);

/// Decides when to release: once per busy → idle transition, [`SETTLE`] after it.
#[derive(Debug, Clone, Default)]
pub struct ReleaseAfterJobs {
    was_busy: bool,
    idle_since: Option<Instant>,
}

impl ReleaseAfterJobs {
    /// One lifecycle tick: `busy` = jobs are running or queued. True when a release is due now.
    pub fn tick(&mut self, busy: bool, now: Instant) -> bool {
        if busy {
            self.was_busy = true;
            self.idle_since = None;
            return false;
        }
        if self.was_busy {
            self.was_busy = false;
            self.idle_since = Some(now);
        }
        match self.idle_since {
            Some(t) if now.saturating_duration_since(t) >= SETTLE => {
                self.idle_since = None;
                true
            }
            _ => false,
        }
    }
}

/// Footprint/RSS before and after one release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Released {
    /// Physical footprint before (bytes).
    pub footprint_before: u64,
    /// Physical footprint after (bytes).
    pub footprint_after: u64,
    /// RSS before (bytes).
    pub rss_before: u64,
    /// RSS after (bytes).
    pub rss_after: u64,
    /// What the allocator reported (`sys::release_free_memory`).
    pub allocator: u64,
    /// The malloc regions before the page pass (`sys::pages::page_census`).
    pub census: crate::sys::pages::PageCensus,
    /// The page pass (`sys::pages::return_reusable_pages`).
    pub returned: crate::sys::pages::Returned,
    /// Time the release took.
    pub took: Duration,
}

impl Released {
    /// The daemon log line.
    pub fn line(&self) -> String {
        let r = &self.returned;
        format!(
            "memory: released after jobs in {:.1} ms: footprint {} -> {} MiB, RSS {} -> {} MiB (allocator: {}; \
             reusable pages {} MiB clean, {} MiB written; returned {} MiB in {} runs, {} pauses, max pause {:.2} ms, \
             restored {}{})",
            self.took.as_secs_f64() * 1000.0,
            self.footprint_before >> 20,
            self.footprint_after >> 20,
            self.rss_before >> 20,
            self.rss_after >> 20,
            self.allocator,
            self.census.reusable_clean >> 20,
            self.census.reusable_dirty >> 20,
            r.bytes >> 20,
            r.runs,
            r.pauses,
            r.max_pause.as_secs_f64() * 1000.0,
            r.restored_pages,
            r.stopped.map(|s| format!(", stopped: {s}")).unwrap_or_default()
        )
    }
}

/// Asks the allocator to return free memory, then returns the pages it only marked reusable, and measures the
/// effect. `stop` (a job started) ends the page pass between two of its pauses.
pub fn release(stop: &dyn Fn() -> bool) -> Released {
    let footprint_before = crate::sys::footprint_bytes();
    let rss_before = crate::sys::rss_bytes();
    let t = Instant::now();
    let allocator = crate::sys::release_free_memory();
    let census = crate::sys::pages::page_census();
    let returned = crate::sys::pages::return_reusable_pages(0, stop);
    let took = t.elapsed();
    Released {
        footprint_before,
        footprint_after: crate::sys::footprint_bytes(),
        rss_before,
        rss_after: crate::sys::rss_bytes(),
        allocator,
        census,
        returned,
        took,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_once_per_job_end_after_the_settle_period() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut r = ReleaseAfterJobs::default();
        assert!(!r.tick(false, at(0)), "never busy: nothing to release");
        assert!(!r.tick(false, at(5_000)));
        assert!(!r.tick(true, at(6_000)));
        assert!(!r.tick(false, at(7_000)), "the job just ended");
        assert!(!r.tick(false, at(8_000)));
        assert!(r.tick(false, at(9_000)), "SETTLE after the end");
        assert!(!r.tick(false, at(10_000)), "once");
        assert!(!r.tick(false, at(60_000)));
        // A job that starts again within the settle period postpones the release to its own end.
        assert!(!r.tick(true, at(61_000)));
        assert!(!r.tick(false, at(62_000)));
        assert!(!r.tick(true, at(63_000)));
        assert!(!r.tick(false, at(64_000)));
        assert!(!r.tick(false, at(65_000)));
        assert!(r.tick(false, at(66_000)));
    }

    /// A T1-commit-like allocation pattern: a live set that stays (block-cache blocks, small strings) and a
    /// transient one that is freed (sort runs of small strings, a doubling `Vec`, medium buffers). Returns the live set.
    fn workload() -> (Vec<Vec<u8>>, Vec<String>) {
        let blocks: Vec<Vec<u8>> = (0..1024).map(|i| vec![i as u8; 64 << 10]).collect();
        let names: Vec<String> = (0..1_000_000).map(|i| format!("//core/pkg{}:target_{i}", i % 5000)).collect();
        let runs: Vec<String> =
            (0..3_000_000).map(|i| format!("//ads/api/lib{}/impl:t{i}_{}", i % 977, i % 13)).collect();
        let mut grow: Vec<u64> = Vec::new();
        for i in 0..24_000_000u64 {
            grow.push(i);
        }
        let medium: Vec<Vec<u8>> = (0..2000).map(|i| vec![1u8; (100 + (i % 9) * 100) << 10]).collect();
        std::hint::black_box((&runs, &grow, &medium));
        drop((runs, grow, medium));
        (blocks, names)
    }

    /// Child of [`perf_alloc_env_returns_freed_memory`] (runs only with `GD_ALLOC_ENV_CHILD`).
    #[test]
    #[ignore = "helper of perf_alloc_env_returns_freed_memory"]
    fn alloc_env_child() {
        if std::env::var_os("GD_ALLOC_ENV_CHILD").is_none() {
            return;
        }
        let live = workload();
        let r = release(&|| false);
        std::hint::black_box(&live);
        println!("ALLOC footprint {} rss {}", r.footprint_after, r.rss_after);
    }

    /// Perf (G3-2, G4-3, §1.4 "memory steady"): what the process keeps after a T1-commit-like workload and
    /// [`release`], in a fresh process without and with [`crate::config::ALLOCATOR_ENV`]. macOS 27.2 (reference
    /// machine, 3 runs each): footprint 1 406 MiB without, 138–139 MiB with (live set ≈ 130 MiB). RSS before the page
    /// pass (`sys::pages`, 2026-12-07): 1 519 / 1 267 MiB, because the pages the allocator marked reusable stay
    /// resident; with it (2026-12-08): 1 406 / 140 MiB. The R1M daemon numbers are in `config::ALLOCATOR_ENV`.
    #[test]
    #[ignore = "perf: fresh child processes, ~1 GiB of allocations (macOS)"]
    fn perf_alloc_env_returns_freed_memory() {
        use crate::config::ALLOCATOR_ENV;
        if ALLOCATOR_ENV.is_empty() {
            println!("perf_alloc_env: no allocator settings on this platform; skipped");
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let run = |with: bool| -> (u64, u64) {
            let mut c = std::process::Command::new(&exe);
            c.args(["--exact", "lifecycle::memory::tests::alloc_env_child", "--ignored", "--nocapture"]);
            c.env("GD_ALLOC_ENV_CHILD", "1");
            for (k, v) in ALLOCATOR_ENV {
                if with {
                    c.env(k, v);
                } else {
                    c.env_remove(k);
                }
            }
            let out = c.output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            let line = text.lines().find(|l| l.starts_with("ALLOC ")).unwrap_or_else(|| panic!("no result: {text}"));
            let num = |key: &str| -> u64 {
                let mut it = line.split_whitespace().skip_while(|w| *w != key);
                it.nth(1).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{key} in {line}"))
            };
            (num("footprint"), num("rss"))
        };
        let (f0, r0) = run(false);
        let (f1, r1) = run(true);
        println!(
            "perf_alloc_env: after the workload, footprint {} MiB without / {} MiB with {:?}; RSS {} / {} MiB",
            f0 >> 20,
            f1 >> 20,
            ALLOCATOR_ENV,
            r0 >> 20,
            r1 >> 20
        );
        assert!(f1.saturating_mul(2) < f0, "the allocator settings return less than half: {f1} vs {f0} bytes");
        assert!(r1.saturating_mul(2) < r0, "the page pass leaves the freed pages resident: RSS {r1} vs {r0} bytes");
    }

    #[test]
    fn release_measures_and_formats() {
        // Some freed memory for the allocator to return.
        let v: Vec<Vec<u8>> = (0..64).map(|i| vec![i as u8; 256 << 10]).collect();
        drop(v);
        let r = release(&|| false);
        assert!(r.footprint_before > 0 && r.footprint_after > 0 && r.rss_before > 0 && r.rss_after > 0);
        let l = r.line();
        assert!(l.starts_with("memory: released after jobs in "), "{l}");
        assert!(l.contains(" MiB, RSS "), "{l}");
        assert!(l.contains("; returned ") && l.contains(" pauses, max pause "), "{l}");
        assert!(!l.contains("stopped"), "{l}");
        let stopped = release(&|| true);
        assert_eq!(stopped.returned.bytes, 0);
    }
}
