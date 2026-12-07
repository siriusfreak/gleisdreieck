//! WP22b acceptance (kind CI, docs/DESIGN-v3-daemon.md §12.1, §16.6-2: run locally) of the Bazel lanes against
//! `fake-bazel` (WP27b): the real scheduler thread, process runner and journal drive the fake client + server (lock,
//! SIGINT → exit 8, exit 9 with `--noblock_for_lock`, two output bases, heap model, "discarding analysis cache").
//! Timing rules are checked at their real values (2 s, 500 ms, 5 s, 250 ms, 5 s park) on the real clock; the pure
//! state machine is checked at the exact thresholds with a manual clock in `src/lanes/tests.rs`.
//!
//! Measured latencies are printed (`--nocapture`) and recorded in docs/reports/wp22b-lanes.md.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // tests

mod real;
mod support;

use gd_bazel_cli::{BazelStatus, Invocation};
use gd_daemon::config::{AllowBazelShutdown, QueryServer};
use gd_daemon::lanes::{After, Audience, Disposition, JobClass, JobSpec, LaneChoice, LaneKind, Prio, ScaledClock};
use gd_daemon::lifecycle::journal;
use gd_proto::{Event, JobKind};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::*;

fn spec(prio: Prio, class: JobClass, lane: LaneChoice) -> JobSpec {
    let mut s = JobSpec::new(JobKind::Index, "test job", prio);
    s.class = class;
    s.lane = lane;
    s.root = Some("/ws".into());
    s
}

/// A slow command (interruptible delay inside the fake server, holding the lock) tagged `tag`.
fn slow(command: &str, tag: &str, ms: u64) -> serde_json::Value {
    json!({"name": tag, "when": {"command": [command], "args_contain": [format!("--tool_tag={tag}")]},
           "then": {"delay_ms": ms, "work": false}})
}

/// Any other query: no output, exit 0 (the tests have no generator data).
fn quick_queries() -> serde_json::Value {
    json!({"name": "quick-query", "when": {"command": ["query"]}, "then": {"work": false}})
}

fn query(tag: &str) -> Vec<String> {
    vec!["query".into(), format!("--tool_tag={tag}"), "//p0/sub:all".into()]
}

fn build(tag: &str) -> Vec<String> {
    vec!["build".into(), format!("--tool_tag={tag}"), "//p0/sub:t0".into()]
}

fn info(tag: &str) -> Vec<String> {
    vec!["info".into(), format!("--tool_tag={tag}"), "release".into()]
}

/// §12.1 WP22b: "P0 starts ≤ 2 s + SIGINT latency behind a P2 T1 shard"; the shard is requeued and resumes after
/// the P0 job and the 2 s quiet period.
#[test]
fn p0_starts_within_2s_plus_sigint_behind_a_p2_t1_shard() {
    let env = FakeEnv::new("p0t1", json!({"rules": [slow("query", "shard", 60_000)], "sigint": {"delay_ms": 200}}));
    let lanes = env.lanes(|_| {});
    let rec = Rec::new();
    let shard = lanes.submit(spec(Prio::P2, JobClass::T1Shard, LaneChoice::Index), rec.body("shard", query("shard")));
    assert!(env.wait_started("shard", 1, Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(300));
    let t0 = Instant::now();
    lanes.submit(spec(Prio::P0, JobClass::Plain, LaneChoice::Main), rec.body("user", info("user")));
    assert!(rec.wait(|r| r.finished("user", 1).is_some(), Duration::from_secs(20)));
    let p0_start = rec.command_at("user", 1).unwrap() - t0;
    let shard_end = rec.finished("shard", 1).unwrap();
    let sigint_latency = rec.finished_at("shard", 1).unwrap() - t0 - Duration::from_secs(2);
    eprintln!("MEASURE p0_behind_t1: P0 started after {p0_start:?} (SIGINT→exit {sigint_latency:?})");
    assert!(p0_start >= Duration::from_secs(2), "{p0_start:?}: the shard gets 2 s");
    assert!(p0_start <= Duration::from_secs(2) + sigint_latency + Duration::from_millis(300), "{p0_start:?}");
    assert!(sigint_latency < Duration::from_secs(2), "{sigint_latency:?}");
    assert_eq!((shard_end.code, shard_end.disposition, shard_end.preempted), (Some(8), Disposition::Requeued, true));
    let log = env.log();
    assert!(log.ends("shard").iter().any(|e| e["interrupted"] == true), "the fake server command was interrupted");
    // Resumed (attempt 2) ≥ 2 s after the P0 job ended.
    assert!(rec.wait(|r| r.command_at("shard", 2).is_some(), Duration::from_secs(10)));
    let quiet = rec.command_at("shard", 2).unwrap() - rec.finished_at("user", 1).unwrap();
    eprintln!("MEASURE p0_behind_t1: shard resumed {quiet:?} after the P0 job");
    assert!(quiet >= Duration::from_secs(2), "{quiet:?}");
    lanes.cancel(shard);
    assert!(lanes.wait_idle(Duration::from_secs(15)));
    assert!(rec.finished("shard", 2).unwrap().cancelled);
}

/// §12.1 WP22b: "P1 preempts a P2 T1 shard after 500 ms".
#[test]
fn p1_preempts_a_p2_t1_shard_after_500ms() {
    let env = FakeEnv::new(
        "p1t1",
        json!({"rules": [slow("query", "shard", 60_000), quick_queries()], "sigint": {"delay_ms": 100}}),
    );
    let lanes = env.lanes(|_| {});
    let rec = Rec::new();
    let shard = lanes.submit(spec(Prio::P2, JobClass::T1Shard, LaneChoice::Index), rec.body("shard", query("shard")));
    assert!(env.wait_started("shard", 1, Duration::from_secs(10)));
    let t0 = Instant::now();
    lanes.submit(spec(Prio::P1, JobClass::Plain, LaneChoice::Index), rec.body("lazy", query("lazy")));
    assert!(rec.wait(|r| r.finished("lazy", 1).is_some(), Duration::from_secs(20)));
    let interrupted = rec.finished_at("shard", 1).unwrap() - t0;
    let p1_start = rec.command_at("lazy", 1).unwrap() - t0;
    assert_eq!(rec.finished("lazy", 1).unwrap().code, Some(0));
    eprintln!("MEASURE p1_preempts_t1: shard ended {interrupted:?}, P1 started {p1_start:?} after the P1 submit");
    assert!(interrupted >= Duration::from_millis(500), "{interrupted:?}");
    assert!(p1_start < Duration::from_millis(500) + Duration::from_secs(2), "{p1_start:?}");
    let end = rec.finished("shard", 1).unwrap();
    assert_eq!((end.disposition, end.status), (Disposition::Requeued, BazelStatus::Cancelled));
    // The P1 job ran on main with --noblock_for_lock.
    let lazy = env.log().starts("lazy");
    assert!(lazy[0]["argv"].as_array().unwrap().iter().any(|a| a == "--noblock_for_lock"));
    lanes.cancel(shard);
    assert!(lanes.wait_idle(Duration::from_secs(15)));
}

/// §12.1 WP22b: "P0 interrupts a T2 shard after 5 s and the shard is requeued at the head".
#[test]
fn p0_interrupts_a_t2_shard_after_5s_and_it_is_requeued_at_the_head() {
    let env = FakeEnv::new(
        "p0t2",
        json!({"rules": [slow("build", "shard-a", 60_000), slow("build", "shard-b", 300)], "sigint": {"delay_ms": 200}}),
    );
    let lanes = env.lanes(|_| {});
    let rec = Rec::new();
    lanes.submit(spec(Prio::P2, JobClass::T2Shard, LaneChoice::Main), rec.body("shard-a", build("shard-a")));
    lanes.submit(spec(Prio::P2, JobClass::T2Shard, LaneChoice::Main), rec.body("shard-b", build("shard-b")));
    assert!(env.wait_started("shard-a", 1, Duration::from_secs(10)));
    // P1 work does not interrupt a T2 shard.
    let t0 = Instant::now();
    lanes.submit(spec(Prio::P0, JobClass::Plain, LaneChoice::Main), rec.body("user", build("user")));
    assert!(rec.wait(|r| r.finished("user", 1).is_some(), Duration::from_secs(30)));
    let shard_end = rec.finished_at("shard-a", 1).unwrap() - t0;
    let p0_start = rec.command_at("user", 1).unwrap() - t0;
    eprintln!("MEASURE p0_behind_t2: shard interrupted after {shard_end:?}, P0 started after {p0_start:?}");
    assert!(shard_end >= Duration::from_secs(5), "{shard_end:?}");
    assert!(p0_start <= Duration::from_secs(5) + Duration::from_secs(2), "≤ 5 s + interrupt: {p0_start:?}");
    assert_eq!(rec.finished("shard-a", 1).unwrap().disposition, Disposition::Requeued);
    // The interrupted shard (attempt 2) runs before shard B.
    assert!(rec.wait(|r| r.command_at("shard-a", 2).is_some(), Duration::from_secs(10)));
    assert!(env.wait_started("shard-a", 2, Duration::from_secs(10)));
    assert!(rec.command_at("shard-b", 1).is_none(), "shard B still waits behind the requeued shard A");
    let order: Vec<String> = env.log().start_tags();
    assert_eq!(order, ["shard-a", "user", "shard-a"], "{order:?}");
    lanes.shutdown();
    assert!(rec.finished("shard-a", 2).unwrap().cancelled);
    assert!(rec.finished("shard-b", 0).unwrap().cancelled, "dropped from the queue at shutdown");
}

/// Starts a "terminal" client that holds the main server lock (its rule's delay).
fn terminal_build(env: &FakeEnv) -> std::process::Child {
    let child = env.bazel_cmd(&build("terminal")).spawn().unwrap();
    assert!(env.wait_started("terminal", 1, Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(400)); // past the server start, holding the lock
    child
}

/// §12.1 WP22b: "exit 9 on main reroutes P1 to qob (or parks it) without blocking other jobs".
#[test]
fn exit9_on_main_reroutes_p1_to_qob() {
    let env = FakeEnv::new("x9q", json!({"rules": [slow("build", "terminal", 4000), quick_queries()]}));
    let lanes = env.lanes(|c| c.query_server = QueryServer::Separate);
    let rec = Rec::new();
    let mut terminal = terminal_build(&env);
    let t0 = Instant::now();
    // A P1 T1 delta that was queued for main (reroutable) and an index job that goes to qob directly.
    let mut delta = spec(Prio::P1, JobClass::Plain, LaneChoice::Main);
    delta.reroute_to_qob = true;
    lanes.submit(delta, rec.body("delta", query("delta")));
    assert!(rec.wait(|r| r.finished("delta", 2).is_some(), Duration::from_secs(20)));
    let done = t0.elapsed();
    eprintln!("MEASURE exit9_reroute: P1 delta done in qob after {done:?} while the terminal build holds main");
    assert!(done < Duration::from_secs(3), "did not wait for the terminal build: {done:?}");
    let first = rec.finished("delta", 1).unwrap();
    assert_eq!((first.code, first.disposition, first.lane), (Some(9), Disposition::Rerouted, LaneKind::Main));
    let second = rec.finished("delta", 2).unwrap();
    assert_eq!((second.code, second.lane, second.disposition), (Some(0), LaneKind::Qob, Disposition::Final));
    let starts = env.log().starts("delta");
    let qob_argv = starts[1]["argv"].as_array().unwrap();
    assert_eq!(starts[1]["lane"], "qob");
    for o in ["--notrack_incremental_state", "--nokeep_state_after_build"] {
        assert!(qob_argv.iter().any(|a| a == o), "{o} in qob");
        assert!(!starts[0]["argv"].as_array().unwrap().iter().any(|a| a == o), "{o} never on main");
    }
    assert!(terminal.wait().unwrap().success());
    assert!(lanes.wait_idle(Duration::from_secs(10)));
}

#[test]
fn exit9_on_main_parks_p1_and_p0_still_runs() {
    let env = FakeEnv::new("x9p", json!({"rules": [slow("build", "terminal", 3000), quick_queries()]}));
    let events = Events::default();
    let lanes = env.lanes_with(|_| {}, events.sink());
    let rec = Rec::new();
    let mut terminal = terminal_build(&env);
    let terminal_pid = terminal.id();
    let t0 = Instant::now();
    let mut delta = spec(Prio::P1, JobClass::Plain, LaneChoice::Index);
    delta.reroute_to_qob = true; // qob is off: parks
    lanes.submit(delta, rec.body("delta", query("delta")));
    assert!(rec.wait(|r| r.finished("delta", 1).is_some(), Duration::from_secs(10)));
    let parked = rec.finished("delta", 1).unwrap();
    assert_eq!(parked.disposition, Disposition::Parked { retry_in: Duration::from_secs(5) });
    let exit9 = rec.finished_at("delta", 1).unwrap() - t0;
    eprintln!("MEASURE exit9_park: exit 9 after {exit9:?}");
    assert!(exit9 < Duration::from_secs(2), "exit 9 at once: {exit9:?}");
    // The lane is not blocked: a P0 job starts at once and waits for the lock inside Bazel (BUSY marker).
    lanes.submit(spec(Prio::P0, JobClass::Plain, LaneChoice::Main), rec.body("user", build("user")));
    assert!(rec.wait(|r| r.command_at("user", 1).is_some(), Duration::from_secs(5)));
    assert!(rec.command_at("user", 1).unwrap() - t0 < Duration::from_secs(2));
    assert!(rec.wait(|r| r.finished("user", 1).is_some(), Duration::from_secs(20)));
    assert_eq!(rec.finished("user", 1).unwrap().code, Some(0));
    assert!(rec.stderr("user").iter().any(|l| l.contains("Waiting for it to complete on the server")));
    assert!(terminal.wait().unwrap().success());
    // Retried every 5 s; succeeds once the lock is free.
    assert!(rec.wait(|r| r.finished("delta", 2).is_some(), Duration::from_secs(15)));
    let retry_gap = rec.command_at("delta", 2).unwrap() - rec.finished_at("delta", 1).unwrap();
    eprintln!("MEASURE exit9_park: retried after {retry_gap:?}");
    assert!(retry_gap >= Duration::from_secs(5) && retry_gap < Duration::from_secs(7), "{retry_gap:?}");
    assert_eq!(rec.finished("delta", 2).unwrap().code, Some(0));
    let ev = events.all();
    let waiting = ev.iter().find_map(|(to, e)| match e {
        Event::Status { text, .. } if text.starts_with("waiting:") => Some((to.clone(), text.clone())),
        _ => None,
    });
    let (to, text) = waiting.expect("parking status");
    assert_eq!(to, Audience::Root("/ws".into()));
    assert_eq!(text, format!("waiting: another Bazel command is running (pid {terminal_pid})"));
    assert!(ev.iter().any(|(_, e)| matches!(e, Event::Status { text, .. } if text.starts_with("queued behind"))));
    assert!(lanes.wait_idle(Duration::from_secs(10)));
}

/// §12.1 WP22b: "consecutive P2 commands leave ≥ 250 ms" (on main).
#[test]
fn consecutive_p2_commands_leave_250ms_on_main() {
    let env = FakeEnv::new("gap", json!({}));
    let lanes = env.lanes(|_| {});
    let rec = Rec::new();
    let names = ["p2-a", "p2-b", "p2-c", "p2-d"];
    for n in names {
        lanes.submit(spec(Prio::P2, JobClass::Plain, LaneChoice::Main), rec.body(n, info(n)));
    }
    assert!(lanes.wait_idle(Duration::from_secs(30)));
    let log = env.log();
    let mut gaps = Vec::new();
    for w in names.windows(2) {
        let gap = rec.command_at(w[1], 1).unwrap() - rec.finished_at(w[0], 1).unwrap();
        let end_ms = log.ends(w[0])[0]["t_ms"].as_u64().unwrap();
        let start_ms = log.starts(w[1])[0]["t_ms"].as_u64().unwrap();
        gaps.push((gap, start_ms - end_ms));
        assert!(gap >= Duration::from_millis(250), "{gap:?}");
        assert!(start_ms - end_ms >= 250, "fake-bazel saw {} ms", start_ms - end_ms);
    }
    eprintln!("MEASURE p2_gap: {gaps:?}");
    for n in names {
        assert!(log.starts(n)[0]["argv"].as_array().unwrap().iter().any(|a| a == "--noblock_for_lock"));
    }
}

/// §12.1 WP22b: "allowBazelShutdown = ask never shuts main down without a reply"; `qob` above 70 % is shut down
/// before its next shard.
#[test]
fn heap_policy_ask_on_main_and_qob_restart() {
    let env = FakeEnv::new(
        "heap",
        json!({"heap": {"base_mb": 50, "max_mb": 1000},
               "rules": [
                 {"name": "t2", "when": {"command": ["build"], "args_contain": ["--tool_tag=t2"]},
                  "then": {"work": false, "heap_mb": 900}},
                 {"name": "t1", "when": {"command": ["query"], "args_contain": ["--tool_tag=t1-"]},
                  "then": {"work": false, "heap_mb": 800}}]}),
    );
    let events = Events::default();
    let lanes = env.lanes_with(
        |c| {
            c.query_server = QueryServer::Separate;
            c.allow_shutdown = AllowBazelShutdown::Ask;
            c.qob_heap_mib = 1000;
        },
        events.sink(),
    );
    let rec = Rec::new();
    lanes.submit(spec(Prio::P2, JobClass::T2Shard, LaneChoice::Main), rec.body("t2", build("t2")));
    lanes.submit(spec(Prio::P2, JobClass::T1Shard, LaneChoice::Index), rec.body("t1-a", query("t1-a")));
    lanes.submit(spec(Prio::P2, JobClass::T1Shard, LaneChoice::Index), rec.body("t1-b", query("t1-b")));
    assert!(lanes.wait_idle(Duration::from_secs(30)));
    // Main: probe → notification, no shutdown for 3 s.
    std::thread::sleep(Duration::from_secs(3));
    let log = env.log();
    let main_cmds = log.commands("main");
    assert_eq!(main_cmds, ["build", "info"], "{main_cmds:?}");
    let notify = events.all().into_iter().find_map(|(to, e)| match e {
        Event::Notify { body, key, .. } if key.as_deref() == Some("bazel-heap") => Some((to, body)),
        _ => None,
    });
    let (to, body) = notify.expect("heap notification");
    assert_eq!(to, Audience::All);
    assert_eq!(
        body,
        "Bazel is using 0.9 GB of 1.0 GB. Restart the Bazel server to free memory? Your next build will re-analyse."
    );
    assert_eq!(lanes.snapshot().main.heap.unwrap().used_mb, Some(900));
    // qob: shard, probe (800/1000 > 70 %), shutdown, shard, probe, shutdown.
    let qob_cmds = log.commands("qob");
    assert_eq!(qob_cmds, ["query", "info", "shutdown", "query", "info", "shutdown"], "{qob_cmds:?}");
    // The reply: a main shutdown with --noblock_for_lock.
    lanes.heap_reply(true);
    assert!(wait_until(|| env.log().commands("main").len() == 3, Duration::from_secs(10)));
    assert!(lanes.wait_idle(Duration::from_secs(10)));
    let log = env.log();
    let sd = log.entries.iter().find(|e| e["event"] == "end" && e["command"] == "shutdown" && e["lane"] == "main");
    let sd = sd.expect("main shutdown");
    assert_eq!(sd["exit"], 0);
    assert!(sd["argv"].as_array().unwrap().iter().any(|a| a == "--noblock_for_lock"));
}

/// §12.1 WP22b: "SIGINT cancel ends the fake server command" (and the lock is free at once).
#[test]
fn sigint_cancel_ends_the_fake_server_command() {
    let env = FakeEnv::new("cancel", json!({"rules": [slow("query", "q", 60_000)], "sigint": {"delay_ms": 200}}));
    let lanes = env.lanes(|_| {});
    let rec = Rec::new();
    let job = lanes.submit(spec(Prio::P0, JobClass::Plain, LaneChoice::Main), rec.body("q", query("q")));
    assert!(env.wait_started("q", 1, Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(lanes.jobs(None).len(), 1);
    assert!(lanes.jobs(None)[0].started_ms.is_some());
    let t0 = Instant::now();
    lanes.cancel(job);
    assert!(rec.wait(|r| r.finished("q", 1).is_some(), Duration::from_secs(10)));
    let latency = rec.finished_at("q", 1).unwrap() - t0;
    eprintln!("MEASURE cancel: SIGINT → exit after {latency:?}");
    let end = rec.finished("q", 1).unwrap();
    assert_eq!((end.code, end.cancelled, end.status), (Some(8), true, BazelStatus::Cancelled));
    assert!(end.stderr_tail.contains("Bazel caught interrupt signal"));
    assert!(latency < Duration::from_secs(5), "SIGINT, not the SIGKILL fallback: {latency:?}");
    let log = env.log();
    let e = &log.ends("q")[0];
    assert_eq!(e["interrupted"], true);
    assert_eq!(e["exit"], 8);
    // The server command ended: a --noblock_for_lock client gets the lock at once.
    let out = env.bazel_cmd(&["--noblock_for_lock".to_string(), "info".into(), "release".into()]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(lanes.wait_idle(Duration::from_secs(5)));
    assert!(journal::unfinished(&env.state).is_empty(), "spawn and done records");
}

/// A client that ignores SIGINT is SIGKILLed (with its process group) 5 s after the cancel.
#[test]
fn sigkill_after_5s_when_sigint_is_ignored() {
    let env = FakeEnv::new(
        "kill",
        json!({"rules": [{"name": "stubborn", "when": {"command": ["query"], "args_contain": ["--tool_tag=stubborn"]},
                          "then": {"delay_ms": 60000, "work": false, "ignore_sigint": true}}]}),
    );
    let lanes = env.lanes(|_| {});
    let rec = Rec::new();
    let job = lanes.submit(spec(Prio::P0, JobClass::Plain, LaneChoice::Main), rec.body("stubborn", query("stubborn")));
    assert!(env.wait_started("stubborn", 1, Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(300));
    let t0 = Instant::now();
    lanes.cancel(job);
    assert!(rec.wait(|r| r.finished("stubborn", 1).is_some(), Duration::from_secs(15)));
    let latency = rec.finished_at("stubborn", 1).unwrap() - t0;
    eprintln!("MEASURE sigkill: killed after {latency:?}");
    let end = rec.finished("stubborn", 1).unwrap();
    assert_eq!((end.code, end.status, end.cancelled), (None, BazelStatus::Killed, true));
    assert!(latency >= Duration::from_secs(5) && latency < Duration::from_secs(8), "{latency:?}");
}

/// §12.1 WP22b: "orphan recovery kills only exact (pid, start time) matches" — the journal the runner writes, read
/// by a successor daemon (`journal::recover_entries`, WP22) while the lanes' clients still run.
#[test]
fn orphan_recovery_kills_only_exact_pid_and_start_time_matches() {
    let env = FakeEnv::new(
        "orphan",
        json!({"rules": [slow("query", "orphan", 60_000), slow("query", "innocent", 60_000)], "sigint": {"delay_ms": 100}}),
    );
    let lanes = env.lanes(|c| c.query_server = QueryServer::Separate);
    let rec = Rec::new();
    lanes.submit(spec(Prio::P0, JobClass::Plain, LaneChoice::Main), rec.body("orphan", query("orphan")));
    let innocent =
        lanes.submit(spec(Prio::P0, JobClass::Plain, LaneChoice::Index), rec.body("innocent", query("innocent")));
    assert!(env.wait_started("orphan", 1, Duration::from_secs(10)));
    assert!(env.wait_started("innocent", 1, Duration::from_secs(10)));
    let entries = journal::unfinished(&env.state);
    assert_eq!(entries.len(), 2, "{entries:?}");
    for e in &entries {
        assert_eq!(e.pgid, e.pid, "own process group");
        assert!(e.start_time > 0);
        assert_eq!(gd_daemon::sys::process_start_time(e.pid), Some(e.start_time));
    }
    let qob_entry = entries.iter().find(|e| e.lane == "qob").unwrap().clone();
    let main_entry = entries.iter().find(|e| e.lane == "main").unwrap().clone();
    // The qob client's record carries a wrong start time (as if the pid had been reused): never signalled.
    let tampered = journal::JournalEntry { start_time: qob_entry.start_time + 1, ..qob_entry.clone() };
    let res = journal::recover_entries(vec![main_entry.clone(), tampered], Duration::from_secs(3));
    let actions: Vec<_> = res.iter().map(|r| (r.entry.lane.clone(), r.action)).collect();
    assert!(actions.contains(&("main".into(), journal::RecoveryAction::Interrupted)), "{actions:?}");
    assert!(actions.contains(&("qob".into(), journal::RecoveryAction::Reused)), "{actions:?}");
    assert!(rec.wait(|r| r.finished("orphan", 1).is_some(), Duration::from_secs(10)));
    assert_eq!(rec.finished("orphan", 1).unwrap().code, Some(8));
    assert!(rec.finished("innocent", 1).is_none(), "the other client keeps running");
    assert!(gd_daemon::sys::pid_alive(qob_entry.pid));
    lanes.cancel(innocent);
    assert!(lanes.wait_idle(Duration::from_secs(10)));
    assert!(journal::unfinished(&env.state).is_empty());
}

/// §5.3.1: exit 39 (remote cache evicted) is retried once.
#[test]
fn exit39_is_retried_once() {
    let env = FakeEnv::new(
        "x39",
        json!({"rules": [{"name": "evicted", "when": {"command": ["build"], "nth": 1}, "then": {"exit": 39, "work": false}}]}),
    );
    let lanes = env.lanes(|_| {});
    let rec = Rec::new();
    lanes.submit(spec(Prio::P0, JobClass::Plain, LaneChoice::Main), rec.body("b", build("b")));
    assert!(lanes.wait_idle(Duration::from_secs(20)));
    assert_eq!(rec.finished("b", 1).unwrap().disposition, Disposition::Retry39);
    let second = rec.finished("b", 2).unwrap();
    assert_eq!((second.code, second.disposition), (Some(0), Disposition::Final));
}

/// §5.3.5: "discarding analysis cache" → one Notify per root and session naming the flag.
#[test]
fn discarding_analysis_cache_notifies_once_per_root_and_session() {
    let env = FakeEnv::new("discard", json!({}));
    let events = Events::default();
    let lanes = env.lanes_with(|_| {}, events.sink());
    let rec = Rec::new();
    let mut s = spec(Prio::P0, JobClass::Plain, LaneChoice::Main);
    s.session = Some(3);
    let with_define = |tag: &str| {
        let mut v = build(tag);
        v.push("--define=x=1".into());
        v
    };
    lanes.submit(s.clone(), rec.body("user", build("user")));
    lanes.submit(s.clone(), rec.body("t3-a", with_define("t3-a")));
    lanes.submit(s.clone(), rec.body("user2", build("user2")));
    lanes.submit(s.clone(), rec.body("t3-b", with_define("t3-b")));
    assert!(lanes.wait_idle(Duration::from_secs(30)));
    assert!(rec.stderr("t3-a").iter().any(|l| l.contains("discarding analysis cache")));
    let notes: Vec<_> = events
        .all()
        .into_iter()
        .filter(|(_, e)| matches!(e, Event::Notify { key: Some(k), .. } if k.starts_with("analysis-cache")))
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    match &notes[0] {
        (Audience::Session { session: 3, root }, Event::Notify { body, .. }) => {
            assert_eq!(root.as_deref(), Some("/ws"));
            assert!(body.contains("--define"), "{body}");
        }
        other => panic!("{other:?}"),
    }
}

/// §5.3.6: the lane assertions hold at runtime: a body that asks `qob` to build, or puts the qob-only options on
/// main, never reaches Bazel.
#[test]
fn lane_assertions_stop_bad_commands_before_spawn() {
    let env = FakeEnv::new("assert", json!({}));
    let lanes = env.lanes(|c| c.query_server = QueryServer::Separate);
    let rec = Rec::new();
    lanes.submit(spec(Prio::P1, JobClass::Plain, LaneChoice::Index), rec.body("qob-build", build("qob-build")));
    let mut wipe = query("wipe");
    wipe.push("--nokeep_state_after_build".into());
    lanes.submit(spec(Prio::P1, JobClass::Plain, LaneChoice::Main), rec.body("wipe", wipe));
    assert!(lanes.wait_idle(Duration::from_secs(10)));
    for name in ["qob-build", "wipe"] {
        let end = rec.finished(name, 1).unwrap();
        assert_eq!(end.status, BazelStatus::BadCommandLine, "{name}");
        assert!(end.error.as_deref().unwrap().contains("never"), "{end:?}");
        assert!(env.log().starts(name).is_empty(), "{name} never spawned");
    }
}

/// §5.9: the `DaemonHostIo` admission hook — a ticket is admitted as P0 on main (interrupting a T2 shard after 5 s),
/// a cancel reaches the externally spawned process with SIGINT, releasing frees the lane.
#[test]
fn external_admission_ticket() {
    let env = FakeEnv::new("ticket", json!({"rules": [slow("build", "shard", 60_000)], "sigint": {"delay_ms": 100}}));
    let lanes = env.lanes(|_| {});
    let rec = Rec::new();
    lanes.submit(spec(Prio::P2, JobClass::T2Shard, LaneChoice::Main), rec.body("shard", build("shard")));
    assert!(env.wait_started("shard", 1, Duration::from_secs(10)));
    let woke = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w = woke.clone();
    let t0 = Instant::now();
    let ticket = lanes.admit(
        JobSpec::new(JobKind::Build, "user build", Prio::P0),
        Some(Box::new(move || {
            w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })),
    );
    assert!(!ticket.admitted());
    assert!(ticket.wait_admitted(Duration::from_secs(10)));
    let admitted = t0.elapsed();
    eprintln!("MEASURE ticket: admitted after {admitted:?} behind a T2 shard");
    assert!(admitted >= Duration::from_secs(5) && admitted < Duration::from_secs(7), "{admitted:?}");
    assert!(woke.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    assert!(lanes.jobs(None).iter().any(|j| j.job == ticket.job() && j.started_ms.is_some()));
    // The owner spawns its process in its own process group and reports the pid; job.cancel → SIGINT.
    use std::os::unix::process::CommandExt;
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "sleep 30 & trap 'kill $!; exit 8' INT; wait"])
        .process_group(0)
        .spawn()
        .unwrap();
    ticket.spawned(child.id());
    std::thread::sleep(Duration::from_millis(200));
    lanes.cancel(ticket.job());
    let st = child.wait().unwrap();
    assert_eq!(st.code(), Some(8), "SIGINT reached the external process");
    assert!(ticket.cancelled());
    ticket.release();
    // The shard resumes after the quiet period.
    assert!(rec.wait(|r| r.command_at("shard", 2).is_some(), Duration::from_secs(10)));
    lanes.shutdown();
    assert!(!lanes.busy());
}

/// The 15 s P2 requeue after exit 9, on a fake clock running 10× faster than wall time.
#[test]
fn p2_exit9_requeue_after_15s_on_a_scaled_clock() {
    let env = FakeEnv::new("x9p2", json!({"rules": [slow("build", "terminal", 2500), quick_queries()]}));
    let lanes = env.lanes_clock(|_| {}, Arc::new(ScaledClock::new(10)));
    let rec = Rec::new();
    let mut terminal = terminal_build(&env);
    lanes.submit(spec(Prio::P2, JobClass::T1Shard, LaneChoice::Main), rec.body("bg", query("bg")));
    assert!(rec.wait(|r| r.finished("bg", 1).is_some(), Duration::from_secs(10)));
    assert_eq!(rec.finished("bg", 1).unwrap().disposition, Disposition::Parked { retry_in: Duration::from_secs(15) });
    assert!(rec.wait(|r| r.finished("bg", 2).is_some(), Duration::from_secs(20)));
    let gap = rec.command_at("bg", 2).unwrap() - rec.finished_at("bg", 1).unwrap();
    eprintln!("MEASURE p2_requeue: {gap:?} wall = {:?} scheduler time", gap * 10);
    assert!(gap >= Duration::from_millis(1500) && gap < Duration::from_millis(3500), "{gap:?}");
    let _ = terminal.wait();
    let end = rec.finished("bg", 2).unwrap();
    assert!(end.code == Some(0) || end.disposition != Disposition::Final, "{end:?}");
    assert!(lanes.wait_idle(Duration::from_secs(30)));
}

/// Body `After::Again`: the job runs another attempt at the head of its priority.
#[test]
fn body_again_runs_another_attempt() {
    let env = FakeEnv::new("again", json!({}));
    let lanes = env.lanes(|_| {});
    let rec = Rec::new();
    lanes.submit(
        spec(Prio::P1, JobClass::Plain, LaneChoice::Main),
        rec.body_with("twice", info("twice"), vec![After::Again, After::Done]),
    );
    assert!(lanes.wait_idle(Duration::from_secs(20)));
    assert!(rec.finished("twice", 2).is_some());
    assert!(rec.finished("twice", 3).is_none());
    assert!(rec.stdout("twice").contains("release 8.2.0"));
    let _ = Invocation::default();
}
