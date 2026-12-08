//! `daemon-e2e bench …` — the WP27 benchmark driver (docs/DESIGN-v3-daemon.md §1.4 as re-baselined in v3.2, §17;
//! §12.1 WP27, §12.4: "Ref enforcement and reports WP27"). `scripts/perf-daemon.sh` drives it; every subcommand
//! appends measurements to a results file (TSV: `id \t scale \t value \t unit \t note`) and `report` compares them
//! with the §1.4 budgets (kind, bound ours/Bazel/FS, `qob`/`main` rows, guards, rules 1–3).
//!
//! ```text
//! daemon-e2e bench budgets [--scale R1M] [--markdown]
//! daemon-e2e bench report --scale R100k|R1M|R5M|<targets> [--mode ci|ref] [--strict] [--markdown-out <file>] <results>…
//! daemon-e2e bench measure --id <metric> --scale <s> --out <results.tsv> [--interval-ms 100] [--ms] [--note <text>]
//!                          [--rss-id <metric>] [--disk <dir> --disk-id <metric>] [--stdout <file>] -- <program> [args…]
//! daemon-e2e bench rss --pid <pid> --seconds <n> --scale <s> --out <results.tsv> [--id rss_steady] [--cpu-id idle_cpu]
//!                      [--footprint-id footprint_steady]
//! daemon-e2e bench quiet --scale <s> --out <results.tsv> [--wait-s 0]                       (rule 1, run start)
//! daemon-e2e bench share --log <daemon.log> --scale <s> --out <results.tsv>                 (rule 3, daemon share)
//! daemon-e2e bench tax --bazel <bin> --workspace <ws> --output-user-root <dir> --packages <packages.txt>
//!                      --scale <s> --out <results.tsv> [--shard-packages 3000] [--runs 5] [--work <dir>]
//!                      [--lanes main,qob] [--probe <pkg>] [--format proto|json] [--decoder <t1_sink>] [--watchfs]
//! daemon-e2e bench rpc --socket <path> --workspace <ws> --ndjson <main.ndjson> --scale <s> --out <results.tsv>
//!                      [--iterations 2000] [--seed 1] [--ready-timeout-s 600] [--load-sync] [--idle-seconds 10]
//!                      [--settle-s 60]
//! daemon-e2e bench steady --socket <path> --workspace <ws> --ndjson <main.ndjson> --scale <s> --out <results.tsv>
//!                      [--iterations 500] [--settle-s 60] [--idle-seconds 10]   (fresh daemon on an existing index:
//!                      index open after the restart, steady memory)
//! daemon-e2e bench jobs --socket <path> --workspace <ws> --ndjson <main.ndjson> --scale <s> --out <results.tsv>
//!                      [--steps t3,p0,peak] [--t3-files 5]          (T3 one file, P0 waits, memory peak; jobs.rs)
//! daemon-e2e bench ensure --engine <gleisdreieckd> --workspace <ws> --homes <dir> --scale <s> --out <results.tsv>
//!                      [--runs 5] [--running 3]                                  (ensure cold/running, warm FS cache)
//! daemon-e2e bench closure --ndjson <main.ndjson> --scope-packages <n> [--skip-packages <n>]   (S-2 closure)
//! daemon-e2e bench daemon-log --home <HOME> --workspace <ws> --out <file>      (copy that workspace's daemon log)
//! ```
//!
//! Results files are TSV, or the `{"id","value","unit","note"}` JSON lines of the WP23 harness (`GD_PERF_OUT`); its
//! lane-less T1 ids are mapped to the per-lane rows by [`canonical_id`]. Ids ending in `:bound` are lower bounds (a
//! miss when over budget), `:upper` upper bounds (a pass when within budget).
//!
//! Measurement methods: memory of the daemon process (Bazel excluded) as the macOS physical footprint
//! (`proc_pid_rusage` `ri_phys_footprint` / `ri_lifetime_max_phys_footprint`, [`proc_rusage`]; the `footprint` tool
//! only as a fallback, it can hang system-wide; rule 2) next to RSS (RSS rows at 1.25 × the budget on macOS; on Linux the budget
//! applies to RSS); generator RSS of the process tree with `ps` every 100 ms and `/usr/bin/time -l` (macOS) / `-v`
//! (Linux); RPC latency histograms (client round trip over the Unix socket, an upper bound of the daemon-side time)
//! with and without a concurrent sync, and the daemon-side editor-class window of `status.daemon.latency` (dispatch →
//! reply written, the definition of the §1.4 row) around the sync; steady memory after a settle period
//! ([`STEADY_SETTLE_S`]) in the long-lived daemon and in a fresh daemon restarted on its index; `ensure` times with a
//! warm file-system cache ([`ensure_times`]); main-server tax by the R-3 method of `docs/review-v3-scale.md` (one-package
//! query on the main server before and after a full T1 load); the T1 decoding CPU by piping every shard's
//! `streamed_proto` output through the daemon's decoder (`gd-bazel-cli/examples/t1_sink --items`); the daemon share of
//! a full T1 from the daemon log (rule 3); disk peak by sampling the directory size; the quiet-machine check (rule 1:
//! load average, busy Bazel servers) at the start of a run. The RPC client speaks the frozen bootstrap framing of §4.1
//! directly (16-byte header, JSON envelope) and builds every parameter object from the `gd_proto` wire types, so it
//! follows WP20's shapes.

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
// Budgets (§1.4 as re-baselined in v3.2, §17; normative)
// ---------------------------------------------------------------------------------------------------------------

/// Acceptance kind (E-17 as amended by §16.6-2): `Ci` = fake-bazel / generator output, ≤ R100k, asserted at 3× (run
/// locally); `Ref` = reference machine, asserted at 1×.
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

/// What dominates a row (v3.2, §1.4 "bound", §17.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// Time or memory spent in daemon code: gated strictly; a miss is a defect in our code.
    Ours,
    /// Dominated by Bazel's own loading/analysis: a guard (measured worst case plus a margin).
    Bazel,
    /// Dominated by the file system: a guard.
    Fs,
}

impl Bound {
    fn as_str(self) -> &'static str {
        match self {
            Bound::Ours => "ours",
            Bound::Bazel => "Bazel",
            Bound::Fs => "FS",
        }
    }
}

/// One §1.4 row (or a §12.3/§17.2 generator number). All comparisons are "measured ≤ budget".
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    /// Result id.
    pub id: &'static str,
    /// What is measured.
    pub metric: &'static str,
    /// Acceptance kind.
    pub kind: AcceptKind,
    /// Bound (ours / Bazel / FS).
    pub bound: Bound,
    /// Unit of the value.
    pub unit: &'static str,
    /// Budget at ≤ R100k (CI runs; multiplied by 3 in `ci` mode).
    pub r100k: Option<f64>,
    /// Budget at R1M.
    pub r1m: Option<f64>,
    /// Budget at R5M (`None` = INFO there).
    pub r5m: Option<f64>,
    /// Owner of the number (§12.4).
    pub owner: &'static str,
    /// An RSS row of a footprint budget (§1.4 rule 2): on macOS the limit is [`RSS_FACTOR_MACOS`] × the budget.
    pub rss: bool,
}

/// §1.4 rule 2: on macOS the budget applies to the physical footprint and RSS must stay ≤ 1.25 × the budget; on Linux
/// the budget applies to RSS.
pub const RSS_FACTOR_MACOS: f64 = 1.25;

/// The RSS factor of this platform (rule 2).
pub fn rss_factor() -> f64 {
    if cfg!(target_os = "macos") { RSS_FACTOR_MACOS } else { 1.0 }
}

/// §1.4 rule 1: a Ref run starts at a 1-minute load average of at most this.
pub const QUIET_LOAD: f64 = 2.0;

#[allow(clippy::too_many_arguments)]
const fn b(
    id: &'static str,
    metric: &'static str,
    kind: AcceptKind,
    bound: Bound,
    unit: &'static str,
    r100k: Option<f64>,
    r1m: Option<f64>,
    r5m: Option<f64>,
    owner: &'static str,
) -> Budget {
    Budget { id, metric, kind, bound, unit, r100k, r1m, r5m, owner, rss: false }
}

/// An RSS row next to a footprint row (same budget numbers; the limit gets [`rss_factor`]).
const fn rss(mut x: Budget) -> Budget {
    x.rss = true;
    x
}

use AcceptKind::{Ci, Ref};
use Bound::{Bazel, Fs, Ours};

/// The T3 guard of §1.4 (s); `t3_one_file_main` adds the measured main tax ([`t3_main_limit`]).
pub const T3_GUARD_S: f64 = 1.5;

/// The limit of `t3_one_file_main` (§1.4, gate G5-1): its base limit plus the main tax the same run measured (the
/// `main_tax` row's value, clamped to that row's guard), else plus the guard itself. `(limit, how)`.
pub fn t3_main_limit(base: f64, main_tax_ms: Option<f64>, tax_guard_ms: Option<f64>) -> (f64, String) {
    let guard = tax_guard_ms.unwrap_or(3000.0);
    match main_tax_ms.filter(|t| t.is_finite()) {
        Some(t) => {
            let tax = t.clamp(0.0, guard);
            (base + tax / 1000.0, format!("limit = {} s + main_tax {} ms", fmt_num(base), fmt_num(tax)))
        }
        None => (
            base + guard / 1000.0,
            format!("limit = {} s + the main_tax guard {} ms (main_tax not measured)", fmt_num(base), fmt_num(guard)),
        ),
    }
}

/// The gate of `t3_one_file_main` over several runs (gate G6-1): each value against its base limit plus the main tax
/// of its own results file ([`t3_main_limit`]; a file without one: the tax guard). Of several values, the one with the
/// least margin gates. `(gating value, its limit, how)`; without values the limit of the largest tax seen (one run).
pub fn t3_main_gate(
    base: f64,
    t3: &[Measurement],
    tax_of: &BTreeMap<u32, f64>,
    tax_guard_ms: Option<f64>,
) -> (Option<Measurement>, f64, String) {
    let mut best: Option<(Measurement, f64, String)> = None;
    for m in t3 {
        let (l, how) = t3_main_limit(base, tax_of.get(&m.source).copied(), tax_guard_ms);
        let worse = best.as_ref().is_none_or(|(b, bl, _)| {
            let (margin, old) = (m.value - l, b.value - bl);
            margin > old || (old.is_nan() && !margin.is_nan())
        });
        if worse {
            best = Some((m.clone(), l, how));
        }
    }
    match best {
        Some((m, l, how)) => (Some(m), l, how),
        None => {
            let any = tax_of.values().copied().fold(None, |a: Option<f64>, v| Some(a.map_or(v, |a| a.max(v))));
            let (l, how) = t3_main_limit(base, any, tax_guard_ms);
            (None, l, how)
        }
    }
}

/// Every §1.4 metric of v3.2 (daemon table, then plugin table) plus the generator numbers of §12.3/§17.2.
pub const BUDGETS: &[Budget] = &[
    b(
        "footprint_steady",
        "daemon memory steady (index open, idle, cache warm; also after T2/T3 jobs): physical footprint (Linux: RSS)",
        Ref,
        Ours,
        "MiB",
        None,
        Some(256.0),
        Some(768.0),
        "WP21/22",
    ),
    rss(b("rss_steady", "same, RSS (rule 2)", Ref, Ours, "MiB", None, Some(256.0), Some(768.0), "WP21/22")),
    b(
        "footprint_peak",
        "daemon memory peak (full T1 re-index + old generation served + one T2 shard): footprint (Linux: RSS)",
        Ref,
        Ours,
        "MiB",
        None,
        Some(512.0),
        Some(1536.0),
        "WP21/23",
    ),
    rss(b("rss_peak", "same, RSS (rule 2)", Ref, Ours, "MiB", None, Some(512.0), Some(1536.0), "WP21/23")),
    b(
        "index_disk",
        "index on disk (T0+T1, no aspect records)",
        Ref,
        Ours,
        "MB",
        None,
        Some(400.0),
        Some(2000.0),
        "WP21",
    ),
    b(
        "disk_peak_t1",
        "on-disk peak during a full T1 rebuild (old base + new base + runs)",
        Ref,
        Ours,
        "MB",
        None,
        Some(1200.0),
        Some(6000.0),
        "WP21/23",
    ),
    b("index_open", "index open after restart", Ref, Ours, "s", None, Some(1.0), Some(3.0), "WP21"),
    b("t0_walk", "T0 walk (packages, BUILD files, load edges)", Ref, Fs, "s", None, Some(3.0), Some(15.0), "WP23"),
    b(
        "reconcile",
        "reconciliation (daemon start, first root.open, vcs-changed; v3.2 strategy)",
        Ref,
        Ours,
        "s",
        None,
        Some(1.0),
        Some(5.0),
        "WP23",
    ),
    b(
        "t1_full_qob_warm",
        "T1 full end-to-end (package list -> commit), qob, Bazel warm, streamed_proto (guard; R5M INFO)",
        Ref,
        Bazel,
        "s",
        None,
        Some(55.0),
        None,
        "WP23",
    ),
    b(
        "t1_full_qob_cold",
        "T1 full end-to-end, qob, Bazel cold, first qob start excluded (guard; R5M INFO)",
        Ref,
        Bazel,
        "s",
        None,
        Some(70.0),
        None,
        "WP23",
    ),
    b(
        "t1_full_main",
        "T1 full end-to-end on the main lane (default), cold or warm (guard; R5M INFO)",
        Ref,
        Bazel,
        "s",
        None,
        Some(100.0),
        None,
        "WP23",
    ),
    b(
        "t1_daemon_share",
        "T1 full, daemon share (end-to-end minus its Bazel commands, rule 3), any lane",
        Ref,
        Ours,
        "s",
        None,
        Some(10.0),
        Some(50.0),
        "WP23",
    ),
    b(
        "t1_decode_cpu",
        "T1 full, streamed_proto decoding, CPU time over all shards (WP29)",
        Ref,
        Ours,
        "s",
        None,
        Some(2.0),
        Some(10.0),
        "WP29",
    ),
    b(
        "main_tax_qob",
        "main tax after a full T1 with queryServer = separate (qob), R-3",
        Ref,
        Ours,
        "ms",
        None,
        Some(50.0),
        Some(50.0),
        "WP23",
    ),
    b(
        "main_tax",
        "main tax after a full T1 with queryServer = main (default), R-3; shown in the status tooltip (guard; R5M INFO)",
        Ref,
        Bazel,
        "ms",
        None,
        Some(3000.0),
        None,
        "WP23",
    ),
    b(
        "t1_incr_build",
        "T1 incremental, one BUILD changed -> IndexChanged after the debounce, qob",
        Ref,
        Ours,
        "s",
        None,
        Some(1.0),
        Some(2.0),
        "WP23",
    ),
    b("t1_incr_build_main", "same on the main lane (guard; R5M INFO)", Ref, Bazel, "s", None, Some(3.5), None, "WP23"),
    b(
        "t1_incr_bzl100",
        "T1 incremental, .bzl loaded by 100 packages, qob",
        Ref,
        Ours,
        "s",
        None,
        Some(3.0),
        Some(3.0),
        "WP23",
    ),
    b(
        "t1_incr_huge",
        "T1 incremental, save of a 100 000-target macro package, qob",
        Ref,
        Ours,
        "s",
        None,
        Some(5.0),
        Some(5.0),
        "WP23",
    ),
    b(
        "t1_incr_huge_overlay",
        "overlay growth per save of the 100 000-target package, qob",
        Ref,
        Ours,
        "MB",
        None,
        Some(2.0),
        Some(2.0),
        "WP21/23",
    ),
    b(
        "search_p50",
        "target.search, 50 hits, 1-12 byte query mix: p50",
        Ref,
        Ours,
        "ms",
        None,
        Some(5.0),
        Some(15.0),
        "WP21",
    ),
    b(
        "search_p99",
        "target.search, 50 hits, 1-12 byte query mix: p99",
        Ref,
        Ours,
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
        Ours,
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
        Ours,
        "ms",
        None,
        Some(5.0),
        Some(5.0),
        "WP21",
    ),
    b(
        "complete_tree_p99",
        "label.complete, tree.children page (p99)",
        Ref,
        Ours,
        "ms",
        None,
        Some(5.0),
        Some(5.0),
        "WP21",
    ),
    b(
        "graph_rdeps1_p99",
        "graph.edges rdeps depth 1, <= 500 rows (p99)",
        Ref,
        Ours,
        "ms",
        None,
        Some(10.0),
        Some(20.0),
        "WP21",
    ),
    b(
        "editor_under_load_p99",
        "editor-class request while a T1 build and a T2 shard run, daemon side (dispatch -> reply written), p99",
        Ref,
        Ours,
        "ms",
        None,
        Some(3.0),
        Some(5.0),
        "WP22/22b",
    ),
    b(
        "t3_one_file",
        "T3 one file, closure analysed, S1-S6 cached, T1 on qob (main server without the T1 graph): request -> \
         AnalysisReady",
        Ref,
        Bazel,
        "s",
        None,
        Some(1.5),
        Some(1.5),
        "WP24b",
    ),
    b(
        "t3_one_file_main",
        "same with T1 on main (default): guard 1.5 s + the measured main_tax (G5-1; R5M INFO)",
        Ref,
        Bazel,
        "s",
        None,
        Some(T3_GUARD_S),
        None,
        "WP24b",
    ),
    b(
        "t2_20k_per_closure_target",
        "T2 20 000-target scope in R1M-realistic, wall time per closure target (warm)",
        Ref,
        Bazel,
        "ms",
        None,
        Some(3.0),
        None,
        "WP24b",
    ),
    b(
        "t2_20k_peak",
        "T2 20 000-target scope: daemon peak, footprint",
        Ref,
        Ours,
        "MiB",
        None,
        Some(512.0),
        None,
        "WP24b",
    ),
    rss(b("t2_20k_peak_rss", "same, RSS (rule 2)", Ref, Ours, "MiB", None, Some(512.0), None, "WP24b")),
    b(
        "t2_full_r100k",
        "T2 full-scope sync of R100k (scope = closure); CI (fake-bazel) + Ref",
        Ci,
        Ours,
        "s",
        Some(60.0),
        Some(60.0),
        None,
        "WP24b",
    ),
    b(
        "t2_full_r100k_peak",
        "T2 full-scope sync of R100k: daemon peak, footprint",
        Ci,
        Ours,
        "MiB",
        Some(512.0),
        Some(512.0),
        None,
        "WP24b",
    ),
    rss(b("t2_full_r100k_peak_rss", "same, RSS (rule 2)", Ci, Ours, "MiB", Some(512.0), Some(512.0), None, "WP24b")),
    b(
        "p0_wait_t1",
        "P0 job waiting behind background work, beyond one T1 shard",
        Ci,
        Ours,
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
        Ours,
        "s",
        Some(5.0),
        Some(5.0),
        Some(5.0),
        "WP22b",
    ),
    b("idle_cpu", "idle CPU (no clients, no jobs)", Ref, Ours, "%", None, Some(0.1), Some(0.1), "WP22"),
    b(
        "plugin_memory",
        "plugin linear memory, steady, any repository size",
        Ci,
        Ours,
        "MiB",
        Some(64.0),
        Some(64.0),
        Some(64.0),
        "WP25",
    ),
    b(
        "plugin_editor_hit",
        "editor provider, cache hit (wasm)",
        Ci,
        Ours,
        "ms",
        Some(3.0),
        Some(3.0),
        Some(3.0),
        "WP25",
    ),
    b(
        "plugin_editor_miss_p99",
        "editor provider, cache miss, one RPC (p99)",
        Ci,
        Ours,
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
        Ours,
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
        Ours,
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
        Ours,
        "ms",
        Some(150.0),
        Some(150.0),
        Some(150.0),
        "WP26",
    ),
    b("plugin_search", "search provider (one RPC)", Ci, Ours, "ms", Some(300.0), Some(300.0), Some(300.0), "WP26"),
    b(
        "plugin_export",
        "execution_configurations export RPC",
        Ci,
        Ours,
        "ms",
        Some(500.0),
        Some(500.0),
        Some(500.0),
        "WP26",
    ),
    b(
        "plugin_user_command",
        "user command (view render/detail, daemon-* commands)",
        Ci,
        Ours,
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
        Ours,
        "count",
        Some(0.0),
        Some(0.0),
        Some(0.0),
        "WP25/31",
    ),
    b(
        "ensure_running",
        "`ensure` against a running daemon",
        Ci,
        Ours,
        "ms",
        Some(300.0),
        Some(300.0),
        Some(300.0),
        "WP22",
    ),
    b("ensure_cold", "cold start to socket ready", Ci, Ours, "ms", Some(500.0), Some(500.0), Some(500.0), "WP22"),
    b(
        "gen_ndjson_seconds",
        "generator wall time, NDJSON alone (§17.2: <= 60 s R1M, <= 3 min R5M; linear below R1M)",
        Ref,
        Fs,
        "s",
        Some(6.0),
        Some(60.0),
        Some(180.0),
        "WP27",
    ),
    b(
        "gen_workspace_seconds",
        "generator wall time, realistic workspace (§17.2: <= 4 min R1M; linear below R1M)",
        Ref,
        Fs,
        "s",
        Some(24.0),
        Some(240.0),
        None,
        "WP27",
    ),
    b(
        "gen_peak_rss",
        "generator peak RSS (§12.3: <= 64 MiB at 5 M)",
        Ref,
        Ours,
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
    /// The budget for a scale and mode, `None` when the metric has no number there (INFO, or Ref-only at CI scale).
    /// RSS rows include [`rss_factor`].
    pub fn limit(&self, scale: Scale, mode: Mode) -> Option<f64> {
        let base = match scale {
            Scale::Small(n) => {
                if self.id.starts_with("gen_") && self.id.ends_with("_seconds") {
                    // Linear in the target count below R1M (§12.3/§17.2 state R1M), floored at the R100k value.
                    self.r1m.map(|v| v * n.max(100_000) as f64 / 1_000_000.0)
                } else {
                    self.r100k
                }
            }
            Scale::R1m => self.r1m,
            Scale::R5m => self.r5m,
        }?;
        let base = if self.rss { base * rss_factor() } else { base };
        Some(if mode == Mode::Ci { base * 3.0 } else { base })
    }
}

/// Measurement ids of other harnesses and of v3.1 results files mapped to the v3.2 rows: the WP23 harness
/// (`tests/index/perf.rs`, `PERF {json}` lines) names T1 rows without the lane and puts `lane=<l>` into the note; the
/// §1.4 rows are per lane. v3.1's `gen_seconds` becomes the generator row of its `--emit` (named in the note).
pub fn canonical_id(id: &str, note: &str) -> String {
    let main = note.contains("lane=main");
    let qob = note.contains("lane=qob");
    let s = match id {
        "reconcile_git" => "reconcile",
        // v3.1 results files: one generator id for both emits.
        "gen_seconds" if note.contains("workspace") => "gen_workspace_seconds",
        "gen_seconds" => "gen_ndjson_seconds",
        "t1_full_cold" if main => "t1_full_main",
        "t1_full_warm_proto" if main => "t1_full_main",
        "t1_full_cold" if qob => "t1_full_qob_cold",
        "t1_full_warm_proto" if qob => "t1_full_qob_warm",
        "t1_incr_build" if main => "t1_incr_build_main",
        "t1_incr_bzl100" | "t1_incr_huge" | "t1_incr_huge_overlay" if main => return format!("{id}_main"),
        // Results of `bench jobs` before the per-lane T3 rows (gate round 5): always the default lane, `main`.
        "t3_one_file" if !qob => "t3_one_file_main",
        other => other,
    };
    s.to_string()
}

// ---------------------------------------------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------------------------------------------

/// One measurement.
#[derive(Debug, Clone, PartialEq)]
pub struct Measurement {
    /// Metric id (a [`Budget::id`], `<id>:bound` for a lower bound, `<id>:upper` for an upper bound, or any other id
    /// for extra numbers).
    pub id: String,
    /// Scale label.
    pub scale: String,
    /// Value in `unit`.
    pub value: f64,
    /// Unit.
    pub unit: String,
    /// Free text.
    pub note: String,
    /// The results file the value came from (`bench report`: 1-based position of the file; 0 = not known, e.g. one
    /// run). Values measured together share it: `t3_one_file_main` is gated with the `main_tax` of its own run
    /// (gate G6-1). Not written to results files.
    pub source: u32,
}

impl Measurement {
    /// A measurement.
    pub fn new(id: &str, scale: &str, value: f64, unit: &str, note: &str) -> Self {
        Measurement { id: id.into(), scale: scale.into(), value, unit: unit.into(), note: note.into(), source: 0 }
    }

    /// The same measurement, from results file `source`.
    pub fn in_source(mut self, source: u32) -> Self {
        self.source = source;
        self
    }

    fn tsv(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\n'], " ");
        format!("{}\t{}\t{}\t{}\t{}\n", self.id, clean(&self.scale), self.value, self.unit, clean(&self.note))
    }
}

/// Parses a results file: TSV lines (`id \t scale \t value \t unit \t note`), or the JSON lines of the WP23 harness
/// (`{"id","value","unit","note"}`, optionally prefixed by `PERF `, e.g. its `GD_PERF_OUT` file). `#` comments, blank
/// lines and other `PERF …` lines (free-form ones of other harnesses) are ignored.
pub fn parse_results(text: &str) -> Result<Vec<Measurement>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let json = line.strip_prefix("PERF ").unwrap_or(line).trim_start();
        if json.starts_with('{') {
            let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("line {}: {e}", n + 1))?;
            let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let Some(value) = v.get("value").and_then(serde_json::Value::as_f64) else {
                return Err(format!("line {}: JSON result without a numeric value", n + 1));
            };
            let (id, note) = harness_id(&s("id"), &s("note"));
            out.push(Measurement { id, scale: s("scale"), value, unit: s("unit"), note, source: 0 });
            continue;
        }
        if line.starts_with("PERF ") {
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
            source: 0,
        });
    }
    Ok(out)
}

/// Ids of the JSON lines (the WP23 harness) that must not fill a §1.4 row as they are. Its memory values are of the
/// test process, not of the daemon: it builds T1 itself, may hold several T0 walks and a reopened index at once, and
/// runs without the daemon's allocator environment (`config::ALLOCATOR_ENV`). Gate G3-7: its `steady` step (551 MiB
/// RSS) gated `rss_steady`; gate G4-6: its warm re-index (656 MiB RSS, and a "footprint" that was RSS because the
/// `footprint` tool hung, G4-4) gated `footprint_peak`/`rss_peak` while the shipped daemon peaked at 199–203 MiB
/// footprint / 382–390 MiB RSS. §1.4 memory rows are the daemon process: `bench rpc` (first T1, settled steady),
/// `bench steady` (fresh daemon), `bench jobs` (the peak scenario) and the scale runs. The harness values stay in
/// the report as INFO rows (`<id>_harness`).
fn harness_id(id: &str, note: &str) -> (String, String) {
    match id {
        "rss_steady" | "footprint_steady" => (
            format!("{id}_harness"),
            format!("{note} (WP23 harness test process, INFO: §1.4 steady is the daemon process)"),
        ),
        "t1_footprint_peak_warm" | "t1_rss_peak_warm" | "t1_rss_peak_cold" => (
            format!("{id}_harness"),
            format!("{note} (WP23 harness test process, INFO: the §1.4 peak is the daemon process)"),
        ),
        _ => (id.to_string(), note.to_string()),
    }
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
    /// Over budget, but measured on a machine that was not quiet (§1.4 rule 1: such a value counts only if it
    /// passes). Not a verdict: re-run on a quiet machine. `--strict` fails on it.
    Loaded,
    /// Only a lower bound was measured (e.g. Bazel alone) and it is within budget; the full number is pending.
    BoundOk,
    /// Only an upper bound was measured (e.g. a client round trip for a daemon-side row) and it is over budget: not
    /// a verdict. `--strict` fails on it.
    UpperOver,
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
            Status::Loaded => "LOADED",
            Status::BoundOk => "BOUND-OK",
            Status::UpperOver => "UB-OVER",
            Status::Info => "INFO",
            Status::Pending => "PENDING",
        }
    }

    /// Fails a `--strict` report (no verdict yet).
    fn undecided(&self) -> bool {
        matches!(self, Status::Pending | Status::BoundOk | Status::UpperOver | Status::Loaded)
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

/// The quiet-machine check of a run (§1.4 rule 1), from the `load_avg_1m` / `bazel_busy_servers` measurements that
/// `bench quiet` records at the start of a run.
#[derive(Debug, Clone, PartialEq)]
pub enum Quiet {
    /// Load average ≤ [`QUIET_LOAD`] and no busy Bazel server.
    Yes(f64),
    /// Not quiet: `(load average, busy Bazel servers)`.
    No(f64, u64),
    /// Not recorded.
    Unknown,
}

/// The quiet state of a set of results (the highest load recorded wins: several runs merged into one report are
/// quiet only if each was).
pub fn quiet_state(results: &[Measurement]) -> Quiet {
    let load = results
        .iter()
        .filter(|m| m.id == "load_avg_1m")
        .map(|m| m.value)
        .fold(None, |a: Option<f64>, v| Some(a.map_or(v, |a| a.max(v))));
    let busy = results.iter().filter(|m| m.id == "bazel_busy_servers").map(|m| m.value as u64).max().unwrap_or(0);
    match load {
        None => Quiet::Unknown,
        Some(l) if l <= QUIET_LOAD && busy == 0 => Quiet::Yes(l),
        Some(l) => Quiet::No(l, busy),
    }
}

/// Compares measurements with the budgets. Several values of one exact id (merged results files, re-runs, the
/// lanes of one row, ids mapped by [`canonical_id`]) gate with the worst, i.e. the largest value (every comparison
/// is "measured ≤ budget"), so a later pass never hides an earlier miss; its note lists all values. Of several
/// `:bound` (lower bound) values the largest and of several `:upper` values the smallest wins (the tightest bound).
pub fn evaluate(results: &[Measurement], scale: Scale, mode: Mode) -> (Vec<Row>, Vec<Measurement>) {
    // id -> (the measurement that gates, every value of the id in input order)
    let mut by_id: BTreeMap<String, (Measurement, Vec<f64>)> = BTreeMap::new();
    // Gate G6-1: `t3_one_file_main` pairs with the `main_tax` of its own results file (§1.4: "measured in the same
    // run"), not with whichever tax a merged report keeps. source → largest main tax of that file; every T3 value.
    let mut tax_of: BTreeMap<u32, f64> = BTreeMap::new();
    let mut t3_main: Vec<Measurement> = Vec::new();
    for m in results {
        let id = canonical_id(&m.id, &m.note);
        let mut m = m.clone();
        if id != m.id {
            m.note = format!("{} (as `{}`)", m.note, m.id);
            m.id = id.clone();
        }
        if id == "main_tax" && m.value.is_finite() {
            let t = tax_of.entry(m.source).or_insert(m.value);
            *t = t.max(m.value);
        }
        if id == "t3_one_file_main" {
            t3_main.push(m.clone());
        }
        let value = m.value;
        match by_id.get_mut(&id) {
            None => {
                by_id.insert(id, (m, vec![value]));
            }
            Some((old, values)) => {
                values.push(value);
                // Lower bounds: the largest is the best bound; upper bounds: the smallest; exact: the worst (largest).
                // NaN never replaces a number, a number always replaces NaN.
                let replace = if id.ends_with(":upper") {
                    value < old.value || (old.value.is_nan() && !value.is_nan())
                } else {
                    value > old.value || (old.value.is_nan() && !value.is_nan())
                };
                if replace {
                    *old = m;
                }
            }
        }
    }
    let by_id: BTreeMap<String, Measurement> = by_id
        .into_iter()
        .map(|(id, (mut m, values))| {
            if values.len() > 1 && !id.ends_with(":bound") && !id.ends_with(":upper") {
                let list: Vec<String> = values.iter().map(|v| fmt_num(*v)).collect();
                m.note = format!("{} [worst of {} values: {}]", m.note, values.len(), list.join(", "));
            }
            (id, m)
        })
        .collect();
    let quiet = quiet_state(results);
    let loaded = matches!(quiet, Quiet::No(..));
    let mut rows = Vec::new();
    let mut used = BTreeSet::new();
    let tax_guard = BUDGETS.iter().find(|b| b.id == "main_tax").and_then(|b| b.limit(scale, mode));
    for bud in BUDGETS {
        let mut limit = bud.limit(scale, mode);
        let mut limit_note = None;
        let mut gating = None;
        if bud.id == "t3_one_file_main"
            && let Some(base) = limit
        {
            let (m, l, how) = t3_main_gate(base, &t3_main, &tax_of, tax_guard);
            limit = Some(l);
            limit_note = Some(how);
            gating = m;
        }
        let bound_id = format!("{}:bound", bud.id);
        let upper_id = format!("{}:upper", bud.id);
        let get = |k: &str| by_id.get(k).cloned();
        let exact = match (gating, get(bud.id)) {
            // The value with the least margin against its own run's limit gates; the note keeps every value.
            (Some(mut g), Some(all)) => {
                if let Some(i) = all.note.find(" [worst of ") {
                    g.note = format!("{}{}", g.note, all.note.get(i..).unwrap_or(""));
                }
                Some(g)
            }
            (_, all) => all,
        };
        let (bound, upper) = (get(&bound_id), get(&upper_id));
        for (k, m) in [(bud.id.to_string(), &exact), (bound_id, &bound), (upper_id, &upper)] {
            if m.is_some() {
                used.insert(k);
            }
        }
        let (measured, mut status) = match (exact, bound, upper, limit) {
            (Some(m), _, _, Some(l)) => {
                let st = if m.value <= l { Status::Pass } else { Status::Miss };
                (Some(m), st)
            }
            // A lower bound over budget is a definite miss; an upper bound within budget a definite pass.
            (None, Some(lo), up, Some(l)) => match up {
                Some(u) if u.value <= l => (Some(u), Status::Pass),
                _ if lo.value > l => (Some(lo), Status::Miss),
                _ => (Some(lo), Status::BoundOk),
            },
            (None, None, Some(u), Some(l)) => {
                let st = if u.value <= l { Status::Pass } else { Status::UpperOver };
                (Some(u), st)
            }
            (None, None, None, Some(_)) => (None, Status::Pending),
            (m, lo, up, None) => match m.or(lo).or(up) {
                Some(m) => (Some(m), Status::Info),
                None => (None, Status::Pending),
            },
        };
        if status == Status::Miss && loaded && bud.kind == AcceptKind::Ref && mode == Mode::Ref {
            status = Status::Loaded;
        }
        let measured = match (measured, limit_note) {
            (Some(mut m), Some(how)) => {
                m.note = format!("{} [{how}]", m.note);
                Some(m)
            }
            (m, _) => m,
        };
        rows.push(Row { budget: *bud, limit, measured, status });
    }
    let extra = by_id.into_values().filter(|m| !used.contains(&m.id)).collect();
    (rows, extra)
}

pub(crate) fn fmt_num(v: f64) -> String {
    if v == 0.0 || v.abs() >= 100.0 {
        format!("{v:.0}")
    } else if v.abs() >= 1.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.3}")
    }
}

fn quiet_line(results_quiet: &Quiet) -> String {
    match results_quiet {
        Quiet::Yes(l) => {
            format!("quiet machine (rule 1): yes, 1-minute load {l:.2} at the start, no busy Bazel server")
        }
        Quiet::No(l, busy) => format!(
            "quiet machine (rule 1): NO (1-minute load {l:.2}, {busy} busy Bazel server(s)): Ref misses are LOADED (not \
             counted; re-run on a quiet machine)"
        ),
        Quiet::Unknown => "quiet machine (rule 1): not recorded (`bench quiet` did not run)".to_string(),
    }
}

/// Plain-text table (stdout) and Markdown (report file).
pub fn render(rows: &[Row], extra: &[Measurement], scale: Scale, mode: Mode, markdown: bool) -> String {
    render_with(rows, extra, scale, mode, markdown, &Quiet::Unknown)
}

/// [`render`] with the quiet-machine state of the run.
pub fn render_with(
    rows: &[Row],
    extra: &[Measurement],
    scale: Scale,
    mode: Mode,
    markdown: bool,
    quiet: &Quiet,
) -> String {
    let mut s = String::new();
    let mode_s = if mode == Mode::Ci { "ci (3x budget)" } else { "ref (1x budget)" };
    let rule2 = if rss_factor() > 1.0 {
        "memory rows: physical footprint; RSS rows at 1.25x (rule 2)"
    } else {
        "memory rows: RSS (rule 2, Linux)"
    };
    if markdown {
        let _ = writeln!(s, "Budgets: §1.4 v3.2. Mode {mode_s}; {rule2}; {}.\n", quiet_line(quiet));
        let _ = writeln!(s, "| Metric | Kind | Bound | Budget ({}) | Measured | Status | Note |", scale.name());
        let _ = writeln!(s, "|---|---|---|---|---|---|---|");
    } else {
        let _ = writeln!(s, "perf-daemon: scale {}, mode {mode_s}, budgets §1.4 v3.2; {rule2}", scale.name());
        let _ = writeln!(s, "{}", quiet_line(quiet));
        let _ = writeln!(
            s,
            "{:<26} {:<4} {:<5} {:>12} {:>13} {:<8} what",
            "metric", "kind", "bound", "budget", "measured", "status"
        );
    }
    for r in rows {
        let unit = r.budget.unit;
        let lim = r.limit.map_or("-".to_string(), |l| format!("{} {unit}", fmt_num(l)));
        let (val, note) = match &r.measured {
            Some(m) => {
                let pre = if m.id.ends_with(":bound") {
                    ">= "
                } else if m.id.ends_with(":upper") {
                    "<= "
                } else {
                    ""
                };
                (format!("{pre}{} {}", fmt_num(m.value), m.unit), m.note.clone())
            }
            None => ("-".to_string(), format!("not measured (owner {})", r.budget.owner)),
        };
        if markdown {
            let _ = writeln!(
                s,
                "| `{}` {} | {} | {} | {lim} | {val} | {} | {} |",
                r.budget.id,
                r.budget.metric,
                r.budget.kind.as_str(),
                r.budget.bound.as_str(),
                r.status.as_str(),
                note.replace('|', "/")
            );
        } else {
            let _ = writeln!(
                s,
                "{:<26} {:<4} {:<5} {:>12} {:>13} {:<8} {} {}",
                r.budget.id,
                r.budget.kind.as_str(),
                r.budget.bound.as_str(),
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
        "{}summary: {} pass, {} miss, {} loaded, {} bound-ok, {} ub-over, {} info, {} pending",
        if markdown { "\n" } else { "" },
        count(Status::Pass),
        count(Status::Miss),
        count(Status::Loaded),
        count(Status::BoundOk),
        count(Status::UpperOver),
        count(Status::Info),
        count(Status::Pending)
    );
    s
}

/// Exit code of `bench report`: 1 on a miss; with `strict` also on rows without a verdict and, in `ref` mode, when
/// the quiet-machine check was not recorded.
pub fn report_exit(rows: &[Row], quiet: &Quiet, mode: Mode, strict: bool) -> i32 {
    let miss = rows.iter().any(|r| r.status == Status::Miss);
    let undecided = rows.iter().any(|r| r.status.undecided());
    let no_quiet = mode == Mode::Ref && *quiet == Quiet::Unknown;
    i32::from(miss || (strict && (undecided || no_quiet)))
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

/// RSS (KiB) of one process (not its children), if it exists: `ri_resident_size` from [`proc_rusage`] on macOS,
/// else `ps`.
pub fn pid_rss_kib(pid: u32) -> Option<u64> {
    if let Some(r) = proc_rusage(pid) {
        return r.map(|r| r.resident / 1024);
    }
    let out = Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).stderr(Stdio::null()).output().ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// `proc_pid_rusage(RUSAGE_INFO_V4)` of one process (macOS), bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcRusage {
    /// `ri_phys_footprint` (§1.4 rule 2).
    pub footprint: u64,
    /// `ri_lifetime_max_phys_footprint`.
    pub footprint_peak: u64,
    /// `ri_resident_size` (RSS).
    pub resident: u64,
}

/// The reader behind [`proc_rusage`]: one long-lived `python3 -I -S` that calls `proc_pid_rusage` through `ctypes`
/// for every pid it reads on stdin and prints `footprint lifetime_peak resident` (or `-`). daemon-e2e may not use
/// `unsafe` (check.sh policy) or new crates; `proc_pid_rusage` is a plain syscall on a same-user pid, so unlike the
/// `footprint` tool (which inspects the target's VM map and blocked system-wide for > 20 min in gate round 4, G4-4)
/// it cannot hang on a busy machine. Same fields and flavor as the daemon's own `memory:` lines.
const RUSAGE_PY: &str = r#"import ctypes, sys
lib = ctypes.CDLL("/usr/lib/libproc.dylib")
F = ("user_time system_time pkg_idle_wkups interrupt_wkups pageins wired_size resident_size phys_footprint "
     "proc_start_abstime proc_exit_abstime child_user_time child_system_time child_pkg_idle_wkups "
     "child_interrupt_wkups child_pageins child_elapsed_abstime diskio_bytesread diskio_byteswritten "
     "cpu_time_qos_default cpu_time_qos_maintenance cpu_time_qos_background cpu_time_qos_utility "
     "cpu_time_qos_legacy cpu_time_qos_user_initiated cpu_time_qos_user_interactive billed_system_time "
     "serviced_system_time logical_writes lifetime_max_phys_footprint instructions cycles billed_energy "
     "serviced_energy interval_max_phys_footprint runnable_time").split()
class RU(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [(n, ctypes.c_uint64) for n in F] + [("pad", ctypes.c_uint64 * 16)]
for line in sys.stdin:
    r = RU()
    try:
        pid = int(line)
    except ValueError:
        pid = 0
    if pid > 0 and lib.proc_pid_rusage(pid, 4, ctypes.byref(r)) == 0:
        print(r.phys_footprint, r.lifetime_max_phys_footprint, r.resident_size, flush=True)
    else:
        print("-", flush=True)
"#;

/// The running reader of [`RUSAGE_PY`].
struct RusageReader {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
}

impl RusageReader {
    fn start() -> Option<RusageReader> {
        // The system Python of the Command Line Tools (cargo's linker needs them on macOS); `GD_BENCH_PYTHON`
        // overrides it.
        let py = std::env::var("GD_BENCH_PYTHON").unwrap_or_else(|_| {
            if Path::new("/usr/bin/python3").exists() { "/usr/bin/python3".into() } else { "python3".into() }
        });
        let mut child = Command::new(py)
            .args(["-I", "-S", "-c", RUSAGE_PY])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("bench-rusage".into())
            .spawn(move || {
                for l in BufReader::new(stdout).lines() {
                    let Ok(l) = l else { break };
                    if tx.send(l).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(RusageReader { child, stdin, lines })
    }

    /// `Err(())`: the reader is gone or did not answer in time (it is killed; the caller drops it).
    fn query(&mut self, pid: u32) -> Result<Option<ProcRusage>, ()> {
        writeln!(self.stdin, "{pid}").map_err(|_| ())?;
        self.stdin.flush().map_err(|_| ())?;
        match self.lines.recv_timeout(RUSAGE_TIMEOUT) {
            Ok(l) => Ok(parse_rusage_line(&l)),
            Err(_) => {
                let _ = self.child.kill();
                let _ = self.child.wait();
                Err(())
            }
        }
    }
}

/// Longest wait for one [`proc_rusage`] answer (the first one includes the interpreter start, ≈ 50 ms).
const RUSAGE_TIMEOUT: Duration = Duration::from_secs(5);

/// The shared reader; `Err(())` once it could not be started or stopped answering (no retry: the `footprint` tool
/// and then RSS take over, labelled).
static RUSAGE: std::sync::Mutex<Option<Result<RusageReader, ()>>> = std::sync::Mutex::new(None);

/// One reader answer: `footprint lifetime_peak resident` (bytes), or `-` (no such process / not permitted).
pub fn parse_rusage_line(l: &str) -> Option<ProcRusage> {
    let mut w = l.split_whitespace().map(|v| v.parse::<u64>().ok());
    let (Some(Some(footprint)), Some(Some(peak)), Some(Some(resident))) = (w.next(), w.next(), w.next()) else {
        return None;
    };
    (footprint > 0).then_some(ProcRusage { footprint, footprint_peak: peak.max(footprint), resident })
}

/// `proc_pid_rusage(RUSAGE_INFO_V4)` of `pid` on macOS ([`RUSAGE_PY`]): `None` = no reader (other systems, or it
/// failed), `Some(None)` = the reader answered that `pid` cannot be read (gone).
pub fn proc_rusage(pid: u32) -> Option<Option<ProcRusage>> {
    if !cfg!(target_os = "macos") || pid == 0 {
        return None;
    }
    let mut g = RUSAGE.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        *g = Some(RusageReader::start().ok_or(()));
    }
    let r = match g.as_mut() {
        Some(Ok(reader)) => reader.query(pid),
        _ => return None,
    };
    match r {
        Ok(v) => Some(v),
        Err(()) => {
            *g = Some(Err(()));
            eprintln!("bench: the proc_pid_rusage reader stopped answering; memory falls back to `footprint`/RSS");
            None
        }
    }
}

/// The macOS physical footprint of one process, `(current, lifetime peak)` in bytes (§1.4 rule 2:
/// `ri_phys_footprint` / `ri_lifetime_max_phys_footprint`): [`proc_rusage`], else the `footprint` tool. `None` on
/// other systems or when both fail.
pub fn footprint_bytes(pid: u32) -> Option<(u64, u64)> {
    if let Some(r) = proc_rusage(pid) {
        return r.map(|r| (r.footprint, r.footprint_peak));
    }
    if !cfg!(target_os = "macos") || FOOTPRINT_HUNG.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let mut cmd = Command::new("footprint");
    cmd.args(["--noCategories", "-f", "bytes", &pid.to_string()]);
    match output_within(cmd, FOOTPRINT_TIMEOUT) {
        Ok(out) => parse_footprint(&out),
        Err(true) => {
            // Seen on the reference machine under load 30–130: `footprint` (and `top`, `sample`) blocked for
            // > 20 min system-wide, and the sampler of `bench rpc` with it. Stop asking for the rest of the run.
            if !FOOTPRINT_HUNG.swap(true, std::sync::atomic::Ordering::Relaxed) {
                eprintln!(
                    "bench: `footprint` did not answer within {} s; memory rows use RSS (labelled) for the rest \
                     of this run",
                    FOOTPRINT_TIMEOUT.as_secs()
                );
            }
            None
        }
        Err(false) => None,
    }
}

/// Longest wait for one `footprint` call.
const FOOTPRINT_TIMEOUT: Duration = Duration::from_secs(5);

/// Set once a `footprint` call timed out ([`footprint_bytes`]).
static FOOTPRINT_HUNG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Stdout of `cmd` if it exits within `timeout`; `Err(true)` on a timeout (the child is killed and not waited for:
/// a process blocked in the kernel may not die at once), `Err(false)` when it cannot be started.
pub fn output_within(mut cmd: Command, timeout: Duration) -> Result<String, bool> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|_| false)?;
    let t = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if t.elapsed() < timeout => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                return Err(true);
            }
        }
    }
    let mut out = String::new();
    if let Some(mut so) = child.stdout.take() {
        let _ = so.read_to_string(&mut out);
    }
    Ok(out)
}

/// Parses `footprint --noCategories -f bytes` output (`phys_footprint: N B`, `phys_footprint_peak: N B`).
pub fn parse_footprint(s: &str) -> Option<(u64, u64)> {
    let field = |k: &str| {
        s.lines().find_map(|l| l.trim().strip_prefix(k)).and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
    };
    let cur = field("phys_footprint:")?;
    Some((cur, field("phys_footprint_peak:").unwrap_or(cur).max(cur)))
}

/// The memory figure §1.4 budgets apply to (rule 2): the physical footprint on macOS, RSS elsewhere. `(bytes,
/// lifetime peak bytes if known, "footprint" | "RSS")`.
pub fn budget_memory(pid: u32) -> Option<(u64, Option<u64>, &'static str)> {
    match footprint_bytes(pid) {
        Some((cur, peak)) => Some((cur, Some(peak), "footprint")),
        None => pid_rss_kib(pid).map(|k| (k * 1024, None, "RSS")),
    }
}

/// The 1-minute load average (`sysctl vm.loadavg` on macOS, `/proc/loadavg` on Linux).
pub fn load_avg_1m() -> Option<f64> {
    let text = if cfg!(target_os = "macos") {
        let out = Command::new("sysctl").args(["-n", "vm.loadavg"]).stderr(Stdio::null()).output().ok()?;
        String::from_utf8_lossy(&out.stdout).into_owned()
    } else {
        fs::read_to_string("/proc/loadavg").ok()?
    };
    parse_load_avg(&text)
}

/// First number of `{ 1.77 1.90 2.00 }` (macOS) or `1.77 1.90 2.00 1/123 456` (Linux).
pub fn parse_load_avg(s: &str) -> Option<f64> {
    s.split(|c: char| c.is_whitespace() || c == '{' || c == '}').find(|w| !w.is_empty())?.parse().ok()
}

/// Bazel server JVMs (`… -jar …/A-server.jar …`) with their `%cpu`: `(pid, %cpu)`.
pub fn bazel_servers() -> Vec<(u32, f64)> {
    let Ok(out) = Command::new("ps").args(["-A", "-o", "pid=,%cpu=,command="]).stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    parse_bazel_servers(&String::from_utf8_lossy(&out.stdout))
}

/// Parses `ps -A -o pid=,%cpu=,command=` for Bazel servers.
pub fn parse_bazel_servers(ps: &str) -> Vec<(u32, f64)> {
    ps.lines()
        .filter(|l| l.contains("A-server.jar"))
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.parse().ok()?, it.next()?.replace(',', ".").parse().ok()?))
        })
        .collect()
}

/// A Bazel server using at least this much CPU counts as busy (rule 1: "no other Bazel server busy").
pub const BAZEL_BUSY_CPU: f64 = 5.0;

/// The quiet-machine measurements of rule 1: `load_avg_1m` and `bazel_busy_servers`.
pub fn quiet_measurements(scale: &str) -> Vec<Measurement> {
    let servers = bazel_servers();
    let busy: Vec<String> =
        servers.iter().filter(|(_, c)| *c >= BAZEL_BUSY_CPU).map(|(p, c)| format!("pid {p} {c:.0} %")).collect();
    let mut v = Vec::new();
    if let Some(l) = load_avg_1m() {
        v.push(Measurement::new(
            "load_avg_1m",
            scale,
            l,
            "load",
            &format!("at the start of the run; rule 1 needs <= {QUIET_LOAD}"),
        ));
    }
    v.push(Measurement::new(
        "bazel_busy_servers",
        scale,
        busy.len() as f64,
        "count",
        &format!("{} Bazel server(s) running, busy (>= {BAZEL_BUSY_CPU} % CPU): {busy:?}", servers.len()),
    ));
    v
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

/// T1 query output format (§5.4.2; the daemon reads `streamed_proto`, WP29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum T1Format {
    /// `--output=streamed_proto` (the gated rows).
    Proto,
    /// `--output=streamed_jsonproto`.
    Json,
}

impl T1Format {
    fn flag(self) -> &'static str {
        match self {
            T1Format::Proto => "--output=streamed_proto",
            T1Format::Json => "--output=streamed_jsonproto",
        }
    }

    fn name(self) -> &'static str {
        match self {
            T1Format::Proto => "streamed_proto",
            T1Format::Json => "streamed_jsonproto",
        }
    }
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
    /// T1 output format.
    pub format: T1Format,
    /// `--watchfs` on every main-lane command (§17.4 mitigation, INFO): probes and T1 shards agree, so Bazel does not
    /// re-scan between them.
    pub watchfs: bool,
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

    /// Command options every command on a lane gets.
    fn common(&self, lane: Lane) -> Vec<String> {
        if lane == Lane::Main && self.watchfs { vec!["--watchfs".into()] } else { Vec::new() }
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
            self.format.flag().into(),
            format!("--proto:output_rule_attrs={INDEX_ATTRS}"),
            "--proto:default_values=false".into(),
            "--noproto:rule_inputs_and_outputs".into(),
        ];
        if lane == Lane::Qob {
            v.extend(QOB_ONLY_FLAGS.iter().map(|s| (*s).to_string()));
        }
        v.extend(self.common(lane));
        v
    }

    /// The one-package probe argv (R-3) on the main server.
    pub fn probe_args(&self, pkg: &str) -> Vec<String> {
        let mut v = vec!["query".to_string(), format!("//{pkg}:all"), "--output=label".into()];
        v.extend(self.common(Lane::Main));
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

    /// Runs one command with its stdout piped into `decoder` (`gd-bazel-cli/examples/t1_sink`, the daemon's
    /// decoder), which decodes while Bazel streams: `(seconds, exit, decoder statistics)`.
    pub fn run_decoded(&self, lane: Lane, args: &[String], decoder: &Path) -> Result<(f64, i32, Decoded), String> {
        let t = Instant::now();
        let mut child = self
            .command(lane, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{}: {e}", self.bazel.display()))?;
        let out = child.stdout.take().ok_or("no stdout pipe")?;
        let fmt = if self.format == T1Format::Proto { "proto" } else { "json" };
        let mut dec_cmd = Command::new(decoder);
        dec_cmd.arg(fmt);
        if self.format == T1Format::Proto {
            dec_cmd.arg("--items");
        }
        let sink = dec_cmd.stdin(Stdio::from(out)).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn();
        let sink = match sink {
            Ok(s) => s,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{}: {e}", decoder.display()));
            }
        };
        let dec_out = sink.wait_with_output().map_err(|e| e.to_string())?;
        let status = child.wait().map_err(|e| e.to_string())?;
        let decoded = parse_decoded(&String::from_utf8_lossy(&dec_out.stdout))
            .ok_or_else(|| format!("{}: no statistics line (exit {:?})", decoder.display(), dec_out.status.code()))?;
        Ok((t.elapsed().as_secs_f64(), status.code().unwrap_or(-1), decoded))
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

/// Statistics of one decoded shard (the JSON line of `t1_sink`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Decoded {
    /// Bytes read.
    pub bytes: u64,
    /// Targets decoded.
    pub targets: u64,
    /// Invalid records.
    pub invalid: u64,
    /// Time inside the decoder (ms).
    pub decode_ms: f64,
    /// CPU time of the decoder process (ms; reading the pipe included), when it reports it.
    pub cpu_ms: Option<f64>,
}

impl Decoded {
    fn add(&mut self, o: &Decoded) {
        self.bytes += o.bytes;
        self.targets += o.targets;
        self.invalid += o.invalid;
        self.decode_ms += o.decode_ms;
        self.cpu_ms = match (self.cpu_ms, o.cpu_ms) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
    }

    /// The decoding CPU of the row (seconds): the decoder process's CPU time, else the time inside the decoder (a
    /// single-threaded CPU-bound loop: an upper bound of its CPU time).
    pub fn cpu_s(&self) -> f64 {
        self.cpu_ms.unwrap_or(self.decode_ms) / 1000.0
    }
}

/// Parses the statistics line of `t1_sink`.
pub fn parse_decoded(stdout: &str) -> Option<Decoded> {
    let v: serde_json::Value = stdout.lines().rev().find_map(|l| serde_json::from_str(l.trim()).ok())?;
    let u = |k: &str| v.get(k).and_then(serde_json::Value::as_u64).unwrap_or(0);
    Some(Decoded {
        bytes: u("bytes"),
        targets: u("targets"),
        invalid: u("invalid"),
        decode_ms: v.get("decode_ms").and_then(serde_json::Value::as_f64)?,
        cpu_ms: v.get("cpu_ms").and_then(serde_json::Value::as_f64),
    })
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

pub(crate) fn median(v: &mut [f64]) -> f64 {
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
    let args = setup.probe_args(pkg);
    for _ in 0..PROBE_WARMUP {
        setup.run(Lane::Main, &args)?;
    }
    let mut v = Vec::new();
    for _ in 0..runs.max(1) {
        v.push(setup.run(Lane::Main, &args)?.0);
    }
    Ok(median(&mut v))
}

/// One pass over all shards.
#[derive(Debug, Clone, Default)]
struct ShardRun {
    secs: f64,
    bytes: u64,
    worst_exit: i32,
    decoded: Option<Decoded>,
}

/// Runs every shard on a lane (decoding the output with `decoder` when given).
fn run_shards(setup: &BazelSetup, lane: Lane, shards: &[PathBuf], decoder: Option<&Path>) -> Result<ShardRun, String> {
    let mut r = ShardRun::default();
    for q in shards {
        let args = setup.t1_args(lane, q);
        let (s, exit, b) = match decoder {
            Some(d) => {
                let (s, exit, dec) = setup.run_decoded(lane, &args, d)?;
                r.decoded.get_or_insert_with(|| Decoded { cpu_ms: Some(0.0), ..Default::default() }).add(&dec);
                (s, exit, dec.bytes)
            }
            None => setup.run(lane, &args)?,
        };
        if exit != 0 && exit != 3 {
            return Err(format!("{}: bazel query exited {exit}", q.display()));
        }
        r.secs += s;
        r.bytes += b;
        r.worst_exit = r.worst_exit.max(exit);
    }
    Ok(r)
}

/// The R-3 method plus the Bazel-side T1 numbers (and, with a decoder, the decoding CPU) for the requested lanes.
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
    decoder: Option<&Path>,
) -> Result<Vec<Measurement>, String> {
    let shards = write_shards(packages, per_shard, &work.join("shards"))?;
    let shutdown = |lane| setup.run(lane, &["shutdown".to_string()]);
    let _ = shutdown(Lane::Main);
    let _ = shutdown(Lane::Qob);
    let mut out = Vec::new();
    // `--watchfs` runs are INFO (§17.4): their main-lane ids get a suffix and never fill a gated row.
    let wf = if setup.watchfs { "_watchfs" } else { "" };
    let note = format!(
        "{} shards of <= {per_shard} packages; {}{}",
        shards.len(),
        setup.format.name(),
        if setup.watchfs { "; --watchfs on main" } else { "" }
    );
    let before = probe(setup, probe_pkg, runs)?;
    // Idle-graph baseline of the main server: the probe before any T1 and, when `qob` ran first, the probe after it
    // (the `qob` lane never loads the main graph, so that probe is still an idle-graph probe on a warmer server).
    let mut idle = before;
    out.push(Measurement::new(
        &format!("bazel_probe_before{wf}_ms"),
        scale,
        before * 1000.0,
        "ms",
        "one-package query, main, idle graph",
    ));
    let mut decodes: Vec<(String, Decoded)> = Vec::new();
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
        let cold = run_shards(setup, *lane, &shards, decoder)?;
        let warm = run_shards(setup, *lane, &shards, decoder)?;
        for (run, r) in [("cold", &cold), ("warm", &warm)] {
            if let Some(d) = r.decoded {
                decodes.push((format!("{lane_name} {run}"), d));
            }
        }
        let heap = setup.heap_mb(*lane).unwrap_or(f64::NAN);
        let after = probe(setup, probe_pkg, runs)?;
        let tax_ms = (after - idle) * 1000.0;
        if *lane == Lane::Qob {
            idle = idle.min(after);
        }
        let lane_note = format!(
            "lane={lane_name}; Bazel only (package list and daemon indexing excluded: a lower bound of the end-to-end \
             row); {note}; exit {}",
            cold.worst_exit.max(warm.worst_exit)
        );
        if *lane == Lane::Qob {
            out.push(Measurement::new("t1_full_qob_cold:bound", scale, cold.secs, "s", &lane_note));
            out.push(Measurement::new("t1_full_qob_warm:bound", scale, warm.secs, "s", &lane_note));
            out.push(Measurement::new(
                &format!("main_tax_qob{wf}"),
                scale,
                tax_ms,
                "ms",
                "R-3: main probe after a full T1 in qob minus the idle baseline",
            ));
        } else {
            out.push(Measurement::new(
                &format!("t1_full_main{wf}:bound"),
                scale,
                cold.secs.max(warm.secs),
                "s",
                &format!("{lane_note}; the slower of cold {:.1} s / warm {:.1} s", cold.secs, warm.secs),
            ));
            out.push(Measurement::new(
                &format!("main_tax{wf}"),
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
        let lw = if *lane == Lane::Main { wf } else { "" };
        out.push(Measurement::new(&format!("t1_bazel_{lane_name}{lw}_cold"), scale, cold.secs, "s", &lane_note));
        out.push(Measurement::new(&format!("t1_bazel_{lane_name}{lw}_warm"), scale, warm.secs, "s", &lane_note));
        out.push(Measurement::new(
            &format!("bazel_heap_{lane_name}{lw}_mb"),
            scale,
            heap,
            "MB",
            "used-heap-size-after-gc after T1",
        ));
        out.push(Measurement::new(
            "t1_query_bytes",
            scale,
            cold.bytes as f64 / 1e6,
            "MB",
            &format!("{} output of a full T1", setup.format.name()),
        ));
        out.push(Measurement::new(
            &format!("bazel_probe_after_{lane_name}{lw}_ms"),
            scale,
            after * 1000.0,
            "ms",
            "one-package query on main",
        ));
    }
    if let Some((worst_run, worst)) = decodes.iter().max_by(|a, b| a.1.cpu_s().total_cmp(&b.1.cpu_s())) {
        let all: Vec<String> = decodes
            .iter()
            .map(|(r, d)| format!("{r} {:.2} s cpu / {:.2} s in decoder", d.cpu_s(), d.decode_ms / 1000.0))
            .collect();
        let id = if setup.format == T1Format::Proto { "t1_decode_cpu" } else { "t1_decode_cpu_json" };
        out.push(Measurement::new(
            id,
            scale,
            worst.cpu_s(),
            "s",
            &format!(
                "{}: the daemon's decoder (`StreamedProtoReader::feed`, owned targets) over all shards while Bazel \
                 streams; worst of {} runs ({worst_run}); {} targets, {} invalid, {:.0} MB; {}; runs: [{}]",
                setup.format.name(),
                decodes.len(),
                worst.targets,
                worst.invalid,
                worst.bytes as f64 / 1e6,
                if worst.cpu_ms.is_some() { "decoder process CPU" } else { "time inside the decoder" },
                all.join("; ")
            ),
        ));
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

/// The bench's `root.open`: trusted, every grant, and `largeRepoTargets` = [`BENCH_LARGE_REPO_TARGETS`]. Both are
/// needed for a real T2: without `project.write` the daemon's sync is query-only (§4.2.3: "Full Bazel sync needs
/// write access"); with the default `largeRepoTargets` (100 000) the whole-workspace scope of R100k (closure
/// ≈ 101 840, the §1.4 "T2 full-scope sync of R100k" row) ends as `TooLarge`. Without them `bench rpc --load-sync`
/// measured the editor-under-load window around a sync that ran no aspect build (found while wiring `bench jobs`,
/// gate G4-7). At R1M the scope comes from the workspace's `.bazelproject`.
pub fn bench_root_open(root: &str) -> gd_proto::RootOpen {
    let mut o = gd_proto::RootOpen {
        root: root.into(),
        trusted: true,
        grants: gd_proto::Grants { bazel: true, bazelisk: true, project_write: true, run_output: true },
        ..Default::default()
    };
    o.settings.large_repo_targets = BENCH_LARGE_REPO_TARGETS;
    o
}

/// `largeRepoTargets` of the bench's root (see [`bench_root_open`]).
pub const BENCH_LARGE_REPO_TARGETS: u64 = 150_000;

/// Opens the root and waits (polling `index.stats`) until a full T1 is complete.
pub fn wait_ready(c: &mut dyn RpcClient, root: &str, timeout: Duration) -> Result<serde_json::Value, String> {
    let open = bench_root_open(root);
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

/// §1.4 "index open after restart" in a daemon that has not opened the root yet (the indexer opens the store on the
/// first `root.open` of its workspace): `root.open` sent → the first `target.search` that returns hits with
/// `index.stats.t1_complete` (polled every 2 ms). Client side, so an upper bound of the daemon's open; the T0 walk
/// and reconciliation run after it in the background and are not part of it.
pub fn index_open(
    c: &mut dyn RpcClient,
    root: &str,
    corpus: &Corpus,
    scale: &str,
    timeout: Duration,
) -> Result<Measurement, String> {
    let open = bench_root_open(root);
    let word = corpus.labels.first().and_then(|l| l.rsplit(':').next()).unwrap_or("a").to_string();
    let search = to_json(&methods::SearchParams {
        query: word.clone(),
        page: gd_proto::PageReq { cursor: None, limit: 10 },
        ..Default::default()
    });
    let t = Instant::now();
    let r = c.call(methods::RootOpenM::NAME, &to_json(&open), 0)?;
    if let Some((code, msg)) = r.error {
        return Err(format!("root.open: {code}: {msg}"));
    }
    let root_open_ms = t.elapsed().as_secs_f64() * 1e3;
    let mut polls = 0u32;
    loop {
        polls += 1;
        let st = c.call(methods::IndexStatsM::NAME, &serde_json::json!({}), 0)?;
        let complete = st.result.as_ref().and_then(|s| s.get("t1_complete")).and_then(|v| v.as_bool()) == Some(true);
        if complete {
            let hits = c.call(methods::TargetSearch::NAME, &search, 0)?;
            let n = hits.result.as_ref().and_then(|r| r.get("items")).and_then(|i| i.as_array()).map_or(0, Vec::len);
            if n > 0 {
                let s = t.elapsed().as_secs_f64();
                return Ok(Measurement::new(
                    "index_open",
                    scale,
                    s,
                    "s",
                    &format!(
                        "fresh daemon, first root.open of the workspace -> index.stats t1_complete and target.search \
                         {word:?} answered with {n} hits (client side; root.open replied after {} ms; {polls} polls)",
                        fmt_num(root_open_ms)
                    ),
                ));
            }
        }
        if t.elapsed() > timeout {
            return Err(format!("the index was not served within {} s of root.open", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(2));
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
                // As the plugin's providers send it (and the WP31 scale probe): owners plus executables.
                let p = methods::OwnersParams { paths: vec![f.clone()], executables: true };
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

/// The daemon-side latency of call class `class` since the daemon started (`status.daemon.latency`, §1.4: dispatch
/// → reply written); `None` when the class has no requests yet or the daemon predates the field.
pub fn daemon_latency(c: &mut dyn RpcClient, class: &str) -> Result<Option<gd_proto::ClassLatency>, String> {
    let r = c.call(methods::Status::NAME, &to_json(&methods::RootRef { root: String::new() }), 0)?;
    if let Some((code, msg)) = r.error {
        return Err(format!("status: {code}: {msg}"));
    }
    let Some(lat) = r.result.as_ref().and_then(|s| s.pointer("/daemon/latency")).filter(|l| !l.is_null()) else {
        return Ok(None);
    };
    let all: Vec<gd_proto::ClassLatency> =
        serde_json::from_value(lat.clone()).map_err(|e| format!("status.daemon.latency: {e}"))?;
    Ok(all.into_iter().find(|l| l.class == class))
}

/// A window between two `status.daemon.latency` readings of one class.
#[derive(Debug, Clone, PartialEq)]
pub struct LatencyWindow {
    /// Requests answered in the window.
    pub count: u64,
    /// Median (bucket upper bound, µs).
    pub p50_us: u32,
    /// 99th percentile (bucket upper bound, µs; the largest value since start when it falls in the overflow bucket).
    pub p99_us: u32,
    /// Requests over 3 ms (exact: 3 ms is a bucket bound).
    pub over_3ms: u64,
    /// Requests over 5 ms (exact).
    pub over_5ms: u64,
    /// Stage p99/max since start (µs): `run` (handler), `queue`, `write`.
    pub stages: String,
}

/// The window `after − before` (`before = None`: since start).
pub fn latency_window(before: Option<&gd_proto::ClassLatency>, after: &gd_proto::ClassLatency) -> LatencyWindow {
    let w = gd_proto::latency_diff(&after.buckets, before.map_or(&[][..], |b| &b.buckets[..]));
    let over = |bound: u32| -> u64 {
        w.iter().skip(gd_proto::LATENCY_BOUNDS_US.partition_point(|&x| x <= bound)).sum::<u64>()
    };
    let p99 = gd_proto::latency_percentile_us(&w, 99.0);
    LatencyWindow {
        count: w.iter().sum(),
        p50_us: gd_proto::latency_percentile_us(&w, 50.0),
        p99_us: if p99 == u32::MAX { after.max_us } else { p99 },
        over_3ms: over(3_000),
        over_5ms: over(5_000),
        stages: format!(
            "since start: max {} us; stage p99/max us: run {}/{}, queue {}/{}, write {}/{}",
            after.max_us,
            after.run_p99_us,
            after.run_max_us,
            after.queue_p99_us,
            after.queue_max_us,
            after.write_p99_us,
            after.write_max_us
        ),
    }
}

/// The §1.4 editor-under-load row from a daemon-side window (`editor_under_load_p99`, exact: the row is defined
/// daemon-side) and its exact counts over 3 / 5 ms (INFO). Nothing for an empty window.
pub fn editor_window_measurements(w: &LatencyWindow, scale: &str, what: &str) -> Vec<Measurement> {
    if w.count == 0 {
        return Vec::new();
    }
    let note = format!(
        "{what}; {} editor-class requests, daemon side (status.daemon.latency window, dispatch -> reply written, \
         bucket upper bound), p50 <= {} ms, {} > 3 ms, {} > 5 ms; {}",
        w.count,
        fmt_num(f64::from(w.p50_us) / 1000.0),
        w.over_3ms,
        w.over_5ms,
        w.stages
    );
    vec![
        Measurement::new("editor_under_load_p99", scale, f64::from(w.p99_us) / 1000.0, "ms", &note),
        Measurement::new("editor_under_load_over_3ms", scale, w.over_3ms as f64, "count", &note),
        Measurement::new("editor_under_load_over_5ms", scale, w.over_5ms as f64, "count", &note),
    ]
}

/// Settle period (s) between the end of the last job (or the query suite) and the steady memory sample. §1.4 "memory
/// steady" is the idle daemon (index open, block cache warm, jobs finished). Measured at R1M (footprint every 2 s;
/// `perf_steady_settle_curve` reproduces the curve): a fresh daemon dropped from 176 to 122 MiB within 6 s after its startup job (T0
/// walk + reconciliation) ended and stayed flat for 120 s; gate round 3 saw 169–216 → 146–161 MiB within 90 s after
/// T2 + suite. The long-lived daemon right after its first full T1 stayed flat (390 MiB for 125 s): no settle period
/// hides retained memory, it only keeps the tail of the last job out of the sample (the gate's 10 s did not).
pub const STEADY_SETTLE_S: f64 = 60.0;

/// Waits until the root is idle: `job.list` empty and `status.busy` false (the startup T0 walk and reconciliation
/// are not jobs, `busy` covers them) in two readings 500 ms apart (the walk may not have started at the first one);
/// the seconds it took.
pub fn wait_idle(c: &mut dyn RpcClient, root: &str, timeout: Duration) -> Result<f64, String> {
    let t = Instant::now();
    let mut quiet = 0;
    loop {
        let jobs = c.call(methods::JobList::NAME, &to_json(&methods::JobListParams { root: Some(root.into()) }), 0)?;
        if let Some((code, msg)) = jobs.error {
            return Err(format!("job.list: {code}: {msg}"));
        }
        let st = c.call(methods::Status::NAME, &to_json(&methods::RootRef { root: root.into() }), 0)?;
        let no_jobs = jobs.result.as_ref().and_then(|j| j.as_array()).is_some_and(|a| a.is_empty());
        let busy = st.result.as_ref().and_then(|s| s.get("busy")).and_then(|b| b.as_bool()).unwrap_or(false);
        quiet = if no_jobs && !busy && st.error.is_none() { quiet + 1 } else { 0 };
        if quiet >= 2 {
            return Ok(t.elapsed().as_secs_f64());
        }
        if t.elapsed() > timeout {
            return Err(format!("not idle after {} s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Waits `settle_s` (the process idles, one client stays connected), then samples the steady memory rows and idle
/// CPU over `secs` ([`idle_measurements`]).
pub fn steady_measurements(pid: u32, settle_s: f64, secs: f64, scale: &str, what: &str) -> Vec<Measurement> {
    std::thread::sleep(Duration::from_secs_f64(settle_s.max(0.0)));
    let st = sample_idle(pid, secs, Duration::from_millis(100));
    idle_measurements(
        &st,
        scale,
        &format!("{what}; settled {settle_s} s, then averaged over {secs} s, one idle client"),
    )
}

/// `ensure` timings of [`ensure_times`] (ms).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EnsureTimes {
    /// The first exec of the engine in this run (`print-meta`): pays the macOS code-signature check of a freshly
    /// linked binary and the page-in of its text; not part of the measured starts.
    pub first_exec_ms: f64,
    /// Cold starts: no daemon running, a fresh `$HOME` (empty state directory), `ensure` → socket ready.
    pub cold_ms: Vec<f64>,
    /// `ensure` against the daemon of the preceding cold start.
    pub running_ms: Vec<f64>,
}

fn timed_output(cmd: &mut Command) -> Result<(f64, String), String> {
    let t = Instant::now();
    let o = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().map_err(|e| format!("{cmd:?}: {e}"))?;
    Ok((t.elapsed().as_secs_f64() * 1000.0, String::from_utf8_lossy(&o.stdout).into_owned()))
}

fn pid_alive(pid: u32) -> bool {
    Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// Measures `ensure` (§1.4 "Reconnect after daemon restart": cold start to socket ready ≤ 500 ms, `ensure` against a
/// running daemon ≤ 300 ms, both measured in the launcher). Policy (WP27, gate G3-6): warm file-system cache — the
/// engine is executed once first (`print-meta`), because the first exec of a freshly linked binary pays the macOS
/// code-signature check once per engine update, not per start; then `runs` cold starts, each with no daemon running
/// and a fresh `$HOME` under `homes` (`$XDG_*` removed), each followed by `running` `ensure`s against that daemon,
/// `stop` and a wait for the process to exit. Run it on a quiet machine, before the Bazel benchmarks.
pub fn ensure_times(
    engine: &Path,
    ws: &Path,
    homes: &Path,
    runs: usize,
    running: usize,
) -> Result<EnsureTimes, String> {
    let mut e =
        EnsureTimes { first_exec_ms: timed_output(Command::new(engine).arg("print-meta"))?.0, ..Default::default() };
    let cmd = |home: &Path, verb: &str| {
        let mut c = Command::new(engine);
        c.env("HOME", home)
            .env_remove("XDG_CACHE_HOME")
            .env_remove("XDG_RUNTIME_DIR")
            .arg(verb)
            .arg("--project")
            .arg(ws);
        if verb == "ensure" {
            c.args(["--json", "--deadline-ms", "3000"]);
        }
        c
    };
    let parse = |out: &str| -> serde_json::Value {
        out.lines().rev().find_map(|l| serde_json::from_str(l).ok()).unwrap_or(serde_json::Value::Null)
    };
    for i in 0..runs {
        let home = homes.join(format!("h{i}"));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).map_err(|e| format!("{}: {e}", home.display()))?;
        let (ms, out) = timed_output(&mut cmd(&home, "ensure"))?;
        let v = parse(&out);
        let pid = v.get("pid").and_then(serde_json::Value::as_u64).map(|p| p as u32);
        let result = if v.get("ok") != Some(&serde_json::Value::Bool(true)) {
            Err(format!("cold ensure {i}: {}", out.trim()))
        } else if v.get("started") == Some(&serde_json::Value::Bool(false)) {
            Err(format!("cold ensure {i} found a running daemon: {}", out.trim()))
        } else {
            e.cold_ms.push(ms);
            (0..running).try_for_each(|_| {
                let (ms, out) = timed_output(&mut cmd(&home, "ensure"))?;
                if parse(&out).get("ok") != Some(&serde_json::Value::Bool(true)) {
                    return Err(format!("running ensure {i}: {}", out.trim()));
                }
                e.running_ms.push(ms);
                Ok(())
            })
        };
        // `--force`: the fresh daemon is still running its T0 job, which a plain `stop` refuses (Busy).
        let _ = cmd(&home, "stop").arg("--force").stdout(Stdio::null()).stderr(Stdio::null()).status();
        if let Some(pid) = pid {
            let t = Instant::now();
            while pid_alive(pid) && t.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(20));
            }
            if pid_alive(pid) {
                let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
            }
        }
        let _ = fs::remove_dir_all(&home);
        result?;
    }
    Ok(e)
}

/// `ensure_cold` / `ensure_running` (medians; every value and the worst in the note) and the first exec (INFO).
pub fn ensure_measurements(e: &EnsureTimes, scale: &str) -> Vec<Measurement> {
    let list = |v: &[f64]| v.iter().map(|x| fmt_num(*x)).collect::<Vec<_>>().join(", ");
    let worst = |v: &[f64]| v.iter().copied().fold(f64::NAN, f64::max);
    let mut v = vec![Measurement::new(
        "ensure_first_exec",
        scale,
        e.first_exec_ms,
        "ms",
        "first exec of the engine in this run (`print-meta`; code-signature check + page-in), excluded from ensure_*",
    )];
    for (id, xs, what) in [
        ("ensure_cold", &e.cold_ms, "cold start to socket ready (no daemon, fresh HOME, warm FS cache)"),
        ("ensure_running", &e.running_ms, "ensure against a running daemon"),
    ] {
        if !xs.is_empty() {
            v.push(Measurement::new(
                id,
                scale,
                median(&mut xs.clone()),
                "ms",
                &format!("median of {} runs, worst {} ms: [{}]; {what}", xs.len(), fmt_num(worst(xs)), list(xs)),
            ));
        }
    }
    v
}

/// What [`sample_idle`] saw.
#[derive(Debug, Clone, Default)]
pub struct IdleStats {
    /// Average RSS of the process (KiB).
    pub rss_avg_kib: u64,
    /// Peak RSS (KiB).
    pub rss_peak_kib: u64,
    /// Average of the budget memory figure (footprint on macOS, RSS elsewhere), bytes, and its kind.
    pub mem_avg: Option<(u64, &'static str)>,
    /// CPU % over the window.
    pub cpu_pct: Option<f64>,
}

/// Samples RSS (every `interval`), the budget memory figure (every 500 ms) and CPU of one process for `secs`.
pub fn sample_idle(pid: u32, secs: f64, interval: Duration) -> IdleStats {
    let cpu0 = cpu_seconds(pid);
    let t = Instant::now();
    let (mut sum, mut n, mut peak) = (0u64, 0u64, 0u64);
    let (mut msum, mut mn, mut kind) = (0u64, 0u64, "");
    let mut last_mem = Instant::now() - Duration::from_secs(1);
    while t.elapsed().as_secs_f64() < secs {
        let r = pid_rss_kib(pid).unwrap_or(0);
        sum += r;
        n += 1;
        peak = peak.max(r);
        if last_mem.elapsed() >= Duration::from_millis(500) {
            last_mem = Instant::now();
            if let Some((b, _, k)) = budget_memory(pid) {
                msum += b;
                mn += 1;
                kind = k;
            }
        }
        std::thread::sleep(interval);
    }
    let wall = t.elapsed().as_secs_f64();
    let cpu_pct = match (cpu0, cpu_seconds(pid)) {
        (Some(a), Some(b)) if wall > 0.0 => Some((b - a) / wall * 100.0),
        _ => None,
    };
    IdleStats {
        rss_avg_kib: sum.checked_div(n).unwrap_or(0),
        rss_peak_kib: peak,
        mem_avg: msum.checked_div(mn).filter(|_| mn > 0).map(|b| (b, kind)),
        cpu_pct,
    }
}

/// Peaks seen by a [`Sampler`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Peaks {
    /// Peak RSS of the process (KiB).
    pub rss_kib: u64,
    /// Peak size of the watched directory (bytes).
    pub disk_bytes: u64,
    /// Peak of the budget memory figure (bytes) and its kind (`footprint` on macOS, `RSS` elsewhere). On macOS the
    /// kernel's lifetime peak is used when it rose during the sampled phase (exact); otherwise the sampled maximum.
    pub mem: Option<(u64, &'static str)>,
}

/// Background sampler of one process's RSS and budget memory, and of a directory's size (peaks).
pub struct Sampler {
    stop: std::sync::mpsc::Sender<()>,
    handle: std::thread::JoinHandle<Peaks>,
}

impl Sampler {
    /// Samples `pid` (0 = none) every 100 ms (RSS) / 500 ms (footprint) and `dir` every second until
    /// [`Sampler::stop`].
    pub fn start(pid: u32, dir: Option<PathBuf>) -> Sampler {
        let (stop, rx) = std::sync::mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            let mut p = Peaks::default();
            let lifetime0 = if pid != 0 { budget_memory(pid).and_then(|m| m.1) } else { None };
            let mut n = 0u64;
            let mut mem_max: Option<(u64, &'static str)> = None;
            let sample_mem = |mem_max: &mut Option<(u64, &'static str)>| {
                if let Some((b, _, k)) = budget_memory(pid) {
                    *mem_max = Some((mem_max.map_or(b, |m| m.0.max(b)), k));
                }
            };
            loop {
                if pid != 0 {
                    p.rss_kib = p.rss_kib.max(pid_rss_kib(pid).unwrap_or(0));
                    if n.is_multiple_of(5) {
                        sample_mem(&mut mem_max);
                    }
                }
                if let Some(d) = dir.as_deref().filter(|_| n.is_multiple_of(10)) {
                    p.disk_bytes = p.disk_bytes.max(disk_bytes(d));
                }
                n += 1;
                if rx.recv_timeout(Duration::from_millis(100)).is_ok() {
                    break;
                }
            }
            if pid != 0 {
                sample_mem(&mut mem_max);
                let lifetime1 = budget_memory(pid).and_then(|m| m.1);
                p.mem = match (lifetime0, lifetime1, mem_max) {
                    (Some(a), Some(b), Some((m, k))) if b > a => Some((m.max(b), k)),
                    (_, _, m) => m,
                };
            }
            p
        });
        Sampler { stop, handle }
    }

    /// Stops sampling and returns the peaks.
    pub fn stop(self) -> Peaks {
        let _ = self.stop.send(());
        self.handle.join().unwrap_or_default()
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
// Daemon log: the daemon share of a full T1 (§1.4 rule 3)
// ---------------------------------------------------------------------------------------------------------------

/// One full T1 of the main repository as the daemon log (`<state>/log/daemon.log`) shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct T1Share {
    /// Shard attempts.
    pub shards: u32,
    /// Σ Bazel wall time of the shard attempts (`(Bazel N ms)`).
    pub bazel_s: f64,
    /// First shard start → the commit line.
    pub span_s: f64,
    /// The commit (`in N ms (commit)`).
    pub commit_s: f64,
    /// Previous marker (T0 walk line, earlier commit or cancel) → first shard start: the package list, counted as
    /// Bazel time (the log has no Bazel time of the package-list query).
    pub package_list_s: Option<f64>,
}

impl T1Share {
    /// The daemon share: the T1's wall time (package list → commit) minus its Bazel commands, where the whole
    /// package-list span counts as Bazel (so this is a lower bound if the daemon did work in that span).
    pub fn share_s(&self) -> f64 {
        (self.span_s - self.bazel_s).max(0.0)
    }

    /// Package list → commit.
    pub fn end_to_end_s(&self) -> f64 {
        self.span_s + self.package_list_s.unwrap_or(0.0)
    }
}

/// `YYYY-MM-DD HH:MM:SS.mmm` at the start of a daemon log line → ms since the epoch (UTC calendar arithmetic; only
/// differences are used).
pub fn log_ts_ms(line: &str) -> Option<i64> {
    let b = line.as_bytes();
    if b.len() < 23 || b.get(4) != Some(&b'-') || b.get(10) != Some(&b' ') || b.get(19) != Some(&b'.') {
        return None;
    }
    let n = |r: std::ops::Range<usize>| line.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, s, ms) = (n(11..13)?, n(14..16)?, n(17..19)?, n(20..23)?);
    // Days from civil (H. Hinnant).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((((days * 24 + h) * 60 + mi) * 60 + s) * 1000 + ms)
}

/// The number right after `pat` in `s`.
fn num_after(s: &str, pat: &str) -> Option<u64> {
    let rest = s.get(s.find(pat)? + pat.len()..)?;
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    rest.get(..end)?.parse().ok()
}

/// Every full T1 of the main repository (`full T1 //... committed`) in a daemon log, oldest first.
pub fn t1_shares(log: &str) -> Vec<T1Share> {
    let mut out = Vec::new();
    // (start ms, Bazel ms) of the shard attempts since the last marker.
    let mut shards: Vec<(i64, u64)> = Vec::new();
    let mut marker: Option<i64> = None;
    for line in log.lines() {
        let Some(ts) = log_ts_ms(line) else { continue };
        if line.contains("index: T0 walk ") || line.contains("index: full T1 cancelled") {
            shards.clear();
            marker = Some(ts);
        } else if line.contains("index: shard ") && line.contains(" (Bazel ") {
            if let (Some(after), Some(bazel)) = (num_after(line, " after "), num_after(line, " (Bazel ")) {
                shards.push((ts - after as i64, bazel));
            }
        } else if line.contains("index: full T1 ") && line.contains(" committed ") {
            let first = shards.iter().map(|s| s.0).min();
            if line.contains("full T1 //...")
                && let Some(first) = first
            {
                let bazel: u64 = shards.iter().map(|s| s.1).sum();
                out.push(T1Share {
                    shards: shards.len() as u32,
                    bazel_s: bazel as f64 / 1000.0,
                    span_s: (ts - first) as f64 / 1000.0,
                    commit_s: num_after(line, " in ").unwrap_or(0) as f64 / 1000.0,
                    package_list_s: marker.filter(|m| *m <= first).map(|m| (first - m) as f64 / 1000.0),
                });
            }
            shards.clear();
            marker = Some(ts);
        }
    }
    out
}

/// `t1_daemon_share` (+ extras) of the full T1s in a daemon log; the largest share gates (any lane, §1.4).
pub fn share_measurements(log: &str, scale: &str, what: &str) -> Vec<Measurement> {
    let all = t1_shares(log);
    let Some(worst) = all.iter().max_by(|a, b| a.share_s().total_cmp(&b.share_s())) else { return Vec::new() };
    let list: Vec<String> = all.iter().map(|s| format!("{:.2}", s.share_s())).collect();
    vec![
        Measurement::new(
            "t1_daemon_share",
            scale,
            (worst.share_s() * 1000.0).round() / 1000.0,
            "s",
            &format!(
                "{what}: {} shard attempts, Bazel {:.1} s of the span first shard -> commit {:.1} s (commit {:.1} s); \
                 package list {:.1} s counted as Bazel; shares of {} full T1(s): [{}]",
                worst.shards,
                worst.bazel_s,
                worst.span_s,
                worst.commit_s,
                worst.package_list_s.unwrap_or(f64::NAN),
                all.len(),
                list.join(", ")
            ),
        ),
        Measurement::new(
            "t1_log_end_to_end",
            scale,
            (worst.end_to_end_s() * 1000.0).round() / 1000.0,
            "s",
            &format!("{what}: package list -> commit from the daemon log (T0 walk line -> commit line)"),
        ),
    ]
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

const USAGE: &str = "usage: daemon-e2e bench budgets|report|measure|rss|quiet|share|tax|rpc|steady|jobs|ensure|closure|\
daemon-log … (see tools/daemon-e2e/src/bench.rs, jobs.rs)";

/// The daemon log of workspace `ws` under `home` (`<state>/log/daemon.log`, the state directory as the daemon derives
/// it from the canonical workspace root: `${XDG_CACHE_HOME:-<home>/.cache}/gleisdreieck/ws/<w16>`, or
/// `$GLEISDREIECK_STATE_DIR`). One HOME can hold the state of several workspaces (gate G6-2: `perf-daemon.sh` with the
/// R100k and R1M workspaces in one `--work`), so the log is found by the workspace's hash, never by a glob.
pub fn daemon_log_path(
    home: &str,
    ws: &Path,
    xdg_cache_home: Option<&str>,
    state_override: Option<&str>,
) -> Result<PathBuf, String> {
    let canon = fs::canonicalize(ws).map_err(|e| format!("{}: {e}", ws.display()))?;
    let state = gd_proto::paths::state_dir(
        &gd_proto::paths::StateDirEnv { override_dir: state_override, xdg_cache_home, home, non_local_uid: None },
        &canon.to_string_lossy(),
    );
    Ok(PathBuf::from(state).join("log").join("daemon.log"))
}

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

/// `MiB` of a byte count.
fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 20) as f64
}

/// The memory rows of a phase (§1.4 rule 2): `<mem_id>` from the budget figure (footprint on macOS, RSS elsewhere)
/// and `<rss_id>` from RSS.
pub fn memory_measurements(peaks: &Peaks, mem_id: &str, rss_id: &str, scale: &str, what: &str) -> Vec<Measurement> {
    let mut v = Vec::new();
    if let Some((b, kind)) = peaks.mem {
        v.push(Measurement::new(mem_id, scale, mib(b), "MiB", &format!("{what}; peak {kind}")));
    }
    if peaks.rss_kib > 0 {
        v.push(Measurement::new(rss_id, scale, peaks.rss_kib as f64 / 1024.0, "MiB", &format!("{what}; peak RSS")));
    }
    v
}

/// The steady memory rows and idle CPU of [`sample_idle`].
pub fn idle_measurements(st: &IdleStats, scale: &str, what: &str) -> Vec<Measurement> {
    let mut v = Vec::new();
    if let Some((b, kind)) = st.mem_avg {
        v.push(Measurement::new("footprint_steady", scale, mib(b), "MiB", &format!("{what}; average {kind}")));
    }
    v.push(Measurement::new(
        "rss_steady",
        scale,
        st.rss_avg_kib as f64 / 1024.0,
        "MiB",
        &format!("{what}; average RSS, peak {:.1} MiB", st.rss_peak_kib as f64 / 1024.0),
    ));
    if let Some(cpu) = st.cpu_pct {
        v.push(Measurement::new("idle_cpu", scale, cpu, "%", &format!("{what}; ps time")));
    }
    v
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
            for (i, p) in a.positional.iter().enumerate() {
                let text = fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?;
                let source = u32::try_from(i + 1).unwrap_or(u32::MAX);
                all.extend(parse_results(&text)?.into_iter().map(|m| m.in_source(source)));
            }
            let quiet = quiet_state(&all);
            let (rows, extra) = evaluate(&all, scale, mode);
            print!("{}", render_with(&rows, &extra, scale, mode, false, &quiet));
            if let Some(md) = a.flags.get("--markdown-out") {
                fs::write(md, render_with(&rows, &extra, scale, mode, true, &quiet))
                    .map_err(|e| format!("{md}: {e}"))?;
            }
            Ok(report_exit(&rows, &quiet, mode, a.switches.contains("--strict")))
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
            let st = sample_idle(pid, secs, Duration::from_millis(100));
            let mut ms = idle_measurements(&st, &scale, &format!("over {secs} s"));
            for m in &mut ms {
                let custom = match m.id.as_str() {
                    "rss_steady" => a.flags.get("--id"),
                    "idle_cpu" => a.flags.get("--cpu-id"),
                    "footprint_steady" => a.flags.get("--footprint-id"),
                    _ => None,
                };
                if let Some(id) = custom {
                    m.id.clone_from(id);
                }
            }
            append_results(&out, &ms)?;
            Ok(0)
        }
        "quiet" => {
            // §1.4 rule 1 at the start of a run; `--wait-s` waits (10 s steps) for a quiet machine first.
            let scale = a.req("--scale")?.to_string();
            let out = PathBuf::from(a.req("--out")?);
            let wait = Duration::from_secs(a.num("--wait-s", 0u64)?);
            let t = Instant::now();
            let ms = loop {
                let ms = quiet_measurements(&scale);
                if !matches!(quiet_state(&ms), Quiet::No(..)) || t.elapsed() >= wait {
                    break ms;
                }
                std::thread::sleep(Duration::from_secs(10));
            };
            println!("{}", quiet_line(&quiet_state(&ms)));
            append_results(&out, &ms)?;
            Ok(0)
        }
        "daemon-log" => {
            let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
            let (xdg, over) = (env("XDG_CACHE_HOME"), env("GLEISDREIECK_STATE_DIR"));
            let log =
                daemon_log_path(a.req("--home")?, Path::new(a.req("--workspace")?), xdg.as_deref(), over.as_deref())?;
            let out = a.req("--out")?;
            fs::copy(&log, out).map_err(|e| format!("{}: {e}", log.display()))?;
            eprintln!("bench: daemon log {} -> {out}", log.display());
            Ok(0)
        }
        "share" => {
            // §1.4 rule 3 from a daemon log.
            let log = a.req("--log")?;
            let text = fs::read_to_string(log).map_err(|e| format!("{log}: {e}"))?;
            let ms = share_measurements(&text, a.req("--scale")?, &format!("daemon log {log}"));
            if ms.is_empty() {
                return Err(format!("{log}: no committed full T1 of //... with shard lines"));
            }
            append_results(Path::new(a.req("--out")?), &ms)?;
            Ok(0)
        }
        "tax" => {
            let format = match a.flags.get("--format").map_or("proto", String::as_str) {
                "proto" => T1Format::Proto,
                "json" => T1Format::Json,
                other => return Err(format!("--format: {other:?} (proto | json)")),
            };
            let setup = BazelSetup {
                bazel: PathBuf::from(a.req("--bazel")?),
                workspace: PathBuf::from(a.req("--workspace")?),
                output_user_root: PathBuf::from(a.req("--output-user-root")?),
                qob_output_base: PathBuf::from(a.req("--output-user-root")?).join("qob"),
                format,
                watchfs: a.switches.contains("--watchfs"),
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
            let decoder = a.flags.get("--decoder").map(PathBuf::from);
            if let Some(d) = decoder.as_deref().filter(|d| !d.is_file()) {
                return Err(format!(
                    "--decoder {}: not a file (cargo build --release -p gd-bazel-cli --example \
t1_sink)",
                    d.display()
                ));
            }
            let ms = tax(
                &setup,
                &packages,
                a.num("--shard-packages", 3000usize)?,
                a.num("--runs", 5usize)?,
                &probe_pkg,
                &lanes,
                &work,
                a.req("--scale")?,
                decoder.as_deref(),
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
            // Memory and index-directory peaks while the first full index is built (lower bounds of the §1.4 peaks,
            // which also count an old generation and a T2 shard).
            let sampler = Sampler::start(pid, state_dir.as_ref().map(|d| d.join("index")));
            let t = Instant::now();
            let stats = wait_ready(&mut c, &root, Duration::from_secs(a.num("--ready-timeout-s", 600u64)?))?;
            let ready_s = t.elapsed().as_secs_f64();
            let peaks = sampler.stop();
            let mut ms =
                vec![Measurement::new("t1_ready_wall", &scale, ready_s, "s", "root.open -> index.stats t1_complete")];
            if pid != 0 {
                ms.extend(memory_measurements(
                    &peaks,
                    "footprint_peak:bound",
                    "rss_peak:bound",
                    &scale,
                    "daemon during the first full T1",
                ));
            }
            if peaks.disk_bytes > 0 {
                ms.push(Measurement::new(
                    "disk_peak_t1:bound",
                    &scale,
                    peaks.disk_bytes as f64 / 1e6,
                    "MB",
                    "index dir during the first full T1 (1 s samples)",
                ));
            }
            if let Some(log) = state_dir.as_ref().map(|d| d.join("log/daemon.log"))
                && let Ok(text) = fs::read_to_string(&log)
            {
                ms.extend(share_measurements(&text, &scale, "first full T1 of `bench rpc`"));
            }
            ms.extend(suite_measurements(&run_suite(&mut c, &corpus, &root, iterations, seed), &scale));
            if let Some(d) = stats.get("disk_bytes").and_then(|v| v.as_u64()) {
                ms.push(Measurement::new("index_disk", &scale, d as f64 / 1e6, "MB", "index.stats disk_bytes"));
            }
            let secs = a.num("--idle-seconds", 10.0)?;
            let settle = a.num("--settle-s", STEADY_SETTLE_S)?;
            if pid != 0 {
                ms.extend(steady_measurements(
                    pid,
                    settle,
                    secs,
                    &scale,
                    "long-lived daemon after its first full T1 + the suite",
                ));
            }
            if a.switches.contains("--load-sync") {
                let before = daemon_latency(&mut c, "editor").ok().flatten();
                let h = under_load(&mut c, &corpus, &root, Duration::from_secs(300))?;
                if let Ok(Some(after)) = daemon_latency(&mut c, "editor") {
                    ms.extend(editor_window_measurements(
                        &latency_window(before.as_ref(), &after),
                        &scale,
                        "during sync.start Full (T2) after the first full T1",
                    ));
                }
                ms.push(Measurement::new(
                    "editor_under_load_p99:upper",
                    &scale,
                    h.pct_ms(99.0),
                    "ms",
                    &format!(
                        "{} calls during sync.start Full, {} errors; client round trip (an upper bound of the \
                         daemon-side time)",
                        h.len(),
                        h.errors
                    ),
                ));
                if pid != 0 {
                    ms.extend(steady_measurements(
                        pid,
                        settle,
                        secs,
                        &scale,
                        "long-lived daemon after T2 (sync.start Full)",
                    ));
                }
            }
            append_results(&out, &ms)?;
            Ok(0)
        }
        "steady" => {
            // §1.4 "memory steady" in a fresh process: the daemon was restarted on the index the `rpc` run built.
            let scale = a.req("--scale")?.to_string();
            let out = PathBuf::from(a.req("--out")?);
            let root = a.req("--workspace")?.to_string();
            let corpus = load_corpus(Path::new(a.req("--ndjson")?), 5000, 1)?;
            let (mut c, hello) = FrameClient::connect(Path::new(a.req("--socket")?))?;
            let pid = hello.pointer("/daemon/pid").and_then(|p| p.as_u64()).unwrap_or(0) as u32;
            if pid == 0 {
                return Err("hello without a daemon pid".into());
            }
            let timeout = Duration::from_secs(a.num("--ready-timeout-s", 600u64)?);
            let t = Instant::now();
            // root.open + the index served (t1_complete holds at once: the index is on disk).
            let open = index_open(&mut c, &root, &corpus, &scale, timeout)?;
            // The startup job (T0 walk + reconciliation) still runs and its allocations are not steady state.
            wait_idle(&mut c, &root, timeout)?;
            let mut ms = vec![open];
            ms.push(Measurement::new(
                "restart_idle_wall",
                &scale,
                t.elapsed().as_secs_f64(),
                "s",
                "fresh daemon on the existing index: root.open -> idle (T0 walk + reconciliation done; INFO)",
            ));
            // Warm the block cache with the query mix (results discarded: the `rpc` suite measures latency).
            let _ = run_suite(&mut c, &corpus, &root, a.num("--iterations", 500usize)?, 2);
            ms.extend(steady_measurements(
                pid,
                a.num("--settle-s", STEADY_SETTLE_S)?,
                a.num("--idle-seconds", 10.0)?,
                &scale,
                "fresh daemon restarted on the existing index, startup job done, block cache warmed by the suite",
            ));
            append_results(&out, &ms)?;
            Ok(0)
        }
        // T3 one file, P0 waits, the memory peak scenario (jobs.rs; G4-7).
        "jobs" => crate::jobs::run(rest),
        "ensure" => {
            let scale = a.req("--scale")?.to_string();
            let out = PathBuf::from(a.req("--out")?);
            let e = ensure_times(
                Path::new(a.req("--engine")?),
                Path::new(a.req("--workspace")?),
                Path::new(a.req("--homes")?),
                a.num("--runs", 5usize)?,
                a.num("--running", 3usize)?,
            )?;
            append_results(&out, &ensure_measurements(&e, &scale))?;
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
        // v3.2: 27 daemon rows of §1.4 (memory rows split into footprint + RSS, lane rows into qob + main), 11
        // plugin rows, 3 generator rows.
        assert!(BUDGETS.len() >= 53, "{}", BUDGETS.len());
        for id in [
            "footprint_steady",
            "rss_steady",
            "footprint_peak",
            "rss_peak",
            "reconcile",
            "t1_full_qob_warm",
            "t1_full_qob_cold",
            "t1_full_main",
            "t1_daemon_share",
            "t1_decode_cpu",
            "main_tax",
            "main_tax_qob",
            "t1_incr_build_main",
            "search_p99",
            "editor_under_load_p99",
            "idle_cpu",
            "plugin_late_results",
            "gen_ndjson_seconds",
            "gen_workspace_seconds",
            "gen_peak_rss",
        ] {
            assert!(ids.contains(id), "{id}");
        }
        // The v3.1 rows that v3.2 withdrew are gone.
        for id in ["t1_full_warm_json", "t1_full_warm_proto", "t1_full_cold", "gen_seconds"] {
            assert!(!ids.contains(id), "{id} is a v3.1 row");
        }
        let get = |id: &str| BUDGETS.iter().find(|b| b.id == id).copied().unwrap();
        // Every "ours" row keeps its v3.1 number (§17.1-2); the Bazel/FS rows are the v3.2 guards.
        for (id, bound, r1m) in [
            ("t1_full_qob_warm", Bound::Bazel, 55.0),
            ("t1_full_qob_cold", Bound::Bazel, 70.0),
            ("t1_full_main", Bound::Bazel, 100.0),
            ("t1_daemon_share", Bound::Ours, 10.0),
            ("t1_decode_cpu", Bound::Ours, 2.0),
            ("main_tax_qob", Bound::Ours, 50.0),
            ("main_tax", Bound::Bazel, 3000.0),
            ("t1_incr_build", Bound::Ours, 1.0),
            ("t1_incr_build_main", Bound::Bazel, 3.5),
            ("t0_walk", Bound::Fs, 3.0),
            ("reconcile", Bound::Ours, 1.0),
            ("footprint_peak", Bound::Ours, 512.0),
            ("footprint_steady", Bound::Ours, 256.0),
            ("gen_workspace_seconds", Bound::Fs, 240.0),
            ("gen_ndjson_seconds", Bound::Fs, 60.0),
        ] {
            let b = get(id);
            assert_eq!((b.bound, b.r1m), (bound, Some(r1m)), "{id}");
        }
        let doc = include_str!("../../../docs/DESIGN-v3-daemon.md");
        for needle in [
            "re-baselined in v3.2",
            "≤ 256 MiB",
            "p50 ≤ 5 ms, p99 ≤ 10 ms",
            "| ≤ 55 s | ≤ 275 s (INFO) | Ref | Bazel |",
            "| ≤ 100 s | INFO | Ref | Bazel |",
            "| ≤ 10 s | ≤ 50 s | Ref | ours |",
            "| ≤ 2 s | ≤ 10 s | Ref | ours |",
            "| ≤ 3.0 s | INFO | Ref | Bazel |",
            "| ≤ 1 s | ≤ 5 s | Ref | ours |",
            "RSS is reported and must stay ≤ 1.25 × the budget",
            "1-minute load average ≤ 2",
            "R1M realistic workspace ≤ 4 min",
        ] {
            assert!(doc.contains(needle), "§1.4/§17.2 no longer says {needle:?}: update BUDGETS");
        }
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
        assert_eq!(get("main_tax").limit(Scale::R1m, Mode::Ref), Some(3000.0), "v3.2 guard, not 50 ms");
        assert_eq!(get("main_tax").limit(Scale::R5m, Mode::Ref), None, "INFO at R5M");
        assert_eq!(get("t1_full_qob_warm").limit(Scale::R5m, Mode::Ref), None, "INFO at R5M");
        let g = get("gen_ndjson_seconds").limit(Scale::Small(100_000), Mode::Ci).unwrap();
        assert!((g - 18.0).abs() < 1e-9);
        let g = get("gen_workspace_seconds").limit(Scale::R1m, Mode::Ref).unwrap();
        assert!((g - 240.0).abs() < 1e-9, "§17.2: 4 min, not 60 s");
        // Rule 2: RSS rows at 1.25 × on macOS, 1 × on Linux; footprint rows at 1 ×.
        assert_eq!(get("footprint_peak").limit(Scale::R1m, Mode::Ref), Some(512.0));
        let r = get("rss_peak").limit(Scale::R1m, Mode::Ref).unwrap();
        assert!((r - 512.0 * rss_factor()).abs() < 1e-9);
        if cfg!(target_os = "macos") {
            assert!((r - 640.0).abs() < 1e-9);
            assert!((get("rss_steady").limit(Scale::R1m, Mode::Ref).unwrap() - 320.0).abs() < 1e-9);
        }
        assert!(!get("gen_peak_rss").rss, "the generator's RSS is its own budget");
    }

    /// Gate G5-1: the T3 row per lane. Round 5 R1M on `main`: 3.13 s against 1.5 s + 2 166 ms main tax.
    #[test]
    fn t3_rows_per_lane() {
        let row = |ms: &[Measurement], id: &str| {
            let (rows, _) = evaluate(ms, Scale::R1m, Mode::Ref);
            rows.into_iter().find(|r| r.budget.id == id).unwrap()
        };
        let t3 = |id: &str, v: f64| Measurement::new(id, "R1M", v, "s", "lane=main");
        let tax = Measurement::new("main_tax", "R1M", 2166.0, "ms", "");
        let r = row(&[t3("t3_one_file_main", 3.13), tax.clone()], "t3_one_file_main");
        assert_eq!(r.status, Status::Pass);
        assert!((r.limit.unwrap() - 3.666).abs() < 1e-9, "{:?}", r.limit);
        assert!(r.measured.unwrap().note.contains("[limit = 1.50 s + main_tax 2166 ms]"));
        assert_eq!(row(&[t3("t3_one_file_main", 3.7), tax.clone()], "t3_one_file_main").status, Status::Miss);
        // No main_tax in the run: the tax guard (3.0 s) stands in for it.
        let r = row(&[t3("t3_one_file_main", 3.7)], "t3_one_file_main");
        assert_eq!((r.status, r.limit), (Status::Pass, Some(4.5)));
        // A tax over its own guard does not widen the T3 limit beyond guard + 3.0 s.
        let big = Measurement::new("main_tax", "R1M", 9000.0, "ms", "");
        assert_eq!(row(&[t3("t3_one_file_main", 3.7), big], "t3_one_file_main").limit, Some(4.5));
        // The qob row keeps the plain guard; the preparation run is INFO; R5M `main` is INFO.
        let qob = Measurement::new("t3_one_file", "R1M", 3.13, "s", "lane=qob");
        assert_eq!(row(&[qob, tax.clone()], "t3_one_file").status, Status::Miss);
        // A round-5 results line (`t3_one_file`, no lane: `bench jobs` ran on the default lane) is the `main` row.
        let old = Measurement::new("t3_one_file", "R1M", 3.126908875, "s", "median of 5 files");
        let r = row(&[old, tax.clone()], "t3_one_file_main");
        assert_eq!(r.status, Status::Pass);
        assert!(r.measured.unwrap().note.contains("(as `t3_one_file`)"));
        let (_, extra) = evaluate(&[t3("t3_one_file_prep", 13.77)], Scale::R1m, Mode::Ref);
        assert_eq!(extra.len(), 1, "the preparation run is reported, never a row (never PENDING under --strict)");
        let get = |id: &str| BUDGETS.iter().find(|b| b.id == id).copied().unwrap();
        assert_eq!(get("t3_one_file_main").limit(Scale::R5m, Mode::Ref), None);
        assert_eq!(get("t3_one_file").limit(Scale::R1m, Mode::Ref), Some(T3_GUARD_S));
    }

    /// Gate G6-1: in a merged report, `t3_one_file_main` is gated with the main tax of the run (results file) that
    /// measured it. Round 6 R1M: the perf run measured T3 3.10 s with main_tax 2 159 ms (limit 3.66 s); the harness's
    /// 2 372 ms (limit 3.87 s) must not stand in for it.
    #[test]
    fn merged_t3_main_uses_the_tax_of_its_own_run() {
        let row = |ms: &[Measurement]| {
            let (rows, _) = evaluate(ms, Scale::R1m, Mode::Ref);
            rows.into_iter().find(|r| r.budget.id == "t3_one_file_main").unwrap()
        };
        let t3 = |v: f64, src: u32| Measurement::new("t3_one_file_main", "R1M", v, "s", "lane=main").in_source(src);
        let tax = |v: f64, src: u32| Measurement::new("main_tax", "R1M", v, "ms", "").in_source(src);
        let r = row(&[t3(3.10, 1), tax(2159.0, 1), tax(2372.0, 2)]);
        assert!((r.limit.unwrap() - 3.659).abs() < 1e-9, "{:?}", r.limit);
        assert_eq!(r.status, Status::Pass);
        assert!(r.measured.unwrap().note.contains("main_tax 2159 ms"));
        // Order of the files does not matter.
        let r = row(&[tax(2372.0, 1), t3(3.10, 2), tax(2159.0, 2)]);
        assert!((r.limit.unwrap() - 3.659).abs() < 1e-9, "{:?}", r.limit);
        // A value that passes with the other run's tax but not with its own is a miss.
        let r = row(&[t3(3.80, 1), tax(2159.0, 1), tax(2372.0, 2)]);
        assert_eq!((r.status, r.limit.map(|l| (l * 1000.0).round())), (Status::Miss, Some(3659.0)));
        // Two runs: the one with the least margin gates (3.40 against 1.5 + 1.8 = 3.30 s), not the largest value.
        let r = row(&[t3(3.50, 1), tax(2300.0, 1), t3(3.40, 2), tax(1800.0, 2)]);
        assert_eq!(r.status, Status::Miss);
        let m = r.measured.unwrap();
        assert_eq!((m.value, m.source), (3.40, 2));
        assert!(m.note.contains("[worst of 2 values: 3.50, 3.40]"), "{}", m.note);
        assert!((r.limit.unwrap() - 3.3).abs() < 1e-9);
        // A run without a main tax: the tax guard stands in, never another run's tax.
        let r = row(&[t3(3.70, 1), tax(1000.0, 2)]);
        assert_eq!((r.status, r.limit), (Status::Pass, Some(4.5)));
        assert!(r.measured.unwrap().note.contains("main_tax not measured"));
        // `bench report` numbers the files it merges.
        let dir = tmp("g6-1");
        let (a, b) = (dir.join("perf.tsv"), dir.join("harness.tsv"));
        append_results(&a, &[t3(3.10, 0), tax(2159.0, 0)]).unwrap();
        append_results(&b, &[tax(2372.0, 0)]).unwrap();
        let md = dir.join("r.md");
        let v: Vec<String> = ["report", "--scale", "R1M", "--markdown-out"]
            .iter()
            .map(|s| s.to_string())
            .chain([md.display().to_string(), a.display().to_string(), b.display().to_string()])
            .collect();
        cli(&v);
        let text = fs::read_to_string(&md).unwrap();
        let line = text.lines().find(|l| l.contains("t3_one_file_main")).unwrap();
        assert!(line.contains("main_tax 2159 ms") && !line.contains("2372"), "{line}");
        let _ = fs::remove_dir_all(dir);
    }

    /// Gate G6-2: one HOME with the state of two workspaces (R100k and R1M in one `perf-daemon.sh --work`); the log
    /// of each is found by its workspace's hash (a `ws/*/log/daemon.log` glob matched both and the copy failed).
    #[test]
    fn daemon_log_is_found_by_the_workspace_hash() {
        let dir = tmp("g6-2");
        let home = dir.join("home");
        let mut logs = Vec::new();
        for name in ["gen-R100k", "gen-R1M"] {
            let ws = dir.join(name).join("workspace");
            fs::create_dir_all(&ws).unwrap();
            fs::write(ws.join("MODULE.bazel"), "").unwrap();
            let canon = fs::canonicalize(&ws).unwrap();
            let w16 = gd_proto::paths::hash16(&canon.to_string_lossy());
            let state = home.join(".cache/gleisdreieck/ws").join(&w16);
            fs::create_dir_all(state.join("log")).unwrap();
            fs::write(state.join("log/daemon.log"), format!("log of {name}\n")).unwrap();
            let got = daemon_log_path(&home.to_string_lossy(), &ws, None, None).unwrap();
            assert_eq!(got, state.join("log/daemon.log"));
            logs.push((ws, name));
        }
        for (ws, name) in &logs {
            let out = dir.join(format!("{name}-daemon.log"));
            let v: Vec<String> = ["daemon-log", "--home"]
                .iter()
                .map(|s| s.to_string())
                .chain([home.display().to_string(), "--workspace".into(), ws.display().to_string()])
                .chain(["--out".into(), out.display().to_string()])
                .collect();
            assert_eq!(cli(&v), 0);
            assert_eq!(fs::read_to_string(&out).unwrap(), format!("log of {name}\n"));
        }
        let xdg = daemon_log_path("/h", &logs[0].0, Some("/x/"), None).unwrap();
        assert!(xdg.starts_with("/x/gleisdreieck/ws/"), "{}", xdg.display());
        assert_eq!(daemon_log_path("/h", &logs[0].0, None, Some("/s")).unwrap(), PathBuf::from("/s/log/daemon.log"));
        // A workspace without a daemon state: an error, not someone else's log.
        let v: Vec<String> = ["daemon-log", "--home", "/nonexistent-home", "--workspace"]
            .iter()
            .map(|s| s.to_string())
            .chain([logs[0].0.display().to_string(), "--out".into(), dir.join("x.log").display().to_string()])
            .collect();
        assert_eq!(cli(&v), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn report_statuses_and_exit_codes() {
        let dir = tmp("report");
        let res = dir.join("r.tsv");
        let ms = vec![
            Measurement::new("load_avg_1m", "R1M", 1.5, "load", ""),
            Measurement::new("bazel_busy_servers", "R1M", 0.0, "count", ""),
            Measurement::new("search_p99", "R1M", 4.0, "ms", ""),
            Measurement::new("search_p50", "R1M", 9.0, "ms", "too slow"),
            Measurement::new("t1_full_qob_warm:bound", "R1M", 20.0, "s", "bazel only"),
            Measurement::new("t1_full_qob_cold:bound", "R1M", 99.0, "s", "bazel only"),
            Measurement::new("bazel_heap_main_mb", "R1M", 600.0, "MB", ""),
            Measurement::new("main_tax", "R1M", 2300.0, "ms", "within the v3.2 guard"),
            Measurement::new("editor_under_load_p99:upper", "R1M", 12.0, "ms", "client round trip"),
            Measurement::new("lookup_cold:upper", "R1M", 0.5, "ms", "client round trip"),
        ];
        append_results(&res, &ms).unwrap();
        let parsed = parse_results(&fs::read_to_string(&res).unwrap()).unwrap();
        assert_eq!(parsed, ms);
        assert_eq!(quiet_state(&parsed), Quiet::Yes(1.5));
        let (rows, extra) = evaluate(&parsed, Scale::R1m, Mode::Ref);
        let st = |id: &str| rows.iter().find(|r| r.budget.id == id).unwrap().status.clone();
        assert_eq!(st("search_p99"), Status::Pass);
        assert_eq!(st("search_p50"), Status::Miss);
        assert_eq!(st("t1_full_qob_warm"), Status::BoundOk);
        assert_eq!(st("t1_full_qob_cold"), Status::Miss, "a lower bound over budget is a definite miss");
        assert_eq!(st("main_tax"), Status::Pass);
        assert_eq!(st("editor_under_load_p99"), Status::UpperOver, "a client round trip over 3 ms proves nothing");
        assert_eq!(st("lookup_cold"), Status::Pass, "an upper bound within budget is a pass");
        assert_eq!(st("rss_steady"), Status::Pending);
        assert_eq!(
            extra.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["bazel_busy_servers", "bazel_heap_main_mb", "load_avg_1m"]
        );
        let quiet = quiet_state(&parsed);
        let text = render_with(&rows, &extra, Scale::R1m, Mode::Ref, false, &quiet);
        assert!(text.contains("MISS") && text.contains("bazel_heap_main_mb") && text.contains(">= 20.00 s"));
        assert!(text.contains("<= 12.00 ms") && text.contains("quiet machine (rule 1): yes"), "{text}");
        assert!(text.contains(" ours ") && text.contains(" Bazel ") && text.contains("§1.4 v3.2"));
        assert_eq!(rows.len(), BUDGETS.len(), "every metric printed");
        let md = render_with(&rows, &extra, Scale::R1m, Mode::Ref, true, &quiet);
        assert!(md.contains("| Metric | Kind | Bound |"));
        let r = |extra: &[&str]| {
            let mut v: Vec<String> = ["report", "--scale", "R1M"].iter().map(|s| s.to_string()).collect();
            v.extend(extra.iter().map(|s| s.to_string()));
            v.push(res.display().to_string());
            cli(&v)
        };
        assert_eq!(r(&[]), 1, "a miss fails the report");
        let ok = dir.join("ok.tsv");
        append_results(&ok, &[Measurement::new("search_p99", "R1M", 1.0, "ms", "")]).unwrap();
        let run = |strict: bool, files: &[&Path]| {
            let mut v: Vec<String> = ["report", "--scale", "R1M"].iter().map(|s| s.to_string()).collect();
            if strict {
                v.push("--strict".into());
            }
            v.extend(files.iter().map(|f| f.display().to_string()));
            cli(&v)
        };
        assert_eq!(run(false, &[&ok]), 0);
        assert_eq!(run(true, &[&ok]), 1, "--strict fails on pending metrics");
        assert!(parse_results("x\ty\tnot-a-number\n").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn loaded_runs_do_not_count_misses() {
        // §1.4 rule 1: a value measured under load counts only if it passes.
        let mut ms = vec![
            Measurement::new("load_avg_1m", "R1M", 3.3, "load", ""),
            Measurement::new("search_p99", "R1M", 1.0, "ms", ""),
            Measurement::new("search_p50", "R1M", 9.0, "ms", ""),
            Measurement::new("t2_full_r100k", "R1M", 99.0, "s", "a CI row"),
        ];
        assert_eq!(quiet_state(&ms), Quiet::No(3.3, 0));
        let (rows, _) = evaluate(&ms, Scale::R1m, Mode::Ref);
        let st = |rows: &[Row], id: &str| rows.iter().find(|r| r.budget.id == id).unwrap().status.clone();
        assert_eq!(st(&rows, "search_p99"), Status::Pass, "a pass under load counts");
        assert_eq!(st(&rows, "search_p50"), Status::Loaded);
        assert_eq!(st(&rows, "t2_full_r100k"), Status::Miss, "only Ref rows");
        let q = quiet_state(&ms);
        assert!(render_with(&rows, &[], Scale::R1m, Mode::Ref, false, &q).contains("quiet machine (rule 1): NO"));
        let only_loaded: Vec<Row> = rows.iter().filter(|r| r.budget.id != "t2_full_r100k").cloned().collect();
        assert_eq!(report_exit(&only_loaded, &q, Mode::Ref, false), 0, "a loaded miss is no verdict");
        assert_eq!(report_exit(&only_loaded, &q, Mode::Ref, true), 1, "--strict: re-run on a quiet machine");
        // A busy Bazel server also makes the run loaded; merged runs are quiet only if each was.
        ms[0].value = 1.0;
        ms.push(Measurement::new("bazel_busy_servers", "R1M", 1.0, "count", ""));
        assert_eq!(quiet_state(&ms), Quiet::No(1.0, 1));
        let merged = [
            Measurement::new("load_avg_1m", "R1M", 1.0, "load", ""),
            Measurement::new("load_avg_1m", "R1M", 2.5, "load", ""),
        ];
        assert_eq!(quiet_state(&merged), Quiet::No(2.5, 0));
        // --strict in ref mode needs the check.
        let (rows, _) = evaluate(&[Measurement::new("search_p99", "R1M", 1.0, "ms", "")], Scale::R1m, Mode::Ref);
        let all_pass: Vec<Row> = rows.into_iter().filter(|r| r.status == Status::Pass).collect();
        assert_eq!(report_exit(&all_pass, &Quiet::Unknown, Mode::Ref, true), 1);
        assert_eq!(report_exit(&all_pass, &Quiet::Yes(1.0), Mode::Ref, true), 0);
        assert_eq!(report_exit(&all_pass, &Quiet::Unknown, Mode::Ci, true), 0);
    }

    #[test]
    fn wp23_harness_lines_map_to_lane_rows() {
        // `GD_PERF_OUT` of tests/index/perf.rs: JSON lines, lane in the note.
        let text = r#"PERF {"id":"t1_full_cold","value":77.7,"unit":"s","note":"lane=main; format=Proto; …"}
{"id":"t1_full_warm_proto","value":67.0,"unit":"s","note":"lane=main; format=Proto; re-index All"}
{"id":"t1_incr_build","value":2.51,"unit":"s","note":"lane=main; format=Proto; median"}
{"id":"t1_incr_huge","value":1.9,"unit":"s","note":"lane=main; format=Proto"}
{"id":"reconcile_git","value":0.16,"unit":"s","note":"files.changed{reconcile}"}
{"id":"t1_footprint_peak_warm","value":442.0,"unit":"MiB","note":"…"}
PERF t2_full_scope targets=98489 wall_s=33.6
# comment
{"id":"t1_full_warm_proto","value":47.2,"unit":"s","note":"lane=qob; format=Proto; re-index All"}
"#;
        let ms = parse_results(text).unwrap();
        assert_eq!(ms.len(), 7, "the free-form PERF line is skipped");
        let (rows, extra) = evaluate(&ms, Scale::R1m, Mode::Ref);
        let row = |id: &str| rows.iter().find(|r| r.budget.id == id).unwrap().clone();
        let main = row("t1_full_main");
        assert_eq!(main.measured.as_ref().unwrap().value, 77.7, "cold or warm: the slower one");
        assert!(main.measured.unwrap().note.contains("(as `t1_full_cold`)"));
        assert_eq!(row("t1_full_qob_warm").measured.unwrap().value, 47.2);
        assert_eq!(row("t1_incr_build_main").status, Status::Pass);
        assert_eq!(row("t1_incr_build").status, Status::Pending, "a main-lane edit never fills the qob row");
        assert_eq!(row("reconcile").status, Status::Pass);
        // G4-6: the harness's memory is its test process (656 MiB RSS gated `rss_peak` in gate round 4): INFO only.
        assert_eq!(row("footprint_peak").status, Status::Pending, "the harness test process never fills a peak row");
        assert!(extra.iter().any(|m| m.id == "t1_footprint_peak_warm_harness" && m.value == 442.0));
        assert!(extra.iter().any(|m| m.id == "t1_incr_huge_main"));
        let old = [
            Measurement::new("gen_seconds", "R1M", 87.4, "s", "exit 0; xtask gen-scale --emit workspace,query-ndjson"),
            Measurement::new("gen_seconds", "R1M", 14.0, "s", "exit 0; xtask gen-scale --emit query-ndjson"),
        ];
        let (rows, _) = evaluate(&old, Scale::R1m, Mode::Ref);
        let row = |id: &str| rows.iter().find(|r| r.budget.id == id).unwrap().clone();
        assert_eq!(row("gen_workspace_seconds").status, Status::Pass, "87 s of the realistic workspace: 4 min budget");
        assert_eq!(row("gen_ndjson_seconds").measured.unwrap().value, 14.0);
        assert!(parse_results("{\"id\":\"x\"}\n").is_err(), "JSON without a value");
    }

    #[test]
    fn merged_results_files_gate_with_the_worst_value() {
        // Gate round 2: three `main` runs missed, the `qob` run (merged last) passed; the merged report must not
        // hide the misses behind the last file. Same for search_p99 and footprint_steady.
        let main1 = "t1_daemon_share\tR1M\t13.6\ts\tmain run 1\nsearch_p99\tR1M\t14.2\tms\tmain run 1\n\
                     footprint_steady\tR1M\t356\tMiB\tmain run 1\n";
        let main2 = "t1_daemon_share\tR1M\t12.5\ts\tmain run 2\nsearch_p99\tR1M\t4.1\tms\tmain run 2\n\
                     footprint_steady\tR1M\t240\tMiB\tmain run 2\n";
        let qob = "t1_daemon_share\tR1M\t9.22\ts\tqob run\nsearch_p99\tR1M\t4.59\tms\tqob run\n\
                   footprint_steady\tR1M\t252\tMiB\tqob run\n";
        let mut all = Vec::new();
        for text in [main1, main2, qob] {
            all.extend(parse_results(text).unwrap());
        }
        let (rows, _) = evaluate(&all, Scale::R1m, Mode::Ref);
        let row = |id: &str| rows.iter().find(|r| r.budget.id == id).unwrap().clone();
        for (id, worst) in [("t1_daemon_share", 13.6), ("search_p99", 14.2), ("footprint_steady", 356.0)] {
            let r = row(id);
            let m = r.measured.unwrap();
            assert_eq!(m.value, worst, "{id}: the worst of the merged values gates");
            assert!(m.note.starts_with("main run 1 [worst of 3 values: "), "{id}: {}", m.note);
            assert_eq!(r.status, Status::Miss, "{id}");
        }
        // Order does not matter.
        all.reverse();
        let (rows, _) = evaluate(&all, Scale::R1m, Mode::Ref);
        assert_eq!(rows.iter().find(|r| r.budget.id == "t1_daemon_share").unwrap().status, Status::Miss);
        // Extra (non-budget) ids are merged the same way; a NaN never hides a number.
        let ms = vec![
            Measurement::new("x_extra", "R1M", 3.0, "s", "a"),
            Measurement::new("x_extra", "R1M", f64::NAN, "s", "b"),
            Measurement::new("x_extra", "R1M", 1.0, "s", "c"),
        ];
        let (_, extra) = evaluate(&ms, Scale::R1m, Mode::Ref);
        let x = extra.iter().find(|m| m.id == "x_extra").unwrap();
        assert_eq!(x.value, 3.0);
        assert!(x.note.contains("worst of 3 values"), "{}", x.note);
    }

    #[test]
    fn bounds_merge_to_the_tightest() {
        let ms = vec![
            Measurement::new("footprint_peak:bound", "R1M", 300.0, "MiB", "T1"),
            Measurement::new("footprint_peak:bound", "R1M", 200.0, "MiB", "T2"),
            Measurement::new("search_p99:upper", "R1M", 30.0, "ms", "loaded client"),
            Measurement::new("search_p99:upper", "R1M", 4.0, "ms", "quiet client"),
            Measurement::new("t1_daemon_share", "R1M", 12.0, "s", "run 1"),
            Measurement::new("t1_daemon_share", "R1M", 9.0, "s", "run 2 (a later pass does not hide the miss)"),
        ];
        let (rows, _) = evaluate(&ms, Scale::R1m, Mode::Ref);
        let row = |id: &str| rows.iter().find(|r| r.budget.id == id).unwrap().clone();
        assert_eq!(row("footprint_peak").measured.unwrap().value, 300.0);
        assert_eq!(row("search_p99").measured.unwrap().value, 4.0);
        assert_eq!(row("search_p99").status, Status::Pass);
        let share = row("t1_daemon_share");
        assert_eq!(share.measured.as_ref().unwrap().value, 12.0, "exact ids gate with the worst value");
        assert_eq!(share.measured.unwrap().note, "run 1 [worst of 2 values: 12.00, 9.00]");
        assert_eq!(share.status, Status::Miss);
    }

    /// The daemon log of a `main`-lane full T1 at R1M (gate round 1, abbreviated to three shards).
    const T1_LOG: &str = "\
2026-12-07 09:33:02.477 [1] gleisdreieckd 0.1.0 (build 0.1.0) serving /ws on /run/x.sock (pid 62909)
2026-12-07 09:33:05.540 [2] index: T0 walk 3054 ms: 50004 packages, 1502 .bzl, 91110 dirs, 3896053 entries, 0 errors
2026-12-07 09:33:24.509 [3] index: package list differs from T0: 0 only in Bazel's list (symlinked dirs?), 3 only in T0
2026-12-07 09:33:28.438 [4] index: shard 0 attempt 1 (3000 packages) exit Some(3) Final after 3694 ms (Bazel 3692 ms), 51296331 output bytes
2026-12-07 09:33:28.494 [5] index: shard 0: 4 packages failed (Some(\"ERROR: Traceback (most recent call last):\"))
2026-12-07 09:33:31.873 [6] index: shard 1 attempt 2 (3000 packages) exit Some(3) Final after 3149 ms (Bazel 3148 ms), 51437690 output bytes
2026-12-07 09:33:35.238 [8] index: shard 2 attempt 3 (3000 packages) exit Some(0) Final after 3044 ms (Bazel 3043 ms), 51436682 output bytes
2026-12-07 09:33:42.870 [24] index: full T1 //... committed as generation 2 in 7632 ms (commit), 50001 packages
2026-12-07 09:40:00.000 [25] index: shard 0 attempt 1 (10 packages) exit Some(0) Final after 1000 ms (Bazel 900 ms), 1 output bytes
2026-12-07 09:40:00.500 [26] index: full T1 @@rules_x//... committed as generation 3 in 100 ms (commit), 10 packages
2026-12-07 23:59:59.000 [27] index: full T1 cancelled; resumable
2026-12-08 00:00:01.000 [28] index: shard 0 attempt 1 (5 packages) exit Some(0) Final after 1000 ms (Bazel 1000 ms), 1 output bytes
2026-12-08 00:00:02.500 [29] index: full T1 //... committed as generation 4 in 400 ms (commit), 5 packages
";

    #[test]
    fn daemon_share_from_the_log() {
        assert_eq!(log_ts_ms("1970-01-01 00:00:01.250 x"), Some(1250));
        assert_eq!(log_ts_ms("2026-12-08 00:00:00.000").unwrap() - log_ts_ms("2026-12-07 23:59:59.000").unwrap(), 1000);
        assert_eq!(
            log_ts_ms("2024-03-01 00:00:00.000").unwrap() - log_ts_ms("2024-02-28 00:00:00.000").unwrap(),
            2 * 86_400_000
        );
        assert_eq!(log_ts_ms("garbage"), None);
        let all = t1_shares(T1_LOG);
        assert_eq!(all.len(), 2, "external-repo T1s are not the //... row: {all:?}");
        let a = &all[0];
        assert_eq!(a.shards, 3);
        assert!((a.bazel_s - 9.883).abs() < 1e-9, "{a:?}");
        // First shard started at 28.438 - 3.694 = 24.744; commit line at 42.870.
        assert!((a.span_s - 18.126).abs() < 1e-9, "{a:?}");
        assert!((a.share_s() - 8.243).abs() < 1e-9, "{a:?}");
        assert!((a.commit_s - 7.632).abs() < 1e-9);
        assert!((a.package_list_s.unwrap() - 19.204).abs() < 1e-9, "T0 walk line -> first shard start");
        // A T1 across midnight after a cancel.
        let b = &all[1];
        assert_eq!((b.shards, b.package_list_s), (1, Some(1.0)));
        assert!((b.share_s() - 1.5).abs() < 1e-9, "{b:?}");
        let ms = share_measurements(T1_LOG, "R1M", "test");
        assert_eq!(ms[0].id, "t1_daemon_share");
        assert!((ms[0].value - 8.243).abs() < 1e-9, "the largest share gates");
        assert!(share_measurements("no T1 here\n", "R1M", "x").is_empty());
    }

    #[test]
    fn memory_and_quiet_parsers() {
        let fp = "======\nzsh [93649]: 64-bit    Footprint: 2310576 B (16384 bytes per page)\n======\n\nAuxiliary data:\n    \
phys_footprint: 2310576 B\n    phys_footprint_peak: 4310576 B\n";
        assert_eq!(parse_footprint(fp), Some((2_310_576, 4_310_576)));
        assert_eq!(parse_footprint("phys_footprint: 10 B\n"), Some((10, 10)));
        assert_eq!(parse_footprint("nothing"), None);
        assert_eq!(parse_load_avg("{ 1.77 1.90 2.00 }\n"), Some(1.77));
        assert_eq!(parse_load_avg("0.52 0.58 0.59 1/467 12345\n"), Some(0.52));
        assert_eq!(parse_load_avg(""), None);
        let ps = "  101  0.0 /usr/bin/zsh\n  202 87.5 /x/install/embedded_tools/jdk/bin/java -XX:+X -jar /o/A-server.jar \
--max_idle_secs=600\n  303  0,4 java -jar /p/A-server.jar\n";
        assert_eq!(parse_bazel_servers(ps), vec![(202, 87.5), (303, 0.4)]);
        if cfg!(target_os = "macos") {
            // proc_pid_rusage, not the `footprint` tool (G4-4: it hung system-wide and every call took the 5 s
            // timeout); the reader answers for this process and nothing for a pid that does not exist.
            let t = Instant::now();
            let r =
                proc_rusage(std::process::id()).flatten().expect("proc_pid_rusage reader (python3 + ctypes) on macOS");
            assert!(r.footprint > 0 && r.footprint_peak >= r.footprint && r.resident > 0, "{r:?}");
            assert_eq!(footprint_bytes(std::process::id()).map(|f| f.0 > 0), Some(true));
            assert_eq!(proc_rusage(u32::MAX >> 1), Some(None));
            assert_eq!(footprint_bytes(u32::MAX >> 1), None, "a gone pid does not fall back to the tool");
            assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
            assert!(!FOOTPRINT_HUNG.load(std::sync::atomic::Ordering::Relaxed), "the tool was not asked");
            assert!(load_avg_1m().is_some());
        }
        assert_eq!(
            parse_rusage_line("1048576 2097152 4194304"),
            Some(ProcRusage { footprint: 1 << 20, footprint_peak: 2 << 20, resident: 4 << 20 })
        );
        assert_eq!(parse_rusage_line("5 3 9").map(|r| r.footprint_peak), Some(5), "peak >= current");
        assert_eq!(parse_rusage_line("-"), None);
        assert_eq!(parse_rusage_line("0 0 0"), None);
        let me = std::process::id();
        let (bytes, _, kind) = budget_memory(me).unwrap();
        assert!(bytes > 0 && kind == if cfg!(target_os = "macos") { "footprint" } else { "RSS" });
        let st = sample_idle(me, 0.6, Duration::from_millis(100));
        assert!(st.rss_avg_kib > 0 && st.mem_avg.is_some(), "{st:?}");
        let q = quiet_measurements("R1M");
        assert!(q.iter().any(|m| m.id == "bazel_busy_servers"));
        let dir = tmp("quiet");
        let out = dir.join("q.tsv");
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(cli(&args(&["quiet", "--scale", "R1M", "--out", &out.display().to_string()])), 0);
        assert_ne!(quiet_state(&parse_results(&fs::read_to_string(&out).unwrap()).unwrap()), Quiet::Unknown);
        let log = dir.join("daemon.log");
        fs::write(&log, T1_LOG).unwrap();
        let o = out.display().to_string();
        assert_eq!(cli(&args(&["share", "--log", &log.display().to_string(), "--scale", "R1M", "--out", &o])), 0);
        assert!(fs::read_to_string(&out).unwrap().contains("t1_daemon_share\tR1M\t8.243"));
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
        let dir = tmp("sampler");
        fs::write(dir.join("blob"), vec![1u8; 100_000]).unwrap();
        let sampler = Sampler::start(std::process::id(), Some(dir.clone()));
        std::thread::sleep(Duration::from_millis(650));
        let peaks = sampler.stop();
        assert!(peaks.rss_kib > 0 && peaks.disk_bytes >= 100_000, "{peaks:?}");
        let (mem, kind) = peaks.mem.unwrap();
        assert!(mem > 0);
        let hung = FOOTPRINT_HUNG.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(kind, if cfg!(target_os = "macos") && !hung { "footprint" } else { "RSS" });
        let ms = memory_measurements(&peaks, "footprint_peak:bound", "rss_peak:bound", "R1M", "test");
        assert_eq!(ms.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["footprint_peak:bound", "rss_peak:bound"]);
        assert_eq!(Sampler::start(0, None).stop(), Peaks::default(), "pid 0 samples nothing");
        let _ = fs::remove_dir_all(dir);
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
        let mut s = BazelSetup {
            bazel: "bazel".into(),
            workspace: "/ws".into(),
            output_user_root: "/our".into(),
            qob_output_base: "/our/qob".into(),
            format: T1Format::Proto,
            watchfs: false,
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
        assert!(main.contains(&"--output=streamed_proto".to_string()), "the daemon's format (WP29) by default");
        assert!(INDEX_ATTRS.ends_with(",generator_function,data,outs,out"));
        assert!(!main.iter().chain(&qob).any(|a| a == "--watchfs"));
        s.watchfs = true;
        s.format = T1Format::Json;
        assert!(s.t1_args(Lane::Main, q).contains(&"--watchfs".to_string()));
        assert!(s.probe_args("a/b").contains(&"--watchfs".to_string()), "probe and shards agree (no re-scan)");
        assert!(!s.t1_args(Lane::Qob, q).contains(&"--watchfs".to_string()), "qob is never the user's server");
        assert!(s.t1_args(Lane::Main, q).contains(&"--output=streamed_jsonproto".to_string()));
        let dir = tmp("shards");
        let pk: Vec<String> = (0..7).map(|i| format!("a/p{i}")).collect();
        let files = write_shards(&pk, 3, &dir).unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(fs::read_to_string(&files[2]).unwrap(), "kind(rule, set(//a/p6:all))\n");
        let _ = fs::remove_dir_all(dir);
    }

    fn script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
        let mut perm = fs::metadata(path).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perm, 0o755);
        fs::set_permissions(path, perm).unwrap();
    }

    #[test]
    fn tax_with_a_fake_bazel_and_decoder() {
        let dir = tmp("tax");
        let log = dir.join("argv.log");
        // Bazel: shard queries print 1000 bytes, probes a label, `info` a heap size; every argv is logged.
        script(
            &dir.join("bazel"),
            &format!(
                "echo \"$*\" >> {log}\ncase \"$*\" in\n  *--query_file=*) head -c 1000 /dev/zero ;;\n  *used-heap*) \
echo 123MB ;;\n  *' query '*) echo //a/p1:x ;;\nesac\nexit 0\n",
                log = log.display()
            ),
        );
        // The decoder: reads stdin and reports like t1_sink (20 ms CPU per shard).
        script(
            &dir.join("t1_sink"),
            "n=$(wc -c | tr -d ' ')\necho \"{\\\"bytes\\\":$n,\\\"targets\\\":3,\\\"invalid\\\":0,\\\"decode_ms\\\":1.5,\\\"cpu_ms\\\":20}\"\n",
        );
        let mut setup = BazelSetup {
            bazel: dir.join("bazel"),
            workspace: dir.clone(),
            output_user_root: dir.join("our"),
            qob_output_base: dir.join("our/qob"),
            format: T1Format::Proto,
            watchfs: false,
        };
        let pk: Vec<String> = (0..5).map(|i| format!("a/p{i}")).collect();
        let decoder = dir.join("t1_sink");
        let ms =
            tax(&setup, &pk, 2, 1, "a/p1", &[Lane::Main, Lane::Qob], &dir.join("w"), "1000", Some(&decoder)).unwrap();
        let get = |ms: &[Measurement], id: &str| ms.iter().find(|m| m.id == id).cloned();
        for id in [
            "t1_full_qob_cold:bound",
            "t1_full_qob_warm:bound",
            "t1_full_main:bound",
            "main_tax",
            "main_tax_qob",
            "bazel_heap_main_mb",
        ] {
            assert!(get(&ms, id).is_some(), "{id} missing: {ms:?}");
        }
        assert_eq!(get(&ms, "bazel_heap_qob_mb").unwrap().value, 123.0);
        // 3 shards × 20 ms per run; the worst of 4 runs (2 lanes × cold/warm).
        let d = get(&ms, "t1_decode_cpu").unwrap();
        assert!((d.value - 0.06).abs() < 1e-9, "{d:?}");
        assert!(d.note.contains("worst of 4 runs") && d.note.contains("9 targets"), "{}", d.note);
        assert_eq!(get(&ms, "t1_query_bytes").unwrap().value, 0.003);
        let argv = fs::read_to_string(&log).unwrap();
        assert!(argv.lines().filter(|l| l.contains("--query_file=")).all(|l| l.contains("--output=streamed_proto")));
        assert!(!argv.contains("--watchfs"));
        // --watchfs (INFO): main-lane ids get a suffix and never fill a gated row; no decoder: no decoding row.
        setup.watchfs = true;
        let ms = tax(&setup, &pk, 2, 1, "a/p1", &[Lane::Main], &dir.join("w"), "1000", None).unwrap();
        assert!(get(&ms, "main_tax_watchfs").is_some() && get(&ms, "t1_full_main_watchfs:bound").is_some());
        assert!(get(&ms, "main_tax").is_none() && get(&ms, "t1_decode_cpu").is_none());
        let (rows, _) = evaluate(&ms, Scale::R1m, Mode::Ref);
        assert!(rows.iter().find(|r| r.budget.id == "main_tax").unwrap().status == Status::Pending);
        assert!(fs::read_to_string(&log).unwrap().lines().any(|l| l.contains("--watchfs") && l.contains(" query ")));
        // A decoder that prints nothing is an error, not a silent zero.
        script(&decoder, "cat > /dev/null\n");
        setup.watchfs = false;
        assert!(tax(&setup, &pk, 2, 1, "a/p1", &[Lane::Main], &dir.join("w"), "1000", Some(&decoder)).is_err());
        assert_eq!(
            parse_decoded("noise\n{\"bytes\":10,\"targets\":2,\"invalid\":1,\"decode_ms\":1.0,\"cpu_ms\":null}\n"),
            Some(Decoded { bytes: 10, targets: 2, invalid: 1, decode_ms: 1.0, cpu_ms: None })
        );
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
            let mut status_calls = 0u64;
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
                    "status" => {
                        // Every reading adds 10 editor requests at <= 200 us and one each at <= 3 ms and <= 6 ms.
                        status_calls += 1;
                        let n = status_calls;
                        let mut b = vec![0u64; 17];
                        b[3] = 10 * n;
                        b[13] = n;
                        b[16] = n;
                        serde_json::json!({"r": {"daemon": {"rss_mb": 1, "latency": [
                            {"class": "search", "count": 1, "buckets": [1]},
                            {"class": "editor", "count": 12 * n, "max_us": 5_800, "run_max_us": 5_700, "buckets": b}
                        ]}}})
                    }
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
        let idle = wait_idle(&mut c, "/ws", Duration::from_secs(5)).unwrap();
        assert!((0.4..2.0).contains(&idle), "no jobs, not busy: idle after the second reading ({idle} s)");
        let suite = run_suite(&mut c, &corpus, "/ws", 40, 1);
        assert_eq!(suite.search.len(), 40);
        assert_eq!(suite.rdeps.errors as usize, suite.rdeps.len(), "error replies are counted");
        let ms = suite_measurements(&suite, "100");
        for id in ["search_p50", "search_p99", "lookup_cold", "lookup_cached", "complete_tree_p99", "graph_rdeps1_p99"]
        {
            let m = ms.iter().find(|m| m.id == id).unwrap();
            assert!(m.value > 0.0 && m.value < 1000.0, "{id}: {}", m.value);
        }
        let before = daemon_latency(&mut c, "editor").unwrap();
        let h = under_load(&mut c, &corpus, "/ws", Duration::from_secs(5)).unwrap();
        assert!(h.len() >= 50);
        let after = daemon_latency(&mut c, "editor").unwrap().unwrap();
        assert!(daemon_latency(&mut c, "nope").unwrap().is_none());
        let w = latency_window(before.as_ref(), &after);
        assert_eq!((w.count, w.over_3ms, w.over_5ms), (12, 1, 1), "{w:?}");
        let ms = editor_window_measurements(&w, "100", "during sync");
        assert_eq!(ms[0].id, "editor_under_load_p99");
        assert_eq!(ms[0].value, 6.0, "p99 of 12 requests is the largest: bucket bound 6 ms");
        assert!(ms[0].note.contains("12 editor-class requests, daemon side") && ms[0].note.contains("run 0/5700"));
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
            "status",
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

    fn lat(buckets: &[(usize, u64)], max_us: u32) -> gd_proto::ClassLatency {
        let mut b = vec![0u64; gd_proto::LATENCY_BOUNDS_US.len() + 1];
        for (i, n) in buckets {
            b[*i] = *n;
        }
        gd_proto::ClassLatency { class: "editor".into(), buckets: b, max_us, ..Default::default() }
    }

    #[test]
    fn daemon_side_editor_window_gates_the_row() {
        // G3-5: the round trip alone left the row UB-OVER; the daemon-side window is the row's own definition.
        let idx = |us: u32| gd_proto::latency_bucket(u64::from(us));
        let before = lat(&[(idx(200), 500), (idx(6_000), 7)], 6_000);
        // Window: 970 fast requests, 29 at <= 3 ms, 1 at <= 4 ms: p99 is the 3 ms bound -> PASS.
        let after = lat(&[(idx(200), 1_470), (idx(3_000), 29), (idx(4_000), 1), (idx(6_000), 7)], 6_000);
        let w = latency_window(Some(&before), &after);
        assert_eq!((w.count, w.p99_us, w.over_3ms, w.over_5ms), (1_000, 3_000, 1, 0), "{w:?}");
        let mut ms = editor_window_measurements(&w, "R1M", "T2");
        ms.push(Measurement::new("editor_under_load_p99:upper", "R1M", 12.0, "ms", "client round trip"));
        let (rows, extra) = evaluate(&ms, Scale::R1m, Mode::Ref);
        let row = rows.iter().find(|r| r.budget.id == "editor_under_load_p99").unwrap();
        assert_eq!(row.status, Status::Pass, "the exact daemon-side value wins over the round trip");
        assert_eq!(row.measured.as_ref().unwrap().value, 3.0);
        assert!(extra.iter().any(|m| m.id == "editor_under_load_over_3ms" && m.value == 1.0));
        // 20 of 1 000 over 3 ms: p99 in the 4 ms bucket -> MISS.
        let after = lat(&[(idx(200), 1_480), (idx(4_000), 20), (idx(6_000), 7)], 6_000);
        let ms = editor_window_measurements(&latency_window(Some(&before), &after), "R1M", "T2");
        let (rows, _) = evaluate(&ms, Scale::R1m, Mode::Ref);
        assert_eq!(rows.iter().find(|r| r.budget.id == "editor_under_load_p99").unwrap().status, Status::Miss);
        // p99 in the overflow bucket (> 1 s): the largest value since start stands in for it.
        let w = latency_window(None, &lat(&[(gd_proto::LATENCY_BOUNDS_US.len(), 5)], 1_700_000));
        assert_eq!(w.p99_us, 1_700_000);
        // An empty window fills nothing.
        assert!(editor_window_measurements(&latency_window(Some(&before), &before), "R1M", "x").is_empty());
    }

    /// A scripted client: `reply(method, call number of that method)`.
    struct Scripted<F: FnMut(&str, usize) -> serde_json::Value>(F, BTreeMap<String, usize>);

    impl<F: FnMut(&str, usize) -> serde_json::Value> RpcClient for Scripted<F> {
        fn call(&mut self, method: &str, _p: &serde_json::Value, _d: u32) -> Result<Reply, String> {
            let n = self.1.entry(method.to_string()).or_default();
            let r = (self.0)(method, *n);
            *n += 1;
            Ok(Reply { bytes: 0, result: Some(r), error: None })
        }
    }

    #[test]
    fn bench_root_open_allows_a_real_t2() {
        let o = bench_root_open("/ws");
        assert!(o.trusted && o.grants.bazel && o.grants.project_write, "T2 without project.write is query-only");
        assert!(
            o.settings.large_repo_targets > 101_840,
            "the R100k full scope (closure ≈ 101 840) must not be TooLarge"
        );
    }

    #[test]
    fn index_open_waits_for_a_served_index() {
        // G4-7: the store opens on the first root.open; complete only once stats say so and a search returns hits.
        let corpus = Corpus { labels: vec!["//a/b:server".into()], ..Default::default() };
        let mut c = Scripted(
            |m: &str, n: usize| match m {
                "index.stats" => serde_json::json!({"t1_complete": n >= 2}),
                "target.search" => {
                    serde_json::json!({"items": if n >= 1 { vec![serde_json::json!({})] } else { vec![] }})
                }
                _ => serde_json::json!({}),
            },
            BTreeMap::new(),
        );
        let m = index_open(&mut c, "/ws", &corpus, "R1M", Duration::from_secs(5)).unwrap();
        assert_eq!((m.id.as_str(), m.scale.as_str(), m.unit.as_str()), ("index_open", "R1M", "s"));
        assert_eq!(c.1.get("index.stats"), Some(&4), "polled until complete and a search answered");
        assert!(m.note.contains("target.search \"server\" answered with 1 hits"), "{}", m.note);
        let mut never = Scripted(|_: &str, _: usize| serde_json::json!({"t1_complete": false}), BTreeMap::new());
        assert!(index_open(&mut never, "/ws", &corpus, "R1M", Duration::from_millis(50)).is_err());
    }

    #[test]
    fn harness_steady_lines_do_not_gate_the_steady_rows() {
        // G3-7: the harness's steady step sampled the test process that had just built T1 (551 MiB RSS).
        let text = "{\"id\":\"rss_steady\",\"value\":551.0,\"unit\":\"MiB\",\"note\":\"index open after a restart\"}\n\
                    {\"id\":\"footprint_steady\",\"value\":269.0,\"unit\":\"MiB\",\"note\":\"same moment\"}\n\
                    rss_steady\tR1M\t300\tMiB\tfresh daemon\n";
        let ms = parse_results(text).unwrap();
        assert_eq!(ms[0].id, "rss_steady_harness");
        assert!(ms[0].note.contains("WP23 harness test process"));
        let (rows, extra) = evaluate(&ms, Scale::R1m, Mode::Ref);
        let row = |id: &str| rows.iter().find(|r| r.budget.id == id).unwrap().clone();
        assert_eq!(row("rss_steady").measured.unwrap().value, 300.0);
        assert_eq!(row("rss_steady").status, Status::Pass);
        assert_eq!(row("footprint_steady").status, Status::Pending);
        assert!(extra.iter().any(|m| m.id == "rss_steady_harness" && m.value == 551.0));
        assert!(extra.iter().any(|m| m.id == "footprint_steady_harness"));
    }

    #[test]
    fn ensure_times_with_a_fake_engine() {
        let dir = tmp("ensure");
        let engine = dir.join("engine");
        // ensure: starts a background "daemon" (sleep) once per HOME, 20 ms to socket ready; stop needs --force
        // while the fresh daemon still runs its first job (like the real engine).
        script(
            &engine,
            r#"case "$1" in
print-meta) echo '{"ok":true}' ;;
ensure)
  if [ -f "$HOME/pid" ]; then echo "{\"ok\":true,\"pid\":$(cat "$HOME/pid"),\"started\":false}"; exit 0; fi
  sleep 0.02; sleep 30 >/dev/null 2>&1 & echo $! > "$HOME/pid"
  echo "{\"ok\":true,\"pid\":$(cat "$HOME/pid"),\"started\":true}" ;;
stop)
  case " $* " in *" --force "*) kill "$(cat "$HOME/pid")"; rm -f "$HOME/pid"; echo '{"ok":true}' ;;
  *) echo '{"ok":false,"message":"Busy"}' ;; esac ;;
esac
"#,
        );
        let homes = dir.join("homes");
        let e = ensure_times(&engine, Path::new("/ws"), &homes, 3, 2).unwrap();
        assert_eq!((e.cold_ms.len(), e.running_ms.len()), (3, 6));
        assert!(e.cold_ms.iter().all(|ms| *ms >= 20.0), "{:?}", e.cold_ms);
        assert!(e.first_exec_ms > 0.0);
        assert!(!homes.join("h0").exists() && !homes.join("h2").exists(), "every HOME is removed");
        let ms = ensure_measurements(&e, "R1M");
        let ids: Vec<&str> = ms.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["ensure_first_exec", "ensure_cold", "ensure_running"]);
        assert!(ms[1].note.starts_with("median of 3 runs, worst "), "{}", ms[1].note);
        let (rows, _) = evaluate(&ms, Scale::R1m, Mode::Ref);
        assert_eq!(rows.iter().find(|r| r.budget.id == "ensure_cold").unwrap().status, Status::Pass);
        // A running daemon is not a cold start.
        let busy = dir.join("busy");
        fs::create_dir_all(busy.join("h0")).unwrap();
        script(
            &dir.join("engine2"),
            "case \"$1\" in ensure) echo '{\"ok\":true,\"pid\":1,\"started\":false}';; esac\n",
        );
        let err = ensure_times(&dir.join("engine2"), Path::new("/ws"), &busy, 1, 0).unwrap_err();
        assert!(err.contains("found a running daemon"), "{err}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn ensure_measurement_medians() {
        let e = EnsureTimes { first_exec_ms: 290.0, cold_ms: vec![449.0, 49.0, 105.0], running_ms: vec![5.0, 11.0] };
        let ms = ensure_measurements(&e, "R1M");
        assert_eq!(ms[1].value, 105.0);
        assert!(ms[1].note.contains("worst 449 ms") && ms[1].note.contains("[449, 49.00, 105]"), "{}", ms[1].note);
        assert_eq!(ms[2].value, 8.0);
        assert!(ensure_measurements(&EnsureTimes::default(), "R1M").len() == 1);
    }

    /// (Ref, manual) The settle curve behind [`STEADY_SETTLE_S`]: footprint and RSS of a running daemon every 2 s.
    /// `GD_BENCH_PID=<daemon pid> [GD_BENCH_SECONDS=180] cargo test -p daemon-e2e perf_steady_settle_curve --
    /// --ignored --nocapture`, started right after the last job (or the suite) finished.
    #[test]
    #[ignore = "needs a running daemon: GD_BENCH_PID"]
    fn perf_steady_settle_curve() {
        let pid: u32 = std::env::var("GD_BENCH_PID").expect("GD_BENCH_PID").parse().unwrap();
        let secs: u64 = std::env::var("GD_BENCH_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(180);
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(secs) {
            let fp = budget_memory(pid).map_or(f64::NAN, |m| mib(m.0));
            let rss = pid_rss_kib(pid).map_or(f64::NAN, |k| k as f64 / 1024.0);
            println!(
                "t={:>4} s footprint {fp:.1} MiB rss {rss:.1} MiB load {:?}",
                t.elapsed().as_secs(),
                load_avg_1m()
            );
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    /// (Ref, manual; G4-4) Cost of one memory sample of a process: [`proc_rusage`] (the reader of every memory row)
    /// vs. the `footprint` tool (5 s timeout) vs. `ps` RSS. `[GD_BENCH_PID=<pid>] cargo test -p daemon-e2e
    /// perf_memory_sample_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual timing"]
    fn perf_memory_sample_cost() {
        let pid: u32 = std::env::var("GD_BENCH_PID").ok().and_then(|s| s.parse().ok()).unwrap_or(std::process::id());
        let t = Instant::now();
        let first = proc_rusage(pid).flatten();
        let first_ms = t.elapsed().as_secs_f64() * 1e3;
        let mut v: Vec<f64> = (0..200)
            .map(|_| {
                let t = Instant::now();
                assert!(proc_rusage(pid).flatten().is_some());
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        println!(
            "proc_rusage: first {first_ms:.1} ms (reader start), then median {:.3} ms, max {:.3} ms over 200; {first:?}",
            median(&mut v.clone()),
            v.iter().copied().fold(0.0, f64::max)
        );
        let mut ps: Vec<f64> = (0..20)
            .map(|_| {
                let t = Instant::now();
                let out = Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().unwrap();
                assert!(out.status.success());
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        println!("ps rss: median {:.1} ms over 20", median(&mut ps));
        let mut cmd = Command::new("footprint");
        cmd.args(["--noCategories", "-f", "bytes", &pid.to_string()]);
        let t = Instant::now();
        let tool = output_within(cmd, FOOTPRINT_TIMEOUT).map(|o| parse_footprint(&o));
        println!("footprint tool: {:.0} ms, {tool:?} (Err(true) = timed out)", t.elapsed().as_secs_f64() * 1e3);
        v.sort_by(f64::total_cmp);
        assert!(median(&mut v) < 5.0);
    }

    /// (Ref, manual) `ensure` cold/running with the WP27 policy against a real engine:
    /// `GD_BENCH_ENGINE=<target>/daemon/gleisdreieckd [GD_BENCH_WS=<workspace>] cargo test -p daemon-e2e
    /// perf_ensure_cold -- --ignored --nocapture` (budgets: cold 500 ms, running 300 ms).
    #[test]
    #[ignore = "needs a built engine: GD_BENCH_ENGINE"]
    fn perf_ensure_cold() {
        let engine = PathBuf::from(std::env::var("GD_BENCH_ENGINE").expect("GD_BENCH_ENGINE"));
        let dir = PathBuf::from(format!("/tmp/gd-ens-{}", std::process::id()));
        let ws = std::env::var("GD_BENCH_WS").map(PathBuf::from).unwrap_or_else(|_| {
            let ws = dir.join("ws");
            fs::create_dir_all(&ws).unwrap();
            fs::write(ws.join("MODULE.bazel"), "").unwrap();
            ws
        });
        let e = ensure_times(&engine, &ws, &dir.join("h"), 5, 3).unwrap();
        for m in ensure_measurements(&e, "perf") {
            println!("{} = {:.1} {} ({})", m.id, m.value, m.unit, m.note);
        }
        let _ = fs::remove_dir_all(&dir);
        assert!(median(&mut e.cold_ms.clone()) <= 500.0 && median(&mut e.running_ms.clone()) <= 300.0, "{e:?}");
    }

    #[test]
    fn slow_helpers_time_out() {
        let mut quick = Command::new("sh");
        quick.args(["-c", "echo hi"]);
        assert_eq!(output_within(quick, Duration::from_secs(5)).unwrap(), "hi\n");
        let mut slow = Command::new("sleep");
        slow.arg("5");
        let t = Instant::now();
        assert_eq!(output_within(slow, Duration::from_millis(100)), Err(true));
        assert!(t.elapsed() < Duration::from_secs(2));
        assert_eq!(output_within(Command::new("/nonexistent/x"), Duration::from_secs(1)), Err(false));
    }
}
