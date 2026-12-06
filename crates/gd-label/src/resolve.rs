//! Label → file-system resolution (HG `LabelResolveUtils.kt`, `BazelLabelReference.bindToElement`,
//! `BazelRepoMappingUtils.calculateLabel`).

use crate::{
    Label, PackageSpec, Probe, Repo, RepoMapping, RepoMode, Resolved, TargetSpec, build_file_probe, package_probe,
    parse, repo_root_probe,
};
use gd_core::{Vfs, paths};

/// Label resolution over a [`Vfs`].
#[derive(Clone, Copy)]
pub struct Resolver<'a> {
    /// File-system view (unknown answers are honoured).
    pub vfs: &'a dyn Vfs,
    /// Repository names and locations.
    pub mapping: &'a RepoMapping,
    /// `bazel info output_base`: external repositories live in `<output_base>/external/<canonical>`.
    pub output_base: Option<&'a str>,
}

fn unresolved(msg: impl Into<String>) -> Resolved {
    Resolved::Unresolved(msg.into())
}

impl<'a> Resolver<'a> {
    /// HG `resolveLabel`: `only_files` = inside `load()`. For targets returns the BUILD file + name; the caller
    /// (sema) locates the `name = "…"` literal by parsing that BUILD file.
    ///
    /// - Absolute labels (`//`, `@a//`, `@@c//`): the repository root is the repository containing `containing_file`
    ///   for `//…` (so `//x` inside an external repository stays there), else the mapped path of the canonical
    ///   repository (`canonical_to_path`, then `<output_base>/external/<c>`); the package directory must exist and
    ///   contain a BUILD file.
    /// - Relative labels: the containing package is the nearest ancestor of `containing_file` with a BUILD file; the
    ///   package path is looked up below it. A regular file with an implicit target is that file (`"sub/x.txt"`); a
    ///   directory with a BUILD file is that sub-package (`"sub:x"`, HG's lenient extension). A one-segment name that
    ///   is neither (`"lib"`) is the target `:lib` of the containing package (extension, Bazel semantics).
    /// - Inside the BUILD file's package: a regular file named like the target wins ([`Resolved::File`]; Bazel forbids
    ///   a rule and a file of the same name, so HG's "rule first" order gives the same answer); otherwise
    ///   [`Resolved::Target`] (not with `only_files`); wildcard targets give [`Resolved::Package`].
    ///
    /// Any `None` from the [`Vfs`] on the way yields [`Resolved::Unknown`].
    pub fn resolve(&self, label_text: &str, containing_file: &str, only_files: bool) -> Resolved {
        let label = match parse(label_text) {
            Ok(l) => l,
            Err(e) => return unresolved(e.to_string()),
        };
        if let Some(msg) = invalid_target_path(&label) {
            return unresolved(msg);
        }
        match &label.repo {
            Some(repo) => {
                let repo = main_or_containing(repo, label_text);
                self.resolve_absolute(&label, &repo, containing_file, only_files)
            }
            None => self.resolve_relative(&label, containing_file, only_files),
        }
    }

    /// HG `resolveFileTargetToVirtualFile` (VFS-only; used by indexes, document links and tests): the regular file a
    /// label names, else `Unresolved`; directories and rules never resolve.
    pub fn resolve_file(&self, label_text: &str, containing_file: &str) -> Resolved {
        let label = match parse(label_text) {
            Ok(l) => l,
            Err(e) => return unresolved(e.to_string()),
        };
        if let Some(msg) = invalid_target_path(&label) {
            return unresolved(msg);
        }
        let (dir, name) = match &label.repo {
            Some(repo) => {
                let repo = main_or_containing(repo, label_text);
                let dir = match self.referred_package_dir(&label, &repo, containing_file) {
                    Probe::Found(d) => d,
                    Probe::Absent => return unresolved(format!("no package for {label}")),
                    Probe::Unknown => return Resolved::Unknown,
                };
                (dir, label.target.to_string_or_implicit(&label.package))
            }
            None => {
                let pkg_dir = match package_probe(self.vfs, containing_file, None) {
                    Probe::Found((d, _)) => d,
                    Probe::Absent => return unresolved("no containing package"),
                    Probe::Unknown => return Resolved::Unknown,
                };
                let referred = relative_target_dir(&pkg_dir, &label.package);
                match self.vfs.is_file(&referred) {
                    Some(true) if label.target == TargetSpec::Implicit => return Resolved::File(referred),
                    Some(_) => {}
                    None => return Resolved::Unknown,
                }
                (referred, label.target.to_string_or_implicit(&label.package))
            }
        };
        if name.is_empty() {
            return unresolved(format!("{label} names no file"));
        }
        let file = paths::join(&dir, &name);
        match self.vfs.is_file(&file) {
            Some(true) => Resolved::File(file),
            Some(false) => unresolved(format!("{file} is not a file")),
            None => Resolved::Unknown,
        }
    }

    /// `"@@c//pkg:rel/path"` for a file (HG `bindToElement`): repository root of the file, nearest BUILD file below
    /// that root, canonical name of the root. Turn it into the short form with
    /// `parse(..).display_short(mapping)`. `None` if any part is unknown or missing.
    pub fn label_for_file(&self, abs: &str) -> Option<String> {
        let abs = paths::normalize(abs);
        let Probe::Found(root) = repo_root_probe(self.vfs, &abs) else { return None };
        let canonical = self.mapping.repo_at(&root, self.output_base)?;
        let Probe::Found((pkg_dir, _)) = package_probe(self.vfs, &abs, Some(&root)) else { return None };
        let package = paths::strip_root(&root, &pkg_dir)?;
        let target = paths::strip_root(&pkg_dir, &abs)?;
        if target.is_empty() {
            return None;
        }
        Some(format!("@@{canonical}//{package}:{target}"))
    }

    /// `"@@c//pkg:name"` for a target declared in `build_file` (HG `calculateLabel`).
    pub fn label_for_target(&self, build_file: &str, name: &str) -> Option<String> {
        let build_file = paths::normalize(build_file);
        let pkg_dir = paths::parent(&build_file)?;
        let Probe::Found(root) = repo_root_probe(self.vfs, pkg_dir) else { return None };
        let canonical = self.mapping.repo_at(&root, self.output_base)?;
        let package = paths::strip_root(&root, pkg_dir)?;
        Some(format!("@@{canonical}//{package}:{name}"))
    }

    /// HG `findReferredPackage`: the package directory of an absolute label (it need not exist).
    ///
    /// `repo` is [`Repo::Main`] for `//…` (the repository containing `containing_file`) and `Canonical("")` for an
    /// explicit `@//…` / `@@//…` (always the main repository, also from inside an external repository).
    /// Missing knowledge is not a negative claim: an apparent name while the mapping is still
    /// [`RepoMode::Unknown`], or an unmapped external repository without a known output base, is unknown.
    fn referred_package_dir(&self, label: &Label, repo: &Repo, containing_file: &str) -> Probe<String> {
        let canonical: Option<&str> = match repo {
            Repo::Main => None,
            Repo::Apparent(a) => match self.mapping.canonical_of_apparent(a) {
                Some(c) => Some(c),
                None if self.mapping.mode == RepoMode::Unknown => return Probe::Unknown,
                None => return Probe::Absent,
            },
            Repo::Canonical(c) => Some(c.as_str()),
        };
        let root = match canonical {
            None if !containing_file.is_empty() => match repo_root_probe(self.vfs, containing_file) {
                Probe::Found(r) => r,
                other => return other,
            },
            c => match self.mapping.repo_path(c.unwrap_or(""), self.output_base) {
                Some(p) => p,
                None if c.is_some_and(|c| !c.is_empty()) && self.output_base.is_none() => return Probe::Unknown,
                None => return Probe::Absent,
            },
        };
        Probe::Found(paths::join(&root, &label.package_path()))
    }

    fn resolve_absolute(&self, label: &Label, repo: &Repo, containing_file: &str, only_files: bool) -> Resolved {
        // HG `toCanonicalLabel` fails for `//` / `@r//` (no target at all).
        if label.target == TargetSpec::Implicit && label.target_name().is_none() {
            return unresolved(format!("{label} names no target"));
        }
        let pkg_dir = match self.referred_package_dir(label, repo, containing_file) {
            Probe::Found(d) => d,
            Probe::Absent => return unresolved(format!("unknown repository in {label}")),
            Probe::Unknown => return Resolved::Unknown,
        };
        match self.vfs.is_dir(&pkg_dir) {
            Some(true) => {}
            Some(false) => return unresolved(format!("no package directory {pkg_dir}")),
            None => return Resolved::Unknown,
        }
        match build_file_probe(self.vfs, &pkg_dir) {
            Probe::Found(b) => self.in_package(label, &pkg_dir, b, only_files),
            Probe::Absent => unresolved(format!("no BUILD file in {pkg_dir}")),
            Probe::Unknown => Resolved::Unknown,
        }
    }

    fn resolve_relative(&self, label: &Label, containing_file: &str, only_files: bool) -> Resolved {
        let (pkg_dir, build_file) = match package_probe(self.vfs, containing_file, None) {
            Probe::Found(p) => p,
            Probe::Absent => return unresolved("no containing package"),
            Probe::Unknown => return Resolved::Unknown,
        };
        if label.package.segments().is_empty() && matches!(label.package, PackageSpec::Exact(_)) {
            return self.in_package(label, &pkg_dir, build_file, only_files);
        }
        let referred = relative_target_dir(&pkg_dir, &label.package);
        match self.vfs.is_file(&referred) {
            Some(true) if label.target == TargetSpec::Implicit => return Resolved::File(referred),
            Some(true) => return unresolved(format!("{referred} is a file, not a package")),
            Some(false) => {}
            None => return Resolved::Unknown,
        }
        match self.vfs.is_dir(&referred) {
            Some(true) => match build_file_probe(self.vfs, &referred) {
                Probe::Found(b) => self.in_package(label, &referred, b, only_files),
                Probe::Absent => unresolved(format!("no BUILD file in {referred}")),
                Probe::Unknown => Resolved::Unknown,
            },
            Some(false) => match (&label.package, &label.target) {
                (PackageSpec::Exact(segs), TargetSpec::Implicit) if segs.len() == 1 && !only_files => {
                    let name = segs.first().cloned().unwrap_or_default();
                    Resolved::Target { build_file, name }
                }
                _ => unresolved(format!("{referred} does not exist")),
            },
            None => Resolved::Unknown,
        }
    }

    /// Steps 3a–3c of HG `resolveLabel` for a package directory with a BUILD file.
    fn in_package(&self, label: &Label, pkg_dir: &str, build_file: String, only_files: bool) -> Resolved {
        let Some(name) = label.target_name() else {
            return if only_files {
                unresolved(format!("{label} is not a file"))
            } else {
                Resolved::Package { build_file }
            };
        };
        let file = paths::join(pkg_dir, name);
        match (self.vfs.is_file(&file), only_files) {
            (Some(true), _) => Resolved::File(file),
            (Some(false), true) => unresolved(format!("{file} does not exist")),
            (None, true) => Resolved::Unknown,
            (_, false) => Resolved::Target { build_file, name: name.to_string() },
        }
    }
}

/// Explicit `@//…` / `@@//…` always names the main repository (Bazel), unlike `//…`, which stays in the repository
/// of the containing file. [`parse`] maps both to [`Repo::Main`]; tell them apart by the text. (HG treats `@//` like
/// `//`.)
fn main_or_containing(repo: &Repo, label_text: &str) -> Repo {
    match repo {
        Repo::Main if label_text.trim_start().starts_with('@') => Repo::Canonical(String::new()),
        r => r.clone(),
    }
}

/// Bazel target names must not contain `.`/`..` segments, so `//pkg:../x` never names a file outside `pkg`.
fn invalid_target_path(label: &Label) -> Option<String> {
    match &label.target {
        TargetSpec::Single(n) if n.split('/').any(|s| s == ".." || s == ".") => {
            Some(format!("invalid target name \"{n}\" (up-level reference)"))
        }
        _ => None,
    }
}

/// `containing package / package path` of a relative label (a recursive package keeps its literal `...`).
fn relative_target_dir(pkg_dir: &str, package: &PackageSpec) -> String {
    let rel = package.to_string();
    if rel.is_empty() { paths::normalize(pkg_dir) } else { paths::join(pkg_dir, &rel) }
}

impl TargetSpec {
    /// HG `Label.targetName`: the single name, `all`, `*`, or (implicit) the last package segment / `...`.
    fn to_string_or_implicit(&self, package: &PackageSpec) -> String {
        match (self, package) {
            (TargetSpec::Implicit, PackageSpec::Exact(s)) => s.last().cloned().unwrap_or_default(),
            (TargetSpec::Implicit, PackageSpec::Recursive(_)) => "...".to_string(),
            (t, _) => t.to_string(),
        }
    }
}
