//! Language-server files and the user-confirmed project patches (docs/DESIGN.md §4.2.6; WP11c): the sync's S10
//! ([`sync_writer`]), `Request::WriteModel` (command `write-model`), `Request::ApplyIdeSettings` (after the plugin's
//! `host::confirm` of [`crate::Engine::ide_settings_preview`]) and `Request::AddGitignore`.
//!
//! Ownership rule for every generated file (`.project`, `.classpath`, `pyrightconfig.json`): written when absent or
//! when `fnv1a64(current)` equals `meta.written[path]` (ours, `gd_model_writers::ownership`); otherwise it is the
//! user's and an automatic write leaves it alone and offers, once per session, the explicit "Regenerate" action
//! (command `write-model`). The explicit request then merges a user-owned `pyrightconfig.json`
//! (`merge_pyright` keeps every user key) and replaces a `.project`/`.classpath` only when it still carries our
//! [`gd_model_writers::GENERATED_MARK`] (a generated file the user edited); a hand-written Eclipse file is kept.
//! Unchanged files are not rewritten (no needless file-watcher churn), but their hash is recorded.

use crate::engine::job::{Job, JobCx, JobEnd, Step};
use crate::persist::{Meta, names};
use crate::sync::ModelWriter;
use crate::{Engine, HostIo, IoError, JobKind, Level, UiAction};
use gd_bazel_cli::BazelInfo;
use gd_model_writers::{EclipseOpts, Ownership};
use gd_sync::model::ProjectModel;
use gd_sync::snapshot::{Outcome, SNAPSHOT_VERSION};

/// Eclipse project description (jdtls).
pub(crate) const DOT_PROJECT: &str = ".project";
/// Eclipse classpath (jdtls).
pub(crate) const DOT_CLASSPATH: &str = ".classpath";
/// pyright / basedpyright configuration.
pub(crate) const PYRIGHT: &str = "pyrightconfig.json";
/// The project settings file patched by `apply-ide-settings`.
pub(crate) const SETTINGS_TOML: &str = ".openidea/settings.toml";
/// The project's `.gitignore`.
const GITIGNORE: &str = ".gitignore";
/// `notify_once` key of the "user-owned files" notification.
const ONCE_USER_OWNED: &str = "model-user-owned";
/// Longest settings file the preview diffs line by line (larger files get a summary).
const MAX_DIFF_LINES: usize = 2_000;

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
    /// User-owned files left alone.
    pub user_owned: Vec<String>,
    /// Problems (logged / notified).
    pub errors: Vec<String>,
}

impl WriteReport {
    /// Log lines for the "Bazel" channel.
    fn log_lines(&self) -> Vec<String> {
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
    if want.eclipse && model.java.is_some() {
        v.push(DOT_PROJECT);
        v.push(DOT_CLASSPATH);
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
    let m = gd_model_writers::rebase_model(model, prefix);
    for rel in wanted(&m, want) {
        let current = match io.read_project_file(root, rel) {
            Ok(t) => Some(t),
            Err(IoError::NotFound(_)) => None,
            Err(e) => {
                rep.errors.push(format!("cannot read {rel}: {e}"));
                continue;
            }
        };
        let own = gd_model_writers::ownership(current.as_deref(), recorded(meta, rel));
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
        if current.as_deref() == Some(text.as_str()) {
            rep.unchanged.push(rel.to_string());
        } else if let Err(e) = io.write_project_file(root, rel, &text) {
            rep.errors.push(format!("cannot write {rel}: {e}"));
            continue;
        } else {
            rep.written.push(rel.to_string());
        }
        if own == Ownership::User && rel == PYRIGHT {
            // A merged user file stays the user's: recording its hash would make the next sync regenerate it from
            // scratch and drop the user's keys (`pyright_config` ignores the existing text).
            meta.written.remove(rel);
        } else {
            meta.written.insert(rel.to_string(), content_hash(&text));
        }
    }
    rep
}

/// The new text of one generated file; `Ok(None)` = user-owned, leave it.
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
        DOT_PROJECT | DOT_CLASSPATH => {
            if !(ours_or_absent || (explicit && marked)) {
                return Ok(None);
            }
            let Some(j) = m.java.as_ref() else { return Ok(None) };
            if rel == DOT_PROJECT {
                return Ok(Some(gd_model_writers::eclipse_project(&project_name(root))));
            }
            let opts = EclipseOpts {
                jre_container: j.java_level.as_deref().and_then(gd_model_writers::jre_container_name),
                output_dir: gd_model_writers::DEFAULT_OUTPUT_DIR.to_string(),
            };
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

/// The once-per-session notification about user-owned files after an automatic write.
fn notify_user_owned(cx: &mut JobCx<'_>, files: &[String]) {
    if files.is_empty() {
        return;
    }
    cx.notify_once(
        ONCE_USER_OWNED,
        Level::Warning,
        "Language-server files were not updated",
        &format!(
            "{} changed outside the plugin, so the sync left {} unchanged. \"Regenerate\" merges the project paths \
             into pyrightconfig.json (keeping your settings) and replaces generated Eclipse files.",
            files.join(", "),
            if files.len() == 1 { "it" } else { "them" }
        ),
        vec![UiAction::new("Regenerate", "write-model")],
    );
}

/// The S10 implementation handed to every sync job (`crate::sync::job_for`).
pub(crate) const SYNC_WRITER: ModelWriter = sync_writer;

/// S10 of a sync (`crate::sync::ModelWriter`): writes the files of the committed model when enabled (the sync checks
/// `project.write` and the settings first); returns log lines.
pub(crate) fn sync_writer(cx: &mut JobCx<'_>, model: &ProjectModel) -> Vec<String> {
    let prefix = crate::build::package_prefix(cx.state.workspace_root.as_deref(), cx.root);
    let want = Want { eclipse: cx.settings.write_eclipse, pyright: cx.settings.write_pyright, explicit: false };
    let before = cx.meta.written.clone();
    let rep = write_files(cx.io, cx.root, cx.meta, model, &prefix, want);
    let mut log = rep.log_lines();
    if cx.meta.written != before
        && let Err(e) = cx.save_meta()
    {
        log.push(format!("cannot save the generated-file hashes: {e}"));
    }
    notify_user_owned(cx, &rep.user_owned);
    log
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

/// The committed model and `bazel info` (from `snap-<h>-0.json`, format of `gd_sync::snapshot`); `None` when the
/// project has no usable snapshot. Only the header shard is read (the summaries are not needed).
fn committed(io: &mut dyn HostIo, meta: &Meta, h: &str) -> Option<(ProjectModel, BazelInfo, Option<Outcome>)> {
    if !meta.claims_snapshot() || meta.snapshot_shards == 0 {
        return None;
    }
    let text = io.read_data(&names::snap(h, 0)).ok().flatten()?;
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
    let h = crate::persist::root_hash(root);
    let (model, info) = match committed(io, meta, &h) {
        Some((m, i, _)) => (m, Some(i)),
        None => (ProjectModel::default(), None),
    };
    let ws = workspace_of(state, info.as_ref(), root);
    let prefix = crate::build::package_prefix(Some(&ws), root);
    let ws_name = gd_core::paths::file_name(ws.trim_end_matches('/')).to_string();
    let rec = gd_model_writers::recommended_settings(&model, &ws_name, &prefix);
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
        let Some((model, info, outcome)) = committed(cx.io, cx.meta, cx.h) else {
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
        // Only what this plugin generates in this project (§4.2.6).
        let mut entries: Vec<&str> = Vec::new();
        if matches!(cx.io.project_exists(cx.root, gd_sync::aspect::DIR_NAME), Ok(true)) {
            entries.push("/.bazelbsp/");
        }
        let has = |rel: &str| cx.meta.written.contains_key(rel);
        if has(DOT_PROJECT) {
            entries.push("/.project");
        }
        if has(DOT_CLASSPATH) {
            entries.push("/.classpath");
            entries.push("/bazel-ide-out/");
        }
        if has(PYRIGHT) {
            entries.push("/pyrightconfig.json");
        }
        let existing = match cx.io.read_project_file(cx.root, GITIGNORE) {
            Ok(t) => Some(t),
            Err(IoError::NotFound(_)) => None,
            Err(e) => {
                cx.notify(Level::Error, "Cannot update .gitignore", &e.to_string(), Vec::new());
                return Step::Done(JobEnd::new(false));
            }
        };
        let Some(text) = gd_model_writers::gitignore_patch(existing.as_deref(), &entries) else {
            cx.notify(Level::Info, ".gitignore is up to date", "The generated files are already ignored.", Vec::new());
            return Step::Done(JobEnd::new(true));
        };
        if let Err(e) = cx.io.write_project_file(cx.root, GITIGNORE, &text) {
            cx.notify(Level::Error, "Cannot update .gitignore", &e.to_string(), Vec::new());
            return Step::Done(JobEnd::new(false));
        }
        let old = existing.unwrap_or_default();
        let added: Vec<&str> = text.lines().filter(|l| entries.contains(l) && !old.lines().any(|o| o == *l)).collect();
        cx.notify(
            Level::Info,
            "Generated files added to .gitignore",
            &format!("Added {}.", added.join(", ")),
            Vec::new(),
        );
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
