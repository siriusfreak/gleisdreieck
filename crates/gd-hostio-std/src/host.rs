//! [`StdHostIo`]: `std::process` children with one reader thread per pipe, `std::fs`, and a JSON storage file.

use crate::fs::{io_error, project_path, read_text, walk_matches, write_atomic};
use crate::limits::StdLimits;
use crate::pipe::{OutputEvent, Pipe, Wake, lock, spawn_reader, take_text};
use gd_engine::{Chunk, Exit, HostIo, IoError, ProcId, Spawn};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Time an interrupted child gets to exit on its own after its handle was released before its process group gets
/// SIGKILL (docs/DESIGN-v3-daemon.md §5.3.4: "SIGINT to the client's process group, SIGKILL after 5 s").
pub const INTERRUPT_GRACE: Duration = Duration::from_secs(5);

/// How often a reaper checks whether an interrupted child has exited.
const REAP_POLL: Duration = Duration::from_millis(10);

/// Flags whose value names a file the process writes (recorded as `from_arg` writes).
pub const OUTPUT_FLAGS: &[&str] = &["--build_event_json_file", "--script_path"];

/// Wall-clock milliseconds since the Unix epoch.
pub fn wall_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)).unwrap_or(0)
}

/// Sends `sig` (`KILL`, `INT`) to the child's whole process group (it was spawned as a group leader; a bazelisk
/// wrapper's Bazel client is in the group, the Bazel server is not, U-6). Through `/bin/kill`: this crate has no
/// `libc` (docs/DESIGN-v3-daemon.md §10.4).
fn signal_group(child: &Child, sig: &str) {
    #[cfg(unix)]
    {
        let _ = Command::new("/bin/kill")
            .args([&format!("-{sig}"), "--", &format!("-{}", child.id())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = (child, sig);
    }
}

/// SIGKILL to the child's process group, then to the child itself.
fn kill_group(child: &mut Child) {
    signal_group(child, "KILL");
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
    /// Wall clock at spawn.
    pub started_ms: u64,
    /// Wall clock at the exit.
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
    /// Effective lossless lifetime cap per stream ([`StdLimits::lossless_cap`]).
    lossless: Option<u64>,
    status: Option<Exit>,
    killed: bool,
    /// When [`StdHostIo::interrupt_group`] sent SIGINT (first time).
    interrupted: Option<Instant>,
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
    /// The current process's environment plus the spawn's variables.
    Inherit,
    /// Only these variables plus the spawn's (recording: BEP copies the client environment).
    Clean(Vec<(String, String)>),
}

/// The native host (see the crate docs).
pub struct StdHostIo {
    limits: StdLimits,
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
    wake: Option<Wake>,
    interrupt_grace: Duration,
    /// Background reapers of released interrupted children: (escalate now, thread).
    reapers: Vec<(Arc<AtomicBool>, JoinHandle<()>)>,
    recording: bool,
    runs: Vec<RecordedRun>,
    reads: Vec<ExternalRead>,
    project_writes: Vec<String>,
    spawned: Vec<Vec<String>>,
    dropped: u64,
}

impl std::fmt::Debug for StdHostIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdHostIo")
            .field("limits", &self.limits)
            .field("caps", &self.caps)
            .field("trusted", &self.trusted)
            .field("programs", &self.programs)
            .field("data_dir", &self.data_dir)
            .field("procs", &self.procs)
            .field("wake", &self.wake.is_some())
            .field("interrupt_grace", &self.interrupt_grace)
            .field("reapers", &self.reapers.len())
            .field("recording", &self.recording)
            .finish_non_exhaustive()
    }
}

impl StdHostIo {
    /// [`StdHostIo::with_limits`] with [`StdLimits::host()`] (the pre-v3 gd-cli shim).
    pub fn new(state: &Path) -> Result<Self, String> {
        Self::with_limits(state, StdLimits::host())
    }

    /// A host whose data dir is `<state>/data` and whose storage file is `<state>/storage.json` (both created; an
    /// existing storage file is loaded). Capabilities: `project.read`, `project.write`, `events`, `storage`,
    /// `process:bazel`, `fs.read:/`; every root trusted; `bazel` runs `bazel` from `PATH`.
    pub fn with_limits(state: &Path, limits: StdLimits) -> Result<Self, String> {
        let data_dir = state.join("data");
        std::fs::create_dir_all(&data_dir).map_err(|e| format!("{}: {e}", data_dir.display()))?;
        let storage_path = state.join("storage.json");
        let storage = match std::fs::read_to_string(&storage_path) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", storage_path.display()))?,
            Err(_) => BTreeMap::new(),
        };
        let caps = ["project.read", "project.write", "events", "storage", "process:bazel", "fs.read:/"];
        Ok(Self {
            limits,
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
            wake: None,
            interrupt_grace: INTERRUPT_GRACE,
            reapers: Vec::new(),
            recording: false,
            runs: Vec::new(),
            reads: Vec::new(),
            project_writes: Vec::new(),
            spawned: Vec::new(),
            dropped: 0,
        })
    }

    /// The limits in force.
    pub fn limits(&self) -> &StdLimits {
        &self.limits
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

    /// Wake-up callback for processes spawned from now on (the daemon's wake channel from reader threads to the engine
    /// thread, docs/DESIGN-v3-daemon.md §5.9); see [`Wake`]. `None` stops it for later spawns.
    pub fn set_wake(&mut self, wake: Option<Wake>) {
        self.wake = wake;
    }

    /// Grace period of [`StdHostIo::interrupt_group`] (default [`INTERRUPT_GRACE`]).
    pub fn set_interrupt_grace(&mut self, grace: Duration) {
        self.interrupt_grace = grace;
    }

    /// Released interrupted children still within their grace period (being reaped in the background).
    pub fn reaping(&mut self) -> usize {
        self.reapers.retain(|(_, h)| !h.is_finished());
        self.reapers.len()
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

    /// Unread bytes buffered for process `id` (stdout + stderr; `None` for an unknown handle) — the memory a handle
    /// holds, bounded by [`StdLimits::tail_bytes`] / [`StdLimits::lossless_buffer_bytes`] plus one pipe read.
    pub fn buffered_bytes(&self, id: ProcId) -> Option<usize> {
        let p = self.procs.get(&id)?;
        Some(lock(&p.out.buf).data.len().saturating_add(lock(&p.err.buf).data.len()))
    }

    /// OS process id of a live handle's child (the leader of its process group).
    pub fn pid(&self, id: ProcId) -> Option<u32> {
        self.procs.get(&id).map(|p| p.child.id())
    }

    /// The data dir.
    pub fn data_path(&self) -> &Path {
        &self.data_dir
    }

    /// SIGINT to the process group of a running child: Bazel's client asks its server to cancel the command and exits
    /// on its own (its exit code is delivered normally). If the handle is released while the child still runs, a
    /// background reaper gives it the rest of the grace period ([`StdHostIo::set_interrupt_grace`], counted from the
    /// first SIGINT), then sends SIGKILL to the group and reaps it; the pipes keep being drained meanwhile, so the
    /// child never blocks on output. The daemon's `HostIo::interrupt` (docs/DESIGN-v3-daemon.md §5.3.4, §5.9) maps
    /// here; `StdHostIo` itself keeps the trait default (`kill`), so gd-cli behaves as before. A no-op for a child
    /// that has already exited.
    pub fn interrupt_group(&mut self, id: ProcId) -> Result<(), IoError> {
        let p = self.procs.get_mut(&id).ok_or_else(|| IoError::NotFound(format!("process {id}")))?;
        if p.status.is_none() && matches!(p.child.try_wait(), Ok(None)) {
            signal_group(&p.child, "INT");
            p.interrupted.get_or_insert_with(Instant::now);
        }
        Ok(())
    }

    /// Kills and releases every process, and ends the grace period of every interrupted child (SIGKILL now, reaped
    /// before returning) — the end of a `gd-cli` command, daemon shutdown.
    pub fn shutdown(&mut self) {
        let ids: Vec<ProcId> = self.procs.keys().copied().collect();
        for id in ids {
            let _ = self.kill(id);
            self.release(id);
        }
        for (now, h) in std::mem::take(&mut self.reapers) {
            now.store(true, Ordering::Relaxed);
            let _ = h.join();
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
        let lim = self.limits;
        if self.procs.len() >= lim.max_handles {
            return Err(IoError::Failed(format!("too many processes (limit {})", lim.max_handles)));
        }
        if s.args.len() > lim.max_args {
            return Err(IoError::Invalid(format!("too many arguments ({} > {})", s.args.len(), lim.max_args)));
        }
        if let Some(a) = s.args.iter().find(|a| a.len() > lim.max_arg_bytes) {
            return Err(IoError::Invalid(format!("argument longer than {} bytes ({})", lim.max_arg_bytes, a.len())));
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
        let id = self.next_id.wrapping_add(1).max(1);
        self.next_id = id;
        let started = Instant::now();
        let events = self.recording.then(|| Arc::new(Mutex::new(Vec::new())));
        let tail = s.lossless.is_none().then_some(lim.tail_bytes);
        let wake = self.wake.clone().map(|w| (w, id));
        let mk = |is_err: bool| {
            Arc::new(Pipe {
                buf: Mutex::default(),
                drained: Condvar::new(),
                tail,
                // ≥ 4: a paused buffer always holds a complete (or invalid) UTF-8 prefix that a poll can take, so
                // the reader is always woken again (a 1–3-byte bound could hold just an incomplete sequence).
                pause_at: lim.lossless_buffer_bytes.max(4),
                started,
                events: events.clone(),
                is_err,
                wake: wake.clone(),
            })
        };
        let (out, err) = (mk(false), mk(true));
        match child.stdout.take() {
            Some(r) => spawn_reader(r, out.clone()),
            None => out.finish(),
        }
        match child.stderr.take() {
            Some(r) => spawn_reader(r, err.clone()),
            None => err.finish(),
        }
        self.spawned.push(s.args.clone());
        self.procs.insert(
            id,
            Proc {
                child,
                out,
                err,
                lossless: s.lossless.map(|c| lim.lossless_cap(c)),
                status: None,
                killed: false,
                interrupted: None,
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
                    (o > cap || e > cap).then(|| {
                        let which = if o > cap { "stdout" } else { "stderr" };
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
        let max = self.limits.poll_bytes;
        let (stdout, stderr, drained) = {
            let p = self.procs.get_mut(&id).ok_or_else(|| IoError::NotFound(format!("process {id}")))?;
            let (stdout, stderr, drained) = {
                let mut o = lock(&p.out.buf);
                let mut e = lock(&p.err.buf);
                let (o_eof, e_eof) = (o.eof, e.eof);
                let stdout = take_text(&mut o.data, max, o_eof);
                let stderr = take_text(&mut e.data, max, e_eof);
                (stdout, stderr, o.eof && e.eof && o.data.is_empty() && e.data.is_empty())
            };
            if !stdout.is_empty() {
                p.out.drained.notify_all();
            }
            if !stderr.is_empty() {
                p.err.drained.notify_all();
            }
            (stdout, stderr, drained)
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
        // Readers drain the rest of the stream without keeping it (a paused lossless reader resumes).
        p.out.close();
        p.err.close();
        let running = p.status.is_none() && matches!(p.child.try_wait(), Ok(None));
        match p.interrupted {
            Some(at) if running && !p.killed => {
                // Interrupted: let it finish within the grace period, in the background.
                let deadline = at + self.interrupt_grace;
                let now = Arc::new(AtomicBool::new(false));
                let flag = now.clone();
                let mut child = p.child;
                let h = std::thread::spawn(move || {
                    while Instant::now() < deadline && !flag.load(Ordering::Relaxed) {
                        if !matches!(child.try_wait(), Ok(None)) {
                            return;
                        }
                        std::thread::sleep(REAP_POLL);
                    }
                    if matches!(child.try_wait(), Ok(None)) {
                        kill_group(&mut child);
                    }
                    let _ = child.wait();
                });
                self.reapers.retain(|(_, h)| !h.is_finished());
                self.reapers.push((now, h));
            }
            _ => {
                if running {
                    // The host drops the handle; a native child must not outlive its host unnoticed: kill its whole
                    // group (a bazelisk wrapper's Bazel client included, as `kill` does) and reap it.
                    kill_group(&mut p.child);
                }
                let _ = p.child.wait();
            }
        }
    }

    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError> {
        let path = project_path(root, rel)?;
        read_text(&path, &gd_core::paths::join(root, rel), self.limits.max_read_bytes)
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
        let cap = usize::try_from(limit.min(self.limits.find_cap)).unwrap_or(usize::MAX);
        if glob.is_empty() {
            return Err(IoError::Invalid("empty glob".into()));
        }
        Ok(walk_matches(Path::new(root), glob, cap, self.limits.max_walk))
    }

    fn read_external(&mut self, abs: &str) -> Result<String, IoError> {
        if !self.fs_read_granted(abs) {
            return Err(IoError::Denied(format!("fs.read:{abs}")));
        }
        let text = read_text(Path::new(abs), abs, self.limits.max_read_bytes)?;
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
        match read_text(&path, name, self.limits.max_read_bytes) {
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
