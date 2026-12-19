//! The model and the language-server files in daemon mode (docs/DESIGN-v3-daemon.md §5.10, §8.6; DESIGN.md §4.2.6):
//! S8b package reads, `gd_sync::model::build_with`, and the model files written with `std::fs` (atomic, only when the
//! content changed) under the v2.1 ownership rule. A port of gd-engine's crate-private `model_write.rs` (D28).
//!
//! **Ownership ledger across modes** (E-15): [`crate::sync::RootMeta::written`] holds, per root-relative path, the
//! fnv1a64 of the text last written by the daemon; `RootOpen.written` (the plugin's v2.1 `meta.written`) is merged
//! into it on every `root.open` ([`merge_ledger`]), and both engines read and update the shared on-disk ledger
//! `.bazelbsp/model-files.json` ([`gd_model_writers::ledger`]) with every write, so a file the in-IDE engine wrote
//! stays ours however the switch happens. Every daemon write is reported as `ModelWritten{path, hash}` so the plugin
//! records it in turn. The rule ([`gd_model_writers::ownership`]): equal to any record → ours; no record → ours only
//! with our full generated mark (`workspace.json`: the shape of ours); a record that differs → edited by the user,
//! kept by every sync (log, notification and self-check `user_edited` say how to hand it back).

use gd_model_writers::{EclipseOpts, Ownership, ledger};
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
/// kotlin-lsp's project model (A23).
pub const WORKSPACE_JSON: &str = gd_model_writers::kotlin_lsp::WORKSPACE_JSON;
/// java-analyzer's project model.
pub const JAVA_ANALYZER: &str = gd_model_writers::java_analyzer::FILE;
/// The Project Structure hand-over to the plugin (`project-structure.set`, API 1.24).
pub const PROJECT_STRUCTURE: &str = gd_model_writers::project_structure::FILE;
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

/// S8b + S10 model: package reads (workspace-relative files under `workspace`), then `build_with` (with the
/// materialised generated sources, docs/DESIGN-v4-lsp.md §2.1).
#[allow(clippy::too_many_arguments)]
pub fn build(
    graph: &TargetGraph,
    imported: &BTreeSet<String>,
    resolver: &PathResolver,
    view: &gd_projectview::ProjectView,
    prefix: &str,
    built: bool,
    workspace: &Path,
    gensrc: gd_sync::gensrc::GensrcIndex,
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
    let opts = ModelOptions { package_prefix: prefix.to_string(), built, gensrc };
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
    /// Format version ([`MODEL_VERSION`]; 0 = written by 0.1.x, before the recorded configuration).
    pub version: u32,
}

/// Version of `model.json` (3: the model was derived under a recorded `EffectiveConfig`, docs/DESIGN-v4-lsp.md §1.2;
/// the same number as the engine's snapshot).
pub const MODEL_VERSION: u32 = gd_sync::snapshot::SNAPSHOT_VERSION;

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
    /// User-owned, left alone: edited after we wrote them, or the user's own (no record, no mark).
    pub user_owned: Vec<String>,
    /// The part of `user_owned` edited after we wrote it (a record exists; [`gd_model_writers::HAND_BACK`]).
    pub edited: Vec<String>,
    /// Generated files (full mark) rewritten although no ledger had a record of them.
    pub adopted: Vec<String>,
    /// Problems.
    pub errors: Vec<String>,
    /// `(path, fnv1a64)` of every file now ours (written or unchanged) — the `ModelWritten` event.
    pub owned: Vec<(String, u64)>,
    /// The model's library jars that exist (0.2.2: missing ones are left out of every file).
    pub jars: Option<gd_model_writers::jars::JarCheck>,
}

impl Report {
    /// Log lines.
    pub fn log_lines(&self) -> Vec<String> {
        let mut out = gd_model_writers::ownership_log(&self.written, &self.adopted, &self.edited, &self.user_owned);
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
    if let Some(j) = model.java.as_ref().filter(|_| want.eclipse) {
        v.push(DOT_PROJECT);
        v.push(DOT_CLASSPATH);
        v.push(JDT_PREFS);
        if j.kotlin_present && !j.modules.is_empty() {
            v.push(WORKSPACE_JSON);
        }
        if !j.modules.is_empty() {
            v.push(JAVA_ANALYZER);
        }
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
    let may_write = own.may_write(explicit);
    match rel {
        DOT_PROJECT | DOT_CLASSPATH | JDT_PREFS => {
            if !may_write {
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
        WORKSPACE_JSON => {
            if !may_write {
                return Ok(None);
            }
            Ok(m.java.as_ref().map(gd_model_writers::kotlin_lsp::workspace_json))
        }
        JAVA_ANALYZER => {
            if !may_write {
                return Ok(None);
            }
            let base = Path::new(root);
            let exists = |p: &str| if p.starts_with('/') { Path::new(p).exists() } else { base.join(p).is_dir() };
            // No source root on disk: a header-only file (java-analyzer then imports as if it were absent).
            Ok(m.java.as_ref().map(|j| {
                gd_model_writers::java_analyzer::java_analyzer_toml(j, &exists)
                    .unwrap_or_else(|| format!("{}\n", gd_model_writers::java_analyzer::HEADER))
            }))
        }
        _ => {
            let Some(py) = m.python.as_ref() else { return Ok(None) };
            match (own, current) {
                (Ownership::Edited | Ownership::User, Some(existing)) if explicit => {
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

// ---- rules_go packages driver (DESIGN.md A22; gd_model_writers::go) ------------------------------------------------

/// Whether a file has an execute bit.
fn executable(abs: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(abs).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

/// Writes `.bazelbsp/gopackagesdriver.sh` (atomic) with mode 0755 (`gd_model_writers::go::DRIVER_MODE`); also makes
/// an existing, unchanged script executable (e.g. one the in-IDE engine wrote without `chmod`). Returns whether
/// anything changed.
pub fn write_go_driver(root: &str, text: &str) -> Result<bool, String> {
    use std::os::unix::fs::PermissionsExt;
    let rel = gd_model_writers::go::DRIVER_REL;
    let abs = Path::new(root).join(rel);
    let same = read_rel(Path::new(root), rel)?.as_deref() == Some(text);
    if same && executable(&abs) {
        return Ok(false);
    }
    if !same {
        write_rel(Path::new(root), rel, text)?;
    }
    std::fs::set_permissions(&abs, std::fs::Permissions::from_mode(gd_model_writers::go::DRIVER_MODE))
        .map_err(|e| format!("cannot make {rel} executable: {e}"))?;
    Ok(true)
}

/// What a sync does about Go (A22, zero-touch) for a root whose model has a driver: writes
/// `.bazelbsp/gopackagesdriver.sh` (mode 0755) and `.bazelbsp/go-packages` (the synced Go packages gopls' initial
/// load asks for) whenever the plugin may write, so that the global `gopackagesdriver` shim ([`crate::go_shim`]) or
/// a configured `GOPACKAGESDRIVER` finds a current script without any click. Returns the `GOPACKAGESDRIVER` that
/// `.openidea/settings.toml` configures, if any.
pub fn go_after_sync(
    root: &str,
    d: &gd_sync::model::GoDriver,
    packages: &str,
    may_write: bool,
    log: &mut Vec<String>,
) -> Option<String> {
    use gd_model_writers::go;
    let settings = read_rel(Path::new(root), SETTINGS_TOML).ok().flatten();
    let configured = go::configured_driver(settings.as_deref());
    if may_write {
        let same = read_rel(Path::new(root), go::PACKAGES_REL).ok().flatten().as_deref() == Some(packages);
        if !same && let Err(e) = write_rel(Path::new(root), go::PACKAGES_REL, packages) {
            log.push(e);
        }
        match write_go_driver(root, &go::driver_script(d)) {
            Ok(true) => log.push(format!("Go packages driver written: {} (@{})", go::DRIVER_REL, d.rules_go)),
            Ok(false) => {}
            Err(e) => log.push(e),
        }
    }
    configured
}

/// What `model.configure_go` writes: the script (0755) and the Go part of the recommended settings. Returns the
/// report and the driver the settings configure afterwards.
pub fn configure_go(root: &str, saved: &Saved) -> Result<(gd_proto::WriteReport, Option<String>), String> {
    use gd_model_writers::go;
    let d = saved
        .model
        .go_driver
        .as_ref()
        .ok_or_else(|| "The last sync found neither rules_go nor Go targets in this project.".to_string())?;
    let ws = if saved.workspace.is_empty() { root } else { saved.workspace.as_str() };
    let ws_name = gd_core::paths::file_name(ws.trim_end_matches('/')).to_string();
    let rec = gd_model_writers::recommended_settings(&saved.model, &ws_name, &saved.prefix, root).go_only();
    let existing = read_rel(Path::new(root), SETTINGS_TOML)?;
    let patched = gd_model_writers::settings_toml_patch(existing.as_deref(), &rec)?;
    let mut rep = gd_proto::WriteReport::default();
    if write_go_driver(root, &go::driver_script(d))? {
        rep.written.push(go::DRIVER_REL.into());
    } else {
        rep.unchanged.push(go::DRIVER_REL.into());
    }
    if existing.as_deref() == Some(patched.as_str()) {
        rep.unchanged.push(SETTINGS_TOML.into());
    } else {
        write_rel(Path::new(root), SETTINGS_TOML, &patched)?;
        rep.written.push(SETTINGS_TOML.into());
    }
    Ok((rep, go::configured_driver(Some(&patched))))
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
    let mut m = gd_model_writers::rebase_model(model, prefix);
    // 0.2.2: no file lists a jar that does not exist (a language server never retries an unresolved entry).
    if let Some(j) = m.java.take() {
        let (f, check) = gd_model_writers::jars::existing_jars(&j, &|p| Path::new(p).exists());
        m.java = Some(f);
        rep.jars = Some(check);
    }
    let root_p = Path::new(root);
    let mut shared = read_rel(root_p, ledger::FILE).ok().flatten().map(|t| ledger::parse(&t)).unwrap_or_default();
    let mut released: Vec<String> = Vec::new();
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
        let own =
            gd_model_writers::ownership(rel, current.as_deref(), &[ledger.get(rel).copied(), shared.get(rel).copied()]);
        let text = match generate(&m, rel, root, current.as_deref(), own, explicit) {
            Ok(Some(t)) => t,
            Ok(None) => {
                rep.user_owned.push(rel.to_string());
                if own == Ownership::Edited {
                    rep.edited.push(rel.to_string());
                }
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
        if own == Ownership::Adopted {
            // No ledger had it (the in-IDE engine's record lost with the plugin's storage, an older version), but it
            // carries our full mark.
            rep.adopted.push(rel.to_string());
        }
        if matches!(own, Ownership::Edited | Ownership::User) && rel == PYRIGHT {
            // A merged user file stays the user's (see gd-engine's model_write).
            ledger.remove(rel);
            released.push(rel.to_string());
        } else {
            let h = hash(&text);
            ledger.insert(rel.to_string(), h);
            rep.owned.push((rel.to_string(), h));
        }
    }
    write_structure(root, ledger, &m, prefix, &mut rep);
    if ledger::apply(&mut shared, &rep.owned, &released)
        && let Err(e) = write_rel(root_p, ledger::FILE, &ledger::render(&shared))
    {
        rep.errors.push(e);
    }
    rep
}

/// Writes [`PROJECT_STRUCTURE`] (the plugin's own file under `.bazelbsp/`, rewritten only when it changed); the
/// plugin reads it on `ModelWritten` and hands it to the host.
fn write_structure(root: &str, ledger: &mut BTreeMap<String, u64>, m: &ProjectModel, prefix: &str, rep: &mut Report) {
    use gd_model_writers::project_structure as ps;
    if m.java.is_none() && m.python.is_none() {
        return;
    }
    let base = Path::new(root);
    let cx = ps::Context { at_workspace_root: prefix.trim_matches('/').is_empty(), workspace_name: project_name(root) };
    let exists = |p: &str| if p.starts_with('/') { Path::new(p).exists() } else { base.join(p).exists() };
    let text = ps::contribution(m, &cx, &exists).to_json();
    let rel = PROJECT_STRUCTURE;
    match read_rel(base, rel) {
        Ok(Some(current)) if current == text => rep.unchanged.push(rel.to_string()),
        Ok(_) => match write_rel(base, rel, &text) {
            Ok(()) => rep.written.push(rel.to_string()),
            Err(e) => {
                rep.errors.push(e);
                return;
            }
        },
        Err(e) => {
            rep.errors.push(e);
            return;
        }
    }
    let h = hash(&text);
    ledger.insert(rel.to_string(), h);
    rep.owned.push((rel.to_string(), h));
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
    let rec = gd_model_writers::recommended_settings(&s.model, &ws_name, &s.prefix, root);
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

/// The `.gitignore` entries of what this plugin generated (`/.bazelbsp/` with the aspect and the Go packages driver,
/// `/bazel-ide-out/` once `.classpath` is ours, `/.openidea/settings.toml` once it points `GOPACKAGESDRIVER` at our
/// script).
pub fn gitignore_entries(root: &str, ledger: &BTreeMap<String, u64>) -> Vec<&'static str> {
    let mut entries = Vec::new();
    if Path::new(root).join(gd_sync::aspect::DIR_NAME).exists() {
        entries.push("/.bazelbsp/");
    }
    if ledger.contains_key(DOT_CLASSPATH) {
        entries.push("/bazel-ide-out/");
    }
    // kotlin-lsp watches workspace.json itself; it holds per-machine paths.
    if ledger.contains_key(WORKSPACE_JSON) {
        entries.push(gd_model_writers::kotlin_lsp::GITIGNORE_ENTRY);
    }
    // A22: settings that carry this machine's absolute packages-driver path.
    let settings = read_rel(Path::new(root), SETTINGS_TOML).ok().flatten();
    if gd_model_writers::go::settings_need_gitignore(settings.as_deref()) {
        entries.push(gd_model_writers::go::SETTINGS_GITIGNORE_ENTRY);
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
        assert_eq!(rep.written, vec![PYRIGHT.to_string(), PROJECT_STRUCTURE.to_string()], "{rep:?}");
        let now = std::fs::read_to_string(d.join(PYRIGHT)).unwrap();
        let structure = std::fs::read_to_string(d.join(PROJECT_STRUCTURE)).unwrap();
        assert_eq!(
            rep.owned,
            vec![(PYRIGHT.to_string(), hash(&now)), (PROJECT_STRUCTURE.to_string(), hash(&structure))],
            "the Project Structure hand-over is reported with ModelWritten"
        );
        assert!(gd_model_writers::project_structure::Contribution::parse(&structure).is_some());
        // A user edit: neither the daemon's nor an older plugin hash matches → left alone.
        std::fs::write(d.join(PYRIGHT), "{\"mine\": 1}\n").unwrap();
        assert!(!merge_ledger(&root, &mut ledger, &plugin));
        let rep =
            write_files(&root, &mut ledger, &py_model(), "", Want { eclipse: true, pyright: true, explicit: false });
        assert_eq!(rep.user_owned, vec![PYRIGHT.to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A Java + Kotlin + Python model whose Java source root is `src` (so models differ by it).
    fn jvm_model(src: &str) -> ProjectModel {
        use gd_sync::model::{JvmModel, JvmModule, KotlinOpts, SourceRoot};
        ProjectModel {
            java: Some(JvmModel {
                source_roots: vec![SourceRoot {
                    path: src.into(),
                    test: false,
                    excluding: Vec::new(),
                    generated: false,
                }],
                java_level: Some("21".into()),
                jdk_home: Some("/jdk/21".into()),
                kotlin_present: true,
                modules: vec![JvmModule {
                    name: "app".into(),
                    roots: vec![src.into()],
                    kotlin: Some(KotlinOpts { language_version: Some("2.1".into()), ..Default::default() }),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            python: Some(Default::default()),
            ..Default::default()
        }
    }

    const SYNC: Want = Want { eclipse: true, pyright: true, explicit: false };
    const MARKED: [&str; 5] = [DOT_PROJECT, DOT_CLASSPATH, JDT_PREFS, WORKSPACE_JSON, JAVA_ANALYZER];

    /// Review of 0.2.1 (the original bug of 0.2.0): the daemon kept the files the in-IDE engine wrote after its own
    /// earlier write, because its ledger still had its own older hashes and the plugin's record never reached it.
    /// The shared `.bazelbsp/model-files.json` carries the in-IDE engine's records: no merge needed, nothing adopted,
    /// nothing kept.
    #[test]
    fn engine_switch_in_ide_to_daemon_keeps_the_records() {
        let d = temp("switch");
        let root = d.to_string_lossy().to_string();
        let mut daemon = BTreeMap::new();
        write_files(&root, &mut daemon, &jvm_model("a/src"), "", SYNC);
        // The in-IDE engine syncs (its own ledger, the shared one on disk); the daemon is not told (no root.open).
        let mut plugin = BTreeMap::new();
        let rep = write_files(&root, &mut plugin, &jvm_model("b/src"), "", SYNC);
        assert!(rep.written.contains(&DOT_CLASSPATH.to_string()), "{rep:?}");
        let shared = ledger::parse(&std::fs::read_to_string(d.join(ledger::FILE)).unwrap());
        for f in MARKED.iter().chain([&PYRIGHT]) {
            let text = std::fs::read_to_string(d.join(f)).unwrap();
            assert_eq!(shared.get(*f), Some(&hash(&text)), "{f}");
            if [DOT_CLASSPATH, WORKSPACE_JSON].contains(f) {
                assert_ne!(daemon.get(*f), Some(&hash(&text)), "{f}: the daemon's own record is stale");
            }
        }
        // Back to the daemon.
        let rep = write_files(&root, &mut daemon, &jvm_model("c/src"), "", SYNC);
        assert!(rep.user_owned.is_empty() && rep.adopted.is_empty() && rep.errors.is_empty(), "{rep:?}");
        assert!(std::fs::read_to_string(d.join(DOT_CLASSPATH)).unwrap().contains("c/src"));
        assert!(std::fs::read_to_string(d.join(WORKSPACE_JSON)).unwrap().contains("c/src"));
        // And again to the in-IDE engine, whose storage was lost meanwhile: the shared ledger still says "ours".
        let rep = write_files(&root, &mut BTreeMap::new(), &jvm_model("d/src"), "", SYNC);
        assert!(rep.user_owned.is_empty() && rep.adopted.is_empty(), "{rep:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// No record anywhere (0.2.0's files, a deleted `.bazelbsp/`): a file with our full mark is adopted, one without
    /// is the user's; pyright (no mark) is the user's.
    #[test]
    fn without_any_record_only_the_full_mark_adopts() {
        let d = temp("adopt");
        let root = d.to_string_lossy().to_string();
        write_files(&root, &mut BTreeMap::new(), &jvm_model("a/src"), "", SYNC);
        std::fs::remove_file(d.join(ledger::FILE)).unwrap();
        let rep = write_files(&root, &mut BTreeMap::new(), &jvm_model("b/src"), "", SYNC);
        assert_eq!(rep.adopted, MARKED.to_vec(), "{rep:?}");
        assert_eq!(rep.user_owned, vec![PYRIGHT.to_string()], "{rep:?}");
        assert!(rep.edited.is_empty());
        assert!(rep.log_lines().iter().any(|l| l.contains("no ownership record")), "{:?}", rep.log_lines());
        // A hand-written workspace.json (another tool's model) is never touched, not even by Regenerate.
        std::fs::remove_file(d.join(ledger::FILE)).unwrap();
        let nx = "{\"version\": 2, \"projects\": {}}\n";
        std::fs::write(d.join(WORKSPACE_JSON), nx).unwrap();
        let rep = write_files(&root, &mut BTreeMap::new(), &jvm_model("b/src"), "", Want { explicit: true, ..SYNC });
        assert!(rep.user_owned.contains(&WORKSPACE_JSON.to_string()), "{rep:?}");
        assert_eq!(std::fs::read_to_string(d.join(WORKSPACE_JSON)).unwrap(), nx);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Review of 0.2.1 (blocker): a workspace.json the user edited after a sync wrote it still has the shape of ours;
    /// 0.2.1 rewrote it on every sync. It is kept by every sync (also with the daemon's state lost: the shared record
    /// differs too), reported as `edited` with the way back, and handed back by Regenerate or by deleting it.
    #[test]
    fn a_user_edited_workspace_json_is_preserved() {
        let d = temp("edited");
        let root = d.to_string_lossy().to_string();
        let mut daemon = BTreeMap::new();
        write_files(&root, &mut daemon, &jvm_model("a/src"), "", SYNC);
        let ours = std::fs::read_to_string(d.join(WORKSPACE_JSON)).unwrap();
        let mine = ours.replace("\"app\"", "\"app-mine\"");
        assert!(mine != ours && gd_model_writers::kotlin_lsp::looks_generated(&mine));
        std::fs::write(d.join(WORKSPACE_JSON), &mine).unwrap();
        for ledger in [&mut daemon, &mut BTreeMap::new()] {
            let rep = write_files(&root, ledger, &jvm_model("b/src"), "", SYNC);
            assert_eq!(rep.edited, vec![WORKSPACE_JSON.to_string()], "{rep:?}");
            assert_eq!(rep.user_owned, vec![WORKSPACE_JSON.to_string()], "{rep:?}");
            assert!(rep.adopted.is_empty(), "{rep:?}");
            assert_eq!(std::fs::read_to_string(d.join(WORKSPACE_JSON)).unwrap(), mine);
            assert!(rep.log_lines().iter().any(|l| l.contains(gd_model_writers::HAND_BACK)), "{:?}", rep.log_lines());
        }
        let rep = write_files(&root, &mut daemon, &jvm_model("b/src"), "", Want { explicit: true, ..SYNC });
        assert!(rep.written.contains(&WORKSPACE_JSON.to_string()) && rep.user_owned.is_empty(), "{rep:?}");
        assert!(std::fs::read_to_string(d.join(WORKSPACE_JSON)).unwrap().contains("b/src"));
        // Deleting it hands it back too.
        std::fs::write(d.join(WORKSPACE_JSON), &mine).unwrap();
        assert_eq!(write_files(&root, &mut daemon, &jvm_model("b/src"), "", SYNC).edited, vec![WORKSPACE_JSON]);
        std::fs::remove_file(d.join(WORKSPACE_JSON)).unwrap();
        let rep = write_files(&root, &mut daemon, &jvm_model("b/src"), "", SYNC);
        assert_eq!(rep.written, vec![WORKSPACE_JSON.to_string()], "{rep:?}");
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

    // ---- A22: rules_go packages driver ---------------------------------------------------------------------------

    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn go_saved(repo: &str) -> Saved {
        Saved {
            model: ProjectModel {
                go_driver: Some(gd_sync::model::GoDriver { rules_go: repo.into(), bazel: None, dirs: Vec::new() }),
                ..Default::default()
            },
            ..Saved::default()
        }
    }

    #[test]
    fn configure_go_writes_an_executable_script_and_merges_settings() {
        use gd_model_writers::go;
        let d = temp("go-configure");
        let root = d.to_string_lossy().to_string();
        std::fs::create_dir_all(d.join(".openidea")).unwrap();
        std::fs::write(d.join(SETTINGS_TOML), "# mine\n[languageServers.gopls.settings]\nstaticcheck = true\n")
            .unwrap();
        let (rep, configured) = configure_go(&root, &go_saved("io_bazel_rules_go")).unwrap();
        assert_eq!(rep.written, vec![go::DRIVER_REL.to_string(), SETTINGS_TOML.to_string()]);
        let script = d.join(go::DRIVER_REL);
        assert_eq!(mode(&script), 0o755, "written executable by the daemon");
        let text = std::fs::read_to_string(&script).unwrap();
        assert!(text.contains("-- @io_bazel_rules_go//go/tools/gopackagesdriver \"${args[@]}\""), "{text}");
        let settings = std::fs::read_to_string(d.join(SETTINGS_TOML)).unwrap();
        assert!(settings.starts_with("# mine\n[languageServers.gopls.settings]\nstaticcheck = true\n"), "{settings}");
        assert!(settings.contains("\"-.bazelbsp\"") && !settings.contains("projectStructure"), "Go only: {settings}");
        assert_eq!(configured, Some(go::driver_path(&root)));
        // Again: nothing changes.
        let (rep, _) = configure_go(&root, &go_saved("io_bazel_rules_go")).unwrap();
        assert_eq!(rep.unchanged, vec![go::DRIVER_REL.to_string(), SETTINGS_TOML.to_string()]);
        // .gitignore lists the per-machine settings next to .bazelbsp/.
        let (gi, added) = gitignore_update(&root, &BTreeMap::new()).unwrap().unwrap();
        assert!(gi.contains("/.bazelbsp/\n/.openidea/settings.toml\n"), "{gi}");
        assert_eq!(added.len(), 2);
        // No Go in the model.
        assert!(configure_go(&root, &Saved::default()).unwrap_err().contains("rules_go"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sync_writes_the_go_script_and_package_list_without_a_click() {
        use gd_model_writers::go;
        let d = temp("go-sync");
        let root = d.to_string_lossy().to_string();
        let script = d.join(go::DRIVER_REL);
        let renamed = gd_sync::model::GoDriver { rules_go: "rules_go".into(), bazel: None, dirs: Vec::new() };
        let mut log = Vec::new();
        // Not configured, no script: the sync writes both (zero-touch; the global shim runs the script).
        assert_eq!(go_after_sync(&root, &renamed, "a/b\n", true, &mut log), None);
        assert_eq!(std::fs::read_to_string(&script).unwrap(), go::driver_script(&renamed));
        assert_eq!(mode(&script), 0o755);
        assert_eq!(std::fs::read_to_string(d.join(go::PACKAGES_REL)).unwrap(), "a/b\n");
        assert!(log.iter().any(|l| l.contains("Go packages driver written")), "{log:?}");
        // Configured with an older script (other repository name), not executable (written by the in-IDE engine).
        configure_go(&root, &go_saved("io_bazel_rules_go")).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert!(go_after_sync(&root, &renamed, "", true, &mut log).is_some_and(|v| go::is_our_driver(&v)));
        assert_eq!(std::fs::read_to_string(&script).unwrap(), go::driver_script(&renamed));
        assert_eq!(mode(&script), 0o755);
        // Unchanged but not executable: fixed. Deleted: recreated, executable.
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        go_after_sync(&root, &renamed, "", true, &mut log);
        assert_eq!(mode(&script), 0o755);
        std::fs::remove_file(&script).unwrap();
        go_after_sync(&root, &renamed, "", true, &mut log);
        assert_eq!(mode(&script), 0o755);
        // Without project.write nothing is written.
        std::fs::remove_file(&script).unwrap();
        go_after_sync(&root, &renamed, "", false, &mut log);
        assert!(!script.exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
