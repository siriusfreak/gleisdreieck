//! Crash-loop detection (docs/DESIGN-v3-daemon.md §3.7): `<state>/crash.json` keeps abnormal exits (recorded by a
//! starting server for a predecessor that did not exit cleanly, and by `ensure` when the server it started died
//! before answering). ≥ 3 within 10 min → `ensure` answers `crash_loop` until `ensure --force`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Window.
pub const WINDOW_MS: u64 = 10 * 60 * 1000;
/// Abnormal exits within the window that make a loop.
pub const THRESHOLD: usize = 3;

/// One abnormal exit.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct CrashEntry {
    /// The dead server's pid.
    pub pid: u32,
    /// When it was noticed.
    pub at_ms: u64,
    /// What was seen (exit status, log tail).
    pub why: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
struct CrashFile {
    exits: Vec<CrashEntry>,
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join("crash.json")
}

fn load(state_dir: &Path) -> CrashFile {
    std::fs::read_to_string(path(state_dir)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Records an abnormal exit of `pid` (deduplicated by pid; entries older than the window are dropped).
pub fn record(state_dir: &Path, pid: u32, at_ms: u64, why: &str) {
    let mut f = load(state_dir);
    f.exits.retain(|e| at_ms.saturating_sub(e.at_ms) < WINDOW_MS);
    if f.exits.iter().any(|e| e.pid == pid && pid != 0) {
        return;
    }
    f.exits.push(CrashEntry { pid, at_ms, why: why.chars().take(500).collect() });
    if let Ok(s) = serde_json::to_vec_pretty(&f) {
        let _ = super::write_atomic(&path(state_dir), &s);
    }
}

/// Abnormal exits within the window before `now_ms`.
pub fn recent(state_dir: &Path, now_ms: u64) -> Vec<CrashEntry> {
    load(state_dir).exits.into_iter().filter(|e| now_ms.saturating_sub(e.at_ms) < WINDOW_MS).collect()
}

/// The daemon is in a crash loop.
pub fn in_loop(state_dir: &Path, now_ms: u64) -> bool {
    recent(state_dir, now_ms).len() >= THRESHOLD
}

/// Forgets every recorded exit (`ensure --force`).
pub fn clear(state_dir: &Path) {
    let _ = std::fs::remove_file(path(state_dir));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_in_ten_minutes() {
        let d = std::env::temp_dir().join(format!("gdd-crash-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let t = 10_000_000;
        record(&d, 1, t, "exit 101");
        record(&d, 1, t + 1, "dup");
        record(&d, 2, t + 2, "signal 9");
        assert!(!in_loop(&d, t + 3));
        record(&d, 3, t + 3, "x");
        assert!(in_loop(&d, t + 4));
        assert!(!in_loop(&d, t + WINDOW_MS + 1), "old exits age out");
        clear(&d);
        assert!(recent(&d, t).is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
