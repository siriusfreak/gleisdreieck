//! Returning the allocator's reusable pages to the system (docs/DESIGN-v3-daemon.md §1.4 "memory steady", rule 2;
//! release gate G4-3). Owner: WP22.
//!
//! macOS: libmalloc (xzone malloc on macOS 27) gives freed memory back with `madvise(MADV_FREE_REUSABLE)`. Such pages
//! leave the physical footprint at once, but they stay mapped and resident, and so count in the RSS, until the
//! kernel reclaims them under memory pressure. After the first T1 at R1M that is 250–280 MiB of RSS over a 90 MiB
//! footprint (G4-3). `madvise(MADV_FREE)`, `MADV_DONTNEED`, `msync(MS_KILLPAGES)` and the allocator's own
//! `malloc_zone_pressure_relief` leave them resident; only replacing the mapping drops them.
//!
//! [`return_reusable_pages`] does what the kernel's reclaim does, page by page: a page that the allocator marked
//! reusable and that nobody wrote since (disposition `REUSABLE` without `DIRTY`) holds no data, so it may be
//! replaced by a fresh zero-fill page. The allocator must already cope with that: the kernel may discard such a page
//! at any moment. The kernel checks and discards atomically; here the check (`mach_vm_page_range_query`) and the
//! replacement (`mach_vm_allocate(FIXED|OVERWRITE)`) are two calls, so a write in between would be lost. Two
//! measures close that gap:
//! - every other thread of the process is suspended (`thread_suspend`) around the check and the replacement, so no
//!   user-mode code (xzone allocates from reusable chunks without locks) can write;
//! - a kernel `copyout` of a syscall that a suspended thread had started (a `read` into a fresh buffer) can still
//!   write. So the old pages are first given a second mapping (`mach_vm_remap`, shared), the range is replaced, and
//!   the old pages are queried again through the second mapping: a page written in the gap is `DIRTY` there, and its
//!   written bytes (non-zero; a copyout writes each byte once) are copied into the fresh page before the old pages
//!   are dropped. The log reports such pages (`restored`; expected 0).
//!
//! The pauses are short (one window of at most [`WINDOW_PAGES`] pages each, ≈ 0.1–1 ms) and the caller can stop
//! between windows. Other platforms: glibc's `malloc_trim` (`release_free_memory`) unmaps, nothing to do here.
//!
//! R1M, shipped daemon, first T1 + T2 of the 17 909-target scope + query suite (2026-12-08, load 6–20, 2 runs): the
//! pass after the jobs takes RSS 365 -> 144 and 363 -> 144 MiB (225 MiB clean reusable pages, 38–39 MiB reusable but
//! written and kept; 218–220 MiB returned in 432–473 runs, 78 pauses of at most 0.39 ms, 225–228 ms in all);
//! `rss_steady` 144.9 / 144.7 MiB (gate round 4: 344–371), footprint unchanged (95–96 MiB).

use std::time::Duration;

/// Pages of malloc regions by state (bytes), read without stopping anything (approximate).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PageCensus {
    /// Resident pages of malloc regions.
    pub resident: u64,
    /// Reusable (freed and madvised) and not written since: what [`return_reusable_pages`] can return.
    pub reusable_clean: u64,
    /// Reusable but written since (the allocator reused the memory without `MADV_FREE_REUSE`): live data, kept.
    pub reusable_dirty: u64,
}

/// What one [`return_reusable_pages`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Returned {
    /// Bytes replaced by fresh zero-fill mappings (no longer resident).
    pub bytes: u64,
    /// Page runs replaced.
    pub runs: u32,
    /// Stop-the-world pauses (one per window).
    pub pauses: u32,
    /// Longest pause.
    pub max_pause: Duration,
    /// Sum of the pauses.
    pub total_pause: Duration,
    /// Pages written between check and replacement whose bytes were copied into the fresh page (expected 0).
    pub restored_pages: u32,
    /// Why it stopped early (`None`: it ran to the end).
    pub stopped: Option<&'static str>,
}

/// Largest window checked and replaced in one pause (pages).
pub const WINDOW_PAGES: usize = 256;
/// Shortest run of reusable pages that is replaced (each replaced run is one more VM map entry).
pub const MIN_RUN_PAGES: usize = 2;

#[cfg(target_os = "macos")]
pub use imp::{page_census, return_reusable_pages};

/// See the macOS implementation: nothing to return elsewhere.
#[cfg(not(target_os = "macos"))]
pub fn page_census() -> PageCensus {
    PageCensus::default()
}

/// See the macOS implementation: nothing to return elsewhere (glibc's `malloc_trim` unmaps).
#[cfg(not(target_os = "macos"))]
pub fn return_reusable_pages(_min_run_pages: usize, _stop: &dyn Fn() -> bool) -> Returned {
    Returned::default()
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{MIN_RUN_PAGES, PageCensus, Returned, WINDOW_PAGES};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    type KernReturn = i32;
    type Port = u32;

    const KERN_SUCCESS: KernReturn = 0;
    const VM_PROT_RW: i32 = 0x1 | 0x2;
    const VM_PROT_ALL: i32 = 0x7;
    const VM_INHERIT_COPY: u32 = 1;
    const VM_INHERIT_NONE: u32 = 2;
    const VM_FLAGS_FIXED: i32 = 0;
    const VM_FLAGS_ANYWHERE: i32 = 1;
    const VM_FLAGS_OVERWRITE: i32 = 0x4000;
    const SM_PRIVATE: u8 = 2;
    const PAGE_PRESENT: i32 = 0x1;
    const PAGE_DIRTY: i32 = 0x8;
    const PAGE_PAGED_OUT: i32 = 0x10;
    const PAGE_REUSABLE: i32 = 0x800;
    /// Most threads a pause handles (the daemon has a few dozen); more and the pass stops.
    const MAX_THREADS: usize = 4096;

    /// `vm_region_submap_info_64` (<mach/vm_region.h>, v3, `#pragma pack(4)`).
    #[repr(C, packed(4))]
    #[derive(Clone, Copy, Default)]
    struct SubmapInfo64 {
        protection: i32,
        max_protection: i32,
        inheritance: u32,
        offset: u64,
        user_tag: u32,
        pages_resident: u32,
        pages_shared_now_private: u32,
        pages_swapped_out: u32,
        pages_dirtied: u32,
        ref_count: u32,
        shadow_depth: u16,
        external_pager: u8,
        share_mode: u8,
        is_submap: i32,
        behavior: i32,
        object_id: u32,
        user_wired_count: u16,
        flags: u16,
        pages_reusable: u32,
        object_id_full: u64,
        pages_wired: u32,
        wire_tag: u16,
        padding0: u16,
    }
    const _: () = assert!(std::mem::size_of::<SubmapInfo64>() == 84);
    /// `VM_REGION_SUBMAP_INFO_COUNT_64` (in `natural_t`s).
    const SUBMAP_INFO_COUNT_64: u32 = (std::mem::size_of::<SubmapInfo64>() / 4) as u32;

    unsafe extern "C" {
        static mach_task_self_: Port;
        fn mach_thread_self() -> Port;
        fn task_threads(task: Port, list: *mut *mut Port, count: *mut u32) -> KernReturn;
        fn thread_suspend(thread: Port) -> KernReturn;
        fn thread_resume(thread: Port) -> KernReturn;
        fn mach_port_deallocate(task: Port, name: Port) -> KernReturn;
        fn mach_vm_region_recurse(
            task: Port,
            address: *mut u64,
            size: *mut u64,
            depth: *mut u32,
            info: *mut i32,
            count: *mut u32,
        ) -> KernReturn;
        fn mach_vm_page_range_query(
            task: Port,
            address: u64,
            size: u64,
            dispositions: u64,
            count: *mut u64,
        ) -> KernReturn;
        fn mach_vm_remap(
            target: Port,
            target_address: *mut u64,
            size: u64,
            mask: u64,
            flags: i32,
            src_task: Port,
            src_address: u64,
            copy: i32,
            cur_protection: *mut i32,
            max_protection: *mut i32,
            inheritance: u32,
        ) -> KernReturn;
        fn mach_vm_allocate(task: Port, address: *mut u64, size: u64, flags: i32) -> KernReturn;
        fn mach_vm_deallocate(task: Port, address: u64, size: u64) -> KernReturn;
        fn mach_vm_protect(task: Port, address: u64, size: u64, set_maximum: i32, prot: i32) -> KernReturn;
        fn mach_vm_inherit(task: Port, address: u64, size: u64, inheritance: u32) -> KernReturn;
    }

    fn task() -> Port {
        // SAFETY: `mach_task_self_` is initialised by libSystem before `main` and never changes.
        unsafe { mach_task_self_ }
    }

    fn page_size() -> u64 {
        // SAFETY: sysconf has no preconditions.
        let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if p > 0 { p as u64 } else { 16384 }
    }

    /// The entry at or after `addr`, skipping submaps (the shared cache; malloc regions are never in one).
    fn region(addr: u64) -> Option<(u64, u64, SubmapInfo64)> {
        let mut a = addr;
        loop {
            let mut size = 0u64;
            let mut depth = 0u32;
            let mut info = SubmapInfo64::default();
            let mut count = SUBMAP_INFO_COUNT_64;
            // SAFETY: out-pointers are valid; `info` has room for `count` natural_t's.
            let kr = unsafe {
                mach_vm_region_recurse(
                    task(),
                    &mut a,
                    &mut size,
                    &mut depth,
                    (&mut info as *mut SubmapInfo64).cast::<i32>(),
                    &mut count,
                )
            };
            if kr != KERN_SUCCESS || size == 0 {
                return None;
            }
            if info.is_submap != 0 {
                a = a.checked_add(size)?;
                continue;
            }
            return Some((a, size, info));
        }
    }

    /// A malloc region whose pages may be replaced: an allocator tag (`VM_MEMORY_MALLOC*`, not the analysis-tool
    /// tag 10), read-write, private, not wired.
    fn candidate(info: &SubmapInfo64) -> bool {
        let tag = info.user_tag;
        let prot = info.protection;
        let wired = info.user_wired_count;
        matches!(tag, 1..=4 | 6..=9 | 11 | 12) && prot == VM_PROT_RW && info.share_mode == SM_PRIVATE && wired == 0
    }

    /// Dispositions of `pages` pages from `addr` into `out` (`out.len() >= pages`). False on failure.
    fn query(addr: u64, pages: usize, out: &mut [i32]) -> bool {
        let Some(buf) = out.get_mut(..pages) else { return false };
        let mut count = pages as u64;
        // SAFETY: `buf` has room for `count` ints; the call writes at most `count`.
        let kr = unsafe {
            mach_vm_page_range_query(task(), addr, pages as u64 * page_size(), buf.as_mut_ptr() as u64, &mut count)
        };
        kr == KERN_SUCCESS && count as usize == pages
    }

    /// Reusable and not written since it was marked: no data.
    fn empty_page(d: i32) -> bool {
        d & PAGE_REUSABLE != 0 && d & (PAGE_DIRTY | PAGE_PAGED_OUT) == 0
    }

    /// Census of the malloc regions (no pause; for the log).
    pub fn page_census() -> PageCensus {
        let page = page_size();
        let mut c = PageCensus::default();
        let mut disp = vec![0i32; WINDOW_PAGES];
        let mut addr = 0u64;
        while let Some((start, size, info)) = region(addr) {
            addr = start.saturating_add(size);
            if !candidate(&info) || info.pages_resident == 0 {
                continue;
            }
            let mut a = start;
            while a < addr {
                let pages = (((addr - a) / page) as usize).min(WINDOW_PAGES);
                if pages == 0 || !query(a, pages, &mut disp) {
                    break;
                }
                for &d in disp.iter().take(pages) {
                    if d & PAGE_PRESENT != 0 {
                        c.resident += page;
                        if d & PAGE_REUSABLE != 0 {
                            if d & PAGE_DIRTY != 0 {
                                c.reusable_dirty += page;
                            } else {
                                c.reusable_clean += page;
                            }
                        }
                    }
                }
                a += pages as u64 * page;
            }
        }
        c
    }

    /// The other threads of the process, suspended. Holds a send right per thread until [`Stopped::resume`].
    struct Stopped<'a> {
        threads: &'a mut Vec<Port>,
    }

    impl<'a> Stopped<'a> {
        /// Suspends every thread but the calling one; repeats the listing until no new thread shows up. `threads`
        /// must be empty with capacity [`MAX_THREADS`] (nothing here allocates). `None` (everything resumed) when
        /// there are too many threads or the set does not settle.
        fn stop(threads: &'a mut Vec<Port>) -> Option<Stopped<'a>> {
            // SAFETY: no preconditions; returns a send right to the calling thread, released below.
            let me = unsafe { mach_thread_self() };
            let s = Stopped { threads };
            let mut ok = false;
            for _ in 0..4 {
                let mut list: *mut Port = std::ptr::null_mut();
                let mut n = 0u32;
                // SAFETY: out-pointers are valid; on success `list` is a kernel-allocated array of `n` send rights.
                if unsafe { task_threads(task(), &mut list, &mut n) } != KERN_SUCCESS || list.is_null() {
                    break;
                }
                let mut added = false;
                let mut overflow = false;
                for i in 0..n as usize {
                    // SAFETY: `i < n`, the array holds `n` ports.
                    let t = unsafe { *list.add(i) };
                    let keep = t != me && !s.threads.contains(&t) && !overflow;
                    if keep && s.threads.len() < MAX_THREADS {
                        // SAFETY: `t` is a live send right to a thread of this task (not the calling one).
                        if unsafe { thread_suspend(t) } == KERN_SUCCESS {
                            s.threads.push(t); // within the capacity: no allocation
                            added = true;
                            continue;
                        }
                    } else if keep {
                        overflow = true;
                    }
                    // SAFETY: releases the reference task_threads gave us.
                    unsafe { mach_port_deallocate(task(), t) };
                }
                // SAFETY: the array was vm_allocate'd for us by task_threads; `n` ports of 4 bytes.
                unsafe { mach_vm_deallocate(task(), list as u64, u64::from(n) * 4) };
                if overflow {
                    break;
                }
                if !added {
                    ok = true;
                    break;
                }
            }
            // SAFETY: releases the reference mach_thread_self gave us.
            unsafe { mach_port_deallocate(task(), me) };
            if ok {
                Some(s)
            } else {
                s.resume();
                None
            }
        }

        fn resume(self) {
            for &t in self.threads.iter() {
                // SAFETY: `t` was suspended by `stop` and its send right is still held.
                unsafe {
                    thread_resume(t);
                    mach_port_deallocate(task(), t);
                }
            }
            self.threads.clear();
        }
    }

    /// Replaces `[addr, addr + len)` (pages that were reusable and clean at the check) with a fresh zero-fill
    /// mapping of the same tag, protection and inheritance. Runs while every other thread is suspended. Returns the
    /// bytes replaced (0 if the kernel refused) and the pages whose late writes were restored.
    fn replace(addr: u64, len: u64, info: &SubmapInfo64, sdisp: &mut [i32]) -> (u64, u32) {
        let page = page_size();
        let pages = (len / page) as usize;
        // 1. A second mapping of the old pages, so writes that land before the replacement can be found.
        let mut old = 0u64;
        let mut cur = 0i32;
        let mut max = 0i32;
        // SAFETY: remaps our own range [addr, addr+len) (sharing, not copying) to a new address chosen by the kernel;
        // out-pointers are valid.
        let kr = unsafe {
            mach_vm_remap(
                task(),
                &mut old,
                len,
                0,
                VM_FLAGS_ANYWHERE,
                task(),
                addr,
                0,
                &mut cur,
                &mut max,
                VM_INHERIT_NONE,
            )
        };
        if kr != KERN_SUCCESS {
            return (0, 0);
        }
        // 2. The replacement: atomic in the kernel (the old entries come back if it fails).
        let mut a = addr;
        let flags = VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE | ((info.user_tag as i32 & 0xff) << 24);
        // SAFETY: overwrites a range of our own address space that holds no data (checked by the caller with all
        // other threads suspended; late kernel writes are restored below from the second mapping).
        let kr = unsafe { mach_vm_allocate(task(), &mut a, len, flags) };
        if kr != KERN_SUCCESS || a != addr {
            // SAFETY: drops only the second mapping made above.
            unsafe { mach_vm_deallocate(task(), old, len) };
            return (0, 0);
        }
        let max_prot = info.max_protection;
        if max_prot != VM_PROT_ALL {
            // SAFETY: lowers the maximum protection of the range we just mapped back to the original one.
            unsafe { mach_vm_protect(task(), addr, len, 1, max_prot) };
        }
        let inheritance = info.inheritance;
        if inheritance != VM_INHERIT_COPY {
            // SAFETY: sets the original inheritance on the range we just mapped.
            unsafe { mach_vm_inherit(task(), addr, len, inheritance) };
        }
        // 3. Pages written between the check and the replacement: copy their written (non-zero) bytes over.
        let mut restored = 0u32;
        if query(old, pages, sdisp) {
            for (i, &d) in sdisp.iter().take(pages).enumerate() {
                let touched = d & PAGE_DIRTY != 0 || (d & PAGE_PRESENT != 0 && d & PAGE_REUSABLE == 0);
                if !touched {
                    continue;
                }
                restored += 1;
                let off = i as u64 * page;
                let src = (old + off) as *const u8;
                let dst = (addr + off) as *mut u8;
                for k in 0..page as usize {
                    // SAFETY: both pages are mapped read-write for `page` bytes (the second mapping until the
                    // deallocation below, the fresh one from step 2).
                    unsafe {
                        let v = std::ptr::read_volatile(src.add(k));
                        if v != 0 && std::ptr::read_volatile(dst.add(k)) == 0 {
                            std::ptr::write_volatile(dst.add(k), v);
                        }
                    }
                }
            }
        } else {
            // Cannot tell which pages were written: put every byte of the old pages back (no loss, no gain).
            restored += pages as u32;
            for k in 0..len as usize {
                // SAFETY: as above, for the whole range.
                unsafe {
                    let v = std::ptr::read_volatile((old as *const u8).add(k));
                    let dst = (addr as *mut u8).add(k);
                    if v != 0 && std::ptr::read_volatile(dst) == 0 {
                        std::ptr::write_volatile(dst, v);
                    }
                }
            }
        }
        // SAFETY: drops the second mapping; nothing else refers to it.
        unsafe { mach_vm_deallocate(task(), old, len) };
        (len, restored)
    }

    /// One window `[start, end)` (at most [`WINDOW_PAGES`] pages), every other thread suspended: re-checks that the
    /// entry is still a candidate malloc region, then replaces its runs of empty pages.
    fn window(start: u64, end: u64, min_run: usize, disp: &mut [i32], sdisp: &mut [i32], r: &mut Returned) {
        let page = page_size();
        let Some((rs, rsize, info)) = region(start) else { return };
        if rs > start || !candidate(&info) {
            return;
        }
        let end = end.min(rs.saturating_add(rsize));
        let pages = ((end.saturating_sub(start)) / page) as usize;
        if pages == 0 || !query(start, pages, disp) {
            return;
        }
        let mut i = 0usize;
        while i < pages {
            if !disp.get(i).is_some_and(|&d| empty_page(d)) {
                i += 1;
                continue;
            }
            let mut j = i;
            while j < pages && disp.get(j).is_some_and(|&d| empty_page(d)) {
                j += 1;
            }
            if j - i >= min_run {
                let (bytes, restored) = replace(start + i as u64 * page, (j - i) as u64 * page, &info, sdisp);
                if bytes > 0 {
                    r.bytes += bytes;
                    r.runs += 1;
                    r.restored_pages += restored;
                }
            }
            i = j;
        }
    }

    static RUNNING: AtomicBool = AtomicBool::new(false);

    /// Returns the reusable, unwritten pages of the malloc regions to the system (see the module docs). Runs of at
    /// least `min_run_pages` pages (`0`: [`MIN_RUN_PAGES`]); `stop` is asked before each window (a job started).
    /// One caller at a time (a concurrent call returns at once).
    pub fn return_reusable_pages(min_run_pages: usize, stop: &dyn Fn() -> bool) -> Returned {
        let mut r = Returned::default();
        if RUNNING.swap(true, Ordering::AcqRel) {
            r.stopped = Some("already running");
            return r;
        }
        let page = page_size();
        let min_run = if min_run_pages == 0 { MIN_RUN_PAGES } else { min_run_pages };
        // Everything that allocates happens here, before any pause.
        let mut windows: Vec<(u64, u64)> = Vec::new();
        let mut addr = 0u64;
        while let Some((start, size, info)) = region(addr) {
            addr = start.saturating_add(size);
            if !candidate(&info) || info.pages_reusable == 0 {
                continue;
            }
            let mut a = start;
            while a < addr {
                let e = a.saturating_add(WINDOW_PAGES as u64 * page).min(addr);
                windows.push((a, e));
                a = e;
            }
        }
        let mut disp = vec![0i32; WINDOW_PAGES];
        let mut sdisp = vec![0i32; WINDOW_PAGES];
        let mut threads: Vec<Port> = Vec::with_capacity(MAX_THREADS);
        for (i, &(start, end)) in windows.iter().enumerate() {
            if stop() {
                r.stopped = Some("a job started");
                break;
            }
            if i > 0 {
                // Let requests that queued up during the last pause run.
                std::thread::sleep(Duration::from_micros(500));
            }
            let t = Instant::now();
            let Some(stopped) = Stopped::stop(&mut threads) else {
                r.stopped = Some("threads did not stop");
                break;
            };
            window(start, end, min_run, &mut disp, &mut sdisp, &mut r);
            stopped.resume();
            let took = t.elapsed();
            r.pauses += 1;
            r.total_pause += took;
            r.max_pause = r.max_pause.max(took);
        }
        RUNNING.store(false, Ordering::Release);
        r
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The late-write path of [`replace`]: pages written after the check keep their bytes.
        #[test]
        fn replace_restores_pages_written_after_the_check() {
            let page = page_size();
            let len = 4 * page;
            let mut addr = 0u64;
            // SAFETY: a fresh anonymous mapping of our own, freed at the end.
            assert_eq!(unsafe { mach_vm_allocate(task(), &mut addr, len, VM_FLAGS_ANYWHERE | (2 << 24)) }, 0);
            let p = addr as *mut u8;
            for k in 0..len as usize {
                // SAFETY: inside the mapping.
                unsafe { p.add(k).write((k % 253) as u8) };
            }
            let (_, _, info) = region(addr).unwrap();
            let mut sdisp = vec![0i32; WINDOW_PAGES];
            let (bytes, restored) = replace(addr, len, &info, &mut sdisp);
            assert_eq!(bytes, len);
            assert_eq!(restored, 4, "every page was written");
            for k in 0..len as usize {
                // SAFETY: inside the (replaced) mapping.
                assert_eq!(unsafe { p.add(k).read() }, (k % 253) as u8, "byte {k}");
            }
            let (_, _, after) = region(addr).unwrap();
            assert_eq!({ after.user_tag }, 2);
            assert_eq!({ after.protection }, VM_PROT_RW);
            // SAFETY: our mapping.
            unsafe { mach_vm_deallocate(task(), addr, len) };
        }

        /// Clean reusable pages are replaced and stop being resident.
        #[test]
        fn replace_drops_clean_reusable_pages() {
            let page = page_size();
            let len = 64 * page;
            let mut addr = 0u64;
            // SAFETY: a fresh anonymous mapping of our own, freed at the end.
            assert_eq!(unsafe { mach_vm_allocate(task(), &mut addr, len, VM_FLAGS_ANYWHERE | (2 << 24)) }, 0);
            // SAFETY: inside the mapping; then marked reusable as libmalloc does.
            unsafe {
                std::ptr::write_bytes(addr as *mut u8, 7, len as usize);
                assert_eq!(libc::madvise(addr as *mut libc::c_void, len as usize, libc::MADV_FREE_REUSABLE), 0);
            }
            let mut disp = vec![0i32; WINDOW_PAGES];
            assert!(query(addr, 64, &mut disp));
            assert!(disp.iter().take(64).all(|&d| empty_page(d)), "{:x?}", disp.get(..4));
            let (_, _, info) = region(addr).unwrap();
            let mut sdisp = vec![0i32; WINDOW_PAGES];
            assert_eq!(replace(addr, len, &info, &mut sdisp), (len, 0));
            assert!(query(addr, 64, &mut disp));
            assert!(disp.iter().take(64).all(|&d| d & PAGE_PRESENT == 0), "{:x?}", disp.get(..4));
            // SAFETY: our mapping.
            unsafe { mach_vm_deallocate(task(), addr, len) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fills `n` blocks of mixed small sizes, frees all but every 64th, returns the survivors with their fill byte.
    fn churn(n: usize) -> Vec<(Vec<u8>, u8)> {
        let mut all: Vec<(Vec<u8>, u8)> = (0..n)
            .map(|i| {
                let len = [40usize, 300, 2000, 9000][i % 4];
                let b = (i % 251) as u8 + 1;
                (vec![b; len], b)
            })
            .collect();
        let mut keep = Vec::new();
        for (i, x) in all.drain(..).enumerate() {
            if i % 64 == 0 {
                keep.push(x);
            }
        }
        keep
    }

    fn intact(v: &[(Vec<u8>, u8)]) -> bool {
        v.iter().all(|(b, x)| b.iter().all(|y| y == x))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn returns_freed_small_allocations_and_keeps_live_data() {
        let live = churn(200_000);
        let before = page_census();
        let rss0 = crate::sys::rss_bytes();
        let r = return_reusable_pages(0, &|| false);
        let rss1 = crate::sys::rss_bytes();
        let after = page_census();
        println!("census before {before:?} after {after:?}; {r:?}; RSS {} -> {} MiB", rss0 >> 20, rss1 >> 20);
        assert!(intact(&live), "live blocks changed");
        assert_eq!(r.stopped, None);
        assert!(r.pauses > 0 && r.max_pause < Duration::from_millis(250), "{r:?}");
        if before.reusable_clean >= 32 << 20 {
            // The test binary's own churn: most of it must come back (other tests run concurrently).
            assert!(r.bytes >= before.reusable_clean / 4, "{r:?} vs {before:?}");
            assert!(after.reusable_clean < before.reusable_clean, "{after:?} vs {before:?}");
        }
        // The memory is usable again.
        let again = churn(100_000);
        assert!(intact(&again) && intact(&live));
    }

    #[test]
    fn stop_is_honoured_before_the_first_window() {
        let _live = churn(20_000);
        let r = return_reusable_pages(0, &|| true);
        assert_eq!(r.bytes, 0);
        assert_eq!(r.pauses, 0);
    }

    /// Stress (G4-3): six threads allocate, write, verify and free blocks of 16 B – 600 KiB while the pass runs over
    /// and over; any lost write fails the check of the block it hit.
    #[test]
    #[ignore = "stress: ~20 s, all cores"]
    fn stress_concurrent_allocation_while_returning() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        let stop = Arc::new(AtomicBool::new(false));
        let bad = Arc::new(AtomicU64::new(0));
        let ops = Arc::new(AtomicU64::new(0));
        let workers: Vec<_> = (0..6u64)
            .map(|id| {
                let (stop, bad, ops) = (stop.clone(), bad.clone(), ops.clone());
                std::thread::spawn(move || {
                    let mut seed = id * 7919 + 1;
                    let mut next = move || {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        seed
                    };
                    let mut slots: Vec<Option<(Vec<u8>, u8)>> = (0..20_000).map(|_| None).collect();
                    let mut n = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        let k = (next() % slots.len() as u64) as usize;
                        let Some(slot) = slots.get_mut(k) else { continue };
                        match slot.take() {
                            Some((b, x)) => {
                                if b.iter().step_by(61).any(|y| *y != x) {
                                    bad.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                            None => {
                                let r = next() % 100;
                                let len = if r < 60 {
                                    16 + next() % 1000
                                } else if r < 95 {
                                    1000 + next() % 30_000
                                } else {
                                    32_768 + next() % 600_000
                                } as usize;
                                let x = (k % 251) as u8 + 1;
                                *slot = Some((vec![x; len], x));
                            }
                        }
                        n += 1;
                        if n.is_multiple_of(200_000) {
                            for s in slots.iter_mut() {
                                let freed = if next() % 2 == 0 { s.take() } else { None };
                                if let Some((b, x)) = freed
                                    && b.iter().step_by(61).any(|y| *y != x)
                                {
                                    bad.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    for (b, x) in slots.into_iter().flatten() {
                        if b.iter().any(|y| *y != x) {
                            bad.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    ops.fetch_add(n, Ordering::Relaxed);
                })
            })
            .collect();
        // Kernel writes into fresh, never-touched buffers: a reader thread `read`s 64–512 KiB messages from a socket
        // into uninitialised capacity (the copyout case of the module docs) and checks every byte.
        let (mut tx, rx) = std::os::unix::net::UnixStream::pair().unwrap();
        let byte = |m: u64, k: usize| (m as usize * 31 + k * 7) as u8;
        let len_of = |m: u64| 65_536 + (m as usize * 40_503) % (448 << 10);
        let writer = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                use std::io::Write;
                let mut m = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let msg: Vec<u8> = (0..len_of(m)).map(|k| byte(m, k)).collect();
                    if tx.write_all(&msg).is_err() {
                        break;
                    }
                    m += 1;
                }
            })
        };
        let reader = {
            let bad = bad.clone();
            std::thread::spawn(move || {
                use std::io::Read;
                let mut rx = rx;
                let mut m = 0u64;
                loop {
                    let n = len_of(m);
                    let mut v: Vec<u8> = Vec::with_capacity(n);
                    match (&mut rx).take(n as u64).read_to_end(&mut v) {
                        Ok(got) if got == n => {}
                        _ => break,
                    }
                    if v.iter().enumerate().any(|(k, y)| *y != byte(m, k)) {
                        bad.fetch_add(1, Ordering::Relaxed);
                    }
                    m += 1;
                }
                m
            })
        };
        let mut total = Returned::default();
        let t = std::time::Instant::now();
        while t.elapsed() < Duration::from_secs(20) {
            let r = return_reusable_pages(1, &|| false);
            total.bytes += r.bytes;
            total.runs += r.runs;
            total.pauses += r.pauses;
            total.restored_pages += r.restored_pages;
            total.max_pause = total.max_pause.max(r.max_pause);
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.store(true, Ordering::Relaxed);
        for w in workers {
            w.join().unwrap();
        }
        writer.join().unwrap();
        let messages = reader.join().unwrap();
        println!(
            "stress: {} ops, {messages} socket messages, returned {} MiB in {} runs over {} pauses (max {:?}), \
             restored {} pages",
            ops.load(Ordering::Relaxed),
            total.bytes >> 20,
            total.runs,
            total.pauses,
            total.max_pause,
            total.restored_pages
        );
        assert_eq!(bad.load(Ordering::Relaxed), 0, "lost writes");
    }
}
