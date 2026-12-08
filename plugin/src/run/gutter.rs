//! `gutter_actions` for `starlark` (BUILD targets) and source languages, and the `gutter` command
//! (docs/DESIGN.md §4.5; 13b).
//!
//! Gutter providers run under the 50 ms soft / 500 ms hard editor budget with no window: answers come from the
//! index (through the `IndexQuery` seam), the shared document parse (`DocCache`, 13a) and cached scans; nothing is
//! spawned or read. Daemon mode (docs/DESIGN-v3-daemon.md §6.4; WP26): the owners of a source file come from the
//! owners cache (one `file.owners{executables}` fill answers both lists); a BUILD file's targets are resolved in one
//! `label.resolve` batch (≤ 2 KiB request); misses fall back to the rule class guess, as for targets the fallback
//! index does not know.
//!
//! Bounded calls (gate G4-1: a 63.5 ms `gutter_actions` at R1M during T2). The host asks again after every edit, so
//! a BUILD file being typed in has a cache miss in *every* call (a name just typed is not in the index until the
//! file is saved and synced), and an `IndexChanged` of the package evicts all its names; each such call made the
//! provider's blocking RPC, and the two gutter calls over 25 ms of that run were exactly calls with such a wait
//! (6–7 ms of IPC, the rest of the call descheduled around it on the loaded host). Now only the first call for a file
//! (nothing known about it yet) may make the one blocking RPC within 8 ms. Later calls answer from the caches and
//! from the file's last answer ([`Memo`]: the kinds that differed from the rule-class guess, the owners of a source
//! file), so markers neither disappear nor change their icon while a fill is in flight; misses are sent as one
//! fire-and-forget fill that the tick or the next call collects, and the next request (every edit, focus or
//! re-show; the host has no call to ask for gutters again) shows it. Per call the work is one batch of ≤ 1 800 bytes
//! of labels and one pass over the file's targets/entries.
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
use std::cell::RefCell;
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

/// Files whose last gutter answer is kept ([`Memo`]).
pub const MEMO_FILES: usize = 32;
/// Targets kept per BUILD file in the [`Memo`] (only those whose index kind differs from the rule-class guess).
pub const MEMO_KINDS: usize = 4096;

/// The last daemon-mode answer per file (gate G4-1), so a later call need not wait for the daemon: per BUILD file the
/// targets whose (rule class, test, executable) from the index differ from the rule-class guess, per source file its
/// owners. Small LRUs (≤ [`MEMO_FILES`] files each); an entry only stands in for cache misses while their fill is in
/// flight, and every cache answer replaces it.
#[derive(Default)]
struct Memo {
    clock: u64,
    /// (root, path) → (last use, differing kinds).
    build: Vec<((String, String), u64, Kinds)>,
    /// (root, path) → (last use, direct owners, executables).
    sources: Vec<((String, String), u64, Owners)>,
}

/// (direct owners, executables) of a source file.
type Owners = (Vec<TargetSummary>, Vec<TargetSummary>);

thread_local! {
    static MEMO: RefCell<Memo> = RefCell::new(Memo::default());
}

fn memo_get<V: Clone>(v: &mut [((String, String), u64, V)], now: u64, root: &str, path: &str) -> Option<V> {
    let e = v.iter_mut().find(|(k, _, _)| k.0 == root && k.1 == path)?;
    e.1 = now;
    Some(e.2.clone())
}

fn memo_put<V>(v: &mut Vec<((String, String), u64, V)>, now: u64, root: &str, path: &str, value: V) {
    if let Some(e) = v.iter_mut().find(|(k, _, _)| k.0 == root && k.1 == path) {
        e.1 = now;
        e.2 = value;
        return;
    }
    if v.len() >= MEMO_FILES
        && let Some(i) = v.iter().enumerate().min_by_key(|(_, e)| e.1).map(|(i, _)| i)
    {
        v.swap_remove(i);
    }
    v.push(((root.to_string(), path.to_string()), now, value));
}

fn memo_remove<V>(v: &mut Vec<((String, String), u64, V)>, root: &str, path: &str) {
    v.retain(|(k, _, _)| !(k.0 == root && k.1 == path));
}

/// Forgets every remembered answer (tests).
#[cfg(test)]
pub fn reset_memo() {
    MEMO.with(|m| *m.borrow_mut() = Memo::default());
}

/// (rule class, test, executable) of the targets named `names` in package `pkg`, as far as the index knows them.
fn fallback_kinds(p: &Gleisdreieck, root: &str, pkg: &str, names: &[String]) -> Kinds {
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

/// Daemon mode: (rule class, test, executable) of the rule targets `rules` of BUILD file `path` (package `pkg`) from
/// the resolution cache, else the file's last answer ([`Memo`]); the misses go out as one `label.resolve` batch.
/// Only a file seen for the first time waits for it (the provider's one blocking RPC within 8 ms; never under IPC
/// pressure, gate G3-4); later calls make no blocking RPC (gate G4-1).
fn daemon_kinds(
    core: &mut crate::daemon::client::Core,
    root: &str,
    path: &str,
    pkg: &str,
    rules: &[gd_starlark_syntax::query::BuildTarget],
) -> Kinds {
    let names: Vec<String> = rules.iter().map(|b| b.name.clone()).collect();
    if core.provider_may_read() {
        core.collect(&mut IpcBudget::none(), None);
    }
    let (mut found, missing) = cached_kinds(core, pkg, &names);
    let known = MEMO.with(|m| {
        let mut m = m.borrow_mut();
        m.clock += 1;
        let now = m.clock;
        memo_get(&mut m.build, now, root, path)
    });
    if !missing.is_empty() {
        let mut budget = IpcBudget::editor();
        let mut size = 0usize;
        let batch: Vec<String> = missing
            .iter()
            .take_while(|l| {
                size += l.len() + 3;
                size <= MAX_RESOLVE_BYTES
            })
            .cloned()
            .collect();
        let key = crate::daemon::cache::FillKey::Resolve { from_pkg: pkg.to_string(), labels: batch };
        let sent = crate::daemon::cache::prefetch(core, key.clone(), &mut budget);
        // Under IPC pressure (gate G3-4), and for every file answered before (gate G4-1), the reply fills the cache
        // for the next call instead of being waited for.
        if sent && known.is_none() && !core.under_pressure() {
            let _s = crate::prof::span("gutter.wait");
            // Reads that return at once without data (EOF, a cancelled read, a full stash) spend no budget: stop after
            // a few of them instead of spinning into the host deadline (§6.0: an overrun traps the instance).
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
            found = cached_kinds(core, pkg, &names).0;
        }
    }
    // Remember what differs from the guess; a miss keeps its remembered value (the fill is in flight).
    let known = known.unwrap_or_default();
    let missing: std::collections::HashSet<&str> = missing.iter().filter_map(|l| l.get(1..)).collect();
    let mut keep: Kinds = BTreeMap::new();
    for bt in rules {
        if keep.len() >= MEMO_KINDS {
            break;
        }
        let v = match found.get(&bt.name) {
            Some(v) => {
                let (t, e) = gd_index::guess_kind(&bt.kind);
                if v.0 == bt.kind && v.1 == t && v.2 == e {
                    continue;
                }
                v.clone()
            }
            None => match known.get(&bt.name) {
                Some(v) if missing.contains(bt.name.as_str()) => v.clone(),
                _ => continue,
            },
        };
        keep.insert(bt.name.clone(), v);
    }
    for (n, v) in &keep {
        found.entry(n.clone()).or_insert_with(|| v.clone());
    }
    MEMO.with(|m| {
        let mut m = m.borrow_mut();
        let now = m.clock;
        memo_put(&mut m.build, now, root, path, keep);
    });
    found
}

/// The argument of a BUILD-file action (`{"file","kind","label","line","root"}`; serialised without building a JSON
/// tree, one per target of the file).
#[derive(serde::Serialize)]
struct BuildArg<'a> {
    file: &'a str,
    kind: &'a str,
    label: &'a str,
    line: u32,
    root: &'a str,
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
        let _s = crate::prof::span("gutter.parse");
        let entry = p.docs.get(&doc.path, doc.version, &doc.text);
        gd_starlark_syntax::query::build_targets(entry.parse(), entry.text())
    };
    let kinds = {
        let _s = crate::prof::span("gutter.kinds");
        match remote::client(p, &root) {
            Some(c) => match c.0.try_borrow_mut() {
                Ok(mut core) => daemon_kinds(&mut core, &root, &doc.path, &pkg, &rules),
                Err(_) => BTreeMap::new(),
            },
            None => {
                let names: Vec<String> = rules.iter().map(|b| b.name.clone()).collect();
                fallback_kinds(p, &root, &pkg, &names)
            }
        }
    };
    let _s = crate::prof::span("gutter.build");
    let lines = u32::try_from(doc.text.lines().count()).unwrap_or(u32::MAX).max(1);
    let mut out = Vec::with_capacity(rules.len());
    for bt in &rules {
        if bt.line >= lines {
            continue;
        }
        let label = format!("//{pkg}:{}", bt.name);
        let guess;
        let (kind, test, exec) = match kinds.get(&bt.name) {
            Some((k, t, e)) => (k.as_str(), *t, *e),
            None => {
                guess = gd_index::guess_kind(&bt.kind);
                (bt.kind.as_str(), guess.0, guess.1)
            }
        };
        let (icon, verb) = if test {
            ("run", "Test")
        } else if exec {
            ("run", "Run")
        } else {
            (BUILD_ICON, "Build")
        };
        let arg = BuildArg { file: &doc.path, kind, label: &label, line: bt.line, root: &root };
        out.push(GutterAction {
            line: bt.line,
            icon: Some(icon.to_string()),
            tooltip: format!("{verb} {label}"),
            command: COMMAND.to_string(),
            argument: serde_json::to_string(&arg).ok(),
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

/// The owners of source file `path` (`rel` in the workspace). Daemon mode (gate G4-1): the owners cache, else the
/// file's last answer ([`Memo`]) while one fire-and-forget `file.owners` fill is in flight; only a file seen for the
/// first time goes through the §6.4 lookup (at most one blocking RPC within 8 ms).
fn source_owners(p: &Gleisdreieck, root: &str, rel: &str, path: &str) -> Option<Owners> {
    let Some(c) = remote::client(p, root) else { return owners(p, root, rel) };
    let known = MEMO.with(|m| {
        let mut m = m.borrow_mut();
        m.clock += 1;
        let now = m.clock;
        memo_get(&mut m.sources, now, root, path)
    });
    let Some(known) = known else {
        let r = owners(p, root, rel);
        if let Some(o) = &r {
            MEMO.with(|m| {
                let mut m = m.borrow_mut();
                let now = m.clock;
                memo_put(&mut m.sources, now, root, path, o.clone());
            });
        }
        return r;
    };
    let Ok(mut core) = c.0.try_borrow_mut() else { return Some(known) };
    if core.provider_may_read() {
        core.collect(&mut IpcBudget::none(), None);
    }
    let cached = core.caches.owners.get(&rel.to_string()).map(|o| {
        let direct: Vec<TargetSummary> = o.direct.iter().map(remote::summary_of_brief).collect();
        let execs: Vec<TargetSummary> = o.executables.iter().map(remote::summary_of_brief).collect();
        (direct, execs)
    });
    MEMO.with(|m| {
        let mut m = m.borrow_mut();
        let now = m.clock;
        match &cached {
            Some((d, e)) if d.is_empty() && e.is_empty() => memo_remove(&mut m.sources, root, path),
            Some(o) => memo_put(&mut m.sources, now, root, path, o.clone()),
            None => {}
        }
    });
    match cached {
        Some((d, e)) if d.is_empty() && e.is_empty() => None,
        Some(o) => Some(o),
        None => {
            let key = crate::daemon::cache::FillKey::Owners { paths: vec![rel.to_string()], executables: true };
            crate::daemon::cache::prefetch(&mut core, key, &mut IpcBudget::editor());
            Some(known)
        }
    }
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
    let found = {
        let _s = crate::prof::span("gutter.owners");
        source_owners(p, &root, &rel, &doc.path)
    };
    let Some((direct, execs)) = found else { return Vec::new() };
    let entries = {
        let _s = crate::prof::span("gutter.scan");
        p.test_xml.scans.scan(&doc.path, lang, &doc.text)
    };
    let _s = crate::prof::span("gutter.build");
    let lines = u32::try_from(doc.text.lines().count()).unwrap_or(u32::MAX).max(1);
    let mut out: Vec<GutterAction> = Vec::new();
    // Candidates depend only on the entry's class (JVM) and test/main-ness: computed once per key, shared by index.
    let mut groups: Vec<(Vec<String>, bool)> = Vec::new();
    let mut memo: std::collections::HashMap<MemoKey<'_>, usize> = std::collections::HashMap::new();
    out.reserve(entries.len());
    for e in entries.iter() {
        // Entries are sorted by line: one action per line.
        if e.line >= lines || out.last().is_some_and(|a| a.line == e.line) {
            continue;
        }
        let key = (e.kind.is_test(), entry_class(&e.kind));
        let g = *memo.entry(key).or_insert_with(|| {
            let cands = candidates(&direct, &execs, &e.kind, &rel);
            groups.push((cands.iter().map(|t| t.label.clone()).collect(), cands.iter().all(|t| t.is_test)));
            groups.len() - 1
        });
        let Some((labels, all_tests)) = groups.get(g) else { continue };
        if labels.is_empty() {
            continue;
        }
        let mode = if e.kind.is_test() || *all_tests { Mode::Test } else { Mode::Run };
        let f = filter::for_entry(lang, &e.kind, &rel);
        let name = e.kind.display_name();
        let tooltip = match (&e.kind, labels.as_slice()) {
            (EntryKind::Main, [one]) => format!("Bazel: {} {name} ({one})", mode.command()),
            (EntryKind::Main, many) => format!("Bazel: {} {name} ({} targets)", mode.command(), many.len()),
            (_, [one]) => format!("Bazel: test {name} ({one})"),
            (_, many) => format!("Bazel: test {name} ({} targets)", many.len()),
        };
        let arg = SourceArg { filter: FilterOut::of(&f), labels, mode: mode.command(), name: &name, root: &root };
        out.push(GutterAction {
            line: e.line,
            icon: Some("run".to_string()),
            tooltip,
            command: COMMAND.to_string(),
            argument: serde_json::to_string(&arg).ok(),
        });
    }
    out
}

/// The argument of a source-file action (`{"filter","labels","mode","name","root"}`, `filter` as [`filter_json`]);
/// serialised without building a JSON tree (one per test method of the file).
#[derive(serde::Serialize)]
struct SourceArg<'a> {
    filter: FilterOut<'a>,
    labels: &'a [String],
    mode: &'a str,
    name: &'a str,
    root: &'a str,
}

/// [`filter_json`] of borrowed parts (same keys, same order).
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct FilterOut<'a> {
    test_args: &'a [String],
    test_env: Vec<[&'a str; 2]>,
    test_filter: Option<&'a str>,
}

impl<'a> FilterOut<'a> {
    fn of(f: &'a FilterArgs) -> Self {
        FilterOut {
            test_args: &f.test_args,
            test_env: f.test_env.iter().map(|(k, v)| [k.as_str(), v.as_str()]).collect(),
            test_filter: f.test_filter.as_deref(),
        }
    }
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
