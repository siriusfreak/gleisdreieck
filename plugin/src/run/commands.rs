//! Run-related commands: `run.*`, `gutter`, `save-run-config`, `test-*`, `run-*`, `target-actions` (13b).
//!
//! Arguments: a label (`//a:b`), a targets-view item key (`tt:<label>`, `tb:…`, `tl:…`, `p:<pkg>`, `d:<dir>`), or
//! JSON (`{"label": …}`; `run-target` also takes `{"runAnything": <line>, "root": …}` from the Run Anything
//! notification fallback, §4.4.6). Without an argument the commands ask (`host::pick`) or use the editor/selection.

use crate::state::Gleisdreieck;
use gd_runtest::argv::{self, Mode};
use gd_runtest::filter::FilterArgs;
use gd_runtest::ids::{self, ConfigKind};
use openidea_plugin::{Error, Invocation, NotificationLevel, PickItem, RunConfigDraft, host};
use serde_json::Value;

/// Most targets offered in a pick.
const MAX_PICK: usize = 1000;
/// The run-configuration type id (`[[contributes.runConfigTypes]] id`).
pub const CONFIG_TYPE: &str = "bazel";

pub fn run_command(
    p: &mut Gleisdreieck,
    id: &str,
    ctx: &Invocation,
    arg: Option<&str>,
) -> Result<Option<String>, Error> {
    match id {
        "run.prepare" => super::prepare::prepare(p, ctx, arg),
        "gutter" => super::gutter::command(p, ctx, arg),
        "save-run-config" => {
            let root = root_of(p, ctx)?;
            let label = super::label_arg(arg).ok_or_else(|| Error::Invalid("save-run-config: no target".into()))?;
            save_run_config(p, ctx, &root, &label, &FilterArgs::default())
        }
        "test-target" => launch_target(p, ctx, arg, Mode::Test),
        "run-target" => {
            if let Some(a) = arg
                && a.trim_start().starts_with('{')
                && let Ok(v) = serde_json::from_str::<Value>(a)
                && let Some(line) = v.get("runAnything").and_then(Value::as_str)
            {
                let root = v.get("root").and_then(Value::as_str).map(super::norm_root);
                let root = match root {
                    Some(r) => r,
                    None => root_of(p, ctx)?,
                };
                super::anything::run_line(p, ctx, &root, line)?;
                return Ok(None);
            }
            launch_target(p, ctx, arg, Mode::Run)
        }
        "test-path" => test_path(p, ctx, arg),
        "target-actions" => target_actions_command(p, ctx, arg),
        _ => Err(Error::NotFound(format!("command {id}"))),
    }
}

fn root_of(p: &Gleisdreieck, ctx: &Invocation) -> Result<String, Error> {
    super::ctx_or_only_root(p, ctx).ok_or_else(|| Error::Invalid("open a Bazel project first".into()))
}

/// `test-target` / `run-target`: the label of the argument, else a pick over the index.
fn launch_target(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    arg: Option<&str>,
    mode: Mode,
) -> Result<Option<String>, Error> {
    let root = root_of(p, ctx)?;
    let label = match super::label_arg(arg) {
        Some(l) => l,
        None => match pick_target(p, &root, mode)? {
            Some(l) => l,
            None => return Ok(None),
        },
    };
    super::launch::launch(p, ctx, super::launch::Launch::new(&root, mode, vec![label]))?;
    Ok(None)
}

/// A pick over the index's tests (`Test`) or binaries (`Run`).
fn pick_target(p: &Gleisdreieck, root: &str, mode: Mode) -> Result<Option<String>, Error> {
    let Some(index) = super::index(p, root) else {
        return Err(Error::Failed("the project has not been synced yet (Bazel: Sync Project)".into()));
    };
    let items: Vec<PickItem> = index
        .targets
        .iter()
        .filter(|t| !t.external && if mode == Mode::Test { t.is_test } else { t.is_executable })
        .take(MAX_PICK)
        .map(|t| PickItem::new(&t.label, &t.label).description(&t.kind))
        .collect();
    if items.is_empty() {
        let what = if mode == Mode::Test { "test" } else { "runnable" };
        return Err(Error::Failed(format!("no {what} targets in the last sync")));
    }
    let title = if mode == Mode::Test { "Bazel: Test Target" } else { "Bazel: Run Target" };
    host::pick(title, &items)
}

/// `test-path` (§1.3 B7): `bazel test //dir/...` for a directory (view key `p:`/`d:`, a path, or the selection).
fn test_path(p: &mut Gleisdreieck, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    let root = root_of(p, ctx)?;
    let mut patterns: Vec<String> = Vec::new();
    match arg.map(str::trim).filter(|a| !a.is_empty()) {
        Some(a) if a.starts_with("p:") || a.starts_with("d:") => {
            let dir = a.get(2..).unwrap_or("").trim_start_matches("//").trim_end_matches('/');
            patterns.push(dir_pattern(dir));
        }
        Some(a) if a.starts_with('/') => {
            if let Some(rel) = super::ws_rel(p, &root, a) {
                patterns.push(dir_pattern(&rel));
            }
        }
        Some(a) if a.starts_with("//") => patterns.push(dir_pattern(a.trim_start_matches("//"))),
        _ => {
            for path in ctx.selected_paths() {
                let abs = if path.starts_with('/') { path } else { gd_core::paths::join(&root, &path) };
                if let Some(rel) = super::ws_rel(p, &root, &abs) {
                    patterns.push(dir_pattern(&rel));
                }
            }
        }
    }
    patterns.dedup();
    if patterns.is_empty() {
        return Err(Error::Invalid("test-path: select a directory of the Bazel workspace".into()));
    }
    super::launch::launch(p, ctx, super::launch::Launch::new(&root, Mode::Test, patterns))?;
    Ok(None)
}

/// `//dir/...` (`//...` for the workspace root).
pub fn dir_pattern(ws_rel_dir: &str) -> String {
    let d = ws_rel_dir.trim_matches('/');
    if d.is_empty() || d == "." { "//...".to_string() } else { format!("//{d}/...") }
}

/// `target-actions`: the target of the argument, else the target under the caret (BUILD file, `editor.read`) or the
/// targets of the active file, then the action pick.
fn target_actions_command(p: &mut Gleisdreieck, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    let root = root_of(p, ctx)?;
    if let Some(label) = super::label_arg(arg) {
        return target_actions(p, ctx, &root, &label, None, true);
    }
    let (labels, all_of_file) = editor_targets(p, ctx, &root)?;
    let label = match labels.as_slice() {
        [] => return Err(Error::Failed("no Bazel target owns the current file (sync the project?)".into())),
        [one] => one.clone(),
        many => {
            let items: Vec<PickItem> = many.iter().map(|l| PickItem::new(l, l)).collect();
            let title = if all_of_file {
                "Bazel: targets of this file (grant editor.read for the target under the caret)"
            } else {
                "Bazel: Target Actions"
            };
            match host::pick(title, &items)? {
                Some(l) => l,
                None => return Ok(None),
            }
        }
    };
    target_actions(p, ctx, &root, &label, None, true)
}

/// Targets for the active editor: in a BUILD file the rule call under the caret (needs `editor.read`), else all
/// targets of the file; in a source file its owning targets and executable dependents. The flag tells that the caret
/// could not be used.
pub fn editor_targets(p: &mut Gleisdreieck, ctx: &Invocation, root: &str) -> Result<(Vec<String>, bool), Error> {
    let editor = ctx.editor().ok_or_else(|| Error::Invalid("open a file in the editor first".into()))?;
    let path = editor.path();
    if super::gutter::is_build_file(&path) {
        let pkg = gd_core::paths::parent(&path).and_then(|d| super::ws_rel(p, root, d)).unwrap_or_default();
        let caret_line = if p.caps.has("editor.read") {
            editor.selections().ok().and_then(|s| s.first().map(|r| r.start.line))
        } else {
            None
        };
        let text = match editor.document() {
            Ok(d) => d.text,
            Err(_) => host::project_of(&path)
                .and_then(|pr| pr.read_file(gd_core::paths::strip_root(root, &path).unwrap_or(&path)).ok())
                .unwrap_or_default(),
        };
        let parse = gd_starlark_syntax::parse(&text);
        let targets = gd_starlark_syntax::query::build_targets(&parse, &text);
        let li = gd_core::LineIndex::new(&text);
        if let Some(line) = caret_line {
            let hit = targets.iter().find(|t| {
                let end = li.line_of(t.call_range.end);
                t.line <= line && line <= end
            });
            if let Some(t) = hit {
                return Ok((vec![format!("//{pkg}:{}", t.name)], false));
            }
        }
        return Ok((targets.iter().map(|t| format!("//{pkg}:{}", t.name)).collect(), caret_line.is_none()));
    }
    let rel = super::ws_rel(p, root, &path).unwrap_or_default();
    let Some(index) = super::index(p, root) else { return Ok((Vec::new(), false)) };
    let mut labels: Vec<String> = index.targets_for_file(&rel).iter().map(|t| t.label.clone()).collect();
    for t in index.executables_for_file(&rel) {
        if !labels.contains(&t.label) {
            labels.push(t.label.clone());
        }
    }
    Ok((labels, false))
}

/// The action pick of one target (§4.5.1): primary action (Test/Run/Build), Build, Save as run configuration, Copy
/// label, Show in Bazel view, Jump to BUILD file (`with_jump`), Debug….
pub fn target_actions(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    label: &str,
    kind_hint: Option<&str>,
    with_jump: bool,
) -> Result<Option<String>, Error> {
    let (test, exec) =
        super::kind_of_label(p, root, label).unwrap_or_else(|| gd_index::guess_kind(kind_hint.unwrap_or("")));
    let mut items = Vec::new();
    if test {
        items.push(PickItem::new("test", &format!("Test {label}")));
    } else if exec {
        items.push(PickItem::new("run", &format!("Run {label}")));
    }
    items.push(PickItem::new("build", &format!("Build {label}")));
    if test || exec {
        items.push(PickItem::new("save", "Save as run configuration"));
    }
    items.push(PickItem::new("copy", "Copy label"));
    items.push(PickItem::new("reveal", "Show in Bazel view"));
    if with_jump {
        items.push(PickItem::new("jump", "Jump to BUILD file"));
    }
    if test || exec {
        items.push(PickItem::new("debug", "Debug…").description("opens the run configuration; press Debug there"));
    }
    let Some(choice) = host::pick(label, &items)? else { return Ok(None) };
    perform(p, ctx, root, label, &choice)
}

/// Runs one entry of [`target_actions`].
pub fn perform(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    label: &str,
    action: &str,
) -> Result<Option<String>, Error> {
    use super::launch::{Launch, launch};
    match action {
        "test" => launch(p, ctx, Launch::new(root, Mode::Test, vec![label.to_string()])).map(|_| None),
        "run" => launch(p, ctx, Launch::new(root, Mode::Run, vec![label.to_string()])).map(|_| None),
        "build" => crate::commands::route(p, "build-target", ctx, Some(label)),
        "save" => save_run_config(p, ctx, root, label, &FilterArgs::default()),
        "copy" => crate::ui::commands::run_command(p, "copy-label", ctx, Some(label)),
        "jump" => crate::ui::commands::run_command(p, "jump-to-build", ctx, Some(label)),
        "reveal" => {
            crate::ui::targets::reveal(p, root, label);
            Ok(None)
        }
        "debug" => debug_entry(p, ctx, root, label),
        other => Err(Error::Invalid(format!("unknown target action {other}"))),
    }
}

/// `save-run-config` (§4.4.2): a saved configuration of type `bazel` for the target, opened in Edit
/// Configurations. Returns the saved id.
pub fn save_run_config(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    label: &str,
    filter: &FilterArgs,
) -> Result<Option<String>, Error> {
    let _ = ctx;
    let (test, exec) = super::kind_of_label(p, root, label).unwrap_or((false, false));
    let mode = if test {
        Mode::Test
    } else if exec {
        Mode::Run
    } else {
        Mode::Build
    };
    let s = super::settings(p, root);
    let params: Vec<(String, String)> = vec![
        ("mode".into(), mode.command().into()),
        ("targets".into(), label.to_string()),
        ("bazelFlags".into(), String::new()),
        ("programArgs".into(), String::new()),
        ("testFilter".into(), filter.test_filter.clone().unwrap_or_default()),
        ("env".into(), String::new()),
        ("debugPort".into(), s.java_debug_port.to_string()),
    ];
    let get = |k: &str| params.iter().find(|(pk, _)| pk == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let req = super::prepare::request_from_params(p, root, &get).map_err(Error::Failed)?;
    let args = argv::args(&req, &super::common(p, root, true));
    let name = format!("{} {label}", mode.command());
    let draft = RunConfigDraft {
        id: None,
        type_id: CONFIG_TYPE.to_string(),
        name: name.clone(),
        command: super::program(p, &s).map(str::to_string),
        args,
        cwd: None,
        env: Vec::new(),
        params,
        allow_parallel: false,
    };
    let saved = host::upsert_run_configuration(&draft)?;
    host::open_edit_configurations(Some(&saved))?;
    let body = if mode == Mode::Test {
        format!(
            "Saved Bazel configurations show console output only. For a test tree with rerun of failed tests, run the \
             configuration \"{name}\" from the run list instead."
        )
    } else {
        "Edit it in Run › Edit Configurations; Debug works for Java, Kotlin and Scala targets.".to_string()
    };
    host::notify(NotificationLevel::Info, &format!("Saved run configuration \"{name}\""), &body);
    Ok(Some(saved))
}

/// Gutter/target "Debug…" (§4.4.5): opens the target's listed `bz-` configuration (or saves one) in Edit
/// Configurations, where Debug starts the JDWP session (a plugin cannot start it, C3).
fn debug_entry(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, label: &str) -> Result<Option<String>, Error> {
    let (test, exec) = super::kind_of_label(p, root, label).unwrap_or((false, false));
    let args = vec![if test { "test" } else { "run" }.to_string(), label.to_string()];
    let port = super::settings(p, root).java_debug_port;
    super::prepare::debug_args(p, root, &args, port).map_err(Error::Failed)?;
    let kind = if test {
        ConfigKind::Test
    } else if exec {
        ConfigKind::Run
    } else {
        return Err(Error::Failed(format!("{label} is neither a test nor a binary")));
    };
    let id = ids::config_id(kind, label);
    if p.exported.has(root, &id) {
        host::open_edit_configurations(Some(&super::full_config_id(&id)))?;
    } else {
        save_run_config(p, ctx, root, label, &FilterArgs::default())?;
    }
    host::notify(
        NotificationLevel::Info,
        &format!("Debug {label}"),
        "Press Debug to start the session: the IDE attaches to the JVM when Bazel prints \"Listening for transport \
         dt_socket\".",
    );
    Ok(None)
}

#[cfg(test)]
mod tests;
