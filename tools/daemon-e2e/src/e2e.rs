//! `daemon-e2e e2e …` / `daemon-e2e reopen …` — the daemon-mode end-to-end check against real Bazel (WP31,
//! docs/DESIGN-v3-daemon.md §12.1: "e2e against real Bazel on `fixtures/ws-multilang` reproduces the v2.1 e2e goldens
//! in daemon mode (index, run configs, model files, diagnostics)"). `scripts/e2e-daemon.sh` prepares the workspace
//! copy, starts the daemon through the launcher's `ensure` (the plugin's path, §3.3) and runs these subcommands.
//!
//! `e2e` acts like the plugin on a first open of the project: `hello`, `root.open` (v2.1 default settings, every
//! grant), wait for the first full T1, compare the index with the v2.1 query golden, `sync.start{Full}` (the plugin's
//! "Sync"), compare model files, `.bazelbsp/` aspect files, run configurations and sync diagnostics, then build the
//! fixture's broken targets and compare the build diagnostics. `reopen` runs after a daemon restart: the index must be
//! served from disk without a new full T1 (§13.3 item 3, U-30) and the root's sync state must survive.
//!
//! With `--external <apparent name>` (ws-multilang: `rules_java`), `e2e` finally completes `@<name>//` the way the
//! editor does: the request names the repository by its apparent name, the daemon indexes the fetched repository
//! implicitly (`indexExternalRepos = onDemand`) and must then complete its packages and targets in the typed form
//! (post-release: every external repository was indexed with 0 packages). `reopen` checks that the restarted daemon
//! completes them at once, from disk, without indexing the repository again.
//!
//! Every check prints `PASS|FAIL|SKIP <name>: <detail>`; the outputs (normalised like the goldens) and a
//! `report.json` go to `--out`. Exit 0 when nothing failed, 1 otherwise, 2 on usage errors.

use crate::golden::{self, Norm, Scope};
use crate::rpc::{Session, plugin_root_open};
use gd_proto::methods::{self as m};
use gd_proto::{Event, GraphDir, PageReq};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Usage of the two subcommands.
pub const USAGE: &str = "\
daemon-e2e e2e    --socket <sock> --workspace <ws> --golden <fixtures/ws/expected> --out <dir>
                  [--build <label,…>] [--timeout-s 900] [--output-base <dir>] [--external <apparent repo>]
daemon-e2e reopen --socket <sock> --workspace <ws> --previous <report.json> --out <dir> [--watch-s 8]
                  [--external <apparent repo>]";

/// Result of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Passed.
    Pass,
    /// Failed.
    Fail,
    /// Not applicable in this configuration (reason in the detail).
    Skip,
}

/// One named check.
#[derive(Debug, Clone)]
pub struct Check {
    /// Name.
    pub name: String,
    /// Status.
    pub status: Status,
    /// Detail line(s).
    pub detail: String,
}

/// Collected checks and measurements of a run.
#[derive(Debug, Default)]
pub struct Report {
    /// Checks in order.
    pub checks: Vec<Check>,
    /// Measurements (`name` → value).
    pub numbers: BTreeMap<String, Value>,
}

impl Report {
    fn add(&mut self, name: &str, status: Status, detail: impl Into<String>) {
        let detail = detail.into();
        let tag = match status {
            Status::Pass => "PASS",
            Status::Fail => "FAIL",
            Status::Skip => "SKIP",
        };
        println!("{tag} {name}: {}", detail.lines().next().unwrap_or_default());
        for l in detail.lines().skip(1).take(40) {
            println!("    {l}");
        }
        self.checks.push(Check { name: name.into(), status, detail });
    }

    fn pass_if(&mut self, name: &str, ok: bool, pass: impl Into<String>, fail: impl Into<String>) {
        if ok { self.add(name, Status::Pass, pass) } else { self.add(name, Status::Fail, fail) }
    }

    fn num(&mut self, name: &str, v: impl Into<Value>) {
        self.numbers.insert(name.into(), v.into());
    }

    /// No check failed.
    pub fn ok(&self) -> bool {
        !self.checks.iter().any(|c| c.status == Status::Fail)
    }

    /// The JSON form written to `report.json`.
    pub fn to_json(&self) -> Value {
        let checks: Vec<Value> = self
            .checks
            .iter()
            .map(|c| {
                let s = match c.status {
                    Status::Pass => "pass",
                    Status::Fail => "fail",
                    Status::Skip => "skip",
                };
                json!({"name": c.name, "status": s, "detail": c.detail})
            })
            .collect();
        json!({"ok": self.ok(), "checks": checks, "numbers": self.numbers})
    }
}

/// Parsed `--flag value` arguments.
struct Args {
    vals: BTreeMap<String, String>,
}

impl Args {
    fn parse(args: &[String]) -> Result<Args, String> {
        let mut vals = BTreeMap::new();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let Some(k) = a.strip_prefix("--") else { return Err(format!("unexpected argument {a:?}")) };
            let v = it.next().ok_or_else(|| format!("--{k} needs a value"))?;
            vals.insert(k.to_string(), v.clone());
        }
        Ok(Args { vals })
    }

    fn req(&self, k: &str) -> Result<&str, String> {
        self.vals.get(k).map(String::as_str).ok_or_else(|| format!("--{k} is required"))
    }

    fn get(&self, k: &str) -> Option<&str> {
        self.vals.get(k).map(String::as_str)
    }

    fn secs(&self, k: &str, d: u64) -> Result<Duration, String> {
        match self.get(k) {
            None => Ok(Duration::from_secs(d)),
            Some(v) => v.parse().map(Duration::from_secs).map_err(|_| format!("--{k}: not a number: {v}")),
        }
    }
}

fn write(out: &Path, rel: &str, text: &str) -> Result<(), String> {
    let p = out.join(rel);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))
}

fn read(p: &Path) -> Result<String, String> {
    std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// The canonical workspace path as the IDE reports it (physical path).
fn canonical(ws: &str) -> String {
    std::fs::canonicalize(ws).map_or_else(|_| ws.to_string(), |p| p.to_string_lossy().to_string())
}

/// The output base the sync reported (`[gleisdreieck] info source: output base (<dir>)`).
pub fn output_base_of(events: &[gd_proto::EventFrame]) -> Option<String> {
    events.iter().rev().find_map(|f| match &f.ev {
        Event::Output { text, .. } => text.lines().find_map(|l| {
            l.strip_prefix("[gleisdreieck] info source: output base (")
                .and_then(|r| r.strip_suffix(')'))
                .map(str::to_string)
        }),
        _ => None,
    })
}

/// Every main-repository target of the index (`target.search ""` pages).
fn all_labels(s: &mut Session) -> Result<Vec<String>, String> {
    let hits = s.all_pages::<m::TargetSearch, _>(
        |cursor| m::SearchParams { query: String::new(), page: PageReq { cursor, limit: 200 }, ..Default::default() },
        10_000,
    )?;
    let mut labels: Vec<String> = hits.into_iter().map(|h| h.target.label).collect();
    labels.sort();
    labels.dedup();
    Ok(labels)
}

/// `index.json` of the in-scope targets: `target.info` summaries and direct dependencies (`graph.edges`).
/// Returns `(index.json, all main-repository targets, in-scope labels)`.
fn daemon_index(s: &mut Session, scope: &Scope) -> Result<(Value, usize, std::collections::BTreeSet<String>), String> {
    let all = all_labels(s)?;
    let labels: Vec<String> = all.iter().filter(|l| scope.contains_label(l)).cloned().collect();
    let mut sums = Vec::new();
    for chunk in labels.chunks(64) {
        let infos = s.call::<m::TargetInfo>(&m::LabelsParams { labels: chunk.to_vec() })?;
        for (l, i) in chunk.iter().zip(infos) {
            let sum = i.ok_or_else(|| format!("target.info: no record for {l}"))?.summary;
            if Scope::v21_query_keeps(&sum.kind, &sum.tags) {
                sums.push(sum);
            }
        }
    }
    let labels: Vec<String> = sums.iter().map(|t| t.label.clone()).collect();
    let mut deps = BTreeMap::new();
    for l in &labels {
        let rows = s.all_pages::<m::GraphEdges, _>(
            |cursor| m::GraphEdgesParams {
                label: l.clone(),
                dir: GraphDir::Deps,
                // The v2.1 dependency attributes (`gd_index::DEP_ATTRS`): every kind but `data`, which only the
                // daemon's index records (EdgeKind bits: compile 1, runtime 2, data 4, exports 8, other 16).
                kinds: 1 | 2 | 8 | 16,
                depth: 1,
                page: PageReq { cursor, limit: 500 },
            },
            100,
        )?;
        deps.insert(l.clone(), rows.into_iter().map(|r| r.to).collect());
    }
    Ok((golden::index_json(&sums, &deps), all.len(), labels.into_iter().collect()))
}

/// Completing `@<repo>//` like the editor: the package completions (all in the typed `@<repo>//` form, else an error)
/// and the target completions of the first package (root package first) that has any; the first of those must
/// resolve (`label.resolve`) to a target.
fn external_completions(s: &mut Session, repo: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let complete = |s: &mut Session, prefix: String| {
        s.call::<m::LabelComplete>(&m::CompleteParams { prefix, limit: 100, ..Default::default() })
    };
    let typed = format!("@{repo}//");
    let comp = complete(s, typed.clone())?;
    if let Some(bad) = comp.items.iter().find(|i| !i.text.starts_with(&typed)) {
        return Err(format!("completion {:?} of {typed} is not in the typed form", bad.text));
    }
    let pkgs: Vec<String> =
        comp.items.iter().filter(|i| i.kind == gd_proto::CompletionKindWire::Package).map(|i| i.text.clone()).collect();
    for p in std::iter::once(typed.clone()).chain(pkgs.iter().cloned()) {
        let targets: Vec<String> = complete(s, format!("{p}:"))?
            .items
            .into_iter()
            .filter(|i| i.kind == gd_proto::CompletionKindWire::Target)
            .map(|i| i.text)
            .collect();
        if !targets.is_empty() {
            // The completed label, typed with the apparent name, resolves to the indexed target.
            let res = s.call::<m::LabelResolve>(&m::ResolveParams {
                from_pkg: String::new(),
                labels: vec![targets[0].clone()],
            })?;
            if !matches!(res.first(), Some(gd_proto::ResolutionWire::Target { .. })) {
                return Err(format!("label.resolve of {} is {res:?}, not a target", targets[0]));
            }
            return Ok((pkgs, targets));
        }
    }
    Ok((pkgs, Vec::new()))
}

fn compare_text(r: &mut Report, name: &str, golden: &str, actual: &str, what: &str) {
    let d = golden::line_diff(golden, actual, 30);
    r.pass_if(name, d.is_empty(), format!("{what} equal to the golden"), format!("{what} differ from the golden\n{d}"));
}

/// `daemon-e2e e2e …`.
pub fn e2e(args: &[String]) -> Result<i32, String> {
    let a = Args::parse(args)?;
    let socket = PathBuf::from(a.req("socket")?);
    let ws_arg = a.req("workspace")?;
    let ws = canonical(ws_arg);
    let gold = PathBuf::from(a.req("golden")?);
    let out = PathBuf::from(a.req("out")?);
    let timeout = a.secs("timeout-s", 900)?;
    let build: Vec<String> = a.get("build").map(|b| b.split(',').map(str::to_string).collect()).unwrap_or_default();
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut r = Report::default();
    let t0 = Instant::now();
    let mut s = Session::connect(&socket)?;
    let workspace = s.daemon_field("workspace");
    r.pass_if(
        "hello",
        canonical(&workspace) == ws,
        format!("daemon {} pid {} serves {workspace}", s.daemon_field("version"), s.daemon_pid()),
        format!("daemon serves {workspace}, expected {ws}"),
    );
    // The project view, or the v2.1 default view (the whole workspace) without one.
    let scope = match read(&Path::new(&ws).join(".bazelproject")) {
        Ok(text) => Scope::parse(&text),
        Err(_) => Scope { include: vec![String::new()], exclude: Vec::new() },
    };
    // Files the v2.1 engine recorded as its own (`meta.written`): `model.files` must list them as owned.
    let written: Vec<String> = serde_json::from_str::<Value>(&read(&gold.join("outputBase/meta.json"))?)
        .ok()
        .and_then(|m| m.get("written").and_then(|w| w.as_object()).map(|w| w.keys().cloned().collect()))
        .unwrap_or_default();

    // First open: root.open, then the first full T1 (index only, no aspect).
    let opened = s.call::<m::RootOpenM>(&plugin_root_open(&ws))?;
    r.num("root_open_gen", opened.generation);
    let t = Instant::now();
    let stats = s.wait_t1(&ws, timeout)?;
    r.num("t1_first_index_s", t.elapsed().as_secs_f64());
    r.num("t1_targets", stats.targets);
    r.num("t1_packages", stats.packages);
    r.pass_if(
        "t1",
        stats.t1_complete && stats.failed_packages == 0,
        format!("{} targets in {} packages after {:.1} s", stats.targets, stats.packages, t.elapsed().as_secs_f64()),
        format!("t1: {stats:?}"),
    );

    // Index (T1) against the v2.1 query golden.
    let (idx, total, in_scope) = daemon_index(&mut s, &scope)?;
    let idx_text = golden::pretty(&idx);
    write(&out, "index.json", &idx_text)?;
    let want: Value = serde_json::from_str(&read(&gold.join("query/index.json"))?).map_err(|e| e.to_string())?;
    let want_text = golden::pretty(&golden::canonical_index(&want));
    r.num("index_targets_total", total);
    compare_text(&mut r, "index", &want_text, &idx_text, "T1 index (in-scope targets, summaries + direct deps)");

    // The plugin's "Sync" (T2 of the project-view scope).
    s.drain()?;
    let t = Instant::now();
    let job = s.call::<m::SyncStart>(&m::SyncStartParams {
        root: ws.clone(),
        mode: gd_proto::SyncMode::Full { build: false },
        interactive: true,
    })?;
    let fin = s.wait_job(job, timeout)?;
    r.num("t2_sync_s", t.elapsed().as_secs_f64());
    r.pass_if(
        "sync",
        fin.ok && fin.outcome == gd_proto::Outcome::Complete,
        format!("sync job {job} finished ok ({:?}) after {:.1} s", fin.outcome, fin.secs),
        format!("sync job {job}: ok={} outcome={:?}", fin.ok, fin.outcome),
    );
    let ob = a.get("output-base").map(str::to_string).or_else(|| output_base_of(&s.events)).unwrap_or_default();
    let n = Norm::default()
        .path(&format!("{ob}/execroot/_main"), "$EXEC_ROOT")
        .path(&ob, "$OUTPUT_BASE")
        .path(&ws, "$WORKSPACE")
        .path(ws_arg, "$WORKSPACE");
    let events: Vec<Value> =
        s.events.iter().map(|f| serde_json::from_str(&n.apply(&json!(f).to_string())).unwrap_or(Value::Null)).collect();
    write(&out, "sync-events.jsonl", &events.iter().map(|v| format!("{v}\n")).collect::<String>())?;

    // Sync diagnostics.
    let sync_diags = s.all_pages::<m::DiagnosticsGet, _>(
        |cursor| m::DiagnosticsGetParams {
            root: ws.clone(),
            set: gd_proto::DiagSet::Sync,
            page: PageReq { cursor, limit: 0 },
        },
        100,
    )?;
    let got = golden::diagnostic_lines(&sync_diags, &n).join("\n");
    match golden::golden_effect_diagnostics(&read(&gold.join("outputBase/effects.jsonl"))?, "Sync") {
        Some(want) => compare_text(&mut r, "sync-diagnostics", &want.join("\n"), &got, "sync diagnostics"),
        None => r.add("sync-diagnostics", Status::Skip, "no sync diagnostics in the golden effects"),
    }

    // Model files (and their ownership hashes).
    let mut model_problems = Vec::new();
    let files_dir = gold.join("outputBase/files");
    let mut golden_files = std::collections::BTreeSet::new();
    walk_rel(&files_dir, "", &mut golden_files);
    for rel in golden_files.iter().filter_map(|f| f.strip_suffix(".golden")) {
        let want = read(&files_dir.join(format!("{rel}.golden")))?;
        let mut got =
            read(&Path::new(&ws).join(rel)).map(|t| n.apply(&t)).unwrap_or_else(|e| format!("<missing: {e}>"));
        if rel == golden::PROJECT_STRUCTURE {
            got = golden::engine_view_of_structure(&got);
        }
        write(&out, &format!("files/{rel}.golden"), &got)?;
        let d = golden::line_diff(&want, &got, 10);
        if !d.is_empty() {
            model_problems.push(format!("{rel}:\n{d}"));
        }
    }
    let owned = s.call::<m::ModelFiles>(&m::RootRef { root: ws.clone() })?;
    for f in &owned {
        let text = std::fs::read(Path::new(&ws).join(&f.path)).unwrap_or_default();
        if !f.owned || f.hash != gd_core::fnv1a64(&text) {
            model_problems.push(format!(
                "model.files: {} owned={} hash {} != file {}",
                f.path,
                f.owned,
                f.hash,
                gd_core::fnv1a64(&text)
            ));
        }
    }
    let listed: std::collections::BTreeSet<String> = owned.iter().map(|f| f.path.clone()).collect();
    for rel in &written {
        if !listed.contains(rel) {
            model_problems.push(format!("model.files does not list {rel} (v2.1 meta.written has it)"));
        }
    }
    r.num("model_files", owned.len());
    r.pass_if(
        "model-files",
        model_problems.is_empty(),
        format!(
            "{} generated files equal to the golden; {} owned model files (model.files hashes match the files)",
            golden_files.len(),
            owned.len()
        ),
        model_problems.join("\n"),
    );

    // Aspect files below .bazelbsp/.
    let aspect = golden::aspect_txt(Path::new(&ws), &n);
    write(&out, "aspect.txt", &aspect)?;
    // The in-IDE engine's shared ownership ledger is in its golden; the daemon's differs by design (golden::aspect_txt).
    let gold_aspect: String = read(&gold.join("outputBase/aspect.txt"))?
        .lines()
        .filter(|l| !l.starts_with(".bazelbsp/model-files.json "))
        .map(|l| format!("{l}\n"))
        .collect();
    compare_text(&mut r, "aspect", &gold_aspect, &aspect, "aspect files");

    // Run configurations.
    let runs = s.daemon_field("runs_dir");
    let rn = n.clone().path(&runs, "$DATA");
    let items = s.all_pages::<m::RunconfigsList, _>(
        |cursor| m::RunconfigsListParams { root: ws.clone(), page: PageReq { cursor, limit: 300 } },
        100,
    )?;
    let daemon_cfgs = golden::configs_v21(&items, &rn);
    write(&out, "runconfigs.json", &golden::pretty(&json!(daemon_cfgs)))?;
    let want: Vec<Value> =
        serde_json::from_str(&read(&gold.join("outputBase/runconfigs.json"))?).map_err(|e| e.to_string())?;
    let (problems, extras) = golden::compare_configs(&want, &daemon_cfgs, &|l: &str| in_scope.contains(l));
    r.num("runconfigs", daemon_cfgs.len());
    r.pass_if(
        "runconfigs",
        problems.is_empty(),
        format!(
            "{} configurations equal to the golden (in-scope prefix); {} out-of-scope extra(s) after them{}",
            want.len(),
            extras.len(),
            if extras.is_empty() { String::new() } else { format!(": {}", extras.join(", ")) }
        ),
        problems.join("\n"),
    );

    // The index after the sync: with aspect records stored it matches the outputBase golden.
    let st = s.call::<m::IndexStatsM>(&m::NoParams {})?;
    r.num("aspect_gen", st.aspect_gen);
    r.num("analysed_targets", st.analysed_targets);
    if st.analysed_targets == 0 {
        // A successful sync of a fixture always analyses targets: an index without aspect records means the daemon
        // dropped the T2 results (`IndexAccess::put_aspect`), which the v2.1 outputBase index golden would catch. A
        // failure, not a skip, so that the gap cannot pass the CI e2e unnoticed.
        r.add(
            "index-after-sync",
            Status::Fail,
            format!(
                "no aspect records in the index after a successful sync (aspect_gen {}, analysed_targets 0): the \
                 daemon does not store T2 results (put_aspect), so it cannot reproduce the outputBase index golden",
                st.aspect_gen
            ),
        );
    } else {
        let (idx, _, _) = daemon_index(&mut s, &scope)?;
        let text = golden::pretty(&idx);
        write(&out, "index-after-sync.json", &text)?;
        let load = |rel: &str| -> Result<Value, String> {
            serde_json::from_str(&read(&gold.join(rel))?).map_err(|e| format!("{rel}: {e}"))
        };
        // Summaries from the outputBase golden, dependency lists from T1's (`graph.edges` is the T1 graph).
        let want = golden::after_sync_index(&load("query/index.json")?, &load("outputBase/index.json")?);
        compare_text(
            &mut r,
            "index-after-sync",
            &golden::pretty(&want),
            &text,
            "index after the sync (main repository; aspect summaries, T1 edges)",
        );
    }

    // Build of the broken targets: diagnostics.
    if build.is_empty() {
        r.add("build", Status::Skip, "no --build targets");
    } else {
        s.drain()?;
        let t = Instant::now();
        let job = s.call::<m::BuildStart>(&m::BuildStartParams {
            root: ws.clone(),
            patterns: build.clone(),
            stage_id: None,
            title: "e2e build".into(),
        })?;
        let fin = s.wait_job(job, timeout)?;
        r.num("build_s", t.elapsed().as_secs_f64());
        let diags = s.all_pages::<m::DiagnosticsGet, _>(
            |cursor| m::DiagnosticsGetParams {
                root: ws.clone(),
                set: gd_proto::DiagSet::Build,
                page: PageReq { cursor, limit: 0 },
            },
            100,
        )?;
        let mut text = golden::diagnostic_lines(&diags, &n).join("\n");
        text.push('\n');
        write(&out, "build/diagnostics.txt", &text)?;
        r.pass_if(
            "build-exit",
            !fin.ok,
            format!("build of {} broken targets failed as expected ({:?})", build.len(), fin.outcome),
            "the build of the broken targets succeeded",
        );
        compare_text(
            &mut r,
            "build-diagnostics",
            &read(&gold.join("build/diagnostics.txt"))?,
            &text,
            "build diagnostics",
        );
    }
    // An external repository, named by its apparent name: implicit indexing, then completion in the typed form.
    if let Some(repo) = a.get("external") {
        let t = Instant::now();
        let mut last = Err("not asked".to_string());
        // The first request starts the implicit index of the fetched repository; poll until it completes.
        while t.elapsed() < timeout.min(Duration::from_secs(600)) {
            last = external_completions(&mut s, repo);
            if last.as_ref().is_ok_and(|(p, t)| !p.is_empty() && !t.is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        r.num("external_index_s", t.elapsed().as_secs_f64());
        match last {
            Ok((pkgs, targets)) => {
                r.num("external_packages_completed", pkgs.len());
                r.pass_if(
                    "external-repo",
                    !pkgs.is_empty() && !targets.is_empty(),
                    format!(
                        "@{repo}// completes {} packages ({}, …) and targets ({}, …) after {:.1} s",
                        pkgs.len(),
                        pkgs.first().map_or("", String::as_str),
                        targets.first().map_or("", String::as_str),
                        t.elapsed().as_secs_f64()
                    ),
                    format!(
                        "@{repo}// after {:.1} s: {} package completions, targets {targets:?} (the external \
                         repository was not indexed, or indexed without packages)",
                        t.elapsed().as_secs_f64(),
                        pkgs.len()
                    ),
                );
            }
            Err(e) => r.add("external-repo", Status::Fail, e),
        }
    } else {
        r.add("external-repo", Status::Skip, "no --external repository");
    }
    let built = s.call::<m::IndexStatsM>(&m::NoParams {})?;
    r.num("built_at_ms", built.built_at_ms);
    r.num("gen", built.generation);
    r.num("total_s", t0.elapsed().as_secs_f64());
    write(&out, "report.json", &golden::pretty(&r.to_json()))?;
    println!("e2e: {} checks, {}", r.checks.len(), if r.ok() { "all passed" } else { "FAILED" });
    Ok(if r.ok() { 0 } else { 1 })
}

fn walk_rel(dir: &Path, rel: &str, out: &mut std::collections::BTreeSet<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
        match e.file_type() {
            Ok(t) if t.is_dir() => walk_rel(&e.path(), &r, out),
            Ok(t) if t.is_file() => {
                out.insert(r);
            }
            _ => {}
        }
    }
}

/// `daemon-e2e reopen …`: after a daemon restart, the index is served from disk without a new full T1, and the
/// root's sync results (run configurations, model-file ownership) survive.
pub fn reopen(args: &[String]) -> Result<i32, String> {
    let a = Args::parse(args)?;
    let socket = PathBuf::from(a.req("socket")?);
    let ws_arg = a.req("workspace")?;
    let ws = canonical(ws_arg);
    let out = PathBuf::from(a.req("out")?);
    let watch = a.secs("watch-s", 8)?;
    let prev: Value = serde_json::from_str(&read(Path::new(a.req("previous")?))?).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut r = Report::default();
    let t = Instant::now();
    let mut s = Session::connect(&socket)?;
    r.num("connect_hello_ms", t.elapsed().as_secs_f64() * 1e3);
    let opened = s.call::<m::RootOpenM>(&plugin_root_open(&ws))?;
    let t_open = Instant::now();
    let first = s.call::<m::IndexStatsM>(&m::NoParams {})?;
    r.num("index_open_ms", t.elapsed().as_secs_f64() * 1e3);
    let prev_built = prev.pointer("/numbers/built_at_ms").and_then(|v| v.as_u64()).unwrap_or(0);
    r.pass_if(
        "index-served",
        first.t1_complete && first.targets > 0,
        format!(
            "index served at once: {} targets, gen {} ({} at root.open)",
            first.targets, first.generation, opened.generation
        ),
        format!("index not ready right after the restart: {first:?}"),
    );
    // An external repository indexed before the restart completes at once (persisted names and base).
    let external = a.get("external").map(|repo| (repo.to_string(), external_completions(&mut s, repo)));
    // Watch the events for a while: no full T1 (an `index` job re-querying everything) may start.
    let mut index_jobs = Vec::new();
    while t_open.elapsed() < watch {
        for f in s.poll()? {
            if let Event::JobStarted { job, kind: gd_proto::JobKind::Index, title, .. } = &f.ev {
                index_jobs.push(format!("{job} {title}"));
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let after = s.call::<m::IndexStatsM>(&m::NoParams {})?;
    r.pass_if(
        "no-reindex",
        after.built_at_ms == prev_built && index_jobs.iter().all(|j| !j.to_lowercase().contains("full")),
        format!(
            "base unchanged (built_at_ms {}); index jobs in {} s: {}",
            after.built_at_ms,
            watch.as_secs(),
            if index_jobs.is_empty() { "none".to_string() } else { index_jobs.join(", ") }
        ),
        format!("the index was rebuilt: built_at_ms {} -> {}; jobs {index_jobs:?}", prev_built, after.built_at_ms),
    );
    match external {
        Some((repo, Ok((pkgs, targets)))) => r.pass_if(
            "external-repo",
            !pkgs.is_empty() && !targets.is_empty() && index_jobs.iter().all(|j| !j.contains("listing packages")),
            format!("@{repo}// completes {} packages and targets at once, not indexed again", pkgs.len()),
            format!(
                "@{repo}// after the restart: {} package completions, targets {targets:?}, index jobs {index_jobs:?}",
                pkgs.len()
            ),
        ),
        Some((repo, Err(e))) => r.add("external-repo", Status::Fail, format!("@{repo}//: {e}")),
        None => r.add("external-repo", Status::Skip, "no --external repository"),
    }
    let st = s.call::<m::Status>(&m::RootRef { root: ws.clone() })?;
    r.pass_if(
        "sync-state",
        matches!(st.sync, gd_proto::SyncStatusWire::Synced { .. }),
        format!("root sync state survived: {:?}", st.sync),
        format!("root sync state after the restart: {:?}", st.sync),
    );
    let prev_cfgs = prev.pointer("/numbers/runconfigs").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let items = s.all_pages::<m::RunconfigsList, _>(
        |cursor| m::RunconfigsListParams { root: ws.clone(), page: PageReq { cursor, limit: 300 } },
        100,
    )?;
    r.pass_if(
        "runconfigs",
        items.len() == prev_cfgs && prev_cfgs > 0,
        format!("{} run configurations served after the restart", items.len()),
        format!("{} run configurations after the restart, {prev_cfgs} before", items.len()),
    );
    let files = s.call::<m::ModelFiles>(&m::RootRef { root: ws.clone() })?;
    let prev_files = prev.pointer("/numbers/model_files").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    if prev_files == 0 {
        r.add("model-ownership", Status::Skip, "the first open wrote no model files");
    } else {
        r.pass_if(
            "model-ownership",
            files.len() == prev_files && files.iter().all(|f| f.owned),
            format!("{} model files still owned", files.len()),
            format!("model files after the restart: {files:?} ({prev_files} before)"),
        );
    }
    write(&out, "report.json", &golden::pretty(&r.to_json()))?;
    println!("reopen: {} checks, {}", r.checks.len(), if r.ok() { "all passed" } else { "FAILED" });
    Ok(if r.ok() { 0 } else { 1 })
}

/// Usage of `nested`.
pub const NESTED_USAGE: &str = "\
daemon-e2e nested --socket <sock> --workspace <ws-multilang copy> --seed <fixtures/ws-multilang/expected> --out <dir>
                  [--timeout-s 900]";

/// `daemon-e2e nested …` (0.2.1, the user's 0.2.0 report): a project view **below** the root (`team/ide/.bazelproject`
/// with `directories: java kotlin`), model files the in-IDE engine wrote after the daemon's own last write (the
/// daemon's ledger has older hashes, the plugin sends no record: only the shared `.bazelbsp/model-files.json` the
/// in-IDE engine updates says they are ours — the original 0.2.0 bug), and the project view chosen during the session
/// with "Bazel: Use This Project View" (`root.update` with the override). A plain Sync must then write the JVM model
/// for that scope (`.classpath`, `workspace.json`, `java-analyzer.toml`, `.bazelbsp/flags`) and nothing outside it
/// (no Go packages), and the self-check must name the view (`PV_CHOSEN`). A `workspace.json` the user then edits is
/// kept by the next Sync and reported (`user_edited`). A second view without JVM directories must make the self-check
/// fail loudly with `MODEL_NOT_WRITTEN_BY_LAST_SYNC` / `no_jvm_targets_in_scope` instead of reporting the old files as
/// fresh.
pub fn nested(args: &[String]) -> Result<i32, String> {
    let a = Args::parse(args)?;
    let socket = PathBuf::from(a.req("socket")?);
    let ws = canonical(a.req("workspace")?);
    let seed = PathBuf::from(a.req("seed")?);
    let out = PathBuf::from(a.req("out")?);
    let timeout = a.secs("timeout-s", 900)?;
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let wsp = Path::new(&ws);
    let mut r = Report::default();
    // The in-IDE engine's files (marked as generated), recorded only in the shared ledger, as its write does.
    let mut seeded = BTreeMap::new();
    // The mark of gd_model_writers::GENERATED_MARK (tools do not depend on the writers crate).
    let classpath = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- generated by gleisdreieck (Bazel sync) - do not \
                     edit -->\n<classpath>\n\t<classpathentry kind=\"src\" path=\"stale/in-ide\"/>\n</classpath>\n";
    let wj = read(&seed.join("outputBase/files/workspace.json.golden"))?.replace("$WORKSPACE", &ws) + "\n";
    let ledger_rel = ".bazelbsp/model-files.json";
    let mut ledger: serde_json::Value = std::fs::read_to_string(wsp.join(ledger_rel))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| serde_json::json!({"version": 1, "files": {}}));
    for (rel, text) in [(".classpath", classpath.to_string()), ("workspace.json", wj)] {
        write(wsp, rel, &text)?;
        ledger["files"][rel] = serde_json::Value::String(gd_core::hex16(gd_core::fnv1a64(text.as_bytes())));
        seeded.insert(rel, text);
    }
    write(wsp, ledger_rel, &(serde_json::to_string_pretty(&ledger).unwrap_or_default() + "\n"))?;
    write(wsp, "team/ide/.bazelproject", "directories:\n  java\n  kotlin\nderive_targets_from_directories: true\n")?;
    write(wsp, "team/go/.bazelproject", "directories:\n  go\nderive_targets_from_directories: true\n")?;

    let mut s = Session::connect(&socket)?;
    let mut open = plugin_root_open(&ws);
    open.written.clear();
    s.call::<m::RootOpenM>(&open)?;
    let stats = s.wait_t1(&ws, timeout)?;
    r.pass_if("t1", stats.t1_complete, format!("{} targets", stats.targets), format!("t1: {stats:?}"));

    // "Bazel: Use This Project View" on team/ide/.bazelproject: root.update with the override, then Sync.
    let sync = |s: &mut Session| -> Result<bool, String> {
        s.drain()?;
        let job = s.call::<m::SyncStart>(&m::SyncStartParams {
            root: ws.clone(),
            mode: gd_proto::SyncMode::Full { build: false },
            interactive: true,
        })?;
        let fin = s.wait_job(job, timeout)?;
        Ok(fin.ok && fin.outcome == gd_proto::Outcome::Complete)
    };
    open.pv_override = Some("team/ide/.bazelproject".into());
    s.call::<m::RootUpdate>(&open)?;
    let ok = sync(&mut s)?;
    r.pass_if("sync-nested-view", ok, "sync with team/ide/.bazelproject finished", "the sync failed");
    let file = |rel: &str| std::fs::read_to_string(wsp.join(rel)).ok();
    let cp = file(".classpath").unwrap_or_default();
    let wj = file("workspace.json").unwrap_or_default();
    let mut problems = Vec::new();
    if Some(&cp) == seeded.get(".classpath") || !cp.contains("path=\"java") || !cp.contains("kotlin") {
        problems.push(format!(
            ".classpath not rewritten for the view:\n{}",
            cp.lines().take(12).collect::<Vec<_>>().join("\n")
        ));
    }
    if Some(&wj) == seeded.get("workspace.json") || !wj.contains("kotlin") {
        problems.push("workspace.json not rewritten".to_string());
    }
    if file("java-analyzer.toml").is_none() {
        problems.push("java-analyzer.toml missing".to_string());
    }
    if file(".bazelbsp/flags").is_none() {
        problems.push(".bazelbsp/flags missing".to_string());
    }
    let go = file(".bazelbsp/go-packages").unwrap_or_default();
    if go.lines().any(|l| l.starts_with("go")) {
        problems.push(format!("Go packages outside the view were synced: {go}"));
    }
    r.pass_if(
        "jvm-model-for-nested-view",
        problems.is_empty(),
        ".classpath, workspace.json, java-analyzer.toml and .bazelbsp/flags written for java/ and kotlin/ only",
        problems.join("\n"),
    );
    let self_check = |s: &mut Session| -> Result<String, String> {
        let job = s.call::<m::SelfCheckStart>(&m::SelfCheckParams {
            root: ws.clone(),
            file: Some("dts/.bazelproject".into()),
            active: false,
            plugin_version: "0.2.1".into(),
            ..Default::default()
        })?;
        s.wait_job(job, timeout)?;
        read(&wsp.join(".bazelbsp/self-check.md"))
    };
    let md = self_check(&mut s)?;
    write(&out, "self-check-1.md", &md)?;
    r.pass_if(
        "self-check-view",
        md.contains("[PV_CHOSEN]") && md.contains("team/ide/.bazelproject") && !md.contains("MODEL_NOT_WRITTEN"),
        "the self-check names the chosen view and the model is complete",
        md.lines().filter(|l| l.starts_with("## ")).collect::<Vec<_>>().join("\n"),
    );
    r.pass_if(
        "self-check-coverage-of-a-view",
        md.contains("COVERAGE_NOT_A_SOURCE"),
        "a focused .bazelproject is skipped, not NO_OWNING_TARGET",
        "coverage of a project view was not skipped",
    );
    // The user edits workspace.json after the sync wrote it (it keeps the shape of ours): the next Sync keeps it and
    // the self-check says so, with the way back.
    let mine = file("workspace.json").unwrap_or_default().replacen("\"modules\"", "\"modules\" ", 1);
    write(wsp, "workspace.json", &mine)?;
    let ok = sync(&mut s)?;
    let md = self_check(&mut s)?;
    write(&out, "self-check-edited.md", &md)?;
    r.pass_if(
        "user-edited-workspace-json-kept",
        ok && file("workspace.json").as_deref() == Some(mine.as_str())
            && md.contains("user_edited")
            && md.contains("Regenerate Language Server Files"),
        "a workspace.json edited after the sync wrote it is kept and reported as user_edited",
        md.lines().filter(|l| l.starts_with("## ") || l.contains("not written")).collect::<Vec<_>>().join("\n"),
    );
    // A view without Java/Kotlin: the old JVM files stay, the self-check says why loudly.
    open.pv_override = Some("team/go/.bazelproject".into());
    s.call::<m::RootUpdate>(&open)?;
    let ok = sync(&mut s)?;
    let md = self_check(&mut s)?;
    write(&out, "self-check-2.md", &md)?;
    r.pass_if(
        "self-check-model-not-written",
        ok && md.contains("[MODEL_NOT_WRITTEN_BY_LAST_SYNC]") && md.contains("no_jvm_targets_in_scope"),
        "a view without JVM directories: FAIL MODEL_NOT_WRITTEN_BY_LAST_SYNC (no_jvm_targets_in_scope)",
        md.lines().filter(|l| l.starts_with("## ") || l.contains("not written")).collect::<Vec<_>>().join("\n"),
    );
    // Back to the whole workspace for whatever runs next.
    open.pv_override = None;
    s.call::<m::RootUpdate>(&open)?;
    write(&out, "report.json", &serde_json::to_string_pretty(&r.to_json()).unwrap_or_default())?;
    println!("nested: {} checks, {}", r.checks.len(), if r.ok() { "all passed" } else { "FAILED" });
    Ok(if r.ok() { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_base_from_the_sync_log() {
        let f = |text: &str| gd_proto::EventFrame {
            seq: 1,
            root: None,
            ev: Event::Output { channel: Default::default(), job: None, text: text.into(), truncated: false },
        };
        let ev = vec![
            f("[gleisdreieck] $ bazel info\n"),
            f("[gleisdreieck] info source: output base (/private/tmp/o/abc)\n[gleisdreieck] next\n"),
        ];
        assert_eq!(output_base_of(&ev).as_deref(), Some("/private/tmp/o/abc"));
        assert_eq!(output_base_of(&ev[..1]), None);
    }

    #[test]
    fn args_and_report() {
        let a = Args::parse(&["--socket".into(), "/s".into(), "--timeout-s".into(), "5".into()]).unwrap();
        assert_eq!(a.req("socket").unwrap(), "/s");
        assert_eq!(a.secs("timeout-s", 1).unwrap(), Duration::from_secs(5));
        assert_eq!(a.secs("other", 1).unwrap(), Duration::from_secs(1));
        assert!(a.req("out").is_err());
        assert!(Args::parse(&["x".into()]).is_err());
        assert!(Args::parse(&["--k".into()]).is_err());
        let mut r = Report::default();
        r.add("a", Status::Pass, "fine");
        r.add("b", Status::Skip, "n/a");
        assert!(r.ok());
        r.pass_if("c", false, "", "broken\nline 2");
        assert!(!r.ok());
        let j = r.to_json();
        assert_eq!(j["ok"], false);
        assert_eq!(j["checks"][2]["status"], "fail");
    }
}
