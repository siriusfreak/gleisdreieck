//! Sharded CLOCK block cache over positioned reads (§5.6.2): 64 KiB blocks, `read_at`, no `mmap`.

use crate::StoreError;
use crate::codec::{le_u32, le_u64};
use crate::fsutil::{io_at, read_exact_at};
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Block size of the cache.
pub(crate) const BLOCK: u64 = 64 * 1024;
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

/// The shared block cache of all bases of one store.
pub(crate) struct BlockCache {
    shards: Vec<Mutex<Shard>>,
    per_shard: usize,
    next_file: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl std::fmt::Debug for BlockCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockCache").field("per_shard", &self.per_shard).finish_non_exhaustive()
    }
}

impl BlockCache {
    pub(crate) fn new(bytes: usize) -> Self {
        let blocks = (bytes as u64 / BLOCK).max(SHARDS as u64 * 2);
        let per_shard = usize::try_from(blocks).unwrap_or(usize::MAX) / SHARDS;
        BlockCache {
            shards: (0..SHARDS).map(|_| Mutex::new(Shard::default())).collect(),
            per_shard,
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

    /// Drops every cached block (cold-cache measurements).
    pub(crate) fn clear(&self) {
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

    fn get(&self, key: Key, load: impl FnOnce() -> Result<Vec<u8>, StoreError>) -> Result<Arc<Vec<u8>>, StoreError> {
        let Some(shard) = self.shard(key) else { return load().map(Arc::new) };
        if let Ok(mut s) = shard.lock()
            && let Some(&i) = s.map.get(&key)
            && let Some(slot) = s.slots.get_mut(i)
        {
            slot.referenced = true;
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(slot.data.clone());
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let data = Arc::new(load()?);
        if let Ok(mut s) = shard.lock() {
            let s = &mut *s;
            if s.map.contains_key(&key) {
                return Ok(data);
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
        Ok(data)
    }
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

    /// The `i`-th little-endian `u32`.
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
}
