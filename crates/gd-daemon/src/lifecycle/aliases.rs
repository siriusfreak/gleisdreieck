//! Project aliases `run/<p12>.sock` → `<w12>.sock` (docs/DESIGN-v3-daemon.md §3.2, F-m4, E-25): created for every
//! project root the daemon served whose `p12 ≠ w12` (`root.alias` from `ensure`, `serve --workspace X` for X as
//! given and `realpath(X)`, `serve --alias`), persisted in `<state>/aliases.json`, recreated at every `serve` start
//! and **left in place on exit** (a dangling alias fails `connect` harmlessly). Only symlinks named
//! `[0-9a-f]{12}.sock` pointing to a sibling are created; a non-symlink file is never replaced (§8.2).

use crate::config::DaemonPaths;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn file(paths: &DaemonPaths) -> PathBuf {
    paths.state("aliases.json")
}

/// Persisted alias roots.
pub fn load(paths: &DaemonPaths) -> BTreeSet<String> {
    std::fs::read_to_string(file(paths)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save(paths: &DaemonPaths, roots: &BTreeSet<String>) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(roots).map_err(std::io::Error::other)?;
    super::write_atomic(&file(paths), &bytes)
}

/// Creates (or refreshes) the alias of `project_root`; returns the alias path, or the workspace socket when the
/// hashes are equal. Persists the root unless `persist` is false.
pub fn create(paths: &DaemonPaths, project_root: &str, persist: bool) -> std::io::Result<PathBuf> {
    let Some(alias) = paths.alias_for(project_root) else { return Ok(paths.socket.clone()) };
    let target = paths.socket.file_name().map(PathBuf::from).unwrap_or_default();
    match std::fs::symlink_metadata(&alias) {
        Ok(m) if m.file_type().is_symlink() => {
            if std::fs::read_link(&alias).ok().as_deref() != Some(target.as_path()) {
                std::fs::remove_file(&alias)?;
                std::os::unix::fs::symlink(&target, &alias)?;
            }
        }
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} exists and is not an alias; not replacing it", alias.display()),
            ));
        }
        Err(_) => {
            // Atomically via a temporary link + rename (another daemon may race on a colliding name).
            let tmp = alias.with_extension(format!("a{}", std::process::id()));
            let _ = std::fs::remove_file(&tmp);
            std::os::unix::fs::symlink(&target, &tmp)?;
            std::fs::rename(&tmp, &alias)?;
        }
    }
    if persist {
        let mut roots = load(paths);
        if roots.insert(project_root.to_string()) {
            save(paths, &roots)?;
        }
    }
    Ok(alias)
}

/// Recreates every persisted alias plus `extra` (persisted too); errors are logged and skipped.
pub fn restore(paths: &DaemonPaths, extra: &[String]) -> Vec<PathBuf> {
    let mut roots = load(paths);
    roots.extend(extra.iter().cloned());
    let mut out = Vec::new();
    for r in &roots {
        match create(paths, r, false) {
            Ok(p) => out.push(p),
            Err(e) => {
                super::log::line(&format!("alias for {r}: {e}"));
            }
        }
    }
    let _ = save(paths, &roots);
    out
}

/// Every root form `serve --workspace X` should alias: X as given and its canonical form.
pub fn serve_roots(given: &Path) -> Vec<String> {
    let mut v = vec![given.to_string_lossy().trim_end_matches('/').to_string()];
    if let Ok(c) = std::fs::canonicalize(given) {
        v.push(c.to_string_lossy().to_string());
    }
    v.retain(|s| !s.is_empty());
    v.dedup();
    v
}
