//! `glob()` evaluation: port of HG `StarlarkGlob.kt` (itself Bazel's `UnixGlob`, Apache-2.0) and the argument rules
//! of `StarlarkGlobCall.kt`.
//!
//! Derived from code Copyright 2014 The Bazel Authors and JetBrains s.r.o., Apache License 2.0 (see NOTICE).
//!
//! Patterns support `*` and `?` inside a segment and `**` as a whole segment (zero or more directories); `[a-z]`
//! ranges are not supported. A file name starting with `.` must be matched by a pattern starting with `.` (except by
//! the bare `*` / `**`). The walk never enters sub-packages (directories with a BUILD file).

use crate::{Probe, build_file_probe};
use gd_core::{Vfs, paths};
use std::collections::{BTreeSet, HashSet};

/// The arguments of one `glob(...)` call.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct GlobSpec {
    /// `include = […]` or the first positional list.
    pub include: Vec<String>,
    /// `exclude = […]`.
    pub exclude: Vec<String>,
    /// `exclude_directories`: HG treats only a literal `0` as `false`; the default is `true` (callers set it).
    pub exclude_directories: bool,
    /// Literal `allow_empty = True/False`; `None` → [`default_allow_empty`].
    pub allow_empty: Option<bool>,
}

/// HG `GlobPatternValidator.validate`: `Some(message)` for an invalid pattern.
pub fn validate_pattern(pattern: &str) -> Option<String> {
    let error = if pattern.is_empty() {
        Some("pattern cannot be empty".to_string())
    } else if pattern.starts_with('/') {
        Some("pattern cannot be absolute".to_string())
    } else if let Some(c) = pattern.chars().find(|c| matches!(c, '(' | ')' | '{' | '}' | '[' | ']')) {
        Some(format!("illegal character '{c}'"))
    } else {
        pattern.split('/').find_map(|segment| {
            if segment.is_empty() {
                Some("empty segment not permitted".to_string())
            } else if segment == "." || segment == ".." {
                Some(format!("segment '{segment}' not permitted"))
            } else if segment.contains("**") && segment != "**" {
                Some("recursive wildcard must be its own segment".to_string())
            } else {
                None
            }
        })
    };
    error.map(|e| format!("Invalid glob pattern: {e}"))
}

/// HG `StarlarkGlob.partMatches`: one path segment against one pattern segment.
pub fn part_matches(pattern: &str, s: &str) -> bool {
    if pattern.is_empty() || s.is_empty() {
        return false;
    }
    if pattern == "**" || pattern == "*" {
        return true;
    }
    if s.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    wildcard_match(pattern, s)
}

/// `*` = any run of characters, `?` = exactly one character (iterative, linear-ish backtracking).
fn wildcard_match(pattern: &str, s: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = s.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(&c) if c == '?' || Some(&c) == t.get(ti) => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    pi = sp + 1;
                    ti = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    p.get(pi..).is_some_and(|rest| rest.iter().all(|&c| c == '*'))
}

/// Whether the package-relative path `rel_path` matches `pattern` (Bazel `UnixGlob` semantics: `**` matches zero or
/// more whole segments). Invalid patterns ([`validate_pattern`]) match nothing.
///
/// Deviation: HG's `patternMatches` also accepts paths *below* a matching directory (`"a"` matches `"a/b"`); this is
/// the exact path matcher the walk in [`expand`] implies.
pub fn matches(pattern: &str, rel_path: &str) -> bool {
    if validate_pattern(pattern).is_some() || rel_path.is_empty() {
        return false;
    }
    let pat: Vec<&str> = pattern.split('/').collect();
    let path: Vec<&str> = rel_path.split('/').collect();
    // dp[i][j]: pat[i..] matches path[j..]; filled from the end.
    let (np, nt) = (pat.len(), path.len());
    let mut dp = vec![vec![false; nt + 1]; np + 1];
    if let Some(last) = dp.get_mut(np).and_then(|row| row.get_mut(nt)) {
        *last = true;
    }
    for i in (0..np).rev() {
        for j in (0..=nt).rev() {
            let at =
                |a: usize, b: usize, dp: &Vec<Vec<bool>>| dp.get(a).and_then(|r| r.get(b)).copied().unwrap_or(false);
            let seg = pat.get(i).copied().unwrap_or("");
            let v = if seg == "**" {
                at(i + 1, j, &dp) || (j < nt && at(i, j + 1, &dp))
            } else {
                j < nt && part_matches(seg, path.get(j).copied().unwrap_or("")) && at(i + 1, j + 1, &dp)
            };
            if let Some(cell) = dp.get_mut(i).and_then(|r| r.get_mut(j)) {
                *cell = v;
            }
        }
    }
    dp.first().and_then(|r| r.first()).copied().unwrap_or(false)
}

/// Package-relative matches of `spec` below `package_dir`, sorted; stops at sub-packages. Unknown [`Vfs`] answers
/// are treated as "nothing there" (use [`try_expand`] to detect them).
pub fn expand(vfs: &dyn Vfs, package_dir: &str, spec: &GlobSpec) -> Vec<String> {
    run(vfs, package_dir, spec).0
}

/// [`expand`], but `None` when any [`Vfs`] answer needed for the result was unknown.
pub fn try_expand(vfs: &dyn Vfs, package_dir: &str, spec: &GlobSpec) -> Option<Vec<String>> {
    let (out, unknown) = run(vfs, package_dir, spec);
    if unknown { None } else { Some(out) }
}

/// Explicit `--incompatible_disallow_empty_glob` (StarlarkSemantics) wins; else major < 8 (HG `isEmptyAllowed`,
/// which also answers `false` when the version is unknown).
pub fn default_allow_empty(version: Option<&gd_core::BazelVersion>, disallow_empty_glob: Option<bool>) -> bool {
    match (disallow_empty_glob, version) {
        (Some(disallow), _) => !disallow,
        (None, Some(v)) => v.major < 8,
        (None, None) => false,
    }
}

fn run(vfs: &dyn Vfs, package_dir: &str, spec: &GlobSpec) -> (Vec<String>, bool) {
    let base = paths::normalize(package_dir);
    let split = |ps: &[String]| -> Vec<Vec<String>> {
        ps.iter()
            .filter(|p| validate_pattern(p).is_none())
            .map(|p| p.split('/').map(str::to_string).collect())
            .collect()
    };
    let includes = split(&spec.include);
    if includes.is_empty() {
        return (Vec::new(), false);
    }
    let mut walker = Walker {
        vfs,
        base: &base,
        exclude_directories: spec.exclude_directories,
        unknown: false,
        visited: HashSet::new(),
    };
    match vfs.is_dir(&base) {
        Some(true) => {}
        Some(false) => return (Vec::new(), false),
        None => return (Vec::new(), true),
    }
    let included = walker.glob(&includes);
    if included.is_empty() {
        return (Vec::new(), walker.unknown);
    }
    let excluded = walker.glob(&split(&spec.exclude));
    (included.difference(&excluded).cloned().collect(), walker.unknown)
}

struct Walker<'a> {
    vfs: &'a dyn Vfs,
    base: &'a str,
    exclude_directories: bool,
    unknown: bool,
    /// `(directory or file, pattern index)` states already expanded for the current pattern. HG/Bazel's walk reaches
    /// the same state several times through `**` (zero-match plus one-segment match), which multiplies with every
    /// further `**`; the result is a set, so each state needs expanding once (keeps editor calls within budget).
    visited: HashSet<(String, usize)>,
}

impl Walker<'_> {
    fn glob(&mut self, patterns: &[Vec<String>]) -> BTreeSet<String> {
        let mut results = BTreeSet::new();
        for p in patterns {
            self.visited.clear();
            self.really_glob(self.base.to_string(), String::new(), true, p, 0, &mut results);
        }
        results
    }

    /// HG `dirPred`: the base itself, or a directory without a BUILD file.
    fn dir_allowed(&mut self, dir: &str) -> bool {
        if dir == self.base {
            return true;
        }
        match build_file_probe(self.vfs, dir) {
            Probe::Absent => true,
            Probe::Found(_) => false,
            Probe::Unknown => {
                self.unknown = true;
                false
            }
        }
    }

    /// HG `reallyGlob`: `reallyGlob base [] = {base}`, `reallyGlob base (x:xs) = ⋃ reallyGlob(f, xs) | f ∈ base/x`.
    fn really_glob(
        &mut self,
        abs: String,
        rel: String,
        is_dir: bool,
        parts: &[String],
        idx: usize,
        out: &mut BTreeSet<String>,
    ) {
        if !self.visited.insert((abs.clone(), idx)) {
            return;
        }
        if is_dir && !self.dir_allowed(&abs) {
            return;
        }
        let Some(pattern) = parts.get(idx) else {
            if !(self.exclude_directories && is_dir) && !rel.is_empty() {
                out.insert(rel);
            }
            return;
        };
        if !is_dir {
            return;
        }
        // `**` can match nothing at all: x/** matches x, **/y matches y, x/**/y matches x/y.
        if pattern == "**" {
            self.really_glob(abs.clone(), rel.clone(), true, parts, idx + 1, out);
        }
        if !pattern.contains('*') && !pattern.contains('?') {
            let child = paths::join(&abs, pattern);
            let child_rel = join_rel(&rel, pattern);
            match (self.vfs.is_dir(&child), self.vfs.is_file(&child)) {
                (Some(true), _) => self.really_glob(child, child_rel, true, parts, idx + 1, out),
                (_, Some(true)) => self.really_glob(child, child_rel, false, parts, idx + 1, out),
                (Some(false), Some(false)) => {}
                _ => self.unknown = true,
            }
            return;
        }
        let Some(children) = self.vfs.list_dir(&abs) else {
            self.unknown = true;
            return;
        };
        for child in children {
            let child_abs = paths::join(&abs, &child.name);
            let child_rel = join_rel(&rel, &child.name);
            if pattern == "**" && child.is_dir {
                self.really_glob(child_abs.clone(), child_rel.clone(), true, parts, idx, out);
            }
            if part_matches(pattern, &child.name) {
                if child.is_dir {
                    self.really_glob(child_abs, child_rel, true, parts, idx + 1, out);
                } else if idx + 1 == parts.len() {
                    out.insert(child_rel);
                }
            }
        }
    }
}

fn join_rel(rel: &str, name: &str) -> String {
    if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") }
}
