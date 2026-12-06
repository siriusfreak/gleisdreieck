#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Artifact path resolution (WP8b, hirschgarten-sync.md §9.1).

use crate::info;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PathResolver {
    pub workspace_root: String,
    pub exec_root: String,
    pub output_base: String,
    /// Canonical repo name → absolute source path of local repositories.
    pub local_repos: BTreeMap<String, String>,
}

/// Where an artifact lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Place {
    /// Workspace-relative source file.
    Workspace(String),
    /// Absolute path of a generated file.
    Output(String),
    External {
        repo: String,
        abs: String,
    },
    Absolute(String),
}

impl PathResolver {
    /// hirschgarten-sync.md §9.1.
    pub fn resolve(&self, a: &info::ArtifactLocation) -> Place {
        todo!()
    }

    pub fn abs(&self, a: &info::ArtifactLocation) -> String {
        todo!()
    }

    /// Strips `/proc/self/cwd`, execroot-relative.
    pub fn exec_path(&self, s: &str) -> String {
        todo!()
    }
}
