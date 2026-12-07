//! `cargo xtask gen-scale` (WP27, docs/DESIGN-v3-daemon.md §12.3): deterministic synthetic Bazel workspaces and the
//! matching Bazel outputs (query NDJSON, BEP JSON, aspect info files) for the v3 daemon scale benchmarks, without
//! running Bazel.
//!
//! ```text
//! cargo run -p xtask -- gen-scale --out <dir> --targets 1000000 [--profile bare|realistic] [--packages <n>]
//!     [--seed 1] [--deps-avg 8] [--srcs-avg 4] [--label-len 50] [--depth 3..6] [--kinds lib:70,bin:10,test:20]
//!     [--build-bazel-ratio 0.95] [--macro-ratio 0.2] [--glob-ratio 0.5] [--select-ratio 0.1]
//!     [--huge-package 100000] [--ext-repos 50 --ext-targets 20000] [--closure-ratio 0.05] [--manual-ratio 0.02]
//!     [--no-ide-ratio 0.01] [--bzl-files 1500 --bzl-depth 3] [--broken-packages 0] [--with-sources]
//!     [--emit workspace|query-ndjson|bep-json|infos|all[,…]] [--bazel-version 8.2.0] [--threads <n>] [--force]
//! cargo run -p xtask -- gen-scale --compare <generated.ndjson> <bazel.ndjson>   (structural + value diff)
//! cargo run -p xtask -- gen-scale --compare-lines <a> <b>                         (same set of lines)
//! cargo run -p xtask -- gen-scale --digest <file.ndjson>                          (normalised digest, record count)
//! ```
//!
//! Output layout under `--out`:
//! - `workspace/` (`--emit workspace`): `MODULE.bazel`, `.bazelversion`, `.bazelignore`, `tools/defs.bzl` (rules
//!   `lib`/`bin`/`my_test` with `srcs deps runtime_deps data importpath outs` + `main_class main test_class`, macros
//!   `group` and `bulk`), `tools/ide.bzl` (the `ide` aspect of the scale research), `tools/bzl/l<k>/f<n>.bzl` (the
//!   `.bzl` load DAG), the packages, `third_party/ext/ext_<r>/` (local modules, `local_path_override`).
//! - `query/` (`--emit query-ndjson`): `main.ndjson` (exactly what `bazel query 'kind(rule, //...)'` prints with the
//!   T1 flags of §5.4.2 and `INDEX_ATTRS`, in package order, records sorted by name inside a package),
//!   `packages.tsv` (`path \t byte offset \t byte length \t records` into `main.ndjson`, for `fake-bazel`),
//!   `packages.txt` (`bazel query //... --output=package`), `broken.txt`, `ext/<repo>.ndjson`.
//! - `bep/sync.json` (`--emit bep-json`): the BEP JSON stream of an `intellij-info` aspect build over `//...`
//!   (single-line `pattern` event, `namedSetOfFiles` + `targetConfigured`/`targetCompleted` per target). Paths use the
//!   `$EXEC_ROOT` placeholder of the recorded fixtures.
//! - `infos/bazel-out/darwin_arm64-fastbuild/bin/<pkg>/<hash>.<name>.intellij-info.txt` (`--emit infos`, E-32): one
//!   `TargetIdeInfo` JSON per target, in the format of the patched aspect (`gd_sync::info`).
//! - `manifest.json`: parameters and counts (deterministic; timings go to stdout only).
//!
//! Determinism: every package is generated from its own generator state, derived from `(seed, package index)` with
//! the `gd_core::testutil::Lcg` algorithm (copied below: xtask must not add dependencies), so the output does not
//! depend on `--threads`. Memory is bounded (one package model at a time plus a bounded write queue; the largest
//! table is one `u64` per package). Source files are empty: no consumer reads their content.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

// ---------------------------------------------------------------------------------------------------------------
// Randomness
// ---------------------------------------------------------------------------------------------------------------

/// `gd_core::testutil::Lcg` (Knuth MMIX constants), copied verbatim so that xtask needs no new dependency.
#[derive(Debug, Clone)]
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    fn next_u32(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 32) as u32
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { self.next_u32() as usize % n }
    }

    /// `true` with probability `p`.
    fn chance(&mut self, p: f64) -> bool {
        p > 0.0 && f64::from(self.next_u32()) < p * 4_294_967_296.0
    }
}

/// SplitMix64 finaliser: stateless per-item hashing (names, kinds and counts of any package in O(1)).
fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn hash3(seed: u64, a: u64, b: u64, salt: u64) -> u64 {
    mix(seed ^ mix(a ^ mix(b ^ mix(salt))))
}

const SALT_PKG: u64 = 1;
const SALT_KIND: u64 = 2;
const SALT_NAME: u64 = 3;
const SALT_SKEW: u64 = 4;
const SALT_PATH: u64 = 5;
const SALT_LANG: u64 = 6;
const SALT_BUILD: u64 = 7;
const SALT_BZL: u64 = 8;

/// FNV-1a over bytes, 64 bit.
fn fnv64(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A sha256-shaped (64 hex digits) stand-in digest. Not cryptographic; deterministic.
fn hex64(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(64);
    for i in 0..4u64 {
        let _ = write!(s, "{:016x}", mix(fnv64(i, bytes)));
    }
    s
}

/// Java `String.hashCode` (= Starlark `hash()` on strings).
fn java_hash(s: &str) -> i32 {
    let mut h: i32 = 0;
    for u in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(i32::from(u as i16) & 0xffff);
    }
    h
}

// ---------------------------------------------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------------------------------------------

/// Rule kind of a generated target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Lib,
    Bin,
    Test,
}

impl Kind {
    fn rule(self) -> &'static str {
        match self {
            Kind::Lib => "lib",
            Kind::Bin => "bin",
            Kind::Test => "my_test",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Kind::Lib => "",
            Kind::Bin => "_main",
            Kind::Test => "_test",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Java,
    Go,
    Py,
    Cc,
}

impl Lang {
    fn ext(self) -> &'static str {
        match self {
            Lang::Java => "java",
            Lang::Go => "go",
            Lang::Py => "py",
            Lang::Cc => "cc",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Profile {
    Bare,
    Realistic,
}

/// What to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Emit {
    workspace: bool,
    query: bool,
    bep: bool,
    infos: bool,
}

/// Parsed command line (after the profile defaults are applied).
#[derive(Debug, Clone)]
struct Config {
    out: PathBuf,
    targets: usize,
    profile: Profile,
    packages: usize,
    seed: u64,
    deps_avg: usize,
    srcs_avg: usize,
    label_len: usize,
    depth: (usize, usize),
    kinds: Vec<(Kind, u64)>,
    build_bazel_ratio: f64,
    macro_ratio: f64,
    glob_ratio: f64,
    select_ratio: f64,
    huge_package: usize,
    ext_repos: usize,
    ext_targets: usize,
    closure_ratio: f64,
    manual_ratio: f64,
    no_ide_ratio: f64,
    bzl_files: usize,
    bzl_depth: usize,
    broken_packages: usize,
    with_sources: bool,
    emit: Emit,
    bazel_version: String,
    threads: usize,
    force: bool,
}

const USAGE: &str =
    "usage: gen-scale --out <dir> --targets <n> [--profile bare|realistic] [--packages <n>] [--seed <n>]
    [--deps-avg <n>] [--srcs-avg <n>] [--label-len <n>] [--depth <min>..<max>] [--kinds lib:70,bin:10,test:20]
    [--build-bazel-ratio <r>] [--macro-ratio <r>] [--glob-ratio <r>] [--select-ratio <r>] [--huge-package <n>]
    [--ext-repos <n>] [--ext-targets <n>] [--closure-ratio <r>] [--manual-ratio <r>] [--no-ide-ratio <r>]
    [--bzl-files <n>] [--bzl-depth <n>] [--broken-packages <n>] [--with-sources]
    [--emit workspace|query-ndjson|bep-json|infos|all[,...]] [--bazel-version <v>] [--threads <n>] [--force]
  gen-scale --compare <generated.ndjson> <bazel.ndjson>
  gen-scale --compare-lines <a> <b>
  gen-scale --digest <file.ndjson>";

fn parse_num<T: std::str::FromStr>(flag: &str, v: &str) -> Result<T, String> {
    v.parse().map_err(|_| format!("{flag}: invalid value {v:?}"))
}

fn parse_ratio(flag: &str, v: &str) -> Result<f64, String> {
    let r: f64 = parse_num(flag, v)?;
    if (0.0..=1.0).contains(&r) { Ok(r) } else { Err(format!("{flag}: {r} is not in 0..=1")) }
}

fn parse_kinds(v: &str) -> Result<Vec<(Kind, u64)>, String> {
    let mut out = Vec::new();
    for part in v.split(',').filter(|p| !p.is_empty()) {
        let (k, w) = part.split_once(':').ok_or_else(|| format!("--kinds: {part:?} is not kind:weight"))?;
        let kind = match k {
            "lib" => Kind::Lib,
            "bin" => Kind::Bin,
            "test" | "my_test" => Kind::Test,
            other => return Err(format!("--kinds: unknown kind {other:?} (lib, bin, test)")),
        };
        out.push((kind, parse_num::<u64>("--kinds", w)?));
    }
    if out.iter().all(|(_, w)| *w == 0) {
        return Err("--kinds: all weights are zero".into());
    }
    Ok(out)
}

fn parse_emit(v: &str) -> Result<Emit, String> {
    let mut e = Emit::default();
    for part in v.split(',').filter(|p| !p.is_empty()) {
        match part {
            "workspace" => e.workspace = true,
            "query-ndjson" => e.query = true,
            "bep-json" => e.bep = true,
            "infos" => e.infos = true,
            "all" => e = Emit { workspace: true, query: true, bep: true, infos: true },
            other => return Err(format!("--emit: unknown mode {other:?}")),
        }
    }
    Ok(e)
}

impl Config {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut out = None;
        let mut targets = None;
        let mut profile = Profile::Bare;
        let mut packages = None;
        let mut seed = 1u64;
        let mut deps_avg = 8;
        let mut srcs_avg = 4;
        let mut label_len = 50;
        let mut depth = (3, 6);
        let mut kinds = vec![(Kind::Lib, 70), (Kind::Bin, 10), (Kind::Test, 20)];
        let mut build_bazel_ratio = 0.95;
        let mut macro_ratio = 0.2;
        let mut glob_ratio = None;
        let mut select_ratio = None;
        let mut huge_package = None;
        let mut ext_repos = None;
        let mut ext_targets = None;
        let mut closure_ratio = 0.05;
        let mut manual_ratio = 0.02;
        let mut no_ide_ratio = 0.01;
        let mut bzl_files = None;
        let mut bzl_depth = 3;
        let mut broken_packages = 0;
        let mut with_sources = None;
        let mut emit = Emit { workspace: true, ..Emit::default() };
        let mut bazel_version = "8.2.0".to_string();
        let mut threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(4); // APFS: file creation scales to ~4 threads
        let mut force = false;

        let mut i = 0;
        while i < args.len() {
            let raw = args.get(i).map(String::as_str).unwrap_or_default();
            let (flag, inline) = match raw.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
                _ => (raw, None),
            };
            let boolean = matches!(flag, "--with-sources" | "--force" | "--help" | "-h");
            let value = if boolean {
                String::new()
            } else if let Some(v) = inline {
                v
            } else {
                i += 1;
                args.get(i).cloned().ok_or_else(|| format!("{flag} needs a value"))?
            };
            let v = value.as_str();
            match flag {
                "--help" | "-h" => return Err(USAGE.to_string()),
                "--out" => out = Some(PathBuf::from(v)),
                "--targets" => targets = Some(parse_num::<usize>(flag, v)?),
                "--profile" => {
                    profile = match v {
                        "bare" => Profile::Bare,
                        "realistic" => Profile::Realistic,
                        other => return Err(format!("--profile: unknown profile {other:?}")),
                    }
                }
                "--packages" => packages = Some(parse_num::<usize>(flag, v)?),
                "--seed" => seed = parse_num(flag, v)?,
                "--deps-avg" => deps_avg = parse_num(flag, v)?,
                "--srcs-avg" => srcs_avg = parse_num(flag, v)?,
                "--label-len" => label_len = parse_num(flag, v)?,
                "--depth" => {
                    let (a, b) = v.split_once("..").unwrap_or((v, v));
                    depth = (parse_num(flag, a)?, parse_num(flag, b)?);
                    if depth.0 == 0 || depth.0 > depth.1 {
                        return Err(format!("--depth: invalid range {v:?}"));
                    }
                }
                "--kinds" => kinds = parse_kinds(v)?,
                "--build-bazel-ratio" => build_bazel_ratio = parse_ratio(flag, v)?,
                "--macro-ratio" => macro_ratio = parse_ratio(flag, v)?,
                "--glob-ratio" => glob_ratio = Some(parse_ratio(flag, v)?),
                "--select-ratio" => select_ratio = Some(parse_ratio(flag, v)?),
                "--huge-package" => huge_package = Some(parse_num::<usize>(flag, v)?),
                "--ext-repos" => ext_repos = Some(parse_num::<usize>(flag, v)?),
                "--ext-targets" => ext_targets = Some(parse_num::<usize>(flag, v)?),
                "--closure-ratio" => closure_ratio = parse_ratio(flag, v)?,
                "--manual-ratio" => manual_ratio = parse_ratio(flag, v)?,
                "--no-ide-ratio" => no_ide_ratio = parse_ratio(flag, v)?,
                "--bzl-files" => bzl_files = Some(parse_num::<usize>(flag, v)?),
                "--bzl-depth" => bzl_depth = parse_num(flag, v)?,
                "--broken-packages" => broken_packages = parse_num(flag, v)?,
                "--with-sources" => with_sources = Some(true),
                "--emit" => emit = parse_emit(v)?,
                "--bazel-version" => bazel_version = v.to_string(),
                "--threads" => threads = parse_num::<usize>(flag, v)?.max(1),
                "--force" => force = true,
                other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
            }
            i += 1;
        }
        let out = out.ok_or_else(|| format!("--out is required\n{USAGE}"))?;
        let targets = targets.ok_or_else(|| format!("--targets is required\n{USAGE}"))?.max(1);
        let realistic = profile == Profile::Realistic;
        let with_sources = with_sources.unwrap_or(realistic);
        let glob_ratio = glob_ratio.unwrap_or(if realistic { 0.5 } else { 0.0 });
        if glob_ratio > 0.0 && !with_sources {
            return Err("--glob-ratio > 0 needs --with-sources (Bazel rejects empty globs)".into());
        }
        let packages = packages.unwrap_or(targets / 20).clamp(1, targets);
        let bzl_depth = bzl_depth.max(1);
        let bzl_files = bzl_files.unwrap_or((packages * 3 / 100).clamp(4, 5000)).max(bzl_depth);
        let ext_repos = ext_repos.unwrap_or(if realistic { 50 } else { 0 });
        let ext_targets = ext_targets.unwrap_or(if realistic { 20_000 } else { 0 });
        let (ext_repos, ext_targets) =
            if ext_repos == 0 || ext_targets == 0 { (0, 0) } else { (ext_repos.min(999), ext_targets.max(ext_repos)) };
        Ok(Config {
            out,
            targets,
            profile,
            packages,
            seed,
            deps_avg,
            srcs_avg: srcs_avg.min(9),
            label_len,
            depth,
            kinds,
            build_bazel_ratio,
            macro_ratio,
            glob_ratio,
            select_ratio: select_ratio.unwrap_or(if realistic { 0.1 } else { 0.0 }),
            huge_package: huge_package.unwrap_or(if realistic { 100_000 } else { 0 }),
            ext_repos,
            ext_targets,
            closure_ratio,
            manual_ratio,
            no_ide_ratio,
            bzl_files,
            bzl_depth,
            broken_packages,
            with_sources,
            emit,
            bazel_version,
            threads,
            force,
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Plan: O(1) addressing of every package and target
// ---------------------------------------------------------------------------------------------------------------

/// Path segment words per digit level: 16 words each, sorted and prefix-free, so that package index order equals
/// lexicographic path order (Bazel's `--output=package` order).
const LEVEL_WORDS: [[&str; 16]; 6] = [
    [
        "ads",
        "analytics",
        "billing",
        "build",
        "cloud",
        "commerce",
        "core",
        "data",
        "devices",
        "identity",
        "infra",
        "maps",
        "media",
        "mobile",
        "payments",
        "search",
    ],
    [
        "api", "backend", "client", "common", "config", "frontend", "gateway", "indexer", "ingest", "model", "monitor",
        "platform", "proto", "runtime", "server", "storage",
    ],
    [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet", "kilo", "lima",
        "mike", "november", "oscar", "papa",
    ],
    [
        "auth", "cache", "codec", "crypto", "events", "feeds", "graph", "jobs", "ledger", "logging", "metrics",
        "queue", "ranking", "rpc", "schema", "stream",
    ],
    [
        "base", "edge", "flow", "hub", "kit", "lab", "link", "node", "pipe", "pool", "port", "ring", "sink", "tap",
        "vault", "zone",
    ],
    [
        "arctic", "boreal", "coastal", "desert", "forest", "glacier", "island", "jungle", "lagoon", "meadow", "mesa",
        "prairie", "reef", "savanna", "tundra", "valley",
    ],
];

/// Trailing segments that make package depths vary (`--depth`).
const FILLERS: [&str; 8] = ["api", "impl", "internal", "java", "main", "src", "util", "v2"];

/// Target-name words.
const NAME_WORDS: [&str; 32] = [
    "account",
    "adapter",
    "audit",
    "batch",
    "bridge",
    "buffer",
    "catalog",
    "channel",
    "checkout",
    "cluster",
    "collector",
    "compactor",
    "controller",
    "dispatcher",
    "encoder",
    "exporter",
    "fetcher",
    "filter",
    "handler",
    "importer",
    "invoice",
    "loader",
    "manager",
    "mapper",
    "notifier",
    "parser",
    "planner",
    "profile",
    "reader",
    "resolver",
    "scheduler",
    "session",
];

/// Packages per dependency component (deps stay inside their component, plus the shared core).
const COMPONENT_PACKAGES: usize = 128;
/// Earlier packages a cross-package dependency may reach back inside a component.
const DEP_WINDOW: usize = 16;
/// Targets per package of an external repository.
const EXT_PER_PKG: usize = 20;
/// Name prefix of the targets of the `--huge-package` macro package.
const HUGE_PREFIX: &str = "gen";
/// Dependency chain length inside the huge package.
const HUGE_CHAIN: usize = 100;
/// The aspect id of the v2.1 sync (BEP, info file names).
const ASPECT: &str = "//.bazelbsp/config:aspect.bzl%intellij_aspect";
/// Configuration mnemonic used in BEP and info paths (a fixed value keeps the output host-independent).
const CFG_MNEMONIC: &str = "darwin_arm64-fastbuild";
/// Short configuration id in info keys.
const CFG_SHORT: &str = "00000f1";

#[derive(Debug)]
struct Plan {
    cfg: Config,
    n_pkg: usize,
    levels: u32,
    huge: Option<(usize, usize)>,
    n_reg: usize,
    base: usize,
    rem: usize,
    n_core: usize,
    broken_from: usize,
    kind_total: u64,
    bzl_per_level: Vec<usize>,
    ext_counts: Vec<usize>,
    sep: char,
    rule_hash: String,
    ext_rule_hash: String,
    cfg_id: String,
    /// `offsets[i]` = global ordinal of the first target of package `i` (len `n_pkg + 1`).
    offsets: Vec<u64>,
}

impl Plan {
    fn new(cfg: Config) -> Result<Self, String> {
        let n_pkg = cfg.packages;
        let mut levels = 2u32;
        while 16usize.checked_pow(levels).is_some_and(|cap| cap < n_pkg) {
            levels += 1;
        }
        let huge_n = cfg.huge_package.min(cfg.targets / 2);
        let has_huge = huge_n > 0 && n_pkg >= 2;
        let n_core = ((cfg.closure_ratio * n_pkg as f64).ceil() as usize).clamp(1, n_pkg);
        let reserved = n_core + usize::from(has_huge) + cfg.broken_packages;
        if cfg.broken_packages > 0 && reserved > n_pkg {
            return Err(format!(
                "--broken-packages {}: needs more packages ({n_pkg} = {n_core} core + huge + broken)",
                cfg.broken_packages
            ));
        }
        let broken_from = n_pkg - cfg.broken_packages.min(n_pkg);
        let huge = if has_huge {
            let span = broken_from.saturating_sub(n_core);
            let idx = if span == 0 { broken_from.saturating_sub(1) } else { n_core + span / 2 };
            Some((idx.min(n_pkg - 1), huge_n))
        } else {
            None
        };
        let (n_reg, regular_targets) = match huge {
            Some((_, n)) => (n_pkg - 1, cfg.targets - n),
            None => (n_pkg, cfg.targets),
        };
        if n_reg > regular_targets {
            return Err(format!("{n_reg} regular packages but only {regular_targets} targets for them"));
        }
        let base = regular_targets.checked_div(n_reg).unwrap_or(0);
        let rem = regular_targets.checked_rem(n_reg).unwrap_or(0);
        let kind_total = cfg.kinds.iter().map(|(_, w)| *w).sum();
        let mut bzl_per_level = vec![cfg.bzl_files / cfg.bzl_depth; cfg.bzl_depth];
        for slot in bzl_per_level.iter_mut().take(cfg.bzl_files % cfg.bzl_depth) {
            *slot += 1;
        }
        let ext_counts = (0..cfg.ext_repos)
            .map(|r| cfg.ext_targets / cfg.ext_repos + usize::from(r < cfg.ext_targets % cfg.ext_repos))
            .collect();
        let sep = if cfg.bazel_version.starts_with("6.") || cfg.bazel_version.starts_with("7.") { '~' } else { '+' };
        let rule_hash = hex64(DEFS_BZL.as_bytes());
        let ext_rule_hash = hex64(EXT_DEFS_BZL.as_bytes());
        let cfg_id = hex64(format!("{CFG_MNEMONIC}/{}", cfg.bazel_version).as_bytes());
        let mut plan = Plan {
            cfg,
            n_pkg,
            levels,
            huge,
            n_reg,
            base,
            rem,
            n_core,
            broken_from,
            kind_total,
            bzl_per_level,
            ext_counts,
            sep,
            rule_hash,
            ext_rule_hash,
            cfg_id,
            offsets: Vec::new(),
        };
        let mut offsets = Vec::with_capacity(n_pkg + 1);
        let mut acc = 0u64;
        for i in 0..n_pkg {
            offsets.push(acc);
            acc += plan.count(i) as u64;
        }
        offsets.push(acc);
        if acc != plan.cfg.targets as u64 {
            return Err(format!("internal: distributed {acc} targets instead of {}", plan.cfg.targets));
        }
        plan.offsets = offsets;
        Ok(plan)
    }

    fn is_huge(&self, i: usize) -> bool {
        self.huge.is_some_and(|(h, _)| h == i)
    }

    fn is_broken(&self, i: usize) -> bool {
        i >= self.broken_from
    }

    fn skew(&self, m: usize) -> usize {
        if self.base <= 1 {
            return 0;
        }
        let max = (self.base * 3 / 4).min(self.base - 1);
        (hash3(self.cfg.seed, m as u64, 0, SALT_SKEW) % (max as u64 + 1)) as usize
    }

    /// Targets in package `i` (exact total = `--targets`; pairs of packages trade targets for a skewed spread).
    fn count(&self, i: usize) -> usize {
        if let Some((h, n)) = self.huge
            && h == i
        {
            return n;
        }
        let r = match self.huge {
            Some((h, _)) if i > h => i - 1,
            _ => i,
        };
        let c = self.base + usize::from(r < self.rem);
        if r % 2 == 0 { if r + 1 < self.n_reg { c + self.skew(r / 2) } else { c } } else { c - self.skew(r / 2) }
    }

    fn path(&self, i: usize) -> String {
        let mut s = String::with_capacity(48);
        for lvl in 0..self.levels {
            let d = (i / 16usize.pow(self.levels - 1 - lvl)) % 16;
            if lvl > 0 {
                s.push('/');
            }
            s.push_str(LEVEL_WORDS[(lvl as usize).min(5)][d]);
        }
        let (lo, hi) = self.cfg.depth;
        let h = hash3(self.cfg.seed, i as u64, 0, SALT_PATH);
        let want = lo + (h % (hi - lo + 1) as u64) as usize;
        for e in 0..want.saturating_sub(self.levels as usize) {
            s.push('/');
            s.push_str(FILLERS[((h >> (8 + 3 * e)) % 8) as usize]);
        }
        s
    }

    fn lang(&self, i: usize) -> Lang {
        match hash3(self.cfg.seed, i as u64, 0, SALT_LANG) % 10 {
            0..=3 => Lang::Java,
            4 | 5 => Lang::Go,
            6 | 7 => Lang::Py,
            _ => Lang::Cc,
        }
    }

    fn build_name(&self, i: usize) -> &'static str {
        let p = (hash3(self.cfg.seed, i as u64, 0, SALT_BUILD) % 1_000_000) as f64 / 1_000_000.0;
        if p < self.cfg.build_bazel_ratio { "BUILD.bazel" } else { "BUILD" }
    }

    fn kind(&self, i: usize, k: usize) -> Kind {
        if self.is_huge(i) {
            return Kind::Lib;
        }
        let mut v = hash3(self.cfg.seed, i as u64, k as u64, SALT_KIND) % self.kind_total.max(1);
        for (kind, w) in &self.cfg.kinds {
            if v < *w {
                return *kind;
            }
            v -= w;
        }
        Kind::Lib
    }

    fn name(&self, i: usize, k: usize, path_len: usize) -> String {
        if self.is_huge(i) {
            return format!("{HUGE_PREFIX}_{k}");
        }
        let kind = self.kind(i, k);
        let digits = k.checked_ilog10().unwrap_or(0) as usize + 1;
        let want = self.cfg.label_len.saturating_sub(3 + path_len);
        let prefix_len = want.saturating_sub(1 + digits + kind.suffix().len()).max(3);
        let mut x = hash3(self.cfg.seed, i as u64, k as u64, SALT_NAME);
        let mut s = String::with_capacity(prefix_len + 8);
        loop {
            if !s.is_empty() {
                s.push('_');
            }
            s.push_str(NAME_WORDS[(x % 32) as usize]);
            x = mix(x);
            if s.len() + 3 >= prefix_len || s.len() > 80 {
                break;
            }
        }
        format!("{s}_{k}{}", kind.suffix())
    }

    fn component_start(&self, i: usize) -> usize {
        if i < self.n_core { 0 } else { self.n_core + (i - self.n_core) / COMPONENT_PACKAGES * COMPONENT_PACKAGES }
    }

    fn bzl_top(&self, i: usize) -> Option<(usize, usize)> {
        let lvl = self.bzl_per_level.len().checked_sub(1)?;
        let n = *self.bzl_per_level.get(lvl)?;
        if n == 0 { None } else { Some((lvl, i % n)) }
    }

    fn ext_name(&self, r: usize) -> String {
        format!("ext_{r:03}")
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Package model
// ---------------------------------------------------------------------------------------------------------------

/// A dependency as written in the BUILD file and as Bazel prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Dep {
    /// `:name`, `//pkg:name`, `@ext_000//p001:e7`.
    written: String,
    /// `@@//pkg:name`, `@@ext_000+//p001:e7`.
    canonical: String,
    /// `//pkg:name`, `@@ext_000+//p001:e7` (BEP / aspect form).
    display: String,
    /// Global ordinal of a main-repo target (BEP named sets); `None` for external targets.
    ordinal: Option<u64>,
}

#[derive(Debug, Clone)]
struct Target {
    k: usize,
    name: String,
    kind: Kind,
    srcs: Vec<String>,
    glob: Option<String>,
    deps: Vec<Dep>,
    select: Option<(Dep, Dep)>,
    runtime_deps: Vec<Dep>,
    data: Vec<String>,
    main: Option<String>,
    main_class: Option<String>,
    test_class: Option<String>,
    importpath: Option<String>,
    outs: Vec<String>,
    tags: Vec<&'static str>,
    /// `generator_name` (macro-created targets).
    generator: Option<(String, &'static str)>,
    line: usize,
    col: usize,
}

#[derive(Debug, Clone)]
struct Pkg {
    idx: usize,
    path: String,
    build_name: &'static str,
    build: String,
    targets: Vec<Target>,
    /// Source and data files to create (relative to the package); empty for the huge package (see `huge`).
    files: Vec<String>,
    broken: bool,
    /// Targets of the `--huge-package` package, generated on the fly by [`Plan::huge_target`] (bounded memory);
    /// `targets` is empty then. 0 for every other package.
    huge: usize,
}

fn camel(s: &str) -> String {
    s.split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default()
        })
        .collect()
}

impl Plan {
    fn main_dep(&self, from: usize, j: usize, k: usize, name: String, path: &str) -> Dep {
        let written = if j == from { format!(":{name}") } else { format!("//{path}:{name}") };
        Dep {
            written,
            canonical: format!("@@//{path}:{name}"),
            display: format!("//{path}:{name}"),
            ordinal: self.offsets.get(j).map(|o| o + k as u64),
        }
    }

    /// A library target of package `j` near `k0`, if any.
    fn lib_in(&self, from: usize, j: usize, k0: usize) -> Option<Dep> {
        if self.is_huge(j) || self.is_broken(j) && !self.is_broken(from) {
            return None;
        }
        let n = self.count(j);
        let path = self.path(j);
        for step in 0..4 {
            let k = k0.checked_sub(step)?;
            if k < n && self.kind(j, k) == Kind::Lib {
                return Some(self.main_dep(from, j, k, self.name(j, k, path.len()), &path));
            }
        }
        None
    }

    /// One dependency candidate for target `k` of package `i` (same package, component window, or core).
    fn pick_dep(&self, rng: &mut Lcg, i: usize, k: usize) -> Option<Dep> {
        let r = rng.below(100);
        let comp = self.component_start(i);
        if r < 35 && k > 0 {
            let kk = k - 1 - rng.below(k.min(8));
            return self.lib_in(i, i, kk);
        }
        let j = if r < 85 && i > comp {
            i - 1 - rng.below((i - comp).min(DEP_WINDOW))
        } else if i < self.n_core {
            if i == 0 {
                return if k > 0 { self.lib_in(i, i, k - 1 - rng.below(k.min(8))) } else { None };
            }
            rng.below(i)
        } else {
            rng.below(self.n_core)
        };
        let n = self.count(j);
        let kk = rng.below(n);
        self.lib_in(i, j, kk)
    }

    fn ext_dep(&self, rng: &mut Lcg) -> Option<Dep> {
        if self.ext_counts.is_empty() {
            return None;
        }
        let r = rng.below(self.ext_counts.len());
        let t = rng.below(*self.ext_counts.get(r)?);
        let p = t / EXT_PER_PKG;
        let repo = self.ext_name(r);
        Some(Dep {
            written: format!("@{repo}//p{p:03}:e{t}"),
            canonical: format!("@@{repo}{}//p{p:03}:e{t}", self.sep),
            display: format!("@@{repo}{}//p{p:03}:e{t}", self.sep),
            ordinal: None,
        })
    }

    fn package(&self, i: usize) -> Pkg {
        let path = self.path(i);
        let build_name = self.build_name(i);
        let broken = self.is_broken(i);
        let n = self.count(i);
        if self.is_huge(i) {
            return self.huge_package(i, path, build_name, n);
        }
        let lang = self.lang(i);
        let ext = lang.ext();
        let mut rng = Lcg::new(hash3(self.cfg.seed, i as u64, 0, SALT_PKG));
        // Macro groups: consecutive targets, 2–5 per call, about `--macro-ratio` of all targets.
        let f = self.cfg.macro_ratio;
        let p_start = if f >= 1.0 { 1.0 } else { f / (3.5 - 2.5 * f) };
        let mut group_of = vec![usize::MAX; n];
        let mut groups: Vec<(usize, usize)> = Vec::new();
        let mut k = 0;
        while k < n {
            if n - k >= 2 && rng.chance(p_start) {
                let len = (2 + rng.below(4)).min(n - k);
                for slot in group_of.iter_mut().skip(k).take(len) {
                    *slot = groups.len();
                }
                groups.push((k, len));
                k += len;
            } else {
                k += 1;
            }
        }
        let mut targets = Vec::with_capacity(n);
        let mut files = Vec::new();
        let last_seg = path.rsplit('/').next().unwrap_or("pkg").to_string();
        for k in 0..n {
            let kind = self.kind(i, k);
            let name = self.name(i, k, path.len());
            let n_srcs = if self.cfg.srcs_avg == 0 { 0 } else { 1 + rng.below(2 * self.cfg.srcs_avg - 1) };
            let mut srcs: Vec<String> = (0..n_srcs).map(|j| format!("{name}_{j}.{ext}")).collect();
            let glob = if n_srcs > 0 && self.cfg.with_sources && rng.chance(self.cfg.glob_ratio) {
                srcs.sort();
                Some(format!("{name}_*.{ext}"))
            } else {
                None
            };
            let n_deps = rng.below(2 * self.cfg.deps_avg + 1);
            let mut deps: Vec<Dep> = Vec::with_capacity(n_deps);
            for _ in 0..n_deps {
                if let Some(d) = self.pick_dep(&mut rng, i, k)
                    && !deps.iter().any(|x| x.canonical == d.canonical)
                {
                    deps.push(d);
                }
            }
            if rng.chance(0.05)
                && let Some(d) = self.ext_dep(&mut rng)
                && !deps.iter().any(|x| x.canonical == d.canonical)
            {
                deps.push(d);
            }
            let mut select = None;
            if rng.chance(self.cfg.select_ratio) {
                for _ in 0..4 {
                    let (a, b) = (self.pick_dep(&mut rng, i, k), self.pick_dep(&mut rng, i, k));
                    if let (Some(a), Some(b)) = (a, b) {
                        let taken = |d: &Dep| deps.iter().any(|x| x.canonical == d.canonical);
                        if a.canonical != b.canonical && !taken(&a) && !taken(&b) {
                            select = Some((a, b));
                            break;
                        }
                    }
                }
            }
            let mut runtime_deps = Vec::new();
            if lang == Lang::Java
                && kind != Kind::Test
                && rng.chance(0.2)
                && let Some(d) = self.pick_dep(&mut rng, i, k)
            {
                let taken = deps.iter().any(|x| x.canonical == d.canonical)
                    || select.as_ref().is_some_and(|(a, b)| a.canonical == d.canonical || b.canonical == d.canonical);
                if !taken {
                    runtime_deps.push(d);
                }
            }
            let data = if kind == Kind::Test && rng.chance(0.3) { vec![format!("{name}_data.json")] } else { vec![] };
            let main = if kind == Kind::Bin && lang == Lang::Py { srcs.first().cloned() } else { None };
            let main_class = (kind == Kind::Bin && lang == Lang::Java)
                .then(|| format!("com.example.{last_seg}.{}Main{k}", camel(name.split('_').next().unwrap_or("x"))));
            let test_class = (kind == Kind::Test && lang == Lang::Java)
                .then(|| format!("com.example.{last_seg}.{}Test{k}", camel(name.split('_').next().unwrap_or("x"))));
            let importpath = (kind == Kind::Lib && lang == Lang::Go).then(|| format!("example.com/{path}"));
            let outs = if kind == Kind::Lib && rng.chance(0.05) { vec![format!("{name}.gen")] } else { vec![] };
            let mut tags = Vec::new();
            if rng.chance(self.cfg.manual_ratio) {
                tags.push("manual");
            }
            if rng.chance(self.cfg.no_ide_ratio) {
                tags.push("no-ide");
            }
            if rng.chance(0.1) {
                tags.push(["team-core", "team-infra", "team-web", "team-data"][rng.below(4)]);
            }
            if self.cfg.with_sources {
                files.extend(srcs.iter().cloned());
                files.extend(data.iter().cloned());
            }
            targets.push(Target {
                k,
                name,
                kind,
                srcs,
                glob,
                deps,
                select,
                runtime_deps,
                data,
                main,
                main_class,
                test_class,
                importpath,
                outs,
                tags,
                generator: None,
                line: 0,
                col: 0,
            });
        }
        for (start, len) in &groups {
            let gname = targets.get(*start).map(|t| t.name.clone()).unwrap_or_default();
            for t in targets.iter_mut().skip(*start).take(*len) {
                t.generator = Some((gname.clone(), "group"));
            }
        }
        let build = self.render_build(i, &path, &mut targets, &groups, &group_of, broken);
        Pkg { idx: i, path, build_name, build, targets, files, broken, huge: 0 }
    }

    fn huge_line(&self, i: usize) -> usize {
        if self.bzl_top(i).is_some() { 4 } else { 3 }
    }

    /// Target `k` of the huge package `i` (one `bulk()` macro call; chains of `HUGE_CHAIN` targets).
    fn huge_target(&self, i: usize, path: &str, k: usize) -> Target {
        let name = format!("{HUGE_PREFIX}_{k}");
        let deps = if k.is_multiple_of(HUGE_CHAIN) {
            vec![]
        } else {
            vec![self.main_dep(i, i, k - 1, format!("{HUGE_PREFIX}_{}", k - 1), path)]
        };
        Target {
            k,
            generator: Some((name.clone(), "bulk")),
            srcs: vec![format!("{name}.txt")],
            name,
            kind: Kind::Lib,
            glob: None,
            deps,
            select: None,
            runtime_deps: vec![],
            data: vec![],
            main: None,
            main_class: None,
            test_class: None,
            importpath: None,
            outs: vec![],
            tags: vec![],
            line: self.huge_line(i),
            col: 5,
        }
    }

    /// Calls `f` for every target of a package, sorted by name when `sorted` (Bazel's record order).
    fn each_target(
        &self,
        pkg: &Pkg,
        sorted: bool,
        f: &mut dyn FnMut(&Target) -> Result<(), String>,
    ) -> Result<(), String> {
        if pkg.huge > 0 {
            let mut ks: Vec<u32> = (0..pkg.huge as u32).collect();
            if sorted {
                ks.sort_by_cached_key(|k| k.to_string());
            }
            for k in ks {
                f(&self.huge_target(pkg.idx, &pkg.path, k as usize))?;
            }
            return Ok(());
        }
        let mut order: Vec<&Target> = pkg.targets.iter().collect();
        if sorted {
            order.sort_by(|a, b| a.name.cmp(&b.name));
        }
        for t in order {
            f(t)?;
        }
        Ok(())
    }

    fn huge_package(&self, i: usize, path: String, build_name: &'static str, n: usize) -> Pkg {
        let mut build = String::new();
        build.push_str("load(\"//tools:defs.bzl\", \"bulk\")\n");
        if let Some((lvl, f)) = self.bzl_top(i) {
            let _ = writeln!(build, "load(\"//tools/bzl/l{lvl}:f{f}.bzl\", _cfg = \"VALUE\")");
        }
        build.push_str("package(default_visibility = [\"//visibility:public\"])\n");
        let _ = writeln!(build, "bulk(n = {n}, prefix = \"{HUGE_PREFIX}\", chain = {HUGE_CHAIN})");
        Pkg { idx: i, path, build_name, build, targets: Vec::new(), files: Vec::new(), broken: false, huge: n }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// BUILD files
// ---------------------------------------------------------------------------------------------------------------

struct Lines {
    text: String,
    next: usize,
}

impl Lines {
    fn push(&mut self, s: &str) {
        self.text.push_str(s);
        self.text.push('\n');
        self.next += 1;
    }
}

fn quoted_list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| format!("\"{s}\"")).collect();
    format!("[{}]", inner.join(", "))
}

fn written(deps: &[Dep]) -> Vec<String> {
    deps.iter().map(|d| d.written.clone()).collect()
}

/// The attribute assignments of one target, as `key = value` strings (values on one line).
fn attr_lines(t: &Target) -> Vec<String> {
    let mut a = vec![format!("name = \"{}\"", t.name)];
    if let Some(g) = &t.glob {
        a.push(format!("srcs = glob([\"{g}\"])"));
    } else if !t.srcs.is_empty() {
        a.push(format!("srcs = {}", quoted_list(&t.srcs)));
    }
    if !t.deps.is_empty() || t.select.is_some() {
        let mut d = String::from("deps = ");
        if !t.deps.is_empty() {
            d.push_str(&quoted_list(&written(&t.deps)));
        }
        if let Some((x, y)) = &t.select {
            if !t.deps.is_empty() {
                d.push_str(" + ");
            }
            let _ = write!(
                d,
                "select({{\"//tools:opt\": [\"{}\"], \"//conditions:default\": [\"{}\"]}})",
                x.written, y.written
            );
        }
        a.push(d);
    }
    if !t.runtime_deps.is_empty() {
        a.push(format!("runtime_deps = {}", quoted_list(&written(&t.runtime_deps))));
    }
    if !t.data.is_empty() {
        a.push(format!("data = {}", quoted_list(&t.data)));
    }
    if let Some(m) = &t.main {
        a.push(format!("main = \"{m}\""));
    }
    if let Some(m) = &t.main_class {
        a.push(format!("main_class = \"{m}\""));
    }
    if let Some(m) = &t.test_class {
        a.push(format!("test_class = \"{m}\""));
    }
    if let Some(m) = &t.importpath {
        a.push(format!("importpath = \"{m}\""));
    }
    if !t.outs.is_empty() {
        a.push(format!("outs = {}", quoted_list(&t.outs)));
    }
    if !t.tags.is_empty() {
        let tags: Vec<String> = t.tags.iter().map(|s| (*s).to_string()).collect();
        a.push(format!("tags = {}", quoted_list(&tags)));
    }
    a
}

impl Plan {
    fn render_build(
        &self,
        i: usize,
        _path: &str,
        targets: &mut [Target],
        groups: &[(usize, usize)],
        group_of: &[usize],
        broken: bool,
    ) -> String {
        let mut l = Lines { text: String::new(), next: 1 };
        l.push("load(\"//tools:defs.bzl\", \"bin\", \"group\", \"lib\", \"my_test\")");
        if let Some((lvl, f)) = self.bzl_top(i) {
            l.push(&format!("load(\"//tools/bzl/l{lvl}:f{f}.bzl\", _cfg = \"VALUE\")"));
        }
        l.push("");
        l.push("package(default_visibility = [\"//visibility:public\"])");
        if broken {
            // An undefined symbol: the package fails to load (query --keep_going exits 3 and skips it).
            l.push("");
            l.push("lib(");
            l.push("    name = \"broken\",");
            l.push("    srcs = UNDEFINED_SOURCES,");
            l.push(")");
            return l.text;
        }
        let mut k = 0;
        while k < targets.len() {
            l.push("");
            let g = group_of.get(k).copied().unwrap_or(usize::MAX);
            if let Some((start, len)) = groups.get(g).copied() {
                let line = l.next;
                let gname = targets.get(start).map(|t| t.name.clone()).unwrap_or_default();
                l.push("group(");
                l.push(&format!("    name = \"{gname}\","));
                l.push("    members = [");
                for t in targets.iter_mut().skip(start).take(len) {
                    t.line = line;
                    t.col = 6;
                    let mut parts = vec![format!("kind = \"{}\"", t.kind.rule())];
                    parts.extend(attr_lines(t));
                    l.push(&format!("        dict({}),", parts.join(", ")));
                }
                l.push("    ],");
                l.push(")");
                k = start + len;
            } else if let Some(t) = targets.get_mut(k) {
                t.line = l.next;
                t.col = t.kind.rule().len() + 1;
                l.push(&format!("{}(", t.kind.rule()));
                for a in attr_lines(t) {
                    l.push(&format!("    {a},"));
                }
                l.push(")");
                k += 1;
            } else {
                break;
            }
        }
        l.text
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Static workspace files
// ---------------------------------------------------------------------------------------------------------------

const DEFS_BZL: &str = r##""""Rules and macros of the gleisdreieck scale workspace (generated by `cargo xtask gen-scale`)."""

def _lib_impl(ctx):
    for out in ctx.outputs.outs:
        ctx.actions.write(out, "")
    return [DefaultInfo(files = depset(ctx.files.srcs + ctx.outputs.outs))]

def _exe_impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(out, "#!/bin/sh\nexit 0\n", is_executable = True)
    return [DefaultInfo(executable = out, runfiles = ctx.runfiles(files = ctx.files.data))]

_COMMON = {
    "data": attr.label_list(allow_files = True),
    "deps": attr.label_list(),
    "importpath": attr.string(),
    "outs": attr.output_list(),
    "runtime_deps": attr.label_list(),
    "srcs": attr.label_list(allow_files = True),
}

lib = rule(implementation = _lib_impl, attrs = _COMMON)

bin = rule(
    implementation = _exe_impl,
    executable = True,
    attrs = _COMMON | {"main": attr.label(allow_single_file = True), "main_class": attr.string()},
)

my_test = rule(implementation = _exe_impl, test = True, attrs = _COMMON | {"test_class": attr.string()})

_RULES = {"bin": bin, "lib": lib, "my_test": my_test}

def group(name, members):
    """A macro creating 2-5 targets (generator_function = "group", generator_name = name)."""
    for m in members:
        kind = m.pop("kind")
        _RULES[kind](**m)

def bulk(n, prefix = "gen", chain = 100):
    """The --huge-package macro: n targets in one package, dependency chains of `chain` targets."""
    for i in range(n):
        lib(
            name = "%s_%d" % (prefix, i),
            srcs = ["%s_%d.txt" % (prefix, i)],
            deps = [":%s_%d" % (prefix, i - 1)] if i % chain else [],
        )
"##;

const IDE_BZL: &str = r##""""The `ide` aspect of the scale research (docs/research/scale-millions.md §1.1): one JSON per target."""

def _ide_impl(target, ctx):
    out = ctx.actions.declare_file(target.label.name + ".ide-info.json")
    srcs = [f.path for f in getattr(ctx.rule.files, "srcs", [])]
    deps = [str(d.label) for d in getattr(ctx.rule.attr, "deps", []) + getattr(ctx.rule.attr, "runtime_deps", [])]
    ctx.actions.write(out, json.encode({"deps": deps, "kind": ctx.rule.kind, "label": str(target.label), "srcs": srcs}))
    return [OutputGroupInfo(ide_info = depset([out]))]

ide = aspect(implementation = _ide_impl, attr_aspects = ["deps", "runtime_deps"])
"##;

const EXT_DEFS_BZL: &str = r##""""Rules of a synthetic external module (generated by `cargo xtask gen-scale`)."""

def _impl(ctx):
    return [DefaultInfo(files = depset(ctx.files.srcs))]

ext_lib = rule(implementation = _impl, attrs = {"deps": attr.label_list(), "srcs": attr.label_list(allow_files = True)})
"##;

const TOOLS_BUILD: &str = "config_setting(name = \"opt\", values = {\"compilation_mode\": \"opt\"})\n\n\
exports_files([\"defs.bzl\", \"ide.bzl\"])\n";

impl Plan {
    fn module_bazel(&self) -> String {
        let mut s = String::from("module(name = \"scale\")\n");
        for r in 0..self.ext_counts.len() {
            let n = self.ext_name(r);
            let _ = write!(
                s,
                "\nbazel_dep(name = \"{n}\")\nlocal_path_override(module_name = \"{n}\", path = \"third_party/ext/{n}\")\n"
            );
        }
        s
    }

    fn bzl_file(&self, lvl: usize, f: usize) -> String {
        let mut s = format!("\"\"\"Synthetic .bzl file, level {lvl} of the load DAG.\"\"\"\n\n");
        let mut ids = Vec::new();
        if lvl > 0 {
            let below = self.bzl_per_level.get(lvl - 1).copied().unwrap_or(0);
            let mut rng = Lcg::new(hash3(self.cfg.seed, lvl as u64, f as u64, SALT_BZL));
            let n = (1 + rng.below(3)).min(below);
            let mut picked: Vec<usize> = Vec::new();
            for _ in 0..n * 4 {
                if picked.len() == n {
                    break;
                }
                let c = rng.below(below);
                if !picked.contains(&c) {
                    picked.push(c);
                }
            }
            picked.sort_unstable();
            for (j, c) in picked.iter().enumerate() {
                let _ = writeln!(s, "load(\"//tools/bzl/l{}:f{c}.bzl\", _d{j} = \"VALUE\")", lvl - 1);
                ids.push(format!("_d{j}[\"id\"]"));
            }
            s.push('\n');
        }
        let _ = writeln!(s, "VALUE = {{\"deps\": [{}], \"id\": \"l{lvl}f{f}\", \"level\": {lvl}}}", ids.join(", "));
        s
    }

    fn ext_package_build(&self, r: usize, p: usize) -> (String, Vec<(usize, usize)>) {
        let n = self.ext_counts.get(r).copied().unwrap_or(0);
        let mut s = String::from(
            "load(\"//:defs.bzl\", \"ext_lib\")\npackage(default_visibility = [\"//visibility:public\"])\n",
        );
        let mut lines = Vec::new();
        for (line, t) in (p * EXT_PER_PKG..((p + 1) * EXT_PER_PKG).min(n)).enumerate().map(|(l, t)| (l + 3, t)) {
            if t % 5 == 0 {
                let _ = writeln!(s, "ext_lib(name = \"e{t}\", srcs = [\"e{t}.txt\"])");
            } else {
                let _ = writeln!(s, "ext_lib(name = \"e{t}\", srcs = [\"e{t}.txt\"], deps = [\":e{}\"])", t - 1);
            }
            lines.push((t, line));
        }
        (s, lines)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Query NDJSON (`streamed_jsonproto`, T1 flags of §5.4.2)
// ---------------------------------------------------------------------------------------------------------------

fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

enum Val<'a> {
    Str(&'a str),
    Label(String),
    List(&'static str, Vec<String>),
}

fn attr_json(out: &mut String, name: &str, v: &Val<'_>) {
    out.push_str("{\"name\":");
    json_str(out, name);
    let ty = match v {
        Val::Str(_) => "STRING",
        Val::Label(_) => "LABEL",
        Val::List(t, _) => t,
    };
    let _ = write!(out, ",\"type\":\"{ty}\",");
    match v {
        Val::Str(s) => {
            out.push_str("\"stringValue\":");
            json_str(out, s);
            out.push(',');
        }
        Val::Label(s) => {
            out.push_str("\"stringValue\":");
            json_str(out, s);
            out.push(',');
        }
        Val::List(_, items) if !items.is_empty() => {
            out.push_str("\"stringListValue\":[");
            for (n, s) in items.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                json_str(out, s);
            }
            out.push_str("],");
        }
        Val::List(..) => {}
    }
    out.push_str("\"explicitlySpecified\":true,\"nodep\":false}");
}

fn rule_json(
    out: &mut String,
    label: &str,
    class: &str,
    location: &str,
    attrs: &mut Vec<(&str, Val<'_>)>,
    hash: Option<&str>,
) {
    attrs.sort_by(|a, b| a.0.cmp(b.0));
    out.push_str("{\"type\":\"RULE\",\"rule\":{\"name\":");
    json_str(out, label);
    out.push_str(",\"ruleClass\":");
    json_str(out, class);
    out.push_str(",\"location\":");
    json_str(out, location);
    out.push_str(",\"attribute\":[");
    for (n, (name, v)) in attrs.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        attr_json(out, name, v);
    }
    if let Some(h) = hash {
        if !attrs.is_empty() {
            out.push(',');
        }
        // Bazel prints the implementation digest without `explicitlySpecified`/`nodep`.
        out.push_str("{\"name\":\"$rule_implementation_hash\",\"type\":\"STRING\",\"stringValue\":");
        json_str(out, h);
        out.push('}');
    }
    out.push_str("]}}\n");
}

impl Plan {
    /// Writes the NDJSON records of one package (sorted by target name), as Bazel prints them, in chunks of at most
    /// 1 MiB: `(records, bytes)`.
    fn package_ndjson(&self, pkg: &Pkg, w: &mut dyn Write) -> Result<(usize, u64), String> {
        if pkg.broken {
            return Ok((0, 0));
        }
        let file = |f: &str| format!("@@//{}:{f}", pkg.path);
        let mut out = String::with_capacity(1 << 16);
        let (mut n, mut bytes) = (0usize, 0u64);
        self.each_target(pkg, true, &mut |t| {
            let mut attrs: Vec<(&str, Val<'_>)> = vec![("name", Val::Str(&t.name))];
            if !t.srcs.is_empty() {
                attrs.push(("srcs", Val::List("LABEL_LIST", t.srcs.iter().map(|s| file(s)).collect())));
            }
            let huge_empty = t.deps.is_empty() && t.generator.as_ref().is_some_and(|g| g.1 == "bulk");
            if !t.deps.is_empty() || t.select.is_some() || huge_empty {
                let mut d: Vec<String> = t.deps.iter().map(|d| d.canonical.clone()).collect();
                if let Some((x, y)) = &t.select {
                    d.push(x.canonical.clone());
                    d.push(y.canonical.clone());
                }
                attrs.push(("deps", Val::List("LABEL_LIST", d)));
            }
            if !t.runtime_deps.is_empty() {
                attrs.push((
                    "runtime_deps",
                    Val::List("LABEL_LIST", t.runtime_deps.iter().map(|d| d.canonical.clone()).collect()),
                ));
            }
            if !t.data.is_empty() {
                attrs.push(("data", Val::List("LABEL_LIST", t.data.iter().map(|s| file(s)).collect())));
            }
            if let Some(m) = &t.main {
                attrs.push(("main", Val::Label(file(m))));
            }
            if let Some(m) = &t.main_class {
                attrs.push(("main_class", Val::Str(m)));
            }
            if let Some(m) = &t.test_class {
                attrs.push(("test_class", Val::Str(m)));
            }
            if let Some(m) = &t.importpath {
                attrs.push(("importpath", Val::Str(m)));
            }
            if !t.outs.is_empty() {
                attrs.push(("outs", Val::List("OUTPUT_LIST", t.outs.iter().map(|s| file(s)).collect())));
            }
            if !t.tags.is_empty() {
                attrs.push(("tags", Val::List("STRING_LIST", t.tags.iter().map(|s| (*s).to_string()).collect())));
            }
            if let Some((g, f)) = &t.generator {
                attrs.push(("generator_name", Val::Str(g)));
                attrs.push(("generator_function", Val::Str(f)));
            }
            let label = format!("@@//{}:{}", pkg.path, t.name);
            let location = format!("{}/{}:{}:{}", pkg.path, pkg.build_name, t.line, t.col);
            rule_json(&mut out, &label, t.kind.rule(), &location, &mut attrs, Some(&self.rule_hash));
            n += 1;
            if out.len() >= 1 << 20 {
                w.write_all(out.as_bytes()).map_err(|e| e.to_string())?;
                bytes += out.len() as u64;
                out.clear();
            }
            Ok(())
        })?;
        w.write_all(out.as_bytes()).map_err(|e| e.to_string())?;
        bytes += out.len() as u64;
        Ok((n, bytes))
    }

    fn tools_ndjson(&self, out: &mut String) {
        let mut attrs = vec![("name", Val::Str("opt"))];
        rule_json(out, "@@//tools:opt", "config_setting", "tools/BUILD.bazel:1:15", &mut attrs, None);
    }

    fn ext_ndjson(&self, r: usize, out: &mut String) {
        let n = self.ext_counts.get(r).copied().unwrap_or(0);
        let repo = format!("@@{}{}", self.ext_name(r), self.sep);
        for p in 0..n.div_ceil(EXT_PER_PKG) {
            let (_, lines) = self.ext_package_build(r, p);
            let mut rows: Vec<(String, usize, usize)> = lines.iter().map(|(t, l)| (format!("e{t}"), *t, *l)).collect();
            rows.sort();
            for (name, t, line) in rows {
                let mut attrs = vec![
                    ("name", Val::Str(&name)),
                    ("srcs", Val::List("LABEL_LIST", vec![format!("{repo}//p{p:03}:e{t}.txt")])),
                ];
                if t % 5 != 0 {
                    attrs.push(("deps", Val::List("LABEL_LIST", vec![format!("{repo}//p{p:03}:e{}", t - 1)])));
                }
                let label = format!("{repo}//p{p:03}:{name}");
                let location = format!("p{p:03}/BUILD.bazel:{line}:8");
                rule_json(out, &label, "ext_lib", &location, &mut attrs, Some(&self.ext_rule_hash));
            }
        }
    }

    /// What `bazel query //... --output=package` prints, sorted: packages with at least one target (the empty
    /// `tools/bzl/l<k>` packages and broken packages are not listed).
    fn package_list(&self) -> Vec<String> {
        let mut v: Vec<String> = (0..self.n_pkg).filter(|i| !self.is_broken(*i)).map(|i| self.path(i)).collect();
        v.push("tools".into());
        v.sort();
        v
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Aspect info files and BEP
// ---------------------------------------------------------------------------------------------------------------

fn artifact(out: &mut String, path: &str, source: bool, root: &str) {
    out.push_str("{\"is_external\":false,\"is_source\":");
    out.push_str(if source { "true" } else { "false" });
    out.push_str(",\"relative_path\":");
    json_str(out, path);
    out.push_str(",\"root_path\":");
    json_str(out, root);
    out.push('}');
}

fn target_key(out: &mut String, label: &str) {
    let _ = write!(out, "{{\"aspect_ids\":[],\"configuration\":\"{CFG_SHORT}\",\"label\":");
    json_str(out, label);
    out.push('}');
}

impl Plan {
    /// Info file name as the patched aspect computes it (`common/ide_info.bzl` `_target_hash`).
    fn info_file_name(&self, display: &str, name: &str) -> String {
        let parts = [display, CFG_SHORT, ASPECT];
        let joined: Vec<String> = parts.iter().map(|p| java_hash(p).to_string()).collect();
        let h = i64::from(java_hash(&joined.join("."))).abs();
        let short: String = name.rsplit('/').next().unwrap_or(name).chars().take(200).collect();
        format!("{h}.{short}.intellij-info.txt")
    }

    /// `TargetIdeInfo` JSON (keys sorted, as `json.encode(struct(...))` writes them).
    fn info_json(&self, pkg: &Pkg, t: &Target) -> String {
        let bin_root = format!("bazel-out/{CFG_MNEMONIC}/bin");
        let mut s = String::with_capacity(512);
        s.push_str("{\"build_file_artifact_location\":");
        artifact(&mut s, &format!("{}/BUILD", pkg.path), true, "");
        s.push_str(",\"deps\":[");
        // Compile-time deps and the default `select()` branch. The real aspect reports no `runtime_deps` for these
        // generic rules (checked against the patched intellij aspect on a generated workspace).
        for (n, d) in t.deps.iter().chain(t.select.as_ref().map(|(_, y)| y)).enumerate() {
            if n > 0 {
                s.push(',');
            }
            s.push_str("{\"target\":");
            target_key(&mut s, &d.display);
            s.push('}');
        }
        s.push_str("],\"env\":{},\"env_inherit\":[]");
        if t.kind != Kind::Lib {
            let exe = format!("{}/{}.sh", pkg.path, t.name);
            s.push_str(",\"executable_info\":{\"executable_file\":");
            artifact(&mut s, &exe, false, &bin_root);
            s.push_str(",\"runfiles_manifest\":");
            artifact(&mut s, &format!("{exe}.runfiles/MANIFEST"), false, &bin_root);
            s.push('}');
        }
        s.push_str(",\"features\":[],\"generator_name\":");
        json_str(&mut s, t.generator.as_ref().map_or("", |g| g.0.as_str()));
        s.push_str(",\"key\":");
        target_key(&mut s, &format!("//{}:{}", pkg.path, t.name));
        s.push_str(",\"kind\":");
        json_str(&mut s, t.kind.rule());
        s.push_str(",\"srcs\":[");
        for (n, f) in t.srcs.iter().enumerate() {
            if n > 0 {
                s.push(',');
            }
            artifact(&mut s, &format!("{}/{f}", pkg.path), true, "");
        }
        s.push_str("],\"tags\":[");
        for (n, tag) in t.tags.iter().enumerate() {
            if n > 0 {
                s.push(',');
            }
            json_str(&mut s, tag);
        }
        s.push(']');
        if t.kind == Kind::Test {
            s.push_str(",\"test_info\":{\"size\":\"medium\"}");
        }
        let _ = write!(s, ",\"testonly\":{},\"workspace_name\":\"_main\"}}", t.kind == Kind::Test);
        s
    }

    fn bep_started(&self) -> String {
        let uuid = hex64(&self.cfg.seed.to_le_bytes());
        let uuid = format!(
            "{}-{}-{}-{}-{}",
            uuid.get(0..8).unwrap_or_default(),
            uuid.get(8..12).unwrap_or_default(),
            uuid.get(12..16).unwrap_or_default(),
            uuid.get(16..20).unwrap_or_default(),
            uuid.get(20..32).unwrap_or_default()
        );
        format!(
            "{{\"id\":{{\"started\":{{}}}},\"children\":[{{\"progress\":{{}}}},{{\"pattern\":{{\"pattern\":[\"//...\"]}}}},\
{{\"buildFinished\":{{}}}}],\"started\":{{\"uuid\":\"{uuid}\",\"startTimeMillis\":\"1796559841401\",\
\"buildToolVersion\":\"{v}\",\"optionsDescription\":\"--aspects={ASPECT} --output_groups=intellij-info --keep_going\",\
\"command\":\"build\",\"workingDirectory\":\"$WORKSPACE\",\"workspaceDirectory\":\"$WORKSPACE\",\"serverPid\":\"4242\"}}}}\n",
            v = self.cfg.bazel_version
        )
    }

    fn bep_configuration(&self) -> String {
        format!(
            "{{\"id\":{{\"configuration\":{{\"id\":\"{id}\"}}}},\"configuration\":{{\"mnemonic\":\"{CFG_MNEMONIC}\",\
\"platformName\":\"darwin_arm64\",\"cpu\":\"darwin_arm64\",\"makeVariable\":{{\"TARGET_CPU\":\"darwin_arm64\",\
\"COMPILATION_MODE\":\"fastbuild\",\"BINDIR\":\"bazel-out/{CFG_MNEMONIC}/bin\",\"GENDIR\":\"bazel-out/{CFG_MNEMONIC}/bin\"}}}}}}\n",
            id = self.cfg_id
        )
    }

    /// BEP events of one target: named set always; configured/completed pairs for top-level (non-manual) targets.
    fn bep_target(&self, pkg: &Pkg, t: &Target, info: &str, out: &mut String) -> bool {
        let ordinal = self.offsets.get(pkg.idx).map_or(0, |o| o + t.k as u64);
        let label = format!("//{}:{}", pkg.path, t.name);
        let file = self.info_file_name(&label, &t.name);
        let _ = write!(
            out,
            "{{\"id\":{{\"namedSet\":{{\"id\":\"{ordinal}\"}}}},\"namedSetOfFiles\":{{\"files\":[{{\"name\":\"{p}/{file}\",\
\"uri\":\"file://$EXEC_ROOT/bazel-out/{CFG_MNEMONIC}/bin/{p}/{file}\",\"pathPrefix\":[\"bazel-out\",\"{CFG_MNEMONIC}\",\"bin\"],\
\"digest\":\"{d}\",\"length\":\"{len}\"}}]",
            p = pkg.path,
            d = hex64(info.as_bytes()),
            len = info.len()
        );
        let sets: Vec<u64> = t
            .deps
            .iter()
            .chain(t.select.as_ref().map(|(_, y)| y))
            .chain(t.runtime_deps.iter())
            .filter_map(|d| d.ordinal)
            .collect();
        if !sets.is_empty() {
            out.push_str(",\"fileSets\":[");
            for (n, id) in sets.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{{\"id\":\"{id}\"}}");
            }
            out.push(']');
        }
        out.push_str("}}\n");
        if t.tags.contains(&"manual") {
            return false;
        }
        let cfg = &self.cfg_id;
        let test_size = if t.kind == Kind::Test { ",\"testSize\":\"MEDIUM\"" } else { "" };
        let _ = writeln!(
            out,
            "{{\"id\":{{\"targetConfigured\":{{\"label\":\"{label}\"}}}},\"children\":[{{\"targetCompleted\":{{\"label\":\"{label}\",\
\"configuration\":{{\"id\":\"{cfg}\"}}}}}}],\"configured\":{{\"targetKind\":\"{k} rule\"{test_size}}}}}",
            k = t.kind.rule()
        );
        let _ = writeln!(
            out,
            "{{\"id\":{{\"targetConfigured\":{{\"label\":\"{label}\",\"aspect\":\"{ASPECT}\"}}}},\"children\":[{{\"targetCompleted\":\
{{\"label\":\"{label}\",\"aspect\":\"{ASPECT}\",\"configuration\":{{\"id\":\"{cfg}\"}}}}}}],\"configured\":{{}}}}"
        );
        let _ = writeln!(
            out,
            "{{\"id\":{{\"targetCompleted\":{{\"label\":\"{label}\",\"configuration\":{{\"id\":\"{cfg}\"}}}}}},\"completed\":{{\"success\":true}}}}"
        );
        let _ = writeln!(
            out,
            "{{\"id\":{{\"targetCompleted\":{{\"label\":\"{label}\",\"aspect\":\"{ASPECT}\",\"configuration\":{{\"id\":\"{cfg}\"}}}}}},\
\"completed\":{{\"success\":true,\"outputGroup\":[{{\"name\":\"intellij-info\",\"fileSets\":[{{\"id\":\"{ordinal}\"}}]}}]}}}}"
        );
        true
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------------------------------------------

/// Bounds of the write queue (§12.3: generator memory ≤ 64 MiB): at most `JOB_QUEUE` jobs of at most `JOB_FILES`
/// files or `JOB_BYTES` content bytes each (≤ 8 MiB queued).
const JOB_QUEUE: usize = 32;
const JOB_FILES: usize = 2000;
const JOB_BYTES: usize = 256 << 10;

/// A directory and the files to create in it.
struct Job {
    dir: PathBuf,
    files: Vec<(String, Vec<u8>)>,
}

#[derive(Debug, Default, Clone, Copy)]
struct WriteStats {
    files: u64,
    bytes: u64,
}

/// Worker threads that create files (file creation dominates the cost of large workspaces).
struct Pool {
    tx: Option<SyncSender<Job>>,
    handles: Vec<std::thread::JoinHandle<Result<WriteStats, String>>>,
}

impl Pool {
    fn new(threads: usize) -> Self {
        let (tx, rx) = sync_channel::<Job>(JOB_QUEUE);
        let rx: Arc<Mutex<Receiver<Job>>> = Arc::new(Mutex::new(rx));
        let handles = (0..threads.max(1))
            .map(|_| {
                let rx = Arc::clone(&rx);
                std::thread::spawn(move || -> Result<WriteStats, String> {
                    let mut st = WriteStats::default();
                    loop {
                        let job = match rx.lock() {
                            Ok(guard) => guard.recv(),
                            Err(_) => return Err("write queue poisoned".into()),
                        };
                        let Ok(job) = job else { return Ok(st) };
                        fs::create_dir_all(&job.dir).map_err(|e| format!("{}: {e}", job.dir.display()))?;
                        for (name, bytes) in job.files {
                            let p = job.dir.join(&name);
                            fs::write(&p, &bytes).map_err(|e| format!("{}: {e}", p.display()))?;
                            st.files += 1;
                            st.bytes += bytes.len() as u64;
                        }
                    }
                })
            })
            .collect();
        Pool { tx: Some(tx), handles }
    }

    fn send(&mut self, job: Job) -> Result<(), String> {
        let sent = self.tx.as_ref().map(|tx| tx.send(job).is_ok()).unwrap_or(false);
        if sent { Ok(()) } else { self.finish().and(Err("file writer stopped".into())) }
    }

    fn finish(&mut self) -> Result<WriteStats, String> {
        self.tx = None;
        let mut total = WriteStats::default();
        for h in self.handles.drain(..) {
            let st = h.join().map_err(|_| "file writer panicked".to_string())??;
            total.files += st.files;
            total.bytes += st.bytes;
        }
        Ok(total)
    }
}

fn create(path: &Path) -> Result<BufWriter<fs::File>, String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let f = fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(BufWriter::with_capacity(1 << 20, f))
}

fn io_err(path: &Path) -> impl Fn(io::Error) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

/// Counts of one generation run (deterministic; part of `manifest.json`).
#[derive(Debug, Default, Clone)]
struct Stats {
    packages: usize,
    targets: usize,
    query_records: u64,
    query_bytes: u64,
    ext_records: u64,
    bep_events: u64,
    bep_bytes: u64,
    top_level: u64,
    label_bytes: u64,
    macro_targets: u64,
    glob_targets: u64,
    select_targets: u64,
    manual_targets: u64,
    deps: u64,
    workspace: WriteStats,
    infos: WriteStats,
}

impl Plan {
    fn workspace_static(&self, pool: &mut Pool, ws: &Path) -> Result<(), String> {
        let mut root = vec![
            ("MODULE.bazel".to_string(), self.module_bazel().into_bytes()),
            (".bazelversion".to_string(), format!("{}\n", self.cfg.bazel_version).into_bytes()),
        ];
        if !self.ext_counts.is_empty() {
            root.push((".bazelignore".to_string(), b"third_party/ext\n".to_vec()));
        }
        pool.send(Job { dir: ws.to_path_buf(), files: root })?;
        pool.send(Job {
            dir: ws.join("tools"),
            files: vec![
                ("BUILD.bazel".into(), TOOLS_BUILD.as_bytes().to_vec()),
                ("defs.bzl".into(), DEFS_BZL.as_bytes().to_vec()),
                ("ide.bzl".into(), IDE_BZL.as_bytes().to_vec()),
            ],
        })?;
        for (lvl, n) in self.bzl_per_level.iter().enumerate() {
            let mut files = vec![("BUILD.bazel".to_string(), Vec::new())];
            for f in 0..*n {
                files.push((format!("f{f}.bzl"), self.bzl_file(lvl, f).into_bytes()));
            }
            pool.send(Job { dir: ws.join(format!("tools/bzl/l{lvl}")), files })?;
        }
        for (r, n) in self.ext_counts.iter().enumerate() {
            let name = self.ext_name(r);
            let dir = ws.join("third_party/ext").join(&name);
            pool.send(Job {
                dir: dir.clone(),
                files: vec![
                    ("MODULE.bazel".into(), format!("module(name = \"{name}\")\n").into_bytes()),
                    ("BUILD.bazel".into(), Vec::new()),
                    ("defs.bzl".into(), EXT_DEFS_BZL.as_bytes().to_vec()),
                ],
            })?;
            for p in 0..n.div_ceil(EXT_PER_PKG) {
                let (build, lines) = self.ext_package_build(r, p);
                let mut files = vec![("BUILD.bazel".to_string(), build.into_bytes())];
                if self.cfg.with_sources {
                    files.extend(lines.iter().map(|(t, _)| (format!("e{t}.txt"), Vec::new())));
                }
                pool.send(Job { dir: dir.join(format!("p{p:03}")), files })?;
            }
        }
        Ok(())
    }

    fn generate(&self) -> Result<Stats, String> {
        let out = &self.cfg.out;
        prepare_out(out, self.cfg.force)?;
        let e = self.cfg.emit;
        let ws = out.join("workspace");
        let mut pool = Pool::new(self.cfg.threads);
        let mut stats = Stats { packages: self.n_pkg, targets: self.cfg.targets, ..Stats::default() };
        let result = self.generate_into(&mut pool, &ws, &mut stats);
        let written = pool.finish();
        result?;
        let (ws_files, info_files) = (written?, stats.infos);
        stats.workspace =
            WriteStats { files: ws_files.files - info_files.files, bytes: ws_files.bytes - info_files.bytes };
        if e.bep {
            self.write_bep(&mut stats)?;
        }
        self.write_manifest(&stats)?;
        Ok(stats)
    }

    fn generate_into(&self, pool: &mut Pool, ws: &Path, stats: &mut Stats) -> Result<(), String> {
        let out = &self.cfg.out;
        let e = self.cfg.emit;
        if e.workspace {
            self.workspace_static(pool, ws)?;
        }
        let qdir = out.join("query");
        let mut nd = if e.query { Some(create(&qdir.join("main.ndjson"))?) } else { None };
        let mut tsv = if e.query { Some(create(&qdir.join("packages.tsv"))?) } else { None };
        let main_path = qdir.join("main.ndjson");
        let mut buf = String::with_capacity(1 << 16);
        let mut offset = 0u64;
        let info_root = out.join("infos").join("bazel-out").join(CFG_MNEMONIC).join("bin");
        for i in 0..self.n_pkg {
            let pkg = self.package(i);
            let ws_dir = ws.join(&pkg.path);
            let info_dir = info_root.join(&pkg.path);
            let mut ws_files = vec![(pkg.build_name.to_string(), pkg.build.clone().into_bytes())];
            ws_files.extend(pkg.files.iter().map(|f| (f.clone(), Vec::new())));
            let mut info_files = Vec::new();
            let mut info_bytes = 0usize;
            // Jobs of at most JOB_FILES files keep the write queue small (the huge package has 100 000 targets).
            self.each_target(&pkg, false, &mut |t| {
                stats.label_bytes += (3 + pkg.path.len() + t.name.len()) as u64;
                stats.deps += (t.deps.len() + t.runtime_deps.len()) as u64;
                stats.macro_targets += u64::from(t.generator.is_some());
                stats.glob_targets += u64::from(t.glob.is_some());
                stats.select_targets += u64::from(t.select.is_some());
                stats.manual_targets += u64::from(t.tags.contains(&"manual"));
                if pkg.huge > 0 && self.cfg.with_sources {
                    ws_files.extend(t.srcs.iter().map(|f| (f.clone(), Vec::new())));
                }
                if e.infos && !pkg.broken {
                    let info = self.info_json(&pkg, t);
                    let label = format!("//{}:{}", pkg.path, t.name);
                    stats.infos.files += 1;
                    stats.infos.bytes += info.len() as u64;
                    info_bytes += info.len();
                    info_files.push((self.info_file_name(&label, &t.name), info.into_bytes()));
                }
                if e.workspace && ws_files.len() >= JOB_FILES {
                    pool.send(Job { dir: ws_dir.clone(), files: std::mem::take(&mut ws_files) })?;
                }
                if info_files.len() >= JOB_FILES || info_bytes >= JOB_BYTES {
                    info_bytes = 0;
                    pool.send(Job { dir: info_dir.clone(), files: std::mem::take(&mut info_files) })?;
                }
                Ok(())
            })?;
            if e.workspace && !ws_files.is_empty() {
                pool.send(Job { dir: ws_dir, files: ws_files })?;
            }
            if !info_files.is_empty() {
                pool.send(Job { dir: info_dir, files: info_files })?;
            }
            if let (Some(w), Some(t)) = (nd.as_mut(), tsv.as_mut()) {
                let (n, len) = self.package_ndjson(&pkg, w).map_err(|e| format!("{}: {e}", main_path.display()))?;
                if !pkg.broken {
                    writeln!(t, "{}\t{offset}\t{len}\t{n}", pkg.path).map_err(io_err(&main_path))?;
                }
                offset += len;
                stats.query_records += n as u64;
            }
        }
        // `//tools:opt` sorts after every generated package (level-0 words are < "tools"): Bazel prints the records
        // sorted by label, and so does this file.
        if let (Some(w), Some(t)) = (nd.as_mut(), tsv.as_mut()) {
            buf.clear();
            self.tools_ndjson(&mut buf);
            w.write_all(buf.as_bytes()).map_err(io_err(&main_path))?;
            writeln!(t, "tools\t{offset}\t{}\t1", buf.len()).map_err(io_err(&main_path))?;
            offset += buf.len() as u64;
            stats.query_records += 1;
        }
        if let Some(mut w) = nd {
            w.flush().map_err(io_err(&main_path))?;
            stats.query_bytes = offset;
        }
        if let Some(mut t) = tsv {
            t.flush().map_err(io_err(&main_path))?;
        }
        if e.query {
            let list = self.package_list().join("\n") + "\n";
            fs::write(qdir.join("packages.txt"), list).map_err(io_err(&qdir))?;
            let broken: Vec<String> = (self.broken_from..self.n_pkg).map(|i| self.path(i)).collect();
            let broken = if broken.is_empty() { String::new() } else { broken.join("\n") + "\n" };
            fs::write(qdir.join("broken.txt"), broken).map_err(io_err(&qdir))?;
            for r in 0..self.ext_counts.len() {
                buf.clear();
                self.ext_ndjson(r, &mut buf);
                stats.ext_records += buf.lines().count() as u64;
                let p = qdir.join("ext").join(format!("{}.ndjson", self.ext_name(r)));
                let mut w = create(&p)?;
                w.write_all(buf.as_bytes()).map_err(io_err(&p))?;
                w.flush().map_err(io_err(&p))?;
            }
        }
        Ok(())
    }

    fn write_bep(&self, stats: &mut Stats) -> Result<(), String> {
        let path = self.cfg.out.join("bep").join("sync.json");
        let mut w = BepOut { w: create(&path)?, bytes: 0, events: 0, path: path.clone() };
        w.put(&self.bep_started(), 1)?;
        // Pass 1: the single-line expanded `pattern` event (55 MB at 1 M targets).
        w.put("{\"id\":{\"pattern\":{\"pattern\":[\"//...\"]}},\"children\":[", 0)?;
        let mut first = true;
        let mut chunk = String::with_capacity(1 << 16);
        for i in 0..self.n_pkg {
            let pkg = self.package(i);
            if pkg.broken {
                continue;
            }
            self.each_target(&pkg, false, &mut |t| {
                if t.tags.contains(&"manual") {
                    return Ok(());
                }
                if !first {
                    chunk.push(',');
                }
                first = false;
                let _ = write!(chunk, "{{\"targetConfigured\":{{\"label\":\"//{}:{}\"}}}}", pkg.path, t.name);
                if chunk.len() >= 1 << 20 {
                    w.put(&chunk, 0)?;
                    chunk.clear();
                }
                Ok(())
            })?;
        }
        chunk.push_str("]}\n");
        w.put(&chunk, 1)?;
        w.put(&self.bep_configuration(), 1)?;
        // Pass 2: per-target events, a progress event every 1 000 targets.
        let mut seen = 0u64;
        let mut progress = 1u64;
        for i in 0..self.n_pkg {
            let pkg = self.package(i);
            if pkg.broken {
                continue;
            }
            chunk.clear();
            let mut n_events = 0;
            self.each_target(&pkg, false, &mut |t| {
                let info = self.info_json(&pkg, t);
                let top = self.bep_target(&pkg, t, &info, &mut chunk);
                n_events += if top { 5 } else { 1 };
                stats.top_level += u64::from(top);
                seen += 1;
                if seen.is_multiple_of(1000) {
                    let _ = writeln!(
                        chunk,
                        "{{\"id\":{{\"progress\":{{\"opaqueCount\":{progress}}}}},\"children\":[{{\"progress\":{{\"opaqueCount\":{}}}}}],\
\"progress\":{{\"stderr\":\"[{seen} / {}] 0 actions running\\n\"}}}}",
                        progress + 1,
                        self.cfg.targets
                    );
                    progress += 1;
                    n_events += 1;
                }
                if chunk.len() >= 1 << 20 {
                    w.put(&chunk, std::mem::take(&mut n_events))?;
                    chunk.clear();
                }
                Ok(())
            })?;
            w.put(&chunk, n_events)?;
        }
        let finish = format!(
            "{{\"id\":{{\"buildFinished\":{{}}}},\"children\":[{{\"buildMetrics\":{{}}}}],\"finished\":{{\"overallSuccess\":true,\
\"finishTimeMillis\":\"1796559900000\",\"exitCode\":{{\"name\":\"SUCCESS\"}}}}}}\n\
{{\"id\":{{\"buildMetrics\":{{}}}},\"lastMessage\":true,\"buildMetrics\":{{\"targetMetrics\":{{\"targetsConfigured\":\"{}\"}}}}}}\n",
            stats.top_level * 2
        );
        w.put(&finish, 2)?;
        w.w.flush().map_err(io_err(&path))?;
        stats.bep_bytes = w.bytes;
        stats.bep_events = w.events;
        Ok(())
    }

    fn write_manifest(&self, s: &Stats) -> Result<(), String> {
        let c = &self.cfg;
        let kinds: Vec<String> = c.kinds.iter().map(|(k, w)| format!("\"{}\":{w}", k.rule())).collect();
        let huge = self
            .huge
            .map_or("null".to_string(), |(i, n)| format!("{{\"package\":\"{}\",\"targets\":{n}}}", self.path(i)));
        let emit = [
            ("workspace", c.emit.workspace),
            ("query-ndjson", c.emit.query),
            ("bep-json", c.emit.bep),
            ("infos", c.emit.infos),
        ]
        .iter()
        .filter(|(_, on)| *on)
        .map(|(n, _)| format!("\"{n}\""))
        .collect::<Vec<_>>()
        .join(",");
        let avg_label = if s.targets == 0 { 0.0 } else { s.label_bytes as f64 / s.targets as f64 };
        let text = format!(
            "{{\n  \"generator\": \"cargo xtask gen-scale\",\n  \"format\": 1,\n  \"params\": {{\"targets\": {}, \"profile\": \"{}\", \
\"packages\": {}, \"seed\": {}, \"deps_avg\": {}, \"srcs_avg\": {}, \"label_len\": {}, \"depth\": [{}, {}], \"kinds\": {{{}}}, \
\"build_bazel_ratio\": {}, \"macro_ratio\": {}, \"glob_ratio\": {}, \"select_ratio\": {}, \"huge_package\": {}, \"ext_repos\": {}, \
\"ext_targets\": {}, \"closure_ratio\": {}, \"manual_ratio\": {}, \"no_ide_ratio\": {}, \"bzl_files\": {}, \"bzl_depth\": {}, \
\"broken_packages\": {}, \"with_sources\": {}, \"emit\": [{emit}], \"bazel_version\": \"{}\"}},\n  \"packages\": {},\n  \
\"core_packages\": {},\n  \"component_packages\": {COMPONENT_PACKAGES},\n  \"huge\": {huge},\n  \"targets\": {},\n  \
\"query_records\": {},\n  \"query_bytes\": {},\n  \"ext_records\": {},\n  \"avg_label_bytes\": {:.1},\n  \"deps\": {},\n  \
\"macro_targets\": {},\n  \"glob_targets\": {},\n  \"select_targets\": {},\n  \"manual_targets\": {},\n  \"bzl_files\": {},\n  \
\"workspace_files\": {},\n  \"workspace_bytes\": {},\n  \"info_files\": {},\n  \"info_bytes\": {},\n  \"bep_events\": {},\n  \
\"bep_bytes\": {},\n  \"bep_top_level_targets\": {}\n}}\n",
            c.targets,
            if c.profile == Profile::Realistic { "realistic" } else { "bare" },
            c.packages,
            c.seed,
            c.deps_avg,
            c.srcs_avg,
            c.label_len,
            c.depth.0,
            c.depth.1,
            kinds.join(","),
            c.build_bazel_ratio,
            c.macro_ratio,
            c.glob_ratio,
            c.select_ratio,
            self.huge.map_or(0, |(_, n)| n),
            c.ext_repos,
            c.ext_targets,
            c.closure_ratio,
            c.manual_ratio,
            c.no_ide_ratio,
            c.bzl_files,
            c.bzl_depth,
            c.broken_packages,
            c.with_sources,
            c.bazel_version,
            s.packages,
            self.n_core,
            s.targets,
            s.query_records,
            s.query_bytes,
            s.ext_records,
            avg_label,
            s.deps,
            s.macro_targets,
            s.glob_targets,
            s.select_targets,
            s.manual_targets,
            self.bzl_per_level.iter().sum::<usize>(),
            s.workspace.files,
            s.workspace.bytes,
            s.infos.files,
            s.infos.bytes,
            s.bep_events,
            s.bep_bytes,
            s.top_level,
        );
        let p = c.out.join("manifest.json");
        fs::write(&p, text).map_err(io_err(&p))
    }
}

/// The BEP file with byte and event counters.
struct BepOut {
    w: BufWriter<fs::File>,
    bytes: u64,
    events: u64,
    path: PathBuf,
}

impl BepOut {
    fn put(&mut self, s: &str, events: u64) -> Result<(), String> {
        self.bytes += s.len() as u64;
        self.events += events;
        self.w.write_all(s.as_bytes()).map_err(io_err(&self.path))
    }
}

/// Our output entries under `--out` (the only paths `--force` removes).
const OUT_ENTRIES: [&str; 5] = ["workspace", "query", "bep", "infos", "manifest.json"];

fn prepare_out(out: &Path, force: bool) -> Result<(), String> {
    fs::create_dir_all(out).map_err(io_err(out))?;
    for entry in OUT_ENTRIES {
        let p = out.join(entry);
        if p.symlink_metadata().is_ok() {
            if !force {
                return Err(format!("{} exists (use --force to replace generator output)", p.display()));
            }
            let r = if p.is_dir() { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
            r.map_err(io_err(&p))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Comparison with real Bazel output (WP27 acceptance: structural diff)
// ---------------------------------------------------------------------------------------------------------------

/// The `$`-attribute whose value we cannot reproduce (a digest of Bazel's rule implementation).
const IGNORED_VALUE_ATTR: &str = "$rule_implementation_hash";

/// The shape of a JSON value: object keys (recursively), array element shapes (deduplicated), scalar types.
fn shape(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => "null".into(),
        serde_json::Value::Bool(_) => "bool".into(),
        serde_json::Value::Number(_) => "num".into(),
        serde_json::Value::String(_) => "str".into(),
        serde_json::Value::Array(items) => {
            let mut parts: Vec<String> = items.iter().map(shape).collect();
            parts.dedup();
            format!("[{}]", parts.join("|"))
        }
        serde_json::Value::Object(m) => {
            let parts: Vec<String> = m.iter().map(|(k, v)| format!("{k}:{}", shape(v))).collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// Per-record structure: the shape without attributes, plus one `name/type/value-keys` signature per attribute in
/// output order.
fn record_shape(v: &serde_json::Value) -> String {
    let mut base = v.clone();
    let mut attrs = Vec::new();
    if let Some(list) = base.pointer_mut("/rule/attribute").and_then(|a| a.as_array_mut()) {
        for a in list.iter() {
            let name = a.get("name").and_then(|n| n.as_str()).unwrap_or("?");
            let ty = a.get("type").and_then(|n| n.as_str()).unwrap_or("?");
            let mut a2 = a.clone();
            if let Some(m) = a2.as_object_mut() {
                m.remove("name");
                m.remove("type");
            }
            attrs.push(format!("{name}/{ty}/{}", shape(&a2)));
        }
        list.clear();
    }
    format!("{} attrs=[{}]", shape(&base), attrs.join(" "))
}

/// The record with the unreproducible hash value blanked.
fn normalised(v: &serde_json::Value) -> serde_json::Value {
    let mut v = v.clone();
    if let Some(list) = v.pointer_mut("/rule/attribute").and_then(|a| a.as_array_mut()) {
        for a in list.iter_mut() {
            if a.get("name").and_then(|n| n.as_str()) == Some(IGNORED_VALUE_ATTR)
                && let Some(m) = a.as_object_mut()
            {
                m.insert("stringValue".into(), serde_json::Value::String("<hash>".into()));
            }
        }
    }
    v
}

fn record_key(v: &serde_json::Value) -> String {
    v.pointer("/rule/name")
        .or_else(|| v.pointer("/sourceFile/name"))
        .and_then(|n| n.as_str())
        .map_or_else(|| v.to_string(), str::to_string)
}

/// Result of comparing generated NDJSON with Bazel's.
#[derive(Debug, Default)]
struct Diff {
    generated: usize,
    bazel: usize,
    matched: usize,
    missing: Vec<String>,
    extra: Vec<String>,
    shape: Vec<String>,
    value: Vec<String>,
    shapes: std::collections::BTreeSet<String>,
}

impl Diff {
    fn structural_ok(&self) -> bool {
        self.missing.is_empty() && self.extra.is_empty() && self.shape.is_empty()
    }

    fn report(&self) -> String {
        let mut s = format!(
            "records: generated {}, bazel {}, matched {}; missing {}, extra {}, shape diffs {}, value diffs {}, \
distinct shapes {}\n",
            self.generated,
            self.bazel,
            self.matched,
            self.missing.len(),
            self.extra.len(),
            self.shape.len(),
            self.value.len(),
            self.shapes.len()
        );
        for (title, list) in
            [("missing", &self.missing), ("extra", &self.extra), ("shape", &self.shape), ("value", &self.value)]
        {
            for line in list.iter().take(10) {
                let _ = writeln!(s, "  {title}: {line}");
            }
        }
        s
    }
}

fn parse_ndjson(text: &str, what: &str) -> Result<std::collections::BTreeMap<String, serde_json::Value>, String> {
    let mut m = std::collections::BTreeMap::new();
    for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let v: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("{what}:{}: invalid JSON: {e}", n + 1))?;
        m.insert(record_key(&v), v);
    }
    Ok(m)
}

fn compare_ndjson(generated: &str, bazel: &str) -> Result<Diff, String> {
    let g = parse_ndjson(generated, "generated")?;
    let b = parse_ndjson(bazel, "bazel")?;
    let mut d = Diff { generated: g.len(), bazel: b.len(), ..Diff::default() };
    for (k, bv) in &b {
        let Some(gv) = g.get(k) else {
            d.missing.push(k.clone());
            continue;
        };
        let (gs, bs) = (record_shape(gv), record_shape(bv));
        d.shapes.insert(bs.clone());
        if gs != bs {
            d.shape.push(format!("{k}\n    generated {gs}\n    bazel     {bs}"));
            continue;
        }
        if normalised(gv) != normalised(bv) {
            d.value.push(format!("{k}\n    generated {}\n    bazel     {}", normalised(gv), normalised(bv)));
            continue;
        }
        d.matched += 1;
    }
    d.extra = g.keys().filter(|k| !b.contains_key(*k)).cloned().collect();
    Ok(d)
}

/// Order-independent digest of an NDJSON stream with the rule hash blanked: `(records, hex digest)`.
fn ndjson_digest(text: &str) -> Result<(usize, String), String> {
    let mut lines = Vec::new();
    for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", n + 1))?;
        lines.push(normalised(&v).to_string());
    }
    lines.sort();
    let joined = lines.join("\n");
    Ok((lines.len(), format!("{:016x}{:016x}", fnv64(0, joined.as_bytes()), fnv64(1, joined.as_bytes()))))
}

fn read(path: &str) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
}

fn run_compare(args: &[String]) -> Result<(), String> {
    match args {
        [flag, a, b] if flag == "--compare" => {
            let d = compare_ndjson(&read(a)?, &read(b)?)?;
            print!("{}", d.report());
            if d.structural_ok() {
                println!("structural diff: OK ({} value diffs)", d.value.len());
                Ok(())
            } else {
                Err("structural diff: generated NDJSON does not match Bazel's".into())
            }
        }
        [flag, a, b] if flag == "--compare-lines" => {
            let set = |t: String| t.lines().map(str::to_string).collect::<std::collections::BTreeSet<_>>();
            let (x, y) = (set(read(a)?), set(read(b)?));
            let only_a: Vec<_> = x.difference(&y).take(10).cloned().collect();
            let only_b: Vec<_> = y.difference(&x).take(10).cloned().collect();
            println!("lines: {} vs {}; only in first {:?}; only in second {:?}", x.len(), y.len(), only_a, only_b);
            if only_a.is_empty() && only_b.is_empty() { Ok(()) } else { Err("line sets differ".into()) }
        }
        [flag, a] if flag == "--digest" => {
            let (n, h) = ndjson_digest(&read(a)?)?;
            println!("{n} {h}");
            Ok(())
        }
        _ => Err(USAGE.to_string()),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------------------------------------------

pub fn run(_root: &Path, args: &[String]) -> Result<(), String> {
    if args.first().is_some_and(|a| matches!(a.as_str(), "--compare" | "--compare-lines" | "--digest")) {
        return run_compare(args);
    }
    let started = Instant::now();
    let cfg = Config::parse(args)?;
    let plan = Plan::new(cfg)?;
    let stats = plan.generate()?;
    let secs = started.elapsed().as_secs_f64();
    println!(
        "gen-scale: {} targets in {} packages -> {} ({:.2} s; query {} records / {} B; workspace {} files / {} B; \
infos {} files; bep {} events / {} B)",
        stats.targets,
        stats.packages,
        plan.cfg.out.display(),
        secs,
        stats.query_records,
        stats.query_bytes,
        stats.workspace.files,
        stats.workspace.bytes,
        stats.infos.files,
        stats.bep_events,
        stats.bep_bytes
    );
    println!("GEN_SCALE_SECONDS={secs:.3}");
    Ok(())
}

#[cfg(test)]
mod tests;
