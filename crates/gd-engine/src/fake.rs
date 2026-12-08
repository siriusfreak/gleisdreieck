//! Feature "fake" (dev-dependency of gd-engine tests and plugin tests): [`FakeIo`], an in-memory [`HostIo`] that
//! replays process transcripts in the normative format of docs/DESIGN.md §6.7.
//!
//! Transcript files (`<dir>/<NN>-<cmd>.json`, loaded in name order):
//! ```json
//! { "argv_prefix": ["build", "--tool_tag="],
//!   "chunks": [ {"stdout": "", "stderr": "INFO: Analyzed 12 targets\n", "after_ms": 500} ],
//!   "exit": 0,
//!   "writes": [ {"from_arg": "--build_event_json_file", "file": "bep-sync.json"},
//!               {"abs": "$OUTPUT_BASE/execroot/_main/bazel-out/x.intellij-info.txt", "file": "infos/x.json"} ] }
//! ```
//! - A spawn uses the first unused transcript (in load order) whose `argv_prefix` matches the spawned args element by
//!   element: equal, or the prefix element ends with `=` and the argument starts with it. `argv_prefix` excludes the
//!   program and includes startup options. No match → `spawn` fails (`IoError::Failed`) and the argv is recorded in
//!   [`FakeIo::unmatched`].
//! - `after_ms` = delay in milliseconds after the **previous chunk** (after the spawn for the first one) at which a
//!   chunk becomes readable, as recorded by `scripts/record-fixtures.sh` (WP12a, docs/IFACE-CHANGES.md); a final chunk
//!   with empty text carries the delay until the exit, so the sum of all `after_ms` is the run's duration.
//!   The exit is delivered by the first poll after the last chunk has been read completely.
//! - `exit`: an exit code or `"killed"` (default 0).
//! - `writes` are applied when the exit is delivered: `from_arg` takes the path from `--flag=<path>` or `--flag <path>`
//!   of the spawned args; `abs` names the path directly. A path under the data dir becomes a data file, any other an
//!   external file (readable with a covering `fs.read:` grant). `file` is relative to the transcript directory's parent
//!   (the recording directory `bazel-<ver>/<ws>/`); `text` gives the content inline instead (extension for hand-written
//!   transcripts).
//! - Placeholders `$WORKSPACE`, `$OUTPUT_BASE`, `$EXEC_ROOT`, `$DATA` are substituted in argv prefixes, chunk text,
//!   write paths and write contents ([`FakeIo::set_placeholder`]; `$DATA` is the data dir).
//!
//! Host behaviour modelled: ≤ 1 MiB per stream per poll (UTF-8 safe), tail mode keeps only the last 1 MiB unread per
//! stream (dropped bytes are counted), lossless mode kills the child above its `max_output_bytes` and fails later
//! polls, the 8-handle limit (exited but unreleased handles count), kill → `Exit::Killed`, capability checks for
//! `process:<program>` and `project.write`, `fs.read:` grants for external files (the data dir is always readable),
//! Restricted Mode (`Invalid("… Restricted Mode …")` from `spawn`).
//!
//! The clock is stepped: it only moves with [`FakeIo::advance`], by `tick_ms` (500) per [`FakeIo::tick`], and by
//! `poll_cost_ms` (0) per `poll`. Loading uses `std::fs` (test helper; never compiled into the plugin wasm).

use crate::{Chunk, Effect, Engine, Exit, FIND_CAP, HostIo, IoError, ProcId, Settings, Spawn, Tick};
use std::collections::{BTreeMap, BTreeSet};

/// Per-stream bytes per poll (host `min(max_bytes, 1 MiB)`).
const POLL_BYTES: usize = 1 << 20;
/// Tail mode keeps this much unread output per stream.
const TAIL_BYTES: usize = 1 << 20;
/// Host process-handle limit.
const MAX_HANDLES: usize = 8;

/// One chunk of a transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(default)]
pub struct TranscriptChunk {
    /// Stdout text.
    pub stdout: String,
    /// Stderr text.
    pub stderr: String,
    /// Readable this many ms after the previous chunk (the spawn for the first chunk).
    pub after_ms: u64,
}

/// Transcript exit: a code or `"killed"`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(untagged)]
pub enum TranscriptExit {
    /// Exit code.
    Code(i32),
    /// `"killed"` (any other word is treated the same).
    Word(String),
}

impl Default for TranscriptExit {
    fn default() -> Self {
        Self::Code(0)
    }
}

impl TranscriptExit {
    fn exit(&self) -> Exit {
        match self {
            Self::Code(c) => Exit::Code(*c),
            Self::Word(_) => Exit::Killed,
        }
    }
}

/// A file the process produces (applied at exit).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(default)]
pub struct TranscriptWrite {
    /// Flag whose value is the target path (`--build_event_json_file`).
    pub from_arg: Option<String>,
    /// Target path (placeholders allowed).
    pub abs: Option<String>,
    /// Content file relative to the recording directory (loaded into `text`).
    pub file: Option<String>,
    /// Inline content.
    pub text: Option<String>,
}

/// One recorded process run.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Deserialize)]
pub struct Transcript {
    /// Argv prefix after the program.
    pub argv_prefix: Vec<String>,
    /// Output chunks.
    #[serde(default)]
    pub chunks: Vec<TranscriptChunk>,
    /// Exit.
    #[serde(default)]
    pub exit: TranscriptExit,
    /// Files written by the process.
    #[serde(default)]
    pub writes: Vec<TranscriptWrite>,
    /// File name it was loaded from (empty for programmatic transcripts).
    #[serde(skip)]
    pub name: String,
}

impl Transcript {
    /// A transcript with one chunk available immediately.
    pub fn simple(argv_prefix: &[&str], stdout: &str, stderr: &str, exit: i32) -> Self {
        Self {
            argv_prefix: argv_prefix.iter().map(|s| s.to_string()).collect(),
            chunks: vec![TranscriptChunk { stdout: stdout.to_string(), stderr: stderr.to_string(), after_ms: 0 }],
            exit: TranscriptExit::Code(exit),
            writes: Vec::new(),
            name: String::new(),
        }
    }

    /// Builder: appends a chunk readable `after_ms` after the previous one.
    pub fn chunk(mut self, after_ms: u64, stdout: &str, stderr: &str) -> Self {
        self.chunks.push(TranscriptChunk { stdout: stdout.to_string(), stderr: stderr.to_string(), after_ms });
        self
    }

    /// Builder: sets the exit to "killed" (the process dies by itself).
    pub fn killed(mut self) -> Self {
        self.exit = TranscriptExit::Word("killed".into());
        self
    }

    /// Builder: adds an inline write from a flag value.
    pub fn write_from_arg(mut self, flag: &str, text: &str) -> Self {
        self.writes.push(TranscriptWrite {
            from_arg: Some(flag.to_string()),
            text: Some(text.to_string()),
            ..TranscriptWrite::default()
        });
        self
    }

    /// Builder: adds an inline write to a path.
    pub fn write_abs(mut self, abs: &str, text: &str) -> Self {
        self.writes.push(TranscriptWrite {
            abs: Some(abs.to_string()),
            text: Some(text.to_string()),
            ..TranscriptWrite::default()
        });
        self
    }
}

/// A recorded spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnRecord {
    /// Handle.
    pub id: ProcId,
    /// Root passed to `spawn`.
    pub root: String,
    /// Program.
    pub program: String,
    /// Args.
    pub args: Vec<String>,
    /// Lossless cap.
    pub lossless: Option<u32>,
    /// Clock at spawn.
    pub at_ms: u64,
    /// Transcript used.
    pub transcript: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FakeProc {
    root: String,
    args: Vec<String>,
    lossless: Option<u32>,
    transcript: usize,
    /// When the previous chunk became readable (the spawn time before the first chunk).
    due_base_ms: u64,
    next_chunk: usize,
    out: String,
    err: String,
    total_out: u64,
    total_err: u64,
    exit: Option<Exit>,
    failed: Option<String>,
}

/// In-memory host with transcript replay (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeIo {
    now_ms: u64,
    tick_ms: u64,
    poll_cost_ms: u64,
    capabilities: BTreeSet<String>,
    untrusted: BTreeSet<String>,
    project_files: BTreeMap<String, String>,
    data_dir: String,
    data_files: BTreeMap<String, String>,
    external_files: BTreeMap<String, String>,
    storage: BTreeMap<String, String>,
    placeholders: Vec<(String, String)>,
    transcripts: Vec<Transcript>,
    used: Vec<bool>,
    procs: BTreeMap<ProcId, FakeProc>,
    next_pid: ProcId,
    spawned: Vec<SpawnRecord>,
    killed: Vec<ProcId>,
    released: Vec<ProcId>,
    max_live: usize,
    max_live_per_root: BTreeMap<String, usize>,
    unmatched: Vec<Vec<String>>,
    dropped: u64,
    write_log: Vec<(String, String)>,
    load_errors: Vec<String>,
    spawn_error: Option<IoError>,
    fail_storage: bool,
    /// Project-relative paths whose writes fail (an editor with unsaved changes: the host's `check_unsaved`).
    unsaved: BTreeSet<String>,
}

impl Default for FakeIo {
    fn default() -> Self {
        Self::new()
    }
}

/// Default placeholder values.
pub const FAKE_WORKSPACE: &str = "/fake/ws";
/// `$OUTPUT_BASE`.
pub const FAKE_OUTPUT_BASE: &str = "/fake/output_base";
/// `$EXEC_ROOT`.
pub const FAKE_EXEC_ROOT: &str = "/fake/output_base/execroot/_main";
/// `$DATA` (the data dir).
pub const FAKE_DATA: &str = "/fake/data";

impl FakeIo {
    /// An empty host: clock 0, data dir [`FAKE_DATA`], capabilities `project.read`, `project.write`, `events`,
    /// `storage`, `process:bazel`; every root trusted; no transcripts.
    pub fn new() -> Self {
        let caps = ["project.read", "project.write", "events", "storage", "process:bazel"];
        Self {
            now_ms: 0,
            tick_ms: 500,
            poll_cost_ms: 0,
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            untrusted: BTreeSet::new(),
            project_files: BTreeMap::new(),
            data_dir: FAKE_DATA.to_string(),
            data_files: BTreeMap::new(),
            external_files: BTreeMap::new(),
            storage: BTreeMap::new(),
            placeholders: vec![
                ("$WORKSPACE".into(), FAKE_WORKSPACE.into()),
                ("$OUTPUT_BASE".into(), FAKE_OUTPUT_BASE.into()),
                ("$EXEC_ROOT".into(), FAKE_EXEC_ROOT.into()),
                ("$DATA".into(), FAKE_DATA.into()),
            ],
            transcripts: Vec::new(),
            used: Vec::new(),
            procs: BTreeMap::new(),
            next_pid: 0,
            spawned: Vec::new(),
            killed: Vec::new(),
            released: Vec::new(),
            max_live: 0,
            max_live_per_root: BTreeMap::new(),
            unmatched: Vec::new(),
            dropped: 0,
            write_log: Vec::new(),
            load_errors: Vec::new(),
            spawn_error: None,
            fail_storage: false,
            unsaved: BTreeSet::new(),
        }
    }

    /// Loads every `*.json` transcript of `dir` in file-name order; `file` contents of `writes` are read from the
    /// parent of `dir`. Problems are collected in [`FakeIo::load_errors`] (tests should assert it is empty).
    pub fn from_transcripts(dir: &str) -> Self {
        let mut io = Self::new();
        io.load_transcripts(dir);
        io
    }

    /// Loads more transcripts (see [`FakeIo::from_transcripts`]).
    pub fn load_transcripts(&mut self, dir: &str) {
        let base = std::path::Path::new(dir);
        let parent = base.parent().unwrap_or(base).to_path_buf();
        let mut files: Vec<std::path::PathBuf> = match std::fs::read_dir(base) {
            Ok(rd) => rd
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .collect(),
            Err(e) => {
                self.load_errors.push(format!("{dir}: {e}"));
                return;
            }
        };
        files.sort();
        for path in files {
            let shown = path.display().to_string();
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) => {
                    self.load_errors.push(format!("{shown}: {e}"));
                    continue;
                }
            };
            let mut t: Transcript = match serde_json::from_str(&text) {
                Ok(t) => t,
                Err(e) => {
                    self.load_errors.push(format!("{shown}: {e}"));
                    continue;
                }
            };
            t.name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            for w in &mut t.writes {
                if w.text.is_none()
                    && let Some(f) = &w.file
                {
                    match std::fs::read_to_string(parent.join(f)) {
                        Ok(c) => w.text = Some(c),
                        Err(e) => self.load_errors.push(format!("{shown}: write file {f}: {e}")),
                    }
                }
            }
            self.push_transcript(t);
        }
    }

    /// Adds a transcript after the loaded ones.
    pub fn push_transcript(&mut self, t: Transcript) {
        self.transcripts.push(t);
        self.used.push(false);
    }

    /// Problems found while loading transcripts.
    pub fn load_errors(&self) -> &[String] {
        &self.load_errors
    }

    /// Sets a placeholder value (`"$WORKSPACE"`, …); `$DATA` also moves the data dir.
    pub fn set_placeholder(&mut self, name: &str, value: &str) {
        if name == "$DATA" {
            self.data_dir = value.to_string();
        }
        match self.placeholders.iter_mut().find(|(n, _)| n == name) {
            Some(p) => p.1 = value.to_string(),
            None => self.placeholders.push((name.to_string(), value.to_string())),
        }
    }

    /// Substitutes the placeholders in `s`.
    pub fn substitute(&self, s: &str) -> String {
        let mut out = s.to_string();
        for (k, v) in &self.placeholders {
            if out.contains(k.as_str()) {
                out = out.replace(k.as_str(), v);
            }
        }
        out
    }

    // ---- clock -------------------------------------------------------------------------------------------------

    /// Moves the clock forward.
    pub fn advance(&mut self, ms: u64) {
        self.now_ms = self.now_ms.saturating_add(ms);
    }

    /// Sets the clock step of [`FakeIo::tick`] (default 500 ms).
    pub fn set_tick_ms(&mut self, ms: u64) {
        self.tick_ms = ms;
    }

    /// Sets the simulated cost of each `poll` (default 0 ms).
    pub fn set_poll_cost_ms(&mut self, ms: u64) {
        self.poll_cost_ms = ms;
    }

    /// One engine tick of `root`, then the clock steps by `tick_ms`.
    pub fn tick(&mut self, engine: &mut Engine, root: &str, s: &Settings) -> Tick {
        let t = engine.tick(self, root, s);
        self.advance(self.tick_ms);
        t
    }

    /// Ticks `root` until no further tick is requested (or `max_ticks`), returning all effects.
    pub fn run_until_idle(&mut self, engine: &mut Engine, root: &str, s: &Settings, max_ticks: usize) -> Vec<Effect> {
        let mut effects = Vec::new();
        for _ in 0..max_ticks {
            let t = self.tick(engine, root, s);
            effects.extend(t.effects);
            if t.next_tick_ms.is_none() {
                break;
            }
        }
        effects
    }

    // ---- toggles -----------------------------------------------------------------------------------------------

    /// Replaces the granted capabilities.
    pub fn set_capabilities(&mut self, caps: &[&str]) {
        self.capabilities = caps.iter().map(|c| c.to_string()).collect();
    }

    /// Grants a capability.
    pub fn grant(&mut self, cap: &str) {
        self.capabilities.insert(cap.to_string());
    }

    /// Revokes a capability.
    pub fn revoke(&mut self, cap: &str) {
        self.capabilities.remove(cap);
    }

    /// Marks a root untrusted (Restricted Mode) or trusted.
    pub fn set_trusted(&mut self, root: &str, trusted: bool) {
        if trusted {
            self.untrusted.remove(root);
        } else {
            self.untrusted.insert(root.to_string());
        }
    }

    /// Makes the next `spawn` fail with `e` (e.g. a changed program pin).
    pub fn fail_next_spawn(&mut self, e: IoError) {
        self.spawn_error = Some(e);
    }

    // ---- files -------------------------------------------------------------------------------------------------

    /// Adds a project file (`rel` relative to `root`).
    pub fn add_project_file(&mut self, root: &str, rel: &str, text: &str) {
        self.project_files.insert(gd_core::paths::join(root, rel), text.to_string());
    }

    /// Removes a project file.
    pub fn remove_project_file(&mut self, root: &str, rel: &str) {
        self.project_files.remove(&gd_core::paths::join(root, rel));
    }

    /// A project file.
    pub fn project_file(&self, root: &str, rel: &str) -> Option<&str> {
        self.project_files.get(&gd_core::paths::join(root, rel)).map(String::as_str)
    }

    /// Adds a file outside the project (readable with a covering `fs.read:` grant).
    pub fn add_external_file(&mut self, abs: &str, text: &str) {
        self.external_files.insert(abs.to_string(), text.to_string());
    }

    /// An external file.
    pub fn external_file(&self, abs: &str) -> Option<&str> {
        self.external_files.get(abs).map(String::as_str)
    }

    /// A data-dir file.
    pub fn data_file(&self, name: &str) -> Option<&str> {
        self.data_files.get(name).map(String::as_str)
    }

    /// Makes writes of a project-relative file fail as the host does for a file open with unsaved changes.
    pub fn set_unsaved(&mut self, rel: &str) {
        self.unsaved.insert(rel.to_string());
    }

    /// While `on`, every `storage_set` fails (host storage errors).
    pub fn fail_storage_writes(&mut self, on: bool) {
        self.fail_storage = on;
    }

    /// Puts a data-dir file as a child process would write it (Bazel's BEP): no host write limit, not logged.
    pub fn put_data_file(&mut self, name: &str, text: &str) {
        self.data_files.insert(name.to_string(), text.to_string());
    }

    /// A storage value.
    pub fn storage_value(&self, key: &str) -> Option<&str> {
        self.storage.get(key).map(String::as_str)
    }

    /// Every data-dir and storage write in order: `("data" | "storage" | "project", name)`.
    pub fn write_log(&self) -> &[(String, String)] {
        &self.write_log
    }

    // ---- process observations ---------------------------------------------------------------------------------

    /// Every spawn in order.
    pub fn spawned(&self) -> &[SpawnRecord] {
        &self.spawned
    }

    /// Handles not yet released (including exited ones).
    pub fn live_handles(&self) -> Vec<ProcId> {
        self.procs.keys().copied().collect()
    }

    /// Live handles of one root.
    pub fn live_handles_of(&self, root: &str) -> Vec<ProcId> {
        self.procs.iter().filter(|(_, p)| p.root == root).map(|(id, _)| *id).collect()
    }

    /// Highest number of simultaneously live handles seen.
    pub fn max_live_handles(&self) -> usize {
        self.max_live
    }

    /// Highest number of simultaneously live handles of one root.
    pub fn max_live_handles_of(&self, root: &str) -> usize {
        self.max_live_per_root.get(root).copied().unwrap_or_default()
    }

    /// Killed handles in order.
    pub fn killed(&self) -> &[ProcId] {
        &self.killed
    }

    /// Released handles in order.
    pub fn released(&self) -> &[ProcId] {
        &self.released
    }

    /// Argvs that matched no transcript.
    pub fn unmatched(&self) -> &[Vec<String>] {
        &self.unmatched
    }

    /// Transcripts not used yet (names, or `#<index>` for programmatic ones).
    pub fn unused_transcripts(&self) -> Vec<String> {
        self.transcripts
            .iter()
            .zip(&self.used)
            .enumerate()
            .filter(|(_, (_, u))| !**u)
            .map(|(i, (t, _))| if t.name.is_empty() { format!("#{i}") } else { t.name.clone() })
            .collect()
    }

    /// Bytes dropped by tail mode because they were not polled in time.
    pub fn dropped_bytes(&self) -> u64 {
        self.dropped
    }

    // ---- internals ---------------------------------------------------------------------------------------------

    fn prefix_matches(&self, prefix: &[String], args: &[String]) -> bool {
        prefix.len() <= args.len()
            && prefix.iter().zip(args).all(|(p, a)| {
                let p = self.substitute(p);
                *a == p || (p.ends_with('=') && a.starts_with(p.as_str()))
            })
    }

    fn fs_read_granted(&self, abs: &str) -> bool {
        gd_core::paths::is_within(&self.data_dir, abs)
            || self
                .capabilities
                .iter()
                .filter_map(|c| c.strip_prefix("fs.read:"))
                .any(|g| gd_core::paths::is_within(g, abs))
    }

    fn put_file(&mut self, path: &str, text: String) {
        match gd_core::paths::strip_root(&self.data_dir, path) {
            Some(name) if !name.is_empty() && !name.contains('/') => {
                self.write_log.push(("data".into(), name.to_string()));
                self.data_files.insert(name.to_string(), text);
            }
            _ => {
                self.external_files.insert(path.to_string(), text);
            }
        }
    }

    fn apply_writes(&mut self, idx: usize, args: &[String]) {
        let Some(t) = self.transcripts.get(idx) else { return };
        let writes = t.writes.clone();
        for w in writes {
            let path = match (&w.from_arg, &w.abs) {
                (Some(flag), _) => flag_value(args, flag),
                (None, Some(abs)) => Some(self.substitute(abs)),
                (None, None) => None,
            };
            if let Some(path) = path {
                let text = self.substitute(w.text.as_deref().unwrap_or_default());
                self.put_file(&path, text);
            }
        }
    }

    fn note_live(&mut self) {
        self.max_live = self.max_live.max(self.procs.len());
        let mut per_root: BTreeMap<&str, usize> = BTreeMap::new();
        for p in self.procs.values() {
            *per_root.entry(p.root.as_str()).or_default() += 1;
        }
        for (root, n) in per_root {
            let e = self.max_live_per_root.entry(root.to_string()).or_default();
            *e = (*e).max(n);
        }
    }
}

/// Value of `--flag=<v>` or `--flag <v>` in `args`.
fn flag_value(args: &[String], flag: &str) -> Option<String> {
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

/// Splits off at most `max` bytes from the front of `buf` (on a char boundary).
fn take_front(buf: &mut String, max: usize) -> String {
    if buf.len() <= max {
        return std::mem::take(buf);
    }
    let cut = buf.floor_char_boundary(max);
    let rest = buf.split_off(cut);
    std::mem::replace(buf, rest)
}

/// Keeps only the last `max` bytes of `buf`; returns the number of dropped bytes.
fn keep_tail(buf: &mut String, max: usize) -> u64 {
    if buf.len() <= max {
        return 0;
    }
    let cut = buf.ceil_char_boundary(buf.len() - max);
    let tail = buf.split_off(cut);
    let dropped = buf.len();
    *buf = tail;
    u64::try_from(dropped).unwrap_or(u64::MAX)
}

/// Minimal glob over `/`-separated relative paths: `**` = any number of segments, `*` / `?` within a segment.
pub fn glob_match(glob: &str, path: &str) -> bool {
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

impl HostIo for FakeIo {
    fn now_ms(&self) -> u64 {
        self.now_ms
    }

    fn has_capability(&self, cap: &str) -> bool {
        self.capabilities.contains(cap)
    }

    fn trusted(&self, root: &str) -> bool {
        !self.untrusted.contains(root)
    }

    fn spawn(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError> {
        if let Some(e) = self.spawn_error.take() {
            return Err(e);
        }
        if !self.trusted(root) {
            return Err(IoError::Invalid("Restricted Mode: processes are disabled for this project".into()));
        }
        let cap = format!("process:{}", s.program);
        if !self.has_capability(&cap) {
            return Err(IoError::Denied(cap));
        }
        if self.procs.len() >= MAX_HANDLES {
            return Err(IoError::Failed(format!("too many processes (limit {MAX_HANDLES})")));
        }
        let found = (0..self.transcripts.len()).find(|&i| {
            !self.used.get(i).copied().unwrap_or(true)
                && self.transcripts.get(i).is_some_and(|t| self.prefix_matches(&t.argv_prefix, &s.args))
        });
        let Some(idx) = found else {
            self.unmatched.push(s.args.clone());
            return Err(IoError::Failed(format!("FakeIo: no transcript matches {:?}", s.args)));
        };
        if let Some(u) = self.used.get_mut(idx) {
            *u = true;
        }
        self.next_pid = self.next_pid.saturating_add(1);
        let id = self.next_pid;
        let name = self.transcripts.get(idx).map(|t| t.name.clone()).unwrap_or_default();
        self.spawned.push(SpawnRecord {
            id,
            root: root.to_string(),
            program: s.program.clone(),
            args: s.args.clone(),
            lossless: s.lossless,
            at_ms: self.now_ms,
            transcript: if name.is_empty() { format!("#{idx}") } else { name },
        });
        self.procs.insert(
            id,
            FakeProc {
                root: root.to_string(),
                args: s.args.clone(),
                lossless: s.lossless,
                transcript: idx,
                due_base_ms: self.now_ms,
                next_chunk: 0,
                out: String::new(),
                err: String::new(),
                total_out: 0,
                total_err: 0,
                exit: None,
                failed: None,
            },
        );
        self.note_live();
        Ok(id)
    }

    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError> {
        self.advance(self.poll_cost_ms);
        let now = self.now_ms;
        let Some(mut p) = self.procs.remove(&id) else {
            return Err(IoError::NotFound(format!("process {id}")));
        };
        let result = self.poll_proc(&mut p, now);
        self.procs.insert(id, p);
        result
    }

    fn kill(&mut self, id: ProcId) -> Result<(), IoError> {
        let Some(p) = self.procs.get_mut(&id) else { return Err(IoError::NotFound(format!("process {id}"))) };
        if p.exit.is_none() {
            p.exit = Some(Exit::Killed);
            p.out.clear();
            p.err.clear();
            p.next_chunk = usize::MAX;
        }
        self.killed.push(id);
        Ok(())
    }

    fn release(&mut self, id: ProcId) {
        if self.procs.remove(&id).is_some() {
            self.released.push(id);
        }
    }

    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError> {
        let path = gd_core::paths::join(root, rel);
        self.project_files.get(&path).cloned().ok_or(IoError::NotFound(path))
    }

    fn project_exists(&mut self, root: &str, rel: &str) -> Result<bool, IoError> {
        let path = gd_core::paths::join(root, rel);
        let dir = format!("{}/", path.trim_end_matches('/'));
        Ok(self.project_files.contains_key(&path) || self.project_files.keys().any(|k| k.starts_with(&dir)))
    }

    fn write_project_file(&mut self, root: &str, rel: &str, text: &str) -> Result<(), IoError> {
        if !self.has_capability("project.write") {
            return Err(IoError::Denied("project.write".into()));
        }
        if self.unsaved.contains(rel) {
            return Err(IoError::Invalid(format!("{rel} has unsaved changes")));
        }
        self.write_log.push(("project".into(), rel.to_string()));
        self.project_files.insert(gd_core::paths::join(root, rel), text.to_string());
        Ok(())
    }

    fn find_project_files(&mut self, root: &str, glob: &str, limit: u32) -> Result<Vec<String>, IoError> {
        let cap = usize::try_from(limit.min(FIND_CAP)).unwrap_or(usize::MAX);
        Ok(self
            .project_files
            .keys()
            .filter_map(|k| gd_core::paths::strip_root(root, k))
            .filter(|rel| !rel.is_empty() && glob_match(glob, rel))
            .take(cap)
            .map(str::to_string)
            .collect())
    }

    fn read_external(&mut self, abs: &str) -> Result<String, IoError> {
        if !self.fs_read_granted(abs) {
            return Err(IoError::Denied(format!("fs.read:{abs}")));
        }
        if let Some(name) = gd_core::paths::strip_root(&self.data_dir, abs) {
            return self.data_files.get(name).cloned().ok_or(IoError::NotFound(abs.to_string()));
        }
        self.external_files.get(abs).cloned().ok_or(IoError::NotFound(abs.to_string()))
    }

    fn stat_external(&mut self, abs: &str) -> Result<Option<u64>, IoError> {
        if !self.fs_read_granted(abs) {
            return Err(IoError::Denied(format!("fs.read:{abs}")));
        }
        let len = |s: &String| u64::try_from(s.len()).unwrap_or(u64::MAX);
        if let Some(name) = gd_core::paths::strip_root(&self.data_dir, abs) {
            return Ok(self.data_files.get(name).map(len));
        }
        if let Some(f) = self.external_files.get(abs) {
            return Ok(Some(len(f)));
        }
        let dir = format!("{}/", abs.trim_end_matches('/'));
        Ok(self.external_files.keys().any(|k| k.starts_with(&dir)).then_some(0))
    }

    fn data_dir(&mut self) -> Result<String, IoError> {
        Ok(self.data_dir.clone())
    }

    fn read_data(&mut self, name: &str) -> Result<Option<String>, IoError> {
        if name.contains('/') || name.is_empty() {
            return Err(IoError::Invalid(format!("data-dir names are flat: {name}")));
        }
        match self.data_files.get(name) {
            // The host's plugin-dir read limit (`sandbox::MAX_READ_BYTES`).
            Some(t) if t.len() > crate::persist::HOST_DATA_LIMIT => {
                Err(IoError::Invalid(format!("{name}: file is larger than 16 MiB")))
            }
            t => Ok(t.cloned()),
        }
    }

    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError> {
        if name.contains('/') || name.is_empty() {
            return Err(IoError::Invalid(format!("data-dir names are flat: {name}")));
        }
        // The host's plugin-dir write limit (`sandbox::MAX_WRITE_BYTES`, `fs::Host::write_file`).
        if text.len() > crate::persist::HOST_DATA_LIMIT {
            return Err(IoError::Invalid(format!("{name}: more than 16 MiB to write")));
        }
        self.write_log.push(("data".into(), name.to_string()));
        self.data_files.insert(name.to_string(), text.to_string());
        Ok(())
    }

    fn storage_get(&mut self, key: &str) -> Option<String> {
        self.storage.get(key).cloned()
    }

    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError> {
        if self.fail_storage {
            return Err(IoError::Failed(format!("storage write refused: {key}")));
        }
        self.write_log.push(("storage".into(), key.to_string()));
        self.storage.insert(key.to_string(), value.to_string());
        Ok(())
    }
}

impl FakeIo {
    fn poll_proc(&mut self, p: &mut FakeProc, now: u64) -> Result<Chunk, IoError> {
        if let Some(msg) = &p.failed {
            return Err(IoError::Failed(msg.clone()));
        }
        if let Some(exit) = p.exit {
            if p.out.is_empty() && p.err.is_empty() {
                return Ok(Chunk { exit: Some(exit), ..Chunk::default() });
            }
        } else {
            let chunks = self.transcripts.get(p.transcript).map(|t| t.chunks.clone()).unwrap_or_default();
            while let Some(c) = chunks.get(p.next_chunk) {
                let due = p.due_base_ms.saturating_add(c.after_ms);
                if due > now {
                    break;
                }
                p.due_base_ms = due;
                p.next_chunk += 1;
                let (out, err) = (self.substitute(&c.stdout), self.substitute(&c.stderr));
                p.total_out = p.total_out.saturating_add(u64::try_from(out.len()).unwrap_or(u64::MAX));
                p.total_err = p.total_err.saturating_add(u64::try_from(err.len()).unwrap_or(u64::MAX));
                p.out.push_str(&out);
                p.err.push_str(&err);
                match p.lossless {
                    Some(cap) => {
                        let cap = u64::from(cap);
                        if p.total_out > cap || p.total_err > cap {
                            let which = if p.total_out > cap { "stdout" } else { "stderr" };
                            let msg = format!("process {which} exceeded {} MiB limit", cap >> 20);
                            p.failed = Some(msg.clone());
                            p.exit = Some(Exit::Killed);
                            return Err(IoError::Failed(msg));
                        }
                    }
                    None => {
                        self.dropped = self
                            .dropped
                            .saturating_add(keep_tail(&mut p.out, TAIL_BYTES))
                            .saturating_add(keep_tail(&mut p.err, TAIL_BYTES));
                    }
                }
            }
        }
        let chunk_out = take_front(&mut p.out, POLL_BYTES);
        let chunk_err = take_front(&mut p.err, POLL_BYTES);
        let all_read = p.out.is_empty() && p.err.is_empty();
        let total = self.transcripts.get(p.transcript).map_or(0, |t| t.chunks.len());
        let mut exit = None;
        if all_read && p.exit.is_none() && p.next_chunk >= total {
            let e = self.transcripts.get(p.transcript).map_or(Exit::Code(0), |t| t.exit.exit());
            p.exit = Some(e);
            if e != Exit::Killed {
                let args = p.args.clone();
                self.apply_writes(p.transcript, &args);
            }
            exit = Some(e);
        } else if all_read && p.exit.is_some() {
            exit = p.exit;
        }
        Ok(Chunk { stdout: chunk_out, stderr: chunk_err, exit })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn(io: &mut FakeIo, args: &[&str], lossless: Option<u32>) -> Result<ProcId, IoError> {
        let s = Spawn {
            program: "bazel".into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: Vec::new(),
            lossless,
        };
        io.spawn("/w", &s)
    }

    fn drain(io: &mut FakeIo, id: ProcId) -> (String, String, Exit) {
        let (mut o, mut e) = (String::new(), String::new());
        for _ in 0..1000 {
            let c = io.poll(id).unwrap();
            o.push_str(&c.stdout);
            e.push_str(&c.stderr);
            if let Some(x) = c.exit {
                return (o, e, x);
            }
            io.advance(100);
        }
        panic!("no exit");
    }

    #[test]
    fn prefix_matching_rules() {
        let mut io = FakeIo::new();
        io.push_transcript(Transcript::simple(&["build", "--tool_tag="], "", "", 0));
        io.push_transcript(Transcript::simple(&["info"], "release 8.2.0\n", "", 0));
        assert!(spawn(&mut io, &["build", "--tool_tag"], None).is_err(), "`=` prefix needs the `=`");
        assert_eq!(io.unmatched().len(), 1);
        let a = spawn(&mut io, &["build", "--tool_tag=gleisdreieck:0.1.0", "//..."], None).unwrap();
        let b = spawn(&mut io, &["info", "release"], None).unwrap();
        assert_ne!(a, b);
        // Each transcript is used once.
        assert!(spawn(&mut io, &["info"], None).is_err());
        assert!(io.unused_transcripts().is_empty());
        assert_eq!(drain(&mut io, b).0, "release 8.2.0\n");
    }

    #[test]
    fn chunks_arrive_by_time_and_exit_last() {
        let mut io = FakeIo::new();
        io.push_transcript(Transcript::simple(&["x"], "", "a\n", 3).chunk(1000, "out\n", "b\n"));
        let id = spawn(&mut io, &["x"], None).unwrap();
        let c = io.poll(id).unwrap();
        assert_eq!((c.stderr.as_str(), c.exit), ("a\n", None));
        io.advance(999);
        assert_eq!(io.poll(id).unwrap(), Chunk::default());
        io.advance(1);
        let c = io.poll(id).unwrap();
        assert_eq!((c.stdout.as_str(), c.stderr.as_str(), c.exit), ("out\n", "b\n", Some(Exit::Code(3))));
        // Further polls repeat the exit; release frees the handle.
        assert_eq!(io.poll(id).unwrap().exit, Some(Exit::Code(3)));
        assert_eq!(io.live_handles(), vec![id]);
        io.release(id);
        assert!(io.live_handles().is_empty());
        assert!(matches!(io.poll(id), Err(IoError::NotFound(_))));
        assert_eq!(io.released(), &[id]);
    }

    #[test]
    fn one_mib_per_stream_per_poll_utf8_safe() {
        let mut io = FakeIo::new();
        let big = "ä".repeat(700_000); // 1.4 MB, two bytes per char
        io.push_transcript(Transcript::simple(&["q"], &big, "", 0));
        let id = spawn(&mut io, &["q"], Some(128 << 20)).unwrap();
        let c1 = io.poll(id).unwrap();
        assert!(c1.stdout.len() <= POLL_BYTES && c1.stdout.len() >= POLL_BYTES - 1);
        assert!(c1.exit.is_none());
        let c2 = io.poll(id).unwrap();
        assert_eq!(c1.stdout.len() + c2.stdout.len(), big.len());
        assert_eq!(c2.exit, Some(Exit::Code(0)));
    }

    #[test]
    fn tail_mode_drops_unpolled_output_lossless_does_not() {
        let mut io = FakeIo::new();
        let two_mib = "x".repeat(2 << 20);
        io.push_transcript(Transcript::simple(&["t"], "", &two_mib, 0));
        io.push_transcript(Transcript::simple(&["l"], &two_mib, "", 0));
        let t = spawn(&mut io, &["t"], None).unwrap();
        let (_, err, _) = drain(&mut io, t);
        assert_eq!(err.len(), TAIL_BYTES);
        assert_eq!(io.dropped_bytes(), 1 << 20);
        let l = spawn(&mut io, &["l"], Some(64 << 20)).unwrap();
        assert_eq!(drain(&mut io, l).0.len(), 2 << 20);
    }

    #[test]
    fn lossless_cap_kills() {
        let mut io = FakeIo::new();
        io.push_transcript(Transcript::simple(&["q"], &"y".repeat(2 << 20), "", 0));
        let id = spawn(&mut io, &["q"], Some(1 << 20)).unwrap();
        let e = io.poll(id).unwrap_err();
        assert_eq!(e, IoError::Failed("process stdout exceeded 1 MiB limit".into()));
        assert!(io.poll(id).is_err());
    }

    #[test]
    fn kill_and_handle_limit() {
        let mut io = FakeIo::new();
        for _ in 0..9 {
            io.push_transcript(Transcript::simple(&["s"], "", "", 0).chunk(60_000, "", "late\n"));
        }
        let ids: Vec<ProcId> = (0..8).map(|_| spawn(&mut io, &["s"], None).unwrap()).collect();
        assert!(matches!(spawn(&mut io, &["s"], None), Err(IoError::Failed(_))), "9th handle refused");
        assert_eq!(io.max_live_handles(), 8);
        io.kill(ids[0]).unwrap();
        assert_eq!(io.poll(ids[0]).unwrap().exit, Some(Exit::Killed));
        // Killed but unreleased handles still count.
        assert!(spawn(&mut io, &["s"], None).is_err());
        io.release(ids[0]);
        assert!(spawn(&mut io, &["s"], None).is_ok());
        assert_eq!(io.killed(), &[ids[0]]);
    }

    #[test]
    fn capabilities_trust_and_injected_errors() {
        let mut io = FakeIo::new();
        io.push_transcript(Transcript::simple(&["v"], "", "", 0));
        io.revoke("process:bazel");
        assert_eq!(spawn(&mut io, &["v"], None), Err(IoError::Denied("process:bazel".into())));
        io.grant("process:bazel");
        io.set_trusted("/w", false);
        assert!(matches!(spawn(&mut io, &["v"], None), Err(IoError::Invalid(m)) if m.contains("Restricted")));
        io.set_trusted("/w", true);
        io.fail_next_spawn(IoError::Denied("pin changed".into()));
        assert_eq!(spawn(&mut io, &["v"], None), Err(IoError::Denied("pin changed".into())));
        assert!(spawn(&mut io, &["v"], None).is_ok());
    }

    #[test]
    fn writes_from_arg_and_abs_with_placeholders() {
        let mut io = FakeIo::new();
        io.push_transcript(
            Transcript::simple(&["build"], "", "", 0)
                .write_from_arg("--build_event_json_file", "{\"ws\":\"$WORKSPACE\"}\n")
                .write_abs("$EXEC_ROOT/bazel-out/a.intellij-info.txt", "{}"),
        );
        let bep = format!("{FAKE_DATA}/bep-x-0.json");
        let id = spawn(&mut io, &["build", &format!("--build_event_json_file={bep}")], None).unwrap();
        assert_eq!(io.data_file("bep-x-0.json"), None, "written only at exit");
        drain(&mut io, id);
        assert_eq!(io.data_file("bep-x-0.json"), Some("{\"ws\":\"/fake/ws\"}\n"));
        let info = format!("{FAKE_EXEC_ROOT}/bazel-out/a.intellij-info.txt");
        assert_eq!(io.external_file(&info), Some("{}"));
        // External reads need a covering grant; the data dir is always readable.
        assert!(matches!(io.read_external(&info), Err(IoError::Denied(_))));
        assert_eq!(io.stat_external(&bep), Ok(Some(18)));
        io.grant(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
        assert_eq!(io.read_external(&info).unwrap(), "{}");
        assert_eq!(io.stat_external(FAKE_OUTPUT_BASE), Ok(Some(0)));
        assert_eq!(io.stat_external(&format!("{FAKE_OUTPUT_BASE}/nope")), Ok(None));
        // `--flag value` form.
        assert_eq!(flag_value(&["--f".into(), "v".into()], "--f").as_deref(), Some("v"));
        assert_eq!(flag_value(&["--f".into()], "--f"), None);
    }

    #[test]
    fn project_files_globs_and_data() {
        let mut io = FakeIo::new();
        io.add_project_file("/w", "BUILD.bazel", "");
        io.add_project_file("/w", "a/b/BUILD", "");
        io.add_project_file("/w", "a/BUILD.md", "");
        assert_eq!(io.project_exists("/w", "a"), Ok(true));
        assert_eq!(io.project_exists("/w", "MODULE.bazel"), Ok(false));
        assert_eq!(io.find_project_files("/w", "**/BUILD", 10).unwrap(), vec!["a/b/BUILD"]);
        assert_eq!(io.find_project_files("/w", "**/BUILD.bazel", 10).unwrap(), vec!["BUILD.bazel"]);
        assert_eq!(io.find_project_files("/w", "**/BUILD*", 1).unwrap().len(), 1);
        io.revoke("project.write");
        assert!(matches!(io.write_project_file("/w", "x", "y"), Err(IoError::Denied(_))));
        io.grant("project.write");
        io.write_project_file("/w", ".bazelbsp/x", "y").unwrap();
        assert_eq!(io.read_project_file("/w", ".bazelbsp/x").unwrap(), "y");
        assert!(io.read_data("a/b").is_err());
        assert_eq!(io.read_data("nope"), Ok(None));
        assert!(glob_match("a/*.bzl", "a/defs.bzl") && !glob_match("a/*.bzl", "a/b/defs.bzl"));
        assert!(glob_match("**", "x/y") && glob_match("?.txt", "a.txt") && !glob_match("?.txt", "ab.txt"));
    }

    #[test]
    fn transcript_files_load() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/command/transcripts");
        let mut io = FakeIo::from_transcripts(dir);
        assert!(io.load_errors().is_empty(), "{:?}", io.load_errors());
        assert_eq!(io.unused_transcripts(), vec!["01-query.json".to_string(), "02-build.json".to_string()]);
        let id = spawn(&mut io, &["build", "--build_event_json_file=/fake/data/bep.json", "//..."], None).unwrap();
        let (_, _, exit) = drain(&mut io, id);
        assert_eq!(exit, Exit::Code(1));
        assert!(io.data_file("bep.json").is_some_and(|t| t.contains("/fake/ws")));
        let missing = FakeIo::from_transcripts("/nonexistent/transcripts");
        assert_eq!(missing.load_errors().len(), 1);
    }

    /// Every WP12a recording (`fixtures/recorded/bazel-<ver>/<ws>/transcripts`) loads, is matched by its own recorded
    /// argv, replays with the recorded duration (relative `after_ms`), ends with the recorded exit and applies its
    /// `writes`.
    #[test]
    fn recorded_transcripts_replay() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/recorded");
        let mut dirs: Vec<std::path::PathBuf> = Vec::new();
        for ver in std::fs::read_dir(root).unwrap().filter_map(Result::ok) {
            let Ok(wss) = std::fs::read_dir(ver.path()) else { continue };
            for ws in wss.filter_map(Result::ok) {
                let t = ws.path().join("transcripts");
                if t.is_dir() {
                    dirs.push(t);
                }
            }
        }
        dirs.sort();
        assert!(!dirs.is_empty(), "no recordings under {root}");
        let mut replayed = 0;
        for dir in dirs {
            let dir_s = dir.display().to_string();
            let mut io = FakeIo::from_transcripts(&dir_s);
            assert!(io.load_errors().is_empty(), "{:?}", io.load_errors());
            let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(Result::ok).map(|e| e.path()).collect();
            files.sort();
            for f in files.iter().filter(|p| p.extension().is_some_and(|x| x == "json")) {
                let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
                let argv: Vec<String> =
                    raw["argv"].as_array().unwrap().iter().map(|a| io.substitute(a.as_str().unwrap())).collect();
                let name = f.file_name().unwrap().to_string_lossy().into_owned();
                let t = io.transcripts.iter().find(|t| t.name == name).unwrap().clone();
                let sum: u64 = t.chunks.iter().map(|c| c.after_ms).sum();
                if let Some(d) = raw["duration_ms"].as_u64() {
                    assert_eq!(sum, d, "{name}: after_ms are relative delays");
                }
                let s = Spawn { program: "bazel".into(), args: argv, env: Vec::new(), lossless: Some(128 << 20) };
                let id = io.spawn("/w", &s).unwrap_or_else(|e| panic!("{dir_s}/{name}: {e}"));
                assert_eq!(io.spawned().last().unwrap().transcript, name);
                let start = io.now_ms();
                let exit = loop {
                    let c = io.poll(id).unwrap();
                    if let Some(x) = c.exit {
                        break x;
                    }
                    io.advance(1);
                };
                io.release(id);
                let elapsed = io.now_ms() - start;
                assert!(elapsed >= sum && elapsed <= sum + 64, "{name}: {elapsed} ms vs {sum} ms");
                assert_eq!(exit, t.exit.exit(), "{name}");
                for w in &t.writes {
                    let path = match (&w.from_arg, &w.abs) {
                        (Some(flag), _) => flag_value(&s.args, flag).unwrap(),
                        (None, Some(abs)) => io.substitute(abs),
                        (None, None) => continue,
                    };
                    let present = match gd_core::paths::strip_root(FAKE_DATA, &path) {
                        Some(n) => io.data_file(n).is_some(),
                        None => io.external_file(&path).is_some(),
                    };
                    assert!(present, "{name}: write {path}");
                }
                replayed += 1;
            }
            assert!(io.unused_transcripts().is_empty());
            assert!(io.live_handles().is_empty());
        }
        assert!(replayed >= 20, "{replayed}");
    }

    #[test]
    fn transcript_exit_forms() {
        let t: Transcript = serde_json::from_str(r#"{"argv_prefix":["a"],"exit":"killed"}"#).unwrap();
        assert_eq!(t.exit.exit(), Exit::Killed);
        let t: Transcript = serde_json::from_str(r#"{"argv_prefix":["a"]}"#).unwrap();
        assert_eq!(t.exit.exit(), Exit::Code(0));
    }
}
