//! WP23 Ref harness (docs/DESIGN-v3-daemon.md §1.4, §12.1 WP23, kind Ref): real Bazel on a generated
//! R1M-realistic workspace. Ignored by default; run on the reference machine:
//!
//! ```text
//! GD_PERF_WS=<gen>/workspace GD_PERF_STATE=<dir> [GD_PERF_BAZEL=/opt/homebrew/bin/bazel] [GD_PERF_LANE=qob|main]
//! [GD_PERF_FORMAT=proto|json] [GD_PERF_STEPS=t0,t1,warm,cmp,tax,incr,bzl,huge,lock,reconcile] [GD_PERF_OUT=<file>]
//! cargo test --profile daemon -p gd-daemon --test index perf_r1m_real_bazel -- --ignored --nocapture
//! ```
//! Every measurement is printed as one `PERF {json}` line (and appended to `GD_PERF_OUT`). The workspace's
//! `.bazelrc` should carry `startup --output_user_root=<private dir>` so the benchmark never touches the user's
//! Bazel servers.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::print_stdout)]

use crate::support::{RecSink, wait_until};
use gd_bazel_cli::index_query::{self, IndexFormat};
use gd_bazel_cli::{BazelStatus, Invocation};
use gd_daemon::index::records::RecordReader;
use gd_daemon::index::t0_walk::{self, T0State};
use gd_daemon::index::{IndexConfig, Indexer, Reindex};
use gd_daemon::lanes::{
    After, AttemptCx, AttemptEnd, JobBody, JobSpec, LaneChoice, Lanes, LanesConfig, Prio, RealClock,
};
use gd_daemon::query::handlers::QueryContext;
use gd_daemon::server::DaemonState;
use gd_index::{EdgeMask, TargetFlags};
use gd_proto::{ChangeKind, Event, FileChange, JobKind, Phase};
use gd_store::{CancelToken, Direction};
use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn emit(id: &str, value: f64, unit: &str, note: &str) {
    let line = serde_json::json!({"id": id, "value": value, "unit": unit, "note": note}).to_string();
    println!("PERF {line}");
    if let Ok(p) = std::env::var("GD_PERF_OUT") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn steps() -> BTreeSet<String> {
    std::env::var("GD_PERF_STEPS")
        .unwrap_or_else(|_| "t0,t1,warm,cmp,tax,incr,bzl,huge,lock".into())
        .split(',')
        .map(|s| s.trim().to_string())
        .collect()
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
}

/// A job that runs one fixed command (`info release` to start the `qob` server before timing, U-41).
struct Fixed(Vec<String>, Arc<AtomicBool>);

impl JobBody for Fixed {
    fn command(&mut self, _cx: &AttemptCx<'_>) -> Result<Invocation, String> {
        Ok(Invocation { startup: vec![], args: self.0.clone(), pattern_file: None })
    }
    fn finished(&mut self, end: &AttemptEnd) -> After {
        if end.disposition == gd_daemon::lanes::Disposition::Final || end.cancelled {
            self.1.store(true, Ordering::SeqCst);
        }
        After::Done
    }
}

fn run_fixed(lanes: &Lanes, lane: LaneChoice, args: &[&str]) {
    let done = Arc::new(AtomicBool::new(false));
    let mut spec = JobSpec::new(JobKind::Index, "perf", Prio::P1);
    spec.lane = lane;
    lanes.submit(spec, Box::new(Fixed(args.iter().map(|s| s.to_string()).collect(), done.clone())));
    assert!(wait_until(|| done.load(Ordering::SeqCst), Duration::from_secs(600)));
}

/// Median wall time of a one-package query on the user's main server (R-3 probe), after 3 warm-ups.
fn probe(bazel: &Path, ws: &Path, pkg: &str, runs: usize) -> f64 {
    let run = || {
        let t = Instant::now();
        let st = Command::new(bazel)
            .args(["query", &format!("//{pkg}:all"), "--output=label"])
            .current_dir(ws)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(st.code().is_some_and(|c| c == 0 || c == 3), "probe failed: {st:?}");
        t.elapsed().as_secs_f64()
    };
    for _ in 0..3 {
        run();
    }
    let mut v: Vec<f64> = (0..runs).map(|_| run()).collect();
    median(&mut v)
}

/// The physical footprint of this process: `proc_pid_rusage` `ri_phys_footprint` on macOS (the daemon's own
/// reader, `gd_daemon::sys::footprint_bytes`), the RSS elsewhere. Not the `footprint` tool: it hung system-wide on the
/// reference machine and blocked the sampler (gate G4-4).
fn footprint() -> u64 {
    gd_daemon::sys::footprint_bytes()
}

/// What [`footprint`] measures here, for the notes.
const FOOTPRINT_WHAT: &str =
    if cfg!(target_os = "macos") { "physical footprint (proc_pid_rusage)" } else { "RSS (no footprint on this OS)" };

struct Timed {
    sink: Arc<RecSink>,
}

impl Timed {
    /// Time of the first `IndexChanged` after `since` naming `pkg` (or `All`).
    fn changed_at(&self, since: Instant, pkg: &str) -> Option<Instant> {
        self.sink.timed().into_iter().find_map(|(t, ev)| match ev {
            Event::IndexChanged { scope: gd_proto::ChangeScope::Packages { packages }, .. }
                if t >= since && packages.iter().any(|p| p == pkg) =>
            {
                Some(t)
            }
            Event::IndexChanged { scope: gd_proto::ChangeScope::All, .. } if t >= since => Some(t),
            _ => None,
        })
    }

    /// Packages announced after `since`.
    fn changed_since(&self, since: Instant) -> (HashSet<String>, Option<Instant>) {
        let mut set = HashSet::new();
        let mut last = None;
        for (t, ev) in self.sink.timed() {
            if t < since {
                continue;
            }
            match ev {
                Event::IndexChanged { scope: gd_proto::ChangeScope::Packages { packages }, .. } => {
                    set.extend(packages);
                    last = Some(t);
                }
                Event::IndexChanged { .. } => {
                    // `All` (a full re-index): every package counts as announced.
                    set.insert("*".into());
                    last = Some(t);
                }
                _ => {}
            }
        }
        (set, last)
    }
}

fn build_of(ws: &Path, pkg: &str) -> PathBuf {
    ["BUILD.bazel", "BUILD"].iter().map(|f| ws.join(pkg).join(f)).find(|p| p.is_file()).unwrap()
}

fn rel(ws: &Path, p: &Path) -> String {
    p.strip_prefix(ws).unwrap().to_string_lossy().to_string()
}

/// The journal of the harness's workspace edits (`<GD_PERF_STATE>/wp23-edits.json`: every edited file's content
/// before its first edit), while a [`WsEdits`] guard is alive.
static JOURNAL: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Makes the harness idempotent (release gate round 1, F-11): the probe genrules and comments it appends to the
/// workspace are journaled before they are written and undone when the run ends (also on a panic) and, after a
/// killed run, at the start of the next one. Without this a second run defined `wp23_probe_*` twice (5 broken
/// packages, a later T2 Partial).
struct WsEdits;

impl WsEdits {
    /// Undoes the edits of an interrupted earlier run, then journals this run's edits in `state`.
    fn start(state: &Path) -> WsEdits {
        let j = state.join("wp23-edits.json");
        undo_edits(&j);
        *JOURNAL.lock().unwrap_or_else(|e| e.into_inner()) = Some(j);
        WsEdits
    }
}

impl Drop for WsEdits {
    fn drop(&mut self) {
        if let Some(j) = JOURNAL.lock().unwrap_or_else(|e| e.into_inner()).take() {
            undo_edits(&j);
        }
    }
}

/// Writes back every journaled file and removes the journal.
fn undo_edits(journal: &Path) {
    let Ok(text) = std::fs::read_to_string(journal) else { return };
    let entries: Vec<(String, String)> = serde_json::from_str(&text).unwrap_or_default();
    for (path, content) in entries {
        std::fs::write(&path, content).unwrap();
    }
    std::fs::remove_file(journal).unwrap();
}

/// Appends `text` to a workspace file. The first edit of a file journals its content (minus copies of `text` that a
/// harness version without the journal left behind).
fn append(path: &Path, text: &str) {
    let t = std::fs::read_to_string(path).unwrap().replace(text, "");
    if let Some(j) = JOURNAL.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let mut entries: Vec<(String, String)> =
            std::fs::read_to_string(j).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let key = path.to_string_lossy().to_string();
        if !entries.iter().any(|(p, _)| *p == key) {
            entries.push((key, t.clone()));
            std::fs::write(j, serde_json::to_string(&entries).unwrap()).unwrap();
        }
    }
    std::fs::write(path, format!("{t}{text}")).unwrap();
}

#[test]
fn harness_edits_are_undone() {
    let dir = std::env::temp_dir().join(format!("gd-wp23-edits-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("pkg")).unwrap();
    let build = dir.join("pkg/BUILD.bazel");
    let orig = "java_library(name = \"a\")\n";
    let probe = "\ngenrule(name = \"wp23_probe_0\", outs = [\"wp23_probe_0.txt\"], cmd = \"touch $@\")\n";
    // A workspace left behind by a harness version without the journal: the probe is already there once.
    std::fs::write(&build, format!("{orig}{probe}")).unwrap();
    {
        let _g = WsEdits::start(&dir);
        append(&build, probe);
        assert_eq!(std::fs::read_to_string(&build).unwrap(), format!("{orig}{probe}"), "never defined twice");
        append(&build, "\n# wp23 reconcile edit\n");
    }
    assert_eq!(std::fs::read_to_string(&build).unwrap(), orig, "undone when the run ends");
    assert!(!dir.join("wp23-edits.json").exists());
    // A killed run (no Drop): the next run undoes its edits first.
    let g = WsEdits::start(&dir);
    append(&build, probe);
    std::mem::forget(g);
    *JOURNAL.lock().unwrap() = None;
    assert!(std::fs::read_to_string(&build).unwrap().contains("wp23_probe_0"));
    drop(WsEdits::start(&dir));
    assert_eq!(std::fs::read_to_string(&build).unwrap(), orig);
    let _ = std::fs::remove_dir_all(dir);
}

fn dir_names(dir: &Path, prefix: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|r| {
            r.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with(prefix)).collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
#[ignore = "Ref benchmark: needs GD_PERF_WS (generated R1M workspace) and real Bazel"]
fn perf_r1m_real_bazel() {
    let Ok(ws) = std::env::var("GD_PERF_WS") else {
        println!("GD_PERF_WS not set; skipping");
        return;
    };
    let ws = std::fs::canonicalize(ws).unwrap();
    let state = PathBuf::from(std::env::var("GD_PERF_STATE").unwrap());
    std::fs::create_dir_all(&state).unwrap();
    // Before the T0 walk: an interrupted earlier run's probe targets are gone before anything reads the workspace.
    let _edits = WsEdits::start(&state);
    let bazel = PathBuf::from(std::env::var("GD_PERF_BAZEL").unwrap_or_else(|_| "/opt/homebrew/bin/bazel".into()));
    let qob = std::env::var("GD_PERF_LANE").map_or(true, |l| l != "main");
    let format =
        if std::env::var("GD_PERF_FORMAT").is_ok_and(|f| f == "json") { IndexFormat::Json } else { IndexFormat::Proto };
    let steps = steps();
    let lane_note = format!("lane={}; format={format:?}", if qob { "qob" } else { "main" });

    // ---------------------------------------------------------------------------------------- T0 walk
    if steps.contains("t0") {
        let mut v = Vec::new();
        let mut last = None;
        for _ in 0..3 {
            let w = t0_walk::walk(&t0_walk::WalkConfig {
                workspace: ws.clone(),
                skip_abs: vec![state.clone()],
                threads: 0,
                background: false,
                hints: true,
            });
            v.push(w.walk_ms as f64 / 1000.0);
            last = Some(w);
        }
        let w = last.unwrap();
        // The daemon's walk is always a first one (page cache as Bazel and the previous run left it): reported too,
        // so the daemon's figure is compared with the right one (release gate F-9).
        emit("t0_walk_first", v[0], "s", "the first of the 3 walks (the one a daemon start does)");
        emit(
            "t0_walk",
            median(&mut v),
            "s",
            &format!(
                "median of 3; {} packages, {} .bzl, {} dirs, {} entries, {} errors",
                w.packages.len(),
                w.bzls.len(),
                w.dirs,
                w.entries,
                w.errors.len()
            ),
        );
    }

    // ---------------------------------------------------------------------------------------- lanes + indexer
    let mut lc = LanesConfig::new(&ws, &state, &bazel);
    lc.query_server = if qob { gd_daemon::config::QueryServer::Separate } else { gd_daemon::config::QueryServer::Main };
    let lanes = Arc::new(
        Lanes::start_with_clock(lc, Arc::new(gd_daemon::lanes::NullSink), Arc::new(RealClock::new())).unwrap(),
    );
    let probe_pkg = {
        let w = T0State::load(&state.join("t0/state.json"));
        w.and_then(|t| t.packages.iter().find(|(_, x)| x.targets > 5 && x.targets < 50).map(|(p, _)| p.clone()))
    };
    let probe_pkg = probe_pkg.unwrap_or_else(|| {
        let w = t0_walk::walk(&t0_walk::WalkConfig {
            workspace: ws.clone(),
            skip_abs: vec![state.clone()],
            threads: 0,
            background: false,
            hints: true,
        });
        w.packages.iter().find(|p| p.hints.len() > 5 && p.hints.len() < 50).map(|p| p.pkg.clone()).unwrap()
    });
    let before = if steps.contains("tax") {
        // Idle-graph baseline of the main server (shut down first so the graph is empty).
        let _ = Command::new(&bazel).arg("shutdown").current_dir(&ws).status();
        let b = probe(&bazel, &ws, &probe_pkg, 5);
        emit("bazel_probe_before_ms", b * 1000.0, "ms", "one-package query, main, idle graph");
        Some(b)
    } else {
        None
    };
    if qob {
        // "first qob start excluded" (U-41).
        let t = Instant::now();
        run_fixed(&lanes, LaneChoice::Index, &["info", "release"]);
        emit("qob_first_start", t.elapsed().as_secs_f64(), "s", "qob server start (excluded from T1 cold)");
    }
    let mut cfg = IndexConfig::new(&ws, &state);
    cfg.format = format;
    cfg.reconcile_every = Duration::ZERO;
    cfg.seed = false;
    let dstate = Arc::new(DaemonState::new(Default::default(), ws.clone(), state.clone(), None, true));
    let query = Arc::new(QueryContext::new(dstate.clone()));
    let sink = Arc::new(RecSink::default());
    let rss_peak = Arc::new(AtomicU64::new(0));
    let fp_peak = Arc::new(AtomicU64::new(0));
    let stop_rss = Arc::new(AtomicBool::new(false));
    let sampler = {
        let (p, f, s) = (rss_peak.clone(), fp_peak.clone(), stop_rss.clone());
        std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                p.fetch_max(gd_daemon::sys::rss_bytes(), Ordering::SeqCst);
                f.fetch_max(footprint(), Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    };
    let started = Instant::now();
    let ix = Indexer::start(cfg, lanes.clone(), query.clone(), Some(dstate), sink.clone()).unwrap();
    ix.set_gate(|| true);
    let timed = Timed { sink: sink.clone() };
    let complete = |ix: &Indexer, min_commits: u64| {
        wait_until(
            || {
                ix.shared().status().t1_complete
                    && !ix.busy()
                    && ix.shared().commits.load(Ordering::SeqCst) >= min_commits
            },
            Duration::from_secs(3600),
        )
    };

    if steps.contains("t1") {
        assert!(complete(&ix, 1), "T1 did not complete");
        let total = started.elapsed().as_secs_f64();
        let t1_start = sink
            .timed()
            .into_iter()
            .find(|(_, e)| matches!(e, Event::Status { phase: Phase::Indexing { .. }, .. }))
            .map(|(t, _)| t);
        let walk_ms = T0State::load(&state.join("t0/state.json")).map_or(0, |t| t.walk_ms);
        if let Some(t) = t1_start {
            emit(
                "t1_full_cold",
                t.elapsed().as_secs_f64(),
                "s",
                &format!(
                    "{lane_note}; package list + shards + commit (daemon), from the first Indexing status; T0 walk {walk_ms} ms \
                 before it; total since start {total:.1} s"
                ),
            );
        }
        emit(
            "t1_rss_peak_cold",
            rss_peak.load(Ordering::SeqCst) as f64 / (1 << 20) as f64,
            "MiB",
            &format!(
                "test process RSS (daemon side, Bazel excluded), incl. the T0 walk and the T0 base; {FOOTPRINT_WHAT} peak {:.0} MiB",
                fp_peak.load(Ordering::SeqCst) as f64 / (1 << 20) as f64
            ),
        );
        let s = query.snapshot().unwrap().stats();
        emit("t1_targets", s.targets as f64, "targets", &format!("{s:?}"));
    } else {
        assert!(complete(&ix, 0));
    }
    let t0 = T0State::load(&state.join("t0/state.json")).unwrap();
    if steps.contains("steady") {
        // Index open after a restart (no T1), T0 walk done, block cache warmed by a query mix (§1.4 "RSS steady").
        let opened = started.elapsed().as_secs_f64();
        let snap = query.snapshot().unwrap();
        let tok = CancelToken::new();
        let words = ["a", "ma", "cat", "imp", "serv", "core/", "api:", "handler", "buffer_", "scheduler", "test", "v2"];
        for _ in 0..20 {
            for w in words {
                let _ = snap.search(w, &Default::default(), 50, None, &tok);
            }
        }
        for (p, _) in t0.packages.iter().step_by(500) {
            let _ = snap.owners(&format!("{p}/x.go"), &tok);
            let _ = snap.dir_state(p);
        }
        std::thread::sleep(Duration::from_secs(3));
        emit(
            "rss_steady",
            gd_daemon::sys::rss_bytes() as f64 / (1 << 20) as f64,
            "MiB",
            &format!(
                "index open after a restart (T0 walk + reconciliation done in {opened:.1} s), block cache warmed; {FOOTPRINT_WHAT} {:.0} MiB",
                footprint() as f64 / (1 << 20) as f64
            ),
        );
        emit(
            "footprint_steady",
            footprint() as f64 / (1 << 20) as f64,
            "MiB",
            &format!("{FOOTPRINT_WHAT}, same moment"),
        );
    }
    if steps.contains("warm") {
        rss_peak.store(0, Ordering::SeqCst);
        fp_peak.store(0, Ordering::SeqCst);
        let fp_before = footprint();
        let commits = ix.shared().commits.load(Ordering::SeqCst);
        let t = Instant::now();
        ix.reindex(Reindex::All, Duration::from_secs(10)).unwrap();
        assert!(wait_until(|| ix.busy(), Duration::from_secs(60)));
        assert!(complete(&ix, commits + 1));
        emit(
            &format!("t1_full_warm_{}", if format == IndexFormat::Proto { "proto" } else { "json" }),
            t.elapsed().as_secs_f64(),
            "s",
            &format!("{lane_note}; re-index All with the previous generation served"),
        );
        emit(
            "t1_rss_peak_warm",
            rss_peak.load(Ordering::SeqCst) as f64 / (1 << 20) as f64,
            "MiB",
            &format!(
                "test process RSS with the old snapshot served; {FOOTPRINT_WHAT} peak {:.0} MiB (before: {:.0} MiB)",
                fp_peak.load(Ordering::SeqCst) as f64 / (1 << 20) as f64,
                fp_before as f64 / (1 << 20) as f64
            ),
        );
        emit(
            "t1_footprint_peak_warm",
            fp_peak.load(Ordering::SeqCst) as f64 / (1 << 20) as f64,
            "MiB",
            &format!("{FOOTPRINT_WHAT}: what the OS charges"),
        );
    }
    let disk = gd_daemon::index::dir_bytes(&state.join("index"), 3);
    emit("index_disk", disk as f64 / 1e6, "MB", "index/ after the full T1");

    if let Some(b) = before {
        let after = probe(&bazel, &ws, &probe_pkg, 5);
        emit(
            if qob { "main_tax_qob" } else { "main_tax" },
            (after - b) * 1000.0,
            "ms",
            &format!(
                "R-3: main one-package query after the daemon's full T1 minus before ({:.0} → {:.0} ms); {lane_note}",
                b * 1000.0,
                after * 1000.0
            ),
        );
    }

    // ---------------------------------------------------------------------------------------- equality
    if steps.contains("cmp") {
        let t = Instant::now();
        let snap = query.snapshot().unwrap();
        let qf = state.join("unsharded.txt");
        std::fs::write(&qf, "kind(rule, //...)\n").unwrap();
        let inv = index_query::index_query(&qf.to_string_lossy(), None, format);
        let mut child = Command::new(&bazel)
            .args(inv.argv())
            .current_dir(&ws)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut out = child.stdout.take().unwrap();
        let mut r = RecordReader::streaming(format, &ws.to_string_lossy());
        let mut buf = vec![0u8; 1 << 20];
        let (mut n, mut bad, mut missing, mut skipped) = (0u64, 0u64, 0u64, 0u64);
        let tok = CancelToken::new();
        let mut check = |pkgs: Vec<gd_daemon::index::records::PkgTargets>| {
            for p in pkgs {
                if !compared_with_the_index(&p) {
                    // `.bazelbsp/config` (written by a T2 sync) and the like: excluded by design (§5.4.2).
                    skipped += p.targets.len() as u64;
                    continue;
                }
                for tr in p.targets {
                    n += 1;
                    let label = gd_index::display_label(&format!("//{}:{}", p.pkg, tr.name));
                    let Some(id) = snap.target_id(&label) else {
                        missing += 1;
                        continue;
                    };
                    let s = snap.summary(id).unwrap();
                    let mut a = s.srcs.clone();
                    a.sort();
                    let mut b = tr.srcs.clone();
                    b.sort();
                    let mut da: Vec<String> = snap
                        .edges(id, Direction::Deps, EdgeMask::ALL, &tok)
                        .unwrap()
                        .into_iter()
                        .filter_map(|(d, _)| snap.label(d))
                        .map(|l| gd_index::display_label(&l))
                        .collect();
                    da.sort();
                    da.dedup();
                    let mut db: Vec<String> = tr.deps.iter().map(|(l, _)| gd_index::display_label(l)).collect();
                    db.sort();
                    db.dedup();
                    if s.kind != tr.kind || a != b || da != db {
                        bad += 1;
                    }
                }
            }
        };
        loop {
            let k = out.read(&mut buf).unwrap();
            if k == 0 {
                break;
            }
            r.feed(&buf[..k]);
            check(r.take_ready());
        }
        check(r.finish());
        let st = child.wait().unwrap();
        let indexed_rules = snap.stats().targets;
        emit(
            "t1_equals_unsharded",
            (bad + missing) as f64,
            "mismatches",
            &format!(
                "{n} records of one unsharded `kind(rule, //...)` (exit {:?}) vs the index ({indexed_rules} targets incl. T0 hints of \
             rule-less packages): {missing} missing, {bad} differing in kind/srcs/deps; {skipped} records of packages the \
             index excludes by design (`.bazelbsp`, `.git`, `bazel-*`) not compared; {:.0} s",
                st.code(),
                t.elapsed().as_secs_f64()
            ),
        );
        if let Some(b) = before {
            // The unsharded query ran on main: re-baseline the probe for the incremental steps (not a tax number).
            let _ = b;
        }
    }

    let mut t0 = t0;
    t0 = T0State::load(&state.join("t0/state.json")).unwrap_or(t0);
    let debounce = Duration::from_secs(2);
    // ---------------------------------------------------------------------------------------- one BUILD edit
    if steps.contains("incr") {
        let pkgs: Vec<String> = t0
            .packages
            .iter()
            .filter(|(_, x)| x.targets > 3 && x.targets < 60)
            .map(|(p, _)| p.clone())
            .step_by(997)
            .take(5)
            .collect();
        let mut lat = Vec::new();
        for (i, p) in pkgs.iter().enumerate() {
            let b = build_of(&ws, p);
            append(
                &b,
                &format!("\ngenrule(name = \"wp23_probe_{i}\", outs = [\"wp23_probe_{i}.txt\"], cmd = \"touch $@\")\n"),
            );
            let t = Instant::now();
            ix.files_changed(
                vec![FileChange { path: rel(&ws, &b), kind: ChangeKind::Modified }],
                false,
                Duration::from_secs(1),
            );
            let label = format!("//{p}:wp23_probe_{i}");
            assert!(
                wait_until(
                    || timed.changed_at(t, p).is_some() && query.snapshot().unwrap().target_id(&label).is_some(),
                    Duration::from_secs(120)
                ),
                "{label}"
            );
            let at = timed.changed_at(t, p).unwrap();
            lat.push(at.duration_since(t).saturating_sub(debounce).as_secs_f64());
        }
        let worst = lat.iter().cloned().fold(0.0, f64::max);
        emit(
            "t1_incr_build",
            median(&mut lat),
            "s",
            &format!(
                "{lane_note}; median of 5 BUILD edits → IndexChanged{{[pkg]}} after the 2 s debounce; worst {worst:.2} s; main lock free"
            ),
        );
    }

    // ---------------------------------------------------------------------------------------- .bzl loaded by ~100 packages
    if steps.contains("bzl") {
        let mut best: Option<(String, Vec<String>)> = None;
        let paths: Vec<String> = t0.bzls.keys().cloned().collect();
        for path in paths {
            let label = t0.bzls[&path].label.clone();
            if let Ok(v) = t0.packages_loading_label(&label, 1000) {
                let d = (v.len() as i64 - 100).abs();
                if best.as_ref().is_none_or(|(_, b)| d < (b.len() as i64 - 100).abs()) {
                    best = Some((path.clone(), v));
                }
            }
        }
        let (path, closure) = best.unwrap();
        append(&ws.join(&path), "\n# wp23 bzl edit\n");
        let t = Instant::now();
        ix.files_changed(
            vec![FileChange { path: path.clone(), kind: ChangeKind::Modified }],
            false,
            Duration::from_secs(1),
        );
        let want: HashSet<String> = closure.iter().cloned().collect();
        assert!(wait_until(
            || {
                let c = timed.changed_since(t).0;
                c.contains("*") || want.is_subset(&c)
            },
            Duration::from_secs(300)
        ));
        let last = timed.changed_since(t).1.unwrap();
        emit(
            "t1_incr_bzl100",
            last.duration_since(t).saturating_sub(debounce).as_secs_f64(),
            "s",
            &format!(
                "{lane_note}; {path} loaded (transitively) by {} packages → all re-queried and announced, after the debounce",
                closure.len()
            ),
        );
    }

    // ---------------------------------------------------------------------------------------- the 100 000-target package
    if steps.contains("huge") {
        let (pkg, x) = t0.packages.iter().max_by_key(|(_, x)| x.targets).map(|(p, x)| (p.clone(), x.clone())).unwrap();
        let idx = state.join("index");
        let overlay_before = std::fs::metadata(idx.join("overlay.log")).map_or(0, |m| m.len());
        let bases_before = dir_names(&idx, "base-");
        let b = build_of(&ws, &pkg);
        append(&b, "\ngenrule(name = \"wp23_huge_probe\", outs = [\"wp23_huge_probe.txt\"], cmd = \"touch $@\")\n");
        let t = Instant::now();
        ix.files_changed(
            vec![FileChange { path: rel(&ws, &b), kind: ChangeKind::Modified }],
            false,
            Duration::from_secs(1),
        );
        let label = format!("//{pkg}:wp23_huge_probe");
        assert!(wait_until(|| query.snapshot().unwrap().target_id(&label).is_some(), Duration::from_secs(300)));
        let at = timed.changed_at(t, &pkg).unwrap();
        let overlay_after = std::fs::metadata(idx.join("overlay.log")).map_or(0, |m| m.len());
        let bases_after = dir_names(&idx, "base-");
        emit(
            "t1_incr_huge",
            at.duration_since(t).saturating_sub(debounce + Duration::from_secs(10)).as_secs_f64(),
            "s",
            &format!(
                "{lane_note}; save of {pkg} ({} targets) → IndexChanged, after the 2 s debounce and the 10 s settle rule (S-6; \
             total {:.1} s)",
                x.targets,
                at.duration_since(t).as_secs_f64()
            ),
        );
        emit(
            "t1_incr_huge_overlay",
            (overlay_after.saturating_sub(overlay_before)) as f64 / 1e6,
            "MB",
            &format!(
                "overlay.log growth of that save (Patch delta); full compaction: {}",
                if bases_before == bases_after { "none" } else { "YES" }
            ),
        );
    }

    // ---------------------------------------------------------------------------------------- P1 delta during a terminal build
    if steps.contains("lock") {
        let mut term = Command::new(&bazel)
            .args(["build", "//...", "--nobuild", "--keep_going"])
            .current_dir(&ws)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Wait until the terminal command holds the server lock (it prints its progress on stderr).
        let lock_seen = Arc::new(Mutex::new(false));
        {
            let mut err = term.stderr.take().unwrap();
            let seen = lock_seen.clone();
            std::thread::spawn(move || {
                let mut b = [0u8; 4096];
                while let Ok(n) = err.read(&mut b) {
                    if n == 0 {
                        break;
                    }
                    *seen.lock().unwrap() = true;
                }
            });
        }
        assert!(wait_until(|| *lock_seen.lock().unwrap(), Duration::from_secs(60)));
        std::thread::sleep(Duration::from_secs(3));
        let p = t0
            .packages
            .iter()
            .filter(|(_, x)| x.targets > 3 && x.targets < 60)
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>();
        let p = p[4242 % p.len()].clone();
        let b = build_of(&ws, &p);
        append(&b, "\ngenrule(name = \"wp23_lock_probe\", outs = [\"wp23_lock_probe.txt\"], cmd = \"touch $@\")\n");
        let t = Instant::now();
        ix.files_changed(
            vec![FileChange { path: rel(&ws, &b), kind: ChangeKind::Modified }],
            false,
            Duration::from_secs(1),
        );
        let label = format!("//{p}:wp23_lock_probe");
        let ok = wait_until(
            || query.snapshot().unwrap().target_id(&label).is_some(),
            Duration::from_secs(if qob { 120 } else { 20 }),
        );
        let still = term.try_wait().unwrap().is_none();
        emit(
            "t1_delta_during_terminal_build",
            if ok { t.elapsed().saturating_sub(debounce).as_secs_f64() } else { f64::NAN },
            "s",
            &format!(
                "{lane_note}; a terminal `bazel build //... --nobuild` holds the main lock; delta applied: {ok}; terminal build \
             still running at that point: {still}"
            ),
        );
        let _ = term.kill();
        let _ = term.wait();
    }

    // ---------------------------------------------------------------------------------------- reconciliation (git)
    if steps.contains("reconcile") {
        // Edits the daemon was not told about (made "while the IDE was closed").
        let pkgs: Vec<String> = t0.packages.keys().step_by(9973).take(3).cloned().collect();
        for p in &pkgs {
            append(&build_of(&ws, p), "\n# wp23 reconcile edit\n");
        }
        std::thread::sleep(Duration::from_millis(100));
        let t = Instant::now();
        let r = ix.files_changed(vec![], true, Duration::from_secs(600));
        assert!(r.affected_packages as usize >= pkgs.len(), "{r:?}");
        emit(
            "reconcile_git",
            t.elapsed().as_secs_f64(),
            "s",
            &format!("files.changed{{reconcile}}: git rev-parse/diff/status with pathspecs + re-read; {r:?}"),
        );
    }

    let _ = TargetFlags::HINT;
    stop_rss.store(true, Ordering::SeqCst);
    let _ = sampler.join();
    ix.shutdown();
    lanes.shutdown();
    let _ = BazelStatus::Success;
}

/// Whether a package of an unsharded `kind(rule, //...)` is compared with the index: not the ones T0 skips and the
/// full T1 drops from Bazel's package list (`.bazelbsp/config` after a sync; release gate round 2).
fn compared_with_the_index(p: &gd_daemon::index::records::PkgTargets) -> bool {
    p.repo.is_empty() && !gd_daemon::index::t1_full::t0_skipped_package(&p.pkg)
}

#[test]
fn unsharded_comparison_skips_packages_the_index_excludes() {
    let line = |pkg: &str, name: &str| {
        serde_json::json!({"type": "RULE", "rule": {"name": format!("//{pkg}:{name}"), "ruleClass": "cc_library",
            "location": format!("/ws/{pkg}/BUILD.bazel:1:1")}})
        .to_string()
    };
    let text = [line(".bazelbsp/config", "module_container"), line("a", "x"), line("a/.bazelbsp/x", "y")].join("\n");
    let mut r = RecordReader::buffered(IndexFormat::Json, "/ws");
    r.feed(format!("{text}\n").as_bytes());
    let pkgs = r.finish();
    assert_eq!(pkgs.len(), 3, "{:?}", pkgs.iter().map(|p| &p.pkg).collect::<Vec<_>>());
    let kept: Vec<&str> = pkgs.iter().filter(|p| compared_with_the_index(p)).map(|p| p.pkg.as_str()).collect();
    assert_eq!(kept, vec!["a"]);
}

/// T0 walk of a generated workspace at the daemon's QoS and at default QoS, alternating (F-9 of the release gate:
/// the daemon's first walk vs the harness median). `GD_PERF_WS=<gen>/workspace [GD_PERF_RUNS=5]`.
#[test]
#[ignore = "Ref benchmark: needs GD_PERF_WS (generated R1M workspace)"]
fn perf_t0_walk_qos() {
    let Ok(ws) = std::env::var("GD_PERF_WS") else { return };
    let ws = std::fs::canonicalize(ws).unwrap();
    let runs: usize = std::env::var("GD_PERF_RUNS").ok().and_then(|r| r.parse().ok()).unwrap_or(5);
    let threads: usize = std::env::var("GD_PERF_THREADS").ok().and_then(|r| r.parse().ok()).unwrap_or(0);
    let (mut bg, mut fg) = (Vec::new(), Vec::new());
    for i in 0..runs * 2 {
        let background = (i % 2 == 0) != std::env::var("GD_PERF_FIRST").is_ok_and(|f| f == "default");
        let w = t0_walk::walk(&t0_walk::WalkConfig {
            workspace: ws.clone(),
            skip_abs: Vec::new(),
            threads,
            background,
            hints: true,
        });
        println!(
            "walk background={background}: {} ms, {} packages, {} entries",
            w.walk_ms,
            w.packages.len(),
            w.entries
        );
        if background { bg.push(w.walk_ms as f64 / 1000.0) } else { fg.push(w.walk_ms as f64 / 1000.0) }
    }
    emit("t0_walk_daemon_qos", median(&mut bg), "s", &format!("median of {runs}; worker QoS as in the daemon"));
    emit("t0_walk_default_qos", median(&mut fg), "s", &format!("median of {runs}; default QoS"));
}
