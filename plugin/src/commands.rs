//! Command router (docs/DESIGN.md §3.1). The routing table ([`route`], [`owner`]) is FROZEN (WP0, changes through the
//! integrator); the handlers below the marker belong to 13c (sync*, build*, write-model, …).
//!
//! `run.*|gutter|save-run-config|test-*|run-*|target-actions` → `run::commands`;
//! `view.*|status-menu|copy-label|jump-to-build|open-label` → `ui::commands`;
//! `pv-*|new-package` → `editor::run_command`; everything else → [`core`] (13c).

use crate::state::Gleisdreieck;
use openidea_plugin::{Error, Invocation};

/// Which package handles a command id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// 13b `run::commands`.
    Run,
    /// 13b `ui::commands`.
    Ui,
    /// 13a `editor::run_command`.
    Editor,
    /// 13c [`core`].
    Core,
}

/// The prefix routing table.
pub fn owner(id: &str) -> Owner {
    if id.starts_with("run.")
        || id.starts_with("test-")
        || id.starts_with("run-")
        || matches!(id, "gutter" | "save-run-config" | "target-actions")
    {
        Owner::Run
    } else if id.starts_with("view.") || matches!(id, "status-menu" | "copy-label" | "jump-to-build" | "open-label") {
        Owner::Ui
    } else if id.starts_with("pv-") || id == "new-package" {
        Owner::Editor
    } else {
        Owner::Core
    }
}

/// Entry point of `Plugin::run_command`: adoption hook (13c), then the owner's handler.
pub fn route(p: &mut Gleisdreieck, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    crate::events::adopt_invoking(p, ctx);
    match owner(id) {
        Owner::Run => crate::run::commands::run_command(p, id, ctx, arg),
        Owner::Ui => crate::ui::commands::run_command(p, id, ctx, arg),
        Owner::Editor => crate::editor::run_command(p, id, ctx, arg),
        Owner::Core => core(p, id, ctx, arg),
    }
}

// ---------------------------------------------------------------- 13c handlers (not frozen) ----------------------
//
// Command arguments: a label or target pattern (`//a:b`, `//a/...`), a targets-view key (`tt:`/`tb:`/`tl:<label>`,
// `p:<pkg>`, `d:<dir>`), the project-tree menu JSON `{"path": …, "paths": […]}` (`OI/src/features/plugins/
// uiPoints.tsx:224-227`), an absolute path, or nothing (then the selection, the active editor or a pick).

use crate::events::{self, submit};
use gd_engine::Request;
use openidea_plugin::{NotificationLevel, PickItem, host};

/// Most targets offered in the `build-target` pick.
const MAX_PICK: usize = 1000;
/// The plugin job channel (`show-log`).
pub const CHANNEL_BAZEL: &str = "Bazel";

/// sync, sync-build, sync-quick, sync-path, sync-cancel, build-*, open-project-view, load-project-view, write-model,
/// apply-ide-settings, go-configure, gitignore-add, gitignore-unignore, show-log, open-permissions, open-settings.
pub fn core(p: &mut Gleisdreieck, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    match id {
        "open-permissions" => return host::open_permissions().map(|()| None),
        "open-settings" => return host::open_settings(None).map(|()| None),
        "show-log" => return host::output_reveal(CHANNEL_BAZEL).map(|()| None),
        _ => {}
    }
    if crate::selfcheck::handles(id) {
        let root = bazel_root(p, ctx)?;
        return crate::selfcheck::run(p, ctx, &root, id, arg);
    }
    if id == crate::jvm::UNIGNORE_CMD {
        let root = bazel_root(p, ctx)?;
        return crate::jvm::run_command(p, ctx, &root);
    }
    // v3 (WP25 hook, docs/DESIGN-v3-daemon.md §9.4): daemon commands, and `sync-cancel` of a daemon-mode root.
    if crate::daemon::commands::handles(p, crate::effects::window_root(ctx).as_deref(), id) {
        return crate::daemon::commands::run(p, id, ctx, arg);
    }
    let root = bazel_root(p, ctx)?;
    match id {
        "sync" => submit(p, ctx, &root, Request::Sync { build: false }).map(|_| None),
        "sync-build" => submit(p, ctx, &root, Request::Sync { build: true }).map(|_| None),
        "sync-quick" => submit(p, ctx, &root, Request::QuickSync).map(|_| None),
        "sync-path" => {
            let patterns = selection_patterns(p, ctx, &root, arg)?;
            submit(p, ctx, &root, Request::SyncPatterns { patterns, build: false }).map(|_| None)
        }
        "sync-cancel" => cancel(p, ctx, &root),
        "build-target" => {
            let Some(target) = build_target_arg(p, &root, arg)? else { return Ok(None) };
            build(p, ctx, &root, vec![target.clone()], &format!("Build {target}"))
        }
        "build-file" => {
            let (patterns, file) = file_patterns(p, ctx, &root, arg)?;
            build(p, ctx, &root, patterns, &format!("Build targets of {file}"))
        }
        "build-path" => {
            let patterns = selection_patterns(p, ctx, &root, arg)?;
            let title = format!("Build {}", patterns.join(" "));
            build(p, ctx, &root, patterns, &title)
        }
        "build-all" => {
            let patterns = project_view_patterns(p, &root)?;
            build(p, ctx, &root, patterns, "Build project view targets")
        }
        "open-project-view" => open_project_view(p, &root),
        "load-project-view" => load_project_view(p, ctx, &root, arg),
        "write-model" => submit(p, ctx, &root, Request::WriteModel).map(|_| None),
        "apply-ide-settings" => apply_ide_settings(p, ctx, &root),
        crate::go::CMD => crate::go::configure(p, ctx, &root),
        "gitignore-add" => submit(p, ctx, &root, Request::AddGitignore).map(|_| None),
        _ => Err(Error::NotFound(format!("command {id}"))),
    }
}

/// The invoking window's Bazel root (adopted by the router), else the only Bazel root.
fn bazel_root(p: &mut Gleisdreieck, ctx: &Invocation) -> Result<String, Error> {
    let root =
        crate::run::ctx_or_only_root(p, ctx).ok_or_else(|| Error::Invalid("open a Bazel project first".to_string()))?;
    if p.roots.get(&root).is_some_and(|u| u.adopted) || events::is_bazel_root(p, &root) {
        return Ok(root);
    }
    Err(Error::Invalid(format!(
        "{root} is not a Bazel workspace (no MODULE.bazel, WORKSPACE, BUILD or .bazelproject at its root)"
    )))
}

fn build(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    patterns: Vec<String>,
    title: &str,
) -> Result<Option<String>, Error> {
    if patterns.iter().all(|t| t.starts_with('-')) {
        return Err(Error::Invalid("nothing to build".to_string()));
    }
    // A job that already runs (or waits) for this root may be writing to the build channel: clearing it now would
    // wipe that job's log, so the channel is cleared only when this build is the next to start.
    let was_busy = p.engine.busy(root);
    let queued = submit(p, ctx, root, Request::Build { patterns, title: title.to_string() })?;
    if queued.is_some() {
        // §4.3: the build channel starts empty and comes to the front for builds started from a window.
        if !was_busy {
            let _ = host::output_clear(crate::run::launch::BUILD_CHANNEL);
        }
        let _ = host::output_reveal(crate::run::launch::BUILD_CHANNEL);
    }
    Ok(None)
}

/// `sync-cancel`: cancels the running job of the root (the Bazel server may still finish it, U-6).
fn cancel(p: &mut Gleisdreieck, ctx: &Invocation, root: &str) -> Result<Option<String>, Error> {
    let Some((job, _)) = p.engine.project(root).and_then(|s| s.active_job) else {
        host::notify(NotificationLevel::Info, "Bazel", "No Bazel command is running.");
        return Ok(None);
    };
    submit(p, ctx, root, Request::Cancel(job)).map(|_| None)
}

// ---------------------------------------------------------------- arguments → patterns

/// Absolute paths of a command argument (project-tree JSON, a JSON array, an absolute path), else the selection.
pub fn arg_paths(ctx: &Invocation, arg: Option<&str>) -> Vec<String> {
    let a = arg.map(str::trim).unwrap_or("");
    let mut out: Vec<String> = Vec::new();
    if a.starts_with('{') || a.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(a) {
            let list = if v.is_array() { Some(&v) } else { v.get("paths") };
            if let Some(items) = list.and_then(serde_json::Value::as_array) {
                out.extend(items.iter().filter_map(serde_json::Value::as_str).map(str::to_string));
            }
            if out.is_empty()
                && let Some(path) = v.get("path").and_then(serde_json::Value::as_str)
            {
                out.push(path.to_string());
            }
        }
    } else if (a.starts_with('/') && !a.starts_with("//")) || a.as_bytes().get(1) == Some(&b':') {
        out.push(a.to_string());
    }
    if out.is_empty() && arg.is_none_or(|a| a.trim().is_empty()) {
        out = ctx.selected_paths();
    }
    out.into_iter().filter(|s| !s.is_empty()).map(|s| gd_core::paths::normalize(&s)).collect()
}

fn is_build_file_name(name: &str) -> bool {
    name == "BUILD" || name == "BUILD.bazel"
}

/// Whether `abs` is a directory of the root (host stat, else the BUILD index).
fn is_dir(p: &Gleisdreieck, root: &str, abs: &str) -> bool {
    match host::project_of(root).map(|pr| pr.stat(abs)) {
        Some(Ok(st)) => st.kind == openidea_plugin::FileKind::Directory,
        _ => p.build_index.get(root).is_some_and(|r| r.dir(abs) == crate::buildindex::Known::Yes),
    }
}

/// The package (workspace-relative) owning a file: the nearest package directory of the BUILD index, else of the
/// target index, else the file's directory.
fn owning_package(p: &Gleisdreieck, root: &str, abs: &str) -> Option<String> {
    let dir = gd_core::paths::parent(abs)?;
    if let Some(pkg) = p.build_index.root_for(abs).and_then(|r| r.nearest_package(dir))
        && let Some(rel) = crate::run::ws_rel(p, root, pkg)
    {
        return Some(rel);
    }
    let rel = crate::run::ws_rel(p, root, abs)?;
    if let Some(t) = crate::run::index(p, root).and_then(|i| i.targets_for_file(&rel).into_iter().next()) {
        return Some(t.package().to_string());
    }
    crate::run::ws_rel(p, root, dir)
}

/// §4.2.4 selection → patterns: directory → `//dir/...`; BUILD file → `//pkg:all`; other file → `//<owning pkg>:all`.
pub fn path_pattern(p: &Gleisdreieck, root: &str, abs: &str) -> Option<String> {
    let abs = gd_core::paths::normalize(abs);
    if !gd_core::paths::is_within(root, &abs) && crate::run::ws_rel(p, root, &abs).is_none() {
        return None;
    }
    if is_dir(p, root, &abs) {
        return crate::run::ws_rel(p, root, &abs).map(|rel| crate::run::commands::dir_pattern(&rel));
    }
    let name = abs.rsplit('/').next().unwrap_or("");
    let pkg = if is_build_file_name(name) {
        crate::run::ws_rel(p, root, gd_core::paths::parent(&abs)?)?
    } else {
        owning_package(p, root, &abs)?
    };
    Some(format!("//{}:all", pkg.trim_matches('/')))
}

/// Patterns of `sync-path` / `build-path`: view keys `p:<pkg>` / `d:<dir>` (→ `//pkg/...`), then paths, then the
/// active editor's file.
fn selection_patterns(p: &Gleisdreieck, ctx: &Invocation, root: &str, arg: Option<&str>) -> Result<Vec<String>, Error> {
    let a = arg.map(str::trim).unwrap_or("");
    if let Some(rest) = a.strip_prefix("p:").or_else(|| a.strip_prefix("d:")) {
        return Ok(vec![crate::run::commands::dir_pattern(rest.trim_start_matches("//"))]);
    }
    if a.starts_with("//") || a.starts_with('@') {
        return Ok(vec![a.to_string()]);
    }
    let mut paths = arg_paths(ctx, arg);
    if paths.is_empty()
        && let Some(e) = ctx.editor()
    {
        paths.push(gd_core::paths::normalize(&e.path()));
    }
    let mut out: Vec<String> = Vec::new();
    for path in &paths {
        if let Some(pat) = path_pattern(p, root, path)
            && !out.contains(&pat)
        {
            out.push(pat);
        }
    }
    if out.is_empty() {
        return Err(Error::Invalid("select a directory or file of the Bazel workspace".to_string()));
    }
    Ok(out)
}

/// `build-target` argument: a pattern verbatim, a label/view key normalised; without one a pick over the index.
fn build_target_arg(p: &Gleisdreieck, root: &str, arg: Option<&str>) -> Result<Option<String>, Error> {
    let a = arg.map(str::trim).unwrap_or("");
    if a.contains("...") || a.ends_with(":all") || a.ends_with(":*") || a.ends_with(":all-targets") {
        return Ok(Some(a.to_string()));
    }
    if let Some(l) = crate::run::label_arg(arg) {
        return Ok(Some(l));
    }
    let Some(index) = crate::run::index(p, root).filter(|i| !i.targets.is_empty()) else {
        return Err(Error::Failed("the project has not been synced yet (Bazel: Sync Project)".to_string()));
    };
    let items: Vec<PickItem> = index
        .targets
        .iter()
        .filter(|t| !t.external)
        .take(MAX_PICK)
        .map(|t| PickItem::new(&t.label, &t.label).description(&t.kind))
        .collect();
    host::pick("Bazel: Build Target", &items)
}

/// `build-file`: a BUILD file → `//pkg:all`; a source file → its owning targets (index). Returns the display name.
fn file_patterns(
    p: &Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    arg: Option<&str>,
) -> Result<(Vec<String>, String), Error> {
    let path = arg_paths(ctx, arg)
        .into_iter()
        .next()
        .or_else(|| ctx.editor().map(|e| gd_core::paths::normalize(&e.path())))
        .ok_or_else(|| Error::Invalid("open a file in the editor first".to_string()))?;
    let name = path.rsplit('/').next().unwrap_or("").to_string();
    let rel = crate::run::ws_rel(p, root, &path)
        .ok_or_else(|| Error::Invalid(format!("{path} is outside the Bazel workspace")))?;
    if is_build_file_name(&name) {
        let pkg = gd_core::paths::parent(&rel).unwrap_or("").trim_matches('/').to_string();
        let pkg = if rel == name { String::new() } else { pkg };
        return Ok((vec![format!("//{pkg}:all")], rel));
    }
    let labels: Vec<String> = crate::run::index(p, root)
        .map(|i| i.targets_for_file(&rel).iter().map(|t| t.label.clone()).collect())
        .unwrap_or_default();
    if labels.is_empty() {
        return Err(Error::Failed(format!("no Bazel target of the last sync contains {rel} (sync the project?)")));
    }
    Ok((labels, rel))
}

/// The package prefix of a root below its workspace: `""` or `"sub/"`.
fn package_prefix(p: &Gleisdreieck, root: &str) -> String {
    let ws = crate::run::workspace_root(p, root);
    match gd_core::paths::strip_root(&ws, root) {
        Some(rel) if !rel.is_empty() => format!("{}/", rel.trim_matches('/')),
        _ => String::new(),
    }
}

/// Absolute path of a project-relative path (project calls are unambiguous with absolute paths).
fn in_root(root: &str, rel: &str) -> String {
    gd_core::paths::join(root, &gd_core::paths::normalize(rel))
}

/// The project view of the root: the one the engine loaded in this session, else the located file loaded read-only.
pub(crate) fn current_view(p: &Gleisdreieck, root: &str) -> Option<gd_projectview::LoadedView> {
    if let Some(v) = p.engine.project(root).and_then(|s| s.view.clone()) {
        return Some(v);
    }
    let project = host::project_of(root)?;
    let main = match locate_view(p, root, &project) {
        gd_projectview::Located::Existing(main) => main,
        gd_projectview::Located::CreateDefault { .. } => return None,
    };
    let mut read = |rel: &str| project.read_file(&in_root(root, rel)).ok();
    Some(gd_projectview::load(&gd_core::paths::normalize(&main), &mut read))
}

/// `gd_projectview::locate` with the setting `projectViewFile`, else the stored override (`v1/p/<h>/pv`).
fn locate_view(p: &Gleisdreieck, root: &str, project: &openidea_plugin::Project) -> gd_projectview::Located {
    let setting = events::settings_of(p, root).project_view_file.trim().to_string();
    let override_path = if setting.is_empty() {
        host::storage::get(&gd_engine::persist::keys::pv(&gd_engine::persist::root_hash(root)))
            .ok()
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        Some(setting)
    };
    let exists = |rel: &str| project.exists(&in_root(root, rel)).unwrap_or(false);
    let mut read = |rel: &str| project.read_file(&in_root(root, rel)).ok();
    gd_projectview::locate(override_path.as_deref(), &exists, &mut read)
}

/// `build-all`: the project view's derived patterns (`//...` without a view).
fn project_view_patterns(p: &Gleisdreieck, root: &str) -> Result<Vec<String>, Error> {
    let prefix = package_prefix(p, root);
    let Some(view) = current_view(p, root) else {
        return Ok(vec![if prefix.is_empty() { "//...".to_string() } else { format!("//{prefix}...") }]);
    };
    let bi = p.build_index.get(root);
    let has_build = |dir: &str| -> Option<bool> {
        let bi = bi.filter(|b| b.packages_complete())?;
        let abs = gd_core::paths::join(root, dir);
        Some(bi.build_file_in(&abs).0 == crate::buildindex::Known::Yes || bi.packages_below(&abs).next().is_some())
    };
    let patterns = gd_projectview::derived_patterns(&view.view, &prefix, &has_build).map_err(Error::Failed)?;
    Ok(patterns.into_iter().map(|t| if t.exclude { format!("-{}", t.text) } else { t.text }).collect())
}

// ---------------------------------------------------------------- project view, IDE settings

/// `open-project-view`: opens the located view; when there is none, creates `.bazelbsp/.bazelproject` from the
/// template (with `project.write`) and opens it.
fn open_project_view(p: &mut Gleisdreieck, root: &str) -> Result<Option<String>, Error> {
    let project = host::project_of(root).ok_or_else(|| Error::NotFound(format!("project {root}")))?;
    let rel = match locate_view(p, root, &project) {
        gd_projectview::Located::Existing(main) => gd_core::paths::normalize(&main),
        gd_projectview::Located::CreateDefault { path, contents } => {
            let path = gd_core::paths::normalize(&path);
            if !p.caps.has("project.write") {
                crate::effects::notify(
                    Some(root),
                    true,
                    gd_engine::Level::Info,
                    "No project view yet",
                    &format!("Grant 'project.write' to create {path}, or create a .bazelproject file yourself."),
                    &[gd_engine::UiAction::new("Grant access", "open-permissions")],
                );
                return Ok(None);
            }
            project.write_file(&in_root(root, &path), &contents)?;
            path
        }
    };
    host::open_location(&gd_core::paths::join(root, &rel), 0, 0)?;
    Ok(None)
}

/// `load-project-view`: uses the chosen `.bazelproject` file from now on (stored override `v1/p/<h>/pv`) and offers
/// a sync. The `projectViewFile` setting still wins when set.
fn load_project_view(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    arg: Option<&str>,
) -> Result<Option<String>, Error> {
    // The file: the argument or the project-tree selection, else the active editor, else a pick of the project's
    // project views (0.2.1: from Search Everywhere the selection may be a directory, and the editor another file).
    let from_ctx = arg_paths(ctx, arg)
        .into_iter()
        .chain(ctx.editor().map(|e| gd_core::paths::normalize(&e.path())))
        .find(|p| p.ends_with(".bazelproject"));
    let path = match from_ctx {
        Some(p) => p,
        None => {
            let found = crate::world::ProjectFs::for_root(root)
                .and_then(|fs| crate::world::HostFs::find(&fs, "**/*.bazelproject", 500).ok())
                .unwrap_or_default();
            let items: Vec<PickItem> = found
                .iter()
                .filter_map(|f| gd_core::paths::strip_root(root, f).map(|r| (f, r)))
                .map(|(f, r)| PickItem::new(f, r))
                .collect();
            if items.is_empty() {
                return Err(Error::Invalid("no .bazelproject file in this project".to_string()));
            }
            match host::pick("Use this project view", &items)? {
                Some(p) => p,
                None => return Ok(None),
            }
        }
    };
    let rel = gd_core::paths::strip_root(root, &path)
        .filter(|r| !r.is_empty())
        .ok_or_else(|| Error::Invalid(format!("{path} is outside the project")))?
        .to_string();
    host::storage::set(&gd_engine::persist::keys::pv(&gd_engine::persist::root_hash(root)), &rel)?;
    let setting = events::settings_of(p, root).project_view_file;
    if !setting.trim().is_empty() && setting.trim() != rel {
        crate::effects::notify(
            Some(root),
            true,
            gd_engine::Level::Warning,
            "Bazel project view not changed",
            &format!(
                "Stored {rel}, but the setting 'projectViewFile' ({setting}) takes precedence. Clear the setting to use \
                 {rel}."
            ),
            &[gd_engine::UiAction::new("Open settings", "open-settings")],
        );
        return Ok(Some(rel));
    }
    // 0.2.1: the daemon reads the override from `root.open`; tell it now (it kept the old view before), then sync
    // with the new view in whichever engine serves the root.
    let daemon = crate::daemon::push_root_update(p, root);
    if !daemon {
        let s = events::settings_of(p, root);
        let mut io = crate::hostio::SdkHostIo::new(&p.caps);
        let tick = p.engine.refresh_run_configs(&mut io, root, &s);
        crate::effects::apply(p, root, tick.effects, ctx);
    }
    let synced = submit(p, ctx, root, Request::Sync { build: false });
    let body = match &synced {
        Ok(_) => format!("Syncing with {rel}{}.", if daemon { " (gleisdreieck-daemon)" } else { "" }),
        Err(e) => format!("The next sync uses {rel} (sync not started: {e})."),
    };
    crate::effects::notify(
        Some(root),
        true,
        gd_engine::Level::Info,
        "Bazel project view changed",
        &body,
        &[gd_engine::UiAction::new("Show log", "show-log")],
    );
    Ok(Some(rel))
}

/// `apply-ide-settings`: shows the exact `.openidea/settings.toml` change and applies it after confirmation (§4.2.6).
///
/// With Go (A22) the settings point `GOPACKAGESDRIVER` at `.bazelbsp/gopackagesdriver.sh`: the daemon writes that
/// script itself (mode 0755); in the in-IDE engine the plugin writes it and runs `chmod` first ([`crate::go`]).
fn apply_ide_settings(p: &mut Gleisdreieck, ctx: &Invocation, root: &str) -> Result<Option<String>, Error> {
    let daemon = crate::daemon::is_daemon(p, root);
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    let preview = if daemon {
        crate::daemon::commands::ide_settings_preview(p, root)
    } else {
        p.engine.ide_settings_preview(&mut io, root)
    };
    let diff = match preview {
        Ok(Some(d)) => d,
        Ok(None) => {
            host::notify(
                NotificationLevel::Info,
                "Bazel: IDE settings",
                "The recommended IDE settings are already applied.",
            );
            return Ok(None);
        }
        Err(e) => return Err(Error::Failed(e)),
    };
    let body = format!("The IDE reads these settings when the project is reopened.\n\n{diff}");
    if !host::confirm("Apply recommended IDE settings?", &body)? {
        return Ok(None);
    }
    if !daemon
        && p.caps.has("project.write")
        && let Ok(plan) = p.engine.go_configure_plan(&mut io, root)
        && plan.configured.as_deref().is_some_and(gd_engine::gd_model_writers::go::is_our_driver)
    {
        // The settings will name the driver script: write it (and make it executable) first.
        match crate::go::write_script(p, ctx, root, &plan) {
            Ok(crate::go::Chmod::Done) => {}
            Ok(chmod) => crate::effects::notify(
                Some(root),
                true,
                gd_engine::Level::Warning,
                "Make the Go packages driver executable",
                crate::go::chmod_note(&chmod, root).trim(),
                &[gd_engine::UiAction::new("Grant permissions", "open-permissions")],
            ),
            Err(e) => return Err(Error::Failed(e)),
        }
    }
    submit(p, ctx, root, Request::ApplyIdeSettings).map(|_| None)
}

#[cfg(test)]
mod core_tests;

#[cfg(test)]
mod tests {
    use super::{Owner, owner};

    /// Every command of plugin.toml §3.8 has exactly the owner the routing table of §3.1 assigns.
    #[test]
    fn routing_table() {
        let cases = [
            ("sync", Owner::Core),
            ("sync-build", Owner::Core),
            ("sync-quick", Owner::Core),
            ("sync-path", Owner::Core),
            ("sync-cancel", Owner::Core),
            ("build-target", Owner::Core),
            ("build-file", Owner::Core),
            ("build-path", Owner::Core),
            ("build-all", Owner::Core),
            ("test-target", Owner::Run),
            ("test-path", Owner::Run),
            ("run-target", Owner::Run),
            ("target-actions", Owner::Run),
            ("gutter", Owner::Run),
            ("copy-label", Owner::Ui),
            ("jump-to-build", Owner::Ui),
            ("open-label", Owner::Ui),
            ("open-project-view", Owner::Core),
            ("load-project-view", Owner::Core),
            ("pv-add-dir", Owner::Editor),
            ("pv-exclude-dir", Owner::Editor),
            ("new-package", Owner::Editor),
            ("save-run-config", Owner::Run),
            ("write-model", Owner::Core),
            ("apply-ide-settings", Owner::Core),
            ("gitignore-add", Owner::Core),
            ("go-configure", Owner::Core),
            ("self-check", Owner::Core),
            ("lsp-status", Owner::Core),
            ("self-check-open", Owner::Core),
            ("self-check-copy", Owner::Core),
            ("gitignore-unignore", Owner::Core),
            ("show-log", Owner::Core),
            ("open-permissions", Owner::Core),
            ("open-settings", Owner::Core),
            ("run.prepare", Owner::Run),
            ("status-menu", Owner::Ui),
            ("view.refresh", Owner::Ui),
        ];
        for (id, expected) in cases {
            assert_eq!(owner(id), expected, "{id}");
        }
    }
}
