//! Validation of RPC inputs (§8.4, §8.6): workspace-relative paths, labels, target patterns, and the few absolute
//! paths the protocol accepts (`root.open.root`, `output.read.path`, `run.bep_poll.path`).

use gd_label::patterns::TargetPattern;
use std::path::{Path, PathBuf};

/// Longest workspace-relative path accepted.
pub const MAX_PATH: usize = 4096;
/// Longest label or pattern (§8.4).
pub const MAX_PATTERN: usize = 32 * 1024;
/// Most patterns per request/stage (§8.4).
pub const MAX_PATTERNS: usize = 10_000;

/// A rejected input (becomes `BadParams` / `NotFound` with this text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub String);

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn bad(msg: impl Into<String>) -> Invalid {
    Invalid(msg.into())
}

/// A workspace-relative path from RPC (§8.6): no NUL, no `\`, not absolute, no `..` segment, ≤ 4 KiB. Returns it
/// normalised (`gd_core::paths`; `""` for the workspace root).
pub fn ws_rel(p: &str) -> Result<String, Invalid> {
    if p.len() > MAX_PATH {
        return Err(bad("path too long"));
    }
    if p.contains('\0') || p.contains('\\') {
        return Err(bad(format!("invalid character in path {p:?}")));
    }
    if p.starts_with('/') {
        return Err(bad(format!("absolute path not allowed here: {p:?}")));
    }
    if p.split('/').any(|s| s == "..") {
        return Err(bad(format!("'..' not allowed in {p:?}")));
    }
    let n = gd_core::paths::normalize(p);
    Ok(if n == "." { String::new() } else { n })
}

/// A label (`//pkg:name`, `@repo//…`, relative `:name`) as written; ≤ 32 KiB, no NUL.
pub fn label(s: &str) -> Result<gd_label::Label, Invalid> {
    if s.len() > MAX_PATTERN || s.contains('\0') {
        return Err(bad("invalid label"));
    }
    gd_label::parse(s).map_err(|e| bad(format!("invalid label {s:?}: {e:?}")))
}

/// One target pattern (§8.4): parsed with `gd_label`; a leading `-` only as exclusion syntax; ≤ 32 KiB; no NUL or
/// newline (the pattern file is line based).
pub fn pattern(s: &str) -> Result<TargetPattern, Invalid> {
    if s.len() > MAX_PATTERN || s.contains(['\0', '\n', '\r']) {
        return Err(bad("invalid target pattern"));
    }
    if s.trim_start().starts_with("--") {
        return Err(bad(format!("{s:?} is a flag, not a target pattern")));
    }
    gd_label::patterns::parse_pattern(s).map_err(|e| bad(format!("invalid target pattern {s:?}: {e:?}")))
}

/// A list of target patterns (≤ 10 000).
pub fn patterns<S: AsRef<str>>(list: &[S]) -> Result<Vec<TargetPattern>, Invalid> {
    if list.len() > MAX_PATTERNS {
        return Err(bad(format!("{} target patterns (at most {MAX_PATTERNS})", list.len())));
    }
    list.iter().map(|s| pattern(s.as_ref())).collect()
}

/// `root.open.root` (§4.3, §8.6): the root must canonicalise to the workspace or below. Returns the v2.1 prefix of
/// the root inside the workspace (`""` or `"sub/dir/"`).
pub fn root_in_workspace(root: &str, workspace: &Path) -> Result<String, Invalid> {
    if root.is_empty() || root.contains('\0') || !root.starts_with('/') {
        return Err(bad(format!("project root must be an absolute path: {root:?}")));
    }
    let canon = std::fs::canonicalize(root).map_err(|e| bad(format!("{root}: {e}")))?;
    let rel = canon.strip_prefix(workspace).map_err(|_| bad(format!("{root} is in a different workspace")))?;
    let rel = rel.to_string_lossy();
    Ok(if rel.is_empty() { String::new() } else { format!("{rel}/") })
}

/// An absolute path that must lie under one of `roots` after canonicalisation (`output.read.path`).
pub fn abs_under(path: &str, roots: &[&Path]) -> Result<PathBuf, Invalid> {
    if !path.starts_with('/') || path.contains('\0') {
        return Err(bad(format!("expected an absolute path: {path:?}")));
    }
    let canon = std::fs::canonicalize(path).map_err(|e| bad(format!("{path}: {e}")))?;
    let ok = roots.iter().any(|r| std::fs::canonicalize(r).is_ok_and(|r| canon.starts_with(r)));
    if ok { Ok(canon) } else { Err(bad(format!("{path} is outside the allowed directories"))) }
}

/// A path that must be a direct child of `dir` (`run.bep_poll.path` under `runs_dir`); need not exist yet.
pub fn direct_child(path: &str, dir: &Path) -> Result<PathBuf, Invalid> {
    let p = Path::new(path);
    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if path.contains('\0') || name.is_empty() || name.starts_with('.') || p.parent() != Some(dir) {
        return Err(bad(format!("{path} is not directly under {}", dir.display())));
    }
    Ok(p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_rel_paths() {
        assert_eq!(ws_rel("a/b/../c").unwrap_err().0, "'..' not allowed in \"a/b/../c\"");
        assert_eq!(ws_rel("a//b/./c/").unwrap(), "a/b/c");
        assert_eq!(ws_rel("").unwrap(), "");
        assert_eq!(ws_rel(".").unwrap(), "");
        assert!(ws_rel("/etc/passwd").is_err());
        assert!(ws_rel("a\\b").is_err());
        assert!(ws_rel("a\0b").is_err());
        assert!(ws_rel(&"a".repeat(MAX_PATH + 1)).is_err());
        assert!(ws_rel("..").is_err());
    }

    #[test]
    fn labels_and_patterns() {
        assert!(label("//a/b:c").is_ok());
        assert!(label("a\0").is_err());
        assert!(pattern("//a/...").is_ok());
        let ex = pattern("-//a/b/...").unwrap();
        assert!(ex.exclude);
        assert!(pattern("--config=x").is_err());
        assert!(pattern("//a\n//b").is_err());
        assert!(pattern(&format!("//{}", "a".repeat(MAX_PATTERN))).is_err());
        assert_eq!(patterns(&["//a", "-//b"]).unwrap().len(), 2);
        let many = vec!["//a"; MAX_PATTERNS + 1];
        assert!(patterns(&many).is_err());
    }

    #[test]
    fn absolute_paths() {
        let d = std::env::temp_dir().join(format!("gdd-val-{}", std::process::id()));
        std::fs::create_dir_all(d.join("ws/sub")).unwrap();
        std::fs::create_dir_all(d.join("other")).unwrap();
        let ws = std::fs::canonicalize(d.join("ws")).unwrap();
        assert_eq!(root_in_workspace(ws.to_str().unwrap(), &ws).unwrap(), "");
        assert_eq!(root_in_workspace(d.join("ws/sub").to_str().unwrap(), &ws).unwrap(), "sub/");
        assert!(
            root_in_workspace(d.join("other").to_str().unwrap(), &ws).unwrap_err().0.contains("different workspace")
        );
        assert!(root_in_workspace("relative", &ws).is_err());
        assert!(root_in_workspace(d.join("ws/missing").to_str().unwrap(), &ws).is_err());
        std::fs::write(d.join("ws/sub/f"), "x").unwrap();
        assert!(abs_under(d.join("ws/sub/f").to_str().unwrap(), &[&ws]).is_ok());
        assert!(abs_under(d.join("ws/sub/../../other").to_str().unwrap(), &[&ws]).is_err());
        std::os::unix::fs::symlink(d.join("other"), d.join("ws/escape")).unwrap();
        assert!(abs_under(d.join("ws/escape").to_str().unwrap(), &[&ws]).is_err());
        let runs = d.join("runs");
        assert!(direct_child(runs.join("a.json").to_str().unwrap(), &runs).is_ok());
        assert!(direct_child(runs.join("x/a.json").to_str().unwrap(), &runs).is_err());
        assert!(direct_child(runs.join("..").to_str().unwrap(), &runs).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
