//! Directory hardening (§3.2, §8.2): the run directory, `~/.cache/gleisdreieck` and the state directory are created
//! 0700 and checked with `lstat` on every start: a directory, not a symlink, owned by the daemon's uid, no group or
//! other permission bits. Anything else → `unsafe_dir`, no start.

use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Why a directory is not private.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirError {
    /// It is a symlink.
    Symlink(PathBuf),
    /// It is not a directory.
    NotDir(PathBuf),
    /// Owned by another uid.
    Owner {
        /// The directory.
        path: PathBuf,
        /// Its owner.
        uid: u32,
    },
    /// Group/other permission bits set.
    Mode {
        /// The directory.
        path: PathBuf,
        /// Its mode (permission bits).
        mode: u32,
    },
    /// Could not be created or inspected.
    Io {
        /// The directory.
        path: PathBuf,
        /// The error.
        error: String,
    },
}

impl std::fmt::Display for DirError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DirError::Symlink(p) => write!(f, "{} is a symbolic link", p.display()),
            DirError::NotDir(p) => write!(f, "{} is not a directory", p.display()),
            DirError::Owner { path, uid } => write!(f, "{} is owned by uid {uid}, not by you", path.display()),
            DirError::Mode { path, mode } => {
                write!(f, "{} has mode {mode:o}; it must not be accessible to others (chmod 700)", path.display())
            }
            DirError::Io { path, error } => write!(f, "{}: {error}", path.display()),
        }
    }
}

fn io(path: &Path, e: std::io::Error) -> DirError {
    DirError::Io { path: path.to_path_buf(), error: e.to_string() }
}

/// `lstat` checks of an existing directory.
pub fn check_private(path: &Path, uid: u32) -> Result<(), DirError> {
    let m = std::fs::symlink_metadata(path).map_err(|e| io(path, e))?;
    if m.file_type().is_symlink() {
        return Err(DirError::Symlink(path.to_path_buf()));
    }
    if !m.is_dir() {
        return Err(DirError::NotDir(path.to_path_buf()));
    }
    if m.uid() != uid {
        return Err(DirError::Owner { path: path.to_path_buf(), uid: m.uid() });
    }
    let mode = m.permissions().mode() & 0o7777;
    if mode & 0o077 != 0 {
        return Err(DirError::Mode { path: path.to_path_buf(), mode });
    }
    Ok(())
}

/// Creates `path` with mode 0700 if missing (its parent must exist), then [`check_private`].
pub fn ensure_private(path: &Path, uid: u32) -> Result<(), DirError> {
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(io(path, e)),
    }
    check_private(path, uid)
}

/// Makes every directory from `private_from` (inclusive) down to `dir` private; the directories above
/// `private_from` are created with default permissions if missing (e.g. `~/.cache`). `private_from` must be `dir`
/// or one of its ancestors (otherwise only `dir` is made private).
pub fn ensure_private_chain(dir: &Path, private_from: &Path, uid: u32) -> Result<(), DirError> {
    let from = if dir.starts_with(private_from) { private_from } else { dir };
    if let Some(parent) = from.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    }
    let mut cur = from.to_path_buf();
    ensure_private(&cur, uid)?;
    let rest = dir.strip_prefix(from).map_err(|e| DirError::Io { path: dir.to_path_buf(), error: e.to_string() })?;
    for comp in rest.components() {
        cur.push(comp);
        ensure_private(&cur, uid)?;
    }
    Ok(())
}

/// Where the private part of a state directory starts: `~/.cache/gleisdreieck` (default layout),
/// `/var/tmp/gleisdreieck-<uid>` (non-local homes), else the state directory itself (`$GLEISDREIECK_STATE_DIR`,
/// `$XDG_CACHE_HOME/gleisdreieck/…` → its `gleisdreieck` directory).
pub fn state_private_root(state_dir: &Path) -> PathBuf {
    let mut cur = state_dir;
    while let Some(parent) = cur.parent() {
        let name = cur.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if name == "gleisdreieck" || name.starts_with("gleisdreieck-") {
            return cur.to_path_buf();
        }
        cur = parent;
    }
    state_dir.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gdd-dirs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn private_dirs_are_created_and_checked() {
        let d = tmp("ok");
        let uid = crate::sys::getuid();
        let run = d.join("home/.cache/gleisdreieck/run");
        ensure_private_chain(&run, &d.join("home/.cache/gleisdreieck"), uid).unwrap();
        for p in [d.join("home/.cache/gleisdreieck"), run.clone()] {
            let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", p.display());
        }
        // Idempotent.
        ensure_private_chain(&run, &d.join("home/.cache/gleisdreieck"), uid).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unsafe_dirs_are_refused() {
        let d = tmp("bad");
        let uid = crate::sys::getuid();
        // 0755
        let open = d.join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(ensure_private(&open, uid), Err(DirError::Mode { path: open.clone(), mode: 0o755 }));
        // symlink to a private dir
        let real = d.join("real");
        ensure_private(&real, uid).unwrap();
        let link = d.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(ensure_private(&link, uid), Err(DirError::Symlink(link.clone())));
        // foreign owner (stub uid: the directory is ours, the daemon pretends to be someone else)
        assert_eq!(check_private(&real, uid + 1), Err(DirError::Owner { path: real.clone(), uid }));
        // a file
        let file = d.join("file");
        std::fs::write(&file, "").unwrap();
        assert_eq!(ensure_private(&file, uid), Err(DirError::NotDir(file.clone())));
        // missing parent
        assert!(matches!(ensure_private(&d.join("no/such"), uid), Err(DirError::Io { .. })));
        assert!(DirError::Mode { path: open, mode: 0o755 }.to_string().contains("755"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn state_roots() {
        assert_eq!(
            state_private_root(Path::new("/h/.cache/gleisdreieck/ws/0123")),
            PathBuf::from("/h/.cache/gleisdreieck")
        );
        assert_eq!(
            state_private_root(Path::new("/var/tmp/gleisdreieck-501/ws/0123")),
            PathBuf::from("/var/tmp/gleisdreieck-501")
        );
        assert_eq!(state_private_root(Path::new("/custom/state")), PathBuf::from("/custom/state"));
    }
}
