//! External sort of byte records (§5.6.3): records are buffered up to a byte limit, sorted by their bytes, spilled as
//! run files and merged k-way. Record encodings are chosen so that byte order is the wanted order (big-endian
//! integers, `\0`-terminated strings).
//!
//! Run formats: durable runs (the package runs of a resumable build, adopted by a later process) are `len u32 | bytes`
//! per record. Runs that never outlive the sorter (the files and edges sorts of a base write, compaction) are
//! front-coded against the previous record of the run (`shared varint | suffix len varint | suffix`): sorted file paths
//! and edge destination labels share most of their bytes, so these runs take a fraction of the disk (S-17 disk peak).

use crate::StoreError;
use crate::codec::{W, le_u32};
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
    /// Front-coded run records (every non-durable sorter).
    fc: bool,
    buf: Vec<u8>,
    idx: Vec<(u32, u32)>,
    limit: usize,
    runs: Vec<PathBuf>,
    next_run: u32,
    spilled: u64,
}

impl ExtSorter {
    /// Runs are named `<dir>/<prefix><n>.run`; `durable` runs are written to `.tmp`, fsynced and renamed (and keep the
    /// `len u32 | bytes` format a resumed build reads); other runs are front-coded.
    pub(crate) fn new(dir: &Path, prefix: &str, limit: usize, durable: bool) -> Self {
        ExtSorter {
            dir: dir.to_path_buf(),
            prefix: prefix.to_string(),
            durable,
            fc: !durable,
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
        if self.buf.capacity() == 0 {
            // Reserved once at the full limit (pages are touched only as records arrive): growing by doubling would
            // free a block of every smaller size on the way, which the allocator keeps (footprint, §1.4 rule 2).
            self.buf.reserve_exact(self.limit);
            self.idx.reserve_exact(self.limit / 8);
        }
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

    /// Sorts the buffer: the whole index in order (the last buffer of [`Self::finish`] is merged from memory).
    fn sort_mem(&mut self) {
        let ends = sort_chunks(&self.buf, &mut self.idx);
        if ends.len() > 1 {
            let mut merged = Vec::with_capacity(self.idx.len());
            let _ = merge_chunks(&self.buf, &self.idx, &ends, |&e, _| {
                merged.push(e);
                Ok(())
            });
            self.idx = merged;
        }
    }

    /// Sorts the buffer and writes it as one run (nothing when empty).
    pub(crate) fn spill(&mut self) -> Result<(), StoreError> {
        if self.idx.is_empty() {
            return Ok(());
        }
        let ends = sort_chunks(&self.buf, &mut self.idx);
        let name = format!("{}{:06}", self.prefix, self.next_run);
        self.next_run += 1;
        let tmp = self.dir.join(format!("{name}.tmp"));
        let path = self.dir.join(format!("{name}.run"));
        {
            let mut w = RunWriter::create(&tmp, self.fc)?;
            if self.fc && ends.len() > 1 {
                // Large front-coded run: the merged order, encoded in parallel ranges (each range starts with a
                // record that shares nothing, which every reader accepts), written in order.
                let mut order: Vec<(u32, u32)> = Vec::with_capacity(self.idx.len());
                merge_chunks(&self.buf, &self.idx, &ends, |&e, _| {
                    order.push(e);
                    Ok(())
                })?;
                for part in encode_parallel(&self.buf, &order, ends.len())? {
                    w.put_encoded(&part)?;
                }
            } else {
                merge_chunks(&self.buf, &self.idx, &ends, |_, rec| w.put(rec))?;
            }
            self.spilled += w.len;
            let f = w.into_file()?;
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

    /// Spills the buffer and frees its memory (a sorter that only waits for its merge holds no buffer).
    pub(crate) fn spill_and_free(&mut self) -> Result<(), StoreError> {
        self.spill()?;
        self.buf = Vec::new();
        self.idx = Vec::new();
        Ok(())
    }

    /// The merged, sorted stream of every record pushed (and of adopted runs). More than [`MAX_FANIN`] runs (many
    /// small `shard_done` spills, halved shards) are first merged in groups into intermediate `.tmp` runs, so the
    /// final merge never holds more than `MAX_FANIN` files and read buffers open. `.tmp` files are dropped on resume.
    ///
    /// `release = false`: the original runs stay untouched (a resumed build still finds them). `release = true`: every
    /// run file is deleted as soon as it is consumed (after its intermediate pass, or when the final merge reaches its
    /// end), so the disk the runs take is given back while the merged stream is written elsewhere (S-17). The caller
    /// must have made the runs unreferenced first (a resumable build drops its `build.json`).
    pub(crate) fn finish(mut self, release: bool) -> Result<Merge, StoreError> {
        self.sort_mem();
        let fc = self.fc;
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
                let mut m = Merge::new(open_runs(group, fc, false)?)?;
                let mut w = RunWriter::create(&path, fc)?;
                let mut rec = Vec::new();
                while m.next_into(&mut rec)? {
                    w.put(&rec)?;
                }
                drop(w.into_file()?);
                drop(m);
                // Inputs of this group are consumed: intermediates always, originals when released.
                for r in group {
                    if release || is_intermediate(r) {
                        let _ = std::fs::remove_file(r);
                    }
                }
                next.push(path);
            }
            runs = next;
            pass += 1;
        }
        let mut sources = open_runs(&runs, fc, release)?;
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

/// Buffers with fewer records are sorted on the calling thread.
const PAR_SORT_MIN: usize = 1 << 15;

/// Most threads sorting one buffer.
const SORT_THREADS: usize = 4;

/// Sorts `idx` (records `(offset, len)` of `buf`) by record bytes. A large buffer is cut into up to
/// [`SORT_THREADS`] chunks sorted on scoped threads (a spill is on the path of a base write, §5.8). Returns the chunk
/// ends; [`merge_chunks`] visits the records in order.
fn sort_chunks(buf: &[u8], idx: &mut [(u32, u32)]) -> Vec<usize> {
    let at = |(o, l): (u32, u32)| buf.get(o as usize..o as usize + l as usize).unwrap_or(&[]);
    let n = idx.len();
    let k = if n < PAR_SORT_MIN {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |p| p.get()).clamp(1, SORT_THREADS)
    };
    if k <= 1 {
        idx.sort_unstable_by(|&a, &b| at(a).cmp(at(b)));
        return vec![n];
    }
    let size = n.div_ceil(k);
    let class = crate::search::worker_class();
    std::thread::scope(|s| {
        for c in idx.chunks_mut(size) {
            s.spawn(move || {
                crate::search::inherit_class(class);
                c.sort_unstable_by(|&a, &b| at(a).cmp(at(b)))
            });
        }
    });
    (1..=n.div_ceil(size)).map(|i| (i * size).min(n)).collect()
}

/// Visits the records of the sorted chunks `idx[..ends[0]]`, `idx[ends[0]..ends[1]]`, … in byte order (equal records
/// are equal bytes, so the order among them does not matter).
fn merge_chunks(
    buf: &[u8],
    idx: &[(u32, u32)],
    ends: &[usize],
    mut f: impl FnMut(&(u32, u32), &[u8]) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    let at = |(o, l): (u32, u32)| buf.get(o as usize..o as usize + l as usize).unwrap_or(&[]);
    let mut pos: Vec<usize> = std::iter::once(0).chain(ends.iter().copied()).take(ends.len()).collect();
    loop {
        let mut best: Option<usize> = None;
        for (c, &p) in pos.iter().enumerate() {
            if p >= ends.get(c).copied().unwrap_or(0) {
                continue;
            }
            let better = match best {
                None => true,
                Some(b) => idx.get(p).map(|&e| at(e)) < idx.get(pos.get(b).copied().unwrap_or(0)).map(|&e| at(e)),
            };
            if better {
                best = Some(c);
            }
        }
        let Some(c) = best else { return Ok(()) };
        let Some(p) = pos.get_mut(c) else { return Ok(()) };
        if let Some(e) = idx.get(*p) {
            f(e, at(*e))?;
        }
        *p += 1;
    }
}

/// Length of the common prefix of two byte strings (8 bytes at a time).
pub(crate) fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    for (x, y) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        let d = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if d != 0 {
            return i + (d.trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    let tail = a.get(i..n).unwrap_or(&[]).iter().zip(b.get(i..n).unwrap_or(&[])).take_while(|(x, y)| x == y).count();
    i + tail
}

/// One front-coded run record: `shared varint | suffix len varint | suffix`.
fn fc_record(out: &mut Vec<u8>, shared: usize, rec: &[u8]) {
    let mut h = W(std::mem::take(out));
    h.var(shared as u64);
    h.var(rec.len().saturating_sub(shared) as u64);
    h.0.extend_from_slice(rec.get(shared..).unwrap_or(&[]));
    *out = h.0;
}

/// Front-codes the records `order` (sorted, `(offset, len)` of `buf`) in `k` contiguous ranges on scoped threads.
fn encode_parallel(buf: &[u8], order: &[(u32, u32)], k: usize) -> Result<Vec<Vec<u8>>, StoreError> {
    let at = |(o, l): (u32, u32)| buf.get(o as usize..o as usize + l as usize).unwrap_or(&[]);
    let size = order.len().div_ceil(k.max(1)).max(1);
    let class = crate::search::worker_class();
    std::thread::scope(|s| {
        let hs: Vec<_> = order
            .chunks(size)
            .map(|range| {
                s.spawn(move || {
                    crate::search::inherit_class(class);
                    let bytes: usize = range.iter().map(|&(_, l)| l as usize).sum();
                    let mut out = Vec::with_capacity(bytes / 2 + range.len() * 2);
                    let mut prev: &[u8] = &[];
                    for &e in range {
                        let rec = at(e);
                        fc_record(&mut out, common_prefix(prev, rec), rec);
                        prev = rec;
                    }
                    out
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().map_err(|_| StoreError::Io("run encoding thread panicked".into()))).collect()
    })
}

/// Most runs merged at once (open files and 256 KiB read buffers; the default macOS limit is 256 descriptors).
pub(crate) const MAX_FANIN: usize = 64;

fn is_intermediate(p: &Path) -> bool {
    p.extension().is_some_and(|x| x == "tmp")
}

/// `release`: each file is deleted when its source reaches the end.
fn open_runs(runs: &[PathBuf], fc: bool, release: bool) -> Result<Vec<Source>, StoreError> {
    let mut sources = Vec::with_capacity(runs.len());
    for r in runs {
        let f = File::open(r).map_err(|e| io_at(r, e))?;
        sources.push(Source::File(RunReader {
            r: Some(BufReader::with_capacity(1 << 18, f)),
            path: r.clone(),
            fc,
            prev: Vec::new(),
            release,
        }));
    }
    Ok(sources)
}

/// Writes one run file in either format.
struct RunWriter {
    w: BufWriter<File>,
    path: PathBuf,
    fc: bool,
    prev: Vec<u8>,
    head: Vec<u8>,
    /// Bytes written.
    len: u64,
}

impl RunWriter {
    fn create(path: &Path, fc: bool) -> Result<RunWriter, StoreError> {
        let f = File::create(path).map_err(|e| io_at(path, e))?;
        Ok(RunWriter {
            w: BufWriter::with_capacity(1 << 20, f),
            path: path.to_path_buf(),
            fc,
            prev: Vec::new(),
            head: Vec::new(),
            len: 0,
        })
    }

    fn put(&mut self, rec: &[u8]) -> Result<(), StoreError> {
        let len = u32::try_from(rec.len()).map_err(|_| StoreError::Io("record too large".into()))?;
        self.head.clear();
        if self.fc {
            let shared = common_prefix(&self.prev, rec);
            fc_record(&mut self.head, shared, rec);
            self.prev.truncate(shared);
            self.prev.extend_from_slice(rec.get(shared..).unwrap_or(&[]));
        } else {
            self.head.extend_from_slice(&len.to_le_bytes());
            self.head.extend_from_slice(rec);
        }
        self.w.write_all(&self.head).map_err(|e| io_at(&self.path, e))?;
        self.len += self.head.len() as u64;
        Ok(())
    }

    /// Front-coded records from [`encode_parallel`] (the first shares nothing); the next [`Self::put`] starts afresh.
    fn put_encoded(&mut self, bytes: &[u8]) -> Result<(), StoreError> {
        self.prev.clear();
        self.w.write_all(bytes).map_err(|e| io_at(&self.path, e))?;
        self.len += bytes.len() as u64;
        Ok(())
    }

    fn into_file(self) -> Result<File, StoreError> {
        let path = self.path;
        self.w.into_inner().map_err(|e| io_at(&path, e.into_error()))
    }
}

/// Reads one run file in either format.
struct RunReader {
    /// `None` once the end was reached.
    r: Option<BufReader<File>>,
    path: PathBuf,
    fc: bool,
    /// The previous record (front-coded runs).
    prev: Vec<u8>,
    /// Delete the file at the end.
    release: bool,
}

impl RunReader {
    fn next(&mut self, out: &mut Vec<u8>) -> Result<bool, StoreError> {
        let Some(r) = self.r.as_mut() else { return Ok(false) };
        let first = if self.fc { read_var(r, &self.path, true)? } else { read_u32(r, &self.path)?.map(u64::from) };
        let Some(first) = first else {
            // The end: close the file, then give its disk back.
            self.r = None;
            self.prev = Vec::new();
            if self.release {
                let _ = std::fs::remove_file(&self.path);
            }
            return Ok(false);
        };
        let corrupt = || StoreError::Corrupt(format!("{}: bad run record", self.path.display()));
        if self.fc {
            let shared = usize::try_from(first).map_err(|_| corrupt())?;
            let suffix = read_var(r, &self.path, false)?.and_then(|v| usize::try_from(v).ok()).ok_or_else(corrupt)?;
            if shared > self.prev.len() || suffix > u32::MAX as usize {
                return Err(corrupt());
            }
            self.prev.truncate(shared);
            self.prev.resize(shared + suffix, 0);
            r.read_exact(self.prev.get_mut(shared..).unwrap_or(&mut [])).map_err(|e| io_at(&self.path, e))?;
            out.extend_from_slice(&self.prev);
        } else {
            out.resize(usize::try_from(first).map_err(|_| corrupt())?, 0);
            r.read_exact(out).map_err(|e| io_at(&self.path, e))?;
        }
        Ok(true)
    }
}

/// A little-endian u32; `None` at a clean end of file.
fn read_u32(r: &mut BufReader<File>, path: &Path) -> Result<Option<u32>, StoreError> {
    let mut b = [0u8; 4];
    match r.read_exact(&mut b) {
        Ok(()) => Ok(Some(le_u32(&b))),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(io_at(path, e)),
    }
}

/// A LEB128 varint; `None` at a clean end of file when `eof_ok` (an end inside a varint is an error).
fn read_var(r: &mut BufReader<File>, path: &Path, eof_ok: bool) -> Result<Option<u64>, StoreError> {
    let mut v = 0u64;
    let mut shift = 0u32;
    loop {
        let mut b = [0u8; 1];
        match r.read_exact(&mut b) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && eof_ok && shift == 0 => return Ok(None),
            Err(e) => return Err(io_at(path, e)),
        }
        if shift >= 64 {
            return Err(StoreError::Corrupt(format!("{}: varint too long", path.display())));
        }
        v |= u64::from(b[0] & 0x7f) << shift;
        if b[0] & 0x80 == 0 {
            return Ok(Some(v));
        }
        shift += 7;
    }
}

enum Source {
    Mem { buf: Vec<u8>, idx: Vec<(u32, u32)>, pos: usize },
    File(RunReader),
}

impl Source {
    /// Reads the next record into `out` (reusing its capacity); `false` at the end.
    fn next(&mut self, out: &mut Vec<u8>) -> Result<bool, StoreError> {
        out.clear();
        match self {
            Source::Mem { buf, idx, pos } => {
                let Some(&(o, l)) = idx.get(*pos) else {
                    // Consumed: the memory goes back now, not when the merge is dropped.
                    *buf = Vec::new();
                    *idx = Vec::new();
                    return Ok(false);
                };
                *pos += 1;
                out.extend_from_slice(buf.get(o as usize..o as usize + l as usize).unwrap_or(&[]));
                Ok(true)
            }
            Source::File(r) => r.next(out),
        }
    }
}

/// Largest record buffer a merge recycles.
const KEEP_BUFFER: usize = 1 << 20;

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
        // A buffer grown by one large record is not kept circulating for the rest of the merge.
        if buf.capacity() > KEEP_BUFFER {
            buf = Vec::new();
        }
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

    /// Runs the merge on a thread of its own, so reading and merging the runs overlap with the caller's work on the
    /// records (a base write's files pass and edge join, §5.8). Records arrive in batches of ≈ [`BATCH_BYTES`]; at
    /// most [`BATCH_QUEUE`] wait. When the [`Prefetch`] is dropped early the thread stops at its next batch.
    pub(crate) fn prefetch(mut self) -> Result<Prefetch, StoreError> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Batch, StoreError>>(BATCH_QUEUE);
        let (back_tx, back_rx) = std::sync::mpsc::channel::<Batch>();
        let class = crate::search::worker_class();
        let spawned = std::thread::Builder::new().name("gd-store-merge".into()).spawn(move || {
            crate::search::inherit_class(class);
            let mut rec = Vec::new();
            loop {
                let mut b = back_rx.try_recv().unwrap_or_default();
                b.bytes.clear();
                b.ends.clear();
                let mut end = false;
                while b.bytes.len() < BATCH_BYTES {
                    match self.next_into(&mut rec) {
                        Ok(true) => {
                            b.bytes.extend_from_slice(&rec);
                            b.ends.push(u32::try_from(b.bytes.len()).unwrap_or(u32::MAX));
                        }
                        Ok(false) => {
                            end = true;
                            break;
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    }
                }
                if !b.ends.is_empty() && tx.send(Ok(b)).is_err() {
                    return;
                }
                if end {
                    // The end marker: a thread that stops without it failed.
                    let _ = tx.send(Ok(Batch::default()));
                    return;
                }
            }
        });
        spawned.map_err(|e| StoreError::Io(format!("merge thread: {e}")))?;
        Ok(Prefetch { rx: Some(rx), back: back_tx, cur: Batch::default(), pos: 0, at: 0 })
    }
}

/// Bytes of records per [`Prefetch`] batch.
const BATCH_BYTES: usize = 1 << 18;
/// Batches a [`Prefetch`] thread may be ahead.
const BATCH_QUEUE: usize = 4;

/// Records `bytes[ends[i - 1]..ends[i]]`.
#[derive(Default)]
struct Batch {
    bytes: Vec<u8>,
    ends: Vec<u32>,
}

/// The stream of a [`Merge`] running on its own thread ([`Merge::prefetch`]).
pub(crate) struct Prefetch {
    rx: Option<std::sync::mpsc::Receiver<Result<Batch, StoreError>>>,
    /// Consumed batches go back to the thread for reuse.
    back: std::sync::mpsc::Sender<Batch>,
    cur: Batch,
    /// Next record of `cur` and its offset.
    pos: usize,
    at: usize,
}

impl Prefetch {
    /// The next record in `out`; `false` at the end.
    pub(crate) fn next_into(&mut self, out: &mut Vec<u8>) -> Result<bool, StoreError> {
        if self.pos >= self.cur.ends.len() {
            let Some(rx) = self.rx.as_ref() else { return Ok(false) };
            let b = rx.recv().map_err(|_| StoreError::Io("merge thread stopped".into()))??;
            if b.ends.is_empty() {
                self.rx = None;
                return Ok(false);
            }
            let done = std::mem::replace(&mut self.cur, b);
            let _ = self.back.send(done);
            self.pos = 0;
            self.at = 0;
        }
        let end = self.cur.ends.get(self.pos).copied().unwrap_or(0) as usize;
        out.clear();
        out.extend_from_slice(self.cur.bytes.get(self.at..end).unwrap_or(&[]));
        self.pos += 1;
        self.at = end;
        Ok(true)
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
        let mut m = s.finish(false).unwrap();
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
        let mut m = s.finish(false).unwrap();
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

    /// Non-durable runs are front-coded: sorted records with long shared prefixes (edge destination labels, file
    /// paths) take a fraction of the raw `len | bytes` size, and read back identically, also through intermediate
    /// passes.
    #[test]
    fn front_coded_runs_are_small_and_exact() {
        let dir = crate::tests::util::tempdir("extsort-fc");
        let mut raw = ExtSorter::new(&dir, "raw-", 0, true);
        let mut fc = ExtSorter::new(&dir, "fc-", 0, false);
        let mut rng = gd_core::testutil::Lcg::new(9);
        let mut all: Vec<Vec<u8>> = Vec::new();
        for i in 0..60_000u32 {
            let mut r =
                format!("\0services/payments/ledger/impl/{}\0lib_{}\0", rng.below(40), rng.below(30)).into_bytes();
            r.extend_from_slice(&i.to_be_bytes());
            r.push(rng.below(5) as u8);
            if i % 997 == 0 {
                r.clear();
            }
            raw.push(&r).unwrap();
            fc.push(&r).unwrap();
            all.push(r);
        }
        raw.spill().unwrap();
        fc.spill().unwrap();
        assert!(fc.spilled() * 4 < raw.spilled(), "front-coded {} vs raw {}", fc.spilled(), raw.spilled());
        all.sort();
        for s in [raw, fc] {
            let mut m = s.finish(false).unwrap();
            let mut got = Vec::new();
            while let Some(r) = m.next_rec().unwrap() {
                got.push(r);
            }
            assert!(got == all);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `finish(true)`: every run file (original and intermediate) is gone once the merge has consumed it; the stream is
    /// unchanged.
    #[test]
    fn released_runs_are_deleted_once_consumed() {
        for runs in [5usize, MAX_FANIN + 9] {
            let dir = crate::tests::util::tempdir("extsort-release");
            for durable in [true, false] {
                let prefix = if durable { "d-" } else { "n-" };
                let mut s = ExtSorter::new(&dir, prefix, 0, durable);
                let mut all: Vec<Vec<u8>> = Vec::new();
                for i in 0..runs * 3 {
                    let r = format!("k{:05}", (i * 7919) % 10_007).into_bytes();
                    s.push(&r).unwrap();
                    all.push(r);
                    if i % 3 == 2 {
                        s.spill().unwrap();
                    }
                }
                let files = |d: &Path| {
                    std::fs::read_dir(d)
                        .unwrap()
                        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with(prefix))
                        .count()
                };
                assert_eq!(files(&dir), runs);
                let mut m = s.finish(true).unwrap();
                let mut got = Vec::new();
                while let Some(r) = m.next_rec().unwrap() {
                    got.push(r);
                }
                all.sort();
                assert_eq!(got, all);
                assert_eq!(files(&dir), 0, "runs={runs} durable={durable}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// `common_prefix` equals the byte-by-byte count (lengths around the 8-byte steps, mismatches at every offset).
    #[test]
    fn common_prefix_matches_bytewise() {
        let mut rng = gd_core::testutil::Lcg::new(11);
        for _ in 0..20_000 {
            let n = rng.below(40);
            let a: Vec<u8> = (0..n).map(|_| rng.below(3) as u8).collect();
            let mut b = a.clone();
            b.truncate(rng.below(n + 1));
            if !b.is_empty() && rng.below(2) == 0 {
                let i = rng.below(b.len());
                b[i] ^= 1 << rng.below(8);
            }
            b.extend((0..rng.below(10)).map(|_| rng.below(3) as u8));
            let want = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
            assert_eq!(common_prefix(&a, &b), want, "{a:?} {b:?}");
            assert_eq!(common_prefix(&b, &a), want);
        }
    }

    /// Buffers of ≥ `PAR_SORT_MIN` records are sorted in parallel chunks: spilled runs (front-coded ones encoded in
    /// parallel ranges, durable ones as they are) and the in-memory last buffer of `finish` give the sorted stream,
    /// also through `prefetch` (batches cut at every size, one record larger than a batch).
    #[test]
    fn parallel_spills_keep_the_order() {
        let dir = crate::tests::util::tempdir("extsort-par");
        let mut rng = gd_core::testutil::Lcg::new(17);
        let mut all: Vec<Vec<u8>> = Vec::new();
        for _ in 0..3 * PAR_SORT_MIN + 77 {
            let n = rng.below(30);
            let mut r: Vec<u8> = b"pkg/sub/".to_vec();
            r.extend((0..n).map(|_| b'a' + rng.below(4) as u8));
            all.push(r);
        }
        all.push(vec![b'z'; BATCH_BYTES + 1000]);
        for (durable, prefetch) in [(false, false), (true, false), (false, true)] {
            let mut s = ExtSorter::new(&dir, if durable { "pd-" } else { "pn-" }, 64 << 20, durable);
            for (i, r) in all.iter().enumerate() {
                s.push(r).unwrap();
                if i == 2 * PAR_SORT_MIN + 5 {
                    s.spill().unwrap();
                }
            }
            assert!(s.spilled() > 0);
            let mut got = Vec::new();
            if prefetch {
                let mut p = s.finish(true).unwrap().prefetch().unwrap();
                let mut r = Vec::new();
                while p.next_into(&mut r).unwrap() {
                    got.push(r.clone());
                }
                assert!(!p.next_into(&mut r).unwrap(), "the end stays the end");
            } else {
                let mut m = s.finish(true).unwrap();
                while let Some(r) = m.next_rec().unwrap() {
                    got.push(r);
                }
            }
            let mut want = all.clone();
            want.sort();
            assert!(got == want, "durable={durable} prefetch={prefetch}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A prefetched merge of nothing ends at once; dropping a prefetch early stops its thread (no hang, the runs go).
    #[test]
    fn prefetch_empty_and_dropped_early() {
        let dir = crate::tests::util::tempdir("extsort-prefetch");
        let s = ExtSorter::new(&dir, "e-", 0, false);
        let mut p = s.finish(true).unwrap().prefetch().unwrap();
        assert!(!p.next_into(&mut Vec::new()).unwrap());
        let mut s = ExtSorter::new(&dir, "f-", 0, false);
        for i in 0..200_000u32 {
            s.push(&i.to_be_bytes()).unwrap();
        }
        let mut p = s.finish(true).unwrap().prefetch().unwrap();
        let mut r = Vec::new();
        assert!(p.next_into(&mut r).unwrap());
        assert_eq!(r, 0u32.to_be_bytes());
        drop(p);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
