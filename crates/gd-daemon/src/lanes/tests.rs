//! State-machine tests of the scheduler with a manual clock (WP22b acceptance, kind CI "with a fake clock"): every
//! threshold of §5.3.2–§5.3.5 is checked just before and at its value. Process-level tests against fake-bazel are in
//! `tests/lanes/`.

use super::sched::*;
use crate::config::AllowBazelShutdown;
use crate::security::argv::LaneKind;
use gd_bazel_cli::BazelStatus;
use gd_bazel_cli::startup::HeapProbe;
use gd_proto::{Event, JobKind};
use std::time::Duration;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn sec(n: u64) -> Duration {
    Duration::from_secs(n)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Started {
    job: u64,
    run: u64,
    lane: LaneKind,
    attempt: u32,
    noblock: bool,
    work: Work,
}

fn starts(a: &[Action]) -> Vec<Started> {
    a.iter()
        .filter_map(|a| match *a {
            Action::Start { job, run, lane, attempt, noblock, work } => {
                Some(Started { job, run, lane, attempt, noblock, work })
            }
            _ => None,
        })
        .collect()
}

fn interrupts(a: &[Action]) -> Vec<u64> {
    a.iter().filter_map(|a| if let Action::Interrupt { job, .. } = a { Some(*job) } else { None }).collect()
}

fn kills(a: &[Action]) -> Vec<u64> {
    a.iter().filter_map(|a| if let Action::Kill { job, .. } = a { Some(*job) } else { None }).collect()
}

fn one(a: &[Action]) -> Started {
    let s = starts(a);
    assert_eq!(s.len(), 1, "expected one start in {a:?}");
    s[0]
}

fn spec(prio: Prio, class: JobClass, lane: LaneChoice) -> JobSpec {
    let mut s = JobSpec::new(JobKind::Index, format!("{prio:?} {class:?}"), prio);
    s.class = class;
    s.lane = lane;
    s
}

fn exit(code: i32) -> Exit {
    let status = gd_bazel_cli::status_of(Some(code), gd_bazel_cli::Cmd::Query);
    Exit { status, code: Some(code), lock_holder: None }
}

fn sched(qob: bool) -> Sched {
    Sched::new(Policy::default(), qob, AllowBazelShutdown::Ask)
}

/// Ends run `s` with `code` at `now` and completes the job (`Done`) when final.
fn finish(sc: &mut Sched, s: Started, code: i32, now: Duration) -> (ExitOutcome, Vec<Action>) {
    let (o, a) = sc.on_exit(s.job, s.run, exit(code), now).expect("known run");
    if o.disposition == Disposition::Final {
        sc.complete(s.job, false, now);
    }
    (o, a)
}

#[test]
fn p0_preempts_p2_t1_shard_after_2s_and_shard_resumes_after_quiet() {
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P2, JobClass::T1Shard, LaneChoice::Index), Work::Body, ms(0));
    sc.submit(2, spec(Prio::P2, JobClass::T1Shard, LaneChoice::Index), Work::Body, ms(0));
    let shard = one(&sc.poll(ms(0)));
    assert_eq!((shard.job, shard.lane, shard.noblock), (1, LaneKind::Main, true), "P2 on main: --noblock_for_lock");
    sc.submit(10, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(1000));
    assert!(sc.poll(ms(1000)).is_empty(), "P0 waits behind the running shard");
    assert_eq!(sc.next_deadline(ms(1000)), Some(ms(3000)));
    assert!(interrupts(&sc.poll(ms(2999))).is_empty());
    assert_eq!(interrupts(&sc.poll(ms(3000))), vec![1]);
    assert!(sc.poll(ms(3100)).is_empty(), "one SIGINT only");
    // Bazel ends the command (exit 8): requeued at the head of P2, the P0 job starts at once.
    let (o, _) = sc.on_exit(1, shard.run, exit(8), ms(3250)).unwrap();
    assert_eq!((o.disposition, o.preempted, o.cancelled), (Disposition::Requeued, true, false));
    let p0 = one(&sc.poll(ms(3250)));
    assert_eq!((p0.job, p0.noblock), (10, false), "P0 waits for the lock, no --noblock_for_lock");
    finish(&mut sc, p0, 0, ms(4000));
    // Quiet period: P2 only 2 s after the last P0/P1 activity; the interrupted shard comes first.
    assert!(sc.poll(ms(5999)).is_empty());
    assert_eq!(sc.next_deadline(ms(5999)), Some(ms(6000)));
    let again = one(&sc.poll(ms(6000)));
    assert_eq!((again.job, again.attempt), (1, 2));
}

#[test]
fn p1_preempts_t1_shard_after_500ms_but_not_t2() {
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P2, JobClass::T1Shard, LaneChoice::Index), Work::Body, ms(0));
    let shard = one(&sc.poll(ms(0)));
    sc.submit(2, spec(Prio::P1, JobClass::Plain, LaneChoice::Index), Work::Body, ms(100));
    assert!(interrupts(&sc.poll(ms(599))).is_empty());
    assert_eq!(interrupts(&sc.poll(ms(600))), vec![1]);
    let (o, _) = sc.on_exit(1, shard.run, exit(8), ms(800)).unwrap();
    assert_eq!(o.disposition, Disposition::Requeued);
    let p1 = one(&sc.poll(ms(800)));
    assert_eq!((p1.job, p1.noblock), (2, true), "P1 on main: --noblock_for_lock");
    finish(&mut sc, p1, 0, ms(900));
    // A T2 shard is never preempted by P1.
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P2, JobClass::T2Shard, LaneChoice::Main), Work::Body, ms(0));
    one(&sc.poll(ms(0)));
    sc.submit(2, spec(Prio::P1, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    assert!(interrupts(&sc.poll(sec(60))).is_empty());
    // Nor a plain P2 job (heap probe, external-repo indexing) by P0.
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P2, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    one(&sc.poll(ms(0)));
    sc.submit(2, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    assert!(interrupts(&sc.poll(sec(60))).is_empty());
    assert_eq!(sc.next_deadline(sec(60)), None);
}

#[test]
fn p0_interrupts_t2_shard_after_5s_and_requeues_it_at_the_head() {
    let mut sc = sched(false);
    for j in 1..=3 {
        sc.submit(j, spec(Prio::P2, JobClass::T2Shard, LaneChoice::Main), Work::Body, ms(0));
    }
    let s1 = one(&sc.poll(ms(0)));
    assert_eq!(s1.job, 1);
    sc.submit(9, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(500));
    assert!(interrupts(&sc.poll(ms(2500))).is_empty(), "the 2 s rule is for T1 shards");
    assert!(interrupts(&sc.poll(ms(5499))).is_empty());
    assert_eq!(interrupts(&sc.poll(ms(5500))), vec![1]);
    let (o, a) = sc.on_exit(1, s1.run, exit(8), ms(5700)).unwrap();
    assert_eq!(o.disposition, Disposition::Requeued);
    assert!(starts(&a).is_empty());
    let p0 = one(&sc.poll(ms(5700)));
    assert_eq!(p0.job, 9);
    finish(&mut sc, p0, 0, ms(6000));
    // After the quiet period the interrupted shard (attempt 2) runs before shards 2 and 3.
    let next = one(&sc.poll(ms(8000)));
    assert_eq!((next.job, next.attempt), (1, 2));
    // Its completion probes the main heap (T2 shard) before shard 2.
    finish(&mut sc, next, 0, ms(9000));
    assert!(sc.poll(ms(9100)).is_empty(), "250 ms gap after a P2 command on main");
    let probe = one(&sc.poll(ms(9250)));
    assert_eq!((probe.work, probe.noblock, probe.lane), (Work::Probe, true, LaneKind::Main));
}

#[test]
fn preempted_shard_that_finished_anyway_is_final() {
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P2, JobClass::T1Shard, LaneChoice::Main), Work::Body, ms(0));
    let s = one(&sc.poll(ms(0)));
    sc.submit(2, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    assert_eq!(interrupts(&sc.poll(sec(2))), vec![1]);
    let (o, _) = sc.on_exit(1, s.run, exit(0), sec(2)).unwrap();
    assert_eq!((o.disposition, o.preempted), (Disposition::Final, true));
    sc.complete(1, false, sec(2));
    assert!(!sc.contains(1));
    // A stale run id is ignored.
    assert!(sc.on_exit(1, s.run, exit(0), sec(2)).is_none());
}

#[test]
fn exit9_reroutes_p1_to_qob_without_blocking_other_jobs() {
    let mut sc = sched(true);
    // A P1 T1 delta that targets main explicitly (e.g. queued while qob was off) and may reroute.
    let mut delta = spec(Prio::P1, JobClass::Plain, LaneChoice::Main);
    delta.reroute_to_qob = true;
    sc.submit(1, delta, Work::Body, ms(0));
    let a = one(&sc.poll(ms(0)));
    assert_eq!((a.lane, a.noblock), (LaneKind::Main, true));
    let (o, acts) = sc
        .on_exit(1, a.run, Exit { status: BazelStatus::LockHeld, code: Some(9), lock_holder: Some(4711) }, ms(80))
        .unwrap();
    assert_eq!(o.disposition, Disposition::Rerouted);
    assert!(acts.is_empty(), "no parking status for a reroute");
    // Rerouted to qob and started at once, without --noblock_for_lock; main is free for others meanwhile.
    sc.submit(2, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(80));
    let st = starts(&sc.poll(ms(80)));
    assert_eq!(st.len(), 2);
    let on_qob = st.iter().find(|s| s.job == 1).unwrap();
    assert_eq!((on_qob.lane, on_qob.noblock, on_qob.attempt), (LaneKind::Qob, false, 2));
    assert_eq!(st.iter().find(|s| s.job == 2).unwrap().lane, LaneKind::Main);
    assert_eq!(sc.view(LaneKind::Main).lock_holder, Some(4711));
}

#[test]
fn exit9_parks_p1_when_qob_is_off_and_p0_still_runs() {
    let mut sc = sched(false);
    let mut delta = spec(Prio::P1, JobClass::Plain, LaneChoice::Index);
    delta.reroute_to_qob = true;
    delta.root = Some("/ws".into());
    sc.submit(1, delta, Work::Body, ms(0));
    let a = one(&sc.poll(ms(0)));
    let (o, acts) = sc
        .on_exit(1, a.run, Exit { status: BazelStatus::LockHeld, code: Some(9), lock_holder: Some(77) }, ms(50))
        .unwrap();
    assert_eq!(o.disposition, Disposition::Parked { retry_in: sec(5) });
    match &acts[..] {
        [Action::Emit { to: Audience::Root(r), ev: Event::Status { text, busy: true, .. } }] => {
            assert_eq!(r, "/ws");
            assert_eq!(text, "waiting: another Bazel command is running (pid 77)");
        }
        other => panic!("{other:?}"),
    }
    // The lane is not blocked: a P0 job starts at once (and waits for the lock inside Bazel).
    sc.submit(2, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(60));
    let p0 = one(&sc.poll(ms(60)));
    assert_eq!((p0.job, p0.noblock), (2, false));
    finish(&mut sc, p0, 0, ms(3000));
    assert!(sc.poll(ms(5049)).is_empty());
    assert_eq!(sc.next_deadline(ms(4000)), Some(ms(5050)));
    let retry = one(&sc.poll(ms(5050)));
    assert_eq!((retry.job, retry.attempt, retry.lane), (1, 2, LaneKind::Main));
    let (o, _) = finish(&mut sc, retry, 0, ms(5200));
    assert_eq!(o.disposition, Disposition::Final);
    assert_eq!(sc.view(LaneKind::Main).lock_holder, None, "lock free again");
}

#[test]
fn exit9_requeues_p2_after_15s_and_fail_on_lock_reaches_the_job() {
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P2, JobClass::T1Shard, LaneChoice::Main), Work::Body, ms(0));
    let a = one(&sc.poll(ms(0)));
    let (o, _) = sc.on_exit(1, a.run, exit(9), ms(10)).unwrap();
    assert_eq!(o.disposition, Disposition::Parked { retry_in: sec(15) });
    assert!(starts(&sc.poll(ms(15_009))).is_empty());
    assert_eq!(one(&sc.poll(ms(15_010))).attempt, 2);
    // MCP bazel.query on main: P0 with --noblock_for_lock, exit 9 is the answer (Busy).
    let mut sc = sched(false);
    let mut q = spec(Prio::P0, JobClass::Plain, LaneChoice::Index);
    q.fail_on_lock = true;
    sc.submit(1, q, Work::Body, ms(0));
    let a = one(&sc.poll(ms(0)));
    assert!(a.noblock);
    let (o, _) = sc.on_exit(1, a.run, exit(9), ms(10)).unwrap();
    assert_eq!(o.disposition, Disposition::Final);
}

#[test]
fn p2_gap_on_main_only_and_quiet_after_p1() {
    let mut sc = sched(true);
    for j in 1..=2 {
        sc.submit(j, spec(Prio::P2, JobClass::T2Shard, LaneChoice::Main), Work::Body, ms(0));
    }
    let a = one(&sc.poll(ms(0)));
    finish(&mut sc, a, 0, ms(1000));
    // The probe after the T2 shard is the next P2 command: 250 ms gap.
    assert!(sc.poll(ms(1249)).is_empty());
    assert_eq!(sc.next_deadline(ms(1000)), Some(ms(1250)));
    let p = one(&sc.poll(ms(1250)));
    assert_eq!(p.work, Work::Probe);
    finish(&mut sc, p, 0, ms(1500));
    assert!(sc.poll(ms(1749)).is_empty());
    assert_eq!(one(&sc.poll(ms(1750))).job, 2);
    // qob: no gap between consecutive P2 shards (no external client uses the qob lock).
    let mut sc = sched(true);
    for j in 1..=2 {
        sc.submit(j, spec(Prio::P2, JobClass::Plain, LaneChoice::Index), Work::Body, ms(0));
    }
    let a = one(&sc.poll(ms(0)));
    assert_eq!(a.lane, LaneKind::Qob);
    finish(&mut sc, a, 0, ms(1000));
    assert_eq!(one(&sc.poll(ms(1000))).job, 2);
    // P2 waits 2 s after a P1 job on its lane.
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P1, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    sc.submit(2, spec(Prio::P2, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    let p1 = one(&sc.poll(ms(0)));
    assert_eq!(p1.job, 1);
    finish(&mut sc, p1, 0, ms(300));
    assert!(sc.poll(ms(2299)).is_empty());
    assert_eq!(one(&sc.poll(ms(2300))).job, 2);
}

#[test]
fn fifo_among_p0_and_priority_order() {
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P2, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    sc.submit(2, spec(Prio::P1, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    sc.submit(3, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    sc.submit(4, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    let mut order = Vec::new();
    let mut t = 0;
    while order.len() < 4 {
        t += 100;
        if let Some(s) = starts(&sc.poll(ms(t))).first().copied() {
            order.push(s.job);
            finish(&mut sc, s, 0, ms(t + 10));
        }
        assert!(t < 10_000);
    }
    assert_eq!(order, vec![3, 4, 2, 1]);
    assert!(!sc.busy());
}

#[test]
fn exit39_is_retried_once() {
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    let a = one(&sc.poll(ms(0)));
    let (o, _) = sc.on_exit(1, a.run, exit(39), ms(10)).unwrap();
    assert_eq!(o.disposition, Disposition::Retry39);
    let b = one(&sc.poll(ms(10)));
    assert_eq!(b.attempt, 2);
    let (o, _) = sc.on_exit(1, b.run, exit(39), ms(20)).unwrap();
    assert_eq!(o.disposition, Disposition::Final, "only once");
}

#[test]
fn body_again_requeues_at_the_head() {
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P1, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    sc.submit(2, spec(Prio::P1, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    let a = one(&sc.poll(ms(0)));
    let (o, _) = sc.on_exit(1, a.run, exit(1), ms(10)).unwrap();
    assert_eq!(o.disposition, Disposition::Final);
    sc.complete(1, true, ms(10));
    let b = one(&sc.poll(ms(10)));
    assert_eq!((b.job, b.attempt), (1, 2));
}

#[test]
fn cancel_queued_running_and_sigkill_after_5s() {
    let mut sc = sched(false);
    let mut s1 = spec(Prio::P0, JobClass::Plain, LaneChoice::Main);
    s1.root = Some("/a".into());
    sc.submit(1, s1.clone(), Work::Body, ms(0));
    sc.submit(2, s1, Work::Body, ms(0));
    let a = one(&sc.poll(ms(0)));
    let (found, acts) = sc.cancel(2, ms(5));
    assert!(found);
    assert_eq!(acts, vec![Action::Dropped { job: 2, work: Work::Body }]);
    let (_, acts) = sc.cancel(1, ms(100));
    assert_eq!(interrupts(&acts), vec![1]);
    assert!(sc.cancel(1, ms(200)).1.is_empty(), "one SIGINT");
    assert_eq!(sc.next_deadline(ms(200)), Some(ms(5100)));
    assert!(kills(&sc.poll(ms(5099))).is_empty());
    assert_eq!(kills(&sc.poll(ms(5100))), vec![1]);
    assert!(kills(&sc.poll(ms(6000))).is_empty(), "one SIGKILL");
    let (o, _) =
        sc.on_exit(1, a.run, Exit { status: BazelStatus::Killed, code: None, lock_holder: None }, ms(6000)).unwrap();
    assert!(o.cancelled);
    assert_eq!(o.disposition, Disposition::Final);
    sc.complete(1, true, ms(6000));
    assert!(!sc.busy(), "a cancelled job is never requeued");
    assert!(!sc.cancel(99, ms(0)).0);
}

#[test]
fn cancel_root_interactive_only() {
    let mut sc = sched(false);
    let mut a = spec(Prio::P0, JobClass::Plain, LaneChoice::Main);
    a.root = Some("/r".into());
    let mut b = spec(Prio::P2, JobClass::T2Shard, LaneChoice::Main);
    b.root = Some("/r".into());
    let mut c = spec(Prio::P0, JobClass::Plain, LaneChoice::Main);
    c.root = Some("/other".into());
    sc.submit(1, a, Work::Body, ms(0));
    sc.submit(2, b, Work::Body, ms(0));
    sc.submit(3, c, Work::Body, ms(0));
    let acts = sc.cancel_root("/r", true, ms(0));
    assert_eq!(acts, vec![Action::Dropped { job: 1, work: Work::Body }]);
    let acts = sc.cancel_root("/r", false, ms(0));
    assert_eq!(acts, vec![Action::Dropped { job: 2, work: Work::Body }]);
    assert!(sc.contains(3));
}

#[test]
fn qob_heap_probe_after_every_t1_shard_and_shutdown_above_70_percent() {
    let mut sc = sched(true);
    for j in 1..=2 {
        sc.submit(j, spec(Prio::P2, JobClass::T1Shard, LaneChoice::Index), Work::Body, ms(0));
    }
    let a = one(&sc.poll(ms(0)));
    assert_eq!(a.lane, LaneKind::Qob);
    finish(&mut sc, a, 3, ms(1000));
    let probe = one(&sc.poll(ms(1000)));
    assert_eq!((probe.work, probe.lane, probe.noblock), (Work::Probe, LaneKind::Qob, false));
    finish(&mut sc, probe, 0, ms(1300));
    let acts =
        sc.on_heap(LaneKind::Qob, HeapProbe { used_mb: Some(3000), max_mb: Some(4096), server_pid: Some(5) }, ms(1300));
    assert!(acts.is_empty());
    let sd = one(&sc.poll(ms(1300)));
    assert_eq!(sd.work, Work::Shutdown(ShutdownWhy::QobHeap), "shutdown before the next shard");
    finish(&mut sc, sd, 0, ms(1500));
    assert_eq!(sc.view(LaneKind::Qob).heap, None, "heap reset after the restart");
    assert_eq!(one(&sc.poll(ms(1500))).job, 2);
    // At or below 70 % nothing happens.
    let mut sc = sched(true);
    let acts = sc.on_heap(LaneKind::Qob, HeapProbe { used_mb: Some(700), max_mb: Some(1000), server_pid: None }, ms(0));
    assert!(acts.is_empty());
    assert!(!sc.busy());
}

#[test]
fn qob_crash_restarts_the_server_before_the_retry() {
    let mut sc = sched(true);
    sc.submit(1, spec(Prio::P2, JobClass::T1Shard, LaneChoice::Index), Work::Body, ms(0));
    let a = one(&sc.poll(ms(0)));
    let (o, _) = sc.on_exit(1, a.run, exit(33), ms(500)).unwrap();
    assert_eq!(o.disposition, Disposition::Final);
    sc.complete(1, true, ms(500)); // the body (WP23) retries the same shard once
    let sd = one(&sc.poll(ms(500)));
    assert_eq!(sd.work, Work::Shutdown(ShutdownWhy::QobCrash), "maintenance first");
    finish(&mut sc, sd, 0, ms(700));
    let retry = one(&sc.poll(ms(700)));
    assert_eq!((retry.job, retry.attempt), (1, 2));
}

#[test]
fn main_heap_ask_never_shuts_down_without_a_reply() {
    let mut sc = sched(false);
    let hot = HeapProbe { used_mb: Some(800), max_mb: Some(1000), server_pid: Some(42) };
    let acts = sc.on_heap(LaneKind::Main, hot, ms(0));
    match &acts[..] {
        [Action::Emit { to: Audience::All, ev: Event::Notify { body, actions, key, .. } }] => {
            assert_eq!(
                body,
                "Bazel is using 0.8 GB of 1.0 GB. Restart the Bazel server to free memory? Your next build will \
                 re-analyse."
            );
            assert_eq!(actions.len(), 2);
            assert_eq!(actions[0].label, "Restart Bazel");
            assert_eq!(actions[1].label, "Not now");
            assert_eq!(key.as_deref(), Some(HEAP_NOTIFY_KEY));
        }
        other => panic!("{other:?}"),
    }
    // Further probes in the same episode do not ask again, and nothing is ever queued without a reply.
    for t in 1..50 {
        assert!(sc.on_heap(LaneKind::Main, hot, sec(t)).is_empty());
        assert!(starts(&sc.poll(sec(t))).is_empty());
    }
    assert!(!sc.busy());
    assert!(!sc.heap_reply(false, sec(60)));
    assert!(starts(&sc.poll(sec(61))).is_empty());
    // A new server (pid changed) starts a new episode.
    let new_server = HeapProbe { server_pid: Some(43), ..hot };
    assert_eq!(sc.on_heap(LaneKind::Main, new_server, sec(70)).len(), 1);
    // [Restart Bazel]: a P1 shutdown with --noblock_for_lock; exit 9 parks it.
    assert!(sc.heap_reply(true, sec(71)));
    let sd = one(&sc.poll(sec(71)));
    assert_eq!((sd.work, sd.noblock), (Work::Shutdown(ShutdownWhy::MainAsked), true));
    let (o, _) = sc.on_exit(sd.job, sd.run, exit(9), sec(71)).unwrap();
    assert_eq!(o.disposition, Disposition::Parked { retry_in: sec(5) });
    let sd = one(&sc.poll(sec(76)));
    finish(&mut sc, sd, 0, sec(77));
    assert!(!sc.busy());
    // Below the threshold: the episode ends; the next excursion asks again.
    assert!(sc.on_heap(LaneKind::Main, HeapProbe { used_mb: Some(100), ..hot }, sec(80)).is_empty());
    assert_eq!(sc.on_heap(LaneKind::Main, hot, sec(81)).len(), 1);
}

#[test]
fn main_heap_always_and_never() {
    let hot = HeapProbe { used_mb: Some(900), max_mb: Some(1000), server_pid: Some(1) };
    let mut sc = Sched::new(Policy::default(), false, AllowBazelShutdown::Never);
    assert!(sc.on_heap(LaneKind::Main, hot, ms(0)).is_empty());
    assert!(!sc.busy());
    // always: not while a P0/P1 job is queued; then a P2 shutdown with --noblock_for_lock.
    let mut sc = Sched::new(Policy::default(), false, AllowBazelShutdown::Always);
    sc.submit(1, spec(Prio::P1, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    assert!(sc.on_heap(LaneKind::Main, hot, ms(0)).is_empty());
    assert_eq!(sc.jobs(None, ms(0), 0).len(), 1, "no shutdown queued behind a P1 job");
    let p1 = one(&sc.poll(ms(0)));
    finish(&mut sc, p1, 0, ms(100));
    sc.on_heap(LaneKind::Main, hot, ms(100));
    assert!(starts(&sc.poll(ms(2099))).is_empty(), "P2 quiet period");
    let sd = one(&sc.poll(ms(2100)));
    assert_eq!((sd.work, sd.noblock), (Work::Shutdown(ShutdownWhy::MainAlways), true));
    // Lock held → skipped (the next probe tries again).
    let (o, _) = sc.on_exit(sd.job, sd.run, exit(9), ms(2200)).unwrap();
    assert_eq!(o.disposition, Disposition::Final);
}

#[test]
fn analysis_cache_notification_once_per_root_and_session() {
    let mut sc = sched(false);
    let mut a = spec(Prio::P0, JobClass::Plain, LaneChoice::Main);
    a.root = Some("/r".into());
    a.session = Some(7);
    sc.submit(1, a.clone(), Work::Body, ms(0));
    sc.submit(2, a.clone(), Work::Body, ms(0));
    let mut b = a.clone();
    b.session = Some(8);
    sc.submit(3, b, Work::Body, ms(0));
    let n = sc.on_discard(1, &["--define".into()]).unwrap();
    match n {
        Action::Emit { to: Audience::Session { session: 7, root }, ev: Event::Notify { body, key, .. } } => {
            assert_eq!(root.as_deref(), Some("/r"));
            assert!(body.contains("--define"));
            assert_eq!(key.as_deref(), Some("analysis-cache:/r"));
        }
        other => panic!("{other:?}"),
    }
    assert!(sc.on_discard(2, &["--define".into()]).is_none(), "same root and session");
    assert!(sc.on_discard(3, &[]).is_some(), "another session");
    assert!(sc.on_discard(99, &[]).is_none());
}

#[test]
fn external_admission_is_p0_on_main_and_preempts_t2() {
    let mut sc = sched(true);
    sc.submit(1, spec(Prio::P2, JobClass::T2Shard, LaneChoice::Main), Work::Body, ms(0));
    let shard = one(&sc.poll(ms(0)));
    // Even if asked for the index lane at P2, an external job is P0-on-main (the driver also forces P0).
    sc.submit(2, spec(Prio::P0, JobClass::Plain, LaneChoice::Index), Work::External, ms(1000));
    assert_eq!(sc.lane_of(2), Some(LaneKind::Main));
    assert!(interrupts(&sc.poll(ms(5999))).is_empty());
    assert_eq!(interrupts(&sc.poll(ms(6000))), vec![1]);
    sc.on_exit(1, shard.run, exit(8), ms(6200)).unwrap();
    let acts = sc.poll(ms(6200));
    assert!(matches!(acts[..], [Action::Admit { job: 2, .. }]), "{acts:?}");
    assert!(sc.poll(ms(7000)).is_empty(), "the lane is held while the external process runs");
    sc.release_external(2, ms(8000));
    assert!(!sc.contains(2));
    // The shard resumes after the quiet period.
    assert!(sc.poll(ms(9999)).is_empty());
    assert_eq!(one(&sc.poll(ms(10_000))).job, 1);
    // A queued ticket that is cancelled is dropped.
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    one(&sc.poll(ms(0)));
    sc.submit(2, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::External, ms(0));
    assert_eq!(sc.cancel(2, ms(1)).1, vec![Action::Dropped { job: 2, work: Work::External }]);
}

#[test]
fn query_server_switch_moves_queued_index_jobs() {
    let mut sc = sched(false);
    sc.submit(1, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    one(&sc.poll(ms(0)));
    sc.submit(2, spec(Prio::P1, JobClass::Plain, LaneChoice::Index), Work::Body, ms(0));
    sc.submit(3, spec(Prio::P1, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    assert_eq!(sc.lane_of(2), Some(LaneKind::Main));
    sc.set_qob_enabled(true, ms(10));
    assert_eq!(sc.lane_of(2), Some(LaneKind::Qob));
    assert_eq!(sc.lane_of(3), Some(LaneKind::Main));
    let s = one(&sc.poll(ms(10)));
    assert_eq!((s.job, s.lane), (2, LaneKind::Qob));
}

#[test]
fn job_listing() {
    let mut sc = sched(false);
    let mut a = spec(Prio::P2, JobClass::T2Shard, LaneChoice::Main);
    a.root = Some("/r".into());
    sc.submit(1, a, Work::Body, ms(0));
    sc.submit(2, spec(Prio::P0, JobClass::Plain, LaneChoice::Main), Work::Body, ms(0));
    let s = one(&sc.poll(ms(0)));
    assert_eq!(s.job, 2);
    sc.on_heap(LaneKind::Main, HeapProbe::default(), ms(0));
    let jobs = sc.jobs(None, ms(1500), 10_000);
    assert_eq!(jobs.iter().map(|j| j.job).collect::<Vec<_>>(), vec![2, 1], "running first");
    assert_eq!(jobs[0].started_ms, Some(8500));
    assert_eq!(jobs[1].started_ms, None);
    assert_eq!(jobs[1].priority, gd_proto::Priority::P2Background);
    assert_eq!(sc.jobs(Some("/r"), ms(0), 0).len(), 1);
    assert!(Sched::is_internal(u64::MAX - 1));
    assert!(!Sched::is_internal(1));
    let v = sc.view(LaneKind::Main);
    assert_eq!((v.running, v.queued), (Some(2), 1));
}

// ------------------------------------------------------------------------------------------------ driver helpers

mod driver {
    use super::super::*;
    use crate::config::{BazelProgramSetting, DaemonToml};
    use gd_bazel_cli::startup::HeapProbe;
    use gd_proto::{JobInfo, JobKind, Priority, WorkspaceStatus};
    use std::os::unix::fs::PermissionsExt;

    fn exe(dir: &Path, name: &str) {
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn program_resolution() {
        let d = std::env::temp_dir().join(format!("gdd-lanes-prog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        exe(&a, "bazelisk");
        std::fs::write(b.join("bazel"), "not executable").unwrap();
        let path = format!("{}:{}", b.display(), a.display());
        assert_eq!(resolve_program(None, BazelProgramSetting::Auto, &path), Some(a.join("bazelisk")));
        assert_eq!(resolve_program(None, BazelProgramSetting::Bazel, &path), None, "not executable");
        exe(&b, "bazel");
        assert_eq!(resolve_program(None, BazelProgramSetting::Auto, &path), Some(b.join("bazel")), "bazel first");
        assert_eq!(resolve_program(None, BazelProgramSetting::Bazelisk, &path), Some(a.join("bazelisk")));
        assert_eq!(
            resolve_program(Some("/opt/bazel"), BazelProgramSetting::Bazelisk, &path),
            Some(PathBuf::from("/opt/bazel")),
            "daemon.toml wins"
        );
        assert_eq!(resolve_program(Some("relative"), BazelProgramSetting::Bazel, ""), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn config_for_daemon() {
        let toml = DaemonToml::parse(
            "bazel = \"/opt/b/bazel\"\nqob_heap_mib = 3000\n[env]\nJAVA_HOME = \"/jdk\"\n[settings]\nquery_server = \"separate\"\n",
        )
        .unwrap();
        let c = LanesConfig::for_daemon(Path::new("/ws"), Path::new("/st"), &toml, "");
        assert_eq!(c.program, PathBuf::from("/opt/b/bazel"));
        assert_eq!(c.qob_heap_mib, 3000);
        assert_eq!(c.env, vec![("JAVA_HOME".to_string(), "/jdk".to_string())]);
        assert_eq!(c.query_server, QueryServer::Separate);
        assert_eq!(c.allow_shutdown, AllowBazelShutdown::Ask);
        let mut expected = vec!["--output_base=/st/qob", "--max_idle_secs=600", "--host_jvm_args=-Xmx3000m"];
        expected.extend(gd_bazel_cli::startup::QobPriority::for_host().options());
        assert_eq!(c.qob_startup().options(), expected);
        let d = LanesConfig::for_daemon(Path::new("/ws"), Path::new("/st"), &DaemonToml::default(), "");
        assert_eq!(d.query_server, QueryServer::Main, "§16.6: qob is opt-in");
        assert_eq!(d.program, PathBuf::from("bazel"));
    }

    fn job(id: u64, started: Option<u64>) -> JobInfo {
        JobInfo { job: id, started_ms: started, priority: Priority::P2Background, ..Default::default() }
    }

    #[test]
    fn status_contribution() {
        let snap = LanesSnapshot {
            main: LaneView {
                running: Some(1),
                queued: 1,
                lock_holder: Some(99),
                heap: Some(HeapProbe { used_mb: Some(700), max_mb: Some(1000), server_pid: Some(5) }),
            },
            qob: LaneView {
                heap: Some(HeapProbe { used_mb: Some(70), max_mb: Some(4096), server_pid: Some(6) }),
                ..Default::default()
            },
            qob_enabled: true,
            jobs: vec![job(1, Some(10)), job(2, None)],
        };
        let mut st = WorkspaceStatus::default();
        fill_status(&snap, &mut st);
        assert_eq!(st.running.as_ref().map(|j| j.job), Some(1));
        assert_eq!(st.queued.iter().map(|j| j.job).collect::<Vec<_>>(), vec![2]);
        assert!(st.busy);
        assert_eq!(
            (st.bazel.heap_used_mb, st.bazel.heap_max_mb, st.bazel.server_pid),
            (Some(700), Some(1000), Some(5))
        );
        assert_eq!(st.bazel.lock_holder.as_deref(), Some("pid 99"));
        let q = st.bazel.qob.unwrap();
        assert_eq!((q.heap_used_mb, q.heap_max_mb, q.server_pid), (Some(70), Some(4096), Some(6)));
        // Values filled by others are kept; no qob section when qob is off and never probed.
        let mut st = WorkspaceStatus::default();
        st.bazel.server_pid = Some(1);
        fill_status(&LanesSnapshot::default(), &mut st);
        assert_eq!(st.bazel.server_pid, Some(1));
        assert!(st.bazel.qob.is_none());
        assert!(!st.busy);
    }

    /// A full T1 queues hundreds of shards: `status` (16 KiB, not pageable, §4.9) still encodes.
    #[test]
    fn status_queued_list_is_bounded() {
        let long_root = format!("/{}", "r".repeat(1000));
        let jobs: Vec<JobInfo> = std::iter::once(job(1, Some(10)))
            .chain((2..5000).map(|i| JobInfo {
                title: format!("Index shard {i} of 5000 ({})", "x".repeat(100)),
                root: long_root.clone(),
                ..job(i, None)
            }))
            .collect();
        let snap = LanesSnapshot { jobs, ..Default::default() };
        let mut st = WorkspaceStatus::default();
        fill_status(&snap, &mut st);
        assert!(!st.queued.is_empty() && st.queued.len() <= STATUS_QUEUED_MAX);
        assert_eq!(st.queued[0].job, 2, "start order kept");
        assert!(serde_json::to_vec(&st).unwrap().len() < 12 * 1024);
        let small: Vec<JobInfo> = (1..200).map(|i| job(i, None)).collect();
        let mut st = WorkspaceStatus::default();
        fill_status(&LanesSnapshot { jobs: small, ..Default::default() }, &mut st);
        assert_eq!(st.queued.len(), STATUS_QUEUED_MAX);
        assert!(st.busy);
    }

    /// A program that does not exist: the attempt ends with an error, the job is done, nothing leaks.
    #[test]
    fn spawn_failure_and_stop() {
        let d = std::env::temp_dir().join(format!("gdd-lanes-drv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let cfg = LanesConfig::new(&d, d.join("state"), d.join("no-such-bazel"));
        let lanes = Lanes::start(cfg, Arc::new(NullSink)).unwrap();
        struct Info(Arc<Mutex<Vec<AttemptEnd>>>);
        impl JobBody for Info {
            fn command(&mut self, _cx: &AttemptCx<'_>) -> Result<gd_bazel_cli::Invocation, String> {
                Ok(gd_bazel_cli::startup::heap_probe())
            }
            fn finished(&mut self, end: &AttemptEnd) -> After {
                self.0.lock().unwrap().push(end.clone());
                After::Done
            }
        }
        let ends = Arc::new(Mutex::new(Vec::new()));
        lanes.submit(JobSpec::new(JobKind::Command, "info", Prio::P0), Box::new(Info(ends.clone())));
        assert!(lanes.wait_idle(Duration::from_secs(5)));
        let e = ends.lock().unwrap()[0].clone();
        assert_eq!((e.status, e.code, e.attempt), (BazelStatus::Fatal, None, 1));
        assert!(e.error.unwrap().contains("cannot start"));
        lanes.shutdown();
        // After the stop, submissions are refused (the body hears "cancelled").
        let late = Arc::new(Mutex::new(Vec::new()));
        lanes.submit(JobSpec::new(JobKind::Command, "late", Prio::P0), Box::new(Info(late.clone())));
        assert!(!lanes.busy());
        assert!(late.lock().unwrap()[0].cancelled, "told at once");
        let t = lanes.admit(JobSpec::new(JobKind::Build, "late", Prio::P0), None);
        assert!(!t.wait_admitted(Duration::from_millis(50)));
        assert!(t.cancelled());
        drop(lanes);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
