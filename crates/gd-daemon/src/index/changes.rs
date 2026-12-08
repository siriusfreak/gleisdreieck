//! Change sources and reconciliation (docs/DESIGN-v3-daemon.md §5.5): plugin `files.changed` events (BUILD/`.bzl`/
//! config changes debounced 2 s, source-file creations/deletions 10 s coalesced per package), reconciliation (git
//! paths with pathspecs, else a stat sweep plus a background T0 re-walk), the startup diff of a fresh T0 walk against
//! the persisted T0 state, and the application of `affected_packages` (§5.5.2): deltas, deletions, or `Full` = mark
//! everything stale + priority re-query + background rebuild (§5.5.3).
//!
//! Every path is re-read before it counts: a BUILD file whose content hash equals the one its package was indexed
//! with is no change (editor saves, `git checkout` touching mtimes). A `.bzl` whose reverse closure exceeds 1 000
//! packages and a package with more than 5 000 targets are re-queried only once their file has been unchanged on disk
//! for 10 s (S-6, S-7).

use super::t0_walk::{self, PkgIx, T0Graph, T0State, WalkResult};
use super::{Driver, Reindex, WalkPurpose};
use crate::security::argv::{GIT_ENV, GitCmd, git_argv, is_commit};
use gd_proto::{FileChange, FilesChangedReply};
use gd_store::{DeltaEntry, PackageDelta};
use gd_sync::affected::{Affected, Change, ChangeKind, Context, FullReason};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Pathspecs of the reconciliation (U-43).
pub const PATHSPECS: &[&str] = &[
    ":(glob)**/BUILD",
    ":(glob)**/BUILD.bazel",
    ":(glob)**/*.bzl",
    "MODULE.bazel",
    "MODULE.bazel.lock",
    "*.MODULE.bazel",
    "WORKSPACE*",
    "REPO.bazel",
    ".bazelignore",
    ".bazelrc",
    ":(glob)**/*.bazelrc",
    ".bazelversion",
];

/// A `.bzl` with a reverse closure above this many packages waits for its file to settle (S-7).
pub const WIDE_BZL: usize = 1000;
/// A package with more targets waits for its BUILD file to settle (S-6).
pub const HUGE_PACKAGE: u32 = 5000;

/// Debounced changes.
#[derive(Debug, Default)]
pub struct Pending {
    build: BTreeMap<String, ChangeKind>,
    build_due: Option<Instant>,
    src_pkgs: BTreeSet<String>,
    src_due: Option<Instant>,
    settle: BTreeMap<String, Instant>,
}

impl Pending {
    /// Something is due.
    pub fn due(&self, now: Instant) -> bool {
        self.deadline().is_some_and(|d| now >= d)
    }

    /// The next due time.
    pub fn deadline(&self) -> Option<Instant> {
        [self.build_due, self.src_due, self.settle.values().min().copied()].into_iter().flatten().min()
    }

    /// Nothing pending.
    pub fn is_empty(&self) -> bool {
        self.build.is_empty() && self.src_pkgs.is_empty() && self.settle.is_empty()
    }
}

/// Files whose changes matter to T1 (everything else is a source file).
pub fn is_index_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let root = !path.contains('/');
    matches!(name, "BUILD" | "BUILD.bazel" | "REPO.bazel" | "WORKSPACE" | "WORKSPACE.bazel" | "WORKSPACE.bzlmod")
        || name.ends_with(".bzl")
        || name == "MODULE.bazel"
        || (name.len() > ".MODULE.bazel".len() && name.ends_with(".MODULE.bazel"))
        || name == ".bazelrc"
        || name.ends_with(".bazelrc")
        || (root && matches!(name, ".bazelignore" | ".bazelversion" | ".bazeliskrc" | "MODULE.bazel.lock"))
}

fn kind_of(k: gd_proto::ChangeKind) -> ChangeKind {
    match k {
        gd_proto::ChangeKind::Created => ChangeKind::Created,
        gd_proto::ChangeKind::Deleted => ChangeKind::Deleted,
        _ => ChangeKind::Modified,
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// fnv1a64 of the `.bazelrc` chain texts.
fn rc_hash(files: &[(String, String)]) -> u64 {
    let mut b = Vec::new();
    for (p, t) in files {
        b.extend_from_slice(p.as_bytes());
        b.push(0);
        b.extend_from_slice(t.as_bytes());
        b.push(0);
    }
    gd_core::fnv1a64(&b)
}

/// The changes between the persisted T0 state and a fresh walk (startup reconciliation, §5.5.1 (a)): packages new,
/// gone, or whose BUILD hash differs from the one they were indexed with; `.bzl` files new, gone or changed.
pub fn diff_walk(prev: &T0State, walk: &WalkResult) -> Vec<Change> {
    let mut out = Vec::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for p in &walk.packages {
        seen.insert(p.pkg.as_str());
        match prev.packages.get(&p.pkg) {
            None => out.push(Change { path: p.build_file(), kind: ChangeKind::Created }),
            Some(x) if x.ix != PkgIx::Hint && x.indexed_hash != p.hash => {
                out.push(Change { path: p.build_file(), kind: ChangeKind::Modified })
            }
            Some(x) if x.build_name != p.build_name => {
                out.push(Change { path: p.build_file(), kind: ChangeKind::Modified })
            }
            _ => {}
        }
    }
    for (pkg, x) in &prev.packages {
        if !seen.contains(pkg.as_str()) {
            out.push(Change { path: t0_walk::join(pkg, &x.build_name), kind: ChangeKind::Deleted });
        }
    }
    let mut bseen: BTreeSet<&str> = BTreeSet::new();
    for b in &walk.bzls {
        bseen.insert(b.path.as_str());
        match prev.bzls.get(&b.path) {
            None if !prev.bzls.is_empty() || !prev.packages.is_empty() => {
                out.push(Change { path: b.path.clone(), kind: ChangeKind::Created })
            }
            Some(x) if x.hash != b.hash => out.push(Change { path: b.path.clone(), kind: ChangeKind::Modified }),
            _ => {}
        }
    }
    for p in prev.bzls.keys() {
        if !bseen.contains(p.as_str()) {
            out.push(Change { path: p.clone(), kind: ChangeKind::Deleted });
        }
    }
    let prev_roots: BTreeSet<&String> = prev.root_files.iter().collect();
    let now_roots: BTreeSet<&String> = walk.root_files.iter().collect();
    if !prev.root_files.is_empty() && prev_roots != now_roots {
        out.push(Change { path: "MODULE.bazel".into(), kind: ChangeKind::Modified });
    }
    out
}

/// Parses `git status --porcelain=v1 -z` (renames/copies carry the original path after the new one).
pub fn parse_status_z(out: &[u8]) -> Vec<String> {
    let mut v = Vec::new();
    let mut it = out.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(e) = it.next() {
        if e.len() < 4 {
            continue;
        }
        let xy = e.get(..2).unwrap_or_default();
        let path = String::from_utf8_lossy(e.get(3..).unwrap_or_default()).into_owned();
        v.push(path);
        if (xy.contains(&b'R') || xy.contains(&b'C'))
            && let Some(orig) = it.next()
        {
            v.push(String::from_utf8_lossy(orig).into_owned());
        }
    }
    v
}

/// Parses `git diff --name-only -z`.
pub fn parse_names_z(out: &[u8]) -> Vec<String> {
    out.split(|&b| b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
}

/// `core.fsmonitor` of a git config names a hook (a command) rather than the builtin daemon (S-8: the builtin one is
/// allowed, hooks are disabled with `-c core.fsmonitor=false`).
pub fn fsmonitor_is_hook(config: &str) -> bool {
    let mut in_core = false;
    for l in config.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_core = l.trim_matches(['[', ']']).trim().eq_ignore_ascii_case("core");
            continue;
        }
        if !in_core {
            continue;
        }
        if let Some((k, v)) = l.split_once('=')
            && k.trim().eq_ignore_ascii_case("fsmonitor")
        {
            let v = v.trim().trim_matches('"').to_ascii_lowercase();
            return !matches!(v.as_str(), "true" | "false" | "yes" | "no" | "on" | "off" | "1" | "0" | "");
        }
    }
    false
}

/// `core.fsmonitor = true`: git's builtin file-system monitor daemon (fast `git status`, S-8).
pub fn fsmonitor_builtin(config: &str) -> bool {
    let mut in_core = false;
    for l in config.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_core = l.trim_matches(['[', ']']).trim().eq_ignore_ascii_case("core");
            continue;
        }
        if in_core
            && let Some((k, v)) = l.split_once('=')
            && k.trim().eq_ignore_ascii_case("fsmonitor")
        {
            return matches!(v.trim().trim_matches('"').to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1");
        }
    }
    false
}

/// Runs git with a hardened argv (§8.3); stdout on success.
pub fn run_git(git: &Path, ws: &Path, cmd: &GitCmd, hook: bool) -> Option<Vec<u8>> {
    let argv = git_argv(cmd, hook).ok()?;
    let out = std::process::Command::new(git)
        .args(&argv)
        .current_dir(ws)
        .envs(GIT_ENV.iter().copied())
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// The `git` program: configured, else the first `git` on `PATH`.
pub fn find_git(configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = configured {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join("git")).find(|p| p.is_file())
}

/// A T0 state update, applied after `affected_packages` ran on the graph before the change.
enum Update {
    PutPkg(t0_walk::WalkPkg),
    RemovePkg(String),
    PutBzl(t0_walk::WalkBzl),
    RemoveBzl(String),
}

/// What the T1 delta of a batch of changes did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Applied {
    /// Packages queued, deleted or flagged.
    pub packages: u32,
    /// A full re-index started.
    pub full: bool,
}

impl Driver {
    pub(crate) fn on_changes(&mut self, changes: Vec<FileChange>, reconcile: bool) -> FilesChangedReply {
        if reconcile {
            let a = self.reconcile("files.changed");
            return FilesChangedReply { affected_packages: a.packages, full: a.full };
        }
        let now = Instant::now();
        let mut pkgs: BTreeSet<String> = BTreeSet::new();
        for c in changes {
            let Ok(path) = crate::security::validate::ws_rel(&c.path) else { continue };
            if path.is_empty() {
                continue;
            }
            let kind = kind_of(c.kind);
            if is_index_file(&path) {
                pkgs.insert(parent(&path).to_string());
                self.pending.build.insert(path, kind);
                self.pending.build_due = Some(now + self.cfg.debounce);
            } else if kind != ChangeKind::Modified
                && let Some(p) = self.t0.package_containing(parent(&path))
            {
                pkgs.insert(p.clone());
                self.pending.src_pkgs.insert(p);
                self.pending.src_due = Some(now + self.cfg.debounce_src);
            }
        }
        FilesChangedReply { affected_packages: u32::try_from(pkgs.len()).unwrap_or(u32::MAX), full: false }
    }

    pub(crate) fn process_pending(&mut self, now: Instant) {
        let mut paths: Vec<String> = Vec::new();
        if self.pending.build_due.is_some_and(|d| now >= d) {
            self.pending.build_due = None;
            paths.extend(std::mem::take(&mut self.pending.build).into_keys());
        }
        let settled: Vec<String> =
            self.pending.settle.iter().filter(|(_, d)| now >= **d).map(|(p, _)| p.clone()).collect();
        for p in settled {
            self.pending.settle.remove(&p);
            paths.push(p);
        }
        if !paths.is_empty() {
            self.apply_paths(paths, "edit");
        }
        if self.pending.src_due.is_some_and(|d| now >= d) {
            self.pending.src_due = None;
            let pkgs: Vec<String> = std::mem::take(&mut self.pending.src_pkgs)
                .into_iter()
                .filter(|p| self.t0.packages.contains_key(p))
                .collect();
            self.queue_delta(pkgs, "sources");
        }
    }

    /// Re-reads `paths`, updates the T0 state and applies what changed for T1.
    pub(crate) fn apply_paths(&mut self, mut paths: Vec<String>, why: &'static str) -> Applied {
        paths.sort();
        paths.dedup();
        let ws = self.cfg.workspace.clone();
        let rc_before_files = self.t0.rc_files.clone();
        let mut rc_after_files: Option<Vec<(String, String)>> = None;
        let lock_before = std::fs::read_to_string(self.cfg.lock_copy()).ok();
        let mut lock_after: Option<Option<String>> = None;
        let deleted_pkgs: BTreeSet<String> =
            gd_bazelrc::Options::from_files(&rc_before_files).deleted_packages().into_iter().collect();
        let mut changes: Vec<Change> = Vec::new();
        let mut updates: Vec<Update> = Vec::new();
        let now_ns =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64);
        let settle_ns = self.cfg.settle_wide.as_nanos() as i64;
        for path in paths {
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            let dir = parent(&path).to_string();
            match name.as_str() {
                "BUILD" | "BUILD.bazel" => {
                    if deleted_pkgs.contains(&dir) || self.excluded(&dir) {
                        continue;
                    }
                    let effective = if ws.join(&dir).join("BUILD.bazel").is_file() {
                        Some("BUILD.bazel")
                    } else if ws.join(&dir).join("BUILD").is_file() {
                        Some("BUILD")
                    } else {
                        None
                    };
                    let prev = self.t0.packages.get(&dir).cloned();
                    match (effective, prev) {
                        (Some(bn), prev) => {
                            let Ok(p) = t0_walk::scan_build(&ws, &dir, bn) else { continue };
                            let huge = prev.as_ref().is_some_and(|x| x.targets > HUGE_PACKAGE);
                            if huge && now_ns - p.mtime_ns < settle_ns {
                                self.pending.settle.insert(path.clone(), Instant::now() + self.cfg.settle_wide);
                                continue;
                            }
                            let kind = match &prev {
                                None => ChangeKind::Created,
                                Some(x) if x.ix != PkgIx::Hint && x.indexed_hash == p.hash && x.build_name == bn => {
                                    // Same content as indexed: only the T0 facts move.
                                    updates.push(Update::PutPkg(p));
                                    continue;
                                }
                                Some(_) => ChangeKind::Modified,
                            };
                            changes.push(Change { path: p.build_file(), kind });
                            updates.push(Update::PutPkg(p));
                        }
                        (None, Some(x)) => {
                            changes
                                .push(Change { path: t0_walk::join(&dir, &x.build_name), kind: ChangeKind::Deleted });
                            updates.push(Update::RemovePkg(dir.clone()));
                        }
                        (None, None) => {}
                    }
                }
                _ if name.ends_with(".bzl") => {
                    let prev = self.t0.bzls.get(&path).cloned();
                    match (t0_walk::scan_bzl(&ws, &path), prev) {
                        (Ok(b), prev) => {
                            if prev.as_ref().is_some_and(|x| x.hash == b.hash) {
                                continue;
                            }
                            let label = self.t0.bzl_label(&path);
                            if self.t0.packages_loading_label(&label, WIDE_BZL).is_err()
                                && now_ns - b.mtime_ns < settle_ns
                            {
                                self.pending.settle.insert(path.clone(), Instant::now() + self.cfg.settle_wide);
                                continue;
                            }
                            let kind = if prev.is_some() { ChangeKind::Modified } else { ChangeKind::Created };
                            changes.push(Change { path, kind });
                            updates.push(Update::PutBzl(b));
                        }
                        (Err(_), Some(_)) => {
                            changes.push(Change { path: path.clone(), kind: ChangeKind::Deleted });
                            updates.push(Update::RemoveBzl(path.clone()));
                        }
                        (Err(_), None) => {}
                    }
                }
                _ if name == ".bazelrc" || name.ends_with(".bazelrc") => {
                    let after = rc_after_files.get_or_insert_with(|| t0_walk::read_bazelrc_chain(&ws)).clone();
                    if after != rc_before_files {
                        changes.push(Change { path, kind: ChangeKind::Modified });
                    }
                }
                "MODULE.bazel.lock" if dir.is_empty() => {
                    let after = lock_after
                        .get_or_insert_with(|| std::fs::read_to_string(ws.join("MODULE.bazel.lock")).ok())
                        .clone();
                    if after != lock_before {
                        changes.push(Change { path, kind: ChangeKind::Modified });
                    }
                }
                _ => {
                    let kind = if ws.join(&path).exists() { ChangeKind::Modified } else { ChangeKind::Deleted };
                    changes.push(Change { path, kind });
                }
            }
        }
        let rc_after = rc_after_files.clone().unwrap_or_else(|| rc_before_files.clone());
        let lock_after_text = lock_after.clone().unwrap_or_else(|| lock_before.clone());
        let affected = self.compute_affected(
            &changes,
            why,
            &rc_before_files,
            &rc_after,
            lock_before.as_deref(),
            lock_after_text.as_deref(),
        );
        for u in updates {
            match u {
                Update::PutPkg(p) => self.t0.put_package(&p),
                Update::RemovePkg(p) => self.t0.remove_package(&p),
                Update::PutBzl(b) => self.t0.put_bzl(&b),
                Update::RemoveBzl(b) => self.t0.remove_bzl(&b),
            }
            self.t0_dirty = true;
        }
        let a = affected.map(|a| self.act_on(a, why)).unwrap_or_default();
        if let Some(files) = rc_after_files {
            self.t0.rc_hash = rc_hash(&files);
            self.t0.rc_files = files;
            self.t0_dirty = true;
        }
        if let Some(lock) = lock_after {
            self.save_lock_copy(lock.as_deref());
        }
        a
    }

    /// Records `lock` as the lockfile "as last seen" (the per-repository diff compares against it).
    pub(crate) fn save_lock_copy(&mut self, lock: Option<&str>) {
        let path = self.cfg.lock_copy();
        match lock {
            Some(t) => {
                if let Some(d) = path.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let _ = crate::lifecycle::write_atomic(&path, t.as_bytes());
                self.t0.lock_hash = gd_core::fnv1a64(t.as_bytes());
            }
            None => {
                let _ = std::fs::remove_file(&path);
                self.t0.lock_hash = 0;
            }
        }
        self.t0_dirty = true;
    }

    /// A directory the walk would not enter: `.bazelignore`d, ignored by `REPO.bazel`, or below a nested repository.
    fn excluded(&self, dir: &str) -> bool {
        let ws = &self.cfg.workspace;
        let ignore = std::fs::read_to_string(ws.join(".bazelignore"))
            .map(|t| t0_walk::parse_bazelignore(&t))
            .unwrap_or_default();
        let globs = std::fs::read_to_string(ws.join("REPO.bazel"))
            .map(|t| t0_walk::parse_ignore_directories(&t))
            .unwrap_or_default();
        let mut d = dir;
        while !d.is_empty() {
            if ignore.iter().any(|i| i == d) || globs.iter().any(|g| t0_walk::glob_match(g, d)) {
                return true;
            }
            if ["MODULE.bazel", "REPO.bazel", "WORKSPACE", "WORKSPACE.bazel"]
                .iter()
                .any(|m| ws.join(d).join(m).is_file())
            {
                return true;
            }
            let name = d.rsplit('/').next().unwrap_or(d);
            if name == ".git" || name == ".bazelbsp" {
                return true;
            }
            d = parent(d);
        }
        false
    }

    /// Startup/re-walk changes, computed on the T0 state **before** the walk is applied (`.bazelrc`/lockfile inputs:
    /// the files as persisted vs. now). Returns what to do once the walk is applied ([`Driver::act_on`]).
    pub(crate) fn walk_affected(&mut self, mut changes: Vec<Change>, why: &'static str) -> Option<Affected> {
        let ws = self.cfg.workspace.clone();
        let rc_before = self.t0.rc_files.clone();
        let rc_after = t0_walk::read_bazelrc_chain(&ws);
        let lock_before = std::fs::read_to_string(self.cfg.lock_copy()).ok();
        let lock_after = std::fs::read_to_string(ws.join("MODULE.bazel.lock")).ok();
        let first = self.t0.rc_hash == 0 && self.t0.rc_files.is_empty() && self.t0.lock_hash == 0;
        if rc_before != rc_after && !first {
            changes.push(Change { path: ".bazelrc".into(), kind: ChangeKind::Modified });
        }
        if lock_before != lock_after && !first {
            changes.push(Change { path: "MODULE.bazel.lock".into(), kind: ChangeKind::Modified });
        }
        let a =
            self.compute_affected(&changes, why, &rc_before, &rc_after, lock_before.as_deref(), lock_after.as_deref());
        self.t0.rc_hash = rc_hash(&rc_after);
        self.t0.rc_files = rc_after;
        self.save_lock_copy(lock_after.as_deref());
        a
    }

    fn compute_affected(
        &mut self,
        changes: &[Change],
        why: &'static str,
        rc_before: &[(String, String)],
        rc_after: &[(String, String)],
        lock_before: Option<&str>,
        lock_after: Option<&str>,
    ) -> Option<Affected> {
        if changes.is_empty() {
            return None;
        }
        if changes.iter().any(|c| {
            let name = c.path.rsplit('/').next().unwrap_or(&c.path);
            name != "BUILD" && name != "BUILD.bazel"
        }) {
            self.load_epoch += 1;
        }
        let o_before = gd_bazelrc::Options::from_files(rc_before);
        let o_after = gd_bazelrc::Options::from_files(rc_after);
        let cx = Context { bazelrc_before: Some(&o_before), bazelrc_after: Some(&o_after), lock_before, lock_after };
        let snap = self.store.snapshot();
        let affected = {
            let g = T0Graph { t0: std::cell::RefCell::new(&mut self.t0), snap: Some(&snap) };
            gd_sync::affected::affected_packages(changes, &g, &cx)
        };
        crate::lifecycle::log::line(&format!("index: {} changes ({why}) → {}", changes.len(), describe(&affected)));
        // Lockfile repository diffs also invalidate indexed external repositories.
        if changes.iter().any(|c| c.path == "MODULE.bazel.lock") {
            // New or changed modules: the apparent → canonical names are asked again on the next use.
            self.ext.mapping_changed();
        }
        if changes.iter().any(|c| c.path == "MODULE.bazel.lock")
            && let Ok(repos) = gd_sync::affected::changed_repos(lock_before.unwrap_or(""), lock_after.unwrap_or(""))
        {
            for r in self.ext.stale_among(&repos) {
                self.queue_full(r, "lockfile changed".into());
            }
        }
        Some(affected)
    }

    /// Acts on `affected_packages` once the T0 state is current: deletions now, re-queries as P1 deltas, `Full`.
    pub(crate) fn act_on(&mut self, affected: Affected, why: &'static str) -> Applied {
        match affected {
            Affected::Packages { modified, added, deleted } => {
                let mut n = 0u32;
                if !deleted.is_empty() {
                    let seq = self.seq.next();
                    let entries: Vec<DeltaEntry> = deleted
                        .iter()
                        .filter(|p| !self.t0.packages.contains_key(*p))
                        .map(|p| DeltaEntry {
                            query_seq: seq,
                            delta: PackageDelta::Delete { repo: String::new(), pkg: p.clone() },
                        })
                        .collect();
                    n += deleted.len() as u32;
                    // A package whose effective BUILD file moved (BUILD.bazel deleted, BUILD kept) is re-queried.
                    let still: Vec<String> =
                        deleted.iter().filter(|p| self.t0.packages.contains_key(*p)).cloned().collect();
                    self.queue_delta(still, why);
                    self.apply_entries(entries, deleted.clone());
                }
                let q: Vec<String> =
                    modified.into_iter().chain(added).filter(|p| self.t0.packages.contains_key(p)).collect();
                n += q.len() as u32;
                for p in &q {
                    self.note_recent(p);
                }
                self.queue_delta(q, why);
                Applied { packages: n, full: false }
            }
            Affected::Full(reason) => {
                self.full_reindex(reason);
                Applied { packages: u32::try_from(self.t0.packages.len()).unwrap_or(u32::MAX), full: true }
            }
        }
    }

    /// `Full` (§5.5.3): every package `STALE` (one MANIFEST flag), the recently used packages re-queried at P1 at
    /// once, a background rebuild; package-set changes (`.bazelignore`, `REPO.bazel`, `--deleted_packages`, nested
    /// repositories) also re-walk T0.
    pub(crate) fn full_reindex(&mut self, reason: FullReason) {
        let text = match &reason {
            FullReason::RootModule => "MODULE.bazel/WORKSPACE changed".to_string(),
            FullReason::LoadingOptions(o) => format!("{} changed", o.join(", ")),
            FullReason::BazelVersion => "Bazel version changed".to_string(),
            FullReason::IndexFormat => "index format changed".to_string(),
            FullReason::TooManyPackages(n) => format!("{n} packages changed"),
        };
        match self.store.mark_all_stale() {
            Ok(_) => self.install(Some(Vec::new())),
            Err(e) => {
                crate::lifecycle::log::line(&format!("index: mark_all_stale failed: {e:?}"));
            }
        }
        if matches!(reason, FullReason::RootModule | FullReason::LoadingOptions(_)) {
            self.start_walk(WalkPurpose::Rewalk);
        }
        let prio: Vec<String> =
            self.recent.iter().filter(|p| self.t0.packages.contains_key(*p)).take(2000).cloned().collect();
        self.queue_delta(prio, "refresh");
        let _ = std::fs::remove_file(self.cfg.t1_job_path());
        if let Some(f) = self.full.take()
            && let Some(j) = f.job
        {
            self.lanes.cancel(j);
        }
        self.queue_full(String::new(), text);
        self.pump();
    }

    /// Reconciliation (§5.5.1 (b), (c)). With git: `rev-parse HEAD`, `diff --name-only <recorded> HEAD -- <pathspecs>`
    /// when HEAD moved, and for the working tree either `git status` **without** pathspecs (filtered here) when the
    /// repository uses git's builtin fsmonitor (then sub-second at R1M), or a stat sweep of the known BUILD/`.bzl`
    /// files plus a background T0 re-walk (U-43 measured: pathspecs make `git status` slower, not faster — they
    /// bypass the untracked cache; `docs/reports/wp23-indexer.md`). Without git, or on any git error: stat sweep +
    /// re-walk.
    pub(crate) fn reconcile(&mut self, why: &'static str) -> Applied {
        let ws = self.cfg.workspace.clone();
        let git = find_git(self.cfg.git.as_deref()).filter(|_| ws.join(".git").exists());
        let config = self
            .t0
            .git_common_dir
            .clone()
            .or_else(|| crate::lifecycle::registry::git_common_dir(&ws))
            .and_then(|d| std::fs::read_to_string(Path::new(&d).join("config")).ok())
            .unwrap_or_default();
        let hook = fsmonitor_is_hook(&config);
        let builtin = fsmonitor_builtin(&config);
        let specs: Vec<String> = PATHSPECS.iter().map(|s| s.to_string()).collect();
        let started = Instant::now();
        let via_git = git.as_ref().and_then(|g| {
            let head = String::from_utf8_lossy(&run_git(g, &ws, &GitCmd::RevParseHead, hook)?).trim().to_string();
            let mut paths = Vec::new();
            if let Some(c) = self.t0.commit.clone().filter(|c| is_commit(c) && *c != head) {
                paths.extend(parse_names_z(&run_git(
                    g,
                    &ws,
                    &GitCmd::DiffNames { commit: c, pathspecs: specs.clone() },
                    hook,
                )?));
            }
            let status = if builtin {
                let out = run_git(g, &ws, &GitCmd::Status { pathspecs: Vec::new() }, hook)?;
                paths.extend(parse_status_z(&out).into_iter().filter(|p| is_index_file(p)));
                true
            } else {
                false
            };
            Some((head, paths, status))
        });
        let a = match via_git {
            Some((head, mut paths, status)) => {
                let git_ms = started.elapsed().as_millis();
                if !status {
                    paths.extend(self.stat_sweep_paths());
                }
                crate::lifecycle::log::line(&format!(
                    "index: reconciliation ({why}) via git{}: {} paths in {} ms (git {git_ms} ms)",
                    if status { " status (builtin fsmonitor)" } else { " diff + stat sweep" },
                    paths.len(),
                    started.elapsed().as_millis()
                ));
                let a = self.apply_paths(paths, "reconcile");
                if is_commit(&head) {
                    self.t0.commit = Some(head.clone());
                    self.t0_dirty = true;
                    let _ = self.store.set_meta(|m| m.commit = Some(head.clone()));
                    self.shared.update(|s| s.commit = Some(head));
                }
                if !status {
                    self.start_walk(WalkPurpose::Rewalk);
                }
                a
            }
            None => {
                let a = self.stat_sweep_reconcile();
                self.start_walk(WalkPurpose::Rewalk);
                a
            }
        };
        self.pump();
        a
    }

    /// Records git HEAD after the startup walk (which reconciled by content).
    pub(crate) fn reconcile_git_head(&mut self) {
        let ws = self.cfg.workspace.clone();
        let Some(g) = find_git(self.cfg.git.as_deref()).filter(|_| ws.join(".git").exists()) else { return };
        if let Some(out) = run_git(&g, &ws, &GitCmd::RevParseHead, true) {
            let head = String::from_utf8_lossy(&out).trim().to_string();
            if is_commit(&head) {
                self.t0.commit = Some(head.clone());
                self.t0_dirty = true;
                self.shared.update(|s| s.commit = Some(head));
            }
        }
    }

    /// Stat sweep of every known BUILD/`.bzl` file (mtime + size vs. the T0 state, §5.5.1 (d)).
    pub(crate) fn stat_sweep_reconcile(&mut self) -> Applied {
        let started = Instant::now();
        let paths = self.stat_sweep_paths();
        crate::lifecycle::log::line(&format!(
            "index: stat sweep: {} candidates of {} files in {} ms",
            paths.len(),
            self.t0.packages.len() + self.t0.bzls.len(),
            started.elapsed().as_millis()
        ));
        self.apply_paths(paths, "stat sweep")
    }

    /// The known BUILD/`.bzl` files whose mtime or size differ from the T0 state (plus the `.bazelrc` chain and the
    /// lockfile, which `apply_paths` compares by content).
    pub(crate) fn stat_sweep_paths(&self) -> Vec<String> {
        let ws = &self.cfg.workspace;
        let mut paths = Vec::new();
        for (pkg, x) in &self.t0.packages {
            let p = t0_walk::join(pkg, &x.build_name);
            match std::fs::metadata(ws.join(&p)) {
                Ok(m) if t0_walk::mtime_ns(&m) == x.mtime_ns && m.len() == x.size => {}
                _ => paths.push(p),
            }
            // A BUILD.bazel created next to a BUILD takes over.
            if x.build_name == "BUILD" && ws.join(pkg).join("BUILD.bazel").is_file() {
                paths.push(t0_walk::join(pkg, "BUILD.bazel"));
            }
        }
        for (p, x) in &self.t0.bzls {
            match std::fs::metadata(ws.join(p)) {
                Ok(m) if t0_walk::mtime_ns(&m) == x.mtime_ns && m.len() == x.size => {}
                _ => paths.push(p.clone()),
            }
        }
        for f in [".bazelrc", "MODULE.bazel.lock"] {
            paths.push(f.to_string());
        }
        paths
    }

    pub(crate) fn on_reindex(&mut self, what: Reindex) -> Result<u64, String> {
        let before: BTreeSet<u64> = self.inflight.keys().copied().collect();
        match what {
            Reindex::All => {
                let _ = std::fs::remove_file(self.cfg.t1_job_path());
                if let Some(f) = self.full.take()
                    && let Some(j) = f.job
                {
                    self.lanes.cancel(j);
                }
                self.queue_full(String::new(), "re-index requested".into());
                self.pump();
                return Ok(self.full.as_ref().and_then(|f| f.job).unwrap_or(0));
            }
            Reindex::Packages(pkgs) => {
                let known: Vec<String> = pkgs
                    .into_iter()
                    .map(|p| p.trim_start_matches("//").trim_end_matches('/').to_string())
                    .filter(|p| self.t0.packages.contains_key(p))
                    .collect();
                self.queue_delta(known, "re-index");
            }
            Reindex::Repo(r) => return self.index_repo(&r),
            Reindex::Quick => {
                self.reconcile("quick sync");
                let todo: Vec<String> = self
                    .t0
                    .packages
                    .iter()
                    .filter(|(_, x)| x.ix == PkgIx::Failed || (x.ix == PkgIx::Ok && x.indexed_hash != x.hash))
                    .map(|(p, _)| p.clone())
                    .collect();
                self.queue_delta(todo, "quick sync");
            }
        }
        Ok(self.inflight.keys().copied().filter(|k| !before.contains(k)).min().unwrap_or(0))
    }
}

fn describe(a: &Affected) -> String {
    match a {
        Affected::Packages { modified, added, deleted } => {
            format!("{} modified, {} added, {} deleted", modified.len(), added.len(), deleted.len())
        }
        Affected::Full(r) => format!("full re-index ({r:?})"),
    }
}

/// Settle time check helper for tests.
pub fn settled(mtime_ns: i64, now_ns: i64, settle: Duration) -> bool {
    now_ns - mtime_ns >= settle.as_nanos() as i64
}
