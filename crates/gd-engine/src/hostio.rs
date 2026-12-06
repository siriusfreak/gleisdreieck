#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! The host interface (WP11a). Implemented by the plugin (`SdkHostIo`, §3.4), `tools/gd-cli` (`StdHostIo`) and
//! [`crate::fake::FakeIo`].

use std::fmt;

pub type ProcId = u32;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Spawn {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// `Some(max total bytes ≤ 128 MiB)`: `start_stream` with backpressure (query stdout); `None`:
    /// `host::start` tail mode (build stderr; data may be dropped).
    pub lossless: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Exit {
    Code(i32),
    Killed,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Chunk {
    pub stdout: String,
    pub stderr: String,
    pub exit: Option<Exit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IoError {
    Denied(String),
    NotFound(String),
    Invalid(String),
    Failed(String),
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

pub trait HostIo {
    fn now_ms(&self) -> u64;
    fn has_capability(&self, cap: &str) -> bool;
    fn trusted(&self, root: &str) -> bool;
    /// Non-blocking; see [`Spawn::lossless`].
    fn spawn(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError>;
    /// Non-blocking, ≤ 1 MiB per stream.
    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError>;
    fn kill(&mut self, id: ProcId) -> Result<(), IoError>;
    /// Drop the handle (frees one of 8 slots).
    fn release(&mut self, id: ProcId);
    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError>;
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
    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError>;
    fn storage_get(&mut self, key: &str) -> Option<String>;
    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError>;
}

pub const FIND_CAP: u32 = 10_000;
