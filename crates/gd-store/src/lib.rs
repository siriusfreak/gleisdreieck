//! On-disk target index of the daemon (docs/DESIGN-v3-daemon.md §5.6): immutable sorted segments (`base-<g>/`), a
//! per-package overlay (`overlay.log`) and compaction; resident block indexes, `read_at` + block cache; no database,
//! no `mmap`, no `unsafe`.
//!
//! The API is the `iface-v3` §5.6.7 (WP19 skeleton, WP21 implementation). Modules: `codec` (record encoding),
//! `cache` (block cache), `extsort` (external sort), `build` (base writer: merge, edge join, CSR), `base` (base
//! reader), `overlay` (in-memory overlay, copy-on-write maps), `aspect` (aspect records), `snapshot` (read view and id
//! spaces), `search`, `graph` (executables, closures, scope, `LoadGraph`), `tree` (dir state, resolve, completion,
//! targets tree), `store` (writer side: commits, overlay log, compaction), `manifest`, `fsutil` (atomic writes,
//! failpoints). Everything here is native only. Measurements: `docs/reports/wp21-store.md`.

mod aspect;
mod base;
mod build;
mod cache;
mod codec;
mod extsort;
mod fsutil;
mod graph;
mod manifest;
mod overlay;
mod record;
mod search;
mod snapshot;
mod store;
mod tree;

#[cfg(test)]
mod tests;

pub use graph::ScopeBits;
pub use record::build_file_of_location;
pub use search::{WorkerHook, set_worker_hook};
pub use snapshot::Snapshot;
pub use tree::normalize_path;

#[cfg(target_family = "wasm")]
compile_error!("native only");

use gd_index::{EdgeKind, TargetFlags};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub use gd_index::CompleteMode;

/// On-disk format written by this build (v3.0's 2-bit edge layout is never written; §5.6.1).
pub const FORMAT: u32 = 2;

/// Store configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreConfig {
    /// `<state>/index/`.
    pub dir: PathBuf,
    /// Block cache (default 64 MiB ≤ 1 M targets, 192 MiB above).
    pub block_cache_bytes: usize,
    /// External-sort run buffer (64 MiB, 128 MiB above 1 M targets).
    pub run_buffer_bytes: usize,
    /// Compaction thresholds.
    pub compaction: CompactionPolicy,
}

impl StoreConfig {
    /// Defaults for `dir` at ≤ 1 M targets: 64 MiB block cache, 64 MiB run buffer, default compaction policy.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        StoreConfig {
            dir: dir.into(),
            block_cache_bytes: 64 << 20,
            run_buffer_bytes: 64 << 20,
            compaction: CompactionPolicy::default(),
        }
    }
}

/// Compaction thresholds (§5.6.4), counted in changed targets.
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionPolicy {
    /// Overlay > this fraction of base targets (0.10).
    pub overlay_fraction: f32,
    /// Hard cap of overlay memory (64 MiB ≤ 1 M, 128 MiB above).
    pub overlay_hard_bytes: u64,
    /// More than this many packages replaced (2000).
    pub packages: u32,
    /// At most one compaction per this many seconds unless the hard cap is exceeded (600).
    pub min_interval_s: u32,
    /// Packages with more targets are written as `Patch` deltas (5000, S-6).
    pub patch_threshold_targets: u32,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        CompactionPolicy {
            overlay_fraction: 0.10,
            overlay_hard_bytes: 64 << 20,
            packages: 2000,
            min_interval_s: 600,
            patch_threshold_targets: 5000,
        }
    }
}

/// Store errors.
#[derive(Debug, Clone, PartialEq)]
pub enum StoreError {
    /// I/O failure.
    Io(String),
    /// A checksum or structure check failed.
    Corrupt(String),
    /// The index was written by another format.
    Format {
        /// Found on disk.
        found: u32,
        /// Expected ([`FORMAT`]).
        expected: u32,
    },
    /// The [`CancelToken`] was cancelled.
    Cancelled,
    /// The [`CancelToken`]'s deadline passed.
    Deadline,
}

/// T1 index generation.
pub type Generation = u64;

/// A target id within one [`Snapshot`] (base ids, then overlay ids, then external ids).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TargetId(pub u32);

/// A package id within one [`Snapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PkgId(pub u32);

/// All targets of one package from one query.
#[derive(Debug, Clone, PartialEq)]
pub struct PackageRecord {
    /// Canonical repository (`""` = main).
    pub repo: String,
    /// Package path.
    pub pkg: String,
    /// Workspace-relative BUILD file.
    pub build_file: String,
    /// fnv1a64 of the BUILD file content.
    pub build_hash: u64,
    /// State.
    pub state: PkgState,
    /// Loaded `.bzl` labels.
    pub loads: Vec<String>,
    /// Targets.
    pub targets: Vec<TargetRecord>,
}

/// Package state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PkgState {
    /// Queried successfully.
    Ok,
    /// Last query failed; previous data kept.
    Failed,
    /// T0 only.
    Hint,
    /// Queued for re-query.
    Stale,
}

/// One target of a query.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetRecord {
    /// Target name.
    pub name: String,
    /// Rule class.
    pub kind: String,
    /// Flags.
    pub flags: TargetFlags,
    /// 1-based line in the BUILD file (0 = unknown).
    pub line: u32,
    /// `tags`.
    pub tags: Vec<String>,
    /// Workspace-relative sources.
    pub srcs: Vec<String>,
    /// Dependencies (label, kind).
    pub deps: Vec<(String, EdgeKind)>,
    /// `main_class`.
    pub main_class: Option<String>,
    /// `test_class`.
    pub test_class: Option<String>,
    /// `main` (py).
    pub main: Option<String>,
    /// `importpath` (go).
    pub importpath: Option<String>,
    /// Generator (name, function).
    pub generator: Option<(String, String)>,
}

/// T0 data merged into a base (hint packages without T1 records, the load graph).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct T0Data {
    /// Packages found by the walk: (package, workspace-relative BUILD file, BUILD content hash).
    pub packages: Vec<(String, String, u64)>,
    /// Load edges: loader (`p:<pkg>` or a `.bzl` label) → loaded `.bzl` labels.
    pub loads: Vec<(String, Vec<String>)>,
    /// Walk time (ms).
    pub walk_ms: u64,
}

/// MANIFEST fields a caller may change ([`Store::set_meta`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ManifestMeta {
    /// Bazel release at index time.
    pub bazel_release: Option<String>,
    /// Hash of the indexed attribute list.
    pub attrs_hash: u64,
    /// Hash of the query flags.
    pub query_flags_hash: u64,
    /// Git HEAD at index time.
    pub commit: Option<String>,
    /// `git rev-parse --git-common-dir`.
    pub git_common_dir: Option<String>,
    /// A full T1 completed.
    pub t1_complete: bool,
    /// T0 walk time (ms).
    pub t0_walk_ms: u64,
}

/// Inputs of a full base build.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BaseMeta {
    /// Repository (`""` = main).
    pub repo: String,
    /// Bazel release.
    pub bazel_release: Option<String>,
    /// Hash of the indexed attribute list.
    pub attrs_hash: u64,
    /// Git HEAD.
    pub commit: Option<String>,
    /// T0 data to merge.
    pub t0: Option<T0Data>,
}

/// Resume point of an interrupted base build (persisted in `jobs/t1.json`, S-5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BuildResume {
    /// `build-<g>` generation (`gen` is reserved in edition 2024).
    pub generation: Generation,
    /// Completed (shard, attempt) pairs.
    pub done: Vec<(u32, u32)>,
}

/// Writer side of the store: owned by the store-writer thread.
#[derive(Debug)]
pub struct Store {
    inner: store::Inner,
}

impl Store {
    /// Opens (or creates) the index: last committed MANIFEST, overlay replay, `tmp-*` and everything no MANIFEST
    /// names dropped (interrupted `build-<g>` directories newer than the committed base are kept for resuming).
    pub fn open(cfg: StoreConfig) -> Result<Store, StoreError> {
        Ok(Store { inner: store::Inner::open(cfg)? })
    }

    /// The current read view.
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.inner.snapshot()
    }

    /// Starts a full base build; resumes the `build-<g>` directory named in `resume` if present (S-5). A fresh build
    /// (`resume = None`) deletes older `build-*` directories of the same repository.
    pub fn begin_base(&self, meta: BaseMeta, resume: Option<BuildResume>) -> Result<BaseBuilder, StoreError> {
        self.inner.begin_base(meta, resume)
    }

    /// Commits a finished base (with the overlay rewrite of §5.6.4 in the same MANIFEST commit): overlay entries of
    /// that repository survive only when their `query_seq` is newer than their package's in the new base.
    pub fn commit_base(&mut self, b: BaseBuilder) -> Result<Generation, StoreError> {
        self.inner.commit_base(b)
    }

    /// Appends package deltas to the overlay (one checksummed, fsynced record) and publishes a new generation. A
    /// `Replace` of a package with more than `patch_threshold_targets` targets is stored as a diff (S-6).
    pub fn apply(&mut self, deltas: Vec<DeltaEntry>) -> Result<Generation, StoreError> {
        self.inner.apply(deltas)
    }

    /// Stores aspect summaries; bumps the aspect generation only (the T1 generation is unchanged, S-9).
    pub fn put_aspect(&mut self, batch: Vec<gd_sync::reduce::InfoSummary>) -> Result<u64, StoreError> {
        self.inner.put_aspect(batch)
    }

    /// Marks every package `STALE` (one MANIFEST flag; `Full`, §5.5.3). Packages applied later, and the next
    /// committed main base, are fresh.
    pub fn mark_all_stale(&mut self) -> Result<Generation, StoreError> {
        self.inner.mark_all_stale()
    }

    /// Whether the compaction thresholds are exceeded (false while a `BaseBuilder` is open).
    pub fn needs_compaction(&self) -> bool {
        self.inner.needs_compaction()
    }

    /// Merges base + overlay into a new base (a no-op while a `BaseBuilder` is open, S-5).
    pub fn compact(&mut self, cancel: &CancelToken) -> Result<Generation, StoreError> {
        self.inner.compact(cancel)
    }

    /// Changes MANIFEST metadata (committed atomically).
    pub fn set_meta(&mut self, f: impl FnOnce(&mut ManifestMeta)) -> Result<(), StoreError> {
        self.inner.set_meta(f)
    }

    /// The MANIFEST metadata.
    pub fn meta(&self) -> ManifestMeta {
        self.inner.meta()
    }

    /// Approximate overlay memory (compaction hard cap, S-6).
    pub fn overlay_bytes(&self) -> u64 {
        self.inner.overlay_bytes()
    }

    /// Whether the writer refuses mutations: a MANIFEST commit failed after its rename (or the overlay log could not
    /// be cut back after a failed append), so the disk is ahead of this writer. Every mutating call then returns
    /// `StoreError::Io`; reads keep the last published snapshot. Recovery: drop the store and [`Store::open`] again.
    pub fn is_poisoned(&self) -> bool {
        self.inner.is_poisoned()
    }
}

/// External-sort builder of a new base.
#[derive(Debug)]
pub struct BaseBuilder {
    pub(crate) b: build::Builder,
}

impl BaseBuilder {
    /// Adds one package (any order; spills sorted runs). Records count only once their `(shard, attempt)` is
    /// marked done; of several valid records of a package the highest `query_seq` wins.
    pub fn add_package(
        &mut self,
        p: PackageRecord,
        shard: u32,
        attempt: u32,
        query_seq: u64,
    ) -> Result<(), StoreError> {
        self.b.add(&p, shard, attempt, query_seq)
    }

    /// Marks a shard attempt complete (spills its records durably first; records without `shard_done` are dropped
    /// at merge). The returned resume point is what `jobs/t1.json` persists.
    pub fn shard_done(&mut self, shard: u32, attempt: u32) -> Result<BuildResume, StoreError> {
        self.b.shard_done(shard, attempt)
    }

    /// (targets added, bytes spilled).
    pub fn progress(&self) -> (u64, u64) {
        self.b.progress()
    }

    /// The current resume point.
    pub fn resume_point(&self) -> BuildResume {
        self.b.resume()
    }
}

/// One package delta.
#[derive(Debug, Clone, PartialEq)]
pub enum PackageDelta {
    /// Replace the package.
    Replace(PackageRecord),
    /// Upsert/remove targets of a large package (S-6).
    Patch {
        /// Repository.
        repo: String,
        /// Package.
        pkg: String,
        /// Changed or new targets.
        upserts: Vec<TargetRecord>,
        /// Removed target names.
        removes: Vec<String>,
    },
    /// Drop the package.
    Delete {
        /// Repository.
        repo: String,
        /// Package.
        pkg: String,
    },
}

/// A delta with the `query_seq` of the query that produced it (commit rule, S-5).
#[derive(Debug, Clone, PartialEq)]
pub struct DeltaEntry {
    /// Daemon-wide counter assigned when the package's query started.
    pub query_seq: u64,
    /// The delta.
    pub delta: PackageDelta,
}

/// Cooperative cancellation: a flag plus an optional deadline; scans check it every 4096 items (§4.7).
#[derive(Debug, Default)]
pub struct CancelToken {
    flag: AtomicBool,
    deadline: Option<Instant>,
}

impl CancelToken {
    /// A token without deadline.
    pub fn new() -> Self {
        CancelToken { flag: AtomicBool::new(false), deadline: None }
    }

    /// A token that expires at `deadline`.
    pub fn with_deadline(deadline: Instant) -> Self {
        CancelToken { flag: AtomicBool::new(false), deadline: Some(deadline) }
    }

    /// Cancels the work.
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    /// `Err(Cancelled)` after [`CancelToken::cancel`], `Err(Deadline)` past the deadline, else `Ok`.
    pub fn check(&self) -> Result<(), StoreError> {
        if self.flag.load(Ordering::Relaxed) {
            return Err(StoreError::Cancelled);
        }
        match self.deadline {
            Some(d) if Instant::now() >= d => Err(StoreError::Deadline),
            _ => Ok(()),
        }
    }
}

/// Plain index counts (the daemon maps them to `gd_proto::IndexStats`; gd-store does not depend on gd-proto).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IndexCounts {
    /// Targets.
    pub targets: u64,
    /// Packages.
    pub packages: u64,
    /// Source files.
    pub files: u64,
    /// T0-only packages.
    pub hint_packages: u64,
    /// Stale packages.
    pub stale_packages: u64,
    /// Failed packages.
    pub failed_packages: u64,
    /// Targets with aspect data.
    pub analysed_targets: u64,
    /// Indexed external repositories.
    pub external_repos: u32,
}

/// Edge direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Dependencies.
    Deps,
    /// Reverse dependencies.
    Rdeps,
}

/// Every failpoint name of the store (§5.6.5).
#[cfg(any(test, feature = "failpoints"))]
pub(crate) const FAILPOINT_NAMES: [&str; 19] = [
    "manifest.tmp",
    "manifest.rename",
    "build.json.tmp",
    "build.json.rename",
    "build.run.tmp",
    "build.shard_done",
    "base.json.tmp",
    "base.json.rename",
    "commit.segments",
    "commit.rename",
    "commit.overlay",
    "overlay.append",
    "overlay.synced",
    "aspect.append",
    "aspect.compact",
    "aspect.idx.tmp",
    "aspect.idx.rename",
    "compact.segments",
    "compact.rename",
];

/// Fault injection for crash tests (§5.6.5): arming a failpoint makes the store fail at that step with
/// `StoreError::Io("failpoint <name>")`, leaving the disk exactly as a crash there would. Arming is per thread.
#[cfg(feature = "failpoints")]
pub mod testing {
    /// A named step at which the store simulates a crash.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct FailPoint(pub &'static str);

    /// Every failpoint of the store.
    pub fn all() -> Vec<FailPoint> {
        crate::FAILPOINT_NAMES.iter().map(|n| FailPoint(n)).collect()
    }

    /// Fires `fp` at its `nth` hit (0 = the next one); `FailPoint("*")` fires at the `nth` failpoint of any name.
    pub fn arm(fp: FailPoint, nth: u64) {
        crate::fsutil::fp::arm(fp.0, nth);
    }

    /// Disarms.
    pub fn disarm() {
        crate::fsutil::fp::disarm();
    }

    /// The failpoints hit on this thread since the last call.
    pub fn take_seen() -> Vec<String> {
        crate::fsutil::fp::take_seen()
    }
}
