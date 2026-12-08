//! One Bazel command of a daemon-native sync job, run through the lanes and waited for by the job's driver thread
//! (docs/DESIGN-v3-daemon.md §5.3, D28). The [`JobBody`] only forwards what the runner and the scheduler report
//! (attempt starts, stdout chunks, stderr lines, attempt ends) over a channel; the driver collects them, tails the
//! command's BEP file while it runs (`gd_bep::tail`, §5.7) and returns when the scheduler is done with the job.

use crate::lanes::{After, AttemptCx, AttemptEnd, Disposition, JobBody, JobSpec, Lanes};
use gd_bazel_cli::{BazelStatus, Invocation};
use gd_bep::tail::{BepTail, TailItem};
use gd_proto::JobId;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// Kept stderr tail (error messages, `show_repo` retries).
const STDERR_TAIL: usize = 64 << 10;
/// `ERROR:` lines kept per run.
const MAX_ERRORS: usize = 20;
/// How often a running command's BEP file is read.
pub const BEP_POLL: Duration = Duration::from_millis(100);
/// Bytes read from a BEP file per poll (the tail keeps at most one line; this bounds one read).
const BEP_READ: usize = 4 << 20;

/// A command to run.
pub struct Command {
    /// The invocation (startup options other than the lane's may be given).
    pub inv: Invocation,
    /// Scheduling.
    pub spec: JobSpec,
    /// Files written before every attempt (pattern and query files).
    pub files: Vec<(PathBuf, String)>,
    /// The BEP file the command writes (deleted before every attempt, tailed while it runs).
    pub bep: Option<PathBuf>,
    /// Stdout kept (more is dropped and flagged).
    pub stdout_max: usize,
    /// Program override.
    pub program: Option<PathBuf>,
    /// Keep `optionsParsed` events in the BEP tail (the options probe).
    pub keep_options: bool,
    /// Stop the command after this long ([`gd_bazel_cli::timeouts`]; queueing in the lanes and waiting for the server
    /// lock do not count): it is cancelled like a user cancel and the result has [`Run::timed_out`].
    pub timeout: Option<Duration>,
}

impl Command {
    /// A command with no files, no BEP and 16 MiB of stdout.
    pub fn new(inv: Invocation, spec: JobSpec) -> Command {
        Command {
            inv,
            spec,
            files: Vec::new(),
            bep: None,
            stdout_max: 16 << 20,
            program: None,
            keep_options: false,
            timeout: None,
        }
    }

    /// The command with a time limit of `secs`.
    pub fn timed(mut self, secs: u64) -> Command {
        self.timeout = Some(Duration::from_secs(secs));
        self
    }
}

/// The BEP kinds skipped by the options probe's tail: [`gd_bep::tail::SKIP_KINDS`] without `optionsParsed`.
pub const PROBE_SKIP_KINDS: &[&str] =
    &["pattern", "expanded", "progress", "structuredCommandLine", "unstructuredCommandLine"];

/// A Bazel `ERROR:` line, classified (v2.1 `sync::query::classify_error`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrLine {
    /// `//.bazelbsp/...` does not exist yet (expected before the first full sync).
    ExpectedSkip,
    /// A pattern problem: (subject, message).
    Pattern(String, String),
    /// Any other `ERROR:`/`FATAL:` line (message without the prefix).
    Other(String),
}

/// `None` for lines that are not Bazel `ERROR:` (or `FATAL:`) lines.
pub fn classify_error(line: &str, prefix: &str) -> Option<ErrLine> {
    let clean = gd_core::strip_ansi(line);
    let t = clean.trim();
    let t = match t.strip_prefix('(') {
        Some(rest) if rest.find(") ").is_some_and(|i| i <= 9) => rest.split_once(") ").map_or(t, |(_, r)| r),
        _ => t,
    };
    let msg = t.strip_prefix("ERROR:").or_else(|| t.strip_prefix("FATAL:"))?.trim().to_string();
    if gd_bazel_cli::is_expected_bazelbsp_skip(t, prefix) {
        return Some(ErrLine::ExpectedSkip);
    }
    for marker in ["Skipping '", "no such package '", "no such target '"] {
        if let Some(i) = msg.find(marker)
            && let Some(rest) = msg.get(i + marker.len()..)
            && let Some(end) = rest.find('\'')
            && let Some(subject) = rest.get(..end)
        {
            let subject = subject.trim_start_matches('@').to_string();
            return Some(ErrLine::Pattern(subject, msg.clone()));
        }
    }
    Some(ErrLine::Other(msg))
}

/// What one command produced (the final attempt).
#[derive(Debug, Clone)]
pub struct Run {
    /// Lanes job id.
    pub job: JobId,
    /// The scheduler's last report (`None`: the lanes were gone).
    pub end: Option<AttemptEnd>,
    /// Stdout of the final attempt (bounded).
    pub stdout: String,
    /// Stdout was cut.
    pub stdout_overflow: bool,
    /// Stderr tail of the final attempt.
    pub stderr_tail: String,
    /// `ERROR:` lines that are not pattern problems.
    pub errors: Vec<String>,
    /// Pattern problems `(subject, message)`.
    pub pattern_errors: Vec<(String, String)>,
    /// The `.bazelbsp` skip line was seen.
    pub expected_skip: bool,
    /// The driver asked the lanes to cancel the job.
    pub cancelled: bool,
    /// The driver stopped the command after [`Command::timeout`] (not a cancel).
    pub timed_out: bool,
    /// Attempts started.
    pub attempts: u32,
    /// Wall time from submission to the end.
    pub elapsed: Duration,
    /// Wall time of the final attempt's process.
    pub wall: Duration,
}

impl Run {
    /// Status of the final attempt (`Killed` when there is none).
    pub fn status(&self) -> BazelStatus {
        self.end.as_ref().map_or(BazelStatus::Killed, |e| e.status)
    }

    /// The exit code text (`exit 3`, `killed`).
    pub fn exit_text(&self) -> String {
        match self.end.as_ref().and_then(|e| e.code) {
            Some(c) => format!("exit {c}"),
            None => "killed".to_string(),
        }
    }

    /// The first error message.
    pub fn first_error(&self) -> Option<String> {
        self.end
            .as_ref()
            .and_then(|e| e.error.clone())
            .or_else(|| self.errors.first().cloned())
            .or_else(|| self.pattern_errors.first().map(|(_, m)| m.clone()))
    }

    /// Cancelled (by the driver, `job.cancel`, an untrusted/closed root or shutdown); a timeout is not a cancel.
    pub fn was_cancelled(&self) -> bool {
        self.cancelled || (!self.timed_out && self.end.as_ref().is_none_or(|e| e.cancelled))
    }

    fn classify(&mut self, line: &str, prefix: &str) {
        match classify_error(line, prefix) {
            Some(ErrLine::ExpectedSkip) => self.expected_skip = true,
            Some(ErrLine::Pattern(s, m)) if self.pattern_errors.len() < MAX_ERRORS => self.pattern_errors.push((s, m)),
            Some(ErrLine::Other(m)) if self.errors.len() < MAX_ERRORS => self.errors.push(m),
            Some(ErrLine::Pattern(..) | ErrLine::Other(_)) | None => {}
        }
    }

    fn reset_attempt(&mut self) {
        self.stdout.clear();
        self.stdout_overflow = false;
        self.stderr_tail.clear();
        self.errors.clear();
        self.pattern_errors.clear();
        self.expected_skip = false;
    }
}

/// `usable` statuses of v2.1 (data commands).
pub fn usable(s: BazelStatus) -> bool {
    matches!(s, BazelStatus::Success | BazelStatus::QueryPartial | BazelStatus::NoTests)
}

enum Msg {
    Attempt(u32),
    Stdout(Vec<u8>),
    Stderr(String),
    End(AttemptEnd),
}

struct Body {
    inv: Invocation,
    files: Vec<(PathBuf, String)>,
    bep: Option<PathBuf>,
    program: Option<PathBuf>,
    tx: Sender<Msg>,
}

impl JobBody for Body {
    fn command(&mut self, cx: &AttemptCx<'_>) -> Result<Invocation, String> {
        for (path, text) in &self.files {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        if let Some(b) = &self.bep {
            if let Some(dir) = b.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            let _ = std::fs::remove_file(b);
        }
        let _ = self.tx.send(Msg::Attempt(cx.attempt));
        Ok(self.inv.clone())
    }

    fn stdout(&mut self, chunk: &[u8]) {
        let _ = self.tx.send(Msg::Stdout(chunk.to_vec()));
    }

    fn stderr_line(&mut self, line: &str) {
        let _ = self.tx.send(Msg::Stderr(line.to_string()));
    }

    fn finished(&mut self, end: &AttemptEnd) -> After {
        let _ = self.tx.send(Msg::End(end.clone()));
        After::Done
    }

    fn program(&self) -> Option<PathBuf> {
        self.program.clone()
    }
}

/// Receives the BEP of the running attempt.
pub trait BepSink {
    /// A new attempt starts: forget the previous attempt's events.
    fn attempt(&mut self, _attempt: u32) {}
    /// Items tailed from the BEP file.
    fn items(&mut self, items: Vec<TailItem>);
}

/// Follows a growing BEP file (reads only new bytes each poll).
pub struct BepFollower {
    path: PathBuf,
    tail: BepTail,
    offset: u64,
    buf: Vec<u8>,
}

impl BepFollower {
    /// A follower of `path` with the native skip list (64 MiB lines; `pattern`/`progress`/… skipped).
    pub fn new(path: &Path) -> BepFollower {
        BepFollower { path: path.to_path_buf(), tail: BepTail::native(), offset: 0, buf: Vec::new() }
    }

    /// A follower that keeps `optionsParsed` (the options probe reads `cmdLine` from it).
    pub fn keeping_options(path: &Path) -> BepFollower {
        BepFollower {
            path: path.to_path_buf(),
            tail: BepTail::new(PROBE_SKIP_KINDS, gd_bep::tail::NATIVE_MAX_LINE),
            offset: 0,
            buf: Vec::new(),
        }
    }

    /// Reads what was appended since the last call (nothing when the file does not exist yet).
    pub fn poll(&mut self) -> Vec<TailItem> {
        let mut out = Vec::new();
        let Ok(mut f) = std::fs::File::open(&self.path) else { return out };
        use std::io::Seek;
        if f.seek(std::io::SeekFrom::Start(self.offset)).is_err() {
            return out;
        }
        loop {
            self.buf.resize(BEP_READ, 0);
            let n = match f.read(&mut self.buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            self.offset += n as u64;
            if let Some(chunk) = self.buf.get(..n) {
                self.tail.feed(chunk, &mut out);
            }
            if n < BEP_READ {
                break;
            }
        }
        self.buf = Vec::new();
        out
    }

    /// The final read after the process ended (a last line without `'\n'` counts).
    pub fn finish(&mut self) -> Vec<TailItem> {
        let mut out = self.poll();
        self.tail.end_of_stream(&mut out);
        out
    }

    /// Bytes consumed.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Lines that were not valid BEP JSON.
    pub fn invalid_lines(&self) -> u64 {
        self.tail.invalid_lines()
    }
}

/// Runs `cmd` through `lanes` and waits for its end. `cancel` is checked every [`BEP_POLL`]: once set, the job is
/// cancelled (SIGINT to Bazel's process group, SIGKILL after 5 s); so is a command running longer than its
/// [`Command::timeout`] (counted from the attempt's start, without the time Bazel waits for the server lock: the clock
/// restarts at the first stderr line after a lock message). `bep` receives the tailed BEP of every attempt;
/// `prefix` is the package prefix for the `.bazelbsp` skip detection; `on_job` gets the lanes job id at once.
pub fn run(
    lanes: &Lanes,
    cmd: Command,
    cancel: &AtomicBool,
    mut bep: Option<&mut dyn BepSink>,
    prefix: &str,
    on_job: &mut dyn FnMut(JobId),
) -> Run {
    let (tx, rx): (Sender<Msg>, Receiver<Msg>) = std::sync::mpsc::channel();
    let started = Instant::now();
    let bep_path = cmd.bep.clone();
    let stdout_max = cmd.stdout_max;
    let keep_options = cmd.keep_options;
    let timeout = cmd.timeout;
    let follow = |p: &Path| if keep_options { BepFollower::keeping_options(p) } else { BepFollower::new(p) };
    let body = Body { inv: cmd.inv, files: cmd.files, bep: cmd.bep, program: cmd.program, tx };
    let job = lanes.submit(cmd.spec, Box::new(body));
    on_job(job);
    let mut run = Run {
        job,
        end: None,
        stdout: String::new(),
        stdout_overflow: false,
        stderr_tail: String::new(),
        errors: Vec::new(),
        pattern_errors: Vec::new(),
        expected_skip: false,
        cancelled: false,
        timed_out: false,
        attempts: 0,
        elapsed: Duration::ZERO,
        wall: Duration::ZERO,
    };
    let mut raw_stdout: Vec<u8> = Vec::new();
    let mut follower = bep_path.as_deref().map(follow);
    let mut last_poll = Instant::now();
    // Start of the timeout clock (`None`: no attempt running, or waiting for the server lock).
    let mut clock: Option<Instant> = None;
    let mut lock_wait = false;
    loop {
        if cancel.load(Ordering::Relaxed) && !run.cancelled {
            run.cancelled = true;
            lanes.cancel(job);
        }
        if let (Some(limit), Some(at)) = (timeout, clock)
            && !run.timed_out
            && !run.cancelled
            && at.elapsed() >= limit
        {
            run.timed_out = true;
            lanes.cancel(job);
        }
        // Tail the BEP on time, not only when the channel is quiet: a chatty stderr (one line < 100 ms apart) would
        // otherwise postpone every info file to the end of the command.
        if last_poll.elapsed() >= BEP_POLL {
            last_poll = Instant::now();
            if let (Some(f), Some(b)) = (follower.as_mut(), bep.as_deref_mut()) {
                let items = f.poll();
                if !items.is_empty() {
                    b.items(items);
                }
            }
        }
        match rx.recv_timeout(BEP_POLL.saturating_sub(last_poll.elapsed())) {
            Ok(Msg::Attempt(n)) => {
                clock = Some(Instant::now());
                lock_wait = false;
                run.attempts = run.attempts.max(n);
                run.reset_attempt();
                raw_stdout.clear();
                if let Some(p) = &bep_path {
                    follower = Some(follow(p));
                }
                if let Some(b) = bep.as_deref_mut() {
                    b.attempt(n);
                }
            }
            Ok(Msg::Stdout(chunk)) => {
                if raw_stdout.len().saturating_add(chunk.len()) > stdout_max {
                    run.stdout_overflow = true;
                } else {
                    raw_stdout.extend_from_slice(&chunk);
                }
            }
            Ok(Msg::Stderr(line)) => {
                if gd_bazel_cli::BUSY_LOCK_MARKERS.iter().any(|m| line.contains(m)) {
                    lock_wait = true;
                    clock = None;
                } else if lock_wait {
                    lock_wait = false;
                    clock = Some(Instant::now());
                }
                run.stderr_tail.push_str(&line);
                run.stderr_tail.push('\n');
                if run.stderr_tail.len() > STDERR_TAIL {
                    let cut = run.stderr_tail.ceil_char_boundary(run.stderr_tail.len() - STDERR_TAIL / 2);
                    run.stderr_tail = run.stderr_tail.split_off(cut);
                }
                run.classify(&line, prefix);
            }
            Ok(Msg::End(end)) => {
                let last = end.disposition == Disposition::Final || end.cancelled;
                if let (Some(f), Some(b)) = (follower.as_mut(), bep.as_deref_mut()) {
                    let items = f.finish();
                    if !items.is_empty() {
                        b.items(items);
                    }
                }
                run.wall = end.wall;
                run.end = Some(end);
                if last {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    run.stdout = String::from_utf8_lossy(&raw_stdout).into_owned();
    run.elapsed = started.elapsed();
    run
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_lines() {
        assert_eq!(classify_error("INFO: x", ""), None);
        assert_eq!(classify_error("ERROR: boom", ""), Some(ErrLine::Other("boom".into())));
        assert_eq!(
            classify_error("ERROR: no such package 'a/b': BUILD file not found", ""),
            Some(ErrLine::Pattern("a/b".into(), "no such package 'a/b': BUILD file not found".into()))
        );
        assert_eq!(classify_error("(12:00:01) FATAL: crash", ""), Some(ErrLine::Other("crash".into())));
    }

    /// A scratch workspace with an executable `bazel` shell script.
    fn script_bazel(tag: &str, body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gd-timeout-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ws")).unwrap();
        std::fs::write(dir.join("ws").join("MODULE.bazel"), "").unwrap();
        let prog = dir.join("bazel");
        std::fs::write(&prog, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, prog)
    }

    fn lanes_for(dir: &Path, prog: &Path) -> crate::lanes::Lanes {
        let mut cfg = crate::lanes::LanesConfig::new(dir.join("ws"), dir.join("state"), prog);
        cfg.journal = false;
        crate::lanes::Lanes::start(cfg, std::sync::Arc::new(crate::lanes::NullSink)).unwrap()
    }

    fn mod_graph(timeout: Duration) -> Command {
        let spec = JobSpec::new(gd_proto::JobKind::Sync, "Resolving repositories", crate::lanes::Prio::P0);
        let mut c = Command::new(gd_bazel_cli::mod_graph_json(), spec);
        c.timeout = Some(timeout);
        c
    }

    /// The reported hang: a `mod graph` that prints "no actions running" forever is stopped after its time limit; the
    /// result is a timeout, not a cancel.
    #[cfg(unix)]
    #[test]
    fn a_hanging_command_is_stopped_after_its_timeout() {
        let body = "while true; do echo \"($(date +%H:%M:%S)) no actions running\" >&2; sleep 0.1; done";
        let (dir, prog) = script_bazel("hang", body);
        let lanes = lanes_for(&dir, &prog);
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let r = run(&lanes, mod_graph(Duration::from_millis(1500)), &cancel, None, "", &mut |_| {});
        assert!(r.timed_out, "{r:?}");
        assert!(!r.was_cancelled());
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
        assert!(r.stderr_tail.contains("no actions running"));
        lanes.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Waiting for the server lock does not count: the clock starts again at the first line after the lock message.
    #[cfg(unix)]
    #[test]
    fn waiting_for_the_lock_does_not_count() {
        let body = "echo 'Another command (pid=4242) is running. Waiting for it to complete on the server \
                    (server_pid=1)...' >&2\nsleep 2\necho 'Computing main repo mapping:' >&2\nsleep 0.3\necho '{}'";
        let (dir, prog) = script_bazel("lock", body);
        let lanes = lanes_for(&dir, &prog);
        let cancel = AtomicBool::new(false);
        let r = run(&lanes, mod_graph(Duration::from_millis(1200)), &cancel, None, "", &mut |_| {});
        assert!(!r.timed_out, "{r:?}");
        assert_eq!(r.end.as_ref().and_then(|e| e.code), Some(0));
        assert_eq!(r.stdout.trim(), "{}");
        lanes.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn follower_reads_only_new_bytes() {
        let dir = std::env::temp_dir().join(format!("gd24b-follow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("b.json");
        let mut f = BepFollower::new(&p);
        assert!(f.poll().is_empty(), "missing file");
        let started = r#"{"id":{"started":{}},"started":{"uuid":"u","command":"build"}}"#;
        let done = r#"{"id":{"buildFinished":{}},"finished":{"exitCode":{"name":"SUCCESS"}},"lastMessage":true}"#;
        std::fs::write(&p, format!("{started}\n{}", done.get(..10).unwrap())).unwrap();
        let a = f.poll();
        assert_eq!(a.len(), 1);
        std::fs::write(&p, format!("{started}\n{done}")).unwrap();
        let b = f.finish();
        assert!(b.iter().any(|i| matches!(i, TailItem::Event(_))), "{b:?}");
        assert_eq!(f.offset() as usize, started.len() + 1 + done.len());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
