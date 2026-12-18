//! "Bazel: Run Self-Check" (`self-check`) and "Bazel: Language Support Status" (`lsp-status`, the quick form): the
//! plugin collects what only it knows (version, grants, which language servers run, its nudge results, the focused
//! file) and asks gleisdreieck-daemon to check the setup actively (`selfcheck.start`,
//! crates/gd-daemon/src/sync/selfcheck.rs). The daemon writes `.bazelbsp/self-check.md` (with names) and
//! `.bazelbsp/self-check.txt` (the shareable report: built only from fixed check names, status codes, counts, tool
//! versions and salted path hashes, ≤ 20 KB; no diagnostics or names), then notifies with "Open report"
//! (`self-check-open`) and "Copy report" (`self-check-copy`). "Copy report" copies the file only when its first line
//! is the shareable renderer's marker with the current format version; a report of 0.1.4 (with names) or any other
//! file is refused with an offer to run the self-check again.

use crate::effects::notify;
use crate::state::Gleisdreieck;
use gd_engine::{Level, UiAction};
use openidea_plugin::{Error, Invocation, host};
use std::cell::RefCell;

/// The full check.
pub const CMD: &str = "self-check";
/// The quick form (files and state only, no Bazel run and no headless servers).
pub const STATUS_CMD: &str = "lsp-status";
/// Opens the report.
pub const OPEN_CMD: &str = "self-check-open";
/// Copies the shareable report (only one with the current format marker).
pub const COPY_CMD: &str = "self-check-copy";
/// The report files (`gd_daemon::sync::selfcheck`).
pub const REPORT_MD: &str = ".bazelbsp/self-check.md";
/// The text to paste into a bug report.
pub const REPORT_TXT: &str = ".bazelbsp/self-check.txt";

/// Language servers the report asks about (`lsp:<name>` grants).
pub const SERVERS: [&str; 4] = gd_proto::methods::SELF_CHECK_SERVERS;
/// Grants the report lists.
const GRANTS: [&str; 10] = gd_proto::methods::SELF_CHECK_GRANTS;

thread_local! {
    static NUDGES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Records a nudge result for the report (bounded).
pub fn record_nudge(line: String) {
    NUDGES.with(|n| {
        let mut n = n.borrow_mut();
        if n.len() >= 20 {
            n.remove(0);
        }
        n.push(line);
    });
}

fn nudges() -> Vec<String> {
    NUDGES.with(|n| n.borrow().clone())
}

/// What "Copy report" may do with the saved report file.
#[derive(Debug, PartialEq, Eq)]
enum Copy<'a> {
    /// Written by the daemon's shareable renderer of this format: copied as is.
    Shareable(&'a str),
    /// Anything else (0.1.4's report with names, a hand-edited or foreign file, an oversized file): never copied.
    Legacy,
}

/// Accepts only a report whose first line is the shareable renderer's marker
/// (`gd_proto::methods::SELF_CHECK_TXT_MARKER`, with the format version) and whose size is within the renderer's
/// bound (20 KB).
fn shareable(text: &str) -> Copy<'_> {
    if text.len() <= MAX_TXT
        && gd_proto::methods::self_check_report_is_current(text, gd_proto::methods::SELF_CHECK_TXT_MARKER)
    {
        Copy::Shareable(text)
    } else {
        Copy::Legacy
    }
}

/// The renderer's bound of the shareable report (`gd_daemon::sync::selfcheck::MAX_TXT`).
const MAX_TXT: usize = 20 * 1024;

/// Whether `id` is one of this module's commands.
pub fn handles(id: &str) -> bool {
    matches!(id, CMD | STATUS_CMD | OPEN_CMD | COPY_CMD)
}

/// A language server's state as the plugin sees it.
pub fn server_state(p: &Gleisdreieck, root: &str, server: &str) -> String {
    if !p.caps.has(&format!("lsp:{server}")) {
        return format!("{server}=unknown (no lsp:{server} grant)");
    }
    let Some(project) = host::project_of(root) else { return format!("{server}=unknown") };
    match project.language_server_notify(server, crate::jvm::PROBE_METHOD, None) {
        Ok(()) => format!("{server}=running"),
        Err(Error::NotFound(_)) => format!("{server}=not running"),
        Err(e) => format!("{server}=unknown ({e})"),
    }
}

/// The focused editor's file, root-relative.
fn focused_file(ctx: &Invocation, root: &str) -> Option<String> {
    let path = gd_core::paths::normalize(&ctx.editor()?.path());
    let rel = path.strip_prefix(root.trim_end_matches('/'))?.trim_start_matches('/');
    (!rel.is_empty()).then(|| rel.to_string())
}

/// Command entry.
pub fn run(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, id: &str) -> Result<Option<String>, Error> {
    match id {
        OPEN_CMD => {
            let path = gd_core::paths::join(root, REPORT_MD);
            host::open_location(&path, 0, 0).map(|()| None)
        }
        COPY_CMD => {
            let Some(project) = host::project_of(root) else { return Err(Error::NotFound("project".into())) };
            let read = project.read_file(&gd_core::paths::join(root, REPORT_TXT));
            match read.as_deref().map(shareable) {
                Ok(Copy::Shareable(text)) => {
                    host::copy_to_clipboard(text)?;
                    notify(
                        Some(root),
                        true,
                        Level::Info,
                        "Self-check report copied",
                        &format!(
                            "{} KB on the clipboard: check names, status codes, counts, tool versions and hashed \
                             paths only. It has no source code, diagnostics or module, symbol, target or file \
                             names (those stay in Open report). Read it before you paste it into a public bug \
                             report.",
                            text.len().div_ceil(1024)
                        ),
                        &[],
                    );
                    Ok(None)
                }
                Ok(Copy::Legacy) => {
                    notify(
                        Some(root),
                        true,
                        Level::Warning,
                        "Self-check report not copied",
                        "The saved report was not written by this version's shareable format (a report of \
                         gleisdreieck 0.1.4 or older can contain module, symbol and file names). Nothing was \
                         copied. Run the self-check again to write a shareable report.",
                        &[UiAction::new("Run Self-Check", CMD)],
                    );
                    Ok(None)
                }
                Err(_) => {
                    notify(
                        Some(root),
                        true,
                        Level::Info,
                        "No self-check report yet",
                        "Run Bazel: Run Self-Check first.",
                        &[UiAction::new("Run Self-Check", CMD)],
                    );
                    Ok(None)
                }
            }
        }
        _ => start(p, ctx, root, id == CMD),
    }
}

fn start(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, active: bool) -> Result<Option<String>, Error> {
    if !crate::daemon::is_daemon(p, root) {
        notify(
            Some(root),
            true,
            Level::Info,
            "The self-check needs gleisdreieck-daemon",
            "The in-IDE engine cannot run Bazel helpers or language servers outside the IDE. Install \
             gleisdreieck-daemon (brew install siriusfreak/tap/gleisdreieck-daemon, or install.sh), then run the \
             self-check again.",
            &[UiAction::new("How to install", crate::daemon::messages::cmd::INSTALL_HELP)],
        );
        return Ok(None);
    }
    let params = gd_proto::methods::SelfCheckParams {
        root: root.to_string(),
        file: focused_file(ctx, root),
        active,
        reveal: false,
        plugin_version: env!("CARGO_PKG_VERSION").to_string(),
        host: "OpenIDEA plugin API 1.24+".to_string(),
        grants: GRANTS.iter().map(|g| if p.caps.has(g) { g.to_string() } else { format!("!{g}") }).collect(),
        servers: SERVERS.iter().map(|s| server_state(p, root, s)).collect(),
        nudges: nudges(),
    };
    let r = crate::daemon::commands::self_check(p, ctx, root, &params);
    if r.is_ok() {
        notify(
            Some(root),
            true,
            Level::Info,
            if active { "Bazel self-check started" } else { "Checking language support" },
            if active {
                "Runs the Go packages driver like gopls and starts java-analyzer/kotlin-lsp headless on the focused \
                 file; this can take a few minutes on a large repository. A notification follows."
            } else {
                "Reads the language-server files and their state; a notification follows."
            },
            &[],
        );
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_accepts_only_the_current_shareable_format() {
        use gd_proto::methods::{SELF_CHECK_MD_MARKER, SELF_CHECK_TXT_MARKER};
        let ok = format!("{SELF_CHECK_TXT_MARKER}\n\n(shareable: …)\n\n1 passed, 0 failed, 1 checks\n");
        assert_eq!(shareable(&ok), Copy::Shareable(&ok));
        // 0.1.4's report (raw names, no marker), the full report, an empty or foreign file: refused.
        let legacy = "# gleisdreieck self-check\n\n(redacted: …)\n## FAIL x\n- module PaymentsBackend\n";
        assert_eq!(shareable(legacy), Copy::Legacy);
        assert_eq!(shareable(&format!("{SELF_CHECK_MD_MARKER}\n")), Copy::Legacy);
        assert_eq!(shareable(""), Copy::Legacy);
        assert_eq!(shareable(&format!("note\n{SELF_CHECK_TXT_MARKER}\n")), Copy::Legacy);
        // Another format version of the marker.
        let older = SELF_CHECK_TXT_MARKER.replace("format 2", "format 1");
        assert_eq!(shareable(&format!("{older}\n")), Copy::Legacy);
        // Larger than the renderer ever writes.
        let big = format!("{SELF_CHECK_TXT_MARKER}\n{}", "x".repeat(MAX_TXT));
        assert_eq!(shareable(&big), Copy::Legacy);
    }

    #[test]
    fn commands_and_nudges() {
        assert!(handles(CMD) && handles(STATUS_CMD) && handles(OPEN_CMD) && handles(COPY_CMD) && !handles("sync"));
        for i in 0..25 {
            record_nudge(format!("n{i}"));
        }
        let n = nudges();
        assert_eq!(n.len(), 20);
        assert_eq!(n.last().map(String::as_str), Some("n24"));
    }
}
