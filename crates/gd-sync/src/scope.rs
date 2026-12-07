//! Sync scope, change classification and sharding (WP8b). Sync patterns come from
//! `gd_projectview::derived_patterns` only (no second implementation here).
//!
//! [`classify`] ports HG `SyncFileClassifier` + `SyncWorkspaceUpdater.effectiveScope` (hirschgarten-sync.md §9.6),
//! with `.bazeliskrc` and `*.MODULE.bazel` added (§4.2.5) and the owner queries replaced by the owning package
//! (`//<pkg>:all`, §4.2.4; `same_pkg_direct_rdeps`/`rbuildfiles` scoping is Later, A15). [`shard`] ports HG
//! `BazelBuildTargetSharder.shardTargetsToBatches`.

use gd_core::paths;
use gd_label::patterns::TargetPattern;

mod batch;
pub use batch::{LabelBatcher, batch_labels, label_repo_and_package};

/// What a sync covers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SyncScope {
    /// Every project-view pattern; `build` = also build the `intellij-build` output group ("Build & Resync").
    Full {
        /// Build output jars etc.
        build: bool,
    },
    /// Only these patterns (additive merge into the previous snapshot; removals are not detected).
    Patterns {
        /// Target patterns (`//pkg:all`, `//dir/...`, labels).
        patterns: Vec<String>,
        /// Build output jars etc.
        build: bool,
    },
}

/// Outcome of [`classify`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ChangeClass {
    /// A configuration file changed: only a full sync is correct.
    NeedsFull,
    /// Partial sync of these patterns (sorted, unique).
    Patterns(Vec<String>),
    /// Later.
    OwnersOf(Vec<String>),
    /// Nothing to sync.
    Ignore,
}

/// Category of one changed path ([`file_kind`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    /// Under `<prefix>.bazelbsp/` (our own aspect files), a `bazel-*` convenience symlink, or empty.
    Ignored,
    /// `MODULE.bazel(.lock)`, `*.MODULE.bazel`, `REPO.bazel`, `WORKSPACE*`, `.bazelrc`/`*.bazelrc`, `.bazelignore`,
    /// `.bazelversion`, `.bazeliskrc` (HG `Module`, `Workspace`, `BazelDotFile`).
    Config,
    /// `*.bazelproject` (HG `ProjectView`).
    ProjectView,
    /// `*.bzl` (HG `Starlark`; full sync until `rbuildfiles` scoping lands).
    Starlark,
    /// `BUILD` / `BUILD.bazel`.
    Build,
    /// A directory (the path ends with `/`).
    Directory,
    /// Anything else.
    Source,
}

impl FileKind {
    /// Kinds that force a full sync (HG `isFullResyncRequired`).
    pub fn needs_full(self) -> bool {
        matches!(self, FileKind::Config | FileKind::ProjectView | FileKind::Starlark)
    }
}

const MODULE_FILES: [&str; 3] = ["MODULE.bazel", "MODULE.bazel.lock", "REPO.bazel"];
const WORKSPACE_FILES: [&str; 3] = ["WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod"];
const DOT_FILES: [&str; 4] = [".bazelrc", ".bazelignore", ".bazelversion", ".bazeliskrc"];

fn clean_rel(path: &str) -> String {
    paths::normalize(path.trim().trim_start_matches('/'))
}

/// Classifies one workspace-relative path.
pub fn file_kind(rel_path: &str) -> FileKind {
    let is_dir = rel_path.trim().ends_with('/');
    let rel = clean_rel(rel_path);
    if rel == "." || rel.is_empty() {
        return if is_dir { FileKind::Directory } else { FileKind::Ignored };
    }
    let first = rel.split('/').next().unwrap_or_default();
    if rel.split('/').any(|s| s == crate::aspect::DIR_NAME) || first.starts_with("bazel-") || first == ".." {
        return FileKind::Ignored;
    }
    if is_dir {
        return FileKind::Directory;
    }
    let name = paths::file_name(&rel);
    if MODULE_FILES.contains(&name)
        || name.ends_with(".MODULE.bazel")
        || WORKSPACE_FILES.contains(&name)
        || DOT_FILES.contains(&name)
        || name.ends_with(".bazelrc")
    {
        FileKind::Config
    } else if gd_label::BUILD_FILES.contains(&name) {
        FileKind::Build
    } else if name.ends_with(".bazelproject") {
        FileKind::ProjectView
    } else if name.ends_with(".bzl") {
        FileKind::Starlark
    } else {
        FileKind::Source
    }
}

/// `"a/b"` → `"//a/b:all"`, `""` → `"//:all"`.
fn package_all(pkg: &str) -> String {
    format!("//{pkg}:all")
}

/// hirschgarten-sync.md §9.6 + `.bazeliskrc` and `*.MODULE.bazel` → NeedsFull.
///
/// `changed_rel_paths` are workspace-relative (a trailing `/` marks a directory). `packages(path)` answers the
/// owning package of a source file (`"a/b"`, `""` = root package; a leading `//` is accepted), `None` when the file
/// is in no package. Any [`FileKind::needs_full`] path → `NeedsFull`; otherwise BUILD files give `//<dir>:all`,
/// directories `//<dir>/...` and sources `//<owning package>:all` (§4.2.4); no pattern → `Ignore`.
///
/// Note for callers implementing §4.2.5 (`files-changed`): editing a source file there does not trigger a sync;
/// filter with [`file_kind`] first. `classify` is the "sync these files" (HG `ProjectSyncScope.Files`) mapping.
pub fn classify(changed_rel_paths: &[String], packages: &dyn Fn(&str) -> Option<String>) -> ChangeClass {
    let mut patterns = std::collections::BTreeSet::new();
    for raw in changed_rel_paths {
        let rel = clean_rel(raw);
        match file_kind(raw) {
            k if k.needs_full() => return ChangeClass::NeedsFull,
            FileKind::Build => {
                let dir = paths::parent(&rel).unwrap_or_default();
                patterns.insert(package_all(dir));
            }
            FileKind::Directory => {
                patterns.insert(if rel == "." { "//...".to_string() } else { format!("//{rel}/...") });
            }
            FileKind::Source => {
                if let Some(pkg) = packages(&rel) {
                    let pkg = pkg.trim();
                    let pkg = pkg.strip_prefix("@@").unwrap_or(pkg);
                    let pkg = pkg.strip_prefix("//").unwrap_or(pkg).trim_end_matches('/');
                    patterns.insert(package_all(pkg));
                }
            }
            _ => {}
        }
    }
    if patterns.is_empty() { ChangeClass::Ignore } else { ChangeClass::Patterns(patterns.into_iter().collect()) }
}

/// HG `MAX_TARGET_SHARD_SIZE`: the hard limit of targets per shard.
pub const MAX_TARGET_SHARD_SIZE: usize = 10_000;

/// Repository and package of a pattern (HG groups by `ResolvedLabel.repo`, then `packagePath`).
fn repo_and_package(p: &TargetPattern) -> (String, String) {
    match gd_label::parse(&p.text) {
        Ok(l) => {
            let repo = match &l.repo {
                None | Some(gd_label::Repo::Main) => String::new(),
                Some(gd_label::Repo::Apparent(r)) => format!("@{r}"),
                Some(gd_label::Repo::Canonical(r)) => format!("@@{r}"),
            };
            (repo, l.package_path())
        }
        Err(_) => (String::new(), p.text.clone()),
    }
}

fn is_wildcard(p: &TargetPattern) -> bool {
    gd_label::parse(&p.text).is_ok_and(|l| l.is_wildcard())
}

/// HG `shardTargetsToBatches` + `calculateTargetBatches`: the include patterns, minus exactly excluded labels,
/// sorted and grouped by repository, packages kept together and batches filled up to `size` (a goal: one package
/// larger than `size` still forms one batch; packages above [`MAX_TARGET_SHARD_SIZE`] are split). `size` is clamped
/// to `1..=MAX_TARGET_SHARD_SIZE`. Every shard ends with **all** exclude patterns (Bazel applies wildcard excludes;
/// an exact exclude is harmless). No includes → no shards.
pub fn shard(p: &[TargetPattern], size: usize) -> Vec<Vec<TargetPattern>> {
    let soft = size.clamp(1, MAX_TARGET_SHARD_SIZE);
    let excludes: Vec<&TargetPattern> = p.iter().filter(|t| t.exclude).collect();
    let exact_excludes: std::collections::HashSet<&str> =
        excludes.iter().filter(|t| !is_wildcard(t)).map(|t| t.text.as_str()).collect();
    let mut includes: Vec<&TargetPattern> =
        p.iter().filter(|t| !t.exclude && !exact_excludes.contains(t.text.as_str())).collect();
    includes.sort_by(|a, b| a.text.cmp(&b.text));
    includes.dedup_by(|a, b| a.text == b.text);

    // Group by repository (in order of first appearance after sorting), then by package.
    let mut repos: Vec<Vec<Vec<&TargetPattern>>> = Vec::new();
    let mut repo_idx: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut pkg_idx: std::collections::HashMap<(usize, String), usize> = std::collections::HashMap::new();
    for t in includes {
        let (repo, pkg) = repo_and_package(t);
        let ri = *repo_idx.entry(repo).or_insert_with(|| {
            repos.push(Vec::new());
            repos.len() - 1
        });
        let Some(pkgs) = repos.get_mut(ri) else { continue };
        let pi = *pkg_idx.entry((ri, pkg)).or_insert_with(|| {
            pkgs.push(Vec::new());
            pkgs.len() - 1
        });
        if let Some(v) = pkgs.get_mut(pi) {
            v.push(t);
        }
    }

    let mut batches: Vec<Vec<&TargetPattern>> = Vec::new();
    for pkgs in repos {
        let mut batch: Vec<&TargetPattern> = Vec::new();
        for targets in pkgs {
            let split = targets.len() > MAX_TARGET_SHARD_SIZE;
            let full = batch.len() + targets.len() > soft;
            if !batch.is_empty() && (split || full) {
                batches.push(std::mem::take(&mut batch));
            }
            if split {
                batches.extend(targets.chunks(MAX_TARGET_SHARD_SIZE).map(<[&TargetPattern]>::to_vec));
            } else {
                batch.extend(targets);
            }
        }
        if !batch.is_empty() {
            batches.push(batch);
        }
    }
    batches.into_iter().map(|b| b.into_iter().chain(excludes.iter().copied()).cloned().collect()).collect()
}

#[cfg(test)]
mod tests;
