//! Artifact path resolution (WP8b, hirschgarten-sync.md §9.1).
//!
//! Port of HG `BazelPathsResolver.resolve(ArtifactLocation, localRepositories)`
//! (`intellij.bazel.commons/src/org/jetbrains/bazel/commons/BazelPathsResolver.kt:56-99`) and of the execroot-path
//! parsing of `OutputLocationParserWithoutHardlink.parseExecrootPath`. No file-system access: HG's "a relative path
//! starting with `/` that exists" is taken as existing.

use crate::info;
use gd_core::paths;
use std::collections::BTreeMap;

/// Bazel's marker for a path relative to the execution root (HG `PROC_SELF_CWD`).
const PROC_SELF_CWD: &str = "/proc/self/cwd";

/// Resolves aspect [`info::ArtifactLocation`]s and execroot-relative strings to workspace-relative or absolute paths.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PathResolver {
    /// `bazel info workspace` (absolute).
    pub workspace_root: String,
    /// `bazel info execution_root` (absolute).
    pub exec_root: String,
    /// `bazel info output_base` (absolute).
    pub output_base: String,
    /// Canonical repo name → absolute source path of local repositories (`local_path_override`,
    /// `local_repository`). Relative paths are taken relative to `workspace_root`.
    pub local_repos: BTreeMap<String, String>,
}

/// Where an artifact lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Place {
    /// Workspace-relative source file (also a source of a local repository inside the workspace).
    Workspace(String),
    /// Absolute path of a generated file (below the execution root, or the output base for `external/…`).
    Output(String),
    /// Source file of a non-local external repository (below `<output_base>/external/<repo>`).
    External {
        /// Canonical repository name (the path segment, already canonical).
        repo: String,
        /// Absolute path.
        abs: String,
    },
    /// Any other absolute path (sources of local repositories outside the workspace, absolute relative paths).
    Absolute(String),
}

impl Place {
    /// The workspace-relative path of a [`Place::Workspace`].
    pub fn workspace_rel(&self) -> Option<&str> {
        match self {
            Place::Workspace(rel) => Some(rel),
            _ => None,
        }
    }

    /// The absolute path; `workspace_root` is used for [`Place::Workspace`].
    pub fn to_abs(&self, workspace_root: &str) -> String {
        match self {
            Place::Workspace(rel) => paths::join(workspace_root, rel),
            Place::Output(abs) | Place::External { abs, .. } | Place::Absolute(abs) => abs.clone(),
        }
    }
}

/// `"external/<repo>/…"` or `"../<repo>/…"`: the repository segment.
fn external_repo_segment(p: &str) -> Option<&str> {
    let rest = p.strip_prefix("external/").or_else(|| p.strip_prefix("../"))?;
    let repo = rest.split('/').next().unwrap_or_default();
    if repo.is_empty() { None } else { Some(repo) }
}

/// `s` without spare capacity (`gd_core::paths::normalize` builds absolute paths with `format!`, whose buffer can be
/// up to twice the length; summaries keep tens of thousands of these, D12).
fn tight(mut s: String) -> String {
    s.shrink_to_fit();
    s
}

fn tight_place(p: Place) -> Place {
    match p {
        Place::Workspace(s) => Place::Workspace(tight(s)),
        Place::Output(s) => Place::Output(tight(s)),
        Place::External { repo, abs } => Place::External { repo: tight(repo), abs: tight(abs) },
        Place::Absolute(s) => Place::Absolute(tight(s)),
    }
}

impl PathResolver {
    /// A resolver for a `bazel info` result and a repository mapping: every repository in `mapping.local_repos` with a
    /// path in `mapping.canonical_to_path` (the main repository excluded) is a local repository.
    pub fn from_info(info: &gd_bazel_cli::BazelInfo, mapping: &gd_label::RepoMapping) -> Self {
        let local_repos = mapping
            .local_repos
            .iter()
            .filter(|c| !c.is_empty())
            .filter_map(|c| mapping.canonical_to_path.get(c).map(|p| (c.clone(), paths::join(&info.workspace, p))))
            .collect();
        PathResolver {
            workspace_root: info.workspace.clone(),
            exec_root: info.execution_root.clone(),
            output_base: info.output_base.clone(),
            local_repos,
        }
    }

    fn local_path(&self, repo: &str) -> Option<String> {
        self.local_repos.get(repo).map(|p| paths::join(&self.workspace_root, p))
    }

    /// HG `isExternal`: the repository segment of `root_path` (or of `relative_path`) names a non-local repository.
    fn is_external(&self, root_path: &str, relative_path: &str) -> bool {
        let repo = if root_path.starts_with("../") || root_path.starts_with("external/") {
            external_repo_segment(root_path)
        } else if relative_path.starts_with("external/") {
            external_repo_segment(relative_path)
        } else {
            return false;
        };
        repo.is_none_or(|r| !self.local_repos.contains_key(r))
    }

    /// An absolute path inside the workspace becomes [`Place::Workspace`], anything else [`Place::Absolute`].
    fn absolute_place(&self, abs: String) -> Place {
        let ws = paths::normalize(&self.workspace_root);
        match paths::strip_root(&ws, &abs) {
            Some(rel) if !self.workspace_root.is_empty() && !rel.is_empty() => Place::Workspace(rel.to_string()),
            _ => Place::Absolute(abs),
        }
    }

    /// HG `resolveOutput(execRootRelativePath)`: `external/…` lives in the output base, everything else in the
    /// execution root.
    fn output_abs(&self, exec_rel: &str) -> String {
        if exec_rel == "external" || exec_rel.starts_with("external/") {
            paths::join(&self.output_base, exec_rel)
        } else {
            paths::join(&self.exec_root, exec_rel)
        }
    }

    /// hirschgarten-sync.md §9.1, in HG's order:
    /// 1. `root_path` `external/<repo>` or `../<repo>` of a **local** repository → its source tree
    ///    ([`Place::Workspace`] when that is inside the workspace, else [`Place::Absolute`]);
    /// 2. a `relative_path` starting with `/` → [`Place::Absolute`];
    /// 3. a source outside external repositories → [`Place::Workspace`];
    /// 4. `root_path` `external/<repo>` → [`Place::External`] below the output base;
    /// 5. otherwise generated: below the execution root ([`Place::Output`]); a path starting with `external/` (Bazel 7
    ///    style source of an external repository) or `../<repo>` (sibling repository layout) → [`Place::External`].
    pub fn resolve(&self, a: &info::ArtifactLocation) -> Place {
        tight_place(self.resolve_inner(a))
    }

    fn resolve_inner(&self, a: &info::ArtifactLocation) -> Place {
        let root = a.root_path.trim_end_matches('/');
        let rel = a.relative_path.as_str();
        if (root.starts_with("external/") || root.starts_with("../"))
            && let Some(repo) = external_repo_segment(root)
            && let Some(local) = self.local_path(repo)
        {
            return self.absolute_place(paths::join(&local, rel));
        }
        if rel.starts_with('/') {
            return Place::Absolute(paths::normalize(rel));
        }
        if a.is_source && !self.is_external(root, rel) {
            return Place::Workspace(paths::normalize(rel));
        }
        if root.starts_with("external/") {
            let repo = external_repo_segment(root).unwrap_or_default().to_string();
            return Place::External { repo, abs: paths::join(&self.output_base, &format!("{root}/{rel}")) };
        }
        let exec_rel = if root.is_empty() { paths::normalize(rel) } else { paths::normalize(&format!("{root}/{rel}")) };
        if root.starts_with("../") {
            // HG: `execution_root / "../<repo>" / relative_path` (the sibling layout keeps repositories next to the
            // main repository's execroot).
            let repo = external_repo_segment(root).unwrap_or_default().to_string();
            return Place::External { repo, abs: paths::join(&self.exec_root, &exec_rel) };
        }
        if a.is_source && exec_rel.starts_with("external/") {
            let repo = external_repo_segment(&exec_rel).unwrap_or_default().to_string();
            return Place::External { repo, abs: self.output_abs(&exec_rel) };
        }
        Place::Output(self.output_abs(&exec_rel))
    }

    /// The absolute path of an artifact ([`PathResolver::resolve`], workspace paths joined to `workspace_root`).
    pub fn abs(&self, a: &info::ArtifactLocation) -> String {
        tight(self.resolve_inner(a).to_abs(&self.workspace_root))
    }

    /// An execroot path as the aspect reports it for `java_home_path`, `interpreter_path`, … to an absolute path:
    /// strips `/proc/self/cwd`; absolute paths are kept; `external/…` is below the output base; anything else
    /// (`bazel-out/…`, main-repository paths, `../<repo>/…`) is below the execution root.
    pub fn exec_path(&self, s: &str) -> String {
        tight(self.exec_path_inner(s))
    }

    fn exec_path_inner(&self, s: &str) -> String {
        let s = s.trim();
        let path = if s == PROC_SELF_CWD {
            ""
        } else {
            s.strip_prefix(PROC_SELF_CWD).and_then(|r| r.strip_prefix('/')).unwrap_or(s)
        };
        if path.starts_with('/') {
            return paths::normalize(path);
        }
        if path.is_empty() {
            return paths::normalize(&self.exec_root);
        }
        self.output_abs(&paths::normalize(path))
    }
}

#[cfg(test)]
mod tests;
