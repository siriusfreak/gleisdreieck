//! External sort of byte records (§5.6.3): records are buffered up to a byte limit, sorted by their bytes, spilled as
//! run files (`len u32 | bytes` each) and merged k-way. Record encodings are chosen so that byte order is the wanted
//! order (big-endian integers, `\0`-terminated strings).

use crate::StoreError;
use crate::codec::le_u32;
use crate::fsutil::{fail, io_at, sync_dir};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// Buffers, sorts and spills byte records.
pub(crate) struct ExtSorter {
    dir: PathBuf,
    prefix: String,
    durable: bool,
    buf: Vec<u8>,
    idx: Vec<(u32, u32)>,
    limit: usize,
    runs: Vec<PathBuf>,
    next_run: u32,
    spilled: u64,
}

impl ExtSorter {
    /// Runs are named `<dir>/<prefix><n>.run`; `durable` runs are written to `.tmp`, fsynced and renamed.
    pub(crate) fn new(dir: &Path, prefix: &str, limit: usize, durable: bool) -> Self {
        ExtSorter {
            dir: dir.to_path_buf(),
            prefix: prefix.to_string(),
            durable,
            buf: Vec::new(),
            idx: Vec::new(),
            limit: limit.max(1 << 16),
            runs: Vec::new(),
            next_run: 0,
            spilled: 0,
        }
    }

    /// Adds existing run files (a resumed build).
    pub(crate) fn adopt(&mut self, runs: Vec<PathBuf>) {
        self.runs.extend(runs);
    }

    /// Bytes written to run files so far.
    pub(crate) fn spilled(&self) -> u64 {
        self.spilled
    }

    /// Bytes buffered in memory.
    pub(crate) fn buffered(&self) -> usize {
        self.buf.len() + self.idx.len() * 8
    }

    pub(crate) fn push(&mut self, rec: &[u8]) -> Result<(), StoreError> {
        let off = u32::try_from(self.buf.len()).ok();
        let len = u32::try_from(rec.len()).ok();
        match (off, len) {
            (Some(off), Some(len)) if self.buf.len() + rec.len() < u32::MAX as usize => {
                self.buf.extend_from_slice(rec);
                self.idx.push((off, len));
            }
            _ => {
                self.spill()?;
                let len = u32::try_from(rec.len()).map_err(|_| StoreError::Io("record too large".into()))?;
                self.buf.extend_from_slice(rec);
                self.idx.push((0, len));
            }
        }
        if self.buffered() >= self.limit {
            self.spill()?;
        }
        Ok(())
    }

    fn sort_mem(&mut self) {
        let buf = &self.buf;
        let at = |(o, l): (u32, u32)| buf.get(o as usize..o as usize + l as usize).unwrap_or(&[]);
        self.idx.sort_unstable_by(|&a, &b| at(a).cmp(at(b)));
    }

    /// Sorts the buffer and writes it as one run (nothing when empty).
    pub(crate) fn spill(&mut self) -> Result<(), StoreError> {
        if self.idx.is_empty() {
            return Ok(());
        }
        self.sort_mem();
        let name = format!("{}{:06}", self.prefix, self.next_run);
        self.next_run += 1;
        let tmp = self.dir.join(format!("{name}.tmp"));
        let path = self.dir.join(format!("{name}.run"));
        {
            let f = File::create(&tmp).map_err(|e| io_at(&tmp, e))?;
            let mut w = BufWriter::with_capacity(1 << 20, f);
            for &(o, l) in &self.idx {
                let rec = self.buf.get(o as usize..o as usize + l as usize).unwrap_or(&[]);
                w.write_all(&l.to_le_bytes()).map_err(|e| io_at(&tmp, e))?;
                w.write_all(rec).map_err(|e| io_at(&tmp, e))?;
                self.spilled += 4 + u64::from(l);
            }
            let f = w.into_inner().map_err(|e| io_at(&tmp, e.into_error()))?;
            if self.durable {
                crate::fsutil::fsync(&f).map_err(|e| io_at(&tmp, e))?;
            }
        }
        if self.durable {
            fail("build.run.tmp")?;
        }
        std::fs::rename(&tmp, &path).map_err(|e| io_at(&path, e))?;
        if self.durable {
            sync_dir(&self.dir)?;
        }
        self.runs.push(path);
        // Keep the capacity: re-growing the buffer for every run makes the allocator retain freed large blocks.
        self.buf.clear();
        self.idx.clear();
        Ok(())
    }

    /// The merged, sorted stream of every record pushed (and of adopted runs). More than [`MAX_FANIN`] runs (many
    /// small `shard_done` spills, halved shards) are first merged in groups into intermediate `.tmp` runs, so the
    /// final merge never holds more than `MAX_FANIN` files and read buffers open. The original runs stay untouched
    /// (a resumed build still finds them); `.tmp` files are dropped on resume.
    pub(crate) fn finish(mut self) -> Result<Merge, StoreError> {
        self.sort_mem();
        let mut runs = std::mem::take(&mut self.runs);
        let mut pass = 0u32;
        while runs.len() > MAX_FANIN {
            let mut next = Vec::with_capacity(runs.len() / MAX_FANIN + 1);
            for (gi, group) in runs.chunks(MAX_FANIN).enumerate() {
                if let [one] = group {
                    next.push(one.clone());
                    continue;
                }
                let path = self.dir.join(format!("{}merge-{pass}-{gi:06}.tmp", self.prefix));
                let mut m = Merge::new(open_runs(group)?)?;
                let f = File::create(&path).map_err(|e| io_at(&path, e))?;
                let mut w = BufWriter::with_capacity(1 << 20, f);
                let mut rec = Vec::new();
                while m.next_into(&mut rec)? {
                    let len = u32::try_from(rec.len()).map_err(|_| StoreError::Io("record too large".into()))?;
                    w.write_all(&len.to_le_bytes()).map_err(|e| io_at(&path, e))?;
                    w.write_all(&rec).map_err(|e| io_at(&path, e))?;
                }
                w.flush().map_err(|e| io_at(&path, e))?;
                next.push(path);
            }
            // Intermediate inputs of this pass are consumed.
            for r in &runs {
                if is_intermediate(r) && !next.contains(r) {
                    let _ = std::fs::remove_file(r);
                }
            }
            runs = next;
            pass += 1;
        }
        let mut sources = open_runs(&runs)?;
        // Open handles keep the data readable; intermediate files need no other cleanup.
        #[cfg(unix)]
        for r in runs.iter().filter(|r| is_intermediate(r)) {
            let _ = std::fs::remove_file(r);
        }
        if !self.idx.is_empty() {
            sources.push(Source::Mem {
                buf: std::mem::take(&mut self.buf),
                idx: std::mem::take(&mut self.idx),
                pos: 0,
            });
        }
        Merge::new(sources)
    }
}

/// Most runs merged at once (open files and 256 KiB read buffers; the default macOS limit is 256 descriptors).
pub(crate) const MAX_FANIN: usize = 64;

fn is_intermediate(p: &Path) -> bool {
    p.extension().is_some_and(|x| x == "tmp")
}

fn open_runs(runs: &[PathBuf]) -> Result<Vec<Source>, StoreError> {
    let mut sources = Vec::with_capacity(runs.len());
    for r in runs {
        let f = File::open(r).map_err(|e| io_at(r, e))?;
        sources.push(Source::File(BufReader::with_capacity(1 << 18, f), r.clone()));
    }
    Ok(sources)
}

enum Source {
    Mem { buf: Vec<u8>, idx: Vec<(u32, u32)>, pos: usize },
    File(BufReader<File>, PathBuf),
}

impl Source {
    /// Reads the next record into `out` (reusing its capacity); `false` at the end.
    fn next(&mut self, out: &mut Vec<u8>) -> Result<bool, StoreError> {
        out.clear();
        match self {
            Source::Mem { buf, idx, pos } => {
                let Some(&(o, l)) = idx.get(*pos) else { return Ok(false) };
                *pos += 1;
                out.extend_from_slice(buf.get(o as usize..o as usize + l as usize).unwrap_or(&[]));
                Ok(true)
            }
            Source::File(r, path) => {
                let mut len = [0u8; 4];
                match r.read_exact(&mut len) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
                    Err(e) => return Err(io_at(path, e)),
                }
                out.resize(le_u32(&len) as usize, 0);
                r.read_exact(out).map_err(|e| io_at(path, e))?;
                Ok(true)
            }
        }
    }
}

/// k-way merge over sorted runs.
pub(crate) struct Merge {
    sources: Vec<Source>,
    heap: BinaryHeap<Reverse<(Vec<u8>, usize)>>,
    spare: Vec<u8>,
}

impl Merge {
    fn new(mut sources: Vec<Source>) -> Result<Merge, StoreError> {
        let mut heap = BinaryHeap::with_capacity(sources.len());
        for (i, s) in sources.iter_mut().enumerate() {
            let mut rec = Vec::new();
            if s.next(&mut rec)? {
                heap.push(Reverse((rec, i)));
            }
        }
        Ok(Merge { sources, heap, spare: Vec::new() })
    }

    /// The next record in `out` (its previous buffer is recycled for the next read); `false` at the end. Buffers
    /// circulate between the heap and the caller, so merging allocates nothing per record.
    pub(crate) fn next_into(&mut self, out: &mut Vec<u8>) -> Result<bool, StoreError> {
        let Some(Reverse((rec, i))) = self.heap.pop() else { return Ok(false) };
        let mut buf = std::mem::replace(out, rec);
        if let Some(s) = self.sources.get_mut(i)
            && s.next(&mut buf)?
        {
            self.heap.push(Reverse((buf, i)));
        } else {
            self.spare = buf;
        }
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn next_rec(&mut self) -> Result<Option<Vec<u8>>, StoreError> {
        let mut out = std::mem::take(&mut self.spare);
        Ok(if self.next_into(&mut out)? { Some(out) } else { None })
    }

    /// The next record without consuming it.
    pub(crate) fn peek(&self) -> Option<&[u8]> {
        self.heap.peek().map(|Reverse((r, _))| r.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_across_runs() {
        let dir = crate::tests::util::tempdir("extsort");
        let mut s = ExtSorter::new(&dir, "t-", 0, true);
        let mut rng = gd_core::testutil::Lcg::new(3);
        let mut all: Vec<Vec<u8>> = Vec::new();
        for _ in 0..20_000 {
            let n = rng.below(12);
            let r: Vec<u8> = (0..n).map(|_| rng.below(4) as u8).collect();
            s.push(&r).unwrap();
            all.push(r);
        }
        assert!(s.spilled() > 0);
        let mut m = s.finish().unwrap();
        let mut got = Vec::new();
        while let Some(r) = m.next_rec().unwrap() {
            got.push(r);
        }
        all.sort();
        assert_eq!(got, all);
    }

    /// More runs than `MAX_FANIN` (two intermediate passes): same stream, originals kept, intermediates gone.
    #[test]
    fn merges_many_runs_in_passes() {
        let dir = crate::tests::util::tempdir("extsort-fanin");
        let mut s = ExtSorter::new(&dir, "t-", 0, false);
        let mut rng = gd_core::testutil::Lcg::new(5);
        let mut all: Vec<Vec<u8>> = Vec::new();
        let runs = MAX_FANIN * MAX_FANIN + 3;
        for i in 0..runs * 2 {
            let r: Vec<u8> = (0..1 + rng.below(6)).map(|_| rng.below(256) as u8).collect();
            s.push(&r).unwrap();
            all.push(r);
            if i % 2 == 1 {
                s.spill().unwrap();
            }
        }
        s.push(b"in-memory").unwrap();
        all.push(b"in-memory".to_vec());
        let mut m = s.finish().unwrap();
        let mut got = Vec::new();
        while let Some(r) = m.next_rec().unwrap() {
            got.push(r);
        }
        all.sort();
        assert_eq!(got, all);
        drop(m);
        let names: Vec<String> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.iter().filter(|n| n.ends_with(".run")).count(), runs);
        assert!(!names.iter().any(|n| n.ends_with(".tmp")), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
