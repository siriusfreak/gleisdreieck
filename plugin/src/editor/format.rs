//! buildifier formatting (`formatting` kind; docs/DESIGN.md §4.8; 13a-2): one blocking `run_process` of
//! `buildifier` with the document on stdin (hirschgarten `StarlarkFormattingService`).
//!
//! - Always the whole document (buildifier has no range mode); `options` are ignored (buildifier has one style).
//! - `buildifier --path=<workspace-relative path> --type=auto` in the project root (so `.buildifier.json` and its
//!   tables are honoured); [U-10]: when buildifier rejects `--type=auto`, the call is repeated once with the type of
//!   the file name (`build|bzl|module|workspace|default`, as hirschgarten passes it). A document outside every project
//!   runs in the plugin data directory with the file-name type.
//! - Exit 0 with output → one minimal edit (common prefix and suffix trimmed); exit 0 without output or with the same
//!   text → no edits; another exit → `Error::Failed(<first stderr line>)`.
//! - Without the `process:buildifier` grant → `Error::Denied("process:buildifier")` and, once per instance, a
//!   notification with **Grant access** (command `open-permissions`, §3.7).

#[cfg(test)]
#[allow(clippy::string_slice)]
mod tests;

use crate::convert::Text;
use crate::lang::STARLARK;
use crate::state::Gleisdreieck;
use crate::world::Facts;
use gd_core::{Edit, LineIndex, TextRange, paths};
use gd_starlark_syntax::FileKind;
use openidea_plugin::language_features::FormatOptions;
use openidea_plugin::providers::Document;
use openidea_plugin::{Error, NotificationAction, NotificationLevel, Project, Range, TextEdit, host};
use std::cell::Cell;

/// The program (and the capability `process:<PROGRAM>`).
pub const PROGRAM: &str = "buildifier";
/// The capability formatting needs.
pub const CAPABILITY: &str = "process:buildifier";
/// The command behind the notification's button (13c, `host::open_permissions`).
pub const GRANT_COMMAND: &str = "open-permissions";

thread_local! {
    /// The missing-grant notification was shown (once per plugin instance; the frozen state struct has no field for
    /// it and the instance is single-threaded).
    static DENIED_NOTIFIED: Cell<bool> = const { Cell::new(false) };
}

/// buildifier's `--type` for a file name (hirschgarten `fileTypeArgument`; `REPO.bazel`/`VENDOR.bazel`, which
/// buildifier has no type for, are formatted as generic Starlark).
pub fn type_of(file_name: &str) -> &'static str {
    match gd_starlark_syntax::file_kind(file_name) {
        FileKind::Build => "build",
        FileKind::Module => "module",
        FileKind::Workspace => "workspace",
        FileKind::Extension => "bzl",
        FileKind::Repo | FileKind::Vendor => "default",
    }
}

/// The arguments: `--path=<rel>` when the file has a workspace-relative path, then `--type=<ty>`.
pub fn args(rel_path: Option<&str>, ty: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    if let Some(rel) = rel_path.filter(|r| !r.is_empty()) {
        out.push(format!("--path={rel}"));
    }
    out.push(format!("--type={ty}"));
    out
}

/// Whether buildifier rejected `--type=auto` (flag validation: "unrecognized input type auto", a usage message
/// naming the flag).
fn auto_type_rejected(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    s.contains("type") && (s.contains("auto") || s.contains("usage"))
}

/// The smallest single edit turning `old` into `new` (common prefix and suffix on char boundaries); `None` when equal.
pub fn minimal_edit(old: &str, new: &str) -> Option<Edit> {
    if old == new {
        return None;
    }
    let (ob, nb) = (old.as_bytes(), new.as_bytes());
    let mut pre = ob.iter().zip(nb).take_while(|(a, b)| a == b).count();
    while pre > 0 && !(old.is_char_boundary(pre) && new.is_char_boundary(pre)) {
        pre -= 1;
    }
    let max_suf = ob.len().min(nb.len()) - pre;
    let mut suf = ob.iter().rev().zip(nb.iter().rev()).take(max_suf).take_while(|(a, b)| a == b).count();
    while suf > 0 && !(old.is_char_boundary(ob.len() - suf) && new.is_char_boundary(nb.len() - suf)) {
        suf -= 1;
    }
    // Never split a CRLF pair of the document: a position between `\r` and `\n` has no line/column.
    let splits_crlf = |at: usize| at > 0 && ob.get(at - 1) == Some(&b'\r') && ob.get(at) == Some(&b'\n');
    if splits_crlf(pre) {
        pre -= 1;
    }
    if suf > 0 && splits_crlf(ob.len() - suf) {
        suf -= 1;
    }
    let text = new.get(pre..nb.len() - suf)?.to_string();
    let to32 = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
    Some(Edit { range: TextRange::new(to32(pre), to32(ob.len() - suf)), text })
}

/// The first non-empty stderr line (or a generic message).
fn first_line(stderr: &str, status: Option<i32>) -> String {
    let fallback = || match status {
        Some(code) => format!("buildifier failed (exit code {code})"),
        None => "buildifier was killed".to_string(),
    };
    stderr.lines().map(str::trim).find(|l| !l.is_empty()).map_or_else(fallback, str::to_string)
}

/// Shows the missing-grant notification once per instance (project-bound when possible, else in the invoking window).
fn notify_denied(project: Option<&Project>) {
    if DENIED_NOTIFIED.with(|n| n.replace(true)) {
        return;
    }
    let title = "Bazel: buildifier";
    let body = "Formatting BUILD and .bzl files needs permission to run buildifier.";
    let actions = [NotificationAction::new("Grant access", GRANT_COMMAND)];
    let shown = project.is_some_and(|p| p.notify(NotificationLevel::Warning, title, body, &actions).is_ok())
        || host::notify_with_actions(NotificationLevel::Warning, title, body, &actions).is_ok();
    if !shown {
        host::notify(NotificationLevel::Warning, title, body);
    }
}

/// One buildifier run.
fn run(project: Option<&Project>, args: &[String], stdin: &str) -> Result<openidea_plugin::ProcessOutput, Error> {
    match project {
        Some(p) => p.run_process(PROGRAM, args, Some(stdin)),
        None => host::run_process(PROGRAM, args, Some(stdin)),
    }
}

/// Formats a Starlark document with buildifier (§4.8); other languages get no edits.
pub fn format(
    p: &mut Gleisdreieck,
    doc: &Document,
    _range: Option<Range>,
    _options: FormatOptions,
) -> Result<Vec<TextEdit>, Error> {
    if doc.language != STARLARK {
        return Ok(Vec::new());
    }
    let path = paths::normalize(&doc.path);
    let name = paths::file_name(&path);
    let project = host::project_of(&path);
    let root = project.as_ref().and_then(|pr| pr.root().ok()).map(|r| paths::normalize(&r));
    let ws = Facts::of(&p.engine, root.as_deref()).workspace_root.map(paths::normalize).or_else(|| root.clone());
    let rel = ws.as_deref().and_then(|w| paths::strip_root(w, &path)).filter(|r| !r.is_empty()).unwrap_or(name);
    let primary = if project.is_some() { args(Some(rel), "auto") } else { args(Some(name), type_of(name)) };
    let mut out = match run(project.as_ref(), &primary, &doc.text) {
        Err(Error::Denied(cap)) => {
            // Only a missing grant is fixed by [Grant access]; another refusal (e.g. Restricted Mode) is just returned.
            if cap == CAPABILITY {
                notify_denied(project.as_ref());
            }
            return Err(Error::Denied(cap));
        }
        other => other?,
    };
    if out.status != Some(0) && project.is_some() && auto_type_rejected(&out.stderr) {
        out = run(project.as_ref(), &args(Some(rel), type_of(name)), &doc.text)?;
    }
    if out.status != Some(0) {
        return Err(Error::Failed(first_line(&out.stderr, out.status)));
    }
    if out.stdout.is_empty() {
        return Ok(Vec::new());
    }
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    Ok(minimal_edit(&doc.text, &out.stdout).map(|e| t.edit(&e)).into_iter().collect())
}
