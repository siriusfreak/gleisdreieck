//! The job journal `<state>/jobs/journal.jsonl` (docs/DESIGN-v3-daemon.md §3.7, E-30): a `spawn` record
//! `{job, pid, pgid, start_time, argv0, lane, started_ms}` is written **before** a Bazel client is waited on and a
//! `done` record after it was reaped. On start, [`recover`] interrupts orphans of a crashed daemon: only entries
//! whose pid is alive **and** whose process start time matches exactly (pids are reused; `comm` is not used because
//! bazelisk renames and Linux truncates it); SIGINT to the process group (only when the group leader is that same
//! process), SIGKILL after the grace period. The process runner (WP22b) writes the records through [`Journal`].

use crate::sys;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// One spawned client.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct JournalEntry {
    /// Job id.
    pub job: u64,
    /// Client pid.
    pub pid: i32,
    /// Its process group.
    pub pgid: i32,
    /// [`crate::sys::process_start_time`] of the pid right after the spawn.
    pub start_time: u64,
    /// Program (for the log).
    pub argv0: String,
    /// `main` | `qob`.
    pub lane: String,
    /// Spawn time (ms since the epoch).
    pub started_ms: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Record {
    Spawn(JournalEntry),
    Done { job: u64 },
}

/// The journal path of a state directory.
pub fn path(state_dir: &Path) -> PathBuf {
    state_dir.join("jobs").join("journal.jsonl")
}

/// Appender (shared by the lanes).
pub struct Journal {
    file: Mutex<std::fs::File>,
}

impl Journal {
    /// Opens (creating `jobs/`, 0600) the journal of `state_dir`.
    pub fn open(state_dir: &Path) -> std::io::Result<Journal> {
        let p = path(state_dir);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let file = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(p)?;
        Ok(Journal { file: Mutex::new(file) })
    }

    fn append(&self, r: &Record) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(r).map_err(std::io::Error::other)?;
        line.push(b'\n');
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f.write_all(&line)?;
        f.sync_data()
    }

    /// Records a spawn (call before waiting on the child).
    pub fn spawned(&self, e: &JournalEntry) -> std::io::Result<()> {
        self.append(&Record::Spawn(e.clone()))
    }

    /// Records that `job`'s client was reaped.
    pub fn done(&self, job: u64) -> std::io::Result<()> {
        self.append(&Record::Done { job })
    }
}

/// Spawn records without a `done` record (torn trailing lines are ignored).
pub fn unfinished(state_dir: &Path) -> Vec<JournalEntry> {
    let Ok(text) = std::fs::read_to_string(path(state_dir)) else { return Vec::new() };
    let mut open: Vec<JournalEntry> = Vec::new();
    for line in text.lines() {
        match serde_json::from_str::<Record>(line) {
            Ok(Record::Spawn(e)) => open.push(e),
            Ok(Record::Done { job }) => open.retain(|e| e.job != job),
            Err(_) => {}
        }
    }
    open
}

/// What recovery did with one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction {
    /// The process is gone.
    Gone,
    /// The pid belongs to another process now (start time differs): left alone.
    Reused,
    /// SIGINT ended it within the grace period.
    Interrupted,
    /// It needed SIGKILL.
    Killed,
}

/// One recovered entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovered {
    /// The journal entry.
    pub entry: JournalEntry,
    /// What happened.
    pub action: RecoveryAction,
}

fn same_process(pid: i32, start_time: u64) -> bool {
    sys::pid_alive(pid) && sys::process_start_time(pid) == Some(start_time)
}

fn signal(e: &JournalEntry, sig: i32) {
    // The whole group only when its leader is the journalled process itself.
    if e.pgid == e.pid {
        let _ = sys::kill_group(e.pgid, sig);
    } else {
        let _ = sys::kill(e.pid, sig);
    }
}

/// Takes the unfinished entries out of the journal: reads them and truncates the file, without waiting. `serve`
/// calls this **before** the server and the lanes start, so the new daemon's own spawn records are never truncated
/// away by a recovery that is still waiting for orphans (§3.7, E-30).
pub fn take_unfinished(state_dir: &Path) -> Vec<JournalEntry> {
    let entries = unfinished(state_dir);
    let p = path(state_dir);
    if p.exists() {
        let _ = std::fs::write(&p, b"");
    }
    entries
}

/// Interrupts the orphans of a crashed daemon and truncates the journal (§3.7). `grace` = SIGINT → SIGKILL delay
/// (5 s in production). Returns what happened per unfinished entry; the caller reports `Interrupted` jobs.
pub fn recover(state_dir: &Path, grace: Duration) -> Vec<Recovered> {
    recover_entries(take_unfinished(state_dir), grace)
}

/// Interrupts the orphans among `entries` (from [`take_unfinished`]): SIGINT to exact matches, SIGKILL after
/// `grace`.
pub fn recover_entries(entries: Vec<JournalEntry>, grace: Duration) -> Vec<Recovered> {
    let mut out: Vec<Recovered> = Vec::new();
    let mut signalled = Vec::new();
    for e in entries {
        if !sys::pid_alive(e.pid) {
            out.push(Recovered { entry: e, action: RecoveryAction::Gone });
        } else if !same_process(e.pid, e.start_time) {
            out.push(Recovered { entry: e, action: RecoveryAction::Reused });
        } else {
            super::log::line(&format!("journal: interrupting orphaned {} (job {}, pid {})", e.argv0, e.job, e.pid));
            signal(&e, sys::SIGINT);
            signalled.push(e);
        }
    }
    let end = Instant::now() + grace;
    while !signalled.is_empty() && Instant::now() < end {
        signalled.retain(|e| {
            if same_process(e.pid, e.start_time) {
                true
            } else {
                out.push(Recovered { entry: e.clone(), action: RecoveryAction::Interrupted });
                false
            }
        });
        std::thread::sleep(Duration::from_millis(20));
    }
    for e in signalled {
        if same_process(e.pid, e.start_time) {
            signal(&e, sys::SIGKILL);
        }
        out.push(Recovered { entry: e, action: RecoveryAction::Killed });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gdd-journal-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sleeper(ignore_int: bool) -> std::process::Child {
        let script = if ignore_int { "trap '' INT; sleep 30" } else { "sleep 30" };
        let mut c = std::process::Command::new("/bin/sh");
        c.args(["-c", script]).process_group(0);
        c.spawn().unwrap()
    }

    fn entry(job: u64, c: &std::process::Child) -> JournalEntry {
        let pid = c.id() as i32;
        JournalEntry {
            job,
            pid,
            pgid: pid,
            start_time: sys::process_start_time(pid).unwrap(),
            argv0: "sh".into(),
            lane: "main".into(),
            started_ms: 1,
        }
    }

    #[test]
    fn records_and_unfinished() {
        let d = tmp("rec");
        let j = Journal::open(&d).unwrap();
        let e = |job| JournalEntry { job, pid: 1, ..Default::default() };
        j.spawned(&e(1)).unwrap();
        j.spawned(&e(2)).unwrap();
        j.done(1).unwrap();
        // A torn line (crash during write) is ignored.
        std::fs::OpenOptions::new().append(true).open(path(&d)).unwrap().write_all(b"{\"t\":\"spa").unwrap();
        let open = unfinished(&d);
        assert_eq!(open.iter().map(|e| e.job).collect::<Vec<_>>(), vec![2]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn recovery_kills_only_exact_matches() {
        let d = tmp("recover");
        let j = Journal::open(&d).unwrap();
        let mut live = sleeper(false);
        let mut stubborn = sleeper(true);
        let mut innocent = sleeper(false);
        j.spawned(&entry(1, &live)).unwrap();
        j.spawned(&entry(2, &stubborn)).unwrap();
        // Same pid, wrong start time: a reused pid must never be signalled.
        j.spawned(&JournalEntry { start_time: entry(3, &innocent).start_time + 1, ..entry(3, &innocent) }).unwrap();
        j.spawned(&JournalEntry { job: 4, pid: 9_999_999, pgid: 9_999_999, ..Default::default() }).unwrap();
        // Give the shells time to install their traps.
        std::thread::sleep(Duration::from_millis(200));
        let mut r = recover(&d, Duration::from_millis(500));
        r.sort_by_key(|x| x.entry.job);
        let actions: Vec<_> = r.iter().map(|x| (x.entry.job, x.action)).collect();
        assert_eq!(
            actions,
            vec![
                (1, RecoveryAction::Interrupted),
                (2, RecoveryAction::Killed),
                (3, RecoveryAction::Reused),
                (4, RecoveryAction::Gone)
            ]
        );
        assert!(live.wait().is_ok());
        assert!(stubborn.wait().is_ok());
        assert!(innocent.try_wait().unwrap().is_none(), "the reused pid was left alone");
        innocent.kill().unwrap();
        innocent.wait().unwrap();
        assert!(unfinished(&d).is_empty(), "journal truncated");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Records written while a recovery still waits for its orphans survive (the lanes start right away).
    #[test]
    fn records_written_during_recovery_survive() {
        let d = tmp("during");
        let j = Journal::open(&d).unwrap();
        let mut stubborn = sleeper(true);
        j.spawned(&entry(1, &stubborn)).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let taken = take_unfinished(&d);
        assert_eq!(taken.len(), 1);
        let waiting = std::thread::spawn(move || recover_entries(taken, Duration::from_millis(400)));
        // The new daemon spawns a client of its own meanwhile.
        j.spawned(&JournalEntry { job: 7, pid: 1, ..Default::default() }).unwrap();
        let r = waiting.join().unwrap();
        assert_eq!(r.iter().map(|x| (x.entry.job, x.action)).collect::<Vec<_>>(), vec![(1, RecoveryAction::Killed)]);
        assert!(stubborn.wait().is_ok());
        assert_eq!(unfinished(&d).iter().map(|e| e.job).collect::<Vec<_>>(), vec![7], "the new record was kept");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
