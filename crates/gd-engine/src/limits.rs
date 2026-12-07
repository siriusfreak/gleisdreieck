//! Host limits and in-IDE guards (docs/DESIGN-v3-daemon.md §7.1, §10.2; WP24a-1).
//!
//! Every constant the engine used to hard-code because of the OpenIDEA plugin host (one 5 s call budget, 8 process
//! handles, 16 MiB reads, 128 MiB lossless streams, 256 MiB linear memory) lives in [`Limits`]. The plugin and
//! `tools/gd-cli` use [`Limits::host`] (= `Engine::new()`, behaviour of v2.1 unchanged); the daemon runs gd-engine with
//! [`Limits::native`] via `Engine::with_limits`.
//!
//! The **guards** of §7.1 make the in-IDE engine fail loudly and early instead of silently at 35–55 k targets: a sync
//! that hits one ends with [`TooLarge`] (status "Bazel: repository too large for in-IDE mode", the previous index is
//! kept, the marker is persisted in the root's meta so that no automatic sync hits the wall again at every open).

use gd_index::TargetIndex;
use std::fmt;

/// Host-derived limits of one [`crate::Engine`] (see the module docs). Plain data: build variants with struct update
/// syntax, e.g. `Limits { max_index_targets: 1_000, ..Limits::host() }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// CPU time per engine tick (§3.2: ≤ ≈ 200 ms of work per plugin call).
    pub slice_ms: u64,
    /// Engine-wide live process handles (≤ 4 roots × 1 process; the host allows 8, exited but unreleased included).
    pub max_live_handles: usize,
    /// BEP JSON files larger than this are not read (the host's `fs.read-file` limit, 16 MiB); the job is told
    /// `TooLarge` and the sync ends `Partial`.
    pub bep_max_bytes: u64,
    /// Upper bound of any lossless stream's `max_output_bytes` (host cap 128 MiB).
    pub max_lossless_bytes: u32,
    /// Lossless cap of the quick-sync query stream (§4.2.1).
    pub query_max_bytes: u32,
    /// Lossless cap of `mod` and other data commands.
    pub data_max_bytes: u32,
    /// Collected stdout of data commands (more is dropped and reported).
    pub max_stdout: usize,
    /// Aspect info files read per tick (S8).
    pub infos_per_tick: usize,
    /// Package-declaration reads per sync (S8b; more are skipped).
    pub package_reads_max: usize,
    /// From this many graph targets on, the query index is parked as JSON during S8b–S9 (wasm memory, D12).
    pub park_index_targets: usize,
    /// Guard: a quick-sync query returning more targets stops the sync with [`Guard::Targets`] (§7.1: 40 000).
    pub max_index_targets: usize,
    /// Guard: quick-sync query output beyond this many bytes stops the sync with [`Guard::QueryBytes`] (§7.1:
    /// 96 MiB, below the 128 MiB stream cap).
    pub max_query_bytes: u64,
    /// Guard: an index whose JSON is larger than this is not persisted; the sync ends with [`Guard::IndexJson`]
    /// (§7.1: 12 MiB, below the 16 MiB read cap).
    pub max_index_json_bytes: u64,
    /// A root whose plugin-side BUILD file glob returned at least this many files (the host's `find_files` cap,
    /// [`crate::FIND_CAP`]) is *large*: status tooltip, no automatic full sync (§7.1).
    pub large_build_files: u32,
}

/// Default park threshold (see [`Limits::park_index_targets`]).
pub(crate) const PARK_INDEX_TARGETS: usize = 20_000;

impl Limits {
    /// The OpenIDEA plugin host (v2.1 values plus the §7.1 guards). Used by the plugin and `tools/gd-cli`.
    pub const fn host() -> Self {
        Self {
            slice_ms: 200,
            max_live_handles: 4,
            bep_max_bytes: 16 << 20,
            max_lossless_bytes: 128 << 20,
            query_max_bytes: 128 << 20,
            data_max_bytes: 64 << 20,
            max_stdout: 64 << 20,
            infos_per_tick: 300,
            package_reads_max: 2_000,
            park_index_targets: PARK_INDEX_TARGETS,
            max_index_targets: 40_000,
            max_query_bytes: 96 << 20,
            max_index_json_bytes: 12 << 20,
            large_build_files: crate::FIND_CAP,
        }
    }

    /// A native process (the daemon's `DaemonHostIo`, §5.9): no host caps and no guards. The tick slice stays at
    /// 200 ms so one engine thread keeps answering; BEP files are read up to 1 GiB (whole-file reads are what the
    /// engine's build path does; daemon-native syncs use `BepTail` instead).
    pub const fn native() -> Self {
        Self {
            slice_ms: 200,
            max_live_handles: 16,
            bep_max_bytes: 1 << 30,
            max_lossless_bytes: u32::MAX,
            query_max_bytes: u32::MAX,
            data_max_bytes: u32::MAX,
            max_stdout: 1 << 30,
            infos_per_tick: 10_000,
            package_reads_max: usize::MAX,
            park_index_targets: usize::MAX,
            max_index_targets: usize::MAX,
            max_query_bytes: u64::MAX,
            max_index_json_bytes: u64::MAX,
            large_build_files: u32::MAX,
        }
    }

    /// The guard of the target count, if `targets` exceeds it.
    pub fn check_targets(&self, targets: usize) -> Option<TooLarge> {
        (targets > self.max_index_targets).then(|| TooLarge::new(Guard::Targets, self.max_index_targets, targets))
    }

    /// The guard of the query output size, if `bytes` exceeds it.
    pub fn check_query_bytes(&self, bytes: u64) -> Option<TooLarge> {
        (bytes > self.max_query_bytes).then(|| TooLarge::new(Guard::QueryBytes, self.max_query_bytes, bytes))
    }

    /// The guard of the persisted index size: serialises `index` into a counting sink that stops right after the
    /// limit (so the cost is bounded by the limit, not by the index). Free when the guard is off (`u64::MAX`).
    pub fn check_index_json(&self, index: &TargetIndex) -> Option<TooLarge> {
        if self.max_index_json_bytes == u64::MAX {
            return None;
        }
        let bytes = index_json_len(index, self.max_index_json_bytes);
        (bytes > self.max_index_json_bytes).then(|| TooLarge::new(Guard::IndexJson, self.max_index_json_bytes, bytes))
    }

    /// Whether a BUILD file count reported by the plugin makes the root *large*.
    pub fn is_large(&self, build_files: u32) -> bool {
        build_files >= self.large_build_files
    }
}

impl Default for Limits {
    /// [`Limits::host`].
    fn default() -> Self {
        Self::host()
    }
}

/// Length of `serde_json::to_string(index)` (the persisted index JSON; the index parts add a few bytes per part),
/// counted without building the string. Counting stops once it exceeds `stop_after`: the result is then a value
/// greater than `stop_after` (a lower bound of the true length).
pub(crate) fn index_json_len(index: &TargetIndex, stop_after: u64) -> u64 {
    struct Count {
        n: u64,
        stop_after: u64,
    }
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.n = self.n.saturating_add(u64::try_from(buf.len()).unwrap_or(u64::MAX));
            if self.n > self.stop_after {
                return Err(std::io::Error::other("limit"));
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count { n: 0, stop_after };
    let _ = serde_json::to_writer(&mut c, index);
    c.n
}

/// Which in-IDE guard stopped a sync (§7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Guard {
    /// [`Limits::max_index_targets`].
    Targets,
    /// [`Limits::max_query_bytes`].
    QueryBytes,
    /// [`Limits::max_index_json_bytes`].
    IndexJson,
    /// A guard written by a newer version (read from meta).
    #[serde(other)]
    Unknown,
}

/// Outcome `TooLarge` of a sync (§7.1): the in-IDE engine stopped at a guard. The previous index stays in use, the
/// sync commits nothing, `ProjectState::status` is `SyncStatus::Failed(reason)` and `ProjectState::too_large` (and the
/// root's meta) carry this record until a sync passes the guards. Serialised in the meta record (unknown fields and
/// guards of newer versions are tolerated).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TooLarge {
    /// The guard that stopped the sync.
    pub guard: Guard,
    /// Its limit (targets or bytes).
    pub limit: u64,
    /// The value seen when it tripped (a lower bound: reading stops right after the limit).
    pub seen: u64,
}

impl TooLarge {
    /// Status-item text of a root whose last sync ended `TooLarge` (§7.1).
    pub const STATUS: &'static str = "Bazel: repository too large for in-IDE mode";
    /// The one row of the targets view for such a root (§7.1).
    pub const ROW: &'static str = "Large repository — install gleisdreieck-daemon or narrow the project view";
    /// Notification title (§7.4 wording; the plugin may show its daemon-aware variant instead).
    pub const TITLE: &'static str = "Large Bazel repository";

    /// A record for `guard` with `limit` and the value `seen`.
    pub fn new(guard: Guard, limit: impl TryInto<u64>, seen: impl TryInto<u64>) -> Self {
        Self { guard, limit: limit.try_into().unwrap_or(u64::MAX), seen: seen.try_into().unwrap_or(u64::MAX) }
    }

    /// One sentence for tooltips and `SyncStatus::Failed`.
    pub fn reason(&self) -> String {
        let n = |v: u64| crate::engine::group_thousands(v);
        let mib = |v: u64| format!("{} MiB", v.div_ceil(1 << 20));
        match self.guard {
            Guard::Targets => {
                format!("The project view selects more than {} targets, the limit of the in-IDE engine.", n(self.limit))
            }
            Guard::QueryBytes => format!(
                "The target query produced more than {} of output, the limit of the in-IDE engine.",
                mib(self.limit)
            ),
            Guard::IndexJson => format!(
                "The target index would take more than {} on disk, the limit of the in-IDE engine.",
                mib(self.limit)
            ),
            Guard::Unknown => "The repository exceeds a limit of the in-IDE engine.".to_string(),
        }
    }

    /// Notification body: the reason, what was kept and the two ways out.
    pub fn body(&self) -> String {
        format!(
            "{} The previous targets are kept and editing keeps working. Install gleisdreieck-daemon on the machine \
             where the project is located to index all targets, or narrow the project view (directories, targets).",
            self.reason()
        )
    }
}

impl fmt::Display for TooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason())
    }
}

#[cfg(test)]
mod tests;
