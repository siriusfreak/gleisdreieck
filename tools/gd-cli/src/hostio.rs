//! `StdHostIo`: the native [`HostIo`] of `gd-cli` (docs/DESIGN.md §2.4.14). `std::process` children with one reader
//! thread per pipe feeding the buffers that [`HostIo::poll`] drains, `std::fs` for project, external and data files,
//! and a JSON file for plugin storage.
//!
//! It models the OpenIDEA host where the engine can observe a difference (verify-process-fs.md): capability checks
//! (`process:<program>`, `project.write`, `fs.read:<path>` grants; the data dir is always readable), ≤ 1 MiB per
//! stream per poll on UTF-8 boundaries, tail mode keeping only the last 1 MiB unread per stream, the lossless output
//! cap (the child is killed and later polls fail), the 8-handle limit (exited but unreleased handles count), the exit
//! delivered only after both pipes are drained, kill = SIGKILL to the child's process group (the Bazel server is not
//! in that group and survives, U-6), the 16 MiB file-read limit, flat data-dir names and the 10 000-result cap of
//! `find_project_files`.
//!
//! Optional recording ([`StdHostIo::set_recording`]): every process run is kept with timestamped output events, its
//! exit, the files it produced (`--build_event_json_file`, `--script_path`), and every external file the engine read
//! afterwards — the raw material of `gd-cli record` (stage-2 FakeIo transcripts, §6.7).

use gd_engine::gd_core;
use gd_engine::{Chunk, Exit, FIND_CAP, HostIo, IoError, ProcId, Spawn};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Per-stream bytes returned by one poll (host `min(max_bytes, 1 MiB)`).
pub const POLL_BYTES: usize = 1 << 20;
/// Tail mode keeps this much unread output per stream.
pub const TAIL_BYTES: usize = 1 << 20;
/// Host process-handle limit (exited but unreleased handles count).
pub const MAX_HANDLES: usize = 8;
/// Host read limit for project and external files.
pub const MAX_READ_BYTES: u64 = 16 << 20;
/// Host argv limits (verify-process-fs §0).
const MAX_ARGS: usize = 256;
const MAX_ARG_BYTES: usize = 4096;
/// Entries one `find_project_files` walk visits at most (the host's `MAX_WALK` bound).
const MAX_WALK: usize = 200_000;
/// Flags whose value names a file the process writes (recorded as `from_arg` writes).
pub const OUTPUT_FLAGS: &[&str] = &["--build_event_json_file", "--script_path"];

/// Locks a mutex, recovering the data of a poisoned one (a reader thread cannot leave it inconsistent).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Wall-clock milliseconds since the Unix epoch.
pub fn wall_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)).unwrap_or(0)
}

/// Output of one pipe, shared between its reader thread and `poll`.
#[derive(Debug, Default)]
struct StreamBuf {
    /// Unread bytes.
    data: Vec<u8>,
    /// Bytes produced so far.
    total: u64,
    /// Bytes dropped by tail mode.
    dropped: u64,
    /// The pipe reached EOF (or failed).
    eof: bool,
    /// Milliseconds after the spawn at which EOF was seen (≈ the exit of a process that does not leak its pipes).
    eof_at: Option<u64>,
}

/// One output event of a recorded run: (ms since spawn, stderr?, bytes).
pub type OutputEvent = (u64, bool, Vec<u8>);

#[derive(Debug)]
struct Pipe {
    buf: Mutex<StreamBuf>,
    tail: bool,
    started: Instant,
    events: Option<Arc<Mutex<Vec<OutputEvent>>>>,
    is_err: bool,
}

impl Pipe {
    fn push(&self, bytes: &[u8]) {
        if let Some(ev) = &self.events {
            let at = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            lock(ev).push((at, self.is_err, bytes.to_vec()));
        }
        let mut b = lock(&self.buf);
        b.total = b.total.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        b.data.extend_from_slice(bytes);
        if self.tail && b.data.len() > TAIL_BYTES {
            let drop = b.data.len() - TAIL_BYTES;
            b.data.drain(..drop);
            b.dropped = b.dropped.saturating_add(u64::try_from(drop).unwrap_or(u64::MAX));
        }
    }

    fn finish(&self) {
        let at = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut b = lock(&self.buf);
        b.eof = true;
        b.eof_at = Some(at);
    }
}

fn spawn_reader(mut r: impl Read + Send + 'static, pipe: Arc<Pipe>) {
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 << 10];
        loop {
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => pipe.push(buf.get(..n).unwrap_or_default()),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        pipe.finish();
    });
}

/// Takes at most `max` bytes from the front of `data` as text, cut on a UTF-8 boundary. An incomplete trailing
/// sequence stays in `data` until more bytes (or EOF) arrive, even when invalid bytes precede it; invalid bytes become
/// U+FFFD.
fn take_text(data: &mut Vec<u8>, max: usize, eof: bool) -> String {
    let n = data.len().min(max);
    let head = data.get(..n).unwrap_or_default();
    let cut = if eof && n == data.len() { n } else { n - incomplete_tail(head) };
    let text = String::from_utf8_lossy(data.get(..cut).unwrap_or_default()).into_owned();
    data.drain(..cut);
    text
}

/// Length of a UTF-8 sequence at the end of `b` that more bytes could still complete (0 when `b` ends on a boundary).
pub(crate) fn incomplete_tail(b: &[u8]) -> usize {
    for back in 1..=b.len().min(3) {
        let Some(&c) = b.get(b.len() - back) else { break };
        if c & 0xC0 == 0x80 {
            continue; // continuation byte: its lead byte is further back
        }
        let need = match c {
            0xF0.. => 4,
            0xE0.. => 3,
            0xC0.. => 2,
            _ => 1,
        };
        return if need > back { back } else { 0 };
    }
    0
}

/// SIGKILL to the child's whole process group (it was spawned as a group leader; a bazelisk wrapper's Bazel client is
/// in the group, the Bazel server is not, U-6), then to the child itself.
fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// A finished (or killed) process run, kept when recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRun {
    /// Program name as requested (`bazel`).
    pub program: String,
    /// Arguments after the program (without the host's own startup options).
    pub args: Vec<String>,
    /// Output events in arrival order.
    pub events: Vec<OutputEvent>,
    /// How the run ended.
    pub exit: Exit,
    /// Milliseconds from the spawn to the exit (the later EOF of both pipes, else the moment the exit was seen).
    pub duration_ms: u64,
    /// Wall clock at spawn and at the exit.
    pub started_ms: u64,
    pub ended_ms: u64,
    /// `(flag, path, content)` of the files named by [`OUTPUT_FLAGS`] that existed at the exit.
    pub outputs: Vec<(String, String, String)>,
}

/// An external file the engine read (recording).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalRead {
    /// Absolute path as requested.
    pub abs: String,
    /// Content.
    pub text: String,
    /// Wall clock of the read.
    pub at_ms: u64,
}

#[derive(Debug)]
struct Proc {
    child: Child,
    out: Arc<Pipe>,
    err: Arc<Pipe>,
    lossless: Option<u32>,
    status: Option<Exit>,
    killed: bool,
    failed: Option<String>,
    delivered: bool,
    started: Instant,
    started_ms: u64,
    program: String,
    args: Vec<String>,
    events: Option<Arc<Mutex<Vec<OutputEvent>>>>,
}

/// How children get their environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvMode {
    /// The `gd-cli` environment plus the spawn's variables.
    Inherit,
    /// Only these variables plus the spawn's (recording: BEP copies the client environment).
    Clean(Vec<(String, String)>),
}

/// The native host (see the module docs).
#[derive(Debug)]
pub struct StdHostIo {
    caps: BTreeSet<String>,
    trusted: bool,
    programs: BTreeMap<String, String>,
    startup: Vec<String>,
    env: EnvMode,
    data_dir: PathBuf,
    storage_path: PathBuf,
    storage: BTreeMap<String, String>,
    procs: BTreeMap<ProcId, Proc>,
    next_id: ProcId,
    recording: bool,
    runs: Vec<RecordedRun>,
    reads: Vec<ExternalRead>,
    project_writes: Vec<String>,
    spawned: Vec<Vec<String>>,
    dropped: u64,
}

impl StdHostIo {
    /// A host whose data dir is `<state>/data` and whose storage file is `<state>/storage.json` (both created; an
    /// existing storage file is loaded). Capabilities: `project.read`, `project.write`, `events`, `storage`,
    /// `process:bazel`, `fs.read:/`; every root trusted; `bazel` runs `bazel` from `PATH`.
    pub fn new(state: &Path) -> Result<Self, String> {
        let data_dir = state.join("data");
        std::fs::create_dir_all(&data_dir).map_err(|e| format!("{}: {e}", data_dir.display()))?;
        let storage_path = state.join("storage.json");
        let storage = match std::fs::read_to_string(&storage_path) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", storage_path.display()))?,
            Err(_) => BTreeMap::new(),
        };
        let caps = ["project.read", "project.write", "events", "storage", "process:bazel", "fs.read:/"];
        Ok(Self {
            caps: caps.iter().map(|c| c.to_string()).collect(),
            trusted: true,
            programs: BTreeMap::from([("bazel".to_string(), "bazel".to_string())]),
            startup: Vec::new(),
            env: EnvMode::Inherit,
            data_dir,
            storage_path,
            storage,
            procs: BTreeMap::new(),
            next_id: 0,
            recording: false,
            runs: Vec::new(),
            reads: Vec::new(),
            project_writes: Vec::new(),
            spawned: Vec::new(),
            dropped: 0,
        })
    }

    /// Grants a capability (`process:bazelisk`, `fs.read:/some/dir`, …).
    pub fn grant(&mut self, cap: &str) {
        self.caps.insert(cap.to_string());
    }

    /// Revokes a capability; `fs.read` revokes every `fs.read:` grant.
    pub fn revoke(&mut self, cap: &str) {
        if cap == "fs.read" {
            self.caps.retain(|c| !c.starts_with("fs.read:"));
        } else {
            self.caps.remove(cap);
        }
    }

    /// The granted capabilities.
    pub fn capabilities(&self) -> Vec<String> {
        self.caps.iter().cloned().collect()
    }

    /// Restricted Mode toggle.
    pub fn set_trusted(&mut self, trusted: bool) {
        self.trusted = trusted;
    }

    /// The executable run for program `name` (`bazel` / `bazelisk`).
    pub fn set_program(&mut self, name: &str, path: &str) {
        self.programs.insert(name.to_string(), path.to_string());
    }

    /// Startup options put before the engine's argv (not visible to the engine nor recorded).
    pub fn set_startup(&mut self, opts: Vec<String>) {
        self.startup = opts;
    }

    /// Child environment.
    pub fn set_env(&mut self, env: EnvMode) {
        self.env = env;
    }

    /// Keep [`RecordedRun`]s and [`ExternalRead`]s.
    pub fn set_recording(&mut self, on: bool) {
        self.recording = on;
    }

    /// Recorded runs (in exit order).
    pub fn runs(&self) -> &[RecordedRun] {
        &self.runs
    }

    /// Recorded external reads (in order).
    pub fn reads(&self) -> &[ExternalRead] {
        &self.reads
    }

    /// Project-relative paths written through `write_project_file`, in order (repeats kept).
    pub fn project_writes(&self) -> &[String] {
        &self.project_writes
    }

    /// Every spawned argv (after the program, without startup options).
    pub fn spawned(&self) -> &[Vec<String>] {
        &self.spawned
    }

    /// Handles not released yet.
    pub fn live_handles(&self) -> usize {
        self.procs.len()
    }

    /// Bytes dropped by tail mode (released handles included).
    pub fn dropped_bytes(&self) -> u64 {
        self.dropped
    }

    /// The data dir.
    pub fn data_path(&self) -> &Path {
        &self.data_dir
    }

    /// Kills and releases every process (end of a `gd-cli` command).
    pub fn shutdown(&mut self) {
        let ids: Vec<ProcId> = self.procs.keys().copied().collect();
        for id in ids {
            let _ = self.kill(id);
            self.release(id);
        }
    }

    fn fs_read_granted(&self, abs: &str) -> bool {
        let data = self.data_dir.to_string_lossy();
        gd_core::paths::is_within(&data, abs)
            || self
                .caps
                .iter()
                .filter_map(|c| c.strip_prefix("fs.read:"))
                .any(|g| g == "/" || gd_core::paths::is_within(g, abs))
    }

    fn data_file(&self, name: &str) -> Result<PathBuf, IoError> {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
            return Err(IoError::Invalid(format!("data-dir names are flat: {name}")));
        }
        Ok(self.data_dir.join(name))
    }

    fn save_storage(&self) -> Result<(), IoError> {
        let text = serde_json::to_string_pretty(&self.storage).map_err(|e| IoError::Failed(e.to_string()))?;
        write_atomic(&self.storage_path, &text)
    }

    /// Collects the exit of a process whose pipes are drained (recording: keeps the run).
    fn finish_proc(&mut self, id: ProcId) -> Option<Exit> {
        let recording = self.recording;
        let p = self.procs.get_mut(&id)?;
        let status = match p.status {
            Some(s) => s,
            None => {
                let s = match p.child.try_wait() {
                    Ok(Some(st)) => match st.code() {
                        Some(c) if !p.killed => Exit::Code(c),
                        _ => Exit::Killed,
                    },
                    Ok(None) => return None,
                    Err(_) => Exit::Killed,
                };
                p.status = Some(s);
                s
            }
        };
        if !p.delivered {
            p.delivered = true;
            if recording {
                let events = p.events.as_ref().map(|e| std::mem::take(&mut *lock(e))).unwrap_or_default();
                let outputs = if status == Exit::Killed { Vec::new() } else { output_files(&p.args) };
                let seen = u64::try_from(p.started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let eof = lock(&p.out.buf).eof_at.max(lock(&p.err.buf).eof_at);
                let duration_ms = eof.unwrap_or(seen).max(events.last().map_or(0, |e| e.0));
                self.runs.push(RecordedRun {
                    program: p.program.clone(),
                    args: p.args.clone(),
                    events,
                    exit: status,
                    duration_ms,
                    started_ms: p.started_ms,
                    ended_ms: wall_ms(),
                    outputs,
                });
            }
        }
        Some(status)
    }
}

/// `(flag, path, content)` of the [`OUTPUT_FLAGS`] files named in `args` that exist.
fn output_files(args: &[String]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for flag in OUTPUT_FLAGS {
        if let Some(path) = flag_value(args, flag)
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            out.push((flag.to_string(), path, text));
        }
    }
    out
}

/// Value of `--flag=<v>` or `--flag <v>` in `args`.
pub fn flag_value(args: &[String], flag: &str) -> Option<String> {
    let eq = format!("{flag}=");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(v) = a.strip_prefix(eq.as_str()) {
            return Some(v.to_string());
        }
        if a == flag {
            return it.next().cloned();
        }
    }
    None
}

/// Writes `text` to `path` through a temporary file in the same directory (atomic rename).
pub fn write_atomic(path: &Path, text: &str) -> Result<(), IoError> {
    let dir = path.parent().ok_or_else(|| IoError::Invalid(format!("{}: no parent", path.display())))?;
    std::fs::create_dir_all(dir).map_err(|e| IoError::Failed(format!("{}: {e}", dir.display())))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.gd-tmp-{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| IoError::Failed(format!("{}: {e}", tmp.display())))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        IoError::Failed(format!("{}: {e}", path.display()))
    })
}

/// `root/rel` for a project-relative path; `rel` must stay inside the root.
fn project_path(root: &str, rel: &str) -> Result<PathBuf, IoError> {
    let p = Path::new(rel);
    if rel.is_empty()
        || p.is_absolute()
        || p.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(IoError::Invalid(format!("{rel}: path outside the project root")));
    }
    Ok(Path::new(root).join(p))
}

fn io_error(path: &str, e: &std::io::Error) -> IoError {
    match e.kind() {
        std::io::ErrorKind::NotFound => IoError::NotFound(format!("{path}: no such file")),
        std::io::ErrorKind::PermissionDenied => IoError::Denied(format!("{path}: {e}")),
        _ => IoError::Failed(format!("{path}: {e}")),
    }
}

/// Reads a UTF-8 text file of at most [`MAX_READ_BYTES`].
fn read_text(path: &Path, shown: &str) -> Result<String, IoError> {
    let meta = std::fs::metadata(path).map_err(|e| io_error(shown, &e))?;
    if meta.is_dir() {
        return Err(IoError::Invalid(format!("{shown}: is a directory")));
    }
    if meta.len() > MAX_READ_BYTES {
        return Err(IoError::Invalid(format!("{shown}: larger than {} MiB", MAX_READ_BYTES >> 20)));
    }
    let bytes = std::fs::read(path).map_err(|e| io_error(shown, &e))?;
    String::from_utf8(bytes).map_err(|_| IoError::Invalid(format!("{shown}: not UTF-8 text")))
}

/// Glob over `/`-separated relative paths: `**` = any number of segments, `*` / `?` within a segment,
/// `{a,b}` alternatives (the subset of the host's `globset` syntax that plugins use).
pub fn glob_match(glob: &str, path: &str) -> bool {
    if let Some(open) = glob.find('{')
        && let Some(close) = glob.get(open..).and_then(|t| t.find('}')).map(|c| c + open)
    {
        let (head, inner, tail) = (
            glob.get(..open).unwrap_or(""),
            glob.get(open + 1..close).unwrap_or(""),
            glob.get(close + 1..).unwrap_or(""),
        );
        return inner.split(',').any(|alt| glob_match(&format!("{head}{alt}{tail}"), path));
    }
    let g: Vec<&str> = glob.split('/').collect();
    let p: Vec<&str> = path.split('/').collect();
    match_segments(&g, &p)
}

fn match_segments(g: &[&str], p: &[&str]) -> bool {
    match g.split_first() {
        None => p.is_empty(),
        Some((&"**", rest)) => (0..=p.len()).any(|i| p.get(i..).is_some_and(|tail| match_segments(rest, tail))),
        Some((first, rest)) => match p.split_first() {
            Some((seg, ptail)) => match_segment(first.as_bytes(), seg.as_bytes()) && match_segments(rest, ptail),
            None => false,
        },
    }
}

fn match_segment(g: &[u8], s: &[u8]) -> bool {
    match g.split_first() {
        None => s.is_empty(),
        Some((b'*', rest)) => (0..=s.len()).any(|i| s.get(i..).is_some_and(|tail| match_segment(rest, tail))),
        Some((b'?', rest)) => s.split_first().is_some_and(|(_, t)| match_segment(rest, t)),
        Some((c, rest)) => s.split_first().is_some_and(|(d, t)| c == d && match_segment(rest, t)),
    }
}

/// Files below `root` (symlinks not followed, `.git` skipped), relative with `/`, sorted, matching `glob`.
fn walk_matches(root: &Path, glob: &str, limit: usize) -> Vec<String> {
    walk_matches_bounded(root, glob, limit, MAX_WALK)
}

/// [`walk_matches`] visiting at most `max_walk` entries; the result never exceeds `limit` either way.
fn walk_matches_bounded(root: &Path, glob: &str, limit: usize, max_walk: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries.into_iter().rev() {
            visited += 1;
            if visited > max_walk {
                out.sort();
                out.truncate(limit);
                return out;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if e.file_name() != ".git" {
                    stack.push(e.path());
                }
            } else if ft.is_file()
                && let Ok(rel) = e.path().strip_prefix(root)
            {
                let rel = rel.to_string_lossy().replace('\\', "/");
                if glob_match(glob, &rel) {
                    out.push(rel);
                }
            }
        }
    }
    out.sort();
    out.truncate(limit);
    out
}

impl HostIo for StdHostIo {
    fn now_ms(&self) -> u64 {
        wall_ms()
    }

    fn has_capability(&self, cap: &str) -> bool {
        self.caps.contains(cap)
    }

    fn trusted(&self, _root: &str) -> bool {
        self.trusted
    }

    fn spawn(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError> {
        if !self.trusted {
            return Err(IoError::Invalid("Restricted Mode: processes are disabled for this project".into()));
        }
        let cap = format!("process:{}", s.program);
        if !self.has_capability(&cap) {
            return Err(IoError::Denied(cap));
        }
        if self.procs.len() >= MAX_HANDLES {
            return Err(IoError::Failed(format!("too many processes (limit {MAX_HANDLES})")));
        }
        if s.args.len() > MAX_ARGS {
            return Err(IoError::Invalid(format!("too many arguments ({} > {MAX_ARGS})", s.args.len())));
        }
        if let Some(a) = s.args.iter().find(|a| a.len() > MAX_ARG_BYTES) {
            return Err(IoError::Invalid(format!("argument longer than {MAX_ARG_BYTES} bytes ({})", a.len())));
        }
        let exe = self.programs.get(&s.program).cloned().unwrap_or_else(|| s.program.clone());
        let mut cmd = Command::new(&exe);
        cmd.args(&self.startup).args(&s.args).current_dir(root);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let EnvMode::Clean(vars) = &self.env {
            cmd.env_clear();
            cmd.envs(vars.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        }
        cmd.envs(s.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => IoError::NotFound(format!("{exe}: program not found")),
            _ => IoError::Failed(format!("{exe}: {e}")),
        })?;
        let started = Instant::now();
        let events = self.recording.then(|| Arc::new(Mutex::new(Vec::new())));
        let tail = s.lossless.is_none();
        let mk = |is_err: bool| Arc::new(Pipe { buf: Mutex::default(), tail, started, events: events.clone(), is_err });
        let (out, err) = (mk(false), mk(true));
        match child.stdout.take() {
            Some(r) => spawn_reader(r, out.clone()),
            None => out.finish(),
        }
        match child.stderr.take() {
            Some(r) => spawn_reader(r, err.clone()),
            None => err.finish(),
        }
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.spawned.push(s.args.clone());
        self.procs.insert(
            id,
            Proc {
                child,
                out,
                err,
                lossless: s.lossless,
                status: None,
                killed: false,
                failed: None,
                delivered: false,
                started,
                started_ms: wall_ms(),
                program: s.program.clone(),
                args: s.args.clone(),
                events,
            },
        );
        Ok(id)
    }

    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError> {
        let over_cap = {
            let p = self.procs.get_mut(&id).ok_or_else(|| IoError::NotFound(format!("process {id}")))?;
            if let Some(msg) = &p.failed {
                return Err(IoError::Failed(msg.clone()));
            }
            match p.lossless {
                Some(cap) => {
                    let (o, e) = (lock(&p.out.buf).total, lock(&p.err.buf).total);
                    (o > u64::from(cap) || e > u64::from(cap)).then(|| {
                        let which = if o > u64::from(cap) { "stdout" } else { "stderr" };
                        format!("process {which} exceeded {} MiB limit", cap >> 20)
                    })
                }
                None => None,
            }
        };
        if let Some(msg) = over_cap {
            let _ = self.kill(id);
            if let Some(p) = self.procs.get_mut(&id) {
                p.failed = Some(msg.clone());
            }
            return Err(IoError::Failed(msg));
        }
        let (stdout, stderr, drained) = {
            let p = self.procs.get_mut(&id).ok_or_else(|| IoError::NotFound(format!("process {id}")))?;
            let mut o = lock(&p.out.buf);
            let mut e = lock(&p.err.buf);
            let (o_eof, e_eof) = (o.eof, e.eof);
            let stdout = take_text(&mut o.data, POLL_BYTES, o_eof);
            let stderr = take_text(&mut e.data, POLL_BYTES, e_eof);
            (stdout, stderr, o.eof && e.eof && o.data.is_empty() && e.data.is_empty())
        };
        let exit = if drained { self.finish_proc(id) } else { None };
        Ok(Chunk { stdout, stderr, exit })
    }

    fn kill(&mut self, id: ProcId) -> Result<(), IoError> {
        let p = self.procs.get_mut(&id).ok_or_else(|| IoError::NotFound(format!("process {id}")))?;
        if p.status.is_none() && matches!(p.child.try_wait(), Ok(None)) {
            p.killed = true;
            kill_group(&mut p.child);
        }
        Ok(())
    }

    fn release(&mut self, id: ProcId) {
        let Some(mut p) = self.procs.remove(&id) else { return };
        self.dropped = self.dropped.saturating_add(lock(&p.out.buf).dropped).saturating_add(lock(&p.err.buf).dropped);
        if p.status.is_none() && matches!(p.child.try_wait(), Ok(None)) {
            // The host drops the handle; a native child must not outlive gd-cli unnoticed: kill its whole group (a
            // bazelisk wrapper's Bazel client included, as `kill` does) and reap it.
            kill_group(&mut p.child);
        }
        let _ = p.child.wait();
    }

    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError> {
        let path = project_path(root, rel)?;
        read_text(&path, &gd_core::paths::join(root, rel))
    }

    fn project_exists(&mut self, root: &str, rel: &str) -> Result<bool, IoError> {
        if rel.is_empty() || rel == "." {
            return Ok(Path::new(root).exists());
        }
        let path = project_path(root, rel)?;
        Ok(std::fs::symlink_metadata(path).is_ok())
    }

    fn write_project_file(&mut self, root: &str, rel: &str, text: &str) -> Result<(), IoError> {
        if !self.has_capability("project.write") {
            return Err(IoError::Denied("project.write".into()));
        }
        let path = project_path(root, rel)?;
        write_atomic(&path, text)?;
        self.project_writes.push(rel.to_string());
        Ok(())
    }

    fn find_project_files(&mut self, root: &str, glob: &str, limit: u32) -> Result<Vec<String>, IoError> {
        let cap = usize::try_from(limit.min(FIND_CAP)).unwrap_or(usize::MAX);
        if glob.is_empty() {
            return Err(IoError::Invalid("empty glob".into()));
        }
        Ok(walk_matches(Path::new(root), glob, cap))
    }

    fn read_external(&mut self, abs: &str) -> Result<String, IoError> {
        if !self.fs_read_granted(abs) {
            return Err(IoError::Denied(format!("fs.read:{abs}")));
        }
        let text = read_text(Path::new(abs), abs)?;
        if self.recording && !gd_core::paths::is_within(&self.data_dir.to_string_lossy(), abs) {
            // A file only stat'ed so far was recorded as empty (see `stat_external`): give it its content.
            if let Some(r) = self.reads.iter_mut().find(|r| r.abs == abs && r.text.is_empty()) {
                r.text.clone_from(&text);
            } else {
                self.reads.push(ExternalRead { abs: abs.to_string(), text: text.clone(), at_ms: wall_ms() });
            }
        }
        Ok(text)
    }

    fn stat_external(&mut self, abs: &str) -> Result<Option<u64>, IoError> {
        if !self.fs_read_granted(abs) {
            return Err(IoError::Denied(format!("fs.read:{abs}")));
        }
        match std::fs::metadata(abs) {
            Ok(m) => {
                // Replay must see the same existence answer (e.g. S10's library-jar check): record an existing file
                // outside the data dir as an empty external file (its content is filled in if it is read later).
                if self.recording
                    && m.is_file()
                    && !gd_core::paths::is_within(&self.data_dir.to_string_lossy(), abs)
                    && !self.reads.iter().any(|r| r.abs == abs)
                {
                    self.reads.push(ExternalRead { abs: abs.to_string(), text: String::new(), at_ms: wall_ms() });
                }
                Ok(Some(m.len()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_error(abs, &e)),
        }
    }

    fn data_dir(&mut self) -> Result<String, IoError> {
        Ok(self.data_dir.to_string_lossy().into_owned())
    }

    fn read_data(&mut self, name: &str) -> Result<Option<String>, IoError> {
        let path = self.data_file(name)?;
        match read_text(&path, name) {
            Ok(t) => Ok(Some(t)),
            Err(IoError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError> {
        let path = self.data_file(name)?;
        write_atomic(&path, text)
    }

    fn storage_get(&mut self, key: &str) -> Option<String> {
        self.storage.get(key).cloned()
    }

    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError> {
        self.storage.insert(key.to_string(), value.to_string());
        self.save_storage()
    }
}

impl Drop for StdHostIo {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gd-cli-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sh(io: &mut StdHostIo, root: &Path, script: &str, lossless: Option<u32>) -> Result<ProcId, IoError> {
        io.grant("process:sh");
        io.set_program("sh", "/bin/sh");
        let s = Spawn { program: "sh".into(), args: vec!["-c".into(), script.into()], env: Vec::new(), lossless };
        io.spawn(&root.to_string_lossy(), &s)
    }

    fn drain(io: &mut StdHostIo, id: ProcId) -> (String, String, Exit) {
        let (mut o, mut e) = (String::new(), String::new());
        for _ in 0..2000 {
            match io.poll(id) {
                Ok(c) => {
                    o.push_str(&c.stdout);
                    e.push_str(&c.stderr);
                    if let Some(x) = c.exit {
                        return (o, e, x);
                    }
                }
                Err(err) => panic!("poll: {err}"),
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("no exit");
    }

    #[test]
    fn take_text_cuts_on_utf8_boundaries() {
        let mut d = "aé".as_bytes().to_vec();
        d.pop(); // incomplete é
        assert_eq!(take_text(&mut d, 10, false), "a");
        assert_eq!(d.len(), 1);
        d.push(0xA9);
        assert_eq!(take_text(&mut d, 10, false), "é");
        let mut d = "ééé".as_bytes().to_vec();
        assert_eq!(take_text(&mut d, 3, false), "é", "max inside a char → shorter cut");
        let mut d = vec![b'x', 0xff, b'y'];
        assert_eq!(take_text(&mut d, 10, false), "x\u{fffd}y");
        let mut d = vec![0xff, b'a', 0xe2, 0x82];
        assert_eq!(take_text(&mut d, 10, false), "\u{fffd}a", "invalid byte before an incomplete sequence");
        d.push(0xac);
        assert_eq!(take_text(&mut d, 10, false), "€");
        let mut d = vec![0xc3];
        assert_eq!(take_text(&mut d, 10, false), "", "lone lead byte waits");
        assert_eq!(take_text(&mut d, 10, true), "\u{fffd}", "…until EOF");
        assert!(d.is_empty());
    }

    #[test]
    fn glob_subset() {
        assert!(glob_match("**/BUILD", "BUILD"));
        assert!(glob_match("**/BUILD", "a/b/BUILD"));
        assert!(!glob_match("**/BUILD", "a/BUILD.bazel"));
        assert!(glob_match("a/**/BUILD*", "a/x/BUILD.bazel"));
        assert!(!glob_match("a/**/BUILD", "b/BUILD"));
        assert!(glob_match("*.{java,kt}", "X.kt"));
        assert!(!glob_match("*.java", "a/X.java"), "`*` stays within a segment");
        assert!(glob_match("?.txt", "a.txt"));
    }

    #[test]
    fn process_output_exit_and_release() {
        let root = tmp("proc");
        let mut io = StdHostIo::new(&root.join("state")).unwrap();
        let id = sh(&mut io, &root, "printf 'out\\n'; printf 'err\\n' >&2; exit 3", None).unwrap();
        let (o, e, x) = drain(&mut io, id);
        assert_eq!((o.as_str(), e.as_str(), x), ("out\n", "err\n", Exit::Code(3)));
        // The exit is delivered again to later polls; release frees the slot.
        assert_eq!(io.poll(id).unwrap().exit, Some(Exit::Code(3)));
        io.release(id);
        assert!(matches!(io.poll(id), Err(IoError::NotFound(_))));
        assert_eq!(io.live_handles(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spawn_checks_capability_trust_and_handle_limit() {
        let root = tmp("caps");
        let mut io = StdHostIo::new(&root.join("state")).unwrap();
        let s = Spawn { program: "bazelisk".into(), args: vec![], env: vec![], lossless: None };
        assert_eq!(io.spawn(&root.to_string_lossy(), &s), Err(IoError::Denied("process:bazelisk".into())));
        io.set_trusted(false);
        assert!(matches!(sh(&mut io, &root, "true", None), Err(IoError::Invalid(_))));
        io.set_trusted(true);
        let ids: Vec<ProcId> = (0..MAX_HANDLES).map(|_| sh(&mut io, &root, "sleep 5", None).unwrap()).collect();
        assert!(matches!(sh(&mut io, &root, "true", None), Err(IoError::Failed(_))));
        for id in ids {
            io.kill(id).unwrap();
            let (_, _, x) = drain(&mut io, id);
            assert_eq!(x, Exit::Killed);
            io.release(id);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn kill_reaches_the_process_group() {
        let root = tmp("pgkill");
        let mut io = StdHostIo::new(&root.join("state")).unwrap();
        let marker = root.join("child-alive");
        let script = format!("(sleep 1; touch '{}') & sleep 5", marker.display());
        let id = sh(&mut io, &root, &script, None).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        io.kill(id).unwrap();
        let (_, _, x) = drain(&mut io, id);
        assert_eq!(x, Exit::Killed);
        io.release(id);
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert!(!marker.exists(), "the background child was in the group and got killed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn polls_return_at_most_one_mib_per_stream_and_tail_mode_drops() {
        let root = tmp("big");
        let mut io = StdHostIo::new(&root.join("state")).unwrap();
        // 3 MiB on stdout, lossless: every byte arrives, in ≤ 1 MiB pieces.
        let id = sh(&mut io, &root, "head -c 3145728 /dev/zero | tr '\\0' x", Some(128 << 20)).unwrap();
        let mut total = 0usize;
        loop {
            let c = io.poll(id).unwrap();
            assert!(c.stdout.len() <= POLL_BYTES);
            total += c.stdout.len();
            if c.exit.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(total, 3 << 20);
        io.release(id);
        // Tail mode: the writer finishes before the first poll (marker file) → only the last 1 MiB is kept (plus what
        // the reader thread had not consumed from the pipe yet).
        let marker = root.join("written");
        let script = format!("head -c 3145728 /dev/zero | tr '\\0' y; touch '{}'; sleep 1", marker.display());
        let id = sh(&mut io, &root, &script, None).unwrap();
        for _ in 0..1000 {
            if marker.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (o, _, x) = drain(&mut io, id);
        assert_eq!(x, Exit::Code(0));
        assert!(o.len() >= TAIL_BYTES && o.len() <= TAIL_BYTES + (64 << 10), "{}", o.len());
        io.release(id);
        assert_eq!(io.dropped_bytes() + o.len() as u64, 3 << 20);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn lossless_cap_kills_and_fails() {
        let root = tmp("cap");
        let mut io = StdHostIo::new(&root.join("state")).unwrap();
        let id = sh(&mut io, &root, "head -c 2000000 /dev/zero | tr '\\0' z; sleep 5", Some(1 << 20)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let mut failed = false;
        for _ in 0..200 {
            match io.poll(id) {
                Err(IoError::Failed(m)) => {
                    assert!(m.contains("exceeded"), "{m}");
                    failed = true;
                    break;
                }
                Ok(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(e) => panic!("{e}"),
            }
        }
        assert!(failed);
        assert!(matches!(io.poll(id), Err(IoError::Failed(_))), "later polls fail too");
        io.release(id);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn walk_bound_still_respects_the_limit() {
        let root = tmp("walk");
        for i in 0..6 {
            std::fs::write(root.join(format!("f{i}.txt")), "x").unwrap();
        }
        // The walk stops early (5 entries visited) and must still cap the result at `limit`.
        assert_eq!(walk_matches_bounded(&root, "*.txt", 2, 5), vec!["f1.txt", "f2.txt"]);
        assert_eq!(walk_matches_bounded(&root, "*.txt", 10, 100).len(), 6);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn files_storage_and_grants() {
        let root = tmp("files");
        let state = root.join("state");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join("a/b")).unwrap();
        std::fs::write(ws.join("a/b/BUILD"), "x").unwrap();
        std::fs::write(ws.join("BUILD.bazel"), "y").unwrap();
        std::fs::create_dir_all(ws.join(".git")).unwrap();
        std::fs::write(ws.join(".git/BUILD"), "no").unwrap();
        let wss = ws.to_string_lossy().into_owned();
        let mut io = StdHostIo::new(&state).unwrap();
        assert_eq!(io.read_project_file(&wss, "BUILD.bazel").unwrap(), "y");
        assert!(matches!(io.read_project_file(&wss, "nope"), Err(IoError::NotFound(_))));
        assert!(matches!(io.read_project_file(&wss, "../x"), Err(IoError::Invalid(_))));
        assert!(io.project_exists(&wss, "a/b").unwrap());
        assert!(!io.project_exists(&wss, "a/c").unwrap());
        assert_eq!(io.find_project_files(&wss, "**/BUILD", 10).unwrap(), vec!["a/b/BUILD"]);
        assert_eq!(io.find_project_files(&wss, "**/BUILD*", 1).unwrap().len(), 1);
        io.write_project_file(&wss, ".bazelbsp/config/x.bzl", "z").unwrap();
        assert_eq!(std::fs::read_to_string(ws.join(".bazelbsp/config/x.bzl")).unwrap(), "z");
        assert_eq!(io.project_writes(), [".bazelbsp/config/x.bzl"]);
        io.revoke("project.write");
        assert_eq!(io.write_project_file(&wss, "y", ""), Err(IoError::Denied("project.write".into())));
        // Data dir: flat names, always readable externally.
        io.write_data("bep-1.json", "{}").unwrap();
        assert_eq!(io.read_data("bep-1.json").unwrap().as_deref(), Some("{}"));
        assert_eq!(io.read_data("missing").unwrap(), None);
        assert!(matches!(io.write_data("a/b", ""), Err(IoError::Invalid(_))));
        let data = io.data_dir().unwrap();
        io.revoke("fs.read");
        assert_eq!(io.read_external(&format!("{data}/bep-1.json")).unwrap(), "{}");
        let ext = ws.join("BUILD.bazel").to_string_lossy().into_owned();
        assert!(matches!(io.read_external(&ext), Err(IoError::Denied(_))));
        assert!(matches!(io.stat_external(&ext), Err(IoError::Denied(_))));
        io.grant(&format!("fs.read:{wss}"));
        assert_eq!(io.read_external(&ext).unwrap(), "y");
        assert_eq!(io.stat_external(&ext).unwrap(), Some(1));
        assert_eq!(io.stat_external(&format!("{wss}/none")).unwrap(), None);
        // Storage persists in the state dir.
        io.storage_set("k", "v").unwrap();
        drop(io);
        let mut io = StdHostIo::new(&state).unwrap();
        assert_eq!(io.storage_get("k").as_deref(), Some("v"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recording_keeps_runs_outputs_and_reads() {
        let root = tmp("rec");
        let mut io = StdHostIo::new(&root.join("state")).unwrap();
        io.set_recording(true);
        let bep = root.join("bep.json");
        let script = format!("echo hi; echo '{{}}' > '{}' # --build_event_json_file={}", bep.display(), bep.display());
        // The flag must be a real argument: pass it through `sh -c script argv0 flag`.
        io.grant("process:sh");
        io.set_program("sh", "/bin/sh");
        let s = Spawn {
            program: "sh".into(),
            args: vec!["-c".into(), script, "sh".into(), format!("--build_event_json_file={}", bep.display())],
            env: vec![],
            lossless: None,
        };
        let id = io.spawn(&root.to_string_lossy(), &s).unwrap();
        let (o, _, x) = drain(&mut io, id);
        assert_eq!((o.as_str(), x), ("hi\n", Exit::Code(0)));
        io.release(id);
        let run = &io.runs()[0];
        assert_eq!(run.exit, Exit::Code(0));
        assert_eq!(run.events.iter().map(|e| e.2.clone()).collect::<Vec<_>>().concat(), b"hi\n");
        assert_eq!(run.outputs.len(), 1);
        assert_eq!(run.outputs[0].0, "--build_event_json_file");
        assert_eq!(run.outputs[0].2, "{}\n");
        let ext = bep.to_string_lossy().into_owned();
        io.read_external(&ext).unwrap();
        assert_eq!(io.reads().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recording_keeps_stat_only_files_and_fills_them_when_read() {
        let root = tmp("rec-stat");
        let mut io = StdHostIo::new(&root.join("state")).unwrap();
        io.set_recording(true);
        let jar = root.join("lib.jar");
        let xml = root.join("test.xml");
        std::fs::write(&jar, "PK").unwrap();
        std::fs::write(&xml, "<testsuites/>").unwrap();
        let (jar, xml) = (jar.to_string_lossy().into_owned(), xml.to_string_lossy().into_owned());
        let missing = root.join("missing.jar").to_string_lossy().into_owned();
        assert_eq!(io.stat_external(&jar).unwrap(), Some(2));
        assert_eq!(io.stat_external(&missing).unwrap(), None);
        assert!(io.stat_external(&root.to_string_lossy()).unwrap().is_some());
        assert_eq!(io.stat_external(&xml).unwrap(), Some(13));
        assert_eq!(io.read_external(&xml).unwrap(), "<testsuites/>");
        // The stat'ed jar is kept (empty: replay only needs it to exist); the stat'ed and read xml once, with content.
        let reads: Vec<(&str, &str)> = io.reads().iter().map(|r| (r.abs.as_str(), r.text.as_str())).collect();
        assert_eq!(reads, vec![(jar.as_str(), ""), (xml.as_str(), "<testsuites/>")]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
