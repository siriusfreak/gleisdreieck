//! Worktree seeding (docs/DESIGN-v3-daemon.md §5.6.8, S-10): a workspace without an index whose git common directory
//! equals that of a sibling state directory with a committed index starts from a copy of that index (immutable
//! `base-*` directories hard-linked where the file system allows, everything else copied) and its T0 state; the
//! startup T0 walk then finds every BUILD/`.bzl` difference by content hash and re-queries exactly those packages
//! (the "delta `C..HEAD`" of the design, computed from the files instead of `git diff`, so uncommitted changes count
//! too). Each worktree keeps its own daemon and main output base.
//!
//! Sibling state directories are the other entries of `<state>/..` (the per-workspace state directories of this
//! user); a candidate needs `t0/state.json` naming the same `git_common_dir` and `index/MANIFEST`. The newest one wins.

use super::IndexConfig;
use super::t0_walk::T0State;
use std::path::{Path, PathBuf};

/// Copies `src` to `dst` recursively: files under a `base-*` directory are hard-linked (immutable), others copied;
/// `tmp-*` and `build-*` directories are skipped.
pub fn copy_index(src: &Path, dst: &Path) -> std::io::Result<u64> {
    fn walk(src: &Path, dst: &Path, link: bool, n: &mut u64) -> std::io::Result<()> {
        std::fs::create_dir_all(dst)?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            let ft = e.file_type()?;
            let to = dst.join(&name);
            if ft.is_dir() {
                if name.starts_with("tmp-") || name.starts_with("build-") {
                    continue;
                }
                walk(&e.path(), &to, link || name.starts_with("base-"), n)?;
            } else if ft.is_file() {
                if name == "MANIFEST" {
                    continue; // written last
                }
                if !(link && std::fs::hard_link(e.path(), &to).is_ok()) {
                    std::fs::copy(e.path(), &to)?;
                }
                *n += 1;
            }
        }
        Ok(())
    }
    let mut n = 0;
    walk(src, dst, false, &mut n)?;
    // MANIFEST last: until it exists the copy is not an index (a crash mid-copy leaves an empty start).
    std::fs::copy(src.join("MANIFEST"), dst.join("MANIFEST.seed-tmp"))?;
    std::fs::rename(dst.join("MANIFEST.seed-tmp"), dst.join("MANIFEST"))?;
    Ok(n + 1)
}

/// The newest sibling state directory with an index of the same git repository.
pub fn find_source(state_dir: &Path, git_common_dir: &str) -> Option<PathBuf> {
    let parent = state_dir.parent()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for e in std::fs::read_dir(parent).ok()?.flatten() {
        let dir = e.path();
        if dir == state_dir || !dir.is_dir() {
            continue;
        }
        let manifest = dir.join("index").join("MANIFEST");
        let Ok(m) = std::fs::metadata(&manifest) else { continue };
        let Some(t0) = T0State::load(&dir.join("t0").join("state.json")) else { continue };
        if t0.git_common_dir.as_deref() != Some(git_common_dir) {
            continue;
        }
        let mtime = m.modified().unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
            best = Some((mtime, dir));
        }
    }
    best.map(|(_, d)| d)
}

/// Seeds `cfg`'s index when it has none; returns the source state directory.
pub fn seed_if_missing(cfg: &IndexConfig) -> Option<String> {
    if cfg.store.dir.join("MANIFEST").exists() || cfg.t0_path().exists() {
        return None;
    }
    let gcd = crate::lifecycle::registry::git_common_dir(&cfg.workspace)?;
    let src = find_source(&cfg.state_dir, &gcd)?;
    let _ = std::fs::remove_dir_all(&cfg.store.dir);
    if let Err(e) = copy_index(&src.join("index"), &cfg.store.dir) {
        crate::lifecycle::log::line(&format!("index: seeding from {} failed: {e}", src.display()));
        let _ = std::fs::remove_dir_all(&cfg.store.dir);
        return None;
    }
    let t0_dst = cfg.t0_path();
    if let Some(d) = t0_dst.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::copy(src.join("t0").join("state.json"), &t0_dst);
    let _ = std::fs::copy(src.join("t0").join("MODULE.bazel.lock"), cfg.lock_copy());
    Some(src.to_string_lossy().into_owned())
}
