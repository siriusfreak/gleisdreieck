//! The engine loop of `gd-cli`: calls `Engine::tick(root)` with real sleeps of `Tick::next_tick_ms` (the plugin's
//! per-root timer, §3.4) until the root is idle, collecting every effect.

use crate::hostio::StdHostIo;
use gd_engine::{Effect, Engine, JobId, JobKind, Request, Settings, Tick};
use std::time::{Duration, Instant};

/// Sleep when the engine asks for no timer but is still busy (should not happen; defensive).
const IDLE_BUSY_MS: u32 = 250;

/// Loop options.
#[derive(Debug, Clone, Default)]
pub struct Drive {
    /// Give up (cancel the active job, then stop) after this long.
    pub timeout: Option<Duration>,
    /// Cancel the active job once this much time has passed (`--cancel-after`, U-6 checks).
    pub cancel_after: Option<Duration>,
    /// Print status changes and engine log lines to stderr.
    pub verbose: bool,
}

/// What a drive produced.
#[derive(Debug, Clone, Default)]
pub struct Driven {
    /// All effects in order (including the ones passed in as `first`).
    pub effects: Vec<Effect>,
    /// The loop stopped because of the timeout.
    pub timed_out: bool,
    /// A cancel was submitted for this job.
    pub cancelled: Option<JobId>,
}

impl Driven {
    /// `(kind, ok)` of every finished job.
    pub fn finished(&self) -> Vec<(JobKind, bool)> {
        self.effects
            .iter()
            .filter_map(|e| match e {
                Effect::JobFinished { kind, ok, .. } => Some((*kind, *ok)),
                _ => None,
            })
            .collect()
    }

    /// Whether every finished job succeeded (and at least one finished).
    pub fn all_ok(&self) -> bool {
        let f = self.finished();
        !f.is_empty() && f.iter().all(|(_, ok)| *ok) && !self.timed_out
    }
}

fn echo(e: &Effect, last_status: &mut String) {
    match e {
        Effect::Status { text, .. } if text != last_status => {
            eprintln!("gd-cli: [{text}]");
            last_status.clone_from(text);
        }
        Effect::Output { text, .. } => {
            for l in text.lines().filter(|l| l.starts_with("[gleisdreieck]")) {
                eprintln!("gd-cli: {l}");
            }
        }
        Effect::Notify { level, title, body, .. } => eprintln!("gd-cli: notification ({level:?}) {title}: {body}"),
        Effect::JobFinished { kind, ok, .. } => eprintln!("gd-cli: job {kind:?} finished, ok={ok}"),
        _ => {}
    }
}

/// Ticks `root` until no timer is requested and nothing is busy, starting from the tick `first` (the result of
/// `open_project` / `submit`).
pub fn drive(engine: &mut Engine, io: &mut StdHostIo, root: &str, s: &Settings, first: Tick, opts: &Drive) -> Driven {
    let start = Instant::now();
    let mut out = Driven::default();
    let mut last_status = String::new();
    let mut next = first.next_tick_ms;
    for e in &first.effects {
        if opts.verbose {
            echo(e, &mut last_status);
        }
    }
    out.effects.extend(first.effects);
    loop {
        if next.is_none() && !engine.busy(root) {
            break;
        }
        std::thread::sleep(Duration::from_millis(u64::from(next.unwrap_or(IDLE_BUSY_MS))));
        let elapsed = start.elapsed();
        let cancel_due = opts.cancel_after.is_some_and(|c| elapsed >= c) && out.cancelled.is_none();
        let timed_out = opts.timeout.is_some_and(|t| elapsed >= t);
        if (cancel_due || timed_out)
            && let Some((job, _)) = engine.project(root).and_then(|p| p.active_job)
            && out.cancelled.is_none()
        {
            out.cancelled = Some(job);
            if let Ok((_, t)) = engine.submit(io, root, s, Request::Cancel(job)) {
                for e in &t.effects {
                    if opts.verbose {
                        echo(e, &mut last_status);
                    }
                }
                out.effects.extend(t.effects);
            }
        }
        if timed_out && opts.timeout.is_some_and(|t| elapsed >= t + Duration::from_secs(30)) {
            out.timed_out = true;
            break;
        }
        let t = engine.tick(io, root, s);
        for e in &t.effects {
            if opts.verbose {
                echo(e, &mut last_status);
            }
        }
        out.effects.extend(t.effects);
        next = t.next_tick_ms;
        if timed_out && next.is_none() && !engine.busy(root) {
            out.timed_out = true;
            break;
        }
    }
    out
}
