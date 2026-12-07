//! The `ensure` bootstrap contract (docs/DESIGN-v3-daemon.md §3.3) — part of the frozen bootstrap subset (§4.11):
//! the argv the plugin passes to `process.start("gleisdreieck-daemon", …)` and the one JSON line `ensure` prints on
//! stdout (≤ 4 KiB, exit 0 or 3). Fields may only be added; the engine ignores unknown `--flags`.
//!
//! ```json
//! {"ok":true,"socket":"/Users/u/.cache/gleisdreieck/run/1a2b3c4d5e6f.sock","alias":"…/9f8e7d6c5b4a.sock",
//!  "workspace":"/src/mono","pid":4242,"version":"3.0.0","proto":{"major":1,"minor":0},"started":true,"upgrade_pending":false}
//! {"ok":false,"code":"starting","message":"…","retry_ms":250}
//! ```
//! Code-specific extras: `other_host` → `host`; `already_running` → `pid`, `state_dir`; `path_too_long` → `limit`.

use crate::ProtoVersion;
use serde::{Deserialize, Serialize};

/// The pinned launcher program name (`process:gleisdreieck-daemon`).
pub const LAUNCHER: &str = "gleisdreieck-daemon";
/// Default and hard cap of `--deadline-ms`.
pub const DEADLINE_MS: u32 = 3000;
/// Maximum length of the JSON line.
pub const LINE_MAX: usize = 4096;
/// Exit code: success (JSON printed).
pub const EXIT_OK: i32 = 0;
/// Exit code: usage error.
pub const EXIT_USAGE: i32 = 2;
/// Exit code: error (JSON printed).
pub const EXIT_ERROR: i32 = 3;

/// The argv after the program: `ensure --project <root> --proto <major> --client <client> --deadline-ms <ms> --json`.
/// `project_root` is passed exactly as the host reports it (`p12` is its raw hash, U-38).
pub fn argv(project_root: &str, proto_major: u16, client: &str, deadline_ms: u32) -> Vec<String> {
    [
        "ensure",
        "--project",
        project_root,
        "--proto",
        &proto_major.to_string(),
        "--client",
        client,
        "--deadline-ms",
        &deadline_ms.min(DEADLINE_MS).to_string(),
        "--json",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Error codes of the `ensure` line.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum EnsureCode {
    /// No `MODULE.bazel`/`REPO.bazel`/`WORKSPACE*` above the project.
    NoWorkspace,
    /// `$HOME` too long for the socket path (`limit` = [`crate::paths::max_home_len`]).
    PathTooLong,
    /// The run/state directory is not private (owner, mode, symlink).
    UnsafeDir,
    /// ≥ 3 abnormal exits within 10 min (until `ensure --force`).
    CrashLoop,
    /// The running daemon speaks an incompatible protocol major.
    Incompatible,
    /// The launcher found no engine next to it.
    EngineMissing,
    /// The workspace lock is held by another host sharing this home (`host`).
    OtherHost,
    /// A daemon with a different state directory holds the lock (`pid`, `state_dir`).
    AlreadyRunning,
    /// The deadline ran out while the server starts; retry.
    Starting,
    /// The lock could not be taken (transient); retry.
    LockFailed,
    /// Bad arguments.
    BadArgs,
    /// A code newer than this client (treated like `starting`: retry with backoff).
    #[default]
    #[serde(other)]
    Unknown,
}

impl EnsureCode {
    /// The codes that switch the root to the fallback engine (§3.3, §7.2); all others keep it `Ensuring` (retry
    /// with backoff on a later tick).
    pub fn leads_to_fallback(self) -> bool {
        matches!(
            self,
            EnsureCode::NoWorkspace
                | EnsureCode::PathTooLong
                | EnsureCode::UnsafeDir
                | EnsureCode::CrashLoop
                | EnsureCode::Incompatible
                | EnsureCode::EngineMissing
                | EnsureCode::OtherHost
                | EnsureCode::AlreadyRunning
        )
    }
}

/// The one JSON line `ensure` prints. Absent fields are not written.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct EnsureLine {
    /// Daemon reachable.
    pub ok: bool,
    /// Workspace socket (`…/run/<w12>.sock`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socket: Option<String>,
    /// Project alias (`…/run/<p12>.sock`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Canonical workspace root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Daemon pid (also for `already_running`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Engine version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Daemon protocol version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proto: Option<ProtoVersion>,
    /// This `ensure` started the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started: Option<bool>,
    /// The running engine will re-exec at idle (§3.6).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upgrade_pending: Option<bool>,
    /// Error code (`ok = false`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<EnsureCode>,
    /// Human-readable message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Retry hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_ms: Option<u32>,
    /// `other_host`: the lock holder's host id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// `already_running`: the holder's state directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_dir: Option<String>,
    /// `path_too_long`: the computed `$HOME` length limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl EnsureLine {
    /// An error line.
    pub fn error(code: EnsureCode, message: impl Into<String>) -> Self {
        EnsureLine { ok: false, code: Some(code), message: Some(message.into()), ..Default::default() }
    }

    /// The line as printed (compact JSON, no newline).
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"ok":false,"code":"bad_args"}"#.to_string())
    }

    /// The `ensure` line in a child's stdout: the last line that is a JSON object (anything else, e.g. a debug
    /// print before it, is ignored). `None` when there is none (the plugin then stays `Ensuring`).
    pub fn parse(stdout: &str) -> Option<EnsureLine> {
        stdout
            .lines()
            .rev()
            .map(str::trim)
            .filter(|l| l.starts_with('{') && l.len() <= LINE_MAX)
            .find_map(|l| serde_json::from_str(l).ok())
    }

    /// `ok = false` with a code that switches the root to the fallback.
    pub fn leads_to_fallback(&self) -> bool {
        !self.ok && self.code.is_some_and(EnsureCode::leads_to_fallback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_is_frozen() {
        assert_eq!(
            argv("/src/mono", 0, "openidea/0.1.0", 9000),
            [
                "ensure",
                "--project",
                "/src/mono",
                "--proto",
                "0",
                "--client",
                "openidea/0.1.0",
                "--deadline-ms",
                "3000",
                "--json"
            ]
        );
    }

    #[test]
    fn lines_parse_and_print() {
        let ok = r#"{"ok":true,"socket":"/Users/u/.cache/gleisdreieck/run/1a2b3c4d5e6f.sock","alias":"/Users/u/.cache/gleisdreieck/run/9f8e7d6c5b4a.sock","workspace":"/src/mono","pid":4242,"version":"3.0.0","proto":{"major":1,"minor":0},"started":true,"upgrade_pending":false}"#;
        let l = EnsureLine::parse(&format!("debug noise\n{ok}\n")).unwrap();
        assert!(l.ok);
        assert_eq!(l.pid, Some(4242));
        assert_eq!(l.proto, Some(ProtoVersion { major: 1, minor: 0 }));
        assert_eq!(l.to_line(), ok);
        assert!(!l.leads_to_fallback());

        // The launcher's frozen engine_missing line (tools/gd-launcher).
        let missing = EnsureLine::parse(
            r#"{"ok":false,"code":"engine_missing","message":"launcher not implemented yet (WP22)","retry_ms":0}"#,
        )
        .unwrap();
        assert_eq!(missing.code, Some(EnsureCode::EngineMissing));
        assert!(missing.leads_to_fallback());

        let starting = EnsureLine::parse(r#"{"ok":false,"code":"starting","retry_ms":250,"new_field":[1]}"#).unwrap();
        assert!(!starting.leads_to_fallback());
        assert_eq!(starting.retry_ms, Some(250));
        let future = EnsureLine::parse(r#"{"ok":false,"code":"quantum_flux"}"#).unwrap();
        assert_eq!(future.code, Some(EnsureCode::Unknown));
        assert!(!future.leads_to_fallback());
        assert_eq!(EnsureLine::parse(""), None);
        assert_eq!(EnsureLine::parse("Killed\n"), None);

        let other = EnsureLine { host: Some("h-2".into()), ..EnsureLine::error(EnsureCode::OtherHost, "m") };
        assert_eq!(other.to_line(), r#"{"ok":false,"code":"other_host","message":"m","host":"h-2"}"#);
        for code in [
            EnsureCode::NoWorkspace,
            EnsureCode::PathTooLong,
            EnsureCode::UnsafeDir,
            EnsureCode::CrashLoop,
            EnsureCode::Incompatible,
            EnsureCode::EngineMissing,
            EnsureCode::OtherHost,
            EnsureCode::AlreadyRunning,
        ] {
            assert!(code.leads_to_fallback(), "{code:?}");
        }
        for code in [EnsureCode::Starting, EnsureCode::LockFailed, EnsureCode::BadArgs, EnsureCode::Unknown] {
            assert!(!code.leads_to_fallback(), "{code:?}");
        }
    }
}
