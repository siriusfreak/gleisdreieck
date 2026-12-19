//! The engine thread (docs/DESIGN-v3-daemon.md §5.2, §5.9, D28; WP24b): owns `gd_engine::Engine` (with
//! `Limits::native()`) and [`DaemonHostIo`] and runs **only** user-initiated work — builds (`build.start`), Run Anything
//! / `start_run` fallback commands (`bazel.command`) — the v2.1 build + diagnostics behaviour. Syncs, T1, T3, heap
//! probes and model writes are daemon-native (the engine's roots are opened with `syncOnOpen = never` and never write
//! model files).
//!
//! The engine is created on this thread and never moves (`Rc`/`Box<dyn Job>` without `Send` are fine). The thread
//! sleeps in `recv_timeout(next tick)`; reader threads of its processes and the lanes' admission wake it. Every
//! `gd_engine::Effect` is converted 1:1 into a `gd_proto::Event` (§4.4): `Output` and `JobFinished` go to the session
//! that submitted the job (output also into the job's log ring for `job.output`), `Diagnostics` and `Status` to the
//! root's sessions (`Status` only while a job of the root runs: the resting status is the daemon's own), `Notify` to
//! the job's session; `IndexChanged`/`RunConfigsChanged`/`FileNotes` are the daemon's business and dropped.

use crate::hostio::{Consent, DaemonHostIo, SpawnCx, Wake};
use crate::lanes::Audience;
use crate::sync::Ctx;
use crate::sync::jobs::Owner;
use gd_engine::{Effect, Engine, Limits, Request, Settings, Tick};
use gd_proto::{Channel, Event, JobId, JobKind, Outcome, Phase, Priority, WireSettings};
use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A request for the engine thread.
#[allow(clippy::large_enum_variant)] // a handful of messages per user action
pub enum Msg {
    /// Submit a build/command for `root` with the requesting session's consent and settings.
    Submit {
        /// Root.
        root: String,
        /// Consent.
        consent: Consent,
        /// Settings of the root.
        settings: WireSettings,
        /// The request (`Build` or `Command`).
        req: Request,
        /// Wire kind.
        kind: JobKind,
        /// Title.
        title: String,
        /// Session.
        session: u64,
        /// Reply: the wire job id.
        reply: SyncSender<Result<JobId, String>>,
    },
    /// Cancel a wire job (SIGINT to Bazel).
    Cancel(JobId),
    /// A root's consent changed.
    Consent {
        /// Root.
        root: String,
        /// Consent.
        consent: Consent,
    },
    /// The last session closed the root: its jobs are cancelled, the root forgotten.
    Close(String),
    /// Output, exit or admission: tick the busy roots.
    Wake,
    /// Stop (kill everything).
    Stop(SyncSender<()>),
}

/// The handle other threads use.
pub struct EngineHandle {
    tx: Mutex<Sender<Msg>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl EngineHandle {
    /// Starts the thread.
    pub fn start(ctx: Arc<Ctx>) -> std::io::Result<EngineHandle> {
        let (tx, rx) = std::sync::mpsc::channel::<Msg>();
        let wake_tx = Mutex::new(tx.clone());
        let wake: Wake = Arc::new(move || {
            let _ = wake_tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Wake);
        });
        let cfg = ctx.cfg.clone();
        let lanes = ctx.lanes.clone();
        let thread = std::thread::Builder::new().name("gd-engine".into()).spawn(move || {
            let io = match DaemonHostIo::new(&cfg.state_dir, &cfg.program, &cfg.env, Some(lanes)) {
                Ok(mut io) => {
                    io.set_wake(Some(wake));
                    io
                }
                Err(e) => {
                    crate::lifecycle::log::line(&format!("engine thread: cannot create the host: {e}"));
                    return;
                }
            };
            let mut t = EngineThread {
                ctx,
                engine: Engine::with_limits(Limits::native()),
                io,
                roots: BTreeMap::new(),
                jobs: BTreeMap::new(),
                last_wake: Instant::now(),
            };
            t.run(&rx);
        })?;
        Ok(EngineHandle { tx: Mutex::new(tx), thread: Mutex::new(Some(thread)) })
    }

    /// Sends a message (`false` when the thread is gone).
    pub fn send(&self, m: Msg) -> bool {
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(m).is_ok()
    }

    /// Submits and waits ≤ `timeout` for the job id.
    #[allow(clippy::too_many_arguments)]
    pub fn submit(
        &self,
        root: &str,
        consent: Consent,
        settings: WireSettings,
        req: Request,
        kind: JobKind,
        title: &str,
        session: u64,
        timeout: Duration,
    ) -> Result<JobId, String> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let m = Msg::Submit {
            root: root.to_string(),
            consent,
            settings,
            req,
            kind,
            title: title.to_string(),
            session,
            reply: tx,
        };
        if !self.send(m) {
            return Err("the engine thread is not running".into());
        }
        rx.recv_timeout(timeout).map_err(|_| "the engine thread did not answer".to_string())?
    }

    /// Stops the thread (running processes are killed) and joins it.
    pub fn stop(&self) {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if self.send(Msg::Stop(tx)) {
            let _ = rx.recv_timeout(Duration::from_secs(10));
        }
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
    }
}

/// The engine settings of a root in daemon mode (§5.9): no syncs on open, no model files, no automatic partial syncs
/// or file notes — those are the daemon's.
pub fn engine_settings(w: &WireSettings) -> Settings {
    let d = Settings::default();
    Settings {
        program: if w.bazel_program.is_empty() { d.program } else { w.bazel_program.clone() },
        sync_on_open: "never".into(),
        info_source: if w.info_source.is_empty() { d.info_source } else { w.info_source.clone() },
        build_on_sync: w.build_on_sync,
        auto_sync: "off".into(),
        write_eclipse: false,
        write_pyright: false,
        test_output: if w.test_output.is_empty() { d.test_output } else { w.test_output.clone() },
        extra_flags: w.extra_flags.clone(),
        java_debug_port: if w.java_debug_port == 0 { d.java_debug_port } else { w.java_debug_port },
        max_run_configs: if w.max_run_configs == 0 { d.max_run_configs } else { w.max_run_configs as usize },
        project_view_file: w.project_view_file.clone(),
        file_notes: false,
        generated_sources: if w.generated_sources.is_empty() {
            d.generated_sources
        } else {
            w.generated_sources.clone()
        },
        library_jars: if w.library_jars.is_empty() { d.library_jars } else { w.library_jars.clone() },
    }
}

/// Wire copy of an engine job kind.
pub fn wire_kind(k: gd_engine::JobKind) -> JobKind {
    match k {
        gd_engine::JobKind::QuickSync => JobKind::QuickSync,
        gd_engine::JobKind::Sync => JobKind::Sync,
        gd_engine::JobKind::PartialSync => JobKind::PartialSync,
        gd_engine::JobKind::Build => JobKind::Build,
        gd_engine::JobKind::Command => JobKind::Command,
        gd_engine::JobKind::Gazelle => JobKind::Gazelle,
        gd_engine::JobKind::ModelWrite => JobKind::ModelWrite,
    }
}

/// Wire copy of an engine level.
pub fn wire_level(l: gd_engine::Level) -> gd_proto::Level {
    match l {
        gd_engine::Level::Info => gd_proto::Level::Info,
        gd_engine::Level::Warning => gd_proto::Level::Warning,
        gd_engine::Level::Error => gd_proto::Level::Error,
    }
}

/// Wire copy of engine diagnostics.
pub fn wire_diags(files: Vec<gd_engine::FileDiags>) -> Vec<gd_proto::FileDiags> {
    files
        .into_iter()
        .map(|f| gd_proto::FileDiags { path: f.path, diags: f.diags.into_iter().map(Into::into).collect() })
        .collect()
}

struct RootSt {
    settings: Settings,
    due: Option<Instant>,
}

struct JobSt {
    root: String,
    wire: JobId,
    session: u64,
    kind: JobKind,
    title: String,
}

struct EngineThread {
    ctx: Arc<Ctx>,
    engine: Engine,
    io: DaemonHostIo,
    roots: BTreeMap<String, RootSt>,
    /// engine job id → job.
    jobs: BTreeMap<u64, JobSt>,
    last_wake: Instant,
}

impl EngineThread {
    fn run(&mut self, rx: &Receiver<Msg>) {
        loop {
            let now = Instant::now();
            let next = self.roots.values().filter_map(|r| r.due).min();
            let wait = next.map_or(Duration::from_secs(3600), |d| d.saturating_duration_since(now));
            match rx.recv_timeout(wait) {
                Ok(Msg::Stop(done)) => {
                    let roots: Vec<String> = self.roots.keys().cloned().collect();
                    for r in roots {
                        let t = self.engine.close_project(&mut self.io, &r);
                        self.apply(&r, t, true);
                    }
                    self.io.shutdown();
                    let _ = done.send(());
                    return;
                }
                Ok(m) => self.handle(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.io.shutdown();
                    return;
                }
            }
            self.tick_due();
        }
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Submit { root, consent, settings, req, kind, title, session, reply } => {
                let r = self.submit(&root, consent, &settings, req, kind, &title, session);
                // The requester stopped waiting (the engine thread was busy for longer than its timeout) and told its
                // client that the job did not start: do not leave a build running that nobody knows about.
                if let Err(std::sync::mpsc::SendError(Ok(wire))) = reply.send(r) {
                    self.cancel_wire(wire);
                }
            }
            Msg::Cancel(wire) => self.cancel_wire(wire),
            Msg::Consent { root, consent } => self.io.set_consent(&root, consent),
            Msg::Close(root) => {
                let t = self.engine.close_project(&mut self.io, &root);
                self.apply(&root, t, true);
                self.io.forget(&root);
                self.roots.remove(&root);
            }
            Msg::Wake => {
                // Coalesce wake-ups of chatty processes (one per pipe read) into ≤ 1 tick per 20 ms.
                let now = Instant::now();
                let at = if now.duration_since(self.last_wake) >= Duration::from_millis(20) {
                    now
                } else {
                    self.last_wake + Duration::from_millis(20)
                };
                self.last_wake = now;
                for (name, r) in self.roots.iter_mut() {
                    if self.engine.busy(name) {
                        r.due = Some(r.due.map_or(at, |d| d.min(at)));
                    }
                }
            }
            Msg::Stop(_) => {}
        }
    }

    /// Cancels the engine job of wire job `wire` (SIGINT to Bazel).
    fn cancel_wire(&mut self, wire: JobId) {
        let Some((engine_job, root)) =
            self.jobs.iter().find(|(_, j)| j.wire == wire).map(|(id, j)| (*id, j.root.clone()))
        else {
            return;
        };
        let s = self.settings(&root);
        self.with_current(&root, |t| {
            if let Ok((_, tick)) = t.engine.submit(&mut t.io, &root, &s, Request::Cancel(engine_job)) {
                t.apply(&root, tick, true);
            }
        });
    }

    fn settings(&self, root: &str) -> Settings {
        self.roots.get(root).map(|r| r.settings.clone()).unwrap_or_default()
    }

    /// Runs `f` with the spawn context of the root's active job set in the host.
    fn with_current(&mut self, root: &str, f: impl FnOnce(&mut Self)) {
        let active = self.engine.project(root).and_then(|p| p.active_job).map(|(id, _)| id);
        let cx = active.and_then(|id| self.jobs.get(&id)).map(|j| SpawnCx {
            job: j.wire,
            kind: j.kind,
            title: j.title.clone(),
            session: Some(j.session),
        });
        self.io.set_current(root, Some(cx.unwrap_or_default()));
        f(self);
        self.io.set_current(root, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn submit(
        &mut self,
        root: &str,
        consent: Consent,
        w: &WireSettings,
        req: Request,
        kind: JobKind,
        title: &str,
        session: u64,
    ) -> Result<JobId, String> {
        self.io.set_consent(root, consent);
        let s = engine_settings(w);
        if !self.roots.contains_key(root) {
            self.io.set_current(root, Some(SpawnCx::default()));
            // `open_project` with `syncOnOpen = never`: detection only; its resting statuses and onboarding
            // notifications are the daemon's business and dropped.
            let _ = self.engine.open_project(&mut self.io, root, &s);
            self.io.set_current(root, None);
            self.roots.insert(root.to_string(), RootSt { settings: s.clone(), due: None });
        }
        if let Some(r) = self.roots.get_mut(root) {
            r.settings = s.clone();
        }
        let (wire, _) = self.ctx.jobs.add(kind, title, Priority::P0Interactive, root, session, Owner::Engine);
        self.io.set_current(root, Some(SpawnCx { job: wire, kind, title: title.to_string(), session: Some(session) }));
        let submitted = self.engine.submit(&mut self.io, root, &s, req);
        self.io.set_current(root, None);
        let result = match submitted {
            Ok((engine_job, tick)) => {
                self.jobs.insert(
                    engine_job,
                    JobSt { root: root.to_string(), wire, session, kind, title: title.to_string() },
                );
                self.ctx.job_started(wire, kind, title, Ctx::audience(root, Some(session)), session);
                self.apply(root, tick, true);
                Ok(wire)
            }
            Err(e) => {
                self.ctx.jobs.finish(wire);
                Err(e)
            }
        };
        if let Some(r) = self.roots.get_mut(root) {
            r.due = Some(Instant::now());
        }
        result
    }

    fn tick_due(&mut self) {
        let now = Instant::now();
        let due: Vec<String> =
            self.roots.iter().filter(|(_, r)| r.due.is_some_and(|d| d <= now)).map(|(k, _)| k.clone()).collect();
        for root in due {
            if let Some(r) = self.roots.get_mut(&root) {
                r.due = None;
            }
            let s = self.settings(&root);
            let busy = self.engine.busy(&root);
            self.with_current(&root, |t| {
                let tick = t.engine.tick(&mut t.io, &root, &s);
                t.apply(&root, tick, busy);
            });
        }
    }

    /// Converts and routes a tick's effects; schedules the root's next tick.
    fn apply(&mut self, root: &str, tick: Tick, was_busy: bool) {
        let active = self.engine.project(root).and_then(|p| p.active_job).map(|(id, _)| id);
        let job_of =
            |jobs: &BTreeMap<u64, JobSt>, id: Option<u64>| id.and_then(|i| jobs.get(&i)).map(|j| (j.wire, j.session));
        let finished_now = tick.effects.iter().any(|e| matches!(e, Effect::JobFinished { .. }));
        for e in tick.effects {
            match e {
                Effect::Output { channel, text } => {
                    let (job, to) = match job_of(&self.jobs, active) {
                        Some((wire, session)) => {
                            self.ctx.jobs.log(wire, &text);
                            (Some(wire), Ctx::audience(root, Some(session)))
                        }
                        None => (None, Audience::Root(root.to_string())),
                    };
                    let channel = if channel == "Bazel Build" { Channel::BazelBuild } else { Channel::Bazel };
                    self.ctx.emit(to, Event::Output { channel, job, text, truncated: false });
                }
                Effect::Status { root: r, text, tooltip } => {
                    if was_busy || active.is_some() || finished_now {
                        let busy = self.engine.busy(&r);
                        self.ctx.status(&r, &text, &tooltip, Phase::Unknown, busy);
                    }
                }
                Effect::Notify { root: r, level, title, body, actions } => {
                    let r = r.unwrap_or_else(|| root.to_string());
                    let to = match job_of(&self.jobs, active) {
                        Some((_, session)) => Ctx::audience(&r, Some(session)),
                        None => Audience::Root(r.clone()),
                    };
                    let actions = actions
                        .into_iter()
                        .map(|a| gd_proto::UiAction { label: a.label, command: a.command, arg: a.arg })
                        .collect();
                    self.ctx.notify(to, wire_level(level), &title, &body, actions, None);
                }
                Effect::Diagnostics { root: r, set, files, replace } => {
                    let set = match set {
                        gd_engine::DiagSet::Sync => gd_proto::DiagSet::Sync,
                        gd_engine::DiagSet::Build => gd_proto::DiagSet::Build,
                    };
                    let files = wire_diags(files);
                    if replace {
                        self.ctx.publish_diags(&r, set, files);
                    } else {
                        let key = format!("{set:?}");
                        self.ctx.with_root(&r, |e| e.diags.entry(key).or_default().extend(files.iter().cloned()));
                        let ev = Event::Diagnostics { set, files, replace: false, part: 0, parts: 1 };
                        self.ctx.emit(Audience::Root(r.clone()), ev);
                    }
                }
                Effect::JobFinished { root: r, job, kind, ok } => {
                    if let Some(j) = self.jobs.remove(&job) {
                        let outcome = if ok { Outcome::Complete } else { Outcome::Failed { msg: String::new() } };
                        let _ = kind;
                        self.ctx.job_finished(j.wire, j.kind, ok, outcome, Ctx::audience(&r, Some(j.session)));
                    }
                }
                Effect::IndexChanged { .. } | Effect::RunConfigsChanged { .. } | Effect::FileNotes { .. } => {}
            }
        }
        if let Some(r) = self.roots.get_mut(root) {
            r.due = match tick.next_tick_ms {
                Some(ms) => Some(Instant::now() + Duration::from_millis(u64::from(ms))),
                None if self.engine.busy(root) => Some(Instant::now() + Duration::from_millis(250)),
                None => None,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_settings_disable_engine_syncs_and_model_files() {
        let w = WireSettings {
            sync_on_open: "always".into(),
            write_eclipse: true,
            write_pyright: true,
            ..Default::default()
        };
        let s = engine_settings(&w);
        assert_eq!(s.sync_on_open, "never");
        assert_eq!(s.auto_sync, "off");
        assert!(!s.write_eclipse && !s.write_pyright && !s.file_notes);
        assert_eq!(s.program, "auto");
        assert_eq!(s.java_debug_port, 5005);
        assert_eq!(wire_kind(gd_engine::JobKind::Build), JobKind::Build);
    }
}
