//! A committed, immutable base directory (§5.6.1, §5.6.2): resident arrays (`targets.hot`, `names.arena`, package
//! rows, CSR offsets, block indexes, strings, directories, load graph) and paged files read through the block cache
//! (`attrs.cold`, CSR edges, `files.seg` blocks, `files.own`).

use crate::build::{BaseHeader, ID_BITS, ID_MASK, NONE};
use crate::cache::{BlockCache, PagedFile};
use crate::codec::{R, edge_kind_of, le_u32, le_u64, state_of};
use crate::fsutil::{io_at, read_all, remove_dir};
use crate::record::{build_file_of, display, key_display, parse_key, push_key};
use crate::{FORMAT, PkgState, StoreError, TargetRecord};
use gd_index::{EdgeKind, TargetFlags};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// One target row (16 B, `targets.hot`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TargetRow {
    pub name_off: u32,
    pub pkg: u32,
    pub kind: u16,
    pub flags: u16,
    pub line: u32,
}

impl TargetRow {
    pub(crate) const SIZE: usize = 16;

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.name_off.to_le_bytes());
        out.extend_from_slice(&self.pkg.to_le_bytes());
        out.extend_from_slice(&self.kind.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.line.to_le_bytes());
    }

    pub(crate) fn decode(b: &[u8]) -> Self {
        let at = |i: usize| b.get(i..).unwrap_or(&[]);
        let u16_at =
            |i: usize| u16::from_le_bytes([b.get(i).copied().unwrap_or(0), b.get(i + 1).copied().unwrap_or(0)]);
        TargetRow { name_off: le_u32(b), pkg: le_u32(at(4)), kind: u16_at(8), flags: u16_at(10), line: le_u32(at(12)) }
    }
}

/// One package row (40 B, `pkgs.seg`). `build_str` (the spec's `name_block` slot) is the string id of an explicit BUILD
/// path (`build_kind` 3); `n_loads` occupies `loads_off`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PkgRow {
    pub first_target: u32,
    pub n_targets: u32,
    pub build_str: u32,
    pub build_kind: u8,
    pub state: u8,
    pub build_hash: u64,
    pub n_loads: u32,
    pub query_seq: u64,
}

impl PkgRow {
    pub(crate) const SIZE: usize = 40;

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.first_target.to_le_bytes());
        out.extend_from_slice(&self.n_targets.to_le_bytes());
        out.extend_from_slice(&self.build_str.to_le_bytes());
        out.push(self.build_kind);
        out.push(self.state);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&self.build_hash.to_le_bytes());
        out.extend_from_slice(&self.n_loads.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&self.query_seq.to_le_bytes());
    }

    pub(crate) fn decode(b: &[u8]) -> Self {
        let at = |i: usize| b.get(i..).unwrap_or(&[]);
        PkgRow {
            first_target: le_u32(b),
            n_targets: le_u32(at(4)),
            build_str: le_u32(at(8)),
            build_kind: b.get(12).copied().unwrap_or(0),
            state: b.get(13).copied().unwrap_or(0),
            build_hash: le_u64(at(16)),
            n_loads: le_u32(at(24)),
            query_seq: le_u64(at(32)),
        }
    }

    pub(crate) fn state(&self) -> PkgState {
        state_of(self.state)
    }

    pub(crate) fn targets(&self) -> std::ops::Range<u32> {
        self.first_target..self.first_target + self.n_targets
    }
}

/// A resident CSR (`[rows] [offsets] [edges]`).
#[derive(Debug, Default)]
pub(crate) struct Csr {
    off: Vec<u32>,
    edges: Vec<u32>,
}

impl Csr {
    fn load(path: &Path) -> Result<Csr, StoreError> {
        let b = read_all(path)?;
        let mut r = R::new(&b);
        let n = r.u32()? as usize;
        let mut off = Vec::with_capacity(n + 1);
        for _ in 0..=n {
            off.push(r.u32()?);
        }
        let m = off.last().copied().unwrap_or(0) as usize;
        let mut edges = Vec::with_capacity(m);
        for _ in 0..m {
            edges.push(r.u32()?);
        }
        Ok(Csr { off, edges })
    }

    pub(crate) fn row(&self, i: usize) -> &[u32] {
        let (a, b) = (self.off.get(i).copied().unwrap_or(0), self.off.get(i + 1).copied().unwrap_or(0));
        self.edges.get(a as usize..b as usize).unwrap_or(&[])
    }
}

/// One directory (`dirs.seg`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Dir {
    pub path: (u32, u32),
    pub pkg: u32,
    pub parent: u32,
}

/// Per-directory subtree counts (packages, targets, tests, binaries) for the tree view.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Counts {
    pub pkgs: u32,
    pub hints: u32,
    pub targets: u32,
    pub tests: u32,
    pub execs: u32,
}

/// Decoded cold attributes of one target.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Cold {
    pub tags: Vec<String>,
    pub srcs: Vec<String>,
    pub main_class: Option<String>,
    pub test_class: Option<String>,
    pub main: Option<String>,
    pub importpath: Option<String>,
    pub generator: Option<(String, String)>,
}

/// One committed base.
pub(crate) struct Base {
    pub dir: PathBuf,
    pub h: BaseHeader,
    kinds: Vec<String>,
    kind_ids: HashMap<String, u16>,
    strings: Vec<String>,
    pkg_arena: Vec<u8>,
    pkg_off: Vec<u32>,
    pub rows: Vec<PkgRow>,
    pub trows: Vec<TargetRow>,
    names: Vec<u8>,
    attrs_idx: PagedFile,
    attrs: PagedFile,
    rhash: PagedFile,
    files_bidx: Vec<(u64, Vec<u8>)>,
    files_seg: PagedFile,
    files_own: PagedFile,
    files_ids: PagedFile,
    deps_off: Vec<u32>,
    deps: PagedFile,
    rdeps_off: Vec<u32>,
    rdeps: PagedFile,
    ext_arena: Vec<u8>,
    ext_off: Vec<u32>,
    /// Distinct repositories of the ext keys (sorted; may include `""`): lets a cross-base lookup skip a base without
    /// building and searching a key (the editor path's executables walk visits every base per node, G3-3).
    ext_repo_set: Vec<String>,
    bzl: Vec<String>,
    loads: Csr,
    rloads: Csr,
    dir_arena: Vec<u8>,
    pub dirs: Vec<Dir>,
    dir_children: Csr,
    pub dir_counts: Vec<Counts>,
    label_order: std::sync::OnceLock<Vec<u32>>,
    min_len_order: std::sync::OnceLock<Vec<u32>>,
    /// Names per case-folded first two bytes (`[b0 * 256 + b1]`; a 1-byte name counts under `b1 = 0`): exact
    /// prefix-hit counts of 1–2-byte queries (S-19 short-query mode).
    pub first2: Vec<u32>,
    /// ASCII-lowercased copy of the name arena (`None` when it has no uppercase byte): substring search with
    /// `memmem` (frequent query bytes make `memchr2` anchors slow).
    lower: Option<Vec<u8>>,
    /// Shortest target name per package (search pruning bound).
    pub min_name_len: Vec<u16>,
    retired: AtomicBool,
}

impl std::fmt::Debug for Base {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Base").field("dir", &self.dir).field("h", &self.h).finish_non_exhaustive()
    }
}

impl Drop for Base {
    fn drop(&mut self) {
        if self.retired.load(Ordering::SeqCst) {
            let _ = remove_dir(&self.dir);
        }
    }
}

fn load_strings(path: &Path) -> Result<Vec<String>, StoreError> {
    let b = read_all(path)?;
    let mut r = R::new(&b);
    let n = r.u32()? as usize;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        let len = r.u32()? as usize;
        let s = r.take(len)?;
        v.push(String::from_utf8_lossy(s).into_owned());
    }
    Ok(v)
}

/// `targets.hot` decoded in chunks (the file is not held next to its rows while a commit opens the new base).
fn load_target_rows(path: &Path, n: usize) -> Result<Vec<TargetRow>, StoreError> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| io_at(path, e))?;
    let mut rows = Vec::with_capacity(n);
    let mut buf = vec![0u8; TargetRow::SIZE * 4096];
    let mut have = 0usize;
    loop {
        let got = f.read(buf.get_mut(have..).unwrap_or(&mut [])).map_err(|e| io_at(path, e))?;
        have += got;
        let whole = have - have % TargetRow::SIZE;
        rows.extend(
            buf.get(..whole).unwrap_or(&[]).as_chunks::<{ TargetRow::SIZE }>().0.iter().map(|c| TargetRow::decode(c)),
        );
        buf.copy_within(whole..have, 0);
        have -= whole;
        if got == 0 {
            break;
        }
    }
    if have != 0 {
        return Err(StoreError::Corrupt(format!("{}: size", path.display())));
    }
    Ok(rows)
}

fn load_u32s(path: &Path) -> Result<Vec<u32>, StoreError> {
    Ok(read_all(path)?.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect())
}

fn str_of(b: &[u8]) -> &str {
    std::str::from_utf8(b).unwrap_or("")
}

impl Base {
    pub(crate) fn open(dir: &Path, cache: &Arc<BlockCache>) -> Result<Base, StoreError> {
        let h: BaseHeader = serde_json::from_slice(&read_all(&dir.join("base.json"))?)
            .map_err(|e| StoreError::Corrupt(format!("{}: base.json: {e}", dir.display())))?;
        if h.format != FORMAT {
            return Err(StoreError::Format { found: h.format, expected: FORMAT });
        }
        let kinds = load_strings(&dir.join("kinds.seg"))?;
        let kind_ids =
            kinds.iter().enumerate().map(|(i, k)| (k.clone(), u16::try_from(i).unwrap_or(u16::MAX))).collect();
        let strings = load_strings(&dir.join("strings.seg"))?;
        // Packages: paths + rows.
        let b = read_all(&dir.join("pkgs.seg"))?;
        let mut r = R::new(&b);
        let np = r.u32()? as usize;
        let mut pkg_arena = Vec::new();
        let mut pkg_off = Vec::with_capacity(np + 1);
        pkg_off.push(0);
        for _ in 0..np {
            let len = r.u32()? as usize;
            pkg_arena.extend_from_slice(r.take(len)?);
            pkg_off.push(u32::try_from(pkg_arena.len()).unwrap_or(u32::MAX));
        }
        let mut rows = Vec::with_capacity(np);
        for _ in 0..np {
            rows.push(PkgRow::decode(r.take(PkgRow::SIZE)?));
        }
        let trows = load_target_rows(&dir.join("targets.hot"), h.n_targets as usize)?;
        if trows.len() != h.n_targets as usize {
            return Err(StoreError::Corrupt(format!("{}: targets.hot size", dir.display())));
        }
        let names = read_all(&dir.join("names.arena"))?;
        let mut min_name_len = vec![u16::MAX; np];
        for (i, t) in trows.iter().enumerate() {
            let end = trows.get(i + 1).map_or(names.len(), |n| n.name_off as usize);
            let len = u16::try_from(end.saturating_sub(t.name_off as usize + 1)).unwrap_or(u16::MAX);
            if let Some(m) = min_name_len.get_mut(t.pkg as usize) {
                *m = (*m).min(len);
            }
        }
        let lower = names.iter().any(u8::is_ascii_uppercase).then(|| names.to_ascii_lowercase());
        let mut first2 = vec![0u32; 65536];
        let mut at_start = true;
        for (i, &c) in names.iter().enumerate() {
            if at_start && c != 0 {
                let c2 = names.get(i + 1).copied().unwrap_or(0).to_ascii_lowercase();
                if let Some(f) = first2.get_mut(usize::from(c.to_ascii_lowercase()) * 256 + usize::from(c2)) {
                    *f += 1;
                }
            }
            at_start = c == 0;
        }
        let cache_open = |n: &str| PagedFile::open(&dir.join(n), cache);
        // Files block index.
        let b = read_all(&dir.join("files.bidx"))?;
        let mut r = R::new(&b);
        let nb = r.u32()? as usize;
        let mut files_bidx = Vec::with_capacity(nb);
        for _ in 0..nb {
            let off = r.u64()?;
            files_bidx.push((off, r.bytes()?.to_vec()));
        }
        // External labels.
        let b = read_all(&dir.join("ext.seg"))?;
        let mut r = R::new(&b);
        let ne = r.u32()? as usize;
        let mut ext_arena = Vec::new();
        let mut ext_off = Vec::with_capacity(ne + 1);
        ext_off.push(0);
        for _ in 0..ne {
            let len = r.u32()? as usize;
            ext_arena.extend_from_slice(r.take(len)?);
            ext_off.push(u32::try_from(ext_arena.len()).unwrap_or(u32::MAX));
        }
        let bzl = load_strings(&dir.join("bzl.seg"))?;
        // Directories + children + subtree counts.
        let b = read_all(&dir.join("dirs.seg"))?;
        let mut r = R::new(&b);
        let nd = r.u32()? as usize;
        let mut dir_arena = Vec::new();
        let mut dirs = Vec::with_capacity(nd);
        for _ in 0..nd {
            let len = r.u32()? as usize;
            let start = u32::try_from(dir_arena.len()).unwrap_or(u32::MAX);
            dir_arena.extend_from_slice(r.take(len)?);
            let end = u32::try_from(dir_arena.len()).unwrap_or(u32::MAX);
            let pkg = r.u32()?;
            let parent = r.u32()?;
            dirs.push(Dir { path: (start, end), pkg, parent });
        }
        let mut child_rows: Vec<Vec<u32>> = vec![Vec::new(); nd + 1];
        for (i, d) in dirs.iter().enumerate() {
            let slot = if d.parent == NONE { nd } else { d.parent as usize };
            if let Some(v) = child_rows.get_mut(slot) {
                v.push(u32::try_from(i).unwrap_or(NONE));
            }
        }
        let mut dir_children = Csr { off: vec![0], edges: Vec::new() };
        for v in &child_rows {
            dir_children.edges.extend_from_slice(v);
            dir_children.off.push(u32::try_from(dir_children.edges.len()).unwrap_or(u32::MAX));
        }
        let mut pkg_counts = vec![Counts::default(); np];
        for t in &trows {
            if let Some(c) = pkg_counts.get_mut(t.pkg as usize) {
                c.targets += 1;
                if t.flags & TargetFlags::TEST != 0 {
                    c.tests += 1;
                }
                if t.flags & TargetFlags::EXECUTABLE != 0 {
                    c.execs += 1;
                }
            }
        }
        let mut dir_counts = vec![Counts::default(); nd];
        let mut root_counts = Counts::default();
        // Children come after their parents in sorted order; accumulate bottom-up.
        for (i, d) in dirs.iter().enumerate() {
            if d.pkg != NONE
                && let (Some(c), Some(pc)) = (dir_counts.get_mut(i), pkg_counts.get(d.pkg as usize))
            {
                c.pkgs += 1;
                if rows.get(d.pkg as usize).is_some_and(|r| r.state() == PkgState::Hint) {
                    c.hints += 1;
                }
                c.targets += pc.targets;
                c.tests += pc.tests;
                c.execs += pc.execs;
            }
        }
        for i in (0..nd).rev() {
            let (c, parent) = match dirs.get(i) {
                Some(d) => (dir_counts.get(i).copied().unwrap_or_default(), d.parent),
                None => continue,
            };
            let target = if parent == NONE { Some(&mut root_counts) } else { dir_counts.get_mut(parent as usize) };
            if let Some(p) = target {
                p.pkgs += c.pkgs;
                p.hints += c.hints;
                p.targets += c.targets;
                p.tests += c.tests;
                p.execs += c.execs;
            }
        }
        let mut ext_repo_set: Vec<String> = Vec::new();
        for e in 0..ext_off.len().saturating_sub(1) {
            let (a, b) = (ext_off.get(e).copied().unwrap_or(0), ext_off.get(e + 1).copied().unwrap_or(0));
            let (r, _, _) = parse_key(ext_arena.get(a as usize..b as usize).unwrap_or(&[]));
            if ext_repo_set.last().is_none_or(|l| l != r) {
                ext_repo_set.push(r.to_string());
            }
        }
        ext_repo_set.sort();
        ext_repo_set.dedup();
        Ok(Base {
            ext_repo_set,
            kinds,
            kind_ids,
            strings,
            pkg_arena,
            pkg_off,
            rows,
            trows,
            names,
            attrs_idx: cache_open("attrs.idx")?,
            attrs: cache_open("attrs.cold")?,
            rhash: cache_open("rhash.seg")?,
            files_bidx,
            files_seg: cache_open("files.seg")?,
            files_own: cache_open("files.own")?,
            files_ids: cache_open("files.ids")?,
            deps_off: load_u32s(&dir.join("deps.off"))?,
            deps: cache_open("deps.edges")?,
            rdeps_off: load_u32s(&dir.join("rdeps.off"))?,
            rdeps: cache_open("rdeps.edges")?,
            ext_arena,
            ext_off,
            bzl,
            loads: Csr::load(&dir.join("loads.csr"))?,
            rloads: Csr::load(&dir.join("rloads.csr"))?,
            dir_arena,
            dirs,
            dir_children,
            dir_counts,
            label_order: std::sync::OnceLock::new(),
            min_len_order: std::sync::OnceLock::new(),
            first2,
            min_name_len,
            lower,
            retired: AtomicBool::new(false),
            dir: dir.to_path_buf(),
            h,
        })
    }

    /// Deletes the directory when the last reference drops (§5.6.4).
    pub(crate) fn retire(&self) {
        self.retired.store(true, Ordering::SeqCst);
    }

    pub(crate) fn repo(&self) -> &str {
        &self.h.repo
    }

    pub(crate) fn n(&self) -> u32 {
        self.h.n_targets
    }

    pub(crate) fn n_nodes(&self) -> u32 {
        self.h.n_targets + self.h.n_ext
    }

    /// Resident bytes (approximate).
    pub(crate) fn resident_bytes(&self) -> usize {
        self.trows.len() * TargetRow::SIZE
            + self.names.len()
            + self.lower.as_ref().map_or(0, Vec::len)
            + self.rows.len() * PkgRow::SIZE
            + self.pkg_arena.len()
            + self.pkg_off.len() * 4
            + (self.deps_off.len() + self.rdeps_off.len()) * 4
            + self.files_bidx.iter().map(|(_, k)| k.len() + 32).sum::<usize>()
            + self.ext_arena.len()
            + self.ext_off.len() * 4
            + self.ext_repo_set.iter().map(|r| r.len() + 24).sum::<usize>()
            + self.dir_arena.len()
            + self.dirs.len() * 12
            + self.dir_counts.len() * 16
    }

    // -------------------------------------------------------------------------------------------- packages

    pub(crate) fn n_pkgs(&self) -> u32 {
        self.h.n_pkgs
    }

    /// Bytes of a package path.
    pub(crate) fn pkg_bytes(&self, pid: u32) -> &[u8] {
        match (self.pkg_off.get(pid as usize), self.pkg_off.get(pid as usize + 1)) {
            (Some(&a), Some(&b)) => self.pkg_arena.get(a as usize..b as usize).unwrap_or(&[]),
            _ => &[],
        }
    }

    pub(crate) fn pkg_path(&self, pid: u32) -> &str {
        let (a, b) = (self.pkg_off.get(pid as usize).copied(), self.pkg_off.get(pid as usize + 1).copied());
        match (a, b) {
            (Some(a), Some(b)) => str_of(self.pkg_arena.get(a as usize..b as usize).unwrap_or(&[])),
            _ => "",
        }
    }

    pub(crate) fn row(&self, pid: u32) -> PkgRow {
        self.rows.get(pid as usize).copied().unwrap_or_default()
    }

    pub(crate) fn find_pkg(&self, path: &str) -> Option<u32> {
        let (mut lo, mut hi) = (0u32, self.h.n_pkgs);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.pkg_path(mid).cmp(path) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    pub(crate) fn build_file(&self, pid: u32) -> String {
        let r = self.row(pid);
        if r.build_kind == 3 {
            return self.strings.get(r.build_str as usize).cloned().unwrap_or_default();
        }
        build_file_of(self.pkg_path(pid), r.build_kind)
    }

    pub(crate) fn pkg_loads(&self, pid: u32) -> Vec<String> {
        self.loads.row(pid as usize).iter().filter_map(|&b| self.bzl.get(b as usize).cloned()).collect()
    }

    // -------------------------------------------------------------------------------------------- targets

    pub(crate) fn trow(&self, tid: u32) -> TargetRow {
        self.trows.get(tid as usize).copied().unwrap_or_default()
    }

    pub(crate) fn name(&self, tid: u32) -> &str {
        str_of(self.name_bytes(tid))
    }

    /// The name's bytes (no UTF-8 check; the arena was written from `String`s).
    pub(crate) fn name_bytes(&self, tid: u32) -> &[u8] {
        let off = self.trow(tid).name_off as usize;
        let end = match self.trows.get(tid as usize + 1) {
            Some(n) => (n.name_off as usize).saturating_sub(1),
            None => self.names.len().saturating_sub(1),
        };
        self.names.get(off..end.max(off)).unwrap_or(&[])
    }

    /// Package ids by their shortest label (path length + shortest name), shortest first (search pruning order).
    pub(crate) fn pkgs_by_min_label(&self) -> &[u32] {
        self.min_len_order.get_or_init(|| {
            let mut v: Vec<u32> = (0..self.h.n_pkgs).filter(|&p| self.row(p).n_targets > 0).collect();
            v.sort_by_key(|&p| {
                (self.pkg_bytes(p).len() + usize::from(self.min_name_len.get(p as usize).copied().unwrap_or(0)), p)
            });
            v
        })
    }

    /// Package ids in label order of their targets (`"//" + pkg + ":"` byte order; the empty search query).
    pub(crate) fn pkgs_in_label_order(&self) -> &[u32] {
        self.label_order.get_or_init(|| {
            let mut v: Vec<u32> = (0..self.h.n_pkgs).collect();
            v.sort_by(|&a, &b| {
                let (x, y) = (self.pkg_path(a).as_bytes(), self.pkg_path(b).as_bytes());
                x.iter().chain(b":").cmp(y.iter().chain(b":"))
            });
            v
        })
    }

    /// The ASCII-lowercased name arena (same offsets).
    pub(crate) fn names_lower(&self) -> &[u8] {
        self.lower.as_deref().unwrap_or(&self.names)
    }

    pub(crate) fn kind(&self, tid: u32) -> &str {
        self.kinds.get(self.trow(tid).kind as usize).map_or("", String::as_str)
    }

    pub(crate) fn kind_id(&self, kind: &str) -> Option<u16> {
        self.kind_ids.get(kind).copied()
    }

    pub(crate) fn find_target(&self, pid: u32, name: &str) -> Option<u32> {
        let r = self.rows.get(pid as usize)?;
        let (mut lo, mut hi) = (r.first_target, r.first_target + r.n_targets);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.name(mid).cmp(name) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    pub(crate) fn label(&self, tid: u32) -> String {
        display(self.repo(), self.pkg_path(self.trow(tid).pkg), self.name(tid))
    }

    /// Repository-relative path of a target's label (`<pkg>/<name>`), the path a `srcs` entry naming it has.
    pub(crate) fn target_path(&self, tid: u32) -> String {
        let pkg = self.pkg_path(self.trow(tid).pkg);
        if pkg.is_empty() { self.name(tid).to_string() } else { format!("{pkg}/{}", self.name(tid)) }
    }

    /// Display label of any node (target or ext).
    pub(crate) fn node_label(&self, id: u32) -> String {
        if id < self.h.n_targets { self.label(id) } else { key_display(self.ext_key(id - self.h.n_targets)) }
    }

    pub(crate) fn cold(&self, tid: u32) -> Result<Cold, StoreError> {
        let a = self.attrs_idx.u64_at(u64::from(tid))?;
        let b = self.attrs_idx.u64_at(u64::from(tid) + 1)?;
        let bytes = self.attrs.read_vec(a, b.saturating_sub(a))?;
        let mut r = R::new(&bytes);
        let pkg = self.pkg_path(self.trow(tid).pkg);
        let mut c = Cold::default();
        for _ in 0..r.var_usize()? {
            let id = r.var_usize()?;
            c.tags.push(self.strings.get(id).cloned().unwrap_or_default());
        }
        for _ in 0..r.var_usize()? {
            let v = r.var()?;
            let s = str_of(r.take(usize::try_from(v >> 1).unwrap_or(0))?);
            c.srcs.push(if v & 1 == 1 { format!("{pkg}/{s}") } else { s.to_string() });
        }
        c.main_class = r.opt_string()?;
        c.test_class = r.opt_string()?;
        c.main = r.opt_string()?;
        c.importpath = r.opt_string()?;
        if r.u8()? == 1 {
            let name = r.string()?;
            let f = r.var_usize()?;
            c.generator = Some((name, self.strings.get(f).cloned().unwrap_or_default()));
        }
        Ok(c)
    }

    /// Record hashes of targets `[a, b)`.
    pub(crate) fn rhashes(&self, a: u32, b: u32) -> Result<Vec<u64>, StoreError> {
        let bytes = self.rhash.read_vec(u64::from(a) * 8, u64::from(b.saturating_sub(a)) * 8)?;
        Ok(bytes.as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect())
    }

    /// The record of a target, as it would be re-queried (deps in CSR order).
    pub(crate) fn record(&self, tid: u32) -> Result<TargetRecord, StoreError> {
        let mut c = self.cold(tid)?;
        let row = self.trow(tid);
        let raw = self.deps(tid)?;
        // A `srcs` path naming a rule of this base became an `Other` edge at build time (the files pass): it is not a
        // source of the target (v2.1 `TargetIndex::from_query`).
        if !c.srcs.is_empty() && raw.iter().any(|&(d, k)| k == EdgeKind::Other && d < self.h.n_targets) {
            let rule_paths: Vec<String> = raw
                .iter()
                .filter(|&&(d, k)| k == EdgeKind::Other && d < self.h.n_targets)
                .map(|&(d, _)| self.target_path(d))
                .collect();
            c.srcs.retain(|s| !rule_paths.contains(s));
        }
        let deps = raw.into_iter().map(|(d, k)| (self.node_label(d), k)).collect();
        Ok(TargetRecord {
            name: self.name(tid).to_string(),
            kind: self.kind(tid).to_string(),
            flags: TargetFlags(row.flags),
            line: row.line,
            tags: c.tags,
            srcs: c.srcs,
            deps,
            main_class: c.main_class,
            test_class: c.test_class,
            main: c.main,
            importpath: c.importpath,
            generator: c.generator,
        })
    }

    // -------------------------------------------------------------------------------------------- edges

    fn csr_row(off: &[u32], file: &PagedFile, i: u32) -> Result<Vec<(u32, EdgeKind)>, StoreError> {
        let (a, b) = match (off.get(i as usize), off.get(i as usize + 1)) {
            (Some(&a), Some(&b)) => (a, b),
            _ => return Ok(Vec::new()),
        };
        Ok(file
            .u32s(u64::from(a), u64::from(b.saturating_sub(a)))?
            .into_iter()
            .map(|w| (w & ID_MASK, edge_kind_of(u8::try_from(w >> ID_BITS).unwrap_or(4))))
            .collect())
    }

    pub(crate) fn deps(&self, tid: u32) -> Result<Vec<(u32, EdgeKind)>, StoreError> {
        Self::csr_row(&self.deps_off, &self.deps, tid)
    }

    pub(crate) fn rdeps(&self, id: u32) -> Result<Vec<(u32, EdgeKind)>, StoreError> {
        Self::csr_row(&self.rdeps_off, &self.rdeps, id)
    }

    /// [`Base::rdeps`] with a point read (the editor path's executables walk, [`crate::cache::PagedFile::read_point`]).
    pub(crate) fn rdeps_point(&self, id: u32) -> Result<Vec<(u32, EdgeKind)>, StoreError> {
        let (a, b) = match (self.rdeps_off.get(id as usize), self.rdeps_off.get(id as usize + 1)) {
            (Some(&a), Some(&b)) => (a, b),
            _ => return Ok(Vec::new()),
        };
        Ok(self
            .rdeps
            .u32s_point(u64::from(a), u64::from(b.saturating_sub(a)))?
            .into_iter()
            .map(|w| (w & ID_MASK, edge_kind_of(u8::try_from(w >> ID_BITS).unwrap_or(4))))
            .collect())
    }

    // -------------------------------------------------------------------------------------------- ext labels

    pub(crate) fn ext_key(&self, e: u32) -> &[u8] {
        match (self.ext_off.get(e as usize), self.ext_off.get(e as usize + 1)) {
            (Some(&a), Some(&b)) => self.ext_arena.get(a as usize..b as usize).unwrap_or(&[]),
            _ => &[],
        }
    }

    /// The ext node (`N + i`) of `(repo, pkg, name)`.
    pub(crate) fn find_ext(&self, repo: &str, pkg: &str, name: &str) -> Option<u32> {
        let mut k = Vec::new();
        push_key(&mut k, repo, pkg, name);
        let (mut lo, mut hi) = (0u32, self.h.n_ext);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.ext_key(mid).cmp(k.as_slice()) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(self.h.n_targets + mid),
            }
        }
        None
    }

    /// Whether some ext key of this base is in repository `repo` (no allocation; see [`Base::find_ext`]).
    pub(crate) fn has_ext_repo(&self, repo: &str) -> bool {
        self.ext_repo_set.binary_search_by(|r| r.as_str().cmp(repo)).is_ok()
    }

    /// Repositories referenced by ext labels (sorted, without duplicates; `""` excluded).
    pub(crate) fn ext_repos(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in 0..self.h.n_ext {
            let (r, _, _) = parse_key(self.ext_key(e));
            if !r.is_empty() && out.last().is_none_or(|l| l != r) {
                out.push(r.to_string());
            }
        }
        out
    }

    fn ext_lower_bound(&self, key: &[u8]) -> u32 {
        let (mut lo, mut hi) = (0u32, self.h.n_ext);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.ext_key(mid) < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// Ext nodes of repository `repo` (ext keys are sorted by repo first).
    pub(crate) fn ext_of_repo(&self, repo: &str) -> std::ops::Range<u32> {
        let mut k = repo.as_bytes().to_vec();
        k.push(0);
        let lo = self.ext_lower_bound(&k);
        if let Some(last) = k.last_mut() {
            *last = 1;
        }
        let hi = self.ext_lower_bound(&k);
        self.h.n_targets + lo..self.h.n_targets + hi
    }

    // -------------------------------------------------------------------------------------------- files

    pub(crate) fn n_files(&self) -> u32 {
        self.h.n_files
    }

    /// The file id of a repository-relative path.
    pub(crate) fn find_file(&self, path: &str) -> Result<Option<u32>, StoreError> {
        let p = path.as_bytes();
        let b = self.files_bidx.partition_point(|(_, k)| k.as_slice() <= p);
        if b == 0 {
            return Ok(None);
        }
        // Walks the front-coded block in place (one key buffer, no per-entry allocation).
        let Some(&(start, _)) = self.files_bidx.get(b - 1) else { return Ok(None) };
        let end = self.files_bidx.get(b).map_or(self.files_seg.len(), |(o, _)| *o);
        let bytes = self.files_seg.read_point(start, end.saturating_sub(start))?;
        let mut r = R::new(&bytes);
        let mut key: Vec<u8> = Vec::with_capacity(p.len() + 32);
        let mut i = 0usize;
        while !r.is_empty() {
            let shared = r.var_usize()?;
            let suffix = r.bytes()?;
            if shared > key.len() {
                key.clear();
            } else {
                key.truncate(shared);
            }
            key.extend_from_slice(suffix);
            if key.as_slice() == p {
                return Ok(Some(u32::try_from((b - 1) * crate::build::FC_BLOCK + i).unwrap_or(0)));
            }
            i += 1;
        }
        Ok(None)
    }

    pub(crate) fn file_owners(&self, fid: u32) -> Result<Vec<u32>, StoreError> {
        // Point reads (editor path): the two offsets in one read, then the owner ids.
        let ab = self.files_own.u32s_point(u64::from(fid), 2)?;
        let (Some(&a), Some(&b)) = (ab.first(), ab.get(1)) else { return Ok(Vec::new()) };
        self.files_ids.u32s_point(u64::from(a), u64::from(b.saturating_sub(a)))
    }

    // -------------------------------------------------------------------------------------------- load graph

    pub(crate) fn bzl_list(&self) -> &[String] {
        &self.bzl
    }

    pub(crate) fn find_bzl(&self, label: &str) -> Option<u32> {
        self.bzl.binary_search_by(|b| b.as_str().cmp(label)).ok().map(|i| u32::try_from(i).unwrap_or(0))
    }

    /// Loaders of `.bzl` id `b`: package ids `< n_pkgs`, `.bzl` loaders as `n_pkgs + id`.
    pub(crate) fn bzl_loaders(&self, b: u32) -> &[u32] {
        self.rloads.row(b as usize)
    }

    // -------------------------------------------------------------------------------------------- directories

    pub(crate) fn dir_path(&self, d: u32) -> &str {
        self.dirs
            .get(d as usize)
            .map_or("", |x| str_of(self.dir_arena.get(x.path.0 as usize..x.path.1 as usize).unwrap_or(&[])))
    }

    pub(crate) fn find_dir(&self, path: &str) -> Option<u32> {
        let (mut lo, mut hi) = (0usize, self.dirs.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let m = u32::try_from(mid).unwrap_or(0);
            match self.dir_path(m).cmp(path) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(m),
            }
        }
        None
    }

    /// First directory id whose path is `>= path`.
    pub(crate) fn dir_lower_bound(&self, path: &str) -> u32 {
        let (mut lo, mut hi) = (0usize, self.dirs.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.dir_path(u32::try_from(mid).unwrap_or(0)) < path {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        u32::try_from(lo).unwrap_or(0)
    }

    pub(crate) fn n_dirs(&self) -> u32 {
        u32::try_from(self.dirs.len()).unwrap_or(0)
    }

    /// Immediate children of directory `d` (`None` = the top level).
    pub(crate) fn dir_children(&self, d: Option<u32>) -> &[u32] {
        self.dir_children.row(d.map_or(self.dirs.len(), |d| d as usize))
    }

    pub(crate) fn dir_pkg(&self, d: u32) -> Option<u32> {
        self.dirs.get(d as usize).and_then(|x| (x.pkg != NONE).then_some(x.pkg))
    }
}

/// Encodes an edge word (format test helper).
#[cfg(test)]
pub(crate) fn edge_word(kind: EdgeKind, id: u32) -> u32 {
    (u32::from(crate::codec::edge_kind_code(kind)) << ID_BITS) | (id & ID_MASK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_round_trip() {
        let t = TargetRow { name_off: 7, pkg: 9, kind: 3, flags: 0x404, line: 1234 };
        let mut b = Vec::new();
        t.encode(&mut b);
        assert_eq!(b.len(), TargetRow::SIZE);
        assert_eq!(TargetRow::decode(&b), t);
        let p = PkgRow {
            first_target: 1,
            n_targets: 2,
            build_str: 3,
            build_kind: 2,
            state: 1,
            build_hash: u64::MAX - 1,
            n_loads: 4,
            query_seq: 1 << 40,
        };
        let mut b = Vec::new();
        p.encode(&mut b);
        assert_eq!(b.len(), PkgRow::SIZE);
        assert_eq!(PkgRow::decode(&b), p);
    }

    #[test]
    fn edge_words_round_trip_every_kind_at_max_id() {
        for k in EdgeKind::ALL {
            let w = edge_word(k, ID_MASK);
            assert_eq!(w & ID_MASK, ID_MASK);
            assert_eq!(edge_kind_of(u8::try_from(w >> ID_BITS).unwrap()), k);
        }
    }
}
