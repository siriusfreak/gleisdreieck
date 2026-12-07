//! Helpers of the lanes tests: the fake-bazel binary (built once into a private target directory), a scratch
//! workspace with a scenario and an invocation log, a recording job body and event sink.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use gd_bazel_cli::Invocation;
use gd_daemon::lanes::{
    After, AttemptCx, AttemptEnd, Audience, Clock, EventSink, JobBody, Lanes, LanesConfig, NullSink, RealClock,
};
use gd_proto::Event;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static N: AtomicU32 = AtomicU32::new(0);

/// The fake `bazel` (WP27b), built once per test run into `<target>/fake-bazel-for-tests` (its own lock, so this
/// works while cargo runs the tests).
pub fn fake_bazel() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            if let Ok(p) = std::env::var("GD_FAKE_BAZEL") {
                return PathBuf::from(p);
            }
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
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

/// A scratch workspace for fake-bazel.
pub struct FakeEnv {
    pub dir: PathBuf,
    pub ws: PathBuf,
    pub state: PathBuf,
    pub scenario: PathBuf,
    pub log_path: PathBuf,
    pub bazel: PathBuf,
}

impl FakeEnv {
    pub fn new(name: &str, mut scenario: serde_json::Value) -> FakeEnv {
        let bazel = fake_bazel();
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/gd22b-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = dir.join("ws");
        let state = dir.join("state");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(ws.join("MODULE.bazel"), "module(name = \"lanes\")\n").unwrap();
        std::fs::write(ws.join(".bazelversion"), "8.2.0\n").unwrap();
        let obj = scenario.as_object_mut().unwrap();
        obj.insert("description".into(), format!("gd-daemon lanes test {name}").into());
        obj.insert("output_user_root".into(), dir.join("out").to_string_lossy().to_string().into());
        let path = dir.join("scenario.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&scenario).unwrap()).unwrap();
        FakeEnv { log_path: dir.join("fake.log"), dir, ws, state, scenario: path, bazel }
    }

    pub fn env(&self) -> Vec<(String, String)> {
        vec![
            ("FAKE_BAZEL_SCENARIO".into(), self.scenario.to_string_lossy().to_string()),
            ("FAKE_BAZEL_LOG".into(), self.log_path.to_string_lossy().to_string()),
        ]
    }

    pub fn config(&self) -> LanesConfig {
        let mut c = LanesConfig::new(&self.ws, &self.state, &self.bazel);
        c.env = self.env();
        c.qob_heap_mib = 1024;
        c
    }

    pub fn lanes(&self, f: impl FnOnce(&mut LanesConfig)) -> Lanes {
        self.lanes_with(f, Arc::new(NullSink))
    }

    pub fn lanes_with(&self, f: impl FnOnce(&mut LanesConfig), sink: Arc<dyn EventSink>) -> Lanes {
        let mut c = self.config();
        f(&mut c);
        Lanes::start_with_clock(c, sink, Arc::new(RealClock::new())).unwrap()
    }

    pub fn lanes_clock(&self, f: impl FnOnce(&mut LanesConfig), clock: Arc<dyn Clock>) -> Lanes {
        let mut c = self.config();
        f(&mut c);
        Lanes::start_with_clock(c, Arc::new(NullSink), clock).unwrap()
    }

    /// A direct fake-bazel client (a "terminal" user).
    pub fn bazel_cmd(&self, args: &[String]) -> Command {
        let mut c = Command::new(&self.bazel);
        c.args(args)
            .current_dir(&self.ws)
            .envs(self.env())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        c
    }

    pub fn log(&self) -> FakeLog {
        let text = std::fs::read_to_string(&self.log_path).unwrap_or_default();
        FakeLog { entries: text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect() }
    }

    pub fn wait_started(&self, tag: &str, n: usize, timeout: Duration) -> bool {
        wait_until(|| self.log().starts(tag).len() >= n, timeout)
    }
}

impl Drop for FakeEnv {
    fn drop(&mut self) {
        if std::env::var_os("GD_KEEP_TEST_DIRS").is_none() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// fake-bazel's invocation log.
pub struct FakeLog {
    pub entries: Vec<serde_json::Value>,
}

fn tag_of(e: &serde_json::Value) -> Option<String> {
    e["argv"].as_array()?.iter().find_map(|a| a.as_str()?.strip_prefix("--tool_tag=").map(str::to_string))
}

impl FakeLog {
    fn events(&self, ev: &str, tag: &str) -> Vec<serde_json::Value> {
        self.entries.iter().filter(|e| e["event"] == ev && tag_of(e).as_deref() == Some(tag)).cloned().collect()
    }

    pub fn starts(&self, tag: &str) -> Vec<serde_json::Value> {
        self.events("start", tag)
    }

    pub fn ends(&self, tag: &str) -> Vec<serde_json::Value> {
        self.events("end", tag)
    }

    /// Commands started on a lane, in order.
    pub fn commands(&self, lane: &str) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| e["event"] == "start" && e["lane"] == lane)
            .map(|e| e["command"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// Tool tags of started commands, in order.
    pub fn start_tags(&self) -> Vec<String> {
        self.entries.iter().filter(|e| e["event"] == "start").filter_map(tag_of).collect()
    }
}

#[derive(Debug, Clone)]
enum RecEv {
    Command { name: String, attempt: u32, at: Instant },
    Finished { name: String, end: AttemptEnd, at: Instant },
    Stdout { name: String, bytes: Vec<u8> },
    Stderr { name: String, line: String },
}

/// Records what the bodies saw.
#[derive(Clone, Default)]
pub struct Rec {
    ev: Arc<Mutex<Vec<RecEv>>>,
}

struct RecBody {
    name: String,
    args: Vec<String>,
    afters: Vec<After>,
    finals: usize,
    rec: Rec,
}

impl JobBody for RecBody {
    fn command(&mut self, cx: &AttemptCx<'_>) -> Result<Invocation, String> {
        self.rec.push(RecEv::Command { name: self.name.clone(), attempt: cx.attempt, at: Instant::now() });
        Ok(Invocation { args: self.args.clone(), ..Default::default() })
    }

    fn stdout(&mut self, chunk: &[u8]) {
        self.rec.push(RecEv::Stdout { name: self.name.clone(), bytes: chunk.to_vec() });
    }

    fn stderr_line(&mut self, line: &str) {
        self.rec.push(RecEv::Stderr { name: self.name.clone(), line: line.to_string() });
    }

    fn finished(&mut self, end: &AttemptEnd) -> After {
        self.rec.push(RecEv::Finished { name: self.name.clone(), end: end.clone(), at: Instant::now() });
        if end.disposition != gd_daemon::lanes::Disposition::Final {
            return After::Done;
        }
        let a = self.afters.get(self.finals).copied().unwrap_or(After::Done);
        self.finals += 1;
        a
    }
}

impl Rec {
    pub fn new() -> Rec {
        Rec::default()
    }

    fn push(&self, e: RecEv) {
        self.ev.lock().unwrap().push(e);
    }

    pub fn body(&self, name: &str, args: Vec<String>) -> Box<dyn JobBody> {
        self.body_with(name, args, Vec::new())
    }

    pub fn body_with(&self, name: &str, args: Vec<String>, afters: Vec<After>) -> Box<dyn JobBody> {
        Box::new(RecBody { name: name.into(), args, afters, finals: 0, rec: self.clone() })
    }

    pub fn wait(&self, f: impl Fn(&Rec) -> bool, timeout: Duration) -> bool {
        wait_until(|| f(self), timeout)
    }

    pub fn command_at(&self, name: &str, attempt: u32) -> Option<Instant> {
        self.ev.lock().unwrap().iter().find_map(|e| match e {
            RecEv::Command { name: n, attempt: a, at } if n == name && *a == attempt => Some(*at),
            _ => None,
        })
    }

    pub fn finished(&self, name: &str, attempt: u32) -> Option<AttemptEnd> {
        self.ev.lock().unwrap().iter().find_map(|e| match e {
            RecEv::Finished { name: n, end, .. } if n == name && end.attempt == attempt => Some(end.clone()),
            _ => None,
        })
    }

    pub fn finished_at(&self, name: &str, attempt: u32) -> Option<Instant> {
        self.ev.lock().unwrap().iter().find_map(|e| match e {
            RecEv::Finished { name: n, end, at } if n == name && end.attempt == attempt => Some(*at),
            _ => None,
        })
    }

    pub fn stderr(&self, name: &str) -> Vec<String> {
        self.ev
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                RecEv::Stderr { name: n, line } if n == name => Some(line.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn stdout(&self, name: &str) -> String {
        let mut b = Vec::new();
        for e in self.ev.lock().unwrap().iter() {
            if let RecEv::Stdout { name: n, bytes } = e
                && n == name
            {
                b.extend_from_slice(bytes);
            }
        }
        String::from_utf8_lossy(&b).to_string()
    }
}

/// Records emitted events.
#[derive(Clone, Default)]
pub struct Events {
    ev: Arc<Mutex<Vec<(Audience, Event)>>>,
}

impl EventSink for Events {
    fn emit(&self, to: Audience, ev: Event) {
        self.ev.lock().unwrap().push((to, ev));
    }
}

impl Events {
    pub fn sink(&self) -> Arc<dyn EventSink> {
        Arc::new(self.clone())
    }

    pub fn all(&self) -> Vec<(Audience, Event)> {
        self.ev.lock().unwrap().clone()
    }
}
