//! Run/test glue (docs/DESIGN.md §3.1, §4.4, §4.5; 13b): exported configurations, launching (gutter, targets view,
//! commands, Run Anything), the `run.prepare` command (JVM debug), the test tree and rerun selection.
//!
//! The helpers below are shared by `run/**` and `ui/**` (13b): root/workspace resolution, per-root settings, the
//! chosen Bazel program and the `Common` flags of Run-window commands.

pub mod anything;
pub mod commands;
pub mod configs;
pub mod gutter;
pub mod launch;
pub mod prepare;
pub mod tests;

use crate::state::Gleisdreieck;
use gd_index::{TargetIndex, TargetSummary};
use openidea_plugin::Invocation;

/// Plugin id (D5): the prefix of full run-configuration ids `plugin:<id>:<config>`.
pub const PLUGIN_ID: &str = "gleisdreieck.bazel";

/// `plugin:gleisdreieck.bazel:<short id>` → `<short id>`; a short id is returned unchanged. Saved configurations of
/// our type (`plugin:<id>:bazel:<uuid8>`) keep `bazel:<uuid8>`.
pub fn short_config_id(config: &str) -> &str {
    config
        .strip_prefix("plugin:")
        .and_then(|r| r.strip_prefix(PLUGIN_ID))
        .and_then(|r| r.strip_prefix(':'))
        .unwrap_or(config)
}

/// The full id the IDE uses for one of our configurations.
pub fn full_config_id(short: &str) -> String {
    format!("plugin:{PLUGIN_ID}:{short}")
}

/// Normalised project root (no trailing `/`).
pub fn norm_root(root: &str) -> String {
    let n = gd_core::paths::normalize(root);
    if n.len() > 1 { n.trim_end_matches('/').to_string() } else { n }
}

/// The root of the invoking window's project.
pub fn ctx_root(ctx: &Invocation) -> Option<String> {
    ctx.project().and_then(|p| p.root().ok()).map(|r| norm_root(&r))
}

/// The known project root containing `abs` (longest match among adopted roots), else the host's answer.
pub fn root_for_path(p: &Gleisdreieck, abs: &str) -> Option<String> {
    let abs = gd_core::paths::normalize(abs);
    let known = p.roots.keys().filter(|r| gd_core::paths::is_within(r, &abs)).max_by_key(|r| r.len()).cloned();
    known.or_else(|| openidea_plugin::host::project_of(&abs).and_then(|pr| pr.root().ok()).map(|r| norm_root(&r)))
}

/// The invoking root, else the only adopted root (non-window calls such as MCP or the export).
pub fn ctx_or_only_root(p: &Gleisdreieck, ctx: &Invocation) -> Option<String> {
    ctx_root(ctx).or_else(|| if p.roots.len() == 1 { p.roots.keys().next().cloned() } else { None })
}

/// Settings of `root` (read in a call from its window, §3.3), else the global ones.
pub fn settings(p: &Gleisdreieck, root: &str) -> gd_engine::Settings {
    p.roots.get(root).map_or_else(|| p.global_settings.clone(), |u| u.settings.clone())
}

/// The granted Bazel program for the `bazelProgram` setting (`auto`: `bazel`, else `bazelisk`; §3.9).
pub fn program(p: &Gleisdreieck, s: &gd_engine::Settings) -> Option<&'static str> {
    let bazel = p.caps.has("process:bazel");
    let bazelisk = p.caps.has("process:bazelisk");
    match s.program.as_str() {
        "bazel" => bazel.then_some("bazel"),
        "bazelisk" => bazelisk.then_some("bazelisk"),
        _ if bazel => Some("bazel"),
        _ => bazelisk.then_some("bazelisk"),
    }
}

/// The program for `root`, or the user-facing reason why there is none.
pub fn program_for(p: &Gleisdreieck, root: &str) -> Result<&'static str, String> {
    program(p, &settings(p, root)).ok_or_else(|| {
        "running Bazel is not allowed: grant 'process:bazel' or 'process:bazelisk' (Settings › Plugins)".to_string()
    })
}

/// The target index of `root` (`None` before the first preload/sync).
pub fn index<'a>(p: &'a Gleisdreieck, root: &str) -> Option<&'a TargetIndex> {
    p.engine.project(root).map(|s| &s.index)
}

/// The Bazel workspace root of `root` (`bazel info workspace` once known, else the project root).
pub fn workspace_root(p: &Gleisdreieck, root: &str) -> String {
    p.engine
        .project(root)
        .and_then(|s| s.workspace_root.clone().or_else(|| s.info.as_ref().map(|i| i.workspace.clone())))
        .filter(|w| !w.is_empty())
        .map_or_else(|| root.to_string(), |w| norm_root(&w))
}

/// Workspace-relative path of an absolute path (`None` outside the workspace).
pub fn ws_rel(p: &Gleisdreieck, root: &str, abs: &str) -> Option<String> {
    let ws = workspace_root(p, root);
    let abs = gd_core::paths::normalize(abs);
    if abs == ws {
        return Some(String::new());
    }
    gd_core::paths::strip_root(&ws, &abs).map(str::to_string)
}

/// Absolute path of a workspace-relative path, only when it lies inside the project root (the host rejects
/// locations outside it).
pub fn abs_in_root(p: &Gleisdreieck, root: &str, ws_rel: &str) -> Option<String> {
    let abs = gd_core::paths::join(&workspace_root(p, root), ws_rel);
    let abs = gd_core::paths::normalize(&abs);
    gd_core::paths::is_within(root, &abs).then_some(abs)
}

/// The Run-window `Common` flags of `root`: `--color=yes` (or `no` for plugin jobs), project-view `build_flags`,
/// `extraBazelFlags` (§4.4.1).
pub fn common(p: &Gleisdreieck, root: &str, color: bool) -> gd_bazel_cli::Common {
    let view = p.engine.project(root).and_then(|s| s.view.as_ref()).map(|v| &v.view);
    gd_bazel_cli::Common {
        tool_tag: String::new(),
        color,
        build_flags: view.map(|v| v.build_flags.clone()).unwrap_or_default(),
        sync_flags: view.map(|v| v.sync_flags.clone()).unwrap_or_default(),
        debug_flags: view.map(|v| v.debug_flags.clone()).unwrap_or_default(),
        user_flags: settings(p, root).extra_flags,
    }
}

/// Bazel release of the last `bazel info` of this session.
pub fn bazel_version(p: &Gleisdreieck, root: &str) -> Option<gd_core::BazelVersion> {
    p.engine.project(root).and_then(|s| s.info.as_ref()).and_then(|i| i.release.clone())
}

/// A label as the index spells it: `@@//a:b`/`@//a:b` → `//a:b`, `//a` → `//a:a`; blanks trimmed.
pub fn norm_label(label: &str) -> String {
    gd_index::display_label(label)
}

/// Looks a label up in the index of `root`.
pub fn target<'a>(p: &'a Gleisdreieck, root: &str, label: &str) -> Option<&'a TargetSummary> {
    index(p, root).and_then(|i| i.get(&norm_label(label)))
}

/// Whether `label` (any form) is a test / a binary according to the index, else guessed from nothing (`None`).
pub fn kind_of_label(p: &Gleisdreieck, root: &str, label: &str) -> Option<(bool, bool)> {
    target(p, root, label).map(|t| (t.is_test, t.is_executable))
}

/// The absolute data (plugin) directory.
pub fn data_dir() -> Option<String> {
    openidea_plugin::host::fs::plugin_dir().ok().map(|d| norm_root(&d))
}

/// Wall-clock milliseconds since the Unix epoch (WASI clocks in the wasm build).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The `viewItem` key or plain label of a command argument: `tt://a:b` → `//a:b`; JSON `{"label": …}` too.
pub fn label_arg(arg: Option<&str>) -> Option<String> {
    let a = arg?.trim();
    if a.is_empty() {
        return None;
    }
    if a.starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(a).ok()?;
        let s = v.get("label").or_else(|| v.get("text")).and_then(|l| l.as_str())?;
        return Some(norm_label(s));
    }
    let a = ["tt:", "tb:", "tl:"].iter().find_map(|k| a.strip_prefix(k)).unwrap_or(a);
    Some(norm_label(a))
}

#[cfg(test)]
pub(crate) mod testutil;
