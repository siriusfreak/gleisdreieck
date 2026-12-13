//! User messaging of daemon mode (docs/DESIGN-v3-daemon.md §7.4, §9.5): the exact notification and status texts.
//! Notifications are shown once per root and reason (keyed in `meta.onboarding`, see [`onboarding_key`]).

use crate::state::{FallbackReason, UpdateSide};
use gd_engine::{Level, UiAction};

/// Title used when the §7.4 table gives one sentence only.
pub const DAEMON_TITLE: &str = "gleisdreieck-daemon";
/// Docs of the daemon installation (WP28 `docs/daemon-install.md`).
pub const INSTALL_URL: &str = "https://github.com/siriusfreak/gleisdreieck/blob/main/docs/daemon-install.md";

/// Command ids of the actions (all declared in `plugin.toml`).
pub mod cmd {
    /// Re-probe the daemon (§9.4).
    pub const CONNECT: &str = "daemon-connect";
    /// `daemon.shutdown` + `ensure --force`.
    pub const RESTART: &str = "daemon-restart";
    /// `daemon.shutdown`.
    pub const STOP: &str = "daemon-stop";
    /// Status details.
    pub const STATUS: &str = "daemon-status";
    /// Pages `daemon.log` into the Bazel output channel.
    pub const LOG: &str = "daemon-log";
    /// T3 for the current file.
    pub const ENABLE_ANALYSIS: &str = "enable-analysis";
    /// `sync.start{Reindex{All}}`.
    pub const INDEX_REBUILD: &str = "index-rebuild";
    /// `scope.suggest`.
    pub const SUGGEST_SCOPE: &str = "suggest-scope";
    /// `build.generated` (docs/DESIGN-v4-lsp.md §2.1 "Targeted build"; argument: the labels, space-separated).
    pub const BUILD_GENERATED: &str = "build-generated";
    /// Opens the install instructions.
    pub const INSTALL_HELP: &str = "daemon-install-help";
    /// Keeps the in-IDE engine (silences the large-repository notification for the root).
    pub const KEEP_IN_IDE: &str = "daemon-keep-in-ide";
    /// v2.1: Settings › Plugins (grants).
    pub const OPEN_PERMISSIONS: &str = "open-permissions";
    /// v2.1: settings.
    pub const OPEN_SETTINGS: &str = "open-settings";
}

/// A notification to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// Level.
    pub level: Level,
    /// Title.
    pub title: String,
    /// Body.
    pub body: String,
    /// Buttons (≤ 3).
    pub actions: Vec<UiAction>,
}

fn notice(level: Level, title: &str, body: String, actions: &[(&str, &str)]) -> Notice {
    Notice {
        level,
        title: title.to_string(),
        body,
        actions: actions.iter().map(|(l, c)| UiAction::new(l, c)).collect(),
    }
}

const LARGE_TITLE: &str = "Large Bazel repository";
const LARGE_BODY: &str = "This repository is too large for the in-IDE engine. Install gleisdreieck-daemon on the machine \
                          where the project is located to index all targets.";

/// The §7.4 notification for a fallback `reason` (`large` = BUILD files ≥ 10 000 or `TooLarge`), if any. Small
/// repositories without the daemon fall back silently (the tooltip says why, §9.5 step 2).
pub fn fallback_notice(reason: &FallbackReason, large: bool) -> Option<Notice> {
    let show_log = ("Show daemon log", cmd::LOG);
    Some(match reason {
        FallbackReason::NotInstalled if large => notice(
            Level::Warning,
            LARGE_TITLE,
            LARGE_BODY.to_string(),
            &[
                ("Install instructions", cmd::INSTALL_HELP),
                ("Grant access", cmd::OPEN_PERMISSIONS),
                ("Keep in-IDE mode", cmd::KEEP_IN_IDE),
            ],
        ),
        FallbackReason::NoIpcGrant | FallbackReason::NoProcessGrant if large => notice(
            Level::Warning,
            LARGE_TITLE,
            LARGE_BODY.to_string(),
            &[
                ("Grant access", cmd::OPEN_PERMISSIONS),
                ("Install instructions", cmd::INSTALL_HELP),
                ("Keep in-IDE mode", cmd::KEEP_IN_IDE),
            ],
        ),
        FallbackReason::PinChanged => notice(
            Level::Warning,
            "gleisdreieck-daemon changed since you approved it",
            "Confirm it again in Settings › Plugins to keep using the daemon.".to_string(),
            &[("Grant access", cmd::OPEN_PERMISSIONS)],
        ),
        FallbackReason::Unpinned => notice(
            Level::Warning,
            "gleisdreieck-daemon was installed after you allowed it",
            "Clear 'process:gleisdreieck-daemon' in Settings › Plugins and select it again. If the daemon is not on \
             PATH, choose its file there."
                .to_string(),
            &[("Open permissions", cmd::OPEN_PERMISSIONS)],
        ),
        FallbackReason::OtherHost { host } => notice(
            Level::Warning,
            DAEMON_TITLE,
            format!(
                "gleisdreieck-daemon for this workspace runs on {host}, which shares your home directory. Using the \
                 in-IDE engine here. Set GLEISDREIECK_STATE_DIR to a local directory or use a local home to run a \
                 daemon on this machine."
            ),
            &[show_log],
        ),
        FallbackReason::AlreadyRunning { state_dir } => notice(
            Level::Warning,
            DAEMON_TITLE,
            format!(
                "A gleisdreieck-daemon started with a different cache directory ({state_dir}) already serves this \
                 workspace. Stop it (`gleisdreieck-daemon stop`) or start it the same way as the IDE."
            ),
            &[show_log],
        ),
        FallbackReason::PathTooLong { limit } => notice(
            Level::Warning,
            DAEMON_TITLE,
            format!(
                "Cannot use gleisdreieck-daemon: your home directory path is too long for a local socket (limit \
                 {limit} characters). Using the in-IDE engine."
            ),
            &[],
        ),
        FallbackReason::UnsafeDir => notice(
            Level::Warning,
            DAEMON_TITLE,
            "~/.cache/gleisdreieck/run must be a private directory (owner only). Fix its permissions or delete it."
                .to_string(),
            &[show_log],
        ),
        FallbackReason::CrashLoop => notice(
            Level::Error,
            DAEMON_TITLE,
            "gleisdreieck-daemon stopped unexpectedly 3 times. Using the in-IDE engine for now.".to_string(),
            &[show_log, ("Retry", cmd::CONNECT)],
        ),
        FallbackReason::Incompatible { daemon, side: UpdateSide::Daemon } => notice(
            Level::Warning,
            DAEMON_TITLE,
            format!("This plugin needs a newer gleisdreieck-daemon (running: {daemon})."),
            &[("Install instructions", cmd::INSTALL_HELP)],
        ),
        FallbackReason::Incompatible { daemon, side: UpdateSide::Plugin } => notice(
            Level::Warning,
            DAEMON_TITLE,
            format!("gleisdreieck-daemon {daemon} needs a newer plugin: update the plugin."),
            &[],
        ),
        _ => return None,
    })
}

/// What `daemon-connect` shows when gleisdreieck-daemon is not installed (small repositories fall back silently, so
/// this answers the user's explicit request). The host cannot tell "not installed" from "installed after the
/// permission was allowed" (both leave the grant without a program), hence the second sentence.
pub fn not_installed_notice() -> Notice {
    notice(
        Level::Info,
        "gleisdreieck-daemon is not installed",
        "Bazel runs in the IDE. To use the daemon, install gleisdreieck-daemon. If you allowed \
         'process:gleisdreieck-daemon' before installing it, select that permission again in Settings › Plugins."
            .to_string(),
        &[("Install instructions", cmd::INSTALL_HELP), ("Open permissions", cmd::OPEN_PERMISSIONS)],
    )
}

/// The one status warning when the daemon's Bazel program changed since first use (E-11, F-m5).
pub fn bazel_changed_notice(path: &str) -> Notice {
    notice(
        Level::Warning,
        DAEMON_TITLE,
        format!("The daemon runs Bazel from {path} (changed since first use)."),
        &[("Restart daemon", cmd::RESTART)],
    )
}

/// The "analysis cache discarded" warning (S-4).
pub fn analysis_cache_notice(flag: &str) -> Notice {
    notice(
        Level::Warning,
        DAEMON_TITLE,
        format!(
            "Your sync flags ({flag}) differ from your build flags; each analysis discards Bazel's analysis cache."
        ),
        &[("Open settings", cmd::OPEN_SETTINGS)],
    )
}

/// `meta.onboarding` key of a once-per-root notification.
pub fn onboarding_key(reason: &FallbackReason, large: bool) -> String {
    let tag = match reason {
        FallbackReason::Forced => "forced",
        FallbackReason::NoIpcGrant => "no_ipc_grant",
        FallbackReason::NotInstalled => "not_installed",
        FallbackReason::NoProcessGrant => "no_process_grant",
        FallbackReason::PinChanged => "pin_changed",
        FallbackReason::Unpinned => "unpinned",
        FallbackReason::OtherHost { .. } => "other_host",
        FallbackReason::AlreadyRunning { .. } => "already_running",
        FallbackReason::PathTooLong { .. } => "path_too_long",
        FallbackReason::UnsafeDir => "unsafe_dir",
        FallbackReason::CrashLoop => "crash_loop",
        FallbackReason::Incompatible { .. } => "incompatible",
        FallbackReason::NoWorkspace => "no_workspace",
        FallbackReason::Windows => "windows",
        FallbackReason::Other(_) => "other",
    };
    format!("daemon.{tag}{}", if large { ".large" } else { "" })
}

/// Short reason for the status tooltip.
pub fn reason_text(reason: &FallbackReason) -> String {
    match reason {
        FallbackReason::Forced => "engine = inIde".into(),
        FallbackReason::NoIpcGrant => "no ipc: permission for gleisdreieck-daemon".into(),
        FallbackReason::NotInstalled => "gleisdreieck-daemon is not installed".into(),
        FallbackReason::NoProcessGrant => "gleisdreieck-daemon is not running and may not be started".into(),
        FallbackReason::PinChanged => "gleisdreieck-daemon changed since it was approved".into(),
        FallbackReason::Unpinned => {
            "gleisdreieck-daemon was installed after it was allowed; select its permission again".into()
        }
        FallbackReason::OtherHost { host } => format!("the daemon runs on {host}"),
        FallbackReason::AlreadyRunning { state_dir } => format!("a daemon with state directory {state_dir} runs"),
        FallbackReason::PathTooLong { limit } => format!("home directory path longer than {limit} characters"),
        FallbackReason::UnsafeDir => "the daemon run directory is not private".into(),
        FallbackReason::CrashLoop => "gleisdreieck-daemon stopped unexpectedly 3 times".into(),
        FallbackReason::Incompatible { daemon, .. } => format!("incompatible gleisdreieck-daemon {daemon}"),
        FallbackReason::NoWorkspace => "no Bazel workspace above the project".into(),
        FallbackReason::Windows => "the daemon is not available on Windows yet".into(),
        FallbackReason::Other(t) => t.clone(),
    }
}

/// `1203442` → `1,203,442`.
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Status tooltip line in daemon mode: "Engine: daemon 3.0.0 (pid 4242) · 1,203,442 targets · index gen 57".
pub fn engine_line_daemon(version: &str, pid: u32, targets: u64, generation: u64) -> String {
    format!("Engine: daemon {version} (pid {pid}) · {} targets · index gen {generation}", thousands(targets))
}

/// Status tooltip line in fallback mode: "Engine: in-IDE (small-repo mode) — <reason>".
pub fn engine_line_fallback(reason: &FallbackReason) -> String {
    format!("Engine: in-IDE (small-repo mode) — {}", reason_text(reason))
}

/// Status text after switching to the daemon (§7.2).
pub const CONNECTED: &str = "Bazel: connected to daemon";
/// Status while (re)connecting.
pub const CONNECTING: &str = "Bazel: connecting to daemon…";
/// Status of an `engine = daemon` root without a daemon (never falls back, §7.2).
pub const UNAVAILABLE: &str = "Bazel: daemon unavailable";

#[cfg(test)]
mod tests;
