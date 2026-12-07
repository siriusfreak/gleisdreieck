//! Index read seam shared by fallback and daemon mode (docs/DESIGN-v3-daemon.md §4.10, §6.3; `iface-v3`, WP19).
//!
//! Pure value types used by the plugin's index readers, the trait [`IndexQuery`] (one seam for every index read) and
//! its fallback implementation over [`TargetIndex`] (always [`Lookup::Ready`]). These are **not** wire types:
//! `gd-proto` owns a wire copy of each with `From` impls (D27, E-9). [`rank`] is the shared search ranking (E-20,
//! WP21): `TargetIndex::search` and the daemon store order hits with it.
//!
//! Fallback semantics of `impl IndexQuery for TargetIndex` (documented per method): pages use a decimal offset as
//! cursor; the generation is always 0; a [`TargetIndex`] knows nothing about the file system, so it answers
//! [`DirState::Unknown`] / [`Resolution::Unknown`] instead of negative claims it cannot prove.

use crate::{TargetIndex, TargetSummary, display_label};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[cfg(test)]
mod tests;

// The shared search ranking (E-20; WP21).
mod rank;
pub use rank::{RankKey, ci_find, match_range, normalize_query, rank, rank_class};

/// Per-target flag bits (16 bits in the store's `TargetRow`, §5.6.1).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[serde(transparent)]
pub struct TargetFlags(pub u16);

impl TargetFlags {
    /// Test rule.
    pub const TEST: u16 = 1;
    /// Binary (runnable with `bazel run`).
    pub const EXECUTABLE: u16 = 2;
    /// Tagged `manual`.
    pub const MANUAL: u16 = 4;
    /// Tagged `no-ide`.
    pub const NO_IDE: u16 = 8;
    /// `testonly = True`.
    pub const TESTONLY: u16 = 16;
    /// Not in the main repository.
    pub const EXTERNAL: u16 = 32;
    /// In the requesting root's project-view scope.
    pub const IN_SCOPE: u16 = 64;
    /// Aspect data (T2/T3) is available.
    pub const ANALYSED: u16 = 128;
    /// T0 name only, not confirmed by Bazel.
    pub const HINT: u16 = 256;
    /// The package is queued for re-query.
    pub const STALE: u16 = 512;
    /// The last query of the package failed; previous data shown.
    pub const PKG_FAILED: u16 = 1024;

    /// Whether every bit of `f` is set.
    pub fn has(self, f: u16) -> bool {
        self.0 & f == f
    }

    /// `self` with the bits of `f` set.
    #[must_use]
    pub fn with(self, f: u16) -> Self {
        TargetFlags(self.0 | f)
    }

    /// The flags a v2.1 [`TargetSummary`] implies (test/executable/manual/no-ide/external/analysed).
    pub fn of_summary(t: &TargetSummary) -> Self {
        let mut f = 0;
        if t.is_test {
            f |= Self::TEST;
        }
        if t.is_executable {
            f |= Self::EXECUTABLE;
        }
        if t.tags.iter().any(|g| g == "manual") {
            f |= Self::MANUAL;
        }
        if t.tags.iter().any(|g| g == "no-ide") {
            f |= Self::NO_IDE;
        }
        if t.external {
            f |= Self::EXTERNAL;
        }
        if t.source == crate::IndexSource::Aspect {
            f |= Self::ANALYSED;
        }
        TargetFlags(f)
    }
}

/// The short form of a target used by lists, gutters and completion.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TargetBrief {
    /// Display form (`//a:b`, `@@r//a:b`).
    pub label: String,
    /// Rule class.
    pub kind: String,
    /// [`TargetFlags`] bits.
    pub flags: TargetFlags,
    /// Workspace-relative BUILD file, when known.
    pub build_file: Option<String>,
    /// 1-based line of the rule call, when known.
    pub line: Option<u32>,
}

impl TargetBrief {
    /// The brief of a v2.1 summary.
    pub fn of_summary(t: &TargetSummary) -> Self {
        TargetBrief {
            label: t.label.clone(),
            kind: t.kind.clone(),
            flags: TargetFlags::of_summary(t),
            build_file: t.build_file.clone(),
            line: t.build_line,
        }
    }

    /// The target name (`"b"` of `"//a:b"`).
    pub fn name(&self) -> &str {
        self.label.rsplit_once(':').map_or(self.label.as_str(), |(_, n)| n)
    }
}

/// What a label string names (S-22). `Missing` only when the name is not a target, not a declared output, not an
/// existing source file and not prefixed by any target name of an indexed package; otherwise `Unknown`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// A target.
    Target {
        /// Rule class.
        kind: String,
        /// [`TargetFlags`] bits.
        flags: TargetFlags,
    },
    /// A source file.
    File,
    /// A declared output (`outs`/`out`).
    Output,
    /// A package (label without a target that names a package).
    Package,
    /// Definitely nothing.
    Missing,
    /// Not known (no negative claim).
    Unknown,
}

/// What a directory is (§6.4 `World::is_dir`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum DirState {
    /// A package with this workspace-relative BUILD file.
    Package {
        /// Workspace-relative BUILD file.
        build_file: String,
    },
    /// A directory that is not a package.
    Dir {
        /// Some package lies below it.
        has_packages_below: bool,
    },
    /// Does not exist.
    Missing,
    /// Not known.
    Unknown,
}

/// Owners of one file (`file.owners`, gutters).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Owners {
    /// The workspace-relative path asked for.
    pub path: String,
    /// Targets whose sources include the file (≤ 20).
    pub direct: Vec<TargetBrief>,
    /// HG `getExecutableTargetsForFile` (≤ 5).
    pub executables: Vec<TargetBrief>,
    /// The file is in the root's project-view scope.
    pub in_scope: bool,
    /// Aspect data covers the file.
    pub analysed: bool,
}

/// One completion item.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// Inserted text.
    pub text: String,
    /// What it names.
    pub kind: CompletionKind,
    /// Shown next to the item (rule class, …).
    pub detail: Option<String>,
}

/// What a completion item names.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    /// A target.
    Target,
    /// A package.
    Package,
    /// A directory that is not a package.
    Directory,
    /// A repository.
    Repo,
    /// A `.bzl` file.
    BzlFile,
}

/// A completion answer; `complete = false` when the list was cut or the source is incomplete.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Completions {
    /// Items in display order.
    pub items: Vec<Completion>,
    /// Nothing was left out.
    pub complete: bool,
}

/// What [`IndexQuery::complete`] completes.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompleteMode {
    /// Labels (`:x`, `//a/b:x`, `//a/b`, `@repo//…`).
    #[default]
    Labels,
    /// Package paths (`.bazelproject` `targets:`).
    Packages,
    /// Directories (`.bazelproject` `directories:`).
    Directories,
    /// `.bzl` files (`load()`).
    Bzl,
}

/// Target kind filter of searches, trees and package listings.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub enum KindFilter {
    /// Everything.
    #[default]
    Any,
    /// Test rules.
    Test,
    /// Binaries.
    Executable,
    /// Test or binary (HG `isExecutable`).
    Runnable,
    /// Exactly this rule class.
    Kind(String),
}

impl KindFilter {
    /// Whether a target with this kind and flags passes.
    pub fn keeps(&self, kind: &str, flags: TargetFlags) -> bool {
        match self {
            KindFilter::Any => true,
            KindFilter::Test => flags.has(TargetFlags::TEST),
            KindFilter::Executable => flags.has(TargetFlags::EXECUTABLE),
            KindFilter::Runnable => flags.has(TargetFlags::TEST) || flags.has(TargetFlags::EXECUTABLE),
            KindFilter::Kind(k) => k == kind,
        }
    }
}

/// Search filter (`target.search`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SearchFilter {
    /// Kind filter.
    pub kind: KindFilter,
    /// `Some("")` = main repository only; `Some(r)` = canonical repository `r` only.
    pub repo: Option<String>,
    /// Only targets in the root's project-view scope.
    pub in_scope_only: bool,
}

/// One search hit.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SearchHit {
    /// The target.
    pub target: TargetBrief,
    /// Rank class (lower is better; 0 exact … 4 label substring, as `TargetIndex::search`).
    pub score: u32,
    /// Matched byte ranges in the label.
    pub matched: Vec<(u16, u16)>,
}

/// A targets-view node key: v2.1 view keys `d:<dir>`, `p:<pkg>`, `tt:<label>`, `tb:<label>`, `tl:<label>`, plus
/// `r:<repo>` and `m:<pkg>#<cursor>` ("more…"). The empty key is the top level.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[serde(transparent)]
pub struct NodeKey(pub String);

/// One targets-view node.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct TreeNode {
    /// Key (expand/activate).
    pub key: NodeKey,
    /// Shown text (directory segment, `//` for the root package, target name).
    pub label: String,
    /// What it is.
    pub kind: TreeKind,
    /// Has children.
    pub expandable: bool,
    /// Number of targets (packages) passing the filter.
    pub count: Option<u32>,
    /// [`TargetFlags`] bits (targets).
    pub flags: TargetFlags,
}

/// Targets-view node kinds.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeKind {
    /// An external repository.
    Repo,
    /// A directory that is not a package.
    Dir,
    /// A package.
    Package,
    /// A test target.
    Test,
    /// A binary target.
    Binary,
    /// Any other target.
    Other,
    /// "more…" (next page of a package).
    More,
}

/// Tree filter.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TreeFilter {
    /// Kind filter.
    pub kind: KindFilter,
    /// Only targets in the project-view scope.
    pub scope_only: bool,
}

/// A page request; `limit = 0` means [`PageReq::DEFAULT_LIMIT`].
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct PageReq {
    /// Opaque cursor from [`Page::next`]; `None` = first page.
    pub cursor: Option<String>,
    /// Maximum items.
    pub limit: u32,
}

impl PageReq {
    /// Page size used for `limit = 0` (§4.9: ≤ 500 items per page).
    pub const DEFAULT_LIMIT: u32 = 500;

    /// The first page with `limit` items.
    pub fn first(limit: u32) -> Self {
        PageReq { cursor: None, limit }
    }

    /// Effective item limit.
    pub fn effective_limit(&self) -> usize {
        if self.limit == 0 { Self::DEFAULT_LIMIT as usize } else { self.limit as usize }
    }
}

/// One page of a list.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    /// Items of this page.
    pub items: Vec<T>,
    /// Cursor of the next page; `None` = last page.
    pub next: Option<String>,
    /// Total item count, when known.
    pub total: Option<u64>,
    /// Index generation the page was computed on (`gen` on the wire; `gen` is reserved in edition 2024).
    #[serde(rename = "gen")]
    pub generation: u64,
    /// The cursor was evicted or expired: this is the first page again.
    pub restarted: bool,
    /// A traversal cap was hit (`graph.edges` BFS).
    pub truncated: bool,
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Page { items: Vec::new(), next: None, total: None, generation: 0, restarted: false, truncated: false }
    }
}

/// The v2.1 merge of one label's summaries, `newer` over `older`: exactly what [`TargetIndex::merge`] does per label
/// (field rules documented there). The daemon store uses it to serve a T1 summary with its aspect record merged on
/// top (an aspect summary over a query summary), like the v2.1 engine after a sync.
pub fn merge_summary(older: TargetSummary, newer: TargetSummary) -> TargetSummary {
    crate::merge_one(older, newer)
}

/// One dependency edge row (`graph.edges`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct EdgeRow {
    /// Source label.
    pub from: String,
    /// Destination label.
    pub to: String,
    /// BFS depth (1 = direct).
    pub depth: u8,
    /// Edge kind.
    pub kind: EdgeKind,
}

/// Dependency edge kinds (3 bits in the store's CSR, §5.6.1).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EdgeKind {
    /// `deps`.
    Compile,
    /// `runtime_deps`.
    Runtime,
    /// `data`.
    Data,
    /// `exports`.
    Exports,
    /// Anything else (rule labels in `srcs`, `embed`, unknown attribute).
    Other,
}

impl EdgeKind {
    /// All kinds, in bit order.
    pub const ALL: [EdgeKind; 5] =
        [EdgeKind::Compile, EdgeKind::Runtime, EdgeKind::Data, EdgeKind::Exports, EdgeKind::Other];

    /// The bit of this kind in an [`EdgeMask`].
    pub fn bit(self) -> u8 {
        match self {
            EdgeKind::Compile => 1,
            EdgeKind::Runtime => 2,
            EdgeKind::Data => 4,
            EdgeKind::Exports => 8,
            EdgeKind::Other => 16,
        }
    }

    /// The kind of a query attribute (`deps`, `runtime_deps`, `data`, `exports`; others → `Other`).
    pub fn of_attr(attr: &str) -> Self {
        match attr {
            "deps" => EdgeKind::Compile,
            "runtime_deps" => EdgeKind::Runtime,
            "data" => EdgeKind::Data,
            "exports" => EdgeKind::Exports,
            _ => EdgeKind::Other,
        }
    }
}

/// A set of [`EdgeKind`] bits.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct EdgeMask(pub u8);

impl EdgeMask {
    /// Every kind.
    pub const ALL: EdgeMask = EdgeMask(31);

    /// Whether `k` is in the mask.
    pub fn contains(self, k: EdgeKind) -> bool {
        self.0 & k.bit() != 0
    }
}

impl Default for EdgeMask {
    fn default() -> Self {
        EdgeMask::ALL
    }
}

/// The answer of an index read: daemon mode may not have it yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup<T> {
    /// The answer.
    Ready(T),
    /// Requested; not there within the call's budget (editor: *unknown*, view: "Loading…").
    Pending,
    /// Cannot be answered (daemon down, not indexed); the text says why.
    Unavailable(String),
}

impl<T> Lookup<T> {
    /// The value if ready.
    pub fn ready(self) -> Option<T> {
        match self {
            Lookup::Ready(v) => Some(v),
            _ => None,
        }
    }

    /// Maps a ready value.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Lookup<U> {
        match self {
            Lookup::Ready(v) => Lookup::Ready(f(v)),
            Lookup::Pending => Lookup::Pending,
            Lookup::Unavailable(s) => Lookup::Unavailable(s),
        }
    }
}

/// One seam for every index read of the plugin (§6.3): `TargetIndex` in fallback mode, the plugin's `RemoteIndex`
/// (RPC + caches, bounded by the call's IPC budget) in daemon mode. Call sites handle `Pending`/`Unavailable` like
/// "not synced".
pub trait IndexQuery {
    /// Index generation of the answers (0 for the fallback index).
    fn generation(&self) -> u64;
    /// The summary of a label (any form `display_label` accepts).
    fn get(&mut self, label: &str) -> Lookup<Option<TargetSummary>>;
    /// Targets whose sources include the workspace-relative file, sorted by label.
    fn targets_for_file(&mut self, ws_rel: &str) -> Lookup<Vec<TargetBrief>>;
    /// HG `getExecutableTargetsForFile` (≤ 5).
    fn executables_for_file(&mut self, ws_rel: &str) -> Lookup<Vec<TargetBrief>>;
    /// Targets of one package (`"a/b"`, `""` = root package, `"@@r//a"` external), sorted by name, paged.
    fn package(&mut self, pkg: &str, filter: &KindFilter, page: &PageReq) -> Lookup<Page<TargetBrief>>;
    /// What a workspace-relative directory is.
    fn dir_state(&mut self, dir: &str) -> Lookup<DirState>;
    /// What `label` (relative to package `from_pkg`) names.
    fn resolve(&mut self, from_pkg: &str, label: &str) -> Lookup<Resolution>;
    /// Completions of `prefix` typed in package `from_pkg`.
    fn complete(&mut self, prefix: &str, from_pkg: &str, mode: CompleteMode, limit: usize) -> Lookup<Completions>;
    /// Ranked search (v2.1 ranking in both modes, §16.6 item 7).
    fn search(&mut self, q: &str, f: &SearchFilter, page: &PageReq) -> Lookup<Page<SearchHit>>;
    /// Direct dependencies of a target, paged.
    fn deps_of(&mut self, label: &str, page: &PageReq) -> Lookup<Page<EdgeRow>>;
    /// Children of a targets-view node (the empty key = top level), paged.
    fn tree_children(&mut self, node: &NodeKey, f: &TreeFilter, page: &PageReq) -> Lookup<Page<TreeNode>>;
}

// ------------------------------------------------------------------------------------------------ fallback impl

/// Decodes an offset cursor (`None`, empty or garbage → 0).
fn offset_of(page: &PageReq) -> usize {
    page.cursor.as_deref().and_then(|c| c.parse::<usize>().ok()).unwrap_or(0)
}

/// Pages a fully computed list with offset cursors.
fn paginate<T>(all: Vec<T>, page: &PageReq) -> Page<T> {
    let total = all.len();
    let start = offset_of(page).min(total);
    let limit = page.effective_limit();
    let end = start.saturating_add(limit).min(total);
    let items: Vec<T> = all.into_iter().skip(start).take(end - start).collect();
    Page {
        items,
        next: if end < total { Some(end.to_string()) } else { None },
        total: Some(total as u64),
        generation: 0,
        restarted: false,
        truncated: false,
    }
}

/// `"//a/b"` / `"a/b"` / `"@@//a/b"` → `"a/b"`; `"@@r//a"` stays.
fn pkg_key(pkg: &str) -> String {
    let p = pkg.trim();
    let p = p.strip_prefix("@@//").or_else(|| p.strip_prefix("@//")).or_else(|| p.strip_prefix("//")).unwrap_or(p);
    p.trim_end_matches('/').to_string()
}

/// The label `text` written in package `from_pkg`, as an absolute display label, and whether it had an explicit
/// target part. `None` for empty/unparseable text.
fn absolute_label(from_pkg: &str, text: &str) -> Option<(String, bool)> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let from = pkg_key(from_pkg);
    if let Some(name) = t.strip_prefix(':') {
        return if name.is_empty() { None } else { Some((format!("//{from}:{name}"), true)) };
    }
    if t.starts_with("//") || t.starts_with('@') {
        let explicit = t.rsplit_once("//").is_some_and(|(_, rest)| rest.contains(':'));
        return Some((display_label(t), explicit));
    }
    // A relative name (`deps = ["lib"]`, `srcs = ["a/b.txt"]`): a name in `from_pkg`.
    Some((format!("//{from}:{t}"), true))
}

/// Splits a display label into (package key, name).
fn split_label(label: &str) -> (&str, &str) {
    let (pkg, name) = label.rsplit_once(':').unwrap_or((label, ""));
    (pkg.strip_prefix("//").unwrap_or(pkg), name)
}

impl TargetIndex {
    fn q_get(&self, label: &str) -> Lookup<Option<TargetSummary>> {
        Lookup::Ready(self.get(label).cloned())
    }

    fn q_targets_for_file(&self, ws_rel: &str) -> Lookup<Vec<TargetBrief>> {
        Lookup::Ready(self.targets_for_file(ws_rel).into_iter().map(TargetBrief::of_summary).collect())
    }

    fn q_executables_for_file(&self, ws_rel: &str) -> Lookup<Vec<TargetBrief>> {
        Lookup::Ready(self.executables_for_file(ws_rel).into_iter().map(TargetBrief::of_summary).collect())
    }

    fn q_package(&self, pkg: &str, filter: &KindFilter, page: &PageReq) -> Lookup<Page<TargetBrief>> {
        let mut v: Vec<TargetBrief> = self
            .package(pkg)
            .into_iter()
            .filter(|t| filter.keeps(&t.kind, TargetFlags::of_summary(t)))
            .map(TargetBrief::of_summary)
            .collect();
        v.sort_by(|a, b| a.name().cmp(b.name()));
        Lookup::Ready(paginate(v, page))
    }

    /// `Package` for an indexed main-repository package (its BUILD file from any target, else `<dir>/BUILD`),
    /// `Dir { has_packages_below: true }` for an ancestor of one, otherwise `Unknown` (the index cannot tell a
    /// missing directory from one without packages).
    fn q_dir_state(&self, dir: &str) -> Lookup<DirState> {
        let d = pkg_key(dir);
        let packages = self.packages();
        if packages.binary_search(&d.as_str()).is_ok() {
            let build_file = self
                .package(&d)
                .into_iter()
                .find_map(|t| t.build_file.clone())
                .unwrap_or_else(|| if d.is_empty() { "BUILD".to_string() } else { format!("{d}/BUILD") });
            return Lookup::Ready(DirState::Package { build_file });
        }
        let below = if d.is_empty() {
            !packages.is_empty()
        } else {
            let prefix = format!("{d}/");
            packages.iter().any(|p| p.starts_with(&prefix))
        };
        Lookup::Ready(if below { DirState::Dir { has_packages_below: true } } else { DirState::Unknown })
    }

    /// `Target` when indexed; `Package` for a label without target part naming an indexed package (`//a/b` with no
    /// target `b`); `File` for a source of a target of that package; `Unknown` for a package the index does not
    /// know, for names that look like files (they may exist on disk) and for names prefixed by a target name
    /// (implicit outputs); `Missing` otherwise.
    fn q_resolve(&self, from_pkg: &str, label: &str) -> Lookup<Resolution> {
        let Some((abs, explicit)) = absolute_label(from_pkg, label) else { return Lookup::Ready(Resolution::Unknown) };
        // `//a/b` (no target part) is `//a/b:b` in Bazel: a target when that target exists, else the package.
        let implicit = if explicit {
            None
        } else {
            let last = abs.rsplit_once("//").map_or(abs.as_str(), |(_, p)| p).rsplit('/').next().unwrap_or("");
            (!last.is_empty()).then(|| format!("{abs}:{last}"))
        };
        if let Some(t) = self.get(&abs).or_else(|| implicit.as_deref().and_then(|l| self.get(l))) {
            return Lookup::Ready(Resolution::Target { kind: t.kind.clone(), flags: TargetFlags::of_summary(t) });
        }
        let (pkg, name) = split_label(&abs);
        let targets = self.package(pkg);
        if targets.is_empty() {
            return Lookup::Ready(Resolution::Unknown);
        }
        if !explicit {
            return Lookup::Ready(Resolution::Package);
        }
        let file = if pkg.is_empty() { name.to_string() } else { format!("{pkg}/{name}") };
        if targets.iter().any(|t| t.srcs.contains(&file)) {
            return Lookup::Ready(Resolution::File);
        }
        if name.contains('.') || name.contains('/') || targets.iter().any(|t| name.starts_with(t.name())) {
            return Lookup::Ready(Resolution::Unknown);
        }
        Lookup::Ready(Resolution::Missing)
    }

    /// Main-repository directories that are packages or ancestors of packages (`""` excluded), sorted.
    fn dirs(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for p in self.packages() {
            let mut path = p;
            while !path.is_empty() && out.insert(path.to_string()) {
                path = path.rsplit_once('/').map_or("", |(parent, _)| parent);
            }
        }
        out
    }

    fn q_complete(&self, prefix: &str, from_pkg: &str, mode: CompleteMode, limit: usize) -> Lookup<Completions> {
        let mut items: Vec<Completion> = Vec::new();
        let packages: BTreeSet<&str> = self.packages().into_iter().collect();
        let p = prefix.trim();
        match mode {
            CompleteMode::Bzl => return Lookup::Ready(Completions { items, complete: false }),
            CompleteMode::Packages | CompleteMode::Directories => {
                let want = pkg_key(p);
                for d in self.dirs() {
                    if !d.starts_with(&want) {
                        continue;
                    }
                    let is_pkg = packages.contains(d.as_str());
                    match mode {
                        CompleteMode::Packages if is_pkg => items.push(Completion {
                            text: format!("//{d}"),
                            kind: CompletionKind::Package,
                            detail: None,
                        }),
                        CompleteMode::Directories => items.push(Completion {
                            text: d.clone(),
                            kind: if is_pkg { CompletionKind::Package } else { CompletionKind::Directory },
                            detail: None,
                        }),
                        _ => {}
                    }
                }
            }
            CompleteMode::Labels => {
                if let Some(rest) = p.strip_prefix('@').filter(|r| !r.contains("//")) {
                    let rest = rest.trim_start_matches('@');
                    let repos: BTreeSet<&str> = self
                        .targets
                        .iter()
                        .filter(|t| t.external)
                        .filter_map(|t| t.label.strip_prefix("@@").and_then(|l| l.split_once("//")).map(|(r, _)| r))
                        .collect();
                    for r in repos.into_iter().filter(|r| r.starts_with(rest)) {
                        items.push(Completion { text: format!("@@{r}//"), kind: CompletionKind::Repo, detail: None });
                    }
                } else if p.starts_with("//") && !p.contains(':') {
                    let want = p.strip_prefix("//").unwrap_or(p);
                    for d in self.dirs().into_iter().filter(|d| d.starts_with(want)) {
                        let kind = if packages.contains(d.as_str()) {
                            CompletionKind::Package
                        } else {
                            CompletionKind::Directory
                        };
                        items.push(Completion { text: format!("//{d}"), kind, detail: None });
                    }
                } else {
                    // `:x`, `x` (names of `from_pkg`) or `//a/b:x` / `@@r//a:x` (names of that package).
                    let (pkg, name_prefix, absolute) = match p.rsplit_once(':') {
                        Some((pk, n)) if !pk.is_empty() => (pk.to_string(), n, true),
                        Some((_, n)) => (pkg_key(from_pkg), n, false),
                        None => (pkg_key(from_pkg), p, false),
                    };
                    let mut targets = self.package(&pkg);
                    targets.sort_by(|a, b| a.name().cmp(b.name()));
                    for t in targets.into_iter().filter(|t| t.name().starts_with(name_prefix)) {
                        let text = if absolute { format!("{pkg}:{}", t.name()) } else { format!(":{}", t.name()) };
                        items.push(Completion { text, kind: CompletionKind::Target, detail: Some(t.kind.clone()) });
                    }
                }
            }
        }
        let complete = items.len() <= limit;
        items.truncate(limit);
        Lookup::Ready(Completions { items, complete })
    }

    fn q_search(&self, q: &str, f: &SearchFilter, page: &PageReq) -> Lookup<Page<SearchHit>> {
        // The same query normalisation as `TargetIndex::search` (`@@//x` / `@//x` → `//x`), so scores and match
        // ranges agree with the v2.1 rank that ordered the hits.
        let qt = q.trim();
        let ql = qt
            .strip_prefix("@@//")
            .or_else(|| qt.strip_prefix("@//"))
            .map_or(qt.to_string(), |r| format!("//{r}"))
            .to_lowercase();
        // Rank and filter references; only the requested page is turned into hits (an empty query lists every
        // target, so building a `SearchHit` per match would copy the whole index on each page).
        let matches: Vec<&TargetSummary> = self
            .search(q, usize::MAX)
            .into_iter()
            .filter(|t| f.kind.keeps(&t.kind, TargetFlags::of_summary(t)))
            .filter(|t| match f.repo.as_deref() {
                None => true,
                Some("") => !t.external,
                Some(r) => t.label.strip_prefix("@@").and_then(|l| l.split_once("//")).is_some_and(|(x, _)| x == r),
            })
            .collect();
        let Page { items, next, total, generation, restarted, truncated } = paginate(matches, page);
        let items = items
            .into_iter()
            .map(|t| {
                let label = t.label.to_lowercase();
                let name = t.name().to_lowercase();
                let score = if ql.is_empty() || name == ql || label == ql {
                    0
                } else if name.starts_with(&ql) {
                    1
                } else if name.contains(&ql) {
                    2
                } else if label.starts_with(&ql) {
                    3
                } else {
                    4
                };
                let matched = if ql.is_empty() {
                    Vec::new()
                } else {
                    // The name occurrence for name ranks, else the first label occurrence.
                    let name_start = label.len().saturating_sub(name.len());
                    let at = if score <= 2 { name.find(&ql).map(|i| i + name_start) } else { label.find(&ql) };
                    at.map(|i| vec![(clamp16(i), clamp16(i + ql.len()))]).unwrap_or_default()
                };
                SearchHit { target: TargetBrief::of_summary(t), score, matched }
            })
            .collect();
        Lookup::Ready(Page { items, next, total, generation, restarted, truncated })
    }

    fn q_deps_of(&self, label: &str, page: &PageReq) -> Lookup<Page<EdgeRow>> {
        let from = display_label(label);
        let rows: Vec<EdgeRow> = self
            .deps_of(label)
            .iter()
            .map(|to| EdgeRow { from: from.clone(), to: to.clone(), depth: 1, kind: EdgeKind::Other })
            .collect();
        Lookup::Ready(paginate(rows, page))
    }

    /// v2.1 targets-view tree (`plugin/src/ui/targets.rs`): only main-repository packages with targets passing the
    /// filter; top level = `p:` (root package, label `//`) then the top-level `d:`/`p:` nodes; a package lists its
    /// targets (`tt:`/`tb:`/`tl:`, by name) before its sub-nodes. `scope_only` is ignored (the fallback index is the
    /// synced scope).
    fn q_tree_children(&self, node: &NodeKey, f: &TreeFilter, page: &PageReq) -> Lookup<Page<TreeNode>> {
        let mut by_pkg: std::collections::BTreeMap<&str, Vec<&TargetSummary>> = std::collections::BTreeMap::new();
        for t in self.targets.iter().filter(|t| !t.external && f.kind.keeps(&t.kind, TargetFlags::of_summary(t))) {
            by_pkg.entry(t.package()).or_default().push(t);
        }
        let packages: BTreeSet<&str> = by_pkg.keys().copied().collect();
        let mut dirs: BTreeSet<&str> = BTreeSet::new();
        for p in packages.iter().copied() {
            let mut path = p;
            while !path.is_empty() && dirs.insert(path) {
                path = path.rsplit_once('/').map_or("", |(parent, _)| parent);
            }
        }
        let parent_of = |d: &str| -> String { d.rsplit_once('/').map_or(String::new(), |(p, _)| p.to_string()) };
        let dir_node = |d: &str| -> TreeNode {
            let is_pkg = packages.contains(d);
            TreeNode {
                key: NodeKey(if is_pkg { format!("p:{d}") } else { format!("d:{d}") }),
                label: d.rsplit('/').next().unwrap_or(d).to_string(),
                kind: if is_pkg { TreeKind::Package } else { TreeKind::Dir },
                expandable: true,
                count: if is_pkg { by_pkg.get(d).map(|v| u32::try_from(v.len()).unwrap_or(u32::MAX)) } else { None },
                flags: TargetFlags::default(),
            }
        };
        let mut out: Vec<TreeNode> = Vec::new();
        let key = node.0.as_str();
        let path: Option<&str> = if key.is_empty() {
            if let Some(ts) = by_pkg.get("") {
                out.push(TreeNode {
                    key: NodeKey("p:".to_string()),
                    label: "//".to_string(),
                    kind: TreeKind::Package,
                    expandable: true,
                    count: Some(u32::try_from(ts.len()).unwrap_or(u32::MAX)),
                    flags: TargetFlags::default(),
                });
            }
            Some("")
        } else if key == "p:" {
            None
        } else {
            key.strip_prefix("d:").or_else(|| key.strip_prefix("p:"))
        };
        let pkg_targets = key.strip_prefix("p:").and_then(|p| by_pkg.get(p));
        if let Some(ts) = pkg_targets {
            let mut ts = ts.clone();
            ts.sort_by(|a, b| a.name().cmp(b.name()));
            for t in ts {
                let flags = TargetFlags::of_summary(t);
                let (prefix, kind) = if t.is_test {
                    ("tt", TreeKind::Test)
                } else if t.is_executable {
                    ("tb", TreeKind::Binary)
                } else {
                    ("tl", TreeKind::Other)
                };
                out.push(TreeNode {
                    key: NodeKey(format!("{prefix}:{}", t.label)),
                    label: t.name().to_string(),
                    kind,
                    expandable: false,
                    count: None,
                    flags,
                });
            }
        }
        if let Some(path) = path {
            for d in dirs.iter().copied().filter(|d| parent_of(d) == path) {
                out.push(dir_node(d));
            }
        }
        Lookup::Ready(paginate(out, page))
    }
}

fn clamp16(i: usize) -> u16 {
    u16::try_from(i).unwrap_or(u16::MAX)
}

/// Implements [`IndexQuery`] for `TargetIndex` and `&TargetIndex` (the plugin borrows `ProjectState.index`).
macro_rules! impl_index_query {
    ($t:ty) => {
        impl IndexQuery for $t {
            fn generation(&self) -> u64 {
                0
            }
            fn get(&mut self, label: &str) -> Lookup<Option<TargetSummary>> {
                self.q_get(label)
            }
            fn targets_for_file(&mut self, ws_rel: &str) -> Lookup<Vec<TargetBrief>> {
                self.q_targets_for_file(ws_rel)
            }
            fn executables_for_file(&mut self, ws_rel: &str) -> Lookup<Vec<TargetBrief>> {
                self.q_executables_for_file(ws_rel)
            }
            fn package(&mut self, pkg: &str, filter: &KindFilter, page: &PageReq) -> Lookup<Page<TargetBrief>> {
                self.q_package(pkg, filter, page)
            }
            fn dir_state(&mut self, dir: &str) -> Lookup<DirState> {
                self.q_dir_state(dir)
            }
            fn resolve(&mut self, from_pkg: &str, label: &str) -> Lookup<Resolution> {
                self.q_resolve(from_pkg, label)
            }
            fn complete(
                &mut self,
                prefix: &str,
                from_pkg: &str,
                mode: CompleteMode,
                limit: usize,
            ) -> Lookup<Completions> {
                self.q_complete(prefix, from_pkg, mode, limit)
            }
            fn search(&mut self, q: &str, f: &SearchFilter, page: &PageReq) -> Lookup<Page<SearchHit>> {
                self.q_search(q, f, page)
            }
            fn deps_of(&mut self, label: &str, page: &PageReq) -> Lookup<Page<EdgeRow>> {
                self.q_deps_of(label, page)
            }
            fn tree_children(&mut self, node: &NodeKey, f: &TreeFilter, page: &PageReq) -> Lookup<Page<TreeNode>> {
                self.q_tree_children(node, f, page)
            }
        }
    };
}

impl_index_query!(TargetIndex);
impl_index_query!(&TargetIndex);
