//! The in-memory overlay (§5.6.4): per-package replacements, patches and deletions on top of the bases, rebuilt on
//! open by replaying `overlay.log`. Global maps (file → targets, reverse-edge additions, overlay ext labels) are
//! sharded copy-on-write maps, so publishing a snapshot after an `apply` copies only the touched shards.

use crate::codec::{LogEntry, LogOp, PkgMeta, target_hash};
use crate::record::{edges_of, owned_files};
use crate::snapshot::Bases;
use crate::{PkgState, TargetRecord};
use gd_index::EdgeKind;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Overlay target ids: `OV_BIT | k`; overlay ext ids: `OV_EXT | k`; overlay-only package ids: `OV_BIT | k`.
pub(crate) const OV_BIT: u32 = 0x8000_0000;
pub(crate) const OV_EXT: u32 = 0xC000_0000;
pub(crate) const OV_MASK: u32 = 0x3FFF_FFFF;

const SHARDS: usize = 64;

/// A copy-on-write sharded hash map.
#[derive(Clone)]
pub(crate) struct CowMap<K, V> {
    shards: Vec<Arc<HashMap<K, V>>>,
}

impl<K: Hash + Eq + Clone, V: Clone> Default for CowMap<K, V> {
    fn default() -> Self {
        CowMap { shards: (0..SHARDS).map(|_| Arc::new(HashMap::new())).collect() }
    }
}

fn shard_of<Q: Hash + ?Sized>(k: &Q) -> usize {
    let mut h = DefaultHasher::new();
    k.hash(&mut h);
    usize::try_from(h.finish() % SHARDS as u64).unwrap_or(0)
}

impl<K: Hash + Eq + Clone, V: Clone> CowMap<K, V> {
    pub(crate) fn get<Q>(&self, k: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.shards.get(shard_of(k)).and_then(|s| s.get(k))
    }

    pub(crate) fn shard_mut(&mut self, k: &K) -> Option<&mut HashMap<K, V>> {
        self.shards.get_mut(shard_of(k)).map(Arc::make_mut)
    }

    pub(crate) fn len(&self) -> usize {
        self.shards.iter().map(|s| s.len()).sum()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.shards.iter().all(|s| s.is_empty())
    }
}

/// One overlay target.
#[derive(Debug, Clone)]
pub(crate) struct OvTarget {
    pub rec: TargetRecord,
    pub hash: u64,
    pub edges: Vec<(String, EdgeKind)>,
    pub files: Vec<String>,
}

impl OvTarget {
    pub(crate) fn new(repo: &str, pkg: &str, rec: TargetRecord) -> Self {
        OvTarget { hash: target_hash(&rec), edges: edges_of(&rec), files: owned_files(repo, pkg, &rec), rec }
    }
}

/// What the overlay says about one package.
#[derive(Debug, Clone)]
pub(crate) enum OvBody {
    /// The package is gone.
    Deleted,
    /// The package's targets are exactly these (sorted by name).
    Full { meta: PkgMeta, targets: Vec<OvTarget> },
    /// Upserts/removes on top of base package `(base, pid)` (S-6); `meta` replaces the package fields.
    Patch { meta: Option<PkgMeta>, upserts: Vec<OvTarget>, removes: BTreeSet<String>, base: (usize, u32) },
}

/// One overlay package.
#[derive(Debug, Clone)]
pub(crate) struct OvPkg {
    pub repo: String,
    pub pkg: String,
    pub body: OvBody,
    pub query_seq: u64,
    pub generation: u64,
    /// First overlay target id (`OV_BIT | id_base + i`).
    pub id_base: u32,
    /// Logical package id: the base package's global id, or `OV_BIT | k` for overlay-only packages.
    pub pkg_id: u32,
    /// The base package it overrides (global base index, package id).
    pub base: Option<(usize, u32)>,
    /// Targets of the base package (0 when none).
    pub base_n: u32,
    /// Visible targets of the logical package.
    pub visible: u32,
    /// Changed targets (compaction policy, S-6).
    pub changed: u64,
    /// Approximate memory.
    pub bytes: u64,
}

impl OvPkg {
    /// Overlay targets with their ids (Full targets or Patch upserts).
    pub(crate) fn targets(&self) -> &[OvTarget] {
        match &self.body {
            OvBody::Deleted => &[],
            OvBody::Full { targets, .. } => targets,
            OvBody::Patch { upserts, .. } => upserts,
        }
    }

    pub(crate) fn id_of(&self, i: usize) -> u32 {
        OV_BIT | (self.id_base + u32::try_from(i).unwrap_or(0))
    }

    pub(crate) fn find(&self, name: &str) -> Option<usize> {
        self.targets().binary_search_by(|t| t.rec.name.as_str().cmp(name)).ok()
    }

    /// Whether base target `name` of the overridden package stays visible.
    pub(crate) fn base_visible(&self, name: &str) -> bool {
        match &self.body {
            OvBody::Patch { upserts, removes, .. } => {
                !removes.contains(name) && upserts.binary_search_by(|t| t.rec.name.as_str().cmp(name)).is_err()
            }
            _ => false,
        }
    }

    pub(crate) fn meta(&self) -> Option<&PkgMeta> {
        match &self.body {
            OvBody::Full { meta, .. } => Some(meta),
            OvBody::Patch { meta, .. } => meta.as_ref(),
            OvBody::Deleted => None,
        }
    }

    pub(crate) fn is_deleted(&self) -> bool {
        matches!(self.body, OvBody::Deleted)
    }
}

/// The overlay of one snapshot.
#[derive(Clone, Default)]
pub(crate) struct Overlay {
    pub pkgs: BTreeMap<(String, String), Arc<OvPkg>>,
    /// `id_base` → package (packages with at least one overlay target).
    pub by_id: BTreeMap<u32, Arc<OvPkg>>,
    /// Overlay-only package ids → package.
    pub by_pkg_id: HashMap<u32, Arc<OvPkg>>,
    /// Base packages overridden: (base index, package id) → overlay package.
    pub base_override: HashMap<(usize, u32), Arc<OvPkg>>,
    /// File → overlay target ids.
    pub files: CowMap<String, Vec<u32>>,
    /// Destination label → overlay sources.
    pub rdeps_add: CowMap<String, Vec<(u32, EdgeKind)>>,
    /// Edge labels of overlay targets → overlay ext ids (used when nothing else defines the label).
    pub ext_ids: CowMap<String, u32>,
    pub ext_labels: CowMap<u32, String>,
    next_id: u32,
    next_ext: u32,
    next_pkg: u32,
    /// Σ changed targets / bytes of the live packages.
    pub changed: u64,
    pub bytes: u64,
    /// Σ (visible − base_n) and package count delta.
    pub target_delta: i64,
    pub pkg_delta: i64,
    /// Overlay targets (Full targets + patch upserts).
    pub ov_targets: u64,
}

impl std::fmt::Debug for Overlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Overlay").field("pkgs", &self.pkgs.len()).field("changed", &self.changed).finish()
    }
}

fn sorted_targets(repo: &str, pkg: &str, mut v: Vec<TargetRecord>, rules: &RuleLookup<'_>) -> Vec<OvTarget> {
    v.reverse();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v.dedup_by(|a, b| a.name == b.name);
    let own: BTreeSet<String> = v.iter().map(|t| t.name.clone()).collect();
    v.into_iter()
        .map(|t| {
            let hash = target_hash(&t);
            let mut o = OvTarget::new(repo, pkg, rules.srcs_to_edges(repo, pkg, &own, t));
            // The hash stays the query record's (S-6 diffs compare it with fresh query records).
            o.hash = hash;
            o
        })
        .collect()
}

/// Rules a `srcs` path may name while applying an overlay entry: the bases and the overlay's full packages.
pub(crate) struct RuleLookup<'a> {
    bases: &'a Bases,
    pkgs: &'a BTreeMap<(String, String), Arc<OvPkg>>,
}

impl RuleLookup<'_> {
    /// Whether `name` is a rule of package `(repo, pkg)`; `None` when no such package is known.
    fn rule_in(&self, repo: &str, pkg: &str, own_pkg: &str, own: &BTreeSet<String>, name: &str) -> Option<bool> {
        if pkg == own_pkg {
            return Some(own.contains(name));
        }
        if let Some(p) = self.pkgs.get(&(repo.to_string(), pkg.to_string())) {
            return match &p.body {
                OvBody::Deleted => None,
                OvBody::Full { targets, .. } => {
                    Some(targets.binary_search_by(|t| t.rec.name.as_str().cmp(name)).is_ok())
                }
                OvBody::Patch { upserts, removes, base: (bi, pid), .. } => Some(
                    upserts.binary_search_by(|t| t.rec.name.as_str().cmp(name)).is_ok()
                        || (!removes.contains(name)
                            && self.bases.list.get(*bi).and_then(|b| b.find_target(*pid, name)).is_some()),
                ),
            };
        }
        let (bi, pid) = self.bases.find_pkg(repo, pkg)?;
        Some(self.bases.list.get(bi).and_then(|b| b.find_target(pid, name)).is_some())
    }

    /// v2.1 `TargetIndex::from_query`: a `srcs` path that names a rule (of the target's own package or of the
    /// package the path lies in: the deepest known package above it) is an `Other` edge, not a file — as the base
    /// build's files pass decides.
    fn srcs_to_edges(&self, repo: &str, pkg: &str, own: &BTreeSet<String>, mut t: TargetRecord) -> TargetRecord {
        if t.srcs.is_empty() {
            return t;
        }
        let mut moved: Vec<(String, EdgeKind)> = Vec::new();
        t.srcs.retain(|s| {
            let mut split = s.len();
            loop {
                let (dir, name) = match s.get(..split).and_then(|p| p.rfind('/')) {
                    Some(i) => (s.get(..i).unwrap_or(""), s.get(i + 1..).unwrap_or("")),
                    None => ("", s.as_str()),
                };
                match self.rule_in(repo, dir, pkg, own, name) {
                    Some(true) => {
                        let label = crate::record::display(repo, dir, name);
                        if !moved.iter().any(|(l, _)| *l == label) && !t.deps.iter().any(|(l, _)| *l == label) {
                            moved.push((label, EdgeKind::Other));
                        }
                        return false;
                    }
                    Some(false) => return true,
                    None if dir.is_empty() => return true,
                    None => split = dir.len(),
                }
            }
        });
        if !moved.is_empty() {
            moved.append(&mut t.deps);
            t.deps = moved;
        }
        t
    }
}

fn default_meta(repo: &str, pkg: &str) -> PkgMeta {
    let _ = repo;
    let _ = pkg;
    PkgMeta { build_file: String::new(), build_hash: 0, state: PkgState::Ok, loads: Vec::new() }
}

impl Overlay {
    pub(crate) fn is_empty(&self) -> bool {
        self.pkgs.is_empty()
    }

    /// Applies one log entry (at generation `generation`, `bytes` = its encoded size).
    pub(crate) fn apply(&mut self, bases: &Bases, e: &LogEntry, generation: u64, bytes: u64) {
        let (repo, pkg) = e.op.key();
        let key = (repo.to_string(), pkg.to_string());
        let old = self.pkgs.get(&key).cloned();
        let base = bases.find_pkg(repo, pkg);
        let rules = RuleLookup { bases, pkgs: &self.pkgs };
        let body = match &e.op {
            LogOp::Replace(p) => {
                OvBody::Full { meta: PkgMeta::of(p), targets: sorted_targets(repo, pkg, p.targets.clone(), &rules) }
            }
            LogOp::Delete { .. } => OvBody::Deleted,
            LogOp::Patch { meta, upserts, removes, .. } => {
                let ups = sorted_targets(repo, pkg, upserts.clone(), &rules);
                let rem: BTreeSet<String> = removes.iter().cloned().collect();
                match old.as_ref().map(|o| &o.body) {
                    Some(OvBody::Full { meta: m0, targets }) => {
                        let mut map: BTreeMap<String, OvTarget> =
                            targets.iter().map(|t| (t.rec.name.clone(), t.clone())).collect();
                        for r in &rem {
                            map.remove(r);
                        }
                        for t in ups {
                            map.insert(t.rec.name.clone(), t);
                        }
                        OvBody::Full {
                            meta: meta.clone().unwrap_or_else(|| m0.clone()),
                            targets: map.into_values().collect(),
                        }
                    }
                    Some(OvBody::Deleted) => OvBody::Full {
                        meta: meta.clone().unwrap_or_else(|| default_meta(repo, pkg)),
                        targets: ups.into_iter().filter(|t| !rem.contains(&t.rec.name)).collect(),
                    },
                    Some(OvBody::Patch { meta: m0, upserts: u0, removes: r0, base: b0 }) => {
                        let mut map: BTreeMap<String, OvTarget> =
                            u0.iter().map(|t| (t.rec.name.clone(), t.clone())).collect();
                        let mut removes = r0.clone();
                        for r in &rem {
                            map.remove(r);
                            removes.insert(r.clone());
                        }
                        for t in ups {
                            removes.remove(&t.rec.name);
                            map.insert(t.rec.name.clone(), t);
                        }
                        OvBody::Patch {
                            meta: meta.clone().or_else(|| m0.clone()),
                            upserts: map.into_values().collect(),
                            removes,
                            base: *b0,
                        }
                    }
                    None => match base {
                        Some(b) => {
                            let removes: BTreeSet<String> = rem
                                .into_iter()
                                .filter(|r| ups.binary_search_by(|t| t.rec.name.as_str().cmp(r)).is_err())
                                .collect();
                            OvBody::Patch { meta: meta.clone(), upserts: ups, removes, base: b }
                        }
                        None => OvBody::Full {
                            meta: meta.clone().unwrap_or_else(|| default_meta(repo, pkg)),
                            targets: ups.into_iter().filter(|t| !rem.contains(&t.rec.name)).collect(),
                        },
                    },
                }
            }
        };
        if let Some(o) = &old {
            self.remove_contrib(o);
        }
        let base_n = base.map_or(0, |(bi, pid)| bases.list.get(bi).map_or(0, |b| b.row(pid).n_targets));
        let (visible, changed) = match &body {
            OvBody::Deleted => (0, u64::from(base_n)),
            OvBody::Full { targets, .. } => {
                (u32::try_from(targets.len()).unwrap_or(u32::MAX), targets.len() as u64 + u64::from(base_n))
            }
            OvBody::Patch { upserts, removes, base: (bi, pid), .. } => {
                let b = bases.list.get(*bi);
                let in_base = |n: &str| b.and_then(|b| b.find_target(*pid, n)).is_some();
                let hidden = upserts.iter().filter(|t| in_base(&t.rec.name)).count()
                    + removes.iter().filter(|r| in_base(r)).count();
                let vis = base_n as usize - hidden.min(base_n as usize) + upserts.len();
                (u32::try_from(vis).unwrap_or(u32::MAX), (upserts.len() + removes.len()) as u64)
            }
        };
        let n_ov = body_len(&body);
        let id_base = self.next_id;
        self.next_id += u32::try_from(n_ov).unwrap_or(0);
        let pkg_id = match (base, &old) {
            (Some((bi, pid)), _) => bases.global_pkg(bi, pid),
            (None, Some(o)) => o.pkg_id,
            (None, None) => {
                let k = self.next_pkg;
                self.next_pkg += 1;
                OV_BIT | k
            }
        };
        let p = Arc::new(OvPkg {
            repo: key.0.clone(),
            pkg: key.1.clone(),
            body,
            query_seq: e.query_seq,
            generation,
            id_base,
            pkg_id,
            base,
            base_n,
            visible,
            changed,
            bytes,
        });
        self.add_contrib(&p);
        self.pkgs.insert(key, p);
    }

    fn remove_contrib(&mut self, o: &Arc<OvPkg>) {
        self.changed = self.changed.saturating_sub(o.changed);
        self.bytes = self.bytes.saturating_sub(o.bytes);
        self.target_delta -= i64::from(o.visible) - i64::from(o.base_n);
        self.pkg_delta -= pkg_delta_of(o);
        self.ov_targets = self.ov_targets.saturating_sub(o.targets().len() as u64);
        // Packages without targets share their `id_base` with the next package: remove only o's own entries.
        if self.by_id.get(&o.id_base).is_some_and(|x| Arc::ptr_eq(x, o)) {
            self.by_id.remove(&o.id_base);
        }
        if o.pkg_id & OV_BIT != 0 && self.by_pkg_id.get(&o.pkg_id).is_some_and(|x| Arc::ptr_eq(x, o)) {
            self.by_pkg_id.remove(&o.pkg_id);
        }
        if let Some(b) = o.base
            && self.base_override.get(&b).is_some_and(|x| Arc::ptr_eq(x, o))
        {
            self.base_override.remove(&b);
        }
        for (i, t) in o.targets().iter().enumerate() {
            let id = o.id_of(i);
            for f in &t.files {
                if let Some(s) = self.files.shard_mut(f)
                    && let Some(v) = s.get_mut(f)
                {
                    v.retain(|&x| x != id);
                    if v.is_empty() {
                        s.remove(f);
                    }
                }
            }
            for (l, _) in &t.edges {
                if let Some(s) = self.rdeps_add.shard_mut(l)
                    && let Some(v) = s.get_mut(l)
                {
                    v.retain(|&(x, _)| x != id);
                    if v.is_empty() {
                        s.remove(l);
                    }
                }
            }
        }
    }

    fn add_contrib(&mut self, p: &Arc<OvPkg>) {
        self.changed += p.changed;
        self.bytes += p.bytes;
        self.target_delta += i64::from(p.visible) - i64::from(p.base_n);
        self.pkg_delta += pkg_delta_of(p);
        self.ov_targets += p.targets().len() as u64;
        if !p.targets().is_empty() {
            self.by_id.insert(p.id_base, p.clone());
        }
        if p.pkg_id & OV_BIT != 0 {
            self.by_pkg_id.insert(p.pkg_id, p.clone());
        }
        if let Some(b) = p.base {
            self.base_override.insert(b, p.clone());
        }
        for (i, t) in p.targets().iter().enumerate() {
            let id = p.id_of(i);
            for f in &t.files {
                if let Some(s) = self.files.shard_mut(f) {
                    let v = s.entry(f.clone()).or_default();
                    v.push(id);
                }
            }
            for (l, k) in &t.edges {
                if let Some(s) = self.rdeps_add.shard_mut(l) {
                    s.entry(l.clone()).or_default().push((id, *k));
                }
                if self.ext_ids.get(l.as_str()).is_none() {
                    let e = self.next_ext;
                    self.next_ext += 1;
                    if let Some(s) = self.ext_ids.shard_mut(l) {
                        s.insert(l.clone(), OV_EXT | e);
                    }
                    let key = OV_EXT | e;
                    if let Some(s) = self.ext_labels.shard_mut(&key) {
                        s.insert(key, l.clone());
                    }
                }
            }
        }
    }

    /// The overlay package owning overlay target id `id` and the index of the target in it.
    pub(crate) fn target(&self, id: u32) -> Option<(&Arc<OvPkg>, usize)> {
        let k = id & OV_MASK;
        let (_, p) = self.by_id.range(..=k).next_back()?;
        let i = usize::try_from(k - p.id_base).ok()?;
        (i < p.targets().len()).then_some((p, i))
    }

    /// `(changed targets, packages, bytes)` (compaction policy).
    pub(crate) fn pressure(&self) -> (u64, usize, u64) {
        (self.changed, self.pkgs.len(), self.bytes)
    }
}

fn body_len(b: &OvBody) -> usize {
    match b {
        OvBody::Deleted => 0,
        OvBody::Full { targets, .. } => targets.len(),
        OvBody::Patch { upserts, .. } => upserts.len(),
    }
}

fn pkg_delta_of(p: &OvPkg) -> i64 {
    match (&p.body, p.base.is_some()) {
        (OvBody::Deleted, true) => -1,
        (OvBody::Deleted, false) => 0,
        (_, true) => 0,
        (_, false) => 1,
    }
}
