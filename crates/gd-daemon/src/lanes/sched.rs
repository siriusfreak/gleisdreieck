//! The scheduler's state machine (docs/DESIGN-v3-daemon.md §5.3.1–§5.3.5, D23, D26, D28): two lanes (`main`, `qob`),
//! each with at most one running command; priorities P0/P1/P2; preemption of P2 shards; `--noblock_for_lock` and
//! exit-9 reroute/park; exit-39 retry; the 250 ms P2 gap on main; heap probes and the shutdown policy of both lanes;
//! the "discarding analysis cache" notification.
//!
//! Pure and deterministic: every method takes the scheduler time `now` (a [`super::clock::Clock`] reading) and returns
//! [`Action`]s that the driver thread (`lanes/mod.rs`) executes with the process runner. Nothing here spawns, signals
//! or sleeps, so the rules are tested with a manual clock at their exact thresholds (`lanes/tests.rs`).

use crate::config::AllowBazelShutdown;
use crate::security::argv::LaneKind;
use gd_bazel_cli::BazelStatus;
use gd_bazel_cli::startup::HeapProbe;
use gd_proto::{Event, JobId, JobInfo, JobKind, Level, Phase, Priority, UiAction};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// Scheduling priority (§5.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Prio {
    /// Interactive: user builds/tests/commands, MCP `bazel.query`, T3 batches, `sync.start{interactive}`. FIFO, always
    /// next on its lane; waits for the server lock.
    P0,
    /// Incremental: lazy package queries, T1 deltas, quick sync on open. Next when no P0 waits on the lane.
    P1,
    /// Background: full T1 shards, T2 shards, external-repo indexing, heap probes. Only when no P0/P1 waited on the
    /// lane for the quiet period (2 s).
    P2,
}

impl Prio {
    /// Wire value.
    pub fn wire(self) -> Priority {
        match self {
            Self::P0 => Priority::P0Interactive,
            Self::P1 => Priority::P1Incremental,
            Self::P2 => Priority::P2Background,
        }
    }
}

/// What preemption rule applies to a running P2 job (§5.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobClass {
    /// Not preempted.
    Plain,
    /// A full-T1 shard: interrupted when a P0 job waited 2 s or a P1 job 500 ms on the same lane; requeued (shards are
    /// idempotent, §5.6.3 attempt tags). On `qob` a heap probe follows every shard.
    T1Shard,
    /// A T2 shard: interrupted when a P0 job waited 5 s; requeued at the head of P2. On main a heap probe follows.
    T2Shard,
}

/// Which lane a job wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LaneChoice {
    /// The main output base (builds, T2, T3, `bazel info`, …).
    Main,
    /// The index lane: `qob` when `queryServer = separate`, else main (T1 work, MCP `bazel.query`).
    Index,
}

/// A job as the scheduler sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSpec {
    /// Kind (for `job.list` / status).
    pub kind: JobKind,
    /// Title (status, `job.list`).
    pub title: String,
    /// Priority.
    pub priority: Prio,
    /// Preemption class.
    pub class: JobClass,
    /// Lane.
    pub lane: LaneChoice,
    /// Root that submitted it (routing of notifications; cancelled with the root).
    pub root: Option<String>,
    /// Owning session.
    pub session: Option<u64>,
    /// A P1 T1 job: on exit 9 on main, move it to `qob` when `qob` is enabled (§5.3.3), else park it.
    pub reroute_to_qob: bool,
    /// Exit 9 goes to the job instead of parking it (and a P0 job on main also uses `--noblock_for_lock`): MCP
    /// `bazel.query` answers `Busy` (§4.9).
    pub fail_on_lock: bool,
    /// Probe the lane's heap after this job (e.g. the last shard of a full T1 on main, §5.3.5).
    pub probe_heap_after: bool,
}

impl JobSpec {
    /// A job with the defaults of its priority: plain class, main lane, no root.
    pub fn new(kind: JobKind, title: impl Into<String>, priority: Prio) -> JobSpec {
        JobSpec {
            kind,
            title: title.into(),
            priority,
            class: JobClass::Plain,
            lane: LaneChoice::Main,
            root: None,
            session: None,
            reroute_to_qob: false,
            fail_on_lock: false,
            probe_heap_after: false,
        }
    }
}

/// Why the scheduler shuts a Bazel server down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShutdownWhy {
    /// `qob` heap above the threshold (§5.3.5): cheap, `qob` holds no user state.
    QobHeap,
    /// `qob` crashed (exit 33/37, §3.7): restart it before the retry.
    QobCrash,
    /// The user answered [Restart Bazel] to the heap notification (`allowBazelShutdown = ask`).
    MainAsked,
    /// `allowBazelShutdown = always`, no P0/P1 job queued and the lock free (`--noblock_for_lock`).
    MainAlways,
}

/// What a job runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Work {
    /// A daemon-native command built by the job's body.
    Body,
    /// A process spawned by somebody else (gd-engine through `DaemonHostIo`), admitted as P0 on main (§5.9).
    External,
    /// `info used-heap-size-after-gc max-heap-size server_pid` (§5.3.5).
    Probe,
    /// `shutdown` of the lane's server.
    Shutdown(ShutdownWhy),
}

impl Work {
    fn maintenance(self) -> bool {
        matches!(self, Work::Probe | Work::Shutdown(_))
    }
}

/// Timing policy (§5.3.2–§5.3.5). Tests shrink nothing: they use a manual or scaled clock instead.
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    /// A P0 job waiting this long interrupts a running P2 T1 shard.
    pub p0_preempts_t1: Duration,
    /// A P1 job waiting this long interrupts a running P2 T1 shard.
    pub p1_preempts_t1: Duration,
    /// A P0 job waiting this long interrupts a running T2 shard.
    pub p0_preempts_t2: Duration,
    /// P2 starts only when no P0/P1 job was queued or running on the lane for this long.
    pub p2_quiet: Duration,
    /// Gap between consecutive P2 commands on main (an external client blocked in Bazel's `flock` gets the lock).
    pub p2_gap: Duration,
    /// A P1 job that hit exit 9 is retried after this long.
    pub park_p1: Duration,
    /// A P2 job that hit exit 9 is requeued after this long.
    pub park_p2: Duration,
    /// SIGINT → SIGKILL to the process group (§4.7, §5.3.4).
    pub kill_after: Duration,
    /// Heap above this fraction of the max triggers the lane's policy (§5.3.5).
    pub heap_threshold: f64,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            p0_preempts_t1: Duration::from_secs(2),
            p1_preempts_t1: Duration::from_millis(500),
            p0_preempts_t2: Duration::from_secs(5),
            p2_quiet: Duration::from_secs(2),
            p2_gap: Duration::from_millis(250),
            park_p1: Duration::from_secs(5),
            park_p2: Duration::from_secs(15),
            kill_after: Duration::from_secs(5),
            heap_threshold: 0.70,
        }
    }
}

/// Who receives an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Audience {
    /// Every session (workspace-level).
    All,
    /// Sessions that have this root open.
    Root(String),
    /// One session.
    Session {
        /// Session id.
        session: u64,
        /// Root of the event.
        root: Option<String>,
    },
}

/// Plugin command of the heap notification's buttons (`arg = None` → restart, `arg = "no"` → not now). The plugin
/// answers with `bazel.command{args: ["shutdown"]}` or ignores it; the daemon also accepts `Lanes::heap_reply`.
pub const HEAP_ACTION_COMMAND: &str = "daemon-bazel-restart";
/// Dedupe key of the heap notification.
pub const HEAP_NOTIFY_KEY: &str = "bazel-heap";

/// What the driver must do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Spawn attempt `attempt` of `job` on `lane` as run `run` (startup with `--noblock_for_lock` when `noblock`).
    Start {
        /// Job.
        job: JobId,
        /// Run id (unique per process; the journal's `job` field).
        run: u64,
        /// Lane.
        lane: LaneKind,
        /// 1-based attempt.
        attempt: u32,
        /// Add `--noblock_for_lock`.
        noblock: bool,
        /// What to run.
        work: Work,
    },
    /// Admit an external job (its owner spawns the process now).
    Admit {
        /// Job.
        job: JobId,
        /// Run id.
        run: u64,
    },
    /// SIGINT to the run's process group (external: set the ticket's cancel flag, SIGINT its pid if known).
    Interrupt {
        /// Job.
        job: JobId,
        /// Run.
        run: u64,
    },
    /// SIGKILL to the run's process group.
    Kill {
        /// Job.
        job: JobId,
        /// Run.
        run: u64,
    },
    /// A queued job was cancelled before it ran (tell its body / ticket).
    Dropped {
        /// Job.
        job: JobId,
        /// What it was.
        work: Work,
    },
    /// An event for the plugin(s).
    Emit {
        /// Receivers.
        to: Audience,
        /// Event.
        ev: Event,
    },
}

/// How an attempt's exit was handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// The scheduler is done with the attempt; the body decides (`After::Done` / `After::Again`).
    Final,
    /// Preempted (SIGINT): requeued, the body sees the next attempt later.
    Requeued,
    /// Exit 9 on main: moved to `qob` (P1 T1 job, `qob` enabled).
    Rerouted,
    /// Exit 9: parked, retried after the given time.
    Parked {
        /// Retry delay.
        retry_in: Duration,
    },
    /// Exit 39 (remote cache evicted): retried once at once.
    Retry39,
}

/// An attempt's process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exit {
    /// Status (exit code mapped per command; `Killed` for a signal).
    pub status: BazelStatus,
    /// Raw exit code.
    pub code: Option<i32>,
    /// Lock holder named by Bazel's "Another command (pid=N)" line.
    pub lock_holder: Option<u32>,
}

/// What [`Sched::on_exit`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitOutcome {
    /// Disposition.
    pub disposition: Disposition,
    /// The job was cancelled (no requeue whatever the status).
    pub cancelled: bool,
    /// The attempt was stopped by preemption.
    pub preempted: bool,
    /// Lane it ran on.
    pub lane: LaneKind,
    /// Its attempt number.
    pub attempt: u32,
    /// Scheduler time it ran.
    pub elapsed: Duration,
    /// What it was.
    pub work: Work,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Preempt,
    Cancel,
}

#[derive(Debug, Clone, PartialEq)]
enum State {
    Queued { since: Duration },
    Parked { until: Duration },
    Running { run: u64, started: Duration, stop: Option<Stop>, kill_at: Option<Duration>, killed: bool },
    Finishing,
}

#[derive(Debug, Clone)]
struct Entry {
    spec: JobSpec,
    work: Work,
    lane: LaneKind,
    state: State,
    order: i64,
    attempt: u32,
    retried_39: bool,
    cancelled: bool,
    noblock: bool,
}

impl Entry {
    fn hi(&self) -> bool {
        self.spec.priority < Prio::P2
    }

    fn key(&self) -> (Prio, bool, i64) {
        (self.spec.priority, !self.work.maintenance(), self.order)
    }
}

#[derive(Debug, Clone, Default)]
struct LaneSt {
    running: Option<JobId>,
    last_hi: Option<Duration>,
    last_p2_end: Option<Duration>,
    lock_holder: Option<u32>,
    heap: Option<HeapProbe>,
}

/// One lane as `status` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LaneView {
    /// The running job.
    pub running: Option<JobId>,
    /// Queued (incl. parked) jobs.
    pub queued: usize,
    /// Another client holds the server lock (pid from Bazel's message).
    pub lock_holder: Option<u32>,
    /// Last heap probe.
    pub heap: Option<HeapProbe>,
}

/// The scheduler state machine.
#[derive(Debug)]
pub struct Sched {
    policy: Policy,
    qob_enabled: bool,
    allow_shutdown: AllowBazelShutdown,
    jobs: BTreeMap<JobId, Entry>,
    main: LaneSt,
    qob: LaneSt,
    next_run: u64,
    tail: i64,
    head: i64,
    main_asked: bool,
    discards: BTreeSet<(String, u64)>,
}

fn ms(d: Duration) -> u64 {
    d.as_millis().min(u128::from(u64::MAX)) as u64
}

impl Sched {
    /// A scheduler with `qob` enabled or not (`queryServer`) and the main-server shutdown policy.
    pub fn new(policy: Policy, qob_enabled: bool, allow_shutdown: AllowBazelShutdown) -> Sched {
        Sched {
            policy,
            qob_enabled,
            allow_shutdown,
            jobs: BTreeMap::new(),
            main: LaneSt::default(),
            qob: LaneSt::default(),
            next_run: 1,
            tail: 0,
            head: 0,
            main_asked: false,
            discards: BTreeSet::new(),
        }
    }

    /// The policy.
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    fn lane(&self, l: LaneKind) -> &LaneSt {
        match l {
            LaneKind::Main => &self.main,
            LaneKind::Qob => &self.qob,
        }
    }

    fn lane_mut(&mut self, l: LaneKind) -> &mut LaneSt {
        match l {
            LaneKind::Main => &mut self.main,
            LaneKind::Qob => &mut self.qob,
        }
    }

    fn tail_order(&mut self) -> i64 {
        self.tail += 1;
        self.tail
    }

    fn head_order(&mut self) -> i64 {
        self.head -= 1;
        self.head
    }

    fn lane_for(&self, choice: LaneChoice) -> LaneKind {
        match choice {
            LaneChoice::Index if self.qob_enabled => LaneKind::Qob,
            _ => LaneKind::Main,
        }
    }

    /// `queryServer` changed: queued index jobs move to the lane they now belong to (running ones finish where they
    /// are; maintenance jobs stay).
    pub fn set_qob_enabled(&mut self, on: bool, now: Duration) {
        self.qob_enabled = on;
        let target = self.lane_for(LaneChoice::Index);
        for e in self.jobs.values_mut() {
            if e.work == Work::Body
                && e.spec.lane == LaneChoice::Index
                && e.lane != target
                && matches!(e.state, State::Queued { .. } | State::Parked { .. })
            {
                e.lane = target;
                e.state = State::Queued { since: now };
            }
        }
    }

    /// Whether `qob` is enabled.
    pub fn qob_enabled(&self) -> bool {
        self.qob_enabled
    }

    /// `allowBazelShutdown` changed.
    pub fn set_allow_shutdown(&mut self, a: AllowBazelShutdown) {
        self.allow_shutdown = a;
    }

    /// Queues a job under the id `job` (ids are allocated by the caller, unique).
    pub fn submit(&mut self, job: JobId, spec: JobSpec, work: Work, now: Duration) {
        let lane = if work == Work::External { LaneKind::Main } else { self.lane_for(spec.lane) };
        let order = self.tail_order();
        if spec.priority < Prio::P2 {
            self.lane_mut(lane).last_hi = Some(now);
        }
        self.jobs.insert(
            job,
            Entry {
                spec,
                work,
                lane,
                state: State::Queued { since: now },
                order,
                attempt: 0,
                retried_39: false,
                cancelled: false,
                noblock: false,
            },
        );
    }

    fn enqueue_internal(&mut self, lane: LaneKind, work: Work, prio: Prio, now: Duration) {
        let exists = self
            .jobs
            .values()
            .any(|e| e.lane == lane && e.work == work && !matches!(e.state, State::Running { .. } | State::Finishing));
        if exists {
            return;
        }
        let id = self.internal_id();
        let title = match work {
            Work::Probe => "Bazel heap probe".to_string(),
            _ => format!("Restart the {} Bazel server", if lane == LaneKind::Qob { "query" } else { "main" }),
        };
        let mut spec = JobSpec::new(JobKind::Index, title, prio);
        spec.lane = if lane == LaneKind::Qob { LaneChoice::Index } else { LaneChoice::Main };
        let order = self.head_order();
        if prio < Prio::P2 {
            self.lane_mut(lane).last_hi = Some(now);
        }
        self.jobs.insert(
            id,
            Entry {
                spec,
                work,
                lane,
                state: State::Queued { since: now },
                order,
                attempt: 0,
                retried_39: false,
                cancelled: false,
                noblock: false,
            },
        );
    }

    /// Internal jobs use ids from the top of the range (the driver allocates from 1 upwards).
    fn internal_id(&self) -> JobId {
        let mut id = u64::MAX - 1;
        while self.jobs.contains_key(&id) {
            id -= 1;
        }
        id
    }

    /// Whether `job` is an internal (maintenance) job id.
    pub fn is_internal(job: JobId) -> bool {
        job > u64::MAX - (1 << 20)
    }

    /// Cancels a job: a queued one is dropped ([`Action::Dropped`]), a running one is interrupted (SIGINT, SIGKILL
    /// after [`Policy::kill_after`]). Returns `false` for unknown jobs.
    pub fn cancel(&mut self, job: JobId, now: Duration) -> (bool, Vec<Action>) {
        let kill_after = self.policy.kill_after;
        let Some(e) = self.jobs.get_mut(&job) else { return (false, Vec::new()) };
        e.cancelled = true;
        match &mut e.state {
            State::Queued { .. } | State::Parked { .. } => {
                let work = e.work;
                self.jobs.remove(&job);
                (true, vec![Action::Dropped { job, work }])
            }
            State::Running { run, stop, kill_at, .. } => {
                if *stop == Some(Stop::Cancel) {
                    return (true, Vec::new());
                }
                let first = stop.is_none();
                *stop = Some(Stop::Cancel);
                if kill_at.is_none() {
                    *kill_at = Some(now + kill_after);
                }
                let run = *run;
                (true, if first { vec![Action::Interrupt { job, run }] } else { Vec::new() })
            }
            State::Finishing => (true, Vec::new()),
        }
    }

    /// Cancels the jobs of `root` (only P0 ones when `interactive_only`; §3.8, §8.5).
    pub fn cancel_root(&mut self, root: &str, interactive_only: bool, now: Duration) -> Vec<Action> {
        let ids: Vec<JobId> = self
            .jobs
            .iter()
            .filter(|(_, e)| e.spec.root.as_deref() == Some(root) && (!interactive_only || e.spec.priority == Prio::P0))
            .map(|(id, _)| *id)
            .collect();
        ids.into_iter().flat_map(|id| self.cancel(id, now).1).collect()
    }

    /// Cancels everything (daemon shutdown).
    pub fn cancel_all(&mut self, now: Duration) -> Vec<Action> {
        let ids: Vec<JobId> = self.jobs.keys().copied().collect();
        ids.into_iter().flat_map(|id| self.cancel(id, now).1).collect()
    }

    /// When the running P2 job of `lane` must be preempted (if a rule applies).
    fn preempt_at(&self, lane: LaneKind) -> Option<Duration> {
        let id = self.lane(lane).running?;
        let e = self.jobs.get(&id)?;
        let State::Running { stop: None, .. } = e.state else { return None };
        if e.spec.priority != Prio::P2 || e.work != Work::Body {
            return None;
        }
        let first = |prio: Prio, after: Duration| {
            self.jobs
                .values()
                .filter(|q| q.lane == lane && q.spec.priority == prio)
                .filter_map(|q| match q.state {
                    State::Queued { since } => Some(since + after),
                    _ => None,
                })
                .min()
        };
        match e.spec.class {
            JobClass::Plain => None,
            JobClass::T1Shard => {
                let a = first(Prio::P0, self.policy.p0_preempts_t1);
                let b = first(Prio::P1, self.policy.p1_preempts_t1);
                a.into_iter().chain(b).min()
            }
            JobClass::T2Shard => first(Prio::P0, self.policy.p0_preempts_t2),
        }
    }

    fn hi_waiting(&self, lane: LaneKind) -> bool {
        self.jobs
            .values()
            .any(|e| e.lane == lane && e.hi() && matches!(e.state, State::Queued { .. } | State::Parked { .. }))
    }

    /// The earliest time the head P2 job of an idle lane may start (`None` = it may not start on time grounds alone,
    /// i.e. a P0/P1 job waits; `Some(t ≤ now)` = now).
    fn p2_ready_at(&self, lane: LaneKind, maintenance: bool) -> Option<Duration> {
        if self.hi_waiting(lane) {
            return None;
        }
        let l = self.lane(lane);
        let quiet_exempt = maintenance && lane == LaneKind::Qob;
        let quiet = if quiet_exempt { None } else { l.last_hi.map(|t| t + self.policy.p2_quiet) };
        let gap = if lane == LaneKind::Main { l.last_p2_end.map(|t| t + self.policy.p2_gap) } else { None };
        Some(quiet.into_iter().chain(gap).max().unwrap_or(Duration::ZERO))
    }

    fn head_of(&self, lane: LaneKind) -> Option<(JobId, &Entry)> {
        self.jobs
            .iter()
            .filter(|(_, e)| e.lane == lane && matches!(e.state, State::Queued { .. }))
            .min_by_key(|(_, e)| e.key())
            .map(|(id, e)| (*id, e))
    }

    /// Advances the state machine to `now`: unparks, preempts, kills, starts. Call after every event.
    pub fn poll(&mut self, now: Duration) -> Vec<Action> {
        let mut out = Vec::new();
        for e in self.jobs.values_mut() {
            if let State::Parked { until } = e.state
                && until <= now
            {
                e.state = State::Queued { since: now };
            }
        }
        for lane in [LaneKind::Main, LaneKind::Qob] {
            // Quiet-period bookkeeping: any P0/P1 job present on the lane keeps it "busy".
            if self.jobs.values().any(|e| e.lane == lane && e.hi() && e.state != State::Finishing) {
                self.lane_mut(lane).last_hi = Some(now);
            }
            if let Some(at) = self.preempt_at(lane)
                && at <= now
                && let Some(id) = self.lane(lane).running
                && let Some(e) = self.jobs.get_mut(&id)
                && let State::Running { run, stop, kill_at, .. } = &mut e.state
            {
                *stop = Some(Stop::Preempt);
                *kill_at = Some(now + self.policy.kill_after);
                out.push(Action::Interrupt { job: id, run: *run });
            }
            if let Some(id) = self.lane(lane).running
                && let Some(e) = self.jobs.get_mut(&id)
                && let State::Running { run, kill_at: Some(k), killed, .. } = &mut e.state
                && *k <= now
                && !*killed
            {
                *killed = true;
                out.push(Action::Kill { job: id, run: *run });
            }
            if self.lane(lane).running.is_none() {
                out.extend(self.try_start(lane, now));
            }
        }
        out
    }

    fn try_start(&mut self, lane: LaneKind, now: Duration) -> Option<Action> {
        let (id, e) = self.head_of(lane)?;
        if e.spec.priority == Prio::P2 {
            let ready = self.p2_ready_at(lane, e.work.maintenance())?;
            if ready > now {
                return None;
            }
            if e.work == Work::Shutdown(ShutdownWhy::MainAlways) && self.hi_waiting(LaneKind::Main) {
                return None;
            }
        }
        let run = self.next_run;
        self.next_run += 1;
        let e = self.jobs.get_mut(&id)?;
        let noblock = lane == LaneKind::Main
            && match e.work {
                Work::Body => e.spec.priority != Prio::P0 || e.spec.fail_on_lock,
                Work::External => false,
                Work::Probe | Work::Shutdown(_) => true,
            };
        e.noblock = noblock;
        e.attempt += 1;
        e.state = State::Running { run, started: now, stop: None, kill_at: None, killed: false };
        let (attempt, work) = (e.attempt, e.work);
        self.lane_mut(lane).running = Some(id);
        Some(match work {
            Work::External => Action::Admit { job: id, run },
            _ => Action::Start { job: id, run, lane, attempt, noblock, work },
        })
    }

    /// The next scheduler time at which [`Sched::poll`] has something to do (`None` = only events matter).
    pub fn next_deadline(&self, now: Duration) -> Option<Duration> {
        let mut t: Vec<Duration> = Vec::new();
        for e in self.jobs.values() {
            match e.state {
                State::Parked { until } => t.push(until),
                State::Running { kill_at: Some(k), killed: false, .. } => t.push(k),
                _ => {}
            }
        }
        for lane in [LaneKind::Main, LaneKind::Qob] {
            t.extend(self.preempt_at(lane));
            if self.lane(lane).running.is_none()
                && let Some((_, e)) = self.head_of(lane)
                && e.spec.priority == Prio::P2
            {
                t.extend(self.p2_ready_at(lane, e.work.maintenance()));
            }
        }
        t.into_iter().min().map(|d| d.max(now))
    }

    fn audience(spec: &JobSpec) -> Audience {
        match (spec.session, &spec.root) {
            (Some(session), root) => Audience::Session { session, root: root.clone() },
            (None, Some(r)) => Audience::Root(r.clone()),
            (None, None) => Audience::All,
        }
    }

    /// The process of `run` ended. Returns `None` for a stale run. Follow with [`Sched::complete`] when the
    /// disposition is [`Disposition::Final`].
    pub fn on_exit(&mut self, job: JobId, run: u64, exit: Exit, now: Duration) -> Option<(ExitOutcome, Vec<Action>)> {
        let policy = self.policy.clone();
        let qob_enabled = self.qob_enabled;
        let e = self.jobs.get_mut(&job)?;
        let State::Running { run: r, started, stop, .. } = e.state else { return None };
        if r != run {
            return None;
        }
        let lane = e.lane;
        let (prio, work, attempt, noblock) = (e.spec.priority, e.work, e.attempt, e.noblock);
        let cancelled = e.cancelled || stop == Some(Stop::Cancel);
        let preempted = stop == Some(Stop::Preempt);
        let mut actions = Vec::new();
        let lock = exit.status == BazelStatus::LockHeld && noblock;
        let disposition = if cancelled {
            Disposition::Final
        } else if preempted && exit.status != BazelStatus::Success {
            Disposition::Requeued
        } else if lock && work == Work::Body && !e.spec.fail_on_lock {
            if prio == Prio::P1 && e.spec.reroute_to_qob && qob_enabled && lane == LaneKind::Main {
                Disposition::Rerouted
            } else if prio == Prio::P2 {
                Disposition::Parked { retry_in: policy.park_p2 }
            } else {
                Disposition::Parked { retry_in: policy.park_p1 }
            }
        } else if lock && work == Work::Shutdown(ShutdownWhy::MainAsked) {
            Disposition::Parked { retry_in: policy.park_p1 }
        } else if exit.status == BazelStatus::RemoteCacheEvicted && !e.retried_39 && work == Work::Body {
            Disposition::Retry39
        } else {
            Disposition::Final
        };
        let head = self.head_order();
        let e = self.jobs.get_mut(&job)?;
        match disposition {
            Disposition::Final => e.state = State::Finishing,
            Disposition::Requeued => {
                e.order = head;
                e.state = State::Queued { since: now };
            }
            Disposition::Rerouted => {
                e.lane = LaneKind::Qob;
                e.order = head;
                e.state = State::Queued { since: now };
            }
            Disposition::Parked { retry_in } => {
                e.order = head;
                e.state = State::Parked { until: now + retry_in };
            }
            Disposition::Retry39 => {
                e.retried_39 = true;
                e.order = head;
                e.state = State::Queued { since: now };
            }
        }
        let spec = e.spec.clone();
        let l = self.lane_mut(lane);
        l.running = None;
        if prio == Prio::P2 && lane == LaneKind::Main {
            l.last_p2_end = Some(now);
        }
        if prio < Prio::P2 {
            l.last_hi = Some(now);
        }
        if lock {
            l.lock_holder = exit.lock_holder.or(l.lock_holder);
            if matches!(disposition, Disposition::Parked { .. }) {
                let who = l.lock_holder.map(|p| format!(" (pid {p})")).unwrap_or_default();
                actions.push(Action::Emit {
                    to: spec.root.clone().map_or(Audience::All, Audience::Root),
                    ev: Event::Status {
                        text: format!("waiting: another Bazel command is running{who}"),
                        tooltip: format!(
                            "\"{}\" is waiting for the Bazel server lock and is retried every {} s. Builds you start \
                             in the IDE wait for the lock.",
                            spec.title,
                            match disposition {
                                Disposition::Parked { retry_in } => retry_in.as_secs(),
                                _ => 0,
                            }
                        ),
                        phase: Phase::Unknown,
                        busy: true,
                    },
                });
            }
        } else if exit.status != BazelStatus::Killed {
            l.lock_holder = None;
        }
        if disposition == Disposition::Final && !cancelled {
            // §3.7: a crashed or OOM qob server is restarted before the next command.
            if lane == LaneKind::Qob && matches!(exit.code, Some(33) | Some(37)) {
                self.enqueue_internal(LaneKind::Qob, Work::Shutdown(ShutdownWhy::QobCrash), Prio::P2, now);
            }
            if work == Work::Body {
                let probe = match (spec.class, lane) {
                    (JobClass::T1Shard, LaneKind::Qob) | (JobClass::T2Shard, LaneKind::Main) => true,
                    _ => spec.probe_heap_after,
                };
                if probe && !(lane == LaneKind::Qob && matches!(exit.code, Some(33) | Some(37))) {
                    self.enqueue_internal(lane, Work::Probe, Prio::P2, now);
                }
            }
            if let Work::Shutdown(_) = work
                && exit.status == BazelStatus::Success
            {
                self.lane_mut(lane).heap = None;
                if lane == LaneKind::Main {
                    self.main_asked = false;
                }
            }
        }
        let outcome = ExitOutcome {
            disposition,
            cancelled,
            preempted,
            lane,
            attempt,
            elapsed: now.saturating_sub(started),
            work,
        };
        Some((outcome, actions))
    }

    /// Ends a job whose last attempt was [`Disposition::Final`]: `again` requeues it at the head of its priority.
    pub fn complete(&mut self, job: JobId, again: bool, now: Duration) {
        let head = self.head_order();
        let Some(e) = self.jobs.get_mut(&job) else { return };
        if e.state != State::Finishing {
            return;
        }
        if again && !e.cancelled {
            e.order = head;
            e.state = State::Queued { since: now };
            if e.hi() {
                let lane = e.lane;
                self.lane_mut(lane).last_hi = Some(now);
            }
        } else {
            self.jobs.remove(&job);
        }
    }

    /// An external job's owner is done (process reaped, or it never spawned).
    pub fn release_external(&mut self, job: JobId, now: Duration) {
        let running = matches!(self.jobs.get(&job).map(|e| &e.state), Some(State::Running { .. }));
        if running {
            if let Some(e) = self.jobs.get_mut(&job) {
                e.state = State::Finishing;
            }
            let lane = self.jobs.get(&job).map_or(LaneKind::Main, |e| e.lane);
            let l = self.lane_mut(lane);
            l.running = None;
            l.last_hi = Some(now);
            l.lock_holder = None;
        }
        self.jobs.remove(&job);
    }

    /// A heap probe of `lane` finished (§5.3.5).
    pub fn on_heap(&mut self, lane: LaneKind, probe: HeapProbe, now: Duration) -> Vec<Action> {
        let previous = self.lane(lane).heap;
        self.lane_mut(lane).heap = Some(probe);
        let Some(ratio) = probe.ratio() else { return Vec::new() };
        let over = ratio > self.policy.heap_threshold;
        match lane {
            LaneKind::Qob => {
                if over {
                    self.enqueue_internal(LaneKind::Qob, Work::Shutdown(ShutdownWhy::QobHeap), Prio::P2, now);
                }
                Vec::new()
            }
            LaneKind::Main => {
                if previous.and_then(|p| p.server_pid) != probe.server_pid && probe.server_pid.is_some() {
                    self.main_asked = false;
                }
                if !over {
                    self.main_asked = false;
                    return Vec::new();
                }
                match self.allow_shutdown {
                    AllowBazelShutdown::Never => Vec::new(),
                    AllowBazelShutdown::Always => {
                        if !self.hi_waiting(LaneKind::Main) {
                            self.enqueue_internal(
                                LaneKind::Main,
                                Work::Shutdown(ShutdownWhy::MainAlways),
                                Prio::P2,
                                now,
                            );
                        }
                        Vec::new()
                    }
                    AllowBazelShutdown::Ask => {
                        if self.main_asked {
                            return Vec::new();
                        }
                        self.main_asked = true;
                        vec![Action::Emit { to: Audience::All, ev: heap_notify(&probe) }]
                    }
                }
            }
        }
    }

    /// The user answered the heap notification: [Restart Bazel] queues a main-server shutdown (with
    /// `--noblock_for_lock`; parked while the lock is held); [Not now] keeps the server until the heap drops below
    /// the threshold or the server changes. Returns whether a shutdown was queued.
    pub fn heap_reply(&mut self, restart: bool, now: Duration) -> bool {
        if !restart {
            return false;
        }
        self.enqueue_internal(LaneKind::Main, Work::Shutdown(ShutdownWhy::MainAsked), Prio::P1, now);
        true
    }

    /// Bazel printed "discarding analysis cache" during `job`: one `Notify` per root and session (§5.3.5).
    pub fn on_discard(&mut self, job: JobId, flags: &[String]) -> Option<Action> {
        let e = self.jobs.get(&job)?;
        let key = (e.spec.root.clone().unwrap_or_default(), e.spec.session.unwrap_or(0));
        if !self.discards.insert(key) {
            return None;
        }
        let named = if flags.is_empty() { "a build option".to_string() } else { flags.join(", ") };
        Some(Action::Emit {
            to: Self::audience(&e.spec),
            ev: Event::Notify {
                level: Level::Warning,
                title: "Bazel discarded its analysis cache".into(),
                body: format!(
                    "Your sync flags differ from your build flags ({named} changed); each analysis discards Bazel's \
                     analysis cache, so your next build re-analyses. Move configuration flags from sync_flags to \
                     build_flags in the project view."
                ),
                actions: Vec::new(),
                key: Some(format!("analysis-cache:{}", e.spec.root.clone().unwrap_or_default())),
            },
        })
    }

    /// Whether any job is queued, parked or running (idle exit, upgrade).
    pub fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// Whether `job` is known (queued, parked, running).
    pub fn contains(&self, job: JobId) -> bool {
        self.jobs.contains_key(&job)
    }

    /// The spec of a job.
    pub fn spec(&self, job: JobId) -> Option<&JobSpec> {
        self.jobs.get(&job).map(|e| &e.spec)
    }

    /// Lane view.
    pub fn view(&self, lane: LaneKind) -> LaneView {
        let l = self.lane(lane);
        LaneView {
            running: l.running,
            queued: self
                .jobs
                .values()
                .filter(|e| e.lane == lane && matches!(e.state, State::Queued { .. } | State::Parked { .. }))
                .count(),
            lock_holder: l.lock_holder,
            heap: l.heap,
        }
    }

    /// Jobs for `job.list`/`status` (running first, then queued in start order), internal ones excluded.
    /// `wall_now_ms` converts scheduler time to ms since the epoch.
    pub fn jobs(&self, root: Option<&str>, now: Duration, wall_now_ms: u64) -> Vec<JobInfo> {
        let mut v: Vec<(u8, (Prio, bool, i64), JobInfo)> = self
            .jobs
            .iter()
            .filter(|(id, e)| !Self::is_internal(**id) && root.is_none_or(|r| e.spec.root.as_deref() == Some(r)))
            .map(|(id, e)| {
                let started_ms = match e.state {
                    State::Running { started, .. } => Some(wall_now_ms.saturating_sub(ms(now.saturating_sub(started)))),
                    _ => None,
                };
                let rank = u8::from(started_ms.is_none());
                (
                    rank,
                    e.key(),
                    JobInfo {
                        job: *id,
                        kind: e.spec.kind,
                        title: e.spec.title.clone(),
                        priority: e.spec.priority.wire(),
                        root: e.spec.root.clone().unwrap_or_default(),
                        started_ms,
                        session: e.spec.session.unwrap_or(0),
                    },
                )
            })
            .collect();
        v.sort_by_key(|a| (a.0, a.1));
        v.into_iter().map(|(_, _, j)| j).collect()
    }

    /// The lane a queued/running job is on.
    pub fn lane_of(&self, job: JobId) -> Option<LaneKind> {
        self.jobs.get(&job).map(|e| e.lane)
    }
}

/// "Bazel is using n GB of m GB. …" (§5.3.5) with [Restart Bazel] [Not now].
pub fn heap_notify(p: &HeapProbe) -> Event {
    let gb = |mb: Option<u64>| mb.map_or("?".to_string(), |m| format!("{:.1}", m as f64 / 1024.0));
    Event::Notify {
        level: Level::Warning,
        title: "Bazel memory".into(),
        body: format!(
            "Bazel is using {} GB of {} GB. Restart the Bazel server to free memory? Your next build will re-analyse.",
            gb(p.used_mb),
            gb(p.max_mb)
        ),
        actions: vec![
            UiAction { label: "Restart Bazel".into(), command: HEAP_ACTION_COMMAND.into(), arg: None },
            UiAction { label: "Not now".into(), command: HEAP_ACTION_COMMAND.into(), arg: Some("no".into()) },
        ],
        key: Some(HEAP_NOTIFY_KEY.into()),
    }
}
