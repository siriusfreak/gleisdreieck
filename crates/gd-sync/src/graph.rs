//! Target graph over reduced infos (WP8b).
//!
//! Port of HG `WorkspaceTargetGraphBuilder`/`WorkspaceTargetGraphImpl.findAllTargetsAtDepth`
//! (`intellij.bazel.backend/.../sync/workspace/snapshot/WorkspaceTargetGraph.kt`) and `ExecutableTargetsComputer`.
//! The graph is keyed by label: HG's "relaxed" expansion (match deps by label and configuration, ignore aspect ids)
//! is the only mode, and the infos of one label in several configurations (target + exec, or two output
//! directories, fixtures/recorded/VERIFICATION.md) are merged into one summary.

use crate::reduce::{self, InfoSummary};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

/// key → InfoSummary, reverse deps.
///
/// Memory layout (D12): the summaries in one `Vec` sorted by label (lookups by binary search, no second copy of the
/// labels) and reverse edges as indices.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TargetGraph {
    /// Sorted by label, labels unique.
    targets: Vec<reduce::InfoSummary>,
    /// Forward edges in CSR form: the deps of target `i` are `fwd[fwd_off[i]..fwd_off[i + 1]]`, each
    /// `index << 1 | compile` (compile = compile or exported compile dep), resolved once, unique per target.
    fwd_off: Vec<u32>,
    fwd: Vec<u32>,
    /// Reverse edges in CSR form: the dependents of `i` (sorted, unique, any dep kind).
    rev_off: Vec<u32>,
    rev: Vec<u32>,
    /// Root labels present in the graph (sorted, unique).
    roots: Vec<String>,
}

/// Where the root targets of a sync come from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Roots {
    /// TargetCompleted labels. (The `Query` variant was cut with A10b by WP0.5.)
    Bep(Vec<String>),
}

/// A main-repository label in a `<prefix>.bazelbsp` package (the materialised aspect, e.g. the BEP root
/// `//.bazelbsp/config:module_container`).
fn is_aspect_label(label: &str) -> bool {
    let Some(rest) = label.strip_prefix("//") else { return false };
    let pkg = rest.split_once(':').map_or(rest, |(p, _)| p);
    pkg.split('/').any(|seg| seg == crate::aspect::DIR_NAME)
}

/// `//a/b:c` → `//a/b`, `@@r//a:c` → `@@r//a`.
fn package_of(label: &str) -> &str {
    label.rsplit_once(':').map_or(label, |(p, _)| p)
}

/// An output of an exec configuration (`bazel-out/<cpu>-opt-exec-<hash>/…`).
fn is_exec_path(path: &str) -> bool {
    path.split_once("bazel-out/").and_then(|(_, rest)| rest.split('/').next()).is_some_and(|cfg| cfg.contains("-exec"))
}

/// Heuristic for "this info was produced in an exec configuration": one of its generated files or jars lives in an
/// exec output directory. Infos without outputs cannot be told apart (and then do not differ in what matters).
fn is_exec_like(s: &InfoSummary) -> bool {
    let src = s.srcs.iter().any(|p| matches!(p, crate::paths::Place::Output(a) if is_exec_path(a)));
    let jar = s.jvm.as_ref().is_some_and(|j| {
        j.jars
            .iter()
            .chain(&j.generated_jars)
            .any(|t| [&t.class_jar, &t.interface_jar, &t.source_jar].into_iter().flatten().any(|a| is_exec_path(a)))
    });
    src || jar
}

fn fill<T>(slot: &mut Option<T>, other: Option<T>) {
    if slot.is_none() {
        *slot = other;
    }
}

fn fill_vec<T>(slot: &mut Vec<T>, other: Vec<T>) {
    if slot.is_empty() {
        *slot = other;
    }
}

/// Merges two summaries of the same label. The target-configuration one is primary (its scalar fields win); deps
/// and sources are united, missing parts are filled from the other one.
fn merge_same_label(existing: &mut InfoSummary, new: InfoSummary) {
    let (mut primary, other) = if is_exec_like(existing) && !is_exec_like(&new) {
        (new, std::mem::take(existing))
    } else {
        (std::mem::take(existing), new)
    };
    let mut seen: HashSet<(String, reduce::DepKind)> = primary.deps.iter().map(|d| (d.label.clone(), d.kind)).collect();
    for d in other.deps {
        if seen.insert((d.label.clone(), d.kind)) {
            primary.deps.push(d);
        }
    }
    let have: HashSet<crate::paths::Place> = primary.srcs.iter().cloned().collect();
    primary.srcs.extend(other.srcs.into_iter().filter(|s| !have.contains(s)));
    if primary.kind.is_empty() {
        primary.kind = other.kind;
    }
    fill(&mut primary.build_file, other.build_file);
    fill_vec(&mut primary.tags, other.tags);
    primary.testonly |= other.testonly;
    primary.executable |= other.executable;
    fill(&mut primary.generator_name, other.generator_name);
    match (&mut primary.jvm, other.jvm) {
        (Some(p), Some(o)) => {
            fill(&mut p.main_class, o.main_class);
            fill(&mut p.test_class, o.test_class);
            fill_vec(&mut p.jars, o.jars);
            fill_vec(&mut p.generated_jars, o.generated_jars);
            fill_vec(&mut p.javac_opts, o.javac_opts);
            fill(&mut p.jdk_home, o.jdk_home);
            p.kotlin |= o.kotlin;
        }
        (slot @ None, o) => *slot = o,
        _ => {}
    }
    match (&mut primary.python, other.python) {
        (Some(p), Some(o)) => {
            fill_vec(&mut p.imports, o.imports);
            fill(&mut p.main_file, o.main_file);
            fill(&mut p.interpreter, o.interpreter);
            fill_vec(&mut p.generated_sources, o.generated_sources);
        }
        (slot @ None, o) => *slot = o,
        _ => {}
    }
    match (&mut primary.go, other.go) {
        (Some(p), Some(o)) => {
            fill(&mut p.importpath, o.importpath);
            fill_vec(&mut p.embed, o.embed);
            fill(&mut p.goroot, o.goroot);
        }
        (slot @ None, o) => *slot = o,
        _ => {}
    }
    *existing = primary;
}

/// Stable sort by label using O(n) indices of extra memory (a merge sort of the summaries themselves would
/// allocate a buffer of n/2 summaries).
fn sort_by_label_in_place(targets: &mut [InfoSummary]) {
    let label = |i: usize| targets.get(i).map_or("", |t| t.label.as_str());
    let mut perm: Vec<usize> = (0..targets.len()).collect();
    perm.sort_by(|&a, &b| label(a).cmp(label(b)));
    // Apply `new[i] = old[perm[i]]` cycle by cycle; a placed position gets `perm[i] = i`.
    for start in 0..perm.len() {
        let mut cur = start;
        while let Some(next) = perm.get(cur).copied() {
            if let Some(p) = perm.get_mut(cur) {
                *p = cur;
            }
            if next == start || next == cur {
                break;
            }
            targets.swap(cur, next);
            cur = next;
        }
    }
}

impl TargetGraph {
    /// Builds the graph: labels normalised to display form, `//<prefix>.bazelbsp` targets (and edges to them)
    /// dropped, infos of the same label merged, roots restricted to labels with an info. A target generated by a
    /// macro whose name is a root without an info of its own (an alias root, HG BAZEL-3048) becomes a root itself.
    pub fn new(summaries: Vec<reduce::InfoSummary>, roots: Roots) -> Self {
        let mut targets = summaries;
        targets.retain_mut(|s| {
            if s.label.starts_with("@@//")
                || s.label.starts_with("@//")
                || !s.label.contains(':')
                || s.label.trim() != s.label
            {
                s.label = gd_index::display_label(&s.label);
            }
            if s.label.is_empty() || is_aspect_label(&s.label) {
                return false;
            }
            s.deps.retain(|d| !is_aspect_label(&d.label));
            true
        });
        // Stable (infos of one label keep their input order for `merge_same_label`) and without a second buffer of
        // summaries: sort a permutation, then apply it in place.
        sort_by_label_in_place(&mut targets);
        targets.dedup_by(|later, kept| {
            if later.label == kept.label {
                merge_same_label(kept, std::mem::take(later));
                true
            } else {
                false
            }
        });
        targets.shrink_to_fit();

        let mut g = TargetGraph { targets, ..TargetGraph::default() };
        let Roots::Bep(root_labels) = roots;
        let mut root_labels: Vec<String> =
            root_labels
                .into_iter()
                .map(|l| {
                    if l.starts_with('/') && l.contains(':') && l.trim() == l { l } else { gd_index::display_label(&l) }
                })
                .filter(|l| !l.is_empty() && !is_aspect_label(l))
                .collect();
        root_labels.sort_unstable();
        root_labels.dedup();
        // Roots without an info of their own (aliases, test suites, …): candidates for the macro link below.
        let (mut root_set, missing): (Vec<String>, Vec<String>) =
            root_labels.into_iter().partition(|l| g.index_of(l).is_some());
        if !missing.is_empty() {
            for t in &g.targets {
                let Some(gen_name) = &t.generator_name else { continue };
                let generator = format!("{}:{gen_name}", package_of(&t.label));
                if missing.binary_search(&generator).is_ok() {
                    root_set.push(t.label.clone());
                }
            }
            root_set.sort_unstable();
            root_set.dedup();
        }
        g.roots = root_set;
        g.build_edges();
        g
    }

    /// Resolves every dep label once (binary search) into the CSR edge arrays. Graphs above `u32::MAX >> 1` targets
    /// are not supported (edges beyond are dropped).
    fn build_edges(&mut self) {
        let n = self.targets.len();
        let mut fwd_off: Vec<u32> = Vec::with_capacity(n + 1);
        let mut fwd: Vec<u32> = Vec::new();
        let mut counts: Vec<u32> = vec![0; n];
        let mut mine: Vec<u32> = Vec::new();
        // Temporary label → index map (hashing is ~3× faster than binary search over long common prefixes).
        let by_label: HashMap<&str, u32> = self
            .targets
            .iter()
            .enumerate()
            .filter_map(|(i, t)| u32::try_from(i).ok().filter(|i| *i <= (u32::MAX >> 1)).map(|i| (t.label.as_str(), i)))
            .collect();
        fwd_off.push(0);
        for (i, t) in self.targets.iter().enumerate() {
            mine.clear();
            for d in &t.deps {
                let Some(&j32) = by_label.get(d.label.as_str()) else { continue };
                if j32 as usize == i {
                    continue;
                }
                mine.push(j32 << 1 | u32::from(d.kind.is_compile()));
            }
            // Unique per target; an edge is "compile" when any of its dep entries is.
            mine.sort_unstable();
            mine.dedup_by(|later, kept| {
                let same = *later >> 1 == *kept >> 1;
                if same {
                    *kept |= *later & 1;
                }
                same
            });
            for &e in &mine {
                if let Some(c) = counts.get_mut((e >> 1) as usize) {
                    *c += 1;
                }
            }
            fwd.extend_from_slice(&mine);
            fwd_off.push(u32::try_from(fwd.len()).unwrap_or(u32::MAX));
        }
        drop(by_label);
        // Reverse edges by counting sort; filling in source order keeps each list sorted.
        let mut rev_off: Vec<u32> = Vec::with_capacity(n + 1);
        let mut acc = 0u32;
        rev_off.push(0);
        for c in &counts {
            acc = acc.saturating_add(*c);
            rev_off.push(acc);
        }
        let mut rev: Vec<u32> = vec![0; fwd.len()];
        let mut fill: Vec<u32> = rev_off.iter().take(n).copied().collect();
        for i in 0..n {
            let (a, b) = (fwd_off.get(i).copied().unwrap_or(0), fwd_off.get(i + 1).copied().unwrap_or(0));
            for e in fwd.get(a as usize..b as usize).unwrap_or_default() {
                if let Some(pos) = fill.get_mut((e >> 1) as usize)
                    && let Some(slot) = rev.get_mut(*pos as usize)
                {
                    *slot = u32::try_from(i).unwrap_or(u32::MAX);
                    *pos += 1;
                }
            }
        }
        fwd.shrink_to_fit();
        self.fwd_off = fwd_off;
        self.fwd = fwd;
        self.rev_off = rev_off;
        self.rev = rev;
    }

    /// The `k`-th dependent of target `i`.
    fn dependent_at(&self, i: usize, k: usize) -> Option<usize> {
        let a = self.rev_off.get(i).copied()? as usize;
        let b = self.rev_off.get(i + 1).copied()? as usize;
        if a + k >= b {
            return None;
        }
        self.rev.get(a + k).map(|&j| j as usize)
    }

    /// Resolved deps of target `i`: `(index, compile)`.
    fn successors(&self, i: usize) -> impl Iterator<Item = (usize, bool)> + '_ {
        let (a, b) = (self.fwd_off.get(i).copied().unwrap_or(0), self.fwd_off.get(i + 1).copied().unwrap_or(0));
        self.fwd.get(a as usize..b as usize).unwrap_or_default().iter().map(|e| ((e >> 1) as usize, e & 1 == 1))
    }

    fn index_of(&self, label: &str) -> Option<usize> {
        self.targets.binary_search_by(|t| t.label.as_str().cmp(label)).ok()
    }

    fn label_at(&self, i: usize) -> &str {
        self.targets.get(i).map_or("", |t| t.label.as_str())
    }

    fn dependents(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        let (a, b) = (self.rev_off.get(i).copied().unwrap_or(0), self.rev_off.get(i + 1).copied().unwrap_or(0));
        self.rev.get(a as usize..b as usize).unwrap_or_default().iter().map(|&j| j as usize)
    }

    /// HG `findAllTargetsAtDepth`: BFS from the roots. Depth 0 = the roots; edges are compile and exported
    /// compile deps; with `import_depth < 0` the walk is unbounded and follows **all** deps (runtime, toolchain,
    /// tool) as HG does (`runtimeDependencies = maxDepth < 0`).
    pub fn imported(&self, import_depth: i32) -> BTreeSet<String> {
        let all = import_depth < 0;
        let mut depth: Vec<i32> = vec![-1; self.targets.len()];
        let mut queue: VecDeque<usize> = VecDeque::new();
        for r in &self.roots {
            if let Some(i) = self.index_of(r)
                && let Some(d) = depth.get_mut(i)
            {
                *d = 0;
                queue.push_back(i);
            }
        }
        while let Some(cur) = queue.pop_front() {
            let d = depth.get(cur).copied().unwrap_or_default();
            if d == import_depth {
                continue;
            }
            for (j, compile) in self.successors(cur) {
                if (all || compile)
                    && let Some(dj) = depth.get_mut(j)
                    && *dj < 0
                {
                    *dj = d.saturating_add(1);
                    queue.push_back(j);
                }
            }
        }
        // `targets` is sorted: the set is bulk-built from an ordered sequence.
        self.targets.iter().zip(&depth).filter(|(_, d)| **d >= 0).map(|(t, _)| t.label.clone()).collect()
    }

    /// HG `ExecutableTargetsComputer.calculateTransitivelyExecutableTargets`: the target itself when it is runnable
    /// ([`InfoSummary::is_runnable`]); else its runnable direct dependents in the same package; else the distinct
    /// union of its dependents' executables, at most `cap`. Sorted by label; empty for unknown labels.
    pub fn executables_for(&self, label: &str, cap: usize) -> Vec<String> {
        let start = match self.index_of(label) {
            Some(i) => i,
            None => match self.index_of(&gd_index::display_label(label)) {
                Some(i) => i,
                None => return Vec::new(),
            },
        };
        let mut memo: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut res: Vec<String> =
            self.executables_of(start, cap, &mut memo).into_iter().map(|i| self.label_at(i).to_string()).collect();
        res.sort();
        res
    }

    /// Iterative (dependency chains can be long) and memoised; cycles are cut.
    fn executables_of(&self, start: usize, cap: usize, memo: &mut HashMap<usize, Vec<usize>>) -> Vec<usize> {
        enum Entered {
            Done(Vec<usize>),
            Descend,
        }
        struct Frame {
            node: usize,
            next: usize,
            acc: Vec<usize>,
        }
        let runnable = |i: usize| self.targets.get(i).is_some_and(InfoSummary::is_runnable);
        let enter = |i: usize| -> Entered {
            if runnable(i) {
                return Entered::Done(vec![i]);
            }
            if self.dependents(i).next().is_none() {
                return Entered::Done(Vec::new());
            }
            let pkg = package_of(self.label_at(i));
            let same: Vec<usize> =
                self.dependents(i).filter(|&d| package_of(self.label_at(d)) == pkg && runnable(d)).collect();
            if same.is_empty() { Entered::Descend } else { Entered::Done(same) }
        };
        fn add(acc: &mut Vec<usize>, items: &[usize], cap: usize) {
            for &i in items {
                if acc.len() >= cap {
                    break;
                }
                if !acc.contains(&i) {
                    acc.push(i);
                }
            }
        }

        if let Some(r) = memo.get(&start) {
            return r.clone();
        }
        match enter(start) {
            Entered::Done(v) => {
                memo.insert(start, v.clone());
                return v;
            }
            Entered::Descend => {}
        }
        let mut on_stack: HashSet<usize> = HashSet::from([start]);
        let mut stack = vec![Frame { node: start, next: 0, acc: Vec::new() }];
        while let Some(top) = stack.last_mut() {
            let child = if top.acc.len() >= cap { None } else { self.dependent_at(top.node, top.next) };
            let Some(child) = child else {
                let Some(Frame { node, acc, .. }) = stack.pop() else { break };
                on_stack.remove(&node);
                memo.insert(node, acc.clone());
                match stack.last_mut() {
                    Some(parent) => add(&mut parent.acc, &acc, cap),
                    None => return acc,
                }
                continue;
            };
            top.next += 1;
            if let Some(r) = memo.get(&child) {
                let r = r.clone();
                add(&mut top.acc, &r, cap);
                continue;
            }
            if on_stack.contains(&child) {
                continue;
            }
            match enter(child) {
                Entered::Done(v) => {
                    add(&mut top.acc, &v, cap);
                    memo.insert(child, v);
                }
                Entered::Descend => {
                    on_stack.insert(child);
                    stack.push(Frame { node: child, next: 0, acc: Vec::new() });
                }
            }
        }
        memo.get(&start).cloned().unwrap_or_default()
    }

    /// Canonical repos referenced by info labels that are not in `mapping.local_repos` (S8a: batched `mod show_repo`,
    /// ≤ 4 000 names per call, to discover `local_path_override`/`local_repository` modules — HG `extendRepoMapping`).
    ///
    /// Exactly: canonical names (`@@<name>//…`) of target and dependency labels that are neither local
    /// (`mapping.local_repos`) nor already described (a `mapping.canonical_to_path` entry — the engine records
    /// non-local results there, as HG's `nonLocalCanonicalRepoNames`), sorted. `bazel_tools` is never asked (HG
    /// ignores its answer; Bazel 9 prints nothing for it). Empty in WORKSPACE mode (HG `RepoMappingDisabled`).
    ///
    /// Not used by gd-engine: a root-visible repo has a `canonical_to_path` entry from `--output=json` mapping but may
    /// still be a local module, so the engine keeps HG's separate non-local set (`gd_engine::sync::repos`).
    pub fn unknown_repos(&self, mapping: &gd_label::RepoMapping) -> Vec<String> {
        if mapping.mode == gd_label::RepoMode::Workspace {
            return Vec::new();
        }
        let mut out: BTreeSet<&str> = BTreeSet::new();
        let labels = self.targets.iter().flat_map(|t| std::iter::once(&t.label).chain(t.deps.iter().map(|d| &d.label)));
        for l in labels {
            let Some(rest) = l.strip_prefix("@@") else { continue };
            let Some((repo, _)) = rest.split_once("//") else { continue };
            if repo.is_empty()
                || repo == "bazel_tools"
                || mapping.local_repos.contains(repo)
                || mapping.canonical_to_path.contains_key(repo)
            {
                continue;
            }
            out.insert(repo);
        }
        out.into_iter().map(str::to_string).collect()
    }

    /// The summary of `label` (any form `gd_index::display_label` accepts).
    pub fn get(&self, label: &str) -> Option<&reduce::InfoSummary> {
        let i = self.index_of(label).or_else(|| self.index_of(&gd_index::display_label(label)))?;
        self.targets.get(i)
    }

    /// Number of targets.
    pub fn len(&self) -> usize {
        self.targets.len()
    }

    /// No targets.
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// All summaries in label order.
    pub fn iter(&self) -> impl Iterator<Item = &reduce::InfoSummary> + '_ {
        self.targets.iter()
    }

    /// The root labels that have an info (plus macro targets linked to alias roots), sorted.
    pub fn roots(&self) -> &[String] {
        &self.roots
    }

    /// Labels of the targets in the graph that depend directly on `label` (any dep kind), sorted.
    pub fn rdeps(&self, label: &str) -> Vec<&str> {
        let Some(i) = self.index_of(label).or_else(|| self.index_of(&gd_index::display_label(label))) else {
            return Vec::new();
        };
        self.dependents(i).map(|j| self.label_at(j)).collect()
    }

    /// Consumes the graph: the summaries (label order) and the roots, e.g. to move them into a
    /// [`crate::snapshot::SyncSnapshot`] without copying.
    pub fn into_parts(self) -> (Vec<reduce::InfoSummary>, Vec<String>) {
        (self.targets, self.roots)
    }
}

#[cfg(test)]
mod tests;
