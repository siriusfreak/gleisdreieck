//! Plugin/daemon version mismatch and the daemon's self-update (0.2.2; docs/DESIGN-v3-daemon.md "Self-update").
//!
//! While the protocol is 0.x the plugin and the daemon must have the same build id; any mismatch is a **warning**
//! naming both versions ("plugin 0.2.2, daemon 0.2.0"), never an "OK engine". Meanwhile the in-IDE engine serves the
//! project as before.
//!
//! - Daemon older than the plugin: setting `daemonUpdate` = `ask` (default: a notification with *Update now*,
//!   *Always update automatically*, *Not now*), `auto` (updated without asking; "daemon updated 0.2.0 → 0.2.2"
//!   afterwards) or `never` (the warning only). The update runs `gleisdreieck-daemon self-update --to <plugin
//!   version>` through the approved launcher as a background process (it downloads and verifies the signed release
//!   itself; the plugin gives only the version). Then the running daemon switches to the new engine when idle and the
//!   plugin reconnects ([`reconnect_due`]).
//! - Daemon newer: "update the plugin in Settings › Plugins".
//! - Engines older than 0.2.2 have no `self-update` ("unknown subcommand"): the notification offers *Copy update
//!   command* (install.sh with `--version`, or Homebrew's command) once.

use crate::state::Gleisdreieck;
use gd_engine::Level;

/// The plugin's version (= its build id in releases).
pub const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Command: run the update now.
pub const CMD_UPDATE: &str = "daemon-update";
/// Command: set `daemonUpdate = auto` and update.
pub const CMD_UPDATE_ALWAYS: &str = "daemon-update-always";
/// Command: copy the manual update command.
pub const CMD_COPY: &str = "daemon-update-copy";
/// Command: dismiss ("Not now").
pub const CMD_LATER: &str = "daemon-update-later";
/// Plugin storage key of "Always update automatically" (the plugin cannot write settings; `daemonUpdate = never`
/// still wins).
pub const STORE_AUTO: &str = "daemon.update.auto";
/// Longest a `self-update` may run before it is killed (downloads are capped at 10 min by the engine).
pub const UPDATE_TIMEOUT_MS: u64 = 15 * 60 * 1000;
/// After an update, how long the plugin keeps re-probing the daemon (it switches engines when idle, ≤ 2 checks of
/// 60 s).
pub const RECONNECT_WINDOW_MS: u64 = 5 * 60 * 1000;
/// Re-probe period within that window.
pub const RECONNECT_EVERY_MS: u64 = 20_000;
/// The Homebrew command.
pub const BREW_COMMAND: &str = "brew upgrade siriusfreak/tap/gleisdreieck-daemon";

/// A running `self-update`.
pub struct Running {
    child: Box<dyn super::sys::EnsureChild>,
    started_ms: u64,
    stdout: String,
    /// The roots it was started for (notifications).
    root: String,
    /// Started without asking (`daemonUpdate = auto`).
    silent: bool,
    /// The daemon version it replaces.
    from: String,
}

/// Per plugin instance.
#[derive(Default)]
pub struct State {
    running: Option<Running>,
    /// Re-probe Incompatible roots until then (ms since the epoch).
    pub reconnect_until: u64,
    /// The last re-probe.
    pub last_probe_ms: u64,
    /// Daemon versions offered an update in this session (one notification each).
    offered: Vec<String>,
    /// The last outcome line (self-check).
    pub last: Option<String>,
}

impl State {
    /// A `self-update` runs.
    pub fn running(&self) -> bool {
        self.running.is_some()
    }
}

/// The daemon's build id out of the hello error "plugin build X does not match daemon build Y (proto 0.x)".
pub fn daemon_build_of(msg: &str) -> Option<String> {
    let rest = msg.split("daemon build ").nth(1)?;
    let v = rest.split_whitespace().next()?.trim_end_matches([',', ')', '(']);
    (!v.is_empty()).then(|| v.to_string())
}

fn parse(v: &str) -> Option<([u64; 3], bool)> {
    let v = v.trim().trim_start_matches('v');
    let (core, pre) = match v.split_once('-') {
        Some((c, _)) => (c, true),
        None => (v, false),
    };
    let parts: Vec<&str> = core.split('.').collect();
    let [a, b, c] = parts.as_slice() else { return None };
    Some(([a.parse().ok()?, b.parse().ok()?, c.parse().ok()?], pre))
}

/// `Some(true)` when the daemon version `daemon` is older than `plugin`, `Some(false)` newer or equal, `None` unknown.
pub fn daemon_older(daemon: &str, plugin: &str) -> Option<bool> {
    let (d, dp) = parse(daemon)?;
    let (p, pp) = parse(plugin)?;
    Some(d < p || (d == p && dp && !pp))
}

/// The status/self-check text of a mismatch.
pub fn mismatch_text(daemon: &str) -> String {
    let d = if daemon.is_empty() || daemon == "?" { "unknown version" } else { daemon };
    match daemon_older(d, PLUGIN_VERSION) {
        Some(false) => format!(
            "version mismatch: plugin {PLUGIN_VERSION}, daemon {d}: the daemon is newer, update the plugin in Settings › \
             Plugins (the in-IDE engine is used meanwhile)"
        ),
        _ => format!(
            "version mismatch: plugin {PLUGIN_VERSION}, daemon {d}: update the daemon (Bazel: Update Daemon, or {}) — \
             the in-IDE engine is used meanwhile",
            install_command(PLUGIN_VERSION)
        ),
    }
}

/// The one-line install.sh command of a version.
pub fn install_command(v: &str) -> String {
    format!(
        "curl -fsSL https://github.com/siriusfreak/gleisdreieck/releases/download/daemon-v{v}/install.sh | sh -s -- \
         --version {v}"
    )
}

fn notify(root: &str, level: Level, title: &str, body: &str, actions: &[(&str, &str)]) {
    let actions: Vec<gd_engine::UiAction> = actions.iter().map(|(l, c)| gd_engine::UiAction::new(l, c)).collect();
    crate::effects::notify(Some(root), false, level, title, body, &actions);
}

/// Title and body of the "daemon newer" warning.
pub fn newer_notice(daemon: &str) -> (String, String) {
    (
        "gleisdreieck-daemon is newer than the plugin".into(),
        format!(
            "gleisdreieck-daemon {daemon} is newer than the plugin {PLUGIN_VERSION}: update the plugin in Settings › \
             Plugins. The in-IDE engine is used meanwhile."
        ),
    )
}

/// Title and body of the "daemon older" warning.
pub fn older_notice(daemon: &str) -> (String, String) {
    (
        "gleisdreieck-daemon is out of date".into(),
        format!(
            "gleisdreieck-daemon {daemon} is older than the plugin {PLUGIN_VERSION}; the in-IDE engine is used until it \
             is updated. The update downloads the signed daemon release {PLUGIN_VERSION} from the project's GitHub \
             releases and installs it next to your launcher (Homebrew and cargo installs are left alone)."
        ),
    )
}

/// The daemon of `root` answered with another build (`daemon` = its version, `?` unknown). Shows the warning or starts
/// the update per `daemonUpdate`. Called once per fallback.
pub fn on_mismatch(p: &mut Gleisdreieck, root: &str, daemon: &str) {
    let older = daemon_older(daemon, PLUGIN_VERSION);
    if older == Some(false) {
        if !p.daemon_update.offered.iter().any(|o| o == daemon) {
            p.daemon_update.offered.push(daemon.to_string());
            let (t, b) = newer_notice(daemon);
            notify(root, Level::Warning, &t, &b, &[("Open settings", super::messages::cmd::OPEN_SETTINGS)]);
        }
        return;
    }
    let setting = effective_setting();
    // Automatic only for a daemon known to be older (an unknown version could be newer: never downgrade by itself).
    if setting == "auto"
        && older == Some(true)
        && !p.daemon_update.running()
        && !p.daemon_update.offered.iter().any(|o| o == daemon)
    {
        p.daemon_update.offered.push(daemon.to_string());
        let _ = start(p, root, daemon, true);
        return;
    }
    if p.daemon_update.offered.iter().any(|o| o == daemon) || p.daemon_update.running() {
        return;
    }
    p.daemon_update.offered.push(daemon.to_string());
    let (title, body) = older_notice(daemon);
    if setting == "never" {
        notify(root, Level::Warning, &title, &body, &[("Copy update command", CMD_COPY)]);
    } else {
        notify(
            root,
            Level::Warning,
            &title,
            &body,
            &[("Update now", CMD_UPDATE), ("Always update automatically", CMD_UPDATE_ALWAYS), ("Not now", CMD_LATER)],
        );
    }
}

/// `daemonUpdate` with the stored "Always update automatically" applied (`ask` → `auto`).
pub fn effective_setting() -> String {
    let s = super::bootstrap::read_v3_settings().daemon_update;
    if s == "ask" && openidea_plugin::host::storage::get(STORE_AUTO).ok().flatten().as_deref() == Some("true") {
        "auto".into()
    } else {
        s
    }
}

/// The update commands (`daemon-update`, `daemon-update-always`, `daemon-update-copy`, `daemon-update-later`).
pub fn command(p: &mut Gleisdreieck, id: &str, root: &str) -> Result<Option<String>, openidea_plugin::Error> {
    let from = match p.roots.get(root).map(|u| &u.mode) {
        Some(crate::state::Mode::Fallback(crate::state::FallbackReason::Incompatible { daemon, .. })) => daemon.clone(),
        _ => "?".into(),
    };
    match id {
        CMD_UPDATE_ALWAYS => {
            openidea_plugin::host::storage::set(STORE_AUTO, "true")?;
            start(p, root, &from, false).map_err(openidea_plugin::Error::Failed)?;
            Ok(Some("updating; later mismatches update automatically".into()))
        }
        CMD_UPDATE => {
            start(p, root, &from, false).map_err(openidea_plugin::Error::Failed)?;
            Ok(Some("updating".into()))
        }
        CMD_COPY => {
            let text = copy_text();
            match openidea_plugin::host::copy_to_clipboard(&text) {
                Ok(()) => Ok(Some("copied".into())),
                Err(_) => {
                    notify(root, Level::Info, "Update gleisdreieck-daemon", &text, &[]);
                    Ok(None)
                }
            }
        }
        _ => Ok(None),
    }
}

/// Starts `gleisdreieck-daemon self-update --to <plugin version>` (background process; [`tick`] polls it).
pub fn start(p: &mut Gleisdreieck, root: &str, from: &str, silent: bool) -> Result<(), String> {
    if p.daemon_update.running() {
        return Ok(());
    }
    let argv = vec!["self-update".to_string(), "--to".to_string(), PLUGIN_VERSION.to_string()];
    let child = super::sys::net().start_ensure(&argv).map_err(|e| e.to_string())?;
    p.daemon_update.running = Some(Running {
        child,
        started_ms: super::sys::now_ms(),
        stdout: String::new(),
        root: root.to_string(),
        silent,
        from: from.to_string(),
    });
    if !silent {
        notify(
            root,
            Level::Info,
            "Updating gleisdreieck-daemon",
            &format!("Downloading and verifying gleisdreieck-daemon {PLUGIN_VERSION}…"),
            &[],
        );
    }
    Ok(())
}

/// The outcome of a finished `self-update` (`stdout` = its output, `status` = exit status).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    /// Installed (or already current): reconnect.
    Updated {
        /// From.
        from: String,
        /// To.
        to: String,
    },
    /// The engine does not update itself here (Homebrew, cargo, unknown layout, launcher change): the command.
    Manual {
        /// Why.
        message: String,
        /// What to run.
        command: String,
    },
    /// An engine older than 0.2.2 (no `self-update`).
    OldEngine,
    /// Failed (message).
    Failed(String),
}

/// Classifies the output of `self-update`.
pub fn classify(stdout: &str, status: Option<i32>) -> Done {
    let line = stdout.lines().rev().find(|l| l.trim_start().starts_with('{')).unwrap_or("");
    let v: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
    let s = |k: &str| v.get(k).and_then(serde_json::Value::as_str).unwrap_or("").to_string();
    if s("code") == "bad_args" || stdout.contains("unknown subcommand") {
        return Done::OldEngine;
    }
    match s("status").as_str() {
        "updated" | "up_to_date" => Done::Updated { from: s("from"), to: s("to") },
        "managed" | "unsupported_layout" | "launcher_mismatch" | "unsafe_dir" => {
            let cmd = s("command");
            Done::Manual {
                message: s("message"),
                command: if cmd.is_empty() { install_command(PLUGIN_VERSION) } else { cmd },
            }
        }
        "" => Done::Failed(format!(
            "gleisdreieck-daemon self-update ended without a result (exit {})",
            status.map_or("?".into(), |c| c.to_string())
        )),
        _ => Done::Failed(s("message")),
    }
}

/// Polls a running update (from every tick while one runs). Returns whether ticks are still needed.
pub fn tick(p: &mut Gleisdreieck) -> bool {
    let now = super::sys::now_ms();
    let Some(r) = p.daemon_update.running.as_mut() else {
        return now < p.daemon_update.reconnect_until;
    };
    let (out, status) = match r.child.wait0() {
        Ok(x) => x,
        Err(e) => (String::new(), {
            let line = serde_json::json!({"ok": false, "status": "failed", "message": e.to_string()});
            r.stdout.push_str(&line.to_string());
            Some(3)
        }),
    };
    r.stdout.push_str(&out);
    let timed_out = now.saturating_sub(r.started_ms) > UPDATE_TIMEOUT_MS;
    if status.is_none() && !timed_out {
        return true;
    }
    if timed_out {
        r.child.kill();
    }
    let Some(r) = p.daemon_update.running.take() else { return false };
    let done = if timed_out {
        Done::Failed("the update did not finish within 15 minutes".into())
    } else {
        classify(&r.stdout, status)
    };
    p.daemon_update.last = Some(format!("{done:?}"));
    finish(p, &r, done, now)
}

fn finish(p: &mut Gleisdreieck, r: &Running, done: Done, now: u64) -> bool {
    match done {
        Done::Updated { from, to } => {
            let from = if from.is_empty() { r.from.clone() } else { from };
            notify(
                &r.root,
                Level::Info,
                "gleisdreieck-daemon updated",
                &format!(
                    "daemon updated {from} → {to}. The running daemon switches to it when idle (a running sync is not \
                     interrupted); the plugin reconnects then."
                ),
                &[],
            );
            p.daemon_update.reconnect_until = now + RECONNECT_WINDOW_MS;
            p.daemon_update.last_probe_ms = 0;
            true
        }
        Done::Manual { message, command } => {
            notify(
                &r.root,
                Level::Warning,
                "Update gleisdreieck-daemon yourself",
                &format!("{message}. Run: {command}"),
                &[("Copy update command", CMD_COPY)],
            );
            false
        }
        Done::OldEngine => {
            notify(
                &r.root,
                Level::Warning,
                "gleisdreieck-daemon cannot update itself yet",
                &format!(
                    "gleisdreieck-daemon {} predates self-update (0.2.2). Update it once with: {} — or, for a Homebrew \
                     install: {BREW_COMMAND}. Later versions update themselves.",
                    r.from,
                    install_command(PLUGIN_VERSION)
                ),
                &[("Copy update command", CMD_COPY)],
            );
            false
        }
        Done::Failed(m) => {
            if !r.silent || !m.is_empty() {
                notify(
                    &r.root,
                    Level::Warning,
                    "gleisdreieck-daemon update failed",
                    &format!(
                        "{m}. The in-IDE engine stays in use; update manually: {}",
                        install_command(PLUGIN_VERSION)
                    ),
                    &[("Copy update command", CMD_COPY)],
                );
            }
            false
        }
    }
}

/// Whether an Incompatible root should be re-probed now (after an update). Marks the probe.
pub fn reconnect_due(p: &mut Gleisdreieck, now: u64) -> bool {
    let s = &mut p.daemon_update;
    if now >= s.reconnect_until || now.saturating_sub(s.last_probe_ms) < RECONNECT_EVERY_MS {
        return false;
    }
    s.last_probe_ms = now;
    true
}

/// The command text [`CMD_COPY`] puts on the clipboard.
pub fn copy_text() -> String {
    format!("{}   # Homebrew: {BREW_COMMAND}", install_command(PLUGIN_VERSION))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_texts() {
        assert_eq!(
            daemon_build_of("plugin build 0.2.2 does not match daemon build 0.2.0 (proto 0.x)").as_deref(),
            Some("0.2.0")
        );
        assert_eq!(daemon_build_of("protocol 1.0 is not served"), None);
        assert_eq!(daemon_older("0.2.0", "0.2.2"), Some(true));
        assert_eq!(daemon_older("0.3.0", "0.2.2"), Some(false));
        assert_eq!(daemon_older("0.2.2-rc.1", "0.2.2"), Some(true));
        assert_eq!(daemon_older("?", "0.2.2"), None);
        let t = mismatch_text("0.2.0");
        assert!(t.contains(&format!("plugin {PLUGIN_VERSION}, daemon 0.2.0")), "{t}");
        assert!(t.contains("install.sh | sh -s -- --version"), "{t}");
        assert!(mismatch_text("9.0.0").contains("update the plugin in Settings › Plugins"));
        assert!(mismatch_text("?").contains("daemon unknown version"));
    }

    #[test]
    fn outcomes() {
        assert_eq!(
            classify(
                "{\"ok\":true,\"status\":\"updated\",\"from\":\"0.2.1\",\"to\":\"0.2.2\",\"managed_by\":\"local\"}\n",
                Some(0)
            ),
            Done::Updated { from: "0.2.1".into(), to: "0.2.2".into() }
        );
        let brew = classify(
            "{\"ok\":false,\"status\":\"managed\",\"managed_by\":\"homebrew\",\"message\":\"installed with Homebrew\",\"command\":\"brew upgrade siriusfreak/tap/gleisdreieck-daemon\"}",
            Some(3),
        );
        assert_eq!(brew, Done::Manual { message: "installed with Homebrew".into(), command: BREW_COMMAND.into() });
        // 0.2.0/0.2.1 engines: usage error on stderr, `bad_args` line on stdout.
        assert_eq!(
            classify(
                "{\"ok\":false,\"code\":\"bad_args\",\"message\":\"unknown subcommand \\\"self-update\\\"\"}",
                Some(2)
            ),
            Done::OldEngine
        );
        assert!(matches!(classify("", Some(3)), Done::Failed(_)));
        assert!(matches!(
            classify("{\"ok\":false,\"status\":\"verify_failed\",\"message\":\"signature does not verify\"}", Some(3)),
            Done::Failed(m) if m.contains("signature")
        ));
    }
}
