//! The per-user registry of live daemons `~/.cache/gleisdreieck/daemons.json` (docs/DESIGN-v3-daemon.md §3.2, §3.5,
//! S-10): `{w12, pid, workspace, git_common_dir, last_active_ms, host_id}` per daemon, updated under
//! `daemons.json.lock` (`flock`) with atomic rewrites. Used for worktree seeding (WP23) and the LRU idle exit (more
//! than 3 live daemons → the least recently active one exits after 5 idle minutes).

use super::lock;
use crate::config::LRU_MAX_ALIVE;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One daemon.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Entry {
    /// Workspace hash.
    pub w12: String,
    /// Daemon pid.
    pub pid: u32,
    /// Canonical workspace root.
    pub workspace: String,
    /// `git rev-parse --git-common-dir` equivalent (worktree seeding), if the workspace is a git checkout.
    pub git_common_dir: Option<String>,
    /// Last client activity (ms since the epoch).
    pub last_active_ms: u64,
    /// Host id (entries of other hosts sharing the home are left alone).
    pub host_id: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
struct File {
    daemons: Vec<Entry>,
}

/// The registry file.
#[derive(Debug, Clone)]
pub struct Registry {
    path: PathBuf,
    host_id: String,
}

impl Registry {
    /// The registry at `path` as seen from host `host_id`.
    pub fn new(path: PathBuf, host_id: String) -> Registry {
        Registry { path, host_id }
    }

    /// Runs `f` on the entries under the registry lock (dead pids of this host are pruned first).
    fn update<R>(&self, f: impl FnOnce(&mut Vec<Entry>) -> R) -> std::io::Result<R> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let lf = lock::open(&self.path.with_extension("json.lock"))?;
        lf.lock()?;
        let mut file: File =
            std::fs::read_to_string(&self.path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        file.daemons.retain(|e| e.host_id != self.host_id || crate::sys::pid_alive(e.pid as i32));
        let r = f(&mut file.daemons);
        let bytes = serde_json::to_vec_pretty(&file).map_err(std::io::Error::other)?;
        super::write_atomic(&self.path, &bytes)?;
        Ok(r)
    }

    /// Adds or replaces the entry of `e.w12`.
    pub fn register(&self, e: Entry) -> std::io::Result<()> {
        self.update(|v| {
            v.retain(|x| !(x.w12 == e.w12 && x.host_id == e.host_id));
            v.push(e);
        })
    }

    /// Updates `last_active_ms` of `(w12, pid)`.
    pub fn touch(&self, w12: &str, pid: u32, now_ms: u64) -> std::io::Result<()> {
        self.update(|v| {
            for e in v.iter_mut().filter(|e| e.w12 == w12 && e.pid == pid) {
                e.last_active_ms = now_ms;
            }
        })
    }

    /// Removes the entry of `(w12, pid)`.
    pub fn remove(&self, w12: &str, pid: u32) -> std::io::Result<()> {
        self.update(|v| v.retain(|e| !(e.w12 == w12 && e.pid == pid)))
    }

    /// Live entries of this host.
    pub fn alive(&self) -> std::io::Result<Vec<Entry>> {
        let host = self.host_id.clone();
        self.update(|v| v.iter().filter(|e| e.host_id == host).cloned().collect())
    }

    /// More than 3 daemons of this host are alive and `w12` is the least recently active (S-10).
    pub fn is_lru_victim(&self, w12: &str) -> bool {
        let Ok(v) = self.alive() else { return false };
        v.len() > LRU_MAX_ALIVE && v.iter().min_by_key(|e| e.last_active_ms).is_some_and(|e| e.w12 == w12)
    }
}

/// The git common directory of a workspace, from the file system only (no `git` process): `.git` directory → itself;
/// `.git` file (`gitdir: X`, a worktree) → `X/commondir` resolved against `X`, else `X`.
pub fn git_common_dir(workspace: &Path) -> Option<String> {
    let dot = workspace.join(".git");
    let meta = std::fs::metadata(&dot).ok()?;
    if meta.is_dir() {
        return Some(dot.to_string_lossy().to_string());
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let gitdir = text.lines().find_map(|l| l.strip_prefix("gitdir:")).map(str::trim)?;
    let gitdir = if Path::new(gitdir).is_absolute() { PathBuf::from(gitdir) } else { workspace.join(gitdir) };
    let common = std::fs::read_to_string(gitdir.join("commondir")).ok().map(|c| c.trim().to_string());
    let dir = match common {
        Some(c) if Path::new(&c).is_absolute() => PathBuf::from(c),
        Some(c) => gitdir.join(c),
        None => gitdir,
    };
    Some(std::fs::canonicalize(&dir).unwrap_or(dir).to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_touch_lru() {
        let d = std::env::temp_dir().join(format!("gdd-reg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let r = Registry::new(d.join("daemons.json"), "host-a".into());
        let me = std::process::id();
        let e = |w12: &str, t| Entry {
            w12: w12.into(),
            pid: me,
            last_active_ms: t,
            host_id: "host-a".into(),
            ..Default::default()
        };
        r.register(e("a", 10)).unwrap();
        r.register(e("b", 20)).unwrap();
        r.register(e("c", 30)).unwrap();
        assert!(!r.is_lru_victim("a"), "three daemons are fine");
        r.register(e("d", 40)).unwrap();
        assert!(r.is_lru_victim("a"));
        r.touch("a", me, 50).unwrap();
        assert!(r.is_lru_victim("b"));
        // Dead pids of this host are pruned; other hosts' entries are kept.
        r.register(Entry { pid: 9_999_999, ..e("dead", 1) }).unwrap();
        r.register(Entry { pid: 9_999_999, host_id: "host-b".into(), ..e("other", 1) }).unwrap();
        assert_eq!(r.alive().unwrap().len(), 4);
        let raw = std::fs::read_to_string(d.join("daemons.json")).unwrap();
        assert!(raw.contains("host-b") && !raw.contains("\"dead\""));
        r.remove("a", me).unwrap();
        assert_eq!(r.alive().unwrap().len(), 3);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn git_dirs() {
        let d = std::env::temp_dir().join(format!("gdd-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("main/.git/worktrees/wt")).unwrap();
        std::fs::create_dir_all(d.join("wt")).unwrap();
        std::fs::write(d.join("main/.git/worktrees/wt/commondir"), "../..\n").unwrap();
        std::fs::write(d.join("wt/.git"), format!("gitdir: {}\n", d.join("main/.git/worktrees/wt").display())).unwrap();
        let main = git_common_dir(&d.join("main")).unwrap();
        assert!(main.ends_with("main/.git"));
        let wt = git_common_dir(&d.join("wt")).unwrap();
        assert_eq!(std::fs::canonicalize(&wt).unwrap(), std::fs::canonicalize(&main).unwrap());
        assert_eq!(git_common_dir(&d), None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
