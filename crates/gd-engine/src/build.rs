//! Plugin-driven builds (`Request::Build`, docs/DESIGN.md §4.3) and Bazel commands with stream diagnostics
//! (`Request::Command { diagnostics: true }`, the `start_run` fallback of §4.4.3 step 4); WP11c.
//!
//! A build runs (after a one-time `bazel info` when this session has none)
//! ```text
//! <bazel> build --tool_tag=… --keep_going --curses=no --color=no --noprogress_in_terminal_title <build_flags…>
//!   <extraBazelFlags…> --build_event_json_file=<data>/bep-<h>-<slot>.json … --target_pattern_file=<data>/targets-<h>.txt
//! ```
//! on the "Bazel Build" channel. Diagnostics (HG `BepServer` + `DiagnosticsService`):
//! - while it runs, the stderr stream parser (`gd_bep::diagnostics::StreamParser`); every new batch republishes the
//!   whole set of this build as `DiagSet::Build` with `replace`, so the previous build's problems disappear as soon
//!   as this build reports its first one;
//! - after exit, failed actions from the BEP: their stderr files are parsed precisely when an `fs.read` grant covers
//!   them (`BepModel::action_diagnostics`), and `BepModel::failure_notes` (aborted targets, failed actions without
//!   parsable stderr) become errors on the label's BUILD file at its `name` line; the final set always replaces the
//!   previous one (an empty set clears it).
//!
//! The end is reported like HG's build action: failure → error notification "Build failed: N errors" [Show log]
//! (+ [Retry] after a second remote-cache eviction, exit 39; the first one is retried by the engine core); success →
//! status "Bazel: build OK (12 s)", which `changes::after_tick` reverts to the resting status after 10 s.

use crate::engine::hooks::usable;
use crate::engine::job::{BazelRun, BepRead, CHANNEL_BUILD, Job, JobCx, JobEnd, RunExit, Step, channel_of};
use crate::persist::{keys, names};
use crate::{DiagSet, Effect, Exit, FileDiags, IoError, JobKind, Level, UiAction};
use gd_bazel_cli::{BazelStatus, Cmd, Common, Targets};
use gd_bep::diagnostics::{self, BuildDiag, StreamParser};
use gd_bep::{BepFile, BepModel, BepReader, Payload};
use gd_core::{Severity, paths};
use gd_index::TargetIndex;
use gd_projectview::{Located, ProjectView};
use std::collections::{BTreeMap, BTreeSet};

/// `--tool_tag` value (Appendix A).
pub(crate) const TOOL_TAG: &str = concat!("gleisdreieck:", env!("CARGO_PKG_VERSION"));
/// Status text prefix of a successful build (reverted after [`BUILD_OK_STATUS_MS`] by `changes::after_tick`).
pub(crate) const BUILD_OK_PREFIX: &str = "Bazel: build OK";
/// How long "Build OK" stays in the status item (§4.3).
pub(crate) const BUILD_OK_STATUS_MS: u64 = 10_000;
/// Diagnostics kept per build (bounded memory and effect size for pathological output).
const MAX_DIAGS: usize = 5_000;
/// At most this many action stderr files are read after a build (each read is ≤ 16 MiB).
const MAX_STDERR_FILES: usize = 64;
/// Total action stderr text read after a build; beyond it the stream parser's diagnostics are used.
const MAX_STDERR_BYTES: u64 = 8 << 20;
/// Captured stdout of the `bazel info` step.
const MAX_INFO_STDOUT: usize = 1 << 20;
/// First `ERROR:` lines kept for the failure notification.
const MAX_ERROR_LINES: usize = 3;
/// Project-view candidates (HG `ProjectViewFileLocalizer`), probed when this session has not loaded the view yet.
const VIEW_CANDIDATES: [&str; 4] =
    [".bazelproject", "projectview.bazelproject", gd_projectview::DEFAULT_PATH, "tools/intellij/.managed.bazelproject"];

// ---- shared helpers (also used by `changes` and `model_write`) --------------------------------------------------

/// The package prefix of a project root below the workspace root: `""` (same directory or unknown) or `"sub/"`.
/// macOS `/private/{tmp,var,etc}` aliases are treated as equal.
pub(crate) fn package_prefix(workspace: Option<&str>, root: &str) -> String {
    let unalias = |p: &str| {
        let n = paths::normalize(p);
        match n.strip_prefix("/private/") {
            Some(rest) if rest.starts_with("tmp") || rest.starts_with("var") || rest.starts_with("etc") => {
                format!("/{rest}")
            }
            _ => n,
        }
    };
    let Some(ws) = workspace.map(unalias).filter(|w| !w.is_empty() && w != ".") else { return String::new() };
    let root = unalias(root);
    match paths::strip_root(&ws, &root) {
        Some(rel) if !rel.is_empty() => format!("{rel}/"),
        _ => String::new(),
    }
}

/// The project view of this session, or (when no sync loaded it yet) the located file loaded read-only — nothing
/// is created here (S1 of the sync does that). `None` when there is no view file.
pub(crate) fn current_view(cx: &mut JobCx<'_>) -> Option<ProjectView> {
    if let Some(v) = &cx.state.view {
        return Some(v.view.clone());
    }
    let loaded = load_view(cx.io, cx.root, cx.h, cx.settings)?;
    let view = loaded.view.clone();
    cx.state.view = Some(loaded);
    Some(view)
}

/// Locates and loads the project view read-only (setting `projectViewFile`, else the stored override, else the
/// HG candidates); `None` when no view file exists (nothing is created).
pub(crate) fn load_view(
    io: &mut dyn crate::HostIo,
    root: &str,
    h: &str,
    settings: &crate::Settings,
) -> Option<gd_projectview::LoadedView> {
    let setting = settings.project_view_file.trim().to_string();
    let override_path = if setting.is_empty() {
        io.storage_get(&keys::pv(h)).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    } else {
        Some(setting)
    };
    let mut exists: BTreeMap<String, bool> = BTreeMap::new();
    for c in override_path.iter().map(String::as_str).chain(VIEW_CANDIDATES) {
        let n = paths::normalize(c);
        let e = matches!(io.project_exists(root, &n), Ok(true));
        exists.insert(n, e);
    }
    let exists_fn = |p: &str| exists.get(&paths::normalize(p)).copied().unwrap_or(false);
    let mut read = |p: &str| io.read_project_file(root, &paths::normalize(p)).ok();
    match gd_projectview::locate(override_path.as_deref(), &exists_fn, &mut read) {
        Located::Existing(main) => Some(gd_projectview::load(&paths::normalize(&main), &mut read)),
        Located::CreateDefault { .. } => None,
    }
}

/// `(abs BUILD file, 1-based line)` of a label: its own query location, else the BUILD file of its package at line 1.
pub(crate) fn build_location(index: &TargetIndex, workspace: &str, label: &str) -> Option<(String, u32)> {
    if let Some(t) = index.get(label)
        && let Some(b) = &t.build_file
    {
        return Some((paths::join(workspace, b), t.build_line.unwrap_or(1)));
    }
    let display = gd_index::display_label(label);
    let pkg = display.strip_prefix("//")?.split_once(':').map_or("", |(p, _)| p);
    index.package(pkg).into_iter().find_map(|t| t.build_file.as_ref()).map(|b| (paths::join(workspace, b), 1))
}

/// BUILD files read to place failure notes on the `name` line (per build).
const MAX_NAME_LINE_FILES: usize = 32;
/// Lines after the rule call searched for its `name` attribute.
const NAME_LINE_WINDOW: usize = 64;

/// The 1-based line of `name = "<name>"` of a target in a BUILD file under the project root (§4.3: failure notes go
/// on the label's BUILD file at its `name` line). `known_call` = the rule call's line from the query location: the
/// attribute is searched in the next [`NAME_LINE_WINDOW`] lines; without it (package fallback) the whole file is
/// searched. Falls back to `fallback` when the file is unreadable (outside the project root) or the name is not found
/// (macro-generated targets).
fn name_line(
    io: &mut dyn crate::HostIo,
    root: &str,
    texts: &mut BTreeMap<String, Option<String>>,
    abs_build: &str,
    label: &str,
    known_call: bool,
    fallback: u32,
) -> u32 {
    let display = gd_index::display_label(label);
    let name = match display.rsplit_once(':') {
        Some((_, n)) => n.to_string(),
        None => display.rsplit('/').next().unwrap_or_default().to_string(),
    };
    if name.is_empty() {
        return fallback;
    }
    if !texts.contains_key(abs_build) {
        if texts.len() >= MAX_NAME_LINE_FILES {
            return fallback;
        }
        let text = paths::strip_root(root, abs_build)
            .filter(|rel| !rel.is_empty())
            .and_then(|rel| io.read_project_file(root, &paths::normalize(rel)).ok());
        texts.insert(abs_build.to_string(), text);
    }
    let Some(Some(text)) = texts.get(abs_build) else { return fallback };
    let start = if known_call { usize::try_from(fallback.saturating_sub(1)).unwrap_or(0) } else { 0 };
    let window = if known_call { NAME_LINE_WINDOW } else { usize::MAX };
    // `name = "x"` anywhere in the line (also `rule(name = "x", …)` on one line), not `rule_name = …`.
    let is_name_attr = |line: &str| {
        line.match_indices("name").any(|(i, _)| {
            let before = line.get(..i).unwrap_or_default();
            let word_start = before.chars().next_back().is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            let after = line.get(i + 4..).unwrap_or_default();
            let Some(rest) = after.trim_start().strip_prefix('=') else { return false };
            let rest = rest.trim_start();
            word_start
                && ['"', '\''].iter().any(|q| {
                    rest.strip_prefix(*q).and_then(|r| r.strip_prefix(name.as_str())).is_some_and(|r| r.starts_with(*q))
                })
        })
    };
    text.lines()
        .enumerate()
        .skip(start)
        .take(window)
        .find(|(_, l)| is_name_attr(l))
        .and_then(|(i, _)| u32::try_from(i + 1).ok())
        .unwrap_or(fallback)
}

/// Groups diagnostics per file (sorted by path; diagnostics in input order).
pub(crate) fn group(diags: &[BuildDiag]) -> Vec<FileDiags> {
    let mut by: BTreeMap<String, Vec<BuildDiag>> = BTreeMap::new();
    for d in diags {
        by.entry(d.path.clone()).or_default().push(d.clone());
    }
    by.into_iter().map(|(path, diags)| FileDiags { path, diags }).collect()
}

/// Number of error-severity diagnostics.
fn errors_in(diags: &[BuildDiag]) -> usize {
    diags.iter().filter(|d| d.severity == Severity::Error).count()
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

/// `(workspace root, execution root)` for path mapping: `bazel info` of this session, else the project root.
fn roots_for_paths(cx: &JobCx<'_>) -> (String, String) {
    match &cx.state.info {
        Some(i) => (i.workspace.clone(), i.execution_root.clone()),
        None => (cx.state.workspace_root.clone().unwrap_or_else(|| cx.root.to_string()), String::new()),
    }
}

/// Stream diagnostics of one Bazel process plus the first `ERROR:` lines (for the failure notification).
#[derive(Debug, Default)]
struct StreamDiags {
    parser: Option<StreamParser>,
    diags: Vec<BuildDiag>,
    published: usize,
    carry: String,
    errors: Vec<String>,
}

impl StreamDiags {
    fn new(ws: &str, exec_root: &str) -> Self {
        Self { parser: Some(StreamParser::new(ws, exec_root)), ..Self::default() }
    }

    fn push(&mut self, new: Vec<BuildDiag>) {
        let room = MAX_DIAGS.saturating_sub(self.diags.len());
        self.diags.extend(new.into_iter().take(room));
    }

    fn feed(&mut self, stderr: &str) {
        if let Some(p) = self.parser.as_mut() {
            let new = p.feed(stderr);
            self.push(new);
        }
        self.carry.push_str(stderr);
        let mut rest = std::mem::take(&mut self.carry);
        let tail = rest.rfind('\n').map_or(0, |i| i + 1);
        let keep = rest.split_off(tail);
        self.scan_errors(&rest);
        self.carry = if keep.len() > 64 << 10 { String::new() } else { keep };
    }

    fn scan_errors(&mut self, text: &str) {
        for line in text.lines() {
            if self.errors.len() >= MAX_ERROR_LINES {
                return;
            }
            let plain = gd_core::strip_ansi(line);
            let plain = plain.trim();
            let msg = plain.strip_prefix("ERROR:").or_else(|| {
                // "(12:34:56) ERROR: …" with --show_timestamps.
                plain.strip_prefix('(').and_then(|r| r.split_once(") ERROR:")).map(|(_, m)| m)
            });
            if let Some(m) = msg.map(str::trim).filter(|m| !m.is_empty()) {
                self.errors.push(m.chars().take(300).collect());
            }
        }
    }

    /// Flushes the parser at process exit.
    fn finish(&mut self) {
        if let Some(p) = self.parser.as_mut() {
            let new = p.finish();
            self.push(new);
        }
        let rest = std::mem::take(&mut self.carry);
        self.scan_errors(&rest);
    }

    /// Publishes the whole set when it grew since the last publication.
    fn publish_if_new(&mut self, cx: &mut JobCx<'_>) {
        if self.diags.len() > self.published {
            self.published = self.diags.len();
            let mut all = self.diags.clone();
            diagnostics::dedup(&mut all);
            publish(cx, &all);
        }
    }
}

/// Replaces the root's `DiagSet::Build` with `diags`.
fn publish(cx: &mut JobCx<'_>, diags: &[BuildDiag]) {
    let root = cx.root.to_string();
    cx.emit(Effect::Diagnostics { root, set: DiagSet::Build, files: group(diags), replace: true });
}

/// BEP of a build, decoded event by event as the file grows.
#[derive(Debug, Default)]
struct BepAcc {
    reader: BepReader,
    model: BepModel,
    too_large: bool,
    unreadable: Option<String>,
}

impl BepAcc {
    fn on_bep(&mut self, bep: BepRead<'_>) {
        match bep {
            BepRead::Text { text, .. } => {
                for e in self.reader.feed_full_text(text) {
                    self.model.apply(&e);
                }
            }
            BepRead::TooLarge { .. } => self.too_large = true,
            BepRead::Unreadable(e) => self.unreadable = Some(e.to_string()),
        }
    }
}

fn file_key(f: &BepFile) -> String {
    format!("{}\u{0}{}\u{0}{}", f.uri.as_deref().unwrap_or_default(), f.path_prefix.join("/"), f.name)
}

/// The final diagnostics of a build (see the module docs) and the failure notes that have no BUILD location.
pub(crate) fn final_diagnostics(
    io: &mut dyn crate::HostIo,
    root: &str,
    model: &BepModel,
    workspace: &str,
    exec_root: &str,
    index: &TargetIndex,
    mut stream: Vec<BuildDiag>,
) -> (Vec<BuildDiag>, Vec<String>) {
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    // Labels of failed actions whose stderr file could not be read (no grant, too much text).
    let mut unread: BTreeSet<String> = BTreeSet::new();
    let mut budget = MAX_STDERR_BYTES;
    for (i, p) in model.failed_actions().into_iter().enumerate() {
        let Payload::ActionCompleted { stderr: Some(f), label, .. } = p else { continue };
        if f.inline.is_some() {
            continue;
        }
        let mut read = None;
        if i < MAX_STDERR_FILES
            && let Some(path) = gd_bep::file_path(f, exec_root)
        {
            match io.stat_external(&path) {
                Ok(Some(n)) if n > budget => budget = 0,
                Err(IoError::Denied(_)) => {}
                _ => read = io.read_external(&path).ok(),
            }
        }
        match read {
            Some(t) => {
                budget = budget.saturating_sub(u64::try_from(t.len()).unwrap_or(u64::MAX));
                texts.insert(file_key(f), t);
            }
            None => {
                unread.insert(label.clone().unwrap_or_default());
            }
        }
    }
    let read = |f: &BepFile| texts.get(&file_key(f)).cloned();
    let precise = model.action_diagnostics(&read, workspace, exec_root);
    // Precise per-action messages first; stream messages at other places (Bazel's own `ERROR:` lines, actions whose
    // stderr could not be read) after them.
    let at: BTreeSet<(String, u32)> = precise.iter().map(|d| (d.path.clone(), d.line)).collect();
    diagnostics::dedup(&mut stream);
    let mut out = precise;
    out.extend(stream.into_iter().filter(|d| !at.contains(&(d.path.clone(), d.line))));
    // Without the action's stderr the stream is relied upon (§4.3): when it found problems, a failed action whose
    // stderr was not readable adds no "action failure" note (Bazel's `ERROR: <BUILD>:<line>: … failed` line already
    // marks the target).
    let rely_on_stream = !out.is_empty();
    let mut unplaced = Vec::new();
    let mut build_texts: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (label, msg) in model.failure_notes_with(&read) {
        if rely_on_stream
            && let Some(l) = &label
            && unread.contains(l)
            && msg.starts_with(&format!("{l}: action failure for "))
        {
            continue;
        }
        match label.as_deref().and_then(|l| build_location(index, workspace, l).map(|at| (l, at))) {
            Some((l, (path, line))) => {
                let known_call = index.get(l).is_some_and(|t| t.build_file.is_some() && t.build_line.is_some());
                let line = name_line(io, root, &mut build_texts, &path, l, known_call, line);
                out.push(BuildDiag { path, line, column: None, severity: Severity::Error, message: msg, label })
            }
            None => unplaced.push(msg),
        }
    }
    diagnostics::dedup(&mut out);
    out.truncate(MAX_DIAGS);
    (out, unplaced)
}

// ---- Request::Build ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Start,
    Info,
    Build,
    Done,
}

/// `Request::Build` (§4.3).
#[derive(Debug)]
pub(crate) struct BuildJob {
    patterns: Vec<String>,
    title: String,
    phase: Phase,
    info_stdout: String,
    stream: StreamDiags,
    bep: BepAcc,
    exit: Option<RunExit>,
}

/// The job of a `Request::Build`; `Err` for an empty pattern list.
pub(crate) fn build_job(patterns: &[String], title: &str) -> Result<Box<dyn Job>, String> {
    let mut ps: Vec<String> = Vec::new();
    for p in patterns.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        if !ps.iter().any(|q| q == p) {
            ps.push(p.to_string());
        }
    }
    if !ps.iter().any(|p| !p.starts_with('-')) {
        return Err("no target to build".into());
    }
    let title = if title.trim().is_empty() { format!("Build {}", ps.join(" ")) } else { title.trim().to_string() };
    Ok(Box::new(BuildJob {
        patterns: ps,
        title,
        phase: Phase::Start,
        info_stdout: String::new(),
        stream: StreamDiags::default(),
        bep: BepAcc::default(),
        exit: None,
    }))
}

impl BuildJob {
    fn info_run() -> BazelRun {
        let inv = gd_bazel_cli::info();
        let mut r = BazelRun::new(inv.argv(), Cmd::Info);
        r.stdout_to_channel = false;
        r.channel = CHANNEL_BUILD;
        r.label = "starting".into();
        r
    }

    fn build_run(&mut self, cx: &mut JobCx<'_>) -> Result<BazelRun, String> {
        let view = current_view(cx).unwrap_or_default();
        let common = Common {
            tool_tag: TOOL_TAG.to_string(),
            color: false,
            build_flags: view.build_flags.clone(),
            sync_flags: Vec::new(),
            debug_flags: view.debug_flags.clone(),
            user_flags: cx.settings.extra_flags.clone(),
        };
        let targets_name = names::targets(cx.h);
        let bep_name = cx.next_bep_name();
        let targets_abs = cx.data_path(&targets_name).map_err(|e| format!("no plugin data directory: {e}"))?;
        let bep_abs = cx.data_path(&bep_name).map_err(|e| format!("no plugin data directory: {e}"))?;
        let inv = gd_bazel_cli::build(&common, Targets::PatternFile(targets_abs), &bep_abs, false)
            .map_err(|e| format!("invalid build command: {e:?}"))?;
        let mut r = BazelRun::new(inv.argv(), Cmd::Build);
        r.channel = CHANNEL_BUILD;
        r.label = "building".into();
        r.bep = Some(bep_name);
        let mut file = self.patterns.join("\n");
        file.push('\n');
        r.files.push((targets_name, file));
        let (ws, er) = roots_for_paths(cx);
        self.stream = StreamDiags::new(&ws, &er);
        self.bep = BepAcc::default();
        Ok(r)
    }

    fn info_done(&mut self, cx: &mut JobCx<'_>) {
        let out = std::mem::take(&mut self.info_stdout);
        let ok = self.exit.take().is_some_and(|e| e.status == BazelStatus::Success);
        match gd_bazel_cli::parse_info(&out) {
            Ok(info) if ok => {
                cx.state.workspace_root = Some(info.workspace.clone());
                cx.state.info = Some(info);
            }
            _ => cx.output(
                CHANNEL_BUILD,
                "[gleisdreieck] bazel info failed: diagnostics paths are resolved against the project root\n",
            ),
        }
    }

    fn finish(&mut self, cx: &mut JobCx<'_>) -> Step {
        self.phase = Phase::Done;
        let Some(exit) = self.exit.take() else { return Step::Done(JobEnd::new(false)) };
        self.stream.finish();
        let (ws, er) = roots_for_paths(cx);
        let stream = std::mem::take(&mut self.stream.diags);
        let (diags, unplaced) = final_diagnostics(cx.io, cx.root, &self.bep.model, &ws, &er, &cx.state.index, stream);
        publish(cx, &diags);
        for u in unplaced.iter().take(20) {
            let first = u.lines().next().unwrap_or_default();
            cx.output(CHANNEL_BUILD, &format!("[gleisdreieck] build failure without a BUILD location: {first}\n"));
        }
        if self.bep.too_large {
            cx.output(CHANNEL_BUILD, "[gleisdreieck] build event file over 16 MiB: diagnostics from stderr only\n");
        }
        // BEP `Finished.exit_code` wins over the process status (hirschgarten-sync.md §7.3).
        let status = match (self.bep.model.exit(), exit.exit) {
            (Some((code, _)), Exit::Code(_)) => (cx.hooks.status_of)(Some(code), Cmd::Build),
            _ => exit.status,
        };
        let errors = errors_in(&diags) + unplaced.len();
        let took = crate::engine::fmt_duration(exit.elapsed_ms);
        match status {
            BazelStatus::Success => {
                let warnings = diags.len().saturating_sub(errors_in(&diags));
                let tip = if warnings > 0 {
                    format!("{} finished in {took} with {}", self.title, plural(warnings, "warning"))
                } else {
                    format!("{} finished in {took}", self.title)
                };
                Step::Done(JobEnd { ok: true, status: Some((format!("{BUILD_OK_PREFIX} ({took})"), tip)) })
            }
            BazelStatus::Cancelled => Step::Done(JobEnd {
                ok: false,
                status: Some(("Bazel: cancelled".into(), format!("{} was cancelled", self.title))),
            }),
            s => {
                self.notify_failure(cx, s, errors);
                let tip = format!("{} failed after {took}: {}", self.title, failure_reason(s, errors));
                Step::Done(JobEnd { ok: false, status: Some(("Bazel: build failed".into(), tip)) })
            }
        }
    }

    fn notify_failure(&self, cx: &mut JobCx<'_>, status: BazelStatus, errors: usize) {
        let title =
            if errors > 0 { format!("Build failed: {}", plural(errors, "error")) } else { "Build failed".into() };
        let mut actions = vec![UiAction::new("Show log", "show-log")];
        let mut body = match status {
            BazelStatus::Oom => "Bazel ran out of memory (exit 33). Build fewer targets at a time or give the Bazel \
                                 server more memory (startup option --host_jvm_args=-Xmx…)."
                .to_string(),
            BazelStatus::RemoteCacheEvicted => {
                if self.patterns.len() == 1
                    && let Some(p) = self.patterns.first()
                {
                    actions.push(UiAction {
                        label: "Retry".into(),
                        command: "build-target".into(),
                        arg: Some(p.clone()),
                    });
                }
                "The remote cache evicted outputs this build needed (exit 39), also on the automatic retry.".into()
            }
            BazelStatus::Killed => "The Bazel client was killed.".into(),
            _ if errors > 0 => "The problems are shown in the editor and in the Problems view.".into(),
            s => format!("Bazel ended with {}.", failure_reason(s, errors)),
        };
        if let Some(first) = self.stream.errors.first()
            && !matches!(status, BazelStatus::Oom | BazelStatus::RemoteCacheEvicted)
        {
            body.push_str("\nERROR: ");
            body.push_str(first);
        }
        cx.notify(Level::Error, &title, &body, actions);
    }
}

/// Short reason of a failed status.
fn failure_reason(s: BazelStatus, errors: usize) -> String {
    match s {
        BazelStatus::BuildError if errors > 0 => plural(errors, "error"),
        BazelStatus::BuildError => "build errors (exit 1)".into(),
        BazelStatus::BadCommandLine => "a bad command line (exit 2)".into(),
        BazelStatus::Oom => "out of memory (exit 33)".into(),
        BazelStatus::RemoteCacheEvicted => "remote cache eviction (exit 39)".into(),
        BazelStatus::LockHeld => "the server lock held by another command (exit 9)".into(),
        BazelStatus::Killed => "the client killed".into(),
        BazelStatus::Cancelled => "cancelled (exit 8)".into(),
        other => format!("{other:?}"),
    }
}

impl Job for BuildJob {
    fn kind(&self) -> JobKind {
        JobKind::Build
    }

    fn title(&self) -> String {
        self.title.clone()
    }

    fn step(&mut self, cx: &mut JobCx<'_>) -> Step {
        match self.phase {
            Phase::Start if cx.state.info.is_none() => {
                self.phase = Phase::Info;
                Step::Run(Self::info_run())
            }
            Phase::Start | Phase::Info => {
                if self.phase == Phase::Info {
                    self.info_done(cx);
                }
                self.phase = Phase::Build;
                match self.build_run(cx) {
                    Ok(r) => Step::Run(r),
                    Err(e) => {
                        self.phase = Phase::Done;
                        cx.notify(Level::Error, "Build failed", &e, vec![UiAction::new("Show log", "show-log")]);
                        Step::Done(JobEnd { ok: false, status: Some(("Bazel: build failed".into(), e)) })
                    }
                }
            }
            Phase::Build => self.finish(cx),
            Phase::Done => Step::Done(JobEnd::new(false)),
        }
    }

    fn on_output(&mut self, cx: &mut JobCx<'_>, stdout: &str, stderr: &str) {
        match self.phase {
            Phase::Info => {
                if self.info_stdout.len() + stdout.len() <= MAX_INFO_STDOUT {
                    self.info_stdout.push_str(stdout);
                }
            }
            Phase::Build => {
                self.stream.feed(stderr);
                self.stream.publish_if_new(cx);
            }
            Phase::Start | Phase::Done => {}
        }
    }

    fn on_bep(&mut self, _cx: &mut JobCx<'_>, bep: BepRead<'_>) {
        if self.phase == Phase::Build {
            self.bep.on_bep(bep);
        }
    }

    fn on_exit(&mut self, _cx: &mut JobCx<'_>, exit: &RunExit) {
        self.exit = Some(exit.clone());
    }

    fn on_retry(&mut self, cx: &mut JobCx<'_>) {
        // Exit 39: the same run starts again; its output is parsed from scratch.
        self.info_stdout.clear();
        if self.phase == Phase::Build {
            let (ws, er) = roots_for_paths(cx);
            self.stream = StreamDiags::new(&ws, &er);
            self.bep = BepAcc::default();
        }
    }
}

// ---- Request::Command { diagnostics: true } ---------------------------------------------------------------------

/// The Bazel command of an argv (first argument that is not a startup option).
pub(crate) fn cmd_of(args: &[String]) -> Cmd {
    args.iter().find(|a| !a.starts_with('-')).map_or(Cmd::Other, |c| Cmd::from_word(c))
}

/// `Request::Command` with `diagnostics: true` (§4.4.3 step 4: the `start_run` fallback for `test`/`run`/`build`):
/// argv verbatim, stderr through the stream parser (`DiagSet::Build`, replaced), and a summary notification — exit 3
/// of `test` is "tests failed", 4 "no tests".
#[derive(Debug)]
pub(crate) struct DiagCommandJob {
    args: Vec<String>,
    title: String,
    channel: &'static str,
    cmd: Cmd,
    started: bool,
    stream: StreamDiags,
    exit: Option<RunExit>,
}

/// The job of a `Request::Command { diagnostics: true, .. }`; `Err` for an empty argv.
pub(crate) fn command_job(args: &[String], title: &str, channel: &str) -> Result<Box<dyn Job>, String> {
    if args.is_empty() {
        return Err("empty Bazel command".into());
    }
    Ok(Box::new(DiagCommandJob {
        args: args.to_vec(),
        title: title.to_string(),
        channel: channel_of(channel),
        cmd: cmd_of(args),
        started: false,
        stream: StreamDiags::default(),
        exit: None,
    }))
}

impl DiagCommandJob {
    fn finish(&mut self, cx: &mut JobCx<'_>, exit: RunExit) -> Step {
        self.stream.finish();
        let mut diags = std::mem::take(&mut self.stream.diags);
        diagnostics::dedup(&mut diags);
        publish(cx, &diags);
        let errors = errors_in(&diags);
        let s = exit.status;
        let show_log = || vec![UiAction::new("Show log", "show-log")];
        let tests = matches!(self.cmd, Cmd::Test | Cmd::Coverage);
        match s {
            BazelStatus::Success if tests => {
                cx.notify(Level::Info, &format!("{}: tests passed", self.title), "All tests passed.", Vec::new());
            }
            BazelStatus::TestsFailed => cx.notify(
                Level::Error,
                &format!("{}: tests failed", self.title),
                &format!("Some tests failed; see the \"{}\" output.", self.channel),
                show_log(),
            ),
            BazelStatus::NoTests => cx.notify(
                Level::Warning,
                &format!("{}: no tests", self.title),
                "No test targets matched (exit 4).",
                show_log(),
            ),
            BazelStatus::Cancelled | BazelStatus::Success | BazelStatus::QueryPartial => {}
            BazelStatus::BuildError if errors > 0 => cx.notify(
                Level::Error,
                &format!("Build failed: {}", plural(errors, "error")),
                &format!("{} did not build; the problems are shown in the editor.", self.title),
                show_log(),
            ),
            other => {
                let mut body = format!("Bazel ended with {}.", failure_reason(other, errors));
                if let Some(first) = self.stream.errors.first() {
                    body.push_str("\nERROR: ");
                    body.push_str(first);
                }
                cx.notify(Level::Error, &format!("{} failed", self.title), &body, show_log());
            }
        }
        Step::Done(JobEnd::new(usable(s)))
    }
}

impl Job for DiagCommandJob {
    fn kind(&self) -> JobKind {
        JobKind::Command
    }

    fn title(&self) -> String {
        self.title.clone()
    }

    fn step(&mut self, cx: &mut JobCx<'_>) -> Step {
        if let Some(exit) = self.exit.take() {
            return self.finish(cx, exit);
        }
        if self.started {
            return Step::Done(JobEnd::new(false));
        }
        self.started = true;
        let (ws, er) = roots_for_paths(cx);
        self.stream = StreamDiags::new(&ws, &er);
        let mut run = BazelRun::new(self.args.clone(), self.cmd);
        run.channel = self.channel;
        Step::Run(run)
    }

    fn on_output(&mut self, cx: &mut JobCx<'_>, _stdout: &str, stderr: &str) {
        self.stream.feed(stderr);
        self.stream.publish_if_new(cx);
    }

    fn on_exit(&mut self, _cx: &mut JobCx<'_>, exit: &RunExit) {
        self.exit = Some(exit.clone());
    }

    fn on_retry(&mut self, cx: &mut JobCx<'_>) {
        let (ws, er) = roots_for_paths(cx);
        self.stream = StreamDiags::new(&ws, &er);
    }
}

#[cfg(test)]
pub(crate) mod testkit;
#[cfg(test)]
mod tests;
