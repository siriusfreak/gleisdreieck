//! The writer side (§5.6.4, §5.6.5): open (cleanup + overlay replay), base commits with the overlay rewrite of the
//! S-5 commit rule, overlay appends, `Patch` diffs (S-6), compaction, aspect batches, MANIFEST metadata.
//!
//! Mutation points: the MANIFEST rename (atomic; a rewritten overlay goes to `overlay.log.<n>` first and is named by
//! the new MANIFEST) and checksummed overlay appends. Everything else is unreferenced until a MANIFEST names it, and
//! `open` deletes what no MANIFEST names.

use crate::aspect::AspectStore;
use crate::base::Base;
use crate::build::Builder;
use crate::cache::BlockCache;
use crate::codec::{LogEntry, LogOp, PkgMeta, R, W, frame, get_entry, put_entry, target_hash, unframe};
use crate::fsutil::{fail, io_at, read_all, remove_dir, remove_file, sync_dir};
use crate::manifest::{Manifest, RepoEntry};
use crate::overlay::Overlay;
use crate::snapshot::{Bases, Snapshot};
use crate::{
    BaseBuilder, BaseMeta, BuildResume, CancelToken, DeltaEntry, Generation, ManifestMeta, PackageRecord, StoreConfig,
    StoreError, TargetRecord,
};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

/// The store's writer state.
pub(crate) struct Inner {
    cfg: StoreConfig,
    dir: PathBuf,
    m: Manifest,
    cache: Arc<BlockCache>,
    bases: Bases,
    ov: Overlay,
    overlay: File,
    aspect: AspectStore,
    snap: Arc<Snapshot>,
    generation: u64,
    open_builders: Arc<AtomicUsize>,
    dir_seq: AtomicU64,
    last_compaction: Option<Instant>,
    /// Bytes of the current overlay log (replayed in full at open; compaction trigger).
    log_len: u64,
    /// Set when a MANIFEST commit failed after its rename: the disk may name files (a new overlay log, new bases)
    /// that this writer's state does not, so every later mutation would be lost or overwrite newer state. The writer
    /// refuses all mutations until the store is reopened (reads keep the last published snapshot).
    poisoned: Option<String>,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("dir", &self.dir).field("generation", &self.generation).finish_non_exhaustive()
    }
}

fn number_of(name: &str, prefix: &str) -> Option<u64> {
    name.strip_prefix(prefix)?.parse().ok()
}

/// One overlay batch: its generation and entries.
type Batch = (u64, Vec<LogEntry>);

fn encode_batch(generation: u64, entries: &[LogEntry]) -> Vec<u8> {
    let mut w = W::new();
    w.var(generation);
    w.var(entries.len() as u64);
    for e in entries {
        put_entry(&mut w, e);
    }
    frame(&w.0)
}

/// Reads the overlay log; returns the batches and the length of the valid prefix.
fn read_log(path: &Path) -> Result<(Vec<Batch>, u64), StoreError> {
    if !path.exists() {
        return Ok((Vec::new(), 0));
    }
    let bytes = read_all(path)?;
    let (frames, _) = unframe(&bytes);
    let mut out = Vec::with_capacity(frames.len());
    // Valid prefix = the frames that also decode: a frame that fails to decode is cut off at open like a torn tail,
    // so later appends are not written behind it (and lost at the next replay).
    let mut valid = 0usize;
    for p in frames {
        let mut r = R::new(p);
        let decoded = (|| -> Result<Batch, StoreError> {
            let generation = r.var()?;
            let n = r.var_usize()?;
            let mut v = Vec::with_capacity(n.min(1 << 16));
            for _ in 0..n {
                v.push(get_entry(&mut r)?);
            }
            Ok((generation, v))
        })();
        match decoded {
            Ok(b) => {
                out.push(b);
                valid += 12 + p.len();
            }
            Err(_) => return Ok((out, valid as u64)),
        }
    }
    Ok((out, valid as u64))
}

fn entry_bytes(e: &LogEntry) -> u64 {
    let mut w = W::new();
    put_entry(&mut w, e);
    w.0.len() as u64
}

impl Inner {
    pub(crate) fn open(cfg: StoreConfig) -> Result<Inner, StoreError> {
        let dir = cfg.dir.clone();
        std::fs::create_dir_all(&dir).map_err(|e| io_at(&dir, e))?;
        let m = match Manifest::load(&dir)? {
            Some(m) => m,
            None => {
                let m = Manifest::default();
                m.commit(&dir)?;
                m
            }
        };
        let committed_main = m.base.as_deref().and_then(|b| number_of(b, "base-"));
        let mut max_no = m.dir_seq;
        // Cleanup of everything no MANIFEST names.
        for e in std::fs::read_dir(&dir).map_err(|e| io_at(&dir, e))? {
            let p = e.map_err(|e| io_at(&dir, e))?.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            if name.starts_with("tmp-") || name == "MANIFEST.tmp" {
                if p.is_dir() { remove_dir(&p)? } else { remove_file(&p)? }
            } else if let Some(n) = number_of(&name, "base-") {
                max_no = max_no.max(n);
                if m.base.as_deref() != Some(name.as_str()) {
                    remove_dir(&p)?;
                }
            } else if let Some(n) = number_of(&name, "build-") {
                max_no = max_no.max(n);
                if committed_main.is_some_and(|c| n <= c) {
                    remove_dir(&p)?;
                }
            } else if name.starts_with("overlay.log") && name != m.overlay {
                if let Some(n) = number_of(&name, "overlay.log.") {
                    max_no = max_no.max(n);
                }
                remove_file(&p)?;
            }
        }
        let repos_dir = dir.join("repos");
        if repos_dir.exists() {
            for e in std::fs::read_dir(&repos_dir).map_err(|e| io_at(&repos_dir, e))? {
                let rdir = e.map_err(|e| io_at(&repos_dir, e))?.path();
                let rname = rdir.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
                let entry = m.repos.iter().find(|r| r.name == rname);
                let committed = entry.and_then(|r| number_of(&r.base, "base-"));
                for e in std::fs::read_dir(&rdir).map_err(|e| io_at(&rdir, e))? {
                    let p = e.map_err(|e| io_at(&rdir, e))?.path();
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
                    if let Some(n) = number_of(&name, "base-") {
                        max_no = max_no.max(n);
                        if entry.is_none_or(|r| r.base != name) {
                            remove_dir(&p)?;
                        }
                    } else if let Some(n) = number_of(&name, "build-") {
                        max_no = max_no.max(n);
                        if committed.is_some_and(|c| n <= c) {
                            remove_dir(&p)?;
                        }
                    } else if name.starts_with("tmp-") {
                        remove_dir(&p)?;
                    }
                }
            }
        }
        let cache = Arc::new(BlockCache::new(cfg.block_cache_bytes));
        let mut list = Vec::new();
        if let Some(b) = &m.base {
            list.push(Arc::new(Base::open(&dir.join(b), &cache)?));
        }
        for r in &m.repos {
            list.push(Arc::new(Base::open(&repos_dir.join(&r.name).join(&r.base), &cache)?));
        }
        let bases = Bases::new(list);
        // Overlay replay; a torn tail is cut off so later appends start on a frame boundary.
        let log_path = dir.join(&m.overlay);
        let (batches, valid) = read_log(&log_path)?;
        let overlay =
            OpenOptions::new().create(true).append(true).read(true).open(&log_path).map_err(|e| io_at(&log_path, e))?;
        if overlay.metadata().map_err(|e| io_at(&log_path, e))?.len() > valid {
            overlay.set_len(valid).map_err(|e| io_at(&log_path, e))?;
            crate::fsutil::fsync(&overlay).map_err(|e| io_at(&log_path, e))?;
        }
        let mut ov = Overlay::default();
        let mut generation = m.generation;
        for (g, entries) in &batches {
            for e in entries {
                ov.apply(&bases, e, *g, entry_bytes(e));
            }
            generation = generation.max(*g);
        }
        let aspect = AspectStore::open(&dir, &m.aspect)?;
        let mut s = Inner {
            snap: Arc::new(Snapshot::empty(cache.clone())),
            cfg,
            dir,
            m,
            cache,
            bases,
            ov,
            overlay,
            aspect,
            generation,
            open_builders: Arc::new(AtomicUsize::new(0)),
            dir_seq: AtomicU64::new(max_no),
            last_compaction: None,
            log_len: valid,
            poisoned: None,
        };
        s.publish();
        Ok(s)
    }

    fn publish(&mut self) {
        self.snap = Arc::new(Snapshot {
            generation: self.generation,
            bases: self.bases.clone(),
            ov: self.ov.clone(),
            aspect: self.aspect.view(),
            all_stale: self.m.all_stale,
            stale_gen: self.m.stale_gen,
            cache: self.cache.clone(),
            memo: crate::snapshot::EditorMemo::default(),
        });
    }

    pub(crate) fn snapshot(&self) -> Arc<Snapshot> {
        self.snap.clone()
    }

    /// `Err` once the writer is poisoned (see [`Inner::poisoned`]).
    fn usable(&self) -> Result<(), StoreError> {
        match &self.poisoned {
            Some(why) => Err(StoreError::Io(format!("store writer unusable until reopened: {why}"))),
            None => Ok(()),
        }
    }

    /// Commits `m` as the MANIFEST. A failure before the rename leaves the old MANIFEST (and this writer) intact;
    /// a failure after it (`MANIFEST.tmp` gone: the directory fsync failed, or the process state is behind the disk)
    /// poisons the writer.
    fn commit_manifest(&mut self, m: &Manifest) -> Result<(), StoreError> {
        let r = m.commit(&self.dir);
        if let Err(e) = &r
            && !self.dir.join("MANIFEST.tmp").exists()
        {
            self.poisoned = Some(format!("MANIFEST commit failed after its rename: {e:?}"));
        }
        r
    }

    pub(crate) fn is_poisoned(&self) -> bool {
        self.poisoned.is_some()
    }

    fn next_no(&self) -> u64 {
        self.dir_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn repo_dir(&self, repo: &str) -> PathBuf {
        if repo.is_empty() { self.dir.clone() } else { self.dir.join("repos").join(repo) }
    }

    pub(crate) fn begin_base(&self, meta: BaseMeta, resume: Option<BuildResume>) -> Result<BaseBuilder, StoreError> {
        self.usable()?;
        let parent = self.repo_dir(&meta.repo);
        std::fs::create_dir_all(&parent).map_err(|e| io_at(&parent, e))?;
        if resume.is_none() {
            // A fresh build supersedes older interrupted ones of the same repository.
            for e in std::fs::read_dir(&parent).map_err(|e| io_at(&parent, e))? {
                let p = e.map_err(|e| io_at(&parent, e))?.path();
                if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("build-")) {
                    remove_dir(&p)?;
                }
            }
        }
        let n = self.next_no();
        let b = Builder::open(&parent, n, meta, resume, self.cfg.run_buffer_bytes, &self.open_builders)?;
        if b.number >= n {
            self.dir_seq.fetch_max(b.number, Ordering::SeqCst);
        }
        Ok(BaseBuilder { b })
    }

    pub(crate) fn commit_base(&mut self, b: BaseBuilder) -> Result<Generation, StoreError> {
        self.usable()?;
        let b = b.b;
        let repo = b.repo.clone();
        let number = b.number;
        let build_dir = b.dir.clone();
        let out = build_dir.join("out");
        let header = b.write(&out, &CancelToken::new())?;
        fail("commit.segments")?;
        let parent = self.repo_dir(&repo);
        let final_dir = parent.join(format!("base-{number}"));
        remove_dir(&final_dir)?;
        std::fs::rename(&out, &final_dir).map_err(|e| io_at(&final_dir, e))?;
        sync_dir(&parent)?;
        fail("commit.rename")?;
        let base = Arc::new(Base::open(&final_dir, &self.cache)?);
        let _ = header;
        self.install(vec![base], Some(build_dir), false)
    }

    /// Installs new bases (one per repository) with the overlay rewrite of the S-5 commit rule, commits the MANIFEST
    /// and publishes. `remove` = a build directory to delete afterwards.
    fn install(
        &mut self,
        new: Vec<Arc<Base>>,
        remove: Option<PathBuf>,
        compaction: bool,
    ) -> Result<Generation, StoreError> {
        // New base list: replace the repositories' bases, main first.
        let mut list: Vec<Arc<Base>> = self.bases.list.clone();
        let mut retired: Vec<Arc<Base>> = Vec::new();
        for nb in &new {
            match list.iter().position(|b| b.repo() == nb.repo()) {
                Some(i) => {
                    if let Some(old) = list.get_mut(i) {
                        retired.push(std::mem::replace(old, nb.clone()));
                    }
                }
                None => list.push(nb.clone()),
            }
        }
        list.sort_by(|a, b| (!a.repo().is_empty(), a.repo()).cmp(&(!b.repo().is_empty(), b.repo())));
        let bases = Bases::new(list);
        // Overlay rewrite: entries of a rebuilt repository survive only when newer than their package in the new base
        // (packages absent from it: newer than the build's first query).
        let (batches, _) = read_log(&self.dir.join(&self.m.overlay))?;
        let rebuilt: HashMap<&str, &Arc<Base>> = new.iter().map(|b| (b.repo(), b)).collect();
        let mut kept: Vec<Batch> = Vec::new();
        for (g, entries) in batches {
            let survivors: Vec<LogEntry> = entries
                .into_iter()
                .filter(|e| {
                    let (repo, pkg) = e.op.key();
                    match rebuilt.get(repo) {
                        None => true,
                        Some(b) => {
                            if compaction {
                                return false;
                            }
                            let seq = b.find_pkg(pkg).map_or(b.h.min_query_seq, |p| b.row(p).query_seq);
                            e.query_seq > seq
                        }
                    }
                })
                .collect();
            if !survivors.is_empty() {
                kept.push((g, survivors));
            }
        }
        let no = self.next_no();
        let log_name = format!("overlay.log.{no}");
        let log_path = self.dir.join(&log_name);
        {
            let mut f = File::create(&log_path).map_err(|e| io_at(&log_path, e))?;
            for (g, entries) in &kept {
                f.write_all(&encode_batch(*g, entries)).map_err(|e| io_at(&log_path, e))?;
            }
            crate::fsutil::fsync(&f).map_err(|e| io_at(&log_path, e))?;
        }
        sync_dir(&self.dir)?;
        fail("commit.overlay")?;
        // MANIFEST.
        let mut m = self.m.clone();
        let generation = self.generation + 1;
        m.generation = generation;
        for nb in &new {
            let name = nb.dir.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            if nb.repo().is_empty() {
                m.base = Some(name);
                m.base_query_seq = nb.h.min_query_seq;
                if !compaction {
                    m.all_stale = false;
                }
            } else {
                let e = RepoEntry {
                    name: nb.repo().to_string(),
                    spec_hash: m.repos.iter().find(|r| r.name == nb.repo()).map_or(0, |r| r.spec_hash),
                    base: name,
                    generation,
                    base_query_seq: nb.h.min_query_seq,
                };
                match m.repos.iter_mut().find(|r| r.name == nb.repo()) {
                    Some(r) => *r = e,
                    None => m.repos.push(e),
                }
            }
        }
        let old_log = std::mem::replace(&mut m.overlay, log_name);
        let log_len = std::fs::metadata(&log_path).map_or(0, |x| x.len());
        m.overlay_len = log_len;
        m.dir_seq = self.dir_seq.load(Ordering::SeqCst);
        self.commit_manifest(&m)?;
        // Committed: switch over. Opening the new log is the last fallible step: failing there leaves the writer
        // appending to a log the MANIFEST no longer names, so it poisons the writer.
        let overlay = match OpenOptions::new().append(true).read(true).open(&log_path) {
            Ok(f) => f,
            Err(e) => {
                let e = io_at(&log_path, e);
                self.poisoned = Some(format!("new overlay log not opened after the MANIFEST commit: {e:?}"));
                return Err(e);
            }
        };
        self.m = m;
        for r in retired {
            r.retire();
        }
        let _ = remove_file(&self.dir.join(old_log));
        if let Some(d) = remove {
            let _ = remove_dir(&d);
        }
        self.overlay = overlay;
        self.log_len = log_len;
        self.bases = bases;
        let mut ov = Overlay::default();
        for (g, entries) in &kept {
            for e in entries {
                ov.apply(&self.bases, e, *g, entry_bytes(e));
            }
        }
        self.ov = ov;
        self.generation = generation;
        self.publish();
        Ok(generation)
    }

    /// `Replace` of a large package → a diff against the package as `ov` (the overlay including the earlier entries
    /// of the same batch) shows it (S-6).
    fn to_patch(&self, ov: &Overlay, p: PackageRecord) -> LogOp {
        let threshold = self.cfg.compaction.patch_threshold_targets as usize;
        if p.targets.len() <= threshold {
            return LogOp::Replace(p);
        }
        let snap = &Snapshot {
            generation: self.generation,
            bases: self.bases.clone(),
            ov: ov.clone(),
            aspect: crate::aspect::AspectView::default(),
            all_stale: false,
            stale_gen: 0,
            cache: self.cache.clone(),
            memo: crate::snapshot::EditorMemo::default(),
        };
        let Some(pid) = snap.package(&p.repo, &p.pkg) else { return LogOp::Replace(p) };
        let mut old: HashMap<String, u64> = HashMap::new();
        let ids = snap.pkg_targets(pid);
        // Base hashes in one contiguous read per base package.
        let mut base_hashes: HashMap<(usize, u32), Vec<u64>> = HashMap::new();
        for id in &ids {
            match snap.node(*id) {
                Some(crate::snapshot::Node::Base { b, bi, t }) => {
                    let pid = b.trow(t).pkg;
                    base_hashes.entry((bi, pid)).or_insert_with(|| {
                        let r = b.row(pid).targets();
                        b.rhashes(r.start, r.end).unwrap_or_default()
                    });
                    let first = b.row(pid).first_target;
                    if let Some(h) = base_hashes.get(&(bi, pid)).and_then(|v| v.get((t - first) as usize)) {
                        old.insert(b.name(t).to_string(), *h);
                    }
                }
                Some(crate::snapshot::Node::Ov { p: op, i }) => {
                    if let Some(t) = op.targets().get(i) {
                        old.insert(t.rec.name.clone(), t.hash);
                    }
                }
                _ => {}
            }
        }
        let meta = PkgMeta::of(&p);
        let mut upserts: Vec<TargetRecord> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::with_capacity(p.targets.len());
        for t in p.targets {
            seen.insert(t.name.clone());
            if old.get(&t.name) != Some(&target_hash(&t)) {
                upserts.push(t);
            }
        }
        let mut removes: Vec<String> = old.into_keys().filter(|n| !seen.contains(n)).collect();
        removes.sort();
        LogOp::Patch { repo: p.repo, pkg: p.pkg, meta: Some(meta), upserts, removes }
    }

    pub(crate) fn apply(&mut self, deltas: Vec<DeltaEntry>) -> Result<Generation, StoreError> {
        self.usable()?;
        if deltas.is_empty() {
            return Ok(self.generation);
        }
        // Entries are converted and applied in order on a copy of the overlay (a later `Replace` is diffed against
        // the earlier entries of the same batch); the copy replaces the overlay once the batch is durable.
        let generation = self.generation + 1;
        let mut ov = self.ov.clone();
        let mut entries: Vec<LogEntry> = Vec::with_capacity(deltas.len());
        for d in deltas {
            let e = LogEntry::from(d);
            let e = match e.op {
                LogOp::Replace(p) => LogEntry { query_seq: e.query_seq, op: self.to_patch(&ov, p) },
                op => LogEntry { query_seq: e.query_seq, op },
            };
            ov.apply(&self.bases, &e, generation, entry_bytes(&e));
            entries.push(e);
        }
        let bytes = encode_batch(generation, &entries);
        fail("overlay.append")?;
        let written = self
            .overlay
            .write_all(&bytes)
            .and_then(|()| crate::fsutil::fdatasync(&self.overlay))
            .map_err(|e| io_at(&self.dir, e));
        if let Err(e) = written {
            // A partial frame would end the replay at open and hide every later append: cut it off again. When that
            // fails too, later appends would land behind the partial frame (lost at replay): poison the writer.
            let cut = self.overlay.set_len(self.log_len).and_then(|()| crate::fsutil::fdatasync(&self.overlay));
            if let Err(c) = cut {
                self.poisoned = Some(format!("overlay log not cut back after a failed append: {c}"));
            }
            return Err(e);
        }
        self.log_len += bytes.len() as u64;
        fail("overlay.synced")?;
        self.ov = ov;
        self.generation = generation;
        self.publish();
        Ok(generation)
    }

    pub(crate) fn put_aspect(&mut self, batch: Vec<gd_sync::reduce::InfoSummary>) -> Result<u64, StoreError> {
        self.usable()?;
        if let Some(entry) = self.aspect.put(&batch)? {
            let mut m = self.m.clone();
            m.aspect = entry;
            self.commit_manifest(&m)?;
            self.m = m;
            self.aspect.after_commit();
        }
        self.publish();
        Ok(self.aspect.aspect_gen())
    }

    pub(crate) fn mark_all_stale(&mut self) -> Result<Generation, StoreError> {
        self.usable()?;
        let mut m = self.m.clone();
        let generation = self.generation + 1;
        m.all_stale = true;
        m.stale_gen = generation;
        m.generation = generation;
        self.commit_manifest(&m)?;
        self.m = m;
        self.generation = generation;
        self.publish();
        Ok(generation)
    }

    pub(crate) fn needs_compaction(&self) -> bool {
        if self.poisoned.is_some() || self.open_builders.load(Ordering::SeqCst) > 0 || self.ov.is_empty() {
            return false;
        }
        let p = &self.cfg.compaction;
        let (changed, pkgs, bytes) = self.ov.pressure();
        if bytes > p.overlay_hard_bytes {
            return true;
        }
        let base_targets: u64 = self.bases.list.iter().map(|b| u64::from(b.n())).sum();
        // The log keeps every superseded record (repeated saves of one package) and is replayed in full at open:
        // beyond the hard cap it counts as pressure too, else it grows without bound below the target thresholds.
        let soft = changed as f64 > f64::from(p.overlay_fraction) * base_targets as f64
            || pkgs > p.packages as usize
            || self.log_len > p.overlay_hard_bytes;
        soft && self.last_compaction.is_none_or(|t| t.elapsed().as_secs() >= u64::from(p.min_interval_s))
    }

    pub(crate) fn compact(&mut self, cancel: &CancelToken) -> Result<Generation, StoreError> {
        // S-5: never while a `BaseBuilder` is open; folding overlay edits into a compacted base would drop them from
        // the overlay, and the builder's later commit would then replace that base with older data.
        self.usable()?;
        if self.ov.is_empty() || self.open_builders.load(Ordering::SeqCst) > 0 {
            return Ok(self.generation);
        }
        let snap = self.snap.clone();
        let mut repos: Vec<String> = self.ov.pkgs.values().map(|p| p.repo.clone()).collect();
        repos.sort();
        repos.dedup();
        let mut new: Vec<Arc<Base>> = Vec::new();
        let mut tmp_dirs: Vec<PathBuf> = Vec::new();
        for repo in &repos {
            let number = self.next_no();
            let tmp = self.dir.join(format!("tmp-compact-{number}"));
            tmp_dirs.push(tmp.clone());
            let meta = BaseMeta { repo: repo.clone(), ..BaseMeta::default() };
            let mut b = Builder::temp(&tmp, number, meta, self.cfg.run_buffer_bytes, &self.open_builders)?;
            for (i, pid) in snap.logical_pkgs().into_iter().enumerate() {
                if i % 1024 == 0 {
                    cancel.check()?;
                }
                let Some((r, pkg)) = snap.pkg_key(pid) else { continue };
                if &r != repo {
                    continue;
                }
                let (rec, seq) = logical_record(&snap, pid, &r, &pkg)?;
                b.add(&rec, 0, 0, seq)?;
            }
            let out = tmp.join("out");
            b.write(&out, cancel)?;
            fail("compact.segments")?;
            let parent = self.repo_dir(repo);
            std::fs::create_dir_all(&parent).map_err(|e| io_at(&parent, e))?;
            let final_dir = parent.join(format!("base-{number}"));
            remove_dir(&final_dir)?;
            std::fs::rename(&out, &final_dir).map_err(|e| io_at(&final_dir, e))?;
            sync_dir(&parent)?;
            fail("compact.rename")?;
            new.push(Arc::new(Base::open(&final_dir, &self.cache)?));
        }
        let g = self.install(new, None, true)?;
        for d in tmp_dirs {
            let _ = remove_dir(&d);
        }
        self.last_compaction = Some(Instant::now());
        Ok(g)
    }

    pub(crate) fn set_meta(&mut self, f: impl FnOnce(&mut ManifestMeta)) -> Result<(), StoreError> {
        self.usable()?;
        let mut meta = self.m.meta();
        f(&mut meta);
        let mut m = self.m.clone();
        m.set_meta(meta);
        self.commit_manifest(&m)?;
        self.m = m;
        Ok(())
    }

    pub(crate) fn meta(&self) -> ManifestMeta {
        self.m.meta()
    }

    pub(crate) fn overlay_bytes(&self) -> u64 {
        self.ov.pressure().2
    }
}

/// The current record of a logical package and its `query_seq` (compaction input).
fn logical_record(
    snap: &Snapshot,
    pid: crate::PkgId,
    repo: &str,
    pkg: &str,
) -> Result<(PackageRecord, u64), StoreError> {
    let meta = snap.pkg_meta(pid).unwrap_or(PkgMeta {
        build_file: String::new(),
        build_hash: 0,
        state: crate::PkgState::Ok,
        loads: Vec::new(),
    });
    let mut targets = Vec::new();
    for t in snap.pkg_targets(pid) {
        if let Some(r) = snap.record(t)? {
            targets.push(r);
        }
    }
    let base_seq =
        snap.bases.decode_pkg(pid.0).and_then(|(bi, p)| snap.bases.get(bi).map(|b| b.row(p).query_seq)).unwrap_or(0);
    let seq = snap.ov_pkg(pid).map_or(base_seq, |p| p.query_seq.max(base_seq));
    Ok((
        PackageRecord {
            repo: repo.to_string(),
            pkg: pkg.to_string(),
            build_file: meta.build_file,
            build_hash: meta.build_hash,
            state: meta.state,
            loads: meta.loads,
            targets,
        },
        seq,
    ))
}

/// [`logical_record`] of a package id (perf tests).
#[cfg(test)]
pub(crate) fn logical_record_pub(snap: &Snapshot, pid: crate::PkgId) -> Result<(PackageRecord, u64), StoreError> {
    let (repo, pkg) = snap.pkg_key(pid).ok_or_else(|| StoreError::Corrupt("unknown package".into()))?;
    logical_record(snap, pid, &repo, &pkg)
}
