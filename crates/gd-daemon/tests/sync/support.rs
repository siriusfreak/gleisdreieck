//! Helpers of the WP24b tests: fake-bazel, scratch workspaces, a store built from query NDJSON, an in-process daemon
//! (server + lanes + WP24b wiring) on a real Unix socket, a v2.1 engine reference run, path normalisation.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use gd_daemon::lanes::{HubSink, Lanes, LanesConfig, LanesExtension, RealClock};
use gd_daemon::lifecycle::serve::Running;
use gd_daemon::server::client::Client;
use gd_daemon::server::{DaemonState, HandlerTable, Server, ServerOptions};
use gd_daemon::sync::{LocalIndex, SyncConfig, Wiring};
use gd_proto::methods::{self as m};
use gd_proto::{ClientKind, Event, EventFrame, Grants, RootOpen, WireSettings};
use gd_store::{BaseMeta, PackageRecord, PkgState, Store, StoreConfig, TargetRecord};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

static N: AtomicU32 = AtomicU32::new(0);

/// The repository root.
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// The fake `bazel` (WP27b), built once per test run.
pub fn fake_bazel() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            if let Ok(p) = std::env::var("GD_FAKE_BAZEL") {
                return PathBuf::from(p);
            }
            let root = repo();
            let target = std::env::var("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| root.join("target"))
                .join("fake-bazel-for-tests");
            let cargo = option_env!("CARGO").unwrap_or("cargo");
            let st = Command::new(cargo)
                .current_dir(&root)
                .args(["build", "--offline", "-q", "-p", "fake-bazel", "--target-dir"])
                .arg(&target)
                .status()
                .unwrap();
            assert!(st.success(), "building fake-bazel failed");
            target.join("debug/bazel")
        })
        .clone()
}

/// Polls `f` until it holds.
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

/// A short scratch directory under /tmp (socket paths must stay short).
pub fn scratch(tag: &str) -> PathBuf {
    let n = N.fetch_add(1, Ordering::Relaxed);
    let d = PathBuf::from(format!("/tmp/gd24b-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

/// Copies a directory tree (files only, symlinks skipped), leaving out top-level entries in `skip`.
pub fn copy_dir(src: &Path, dst: &Path, skip: &[&str]) {
    std::fs::create_dir_all(dst).unwrap();
    for e in std::fs::read_dir(src).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if skip.contains(&name.as_str()) {
            continue;
        }
        let ft = e.file_type().unwrap();
        if ft.is_dir() {
            copy_dir(&e.path(), &dst.join(&name), &[]);
        } else if ft.is_file() {
            std::fs::copy(e.path(), dst.join(&name)).unwrap();
        }
    }
}

/// Both macOS spellings of a path.
pub fn spellings(path: &str) -> Vec<String> {
    let path = path.trim_end_matches('/');
    if let Some(rest) = path.strip_prefix("/private") {
        return vec![path.to_string(), rest.to_string()];
    }
    if path.starts_with("/tmp/") || path.starts_with("/var/") {
        return vec![format!("/private{path}"), path.to_string()];
    }
    vec![path.to_string()]
}

/// Placeholder replacement (longest first).
#[derive(Default, Clone)]
pub struct Norm {
    pairs: Vec<(String, String)>,
}

impl Norm {
    pub fn path(mut self, p: &str, to: &str) -> Self {
        for s in spellings(p) {
            if s.len() > 1 {
                self.pairs.push((s, to.to_string()));
            }
        }
        self.pairs.sort_by_key(|p| std::cmp::Reverse(p.0.len()));
        self
    }

    pub fn literal(mut self, from: &str, to: &str) -> Self {
        self.pairs.push((from.to_string(), to.to_string()));
        self.pairs.sort_by_key(|p| std::cmp::Reverse(p.0.len()));
        self
    }

    pub fn apply(&self, s: &str) -> String {
        let mut out = s.to_string();
        for (f, t) in &self.pairs {
            out = out.replace(f.as_str(), t);
        }
        out
    }
}

/// Packages of query NDJSON (one `streamed_jsonproto` record per line; `$WORKSPACE` replaced by `ws`).
pub fn packages_of_ndjson(text: &str, ws: &str) -> Vec<PackageRecord> {
    let mut by: BTreeMap<(String, String), PackageRecord> = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let line = line.replace("$WORKSPACE", ws);
        let Ok(t) = gd_bazel_cli::query_out::parse_streamed_jsonproto_line(&line) else { continue };
        let Some(rec) = TargetRecord::from_query(&t, ws) else { continue };
        let (repo, pkg) = split(&t.label);
        let build_file =
            t.location.as_deref().and_then(|l| gd_store::build_file_of_location(l, ws)).unwrap_or_default();
        let p = by.entry((repo.clone(), pkg.clone())).or_insert_with(|| PackageRecord {
            repo,
            pkg,
            build_file: build_file.clone(),
            build_hash: 0,
            state: PkgState::Ok,
            loads: Vec::new(),
            targets: Vec::new(),
        });
        p.targets.push(rec);
    }
    by.into_values().collect()
}

fn split(label: &str) -> (String, String) {
    let l = label.trim_start_matches('@');
    let (repo, rest) = l.split_once("//").unwrap_or(("", l));
    let pkg = rest.split_once(':').map_or(rest, |(p, _)| p);
    (repo.to_string(), pkg.to_string())
}

/// A store at `dir` with one base of `packages`.
pub fn build_store(dir: &Path, packages: Vec<PackageRecord>) -> Store {
    let mut store = Store::open(StoreConfig::new(dir)).unwrap();
    let mut b = store.begin_base(BaseMeta::default(), None).unwrap();
    for (i, p) in packages.into_iter().enumerate() {
        b.add_package(p, 0, 1, i as u64 + 1).unwrap();
    }
    b.shard_done(0, 1).unwrap();
    store.commit_base(b).unwrap();
    store
}

/// The fake-bazel environment of a scenario.
pub fn scenario_env(scenario: &Path, log: &Path) -> Vec<(String, String)> {
    vec![
        ("FAKE_BAZEL_SCENARIO".into(), scenario.to_string_lossy().to_string()),
        ("FAKE_BAZEL_LOG".into(), log.to_string_lossy().to_string()),
    ]
}

/// Writes a scenario file (description and output user root added).
pub fn write_scenario(dir: &Path, name: &str, mut v: serde_json::Value) -> PathBuf {
    let obj = v.as_object_mut().unwrap();
    obj.entry("description").or_insert_with(|| format!("gd-daemon WP24b test {name}").into());
    obj.insert("output_user_root".into(), dir.join("out").to_string_lossy().to_string().into());
    let p = dir.join(format!("{name}.json"));
    std::fs::write(&p, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    p
}

/// The replay scenario of a recorded Bazel version and fixture, with absolute replay paths.
pub fn replay_scenario(version: &str, ws: &str) -> serde_json::Value {
    let src = repo().join(format!("tools/fake-bazel/scenarios/replay-bazel-{version}-{ws}.json"));
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&src).unwrap()).unwrap();
    let base = src.parent().unwrap().to_path_buf();
    let fix = |x: &mut serde_json::Value| {
        if let Some(s) = x.as_str()
            && !s.starts_with('/')
        {
            *x = base.join(s).canonicalize().unwrap().to_string_lossy().to_string().into();
        }
    };
    if let Some(r) = v.get_mut("replay") {
        for key in ["dirs", "files"] {
            if let Some(list) = r.get_mut(key).and_then(|l| l.as_array_mut()) {
                list.iter_mut().for_each(fix);
            }
        }
        if let Some(bv) = r.get_mut("by_version").and_then(|b| b.as_object_mut()) {
            for (_, e) in bv.iter_mut() {
                for key in ["dirs", "files"] {
                    if let Some(list) = e.get_mut(key).and_then(|l| l.as_array_mut()) {
                        list.iter_mut().for_each(fix);
                    }
                }
            }
        }
    }
    v.as_object_mut().unwrap().remove("selftest");
    v
}

/// Settings of a root as the plugin sends them.
pub fn settings() -> WireSettings {
    WireSettings {
        bazel_program: "auto".into(),
        sync_on_open: "ifNeeded".into(),
        info_source: "auto".into(),
        auto_sync: "notify".into(),
        write_eclipse: true,
        write_pyright: true,
        test_output: "all".into(),
        java_debug_port: 5005,
        max_run_configs: 300,
        file_notes: true,
        analysis_on_open: "ask".into(),
        ..Default::default()
    }
}

/// An in-process daemon: server on a Unix socket, the lanes over fake-bazel, WP24b's wiring.
pub struct Daemon {
    pub dir: PathBuf,
    pub ws: PathBuf,
    pub state: PathBuf,
    pub socket: PathBuf,
    pub server: Option<Server>,
    pub wiring: Wiring,
    pub lanes: Arc<Lanes>,
    pub index: Arc<LocalIndex>,
}

impl Daemon {
    /// Starts a daemon for `ws` with its state in `state`.
    pub fn start(
        dir: &Path,
        ws: &Path,
        state: &Path,
        env: Vec<(String, String)>,
        index: Arc<LocalIndex>,
        tweak: impl FnOnce(&mut SyncConfig, &mut LanesConfig),
    ) -> Daemon {
        std::fs::create_dir_all(state).unwrap();
        let mut lc = LanesConfig::new(ws, state, fake_bazel());
        lc.env = env.clone();
        lc.qob_heap_mib = 1024;
        let mut sc = SyncConfig::new(ws, state, fake_bazel());
        sc.env = env;
        tweak(&mut sc, &mut lc);
        let info = gd_proto::DaemonInfo {
            version: gd_daemon::config::VERSION.into(),
            build_id: gd_daemon::config::BUILD_ID.into(),
            pid: std::process::id(),
            workspace: ws.to_string_lossy().to_string(),
            state_dir: state.to_string_lossy().to_string(),
            ..Default::default()
        };
        let dstate = Arc::new(DaemonState::new(info, ws.to_path_buf(), state.to_path_buf(), None, false));
        let lanes_sink = Arc::new(HubSink::new(Some(dstate.clone())));
        let lanes = Arc::new(Lanes::start_with_clock(lc, lanes_sink.clone(), Arc::new(RealClock::new())).unwrap());
        let sync_sink = Arc::new(HubSink::new(Some(dstate.clone())));
        let wiring = Wiring::start(sc, lanes.clone(), index.clone(), sync_sink.clone()).unwrap();
        let mut table = HandlerTable::new();
        wiring.register(&mut table);
        let socket = dir.join("d.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let opts = ServerOptions {
            table,
            extensions: vec![
                Arc::new(LanesExtension { lanes: lanes.clone(), state: Some(dstate.clone()) }),
                wiring.extension(),
            ],
            ..Default::default()
        };
        let server = Server::start(listener, dstate.clone(), opts).unwrap();
        lanes_sink.set_hub(server.hub());
        sync_sink.set_hub(server.hub());
        wiring.started(&Running { hub: server.hub(), state: dstate, roots: server.roots() });
        Daemon {
            dir: dir.to_path_buf(),
            ws: ws.to_path_buf(),
            state: state.to_path_buf(),
            socket,
            server: Some(server),
            wiring,
            lanes,
            index,
        }
    }

    /// A test client with the workspace root open (trusted, `process:bazel` + `project.write`).
    pub fn client(&self) -> Client {
        self.client_with(|_| {})
    }

    pub fn client_with(&self, f: impl FnOnce(&mut RootOpen)) -> Client {
        let mut c = Client::connect(&self.socket).unwrap();
        c.hello(ClientKind::Test, "wp24b-test", true).unwrap();
        let mut open = RootOpen {
            root: self.root(),
            trusted: true,
            grants: Grants { bazel: true, project_write: true, ..Default::default() },
            settings: settings(),
            ..Default::default()
        };
        f(&mut open);
        c.call::<m::RootOpenM>(&open).unwrap();
        c
    }

    pub fn root(&self) -> String {
        self.ws.to_string_lossy().to_string()
    }

    /// Stops everything (graceful).
    pub fn stop(mut self) {
        if let Some(s) = self.server.take() {
            s.shutdown_extensions();
            s.stop();
        }
        self.lanes.shutdown();
    }
}

/// Events until `JobFinished` of `job` (or the timeout).
pub fn wait_job(c: &mut Client, job: u64, timeout: Duration) -> (Vec<EventFrame>, Option<Event>) {
    let end = Instant::now() + timeout;
    let mut seen = Vec::new();
    while Instant::now() < end {
        match c.next_event(Duration::from_millis(200)) {
            Ok(f) => {
                let done = matches!(&f.ev, Event::JobFinished { job: j, .. } if *j == job);
                let ev = f.ev.clone();
                seen.push(f);
                if done {
                    return (seen, Some(ev));
                }
            }
            Err(gd_daemon::server::client::ClientError::Timeout) => {}
            Err(e) => panic!("client error {e:?}"),
        }
    }
    (seen, None)
}

/// The last `Diagnostics{Sync}` publication's files.
pub fn sync_diags(events: &[EventFrame]) -> Option<Vec<gd_proto::FileDiags>> {
    let mut out: Option<Vec<gd_proto::FileDiags>> = None;
    for f in events {
        if let Event::Diagnostics { set: gd_proto::DiagSet::Sync, files, part, .. } = &f.ev {
            if *part == 0 {
                out = Some(files.clone());
            } else if let Some(o) = out.as_mut() {
                o.extend(files.iter().cloned());
            }
        }
    }
    out
}

/// The text of every `Output` event.
pub fn output_text(events: &[EventFrame]) -> String {
    events
        .iter()
        .filter_map(|f| match &f.ev {
            Event::Output { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Reads the fake-bazel invocation log: `(command, argv)` of every `start` record.
pub fn fake_log(path: &Path) -> Vec<(String, Vec<String>)> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v.get("event").and_then(|e| e.as_str()) == Some("start") || v.get("exit").is_none())
        .map(|v| {
            let cmd = v.get("command").and_then(|c| c.as_str()).unwrap_or_default().to_string();
            let argv = v
                .get("argv")
                .and_then(|a| a.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            (cmd, argv)
        })
        .collect()
}
