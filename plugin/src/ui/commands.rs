//! `view.*`, `status-menu`, `copy-label`, `jump-to-build`, `open-label` (13b).
//!
//! - `copy-label` (HG "Copy Target Label"): the label of the argument, else the target under the caret / of the
//!   active file; without the `clipboard` grant the label is shown in a notification instead (§3.7).
//! - `jump-to-build` (HG "Jump to BUILD file"): opens the BUILD file at the rule's line (index `build_line`, else the
//!   `name = "…"` line found in the file).
//! - `open-label`: console-link JSON `{"text", "line", "argument"}` or a plain label (input box without argument);
//!   opens the rule's BUILD definition (indexed, else the `name = "…"` line of the package's BUILD file), a
//!   source-file label's file (never a directory), or a package's BUILD file.
//! - `status-menu`: the `bazel` status menu as a pick.

use crate::run;
use crate::state::Gleisdreieck;
use openidea_plugin::{Error, Invocation, NotificationLevel, PickItem, StatusMenuEntry, host};
use serde_json::Value;

pub fn run_command(
    p: &mut Gleisdreieck,
    id: &str,
    ctx: &Invocation,
    arg: Option<&str>,
) -> Result<Option<String>, Error> {
    match id {
        "copy-label" => copy_label(p, ctx, arg),
        "jump-to-build" => jump_to_build(p, ctx, arg),
        "open-label" => open_label(p, ctx, arg),
        "status-menu" => status_menu(p, ctx),
        "view.refresh" => {
            host::refresh_view(crate::ui::targets::VIEW);
            Ok(None)
        }
        _ => Err(Error::NotFound(format!("command {id}"))),
    }
}

fn root_of(p: &Gleisdreieck, ctx: &Invocation) -> Result<String, Error> {
    run::ctx_or_only_root(p, ctx).ok_or_else(|| Error::Invalid("open a Bazel project first".into()))
}

/// The label of the argument, else of the editor (picked when several).
fn label_or_editor(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    arg: Option<&str>,
    title: &str,
) -> Result<Option<String>, Error> {
    if let Some(l) = run::label_arg(arg) {
        return Ok(Some(l));
    }
    let (labels, all_of_file) = run::commands::editor_targets(p, ctx, root)?;
    match labels.as_slice() {
        [] => Err(Error::Failed("no Bazel target owns the current file (sync the project?)".into())),
        [one] => Ok(Some(one.clone())),
        many => {
            let items: Vec<PickItem> = many.iter().map(|l| PickItem::new(l, l)).collect();
            let title = if all_of_file { format!("{title} (all targets of this file)") } else { title.to_string() };
            host::pick(&title, &items)
        }
    }
}

fn copy_label(p: &mut Gleisdreieck, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    let root = root_of(p, ctx)?;
    let Some(label) = label_or_editor(p, ctx, &root, arg, "Bazel: Copy Target Label")? else { return Ok(None) };
    match host::copy_to_clipboard(&label) {
        Ok(()) => Ok(Some(label)),
        Err(Error::Denied(_)) => {
            host::notify(
                NotificationLevel::Info,
                "Bazel target label",
                &format!("{label}\n\n(Grant 'clipboard' to copy labels directly.)"),
            );
            Ok(Some(label))
        }
        Err(e) => Err(e),
    }
}

/// Where a target is defined: (absolute BUILD file, 0-based line).
pub fn definition(p: &Gleisdreieck, ctx: &Invocation, root: &str, label: &str) -> Option<(String, u32)> {
    let label = run::norm_label(label);
    let t = run::target(p, root, &label);
    let (pkg, name) = label.strip_prefix("//")?.rsplit_once(':')?;
    let build_rel = match t.and_then(|t| t.build_file.clone()) {
        Some(f) => f,
        None => build_file_of(ctx, root, &run::workspace_root(p, root), pkg)?,
    };
    let abs = run::abs_in_root(p, root, &build_rel)?;
    if let Some(line) = t.and_then(|t| t.build_line) {
        return Some((abs, line.saturating_sub(1)));
    }
    let line = name_line(ctx, root, &abs, name).unwrap_or(0);
    Some((abs, line))
}

/// `BUILD.bazel` or `BUILD` of a package (workspace-relative), probing the project.
fn build_file_of(ctx: &Invocation, root: &str, ws_root: &str, pkg: &str) -> Option<String> {
    let project = ctx.project().or_else(|| host::project_of(root))?;
    for name in ["BUILD.bazel", "BUILD"] {
        let rel = if pkg.is_empty() { name.to_string() } else { format!("{pkg}/{name}") };
        let abs = gd_core::paths::join(ws_root, &rel);
        let Some(in_root) = gd_core::paths::strip_root(root, &abs) else { continue };
        if project.exists(in_root).unwrap_or(false) {
            return Some(rel);
        }
    }
    None
}

/// 0-based line of the rule call named `name` in a BUILD file.
fn name_line(ctx: &Invocation, root: &str, abs: &str, name: &str) -> Option<u32> {
    let project = ctx.project().or_else(|| host::project_of(abs))?;
    let text = project.read_file(gd_core::paths::strip_root(root, abs)?).ok()?;
    let parse = gd_starlark_syntax::parse(&text);
    gd_starlark_syntax::query::build_targets(&parse, &text).into_iter().find(|t| t.name == name).map(|t| t.line)
}

fn jump_to_build(p: &mut Gleisdreieck, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    let root = root_of(p, ctx)?;
    let Some(label) = label_or_editor(p, ctx, &root, arg, "Bazel: Jump to BUILD File")? else { return Ok(None) };
    let (path, line) = definition(p, ctx, &root, &label)
        .ok_or_else(|| Error::Failed(format!("no BUILD definition found for {label}")))?;
    host::open_location(&path, line, 0)?;
    Ok(None)
}

/// The label text of an `open-label` argument (console-link JSON or plain text).
pub fn open_label_text(arg: &str) -> String {
    let a = arg.trim();
    if a.starts_with('{')
        && let Ok(v) = serde_json::from_str::<Value>(a)
    {
        return v.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
    }
    a.to_string()
}

fn open_label(p: &mut Gleisdreieck, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    let root = root_of(p, ctx)?;
    let text = match arg.map(open_label_text).filter(|t| !t.is_empty()) {
        Some(t) => t,
        None => match host::input("Bazel label (//package:target)", None)? {
            Some(t) if !t.trim().is_empty() => t.trim().to_string(),
            _ => return Ok(None),
        },
    };
    let label = run::norm_label(&text);
    if !label.starts_with("//") {
        return Err(Error::Failed(format!("{text}: only labels of the main repository (//package:target) open")));
    }
    if run::target(p, &root, &label).is_some()
        && let Some((path, line)) = definition(p, ctx, &root, &label)
    {
        host::open_location(&path, line, 0)?;
        return Ok(None);
    }
    if let Some((pkg, name)) = label.strip_prefix("//").and_then(|l| l.rsplit_once(':')) {
        // A rule of a package outside the index (e.g. excluded by the project view): its `name = "…"` line, before
        // a same-named path (`//broken:java` next to a directory `broken/java`).
        if let Some(build_rel) = build_file_of(ctx, &root, &run::workspace_root(p, &root), pkg)
            && let Some(build_abs) = run::abs_in_root(p, &root, &build_rel)
            && let Some(line) = name_line(ctx, &root, &build_abs, name)
        {
            host::open_location(&build_abs, line, 0)?;
            return Ok(None);
        }
        // A source-file label (`//pkg:dir/file.cc`) opens the file; a directory never does.
        let rel = if pkg.is_empty() { name.to_string() } else { format!("{pkg}/{name}") };
        if let Some(abs) = run::abs_in_root(p, &root, &rel)
            && let Some(project) = ctx.project()
            && project
                .stat(gd_core::paths::strip_root(&root, &abs).unwrap_or(&rel))
                .is_ok_and(|st| matches!(st.kind, openidea_plugin::FileKind::File | openidea_plugin::FileKind::Symlink))
        {
            host::open_location(&abs, 0, 0)?;
            return Ok(None);
        }
    }
    match definition(p, ctx, &root, &label) {
        Some((path, line)) => {
            host::open_location(&path, line, 0)?;
            Ok(None)
        }
        None => Err(Error::Failed(format!("cannot find {text} in this workspace"))),
    }
}

/// `status-menu`: the `bazel` item's menu as a pick; the chosen command runs.
fn status_menu(p: &mut Gleisdreieck, ctx: &Invocation) -> Result<Option<String>, Error> {
    let root = root_of(p, ctx)?;
    let menu = crate::ui::status::bazel_menu(p, &root);
    let items: Vec<PickItem> = menu
        .iter()
        .filter_map(|e| match e {
            StatusMenuEntry::Action { label, command, .. } => Some(PickItem::new(command, label)),
            _ => None,
        })
        .collect();
    let Some(cmd) = host::pick("Bazel", &items)? else { return Ok(None) };
    crate::commands::route(p, &cmd, ctx, None)
}

#[cfg(test)]
mod tests;
