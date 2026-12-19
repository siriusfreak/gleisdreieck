//! Golden comparison helpers of the daemon-mode e2e (WP31, docs/DESIGN-v3-daemon.md §12.1): the v2.1 e2e goldens
//! (`fixtures/<ws>/expected/`, written by `gd-cli`, DESIGN.md §6.5) are reproduced from daemon RPC replies. Pure
//! functions only (unit-tested below); the scenario driver is `e2e.rs`.
//!
//! | Golden | Daemon source | Normalisation (both sides) |
//! |---|---|---|
//! | `query/index.json` | `target.search ""` (every target) ∩ project-view scope → `target.info` + `graph.edges{Deps, depth 1}` | targets by label; dependency lists sorted (v2.1 keeps attribute order, the daemon's edges are sorted) |
//! | `outputBase/index.json` targets + `query/index.json` deps (after the sync) | as above | as above; main repository only; deps stay T1's ([`after_sync_index`]) |
//! | `outputBase/files/*.golden` | the model files the sync wrote | `$WORKSPACE`, `$EXEC_ROOT`, `$OUTPUT_BASE` |
//! | `outputBase/aspect.txt` | files below `.bazelbsp/` | as gd-cli: `<rel> <bytes> <fnv1a64>` |
//! | `outputBase/runconfigs.json` | `runconfigs.list` | runs dir → `$DATA`; the golden is the in-scope prefix (§4.9 #35 "scope first"), extras must be out of scope |
//! | `build/diagnostics.txt` | `diagnostics.get{Build}` | gd-cli's `path:line[:col]: Severity: first line` |
//! | sync `Diagnostics` of `outputBase/effects.jsonl` | `diagnostics.get{Sync}` | severity names |

use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Native rule classes that Bazel's `attr("tags", <regex>, …)` query function drops when their `tags` are unset
/// (Bazel 8.2.0, probed with `kind(rule, //p:all) - attr("tags", "^((?!manual|no-ide).)*$", kind(rule, //p:all))`
/// over one rule of each native class; `toolchain_type`, `environment_group`, `label_flag`, `label_setting`,
/// `alias`, `filegroup`, `genrule`, `test_suite` are kept).
pub const ATTR_TAGS_UNSET_KINDS: &[&str] =
    &["config_setting", "constraint_setting", "constraint_value", "environment", "platform", "toolchain"];

/// Placeholder replacement, longest source first, both macOS spellings of a path (`/private/tmp/x` and `/tmp/x`).
#[derive(Debug, Clone, Default)]
pub struct Norm {
    pairs: Vec<(String, String)>,
}

/// Both spellings of a path under `/tmp` or `/var` on macOS.
pub fn spellings(path: &str) -> Vec<String> {
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        return Vec::new();
    }
    if let Some(rest) = path.strip_prefix("/private")
        && (rest.starts_with("/tmp/") || rest.starts_with("/var/"))
    {
        return vec![path.to_string(), rest.to_string()];
    }
    if path.starts_with("/tmp/") || path.starts_with("/var/") {
        return vec![format!("/private{path}"), path.to_string()];
    }
    vec![path.to_string()]
}

impl Norm {
    /// Replaces `path` (both spellings) by `to`.
    pub fn path(mut self, path: &str, to: &str) -> Norm {
        for s in spellings(path) {
            if s.len() > 1 && !self.pairs.iter().any(|(f, _)| *f == s) {
                self.pairs.push((s, to.to_string()));
            }
        }
        self.pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        self
    }

    /// Applies the table.
    pub fn apply(&self, s: &str) -> String {
        let mut out = s.to_string();
        for (f, t) in &self.pairs {
            if out.contains(f.as_str()) {
                out = out.replace(f.as_str(), t);
            }
        }
        out
    }
}

// ------------------------------------------------------------------------------------------------ project view

/// The `directories:` of a project view (`derive_targets_from_directories`): included and excluded
/// workspace-relative directories (`.` = everything).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope {
    /// Included directories (`""` = the whole workspace).
    pub include: Vec<String>,
    /// Excluded directories.
    pub exclude: Vec<String>,
}

impl Scope {
    /// Parses the `directories:` section of a `.bazelproject` (other sections are ignored; enough for the fixtures).
    pub fn parse(text: &str) -> Scope {
        let mut s = Scope::default();
        let mut in_dirs = false;
        for raw in text.lines() {
            let line = raw.split('#').next().unwrap_or_default();
            if line.trim().is_empty() {
                continue;
            }
            let item = if line.starts_with([' ', '\t']) {
                line.trim()
            } else {
                // A section header, possibly with an inline item (`directories: .`).
                let (name, rest) = line.split_once(':').unwrap_or((line, ""));
                in_dirs = name.trim() == "directories";
                rest.trim()
            };
            if !in_dirs || item.is_empty() {
                continue;
            }
            let (list, dir) = match item.strip_prefix('-') {
                Some(d) => (&mut s.exclude, d),
                None => (&mut s.include, item),
            };
            let dir = dir.trim().trim_end_matches('/');
            list.push(if dir == "." { String::new() } else { dir.to_string() });
        }
        s
    }

    fn under(pkg: &str, dir: &str) -> bool {
        dir.is_empty() || pkg == dir || pkg.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
    }

    /// The main-repository package `pkg` is in scope.
    pub fn contains_pkg(&self, pkg: &str) -> bool {
        self.include.iter().any(|d| Self::under(pkg, d)) && !self.exclude.iter().any(|d| Self::under(pkg, d))
    }

    /// A target with these tags is part of a v2.1 scope. v2.1 filters with
    /// `attr("tags", "^((?!manual|no-ide).)*$", …)` (`gd_bazel_cli::builders::quick_sync_expression`): the regex runs
    /// over the whole tag list, so any tag that *contains* `manual` or `no-ide` excludes the target (e.g.
    /// `manual-only`), not only the exact tags.
    pub fn tags_allowed(tags: &[String]) -> bool {
        !tags.iter().any(|t| t.contains("manual") || t.contains("no-ide"))
    }

    /// The target survives v2.1's quick-sync filter `attr("tags", "^((?!manual|no-ide).)*$", kind(rule, …))`.
    /// Besides [`Self::tags_allowed`], Bazel's `attr()` drops rules of [`ATTR_TAGS_UNSET_KINDS`] whose `tags` are not
    /// set (measured on Bazel 8.2.0: a `config_setting` with `tags = ["x"]` is kept, one without is dropped). The
    /// daemon's T1 indexes every rule (label resolution and completion of `select()` keys need them), so the
    /// comparison with the v2.1 goldens applies the same filter on the daemon side.
    pub fn v21_query_keeps(kind: &str, tags: &[String]) -> bool {
        Self::tags_allowed(tags) && !(tags.is_empty() && ATTR_TAGS_UNSET_KINDS.contains(&kind))
    }

    /// The label (`//pkg:name`) is a main-repository target in scope.
    pub fn contains_label(&self, label: &str) -> bool {
        label
            .strip_prefix("//")
            .map(|r| r.split_once(':').map_or(r, |(p, _)| p))
            .is_some_and(|pkg| self.contains_pkg(pkg))
    }
}

// ------------------------------------------------------------------------------------------------ index

/// `gd_proto` source name → the v2.1 `TargetSource` spelling of `index.json`.
fn source_v21(s: &str) -> String {
    match s {
        "query" => "Query".into(),
        "aspect" => "Aspect".into(),
        other => other.to_string(),
    }
}

/// One `target.info` summary in the v2.1 `index.json` target shape (keys sorted).
pub fn summary_v21(s: &gd_proto::TargetSummaryWire) -> Value {
    json!({
        "build_file": s.build_file,
        "build_line": s.build_line,
        "external": s.external,
        "is_executable": s.is_executable,
        "is_test": s.is_test,
        "kind": s.kind,
        "label": s.label,
        "langs": s.langs,
        "main_class": s.main_class,
        "main_file": s.main_file,
        "source": source_v21(&s.source),
        "srcs": s.srcs,
        "tags": s.tags,
        "test_class": s.test_class,
    })
}

/// The comparable form of an `index.json` (`{deps, targets}`): targets sorted by label, dependency lists sorted,
/// empty lists dropped.
pub fn canonical_index(v: &Value) -> Value {
    let mut targets: Vec<Value> = v.get("targets").and_then(|t| t.as_array()).cloned().unwrap_or_default();
    targets.sort_by(|a, b| {
        let l = |x: &Value| x.get("label").and_then(|s| s.as_str()).unwrap_or_default().to_string();
        l(a).cmp(&l(b))
    });
    let mut deps = Map::new();
    if let Some(m) = v.get("deps").and_then(|d| d.as_object()) {
        let sorted: BTreeMap<&String, &Value> = m.iter().collect();
        for (k, list) in sorted {
            let mut l: Vec<String> =
                list.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect();
            l.sort();
            l.dedup();
            if !l.is_empty() {
                deps.insert(k.clone(), json!(l));
            }
        }
    }
    json!({ "deps": Value::Object(deps), "targets": targets })
}

/// The main-repository part of a canonical `index.json` (targets with `external: false`, dependency lists of
/// `//` labels).
pub fn main_repo_only(v: &Value) -> Value {
    let targets: Vec<Value> = v
        .get("targets")
        .and_then(|t| t.as_array())
        .into_iter()
        .flatten()
        .filter(|t| t.get("external") == Some(&Value::Bool(false)))
        .cloned()
        .collect();
    let deps: Map<String, Value> = v
        .get("deps")
        .and_then(|d| d.as_object())
        .into_iter()
        .flatten()
        .filter(|(k, _)| k.starts_with("//"))
        .map(|(k, l)| (k.clone(), l.clone()))
        .collect();
    canonical_index(&json!({ "deps": Value::Object(deps), "targets": targets }))
}

/// The expected index after a sync: the targets of the `outputBase` golden (summaries with the aspect merged in,
/// `Snapshot::summary` = "hot + cold (+ aspect if any)", §5.6.7) with the dependency lists of the `query` golden.
/// `graph.edges` pages the T1 graph (`deps.csr` + overlay, §5.6.6); aspect records do not add edges and no method
/// exposes the aspect's dependency lists, so the aspect-only edges of v2.1's `outputBase` index (implicit toolchain
/// deps such as `current_cc_toolchain`/`malloc`, pip aliases resolved to their `pip_<py>_<pkg>` repositories) cannot
/// be served in daemon mode by design. Both goldens are reduced to the main repository.
pub fn after_sync_index(query: &Value, output_base: &Value) -> Value {
    let q = main_repo_only(query);
    let o = main_repo_only(output_base);
    json!({ "deps": q["deps"].clone(), "targets": o["targets"].clone() })
}

/// Builds the daemon's `index.json` from summaries and per-label direct dependencies.
pub fn index_json(summaries: &[gd_proto::TargetSummaryWire], deps: &BTreeMap<String, Vec<String>>) -> Value {
    let targets: Vec<Value> = summaries.iter().map(summary_v21).collect();
    let deps: Map<String, Value> = deps.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    canonical_index(&json!({ "deps": Value::Object(deps), "targets": targets }))
}

// ------------------------------------------------------------------------------------------------ run configurations

/// The label a v2.1 run configuration names (`"test //a:b"`, `"run //a:b"`), if any.
pub fn config_label(name: &str) -> Option<&str> {
    name.split_once(' ').map(|(_, l)| l).filter(|l| l.starts_with("//") || l.starts_with('@'))
}

/// Run configurations as v2.1 `runconfigs.json` values (keys sorted).
pub fn configs_v21(items: &[gd_proto::ConfigSpecWire], n: &Norm) -> Vec<Value> {
    items
        .iter()
        .map(|c| {
            json!({
                "args": c.args.iter().map(|a| n.apply(a)).collect::<Vec<_>>(),
                "id": c.id,
                "name": c.name,
                "plugin_tests": c.plugin_tests,
                "test": c.test,
            })
        })
        .collect()
}

/// Compares the daemon's run configurations with the golden: the golden must be the exact prefix; anything after it
/// must name an out-of-scope label (§4.9 #35: top-k, scope first). Returns `(problems, extras)`.
pub fn compare_configs(
    golden: &[Value],
    daemon: &[Value],
    in_scope: &dyn Fn(&str) -> bool,
) -> (Vec<String>, Vec<String>) {
    let mut problems = Vec::new();
    for (i, g) in golden.iter().enumerate() {
        match daemon.get(i) {
            Some(d) if d == g => {}
            Some(d) => problems.push(format!("config #{i}: golden {g} != daemon {d}")),
            None => problems.push(format!("config #{i} missing: {g}")),
        }
    }
    let mut extras = Vec::new();
    for d in daemon.iter().skip(golden.len()) {
        let name = d.get("name").and_then(|v| v.as_str()).unwrap_or_default();
        extras.push(name.to_string());
        if config_label(name).is_none_or(in_scope) {
            problems.push(format!("extra in-scope config after the golden ones: {name}"));
        }
    }
    (problems, extras)
}

// ------------------------------------------------------------------------------------------------ diagnostics

/// v2.1 `Severity` Debug spelling of a wire severity.
pub fn severity_v21(s: gd_proto::SeverityWire) -> &'static str {
    match s {
        gd_proto::SeverityWire::Error => "Error",
        gd_proto::SeverityWire::Warning => "Warning",
        gd_proto::SeverityWire::Info => "Info",
        gd_proto::SeverityWire::Hint => "Hint",
        gd_proto::SeverityWire::Unknown => "Unknown",
    }
}

/// gd-cli's `diagnostics.txt`: `path:line[:col]: Severity: first message line`, files by path, diagnostics by (line,
/// column, message).
pub fn diagnostic_lines(files: &[gd_proto::FileDiags], n: &Norm) -> Vec<String> {
    let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in files {
        let mut diags: Vec<_> = f.diags.iter().collect();
        diags.sort_by(|a, b| (a.line, a.column, &a.message).cmp(&(b.line, b.column, &b.message)));
        let lines = diags
            .into_iter()
            .map(|d| {
                let col = d.column.map(|c| format!(":{c}")).unwrap_or_default();
                let msg = d.message.lines().next().unwrap_or_default();
                n.apply(&format!("{}:{}{col}: {}: {msg}", f.path, d.line, severity_v21(d.severity)))
            })
            .collect();
        by.entry(f.path.clone()).or_default().extend::<Vec<String>>(lines);
    }
    by.into_values().flatten().collect()
}

/// The last `Diagnostics` effect of a set (`"Sync"`/`"Build"`) in a golden `effects.jsonl`, as lines like
/// [`diagnostic_lines`] (the goldens are normalised already).
pub fn golden_effect_diagnostics(effects_jsonl: &str, set: &str) -> Option<Vec<String>> {
    let mut last = None;
    for line in effects_jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(d) = v.get("Diagnostics") else { continue };
        if d.get("set").and_then(|s| s.as_str()) != Some(set) {
            continue;
        }
        let mut files = Vec::new();
        for f in d.get("files").and_then(|f| f.as_array()).into_iter().flatten() {
            let path = f.get("path").and_then(|p| p.as_str()).unwrap_or_default().to_string();
            let mut diags = Vec::new();
            for x in f.get("diags").and_then(|d| d.as_array()).into_iter().flatten() {
                let sev = match x.get("severity").and_then(|s| s.as_str()).unwrap_or_default() {
                    "Error" => gd_proto::SeverityWire::Error,
                    "Warning" => gd_proto::SeverityWire::Warning,
                    "Info" => gd_proto::SeverityWire::Info,
                    "Hint" => gd_proto::SeverityWire::Hint,
                    _ => gd_proto::SeverityWire::Unknown,
                };
                diags.push(gd_proto::BuildDiagWire {
                    path: x.get("path").and_then(|p| p.as_str()).unwrap_or_default().to_string(),
                    line: x.get("line").and_then(|l| l.as_u64()).unwrap_or(0) as u32,
                    column: x.get("column").and_then(|c| c.as_u64()).map(|c| c as u32),
                    severity: sev,
                    message: x.get("message").and_then(|m| m.as_str()).unwrap_or_default().to_string(),
                    label: x.get("label").and_then(|l| l.as_str()).map(str::to_string),
                });
            }
            files.push(gd_proto::FileDiags { path, diags });
        }
        last = Some(diagnostic_lines(&files, &Norm::default()));
    }
    last
}

// ------------------------------------------------------------------------------------------------ files

/// gd-cli's `aspect.txt` of a workspace: `<rel> <bytes> <hex16 fnv1a64>` of every file below `.bazelbsp/` except
/// The Project Structure hand-over (`gd_model_writers::project_structure::FILE`): a file golden, not an aspect file.
pub const PROJECT_STRUCTURE: &str = ".bazelbsp/project-structure.json";

/// The daemon's `.bazelbsp/project-structure.json` as the in-IDE engine writes it: without the excluded
/// `.bazelbsp/gd` (the companion aspect exists in daemon mode only, docs/DESIGN-v4-lsp.md D33).
pub fn engine_view_of_structure(text: &str) -> String {
    text.lines().filter(|l| l.trim() != "\".bazelbsp/gd\",").map(|l| format!("{l}\n")).collect()
}

/// `.bazelbsp/.bazelproject`, normalised, sorted by path.
pub fn aspect_txt(ws: &Path, n: &Norm) -> String {
    let mut files = BTreeSet::new();
    walk(&ws.join(".bazelbsp"), ".bazelbsp", &mut files);
    let mut out = String::new();
    for rel in files {
        // The companion aspect, the materialised generated sources, the Go driver files every daemon sync writes
        // (0.1.4: zero-touch gopls) and the self-check reports are daemon-only (docs/DESIGN-v4-lsp.md D33): the v2.1
        // (in-IDE engine) goldens do not have them. The shared ownership ledger `.bazelbsp/model-files.json` (0.2.1)
        // lists the daemon's extra files (java-analyzer.toml, the Project Structure hand-over), so it differs from the
        // in-IDE engine's by design.
        if rel == ".bazelbsp/.bazelproject"
            || rel == ".bazelbsp/model-files.json"
            || rel == PROJECT_STRUCTURE
            || rel.starts_with(".bazelbsp/gd/")
            || rel.starts_with(".bazelbsp/gensrc/")
            || rel.starts_with(".bazelbsp/driver-tmp/")
            || rel.starts_with(".bazelbsp/gopackagesdriver")
            || rel.starts_with(".bazelbsp/self-check")
            || rel == ".bazelbsp/go-packages"
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(ws.join(&rel)) else { continue };
        let text = n.apply(&text);
        let hash = gd_core::hex16(gd_core::fnv1a64(text.as_bytes()));
        out.push_str(&format!("{rel} {} {hash}\n", text.len()));
    }
    out
}

fn walk(dir: &Path, rel: &str, out: &mut BTreeSet<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let r = format!("{rel}/{name}");
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(&e.path(), &r, out),
            Ok(t) if t.is_file() => {
                out.insert(r);
            }
            _ => {}
        }
    }
}

/// A short line diff (`-` golden, `+` actual) of the first `max` differing lines; empty when equal.
pub fn line_diff(golden: &str, actual: &str, max: usize) -> String {
    if golden == actual {
        return String::new();
    }
    let g: Vec<&str> = golden.lines().collect();
    let a: Vec<&str> = actual.lines().collect();
    let gs: BTreeSet<&str> = g.iter().copied().collect();
    let as_: BTreeSet<&str> = a.iter().copied().collect();
    let mut out = Vec::new();
    for l in &g {
        if !as_.contains(l) {
            out.push(format!("- {l}"));
        }
    }
    for l in &a {
        if !gs.contains(l) {
            out.push(format!("+ {l}"));
        }
    }
    if out.is_empty() {
        out.push(format!("(same lines, different order or line count: {} vs {} lines)", g.len(), a.len()));
    }
    let n = out.len();
    out.truncate(max);
    if n > max {
        out.push(format!("… {} more", n - max));
    }
    out.join("\n")
}

/// Pretty JSON with a trailing newline.
pub fn pretty(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap_or_default();
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn norm_both_spellings_longest_first() {
        let n =
            Norm::default().path("/private/tmp/w/ob", "$OUTPUT_BASE").path("/tmp/w/ob/execroot/_main", "$EXEC_ROOT");
        assert_eq!(n.apply("/tmp/w/ob/execroot/_main/x /private/tmp/w/ob/y"), "$EXEC_ROOT/x $OUTPUT_BASE/y");
        assert_eq!(n.apply("/private/tmp/w/ob/execroot/_main"), "$EXEC_ROOT");
        assert_eq!(spellings("/Users/x/"), vec!["/Users/x".to_string()]);
        assert!(spellings("").is_empty());
    }

    #[test]
    fn scope_of_the_multilang_project_view() {
        let pv = std::fs::read_to_string(repo().join("fixtures/ws-multilang/.bazelproject")).unwrap();
        let s = Scope::parse(&pv);
        assert_eq!(s, Scope { include: vec![String::new()], exclude: vec!["broken".into()] });
        assert!(s.contains_label("//cpp:binary"));
        assert!(s.contains_label("//python/libs/my_lib:my_lib"));
        assert!(!s.contains_label("//broken:cpp_test"));
        assert!(!s.contains_label("//broken/sub:x"));
        assert!(s.contains_label("//brokenish:x"));
        assert!(!s.contains_label("@@rules_cc+//:link_extra_lib"));
        let s = Scope::parse("# c\nderive_targets_from_directories: true\ndirectories: .\n");
        assert_eq!(s, Scope { include: vec![String::new()], exclude: vec![] });
        assert!(Scope::tags_allowed(&["local".into()]));
        assert!(!Scope::tags_allowed(&["manual".into()]) && !Scope::tags_allowed(&["no-ide".into()]));
        // v2.1's tag regex matches substrings of the tag list.
        assert!(!Scope::tags_allowed(&["x".into(), "manual-only".into()]));
        assert!(!Scope::tags_allowed(&["no-ide-please".into()]));
        // Bazel's attr() drops untagged configuration rules (ws-minimal's root package), keeps tagged ones.
        assert!(!Scope::v21_query_keeps("config_setting", &[]));
        assert!(!Scope::v21_query_keeps("constraint_value", &[]));
        assert!(Scope::v21_query_keeps("config_setting", &["x".into()]));
        assert!(!Scope::v21_query_keeps("config_setting", &["manual".into()]));
        assert!(Scope::v21_query_keeps("filegroup", &[]) && Scope::v21_query_keeps("alias", &[]));
        assert!(!Scope::v21_query_keeps("java_library", &["no-ide".into()]));
        let s = Scope::parse("directories:\n  java/\n  -java/gen\ntargets:\n  //x:y\n");
        assert!(s.contains_pkg("java/a") && !s.contains_pkg("java/gen/b") && !s.contains_pkg("go"));
    }

    #[test]
    fn index_from_summaries_matches_the_query_golden_form() {
        let golden: Value = serde_json::from_str(
            &std::fs::read_to_string(repo().join("fixtures/ws-multilang/expected/query/index.json")).unwrap(),
        )
        .unwrap();
        let golden = canonical_index(&golden);
        // Rebuild it from wire summaries: the conversion is lossless for every field of the v2.1 shape.
        let mut sums = Vec::new();
        for t in golden["targets"].as_array().unwrap() {
            let s = |k: &str| t[k].as_str().map(str::to_string);
            let v = |k: &str| t[k].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
            sums.push(gd_proto::TargetSummaryWire {
                label: s("label").unwrap(),
                kind: s("kind").unwrap(),
                is_test: t["is_test"].as_bool().unwrap(),
                is_executable: t["is_executable"].as_bool().unwrap(),
                tags: v("tags"),
                langs: v("langs"),
                srcs: v("srcs"),
                main_class: s("main_class"),
                test_class: s("test_class"),
                main_file: s("main_file"),
                build_file: s("build_file"),
                build_line: t["build_line"].as_u64().map(|l| l as u32),
                external: t["external"].as_bool().unwrap(),
                source: "query".into(),
            });
        }
        sums.reverse();
        let mut deps = BTreeMap::new();
        for (k, v) in golden["deps"].as_object().unwrap() {
            let mut l: Vec<String> = v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
            l.reverse();
            deps.insert(k.clone(), l);
        }
        deps.insert("//go:library".into(), Vec::new()); // empty lists are dropped
        assert_eq!(index_json(&sums, &deps), golden);
    }

    #[test]
    fn after_sync_index_takes_aspect_summaries_and_t1_deps() {
        let load = |ws: &str, kind: &str| -> Value {
            let p = repo().join(format!("fixtures/{ws}/expected/{kind}/index.json"));
            serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
        };
        let (q, o) = (load("ws-multilang", "query"), load("ws-multilang", "outputBase"));
        let want = after_sync_index(&q, &o);
        // Dependencies: exactly T1's (no aspect-only implicit toolchain deps, pip aliases unresolved).
        assert_eq!(want["deps"], main_repo_only(&q)["deps"]);
        let text = pretty(&want);
        assert!(!text.contains("current_cc_toolchain") && !text.contains("pip_312_"), "{text}");
        assert!(text.contains("@@rules_python++pip+pip//pytest:pkg"));
        // Targets: the aspect-merged summaries of the main repository.
        assert_eq!(want["targets"], main_repo_only(&o)["targets"]);
        let kt = want["targets"].as_array().unwrap().iter().find(|t| t["label"] == "//kotlin:test").unwrap();
        assert_eq!(kt["main_class"], "com.google.testing.junit.runner.BazelTestRunner");
        assert_eq!(kt["source"], "Aspect");
        assert!(want["targets"].as_array().unwrap().iter().all(|t| t["external"] == false));
        // ws-minimal: the summaries differ from T1 (executables), the deps do not.
        let (q, o) = (load("ws-minimal", "query"), load("ws-minimal", "outputBase"));
        let want = after_sync_index(&q, &o);
        assert_eq!(want["deps"], main_repo_only(&q)["deps"]);
        let words = want["targets"].as_array().unwrap().iter().find(|t| t["label"] == "//lib:words").unwrap();
        assert_eq!(words["is_executable"], true);
    }

    #[test]
    fn configs_prefix_and_out_of_scope_extras() {
        let pv = Scope::parse("directories:\n  .\n  -broken\n");
        let scope = |l: &str| pv.contains_label(l);
        let c = |name: &str| json!({"args": [], "id": name, "name": name, "plugin_tests": false, "test": false});
        let golden = vec![c("Bazel run (plugin)"), c("run //a:b")];
        let mut daemon = golden.clone();
        daemon.push(c("test //broken:t"));
        let (p, extras) = compare_configs(&golden, &daemon, &scope);
        assert!(p.is_empty(), "{p:?}");
        assert_eq!(extras, vec!["test //broken:t"]);
        daemon.push(c("run //c:d"));
        assert_eq!(compare_configs(&golden, &daemon, &scope).0.len(), 1);
        let (p, _) = compare_configs(&golden, &daemon[..1], &scope);
        assert_eq!(p.len(), 1);
        let n = Norm::default().path("/tmp/s/runs", "$DATA");
        let w = gd_proto::ConfigSpecWire {
            id: "i".into(),
            name: "test //a:b".into(),
            args: vec!["--build_event_json_file=/private/tmp/s/runs/bep-run-1.json".into()],
            test: true,
            plugin_tests: true,
        };
        assert_eq!(configs_v21(&[w], &n)[0]["args"][0], "--build_event_json_file=$DATA/bep-run-1.json");
        assert_eq!(config_label("Bazel run (plugin)"), None);
    }

    #[test]
    fn diagnostics_like_gd_cli_and_from_golden_effects() {
        let effects =
            std::fs::read_to_string(repo().join("fixtures/ws-multilang/expected/outputBase/effects.jsonl")).unwrap();
        let lines = golden_effect_diagnostics(&effects, "Sync").unwrap();
        assert_eq!(
            lines,
            vec![
                "$WORKSPACE/.bazelproject:9:1: Warning: Section 'python_code_generator_rule_names' is not supported \
                 and will be ignored"
            ]
        );
        assert!(golden_effect_diagnostics(&effects, "Nope").is_none());
        let n = Norm::default().path("/tmp/ws", "$WORKSPACE");
        let d = |line, col, sev, msg: &str| gd_proto::BuildDiagWire {
            path: "/private/tmp/ws/b/x.cc".into(),
            line,
            column: col,
            severity: sev,
            message: msg.into(),
            label: None,
        };
        let files = vec![
            gd_proto::FileDiags {
                path: "/private/tmp/ws/b/x.cc".into(),
                diags: vec![
                    d(5, Some(2), gd_proto::SeverityWire::Error, "second\n  detail"),
                    d(1, None, gd_proto::SeverityWire::Warning, "first"),
                ],
            },
            gd_proto::FileDiags {
                path: "/private/tmp/ws/a/BUILD".into(),
                diags: vec![d(3, Some(1), gd_proto::SeverityWire::Error, "a")],
            },
        ];
        assert_eq!(
            diagnostic_lines(&files, &n),
            vec![
                "$WORKSPACE/a/BUILD:3:1: Error: a",
                "$WORKSPACE/b/x.cc:1: Warning: first",
                "$WORKSPACE/b/x.cc:5:2: Error: second"
            ]
        );
    }

    #[test]
    fn aspect_listing_and_line_diff() {
        let d = std::env::temp_dir().join(format!("gd-wp31-aspect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".bazelbsp/config")).unwrap();
        std::fs::write(d.join(".bazelbsp/config/BUILD"), format!("# {}\n", d.display())).unwrap();
        std::fs::write(d.join(".bazelbsp/.bazelproject"), "x").unwrap();
        let n = Norm::default().path(&d.to_string_lossy(), "$WORKSPACE");
        let text = "# $WORKSPACE\n";
        let want =
            format!(".bazelbsp/config/BUILD {} {}\n", text.len(), gd_core::hex16(gd_core::fnv1a64(text.as_bytes())));
        assert_eq!(aspect_txt(&d, &n), want);
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(line_diff("a\nb\n", "a\nb\n", 5), "");
        assert_eq!(line_diff("a\nb\n", "a\nc\n", 5), "- b\n+ c");
        assert!(line_diff("a\nb\n", "b\na\n", 5).contains("different order"));
        assert!(line_diff("1\n2\n3\n", "4\n5\n6\n", 2).ends_with("… 4 more"));
    }
}
