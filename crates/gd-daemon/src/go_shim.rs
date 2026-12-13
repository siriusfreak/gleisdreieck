//! The global `gopackagesdriver` shim (`packaging/shim/gopackagesdriver`, `gd_model_writers::go::SHIM_TEXT`).
//!
//! gopls looks up a program named `gopackagesdriver` on its `PATH` when `GOPACKAGESDRIVER` is unset
//! (golang.org/x/tools `go/packages/external.go` `findExternalDriver`; gopls 0.24 `internal/cache/view.go`). OpenIDEA
//! starts language servers with the login shell's `PATH` followed by fixed per-user and system directories
//! (`ide-core/src/tool_path.rs` `search_dirs`: `~/.local/bin`, `~/go/bin`, …, `/opt/homebrew/bin`, `/usr/local/bin`),
//! so a shim in `~/.local/bin` is found without any IDE setting. The shim runs the workspace's
//! `.bazelbsp/gopackagesdriver.sh` in a synced Bazel workspace and answers `{"NotHandled":true}` (go/packages then
//! falls back to `go list`) anywhere else.
//!
//! install.sh and the Homebrew formula install it next to the daemon; the daemon also installs it (into
//! `~/.local/bin`) or refreshes an older copy of ours after a sync of a Go workspace ([`ensure`]), and
//! `gleisdreieckd install-gopackagesdriver [--bin-dir D]` does it by hand. A different program of that name is never
//! replaced: the sync then falls back to `GOPACKAGESDRIVER` in `.openidea/settings.toml`.

use gd_model_writers::go;
use std::path::{Path, PathBuf};

/// Where the shim is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShimState {
    /// Our current shim is the first `gopackagesdriver` on the language servers' search path.
    Current(PathBuf),
    /// Installed now (there was none).
    Installed(PathBuf),
    /// An older shim of ours was replaced.
    Updated(PathBuf),
    /// Another program named `gopackagesdriver` comes first: gopls runs that one.
    Foreign(PathBuf),
    /// No shim and it could not be installed.
    Failed(String),
}

impl ShimState {
    /// Whether gopls (started from now on) finds our shim.
    pub fn usable(&self) -> bool {
        matches!(self, ShimState::Current(_) | ShimState::Installed(_) | ShimState::Updated(_))
    }

    /// One status line.
    pub fn line(&self) -> String {
        match self {
            ShimState::Current(p) => format!("gopackagesdriver shim: {}", p.display()),
            ShimState::Installed(p) => format!("gopackagesdriver shim installed: {}", p.display()),
            ShimState::Updated(p) => format!("gopackagesdriver shim updated: {}", p.display()),
            ShimState::Foreign(p) => format!("another gopackagesdriver comes first on PATH: {}", p.display()),
            ShimState::Failed(e) => format!("gopackagesdriver shim not installed: {e}"),
        }
    }
}

/// The directories OpenIDEA searches for a language server's programs, in its order (`tool_path::search_dirs`):
/// `PATH`, then the per-user tool directories, then the system ones. Only absolute ones, each once.
pub fn search_dirs(path_env: &str, home: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::split_paths(path_env).collect();
    if !home.is_empty() {
        for d in [".cargo/bin", ".local/bin", "go/bin"] {
            dirs.push(Path::new(home).join(d));
        }
    }
    for d in ["/opt/homebrew/bin", "/usr/local/go/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        dirs.push(PathBuf::from(d));
    }
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| d.is_absolute() && seen.insert(d.clone()));
    dirs
}

/// The directory the daemon installs the shim into: `~/.local/bin`.
pub fn default_dir(home: &str) -> Option<PathBuf> {
    (!home.is_empty()).then(|| Path::new(home).join(".local/bin"))
}

fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The first executable `gopackagesdriver` in `dirs`.
pub fn find(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(go::SHIM_NAME)).find(|p| executable(p))
}

/// Writes the shim into `dir` (created if needed; atomic rename; mode 0755).
pub fn install_into(dir: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let dest = dir.join(go::SHIM_NAME);
    let tmp = dir.join(format!(".{}.{}.tmp", go::SHIM_NAME, std::process::id()));
    std::fs::write(&tmp, go::SHIM_TEXT).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    let res = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
        .and_then(|_| std::fs::rename(&tmp, &dest))
        .map_err(|e| format!("cannot install {}: {e}", dest.display()));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map(|_| dest)
}

/// Makes our current shim the one gopls finds: keeps it, replaces an older one of ours, or installs it into
/// `default` when there is none. Never touches a foreign program.
pub fn ensure(dirs: &[PathBuf], default: Option<&Path>) -> ShimState {
    match find(dirs) {
        Some(p) => {
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            if text == go::SHIM_TEXT {
                ShimState::Current(p)
            } else if go::is_our_shim(&text) {
                match p.parent().map(install_into) {
                    Some(Ok(p)) => ShimState::Updated(p),
                    // Still ours (older): it works; the next release's installer updates it.
                    _ => ShimState::Current(p),
                }
            } else {
                ShimState::Foreign(p)
            }
        }
        None => match default {
            Some(d) => match install_into(d) {
                Ok(p) => ShimState::Installed(p),
                Err(e) => ShimState::Failed(e),
            },
            None => ShimState::Failed("no home directory".into()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gd-shim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn search_dirs_follow_the_ide_order() {
        let d = search_dirs("/a:/b:rel:/a", "/h");
        let s: Vec<String> = d.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(&s[..5], ["/a", "/b", "/h/.cargo/bin", "/h/.local/bin", "/h/go/bin"]);
        assert!(s.contains(&"/opt/homebrew/bin".to_string()));
        assert!(!s.contains(&"rel".to_string()));
    }

    #[test]
    fn installs_refreshes_and_never_replaces_a_foreign_driver() {
        let root = tmp("ensure");
        let (a, b) = (root.join("a"), root.join("b"));
        let dirs = vec![a.clone(), b.clone()];
        // None: installed into the default directory.
        assert_eq!(ensure(&dirs, Some(&b)), ShimState::Installed(b.join("gopackagesdriver")));
        assert_eq!(ensure(&dirs, Some(&b)), ShimState::Current(b.join("gopackagesdriver")));
        // An older one of ours is replaced in place.
        std::fs::write(b.join("gopackagesdriver"), "#!/bin/sh\n# gleisdreieck-gopackagesdriver-shim v0\n").unwrap();
        assert_eq!(ensure(&dirs, Some(&b)), ShimState::Updated(b.join("gopackagesdriver")));
        assert_eq!(std::fs::read_to_string(b.join("gopackagesdriver")).unwrap(), go::SHIM_TEXT);
        // A foreign one earlier on the path wins and is left alone.
        install_into(&a).unwrap();
        std::fs::write(a.join("gopackagesdriver"), "#!/bin/sh\necho {}\n").unwrap();
        assert_eq!(ensure(&dirs, Some(&b)), ShimState::Foreign(a.join("gopackagesdriver")));
        assert_eq!(std::fs::read_to_string(a.join("gopackagesdriver")).unwrap(), "#!/bin/sh\necho {}\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The shim itself: NotHandled outside a synced workspace, the workspace script inside one (also from a
    /// subdirectory), and the walk stops at the nearest workspace boundary.
    #[test]
    fn shim_answers_not_handled_or_runs_the_workspace_script() {
        let root = tmp("run");
        let bin = install_into(&root.join("bin")).unwrap();
        let run = |cwd: &Path| {
            let out = std::process::Command::new(&bin)
                .arg("./...")
                .current_dir(cwd)
                .env("PWD", cwd)
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap()
        };
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(run(&plain), "{\"NotHandled\":true}\n");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".bazelbsp")).unwrap();
        std::fs::create_dir_all(ws.join("go/pkg")).unwrap();
        std::fs::write(ws.join("MODULE.bazel"), "").unwrap();
        // A workspace without the script (never synced): NotHandled.
        assert_eq!(run(&ws.join("go/pkg")), "{\"NotHandled\":true}\n");
        let script = ws.join(".bazelbsp/gopackagesdriver.sh");
        std::fs::write(&script, "#!/bin/sh\necho \"driver $*\"\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(run(&ws), "driver ./...\n");
        assert_eq!(run(&ws.join("go/pkg")), "driver ./...\n");
        // A nested workspace without the script stops the walk.
        let nested = ws.join("go/nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("WORKSPACE"), "").unwrap();
        assert_eq!(run(&nested), "{\"NotHandled\":true}\n");
        let _ = std::fs::remove_dir_all(&root);
    }
}
