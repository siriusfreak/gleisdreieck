//! `daemon-e2e bench …` — the WP27 benchmark driver (docs/DESIGN-v3-daemon.md §1.4, §12.1 WP27, §12.4: "Ref
//! enforcement and reports WP27"). `scripts/perf-daemon.sh` drives it; every subcommand appends measurements to a
//! results file (TSV: `id \t scale \t value \t unit \t note`) and `report` compares them with the §1.4 budgets.
//!
//! ```text
//! daemon-e2e bench budgets [--markdown]
//! daemon-e2e bench report --scale R100k|R1M|R5M|<targets> [--mode ci|ref] [--strict] [--markdown-out <file>] <results.tsv>…
//! daemon-e2e bench measure --id <metric> --scale <s> --out <results.tsv> [--interval-ms 100] [--ms] [--note <text>]
//!                          [--rss-id <metric>] [--disk <dir> --disk-id <metric>] [--stdout <file>] -- <program> [args…]
//! daemon-e2e bench rss --pid <pid> --seconds <n> --scale <s> --out <results.tsv> [--id rss_steady] [--cpu-id idle_cpu]
//! daemon-e2e bench tax --bazel <bin> --workspace <ws> --output-user-root <dir> --packages <packages.txt>
//!                      --scale <s> --out <results.tsv> [--shard-packages 3000] [--runs 5] [--work <dir>]
//!                      [--lanes main,qob] [--probe <pkg>]
//! daemon-e2e bench rpc --socket <path> --workspace <ws> --ndjson <main.ndjson> --scale <s> --out <results.tsv>
//!                      [--iterations 2000] [--seed 1] [--ready-timeout-s 600] [--load-sync] [--idle-seconds 10]
//! daemon-e2e bench closure --ndjson <main.ndjson> --scope-packages <n> [--skip-packages <n>]   (S-2 closure)
//! ```
//!
//! Measurement methods (WP27 tasks): RSS sampled with `ps` every 100 ms over the whole process tree, peak also from
//! `/usr/bin/time -l` (macOS) / `-v` (Linux); RPC latency histograms (client round trip over the Unix socket, an upper
//! bound of the daemon-side time) with and without a concurrent sync; main-server tax by the R-3 method of
//! `docs/review-v3-scale.md` (one-package query on the main server before and after a full T1 load); disk peak by
//! sampling the directory size. The RPC client speaks the frozen bootstrap framing of §4.1 directly (16-byte header,
//! JSON envelope) and builds every parameter object from the `gd_proto` wire types, so it follows WP20's shapes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use gd_proto::methods::{self, Method};

// ---------------------------------------------------------------------------------------------------------------
// Budgets (§1.4, normative; provisional until U-33)
// ---------------------------------------------------------------------------------------------------------------

/// Acceptance kind (E-17): `Ci` = fake-bazel / generator output, ≤ R100k, asserted at 3×; `Ref` = reference machine,
/// asserted at 1×.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptKind {
    /// Kind CI.
    Ci,
    /// Kind Ref.
    Ref,
}

impl AcceptKind {
    fn as_str(self) -> &'static str {
        match self {
            AcceptKind::Ci => "CI",
            AcceptKind::Ref => "Ref",
        }
    }
}

/// One §1.4 row (or a WP27 §12.3 generator number). All comparisons are "measured ≤ budget".
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    /// Result id.
    pub id: &'static str,
    /// What is measured.
    pub metric: &'static str,
    /// Acceptance kind.
    pub kind: AcceptKind,
    /// Unit of the value.
    pub unit: &'static str,
    /// Budget at ≤ R100k (CI runs; multiplied by 3 in `ci` mode).
    pub r100k: Option<f64>,
    /// Budget at R1M.
    pub r1m: Option<f64>,
    /// Budget at R5M.
    pub r5m: Option<f64>,
    /// Owner of the number (§12.4).
    pub owner: &'static str,
}

#[allow(clippy::too_many_arguments)]
const fn b(
    id: &'static str,
    metric: &'static str,
    kind: AcceptKind,
    unit: &'static str,
    r100k: Option<f64>,
    r1m: Option<f64>,
    r5m: Option<f64>,
    owner: &'static str,
) -> Budget {
    Budget { id, metric, kind, unit, r100k, r1m, r5m, owner }
}

use AcceptKind::{Ci, Ref};

/// Every §1.4 metric (daemon table, then plugin table) plus the generator numbers of §12.3.
pub const BUDGETS: &[Budget] = &[
    b(
        "rss_steady",
        "daemon RSS steady (index open, idle, cache warm)",
        Ref,
        "MiB",
        None,
        Some(256.0),
        Some(768.0),
        "WP21/22",
    ),
    b(
        "rss_peak",
        "daemon RSS peak (full T1 re-index + old generation + one T2 shard)",
        Ref,
        "MiB",
        None,
        Some(512.0),
        Some(1536.0),
        "WP21/23",
    ),
    b("index_disk", "index on disk (T0+T1, no aspect records)", Ref, "MB", None, Some(400.0), Some(2000.0), "WP21"),
    b("disk_peak_t1", "on-disk peak during a full T1 rebuild", Ref, "MB", None, Some(1200.0), Some(6000.0), "WP21"),
    b("index_open", "index open after restart", Ref, "s", None, Some(1.0), Some(3.0), "WP21"),
    b("t0_walk", "T0 walk (packages, BUILD files, load edges)", Ref, "s", None, Some(3.0), Some(15.0), "WP23"),
    b("t1_full_warm_json", "T1 full, Bazel warm, streamed_jsonproto", Ref, "s", None, Some(35.0), Some(175.0), "WP23"),
    b(
        "t1_full_warm_proto",
        "T1 full, Bazel warm, streamed_proto (WP29)",
        Ref,
        "s",
        None,
        Some(18.0),
        Some(90.0),
        "WP29",
    ),
    b(
        "t1_full_cold",
        "T1 full, Bazel cold (first server start excluded)",
        Ref,
        "s",
        None,
        Some(70.0),
        Some(360.0),
        "WP23",
    ),
    b(
        "main_tax",
        "tax on the user's main Bazel server per command after a full T1 (R-3), default lane",
        Ref,
        "ms",
        None,
        Some(50.0),
        Some(50.0),
        "WP23",
    ),
    b("main_tax_qob", "same, with the opt-in query output base `qob`", Ref, "ms", None, Some(50.0), Some(50.0), "WP23"),
    b(
        "t1_incr_build",
        "T1 incremental, one BUILD changed -> IndexChanged (after debounce)",
        Ref,
        "s",
        None,
        Some(1.0),
        Some(2.0),
        "WP23",
    ),
    b("t1_incr_bzl100", "T1 incremental, .bzl loaded by 100 packages", Ref, "s", None, Some(3.0), Some(3.0), "WP23"),
    b(
        "t1_incr_huge",
        "T1 incremental, save of a 100 000-target macro package",
        Ref,
        "s",
        None,
        Some(5.0),
        Some(5.0),
        "WP23",
    ),
    b(
        "t1_incr_huge_overlay",
        "overlay growth per save of the 100 000-target package",
        Ref,
        "MB",
        None,
        Some(2.0),
        Some(2.0),
        "WP21/23",
    ),
    b("search_p50", "target.search, 50 hits, 1-12 byte query mix: p50", Ref, "ms", None, Some(5.0), Some(15.0), "WP21"),
    b(
        "search_p99",
        "target.search, 50 hits, 1-12 byte query mix: p99",
        Ref,
        "ms",
        None,
        Some(10.0),
        Some(30.0),
        "WP21",
    ),
    b(
        "lookup_cached",
        "file.owners / label.resolve / package.lookup, cached block (p99)",
        Ref,
        "ms",
        None,
        Some(1.0),
        Some(1.0),
        "WP21",
    ),
    b(
        "lookup_cold",
        "file.owners / label.resolve / package.lookup, cold (p99)",
        Ref,
        "ms",
        None,
        Some(5.0),
        Some(5.0),
        "WP21",
    ),
    b("complete_tree_p99", "label.complete, tree.children page (p99)", Ref, "ms", None, Some(5.0), Some(5.0), "WP21"),
    b(
        "graph_rdeps1_p99",
        "graph.edges rdeps depth 1, <= 500 rows (p99)",
        Ref,
        "ms",
        None,
        Some(10.0),
        Some(20.0),
        "WP21",
    ),
    b(
        "editor_under_load_p99",
        "editor-class request while a T1 build and a T2 shard run (p99)",
        Ref,
        "ms",
        None,
        Some(3.0),
        Some(5.0),
        "WP22/22b",
    ),
    b(
        "t3_one_file",
        "T3 one file, closure analysed: request -> AnalysisReady",
        Ref,
        "s",
        None,
        Some(1.5),
        Some(1.5),
        "WP24b",
    ),
    b(
        "t2_20k_per_closure_target",
        "T2 20 000-target scope in R1M-realistic, wall time per closure target",
        Ref,
        "ms",
        None,
        Some(3.0),
        None,
        "WP24b",
    ),
    b("t2_20k_peak_rss", "T2 20 000-target scope: daemon peak RSS", Ref, "MiB", None, Some(512.0), None, "WP24b"),
    b("t2_full_r100k", "T2 full-scope sync of R100k (scope = closure)", Ci, "s", Some(60.0), Some(60.0), None, "WP24b"),
    b(
        "t2_full_r100k_peak_rss",
        "T2 full-scope sync of R100k: daemon peak RSS",
        Ci,
        "MiB",
        Some(512.0),
        Some(512.0),
        None,
        "WP24b",
    ),
    b(
        "p0_wait_t1",
        "P0 job waiting behind background work, beyond one T1 shard",
        Ci,
        "ms",
        Some(500.0),
        Some(500.0),
        Some(500.0),
        "WP22b",
    ),
    b(
        "p0_wait_t2",
        "P0 job waiting behind a T2 shard (+ interrupt)",
        Ci,
        "s",
        Some(5.0),
        Some(5.0),
        Some(5.0),
        "WP22b",
    ),
    b("idle_cpu", "idle CPU (no clients, no jobs)", Ref, "%", None, Some(0.1), Some(0.1), "WP22"),
    b(
        "plugin_memory",
        "plugin linear memory, steady, any repository size",
        Ci,
        "MiB",
        Some(64.0),
        Some(64.0),
        Some(64.0),
        "WP25",
    ),
    b("plugin_editor_hit", "editor provider, cache hit (wasm)", Ci, "ms", Some(3.0), Some(3.0), Some(3.0), "WP25"),
    b(
        "plugin_editor_miss_p99",
        "editor provider, cache miss, one RPC (p99)",
        Ci,
        "ms",
        Some(10.0),
        Some(10.0),
        Some(10.0),
        "WP25",
    ),
    b(
        "plugin_rpcs_per_provider",
        "blocking RPCs per editor provider call",
        Ci,
        "count",
        Some(1.0),
        Some(1.0),
        Some(1.0),
        "WP25",
    ),
    b(
        "plugin_ipc_wait",
        "non-command, non-popup plugin call: total IPC wait",
        Ci,
        "ms",
        Some(10.0),
        Some(10.0),
        Some(10.0),
        "WP25",
    ),
    b(
        "plugin_run_anything",
        "Run Anything suggest / run-config completion",
        Ci,
        "ms",
        Some(150.0),
        Some(150.0),
        Some(150.0),
        "WP26",
    ),
    b("plugin_search", "search provider (one RPC)", Ci, "ms", Some(300.0), Some(300.0), Some(300.0), "WP26"),
    b("plugin_export", "execution_configurations export RPC", Ci, "ms", Some(500.0), Some(500.0), Some(500.0), "WP26"),
    b(
        "plugin_user_command",
        "user command (view render/detail, daemon-* commands)",
        Ci,
        "ms",
        Some(1000.0),
        Some(1000.0),
        Some(1000.0),
        "WP25/26",
    ),
    b(
        "plugin_late_results",
        "late editor results while a T2 sync runs on R100k",
        Ci,
        "count",
        Some(0.0),
        Some(0.0),
        Some(0.0),
        "WP25/31",
    ),
    b("ensure_running", "`ensure` against a running daemon", Ci, "ms", Some(300.0), Some(300.0), Some(300.0), "WP22"),
    b("ensure_cold", "cold start to socket ready", Ci, "ms", Some(500.0), Some(500.0), Some(500.0), "WP22"),
    b(
        "gen_seconds",
        "generator wall time (§12.3: <= 60 s for R1M; linear below)",
        Ref,
        "s",
        Some(6.0),
        Some(60.0),
        None,
        "WP27",
    ),
    b(
        "gen_peak_rss",
        "generator peak RSS (§12.3: <= 64 MiB at 5 M)",
        Ref,
        "MiB",
        Some(64.0),
        Some(64.0),
        Some(64.0),
        "WP27",
    ),
];

/// A benchmark scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    /// At most 100 000 targets (CI).
    Small(u64),
    /// R1M.
    R1m,
    /// R5M.
    R5m,
}

impl Scale {
    /// `R100k`, `R1M`, `R5M` or a target count.
    pub fn parse(s: &str) -> Result<Scale, String> {
        let n: u64 = match s.to_ascii_lowercase().as_str() {
            "r100k" => 100_000,
            "r1m" => 1_000_000,
            "r5m" => 5_000_000,
            other => other
                .trim_end_matches('k')
                .parse::<u64>()
                .map_err(|_| format!("bad scale {s:?}"))
                .map(|n| if other.ends_with('k') { n * 1000 } else { n })?,
        };
        Ok(match n {
            0..=100_000 => Scale::Small(n),
            100_001..=1_000_000 => Scale::R1m,
            _ => Scale::R5m,
        })
    }

    fn name(self) -> String {
        match self {
            Scale::Small(100_000) => "R100k".into(),
            Scale::Small(n) => format!("{n} targets"),
            Scale::R1m => "R1M".into(),
            Scale::R5m => "R5M".into(),
        }
    }
}

/// Assertion mode: `ci` = 3× the budget, `ref` = 1×.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 3×.
    Ci,
    /// 1×.
    Ref,
}

impl Budget {
    /// The budget for a scale and mode, `None` when the metric has no number there (or is Ref-only at CI scale).
    pub fn limit(&self, scale: Scale, mode: Mode) -> Option<f64> {
        let base = match scale {
            Scale::Small(n) => {
                if self.id == "gen_seconds" {
                    // Linear in the target count below R1M (§12.3 states R1M only), floored at the R100k value.
                    self.r1m.map(|v| v * n.max(100_000) as f64 / 1_000_000.0)
                } else {
                    self.r100k
                }
            }
            Scale::R1m => self.r1m,
            Scale::R5m => self.r5m,
        }?;
        Some(if mode == Mode::Ci { base * 3.0 } else { base })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------------------------------------------

/// One measurement.
#[derive(Debug, Clone, PartialEq)]
pub struct Measurement {
    /// Metric id (a [`Budget::id`], `<id>:bound` for a lower bound, or any other id for extra numbers).
    pub id: String,
    /// Scale label.
    pub scale: String,
    /// Value in `unit`.
    pub value: f64,
    /// Unit.
    pub unit: String,
    /// Free text.
    pub note: String,
}

impl Measurement {
    /// A measurement.
    pub fn new(id: &str, scale: &str, value: f64, unit: &str, note: &str) -> Self {
        Measurement { id: id.into(), scale: scale.into(), value, unit: unit.into(), note: note.into() }
    }

    fn tsv(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\n'], " ");
        format!("{}\t{}\t{}\t{}\t{}\n", self.id, clean(&self.scale), self.value, self.unit, clean(&self.note))
    }
}

/// Parses a results file (`#` comments and blank lines ignored).
pub fn parse_results(text: &str) -> Result<Vec<Measurement>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        let (Some(id), Some(scale), Some(value)) = (f.first(), f.get(1), f.get(2)) else {
            return Err(format!("line {}: expected id, scale, value", n + 1));
        };
        let value = value.trim().parse::<f64>().map_err(|_| format!("line {}: bad value {value:?}", n + 1))?;
        out.push(Measurement {
            id: id.trim().into(),
            scale: (*scale).into(),
            value,
            unit: f.get(3).copied().unwrap_or("").into(),
            note: f.get(4).copied().unwrap_or("").into(),
        });
    }
    Ok(out)
}

/// Appends measurements to a results file.
pub fn append_results(path: &Path, ms: &[Measurement]) -> Result<(), String> {
    let mut f =
        fs::OpenOptions::new().create(true).append(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    for m in ms {
        println!("bench: {} = {} {} ({})", m.id, m.value, m.unit, m.note);
        f.write_all(m.tsv().as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// Status of one metric in a report.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// Within budget.
    Pass,
    /// Over budget.
    Miss,
    /// Only a lower bound was measured (e.g. Bazel alone) and it is within budget; the full number is pending.
    BoundOk,
    /// Measured, but no budget applies at this scale/mode.
    Info,
    /// Not measured (component missing or not run).
    Pending,
}

impl Status {
    fn as_str(&self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Miss => "MISS",
            Status::BoundOk => "BOUND-OK",
            Status::Info => "INFO",
            Status::Pending => "PENDING",
        }
    }
}

/// One report row.
#[derive(Debug, Clone)]
pub struct Row {
    /// The budget row.
    pub budget: Budget,
    /// Applicable limit.
    pub limit: Option<f64>,
    /// The measurement used.
    pub measured: Option<Measurement>,
    /// Status.
    pub status: Status,
}

/// Compares measurements (later ones win) with the budgets.
pub fn evaluate(results: &[Measurement], scale: Scale, mode: Mode) -> (Vec<Row>, Vec<Measurement>) {
    let mut by_id: BTreeMap<&str, &Measurement> = BTreeMap::new();
    for m in results {
        by_id.insert(m.id.as_str(), m);
    }
    let mut rows = Vec::new();
    let mut used = BTreeSet::new();
    for bud in BUDGETS {
        let limit = bud.limit(scale, mode);
        let bound_id = format!("{}:bound", bud.id);
        let exact = by_id.get(bud.id).copied();
        let bound = by_id.get(bound_id.as_str()).copied();
        if exact.is_some() {
            used.insert(bud.id.to_string());
        }
        if bound.is_some() {
            used.insert(bound_id.clone());
        }
        let (measured, status) = match (exact, bound, limit) {
            (Some(m), _, Some(l)) => (Some(m.clone()), if m.value <= l { Status::Pass } else { Status::Miss }),
            (Some(m), _, None) => (Some(m.clone()), Status::Info),
            (None, Some(m), Some(l)) => (Some(m.clone()), if m.value <= l { Status::BoundOk } else { Status::Miss }),
            (None, Some(m), None) => (Some(m.clone()), Status::Info),
            (None, None, _) => (None, Status::Pending),
        };
        rows.push(Row { budget: *bud, limit, measured, status });
    }
    let extra = by_id.values().filter(|m| !used.contains(&m.id)).map(|m| (*m).clone()).collect();
    (rows, extra)
}

fn fmt_num(v: f64) -> String {
    if v == 0.0 || v.abs() >= 100.0 {
        format!("{v:.0}")
    } else if v.abs() >= 1.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.3}")
    }
}

/// Plain-text table (stdout) and Markdown (report file).
pub fn render(rows: &[Row], extra: &[Measurement], scale: Scale, mode: Mode, markdown: bool) -> String {
    let mut s = String::new();
    let mode_s = if mode == Mode::Ci { "ci (3x budget)" } else { "ref (1x budget)" };
    if markdown {
        let _ = writeln!(s, "| Metric | Kind | Budget ({}) | Measured | Status | Note |", scale.name());
        let _ = writeln!(s, "|---|---|---|---|---|---|");
    } else {
        let _ = writeln!(s, "perf-daemon: scale {}, mode {mode_s}", scale.name());
        let _ = writeln!(s, "{:<26} {:<4} {:>12} {:>12} {:<8} what", "metric", "kind", "budget", "measured", "status");
    }
    for r in rows {
        let unit = r.budget.unit;
        let lim = r.limit.map_or("-".to_string(), |l| format!("{} {unit}", fmt_num(l)));
        let (val, note) = match &r.measured {
            Some(m) => {
                let bound = if m.id.ends_with(":bound") { ">= " } else { "" };
                (format!("{bound}{} {}", fmt_num(m.value), m.unit), m.note.clone())
            }
            None => ("-".to_string(), format!("not measured (owner {})", r.budget.owner)),
        };
        if markdown {
            let _ = writeln!(
                s,
                "| `{}` {} | {} | {lim} | {val} | {} | {} |",
                r.budget.id,
                r.budget.metric,
                r.budget.kind.as_str(),
                r.status.as_str(),
                note.replace('|', "/")
            );
        } else {
            let _ = writeln!(
                s,
                "{:<26} {:<4} {:>12} {:>12} {:<8} {} {}",
                r.budget.id,
                r.budget.kind.as_str(),
                lim,
                val,
                r.status.as_str(),
                r.budget.metric,
                if note.is_empty() { String::new() } else { format!("[{note}]") }
            );
        }
    }
    if !extra.is_empty() {
        if markdown {
            let _ = writeln!(s, "\nOther measurements:\n\n| Id | Value | Note |\n|---|---|---|");
        } else {
            let _ = writeln!(s, "other measurements:");
        }
        for m in extra {
            if markdown {
                let _ = writeln!(s, "| `{}` | {} {} | {} |", m.id, fmt_num(m.value), m.unit, m.note.replace('|', "/"));
            } else {
                let _ = writeln!(s, "  {:<34} {:>14} {:<5} {}", m.id, fmt_num(m.value), m.unit, m.note);
            }
        }
    }
    let count = |st: Status| rows.iter().filter(|r| r.status == st).count();
    let _ = writeln!(
        s,
        "{}summary: {} pass, {} miss, {} bound-ok, {} info, {} pending",
        if markdown { "\n" } else { "" },
        count(Status::Pass),
        count(Status::Miss),
        count(Status::BoundOk),
        count(Status::Info),
        count(Status::Pending)
    );
    s
}

// ---------------------------------------------------------------------------------------------------------------
// Process measurement: wall time, RSS of the process tree, /usr/bin/time peak, disk peak
// ---------------------------------------------------------------------------------------------------------------

/// `pid → (ppid, rss KiB)` of every process (one `ps` call).
fn process_table() -> HashMap<u32, (u32, u64)> {
    let mut m = HashMap::new();
    let Ok(out) = Command::new("ps").args(["-A", "-o", "pid=,ppid=,rss="]).stderr(Stdio::null()).output() else {
        return m;
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut it = line.split_whitespace().map(str::parse::<u64>);
        if let (Some(Ok(pid)), Some(Ok(ppid)), Some(Ok(rss))) = (it.next(), it.next(), it.next()) {
            m.insert(pid as u32, (ppid as u32, rss));
        }
    }
    m
}

/// RSS (KiB) of `root` and all its descendants.
pub fn tree_rss_kib(root: u32) -> u64 {
    let table = process_table();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, (ppid, _)) in &table {
        children.entry(*ppid).or_default().push(*pid);
    }
    let mut total = 0;
    let mut stack = vec![root];
    let mut seen = BTreeSet::new();
    while let Some(p) = stack.pop() {
        if !seen.insert(p) {
            continue;
        }
        total += table.get(&p).map_or(0, |e| e.1);
        stack.extend(children.get(&p).into_iter().flatten().copied());
    }
    total
}

/// Cumulative CPU seconds of one process (`ps -o time=`), if it exists.
pub fn cpu_seconds(pid: u32) -> Option<f64> {
    let out = Command::new("ps").args(["-o", "time=", "-p", &pid.to_string()]).output().ok()?;
    parse_cpu_time(String::from_utf8_lossy(&out.stdout).trim())
}

/// `[[dd-]hh:]mm:ss[.ff]` → seconds.
pub fn parse_cpu_time(s: &str) -> Option<f64> {
    if s.is_empty() {
        return None;
    }
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<f64>().ok()?, r),
        None => (0.0, s),
    };
    let mut secs = 0.0;
    for part in rest.split(':') {
        secs = secs * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(days * 86_400.0 + secs)
}

/// Bytes allocated on disk under `dir` (sum of `st_blocks × 512`).
pub fn disk_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.path().symlink_metadata() else { continue };
            total += md.blocks() * 512;
            if md.is_dir() {
                stack.push(e.path());
            }
        }
    }
    total
}

/// Result of [`run_measured`].
#[derive(Debug, Clone, Default)]
pub struct ProcStats {
    /// Wall time.
    pub wall_s: f64,
    /// Peak RSS of the process tree from `ps` sampling.
    pub peak_rss_kib: u64,
    /// Average sampled RSS.
    pub avg_rss_kib: u64,
    /// Peak from `/usr/bin/time` (`maximum resident set size`), when available.
    pub time_peak_kib: Option<u64>,
    /// Peak disk usage of the watched directory.
    pub disk_peak_bytes: Option<u64>,
    /// Exit code (`-1` = signal).
    pub exit: i32,
    /// Samples taken.
    pub samples: u64,
}

/// Parses `/usr/bin/time -l` (macOS, bytes) or `-v` (GNU, kbytes) output for the peak RSS in KiB.
pub fn parse_time_peak_kib(stderr: &str) -> Option<u64> {
    for line in stderr.lines() {
        let l = line.trim();
        if let Some(v) = l.strip_suffix("maximum resident set size") {
            return v.trim().parse::<u64>().ok().map(|b| b / 1024);
        }
        if let Some(v) = l.strip_prefix("Maximum resident set size (kbytes):") {
            return v.trim().parse::<u64>().ok();
        }
    }
    None
}

fn time_wrapper() -> Option<(&'static str, &'static str)> {
    if !Path::new("/usr/bin/time").exists() {
        return None;
    }
    Some(("/usr/bin/time", if cfg!(target_os = "macos") { "-l" } else { "-v" }))
}

/// Runs a program, sampling the RSS of its process tree every `interval` and the size of `disk` (if given) every
/// 500 ms. The program's stdout goes to `stdout` (or is inherited); its stderr is passed through, minus the
/// `/usr/bin/time` block.
pub fn run_measured(
    program: &[String],
    interval: Duration,
    disk: Option<&Path>,
    stdout: Option<&Path>,
) -> Result<ProcStats, String> {
    let (first, rest) = program.split_first().ok_or("measure: no program given")?;
    let wrapper = time_wrapper();
    let mut cmd = match wrapper {
        Some((time, flag)) => {
            let mut c = Command::new(time);
            c.arg(flag).arg(first).args(rest);
            c
        }
        None => {
            let mut c = Command::new(first);
            c.args(rest);
            c
        }
    };
    if let Some(p) = stdout {
        cmd.stdout(fs::File::create(p).map_err(|e| format!("{}: {e}", p.display()))?);
    }
    cmd.stderr(Stdio::piped());
    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|e| format!("{first}: {e}"))?;
    let pid = child.id();
    let mut err_pipe = child.stderr.take().ok_or("no stderr pipe")?;
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err_pipe.read_to_string(&mut s);
        s
    });
    let mut st = ProcStats::default();
    let mut sum = 0u64;
    let mut last_disk = Instant::now() - Duration::from_secs(1);
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        let rss = tree_rss_kib(pid);
        st.peak_rss_kib = st.peak_rss_kib.max(rss);
        sum += rss;
        st.samples += 1;
        if let Some(d) = disk
            && last_disk.elapsed() >= Duration::from_millis(500)
        {
            last_disk = Instant::now();
            let bytes = disk_bytes(d);
            st.disk_peak_bytes = Some(st.disk_peak_bytes.unwrap_or(0).max(bytes));
        }
        std::thread::sleep(interval);
    };
    st.wall_s = started.elapsed().as_secs_f64();
    st.avg_rss_kib = sum.checked_div(st.samples).unwrap_or(0);
    st.exit = status.code().unwrap_or(-1);
    if let Some(d) = disk {
        let bytes = disk_bytes(d);
        st.disk_peak_bytes = Some(st.disk_peak_bytes.unwrap_or(0).max(bytes));
    }
    let stderr = err_reader.join().unwrap_or_default();
    st.time_peak_kib = parse_time_peak_kib(&stderr);
    // Pass the program's own stderr through (the time block starts with the wall-time line; it is the last ` real `
    // in the output, the program may print the word itself).
    let own = match stderr.rfind(" real ") {
        Some(i) if wrapper.is_some() => {
            stderr.get(..stderr.get(..i).and_then(|h| h.rfind('\n')).map_or(0, |n| n + 1)).unwrap_or("")
        }
        _ => stderr.as_str(),
    };
    let own = if wrapper.is_some() && !cfg!(target_os = "macos") {
        own.split("\tCommand being timed:").next().unwrap_or(own)
    } else {
        own
    };
    eprint!("{own}");
    Ok(st)
}

// ---------------------------------------------------------------------------------------------------------------
// Main-server tax (R-3 method) and the Bazel-side T1 bounds
// ---------------------------------------------------------------------------------------------------------------

/// `INDEX_ATTRS` (§5.4.2).
pub const INDEX_ATTRS: &str = "name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,\
importpath,embed,generator_name,generator_function,data,outs,out";

/// Flags that only the query output base may get (D26; never sent to the main output base).
pub const QOB_ONLY_FLAGS: &[&str] = &["--notrack_incremental_state", "--nokeep_state_after_build"];

/// Query lanes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// The user's output base.
    Main,
    /// The daemon's separate query output base (§5.3.6).
    Qob,
}

/// Bazel invocation settings of the tax benchmark.
#[derive(Debug, Clone)]
pub struct BazelSetup {
    /// `bazel` / `bazelisk`.
    pub bazel: PathBuf,
    /// The workspace.
    pub workspace: PathBuf,
    /// `--output_user_root` (keeps benchmark servers apart from the user's).
    pub output_user_root: PathBuf,
    /// Output base of the `qob` lane.
    pub qob_output_base: PathBuf,
}

impl BazelSetup {
    /// Startup options for a lane.
    pub fn startup(&self, lane: Lane) -> Vec<String> {
        let mut v = vec![
            format!("--output_user_root={}", self.output_user_root.display()),
            "--nohome_rc".into(),
            "--nosystem_rc".into(),
        ];
        if lane == Lane::Qob {
            v.push(format!("--output_base={}", self.qob_output_base.display()));
            v.push("--host_jvm_args=-Xmx8g".into());
            v.push("--max_idle_secs=600".into());
        }
        v
    }

    /// The T1 shard query argv (after the startup options) for a lane.
    pub fn t1_args(&self, lane: Lane, query_file: &Path) -> Vec<String> {
        let mut v = vec![
            "query".to_string(),
            format!("--query_file={}", query_file.display()),
            "--keep_going".into(),
            "--order_output=no".into(),
            "--consistent_labels".into(),
            "--relative_locations".into(),
            "--output=streamed_jsonproto".into(),
            format!("--proto:output_rule_attrs={INDEX_ATTRS}"),
            "--proto:default_values=false".into(),
            "--noproto:rule_inputs_and_outputs".into(),
        ];
        if lane == Lane::Qob {
            v.extend(QOB_ONLY_FLAGS.iter().map(|s| (*s).to_string()));
        }
        v
    }

    fn command(&self, lane: Lane, args: &[String]) -> Command {
        let mut c = Command::new(&self.bazel);
        c.args(self.startup(lane)).args(args).current_dir(&self.workspace).stdin(Stdio::null());
        c
    }

    /// Runs one command, discarding stdout but counting its bytes: `(seconds, exit, stdout bytes)`.
    pub fn run(&self, lane: Lane, args: &[String]) -> Result<(f64, i32, u64), String> {
        let t = Instant::now();
        let mut child = self
            .command(lane, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{}: {e}", self.bazel.display()))?;
        let mut bytes = 0u64;
        if let Some(mut out) = child.stdout.take() {
            let mut buf = vec![0u8; 1 << 16];
            loop {
                match out.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => bytes += n as u64,
                }
            }
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        Ok((t.elapsed().as_secs_f64(), status.code().unwrap_or(-1), bytes))
    }

    /// `bazel info used-heap-size-after-gc` in MB.
    pub fn heap_mb(&self, lane: Lane) -> Option<f64> {
        let out = self
            .command(lane, &["info".into(), "used-heap-size-after-gc".into()])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let s = String::from_utf8_lossy(&out.stdout);
        s.trim().trim_end_matches("MB").trim().parse().ok()
    }
}

/// Writes the T1 shard query files (`kind(rule, set(//a:all //b:all …))`, ≤ `per_shard` packages each).
pub fn write_shards(packages: &[String], per_shard: usize, dir: &Path) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut files = Vec::new();
    for (n, chunk) in packages.chunks(per_shard.max(1)).enumerate() {
        let set: Vec<String> = chunk.iter().map(|p| format!("//{p}:all")).collect();
        let p = dir.join(format!("q-{n}.txt"));
        fs::write(&p, format!("kind(rule, set({}))\n", set.join(" "))).map_err(|e| format!("{}: {e}", p.display()))?;
        files.push(p);
    }
    Ok(files)
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    match v.len() {
        0 => f64::NAN,
        n if n % 2 == 1 => v[n / 2],
        n => (v[n / 2 - 1] + v[n / 2]) / 2.0,
    }
}

/// Warm-up runs before a probe is timed: a freshly started server is still JIT-compiling, and one warm-up left the
/// idle baseline several hundred ms too high at R1M (a negative `qob` tax and an underestimated `main` tax).
const PROBE_WARMUP: usize = 3;

/// Median seconds of `runs` one-package probe queries on the main server (after [`PROBE_WARMUP`] warm-up runs).
fn probe(setup: &BazelSetup, pkg: &str, runs: usize) -> Result<f64, String> {
    let args = vec!["query".to_string(), format!("//{pkg}:all"), "--output=label".into()];
    for _ in 0..PROBE_WARMUP {
        setup.run(Lane::Main, &args)?;
    }
    let mut v = Vec::new();
    for _ in 0..runs.max(1) {
        v.push(setup.run(Lane::Main, &args)?.0);
    }
    Ok(median(&mut v))
}

/// Runs every shard on a lane: `(seconds, stdout bytes, worst exit)`.
fn run_shards(setup: &BazelSetup, lane: Lane, shards: &[PathBuf]) -> Result<(f64, u64, i32), String> {
    let (mut secs, mut bytes, mut worst) = (0.0, 0u64, 0);
    for q in shards {
        let (s, exit, b) = setup.run(lane, &setup.t1_args(lane, q))?;
        if exit != 0 && exit != 3 {
            return Err(format!("{}: bazel query exited {exit}", q.display()));
        }
        secs += s;
        bytes += b;
        worst = worst.max(exit);
    }
    Ok((secs, bytes, worst))
}

/// The R-3 method plus the Bazel-side T1 numbers, for the requested lanes.
#[allow(clippy::too_many_arguments)]
pub fn tax(
    setup: &BazelSetup,
    packages: &[String],
    per_shard: usize,
    runs: usize,
    probe_pkg: &str,
    lanes: &[Lane],
    work: &Path,
    scale: &str,
) -> Result<Vec<Measurement>, String> {
    let shards = write_shards(packages, per_shard, &work.join("shards"))?;
    let shutdown = |lane| setup.run(lane, &["shutdown".to_string()]);
    let _ = shutdown(Lane::Main);
    let _ = shutdown(Lane::Qob);
    let mut out = Vec::new();
    let note = format!("{} shards of <= {per_shard} packages", shards.len());
    let before = probe(setup, probe_pkg, runs)?;
    // Idle-graph baseline of the main server: the probe before any T1 and, when `qob` ran first, the probe after it
    // (the `qob` lane never loads the main graph, so that probe is still an idle-graph probe on a warmer server).
    let mut idle = before;
    out.push(Measurement::new(
        "bazel_probe_before_ms",
        scale,
        before * 1000.0,
        "ms",
        "one-package query, main, idle graph",
    ));
    let mut done_qob = false;
    // qob first: its "after" probe must see a main server whose graph the benchmark has not loaded yet.
    let mut order = lanes.to_vec();
    order.sort_by_key(|l| *l != Lane::Qob);
    order.dedup();
    for lane in &order {
        let lane_name = if *lane == Lane::Main { "main" } else { "qob" };
        if *lane == Lane::Qob {
            // "first qob start excluded" (U-41): start the server before timing.
            setup.run(Lane::Qob, &["info".into(), "release".into()])?;
        }
        let (cold, bytes, exit) = run_shards(setup, *lane, &shards)?;
        let (warm, _, _) = run_shards(setup, *lane, &shards)?;
        let heap = setup.heap_mb(*lane).unwrap_or(f64::NAN);
        let after = probe(setup, probe_pkg, runs)?;
        let tax_ms = (after - idle) * 1000.0;
        if *lane == Lane::Qob {
            idle = idle.min(after);
        }
        let lane_note = format!("lane={lane_name}; Bazel only (daemon parsing/indexing excluded); {note}; exit {exit}");
        if *lane == Lane::Qob {
            done_qob = true;
            out.push(Measurement::new("t1_full_cold:bound", scale, cold, "s", &lane_note));
            out.push(Measurement::new("t1_full_warm_json:bound", scale, warm, "s", &lane_note));
            out.push(Measurement::new("main_tax_qob", scale, tax_ms, "ms", "R-3: main probe after a full T1 in qob"));
        } else {
            out.push(Measurement::new(
                "main_tax",
                scale,
                tax_ms,
                "ms",
                &format!(
                    "R-3: main probe after a full T1 on main minus the idle baseline {:.0} ms (default lane, PO \
decision 16.6-4)",
                    idle * 1000.0
                ),
            ));
        }
        out.push(Measurement::new(&format!("t1_bazel_{lane_name}_cold"), scale, cold, "s", &lane_note));
        out.push(Measurement::new(&format!("t1_bazel_{lane_name}_warm"), scale, warm, "s", &lane_note));
        out.push(Measurement::new(
            &format!("bazel_heap_{lane_name}_mb"),
            scale,
            heap,
            "MB",
            "used-heap-size-after-gc after T1",
        ));
        out.push(Measurement::new(
            "t1_query_bytes",
            scale,
            bytes as f64 / 1e6,
            "MB",
            "streamed_jsonproto output of a full T1",
        ));
        out.push(Measurement::new(
            &format!("bazel_probe_after_{lane_name}_ms"),
            scale,
            after * 1000.0,
            "ms",
            "one-package query on main",
        ));
    }
    if !done_qob {
        // Without a qob run the main-lane query times are the only Bazel-side bounds.
        if let Some(m) = out.iter().find(|m| m.id == "t1_bazel_main_cold").cloned() {
            out.push(Measurement { id: "t1_full_cold:bound".into(), ..m });
        }
        if let Some(m) = out.iter().find(|m| m.id == "t1_bazel_main_warm").cloned() {
            out.push(Measurement { id: "t1_full_warm_json:bound".into(), ..m });
        }
    }
    let _ = shutdown(Lane::Qob);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------------------
// RPC client (frozen bootstrap framing, §4.1) and latency suite
// ---------------------------------------------------------------------------------------------------------------

/// One reply.
#[derive(Debug, Clone)]
pub struct Reply {
    /// Payload bytes of the response frame.
    pub bytes: usize,
    /// `r`.
    pub result: Option<serde_json::Value>,
    /// `err.code` / `err.msg`.
    pub error: Option<(String, String)>,
}

/// The seam between the latency suite and a daemon connection (a [`FrameClient`] or a test double).
pub trait RpcClient {
    /// Sends one request and waits for its response.
    fn call(&mut self, method: &str, params: &serde_json::Value, deadline_ms: u32) -> Result<Reply, String>;
}

/// Encodes one frame (§4.1: `b"GD"`, kind, flags, `u32` LE length, `u64` LE id, payload).
pub fn encode_frame(kind: u8, id: u64, payload: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
    if payload.len() > gd_proto::MAX_FRAME - gd_proto::HEADER_LEN {
        return Err(format!("frame payload of {} bytes is too large", payload.len()));
    }
    out.extend_from_slice(&gd_proto::MAGIC);
    out.push(kind);
    out.push(0);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

/// Reads one frame: `(kind, flags, id, payload)`.
pub fn read_frame(r: &mut impl Read) -> Result<(u8, u8, u64, Vec<u8>), String> {
    let mut h = [0u8; gd_proto::HEADER_LEN];
    r.read_exact(&mut h).map_err(|e| format!("read header: {e}"))?;
    if h[..2] != gd_proto::MAGIC {
        return Err("bad frame magic".into());
    }
    let len = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
    if len > gd_proto::MAX_FRAME - gd_proto::HEADER_LEN {
        return Err(format!("frame too large: {len}"));
    }
    let id = u64::from_le_bytes([h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]);
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).map_err(|e| format!("read payload: {e}"))?;
    Ok((h[2], h[3], id, payload))
}

/// A blocking client on one connection (CLI-style: it writes freely and skips `Ack`/`Event` frames).
pub struct FrameClient {
    stream: UnixStream,
    next_id: u64,
}

impl FrameClient {
    /// Connects and performs the `hello` handshake; returns the client and the `HelloReply` JSON.
    pub fn connect(socket: &Path) -> Result<(FrameClient, serde_json::Value), String> {
        let stream = UnixStream::connect(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
        stream.set_read_timeout(Some(Duration::from_secs(120))).map_err(|e| e.to_string())?;
        let mut c = FrameClient { stream, next_id: 1 };
        let hello = gd_proto::Hello {
            proto: gd_proto::PROTO,
            client: gd_proto::ClientInfo {
                kind: gd_proto::ClientKind::Test,
                version: env!("CARGO_PKG_VERSION").into(),
                build_id: String::new(),
                api: String::new(),
                instance: format!("bench-{}", std::process::id()),
            },
            resume: None,
            idle_exit_min: 0,
            push: false,
        };
        let params = serde_json::to_value(&hello).map_err(|e| e.to_string())?;
        let r = c.call(methods::HelloM::NAME, &params, 0)?;
        if let Some((code, msg)) = r.error {
            return Err(format!("hello: {code}: {msg}"));
        }
        Ok((c, r.result.unwrap_or(serde_json::Value::Null)))
    }
}

impl RpcClient for FrameClient {
    fn call(&mut self, method: &str, params: &serde_json::Value, deadline_ms: u32) -> Result<Reply, String> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = serde_json::json!({"m": method, "d": deadline_ms, "x": 0, "p": params}).to_string();
        let mut buf = Vec::with_capacity(payload.len() + gd_proto::HEADER_LEN);
        encode_frame(gd_proto::FrameKind::Request as u8, id, payload.as_bytes(), &mut buf)?;
        self.stream.write_all(&buf).map_err(|e| format!("write: {e}"))?;
        loop {
            let (kind, _, rid, body) = read_frame(&mut self.stream)?;
            if kind != gd_proto::FrameKind::Response as u8 || rid != id {
                continue; // Ack credit, pushed events, or a late reply to an earlier id.
            }
            let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| format!("{method}: reply: {e}"))?;
            let error = v.get("err").filter(|e| !e.is_null()).map(|e| {
                let s = |k: &str| e.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
                (s("code"), s("msg"))
            });
            return Ok(Reply { bytes: body.len(), result: v.get("r").cloned(), error });
        }
    }
}

/// Latency samples in microseconds.
#[derive(Debug, Clone, Default)]
pub struct Histogram {
    samples: Vec<f64>,
    /// Error replies.
    pub errors: u64,
    /// Reply payload bytes.
    pub bytes: u64,
}

impl Histogram {
    /// Adds a sample (µs).
    pub fn add(&mut self, us: f64) {
        self.samples.push(us);
    }

    /// Number of samples.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// `true` without samples.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Percentile `p` (0–100) in milliseconds (nearest rank).
    pub fn pct_ms(&self, p: f64) -> f64 {
        if self.samples.is_empty() {
            return f64::NAN;
        }
        let mut v = self.samples.clone();
        v.sort_by(|a, b| a.total_cmp(b));
        let rank = ((p / 100.0) * v.len() as f64).ceil().max(1.0) as usize;
        v[rank.min(v.len()) - 1] / 1000.0
    }
}

/// Times one call into `h`.
pub fn timed(
    c: &mut dyn RpcClient,
    h: &mut Histogram,
    method: &str,
    params: &serde_json::Value,
    d: u32,
) -> Option<Reply> {
    let t = Instant::now();
    let r = c.call(method, params, d);
    h.add(t.elapsed().as_secs_f64() * 1e6);
    match r {
        Ok(r) => {
            h.bytes += r.bytes as u64;
            if r.error.is_some() {
                h.errors += 1;
            }
            Some(r)
        }
        Err(_) => {
            h.errors += 1;
            None
        }
    }
}

/// Inputs of the latency suite, sampled from the generator's NDJSON.
#[derive(Debug, Clone, Default)]
pub struct Corpus {
    /// `//pkg:name` labels.
    pub labels: Vec<String>,
    /// Packages.
    pub packages: Vec<String>,
    /// Workspace-relative source files.
    pub files: Vec<String>,
    /// `(package, deps written there)` for `label.resolve`.
    pub resolve: Vec<(String, Vec<String>)>,
}

fn lcg(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    *state >> 33
}

/// Reservoir-samples up to `max` records of a `query-ndjson` file.
pub fn load_corpus(ndjson: &Path, max: usize, seed: u64) -> Result<Corpus, String> {
    let f = fs::File::open(ndjson).map_err(|e| format!("{}: {e}", ndjson.display()))?;
    let mut rng = seed ^ 0x9e37_79b9_7f4a_7c15;
    let mut picked: Vec<serde_json::Value> = Vec::new();
    for (n, line) in BufReader::with_capacity(1 << 20, f).lines().enumerate() {
        let line = line.map_err(|e| e.to_string())?;
        let slot =
            if picked.len() < max { Some(picked.len()) } else { Some((lcg(&mut rng) % (n as u64 + 1)) as usize) };
        if let Some(i) = slot.filter(|i| *i < max) {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
            if i == picked.len() {
                picked.push(v);
            } else {
                picked[i] = v;
            }
        }
    }
    let mut c = Corpus::default();
    let mut pkgs = BTreeSet::new();
    for v in &picked {
        let Some(name) = v.pointer("/rule/name").and_then(|n| n.as_str()) else { continue };
        let label = name.trim_start_matches("@@");
        let Some((pkg, _)) = label.trim_start_matches("//").split_once(':') else { continue };
        c.labels.push(label.to_string());
        pkgs.insert(pkg.to_string());
        let attrs = v.pointer("/rule/attribute").and_then(|a| a.as_array()).cloned().unwrap_or_default();
        let list = |n: &str| -> Vec<String> {
            attrs
                .iter()
                .find(|a| a.get("name").and_then(|x| x.as_str()) == Some(n))
                .and_then(|a| a.get("stringListValue"))
                .and_then(|l| l.as_array())
                .map(|l| l.iter().filter_map(|s| s.as_str()).map(|s| s.trim_start_matches("@@").to_string()).collect())
                .unwrap_or_default()
        };
        for s in list("srcs") {
            if let Some((p, f)) = s.trim_start_matches("//").split_once(':') {
                c.files.push(format!("{p}/{f}"));
            }
        }
        let deps: Vec<String> = list("deps").into_iter().filter(|d| d.starts_with("//")).collect();
        if !deps.is_empty() {
            c.resolve.push((pkg.to_string(), deps));
        }
    }
    c.packages = pkgs.into_iter().collect();
    Ok(c)
}

/// Search queries of 1–12 bytes cut from target names (S-19 query mix).
pub fn search_mix(labels: &[String], n: usize, seed: u64) -> Vec<String> {
    let mut rng = seed ^ 0x5151;
    let mut out = Vec::with_capacity(n);
    if labels.is_empty() {
        return out;
    }
    while out.len() < n {
        let l = &labels[(lcg(&mut rng) % labels.len() as u64) as usize];
        let name = l.rsplit(':').next().unwrap_or(l).as_bytes();
        let want = 1 + (lcg(&mut rng) % 12) as usize;
        let len = want.min(name.len());
        let start = (lcg(&mut rng) % (name.len() - len + 1) as u64) as usize;
        if let Ok(q) = std::str::from_utf8(&name[start..start + len]) {
            out.push(q.to_string());
        }
    }
    out
}

fn to_json<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

/// Opens the root and waits (polling `index.stats`) until a full T1 is complete.
pub fn wait_ready(c: &mut dyn RpcClient, root: &str, timeout: Duration) -> Result<serde_json::Value, String> {
    let open = gd_proto::RootOpen {
        root: root.into(),
        trusted: true,
        grants: gd_proto::Grants { bazel: true, bazelisk: true, project_write: false, run_output: true },
        ..Default::default()
    };
    let r = c.call(methods::RootOpenM::NAME, &to_json(&open), 0)?;
    if let Some((code, msg)) = r.error {
        return Err(format!("root.open: {code}: {msg}"));
    }
    let t = Instant::now();
    loop {
        let r = c.call(methods::IndexStatsM::NAME, &serde_json::json!({}), 0)?;
        if let Some(stats) = r.result.filter(|s| s.get("t1_complete").and_then(|v| v.as_bool()) == Some(true)) {
            return Ok(stats);
        }
        if t.elapsed() > timeout {
            return Err(format!("index not complete after {} s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Latency histograms of the §1.4 query metrics.
#[derive(Debug, Default)]
pub struct Suite {
    /// `target.search`.
    pub search: Histogram,
    /// First lookups (cold blocks).
    pub lookup_cold: Histogram,
    /// Repeated lookups (cached blocks).
    pub lookup_cached: Histogram,
    /// `label.complete` + `tree.children`.
    pub complete_tree: Histogram,
    /// `graph.edges` rdeps depth 1.
    pub rdeps: Histogram,
}

/// Runs the query suite once over the corpus.
pub fn run_suite(c: &mut dyn RpcClient, corpus: &Corpus, root: &str, iterations: usize, seed: u64) -> Suite {
    let mut s = Suite::default();
    let search_d = gd_proto::CallClass::Search.budget().server_deadline_ms;
    for q in search_mix(&corpus.labels, iterations, seed) {
        let p = methods::SearchParams {
            query: q,
            page: gd_proto::PageReq { cursor: None, limit: 50 },
            ..Default::default()
        };
        timed(c, &mut s.search, methods::TargetSearch::NAME, &to_json(&p), search_d);
    }
    let editor_d = gd_proto::CallClass::Editor.budget().server_deadline_ms;
    let n = iterations.min(corpus.files.len().max(corpus.packages.len()).max(1));
    for pass in 0..2 {
        let h = if pass == 0 { &mut s.lookup_cold } else { &mut s.lookup_cached };
        for i in 0..n {
            if let Some(f) = corpus.files.get(i % corpus.files.len().max(1)) {
                let p = methods::OwnersParams { paths: vec![f.clone()], executables: false };
                timed(c, h, methods::FileOwners::NAME, &to_json(&p), editor_d);
            }
            if let Some(pkg) = corpus.packages.get(i % corpus.packages.len().max(1)) {
                let p = methods::DirsParams { dirs: vec![pkg.clone()] };
                timed(c, h, methods::PackageLookup::NAME, &to_json(&p), editor_d);
            }
            if let Some((pkg, labels)) = corpus.resolve.get(i % corpus.resolve.len().max(1)) {
                let p = methods::ResolveParams { from_pkg: pkg.clone(), labels: labels.clone() };
                timed(c, h, methods::LabelResolve::NAME, &to_json(&p), editor_d);
            }
        }
    }
    let cmd_d = gd_proto::CallClass::Command.budget().server_deadline_ms;
    for (i, pkg) in corpus.packages.iter().cycle().take(iterations.min(corpus.packages.len() * 4)).enumerate() {
        let cut = pkg.len() * (1 + i % 3) / 4;
        let prefix = format!("//{}", pkg.get(..cut).unwrap_or(pkg));
        let p = methods::CompleteParams { prefix, from_pkg: pkg.clone(), limit: 50, ..Default::default() };
        timed(c, &mut s.complete_tree, methods::LabelComplete::NAME, &to_json(&p), editor_d);
        let dir = pkg.rsplit_once('/').map_or(pkg.as_str(), |(d, _)| d);
        let p = methods::TreeChildrenParams {
            root: root.into(),
            node: format!("d:{dir}"),
            page: gd_proto::PageReq { cursor: None, limit: 500 },
            ..Default::default()
        };
        timed(c, &mut s.complete_tree, methods::TreeChildren::NAME, &to_json(&p), cmd_d);
    }
    for l in corpus.labels.iter().take(iterations) {
        let p = methods::GraphEdgesParams {
            label: l.clone(),
            dir: gd_proto::GraphDir::Rdeps,
            kinds: 0,
            depth: 1,
            page: gd_proto::PageReq { cursor: None, limit: 500 },
        };
        timed(c, &mut s.rdeps, methods::GraphEdges::NAME, &to_json(&p), cmd_d);
    }
    s
}

/// Suite results as measurements (`p50`/`p99` in ms).
pub fn suite_measurements(s: &Suite, scale: &str) -> Vec<Measurement> {
    let note =
        |h: &Histogram| format!("{} calls, {} errors, {} reply bytes, client round trip", h.len(), h.errors, h.bytes);
    let mut v = Vec::new();
    if !s.search.is_empty() {
        v.push(Measurement::new("search_p50", scale, s.search.pct_ms(50.0), "ms", &note(&s.search)));
        v.push(Measurement::new("search_p99", scale, s.search.pct_ms(99.0), "ms", &note(&s.search)));
    }
    for (id, h) in [
        ("lookup_cold", &s.lookup_cold),
        ("lookup_cached", &s.lookup_cached),
        ("complete_tree_p99", &s.complete_tree),
        ("graph_rdeps1_p99", &s.rdeps),
    ] {
        if !h.is_empty() {
            v.push(Measurement::new(id, scale, h.pct_ms(99.0), "ms", &note(h)));
        }
    }
    v
}

/// Editor-class latency while a sync job runs (`sync.start` + editor calls until `job.list` is empty or `limit`).
pub fn under_load(c: &mut dyn RpcClient, corpus: &Corpus, root: &str, limit: Duration) -> Result<Histogram, String> {
    let p = methods::SyncStartParams {
        root: root.into(),
        mode: gd_proto::SyncMode::Full { build: false },
        interactive: false,
    };
    let r = c.call(methods::SyncStart::NAME, &to_json(&p), 0)?;
    if let Some((code, msg)) = r.error {
        return Err(format!("sync.start: {code}: {msg}"));
    }
    let editor_d = gd_proto::CallClass::Editor.budget().server_deadline_ms;
    let mut h = Histogram::default();
    let t = Instant::now();
    let mut i = 0usize;
    while t.elapsed() < limit {
        for _ in 0..50 {
            if let Some(f) = corpus.files.get(i % corpus.files.len().max(1)) {
                let p = methods::OwnersParams { paths: vec![f.clone()], executables: false };
                timed(c, &mut h, methods::FileOwners::NAME, &to_json(&p), editor_d);
            }
            if let Some((pkg, labels)) = corpus.resolve.get(i % corpus.resolve.len().max(1)) {
                let p = methods::ResolveParams { from_pkg: pkg.clone(), labels: labels.clone() };
                timed(c, &mut h, methods::LabelResolve::NAME, &to_json(&p), editor_d);
            }
            i += 1;
        }
        let jobs = c.call(methods::JobList::NAME, &to_json(&methods::JobListParams { root: Some(root.into()) }), 0)?;
        if jobs.result.as_ref().and_then(|j| j.as_array()).is_some_and(|a| a.is_empty()) {
            break;
        }
    }
    Ok(h)
}

/// Samples RSS and CPU of a process for `secs`: `(avg RSS KiB, peak RSS KiB, CPU %)`.
pub fn sample_idle(pid: u32, secs: f64, interval: Duration) -> (u64, u64, Option<f64>) {
    let cpu0 = cpu_seconds(pid);
    let t = Instant::now();
    let (mut sum, mut n, mut peak) = (0u64, 0u64, 0u64);
    while t.elapsed().as_secs_f64() < secs {
        let r = tree_rss_kib(pid);
        sum += r;
        n += 1;
        peak = peak.max(r);
        std::thread::sleep(interval);
    }
    let wall = t.elapsed().as_secs_f64();
    let cpu = match (cpu0, cpu_seconds(pid)) {
        (Some(a), Some(b)) if wall > 0.0 => Some((b - a) / wall * 100.0),
        _ => None,
    };
    (sum.checked_div(n).unwrap_or(0), peak, cpu)
}

/// Background sampler of a process tree's RSS and a directory's size (peaks).
pub struct Sampler {
    stop: std::sync::mpsc::Sender<()>,
    handle: std::thread::JoinHandle<(u64, u64)>,
}

impl Sampler {
    /// Samples `pid` (0 = none) every 100 ms and `dir` every second until [`Sampler::stop`].
    pub fn start(pid: u32, dir: Option<PathBuf>) -> Sampler {
        let (stop, rx) = std::sync::mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            let (mut rss, mut disk) = (0u64, 0u64);
            let mut n = 0u64;
            loop {
                if pid != 0 {
                    rss = rss.max(tree_rss_kib(pid));
                }
                if let Some(d) = dir.as_deref().filter(|_| n.is_multiple_of(10)) {
                    disk = disk.max(disk_bytes(d));
                }
                n += 1;
                if rx.recv_timeout(Duration::from_millis(100)).is_ok() {
                    return (rss, disk);
                }
            }
        });
        Sampler { stop, handle }
    }

    /// Stops sampling: `(peak RSS KiB, peak directory bytes)`.
    pub fn stop(self) -> (u64, u64) {
        let _ = self.stop.send(());
        self.handle.join().unwrap_or((0, 0))
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Closure of a scope (S-2), from the NDJSON
// ---------------------------------------------------------------------------------------------------------------

/// `(scope targets, closure targets)` of `scope_packages` packages (in file order, after skipping `skip` packages)
/// along `deps`/`runtime_deps`.
pub fn closure(ndjson: &Path, skip: usize, scope_packages: usize) -> Result<(usize, usize), String> {
    let f = fs::File::open(ndjson).map_err(|e| format!("{}: {e}", ndjson.display()))?;
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut edges: Vec<Vec<u32>> = Vec::new();
    let mut pkg_of: Vec<u32> = Vec::new();
    let mut pkg_ids: HashMap<String, u32> = HashMap::new();
    let intern = |s: &str, ids: &mut HashMap<String, u32>, edges: &mut Vec<Vec<u32>>| -> u32 {
        if let Some(i) = ids.get(s) {
            return *i;
        }
        let i = edges.len() as u32;
        ids.insert(s.to_string(), i);
        edges.push(Vec::new());
        i
    };
    for line in BufReader::with_capacity(1 << 20, f).lines() {
        let line = line.map_err(|e| e.to_string())?;
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
        let Some(name) = v.pointer("/rule/name").and_then(|n| n.as_str()) else { continue };
        let me = intern(name, &mut ids, &mut edges);
        let pkg = name.split(':').next().unwrap_or("").to_string();
        let next = pkg_ids.len() as u32;
        let p = *pkg_ids.entry(pkg).or_insert(next);
        if pkg_of.len() <= me as usize {
            pkg_of.resize(me as usize + 1, u32::MAX);
        }
        pkg_of[me as usize] = p;
        for a in v.pointer("/rule/attribute").and_then(|a| a.as_array()).into_iter().flatten() {
            let n = a.get("name").and_then(|x| x.as_str()).unwrap_or("");
            if n != "deps" && n != "runtime_deps" {
                continue;
            }
            for d in a.get("stringListValue").and_then(|l| l.as_array()).into_iter().flatten() {
                if let Some(d) = d.as_str() {
                    let j = intern(d, &mut ids, &mut edges);
                    edges[me as usize].push(j);
                }
            }
        }
    }
    let mut seen = vec![false; edges.len()];
    let mut stack: Vec<u32> = (0..pkg_of.len() as u32)
        .filter(|i| (skip..skip + scope_packages).contains(&(pkg_of[*i as usize] as usize)))
        .collect();
    let scope = stack.len();
    let mut n = 0;
    while let Some(i) = stack.pop() {
        if std::mem::replace(&mut seen[i as usize], true) {
            continue;
        }
        n += 1;
        stack.extend(edges[i as usize].iter().copied().filter(|j| !seen[*j as usize]));
    }
    Ok((scope, n))
}

// ---------------------------------------------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------------------------------------------

struct Args {
    flags: BTreeMap<String, String>,
    switches: BTreeSet<String>,
    positional: Vec<String>,
    rest: Vec<String>,
}

const SWITCHES: &[&str] = &["--strict", "--load-sync", "--markdown", "--ms"];

fn parse_args(args: &[String]) -> Args {
    let mut a = Args { flags: BTreeMap::new(), switches: BTreeSet::new(), positional: Vec::new(), rest: Vec::new() };
    let mut i = 0;
    while i < args.len() {
        let s = &args[i];
        if s == "--" {
            a.rest = args[i + 1..].to_vec();
            break;
        }
        if SWITCHES.contains(&s.as_str()) {
            a.switches.insert(s.clone());
        } else if let Some((k, v)) = s.split_once('=').filter(|(k, _)| k.starts_with("--")) {
            a.flags.insert(k.into(), v.into());
        } else if s.starts_with("--") && i + 1 < args.len() {
            a.flags.insert(s.clone(), args[i + 1].clone());
            i += 1;
        } else {
            a.positional.push(s.clone());
        }
        i += 1;
    }
    a
}

impl Args {
    fn req(&self, k: &str) -> Result<&str, String> {
        self.flags.get(k).map(String::as_str).ok_or_else(|| format!("{k} is required"))
    }

    fn num<T: std::str::FromStr>(&self, k: &str, default: T) -> Result<T, String> {
        match self.flags.get(k) {
            Some(v) => v.parse().map_err(|_| format!("{k}: bad number {v:?}")),
            None => Ok(default),
        }
    }
}

const USAGE: &str =
    "usage: daemon-e2e bench budgets|report|measure|rss|tax|rpc|closure … (see tools/daemon-e2e/src/bench.rs)";

/// Entry point of `daemon-e2e bench <args>`; returns the process exit code.
pub fn cli(args: &[String]) -> i32 {
    match run(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("bench: {e}");
            2
        }
    }
}

fn run(args: &[String]) -> Result<i32, String> {
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    let a = parse_args(rest);
    match cmd.as_str() {
        "budgets" => {
            let scale = Scale::parse(a.flags.get("--scale").map_or("R1M", String::as_str))?;
            let (rows, _) = evaluate(&[], scale, Mode::Ref);
            print!("{}", render(&rows, &[], scale, Mode::Ref, a.switches.contains("--markdown")));
            Ok(0)
        }
        "report" => {
            let scale = Scale::parse(a.req("--scale")?)?;
            let mode = match a.flags.get("--mode").map(String::as_str) {
                Some("ci") => Mode::Ci,
                Some("ref") => Mode::Ref,
                Some(other) => return Err(format!("--mode: {other:?}")),
                None if matches!(scale, Scale::Small(_)) => Mode::Ci,
                None => Mode::Ref,
            };
            let mut all = Vec::new();
            for p in &a.positional {
                let text = fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?;
                all.extend(parse_results(&text)?);
            }
            let (rows, extra) = evaluate(&all, scale, mode);
            print!("{}", render(&rows, &extra, scale, mode, false));
            if let Some(md) = a.flags.get("--markdown-out") {
                fs::write(md, render(&rows, &extra, scale, mode, true)).map_err(|e| format!("{md}: {e}"))?;
            }
            let miss = rows.iter().any(|r| r.status == Status::Miss);
            let pending = rows.iter().any(|r| r.status == Status::Pending || r.status == Status::BoundOk);
            Ok(if miss || (a.switches.contains("--strict") && pending) { 1 } else { 0 })
        }
        "measure" => {
            let scale = a.req("--scale")?.to_string();
            let out = PathBuf::from(a.req("--out")?);
            let id = a.req("--id")?.to_string();
            let interval = Duration::from_millis(a.num("--interval-ms", 100u64)?);
            let disk = a.flags.get("--disk").map(PathBuf::from);
            let stdout = a.flags.get("--stdout").map(PathBuf::from);
            let st = run_measured(&a.rest, interval, disk.as_deref(), stdout.as_deref())?;
            let note = a.flags.get("--note").cloned().unwrap_or_default();
            let (wall, unit) = if a.switches.contains("--ms") { (st.wall_s * 1000.0, "ms") } else { (st.wall_s, "s") };
            let mut ms = vec![Measurement::new(&id, &scale, wall, unit, &format!("exit {}; {note}", st.exit))];
            if let Some(rss_id) = a.flags.get("--rss-id") {
                // `/usr/bin/time` measures the program itself; the `ps` tree sum also counts the wrapper.
                let (peak, src) = match st.time_peak_kib {
                    Some(t) => {
                        (t, format!("/usr/bin/time maxrss; ps tree peak {:.1} MiB", st.peak_rss_kib as f64 / 1024.0))
                    }
                    None => (st.peak_rss_kib, "ps tree samples".to_string()),
                };
                ms.push(Measurement::new(
                    rss_id,
                    &scale,
                    peak as f64 / 1024.0,
                    "MiB",
                    &format!("peak, {src}; {} samples every {} ms", st.samples, interval.as_millis()),
                ));
            }
            if let (Some(disk_id), Some(bytes)) = (a.flags.get("--disk-id"), st.disk_peak_bytes) {
                ms.push(Measurement::new(
                    disk_id,
                    &scale,
                    bytes as f64 / 1e6,
                    "MB",
                    "peak directory size (500 ms samples)",
                ));
            }
            append_results(&out, &ms)?;
            Ok(if st.exit == 0 { 0 } else { 1 })
        }
        "rss" => {
            let pid: u32 = a.num("--pid", 0)?;
            let secs: f64 = a.num("--seconds", 10.0)?;
            let scale = a.req("--scale")?.to_string();
            let out = PathBuf::from(a.req("--out")?);
            let (avg, peak, cpu) = sample_idle(pid, secs, Duration::from_millis(100));
            let mut ms = vec![Measurement::new(
                a.flags.get("--id").map_or("rss_steady", String::as_str),
                &scale,
                avg as f64 / 1024.0,
                "MiB",
                &format!("average over {secs} s, peak {:.1} MiB", peak as f64 / 1024.0),
            )];
            if let Some(cpu) = cpu {
                ms.push(Measurement::new(
                    a.flags.get("--cpu-id").map_or("idle_cpu", String::as_str),
                    &scale,
                    cpu,
                    "%",
                    &format!("ps time over {secs} s"),
                ));
            }
            append_results(&out, &ms)?;
            Ok(0)
        }
        "tax" => {
            let setup = BazelSetup {
                bazel: PathBuf::from(a.req("--bazel")?),
                workspace: PathBuf::from(a.req("--workspace")?),
                output_user_root: PathBuf::from(a.req("--output-user-root")?),
                qob_output_base: PathBuf::from(a.req("--output-user-root")?).join("qob"),
            };
            let pkgs_file = a.req("--packages")?;
            let packages: Vec<String> = fs::read_to_string(pkgs_file)
                .map_err(|e| format!("{pkgs_file}: {e}"))?
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect();
            let probe_pkg = a
                .flags
                .get("--probe")
                .cloned()
                .or_else(|| packages.get(packages.len() / 2).cloned())
                .ok_or("no packages")?;
            let lanes: Vec<Lane> = a
                .flags
                .get("--lanes")
                .map_or("main,qob", String::as_str)
                .split(',')
                .map(|l| {
                    if l == "qob" {
                        Ok(Lane::Qob)
                    } else if l == "main" {
                        Ok(Lane::Main)
                    } else {
                        Err(format!("--lanes: {l:?}"))
                    }
                })
                .collect::<Result<_, _>>()?;
            let work = PathBuf::from(
                a.flags
                    .get("--work")
                    .cloned()
                    .unwrap_or_else(|| std::env::temp_dir().join("gd-bench-tax").display().to_string()),
            );
            let ms = tax(
                &setup,
                &packages,
                a.num("--shard-packages", 3000usize)?,
                a.num("--runs", 5usize)?,
                &probe_pkg,
                &lanes,
                &work,
                a.req("--scale")?,
            )?;
            append_results(Path::new(a.req("--out")?), &ms)?;
            Ok(0)
        }
        "rpc" => {
            let scale = a.req("--scale")?.to_string();
            let out = PathBuf::from(a.req("--out")?);
            let root = a.req("--workspace")?.to_string();
            let iterations = a.num("--iterations", 2000usize)?;
            let seed = a.num("--seed", 1u64)?;
            let corpus = load_corpus(Path::new(a.req("--ndjson")?), 5000, seed)?;
            let (mut c, hello) = FrameClient::connect(Path::new(a.req("--socket")?))?;
            let pid = hello.pointer("/daemon/pid").and_then(|p| p.as_u64()).unwrap_or(0) as u32;
            let state_dir = hello.pointer("/daemon/state_dir").and_then(|p| p.as_str()).map(PathBuf::from);
            // RSS and index-directory peaks while the first full index is built (lower bounds of the §1.4 peaks,
            // which also count an old generation and a T2 shard).
            let sampler = Sampler::start(pid, state_dir.map(|d| d.join("index")));
            let t = Instant::now();
            let stats = wait_ready(&mut c, &root, Duration::from_secs(a.num("--ready-timeout-s", 600u64)?))?;
            let ready_s = t.elapsed().as_secs_f64();
            let (rss_peak, disk_peak) = sampler.stop();
            let mut ms =
                vec![Measurement::new("t1_ready_wall", &scale, ready_s, "s", "root.open -> index.stats t1_complete")];
            if pid != 0 {
                ms.push(Measurement::new(
                    "rss_peak:bound",
                    &scale,
                    rss_peak as f64 / 1024.0,
                    "MiB",
                    "during the first full T1",
                ));
            }
            if disk_peak > 0 {
                ms.push(Measurement::new(
                    "disk_peak_t1:bound",
                    &scale,
                    disk_peak as f64 / 1e6,
                    "MB",
                    "index dir during the first full T1",
                ));
            }
            ms.extend(suite_measurements(&run_suite(&mut c, &corpus, &root, iterations, seed), &scale));
            if let Some(d) = stats.get("disk_bytes").and_then(|v| v.as_u64()) {
                ms.push(Measurement::new("index_disk", &scale, d as f64 / 1e6, "MB", "index.stats disk_bytes"));
            }
            if pid != 0 {
                let secs = a.num("--idle-seconds", 10.0)?;
                let (avg, _, cpu) = sample_idle(pid, secs, Duration::from_millis(100));
                ms.push(Measurement::new(
                    "rss_steady",
                    &scale,
                    avg as f64 / 1024.0,
                    "MiB",
                    &format!("average over {secs} s after the suite"),
                ));
                if let Some(cpu) = cpu {
                    ms.push(Measurement::new("idle_cpu", &scale, cpu, "%", "no jobs; this client connected but idle"));
                }
            }
            if a.switches.contains("--load-sync") {
                let h = under_load(&mut c, &corpus, &root, Duration::from_secs(300))?;
                ms.push(Measurement::new(
                    "editor_under_load_p99",
                    &scale,
                    h.pct_ms(99.0),
                    "ms",
                    &format!("{} calls during sync.start Full", h.len()),
                ));
            }
            append_results(&out, &ms)?;
            Ok(0)
        }
        "closure" => {
            let (scope, n) = closure(
                Path::new(a.req("--ndjson")?),
                a.num("--skip-packages", 0usize)?,
                a.num("--scope-packages", 1000usize)?,
            )?;
            println!("scope {scope} targets, closure {n} targets, ratio {:.2}", n as f64 / scope.max(1) as f64);
            Ok(0)
        }
        _ => Err(USAGE.into()),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("gd-bench-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn budget_table_covers_every_section_1_4_row() {
        let ids: BTreeSet<&str> = BUDGETS.iter().map(|b| b.id).collect();
        assert_eq!(ids.len(), BUDGETS.len(), "duplicate ids");
        // 22 daemon rows of §1.4 (some split into two metrics), 11 plugin rows, 2 generator rows.
        assert!(BUDGETS.len() >= 44, "{}", BUDGETS.len());
        for id in [
            "rss_steady",
            "main_tax",
            "search_p99",
            "editor_under_load_p99",
            "idle_cpu",
            "plugin_late_results",
            "gen_peak_rss",
        ] {
            assert!(ids.contains(id), "{id}");
        }
        let doc = include_str!("../../../docs/DESIGN-v3-daemon.md");
        assert!(doc.contains("≤ 256 MiB") && doc.contains("p50 ≤ 5 ms, p99 ≤ 10 ms") && doc.contains("≤ 50 ms"));
    }

    #[test]
    fn scales_and_limits() {
        assert_eq!(Scale::parse("R100k").unwrap(), Scale::Small(100_000));
        assert_eq!(Scale::parse("1000").unwrap(), Scale::Small(1000));
        assert_eq!(Scale::parse("R1M").unwrap(), Scale::R1m);
        assert_eq!(Scale::parse("5000000").unwrap(), Scale::R5m);
        assert!(Scale::parse("lots").is_err());
        let get = |id: &str| BUDGETS.iter().find(|b| b.id == id).copied().unwrap();
        assert_eq!(get("search_p99").limit(Scale::R1m, Mode::Ref), Some(10.0));
        assert_eq!(get("search_p99").limit(Scale::R5m, Mode::Ref), Some(30.0));
        assert_eq!(get("search_p99").limit(Scale::Small(100_000), Mode::Ci), None, "Ref-only metric");
        assert_eq!(get("t2_full_r100k").limit(Scale::Small(100_000), Mode::Ci), Some(180.0));
        let g = get("gen_seconds").limit(Scale::Small(100_000), Mode::Ci).unwrap();
        assert!((g - 18.0).abs() < 1e-9);
    }

    #[test]
    fn report_statuses_and_exit_codes() {
        let dir = tmp("report");
        let res = dir.join("r.tsv");
        let ms = vec![
            Measurement::new("search_p99", "R1M", 4.0, "ms", ""),
            Measurement::new("search_p50", "R1M", 9.0, "ms", "too slow"),
            Measurement::new("t1_full_warm_json:bound", "R1M", 20.0, "s", "bazel only"),
            Measurement::new("t1_full_cold:bound", "R1M", 99.0, "s", "bazel only"),
            Measurement::new("bazel_heap_main_mb", "R1M", 600.0, "MB", ""),
        ];
        append_results(&res, &ms).unwrap();
        let parsed = parse_results(&fs::read_to_string(&res).unwrap()).unwrap();
        assert_eq!(parsed, ms);
        let (rows, extra) = evaluate(&parsed, Scale::R1m, Mode::Ref);
        let st = |id: &str| rows.iter().find(|r| r.budget.id == id).unwrap().status.clone();
        assert_eq!(st("search_p99"), Status::Pass);
        assert_eq!(st("search_p50"), Status::Miss);
        assert_eq!(st("t1_full_warm_json"), Status::BoundOk);
        assert_eq!(st("t1_full_cold"), Status::Miss, "a lower bound over budget is a definite miss");
        assert_eq!(st("rss_steady"), Status::Pending);
        assert_eq!(extra.len(), 1);
        let text = render(&rows, &extra, Scale::R1m, Mode::Ref, false);
        assert!(text.contains("MISS") && text.contains("bazel_heap_main_mb") && text.contains(">= 20.00 s"));
        assert_eq!(rows.len(), BUDGETS.len(), "every metric printed");
        let md = render(&rows, &extra, Scale::R1m, Mode::Ref, true);
        assert!(md.starts_with("| Metric | Kind |"));
        let r = |extra: &[&str]| {
            let mut v: Vec<String> = ["report", "--scale", "R1M"].iter().map(|s| s.to_string()).collect();
            v.extend(extra.iter().map(|s| s.to_string()));
            v.push(res.display().to_string());
            cli(&v)
        };
        assert_eq!(r(&[]), 1, "a miss fails the report");
        let ok = dir.join("ok.tsv");
        append_results(&ok, &[Measurement::new("search_p99", "R1M", 1.0, "ms", "")]).unwrap();
        let run = |strict: bool| {
            let mut v: Vec<String> = ["report", "--scale", "R1M"].iter().map(|s| s.to_string()).collect();
            if strict {
                v.push("--strict".into());
            }
            v.push(ok.display().to_string());
            cli(&v)
        };
        assert_eq!(run(false), 0);
        assert_eq!(run(true), 1, "--strict fails on pending metrics");
        assert!(parse_results("x\ty\tnot-a-number\n").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn measure_samples_a_process_tree() {
        let dir = tmp("measure");
        let out = dir.join("m.tsv");
        let code = cli(&[
            "measure".into(),
            "--id".into(),
            "demo_seconds".into(),
            "--rss-id".into(),
            "demo_rss".into(),
            "--disk".into(),
            dir.display().to_string(),
            "--disk-id".into(),
            "demo_disk".into(),
            "--scale".into(),
            "1000".into(),
            "--out".into(),
            out.display().to_string(),
            "--".into(),
            "/bin/sh".into(),
            "-c".into(),
            format!("sleep 0.4; head -c 300000 /dev/zero > {}/blob; sleep 0.7", dir.display()),
        ]);
        assert_eq!(code, 0);
        let ms = parse_results(&fs::read_to_string(&out).unwrap()).unwrap();
        let get = |id: &str| ms.iter().find(|m| m.id == id).unwrap().value;
        assert!(get("demo_seconds") >= 1.0, "{}", get("demo_seconds"));
        assert!(get("demo_rss") > 0.1, "{}", get("demo_rss"));
        assert!(get("demo_disk") >= 0.3, "{}", get("demo_disk"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parsers() {
        assert_eq!(
            parse_time_peak_kib("        0.01 real  0.00 user\n   16187392  maximum resident set size\n"),
            Some(15808)
        );
        assert_eq!(parse_time_peak_kib("\tMaximum resident set size (kbytes): 2048\n"), Some(2048));
        assert_eq!(parse_cpu_time("0:01.50"), Some(1.5));
        assert_eq!(parse_cpu_time("1:02:03"), Some(3723.0));
        assert_eq!(parse_cpu_time("2-00:00:01"), Some(172_801.0));
        assert_eq!(parse_cpu_time(""), None);
        assert!(cpu_seconds(std::process::id()).is_some());
        assert!(tree_rss_kib(std::process::id()) > 0);
        let sampler = Sampler::start(std::process::id(), None);
        std::thread::sleep(Duration::from_millis(250));
        let (rss, _) = sampler.stop();
        assert!(rss > 0);
        let mut h = Histogram::default();
        for i in 1..=100 {
            h.add(f64::from(i) * 1000.0);
        }
        assert_eq!(h.pct_ms(50.0), 50.0);
        assert_eq!(h.pct_ms(99.0), 99.0);
        assert_eq!(h.pct_ms(100.0), 100.0);
    }

    #[test]
    fn qob_flags_never_reach_the_main_lane() {
        let s = BazelSetup {
            bazel: "bazel".into(),
            workspace: "/ws".into(),
            output_user_root: "/our".into(),
            qob_output_base: "/our/qob".into(),
        };
        let q = Path::new("/q.txt");
        let main: Vec<String> = s.startup(Lane::Main).into_iter().chain(s.t1_args(Lane::Main, q)).collect();
        let qob: Vec<String> = s.startup(Lane::Qob).into_iter().chain(s.t1_args(Lane::Qob, q)).collect();
        for f in QOB_ONLY_FLAGS {
            assert!(!main.iter().any(|a| a == f), "{f} on main");
            assert!(qob.iter().any(|a| a == f), "{f} missing on qob");
        }
        assert!(!main.iter().any(|a| a.starts_with("--output_base")));
        assert!(qob.contains(&"--output_base=/our/qob".to_string()));
        assert!(main.contains(&format!("--proto:output_rule_attrs={INDEX_ATTRS}")));
        assert!(INDEX_ATTRS.ends_with(",generator_function,data,outs,out"));
        let dir = tmp("shards");
        let pk: Vec<String> = (0..7).map(|i| format!("a/p{i}")).collect();
        let files = write_shards(&pk, 3, &dir).unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(fs::read_to_string(&files[2]).unwrap(), "kind(rule, set(//a/p6:all))\n");
        let _ = fs::remove_dir_all(dir);
    }

    fn sample_ndjson(dir: &Path) -> PathBuf {
        let p = dir.join("main.ndjson");
        let mut s = String::new();
        for pkg in 0..20 {
            for t in 0..5 {
                let dep = if t > 0 {
                    format!("\"@@//pkgs/p{pkg}:lib_{}\"", t - 1)
                } else if pkg > 0 {
                    format!("\"@@//pkgs/p{}:lib_4\"", pkg - 1)
                } else {
                    String::new()
                };
                let _ = writeln!(
                    s,
                    r#"{{"type":"RULE","rule":{{"name":"@@//pkgs/p{pkg}:lib_{t}","ruleClass":"lib","location":"pkgs/p{pkg}/BUILD.bazel:{t}:4","attribute":[{{"name":"deps","type":"LABEL_LIST","stringListValue":[{dep}],"explicitlySpecified":true,"nodep":false}},{{"name":"srcs","type":"LABEL_LIST","stringListValue":["@@//pkgs/p{pkg}:lib_{t}_0.java"],"explicitlySpecified":true,"nodep":false}}]}}}}"#
                );
            }
        }
        fs::write(&p, s).unwrap();
        p
    }

    #[test]
    fn corpus_mix_and_closure() {
        let dir = tmp("corpus");
        let nd = sample_ndjson(&dir);
        let c = load_corpus(&nd, 50, 3).unwrap();
        assert_eq!(c.labels.len(), 50);
        assert!(c.files.iter().all(|f| f.starts_with("pkgs/p") && f.ends_with(".java")));
        assert!(!c.resolve.is_empty() && c.resolve.iter().all(|(_, d)| d.iter().all(|l| l.starts_with("//pkgs/"))));
        let mix = search_mix(&c.labels, 500, 9);
        assert_eq!(mix.len(), 500);
        assert!(mix.iter().all(|q| (1..=12).contains(&q.len())));
        assert!(mix.iter().any(|q| q.len() == 1) && mix.iter().any(|q| q.len() == 5), "names are 5 bytes");
        // lib_0 of every package depends on lib_4 of the previous one: a scope of packages p0..p5 is closed.
        assert_eq!(closure(&nd, 0, 1).unwrap(), (5, 5));
        assert_eq!(closure(&nd, 0, 6).unwrap(), (30, 30));
        assert_eq!(closure(&nd, 5, 1).unwrap(), (5, 30), "p5 reaches p0..p5");
        let _ = fs::remove_dir_all(dir);
    }

    /// A scripted daemon speaking the §4.1 framing: acks every request, answers `hello`, `root.open`, `index.stats`
    /// and every query method; records the methods it saw.
    fn fake_daemon(path: &Path) -> (Arc<Mutex<Vec<String>>>, Arc<AtomicBool>) {
        let listener = UnixListener::bind(path).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen2, stop2) = (Arc::clone(&seen), Arc::clone(&stop));
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut consumed = 0u64;
            while !stop2.load(Ordering::SeqCst) {
                let Ok((kind, _, id, body)) = read_frame(&mut s) else { break };
                assert_eq!(kind, 1);
                consumed += (gd_proto::HEADER_LEN + body.len()) as u64;
                let req: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let m = req["m"].as_str().unwrap().to_string();
                assert!(req.get("p").is_some() && req.get("d").is_some());
                seen2.lock().unwrap().push(m.clone());
                let mut out = Vec::new();
                encode_frame(4, consumed, &[], &mut out).unwrap(); // Ack first: the client must skip it.
                let reply = match m.as_str() {
                    "hello" => {
                        assert_eq!(req["p"]["client"]["kind"], "test");
                        serde_json::json!({"g": 1, "e": 0, "r": {"session": 7, "daemon": {"pid": 0}}})
                    }
                    "index.stats" => {
                        serde_json::json!({"g": 1, "r": {"t1_complete": true, "disk_bytes": 123_000_000u64}})
                    }
                    "job.list" => serde_json::json!({"r": []}),
                    "graph.edges" => serde_json::json!({"err": {"code": "not_found", "msg": "no such label"}}),
                    _ => serde_json::json!({"g": 1, "r": {"items": []}}),
                };
                // An unrelated response id before the real one (a late reply).
                encode_frame(2, id + 1000, b"{}", &mut out).unwrap();
                encode_frame(2, id, reply.to_string().as_bytes(), &mut out).unwrap();
                s.write_all(&out).unwrap();
            }
        });
        (seen, stop)
    }

    #[test]
    fn rpc_suite_against_a_scripted_daemon() {
        let dir = tmp("rpc");
        let sock = dir.join("d.sock");
        let (seen, stop) = fake_daemon(&sock);
        let nd = sample_ndjson(&dir);
        let corpus = load_corpus(&nd, 100, 1).unwrap();
        let (mut c, hello) = FrameClient::connect(&sock).unwrap();
        assert_eq!(hello["session"], 7);
        let stats = wait_ready(&mut c, "/ws", Duration::from_secs(5)).unwrap();
        assert_eq!(stats["disk_bytes"], 123_000_000u64);
        let suite = run_suite(&mut c, &corpus, "/ws", 40, 1);
        assert_eq!(suite.search.len(), 40);
        assert_eq!(suite.rdeps.errors as usize, suite.rdeps.len(), "error replies are counted");
        let ms = suite_measurements(&suite, "100");
        for id in ["search_p50", "search_p99", "lookup_cold", "lookup_cached", "complete_tree_p99", "graph_rdeps1_p99"]
        {
            let m = ms.iter().find(|m| m.id == id).unwrap();
            assert!(m.value > 0.0 && m.value < 1000.0, "{id}: {}", m.value);
        }
        let h = under_load(&mut c, &corpus, "/ws", Duration::from_secs(5)).unwrap();
        assert!(h.len() >= 50);
        stop.store(true, Ordering::SeqCst);
        let seen = seen.lock().unwrap().clone();
        for m in [
            "hello",
            "root.open",
            "index.stats",
            "target.search",
            "file.owners",
            "package.lookup",
            "label.resolve",
            "label.complete",
            "tree.children",
            "graph.edges",
            "sync.start",
            "job.list",
        ] {
            assert!(seen.iter().any(|s| s == m), "{m} never sent");
        }
        assert_eq!(seen.first().map(String::as_str), Some("hello"), "hello first (§4.3)");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn frames_round_trip_and_reject_garbage() {
        let mut buf = Vec::new();
        encode_frame(2, 42, b"{\"r\":1}", &mut buf).unwrap();
        assert_eq!(&buf[..4], &[b'G', b'D', 2, 0]);
        assert_eq!(buf.len(), 16 + 7);
        let (k, f, id, p) = read_frame(&mut buf.as_slice()).unwrap();
        assert_eq!((k, f, id, p.as_slice()), (2, 0, 42, b"{\"r\":1}".as_slice()));
        let mut bad = buf.clone();
        bad[0] = b'X';
        assert!(read_frame(&mut bad.as_slice()).is_err());
        let mut huge = buf.clone();
        huge[4..8].copy_from_slice(&(u32::MAX).to_le_bytes());
        assert!(read_frame(&mut huge.as_slice()).is_err());
        assert!(encode_frame(1, 1, &vec![0u8; gd_proto::MAX_FRAME], &mut Vec::new()).is_err());
    }
}
