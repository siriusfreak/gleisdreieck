//! `gleisdreieck-daemon` — the launcher (docs/DESIGN-v3-daemon.md §3.1, D21; WP22). The only program the host pins
//! (`process:gleisdreieck-daemon`, path + file hash), so it is small and frozen (`launcher-v1`): it finds the engine
//! `gleisdreieckd` **next to itself** and `exec`s it with the same arguments (Unix `exec` keeps the pid the host
//! tracks). It has no protocol knowledge besides the frozen `engine_missing` line of the `ensure` contract (§3.3).
//!
//! Lookup (first match wins; §3.1): `D` = directory of the launcher path as invoked (`argv[0]` if absolute, else
//! `current_exe()`), final component not resolved; `R` = directory of `realpath(launcher)`.
//! 1. `D/gleisdreieckd` (cargo install, install.sh, Homebrew's linked `bin/`)
//! 2. `D/../libexec/gleisdreieck/gleisdreieckd` (release tarball extracted in place)
//! 3. `R/gleisdreieckd`, then `R/../libexec/gleisdreieck/gleisdreieckd` (launcher symlinked from elsewhere)
//! 4. debug builds only: `$GLEISDREIECK_ENGINE` (absolute); release launchers ignore it.
//!
//! Every candidate must be an executable regular file owned by the current uid or root and not group/world-writable,
//! in a directory with the same property (checked for the path as found and for its `realpath`). The engine learns
//! the launcher path through `GLEISDREIECK_LAUNCHER` (it re-execs through the launcher on upgrades, §3.6).

#![deny(unsafe_code)]

#[cfg(target_family = "wasm")]
compile_error!("native only");

#[cfg(unix)]
#[allow(unsafe_code)]
mod sys;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Engine file name.
const ENGINE: &str = "gleisdreieckd";
/// Set for the engine: the launcher path as invoked (frozen with `launcher-v1`).
const LAUNCHER_ENV: &str = "GLEISDREIECK_LAUNCHER";
/// Debug builds only: absolute engine path, tried last.
const DEBUG_ENGINE_ENV: &str = "GLEISDREIECK_ENGINE";

/// The candidate engine paths of rules 1–3, in order (`real` = `realpath(launcher)`).
fn candidates(invoked: &Path, real: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(4);
    for dir in [invoked.parent(), real.and_then(Path::parent)].into_iter().flatten() {
        out.push(dir.join(ENGINE));
        out.push(dir.join("..").join("libexec").join("gleisdreieck").join(ENGINE));
    }
    out
}

#[cfg(unix)]
mod lookup {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    /// Owned by `uid` or root and not group/world-writable.
    fn safe(m: &std::fs::Metadata, uid: u32) -> bool {
        (m.uid() == uid || m.uid() == 0) && m.permissions().mode() & 0o022 == 0
    }

    /// The directory containing `p` is safe.
    fn dir_safe(p: &Path, uid: u32) -> bool {
        p.parent().and_then(|d| std::fs::metadata(d).ok()).is_some_and(|m| m.is_dir() && safe(&m, uid))
    }

    /// `p` may be executed as the engine (§3.1, §8.8).
    pub fn trusted(p: &Path, uid: u32) -> bool {
        let Ok(m) = std::fs::metadata(p) else { return false };
        m.is_file()
            && safe(&m, uid)
            && m.permissions().mode() & 0o111 != 0
            && dir_safe(p, uid)
            && std::fs::canonicalize(p).is_ok_and(|r| dir_safe(&r, uid))
    }

    /// The engine for a launcher invoked as `invoked` (`debug` = `$GLEISDREIECK_ENGINE` in debug builds).
    pub fn find_engine(invoked: &Path, debug: Option<&Path>, uid: u32) -> Option<PathBuf> {
        let real = std::fs::canonicalize(invoked).ok();
        candidates(invoked, real.as_deref())
            .into_iter()
            .chain(debug.filter(|p| p.is_absolute()).map(Path::to_path_buf))
            .find(|c| trusted(c, uid))
    }
}

/// `s` as a JSON string literal.
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The frozen `engine_missing` line (§3.3); exit code 3.
fn engine_missing(message: &str) -> ExitCode {
    println!(r#"{{"ok":false,"code":"engine_missing","message":{},"retry_ms":0}}"#, json_str(message));
    ExitCode::from(3)
}

#[cfg(unix)]
fn main() -> ExitCode {
    use std::os::unix::process::CommandExt;
    let mut args = std::env::args_os();
    let argv0 = args.next().map(PathBuf::from).unwrap_or_default();
    let rest: Vec<_> = args.collect();
    let invoked = if argv0.is_absolute() { argv0 } else { std::env::current_exe().unwrap_or(argv0) };
    let debug = if cfg!(debug_assertions) { std::env::var_os(DEBUG_ENGINE_ENV).map(PathBuf::from) } else { None };
    let Some(engine) = lookup::find_engine(&invoked, debug.as_deref(), sys::getuid()) else {
        return engine_missing(&format!(
            "{ENGINE} was not found next to {} (or it is not owned by you or root, or writable by others)",
            invoked.display()
        ));
    };
    let err = std::process::Command::new(&engine).args(&rest).env(LAUNCHER_ENV, &invoked).exec();
    engine_missing(&format!("cannot execute {}: {err}", engine.display()))
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    engine_missing("the daemon is not available on this platform yet (WP30)")
}
