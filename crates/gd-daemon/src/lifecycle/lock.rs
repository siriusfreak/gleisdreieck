//! The workspace lock `run/<w12>.lock` (docs/DESIGN-v3-daemon.md §3.2–§3.4, F-M7, E-5, E-23): next to the socket in
//! the fixed run directory, `flock`ed (`File::try_lock`) for the server's lifetime, handed from `ensure` to the
//! server as fd 3 (`flock` locks belong to the open file description, so there is no unlocked gap). Content
//! (rewritten by the holder): `{pid, host_id, boot_id, state_dir, version, started_ms}`. A lock whose content names
//! another host is never broken (`other_host`, F-M8, E-24).

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

/// The lock file content.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct LockContent {
    /// Server pid.
    pub pid: u32,
    /// `/etc/machine-id` or `IOPlatformUUID`.
    pub host_id: String,
    /// Boot id (a lock from before a reboot is stale).
    pub boot_id: String,
    /// The server's state directory.
    pub state_dir: String,
    /// Engine version.
    pub version: String,
    /// Start (ms since the epoch).
    pub started_ms: u64,
}

/// Outcome of a lock attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryLock {
    /// We hold it now.
    Acquired,
    /// Another open file description holds it.
    Held,
}

/// Opens (creating, 0600) the lock file without truncating it.
pub fn open(path: &Path) -> std::io::Result<File> {
    std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(path)
}

/// `flock(LOCK_EX | LOCK_NB)`.
pub fn try_lock(f: &File) -> std::io::Result<TryLock> {
    match f.try_lock() {
        Ok(()) => Ok(TryLock::Acquired),
        Err(std::fs::TryLockError::WouldBlock) => Ok(TryLock::Held),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// The current content (`None` when missing, empty or unreadable).
pub fn read_content(path: &Path) -> Option<LockContent> {
    let s = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(s.trim()).ok()
}

/// Rewrites the content through the locked file.
pub fn write_content(f: &File, c: &LockContent) -> std::io::Result<()> {
    let mut s = serde_json::to_string(c).map_err(std::io::Error::other)?;
    s.push('\n');
    f.set_len(0)?;
    f.write_all_at(s.as_bytes(), 0)?;
    let mut w = f;
    w.flush()?;
    f.sync_data()
}

/// The lock's content names another host: never break it (§3.4).
pub fn names_other_host(c: &LockContent, host_id: &str) -> bool {
    !c.host_id.is_empty() && c.host_id != host_id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_and_shared_by_dup() {
        let d = std::env::temp_dir().join(format!("gdd-lock-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("w.lock");
        let a = open(&p).unwrap();
        assert_eq!(try_lock(&a).unwrap(), TryLock::Acquired);
        let b = open(&p).unwrap();
        assert_eq!(try_lock(&b).unwrap(), TryLock::Held, "a second open file description is excluded");
        // A dup of the holder shares the lock (the fd-3 handoff relies on this).
        let a2 = a.try_clone().unwrap();
        drop(a);
        assert_eq!(try_lock(&b).unwrap(), TryLock::Held, "still held through the dup");
        let c = LockContent { pid: 7, host_id: "h".into(), state_dir: "/s".into(), ..Default::default() };
        write_content(&a2, &c).unwrap();
        write_content(&a2, &LockContent { pid: 8, ..c.clone() }).unwrap();
        assert_eq!(read_content(&p).unwrap().pid, 8);
        drop(a2);
        assert_eq!(try_lock(&b).unwrap(), TryLock::Acquired);
        assert!(names_other_host(&c, "x"));
        assert!(!names_other_host(&c, "h"));
        assert!(!names_other_host(&LockContent::default(), "h"));
        std::fs::write(&p, "garbage").unwrap();
        assert_eq!(read_content(&p), None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
