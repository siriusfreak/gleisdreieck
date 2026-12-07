//! Building a base (§5.6.3): package records → sorted, durable run files tagged `(session, shard, attempt)` →
//! k-way merge (records of attempts without `shard_done` are dropped) → node segments in one pass (target ids in
//! (package, name) order) → files and edges through two more external sorts → edges resolved by a sort-merge join
//! against the target key stream (unmatched labels become ext ids ≥ N) → CSR by counting passes.

use crate::base::{PkgRow, TargetRow};
use crate::codec::{R, W, be_u32, be_u64, get_package, get_target, put_package_head, put_target, target_hash};
use crate::extsort::ExtSorter;
use crate::fsutil::{OutFile, fail, io_at, read_all, remove_dir, remove_file, sync_dir, trace, write_atomic};
use crate::record::{build_kind, edges_of, owned_files, push_key, split_label};
use crate::{BaseMeta, BuildResume, CancelToken, FORMAT, PackageRecord, PkgState, StoreError, TargetRecord};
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
    /// Run record format ([`RUNS_FORMAT`]); a build directory of another format is not resumed.
    runs: u32,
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
    /// Records added in this session (`rid`).
    rid: u32,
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

/// Format of the package run records (`build.json` `runs`). 1: one record per package, header `session shard attempt
/// seq` (v3.0; never resumed by this build). 2: the parts below.
const RUNS_FORMAT: u32 = 2;

/// Header of a run record after the package key `pkg \0`, every field big-endian and all but `part` bit-inverted so
/// that the records of one package arrive best candidate first: `!query_seq` (u64), `!session`, `!shard`,
/// `!attempt`, `!rid` (the record's number within the session: later records win ties), `part` (u32 each). The
/// merge then takes the first valid candidate and streams it without collecting the others (§5.8 build peak).
const HEAD: usize = 28;

/// Targets per run record. A package is written as parts of at most this many targets, sorted by name with
/// duplicates removed (the last record of a name wins). Part 0 is `n_parts var` + the package with its first targets
/// (`put_package`); part `i > 0` is `count var` + targets. A 100 000-target package is never one 60 MB record, nor
/// decoded as a whole at the commit.
const PART_TARGETS: usize = 512;

/// A package's targets in name order, duplicates removed (the last record of a name wins).
fn name_order(p: &PackageRecord) -> Vec<usize> {
    let mut order: Vec<usize> = (0..p.targets.len()).collect();
    let name = |i: usize| p.targets.get(i).map_or("", |t| t.name.as_str());
    order.sort_by(|&a, &b| name(a).cmp(name(b)).then(b.cmp(&a)));
    order.dedup_by(|a, b| name(*a) == name(*b));
    order
}

/// The candidate of a run record header (every field but `part`) and its part number.
fn split_head(h: &[u8]) -> (&[u8], u32) {
    let (cand, part) = h.split_at(h.len().min(HEAD - 4));
    (cand, be_u32(part))
}

/// Tag of a files-sort record `path | tag | id`: `id` owns file `path`.
const FILE_OWNER: u8 = 0;
/// Tag of a files-sort record `path | tag | id`: rule `id` is `<pkg>/<name>` = `path` (sorts after the owners).
const RULE_PATH: u8 = 1;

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
                && old.runs == RUNS_FORMAT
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
                    rid: 0,
                    _guard: guard,
                };
                b.write_json()?;
                return Ok(b);
            }
            // Not resumable (no `build.json`: a commit consumed its runs; another repository or run format): afresh.
            if r.generation != number {
                remove_dir(&dir)?;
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
            rid: 0,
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
            rid: 0,
            _guard: OpenGuard::new(open),
        })
    }

    fn write_json(&self) -> Result<(), StoreError> {
        let j = BuildJson {
            runs: RUNS_FORMAT,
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
        let order = name_order(p);
        let parts = order.len().div_ceil(PART_TARGETS).max(1);
        let rid = self.rid;
        self.rid = self.rid.wrapping_add(1);
        self.targets += p.targets.len() as u64;
        let mut w = W(std::mem::take(&mut self.scratch));
        let mut r = Ok(());
        for part in 0..parts {
            w.0.clear();
            w.0.extend_from_slice(p.pkg.as_bytes());
            w.0.push(0);
            w.0.extend_from_slice(&(!query_seq).to_be_bytes());
            for v in [self.session, shard, attempt, rid] {
                w.0.extend_from_slice(&(!v).to_be_bytes());
            }
            w.0.extend_from_slice(&u32::try_from(part).unwrap_or(u32::MAX).to_be_bytes());
            let chunk = order.get(part * PART_TARGETS..order.len().min((part + 1) * PART_TARGETS)).unwrap_or(&[]);
            if part == 0 {
                w.var(parts as u64);
                put_package_head(&mut w, p);
            }
            w.var(chunk.len() as u64);
            for &i in chunk {
                if let Some(t) = p.targets.get(i) {
                    put_target(&mut w, t);
                }
            }
            r = self.sorter.push(&w.0);
            if r.is_err() {
                break;
            }
        }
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
        // The package runs are deleted as the merge consumes them (S-17: they are the largest thing on disk at the
        // peak). From here on the build is no longer resumable: without `build.json` a resume starts it afresh.
        if !temp {
            remove_file(&dir.join("build.json"))?;
            sync_dir(&dir)?;
        }
        let mut merge = sorter.finish(true)?;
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
        let mut key: Vec<u8> = Vec::new();
        let mut cand: Vec<u8> = Vec::new();
        loop {
            // The next package of the record stream: its first valid candidate (the highest query_seq, then the
            // latest session, shard, attempt and record), part 0 decoded; the other candidates are skipped unread.
            let mut chosen: Option<(u64, u64, PackageRecord)> = None;
            let mut have_key = false;
            while let Some(peek) = merge.peek() {
                let k = peek.split(|&b| b == 0).next().unwrap_or(&[]);
                if have_key && key.as_slice() != k {
                    break;
                }
                if !have_key {
                    key.clear();
                    key.extend_from_slice(k);
                    have_key = true;
                }
                if !merge.next_into(&mut rec)? {
                    break;
                }
                let klen = key.len() + 1;
                let h = rec.get(klen..klen + HEAD).unwrap_or(&[]);
                let at = |i: usize| h.get(i..).unwrap_or(&[]);
                let seq = !be_u64(h);
                let (sess, shard, attempt) = (!be_u32(at(8)), !be_u32(at(12)), !be_u32(at(16)));
                let (c, part) = split_head(h);
                if chosen.is_some() || part != 0 || !valid(sess, shard, attempt) {
                    continue;
                }
                let mut r = R::new(rec.get(klen + HEAD..).unwrap_or(&[]));
                let parts = r.var()?;
                let p = get_package(&mut r)?;
                cand.clear();
                cand.extend_from_slice(c);
                chosen = Some((seq, parts, p));
                break;
            }
            if !have_key && t0.peek().is_none() {
                break;
            }
            let rec_pkg: Option<String> = chosen.as_ref().map(|(_, _, p)| p.pkg.clone());
            // Hint packages of T0 that sort before the record's package come first.
            while let Some((p, _, _)) = t0.peek() {
                let before = match &rec_pkg {
                    Some(r) => p < r,
                    None => !have_key || p.as_bytes() < key.as_slice(),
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
            if let Some((seq, parts, mut p)) = chosen {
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
                let first = std::mem::take(&mut p.targets);
                w.begin_package(p, seq)?;
                for t in &first {
                    w.target(t)?;
                }
                drop(first);
                // Parts 1.. of the chosen candidate follow it directly in the stream.
                for want in 1..parts {
                    let ok = merge.next_into(&mut rec)?;
                    let klen = key.len() + 1;
                    let (c, part) = split_head(rec.get(klen..klen + HEAD).unwrap_or(&[]));
                    if !ok
                        || rec.get(..key.len()) != Some(key.as_slice())
                        || c != cand.as_slice()
                        || u64::from(part) != want
                    {
                        return Err(StoreError::Corrupt(format!(
                            "build run: part {want} of package `{}` missing",
                            String::from_utf8_lossy(&key)
                        )));
                    }
                    let mut r = R::new(rec.get(klen + HEAD..).unwrap_or(&[]));
                    for _ in 0..r.var()? {
                        w.target(&get_target(&mut r)?)?;
                    }
                }
                w.end_package()?;
            }
            // The rest of this package's records (other candidates) are not needed.
            while have_key && merge.peek().is_some_and(|pk| pk.split(|&b| b == 0).next() == Some(key.as_slice())) {
                merge.next_into(&mut rec)?;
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

/// Writes the segment files of one base (§5.6.1). Memory: the package list, the package rows, one `u32` per target
/// and the two sort buffers; target rows and names go straight to their segment files and are streamed back for the
/// edge join (§5.8 build peak).
pub(crate) struct SegWriter {
    out: PathBuf,
    repo: String,
    kinds: Interner,
    strings: Interner,
    pkgs: Vec<String>,
    rows: Vec<PkgRow>,
    /// `targets.hot`, written in target id order.
    hot: OutFile,
    n_targets: u32,
    /// `names.arena`: `name \0` per target in target id order.
    names: OutFile,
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
    /// The package being written.
    cur: Option<CurPkg>,
}

/// The package a [`SegWriter`] is writing.
struct CurPkg {
    /// Without targets.
    p: PackageRecord,
    seq: u64,
    pid: u32,
    first: u32,
    /// `<pkg>/` (`""` for the root package).
    dir: String,
    /// Name of the previous target.
    last: Option<String>,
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
            hot: OutFile::create(&out.join("targets.hot"))?,
            n_targets: 0,
            names: OutFile::create(&out.join("names.arena"))?,
            attrs: OutFile::create(&out.join("attrs.cold"))?,
            attrs_idx,
            rhash: OutFile::create(&out.join("rhash.seg"))?,
            // The two sorts share one run buffer (their runs are front-coded and cheap; R5M stays below MAX_FANIN).
            files: ExtSorter::new(tmp, "files-", run_buffer / 4, false),
            edges: ExtSorter::new(tmp, "edges-", run_buffer / 4, false),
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
            cur: None,
        })
    }

    /// Appends one package (packages arrive in path order).
    pub(crate) fn package(&mut self, mut p: PackageRecord, seq: u64) -> Result<(), StoreError> {
        // Targets by name; the last record of a duplicated name wins.
        let mut targets = std::mem::take(&mut p.targets);
        targets.reverse();
        targets.sort_by(|a, b| a.name.cmp(&b.name));
        targets.dedup_by(|a, b| a.name == b.name);
        self.begin_package(p, seq)?;
        for t in &targets {
            self.target(t)?;
        }
        self.end_package()
    }

    /// Starts a package (its `targets` are ignored): then [`Self::target`] per target in strictly increasing name
    /// order, then [`Self::end_package`]. A package's targets are streamed, never held together.
    pub(crate) fn begin_package(&mut self, p: PackageRecord, seq: u64) -> Result<(), StoreError> {
        if self.cur.is_some() {
            return Err(StoreError::Corrupt(format!("package `{}` starts inside another", p.pkg)));
        }
        if let Some(last) = self.pkgs.last()
            && last.as_str() >= p.pkg.as_str()
        {
            return Err(StoreError::Corrupt(format!("package `{}` out of order", p.pkg)));
        }
        let pid = u32::try_from(self.pkgs.len()).map_err(|_| StoreError::Io("too many packages".into()))?;
        let dir = if p.pkg.is_empty() { String::new() } else { format!("{}/", p.pkg) };
        self.cur = Some(CurPkg { p, seq, pid, first: self.n_targets, dir, last: None });
        Ok(())
    }

    /// One target of the current package.
    pub(crate) fn target(&mut self, t: &TargetRecord) -> Result<(), StoreError> {
        let Some(mut cur) = self.cur.take() else {
            return Err(StoreError::Corrupt(format!("target `{}` outside a package", t.name)));
        };
        if cur.last.as_deref().is_some_and(|l| l >= t.name.as_str()) {
            return Err(StoreError::Corrupt(format!("target `{}` of `{}` out of order", t.name, cur.p.pkg)));
        }
        let r = self.put_target(&cur, t);
        cur.last = Some(t.name.clone());
        self.cur = Some(cur);
        r
    }

    fn put_target(&mut self, cur: &CurPkg, t: &TargetRecord) -> Result<(), StoreError> {
        let (p, pid, dir) = (&cur.p, cur.pid, cur.dir.as_str());
        {
            let id = self.n_targets;
            if id >= ID_MASK {
                return Err(StoreError::Io("more than 2^29 targets in one base".into()));
            }
            let name_off = u32::try_from(self.names.len).map_err(|_| StoreError::Io("name arena > 4 GiB".into()))?;
            self.names.put(t.name.as_bytes())?;
            self.names.put(&[0])?;
            let kind = u16::try_from(self.kinds.id(&t.kind)).unwrap_or(u16::MAX);
            self.rec.clear();
            TargetRow { name_off, pkg: pid, kind, flags: t.flags.0, line: t.line }.encode(&mut self.rec);
            self.hot.put(&self.rec)?;
            self.n_targets += 1;
            // Cold attributes (varints; srcs relative to the package directory when below it).
            let mut c = W::new();
            c.var(t.tags.len() as u64);
            for g in &t.tags {
                c.var(u64::from(self.strings.id(g)));
            }
            c.var(t.srcs.len() as u64);
            for s in &t.srcs {
                match s.strip_prefix(dir) {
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
                self.rec.push(FILE_OWNER);
                self.rec.extend_from_slice(&id.to_be_bytes());
                self.files.push(&self.rec)?;
            }
            // The rule's own path (`<pkg>/<name>`): a `srcs` path equal to it names this rule, not a file (Bazel
            // labels never cross package boundaries, so equal paths are equal labels). Joined in the files pass.
            self.rec.clear();
            if !p.pkg.is_empty() {
                self.rec.extend_from_slice(p.pkg.as_bytes());
                self.rec.push(b'/');
            }
            self.rec.extend_from_slice(t.name.as_bytes());
            self.rec.push(RULE_PATH);
            self.rec.extend_from_slice(&id.to_be_bytes());
            self.files.push(&self.rec)?;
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
        Ok(())
    }

    /// Ends the current package.
    pub(crate) fn end_package(&mut self) -> Result<(), StoreError> {
        let Some(CurPkg { p, seq, first, .. }) = self.cur.take() else {
            return Err(StoreError::Corrupt("end of a package that never started".into()));
        };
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
            n_targets: self.n_targets - first,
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
            hot,
            n_targets,
            names,
            attrs,
            attrs_idx,
            rhash,
            files,
            mut edges,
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
            cur,
        } = self;
        if let Some(c) = cur {
            return Err(StoreError::Corrupt(format!("package `{}` not ended", c.p.pkg)));
        }
        attrs.finish()?;
        attrs_idx.finish()?;
        rhash.finish()?;
        hot.finish()?;
        names.finish()?;
        let n = n_targets as usize;
        // The edge sort's last buffer goes to disk now: the files pass below does not hold it as well.
        edges.spill_and_free()?;
        trace("finish: edge buffer spilled");
        let mut buf = Vec::with_capacity(PkgRow::SIZE);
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
        let mut merge = files.finish(true)?;
        let mut n_files = 0u32;
        let mut n_ids = 0u32;
        let mut prev: Vec<u8> = Vec::new();
        let mut blocks = 0u32;
        let mut bidx_body = W::new();
        own_off.u32(0)?;
        let mut r: Vec<u8> = Vec::new();
        // One path at a time: its owners, then (tag order) the rule of that path, if any. Owners of a rule's path
        // name the rule in `srcs`: v2.1 `TargetIndex::from_query` makes that an edge (`Other`), not a file.
        let mut group: Vec<u8> = Vec::new();
        let mut owners: Vec<u32> = Vec::new();
        let mut rule: Option<u32> = None;
        // Edges `(src, rule)` of rules named in `srcs`, added to the CSR in the edge join below.
        let mut src_rules: Vec<(u32, u32)> = Vec::new();
        let mut flush = |path: &[u8], owners: &mut Vec<u32>, rule: &mut Option<u32>| -> Result<(), StoreError> {
            match rule.take() {
                Some(rid) => {
                    src_rules.extend(owners.iter().filter(|&&o| o != rid).map(|&o| (o, rid)));
                }
                None if !owners.is_empty() => {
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
                    for &o in owners.iter() {
                        own_ids.u32(o)?;
                        n_ids += 1;
                    }
                    own_off.u32(n_ids)?;
                }
                None => {}
            }
            owners.clear();
            Ok(())
        };
        let mut first = true;
        while merge.next_into(&mut r)? {
            let (path, tail) = r.split_at(r.len().saturating_sub(5));
            let tag = tail.first().copied().unwrap_or(FILE_OWNER);
            let id = be_u32(tail.get(1..).unwrap_or(&[]));
            if first || path != group.as_slice() {
                if !first {
                    flush(&group, &mut owners, &mut rule)?;
                }
                first = false;
                group.clear();
                group.extend_from_slice(path);
            }
            if tag == RULE_PATH {
                rule = Some(id);
            } else if owners.last() != Some(&id) {
                owners.push(id);
            }
        }
        if !first {
            flush(&group, &mut owners, &mut rule)?;
        }
        drop(flush);
        drop(merge);
        src_rules.sort_unstable_by_key(|&(s, d)| (d, s));
        src_rules.dedup();
        let mut dep_count = dep_count;
        for &(s, _) in &src_rules {
            if let Some(c) = dep_count.get_mut(s as usize) {
                *c += 1;
            }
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
        trace("finish: edge join arrays");
        let mut merge = edges.finish(true)?;
        let mut t = 0usize;
        let mut keys = KeyCursor::open(&out.join("names.arena"), &repo, &pkgs, &rows)?;
        keys.next()?;
        let mut joined = 0u64;
        // `srcs` → rule edges (sorted by destination): written to the rdeps rows of their destination before the
        // joined edges of that row, so every row stays contiguous; their deps slots are reserved in `dep_count`.
        let other = u32::from(crate::codec::edge_kind_code(gd_index::EdgeKind::Other));
        let mut xi = 0usize;
        let mut src_rule_edges = |upto: usize,
                                  rd_t: &mut OutFile,
                                  rd_t_count: &mut [u32],
                                  deps_pos: &mut [u32],
                                  deps_edges: &mut [u32]|
         -> Result<(), StoreError> {
            while let Some(&(s, d)) = src_rules.get(xi) {
                if d as usize > upto {
                    break;
                }
                xi += 1;
                if let Some(c) = rd_t_count.get_mut(d as usize) {
                    *c += 1;
                }
                rd_t.u32((other << ID_BITS) | s)?;
                if let Some(p) = deps_pos.get_mut(s as usize) {
                    if let Some(slot) = deps_edges.get_mut(*p as usize) {
                        *slot = (other << ID_BITS) | d;
                    }
                    *p += 1;
                }
            }
            Ok(())
        };
        while merge.next_into(&mut r)? {
            let (k, tail) = r.split_at(r.len().saturating_sub(5));
            let src = be_u32(tail);
            let kind = u32::from(tail.get(4).copied().unwrap_or(4));
            while t < n && keys.key.as_slice() < k {
                t += 1;
                keys.next()?;
            }
            let dst = if t < n && keys.key.as_slice() == k {
                src_rule_edges(t, &mut rd_t, &mut rd_t_count, &mut deps_pos, &mut deps_edges)?;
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
        src_rule_edges(usize::MAX, &mut rd_t, &mut rd_t_count, &mut deps_pos, &mut deps_edges)?;
        drop(src_rule_edges);
        drop(merge);
        drop(keys);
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

/// The `(repo, package, name)` keys of the new base's targets in id order, streamed from `names.arena` (the edge join
/// walks the targets once, in order; holding the name arena and the target rows would cost ≈ 35 B per target).
struct KeyCursor<'a> {
    names: std::io::BufReader<std::fs::File>,
    path: PathBuf,
    repo: &'a str,
    pkgs: &'a [String],
    rows: &'a [PkgRow],
    /// Package of the current target.
    pi: usize,
    /// Targets read so far.
    t: u32,
    name: Vec<u8>,
    /// Key of the current target (empty past the end).
    key: Vec<u8>,
}

impl<'a> KeyCursor<'a> {
    fn open(path: &Path, repo: &'a str, pkgs: &'a [String], rows: &'a [PkgRow]) -> Result<Self, StoreError> {
        let f = std::fs::File::open(path).map_err(|e| io_at(path, e))?;
        Ok(KeyCursor {
            names: std::io::BufReader::with_capacity(1 << 18, f),
            path: path.to_path_buf(),
            repo,
            pkgs,
            rows,
            pi: 0,
            t: 0,
            name: Vec::new(),
            key: Vec::new(),
        })
    }

    /// Moves to the next target.
    fn next(&mut self) -> Result<(), StoreError> {
        use std::io::BufRead;
        self.key.clear();
        self.name.clear();
        if self.names.read_until(0, &mut self.name).map_err(|e| io_at(&self.path, e))? == 0 {
            return Ok(());
        }
        if self.name.last() == Some(&0) {
            self.name.pop();
        }
        while self.rows.get(self.pi).is_some_and(|r| r.first_target.saturating_add(r.n_targets) <= self.t) {
            self.pi += 1;
        }
        self.t += 1;
        let pkg = self.pkgs.get(self.pi).map_or("", String::as_str);
        push_key(&mut self.key, self.repo, pkg, str_or_empty(&self.name));
        Ok(())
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
