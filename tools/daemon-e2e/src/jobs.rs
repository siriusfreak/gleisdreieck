//! `daemon-e2e bench jobs …` — the §1.4 rows that need daemon jobs on an indexed, synced workspace and that no
//! other gate tool measured (gate G3-8/G4-7): T3 one file, the P0 waits behind T1 and T2 work, and the memory peak
//! of its defining scenario (docs/DESIGN-v3-daemon.md §1.4, §5.3.2, §5.4.4). `bench steady` measures the remaining
//! row of that list, index open after a restart.
//!
//! ```text
//! daemon-e2e bench jobs --socket <sock> --workspace <ws> --ndjson <main.ndjson> --scale <s> --out <results.tsv>
//!                       [--steps t3,p0,peak] [--t3-files 5] [--timeout-s 1800]
//! ```
//! Runs against a daemon whose index is complete and whose scope was analysed by a T2 sync (`bench rpc
//! --load-sync`; `perf-daemon.sh --daemon --load-sync` runs it last, on the restarted daemon of `bench steady`).
//!
//! Methods:
//! - `t3_one_file` (s): files whose owners carry aspect data (`file.owners.analysed`, so the closure was analysed;
//!   no T2 shard runs: the daemon is idle before each): `analysis.enable{files: [f]}` → the first `AnalysisReady`
//!   naming `f` (client side, so it includes the 400 ms T3 coalescer). Median of `--t3-files` files; all values in
//!   the note.
//! - `p0_wait_t1` (ms), `p0_wait_t2` (s): background work is started (`sync.start{Reindex All}` for T1,
//!   `sync.start{Full}` for T2); once one of its Bazel commands has run for [`SUBMIT_AFTER_MS`] (a shard, not the
//!   package list or the `info` probe; or at the third command), a P0 job (`bazel.command info release`, a user
//!   command, P0 on the main lane) is submitted. Its wait ends at the spawn of its Bazel client. Both times
//!   come from the daemon's job journal (`<state>/jobs/journal.jsonl`, `started_ms` of every spawn, written before
//!   the client is waited on). The end of a background command is taken when its `done` record appears in the
//!   journal (polled every 5 ms). The §1.4 row is "≤ 500 ms + one T1 shard" and "≤ 5 s + interrupt" behind a T2 shard,
//!   so [`p0_value`] subtracts the rest of the main-lane command the P0 job waited for (T1) or the interrupt time
//!   after the 5 s preemption point (T2). With T1 on `qob`, the P0 job has no T1 command ahead of it on `main`.
//! - `footprint_peak` / `rss_peak` (MiB): the scenario of the row: a full T1 re-index (`Reindex All`, the old
//!   generation served) and a T2 sync started at the re-index's first Bazel command. Footprint and RSS are sampled
//!   ([`bench::Sampler`]: RSS every 100 ms, footprint every 500 ms plus the kernel's lifetime peak). The rows are
//!   exact when a T2 shard committed while the old generation was still served (`index.analysed_targets` changed,
//!   `index.built_at_ms` not yet), and lower bounds (`:bound`) otherwise (with T1 and T2 on one lane at R100k they
//!   rarely overlap). The disk peak of the rebuild
//!   is `disk_peak_t1:bound` (1 s samples).

use crate::bench::{self, Measurement, RpcClient};
use crate::rpc::Session;
use gd_proto::Event;
use gd_proto::methods::{self as m};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// T2 shards are interrupted after a P0 job has waited this long (§5.3.2).
pub const T2_PREEMPT_MS: u64 = 5_000;

/// A background command that has run this long is a shard (the P0 job is submitted into it).
pub const SUBMIT_AFTER_MS: u64 = 500;

/// The P0 probe command: cheap, and run by the engine as a user command (P0, main lane).
pub const P0_ARGS: &[&str] = &["info", "release"];

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// One record of the daemon's job journal, as seen by a [`JournalTail`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalEvent {
    /// A Bazel client (or an admitted external process: `argv0 = gd-engine`) was spawned at `started_ms`.
    Spawn {
        /// Lanes job id.
        job: u64,
        /// `main` | `qob`.
        lane: String,
        /// Program.
        argv0: String,
        /// Spawn time (ms since the epoch, the daemon's clock).
        started_ms: u64,
    },
    /// The client of `job` was reaped; `seen_ms` = when this reader saw the record.
    Done {
        /// Lanes job id.
        job: u64,
        /// When the record was read (ms since the epoch).
        seen_ms: u64,
    },
}

/// Parses one journal line (`{"t":"spawn",…}` / `{"t":"done","job":N}`); `seen_ms` stamps a `done` record.
pub fn parse_journal_line(line: &str, seen_ms: u64) -> Option<JournalEvent> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let job = v.get("job")?.as_u64()?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    match v.get("t")?.as_str()? {
        "spawn" => Some(JournalEvent::Spawn {
            job,
            lane: s("lane"),
            argv0: s("argv0"),
            started_ms: v.get("started_ms").and_then(|x| x.as_u64()).unwrap_or(0),
        }),
        "done" => Some(JournalEvent::Done { job, seen_ms }),
        _ => None,
    }
}

/// Reads the records appended to a journal file since the tail was created.
pub struct JournalTail {
    path: PathBuf,
    off: u64,
    partial: String,
}

impl JournalTail {
    /// A tail at the current end of `path` (which may not exist yet).
    pub fn new(path: &Path) -> JournalTail {
        let off = fs::metadata(path).map_or(0, |m| m.len());
        JournalTail { path: path.to_path_buf(), off, partial: String::new() }
    }

    /// The complete records appended since the last call (a truncated file restarts at 0).
    pub fn poll(&mut self) -> Vec<JournalEvent> {
        let Ok(mut f) = fs::File::open(&self.path) else { return Vec::new() };
        let len = f.metadata().map_or(0, |m| m.len());
        if len < self.off {
            self.off = 0;
            self.partial.clear();
        }
        if len == self.off || f.seek(SeekFrom::Start(self.off)).is_err() {
            return Vec::new();
        }
        let mut buf = String::new();
        let Ok(n) = f.read_to_string(&mut buf) else { return Vec::new() };
        self.off += n as u64;
        self.partial.push_str(&buf);
        let seen = now_ms();
        let mut out = Vec::new();
        while let Some(i) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=i).collect();
            out.extend(parse_journal_line(line.trim_end(), seen));
        }
        out
    }
}

/// What a P0 probe saw (all times ms since the epoch).
#[derive(Debug, Clone, PartialEq)]
pub struct P0Probe {
    /// `bazel.command` sent.
    pub submitted_ms: u64,
    /// The P0 job's Bazel client spawned.
    pub spawned_ms: u64,
    /// Background commands running on the main lane at submission: `(lanes job, started_ms, done seen)`.
    pub blockers: Vec<(u64, u64, Option<u64>)>,
    /// Background commands running on `qob` at submission.
    pub qob_running: usize,
}

/// The §1.4 P0 value of a probe, ms: for T1 the wait beyond the main-lane command it waited for ("≤ 500 ms + one T1
/// shard"); for T2 the wait without the interrupt time after the 5 s preemption point ("≤ 5 s + interrupt"). With
/// nothing ahead of it on `main`, the whole wait.
pub fn p0_value(t2: bool, p: &P0Probe) -> f64 {
    let wait = p.spawned_ms.saturating_sub(p.submitted_ms);
    let ahead_done = p.blockers.iter().filter_map(|b| b.2).filter(|d| *d <= p.spawned_ms).max();
    let v = match ahead_done {
        None => wait,
        Some(done) if !t2 => p.spawned_ms.saturating_sub(done.max(p.submitted_ms)),
        Some(done) => wait.saturating_sub(done.saturating_sub(p.submitted_ms + T2_PREEMPT_MS)),
    };
    v as f64
}

fn p0_note(t2: bool, p: &P0Probe, what: &str) -> String {
    let wait = p.spawned_ms.saturating_sub(p.submitted_ms);
    let ahead: Vec<String> = p
        .blockers
        .iter()
        .map(|(job, start, done)| match done {
            Some(d) => format!(
                "lanes job {job} running {} ms at submission, done {} ms after it",
                p.submitted_ms.saturating_sub(*start),
                d.saturating_sub(p.submitted_ms)
            ),
            None => format!("lanes job {job} (no done record seen)"),
        })
        .collect();
    format!(
        "{what}: `bazel.command {}` (P0, main lane) submitted into a running background Bazel command; waited {wait} \
         ms until its Bazel client was spawned (job journal); ahead of it on main: {}; {} running on qob; {}",
        P0_ARGS.join(" "),
        if ahead.is_empty() { "nothing".to_string() } else { ahead.join(", ") },
        p.qob_running,
        if t2 {
            "value = wait minus the interrupt time after the 5 s preemption point"
        } else {
            "value = wait beyond the main-lane command it waited for"
        }
    )
}

/// Lets the bench helpers run on a [`Session`]'s connection.
struct Raw<'a>(&'a mut Session);

impl RpcClient for Raw<'_> {
    fn call(&mut self, method: &str, params: &serde_json::Value, d: u32) -> Result<bench::Reply, String> {
        self.0.raw(method, params, d)
    }
}

struct A {
    vals: std::collections::BTreeMap<String, String>,
}

impl A {
    fn parse(args: &[String]) -> Result<A, String> {
        let mut vals = std::collections::BTreeMap::new();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let Some(k) = a.strip_prefix("--") else { return Err(format!("unexpected argument {a:?}")) };
            let v = it.next().ok_or_else(|| format!("--{k} needs a value"))?;
            vals.insert(k.to_string(), v.clone());
        }
        Ok(A { vals })
    }
    fn req(&self, k: &str) -> Result<&str, String> {
        self.vals.get(k).map(String::as_str).ok_or_else(|| format!("--{k} is required"))
    }
    fn num<T: std::str::FromStr>(&self, k: &str, d: T) -> Result<T, String> {
        match self.vals.get(k) {
            None => Ok(d),
            Some(v) => v.parse().map_err(|_| format!("--{k}: not a number: {v}")),
        }
    }
}

/// `daemon-e2e bench jobs …`.
pub fn run(args: &[String]) -> Result<i32, String> {
    let a = A::parse(args)?;
    let scale = a.req("scale")?.to_string();
    let out = PathBuf::from(a.req("out")?);
    let root = a.req("workspace")?.to_string();
    let timeout = Duration::from_secs(a.num("timeout-s", 1800u64)?);
    let steps: Vec<String> =
        a.vals.get("steps").map_or("t3,p0,peak", String::as_str).split(',').map(String::from).collect();
    let corpus = bench::load_corpus(Path::new(a.req("ndjson")?), 5000, 7)?;
    let mut s = Session::connect(Path::new(a.req("socket")?))?;
    let pid = s.daemon_pid();
    let state_dir = PathBuf::from(s.daemon_field("state_dir"));
    bench::wait_ready(&mut Raw(&mut s), &root, timeout)?;
    let mut failed = Vec::new();
    for step in &steps {
        bench::wait_idle(&mut Raw(&mut s), &root, timeout)?;
        let r = match step.as_str() {
            "t3" => t3_step(&mut s, &root, &corpus, a.num("t3-files", 5usize)?, &scale),
            "p0" => p0_step(&mut s, &root, &state_dir, &scale, timeout),
            "peak" => peak_step(&mut s, &root, pid, &state_dir, &scale, timeout),
            other => Err(format!("unknown step {other:?} (t3, p0, peak)")),
        };
        match r {
            Ok(v) => bench::append_results(&out, &v)?,
            Err(e) => {
                eprintln!("bench jobs: {step}: {e}");
                failed.push(step.clone());
            }
        }
    }
    bench::wait_idle(&mut Raw(&mut s), &root, timeout)?;
    Ok(if failed.is_empty() { 0 } else { 1 })
}

/// Up to `want` corpus files (one per directory) whose owners carry aspect data; `(files, asked, with owners, in
/// scope)`.
fn analysed_files(
    s: &mut Session,
    corpus: &bench::Corpus,
    want: usize,
) -> Result<(Vec<String>, usize, usize, usize), String> {
    let (mut out, mut asked, mut owned, mut in_scope) = (Vec::new(), 0, 0, 0);
    for chunk in corpus.files.chunks(8) {
        let owners = s.call::<m::FileOwners>(&m::OwnersParams { paths: chunk.to_vec(), executables: false })?;
        asked += chunk.len();
        owned += owners.iter().filter(|o| !o.direct.is_empty()).count();
        in_scope += owners.iter().filter(|o| o.in_scope).count();
        for o in owners.into_iter().filter(|o| o.analysed && !o.direct.is_empty()) {
            // One file per directory: files of one package share their owners.
            let dir = |p: &str| p.rsplit_once('/').map_or(String::new(), |(d, _)| d.to_string());
            if !out.iter().any(|p: &String| dir(p) == dir(&o.path)) {
                out.push(o.path);
            }
        }
        if out.len() >= want {
            out.truncate(want);
            break;
        }
    }
    Ok((out, asked, owned, in_scope))
}

/// How a T3 request ended.
#[derive(Debug, Clone, PartialEq)]
pub enum T3End {
    /// `AnalysisReady` naming the file.
    Ready,
    /// `JobFinished` of the request (ok) before any `AnalysisReady` named it.
    Finished,
    /// `JobFinished` with `ok = false`.
    Failed(String),
}

/// The end of a T3 request for `file` (job `job`) among `events`, if any.
pub fn t3_end(events: &[gd_proto::EventFrame], file: &str, job: u64) -> Option<T3End> {
    events.iter().find_map(|f| match &f.ev {
        Event::AnalysisReady { files, .. } if files.iter().any(|x| x == file) => Some(T3End::Ready),
        Event::JobFinished { job: j, ok: true, .. } if *j == job => Some(T3End::Finished),
        Event::JobFinished { job: j, ok: false, outcome, .. } if *j == job => {
            Some(T3End::Failed(format!("{outcome:?}")))
        }
        _ => None,
    })
}

fn t3_step(
    s: &mut Session,
    root: &str,
    corpus: &bench::Corpus,
    n: usize,
    scale: &str,
) -> Result<Vec<Measurement>, String> {
    let (files, asked, owned, in_scope) = analysed_files(s, corpus, n)?;
    if files.is_empty() {
        let st = s.call::<m::Status>(&m::RootRef { root: root.into() })?;
        return Err(format!(
            "none of {asked} corpus files is analysed ({owned} with owners, {in_scope} in scope; index.analysed_targets \
             {}): run a T2 sync first (bench rpc --load-sync); t3_one_file stays PENDING",
            st.index.analysed_targets
        ));
    }
    let mut secs = Vec::new();
    let mut ends = Vec::new();
    for f in &files {
        bench::wait_idle(&mut Raw(&mut *s), root, Duration::from_secs(600))?;
        s.drain()?;
        let t = Instant::now();
        let job = s.call::<m::AnalysisEnable>(&m::AnalysisEnableParams {
            root: root.into(),
            files: vec![f.clone()],
            labels: Vec::new(),
            deps: Default::default(),
        })?;
        let end = loop {
            let evs = s.poll()?;
            if let Some(e) = t3_end(&evs, f, job) {
                break e;
            }
            if t.elapsed() > Duration::from_secs(300) {
                return Err(format!("T3 of {f} did not end within 300 s"));
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let dt = t.elapsed().as_secs_f64();
        if let T3End::Failed(o) = &end {
            return Err(format!("T3 of {f} failed: {o}"));
        }
        secs.push(dt);
        ends.push(format!(
            "{f} {} s{}",
            bench::fmt_num(dt),
            if end == T3End::Finished { " (JobFinished)" } else { "" }
        ));
    }
    let worst = secs.iter().copied().fold(0.0, f64::max);
    let med = bench::median(&mut secs.clone());
    Ok(vec![Measurement::new(
        "t3_one_file",
        scale,
        med,
        "s",
        &format!(
            "median of {} files whose closure is analysed, no T2 shard running: analysis.enable -> AnalysisReady \
             (client side, incl. the 400 ms coalescer); worst {} s; [{}]",
            secs.len(),
            bench::fmt_num(worst),
            ends.join(", ")
        ),
    )])
}

/// Starts `mode`, waits for its first Bazel command, submits the P0 job and follows the journal until the P0 job's
/// client is spawned; then waits for both jobs.
fn p0_probe(
    s: &mut Session,
    root: &str,
    journal: &Path,
    mode: gd_proto::SyncMode,
    timeout: Duration,
) -> Result<P0Probe, String> {
    let mut tail = JournalTail::new(journal);
    let t = Instant::now();
    let bg =
        s.call::<m::SyncStart>(&m::SyncStartParams { root: root.into(), mode: mode.clone(), interactive: false })?;
    // Background commands running now: lanes job -> (lane, started_ms). The P0 job is submitted into a long command
    // (a shard, not the package list or `info` probe before it): one that has run for SUBMIT_AFTER_MS, or the third.
    let mut running: std::collections::BTreeMap<u64, (String, u64)> = Default::default();
    let mut spawns = 0;
    loop {
        for e in tail.poll() {
            match e {
                JournalEvent::Spawn { job, lane, argv0, started_ms } if argv0 != "gd-engine" => {
                    running.insert(job, (lane, started_ms));
                    spawns += 1;
                }
                JournalEvent::Done { job, .. } => {
                    running.remove(&job);
                }
                JournalEvent::Spawn { .. } => {}
            }
        }
        let now = now_ms();
        if running.values().any(|(_, st)| now.saturating_sub(*st) >= SUBMIT_AFTER_MS)
            || (spawns >= 3 && !running.is_empty())
        {
            break;
        }
        if t.elapsed() > Duration::from_secs(300) {
            return Err(format!("{mode:?} started no Bazel command within 300 s"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let submitted_ms = now_ms();
    let p0 = s.call::<m::BazelCommand>(&m::BazelCommandParams {
        root: root.into(),
        args: P0_ARGS.iter().map(|a| a.to_string()).collect(),
        title: "bench: P0 probe".into(),
        ..Default::default()
    })?;
    let mut blockers: Vec<(u64, u64, Option<u64>)> =
        running.iter().filter(|(_, (lane, _))| lane == "main").map(|(job, (_, start))| (*job, *start, None)).collect();
    let qob_running = running.values().filter(|(lane, _)| lane == "qob").count();
    let t = Instant::now();
    let spawned_ms = 'wait: loop {
        for e in tail.poll() {
            match e {
                JournalEvent::Spawn { argv0, started_ms, .. } if argv0 == "gd-engine" => break 'wait started_ms,
                JournalEvent::Done { job, seen_ms } => {
                    for b in blockers.iter_mut().filter(|b| b.0 == job) {
                        b.2 = Some(seen_ms);
                    }
                }
                JournalEvent::Spawn { .. } => {}
            }
        }
        if t.elapsed() > Duration::from_secs(120) {
            return Err("the P0 job's Bazel client was not spawned within 120 s".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // `Reindex` has no job events (the indexer runs it); idle = no jobs and not busy covers both.
    let _ = (p0, bg);
    bench::wait_idle(&mut Raw(&mut *s), root, timeout)?;
    Ok(P0Probe { submitted_ms, spawned_ms, blockers, qob_running })
}

fn p0_step(
    s: &mut Session,
    root: &str,
    state_dir: &Path,
    scale: &str,
    timeout: Duration,
) -> Result<Vec<Measurement>, String> {
    let journal = state_dir.join("jobs").join("journal.jsonl");
    let mut v = Vec::new();
    s.drain()?;
    let p = p0_probe(s, root, &journal, gd_proto::SyncMode::Reindex { scope: Default::default() }, timeout)?;
    v.push(Measurement::new("p0_wait_t1", scale, p0_value(false, &p), "ms", &p0_note(false, &p, "behind a full T1")));
    bench::wait_idle(&mut Raw(&mut *s), root, timeout)?;
    s.drain()?;
    let p = p0_probe(s, root, &journal, gd_proto::SyncMode::Full { build: false }, timeout)?;
    v.push(Measurement::new(
        "p0_wait_t2",
        scale,
        p0_value(true, &p) / 1000.0,
        "s",
        &p0_note(true, &p, "behind a T2 sync"),
    ));
    Ok(v)
}

/// Runs the peak scenario until the root is idle again. The T2 sync starts once the re-index has spawned its first
/// Bazel command (job journal). Overlap = a T2 shard committed (`index.analysed_targets` changed) while the old
/// generation was still served (`index.built_at_ms` unchanged). `(overlap polls, polls)`.
fn peak_jobs(s: &mut Session, root: &str, journal: &Path, timeout: Duration) -> Result<(u32, u32), String> {
    let t = Instant::now();
    let start = |s: &mut Session, mode: gd_proto::SyncMode| {
        s.call::<m::SyncStart>(&m::SyncStartParams { root: root.into(), mode, interactive: false })
    };
    let status = |s: &mut Session| s.call::<m::Status>(&m::RootRef { root: root.into() });
    let st0 = status(s)?;
    let mut tail = JournalTail::new(journal);
    start(s, gd_proto::SyncMode::Reindex { scope: Default::default() })?;
    while !tail.poll().iter().any(|e| matches!(e, JournalEvent::Spawn { .. })) {
        if t.elapsed() > Duration::from_secs(120) {
            return Err("the re-index spawned no Bazel command within 120 s".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    start(s, gd_proto::SyncMode::Full { build: false })?;
    let (mut both, mut polls, mut quiet) = (0u32, 0u32, 0u32);
    while quiet < 2 {
        let js = s.call::<m::JobList>(&m::JobListParams { root: Some(root.into()) })?;
        let st = status(s)?;
        polls += 1;
        if st.index.built_at_ms == st0.index.built_at_ms && st.index.analysed_targets != st0.index.analysed_targets {
            both += 1;
        }
        quiet = if js.is_empty() && !st.busy { quiet + 1 } else { 0 };
        if t.elapsed() > timeout {
            return Err(format!("not idle after {} s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok((both, polls))
}

fn peak_step(
    s: &mut Session,
    root: &str,
    pid: u32,
    state_dir: &Path,
    scale: &str,
    timeout: Duration,
) -> Result<Vec<Measurement>, String> {
    if pid == 0 {
        return Err("hello without a daemon pid".into());
    }
    let sampler = bench::Sampler::start(pid, Some(state_dir.join("index")));
    let t = Instant::now();
    let r = peak_jobs(s, root, &state_dir.join("jobs").join("journal.jsonl"), timeout);
    let wall = t.elapsed().as_secs_f64();
    let peaks = sampler.stop();
    let (both, polls) = r?;
    let exact = both > 0;
    let what = format!(
        "daemon during a full T1 re-index (Reindex All, old generation served) with a T2 sync started at its first \
         Bazel command; a T2 shard committed while the old generation was served in {both} of {polls} status polls \
         (250 ms; 0 = no overlap seen: lower bound); {} s",
        bench::fmt_num(wall)
    );
    let (mem_id, rss_id) =
        if exact { ("footprint_peak", "rss_peak") } else { ("footprint_peak:bound", "rss_peak:bound") };
    let mut v = bench::memory_measurements(&peaks, mem_id, rss_id, scale, &what);
    if peaks.disk_bytes > 0 {
        v.push(Measurement::new(
            "disk_peak_t1:bound",
            scale,
            peaks.disk_bytes as f64 / 1e6,
            "MB",
            "index dir during a full T1 re-index with the old generation kept (1 s samples)",
        ));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_lines_and_tail() {
        let spawn = r#"{"t":"spawn","job":7,"pid":10,"pgid":10,"start_time":1,"argv0":"/b/bazel","lane":"main","started_ms":1000}"#;
        assert_eq!(
            parse_journal_line(spawn, 5),
            Some(JournalEvent::Spawn { job: 7, lane: "main".into(), argv0: "/b/bazel".into(), started_ms: 1000 })
        );
        assert_eq!(
            parse_journal_line(r#"{"t":"done","job":7}"#, 1234),
            Some(JournalEvent::Done { job: 7, seen_ms: 1234 })
        );
        assert_eq!(parse_journal_line(r#"{"t":"other","job":7}"#, 0), None);
        assert_eq!(parse_journal_line("{torn", 0), None);
        let dir = std::env::temp_dir().join(format!("gd-jobs-journal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("journal.jsonl");
        fs::write(&p, format!("{spawn}\n")).unwrap();
        let mut tail = JournalTail::new(&p);
        assert!(tail.poll().is_empty(), "starts at the end");
        let mut f = fs::OpenOptions::new().append(true).open(&p).unwrap();
        std::io::Write::write_all(&mut f, b"{\"t\":\"done\",\"job\":7}\n{\"t\":\"done\",").unwrap();
        let got = tail.poll();
        assert!(matches!(got.as_slice(), [JournalEvent::Done { job: 7, .. }]), "{got:?}");
        std::io::Write::write_all(&mut f, b"\"job\":8}\n").unwrap();
        assert!(matches!(tail.poll().as_slice(), [JournalEvent::Done { job: 8, .. }]), "a torn line is completed");
        fs::write(&p, format!("{spawn}\n")).unwrap();
        assert_eq!(tail.poll().len(), 1, "a truncated journal (daemon restart) is read from the start");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn p0_values_follow_the_row_definitions() {
        // Nothing ahead on main (T1 on qob): the whole wait.
        let p = P0Probe { submitted_ms: 10_000, spawned_ms: 10_040, blockers: vec![], qob_running: 1 };
        assert_eq!(p0_value(false, &p), 40.0);
        assert!(p0_note(false, &p, "x").contains("ahead of it on main: nothing; 1 running on qob"));
        // T1: a shard ended 1.8 s after submission, the P0 client started 120 ms later -> 120 ms beyond the shard.
        let p = P0Probe {
            submitted_ms: 10_000,
            spawned_ms: 11_920,
            blockers: vec![(3, 9_000, Some(11_800))],
            qob_running: 0,
        };
        assert_eq!(p0_value(false, &p), 120.0);
        // T2, shard ends on its own after 3 s: the whole wait (3.1 s).
        let p = P0Probe {
            submitted_ms: 10_000,
            spawned_ms: 13_100,
            blockers: vec![(4, 9_000, Some(13_000))],
            qob_running: 0,
        };
        assert_eq!(p0_value(true, &p), 3_100.0);
        // T2, preempted at 5 s, the shard took 400 ms to stop, the P0 client 50 ms more: 5.05 s without the interrupt.
        let p = P0Probe {
            submitted_ms: 10_000,
            spawned_ms: 15_450,
            blockers: vec![(4, 9_000, Some(15_400))],
            qob_running: 0,
        };
        assert_eq!(p0_value(true, &p), 5_050.0);
        assert!(p0_note(true, &p, "y").contains("waited 5450 ms"));
        // A blocker whose done record was not seen counts nothing off.
        let p = P0Probe { submitted_ms: 0, spawned_ms: 700, blockers: vec![(4, 0, None)], qob_running: 0 };
        assert_eq!(p0_value(false, &p), 700.0);
    }

    #[test]
    fn t3_end_events() {
        let fr = |ev: serde_json::Value| -> gd_proto::EventFrame {
            serde_json::from_value(serde_json::json!({"seq": 1, "root": null, "ev": ev})).unwrap()
        };
        let other = fr(serde_json::json!({"t": "AnalysisReady", "aspect_gen": 3, "files": ["b/x.go"]}));
        let mine = fr(serde_json::json!({"t": "AnalysisReady", "aspect_gen": 4, "files": ["a/x.go"]}));
        let fin = fr(serde_json::json!({"t": "JobFinished", "job": 9, "ok": true, "outcome": {"t": "Complete"}}));
        let bad = fr(serde_json::json!({"t": "JobFinished", "job": 9, "ok": false, "outcome": {"t": "Complete"}}));
        assert_eq!(t3_end(std::slice::from_ref(&other), "a/x.go", 9), None);
        assert_eq!(t3_end(&[other.clone(), mine.clone(), fin.clone()], "a/x.go", 9), Some(T3End::Ready));
        assert_eq!(t3_end(&[fin.clone(), mine], "a/x.go", 9), Some(T3End::Finished));
        assert_eq!(t3_end(&[fin], "a/x.go", 8), None, "another job");
        assert!(matches!(t3_end(&[bad], "a/x.go", 9), Some(T3End::Failed(_))));
    }
}
