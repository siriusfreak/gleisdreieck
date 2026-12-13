//! T0 walk, T1 full/lazy/delta, change detection and reconciliation, external repos, records, worktree seeding
//! (docs/DESIGN-v3-daemon.md §5.4.1, §5.4.2, §5.5, §5.6.8). Owner: WP23.
//!
//! One **indexer thread** (background QoS, §5.2) owns the [`gd_store::Store`] (it is the store writer) and the
//! [`T0State`]; everything else talks to it through a channel:
//! - the T0 walk runs on its own scoped worker threads and reports back ([`t0_walk`]);
//! - Bazel runs through the lanes ([`crate::lanes::Lanes`], WP22b): the authoritative package list and the full-T1
//!   shards are P2 jobs on the index lane, lazy fills and deltas P1 jobs ([`t1_full`], [`t1_delta`]); their bodies
//!   parse stdout on the runner's reader threads ([`records`]) and send package records to the indexer thread;
//! - RPC handlers ([`rpc`], `query::handlers`) send touches, file changes and re-index requests.
//!
//! Every commit installs the new snapshot into the [`QueryContext`] and emits `IndexChanged`. State on disk:
//! `<state>/index/` (the store), `<state>/t0/state.json` (packages, `.bzl` files, what each package was indexed
//! with), `<state>/t0/MODULE.bazel.lock` (the lockfile as last seen, for the per-repository diff) and
//! `<state>/jobs/t1.json` (the resume point of a full T1, S-5).

pub mod changes;
pub mod extrepo;
pub mod records;
pub mod rpc;
pub mod scan;
pub mod seed;
pub mod t0_walk;
pub mod t1_delta;
pub mod t1_full;

#[cfg(test)]
mod tests;

use crate::lanes::{Audience, EventSink, Lanes};
use crate::query::handlers::QueryContext;
use crate::server::{DaemonState, StatusLine};
use gd_bazel_cli::index_query::IndexFormat;
use gd_index::{EdgeMask, KindFilter, PageReq, TargetFlags};
use gd_proto::{ChangeScope, Event, IndexStats, Phase};
use gd_store::{CancelToken, Direction, PackageRecord, PkgState, Snapshot, Store, StoreConfig, TargetRecord};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use t0_walk::{PkgIx, T0State};

/// `IndexChanged` lists at most this many packages, else `All` (§4.4).
pub const MAX_CHANGED_PACKAGES: usize = 1000;

/// Format tag of what a full T1 indexes (attribute list + record format); a different value forces a full T1.
pub fn attrs_hash() -> u64 {
    gd_core::fnv1a64(format!("wp23-1|{}", gd_bazel_cli::index_query::INDEX_ATTRS).as_bytes())
}

/// Indexer configuration.
#[derive(Debug, Clone)]
pub struct IndexConfig {
    /// Canonical workspace root.
    pub workspace: PathBuf,
    /// Daemon state directory.
    pub state_dir: PathBuf,
    /// Store configuration (`<state>/index`).
    pub store: StoreConfig,
    /// Query output format (`streamed_proto` after WP29; fake-bazel speaks JSON only).
    pub format: IndexFormat,
    /// Packages per full-T1 shard (§5.4.2: ≤ 3 000).
    pub shard_packages: usize,
    /// Packages per lazy query (≤ 200).
    pub lazy_packages: usize,
    /// Packages per delta batch (≤ 500).
    pub delta_packages: usize,
    /// Lazy coalescing window (100 ms).
    pub lazy_window: Duration,
    /// Debounce of BUILD/`.bzl`/config changes (2 s).
    pub debounce: Duration,
    /// Debounce of source-file creations/deletions (10 s).
    pub debounce_src: Duration,
    /// "Unchanged on disk for" rule of wide `.bzl` closures and huge packages (10 s, S-6/S-7).
    pub settle_wide: Duration,
    /// Idle reconciliation period (10 min; `Duration::ZERO` = off).
    pub reconcile_every: Duration,
    /// Start the full T1 automatically when the index needs one.
    pub auto_full: bool,
    /// The `git` program (`None` = `git` on `PATH`, or none).
    pub git: Option<PathBuf>,
    /// Walk threads (0 = available parallelism).
    pub walk_threads: usize,
    /// Seed a missing index from a sibling worktree (§5.6.8).
    pub seed: bool,
    /// Background QoS for the indexer and walk threads.
    pub background: bool,
}

impl IndexConfig {
    /// Defaults of the design for `workspace` with state in `state_dir`.
    pub fn new(workspace: impl Into<PathBuf>, state_dir: impl Into<PathBuf>) -> IndexConfig {
        let state_dir = state_dir.into();
        IndexConfig {
            workspace: workspace.into(),
            store: StoreConfig::new(state_dir.join("index")),
            state_dir,
            format: match std::env::var("GLEISDREIECK_T1_FORMAT").as_deref() {
                Ok("json") => IndexFormat::Json,
                _ => IndexFormat::Proto,
            },
            shard_packages: gd_bazel_cli::index_query::MAX_SHARD_PACKAGES,
            lazy_packages: gd_bazel_cli::index_query::MAX_LAZY_PACKAGES,
            delta_packages: 500,
            lazy_window: Duration::from_millis(100),
            debounce: Duration::from_secs(2),
            debounce_src: Duration::from_secs(10),
            settle_wide: Duration::from_secs(10),
            reconcile_every: Duration::from_secs(600),
            auto_full: true,
            git: None,
            walk_threads: 0,
            seed: true,
            background: true,
        }
    }

    /// `<state>/t0/state.json`.
    pub fn t0_path(&self) -> PathBuf {
        self.state_dir.join("t0").join("state.json")
    }

    /// `<state>/t0/MODULE.bazel.lock` (the lockfile as last seen).
    pub fn lock_copy(&self) -> PathBuf {
        self.state_dir.join("t0").join("MODULE.bazel.lock")
    }

    /// `<state>/jobs/t1.json`.
    pub fn t1_job_path(&self) -> PathBuf {
        self.state_dir.join("jobs").join("t1.json")
    }

    /// `<state>/shards/` (query files).
    pub fn shard_dir(&self) -> PathBuf {
        self.state_dir.join("shards")
    }
}

/// What `status`/`index.stats` show of the indexer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IxStatus {
    /// Phase.
    pub phase: Phase,
    /// Status text ("Index: …").
    pub text: String,
    /// Tooltip details.
    pub tooltip: String,
    /// A full T1 completed.
    pub t1_complete: bool,
    /// Git HEAD at index time.
    pub commit: Option<String>,
    /// Last base build (ms since the epoch).
    pub built_at_ms: u64,
    /// Index bytes on disk (refreshed after commits).
    pub disk_bytes: u64,
    /// Source-file extensions (`RootState.src_exts`).
    pub src_exts: Vec<String>,
    /// Packages of the current full T1 done / total.
    pub progress: Option<(u64, u64)>,
    /// Parse errors of query records (status tooltip, §5.4.2).
    pub parse_errors: u64,
    /// The last T0 walk's errors (EPERM, F-m8).
    pub walk_errors: Vec<String>,
    /// Worktree the index was seeded from.
    pub seeded_from: Option<String>,
}

/// Monotonic `query_seq` (S-5): strictly increasing and above every value of earlier daemon runs (micros since the
/// epoch as a floor).
#[derive(Debug, Default)]
pub struct SeqGen(AtomicU64);

impl SeqGen {
    /// The next value.
    pub fn next(&self) -> u64 {
        let now =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64);
        let mut cur = self.0.load(Ordering::SeqCst);
        loop {
            let v = now.max(cur + 1);
            match self.0.compare_exchange(cur, v, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return v,
                Err(c) => cur = c,
            }
        }
    }
}

type Gate = Arc<dyn Fn() -> bool + Send + Sync>;

/// State shared between the indexer thread and its callers.
pub struct IxShared {
    busy: AtomicBool,
    status: Mutex<IxStatus>,
    may_run: RwLock<Gate>,
    external_repos: AtomicBool,
    /// Messages handled (tests wait on it).
    pub handled: AtomicU64,
    /// Commits made (tests).
    pub commits: AtomicU64,
}

impl IxShared {
    /// Bazel may run for background work (consent mirror, §8.5).
    pub fn may_run(&self) -> bool {
        (self.may_run.read().unwrap_or_else(|e| e.into_inner()))()
    }

    /// The indexer status.
    pub fn status(&self) -> IxStatus {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn update(&self, f: impl FnOnce(&mut IxStatus)) {
        f(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

/// What a re-index request covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reindex {
    /// Everything (full T1).
    All,
    /// These packages (delta).
    Packages(Vec<String>),
    /// One external repository.
    Repo(String),
    /// Stale/hint/failed packages + reconciliation (`sync.start{Quick}`).
    Quick,
}

/// Messages to the indexer thread.
pub(crate) enum Msg {
    Touch(Vec<String>),
    Changes { changes: Vec<gd_proto::FileChange>, reconcile: bool, reply: Option<Sender<gd_proto::FilesChangedReply>> },
    Reindex { what: Reindex, reply: Option<Sender<Result<u64, String>>> },
    RootOpened { first: bool },
    Walked { walk: Box<t0_walk::WalkResult>, purpose: WalkPurpose },
    PkgList(t1_full::PkgListEnd),
    Shard(t1_full::ShardMsg),
    Delta(Box<t1_delta::DeltaEnd>),
    Info(extrepo::InfoEnd),
    Names(extrepo::NamesEnd),
    PutAspect { batch: Vec<gd_sync::reduce::InfoSummary>, reply: Sender<Result<u64, String>> },
    Flush(Sender<()>),
    Stop,
}

/// Why a T0 walk ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WalkPurpose {
    /// Daemon start.
    Startup,
    /// Reconciliation without git (new packages).
    Rewalk,
}

/// The indexer handle (cheap to share).
pub struct Indexer {
    tx: Mutex<Sender<Msg>>,
    pub(crate) query: Option<Arc<QueryContext>>,
    shared: Arc<IxShared>,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
    cfg: IndexConfig,
    /// Called with the root of a `files.changed` that touches a `.bazelrc` or `MODULE.bazel.lock` (the sync's
    /// options check, docs/DESIGN-v4-lsp.md §1.4).
    config_hook: std::sync::OnceLock<ConfigHook>,
}

/// See [`Indexer::set_config_hook`].
pub type ConfigHook = Arc<dyn Fn(&str) + Send + Sync>;

/// A file whose change can change the effective Bazel options (an rc file, the module lockfile).
pub fn is_config_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == ".bazelrc" || name.ends_with(".bazelrc") || path == "MODULE.bazel.lock"
}

impl Indexer {
    /// Starts the indexer thread: opens (or seeds) the store, installs its snapshot into `query`, starts the T0
    /// walk; Bazel jobs run through `lanes` once `may_run` allows background work.
    pub fn start(
        cfg: IndexConfig,
        lanes: Arc<Lanes>,
        query: Arc<QueryContext>,
        state: Option<Arc<DaemonState>>,
        sink: Arc<dyn EventSink>,
    ) -> std::io::Result<Arc<Indexer>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let shared = Arc::new(IxShared {
            busy: AtomicBool::new(true),
            status: Mutex::new(IxStatus {
                phase: Phase::OpeningIndex,
                text: "Index: opening".into(),
                ..Default::default()
            }),
            may_run: RwLock::new(Arc::new(|| false)),
            external_repos: AtomicBool::new(true),
            handled: AtomicU64::new(0),
            commits: AtomicU64::new(0),
        });
        let ix = Arc::new(Indexer {
            tx: Mutex::new(tx.clone()),
            query: Some(query.clone()),
            shared: shared.clone(),
            join: Mutex::new(None),
            cfg: cfg.clone(),
            config_hook: std::sync::OnceLock::new(),
        });
        {
            let tx = Mutex::new(tx.clone());
            query.set_touch(move |keys| {
                let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Touch(keys));
            });
        }
        // The store's sort/merge/build threads take the indexer's class along (not the default class).
        crate::sys::install_store_worker_hook();
        let h = std::thread::Builder::new().name("gd-indexer".into()).spawn(move || {
            if cfg.background {
                crate::sys::set_background_qos();
            }
            match Driver::open(cfg, lanes, query, state, sink, shared.clone(), tx) {
                Ok(d) => d.run(rx),
                Err(e) => {
                    crate::lifecycle::log::line(&format!("index: cannot open the index: {e}"));
                    shared.update(|s| {
                        s.phase = Phase::Degraded { reason: format!("index: {e}") };
                        s.text = "Index: unavailable".into();
                    });
                    shared.busy.store(false, Ordering::SeqCst);
                }
            }
        })?;
        *ix.join.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
        Ok(ix)
    }

    fn send(&self, m: Msg) {
        let _ = self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(m);
    }

    /// The configuration.
    pub fn config(&self) -> &IndexConfig {
        &self.cfg
    }

    /// Shared state (status, counters).
    pub fn shared(&self) -> &Arc<IxShared> {
        &self.shared
    }

    /// Sets the background-work gate (the consent mirror, §8.5) and wakes the indexer.
    pub fn set_gate(&self, gate: impl Fn() -> bool + Send + Sync + 'static) {
        *self.shared.may_run.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(gate);
        self.send(Msg::RootOpened { first: false });
    }

    /// `indexExternalRepos` (workspace-level).
    pub fn set_external_repos(&self, on: bool) {
        self.shared.external_repos.store(on, Ordering::SeqCst);
    }

    /// Packages a request touched (lazy T1 fill when they have T0 data only, §5.4.2). Keys: `pkg` (main repository)
    /// or `@@repo//pkg` / `@repo` (external repository, implicit indexing when fetched).
    pub fn touch(&self, pkgs: Vec<String>) {
        if !pkgs.is_empty() {
            self.send(Msg::Touch(pkgs));
        }
    }

    /// Sets the hook of [`Indexer::config_changed`] (once).
    pub fn set_config_hook(&self, hook: ConfigHook) {
        let _ = self.config_hook.set(hook);
    }

    /// An rc file or the lockfile of `root` changed.
    pub fn config_changed(&self, root: &str) {
        if let Some(h) = self.config_hook.get() {
            h(root);
        }
    }

    /// `files.changed` (§5.5.1): queues the changes (debounced) or runs the reconciliation; waits up to `wait` for
    /// the count of affected packages.
    pub fn files_changed(
        &self,
        changes: Vec<gd_proto::FileChange>,
        reconcile: bool,
        wait: Duration,
    ) -> gd_proto::FilesChangedReply {
        let (tx, rx) = std::sync::mpsc::channel();
        self.send(Msg::Changes { changes, reconcile, reply: Some(tx) });
        rx.recv_timeout(wait).unwrap_or_default()
    }

    /// A re-index request; the job id of its first Bazel job (0 when nothing needs Bazel).
    pub fn reindex(&self, what: Reindex, wait: Duration) -> Result<u64, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.send(Msg::Reindex { what, reply: Some(tx) });
        rx.recv_timeout(wait).unwrap_or(Ok(0))
    }

    /// A root was opened (`first` = no session had it: reconciliation, §5.5.1 (b)).
    pub fn root_opened(&self, first: bool) {
        self.send(Msg::RootOpened { first });
    }

    /// Waits until the indexer handled everything sent before this call (tests, CLI).
    pub fn flush(&self, timeout: Duration) -> bool {
        let (tx, rx) = std::sync::mpsc::channel();
        self.send(Msg::Flush(tx));
        rx.recv_timeout(timeout).is_ok()
    }

    /// Busy (walking, committing, a full T1 in progress).
    pub fn busy(&self) -> bool {
        self.shared.busy.load(Ordering::SeqCst)
    }

    /// Stops the indexer (a full T1 in progress stays resumable) and joins its thread.
    pub fn shutdown(&self) {
        self.send(Msg::Stop);
        if let Some(h) = self.join.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
    }
}

/// The sync's view of the index (WP24b, §5.6.7): snapshots come from the query context, aspect commits run on the
/// indexer thread (the store's only writer) and install the new snapshot before they return.
impl crate::sync::IndexAccess for Indexer {
    fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.query.as_ref().and_then(|q| q.snapshot().ok())
    }

    fn put_aspect(&self, batch: Vec<gd_sync::reduce::InfoSummary>) -> Result<u64, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.send(Msg::PutAspect { batch, reply: tx });
        // The thread drops `tx` unanswered only when it stops (the daemon is shutting down).
        rx.recv().map_err(|_| "the indexer stopped before the aspect records were stored".to_string())?
    }
}

impl Drop for Indexer {
    fn drop(&mut self) {
        self.send(Msg::Stop);
    }
}

/// A queued lazy/delta batch waiting for the background gate or the in-flight limit.
#[derive(Debug, Clone)]
pub(crate) struct Batch {
    pub repo: String,
    pub packages: Vec<String>,
    pub prio: crate::lanes::Prio,
    pub why: &'static str,
}

/// The indexer thread's state.
pub(crate) struct Driver {
    pub cfg: IndexConfig,
    pub ws: String,
    pub store: Store,
    pub t0: T0State,
    pub t0_dirty: bool,
    pub t0_saved: Instant,
    pub lanes: Arc<Lanes>,
    pub query: Arc<QueryContext>,
    pub state: Option<Arc<DaemonState>>,
    pub sink: Arc<dyn EventSink>,
    pub shared: Arc<IxShared>,
    pub tx: Sender<Msg>,
    pub seq: Arc<SeqGen>,
    pub attempts: Arc<AtomicU32>,
    pub full: Option<t1_full::FullT1>,
    /// Full builds waiting to start (repo `""` = main), with the reason.
    pub full_queue: VecDeque<(String, String)>,
    pub lazy: t1_delta::Lazy,
    pub batches: VecDeque<Batch>,
    pub inflight: HashMap<u64, t1_delta::Inflight>,
    pub inflight_pkgs: HashSet<String>,
    /// Packages that changed again after their query was submitted: re-queried when that query ends (otherwise
    /// the second edit would be dropped by the in-flight de-duplication and the index would keep the first one).
    pub requery_after: HashSet<String>,
    /// Bumped by every applied change that is not a BUILD file (`.bzl`, `.bazelrc`, lockfile): such a change while
    /// a query runs re-queries its affected packages even though their BUILD hashes did not move.
    pub load_epoch: u64,
    pub pending: changes::Pending,
    pub hints: HashMap<String, Vec<scan::HintCall>>,
    pub walking: bool,
    pub walked_once: bool,
    pub next_reconcile: Instant,
    pub ext: extrepo::ExtState,
    pub stop: bool,
    /// Packages the clients asked about recently (priority order of `Full` re-queries and shard order).
    pub recent: VecDeque<String>,
    /// Query-output bytes parsed by shard bodies but not yet added to the base builder (backpressure).
    pub pending_bytes: Arc<AtomicU64>,
}

fn now_ms() -> u64 {
    crate::config::now_ms()
}

impl Driver {
    fn open(
        cfg: IndexConfig,
        lanes: Arc<Lanes>,
        query: Arc<QueryContext>,
        state: Option<Arc<DaemonState>>,
        sink: Arc<dyn EventSink>,
        shared: Arc<IxShared>,
        tx: Sender<Msg>,
    ) -> Result<Driver, String> {
        let mut seeded = None;
        if cfg.seed {
            seeded = seed::seed_if_missing(&cfg);
        }
        let store = open_store(&cfg)?;
        let t0 = T0State::load(&cfg.t0_path()).unwrap_or_default();
        let ws = cfg.workspace.to_string_lossy().to_string();
        let mut d = Driver {
            ws,
            store,
            t0,
            t0_dirty: false,
            t0_saved: Instant::now(),
            lanes,
            query,
            state,
            sink,
            shared,
            tx,
            seq: Arc::new(SeqGen::default()),
            attempts: Arc::new(AtomicU32::new(1)),
            full: None,
            full_queue: VecDeque::new(),
            lazy: t1_delta::Lazy::default(),
            batches: VecDeque::new(),
            inflight: HashMap::new(),
            inflight_pkgs: HashSet::new(),
            requery_after: HashSet::new(),
            load_epoch: 0,
            pending: changes::Pending::default(),
            hints: HashMap::new(),
            walking: false,
            walked_once: false,
            next_reconcile: Instant::now() + cfg.reconcile_every.max(Duration::from_secs(1)),
            ext: extrepo::ExtState::default(),
            stop: false,
            recent: VecDeque::new(),
            pending_bytes: Arc::new(AtomicU64::new(0)),
            cfg,
        };
        if let Some(from) = seeded {
            d.shared.update(|s| s.seeded_from = Some(from.clone()));
            crate::lifecycle::log::line(&format!("index: seeded from the worktree index at {from}"));
        }
        let meta = d.store.meta();
        // A restarted daemon reports the persisted index, not zeros (WP31 checklist: `built_at_ms`/`disk_bytes` 0).
        let built_at = if meta.t1_complete { base_built_at_ms(&d.cfg.store.dir) } else { 0 };
        let disk = dir_bytes(&d.cfg.store.dir, 3);
        d.shared.update(|s| {
            s.t1_complete = meta.t1_complete;
            s.commit = meta.commit.clone();
            s.src_exts = d.t0.top_src_exts();
            s.built_at_ms = built_at;
            s.disk_bytes = disk;
        });
        d.install(None);
        // Names typed labels resolve through before Bazel runs; repositories indexed by an earlier run.
        d.query.repos().load(&extrepo::names_path(&d.cfg.state_dir));
        d.ext.restore(d.store.snapshot().indexed_repos());
        d.start_walk(WalkPurpose::Startup);
        Ok(d)
    }

    fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let now = Instant::now();
            self.tick(now);
            if self.stop {
                break;
            }
            let wait = self.next_deadline(now).saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
            match rx.recv_timeout(wait) {
                Ok(m) => {
                    self.handle(m);
                    while let Ok(m) = rx.try_recv() {
                        self.handle(m);
                        if self.stop {
                            break;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if self.stop {
                break;
            }
        }
        self.finish();
    }

    fn finish(&mut self) {
        self.pending_bytes.fetch_or(t1_full::PENDING_STOPPED, Ordering::SeqCst);
        if let Some(f) = self.full.take() {
            f.persist(&self.cfg);
            if let Some(j) = f.job {
                self.lanes.cancel(j);
            }
        }
        for id in self.inflight.keys() {
            self.lanes.cancel(*id);
        }
        self.save_t0(true);
        self.shared.busy.store(false, Ordering::SeqCst);
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Touch(p) => self.on_touch(p),
            Msg::Changes { changes, reconcile, reply } => {
                let r = self.on_changes(changes, reconcile);
                if let Some(tx) = reply {
                    let _ = tx.send(r);
                }
            }
            Msg::Reindex { what, reply } => {
                let r = self.on_reindex(what);
                if let Some(tx) = reply {
                    let _ = tx.send(r);
                }
            }
            Msg::RootOpened { first } => {
                if first && self.walked_once {
                    self.reconcile("root opened");
                }
                self.pump();
            }
            Msg::Walked { walk, purpose } => self.on_walked(*walk, purpose),
            Msg::PkgList(e) => self.on_pkg_list(e),
            Msg::Shard(m) => self.on_shard(m),
            Msg::Delta(e) => self.on_delta(*e),
            Msg::Info(e) => self.on_info(e),
            Msg::Names(e) => self.on_names(e),
            // Aspect summaries of a T2/T3 shard (§5.6.7 `put_aspect`): the store's writer is this thread.
            Msg::PutAspect { batch, reply } => {
                let r = self.store.put_aspect(batch).map_err(|e| format!("index: cannot store aspect records: {e:?}"));
                if r.is_ok() {
                    self.install(None);
                }
                let _ = reply.send(r);
            }
            Msg::Flush(tx) => {
                let _ = tx.send(());
            }
            Msg::Stop => self.stop = true,
        }
        self.shared.handled.fetch_add(1, Ordering::SeqCst);
    }

    /// Timers: lazy flush, debounced changes, T0 persistence, idle reconciliation, queued work.
    fn tick(&mut self, now: Instant) {
        self.check_ext_timeouts(now);
        if self.lazy.due(now) {
            self.flush_lazy();
        }
        if self.pending.due(now) {
            self.process_pending(now);
        }
        if !self.cfg.reconcile_every.is_zero() && now >= self.next_reconcile {
            self.next_reconcile = now + self.cfg.reconcile_every;
            if self.walked_once && self.full.is_none() && self.inflight.is_empty() {
                self.stat_sweep_reconcile();
            }
        }
        self.pump();
        self.save_t0(false);
        // Queued or paused full T1 work the background gate holds back (no consenting root) does not keep the
        // daemon busy: idle exit and upgrade re-exec must still happen (the full T1 resumes from its job file).
        let running = self.full.as_ref().is_some_and(|f| f.job.is_some());
        let pending = self.full.is_some() || !self.full_queue.is_empty();
        let busy = self.walking || running || (pending && self.shared.may_run());
        self.shared.busy.store(busy, Ordering::SeqCst);
    }

    fn next_deadline(&self, now: Instant) -> Instant {
        let mut d = now + Duration::from_secs(1);
        if let Some(t) = self.lazy.deadline() {
            d = d.min(t);
        }
        if let Some(t) = self.pending.deadline() {
            d = d.min(t);
        }
        d
    }

    /// Starts whatever waits: full T1 (one at a time), queued batches.
    fn pump(&mut self) {
        if !self.shared.may_run() {
            return;
        }
        if self.full.is_none() && !self.walking && self.walked_once {
            if let Some((repo, reason)) = self.full_queue.pop_front() {
                self.start_full(repo, reason);
            }
        } else if self.full.as_ref().is_some_and(|f| f.job.is_none() && f.phase == t1_full::FullPhase::Shards) {
            self.next_shard();
        }
        while let Some(b) = self.batches.pop_front() {
            self.submit_batch(b);
        }
    }

    // -------------------------------------------------------------------------------------------- publishing

    /// Installs the store's snapshot and emits `IndexChanged` for `changed` (`None` = nothing to announce,
    /// `Some(empty)` = `All`).
    pub(crate) fn install(&mut self, changed: Option<Vec<String>>) {
        let snap = self.store.snapshot();
        let generation = snap.generation();
        self.query.install(snap);
        if let Some(pkgs) = changed {
            let scope = if pkgs.is_empty() || pkgs.len() > MAX_CHANGED_PACKAGES {
                ChangeScope::All
            } else {
                ChangeScope::Packages { packages: pkgs }
            };
            self.sink.emit(Audience::All, Event::IndexChanged { generation, scope });
            self.shared.commits.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Sets the indexer's phase/status text and announces it.
    pub(crate) fn status(&mut self, phase: Phase, text: String, busy: bool) {
        let tooltip = self.tooltip();
        self.shared.update(|s| {
            s.phase = phase.clone();
            s.text = text.clone();
            s.tooltip = tooltip.clone();
        });
        if let Some(st) = &self.state {
            let cur = st.status();
            // Never override the lanes' "waiting for another Bazel command" or a degraded phase of others.
            if !matches!(cur.phase, Phase::Degraded { .. } | Phase::Syncing { .. }) {
                st.set_status(StatusLine { phase: phase.clone(), text: text.clone(), tooltip: tooltip.clone(), busy });
            }
        }
        self.sink.emit(Audience::All, Event::Status { text, tooltip, phase, busy });
    }

    fn tooltip(&self) -> String {
        let s = self.shared.status();
        let mut t = String::from("Index: T0 skeleton (no Bazel), T1 targets from `bazel query`.");
        if self.cfg.format == IndexFormat::Proto {
            t.push_str(" Query output: streamed_proto.");
        }
        if s.parse_errors > 0 {
            t.push_str(&format!(" {} query records could not be parsed.", s.parse_errors));
        }
        for e in s.walk_errors.iter().take(3) {
            t.push_str(&format!(" {e}: grant Full Disk Access to gleisdreieckd or move the repository."));
        }
        t
    }

    pub(crate) fn ready_status(&mut self) {
        if self.full.is_none() && !self.walking {
            let s = self.store.snapshot().stats();
            let text = format!("Index: {} targets in {} packages", s.targets, s.packages);
            self.status(Phase::Ready, text, false);
        }
    }

    pub(crate) fn save_t0(&mut self, force: bool) {
        if self.t0_dirty && (force || self.t0_saved.elapsed() >= Duration::from_secs(5)) {
            if let Err(e) = self.t0.save(&self.cfg.t0_path()) {
                crate::lifecycle::log::line(&format!("index: cannot write t0/state.json: {e}"));
            }
            self.t0_dirty = false;
            self.t0_saved = Instant::now();
        }
    }

    pub(crate) fn note_recent(&mut self, pkg: &str) {
        if self.recent.iter().any(|p| p == pkg) {
            return;
        }
        self.recent.push_front(pkg.to_string());
        self.recent.truncate(2000);
    }

    /// Disk bytes of the index (refreshed after commits).
    pub(crate) fn refresh_disk(&mut self) {
        let bytes = dir_bytes(&self.cfg.store.dir, 3);
        self.shared.update(|s| s.disk_bytes = bytes);
    }

    // -------------------------------------------------------------------------------------------- T0

    pub(crate) fn start_walk(&mut self, purpose: WalkPurpose) {
        if self.walking {
            return;
        }
        self.walking = true;
        if purpose == WalkPurpose::Startup {
            self.status(Phase::Walking, "Index: scanning packages".into(), true);
        }
        let cfg = t0_walk::WalkConfig {
            workspace: self.cfg.workspace.clone(),
            skip_abs: vec![self.cfg.state_dir.clone(), crate::lanes::lane::qob_dir(&self.cfg.state_dir)],
            threads: self.cfg.walk_threads,
            background: self.cfg.background,
            hints: self.store.snapshot().stats().packages == 0,
        };
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new().name("gd-t0-walk".into()).spawn(move || {
            let walk = t0_walk::walk(&cfg);
            let _ = tx.send(Msg::Walked { walk: Box::new(walk), purpose });
        });
        if spawned.is_err() {
            self.walking = false;
        }
    }

    fn on_walked(&mut self, mut walk: t0_walk::WalkResult, purpose: WalkPurpose) {
        self.walking = false;
        crate::lifecycle::log::line(&format!(
            "index: T0 walk {} ms: {} packages, {} .bzl, {} dirs, {} entries, {} errors",
            walk.walk_ms,
            walk.packages.len(),
            walk.bzls.len(),
            walk.dirs,
            walk.entries,
            walk.errors.len()
        ));
        self.shared.update(|s| s.walk_errors = walk.errors.clone());
        let had_state = !self.t0.packages.is_empty() || self.walked_once || self.t0.walk_ms > 0;
        let changes = changes::diff_walk(&self.t0, &walk);
        // Affected packages are computed on the graph before the change, applied once the walk is in.
        let affected = if had_state {
            self.walk_affected(changes, if purpose == WalkPurpose::Startup { "startup" } else { "re-walk" })
        } else {
            let _ = self.walk_affected(Vec::new(), "first walk");
            None
        };
        self.t0.apply_walk(&walk);
        self.t0.git_common_dir = crate::lifecycle::registry::git_common_dir(&self.cfg.workspace);
        self.t0_dirty = true;
        let first = !self.walked_once;
        self.walked_once = true;
        if purpose == WalkPurpose::Startup {
            let snap = self.store.snapshot();
            let meta = self.store.meta();
            let no_base = snap.stats().packages == 0 && !self.cfg.t1_job_path().exists();
            if no_base && !self.t0.packages.is_empty() {
                // Hint targets are only needed for this first base (1 M strings at R1M: not kept).
                self.hints = walk
                    .packages
                    .iter_mut()
                    .filter(|p| !p.hints.is_empty())
                    .map(|p| (p.pkg.clone(), std::mem::take(&mut p.hints)))
                    .collect();
                if let Err(e) = self.commit_hint_base() {
                    crate::lifecycle::log::line(&format!("index: T0 base failed: {e:?}"));
                }
                self.hints = HashMap::new();
            }
            drop(walk);
            let resume = self.cfg.t1_job_path().exists();
            let stale_format = meta.attrs_hash != attrs_hash();
            let want_full = resume || !meta.t1_complete || stale_format || (!had_state && !no_base);
            if want_full && self.cfg.auto_full {
                let reason = if resume {
                    "resuming"
                } else if no_base || !meta.t1_complete {
                    "first index"
                } else if stale_format {
                    "index format changed"
                } else {
                    "no package state"
                };
                self.queue_full(String::new(), reason.to_string());
            }
            if first {
                self.reconcile_git_head();
            }
        }
        if let Some(a) = affected {
            self.act_on(a, if purpose == WalkPurpose::Startup { "startup reconciliation" } else { "re-walk" });
        }
        self.save_t0(true);
        self.ready_status();
        self.pump();
    }

    /// The first base: every T0 package as a `Hint` package with its hint targets (usable at once, §5.4.1).
    fn commit_hint_base(&mut self) -> Result<(), gd_store::StoreError> {
        let meta = gd_store::BaseMeta {
            repo: String::new(),
            bazel_release: None,
            attrs_hash: 0,
            commit: self.t0.commit.clone(),
            t0: Some(self.t0.t0_data()),
        };
        let mut b = self.store.begin_base(meta, None)?;
        for (pkg, x) in &self.t0.packages {
            let Some(h) = self.hints.get(pkg) else { continue };
            let targets: Vec<TargetRecord> = h
                .iter()
                .map(|c| TargetRecord {
                    name: c.name.clone(),
                    kind: c.kind.clone(),
                    flags: TargetFlags(TargetFlags::HINT),
                    line: c.line,
                    tags: Vec::new(),
                    srcs: Vec::new(),
                    deps: Vec::new(),
                    main_class: None,
                    test_class: None,
                    main: None,
                    importpath: None,
                    generator: None,
                })
                .collect();
            let rec = PackageRecord {
                repo: String::new(),
                pkg: pkg.clone(),
                build_file: t0_walk::join(pkg, &x.build_name),
                build_hash: x.hash,
                state: PkgState::Hint,
                loads: x.loads.clone(),
                targets,
            };
            b.add_package(rec, 0, 0, 0)?;
        }
        b.shard_done(0, 0)?;
        self.store.commit_base(b)?;
        self.store.set_meta(|m| {
            m.t1_complete = false;
            m.t0_walk_ms = self.t0.walk_ms;
            m.git_common_dir = self.t0.git_common_dir.clone();
        })?;
        self.install(Some(Vec::new()));
        self.refresh_disk();
        Ok(())
    }

    // -------------------------------------------------------------------------------------------- touches

    fn on_touch(&mut self, keys: Vec<String>) {
        for k in keys {
            if let Some(repo) = k.strip_prefix('@') {
                self.touch_repo(repo.trim_start_matches('@'));
                continue;
            }
            let k = k.trim_start_matches("//").to_string();
            let Some(p) = self.t0.packages.get(&k) else { continue };
            if p.ix == PkgIx::Hint && !self.inflight_pkgs.contains(&k) {
                self.lazy.add(k.clone(), Instant::now(), self.cfg.lazy_window);
            }
            self.note_recent(&k);
        }
    }

    // -------------------------------------------------------------------------------------------- helpers

    /// The record of `pkg` as the current snapshot holds it (for `PKG_FAILED`: previous records are kept, S-14).
    /// Lost on the way: `importpath` and the generator (not in the read API).
    pub(crate) fn previous_targets(&self, snap: &Snapshot, repo: &str, pkg: &str) -> Vec<TargetRecord> {
        previous_targets(snap, repo, pkg)
    }

    /// A package record of the main repository with the T0 facts filled in.
    pub(crate) fn package_record(
        &self,
        pkg: &str,
        build_file: Option<String>,
        state: PkgState,
        targets: Vec<TargetRecord>,
    ) -> PackageRecord {
        let t0 = self.t0.packages.get(pkg);
        PackageRecord {
            repo: String::new(),
            pkg: pkg.to_string(),
            build_file: t0
                .map(|x| t0_walk::join(pkg, &x.build_name))
                .or(build_file)
                .unwrap_or_else(|| t0_walk::join(pkg, "BUILD.bazel")),
            build_hash: t0.map_or(0, |x| x.hash),
            state,
            loads: t0.map(|x| x.loads.clone()).unwrap_or_default(),
            targets,
        }
    }

    /// Records the outcome of a query of `pkg` in the T0 state.
    pub(crate) fn mark_indexed(&mut self, pkg: &str, ok: bool, targets: Option<&[TargetRecord]>) {
        if let Some(p) = self.t0.packages.get_mut(pkg) {
            p.ix = if ok { PkgIx::Ok } else { PkgIx::Failed };
            p.indexed_hash = p.hash;
            self.t0_dirty = true;
        }
        if ok && let Some(t) = targets {
            self.note_targets(pkg, t);
        }
    }

    /// Target count (the 5 000-target settle rule, S-6) and source extensions (`RootState.src_exts`, S-8) of a
    /// queried package.
    pub(crate) fn note_targets(&mut self, pkg: &str, targets: &[TargetRecord]) {
        if let Some(p) = self.t0.packages.get_mut(pkg) {
            p.targets = u32::try_from(targets.len()).unwrap_or(u32::MAX);
            self.t0_dirty = true;
        }
        for t in targets {
            for s in &t.srcs {
                if let Some(ext) = s.rsplit_once('.').map(|(_, e)| e).filter(|e| e.len() <= 12 && !e.contains('/')) {
                    *self.t0.src_exts.entry(ext.to_string()).or_default() += 1;
                }
            }
        }
    }

    pub(crate) fn queue_full(&mut self, repo: String, reason: String) {
        if self.full.as_ref().is_some_and(|f| f.repo == repo) || self.full_queue.iter().any(|(r, _)| *r == repo) {
            return;
        }
        self.full_queue.push_back((repo, reason));
    }
}

/// Opens the store; an index of another format or a corrupt one is moved aside and a fresh one created.
fn open_store(cfg: &IndexConfig) -> Result<Store, String> {
    match Store::open(cfg.store.clone()) {
        Ok(s) => Ok(s),
        Err(e) => {
            crate::lifecycle::log::line(&format!("index: {e:?}; starting a new index"));
            let aside = cfg.state_dir.join(format!("index.broken-{}", now_ms()));
            let _ = std::fs::rename(&cfg.store.dir, &aside);
            let _ = std::fs::remove_file(cfg.t0_path());
            let _ = std::fs::remove_file(cfg.t1_job_path());
            let s = Store::open(cfg.store.clone()).map_err(|e| format!("{e:?}"))?;
            let _ = std::fs::remove_dir_all(&aside);
            Ok(s)
        }
    }
}

/// When the committed main-repository base was built (ms since the epoch; 0 = none): the newest modification time of
/// the files in the store's `base-<n>` directory. [`Store::open`] removes every uncommitted top-level `base-*`, so
/// the one left is the committed base; file times (not the directory's) survive the hard links of seeding.
pub fn base_built_at_ms(store_dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(store_dir) else { return 0 };
    let mut best = 0u64;
    for e in rd.flatten() {
        let name = e.file_name();
        let is_base = name.to_str().and_then(|n| n.strip_prefix("base-")).is_some_and(|n| n.parse::<u64>().is_ok());
        if !is_base || !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let ms = |m: std::fs::Metadata| {
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        };
        let mut newest = 0u64;
        if let Ok(files) = std::fs::read_dir(e.path()) {
            for f in files.flatten() {
                if f.file_type().is_ok_and(|t| t.is_file()) {
                    newest = newest.max(f.metadata().map_or(0, ms));
                }
            }
        }
        if newest == 0 {
            newest = e.metadata().map_or(0, ms);
        }
        best = best.max(newest);
    }
    best
}

/// Bytes of the files below `dir` (≤ `depth` levels).
pub fn dir_bytes(dir: &Path, depth: u32) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() && depth > 0 {
            n += dir_bytes(&e.path(), depth - 1);
        } else if ft.is_file() {
            n += e.metadata().map_or(0, |m| m.len());
        }
    }
    n
}

/// The targets of a package from a snapshot as records (for `PKG_FAILED`, which keeps the previous records).
pub fn previous_targets(snap: &Snapshot, repo: &str, pkg: &str) -> Vec<TargetRecord> {
    let Some(pid) = snap.package(repo, pkg) else { return Vec::new() };
    let Ok(page) = snap.package_targets(pid, &KindFilter::default(), &PageReq { cursor: None, limit: u32::MAX }) else {
        return Vec::new();
    };
    let t = CancelToken::new();
    let mut out = Vec::with_capacity(page.items.len());
    for b in page.items {
        if b.flags.has(TargetFlags::HINT) {
            continue;
        }
        let Some(id) = snap.target_id(&b.label) else { continue };
        let Ok(s) = snap.summary(id) else { continue };
        let deps = snap
            .edges(id, Direction::Deps, EdgeMask::ALL, &t)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(d, k)| snap.label(d).map(|l| (l, k)))
            .collect();
        let name = b.label.rsplit_once(':').map_or(b.label.as_str(), |(_, n)| n).to_string();
        let flags = TargetFlags(
            b.flags.0 & !(TargetFlags::STALE | TargetFlags::PKG_FAILED | TargetFlags::IN_SCOPE | TargetFlags::ANALYSED),
        );
        out.push(TargetRecord {
            name,
            kind: s.kind,
            flags,
            line: s.build_line.unwrap_or(0),
            tags: s.tags,
            srcs: s.srcs,
            deps,
            main_class: s.main_class,
            test_class: s.test_class,
            main: s.main_file,
            importpath: None,
            generator: None,
        });
    }
    out
}

/// Index counters for `status.index` / `index.stats`.
pub fn index_stats(snap: &Snapshot, s: &IxStatus) -> IndexStats {
    let c = snap.stats();
    IndexStats {
        generation: snap.generation(),
        aspect_gen: snap.aspect_generation(),
        targets: c.targets,
        packages: c.packages,
        files: c.files,
        hint_packages: c.hint_packages,
        stale_packages: c.stale_packages,
        failed_packages: c.failed_packages,
        external_repos: c.external_repos,
        analysed_targets: c.analysed_targets,
        built_at_ms: s.built_at_ms,
        commit: s.commit.clone(),
        t1_complete: s.t1_complete,
        disk_bytes: s.disk_bytes,
        ..Default::default()
    }
}

/// Package keys of `set` sorted, for `IndexChanged`.
pub(crate) fn sorted(set: &BTreeSet<String>) -> Vec<String> {
    set.iter().cloned().collect()
}
