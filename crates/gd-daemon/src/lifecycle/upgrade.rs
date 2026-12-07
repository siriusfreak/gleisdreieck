//! Engine upgrades (docs/DESIGN-v3-daemon.md §3.6, E-23): the running daemon keeps its inode; it checks the
//! `(dev, inode, mtime, size)` of the engine path every 60 s and on every `hello`. A change that is stable over two
//! checks sets `upgrade_pending`; at the next idle point (no running job) the daemon emits `Restarting{"upgrade"}`,
//! flushes, and re-execs **through the launcher** (or the engine path when started without one) with
//! `serve --workspace <ws> --lock-fd 3 --from-upgrade`, keeping the lock on fd 3 across `exec`: same pid, no
//! unlocked window.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// Identity of a file version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    /// Device.
    pub dev: u64,
    /// Inode.
    pub ino: u64,
    /// Modification time (ns).
    pub mtime_ns: i128,
    /// Size.
    pub size: u64,
}

/// The stamp of `path` (following symlinks).
pub fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some(Stamp {
        dev: m.dev(),
        ino: m.ino(),
        mtime_ns: i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
        size: m.len(),
    })
}

struct Watch {
    current: Option<Stamp>,
    candidate: Option<Stamp>,
    pending: bool,
}

/// Watches the engine binary.
pub struct UpgradeWatch {
    engine: PathBuf,
    w: Mutex<Watch>,
}

impl UpgradeWatch {
    /// Starts watching `engine` (its current stamp is the running version).
    pub fn new(engine: PathBuf) -> UpgradeWatch {
        let current = stamp(&engine);
        UpgradeWatch { engine, w: Mutex::new(Watch { current, candidate: None, pending: false }) }
    }

    /// The watched path.
    pub fn engine(&self) -> &Path {
        &self.engine
    }

    /// Checks the file; returns `upgrade_pending`. A new version must be seen by two consecutive checks (an install
    /// in progress is not executed half-written). A missing file is not an upgrade.
    pub fn check(&self) -> bool {
        let now = stamp(&self.engine);
        let mut w = self.w.lock().unwrap_or_else(|e| e.into_inner());
        if w.pending {
            return true;
        }
        match now {
            Some(s) if Some(s) != w.current => {
                if w.candidate == Some(s) {
                    w.pending = true;
                } else {
                    w.candidate = Some(s);
                }
            }
            _ => w.candidate = None,
        }
        w.pending
    }

    /// The re-exec failed: accept the file as current and stop asking.
    pub fn accept_current(&self) {
        let mut w = self.w.lock().unwrap_or_else(|e| e.into_inner());
        w.current = stamp(&self.engine);
        w.candidate = None;
        w.pending = false;
    }
}

/// The re-exec command: the launcher if known, else the engine path; `extra` = flags to keep (`--idle-exit`,
/// `--trust`).
pub fn reexec_command(launcher: Option<&Path>, engine: &Path, workspace: &Path, extra: &[String]) -> Command {
    let program = launcher.filter(|l| l.is_file()).unwrap_or(engine);
    let mut c = Command::new(program);
    c.arg("serve").arg("--workspace").arg(workspace);
    c.args(["--lock-fd", "3", "--from-upgrade"]);
    c.args(extra);
    c.env_remove("GLEISDREIECK_ENGINE");
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_change_sets_pending() {
        let d = std::env::temp_dir().join(format!("gdd-upg-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let e = d.join("gleisdreieckd");
        std::fs::write(&e, "v1").unwrap();
        let w = UpgradeWatch::new(e.clone());
        assert!(!w.check());
        // Replace (new inode).
        std::fs::remove_file(&e).unwrap();
        std::fs::write(&e, "v2 longer").unwrap();
        assert!(!w.check(), "first sighting is only a candidate");
        assert!(w.check(), "stable on the second check");
        assert!(w.check(), "stays pending");
        w.accept_current();
        assert!(!w.check());
        std::fs::remove_file(&e).unwrap();
        assert!(!w.check(), "a missing engine is not an upgrade");
        let c = reexec_command(None, &e, Path::new("/ws"), &["--trust".into()]);
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert_eq!(args, ["serve", "--workspace", "/ws", "--lock-fd", "3", "--from-upgrade", "--trust"]);
        assert_eq!(c.get_program(), e.as_os_str());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
