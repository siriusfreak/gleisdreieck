#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Persisted sync snapshot (WP8b). No raw infos are persisted (D12): `summaries` are the reduced records; the
//! `TargetIndex` is persisted separately (`index-<h>.json`) and not duplicated here.

use crate::{aspect, model, reduce, scope};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncSnapshot {
    /// = 2.
    pub version: u32,
    pub created_ms: u64,
    pub bazel: gd_bazel_cli::BazelInfo,
    pub repo_mapping: gd_label::RepoMapping,
    pub rule_sets: Vec<aspect::RuleSet>,
    pub scope: scope::SyncScope,
    pub outcome: Outcome,
    pub model: model::ProjectModel,
    pub summaries: Vec<reduce::InfoSummary>,
}

/// Current snapshot format version.
pub const SNAPSHOT_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Outcome {
    Complete,
    Partial { errors: u32 },
    QueryOnly,
}

/// Newer wins per key.
pub fn merge(prev: SyncSnapshot, partial: SyncSnapshot) -> SyncSnapshot {
    todo!()
}

/// Incremental: header shard first, then summaries in chunks; `next_shard` returns ≤ max_bytes (8 MiB) per call so
/// the engine writes one shard per tick and never holds all shard strings at once.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShardWriter {
    max_bytes: usize,
    header_done: bool,
    next_summary: usize,
}

impl ShardWriter {
    pub fn new(max_bytes: usize) -> Self {
        todo!()
    }

    pub fn next_shard(&mut self, s: &SyncSnapshot) -> Option<String> {
        todo!()
    }
}

/// Partial snapshot assembled from shards.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShardReader {
    partial: Option<SyncSnapshot>,
}

impl ShardReader {
    pub fn new() -> Self {
        todo!()
    }

    pub fn feed(&mut self, shard: &str) -> Result<(), String> {
        todo!()
    }

    pub fn finish(self) -> Result<SyncSnapshot, String> {
        todo!()
    }
}
