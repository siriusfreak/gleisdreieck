//! Per-output-base server emulation: server state (pid, startup options, heap, analysis-cache key), server start and
//! restart, the command lock (`<output_base>/lock`, `flock`), and the lock holder that outlives a killed client.

use crate::cli;
use crate::ctx::{Ctx, Stop, now_ms};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// argv[1] of the lock-holder helper process.
pub const HOLD_ARG: &str = "__fake_bazel_hold_lock";

/// Persistent state of the emulated server of one output base.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerState {
    /// Server pid (synthetic; changes with every start).
    pub pid: u32,
    /// Start time, epoch ms.
    pub started_ms: u64,
    /// Server-relevant startup options it was started with.
    pub startup: Vec<String>,
    /// Release.
    pub version: String,
    /// Retained heap, MB.
    pub heap_mb: f64,
    /// Commands served.
    pub commands: u64,
    /// Analysis-affecting options of the last analysing command (`None` = no analysis cache).
    pub last_config: Option<Vec<String>>,
    /// End of the last command, epoch ms.
    pub last_end_ms: u64,
    /// `--max_idle_secs` (0 = never).
    pub max_idle_secs: u64,
}

/// `<output_base>/fake-bazel/`.
pub fn fake_dir(ob: &Path) -> PathBuf {
    ob.join("fake-bazel")
}

fn lock_file(path: &Path) -> std::io::Result<File> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path)
}

/// Runs `f` on the server state of `ob` under the state lock and writes it back (`None` deletes it).
pub fn with_state<T>(ob: &Path, f: impl FnOnce(&mut Option<ServerState>) -> T) -> std::io::Result<T> {
    let dir = fake_dir(ob);
    let lock = lock_file(&dir.join("state.lock"))?;
    lock.lock()?;
    let path = dir.join("server.json");
    let mut st: Option<ServerState> = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok());
    let before = st.clone();
    let out = f(&mut st);
    if st != before {
        match &st {
            Some(s) => {
                let tmp = dir.join("server.json.tmp");
                std::fs::write(&tmp, serde_json::to_string_pretty(s).unwrap_or_default())?;
                std::fs::rename(&tmp, &path)?;
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    drop(lock);
    Ok(out)
}

/// Reads the state without changing it.
pub fn read_state(ob: &Path) -> Option<ServerState> {
    with_state(ob, |s| s.clone()).ok().flatten()
}

/// Startup options that make up the server's identity (a change restarts it, like Bazel's
/// "Running Bazel server needs to be killed, because the startup options are different").
pub fn server_startup(startup: &[String]) -> Vec<String> {
    const CLIENT_ONLY: &[&str] = &[
        "output_base",
        "output_user_root",
        "block_for_lock",
        "noblock_for_lock",
        "bazelrc",
        "workspace_rc",
        "noworkspace_rc",
        "home_rc",
        "nohome_rc",
        "system_rc",
        "nosystem_rc",
        "max_idle_secs",
        "client_debug",
        "noclient_debug",
        "ignore_all_rc_files",
    ];
    let mut v: Vec<String> = startup
        .iter()
        .filter(|o| {
            let name = o.trim_start_matches("--");
            let name = name.split('=').next().unwrap_or_default();
            !CLIENT_ONLY.contains(&name)
        })
        .cloned()
        .collect();
    v.sort();
    v
}

/// Max heap in MB: `--host_jvm_args=-Xmx…`, else the scenario's `heap.max_mb`, else 8192.
pub fn max_heap_mb(ctx: &Ctx) -> f64 {
    for o in ctx.startup.iter().rev() {
        if let Some(x) = o.strip_prefix("--host_jvm_args=-Xmx")
            && let Some(mb) = parse_size_mb(x)
        {
            return mb;
        }
    }
    ctx.loaded.scenario.heap.max_mb.unwrap_or(8192.0)
}

fn parse_size_mb(s: &str) -> Option<f64> {
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: f64 = num.parse().ok()?;
    Some(match unit.to_ascii_lowercase().as_str() {
        "" => n / 1_048_576.0,
        "k" => n / 1024.0,
        "m" => n,
        "g" => n * 1024.0,
        _ => return None,
    })
}

/// Heap of a fresh server, MB.
pub fn base_heap_mb(ctx: &Ctx) -> f64 {
    ctx.loaded.scenario.heap.base_mb.unwrap_or(64.0)
}

fn next_generation(ob: &Path) -> u64 {
    let p = fake_dir(ob).join("generation");
    let g = std::fs::read_to_string(&p).ok().and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(0) + 1;
    let _ = std::fs::write(&p, g.to_string());
    g
}

fn synthetic_pid(ob: &Path, generation: u64) -> u32 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in ob.to_string_lossy().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    20_000 + ((h.wrapping_add(generation.wrapping_mul(7919))) % 40_000) as u32
}

/// Makes sure a server runs for the context's output base (starting or restarting it, with Bazel's messages unless
/// `quiet`). Returns the server pid.
pub fn ensure_server(ctx: &mut Ctx, quiet: bool) -> Result<u32, Stop> {
    let wanted = server_startup(&ctx.startup);
    let max_idle = cli::startup_value(&ctx.startup, "max_idle_secs").and_then(|v| v.parse().ok()).unwrap_or(10_800);
    let version = ctx.version.clone();
    let base = base_heap_mb(ctx);
    let ob = ctx.ob.clone();
    let mut msg = String::new();
    let mut started = false;
    let pid = with_state(&ob, |st| {
        let now = now_ms();
        let alive = st.as_ref().filter(|s| {
            s.version == version
                && (s.max_idle_secs == 0 || now.saturating_sub(s.last_end_ms) <= s.max_idle_secs * 1000)
        });
        let restart = match alive {
            Some(s) if s.startup == wanted => None,
            Some(_) => {
                Some("WARNING: Running Bazel server needs to be killed, because the startup options are different.\n")
            }
            None => Some(""),
        };
        if let Some(prefix) = restart {
            msg.push_str(prefix);
            msg.push_str(&format!("Starting local Bazel server ({version}) and connecting to it...\n"));
            started = true;
            let generation = next_generation(&ob);
            *st = Some(ServerState {
                pid: synthetic_pid(&ob, generation),
                started_ms: now,
                startup: wanted.clone(),
                version: version.clone(),
                heap_mb: base,
                commands: 0,
                last_config: None,
                last_end_ms: now,
                max_idle_secs: max_idle,
            });
        } else if let Some(s) = st.as_mut() {
            s.max_idle_secs = max_idle;
        }
        st.as_ref().map(|s| s.pid).unwrap_or_default()
    })
    .map_err(Stop::from)?;
    ctx.note("server_pid", pid);
    if started {
        ctx.note("server_started", true);
        if !quiet {
            ctx.eprint(&msg);
        }
        let ms = ctx.loaded.scenario.server.start_ms;
        ctx.sleep(ms)?;
    }
    Ok(pid)
}

/// Stops the server of the output base (state removed).
pub fn kill_server(ob: &Path) {
    let _ = with_state(ob, |st| *st = None);
}

/// The held command lock (released on drop, together with the holder process).
#[derive(Debug)]
pub struct CmdLock {
    _file: File,
    holder: Option<Child>,
}

impl Drop for CmdLock {
    fn drop(&mut self) {
        if let Some(mut c) = self.holder.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Result of [`acquire`] when the lock was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockFail {
    /// `--noblock_for_lock` and the lock is held: exit 9 (message printed).
    Busy,
    /// Interrupted while waiting.
    Stop(Stop),
}

/// Takes `<output_base>/lock` like the Bazel client: waits with "Another command (pid=N) is running. Waiting for it
/// to complete on the server (server_pid=S)..." or, with `--noblock_for_lock`, prints "… Exiting immediately." and
/// fails with [`LockFail::Busy`]. With a linger > 0 a holder process (own process group, sharing the lock's open file
/// description) keeps the lock for `linger_ms` after this client is killed.
pub fn acquire(ctx: &mut Ctx, linger_ms: u64) -> Result<CmdLock, LockFail> {
    let path = ctx.ob.join("lock");
    let file = lock_file(&path).map_err(|e| LockFail::Stop(Stop::Io(e.to_string())))?;
    let owner_path = fake_dir(&ctx.ob).join("lock-owner");
    let noblock = cli::startup_flag(&ctx.startup, "noblock_for_lock");
    let mut announced = false;
    let wait_start = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => return Err(LockFail::Stop(Stop::Io(e.to_string()))),
        }
        if !announced {
            announced = true;
            let owner = std::fs::read_to_string(&owner_path).unwrap_or_default().trim().to_string();
            let owner = if owner.is_empty() { "0".to_string() } else { owner };
            if noblock {
                ctx.eprint(&format!("Another command (pid={owner}) is running. Exiting immediately.\n"));
                ctx.note("lock", "busy");
                return Err(LockFail::Busy);
            }
            let spid = read_state(&ctx.ob).map(|s| s.pid).unwrap_or_default();
            ctx.eprint(&format!(
                "Another command (pid={owner}) is running. Waiting for it to complete on the server (server_pid={spid})...\n"
            ));
        }
        if let Err(s) = ctx.check() {
            return Err(LockFail::Stop(s));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if announced {
        ctx.note("lock_waited_ms", wait_start.elapsed().as_millis() as u64);
    }
    let _ = std::fs::write(&owner_path, ctx.client_pid.to_string());
    let holder = if linger_ms > 0 { spawn_holder(&file, ctx.scaled(linger_ms).as_millis() as u64) } else { None };
    Ok(CmdLock { _file: file, holder })
}

fn spawn_holder(file: &File, linger_ms: u64) -> Option<Child> {
    let exe = std::env::current_exe().ok()?;
    let dup = file.try_clone().ok()?;
    let mut cmd = Command::new(exe);
    cmd.arg(HOLD_ARG)
        .arg(linger_ms.to_string())
        .stdin(Stdio::from(dup))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_remove("FAKE_BAZEL_WORKER");
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd.spawn().ok()?;
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            while matches!(out.read(&mut buf), Ok(n) if n > 0) {}
        });
    }
    Some(child)
}

/// Main of the holder process: stdin is the locked file; it writes a heartbeat to its stdout (a pipe read by the
/// client). When the client dies, the write fails (EPIPE; Rust ignores SIGPIPE), and the holder keeps the lock for
/// `linger_ms` more — the time a real server needs to notice the dead client and cancel its command.
pub fn holder_main(args: &[String]) -> i32 {
    let linger: u64 = args.first().and_then(|a| a.parse().ok()).unwrap_or(0);
    let mut out = std::io::stdout();
    loop {
        if out.write_all(b".").and_then(|()| out.flush()).is_err() {
            std::thread::sleep(Duration::from_millis(linger));
            return 0;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_identity_and_sizes() {
        let s: Vec<String> = ["--output_base=/x", "--noblock_for_lock", "--host_jvm_args=-Xmx2g", "--max_idle_secs=5"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(server_startup(&s), vec!["--host_jvm_args=-Xmx2g".to_string()]);
        assert_eq!(parse_size_mb("2g"), Some(2048.0));
        assert_eq!(parse_size_mb("512m"), Some(512.0));
        assert_eq!(parse_size_mb("1048576"), Some(1.0));
        assert_eq!(parse_size_mb("1x"), None);
    }

    #[test]
    fn state_round_trip() {
        let d = std::env::temp_dir().join(format!("fake-bazel-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(read_state(&d), None);
        with_state(&d, |s| *s = Some(ServerState { pid: 7, ..ServerState::default() })).unwrap();
        assert_eq!(read_state(&d).map(|s| s.pid), Some(7));
        kill_server(&d);
        assert_eq!(read_state(&d), None);
        assert_ne!(synthetic_pid(&d, 1), synthetic_pid(&d, 2));
        let _ = std::fs::remove_dir_all(&d);
    }
}
