//! Daemon-native analysis sync (docs/DESIGN-v3-daemon.md §5.4.3 T2, §5.4.4 T3, §5.10 model files and run
//! configurations, D28; WP24b), plus the wiring of everything WP24b owns (engine thread, runs, job methods).
//!
//! - [`t2`]: scoped aspect sync — project view → scope from the T1 index (`Snapshot::scope_iter`), closure estimate
//!   and guard ([`scope`]), dependency-first adaptive shards ([`shards`]) run as preemptible P2 (or P0) lanes jobs,
//!   BEP tailed while Bazel runs, info files parsed by a thread pool ([`infos_pool`]), one aspect commit per shard
//!   (`aspect_gen`, `AnalysisReady`), BEP file deleted after the commit, OOM halving, resume after a crash; then the
//!   model ([`model`]), model files with the cross-mode ownership ledger and the sync diagnostics ([`diags`]).
//! - [`t3`]: on-demand analysis of opened files (coalesced, P0), with the `sync_flags` rule ([`flags`]).
//! - [`prep`]: S1–S6 (project view, `bazel info`, options probe, gazelle, repository mapping, aspect files), shared by
//!   T2 and T3 and cached per root.
//! - [`runconfigs`]: `runconfigs.list` (top-k) / `runconfigs.for_target`.
//! - [`rpc`]: the method handlers and the [`Wiring`] the integrator adds to `main.rs`.
//!
//! The index is reached through [`IndexAccess`] (snapshots for reads, `put_aspect` for the per-shard commits): the
//! store writer is WP23's; [`LocalIndex`] is a self-contained implementation over a `gd_store::Store` (tests, and
//! production until WP23's writer implements the trait).

pub mod bazel;
pub mod bazel_lock;
pub mod diags;
pub mod flags;
pub mod gensrc;
pub mod infos_pool;
pub mod jobs;
pub mod libjars;
pub mod lsp_client;
pub mod lsp_state;
pub mod model;
pub mod prep;
pub mod repos;
pub mod rpc;
pub mod runconfigs;
pub mod scope;
pub mod selfcheck;
pub mod shards;
pub mod t2;
pub mod t3;
pub mod view;
pub mod zip;

pub use rpc::Wiring;

use crate::lanes::{Audience, EventSink, Lanes};
use crate::query::handlers::QueryContext;
use crate::server::RootConsent;
use gd_proto::{Event, FileDiags, JobId, JobKind, Level, Outcome, Phase, UiAction};
use gd_store::Snapshot;
use gd_sync::reduce::InfoSummary;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// `--tool_tag` value of daemon commands (Appendix A of DESIGN.md: `gleisdreieck:<version>`).
pub const TOOL_TAG: &str = concat!("gleisdreieck:", env!("CARGO_PKG_VERSION"));

/// The index as the sync sees it: read snapshots and the aspect commit point (§5.6.7 `put_aspect`).
pub trait IndexAccess: Send + Sync {
    /// The current snapshot (`None` before T0/T1 produced one).
    fn snapshot(&self) -> Option<Arc<Snapshot>>;
    /// Commits aspect summaries; returns the new aspect generation.
    fn put_aspect(&self, batch: Vec<InfoSummary>) -> Result<u64, String>;
}

/// [`IndexAccess`] over an owned `gd_store::Store` (one writer behind a mutex); each commit installs the new
/// snapshot into the query handlers' [`QueryContext`] when one is given.
pub struct LocalIndex {
    store: Mutex<gd_store::Store>,
    query: Option<Arc<QueryContext>>,
}

impl LocalIndex {
    /// Wraps `store`.
    pub fn new(store: gd_store::Store, query: Option<Arc<QueryContext>>) -> LocalIndex {
        if let Some(q) = &query {
            q.install(store.snapshot());
        }
        LocalIndex { store: Mutex::new(store), query }
    }

    /// Runs `f` with the store (tests: building a base).
    pub fn with_store<R>(&self, f: impl FnOnce(&mut gd_store::Store) -> R) -> R {
        let mut g = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let r = f(&mut g);
        if let Some(q) = &self.query {
            q.install(g.snapshot());
        }
        r
    }
}

impl IndexAccess for LocalIndex {
    fn snapshot(&self) -> Option<Arc<Snapshot>> {
        Some(self.store.lock().unwrap_or_else(|e| e.into_inner()).snapshot())
    }

    fn put_aspect(&self, batch: Vec<InfoSummary>) -> Result<u64, String> {
        let mut g = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let ag = g.put_aspect(batch).map_err(|e| format!("{e:?}"))?;
        if let Some(q) = &self.query {
            q.install(g.snapshot());
        }
        Ok(ag)
    }
}

/// Paths and tunables.
#[derive(Debug, Clone)]
pub struct SyncConfig {
    /// Canonical workspace.
    pub workspace: PathBuf,
    /// Daemon state directory.
    pub state_dir: PathBuf,
    /// Bazel program (engine spawns; lanes jobs use the lanes' program).
    pub program: PathBuf,
    /// Extra environment of Bazel children (`daemon.toml [env]`).
    pub env: Vec<(String, String)>,
    /// Info-file parser threads (`clamp(cores/2, 2, 8)`, §5.2).
    pub info_threads: usize,
    /// Target wall time of a T2 shard (adaptive size, §5.4.3: 5 s).
    pub shard_target: Duration,
    /// T3 coalescing window (§5.4.4: 400 ms).
    pub t3_window: Duration,
    /// T2 shards are used above this many scope targets (§5.4.3: 5 000).
    pub shard_threshold: usize,
    /// Where gopls finds the global `gopackagesdriver` shim ([`crate::go_shim`]): the language servers' search
    /// directories and the install directory. `None` (tests, default) = never installed by a sync.
    pub go_shim: Option<(Vec<PathBuf>, Option<PathBuf>)>,
}

impl SyncConfig {
    /// Defaults for a daemon.
    pub fn new(workspace: impl Into<PathBuf>, state_dir: impl Into<PathBuf>, program: impl Into<PathBuf>) -> Self {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        SyncConfig {
            workspace: workspace.into(),
            state_dir: state_dir.into(),
            program: program.into(),
            env: Vec::new(),
            info_threads: (cores / 2).clamp(2, 8),
            shard_target: Duration::from_secs(5),
            t3_window: Duration::from_millis(400),
            shard_threshold: 5_000,
            go_shim: None,
        }
    }

    /// `<state>/sync/<h>/`: the per-root files.
    pub fn root_dir(&self, root: &str) -> PathBuf {
        self.state_dir.join("sync").join(gd_proto::paths::hash16(root))
    }

    /// `<runs_dir>`: BEP files of plugin runs (`run.bep_poll`, §6.6).
    pub fn runs_dir(&self) -> PathBuf {
        crate::runs::runs_dir(&self.state_dir)
    }
}

/// What the daemon keeps per root on disk (`<state>/sync/<h>/meta.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RootMeta {
    /// The root.
    pub root: String,
    /// The ownership ledger (§5.10, E-15): root-relative path → fnv1a64 of the text last written by us (daemon or,
    /// merged from `RootOpen.written`, the in-IDE fallback).
    pub written: BTreeMap<String, u64>,
    /// Once-per-project notifications shown.
    pub onboarding: BTreeMap<String, bool>,
    /// Last committed T2 (ms since the epoch).
    pub last_sync_ms: Option<u64>,
    /// Last committed T2 was partial (errors).
    pub partial: bool,
    /// Targets of the last committed T2 (scope roots).
    pub synced_targets: u64,
    /// `bazel info release` of the last T2.
    pub bazel_release: Option<String>,
    /// Package prefix (`""` or `"sub/"`) of the last T2.
    pub prefix: String,
    /// The last T2 built outputs ("Build and Sync").
    pub built: bool,
    /// The effective Bazel configuration of the last sync (docs/DESIGN-v4-lsp.md §1.2, D29).
    pub config: Option<gd_sync::config::EffectiveConfig>,
    /// The language-server state (§1.4).
    pub lsp: gd_sync::config::LspState,
    /// Why the last committed sync did not write (all) language-server files (0.2.1; fixed reason codes such as
    /// `no_jvm_targets_in_scope`, `user_owned:.classpath`, `user_edited:workspace.json`, `write_eclipse_off`,
    /// `no_project_write`, `write_error`; empty = everything written). The self-check fails with MODEL_NOT_WRITTEN_BY_LAST_SYNC on these.
    pub model_skip: Vec<String>,
    /// `(missing, total)` library jars of the model after the last sync's library-jar step (0.2.2; missing ones are
    /// left out of the files).
    pub jars_missing: Option<(u32, u32)>,
}

impl RootMeta {
    /// Loads `<dir>/meta.json` (default when missing or unreadable).
    pub fn load(dir: &Path, root: &str) -> RootMeta {
        let mut m: RootMeta =
            std::fs::read(dir.join("meta.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        m.root = root.to_string();
        m
    }

    /// Saves it atomically.
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::lifecycle::write_atomic(&dir.join("meta.json"), &json).map_err(|e| format!("meta.json: {e}"))
    }
}

/// In-memory per-root state.
#[derive(Default)]
pub struct RootEntry {
    /// The latest consent of any session (background work, events).
    pub consent: Option<RootConsent>,
    /// Sessions that have the root open.
    pub sessions: BTreeSet<u64>,
    /// Persisted meta (loaded on first use).
    pub meta: Option<RootMeta>,
    /// S1–S6 of the last sync (T3 reuses it).
    pub prepared: Option<Arc<prep::Prepared>>,
    /// Published diagnostics per set (`diagnostics.get`).
    pub diags: BTreeMap<String, Vec<FileDiags>>,
    /// Running T2.
    pub t2: Option<JobId>,
    /// The closure guard fired: (when, scope key) — an interactive sync of the same scope within 10 min counts as
    /// [Sync anyway].
    pub guard: Option<(Instant, u64)>,
    /// The resume notification was shown in this daemon run.
    pub resume_notified: bool,
    /// "No sync with the daemon yet" was offered (once per daemon run and root; 0.2.1).
    pub first_sync_offered: bool,
    /// `analysis:<pkg>` notifications shown in this daemon run.
    pub asked: BTreeSet<String>,
    /// Run-configuration cache.
    pub runconfigs: Option<runconfigs::Cached>,
    /// "Your sync flags differ" was shown.
    pub flags_noted: bool,
    /// An options check ([`lsp_state::check_options`]) runs.
    pub lsp_check: bool,
    /// The options were checked once in this daemon run (`root.open`).
    pub lsp_checked_on_open: bool,
    /// The last options check started from `analysis.hint`.
    pub lsp_hint_check: Option<Instant>,
    /// The scope bits of `analysis.hint`: (index generation, patterns key, bits) — `scope_iter` over a large view
    /// costs seconds at 1 M targets, so it runs once per generation, not per focus change (§5.8 "scope bitsets").
    pub hint_bits: Option<(u64, u64, Arc<gd_store::ScopeBits>)>,
}

/// Shared state of every WP24b piece.
pub struct Ctx {
    /// Configuration.
    pub cfg: SyncConfig,
    /// The lanes.
    pub lanes: Arc<Lanes>,
    /// The index.
    pub index: Arc<dyn IndexAccess>,
    /// Event sink (the server's hub once it runs).
    pub sink: Arc<dyn EventSink>,
    /// Composite jobs.
    pub jobs: jobs::Jobs,
    roots: Mutex<BTreeMap<String, RootEntry>>,
    /// The engine thread.
    pub engine: OnceLock<crate::engine_thread::EngineHandle>,
    /// The T3 coalescer.
    pub t3: OnceLock<t3::T3Handle>,
}

impl Ctx {
    /// A context (no engine thread, no T3 coalescer yet: see [`Wiring`]).
    pub fn new(cfg: SyncConfig, lanes: Arc<Lanes>, index: Arc<dyn IndexAccess>, sink: Arc<dyn EventSink>) -> Ctx {
        Ctx {
            cfg,
            lanes,
            index,
            sink,
            jobs: jobs::Jobs::default(),
            roots: Mutex::new(BTreeMap::new()),
            engine: OnceLock::new(),
            t3: OnceLock::new(),
        }
    }

    /// Runs `f` with the entry of `root` (created on first use).
    pub fn with_root<R>(&self, root: &str, f: impl FnOnce(&mut RootEntry) -> R) -> R {
        let mut g = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        f(g.entry(root.to_string()).or_default())
    }

    /// Roots known to the context.
    pub fn root_names(&self) -> Vec<String> {
        self.roots.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect()
    }

    /// The persisted meta of `root` (loaded once).
    pub fn meta(&self, root: &str) -> RootMeta {
        let dir = self.cfg.root_dir(root);
        self.with_root(root, |e| e.meta.get_or_insert_with(|| RootMeta::load(&dir, root)).clone())
    }

    /// Changes and saves the meta of `root`.
    pub fn update_meta(&self, root: &str, f: impl FnOnce(&mut RootMeta)) -> Result<(), String> {
        let dir = self.cfg.root_dir(root);
        self.with_root(root, |e| {
            let m = e.meta.get_or_insert_with(|| RootMeta::load(&dir, root));
            f(m);
            m.save(&dir)
        })
    }

    /// The latest consent of `root`.
    pub fn consent(&self, root: &str) -> Option<RootConsent> {
        self.with_root(root, |e| e.consent.clone())
    }

    // ---------------------------------------------------------------------------------------------- events

    /// Emits an event.
    pub fn emit(&self, to: Audience, ev: Event) {
        self.sink.emit(to, ev);
    }

    /// The audience of a job: its session when known, else the root.
    pub fn audience(root: &str, session: Option<u64>) -> Audience {
        match session {
            Some(s) if s != 0 => Audience::Session { session: s, root: Some(root.to_string()) },
            _ => Audience::Root(root.to_string()),
        }
    }

    /// `Status` of a root.
    pub fn status(&self, root: &str, text: &str, tooltip: &str, phase: Phase, busy: bool) {
        let ev = Event::Status { text: text.to_string(), tooltip: tooltip.to_string(), phase, busy };
        self.emit(Audience::Root(root.to_string()), ev);
    }

    /// `Notify`.
    pub fn notify(
        &self,
        to: Audience,
        level: Level,
        title: &str,
        body: &str,
        actions: Vec<UiAction>,
        key: Option<&str>,
    ) {
        let ev = Event::Notify {
            level,
            title: title.to_string(),
            body: body.to_string(),
            actions,
            key: key.map(str::to_string),
        };
        self.emit(to, ev);
    }

    /// Output of a job: appended to its log and sent to its session.
    pub fn output(&self, job: JobId, to: Audience, text: &str) {
        self.jobs.log(job, text);
        let ev = Event::Output {
            channel: gd_proto::Channel::Bazel,
            job: Some(job),
            text: text.to_string(),
            truncated: false,
        };
        self.emit(to, ev);
    }

    /// `JobStarted`.
    pub fn job_started(&self, job: JobId, kind: JobKind, title: &str, to: Audience, session: u64) {
        self.emit(to, Event::JobStarted { job, kind, title: title.to_string(), owner_session: session });
    }

    /// `JobFinished` (also to the root's other sessions as a status refresh) and the job table entry.
    pub fn job_finished(&self, job: JobId, kind: JobKind, ok: bool, outcome: Outcome, to: Audience) {
        self.jobs.finish(job);
        self.emit(to, Event::JobFinished { job, kind, ok, outcome });
    }

    /// Publishes a diagnostics set of a root (parts of ≤ 500 files / ≤ 256 KiB, §4.4) and keeps it for
    /// `diagnostics.get`.
    pub fn publish_diags(&self, root: &str, set: gd_proto::DiagSet, files: Vec<FileDiags>) {
        let key = format!("{set:?}");
        self.with_root(root, |e| {
            e.diags.insert(key, files.clone());
        });
        let parts = diags::split_parts(files);
        let n = u16::try_from(parts.len()).unwrap_or(u16::MAX);
        for (i, part) in parts.into_iter().enumerate() {
            let ev = Event::Diagnostics {
                set,
                files: part,
                replace: true,
                part: u16::try_from(i).unwrap_or(u16::MAX),
                parts: n,
            };
            self.emit(Audience::Root(root.to_string()), ev);
        }
    }
}

/// `"1 error"`, `"3 errors"`.
pub fn plural(n: u64, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// `12,345`.
pub fn group_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A `UiAction` without argument.
pub fn action(label: &str, command: &str) -> UiAction {
    UiAction { label: label.to_string(), command: command.to_string(), arg: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_roundtrip_and_helpers() {
        let d = std::env::temp_dir().join(format!("gd24b-meta-{}", std::process::id()));
        let mut m = RootMeta::load(&d, "/r");
        assert_eq!(m.root, "/r");
        m.written.insert(".classpath".into(), 7);
        m.save(&d).unwrap();
        assert_eq!(RootMeta::load(&d, "/r").written[".classpath"], 7);
        assert_eq!(group_thousands(1_234_567), "1,234,567");
        assert_eq!(group_thousands(12), "12");
        assert_eq!(plural(1, "error"), "1 error");
        assert_eq!(plural(2, "error"), "2 errors");
        let _ = std::fs::remove_dir_all(&d);
    }
}
