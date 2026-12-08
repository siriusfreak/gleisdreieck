//! Graph reads (§5.6.6): executables of a file (v2.1 semantics), closures (S-2), target patterns for `scope_iter`,
//! and the `LoadGraph` the affected-packages rules use (§5.5.2).

use crate::overlay::OvBody;
use crate::snapshot::{Node, Snapshot, normalize_rel};
use crate::{CancelToken, PkgId, StoreError, TargetId};
use gd_index::{EdgeKind, TargetFlags};
use gd_label::{PackageSpec, Repo, TargetSpec};
use gd_sync::affected::{LoadGraph, Truncated};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Hasher of [`TargetId`] keys in the executables walk (an id is a `u32`; SipHash costs more than the rest of a
/// visit's map work, G3-3).
#[derive(Default, Clone, Copy)]
struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
        }
    }

    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

type IdBuild = std::hash::BuildHasherDefault<IdHasher>;
type IdMap<V> = HashMap<TargetId, V, IdBuild>;
type IdSet = HashSet<TargetId, IdBuild>;

/// Maximum nodes a `executables_for_file` traversal visits (§5.6.6).
pub(crate) const EXEC_VISIT_CAP: usize = 10_000;

/// One compiled target pattern.
#[derive(Debug, Clone)]
struct Pat {
    repo: String,
    pkg: String,
    recursive: bool,
    /// `None` = every target.
    name: Option<String>,
}

impl Pat {
    fn pkg_match(&self, repo: &str, pkg: &str) -> bool {
        self.repo == repo
            && if self.recursive {
                self.pkg.is_empty()
                    || pkg == self.pkg
                    || pkg.strip_prefix(self.pkg.as_str()).is_some_and(|r| r.starts_with('/'))
            } else {
                pkg == self.pkg
            }
    }

    fn matches(&self, repo: &str, pkg: &str, name: &str) -> bool {
        self.pkg_match(repo, pkg) && self.name.as_deref().is_none_or(|n| n == name)
    }
}

/// Project-view target patterns: union of includes minus union of excludes (HG writes includes first).
#[derive(Debug, Clone, Default)]
pub(crate) struct PatternSet {
    inc: Vec<Pat>,
    exc: Vec<Pat>,
}

impl PatternSet {
    pub(crate) fn new(patterns: &[gd_label::patterns::TargetPattern]) -> Self {
        let mut s = PatternSet::default();
        for p in patterns {
            let Ok(l) = gd_label::parse(&p.text) else { continue };
            let repo = match &l.repo {
                None | Some(Repo::Main) => String::new(),
                Some(Repo::Apparent(r) | Repo::Canonical(r)) => r.clone(),
            };
            let (segs, recursive) = match &l.package {
                PackageSpec::Exact(s) => (s, false),
                PackageSpec::Recursive(s) => (s, true),
            };
            let pkg = segs.join("/");
            let name = match &l.target {
                TargetSpec::Single(n) => Some(n.clone()),
                TargetSpec::AllRules | TargetSpec::AllTargets => None,
                TargetSpec::Implicit if recursive => None,
                TargetSpec::Implicit => Some(segs.last().cloned().unwrap_or_default()),
            };
            let pat = Pat { repo, pkg, recursive, name };
            if p.exclude { s.exc.push(pat) } else { s.inc.push(pat) }
        }
        s
    }

    pub(crate) fn package_may_match(&self, repo: &str, pkg: &str) -> bool {
        self.inc.iter().any(|p| p.pkg_match(repo, pkg))
    }

    pub(crate) fn matches(&self, repo: &str, pkg: &str, name: &str) -> bool {
        self.inc.iter().any(|p| p.matches(repo, pkg, name)) && !self.exc.iter().any(|p| p.matches(repo, pkg, name))
    }
}

/// Edge kinds the IDE aspect propagates along (closures, S-2).
fn aspect_edge(k: EdgeKind) -> bool {
    matches!(k, EdgeKind::Compile | EdgeKind::Runtime | EdgeKind::Exports)
}

/// One root's project-view scope as a bitset over [`TargetId`], per generation (§5.6.6 `IN_SCOPE`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScopeBits {
    pub(crate) generation: u64,
    pub(crate) base: Vec<u64>,
    pub(crate) overlay: HashSet<u32>,
}

impl ScopeBits {
    /// Whether `id` is in scope.
    pub fn contains(&self, id: TargetId) -> bool {
        if id.0 & crate::overlay::OV_BIT != 0 {
            return self.overlay.contains(&id.0);
        }
        self.base.get((id.0 / 64) as usize).is_some_and(|w| w & (1u64 << (id.0 % 64)) != 0)
    }

    /// The generation the bits were computed on.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Number of targets in scope.
    pub fn len(&self) -> usize {
        self.base.iter().map(|w| w.count_ones() as usize).sum::<usize>() + self.overlay.len()
    }

    /// Whether nothing is in scope.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Snapshot {
    fn runnable(&self, id: TargetId) -> bool {
        self.kind_flags(id)
            .is_some_and(|(k, f)| !k.is_empty() && (f.has(TargetFlags::TEST) || f.has(TargetFlags::EXECUTABLE)))
    }

    /// Logical package of a target (patched/replaced overlay packages keep their base package id).
    pub(crate) fn pkg_of(&self, id: TargetId) -> Option<PkgId> {
        Some(match self.node(id)? {
            Node::Base { b, bi, t } => PkgId(self.bases.global_pkg(bi, b.trow(t).pkg)),
            Node::Ov { p, .. } => PkgId(p.pkg_id),
            _ => return None,
        })
    }

    /// v2.1 dependents: targets depending on `id` (any edge but `data`), without `id` itself, sorted by label.
    fn dependents(&self, id: TargetId) -> Result<Vec<TargetId>, StoreError> {
        let mut v: Vec<TargetId> = Vec::new();
        let mut seen = IdSet::default();
        for (s, k) in self.rdeps_with(id, true)? {
            if k == EdgeKind::Data || s == id || !seen.insert(s) || !self.is_target(s) || !self.has_label(s) {
                continue;
            }
            v.push(s);
        }
        // Sorted as `(label, id)` pairs; labels are built only when there is an order to decide.
        if v.len() > 1 {
            v.sort_by_cached_key(|&s| (self.label(s).unwrap_or_default(), s));
        }
        Ok(v)
    }

    fn sort_by_label(&self, v: &mut [TargetId]) {
        if v.len() > 1 {
            v.sort_by_cached_key(|&i| self.label(i).unwrap_or_default());
        }
    }

    /// HG `getExecutableTargetsForFile` (v2.1 `TargetIndex::executables_for_file`): the runnable owners of the file;
    /// when there are none, the executables depending on its owners (same-package runnable direct dependents first,
    /// else transitively), at most `limit`; the traversal visits at most 10 000 nodes.
    pub fn executables_for_file(
        &self,
        ws_rel: &str,
        limit: usize,
        t: &CancelToken,
    ) -> Result<Vec<TargetId>, StoreError> {
        let owners = self.owners(&normalize_rel(ws_rel), t)?;
        if let Some(v) = self.memo.executables(limit, &owners) {
            return Ok(v);
        }
        let v = self.executables_of_owners(&owners, limit, t)?;
        self.memo.put_executables(limit, &owners, &v);
        Ok(v)
    }

    fn executables_of_owners(
        &self,
        owners: &[TargetId],
        limit: usize,
        t: &CancelToken,
    ) -> Result<Vec<TargetId>, StoreError> {
        let direct: Vec<TargetId> = owners.iter().copied().filter(|&o| self.runnable(o)).collect();
        if !direct.is_empty() {
            return Ok(direct);
        }
        let mut memo: IdMap<Vec<TargetId>> = IdMap::default();
        let mut deps_cache: IdMap<Vec<TargetId>> = IdMap::default();
        let mut visits = 0usize;
        let mut acc: Vec<TargetId> = Vec::new();
        for &o in owners {
            let exec = self.executables_of(o, &mut memo, &mut deps_cache, &mut visits, limit, t)?;
            add_distinct(&mut acc, &exec, limit);
        }
        Ok(acc)
    }

    fn dependents_cached(
        &self,
        i: TargetId,
        cache: &mut IdMap<Vec<TargetId>>,
        visits: &mut usize,
        tok: &CancelToken,
    ) -> Result<Vec<TargetId>, StoreError> {
        if let Some(v) = cache.get(&i) {
            return Ok(v.clone());
        }
        *visits += 1;
        if (*visits).is_multiple_of(256) {
            tok.check()?;
        }
        let v = if *visits > EXEC_VISIT_CAP { Vec::new() } else { self.dependents(i)? };
        cache.insert(i, v.clone());
        Ok(v)
    }

    /// `Some(result)` when `i` is decided without descending (runnable itself, no dependents, or same-package runnable
    /// dependents), `None` = descend.
    fn enter(
        &self,
        i: TargetId,
        cache: &mut IdMap<Vec<TargetId>>,
        visits: &mut usize,
        tok: &CancelToken,
    ) -> Result<Option<Vec<TargetId>>, StoreError> {
        if self.runnable(i) {
            return Ok(Some(vec![i]));
        }
        let ds = self.dependents_cached(i, cache, visits, tok)?;
        if ds.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let pkg = self.pkg_of(i);
        let same: Vec<TargetId> = ds.iter().copied().filter(|&d| self.runnable(d) && self.pkg_of(d) == pkg).collect();
        Ok(if same.is_empty() { None } else { Some(same) })
    }

    /// Port of `TargetIndex::executables_of` (iterative, memoised, cycles cut).
    fn executables_of(
        &self,
        start: TargetId,
        memo: &mut IdMap<Vec<TargetId>>,
        cache: &mut IdMap<Vec<TargetId>>,
        visits: &mut usize,
        cap: usize,
        tok: &CancelToken,
    ) -> Result<Vec<TargetId>, StoreError> {
        struct Frame {
            node: TargetId,
            next: usize,
            acc: Vec<TargetId>,
        }
        if let Some(r) = memo.get(&start) {
            return Ok(r.clone());
        }
        if let Some(mut v) = self.enter(start, cache, visits, tok)? {
            self.sort_by_label(&mut v);
            memo.insert(start, v.clone());
            return Ok(v);
        }
        let mut on_stack: IdSet = IdSet::default();
        on_stack.insert(start);
        let mut stack = vec![Frame { node: start, next: 0, acc: Vec::new() }];
        while let Some(top) = stack.last() {
            let (node, next, full) = (top.node, top.next, top.acc.len() >= cap);
            let child = if full { None } else { cache.get(&node).and_then(|ds| ds.get(next).copied()) };
            let Some(child) = child else {
                let Some(f) = stack.pop() else { break };
                on_stack.remove(&f.node);
                let mut res = f.acc;
                self.sort_by_label(&mut res);
                memo.insert(f.node, res.clone());
                match stack.last_mut() {
                    Some(parent) => add_distinct(&mut parent.acc, &res, cap),
                    None => return Ok(res),
                }
                continue;
            };
            if let Some(top) = stack.last_mut() {
                top.next += 1;
            }
            if let Some(r) = memo.get(&child).cloned() {
                if let Some(top) = stack.last_mut() {
                    add_distinct(&mut top.acc, &r, cap);
                }
                continue;
            }
            if on_stack.contains(&child) {
                continue;
            }
            match self.enter(child, cache, visits, tok)? {
                Some(mut v) => {
                    self.sort_by_label(&mut v);
                    if let Some(top) = stack.last_mut() {
                        add_distinct(&mut top.acc, &v, cap);
                    }
                    memo.insert(child, v);
                }
                None => {
                    on_stack.insert(child);
                    stack.push(Frame { node: child, next: 0, acc: Vec::new() });
                }
            }
        }
        Ok(memo.get(&start).cloned().unwrap_or_default())
    }

    /// Size of the dependency closure of `roots` (roots included; edges the aspect propagates along), BFS with an
    /// optional depth limit; `(count, capped)` — stops as soon as the count exceeds `cap`.
    pub fn closure_size(
        &self,
        roots: &[TargetId],
        depth: Option<u32>,
        cap: u64,
        t: &CancelToken,
    ) -> Result<(u64, bool), StoreError> {
        let mut visited: HashSet<TargetId> = HashSet::new();
        let mut frontier: Vec<TargetId> = Vec::new();
        for &r in roots {
            if visited.insert(r) {
                frontier.push(r);
            }
        }
        if visited.len() as u64 > cap {
            return Ok((visited.len() as u64, true));
        }
        let mut level = 0u32;
        let mut steps = 0u64;
        while !frontier.is_empty() && depth.is_none_or(|d| level < d) {
            let mut next = Vec::new();
            for n in frontier {
                steps += 1;
                if steps.is_multiple_of(4096) {
                    t.check()?;
                }
                for (d, k) in self.deps_of(n)? {
                    if aspect_edge(k) && visited.insert(d) {
                        if visited.len() as u64 > cap {
                            return Ok((visited.len() as u64, true));
                        }
                        next.push(d);
                    }
                }
            }
            frontier = next;
            level += 1;
        }
        Ok((visited.len() as u64, false))
    }

    /// Dependency closure of `roots` in topological order (dependencies first; T2 shard order), targets only, at
    /// most `cap` nodes visited.
    pub fn closure_topo(&self, roots: &[TargetId], cap: u64, t: &CancelToken) -> Result<Vec<TargetId>, StoreError> {
        let mut visited: HashSet<TargetId> = HashSet::new();
        let mut out = Vec::new();
        let mut steps = 0u64;
        for &r in roots {
            if !visited.insert(r) {
                continue;
            }
            let mut stack: Vec<(TargetId, Vec<TargetId>, usize)> = vec![(r, self.aspect_deps(r)?, 0)];
            while let Some((node, deps, i)) = stack.last_mut() {
                steps += 1;
                if steps.is_multiple_of(4096) {
                    t.check()?;
                }
                if let Some(&d) = deps.get(*i) {
                    *i += 1;
                    if (visited.len() as u64) < cap && visited.insert(d) {
                        let dd = self.aspect_deps(d)?;
                        stack.push((d, dd, 0));
                    }
                    continue;
                }
                let n = *node;
                stack.pop();
                if self.is_target(n) {
                    out.push(n);
                }
            }
            if visited.len() as u64 >= cap {
                break;
            }
        }
        Ok(out)
    }

    fn aspect_deps(&self, id: TargetId) -> Result<Vec<TargetId>, StoreError> {
        let mut v: Vec<TargetId> =
            self.deps_of(id)?.into_iter().filter(|(_, k)| aspect_edge(*k)).map(|(d, _)| d).collect();
        v.dedup();
        Ok(v)
    }

    /// The project-view scope bits of `patterns` (`IN_SCOPE`, cached per generation by the daemon).
    pub fn scope_bits(&self, patterns: &[gd_label::patterns::TargetPattern]) -> ScopeBits {
        let mut bits = ScopeBits { generation: self.generation, ..ScopeBits::default() };
        for t in self.scope_iter(patterns) {
            if t.0 & crate::overlay::OV_BIT != 0 {
                bits.overlay.insert(t.0);
            } else {
                let w = (t.0 / 64) as usize;
                if bits.base.len() <= w {
                    bits.base.resize(w + 1, 0);
                }
                if let Some(x) = bits.base.get_mut(w) {
                    *x |= 1u64 << (t.0 % 64);
                }
            }
        }
        bits
    }

    // -------------------------------------------------------------------------------------------- load graph

    fn main_pkg_exists(&self, pkg: &str) -> bool {
        self.package("", pkg).is_some()
    }

    /// Reverse load closure (`.bzl` labels) of `bzl` over the main base's `.bzl` → `.bzl` edges.
    fn bzl_closure(&self, bzl: &str) -> (BTreeSet<String>, Vec<u32>) {
        let mut labels = BTreeSet::from([bzl.to_string()]);
        let mut ids = Vec::new();
        let Some((_, b)) = self.main() else { return (labels, ids) };
        let np = b.n_pkgs();
        let Some(start) = b.find_bzl(bzl) else { return (labels, ids) };
        let mut seen = HashSet::from([start]);
        let mut frontier = vec![start];
        while let Some(x) = frontier.pop() {
            ids.push(x);
            for &l in b.bzl_loaders(x) {
                if l >= np {
                    let y = l - np;
                    if seen.insert(y) {
                        if let Some(s) = b.bzl_list().get(y as usize) {
                            labels.insert(s.clone());
                        }
                        frontier.push(y);
                    }
                }
            }
        }
        (labels, ids)
    }

    /// The `.bzl` label of a label or workspace-relative path (`tools/defs.bzl` → `//tools:defs.bzl` when `tools`
    /// is a package).
    fn bzl_label(&self, bzl: &str) -> String {
        if bzl.contains("//") || bzl.starts_with(':') {
            return gd_index::display_label(bzl);
        }
        let path = normalize_rel(bzl);
        let known = |l: &str| self.main().is_some_and(|(_, b)| b.find_bzl(l).is_some());
        let mut split = path.len();
        while let Some(i) = path.get(..split).and_then(|p| p.rfind('/')) {
            let (dir, file) = (path.get(..i).unwrap_or(""), path.get(i + 1..).unwrap_or(""));
            let label = format!("//{dir}:{file}");
            if known(&label) || self.main_pkg_exists(dir) {
                return label;
            }
            split = i;
        }
        format!("//:{path}")
    }
}

fn add_distinct(acc: &mut Vec<TargetId>, items: &[TargetId], cap: usize) {
    for &i in items {
        if acc.len() >= cap {
            break;
        }
        if !acc.contains(&i) {
            acc.push(i);
        }
    }
}

fn bounded(found: BTreeSet<String>, limit: usize) -> Result<Vec<String>, Truncated> {
    if found.len() > limit { Err(Truncated { at_least: found.len() }) } else { Ok(found.into_iter().collect()) }
}

impl LoadGraph for Snapshot {
    fn package_of_build_file(&self, path: &str) -> Option<String> {
        let p = normalize_rel(path);
        let (dir, file) = match p.rsplit_once('/') {
            Some((d, f)) => (d.to_string(), f),
            None => (String::new(), p.as_str()),
        };
        if file != "BUILD" && file != "BUILD.bazel" {
            return None;
        }
        let pkg = self.package("", &dir)?;
        let bf = self.pkg_meta(pkg).map(|m| m.build_file).unwrap_or_default();
        (bf.is_empty() || bf == p).then_some(dir)
    }

    fn parent_package(&self, dir: &str) -> Option<String> {
        let mut d = dir.trim_end_matches('/');
        while !d.is_empty() {
            d = d.rsplit_once('/').map_or("", |(parent, _)| parent);
            if self.main_pkg_exists(d) {
                return Some(d.to_string());
            }
        }
        None
    }

    fn packages_loading(&self, bzl: &str, limit: usize) -> Result<Vec<String>, Truncated> {
        let label = self.bzl_label(bzl);
        let (labels, ids) = self.bzl_closure(&label);
        let mut found: BTreeSet<String> = BTreeSet::new();
        if let Some((bi, b)) = self.main() {
            let np = b.n_pkgs();
            for &x in &ids {
                for &l in b.bzl_loaders(x) {
                    if l < np
                        && self.ov.base_override.get(&(bi, l)).is_none_or(|p| p.meta().is_none() && !p.is_deleted())
                    {
                        found.insert(b.pkg_path(l).to_string());
                        if found.len() > limit {
                            return Err(Truncated { at_least: found.len() });
                        }
                    }
                }
            }
        }
        for p in self.ov.pkgs.values().filter(|p| p.repo.is_empty() && !p.is_deleted()) {
            if let Some(m) = p.meta()
                && m.loads.iter().any(|l| labels.contains(&gd_index::display_label(l)))
            {
                found.insert(p.pkg.clone());
            }
        }
        bounded(found, limit)
    }

    fn packages_using_repo(&self, repo: &str, limit: usize) -> Result<Vec<String>, Truncated> {
        let repo = repo.trim_start_matches('@');
        let mut found: BTreeSet<String> = BTreeSet::new();
        let prefixes = [format!("@@{repo}//"), format!("@{repo}//")];
        let is_repo_label = |l: &str| prefixes.iter().any(|p| l.starts_with(p.as_str()));
        if let Some((bi, b)) = self.main() {
            for bzl in b.bzl_list().iter().filter(|l| is_repo_label(l)) {
                for p in self.packages_loading(bzl, limit)? {
                    found.insert(p);
                }
            }
            for e in b.ext_of_repo(repo) {
                for (s, _) in b.rdeps(e).unwrap_or_default() {
                    if self.base_visible(b, bi, s) {
                        found.insert(b.pkg_path(b.trow(s).pkg).to_string());
                        if found.len() > limit {
                            return Err(Truncated { at_least: found.len() });
                        }
                    }
                }
            }
        }
        for p in self.ov.pkgs.values().filter(|p| p.repo.is_empty() && !p.is_deleted()) {
            let uses_load = p.meta().is_some_and(|m| m.loads.iter().any(|l| is_repo_label(l)));
            let uses_dep = match &p.body {
                OvBody::Full { targets, .. } | OvBody::Patch { upserts: targets, .. } => {
                    targets.iter().any(|t| t.edges.iter().any(|(l, _)| is_repo_label(l)))
                }
                OvBody::Deleted => false,
            };
            if uses_load || uses_dep {
                found.insert(p.pkg.clone());
            }
        }
        bounded(found, limit)
    }

    fn package_count(&self) -> usize {
        let base = self.main().map_or(0, |(_, b)| b.n_pkgs() as usize);
        let delta: i64 = self
            .ov
            .pkgs
            .values()
            .filter(|p| p.repo.is_empty())
            .map(|p| match (p.is_deleted(), p.base.is_some()) {
                (true, true) => -1,
                (false, false) => 1,
                _ => 0,
            })
            .sum();
        usize::try_from((base as i64 + delta).max(0)).unwrap_or(0)
    }
}
