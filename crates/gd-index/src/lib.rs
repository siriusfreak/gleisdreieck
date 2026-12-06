#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Compact target index shared by run/test mapping, the engine and the plugin (docs/DESIGN.md §2.4.10a, WP2b).

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Lang {
    Java,
    Kotlin,
    Scala,
    Python,
    Go,
    Cc,
    Proto,
    Shell,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TargetSummary {
    /// Display form `"//a:b"` or `"@@r//a:b"`; `@@//a:b` is normalised to `"//a:b"`.
    pub label: String,
    pub kind: String,
    pub is_test: bool,
    pub is_executable: bool,
    pub tags: Vec<String>,
    pub langs: Vec<Lang>,
    /// Workspace-relative source files.
    pub srcs: Vec<String>,
    pub main_class: Option<String>,
    pub test_class: Option<String>,
    /// py_binary/py_test: `main` attr, else `<name>.py` (ws-rel).
    pub main_file: Option<String>,
    /// Workspace-relative, real file name.
    pub build_file: Option<String>,
    /// From the query `location`.
    pub build_line: Option<u32>,
    pub external: bool,
    pub source: IndexSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum IndexSource {
    Query,
    Aspect,
}

/// The index; only `targets` is serialised, the lookup maps are rebuilt by [`TargetIndex::finish`].
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct TargetIndex {
    pub targets: Vec<TargetSummary>,
    #[serde(skip)]
    maps: IndexMaps,
}

/// Lookup maps built by `finish()` (private structure owned by WP2b).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct IndexMaps {
    by_label: BTreeMap<String, usize>,
}

impl TargetIndex {
    /// Phase 1 (quick sync); keeps `location`.
    pub fn from_query(targets: &[gd_bazel_cli::query_out::QueryTarget], workspace_root: &str) -> Self {
        todo!()
    }

    /// Per label, newer wins; aspect keeps fields the query lacks.
    pub fn merge(&mut self, newer: TargetIndex) {
        todo!()
    }

    /// Builds by_label, by_file, by_package, executables.
    pub fn finish(&mut self) {
        todo!()
    }

    pub fn get(&self, label: &str) -> Option<&TargetSummary> {
        todo!()
    }

    pub fn targets_for_file(&self, ws_rel: &str) -> Vec<&TargetSummary> {
        todo!()
    }

    /// Direct executables, else dependents (≤ 5).
    pub fn executables_for_file(&self, ws_rel: &str) -> Vec<&TargetSummary> {
        todo!()
    }

    pub fn package(&self, pkg: &str) -> Vec<&TargetSummary> {
        todo!()
    }

    /// Primary package list for completion/resolution (§3.6).
    pub fn packages(&self) -> Vec<&str> {
        todo!()
    }

    /// Substring on label + short name, ranked.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&TargetSummary> {
        todo!()
    }
}

/// `*_test`/`test_suite` → test; `*_binary` → executable. `(test, executable)`.
pub fn guess_kind(rule_class: &str) -> (bool, bool) {
    todo!()
}
