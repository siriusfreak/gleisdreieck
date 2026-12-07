//! The daemon's composite jobs (docs/DESIGN-v3-daemon.md §4.9 `job.*`): one wire [`JobId`] per user-visible job —
//! an engine build/command (WP24b engine thread), a T2 sync (many shards = many lanes jobs), a T3 batch, a model
//! write — with its owner session, cancel flag, the lanes jobs it ran (so `job.list` does not show them twice) and an
//! output log ring of ≤ 8 MiB (`job.output`, §8.7). Ids are allocated from 2³² up so that they never collide with
//! the lanes' own ids (WP23's T1 jobs, MCP queries), which `job.list`/`job.cancel` also serve.

use gd_proto::{JobId, JobInfo, JobKind, Priority, TextPage};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// First composite job id.
pub const FIRST_ID: JobId = 1 << 32;
/// Output kept per job (§8.7: 8 MiB ring per job).
pub const LOG_BYTES: usize = 8 << 20;
/// Finished jobs whose log stays readable.
pub const KEEP_FINISHED: usize = 64;
/// Bytes of finished jobs' logs kept in total (64 rings of 8 MiB would be 512 MiB, the daemon's whole peak budget;
/// the oldest finished logs are dropped first, the newest one is always kept).
pub const FINISHED_LOG_BYTES: usize = 32 << 20;

/// Who runs a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// gd-engine (user build / command); the engine thread maps the wire id to the engine's job.
    Engine,
    /// A daemon-native job (T2, T3, model write).
    Native,
}

/// An output ring: `start` = absolute offset of `buf[0]`.
#[derive(Debug, Default)]
pub struct Log {
    start: u64,
    buf: VecDeque<u8>,
}

impl Log {
    /// Appends text, dropping the oldest bytes beyond [`LOG_BYTES`].
    pub fn push(&mut self, text: &str) {
        self.buf.extend(text.as_bytes());
        while self.buf.len() > LOG_BYTES {
            let drop = self.buf.len() - LOG_BYTES;
            self.buf.drain(..drop);
            self.start += drop as u64;
        }
    }

    /// Bytes from absolute offset `after` (clamped to what the ring still holds), at most `max`, cut at a UTF-8
    /// boundary.
    pub fn page(&self, after: u64, max: usize, finished: bool) -> TextPage {
        let end = self.start + self.buf.len() as u64;
        let from = after.clamp(self.start, end);
        let skip = usize::try_from(from - self.start).unwrap_or(usize::MAX);
        let bytes: Vec<u8> = self.buf.iter().skip(skip).take(max).copied().collect();
        let cut = match std::str::from_utf8(&bytes) {
            Ok(_) => bytes.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => bytes.len(),
        };
        let text = String::from_utf8_lossy(bytes.get(..cut).unwrap_or_default()).into_owned();
        let next = from + cut as u64;
        TextPage { text, next, eof: finished && next >= end }
    }
}

/// One job.
#[derive(Debug)]
pub struct Entry {
    /// `job.list` info.
    pub info: JobInfo,
    /// Owner.
    pub owner: Owner,
    /// Cancel request (native jobs poll it).
    pub cancel: Arc<AtomicBool>,
    /// Lanes jobs run for it.
    pub lanes: BTreeSet<JobId>,
    /// Output.
    pub log: Log,
    /// Finished.
    pub done: bool,
}

/// The table.
#[derive(Debug)]
pub struct Jobs {
    next: AtomicU64,
    map: Mutex<BTreeMap<JobId, Entry>>,
    finished: Mutex<VecDeque<JobId>>,
}

impl Default for Jobs {
    fn default() -> Self {
        Jobs { next: AtomicU64::new(FIRST_ID), map: Mutex::new(BTreeMap::new()), finished: Mutex::default() }
    }
}

impl Jobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<JobId, Entry>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Registers a new job; returns its id and cancel flag.
    pub fn add(
        &self,
        kind: JobKind,
        title: &str,
        priority: Priority,
        root: &str,
        session: u64,
        owner: Owner,
    ) -> (JobId, Arc<AtomicBool>) {
        let job = self.next.fetch_add(1, Ordering::SeqCst);
        let cancel = Arc::new(AtomicBool::new(false));
        let info = JobInfo {
            job,
            kind,
            title: title.to_string(),
            priority,
            root: root.to_string(),
            started_ms: Some(crate::config::now_ms()),
            session,
        };
        let e = Entry { info, owner, cancel: cancel.clone(), lanes: BTreeSet::new(), log: Log::default(), done: false };
        self.lock().insert(job, e);
        (job, cancel)
    }

    /// Notes a lanes job run for `job`.
    pub fn add_lanes(&self, job: JobId, lanes_job: JobId) {
        if let Some(e) = self.lock().get_mut(&job) {
            e.lanes.insert(lanes_job);
        }
    }

    /// Appends output.
    pub fn log(&self, job: JobId, text: &str) {
        if let Some(e) = self.lock().get_mut(&job) {
            e.log.push(text);
        }
    }

    /// Changes the title.
    pub fn set_title(&self, job: JobId, title: &str) {
        if let Some(e) = self.lock().get_mut(&job) {
            e.info.title = title.to_string();
        }
    }

    /// Marks a job finished (its log stays readable for the last [`KEEP_FINISHED`] jobs).
    pub fn finish(&self, job: JobId) {
        let mut m = self.lock();
        if let Some(e) = m.get_mut(&job) {
            e.done = true;
        }
        let mut f = self.finished.lock().unwrap_or_else(|e| e.into_inner());
        if f.contains(&job) {
            return;
        }
        f.push_back(job);
        let mut bytes: usize = f.iter().filter_map(|j| m.get(j)).map(|e| e.log.buf.len()).sum();
        while f.len() > KEEP_FINISHED || (bytes > FINISHED_LOG_BYTES && f.len() > 1) {
            let Some(old) = f.pop_front() else { break };
            if let Some(e) = m.remove(&old) {
                bytes = bytes.saturating_sub(e.log.buf.len());
            }
        }
    }

    /// The owner and cancel flag of a job.
    pub fn get(&self, job: JobId) -> Option<(Owner, Arc<AtomicBool>, JobInfo, bool)> {
        self.lock().get(&job).map(|e| (e.owner, e.cancel.clone(), e.info.clone(), e.done))
    }

    /// The composite job that ran lanes job `lanes_job`.
    pub fn owner_of_lanes(&self, lanes_job: JobId) -> Option<JobId> {
        self.lock().iter().find(|(_, e)| e.lanes.contains(&lanes_job)).map(|(id, _)| *id)
    }

    /// Running jobs (of one root or all).
    pub fn running(&self, root: Option<&str>) -> Vec<JobInfo> {
        self.lock()
            .values()
            .filter(|e| !e.done && root.is_none_or(|r| e.info.root == r))
            .map(|e| e.info.clone())
            .collect()
    }

    /// Every lanes job id owned by a composite job.
    pub fn owned_lanes(&self) -> BTreeSet<JobId> {
        self.lock().values().flat_map(|e| e.lanes.iter().copied()).collect()
    }

    /// A page of a job's output.
    pub fn output(&self, job: JobId, after: u64, max: usize) -> Option<TextPage> {
        self.lock().get(&job).map(|e| e.log.page(after, max, e.done))
    }

    /// Unfinished native jobs exist.
    pub fn busy(&self) -> bool {
        self.lock().values().any(|e| !e.done)
    }

    /// Unfinished jobs of `root` (with their cancel flags).
    pub fn of_root(&self, root: &str) -> Vec<(JobId, Owner, Arc<AtomicBool>, JobKind)> {
        self.lock()
            .iter()
            .filter(|(_, e)| !e.done && e.info.root == root)
            .map(|(id, e)| (*id, e.owner, e.cancel.clone(), e.info.kind))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_ring_pages_and_cuts_at_utf8() {
        let mut l = Log::default();
        l.push("héllo");
        let p = l.page(0, 2, false);
        assert_eq!(p.text, "h");
        assert_eq!(p.next, 1);
        let p = l.page(1, 100, true);
        assert_eq!(p.text, "éllo");
        assert!(p.eof);
        let big = "x".repeat(LOG_BYTES);
        l.push(&big);
        let p = l.page(0, 4, false);
        assert_eq!(p.next, 6 + 4, "start advanced past the dropped bytes");
    }

    #[test]
    fn ids_finish_and_ownership() {
        let j = Jobs::default();
        let (a, c) = j.add(JobKind::Build, "b", Priority::P0Interactive, "/r", 1, Owner::Engine);
        assert!(a >= FIRST_ID);
        j.add_lanes(a, 3);
        assert_eq!(j.owner_of_lanes(3), Some(a));
        assert!(j.busy());
        c.store(true, Ordering::Relaxed);
        assert!(j.get(a).unwrap().1.load(Ordering::Relaxed));
        j.log(a, "out\n");
        j.finish(a);
        assert!(!j.busy());
        assert_eq!(j.output(a, 0, 100).unwrap().text, "out\n");
        assert!(j.running(None).is_empty());
        for i in 0..(KEEP_FINISHED + 1) {
            let (x, _) = j.add(JobKind::Sync, &format!("{i}"), Priority::P2Background, "/r", 1, Owner::Native);
            j.finish(x);
        }
        assert!(j.get(a).is_none(), "old finished jobs are forgotten");
    }

    #[test]
    fn finished_logs_share_one_budget() {
        let j = Jobs::default();
        let chunk = "x".repeat(LOG_BYTES);
        let mut ids = Vec::new();
        for i in 0..8 {
            let (x, _) = j.add(JobKind::Build, &format!("{i}"), Priority::P0Interactive, "/r", 1, Owner::Engine);
            j.log(x, &chunk);
            j.finish(x);
            j.finish(x); // twice: no duplicate entry
            ids.push(x);
        }
        let kept: Vec<_> = ids.iter().filter(|x| j.get(**x).is_some()).collect();
        assert_eq!(kept.len(), FINISHED_LOG_BYTES / LOG_BYTES, "{kept:?}");
        assert!(j.get(*ids.last().unwrap()).is_some(), "the newest log stays readable");
        // A running job's log is not affected by the budget.
        let (r, _) = j.add(JobKind::Build, "run", Priority::P0Interactive, "/r", 1, Owner::Engine);
        j.log(r, &chunk);
        assert_eq!(j.output(r, 0, 10).unwrap().text.len(), 10);
    }
}
