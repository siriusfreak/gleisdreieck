//! Plugin state (docs/DESIGN.md §3.3). The `Gleisdreieck` and `ProjectUi` structs are FROZEN (WP0; changes through
//! the integrator); each field's type is owned by its module's package. `CapSet` and `Warmup` belong to 13c.
//! v3 (WP19, docs/DESIGN-v3-daemon.md §6.2): `Mode`, `FallbackReason`, `UpdateSide`, `ProjectUi::{mode, daemon}`,
//! `Gleisdreieck::daemons`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Default)]
pub struct Gleisdreieck {
    /// Per-project sync/index/jobs.
    pub(crate) engine: gd_engine::Engine,
    /// Per root, see [`ProjectUi`].
    pub(crate) roots: BTreeMap<String, ProjectUi>,
    /// Client-less fallback (§3.9 defaults).
    pub(crate) global_settings: gd_engine::Settings,
    /// From `Context::capabilities` at activate.
    pub(crate) caps: CapSet,
    /// Remaining warm-up steps (roots to preload, builtins).
    pub(crate) warm: Warmup,
    /// Parsed open documents (13a).
    pub(crate) docs: crate::doccache::DocCache,
    /// Parsed BUILD/.bzl files (LRU 256, invalidated by files-changed) (13a).
    pub(crate) world_cache: crate::world::WorldCache,
    /// Per root: package dirs + BUILD file paths (13a).
    pub(crate) build_index: crate::buildindex::BuildIndex,
    /// Per root: what the document indexer gave the host (0.2.1, crate::navindex).
    pub(crate) nav_budget: crate::navindex::NavBudget,
    pub(crate) builtins_version: Option<&'static str>,
    /// Expanded keys, filter (All|Runnable|Testable), per view (13b).
    pub(crate) ui: crate::ui::targets::TreeState,
    /// Key = config id (13b).
    pub(crate) tests: HashMap<String, gd_runtest::testtree::TestStreamParser>,
    /// (config id, label, shard, run) → abs test.xml from the run's BEP (13b).
    pub(crate) test_xml: crate::run::tests::XmlMap,
    /// op-id ↔ (root, labels, filter, bep path), Run Anything line (13b).
    pub(crate) pending: crate::run::launch::Pending,
    /// Ids last returned by the export, per root (13b).
    pub(crate) exported: crate::run::configs::Exported,
    /// (root, DiagSet) → paths we published (to clear).
    pub(crate) published: BTreeMap<(String, u8), Vec<String>>,
    /// v3: one daemon client per workspace daemon, key = `w12` (≤ 4; docs/DESIGN-v3-daemon.md §3.8, §6.2). WP25.
    #[allow(dead_code)] // WP19 stub: read by WP25
    pub(crate) daemons: BTreeMap<String, crate::daemon::Client>,
    /// 0.2.2: plugin/daemon version mismatch and the daemon's self-update (crate::daemon::update).
    pub(crate) daemon_update: crate::daemon::update::State,
}

#[derive(Default)]
pub struct ProjectUi {
    /// Read with settings.get in a call invoked from this root's window (project over global resolves from the
    /// call's workspace_root, wit_host.rs:2742-2744).
    pub(crate) settings: gd_engine::Settings,
    /// When `settings` was read (ms since the epoch; 0 = re-read at the next window-bound tick).
    pub(crate) settings_read_ms: u64,
    /// A call from this root's window has been seen (§3.6).
    pub(crate) adopted: bool,
    /// `gd.tick.<h>` pending.
    pub(crate) tick_armed: bool,
    /// Last Status effect not yet shown (applied at the next window-bound call).
    pub(crate) status: Option<(String, String)>,
    /// v3: engine mode of this root (§7.2). `Daemon` routes index reads, jobs and file changes to the daemon.
    pub(crate) mode: Mode,
    /// v3: this root's link to its daemon client (`Gleisdreieck::daemons`), in `Daemon`/`Reconnecting`. WP25.
    #[allow(dead_code)] // WP19 stub: read by WP25
    pub(crate) daemon: Option<crate::daemon::RootLink>,
}

/// Engine mode of a root (docs/DESIGN-v3-daemon.md §6.2, §7.2). Until WP25 drives the transitions every root stays
/// in `Probing`, which the routers treat like `Fallback` (the v2.1 local engine).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Mode {
    /// Not decided yet (local engine meanwhile).
    #[default]
    Probing,
    /// `gleisdreieck-daemon ensure` started with `process.start`, polled from ticks.
    Ensuring {
        /// When it started (ms since the epoch).
        since_ms: u64,
    },
    /// Connected: index reads, jobs and file changes go to the daemon.
    Daemon,
    /// Connection lost; reconnect with backoff 1, 2, 4 … 60 s (`ensure` after the 2nd failure).
    Reconnecting {
        /// Attempt number.
        attempt: u32,
        /// Next attempt (ms since the epoch).
        next_ms: u64,
    },
    /// The v2.1 in-WASM engine, with the reason (§7.4 texts).
    Fallback(FallbackReason),
}

/// Why a root uses the in-WASM engine (§6.2, §7.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FallbackReason {
    /// Setting `engine = inIde`.
    Forced,
    /// No `ipc:` grant.
    NoIpcGrant,
    /// `gleisdreieck-daemon` is not installed: the approved program is missing or the launcher finds no engine
    /// (`engine_missing`).
    NotInstalled,
    /// No `process:gleisdreieck-daemon` grant (and no running daemon).
    NoProcessGrant,
    /// The host refuses the launcher: "changed since it was approved".
    PinChanged,
    /// The `process:` grant has no program (host: "was not found on PATH when this permission was allowed") and no
    /// daemon was ever seen (0.2.1): either it is not installed, or OpenIDEA's PATH did not reach it when the
    /// permission was allowed — `~/.local/bin` (install.sh) set only in a file the login shell does not read, the
    /// IDE's cached login-shell PATH from before the install, or the daemon installed after the grant. The user
    /// allowed the permission, so the notification says how to choose the file (Settings › Plugins).
    NotOnPath,
    /// The `process:` grant has no pin: the launcher was not on PATH when the permission was allowed (F-M5, E-10),
    /// and it is installed now. Detected from the host's `failed` text "was not found on PATH when this permission
    /// was allowed" (`_ref/openidea/crates/ide-host/src/plugins/api.rs:1532-1540`) plus evidence of an installed
    /// daemon (`bootstrap::daemon_seen`); without that evidence the same text means [`FallbackReason::NotOnPath`].
    Unpinned,
    /// The workspace's daemon runs on another host sharing this home directory (F-M8, E-24).
    OtherHost {
        /// That host's id.
        host: String,
    },
    /// A daemon with a different state directory holds the workspace lock (F-M7, E-5).
    AlreadyRunning {
        /// Its state directory.
        state_dir: String,
    },
    /// `$HOME` too long for a socket path.
    PathTooLong {
        /// Computed limit (characters of `$HOME`).
        limit: u32,
    },
    /// `~/.cache/gleisdreieck/run` is not private.
    UnsafeDir,
    /// Three abnormal exits within 10 min.
    CrashLoop,
    /// Protocol majors too far apart.
    Incompatible {
        /// Daemon version.
        daemon: String,
        /// Which side must be updated.
        side: UpdateSide,
    },
    /// No workspace marker above the root.
    NoWorkspace,
    /// Windows host (until WP30).
    Windows,
    /// Anything else (text).
    Other(String),
}

/// Which side an `Incompatible` fallback asks the user to update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateSide {
    /// Install a newer daemon.
    Daemon,
    /// Update the plugin.
    Plugin,
}

/// Granted capabilities (13c): `Context::capabilities` at activate, exactly as the host lists them (value
/// capabilities such as `process:bazel` or `fs.read:~/.cache/bazel` included).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CapSet(pub(crate) BTreeSet<String>);

impl CapSet {
    pub fn from_capabilities(caps: &[String]) -> Self {
        Self(caps.iter().cloned().collect())
    }

    pub fn has(&self, cap: &str) -> bool {
        self.0.contains(cap)
    }
}

/// Remaining warm-up steps (13c, §3.6) and the per-root Bazel detection the warm-up and adoption share.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Warmup {
    /// Roots still to preload (engine meta + index, then the BUILD index), front first.
    pub(crate) roots: Vec<String>,
    /// `builtins(select_version(..))` is loaded (`Gleisdreieck::builtins_version` set).
    pub(crate) builtins_done: bool,
    /// The first warm-up step listed the open projects.
    pub(crate) started: bool,
    /// Every step is done; `gd.warm` is no longer re-armed.
    pub(crate) done: bool,
    /// Project root → whether it is a Bazel project (workspace marker, or BUILD/.bazelproject at the root, §4.1).
    pub(crate) detected: BTreeMap<String, bool>,
    /// When the pending `gd.warm` is due (ms since the epoch); `None` while none is pending.
    pub(crate) due_ms: Option<u64>,
}

impl Warmup {
    /// Whether the warm-up finished.
    pub fn is_done(&self) -> bool {
        self.done
    }
}
