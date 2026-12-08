//! The read view (§5.6.7 `Snapshot`): bases + overlay + aspect records of one generation.
//!
//! Id spaces (valid within one snapshot; E-21): base `b` occupies `[off_b, off_b + N_b + E_b)` (its targets, then its
//! ext labels); overlay targets are `OV_BIT | k`, overlay-only ext labels `OV_EXT | k`. Base rows of packages the
//! overlay replaces or deletes are hidden (patched packages: per target); base edges whose destination label the
//! overlay (or another repository's base) now defines are redirected by label.

use crate::aspect::AspectView;
use crate::base::Base;
use crate::cache::BlockCache;
use crate::codec::PkgMeta;
use crate::overlay::{OV_BIT, OV_EXT, OvBody, OvPkg, Overlay};
use crate::record::{display, parse_key, split_label, summary_of};
use crate::{CancelToken, Direction, Generation, IndexCounts, PkgId, PkgState, StoreError, TargetId};
use gd_index::{EdgeKind, EdgeMask, IndexSource, KindFilter, Page, PageReq, TargetBrief, TargetFlags, TargetSummary};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

/// The bases of one snapshot (main repository first) and their id offsets.
#[derive(Clone, Default)]
pub(crate) struct Bases {
    pub list: Vec<Arc<Base>>,
    pub offs: Vec<u32>,
    pub pkg_offs: Vec<u32>,
}

impl std::fmt::Debug for Bases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.list.iter().map(|b| b.repo().to_string())).finish()
    }
}

impl Bases {
    pub(crate) fn new(list: Vec<Arc<Base>>) -> Self {
        let mut offs = Vec::with_capacity(list.len());
        let mut pkg_offs = Vec::with_capacity(list.len());
        let (mut o, mut p) = (0u32, 0u32);
        for b in &list {
            offs.push(o);
            pkg_offs.push(p);
            o = o.saturating_add(b.n_nodes());
            p = p.saturating_add(b.n_pkgs());
        }
        Bases { list, offs, pkg_offs }
    }

    pub(crate) fn idx_of_repo(&self, repo: &str) -> Option<usize> {
        self.list.iter().position(|b| b.repo() == repo)
    }

    pub(crate) fn find_pkg(&self, repo: &str, pkg: &str) -> Option<(usize, u32)> {
        let bi = self.idx_of_repo(repo)?;
        let pid = self.list.get(bi)?.find_pkg(pkg)?;
        Some((bi, pid))
    }

    pub(crate) fn global(&self, bi: usize, local: u32) -> u32 {
        self.offs.get(bi).copied().unwrap_or(0) + local
    }

    pub(crate) fn global_pkg(&self, bi: usize, pid: u32) -> u32 {
        self.pkg_offs.get(bi).copied().unwrap_or(0) + pid
    }

    /// `(base, local node)` of a base id.
    pub(crate) fn decode(&self, id: u32) -> Option<(usize, u32)> {
        if id & OV_BIT != 0 {
            return None;
        }
        let bi = self.offs.partition_point(|&o| o <= id).checked_sub(1)?;
        let local = id - self.offs.get(bi)?;
        (local < self.list.get(bi)?.n_nodes()).then_some((bi, local))
    }

    pub(crate) fn decode_pkg(&self, id: u32) -> Option<(usize, u32)> {
        if id & OV_BIT != 0 {
            return None;
        }
        let bi = self.pkg_offs.partition_point(|&o| o <= id).checked_sub(1)?;
        let local = id - self.pkg_offs.get(bi)?;
        (local < self.list.get(bi)?.n_pkgs()).then_some((bi, local))
    }

    pub(crate) fn get(&self, bi: usize) -> Option<&Arc<Base>> {
        self.list.get(bi)
    }
}

/// One node of a snapshot.
pub(crate) enum Node<'a> {
    Base { b: &'a Base, bi: usize, t: u32 },
    BaseExt { b: &'a Base, bi: usize, local: u32 },
    Ov { p: &'a Arc<OvPkg>, i: usize },
    OvExt { label: &'a str },
}

/// Immutable read view; `Send + Sync`; shared via `Arc`. All long methods are bounded by a [`CancelToken`].
pub struct Snapshot {
    pub(crate) generation: Generation,
    pub(crate) bases: Bases,
    pub(crate) ov: Overlay,
    pub(crate) aspect: AspectView,
    pub(crate) all_stale: bool,
    pub(crate) stale_gen: u64,
    pub(crate) cache: Arc<BlockCache>,
    /// Answers of the editor path (`file.owners`) on this snapshot.
    pub(crate) memo: EditorMemo,
}

/// Entries per map of an [`EditorMemo`] (cleared when full).
const MEMO_MAX: usize = 1024;

/// Per-snapshot memo of the editor path (`file.owners`, G3-3): owners per path and executables per owner set. A
/// snapshot never changes, so entries never go stale; the memo lives and dies with its snapshot (a commit publishes a
/// new, empty one). The daemon's handler asks for a path's owners and then for its executables (which needs the
/// owners again), and an editor asks for the same file, or for other sources of the same target, again and again. The
/// lock is only ever taken by readers and never waited for (`try_lock`; a busy memo is a miss), so a reader can
/// neither block nor be blocked by another reader or by the writer.
#[derive(Default)]
pub(crate) struct EditorMemo {
    inner: std::sync::Mutex<MemoMaps>,
}

#[derive(Default)]
struct MemoMaps {
    owners: HashMap<String, Vec<TargetId>>,
    executables: HashMap<(usize, Vec<TargetId>), Vec<TargetId>>,
}

impl EditorMemo {
    pub(crate) fn owners(&self, path: &str) -> Option<Vec<TargetId>> {
        self.inner.try_lock().ok()?.owners.get(path).cloned()
    }

    pub(crate) fn put_owners(&self, path: &str, v: &[TargetId]) {
        if let Ok(mut m) = self.inner.try_lock() {
            if m.owners.len() >= MEMO_MAX {
                m.owners.clear();
            }
            m.owners.insert(path.to_string(), v.to_vec());
        }
    }

    pub(crate) fn executables(&self, limit: usize, owners: &[TargetId]) -> Option<Vec<TargetId>> {
        self.inner.try_lock().ok()?.executables.get(&(limit, owners.to_vec())).cloned()
    }

    pub(crate) fn put_executables(&self, limit: usize, owners: &[TargetId], v: &[TargetId]) {
        if let Ok(mut m) = self.inner.try_lock() {
            if m.executables.len() >= MEMO_MAX {
                m.executables.clear();
            }
            m.executables.insert((limit, owners.to_vec()), v.to_vec());
        }
    }
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot")
            .field("generation", &self.generation)
            .field("bases", &self.bases)
            .field("overlay", &self.ov)
            .finish_non_exhaustive()
    }
}

/// `"//a/b"`, `"a/b"`, `"@@//a/b"` → `("", "a/b")`; `"@@r//a"` / `"@r//a"` → `("r", "a")`.
pub(crate) fn split_pkg(pkg: &str) -> (String, String) {
    let p = pkg.trim();
    if let Some(rest) = p.strip_prefix("@@//").or_else(|| p.strip_prefix("@//")).or_else(|| p.strip_prefix("//")) {
        return (String::new(), rest.trim_end_matches('/').to_string());
    }
    if let Some(r) = p.strip_prefix('@') {
        let r = r.trim_start_matches('@');
        if let Some((repo, rest)) = r.split_once("//") {
            return (repo.to_string(), rest.trim_end_matches('/').to_string());
        }
    }
    (String::new(), p.trim_end_matches('/').to_string())
}

pub(crate) fn normalize_rel(p: &str) -> String {
    let n = gd_core::paths::normalize(p.trim().trim_start_matches('/'));
    if n == "." { String::new() } else { n }
}

fn state_flags(s: PkgState) -> u16 {
    match s {
        PkgState::Ok => 0,
        PkgState::Failed => TargetFlags::PKG_FAILED,
        PkgState::Hint => TargetFlags::HINT,
        PkgState::Stale => TargetFlags::STALE,
    }
}

/// Offset cursor of a page request.
pub(crate) fn offset_of(page: &PageReq) -> usize {
    page.cursor.as_deref().and_then(|c| c.parse::<usize>().ok()).unwrap_or(0)
}

impl Snapshot {
    pub(crate) fn empty(cache: Arc<BlockCache>) -> Self {
        Snapshot {
            generation: 0,
            bases: Bases::default(),
            ov: Overlay::default(),
            aspect: AspectView::default(),
            all_stale: false,
            stale_gen: 0,
            cache,
            memo: EditorMemo::default(),
        }
    }

    /// T1 generation.
    pub fn generation(&self) -> Generation {
        self.generation
    }

    /// Aspect generation.
    pub fn aspect_generation(&self) -> u64 {
        self.aspect.aspect_gen
    }

    pub(crate) fn main(&self) -> Option<(usize, &Arc<Base>)> {
        let bi = self.bases.idx_of_repo("")?;
        Some((bi, self.bases.get(bi)?))
    }

    pub(crate) fn node(&self, id: TargetId) -> Option<Node<'_>> {
        let id = id.0;
        if id & OV_BIT == 0 {
            let (bi, local) = self.bases.decode(id)?;
            let b = self.bases.get(bi)?;
            return Some(if local < b.n() { Node::Base { b, bi, t: local } } else { Node::BaseExt { b, bi, local } });
        }
        if id & OV_EXT == OV_EXT {
            return self.ov.ext_labels.get(&id).map(|l| Node::OvExt { label: l.as_str() });
        }
        let (p, i) = self.ov.target(id)?;
        Some(Node::Ov { p, i })
    }

    /// Whether a base target is visible (not hidden by the overlay).
    pub(crate) fn base_visible(&self, b: &Base, bi: usize, t: u32) -> bool {
        if self.ov.base_override.is_empty() {
            return true;
        }
        match self.ov.base_override.get(&(bi, b.trow(t).pkg)) {
            None => true,
            Some(p) => p.base_visible(b.name(t)),
        }
    }

    /// Whether `id` is a target (not an ext label) that is visible in this snapshot.
    pub(crate) fn is_target(&self, id: TargetId) -> bool {
        match self.node(id) {
            Some(Node::Base { b, bi, t }) => self.base_visible(b, bi, t),
            Some(Node::Ov { .. }) => true,
            _ => false,
        }
    }

    /// `(repo, pkg, name)` of a node.
    pub(crate) fn key_of(&self, id: TargetId) -> Option<(String, String, String)> {
        Some(match self.node(id)? {
            Node::Base { b, t, .. } => {
                (b.repo().to_string(), b.pkg_path(b.trow(t).pkg).to_string(), b.name(t).to_string())
            }
            Node::BaseExt { b, local, .. } => {
                let (r, p, n) = parse_key(b.ext_key(local - b.n()));
                (r.to_string(), p.to_string(), n.to_string())
            }
            Node::Ov { p, i } => {
                (p.repo.clone(), p.pkg.clone(), p.targets().get(i).map(|t| t.rec.name.clone()).unwrap_or_default())
            }
            Node::OvExt { label } => split_label(label)?,
        })
    }

    /// Display label of a node.
    pub fn label(&self, id: TargetId) -> Option<String> {
        Some(match self.node(id)? {
            Node::Base { b, t, .. } => b.label(t),
            Node::BaseExt { b, local, .. } => b.node_label(local),
            Node::Ov { p, i } => display(&p.repo, &p.pkg, &p.targets().get(i)?.rec.name),
            Node::OvExt { label } => label.to_string(),
        })
    }

    /// Whether [`Snapshot::label`] is `Some` for `id` (without building the label).
    pub(crate) fn has_label(&self, id: TargetId) -> bool {
        match self.node(id) {
            Some(Node::Ov { p, i }) => p.targets().get(i).is_some(),
            Some(_) => true,
            None => false,
        }
    }

    /// The visible target `(repo, pkg, name)`.
    pub(crate) fn lookup(&self, repo: &str, pkg: &str, name: &str) -> Option<TargetId> {
        if !self.ov.pkgs.is_empty()
            && let Some(p) = self.ov.pkgs.get(&(repo.to_string(), pkg.to_string()))
        {
            if let Some(i) = p.find(name) {
                return Some(TargetId(p.id_of(i)));
            }
            if !matches!(p.body, OvBody::Patch { .. }) || !p.base_visible(name) {
                return None;
            }
        }
        let (bi, pid) = self.bases.find_pkg(repo, pkg)?;
        let t = self.bases.get(bi)?.find_target(pid, name)?;
        Some(TargetId(self.bases.global(bi, t)))
    }

    /// The id of a label (display or canonical form); targets only (see [`Snapshot::node_id`]).
    pub fn target_id(&self, label: &str) -> Option<TargetId> {
        let (r, p, n) = split_label(label)?;
        self.lookup(&r, &p, &n)
    }

    /// The node of a label: a target, or the ext node of a label that indexed targets depend on (`rdeps` of
    /// `@maven//:guava`).
    pub fn node_id(&self, label: &str) -> Option<TargetId> {
        let (r, p, n) = split_label(label)?;
        if let Some(t) = self.lookup(&r, &p, &n) {
            return Some(t);
        }
        for (bi, b) in self.bases.list.iter().enumerate() {
            if let Some(e) = b.find_ext(&r, &p, &n) {
                return Some(TargetId(self.bases.global(bi, e)));
            }
        }
        self.ov.ext_ids.get(display(&r, &p, &n).as_str()).map(|&i| TargetId(i))
    }

    /// The node a base edge points to in this snapshot (redirected by label when the overlay or another base defines
    /// it).
    pub(crate) fn canon(&self, bi: usize, b: &Base, d: u32) -> u32 {
        let g = self.bases.global(bi, d);
        if self.ov.pkgs.is_empty() && self.bases.list.len() == 1 {
            return g;
        }
        if d < b.n() {
            if self.base_visible(b, bi, d) {
                return g;
            }
            let pkg = b.pkg_path(b.trow(d).pkg);
            return self.lookup(b.repo(), pkg, b.name(d)).map_or(g, |t| t.0);
        }
        let (r, p, n) = parse_key(b.ext_key(d - b.n()));
        self.lookup(r, p, n).map_or(g, |t| t.0)
    }

    /// Kind and flags of a node (no allocation for base targets).
    pub(crate) fn kind_flags(&self, id: TargetId) -> Option<(Cow<'_, str>, TargetFlags)> {
        Some(match self.node(id)? {
            Node::Base { b, bi, t } => {
                let row = b.trow(t);
                let prow = b.row(row.pkg);
                let mut f = row.flags | state_flags(prow.state());
                if let Some(p) = self.ov.base_override.get(&(bi, row.pkg))
                    && let Some(m) = p.meta()
                {
                    f = (f & !(TargetFlags::HINT | TargetFlags::STALE | TargetFlags::PKG_FAILED))
                        | state_flags(m.state);
                    if self.all_stale && p.generation <= self.stale_gen {
                        f |= TargetFlags::STALE;
                    }
                } else if self.all_stale {
                    f |= TargetFlags::STALE;
                }
                (Cow::Borrowed(b.kind(t)), TargetFlags(f))
            }
            Node::Ov { p, i } => {
                let t = &p.targets().get(i)?.rec;
                let mut f = t.flags.0;
                let state = match p.meta() {
                    Some(m) => m.state,
                    None => p
                        .base
                        .and_then(|(bi, pid)| self.bases.get(bi).map(|b| b.row(pid).state()))
                        .unwrap_or(PkgState::Ok),
                };
                f |= state_flags(state);
                if self.all_stale && p.generation <= self.stale_gen {
                    f |= TargetFlags::STALE;
                }
                (Cow::Borrowed(t.kind.as_str()), TargetFlags(f))
            }
            Node::BaseExt { .. } | Node::OvExt { .. } => {
                let ext = self.key_of(id).is_some_and(|(r, _, _)| !r.is_empty());
                (Cow::Borrowed(""), TargetFlags(if ext { TargetFlags::EXTERNAL } else { 0 }))
            }
        })
    }

    /// The BUILD file of the package of a target (`""` = unknown).
    pub(crate) fn build_file_of(&self, id: TargetId) -> String {
        match self.node(id) {
            Some(Node::Base { b, bi, t }) => {
                let pid = b.trow(t).pkg;
                match self.ov.base_override.get(&(bi, pid)).and_then(|p| p.meta()) {
                    Some(m) => m.build_file.clone(),
                    None => b.build_file(pid),
                }
            }
            Some(Node::Ov { p, .. }) => match p.meta() {
                Some(m) => m.build_file.clone(),
                None => p.base.and_then(|(bi, pid)| self.bases.get(bi).map(|b| b.build_file(pid))).unwrap_or_default(),
            },
            _ => String::new(),
        }
    }

    /// Brief of a target (or of an ext node: no kind, `EXTERNAL` for other repositories).
    pub fn brief(&self, id: TargetId) -> Result<TargetBrief, StoreError> {
        let label = self.label(id).ok_or_else(|| StoreError::Corrupt(format!("unknown target id {}", id.0)))?;
        let (kind, mut flags) = self.kind_flags(id).unwrap_or((Cow::Borrowed(""), TargetFlags(0)));
        let kind = kind.into_owned();
        let (build_file, line) = match self.node(id) {
            Some(Node::Base { b, t, .. }) => (self.build_file_of(id), b.trow(t).line),
            Some(Node::Ov { p, i }) => (self.build_file_of(id), p.targets().get(i).map_or(0, |t| t.rec.line)),
            _ => (String::new(), 0),
        };
        if !kind.is_empty() && self.aspect.contains(&label) {
            flags = flags.with(TargetFlags::ANALYSED);
            // `executable_info` on a rule that is no test (v2.1 `index_from_graph`; `summary` agrees).
            if self.aspect.promotes_executable(&label) {
                flags = flags.with(TargetFlags::EXECUTABLE);
            }
        }
        let build_file = (!build_file.is_empty()).then_some(build_file);
        let line = if build_file.is_some() && line > 0 { Some(line) } else { None };
        Ok(TargetBrief { label, kind, flags, build_file, line })
    }

    /// The record of a target (base targets: deps in CSR order).
    pub(crate) fn record(&self, id: TargetId) -> Result<Option<crate::TargetRecord>, StoreError> {
        Ok(match self.node(id) {
            Some(Node::Base { b, t, .. }) => Some(b.record(t)?),
            Some(Node::Ov { p, i }) => p.targets().get(i).map(|t| t.rec.clone()),
            _ => None,
        })
    }

    /// Summary of a target (hot + cold, plus the aspect's `executable` and source when analysed).
    pub fn summary(&self, id: TargetId) -> Result<TargetSummary, StoreError> {
        let Some((repo, pkg, _)) = self.key_of(id) else {
            return Err(StoreError::Corrupt(format!("unknown target id {}", id.0)));
        };
        let Some(rec) = self.record(id)? else {
            let label = self.label(id).unwrap_or_default();
            return Ok(TargetSummary::new(&label, "", IndexSource::Query));
        };
        let s = summary_of(&repo, &pkg, &self.build_file_of(id), &rec);
        // v2.1 after a sync: the aspect summary merged over the query's (`TargetIndex::merge`, aspect over query).
        // Tombstones of `no-ide` targets (no rule class) carry no data.
        match self.aspect.get(&s.label)? {
            Some(a) if !a.kind.is_empty() => {
                Ok(gd_index::query::merge_summary(s, crate::aspect::summary_of_aspect(&a)))
            }
            _ => Ok(s),
        }
    }

    /// Aspect summary of a label.
    pub fn aspect(&self, label: &str) -> Result<Option<gd_sync::reduce::InfoSummary>, StoreError> {
        self.aspect.get(&gd_index::display_label(label))
    }

    /// Whether a label has an aspect record (T2/T3 analysed it), from the in-memory index alone: no record is read or
    /// decoded (the editor path, `file.owners`; [`Snapshot::aspect`] reads and parses the whole summary).
    pub fn has_aspect(&self, label: &str) -> bool {
        self.aspect.contains(&gd_index::display_label(label))
    }

    // -------------------------------------------------------------------------------------------- packages

    /// Package id (`""` = main repository; `pkg` without `//`).
    pub fn package(&self, repo: &str, pkg: &str) -> Option<PkgId> {
        let pkg = pkg.trim_matches('/');
        if !self.ov.pkgs.is_empty()
            && let Some(p) = self.ov.pkgs.get(&(repo.to_string(), pkg.to_string()))
        {
            return (!p.is_deleted()).then_some(PkgId(p.pkg_id));
        }
        let (bi, pid) = self.bases.find_pkg(repo, pkg)?;
        Some(PkgId(self.bases.global_pkg(bi, pid)))
    }

    /// `(repo, path)` of a package id.
    pub(crate) fn pkg_key(&self, pkg: PkgId) -> Option<(String, String)> {
        if pkg.0 & OV_BIT != 0 {
            let p = self.ov.by_pkg_id.get(&pkg.0)?;
            return Some((p.repo.clone(), p.pkg.clone()));
        }
        let (bi, pid) = self.bases.decode_pkg(pkg.0)?;
        let b = self.bases.get(bi)?;
        Some((b.repo().to_string(), b.pkg_path(pid).to_string()))
    }

    /// The overlay package of a logical package id, if any.
    pub(crate) fn ov_pkg(&self, pkg: PkgId) -> Option<&Arc<OvPkg>> {
        if pkg.0 & OV_BIT != 0 {
            return self.ov.by_pkg_id.get(&pkg.0);
        }
        let (bi, pid) = self.bases.decode_pkg(pkg.0)?;
        self.ov.base_override.get(&(bi, pid))
    }

    /// Package state and metadata of a logical package.
    pub(crate) fn pkg_meta(&self, pkg: PkgId) -> Option<PkgMeta> {
        if let Some(p) = self.ov_pkg(pkg) {
            if p.is_deleted() {
                return None;
            }
            if let Some(m) = p.meta() {
                return Some(m.clone());
            }
        }
        let (bi, pid) = self.bases.decode_pkg(pkg.0)?;
        let b = self.bases.get(bi)?;
        let r = b.row(pid);
        Some(PkgMeta {
            build_file: b.build_file(pid),
            build_hash: r.build_hash,
            state: r.state(),
            loads: b.pkg_loads(pid),
        })
    }

    /// Visible targets of a logical package, sorted by name.
    pub(crate) fn pkg_targets(&self, pkg: PkgId) -> Vec<TargetId> {
        let ov = self.ov_pkg(pkg);
        if pkg.0 & OV_BIT != 0 {
            return ov.map(|p| (0..p.targets().len()).map(|i| TargetId(p.id_of(i))).collect()).unwrap_or_default();
        }
        let Some((bi, pid)) = self.bases.decode_pkg(pkg.0) else { return Vec::new() };
        let Some(b) = self.bases.get(bi) else { return Vec::new() };
        let range = b.row(pid).targets();
        match ov.map(|p| (p, &p.body)) {
            None => range.map(|t| TargetId(self.bases.global(bi, t))).collect(),
            Some((_, OvBody::Deleted)) => Vec::new(),
            Some((p, OvBody::Full { .. })) => (0..p.targets().len()).map(|i| TargetId(p.id_of(i))).collect(),
            Some((p, OvBody::Patch { upserts, .. })) => {
                let mut out = Vec::with_capacity(range.len() + upserts.len());
                let mut u = 0usize;
                for t in range {
                    let name = b.name(t);
                    while let Some(x) = upserts.get(u)
                        && x.rec.name.as_str() < name
                    {
                        out.push(TargetId(p.id_of(u)));
                        u += 1;
                    }
                    if p.base_visible(name) {
                        out.push(TargetId(self.bases.global(bi, t)));
                    }
                }
                while u < upserts.len() {
                    out.push(TargetId(p.id_of(u)));
                    u += 1;
                }
                out
            }
        }
    }

    /// Targets of a package passing `filter`, sorted by name, paged (decimal offset cursors).
    pub fn package_targets(
        &self,
        pkg: PkgId,
        filter: &KindFilter,
        page: &PageReq,
    ) -> Result<Page<TargetBrief>, StoreError> {
        let ids: Vec<TargetId> = self
            .pkg_targets(pkg)
            .into_iter()
            .filter(|&t| self.kind_flags(t).is_some_and(|(k, f)| filter.keeps(&k, f)))
            .collect();
        let total = ids.len();
        let start = offset_of(page).min(total);
        let end = start.saturating_add(page.effective_limit()).min(total);
        let mut items = Vec::with_capacity(end - start);
        for &t in ids.get(start..end).unwrap_or(&[]) {
            items.push(self.brief(t)?);
        }
        Ok(Page {
            items,
            next: (end < total).then(|| end.to_string()),
            total: Some(total as u64),
            generation: self.generation,
            restarted: false,
            truncated: false,
        })
    }

    /// Logical packages: per base in path order (overlay-only packages of that repository merged in), then
    /// overlay-only packages of repositories without a base. Deleted packages are skipped.
    pub(crate) fn logical_pkgs(&self) -> Vec<PkgId> {
        let mut out = Vec::new();
        let ov_only: Vec<&Arc<OvPkg>> =
            self.ov.pkgs.values().filter(|p| p.pkg_id & OV_BIT != 0 && !p.is_deleted()).collect();
        let mut used = vec![false; ov_only.len()];
        for (bi, b) in self.bases.list.iter().enumerate() {
            let mine: Vec<usize> =
                (0..ov_only.len()).filter(|&i| ov_only.get(i).is_some_and(|p| p.repo == b.repo())).collect();
            let mut k = 0usize;
            for pid in 0..b.n_pkgs() {
                let path = b.pkg_path(pid);
                while let Some(&i) = mine.get(k)
                    && ov_only.get(i).is_some_and(|p| p.pkg.as_str() < path)
                {
                    out.push(PkgId(ov_only.get(i).map_or(0, |p| p.pkg_id)));
                    if let Some(u) = used.get_mut(i) {
                        *u = true;
                    }
                    k += 1;
                }
                if self.ov.base_override.get(&(bi, pid)).is_some_and(|p| p.is_deleted()) {
                    continue;
                }
                out.push(PkgId(self.bases.global_pkg(bi, pid)));
            }
            for &i in mine.get(k..).unwrap_or(&[]) {
                out.push(PkgId(ov_only.get(i).map_or(0, |p| p.pkg_id)));
                if let Some(u) = used.get_mut(i) {
                    *u = true;
                }
            }
        }
        for (i, p) in ov_only.iter().enumerate() {
            if !used.get(i).copied().unwrap_or(true) {
                out.push(PkgId(p.pkg_id));
            }
        }
        out
    }

    // -------------------------------------------------------------------------------------------- files

    /// Owners of a workspace-relative file, sorted by label.
    pub fn owners(&self, ws_rel: &str, t: &CancelToken) -> Result<Vec<TargetId>, StoreError> {
        t.check()?;
        let key = normalize_rel(ws_rel);
        if let Some(v) = self.memo.owners(&key) {
            return Ok(v);
        }
        let v = self.owners_uncached(&key)?;
        self.memo.put_owners(&key, &v);
        Ok(v)
    }

    fn owners_uncached(&self, key: &str) -> Result<Vec<TargetId>, StoreError> {
        let mut out: Vec<TargetId> = Vec::new();
        if let Some((bi, b)) = self.main()
            && let Some(fid) = b.find_file(key)?
        {
            for local in b.file_owners(fid)? {
                if self.base_visible(b, bi, local) {
                    out.push(TargetId(self.bases.global(bi, local)));
                }
            }
        }
        if let Some(v) = self.ov.files.get(key) {
            out.extend(v.iter().map(|&i| TargetId(i)));
        }
        if out.len() <= 1 {
            // One owner (the common case): no order to decide, no label to build.
            out.retain(|&i| self.has_label(i));
            return Ok(out);
        }
        let mut labelled: Vec<(String, TargetId)> =
            out.into_iter().filter_map(|i| self.label(i).map(|l| (l, i))).collect();
        labelled.sort();
        labelled.dedup_by(|a, b| a.1 == b.1);
        Ok(labelled.into_iter().map(|(_, i)| i).collect())
    }

    // -------------------------------------------------------------------------------------------- edges

    /// Direct dependencies of a node (redirected by label; ext nodes have none).
    pub(crate) fn deps_of(&self, id: TargetId) -> Result<Vec<(TargetId, EdgeKind)>, StoreError> {
        Ok(match self.node(id) {
            Some(Node::Base { b, bi, t }) => {
                b.deps(t)?.into_iter().map(|(d, k)| (TargetId(self.canon(bi, b, d)), k)).collect()
            }
            Some(Node::Ov { p, i }) => {
                let Some(t) = p.targets().get(i) else { return Ok(Vec::new()) };
                t.edges.iter().filter_map(|(l, k)| self.node_id(l).map(|n| (n, *k))).collect()
            }
            _ => Vec::new(),
        })
    }

    /// Direct dependents of a node: base rows of every node with the same label (the node itself, ext aliases in
    /// other bases, a hidden base row the overlay replaced), visible sources only, plus overlay additions.
    pub(crate) fn rdeps_of(&self, id: TargetId) -> Result<Vec<(TargetId, EdgeKind)>, StoreError> {
        self.rdeps_with(id, false)
    }

    /// [`Snapshot::rdeps_of`]; `point` reads the rows with point reads (the editor path, G3-3). Bases whose ext keys
    /// name no node of the label's repository are skipped without a lookup.
    pub(crate) fn rdeps_with(&self, id: TargetId, point: bool) -> Result<Vec<(TargetId, EdgeKind)>, StoreError> {
        let rows = |b: &Base, t: u32| if point { b.rdeps_point(t) } else { b.rdeps(t) };
        let node = self.node(id);
        if self.ov.pkgs.is_empty()
            && self.bases.list.len() == 1
            && let Some(Node::Base { b, bi, t }) | Some(Node::BaseExt { b, bi, local: t }) = node
        {
            return Ok(rows(b, t)?.into_iter().map(|(s, k)| (TargetId(self.bases.global(bi, s)), k)).collect());
        }
        let own = match node {
            Some(Node::Base { bi, t, .. }) => Some((bi, t)),
            _ => None,
        };
        let Some((r, p, n)) = self.key_of(id) else { return Ok(Vec::new()) };
        let mut out: Vec<(TargetId, EdgeKind)> = Vec::new();
        for (bi, b) in self.bases.list.iter().enumerate() {
            let alias = if b.repo() == r {
                match own {
                    Some((obi, t)) if obi == bi => Some(t),
                    _ => b.find_pkg(&p).and_then(|pid| b.find_target(pid, &n)),
                }
            } else if b.has_ext_repo(&r) {
                b.find_ext(&r, &p, &n)
            } else {
                None
            };
            let Some(a) = alias else { continue };
            for (s, k) in rows(b, a)? {
                if self.base_visible(b, bi, s) {
                    out.push((TargetId(self.bases.global(bi, s)), k));
                }
            }
        }
        if !self.ov.rdeps_add.is_empty()
            && let Some(v) = self.ov.rdeps_add.get(display(&r, &p, &n).as_str())
        {
            out.extend(v.iter().map(|&(s, k)| (TargetId(s), k)));
        }
        out.sort_unstable_by_key(|&(s, k)| (s, k));
        out.dedup();
        Ok(out)
    }

    /// Direct edges of a node.
    pub fn edges(
        &self,
        id: TargetId,
        dir: Direction,
        mask: EdgeMask,
        t: &CancelToken,
    ) -> Result<Vec<(TargetId, EdgeKind)>, StoreError> {
        t.check()?;
        let v = match dir {
            Direction::Deps => self.deps_of(id)?,
            Direction::Rdeps => self.rdeps_of(id)?,
        };
        Ok(v.into_iter().filter(|(_, k)| mask.contains(*k)).collect())
    }

    // -------------------------------------------------------------------------------------------- stats

    /// Plain counts.
    pub fn stats(&self) -> IndexCounts {
        let mut c = IndexCounts::default();
        let (mut targets, mut pkgs) = (0i64, 0i64);
        for b in &self.bases.list {
            targets += i64::from(b.n());
            pkgs += i64::from(b.n_pkgs());
            c.files += u64::from(b.n_files());
            c.hint_packages += u64::from(b.h.hint_packages);
            c.stale_packages += u64::from(b.h.stale_packages);
            c.failed_packages += u64::from(b.h.failed_packages);
            if !b.repo().is_empty() {
                c.external_repos += 1;
            }
        }
        targets += self.ov.target_delta;
        pkgs += self.ov.pkg_delta;
        c.files += self.ov.files.len() as u64;
        let mut fresh = 0u64;
        for p in self.ov.pkgs.values() {
            let old = p.base.and_then(|(bi, pid)| self.bases.get(bi).map(|b| b.row(pid).state()));
            let new = if p.is_deleted() { None } else { p.meta().map(|m| m.state).or(old) };
            for (s, sign) in [(old, -1i64), (new, 1)] {
                let slot = match s {
                    Some(PkgState::Hint) => &mut c.hint_packages,
                    Some(PkgState::Stale) => &mut c.stale_packages,
                    Some(PkgState::Failed) => &mut c.failed_packages,
                    _ => continue,
                };
                *slot = slot.saturating_add_signed(sign);
            }
            if !p.is_deleted() && p.generation > self.stale_gen {
                fresh += 1;
            }
        }
        c.targets = u64::try_from(targets.max(0)).unwrap_or(0);
        c.packages = u64::try_from(pkgs.max(0)).unwrap_or(0);
        if self.all_stale {
            c.stale_packages = c.packages.saturating_sub(fresh);
        }
        c.analysed_targets = self.aspect.live;
        c
    }

    // -------------------------------------------------------------------------------------------- iteration

    /// Runnable targets (run-config export input, top-k, S-16), in package order: tests and binaries by rule class,
    /// plus rules an aspect record promotes to executable (`executable_info`, v2.1 after a sync: `run //lib:words`
    /// of a custom rule). Promoted targets are found from flagged aspect locations, not by reading every record.
    pub fn iter_runnable(&self) -> impl Iterator<Item = TargetId> + '_ {
        let promoted: Arc<std::collections::HashSet<TargetId>> = Arc::new(
            self.aspect.promoted_labels().unwrap_or_default().iter().filter_map(|l| self.target_id(l)).collect(),
        );
        self.logical_pkgs().into_iter().flat_map(move |p| {
            let promoted = promoted.clone();
            self.pkg_targets(p).into_iter().filter(move |&t| {
                self.kind_flags(t).is_some_and(|(k, f)| {
                    f.has(TargetFlags::TEST)
                        || f.has(TargetFlags::EXECUTABLE)
                        || (!k.is_empty() && promoted.contains(&t))
                })
            })
        })
    }

    /// T2 scope as an iterator (no Vec of millions of labels; S-16): includes minus excludes, in package order.
    pub fn scope_iter<'a>(
        &'a self,
        patterns: &'a [gd_label::patterns::TargetPattern],
    ) -> impl Iterator<Item = TargetId> + 'a {
        let set = crate::graph::PatternSet::new(patterns);
        let pkgs = self.logical_pkgs();
        pkgs.into_iter().flat_map(move |p| {
            let key = self.pkg_key(p);
            let set = set.clone();
            let may = key.as_ref().is_some_and(|(r, k)| set.package_may_match(r, k));
            let ids = if may { self.pkg_targets(p) } else { Vec::new() };
            ids.into_iter().filter(move |&t| {
                key.as_ref().is_some_and(|(r, k)| {
                    self.kind_flags(t).is_some() && self.key_of(t).is_some_and(|(_, _, n)| set.matches(r, k, &n))
                })
            })
        })
    }

    /// Ids of visible targets (all bases + overlay), in package order.
    #[cfg(test)]
    pub(crate) fn all_targets(&self) -> impl Iterator<Item = TargetId> + '_ {
        self.logical_pkgs().into_iter().flat_map(move |p| self.pkg_targets(p))
    }

    /// Resident bytes of the bases (memory reports).
    pub fn resident_bytes(&self) -> usize {
        self.bases.list.iter().map(|b| b.resident_bytes()).sum()
    }

    /// Drops the shared block cache and this snapshot's editor memo (cold-cache measurements).
    pub fn clear_cache(&self) {
        self.cache.clear();
        if let Ok(mut m) = self.memo.inner.lock() {
            *m = MemoMaps::default();
        }
    }
}
