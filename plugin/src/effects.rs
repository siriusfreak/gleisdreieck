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
//!
//! The host keeps a plugin's diagnostics and tree notes across an idle reclaim of its instance
//! (`OI/crates/ide-host/src/plugins/api.rs` "an idle reclaim keeps them"), so what was published is also kept in
//! `storage` (one record per root and kind, written when it changes) and loaded by the first use in a new instance.
//! Otherwise a build after a reclaim could not clear the errors of the previous instance.
//!
//! A failed `Status` (the host refuses window status items outside commands and events, e.g. in a view render or a
//! provider call) is kept in `ProjectUi.status` like one for another root, and shown at the root's next call.

use crate::state::Gleisdreieck;
use gd_bep::diagnostics::BuildDiag;
use gd_engine::persist::keys;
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
    diags: BTreeMap<(String, u8), BTreeMap<String, Vec<BuildDiag>>>,
    notes: BTreeMap<String, BTreeSet<String>>,
    /// The records of earlier instances were read from `storage`.
    loaded: bool,
}

thread_local! {
    static PUBLISHED: RefCell<Published> = RefCell::new(Published::default());
}

/// The state, loaded from `storage` at the first use in this instance.
fn with<R>(f: impl FnOnce(&mut Published) -> R) -> R {
    PUBLISHED.with(|s| {
        let mut s = s.borrow_mut();
        if !s.loaded {
            s.loaded = true;
            load(&mut s);
        }
        f(&mut s)
    })
}

// ---------------------------------------------------------------- persistence across instances

/// Which per-root record a storage key names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordKind {
    /// [`keys::diags`]: the published diagnostics of a root ([`DiagRecord`]).
    Diags,
    /// [`keys::notes`]: the "not in Bazel sync" notes of a root ([`NoteRecord`]).
    Notes,
}

fn record_key(root: &str, kind: RecordKind) -> String {
    let h = gd_engine::persist::root_hash(root);
    match kind {
        RecordKind::Diags => keys::diags(&h),
        RecordKind::Notes => keys::notes(&h),
    }
}

/// The kind of a stored key (`None` for the engine's own keys).
fn record_kind(key: &str) -> Option<RecordKind> {
    let h = key.strip_prefix(keys::PREFIX)?.split('/').next()?;
    if key == keys::diags(h) {
        Some(RecordKind::Diags)
    } else if key == keys::notes(h) {
        Some(RecordKind::Notes)
    } else {
        None
    }
}

/// Stored diagnostics of a root: `sets[set_key]` = path → diagnostics.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct DiagRecord {
    root: String,
    sets: Vec<BTreeMap<String, Vec<BuildDiag>>>,
}

/// Stored notes of a root.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct NoteRecord {
    root: String,
    files: Vec<String>,
}

/// Reads every stored record (unreadable ones are skipped: at worst an old problem stays until it is published again).
fn load(s: &mut Published) {
    let Ok(stored) = host::storage::keys(keys::PREFIX) else { return };
    for key in stored {
        let text = || host::storage::get(&key).ok().flatten();
        let kind = record_kind(&key);
        if kind == Some(RecordKind::Diags) {
            let Some(r) = text().and_then(|t| serde_json::from_str::<DiagRecord>(&t).ok()) else { continue };
            for (set, files) in (0u8..).zip(r.sets) {
                let files: BTreeMap<_, _> = files.into_iter().filter(|(_, d)| !d.is_empty()).collect();
                if !files.is_empty() {
                    s.diags.insert((r.root.clone(), set), files);
                }
            }
        } else if kind == Some(RecordKind::Notes) {
            let Some(r) = text().and_then(|t| serde_json::from_str::<NoteRecord>(&t).ok()) else { continue };
            if !r.files.is_empty() {
                s.notes.insert(r.root, r.files.into_iter().take(MAX_NOTES).collect());
            }
        }
    }
}

/// Writes (or, when empty, deletes) a stored record.
fn store(key: &str, value: Option<String>) {
    let res = match value {
        Some(v) => host::storage::set(key, &v),
        None => host::storage::delete(key),
    };
    if let Err(e) = res {
        host::log(LogLevel::Debug, &format!("gleisdreieck: storage {key}: {e}"));
    }
}

fn save_diags(root: &str) {
    let record = with(|s| {
        let sets: Vec<_> = [DiagSet::Sync, DiagSet::Build]
            .into_iter()
            .map(|set| s.diags.get(&(root.to_string(), set_key(set))).cloned().unwrap_or_default())
            .collect();
        sets.iter().any(|m| !m.is_empty()).then(|| DiagRecord { root: root.to_string(), sets })
    });
    store(&record_key(root, RecordKind::Diags), record.and_then(|r| serde_json::to_string(&r).ok()));
}

fn save_notes(root: &str) {
    let files: Vec<String> = with(|s| s.notes.get(root).map(|n| n.iter().cloned().collect()).unwrap_or_default());
    let record = (!files.is_empty()).then(|| NoteRecord { root: root.to_string(), files });
    store(&record_key(root, RecordKind::Notes), record.and_then(|r| serde_json::to_string(&r).ok()));
}

#[cfg(test)]
thread_local! {
    /// Test seam: the next window status items fail as the host's do outside commands and events.
    static STATUS_REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The instance was reclaimed (tests): the in-memory record is gone, the host's state and `storage` stay.
#[cfg(test)]
fn forget_instance() {
    PUBLISHED.with(|s| *s.borrow_mut() = Published::default());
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
    for e in coalesce_output(effects) {
        let _s = crate::prof::span(match &e {
            Effect::Notify { .. } => "fx.notify",
            Effect::Status { .. } => "fx.status",
            Effect::Output { .. } => "fx.output",
            Effect::Diagnostics { .. } => "fx.diagnostics",
            Effect::IndexChanged { .. } => "fx.index_changed",
            Effect::RunConfigsChanged { .. } => "fx.run_configs",
            Effect::FileNotes { .. } => "fx.file_notes",
            Effect::JobFinished { .. } => "fx.job_finished",
        });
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
                    crate::jvm::after_model_job(p, &r);
                }
            }
        }
    }
    if refresh {
        let _s = crate::prof::span("fx.refresh_view");
        host::refresh_view(crate::ui::targets::VIEW);
    }
    let _ = root;
}

/// Joins consecutive `Output` effects of one channel into one: a drained daemon event page carries many output
/// chunks, and every `output_append` is a host call on the plugin's single call queue (gate G3-4: up to 22 ms each
/// while Bazel loads the machine). Order is kept.
fn coalesce_output(effects: Vec<Effect>) -> Vec<Effect> {
    let mut out: Vec<Effect> = Vec::with_capacity(effects.len());
    for e in effects {
        if let Effect::Output { channel, text } = &e
            && let Some(Effect::Output { channel: last, text: acc }) = out.last_mut()
            && last == channel
        {
            acc.push_str(text);
            continue;
        }
        out.push(e);
    }
    out
}

/// Shows the `bazel` status item of the invoking window (and the view badge). When the host refuses it (a view
/// render or provider call is not interactive, `OI/crates/ide-plugin/src/wit_host.rs` `require_window`), the status
/// is kept in `ProjectUi.status` and shown at the root's next command or event (`events::adopt_invoking`); a shown
/// status drops an older kept one.
pub fn show_status(p: &mut Gleisdreieck, root: &str, text: &str, tooltip: &str) {
    #[cfg(test)]
    let refused = STATUS_REFUSED.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let refused = false;
    let shown = if refused {
        Err(openidea_plugin::Error::Invalid("can only ask the user from a command or event".into()))
    } else {
        crate::ui::status::show_status(p, root, text, tooltip)
    };
    let ui = p.roots.entry(root.to_string()).or_default();
    match shown {
        Ok(()) => ui.status = None,
        Err(e) => {
            host::log(LogLevel::Debug, &format!("gleisdreieck: status item (kept for the next call): {e}"));
            ui.status = Some((text.to_string(), tooltip.to_string()));
        }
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
    let mut incoming: BTreeMap<String, Vec<BuildDiag>> = BTreeMap::new();
    for f in files {
        let path = gd_core::paths::normalize(&f.path);
        incoming.entry(path).or_default().extend(f.diags);
    }
    let (touched, changed) = with(|s| {
        let current = s.diags.entry(key.clone()).or_default();
        let before = current.clone();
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
        let changed = *current != before;
        if current.is_empty() {
            s.diags.remove(&key);
        }
        (touched, changed)
    });
    if changed {
        save_diags(root);
    }
    for path in &touched {
        let merged = published_for(path);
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
        save_notes(root);
        republish_notes();
    }
}

/// The diagnostics currently published for a file (all roots and sets merged).
pub fn published_for(path: &str) -> Vec<Diagnostic> {
    with(|s| s.diags.values().filter_map(|m| m.get(path)).flat_map(|d| d.iter().map(to_diagnostic)).collect())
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
    let dropped = with(|s| {
        let before = s.notes.get(root).map_or(0, BTreeSet::len);
        let dropped = keep.len() != before;
        if keep.is_empty() {
            s.notes.remove(root);
        } else {
            s.notes.insert(root.to_string(), keep);
        }
        dropped
    });
    if dropped {
        save_notes(root);
    }
    republish_notes();
}

/// Adds notes; files that already have one get it again (after an IDE restart the host no longer shows the notes
/// a stored record lists).
fn add_notes(root: &str, unsynced: Vec<String>) {
    let mut shown = Vec::new();
    let added = with(|s| {
        let set = s.notes.entry(root.to_string()).or_default();
        let mut added = false;
        for f in unsynced {
            let f = gd_core::paths::normalize(&f);
            if set.contains(&f) {
                shown.push(f);
            } else if set.len() < MAX_NOTES {
                set.insert(f.clone());
                shown.push(f);
                added = true;
            }
        }
        added
    });
    if added {
        save_notes(root);
    }
    for f in shown {
        if let Err(e) = host::set_file_note(&f, NOTE_SET, NOTE_TEXT, Some(NOTE_TOOLTIP)) {
            host::log(LogLevel::Warn, &format!("gleisdreieck: note on {f}: {e}"));
        }
    }
}

/// Drops all notes (setting `unsyncedFileNotes` turned off).
pub fn clear_notes() {
    let roots: Vec<String> = with(|s| std::mem::take(&mut s.notes).into_keys().collect());
    for root in roots {
        save_notes(&root);
    }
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
    match project.language_server_notify("jdtls", "java/projectConfigurationUpdate", Some(&params)) {
        Ok(()) => crate::selfcheck::record_nudge("jdtls java/projectConfigurationUpdate: sent".into()),
        Err(openidea_plugin::Error::NotFound(_)) => {
            crate::selfcheck::record_nudge("jdtls java/projectConfigurationUpdate: not running".into());
        }
        Err(e) => {
            crate::selfcheck::record_nudge(format!("jdtls java/projectConfigurationUpdate: {e}"));
            host::log(LogLevel::Debug, &format!("gleisdreieck: jdtls nudge: {e}"));
        }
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
