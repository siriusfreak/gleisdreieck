#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Engine request/effect/state types (WP11a).

/// Mirrors §3.9; **per root** (§3.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub program: String,
    pub sync_on_open: String,
    pub info_source: String,
    pub build_on_sync: bool,
    pub auto_sync: String,
    pub write_eclipse: bool,
    pub write_pyright: bool,
    pub test_output: String,
    pub extra_flags: Vec<String>,
    pub java_debug_port: u16,
    pub max_run_configs: usize,
    pub project_view_file: String,
    pub file_notes: bool,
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
        }
    }
}

pub type JobId = u64;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    QuickSync,
    Sync {
        build: bool,
    },
    SyncPatterns {
        patterns: Vec<String>,
        build: bool,
    },
    Build {
        patterns: Vec<String>,
        title: String,
    },
    /// Any other Bazel command run as a plugin job (Run Anything `query`, the `start_run` fallback `test`/`run`):
    /// argv verbatim after the program; output to `channel`; `diagnostics` = feed the stream parser (DiagSet::Build).
    /// Tool tag, UI flags and BEP are added by the engine only for `Build` and syncs.
    Command {
        args: Vec<String>,
        title: String,
        channel: String,
        diagnostics: bool,
    },
    Cancel(super::JobId),
    WriteModel,
    ApplyIdeSettings,
    AddGitignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct UiAction {
    pub label: String,
    pub command: String,
    pub arg: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub enum DiagSet {
    Sync,
    Build,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FileDiags {
    /// Absolute.
    pub path: String,
    pub diags: Vec<gd_bep::diagnostics::BuildDiag>,
}

/// Effect and all its parts derive `Serialize`: goldens compare serialised JSONL text (no Deserialize needed).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum Effect {
    Notify {
        root: Option<String>,
        level: Level,
        title: String,
        body: String,
        actions: Vec<UiAction>,
    },
    /// State is in the text; SDK StatusItem has no busy/error.
    Status {
        root: String,
        text: String,
        tooltip: String,
    },
    Output {
        /// `"Bazel"` | `"Bazel Build"`.
        channel: &'static str,
        text: String,
    },
    Diagnostics {
        root: String,
        set: DiagSet,
        files: Vec<FileDiags>,
        replace: bool,
    },
    IndexChanged {
        root: String,
    },
    RunConfigsChanged {
        root: String,
    },
    FileNotes {
        root: String,
        /// Absolute.
        unsynced: Vec<String>,
    },
    JobFinished {
        root: String,
        job: super::JobId,
        kind: JobKind,
        ok: bool,
    },
}

/// Per root. `next_tick_ms`: None = no timer needed for this root; 250 while lossless output is pending (drain).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tick {
    pub effects: Vec<Effect>,
    pub next_tick_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectState {
    pub root: String,
    pub workspace_root: Option<String>,
    pub info: Option<gd_bazel_cli::BazelInfo>,
    pub view: Option<gd_projectview::LoadedView>,
    pub index: gd_index::TargetIndex,
    pub repo_mapping: gd_label::RepoMapping,
    pub status: SyncStatus,
    pub active_job: Option<(super::JobId, JobKind)>,
    pub last_bep_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SyncStatus {
    NeverSynced,
    Syncing,
    Synced { at_ms: u64, partial: bool },
    OutOfDate,
    Failed(String),
}
