//! Wire value types (docs/DESIGN-v3-daemon.md §4.3, §4.9, §4.10). Owned by gd-proto (D27): the gd-index / gd-engine
//! / gd-runtest / gd-bep types have wire copies here (`…Wire` where the internal name would clash), converted in
//! [`crate::convert`]. Flags are plain `u16` ([`gd_index::TargetFlags`] bits), node keys plain strings, edge masks
//! plain `u8`. WP19 shape (`iface-v3`); fields stay editable under the 0.x rule (§4.11).

use crate::ProtoVersion;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Engine-wide job id.
pub type JobId = u64;

// ------------------------------------------------------------------------------------------------ handshake (§4.3)

/// `hello` (bootstrap subset: fields may only be added).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct Hello {
    /// Client protocol version.
    pub proto: ProtoVersion,
    /// Who connects.
    pub client: ClientInfo,
    /// Re-attach a detached session (§3.7).
    pub resume: Option<Resume>,
    /// `daemonIdleExitMinutes` (the daemon uses the maximum over sessions).
    pub idle_exit_min: u32,
    /// Push events as frames (CLI/tests); `false` for the plugin.
    pub push: bool,
}

/// Client identity.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct ClientInfo {
    /// Kind.
    pub kind: ClientKind,
    /// Client version (plugin version).
    pub version: String,
    /// Build id (0.x: must match the daemon's).
    pub build_id: String,
    /// Host plugin API (`1.21`).
    pub api: String,
    /// Instance id (random per plugin instance).
    pub instance: String,
}

/// Client kinds.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    /// The WASM plugin (`events.poll` must use `wait_ms = 0`).
    Plugin,
    /// `gleisdreieck-daemon status|stop|index`.
    Cli,
    /// Tests and benchmarks.
    Test,
    /// A newer kind.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Resume a session: `token` = the 128-bit random `resume_token` of [`HelloReply`] (E-36).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct Resume {
    /// Session id.
    pub session: u64,
    /// Resume token (hex).
    pub token: String,
    /// Last event seq the client saw.
    pub after: u64,
}

/// `hello` reply.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct HelloReply {
    /// Daemon protocol version.
    pub proto: ProtoVersion,
    /// Daemon facts.
    pub daemon: DaemonInfo,
    /// Session id.
    pub session: u64,
    /// Resume token for [`Resume::token`].
    pub resume_token: String,
    /// The session was re-attached.
    pub resumed: bool,
    /// Current index generation.
    #[serde(rename = "gen")]
    pub generation: u64,
    /// Latest event seq of the session.
    pub ev: u64,
    /// Flow-control limits.
    pub limits: WireLimits,
}

/// Daemon facts reported in `hello`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct DaemonInfo {
    /// Semver of `gleisdreieckd`.
    pub version: String,
    /// Build id.
    pub build_id: String,
    /// Daemon pid.
    pub pid: u32,
    /// Start time (ms since the epoch).
    pub started_ms: u64,
    /// Canonical workspace root (collision check: the plugin's root must lie inside).
    pub workspace: String,
    /// State directory.
    pub state_dir: String,
    /// Where run BEP files go (`<runs_dir>/<config id hex>.json`, §6.6).
    pub runs_dir: String,
    /// Host id (`/etc/machine-id`, `IOPlatformUUID`).
    pub host_id: String,
    /// Index format.
    pub index_format: u32,
    /// Feature names (minor additions).
    pub features: Vec<String>,
    /// The engine binary changed on disk; re-exec at idle (§3.6).
    pub upgrade_pending: bool,
    /// `PATH` the daemon runs Bazel with.
    pub env_path: String,
    /// Hash of the daemon's Bazel-relevant environment.
    pub env_hash: u64,
}

/// Flow-control limits (§4.6). [`Default`] (also for fields a peer omits) is the protocol's values
/// ([`WireLimits::PROTOCOL`]), never 0.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct WireLimits {
    /// Maximum frame bytes.
    pub max_frame: u32,
    /// Requests in progress per session.
    pub max_inflight: u32,
    /// Paths per `files.changed` request.
    pub max_files_changed: u32,
    /// Unacknowledged bytes the client may have on the wire (4 KiB).
    pub max_unacked: u32,
}

impl WireLimits {
    /// The §4.6 limits the daemon announces.
    pub const PROTOCOL: WireLimits = WireLimits {
        max_frame: crate::frame::MAX_FRAME as u32,
        max_inflight: 16,
        max_files_changed: 2000,
        max_unacked: crate::frame::MAX_UNACKED,
    };

    /// The credit a client should use: 0 (not announced) → [`crate::frame::MAX_UNACKED`]; otherwise clamped to
    /// `[ACK_EVERY, MAX_UNACKED]` (below the ack interval the connection could stall, above 4 KiB a write may block).
    pub const fn effective_max_unacked(&self) -> u32 {
        use crate::frame::{ACK_EVERY, MAX_UNACKED};
        match self.max_unacked {
            0 => MAX_UNACKED,
            n if n < ACK_EVERY => ACK_EVERY,
            n if n > MAX_UNACKED => MAX_UNACKED,
            n => n,
        }
    }
}

impl Default for WireLimits {
    fn default() -> Self {
        WireLimits::PROTOCOL
    }
}

/// `root.open` / `root.update` (full replacement).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct RootOpen {
    /// Project root exactly as the host reports it.
    pub root: String,
    /// The host trusts the project.
    pub trusted: bool,
    /// Granted capabilities that matter to the daemon (consent mirror, §8.5).
    pub grants: Grants,
    /// Settings of this root.
    pub settings: WireSettings,
    /// Project-view override (project-relative), if any.
    pub pv_override: Option<String>,
    /// v2.1 `meta.written` of this root (path → fnv1a64), so fallback-written model files stay ours (E-15).
    pub written: BTreeMap<String, u64>,
}

/// Consent mirror (D22).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Grants {
    /// `process:bazel`.
    pub bazel: bool,
    /// `process:bazelisk`.
    pub bazelisk: bool,
    /// `project.write`.
    pub project_write: bool,
    /// `run.output`.
    pub run_output: bool,
}

/// v2.1 §3.9 settings + the v3 keys of §9.3. Workspace-level, index-affecting keys (`extra_flags` as far as they feed
/// `query_flags_hash`, `index_external_repos`, `query_server`, `large_repo_targets`): `daemon.toml` wins, else the
/// first session; everything else is per root / per job (last `root.open`/`root.update` wins) (§3.8, E-26).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct WireSettings {
    /// `auto` | `bazel` | `bazelisk` (per root).
    pub bazel_program: String,
    /// `ifNeeded` | `always` | `never` (per root).
    pub sync_on_open: String,
    /// `auto` | `outputBase` | `query` (per root).
    pub info_source: String,
    /// Build outputs during sync (per root).
    pub build_on_sync: bool,
    /// `off` | `notify` | `partial` (per root).
    pub auto_sync: String,
    /// Write `.project`/`.classpath` (per root).
    pub write_eclipse: bool,
    /// Write `pyrightconfig.json` (per root).
    pub write_pyright: bool,
    /// `--test_output` (per root).
    pub test_output: String,
    /// Extra build/run flags (workspace-level as far as they feed `query_flags_hash`).
    pub extra_flags: Vec<String>,
    /// Extra sync flags (per root; configuration-affecting ones disable automatic T3, §5.3).
    pub sync_flags: Vec<String>,
    /// JDWP port (per root).
    pub java_debug_port: u16,
    /// Exported run configurations (per root, ≤ 1 200).
    pub max_run_configs: u32,
    /// Project-view override (per root).
    pub project_view_file: String,
    /// "Not synced" file notes (per root).
    pub file_notes: bool,
    /// `auto` | `daemon` | `inIde` (plugin-side; informational for the daemon).
    pub engine: String,
    /// `daemonIdleExitMinutes`.
    pub idle_exit_min: u32,
    /// `largeRepoTargets` (workspace-level; applied to the analysis closure).
    pub large_repo_targets: u64,
    /// `targetShardSize` (per root).
    pub target_shard_size: u32,
    /// `analysisOnOpen` = `auto` | `always` | `never` (per root).
    pub analysis_on_open: String,
    /// `allowBazelShutdown` = `ask` | `always` | `never`.
    pub allow_bazel_shutdown: String,
    /// `indexExternalRepos` (workspace-level).
    pub index_external_repos: bool,
    /// `queryServer` = `main` (default, §16.6 item 4) | `separate` (workspace-level).
    pub query_server: String,
    /// Recently run targets / config ids, most recent first (per root).
    pub recent: Vec<String>,
    /// `generatedSources` = `auto` (default, also when empty) | `off` (per root; docs/DESIGN-v4-lsp.md §2.1).
    pub generated_sources: String,
    /// `libraryJars` = `auto` (default, also when empty) | `off` (per root; 0.2.2): after the analysis, the sync
    /// builds the compile jars of the library targets the language servers need and fetches missing Maven downloads.
    pub library_jars: String,
}

/// `root.open` reply.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct RootState {
    /// The root as sent.
    pub root: String,
    /// `""` or `"sub/dir/"` (the v2.1 prefix of the root inside the workspace).
    pub workspace_rel: String,
    /// Current status.
    pub status: WorkspaceStatus,
    /// Index generation.
    #[serde(rename = "gen")]
    pub generation: u64,
    /// Top 32 source-file extensions seen in T1 `srcs` (S-8).
    pub src_exts: Vec<String>,
    /// Resolved Bazel program for this root (E-11, F-m5).
    pub bazel: Option<BazelProgram>,
}

/// The Bazel program the daemon runs for a root.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BazelProgram {
    /// Absolute path.
    pub path: String,
    /// blake3 (hex) of the file.
    pub blake3: String,
    /// It changed since the first use for this root.
    pub changed_since_first_use: bool,
}

/// Why the daemon is asked to shut down.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownReason {
    /// Plugin command `daemon-stop` / `gleisdreieck-daemon stop`.
    User,
    /// Re-exec for an engine upgrade.
    Upgrade,
    /// Tests.
    Test,
    /// A newer reason.
    #[default]
    #[serde(other)]
    Unknown,
}

// ------------------------------------------------------------------------------------------------ status

/// Daemon phase (§4.4).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum Phase {
    /// Process start.
    Starting,
    /// Opening the index (requests needing it get `NotReady`).
    OpeningIndex,
    /// T0 walk.
    Walking,
    /// T1 indexing.
    Indexing {
        /// Packages done.
        #[serde(default)]
        done: u64,
        /// Packages in total, when known.
        #[serde(default)]
        total: Option<u64>,
    },
    /// Idle and serving.
    Ready,
    /// T2 sync.
    Syncing {
        /// Current shard (1-based).
        #[serde(default)]
        shard: u32,
        /// Shards in total.
        #[serde(default)]
        shards: u32,
    },
    /// Serving with a problem.
    Degraded {
        /// What is wrong.
        #[serde(default)]
        reason: String,
    },
    /// A newer phase.
    #[default]
    #[serde(other)]
    Unknown,
}

/// `status` reply.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct WorkspaceStatus {
    /// Phase.
    pub phase: Phase,
    /// Status item text.
    pub text: String,
    /// Status tooltip.
    pub tooltip: String,
    /// Work in progress.
    pub busy: bool,
    /// Index counters.
    pub index: IndexStats,
    /// Running job.
    pub running: Option<JobInfo>,
    /// Queued jobs.
    pub queued: Vec<JobInfo>,
    /// Bazel servers.
    pub bazel: BazelState,
    /// Analysis-sync status of the root.
    pub sync: SyncStatusWire,
    /// Daemon health.
    pub daemon: DaemonHealth,
    /// Language-server state of the root (docs/DESIGN-v4-lsp.md §1.4); absent before the first v4 sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lsp: Option<LspStatusWire>,
}

/// The language-server state of a root (`gd_sync::config::LspState`, condensed).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct LspStatusWire {
    /// `fresh` | `stale(options)` | `stale(build)` | `incomplete(gensrc)` | `needs-reopen` | `daemon-required`.
    pub state: String,
    /// Why (empty when fresh).
    pub reason: String,
    /// The status line (`Language servers: up to date`).
    pub line: String,
    /// The options key of the model's sync (hex).
    pub options_key: String,
}

/// Index counters (`index.stats`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct IndexStats {
    /// T1 generation.
    #[serde(rename = "gen")]
    pub generation: u64,
    /// Aspect generation.
    pub aspect_gen: u64,
    /// Targets.
    pub targets: u64,
    /// Packages.
    pub packages: u64,
    /// Source files.
    pub files: u64,
    /// Packages known from T0 only.
    pub hint_packages: u64,
    /// Packages queued for re-query.
    pub stale_packages: u64,
    /// Packages whose last query failed.
    pub failed_packages: u64,
    /// Indexed external repositories.
    pub external_repos: u32,
    /// Targets with aspect data.
    pub analysed_targets: u64,
    /// Base build time (ms since the epoch).
    pub built_at_ms: u64,
    /// Git HEAD at index time.
    pub commit: Option<String>,
    /// A full T1 completed.
    pub t1_complete: bool,
    /// Index bytes on disk.
    pub disk_bytes: u64,
    /// Disk budget (S-17).
    pub disk_budget_bytes: u64,
}

/// Bazel server facts (status tooltip).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BazelState {
    /// `bazel info release`.
    pub release: Option<String>,
    /// Main server pid.
    pub server_pid: Option<u32>,
    /// Main server heap used (MB).
    pub heap_used_mb: Option<u32>,
    /// Main server heap max (MB).
    pub heap_max_mb: Option<u32>,
    /// Who holds the main server lock (another client), if known.
    pub lock_holder: Option<String>,
    /// The query output base, when enabled.
    pub qob: Option<QobState>,
}

/// Query output base facts.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct QobState {
    /// `qob` server pid.
    pub server_pid: Option<u32>,
    /// Heap used (MB).
    pub heap_used_mb: Option<u32>,
    /// Heap max (MB).
    pub heap_max_mb: Option<u32>,
    /// Output base bytes on disk.
    pub disk_bytes: u64,
}

/// Daemon health.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct DaemonHealth {
    /// Resident set size (MB).
    pub rss_mb: u32,
    /// Uptime (s).
    pub uptime_s: u64,
    /// Connected sessions.
    pub sessions: u32,
    /// Daemon version.
    pub version: String,
    /// Daemon-side request latency per call class since start (§1.4, §17.3: dispatch → reply written); classes
    /// without requests are left out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub latency: Vec<ClassLatency>,
}

/// Upper bounds (µs, inclusive) of the latency histogram buckets of [`ClassLatency`]; one more bucket counts
/// everything above the last bound. 3 ms (the editor p99 budget), 5 ms (the editor server deadline) and 8 ms (the
/// plugin's editor wait) are bounds, so counts over them are exact.
pub const LATENCY_BOUNDS_US: [u32; 27] = [
    25, 50, 100, 200, 300, 400, 500, 750, 1_000, 1_250, 1_500, 2_000, 2_500, 3_000, 4_000, 5_000, 6_000, 8_000, 10_000,
    15_000, 20_000, 30_000, 50_000, 100_000, 250_000, 500_000, 1_000_000,
];

/// The bucket of [`LATENCY_BOUNDS_US`] a value of `us` falls in (the last index = overflow).
pub fn latency_bucket(us: u64) -> usize {
    LATENCY_BOUNDS_US.partition_point(|&b| u64::from(b) < us)
}

/// The `pct` percentile (0–100) of latency `buckets` as a bucket upper bound in µs (`u32::MAX` for the overflow
/// bucket, 0 when empty).
pub fn latency_percentile_us(buckets: &[u64], pct: f64) -> u32 {
    let n: u64 = buckets.iter().sum();
    if n == 0 {
        return 0;
    }
    let rank = ((pct / 100.0) * n as f64).ceil().max(1.0) as u64;
    let mut seen = 0;
    for (i, c) in buckets.iter().enumerate() {
        seen += c;
        if seen >= rank {
            return LATENCY_BOUNDS_US.get(i).copied().unwrap_or(u32::MAX);
        }
    }
    u32::MAX
}

/// `after − before` per bucket (a window between two `status` readings; missing buckets count 0).
pub fn latency_diff(after: &[u64], before: &[u64]) -> Vec<u64> {
    after.iter().enumerate().map(|(i, a)| a.saturating_sub(before.get(i).copied().unwrap_or(0))).collect()
}

/// Daemon-side latency of one call class (`status.daemon.latency`). `total` runs from the dispatcher taking the
/// request to the last byte of its reply written to the socket; the stages split it: `queue` (dispatcher → a pool
/// thread starts it), `run` (handler and encoding), `write` (reply queued → written). `inbox` (frame read →
/// dispatcher) is outside `total`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ClassLatency {
    /// Call class (`editor`, `search`, …).
    pub class: String,
    /// Requests answered.
    pub count: u64,
    /// Median of `total` (bucket upper bound, µs; percentiles in the overflow bucket are `u32::MAX`).
    pub p50_us: u32,
    /// 99th percentile of `total` (bucket upper bound, µs).
    pub p99_us: u32,
    /// Largest `total` (µs, exact).
    pub max_us: u32,
    /// `total` over 3 ms.
    pub over_3ms: u64,
    /// `total` over 5 ms.
    pub over_5ms: u64,
    /// Bucket counts of `total` over [`LATENCY_BOUNDS_US`] plus the overflow bucket; trailing zero buckets are left
    /// out (clients diff two readings to get a window).
    pub buckets: Vec<u64>,
    /// 99th percentile / largest value of each stage (µs): frame read → dispatcher.
    pub inbox_p99_us: u32,
    /// Largest inbox time (µs).
    pub inbox_max_us: u32,
    /// Dispatcher → pool thread start.
    pub queue_p99_us: u32,
    /// Largest queue time (µs).
    pub queue_max_us: u32,
    /// Handler and encoding.
    pub run_p99_us: u32,
    /// Largest run time (µs).
    pub run_max_us: u32,
    /// Reply queued → written.
    pub write_p99_us: u32,
    /// Largest write time (µs).
    pub write_max_us: u32,
}

/// Wire copy of `gd_engine::SyncStatus`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum SyncStatusWire {
    /// Never synced.
    NeverSynced,
    /// A sync runs.
    Syncing,
    /// Last sync finished.
    Synced {
        /// When (ms since the epoch).
        #[serde(default)]
        at_ms: u64,
        /// Partial result.
        #[serde(default)]
        partial: bool,
    },
    /// Configuration changed since.
    OutOfDate,
    /// Last sync failed.
    Failed {
        /// Why.
        #[serde(default)]
        msg: String,
    },
    /// A newer status.
    #[default]
    #[serde(other)]
    Unknown,
}

/// One job.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct JobInfo {
    /// Id.
    pub job: JobId,
    /// Kind.
    pub kind: JobKind,
    /// Title.
    pub title: String,
    /// Scheduling priority.
    pub priority: Priority,
    /// Root that submitted it.
    pub root: String,
    /// Start (ms since the epoch); `None` while queued.
    pub started_ms: Option<u64>,
    /// Owning session.
    pub session: u64,
}

/// Wire copy of `gd_engine::JobKind` plus the daemon's own job kinds.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// v2.1 quick sync (daemon: T1 delta of the project-view packages).
    QuickSync,
    /// Analysis sync (T2).
    Sync,
    /// Partial analysis sync.
    PartialSync,
    /// User build.
    Build,
    /// `bazel.command`.
    Command,
    /// Gazelle.
    Gazelle,
    /// Model-file write.
    ModelWrite,
    /// T1 indexing.
    Index,
    /// T3 on-demand analysis.
    Analysis,
    /// MCP `bazel.query`.
    Query,
    /// A newer kind.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Scheduling priority (§5.3.2).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// User-initiated.
    P0Interactive,
    /// Incremental index updates, T3.
    P1Incremental,
    /// Background T1/T2.
    P2Background,
    /// A newer priority.
    #[default]
    #[serde(other)]
    Unknown,
}

// ------------------------------------------------------------------------------------------------ engine mirrors

/// Wire copy of `gd_engine::Level`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Info.
    #[default]
    Info,
    /// Warning.
    Warning,
    /// Error.
    Error,
    /// A newer level.
    #[serde(other)]
    Unknown,
}

/// Wire copy of `gd_engine::UiAction`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct UiAction {
    /// Button text.
    pub label: String,
    /// Plugin command id.
    pub command: String,
    /// Command argument.
    pub arg: Option<String>,
}

/// Wire copy of `gd_engine::DiagSet`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DiagSet {
    /// Sync diagnostics.
    Sync,
    /// Build diagnostics.
    Build,
    /// A newer set.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Wire copy of `gd_engine::FileDiags`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct FileDiags {
    /// Absolute path.
    pub path: String,
    /// Diagnostics of the file.
    pub diags: Vec<BuildDiagWire>,
}

/// Wire copy of `gd_bep::diagnostics::BuildDiag`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BuildDiagWire {
    /// Absolute path.
    pub path: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column (characters).
    pub column: Option<u32>,
    /// Severity.
    pub severity: SeverityWire,
    /// Message.
    pub message: String,
    /// Target that produced it.
    pub label: Option<String>,
}

/// Wire copy of `gd_core::Severity`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SeverityWire {
    /// Error.
    #[default]
    Error,
    /// Warning.
    Warning,
    /// Info.
    Info,
    /// Hint.
    Hint,
    /// A newer severity.
    #[serde(other)]
    Unknown,
}

/// Result of a job (`JobFinished`): sync outcomes plus `TooLarge`/`Cancelled`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum Outcome {
    /// Everything done.
    Complete,
    /// Some targets failed.
    Partial {
        /// Number of errors reported.
        #[serde(default)]
        errors: u32,
    },
    /// Index only (no aspect results).
    QueryOnly,
    /// Guard hit (§7.1).
    TooLarge,
    /// Cancelled.
    Cancelled,
    /// Failed.
    Failed {
        /// Why.
        #[serde(default)]
        msg: String,
    },
    /// A newer outcome.
    #[default]
    #[serde(other)]
    Unknown,
}

// ------------------------------------------------------------------------------------------------ index types

/// Wire copy of `gd_index::TargetBrief`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TargetBriefWire {
    /// Display label.
    pub label: String,
    /// Rule class.
    pub kind: String,
    /// `gd_index::TargetFlags` bits.
    pub flags: u16,
    /// Workspace-relative BUILD file.
    pub build_file: Option<String>,
    /// 1-based line.
    pub line: Option<u32>,
}

/// Wire copy of `gd_index::TargetSummary`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TargetSummaryWire {
    /// Display label.
    pub label: String,
    /// Rule class.
    pub kind: String,
    /// Test rule.
    pub is_test: bool,
    /// Binary.
    pub is_executable: bool,
    /// `tags`.
    pub tags: Vec<String>,
    /// Languages, most specific first (`gd_index::Lang` names).
    pub langs: Vec<String>,
    /// Workspace-relative sources.
    pub srcs: Vec<String>,
    /// `main_class`.
    pub main_class: Option<String>,
    /// `test_class`.
    pub test_class: Option<String>,
    /// Python main file.
    pub main_file: Option<String>,
    /// Workspace-relative BUILD file.
    pub build_file: Option<String>,
    /// 1-based line.
    pub build_line: Option<u32>,
    /// Not in the main repository.
    pub external: bool,
    /// `query` | `aspect`.
    pub source: String,
}

/// `target.info` item.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TargetWire {
    /// Summary (hot + cold + aspect).
    pub summary: TargetSummaryWire,
    /// Flag bits.
    pub flags: u16,
    /// Direct dependency count.
    pub deps: u32,
    /// Direct reverse-dependency count.
    pub rdeps: u32,
    /// Generator (name, function) of a macro-generated target.
    pub generator: Option<(String, String)>,
}

/// Wire copy of `gd_index::Resolution`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum ResolutionWire {
    /// A target.
    Target {
        /// Rule class.
        #[serde(default)]
        kind: String,
        /// Flag bits.
        #[serde(default)]
        flags: u16,
    },
    /// A source file.
    File,
    /// A declared output.
    Output,
    /// A package.
    Package,
    /// Definitely nothing (S-22).
    Missing,
    /// Not known (also: a newer variant).
    #[default]
    #[serde(other)]
    Unknown,
}

/// Wire copy of `gd_index::DirState`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum DirStateWire {
    /// A package.
    Package {
        /// Workspace-relative BUILD file.
        #[serde(default)]
        build_file: String,
    },
    /// A directory.
    Dir {
        /// Some package lies below.
        #[serde(default)]
        has_packages_below: bool,
    },
    /// Does not exist.
    Missing,
    /// Not known.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Wire copy of `gd_index::Owners`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct OwnersWire {
    /// Workspace-relative path.
    pub path: String,
    /// Direct owners (≤ 20).
    pub direct: Vec<TargetBriefWire>,
    /// Executables (≤ 5).
    pub executables: Vec<TargetBriefWire>,
    /// In the project-view scope.
    pub in_scope: bool,
    /// Covered by aspect data.
    pub analysed: bool,
}

/// Wire copy of `gd_index::Completion`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct CompletionWire {
    /// Inserted text.
    pub text: String,
    /// What it names.
    pub kind: CompletionKindWire,
    /// Detail.
    pub detail: Option<String>,
}

/// Wire copy of `gd_index::CompletionKind`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CompletionKindWire {
    /// Target.
    Target,
    /// Package.
    Package,
    /// Directory.
    Directory,
    /// Repository.
    Repo,
    /// `.bzl` file.
    BzlFile,
    /// A newer kind.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Wire copy of `gd_index::Completions`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct CompletionsWire {
    /// Items.
    pub items: Vec<CompletionWire>,
    /// Nothing left out.
    pub complete: bool,
}

/// Wire copy of `gd_index::CompleteMode`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CompleteModeWire {
    /// Labels.
    #[default]
    Labels,
    /// Packages.
    Packages,
    /// Directories.
    Directories,
    /// `.bzl` files.
    Bzl,
    /// A newer mode (the daemon answers `BadParams`).
    #[serde(other)]
    Unknown,
}

/// Wire copy of `gd_index::KindFilter`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum KindFilterWire {
    /// Everything.
    #[default]
    Any,
    /// Tests.
    Test,
    /// Binaries.
    Executable,
    /// Tests or binaries.
    Runnable,
    /// Exactly this rule class.
    Kind {
        /// Rule class.
        #[serde(default)]
        kind: String,
    },
    /// A newer filter (the daemon answers `BadParams`).
    #[serde(other)]
    Unknown,
}

/// Wire copy of `gd_index::SearchFilter`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SearchFilterWire {
    /// Kind filter.
    pub kind: KindFilterWire,
    /// Repository filter (`""` = main).
    pub repo: Option<String>,
    /// Project-view scope only.
    pub in_scope_only: bool,
}

/// Wire copy of `gd_index::SearchHit`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SearchHitWire {
    /// Target.
    pub target: TargetBriefWire,
    /// Rank class.
    pub score: u32,
    /// Matched byte ranges in the label.
    pub matched: Vec<(u16, u16)>,
}

/// Wire copy of `gd_index::TreeNode` (`key` = `gd_index::NodeKey` string).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TreeNodeWire {
    /// Node key.
    pub key: String,
    /// Shown text.
    pub label: String,
    /// Kind.
    pub kind: TreeKindWire,
    /// Has children.
    pub expandable: bool,
    /// Target count.
    pub count: Option<u32>,
    /// Flag bits.
    pub flags: u16,
}

/// Wire copy of `gd_index::TreeKind`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TreeKindWire {
    /// Repository.
    Repo,
    /// Directory.
    Dir,
    /// Package.
    Package,
    /// Test.
    Test,
    /// Binary.
    Binary,
    /// Other target.
    Other,
    /// "more…".
    More,
    /// A newer kind.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Wire copy of `gd_index::TreeFilter`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TreeFilterWire {
    /// Kind filter.
    pub kind: KindFilterWire,
    /// Project-view scope only.
    pub scope_only: bool,
}

/// Page request (wire copy of `gd_index::PageReq`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct PageReq {
    /// Opaque cursor (pins a snapshot for ≤ 60 s, §4.9).
    pub cursor: Option<String>,
    /// Maximum items (0 = method default).
    pub limit: u32,
}

/// A page (wire copy of `gd_index::Page`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct Page<T> {
    /// Items.
    pub items: Vec<T>,
    /// Next cursor.
    pub next: Option<String>,
    /// Total, when known.
    pub total: Option<u64>,
    /// Generation of the pinned snapshot.
    #[serde(rename = "gen")]
    pub generation: u64,
    /// The cursor was evicted/expired: first page again.
    pub restarted: bool,
    /// A traversal cap was hit.
    pub truncated: bool,
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Page { items: Vec::new(), next: None, total: None, generation: 0, restarted: false, truncated: false }
    }
}

/// Wire copy of `gd_index::EdgeRow`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct EdgeRowWire {
    /// Source label.
    pub from: String,
    /// Destination label.
    pub to: String,
    /// BFS depth.
    pub depth: u8,
    /// Edge kind.
    pub kind: EdgeKindWire,
}

/// Wire copy of `gd_index::EdgeKind` (+ `Unknown`).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKindWire {
    /// `deps`.
    Compile,
    /// `runtime_deps`.
    Runtime,
    /// `data`.
    Data,
    /// `exports`.
    Exports,
    /// Other attribute.
    Other,
    /// A newer kind.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Facts of one BUILD/.bzl file for the editor caches (`buildfile.prefetch`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BuildFileFacts {
    /// Package.
    pub pkg: String,
    /// String labels of the file and what they name (≤ 2 000).
    pub labels: Vec<(String, ResolutionWire)>,
    /// `load()`ed files and whether they exist.
    pub loads: Vec<(String, bool)>,
    /// Generation.
    #[serde(rename = "gen")]
    pub generation: u64,
}

// ------------------------------------------------------------------------------------------------ jobs & sync

/// `sync.start` mode.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum SyncMode {
    /// T1 delta of the project-view packages.
    #[default]
    Quick,
    /// T2 of the project-view scope (closure-guarded).
    Full {
        /// Also build outputs.
        #[serde(default)]
        build: bool,
    },
    /// T2 for the targets owning these paths.
    Paths {
        /// Workspace-relative paths.
        #[serde(default)]
        paths: Vec<String>,
    },
    /// T2 for these patterns.
    Patterns {
        /// Target patterns.
        #[serde(default)]
        patterns: Vec<String>,
    },
    /// Re-index (T1).
    Reindex {
        /// What.
        #[serde(default)]
        scope: ReindexScope,
    },
    /// A newer mode (the daemon answers `BadParams`).
    #[serde(other)]
    Unknown,
}

/// Re-index scope.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum ReindexScope {
    /// Everything.
    #[default]
    All,
    /// These packages.
    Packages {
        /// Packages.
        #[serde(default)]
        packages: Vec<String>,
    },
    /// One external repository.
    ExternalRepo {
        /// Canonical name.
        #[serde(default)]
        repo: String,
    },
    /// A newer scope.
    #[serde(other)]
    Unknown,
}

/// T3 dependency mode.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DepsMode {
    /// Query Sync `EXTERNAL_DEPENDENCIES`.
    #[default]
    External,
    /// The targets only.
    SelfOnly,
    /// A newer mode.
    #[serde(other)]
    Unknown,
}

/// Why `analysis.hint` is sent.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum HintReason {
    /// Document opened.
    #[default]
    Opened,
    /// Editor focused.
    Focused,
    /// A newer reason.
    #[serde(other)]
    Unknown,
}

/// `analysis.hint` reply.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct HintReply {
    /// Files in the project-view scope.
    pub in_scope: Vec<String>,
    /// Files already analysed.
    pub analysed: Vec<String>,
    /// Files queued for T3.
    pub queued: Vec<String>,
}

/// One changed file.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct FileChange {
    /// Workspace-relative path.
    pub path: String,
    /// What happened.
    pub kind: ChangeKind,
}

/// File change kinds.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// Created.
    Created,
    /// Modified.
    #[default]
    Modified,
    /// Deleted.
    Deleted,
    /// A newer kind (treated as modified).
    #[serde(other)]
    Unknown,
}

/// `files.changed` reply.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct FilesChangedReply {
    /// Packages queued for re-query.
    pub affected_packages: u32,
    /// A full re-index was started.
    pub full: bool,
}

/// Output channel of an `Output` event (v2.1 channels).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    /// "Bazel".
    #[default]
    Bazel,
    /// "Bazel Build".
    BazelBuild,
    /// A newer channel.
    #[serde(other)]
    Unknown,
}

/// `bazel.query` output format.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum QueryOutput {
    /// `--output=label`.
    #[default]
    Label,
    /// `--output=label_kind`.
    LabelKind,
    /// `--output=package`.
    Package,
    /// A newer format.
    #[serde(other)]
    Unknown,
}

/// `bazel.query` reply.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct QueryResult {
    /// Output lines.
    pub lines: Vec<String>,
    /// Cut at `limit` or the reply size.
    pub truncated: bool,
    /// Bazel exit code.
    pub exit: i32,
}

/// A page of text (`daemon.log`, `job.output`, `output.read`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TextPage {
    /// Text.
    pub text: String,
    /// Offset for the next read.
    pub next: u64,
    /// End reached.
    pub eof: bool,
}

/// Wire copy of `gd_runtest::configs::ConfigSpec`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ConfigSpecWire {
    /// Short id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Bazel argv after the program.
    pub args: Vec<String>,
    /// Test configuration.
    pub test: bool,
    /// Test tree through `test_results.parse`.
    pub plugin_tests: bool,
}

/// `run.bep_poll` reply.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct RunBepPage {
    /// New test results.
    pub results: Vec<TestResultWire>,
    /// Compiler diagnostics of failed actions.
    pub diags: Vec<FileDiags>,
    /// The BEP stream ended.
    pub finished: bool,
    /// Byte offset for the next poll.
    pub next: u64,
}

/// One test result of a run.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct TestResultWire {
    /// Test label.
    pub label: String,
    /// BEP status (`PASSED`, `FAILED`, …).
    pub status: String,
    /// Shard.
    pub shard: u32,
    /// Run.
    pub run: u32,
    /// Attempt.
    pub attempt: u32,
    /// Parsed `test.xml`.
    pub xml: Option<SuitesWire>,
}

/// Wire copy of the top-level suites of `gd_bep::junit`.
pub type SuitesWire = Vec<TestSuiteWire>;

/// Wire copy of `gd_bep::junit::TestSuite`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct TestSuiteWire {
    /// Name.
    pub name: String,
    /// Cases.
    pub cases: Vec<TestCaseWire>,
    /// Nested suites.
    pub suites: Vec<TestSuiteWire>,
    /// Time (s).
    pub time_s: Option<f64>,
}

/// Wire copy of `gd_bep::junit::TestCase`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct TestCaseWire {
    /// Name.
    pub name: String,
    /// Class name.
    pub class_name: Option<String>,
    /// Time (s).
    pub time_s: Option<f64>,
    /// Failure or error.
    pub failure: Option<FailureWire>,
    /// Skipped message.
    pub skipped: Option<String>,
    /// Captured stdout.
    pub stdout: Option<String>,
    /// `file` attribute.
    pub file: Option<String>,
    /// `line` attribute.
    pub line: Option<u32>,
}

/// Wire copy of `gd_bep::junit::Failure`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct FailureWire {
    /// `message`.
    pub message: String,
    /// `type`.
    pub kind: Option<String>,
    /// Element text.
    pub details: String,
    /// `<error>` rather than `<failure>`.
    pub is_error: bool,
}

/// Model files the daemon writes.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModelFile {
    /// `.project`/`.classpath`/JDT prefs.
    #[default]
    Eclipse,
    /// `pyrightconfig.json`.
    Pyright,
    /// A newer file kind.
    #[serde(other)]
    Unknown,
}

/// Result of a project-file write.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct WriteReport {
    /// Written.
    pub written: Vec<String>,
    /// Left alone (user-owned).
    pub skipped_user_owned: Vec<String>,
    /// Already up to date.
    pub unchanged: Vec<String>,
}

/// A generated file and its ownership (`model.files`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct GeneratedFile {
    /// Path (root-relative).
    pub path: String,
    /// Ours (`meta.written` hash matches).
    pub owned: bool,
    /// fnv1a64 of the content we wrote.
    pub hash: u64,
}

/// A file the daemon wrote (`ModelWritten` event; the plugin updates `meta.written`, E-15).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct WrittenFile {
    /// Path (root-relative).
    pub path: String,
    /// fnv1a64 of the content.
    pub hash: u64,
}

/// Where a scope suggestion starts.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum ScopeFrom {
    /// The open files.
    OpenFiles {
        /// Workspace-relative paths.
        #[serde(default)]
        files: Vec<String>,
    },
    /// The git working set.
    #[default]
    WorkingSet,
    /// Directories.
    Dirs {
        /// Workspace-relative directories.
        #[serde(default)]
        dirs: Vec<String>,
    },
    /// A newer source.
    #[serde(other)]
    Unknown,
}

/// `scope.suggest` reply.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ScopeSuggestion {
    /// Suggested `.bazelproject` text.
    pub view_text: String,
    /// Targets in the scope.
    pub targets_estimate: u64,
    /// Targets in the analysis closure.
    pub closure_estimate: u64,
}

/// What `tree.reveal` reveals.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum RevealTarget {
    /// A target.
    Label {
        /// Label.
        #[serde(default)]
        label: String,
    },
    /// A file (its owning package).
    File {
        /// Workspace-relative path.
        #[serde(default)]
        path: String,
    },
    /// A package.
    Package {
        /// Package.
        #[serde(default)]
        pkg: String,
    },
    /// A newer target kind.
    #[default]
    #[serde(other)]
    Unknown,
}

/// `graph.edges` direction.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum GraphDir {
    /// Dependencies.
    #[default]
    Deps,
    /// Reverse dependencies.
    Rdeps,
    /// A newer direction.
    #[serde(other)]
    Unknown,
}
