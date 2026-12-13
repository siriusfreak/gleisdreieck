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
/// In daemon mode the tooltip always ends with the §7.4 index-server line ([`with_index_line`]).
pub fn show_status(p: &Gleisdreieck, root: &str, text: &str, tooltip: &str) -> Result<(), Error> {
    let mut tooltip = with_index_line(p, root, tooltip);
    if let Some(line) = go_driver_status(root) {
        tooltip = if tooltip.is_empty() { line } else { format!("{tooltip}\n{line}") };
    }
    let item = StatusItem { text: text.to_string(), tooltip: (!tooltip.is_empty()).then_some(tooltip), command: None };
    host::set_window_status_item_menu(BAZEL_ITEM, &item, &bazel_menu(p, root))?;
    if let Some(badge) = badge_for(text) {
        host::set_view_badge(crate::ui::targets::VIEW, badge)?;
    }
    Ok(())
}

/// The Go packages driver's last run (`.bazelbsp/gopackagesdriver.state`, written by the driver script each time
/// gopls runs it) as a tooltip line; `None` without Go.
pub fn go_driver_status(root: &str) -> Option<String> {
    use gd_engine::gd_model_writers::go;
    let project = host::project_of(root)?;
    let text = project.read_file(&gd_core::paths::join(root, go::STATE_REL)).ok()?;
    let st = go::DriverState::parse(&text)?;
    Some(driver_line(&st, crate::hostio::now_ms() / 1000))
}

/// [`go_driver_status`] for a parsed state at `now` (epoch seconds).
pub fn driver_line(st: &gd_engine::gd_model_writers::go::DriverState, now: u64) -> String {
    let age = now.saturating_sub(st.end.unwrap_or(st.start));
    let ago = if age < 120 { format!("{age} s ago") } else { format!("{} min ago", age / 60) };
    match (st.end, st.exit) {
        (None, _) if now.saturating_sub(st.start) < 900 => format!(
            "Go: gopls is loading packages through Bazel ({} s so far; the first load builds the driver)",
            now.saturating_sub(st.start)
        ),
        (None, _) => "Go: the last packages-driver run did not finish (cancelled by gopls)".to_string(),
        (Some(_), Some(c)) if c != 0 => {
            let e: String = st.error.chars().take(240).collect();
            format!("Go: the packages driver failed {ago}: {e} (Bazel: Run Self-Check)")
        }
        _ => format!("Go: packages driver OK, {ago} ({} s)", st.duration().unwrap_or(0)),
    }
}

/// The Bazel server the daemon runs the index queries on (`queryServer` as the daemon resolved it, §5.3.6, §3.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexServer {
    /// The user's own Bazel server (`queryServer = main`, the default, §16.6 item 4).
    Main,
    /// A second Bazel server in the query output base (`queryServer = separate`).
    Separate,
}

/// Above this many targets of the last T1, the `main` line also states the main-lane tax (§7.4, §17.4).
pub const MAIN_TAX_TARGETS: u64 = 200_000;

/// The §7.4 status tooltip index-server line (exact texts; `targets` = the last T1's target count).
pub fn index_server_line(server: IndexServer, targets: u64) -> String {
    match server {
        IndexServer::Separate => "Index: separate Bazel server (queryServer = separate).".to_string(),
        IndexServer::Main if targets <= MAIN_TAX_TARGETS => {
            "Index: uses your Bazel server (queryServer = main).".to_string()
        }
        IndexServer::Main => format!(
            "Index: uses your Bazel server (queryServer = main). With {} targets loaded, every Bazel command in this \
             workspace can start a few seconds later (about 2.5 s at 1 million targets). Set queryServer = separate to \
             avoid this; indexing then runs a second Bazel server.",
            crate::daemon::messages::thousands(targets)
        ),
    }
}

/// The daemon-resolved index server of a root's last reported status: the daemon reports `bazel.qob` exactly while
/// its query lane is enabled (`queryServer = separate`; `lanes::fill_status`), so a status without it means `main`.
/// The daemon's value is used, never the IDE setting (`daemon.toml [settings]` and the first session win, §3.8).
pub fn index_server_of(status: &gd_proto::WorkspaceStatus) -> IndexServer {
    if status.bazel.qob.is_some() { IndexServer::Separate } else { IndexServer::Main }
}

/// The §7.4 index-server line of a daemon-mode root whose `root.open` was answered; `None` otherwise.
pub fn daemon_index_line(p: &Gleisdreieck, root: &str) -> Option<String> {
    if !crate::daemon::is_daemon(p, root) {
        return None;
    }
    let state = p.roots.get(root)?.daemon.as_ref()?.state.as_ref()?;
    // The daemon's reported counters (not a local index read, §6.3).
    let gd_proto::WorkspaceStatus { index: counters, .. } = &state.status;
    Some(index_server_line(index_server_of(&state.status), counters.targets))
}

/// `tooltip` with the root's [`daemon_index_line`] appended as its last line (once; unchanged outside daemon mode).
pub fn with_index_line(p: &Gleisdreieck, root: &str, tooltip: &str) -> String {
    match daemon_index_line(p, root) {
        Some(line) if !tooltip.contains(&line) => {
            if tooltip.is_empty() {
                line
            } else {
                format!("{tooltip}\n{line}")
            }
        }
        _ => tooltip.to_string(),
    }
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
    if let Some(path) = path {
        crate::jvm::on_editor_focused(p, path);
    }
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
