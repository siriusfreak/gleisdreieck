//! File helpers of [`crate::StdHostIo`]: project paths, bounded UTF-8 reads, atomic writes, the host's glob subset and
//! the bounded project walk.

use gd_engine::IoError;
use std::collections::BinaryHeap;
use std::path::{Component, Path, PathBuf};

/// Writes `text` to `path` through a temporary file in the same directory (atomic rename).
pub fn write_atomic(path: &Path, text: &str) -> Result<(), IoError> {
    let dir = path.parent().ok_or_else(|| IoError::Invalid(format!("{}: no parent", path.display())))?;
    std::fs::create_dir_all(dir).map_err(|e| IoError::Failed(format!("{}: {e}", dir.display())))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.gd-tmp-{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| IoError::Failed(format!("{}: {e}", tmp.display())))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        IoError::Failed(format!("{}: {e}", path.display()))
    })
}

/// `root/rel` for a project-relative path; `rel` must stay inside the root.
pub(crate) fn project_path(root: &str, rel: &str) -> Result<PathBuf, IoError> {
    let p = Path::new(rel);
    if rel.is_empty()
        || p.is_absolute()
        || p.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(IoError::Invalid(format!("{rel}: path outside the project root")));
    }
    Ok(Path::new(root).join(p))
}

pub(crate) fn io_error(path: &str, e: &std::io::Error) -> IoError {
    match e.kind() {
        std::io::ErrorKind::NotFound => IoError::NotFound(format!("{path}: no such file")),
        std::io::ErrorKind::PermissionDenied => IoError::Denied(format!("{path}: {e}")),
        _ => IoError::Failed(format!("{path}: {e}")),
    }
}

/// Human size of a read limit in the host's words (`16 MiB`).
fn size_text(bytes: u64) -> String {
    if bytes >= 1 << 20 && bytes.is_multiple_of(1 << 20) {
        format!("{} MiB", bytes >> 20)
    } else {
        format!("{bytes} bytes")
    }
}

/// Reads a UTF-8 text file of at most `max` bytes.
pub(crate) fn read_text(path: &Path, shown: &str, max: u64) -> Result<String, IoError> {
    let meta = std::fs::metadata(path).map_err(|e| io_error(shown, &e))?;
    if meta.is_dir() {
        return Err(IoError::Invalid(format!("{shown}: is a directory")));
    }
    if meta.len() > max {
        return Err(IoError::Invalid(format!("{shown}: larger than {}", size_text(max))));
    }
    let bytes = std::fs::read(path).map_err(|e| io_error(shown, &e))?;
    String::from_utf8(bytes).map_err(|_| IoError::Invalid(format!("{shown}: not UTF-8 text")))
}

/// Glob over `/`-separated relative paths: `**` = any number of segments, `*` / `?` within a segment,
/// `{a,b}` alternatives (the subset of the host's `globset` syntax that plugins use).
pub fn glob_match(glob: &str, path: &str) -> bool {
    if let Some(open) = glob.find('{')
        && let Some(close) = glob.get(open..).and_then(|t| t.find('}')).map(|c| c + open)
    {
        let (head, inner, tail) = (
            glob.get(..open).unwrap_or(""),
            glob.get(open + 1..close).unwrap_or(""),
            glob.get(close + 1..).unwrap_or(""),
        );
        return inner.split(',').any(|alt| glob_match(&format!("{head}{alt}{tail}"), path));
    }
    let g: Vec<&str> = glob.split('/').collect();
    let p: Vec<&str> = path.split('/').collect();
    match_segments(&g, &p)
}

fn match_segments(g: &[&str], p: &[&str]) -> bool {
    match g.split_first() {
        None => p.is_empty(),
        Some((&"**", rest)) => (0..=p.len()).any(|i| p.get(i..).is_some_and(|tail| match_segments(rest, tail))),
        Some((first, rest)) => match p.split_first() {
            Some((seg, ptail)) => match_segment(first.as_bytes(), seg.as_bytes()) && match_segments(rest, ptail),
            None => false,
        },
    }
}

fn match_segment(g: &[u8], s: &[u8]) -> bool {
    match g.split_first() {
        None => s.is_empty(),
        Some((b'*', rest)) => (0..=s.len()).any(|i| s.get(i..).is_some_and(|tail| match_segment(rest, tail))),
        Some((b'?', rest)) => s.split_first().is_some_and(|(_, t)| match_segment(rest, t)),
        Some((c, rest)) => s.split_first().is_some_and(|(d, t)| c == d && match_segment(rest, t)),
    }
}

/// Files below `root` (symlinks not followed, `.git` skipped), relative with `/`, sorted, matching `glob`, visiting at
/// most `max_walk` entries; the result never exceeds `limit` either way. Only the `limit` smallest matches are held
/// while walking (a max-heap), so memory is bounded by `limit`, not by the number of matches in the tree (a native
/// walk of a multi-million-file checkout).
pub(crate) fn walk_matches(root: &Path, glob: &str, limit: usize, max_walk: usize) -> Vec<String> {
    let mut best: BinaryHeap<String> = BinaryHeap::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    'walk: while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries.into_iter().rev() {
            visited = visited.saturating_add(1);
            if visited > max_walk {
                break 'walk;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if e.file_name() != ".git" {
                    stack.push(e.path());
                }
            } else if ft.is_file()
                && let Ok(rel) = e.path().strip_prefix(root)
            {
                let rel = rel.to_string_lossy().replace('\\', "/");
                if limit > 0 && best.len() >= limit && best.peek().is_some_and(|max| rel >= *max) {
                    continue;
                }
                if glob_match(glob, &rel) {
                    best.push(rel);
                    if best.len() > limit {
                        best.pop();
                    }
                }
            }
        }
    }
    best.into_sorted_vec()
}
