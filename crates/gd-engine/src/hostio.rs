//! The host interface (WP11a). Implemented by the plugin (`SdkHostIo`, §3.4), `tools/gd-cli` (`StdHostIo`) and
//! [`crate::fake::FakeIo`].

use std::fmt;

/// Handle of a spawned process (one of the host's 8 slots until [`HostIo::release`]).
pub type ProcId = u32;

/// A process to start in the project root of the root passed to [`HostIo::spawn`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Spawn {
    /// Program name as granted (`bazel` / `bazelisk`, capability `process:<program>`).
    pub program: String,
    /// Arguments after the program (≤ 256, each ≤ 4096 bytes).
    pub args: Vec<String>,
    /// Extra environment variables (the host only allows **new** names).
    pub env: Vec<(String, String)>,
    /// `Some(max total bytes ≤ 128 MiB)`: `start_stream` with backpressure (query stdout); `None`:
    /// `host::start` tail mode (build stderr; data may be dropped).
    pub lossless: Option<u32>,
}

/// How a process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Exit {
    /// Exit status.
    Code(i32),
    /// Ended by a signal or [`HostIo::kill`] (host status `-1`).
    Killed,
}

/// Output of one [`HostIo::poll`]: at most 1 MiB per stream; `exit` only arrives with the final chunk, once both pipes
/// are drained.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Chunk {
    /// New stdout text.
    pub stdout: String,
    /// New stderr text.
    pub stderr: String,
    /// Set on the final chunk.
    pub exit: Option<Exit>,
}

/// Host errors (mirrors the SDK's `Error`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IoError {
    /// Missing capability, grant, pin mismatch or trust (message from the host).
    Denied(String),
    /// File or handle not found.
    NotFound(String),
    /// Invalid argument (e.g. path outside the root, file too large, Restricted Mode).
    Invalid(String),
    /// Any other failure (message from the host).
    Failed(String),
    /// The call was cancelled.
    Cancelled,
}

impl fmt::Display for IoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied(c) => write!(f, "permission denied: {c}"),
            Self::NotFound(m) => write!(f, "not found: {m}"),
            Self::Invalid(m) => write!(f, "invalid: {m}"),
            Self::Failed(m) => f.write_str(m),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

/// Every side effect of the engine goes through this trait (docs/DESIGN.md §2.4.13, §3.4). Roots are absolute project
/// roots; `rel` paths are project-relative with `/` separators; data-dir names are flat.
pub trait HostIo {
    /// Wall-clock milliseconds since the Unix epoch; the engine's only clock (time slicing, BEP polling, rate
    /// limiting, and `meta.last_sync_ms`, which is persisted and compared across sessions for "synced 5 min ago").
    /// The engine tolerates small backward steps (all differences saturate).
    fn now_ms(&self) -> u64;
    /// Whether a capability (`process:bazel`, `project.write`, `fs.read:<path>`, …) is granted.
    fn has_capability(&self, cap: &str) -> bool;
    /// Whether processes may run for this root (false in Restricted Mode).
    fn trusted(&self, root: &str) -> bool;
    /// Non-blocking; see [`Spawn::lossless`].
    fn spawn(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError>;
    /// Non-blocking, ≤ 1 MiB per stream.
    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError>;
    /// SIGKILL to the child's process group (the Bazel server survives and finishes the command, U-6).
    fn kill(&mut self, id: ProcId) -> Result<(), IoError>;
    /// Asks the process to stop gracefully (user cancel). The default is [`HostIo::kill`] (the plugin host has no
    /// signals). A native implementation sends SIGINT to the process group so the Bazel client tells the server to
    /// cancel the command (docs/DESIGN-v3-daemon.md §5.3.4, §5.9). The engine releases the handle right after this
    /// call without waiting for the exit: an implementation whose interrupt does not end the process at once must
    /// finish the job itself (escalate to SIGKILL after a grace period, reap the child).
    fn interrupt(&mut self, id: ProcId) -> Result<(), IoError> {
        self.kill(id)
    }
    /// Drop the handle (frees one of 8 slots).
    fn release(&mut self, id: ProcId);
    /// Reads a project file (strict UTF-8, ≤ 16 MiB; unsaved editor text wins).
    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError>;
    /// Whether a project file or directory exists.
    fn project_exists(&mut self, root: &str, rel: &str) -> Result<bool, IoError>;
    /// Needs `project.write`.
    fn write_project_file(&mut self, root: &str, rel: &str, text: &str) -> Result<(), IoError>;
    /// Host cap: at most 10 000 results (`MAX_FIND`, `OI/crates/ide-plugin/src/wit_host.rs:385`). A result of exactly
    /// [`FIND_CAP`] means "truncated": callers mark their data partial and fall back to lazy per-directory probes.
    fn find_project_files(&mut self, root: &str, glob: &str, limit: u32) -> Result<Vec<String>, IoError>;
    /// `fs.read` grant (Denied if none).
    fn read_external(&mut self, abs: &str) -> Result<String, IoError>;
    /// Size; Denied if no grant.
    fn stat_external(&mut self, abs: &str) -> Result<Option<u64>, IoError>;
    /// `fs::plugin_dir()`.
    fn data_dir(&mut self) -> Result<String, IoError>;
    /// Flat names only (no mkdir).
    fn read_data(&mut self, name: &str) -> Result<Option<String>, IoError>;
    /// Writes a data-dir file (flat name; atomic).
    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError>;
    /// Plugin storage value (`None` = absent).
    fn storage_get(&mut self, key: &str) -> Option<String>;
    /// Sets a plugin storage value.
    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError>;
}

/// Host cap of `find_project_files` results (`MAX_FIND`); a result of exactly this size means "truncated".
pub const FIND_CAP: u32 = 10_000;
