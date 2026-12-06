//! S1 (project view) and the project-root ↔ workspace mapping (§4.1 "possibly inside a workspace").

use crate::engine::job::JobCx;
use crate::persist::keys;
use gd_bep::diagnostics::BuildDiag;
use gd_core::paths;
use gd_core::{LineIndex, Severity, TextRange};
use gd_label::patterns::TargetPattern;
use gd_projectview::{LoadedView, Located, ProjectView};
use std::collections::BTreeMap;

/// The project view of a sync and the text of every file it was read from.
#[derive(Debug, Clone, Default)]
pub(crate) struct ViewData {
    /// The loaded (import-expanded) view and its problems.
    pub loaded: LoadedView,
    /// Project-relative path of the main file.
    pub main: String,
    /// Project-relative file → text of every file read (main first in `loaded.files`).
    pub texts: BTreeMap<String, String>,
}

impl ViewData {
    /// The typed view.
    pub fn view(&self) -> &ProjectView {
        &self.loaded.view
    }
}

/// Project-view candidates whose existence `locate` may ask about.
const CANDIDATES: [&str; 4] =
    [".bazelproject", "projectview.bazelproject", gd_projectview::DEFAULT_PATH, "tools/intellij/.managed.bazelproject"];

/// S1: locates the project view (setting `projectViewFile`, else storage `v1/p/<h>/pv`, else HG's candidates), creates
/// `.bazelbsp/.bazelproject` from the template when none exists and `project.write` is granted (never overwriting),
/// and loads it with imports. Returns the data and log lines.
pub(crate) fn load(cx: &mut JobCx<'_>) -> (ViewData, Vec<String>) {
    let root = cx.root;
    let mut log = Vec::new();
    let setting = cx.settings.project_view_file.trim().to_string();
    let override_path = if setting.is_empty() {
        cx.io.storage_get(&keys::pv(cx.h)).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    } else {
        Some(setting)
    };
    let mut exists: BTreeMap<String, bool> = BTreeMap::new();
    for c in override_path.iter().map(String::as_str).chain(CANDIDATES) {
        let n = paths::normalize(c);
        let e = matches!(cx.io.project_exists(root, &n), Ok(true));
        exists.insert(n, e);
    }
    let exists_fn = |p: &str| exists.get(&paths::normalize(p)).copied().unwrap_or(false);
    let io = &mut *cx.io;
    let located = {
        let mut read = |p: &str| io.read_project_file(root, &paths::normalize(p)).ok();
        gd_projectview::locate(override_path.as_deref(), &exists_fn, &mut read)
    };
    let mut overlay: BTreeMap<String, String> = BTreeMap::new();
    let main = match located {
        Located::Existing(p) => paths::normalize(&p),
        Located::CreateDefault { path, contents } => {
            let path = paths::normalize(&path);
            if io.has_capability("project.write") {
                match io.write_project_file(root, &path, &contents) {
                    Ok(()) => log.push(format!("created the project view {path}")),
                    Err(e) => log.push(format!("cannot create the project view {path}: {e}")),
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
                None => io.read_project_file(root, &n).ok(),
            };
            if let Some(t) = &text {
                texts.insert(n, t.clone());
            }
            text
        };
        gd_projectview::load(&main, &mut read)
    };
    (ViewData { loaded, main, texts }, log)
}

/// `has_build_file` answers of `derived_patterns` for the excluded `directories:` (a BUILD file at or below the
/// directory, HG `hasBuildFileBeneath`); errors → unknown (`None`, the pattern is kept).
pub(crate) fn build_file_answers(cx: &mut JobCx<'_>, view: &ProjectView) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    for d in view.directories.iter().filter(|d| d.excluded) {
        let dir = paths::normalize(d.value.trim().trim_start_matches('/'));
        if out.contains_key(&dir) {
            continue;
        }
        if let Some(found) = has_build_beneath(cx, &dir) {
            out.insert(dir, found);
        }
    }
    out
}

fn has_build_beneath(cx: &mut JobCx<'_>, dir: &str) -> Option<bool> {
    let base = if dir == "." { String::new() } else { format!("{dir}/") };
    for name in gd_label::BUILD_FILES {
        if matches!(cx.io.project_exists(cx.root, &format!("{base}{name}")), Ok(true)) {
            return Some(true);
        }
    }
    let mut unknown = false;
    for name in gd_label::BUILD_FILES {
        match cx.io.find_project_files(cx.root, &format!("{base}**/{name}"), 1) {
            Ok(v) if !v.is_empty() => return Some(true),
            Ok(_) => {}
            Err(_) => unknown = true,
        }
    }
    if unknown { None } else { Some(false) }
}

/// Sync patterns of the view (`gd_projectview::derived_patterns`, the only implementation).
pub(crate) fn patterns(
    view: &ProjectView,
    prefix: &str,
    answers: &BTreeMap<String, bool>,
) -> Result<Vec<TargetPattern>, String> {
    let has = |d: &str| answers.get(&paths::normalize(d.trim_start_matches('/'))).copied();
    gd_projectview::derived_patterns(view, prefix, &has)
}

/// Where a sync pattern comes from: `(section, value as written, pattern text)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Origin {
    pub section: &'static str,
    pub value: String,
    pub pattern: String,
}

/// The entries of `targets:` and `directories:` with the pattern each one stands for.
pub(crate) fn origins(view: &ProjectView, prefix: &str) -> Vec<Origin> {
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

/// The view entries a Bazel error about `subject` (a pattern such as `//a/...`, or a package name `a/b`) refers to.
pub(crate) fn origins_for<'a>(origins: &'a [Origin], subject: &str) -> Vec<&'a Origin> {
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

/// `(1-based line, 1-based column in characters)` of a byte offset.
pub(crate) fn line_col(text: &str, offset: u32) -> (u32, u32) {
    let idx = LineIndex::new(text);
    let line = idx.line_of(offset);
    let start = idx.line_start(line).unwrap_or(0);
    let col = text.get(start as usize..offset as usize).map_or(0, |s| s.chars().count());
    (line + 1, u32::try_from(col).unwrap_or(u32::MAX).saturating_add(1))
}

/// A diagnostic on a view entry (the first file that lists it; the main file's first line when none does).
pub(crate) fn entry_diag(cx_root: &str, v: &ViewData, o: &Origin, severity: Severity, message: &str) -> BuildDiag {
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
            return diag(&paths::join(cx_root, f), line, Some(column), severity, message);
        }
    }
    diag(&paths::join(cx_root, &v.main), 1, None, severity, message)
}

/// The view problems as diagnostics (absolute paths).
pub(crate) fn problem_diags(root: &str, v: &ViewData) -> Vec<BuildDiag> {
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

/// A diagnostic for the main view file at its first line (problems without an entry).
pub(crate) fn file_diag(root: &str, v: &ViewData, severity: Severity, message: &str) -> BuildDiag {
    let range = TextRange::empty(0);
    let (line, column) = v.texts.get(&v.main).map_or((1, 1), |t| line_col(t, range.start));
    diag(&paths::join(root, &v.main), line, Some(column), severity, message)
}

pub(crate) fn diag(path: &str, line: u32, column: Option<u32>, severity: Severity, message: &str) -> BuildDiag {
    BuildDiag { path: path.to_string(), line, column, severity, message: message.to_string(), label: None }
}

/// The project root relative to the workspace (§4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Placement {
    /// `""` (root = workspace) or `"sub/"` (root below the workspace): the package prefix.
    Prefix(String),
    /// The workspace lies below the project root: unsupported.
    WorkspaceBelowRoot,
    /// Unrelated directories.
    Elsewhere,
}

/// Where the project root is relative to `bazel info workspace` (macOS `/private/tmp` ≡ `/tmp`, `/private/var` ≡
/// `/var`).
pub(crate) fn package_prefix(workspace: &str, root: &str) -> Placement {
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

/// Whether `.bazelignore` lists the aspect directory `<prefix>.bazelbsp` (§4.2.2 S2).
pub(crate) fn bazelignore_lists_aspect(text: &str, prefix: &str) -> bool {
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
        assert_eq!(package_prefix("/w/", "/w"), Placement::Prefix(String::new()));
        assert_eq!(package_prefix("/w", "/w/a/b"), Placement::Prefix("a/b/".into()));
        assert_eq!(package_prefix("/private/tmp/w", "/tmp/w/sub"), Placement::Prefix("sub/".into()));
        assert_eq!(package_prefix("/w/inner", "/w"), Placement::WorkspaceBelowRoot);
        assert_eq!(package_prefix("/x", "/w"), Placement::Elsewhere);
        assert_eq!(package_prefix("", "/w"), Placement::Elsewhere);
    }

    #[test]
    fn bazelignore_detection() {
        assert!(bazelignore_lists_aspect("# c\nbazel-out\n.bazelbsp/\n", ""));
        assert!(bazelignore_lists_aspect("./.bazelbsp", ""));
        assert!(!bazelignore_lists_aspect("# .bazelbsp\nfoo/.bazelbsp\n", ""));
        assert!(bazelignore_lists_aspect("sub/.bazelbsp\n", "sub/"));
        assert!(!bazelignore_lists_aspect(".bazelbsp2\n", ""));
    }

    #[test]
    fn origins_and_matching() {
        let v = ProjectView {
            targets: vec![
                gd_projectview::Excludable { value: "//a/...".into(), excluded: false },
                gd_projectview::Excludable { value: "//b:x".into(), excluded: true },
            ],
            directories: vec![gd_projectview::Excludable { value: "c/d".into(), excluded: false }],
            ..ProjectView::default()
        };
        let o = origins(&v, "sub/");
        assert_eq!(o[1].value, "-//b:x");
        assert_eq!(o[2].pattern, "//sub/c/d/...");
        assert_eq!(origins_for(&o, "//a/...").len(), 1);
        assert_eq!(origins_for(&o, "sub/c/d")[0].section, "directories");
        assert_eq!(origins_for(&o, "a/z")[0].value, "//a/...");
        assert!(origins_for(&o, "zzz").is_empty());
    }

    #[test]
    fn line_and_column() {
        assert_eq!(line_col("ab\ncd", 4), (2, 2));
        assert_eq!(line_col("äb\ncd", 2), (1, 2));
        assert_eq!(line_col("", 0), (1, 1));
    }
}
