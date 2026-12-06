#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! The engine (WP11a): per-root job queues (one bazel command at a time per workspace), per-root ticks, caches.

use crate::{HostIo, JobId, ProjectState, Request, Settings, Tick};
use std::collections::BTreeMap;

/// Projects, per-root job queue, caches.
#[derive(Debug, Default)]
pub struct Engine {
    projects: BTreeMap<String, ProjectState>,
    next_job: JobId,
}

impl Engine {
    /// An engine without projects (same as `Engine::default()`, which the plugin state uses).
    pub fn new() -> Self {
        Self::default()
    }

    /// Cheap, spawn-free: reads `meta` and `index-<h>.json` for one root in slices (warm-up, §3.6). Returns true when
    /// done.
    pub fn preload(&mut self, io: &mut dyn HostIo, root: &str, budget_ms: u32) -> bool {
        todo!()
    }

    /// Called once the root is "adopted" (first call from its window, §3.6): detect, maybe auto-sync.
    pub fn open_project(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings) -> Tick {
        todo!()
    }

    /// Kills and releases this root's processes explicitly (they may not be bound to the closing window).
    pub fn close_project(&mut self, io: &mut dyn HostIo, root: &str) -> Tick {
        todo!()
    }

    pub fn submit(
        &mut self,
        io: &mut dyn HostIo,
        root: &str,
        s: &Settings,
        r: Request,
    ) -> Result<(JobId, Tick), String> {
        todo!()
    }

    /// Advances **only this root's** jobs (spawn, poll, parse, persist); ≤ ~200 ms CPU per call (time-sliced via
    /// `now_ms`). Within the slice it loops `poll` while full 1 MiB chunks come back (lossless drain).
    pub fn tick(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings) -> Tick {
        todo!()
    }

    pub fn files_changed(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings, abs_paths: &[String]) -> Tick {
        todo!()
    }

    pub fn project(&self, root: &str) -> Option<&ProjectState> {
        todo!()
    }

    /// A Bazel job is queued or running.
    pub fn busy(&self, root: &str) -> bool {
        todo!()
    }

    /// Interrupted job (meta) → notify.
    pub fn recover(&mut self, io: &mut dyn HostIo, root: &str) -> Tick {
        todo!()
    }
}
