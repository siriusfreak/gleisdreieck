//! Lane-aware command composition for the daemon's two Bazel lanes (docs/DESIGN-v3-daemon.md §5.3, D23, D26; WP22b).
//!
//! A **lane** is one output base with at most one running command: `main` (the user's output base) and `qob` (the
//! separate query output base `<state>/qob`, opt-in, §16.6 item 4). [`for_lane`] turns an [`Invocation`] produced by
//! any builder of this crate into the command line of a lane:
//! - startup options are composed here only (§8.3): the lane's own (`--output_base`, `--max_idle_secs`,
//!   `--host_jvm_args=-Xmx…` for `qob`) and `--noblock_for_lock` when the scheduler asks for it (P1/P2 on main);
//! - `qob` `query` commands get [`QOB_COMMAND_OPTIONS`] (`--notrack_incremental_state --nokeep_state_after_build`);
//! - the two assertions of §5.3.6 hold: those options are **never** combined with the main output base (they wipe the
//!   user's analysis graph, R-5) and `qob` never runs `build` & co. (it would re-point the workspace's `bazel-*`
//!   symlinks, R-10); [`check`] re-asserts them on a finished invocation.
//!
//! Pure functions, no I/O (wasm-safe like the rest of the crate).

use crate::Invocation;
use std::fmt;

/// `--noblock_for_lock` (startup): exit 9 at once when another command holds the server lock [U-23, U-32].
pub const NOBLOCK_FOR_LOCK: &str = "--noblock_for_lock";

/// Command options every `qob` query carries; never sent to the main output base (§5.3.6, D26).
pub const QOB_COMMAND_OPTIONS: &[&str] = &["--notrack_incremental_state", "--nokeep_state_after_build"];

/// Commands the query output base may run: `query` and `info` (§5.3.6), plus `shutdown` for the heap policy and OOM
/// recovery (§5.3.5, §3.7). Never `build`/`test`/`run`/`coverage`/`cquery`/`aquery`.
pub const QOB_COMMANDS: &[&str] = &["query", "info", "shutdown"];

/// `--max_idle_secs` of the `qob` server (§5.3.6).
pub const QOB_MAX_IDLE_SECS: u32 = 600;

/// Startup options the lane composes; a builder or the user never sets them for a lane command.
const LANE_STARTUP: &[&str] = &["output_base", "max_idle_secs", "block_for_lock", "noblock_for_lock"];

/// The lane of a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    /// The user's output base.
    Main,
    /// The separate query output base.
    Qob,
}

impl Lane {
    /// `"main"` / `"qob"`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Qob => "qob",
        }
    }
}

/// Startup options of the `qob` server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QobStartup {
    /// Absolute `<state>/qob`.
    pub output_base: String,
    /// `-Xmx` in MiB (`daemon.toml qob_heap_mib`, default `min(25 % RAM, 8 GiB)`).
    pub heap_mib: u64,
    /// `--max_idle_secs` ([`QOB_MAX_IDLE_SECS`]).
    pub max_idle_secs: u32,
    /// Background scheduling of the `qob` server (§5.2, S-18), never of the main server.
    pub priority: QobPriority,
}

/// How the `qob` server is kept below the editor's threads (§5.2: "started under nice 10"). Bazel's own startup
/// options are used, so the daemon runs no wrapper program (§8.3) and needs no `unsafe` `setpriority` before `exec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QobPriority {
    /// No option.
    #[default]
    Normal,
    /// `--macos_qos_class=utility` (accepted by 7.5.0, 8.2.0, 9.3.3; measured).
    MacosUtility,
    /// `--batch_cpu_scheduling --io_nice_level=7` (Linux: `SCHED_BATCH`, idle-ish I/O).
    LinuxBatch,
}

impl QobPriority {
    /// The choice for the OS this code was compiled for (the daemon runs Bazel on its own host).
    pub fn for_host() -> QobPriority {
        if cfg!(target_os = "macos") {
            QobPriority::MacosUtility
        } else if cfg!(target_os = "linux") {
            QobPriority::LinuxBatch
        } else {
            QobPriority::Normal
        }
    }

    /// The startup options.
    pub fn options(self) -> &'static [&'static str] {
        match self {
            Self::Normal => &[],
            Self::MacosUtility => &["--macos_qos_class=utility"],
            Self::LinuxBatch => &["--batch_cpu_scheduling", "--io_nice_level=7"],
        }
    }
}

impl QobStartup {
    /// `qob` at `output_base` with the default idle time and the host's background priority.
    pub fn new(output_base: impl Into<String>, heap_mib: u64) -> QobStartup {
        QobStartup {
            output_base: output_base.into(),
            heap_mib,
            max_idle_secs: QOB_MAX_IDLE_SECS,
            priority: QobPriority::for_host(),
        }
    }

    /// `--output_base=<qob> --max_idle_secs=<n> --host_jvm_args=-Xmx<m>m` + [`QobPriority::options`].
    pub fn options(&self) -> Vec<String> {
        let mut v = vec![
            format!("--output_base={}", self.output_base),
            format!("--max_idle_secs={}", self.max_idle_secs),
            format!("--host_jvm_args=-Xmx{}m", self.heap_mib.max(256)),
        ];
        v.extend(self.priority.options().iter().map(|o| o.to_string()));
        v
    }
}

/// How [`for_lane`] composes a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneOptions {
    /// The lane.
    pub lane: Lane,
    /// Startup options of the `qob` server (required for [`Lane::Qob`]).
    pub qob: Option<QobStartup>,
    /// Add `--noblock_for_lock` (P1/P2 on main; P0 jobs that must fail fast, e.g. MCP `bazel.query` on main).
    pub noblock: bool,
}

/// Why a command cannot run on a lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneError {
    /// The invocation has no command word.
    NoCommand,
    /// `qob` was asked to run something other than [`QOB_COMMANDS`] (e.g. `build`).
    QobCommand(String),
    /// A [`QOB_COMMAND_OPTIONS`] option on the main output base.
    QobOptionOnMain(String),
    /// [`Lane::Qob`] without [`LaneOptions::qob`] (or a `qob` command without its `--output_base`).
    NoQobStartup,
    /// A lane-owned startup option (`--output_base`, `--max_idle_secs`, `--[no]block_for_lock`) among the command's
    /// arguments, or a conflicting one among the builder's startup options.
    LaneStartupOption(String),
}

impl fmt::Display for LaneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCommand => write!(f, "no Bazel command"),
            Self::QobCommand(c) => {
                write!(f, "the query output base runs only {}, never `{c}` (§5.3.6)", QOB_COMMANDS.join(", "))
            }
            Self::QobOptionOnMain(o) => write!(f, "{o} must never be sent to the main output base (§5.3.6)"),
            Self::NoQobStartup => write!(f, "qob commands need the qob startup options"),
            Self::LaneStartupOption(o) => write!(f, "{o} is composed by the lane, not by the command"),
        }
    }
}

impl std::error::Error for LaneError {}

/// `--name[=value]` → `name` without a `no` prefix of the lane-owned booleans.
fn flag_name(arg: &str) -> Option<&str> {
    let body = arg.strip_prefix("--")?;
    Some(body.split_once('=').map_or(body, |(n, _)| n))
}

fn is_lane_startup(arg: &str) -> bool {
    flag_name(arg).is_some_and(|n| LANE_STARTUP.contains(&n))
}

/// Composes `inv` for a lane (see the module documentation). Builder startup options other than the lane-owned ones
/// are kept after the lane's; `--noblock_for_lock` from a builder is dropped (the lane decides).
pub fn for_lane(inv: Invocation, opts: &LaneOptions) -> Result<Invocation, LaneError> {
    let Invocation { startup, mut args, pattern_file } = inv;
    let cmd = args.first().cloned().ok_or(LaneError::NoCommand)?;
    if let Some(a) = args.iter().skip(1).find(|a| is_lane_startup(a)) {
        return Err(LaneError::LaneStartupOption(a.clone()));
    }
    let mut out = Vec::new();
    match opts.lane {
        Lane::Main => {}
        Lane::Qob => out.extend(opts.qob.as_ref().ok_or(LaneError::NoQobStartup)?.options()),
    }
    for s in startup {
        match flag_name(&s) {
            Some("noblock_for_lock" | "block_for_lock") => {}
            Some(_) if is_lane_startup(&s) => return Err(LaneError::LaneStartupOption(s)),
            _ => out.push(s),
        }
    }
    if opts.noblock {
        out.push(NOBLOCK_FOR_LOCK.to_string());
    }
    if opts.lane == Lane::Qob && cmd == "query" {
        // Options go before a `--` residue separator, if any.
        let at = args.iter().position(|a| a == "--").unwrap_or(args.len());
        let missing: Vec<String> =
            QOB_COMMAND_OPTIONS.iter().filter(|o| !args.iter().any(|a| a == *o)).map(|o| o.to_string()).collect();
        args.splice(at..at, missing);
    }
    let inv = Invocation { startup: out, args, pattern_file };
    check(opts.lane, &inv)?;
    Ok(inv)
}

/// The assertions of §5.3.6 on a composed invocation: on main no [`QOB_COMMAND_OPTIONS`] anywhere; on `qob` only
/// [`QOB_COMMANDS`] and an `--output_base` among the startup options.
pub fn check(lane: Lane, inv: &Invocation) -> Result<(), LaneError> {
    let cmd = inv.args.first().ok_or(LaneError::NoCommand)?;
    match lane {
        Lane::Main => {
            if let Some(o) = inv.args.iter().chain(&inv.startup).find(|a| QOB_COMMAND_OPTIONS.contains(&a.as_str())) {
                return Err(LaneError::QobOptionOnMain(o.clone()));
            }
        }
        Lane::Qob => {
            if !QOB_COMMANDS.contains(&cmd.as_str()) {
                return Err(LaneError::QobCommand(cmd.clone()));
            }
            if !inv.startup.iter().any(|s| s.starts_with("--output_base=")) {
                return Err(LaneError::NoQobStartup);
            }
        }
    }
    Ok(())
}

/// `info used-heap-size-after-gc max-heap-size server_pid` (the heap probe of §5.3.5, ≈ 0.3 s); parse with
/// [`parse_heap`].
pub fn heap_probe() -> Invocation {
    Invocation {
        args: ["info", "used-heap-size-after-gc", "max-heap-size", "server_pid"].map(String::from).to_vec(),
        ..Default::default()
    }
}

/// `shutdown` (a lane restart: `qob` above 70 % heap or after an OOM, main only as the policy of §5.3.5 allows).
pub fn shutdown() -> Invocation {
    Invocation { args: vec!["shutdown".to_string()], ..Default::default() }
}

/// A parsed heap probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeapProbe {
    /// `used-heap-size-after-gc` in MB.
    pub used_mb: Option<u64>,
    /// `max-heap-size` in MB.
    pub max_mb: Option<u64>,
    /// `server_pid`.
    pub server_pid: Option<u32>,
}

impl HeapProbe {
    /// Used / max (`None` when either is unknown or max is 0).
    pub fn ratio(&self) -> Option<f64> {
        match (self.used_mb, self.max_mb) {
            (Some(u), Some(m)) if m > 0 => Some(u as f64 / m as f64),
            _ => None,
        }
    }
}

/// `1234MB` / `1GB` / `512KB` / `1048576B` / `1234` (MB) → MB (rounded down).
fn size_mb(v: &str) -> Option<u64> {
    let v = v.trim();
    let digits = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
    let (n, unit) = v.split_at(digits);
    let n: u64 = n.parse().ok()?;
    Some(match unit.trim().to_ascii_uppercase().as_str() {
        "" | "MB" | "M" | "MIB" => n,
        "GB" | "G" | "GIB" => n.saturating_mul(1024),
        "KB" | "K" | "KIB" => n / 1024,
        "B" => n / (1024 * 1024),
        _ => return None,
    })
}

/// Parses the stdout of [`heap_probe`] (`key: value` lines; Bazel prints sizes as `<n>MB`).
pub fn parse_heap(stdout: &str) -> HeapProbe {
    let mut p = HeapProbe::default();
    for line in stdout.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        match k.trim() {
            "used-heap-size-after-gc" => p.used_mb = size_mb(v),
            "max-heap-size" => p.max_mb = size_mb(v),
            "server_pid" => p.server_pid = v.trim().parse().ok(),
            _ => {}
        }
    }
    p
}

/// The pid of the client that holds the server lock, from Bazel's `Another command (pid=N) is running. …` line
/// (both the waiting and the `--noblock_for_lock` form, texts of 7.5–9.3).
pub fn lock_holder(line: &str) -> Option<u32> {
    let rest = line.split_once("Another command (pid=")?.1;
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    rest.get(..end)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{QueryOutput, builders};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn qob() -> Option<QobStartup> {
        Some(QobStartup { priority: QobPriority::Normal, ..QobStartup::new("/st/qob", 4096) })
    }

    fn opts(lane: Lane, noblock: bool) -> LaneOptions {
        LaneOptions { lane, qob: qob(), noblock }
    }

    fn t1_query() -> Invocation {
        builders::query("/st/shards/q-1.txt", QueryOutput::StreamedJsonProto, true, false, &s(&["--consistent_labels"]))
    }

    #[test]
    fn main_lane_adds_only_noblock() {
        let inv = for_lane(t1_query(), &opts(Lane::Main, true)).unwrap();
        assert_eq!(inv.startup, s(&["--noblock_for_lock"]));
        assert_eq!(
            inv.args,
            s(&[
                "query",
                "--query_file=/st/shards/q-1.txt",
                "--output=streamed_jsonproto",
                "--keep_going",
                "--consistent_labels"
            ])
        );
        // P0: the builder's own --noblock_for_lock is dropped, the lane decides.
        let b = builders::query("/q", QueryOutput::Label, false, true, &[]);
        assert!(for_lane(b, &opts(Lane::Main, false)).unwrap().startup.is_empty());
    }

    #[test]
    fn qob_lane_adds_startup_and_query_options() {
        let inv = for_lane(t1_query(), &opts(Lane::Qob, false)).unwrap();
        assert_eq!(inv.startup, s(&["--output_base=/st/qob", "--max_idle_secs=600", "--host_jvm_args=-Xmx4096m"]));
        assert_eq!(&inv.args[inv.args.len() - 2..], &s(QOB_COMMAND_OPTIONS)[..]);
        // Idempotent: options already present are not repeated; before a `--` separator.
        let again = for_lane(inv.clone(), &opts(Lane::Qob, false)).unwrap_err();
        assert!(matches!(again, LaneError::LaneStartupOption(_)), "lane startup options are composed once");
        let mut with_sep = t1_query();
        with_sep.args.extend(s(&["--notrack_incremental_state", "--", "//a:b"]));
        let inv = for_lane(with_sep, &opts(Lane::Qob, true)).unwrap();
        assert_eq!(inv.startup.last().unwrap(), "--noblock_for_lock");
        let tail: Vec<&str> = inv.args.iter().rev().take(4).map(String::as_str).collect();
        assert_eq!(tail, ["//a:b", "--", "--nokeep_state_after_build", "--notrack_incremental_state"]);
        assert_eq!(inv.args.iter().filter(|a| *a == "--notrack_incremental_state").count(), 1);
        // info and shutdown: lane startup, no query options.
        let info = for_lane(heap_probe(), &opts(Lane::Qob, false)).unwrap();
        assert_eq!(info.args, s(&["info", "used-heap-size-after-gc", "max-heap-size", "server_pid"]));
        assert!(for_lane(shutdown(), &opts(Lane::Qob, false)).is_ok());
    }

    /// §5.3.6 / WP22b acceptance: the qob-only options are never combined with the main output base.
    #[test]
    fn qob_options_never_on_main() {
        for o in QOB_COMMAND_OPTIONS {
            let mut inv = t1_query();
            inv.args.push(o.to_string());
            assert_eq!(for_lane(inv.clone(), &opts(Lane::Main, true)), Err(LaneError::QobOptionOnMain(o.to_string())));
            assert_eq!(check(Lane::Main, &inv), Err(LaneError::QobOptionOnMain(o.to_string())));
            let mut st = t1_query();
            st.startup.push(o.to_string());
            assert!(check(Lane::Main, &st).is_err());
        }
        // A composed qob invocation must not run on main.
        let q = for_lane(t1_query(), &opts(Lane::Qob, false)).unwrap();
        assert!(check(Lane::Main, &q).is_err());
    }

    /// §5.3.6 / WP22b acceptance: qob is never asked to build (nor test/run/coverage/cquery/aquery/mod/clean).
    #[test]
    fn qob_never_builds() {
        for cmd in ["build", "test", "run", "coverage", "cquery", "aquery", "mod", "clean", "fetch"] {
            let inv = Invocation { args: s(&[cmd, "//x"]), ..Default::default() };
            assert_eq!(for_lane(inv.clone(), &opts(Lane::Qob, false)), Err(LaneError::QobCommand(cmd.into())));
            let mut composed = inv.clone();
            composed.startup = qob().unwrap().options();
            assert_eq!(check(Lane::Qob, &composed), Err(LaneError::QobCommand(cmd.into())));
            assert!(for_lane(inv, &opts(Lane::Main, false)).is_ok(), "{cmd} is fine on main");
        }
        let c = crate::Common::default();
        let t2 = crate::Targets::PatternFile("/st/shards/t2-1.txt".into());
        let sync = builders::sync_build(
            &c,
            &crate::EffectiveOptions::default(),
            &gd_core::BazelVersion::new(8, 2, 0),
            "//.bazelbsp/config:aspect.bzl%intellij_aspect",
            &["intellij-info"],
            false,
            t2.clone(),
            "/st/bep/t2-1.json",
        )
        .unwrap();
        assert!(matches!(for_lane(sync.clone(), &opts(Lane::Qob, false)), Err(LaneError::QobCommand(_))));
        assert!(for_lane(sync, &opts(Lane::Main, true)).is_ok());
        let user = builders::build(&c, t2, "/st/bep/b.json", false).unwrap();
        assert!(matches!(for_lane(user, &opts(Lane::Qob, false)), Err(LaneError::QobCommand(_))));
        // A qob command without its output base.
        let bare = Invocation { args: s(&["query", "//x"]), ..Default::default() };
        assert_eq!(check(Lane::Qob, &bare), Err(LaneError::NoQobStartup));
        assert_eq!(
            for_lane(bare, &LaneOptions { lane: Lane::Qob, qob: None, noblock: false }),
            Err(LaneError::NoQobStartup)
        );
    }

    #[test]
    fn lane_startup_options_are_rejected_in_args() {
        for a in ["--output_base=/x", "--noblock_for_lock", "--max_idle_secs=1"] {
            let inv = Invocation { args: s(&["info", a]), ..Default::default() };
            assert_eq!(for_lane(inv, &opts(Lane::Main, false)), Err(LaneError::LaneStartupOption(a.into())));
        }
        let inv = Invocation { startup: s(&["--output_base=/elsewhere"]), args: s(&["info"]), ..Default::default() };
        assert!(matches!(for_lane(inv, &opts(Lane::Main, false)), Err(LaneError::LaneStartupOption(_))));
        // Other builder startup options survive, after the lane's.
        let inv = Invocation { startup: s(&["--host_jvm_debug"]), args: s(&["info"]), ..Default::default() };
        assert_eq!(
            for_lane(inv, &opts(Lane::Main, true)).unwrap().startup,
            s(&["--host_jvm_debug", "--noblock_for_lock"])
        );
        assert_eq!(for_lane(Invocation::default(), &opts(Lane::Main, false)), Err(LaneError::NoCommand));
    }

    #[test]
    fn qob_priority() {
        let mut q = QobStartup::new("/q", 1024);
        assert_eq!(q.priority, QobPriority::for_host());
        q.priority = QobPriority::MacosUtility;
        assert_eq!(q.options().last().unwrap(), "--macos_qos_class=utility");
        q.priority = QobPriority::LinuxBatch;
        assert_eq!(&q.options()[3..], &s(&["--batch_cpu_scheduling", "--io_nice_level=7"])[..]);
        // Never on main: the lane adds only --noblock_for_lock there.
        let inv = for_lane(heap_probe(), &LaneOptions { lane: Lane::Main, qob: Some(q), noblock: true }).unwrap();
        assert_eq!(inv.startup, s(&["--noblock_for_lock"]));
        assert_eq!(QobStartup { heap_mib: 1, ..QobStartup::new("/q", 1) }.options()[2], "--host_jvm_args=-Xmx256m");
    }

    #[test]
    fn heap_probe_parsing() {
        let p = parse_heap("used-heap-size-after-gc: 250MB\nmax-heap-size: 1024MB\nserver_pid: 4242\n");
        assert_eq!(p, HeapProbe { used_mb: Some(250), max_mb: Some(1024), server_pid: Some(4242) });
        assert!((p.ratio().unwrap() - 250.0 / 1024.0).abs() < 1e-9);
        let g = parse_heap("used-heap-size-after-gc: 2GB\nmax-heap-size: 8GB\n");
        assert_eq!((g.used_mb, g.max_mb, g.server_pid), (Some(2048), Some(8192), None));
        let odd = parse_heap("max-heap-size: lots\nused-heap-size-after-gc: 3072KB\nother: 1\n\n");
        assert_eq!((odd.used_mb, odd.max_mb), (Some(3), None));
        assert_eq!(odd.ratio(), None);
        assert_eq!(parse_heap("").ratio(), None);
        assert_eq!(HeapProbe { used_mb: Some(1), max_mb: Some(0), server_pid: None }.ratio(), None);
    }

    #[test]
    fn lock_holder_lines() {
        // Texts measured with 8.2.0 (fake-bazel reproduces them).
        assert_eq!(lock_holder("Another command (pid=4711) is running. Exiting immediately."), Some(4711));
        assert_eq!(
            lock_holder(
                "Another command (pid=12) is running. Waiting for it to complete on the server (server_pid=99)..."
            ),
            Some(12)
        );
        assert_eq!(lock_holder("Another command is running"), None);
        assert_eq!(lock_holder("Another command (pid=) is running"), None);
        assert_eq!(lock_holder("INFO: build"), None);
    }
}
