//! Shared helpers of the gd-daemon integration tests: short temporary homes (the socket path limit is 96 bytes, so
//! never the macOS `$TMPDIR`), workspaces, the engine/launcher binaries, process guards.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const ENGINE: &str = env!("CARGO_BIN_EXE_gleisdreieckd");

static N: AtomicU32 = AtomicU32::new(0);

/// A short unique directory under /tmp (removed on drop, after killing daemons recorded in it).
pub struct TempHome {
    pub home: PathBuf,
    pub ws: PathBuf,
    pub host_id: String,
    pub extra_env: Vec<(String, String)>,
}

impl TempHome {
    pub fn new(tag: &str) -> TempHome {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let home = PathBuf::from(format!("/tmp/gd22{tag}{}-{n}", std::process::id()));
        Self::at(home)
    }

    pub fn at(home: PathBuf) -> TempHome {
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let ws = home.join("ws");
        std::fs::create_dir_all(ws.join("sub/pkg")).unwrap();
        std::fs::write(ws.join("MODULE.bazel"), "module(name = \"t\")\n").unwrap();
        TempHome {
            home,
            ws,
            host_id: "test-host-a".into(),
            extra_env: vec![("GLEISDREIECK_IDLE_EXIT_MS".into(), "60000".into())],
        }
    }

    pub fn ws_str(&self) -> String {
        self.ws.to_string_lossy().to_string()
    }

    pub fn canonical_ws(&self) -> PathBuf {
        std::fs::canonicalize(&self.ws).unwrap()
    }

    pub fn run_dir(&self) -> PathBuf {
        self.home.join(".cache/gleisdreieck/run")
    }

    pub fn w12(&self) -> String {
        gd_proto::paths::hash12(&self.canonical_ws().to_string_lossy())
    }

    pub fn socket(&self) -> PathBuf {
        self.run_dir().join(format!("{}.sock", self.w12()))
    }

    pub fn lock(&self) -> PathBuf {
        self.run_dir().join(format!("{}.lock", self.w12()))
    }

    pub fn state_dir(&self) -> PathBuf {
        let ws = self.canonical_ws().to_string_lossy().to_string();
        self.home.join(".cache/gleisdreieck/ws").join(gd_proto::paths::hash16(&ws))
    }

    /// A command for `program` with this home's environment.
    pub fn cmd(&self, program: &Path) -> Command {
        let mut c = Command::new(program);
        c.env("HOME", &self.home)
            .env_remove("XDG_CACHE_HOME")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("GLEISDREIECK_STATE_DIR")
            .env_remove("GLEISDREIECK_ENGINE")
            .env_remove("GLEISDREIECK_LAUNCHER")
            .env_remove("GLEISDREIECK_ENGINE_CHECK_MS")
            .env("GLEISDREIECK_HOST_ID", &self.host_id);
        for (k, v) in &self.extra_env {
            c.env(k, v);
        }
        c
    }

    pub fn ensure_cmd(&self, program: &Path, project: &str) -> Command {
        let mut c = self.cmd(program);
        c.args(gd_proto::ensure::argv(project, gd_proto::PROTO.major, "test/1", 3000));
        c
    }

    /// Runs `ensure` with the engine; returns the parsed line, the exit code and the wall time.
    pub fn ensure(&self, project: &str) -> (gd_proto::ensure::EnsureLine, i32, Duration) {
        let t = Instant::now();
        let out = self.ensure_cmd(Path::new(ENGINE), project).output().unwrap();
        let dt = t.elapsed();
        (parse_line(&out), out.status.code().unwrap_or(-1), dt)
    }

    pub fn daemon_json(&self) -> Option<serde_json::Value> {
        let s = std::fs::read_to_string(self.state_dir().join("daemon.json")).ok()?;
        serde_json::from_str(&s).ok()
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.state_dir().join("log/daemon.log")).unwrap_or_default()
    }

    pub fn client(&self) -> gd_daemon::server::client::Client {
        let mut c = gd_daemon::server::client::Client::connect(&self.socket()).unwrap();
        c.hello(gd_proto::ClientKind::Test, "test", false).unwrap();
        c
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        // Kill every daemon whose daemon.json lives under this home.
        for d in walk(&self.home.join(".cache/gleisdreieck/ws")).into_iter().chain(walk(&self.home.join("xdg"))) {
            if let Ok(s) = std::fs::read_to_string(d.join("daemon.json"))
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(&s)
                && let Some(pid) = v["pid"].as_i64()
                && v["exited"].is_null()
            {
                let _ = gd_daemon::sys::kill(pid as i32, gd_daemon::sys::SIGKILL);
            }
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() && !p.is_symlink() {
                    if p.join("daemon.json").exists() {
                        out.push(p.clone());
                    }
                    stack.push(p);
                }
            }
        }
    }
    out
}

pub fn parse_line(out: &Output) -> gd_proto::ensure::EnsureLine {
    let s = String::from_utf8_lossy(&out.stdout);
    gd_proto::ensure::EnsureLine::parse(&s)
        .unwrap_or_else(|| panic!("no JSON line: stdout={s:?} stderr={:?}", String::from_utf8_lossy(&out.stderr)))
}

/// Waits until `f` is true (polling every 10 ms).
pub fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    f()
}

/// The launcher binary (`gleisdreieck-daemon`): next to the engine when the workspace was built, else built once
/// into a private target directory.
pub fn launcher() -> PathBuf {
    let engine = Path::new(ENGINE);
    let dir = engine.parent().unwrap();
    for cand in [dir.join("gleisdreieck-daemon"), dir.parent().unwrap().join("gleisdreieck-daemon")] {
        if cand.is_file() {
            return cand;
        }
    }
    static BUILT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BUILT
        .get_or_init(|| {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let target = std::env::var("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| root.join("target"))
                .join("gd-launcher-for-tests");
            let cargo = option_env!("CARGO").unwrap_or("cargo");
            let st = Command::new(cargo)
                .current_dir(&root)
                .args(["build", "--offline", "-q", "-p", "gd-launcher", "--target-dir"])
                .arg(&target)
                .status()
                .unwrap();
            assert!(st.success(), "building gd-launcher failed");
            target.join("debug/gleisdreieck-daemon")
        })
        .clone()
}

/// Copies `src` to `dst` with mode 0755 (atomically: temp + rename, so a running copy keeps its inode).
pub fn install(src: &Path, dst: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
    let tmp = dst.with_extension("installing");
    std::fs::copy(src, &tmp).unwrap();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, dst).unwrap();
}
