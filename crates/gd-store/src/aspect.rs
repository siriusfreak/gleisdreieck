//! Aspect records (§5.6.1 `aspect/`): T2/T3 `InfoSummary` JSON records appended to segments
//! (`len | fnv1a64 | payload` frames; payload `0 json` = a summary, `1 var(aspect_gen)` = a batch commit marker) plus
//! a sorted index `(fnv1a64(label) → seg u16 | off u48)` checkpointed to `aspect-<n>.idx`. Batches become visible only
//! with their marker; on open, segment tails past the checkpoint are replayed and torn batches truncated. Segments are
//! compacted when live / total < 50 % (S-17).

use crate::StoreError;
use crate::codec::{R, W, frame, le_u32, le_u64, unframe};
use crate::fsutil::{fail, io_at, read_all, read_exact_at, remove_file, sync_dir, write_atomic};
use crate::manifest::AspectEntry;
use gd_sync::reduce::InfoSummary;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Roll to a new segment above this size.
const SEG_ROLL: u64 = 256 << 20;
/// Checkpoint the index when the unindexed tail exceeds this many labels.
const CHECKPOINT: usize = 4096;
/// Never compact below this many records.
const MIN_COMPACT: u64 = 1024;

fn loc(seg: usize, off: u64) -> u64 {
    ((seg as u64 & SEG_MASK) << 48) | (off & ((1 << 48) - 1))
}

/// Flag bit of a location (the top bit of the segment number): the record promotes a rule that is neither a test nor
/// a binary by its rule class to executable (`executable_info`, v2.1 `index_from_graph`), so
/// [`crate::Snapshot::iter_runnable`] finds the few such targets without reading every record. A binary without the
/// flag sees segment ≥ 32768 there, i.e. a missing record, never a corrupt one. Records indexed before the flag
/// existed get it when the next sync re-puts them.
const EXEC_FLAG: u64 = 1 << 63;
/// Segment number bits below the flag.
const SEG_MASK: u64 = (1 << 15) - 1;

fn exec_flag(s: &InfoSummary) -> u64 {
    let (test, binary) = gd_index::guess_kind(&s.kind);
    if !s.kind.is_empty() && s.executable && !test && !binary { EXEC_FLAG } else { 0 }
}

fn label_hash(label: &str) -> u64 {
    gd_core::fnv1a64(label.as_bytes())
}

/// The read side of the aspect records of one snapshot.
#[derive(Debug, Clone, Default)]
pub(crate) struct AspectView {
    files: Vec<Arc<File>>,
    sorted: Arc<Vec<(u64, u64)>>,
    tail: Arc<HashMap<u64, u64>>,
    pub(crate) aspect_gen: u64,
    pub(crate) live: u64,
}

impl AspectView {
    fn loc_of(&self, h: u64) -> Option<u64> {
        if let Some(&l) = self.tail.get(&h) {
            return Some(l);
        }
        self.sorted.binary_search_by(|(k, _)| k.cmp(&h)).ok().and_then(|i| self.sorted.get(i)).map(|&(_, l)| l)
    }

    pub(crate) fn contains(&self, label: &str) -> bool {
        self.loc_of(label_hash(label)).is_some()
    }

    /// Whether `label`'s record promotes a non-test, non-binary rule to executable (no record read).
    pub(crate) fn promotes_executable(&self, label: &str) -> bool {
        self.loc_of(label_hash(label)).is_some_and(|l| l & EXEC_FLAG != 0)
    }

    /// Labels whose records promote a non-test, non-binary rule to executable (flagged locations only are read).
    pub(crate) fn promoted_labels(&self) -> Result<Vec<String>, StoreError> {
        let mut out = Vec::new();
        for (&h, &l) in self.sorted.iter().map(|(h, l)| (h, l)).chain(self.tail.iter()) {
            // A sorted entry superseded by the tail is stale.
            if l & EXEC_FLAG == 0 || self.loc_of(h) != Some(l) {
                continue;
            }
            if let Some(s) = read_summary(&self.files, l)? {
                out.push(s.label);
            }
        }
        out.sort();
        out.dedup();
        Ok(out)
    }

    pub(crate) fn get(&self, label: &str) -> Result<Option<InfoSummary>, StoreError> {
        let Some(l) = self.loc_of(label_hash(label)) else { return Ok(None) };
        let s = read_summary(&self.files, l)?;
        Ok(s.filter(|s| s.label == label))
    }
}

/// The v2.1 index entry of an aspect record (`gd_sync::index_from_graph`'s `summary_of`, without BUILD file: the
/// store keeps the query's location). Merged over the T1 summary with [`gd_index::query::merge_summary`], it gives
/// the summary the v2.1 engine serves after a sync: `executable_info` promotes a non-test rule to executable, the
/// aspect's `tags`, `srcs` (workspace sources only), `langs` (rule tables, JVM/Kotlin, Python, Go providers, then
/// source extensions), `main_class`/`test_class` and the Python main file of runnable main-repository targets.
pub(crate) fn summary_of_aspect(s: &InfoSummary) -> gd_index::TargetSummary {
    use gd_index::{IndexSource, Lang, TargetSummary};
    let mut t = TargetSummary::new(&s.label, &s.kind, IndexSource::Aspect);
    t.is_executable = t.is_executable || (s.executable && !t.is_test);
    t.tags = s.tags.clone();
    t.srcs = s.srcs.iter().filter_map(gd_sync::paths::Place::workspace_rel).map(str::to_string).collect();
    let mut langs = gd_index::langs_for_kind(&s.kind);
    let mut add = |l: Lang| {
        if !langs.contains(&l) {
            langs.push(l);
        }
    };
    if let Some(j) = &s.jvm
        && (j.kotlin || !j.jars.is_empty() || j.main_class.is_some() || j.test_class.is_some())
    {
        if j.kotlin {
            add(Lang::Kotlin);
        }
        add(Lang::Java);
    }
    if s.python.is_some() {
        add(Lang::Python);
    }
    if s.go.is_some() {
        add(Lang::Go);
    }
    for f in &t.srcs {
        if let Some(l) = gd_index::lang_of_file(f) {
            add(l);
        }
    }
    t.langs = langs;
    if let Some(j) = &s.jvm {
        t.main_class = j.main_class.clone();
        t.test_class = j.test_class.clone();
    }
    if let Some(py) = &s.python
        && t.is_runnable()
        && !t.external
    {
        t.main_file = py.main_file.clone();
    }
    t
}

fn read_summary(files: &[Arc<File>], l: u64) -> Result<Option<InfoSummary>, StoreError> {
    let (seg, off) = (usize::try_from((l >> 48) & SEG_MASK).unwrap_or(0), l & ((1 << 48) - 1));
    let Some(f) = files.get(seg) else { return Ok(None) };
    let mut head = [0u8; 12];
    read_exact_at(f, &mut head, off).map_err(|e| StoreError::Io(e.to_string()))?;
    let len = le_u32(&head) as usize;
    let mut payload = vec![0u8; len];
    read_exact_at(f, &mut payload, off + 12).map_err(|e| StoreError::Io(e.to_string()))?;
    if gd_core::fnv1a64(&payload) != le_u64(head.get(4..).unwrap_or(&[])) {
        return Err(StoreError::Corrupt("aspect record checksum".to_string()));
    }
    match payload.split_first() {
        Some((0, json)) => {
            serde_json::from_slice(json).map(Some).map_err(|e| StoreError::Corrupt(format!("aspect record: {e}")))
        }
        _ => Ok(None),
    }
}

/// The writer side.
pub(crate) struct AspectStore {
    dir: PathBuf,
    entry: AspectEntry,
    files: Vec<Arc<File>>,
    lens: Vec<u64>,
    sorted: Arc<Vec<(u64, u64)>>,
    tail: Arc<HashMap<u64, u64>>,
    aspect_gen: u64,
    total: u64,
    next_n: u64,
    pending_delete: Vec<String>,
}

impl std::fmt::Debug for AspectStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AspectStore").field("entry", &self.entry).finish_non_exhaustive()
    }
}

fn seg_no(name: &str) -> u64 {
    name.trim_start_matches("ai-").trim_end_matches(".seg").parse().unwrap_or(0)
}

impl AspectStore {
    /// Opens the segments named by the MANIFEST (`index/aspect/`), replays tails, drops unreferenced files.
    pub(crate) fn open(index: &Path, entry: &AspectEntry) -> Result<AspectStore, StoreError> {
        let dir = index.join("aspect");
        std::fs::create_dir_all(&dir).map_err(|e| io_at(&dir, e))?;
        // Unreferenced segment/index files (an interrupted compaction).
        for e in std::fs::read_dir(&dir).map_err(|e| io_at(&dir, e))? {
            let p = e.map_err(|e| io_at(&dir, e))?.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            if !entry.segments.contains(&name) && name != entry.idx {
                remove_file(&p)?;
            }
        }
        let mut sorted: Vec<(u64, u64)> = Vec::new();
        let mut covered: Vec<u64> = Vec::new();
        let mut total = 0u64;
        if !entry.idx.is_empty() {
            let b = read_all(&dir.join(&entry.idx))?;
            let mut r = R::new(&b);
            let n = r.u64()? as usize;
            sorted.reserve(n);
            for _ in 0..n {
                let h = r.u64()?;
                sorted.push((h, r.u64()?));
            }
            let ns = r.u32()? as usize;
            for _ in 0..ns {
                covered.push(r.u64()?);
            }
            total = r.u64()?;
        }
        let mut files = Vec::new();
        let mut lens = Vec::new();
        let mut tail: HashMap<u64, u64> = HashMap::new();
        let mut aspect_gen = entry.aspect_gen;
        for (si, name) in entry.segments.iter().enumerate() {
            let path = dir.join(name);
            let f = OpenOptions::new().read(true).append(true).create(true).open(&path).map_err(|e| io_at(&path, e))?;
            let start = covered.get(si).copied().unwrap_or(0);
            let bytes = read_all(&path)?;
            let rest = bytes.get(usize::try_from(start).unwrap_or(0)..).unwrap_or(&[]);
            let (frames, _) = unframe(rest);
            let mut pending: Vec<(u64, u64)> = Vec::new();
            let mut pos = start;
            let mut committed = start;
            for p in frames {
                match p.split_first() {
                    Some((0, json)) => {
                        if let Ok(s) = serde_json::from_slice::<InfoSummary>(json) {
                            pending.push((label_hash(&s.label), loc(si, pos) | exec_flag(&s)));
                        }
                    }
                    Some((1, rest)) => {
                        aspect_gen = aspect_gen.max(R::new(rest).var().unwrap_or(0));
                        total += pending.len() as u64;
                        tail.extend(pending.drain(..));
                        committed = pos + 12 + p.len() as u64;
                    }
                    _ => {}
                }
                pos += 12 + p.len() as u64;
            }
            // Drop a torn or uncommitted tail.
            if committed < bytes.len() as u64 {
                f.set_len(committed).map_err(|e| io_at(&path, e))?;
                crate::fsutil::fsync(&f).map_err(|e| io_at(&path, e))?;
            }
            files.push(Arc::new(f));
            lens.push(committed);
        }
        let next_n = entry
            .segments
            .iter()
            .map(|s| seg_no(s))
            .chain(std::iter::once(
                entry.idx.trim_start_matches("aspect-").trim_end_matches(".idx").parse().unwrap_or(0),
            ))
            .max()
            .map_or(0, |n| n + 1);
        Ok(AspectStore {
            dir,
            entry: entry.clone(),
            files,
            lens,
            sorted: Arc::new(sorted),
            tail: Arc::new(tail),
            aspect_gen,
            total,
            next_n,
            pending_delete: Vec::new(),
        })
    }

    pub(crate) fn view(&self) -> AspectView {
        let live = self.sorted.len() as u64 + self.tail.keys().filter(|h| !self.in_sorted(**h)).count() as u64;
        AspectView {
            files: self.files.clone(),
            sorted: self.sorted.clone(),
            tail: self.tail.clone(),
            aspect_gen: self.aspect_gen,
            live,
        }
    }

    fn in_sorted(&self, h: u64) -> bool {
        self.sorted.binary_search_by(|(k, _)| k.cmp(&h)).is_ok()
    }

    pub(crate) fn aspect_gen(&self) -> u64 {
        self.aspect_gen
    }

    /// Appends a batch. Returns `Some(entry)` when the MANIFEST must be committed (a new segment or a compaction).
    pub(crate) fn put(&mut self, batch: &[InfoSummary]) -> Result<Option<AspectEntry>, StoreError> {
        let mut changed = false;
        if self.files.is_empty() || self.lens.last().is_some_and(|&l| l > SEG_ROLL) {
            let name = format!("ai-{:06}.seg", self.next_n);
            self.next_n += 1;
            let path = self.dir.join(&name);
            let f = OpenOptions::new().read(true).append(true).create(true).open(&path).map_err(|e| io_at(&path, e))?;
            sync_dir(&self.dir)?;
            self.files.push(Arc::new(f));
            self.lens.push(0);
            self.entry.segments.push(name);
            changed = true;
        }
        let si = self.files.len() - 1;
        let mut off = self.lens.last().copied().unwrap_or(0);
        let mut buf = Vec::new();
        let mut new: Vec<(u64, u64)> = Vec::with_capacity(batch.len());
        for s in batch {
            let mut p = vec![0u8];
            serde_json::to_writer(&mut p, s).map_err(|e| StoreError::Io(e.to_string()))?;
            let fr = frame(&p);
            new.push((label_hash(&s.label), loc(si, off) | exec_flag(s)));
            off += fr.len() as u64;
            buf.extend_from_slice(&fr);
        }
        let next_gen = self.aspect_gen + 1;
        let mut m = W::new();
        m.u8(1);
        m.var(next_gen);
        let fr = frame(&m.0);
        off += fr.len() as u64;
        buf.extend_from_slice(&fr);
        {
            let f = self.files.get(si).ok_or_else(|| StoreError::Io("no aspect segment".into()))?;
            let mut w: &File = f;
            fail("aspect.append")?;
            let written = w.write_all(&buf).and_then(|()| crate::fsutil::fdatasync(f)).map_err(|e| io_at(&self.dir, e));
            if let Err(e) = written {
                // Offsets are computed from `lens`: a partial batch left in the file would shift every later record.
                let _ = f.set_len(self.lens.last().copied().unwrap_or(0));
                let _ = crate::fsutil::fdatasync(f);
                return Err(e);
            }
        }
        if let Some(l) = self.lens.last_mut() {
            *l = off;
        }
        self.aspect_gen = next_gen;
        self.total += new.len() as u64;
        let tail = Arc::make_mut(&mut self.tail);
        tail.extend(new);
        if self.tail.len() > CHECKPOINT {
            self.checkpoint()?;
            changed = true;
        }
        let live = self.view().live;
        if self.total >= MIN_COMPACT && live * 2 < self.total {
            self.compact()?;
            changed = true;
        }
        Ok(changed.then(|| self.entry.clone()))
    }

    fn merged(&self) -> Vec<(u64, u64)> {
        let mut map: HashMap<u64, u64> = self.sorted.iter().copied().collect();
        map.extend(self.tail.iter().map(|(&h, &l)| (h, l)));
        let mut v: Vec<(u64, u64)> = map.into_iter().collect();
        v.sort_unstable();
        v
    }

    fn write_idx(&mut self, sorted: &[(u64, u64)], covered: &[u64]) -> Result<(), StoreError> {
        let name = format!("aspect-{:06}.idx", self.next_n);
        self.next_n += 1;
        let mut w = W::new();
        w.u64(sorted.len() as u64);
        for &(h, l) in sorted {
            w.u64(h);
            w.u64(l);
        }
        w.u32(u32::try_from(covered.len()).unwrap_or(0));
        for &c in covered {
            w.u64(c);
        }
        w.u64(self.total);
        write_atomic(&self.dir, &name, &w.0, "aspect.idx")?;
        let old = std::mem::replace(&mut self.entry.idx, name);
        if !old.is_empty() {
            // The MANIFEST still names the old index until the caller commits; keep it until then.
            self.pending_delete.push(old);
        }
        Ok(())
    }

    fn checkpoint(&mut self) -> Result<(), StoreError> {
        let merged = self.merged();
        let lens = self.lens.clone();
        self.write_idx(&merged, &lens)?;
        self.sorted = Arc::new(merged);
        self.tail = Arc::new(HashMap::new());
        self.entry.aspect_gen = self.aspect_gen;
        Ok(())
    }

    /// Rewrites the live records into a fresh segment (S-17).
    fn compact(&mut self) -> Result<(), StoreError> {
        let merged = self.merged();
        let name = format!("ai-{:06}.seg", self.next_n);
        self.next_n += 1;
        let path = self.dir.join(&name);
        let mut out: Vec<(u64, u64)> = Vec::with_capacity(merged.len());
        // Streamed to the new segment: the live records are never held together (T2 peak, §17.3).
        let mut w = std::io::BufWriter::with_capacity(1 << 20, File::create(&path).map_err(|e| io_at(&path, e))?);
        let mut len = 0u64;
        let mut p = Vec::new();
        for &(h, l) in &merged {
            if let Some(s) = read_summary(&self.files, l)? {
                p.clear();
                p.push(0u8);
                serde_json::to_writer(&mut p, &s).map_err(|e| StoreError::Io(e.to_string()))?;
                out.push((h, loc(0, len) | exec_flag(&s)));
                let fr = frame(&p);
                w.write_all(&fr).map_err(|e| io_at(&path, e))?;
                len += fr.len() as u64;
            }
        }
        drop(merged);
        let mut m = W::new();
        m.u8(1);
        m.var(self.aspect_gen);
        let fr = frame(&m.0);
        w.write_all(&fr).map_err(|e| io_at(&path, e))?;
        len += fr.len() as u64;
        {
            let f = w.into_inner().map_err(|e| io_at(&path, e.into_error()))?;
            crate::fsutil::fsync(&f).map_err(|e| io_at(&path, e))?;
        }
        fail("aspect.compact")?;
        let f = OpenOptions::new().read(true).append(true).open(&path).map_err(|e| io_at(&path, e))?;
        let old_segs = std::mem::replace(&mut self.entry.segments, vec![name]);
        self.pending_delete.extend(old_segs);
        self.files = vec![Arc::new(f)];
        self.lens = vec![len];
        self.total = out.len() as u64;
        out.sort_unstable();
        self.write_idx(&out, &[len])?;
        self.sorted = Arc::new(out);
        self.tail = Arc::new(HashMap::new());
        self.entry.aspect_gen = self.aspect_gen;
        Ok(())
    }

    /// Deletes files the committed MANIFEST no longer names.
    pub(crate) fn after_commit(&mut self) {
        for n in std::mem::take(&mut self.pending_delete) {
            let _ = remove_file(&self.dir.join(n));
        }
    }
}
