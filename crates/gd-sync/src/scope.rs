#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Sync scope, change classification and sharding (WP8b). Sync patterns come from
//! `gd_projectview::derived_patterns` only (no second implementation here).

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SyncScope {
    Full { build: bool },
    Patterns { patterns: Vec<String>, build: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ChangeClass {
    NeedsFull,
    Patterns(Vec<String>),
    /// Later.
    OwnersOf(Vec<String>),
    Ignore,
}

/// hirschgarten-sync.md §9.6 + `.bazeliskrc` and `*.MODULE.bazel` → NeedsFull.
pub fn classify(changed_rel_paths: &[String], packages: &dyn Fn(&str) -> Option<String>) -> ChangeClass {
    todo!()
}

pub fn shard(p: &[gd_label::patterns::TargetPattern], size: usize) -> Vec<Vec<gd_label::patterns::TargetPattern>> {
    todo!()
}
