//! `SdkHostIo`: `impl gd_engine::HostIo` over `openidea_plugin::host` (docs/DESIGN.md §3.4; 13c).
//!
//! | `HostIo` | SDK |
//! |---|---|
//! | `spawn` | `lossless: None` → `host::start` (tail mode); `Some(n)` → `host::start_stream` with `max_output_bytes = n`, `buffer_bytes = 4 MiB` |
//! | `poll` | `Child::poll(1 MiB)`; status `-1` → [`Exit::Killed`] |
//! | `kill` / `release` | `Child::kill` / drop the `Child` (frees one of the host's 8 slots) |
//! | project files | `Project::{read_file, write_file, exists, find_files}` of `host::project_of(root)` |
//! | external files | `host::fs::{read_file, stat}` (`Denied` without an `fs.read:` grant) |
//! | data dir | `host::fs::{plugin_dir, read_file, write_file}` with flat names |
//! | storage | `host::storage::{get, set}` |
//! | `trusted` | probe: a `start` refused because of Restricted Mode marks the root untrusted [U-5] |
//!
//! **Handles live between calls.** Every plugin call builds a fresh `SdkHostIo` (13b uses `SdkHostIo::default()`), so
//! the `Child` handles, the granted capabilities and the trust marks are kept in a per-instance registry
//! (`thread_local`; the wasm instance is single-threaded and native MockHost tests run one test per thread). A trap
//! rebuilds the instance and drops the registry together with every child (D12) — exactly what the host does.
//!
//! U-5 (code reading of `OI/crates/ide-plugin/src/wit_host.rs:2403-2414` and `ide-host/src/plugins/api.rs:1525-1542,
//! 3884-3906`): `process.start` checks the capability, the program pin and the handle count, but has no trust check of
//! its own; a `Denied` from it means "program pin changed / not approved", not Restricted Mode. Only errors whose text
//! names Restricted Mode or trust mark a root untrusted; WP14 verifies this at runtime.

use gd_engine::{Chunk, Exit, FIND_CAP, HostIo, IoError, ProcId, Spawn};
use openidea_plugin::host::{self, Child, Command, ProcessOptions};
use openidea_plugin::{Error, FileKind};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// Bytes read per stream and poll (the host's chunk cap).
pub const POLL_BYTES: u32 = 1 << 20;
/// Pipe buffer of lossless children (backpressure window, the host maximum).
pub const STREAM_BUFFER_BYTES: u32 = 4 << 20;
/// Host limit of process handles per plugin instance.
pub const MAX_HANDLES: usize = 8;

/// One live child.
struct Proc {
    root: String,
    child: Child,
}

/// A spawn as recorded for tests and diagnostics (program, argv after the program, root, lossless).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnRecord {
    /// Project root the process runs in.
    pub root: String,
    /// `bazel` / `bazelisk`.
    pub program: String,
    /// Arguments after the program.
    pub args: Vec<String>,
    /// `Spawn::lossless`.
    pub lossless: Option<u32>,
}

/// Process handles, capabilities and trust marks of this plugin instance.
#[derive(Default)]
struct Registry {
    next: ProcId,
    procs: BTreeMap<ProcId, Proc>,
    caps: BTreeSet<String>,
    untrusted: BTreeSet<String>,
    /// Every spawn of this instance, oldest first (bounded).
    spawns: Vec<SpawnRecord>,
}

/// Spawns remembered in [`spawn_log`].
const MAX_SPAWN_LOG: usize = 256;

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

fn with<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    REGISTRY.with(|r| f(&mut r.borrow_mut()))
}

/// Records the granted capabilities (from `Context::capabilities` at activate, and from the plugin state at every
/// later entry point) so that [`SdkHostIo::default`] answers `has_capability` anywhere.
pub fn set_capabilities(caps: &crate::state::CapSet) {
    with(|r| {
        if r.caps != caps.0 {
            r.caps.clone_from(&caps.0);
        }
    });
}

/// Live handles per root (diagnostics and tests).
pub fn live_handles() -> BTreeMap<String, usize> {
    with(|r| {
        let mut out: BTreeMap<String, usize> = BTreeMap::new();
        for p in r.procs.values() {
            *out.entry(p.root.clone()).or_default() += 1;
        }
        out
    })
}

/// The spawns of this instance, oldest first (at most the last 256).
pub fn spawn_log() -> Vec<SpawnRecord> {
    with(|r| r.spawns.clone())
}

/// Forgets the trust mark of a root (project closed; the next window of it probes again).
pub fn forget_root(root: &str) {
    with(|r| {
        r.untrusted.remove(root);
    });
}

/// Marks `root` untrusted when a host refusal names Restricted Mode (the same probe as `spawn`, for other process
/// calls such as `Project::run_process`).
pub fn note_refusal(root: &str, e: &Error) {
    if is_restricted(e) {
        with(|r| r.untrusted.insert(root.to_string()));
    }
}

/// Whether an error of `start` says that the project is in Restricted Mode (U-5).
fn is_restricted(e: &Error) -> bool {
    let text = match e {
        Error::Denied(m) | Error::Invalid(m) | Error::Failed(m) | Error::NotFound(m) => m.to_ascii_lowercase(),
        Error::Stale | Error::Cancelled => return false,
    };
    text.contains("restricted") || text.contains("not trusted") || text.contains("untrusted")
}

/// Suffix of the host's refusal for a missing file under an `fs.read` grant (`fs::stat`/`fs::read-file` answer
/// `invalid("<path>: no such file")`, `OI/crates/ide-plugin/src/sandbox.rs` `resolve`; the project-scoped calls map
/// the same text to `not-found` themselves).
const NO_SUCH_FILE: &str = ": no such file";

/// SDK error → engine error. A missing file outside the project is `NotFound` (see [`NO_SUCH_FILE`]).
pub fn io_error(e: Error) -> IoError {
    match e {
        Error::Denied(m) => IoError::Denied(m),
        Error::NotFound(m) => IoError::NotFound(m),
        Error::Invalid(m) if m.ends_with(NO_SUCH_FILE) => IoError::NotFound(m),
        Error::Invalid(m) => IoError::Invalid(m),
        Error::Cancelled => IoError::Cancelled,
        Error::Failed(m) => IoError::Failed(m),
        Error::Stale => IoError::Failed("the document changed in the meantime".to_string()),
    }
}

/// Wall-clock milliseconds since the Unix epoch (WASI clocks in the wasm build).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The project handle of a root.
fn project(root: &str) -> Result<host::Project, IoError> {
    host::project_of(root).ok_or_else(|| IoError::NotFound(format!("project {root} is not open")))
}

/// Project-relative form of a path the host returned (absolute) — `None` outside the root.
fn rel_of(root: &str, path: &str) -> Option<String> {
    let n = gd_core::paths::normalize(path);
    if !n.starts_with('/') && !is_drive_abs(&n) {
        return Some(n.trim_start_matches("./").to_string());
    }
    gd_core::paths::strip_root(root, &n).filter(|r| !r.is_empty()).map(str::to_string)
}

/// The absolute path of a project-relative path (`""`/`"."` = the root). Project calls take absolute paths inside the
/// root as well as relative ones; absolute ones are unambiguous when several projects are open.
fn abs_in(root: &str, rel: &str) -> String {
    let rel = rel.trim_start_matches("./");
    if rel.is_empty() || rel == "." {
        root.to_string()
    } else if rel.starts_with('/') || is_drive_abs(rel) {
        gd_core::paths::normalize(rel)
    } else {
        gd_core::paths::join(root, rel)
    }
}

fn is_drive_abs(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() > 2 && b.get(1) == Some(&b':') && matches!(b.get(2), Some(b'/' | b'\\'))
}

/// `impl gd_engine::HostIo` over the SDK. Cheap to construct; all state is in the instance registry.
#[derive(Default)]
pub struct SdkHostIo {}

impl SdkHostIo {
    /// An io that knows the plugin's capabilities.
    pub fn new(caps: &crate::state::CapSet) -> Self {
        set_capabilities(caps);
        Self {}
    }

    fn data_path(&mut self, name: &str) -> Result<String, IoError> {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
            return Err(IoError::Invalid(format!("data-dir names are flat: {name}")));
        }
        let dir = self.data_dir()?;
        Ok(gd_engine::persist::data_path(&dir, name))
    }
}

impl HostIo for SdkHostIo {
    fn now_ms(&self) -> u64 {
        now_ms()
    }

    fn has_capability(&self, cap: &str) -> bool {
        with(|r| r.caps.contains(cap))
    }

    fn trusted(&self, root: &str) -> bool {
        with(|r| !r.untrusted.contains(root))
    }

    fn spawn(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError> {
        if with(|r| r.procs.len()) >= MAX_HANDLES {
            return Err(IoError::Failed(format!("too many processes (the host allows {MAX_HANDLES})")));
        }
        let project = project(root)?;
        let mut cmd = Command::new(&s.program).args(&s.args);
        for (k, v) in &s.env {
            cmd = cmd.env(k, v);
        }
        let started = match s.lossless {
            None => host::start(&cmd, Some(&project)),
            Some(max) => host::start_stream(
                &cmd,
                Some(&project),
                Some(ProcessOptions { max_output_bytes: Some(max), buffer_bytes: Some(STREAM_BUFFER_BYTES) }),
            ),
        };
        let child = match started {
            Ok(c) => c,
            Err(e) => {
                note_refusal(root, &e);
                return Err(io_error(e));
            }
        };
        Ok(with(|r| {
            r.next = r.next.wrapping_add(1).max(1);
            while r.procs.contains_key(&r.next) {
                r.next = r.next.wrapping_add(1).max(1);
            }
            let id = r.next;
            r.procs.insert(id, Proc { root: root.to_string(), child });
            if r.spawns.len() >= MAX_SPAWN_LOG {
                r.spawns.remove(0);
            }
            r.spawns.push(SpawnRecord {
                root: root.to_string(),
                program: s.program.clone(),
                args: s.args.clone(),
                lossless: s.lossless,
            });
            id
        }))
    }

    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError> {
        with(|r| {
            let p = r.procs.get(&id).ok_or_else(|| IoError::NotFound(format!("process {id}")))?;
            let c = p.child.poll(POLL_BYTES).map_err(io_error)?;
            let exit = c.status.map(|s| if s == -1 { Exit::Killed } else { Exit::Code(s) });
            Ok(Chunk { stdout: c.stdout, stderr: c.stderr, exit })
        })
    }

    fn kill(&mut self, id: ProcId) -> Result<(), IoError> {
        with(|r| {
            let p = r.procs.get(&id).ok_or_else(|| IoError::NotFound(format!("process {id}")))?;
            p.child.kill().map_err(io_error)
        })
    }

    fn release(&mut self, id: ProcId) {
        // Dropping the `Child` releases the host handle (and ends the program if it still runs).
        let gone = with(|r| r.procs.remove(&id));
        drop(gone);
    }

    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError> {
        project(root)?.read_file(&abs_in(root, rel)).map_err(io_error)
    }

    fn project_exists(&mut self, root: &str, rel: &str) -> Result<bool, IoError> {
        project(root)?.exists(&abs_in(root, rel)).map_err(io_error)
    }

    fn write_project_file(&mut self, root: &str, rel: &str, text: &str) -> Result<(), IoError> {
        if !self.has_capability("project.write") {
            return Err(IoError::Denied("project.write".to_string()));
        }
        project(root)?.write_file(&abs_in(root, rel), text).map_err(io_error)
    }

    fn find_project_files(&mut self, root: &str, glob: &str, limit: u32) -> Result<Vec<String>, IoError> {
        let found = project(root)?.find_files(glob, limit.min(FIND_CAP)).map_err(io_error)?;
        Ok(found.iter().filter_map(|p| rel_of(root, p)).collect())
    }

    fn read_external(&mut self, abs: &str) -> Result<String, IoError> {
        host::fs::read_file(abs).map_err(io_error)
    }

    fn stat_external(&mut self, abs: &str) -> Result<Option<u64>, IoError> {
        match host::fs::stat(abs) {
            Ok(st) => Ok(Some(if st.kind == FileKind::File { st.size } else { 0 })),
            Err(e) => match io_error(e) {
                IoError::NotFound(_) => Ok(None),
                e => Err(e),
            },
        }
    }

    fn data_dir(&mut self) -> Result<String, IoError> {
        host::fs::plugin_dir().map(|d| crate::run::norm_root(&d)).map_err(io_error)
    }

    fn read_data(&mut self, name: &str) -> Result<Option<String>, IoError> {
        let path = self.data_path(name)?;
        match host::fs::read_file(&path) {
            Ok(t) => Ok(Some(t)),
            Err(Error::NotFound(_)) => Ok(None),
            Err(e) => Err(io_error(e)),
        }
    }

    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError> {
        let path = self.data_path(name)?;
        host::fs::write_file(&path, text).map_err(io_error)
    }

    fn storage_get(&mut self, key: &str) -> Option<String> {
        host::storage::get(key).ok().flatten()
    }

    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError> {
        host::storage::set(key, value).map_err(io_error)
    }
}

#[cfg(test)]
mod tests;
