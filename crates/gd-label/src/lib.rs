#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Bazel labels, repo mapping, package/label resolution, globs and target patterns (docs/DESIGN.md §2.4.3, WP2).
//!
//! Port of `HG/intellij.bazel.commons/.../label/Label.kt`, `LabelValidator.kt`, `RepoMapping.kt`,
//! `BazelRepoMappingUtils.kt`, `LabelResolveUtils.kt`, `globbing/StarlarkGlob.kt`.

use gd_core::Vfs;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The repository part of a label.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Repo {
    /// `//pkg` or `@@//pkg`.
    Main,
    /// `@name//…`.
    Apparent(String),
    /// `@@name//…`.
    Canonical(String),
}

/// The package part: `//a/b` vs `//a/b/...`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PackageSpec {
    Exact(Vec<String>),
    Recursive(Vec<String>),
}

/// The target part.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TargetSpec {
    Single(String),
    /// `:all`, `:...`
    AllRules,
    /// `:*`, `:all-targets`
    AllTargets,
    /// No `:` — the last package segment.
    Implicit,
}

/// A parsed label or target pattern.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Label {
    /// `None` = relative label (`:foo`, `foo`, `sub:x`).
    pub repo: Option<Repo>,
    pub package: PackageSpec,
    pub target: TargetSpec,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LabelError {
    Empty,
    SpaceInTarget,
    WildcardWithTarget,
    Invalid(String),
}

impl fmt::Display for LabelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty label"),
            Self::SpaceInTarget => f.write_str("target name contains a space"),
            Self::WildcardWithTarget => f.write_str("recursive wildcard combined with a target name"),
            Self::Invalid(m) => write!(f, "invalid label: {m}"),
        }
    }
}

/// Exact HG `LabelParser.parseImpl` algorithm.
pub fn parse(s: &str) -> Result<Label, LabelError> {
    todo!()
}

impl Label {
    pub fn is_relative(&self) -> bool {
        todo!()
    }

    /// `Implicit` → last package segment.
    pub fn target_name(&self) -> Option<&str> {
        todo!()
    }

    /// `"a/b"`.
    pub fn package_path(&self) -> String {
        todo!()
    }

    /// `"@@repo//a:b"`.
    pub fn to_canonical_string(&self, mapping: &RepoMapping, from_repo: &str) -> Option<String> {
        todo!()
    }

    /// HG `toShortString`.
    pub fn display_short(&self, mapping: &RepoMapping) -> String {
        todo!()
    }
}

/// HG `LabelValidator` regex.
pub fn validate_target_name(name: &str) -> bool {
    todo!()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum RepoMode {
    Bzlmod,
    Workspace,
    Unknown,
}

/// Apparent ↔ canonical repository names and repository locations.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RepoMapping {
    pub mode: RepoMode,
    /// Root module view; `"" -> ""`.
    pub apparent_to_canonical: BTreeMap<String, String>,
    /// `"" ->` workspace root; others absolute.
    pub canonical_to_path: BTreeMap<String, String>,
    /// Canonical names with source paths.
    pub local_repos: BTreeSet<String>,
}

impl RepoMapping {
    pub fn main_only(workspace_root: &str) -> Self {
        todo!()
    }

    pub fn canonical_of(&self, apparent: &str) -> Option<&str> {
        todo!()
    }

    pub fn apparent_of(&self, canonical: &str) -> Option<&str> {
        todo!()
    }

    /// Falls back to `output_base/external/<c>`.
    pub fn repo_path(&self, canonical: &str, output_base: Option<&str>) -> Option<String> {
        todo!()
    }

    /// Canonical name whose path contains `abs`.
    pub fn repo_of_path(&self, abs: &str) -> Option<&str> {
        todo!()
    }
}

pub const WORKSPACE_FILES: [&str; 4] = ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod"];
/// `BUILD.bazel` wins.
pub const BUILD_FILES: [&str; 2] = ["BUILD.bazel", "BUILD"];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PackageInfo {
    pub repo_root: String,
    /// `""` = root package.
    pub package: String,
    pub build_file: String,
}

/// Nearest ancestor with one of [`WORKSPACE_FILES`] or a `REPO.bazel` marker.
pub fn find_repo_root(vfs: &dyn Vfs, path: &str) -> Option<String> {
    todo!()
}

/// Nearest ancestor directory with a BUILD file.
pub fn find_package(vfs: &dyn Vfs, path: &str) -> Option<PackageInfo> {
    todo!()
}

/// The BUILD file of `dir` ([`BUILD_FILES`] order).
pub fn build_file_in(vfs: &dyn Vfs, dir: &str) -> Option<String> {
    todo!()
}

/// Label resolution over a [`Vfs`].
#[derive(Clone, Copy)]
pub struct Resolver<'a> {
    pub vfs: &'a dyn Vfs,
    pub mapping: &'a RepoMapping,
    pub output_base: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Resolved {
    Target {
        build_file: String,
        name: String,
    },
    File(String),
    Package {
        build_file: String,
    },
    Unresolved(String),
    /// A `Vfs` answer was `None`: never report as unresolved.
    Unknown,
}

impl<'a> Resolver<'a> {
    /// HG `resolveLabel`: `only_files` = inside `load()`. For targets returns the BUILD file + name; the caller
    /// (sema) locates the `name = "…"` literal by parsing that BUILD file.
    pub fn resolve(&self, label_text: &str, containing_file: &str, only_files: bool) -> Resolved {
        todo!()
    }

    /// `"@@c//pkg:rel/path"` (short form via `display_short`).
    pub fn label_for_file(&self, abs: &str) -> Option<String> {
        todo!()
    }

    pub fn label_for_target(&self, build_file: &str, name: &str) -> Option<String> {
        todo!()
    }
}

pub mod glob {
    use gd_core::Vfs;

    #[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
    pub struct GlobSpec {
        pub include: Vec<String>,
        pub exclude: Vec<String>,
        pub exclude_directories: bool,
        pub allow_empty: Option<bool>,
    }

    /// `*`, `?`, `**` segment; no `[..]`.
    pub fn matches(pattern: &str, rel_path: &str) -> bool {
        todo!()
    }

    /// Package-relative matches; stops at sub-packages.
    pub fn expand(vfs: &dyn Vfs, package_dir: &str, spec: &GlobSpec) -> Vec<String> {
        todo!()
    }

    /// Explicit `--incompatible_disallow_empty_glob` (StarlarkSemantics) wins; else major < 8.
    pub fn default_allow_empty(version: Option<&gd_core::BazelVersion>, disallow_empty_glob: Option<bool>) -> bool {
        todo!()
    }
}

pub mod patterns {
    use super::LabelError;

    /// `"-//x/..."` → `exclude`.
    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub struct TargetPattern {
        pub exclude: bool,
        pub text: String,
    }

    pub fn parse_pattern(s: &str) -> Result<TargetPattern, LabelError> {
        todo!()
    }

    /// One per line, `-` prefix for excludes.
    pub fn to_pattern_file(p: &[TargetPattern]) -> String {
        todo!()
    }

    /// `"<i1>" + "<i2>" - "<x1>"`: every pattern double-quoted (`"` and `\` escaped), all includes first, then all
    /// excludes (Bazel ≥ 8 canonical names such as `@@rules_java+//...` contain the union operator `+`).
    /// Err if there is no include.
    pub fn query_expression(p: &[TargetPattern]) -> Result<String, LabelError> {
        todo!()
    }

    /// Project-view path → pattern for a project root below the workspace root: `prefix` = "" or "sub/";
    /// "." → `//<prefix>...`, "d" → `//<prefix>d/...`. Explicit labels are not prefixed.
    pub fn directory_pattern(prefix: &str, project_rel_dir: &str) -> String {
        todo!()
    }
}
