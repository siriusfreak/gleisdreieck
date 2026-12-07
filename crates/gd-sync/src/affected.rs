//! Affected packages of a set of file changes (docs/DESIGN-v3-daemon.md §5.5.2): a port of Query Sync's
//! `AffectedPackagesCalculator`, used by the daemon's T1 delta (pure, wasm-safe).
//!
//! The types, [`LoadGraph`] and [`MemLoadGraph`] are part of the `iface-v3` freeze (WP19); the rules of
//! [`affected_packages`] and the lockfile diff [`changed_repos`] belong to WP23.
//!
//! Rules (§5.5.2, S-7; Query Sync `AffectedPackagesCalculator` for BUILD files and `.bzl` reverse loads):
//! - `BUILD`/`BUILD.bazel` modified → its package; created → the new package (`added`) + the nearest package above
//!   it (targets may move into the new package); deleted → the package (`deleted`) + the package above it. A
//!   `BUILD` next to a `BUILD.bazel` is not the package's BUILD file: changing it re-queries the package only.
//! - `.bzl` created/modified/deleted → every package in its reverse load closure (package → `.bzl`, `.bzl` →
//!   `.bzl`), exact from T0.
//! - `.bazelrc` files: the loading-relevant option diff of [`Context`] (`--deleted_packages`, `--package_path`,
//!   `--enable_bzlmod`, `--enable_workspace`, `--repo_env`, `--incompatible_*` under `common`/`build`/`query`) →
//!   [`FullReason::LoadingOptions`]; anything else is a no-op for T1.
//! - `MODULE.bazel.lock`: per-repository spec diff ([`changed_repos`]) → [`LoadGraph::packages_using_repo`] of each
//!   changed repository; an unreadable lockfile → [`FullReason::RootModule`].
//! - Root `MODULE.bazel`, `*.MODULE.bazel` includes, `WORKSPACE*`, `REPO.bazel`, `.bazelignore` →
//!   [`FullReason::RootModule`]; a repository marker created or deleted below the root moves a repository boundary
//!   (T0 stops there) → also `RootModule`; `.bazelversion`/`.bazeliskrc` → [`FullReason::BazelVersion`].
//! - Source files never affect T1 directly (the daemon marks their package `STALE` itself, §5.5.1).
//! - [`FullReason::TooManyPackages`] when the affected packages exceed 20 % of [`LoadGraph::package_count`] (and
//!   [`TOO_MANY_MIN`], so that a 3-package repository does not re-index for one BUILD edit).

use std::collections::{BTreeMap, BTreeSet};

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Change {
    /// Workspace-relative path.
    pub path: String,
    /// What happened.
    pub kind: ChangeKind,
}

/// File change kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChangeKind {
    /// Created.
    Created,
    /// Modified.
    Modified,
    /// Deleted.
    Deleted,
}

/// A bounded traversal hit its limit (the caller treats the result as "too many").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Truncated {
    /// Items found before the limit was hit.
    pub at_least: usize,
}

/// The T0/T1 load graph the rules need; implemented by `gd_store::Snapshot` and by [`MemLoadGraph`] (tests).
pub trait LoadGraph {
    /// The package whose BUILD file is `path` (workspace-relative), if it is one.
    fn package_of_build_file(&self, path: &str) -> Option<String>;
    /// The nearest package strictly above directory `dir` (`""` = root package), if any.
    fn parent_package(&self, dir: &str) -> Option<String>;
    /// Packages in the reverse load closure of `bzl` (`//pkg:file.bzl` or workspace-relative path), over
    /// package → .bzl and .bzl → .bzl edges; `Err` when more than `limit`.
    fn packages_loading(&self, bzl: &str, limit: usize) -> Result<Vec<String>, Truncated>;
    /// Packages using external repository `repo` (loads from it + ext dependency edges); `Err` when more than
    /// `limit`.
    fn packages_using_repo(&self, repo: &str, limit: usize) -> Result<Vec<String>, Truncated>;
    /// Number of packages (the 20 % `TooManyPackages` rule).
    fn package_count(&self) -> usize;
}

/// The result of [`affected_packages`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Affected {
    /// Re-query these packages (`added` also re-queries their parents, `deleted` drops them).
    Packages {
        /// Packages whose BUILD file or loaded `.bzl` changed.
        modified: BTreeSet<String>,
        /// New packages.
        added: BTreeSet<String>,
        /// Removed packages.
        deleted: BTreeSet<String>,
    },
    /// Re-index everything (stale + priority re-query + background rebuild, §5.5.3).
    Full(FullReason),
}

/// Why a change needs a full re-index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullReason {
    /// Root `MODULE.bazel` (or an include), `WORKSPACE*`, `REPO.bazel`, `.bazelignore`.
    RootModule,
    /// Loading-relevant `.bazelrc` options changed (the option names).
    LoadingOptions(Vec<String>),
    /// `.bazelversion` / `.bazeliskrc`.
    BazelVersion,
    /// The index format changed.
    IndexFormat,
    /// More than 20 % of the packages are affected (the count).
    TooManyPackages(usize),
}

/// Inputs besides the changes: the parsed `.bazelrc` options and `MODULE.bazel.lock` texts before/after.
#[derive(Debug, Clone, Copy, Default)]
pub struct Context<'a> {
    /// Options before the change.
    pub bazelrc_before: Option<&'a gd_bazelrc::Options>,
    /// Options after the change.
    pub bazelrc_after: Option<&'a gd_bazelrc::Options>,
    /// `MODULE.bazel.lock` before.
    pub lock_before: Option<&'a str>,
    /// `MODULE.bazel.lock` after.
    pub lock_after: Option<&'a str>,
}

/// Below this many affected packages a delta is always cheaper than a full re-index, whatever the 20 % rule says.
pub const TOO_MANY_MIN: usize = 100;

/// How a workspace-relative path matters for T1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileClass {
    Build,
    Bzl,
    RootModule,
    NestedRepoMarker,
    BazelVersion,
    Bazelrc,
    Lockfile,
    Other,
}

fn classify(path: &str) -> FileClass {
    let (dir, name) = match path.rsplit_once('/') {
        Some((d, n)) => (d, n),
        None => ("", path),
    };
    let root = dir.is_empty();
    let module = name == "MODULE.bazel" || (name.len() > ".MODULE.bazel".len() && name.ends_with(".MODULE.bazel"));
    let marker = module || name == "REPO.bazel" || name == "WORKSPACE" || name == "WORKSPACE.bazel";
    match name {
        "BUILD" | "BUILD.bazel" => FileClass::Build,
        _ if root && (marker || name == "WORKSPACE.bzlmod" || name == ".bazelignore") => FileClass::RootModule,
        // `*.MODULE.bazel` includes may live in sub-directories of the root module.
        _ if module && name != "MODULE.bazel" => FileClass::RootModule,
        _ if marker => FileClass::NestedRepoMarker,
        ".bazelversion" | ".bazeliskrc" if root => FileClass::BazelVersion,
        "MODULE.bazel.lock" if root => FileClass::Lockfile,
        _ if name == ".bazelrc" || name.ends_with(".bazelrc") => FileClass::Bazelrc,
        _ if name.ends_with(".bzl") => FileClass::Bzl,
        _ => FileClass::Other,
    }
}

/// `./a//b/` → `a/b`.
fn normalize(path: &str) -> String {
    path.split('/').filter(|s| !s.is_empty() && *s != ".").collect::<Vec<_>>().join("/")
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// The package `dir` itself, when the graph knows it (by either BUILD file name).
fn known_package(g: &dyn LoadGraph, dir: &str) -> Option<String> {
    let join = |f: &str| if dir.is_empty() { f.to_string() } else { format!("{dir}/{f}") };
    g.package_of_build_file(&join("BUILD.bazel")).or_else(|| g.package_of_build_file(&join("BUILD")))
}

/// The label of a workspace-relative `.bzl` path as T0 records loads: `//<package>:<rest>` of the nearest
/// enclosing package.
fn bzl_label(g: &dyn LoadGraph, path: &str) -> String {
    let dir = parent_dir(path);
    let pkg = known_package(g, dir).or_else(|| if dir.is_empty() { None } else { g.parent_package(dir) });
    match pkg {
        Some(p) => {
            let rest = if p.is_empty() { path } else { path.get(p.len() + 1..).unwrap_or(path) };
            format!("//{p}:{rest}")
        }
        None => format!("//:{path}"),
    }
}

struct Acc {
    modified: BTreeSet<String>,
    added: BTreeSet<String>,
    deleted: BTreeSet<String>,
    full: Option<FullReason>,
    /// Lower bound of affected packages hidden behind a truncated traversal.
    truncated: usize,
}

impl Acc {
    fn full(&mut self, r: FullReason) {
        // Precedence: RootModule > BazelVersion > LoadingOptions > TooManyPackages.
        let rank = |r: &FullReason| match r {
            FullReason::RootModule | FullReason::IndexFormat => 0,
            FullReason::BazelVersion => 1,
            FullReason::LoadingOptions(_) => 2,
            FullReason::TooManyPackages(_) => 3,
        };
        if self.full.as_ref().is_none_or(|cur| rank(&r) < rank(cur)) {
            self.full = Some(r);
        }
    }

    fn modify(&mut self, pkg: String) {
        if !self.added.contains(&pkg) && !self.deleted.contains(&pkg) {
            self.modified.insert(pkg);
        }
    }

    fn add(&mut self, pkg: String) {
        self.deleted.remove(&pkg);
        self.modified.remove(&pkg);
        self.added.insert(pkg);
    }

    fn delete(&mut self, pkg: String) {
        self.added.remove(&pkg);
        self.modified.remove(&pkg);
        self.deleted.insert(pkg);
    }

    fn total(&self) -> usize {
        self.modified.len() + self.added.len() + self.deleted.len() + self.truncated
    }
}

fn build_change(acc: &mut Acc, g: &dyn LoadGraph, path: &str, kind: ChangeKind) {
    let dir = parent_dir(path).to_string();
    let parent = if dir.is_empty() { None } else { g.parent_package(&dir) };
    let effective = g.package_of_build_file(path).is_some();
    let known = effective || known_package(g, &dir).is_some();
    match kind {
        ChangeKind::Modified if known => acc.modify(dir),
        // A modified BUILD file of a package the index does not know (yet): treat like a new package.
        ChangeKind::Modified | ChangeKind::Created if !known || acc.deleted.contains(&dir) => {
            acc.add(dir);
            if let Some(p) = parent {
                acc.modify(p);
            }
        }
        // `BUILD.bazel` created next to an existing `BUILD`: same package, new content.
        ChangeKind::Created | ChangeKind::Modified => acc.modify(dir),
        // Deleting the `BUILD` shadowed by a `BUILD.bazel` keeps the package.
        ChangeKind::Deleted if !effective && known => acc.modify(dir),
        ChangeKind::Deleted => {
            if known || acc.added.contains(&dir) {
                acc.delete(dir);
            }
            if let Some(p) = parent {
                acc.modify(p);
            }
        }
    }
}

/// The packages to re-query for `changes` (§5.5.2 rules; WP23). Changes are applied in order (a later change of
/// the same file wins).
pub fn affected_packages(changes: &[Change], g: &dyn LoadGraph, cx: &Context<'_>) -> Affected {
    let n = g.package_count();
    let limit = (n / 5).max(TOO_MANY_MIN);
    let mut acc =
        Acc { modified: BTreeSet::new(), added: BTreeSet::new(), deleted: BTreeSet::new(), full: None, truncated: 0 };
    let mut rc_seen = false;
    let mut lock_seen = false;
    for c in changes {
        let path = normalize(&c.path);
        match classify(&path) {
            FileClass::Build => build_change(&mut acc, g, &path, c.kind),
            FileClass::Bzl => match g.packages_loading(&bzl_label(g, &path), limit) {
                Ok(pkgs) => pkgs.into_iter().for_each(|p| acc.modify(p)),
                Err(t) => acc.truncated = acc.truncated.max(t.at_least),
            },
            FileClass::RootModule => acc.full(FullReason::RootModule),
            FileClass::NestedRepoMarker => {
                if c.kind != ChangeKind::Modified {
                    acc.full(FullReason::RootModule);
                }
            }
            FileClass::BazelVersion => acc.full(FullReason::BazelVersion),
            FileClass::Bazelrc => rc_seen = true,
            FileClass::Lockfile => lock_seen = true,
            FileClass::Other => {}
        }
    }
    if rc_seen && (cx.bazelrc_before.is_some() || cx.bazelrc_after.is_some()) {
        let empty = gd_bazelrc::Options::default();
        let before = cx.bazelrc_before.unwrap_or(&empty);
        let after = cx.bazelrc_after.unwrap_or(&empty);
        let diff = before.loading_relevant_diff(after);
        if !diff.is_empty() {
            acc.full(FullReason::LoadingOptions(diff));
        }
    }
    if lock_seen {
        match changed_repos(cx.lock_before.unwrap_or(""), cx.lock_after.unwrap_or("")) {
            Ok(repos) => {
                for repo in repos {
                    match g.packages_using_repo(&repo, limit) {
                        Ok(pkgs) => pkgs.into_iter().for_each(|p| acc.modify(p)),
                        Err(t) => acc.truncated = acc.truncated.max(t.at_least),
                    }
                }
            }
            Err(()) => acc.full(FullReason::RootModule),
        }
    }
    if acc.full.is_none() {
        let total = acc.total();
        if total > TOO_MANY_MIN && total * 5 > n {
            acc.full(FullReason::TooManyPackages(total));
        }
    }
    match acc.full {
        Some(r) => Affected::Full(r),
        None => Affected::Packages { modified: acc.modified, added: acc.added, deleted: acc.deleted },
    }
}

/// Repository names whose specification differs between two `MODULE.bazel.lock` texts (§5.5.2): module
/// extension repositories (`moduleExtensions.*.*.generatedRepoSpecs`, by apparent name **and** the canonical
/// names Bazel 7 (`~`) and 8+ (`+`) give them) and registry modules whose `registryFileHashes` entries changed (by
/// module name and `<name>+`/`<name>~`). An empty text is an empty lockfile; `Err` = not a lockfile (JSON object).
#[allow(clippy::result_unit_err)]
pub fn changed_repos(before: &str, after: &str) -> Result<BTreeSet<String>, ()> {
    let a = repo_specs(before)?;
    let b = repo_specs(after)?;
    let mut out = BTreeSet::new();
    for (k, v) in a.iter() {
        if b.get(k) != Some(v) {
            out.extend(k.names());
        }
    }
    for k in b.keys() {
        if !a.contains_key(k) {
            out.extend(k.names());
        }
    }
    Ok(out)
}

/// A repository the lockfile specifies.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum RepoKey {
    /// Generated by a module extension: (module repo, extension name, apparent name).
    Ext(String, String, String),
    /// A registry module.
    Module(String),
}

impl RepoKey {
    fn names(&self) -> Vec<String> {
        match self {
            RepoKey::Ext(module, ext, name) => {
                let base = module.trim_end_matches(['+', '~']);
                let mut v = vec![name.clone()];
                for sep in ['+', '~'] {
                    let m = if base.is_empty() { String::new() } else { format!("{base}{sep}") };
                    v.push(format!("{m}{sep}{ext}{sep}{name}"));
                }
                v
            }
            RepoKey::Module(m) => vec![m.clone(), format!("{m}+"), format!("{m}~")],
        }
    }
}

fn repo_specs(text: &str) -> Result<BTreeMap<RepoKey, String>, ()> {
    let mut out = BTreeMap::new();
    if text.trim().is_empty() {
        return Ok(out);
    }
    let v: serde_json::Value = serde_json::from_str(text).map_err(|_| ())?;
    let obj = v.as_object().ok_or(())?;
    if let Some(exts) = obj.get("moduleExtensions").and_then(|e| e.as_object()) {
        for (id, per_os) in exts {
            // `@@rules_python+//python/extensions:pip.bzl%pip` / `//:ext.bzl%foo` (root module).
            let (bzl, ext_name) = id.rsplit_once('%').unwrap_or((id.as_str(), ""));
            let module = bzl.trim_start_matches('@').split("//").next().unwrap_or("").to_string();
            let Some(per_os) = per_os.as_object() else { continue };
            for variant in per_os.values() {
                let Some(specs) = variant.get("generatedRepoSpecs").and_then(|s| s.as_object()) else { continue };
                for (name, spec) in specs {
                    let key = RepoKey::Ext(module.clone(), ext_name.to_string(), name.clone());
                    let entry: &mut String = out.entry(key).or_default();
                    entry.push_str(&spec.to_string());
                }
            }
        }
    }
    if let Some(hashes) = obj.get("registryFileHashes").and_then(|h| h.as_object()) {
        for (url, hash) in hashes {
            // `https://bcr.bazel.build/modules/<name>/<version>/MODULE.bazel` (and `source.json`).
            let Some((_, rest)) = url.split_once("/modules/") else { continue };
            let Some(name) = rest.split('/').next().filter(|n| !n.is_empty()) else { continue };
            let entry: &mut String = out.entry(RepoKey::Module(name.to_string())).or_default();
            entry.push_str(url);
            entry.push('=');
            entry.push_str(hash.as_str().unwrap_or(""));
            entry.push(';');
        }
    }
    Ok(out)
}

/// An in-memory [`LoadGraph`] for tests and small fixtures.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemLoadGraph {
    /// Package → its workspace-relative BUILD file.
    pub packages: BTreeMap<String, String>,
    /// Loader (`p:<pkg>` for a package, or a `.bzl` key) → loaded `.bzl` keys.
    pub loads: BTreeMap<String, BTreeSet<String>>,
    /// Package → external repositories it uses.
    pub repos: BTreeMap<String, BTreeSet<String>>,
}

impl MemLoadGraph {
    fn bounded(found: BTreeSet<String>, limit: usize) -> Result<Vec<String>, Truncated> {
        if found.len() > limit { Err(Truncated { at_least: found.len() }) } else { Ok(found.into_iter().collect()) }
    }
}

impl LoadGraph for MemLoadGraph {
    fn package_of_build_file(&self, path: &str) -> Option<String> {
        self.packages.iter().find(|(_, b)| b.as_str() == path).map(|(p, _)| p.clone())
    }

    fn parent_package(&self, dir: &str) -> Option<String> {
        let mut d = dir.trim_end_matches('/');
        while !d.is_empty() {
            d = d.rsplit_once('/').map_or("", |(parent, _)| parent);
            if self.packages.contains_key(d) {
                return Some(d.to_string());
            }
        }
        None
    }

    fn packages_loading(&self, bzl: &str, limit: usize) -> Result<Vec<String>, Truncated> {
        // Reverse BFS over the loads map.
        let mut seen: BTreeSet<String> = BTreeSet::from([bzl.to_string()]);
        let mut frontier = vec![bzl.to_string()];
        let mut found = BTreeSet::new();
        while let Some(cur) = frontier.pop() {
            for (loader, loaded) in &self.loads {
                if loaded.contains(&cur) && seen.insert(loader.clone()) {
                    match loader.strip_prefix("p:") {
                        Some(pkg) => {
                            found.insert(pkg.to_string());
                            if found.len() > limit {
                                return Err(Truncated { at_least: found.len() });
                            }
                        }
                        None => frontier.push(loader.clone()),
                    }
                }
            }
        }
        Self::bounded(found, limit)
    }

    fn packages_using_repo(&self, repo: &str, limit: usize) -> Result<Vec<String>, Truncated> {
        let found: BTreeSet<String> =
            self.repos.iter().filter(|(_, rs)| rs.contains(repo)).map(|(p, _)| p.clone()).collect();
        Self::bounded(found, limit)
    }

    fn package_count(&self) -> usize {
        self.packages.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> MemLoadGraph {
        let mut g = MemLoadGraph::default();
        for (p, b) in [("", "BUILD"), ("a", "a/BUILD.bazel"), ("a/b/c", "a/b/c/BUILD"), ("d", "d/BUILD")] {
            g.packages.insert(p.into(), b.into());
        }
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        g.loads.insert("p:a".into(), set(&["//tools:defs.bzl"]));
        g.loads.insert("p:a/b/c".into(), set(&["//tools:more.bzl"]));
        g.loads.insert("//tools:more.bzl".into(), set(&["//tools:defs.bzl"]));
        g.loads.insert("p:d".into(), set(&["//tools:other.bzl"]));
        g.repos.insert("a".into(), set(&["maven"]));
        g
    }

    #[test]
    fn mem_load_graph() {
        let g = graph();
        assert_eq!(g.package_count(), 4);
        assert_eq!(g.package_of_build_file("a/BUILD.bazel").as_deref(), Some("a"));
        assert_eq!(g.package_of_build_file("a/x.bzl"), None);
        assert_eq!(g.parent_package("a/b/c").as_deref(), Some("a"));
        assert_eq!(g.parent_package("a/b").as_deref(), Some("a"));
        assert_eq!(g.parent_package("a").as_deref(), Some(""));
        assert_eq!(g.parent_package(""), None);
        assert_eq!(g.packages_loading("//tools:defs.bzl", 10), Ok(vec!["a".to_string(), "a/b/c".to_string()]));
        assert_eq!(g.packages_loading("//tools:defs.bzl", 1), Err(Truncated { at_least: 2 }));
        assert_eq!(g.packages_loading("//tools:none.bzl", 10), Ok(vec![]));
        assert_eq!(g.packages_using_repo("maven", 10), Ok(vec!["a".to_string()]));
        assert_eq!(g.packages_using_repo("maven", 0), Err(Truncated { at_least: 1 }));
    }

    // ------------------------------------------------------------------------------------------ rules (WP23)
    // The first group mirrors Query Sync's `AffectedPackagesCalculatorTest` (bazelbuild/intellij `querysync/javatests/
    // com/google/idea/blaze/qsync/AffectedPackagesCalculatorTest.java`): BUILD modify/add/delete, nested packages,
    // `.bzl` reverse loads, non-BUILD files; then BUILD.bazel load edges, `.bazelrc` diffs and lockfile diffs.

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// `//java/com/app` (BUILD), `//java/com/app/sub` (BUILD.bazel), `//java/com/lib` (BUILD), `//tools` (BUILD.bazel,
    /// defines the macros), `//` (BUILD), `//third_party/x` using `@maven`.
    fn ws() -> MemLoadGraph {
        let mut g = MemLoadGraph::default();
        for (p, b) in [
            ("", "BUILD"),
            ("java/com/app", "java/com/app/BUILD"),
            ("java/com/app/sub", "java/com/app/sub/BUILD.bazel"),
            ("java/com/lib", "java/com/lib/BUILD"),
            ("tools", "tools/BUILD.bazel"),
            ("third_party/x", "third_party/x/BUILD.bazel"),
        ] {
            g.packages.insert(p.into(), b.into());
        }
        g.loads.insert("p:java/com/app".into(), set(&["//tools:java.bzl"]));
        g.loads.insert("p:java/com/app/sub".into(), set(&["//tools:java.bzl", "//tools:extra.bzl"]));
        g.loads.insert("p:java/com/lib".into(), set(&["//tools:lib.bzl"]));
        g.loads.insert("//tools:lib.bzl".into(), set(&["//tools:java.bzl"]));
        g.loads.insert("//tools:java.bzl".into(), set(&["//tools:private/common.bzl"]));
        g.loads.insert("p:third_party/x".into(), set(&["@maven//:defs.bzl"]));
        g.repos.insert("third_party/x".into(), set(&["maven", "rules_jvm_external++maven+maven"]));
        g
    }

    fn ch(path: &str, kind: ChangeKind) -> Change {
        Change { path: path.into(), kind }
    }

    fn run(g: &dyn LoadGraph, changes: &[Change]) -> Affected {
        affected_packages(changes, g, &Context::default())
    }

    fn pkgs(modified: &[&str], added: &[&str], deleted: &[&str]) -> Affected {
        Affected::Packages { modified: set(modified), added: set(added), deleted: set(deleted) }
    }

    #[test]
    fn qs_modified_build_file() {
        let g = ws();
        assert_eq!(run(&g, &[ch("java/com/app/BUILD", ChangeKind::Modified)]), pkgs(&["java/com/app"], &[], &[]));
        assert_eq!(run(&g, &[ch("BUILD", ChangeKind::Modified)]), pkgs(&[""], &[], &[]));
    }

    #[test]
    fn qs_added_build_file_marks_new_and_parent_package() {
        let g = ws();
        assert_eq!(
            run(&g, &[ch("java/com/app/newpkg/BUILD", ChangeKind::Created)]),
            pkgs(&["java/com/app"], &["java/com/app/newpkg"], &[])
        );
        // No package above but the root.
        assert_eq!(run(&g, &[ch("docs/BUILD.bazel", ChangeKind::Created)]), pkgs(&[""], &["docs"], &[]));
    }

    #[test]
    fn qs_added_build_file_between_packages() {
        // `java/com` becomes a package: its parent is the root; `app` below keeps its own BUILD file.
        let g = ws();
        assert_eq!(run(&g, &[ch("java/com/BUILD", ChangeKind::Created)]), pkgs(&[""], &["java/com"], &[]));
    }

    #[test]
    fn qs_deleted_build_file_marks_parent() {
        let g = ws();
        assert_eq!(
            run(&g, &[ch("java/com/app/sub/BUILD.bazel", ChangeKind::Deleted)]),
            pkgs(&["java/com/app"], &[], &["java/com/app/sub"])
        );
        assert_eq!(run(&g, &[ch("tools/BUILD.bazel", ChangeKind::Deleted)]), pkgs(&[""], &[], &["tools"]));
    }

    #[test]
    fn qs_deleted_unknown_build_file_marks_only_parent() {
        let g = ws();
        assert_eq!(run(&g, &[ch("java/com/zzz/BUILD", ChangeKind::Deleted)]), pkgs(&[""], &[], &[]));
    }

    #[test]
    fn qs_modified_bzl_marks_reverse_load_closure() {
        let g = ws();
        assert_eq!(
            run(&g, &[ch("tools/java.bzl", ChangeKind::Modified)]),
            pkgs(&["java/com/app", "java/com/app/sub", "java/com/lib"], &[], &[])
        );
        assert_eq!(
            run(&g, &[ch("tools/private/common.bzl", ChangeKind::Modified)]),
            pkgs(&["java/com/app", "java/com/app/sub", "java/com/lib"], &[], &[])
        );
        assert_eq!(run(&g, &[ch("tools/lib.bzl", ChangeKind::Deleted)]), pkgs(&["java/com/lib"], &[], &[]));
        assert_eq!(run(&g, &[ch("tools/unused.bzl", ChangeKind::Created)]), pkgs(&[], &[], &[]));
    }

    #[test]
    fn qs_non_build_files_do_not_affect_packages() {
        let g = ws();
        for p in ["java/com/app/Main.java", "README.md", "java/com/app/BUILD.txt", "tools/x.bzl.orig", "BUILDING"] {
            for k in [ChangeKind::Created, ChangeKind::Modified, ChangeKind::Deleted] {
                assert_eq!(run(&g, &[ch(p, k)]), pkgs(&[], &[], &[]), "{p} {k:?}");
            }
        }
    }

    #[test]
    fn qs_several_changes_union_and_order() {
        let g = ws();
        let a = run(
            &g,
            &[
                ch("java/com/lib/BUILD", ChangeKind::Modified),
                ch("java/com/app/sub/BUILD.bazel", ChangeKind::Deleted),
                ch("java/com/new/BUILD", ChangeKind::Created),
            ],
        );
        assert_eq!(a, pkgs(&["", "java/com/app", "java/com/lib"], &["java/com/new"], &["java/com/app/sub"]));
        // Deleted then created again in one batch: a (re-)added package, not a deleted one.
        let b =
            run(&g, &[ch("java/com/lib/BUILD", ChangeKind::Deleted), ch("java/com/lib/BUILD", ChangeKind::Created)]);
        assert_eq!(b, pkgs(&[""], &["java/com/lib"], &[]));
        // Created then deleted again: nothing left to add.
        let c = run(&g, &[ch("n/BUILD", ChangeKind::Created), ch("n/BUILD", ChangeKind::Deleted)]);
        assert_eq!(c, pkgs(&[""], &[], &["n"]));
    }

    #[test]
    fn paths_are_normalised() {
        let g = ws();
        assert_eq!(run(&g, &[ch("./java//com/app/BUILD", ChangeKind::Modified)]), pkgs(&["java/com/app"], &[], &[]));
    }

    #[test]
    fn build_bazel_load_edges_and_shadowed_build() {
        // `BUILD.bazel` wins over `BUILD`: the package's load edges come from `BUILD.bazel` (Bazel's `subinclude`
        // output omits them, scale-millions §1.4, so T0 records them; the graph serves them like any other).
        let g = ws();
        assert_eq!(run(&g, &[ch("tools/extra.bzl", ChangeKind::Modified)]), pkgs(&["java/com/app/sub"], &[], &[]));
        // A plain `BUILD` next to `BUILD.bazel` is not the package's file: re-query only, no add/delete.
        assert_eq!(
            run(&g, &[ch("java/com/app/sub/BUILD", ChangeKind::Created)]),
            pkgs(&["java/com/app/sub"], &[], &[])
        );
        assert_eq!(
            run(&g, &[ch("java/com/app/sub/BUILD", ChangeKind::Deleted)]),
            pkgs(&["java/com/app/sub"], &[], &[])
        );
        // An unknown package whose BUILD.bazel changed is new to the index.
        assert_eq!(
            run(&g, &[ch("java/com/other/BUILD.bazel", ChangeKind::Modified)]),
            pkgs(&[""], &["java/com/other"], &[])
        );
    }

    #[test]
    fn bzl_in_a_sub_directory_of_a_package() {
        let mut g = ws();
        g.loads.insert("p:java/com/lib".into(), set(&["//tools:macros/deep.bzl"]));
        assert_eq!(run(&g, &[ch("tools/macros/deep.bzl", ChangeKind::Modified)]), pkgs(&["java/com/lib"], &[], &[]));
    }

    #[test]
    fn root_module_files_are_full() {
        let g = ws();
        for p in [
            "MODULE.bazel",
            "WORKSPACE",
            "WORKSPACE.bazel",
            "WORKSPACE.bzlmod",
            "REPO.bazel",
            ".bazelignore",
            "deps.MODULE.bazel",
            "third_party/go.MODULE.bazel",
        ] {
            assert_eq!(run(&g, &[ch(p, ChangeKind::Modified)]), Affected::Full(FullReason::RootModule), "{p}");
        }
        for p in [".bazelversion", ".bazeliskrc"] {
            assert_eq!(run(&g, &[ch(p, ChangeKind::Modified)]), Affected::Full(FullReason::BazelVersion), "{p}");
        }
        // RootModule wins over BazelVersion whatever the order.
        assert_eq!(
            run(&g, &[ch(".bazelversion", ChangeKind::Modified), ch("MODULE.bazel", ChangeKind::Modified)]),
            Affected::Full(FullReason::RootModule)
        );
        // Not at the root: not a version file; a nested repository's own files are another repository.
        assert_eq!(run(&g, &[ch("sub/.bazelversion", ChangeKind::Modified)]), pkgs(&[], &[], &[]));
        assert_eq!(run(&g, &[ch("nested/MODULE.bazel", ChangeKind::Modified)]), pkgs(&[], &[], &[]));
        // …but creating or deleting one moves a repository boundary.
        assert_eq!(run(&g, &[ch("nested/REPO.bazel", ChangeKind::Created)]), Affected::Full(FullReason::RootModule));
        assert_eq!(run(&g, &[ch("nested/WORKSPACE", ChangeKind::Deleted)]), Affected::Full(FullReason::RootModule));
    }

    fn rc(text: &str) -> gd_bazelrc::Options {
        gd_bazelrc::Options::from_files(&[(".bazelrc".to_string(), text.to_string())])
    }

    #[test]
    fn bazelrc_option_diffs() {
        let g = ws();
        let before = rc("build --jobs=4\ncommon --enable_bzlmod\n");
        let jobs = rc("build --jobs=8\ncommon --enable_bzlmod\ntest --test_output=all\n");
        let deleted = rc("build --jobs=4\ncommon --enable_bzlmod\nbuild --deleted_packages=java/com/lib\n");
        let cx = |after: &gd_bazelrc::Options| -> Affected {
            let c = Context { bazelrc_before: Some(&before), bazelrc_after: Some(after), ..Default::default() };
            affected_packages(&[ch(".bazelrc", ChangeKind::Modified)], &g, &c)
        };
        // Irrelevant options: no-op for T1.
        assert_eq!(cx(&jobs), pkgs(&[], &[], &[]));
        assert_eq!(cx(&before.clone()), pkgs(&[], &[], &[]));
        assert_eq!(cx(&deleted), Affected::Full(FullReason::LoadingOptions(vec!["--deleted_packages".into()])));
        // Imported rc files count too (the daemon passes the parsed chain).
        let c = Context { bazelrc_before: Some(&before), bazelrc_after: Some(&deleted), ..Default::default() };
        assert_eq!(
            affected_packages(&[ch("tools/ci.bazelrc", ChangeKind::Modified)], &g, &c),
            Affected::Full(FullReason::LoadingOptions(vec!["--deleted_packages".into()]))
        );
        // Created rc file: no "before".
        let c = Context { bazelrc_before: None, bazelrc_after: Some(&before), ..Default::default() };
        assert_eq!(
            affected_packages(&[ch(".bazelrc", ChangeKind::Created)], &g, &c),
            Affected::Full(FullReason::LoadingOptions(vec!["--enable_bzlmod".into()]))
        );
        // No parsed options at all: nothing to compare.
        assert_eq!(run(&g, &[ch(".bazelrc", ChangeKind::Modified)]), pkgs(&[], &[], &[]));
        // Combined with BUILD edits, the option change wins.
        let c = Context { bazelrc_before: Some(&before), bazelrc_after: Some(&deleted), ..Default::default() };
        assert!(matches!(
            affected_packages(
                &[ch("java/com/app/BUILD", ChangeKind::Modified), ch(".bazelrc", ChangeKind::Modified)],
                &g,
                &c
            ),
            Affected::Full(FullReason::LoadingOptions(_))
        ));
    }

    const LOCK_A: &str = r#"{"lockFileVersion": 18,
      "registryFileHashes": {
        "https://bcr.bazel.build/bazel_registry.json": "r0",
        "https://bcr.bazel.build/modules/rules_java/8.6.1/MODULE.bazel": "j1",
        "https://bcr.bazel.build/modules/rules_jvm_external/6.3/MODULE.bazel": "e1"
      },
      "moduleExtensions": {
        "@@rules_jvm_external+//:extensions.bzl%maven": {"general": {"bzlTransitiveDigest": "d",
          "generatedRepoSpecs": {
            "maven": {"repoRuleId": "@@rules_jvm_external+//:coursier.bzl%coursier_fetch", "attributes": {"v": 1}},
            "unpinned_maven": {"repoRuleId": "x", "attributes": {}}
          }}},
        "//:ext.bzl%local": {"general": {"generatedRepoSpecs": {"gen": {"repoRuleId": "y", "attributes": {}}}}}
      }}"#;

    #[test]
    fn lockfile_repo_diffs() {
        let g = ws();
        let lock_b = LOCK_A.replace(r#""attributes": {"v": 1}"#, r#""attributes": {"v": 2}"#);
        let repos = changed_repos(LOCK_A, &lock_b).unwrap();
        assert_eq!(repos, set(&["maven", "rules_jvm_external++maven+maven", "rules_jvm_external~~maven~maven"]));
        let c = Context { lock_before: Some(LOCK_A), lock_after: Some(&lock_b), ..Default::default() };
        assert_eq!(
            affected_packages(&[ch("MODULE.bazel.lock", ChangeKind::Modified)], &g, &c),
            pkgs(&["third_party/x"], &[], &[])
        );
        // Unchanged specs (only digests moved): nothing.
        let digest = LOCK_A.replace(r#""bzlTransitiveDigest": "d""#, r#""bzlTransitiveDigest": "e""#);
        assert!(changed_repos(LOCK_A, &digest).unwrap().is_empty());
        let c = Context { lock_before: Some(LOCK_A), lock_after: Some(&digest), ..Default::default() };
        assert_eq!(affected_packages(&[ch("MODULE.bazel.lock", ChangeKind::Modified)], &g, &c), pkgs(&[], &[], &[]));
        // A module version bump.
        let bump = LOCK_A.replace("rules_java/8.6.1", "rules_java/8.7.0");
        assert_eq!(changed_repos(LOCK_A, &bump).unwrap(), set(&["rules_java", "rules_java+", "rules_java~"]));
        // Root-module extension repos and removed repos.
        let removed = LOCK_A.replace(r#""gen": {"repoRuleId": "y", "attributes": {}}"#, "");
        assert_eq!(changed_repos(LOCK_A, &removed).unwrap(), set(&["gen", "+local+gen", "~local~gen"]));
        // Created / deleted lockfile = everything in it changed; garbage → RootModule.
        // 3 extension repos and 2 modules, 3 names each.
        assert_eq!(changed_repos("", LOCK_A).unwrap().len(), 15);
        let c = Context { lock_before: Some(LOCK_A), lock_after: Some("{not json"), ..Default::default() };
        assert_eq!(
            affected_packages(&[ch("MODULE.bazel.lock", ChangeKind::Modified)], &g, &c),
            Affected::Full(FullReason::RootModule)
        );
        assert!(changed_repos("[]", "").is_err());
    }

    /// A graph of `n` packages `p0..p<n>`, all loading `//:defs.bzl`; package `""` defines it.
    fn wide(n: usize) -> MemLoadGraph {
        let mut g = MemLoadGraph::default();
        g.packages.insert("".into(), "BUILD".into());
        for i in 0..n {
            g.packages.insert(format!("p{i}"), format!("p{i}/BUILD"));
            g.loads.insert(format!("p:p{i}"), set(&["//:defs.bzl"]));
        }
        g
    }

    #[test]
    fn too_many_packages_is_relative() {
        // 2 000 packages: a .bzl loaded by all of them is > 20 % → Full.
        let g = wide(2000);
        assert_eq!(run(&g, &[ch("defs.bzl", ChangeKind::Modified)]), Affected::Full(FullReason::TooManyPackages(401)));
        // 2 000 BUILD edits among 20 000 packages = 10 %: a delta, not a full re-index (no absolute 2 000 cap).
        let g = wide(20_000);
        let changes: Vec<Change> = (0..2000).map(|i| ch(&format!("p{i}/BUILD"), ChangeKind::Modified)).collect();
        match run(&g, &changes) {
            Affected::Packages { modified, .. } => assert_eq!(modified.len(), 2000),
            other => panic!("{other:?}"),
        }
        // 4 001 of 20 000 (> 20 %) → Full.
        let changes: Vec<Change> = (0..4001).map(|i| ch(&format!("p{i}/BUILD"), ChangeKind::Modified)).collect();
        assert_eq!(run(&g, &changes), Affected::Full(FullReason::TooManyPackages(4001)));
        // Tiny repositories never re-index everything for a handful of packages.
        let g = wide(3);
        assert_eq!(run(&g, &[ch("defs.bzl", ChangeKind::Modified)]), pkgs(&["p0", "p1", "p2"], &[], &[]));
    }

    #[test]
    fn affected_is_total_on_odd_input() {
        let g = ws();
        let odd = ["", "/", "//", "BUILD/", "a/../BUILD", ".bzl", "\u{0}", "x/BUILD.bazel/y"];
        for p in odd {
            for k in [ChangeKind::Created, ChangeKind::Modified, ChangeKind::Deleted] {
                let _ = run(&g, &[ch(p, k)]);
            }
        }
        let empty = MemLoadGraph::default();
        assert_eq!(run(&empty, &[ch("a/BUILD", ChangeKind::Modified)]), pkgs(&[], &["a"], &[]));
    }
}
