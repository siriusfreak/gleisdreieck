//! Applies `gd_engine::Effect`s: notifications, window status items, badge, output, diagnostics, views, file notes
//! (docs/DESIGN.md §3.1, §4.10; 13c). Window-only APIs are used only in window-bound calls (§3.4).
//!
//! | Effect | Window-bound call of its root | Other calls |
//! |---|---|---|
//! | `Notify` | `host::notify_with_actions` (≤ 3 actions) | `Project::notify` for that root's window; without a root `notify_with_actions` |
//! | `Status` | `ui::status::show_status` (item `bazel` + menu + view badge) | kept in `ProjectUi.status`, shown at the root's next window-bound call |
//! | `Output` | `host::output_append` | same |
//! | `Diagnostics` | `host::publish_diagnostics`; the `Sync` and `Build` sets of a root are merged per file | same |
//! | `IndexChanged` | BUILD index gets the index's packages; `refresh_view("targets")`; covered file notes dropped | same |
//! | `RunConfigsChanged` | nothing to do: the host re-asks the export itself (verify-run-test-ui C5) | same |
//! | `FileNotes` | project-tree note "not in Bazel sync" on each file | same |
//! | `JobFinished` | `refresh_view("targets")`; after a successful sync/model write with `lsp:jdtls`, the `.classpath` nudge | same |
//!
//! Published diagnostics are tracked per (root, set) in `Gleisdreieck::published` (paths) and here (contents, to merge
//! the two sets of a file); a set is replaced as a whole and cleared by publishing empty lists (§4.10).

use crate::state::Gleisdreieck;
use gd_engine::{DiagSet, Effect, FileDiags, JobKind, Level, UiAction};
use openidea_plugin::{Diagnostic, Invocation, LogLevel, NotificationAction, NotificationLevel, Position, Range, host};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// Tree-note set of unsynced files.
pub const NOTE_SET: &str = "bazel-unsynced";
/// Note text (≤ 200 characters, one line).
pub const NOTE_TEXT: &str = "not in Bazel sync";
/// Note tooltip.
pub const NOTE_TOOLTIP: &str = "No Bazel target of the last sync contains this file. Sync to include it.";
/// The host's limit of actions per notification.
const MAX_ACTIONS: usize = 3;
/// `source` of published Bazel diagnostics.
const DIAG_SOURCE: &str = "bazel";
/// Notes kept per root.
const MAX_NOTES: usize = 2_000;

/// Published diagnostic contents per (root, set) and path; unsynced-file notes per root.
#[derive(Default)]
struct Published {
    diags: BTreeMap<(String, u8), BTreeMap<String, Vec<Diagnostic>>>,
    notes: BTreeMap<String, BTreeSet<String>>,
}

thread_local! {
    static PUBLISHED: RefCell<Published> = RefCell::new(Published::default());
}

fn with<R>(f: impl FnOnce(&mut Published) -> R) -> R {
    PUBLISHED.with(|s| f(&mut s.borrow_mut()))
}

/// Key of a diagnostic set in `Gleisdreieck::published`.
pub fn set_key(set: DiagSet) -> u8 {
    match set {
        DiagSet::Sync => 0,
        DiagSet::Build => 1,
    }
}

/// The root of the window this call serves (`None`: no window, e.g. `activate` or the client-less warm-up timer).
pub fn window_root(ctx: &Invocation) -> Option<String> {
    crate::run::ctx_root(ctx)
}

/// Applies the effects of one engine call for `root`.
pub fn apply(p: &mut Gleisdreieck, root: &str, effects: Vec<gd_engine::Effect>, ctx: &Invocation) {
    if effects.is_empty() {
        return;
    }
    let window = window_root(ctx);
    let bound = |r: &str| window.as_deref() == Some(r);
    let mut refresh = false;
    for e in effects {
        match e {
            Effect::Notify { root: r, level, title, body, actions } => {
                notify(r.as_deref(), r.as_deref().is_none_or(bound), level, &title, &body, &actions);
            }
            Effect::Status { root: r, text, tooltip } => {
                if bound(&r) {
                    show_status(p, &r, &text, &tooltip);
                } else if let Some(ui) = p.roots.get_mut(&r) {
                    ui.status = Some((text, tooltip));
                }
            }
            Effect::Output { channel, text } => {
                if let Err(e) = host::output_append(channel, &text) {
                    host::log(LogLevel::Warn, &format!("gleisdreieck: output {channel}: {e}"));
                }
            }
            Effect::Diagnostics { root: r, set, files, replace } => publish(p, &r, set, files, replace),
            Effect::IndexChanged { root: r } => {
                index_changed(p, &r);
                refresh = true;
            }
            Effect::RunConfigsChanged { .. } => {}
            Effect::FileNotes { root: r, unsynced } => add_notes(&r, unsynced),
            Effect::JobFinished { root: r, kind, ok, .. } => {
                refresh = true;
                if ok && matches!(kind, JobKind::Sync | JobKind::PartialSync | JobKind::ModelWrite) {
                    nudge_jdtls(p, &r);
                }
            }
        }
    }
    if refresh {
        host::refresh_view(crate::ui::targets::VIEW);
    }
    let _ = root;
}

/// Shows the `bazel` status item of the invoking window (and the view badge).
pub fn show_status(p: &Gleisdreieck, root: &str, text: &str, tooltip: &str) {
    if let Err(e) = crate::ui::status::show_status(p, root, text, tooltip) {
        host::log(LogLevel::Warn, &format!("gleisdreieck: status item: {e}"));
    }
}

fn level(l: Level) -> NotificationLevel {
    match l {
        Level::Info => NotificationLevel::Info,
        Level::Warning => NotificationLevel::Warning,
        Level::Error => NotificationLevel::Error,
    }
}

/// Shows a notification: in the invoking window when the call is bound to `root` (or there is no root), else in
/// `root`'s window. Invalid actions (more than 3, undeclared command) fall back to a plain notification.
pub fn notify(root: Option<&str>, bound: bool, l: Level, title: &str, body: &str, actions: &[UiAction]) {
    let acts: Vec<NotificationAction> = actions
        .iter()
        .take(MAX_ACTIONS)
        .map(|a| {
            let n = NotificationAction::new(a.label.clone(), a.command.clone());
            match &a.arg {
                Some(arg) => n.argument(arg.clone()),
                None => n,
            }
        })
        .collect();
    let lv = level(l);
    let sent = match root.filter(|_| !bound).and_then(host::project_of) {
        Some(project) => project.notify(lv, title, body, &acts),
        None => host::notify_with_actions(lv, title, body, &acts),
    };
    if let Err(e) = sent {
        host::log(LogLevel::Warn, &format!("gleisdreieck: notification {title:?}: {e}"));
        host::notify(lv, title, body);
    }
}

/// `BuildDiag` (1-based line, 1-based character column) → SDK diagnostic (0-based). Without a column the whole line
/// is marked.
pub fn to_diagnostic(d: &gd_bep::diagnostics::BuildDiag) -> Diagnostic {
    let line = d.line.saturating_sub(1);
    let range = match d.column {
        Some(c) if c > 0 => Range::new(Position::new(line, c - 1), Position::new(line, c)),
        _ => Range::new(Position::new(line, 0), Position::new(line.saturating_add(1), 0)),
    };
    let mut out = Diagnostic::new(range, crate::convert::severity(d.severity), d.message.clone());
    out.source = Some(DIAG_SOURCE.to_string());
    if let Some(l) = &d.label {
        out.code = Some(l.clone());
    }
    out
}

/// Publishes one diagnostic set of a root (`replace`: the set as a whole; else only the files listed).
fn publish(p: &mut Gleisdreieck, root: &str, set: DiagSet, files: Vec<FileDiags>, replace: bool) {
    let key = (root.to_string(), set_key(set));
    let mut incoming: BTreeMap<String, Vec<Diagnostic>> = BTreeMap::new();
    for f in files {
        let path = gd_core::paths::normalize(&f.path);
        incoming.entry(path).or_default().extend(f.diags.iter().map(to_diagnostic));
    }
    let touched: BTreeSet<String> = with(|s| {
        let current = s.diags.entry(key.clone()).or_default();
        let mut touched: BTreeSet<String> = incoming.keys().cloned().collect();
        if replace {
            touched.extend(current.keys().cloned());
            *current = incoming;
        } else {
            for (path, d) in incoming {
                current.insert(path, d);
            }
        }
        current.retain(|_, d| !d.is_empty());
        touched
    });
    for path in &touched {
        let merged: Vec<Diagnostic> =
            with(|s| s.diags.values().filter_map(|m| m.get(path)).flat_map(|d| d.iter().cloned()).collect());
        if let Err(e) = host::publish_diagnostics(path, &merged) {
            host::log(LogLevel::Warn, &format!("gleisdreieck: diagnostics of {path}: {e}"));
        }
    }
    let paths: Vec<String> = with(|s| s.diags.get(&key).map(|m| m.keys().cloned().collect()).unwrap_or_default());
    if paths.is_empty() {
        p.published.remove(&key);
    } else {
        p.published.insert(key, paths);
    }
}

/// Clears every diagnostic and note this plugin published for `root` (project closed).
pub fn clear_root(p: &mut Gleisdreieck, root: &str) {
    for set in [DiagSet::Sync, DiagSet::Build] {
        publish(p, root, set, Vec::new(), true);
    }
    let had_notes = with(|s| s.notes.remove(root).is_some());
    if had_notes {
        republish_notes();
    }
}

/// The diagnostics currently published for a file (all roots and sets merged).
pub fn published_for(path: &str) -> Vec<Diagnostic> {
    with(|s| s.diags.values().filter_map(|m| m.get(path)).flat_map(|d| d.iter().cloned()).collect())
}

fn index_changed(p: &mut Gleisdreieck, root: &str) {
    let ws = crate::run::workspace_root(p, root);
    if let Some(state) = p.engine.project(root) {
        p.build_index.root_mut(root).add_index_packages(&ws, &state.index);
    }
    // Files the new index covers lose their "not in Bazel sync" note.
    let notes = with(|s| s.notes.get(root).cloned()).unwrap_or_default();
    if notes.is_empty() {
        return;
    }
    let index = p.engine.project(root).map(|s| &s.index);
    let keep: BTreeSet<String> = notes
        .into_iter()
        .filter(|abs| {
            let rel = crate::run::ws_rel(p, root, abs).unwrap_or_default();
            index.is_none_or(|i| i.targets_for_file(&rel).is_empty())
        })
        .collect();
    with(|s| s.notes.insert(root.to_string(), keep));
    republish_notes();
}

fn add_notes(root: &str, unsynced: Vec<String>) {
    let mut added = Vec::new();
    with(|s| {
        let set = s.notes.entry(root.to_string()).or_default();
        for f in unsynced {
            let f = gd_core::paths::normalize(&f);
            if set.len() < MAX_NOTES && set.insert(f.clone()) {
                added.push(f);
            }
        }
    });
    for f in added {
        if let Err(e) = host::set_file_note(&f, NOTE_SET, NOTE_TEXT, Some(NOTE_TOOLTIP)) {
            host::log(LogLevel::Warn, &format!("gleisdreieck: note on {f}: {e}"));
        }
    }
}

/// Drops all notes (setting `unsyncedFileNotes` turned off).
pub fn clear_notes() {
    with(|s| s.notes.clear());
    let _ = host::clear_file_decorations(NOTE_SET);
}

/// Notes of a root (tests, diagnostics).
pub fn notes_of(root: &str) -> Vec<String> {
    with(|s| s.notes.get(root).map(|n| n.iter().cloned().collect()).unwrap_or_default())
}

fn republish_notes() {
    let _ = host::clear_file_decorations(NOTE_SET);
    let all: Vec<String> = with(|s| s.notes.values().flat_map(|n| n.iter().cloned()).collect());
    for f in all {
        let _ = host::set_file_note(&f, NOTE_SET, NOTE_TEXT, Some(NOTE_TOOLTIP));
    }
}

/// After a successful sync or model write: asks jdtls to reload the root's `.project`/`.classpath` when we generated
/// them (best effort, §4.2.6; needs `lsp:jdtls`).
fn nudge_jdtls(p: &Gleisdreieck, root: &str) {
    if !p.caps.has("lsp:jdtls") {
        return;
    }
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    let Some(meta) = gd_engine::persist::Meta::load(&mut io, root) else { return };
    if !meta.written.contains_key(".classpath") {
        return;
    }
    let Some(project) = host::project_of(root) else { return };
    let params = serde_json::json!({ "uri": file_uri(&gd_core::paths::join(root, ".project")) }).to_string();
    if let Err(e) = project.language_server_notify("jdtls", "java/projectConfigurationUpdate", Some(&params)) {
        host::log(LogLevel::Debug, &format!("gleisdreieck: jdtls nudge: {e}"));
    }
}

/// `file://` URI of an absolute path (percent-encoding the characters URIs do not allow).
pub fn file_uri(abs: &str) -> String {
    let mut out = String::from("file://");
    if !abs.starts_with('/') {
        out.push('/');
    }
    for b in abs.replace('\\', "/").bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~:@!$&'()*+,;=".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests;
