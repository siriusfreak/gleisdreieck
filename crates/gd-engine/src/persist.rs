//! Persistence (docs/DESIGN.md §3.5, Appendix A; WP11a): the **only** place where data-dir file names and storage keys
//! are spelled, the project meta record (`v1/p/<h>/meta`) and the snapshot commit order
//! (shards → index → runconfigs → meta; meta last = commit point).
//!
//! The snapshot shards and the index parts of a commit go to one of two file sets ("slots"); a commit writes the slot
//! the committed meta does **not** point to and switches slots only with the meta write, so a cancel, crash or write
//! error during S9 leaves the previous commit intact. Every file is at most [`MAX_DATA_FILE_BYTES`] (the index is split
//! into parts like the snapshot), below the host's 16 MiB limit for plugin-dir reads and writes.

use crate::{HostIo, IoError};
use gd_index::TargetIndex;
use gd_sync::snapshot::{Outcome, SNAPSHOT_VERSION};
use std::collections::{BTreeMap, BTreeSet};

/// Data-dir file names (flat: the host has no mkdir; reused because there is no delete API).
pub mod names {
    /// `snap-<h>-<n>.json`: snapshot shard `n` (written one per tick, ≤ 8 MiB each).
    pub fn snap(h: &str, n: u32) -> String {
        format!("snap-{h}-{n}.json")
    }

    /// `index-<h>.json`: the serialised [`gd_index::TargetIndex`] (editor/run fast path); part 0 of slot 0.
    pub fn index(h: &str) -> String {
        format!("index-{h}.json")
    }

    /// Snapshot shard `n` of file set `slot` (see [`super::Meta::slot`]): slot 0 = [`snap`], slot 1 =
    /// `snap-<h>-b<n>.json`.
    pub fn snap_in(h: &str, slot: u32, n: u32) -> String {
        if slot == 0 { snap(h, n) } else { format!("snap-{h}-b{n}.json") }
    }

    /// Index part `n` of file set `slot`: slot 0 = [`index`] for part 0 and `index-<h>-<n>.json` after it, slot 1 =
    /// `index-<h>-b<n>.json`.
    pub fn index_part(h: &str, slot: u32, n: u32) -> String {
        match (slot, n) {
            (0, 0) => index(h),
            (0, n) => format!("index-{h}-{n}.json"),
            (_, n) => format!("index-{h}-b{n}.json"),
        }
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
    /// Prefix of every per-root key (`v1/p/<h>/…`).
    pub const PREFIX: &str = "v1/p/";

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

    /// `v1/p/<h>/diags`: the build diagnostics the plugin published for the root (written and read by the plugin,
    /// so a re-instantiated plugin can clear them).
    pub fn diags(h: &str) -> String {
        format!("v1/p/{h}/diags")
    }

    /// `v1/p/<h>/notes`: the files with a "not in Bazel sync" note (written and read by the plugin).
    pub fn notes(h: &str) -> String {
        format!("v1/p/{h}/notes")
    }
}

/// `hex16(fnv1a64(root))`: the per-root hash used in file names, storage keys and timer ids (`gd.tick.<h>`).
pub fn root_hash(root: &str) -> String {
    gd_core::hex16(gd_core::fnv1a64(root.as_bytes()))
}

/// Number of round-robin BEP slots per root (`bep-<h>-0..3.json`).
pub const BEP_SLOTS: u8 = 4;

/// The host refuses plugin-dir reads and writes over 16 MiB (`sandbox::MAX_READ_BYTES` / `MAX_WRITE_BYTES`,
/// `OI/crates/ide-plugin/src/sandbox.rs`). [`crate::fake::FakeIo`] enforces the same limit.
pub const HOST_DATA_LIMIT: usize = 16 << 20;

/// Largest data file the engine writes for a snapshot (shards and index parts): half the host limit, so a part that
/// overshoots by one large entry still fits.
pub const MAX_DATA_FILE_BYTES: usize = 8 << 20;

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
    /// File set of the committed shards and index parts (0 or 1; see [`names::snap_in`], [`names::index_part`]).
    /// Missing in records of older versions = 0, the original names.
    pub slot: u32,
    /// Number of committed index parts; 0 (older records) = the single file `index-<h>.json`.
    pub index_parts: u32,
    /// Generated files we wrote: project-relative path → `hex16(fnv1a64(content))` (ownership rule, §4.2.6).
    pub written: BTreeMap<String, String>,
    /// One-time flags (onboarding notifications shown, version warnings, …), owned by the code that sets them.
    pub onboarding: BTreeMap<String, bool>,
    /// Set at the start of a tracked job and cleared at its end; found at warm-up → "interrupted" (§4.1).
    pub job_in_progress: Option<JobMarker>,
    /// Host session (opaque token, `Engine::set_host_session`) whose adoption of this root ran the open logic
    /// (`syncOnOpen`). A later adoption in the same session — a new plugin instance after an idle reclaim or a
    /// restart on a grant change — skips it.
    pub session: Option<String>,
    /// Keys of the once-per-session notifications already shown in [`Meta::session`].
    pub session_once: BTreeSet<String>,
    /// The last sync stopped at an in-IDE guard (`ProjectState::too_large`, docs/DESIGN-v3-daemon.md §7.1). Omitted
    /// when absent, so records without it are byte-identical to v2.1 ones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub too_large: Option<crate::TooLarge>,
    /// BUILD file count of a *large* root (`ProjectState::large_build_files`). Omitted when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub large_build_files: Option<u32>,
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

    /// Name of committed shard `n`.
    pub fn snap_name(&self, n: u32) -> String {
        names::snap_in(&root_hash(&self.root), self.slot, n)
    }

    /// Names of the committed index parts, in order.
    pub fn index_names(&self) -> Vec<String> {
        let h = root_hash(&self.root);
        (0..self.index_parts.max(1)).map(|n| names::index_part(&h, self.slot, n)).collect()
    }

    /// The file set the next commit writes: the one the committed snapshot does not use (slot 0 when there is none).
    pub fn next_slot(&self) -> u32 {
        if self.claims_snapshot() && self.slot == 0 { 1 } else { 0 }
    }

    /// Checks that the shard files `snap-<h>-0..snapshot_shards` exist (sizes via `stat_external` on the data dir,
    /// falling back to reading the file). A record whose shard count does not match the files is "never synced"
    /// (§3.5).
    pub fn shards_present(&self, io: &mut dyn HostIo) -> bool {
        let dir = io.data_dir().ok();
        (0..self.snapshot_shards).all(|n| {
            let name = self.snap_name(n);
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
        self.index_parts = 0;
    }
}

/// Absolute path of a data-dir file name.
pub fn data_path(data_dir: &str, name: &str) -> String {
    if data_dir.ends_with('/') { format!("{data_dir}{name}") } else { format!("{data_dir}/{name}") }
}

/// Serialises a target index for [`names::index`] (only `targets` is stored; lookup maps are rebuilt on load). One
/// string for any size: the engine writes [`index_parts`] instead.
pub fn index_to_json(index: &TargetIndex) -> String {
    serde_json::to_string(index).unwrap_or_default()
}

/// Parses an index written by [`index_to_json`] (or one part of [`index_parts`]). The caller must call
/// `TargetIndex::finish` afterwards.
pub fn index_from_json(text: &str) -> Result<TargetIndex, String> {
    serde_json::from_str(text).map_err(|e| e.to_string())
}

/// Appends one index part (parsed by [`index_from_json`]) to `into`.
pub fn append_index_part(into: &mut TargetIndex, part: TargetIndex) {
    if into.targets.is_empty() && into.deps.is_empty() {
        *into = part;
        return;
    }
    into.targets.extend(part.targets);
    into.deps.extend(part.deps);
}

/// One index part being built: `{"targets":[…],"deps":{…}}`, the JSON shape of a [`TargetIndex`].
struct IndexPart {
    buf: String,
    in_deps: bool,
    items: usize,
}

impl IndexPart {
    fn new(in_deps: bool) -> Self {
        let mut p = Self { buf: String::from("{\"targets\":["), in_deps: false, items: 0 };
        if in_deps {
            p.start_deps();
        }
        p
    }

    fn start_deps(&mut self) {
        if !self.in_deps {
            self.buf.push_str("],\"deps\":{");
            self.in_deps = true;
        }
    }

    /// Appends an item; a comma is needed unless it is the first of its section (the buffer ends with `[` or `{`).
    fn push(&mut self, item: &str) {
        let last = self.buf.as_bytes().last().copied();
        if !matches!(last, Some(b'[') | Some(b'{')) {
            self.buf.push(',');
        }
        self.buf.push_str(item);
        self.items += 1;
    }

    fn finish(mut self) -> String {
        self.start_deps();
        self.buf.push_str("}}");
        self.buf
    }
}

/// Serialises `index` as parts of at most `max_bytes` each (a single entry larger than that gets a part of its own),
/// handing each part to `sink` as soon as it is complete, so at most one part is in memory. Always produces at least
/// one part. Returns the number of parts; stops at the first `sink` error.
pub fn index_parts(
    index: &TargetIndex,
    max_bytes: usize,
    mut sink: impl FnMut(u32, String) -> Result<(), IoError>,
) -> Result<u32, IoError> {
    const CLOSING: usize = 16;
    let mut n = 0u32;
    let mut part = IndexPart::new(false);
    let mut emit = |part: IndexPart, n: &mut u32| -> Result<(), IoError> {
        sink(*n, part.finish())?;
        *n = n.saturating_add(1);
        Ok(())
    };
    for t in &index.targets {
        let item = serde_json::to_string(t).map_err(|e| IoError::Failed(e.to_string()))?;
        if part.items > 0 && part.buf.len() + item.len() + CLOSING > max_bytes {
            emit(std::mem::replace(&mut part, IndexPart::new(false)), &mut n)?;
        }
        part.push(&item);
    }
    part.start_deps();
    for (k, v) in &index.deps {
        let key = serde_json::to_string(k).map_err(|e| IoError::Failed(e.to_string()))?;
        let val = serde_json::to_string(v).map_err(|e| IoError::Failed(e.to_string()))?;
        let item = format!("{key}:{val}");
        if part.items > 0 && part.buf.len() + item.len() + CLOSING > max_bytes {
            emit(std::mem::replace(&mut part, IndexPart::new(true)), &mut n)?;
        }
        part.push(&item);
    }
    emit(part, &mut n)?;
    Ok(n)
}

/// Writes `index` as the parts of file set `slot` ([`names::index_part`]); returns the part count.
pub fn write_index_parts(io: &mut dyn HostIo, h: &str, slot: u32, index: &TargetIndex) -> Result<u32, IoError> {
    index_parts(index, MAX_DATA_FILE_BYTES, |n, text| io.write_data(&names::index_part(h, slot, n), &text))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CommitStage {
    Shards,
    Index,
    RunConfigs,
}

/// Enforces the write order at sync end (§3.5): snapshot shards (one per tick) → index parts → runconfigs → meta. The
/// meta is written last and is the commit point. Shards and index parts go to the file set ([`Meta::slot`]) the
/// committed meta does not use ([`SnapshotCommit::for_meta`]), so until the meta is written the previous commit's
/// files are untouched: an abort, crash or write error before it leaves a consistent previous snapshot.
///
/// Out-of-order calls fail with `IoError::Invalid` and write nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotCommit {
    h: String,
    slot: u32,
    stage: CommitStage,
    shards: u32,
    index_parts: Option<u32>,
}

impl SnapshotCommit {
    /// Starts a commit into file set 0 for the root with hash `h` ([`root_hash`]); for a project that may have a
    /// committed snapshot use [`SnapshotCommit::for_meta`].
    pub fn new(h: &str) -> Self {
        Self::in_slot(h, 0)
    }

    /// Starts a commit into file set `slot` (0 or 1).
    pub fn in_slot(h: &str, slot: u32) -> Self {
        Self { h: h.to_string(), slot: slot.min(1), stage: CommitStage::Shards, shards: 0, index_parts: None }
    }

    /// Starts a commit into the file set the committed snapshot of `meta` does not use ([`Meta::next_slot`]).
    pub fn for_meta(meta: &Meta) -> Self {
        Self::in_slot(&root_hash(&meta.root), meta.next_slot())
    }

    /// The file set this commit writes.
    pub fn slot(&self) -> u32 {
        self.slot
    }

    /// Number of shards written so far.
    pub fn shards(&self) -> u32 {
        self.shards
    }

    /// Writes the next shard (`snap-<h>-<n>.json` / `snap-<h>-b<n>.json`) and returns its number.
    pub fn write_shard(&mut self, io: &mut dyn HostIo, text: &str) -> Result<u32, IoError> {
        if self.stage != CommitStage::Shards {
            return Err(IoError::Invalid("commit order: shards must be written before the index".into()));
        }
        let n = self.shards;
        io.write_data(&names::snap_in(&self.h, self.slot, n), text)?;
        self.shards = n.saturating_add(1);
        Ok(n)
    }

    /// Writes the index parts ([`write_index_parts`], each ≤ [`MAX_DATA_FILE_BYTES`]).
    pub fn write_index(&mut self, io: &mut dyn HostIo, index: &TargetIndex) -> Result<(), IoError> {
        if self.stage > CommitStage::Index {
            return Err(IoError::Invalid("commit order: index must be written before the run configurations".into()));
        }
        self.stage = CommitStage::Index;
        let parts = write_index_parts(io, &self.h, self.slot, index)?;
        self.index_parts = Some(parts);
        Ok(())
    }

    /// Writes `runconfigs-<h>.json` (requires the index to be written first).
    pub fn write_runconfigs(&mut self, io: &mut dyn HostIo, json: &str) -> Result<(), IoError> {
        if self.index_parts.is_none() {
            return Err(IoError::Invalid("commit order: index must be written before the run configurations".into()));
        }
        io.write_data(&names::runconfigs(&self.h), json)?;
        self.stage = CommitStage::RunConfigs;
        Ok(())
    }

    /// The commit point: stores `meta` with the file set, shard and index-part counts and snapshot version of this
    /// commit, the sync time and outcome, and clears `job_in_progress`. Requires the index to be written.
    pub fn commit(self, io: &mut dyn HostIo, meta: &mut Meta, now_ms: u64, outcome: Outcome) -> Result<(), IoError> {
        let Some(parts) = self.index_parts else {
            return Err(IoError::Invalid("commit order: meta is written last, after shards and index".into()));
        };
        // `meta` changes only when the record is stored: a failed save must not make the in-memory record point at
        // the new file set while storage still points at the old one (the next commit would overwrite it).
        let mut next = meta.clone();
        next.snapshot_shards = self.shards;
        next.snapshot_version = SNAPSHOT_VERSION;
        next.slot = self.slot;
        next.index_parts = parts;
        next.last_sync_ms = Some(now_ms);
        next.outcome = Some(outcome);
        next.job_in_progress = None;
        next.save(io)?;
        *meta = next;
        Ok(())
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

    fn big_index(n: usize) -> TargetIndex {
        let mut idx = TargetIndex::default();
        for i in 0..n {
            let label = format!("//pkg{}/sub:target_{i}", i % 500);
            let mut t = gd_index::TargetSummary::new(&label, "java_library", gd_index::IndexSource::Aspect);
            t.srcs =
                (0..4).map(|k| format!("pkg{}/sub/src/main/java/com/example/Source_{i}_{k}.java", i % 500)).collect();
            t.build_file = Some(format!("pkg{}/sub/BUILD.bazel", i % 500));
            idx.deps.insert(
                label,
                (1..4).map(|d| format!("//pkg{}/sub:target_{}", i % 500, i.saturating_sub(d))).collect(),
            );
            idx.targets.push(t);
        }
        idx
    }

    fn read_parts(io: &mut FakeIo, names: &[String]) -> TargetIndex {
        let mut idx = TargetIndex::default();
        for name in names {
            let text = io.read_data(name).unwrap().unwrap();
            append_index_part(&mut idx, index_from_json(&text).unwrap());
        }
        idx
    }

    #[test]
    fn index_parts_split_and_round_trip() {
        let idx = big_index(300);
        let mut parts = Vec::new();
        let n = index_parts(&idx, 4096, |i, t| {
            assert_eq!(i as usize, parts.len());
            parts.push(t);
            Ok(())
        })
        .unwrap();
        assert_eq!(n as usize, parts.len());
        assert!(n > 10, "{n} parts");
        assert!(parts.iter().all(|p| p.len() <= 4096), "every part within the limit");
        let mut back = TargetIndex::default();
        for p in &parts {
            append_index_part(&mut back, index_from_json(p).unwrap());
        }
        assert_eq!(back, idx);
        // An empty index is one valid part.
        let mut one = Vec::new();
        assert_eq!(
            index_parts(&TargetIndex::default(), 4096, |_, t| {
                one.push(t);
                Ok(())
            })
            .unwrap(),
            1
        );
        assert_eq!(index_from_json(&one[0]).unwrap(), TargetIndex::default());
        // An entry larger than the limit gets a part of its own.
        let mut parts = Vec::new();
        assert_eq!(
            index_parts(&big_index(3), 10, |_, t| {
                parts.push(t);
                Ok(())
            })
            .unwrap(),
            6
        );
    }

    /// Review finding (engine-host): a 50 000-target index is ≈ 33 MiB of JSON, over the host's 16 MiB write limit, so
    /// the single-file write failed at every commit. The index is now written in parts ≤ 8 MiB.
    #[test]
    fn index_over_the_host_limit_is_committed_in_parts() {
        let idx = big_index(40_000);
        let mut io = FakeIo::new();
        // The old single file is refused by the host (and by FakeIo).
        let whole = index_to_json(&idx);
        assert!(whole.len() > HOST_DATA_LIMIT, "{} bytes", whole.len());
        assert!(matches!(io.write_data(&names::index("h"), &whole), Err(IoError::Invalid(_))));
        drop(whole);

        let h = root_hash("/w");
        let mut meta = Meta::new("/w");
        let mut c = SnapshotCommit::for_meta(&meta);
        c.write_shard(&mut io, "s0").unwrap();
        c.write_index(&mut io, &idx).unwrap();
        c.write_runconfigs(&mut io, "[]").unwrap();
        c.commit(&mut io, &mut meta, 1, Outcome::Complete).unwrap();
        assert!(meta.index_parts >= 3, "{} parts", meta.index_parts);
        let names = meta.index_names();
        assert_eq!(names[0], names::index(&h), "part 0 of file set 0 keeps the original name");
        for n in &names {
            assert!(io.data_file(n).unwrap().len() <= MAX_DATA_FILE_BYTES, "{n}");
        }
        assert_eq!(read_parts(&mut io, &names), idx);

        // The engine preload reads every part back.
        let mut e = crate::Engine::new();
        assert!(e.preload(&mut io, "/w", u32::MAX));
        let p = e.project("/w").unwrap();
        assert_eq!(p.index.targets.len(), 40_000);
        assert!(p.index.get("//pkg7/sub:target_39507").is_some());
        assert!(matches!(p.status, crate::SyncStatus::Synced { partial: false, .. }));
    }

    #[test]
    fn records_without_slot_fields_use_the_original_names() {
        let h = root_hash("/w");
        let m = Meta::parse(
            "/w",
            &format!(r#"{{"root":"/w","last_sync_ms":1,"snapshot_version":{SNAPSHOT_VERSION},"snapshot_shards":2}}"#),
        )
        .unwrap();
        assert_eq!((m.slot, m.index_parts), (0, 0));
        assert_eq!(m.snap_name(1), names::snap(&h, 1));
        assert_eq!(m.index_names(), vec![names::index(&h)]);
        assert_eq!(m.next_slot(), 1);
        assert_eq!(Meta::new("/w").next_slot(), 0, "no committed snapshot: file set 0");
        assert_eq!(names::snap_in(&h, 1, 3), format!("snap-{h}-b3.json"));
        assert_eq!(names::index_part(&h, 0, 2), format!("index-{h}-2.json"));
        assert_eq!(names::index_part(&h, 1, 0), format!("index-{h}-b0.json"));
    }

    /// Review finding (engine-host): the commit overwrote the committed shards and index in place, so an abort in S9
    /// left the old meta describing a mix of files. A commit now writes the other file set; the meta switches sets.
    #[test]
    fn an_unfinished_commit_leaves_the_previous_one_intact() {
        let mut io = FakeIo::new();
        let mut meta = Meta::new("/w");
        let old_index = big_index(5);
        let mut c = SnapshotCommit::for_meta(&meta);
        assert_eq!(c.slot(), 0);
        c.write_shard(&mut io, "old-0").unwrap();
        c.write_shard(&mut io, "old-1").unwrap();
        c.write_index(&mut io, &old_index).unwrap();
        c.commit(&mut io, &mut meta, 10, Outcome::Complete).unwrap();
        let committed = Meta::load(&mut io, "/w").unwrap();

        // The next sync writes shards and index, then stops (cancel, error, crash) before the meta.
        let mut c = SnapshotCommit::for_meta(&meta);
        assert_eq!(c.slot(), 1);
        c.write_shard(&mut io, "new-0").unwrap();
        c.write_index(&mut io, &big_index(2)).unwrap();
        drop(c);
        let stored = Meta::load(&mut io, "/w").unwrap();
        assert_eq!(stored, committed);
        assert!(stored.shards_present(&mut io));
        assert_eq!(io.data_file(&stored.snap_name(0)), Some("old-0"));
        assert_eq!(io.data_file(&stored.snap_name(1)), Some("old-1"));
        assert_eq!(read_parts(&mut io, &stored.index_names()), old_index);

        // A finished commit switches to the new set; the one after it reuses the first.
        let mut c = SnapshotCommit::for_meta(&meta);
        c.write_shard(&mut io, "new-0").unwrap();
        c.write_index(&mut io, &big_index(2)).unwrap();
        c.commit(&mut io, &mut meta, 20, Outcome::Complete).unwrap();
        assert_eq!((meta.slot, meta.snapshot_shards), (1, 1));
        assert_eq!(Meta::load(&mut io, "/w").unwrap(), meta);
        assert_eq!(io.data_file(&meta.snap_name(0)), Some("new-0"));
        assert_eq!(SnapshotCommit::for_meta(&meta).slot(), 0);
    }

    #[test]
    fn a_failed_meta_save_does_not_switch_the_in_memory_record() {
        let mut io = FakeIo::new();
        let mut meta = Meta::new("/w");
        let mut c = SnapshotCommit::for_meta(&meta);
        c.write_shard(&mut io, "a").unwrap();
        c.write_index(&mut io, &TargetIndex::default()).unwrap();
        c.commit(&mut io, &mut meta, 1, Outcome::Complete).unwrap();
        let before = meta.clone();
        io.fail_storage_writes(true);
        let mut c = SnapshotCommit::for_meta(&meta);
        c.write_shard(&mut io, "b").unwrap();
        c.write_index(&mut io, &TargetIndex::default()).unwrap();
        assert!(c.commit(&mut io, &mut meta, 2, Outcome::Complete).is_err());
        assert_eq!(meta, before);
    }

    #[test]
    fn data_path_joins() {
        assert_eq!(data_path("/d", "x.json"), "/d/x.json");
        assert_eq!(data_path("/d/", "x.json"), "/d/x.json");
    }
}
