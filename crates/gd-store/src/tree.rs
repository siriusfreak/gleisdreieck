//! Directory state, label resolution, completion and the targets-view tree (§5.6.6), with the semantics of the
//! fallback `impl IndexQuery for TargetIndex` where both can answer, plus what only the store knows (T0 packages
//! without targets, files, `.bzl` files, external repositories, "more…" pages).

use crate::graph::ScopeBits;
use crate::snapshot::{Snapshot, normalize_rel, offset_of, split_pkg};
use crate::{CancelToken, PkgId, PkgState, StoreError, TargetId};
use gd_index::{
    Completion, CompletionKind, Completions, DirState, KindFilter, NodeKey, Page, PageReq, Resolution, TargetFlags,
    TreeFilter, TreeKind, TreeNode,
};
use std::collections::BTreeMap;

/// Targets per package page of the tree: 499 targets + the `m:<pkg>#<cursor>` "more…" node fill one 500-item page.
pub(crate) const TREE_PAGE: usize = PageReq::DEFAULT_LIMIT as usize - 1;

/// `"//a/b"` / `"a/b"` / `"@@//a/b"` → `"a/b"`.
fn pkg_key(pkg: &str) -> String {
    split_pkg(pkg).1
}

fn repo_prefix(repo: &str) -> String {
    if repo.is_empty() { String::new() } else { format!("@@{repo}//") }
}

impl Snapshot {
    /// Visible packages of repository `repo` at or below directory `dir` (`""` = everything), bounded by `cap`.
    fn packages_below(&self, repo: &str, dir: &str, cap: u32) -> u32 {
        let mut n: i64 = 0;
        if let Some(bi) = self.bases.idx_of_repo(repo)
            && let Some(b) = self.bases.get(bi)
        {
            n += i64::from(if dir.is_empty() {
                b.n_pkgs()
            } else {
                b.find_dir(dir).and_then(|d| b.dir_counts.get(d as usize)).map_or(0, |c| c.pkgs)
            });
        }
        let under = |p: &str| dir.is_empty() || p == dir || p.strip_prefix(dir).is_some_and(|r| r.starts_with('/'));
        for p in self.ov.pkgs.values().filter(|p| p.repo == repo && under(&p.pkg)) {
            match (p.is_deleted(), p.base.is_some()) {
                (true, true) => n -= 1,
                (false, false) => n += 1,
                _ => {}
            }
        }
        u32::try_from(n.clamp(0, i64::from(cap))).unwrap_or(0)
    }

    /// What a workspace-relative directory is.
    pub fn dir_state(&self, dir: &str) -> DirState {
        let d = pkg_key(dir);
        if let Some(p) = self.package("", &d) {
            let bf = self.pkg_meta(p).map(|m| m.build_file).unwrap_or_default();
            let build_file =
                if bf.is_empty() { if d.is_empty() { "BUILD".to_string() } else { format!("{d}/BUILD") } } else { bf };
            return DirState::Package { build_file };
        }
        let below = if d.is_empty() { self.packages_below("", "", 1) > 0 } else { self.packages_below("", &d, 1) > 0 };
        if below { DirState::Dir { has_packages_below: true } } else { DirState::Unknown }
    }

    /// What `label` written in package `from_pkg` names (S-22): `Target`; `Package` for a label without target part
    /// naming a package; `File` for an indexed source file; `Unknown` for packages the index does not know (or knows
    /// only from T0 / a failed or stale query), for names that look like files and for names prefixed by a target
    /// name (implicit outputs); `Missing` otherwise.
    pub fn resolve(&self, from_pkg: &str, label: &str) -> Resolution {
        let t = label.trim();
        if t.is_empty() {
            return Resolution::Unknown;
        }
        let (from_repo, from) = split_pkg(from_pkg);
        let (repo, pkg, name, explicit) = if let Some(n) = t.strip_prefix(':') {
            if n.is_empty() {
                return Resolution::Unknown;
            }
            (from_repo, from, n.to_string(), true)
        } else if t.starts_with("//") || t.starts_with('@') {
            let explicit = t.rsplit_once("//").is_some_and(|(_, rest)| rest.contains(':'));
            let (repo_part, rest) = match t.rsplit_once("//") {
                Some((r, rest)) => (r, rest),
                None => return Resolution::Unknown,
            };
            let repo = repo_part.trim_start_matches('@').to_string();
            let (pkg, name) = match rest.split_once(':') {
                Some((p, n)) => (p.to_string(), n.to_string()),
                None => (rest.to_string(), rest.rsplit('/').next().unwrap_or(rest).to_string()),
            };
            (repo, pkg, name, explicit)
        } else {
            (from_repo, from, t.to_string(), true)
        };
        if !name.is_empty()
            && let Some(id) = self.lookup(&repo, &pkg, &name)
            && let Some((kind, flags)) = self.kind_flags(id)
        {
            return Resolution::Target { kind: kind.into_owned(), flags };
        }
        let Some(pid) = self.package(&repo, &pkg) else { return Resolution::Unknown };
        if !explicit {
            return Resolution::Package;
        }
        let file = if pkg.is_empty() { name.clone() } else { format!("{pkg}/{name}") };
        if repo.is_empty() && self.file_known(&file) {
            return Resolution::File;
        }
        if self.pkg_meta(pid).is_none_or(|m| m.state != PkgState::Ok) || self.all_stale {
            return Resolution::Unknown;
        }
        let targets = self.pkg_targets(pid);
        let prefixed = targets.iter().any(|&t| self.key_of(t).is_some_and(|(_, _, n)| name.starts_with(&n)));
        if name.contains('.') || name.contains('/') || prefixed {
            return Resolution::Unknown;
        }
        Resolution::Missing
    }

    fn file_known(&self, path: &str) -> bool {
        if self.ov.files.get(path).is_some() {
            return true;
        }
        self.main().is_some_and(|(bi, b)| {
            b.find_file(path)
                .ok()
                .flatten()
                .is_some_and(|f| b.file_owners(f).unwrap_or_default().iter().any(|&t| self.base_visible(b, bi, t)))
        })
    }

    /// Main-repository (or `repo`) directories with visible packages below, starting with `want`, sorted, at most
    /// `limit + 1`: `(dir, is_package)`.
    fn dirs_with_prefix(&self, repo: &str, want: &str, limit: usize) -> Vec<(String, bool)> {
        let mut out: BTreeMap<String, bool> = BTreeMap::new();
        if let Some(bi) = self.bases.idx_of_repo(repo)
            && let Some(b) = self.bases.get(bi)
        {
            let mut d = b.dir_lower_bound(want);
            while d < b.n_dirs() && out.len() <= limit.saturating_add(self.ov.pkgs.len()) {
                let path = b.dir_path(d);
                if !path.starts_with(want) {
                    break;
                }
                out.insert(path.to_string(), b.dir_pkg(d).is_some());
                d += 1;
            }
        }
        for p in self.ov.pkgs.values().filter(|p| p.repo == repo) {
            if p.is_deleted() {
                if p.pkg.starts_with(want) {
                    out.insert(p.pkg.clone(), false);
                }
                continue;
            }
            let mut d = p.pkg.as_str();
            if d.starts_with(want) && !d.is_empty() {
                out.insert(d.to_string(), true);
            }
            while let Some((par, _)) = d.rsplit_once('/') {
                if par.starts_with(want) {
                    out.entry(par.to_string()).or_insert(false);
                }
                d = par;
            }
        }
        let mut v: Vec<(String, bool)> = Vec::new();
        for (d, _) in out {
            if v.len() > limit {
                break;
            }
            let is_pkg = self.package(repo, &d).is_some();
            if is_pkg || self.packages_below(repo, &d, 1) > 0 {
                v.push((d, is_pkg));
            }
        }
        v
    }

    /// External repositories the index knows (indexed bases, ext labels, overlay), canonical names, sorted.
    pub fn repos(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for b in &self.bases.list {
            if !b.repo().is_empty() {
                out.push(b.repo().to_string());
            }
            out.extend(b.ext_repos());
        }
        out.extend(self.ov.pkgs.values().filter(|p| !p.repo.is_empty()).map(|p| p.repo.clone()));
        out.sort();
        out.dedup();
        out
    }

    /// External repositories with a base of their own (indexed by a full T1 of `@@repo//...`), sorted.
    pub fn indexed_repos(&self) -> Vec<String> {
        let mut out: Vec<String> =
            self.bases.list.iter().filter(|b| !b.repo().is_empty()).map(|b| b.repo().to_string()).collect();
        out.sort();
        out.dedup();
        out
    }

    /// Completions of `prefix` typed in package `from_pkg` (fallback semantics; `Bzl` lists indexed `.bzl` labels).
    pub fn complete(
        &self,
        prefix: &str,
        from_pkg: &str,
        mode: crate::CompleteMode,
        limit: usize,
        t: &CancelToken,
    ) -> Result<Completions, StoreError> {
        use crate::CompleteMode;
        t.check()?;
        let p = prefix.trim();
        let mut items: Vec<Completion> = Vec::new();
        let mut complete_src = true;
        match mode {
            CompleteMode::Bzl => {
                if let Some((_, b)) = self.main() {
                    let want = p
                        .strip_prefix("@@//")
                        .or_else(|| p.strip_prefix("@//"))
                        .map_or(p.to_string(), |r| format!("//{r}"));
                    for l in b.bzl_list() {
                        let path =
                            l.strip_prefix("//").map(|r| r.replacen(':', "/", 1).trim_start_matches('/').to_string());
                        let hit = l.starts_with(&want)
                            || (!want.starts_with('/') && path.as_deref().is_some_and(|x| x.starts_with(&want)));
                        if hit {
                            items.push(Completion { text: l.clone(), kind: CompletionKind::BzlFile, detail: None });
                            if items.len() > limit {
                                break;
                            }
                        }
                    }
                }
            }
            CompleteMode::Packages | CompleteMode::Directories => {
                let want = pkg_key(p);
                for (d, is_pkg) in self.dirs_with_prefix("", &want, limit) {
                    match mode {
                        CompleteMode::Packages if is_pkg => items.push(Completion {
                            text: format!("//{d}"),
                            kind: CompletionKind::Package,
                            detail: None,
                        }),
                        CompleteMode::Directories => items.push(Completion {
                            kind: if is_pkg { CompletionKind::Package } else { CompletionKind::Directory },
                            text: d,
                            detail: None,
                        }),
                        _ => {}
                    }
                }
            }
            CompleteMode::Labels => {
                if let Some(rest) = p.strip_prefix('@').filter(|r| !r.contains("//")) {
                    let rest = rest.trim_start_matches('@');
                    for r in self.repos().into_iter().filter(|r| r.starts_with(rest)) {
                        items.push(Completion { text: format!("@@{r}//"), kind: CompletionKind::Repo, detail: None });
                    }
                } else if (p.starts_with("//") || p.starts_with('@')) && !p.contains(':') {
                    let (repo, want) = split_pkg(p);
                    let want = if p.ends_with('/') && !want.is_empty() { format!("{want}/") } else { want };
                    if !repo.is_empty() && self.bases.idx_of_repo(&repo).is_none() {
                        complete_src = false;
                    }
                    for (d, is_pkg) in self.dirs_with_prefix(&repo, &want, limit) {
                        let kind = if is_pkg { CompletionKind::Package } else { CompletionKind::Directory };
                        items.push(Completion {
                            text: format!("{}//{d}", repo_prefix(&repo).trim_end_matches("//")),
                            kind,
                            detail: None,
                        });
                    }
                } else {
                    let (pkg_text, name_prefix, absolute) = match p.rsplit_once(':') {
                        Some((pk, n)) if !pk.is_empty() => (pk.to_string(), n, true),
                        Some((_, n)) => (from_pkg.to_string(), n, false),
                        None => (from_pkg.to_string(), p, false),
                    };
                    let (repo, pkg) = split_pkg(&pkg_text);
                    if !repo.is_empty() && self.bases.idx_of_repo(&repo).is_none() {
                        complete_src = false;
                    }
                    if let Some(pid) = self.package(&repo, &pkg) {
                        for id in self.pkg_targets(pid) {
                            let Some((_, _, name)) = self.key_of(id) else { continue };
                            if !name.starts_with(name_prefix) {
                                continue;
                            }
                            let kind = self.kind_flags(id).map(|(k, _)| k.into_owned());
                            let text = if absolute { format!("{pkg_text}:{name}") } else { format!(":{name}") };
                            items.push(Completion { text, kind: CompletionKind::Target, detail: kind });
                            if items.len() > limit {
                                break;
                            }
                        }
                    }
                }
            }
        }
        let complete = complete_src && items.len() <= limit;
        items.truncate(limit);
        Ok(Completions { items, complete })
    }

    fn keeps(&self, id: TargetId, f: &TreeFilter, scope: Option<&ScopeBits>) -> Option<(String, TargetFlags)> {
        let (kind, mut flags) = self.kind_flags(id)?;
        if !f.kind.keeps(&kind, flags) {
            return None;
        }
        if let Some(s) = scope {
            if s.contains(id) {
                flags = flags.with(TargetFlags::IN_SCOPE);
            } else if f.scope_only {
                return None;
            }
        }
        Some((kind.into_owned(), flags))
    }

    /// Number of targets of a package passing the filter (fast path for `Any` without scope).
    fn pkg_count(&self, pid: PkgId, f: &TreeFilter, scope: Option<&ScopeBits>) -> u32 {
        if f.kind == KindFilter::Any
            && !(f.scope_only && scope.is_some())
            && self.ov_pkg(pid).is_none()
            && let Some((bi, p)) = self.bases.decode_pkg(pid.0)
            && let Some(b) = self.bases.get(bi)
        {
            return b.row(p).n_targets;
        }
        let n = self.pkg_targets(pid).into_iter().filter(|&t| self.keeps(t, f, scope).is_some()).count();
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    /// Whether a directory subtree may hold targets passing the filter.
    fn dir_shown(&self, repo: &str, dir: &str, f: &TreeFilter) -> bool {
        let base_counts = self
            .bases
            .idx_of_repo(repo)
            .and_then(|bi| self.bases.get(bi))
            .and_then(|b| b.find_dir(dir).and_then(|d| b.dir_counts.get(d as usize).copied()));
        let ov_under = self.ov.pkgs.values().any(|p| {
            p.repo == repo
                && !p.is_deleted()
                && (p.pkg == dir || p.pkg.strip_prefix(dir).is_some_and(|r| r.starts_with('/')))
        });
        if ov_under {
            return true;
        }
        let Some(c) = base_counts else { return false };
        let any = match &f.kind {
            KindFilter::Test => c.tests > 0,
            KindFilter::Executable => c.execs > 0,
            KindFilter::Runnable => c.tests + c.execs > 0,
            KindFilter::Any => c.targets > 0 || c.hints > 0,
            KindFilter::Kind(_) => c.targets > 0,
        };
        any && self.packages_below(repo, dir, 1) > 0
    }

    fn dir_nodes(&self, repo: &str, dir: Option<&str>, f: &TreeFilter, scope: Option<&ScopeBits>) -> Vec<TreeNode> {
        // Immediate children: base directory children plus overlay-only packages' ancestors.
        let mut kids: BTreeMap<String, ()> = BTreeMap::new();
        if let Some(bi) = self.bases.idx_of_repo(repo)
            && let Some(b) = self.bases.get(bi)
        {
            let d = match dir {
                None => None,
                Some(d) => match b.find_dir(d) {
                    Some(x) => Some(x),
                    None => Some(u32::MAX),
                },
            };
            if d != Some(u32::MAX) {
                for &c in b.dir_children(d) {
                    kids.insert(b.dir_path(c).to_string(), ());
                }
            }
        }
        let parent_of_kid = dir.unwrap_or("");
        for p in self.ov.pkgs.values().filter(|p| p.repo == repo && !p.is_deleted() && !p.pkg.is_empty()) {
            let rest = if parent_of_kid.is_empty() {
                Some(p.pkg.as_str())
            } else {
                p.pkg.strip_prefix(parent_of_kid).and_then(|r| r.strip_prefix('/'))
            };
            if let Some(seg) = rest.and_then(|r| r.split('/').next()).filter(|s| !s.is_empty()) {
                let kid = if parent_of_kid.is_empty() { seg.to_string() } else { format!("{parent_of_kid}/{seg}") };
                kids.insert(kid, ());
            }
        }
        let rp = repo_prefix(repo);
        let mut out = Vec::new();
        for (d, _) in kids {
            let label = d.rsplit('/').next().unwrap_or(&d).to_string();
            let pkg = self.package(repo, &d);
            let count = pkg.map(|pid| self.pkg_count(pid, f, scope));
            let hint = f.kind == KindFilter::Any
                && pkg.and_then(|pid| self.pkg_meta(pid)).is_some_and(|m| m.state == PkgState::Hint);
            if let Some(pid) = pkg
                && (count.unwrap_or(0) > 0 || hint)
            {
                let _ = pid;
                out.push(TreeNode {
                    key: NodeKey(format!("p:{rp}{d}")),
                    label,
                    kind: TreeKind::Package,
                    expandable: true,
                    count,
                    flags: TargetFlags::default(),
                });
            } else if self.dir_shown(repo, &d, f) {
                out.push(TreeNode {
                    key: NodeKey(format!("d:{rp}{d}")),
                    label,
                    kind: TreeKind::Dir,
                    expandable: true,
                    count: None,
                    flags: TargetFlags::default(),
                });
            }
        }
        out
    }

    fn target_nodes(
        &self,
        pid: PkgId,
        from: usize,
        f: &TreeFilter,
        scope: Option<&ScopeBits>,
        out: &mut Vec<TreeNode>,
    ) -> Option<usize> {
        let ids = self.pkg_targets(pid);
        // Without a filtering kind or scope every target is kept: flags only for the page window.
        let unfiltered = f.kind == KindFilter::Any && !(f.scope_only && scope.is_some());
        let kept: Vec<(TargetId, TargetFlags)> = if unfiltered {
            ids.iter()
                .skip(from)
                .take(TREE_PAGE)
                .filter_map(|&t| self.keeps(t, f, scope).map(|(_, fl)| (t, fl)))
                .collect()
        } else {
            ids.iter().filter_map(|&t| self.keeps(t, f, scope).map(|(_, fl)| (t, fl))).skip(from).collect()
        };
        let total = if unfiltered { ids.len() } else { kept.len() + from };
        for &(t, flags) in kept.iter().take(TREE_PAGE) {
            let Some(label) = self.label(t) else { continue };
            let (prefix, kind) = if flags.has(TargetFlags::TEST) {
                ("tt", TreeKind::Test)
            } else if flags.has(TargetFlags::EXECUTABLE) {
                ("tb", TreeKind::Binary)
            } else {
                ("tl", TreeKind::Other)
            };
            let name = label.rsplit_once(':').map_or(label.as_str(), |(_, n)| n).to_string();
            out.push(TreeNode {
                key: NodeKey(format!("{prefix}:{label}")),
                label: name,
                kind,
                expandable: false,
                count: None,
                flags,
            });
        }
        let end = from.saturating_add(TREE_PAGE);
        (total > end).then_some(end)
    }

    /// Targets-view children (v2.1 tree; external repositories as `r:<repo>` at the top level; a package lists at most
    /// 499 targets, then a `m:<pkg>#<cursor>` "more…" node, then its sub-directories).
    pub fn children(
        &self,
        node: &NodeKey,
        f: &TreeFilter,
        scope: Option<&ScopeBits>,
        page: &PageReq,
        t: &CancelToken,
    ) -> Result<Page<TreeNode>, StoreError> {
        t.check()?;
        let key = node.0.as_str();
        let mut out: Vec<TreeNode> = Vec::new();
        let more_node = |pkg_key: &str, at: usize| TreeNode {
            key: NodeKey(format!("m:{pkg_key}#{at}")),
            label: "more…".to_string(),
            kind: TreeKind::More,
            expandable: true,
            count: None,
            flags: TargetFlags::default(),
        };
        let top = |repo: &str, out: &mut Vec<TreeNode>| {
            if let Some(pid) = self.package(repo, "") {
                let count = self.pkg_count(pid, f, scope);
                if count > 0 {
                    out.push(TreeNode {
                        key: NodeKey(format!("p:{}", repo_prefix(repo))),
                        label: format!("{}//", repo_prefix(repo).trim_end_matches("//")),
                        kind: TreeKind::Package,
                        expandable: true,
                        count: Some(count),
                        flags: TargetFlags::default(),
                    });
                }
            }
            out.extend(self.dir_nodes(repo, None, f, scope));
        };
        if key.is_empty() {
            top("", &mut out);
            for r in self.bases.list.iter().map(|b| b.repo().to_string()).filter(|r| !r.is_empty()) {
                out.push(TreeNode {
                    key: NodeKey(format!("r:{r}")),
                    label: format!("@{r}"),
                    kind: TreeKind::Repo,
                    expandable: true,
                    count: None,
                    flags: TargetFlags::default(),
                });
            }
        } else if let Some(r) = key.strip_prefix("r:") {
            top(r, &mut out);
        } else if let Some(rest) = key.strip_prefix("m:") {
            let (pk, at) = rest.rsplit_once('#').unwrap_or((rest, "0"));
            let (repo, pkg) = split_pkg(pk);
            if let Some(pid) = self.package(&repo, &pkg)
                && let Some(next) = self.target_nodes(pid, at.parse().unwrap_or(0), f, scope, &mut out)
            {
                out.push(more_node(pk, next));
            }
        } else if let Some(pk) = key.strip_prefix("p:") {
            let (repo, pkg) = split_pkg(pk);
            if let Some(pid) = self.package(&repo, &pkg)
                && let Some(next) = self.target_nodes(pid, 0, f, scope, &mut out)
            {
                out.push(more_node(pk, next));
            }
            if !pkg.is_empty() {
                out.extend(self.dir_nodes(&repo, Some(&pkg), f, scope));
            }
        } else if let Some(d) = key.strip_prefix("d:") {
            let (repo, dir) = split_pkg(d);
            out.extend(self.dir_nodes(&repo, Some(&dir), f, scope));
        }
        let total = out.len();
        let start = offset_of(page).min(total);
        let end = start.saturating_add(page.effective_limit()).min(total);
        let items: Vec<TreeNode> = out.into_iter().skip(start).take(end - start).collect();
        Ok(Page {
            items,
            next: (end < total).then(|| end.to_string()),
            total: Some(total as u64),
            generation: self.generation,
            restarted: false,
            truncated: false,
        })
    }
}

/// Normalised workspace-relative path (re-exported for the daemon's handlers).
pub fn normalize_path(p: &str) -> String {
    normalize_rel(p)
}
