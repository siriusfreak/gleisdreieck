//! `gutter_actions` for `starlark` (BUILD targets) and source languages, and the `gutter` command
//! (docs/DESIGN.md §4.5; 13b).
//!
//! Gutter providers run under the 50 ms soft / 500 ms hard editor budget with no window: answers come from the
//! in-memory index, the shared document parse (`DocCache`, 13a) and cached scans; nothing is spawned or read.
//! A click runs the `gutter` command in the editor's window with the action's JSON argument:
//! - BUILD files (§4.5.1): `{"root","label","kind","file","line"}` → a pick of target actions;
//! - source files (§4.5.2): `{"root","labels","mode","filter","name"}` → a pick of targets when several, then the
//!   launch (§4.4.3).

use crate::state::Gleisdreieck;
use gd_index::Lang;
use gd_runtest::argv::Mode;
use gd_runtest::detect::{self, EntryKind};
use gd_runtest::filter::{self, FilterArgs};
use openidea_plugin::language_features::GutterAction;
use openidea_plugin::providers::Document;
use openidea_plugin::{Error, Invocation, NotificationLevel, PickItem, host};
use serde_json::{Value, json};

/// The command every gutter action runs.
pub const COMMAND: &str = "gutter";
/// Icon of build-only targets (`[[contributes.markerIcons]]` path).
pub const BUILD_ICON: &str = "icons/build.svg";
/// Source languages served (manifest `[[contributes.providers]] kinds = ["gutter-actions"]`).
pub const SOURCE_LANGUAGES: &[&str] = &["java", "kotlin", "python", "go", "cpp", "c", "scala"];

/// `LanguageFeatures::gutter_actions`.
pub fn actions(p: &mut Gleisdreieck, doc: &Document) -> Vec<GutterAction> {
    if doc.language == crate::lang::STARLARK {
        build_file_actions(p, doc)
    } else if SOURCE_LANGUAGES.contains(&doc.language.as_str()) {
        source_actions(p, doc)
    } else {
        Vec::new()
    }
}

/// Whether a path names a BUILD file (`BUILD`, `BUILD.bazel`).
pub fn is_build_file(path: &str) -> bool {
    matches!(gd_core::paths::file_name(path), "BUILD" | "BUILD.bazel")
}

/// §4.5.1: one action per rule target of a BUILD file.
fn build_file_actions(p: &mut Gleisdreieck, doc: &Document) -> Vec<GutterAction> {
    if !is_build_file(&doc.path) {
        return Vec::new();
    }
    let Some(root) = super::root_for_path(p, &doc.path) else { return Vec::new() };
    let Some(dir) = gd_core::paths::parent(&doc.path) else { return Vec::new() };
    let Some(pkg) = super::ws_rel(p, &root, dir) else { return Vec::new() };
    let entry = p.docs.get(&doc.path, doc.version, &doc.text);
    let targets = gd_starlark_syntax::query::build_targets(entry.parse(), entry.text());
    let index = super::index(p, &root);
    let lines = u32::try_from(doc.text.lines().count()).unwrap_or(u32::MAX).max(1);
    let mut out = Vec::new();
    for bt in targets {
        if bt.line >= lines {
            continue;
        }
        let label = format!("//{pkg}:{}", bt.name);
        let t = index.and_then(|i| i.get(&label));
        let kind = t.map_or_else(|| bt.kind.clone(), |t| t.kind.clone());
        let (test, exec) = t.map_or_else(|| gd_index::guess_kind(&bt.kind), |t| (t.is_test, t.is_executable));
        let (icon, verb) = if test {
            ("run", "Test")
        } else if exec {
            ("run", "Run")
        } else {
            (BUILD_ICON, "Build")
        };
        let arg = json!({"root": root, "label": label, "kind": kind, "file": doc.path, "line": bt.line});
        out.push(GutterAction {
            line: bt.line,
            icon: Some(icon.to_string()),
            tooltip: format!("{verb} {label}"),
            command: COMMAND.to_string(),
            argument: Some(arg.to_string()),
        });
    }
    out
}

/// §4.5.2: one action per test/main entry line of a source file owned by a synced target.
fn source_actions(p: &mut Gleisdreieck, doc: &Document) -> Vec<GutterAction> {
    let lang = detect::lang_for_path(&doc.path);
    if lang == Lang::Other {
        return Vec::new();
    }
    let Some(root) = super::root_for_path(p, &doc.path) else { return Vec::new() };
    let Some(rel) = super::ws_rel(p, &root, &doc.path) else { return Vec::new() };
    let owned = super::index(p, &root)
        .is_some_and(|i| !i.targets_for_file(&rel).is_empty() || !i.executables_for_file(&rel).is_empty());
    if !owned {
        return Vec::new();
    }
    let entries = p.test_xml.scans.scan(&doc.path, lang, &doc.text);
    let Some(index) = super::index(p, &root) else { return Vec::new() };
    let lines = u32::try_from(doc.text.lines().count()).unwrap_or(u32::MAX).max(1);
    let mut out: Vec<GutterAction> = Vec::new();
    let mut memo: std::collections::HashMap<MemoKey<'_>, (Vec<String>, bool)> = std::collections::HashMap::new();
    for e in entries.iter() {
        // Entries are sorted by line: one action per line.
        if e.line >= lines || out.last().is_some_and(|a| a.line == e.line) {
            continue;
        }
        // Candidates depend only on the entry's class (JVM) and test/main-ness: computed once per key.
        let key = (e.kind.is_test(), entry_class(&e.kind));
        let (labels, all_tests) = match memo.get(&key) {
            Some(v) => v.clone(),
            None => {
                let cands = detect::candidates(index, &e.kind, &rel);
                let v = (cands.iter().map(|t| t.label.clone()).collect::<Vec<_>>(), cands.iter().all(|t| t.is_test));
                memo.insert(key, v.clone());
                v
            }
        };
        if labels.is_empty() {
            continue;
        }
        let mode = if e.kind.is_test() || all_tests { Mode::Test } else { Mode::Run };
        let f = filter::for_entry(lang, &e.kind, &rel);
        let name = e.kind.display_name();
        let which = match labels.as_slice() {
            [one] => one.clone(),
            many => format!("{} targets", many.len()),
        };
        let tooltip = match e.kind {
            EntryKind::Main => format!("Bazel: {} {name} ({which})", mode.command()),
            _ => format!("Bazel: test {name} ({which})"),
        };
        let arg = json!({
            "root": root,
            "labels": labels,
            "mode": mode.command(),
            "filter": filter_json(&f),
            "name": name,
        });
        out.push(GutterAction {
            line: e.line,
            icon: Some("run".to_string()),
            tooltip,
            command: COMMAND.to_string(),
            argument: Some(arg.to_string()),
        });
    }
    out
}

/// (test entry, JVM class) — what the candidates of an entry depend on.
type MemoKey<'a> = (bool, Option<&'a str>);

/// The class `detect::filter_candidates` matches an entry against (JVM test classes/methods), else `None`.
fn entry_class(k: &EntryKind) -> Option<&str> {
    match k {
        EntryKind::TestClass { fqcn } | EntryKind::TestMethod { fqcn, .. } => Some(fqcn),
        _ => None,
    }
}

/// `{testFilter, testArgs, testEnv: [[k, v]]}`.
pub fn filter_json(f: &FilterArgs) -> Value {
    json!({
        "testFilter": f.test_filter,
        "testArgs": f.test_args,
        "testEnv": f.test_env.iter().map(|(k, v)| vec![k.clone(), v.clone()]).collect::<Vec<_>>(),
    })
}

/// Inverse of [`filter_json`] (missing parts are empty).
pub fn filter_from_json(v: Option<&Value>) -> FilterArgs {
    let Some(v) = v else { return FilterArgs::default() };
    let strs = |x: Option<&Value>| -> Vec<String> {
        x.and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    };
    FilterArgs {
        test_filter: v.get("testFilter").and_then(Value::as_str).map(str::to_string),
        test_args: strs(v.get("testArgs")),
        test_env: v
            .get("testEnv")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|kv| {
                        let kv = kv.as_array()?;
                        Some((kv.first()?.as_str()?.to_string(), kv.get(1)?.as_str()?.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// The `gutter` command: `arg == None` → info message (§3.8).
pub fn command(p: &mut Gleisdreieck, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    let Some(arg) = arg.filter(|a| !a.trim().is_empty()) else {
        host::notify(
            NotificationLevel::Info,
            "Bazel: Target Actions at Gutter Line",
            "Click the Bazel icon next to a target in a BUILD file or next to a test in a source file.",
        );
        return Ok(None);
    };
    let v: Value = serde_json::from_str(arg).map_err(|e| Error::Invalid(format!("gutter: {e}")))?;
    let root = v
        .get("root")
        .and_then(Value::as_str)
        .map(super::norm_root)
        .or_else(|| super::ctx_root(ctx))
        .ok_or_else(|| Error::Invalid("gutter: no project".into()))?;
    if let Some(labels) = v.get("labels").and_then(Value::as_array) {
        let labels: Vec<String> = labels.iter().filter_map(|l| l.as_str().map(super::norm_label)).collect();
        let mode = v.get("mode").and_then(Value::as_str).and_then(Mode::parse).unwrap_or(Mode::Test);
        let f = filter_from_json(v.get("filter"));
        let name = v.get("name").and_then(Value::as_str).unwrap_or("");
        let label = match labels.as_slice() {
            [] => return Ok(None),
            [one] => one.clone(),
            many => {
                let items: Vec<PickItem> = many
                    .iter()
                    .map(|l| {
                        let kind = super::target(p, &root, l).map(|t| t.kind.clone()).unwrap_or_default();
                        PickItem::new(l, l).description(&kind)
                    })
                    .collect();
                match host::pick(&format!("Bazel: {} {name} with target", mode.command()), &items)? {
                    Some(l) => l,
                    None => return Ok(None),
                }
            }
        };
        let l = super::launch::Launch::new(&root, mode, vec![label]).with_filter(f);
        super::launch::launch(p, ctx, l)?;
        return Ok(None);
    }
    let label = v
        .get("label")
        .and_then(Value::as_str)
        .map(super::norm_label)
        .ok_or_else(|| Error::Invalid("gutter: no label".into()))?;
    let kind = v.get("kind").and_then(Value::as_str).unwrap_or("");
    super::commands::target_actions(p, ctx, &root, &label, Some(kind), false)
}

#[cfg(test)]
mod tests;
