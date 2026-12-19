//! Engine core scenarios over `FakeIo` (WP11a acceptance and runner behaviour).

use super::hooks::test_hooks::TEST;
use super::job::{Abort, BazelRun, BepRead, Job, JobCx, JobEnd, RunExit, Step};
use super::*;
use crate::fake::{FAKE_DATA, FAKE_OUTPUT_BASE, FAKE_WORKSPACE, FakeIo, Transcript};
use crate::persist::{keys, names};
use gd_bazel_cli::Cmd;
use std::cell::RefCell;
use std::rc::Rc;

const ROOT: &str = FAKE_WORKSPACE;
const MIB: usize = 1 << 20;

fn engine() -> Engine {
    Engine::with_hooks(TEST)
}

fn settings() -> Settings {
    // The recorded transcripts have no library-jar build (0.2.2 `libraryJars`; its own tests turn it on).
    Settings { library_jars: "off".into(), ..Settings::default() }
}

fn command(args: &[&str], title: &str) -> Request {
    Request::Command {
        args: args.iter().map(|a| a.to_string()).collect(),
        title: title.to_string(),
        channel: "Bazel".into(),
        diagnostics: false,
    }
}

/// Normalised JSONL of effects: paths → placeholders, durations → `<T>`.
fn jsonl(effects: &[Effect]) -> String {
    let mut out = String::new();
    for e in effects {
        let line = serde_json::to_string(e).unwrap();
        out.push_str(&normalise(&line));
        out.push('\n');
    }
    out
}

fn normalise(s: &str) -> String {
    let s =
        s.replace(FAKE_DATA, "$DATA").replace(FAKE_OUTPUT_BASE, "$OUTPUT_BASE").replace(FAKE_WORKSPACE, "$WORKSPACE");
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(i) = rest.find("after ") {
        let (head, tail) = rest.split_at(i + "after ".len());
        out.push_str(head);
        if tail.starts_with(|c: char| c.is_ascii_digit()) {
            let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == ' ')).unwrap_or(tail.len());
            out.push_str("<T>");
            rest = tail.get(end..).unwrap_or_default();
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

fn finished(effects: &[Effect]) -> Vec<(JobId, bool)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::JobFinished { job, ok, .. } => Some((*job, *ok)),
            _ => None,
        })
        .collect()
}

fn statuses(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Status { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn notifications(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Notify { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect()
}

fn outputs(effects: &[Effect]) -> String {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Output { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Every spawned handle was released and none is live.
fn assert_clean(io: &FakeIo) {
    assert!(io.live_handles().is_empty(), "live handles: {:?}", io.live_handles());
    let mut spawned: Vec<ProcId> = io.spawned().iter().map(|s| s.id).collect();
    let mut released = io.released().to_vec();
    spawned.sort_unstable();
    released.sort_unstable();
    assert_eq!(spawned, released, "every handle is released exactly once");
}

// ---- a scriptable job for runner tests ----------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Log {
    stdout_bytes: usize,
    stderr: String,
    beps: Vec<String>,
    exits: Vec<RunExit>,
    aborts: Vec<Abort>,
    retries: u32,
    bep_args: Vec<String>,
}

#[derive(Debug)]
struct ScriptJob {
    runs: VecDeque<BazelRun>,
    yields: u32,
    tracked: bool,
    log: Rc<RefCell<Log>>,
}

impl ScriptJob {
    fn new(runs: Vec<BazelRun>) -> (Box<Self>, Rc<RefCell<Log>>) {
        let log = Rc::new(RefCell::new(Log::default()));
        (Box::new(Self { runs: runs.into(), yields: 0, tracked: false, log: log.clone() }), log)
    }
}

impl Job for ScriptJob {
    fn kind(&self) -> crate::JobKind {
        crate::JobKind::Sync
    }
    fn title(&self) -> String {
        "Script".into()
    }
    fn tracked(&self) -> bool {
        self.tracked
    }
    fn step(&mut self, cx: &mut JobCx<'_>) -> Step {
        if let Some(mut r) = self.runs.pop_front() {
            if let Some(name) = &r.bep {
                let arg = format!("--build_event_json_file={}", cx.data_path(name).unwrap());
                self.log.borrow_mut().bep_args.push(arg.clone());
                r.args.push(arg);
            }
            return Step::Run(r);
        }
        if self.yields > 0 {
            self.yields -= 1;
            return Step::Yield;
        }
        Step::Done(JobEnd::new(self.log.borrow().exits.iter().all(|e| e.status == BazelStatus::Success)))
    }
    fn on_output(&mut self, _cx: &mut JobCx<'_>, stdout: &str, stderr: &str) {
        let mut l = self.log.borrow_mut();
        l.stdout_bytes += stdout.len();
        l.stderr.push_str(stderr);
    }
    fn on_bep(&mut self, _cx: &mut JobCx<'_>, bep: BepRead<'_>) {
        let d = match bep {
            BepRead::Text { text, last } => format!("text:{}:{last}", text.len()),
            BepRead::TooLarge { size } => format!("too-large:{size}"),
            BepRead::Unreadable(e) => format!("unreadable:{e}"),
        };
        self.log.borrow_mut().beps.push(d);
    }
    fn on_exit(&mut self, _cx: &mut JobCx<'_>, exit: &RunExit) {
        self.log.borrow_mut().exits.push(exit.clone());
    }
    fn on_retry(&mut self, _cx: &mut JobCx<'_>) {
        self.log.borrow_mut().retries += 1;
    }
    fn on_abort(&mut self, _cx: &mut JobCx<'_>, why: &Abort) {
        self.log.borrow_mut().aborts.push(why.clone());
    }
}

fn run(args: &[&str]) -> BazelRun {
    BazelRun::new(args.iter().map(|a| a.to_string()).collect(), Cmd::Build)
}

// ---- acceptance -----------------------------------------------------------------------------------------------

#[test]
fn golden_trivial_command_job() {
    let mut io = FakeIo::from_transcripts(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/command/transcripts"));
    assert!(io.load_errors().is_empty());
    let mut e = engine();
    let s = settings();
    let (id, t) = e.submit(&mut io, ROOT, &s, command(&["query", "kind(\"genrule\", //...)"], "bazel query")).unwrap();
    assert_eq!(t.next_tick_ms, Some(TICK_PENDING_MS));
    assert!(e.busy(ROOT));
    let mut effects = t.effects;
    effects.extend(io.run_until_idle(&mut e, ROOT, &s, 20));
    assert_eq!(finished(&effects), vec![(id, true)]);
    assert!(!e.busy(ROOT));
    assert_clean(&io);
    assert_eq!(io.spawned().len(), 1);
    assert_eq!(io.spawned()[0].program, "bazel");
    assert_eq!(io.spawned()[0].lossless, None);
    gd_core::golden::assert_golden("tests/golden/command_trivial.jsonl", &jsonl(&effects));
}

#[test]
fn golden_failed_command_notifies() {
    let mut io = FakeIo::from_transcripts(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/command/transcripts"));
    let mut e = engine();
    let s = settings();
    let args = ["build", "--build_event_json_file=/fake/data/bep.json", "//lib:upper"];
    let (id, t) = e.submit(&mut io, ROOT, &s, command(&args, "Build //lib:upper")).unwrap();
    let mut effects = t.effects;
    effects.extend(io.run_until_idle(&mut e, ROOT, &s, 20));
    assert_eq!(finished(&effects), vec![(id, false)]);
    assert_eq!(notifications(&effects), vec!["Build //lib:upper failed"]);
    assert_clean(&io);
    gd_core::golden::assert_golden("tests/golden/command_failed.jsonl", &jsonl(&effects));
}

#[test]
fn one_bazel_process_per_root_fifo() {
    let mut io = FakeIo::new();
    for n in 0..3 {
        io.push_transcript(Transcript::simple(&["query", &format!("q{n}")], "x\n", "", 0).chunk(1500, "", "done\n"));
    }
    let mut e = engine();
    let s = settings();
    let ids: Vec<JobId> =
        (0..3).map(|n| e.submit(&mut io, ROOT, &s, command(&["query", &format!("q{n}")], "q")).unwrap().0).collect();
    let mut effects = Vec::new();
    for _ in 0..40 {
        let t = io.tick(&mut e, ROOT, &s);
        effects.extend(t.effects);
        assert!(io.live_handles_of(ROOT).len() <= 1);
        if t.next_tick_ms.is_none() {
            break;
        }
    }
    assert_eq!(io.max_live_handles_of(ROOT), 1);
    let order: Vec<&str> = io.spawned().iter().map(|r| r.args[1].as_str()).collect();
    assert_eq!(order, vec!["q0", "q1", "q2"], "FIFO");
    assert_eq!(finished(&effects), ids.iter().map(|&i| (i, true)).collect::<Vec<_>>());
    assert_clean(&io);
    // Spawns are strictly sequential: each starts after the previous one's exit.
    let at: Vec<u64> = io.spawned().iter().map(|r| r.at_ms).collect();
    assert!(at.windows(2).all(|w| w[1] >= w[0] + 1500), "{at:?}");
}

#[test]
fn never_more_than_four_live_handles() {
    let mut io = FakeIo::new();
    let roots: Vec<String> = (0..6).map(|i| format!("/ws{i}")).collect();
    for _ in &roots {
        io.push_transcript(Transcript::simple(&["build"], "", "", 0).chunk(2000, "", "ok\n"));
    }
    let mut e = engine();
    let s = settings();
    for r in &roots {
        e.submit(&mut io, r, &s, command(&["build", "//..."], "b")).unwrap();
    }
    let mut all = Vec::new();
    for _ in 0..60 {
        let mut any = false;
        for r in &roots {
            let t = e.tick(&mut io, r, &s);
            assert!(io.live_handles().len() <= MAX_LIVE_HANDLES);
            any |= t.next_tick_ms.is_some();
            all.extend(t.effects);
        }
        io.advance(500);
        if !any {
            break;
        }
    }
    assert_eq!(io.max_live_handles(), MAX_LIVE_HANDLES);
    assert_eq!(finished(&all).len(), 6);
    assert!(finished(&all).iter().all(|(_, ok)| *ok));
    assert!(statuses(&all).iter().any(|s| s == "Bazel: waiting for a free process slot"));
    assert_clean(&io);
}

#[test]
fn every_handle_released_after_exit_including_failures() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["a"], "", "", 0));
    io.push_transcript(Transcript::simple(&["b"], "", "boom\n", 2));
    io.push_transcript(Transcript::simple(&["c"], "", "", 0).killed());
    let mut e = engine();
    let s = settings();
    for a in ["a", "b", "c"] {
        e.submit(&mut io, ROOT, &s, command(&[a], a)).unwrap();
    }
    let effects = io.run_until_idle(&mut e, ROOT, &s, 30);
    assert_eq!(finished(&effects).iter().map(|f| f.1).collect::<Vec<_>>(), vec![true, false, false]);
    assert_eq!(io.spawned().len(), 3);
    assert_clean(&io);
    assert!(io.killed().is_empty(), "exited processes are released, not killed");
}

#[test]
fn close_project_kills_only_that_root() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["build", "a"], "", "", 0).chunk(10_000, "", "late\n"));
    io.push_transcript(Transcript::simple(&["build", "b"], "", "", 0).chunk(1_000, "", "done\n"));
    let mut e = engine();
    let s = settings();
    let (ja, _) = e.submit(&mut io, "/a", &s, command(&["build", "a"], "A")).unwrap();
    let (jq, _) = e.submit(&mut io, "/a", &s, command(&["build", "a2"], "A2")).unwrap();
    let (jb, _) = e.submit(&mut io, "/b", &s, command(&["build", "b"], "B")).unwrap();
    e.tick(&mut io, "/a", &s);
    e.tick(&mut io, "/b", &s);
    let pa = io.live_handles_of("/a");
    let pb = io.live_handles_of("/b");
    assert_eq!((pa.len(), pb.len()), (1, 1));

    let t = e.close_project(&mut io, "/a");
    assert_eq!(io.killed(), pa.as_slice());
    assert!(io.live_handles_of("/a").is_empty());
    assert_eq!(io.live_handles_of("/b"), pb);
    assert_eq!(finished(&t.effects), vec![(ja, false), (jq, false)]);
    assert!(e.project("/a").is_none() && !e.busy("/a"));
    assert_eq!(t.next_tick_ms, None);
    // A late tick of the closed root does nothing.
    assert_eq!(e.tick(&mut io, "/a", &s), Tick::default());

    io.advance(1_000);
    let effects = io.run_until_idle(&mut e, "/b", &s, 10);
    assert_eq!(finished(&effects), vec![(jb, true)]);
    assert_eq!(io.killed(), pa.as_slice());
    assert_clean(&io);
}

#[test]
fn drain_loop_empties_20_mib_lossless_in_at_most_10_ticks() {
    let mut io = FakeIo::new();
    io.set_poll_cost_ms(15);
    let line = "{\"type\":\"RULE\",\"rule\":{\"name\":\"//pkg:target\"}}\n";
    let body = line.repeat(20 * MIB / line.len() + 1);
    io.push_transcript(Transcript::simple(&["query"], &body, "", 0));
    let mut r = run(&["query", "//..."]);
    r.cmd = Cmd::Query;
    r.lossless = Some(128 << 20);
    r.stdout_to_channel = false;
    let (job, log) = ScriptJob::new(vec![r]);
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, job);
    let mut ticks = 0;
    let mut nexts = Vec::new();
    let mut effects = Vec::new();
    loop {
        let t = io.tick(&mut e, ROOT, &s);
        ticks += 1;
        nexts.push(t.next_tick_ms);
        effects.extend(t.effects);
        if t.next_tick_ms.is_none() || ticks > 20 {
            break;
        }
    }
    assert!(ticks <= 10, "{ticks} ticks");
    assert_eq!(log.borrow().stdout_bytes, body.len());
    assert!(body.len() >= 20 * MIB);
    assert_eq!(io.spawned()[0].lossless, Some(128 << 20));
    assert!(nexts.iter().rev().skip(1).all(|n| *n == Some(TICK_PENDING_MS)), "{nexts:?}");
    // The data stream is not echoed to the output channel.
    assert!(outputs(&effects).len() < 1024);
    assert_eq!(finished(&effects).len(), 1);
    assert_clean(&io);
}

#[test]
fn time_slice_bounds_polls_per_tick() {
    let mut io = FakeIo::new();
    io.set_poll_cost_ms(50);
    io.push_transcript(Transcript::simple(&["query"], &"z".repeat(12 * MIB), "", 0));
    let mut r = run(&["query"]);
    r.lossless = Some(64 << 20);
    r.stdout_to_channel = false;
    let (job, log) = ScriptJob::new(vec![r]);
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, job);
    let mut per_tick = Vec::new();
    for _ in 0..10 {
        let before = log.borrow().stdout_bytes;
        let t = io.tick(&mut e, ROOT, &s);
        per_tick.push(log.borrow().stdout_bytes - before);
        if t.next_tick_ms.is_none() {
            break;
        }
    }
    // 200 ms slice / 50 ms per poll = 4 polls = 4 MiB per tick.
    assert!(per_tick.iter().all(|&b| b <= 4 * MIB), "{per_tick:?}");
    assert_eq!(per_tick[0], 4 * MIB);
    assert_eq!(log.borrow().stdout_bytes, 12 * MIB);
}

// ---- runner behaviour ---------------------------------------------------------------------------------------------

#[test]
fn next_tick_requests() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["build"], "", "", 0).chunk(1000, "", "x\n"));
    let mut e = engine();
    let s = settings();
    assert_eq!(e.tick(&mut io, ROOT, &s), Tick::default(), "unknown root");
    let (_, t) = e.submit(&mut io, ROOT, &s, command(&["build"], "b")).unwrap();
    assert_eq!(t.next_tick_ms, Some(TICK_PENDING_MS));
    assert!(io.spawned().is_empty(), "submit never spawns");
    let t = io.tick(&mut e, ROOT, &s);
    assert_eq!(t.next_tick_ms, Some(TICK_RUNNING_MS));
    assert_eq!(io.spawned().len(), 1);
    let t = io.tick(&mut e, ROOT, &s); // t=500: still running
    assert_eq!(t.next_tick_ms, Some(TICK_RUNNING_MS));
    let t = io.tick(&mut e, ROOT, &s); // t=1000: last chunk and exit
    assert_eq!(t.next_tick_ms, None);
    assert!(!e.busy(ROOT));
}

#[test]
fn cancel_running_and_queued_jobs() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["build", "1"], "", "INFO: start\n", 0).chunk(60_000, "", ""));
    io.push_transcript(Transcript::simple(&["build", "3"], "", "", 0));
    let mut e = engine();
    let s = settings();
    let (j1, _) = e.submit(&mut io, ROOT, &s, command(&["build", "1"], "one")).unwrap();
    let (j2, _) = e.submit(&mut io, ROOT, &s, command(&["build", "2"], "two")).unwrap();
    let (j3, _) = e.submit(&mut io, ROOT, &s, command(&["build", "3"], "three")).unwrap();
    io.tick(&mut e, ROOT, &s);
    assert_eq!(e.project(ROOT).unwrap().active_job, Some((j1, crate::JobKind::Command)));
    let pid = io.live_handles()[0];

    let (_, t) = e.submit(&mut io, ROOT, &s, Request::Cancel(j2)).unwrap();
    assert_eq!(finished(&t.effects), vec![(j2, false)]);
    assert!(io.killed().is_empty());

    let (_, t) = e.submit(&mut io, ROOT, &s, Request::Cancel(j1)).unwrap();
    assert_eq!(io.killed(), &[pid]);
    assert!(io.live_handles().is_empty());
    assert_eq!(finished(&t.effects), vec![(j1, false)]);
    assert_eq!(statuses(&t.effects), vec!["Bazel: cancelled"]);
    let tooltip = t.effects.iter().find_map(|e| match e {
        Effect::Status { tooltip, .. } => Some(tooltip.clone()),
        _ => None,
    });
    assert!(tooltip.unwrap().contains("may still finish the cancelled command"));
    assert!(notifications(&t.effects).is_empty(), "a cancel is not a failure");
    assert!(outputs(&t.effects).contains("[gleisdreieck] killed (cancelled)"));
    assert_eq!(t.next_tick_ms, Some(TICK_PENDING_MS), "the third job is still queued");

    assert!(e.submit(&mut io, ROOT, &s, Request::Cancel(999)).is_err());
    assert!(e.submit(&mut io, "/unknown", &s, Request::Cancel(j3)).is_err());
    let effects = io.run_until_idle(&mut e, ROOT, &s, 10);
    assert_eq!(finished(&effects), vec![(j3, true)]);
    assert_clean(&io);
}

#[test]
fn lock_wait_is_a_status_not_a_failure() {
    let mut io = FakeIo::new();
    let waiting =
        "Another command (pid=67908) is running. Waiting for it to complete on the server (server_pid=64956)...\n";
    io.push_transcript(
        Transcript::simple(&["build"], "", waiting, 0)
            .chunk(1500, "", "Analyzing: 3 targets\n")
            .chunk(2000, "", "[1,234 / 5,678] Compiling a.cc\n")
            .chunk(2500, "", "INFO: Build completed successfully\n"),
    );
    let (job, log) = ScriptJob::new(vec![run(&["build", "//..."])]);
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, job);
    let effects = io.run_until_idle(&mut e, ROOT, &s, 20);
    let st = statuses(&effects);
    let wait = st.iter().position(|s| s == "Bazel: waiting for another command").unwrap();
    let analyzing = st.iter().position(|s| s == "Bazel: Analyzing").unwrap();
    let building = st.iter().position(|s| s == "Bazel: Building 1,234/5,678").unwrap();
    assert!(wait < analyzing && analyzing < building, "{st:?}");
    assert!(notifications(&effects).is_empty());
    assert_eq!(finished(&effects).len(), 1);
    assert!(finished(&effects)[0].1);
    assert!(log.borrow().exits[0].waited_for_lock);
}

#[test]
fn progress_uses_run_label_and_handles_split_lines() {
    let mut io = FakeIo::new();
    io.push_transcript(
        Transcript::simple(&["build"], "", "[12 / 4", 0).chunk(100, "", "00] Analy\n").chunk(1000, "", "done\n"),
    );
    let mut r = run(&["build"]);
    r.label = "syncing".into();
    let (job, _) = ScriptJob::new(vec![r]);
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, job);
    let effects = io.run_until_idle(&mut e, ROOT, &s, 10);
    let st = statuses(&effects);
    assert!(st.contains(&"Bazel: syncing".to_string()));
    assert!(st.contains(&"Bazel: syncing 12/400".to_string()), "{st:?}");
}

#[test]
fn bep_is_truncated_polled_every_2s_and_read_after_exit() {
    let mut io = FakeIo::new();
    let mut e = engine();
    let s = settings();
    let h = persist::root_hash(ROOT);
    let bep = names::bep(&h, 0);
    io.write_data(&bep, "STALE CONTENT FROM AN OLD RUN").unwrap();
    io.push_transcript(
        Transcript::simple(&["build"], "", "INFO: start\n", 0)
            .chunk(5000, "", "INFO: done\n")
            .write_from_arg("--build_event_json_file", "{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n"),
    );
    let mut r = run(&["build", "//..."]);
    r.bep = Some(bep.clone());
    let (job, log) = ScriptJob::new(vec![r]);
    e.push_job(ROOT, None, job);

    io.tick(&mut e, ROOT, &s); // t=0: spawn; first poll; BEP not due (2 s)
    assert_eq!(io.data_file(&bep), Some(""), "truncated before the spawn");
    assert_eq!(e.project(ROOT).unwrap().last_bep_dir, FAKE_DATA);
    assert_eq!(log.borrow().bep_args, vec![format!("--build_event_json_file={FAKE_DATA}/{bep}")]);
    io.write_data(&bep, "{\"a\":1}\n").unwrap(); // Bazel writes the first event
    io.tick(&mut e, ROOT, &s); // t=500
    io.tick(&mut e, ROOT, &s); // t=1000
    io.tick(&mut e, ROOT, &s); // t=1500
    assert!(log.borrow().beps.is_empty(), "not before 2 s");
    io.tick(&mut e, ROOT, &s); // t=2000: grew → read
    assert_eq!(log.borrow().beps, vec!["text:8:false"]);
    for _ in 0..4 {
        io.tick(&mut e, ROOT, &s); // t=2500..4000: not grown → no read
    }
    assert_eq!(log.borrow().beps.len(), 1);
    let effects = io.run_until_idle(&mut e, ROOT, &s, 10);
    assert_eq!(log.borrow().beps, vec!["text:8:false", "text:24:true"]);
    assert!(log.borrow().beps.iter().all(|b| !b.contains(":29:")), "never the stale content");
    assert_eq!(finished(&effects).len(), 1);
    assert_clean(&io);
}

#[test]
fn bep_over_16_mib_is_reported_not_read() {
    let mut io = FakeIo::new();
    let mut e = engine();
    let s = settings();
    let bep = names::bep(&persist::root_hash(ROOT), 1);
    io.push_transcript(Transcript::simple(&["build"], "", "x\n", 0).chunk(3000, "", "y\n"));
    let mut r = run(&["build"]);
    r.bep = Some(bep.clone());
    let (job, log) = ScriptJob::new(vec![r]);
    e.push_job(ROOT, None, job);
    io.tick(&mut e, ROOT, &s);
    io.put_data_file(&bep, &"e".repeat(17 * MIB));
    let _ = io.run_until_idle(&mut e, ROOT, &s, 20);
    assert_eq!(log.borrow().beps, vec![format!("too-large:{}", 17 * MIB)]);
}

#[test]
fn bep_missing_after_exit_is_unreadable() {
    let mut io = FakeIo::new();
    let mut e = engine();
    let s = settings();
    let bep = names::bep(&persist::root_hash(ROOT), 2);
    io.push_transcript(Transcript::simple(&["build"], "", "", 0));
    let mut r = run(&["build"]);
    r.bep = Some(bep.clone());
    let (job, log) = ScriptJob::new(vec![r]);
    e.push_job(ROOT, None, job);
    io.tick(&mut e, ROOT, &s);
    assert_eq!(log.borrow().beps, vec!["text:0:true"], "an empty (truncated) file is still delivered");
}

#[test]
fn exit_39_is_retried_once() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["build"], "", "evicted\n", 39));
    io.push_transcript(Transcript::simple(&["build"], "", "ok\n", 0));
    let (job, log) = ScriptJob::new(vec![run(&["build", "//a"])]);
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, job);
    let effects = io.run_until_idle(&mut e, ROOT, &s, 10);
    assert_eq!(io.spawned().len(), 2);
    assert_eq!(io.spawned()[0].args, io.spawned()[1].args);
    assert_eq!(log.borrow().retries, 1);
    assert_eq!(log.borrow().exits.len(), 1);
    assert_eq!(log.borrow().exits[0].status, BazelStatus::Success);
    assert!(outputs(&effects).contains("retrying once"));
    assert_eq!(finished(&effects), vec![(1, true)]);
    assert_clean(&io);

    // A second 39 is final.
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["build"], "", "", 39));
    io.push_transcript(Transcript::simple(&["build"], "", "", 39));
    io.push_transcript(Transcript::simple(&["build"], "", "", 0));
    let (job, log) = ScriptJob::new(vec![run(&["build"])]);
    let mut e = engine();
    e.push_job(ROOT, None, job);
    let effects = io.run_until_idle(&mut e, ROOT, &s, 10);
    assert_eq!(io.spawned().len(), 2);
    assert_eq!(log.borrow().exits[0].status, BazelStatus::RemoteCacheEvicted);
    assert_eq!(finished(&effects), vec![(1, false)]);
    assert_clean(&io);
}

#[test]
fn spawn_refusals_report_and_finish() {
    let s = settings();
    // Program pin changed (Denied) → cannot start + Grant access.
    let mut io = FakeIo::new();
    io.fail_next_spawn(IoError::Denied("process:bazel: `bazel` changed since it was approved".into()));
    let mut e = engine();
    let (id, _) = e.submit(&mut io, ROOT, &s, command(&["info"], "info")).unwrap();
    let effects = io.run_until_idle(&mut e, ROOT, &s, 5);
    assert_eq!(finished(&effects), vec![(id, false)]);
    assert_eq!(statuses(&effects).last().unwrap(), "Bazel: cannot start");
    let Some(Effect::Notify { level, actions, body, .. }) = effects.iter().find(|e| matches!(e, Effect::Notify { .. }))
    else {
        panic!("no notification")
    };
    assert_eq!(*level, Level::Error);
    assert!(body.contains("changed since it was approved"));
    assert_eq!(actions[0].command, "open-permissions");
    assert!(io.live_handles().is_empty());

    // Restricted Mode surfacing from `start` → restricted status, one warning.
    let mut io = FakeIo::new();
    let mut e = engine();
    e.submit(&mut io, ROOT, &s, command(&["info"], "info")).unwrap();
    io.set_trusted(ROOT, false);
    let effects = io.run_until_idle(&mut e, ROOT, &s, 5);
    assert_eq!(statuses(&effects).last().unwrap(), "Bazel: restricted mode");
    assert_eq!(notifications(&effects), vec!["Trust the project to run Bazel"]);

    // No transcript (any other host failure) → cannot start + Show log.
    let mut io = FakeIo::new();
    let mut e = engine();
    e.submit(&mut io, ROOT, &s, command(&["info"], "info")).unwrap();
    let effects = io.run_until_idle(&mut e, ROOT, &s, 5);
    assert_eq!(notifications(&effects), vec!["Bazel cannot start"]);
    assert_eq!(io.unmatched().len(), 1);
}

#[test]
fn argv_limits_are_checked_before_spawning() {
    let mut io = FakeIo::new();
    let mut e = engine();
    let s = settings();
    let many: Vec<String> = (0..300).map(|i| format!("//t:{i}")).collect();
    let mut args = vec!["build"];
    args.extend(many.iter().map(String::as_str));
    e.submit(&mut io, ROOT, &s, command(&args, "many")).unwrap();
    let long = "x".repeat(5000);
    e.submit(&mut io, ROOT, &s, command(&["build", &long], "long")).unwrap();
    let effects = io.run_until_idle(&mut e, ROOT, &s, 5);
    assert_eq!(finished(&effects).iter().filter(|f| !f.1).count(), 2);
    assert!(io.spawned().is_empty());

    // A lossless cap above the host's 128 MiB is clamped.
    io.push_transcript(Transcript::simple(&["query"], "", "", 0));
    let mut r = run(&["query"]);
    r.lossless = Some(u32::MAX);
    let (job, _) = ScriptJob::new(vec![r]);
    e.push_job(ROOT, None, job);
    io.run_until_idle(&mut e, ROOT, &s, 5);
    assert_eq!(io.spawned()[0].lossless, Some(128 << 20));
    assert_clean(&io);
}

#[test]
fn poll_failure_kills_and_releases() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["query"], &"q".repeat(2 * MIB), "", 0));
    let mut r = run(&["query"]);
    r.lossless = Some(MIB as u32);
    let (job, log) = ScriptJob::new(vec![r]);
    let mut e = engine();
    let s = settings();
    let id = e.push_job(ROOT, None, job);
    let effects = io.run_until_idle(&mut e, ROOT, &s, 5);
    assert_eq!(finished(&effects), vec![(id, false)]);
    assert!(matches!(&log.borrow().aborts[..], [Abort::PollFailed(IoError::Failed(m))] if m.contains("exceeded")));
    assert_eq!(notifications(&effects), vec!["Script failed"]);
    assert_eq!(io.killed().len(), 1);
    assert_clean(&io);
}

#[test]
fn cpu_steps_yield_between_ticks() {
    let mut io = FakeIo::new();
    let (mut job, _) = ScriptJob::new(Vec::new());
    job.yields = 3;
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, job);
    let mut nexts = Vec::new();
    for _ in 0..10 {
        let t = io.tick(&mut e, ROOT, &s);
        nexts.push(t.next_tick_ms);
        if t.next_tick_ms.is_none() {
            break;
        }
    }
    assert_eq!(nexts, vec![Some(250), Some(250), Some(250), None]);
}

// ---- submit -------------------------------------------------------------------------------------------------------

#[test]
fn submit_refusals_and_dedupe() {
    let mut io = FakeIo::new();
    let mut e = engine();
    let s = settings();
    io.set_trusted(ROOT, false);
    assert!(e.submit(&mut io, ROOT, &s, command(&["info"], "i")).unwrap_err().contains("Restricted"));
    io.set_trusted(ROOT, true);
    io.revoke("process:bazel");
    assert!(e.submit(&mut io, ROOT, &s, command(&["info"], "i")).unwrap_err().contains("process:bazel"));
    io.grant("process:bazelisk");
    let (a, _) = e.submit(&mut io, ROOT, &s, command(&["info"], "i")).unwrap();
    let (b, _) = e.submit(&mut io, ROOT, &s, command(&["info"], "i")).unwrap();
    assert_eq!(a, b, "identical queued request is coalesced");
    let (c, _) = e.submit(&mut io, ROOT, &s, command(&["info", "release"], "i")).unwrap();
    assert_ne!(a, c);
    assert!(e.submit(&mut io, ROOT, &s, command(&[], "empty")).is_err());
    // WP11c: a build without targets is refused (model requests are accepted, see `model_write`).
    let empty_build = Request::Build { patterns: vec![" ".into()], title: "b".into() };
    assert!(e.submit(&mut io, ROOT, &s, empty_build).unwrap_err().contains("no target"));
    // The program follows the setting: bazelisk only.
    io.push_transcript(Transcript::simple(&["info"], "", "", 0));
    let _ = io.tick(&mut e, ROOT, &s);
    assert_eq!(io.spawned()[0].program, "bazelisk");
}

#[test]
fn notifications_rate_limited_per_title_and_root() {
    let mut io = FakeIo::new();
    for _ in 0..3 {
        io.push_transcript(Transcript::simple(&["build"], "", "", 1));
    }
    let mut e = engine();
    let s = settings();
    let mut all = Vec::new();
    e.submit(&mut io, ROOT, &s, command(&["build", "1"], "Build")).unwrap();
    all.extend(io.run_until_idle(&mut e, ROOT, &s, 5));
    e.submit(&mut io, ROOT, &s, command(&["build", "2"], "Build")).unwrap();
    all.extend(io.run_until_idle(&mut e, ROOT, &s, 5));
    assert_eq!(notifications(&all).len(), 1, "same title within 60 s");
    io.advance(60_000);
    e.submit(&mut io, ROOT, &s, command(&["build", "3"], "Build")).unwrap();
    all.extend(io.run_until_idle(&mut e, ROOT, &s, 5));
    assert_eq!(notifications(&all).len(), 2);
    assert_eq!(finished(&all).len(), 3);
}

// ---- meta, preload, recovery ----------------------------------------------------------------------------------------

fn stored_meta(io: &FakeIo) -> Option<Meta> {
    io.storage_value(&keys::meta(&persist::root_hash(ROOT))).and_then(|t| Meta::parse(ROOT, t))
}

#[test]
fn tracked_job_marks_meta_while_running() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["build"], "", "", 0).chunk(1000, "", ""));
    let (mut job, _) = ScriptJob::new(vec![run(&["build"])]);
    job.tracked = true;
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, job);
    io.tick(&mut e, ROOT, &s);
    let m = stored_meta(&io).unwrap();
    assert_eq!(m.job_in_progress.as_ref().unwrap().kind, "Sync");
    assert_eq!(m.job_in_progress.as_ref().unwrap().title, "Script");
    io.run_until_idle(&mut e, ROOT, &s, 10);
    assert!(stored_meta(&io).unwrap().job_in_progress.is_none());

    // Cancel clears the marker; close keeps it (interrupted).
    for (close, kept) in [(false, false), (true, true)] {
        let mut io = FakeIo::new();
        io.push_transcript(Transcript::simple(&["build"], "", "", 0).chunk(9000, "", ""));
        let (mut job, log) = ScriptJob::new(vec![run(&["build"])]);
        job.tracked = true;
        let mut e = engine();
        let id = e.push_job(ROOT, None, job);
        io.tick(&mut e, ROOT, &s);
        if close {
            e.close_project(&mut io, ROOT);
            assert_eq!(log.borrow().aborts, vec![Abort::Closed]);
        } else {
            e.submit(&mut io, ROOT, &s, Request::Cancel(id)).unwrap();
            assert_eq!(log.borrow().aborts, vec![Abort::Cancelled]);
        }
        assert_eq!(stored_meta(&io).unwrap().job_in_progress.is_some(), kept);
        assert_clean(&io);
    }
}

#[test]
fn interrupted_job_is_recovered_once() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["build"], "", "", 0).chunk(60_000, "", ""));
    let (mut job, _) = ScriptJob::new(vec![run(&["build"])]);
    job.tracked = true;
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, job);
    io.tick(&mut e, ROOT, &s);
    drop(e); // the instance dies (trap/rebuild): the marker stays

    let mut e = engine();
    assert!(e.preload(&mut io, ROOT, 200));
    let t = e.recover(&mut io, ROOT);
    assert_eq!(notifications(&t.effects), vec!["The last Bazel sync was interrupted"]);
    let Some(Effect::Notify { actions, level, .. }) = t.effects.first() else { panic!() };
    assert_eq!((*level, actions[0].command.as_str()), (Level::Warning, "sync"));
    assert_eq!(statuses(&t.effects), vec!["Bazel: out of date"]);
    assert_eq!(e.project(ROOT).unwrap().status, SyncStatus::OutOfDate);
    assert!(stored_meta(&io).unwrap().job_in_progress.is_none());
    assert_eq!(e.recover(&mut io, ROOT), Tick::default(), "once per session");
    // A new session without the marker reports nothing.
    let mut e = engine();
    assert!(e.recover(&mut io, ROOT).effects.is_empty());
}

fn synced_meta(io: &mut FakeIo, shards: u32, write_shards: u32, outcome: gd_sync::snapshot::Outcome) {
    let h = persist::root_hash(ROOT);
    let mut m = Meta::new(ROOT);
    m.last_sync_ms = Some(1_000);
    m.outcome = Some(outcome);
    m.snapshot_version = gd_sync::snapshot::SNAPSHOT_VERSION;
    m.snapshot_shards = shards;
    m.save(io).unwrap();
    for n in 0..write_shards {
        io.write_data(&names::snap(&h, n), "{}").unwrap();
    }
}

fn sample_index() -> String {
    r#"{"targets":[{"label":"//lib:upper","kind":"genrule","is_test":false,"is_executable":false,"tags":[],
        "langs":[],"srcs":["lib/a.txt"],"main_class":null,"test_class":null,"main_file":null,
        "build_file":"lib/BUILD.bazel","build_line":3,"external":false,"source":"Query"}]}"#
        .to_string()
}

#[test]
fn preload_loads_meta_and_index() {
    let mut io = FakeIo::new();
    synced_meta(&mut io, 2, 2, gd_sync::snapshot::Outcome::Partial { errors: 1 });
    io.write_data(&names::index(&persist::root_hash(ROOT)), &sample_index()).unwrap();
    let mut e = engine();
    assert!(e.preload(&mut io, ROOT, 200));
    let p = e.project(ROOT).unwrap();
    assert_eq!(p.status, SyncStatus::Synced { at_ms: 1_000, partial: true });
    assert_eq!(p.index.targets.len(), 1);
    assert_eq!(p.index.targets[0].label, "//lib:upper");
    assert!(io.spawned().is_empty(), "spawn-free");
    assert!(e.preload(&mut io, ROOT, 200), "idempotent");
}

#[test]
fn preload_is_time_sliced() {
    let mut io = FakeIo::new();
    synced_meta(&mut io, 1, 1, gd_sync::snapshot::Outcome::Complete);
    io.write_data(&names::index(&persist::root_hash(ROOT)), &sample_index()).unwrap();
    let mut e = engine();
    assert!(!e.preload(&mut io, ROOT, 0), "meta slice only");
    assert_eq!(e.project(ROOT).unwrap().status, SyncStatus::NeverSynced);
    assert!(e.preload(&mut io, ROOT, 0));
    assert_eq!(e.project(ROOT).unwrap().status, SyncStatus::Synced { at_ms: 1_000, partial: false });
}

#[test]
fn preload_rejects_inconsistent_snapshots() {
    // Shard count does not match the files.
    let mut io = FakeIo::new();
    synced_meta(&mut io, 2, 1, gd_sync::snapshot::Outcome::Complete);
    io.write_data(&names::index(&persist::root_hash(ROOT)), &sample_index()).unwrap();
    let mut e = engine();
    assert!(e.preload(&mut io, ROOT, 200));
    assert_eq!(e.project(ROOT).unwrap().status, SyncStatus::NeverSynced);
    assert!(e.project(ROOT).unwrap().index.targets.is_empty());

    // Old snapshot version.
    let mut io = FakeIo::new();
    synced_meta(&mut io, 1, 1, gd_sync::snapshot::Outcome::Complete);
    let mut m = stored_meta(&io).unwrap();
    m.snapshot_version = 1;
    m.save(&mut io).unwrap();
    let mut e = engine();
    e.preload(&mut io, ROOT, 200);
    assert_eq!(e.project(ROOT).unwrap().status, SyncStatus::NeverSynced);

    // Missing or corrupt index.
    for index in [None, Some("{corrupt")] {
        let mut io = FakeIo::new();
        synced_meta(&mut io, 1, 1, gd_sync::snapshot::Outcome::Complete);
        if let Some(t) = index {
            io.write_data(&names::index(&persist::root_hash(ROOT)), t).unwrap();
        }
        let mut e = engine();
        e.preload(&mut io, ROOT, 200);
        assert_eq!(e.project(ROOT).unwrap().status, SyncStatus::NeverSynced);
    }

    // Corrupt meta.
    let mut io = FakeIo::new();
    io.storage_set(&keys::meta(&persist::root_hash(ROOT)), "garbage").unwrap();
    let mut e = engine();
    assert!(e.preload(&mut io, ROOT, 200));
    assert_eq!(e.project(ROOT).unwrap().status, SyncStatus::NeverSynced);
}

// ---- open / files changed -----------------------------------------------------------------------------------------

#[test]
fn open_not_bazel_does_nothing() {
    let mut io = FakeIo::new();
    io.add_project_file(ROOT, "README.md", "");
    let mut e = engine();
    let t = e.open_project(&mut io, ROOT, &settings());
    assert_eq!(t, Tick::default());
}

#[test]
fn golden_open_without_program_grant() {
    let mut io = FakeIo::new();
    io.add_project_file(ROOT, "MODULE.bazel", "");
    io.revoke("process:bazel");
    let mut e = engine();
    let s = settings();
    let t = e.open_project(&mut io, ROOT, &s);
    assert_eq!(t.next_tick_ms, None);
    gd_core::golden::assert_golden("tests/golden/open_no_permission.jsonl", &jsonl(&t.effects));
    // Re-adoption does not repeat the notification.
    let again = e.open_project(&mut io, ROOT, &s);
    assert!(notifications(&again.effects).is_empty());
    assert!(io.spawned().is_empty());
}

#[test]
fn open_untrusted_reports_restricted_mode() {
    let mut io = FakeIo::new();
    io.add_project_file(ROOT, "WORKSPACE", "");
    io.set_trusted(ROOT, false);
    let mut e = engine();
    let t = e.open_project(&mut io, ROOT, &settings());
    assert_eq!(statuses(&t.effects), vec!["Bazel: restricted mode"]);
    assert_eq!(notifications(&t.effects), vec!["Trust the project to run Bazel"]);
}

#[test]
fn open_granted_first_open_requests_sync() {
    let mut io = FakeIo::new();
    io.add_project_file(ROOT, "lib/BUILD.bazel", "");
    io.add_project_file(ROOT, "BUILD.bazel", "");
    let mut e = engine();
    let t = e.open_project(&mut io, ROOT, &settings());
    assert_eq!(statuses(&t.effects), vec!["Bazel: not synced"]);
    assert!(notifications(&t.effects).is_empty());
    assert_eq!(e.projects.get(ROOT).unwrap().detection, Detection::MaybeInside);
    // WP11b: the first open queues the quick sync and then the full sync.
    assert!(!outputs(&t.effects).contains("automatic sync not started"));
    assert_eq!(e.projects.get(ROOT).unwrap().queue.len(), 2);

    let mut never = settings();
    never.sync_on_open = "never".into();
    let mut e = engine();
    let t = e.open_project(&mut io, ROOT, &never);
    assert!(outputs(&t.effects).is_empty());
}

#[test]
fn open_synced_project_shows_age_and_recovers() {
    let mut io = FakeIo::new();
    io.add_project_file(ROOT, "MODULE.bazel", "");
    synced_meta(&mut io, 1, 1, gd_sync::snapshot::Outcome::Complete);
    let mut m = stored_meta(&io).unwrap();
    m.job_in_progress = Some(JobMarker { kind: "Sync".into(), title: "Sync".into(), started_ms: 0 });
    m.save(&mut io).unwrap();
    io.write_data(&names::index(&persist::root_hash(ROOT)), &sample_index()).unwrap();
    io.advance(301_000);
    let mut e = engine();
    let t = e.open_project(&mut io, ROOT, &settings());
    let st: Vec<(String, String)> = t
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Status { text, tooltip, .. } => Some((text.clone(), tooltip.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(st[0], ("Bazel: synced".to_string(), "Last sync 5 min ago".to_string()));
    assert_eq!(st[1].0, "Bazel: out of date");
    assert_eq!(notifications(&t.effects), vec!["The last Bazel sync was interrupted"]);
}

/// A synced project whose last sync was interrupted (`meta.job_in_progress` set).
fn interrupted_project(io: &mut FakeIo, outcome: gd_sync::snapshot::Outcome) {
    io.add_project_file(ROOT, "MODULE.bazel", "");
    synced_meta(io, 1, 1, outcome);
    let mut m = stored_meta(io).unwrap();
    m.job_in_progress = Some(JobMarker { kind: "Sync".into(), title: "Sync".into(), started_ms: 0 });
    m.save(io).unwrap();
    io.write_data(&names::index(&persist::root_hash(ROOT)), &sample_index()).unwrap();
}

fn nothing_started(e: &Engine) -> bool {
    let p = e.projects.get(ROOT).unwrap();
    p.queue.is_empty() && p.active.is_none()
}

/// Review finding (engine-host): recovery set "out of date", so `ifNeeded` then started a full sync by itself and the
/// notification's [Sync] queued a second one. Now `ifNeeded` only notifies; `always` still syncs.
#[test]
fn interrupted_sync_is_offered_not_started() {
    use gd_sync::snapshot::Outcome;
    for outcome in [Outcome::Complete, Outcome::Partial { errors: 1 }] {
        // Adoption without an earlier `recover` (open_project recovers).
        let mut io = FakeIo::new();
        interrupted_project(&mut io, outcome.clone());
        let mut e = engine();
        let t = e.open_project(&mut io, ROOT, &settings());
        assert_eq!(notifications(&t.effects), vec!["The last Bazel sync was interrupted"]);
        assert!(nothing_started(&e), "{outcome:?}: no automatic job");
        assert_eq!(e.project(ROOT).unwrap().status, SyncStatus::OutOfDate);
        assert_eq!(t.next_tick_ms, None);

        // Warm-up recovers first (§3.6), adoption follows.
        let mut io = FakeIo::new();
        interrupted_project(&mut io, outcome.clone());
        let mut e = engine();
        assert!(e.preload(&mut io, ROOT, 200));
        assert_eq!(notifications(&e.recover(&mut io, ROOT).effects), vec!["The last Bazel sync was interrupted"]);
        let t = e.open_project(&mut io, ROOT, &settings());
        assert!(notifications(&t.effects).is_empty());
        assert!(nothing_started(&e), "{outcome:?}: no automatic job after warm-up recovery");
    }
    // `always` keeps its meaning.
    let mut io = FakeIo::new();
    interrupted_project(&mut io, Outcome::Complete);
    let mut always = settings();
    always.sync_on_open = "always".into();
    let mut e = engine();
    e.open_project(&mut io, ROOT, &always);
    let p = e.projects.get(ROOT).unwrap();
    assert_eq!(
        p.queue.iter().filter_map(|q| q.request.clone()).collect::<Vec<_>>(),
        vec![Request::Sync { build: false }]
    );
}

/// Review finding (engine-host): after an idle reclaim or a plugin restart the next event creates a new instance,
/// whose adoption repeated the open logic (syncOnOpen, once-per-session notifications). With a host-session token the
/// engine runs it once per root and session.
#[test]
fn readoption_in_the_same_host_session_skips_the_open_logic() {
    use gd_sync::snapshot::Outcome;
    let mut io = FakeIo::new();
    io.add_project_file(ROOT, "MODULE.bazel", "");
    synced_meta(&mut io, 1, 1, Outcome::Partial { errors: 1 });
    io.write_data(&names::index(&persist::root_hash(ROOT)), &sample_index()).unwrap();
    let instance = |token: Option<&str>| {
        let mut e = engine();
        e.set_host_session(token);
        e
    };
    let queued = |e: &Engine| e.projects.get(ROOT).unwrap().queue.len();

    let mut e = instance(Some("run-1"));
    e.open_project(&mut io, ROOT, &settings());
    assert_eq!(queued(&e), 1, "ifNeeded after a partial sync: full sync on open");
    assert_eq!(stored_meta(&io).unwrap().session.as_deref(), Some("run-1"));
    drop(e); // idle reclaim

    let mut e = instance(Some("run-1"));
    let t = e.open_project(&mut io, ROOT, &settings());
    assert_eq!(queued(&e), 0, "same host session: not opened again");
    assert_eq!(statuses(&t.effects), vec!["Bazel: synced (partial)"]);

    // Once-per-session notifications survive the instance as well.
    io.revoke("process:bazel");
    let mut e = instance(Some("run-2"));
    let t = e.open_project(&mut io, ROOT, &settings());
    assert_eq!(notifications(&t.effects), vec!["Bazel workspace detected"]);
    drop(e);
    let mut e = instance(Some("run-2"));
    assert!(notifications(&e.open_project(&mut io, ROOT, &settings()).effects).is_empty());
    io.grant("process:bazel");

    // A new host session (IDE restart) opens the project again; so does an engine without a token.
    let mut e = instance(Some("run-3"));
    e.open_project(&mut io, ROOT, &settings());
    assert_eq!(queued(&e), 1);
    let mut e = instance(None);
    e.open_project(&mut io, ROOT, &settings());
    assert_eq!(queued(&e), 1);
}

/// Review finding (engine-host): a submitted sync was de-duplicated only against queued jobs, not the running one.
#[test]
fn submitting_the_running_sync_again_returns_it() {
    let mut io = FakeIo::new();
    io.add_project_file(ROOT, "MODULE.bazel", "");
    io.push_transcript(Transcript::simple(&["info"], "", "", 0).chunk(60_000, "", ""));
    let mut e = engine();
    let s = settings();
    let (id, _) = e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    io.tick(&mut e, ROOT, &s);
    assert_eq!(e.projects.get(ROOT).unwrap().active.as_ref().map(|a| a.id), Some(id));
    let (again, _) = e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    assert_eq!(again, id);
    assert!(e.projects.get(ROOT).unwrap().queue.is_empty());
    // A different request still queues.
    let (other, _) = e.submit(&mut io, ROOT, &s, Request::Sync { build: true }).unwrap();
    assert_ne!(other, id);
    assert_eq!(e.projects.get(ROOT).unwrap().queue.len(), 1);
    e.close_project(&mut io, ROOT);
}

#[test]
fn files_changed_marks_out_of_date() {
    let mut io = FakeIo::new();
    synced_meta(&mut io, 1, 1, gd_sync::snapshot::Outcome::Complete);
    io.write_data(&names::index(&persist::root_hash(ROOT)), &sample_index()).unwrap();
    let mut e = engine();
    let s = settings();
    e.preload(&mut io, ROOT, 200);
    let t = e.files_changed(&mut io, ROOT, &s, &[format!("{ROOT}/.bazelbsp/aspect.bzl")]);
    assert!(t.effects.is_empty());
    let t = e.files_changed(&mut io, ROOT, &s, &["/elsewhere/BUILD".to_string()]);
    assert!(t.effects.is_empty());
    let t = e.files_changed(&mut io, ROOT, &s, &[format!("{ROOT}/lib/BUILD.bazel")]);
    assert_eq!(statuses(&t.effects), vec!["Bazel: out of date"]);
    assert_eq!(e.project(ROOT).unwrap().status, SyncStatus::OutOfDate);
    assert!(e.files_changed(&mut io, "/unknown", &s, &[]).effects.is_empty());
}

// ---- helpers ------------------------------------------------------------------------------------------------------

#[test]
fn formatting_helpers() {
    assert_eq!(group_thousands(0), "0");
    assert_eq!(group_thousands(999), "999");
    assert_eq!(group_thousands(1_234), "1,234");
    assert_eq!(group_thousands(1_234_567), "1,234,567");
    assert_eq!(fmt_duration(850), "850 ms");
    assert_eq!(fmt_duration(1_540), "1.5 s");
    assert_eq!(fmt_duration(125_000), "2 min 5 s");
    assert_eq!(age(10_000, 5_000), "just now");
    assert_eq!(age(400_000, 0), "6 min ago");
    assert_eq!(age(7_200_000, 0), "2 h ago");
    assert_eq!(age(200_000_000, 0), "2 d ago");
    assert_eq!(age(0, 5), "just now");
    let args: Vec<String> = ["query", "kind(\"x\", //...)", "it's", ""].iter().map(|s| s.to_string()).collect();
    assert_eq!(render_argv("bazel", &args), r#"bazel query 'kind("x", //...)' 'it'\''s' ''"#);
    assert_eq!(truncate("äöü", 3), "ä…");
    assert_eq!(truncate("abc", 3), "abc");
}

#[test]
fn defaults_and_state() {
    let s = Settings::default();
    assert_eq!(
        (s.program.as_str(), s.sync_on_open.as_str(), s.info_source.as_str(), s.build_on_sync),
        ("auto", "ifNeeded", "auto", false)
    );
    assert_eq!(
        (s.auto_sync.as_str(), s.write_eclipse, s.write_pyright, s.test_output.as_str()),
        ("notify", true, true, "all")
    );
    assert_eq!((s.extra_flags.len(), s.java_debug_port, s.max_run_configs, s.file_notes), (0, 5005, 300, true));
    let p = ProjectState::new("/r");
    assert_eq!(p.status, SyncStatus::NeverSynced);
    assert_eq!(p.repo_mapping.mode, gd_label::RepoMode::Unknown);
    assert_eq!(SyncStatus::Failed("x".into()).status_text(), "Bazel: sync failed");
    assert_eq!(crate::JobKind::PartialSync.name(), "PartialSync");
    assert!(Engine::new().project("/r").is_none());
    assert!(!Engine::new().busy("/r"));
}

#[test]
fn run_files_are_written_before_spawn_and_build_channel_is_used() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["build"], "", "INFO: building\n", 0));
    let h = persist::root_hash(ROOT);
    let mut r = run(&["build", &format!("--target_pattern_file={FAKE_DATA}/{}", names::targets(&h))]);
    r.files = vec![(names::targets(&h), "//a:b\n//c:d\n".to_string())];
    r.channel = super::job::CHANNEL_BUILD;
    let (job, _) = ScriptJob::new(vec![r]);
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, job);
    let effects = io.run_until_idle(&mut e, ROOT, &s, 5);
    assert_eq!(io.data_file(&names::targets(&h)), Some("//a:b\n//c:d\n"));
    let pos_write = io.write_log().iter().position(|(_, n)| *n == names::targets(&h)).unwrap();
    assert_eq!(pos_write, 0, "written before anything else");
    let per_channel = |ch: &str| -> String {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Output { channel, text } if *channel == ch => Some(text.as_str()),
                _ => None,
            })
            .collect()
    };
    let build = per_channel("Bazel Build");
    let bazel = per_channel("Bazel");
    assert!(build.contains("[gleisdreieck] $ bazel build") && build.contains("INFO: building"));
    assert!(bazel.contains("[gleisdreieck] $ bazel build") && bazel.contains("[gleisdreieck] exit 0"));
    assert!(!bazel.contains("INFO: building"), "process output goes to the job's channel only");
    assert_eq!(super::job::channel_of("Bazel Build"), "Bazel Build");
    assert_eq!(super::job::channel_of("anything"), "Bazel");
}

/// A job exercising the `JobCx` helpers.
#[derive(Debug, Default)]
struct CxJob {
    beps: Vec<String>,
}

impl Job for CxJob {
    fn kind(&self) -> crate::JobKind {
        crate::JobKind::ModelWrite
    }
    fn title(&self) -> String {
        "Helpers".into()
    }
    fn step(&mut self, cx: &mut JobCx<'_>) -> Step {
        for _ in 0..5 {
            let b = cx.next_bep_name();
            self.beps.push(b);
        }
        assert_eq!(self.beps[0], names::bep(cx.h, 0));
        assert_eq!(self.beps[4], names::bep(cx.h, 0), "round-robin over 4 slots");
        assert_eq!(cx.data_path("x.json").unwrap(), format!("{FAKE_DATA}/x.json"));
        cx.notify_once("k", Level::Info, "Once", "b", Vec::new());
        cx.notify_once("k", Level::Info, "Once", "b", Vec::new());
        cx.output(super::job::CHANNEL_BAZEL, "");
        cx.output(super::job::CHANNEL_BAZEL, "hello\n");
        cx.status("Bazel: custom", "t");
        cx.status("Bazel: custom", "t");
        cx.meta.onboarding.insert("helper".into(), true);
        cx.save_meta().unwrap();
        cx.state.status = SyncStatus::Failed("boom".into());
        cx.emit(Effect::IndexChanged { root: cx.root.to_string() });
        assert_eq!(cx.now(), 0);
        assert_eq!(cx.settings.program, "auto");
        assert!(cx.job > 0);
        Step::Done(JobEnd { ok: true, status: Some(("Bazel: done".into(), "tip".into())) })
    }
}

#[test]
fn job_context_helpers() {
    let mut io = FakeIo::new();
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, Box::new(CxJob::default()));
    let t = e.tick(&mut io, ROOT, &s);
    assert_eq!(notifications(&t.effects), vec!["Once"]);
    assert_eq!(statuses(&t.effects), vec!["Bazel: running", "Bazel: custom", "Bazel: done"]);
    assert_eq!(outputs(&t.effects), "hello\n");
    assert!(t.effects.iter().any(|e| matches!(e, Effect::IndexChanged { .. })));
    assert_eq!(stored_meta(&io).unwrap().onboarding.get("helper"), Some(&true));
    assert_eq!(e.project(ROOT).unwrap().status, SyncStatus::Failed("boom".into()));
    assert_eq!(t.next_tick_ms, None);
}

/// A job that starts before the warm-up preload (or `open_project`) ran must not save — and thereby overwrite — a meta
/// record that was never loaded: the committed sync, `written` ownership hashes and onboarding flags survive.
#[test]
fn first_job_without_preload_keeps_the_stored_meta() {
    let mut io = FakeIo::new();
    synced_meta(&mut io, 1, 1, gd_sync::snapshot::Outcome::Complete);
    io.write_data(&names::index(&persist::root_hash(ROOT)), &sample_index()).unwrap();
    let mut stored = stored_meta(&io).unwrap();
    stored.written.insert(".classpath".into(), "00ff".into());
    stored.onboarding.insert("first-sync".into(), true);
    stored.save(&mut io).unwrap();

    io.push_transcript(Transcript::simple(&["build"], "", "", 0).chunk(1000, "", ""));
    let (mut job, _) = ScriptJob::new(vec![run(&["build"])]);
    job.tracked = true;
    let mut e = engine();
    let s = settings();
    e.push_job(ROOT, None, job);
    io.tick(&mut e, ROOT, &s);
    let during = stored_meta(&io).unwrap();
    assert!(during.job_in_progress.is_some());
    assert_eq!(during.last_sync_ms, Some(1_000));
    assert_eq!(during.written, stored.written);
    assert_eq!(during.onboarding, stored.onboarding);
    io.run_until_idle(&mut e, ROOT, &s, 10);
    assert_eq!(stored_meta(&io).unwrap(), stored, "only the job marker came and went");
    assert_eq!(e.project(ROOT).unwrap().index.targets.len(), 1);
}

/// The golden command scenario with the real gd-bep progress/phase parsers and `TargetIndex::finish` (gd-bazel-cli's
/// program choice and exit table are still stubs, so those stay the test stand-ins).
#[test]
fn real_parser_hooks_drive_the_status() {
    let hooks = Hooks {
        progress: gd_bep::progress::parse_line,
        phase: gd_bep::progress::phase,
        finish_index: gd_index::TargetIndex::finish,
        ..TEST
    };
    let mut io = FakeIo::from_transcripts(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/command/transcripts"));
    let mut e = Engine::with_hooks(hooks);
    let s = settings();
    let (id, t) = e.submit(&mut io, ROOT, &s, command(&["query", "kind(\"genrule\", //...)"], "bazel query")).unwrap();
    let mut effects = t.effects;
    effects.extend(io.run_until_idle(&mut e, ROOT, &s, 20));
    assert_eq!(finished(&effects), vec![(id, true)]);
    assert_eq!(jsonl(&effects), std::fs::read_to_string("tests/golden/command_trivial.jsonl").unwrap());

    io.push_transcript(
        Transcript::simple(&["build"], "", "(12:00:01) Analyzing: 3 targets\n", 0)
            .chunk(500, "", "(12:00:02) [1,234 / 5,678] Testing //t:x; 1s\n")
            .chunk(500, "", "INFO: Build completed successfully\n"),
    );
    let (job, _) = ScriptJob::new(vec![run(&["build"])]);
    e.push_job(ROOT, None, job);
    let st = statuses(&io.run_until_idle(&mut e, ROOT, &s, 10));
    assert!(st.contains(&"Bazel: Analyzing".to_string()), "{st:?}");
    assert!(st.contains(&"Bazel: Testing 1,234/5,678".to_string()), "{st:?}");

    io.write_data(&names::index(&persist::root_hash("/r")), &sample_index()).unwrap();
    let mut m = Meta::new("/r");
    m.last_sync_ms = Some(1);
    m.snapshot_version = gd_sync::snapshot::SNAPSHOT_VERSION;
    m.save(&mut io).unwrap();
    assert!(e.preload(&mut io, "/r", 200));
    assert_eq!(e.project("/r").unwrap().index.targets.len(), 1);
}

#[test]
fn notification_rate_limit_entries_expire() {
    let mut io = FakeIo::new();
    let mut e = engine();
    e.preload(&mut io, ROOT, 200);
    for n in 0..50 {
        let n = job::notify(ROOT, Level::Info, &format!("t{n}"), "", Vec::new());
        assert_eq!(e.finish(&mut io, ROOT, vec![n]).effects.len(), 1);
    }
    assert_eq!(e.projects.get(ROOT).unwrap().notified.len(), 50);
    io.advance(NOTIFY_INTERVAL_MS);
    let n = job::notify(ROOT, Level::Info, "t0", "", Vec::new());
    assert_eq!(e.finish(&mut io, ROOT, vec![n]).effects.len(), 1, "shown again after 60 s");
    assert_eq!(e.projects.get(ROOT).unwrap().notified.len(), 1);
}
