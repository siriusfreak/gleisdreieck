//! Per-invocation context: resolved paths, scenario, clock and interrupt flag, output streams, the invocation log.

use crate::cli::Invocation;
use crate::scenario::{Loaded, Pacing, Rule};
use std::io::{BufWriter, Stdout, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Why work stopped early.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// SIGINT (relayed through the cancel file).
    Interrupted,
    /// A rule's `stop_after` limit was reached.
    Limit,
    /// The reader of our stdout went away, or another I/O failure.
    Io(String),
}

impl From<std::io::Error> for Stop {
    fn from(e: std::io::Error) -> Self {
        Stop::Io(e.to_string())
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default()
}

/// The invocation context.
#[derive(Debug)]
pub struct Ctx {
    /// Parsed argv.
    pub inv: Invocation,
    /// Scenario.
    pub loaded: Loaded,
    /// Canonical workspace root.
    pub workspace: PathBuf,
    /// Effective startup options (rc files first, then the command line).
    pub startup: Vec<String>,
    /// Output user root.
    pub our: PathBuf,
    /// Output base.
    pub ob: PathBuf,
    /// `true` when the output base is the query output base (`qob`).
    pub is_qob: bool,
    /// Bazel release.
    pub version: String,
    /// Generator output (`gen-scale --out`), when present.
    pub gen_dir: Option<PathBuf>,
    /// Scenario state dir.
    pub state_dir: PathBuf,
    /// The rule that matched (index, rule).
    pub rule: Option<(usize, Rule)>,
    /// Interrupt flag (set by the cancel-file watcher).
    pub cancel: Arc<AtomicBool>,
    /// The client (relay shell) died: the "server" cancels the command, as Bazel's server does when its client
    /// disconnects. Not affected by `ignore_sigint`.
    pub gone: Arc<AtomicBool>,
    /// Pid of the client process (the relay shell keeps the original pid).
    pub client_pid: u32,
    /// Start of the invocation.
    pub started: Instant,
    /// Start of the invocation (epoch ms).
    pub started_ms: u64,
    /// Buffered stdout.
    pub out: BufWriter<Stdout>,
    /// Units of work done (records, targets).
    pub units: u64,
    /// Where the output came from (`generator`, `generic`, `replay:<file>`, …), for the log.
    pub source: String,
    /// Extra log fields.
    pub notes: Vec<(String, serde_json::Value)>,
}

impl Ctx {
    /// Execution root.
    pub fn exec_root(&self) -> PathBuf {
        self.ob.join("execroot").join("_main")
    }

    /// `<platform>-fastbuild`.
    pub fn config_dir(&self) -> String {
        format!("{}-fastbuild", self.loaded.scenario.platform.clone().unwrap_or_else(|| "darwin_arm64".into()))
    }

    /// The lane name.
    pub fn lane(&self) -> &'static str {
        if self.is_qob { "qob" } else { "main" }
    }

    /// Effective pacing (rule override, else scenario).
    pub fn pacing(&self) -> Pacing {
        self.rule
            .as_ref()
            .and_then(|(_, r)| r.then.pacing.clone())
            .unwrap_or_else(|| self.loaded.scenario.pacing.clone())
    }

    /// Scaled duration.
    pub fn scaled(&self, ms: u64) -> Duration {
        Duration::from_secs_f64(ms as f64 * self.loaded.time_scale() / 1000.0)
    }

    /// Whether SIGINT is ignored in this invocation.
    pub fn ignores_sigint(&self) -> bool {
        self.rule.as_ref().is_some_and(|(_, r)| r.then.ignore_sigint)
    }

    /// `Err(Interrupted)` once SIGINT arrived (unless ignored).
    pub fn check(&self) -> Result<(), Stop> {
        let interrupted = self.cancel.load(Ordering::Relaxed) && !self.ignores_sigint();
        if interrupted || self.gone.load(Ordering::Relaxed) { Err(Stop::Interrupted) } else { Ok(()) }
    }

    /// Sleeps `ms` (scaled), waking up early on SIGINT.
    pub fn sleep(&self, ms: u64) -> Result<(), Stop> {
        let end = Instant::now() + self.scaled(ms);
        loop {
            self.check()?;
            let now = Instant::now();
            if now >= end {
                return Ok(());
            }
            std::thread::sleep((end - now).min(Duration::from_millis(5)));
        }
    }

    /// Writes to stdout (buffered).
    pub fn print(&mut self, s: &[u8]) -> Result<(), Stop> {
        self.out.write_all(s)?;
        Ok(())
    }

    /// Flushes stdout.
    pub fn flush(&mut self) -> Result<(), Stop> {
        self.out.flush()?;
        Ok(())
    }

    /// Writes to stderr (unbuffered, errors ignored). Flushes stdout first so that the two streams interleave in
    /// order for readers of a merged console.
    pub fn eprint(&mut self, s: &str) {
        let _ = self.out.flush();
        let _ = std::io::stderr().write_all(s.as_bytes());
    }

    /// Adds a log field.
    pub fn note(&mut self, key: &str, v: impl Into<serde_json::Value>) {
        self.notes.push((key.to_string(), v.into()));
    }

    /// Query/target patterns text used by rule conditions (residue, pattern/query files).
    pub fn patterns_text(&self) -> String {
        let mut s = self.inv.residue.join(" ");
        for f in [self.inv.opt("query_file"), self.inv.opt("target_pattern_file")].into_iter().flatten() {
            if let Ok(t) = std::fs::read_to_string(self.cwd_path(f)) {
                s.push('\n');
                s.push_str(&t);
            }
        }
        s
    }

    /// Resolves a path argument against the working directory.
    pub fn cwd_path(&self, p: &str) -> PathBuf {
        let p = Path::new(p);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_else(|_| self.workspace.clone()).join(p)
        }
    }
}

/// Appends one JSON line to the invocation log (`FAKE_BAZEL_LOG`, else the scenario's `log`). One `write` per line
/// with `O_APPEND`, so concurrent invocations do not interleave.
pub fn log_line(path: Option<&Path>, v: &serde_json::Value) {
    let Some(path) = path else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut line = v.to_string();
    line.push('\n');
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Watches the cancel file the relay shell creates on SIGINT (sets `flag`) and the relay shell itself: when the
/// worker's parent is no longer `client_pid`, the client died (sets `gone`).
pub fn watch_cancel(path: Option<PathBuf>, flag: Arc<AtomicBool>, client_pid: Option<u32>, gone: Arc<AtomicBool>) {
    if path.is_none() && client_pid.is_none() {
        return;
    }
    std::thread::spawn(move || {
        loop {
            if path.as_ref().is_some_and(|p| p.exists()) && !flag.load(Ordering::Relaxed) {
                flag.store(true, Ordering::Relaxed);
            }
            if client_pid.is_some_and(|c| std::os::unix::process::parent_id() != c) {
                gone.store(true, Ordering::Relaxed);
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
}
