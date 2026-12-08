//! `gutter_actions` for `starlark` (BUILD targets) and source languages, and the `gutter` command
//! (docs/DESIGN.md §4.5; 13b).
//!
//! Gutter providers run under the 50 ms soft / 500 ms hard editor budget with no window: answers come from the
//! index (through the `IndexQuery` seam), the shared document parse (`DocCache`, 13a) and cached scans; nothing is
//! spawned or read. Daemon mode (docs/DESIGN-v3-daemon.md §6.4; WP26): the owners of a source file come from the
//! owners cache (one `file.owners{executables}` fill answers both lists); a BUILD file's targets are resolved in one
//! `label.resolve` batch (≤ 2 KiB request, the provider's one blocking RPC within 8 ms; not waited for under IPC
//! pressure, gate G3-4); misses fall back to the rule class guess, as for targets the fallback index does not know.
//! A click runs the `gutter` command in the editor's window with the action's JSON argument:
//! - BUILD files (§4.5.1): `{"root","label","kind","file","line"}` → a pick of target actions;
//! - source files (§4.5.2): `{"root","labels","mode","filter","name"}` → a pick of targets when several, then the
//!   launch (§4.4.3).

use crate::daemon::backend::with_index;
use crate::daemon::conn::{IpcBudget, meter};
use crate::run::launch::remote;
use crate::state::Gleisdreieck;
use gd_index::{Lang, Resolution, TargetFlags, TargetSummary};
use gd_proto::CallClass;
use gd_runtest::argv::Mode;
use gd_runtest::detect::{self, EntryKind};
use gd_runtest::filter::{self, FilterArgs};
use openidea_plugin::language_features::GutterAction;
use openidea_plugin::providers::Document;
use openidea_plugin::{Error, Invocation, NotificationLevel, PickItem, host};
use serde_json::{Value, json};
use std::collections::BTreeMap;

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

/// (rule class, test, executable) per target name.
type Kinds = BTreeMap<String, (String, bool, bool)>;

/// Largest `label.resolve` request of a gutter call (editor requests are ≤ 2 KiB, §4.6).
const MAX_RESOLVE_BYTES: usize = 1800;

/// (rule class, test, executable) of the cached resolutions of `names` in package `pkg`; the labels not cached yet.
fn cached_kinds(core: &mut crate::daemon::client::Core, pkg: &str, names: &[String]) -> (Kinds, Vec<String>) {
    let mut found = BTreeMap::new();
    let mut missing = Vec::new();
    for n in names {
        let label = format!(":{n}");
        match core.caches.resolutions.get(&crate::daemon::cache::res_key(pkg, &label)) {
            Some(Resolution::Target { kind, flags }) => {
                let v = (kind.clone(), flags.has(TargetFlags::TEST), flags.has(TargetFlags::EXECUTABLE));
                found.insert(n.clone(), v);
            }
            Some(_) => {}
            None => missing.push(label),
        }
    }
    (found, missing)
}

/// (rule class, test, executable) of the targets named `names` in package `pkg`, as far as the index knows them.
/// Daemon mode: the resolution cache, filled by one `label.resolve` batch per call (the provider's one blocking RPC).
fn target_kinds(p: &Gleisdreieck, root: &str, pkg: &str, names: &[String]) -> Kinds {
    if let Some(c) = remote::client(p, root) {
        let Ok(mut core) = c.0.try_borrow_mut() else { return BTreeMap::new() };
        let mut budget = IpcBudget::editor();
        if core.provider_may_read() {
            core.collect(&mut IpcBudget::none(), None);
        }
        let (found, missing) = cached_kinds(&mut core, pkg, names);
        let mut size = 0usize;
        let batch: Vec<String> = missing
            .into_iter()
            .take_while(|l| {
                size += l.len() + 3;
                size <= MAX_RESOLVE_BYTES
            })
            .collect();
        if batch.is_empty() {
            return found;
        }
        let key = crate::daemon::cache::FillKey::Resolve { from_pkg: pkg.to_string(), labels: batch };
        if !crate::daemon::cache::prefetch(&mut core, key.clone(), &mut budget) || core.under_pressure() {
            // Under IPC pressure (gate G3-4) the reply fills the cache for the next call instead of being waited for.
            return found;
        }
        // Reads that return at once without data (EOF, a cancelled read, a full stash) spend no budget: stop after a
        // few of them instead of spinning into the host deadline (§6.0: an overrun traps the instance).
        let mut stalls = 0u32;
        while core.pending_fill(&key) && !budget.exhausted() && core.connected() {
            let left = budget.left_ms();
            let before = budget.spent_us();
            core.collect_with(&mut budget, None, left);
            if budget.spent_us().saturating_sub(before) < 100 {
                stalls += 1;
                if stalls >= 3 {
                    break;
                }
            } else {
                stalls = 0;
            }
        }
        return cached_kinds(&mut core, pkg, names).0;
    }
    with_index(p, root, CallClass::Editor, |q| {
        let mut out = BTreeMap::new();
        for n in names {
            let label = if pkg.is_empty() { format!("//:{n}") } else { format!("//{pkg}:{n}") };
            if let Some(Some(t)) = q.get(&label).ready() {
                out.insert(n.clone(), (t.kind, t.is_test, t.is_executable));
            }
        }
        out
    })
}

/// §4.5.1: one action per rule target of a BUILD file.
fn build_file_actions(p: &mut Gleisdreieck, doc: &Document) -> Vec<GutterAction> {
    if !is_build_file(&doc.path) {
        return Vec::new();
    }
    let Some(root) = super::root_for_path(p, &doc.path) else { return Vec::new() };
    let Some(dir) = gd_core::paths::parent(&doc.path) else { return Vec::new() };
    let Some(pkg) = remote::ws_rel(p, &root, dir) else { return Vec::new() };
    let _m = meter::enter("gutter");
    let rules = {
        let entry = p.docs.get(&doc.path, doc.version, &doc.text);
        gd_starlark_syntax::query::build_targets(entry.parse(), entry.text())
    };
    let names: Vec<String> = rules.iter().map(|b| b.name.clone()).collect();
    let kinds = target_kinds(p, &root, &pkg, &names);
    let lines = u32::try_from(doc.text.lines().count()).unwrap_or(u32::MAX).max(1);
    let mut out = Vec::new();
    for bt in rules {
        if bt.line >= lines {
            continue;
        }
        let label = format!("//{pkg}:{}", bt.name);
        let (kind, test, exec) = match kinds.get(&bt.name) {
            Some((k, t, e)) => (k.clone(), *t, *e),
            None => {
                let (t, e) = gd_index::guess_kind(&bt.kind);
                (bt.kind.clone(), t, e)
            }
        };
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

/// The owners of a workspace-relative file (direct, executables) as summaries: the fallback index's full summaries,
/// daemon briefs otherwise (`None` = the file has no owner or the owners are not known yet).
fn owners(p: &Gleisdreieck, root: &str, rel: &str) -> Option<(Vec<TargetSummary>, Vec<TargetSummary>)> {
    let daemon = remote::is_daemon(p, root);
    with_index(p, root, CallClass::Editor, |q| {
        let direct = q.targets_for_file(rel).ready().unwrap_or_default();
        let execs = q.executables_for_file(rel).ready().unwrap_or_default();
        if direct.is_empty() && execs.is_empty() {
            return None;
        }
        let mut full = |b: &gd_index::TargetBrief| {
            if daemon {
                return remote::summary_of_brief(b);
            }
            q.get(&b.label).ready().flatten().unwrap_or_else(|| remote::summary_of_brief(b))
        };
        let direct: Vec<TargetSummary> = direct.iter().map(&mut full).collect();
        let execs: Vec<TargetSummary> = execs.iter().map(&mut full).collect();
        Some((direct, execs))
    })
}

/// The §4.5.2 candidates of one entry (`gd_runtest::detect::candidates` over the seam's owner lists): test entries →
/// owning test targets (else the test targets among the executables); `Main` → owning binaries (else the
/// executables' binaries); then `detect::filter_candidates`. Sorted by label, external targets excluded.
fn candidates<'a>(
    direct: &'a [TargetSummary],
    execs: &'a [TargetSummary],
    entry: &EntryKind,
    rel: &str,
) -> Vec<&'a TargetSummary> {
    let want = |t: &&TargetSummary| {
        !t.external
            && if entry.is_test() {
                t.is_test
            } else {
                t.is_executable || (detect::lang_for_path(rel) == Lang::Python && t.is_test)
            }
    };
    let mut c: Vec<&TargetSummary> = direct.iter().filter(want).collect();
    if c.is_empty() {
        c = execs.iter().filter(want).collect();
    }
    c.sort_by(|a, b| a.label.cmp(&b.label));
    c.dedup_by(|a, b| a.label == b.label);
    detect::filter_candidates(c, entry, rel)
}

/// §4.5.2: one action per test/main entry line of a source file owned by a synced target.
fn source_actions(p: &mut Gleisdreieck, doc: &Document) -> Vec<GutterAction> {
    let lang = detect::lang_for_path(&doc.path);
    if lang == Lang::Other {
        return Vec::new();
    }
    let Some(root) = super::root_for_path(p, &doc.path) else { return Vec::new() };
    let Some(rel) = remote::ws_rel(p, &root, &doc.path) else { return Vec::new() };
    let _m = meter::enter("gutter");
    let Some((direct, execs)) = owners(p, &root, &rel) else { return Vec::new() };
    let entries = p.test_xml.scans.scan(&doc.path, lang, &doc.text);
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
                let cands = candidates(&direct, &execs, &e.kind, &rel);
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
                let kinds: Vec<String> = with_index(p, &root, CallClass::Command, |q| {
                    many.iter().map(|l| q.get(l).ready().flatten().map(|t| t.kind).unwrap_or_default()).collect()
                });
                let items: Vec<PickItem> =
                    many.iter().zip(kinds).map(|(l, kind)| PickItem::new(l, l).description(&kind)).collect();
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
