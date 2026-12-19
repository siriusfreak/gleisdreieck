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

/// `self-check-copy` argument: copy without asking about the report's age.
pub const COPY_ANYWAY: &str = "anyway";
/// A report older than this is copied only after asking (5 min).
pub const STALE_MS: u64 = 5 * 60_000;

/// Command entry (`arg`: the command argument).
pub fn run(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    id: &str,
    arg: Option<&str>,
) -> Result<Option<String>, Error> {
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
                    let now = crate::daemon::sys::now_ms();
                    let age_ms = gd_proto::methods::self_check_ran_at_ms(text).map(|at| now.saturating_sub(at));
                    // 0.2.1: the user pasted the same old report twice. An old report (or one without a run time) is
                    // copied only after asking.
                    if arg != Some(COPY_ANYWAY) && age_ms.is_none_or(|a| a > STALE_MS) {
                        let age = age_ms.map_or("of unknown age".to_string(), |a| format!("{} min old", a / 60_000));
                        notify(
                            Some(root),
                            true,
                            Level::Info,
                            &format!("The self-check report is {age}"),
                            "Run the self-check again for a current report (then copy it from its notification), or \
                             copy this one.",
                            &[
                                UiAction::new("Run Self-Check", CMD),
                                UiAction {
                                    label: "Copy anyway".into(),
                                    command: COPY_CMD.into(),
                                    arg: Some(COPY_ANYWAY.into()),
                                },
                            ],
                        );
                        return Ok(None);
                    }
                    let text = gd_proto::methods::self_check_with_age(text, now);
                    host::copy_to_clipboard(&text)?;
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
    // A command decides a pending engine choice first (0.2.1: right after opening, the self-check failed with "not
    // connected to gleisdreieck-daemon" while `ensure` was still pending).
    let starting = crate::daemon::advance_pending(p, ctx, root);
    if !crate::daemon::is_daemon(p, root) || starting {
        return local(p, ctx, root, active, starting);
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

/// One line of the in-IDE report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// `OK`, `WARN`, `FAIL` or `SKIP` (needs the daemon).
    pub status: &'static str,
    /// Check name.
    pub check: &'static str,
    /// What was found.
    pub detail: String,
}

fn line(status: &'static str, check: &'static str, detail: impl Into<String>) -> Line {
    Line { status, check, detail: detail.into() }
}

/// Files of the model the sync writes (root-relative), as the self-check lists them.
const MODEL_FILES: [&str; 7] = [
    ".bazelbsp/.bazelproject",
    ".classpath",
    "workspace.json",
    "java-analyzer.toml",
    "pyrightconfig.json",
    ".bazelbsp/gopackagesdriver.sh",
    ".bazelbsp/project-structure.json",
];

/// The checks the plugin can run without gleisdreieck-daemon (0.2.1): engine and daemon state, grants, the last sync,
/// the model files, Project Structure, the document index, the focused file's targets and the language servers.
/// The active checks (the Go packages driver run like gopls, headless java-analyzer/kotlin-lsp on the focused file)
/// are listed as needing the daemon.
pub fn local_lines(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, starting: bool) -> Vec<Line> {
    let mut out = Vec::new();
    let mode = crate::daemon::bootstrap::mode(p, root);
    let sync = crate::world::local_sync_state(p, root);
    let large = sync.as_ref().is_some_and(|s| s.2);
    let reason = match &mode {
        crate::state::Mode::Fallback(r) => crate::daemon::messages::reason_text(r),
        _ if starting => "gleisdreieck-daemon is starting".to_string(),
        m => format!("{m:?}"),
    };
    // 0.2.2: a plugin/daemon version mismatch is a warning with both versions and the update, never "OK".
    let mismatch = matches!(&mode, crate::state::Mode::Fallback(crate::state::FallbackReason::Incompatible { .. }));
    out.push(line(if large || mismatch { "WARN" } else { "OK" }, "engine", format!("in-IDE engine ({reason})")));
    if large {
        out.push(line(
            "WARN",
            "repository size",
            "large: the in-IDE engine indexes only part of it; use gleisdreieck-daemon",
        ));
    }
    let missing: Vec<&str> = GRANTS.iter().copied().filter(|g| !p.caps.has(g)).collect();
    let bazel = p.caps.has("process:bazel") || p.caps.has("process:bazelisk");
    let output_base = p.caps.has("fs.read:~/.cache/bazel") || p.caps.has("fs.read:/private/var/tmp");
    let essential_missing = !bazel || !p.caps.has("project.write") || !output_base;
    out.push(line(
        if essential_missing { "WARN" } else { "OK" },
        "permissions",
        if missing.is_empty() { "all granted".to_string() } else { format!("not granted: {}", missing.join(", ")) },
    ));
    match &sync {
        Some((text, failed, _, targets)) => out.push(line(
            if failed.is_some() {
                "FAIL"
            } else if *targets == 0 {
                "WARN"
            } else {
                "OK"
            },
            "last sync",
            match failed {
                Some(m) => format!("{text}: {}", m.lines().next().unwrap_or_default()),
                None => format!("{text}, {targets} targets"),
            },
        )),
        None => out.push(line("WARN", "last sync", "no sync in this session")),
    }
    let fs = crate::editor::starlark::host_fs(root);
    let present: Vec<&str> = MODEL_FILES
        .iter()
        .copied()
        .filter(|f| matches!(fs.stat(&gd_core::paths::join(root, f)), Ok(Some(false))))
        .collect();
    out.push(line(
        if present.is_empty() { "WARN" } else { "OK" },
        "model files",
        if present.is_empty() { "none yet (sync first; needs project.write)".to_string() } else { present.join(", ") },
    ));
    let (edited, stale, jars) = {
        let mut io = crate::hostio::SdkHostIo::new(&p.caps);
        (
            gd_engine::edited_model_files(&mut io, root),
            gd_engine::stale_model_files(&mut io, root),
            gd_engine::jars_on_disk(&mut io, root),
        )
    };
    if !stale.is_empty() {
        // 0.2.2: e.g. a java-analyzer.toml the daemon wrote before the in-IDE engine took over (it was called OK).
        out.push(line(
            "WARN",
            "model files stale",
            format!(
                "{}: not written by the in-IDE engine's last sync (an older sync, or gleisdreieck-daemon, wrote {}); \
                 run Bazel: Sync Project",
                stale.join(", "),
                if stale.len() == 1 { "it" } else { "them" }
            ),
        ));
    }
    if !jars.is_empty() {
        let missing: u32 = jars.iter().map(|c| c.missing).sum();
        let unknown: u32 = jars.iter().map(|c| c.unknown).sum();
        let per: Vec<String> = jars
            .iter()
            .map(|c| {
                let u = if c.unknown > 0 { format!(", {} unknown", c.unknown) } else { String::new() };
                format!("{} {}/{} missing{u}", c.file, c.missing, c.total)
            })
            .collect();
        out.push(line(
            if missing > 0 {
                "FAIL"
            } else if unknown > 0 {
                "WARN"
            } else {
                "OK"
            },
            "library jars",
            if missing > 0 {
                format!("JARS_MISSING: {}. {}", per.join("; "), gd_engine::gd_model_writers::jars::JARS_MISSING_FIX)
            } else {
                per.join("; ")
            },
        ));
    }
    if !edited.is_empty() {
        out.push(line(
            "WARN",
            "model files edited",
            format!(
                "{}: edited after the plugin wrote {}, so every sync keeps {} as is; {}",
                edited.join(", "),
                if edited.len() == 1 { "it" } else { "them" },
                if edited.len() == 1 { "it" } else { "them" },
                gd_engine::gd_model_writers::HAND_BACK
            ),
        ));
    }
    if let Some(o) = crate::structure::last(root) {
        out.push(line(
            if matches!(o, crate::structure::Outcome::Failed(_)) { "WARN" } else { "OK" },
            "project structure",
            o.line(),
        ));
    }
    let (files, anchors, degraded) = p.nav_budget.stats(root);
    out.push(line(
        if degraded > 0 { "WARN" } else { "OK" },
        "document index",
        if degraded > 0 {
            format!(
                "{files} files, {anchors} anchors; {degraded} files got definitions only or nothing (OpenIDEA keeps \
                 {} files and {} anchors per plugin and project)",
                crate::navindex::HOST_MAX_FILES,
                crate::navindex::HOST_MAX_ASSOCIATIONS
            )
        } else {
            format!("{files} files, {anchors} anchors")
        },
    ));
    match focused_file(ctx, root) {
        Some(rel) if gd_proto::methods::self_check_file_kind(&rel) != "source" => out.push(line(
            "SKIP",
            "focused file",
            format!(
                "{rel}: a {} file, not a source of a target",
                gd_proto::methods::self_check_file_kind(&rel).replace('_', " ")
            ),
        )),
        Some(rel) => {
            let abs = gd_core::paths::join(root, &rel);
            let ws_rel = crate::run::ws_rel(p, root, &abs).unwrap_or(rel.clone());
            let owners = crate::daemon::backend::with_index(p, root, gd_proto::CallClass::Command, |q| {
                q.targets_for_file(&ws_rel).ready().map(|t| t.len())
            });
            out.push(match owners {
                Some(0) => line("WARN", "focused file", format!("{rel}: no target of the last sync contains it")),
                Some(n) => line("OK", "focused file", format!("{rel}: in {n} target(s)")),
                None => line("WARN", "focused file", format!("{rel}: unknown (no index yet)")),
            });
        }
        None => out.push(line("SKIP", "focused file", "no file open in the editor")),
    }
    for s in SERVERS {
        let st = server_state(p, root, s);
        out.push(line(if st.ends_with("=running") { "OK" } else { "SKIP" }, "language server", st));
    }
    for n in nudges() {
        out.push(line("OK", "recent", n));
    }
    out.push(line(
        "SKIP",
        "needs gleisdreieck-daemon",
        "the Go packages driver run (like gopls), java-analyzer/kotlin-lsp started headless on the focused file, \
         Bazel helper checks",
    ));
    out
}

fn local(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    active: bool,
    starting: bool,
) -> Result<Option<String>, Error> {
    let lines = local_lines(p, ctx, root, starting);
    let mut text = format!("[gleisdreieck] Bazel self-check (in-IDE{}): {root}\n", if active { "" } else { ", quick" });
    for l in &lines {
        text.push_str(&format!("  {:<4} {:<18} {}\n", l.status, l.check, l.detail));
    }
    let _ = host::output_append(crate::commands::CHANNEL_BAZEL, &text);
    let _ = host::output_reveal(crate::commands::CHANNEL_BAZEL);
    let problems: Vec<&Line> = lines.iter().filter(|l| l.status == "FAIL" || l.status == "WARN").collect();
    let level = if lines.iter().any(|l| l.status == "FAIL") { Level::Warning } else { Level::Info };
    let mut body = if problems.is_empty() {
        "Everything the plugin can check without gleisdreieck-daemon is fine.".to_string()
    } else {
        problems.iter().take(3).map(|l| format!("{}: {}", l.check, l.detail)).collect::<Vec<_>>().join("; ")
    };
    body.push_str(" The active checks (Go packages driver, headless language servers) need gleisdreieck-daemon.");
    let mut actions = vec![UiAction::new("Show report", "show-log")];
    let reason = match crate::daemon::bootstrap::mode(p, root) {
        crate::state::Mode::Fallback(r) => Some(r),
        _ => None,
    };
    if matches!(
        reason,
        Some(
            crate::state::FallbackReason::NotOnPath
                | crate::state::FallbackReason::Unpinned
                | crate::state::FallbackReason::PinChanged
                | crate::state::FallbackReason::NoIpcGrant
                | crate::state::FallbackReason::NoProcessGrant
        )
    ) || problems.iter().any(|l| l.check == "permissions")
    {
        actions.push(UiAction::new("Open permissions", crate::daemon::messages::cmd::OPEN_PERMISSIONS));
    }
    actions.push(UiAction::new("Install daemon", crate::daemon::messages::cmd::INSTALL_HELP));
    let title =
        format!("Bazel self-check (in-IDE): {} problem{}", problems.len(), if problems.len() == 1 { "" } else { "s" });
    notify(Some(root), true, level, &title, &body, &actions);
    Ok(None)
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

    /// The user's report of 0.2.0: without gleisdreieck-daemon "Bazel: Run Self-Check" did nothing useful. It now runs
    /// the in-IDE checks, writes them to the Bazel output channel and notifies with a summary and what needs the
    /// daemon; never silent.
    #[test]
    fn without_the_daemon_the_self_check_runs_in_the_ide() {
        use crate::run::testutil::{ALL_CAPS, ROOT, plugin};
        use openidea_plugin::mock::MockHost;
        let host = MockHost::install().with_capabilities(ALL_CAPS);
        host.add_file(&gd_core::paths::join(ROOT, ".classpath"), "<classpath/>");
        // A record of another content (the daemon's write, on the shared ledger): the user edited it afterwards.
        let shared = std::collections::BTreeMap::from([(".classpath".to_string(), 1u64)]);
        let ledger = gd_engine::gd_model_writers::ledger::FILE;
        host.add_file(&gd_core::paths::join(ROOT, ledger), &gd_engine::gd_model_writers::ledger::render(&shared));
        host.open_editor(&gd_core::paths::join(ROOT, "java/app/Main.java"), "java", "class Main {}", &[]);
        let mut p = plugin(ALL_CAPS);
        let ctx = host.invocation();
        for (id, quick) in [(CMD, false), (STATUS_CMD, true)] {
            let before = host.notifications().len();
            assert_eq!(run(&mut p, &ctx, ROOT, id, None).unwrap(), None);
            let n = host.notifications();
            assert_eq!(n.len(), before + 1, "{id}: one notification");
            let last = n.last().unwrap();
            assert!(last.title.starts_with("Bazel self-check (in-IDE): "), "{last:?}");
            assert!(last.body.contains("need gleisdreieck-daemon"), "{last:?}");
            let out = host.output().get(crate::commands::CHANNEL_BAZEL).cloned().unwrap_or_default();
            assert!(out.contains(if quick { "(in-IDE, quick)" } else { "(in-IDE)" }), "{out}");
            for check in ["engine", "permissions", "last sync", "model files", "document index", "focused file"] {
                assert!(out.contains(check), "{check} in {out}");
            }
            assert!(out.contains(".classpath"), "{out}");
            assert!(out.contains("model files edited") && out.contains("Regenerate Language Server Files"), "{out}");
            assert!(out.contains("java/app/Main.java"), "{out}");
        }
    }

    /// The user pasted the same old shareable report twice. Copy asks first when the report is older than 5 minutes
    /// (or has no run time); "Copy anyway" copies it with its age instead of the run time.
    #[test]
    fn an_old_report_is_copied_only_after_asking_and_with_its_age() {
        use crate::run::testutil::{ALL_CAPS, ROOT, plugin};
        use gd_proto::methods::SELF_CHECK_TXT_MARKER;
        use openidea_plugin::mock::MockHost;
        let host = MockHost::install().with_capabilities(ALL_CAPS);
        let mut p = plugin(ALL_CAPS);
        let ctx = host.invocation();
        let now = crate::daemon::sys::now_ms();
        let report = |at: u64| {
            format!(
                "{SELF_CHECK_TXT_MARKER}\n\n(shareable)\n\nrun: plugin=0.2.1 daemon=0.2.1 ran_at_ms={at}\n1 passed\n"
            )
        };
        let file = gd_core::paths::join(ROOT, REPORT_TXT);
        host.add_file(&file, &report(now.saturating_sub(20 * 60_000)));
        assert_eq!(run(&mut p, &ctx, ROOT, COPY_CMD, None).unwrap(), None);
        assert_eq!(host.clipboard(), None, "not copied without asking");
        assert!(host.notifications().last().unwrap().title.contains("20 min old"));
        run(&mut p, &ctx, ROOT, COPY_CMD, Some(COPY_ANYWAY)).unwrap();
        let copied = host.clipboard().expect("copied");
        assert!(copied.contains("ran 20 min ago") && !copied.contains("ran_at_ms"), "{copied}");
        // A fresh report is copied at once.
        host.add_file(&file, &report(now.saturating_sub(30_000)));
        run(&mut p, &ctx, ROOT, COPY_CMD, None).unwrap();
        assert!(host.clipboard().unwrap().contains("ran 30 s ago"));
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
