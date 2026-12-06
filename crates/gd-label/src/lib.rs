//! Bazel labels, repo mapping, package/label resolution, globs and target patterns (docs/DESIGN.md §2.4.3, WP2).
//!
//! Port of `HG/intellij.bazel.commons/.../label/Label.kt`, `LabelValidator.kt`, `RepoMapping.kt`,
//! `BazelRepoMappingUtils.kt`, `LabelResolveUtils.kt`, `globbing/StarlarkGlob.kt`.
//!
//! Every function here is pure: file-system questions go through [`gd_core::Vfs`], whose `None` answers mean
//! *unknown*. Unknowns never become negative claims ([`Resolved::Unknown`], [`glob::try_expand`]).
//!
//! Deliberate differences from hirschgarten (all small, all documented at the item):
//! - `parse("")` (or whitespace only) is [`LabelError::Empty`] and `"//pkg:"` (empty target name) is
//!   [`LabelError::Invalid`]; HG returns a meaningless relative label / `SingleTarget("")`.
//! - The canonical/apparent decision looks at the *trimmed* input (HG checks the untrimmed one, so `" @@r//x"` became
//!   apparent there).
//! - [`Display`](std::fmt::Display) prints the main repository as `//…` (HG prints `@//…`).
//! - [`find_repo_root`] also accepts a `REPO.bazel` marker (DESIGN.md §2.4.3; Bazel ≥ 7 module repos have one).
//! - [`Resolver::resolve`] resolves a one-segment relative label that names no file or directory (`deps = ["lib"]`)
//!   as the target of the containing package, which is what Bazel does; HG leaves it unresolved.
//! - An apparent repository that maps to the main repository (`@my_module//x`) resolves in the main repository even
//!   when written inside an external repository (HG used the containing repository).
//! - Likewise an explicit `@//x` / `@@//x` resolves in the main repository (Bazel semantics); only `//x` stays in the
//!   repository of the containing file. `"@"` / `"@@"` alone are [`LabelError::Invalid`].
//! - [`Resolver`] reports [`Resolved::Unknown`] (not `Unresolved`) while repository knowledge is missing: an apparent
//!   name under [`RepoMode::Unknown`], or an unmapped external repository without an output base. Target names with
//!   `.`/`..` segments never resolve (Bazel rejects them).

use gd_core::{Vfs, paths};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub mod glob;
pub mod patterns;
mod resolve;

#[cfg(test)]
mod tests;

pub use resolve::Resolver;

const PATH_SEGMENT_SEPARATOR: char = '/';
const ALL_PACKAGES_BENEATH: &str = "...";
const SYNTHETIC_TAG: &str = "[synthetic]";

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
    /// `//a/b` → `["a", "b"]`; the root package is empty.
    Exact(Vec<String>),
    /// `//a/b/...` → `["a", "b"]` (without the `...` segment).
    Recursive(Vec<String>),
}

impl PackageSpec {
    /// The package segments (without the trailing `...` of a recursive package).
    pub fn segments(&self) -> &[String] {
        match self {
            Self::Exact(s) | Self::Recursive(s) => s,
        }
    }
}

impl fmt::Display for PackageSpec {
    /// HG `Package.toString` / `AllPackagesBeneath.toString`: `a/b`, `a/b/...`, `...`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exact(s) => f.write_str(&s.join("/")),
            Self::Recursive(s) if s.is_empty() => f.write_str(ALL_PACKAGES_BENEATH),
            Self::Recursive(s) => write!(f, "{}/{ALL_PACKAGES_BENEATH}", s.join("/")),
        }
    }
}

/// The target part.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TargetSpec {
    /// `:name` (the name may contain `/`).
    Single(String),
    /// `:all`, `:...`
    AllRules,
    /// `:*`, `:all-targets`
    AllTargets,
    /// No `:` — the last package segment.
    Implicit,
}

impl fmt::Display for TargetSpec {
    /// HG `TargetType.toString`: the name, `all`, `*` or nothing.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Single(n) => f.write_str(n),
            Self::AllRules => f.write_str("all"),
            Self::AllTargets => f.write_str("*"),
            Self::Implicit => Ok(()),
        }
    }
}

/// A parsed label or target pattern.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Label {
    /// `None` = relative label (`:foo`, `foo`, `sub:x`).
    pub repo: Option<Repo>,
    /// Package part (`//a/b`, `//a/...`; relative: the path before `:`).
    pub package: PackageSpec,
    /// Target part.
    pub target: TargetSpec,
}

/// Why [`parse`] rejected a string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LabelError {
    /// Empty or whitespace-only input.
    Empty,
    /// Target names must not contain spaces (package names may).
    SpaceInTarget,
    /// `//a/...:b` — a single target in a recursive package.
    WildcardWithTarget,
    /// Anything else (message without the "invalid label:" prefix).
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

impl std::error::Error for LabelError {}

/// HG `LabelParser.parseImpl` (`Label.kt:241-286`), step by step:
/// 1. trim, strip all leading `@`;
/// 2. repo = text before the first `//` (empty when there is none), path = text after it (everything when none);
/// 3. package = path before the first `:`; target = text after it, else the last package segment;
/// 4. a space in the target name is an error;
/// 5. package segments = non-empty `/` parts; a trailing `...` makes the package recursive;
/// 6. `*`/`all-targets` → [`TargetSpec::AllTargets`], `all`/`...` → [`TargetSpec::AllRules`], explicit `:` →
///    [`TargetSpec::Single`], else [`TargetSpec::Implicit`]; recursive package + single target is an error;
/// 7. no `//` in the input → relative label (repo `None`; so `"@foo"` is the relative label `foo`), else empty repo →
///    [`Repo::Main`], leading `@@` → [`Repo::Canonical`], else [`Repo::Apparent`].
///
/// Documented HG quirks that are kept: `"foo//bar"` parses as `@foo//bar`; `"//pkg/all"` is `//pkg/all:all` (the
/// implicit target name `all` is the wildcard); `"sub:x"` is a relative label with package `sub`.
pub fn parse(s: &str) -> Result<Label, LabelError> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(LabelError::Empty);
    }
    if trimmed.ends_with(SYNTHETIC_TAG) {
        return Err(LabelError::Invalid(format!("synthetic label \"{trimmed}\"")));
    }
    let normalized = trimmed.trim_start_matches('@');
    if normalized.is_empty() {
        return Err(LabelError::Invalid(format!("no repository, package or target in \"{trimmed}\"")));
    }
    let (repo_name, path_and_name) = normalized.split_once("//").unwrap_or(("", normalized));
    let explicit_target = path_and_name.split_once(':');
    let package_path = explicit_target.map_or(path_and_name, |(p, _)| p);
    let default_target = package_path.rsplit_once(PATH_SEGMENT_SEPARATOR).map_or(package_path, |(_, n)| n);
    let target_name = explicit_target.map_or(default_target, |(_, t)| t);
    if target_name.contains(' ') {
        return Err(LabelError::SpaceInTarget);
    }

    let mut segments: Vec<String> =
        package_path.split(PATH_SEGMENT_SEPARATOR).filter(|s| !s.is_empty()).map(str::to_string).collect();
    let package = if segments.last().is_some_and(|s| s == ALL_PACKAGES_BENEATH) {
        segments.pop();
        PackageSpec::Recursive(segments)
    } else {
        PackageSpec::Exact(segments)
    };

    let target = match target_name {
        "*" | "all-targets" => TargetSpec::AllTargets,
        "all" | ALL_PACKAGES_BENEATH => TargetSpec::AllRules,
        _ if explicit_target.is_some() => {
            if target_name.is_empty() {
                return Err(LabelError::Invalid(format!("empty target name in \"{trimmed}\"")));
            }
            TargetSpec::Single(target_name.to_string())
        }
        _ => TargetSpec::Implicit,
    };
    if matches!(package, PackageSpec::Recursive(_)) && matches!(target, TargetSpec::Single(_)) {
        return Err(LabelError::WildcardWithTarget);
    }

    if !trimmed.contains("//") {
        return Ok(Label { repo: None, package, target });
    }
    let repo = if repo_name.is_empty() {
        Repo::Main
    } else if trimmed.starts_with("@@") {
        Repo::Canonical(repo_name.to_string())
    } else {
        Repo::Apparent(repo_name.to_string())
    };
    Ok(Label { repo: Some(repo), package, target })
}

impl std::str::FromStr for Label {
    type Err = LabelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse(s)
    }
}

impl fmt::Display for Label {
    /// HG `toString`: `@@c//a/b:t`, `@a//a/b`, `//a/...:all`; relative labels print without `//` (`:t`, `sub:x`,
    /// `foo.cc`). The main repository prints as `//…`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repo {
            None => {}
            Some(Repo::Main) => f.write_str("//")?,
            Some(Repo::Apparent(a)) => write!(f, "@{a}//")?,
            Some(Repo::Canonical(c)) => write!(f, "@@{c}//")?,
        }
        write!(f, "{}", self.package)?;
        match &self.target {
            TargetSpec::Implicit => Ok(()),
            t => write!(f, ":{t}"),
        }
    }
}

impl Label {
    /// `true` for `:foo`, `foo`, `sub:x` (no `//` in the text).
    pub fn is_relative(&self) -> bool {
        self.repo.is_none()
    }

    /// HG `singleTarget()`: the name of a single target; `Implicit` → last package segment. `None` for wildcards and
    /// for an implicit target without package segments (`//`, `@r//`).
    pub fn target_name(&self) -> Option<&str> {
        match &self.target {
            TargetSpec::Single(n) => Some(n),
            TargetSpec::Implicit => match &self.package {
                PackageSpec::Exact(s) => s.last().map(String::as_str),
                PackageSpec::Recursive(_) => None,
            },
            TargetSpec::AllRules | TargetSpec::AllTargets => None,
        }
    }

    /// `"a/b"` (package segments joined; without `...` for recursive packages).
    pub fn package_path(&self) -> String {
        self.package.segments().join("/")
    }

    /// Whether the label is a pattern (`...`, `:all`, `:*`).
    pub fn is_wildcard(&self) -> bool {
        matches!(self.package, PackageSpec::Recursive(_))
            || matches!(self.target, TargetSpec::AllRules | TargetSpec::AllTargets)
    }

    /// `"@@repo//a:b"` (HG `toCanonicalLabel` + `toString`). `from_repo` is the canonical name of the repository the
    /// label is written in: `//a:b` there becomes `@@<from_repo>//a:b`. Apparent names are mapped through `mapping`
    /// (in WORKSPACE mode they are already canonical). `None` for relative labels, unknown apparent repositories and an
    /// implicit target without package segments.
    pub fn to_canonical_string(&self, mapping: &RepoMapping, from_repo: &str) -> Option<String> {
        let canonical = match self.repo.as_ref()? {
            Repo::Main => from_repo,
            Repo::Apparent(a) => mapping.canonical_of_apparent(a)?,
            Repo::Canonical(c) => c.as_str(),
        };
        let target = match &self.target {
            TargetSpec::Implicit => self.target_name()?.to_string(),
            t => t.to_string(),
        };
        Some(format!("@@{canonical}//{}:{target}", self.package))
    }

    /// HG `toShortString(repoMapping)`: canonical repositories are shown by their apparent name when the mapping
    /// knows one, the main repository has no `@`, and `:target` is omitted when it is implicit or equals the last
    /// package segment. Relative labels print as written.
    pub fn display_short(&self, mapping: &RepoMapping) -> String {
        let repo = match &self.repo {
            None => return self.to_string(),
            Some(r) => r,
        };
        let repo_part = match repo {
            Repo::Main => String::new(),
            Repo::Apparent(a) => format!("@{a}"),
            Repo::Canonical(c) => match mapping.apparent_of(c) {
                Some(a) if !a.is_empty() => format!("@{a}"),
                _ => format!("@@{c}"),
            },
        };
        let target_part = match (&self.target, &self.package) {
            (TargetSpec::Implicit, _) => String::new(),
            (TargetSpec::Single(n), PackageSpec::Exact(segs))
                if segs.last().map(String::as_str).unwrap_or("") == n.as_str() =>
            {
                String::new()
            }
            (t, _) => format!(":{t}"),
        };
        format!("{repo_part}//{}{target_part}", self.package)
    }
}

/// HG `LabelValidator.isTargetNameValid`: non-empty and every character in
/// `[a-zA-Z0-9!%\-@^_"#$&'()*+,;<=>?\[\]{}|~/.]`.
pub fn validate_target_name(name: &str) -> bool {
    const PUNCT: &str = "!%-@^_\"#$&'()*+,;<=>?[]{}|~/.";
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || PUNCT.contains(c))
}

/// How repository names are resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum RepoMode {
    /// `bazel mod dump_repo_mapping` succeeded.
    Bzlmod,
    /// WORKSPACE mode: apparent names are canonical names (HG `RepoMappingDisabled`).
    Workspace,
    /// Not known yet (before `bazel info`), or [`RepoMapping::main_only`].
    Unknown,
}

/// Apparent ↔ canonical repository names and repository locations (HG `BzlmodRepoMapping`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RepoMapping {
    /// How apparent names resolve.
    pub mode: RepoMode,
    /// Root module view; `"" -> ""`.
    pub apparent_to_canonical: BTreeMap<String, String>,
    /// `"" ->` workspace root; others absolute.
    pub canonical_to_path: BTreeMap<String, String>,
    /// Canonical names with source paths.
    pub local_repos: BTreeSet<String>,
}

impl RepoMapping {
    /// Only the main repository (`"" -> ""`, `"" -> workspace_root`); mode [`RepoMode::Unknown`].
    pub fn main_only(workspace_root: &str) -> Self {
        RepoMapping {
            mode: RepoMode::Unknown,
            apparent_to_canonical: BTreeMap::from([(String::new(), String::new())]),
            canonical_to_path: BTreeMap::from([(String::new(), paths::normalize(workspace_root))]),
            local_repos: BTreeSet::new(),
        }
    }

    /// Canonical name of an apparent name of the root module. `""` always maps to `""` (HG fallback map).
    pub fn canonical_of(&self, apparent: &str) -> Option<&str> {
        match self.apparent_to_canonical.get(apparent) {
            Some(c) => Some(c),
            None if apparent.is_empty() => Some(""),
            None => None,
        }
    }

    /// [`RepoMapping::canonical_of`], plus the WORKSPACE-mode identity (there apparent names are canonical).
    fn canonical_of_apparent<'a>(&'a self, apparent: &'a str) -> Option<&'a str> {
        match self.canonical_of(apparent) {
            Some(c) => Some(c),
            None if self.mode == RepoMode::Workspace => Some(apparent),
            None => None,
        }
    }

    /// An apparent name for `canonical` (HG `canonicalRepoNameToApparentName`). Several apparent names may map to the
    /// same canonical repository (e.g. `""` and the root module name both map to `""`): the shortest wins, ties by
    /// name. `""` → `""` when nothing else is known.
    pub fn apparent_of(&self, canonical: &str) -> Option<&str> {
        let best = self
            .apparent_to_canonical
            .iter()
            .filter(|(_, c)| c.as_str() == canonical)
            .map(|(a, _)| a.as_str())
            .min_by(|a, b| a.len().cmp(&b.len()).then(a.cmp(b)));
        match best {
            Some(a) => Some(a),
            None if canonical.is_empty() => Some(""),
            None => None,
        }
    }

    /// The directory of a canonical repository: `canonical_to_path`, else (for non-main repositories)
    /// `output_base/external/<c>` (HG `RepoMapping.kt:130-146`).
    pub fn repo_path(&self, canonical: &str, output_base: Option<&str>) -> Option<String> {
        if let Some(p) = self.canonical_to_path.get(canonical) {
            return Some(paths::normalize(p));
        }
        if canonical.is_empty() {
            return None;
        }
        output_base.map(|ob| paths::normalize(&format!("{ob}/external/{canonical}")))
    }

    /// Canonical name whose path contains `abs` (the deepest one when repository directories nest, e.g. a
    /// `local_path_override` inside the workspace).
    pub fn repo_of_path(&self, abs: &str) -> Option<&str> {
        let abs = paths::normalize(abs);
        self.canonical_to_path
            .iter()
            .filter(|(_, p)| paths::is_within(&paths::normalize(p), &abs))
            .max_by_key(|(_, p)| paths::normalize(p).len())
            .map(|(c, _)| c.as_str())
    }

    /// The canonical name of the repository rooted exactly at `root` (HG `canonicalRepoNameToPath.reverse()[root]`),
    /// falling back to `<output_base>/external/<c>`.
    pub fn repo_at(&self, root: &str, output_base: Option<&str>) -> Option<String> {
        let root_n = paths::normalize(root);
        if let Some((c, _)) = self.canonical_to_path.iter().find(|(_, p)| paths::normalize(p) == root_n) {
            return Some(c.clone());
        }
        let ext = paths::normalize(&format!("{}/external", output_base?));
        let name = paths::strip_root(&ext, &root_n)?;
        if name.is_empty() || name.contains('/') { None } else { Some(name.to_string()) }
    }
}

/// Files that mark a repository root (HG `Constants.WORKSPACE_FILE_NAMES`).
pub const WORKSPACE_FILES: [&str; 4] = ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod"];
/// Additional repository-boundary marker accepted by [`find_repo_root`].
pub const REPO_MARKER: &str = "REPO.bazel";
/// `BUILD.bazel` wins.
pub const BUILD_FILES: [&str; 2] = ["BUILD.bazel", "BUILD"];

/// A package found by [`find_package`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PackageInfo {
    /// Absolute repository root.
    pub repo_root: String,
    /// `""` = root package.
    pub package: String,
    /// Absolute path of the BUILD file.
    pub build_file: String,
}

/// Result of a file-system probe that may hit an unknown [`Vfs`] answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Probe<T> {
    Found(T),
    Absent,
    Unknown,
}

/// The directory a search for `path` starts in: `path` itself when it is a directory, else its parent.
pub(crate) fn start_dir(vfs: &dyn Vfs, path: &str) -> Probe<String> {
    let p = paths::normalize(path);
    match vfs.is_dir(&p) {
        Some(true) => Probe::Found(p),
        Some(false) => parent_probe(&p),
        None => match vfs.is_file(&p) {
            Some(true) => parent_probe(&p),
            _ => Probe::Unknown,
        },
    }
}

fn parent_probe(p: &str) -> Probe<String> {
    match paths::parent(p) {
        Some(d) => Probe::Found(d.to_string()),
        None => Probe::Absent,
    }
}

/// HG `findBuildFile(packageDir)`: the first of [`BUILD_FILES`] that is a regular file. An unknown answer for a
/// file that would win makes the result unknown.
pub(crate) fn build_file_probe(vfs: &dyn Vfs, dir: &str) -> Probe<String> {
    for name in BUILD_FILES {
        let f = paths::join(dir, name);
        match vfs.is_file(&f) {
            Some(true) => return Probe::Found(f),
            Some(false) => {}
            None => return Probe::Unknown,
        }
    }
    Probe::Absent
}

/// HG `findContainingBazelRepo` + `REPO.bazel`: nearest ancestor directory (starting at `path`) with a marker file.
pub(crate) fn repo_root_probe(vfs: &dyn Vfs, path: &str) -> Probe<String> {
    let mut dir = match start_dir(vfs, path) {
        Probe::Found(d) => d,
        other => return other,
    };
    loop {
        for name in WORKSPACE_FILES.iter().chain(std::iter::once(&REPO_MARKER)) {
            match vfs.is_file(&paths::join(&dir, name)) {
                Some(true) => return Probe::Found(dir),
                Some(false) => {}
                None => return Probe::Unknown,
            }
        }
        match paths::parent(&dir) {
            Some(p) => dir = p.to_string(),
            None => return Probe::Absent,
        }
    }
}

/// HG `findContainingPackage` / `findBuildFilePathFor`: nearest ancestor directory (starting at `path`) with a BUILD
/// file, not going above `stop_at` when given. Returns `(package dir, build file)`.
pub(crate) fn package_probe(vfs: &dyn Vfs, path: &str, stop_at: Option<&str>) -> Probe<(String, String)> {
    let mut dir = match start_dir(vfs, path) {
        Probe::Found(d) => d,
        Probe::Absent => return Probe::Absent,
        Probe::Unknown => return Probe::Unknown,
    };
    let stop = stop_at.map(paths::normalize);
    if let Some(s) = &stop
        && !paths::is_within(s, &dir)
    {
        return Probe::Absent;
    }
    loop {
        match build_file_probe(vfs, &dir) {
            Probe::Found(b) => return Probe::Found((dir, b)),
            Probe::Unknown => return Probe::Unknown,
            Probe::Absent => {}
        }
        if stop.as_deref() == Some(dir.as_str()) {
            return Probe::Absent;
        }
        match paths::parent(&dir) {
            Some(p) => dir = p.to_string(),
            None => return Probe::Absent,
        }
    }
}

/// Nearest ancestor (starting at `path` itself when it is a directory) with one of [`WORKSPACE_FILES`] or a
/// `REPO.bazel` marker. `None` when there is none or a [`Vfs`] answer was unknown.
pub fn find_repo_root(vfs: &dyn Vfs, path: &str) -> Option<String> {
    match repo_root_probe(vfs, path) {
        Probe::Found(r) => Some(r),
        Probe::Absent | Probe::Unknown => None,
    }
}

/// Nearest ancestor directory with a BUILD file, inside the repository that contains `path` (the search stops at
/// the repository root). `None` when there is none or a [`Vfs`] answer was unknown.
pub fn find_package(vfs: &dyn Vfs, path: &str) -> Option<PackageInfo> {
    let Probe::Found(repo_root) = repo_root_probe(vfs, path) else { return None };
    let Probe::Found((dir, build_file)) = package_probe(vfs, path, Some(&repo_root)) else { return None };
    let package = paths::strip_root(&repo_root, &dir)?.to_string();
    Some(PackageInfo { repo_root, package, build_file })
}

/// The BUILD file of `dir` ([`BUILD_FILES`] order). `None` when there is none or a [`Vfs`] answer was unknown.
pub fn build_file_in(vfs: &dyn Vfs, dir: &str) -> Option<String> {
    match build_file_probe(vfs, &paths::normalize(dir)) {
        Probe::Found(b) => Some(b),
        Probe::Absent | Probe::Unknown => None,
    }
}

/// Outcome of [`Resolver::resolve`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Resolved {
    /// A target `name` declared (or generated by a macro) in `build_file`; the caller locates the `name = "…"`
    /// literal and falls back to the BUILD file itself when there is none (HG fallback for macro targets).
    Target {
        /// Absolute path of the BUILD file.
        build_file: String,
        /// Target name (may contain `/`).
        name: String,
    },
    /// A regular file (source file, `.bzl`).
    File(String),
    /// A wildcard label (`//a/...`, `//a:all`): the BUILD file of the named package.
    Package {
        /// Absolute path of the BUILD file.
        build_file: String,
    },
    /// Definitely does not resolve (message for logs/hover).
    Unresolved(String),
    /// A `Vfs` answer was `None`: never report as unresolved.
    Unknown,
}
