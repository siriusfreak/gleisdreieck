//! Persisted sync snapshot (WP8b). No raw infos are persisted (D12): `summaries` are the reduced records; the
//! `TargetIndex` is persisted separately (`index-<h>.json`) and not duplicated here.
//!
//! Shard format (one JSON object per file `snap-<h>-<n>.json`, written by [`ShardWriter`], read by [`ShardReader`]):
//! - shard 0: `{"kind":"header","header":{"version":3,"created_ms":…,"bazel":…,"repo_mapping":…,"rule_sets":…,
//!   "scope":…,"outcome":…,"model":…,"roots":[…],"config":…,"summary_count":N}}`;
//! - shards 1..: `{"kind":"summaries","start":i,"items":[InfoSummary…]}`, consecutive, in snapshot order.

use crate::{aspect, config, model, reduce, scope};
use std::collections::{BTreeMap, BTreeSet};

/// The persisted result of a sync.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncSnapshot {
    /// = 3 ([`SNAPSHOT_VERSION`]).
    pub version: u32,
    /// Wall-clock time of the sync (ms since the Unix epoch).
    pub created_ms: u64,
    /// `bazel info` of the sync.
    pub bazel: gd_bazel_cli::BazelInfo,
    /// Repository mapping (incl. local repositories discovered in S8a).
    pub repo_mapping: gd_label::RepoMapping,
    /// Rule sets the aspect was materialised with.
    pub rule_sets: Vec<aspect::RuleSet>,
    /// What the sync covered.
    pub scope: scope::SyncScope,
    /// How it ended.
    pub outcome: Outcome,
    /// Language-server model.
    pub model: model::ProjectModel,
    /// Reduced infos (label order when produced by the graph or [`merge`]).
    pub summaries: Vec<reduce::InfoSummary>,
    /// Root labels of the graph (`graph::TargetGraph::roots`), kept so that a partial sync can rebuild the graph
    /// and the imported set over the merged summaries (HG merges `rootTargets` the same way).
    #[serde(default)]
    pub roots: Vec<String>,
    /// The effective Bazel configuration the model was derived from (docs/DESIGN-v4-lsp.md §1.2, D29; v3). `None`
    /// for a sync that ran no options probe (query only).
    #[serde(default)]
    pub config: Option<config::EffectiveConfig>,
}

/// Current snapshot format version (3: the header carries the [`config::EffectiveConfig`]; a v2 snapshot is not
/// loaded, so the project syncs again).
pub const SNAPSHOT_VERSION: u32 = 3;

/// Default maximum shard size (§3.5: ≤ 8 MiB per file).
pub const MAX_SHARD_BYTES: usize = 8 * 1024 * 1024;

/// How a sync ended.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Outcome {
    /// Every info was produced.
    Complete,
    /// The build failed for some targets (exit 1 with info files).
    Partial {
        /// Number of errors reported.
        errors: u32,
    },
    /// No aspect results (no `project.write`, or info source `query`).
    QueryOnly,
}

fn merge_outcome(prev: Outcome, new: Outcome) -> Outcome {
    match (prev, new) {
        (Outcome::QueryOnly, _) | (_, Outcome::QueryOnly) => Outcome::QueryOnly,
        (Outcome::Partial { errors: a }, Outcome::Partial { errors: b }) => {
            Outcome::Partial { errors: a.saturating_add(b) }
        }
        (Outcome::Partial { errors }, Outcome::Complete) | (Outcome::Complete, Outcome::Partial { errors }) => {
            Outcome::Partial { errors }
        }
        (Outcome::Complete, Outcome::Complete) => Outcome::Complete,
    }
}

fn merge_scope(prev: scope::SyncScope, new: scope::SyncScope) -> scope::SyncScope {
    use scope::SyncScope::{Full, Patterns};
    match (prev, new) {
        (_, Full { build }) => Full { build },
        (Full { build }, Patterns { .. }) => Full { build },
        (Patterns { patterns: a, build: ba }, Patterns { patterns: b, build: bb }) => {
            let mut patterns = a;
            for p in b {
                if !patterns.contains(&p) {
                    patterns.push(p);
                }
            }
            Patterns { patterns, build: ba && bb }
        }
    }
}

fn merge_mapping(prev: gd_label::RepoMapping, new: gd_label::RepoMapping) -> gd_label::RepoMapping {
    let mut m = prev;
    if new.mode != gd_label::RepoMode::Unknown {
        m.mode = new.mode;
    }
    m.apparent_to_canonical.extend(new.apparent_to_canonical);
    m.canonical_to_path.extend(new.canonical_to_path);
    m.local_repos.extend(new.local_repos);
    m
}

/// Newer wins per key (HG `WorkspaceSnapshotBuilder.merge`): summaries by label (`partial` replaces `prev`; the
/// result is in label order), repository maps merged with `partial` winning, rule sets and roots united, `bazel` and
/// `created_ms` from `partial`. Scope: a full previous sync stays `Full`; patterns are united. Outcome: `QueryOnly`
/// if either is, else the errors of both are added up (a clean partial sync does not clear errors elsewhere). The
/// model of `partial` is used unless it is empty (the engine recomputes the model from the merged graph, S8b).
/// Removals are not detected (HG: "removals are not handled"); a full sync fixes them.
pub fn merge(prev: SyncSnapshot, partial: SyncSnapshot) -> SyncSnapshot {
    let mut by_label: BTreeMap<String, reduce::InfoSummary> = BTreeMap::new();
    for s in prev.summaries.into_iter().chain(partial.summaries) {
        by_label.insert(s.label.clone(), s);
    }
    let rule_sets: BTreeSet<aspect::RuleSet> = prev.rule_sets.into_iter().chain(partial.rule_sets).collect();
    let roots: BTreeSet<String> = prev.roots.into_iter().chain(partial.roots).collect();
    let model = if partial.model == model::ProjectModel::default() { prev.model } else { partial.model };
    SyncSnapshot {
        version: SNAPSHOT_VERSION,
        created_ms: partial.created_ms,
        bazel: partial.bazel,
        repo_mapping: merge_mapping(prev.repo_mapping, partial.repo_mapping),
        rule_sets: rule_sets.into_iter().collect(),
        scope: merge_scope(prev.scope, partial.scope),
        outcome: merge_outcome(prev.outcome, partial.outcome),
        model,
        summaries: by_label.into_values().collect(),
        roots: roots.into_iter().collect(),
        config: partial.config.or(prev.config),
    }
}

#[derive(serde::Serialize)]
struct HeaderOut<'a> {
    version: u32,
    created_ms: u64,
    bazel: &'a gd_bazel_cli::BazelInfo,
    repo_mapping: &'a gd_label::RepoMapping,
    rule_sets: &'a [aspect::RuleSet],
    scope: &'a scope::SyncScope,
    outcome: &'a Outcome,
    model: &'a model::ProjectModel,
    roots: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<&'a config::EffectiveConfig>,
    summary_count: usize,
}

#[derive(serde::Serialize)]
struct HeaderShardOut<'a> {
    kind: &'static str,
    header: HeaderOut<'a>,
}

#[derive(serde::Deserialize)]
struct HeaderIn {
    version: u32,
    created_ms: u64,
    bazel: gd_bazel_cli::BazelInfo,
    repo_mapping: gd_label::RepoMapping,
    rule_sets: Vec<aspect::RuleSet>,
    scope: scope::SyncScope,
    outcome: Outcome,
    model: model::ProjectModel,
    #[serde(default)]
    roots: Vec<String>,
    #[serde(default)]
    config: Option<config::EffectiveConfig>,
    summary_count: usize,
}

#[derive(serde::Deserialize)]
struct ShardIn {
    kind: String,
    #[serde(default)]
    header: Option<HeaderIn>,
    #[serde(default)]
    start: Option<usize>,
    #[serde(default)]
    items: Option<Vec<reduce::InfoSummary>>,
}

/// Incremental: header shard first, then summaries in chunks; `next_shard` returns ≤ max_bytes (8 MiB) per call so
/// the engine writes one shard per tick and never holds all shard strings at once.
///
/// A summary shard holds at least one summary, so a single summary larger than `max_bytes` gets a shard of its own
/// that exceeds the limit; the header shard (model included) is not split either.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShardWriter {
    max_bytes: usize,
    header_done: bool,
    next_summary: usize,
}

impl ShardWriter {
    /// A writer producing shards of at most `max_bytes` (see the type docs for the exceptions).
    pub fn new(max_bytes: usize) -> Self {
        ShardWriter { max_bytes, header_done: false, next_summary: 0 }
    }

    /// The next shard of `s`, `None` when all were returned. Pass the same snapshot to every call.
    pub fn next_shard(&mut self, s: &SyncSnapshot) -> Option<String> {
        if !self.header_done {
            self.header_done = true;
            let h = HeaderShardOut {
                kind: "header",
                header: HeaderOut {
                    version: SNAPSHOT_VERSION,
                    created_ms: s.created_ms,
                    bazel: &s.bazel,
                    repo_mapping: &s.repo_mapping,
                    rule_sets: &s.rule_sets,
                    scope: &s.scope,
                    outcome: &s.outcome,
                    model: &s.model,
                    roots: &s.roots,
                    config: s.config.as_ref(),
                    summary_count: s.summaries.len(),
                },
            };
            return serde_json::to_string(&h).ok();
        }
        if self.next_summary >= s.summaries.len() {
            return None;
        }
        const CLOSE: &[u8] = b"]}";
        let mut out: Vec<u8> = Vec::with_capacity(self.max_bytes.min(1 << 20));
        out.extend_from_slice(
            format!("{{\"kind\":\"summaries\",\"start\":{},\"items\":[", self.next_summary).as_bytes(),
        );
        let mut item: Vec<u8> = Vec::new();
        let mut n = 0usize;
        while let Some(sum) = s.summaries.get(self.next_summary) {
            item.clear();
            if serde_json::to_writer(&mut item, sum).is_err() {
                return None;
            }
            let extra = item.len() + usize::from(n > 0) + CLOSE.len();
            if n > 0 && out.len() + extra > self.max_bytes {
                break;
            }
            if n > 0 {
                out.push(b',');
            }
            out.extend_from_slice(&item);
            self.next_summary += 1;
            n += 1;
        }
        out.extend_from_slice(CLOSE);
        String::from_utf8(out).ok()
    }
}

/// Partial snapshot assembled from shards.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShardReader {
    partial: Option<SyncSnapshot>,
    expected: usize,
}

impl ShardReader {
    /// An empty reader.
    pub fn new() -> Self {
        ShardReader::default()
    }

    /// Adds the next shard (in writer order). Errors: invalid JSON, unknown kind, a header with another version or a
    /// second header, summaries before the header, out of order or beyond the announced count.
    pub fn feed(&mut self, shard: &str) -> Result<(), String> {
        let s: ShardIn = serde_json::from_str(shard).map_err(|e| format!("snapshot shard: {e}"))?;
        match s.kind.as_str() {
            "header" => {
                if self.partial.is_some() {
                    return Err("snapshot shard: second header".to_string());
                }
                let h = s.header.ok_or_else(|| "snapshot shard: header missing".to_string())?;
                if h.version != SNAPSHOT_VERSION {
                    return Err(format!("snapshot shard: version {} (expected {SNAPSHOT_VERSION})", h.version));
                }
                self.expected = h.summary_count;
                self.partial = Some(SyncSnapshot {
                    version: h.version,
                    created_ms: h.created_ms,
                    bazel: h.bazel,
                    repo_mapping: h.repo_mapping,
                    rule_sets: h.rule_sets,
                    scope: h.scope,
                    outcome: h.outcome,
                    model: h.model,
                    summaries: Vec::with_capacity(h.summary_count.min(1 << 16)),
                    roots: h.roots,
                    config: h.config,
                });
                Ok(())
            }
            "summaries" => {
                let Some(p) = self.partial.as_mut() else {
                    return Err("snapshot shard: summaries before the header".to_string());
                };
                let start = s.start.ok_or_else(|| "snapshot shard: start missing".to_string())?;
                if start != p.summaries.len() {
                    return Err(format!("snapshot shard: starts at {start}, expected {}", p.summaries.len()));
                }
                let items = s.items.unwrap_or_default();
                if p.summaries.len().saturating_add(items.len()) > self.expected {
                    return Err(format!("snapshot shard: more than {} summaries", self.expected));
                }
                p.summaries.extend(items);
                Ok(())
            }
            other => Err(format!("snapshot shard: unknown kind {other:?}")),
        }
    }

    /// The snapshot, once the header and every announced summary were fed.
    pub fn finish(self) -> Result<SyncSnapshot, String> {
        let p = self.partial.ok_or_else(|| "snapshot: header shard missing".to_string())?;
        if p.summaries.len() != self.expected {
            return Err(format!("snapshot: {} of {} summaries", p.summaries.len(), self.expected));
        }
        Ok(p)
    }
}

#[cfg(test)]
mod tests;
