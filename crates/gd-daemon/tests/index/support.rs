//! Helpers of the indexer tests: fake-bazel and the scale generator (built once into private target directories), a
//! generated workspace with its scenario and invocation log, an indexer on real lanes, a recording event sink.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use gd_bazel_cli::index_query::IndexFormat;
use gd_daemon::index::{IndexConfig, Indexer};
use gd_daemon::lanes::{Audience, EventSink, Lanes, LanesConfig, Policy, RealClock};
use gd_daemon::query::handlers::QueryContext;
use gd_daemon::server::DaemonState;
use gd_proto::Event;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static N: AtomicU32 = AtomicU32::new(0);

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn build_tool(pkg: &str, bin: &str, dir: &str) -> PathBuf {
    let target =
        std::env::var("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|_| root().join("target")).join(dir);
    let cargo = option_env!("CARGO").unwrap_or("cargo");
    let st = Command::new(cargo)
        .current_dir(root())
        .args(["build", "--offline", "-q", "-p", pkg, "--target-dir"])
        .arg(&target)
        .status()
        .unwrap();
    assert!(st.success(), "building {pkg} failed");
    target.join("debug").join(bin)
}

/// The fake `bazel` (WP27b).
pub fn fake_bazel() -> PathBuf {
    static B: OnceLock<PathBuf> = OnceLock::new();
    B.get_or_init(|| {
        std::env::var("GD_FAKE_BAZEL")
            .map(PathBuf::from)
            .unwrap_or_else(|_| build_tool("fake-bazel", "bazel", "fake-bazel-for-tests"))
    })
    .clone()
}

/// The scale generator (`xtask gen-scale`, WP27).
pub fn xtask() -> PathBuf {
    static B: OnceLock<PathBuf> = OnceLock::new();
    B.get_or_init(|| {
        std::env::var("GD_XTASK").map(PathBuf::from).unwrap_or_else(|_| build_tool("xtask", "xtask", "xtask-for-tests"))
    })
    .clone()
}

pub fn wait_until(f: impl Fn() -> bool, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    f()
}

/// Events the indexer emitted.
#[derive(Default)]
pub struct RecSink {
    pub events: Mutex<Vec<(Instant, Event)>>,
}

impl EventSink for RecSink {
    fn emit(&self, _to: Audience, ev: Event) {
        self.events.lock().unwrap().push((Instant::now(), ev));
    }
}

impl RecSink {
    /// `IndexChanged` package lists (`None` = `All`).
    pub fn changed(&self) -> Vec<Option<Vec<String>>> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|(_, e)| e)
            .filter_map(|e| match e {
                Event::IndexChanged { scope: gd_proto::ChangeScope::Packages { packages }, .. } => {
                    Some(Some(packages.clone()))
                }
                Event::IndexChanged { .. } => Some(None),
                _ => None,
            })
            .collect()
    }
}

impl RecSink {
    /// Every event with its arrival time.
    pub fn timed(&self) -> Vec<(Instant, Event)> {
        self.events.lock().unwrap().clone()
    }
}

/// A generated workspace (`gen/workspace`, generator data in `gen/query`), a state dir and a scenario.
pub struct Env {
    pub dir: PathBuf,
    pub gendir: PathBuf,
    pub ws: PathBuf,
    pub state: PathBuf,
    pub scenario: PathBuf,
    pub log_path: PathBuf,
}

/// Generator arguments of the standard test workspace: 3 000 targets, 2 broken packages, a 400-target macro
/// package, 2 external repositories.
pub const GEN: &[&str] = &[
    "--targets",
    "3000",
    "--profile",
    "realistic",
    "--huge-package",
    "400",
    "--ext-repos",
    "2",
    "--ext-targets",
    "40",
    "--broken-packages",
    "2",
    "--seed",
    "23",
];

impl Env {
    pub fn new(name: &str, gen_args: &[&str], mut scenario: serde_json::Value) -> Env {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/gd23-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let gendir = dir.join("gen");
        let st = Command::new(xtask())
            .args(["gen-scale", "--out"])
            .arg(&gendir)
            .args(gen_args)
            .args(["--emit", "workspace,query-ndjson", "--force"])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(st.success());
        let ws = std::fs::canonicalize(gendir.join("workspace")).unwrap();
        let state = dir.join("state").join("w1");
        std::fs::create_dir_all(&state).unwrap();
        let obj = scenario.as_object_mut().unwrap();
        obj.insert("description".into(), format!("gd-daemon index test {name}").into());
        obj.insert("output_user_root".into(), dir.join("out").to_string_lossy().to_string().into());
        let path = dir.join("scenario.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&scenario).unwrap()).unwrap();
        Env { log_path: dir.join("fake.log"), dir, gendir, ws, state, scenario: path }
    }

    pub fn env(&self) -> Vec<(String, String)> {
        vec![
            ("FAKE_BAZEL_SCENARIO".into(), self.scenario.to_string_lossy().to_string()),
            ("FAKE_BAZEL_LOG".into(), self.log_path.to_string_lossy().to_string()),
        ]
    }

    pub fn lanes(&self, ws: &Path, state: &Path) -> Arc<Lanes> {
        let mut c = LanesConfig::new(ws, state, fake_bazel());
        c.env = self.env();
        c.qob_heap_mib = 1024;
        c.policy =
            Policy { p2_quiet: Duration::from_millis(50), p2_gap: Duration::from_millis(10), ..Policy::default() };
        Arc::new(Lanes::start_with_clock(c, Arc::new(gd_daemon::lanes::NullSink), Arc::new(RealClock::new())).unwrap())
    }

    pub fn config(&self, ws: &Path, state: &Path) -> IndexConfig {
        let mut c = IndexConfig::new(ws, state);
        c.format = IndexFormat::Json;
        c.background = false;
        c.debounce = Duration::from_millis(50);
        c.debounce_src = Duration::from_millis(100);
        c.settle_wide = Duration::from_millis(200);
        c.reconcile_every = Duration::ZERO;
        c.shard_packages = 20;
        c.seed = false;
        c.git = Some(PathBuf::from("/nonexistent/git"));
        c
    }

    /// The fake-bazel invocation log (JSON lines).
    pub fn log(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(&self.log_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// Ends of `query` invocations whose argv contains `needle`.
    pub fn query_ends(&self, needle: &str) -> Vec<serde_json::Value> {
        self.log()
            .into_iter()
            .filter(|e| e["event"] == "end" && e["command"] == "query")
            .filter(|e| {
                e["argv"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str().is_some_and(|s| s.contains(needle))))
            })
            .collect()
    }

    /// Runs one unsharded `kind(rule, //...)` with the T1 flags through fake-bazel and returns its stdout.
    pub fn unsharded(&self, ws: &Path) -> Vec<u8> {
        let qf = self.dir.join("unsharded.txt");
        std::fs::write(&qf, "kind(rule, //...)\n").unwrap();
        let inv = gd_bazel_cli::index_query::index_query(&qf.to_string_lossy(), None, IndexFormat::Json);
        let out = Command::new(fake_bazel())
            .args(inv.argv())
            .current_dir(ws)
            .envs(self.env())
            .env("FAKE_BAZEL_LOG", self.dir.join("unsharded.log"))
            .output()
            .unwrap();
        out.stdout
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if std::env::var_os("GD_KEEP_TEST_DIRS").is_none() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// An indexer on real lanes over fake-bazel.
pub struct Ix {
    pub ix: Arc<Indexer>,
    pub lanes: Arc<Lanes>,
    pub query: Arc<QueryContext>,
    pub sink: Arc<RecSink>,
}

impl Ix {
    pub fn start(env: &Env, cfg: IndexConfig) -> Ix {
        let ix = Ix::start_gated(env, cfg);
        ix.ix.set_gate(|| true);
        ix
    }

    /// An indexer whose background gate is still closed (the T0 walk runs, no Bazel job starts until `set_gate`).
    pub fn start_gated(env: &Env, cfg: IndexConfig) -> Ix {
        let lanes = env.lanes(&cfg.workspace, &cfg.state_dir);
        let state =
            Arc::new(DaemonState::new(Default::default(), cfg.workspace.clone(), cfg.state_dir.clone(), None, true));
        let query = Arc::new(QueryContext::new(state.clone()));
        let sink = Arc::new(RecSink::default());
        let ix = Indexer::start(cfg, lanes.clone(), query.clone(), Some(state), sink.clone()).unwrap();
        Ix { ix, lanes, query, sink }
    }

    pub fn snap(&self) -> Arc<gd_store::Snapshot> {
        assert!(wait_until(|| self.query.snapshot().is_ok(), Duration::from_secs(30)), "no snapshot");
        self.query.snapshot().unwrap()
    }

    pub fn wait_complete(&self, timeout: Duration) -> bool {
        wait_until(
            || self.ix.shared().status().t1_complete && !self.ix.busy() && self.lanes.jobs(None).is_empty(),
            timeout,
        )
    }

    /// Waits until no job runs or waits and the indexer handled everything.
    pub fn settle(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            std::thread::sleep(Duration::from_millis(30));
            let idle = self.lanes.jobs(None).is_empty()
                && self.ix.flush(Duration::from_secs(5))
                && self.lanes.jobs(None).is_empty();
            if idle && !self.ix.busy() {
                std::thread::sleep(Duration::from_millis(150));
                if self.lanes.jobs(None).is_empty() && self.ix.flush(Duration::from_secs(5)) {
                    return true;
                }
            }
            if Instant::now() > end {
                return false;
            }
        }
    }

    pub fn stop(self) {
        self.ix.shutdown();
        self.lanes.shutdown();
    }
}
