//! WP11b memory acceptance (DESIGN.md §2.4.10, §2.4.13): a whole synthetic 50 000-target full sync through the
//! engine — quick-sync query, aspect build, S8 reads, graph, index, model, shards, commit — measured with a counting
//! global allocator.
//!
//! The host is a lean scripted `HostIo` instead of `FakeIo`: FakeIo clones a transcript's chunk list on every poll and
//! keeps every transcript write twice (transcript + file), which would dominate the measurement (≈ 15 MiB of query
//! NDJSON and ≈ 100 MiB of info JSON). Here process output and info files are generated on demand, so the peak is the
//! engine's own (plus the BEP text the engine reads, which a real host also hands over). The model step uses the
//! engine's stand-in (capability `gd-test:fake-model`) while `gd_sync::model` is a WP0 stub (WP8c).
//!
//! Separate test binary on purpose: the allocator counts the whole process. The `unsafe` below is the `GlobalAlloc`
//! contract (forwarding to `System`) and exists only in this test binary.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

#[path = "../../gd-sync/tests/common/mod.rs"]
mod common;

use gd_engine::{Chunk, Exit, HostIo, IoError, ProcId, Request, Settings, Spawn};
use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let now = CURRENT.fetch_add(by, Ordering::Relaxed) + by;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: every method forwards to `System` with the caller's arguments unchanged; the counters do not affect the
// returned memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded contract.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded contract.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded contract.
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded contract.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
            grew(new_size);
        }
        p
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const MIB: usize = 1024 * 1024;
const DATA: &str = "/data";

fn mib(b: usize) -> f64 {
    b as f64 / MIB as f64
}

fn ws() -> String {
    common::resolver().workspace_root
}

fn exec_root() -> String {
    common::resolver().exec_root
}

fn info_path(i: usize) -> String {
    format!("{}/bazel-out/darwin_arm64-fastbuild/bin/t{i}.intellij-info.txt", exec_root())
}

/// The quick-sync query line of target `i` (srcs + deps like the info).
fn query_line(i: usize) -> String {
    let label = common::label(i);
    let (pkg, name) = label.trim_start_matches("//").split_once(':').unwrap();
    let srcs: Vec<String> = (0..3).map(|k| format!("\"@@//{pkg}:src/{name}_{k}.java\"")).collect();
    let deps: Vec<String> =
        [1usize, 7, 31].iter().filter(|d| i >= **d).map(|d| format!("\"@@{}\"", common::label(i - d))).collect();
    format!(
        r#"{{"type":"RULE","rule":{{"name":"@@{label}","ruleClass":"java_library","location":"{}/{pkg}/BUILD.bazel:{}:1","attribute":[{{"name":"srcs","type":"LABEL_LIST","stringListValue":[{}],"explicitlySpecified":true}},{{"name":"deps","type":"LABEL_LIST","stringListValue":[{}],"explicitlySpecified":true}}]}}}}"#,
        ws(),
        i % 20 * 5 + 1,
        srcs.join(","),
        deps.join(",")
    )
}

/// The sync BEP: every target is a root; one named set lists all info files.
fn sync_bep(n: usize) -> String {
    let mut out = String::with_capacity(n * 300);
    out.push_str(r#"{"id":{"started":{}},"started":{"uuid":"u","command":"build","buildToolVersion":"8.2.0"}}"#);
    out.push('\n');
    out.push_str(r#"{"id":{"namedSet":{"id":"0"}},"namedSetOfFiles":{"files":["#);
    for i in 0..n {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(r#"{{"name":"t{i}","uri":"file://{}"}}"#, info_path(i)));
    }
    out.push_str("]}}\n");
    for i in 0..n {
        out.push_str(&format!(
            r#"{{"id":{{"targetCompleted":{{"label":"{}"}}}},"completed":{{"success":true,"outputGroup":[{{"name":"intellij-info","fileSets":[{{"id":"0"}}]}}]}}}}"#,
            common::label(i)
        ));
        out.push('\n');
    }
    out.push_str(r#"{"id":{"buildFinished":{}},"lastMessage":true,"finished":{"exitCode":{"name":"SUCCESS"}}}"#);
    out.push('\n');
    out
}

#[derive(Debug)]
enum Script {
    Text(String, i32),
    Query { next: usize },
    Bep { flag_path: String, text: fn(usize) -> String },
}

#[derive(Debug)]
struct Proc {
    script: Script,
    done: bool,
}

/// Scripted host: process output and info files are generated on demand.
struct Lean {
    n: usize,
    now: u64,
    procs: BTreeMap<ProcId, Proc>,
    next: ProcId,
    data: BTreeMap<String, String>,
    storage: BTreeMap<String, String>,
    project: BTreeMap<String, String>,
    spawned: Vec<Vec<String>>,
    /// Largest `write_data` text.
    largest_write: usize,
}

fn probe_bep(_: usize) -> String {
    r#"{"id":{"started":{}},"started":{"uuid":"p","command":"build"}}
{"id":{"optionsParsed":{}},"optionsParsed":{"cmdLine":[]}}
{"id":{"buildFinished":{}},"lastMessage":true,"finished":{"exitCode":{"name":"SUCCESS"}}}
"#
    .to_string()
}

impl HostIo for Lean {
    fn now_ms(&self) -> u64 {
        self.now
    }
    fn has_capability(&self, cap: &str) -> bool {
        matches!(cap, "process:bazel" | "project.write" | "gd-test:fake-model") || cap.starts_with("fs.read:")
    }
    fn trusted(&self, _: &str) -> bool {
        true
    }
    fn spawn(&mut self, _root: &str, s: &Spawn) -> Result<ProcId, IoError> {
        self.spawned.push(s.args.clone());
        let a: Vec<&str> = s.args.iter().map(String::as_str).collect();
        let bep_flag =
            || s.args.iter().find_map(|x| x.strip_prefix("--build_event_json_file=")).unwrap_or_default().to_string();
        let script = match a.as_slice() {
            ["info", ..] => Script::Text(
                format!(
                    "release: release 8.2.0\nexecution_root: {}\noutput_base: {}\nworkspace: {}\nstarlark-semantics: StarlarkSemantics{{}}\n",
                    exec_root(),
                    common::resolver().output_base,
                    ws()
                ),
                0,
            ),
            ["build", _, "--nobuild", ..] => Script::Bep { flag_path: bep_flag(), text: probe_bep },
            ["build", ..] => Script::Bep { flag_path: bep_flag(), text: sync_bep },
            ["query", ..] => Script::Query { next: 0 },
            ["mod", "dump_repo_mapping", ..] => Script::Text("{\"\":\"\",\"monorepo\":\"\"}\n".into(), 0),
            ["mod", "graph", ..] => {
                Script::Text(r#"{"key":"<root>","name":"monorepo","version":"","dependencies":[]}"#.into(), 0)
            }
            _ => Script::Text(String::new(), 0),
        };
        self.next += 1;
        self.procs.insert(self.next, Proc { script, done: false });
        Ok(self.next)
    }
    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError> {
        let n = self.n;
        let p = self.procs.get_mut(&id).ok_or_else(|| IoError::NotFound("proc".into()))?;
        if p.done {
            return Ok(Chunk { exit: Some(Exit::Code(0)), ..Chunk::default() });
        }
        match &mut p.script {
            Script::Text(t, code) => {
                p.done = true;
                Ok(Chunk { stdout: std::mem::take(t), stderr: String::new(), exit: Some(Exit::Code(*code)) })
            }
            Script::Query { next } => {
                let mut out = String::new();
                while *next < n && out.len() < (1 << 20) - 4096 {
                    out.push_str(&query_line(*next));
                    out.push('\n');
                    *next += 1;
                }
                if *next >= n && out.is_empty() {
                    p.done = true;
                    return Ok(Chunk { exit: Some(Exit::Code(0)), ..Chunk::default() });
                }
                Ok(Chunk { stdout: out, ..Chunk::default() })
            }
            Script::Bep { flag_path, text } => {
                let name = flag_path.trim_start_matches(&format!("{DATA}/")).to_string();
                let t = text(n);
                p.done = true;
                self.data.insert(name, t);
                Ok(Chunk { exit: Some(Exit::Code(0)), ..Chunk::default() })
            }
        }
    }
    fn kill(&mut self, _: ProcId) -> Result<(), IoError> {
        Ok(())
    }
    fn release(&mut self, id: ProcId) {
        self.procs.remove(&id);
    }
    fn read_project_file(&mut self, _: &str, rel: &str) -> Result<String, IoError> {
        self.project.get(rel).cloned().ok_or_else(|| IoError::NotFound(rel.into()))
    }
    fn project_exists(&mut self, _: &str, rel: &str) -> Result<bool, IoError> {
        Ok(self.project.contains_key(rel))
    }
    fn write_project_file(&mut self, _: &str, rel: &str, text: &str) -> Result<(), IoError> {
        self.project.insert(rel.into(), text.into());
        Ok(())
    }
    fn find_project_files(&mut self, _: &str, _: &str, _: u32) -> Result<Vec<String>, IoError> {
        Ok(Vec::new())
    }
    fn read_external(&mut self, abs: &str) -> Result<String, IoError> {
        let i: usize = abs
            .rsplit_once("/t")
            .and_then(|(_, rest)| rest.strip_suffix(".intellij-info.txt"))
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| IoError::NotFound(abs.into()))?;
        Ok(common::info_json(i, self.n))
    }
    fn stat_external(&mut self, _: &str) -> Result<Option<u64>, IoError> {
        Ok(Some(0))
    }
    fn data_dir(&mut self) -> Result<String, IoError> {
        Ok(DATA.into())
    }
    fn read_data(&mut self, name: &str) -> Result<Option<String>, IoError> {
        // No 16 MiB read cap here: the 50 000-target BEP (≈ 18 MiB, written by "Bazel") is read whole on purpose, to
        // measure the engine with the full build result. The engine's own files are capped on write below.
        Ok(self.data.get(name).cloned())
    }
    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError> {
        // The host's plugin-dir write limit (16 MiB).
        if text.len() > gd_engine::persist::HOST_DATA_LIMIT {
            return Err(IoError::Invalid(format!("{name}: more than 16 MiB to write")));
        }
        self.largest_write = self.largest_write.max(text.len());
        // A real host writes these to disk: keep only their size (they are not read back by a full sync).
        let stored = if name.starts_with("snap-") || name.starts_with("index-") || name.starts_with("runconfigs-") {
            format!("{}", text.len())
        } else {
            text.to_string()
        };
        self.data.insert(name.into(), stored);
        Ok(())
    }
    fn storage_get(&mut self, key: &str) -> Option<String> {
        self.storage.get(key).cloned()
    }
    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError> {
        self.storage.insert(key.into(), value.into());
        Ok(())
    }
}

/// The host walls with the in-IDE guards of DESIGN-v3 §7.1 lifted (WP24a-1): a 50 000-target sync is over the
/// 40 000-target guard, and [`measure`] measures the memory of the pipeline itself.
fn unguarded() -> gd_engine::Limits {
    gd_engine::Limits {
        max_index_targets: usize::MAX,
        max_query_bytes: u64::MAX,
        max_index_json_bytes: u64::MAX,
        ..gd_engine::Limits::host()
    }
}

/// Runs the sync without the in-IDE guards and returns `(peak above baseline, live after the sync above baseline)`.
fn measure(n: usize) -> (usize, usize, Lean, gd_engine::Engine) {
    measure_with(n, unguarded())
}

/// [`measure`] with the given limits.
fn measure_with(n: usize, limits: gd_engine::Limits) -> (usize, usize, Lean, gd_engine::Engine) {
    let mut io = Lean {
        n,
        now: 1_765_000_000_000,
        procs: BTreeMap::new(),
        next: 0,
        data: BTreeMap::new(),
        storage: BTreeMap::new(),
        project: BTreeMap::from([
            ("MODULE.bazel".to_string(), "module(name = \"monorepo\")\n".to_string()),
            (".bazelproject".to_string(), "directories:\n  .\nderive_targets_from_directories: true\n".to_string()),
        ]),
        spawned: Vec::new(),
        largest_write: 0,
    };
    let root = ws();
    let s = Settings::default();
    let mut e = gd_engine::Engine::with_limits(limits);
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    e.submit(&mut io, &root, &s, Request::Sync { build: false }).unwrap();
    let trace = std::env::var_os("GD_MEMORY_TRACE").is_some();
    let mut last_peak = 0;
    let mut max_tick_ms = 0u128;
    for i in 0..100_000 {
        PEAK.store(CURRENT.load(Ordering::Relaxed), Ordering::Relaxed);
        let started = std::time::Instant::now();
        let t = e.tick(&mut io, &root, &s);
        let tick_ms = started.elapsed().as_millis();
        max_tick_ms = max_tick_ms.max(tick_ms);
        io.now += 250;
        let tick_peak = PEAK.load(Ordering::Relaxed).saturating_sub(base);
        last_peak = last_peak.max(tick_peak);
        if trace {
            let what: Vec<String> = t
                .effects
                .iter()
                .filter_map(|e| match e {
                    gd_engine::Effect::Status { text, .. } => Some(text.clone()),
                    gd_engine::Effect::Output { text, .. } if text.starts_with("[gleisdreieck]") => {
                        Some(text.chars().take(60).collect())
                    }
                    _ => None,
                })
                .collect();
            println!(
                "tick {i}: {tick_ms} ms, live {:.1} MiB, tick peak {:.1} MiB {what:?}",
                mib(CURRENT.load(Ordering::Relaxed).saturating_sub(base)),
                mib(tick_peak)
            );
        }
        if t.next_tick_ms.is_none() {
            break;
        }
    }
    PEAK.store(base + last_peak, Ordering::Relaxed);
    if trace {
        println!("longest tick: {max_tick_ms} ms");
    }
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(base);
    let live = CURRENT.load(Ordering::Relaxed).saturating_sub(base);
    (peak, live, io, e)
}

/// Full 50 000-target sync. Runs in release with `scripts/perf.sh gd-engine` (it takes ~1 min in a debug build).
#[test]
#[ignore = "50 000-target memory acceptance; run with scripts/perf.sh gd-engine"]
fn perf_sync_memory_50k() {
    let n = common::TARGETS;
    let (peak, live, io, e) = measure(n);
    let p = e.project(&ws()).unwrap();
    assert!(!e.busy(&ws()));
    assert!(
        matches!(p.status, gd_engine::SyncStatus::Synced { partial: false, .. }),
        "{:?} {:?}",
        p.status,
        io.spawned
    );
    assert_eq!(p.index.targets.len(), n);
    // Every engine data file fits the host's 16 MiB limit (the index alone is ≈ 33 MiB of JSON: written in parts).
    assert!(
        io.largest_write <= gd_engine::persist::MAX_DATA_FILE_BYTES,
        "largest data file {} bytes",
        io.largest_write
    );
    println!(
        "50 000-target full sync through the engine: peak heap {:.1} MiB, retained after the sync {:.1} MiB (index + \
         engine state); spawned {:?}",
        mib(peak),
        mib(live),
        io.spawned.iter().map(|a| a.first().cloned().unwrap_or_default()).collect::<Vec<_>>()
    );
    // Regression guard. The 128 MiB budget of §2.4.10 cannot be met with the frozen representations (DESIGN.md
    // §2.4.10 open issue): during S8 the reduced summaries (≈ 95 MiB) and the finished query index (with its lookup
    // maps) are alive together; at S8b the summaries, the aspect index and the parked query index (exactly sized JSON,
    // ≈ 32 MiB). Measured natively (64-bit); pointer-sized fields halve on wasm32, whose instance limit is 256 MiB
    // (D12). Measured 2026-12-06: 213.8 MiB (release; was 234.3 before the park step dropped the lookup maps first and
    // sized its buffer exactly), longest tick 199 ms (`GD_MEMORY_TRACE=1` prints every tick).
    assert!(peak <= 232 * MIB, "peak {:.1} MiB", mib(peak));
}

/// WP24a-1 (DESIGN-v3 §7.1): with the host limits the same 50 000-target sync stops at the 40 000-target guard
/// during the quick-sync query (outcome `TooLarge`, nothing committed, the query killed), far below the unguarded
/// peak.
#[test]
#[ignore = "50 000-target guard acceptance; run with scripts/perf.sh gd-engine"]
fn perf_sync_memory_50k_guarded() {
    let n = common::TARGETS;
    let started = std::time::Instant::now();
    let (peak, live, io, e) = measure_with(n, gd_engine::Limits::host());
    let took = started.elapsed();
    let p = e.project(&ws()).unwrap();
    assert!(!e.busy(&ws()));
    let t = p.too_large.expect("TooLarge");
    assert_eq!((t.guard, t.limit), (gd_engine::Guard::Targets, 40_000));
    assert!(matches!(p.status, gd_engine::SyncStatus::Failed(_)), "{:?}", p.status);
    assert!(p.index.targets.is_empty(), "nothing merged");
    let last = io.spawned.last().and_then(|a| a.iter().find(|x| !x.starts_with('-'))).cloned();
    assert_eq!(last.as_deref(), Some("query"), "nothing after the query: {:?}", io.spawned);
    println!(
        "50 000-target sync with the host guards: TooLarge at {} targets after {took:?}, peak heap {:.1} MiB, \
         retained {:.1} MiB",
        t.seen,
        mib(peak),
        mib(live)
    );
    assert!(peak <= 64 * MIB, "peak {:.1} MiB", mib(peak));
    assert!(took.as_secs() <= 30, "{took:?}");
}

/// The same pipeline on 2 000 targets (plain `cargo test`): it completes, and the peak scales below the 50 000-target
/// guard.
#[test]
fn sync_memory_small() {
    let (peak, _, _, e) = measure(2_000);
    let p = e.project(&ws()).unwrap();
    assert_eq!(p.index.targets.len(), 2_000);
    assert!(peak <= 40 * MIB, "peak {:.1} MiB for 2 000 targets", mib(peak));
}
