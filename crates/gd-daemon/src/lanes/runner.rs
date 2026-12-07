//! The process runner (docs/DESIGN-v3-daemon.md §5.3.1, §5.3.4, §3.7, E-30): one Bazel client per run, started in its
//! **own process group** (`process_group(0)`, so SIGINT/SIGKILL reach the client and anything it forks, and the host's
//! group kill of the launcher never reaches it), stdin closed, stdout streamed in chunks and stderr split into lines on
//! two reader threads; the stdout thread reaps the child. A `spawn` record goes to the job journal before anything
//! waits on the child and a `done` record after the reap, so a crashed daemon's successor can interrupt orphans
//! (`lifecycle::journal::recover`, exact (pid, start time) matches only).
//!
//! The stderr thread scans every line for Bazel's lock messages (`BUSY_LOCK_MARKERS`, holder pid) and the
//! "discarding analysis cache" warning and reports them live through [`StderrNote`].

use crate::lifecycle::journal::{Journal, JournalEntry};
use crate::security::argv::LaneKind;
use crate::sys;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Longest stderr line passed on (longer lines are truncated; the rest up to the newline is dropped).
pub const MAX_STDERR_LINE: usize = 64 * 1024;
/// Bytes of stderr kept for the attempt's report.
pub const STDERR_TAIL: usize = 4 * 1024;

/// Receives a run's output. Called from the run's reader threads (stdout chunks in order, stderr lines in order).
pub trait Sink: Send + Sync {
    /// A stdout chunk.
    fn stdout(&self, chunk: &[u8]);
    /// A stderr line (without the line end, ANSI kept).
    fn stderr_line(&self, line: &str);
}

/// What the stderr scan found (reported as it happens).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StderrNote {
    /// "Another command (pid=N) is running. …" (waiting, or exit 9 with `--noblock_for_lock`).
    LockBusy(Option<u32>),
    /// "… discarding analysis cache" with the flags it names.
    DiscardedAnalysisCache(Vec<String>),
}

/// What to run.
#[derive(Debug, Clone)]
pub struct SpawnReq {
    /// Program (absolute, or a name looked up on the daemon's `PATH`).
    pub program: PathBuf,
    /// Arguments after the program (startup options, command, options, residue).
    pub argv: Vec<String>,
    /// Working directory (the workspace).
    pub cwd: PathBuf,
    /// Environment overrides (`daemon.toml [env]`; tests: fake-bazel's variables).
    pub env: Vec<(String, String)>,
    /// `(path, contents)` to write (0600) before spawning (`--target_pattern_file` / `--query_file`).
    pub pattern_file: Option<(String, String)>,
    /// Run id (the journal's `job` field: unique per process).
    pub run: u64,
    /// Lane (journal).
    pub lane: LaneKind,
}

/// The end of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Exit code (`None`: killed by a signal).
    pub code: Option<i32>,
    /// Lock holder named by Bazel, when it printed a lock line.
    pub lock_holder: Option<u32>,
    /// It printed a lock line.
    pub lock_busy: bool,
    /// Flags of a "discarding analysis cache" warning, if any.
    pub discarded: Option<Vec<String>>,
    /// The last [`STDERR_TAIL`] bytes of stderr.
    pub stderr_tail: String,
    /// Wall time from spawn to reap.
    pub wall: std::time::Duration,
}

/// A live run: pid and the signal path.
#[derive(Debug, Clone)]
pub struct RunHandle {
    /// Client pid (= its process group).
    pub pid: i32,
    /// `sys::process_start_time` right after the spawn (0 if unknown).
    pub start_time: u64,
    alive: Arc<Mutex<bool>>,
}

impl RunHandle {
    /// Signals the run's process group while the child is not reaped yet (never a reused pid). Returns whether a
    /// signal was sent.
    pub fn signal(&self, sig: i32) -> bool {
        let alive = self.alive.lock().unwrap_or_else(|e| e.into_inner());
        if !*alive {
            return false;
        }
        sys::kill_group(self.pid, sig).is_ok() || sys::kill(self.pid, sig).is_ok()
    }

    /// The child was reaped.
    pub fn reaped(&self) -> bool {
        !*self.alive.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default()
}

/// Writes a pattern/query file (0600, temp + rename).
pub fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&tmp)?;
        f.write_all(contents.as_bytes())?;
    }
    std::fs::rename(&tmp, path)
}

/// Splits a byte stream into lines at `\n` / `\r` with a per-line cap.
struct LineSplitter {
    buf: Vec<u8>,
    dropping: bool,
}

impl LineSplitter {
    fn new() -> Self {
        LineSplitter { buf: Vec::new(), dropping: false }
    }

    fn feed(&mut self, chunk: &[u8], mut line: impl FnMut(&str)) {
        for &b in chunk {
            if b == b'\n' || b == b'\r' {
                if !self.buf.is_empty() {
                    line(&String::from_utf8_lossy(&self.buf));
                }
                self.buf.clear();
                self.dropping = false;
            } else if self.buf.len() < MAX_STDERR_LINE {
                self.buf.push(b);
            } else if !self.dropping {
                self.dropping = true;
            }
        }
    }

    fn finish(&mut self, mut line: impl FnMut(&str)) {
        if !self.buf.is_empty() {
            line(&String::from_utf8_lossy(&self.buf));
        }
        self.buf.clear();
    }
}

struct ErrScan {
    lock_holder: Option<u32>,
    lock_busy: bool,
    discarded: Option<Vec<String>>,
    tail: Vec<u8>,
}

impl ErrScan {
    fn line(&mut self, l: &str, notes: &(dyn Fn(StderrNote) + Send + Sync)) {
        if gd_bazel_cli::is_busy_lock_line(l) {
            let pid = gd_bazel_cli::startup::lock_holder(l);
            self.lock_busy = true;
            self.lock_holder = pid.or(self.lock_holder);
            notes(StderrNote::LockBusy(pid));
        }
        if self.discarded.is_none()
            && let Some(flags) = gd_bazel_cli::flags::discarding_analysis_cache(l)
        {
            notes(StderrNote::DiscardedAnalysisCache(flags.clone()));
            self.discarded = Some(flags);
        }
        self.tail.extend_from_slice(l.as_bytes());
        self.tail.push(b'\n');
        if self.tail.len() > 2 * STDERR_TAIL {
            let cut = self.tail.len() - STDERR_TAIL;
            self.tail.drain(..cut);
        }
    }
}

/// Owns the child until the stdout thread reaps it; kills (process group) and reaps it when dropped unreaped.
struct ChildGuard(Option<std::process::Child>);

impl ChildGuard {
    /// Reaps the child and clears `alive` **under the same lock** that [`RunHandle::signal`] holds while signalling,
    /// so a signal can never reach a pid (or process group) the kernel has already handed to another process. The
    /// child normally exits when its pipes close; until then this polls `try_wait` without holding the lock.
    fn reap(&mut self, alive: &Mutex<bool>) -> std::io::Result<std::process::ExitStatus> {
        let Some(c) = self.0.as_mut() else { return Err(std::io::Error::other("already reaped")) };
        let mut pause = std::time::Duration::from_millis(1);
        loop {
            {
                let mut a = alive.lock().unwrap_or_else(|e| e.into_inner());
                match c.try_wait() {
                    Ok(Some(status)) => {
                        *a = false;
                        self.0 = None;
                        return Ok(status);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        // Not waitable any more (should not happen): never signal it again.
                        *a = false;
                        self.0 = None;
                        return Err(e);
                    }
                }
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(std::time::Duration::from_millis(50));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = sys::kill_group(c.id() as i32, sys::SIGKILL);
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Spawns a run. `sink` gets the output, `notes` the stderr findings (live), `done` the report after the reap (on
/// the stdout reader thread). The journal gets `spawn` before this returns and `done` after the reap.
pub fn spawn(
    req: SpawnReq,
    journal: Option<Arc<Journal>>,
    sink: Arc<dyn Sink>,
    notes: Arc<dyn Fn(StderrNote) + Send + Sync>,
    done: Box<dyn FnOnce(Report) + Send>,
) -> std::io::Result<RunHandle> {
    if let Some((path, contents)) = &req.pattern_file {
        write_private(Path::new(path), contents)?;
    }
    let mut cmd = Command::new(&req.program);
    cmd.args(&req.argv)
        .current_dir(&req.cwd)
        .envs(req.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let started = Instant::now();
    let mut child = cmd.spawn()?;
    let pid = child.id() as i32;
    let start_time = sys::process_start_time(pid).unwrap_or(0);
    let alive = Arc::new(Mutex::new(true));
    if let Some(j) = &journal {
        let entry = JournalEntry {
            job: req.run,
            pid,
            pgid: pid,
            start_time,
            argv0: req.program.to_string_lossy().to_string(),
            lane: if req.lane == LaneKind::Qob { "qob".into() } else { "main".into() },
            started_ms: now_ms(),
        };
        if let Err(e) = j.spawned(&entry) {
            crate::lifecycle::log::line(&format!("lanes: journal write failed: {e}"));
        }
    }
    let pipes = (child.stdout.take(), child.stderr.take());
    // From here on the child is killed and reaped if no reader thread takes it over (thread spawn failure).
    let mut guard = ChildGuard(Some(child));
    let (Some(mut out), Some(mut err)) = pipes else {
        return Err(std::io::Error::other("no pipes"));
    };
    let err_sink = sink.clone();
    let err_thread = std::thread::Builder::new().name(format!("gd-lane-err-{}", req.run)).spawn(move || {
        let mut scan = ErrScan { lock_holder: None, lock_busy: false, discarded: None, tail: Vec::new() };
        let mut split = LineSplitter::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match err.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => split.feed(buf.get(..n).unwrap_or_default(), |l| {
                    scan.line(l, &*notes);
                    err_sink.stderr_line(l);
                }),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        split.finish(|l| {
            scan.line(l, &*notes);
            err_sink.stderr_line(l);
        });
        scan
    })?;
    let alive2 = alive.clone();
    let run = req.run;
    std::thread::Builder::new().name(format!("gd-lane-out-{run}")).spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match out.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => sink.stdout(buf.get(..n).unwrap_or_default()),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let scan = err_thread.join().ok();
        let status = guard.reap(&alive2);
        if let Some(j) = &journal {
            let _ = j.done(run);
        }
        let code = status.ok().and_then(|s| s.code());
        let scan = scan.unwrap_or(ErrScan { lock_holder: None, lock_busy: false, discarded: None, tail: Vec::new() });
        done(Report {
            code,
            lock_holder: scan.lock_holder,
            lock_busy: scan.lock_busy,
            discarded: scan.discarded,
            stderr_tail: String::from_utf8_lossy(&scan.tail).to_string(),
            wall: started.elapsed(),
        });
    })?;
    Ok(RunHandle { pid, start_time, alive })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[derive(Default)]
    struct Collect {
        out: Mutex<Vec<u8>>,
        err: Mutex<Vec<String>>,
    }

    impl Sink for Collect {
        fn stdout(&self, chunk: &[u8]) {
            self.out.lock().unwrap().extend_from_slice(chunk);
        }
        fn stderr_line(&self, line: &str) {
            self.err.lock().unwrap().push(line.to_string());
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gdd-runner-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn req(script: &str, dir: &Path, run: u64) -> SpawnReq {
        SpawnReq {
            program: PathBuf::from("/bin/sh"),
            argv: vec!["-c".into(), script.into()],
            cwd: dir.to_path_buf(),
            env: vec![("GD_RUNNER_TEST".into(), "yes".into())],
            pattern_file: None,
            run,
            lane: LaneKind::Main,
        }
    }

    fn run_to_end(r: SpawnReq, journal: Option<Arc<Journal>>) -> (Arc<Collect>, Report, Vec<StderrNote>) {
        let sink = Arc::new(Collect::default());
        let notes = Arc::new(Mutex::new(Vec::new()));
        let n2 = notes.clone();
        let (tx, rx) = mpsc::channel();
        spawn(
            r,
            journal,
            sink.clone(),
            Arc::new(move |n| n2.lock().unwrap().push(n)),
            Box::new(move |rep| tx.send(rep).unwrap()),
        )
        .unwrap();
        let rep = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        let notes = notes.lock().unwrap().clone();
        (sink, rep, notes)
    }

    #[test]
    fn output_exit_env_cwd_and_journal() {
        let d = tmp("basic");
        let j = Arc::new(Journal::open(&d).unwrap());
        let script = "printf 'a\\nb'; echo \"env=$GD_RUNNER_TEST pwd=$(pwd -P)\" 1>&2; \
                      printf 'progress\\rdone\\n' 1>&2; exit 3";
        let (sink, rep, notes) = run_to_end(req(script, &d, 41), Some(j));
        assert_eq!(rep.code, Some(3));
        assert_eq!(&*sink.out.lock().unwrap(), b"a\nb");
        let canon = std::fs::canonicalize(&d).unwrap();
        assert_eq!(
            *sink.err.lock().unwrap(),
            vec![format!("env=yes pwd={}", canon.display()), "progress".to_string(), "done".to_string()]
        );
        assert!(notes.is_empty());
        assert!(!rep.lock_busy);
        // spawn + done → nothing unfinished.
        let text = std::fs::read_to_string(crate::lifecycle::journal::path(&d)).unwrap();
        assert!(text.contains("\"job\":41") && text.contains("\"t\":\"done\""), "{text}");
        assert!(crate::lifecycle::journal::unfinished(&d).is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn stderr_scan_and_pattern_file() {
        let d = tmp("scan");
        let pf = d.join("shards/t2-1.txt");
        let mut r = req(
            "cat shards/t2-1.txt; echo 'Another command (pid=4711) is running. Exiting immediately.' 1>&2; \
             echo 'WARNING: Build option --define has changed, discarding analysis cache.' 1>&2; exit 9",
            &d,
            2,
        );
        r.pattern_file = Some((pf.to_string_lossy().to_string(), "//a:b\n//c:d\n".into()));
        let (sink, rep, notes) = run_to_end(r, None);
        assert_eq!(rep.code, Some(9));
        assert_eq!(&*sink.out.lock().unwrap(), b"//a:b\n//c:d\n");
        assert!(rep.lock_busy);
        assert_eq!(rep.lock_holder, Some(4711));
        assert_eq!(rep.discarded, Some(vec!["--define".to_string()]));
        assert_eq!(
            notes,
            vec![StderrNote::LockBusy(Some(4711)), StderrNote::DiscardedAnalysisCache(vec!["--define".into()])]
        );
        assert!(rep.stderr_tail.contains("discarding analysis cache"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&pf).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn long_lines_are_capped() {
        let mut s = LineSplitter::new();
        let mut got = Vec::new();
        let long = vec![b'x'; MAX_STDERR_LINE + 10];
        s.feed(&long, |l| got.push(l.len()));
        s.feed(b"yy\nzz", |l| got.push(l.len()));
        s.finish(|l| got.push(l.len()));
        assert_eq!(got, vec![MAX_STDERR_LINE, 2]);
    }

    /// SIGINT reaches the whole process group (the client and what it forked); signals after the reap are no-ops.
    #[test]
    fn group_signals_and_no_signal_after_reap() {
        let d = tmp("sig");
        let sink = Arc::new(Collect::default());
        let (tx, rx) = mpsc::channel();
        // The child traps INT and exits 8 (like Bazel); a grandchild in the same group must die too.
        let h = spawn(
            req("sleep 30 & trap 'kill $!; exit 8' INT; echo started; wait", &d, 3),
            None,
            sink.clone(),
            Arc::new(|_| {}),
            Box::new(move |rep| tx.send(rep).unwrap()),
        )
        .unwrap();
        assert_eq!(sys::getpgid(h.pid).unwrap(), h.pid, "own process group");
        assert!(h.start_time > 0);
        let t = Instant::now();
        while sink.out.lock().unwrap().is_empty() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(h.signal(sys::SIGINT));
        let rep = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(rep.code, Some(8));
        assert!(h.reaped());
        assert!(!h.signal(sys::SIGINT), "no signal after the reap");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn spawn_failure() {
        let d = tmp("fail");
        let mut r = req("true", &d, 4);
        r.program = d.join("no-such-bazel");
        let res = spawn(r, None, Arc::new(Collect::default()), Arc::new(|_| {}), Box::new(|_| {}));
        assert!(res.is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
