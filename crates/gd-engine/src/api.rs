//! Engine request/effect/state types (docs/DESIGN.md §2.4.13; WP11a).

/// Mirrors §3.9; **per root** (§3.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// `auto` | `bazel` | `bazelisk` (which granted program runs Bazel).
    pub program: String,
    /// `ifNeeded` | `always` | `never`.
    pub sync_on_open: String,
    /// `auto` | `outputBase` | `query`.
    pub info_source: String,
    /// Also build `intellij-build` outputs during sync.
    pub build_on_sync: bool,
    /// `off` | `notify` | `partial`.
    pub auto_sync: String,
    /// Write `.project`/`.classpath`.
    pub write_eclipse: bool,
    /// Write `pyrightconfig.json`.
    pub write_pyright: bool,
    /// `--test_output` of run configurations.
    pub test_output: String,
    /// Extra flags appended to plugin builds and run configurations.
    pub extra_flags: Vec<String>,
    /// JDWP port for JVM debugging.
    pub java_debug_port: u16,
    /// Maximum number of exported per-target run configurations.
    pub max_run_configs: usize,
    /// Project-relative project-view override (empty = locate).
    pub project_view_file: String,
    /// Show "not synced" notes for new source files.
    pub file_notes: bool,
    /// `auto` | `off`: materialise generated sources (daemon only; docs/DESIGN-v4-lsp.md §2.1).
    pub generated_sources: String,
    /// `auto` | `off`: after the analysis, build the compile jars of the library targets the language servers need
    /// (0.2.2, both engines).
    pub library_jars: String,
}

impl Default for Settings {
    /// Exactly the §3.9 defaults (not derived).
    fn default() -> Self {
        Self {
            program: "auto".to_string(),
            sync_on_open: "ifNeeded".to_string(),
            info_source: "auto".to_string(),
            build_on_sync: false,
            auto_sync: "notify".to_string(),
            write_eclipse: true,
            write_pyright: true,
            test_output: "all".to_string(),
            extra_flags: Vec::new(),
            java_debug_port: 5005,
            max_run_configs: 300,
            project_view_file: String::new(),
            file_notes: true,
            generated_sources: "auto".to_string(),
            library_jars: "auto".to_string(),
        }
    }
}

/// Engine-wide job id (never reused within a session).
pub type JobId = u64;

/// What a job does (reported in [`Effect::JobFinished`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum JobKind {
    QuickSync,
    Sync,
    PartialSync,
    Build,
    Command,
    Gazelle,
    ModelWrite,
}

impl JobKind {
    /// Stable name (also stored in `meta.job_in_progress.kind`).
    pub fn name(self) -> &'static str {
        match self {
            Self::QuickSync => "QuickSync",
            Self::Sync => "Sync",
            Self::PartialSync => "PartialSync",
            Self::Build => "Build",
            Self::Command => "Command",
            Self::Gazelle => "Gazelle",
            Self::ModelWrite => "ModelWrite",
        }
    }
}

/// A request submitted with `Engine::submit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Quick sync (query only, §4.2.1).
    QuickSync,
    /// Full sync (§4.2.2); `build` = also build `intellij-build` outputs.
    Sync { build: bool },
    /// Partial sync of the given patterns (§4.2.4).
    SyncPatterns { patterns: Vec<String>, build: bool },
    /// Plugin-driven build (§4.3).
    Build { patterns: Vec<String>, title: String },
    /// Any other Bazel command run as a plugin job (Run Anything `query`, the `start_run` fallback `test`/`run`):
    /// argv verbatim after the program; output to `channel`; `diagnostics` = feed the stream parser (DiagSet::Build).
    /// Tool tag, UI flags and BEP are added by the engine only for `Build` and syncs.
    Command { args: Vec<String>, title: String, channel: String, diagnostics: bool },
    /// Cancels a queued or running job.
    Cancel(super::JobId),
    /// Write the language-server model files (§4.2.6).
    WriteModel,
    /// Patch `.openidea/settings.toml` (confirmed by the user).
    ApplyIdeSettings,
    /// Add generated files to `.gitignore`.
    AddGitignore,
}

/// Notification level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// A notification action: runs plugin command `command` with optional `arg`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct UiAction {
    /// Button text.
    pub label: String,
    /// Plugin command id (§3.8).
    pub command: String,
    /// Command argument.
    pub arg: Option<String>,
}

impl UiAction {
    /// An action without argument.
    pub fn new(label: &str, command: &str) -> Self {
        Self { label: label.to_string(), command: command.to_string(), arg: None }
    }
}

/// Diagnostic sets published independently (each replaced as a whole).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub enum DiagSet {
    Sync,
    Build,
}

/// Diagnostics of one file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FileDiags {
    /// Absolute.
    pub path: String,
    /// Diagnostics of that file.
    pub diags: Vec<gd_bep::diagnostics::BuildDiag>,
}

/// Effect and all its parts derive `Serialize`: goldens compare serialised JSONL text (no Deserialize needed).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum Effect {
    /// A notification (identical `(root, title)` at most once per 60 s).
    Notify { root: Option<String>, level: Level, title: String, body: String, actions: Vec<UiAction> },
    /// State is in the text; SDK StatusItem has no busy/error.
    Status { root: String, text: String, tooltip: String },
    /// Text appended to an output channel.
    Output {
        /// `"Bazel"` | `"Bazel Build"`.
        channel: &'static str,
        text: String,
    },
    /// Publish (or with `replace`, replace) a diagnostic set of a root.
    Diagnostics { root: String, set: DiagSet, files: Vec<FileDiags>, replace: bool },
    /// `ProjectState::index` changed.
    IndexChanged { root: String },
    /// `runconfigs-<h>.json` changed.
    RunConfigsChanged { root: String },
    /// Files of open editors that the last sync did not cover.
    FileNotes {
        root: String,
        /// Absolute.
        unsynced: Vec<String>,
    },
    /// A job ended (successfully or not, including cancel).
    JobFinished { root: String, job: super::JobId, kind: JobKind, ok: bool },
}

/// Per root. `next_tick_ms`: None = no timer needed for this root; 250 while lossless output is pending (drain).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tick {
    /// Effects to apply, in order.
    pub effects: Vec<Effect>,
    /// Re-arm `gd.tick.<h>` after this many ms (`None` = no timer needed).
    pub next_tick_ms: Option<u32>,
}

/// Per-project data held by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectState {
    /// Project root.
    pub root: String,
    /// `bazel info workspace` (once known).
    pub workspace_root: Option<String>,
    /// Last `bazel info` of this session.
    pub info: Option<gd_bazel_cli::BazelInfo>,
    /// Loaded project view.
    pub view: Option<gd_projectview::LoadedView>,
    /// Target index (preloaded from `index-<h>.json`, updated by syncs).
    pub index: gd_index::TargetIndex,
    /// Repository mapping of the last sync.
    pub repo_mapping: gd_label::RepoMapping,
    /// Sync state.
    pub status: SyncStatus,
    /// The running job.
    pub active_job: Option<(super::JobId, JobKind)>,
    /// Directory of the BEP JSON files of this root's jobs (the plugin data dir, `""` until the first job with a BEP
    /// file ran); the `bep_dir` of `gd_runtest::configs::Prefs`.
    pub last_bep_dir: String,
    /// The last sync stopped at an in-IDE guard (outcome `TooLarge`, docs/DESIGN-v3-daemon.md §7.1); persisted in the
    /// root's meta and cleared by the next sync that passes the guards. While set: status
    /// [`crate::TooLarge::STATUS`], targets-view row [`crate::TooLarge::ROW`], no automatic sync on open.
    pub too_large: Option<crate::TooLarge>,
    /// The root is *large*: the plugin reported at least `Limits::large_build_files` BUILD files
    /// (`Engine::note_build_files`; the value is that count, persisted in the meta). Shown in the status tooltip; no
    /// automatic full sync (a quick sync on first open still runs and is guarded).
    pub large_build_files: Option<u32>,
}

impl ProjectState {
    /// A never-synced project with an empty index and an unknown repository mapping.
    pub fn new(root: &str) -> Self {
        Self {
            root: root.to_string(),
            workspace_root: None,
            info: None,
            view: None,
            index: gd_index::TargetIndex::default(),
            repo_mapping: gd_label::RepoMapping {
                mode: gd_label::RepoMode::Unknown,
                apparent_to_canonical: Default::default(),
                canonical_to_path: Default::default(),
                local_repos: Default::default(),
            },
            status: SyncStatus::NeverSynced,
            active_job: None,
            last_bep_dir: String::new(),
            too_large: None,
            large_build_files: None,
        }
    }

    /// The root is large or its last sync ended `TooLarge` (§7.4 "Large repo" condition).
    pub fn is_large(&self) -> bool {
        self.too_large.is_some() || self.large_build_files.is_some()
    }
}

/// Sync state of a project.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SyncStatus {
    /// No committed sync.
    NeverSynced,
    /// A sync is running.
    Syncing,
    /// Last sync committed at `at_ms`; `partial` = outcome was not `Complete`.
    Synced { at_ms: u64, partial: bool },
    /// Configuration or BUILD files changed since the last sync.
    OutOfDate,
    /// The last sync failed (message).
    Failed(String),
}

impl SyncStatus {
    /// Status-item text while no job runs (§4.6).
    pub fn status_text(&self) -> &'static str {
        match self {
            Self::NeverSynced => "Bazel: not synced",
            Self::Syncing => "Bazel: syncing",
            Self::Synced { partial: false, .. } => "Bazel: synced",
            Self::Synced { partial: true, .. } => "Bazel: synced (partial)",
            Self::OutOfDate => "Bazel: out of date",
            Self::Failed(_) => "Bazel: sync failed",
        }
    }
}
