//! Java and Kotlin language servers in a Bazel project (0.1.2; docs/research/jvm-spike.md, docs/user-guide.md
//! "Java and Kotlin"). Both engine modes: everything here works on the plugin side (host file API, language-server
//! API, the index seam).
//!
//! - After a sync or model write: asks kotlin-lsp once per session to re-import `workspace.json`
//!   (`intellij/reloadWorkspace`, capability `lsp:kotlin-lsp`; a kotlin-lsp started before the file existed never
//!   notices it otherwise), checks once per session whether the root `.gitignore` hides the language-server files
//!   (OpenIDEA drops change events of ignored files, so jdtls/pyright never reload them) and offers negation lines
//!   (command [`UNIGNORE_CMD`]), and warns about Gradle/Maven/IntelliJ build files that make the servers import
//!   another model.
//! - When a `.java`/`.kt` file is focused: a file that belongs to no synced target gets "Add to project view"
//!   (`pv-add-dir` with its directory), once per directory and session; when jdtls/kotlin-lsp is still not running
//!   [`PROBE_GRACE_MS`] after the first such file was focused (checked through `lsp:<server>`), the user is told where
//!   to install or enable it, once per session.

use crate::effects::notify;
use crate::hostio::SdkHostIo;
use crate::state::Gleisdreieck;
use gd_engine::gd_model_writers::{self as writers, kotlin_lsp};
use gd_engine::{HostIo, IoError, Level, UiAction};
use openidea_plugin::{Error, Invocation, LogLevel, host};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// Command that appends the `.gitignore` negations.
pub const UNIGNORE_CMD: &str = "gitignore-unignore";
/// kotlin-lsp's name in OpenIDEA's `languages/kotlin.toml` (capability `lsp:kotlin-lsp`).
pub const KOTLIN_LSP: &str = "kotlin-lsp";
/// jdtls' name in `languages/java.toml`.
pub const JDTLS: &str = "jdtls";
/// kotlin-lsp's re-import request (params: the initialization options, none in OpenIDEA).
pub const RELOAD_METHOD: &str = "intellij/reloadWorkspace";
/// A notification no server implements: `not-found` means the server is not running (servers ignore it otherwise).
pub const PROBE_METHOD: &str = "gleisdreieck/probe";
/// How long a server may take to start after its first file was focused before "not running" is reported.
pub const PROBE_GRACE_MS: u64 = 30_000;

/// Title of the ignored-files warning.
pub const IGNORED_TITLE: &str = "Language-server files are ignored by .gitignore";
/// Title of the competing-build-files warning.
pub const COMPETING_TITLE: &str = "Other build files compete with the Bazel model";
/// Title of the file-outside-the-targets notification.
pub const UNSYNCED_TITLE: &str = "File is not part of the synced Bazel targets";

#[derive(Default)]
struct JvmUi {
    /// Roots where kotlin-lsp has been asked to reload (or was not running).
    reloaded: BTreeSet<String>,
    /// Roots whose project files were checked after a sync.
    checked: BTreeSet<String>,
    /// (root, directory) pairs the unsynced-file notification was shown for.
    unsynced: BTreeSet<(String, String)>,
    /// (root, server) → when a file of that server was first focused.
    pending: BTreeMap<(String, &'static str), u64>,
    /// (root, server) pairs decided (running, reported or not checkable).
    decided: BTreeSet<(String, &'static str)>,
}

thread_local! {
    static STATE: RefCell<JvmUi> = RefCell::new(JvmUi::default());
}

fn with<R>(f: impl FnOnce(&mut JvmUi) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Forgets the session state (tests).
#[cfg(test)]
pub fn reset() {
    with(|s| *s = JvmUi::default());
}

/// The files the plugin wrote for `root` (meta `written`; the daemon's `ModelWritten` lands there too).
fn written(p: &Gleisdreieck, root: &str) -> BTreeSet<String> {
    let mut io = SdkHostIo::new(&p.caps);
    gd_engine::persist::Meta::load(&mut io, root).map(|m| m.written.into_keys().collect()).unwrap_or_default()
}

/// After a successful sync or model write of `root`.
pub fn after_model_job(p: &Gleisdreieck, root: &str) {
    let written = written(p, root);
    if written.contains(kotlin_lsp::WORKSPACE_JSON) {
        reload_kotlin_lsp(p, root);
    }
    let watched = written.iter().any(|f| writers::WATCHED_MODEL_FILES.contains(&f.as_str()));
    if watched && with(|s| s.checked.insert(root.to_string())) {
        check_project_files(p, root, &written);
    }
    probe_servers(p, root, crate::hostio::now_ms());
}

/// `intellij/reloadWorkspace` once per session (kotlin-lsp re-imports a changed file by itself, but not one created
/// after it started without a build model; docs/research/jvm-spike.md §3).
fn reload_kotlin_lsp(p: &Gleisdreieck, root: &str) {
    if !p.caps.has(&format!("lsp:{KOTLIN_LSP}")) || with(|s| s.reloaded.contains(root)) {
        return;
    }
    let Some(project) = host::project_of(root) else { return };
    match project.language_server_request(KOTLIN_LSP, RELOAD_METHOD, Some(r#"{"initializationOptions":{}}"#)) {
        // Not running: it reads workspace.json when it starts.
        Ok(_) | Err(Error::NotFound(_)) => {
            with(|s| s.reloaded.insert(root.to_string()));
        }
        Err(e) => host::log(LogLevel::Debug, &format!("gleisdreieck: kotlin-lsp reload: {e}")),
    }
}

/// The `.gitignore` and competing-build-file checks.
fn check_project_files(p: &Gleisdreieck, root: &str, written: &BTreeSet<String>) {
    let mut io = SdkHostIo::new(&p.caps);
    if let Ok(text) = io.read_project_file(root, ".gitignore") {
        let ignored: Vec<String> = writers::WATCHED_MODEL_FILES
            .iter()
            .filter(|f| written.contains(**f))
            .filter_map(|f| writers::gitignore_ignoring(&text, f).map(|pat| format!("{f} (by \"{pat}\")")))
            .collect();
        if !ignored.is_empty() {
            let lsp = if p.caps.has(&format!("lsp:{JDTLS}")) {
                ""
            } else {
                " Granting 'lsp:jdtls' also lets the plugin ask jdtls to reload .classpath directly."
            };
            notify(
                Some(root),
                true,
                Level::Warning,
                IGNORED_TITLE,
                &format!(
                    "{} {} ignored, and the IDE does not report changes of ignored files, so the language servers \
                     never reload them after a sync. \"Stop ignoring them\" adds negation lines (!/…) at the end of \
                     .gitignore.{lsp}",
                    ignored.join(", "),
                    if ignored.len() == 1 { "is" } else { "are" }
                ),
                &[UiAction::new("Stop ignoring them", UNIGNORE_CMD)],
            );
        }
    }
    let mut found: Vec<String> = writers::COMPETING_ROOT_FILES
        .iter()
        .filter(|f| matches!(io.project_exists(root, f), Ok(true)))
        .map(|f| (*f).to_string())
        .collect();
    for glob in ["**/pom.xml", "**/build.gradle", "**/build.gradle.kts"] {
        for f in io.find_project_files(root, glob, 3).unwrap_or_default() {
            if !found.contains(&f) && found.len() < 6 {
                found.push(f);
            }
        }
    }
    if !found.is_empty() {
        notify(
            Some(root),
            true,
            Level::Warning,
            COMPETING_TITLE,
            &format!(
                "{} found. jdtls and kotlin-lsp import a Maven, Gradle or IntelliJ project instead of the Bazel model \
                 for the directory that holds such a file (at the project root: for everything), so navigation there \
                 follows that build. Remove or rename the files you do not use, or exclude their directories in the \
                 project view.",
                found.join(", ")
            ),
            &[],
        );
    }
}

/// `gitignore-unignore`: appends `!/…` lines for the ignored language-server files.
pub fn unignore(p: &Gleisdreieck, root: &str) -> Result<Option<String>, Error> {
    if !p.caps.has("project.write") {
        notify(
            Some(root),
            true,
            Level::Warning,
            "Stop ignoring language-server files: permission needed",
            "Grant 'project.write' to let the Bazel plugin edit .gitignore.",
            &[UiAction::new("Grant access", "open-permissions")],
        );
        return Ok(None);
    }
    let mut io = SdkHostIo::new(&p.caps);
    let text = match io.read_project_file(root, ".gitignore") {
        Ok(t) => t,
        Err(IoError::NotFound(_)) => String::new(),
        Err(e) => return Err(Error::Failed(format!("cannot read .gitignore: {e}"))),
    };
    let Some(patched) = writers::gitignore_unignore_patch(&text, &writers::WATCHED_MODEL_FILES) else {
        notify(Some(root), true, Level::Info, ".gitignore is fine", "No language-server file is ignored.", &[]);
        return Ok(None);
    };
    io.write_project_file(root, ".gitignore", &patched)
        .map_err(|e| Error::Failed(format!("writing .gitignore: {e}")))?;
    notify(
        Some(root),
        true,
        Level::Info,
        "Language-server files are no longer ignored",
        "Added negation lines to .gitignore. Run Bazel: Sync Project (or restart the Java language server) so that \
         jdtls reads the current files.",
        &[UiAction::new("Sync", "sync")],
    );
    Ok(Some(".gitignore".into()))
}

/// The server of a focused file: jdtls for `.java`, kotlin-lsp for `.kt`.
fn server_of(path: &str) -> Option<&'static str> {
    match gd_core::paths::file_name(path).rsplit_once('.').map(|(_, e)| e) {
        Some("java") => Some(JDTLS),
        Some("kt") => Some(KOTLIN_LSP),
        _ => None,
    }
}

/// A `.java`/`.kt` file got the focus (`EditorFocused`).
pub fn on_editor_focused(p: &mut Gleisdreieck, path: &str) {
    on_editor_focused_at(p, path, crate::hostio::now_ms());
}

/// [`on_editor_focused`] at a given time (tests).
pub fn on_editor_focused_at(p: &mut Gleisdreieck, path: &str, now: u64) {
    let Some(server) = server_of(path) else { return };
    let Some(root) = crate::run::root_for_path(p, path) else { return };
    if !crate::events::is_bazel_root(p, &root) {
        return;
    }
    with(|s| {
        s.pending.entry((root.clone(), server)).or_insert(now);
    });
    unsynced_file(p, &root, path);
    probe_servers(p, &root, now);
}

/// "Add to project view" for a JVM file that no target of the synced index owns.
fn unsynced_file(p: &Gleisdreieck, root: &str, abs: &str) {
    let Some(rel) = crate::run::ws_rel(p, root, abs) else { return };
    let dir = gd_core::paths::parent(abs).unwrap_or(root).to_string();
    if with(|s| s.unsynced.contains(&(root.to_string(), dir.clone()))) {
        return;
    }
    let (synced, owners) = crate::daemon::backend::with_index(p, root, gd_proto::CallClass::Editor, |q| {
        let synced = matches!(
            q.dir_state("").ready(),
            Some(gd_index::DirState::Package { .. } | gd_index::DirState::Dir { has_packages_below: true })
        );
        (synced, q.targets_for_file(&rel).ready())
    });
    // Unknown (daemon busy, not indexed yet) is not "no target".
    if !synced || owners.is_none_or(|o| !o.is_empty()) {
        return;
    }
    with(|s| s.unsynced.insert((root.to_string(), dir.clone())));
    let shown = gd_core::paths::strip_root(root, &dir).filter(|d| !d.is_empty()).unwrap_or(".");
    notify(
        Some(root),
        true,
        Level::Info,
        UNSYNCED_TITLE,
        &format!(
            "No Bazel target of the last sync has {} as a source, so jdtls and kotlin-lsp know nothing about it \
             (Go to Definition does not work there). Add its directory {shown} to the project view (.bazelproject \
             directories:) and sync, or add the file to a target's srcs.",
            gd_core::paths::file_name(abs)
        ),
        &[
            UiAction { label: "Add to project view".into(), command: "pv-add-dir".into(), arg: Some(dir.clone()) },
            UiAction::new("Sync", "sync"),
        ],
    );
}

/// Reports a server that is still not running [`PROBE_GRACE_MS`] after its first file was focused.
fn probe_servers(p: &Gleisdreieck, root: &str, now: u64) {
    let due: Vec<&'static str> = with(|s| {
        s.pending
            .iter()
            .filter(|((r, srv), t0)| {
                r == root && now.saturating_sub(**t0) >= PROBE_GRACE_MS && !s.decided.contains(&(r.clone(), *srv))
            })
            .map(|((_, srv), _)| *srv)
            .collect()
    });
    for server in due {
        with(|s| s.decided.insert((root.to_string(), server)));
        if !p.caps.has(&format!("lsp:{server}")) {
            continue; // cannot tell; the user guide's troubleshooting covers it
        }
        let Some(project) = host::project_of(root) else { continue };
        if let Err(Error::NotFound(_)) = project.language_server_notify(server, PROBE_METHOD, None) {
            let (title, body) = not_running(server);
            notify(Some(root), true, Level::Warning, title, body, &[]);
        }
    }
}

/// Title and text of the "server not running" warning.
pub fn not_running(server: &str) -> (&'static str, &'static str) {
    if server == KOTLIN_LSP {
        (
            "Kotlin language server is not running",
            "kotlin-lsp is not running for this project, so Go to Definition in .kt files does nothing. Install \
             JetBrains Kotlin LSP in Settings › Languages & Frameworks › Language Servers (or brew install \
             JetBrains/utils/kotlin-lsp) and check its status there. Only kotlin-lsp reads the workspace.json this \
             plugin generates; kotlin-language-server and kmp-lsp cannot see the Bazel targets.",
        )
    } else {
        (
            "Java language server is not running",
            "jdtls is not running for this project (Go to Definition reports \"No language server available\"). \
             Open Settings › Languages & Frameworks › Language Servers: install jdtls there, or read its status \
             message. jdtls 1.63 and later needs a JDK 25 to start; with only an older JDK it shows a launch error.",
        )
    }
}

/// Command entry (`gitignore-unignore`).
pub fn run_command(p: &mut Gleisdreieck, ctx: &Invocation, root: &str) -> Result<Option<String>, Error> {
    let _ = ctx;
    unignore(p, root)
}

#[cfg(test)]
mod tests;
