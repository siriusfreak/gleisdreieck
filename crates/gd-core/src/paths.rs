//! '/'-separated path helpers (no file-system access). Absolute paths start with '/'.

/// Resolves `.` and `..`, collapses repeated separators and drops a trailing '/'. A leading '/' is kept and `..` never
/// climbs above it; a relative path keeps leading `..` segments and becomes `"."` when nothing is left.
pub fn normalize(p: &str) -> String {
    let abs = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => match out.last() {
                Some(&"..") => out.push(".."),
                Some(_) => {
                    out.pop();
                }
                None => {
                    if !abs {
                        out.push("..");
                    }
                }
            },
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    if abs {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// `rel` resolved against `base` (an absolute `rel` wins), normalised.
pub fn join(base: &str, rel: &str) -> String {
    if rel.starts_with('/') || base.is_empty() { normalize(rel) } else { normalize(&format!("{base}/{rel}")) }
}

fn trim_trailing(p: &str) -> &str {
    let t = p.trim_end_matches('/');
    if t.is_empty() && p.starts_with('/') { "/" } else { t }
}

/// The parent directory: `"/a/b"` → `"/a"`, `"/a"` → `"/"`, `"a/b"` → `"a"`; `None` for `"/"`, `"a"`, `""`.
pub fn parent(p: &str) -> Option<&str> {
    let t = trim_trailing(p);
    if t == "/" || t.is_empty() {
        return None;
    }
    match t.rfind('/') {
        Some(0) => t.get(..1),
        Some(i) => t.get(..i),
        None => None,
    }
}

/// The last segment: `"/a/b.txt"` → `"b.txt"`, `"/a/"` → `"a"`, `"/"` → `""`.
pub fn file_name(p: &str) -> &str {
    let t = p.trim_end_matches('/');
    match t.rfind('/') {
        Some(i) => t.get(i + 1..).unwrap_or(""),
        None => t,
    }
}

/// The part of `p` below `root` (`""` when equal), `None` when `p` is not under `root`. Both should be normalised.
pub fn strip_root<'a>(root: &str, p: &'a str) -> Option<&'a str> {
    let r = root.trim_end_matches('/');
    if r.is_empty() {
        if root.starts_with('/') {
            return p.strip_prefix('/');
        }
        return Some(p);
    }
    let rest = p.strip_prefix(r)?;
    if rest.is_empty() {
        return Some(rest);
    }
    rest.strip_prefix('/')
}

/// Whether `p` is `root` or below it.
pub fn is_within(root: &str, p: &str) -> bool {
    strip_root(root, p).is_some()
}
