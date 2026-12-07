//! The model and the language-server files in daemon mode (docs/DESIGN-v3-daemon.md §5.10, §8.6; DESIGN.md §4.2.6):
//! S8b package reads, `gd_sync::model::build_with`, and the model files written with `std::fs` (atomic, only when the
//! content changed) under the v2.1 ownership rule. A port of gd-engine's crate-private `model_write.rs` (D28).
//!
//! **Ownership ledger across modes** (E-15): [`crate::sync::RootMeta::written`] holds, per root-relative path, the
//! fnv1a64 of the text last written by the daemon; `RootOpen.written` (the plugin's v2.1 `meta.written`) is merged
//! into it on every `root.open` ([`merge_ledger`]): a fallback-written file whose content still matches the plugin's
//! hash is ours. Every daemon write is reported as `ModelWritten{path, hash}` so the plugin records it in turn. A file
//! whose on-disk hash matches neither is the user's and is never touched by an automatic write.

use gd_model_writers::{EclipseOpts, Ownership};
use gd_sync::graph::TargetGraph;
use gd_sync::model::{ModelInputs, ModelOptions, ProjectModel};
use gd_sync::paths::PathResolver;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Eclipse project description (jdtls).
pub const DOT_PROJECT: &str = ".project";
/// Eclipse classpath (jdtls).
pub const DOT_CLASSPATH: &str = ".classpath";
/// JDT project preferences.
pub const JDT_PREFS: &str = gd_model_writers::JDT_CORE_PREFS;
/// pyright / basedpyright configuration.
pub const PYRIGHT: &str = "pyrightconfig.json";
/// The project settings file patched by `model.apply_ide_settings`.
pub const SETTINGS_TOML: &str = ".openidea/settings.toml";
/// The project's `.gitignore`.
pub const GITIGNORE: &str = ".gitignore";
/// Lines scanned for a `package` declaration.
const PACKAGE_SCAN_LINES: usize = 200;
/// Library jars checked after an analysis-only sync (U-12).
pub const LIBRARY_JAR_CHECKS: usize = 32;
/// Marker of the resource filter jdtls adds to every `.project` it imports.
const JDTLS_FILTER_MARK: &str = "__CREATED_BY_JAVA_LANGUAGE_SERVER__";
/// Longest settings file the preview diffs line by line.
const MAX_DIFF_LINES: usize = 2_000;
/// `.gitignore` entries an earlier `gitignore-add` wrote that must not be ignored.
const LIVE_MODEL_ENTRIES: [&str; 3] = ["/.project", "/.classpath", "/pyrightconfig.json"];

/// The `package` declaration of a Java/Kotlin source (`package a.b;` / `package a.b`).
pub fn package_decl(text: &str) -> Option<String> {
    let mut in_block = false;
    for raw in text.lines().take(PACKAGE_SCAN_LINES) {
        let mut line = raw.trim();
        if in_block {
            match line.find("*/") {
                Some(i) => {
                    in_block = false;
                    line = line.get(i + 2..).unwrap_or_default().trim();
                }
                None => continue,
            }
        }
        while let Some(rest) = line.strip_prefix("/*") {
            match rest.find("*/") {
                Some(i) => line = rest.get(i + 2..).unwrap_or_default().trim(),
                None => {
                    in_block = true;
                    line = "";
                }
            }
        }
        if line.is_empty() || line.starts_with("//") || line.starts_with("@file:") || line.starts_with('#') {
            continue;
        }
        let rest = line.strip_prefix("package")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let name: String = rest
            .trim()
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '_' || *c == '`' || *c == '$')
            .filter(|c| *c != '`')
            .collect();
        return (!name.is_empty()).then_some(name);
    }
    None
}

/// S8b + S10 model: package reads (workspace-relative files under `workspace`), then `build_with`.
pub fn build(
    graph: &TargetGraph,
    imported: &BTreeSet<String>,
    resolver: &PathResolver,
    view: &gd_projectview::ProjectView,
    prefix: &str,
    built: bool,
    workspace: &Path,
) -> ProjectModel {
    let inputs = ModelInputs { graph, imported, resolver, view };
    let reads = gd_sync::model::package_reads_needed(&inputs);
    let mut packages = BTreeMap::new();
    for ws_rel in reads {
        if let Ok(text) = std::fs::read_to_string(workspace.join(&ws_rel))
            && let Some(pkg) = package_decl(&text)
        {
            packages.insert(ws_rel, pkg);
        }
    }
    let opts = ModelOptions { package_prefix: prefix.to_string(), built };
    gd_sync::model::build_with(&inputs, &packages, &opts)
}

/// The persisted model of the last sync (`<state>/sync/<h>/model.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    /// Model.
    pub model: ProjectModel,
    /// Package prefix.
    pub prefix: String,
    /// Built by "Build and Sync".
    pub built: bool,
    /// Workspace root (`bazel info workspace`).
    pub workspace: String,
}

/// Saves the model.
pub fn save(dir: &Path, s: &Saved) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_vec(s).map_err(|e| e.to_string())?;
    crate::lifecycle::write_atomic(&dir.join("model.json"), &json).map_err(|e| e.to_string())
}

/// The saved model (`None` before the first sync).
pub fn load(dir: &Path) -> Option<Saved> {
    serde_json::from_slice(&std::fs::read(dir.join("model.json")).ok()?).ok()
}

/// Which files a write covers and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Want {
    /// `.project`/`.classpath`/JDT prefs.
    pub eclipse: bool,
    /// `pyrightconfig.json`.
    pub pyright: bool,
    /// The user asked: user-owned files are merged/replaced (generated Eclipse files carrying our mark, pyright
    /// merged).
    pub explicit: bool,
}

/// What happened to the generated files.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Written (root-relative).
    pub written: Vec<String>,
    /// Already up to date.
    pub unchanged: Vec<String>,
    /// User-owned, left alone.
    pub user_owned: Vec<String>,
    /// Problems.
    pub errors: Vec<String>,
    /// `(path, fnv1a64)` of every file now ours (written or unchanged) — the `ModelWritten` event.
    pub owned: Vec<(String, u64)>,
}

impl Report {
    /// Log lines.
    pub fn log_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.written.is_empty() {
            out.push(format!("language-server files written: {}", self.written.join(", ")));
        }
        if !self.user_owned.is_empty() {
            out.push(format!(
                "language-server files left unchanged (edited outside the plugin): {}",
                self.user_owned.join(", ")
            ));
        }
        out.extend(self.errors.iter().cloned());
        out
    }

    /// The wire report.
    pub fn wire(&self) -> gd_proto::WriteReport {
        gd_proto::WriteReport {
            written: self.written.clone(),
            skipped_user_owned: self.user_owned.clone(),
            unchanged: self.unchanged.clone(),
        }
    }
}

fn split_jdtls_filters(text: &str) -> (String, Vec<String>) {
    fn cut(rest: &str, start: usize, end: usize) -> (usize, usize) {
        let line_start = rest.get(..start).and_then(|b| b.rfind('\n')).map_or(0, |i| i + 1);
        let indent_only = rest.get(line_start..start).is_some_and(|i| i.trim().is_empty());
        let s0 = if indent_only { line_start } else { start };
        let tail = rest.get(end..).unwrap_or_default();
        let e0 = end + if tail.starts_with("\r\n") { 2 } else { usize::from(tail.starts_with('\n')) };
        (s0, e0)
    }
    const OPEN: &str = "<filter>";
    const CLOSE: &str = "</filter>";
    let mut out = String::with_capacity(text.len());
    let mut removed = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let Some(end) = rest.get(start..).and_then(|r| r.find(CLOSE)).map(|e| start + e + CLOSE.len()) else { break };
        let block = rest.get(start..end).unwrap_or_default();
        let (keep_to, resume) = if block.contains(JDTLS_FILTER_MARK) {
            let (s0, e0) = cut(rest, start, end);
            removed.push(rest.get(s0..e0).unwrap_or_default().to_string());
            (s0, e0)
        } else {
            (end, end)
        };
        out.push_str(rest.get(..keep_to).unwrap_or_default());
        rest = rest.get(resume..).unwrap_or_default();
    }
    out.push_str(rest);
    if removed.is_empty() {
        return (out, removed);
    }
    const FR_OPEN: &str = "<filteredResources>";
    const FR_CLOSE: &str = "</filteredResources>";
    if let Some(start) = out.find(FR_OPEN)
        && let Some(close) = out.get(start..).and_then(|r| r.find(FR_CLOSE)).map(|e| start + e)
        && out.get(start + FR_OPEN.len()..close).is_some_and(|inner| inner.trim().is_empty())
    {
        let (s0, e0) = cut(&out, start, close + FR_CLOSE.len());
        out.replace_range(s0..e0, "");
    }
    (out, removed)
}

fn with_jdtls_filters(text: &str, filters: &[String]) -> String {
    const FR_CLOSE: &str = "</filteredResources>";
    let Some(close) = text.find(FR_CLOSE) else { return text.to_string() };
    let at = text.get(..close).and_then(|b| b.rfind('\n')).map_or(0, |i| i + 1);
    let at = if text.get(at..close).is_some_and(|i| i.trim().is_empty()) { at } else { close };
    let mut out = String::with_capacity(text.len() + filters.iter().map(String::len).sum::<usize>());
    out.push_str(text.get(..at).unwrap_or_default());
    for f in filters {
        out.push_str(f);
        if !f.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str(text.get(at..).unwrap_or_default());
    out
}

/// The Eclipse project name of a root.
pub fn project_name(root: &str) -> String {
    let n = gd_core::paths::file_name(root.trim_end_matches('/'));
    if n.is_empty() { "bazel-project".to_string() } else { n.to_string() }
}

/// The generated files (root-relative) a model needs.
pub fn wanted(model: &ProjectModel, want: Want) -> Vec<&'static str> {
    let mut v = Vec::new();
    if want.eclipse && model.java.is_some() {
        v.push(DOT_PROJECT);
        v.push(DOT_CLASSPATH);
        v.push(JDT_PREFS);
    }
    if want.pyright && model.python.is_some() {
        v.push(PYRIGHT);
    }
    v
}

fn generate(
    m: &ProjectModel,
    rel: &str,
    root: &str,
    current: Option<&str>,
    own: Ownership,
    explicit: bool,
) -> Result<Option<String>, String> {
    let ours_or_absent = matches!(own, Ownership::Absent | Ownership::Ours);
    let marked = current.is_some_and(|c| c.contains(gd_model_writers::GENERATED_MARK));
    match rel {
        DOT_PROJECT | DOT_CLASSPATH | JDT_PREFS => {
            if !(ours_or_absent || (explicit && marked)) {
                return Ok(None);
            }
            let Some(j) = m.java.as_ref() else { return Ok(None) };
            if rel == DOT_PROJECT {
                return Ok(Some(gd_model_writers::eclipse_project(&project_name(root))));
            }
            if rel == JDT_PREFS {
                return Ok(Some(gd_model_writers::eclipse_jdt_core_prefs(j.java_level.as_deref())));
            }
            let opts =
                EclipseOpts { jre_container: None, output_dir: gd_model_writers::DEFAULT_OUTPUT_DIR.to_string() };
            Ok(Some(gd_model_writers::eclipse_classpath(j, &opts)))
        }
        _ => {
            let Some(py) = m.python.as_ref() else { return Ok(None) };
            match (own, current) {
                (Ownership::User, Some(existing)) if explicit => {
                    gd_model_writers::merge_pyright(existing, py).map(Some)
                }
                _ => gd_model_writers::pyright_config(py, current, own),
            }
        }
    }
}

/// `fnv1a64(text)`.
pub fn hash(text: &str) -> u64 {
    gd_core::fnv1a64(text.as_bytes())
}

/// Reads a root-relative file (`Ok(None)` = absent).
fn read_rel(root: &Path, rel: &str) -> Result<Option<String>, String> {
    match std::fs::read_to_string(root.join(rel)) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {rel}: {e}")),
    }
}

/// Writes a root-relative file atomically (creating its directory; permissions of an existing file are kept).
pub fn write_rel(root: &Path, rel: &str, text: &str) -> Result<(), String> {
    let n = gd_core::paths::normalize(rel);
    if n.is_empty() || n.starts_with("..") || n.starts_with('/') || n.starts_with(".git/") {
        return Err(format!("refusing to write {rel}"));
    }
    let abs = root.join(&n);
    if let Some(d) = abs.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let mode = std::fs::metadata(&abs).ok().map(|m| {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode()
    });
    crate::lifecycle::write_atomic(&abs, text.as_bytes()).map_err(|e| format!("cannot write {rel}: {e}"))?;
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&abs, std::fs::Permissions::from_mode(mode));
    }
    Ok(())
}

/// Writes the language-server files of `model` (workspace-relative; rebased onto the root with `prefix`) under the
/// ownership rule, updating `ledger`.
pub fn write_files(
    root: &str,
    ledger: &mut BTreeMap<String, u64>,
    model: &ProjectModel,
    prefix: &str,
    want: Want,
) -> Report {
    let explicit = want.explicit;
    let mut rep = Report::default();
    let m = gd_model_writers::rebase_model(model, prefix);
    let root_p = Path::new(root);
    for rel in wanted(&m, want) {
        let current = match read_rel(root_p, rel) {
            Ok(c) => c,
            Err(e) => {
                rep.errors.push(e);
                continue;
            }
        };
        let (current, jdtls_filters) = match current {
            Some(c) if rel == DOT_PROJECT => {
                let (stripped, filters) = split_jdtls_filters(&c);
                (Some(stripped), filters)
            }
            c => (c, Vec::new()),
        };
        let own = gd_model_writers::ownership(current.as_deref(), ledger.get(rel).copied());
        let text = match generate(&m, rel, root, current.as_deref(), own, explicit) {
            Ok(Some(t)) => t,
            Ok(None) => {
                rep.user_owned.push(rel.to_string());
                continue;
            }
            Err(e) => {
                rep.errors.push(format!("{rel}: {e}"));
                continue;
            }
        };
        let on_disk = if jdtls_filters.is_empty() { None } else { Some(with_jdtls_filters(&text, &jdtls_filters)) };
        if current.as_deref() == Some(text.as_str()) {
            rep.unchanged.push(rel.to_string());
        } else if let Err(e) = write_rel(root_p, rel, on_disk.as_deref().unwrap_or(&text)) {
            rep.errors.push(e);
            continue;
        } else {
            rep.written.push(rel.to_string());
        }
        if own == Ownership::User && rel == PYRIGHT {
            ledger.remove(rel);
        } else {
            let h = hash(&text);
            ledger.insert(rel.to_string(), h);
            rep.owned.push((rel.to_string(), h));
        }
    }
    rep
}

/// Merges the plugin's `meta.written` (`RootOpen.written`) into the ledger (E-15): a path the daemon never wrote is
/// taken over; for a path both recorded, the hash that matches the file on disk wins (the other side wrote last).
pub fn merge_ledger(root: &str, ledger: &mut BTreeMap<String, u64>, from_plugin: &BTreeMap<String, u64>) -> bool {
    let mut changed = false;
    for (path, h) in from_plugin {
        match ledger.get(path) {
            None => {
                ledger.insert(path.clone(), *h);
                changed = true;
            }
            Some(ours) if ours != h => {
                let disk = std::fs::read_to_string(Path::new(root).join(path)).ok();
                let disk = match (path.as_str(), disk) {
                    (DOT_PROJECT, Some(t)) => Some(split_jdtls_filters(&t).0),
                    (_, d) => d,
                };
                if disk.as_deref().is_some_and(|t| hash(t) == *h) {
                    ledger.insert(path.clone(), *h);
                    changed = true;
                }
            }
            Some(_) => {}
        }
    }
    changed
}

/// U-12: `(missing, checked)` of a sample of library jars when some do not exist (an analysis-only sync).
pub fn missing_library_jars(model: &ProjectModel) -> Option<(u32, u32)> {
    let java = model.java.as_ref()?;
    let (mut checked, mut missing) = (0u32, 0u32);
    for lib in java.libraries.iter().take(LIBRARY_JAR_CHECKS) {
        checked += 1;
        if !Path::new(&lib.class_jar).exists() {
            missing += 1;
        }
    }
    (missing > 0).then_some((missing, checked))
}

/// `(existing settings.toml, patched text)` for the recommended settings of the saved model.
pub fn settings_patch(root: &str, saved: Option<&Saved>) -> Result<(Option<String>, String), String> {
    let default = Saved::default();
    let s = saved.unwrap_or(&default);
    let ws = if s.workspace.is_empty() { root } else { s.workspace.as_str() };
    let ws_name = gd_core::paths::file_name(ws.trim_end_matches('/')).to_string();
    let rec = gd_model_writers::recommended_settings(&s.model, &ws_name, &s.prefix);
    let existing = read_rel(Path::new(root), SETTINGS_TOML)?;
    let patched = gd_model_writers::settings_toml_patch(existing.as_deref(), &rec)?;
    Ok((existing, patched))
}

/// A line diff (`+ added`, `- removed`) of two small texts (LCS).
pub fn line_diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a.len() > MAX_DIFF_LINES || b.len() > MAX_DIFF_LINES {
        let added = b.iter().filter(|l| !a.contains(l)).count();
        return format!("({added} lines added or changed)\n");
    }
    let w = b.len() + 1;
    let mut lcs = vec![0u32; (a.len() + 1) * w];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            let v = if a.get(i) == b.get(j) {
                lcs.get((i + 1) * w + j + 1).copied().unwrap_or(0) + 1
            } else {
                let down = lcs.get((i + 1) * w + j).copied().unwrap_or(0);
                let right = lcs.get(i * w + j + 1).copied().unwrap_or(0);
                down.max(right)
            };
            if let Some(slot) = lcs.get_mut(i * w + j) {
                *slot = v;
            }
        }
    }
    let at = |i: usize, j: usize| lcs.get(i * w + j).copied().unwrap_or(0);
    let (mut i, mut j) = (0, 0);
    let mut out = String::new();
    while i < a.len() || j < b.len() {
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x == y => {
                i += 1;
                j += 1;
            }
            (Some(x), Some(_)) if at(i + 1, j) >= at(i, j + 1) => {
                out.push_str(&format!("- {x}\n"));
                i += 1;
            }
            (_, Some(y)) => {
                out.push_str(&format!("+ {y}\n"));
                j += 1;
            }
            (Some(x), None) => {
                out.push_str(&format!("- {x}\n"));
                i += 1;
            }
            (None, None) => break,
        }
    }
    out
}

/// The `.gitignore` entries of what this plugin generated (`/.bazelbsp/`, `/bazel-ide-out/` once `.classpath` is
/// ours).
pub fn gitignore_entries(root: &str, ledger: &BTreeMap<String, u64>) -> Vec<&'static str> {
    let mut entries = Vec::new();
    if Path::new(root).join(gd_sync::aspect::DIR_NAME).exists() {
        entries.push("/.bazelbsp/");
    }
    if ledger.contains_key(DOT_CLASSPATH) {
        entries.push("/bazel-ide-out/");
    }
    entries
}

/// `.gitignore` without the live model entries in our block (`None` = nothing to remove).
pub fn without_live_model_entries(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut drop = vec![false; lines.len()];
    let mut in_block = false;
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t == gd_model_writers::GITIGNORE_HEADER {
            in_block = true;
        } else if t.is_empty() {
            in_block = false;
        } else if in_block
            && LIVE_MODEL_ENTRIES.contains(&t)
            && let Some(d) = drop.get_mut(i)
        {
            *d = true;
        }
    }
    if !drop.contains(&true) {
        return None;
    }
    let mut out: String = lines.iter().zip(&drop).filter(|(_, d)| !**d).map(|(l, _)| format!("{l}\n")).collect();
    if !text.ends_with('\n') {
        out.pop();
    }
    Some(out)
}

/// The new `.gitignore` (`None` = up to date) and the entries added.
pub fn gitignore_update(root: &str, ledger: &BTreeMap<String, u64>) -> Result<Option<(String, Vec<String>)>, String> {
    let entries = gitignore_entries(root, ledger);
    let existing = read_rel(Path::new(root), GITIGNORE)?;
    let cleaned = existing.as_deref().and_then(without_live_model_entries);
    let base = cleaned.as_deref().or(existing.as_deref());
    let Some(text) = gd_model_writers::gitignore_patch(base, &entries).or(cleaned) else { return Ok(None) };
    let old = existing.unwrap_or_default();
    let added: Vec<String> =
        text.lines().filter(|l| entries.contains(l) && !old.lines().any(|o| o == *l)).map(str::to_string).collect();
    Ok(Some((text, added)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_declarations() {
        assert_eq!(package_decl("package a.b;\nclass X {}"), Some("a.b".into()));
        assert_eq!(package_decl("// c\n/* multi\n line */\n\npackage com.x.y\n"), Some("com.x.y".into()));
        assert_eq!(package_decl("import x.y;\npackage no;"), None);
    }

    #[test]
    fn jdtls_filters_roundtrip() {
        let ours = "\t\t<filter>\n\t\t\t<id>0</id>\n\t\t\t<arguments>bazel-(?!ide-out$).*</arguments>\n\t\t</filter>\n";
        let generated = format!(
            "<projectDescription>\n\t<filteredResources>\n{ours}\t</filteredResources>\n</projectDescription>\n"
        );
        let f = "\t\t<filter>\n\t\t\t<id>1</id>\n\t\t\t<arguments>__CREATED_BY_JAVA_LANGUAGE_SERVER__</arguments>\n\t\t</filter>\n";
        let with = with_jdtls_filters(&generated, &[f.to_string()]);
        assert!(with.contains(JDTLS_FILTER_MARK));
        let (stripped, removed) = split_jdtls_filters(&with);
        assert_eq!(removed.len(), 1);
        assert_eq!(stripped, generated, "jdtls' edit does not change ownership");
        assert_eq!(with_jdtls_filters(&stripped, &removed), with);
        // Only jdtls' filter in the block: the emptied block goes as well.
        let only = "<projectDescription>\n\t<filteredResources>\n\t</filteredResources>\n</projectDescription>\n";
        let (s2, r2) = split_jdtls_filters(&with_jdtls_filters(only, &[f.to_string()]));
        assert_eq!(r2.len(), 1);
        assert_eq!(s2, "<projectDescription>\n</projectDescription>\n");
    }

    fn temp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("gd24b-model-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn py_model() -> ProjectModel {
        ProjectModel { python: Some(Default::default()), ..Default::default() }
    }

    /// E-15: a file written by the in-IDE fallback (hash in `RootOpen.written`) is ours after the switch; a file the
    /// user edited is not.
    #[test]
    fn ledger_merge_takes_over_fallback_files_only_when_unchanged() {
        let d = temp("ledger");
        let root = d.to_string_lossy().to_string();
        let mut ledger = BTreeMap::new();
        let text = "{\"fallback\": true}\n";
        std::fs::write(d.join(PYRIGHT), text).unwrap();
        let plugin = BTreeMap::from([(PYRIGHT.to_string(), hash(text))]);
        assert!(merge_ledger(&root, &mut ledger, &plugin));
        let rep =
            write_files(&root, &mut ledger, &py_model(), "", Want { eclipse: true, pyright: true, explicit: false });
        assert_eq!(rep.written, vec![PYRIGHT.to_string()], "{rep:?}");
        let now = std::fs::read_to_string(d.join(PYRIGHT)).unwrap();
        assert_eq!(rep.owned, vec![(PYRIGHT.to_string(), hash(&now))]);
        // A user edit: neither the daemon's nor an older plugin hash matches → left alone.
        std::fs::write(d.join(PYRIGHT), "{\"mine\": 1}\n").unwrap();
        assert!(!merge_ledger(&root, &mut ledger, &plugin));
        let rep =
            write_files(&root, &mut ledger, &py_model(), "", Want { eclipse: true, pyright: true, explicit: false });
        assert_eq!(rep.user_owned, vec![PYRIGHT.to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn diff_and_gitignore() {
        assert_eq!(line_diff("a\nb\n", "a\nc\n"), "- b\n+ c\n");
        let t = "x\n# gleisdreieck (Bazel)\n/.classpath\n/bazel-ide-out/\n";
        assert_eq!(without_live_model_entries(t).unwrap(), "x\n# gleisdreieck (Bazel)\n/bazel-ide-out/\n");
        let d = temp("gi");
        std::fs::create_dir_all(d.join(".bazelbsp")).unwrap();
        let root = d.to_string_lossy().to_string();
        let (text, added) = gitignore_update(&root, &BTreeMap::new()).unwrap().unwrap();
        assert!(text.contains("/.bazelbsp/"));
        assert_eq!(added, vec!["/.bazelbsp/".to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
