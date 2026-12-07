//! S1 of the daemon's sync (docs/DESIGN.md §4.2.2, DESIGN-v3-daemon §5.4.3): the project view and the project-root ↔
//! workspace mapping. A native port of gd-engine's crate-private `sync/view.rs` (D28: gd-engine's sync job is not used
//! in daemon mode) reading with `std::fs` under the project root.

use gd_bep::diagnostics::BuildDiag;
use gd_core::paths;
use gd_core::{LineIndex, Severity, TextRange};
use gd_label::patterns::TargetPattern;
use gd_projectview::{LoadedView, Located, ProjectView};
use std::collections::BTreeMap;
use std::path::Path;

/// The project view of a sync and the text of every file it was read from.
#[derive(Debug, Clone, Default)]
pub struct ViewData {
    /// The loaded (import-expanded) view and its problems.
    pub loaded: LoadedView,
    /// Project-relative path of the main file.
    pub main: String,
    /// Project-relative file → text of every file read (main first in `loaded.files`).
    pub texts: BTreeMap<String, String>,
    /// The view was created from the default template (no view existed).
    pub created_default: bool,
}

impl ViewData {
    /// The typed view.
    pub fn view(&self) -> &ProjectView {
        &self.loaded.view
    }

    /// fnv1a64 over every file's path and text (cache keys).
    pub fn fingerprint(&self) -> u64 {
        let mut s = String::new();
        for (f, t) in &self.texts {
            s.push_str(f);
            s.push('\u{0}');
            s.push_str(t);
            s.push('\u{1}');
        }
        gd_core::fnv1a64(s.as_bytes())
    }
}

/// Project-view candidates (HG order).
const CANDIDATES: [&str; 4] =
    [".bazelproject", "projectview.bazelproject", gd_projectview::DEFAULT_PATH, "tools/intellij/.managed.bazelproject"];

/// A project-relative file under `root`, or `None` for paths that leave it.
fn under(root: &Path, rel: &str) -> Option<std::path::PathBuf> {
    let n = paths::normalize(rel);
    if n.is_empty() || n.starts_with("..") || n.starts_with('/') || n.contains('\0') {
        return None;
    }
    Some(root.join(n))
}

/// Reads a project file (strict UTF-8).
pub fn read_project(root: &Path, rel: &str) -> Option<String> {
    std::fs::read_to_string(under(root, rel)?).ok()
}

/// Whether a project file or directory exists.
pub fn project_exists(root: &Path, rel: &str) -> bool {
    under(root, rel).is_some_and(|p| p.exists())
}

/// S1: locates the project view (setting `projectViewFile`, else the root's `pv_override`, else HG's candidates),
/// creates `.bazelbsp/.bazelproject` from the template when none exists and `may_write` (never overwriting), and
/// loads it with imports. Returns the data and log lines.
pub fn load(root: &Path, setting: &str, pv_override: Option<&str>, may_write: bool) -> (ViewData, Vec<String>) {
    let mut log = Vec::new();
    let setting = setting.trim();
    let override_path = if setting.is_empty() {
        pv_override.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    } else {
        Some(setting.to_string())
    };
    let mut exists: BTreeMap<String, bool> = BTreeMap::new();
    for c in override_path.iter().map(String::as_str).chain(CANDIDATES) {
        let n = paths::normalize(c);
        let e = project_exists(root, &n);
        exists.insert(n, e);
    }
    let exists_fn = |p: &str| exists.get(&paths::normalize(p)).copied().unwrap_or(false);
    let located = {
        let mut read = |p: &str| read_project(root, &paths::normalize(p));
        gd_projectview::locate(override_path.as_deref(), &exists_fn, &mut read)
    };
    let mut overlay: BTreeMap<String, String> = BTreeMap::new();
    let mut created_default = false;
    let main = match located {
        Located::Existing(p) => paths::normalize(&p),
        Located::CreateDefault { path, contents } => {
            let path = paths::normalize(&path);
            created_default = true;
            if may_write {
                match under(root, &path).map(|p| write_new(&p, &contents)) {
                    Some(Ok(())) => log.push(format!("created the project view {path}")),
                    Some(Err(e)) => log.push(format!("cannot create the project view {path}: {e}")),
                    None => log.push(format!("cannot create the project view {path}: invalid path")),
                }
            } else {
                log.push(format!("no project view; using the default ({path} is not written without project.write)"));
            }
            overlay.insert(path.clone(), contents);
            path
        }
    };
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    let loaded = {
        let mut read = |p: &str| {
            let n = paths::normalize(p);
            let text = match overlay.get(&n) {
                Some(t) => Some(t.clone()),
                None => read_project(root, &n),
            };
            if let Some(t) = &text {
                texts.insert(n, t.clone());
            }
            text
        };
        gd_projectview::load(&main, &mut read)
    };
    (ViewData { loaded, main, texts, created_default }, log)
}

/// Creates a file (and its directory) without overwriting an existing one.
fn write_new(path: &Path, text: &str) -> std::io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::lifecycle::write_atomic(path, text.as_bytes())
}

/// `has_build_file` answers of `derived_patterns` for the excluded `directories:` (a BUILD file at or below the
/// directory, HG `hasBuildFileBeneath`).
pub fn build_file_answers(root: &Path, view: &ProjectView) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    for d in view.directories.iter().filter(|d| d.excluded) {
        let dir = paths::normalize(d.value.trim().trim_start_matches('/'));
        if out.contains_key(&dir) {
            continue;
        }
        let base = if dir == "." || dir.is_empty() { root.to_path_buf() } else { root.join(&dir) };
        out.insert(dir, has_build_beneath(&base, 200_000));
    }
    out
}

/// A BUILD file at or below `dir` (bounded walk; does not follow symlinked directories, skips `bazel-*` and `.git`).
fn has_build_beneath(dir: &Path, max_entries: usize) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    let mut seen = 0usize;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > max_entries {
                return true;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if name != ".git" && !name.starts_with("bazel-") {
                    stack.push(e.path());
                }
            } else if gd_label::BUILD_FILES.contains(&name.as_str()) {
                return true;
            }
        }
    }
    false
}

/// Sync patterns of the view (`gd_projectview::derived_patterns`, the only implementation).
pub fn patterns(
    view: &ProjectView,
    prefix: &str,
    answers: &BTreeMap<String, bool>,
) -> Result<Vec<TargetPattern>, String> {
    let has = |d: &str| answers.get(&paths::normalize(d.trim_start_matches('/'))).copied();
    gd_projectview::derived_patterns(view, prefix, &has)
}

/// Where a sync pattern comes from: `(section, value as written, pattern text)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// Section.
    pub section: &'static str,
    /// Value as written.
    pub value: String,
    /// Pattern text.
    pub pattern: String,
}

/// The entries of `targets:` and `directories:` with the pattern each one stands for.
pub fn origins(view: &ProjectView, prefix: &str) -> Vec<Origin> {
    let mut out = Vec::new();
    for t in &view.targets {
        let value = if t.excluded { format!("-{}", t.value) } else { t.value.clone() };
        out.push(Origin { section: "targets", value, pattern: t.value.trim().to_string() });
    }
    for d in &view.directories {
        let value = if d.excluded { format!("-{}", d.value) } else { d.value.clone() };
        let pattern = gd_label::patterns::directory_pattern(prefix, &d.value);
        out.push(Origin { section: "directories", value, pattern });
    }
    out
}

/// `(1-based line, 1-based column in characters)` of a byte offset.
pub fn line_col(text: &str, offset: u32) -> (u32, u32) {
    let idx = LineIndex::new(text);
    let line = idx.line_of(offset);
    let start = idx.line_start(line).unwrap_or(0);
    let col = text.get(start as usize..offset as usize).map_or(0, |s| s.chars().count());
    (line + 1, u32::try_from(col).unwrap_or(u32::MAX).saturating_add(1))
}

/// The view entries a Bazel error about `subject` (a pattern such as `//a/...`, or a package name `a/b`) refers to.
pub fn origins_for<'a>(origins: &'a [Origin], subject: &str) -> Vec<&'a Origin> {
    let exact: Vec<&Origin> = origins.iter().filter(|o| o.pattern == subject).collect();
    if !exact.is_empty() {
        return exact;
    }
    let pkg = subject.trim_start_matches("//").trim_end_matches("/...");
    origins
        .iter()
        .filter(|o| {
            let p = o.pattern.trim_start_matches("//");
            let p_pkg = p.split_once(':').map_or(p, |(a, _)| a).trim_end_matches("/...").trim_end_matches("...");
            let p_pkg = p_pkg.trim_end_matches('/');
            !pkg.is_empty() && (p_pkg == pkg || pkg.starts_with(&format!("{p_pkg}/")))
        })
        .collect()
}

/// A diagnostic on a view entry (the first file that lists it; the main file's first line when none does).
pub fn entry_diag(root: &str, v: &ViewData, o: &Origin, severity: Severity, message: &str) -> BuildDiag {
    let mut files: Vec<&String> = v.loaded.files.iter().collect();
    if files.is_empty() {
        files.push(&v.main);
    }
    for f in &files {
        let Some(text) = v.texts.get(f.as_str()) else { continue };
        let range = gd_projectview::line_of_entry(text, o.section, &o.value)
            .or_else(|| gd_projectview::line_of_entry(text, o.section, o.value.trim_start_matches('-')));
        if let Some(r) = range {
            let (line, column) = line_col(text, r.start);
            return diag(&paths::join(root, f), line, Some(column), severity, message);
        }
    }
    diag(&paths::join(root, &v.main), 1, None, severity, message)
}

/// The view problems as diagnostics (absolute paths).
pub fn problem_diags(root: &str, v: &ViewData) -> Vec<BuildDiag> {
    v.loaded
        .problems
        .iter()
        .map(|(file, d)| {
            let file = paths::normalize(file);
            let (line, column) = match v.texts.get(&file) {
                Some(text) => line_col(text, d.range.start),
                None => (1, 1),
            };
            diag(&paths::join(root, &file), line, Some(column), d.severity, &d.message)
        })
        .collect()
}

/// A diagnostic for the main view file at its first line.
pub fn file_diag(root: &str, v: &ViewData, severity: Severity, message: &str) -> BuildDiag {
    let range = TextRange::empty(0);
    let (line, column) = v.texts.get(&v.main).map_or((1, 1), |t| line_col(t, range.start));
    diag(&paths::join(root, &v.main), line, Some(column), severity, message)
}

/// A diagnostic.
pub fn diag(path: &str, line: u32, column: Option<u32>, severity: Severity, message: &str) -> BuildDiag {
    BuildDiag { path: path.to_string(), line, column, severity, message: message.to_string(), label: None }
}

/// The project root relative to the workspace (§4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// `""` (root = workspace) or `"sub/"` (root below the workspace): the package prefix.
    Prefix(String),
    /// The workspace lies below the project root: unsupported.
    WorkspaceBelowRoot,
    /// Unrelated directories.
    Elsewhere,
}

/// Where the project root is relative to `bazel info workspace` (macOS `/private/tmp` ≡ `/tmp`, `/private/var` ≡
/// `/var`).
pub fn package_prefix(workspace: &str, root: &str) -> Placement {
    let unalias = |p: &str| {
        let n = paths::normalize(p);
        match n.strip_prefix("/private/") {
            Some(rest) if rest.starts_with("tmp") || rest.starts_with("var") || rest.starts_with("etc") => {
                format!("/{rest}")
            }
            _ => n,
        }
    };
    let (ws, root) = (unalias(workspace), unalias(root));
    if ws.is_empty() || ws == "." {
        return Placement::Elsewhere;
    }
    if ws == root {
        return Placement::Prefix(String::new());
    }
    if let Some(rel) = paths::strip_root(&ws, &root) {
        return Placement::Prefix(format!("{rel}/"));
    }
    if paths::is_within(&root, &ws) { Placement::WorkspaceBelowRoot } else { Placement::Elsewhere }
}

/// Whether `.bazelignore` lists the aspect directory `<prefix>.bazelbsp`.
pub fn bazelignore_lists_aspect(text: &str, prefix: &str) -> bool {
    let target = format!("{prefix}{}", gd_sync::aspect::DIR_NAME);
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).any(|l| {
        let l = l.trim_start_matches("./").trim_end_matches('/');
        l == target
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_of_root_below_workspace() {
        assert_eq!(package_prefix("/w", "/w"), Placement::Prefix(String::new()));
        assert_eq!(package_prefix("/w", "/w/a/b"), Placement::Prefix("a/b/".into()));
        assert_eq!(package_prefix("/private/tmp/w", "/tmp/w/sub"), Placement::Prefix("sub/".into()));
        assert_eq!(package_prefix("/w/inner", "/w"), Placement::WorkspaceBelowRoot);
        assert_eq!(package_prefix("/x", "/w"), Placement::Elsewhere);
    }

    #[test]
    fn loads_default_view_and_answers_build_files() {
        let d = std::env::temp_dir().join(format!("gd24b-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/b/BUILD.bazel"), "").unwrap();
        let (v, log) = load(&d, "", None, false);
        assert!(v.created_default);
        assert!(!d.join(".bazelbsp/.bazelproject").exists(), "{log:?}");
        let (v2, _) = load(&d, "", None, true);
        assert!(d.join(".bazelbsp/.bazelproject").exists());
        assert_eq!(v2.view().directories.len(), v.view().directories.len());
        std::fs::write(d.join("my.bazelproject"), "directories:\n  .\n  -a\n").unwrap();
        let (v3, _) = load(&d, "", Some("my.bazelproject"), false);
        assert_eq!(v3.main, "my.bazelproject");
        let answers = build_file_answers(&d, v3.view());
        assert_eq!(answers.get("a"), Some(&true));
        assert!(under(&d, "../x").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
