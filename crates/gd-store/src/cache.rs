//! Sharded CLOCK block cache over positioned reads (§5.6.2): 64 KiB blocks, `read_at`, no `mmap`; plus 16 KiB pages
//! for the point reads of the editor path (G4-2).

use crate::StoreError;
#[cfg(test)]
use crate::codec::le_u32;
use crate::codec::le_u64;
use crate::fsutil::{io_at, read_exact_at};
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Block size of the cache.
pub(crate) const BLOCK: u64 = 64 * 1024;
/// Page size of [`PagedFile::read_point`] (the VM page size of Apple silicon).
pub(crate) const PAGE: u64 = 16 * 1024;
/// A point read spanning more pages than this reads its bytes directly (a hub's dependents row, not a lookup).
const POINT_PAGES_MAX: u64 = 4;
/// The pages get this fraction (1/n) of the cache budget.
const PAGE_SHARE: u64 = 16;
const SHARDS: usize = 16;

type Key = (u64, u64);

struct Slot {
    key: Key,
    data: Arc<Vec<u8>>,
    referenced: bool,
}

#[derive(Default)]
struct Shard {
    map: HashMap<Key, usize>,
    slots: Vec<Slot>,
    hand: usize,
}

/// One sharded CLOCK of equally sized entries.
struct Clock {
    shards: Vec<Mutex<Shard>>,
    per_shard: usize,
}

impl Clock {
    fn new(entries: u64) -> Self {
        let entries = entries.max(SHARDS as u64 * 2);
        Clock {
            shards: (0..SHARDS).map(|_| Mutex::new(Shard::default())).collect(),
            per_shard: usize::try_from(entries).unwrap_or(usize::MAX) / SHARDS,
        }
    }

    fn clear(&self) {
        for s in &self.shards {
            if let Ok(mut s) = s.lock() {
                *s = Shard::default();
            }
        }
    }

    fn shard(&self, key: Key) -> Option<&Mutex<Shard>> {
        let h = key.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ key.1.wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
        let i = usize::try_from(h >> 59).unwrap_or(0) % SHARDS;
        self.shards.get(i)
    }

    /// The cached entry of `key`, if any (marked referenced).
    fn peek(&self, key: Key) -> Option<Arc<Vec<u8>>> {
        let mut s = self.shard(key)?.lock().ok()?;
        let i = *s.map.get(&key)?;
        let slot = s.slots.get_mut(i)?;
        slot.referenced = true;
        Some(slot.data.clone())
    }

    fn insert(&self, key: Key, data: &Arc<Vec<u8>>) {
        let Some(shard) = self.shard(key) else { return };
        if let Ok(mut s) = shard.lock() {
            let s = &mut *s;
            if s.map.contains_key(&key) {
                return;
            }
            if s.slots.len() < self.per_shard.max(1) {
                s.map.insert(key, s.slots.len());
                s.slots.push(Slot { key, data: data.clone(), referenced: true });
            } else {
                // CLOCK: skip referenced slots once.
                let n = s.slots.len();
                loop {
                    let h = s.hand % n;
                    s.hand = (h + 1) % n;
                    let Some(slot) = s.slots.get_mut(h) else { break };
                    if slot.referenced {
                        slot.referenced = false;
                        continue;
                    }
                    let old = slot.key;
                    *slot = Slot { key, data: data.clone(), referenced: true };
                    s.map.remove(&old);
                    s.map.insert(key, h);
                    break;
                }
            }
        }
    }
}

/// The shared block cache of all bases of one store: 64 KiB blocks (scans, search) and, in their own share of the
/// budget, 16 KiB pages (point reads of the editor path), so that neither evicts the other.
pub(crate) struct BlockCache {
    blocks: Clock,
    pages: Clock,
    next_file: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl std::fmt::Debug for BlockCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockCache")
            .field("blocks", &self.blocks.per_shard)
            .field("pages", &self.pages.per_shard)
            .finish_non_exhaustive()
    }
}

impl BlockCache {
    pub(crate) fn new(bytes: usize) -> Self {
        let bytes = bytes as u64;
        let page_bytes = bytes / PAGE_SHARE;
        BlockCache {
            blocks: Clock::new((bytes - page_bytes) / BLOCK),
            pages: Clock::new(page_bytes / PAGE),
            next_file: AtomicU64::new(1),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    fn file_id(&self) -> u64 {
        self.next_file.fetch_add(1, Ordering::Relaxed)
    }

    /// (hits, misses) since creation.
    #[cfg(test)]
    pub(crate) fn counters(&self) -> (u64, u64) {
        (self.hits.load(Ordering::Relaxed), self.misses.load(Ordering::Relaxed))
    }

    /// Drops every cached block and page (cold-cache measurements).
    pub(crate) fn clear(&self) {
        self.blocks.clear();
        self.pages.clear();
    }

    /// The cached block of `key`, if any (marked referenced; nothing is loaded or evicted).
    fn peek(&self, key: Key) -> Option<Arc<Vec<u8>>> {
        let b = self.blocks.peek(key)?;
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(b)
    }

    fn get(&self, key: Key, load: impl FnOnce() -> Result<Vec<u8>, StoreError>) -> Result<Arc<Vec<u8>>, StoreError> {
        if let Some(b) = self.peek(key) {
            return Ok(b);
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let data = Arc::new(load()?);
        self.blocks.insert(key, &data);
        Ok(data)
    }

    /// The cached page of `key`, if any.
    fn peek_page(&self, key: Key) -> Option<Arc<Vec<u8>>> {
        let p = self.pages.peek(key)?;
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(p)
    }

    /// Loads page `key` (a miss) into the page share.
    fn load_page(
        &self,
        key: Key,
        load: impl FnOnce() -> Result<Vec<u8>, StoreError>,
    ) -> Result<Arc<Vec<u8>>, StoreError> {
        self.misses.fetch_add(1, Ordering::Relaxed);
        let data = Arc::new(load()?);
        self.pages.insert(key, &data);
        Ok(data)
    }
}

#[cfg(test)]
thread_local! {
    /// Point reads past the block cache on this thread: `(file name, offset, length)` (diagnostics).
    pub(crate) static READS: std::cell::RefCell<Vec<(String, u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    /// Diagnostics (A/B, this thread): point reads as before G4-2, exact `pread`s without pages.
    pub(crate) static EXACT_AB: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn exact_ab() -> bool {
    #[cfg(test)]
    return EXACT_AB.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

/// A read-only segment file read through the block cache.
pub(crate) struct PagedFile {
    file: File,
    id: u64,
    len: u64,
    cache: Arc<BlockCache>,
    path: PathBuf,
}

impl std::fmt::Debug for PagedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagedFile").field("path", &self.path).field("len", &self.len).finish()
    }
}

impl PagedFile {
    pub(crate) fn open(path: &Path, cache: &Arc<BlockCache>) -> Result<Self, StoreError> {
        let file = File::open(path).map_err(|e| io_at(path, e))?;
        let len = file.metadata().map_err(|e| io_at(path, e))?.len();
        Ok(PagedFile { file, id: cache.file_id(), len, cache: cache.clone(), path: path.to_path_buf() })
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    fn block(&self, no: u64) -> Result<Arc<Vec<u8>>, StoreError> {
        self.cache.get((self.id, no), || {
            let start = no * BLOCK;
            let n = BLOCK.min(self.len.saturating_sub(start));
            let mut buf = vec![0u8; usize::try_from(n).unwrap_or(0)];
            read_exact_at(&self.file, &mut buf, start).map_err(|e| io_at(&self.path, e))?;
            Ok(buf)
        })
    }

    /// Appends `len` bytes at `off` to `out`.
    pub(crate) fn read_into(&self, off: u64, len: u64, out: &mut Vec<u8>) -> Result<(), StoreError> {
        let end = off.checked_add(len).filter(|&e| e <= self.len).ok_or_else(|| {
            StoreError::Corrupt(format!("{}: read {off}+{len} past {}", self.path.display(), self.len))
        })?;
        let mut pos = off;
        while pos < end {
            let no = pos / BLOCK;
            let b = self.block(no)?;
            let in_block = usize::try_from(pos - no * BLOCK).unwrap_or(0);
            let take = usize::try_from((end - pos).min(BLOCK - (pos - no * BLOCK))).unwrap_or(0);
            let s = b.get(in_block..in_block + take).ok_or_else(|| StoreError::Corrupt("short block".into()))?;
            out.extend_from_slice(s);
            pos += take as u64;
        }
        Ok(())
    }

    pub(crate) fn read_vec(&self, off: u64, len: u64) -> Result<Vec<u8>, StoreError> {
        let mut v = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        self.read_into(off, len, &mut v)?;
        Ok(v)
    }

    /// `len` bytes at `off`, one positioned read past every cache.
    fn pread(&self, off: u64, len: u64) -> Result<Vec<u8>, StoreError> {
        #[cfg(test)]
        READS.with(|r| {
            let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            r.borrow_mut().push((name, off, len));
        });
        let mut buf = vec![0u8; usize::try_from(len).unwrap_or(0)];
        read_exact_at(&self.file, &mut buf, off).map_err(|e| io_at(&self.path, e))?;
        Ok(buf)
    }

    /// Point read for the editor path (§1.4 editor row, G3-3, G4-2): `len` bytes at `off`, each part from its cached
    /// 16 KiB page, else from its cached 64 KiB block, else from its page, loaded into the page share of the cache.
    /// A lookup on a cold cache costs one 16 KiB `pread` instead of a 64 KiB block load (allocation, read, copy), the
    /// lookups of one call that fall into one page cost one read (an executables walk reads the dependents rows of
    /// up to ~100 nodes, which lie in 1–5 pages on the R1M probe corpus), and the pages of the files an editor works
    /// on stay in the process when the OS drops the index from its page cache (a freshly written base can be gone
    /// within seconds under memory pressure). Ranges over more than [`POINT_PAGES_MAX`] pages that are not fully
    /// cached are read directly and cache nothing.
    pub(crate) fn read_point(&self, off: u64, len: u64) -> Result<Vec<u8>, StoreError> {
        let end = off.checked_add(len).filter(|&e| e <= self.len).ok_or_else(|| {
            StoreError::Corrupt(format!("{}: read {off}+{len} past {}", self.path.display(), self.len))
        })?;
        let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        if len == 0 {
            return Ok(out);
        }
        let paged = (end - 1) / PAGE - off / PAGE < POINT_PAGES_MAX && !exact_ab();
        let mut pos = off;
        while pos < end {
            // Pages first: the editor path's lookups mostly hit them, and the block shards are the ones scans and
            // the sync's readers lock all the time.
            let (no, pg) = (pos / BLOCK, pos / PAGE);
            let page = if paged { self.cache.peek_page((self.id, pg)) } else { None };
            let (data, start, size) = if let Some(p) = page {
                (p, pg * PAGE, PAGE)
            } else if let Some(b) = self.cache.peek((self.id, no)) {
                (b, no * BLOCK, BLOCK)
            } else if paged {
                let at = pg * PAGE;
                (self.cache.load_page((self.id, pg), || self.pread(at, PAGE.min(self.len - at)))?, at, PAGE)
            } else {
                self.cache.misses.fetch_add(1, Ordering::Relaxed);
                return self.pread(off, len);
            };
            let skip = usize::try_from(pos - start).unwrap_or(0);
            let take = usize::try_from((end - pos).min(size - (pos - start))).unwrap_or(0);
            let s = data.get(skip..skip + take).ok_or_else(|| StoreError::Corrupt("short block".into()))?;
            out.extend_from_slice(s);
            pos += take as u64;
        }
        Ok(out)
    }

    /// `n` little-endian `u32`s starting at index `i`, read with [`PagedFile::read_point`].
    pub(crate) fn u32s_point(&self, i: u64, n: u64) -> Result<Vec<u32>, StoreError> {
        let bytes = self.read_point(i * 4, n * 4)?;
        Ok(bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect())
    }

    /// The `i`-th little-endian `u32` (block reads; the editor path's lookups use [`PagedFile::u32s_point`]).
    #[cfg(test)]
    pub(crate) fn u32_at(&self, i: u64) -> Result<u32, StoreError> {
        let mut b = [0u8; 4];
        self.read_fixed(i * 4, &mut b)?;
        Ok(le_u32(&b))
    }

    /// The `i`-th little-endian `u64`.
    pub(crate) fn u64_at(&self, i: u64) -> Result<u64, StoreError> {
        let mut b = [0u8; 8];
        self.read_fixed(i * 8, &mut b)?;
        Ok(le_u64(&b))
    }

    fn read_fixed(&self, off: u64, out: &mut [u8]) -> Result<(), StoreError> {
        let no = off / BLOCK;
        let in_block = usize::try_from(off - no * BLOCK).unwrap_or(0);
        if in_block + out.len() <= BLOCK as usize {
            let b = self.block(no)?;
            let s = b.get(in_block..in_block + out.len()).ok_or_else(|| {
                StoreError::Corrupt(format!("{}: read at {off} past {}", self.path.display(), self.len))
            })?;
            out.copy_from_slice(s);
            return Ok(());
        }
        let v = self.read_vec(off, out.len() as u64)?;
        out.copy_from_slice(v.get(..out.len()).unwrap_or(&[]));
        Ok(())
    }

    /// `n` little-endian `u32`s starting at index `i`.
    pub(crate) fn u32s(&self, i: u64, n: u64) -> Result<Vec<u32>, StoreError> {
        let bytes = self.read_vec(i * 4, n * 4)?;
        Ok(bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_across_blocks_and_evicts() {
        let dir = crate::tests::util::tempdir("cache");
        let path = dir.join("f");
        let data: Vec<u8> = (0..(3 * BLOCK + 100)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let cache = Arc::new(BlockCache::new(0)); // minimum: 2 blocks per shard
        let f = PagedFile::open(&path, &cache).unwrap();
        assert_eq!(f.read_vec(BLOCK - 3, 10).unwrap(), data[(BLOCK - 3) as usize..(BLOCK + 7) as usize]);
        assert_eq!(f.read_vec(3 * BLOCK, 100).unwrap(), data[(3 * BLOCK) as usize..]);
        assert!(f.read_vec(3 * BLOCK, 101).is_err());
        let i = (BLOCK / 4) - 1; // straddles nothing; next one straddles a block border for u64
        assert_eq!(f.u32_at(i).unwrap(), le_u32(&data[(i * 4) as usize..]));
        let j = (BLOCK - 4) / 8;
        assert_eq!(f.u64_at(j).unwrap(), le_u64(&data[(j * 8) as usize..]));
        for _ in 0..3 {
            for b in 0..4 {
                f.read_vec(b * BLOCK, 1).unwrap();
            }
        }
        let (hits, misses) = cache.counters();
        assert!(hits > 0 && misses > 0);
        cache.clear();
        assert_eq!(f.read_vec(0, 4).unwrap(), data[..4]);
    }

    #[test]
    fn point_reads_match_block_reads_and_load_pages_only() {
        let dir = crate::tests::util::tempdir("cache-point");
        let path = dir.join("f");
        let data: Vec<u8> = (0..(3 * BLOCK + 100)).map(|i| (i % 253) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let cache = Arc::new(BlockCache::new(64 * BLOCK as usize));
        let f = PagedFile::open(&path, &cache).unwrap();
        let ranges = [
            (0, 0),
            (0, 8),
            (PAGE - 3, 10),
            (BLOCK - 3, 10),
            (2 * BLOCK - 1, BLOCK + 2),
            (3 * BLOCK, 100),
            (3 * BLOCK + 99, 1),
            (5, 2 * BLOCK),
            (PAGE, POINT_PAGES_MAX * PAGE),
        ];
        let check = |what: &str| {
            for &(off, len) in &ranges {
                assert_eq!(
                    f.read_point(off, len).unwrap(),
                    data[off as usize..(off + len) as usize],
                    "{what} {off}+{len}"
                );
            }
        };
        // Cold: pages are loaded (no block), so the second pass hits; ranges over more than `POINT_PAGES_MAX` pages
        // are read directly.
        READS.with(|r| r.borrow_mut().clear());
        check("cold");
        let cold = READS.with(|r| std::mem::take(&mut *r.borrow_mut()));
        assert!(cold.iter().any(|&(_, o, l)| (o, l) == (5, 2 * BLOCK)), "a long range is one direct read: {cold:?}");
        assert!(cold.iter().filter(|&&(_, _, l)| l <= PAGE).all(|&(_, o, _)| o % PAGE == 0), "pages are aligned");
        assert!((0..4).all(|b| cache.peek((f.id, b)).is_none()), "point reads load no block");
        let (h0, m0) = cache.counters();
        check("paged");
        let warm = READS.with(|r| std::mem::take(&mut *r.borrow_mut()));
        assert_eq!(warm.len(), 2, "only the two long ranges read again: {warm:?}");
        let (h1, m1) = cache.counters();
        assert!(h1 > h0 && m1 - m0 == 2);
        // Two lookups in one page: one read.
        cache.clear();
        f.read_point(100, 4).unwrap();
        f.read_point(PAGE - 4, 4).unwrap();
        assert_eq!(READS.with(|r| std::mem::take(&mut *r.borrow_mut())).len(), 1);
        // Partly cached (block 1 only) and fully cached: the same bytes.
        f.read_vec(BLOCK, 1).unwrap();
        check("block 1");
        for b in 0..4 {
            f.read_vec(b * BLOCK, 1).unwrap();
        }
        READS.with(|r| r.borrow_mut().clear());
        check("blocks");
        assert!(READS.with(|r| r.borrow().is_empty()), "every range comes from the blocks");
        assert_eq!(f.u32s_point(1, 3).unwrap(), f.u32s(1, 3).unwrap());
        assert!(f.read_point(3 * BLOCK, 101).is_err());
        assert!(f.read_point(u64::MAX, 2).is_err());
        // The page share is its own CLOCK: pages never evict blocks.
        let small = Arc::new(BlockCache::new(0));
        let g = PagedFile::open(&path, &small).unwrap();
        g.read_vec(0, 1).unwrap();
        for p in 0..(3 * BLOCK / PAGE) {
            g.read_point(p * PAGE, 8).unwrap();
        }
        assert!(small.peek((g.id, 0)).is_some(), "block 0 survives the page loads");
    }
}
