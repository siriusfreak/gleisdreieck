//! Plugin-owned package/BUILD index (docs/DESIGN.md §3.3, §4.7.6; 13a-1).
//!
//! Per project root: the package directories with their BUILD file name (`BUILD.bazel` wins), the workspace/repo
//! marker files (`MODULE.bazel`, `WORKSPACE*`, `REPO.bazel`), the `.bzl` files and every directory these imply.
//! Sources, in order: the target index's packages (`TargetIndex::packages`, quick sync; BUILD file names from
//! `TargetSummary::build_file`), then the [`GLOBS`] through `Project::find_files` (one glob per step, so a warm-up tick
//! stays short), then `files-changed` create/remove events. A glob result of exactly [`FIND_CAP`] files, or one missing
//! a file the index already knows (the host's disk walk without a project index stops silently after 200 000 entries),
//! marks its category **partial**: negative answers for that category then become *unknown* and the world falls back
//! to lazy per-path probes (§3.3).
//!
//! **Warm-up (13c):** call [`warm`] for every root with a workspace marker from the `gd.warm` timer until it returns
//! `true` (one host glob per call, ≤ 4 calls). The document indexer runs it to completion on first use (its keys must
//! not depend on timing); providers never run it (they answer "unknown" until it is loaded).

use crate::world::HostFs;
use gd_core::paths;
use gd_label::{BUILD_FILES, REPO_MARKER, WORKSPACE_FILES};
use std::collections::{BTreeMap, BTreeSet};

/// Host cap of `find_files` (`gd_engine::FIND_CAP`): a result of exactly this size is truncated.
pub const FIND_CAP: u32 = gd_engine::FIND_CAP;

/// Globs run per root, in order (root-relative, host glob syntax). `**/*.bazel` covers `BUILD.bazel`,
/// `MODULE.bazel`, `WORKSPACE.bazel`, `REPO.bazel`; `**/WORKSPACE*` covers `WORKSPACE` and `WORKSPACE.bzlmod` (other
/// names are filtered out, e.g. `BUILD.md` cannot match).
pub const GLOBS: [&str; 4] = ["**/BUILD", "**/*.bazel", "**/WORKSPACE*", "**/*.bzl"];

/// What a glob step contributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Category {
    Build,
    Marker,
    Bzl,
}

/// Categories each glob of [`GLOBS`] completes.
const GLOB_CATEGORIES: [&[Category]; 4] =
    [&[Category::Build], &[Category::Build, Category::Marker], &[Category::Marker], &[Category::Bzl]];

/// A three-valued answer of the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    /// The path is known to exist.
    Yes,
    /// The index is complete for this kind of path and does not have it.
    No,
    /// The index cannot tell.
    Unknown,
}

impl Known {
    /// `Some(bool)` for a definite answer.
    pub fn as_option(self) -> Option<bool> {
        match self {
            Known::Yes => Some(true),
            Known::No => Some(false),
            Known::Unknown => None,
        }
    }
}

fn is_marker(name: &str) -> bool {
    WORKSPACE_FILES.contains(&name) || name == REPO_MARKER
}

/// The index of one project root.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootIndex {
    root: String,
    /// Absolute package directory → BUILD file name.
    packages: BTreeMap<String, String>,
    /// Package directories known to hold a plain `BUILD` file (also when a `BUILD.bazel` next to it wins).
    plain_build: BTreeSet<String>,
    /// Absolute marker files.
    markers: BTreeSet<String>,
    /// Absolute `.bzl` files.
    bzl: BTreeSet<String>,
    /// Directories implied by the files above (inside the root, including it).
    dirs: BTreeSet<String>,
    /// Glob steps done.
    done: [bool; 4],
    /// Glob steps whose result hit [`FIND_CAP`] (or failed).
    partial: [bool; 4],
}

impl RootIndex {
    fn new(root: &str) -> Self {
        let mut r = RootIndex { root: root.to_string(), ..RootIndex::default() };
        r.dirs.insert(root.to_string());
        r
    }

    /// The project root.
    pub fn root(&self) -> &str {
        &self.root
    }

    fn category_complete(&self, c: Category) -> bool {
        GLOB_CATEGORIES.iter().enumerate().all(|(i, cats)| {
            !cats.contains(&c)
                || (self.done.get(i).copied().unwrap_or(false) && !self.partial.get(i).copied().unwrap_or(true))
        })
    }

    /// All globs ran (whether or not some result was partial).
    pub fn loaded(&self) -> bool {
        self.done.iter().all(|d| *d)
    }

    /// The package list is complete (no BUILD glob was truncated).
    pub fn packages_complete(&self) -> bool {
        self.category_complete(Category::Build)
    }

    /// How many Starlark files the root has (BUILD files, workspace markers, `.bzl` files), when every glob is
    /// complete; `None` while unknown.
    pub fn starlark_files(&self) -> Option<usize> {
        let complete =
            [Category::Build, Category::Marker, Category::Bzl].into_iter().all(|c| self.category_complete(c));
        complete.then(|| self.packages.len() + self.plain_build.len() + self.markers.len() + self.bzl.len())
    }

    fn add_dirs_of(&mut self, file: &str) {
        let mut cur = paths::parent(file).map(str::to_string);
        while let Some(d) = cur {
            if !paths::is_within(&self.root, &d) || !self.dirs.insert(d.clone()) {
                break;
            }
            cur = paths::parent(&d).map(str::to_string);
        }
    }

    /// Records an existing file (any kind the index tracks; others are ignored).
    pub fn add_file(&mut self, abs: &str) {
        let abs = paths::normalize(abs);
        if !paths::is_within(&self.root, &abs) {
            return;
        }
        let name = paths::file_name(&abs).to_string();
        let tracked = if BUILD_FILES.contains(&name.as_str()) {
            if let Some(dir) = paths::parent(&abs) {
                if name == "BUILD" {
                    self.plain_build.insert(dir.to_string());
                }
                let entry = self.packages.entry(dir.to_string()).or_insert_with(|| name.clone());
                // BUILD.bazel wins over BUILD.
                if name == "BUILD.bazel" {
                    *entry = name.clone();
                }
            }
            true
        } else if is_marker(&name) {
            self.markers.insert(abs.clone());
            true
        } else if name.ends_with(".bzl") {
            self.bzl.insert(abs.clone());
            true
        } else {
            false
        };
        if tracked {
            self.add_dirs_of(&abs);
        }
    }

    /// Forgets a removed file, or everything below a removed directory (the host may report only the directory).
    pub fn remove_file(&mut self, abs: &str) {
        let abs = paths::normalize(abs);
        let name = paths::file_name(&abs);
        if abs != self.root {
            let below = |p: &String| p != &abs && paths::is_within(&abs, p);
            self.packages.retain(|d, _| d != &abs && !paths::is_within(&abs, d));
            self.plain_build.retain(|d| d != &abs && !paths::is_within(&abs, d));
            self.markers.retain(|m| !below(m));
            self.bzl.retain(|f| !below(f));
            self.dirs.retain(|d| d != &abs && !paths::is_within(&abs, d));
        }
        if BUILD_FILES.contains(&name) {
            if let Some(dir) = paths::parent(&abs) {
                if name == "BUILD" {
                    self.plain_build.remove(dir);
                }
                if self.packages.get(dir).is_some_and(|n| n == name) {
                    // A plain `BUILD` next to the removed `BUILD.bazel` keeps the package.
                    if self.plain_build.contains(dir) {
                        self.packages.insert(dir.to_string(), "BUILD".to_string());
                    } else {
                        self.packages.remove(dir);
                    }
                }
            }
        } else if is_marker(name) {
            self.markers.remove(&abs);
        } else if name.ends_with(".bzl") {
            self.bzl.remove(&abs);
        }
    }

    /// The BUILD file name of a directory: `Yes` with the name, `No` (complete index, no BUILD file), or unknown.
    pub fn build_file_in(&self, dir: &str) -> (Known, Option<&str>) {
        match self.packages.get(dir) {
            Some(n) => (Known::Yes, Some(n.as_str())),
            None if self.packages_complete() => (Known::No, None),
            None => (Known::Unknown, None),
        }
    }

    /// Whether `abs` is an existing file of a tracked kind (BUILD file, marker, `.bzl`); `Unknown` for other files.
    pub fn file(&self, abs: &str) -> Known {
        let name = paths::file_name(abs);
        if self.dirs.contains(abs) {
            return Known::No;
        }
        if BUILD_FILES.contains(&name) {
            let Some(dir) = paths::parent(abs) else { return Known::Unknown };
            let known = match self.packages.get(dir) {
                Some(n) => n == name || (name == "BUILD" && self.plain_build.contains(dir)),
                None => false,
            };
            return if known {
                Known::Yes
            } else if self.packages_complete() {
                Known::No
            } else {
                Known::Unknown
            };
        }
        if is_marker(name) {
            return if self.markers.contains(abs) {
                Known::Yes
            } else if self.category_complete(Category::Marker) {
                Known::No
            } else {
                Known::Unknown
            };
        }
        if name.ends_with(".bzl") {
            return if self.bzl.contains(abs) {
                Known::Yes
            } else if self.category_complete(Category::Bzl) {
                Known::No
            } else {
                Known::Unknown
            };
        }
        Known::Unknown
    }

    /// Whether `abs` is a known directory (`No` only for tracked files; other paths are unknown).
    pub fn dir(&self, abs: &str) -> Known {
        if self.dirs.contains(abs) || self.packages.contains_key(abs) {
            return Known::Yes;
        }
        if self.file(abs) == Known::Yes {
            return Known::No;
        }
        Known::Unknown
    }

    /// The nearest package directory at or above `dir` (inside the root) known to have a BUILD file.
    pub fn nearest_package(&self, dir: &str) -> Option<&str> {
        let mut cur = Some(dir);
        while let Some(d) = cur {
            if !paths::is_within(&self.root, d) {
                return None;
            }
            if let Some((k, _)) = self.packages.get_key_value(d) {
                return Some(k.as_str());
            }
            cur = paths::parent(d);
        }
        None
    }

    /// Directories (strictly below `ancestor`, at or above `dir`) holding a marker file: nested repositories.
    pub fn marker_dir_between(&self, ancestor: &str, dir: &str) -> bool {
        let mut cur = Some(dir);
        while let Some(d) = cur {
            if d == ancestor || !paths::is_within(ancestor, d) {
                return false;
            }
            if self.has_marker(d) {
                return true;
            }
            cur = paths::parent(d);
        }
        false
    }

    /// Whether `dir` holds a marker file (per the index): a few set lookups, not a scan of every marker.
    pub fn has_marker(&self, dir: &str) -> bool {
        !self.markers.is_empty()
            && WORKSPACE_FILES
                .iter()
                .chain(std::iter::once(&REPO_MARKER))
                .any(|n| self.markers.contains(&paths::join(dir, n)))
    }

    /// Package directories strictly below `dir`.
    pub fn packages_below<'a>(&'a self, dir: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.packages.keys().map(String::as_str).filter(move |p| *p != dir && paths::is_within(dir, p))
    }

    /// All package directories.
    pub fn packages(&self) -> impl Iterator<Item = (&str, &str)> {
        self.packages.iter().map(|(d, n)| (d.as_str(), n.as_str()))
    }

    /// All known `.bzl` files.
    pub fn bzl_files(&self) -> impl Iterator<Item = &str> {
        self.bzl.iter().map(String::as_str)
    }

    /// Applies the result of glob step `i` of [`GLOBS`]: `Some(files)` (absolute paths) or `None` (the call failed).
    pub fn apply_glob(&mut self, i: usize, result: Option<Vec<String>>) {
        let Some(slot) = self.done.get_mut(i) else { return };
        *slot = true;
        let partial = match &result {
            Some(files) => files.len() >= FIND_CAP as usize || !self.glob_has_known_files(i, files),
            None => true,
        };
        if let Some(p) = self.partial.get_mut(i) {
            *p = partial;
        }
        for f in result.unwrap_or_default() {
            let name = paths::file_name(&f);
            let wanted = match i {
                0 => name == "BUILD",
                1 => name == "BUILD.bazel" || is_marker(name),
                2 => is_marker(name),
                _ => name.ends_with(".bzl"),
            };
            if wanted {
                self.add_file(&f);
            }
        }
    }

    /// Whether the result of glob step `i` holds every file of its kind the index already knows (from the target
    /// index or events). The host does not say whether a `find_files` result is complete: without a project index it
    /// walks the disk from the root and silently stops after 200 000 entries, so a result below [`FIND_CAP`] may
    /// still be truncated. A missing known file makes the category partial (a git-ignored BUILD file too: Bazel sees
    /// it, the host search does not).
    fn glob_has_known_files(&self, i: usize, files: &[String]) -> bool {
        let listed: std::collections::HashSet<&str> = files.iter().map(String::as_str).collect();
        let has = |f: &str| listed.contains(f);
        match i {
            0 => self.plain_build.iter().all(|d| has(&paths::join(d, "BUILD"))),
            1 => {
                self.packages.iter().filter(|(_, n)| *n == "BUILD.bazel").all(|(d, n)| has(&paths::join(d, n)))
                    && self.markers.iter().filter(|m| paths::file_name(m).ends_with(".bazel")).all(|m| has(m))
            }
            2 => self.markers.iter().filter(|m| paths::file_name(m).starts_with("WORKSPACE")).all(|m| has(m)),
            _ => self.bzl.iter().all(|f| has(f)),
        }
    }

    /// Adds the packages of a target index (`build_file` = workspace-relative path of the real BUILD file). A BUILD
    /// file that a finished glob step did not list makes that step partial (its result was truncated, or the file is
    /// git-ignored).
    pub fn add_index_packages(&mut self, workspace_root: &str, index: &gd_index::TargetIndex) {
        for t in &index.targets {
            if t.external {
                continue;
            }
            if let Some(bf) = &t.build_file {
                let abs = paths::normalize(&paths::join(workspace_root, bf));
                if paths::is_within(&self.root, &abs)
                    && let Some(dir) = paths::parent(&abs)
                {
                    let unlisted = match paths::file_name(&abs) {
                        "BUILD" => (!self.plain_build.contains(dir)).then_some(0),
                        "BUILD.bazel" => {
                            (self.packages.get(dir).map(String::as_str) != Some("BUILD.bazel")).then_some(1)
                        }
                        _ => None,
                    };
                    if let Some(i) = unlisted
                        && self.done.get(i).copied().unwrap_or(false)
                        && let Some(p) = self.partial.get_mut(i)
                    {
                        *p = true;
                    }
                }
                self.add_file(&abs);
            }
        }
    }
}

/// The plugin-owned index of every project root.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildIndex {
    roots: BTreeMap<String, RootIndex>,
}

impl BuildIndex {
    /// The index of the root containing `abs` (the deepest one).
    pub fn root_for(&self, abs: &str) -> Option<&RootIndex> {
        self.roots.values().filter(|r| paths::is_within(&r.root, abs)).max_by_key(|r| r.root.len())
    }

    /// The index of a root (created empty when missing).
    pub fn root_mut(&mut self, root: &str) -> &mut RootIndex {
        let root = paths::normalize(root);
        self.roots.entry(root.clone()).or_insert_with(|| RootIndex::new(&root))
    }

    /// The index of a root, if any.
    pub fn get(&self, root: &str) -> Option<&RootIndex> {
        self.roots.get(root)
    }

    /// Drops a root (project closed).
    pub fn forget(&mut self, root: &str) {
        self.roots.remove(root);
    }

    /// One warm-up step for `root`: the first step merges the target index's packages, every step runs the next glob
    /// of [`GLOBS`]. Returns `true` once every glob ran (then it does nothing: events keep the index current).
    pub fn warm_step(&mut self, root: &str, fs: &dyn HostFs, index: Option<(&str, &gd_index::TargetIndex)>) -> bool {
        let r = self.root_mut(root);
        let Some(i) = r.done.iter().position(|d| !d) else { return true };
        if i == 0
            && let Some((ws, idx)) = index
        {
            r.add_index_packages(ws, idx);
        }
        let result = GLOBS.get(i).and_then(|g| fs.find(g, FIND_CAP).ok());
        r.apply_glob(i, result);
        r.loaded()
    }

    /// Applies created/removed paths of a `files-changed` event.
    pub fn files_changed(&mut self, created: &[String], removed: &[String]) {
        for r in self.roots.values_mut() {
            for p in removed {
                if paths::is_within(&r.root, p) {
                    r.remove_file(p);
                }
            }
            for p in created {
                if paths::is_within(&r.root, p) {
                    r.add_file(p);
                }
            }
        }
    }
}

/// Warm-up entry for 13c (§3.6): one step of the BUILD index of `root` (target-index packages + one glob). Returns
/// `true` when the root's index is loaded. Must be called from a call that may use `project.read` (timer, event,
/// command), never from `activate`.
pub fn warm(p: &mut crate::state::Gleisdreieck, root: &str) -> bool {
    let Some(fs) = crate::world::ProjectFs::for_root(root) else { return true };
    let state = p.engine.project(root);
    let ws = state.and_then(|s| s.workspace_root.clone()).unwrap_or_else(|| root.to_string());
    let index = state.map(|s| (ws.as_str(), &s.index));
    p.build_index.warm_step(root, &fs, index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::tests::MemFs;

    fn loaded(files: &[&str]) -> RootIndex {
        let fs = MemFs::new("/ws", files);
        let mut bi = BuildIndex::default();
        while !bi.warm_step("/ws", &fs, None) {}
        bi.get("/ws").unwrap().clone()
    }

    #[test]
    fn globs_fill_packages_markers_and_bzl_files() {
        let r = loaded(&[
            "MODULE.bazel",
            "BUILD.bazel",
            "a/BUILD",
            "a/b/BUILD.bazel",
            "a/b/BUILD",
            "a/defs.bzl",
            "nested/WORKSPACE.bzlmod",
            "nested/BUILD",
            "docs/BUILD.md",
            "x/WORKSPACE.md",
        ]);
        assert!(r.loaded() && r.packages_complete());
        let pk: Vec<(&str, &str)> = r.packages().collect();
        assert_eq!(
            pk,
            [("/ws", "BUILD.bazel"), ("/ws/a", "BUILD"), ("/ws/a/b", "BUILD.bazel"), ("/ws/nested", "BUILD")]
        );
        assert_eq!(r.file("/ws/MODULE.bazel"), Known::Yes);
        assert_eq!(r.file("/ws/a/MODULE.bazel"), Known::No);
        assert_eq!(r.file("/ws/x/WORKSPACE.md"), Known::Unknown);
        assert_eq!(r.file("/ws/a/defs.bzl"), Known::Yes);
        assert_eq!(r.file("/ws/a/other.bzl"), Known::No);
        assert_eq!(r.file("/ws/docs/BUILD"), Known::No);
        assert_eq!(r.file("/ws/a/b/BUILD"), Known::Yes, "BUILD next to BUILD.bazel");
        assert_eq!(r.file("/ws/a/BUILD.bazel"), Known::No);
        assert_eq!(r.dir("/ws/a/b"), Known::Yes);
        assert_eq!(r.dir("/ws/a/defs.bzl"), Known::No);
        assert_eq!(r.dir("/ws/src"), Known::Unknown);
        assert_eq!(r.nearest_package("/ws/a/sub/deeper"), Some("/ws/a"));
        assert!(r.marker_dir_between("/ws", "/ws/nested/x"));
        assert!(!r.marker_dir_between("/ws", "/ws/a/b"));
        assert!(r.has_marker("/ws"));
        let below: Vec<&str> = r.packages_below("/ws/a").collect();
        assert_eq!(below, ["/ws/a/b"]);
    }

    #[test]
    fn a_truncated_glob_makes_negative_answers_unknown() {
        let mut r = RootIndex::new("/ws");
        let many: Vec<String> = (0..FIND_CAP).map(|i| format!("/ws/p{i}/BUILD")).collect();
        r.apply_glob(0, Some(many));
        r.apply_glob(1, Some(vec!["/ws/MODULE.bazel".into()]));
        r.apply_glob(2, None);
        r.apply_glob(3, Some(vec![]));
        assert!(r.loaded() && !r.packages_complete());
        assert_eq!(r.file("/ws/zzz/BUILD"), Known::Unknown);
        assert_eq!(r.build_file_in("/ws/zzz").0, Known::Unknown);
        assert_eq!(r.file("/ws/a/WORKSPACE"), Known::Unknown, "the marker glob failed");
        assert_eq!(r.file("/ws/a/x.bzl"), Known::No);
    }

    /// Without a project index the host walks the disk and silently stops after 200 000 entries: a BUILD glob
    /// missing a package the target index knows is partial, whether the index came before or after the glob.
    #[test]
    fn a_glob_missing_known_files_is_partial() {
        let mut idx = gd_index::TargetIndex::default();
        let mut t = gd_index::TargetSummary::new("//deep/pkg:lib", "java_library", gd_index::IndexSource::Query);
        t.build_file = Some("deep/pkg/BUILD".into());
        idx.targets.push(t);
        idx.finish();
        let mut fs = MemFs::new("/ws", &["MODULE.bazel", "a/BUILD", "deep/pkg/BUILD", "x.bzl"]);
        fs.walk_cap = Some(1);
        let mut bi = BuildIndex::default();
        while !bi.warm_step("/ws", &fs, Some(("/ws", &idx))) {}
        let r = bi.get("/ws").unwrap();
        assert!(!r.packages_complete());
        assert_eq!(r.build_file_in("/ws/elsewhere").0, Known::Unknown);
        assert_eq!(r.build_file_in("/ws/deep/pkg"), (Known::Yes, Some("BUILD")));

        // A complete glob, then a sync reports a package it did not list (here: git-ignored).
        let mut fs = MemFs::new("/ws", &["MODULE.bazel", "a/BUILD", "deep/pkg/BUILD"]);
        fs.ignored = vec!["deep".into()];
        let mut bi = BuildIndex::default();
        while !bi.warm_step("/ws", &fs, None) {}
        assert!(bi.get("/ws").unwrap().packages_complete());
        assert_eq!(bi.get("/ws").unwrap().build_file_in("/ws/deep/pkg").0, Known::No);
        bi.root_mut("/ws").add_index_packages("/ws", &idx);
        let r = bi.get("/ws").unwrap();
        assert!(!r.packages_complete());
        assert_eq!(r.build_file_in("/ws/deep/pkg"), (Known::Yes, Some("BUILD")));
        assert_eq!(r.build_file_in("/ws/elsewhere").0, Known::Unknown);
        // Re-adding packages the globs listed changes nothing.
        let mut bi = BuildIndex::default();
        let fs = MemFs::new("/ws", &["MODULE.bazel", "a/BUILD", "deep/pkg/BUILD"]);
        while !bi.warm_step("/ws", &fs, None) {}
        bi.root_mut("/ws").add_index_packages("/ws", &idx);
        assert!(bi.get("/ws").unwrap().packages_complete());
    }

    #[test]
    fn events_update_the_index() {
        let mut bi = BuildIndex::default();
        let fs = MemFs::new("/ws", &["MODULE.bazel", "BUILD"]);
        while !bi.warm_step("/ws", &fs, None) {}
        bi.files_changed(&["/ws/new/BUILD.bazel".into(), "/ws/new/x.bzl".into()], &["/ws/BUILD".into()]);
        let r = bi.root_for("/ws/new/x.bzl").unwrap();
        assert_eq!(r.build_file_in("/ws/new"), (Known::Yes, Some("BUILD.bazel")));
        assert_eq!(r.build_file_in("/ws").0, Known::No);
        assert_eq!(r.file("/ws/new/x.bzl"), Known::Yes);
        assert!(bi.root_for("/elsewhere/x").is_none());
        bi.forget("/ws");
        assert!(bi.get("/ws").is_none());
    }

    #[test]
    fn removing_build_bazel_keeps_a_plain_build_and_removed_directories_are_forgotten() {
        let mut bi = BuildIndex::default();
        let fs = MemFs::new("/ws", &["MODULE.bazel", "a/BUILD", "a/BUILD.bazel", "b/BUILD", "b/c/BUILD", "b/d.bzl"]);
        while !bi.warm_step("/ws", &fs, None) {}
        bi.files_changed(&[], &["/ws/a/BUILD.bazel".into()]);
        let r = bi.get("/ws").unwrap();
        assert_eq!(r.build_file_in("/ws/a"), (Known::Yes, Some("BUILD")));
        assert_eq!(r.file("/ws/a/BUILD.bazel"), Known::No);
        bi.files_changed(&[], &["/ws/a/BUILD".into()]);
        assert_eq!(bi.get("/ws").unwrap().build_file_in("/ws/a").0, Known::No);
        // Only the directory is reported.
        bi.files_changed(&[], &["/ws/b".into()]);
        let r = bi.get("/ws").unwrap();
        assert_eq!(r.build_file_in("/ws/b").0, Known::No);
        assert_eq!(r.build_file_in("/ws/b/c").0, Known::No);
        assert_eq!(r.file("/ws/b/d.bzl"), Known::No);
        assert_eq!(r.dir("/ws/b"), Known::Unknown);
        assert_eq!(r.nearest_package("/ws/b/c"), None);
        assert!(r.has_marker("/ws"), "the root itself is never pruned");
    }

    #[test]
    fn target_index_packages_are_merged() {
        let mut idx = gd_index::TargetIndex::default();
        let mut t = gd_index::TargetSummary::new("//java:lib", "java_library", gd_index::IndexSource::Query);
        t.build_file = Some("java/BUILD".into());
        idx.targets.push(t);
        idx.finish();
        let mut r = RootIndex::new("/ws");
        r.add_index_packages("/ws", &idx);
        assert_eq!(r.build_file_in("/ws/java"), (Known::Yes, Some("BUILD")));
        assert_eq!(r.dir("/ws/java"), Known::Yes);
    }

    #[test]
    fn deepest_root_wins() {
        let mut bi = BuildIndex::default();
        bi.root_mut("/a");
        bi.root_mut("/a/b");
        assert_eq!(bi.root_for("/a/b/c").unwrap().root(), "/a/b");
        assert_eq!(bi.root_for("/a/c").unwrap().root(), "/a");
    }
}
