//! Window status items `bazel` and `bazel-file`, view badge (docs/DESIGN.md §4.6; 13b).
//!
//! Both items are per window (`set_window_status_item_menu`) and set only from calls bound to that root's window
//! (§3.4); the global item is never used (it would show in every window). `bazel` carries the sync state in its
//! text (the SDK `StatusItem` has only text, tooltip and command); 13c's effect application calls [`show_status`]
//! for every `Status` effect it shows. `bazel-file` follows the focused editor (HG `BazelFileTargetsWidget`).

use crate::run;
use crate::state::Gleisdreieck;
use openidea_plugin::{Error, Invocation, StatusItem, StatusMenuEntry, host};

/// Sync-state item id.
pub const BAZEL_ITEM: &str = "bazel";
/// File-targets item id.
pub const FILE_ITEM: &str = "bazel-file";
/// Host limit of menu entries.
const MAX_MENU: usize = 64;
/// Executable dependents listed in the file menu (HG cap).
const MAX_DEPENDENTS: usize = 5;

/// The `bazel` item's menu: header, Sync, Build and Sync, Refresh target list, Cancel (when busy), separator, Show
/// log, Open project view, Settings, Grant permissions (when no Bazel program is granted).
pub fn bazel_menu(p: &Gleisdreieck, root: &str) -> Vec<StatusMenuEntry> {
    let mut m = vec![
        StatusMenuEntry::Header("Bazel".into()),
        StatusMenuEntry::action("Sync", "sync"),
        StatusMenuEntry::action("Build and Sync", "sync-build"),
        StatusMenuEntry::action("Refresh target list", "sync-quick"),
    ];
    if p.engine.busy(root) {
        m.push(StatusMenuEntry::action("Cancel", "sync-cancel"));
    }
    m.push(StatusMenuEntry::Separator);
    m.push(StatusMenuEntry::action("Show log", "show-log"));
    m.push(StatusMenuEntry::action("Open project view", "open-project-view"));
    m.push(StatusMenuEntry::action("Settings", "open-settings"));
    if run::program_for(p, root).is_err() {
        m.push(StatusMenuEntry::action("Grant permissions", "open-permissions"));
    }
    m
}

/// Shows the `bazel` item of the invoking window (`text` such as "Bazel: synced") with [`bazel_menu`] and sets the
/// view badge: "!" while out of date or after a failed sync, cleared after a successful sync (§4.6).
pub fn show_status(p: &Gleisdreieck, root: &str, text: &str, tooltip: &str) -> Result<(), Error> {
    let item = StatusItem {
        text: text.to_string(),
        tooltip: (!tooltip.is_empty()).then(|| tooltip.to_string()),
        command: None,
    };
    host::set_window_status_item_menu(BAZEL_ITEM, &item, &bazel_menu(p, root))?;
    if let Some(badge) = badge_for(text) {
        host::set_view_badge(crate::ui::targets::VIEW, badge)?;
    }
    Ok(())
}

/// The badge change for a status text: `Some(Some("!"))` set, `Some(None)` clear, `None` unchanged.
pub fn badge_for(text: &str) -> Option<Option<&'static str>> {
    let t = text.to_ascii_lowercase();
    if t.contains("out of date") || t.contains("failed") {
        Some(Some("!"))
    } else if t.contains("synced") {
        Some(None)
    } else {
        None
    }
}

/// `EditorFocused(path)`: update the `bazel-file` window status item from `TargetIndex::targets_for_file`.
pub fn on_editor_focused(p: &mut Gleisdreieck, path: Option<&str>, ctx: &Invocation) {
    let _ = ctx;
    let shown = path.and_then(|path| file_item(p, path));
    let _ = match shown {
        Some((item, menu)) => host::set_window_status_item_menu(FILE_ITEM, &item, &menu),
        None => host::remove_window_status_item(FILE_ITEM),
    };
}

/// The `bazel-file` item for a file: text = the first owning target; menu = per direct target a header +
/// Build/Test/Run/Copy label/Jump to BUILD, then the executable dependents (≤ 5). `None` = hide.
pub fn file_item(p: &Gleisdreieck, abs: &str) -> Option<(StatusItem, Vec<StatusMenuEntry>)> {
    let root = run::root_for_path(p, abs)?;
    let rel = run::ws_rel(p, &root, abs)?;
    let index = run::index(p, &root)?;
    let direct = index.targets_for_file(&rel);
    let first = direct.first()?;
    let mut menu = Vec::new();
    for t in &direct {
        menu.push(StatusMenuEntry::Header(t.label.clone()));
        menu.push(StatusMenuEntry::action("Build", "build-target").with_argument(&t.label));
        if t.is_test {
            menu.push(StatusMenuEntry::action("Test", "test-target").with_argument(&t.label));
        } else if t.is_executable {
            menu.push(StatusMenuEntry::action("Run", "run-target").with_argument(&t.label));
        }
        menu.push(StatusMenuEntry::action("Copy label", "copy-label").with_argument(&t.label));
        menu.push(StatusMenuEntry::action("Jump to BUILD file", "jump-to-build").with_argument(&t.label));
    }
    let dependents: Vec<_> = index
        .executables_for_file(&rel)
        .into_iter()
        .filter(|t| !direct.iter().any(|d| d.label == t.label))
        .take(MAX_DEPENDENTS)
        .collect();
    if !dependents.is_empty() {
        menu.push(StatusMenuEntry::Separator);
        menu.push(StatusMenuEntry::Header("Executable targets using this file".into()));
        for t in dependents {
            let (verb, cmd) = if t.is_test { ("Test", "test-target") } else { ("Run", "run-target") };
            menu.push(StatusMenuEntry::action(format!("{verb} {}", t.label), cmd).with_argument(&t.label));
        }
    }
    menu.truncate(MAX_MENU);
    let more = if direct.len() > 1 { format!(" (+{})", direct.len() - 1) } else { String::new() };
    let item = StatusItem {
        text: format!("{}{more}", first.label),
        tooltip: Some("Check targets available for the file".to_string()),
        command: None,
    };
    Some((item, menu))
}

#[cfg(test)]
mod tests;
