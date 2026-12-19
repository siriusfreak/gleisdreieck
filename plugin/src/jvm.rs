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
//! - When a `.java`/`.kt` file is focused: a file in a directory the project view excludes gets "excluded by
//!   .bazelproject" with "Remove exclusion" (`pv-add-dir` with the excluded entry); a file that belongs to no synced
//!   target gets "Add to project view" (`pv-add-dir` with its directory) when the view does not cover its directory,
//!   else the explanation that no target has it as a source; once per directory and session. When jdtls/kotlin-lsp
//!   is still not running [`PROBE_GRACE_MS`] after the first such file was focused (checked through `lsp:<server>`),
//!   the user is told where to install or enable it, once per session.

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
/// gopls' name in `languages/go.toml`.
pub const GOPLS: &str = "gopls";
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
/// Title of the file-outside-the-project-view notification.
pub const UNSYNCED_TITLE: &str = "File is not part of the synced Bazel targets";
/// Title of the file-in-an-excluded-directory notification.
pub const EXCLUDED_TITLE: &str = "File is excluded by .bazelproject";
/// Title of the no-owning-target notification (the project view already covers the directory).
pub const NO_TARGET_TITLE: &str = "No Bazel target owns this file";

#[derive(Default)]
struct JvmUi {
    /// Per root: the `workspace.json` hash kotlin-lsp was last asked to reload (or was not running for).
    reloaded: BTreeMap<String, String>,
    /// Roots whose project files were checked after a sync.
    checked: BTreeSet<String>,
    /// (root, directory) pairs whose focused JVM file was checked since the last sync of the root.
    checked_dirs: BTreeSet<(String, String)>,
    /// (root, directory, title) of the file notifications shown.
    notified: BTreeSet<(String, String, &'static str)>,
    /// (root, server) → when a file of that server was first focused.
    pending: BTreeMap<(String, &'static str), u64>,
    /// (root, server) pairs decided (running, reported or not checkable).
    decided: BTreeSet<(String, &'static str)>,
    /// (root, labels) of the "Generated code … is not built" notifications shown.
    gensrc_notified: BTreeSet<(String, String)>,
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

/// The recorded hash of `workspace.json` of `root` (changes with every rewrite).
fn workspace_json_hash(p: &Gleisdreieck, root: &str) -> String {
    let mut io = SdkHostIo::new(&p.caps);
    gd_engine::persist::Meta::load(&mut io, root)
        .and_then(|m| m.written.get(kotlin_lsp::WORKSPACE_JSON).cloned())
        .unwrap_or_default()
}

/// After a successful sync or model write of `root`.
pub fn after_model_job(p: &Gleisdreieck, root: &str) {
    // The model, the index and the project view may have changed: focused files are checked again.
    with(|s| s.checked_dirs.retain(|(r, _)| r != root));
    let written = written(p, root);
    if written.contains(kotlin_lsp::WORKSPACE_JSON) {
        reload_kotlin_lsp(p, root);
    }
    let watched = written.iter().any(|f| writers::WATCHED_MODEL_FILES.contains(&f.as_str()));
    if watched && with(|s| s.checked.insert(root.to_string())) {
        check_project_files(p, root, &written);
    }
    probe_servers(p, root, crate::hostio::now_ms());
    if written.contains(writers::project_structure::FILE) || crate::structure::last(root).is_some() {
        crate::structure::apply(p, root);
    }
}

/// `intellij/reloadWorkspace` once per session (kotlin-lsp re-imports a changed file by itself, but not one created
/// after it started without a build model; docs/research/jvm-spike.md §3).
fn reload_kotlin_lsp(p: &Gleisdreieck, root: &str) {
    if !p.caps.has(&format!("lsp:{KOTLIN_LSP}")) {
        crate::selfcheck::record_nudge(format!("kotlin-lsp {RELOAD_METHOD}: not sent (no lsp:kotlin-lsp grant)"));
        return;
    }
    // 0.2.1: after every rewrite of workspace.json (a new project view, the first daemon sync after the in-IDE
    // engine), not once per session: kotlin-lsp kept the old modules.
    let hash = workspace_json_hash(p, root);
    if with(|s| s.reloaded.get(root) == Some(&hash)) {
        return;
    }
    let Some(project) = host::project_of(root) else { return };
    match project.language_server_request(KOTLIN_LSP, RELOAD_METHOD, Some(r#"{"initializationOptions":{}}"#)) {
        Ok(_) => {
            crate::selfcheck::record_nudge(format!("kotlin-lsp {RELOAD_METHOD}: acknowledged"));
            with(|s| s.reloaded.insert(root.to_string(), hash.clone()));
        }
        // Not running: it reads workspace.json when it starts.
        Err(Error::NotFound(_)) => {
            crate::selfcheck::record_nudge(format!("kotlin-lsp {RELOAD_METHOD}: not running (reads it at start)"));
            with(|s| s.reloaded.insert(root.to_string(), hash.clone()));
        }
        Err(e) => {
            crate::selfcheck::record_nudge(format!("kotlin-lsp {RELOAD_METHOD}: {e}"));
            host::log(LogLevel::Debug, &format!("gleisdreieck: kotlin-lsp reload: {e}"))
        }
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
        Some("go") => Some(GOPLS),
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
    generated_check(p, &root, path);
    probe_servers(p, &root, now);
}

/// Title of the "Build generated sources" notification (`{}` = the labels).
pub const GENSRC_TITLE: &str = "Generated code is not built";

/// Daemon mode: asks whether the focused file's targets or their direct dependencies miss generated code
/// (annotation processing, KSP, generated sources over the size cap; docs/DESIGN-v4-lsp.md §2.1 "Targeted build")
/// and offers "Build generated sources" once per set of labels and session. A notification until the host has
/// editor banners (H10, #8409).
fn generated_check(p: &mut Gleisdreieck, root: &str, abs: &str) {
    if !crate::daemon::is_daemon(p, root) {
        return;
    }
    let Some(rel) = gd_core::paths::strip_root(root, abs).map(str::to_string) else { return };
    let labels = crate::daemon::commands::gensrc_missing(p, root, &rel);
    if labels.is_empty() {
        return;
    }
    let key = labels.join(" ");
    if !with(|s| s.gensrc_notified.insert((root.to_string(), key.clone()))) {
        return;
    }
    let shown: Vec<&str> = labels.iter().take(3).map(String::as_str).collect();
    let more = if labels.len() > 3 { format!(" and {} more", labels.len() - 3) } else { String::new() };
    let mut action = UiAction::new("Build generated sources", crate::daemon::messages::cmd::BUILD_GENERATED);
    action.arg = Some(key);
    notify(
        Some(root),
        true,
        Level::Info,
        GENSRC_TITLE,
        &format!(
            "Generated code for {}{more} is not built, so the language servers cannot resolve it yet. \"Build \
             generated sources\" builds exactly these targets' generated code (annotation processing, KSP, \
             protoc output) with the flags of the last sync and updates the language-server files.",
            shown.join(", ")
        ),
        &[action],
    );
}

/// Why the language servers may not know a focused JVM file, from the index and the project view: the file's
/// directory is excluded by a `-dir` entry ([`EXCLUDED_TITLE`], with or without an owning target), it is outside the
/// view's `directories` and no synced target owns it ([`UNSYNCED_TITLE`], "Add to project view"), or the view covers
/// it but no target has it as a source ([`NO_TARGET_TITLE`]: the project view cannot help; there is no command that
/// creates a BUILD target, so the text says what to edit). Each directory is checked once per sync, each
/// notification shown once per directory and session.
fn unsynced_file(p: &Gleisdreieck, root: &str, abs: &str) {
    let Some(rel) = crate::run::ws_rel(p, root, abs) else { return };
    let dir = gd_core::paths::parent(abs).unwrap_or(root).to_string();
    let key = (root.to_string(), dir.clone());
    if with(|s| s.checked_dirs.contains(&key)) {
        return;
    }
    let rel_dir = gd_core::paths::parent(&rel).unwrap_or("").to_string();
    let (synced, owners, dir_state) = crate::daemon::backend::with_index(p, root, gd_proto::CallClass::Editor, |q| {
        let synced = matches!(
            q.dir_state("").ready(),
            Some(gd_index::DirState::Package { .. } | gd_index::DirState::Dir { has_packages_below: true })
        );
        let owners = if synced { q.targets_for_file(&rel).ready() } else { None };
        let dir_state = if owners.as_ref().is_some_and(Vec::is_empty) { q.dir_state(&rel_dir).ready() } else { None };
        (synced, owners, dir_state)
    });
    // Unknown (daemon busy, not indexed yet) is not "no target".
    let (true, Some(owners)) = (synced, owners) else { return };
    with(|s| s.checked_dirs.insert(key));
    let pv_dir = gd_core::paths::strip_root(root, &dir).filter(|d| !d.is_empty()).unwrap_or(".");
    let view = crate::commands::current_view(p, root);
    // No project view yet: the sync uses the default one (`directories: .`, derived targets).
    let (coverage, derive, only_derived, view_file) = match &view {
        Some(v) => (
            gd_projectview::directory_coverage(&v.view, pv_dir),
            v.view.derive_targets_from_directories,
            v.view.derive_targets_from_directories && v.view.targets.iter().all(|t| t.excluded),
            v.files.first().cloned().unwrap_or_else(|| ".bazelproject".into()),
        ),
        None => (gd_projectview::DirCoverage::Included(".".into()), true, true, ".bazelproject".into()),
    };
    let file = gd_core::paths::file_name(abs);
    let (title, body, actions) = match coverage {
        gd_projectview::DirCoverage::Excluded(entry) => {
            let owned = match owners.first() {
                Some(t) => format!(" It belongs to {}, but", t.label),
                None => String::new(),
            };
            let excluded = gd_core::paths::join(root, &entry);
            (
                EXCLUDED_TITLE,
                format!(
                    "{file} lies in {entry}, which the project view {view_file} excludes (-{entry} in directories:).\
                     {owned} {} sources there are not given to jdtls and kotlin-lsp, so Go to Definition does not \
                     work in this file and other code sees it only as a compiled library. Remove the exclusion and \
                     sync to work on it.",
                    if owned.is_empty() { "The" } else { "its" },
                ),
                vec![
                    UiAction { label: "Remove exclusion".into(), command: "pv-add-dir".into(), arg: Some(excluded) },
                    UiAction::new("Open project view", "open-project-view"),
                ],
            )
        }
        // The daemon's index knows every package: an owning target outside the view's directories is not synced
        // when all targets are derived from the directories (else `targets:` may name it).
        gd_projectview::DirCoverage::NotIncluded if owners.is_empty() || only_derived => {
            let why = match owners.first() {
                Some(t) => format!(
                    "{file} belongs to {}, but its directory is not in the project view, so the sync leaves it out and",
                    t.label
                ),
                None => format!("No Bazel target of the last sync has {file} as a source, so"),
            };
            (
                UNSYNCED_TITLE,
                format!(
                    "{why} jdtls and kotlin-lsp know nothing about it (Go to Definition does not work there). Add its \
                     directory {pv_dir} to the project view ({view_file} directories:) and sync{}.",
                    if owners.is_empty() { ", or add the file to a target's srcs" } else { "" }
                ),
                vec![
                    UiAction {
                        label: "Add to project view".into(),
                        command: "pv-add-dir".into(),
                        arg: Some(dir.clone()),
                    },
                    UiAction::new("Sync", "sync"),
                ],
            )
        }
        // Owned, and `targets:` may sync it.
        gd_projectview::DirCoverage::NotIncluded => return,
        gd_projectview::DirCoverage::Included(_) if !owners.is_empty() => return,
        gd_projectview::DirCoverage::Included(entry) => {
            let build = match dir_state {
                Some(gd_index::DirState::Package { build_file }) => build_file,
                _ => "a BUILD file".into(),
            };
            let how = if derive {
                format!(
                    "Adding it to the project view would not help: add {file} to the srcs of a target in {build} (or \
                     write a new target for it there) and sync."
                )
            } else {
                format!(
                    "derive_targets_from_directories is off, so only the targets: entries of {view_file} are synced: \
                     add the target that has {file} as a source to targets:, or add the file to the srcs of a target \
                     in {build}, and sync."
                )
            };
            (
                NO_TARGET_TITLE,
                format!(
                    "No Bazel target has {file} as a source, so jdtls and kotlin-lsp know nothing about it (Go to \
                     Definition does not work there). Its directory {pv_dir} is already part of the project view \
                     ({entry} in directories: of {view_file}). {how}"
                ),
                Vec::new(),
            )
        }
    };
    if with(|s| s.notified.insert((root.to_string(), dir.clone(), title))) {
        notify(Some(root), true, Level::Info, title, &body, &actions);
    }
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
        let running = !matches!(project.language_server_notify(server, PROBE_METHOD, None), Err(Error::NotFound(_)));
        if server == GOPLS {
            // gopls runs the packages driver on its first load; none since the Go file was focused means it started
            // without it (before the shim or the script existed).
            let focused_s = with(|s| s.pending.get(&(root.to_string(), server)).copied()).unwrap_or(now) / 1000;
            if running && gopls_without_driver(&project, root, focused_s) {
                notify(
                    Some(root),
                    true,
                    Level::Warning,
                    GOPLS_NO_DRIVER_TITLE,
                    "gopls has not used the Bazel packages driver since this Go file was opened, so imports from \
                     other Bazel packages stay red. It started before the driver was set up: restart gopls once \
                     (language-server status in the status bar) or reopen the project. Bazel: Run Self-Check tells \
                     more.",
                    &[UiAction::new("Run Self-Check", crate::selfcheck::CMD)],
                );
            }
            continue;
        }
        if !running {
            let (title, body) = not_running(server);
            notify(Some(root), true, Level::Warning, title, body, &[]);
        }
    }
}

/// Title of the "gopls runs without the driver" warning.
pub const GOPLS_NO_DRIVER_TITLE: &str = "gopls is running without the Bazel packages driver";

/// Whether the driver script has not run since `since_s` − 2 min (epoch seconds) although the project has one.
fn gopls_without_driver(project: &openidea_plugin::Project, root: &str, since_s: u64) -> bool {
    use gd_engine::gd_model_writers::go;
    if !matches!(project.exists(&gd_core::paths::join(root, go::DRIVER_REL)), Ok(true)) {
        return false;
    }
    let state = project.read_file(&gd_core::paths::join(root, go::STATE_REL)).ok();
    match state.as_deref().and_then(go::DriverState::parse) {
        Some(st) => st.start + 120 < since_s,
        None => true,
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
             message. jdtls 1.63 and later needs a JDK 25 to start (\"jdtls needs JDK 25 or newer\"): install \
             one, or pick one in Settings › Languages & Frameworks › Java › Language Server › JDK.",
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
