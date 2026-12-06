//! Target patterns for sync/build commands: project-view entries → `--target_pattern_file` contents and quoted
//! `bazel query` expressions (hirschgarten-sync.md §4.3; HG `BazelCommand.prepareTargetPatternFile`).

use super::{LabelError, parse};

/// `"-//x/..."` → `exclude`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TargetPattern {
    /// Written with a leading `-`.
    pub exclude: bool,
    /// The pattern without the `-` (trimmed).
    pub text: String,
}

/// A leading `-` marks an exclusion; the rest must parse as a label/pattern ([`crate::parse`]).
pub fn parse_pattern(s: &str) -> Result<TargetPattern, LabelError> {
    let t = s.trim();
    let (exclude, text) = match t.strip_prefix('-') {
        Some(rest) => (true, rest.trim()),
        None => (false, t),
    };
    parse(text)?;
    Ok(TargetPattern { exclude, text: text.to_string() })
}

/// One per line (each line ends with `\n`), `-` prefix for excludes. Like HG, all includes are written first and
/// all excludes after them (Bazel evaluates the file left to right, so an exclusion listed first would be undone).
pub fn to_pattern_file(p: &[TargetPattern]) -> String {
    let mut out = String::new();
    for t in p.iter().filter(|t| !t.exclude) {
        out.push_str(&t.text);
        out.push('\n');
    }
    for t in p.iter().filter(|t| t.exclude) {
        out.push('-');
        out.push_str(&t.text);
        out.push('\n');
    }
    out
}

fn quote(s: &str) -> String {
    let mut q = String::with_capacity(s.len() + 2);
    q.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            q.push('\\');
        }
        q.push(c);
    }
    q.push('"');
    q
}

/// `"<i1>" + "<i2>" - "<x1>"`: every pattern double-quoted (`"` and `\` escaped), all includes first, then all
/// excludes (Bazel ≥ 8 canonical names such as `@@rules_java+//...` contain the union operator `+`).
/// Err if there is no include.
pub fn query_expression(p: &[TargetPattern]) -> Result<String, LabelError> {
    let includes: Vec<String> = p.iter().filter(|t| !t.exclude).map(|t| quote(&t.text)).collect();
    if includes.is_empty() {
        return Err(LabelError::Invalid("no target pattern to include".to_string()));
    }
    let mut expr = includes.join(" + ");
    for t in p.iter().filter(|t| t.exclude) {
        expr.push_str(" - ");
        expr.push_str(&quote(&t.text));
    }
    Ok(expr)
}

/// Project-view path → pattern for a project root below the workspace root: `prefix` = "" or "sub/";
/// "." → `//<prefix>...`, "d" → `//<prefix>d/...`. Explicit labels are not prefixed.
/// `./d/`, `d/` and `d/.` are normalised to `d`; a prefix without the trailing `/` gets one.
pub fn directory_pattern(prefix: &str, project_rel_dir: &str) -> String {
    let prefix = prefix.trim_matches('/');
    let dir = gd_core::paths::normalize(project_rel_dir.trim_start_matches('/'));
    let mut out = String::from("//");
    if !prefix.is_empty() {
        out.push_str(prefix);
        out.push('/');
    }
    if dir != "." {
        out.push_str(&dir);
        out.push('/');
    }
    out.push_str("...");
    out
}
