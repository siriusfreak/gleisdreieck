//! File-change classification and the automatic partial sync (docs/DESIGN.md §4.2.4–§4.2.5; WP11c), plus the idle
//! bookkeeping of a root that needs a timer without a running job ("Build OK" revert, run-configuration refresh).
//!
//! | Changed (project paths, mapped into the workspace with the package prefix) | Effect |
//! |---|---|
//! | `MODULE.bazel(.lock)`, `*.MODULE.bazel`, `WORKSPACE*`, `REPO.bazel`, `.bazelrc`/`*.bazelrc`, `.bazelversion`, `.bazeliskrc`, `.bazelignore`, project-view files (incl. imports) | status **out of date**; `autoSync ≠ off` → notification "Bazel configuration changed" [Sync] (never automatic) |
//! | `BUILD`, `BUILD.bazel` | `autoSync = partial`: partial sync of `//<pkg>:all`, debounced 2 s after the last change and coalesced (a deleted BUILD file only marks out of date: the package is gone); `notify`: status out of date (the plugin shows the view badge); **ignored** while a full sync is between S3 and S9 |
//! | `*.bzl` | out of date (full sync needed; `rbuildfiles` scoping is Later) |
//! | under `<prefix>.bazelbsp/`, `bazel-*`, or content hash equal to our last write | ignored |
//! | other files not covered by the index | `FileNotes` when `unsyncedFileNotes` |
//!
//! Classification is `gd_sync::scope::file_kind` / `classify` (the port of HG `SyncFileClassifier`). Out-of-date
//! marks that arrive while a sync of the root is queued or running are deferred until the root is idle (the sync
//! would otherwise overwrite them with "synced"); they are applied by [`after_tick`].

use crate::build::{BUILD_OK_PREFIX, BUILD_OK_STATUS_MS, package_prefix};
use crate::engine::job::{ProjectUi, push_status};
use crate::engine::resting_status;
use crate::persist::Meta;
use crate::{Effect, HostIo, Level, ProjectState, Request, Settings, SyncStatus, UiAction};
use gd_core::paths;
use gd_sync::scope::{self, ChangeClass, FileKind};
use std::collections::BTreeSet;

/// Debounce of the automatic partial sync after the last BUILD change (§4.2.4).
pub(crate) const DEBOUNCE_MS: u64 = 2_000;
/// The host's minimum timer.
const MIN_TICK_MS: u64 = 250;
/// Changed paths examined per call (the rest only counts for "out of date").
const MAX_PATHS: usize = 2_000;
/// Source files probed for `FileNotes` per call.
const MAX_NOTES: usize = 100;

/// Per-root change state (kept by the engine in its project record).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Watch {
    /// Patterns of the pending automatic partial sync (`//pkg:all`).
    pending: BTreeSet<String>,
    /// When the pending partial sync starts (`now_ms` of the last BUILD change + [`DEBOUNCE_MS`]).
    due_ms: Option<u64>,
    /// Out-of-date mark waiting for the running sync to end: `Some(notify)`.
    deferred: Option<bool>,
    /// The session's `bazel info` must be re-run (Bazel version, startup options or workspace files changed); applied
    /// when the root is idle (running jobs use it).
    info_stale: bool,
    /// When the "Build OK" status goes back to the resting status.
    ok_until: Option<u64>,
    /// [`crate::runconfigs::settings_fingerprint`] of the last idle tick.
    rc_fingerprint: Option<u64>,
}

/// What the engine knows about the root when changes arrive (borrowed parts of its project record).
pub(crate) struct ChangeCx<'a> {
    /// Host access.
    pub io: &'a mut dyn HostIo,
    /// Project root.
    pub root: &'a str,
    /// Settings of the root.
    pub settings: &'a Settings,
    /// Project data.
    pub state: &'a mut ProjectState,
    /// Meta (for `written` hashes).
    pub meta: &'a Meta,
    /// Status de-duplication.
    pub ui: &'a mut ProjectUi,
    /// This module's state.
    pub watch: &'a mut Watch,
    /// A job runs or is queued.
    pub busy: bool,
    /// A sync job runs or is queued.
    pub sync_pending: bool,
    /// A full sync is between S3 and S9 (`SyncSession::in_build_window`).
    pub in_build_window: bool,
}

/// The classified changes of one call.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Classified {
    /// Configuration or project-view files (workspace-relative): full sync, with notification.
    pub config: Vec<String>,
    /// `.bzl` files: full sync, no notification.
    pub starlark: Vec<String>,
    /// Partial-sync patterns of changed BUILD files (`//pkg:all`).
    pub build_patterns: Vec<String>,
    /// Deleted BUILD files (workspace-relative): a partial sync of a package that no longer exists fails and cannot
    /// remove its targets (§4.2.4), so they only mark the project out of date.
    pub removed_builds: Vec<String>,
    /// Other files (absolute).
    pub sources: Vec<String>,
    /// A file that can change `bazel info` changed (`MODULE.bazel`, `WORKSPACE*`, `.bazelversion`, `.bazeliskrc`,
    /// `*.bazelrc`): syncs and builds reuse the session's info until it is cleared (§4.2.4).
    pub info_stale: bool,
}

impl Classified {
    fn is_empty(&self) -> bool {
        self.config.is_empty()
            && self.starlark.is_empty()
            && self.build_patterns.is_empty()
            && self.removed_builds.is_empty()
            && self.sources.is_empty()
    }
}

/// Classifies absolute paths of a root (`prefix` = package prefix of the root in its workspace; `view_files` = the
/// project-relative files of the loaded project view, main file and imports). Paths outside the root, our own files
/// (`.bazelbsp/`, `bazel-*`) and files whose content equals our last write are dropped — except project-view files:
/// the default view lives at `.bazelbsp/.bazelproject` and imports need not end in `.bazelproject`.
pub(crate) fn classify(
    io: &mut dyn HostIo,
    root: &str,
    prefix: &str,
    meta: &Meta,
    view_files: &[String],
    abs: &[String],
) -> Classified {
    let mut out = Classified::default();
    let mut builds: BTreeSet<String> = BTreeSet::new();
    for a in abs.iter().take(MAX_PATHS) {
        let Some(rel) = paths::strip_root(root, a).map(paths::normalize) else { continue };
        if rel.is_empty() || rel == "." {
            continue;
        }
        if let Some(h) = meta.written.get(&rel)
            && let Ok(text) = io.read_project_file(root, &rel)
            && crate::model_write::content_hash(&text) == *h
        {
            continue;
        }
        if !a.ends_with('/') && is_view_file(&rel, view_files) {
            if !is_untouched_default_view(io, root, &rel) {
                out.config.push(format!("{prefix}{rel}"));
            }
            continue;
        }
        // A trailing `/` marks a directory for `file_kind`.
        let slash = if a.ends_with('/') { "/" } else { "" };
        let ws_rel = format!("{prefix}{rel}{slash}");
        match scope::file_kind(&ws_rel) {
            FileKind::Ignored | FileKind::Directory => {}
            // `.bazelbsp` below the project root is ignored by `file_kind` (any segment).
            FileKind::Config | FileKind::ProjectView => {
                out.info_stale |= changes_info(&ws_rel);
                out.config.push(ws_rel);
            }
            FileKind::Starlark => out.starlark.push(ws_rel),
            FileKind::Build if matches!(io.project_exists(root, &rel), Ok(false)) => out.removed_builds.push(ws_rel),
            FileKind::Build => {
                if let ChangeClass::Patterns(ps) = scope::classify(std::slice::from_ref(&ws_rel), &|_| None) {
                    builds.extend(ps);
                }
            }
            FileKind::Source => out.sources.push(a.clone()),
        }
    }
    out.build_patterns = builds.into_iter().collect();
    out
}

/// A project-view file (project-relative): one the loaded view read, or any `*.bazelproject` outside `bazel-*`.
fn is_view_file(rel: &str, view_files: &[String]) -> bool {
    if rel.split('/').next().is_some_and(|first| first.starts_with("bazel-")) {
        return false;
    }
    view_files.iter().any(|f| paths::normalize(f) == rel) || paths::file_name(rel).ends_with(".bazelproject")
}

/// The default view (`.bazelbsp/.bazelproject`) still has exactly the text the sync creates (S1, `locate`): its
/// creation by the sync is not a user change.
fn is_untouched_default_view(io: &mut dyn HostIo, root: &str, rel: &str) -> bool {
    if rel != gd_projectview::DEFAULT_PATH {
        return false;
    }
    let Ok(current) = io.read_project_file(root, rel) else { return false };
    let mut read = |p: &str| io.read_project_file(root, &paths::normalize(p)).ok();
    match gd_projectview::locate(None, &|_| false, &mut read) {
        gd_projectview::Located::CreateDefault { contents, .. } => contents == current,
        gd_projectview::Located::Existing(_) => false,
    }
}

/// Workspace files whose change can change `bazel info` (release, output base, semantics).
fn changes_info(ws_rel: &str) -> bool {
    const ROOT_FILES: [&str; 6] =
        ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod", ".bazelversion", ".bazeliskrc"];
    ROOT_FILES.contains(&ws_rel) || paths::file_name(ws_rel).ends_with(".bazelrc")
}

/// Forgets the session's `bazel info` when the root is idle, else at the next idle tick.
fn invalidate_info(cx: &mut ChangeCx<'_>) {
    if cx.busy {
        cx.watch.info_stale = true;
    } else {
        cx.watch.info_stale = false;
        cx.state.info = None;
    }
}

/// Marks the project out of date now, or after the running sync (`sync_pending`). Only a synced project can be out
/// of date; a never-synced or failed one keeps its status. `notify` → "Bazel configuration changed" [Sync].
fn out_of_date(cx: &mut ChangeCx<'_>, notify: bool, out: &mut Vec<Effect>) {
    if cx.sync_pending {
        cx.watch.deferred = Some(cx.watch.deferred.unwrap_or(false) || notify);
        return;
    }
    apply_out_of_date(cx.io, cx.root, cx.state, cx.ui, cx.busy, notify, out);
}

fn apply_out_of_date(
    io: &mut dyn HostIo,
    root: &str,
    state: &mut ProjectState,
    ui: &mut ProjectUi,
    busy: bool,
    notify: bool,
    out: &mut Vec<Effect>,
) {
    if !matches!(state.status, SyncStatus::Synced { .. } | SyncStatus::OutOfDate) {
        return;
    }
    state.status = SyncStatus::OutOfDate;
    if !busy {
        let (text, tooltip) = resting_status(state, io.now_ms());
        push_status(ui, out, root, &text, &tooltip);
    }
    if notify {
        out.push(crate::engine::job::notify(
            root,
            Level::Info,
            "Bazel configuration changed",
            "Bazel configuration or project-view files changed. Sync to update targets and language-server files.",
            vec![UiAction::new("Sync", "sync")],
        ));
    }
}

/// `files-changed` for one root (§4.2.5). Returns the next tick the root needs (debounce), if any.
pub(crate) fn files_changed(cx: &mut ChangeCx<'_>, abs: &[String], out: &mut Vec<Effect>) -> Option<u32> {
    let prefix = package_prefix(cx.state.workspace_root.as_deref(), cx.root);
    let mut view_files: Vec<String> = cx.state.view.as_ref().map(|v| v.files.clone()).unwrap_or_default();
    let setting = cx.settings.project_view_file.trim();
    if !setting.is_empty() {
        view_files.push(paths::normalize(setting));
    }
    let c = classify(cx.io, cx.root, &prefix, cx.meta, &view_files, abs);
    if c.is_empty() {
        return None;
    }
    if c.info_stale {
        invalidate_info(cx);
    }
    let auto = cx.settings.auto_sync.as_str();
    if !c.config.is_empty() {
        out_of_date(cx, auto != "off", out);
    } else if !c.starlark.is_empty() || (!c.removed_builds.is_empty() && auto != "off" && !cx.in_build_window) {
        out_of_date(cx, false, out);
    }
    let mut next = None;
    // BUILD files: ignored while a full sync is between S3 and S9 (gazelle rewrites them; that sync covers them),
    // and when a full sync is needed anyway.
    if !c.build_patterns.is_empty() && !cx.in_build_window && c.config.is_empty() && c.starlark.is_empty() {
        match auto {
            "partial" if cx.state.status != SyncStatus::NeverSynced => {
                cx.watch.pending.extend(c.build_patterns.iter().cloned());
                let now = cx.io.now_ms();
                cx.watch.due_ms = Some(now.saturating_add(DEBOUNCE_MS));
                next = Some(DEBOUNCE_MS);
            }
            "partial" | "notify" => out_of_date(cx, false, out),
            _ => {}
        }
    }
    if cx.settings.file_notes && !c.sources.is_empty() {
        let unsynced = unsynced_sources(cx.io, cx.root, &prefix, cx.state, &c.sources);
        if !unsynced.is_empty() {
            out.push(Effect::FileNotes { root: cx.root.to_string(), unsynced });
        }
    }
    next.map(|ms| u32::try_from(ms).unwrap_or(u32::MAX))
}

/// Existing source files no target of the index covers (only for a synced project with targets).
fn unsynced_sources(
    io: &mut dyn HostIo,
    root: &str,
    prefix: &str,
    state: &ProjectState,
    sources: &[String],
) -> Vec<String> {
    if state.index.targets.is_empty() || !matches!(state.status, SyncStatus::Synced { .. } | SyncStatus::OutOfDate) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for abs in sources.iter().take(MAX_NOTES) {
        let Some(rel) = paths::strip_root(root, abs).map(paths::normalize) else { continue };
        if rel.split('/').any(|s| s.starts_with('.')) {
            continue;
        }
        let ws_rel = format!("{prefix}{rel}");
        if !state.index.targets_for_file(&ws_rel).is_empty() {
            continue;
        }
        if matches!(io.project_exists(root, &rel), Ok(true)) {
            out.push(abs.clone());
        }
    }
    out
}

/// The automatic partial sync whose debounce has expired (taken from the pending set), if any.
pub(crate) fn due_request(watch: &mut Watch, now: u64, s: &Settings) -> Option<Request> {
    let due = watch.due_ms?;
    if now < due || watch.pending.is_empty() {
        return None;
    }
    watch.due_ms = None;
    let patterns: Vec<String> = std::mem::take(&mut watch.pending).into_iter().collect();
    Some(Request::SyncPatterns { patterns, build: s.build_on_sync })
}

/// Idle bookkeeping after a tick: deferred out-of-date marks, the "Build OK" revert, the run-configuration refresh
/// on changed settings, and the next tick these need (merged into `next`).
pub(crate) fn after_tick(cx: &mut ChangeCx<'_>, next: Option<u32>, out: &mut Vec<Effect>) -> Option<u32> {
    let now = cx.io.now_ms();
    let mut wants: Vec<u64> = Vec::new();
    if !cx.sync_pending
        && let Some(notify) = cx.watch.deferred.take()
    {
        apply_out_of_date(cx.io, cx.root, cx.state, cx.ui, cx.busy, notify, out);
    }
    if cx.watch.info_stale && !cx.busy {
        invalidate_info(cx);
    }
    // "Build OK (12 s)" for 10 s (§4.3), then the resting status.
    let ok_shown = cx.ui.last_status.as_ref().is_some_and(|(t, _)| t.starts_with(BUILD_OK_PREFIX));
    if !ok_shown || cx.busy {
        cx.watch.ok_until = None;
    } else {
        let until = *cx.watch.ok_until.get_or_insert(now.saturating_add(BUILD_OK_STATUS_MS));
        if now >= until {
            cx.watch.ok_until = None;
            let (text, tooltip) = resting_status(cx.state, now);
            push_status(cx.ui, out, cx.root, &text, &tooltip);
        } else {
            wants.push(until - now);
        }
    }
    if let Some(due) = cx.watch.due_ms {
        wants.push(due.saturating_sub(now));
    }
    if !cx.busy {
        let fp = crate::runconfigs::settings_fingerprint(cx.settings);
        if cx.watch.rc_fingerprint.is_some_and(|old| old != fp) {
            match crate::runconfigs::refresh(cx.io, cx.root, cx.settings, cx.state, cx.meta) {
                Ok(true) => out.push(Effect::RunConfigsChanged { root: cx.root.to_string() }),
                Ok(false) => {}
                Err(e) => out.push(Effect::Output {
                    channel: crate::engine::job::CHANNEL_BAZEL,
                    text: format!("[gleisdreieck] {e}\n"),
                }),
            }
        }
        cx.watch.rc_fingerprint = Some(fp);
    }
    let mine = wants.into_iter().min().map(|ms| u32::try_from(ms.max(MIN_TICK_MS)).unwrap_or(u32::MAX));
    match (next, mine) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests;
