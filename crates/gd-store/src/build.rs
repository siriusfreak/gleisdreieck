//! Building a base (§5.6.3): package records → sorted, durable run files tagged `(session, shard, attempt)` →
//! k-way merge (records of attempts without `shard_done` are dropped) → node segments in one pass (target ids in
//! (package, name) order) → files and edges through two more external sorts → edges resolved by a sort-merge join
//! against the target key stream (unmatched labels become ext ids ≥ N) → CSR by counting passes.

use crate::base::{PkgRow, TargetRow};
use crate::codec::{R, W, be_u32, be_u64, get_package, put_package, target_hash};
use crate::extsort::ExtSorter;
use crate::fsutil::{OutFile, fail, io_at, read_all, remove_dir, remove_file, sync_dir, trace, write_atomic};
use crate::record::{build_kind, edges_of, owned_files, push_key, split_label};
use crate::{BaseMeta, BuildResume, CancelToken, FORMAT, PackageRecord, PkgState, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Bits of a CSR edge word used by the node id (the kind lives in the top 3 bits; S-15, E-21).
pub(crate) const ID_BITS: u32 = 29;
pub(crate) const ID_MASK: u32 = (1 << ID_BITS) - 1;
/// Entries per front-coded block.
pub(crate) const FC_BLOCK: usize = 64;
/// No package / no parent.
pub(crate) const NONE: u32 = u32::MAX;

/// `base.json`: counts of a base directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct BaseHeader {
    pub format: u32,
    pub repo: String,
    pub n_targets: u32,
    pub n_ext: u32,
    pub n_pkgs: u32,
    pub n_files: u32,
    pub n_edges: u64,
    pub n_bzl: u32,
    pub n_dirs: u32,
    /// Smallest `query_seq` of the packages (S-5 commit rule for packages absent from the base).
    pub min_query_seq: u64,
    pub hint_packages: u32,
    pub stale_packages: u32,
    pub failed_packages: u32,
}

/// `build.json` of a resumable build directory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct BuildJson {
    number: u64,
    repo: String,
    session: u32,
    /// (shard, attempt, session).
    done: Vec<(u32, u32, u32)>,
}

/// Decrements the open-builder counter when dropped (`needs_compaction` is false while a builder is open, S-5).
#[derive(Debug)]
pub(crate) struct OpenGuard(Arc<AtomicUsize>);

impl OpenGuard {
    pub(crate) fn new(c: &Arc<AtomicUsize>) -> Self {
        c.fetch_add(1, Ordering::SeqCst);
        OpenGuard(c.clone())
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The state of a [`crate::BaseBuilder`].
pub(crate) struct Builder {
    pub(crate) dir: PathBuf,
    pub(crate) number: u64,
    pub(crate) repo: String,
    pub(crate) meta: BaseMeta,
    session: u32,
    sorter: ExtSorter,
    done: BTreeMap<(u32, u32), u32>,
    targets: u64,
    run_buffer: usize,
    /// Compaction builder: every record is valid, nothing is resumable.
    temp: bool,
    scratch: Vec<u8>,
    _guard: OpenGuard,
}

impl std::fmt::Debug for Builder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Builder").field("dir", &self.dir).field("repo", &self.repo).finish_non_exhaustive()
    }
}

fn list_runs(dir: &Path) -> Result<Vec<PathBuf>, StoreError> {
    let mut runs = Vec::new();
    for e in std::fs::read_dir(dir).map_err(|e| io_at(dir, e))? {
        let p = e.map_err(|e| io_at(dir, e))?.path();
        match p.extension().and_then(|x| x.to_str()) {
            Some("run") => runs.push(p),
            Some("tmp") => remove_file(&p)?,
            _ => {}
        }
    }
    runs.sort();
    Ok(runs)
}

/// Header of a run record after the package key: session, shard, attempt (BE u32) and query_seq (BE u64).
const HEAD: usize = 20;

impl Builder {
    /// A build directory `<parent>/build-<number>` (fresh) or the resumed `build-<resume.generation>`.
    pub(crate) fn open(
        parent: &Path,
        number: u64,
        meta: BaseMeta,
        resume: Option<BuildResume>,
        run_buffer: usize,
        open: &Arc<AtomicUsize>,
    ) -> Result<Builder, StoreError> {
        let guard = OpenGuard::new(open);
        let repo = meta.repo.clone();
        if let Some(r) = resume {
            let dir = parent.join(format!("build-{}", r.generation));
            let bj = dir.join("build.json");
            if bj.exists()
                && let Ok(old) = serde_json::from_slice::<BuildJson>(&read_all(&bj)?)
                && old.repo == repo
            {
                let want: BTreeSet<(u32, u32)> = r.done.iter().copied().collect();
                let done: BTreeMap<(u32, u32), u32> = old
                    .done
                    .iter()
                    .filter(|(s, a, _)| want.contains(&(*s, *a)))
                    .map(|&(s, a, sess)| ((s, a), sess))
                    .collect();
                let session = old.session + 1;
                let mut sorter = ExtSorter::new(&dir, &format!("pkgs-s{session:04}-"), run_buffer, true);
                sorter.adopt(list_runs(&dir)?);
                let b = Builder {
                    dir,
                    number: r.generation,
                    repo,
                    meta,
                    session,
                    sorter,
                    done,
                    targets: 0,
                    run_buffer,
                    temp: false,
                    scratch: Vec::new(),
                    _guard: guard,
                };
                b.write_json()?;
                return Ok(b);
            }
        }
        let dir = parent.join(format!("build-{number}"));
        remove_dir(&dir)?;
        std::fs::create_dir_all(&dir).map_err(|e| io_at(&dir, e))?;
        let b = Builder {
            sorter: ExtSorter::new(&dir, "pkgs-s0000-", run_buffer, true),
            dir,
            number,
            repo,
            meta,
            session: 0,
            done: BTreeMap::new(),
            targets: 0,
            run_buffer,
            temp: false,
            scratch: Vec::new(),
            _guard: guard,
        };
        b.write_json()?;
        sync_dir(parent)?;
        Ok(b)
    }

    /// A non-resumable builder in `dir` (compaction).
    pub(crate) fn temp(
        dir: &Path,
        number: u64,
        meta: BaseMeta,
        run_buffer: usize,
        open: &Arc<AtomicUsize>,
    ) -> Result<Builder, StoreError> {
        remove_dir(dir)?;
        std::fs::create_dir_all(dir).map_err(|e| io_at(dir, e))?;
        Ok(Builder {
            sorter: ExtSorter::new(dir, "pkgs-", run_buffer, false),
            dir: dir.to_path_buf(),
            number,
            repo: meta.repo.clone(),
            meta,
            session: 0,
            done: BTreeMap::new(),
            targets: 0,
            run_buffer,
            temp: true,
            scratch: Vec::new(),
            _guard: OpenGuard::new(open),
        })
    }

    fn write_json(&self) -> Result<(), StoreError> {
        let j = BuildJson {
            number: self.number,
            repo: self.repo.clone(),
            session: self.session,
            done: self.done.iter().map(|(&(s, a), &sess)| (s, a, sess)).collect(),
        };
        let bytes = serde_json::to_vec(&j).map_err(|e| StoreError::Io(e.to_string()))?;
        write_atomic(&self.dir, "build.json", &bytes, "build.json")
    }

    pub(crate) fn add(
        &mut self,
        p: &PackageRecord,
        shard: u32,
        attempt: u32,
        query_seq: u64,
    ) -> Result<(), StoreError> {
        let mut rec = std::mem::take(&mut self.scratch);
        rec.clear();
        rec.extend_from_slice(p.pkg.as_bytes());
        rec.push(0);
        rec.extend_from_slice(&self.session.to_be_bytes());
        rec.extend_from_slice(&shard.to_be_bytes());
        rec.extend_from_slice(&attempt.to_be_bytes());
        rec.extend_from_slice(&query_seq.to_be_bytes());
        self.targets += p.targets.len() as u64;
        let mut w = W(rec);
        put_package(&mut w, p);
        let r = self.sorter.push(&w.0);
        self.scratch = w.0;
        r
    }

    pub(crate) fn shard_done(&mut self, shard: u32, attempt: u32) -> Result<BuildResume, StoreError> {
        self.sorter.spill()?;
        fail("build.shard_done")?;
        self.done.insert((shard, attempt), self.session);
        self.write_json()?;
        Ok(self.resume())
    }

    pub(crate) fn resume(&self) -> BuildResume {
        BuildResume { generation: self.number, done: self.done.keys().copied().collect() }
    }

    pub(crate) fn progress(&self) -> (u64, u64) {
        (self.targets, self.sorter.spilled())
    }

    /// Merges every valid record and writes the segments of the new base into `out` (re-created).
    pub(crate) fn write(self, out: &Path, cancel: &CancelToken) -> Result<BaseHeader, StoreError> {
        let Builder { dir, repo, meta, sorter, done, run_buffer, temp, .. } = self;
        let valid = |s: u32, sh: u32, a: u32| -> bool { temp || done.get(&(sh, a)) == Some(&s) };
        remove_dir(out)?;
        std::fs::create_dir_all(out).map_err(|e| io_at(out, e))?;
        trace("write: start");
        let mut merge = sorter.finish()?;
        trace("write: package runs merged");
        let mut w = SegWriter::new(out, &dir, &repo, run_buffer)?;
        // T0 hint packages and load edges, sorted for the merge-join with the record stream.
        let mut t0_pkgs: Vec<(String, String, u64)> = meta.t0.as_ref().map(|t| t.packages.clone()).unwrap_or_default();
        t0_pkgs.sort_by(|a, b| a.0.cmp(&b.0));
        t0_pkgs.dedup_by(|a, b| a.0 == b.0);
        let mut t0_loads: HashMap<String, Vec<String>> = HashMap::new();
        for (loader, loaded) in meta.t0.as_ref().map(|t| t.loads.as_slice()).unwrap_or(&[]) {
            t0_loads.entry(loader.clone()).or_default().extend(loaded.iter().cloned());
        }
        let mut t0 = t0_pkgs.into_iter().peekable();
        let mut n = 0u64;
        let mut rec: Vec<u8> = Vec::new();
        loop {
            // The next package of the record stream: the valid record with the highest query_seq (last on ties).
            let mut best: Option<(u64, PackageRecord)> = None;
            let mut key: Option<Vec<u8>> = None;
            while let Some(peek) = merge.peek() {
                let k = peek.split(|&b| b == 0).next().unwrap_or(&[]);
                match &key {
                    Some(cur) if cur.as_slice() != k => break,
                    Some(_) => {}
                    None => key = Some(k.to_vec()),
                }
                if !merge.next_into(&mut rec)? {
                    break;
                }
                let klen = key.as_ref().map_or(0, Vec::len) + 1;
                let h = rec.get(klen..klen + HEAD).unwrap_or(&[]);
                let at = |i: usize| h.get(i..).unwrap_or(&[]);
                let (sess, shard, attempt, seq) = (be_u32(h), be_u32(at(4)), be_u32(at(8)), be_u64(at(12)));
                if !valid(sess, shard, attempt) {
                    continue;
                }
                let p = get_package(&mut R::new(rec.get(klen + HEAD..).unwrap_or(&[])))?;
                if best.as_ref().is_none_or(|(s, _)| seq >= *s) {
                    best = Some((seq, p));
                }
            }
            if key.is_none() && t0.peek().is_none() {
                break;
            }
            let rec_pkg: Option<String> = best.as_ref().map(|(_, p)| p.pkg.clone());
            // Hint packages of T0 that sort before the record's package come first.
            while let Some((p, _, _)) = t0.peek() {
                let before = match &rec_pkg {
                    Some(r) => p < r,
                    None => key.as_ref().is_none_or(|k| p.as_bytes() < k.as_slice()),
                };
                if !before {
                    break;
                }
                if let Some((p, build_file, hash)) = t0.next() {
                    let loads = t0_loads.get(&format!("p:{p}")).cloned().unwrap_or_default();
                    let hint = PackageRecord {
                        repo: repo.clone(),
                        pkg: p,
                        build_file,
                        build_hash: hash,
                        state: PkgState::Hint,
                        loads,
                        targets: Vec::new(),
                    };
                    w.package(hint, 0)?;
                }
            }
            if let Some((seq, mut p)) = best {
                if t0.peek().is_some_and(|(t, _, _)| *t == p.pkg)
                    && let Some((_, build_file, hash)) = t0.next()
                {
                    if p.build_file.is_empty() {
                        p.build_file = build_file;
                    }
                    if p.build_hash == 0 {
                        p.build_hash = hash;
                    }
                }
                if let Some(extra) = t0_loads.get(&format!("p:{}", p.pkg)) {
                    for l in extra {
                        if !p.loads.contains(l) {
                            p.loads.push(l.clone());
                        }
                    }
                }
                p.repo = repo.clone();
                w.package(p, seq)?;
            }
            n += 1;
            if n.is_multiple_of(1024) {
                cancel.check()?;
            }
        }
        // `.bzl` → `.bzl` load edges of T0.
        for (loader, loaded) in &t0_loads {
            if !loader.starts_with("p:") {
                w.bzl_edges(loader, loaded);
            }
        }
        trace("write: packages done");
        let h = w.finish(cancel)?;
        trace("write: segments done");
        Ok(h)
    }
}

// ------------------------------------------------------------------------------------------------ segment writer

/// Interned strings with dense ids.
#[derive(Default)]
struct Interner {
    list: Vec<String>,
    ids: HashMap<String, u32>,
}

impl Interner {
    fn id(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.ids.get(s) {
            return i;
        }
        let i = u32::try_from(self.list.len()).unwrap_or(u32::MAX);
        self.list.push(s.to_string());
        self.ids.insert(s.to_string(), i);
        i
    }

    fn write(&self, path: &Path) -> Result<(), StoreError> {
        let mut f = OutFile::create(path)?;
        f.u32(u32::try_from(self.list.len()).unwrap_or(u32::MAX))?;
        for s in &self.list {
            f.u32(u32::try_from(s.len()).unwrap_or(u32::MAX))?;
            f.put(s.as_bytes())?;
        }
        f.finish()
    }
}

/// Writes the segment files of one base (§5.6.1).
pub(crate) struct SegWriter {
    out: PathBuf,
    repo: String,
    kinds: Interner,
    strings: Interner,
    pkgs: Vec<String>,
    rows: Vec<PkgRow>,
    trows: Vec<TargetRow>,
    names: Vec<u8>,
    attrs: OutFile,
    attrs_idx: OutFile,
    rhash: OutFile,
    files: ExtSorter,
    edges: ExtSorter,
    dep_count: Vec<u32>,
    bzl: Interner,
    /// Package loads, CSR over provisional `.bzl` ids.
    pkg_loads_off: Vec<u32>,
    pkg_loads: Vec<u32>,
    /// `.bzl` → `.bzl` loads (provisional ids).
    bzl_loads: Vec<(u32, u32)>,
    min_seq: u64,
    hint: u32,
    stale: u32,
    failed: u32,
    rec: Vec<u8>,
}

fn str_or_empty(b: &[u8]) -> &str {
    std::str::from_utf8(b).unwrap_or("")
}

impl SegWriter {
    pub(crate) fn new(out: &Path, tmp: &Path, repo: &str, run_buffer: usize) -> Result<Self, StoreError> {
        let mut attrs_idx = OutFile::create(&out.join("attrs.idx"))?;
        attrs_idx.u64(0)?;
        Ok(SegWriter {
            out: out.to_path_buf(),
            repo: repo.to_string(),
            kinds: Interner::default(),
            strings: Interner::default(),
            pkgs: Vec::new(),
            rows: Vec::new(),
            trows: Vec::new(),
            names: Vec::new(),
            attrs: OutFile::create(&out.join("attrs.cold"))?,
            attrs_idx,
            rhash: OutFile::create(&out.join("rhash.seg"))?,
            files: ExtSorter::new(tmp, "files-", run_buffer / 2, false),
            edges: ExtSorter::new(tmp, "edges-", run_buffer / 2, false),
            dep_count: Vec::new(),
            bzl: Interner::default(),
            pkg_loads_off: vec![0],
            pkg_loads: Vec::new(),
            bzl_loads: Vec::new(),
            min_seq: u64::MAX,
            hint: 0,
            stale: 0,
            failed: 0,
            rec: Vec::new(),
        })
    }

    /// Appends one package (packages arrive in path order).
    pub(crate) fn package(&mut self, mut p: PackageRecord, seq: u64) -> Result<(), StoreError> {
        if let Some(last) = self.pkgs.last()
            && last.as_str() >= p.pkg.as_str()
        {
            return Err(StoreError::Corrupt(format!("package `{}` out of order", p.pkg)));
        }
        let pid = u32::try_from(self.pkgs.len()).map_err(|_| StoreError::Io("too many packages".into()))?;
        // Targets by name; the last record of a duplicated name wins.
        let mut targets = std::mem::take(&mut p.targets);
        targets.reverse();
        targets.sort_by(|a, b| a.name.cmp(&b.name));
        targets.dedup_by(|a, b| a.name == b.name);
        let first = u32::try_from(self.trows.len()).map_err(|_| StoreError::Io("too many targets".into()))?;
        for t in &targets {
            let id = u32::try_from(self.trows.len()).unwrap_or(u32::MAX);
            if id >= ID_MASK {
                return Err(StoreError::Io("more than 2^29 targets in one base".into()));
            }
            let name_off = u32::try_from(self.names.len()).map_err(|_| StoreError::Io("name arena > 4 GiB".into()))?;
            self.names.extend_from_slice(t.name.as_bytes());
            self.names.push(0);
            let kind = u16::try_from(self.kinds.id(&t.kind)).unwrap_or(u16::MAX);
            self.trows.push(TargetRow { name_off, pkg: pid, kind, flags: t.flags.0, line: t.line });
            // Cold attributes (varints; srcs relative to the package directory when below it).
            let mut c = W::new();
            c.var(t.tags.len() as u64);
            for g in &t.tags {
                c.var(u64::from(self.strings.id(g)));
            }
            c.var(t.srcs.len() as u64);
            let dir = if p.pkg.is_empty() { String::new() } else { format!("{}/", p.pkg) };
            for s in &t.srcs {
                match s.strip_prefix(dir.as_str()) {
                    Some(rel) if !dir.is_empty() => {
                        c.var(((rel.len() as u64) << 1) | 1);
                        c.0.extend_from_slice(rel.as_bytes());
                    }
                    _ => {
                        c.var((s.len() as u64) << 1);
                        c.0.extend_from_slice(s.as_bytes());
                    }
                }
            }
            c.opt_str(t.main_class.as_deref());
            c.opt_str(t.test_class.as_deref());
            c.opt_str(t.main.as_deref());
            c.opt_str(t.importpath.as_deref());
            match &t.generator {
                Some((name, fun)) => {
                    c.u8(1);
                    c.str(name);
                    c.var(u64::from(self.strings.id(fun)));
                }
                None => c.u8(0),
            }
            self.attrs.put(&c.0)?;
            self.attrs_idx.u64(self.attrs.len)?;
            self.rhash.u64(target_hash(t))?;
            for f in owned_files(&self.repo, &p.pkg, t) {
                self.rec.clear();
                self.rec.extend_from_slice(f.as_bytes());
                self.rec.push(0);
                self.rec.extend_from_slice(&id.to_be_bytes());
                self.files.push(&self.rec)?;
            }
            let mut count = 0u32;
            for (l, k) in edges_of(t) {
                let Some((r, pk, nm)) = split_label(&l) else { continue };
                self.rec.clear();
                push_key(&mut self.rec, &r, &pk, &nm);
                self.rec.extend_from_slice(&id.to_be_bytes());
                self.rec.push(crate::codec::edge_kind_code(k));
                self.edges.push(&self.rec)?;
                count += 1;
            }
            self.dep_count.push(count);
        }
        let bk = build_kind(&p.pkg, &p.build_file);
        let build_str = if bk == 3 { self.strings.id(&p.build_file) } else { 0 };
        let start = self.pkg_loads_off.last().map_or(0, |&o| o as usize);
        for l in &p.loads {
            let b = self.bzl.id(l);
            if !self.pkg_loads.get(start..).unwrap_or(&[]).contains(&b) {
                self.pkg_loads.push(b);
            }
        }
        let n_loads =
            u32::try_from(self.pkg_loads.len()).unwrap_or(u32::MAX) - self.pkg_loads_off.last().copied().unwrap_or(0);
        self.pkg_loads_off.push(u32::try_from(self.pkg_loads.len()).unwrap_or(u32::MAX));
        match p.state {
            PkgState::Hint => self.hint += 1,
            PkgState::Stale => self.stale += 1,
            PkgState::Failed => self.failed += 1,
            PkgState::Ok => {}
        }
        if p.state != PkgState::Hint {
            self.min_seq = self.min_seq.min(seq);
        }
        self.rows.push(PkgRow {
            first_target: first,
            n_targets: u32::try_from(targets.len()).unwrap_or(u32::MAX),
            build_str,
            build_kind: bk,
            state: crate::codec::state_code(p.state),
            build_hash: p.build_hash,
            n_loads,
            query_seq: seq,
        });
        self.pkgs.push(p.pkg);
        Ok(())
    }

    fn bzl_edges(&mut self, loader: &str, loaded: &[String]) {
        let a = self.bzl.id(loader);
        for l in loaded {
            let b = self.bzl.id(l);
            if !self.bzl_loads.contains(&(a, b)) {
                self.bzl_loads.push((a, b));
            }
        }
    }

    pub(crate) fn finish(self, cancel: &CancelToken) -> Result<BaseHeader, StoreError> {
        let SegWriter {
            out,
            repo,
            kinds,
            strings,
            pkgs,
            rows,
            trows,
            names,
            attrs,
            attrs_idx,
            rhash,
            files,
            edges,
            dep_count,
            bzl,
            pkg_loads_off,
            pkg_loads,
            bzl_loads,
            min_seq,
            hint,
            stale,
            failed,
            rec: _,
        } = self;
        attrs.finish()?;
        attrs_idx.finish()?;
        rhash.finish()?;
        let n = trows.len();
        let mut f = OutFile::create(&out.join("targets.hot"))?;
        let mut buf = Vec::with_capacity(TargetRow::SIZE);
        for r in &trows {
            buf.clear();
            r.encode(&mut buf);
            f.put(&buf)?;
        }
        f.finish()?;
        let mut f = OutFile::create(&out.join("names.arena"))?;
        f.put(&names)?;
        f.finish()?;
        let mut f = OutFile::create(&out.join("pkgs.seg"))?;
        f.u32(u32::try_from(pkgs.len()).unwrap_or(u32::MAX))?;
        for p in &pkgs {
            f.u32(u32::try_from(p.len()).unwrap_or(u32::MAX))?;
            f.put(p.as_bytes())?;
        }
        for r in &rows {
            buf.clear();
            r.encode(&mut buf);
            f.put(&buf)?;
        }
        f.finish()?;
        kinds.write(&out.join("kinds.seg"))?;
        strings.write(&out.join("strings.seg"))?;
        cancel.check()?;

        // files.seg (front-coded blocks of 64) + files.bidx + files.own (CSR file → targets).
        let mut fseg = OutFile::create(&out.join("files.seg"))?;
        let mut bidx = OutFile::create(&out.join("files.bidx"))?;
        let mut own_off = OutFile::create(&out.join("files.own"))?;
        let mut own_ids = OutFile::create(&out.join("files.ids"))?;
        let mut merge = files.finish()?;
        let mut n_files = 0u32;
        let mut n_ids = 0u32;
        let mut prev: Vec<u8> = Vec::new();
        let mut blocks = 0u32;
        let mut bidx_body = W::new();
        own_off.u32(0)?;
        let mut r: Vec<u8> = Vec::new();
        while merge.next_into(&mut r)? {
            let (path, id) = r.split_at(r.len().saturating_sub(5));
            let id = be_u32(id.get(1..).unwrap_or(&[]));
            if n_files == 0 || path != prev.as_slice() {
                if n_files > 0 {
                    own_off.u32(n_ids)?;
                }
                let mut e = W::new();
                if (n_files as usize).is_multiple_of(FC_BLOCK) {
                    bidx_body.u64(fseg.len);
                    bidx_body.bytes(path);
                    blocks += 1;
                    e.var(0);
                    e.bytes(path);
                } else {
                    let shared = prev.iter().zip(path).take_while(|(a, b)| a == b).count();
                    e.var(shared as u64);
                    e.bytes(path.get(shared..).unwrap_or(&[]));
                }
                fseg.put(&e.0)?;
                prev.clear();
                prev.extend_from_slice(path);
                n_files += 1;
            }
            own_ids.u32(id)?;
            n_ids += 1;
        }
        if n_files > 0 {
            own_off.u32(n_ids)?;
        }
        bidx.u32(blocks)?;
        bidx.put(&bidx_body.0)?;
        fseg.finish()?;
        bidx.finish()?;
        own_off.finish()?;
        own_ids.finish()?;
        cancel.check()?;

        trace("finish: files written");
        // Edge join: edge records sorted by destination key, merged against the target key stream.
        let mut deps_pos: Vec<u32> = Vec::with_capacity(n + 1);
        let mut acc = 0u64;
        for &c in &dep_count {
            deps_pos.push(u32::try_from(acc).map_err(|_| StoreError::Io("more than 2^32 edges".into()))?);
            acc += u64::from(c);
        }
        let n_edges = acc;
        deps_pos.push(u32::try_from(acc).map_err(|_| StoreError::Io("more than 2^32 edges".into()))?);
        let deps_off = deps_pos.clone();
        let mut deps_edges = vec![0u32; usize::try_from(n_edges).unwrap_or(0)];
        let mut rd_t_count = vec![0u32; n];
        let mut rd_e_count: Vec<u32> = Vec::new();
        let mut rd_t = OutFile::create(&out.join("rdeps.edges"))?;
        let mut rd_e = OutFile::create(&out.join("rdeps.ext.tmp"))?;
        let mut ext = OutFile::create(&out.join("ext.seg.body"))?;
        let mut n_ext = 0u32;
        let mut last_ext: Vec<u8> = Vec::new();
        let mut merge = edges.finish()?;
        let mut t = 0usize;
        let mut tkey = Vec::new();
        let key_of = |t: usize, out: &mut Vec<u8>| {
            out.clear();
            let Some(row) = trows.get(t) else { return };
            let pkg = pkgs.get(row.pkg as usize).map_or("", String::as_str);
            let name = names.get(row.name_off as usize..).unwrap_or(&[]);
            let name = name.split(|&b| b == 0).next().unwrap_or(&[]);
            push_key(out, &repo, pkg, str_or_empty(name));
        };
        key_of(0, &mut tkey);
        let mut joined = 0u64;
        while merge.next_into(&mut r)? {
            let (k, tail) = r.split_at(r.len().saturating_sub(5));
            let src = be_u32(tail);
            let kind = u32::from(tail.get(4).copied().unwrap_or(4));
            while t < n && tkey.as_slice() < k {
                t += 1;
                key_of(t, &mut tkey);
            }
            let dst = if t < n && tkey.as_slice() == k {
                if let Some(c) = rd_t_count.get_mut(t) {
                    *c += 1;
                }
                rd_t.u32((kind << ID_BITS) | src)?;
                u32::try_from(t).unwrap_or(0)
            } else {
                if n_ext == 0 || last_ext.as_slice() != k {
                    ext.u32(u32::try_from(k.len()).unwrap_or(0))?;
                    ext.put(k)?;
                    last_ext.clear();
                    last_ext.extend_from_slice(k);
                    n_ext += 1;
                    rd_e_count.push(0);
                }
                if let Some(c) = rd_e_count.last_mut() {
                    *c += 1;
                }
                rd_e.u32((kind << ID_BITS) | src)?;
                u32::try_from(n).unwrap_or(0) + n_ext - 1
            };
            if dst > ID_MASK {
                return Err(StoreError::Io("more than 2^29 nodes in one base".into()));
            }
            if let Some(p) = deps_pos.get_mut(src as usize) {
                if let Some(slot) = deps_edges.get_mut(*p as usize) {
                    *slot = (kind << ID_BITS) | dst;
                }
                *p += 1;
            }
            joined += 1;
            if joined.is_multiple_of(1 << 20) {
                cancel.check()?;
            }
        }
        trace("finish: edges joined");
        ext.finish()?;
        rd_e.finish()?;
        // rdeps.edges = target rows ++ ext rows.
        rd_t.append_file(&out.join("rdeps.ext.tmp"))?;
        rd_t.finish()?;
        remove_file(&out.join("rdeps.ext.tmp"))?;
        let mut f = OutFile::create(&out.join("rdeps.off"))?;
        let mut acc = 0u32;
        f.u32(0)?;
        for c in rd_t_count.iter().chain(rd_e_count.iter()) {
            acc += c;
            f.u32(acc)?;
        }
        f.finish()?;
        let mut f = OutFile::create(&out.join("deps.off"))?;
        for o in &deps_off {
            f.u32(*o)?;
        }
        f.finish()?;
        let mut f = OutFile::create(&out.join("deps.edges"))?;
        let mut chunk = Vec::with_capacity(1 << 16);
        for e in &deps_edges {
            chunk.extend_from_slice(&e.to_le_bytes());
            if chunk.len() >= 1 << 16 {
                f.put(&chunk)?;
                chunk.clear();
            }
        }
        f.put(&chunk)?;
        f.finish()?;
        drop(deps_edges);
        let mut f = OutFile::create(&out.join("ext.seg"))?;
        f.u32(n_ext)?;
        f.append_file(&out.join("ext.seg.body"))?;
        f.finish()?;
        remove_file(&out.join("ext.seg.body"))?;
        cancel.check()?;

        // Load graph: `.bzl` labels sorted; loads.csr rows = packages then `.bzl` loaders; rloads.csr = reverse.
        let np = pkgs.len();
        let mut order: Vec<u32> = (0..u32::try_from(bzl.list.len()).unwrap_or(0)).collect();
        order.sort_by(|&a, &b| bzl.list.get(a as usize).cmp(&bzl.list.get(b as usize)));
        let mut remap = vec![0u32; order.len()];
        for (new, &old) in order.iter().enumerate() {
            if let Some(r) = remap.get_mut(old as usize) {
                *r = u32::try_from(new).unwrap_or(0);
            }
        }
        let nb = order.len();
        let mut f = OutFile::create(&out.join("bzl.seg"))?;
        f.u32(u32::try_from(nb).unwrap_or(0))?;
        for &o in &order {
            let s = bzl.list.get(o as usize).map_or("", String::as_str);
            f.u32(u32::try_from(s.len()).unwrap_or(0))?;
            f.put(s.as_bytes())?;
        }
        f.finish()?;
        let mut rows_out: Vec<Vec<u32>> = vec![Vec::new(); np + nb];
        for (p, w) in pkg_loads_off.windows(2).enumerate() {
            let (a, b) = (w.first().copied().unwrap_or(0) as usize, w.get(1).copied().unwrap_or(0) as usize);
            if let Some(row) = rows_out.get_mut(p) {
                row.extend(
                    pkg_loads.get(a..b).unwrap_or(&[]).iter().map(|&x| remap.get(x as usize).copied().unwrap_or(0)),
                );
                row.sort_unstable();
                row.dedup();
            }
        }
        for &(a, b) in &bzl_loads {
            let (a, b) = (remap.get(a as usize).copied().unwrap_or(0), remap.get(b as usize).copied().unwrap_or(0));
            if let Some(row) = rows_out.get_mut(np + a as usize) {
                row.push(b);
            }
        }
        let mut rev: Vec<Vec<u32>> = vec![Vec::new(); nb];
        for (loader, row) in rows_out.iter_mut().enumerate() {
            row.sort_unstable();
            row.dedup();
            for &b in row.iter() {
                if let Some(r) = rev.get_mut(b as usize) {
                    r.push(u32::try_from(loader).unwrap_or(0));
                }
            }
        }
        write_csr(&out.join("loads.csr"), &rows_out)?;
        write_csr(&out.join("rloads.csr"), &rev)?;

        // dirs.seg: packages and their ancestors (the root package itself is not a directory entry).
        let mut dirs: BTreeMap<&str, u32> = BTreeMap::new();
        for (i, p) in pkgs.iter().enumerate() {
            let pid = u32::try_from(i).unwrap_or(NONE);
            if !p.is_empty() {
                dirs.insert(p.as_str(), pid);
            }
            let mut d = p.as_str();
            while let Some((parent, _)) = d.rsplit_once('/') {
                dirs.entry(parent).or_insert(NONE);
                d = parent;
            }
        }
        let dir_list: Vec<(&str, u32)> = dirs.into_iter().collect();
        let mut f = OutFile::create(&out.join("dirs.seg"))?;
        f.u32(u32::try_from(dir_list.len()).unwrap_or(0))?;
        for (d, pid) in &dir_list {
            let parent = match d.rsplit_once('/') {
                Some((p, _)) => {
                    dir_list.binary_search_by(|(x, _)| (*x).cmp(p)).map_or(NONE, |i| u32::try_from(i).unwrap_or(NONE))
                }
                None => NONE,
            };
            f.u32(u32::try_from(d.len()).unwrap_or(0))?;
            f.put(d.as_bytes())?;
            f.u32(*pid)?;
            f.u32(parent)?;
        }
        f.finish()?;

        let header = BaseHeader {
            format: FORMAT,
            repo: repo.clone(),
            n_targets: u32::try_from(n).unwrap_or(u32::MAX),
            n_ext,
            n_pkgs: u32::try_from(np).unwrap_or(u32::MAX),
            n_files,
            n_edges,
            n_bzl: u32::try_from(nb).unwrap_or(0),
            n_dirs: u32::try_from(dir_list.len()).unwrap_or(0),
            min_query_seq: if min_seq == u64::MAX { 0 } else { min_seq },
            hint_packages: hint,
            stale_packages: stale,
            failed_packages: failed,
        };
        let bytes = serde_json::to_vec_pretty(&header).map_err(|e| StoreError::Io(e.to_string()))?;
        write_atomic(&out, "base.json", &bytes, "base.json")?;
        sync_dir(&out)?;
        Ok(header)
    }
}

/// `[u32 rows] [u32 offsets × (rows + 1)] [u32 edges]`.
fn write_csr(path: &Path, rows: &[Vec<u32>]) -> Result<(), StoreError> {
    let mut f = OutFile::create(path)?;
    f.u32(u32::try_from(rows.len()).unwrap_or(0))?;
    let mut acc = 0u32;
    f.u32(0)?;
    for r in rows {
        acc += u32::try_from(r.len()).unwrap_or(0);
        f.u32(acc)?;
    }
    for r in rows {
        for &x in r {
            f.u32(x)?;
        }
    }
    f.finish()
}
