//! Compact target index shared by run/test mapping, the engine and the plugin (docs/DESIGN.md §2.4.10a, WP2b).
//!
//! Filled from the quick-sync query ([`TargetIndex::from_query`]) and from the aspect graph
//! (`gd_sync::index_from_graph`), merged with [`TargetIndex::merge`]. Lookups use maps built by
//! [`TargetIndex::finish`]; an index that was not finished (e.g. right after deserialisation) still answers every
//! lookup correctly, only slower (the maps are then built on the fly per call).
//!
//! Labels are kept in *display form*: `//pkg:name` for the main repository (`@@//` and `@//` are normalised away),
//! `@@canonical//pkg:name` otherwise, always with an explicit `:name` ([`display_label`]).

use gd_bazel_cli::query_out::{AttrValue, QueryTarget, TargetKindQ};
use gd_core::paths;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[cfg(test)]
mod tests;

/// Maximum number of dependent executables reported for one file/target (HG `MAX_EXECUTABLE_TARGET_IDS`).
pub const MAX_EXECUTABLE_DEPENDENTS: usize = 5;

/// Attributes of the quick-sync query whose labels are dependency edges (`gd_bazel_cli::QUICK_SYNC_ATTRS`).
pub const DEP_ATTRS: [&str; 4] = ["deps", "runtime_deps", "exports", "embed"];

/// Language of a target (HG `LanguageClass`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Lang {
    /// Java (`java_*`).
    Java,
    /// Kotlin (`kt_*`).
    Kotlin,
    /// Scala (`scala_*`).
    Scala,
    /// Python (`py_*`).
    Python,
    /// Go (`go_*`).
    Go,
    /// C and C++ (`cc_*`).
    Cc,
    /// Protocol buffers (`proto_library`).
    Proto,
    /// Shell (`sh_*`).
    Shell,
    /// Anything else (producers may use it for a known-but-unsupported language).
    Other,
}

/// One target of the index.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TargetSummary {
    /// Display form `"//a:b"` or `"@@r//a:b"`; `@@//a:b` is normalised to `"//a:b"`.
    pub label: String,
    /// Rule class (`java_test`, `py_binary`, a macro-free custom rule name, …).
    pub kind: String,
    /// Test rule (`*_test`, `test_suite`, HG `RuleType.TEST`).
    pub is_test: bool,
    /// Binary / runnable rule (`*_binary`, or `executable_info` from the aspect).
    pub is_executable: bool,
    /// `tags` attribute.
    pub tags: Vec<String>,
    /// Most specific language first (`kt_jvm_test` → `[Kotlin, Java]`); empty when unknown.
    pub langs: Vec<Lang>,
    /// Workspace-relative source files.
    pub srcs: Vec<String>,
    /// `main_class` attribute (JVM binaries).
    pub main_class: Option<String>,
    /// `test_class` attribute (JVM tests).
    pub test_class: Option<String>,
    /// py_binary/py_test: `main` attr, else `<name>.py` (ws-rel).
    pub main_file: Option<String>,
    /// Workspace-relative, real file name.
    pub build_file: Option<String>,
    /// From the query `location`: **1-based** line of the rule call (as Bazel prints it).
    pub build_line: Option<u32>,
    /// Not in the main repository.
    pub external: bool,
    /// Producer of the summary.
    pub source: IndexSource,
}

impl TargetSummary {
    /// An empty summary for `label` (normalised with [`display_label`]); kind flags from [`guess_kind`].
    pub fn new(label: &str, kind: &str, source: IndexSource) -> Self {
        let label = display_label(label);
        let (is_test, is_executable) = guess_kind(kind);
        TargetSummary {
            external: !label.starts_with("//"),
            label,
            kind: kind.to_string(),
            is_test,
            is_executable,
            tags: Vec::new(),
            langs: langs_for_kind(kind),
            srcs: Vec::new(),
            main_class: None,
            test_class: None,
            main_file: None,
            build_file: None,
            build_line: None,
            source,
        }
    }

    /// An allocation-free stand-in, only used while a summary is moved out of its slot.
    fn placeholder() -> Self {
        TargetSummary {
            label: String::new(),
            kind: String::new(),
            is_test: false,
            is_executable: false,
            tags: Vec::new(),
            langs: Vec::new(),
            srcs: Vec::new(),
            main_class: None,
            test_class: None,
            main_file: None,
            build_file: None,
            build_line: None,
            external: false,
            source: IndexSource::Query,
        }
    }

    /// HG `kind.isExecutable` (binary **or** test): can be `bazel run`/`bazel test`-ed.
    pub fn is_runnable(&self) -> bool {
        self.is_executable || self.is_test
    }

    /// The target name (`"b"` of `"//a:b"`).
    pub fn name(&self) -> &str {
        self.label.rsplit_once(':').map_or(self.label.as_str(), |(_, n)| n)
    }

    /// Package key: `"a/b"` for `//a/b:x` (`""` for the root package), `"@@r//a"` for external targets.
    pub fn package(&self) -> &str {
        package_key(&self.label)
    }
}

/// Where a summary came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum IndexSource {
    /// Quick-sync `bazel query` (phase 1).
    Query,
    /// Aspect build (full sync).
    Aspect,
}

/// The index. Serialised: `targets` and `deps`; the lookup maps are rebuilt by [`TargetIndex::finish`].
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct TargetIndex {
    /// All targets (sorted by label after [`TargetIndex::finish`]).
    pub targets: Vec<TargetSummary>,
    /// Direct dependencies (display-form labels) per target label: the edges behind
    /// [`TargetIndex::executables_for_file`] (HG `ExecutableTargetsComputer` needs dependents) and the dependency count
    /// of the details pane. Filled by [`TargetIndex::from_query`] (`deps`, `runtime_deps`, `exports`, `embed` and rule
    /// labels in `srcs`) and by `gd_sync::index_from_graph`. Interface change, see docs/IFACE-CHANGES.md.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deps: BTreeMap<String, Vec<String>>,
    #[serde(skip)]
    maps: IndexMaps,
}

/// Lookup maps built by `finish()`. Never part of equality (an unfinished index equals its finished self).
#[derive(Debug, Clone, Default)]
struct IndexMaps {
    /// `targets.len()` when built; `None` = not built.
    built_for: Option<usize>,
    by_label: HashMap<String, usize>,
    by_file: HashMap<String, Vec<usize>>,
    by_package: BTreeMap<String, Vec<usize>>,
    /// Reverse dependency edges (indices into `targets`, sorted).
    dependents: Vec<Vec<usize>>,
    /// Main-repository packages, sorted.
    packages: Vec<String>,
}

impl PartialEq for IndexMaps {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for IndexMaps {}

impl IndexMaps {
    fn build(targets: &[TargetSummary], deps: &BTreeMap<String, Vec<String>>) -> Self {
        let mut m = IndexMaps { built_for: Some(targets.len()), ..IndexMaps::default() };
        for (i, t) in targets.iter().enumerate() {
            m.by_label.insert(t.label.clone(), i);
        }
        let mut packages = BTreeSet::new();
        for (i, t) in targets.iter().enumerate() {
            let mut files: Vec<&String> = t.srcs.iter().collect();
            if let Some(f) = &t.main_file
                && !t.srcs.contains(f)
            {
                files.push(f);
            }
            for f in files {
                let v = m.by_file.entry(f.clone()).or_default();
                if v.last() != Some(&i) {
                    v.push(i);
                }
            }
            let pkg = t.package();
            m.by_package.entry(pkg.to_string()).or_default().push(i);
            if !t.external {
                packages.insert(pkg.to_string());
            }
        }
        m.packages = packages.into_iter().collect();
        m.dependents = vec![Vec::new(); targets.len()];
        for (i, t) in targets.iter().enumerate() {
            for d in deps.get(&t.label).into_iter().flatten() {
                if let Some(&j) = m.by_label.get(d)
                    && j != i
                    && let Some(list) = m.dependents.get_mut(j)
                {
                    list.push(i);
                }
            }
        }
        for list in &mut m.dependents {
            list.sort_by(|&a, &b| label_at(targets, a).cmp(label_at(targets, b)));
            list.dedup();
        }
        m
    }
}

fn label_at(targets: &[TargetSummary], i: usize) -> &str {
    targets.get(i).map_or("", |t| t.label.as_str())
}

impl TargetIndex {
    /// Phase 1 (quick sync); keeps `location`. Only rule targets are indexed. `workspace_root` turns the absolute
    /// `location` paths into workspace-relative BUILD files (macOS `/private/tmp` ≡ `/tmp` is accepted).
    pub fn from_query(targets: &[QueryTarget], workspace_root: &str) -> Self {
        let rules: Vec<&QueryTarget> = targets.iter().filter(|t| t.kind == TargetKindQ::Rule).collect();
        let rule_labels: HashSet<String> = rules.iter().map(|t| display_label(&t.label)).collect();
        let mut index = TargetIndex::default();
        for q in rules {
            let kind = q.rule_class.clone().unwrap_or_default();
            let mut t = TargetSummary::new(&q.label, &kind, IndexSource::Query);
            t.tags = attr_strings(q, "tags");
            let mut deps: Vec<String> = Vec::new();
            for l in attr_strings(q, "srcs") {
                let l = resolve_attr_label(&t.label, &l);
                if rule_labels.contains(&l) {
                    push_unique(&mut deps, l);
                } else if let Some(f) = workspace_file_of(&l) {
                    push_unique(&mut t.srcs, f);
                }
            }
            for attr in DEP_ATTRS {
                for l in attr_strings(q, attr) {
                    push_unique(&mut deps, resolve_attr_label(&t.label, &l));
                }
            }
            if t.langs.is_empty() {
                t.langs = langs_for_files(&t.srcs);
            }
            t.main_class = attr_string(q, "main_class");
            t.test_class = attr_string(q, "test_class");
            if t.langs.contains(&Lang::Python) && t.is_runnable() && !t.external {
                t.main_file = match attr_string(q, "main") {
                    Some(m) => workspace_file_of(&resolve_attr_label(&t.label, &m)),
                    None => workspace_file_of(&format!("{}.py", t.label)),
                };
            }
            if let Some(loc) = &q.location {
                let (file, line) = parse_location(loc, workspace_root);
                if file.is_some() {
                    t.build_file = file;
                    t.build_line = line;
                }
            }
            if !deps.is_empty() {
                index.deps.insert(t.label.clone(), deps);
            }
            index.targets.push(t);
        }
        index.finish();
        index
    }

    /// Per label, newer wins; aspect keeps fields the query lacks. Exactly:
    /// - query over query, or a label only in one index: the newer summary replaces the old one;
    /// - query over aspect: the query's values win, but `None`/empty fields keep the aspect's values, the aspect's
    ///   `langs` and `is_executable` (from `executable_info`) are kept, and the result stays `Aspect`-sourced so the
    ///   next query merge keeps them as well;
    /// - aspect over query: the aspect's values win; `None`/empty fields are filled from the query (BUILD file and
    ///   line, `main_file`, …);
    /// - aspect over aspect (every sync after the first): the newer summary replaces the old one, except for the BUILD
    ///   location, which only the query provides (`gd_sync::index_from_graph` leaves `build_line` unset).
    ///
    /// In every case the BUILD location is merged as a pair: a missing `build_file` is taken from the old summary,
    /// and the old `build_line` is kept only while the BUILD file is unchanged (a line of another file is dropped).
    ///
    /// `deps` of a label present in `newer.deps` are replaced. The index is finished afterwards.
    pub fn merge(&mut self, newer: TargetIndex) {
        let mut pos: HashMap<String, usize> =
            self.targets.iter().enumerate().map(|(i, t)| (t.label.clone(), i)).collect();
        for mut n in newer.targets {
            n.label = display_label(&n.label);
            match pos.get(&n.label).and_then(|&i| self.targets.get_mut(i)) {
                Some(old) => {
                    let o = std::mem::replace(old, TargetSummary::placeholder());
                    *old = merge_one(o, n);
                }
                None => {
                    pos.insert(n.label.clone(), self.targets.len());
                    self.targets.push(n);
                }
            }
        }
        for (label, deps) in newer.deps {
            self.deps.insert(display_label(&label), deps);
        }
        self.finish();
    }

    /// Normalises labels, drops duplicate labels (the last one wins), sorts targets by label and builds by_label,
    /// by_file, by_package, the package list and the dependents graph behind `executables_for_file`. Call it after
    /// changing `targets` or `deps` directly.
    pub fn finish(&mut self) {
        let mut last: HashMap<String, usize> = HashMap::new();
        for (i, t) in self.targets.iter_mut().enumerate() {
            if needs_normalising(&t.label) {
                t.label = display_label(&t.label);
            }
            t.external = !t.label.starts_with("//");
            last.insert(t.label.clone(), i);
        }
        if last.len() != self.targets.len() {
            let mut i = 0usize;
            self.targets.retain(|t| {
                let keep = last.get(&t.label) == Some(&i);
                i += 1;
                keep
            });
        }
        self.targets.sort_by(|a, b| a.label.cmp(&b.label));
        if self.deps.keys().chain(self.deps.values().flatten()).any(|l| needs_normalising(l)) {
            let deps = std::mem::take(&mut self.deps);
            for (k, v) in deps {
                let v: Vec<String> = v.iter().map(|l| display_label(l)).collect();
                self.deps.entry(display_label(&k)).or_default().extend(v);
            }
        }
        self.maps = IndexMaps::build(&self.targets, &self.deps);
    }

    fn maps(&self) -> Cow<'_, IndexMaps> {
        if self.maps.built_for == Some(self.targets.len()) {
            Cow::Borrowed(&self.maps)
        } else {
            Cow::Owned(IndexMaps::build(&self.targets, &self.deps))
        }
    }

    fn at(&self, idx: &[usize]) -> Vec<&TargetSummary> {
        let mut v: Vec<&TargetSummary> = idx.iter().filter_map(|&i| self.targets.get(i)).collect();
        v.sort_by(|a, b| a.label.cmp(&b.label));
        v
    }

    /// The summary of `label` (any form [`display_label`] accepts: `@@//a:b`, `//a/b`, …).
    pub fn get(&self, label: &str) -> Option<&TargetSummary> {
        let key = display_label(label);
        if self.maps.built_for == Some(self.targets.len()) {
            return self.maps.by_label.get(&key).and_then(|&i| self.targets.get(i));
        }
        self.targets.iter().rev().find(|t| t.label == key)
    }

    /// Direct dependencies of `label` (display form; empty when unknown).
    pub fn deps_of(&self, label: &str) -> &[String] {
        self.deps.get(&display_label(label)).map_or(&[], Vec::as_slice)
    }

    /// Targets whose sources (or Python main file) include the workspace-relative file, sorted by label.
    pub fn targets_for_file(&self, ws_rel: &str) -> Vec<&TargetSummary> {
        let key = normalize_rel(ws_rel);
        let maps = self.maps();
        self.at(maps.by_file.get(&key).map_or(&[], Vec::as_slice))
    }

    /// HG `TargetStorage.getExecutableTargetsForFile`: the runnable (binary or test) targets that own the file;
    /// when there are none, the executables that depend on its owners (HG `ExecutableTargetsComputer`: same-package
    /// runnable direct dependents first, else transitively through dependents), at most
    /// [`MAX_EXECUTABLE_DEPENDENTS`] in total.
    pub fn executables_for_file(&self, ws_rel: &str) -> Vec<&TargetSummary> {
        let key = normalize_rel(ws_rel);
        let maps = self.maps();
        let owners = self.at(maps.by_file.get(&key).map_or(&[], Vec::as_slice));
        let direct: Vec<&TargetSummary> = owners.iter().copied().filter(|t| t.is_runnable()).collect();
        if !direct.is_empty() {
            return direct;
        }
        let mut memo: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut acc: Vec<usize> = Vec::new();
        for o in owners {
            let Some(&i) = maps.by_label.get(&o.label) else { continue };
            let exec = self.executables_of(&maps, i, &mut memo);
            add_distinct(&mut acc, &exec, MAX_EXECUTABLE_DEPENDENTS);
        }
        acc.iter().filter_map(|&i| self.targets.get(i)).collect()
    }

    /// HG `calculateExecutableTargets` for one target: itself when runnable; else its runnable direct dependents in
    /// the same package; else the union of its dependents' executables (≤ 5).
    pub fn executables_for_target(&self, label: &str) -> Vec<&TargetSummary> {
        let maps = self.maps();
        let Some(&i) = maps.by_label.get(&display_label(label)) else { return Vec::new() };
        let mut memo = HashMap::new();
        self.executables_of(&maps, i, &mut memo).iter().filter_map(|&j| self.targets.get(j)).collect()
    }

    /// Iterative (no recursion: dependency chains can be long) memoised port of
    /// `calculateTransitivelyExecutableTargets`. Cycles are cut.
    fn executables_of(&self, maps: &IndexMaps, start: usize, memo: &mut HashMap<usize, Vec<usize>>) -> Vec<usize> {
        struct Frame {
            node: usize,
            next: usize,
            acc: Vec<usize>,
        }
        enum Entered {
            Done(Vec<usize>),
            Descend,
        }
        let targets = &self.targets;
        let runnable = |i: usize| targets.get(i).is_some_and(TargetSummary::is_runnable);
        let dependents = |i: usize| maps.dependents.get(i).map_or(&[][..], Vec::as_slice);
        let enter = |i: usize| -> Entered {
            if runnable(i) {
                return Entered::Done(vec![i]);
            }
            let ds = dependents(i);
            if ds.is_empty() {
                return Entered::Done(Vec::new());
            }
            let pkg = targets.get(i).map(TargetSummary::package);
            let same: Vec<usize> = ds
                .iter()
                .copied()
                .filter(|&d| runnable(d) && targets.get(d).map(TargetSummary::package) == pkg)
                .collect();
            if same.is_empty() { Entered::Descend } else { Entered::Done(same) }
        };
        let sorted = |mut v: Vec<usize>| {
            v.sort_by(|&a, &b| label_at(targets, a).cmp(label_at(targets, b)));
            v
        };

        if let Some(r) = memo.get(&start) {
            return r.clone();
        }
        match enter(start) {
            Entered::Done(v) => {
                let v = sorted(v);
                memo.insert(start, v.clone());
                return v;
            }
            Entered::Descend => {}
        }
        let mut on_stack: HashSet<usize> = HashSet::from([start]);
        let mut stack = vec![Frame { node: start, next: 0, acc: Vec::new() }];
        while let Some(top) = stack.last_mut() {
            let ds = dependents(top.node);
            let child = if top.acc.len() >= MAX_EXECUTABLE_DEPENDENTS { None } else { ds.get(top.next).copied() };
            let Some(child) = child else {
                let done = stack.pop().map(|f| (f.node, f.acc));
                let Some((node, acc)) = done else { break };
                on_stack.remove(&node);
                let res = sorted(acc);
                memo.insert(node, res.clone());
                match stack.last_mut() {
                    Some(parent) => add_distinct(&mut parent.acc, &res, MAX_EXECUTABLE_DEPENDENTS),
                    None => return res,
                }
                continue;
            };
            top.next += 1;
            if let Some(r) = memo.get(&child) {
                add_distinct(&mut top.acc, r, MAX_EXECUTABLE_DEPENDENTS);
                continue;
            }
            if on_stack.contains(&child) {
                continue;
            }
            match enter(child) {
                Entered::Done(v) => {
                    let v = sorted(v);
                    add_distinct(&mut top.acc, &v, MAX_EXECUTABLE_DEPENDENTS);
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

    /// Targets of a package, sorted by label. `pkg` = `"a/b"`, `"//a/b"`, `"@@//a/b"` (main repository; `""` or
    /// `"//"` = root package) or `"@@r//a/b"` (external).
    pub fn package(&self, pkg: &str) -> Vec<&TargetSummary> {
        let key = normalize_package(pkg);
        let maps = self.maps();
        self.at(maps.by_package.get(key.as_ref()).map_or(&[], Vec::as_slice))
    }

    /// Primary package list for completion/resolution (§3.6): the main-repository packages that contain indexed
    /// targets (`"a/b"`, `""` = root package), sorted.
    pub fn packages(&self) -> Vec<&str> {
        if self.maps.built_for == Some(self.targets.len()) {
            return self.maps.packages.iter().map(String::as_str).collect();
        }
        let set: BTreeSet<&str> = self.targets.iter().filter(|t| !t.external).map(TargetSummary::package).collect();
        set.into_iter().collect()
    }

    /// Case-insensitive substring search on the label and the short name, ranked:
    /// 0 exact name (or label), 1 name prefix, 2 name substring, 3 label prefix, 4 label substring; ties: main
    /// repository first, shorter label, then label order. An empty query lists targets in label order (main first).
    pub fn search(&self, query: &str, limit: usize) -> Vec<&TargetSummary> {
        let q = query.trim();
        let q = q.strip_prefix("@@//").or_else(|| q.strip_prefix("@//")).map_or(q.to_string(), |r| format!("//{r}"));
        let q = q.to_lowercase();
        let mut hits: Vec<(u8, &TargetSummary)> = self
            .targets
            .iter()
            .filter_map(|t| {
                if q.is_empty() {
                    return Some((0, t));
                }
                let label = t.label.to_lowercase();
                let name = t.name().to_lowercase();
                let rank = if name == q || label == q {
                    0
                } else if name.starts_with(&q) {
                    1
                } else if name.contains(&q) {
                    2
                } else if label.starts_with(&q) {
                    3
                } else if label.contains(&q) {
                    4
                } else {
                    return None;
                };
                Some((rank, t))
            })
            .collect();
        hits.sort_by(|(ra, a), (rb, b)| {
            ra.cmp(rb)
                .then(a.external.cmp(&b.external))
                .then(if q.is_empty() { std::cmp::Ordering::Equal } else { a.label.len().cmp(&b.label.len()) })
                .then(a.label.cmp(&b.label))
        });
        hits.into_iter().take(limit).map(|(_, t)| t).collect()
    }
}

fn add_distinct(acc: &mut Vec<usize>, items: &[usize], cap: usize) {
    for &i in items {
        if acc.len() >= cap {
            break;
        }
        if !acc.contains(&i) {
            acc.push(i);
        }
    }
}

fn push_unique(v: &mut Vec<String>, s: String) {
    if !v.contains(&s) {
        v.push(s);
    }
}

fn merge_one(mut old: TargetSummary, mut new: TargetSummary) -> TargetSummary {
    fn fill<T>(n: Option<T>, o: Option<T>) -> Option<T> {
        n.or(o)
    }
    fn fill_vec<T>(n: Vec<T>, o: Vec<T>) -> Vec<T> {
        if n.is_empty() { o } else { n }
    }
    let (build_file, build_line) =
        merge_location((new.build_file.take(), new.build_line), (old.build_file.take(), old.build_line));
    match (old.source, new.source) {
        (IndexSource::Aspect, IndexSource::Query) => TargetSummary {
            label: new.label,
            kind: if new.kind.is_empty() { old.kind } else { new.kind },
            is_test: new.is_test,
            is_executable: new.is_executable || old.is_executable,
            tags: new.tags,
            langs: fill_vec(old.langs, new.langs),
            srcs: fill_vec(new.srcs, old.srcs),
            main_class: fill(new.main_class, old.main_class),
            test_class: fill(new.test_class, old.test_class),
            main_file: fill(new.main_file, old.main_file),
            build_file,
            build_line,
            external: new.external,
            source: IndexSource::Aspect,
        },
        (IndexSource::Query, IndexSource::Aspect) => TargetSummary {
            label: new.label,
            kind: if new.kind.is_empty() { old.kind } else { new.kind },
            is_test: new.is_test,
            is_executable: new.is_executable,
            tags: fill_vec(new.tags, old.tags),
            langs: fill_vec(new.langs, old.langs),
            srcs: fill_vec(new.srcs, old.srcs),
            main_class: fill(new.main_class, old.main_class),
            test_class: fill(new.test_class, old.test_class),
            main_file: fill(new.main_file, old.main_file),
            build_file,
            build_line,
            external: new.external,
            source: IndexSource::Aspect,
        },
        (IndexSource::Aspect, IndexSource::Aspect) => TargetSummary { build_file, build_line, ..new },
        (IndexSource::Query, IndexSource::Query) => TargetSummary { build_file, build_line, ..new },
    }
}

/// The BUILD location (file, line) of a merged summary: `new`'s, with gaps filled from `old` — the line only while
/// both name the same BUILD file (or `new` names none).
fn merge_location(
    (new_file, new_line): (Option<String>, Option<u32>),
    (old_file, old_line): (Option<String>, Option<u32>),
) -> (Option<String>, Option<u32>) {
    match (new_file, old_file) {
        (Some(n), Some(o)) if n != o => (Some(n), new_line),
        (n, o) => (n.or(o), new_line.or(old_line)),
    }
}

// ------------------------------------------------------------------------------------------------ labels & paths

fn needs_normalising(label: &str) -> bool {
    label.starts_with("@@//") || label.starts_with("@//") || !label.contains(':') || label.trim() != label
}

/// Display form of a label: `@@//a:b` / `@//a:b` → `//a:b`; an implicit target is made explicit
/// (`//a/b` → `//a/b:b`, `@@r//a` → `@@r//a:a`). Anything else is returned trimmed.
pub fn display_label(label: &str) -> String {
    let t = label.trim();
    let mut s = match t.strip_prefix("@@//").or_else(|| t.strip_prefix("@//")) {
        Some(rest) => format!("//{rest}"),
        None => t.to_string(),
    };
    if !s.contains(':')
        && let Ok(l) = gd_label::parse(&s)
        && l.repo.is_some()
        && l.target == gd_label::TargetSpec::Implicit
        && let Some(name) = l.target_name()
    {
        s = format!("{s}:{name}");
    }
    s
}

/// Package key of a display-form label: `//a/b:x` → `"a/b"`, `@@r//a:x` → `"@@r//a"`.
fn package_key(label: &str) -> &str {
    let pkg = label.rsplit_once(':').map_or(label, |(p, _)| p);
    pkg.strip_prefix("//").unwrap_or(pkg)
}

fn normalize_package(pkg: &str) -> Cow<'_, str> {
    let p = pkg.trim();
    let p = p.strip_prefix("@@//").or_else(|| p.strip_prefix("@//")).or_else(|| p.strip_prefix("//")).unwrap_or(p);
    Cow::Borrowed(p.trim_end_matches('/'))
}

fn normalize_rel(p: &str) -> String {
    let n = paths::normalize(p.trim().trim_start_matches('/'));
    if n == "." { String::new() } else { n }
}

/// A label in an attribute, made absolute and display-form (query output is canonical already; relative labels
/// from other producers are resolved against the target's package).
fn resolve_attr_label(owner: &str, l: &str) -> String {
    let l = l.trim();
    if l.contains("//") {
        return display_label(l);
    }
    let pkg = owner.rsplit_once(':').map_or(owner, |(p, _)| p);
    match l.strip_prefix(':') {
        Some(name) => format!("{pkg}:{name}"),
        None => format!("{pkg}:{l}"),
    }
}

/// Workspace-relative path of a main-repository file label (`//a/b:c/d.txt` → `a/b/c/d.txt`).
fn workspace_file_of(label: &str) -> Option<String> {
    let rest = label.strip_prefix("//")?;
    let (pkg, name) = rest.split_once(':')?;
    if name.is_empty() {
        return None;
    }
    Some(if pkg.is_empty() { name.to_string() } else { format!("{pkg}/{name}") })
}

/// `/abs/BUILD.bazel:12:9` → (`Some("pkg/BUILD.bazel")`, `Some(12)`) for files below the workspace root.
fn parse_location(loc: &str, workspace_root: &str) -> (Option<String>, Option<u32>) {
    let mut path = loc.trim();
    let mut nums: Vec<u32> = Vec::new();
    for _ in 0..2 {
        match path.rsplit_once(':') {
            Some((p, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                nums.push(n.parse().unwrap_or(0));
                path = p;
            }
            _ => break,
        }
    }
    let line = match nums.as_slice() {
        [_col, line] => Some(*line),
        [line] => Some(*line),
        _ => None,
    };
    if workspace_root.is_empty() || path.is_empty() {
        return (None, None);
    }
    let path = paths::normalize(path);
    let root = paths::normalize(workspace_root);
    let mut roots = vec![root.clone()];
    match root.strip_prefix("/private/") {
        Some(r) => roots.push(format!("/{r}")),
        None => roots.push(format!("/private{root}")),
    }
    for r in &roots {
        if let Some(rel) = paths::strip_root(r, &path)
            && !rel.is_empty()
        {
            return (Some(rel.to_string()), line);
        }
    }
    (None, None)
}

fn attr_strings(q: &QueryTarget, name: &str) -> Vec<String> {
    match q.attrs.get(name) {
        Some(AttrValue::Labels(v) | AttrValue::Strings(v)) => v.clone(),
        Some(AttrValue::Str(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn attr_string(q: &QueryTarget, name: &str) -> Option<String> {
    match q.attrs.get(name) {
        Some(AttrValue::Str(s)) if !s.is_empty() => Some(s.clone()),
        Some(AttrValue::Labels(v) | AttrValue::Strings(v)) => v.first().cloned(),
        _ => None,
    }
}

// ------------------------------------------------------------------------------------------------ kinds & langs

const TRANSITION_PREFIX: &str = "_transition_";

/// `*_test`/`test_suite` → test; `*_binary` → executable. `(test, executable)`.
///
/// HG `TargetKindService.guessFromRuleName` (Copyright 2016 The Bazel Authors, Apache-2.0): the predefined rule tables (Generic/Java/Python/Go/C++/Protobuf
/// `TargetKindProvider`s) agree with the suffix heuristic except for `intellij_plugin_debug_target` (binary); a
/// `_transition_` prefix is ignored; names ending in `test_suite(s)` are tests.
pub fn guess_kind(rule_class: &str) -> (bool, bool) {
    let k = rule_class.trim();
    let k = k.strip_prefix(TRANSITION_PREFIX).unwrap_or(k);
    if k.ends_with("_test") || k.ends_with("test_suite") || k.ends_with("test_suites") {
        (true, false)
    } else if k.ends_with("_binary") || k == "intellij_plugin_debug_target" {
        (false, true)
    } else {
        (false, false)
    }
}

/// Languages of a rule class (HG `TargetKindProvider` tables, extended by prefix): most specific first.
pub fn langs_for_kind(rule_class: &str) -> Vec<Lang> {
    let k = rule_class.trim();
    let k = k.strip_prefix(TRANSITION_PREFIX).unwrap_or(k);
    let prefixed = |p: &str| k.starts_with(p);
    if prefixed("kt_") {
        vec![Lang::Kotlin, Lang::Java]
    } else if prefixed("scala_") {
        vec![Lang::Scala, Lang::Java]
    } else if prefixed("java_") || k == "intellij_plugin_debug_target" {
        vec![Lang::Java]
    } else if prefixed("py_") || prefixed("py3_") {
        vec![Lang::Python]
    } else if prefixed("go_") || k == "gazelle_binary" {
        vec![Lang::Go]
    } else if prefixed("cc_") {
        vec![Lang::Cc]
    } else if k == "proto_library" || k.ends_with("_proto_library") {
        vec![Lang::Proto]
    } else if prefixed("sh_") {
        vec![Lang::Shell]
    } else {
        Vec::new()
    }
}

/// Language of a source file by extension (`None` for unknown extensions).
pub fn lang_of_file(path: &str) -> Option<Lang> {
    let name = paths::file_name(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e)?;
    Some(match ext {
        "java" => Lang::Java,
        "kt" | "kts" => Lang::Kotlin,
        "scala" | "sc" => Lang::Scala,
        "py" | "pyi" => Lang::Python,
        "go" => Lang::Go,
        "c" | "cc" | "cpp" | "cxx" | "c++" | "h" | "hh" | "hpp" | "hxx" | "inc" | "ipp" => Lang::Cc,
        "proto" => Lang::Proto,
        "sh" | "bash" => Lang::Shell,
        _ => return None,
    })
}

/// Languages of a list of source files, in order of first appearance.
fn langs_for_files(files: &[String]) -> Vec<Lang> {
    let mut out = Vec::new();
    for l in files.iter().filter_map(|f| lang_of_file(f)) {
        if !out.contains(&l) {
            out.push(l);
        }
    }
    out
}
