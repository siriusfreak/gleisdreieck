//! Language-server files and the user-confirmed project patches (docs/DESIGN.md §4.2.6; WP11c): the sync's S10
//! ([`sync_writer`]), `Request::WriteModel` (command `write-model`), `Request::ApplyIdeSettings` (after the plugin's
//! `host::confirm` of [`crate::Engine::ide_settings_preview`]) and `Request::AddGitignore`.
//!
//! Ownership rule for every generated file (`.project`, `.classpath`, the JDT preferences, `workspace.json`,
//! `pyrightconfig.json`; [`gd_model_writers::ownership`]), the same in gleisdreieck-daemon: the records are
//! `meta.written` (plugin storage) and the shared `.bazelbsp/model-files.json` ([`gd_model_writers::ledger`]) the
//! daemon reads and writes too. Absent, or equal to a record → written. No record anywhere → written only when the
//! file carries our full generated mark (`workspace.json`: the shape of ours), else it is the user's. A record that
//! differs (edited after we wrote it) → kept by a sync, which says so with the way back
//! ([`gd_model_writers::HAND_BACK`]: delete the file or run *Regenerate*). The explicit request (command
//! `write-model`) replaces an edited file and merges a user-owned `pyrightconfig.json` (`merge_pyright` keeps every
//! user key); a hand-written file without our mark is kept. Unchanged files are not rewritten (no needless
//! file-watcher churn), but their hash is recorded.

use crate::engine::job::{Job, JobCx, JobEnd, Step};
use crate::persist::Meta;
use crate::sync::ModelWriter;
use crate::{Engine, HostIo, IoError, JobKind, Level, UiAction};
use gd_bazel_cli::BazelInfo;
use gd_model_writers::{EclipseOpts, Ownership, ledger};
use gd_sync::model::ProjectModel;
use gd_sync::snapshot::{Outcome, SNAPSHOT_VERSION};

/// Eclipse project description (jdtls).
pub(crate) const DOT_PROJECT: &str = ".project";
/// Eclipse classpath (jdtls).
pub(crate) const DOT_CLASSPATH: &str = ".classpath";
/// JDT project preferences (jdtls): no resource copying into `bazel-ide-out/`, the language level.
pub(crate) const JDT_PREFS: &str = gd_model_writers::JDT_CORE_PREFS;
/// pyright / basedpyright configuration.
pub(crate) const PYRIGHT: &str = "pyrightconfig.json";
/// kotlin-lsp's project model (A23).
pub(crate) const WORKSPACE_JSON: &str = gd_model_writers::kotlin_lsp::WORKSPACE_JSON;
/// java-analyzer's project model (classpath worlds; written by both engines since 0.2.2).
pub(crate) const JAVA_ANALYZER: &str = gd_model_writers::java_analyzer::FILE;
/// Most host `stat` calls one write spends on checking jars (beyond: taken as existing).
const MAX_JAR_STATS: u32 = 20_000;
/// The Project Structure hand-over to the plugin (`project-structure.set`, API 1.24).
pub(crate) const PROJECT_STRUCTURE: &str = gd_model_writers::project_structure::FILE;
/// The project settings file patched by `apply-ide-settings`.
pub(crate) const SETTINGS_TOML: &str = ".openidea/settings.toml";
/// The project's `.gitignore`.
const GITIGNORE: &str = ".gitignore";
/// `notify_once` key of the "user-owned files" notification.
const ONCE_USER_OWNED: &str = "model-user-owned";
/// Longest settings file the preview diffs line by line (larger files get a summary).
const MAX_DIFF_LINES: usize = 2_000;
/// Marker of the resource filter jdtls adds to every `.project` it imports, at its first start and at every restart
/// (`org.eclipse.core.resources.regexFilterMatcher` with `node_modules|\.git|__CREATED_BY_JAVA_LANGUAGE_SERVER__`).
const JDTLS_FILTER_MARK: &str = "__CREATED_BY_JAVA_LANGUAGE_SERVER__";

/// Splits the `<filter>` elements jdtls added ([`JDTLS_FILTER_MARK`]) off a `.project` text: `(text without them,
/// the removed elements with their indentation and line end)`. A `<filteredResources>` left empty by the removal is
/// removed too (jdtls creates it when the file had none). The ownership check and the "unchanged" comparison use the
/// stripped text, so jdtls' edit does not make the file the user's.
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
    // An emptied `<filteredResources>` block.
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

/// Puts jdtls' filters (from [`split_jdtls_filters`]) back into a generated `.project`, before its
/// `</filteredResources>` line, so jdtls does not rewrite the file again at its next start.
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

/// `hex16(fnv1a64(text))`, the `meta.written` value.
pub(crate) fn content_hash(text: &str) -> String {
    gd_core::hex16(gd_core::fnv1a64(text.as_bytes()))
}

/// The recorded hash of a generated file as a number (`gd_model_writers::ownership` input).
fn recorded(meta: &Meta, rel: &str) -> Option<u64> {
    meta.written.get(rel).and_then(|h| u64::from_str_radix(h, 16).ok())
}

/// The project directory's name (the Eclipse project name).
fn project_name(root: &str) -> String {
    let n = gd_core::paths::file_name(root.trim_end_matches('/'));
    if n.is_empty() { "bazel-project".to_string() } else { n.to_string() }
}

/// What happened to the generated files.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct WriteReport {
    /// Files written (project-relative).
    pub written: Vec<String>,
    /// Files already up to date.
    pub unchanged: Vec<String>,
    /// User-owned files left alone: edited after we wrote them, or the user's own (no record, no mark).
    pub user_owned: Vec<String>,
    /// The part of `user_owned` the user edited after we wrote it (a record exists): handed back by deleting it or
    /// *Regenerate* ([`gd_model_writers::HAND_BACK`]).
    pub edited: Vec<String>,
    /// Generated files (full mark) rewritten without any ownership record.
    pub adopted: Vec<String>,
    /// Problems (logged / notified).
    pub errors: Vec<String>,
    /// The model's library jars that exist (0.2.2: missing ones are left out of every file).
    pub jars: Option<gd_model_writers::jars::JarCheck>,
}

impl WriteReport {
    /// Log lines for the "Bazel" channel.
    fn log_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.extend(gd_model_writers::ownership_log(&self.written, &self.adopted, &self.edited, &self.user_owned));
        if let Some(c) = self.jars.as_ref().filter(|c| c.missing > 0) {
            out.push(format!(
                "{} of {} library jars do not exist (left out of the language-server files), e.g. {}",
                c.missing,
                c.total,
                c.examples.join(", ")
            ));
        }
        out.extend(self.errors.iter().cloned());
        out
    }
}

/// Which files a write covers and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Want {
    /// Setting `writeEclipseFiles`.
    pub eclipse: bool,
    /// Setting `writePyrightConfig`.
    pub pyright: bool,
    /// The user asked (`write-model`): user-owned files are merged/replaced (module docs).
    pub explicit: bool,
}

/// The generated files (project-relative) a model needs.
fn wanted(model: &ProjectModel, want: Want) -> Vec<&'static str> {
    let mut v = Vec::new();
    if let Some(j) = model.java.as_ref().filter(|_| want.eclipse) {
        v.push(DOT_PROJECT);
        v.push(DOT_CLASSPATH);
        v.push(JDT_PREFS);
        // kotlin-lsp reads only `.kt` files: the model is written when the project has Kotlin.
        if j.kotlin_present && !j.modules.is_empty() {
            v.push(WORKSPACE_JSON);
        }
        // The same rule as gleisdreieck-daemon (0.2.2: the in-IDE engine never wrote it, so a stale daemon file
        // stayed on disk).
        if !j.modules.is_empty() {
            v.push(JAVA_ANALYZER);
        }
    }
    if want.pyright && model.python.is_some() {
        v.push(PYRIGHT);
    }
    v
}

/// Writes the language-server files of `model` (workspace-relative; rebased onto the project root with `prefix`).
/// Records the hashes in `meta.written` (the caller saves the meta).
pub(crate) fn write_files(
    io: &mut dyn HostIo,
    root: &str,
    meta: &mut Meta,
    model: &ProjectModel,
    prefix: &str,
    want: Want,
) -> WriteReport {
    let explicit = want.explicit;
    let mut rep = WriteReport::default();
    let mut m = gd_model_writers::rebase_model(model, prefix);
    // 0.2.2: no file lists a jar that does not exist (a language server never retries an unresolved entry). A jar the
    // host refuses to stat counts as existing.
    if let Some(j) = m.java.take() {
        let cell = std::cell::RefCell::new((&mut *io, 0u32));
        let exists = |p: &str| {
            let mut c = cell.borrow_mut();
            if c.1 >= MAX_JAR_STATS {
                return true;
            }
            c.1 += 1;
            !matches!(c.0.stat_external(p), Ok(None) | Err(IoError::NotFound(_)))
        };
        let (f, check) = gd_model_writers::jars::existing_jars(&j, &exists);
        m.java = Some(f);
        rep.jars = Some(check);
    }
    let mut shared = match io.read_project_file(root, ledger::FILE) {
        Ok(t) => ledger::parse(&t),
        Err(_) => Default::default(),
    };
    let mut owned: Vec<(String, u64)> = Vec::new();
    let mut released: Vec<String> = Vec::new();
    let files = wanted(&m, want);
    // The source roots on disk (java-analyzer.toml: a missing root is a popup in java-analyzer).
    let mut dirs: Vec<String> = Vec::new();
    if files.contains(&JAVA_ANALYZER)
        && let Some(j) = &m.java
    {
        let mut roots: Vec<&str> = j.modules.iter().flat_map(|x| x.roots.iter().map(String::as_str)).collect();
        roots.extend(j.source_roots.iter().map(|r| r.path.as_str()));
        roots.sort_unstable();
        roots.dedup();
        for r in roots {
            let r = if r.is_empty() { "." } else { r };
            if r == "." || io.project_exists(root, r).unwrap_or(false) {
                dirs.push(r.to_string());
            }
        }
    }
    for rel in files {
        let current = match io.read_project_file(root, rel) {
            Ok(t) => Some(t),
            Err(IoError::NotFound(_)) => None,
            Err(e) => {
                rep.errors.push(format!("cannot read {rel}: {e}"));
                continue;
            }
        };
        // `.project`: jdtls adds its own resource filter at every start; ownership and "unchanged" ignore it.
        let (current, jdtls_filters) = match current {
            Some(c) if rel == DOT_PROJECT => {
                let (stripped, filters) = split_jdtls_filters(&c);
                (Some(stripped), filters)
            }
            c => (c, Vec::new()),
        };
        let own =
            gd_model_writers::ownership(rel, current.as_deref(), &[recorded(meta, rel), shared.get(rel).copied()]);
        let text = match generate(&m, rel, root, current.as_deref(), own, explicit, &dirs) {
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
        } else if let Err(e) = io.write_project_file(root, rel, on_disk.as_deref().unwrap_or(&text)) {
            rep.errors.push(format!("cannot write {rel}: {e}"));
            continue;
        } else {
            rep.written.push(rel.to_string());
        }
        if own == Ownership::Adopted {
            rep.adopted.push(rel.to_string());
        }
        if matches!(own, Ownership::Edited | Ownership::User) && rel == PYRIGHT {
            // A merged user file stays the user's: recording its hash would make the next sync regenerate it from
            // scratch and drop the user's keys (`pyright_config` ignores the existing text).
            meta.written.remove(rel);
            released.push(rel.to_string());
        } else {
            meta.written.insert(rel.to_string(), content_hash(&text));
            owned.push((rel.to_string(), gd_core::fnv1a64(text.as_bytes())));
        }
    }
    write_structure(io, root, meta, &m, prefix, &mut rep);
    if ledger::apply(&mut shared, &owned, &released)
        && let Err(e) = io.write_project_file(root, ledger::FILE, &ledger::render(&shared))
    {
        rep.errors.push(format!("cannot write {}: {e}", ledger::FILE));
    }
    rep
}

/// Writes [`PROJECT_STRUCTURE`] (the plugin's own file under `.bazelbsp/`, rewritten only when it changed). Folders
/// are checked with the host; jars are not (one host call each would slow a large model down; the host skips
/// missing ones).
fn write_structure(
    io: &mut dyn HostIo,
    root: &str,
    meta: &mut Meta,
    m: &ProjectModel,
    prefix: &str,
    rep: &mut WriteReport,
) {
    use gd_model_writers::project_structure as ps;
    if m.java.is_none() && m.python.is_none() {
        return;
    }
    let at_root = prefix.trim_matches('/').is_empty();
    let cx = ps::Context { at_workspace_root: at_root, workspace_name: project_name(root) };
    let text = {
        let cell = std::cell::RefCell::new(&mut *io);
        let exists = |p: &str| p.starts_with('/') || cell.borrow_mut().project_exists(root, p).unwrap_or(false);
        ps::contribution(m, &cx, &exists).to_json()
    };
    let rel = PROJECT_STRUCTURE;
    match io.read_project_file(root, rel) {
        Ok(current) if current == text => rep.unchanged.push(rel.to_string()),
        Ok(_) | Err(IoError::NotFound(_)) => match io.write_project_file(root, rel, &text) {
            Ok(()) => rep.written.push(rel.to_string()),
            Err(e) => {
                rep.errors.push(format!("cannot write {rel}: {e}"));
                return;
            }
        },
        Err(e) => {
            rep.errors.push(format!("cannot read {rel}: {e}"));
            return;
        }
    }
    meta.written.insert(rel.to_string(), content_hash(&text));
}

/// The new text of one generated file; `Ok(None)` = user-owned, leave it.
fn generate(
    m: &ProjectModel,
    rel: &str,
    root: &str,
    current: Option<&str>,
    own: Ownership,
    explicit: bool,
    dirs: &[String],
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
                // Stops jdtls copying BUILD/.kt/… into `bazel-ide-out/` (it would become a Bazel package) and
                // carries the language level, so `.classpath` can name the default JRE (the project JDK).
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
            // Jars were filtered by `write_files`; source roots are root-relative directories.
            let exists = |p: &str| p.starts_with('/') || dirs.iter().any(|d| d == p);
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

/// The language-server files the user edited after a gleisdreieck engine wrote them (a record in `meta.written` or the
/// shared ledger, and a different content): every sync keeps them. For the in-IDE self-check, which says how to hand
/// them back ([`gd_model_writers::HAND_BACK`]).
pub fn edited_model_files(io: &mut dyn HostIo, root: &str) -> Vec<String> {
    let meta = Meta::load(io, root).unwrap_or_else(|| Meta::new(root));
    let shared = io.read_project_file(root, ledger::FILE).map(|t| ledger::parse(&t)).unwrap_or_default();
    [DOT_PROJECT, DOT_CLASSPATH, JDT_PREFS, WORKSPACE_JSON, gd_model_writers::java_analyzer::FILE, PYRIGHT]
        .into_iter()
        .filter(|rel| {
            let Ok(text) = io.read_project_file(root, rel) else { return false };
            let text = if *rel == DOT_PROJECT { split_jdtls_filters(&text).0 } else { text };
            let records = [recorded(&meta, rel), shared.get(*rel).copied()];
            gd_model_writers::ownership(rel, Some(&text), &records) == Ownership::Edited
        })
        .map(str::to_string)
        .collect()
}

/// 0.2.2: JVM language-server files on disk that this engine's last write did not produce although it wrote others
/// (e.g. a `java-analyzer.toml` the daemon wrote before the switch to the in-IDE engine): they describe an older
/// sync. Files the user edited are [`edited_model_files`]' and not listed here.
pub fn stale_model_files(io: &mut dyn HostIo, root: &str) -> Vec<String> {
    let meta = Meta::load(io, root).unwrap_or_else(|| Meta::new(root));
    if ![DOT_CLASSPATH, WORKSPACE_JSON, JAVA_ANALYZER].iter().any(|f| meta.written.contains_key(*f)) {
        return Vec::new();
    }
    let edited = edited_model_files(io, root);
    let shared = io.read_project_file(root, ledger::FILE).map(|t| ledger::parse(&t)).unwrap_or_default();
    [DOT_CLASSPATH, WORKSPACE_JSON, JAVA_ANALYZER]
        .into_iter()
        .filter(|rel| !edited.iter().any(|e| e == rel))
        .filter(|rel| match io.read_project_file(root, rel) {
            // Only a file of ours (a record in the shared ledger, or the generated mark) that this engine did not
            // write; a file of the user's is never "stale" (a sync would not change it).
            Ok(text) => {
                let ours = shared.contains_key(*rel)
                    || gd_model_writers::ownership(rel, Some(&text), &[None, None]) == Ownership::Adopted;
                ours && meta.written.get(*rel) != Some(&content_hash(&text))
            }
            Err(_) => false,
        })
        .map(str::to_string)
        .collect()
}

/// Jars one generated file lists ([`jars_on_disk`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JarCount {
    /// The file (root-relative).
    pub file: String,
    /// Absolute jars it lists.
    pub total: u32,
    /// Of those, missing.
    pub missing: u32,
    /// Of those, the host would not say (no `fs.read` grant).
    pub unknown: u32,
}

/// 0.2.2 self-check: per JVM language-server file on disk, how many of the jars it lists do not exist.
pub fn jars_on_disk(io: &mut dyn HostIo, root: &str) -> Vec<JarCount> {
    let mut out = Vec::new();
    for rel in [DOT_CLASSPATH, WORKSPACE_JSON, JAVA_ANALYZER, PROJECT_STRUCTURE] {
        let Ok(text) = io.read_project_file(root, rel) else { continue };
        let jars = gd_model_writers::jars::file_jars(&text);
        let mut c = JarCount { file: rel.to_string(), total: 0, missing: 0, unknown: 0 };
        for j in jars.iter().take(MAX_JAR_STATS as usize) {
            c.total += 1;
            match io.stat_external(j) {
                Ok(Some(_)) => {}
                Ok(None) | Err(IoError::NotFound(_)) => c.missing += 1,
                Err(_) => c.unknown += 1,
            }
        }
        out.push(c);
    }
    out
}

/// The once-per-session notification about user-owned files after an automatic write.
fn notify_user_owned(cx: &mut JobCx<'_>, edited: &[String], files: &[String]) {
    if files.is_empty() {
        return;
    }
    cx.notify_once(
        ONCE_USER_OWNED,
        Level::Warning,
        "Language-server files were not updated",
        &gd_model_writers::user_owned_message(edited, files),
        vec![UiAction::new("Regenerate", "write-model")],
    );
}

/// The S10 implementation handed to every sync job (`crate::sync::job_for`).
pub(crate) const SYNC_WRITER: ModelWriter = sync_writer;

/// What S10 did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct SyncWrite {
    /// Log lines.
    pub log: Vec<String>,
    /// Why the model is not (completely) on disk, for the status tooltip; `None` when it is.
    pub problem: Option<String>,
}

/// The notification about files S10 could not write (also an unsaved `.classpath` open in an editor).
pub(crate) const WRITE_ERROR_TITLE: &str = "Language-server files could not be written";

/// S10 of a sync (`crate::sync::ModelWriter`): writes the files of the committed model when enabled (the sync checks
/// `project.write` and the settings first); logs the model's remarks and notifies about write errors.
pub(crate) fn sync_writer(cx: &mut JobCx<'_>, model: &ProjectModel) -> SyncWrite {
    let prefix = crate::build::package_prefix(cx.state.workspace_root.as_deref(), cx.root);
    let want = Want { eclipse: cx.settings.write_eclipse, pyright: cx.settings.write_pyright, explicit: false };
    let before = cx.meta.written.clone();
    let rep = write_files(cx.io, cx.root, cx.meta, model, &prefix, want);
    let mut log: Vec<String> = model.warnings.iter().map(|w| format!("model: {w}")).collect();
    log.extend(rep.log_lines());
    if cx.meta.written != before
        && let Err(e) = cx.save_meta()
    {
        log.push(format!("cannot save the generated-file hashes: {e}"));
    }
    notify_user_owned(cx, &rep.edited, &rep.user_owned);
    let mut problem = None;
    if !rep.errors.is_empty() {
        cx.notify(
            Level::Error,
            WRITE_ERROR_TITLE,
            &format!(
                "{}\nSave or close the file if it is open with unsaved changes, then run Regenerate.",
                rep.errors.join("\n")
            ),
            vec![UiAction::new("Regenerate", "write-model"), UiAction::new("Show log", "show-log")],
        );
        problem = Some(format!("language-server files not written ({})", rep.errors.join("; ")));
    } else if !rep.edited.is_empty() {
        problem = Some(format!(
            "language-server files kept as you edited them ({}): {}",
            gd_model_writers::HAND_BACK,
            rep.edited.join(", ")
        ));
    } else if !rep.user_owned.is_empty() {
        problem = Some(format!("language-server files of your own kept: {}", rep.user_owned.join(", ")));
    }
    SyncWrite { log, problem }
}

// ---- the committed snapshot's header --------------------------------------------------------------------------

/// The parts of the committed snapshot header (shard 0) the model requests need.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
struct Header {
    version: u32,
    bazel: BazelInfo,
    outcome: Option<Outcome>,
    model: ProjectModel,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
struct HeaderShard {
    kind: String,
    header: Option<Header>,
}

/// The committed model and `bazel info` (from shard 0 of the committed file set, format of `gd_sync::snapshot`); `None` when the
/// project has no usable snapshot. Only the header shard is read (the summaries are not needed).
fn committed(io: &mut dyn HostIo, meta: &Meta) -> Option<(ProjectModel, BazelInfo, Option<Outcome>)> {
    if !meta.claims_snapshot() || meta.snapshot_shards == 0 {
        return None;
    }
    let text = io.read_data(&meta.snap_name(0)).ok().flatten()?;
    let shard: HeaderShard = serde_json::from_str(&text).ok()?;
    let header = shard.header.filter(|hd| shard.kind == "header" && hd.version == SNAPSHOT_VERSION)?;
    Some((header.model, header.bazel, header.outcome))
}

/// Workspace root for a model request: `bazel info` of this session, of the snapshot, else the project root.
fn workspace_of(state: &crate::ProjectState, snap_info: Option<&BazelInfo>, root: &str) -> String {
    state
        .info
        .as_ref()
        .map(|i| i.workspace.clone())
        .or_else(|| snap_info.map(|i| i.workspace.clone()))
        .filter(|w| !w.is_empty())
        .unwrap_or_else(|| root.to_string())
}

/// `(existing settings.toml, patched text)` for the recommended settings of the committed model.
fn settings_patch(
    io: &mut dyn HostIo,
    state: &crate::ProjectState,
    meta: &Meta,
    root: &str,
) -> Result<(Option<String>, String), String> {
    let (model, info) = match committed(io, meta) {
        Some((m, i, _)) => (m, Some(i)),
        None => (ProjectModel::default(), None),
    };
    let ws = workspace_of(state, info.as_ref(), root);
    let prefix = crate::build::package_prefix(Some(&ws), root);
    let ws_name = gd_core::paths::file_name(ws.trim_end_matches('/')).to_string();
    let rec = gd_model_writers::recommended_settings(&model, &ws_name, &prefix, root);
    let existing = match io.read_project_file(root, SETTINGS_TOML) {
        Ok(t) => Some(t),
        Err(IoError::NotFound(_)) => None,
        Err(e) => return Err(format!("cannot read {SETTINGS_TOML}: {e}")),
    };
    let patched = gd_model_writers::settings_toml_patch(existing.as_deref(), &rec)?;
    Ok((existing, patched))
}

/// A line diff (`+ added`, `- removed`; unchanged lines omitted) of two small texts (LCS).
pub(crate) fn line_diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a.len() > MAX_DIFF_LINES || b.len() > MAX_DIFF_LINES {
        let added = b.iter().filter(|l| !a.contains(l)).count();
        return format!("({added} lines added or changed)\n");
    }
    // lcs[i][j] = LCS length of a[i..] and b[j..].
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

impl Engine {
    /// The exact change `Request::ApplyIdeSettings` would make to `.openidea/settings.toml`, for the plugin's
    /// `host::confirm` (§4.2.6): `Ok(None)` = nothing to change; `Ok(Some(diff))` = `+`/`-` lines of the file;
    /// `Err` = the file cannot be patched (invalid TOML or a conflicting value type — nothing would be written).
    /// Spawn-free; reads the settings file and the committed snapshot header.
    pub fn ide_settings_preview(&self, io: &mut dyn HostIo, root: &str) -> Result<Option<String>, String> {
        let state = self.project(root).cloned().unwrap_or_else(|| crate::ProjectState::new(root));
        let meta = Meta::load(io, root).unwrap_or_else(|| Meta::new(root));
        let (existing, patched) = settings_patch(io, &state, &meta, root)?;
        let old = existing.unwrap_or_default();
        if old == patched {
            return Ok(None);
        }
        Ok(Some(format!("{SETTINGS_TOML}:\n{}", line_diff(&old, &patched))))
    }
}

/// What "Configure Go" writes in the in-IDE engine (A22; the plugin writes the files and runs `chmod`, the engine
/// cannot set file modes): see [`Engine::go_configure_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoPlan {
    /// Text of [`gd_model_writers::go::DRIVER_REL`].
    pub script: String,
    /// The script on disk (`None` = absent).
    pub current_script: Option<String>,
    /// Absolute path of the script (the `GOPACKAGESDRIVER` value).
    pub driver_path: String,
    /// `.openidea/settings.toml` now (`None` = absent).
    pub settings_existing: Option<String>,
    /// `.openidea/settings.toml` with the Go part of the recommended settings.
    pub settings: String,
    /// The driver `.openidea/settings.toml` configures after the patch (the user's own driver is kept).
    pub configured: Option<String>,
}

/// Why "Configure Go" has nothing to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoPlanError {
    /// No usable sync result yet.
    NoSync,
    /// The last sync found no rules_go and no Go targets.
    NoGo,
    /// `.openidea/settings.toml` cannot be read or patched (invalid TOML, a conflicting type).
    Settings(String),
}

impl std::fmt::Display for GoPlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSync => {
                f.write_str("Sync the project first: the packages driver is set up from the last full sync.")
            }
            Self::NoGo => f.write_str("The last sync found neither rules_go nor Go targets in this project."),
            Self::Settings(e) => f.write_str(e),
        }
    }
}

impl Engine {
    /// The script and the Go-only `.openidea/settings.toml` patch of "Configure Go" (A22), from the committed model.
    /// Spawn-free; reads the snapshot header, the settings file and the script.
    pub fn go_configure_plan(&self, io: &mut dyn HostIo, root: &str) -> Result<GoPlan, GoPlanError> {
        let state = self.project(root).cloned().unwrap_or_else(|| crate::ProjectState::new(root));
        let meta = Meta::load(io, root).unwrap_or_else(|| Meta::new(root));
        let Some((model, info, outcome)) = committed(io, &meta) else { return Err(GoPlanError::NoSync) };
        if outcome == Some(Outcome::QueryOnly) {
            return Err(GoPlanError::NoSync);
        }
        let Some(driver) = model.go_driver.clone() else { return Err(GoPlanError::NoGo) };
        let ws = workspace_of(&state, Some(&info), root);
        let prefix = crate::build::package_prefix(Some(&ws), root);
        let ws_name = gd_core::paths::file_name(ws.trim_end_matches('/')).to_string();
        let rec = gd_model_writers::recommended_settings(&model, &ws_name, &prefix, root).go_only();
        let read = |io: &mut dyn HostIo, rel: &str| match io.read_project_file(root, rel) {
            Ok(t) => Ok(Some(t)),
            Err(IoError::NotFound(_)) => Ok(None),
            Err(e) => Err(GoPlanError::Settings(format!("cannot read {rel}: {e}"))),
        };
        let settings_existing = read(io, SETTINGS_TOML)?;
        let current_script = read(io, gd_model_writers::go::DRIVER_REL).unwrap_or(None);
        let settings =
            gd_model_writers::settings_toml_patch(settings_existing.as_deref(), &rec).map_err(GoPlanError::Settings)?;
        Ok(GoPlan {
            script: gd_model_writers::go::driver_script(&driver),
            current_script,
            driver_path: gd_model_writers::go::driver_path(root),
            configured: gd_model_writers::go::configured_driver(Some(&settings)),
            settings_existing,
            settings,
        })
    }
}

/// `.gitignore` entries of the language-server files, which an earlier `gitignore-add` wrote into our block.
const LIVE_MODEL_ENTRIES: [&str; 3] = ["/.project", "/.classpath", "/pyrightconfig.json"];

/// The `.gitignore` text without [`LIVE_MODEL_ENTRIES`] in the block under [`gd_model_writers::GITIGNORE_HEADER`]
/// (the user's own lines elsewhere are kept); `None` when there is nothing to remove.
fn without_live_model_entries(text: &str) -> Option<String> {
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

// ---- the jobs ----------------------------------------------------------------------------------------------------

/// Which model request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelRequest {
    /// `Request::WriteModel`.
    WriteModel,
    /// `Request::ApplyIdeSettings`.
    ApplyIdeSettings,
    /// `Request::AddGitignore`.
    AddGitignore,
}

/// A model request: CPU-only work in one step (no Bazel process), queued like every job of the root so it never
/// races a sync's S10.
#[derive(Debug)]
pub(crate) struct ModelJob {
    what: ModelRequest,
}

/// The job of a model request.
pub(crate) fn job(what: ModelRequest) -> Box<dyn Job> {
    Box::new(ModelJob { what })
}

fn grant_write(cx: &mut JobCx<'_>, what: &str) -> Step {
    cx.notify(
        Level::Warning,
        &format!("{what}: permission needed"),
        "Grant 'project.write' to let the Bazel plugin write files in the project.",
        vec![UiAction::new("Grant access", "open-permissions")],
    );
    Step::Done(JobEnd::new(false))
}

impl ModelJob {
    fn write_model(cx: &mut JobCx<'_>) -> Step {
        let title = "Regenerate language-server files";
        if !cx.io.has_capability("project.write") {
            return grant_write(cx, title);
        }
        let Some((model, info, outcome)) = committed(cx.io, cx.meta) else {
            cx.notify(
                Level::Info,
                "Sync the project first",
                "Language-server files are generated from the last full sync, and there is none yet.",
                vec![UiAction::new("Sync", "sync")],
            );
            return Step::Done(JobEnd::new(false));
        };
        let all = Want { eclipse: true, pyright: true, explicit: true };
        if outcome == Some(Outcome::QueryOnly) || wanted(&model, all).is_empty() {
            let why = if outcome == Some(Outcome::QueryOnly) {
                "The last sync only queried targets (no aspect results), so there are no source roots or libraries."
            } else {
                "The project has no Java, Kotlin or Python targets."
            };
            cx.notify(Level::Info, "No language-server files to write", why, Vec::new());
            return Step::Done(JobEnd::new(true));
        }
        let ws = workspace_of(cx.state, Some(&info), cx.root);
        let prefix = crate::build::package_prefix(Some(&ws), cx.root);
        let want = Want { eclipse: cx.settings.write_eclipse, pyright: cx.settings.write_pyright, explicit: true };
        let before = cx.meta.written.clone();
        let rep = write_files(cx.io, cx.root, cx.meta, &model, &prefix, want);
        let saved = if cx.meta.written == before { Ok(()) } else { cx.save_meta() };
        for l in rep.log_lines() {
            cx.output(crate::engine::job::CHANNEL_BAZEL, &format!("[gleisdreieck] {l}\n"));
        }
        if let Err(e) = saved {
            cx.output(crate::engine::job::CHANNEL_BAZEL, &format!("[gleisdreieck] cannot save meta: {e}\n"));
        }
        if !rep.errors.is_empty() {
            cx.notify(
                Level::Error,
                "Language-server files could not be written",
                &rep.errors.join("\n"),
                vec![UiAction::new("Show log", "show-log")],
            );
            return Step::Done(JobEnd::new(false));
        }
        let mut body = if rep.written.is_empty() {
            "The files are up to date.".to_string()
        } else {
            format!("Written: {}.", rep.written.join(", "))
        };
        if !rep.user_owned.is_empty() {
            body.push_str(&format!(
                " Kept your own {} (not generated by the plugin; delete it to have it generated).",
                rep.user_owned.join(", ")
            ));
        }
        let t =
            if rep.written.is_empty() { "Language-server files unchanged" } else { "Language-server files updated" };
        cx.notify(Level::Info, t, &body, Vec::new());
        Step::Done(JobEnd::new(true))
    }

    fn apply_settings(cx: &mut JobCx<'_>) -> Step {
        let title = "Apply recommended IDE settings";
        if !cx.io.has_capability("project.write") {
            return grant_write(cx, title);
        }
        let (existing, patched) = match settings_patch(cx.io, cx.state, cx.meta, cx.root) {
            Ok(p) => p,
            Err(e) => {
                cx.notify(Level::Error, "Cannot apply the IDE settings", &e, Vec::new());
                return Step::Done(JobEnd::new(false));
            }
        };
        if existing.as_deref() == Some(patched.as_str()) {
            cx.notify(
                Level::Info,
                "IDE settings already applied",
                &format!("{SETTINGS_TOML} is up to date."),
                Vec::new(),
            );
            return Step::Done(JobEnd::new(true));
        }
        if let Err(e) = cx.io.write_project_file(cx.root, SETTINGS_TOML, &patched) {
            cx.notify(
                Level::Error,
                "Cannot apply the IDE settings",
                &format!("Writing {SETTINGS_TOML}: {e}"),
                Vec::new(),
            );
            return Step::Done(JobEnd::new(false));
        }
        cx.notify(
            Level::Info,
            "Recommended IDE settings applied",
            &format!("{SETTINGS_TOML} was updated. Reopen the project to apply it (project settings are read when the project opens)."),
            Vec::new(),
        );
        Step::Done(JobEnd::new(true))
    }

    fn gitignore(cx: &mut JobCx<'_>) -> Step {
        let title = "Add generated files to .gitignore";
        if !cx.io.has_capability("project.write") {
            return grant_write(cx, title);
        }
        // Only what this plugin generates in this project (§4.2.6), and not the language-server files: the IDE
        // honours .gitignore (also outside git) and stops delivering changes of ignored files, so ignored
        // `.project`/`.classpath`/`pyrightconfig.json` are no longer reloaded by jdtls / pyright after a sync.
        // The same list the onboarding notification checks (it offers this action exactly when it adds something).
        let entries = crate::sync::commit::gitignore_entries(cx);
        let existing = match cx.io.read_project_file(cx.root, GITIGNORE) {
            Ok(t) => Some(t),
            Err(IoError::NotFound(_)) => None,
            Err(e) => {
                cx.notify(Level::Error, "Cannot update .gitignore", &e.to_string(), Vec::new());
                return Step::Done(JobEnd::new(false));
            }
        };
        // Earlier versions added the language-server files to our block: take them out again.
        let cleaned = existing.as_deref().and_then(without_live_model_entries);
        let base = cleaned.as_deref().or(existing.as_deref());
        let Some(text) = gd_model_writers::gitignore_patch(base, &entries).or(cleaned.clone()) else {
            cx.notify(Level::Info, ".gitignore is up to date", "The generated files are already ignored.", Vec::new());
            return Step::Done(JobEnd::new(true));
        };
        if let Err(e) = cx.io.write_project_file(cx.root, GITIGNORE, &text) {
            cx.notify(Level::Error, "Cannot update .gitignore", &e.to_string(), Vec::new());
            return Step::Done(JobEnd::new(false));
        }
        let old = existing.unwrap_or_default();
        let added: Vec<&str> = text.lines().filter(|l| entries.contains(l) && !old.lines().any(|o| o == *l)).collect();
        let removed: Vec<&str> =
            old.lines().filter(|l| LIVE_MODEL_ENTRIES.contains(&l.trim()) && !text.lines().any(|t| t == *l)).collect();
        let mut body = if added.is_empty() { String::new() } else { format!("Added {}.", added.join(", ")) };
        if !removed.is_empty() {
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(&format!(
                "Removed {} (ignored files are not reloaded by the language servers).",
                removed.join(", ")
            ));
        }
        cx.notify(Level::Info, "Generated files added to .gitignore", &body, Vec::new());
        Step::Done(JobEnd::new(true))
    }
}

impl Job for ModelJob {
    fn kind(&self) -> JobKind {
        JobKind::ModelWrite
    }

    fn title(&self) -> String {
        match self.what {
            ModelRequest::WriteModel => "Regenerate language-server files",
            ModelRequest::ApplyIdeSettings => "Apply recommended IDE settings",
            ModelRequest::AddGitignore => "Add generated files to .gitignore",
        }
        .to_string()
    }

    fn step(&mut self, cx: &mut JobCx<'_>) -> Step {
        match self.what {
            ModelRequest::WriteModel => Self::write_model(cx),
            ModelRequest::ApplyIdeSettings => Self::apply_settings(cx),
            ModelRequest::AddGitignore => Self::gitignore(cx),
        }
    }
}

#[cfg(test)]
mod tests;
