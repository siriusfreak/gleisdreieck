//! `DaemonHostIo`: gd-engine's [`HostIo`] in the daemon (docs/DESIGN-v3-daemon.md §5.9, D28; WP24b).
//!
//! A thin layer over [`gd_hostio_std::StdHostIo`] with [`StdLimits::native`] (no 8-handle / 16 MiB / 10 000-result
//! host emulation, processes in their own process group, a wake callback from the reader threads):
//! - **Admission** (§5.3.1): every `spawn` is admitted by the lanes' scheduler as a P0 job on the main lane
//!   ([`crate::lanes::Lanes::admit`]). `spawn` returns a handle at once; the process starts when the ticket is
//!   admitted (until then `poll` returns empty chunks and the scheduler's status says "queued behind …"); a ticket
//!   cancelled before admission (`job.cancel`, root untrusted/closed, shutdown) ends the handle as `Killed`.
//! - **Cancel** = SIGINT to the client's process group ([`HostIo::interrupt`] → `StdHostIo::interrupt_group`): Bazel
//!   aborts the command on the server; the released child is reaped in the background and SIGKILLed after 5 s
//!   (§4.7, §5.3.4).
//! - **Consent mirror** (§8.5): `trusted(root)` and `has_capability(cap)` answer from the requesting root's latest
//!   `RootOpen` (trust, `process:bazel`/`bazelisk`, `project.write`); `fs.read:` capabilities are answered `true` (the
//!   daemon reads output-base files natively, the host grant is not involved).
//! - `data_dir`/`read_data`/`write_data` map to `<state>/data/`, `storage_*` to `<state>/storage.json` (the
//!   `StdHostIo` layout).

use crate::lanes::{JobSpec, LaneChoice, Lanes, Prio, Ticket};
use gd_engine::{Chunk, Exit, HostIo, IoError, ProcId, Spawn};
use gd_hostio_std::{StdHostIo, StdLimits};
use gd_proto::{Grants, JobKind};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// What the daemon knows about a root for the consent mirror.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Consent {
    /// Reported trusted.
    pub trusted: bool,
    /// Reported grants.
    pub grants: Grants,
}

impl Consent {
    /// `trusted && (bazel || bazelisk)` (§8.5).
    pub fn may_run_bazel(&self) -> bool {
        self.trusted && (self.grants.bazel || self.grants.bazelisk)
    }
}

/// The job a spawn belongs to (set by the engine thread before it calls into the engine for a root).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpawnCx {
    /// Wire job id of the engine job (for status and `job.list`).
    pub job: u64,
    /// Kind.
    pub kind: JobKind,
    /// Title.
    pub title: String,
    /// Owning session.
    pub session: Option<u64>,
}

enum State {
    /// Waiting for the scheduler.
    Waiting { ticket: Ticket, root: String, spawn: Spawn },
    /// Running in the inner host.
    Running { inner: ProcId, ticket: Option<Ticket> },
    /// Ended before it started (cancelled ticket, kill before admission, spawn error); the exit was delivered.
    Ended { delivered: bool, error: Option<IoError> },
}

/// Wake-up callback (called from reader threads and the scheduler; must not block).
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// The daemon's `HostIo` (see the module docs).
pub struct DaemonHostIo {
    inner: StdHostIo,
    lanes: Option<Arc<Lanes>>,
    procs: BTreeMap<ProcId, State>,
    next: ProcId,
    consent: BTreeMap<String, Consent>,
    current: BTreeMap<String, SpawnCx>,
    wake: Option<Wake>,
    /// Lanes job ids of admitted spawns per wire job (for `job.list` ownership).
    admitted: BTreeMap<u64, Vec<u64>>,
}

impl std::fmt::Debug for DaemonHostIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonHostIo")
            .field("procs", &self.procs.len())
            .field("consent", &self.consent)
            .field("lanes", &self.lanes.is_some())
            .finish_non_exhaustive()
    }
}

impl DaemonHostIo {
    /// A host over `<state>/data` and `<state>/storage.json`; Bazel (`bazel` and `bazelisk`) runs `program`, children
    /// get `env` on top of the daemon's environment. `lanes = None` spawns at once (tests without a scheduler).
    pub fn new(
        state_dir: &Path,
        program: &Path,
        env: &[(String, String)],
        lanes: Option<Arc<Lanes>>,
    ) -> Result<DaemonHostIo, String> {
        let mut inner = StdHostIo::with_limits(state_dir, StdLimits::native())?;
        let p = program.to_string_lossy().to_string();
        inner.set_program("bazel", &p);
        inner.set_program("bazelisk", &p);
        inner.grant("process:bazelisk");
        if !env.is_empty() {
            let mut vars: Vec<(String, String)> = std::env::vars().collect();
            for (k, v) in env {
                vars.retain(|(x, _)| x != k);
                vars.push((k.clone(), v.clone()));
            }
            vars.retain(|(k, _)| !crate::config::STRIPPED_ENV.contains(&k.as_str()));
            inner.set_env(gd_hostio_std::EnvMode::Clean(vars));
        }
        Ok(DaemonHostIo {
            inner,
            lanes,
            procs: BTreeMap::new(),
            next: 0,
            consent: BTreeMap::new(),
            current: BTreeMap::new(),
            wake: None,
            admitted: BTreeMap::new(),
        })
    }

    /// Wake-up callback: output or exit of a child, admission or cancellation of a ticket.
    pub fn set_wake(&mut self, wake: Option<Wake>) {
        self.wake = wake.clone();
        self.inner.set_wake(wake.map(|w| -> gd_hostio_std::Wake { Arc::new(move |_id| w()) }));
    }

    /// The consent of `root` (from its latest `RootOpen`).
    pub fn set_consent(&mut self, root: &str, c: Consent) {
        self.consent.insert(root.to_string(), c);
    }

    /// Forgets a root's consent (closed): it is untrusted from now on.
    pub fn forget(&mut self, root: &str) {
        self.consent.remove(root);
        self.current.remove(root);
    }

    /// The job context of the next spawns of `root`.
    pub fn set_current(&mut self, root: &str, cx: Option<SpawnCx>) {
        match cx {
            Some(c) => {
                self.current.insert(root.to_string(), c);
            }
            None => {
                self.current.remove(root);
            }
        }
    }

    /// Lanes job ids admitted for wire job `job` so far.
    pub fn admitted_of(&self, job: u64) -> Vec<u64> {
        self.admitted.get(&job).cloned().unwrap_or_default()
    }

    /// Handles not released yet (waiting or running).
    pub fn live_handles(&self) -> usize {
        self.procs.len()
    }

    /// Handles still waiting for the scheduler.
    pub fn waiting(&self) -> usize {
        self.procs.values().filter(|s| matches!(s, State::Waiting { .. })).count()
    }

    /// The inner host (tests).
    pub fn inner(&self) -> &StdHostIo {
        &self.inner
    }

    /// Kills and releases everything (shutdown).
    pub fn shutdown(&mut self) {
        let ids: Vec<ProcId> = self.procs.keys().copied().collect();
        for id in ids {
            let _ = self.kill(id);
            self.release(id);
        }
        self.inner.shutdown();
    }

    fn consent_of(&self, root: &str) -> Consent {
        self.consent.get(root).cloned().unwrap_or_default()
    }

    /// The root whose job is being driven (the engine thread sets exactly one at a time).
    fn current_root(&self) -> Option<&str> {
        self.current.keys().next().map(String::as_str)
    }

    fn start_inner(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError> {
        self.inner.spawn(root, s)
    }
}

impl HostIo for DaemonHostIo {
    fn now_ms(&self) -> u64 {
        self.inner.now_ms()
    }

    fn has_capability(&self, cap: &str) -> bool {
        if cap.starts_with("fs.read:") || cap == "fs.read" {
            return true;
        }
        let Some(root) = self.current_root() else {
            // Outside a root's call nothing that needs consent is granted.
            return !matches!(cap, "process:bazel" | "process:bazelisk" | "project.write" | "run.output")
                && self.inner.has_capability(cap);
        };
        let c = self.consent_of(root);
        match cap {
            "process:bazel" => c.grants.bazel,
            "process:bazelisk" => c.grants.bazelisk,
            "project.write" => c.grants.project_write,
            "run.output" => c.grants.run_output,
            other => self.inner.has_capability(other),
        }
    }

    fn trusted(&self, root: &str) -> bool {
        self.consent_of(root).trusted
    }

    fn spawn(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError> {
        let c = self.consent_of(root);
        if !c.trusted {
            return Err(IoError::Invalid("Restricted Mode: processes are disabled for this project".into()));
        }
        let granted = match s.program.as_str() {
            "bazel" => c.grants.bazel,
            "bazelisk" => c.grants.bazelisk,
            _ => false,
        };
        if !granted {
            return Err(IoError::Denied(format!("process:{}", s.program)));
        }
        let id = self.next.wrapping_add(1).max(1);
        self.next = id;
        let Some(lanes) = self.lanes.clone() else {
            let inner = self.start_inner(root, s)?;
            self.procs.insert(id, State::Running { inner, ticket: None });
            return Ok(id);
        };
        let cx = self.current.get(root).cloned().unwrap_or_default();
        let mut spec = JobSpec::new(cx.kind, if cx.title.is_empty() { "Bazel" } else { &cx.title }, Prio::P0);
        spec.lane = LaneChoice::Main;
        spec.root = Some(root.to_string());
        spec.session = cx.session;
        let wake = self.wake.clone();
        let ticket = lanes.admit(spec, wake.map(|w| -> Box<dyn Fn() + Send + Sync> { Box::new(move || w()) }));
        self.admitted.entry(cx.job).or_default().push(ticket.job());
        self.procs.insert(id, State::Waiting { ticket, root: root.to_string(), spawn: s.clone() });
        Ok(id)
    }

    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError> {
        let state = self.procs.remove(&id).ok_or_else(|| IoError::NotFound(format!("process {id}")))?;
        let (next, out) = match state {
            State::Waiting { ticket, root, spawn } => {
                if ticket.cancelled() {
                    (
                        State::Ended { delivered: true, error: None },
                        Ok(Chunk { exit: Some(Exit::Killed), ..Chunk::default() }),
                    )
                } else if ticket.admitted() {
                    match self.start_inner(&root, &spawn) {
                        Ok(inner) => {
                            if let Some(pid) = self.inner.pid(inner) {
                                ticket.spawned(pid);
                            }
                            let r = self.inner.poll(inner);
                            (State::Running { inner, ticket: Some(ticket) }, r)
                        }
                        Err(e) => {
                            drop(ticket);
                            (State::Ended { delivered: true, error: Some(e.clone()) }, Err(e))
                        }
                    }
                } else {
                    (State::Waiting { ticket, root, spawn }, Ok(Chunk::default()))
                }
            }
            State::Running { inner, ticket } => {
                let r = self.inner.poll(inner);
                (State::Running { inner, ticket }, r)
            }
            State::Ended { delivered, error } => match (&error, delivered) {
                (Some(e), _) => (State::Ended { delivered, error: error.clone() }, Err(e.clone())),
                (None, true) => (State::Ended { delivered, error }, Ok(Chunk::default())),
                (None, false) => (
                    State::Ended { delivered: true, error },
                    Ok(Chunk { exit: Some(Exit::Killed), ..Chunk::default() }),
                ),
            },
        };
        self.procs.insert(id, next);
        out
    }

    fn kill(&mut self, id: ProcId) -> Result<(), IoError> {
        match self.procs.remove(&id) {
            Some(State::Waiting { ticket, .. }) => {
                drop(ticket);
                self.procs.insert(id, State::Ended { delivered: false, error: None });
                Ok(())
            }
            Some(State::Running { inner, ticket }) => {
                let r = self.inner.kill(inner);
                self.procs.insert(id, State::Running { inner, ticket });
                r
            }
            Some(s @ State::Ended { .. }) => {
                self.procs.insert(id, s);
                Ok(())
            }
            None => Err(IoError::NotFound(format!("process {id}"))),
        }
    }

    fn interrupt(&mut self, id: ProcId) -> Result<(), IoError> {
        match self.procs.get(&id) {
            Some(State::Running { inner, .. }) => {
                let inner = *inner;
                self.inner.interrupt_group(inner)
            }
            Some(_) => self.kill(id),
            None => Err(IoError::NotFound(format!("process {id}"))),
        }
    }

    fn release(&mut self, id: ProcId) {
        match self.procs.remove(&id) {
            Some(State::Running { inner, ticket }) => {
                self.inner.release(inner);
                // The lane is free once the child is reaped; an interrupted child that is still running is reaped by
                // the inner host's background reaper (≤ 5 s), the next P0 command then waits for Bazel's lock.
                drop(ticket);
            }
            Some(State::Waiting { ticket, .. }) => drop(ticket),
            Some(State::Ended { .. }) | None => {}
        }
    }

    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError> {
        self.inner.read_project_file(root, rel)
    }

    fn project_exists(&mut self, root: &str, rel: &str) -> Result<bool, IoError> {
        self.inner.project_exists(root, rel)
    }

    fn write_project_file(&mut self, root: &str, rel: &str, text: &str) -> Result<(), IoError> {
        if !self.consent_of(root).grants.project_write {
            return Err(IoError::Denied("project.write".into()));
        }
        self.inner.write_project_file(root, rel, text)
    }

    fn find_project_files(&mut self, root: &str, glob: &str, limit: u32) -> Result<Vec<String>, IoError> {
        self.inner.find_project_files(root, glob, limit)
    }

    fn read_external(&mut self, abs: &str) -> Result<String, IoError> {
        self.inner.read_external(abs)
    }

    fn stat_external(&mut self, abs: &str) -> Result<Option<u64>, IoError> {
        self.inner.stat_external(abs)
    }

    fn data_dir(&mut self) -> Result<String, IoError> {
        self.inner.data_dir()
    }

    fn read_data(&mut self, name: &str) -> Result<Option<String>, IoError> {
        self.inner.read_data(name)
    }

    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError> {
        self.inner.write_data(name, text)
    }

    fn storage_get(&mut self, key: &str) -> Option<String> {
        self.inner.storage_get(key)
    }

    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError> {
        self.inner.storage_set(key, value)
    }
}

impl Drop for DaemonHostIo {
    fn drop(&mut self) {
        self.shutdown();
    }
}
