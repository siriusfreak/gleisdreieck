#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Target graph over reduced infos (WP8b).

use crate::reduce;
use std::collections::{BTreeMap, BTreeSet};

/// key → InfoSummary, reverse deps.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TargetGraph {
    targets: BTreeMap<String, reduce::InfoSummary>,
    rdeps: BTreeMap<String, Vec<String>>,
    roots: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Roots {
    /// TargetCompleted labels. (The `Query` variant was cut with A10b by WP0.5.)
    Bep(Vec<String>),
}

impl TargetGraph {
    /// Drops `//<prefix>.bazelbsp` targets.
    pub fn new(summaries: Vec<reduce::InfoSummary>, roots: Roots) -> Self {
        todo!()
    }

    /// BFS (compile + exported; all if < 0).
    pub fn imported(&self, import_depth: i32) -> BTreeSet<String> {
        todo!()
    }

    /// HG ExecutableTargetsComputer (cap 5).
    pub fn executables_for(&self, label: &str, cap: usize) -> Vec<String> {
        todo!()
    }

    /// Canonical repos referenced by info labels that are not in `mapping.local_repos` (S8a: batched `mod show_repo`,
    /// ≤ 4 000 names per call, to discover `local_path_override`/`local_repository` modules — HG `extendRepoMapping`).
    pub fn unknown_repos(&self, mapping: &gd_label::RepoMapping) -> Vec<String> {
        todo!()
    }

    pub fn get(&self, label: &str) -> Option<&reduce::InfoSummary> {
        todo!()
    }

    pub fn len(&self) -> usize {
        todo!()
    }

    pub fn is_empty(&self) -> bool {
        todo!()
    }
}
