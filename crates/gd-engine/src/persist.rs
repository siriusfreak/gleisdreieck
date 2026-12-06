//! Persistence (docs/DESIGN.md §3.5, Appendix A; WP11a): the **only** place where data-dir file names and storage keys
//! are spelled, the project meta record (`v1/p/<h>/meta`) and the snapshot commit order
//! (shards → index → runconfigs → meta; meta last = commit point).

use crate::{HostIo, IoError};
use gd_index::TargetIndex;
use gd_sync::snapshot::{Outcome, SNAPSHOT_VERSION};
use std::collections::BTreeMap;

/// Data-dir file names (flat: the host has no mkdir; reused because there is no delete API).
pub mod names {
    /// `snap-<h>-<n>.json`: snapshot shard `n` (written one per tick, ≤ 8 MiB each).
    pub fn snap(h: &str, n: u32) -> String {
        format!("snap-{h}-{n}.json")
    }

    /// `index-<h>.json`: the serialised [`gd_index::TargetIndex`] (editor/run fast path).
    pub fn index(h: &str) -> String {
        format!("index-{h}.json")
    }

    /// `runconfigs-<h>.json`: exported run configurations (written by the engine, read by the plugin export).
    pub fn runconfigs(h: &str) -> String {
        format!("runconfigs-{h}.json")
    }

    /// `bep-<h>-<slot>.json` (slot 0..3 round-robin; larger slots wrap).
    pub fn bep(h: &str, slot: u8) -> String {
        format!("bep-{h}-{}.json", slot % super::BEP_SLOTS)
    }

    /// `bep-probe-<h>.json`: BEP of the options probe (§4.2.2 S2b).
    pub fn probe_bep(h: &str) -> String {
        format!("bep-probe-{h}.json")
    }

    /// `targets-<h>.txt`: `--target_pattern_file` of plugin jobs.
    pub fn targets(h: &str) -> String {
        format!("targets-{h}.txt")
    }

    /// `query-<h>.txt`: query expression file of the quick sync.
    pub fn query(h: &str) -> String {
        format!("query-{h}.txt")
    }

    /// `bep-run-<hex16 of config id>.json`: BEP of a per-target run configuration (Appendix A; the same name as
    /// `gd_runtest::ids::bep_file_for`).
    pub fn bep_run(config_id: &str) -> String {
        format!("bep-run-{}.json", gd_core::hex16(gd_core::fnv1a64(config_id.as_bytes())))
    }

    /// `bep-run-adhoc-<slot>.json` (slot 0..3 round-robin; larger slots wrap): BEP of ad-hoc runs.
    pub fn bep_run_adhoc(slot: u8) -> String {
        format!("bep-run-adhoc-{}.json", slot % super::BEP_SLOTS)
    }
}

/// `storage` keys.
pub mod keys {
    /// `v1/p/<h>/meta`: the project meta record ([`super::Meta`], JSON).
    pub fn meta(h: &str) -> String {
        format!("v1/p/{h}/meta")
    }

    /// `v1/p/<h>/recent`: up to 50 recently used labels (MRU; written by the plugin, read by the engine).
    pub fn recent(h: &str) -> String {
        format!("v1/p/{h}/recent")
    }

    /// `v1/p/<h>/pv`: project-relative project-view override.
    pub fn pv(h: &str) -> String {
        format!("v1/p/{h}/pv")
    }
}

/// `hex16(fnv1a64(root))`: the per-root hash used in file names, storage keys and timer ids (`gd.tick.<h>`).
pub fn root_hash(root: &str) -> String {
    gd_core::hex16(gd_core::fnv1a64(root.as_bytes()))
}

/// Number of round-robin BEP slots per root (`bep-<h>-0..3.json`).
pub const BEP_SLOTS: u8 = 4;

/// A job that was running when the meta was last written (`meta.job_in_progress`, §4.1 "Interrupted job recovery").
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JobMarker {
    /// `JobKind` name (`"Sync"`, `"PartialSync"`, …).
    pub kind: String,
    /// Job title as shown to the user.
    pub title: String,
    /// `HostIo::now_ms` at job start.
    pub started_ms: u64,
}

/// The project meta record stored under [`keys::meta`] (§3.5). Unknown fields are ignored and missing ones default, so
/// older/newer plugin versions can read each other's records. The record written last by a sync is the commit point
/// of that sync's files (see [`SnapshotCommit`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Meta {
    /// The project root this record belongs to (guards against hash collisions).
    pub root: String,
    /// `now_ms` of the last committed sync; `None` = never synced.
    pub last_sync_ms: Option<u64>,
    /// Outcome of the last committed sync.
    pub outcome: Option<Outcome>,
    /// `bazel info release` of the last sync (e.g. `"8.2.0"`).
    pub bazel_release: Option<String>,
    /// `bazel info execution_root` of the last sync (re-open `ifNeeded` check, §4.1).
    pub execution_root: Option<String>,
    /// Snapshot format version of the committed shards (must equal `SNAPSHOT_VERSION`).
    pub snapshot_version: u32,
    /// Number of committed snapshot shards `snap-<h>-0..n`.
    pub snapshot_shards: u32,
    /// Generated files we wrote: project-relative path → `hex16(fnv1a64(content))` (ownership rule, §4.2.6).
    pub written: BTreeMap<String, String>,
    /// One-time flags (onboarding notifications shown, version warnings, …), owned by the code that sets them.
    pub onboarding: BTreeMap<String, bool>,
    /// Set at the start of a tracked job and cleared at its end; found at warm-up → "interrupted" (§4.1).
    pub job_in_progress: Option<JobMarker>,
}

impl Meta {
    /// A fresh record for `root` (never synced).
    pub fn new(root: &str) -> Self {
        Self { root: root.to_string(), ..Self::default() }
    }

    /// Parses a stored record; `None` for invalid JSON or a record of another root.
    pub fn parse(root: &str, text: &str) -> Option<Self> {
        let m: Meta = serde_json::from_str(text).ok()?;
        (m.root == root).then_some(m)
    }

    /// Serialises the record (compact JSON).
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Loads the record of `root` from storage (`None` when absent, unreadable or of another root).
    pub fn load(io: &mut dyn HostIo, root: &str) -> Option<Self> {
        let text = io.storage_get(&keys::meta(&root_hash(root)))?;
        Self::parse(root, &text)
    }

    /// Writes the record to storage.
    pub fn save(&self, io: &mut dyn HostIo) -> Result<(), IoError> {
        io.storage_set(&keys::meta(&root_hash(&self.root)), &self.to_json())
    }

    /// True when the record claims a committed sync (last_sync_ms set and a current snapshot version). Whether the
    /// shard files still exist is checked by [`Meta::shards_present`].
    pub fn claims_snapshot(&self) -> bool {
        self.last_sync_ms.is_some() && self.snapshot_version == SNAPSHOT_VERSION
    }

    /// Checks that the shard files `snap-<h>-0..snapshot_shards` exist (sizes via `stat_external` on the data dir,
    /// falling back to reading the file). A record whose shard count does not match the files is "never synced"
    /// (§3.5).
    pub fn shards_present(&self, io: &mut dyn HostIo) -> bool {
        let h = root_hash(&self.root);
        let dir = io.data_dir().ok();
        (0..self.snapshot_shards).all(|n| {
            let name = names::snap(&h, n);
            let stat = dir.as_deref().map(|d| io.stat_external(&data_path(d, &name)));
            match stat {
                Some(Ok(size)) => size.is_some(),
                _ => matches!(io.read_data(&name), Ok(Some(_))),
            }
        })
    }

    /// Forgets the committed sync (keeps `written`, `onboarding` and `job_in_progress`).
    pub fn forget_snapshot(&mut self) {
        self.last_sync_ms = None;
        self.outcome = None;
        self.snapshot_shards = 0;
        self.snapshot_version = 0;
    }
}

/// Absolute path of a data-dir file name.
pub fn data_path(data_dir: &str, name: &str) -> String {
    if data_dir.ends_with('/') { format!("{data_dir}{name}") } else { format!("{data_dir}/{name}") }
}

/// Serialises a target index for [`names::index`] (only `targets` is stored; lookup maps are rebuilt on load).
pub fn index_to_json(index: &TargetIndex) -> String {
    serde_json::to_string(index).unwrap_or_default()
}

/// Parses an index written by [`index_to_json`]. The caller must call `TargetIndex::finish` afterwards.
pub fn index_from_json(text: &str) -> Result<TargetIndex, String> {
    serde_json::from_str(text).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CommitStage {
    Shards,
    Index,
    RunConfigs,
}

/// Enforces the write order at sync end (§3.5): snapshot shards (one per tick) → index → runconfigs → meta. The meta
/// is written last and is the commit point: a crash before it leaves the previous meta, which still describes a
/// consistent set of files as long as its shard count is checked on load ([`Meta::shards_present`]).
///
/// Out-of-order calls fail with `IoError::Invalid` and write nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotCommit {
    h: String,
    stage: CommitStage,
    shards: u32,
    index_written: bool,
}

impl SnapshotCommit {
    /// Starts a commit for the root with hash `h` ([`root_hash`]).
    pub fn new(h: &str) -> Self {
        Self { h: h.to_string(), stage: CommitStage::Shards, shards: 0, index_written: false }
    }

    /// Number of shards written so far.
    pub fn shards(&self) -> u32 {
        self.shards
    }

    /// Writes the next shard (`snap-<h>-<n>.json`) and returns its number.
    pub fn write_shard(&mut self, io: &mut dyn HostIo, text: &str) -> Result<u32, IoError> {
        if self.stage != CommitStage::Shards {
            return Err(IoError::Invalid("commit order: shards must be written before the index".into()));
        }
        let n = self.shards;
        io.write_data(&names::snap(&self.h, n), text)?;
        self.shards = n.saturating_add(1);
        Ok(n)
    }

    /// Writes `index-<h>.json`.
    pub fn write_index(&mut self, io: &mut dyn HostIo, index: &TargetIndex) -> Result<(), IoError> {
        if self.stage > CommitStage::Index {
            return Err(IoError::Invalid("commit order: index must be written before the run configurations".into()));
        }
        io.write_data(&names::index(&self.h), &index_to_json(index))?;
        self.stage = CommitStage::Index;
        self.index_written = true;
        Ok(())
    }

    /// Writes `runconfigs-<h>.json` (requires the index to be written first).
    pub fn write_runconfigs(&mut self, io: &mut dyn HostIo, json: &str) -> Result<(), IoError> {
        if !self.index_written {
            return Err(IoError::Invalid("commit order: index must be written before the run configurations".into()));
        }
        io.write_data(&names::runconfigs(&self.h), json)?;
        self.stage = CommitStage::RunConfigs;
        Ok(())
    }

    /// The commit point: stores `meta` with the shard count and snapshot version of this commit, the sync time and
    /// outcome, and clears `job_in_progress`. Requires the index to be written.
    pub fn commit(self, io: &mut dyn HostIo, meta: &mut Meta, now_ms: u64, outcome: Outcome) -> Result<(), IoError> {
        if !self.index_written {
            return Err(IoError::Invalid("commit order: meta is written last, after shards and index".into()));
        }
        meta.snapshot_shards = self.shards;
        meta.snapshot_version = SNAPSHOT_VERSION;
        meta.last_sync_ms = Some(now_ms);
        meta.outcome = Some(outcome);
        meta.job_in_progress = None;
        meta.save(io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeIo;

    #[test]
    fn names_and_keys_match_appendix_a() {
        let h = root_hash("/w/ws");
        assert_eq!(h.len(), 16);
        assert_eq!(h, gd_core::hex16(gd_core::fnv1a64(b"/w/ws")));
        assert_eq!(names::snap(&h, 3), format!("snap-{h}-3.json"));
        assert_eq!(names::index(&h), format!("index-{h}.json"));
        assert_eq!(names::runconfigs(&h), format!("runconfigs-{h}.json"));
        assert_eq!(names::bep(&h, 2), format!("bep-{h}-2.json"));
        assert_eq!(names::bep(&h, 5), format!("bep-{h}-1.json"));
        assert_eq!(names::probe_bep(&h), format!("bep-probe-{h}.json"));
        assert_eq!(names::targets(&h), format!("targets-{h}.txt"));
        assert_eq!(names::query(&h), format!("query-{h}.txt"));
        assert_eq!(names::bep_run_adhoc(7), "bep-run-adhoc-3.json");
        let id_hash = gd_core::hex16(gd_core::fnv1a64(b"bz-t-1"));
        assert_eq!(names::bep_run("bz-t-1"), format!("bep-run-{id_hash}.json"));
        assert_eq!(keys::meta(&h), format!("v1/p/{h}/meta"));
        assert_eq!(keys::recent(&h), format!("v1/p/{h}/recent"));
        assert_eq!(keys::pv(&h), format!("v1/p/{h}/pv"));
        // Flat names only (the data dir has no mkdir).
        for n in [names::snap(&h, 0), names::index(&h), names::bep(&h, 0), names::bep_run("x")] {
            assert!(!n.contains('/'), "{n}");
        }
    }

    #[test]
    fn root_hash_differs_per_root() {
        assert_ne!(root_hash("/a"), root_hash("/b"));
        assert_eq!(root_hash(""), "cbf29ce484222325");
    }

    #[test]
    fn meta_round_trip_and_tolerance() {
        let mut m = Meta::new("/w");
        m.last_sync_ms = Some(5);
        m.outcome = Some(Outcome::Partial { errors: 2 });
        m.written.insert(".classpath".into(), "00ff".into());
        m.job_in_progress = Some(JobMarker { kind: "Sync".into(), title: "Sync".into(), started_ms: 1 });
        let back = Meta::parse("/w", &m.to_json()).unwrap();
        assert_eq!(back, m);
        // Another root's record is rejected.
        assert!(Meta::parse("/other", &m.to_json()).is_none());
        // Missing fields default, unknown fields are ignored.
        let lenient = Meta::parse("/w", r#"{"root":"/w","future_field":[1,2]}"#).unwrap();
        assert_eq!(lenient, Meta::new("/w"));
        assert!(Meta::parse("/w", "not json").is_none());
        assert!(Meta::parse("/w", "").is_none());
    }

    #[test]
    fn meta_snapshot_claims() {
        let mut io = FakeIo::new();
        let mut m = Meta::new("/w");
        assert!(!m.claims_snapshot());
        m.last_sync_ms = Some(1);
        m.snapshot_version = SNAPSHOT_VERSION;
        m.snapshot_shards = 2;
        assert!(m.claims_snapshot());
        assert!(!m.shards_present(&mut io));
        let h = root_hash("/w");
        io.write_data(&names::snap(&h, 0), "a").unwrap();
        assert!(!m.shards_present(&mut io));
        io.write_data(&names::snap(&h, 1), "b").unwrap();
        assert!(m.shards_present(&mut io));
        m.snapshot_version = SNAPSHOT_VERSION + 1;
        assert!(!m.claims_snapshot());
        m.forget_snapshot();
        assert_eq!(m.snapshot_shards, 0);
        assert!(m.last_sync_ms.is_none());
    }

    #[test]
    fn meta_save_and_load() {
        let mut io = FakeIo::new();
        assert!(Meta::load(&mut io, "/w").is_none());
        let mut m = Meta::new("/w");
        m.onboarding.insert("first-sync".into(), true);
        m.save(&mut io).unwrap();
        assert_eq!(Meta::load(&mut io, "/w"), Some(m));
    }

    #[test]
    fn commit_order_is_enforced() {
        let mut io = FakeIo::new();
        let h = root_hash("/w");
        let mut meta = Meta::new("/w");
        meta.job_in_progress = Some(JobMarker { kind: "Sync".into(), title: "Sync".into(), started_ms: 0 });

        // Meta before index: refused, nothing written.
        let c = SnapshotCommit::new(&h);
        assert!(matches!(c.commit(&mut io, &mut meta, 9, Outcome::Complete), Err(IoError::Invalid(_))));
        assert!(io.storage_value(&keys::meta(&h)).is_none());

        // Runconfigs before index: refused.
        let mut c = SnapshotCommit::new(&h);
        assert!(c.write_runconfigs(&mut io, "[]").is_err());

        let mut c = SnapshotCommit::new(&h);
        assert_eq!(c.write_shard(&mut io, "s0").unwrap(), 0);
        assert_eq!(c.write_shard(&mut io, "s1").unwrap(), 1);
        c.write_index(&mut io, &TargetIndex::default()).unwrap();
        // Shards after the index: refused.
        assert!(c.write_shard(&mut io, "late").is_err());
        c.write_runconfigs(&mut io, "[]").unwrap();
        // Index after runconfigs: refused.
        assert!(c.write_index(&mut io, &TargetIndex::default()).is_err());
        assert_eq!(c.shards(), 2);
        c.commit(&mut io, &mut meta, 42, Outcome::Complete).unwrap();

        assert_eq!(meta.snapshot_shards, 2);
        assert_eq!(meta.last_sync_ms, Some(42));
        assert!(meta.job_in_progress.is_none());
        let order: Vec<String> = io.write_log().iter().map(|(_, n)| n.clone()).collect();
        assert_eq!(
            order,
            vec![names::snap(&h, 0), names::snap(&h, 1), names::index(&h), names::runconfigs(&h), keys::meta(&h)]
        );
        let stored = Meta::load(&mut io, "/w").unwrap();
        assert_eq!(stored, meta);
        assert!(stored.claims_snapshot() && stored.shards_present(&mut io));
    }

    #[test]
    fn index_json_round_trip() {
        let idx = TargetIndex::default();
        let text = index_to_json(&idx);
        assert_eq!(index_from_json(&text).unwrap(), idx);
        assert!(index_from_json("{").is_err());
    }

    #[test]
    fn data_path_joins() {
        assert_eq!(data_path("/d", "x.json"), "/d/x.json");
        assert_eq!(data_path("/d/", "x.json"), "/d/x.json");
    }
}
