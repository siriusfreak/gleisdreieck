//! WP24a-1 acceptance: `Limits`, the §7.1 guards and the `TooLarge` outcome over `FakeIo` (host limits unless a test
//! says otherwise), `HostIo::interrupt` (default = kill), `Engine::with_limits`.

use super::*;
use crate::fake::{FAKE_OUTPUT_BASE, FAKE_WORKSPACE, FakeIo, Transcript};
use crate::persist::{self, Meta, keys};
use crate::{Chunk, Effect, Engine, HostIo, IoError, JobKind, ProcId, Request, Settings, Spawn, SyncStatus};
use std::path::Path;

const ROOT: &str = FAKE_WORKSPACE;
const REC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/recorded/bazel-8.2.0/ws-minimal");
const WS_MINIMAL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/ws-minimal");

// ---- helpers --------------------------------------------------------------------------------------------------------

fn add_tree(io: &mut FakeIo, base: &Path, dir: &Path) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().filter_map(Result::ok).map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name.starts_with("bazel-") || name == ".git" || name.starts_with(".e2e") {
            continue;
        }
        if p.is_dir() {
            add_tree(io, base, &p);
        } else if let Ok(text) = std::fs::read_to_string(&p) {
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            io.add_project_file(ROOT, &rel, &text);
        }
    }
}

/// A recorded ws-minimal transcript with its `writes` loaded.
fn transcript(name: &str) -> Transcript {
    let text = std::fs::read_to_string(format!("{REC}/transcripts/{name}")).unwrap();
    let mut t: Transcript = serde_json::from_str(&text).unwrap();
    t.name = name.to_string();
    for w in &mut t.writes {
        if w.text.is_none()
            && let Some(f) = &w.file
        {
            w.text = Some(std::fs::read_to_string(format!("{REC}/{f}")).unwrap());
        }
    }
    t
}

/// FakeIo with the ws-minimal sources, the fake model, `fs.read` on the output base and the given transcripts.
fn io_with(transcripts: &[&str]) -> FakeIo {
    let mut io = FakeIo::new();
    add_tree(&mut io, Path::new(WS_MINIMAL), Path::new(WS_MINIMAL));
    io.grant(crate::sync::FAKE_MODEL_CAPABILITY);
    io.grant(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    for t in transcripts {
        io.push_transcript(transcript(t));
    }
    io
}

/// `streamed_jsonproto` output of `n` rules `//p<i>:t<i>`, each with `srcs` source files (`src_len` bytes of name).
fn query_output(n: usize, srcs: usize, src_len: usize) -> String {
    let pad = "x".repeat(src_len);
    let mut out = String::with_capacity(n * (220 + srcs * (src_len + 24)));
    for i in 0..n {
        let files: Vec<String> = (0..srcs).map(|j| format!("\"@@//p{i}:{pad}{j}.java\"")).collect();
        out.push_str(&format!(
            "{{\"type\":\"RULE\",\"rule\":{{\"name\":\"@@//p{i}:t{i}\",\"ruleClass\":\"java_library\",\
             \"location\":\"{ROOT}/p{i}/BUILD.bazel:1:1\",\"attribute\":[\
             {{\"name\":\"name\",\"type\":\"STRING\",\"stringValue\":\"t{i}\",\"explicitlySpecified\":true}},\
             {{\"name\":\"srcs\",\"type\":\"LABEL_LIST\",\"stringListValue\":[{}],\"explicitlySpecified\":true}}]}}}}\n",
            files.join(",")
        ));
    }
    out
}

fn query_transcript(stdout: &str) -> Transcript {
    Transcript::simple(&["query", "--query_file="], stdout, "Loading: 0 packages loaded\n", 0)
}

fn run(io: &mut FakeIo, e: &mut Engine) -> Vec<Effect> {
    io.run_until_idle(e, ROOT, &Settings::default(), 2_000)
}

fn finished(effects: &[Effect]) -> Vec<(JobKind, bool)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::JobFinished { kind, ok, .. } => Some((*kind, *ok)),
            _ => None,
        })
        .collect()
}

fn last_status(effects: &[Effect]) -> (String, String) {
    effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::Status { text, tooltip, .. } => Some((text.clone(), tooltip.clone())),
            _ => None,
        })
        .unwrap_or_default()
}

fn notifications(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Notify { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect()
}

fn outputs(effects: &[Effect]) -> String {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Output { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn stored_meta(io: &FakeIo) -> Meta {
    io.storage_value(&keys::meta(&persist::root_hash(ROOT))).and_then(|t| Meta::parse(ROOT, t)).unwrap()
}

/// Data-dir writes of index parts since write-log position `from`.
fn index_writes_since(io: &FakeIo, from: usize) -> Vec<String> {
    io.write_log()
        .get(from..)
        .unwrap_or_default()
        .iter()
        .filter(|(kind, n)| kind == "data" && n.starts_with("index-"))
        .map(|(_, n)| n.clone())
        .collect()
}

fn assert_clean(io: &FakeIo) {
    assert!(io.live_handles().is_empty(), "live handles: {:?}", io.live_handles());
    let mut spawned: Vec<_> = io.spawned().iter().map(|s| s.id).collect();
    let mut released = io.released().to_vec();
    spawned.sort_unstable();
    released.sort_unstable();
    assert_eq!(spawned, released);
}

/// A quick sync of ws-minimal (the "previous index"); returns the engine and the sorted labels.
fn quick_synced(io: &mut FakeIo, limits: Limits) -> (Engine, Vec<String>) {
    let mut e = Engine::with_limits(limits);
    e.submit(io, ROOT, &Settings::default(), Request::QuickSync).unwrap();
    let effects = run(io, &mut e);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, true)], "{}", outputs(&effects));
    let labels = labels(&e);
    assert!(labels.len() >= 10, "{labels:?}");
    (e, labels)
}

fn labels(e: &Engine) -> Vec<String> {
    let mut l: Vec<String> = e.project(ROOT).unwrap().index.targets.iter().map(|t| t.label.clone()).collect();
    l.sort();
    l
}

// ---- Limits values --------------------------------------------------------------------------------------------------

#[test]
fn host_limits_are_the_v2_1_constants_plus_the_guards() {
    let h = Limits::host();
    assert_eq!(h, Limits::default());
    assert_eq!(Engine::new().limits(), &h);
    assert_eq!(h.slice_ms, 200);
    assert_eq!(h.max_live_handles, 4);
    assert_eq!(h.bep_max_bytes, 16 << 20);
    assert_eq!(h.max_lossless_bytes, 128 << 20);
    assert_eq!(h.query_max_bytes, 128 << 20);
    assert_eq!(h.data_max_bytes, 64 << 20);
    assert_eq!(h.max_stdout, 64 << 20);
    assert_eq!(h.infos_per_tick, 300);
    assert_eq!(h.package_reads_max, 2_000);
    assert_eq!(h.park_index_targets, 20_000);
    // §7.1 guards, each below the host wall it protects.
    assert_eq!(h.max_index_targets, 40_000);
    assert_eq!(h.max_query_bytes, 96 << 20);
    assert!(h.max_query_bytes < u64::from(h.query_max_bytes));
    assert_eq!(h.max_index_json_bytes, 12 << 20);
    assert!(h.max_index_json_bytes < persist::HOST_DATA_LIMIT as u64);
    assert_eq!(h.large_build_files, crate::FIND_CAP);
}

#[test]
fn native_limits_lift_caps_and_guards() {
    let n = Limits::native();
    let h = Limits::host();
    assert_eq!(Engine::with_limits(n).limits(), &n);
    assert!(n.max_live_handles > h.max_live_handles);
    assert!(n.bep_max_bytes > h.bep_max_bytes);
    assert!(n.max_lossless_bytes > h.max_lossless_bytes && n.query_max_bytes > h.query_max_bytes);
    assert!(n.data_max_bytes > h.data_max_bytes && n.max_stdout > h.max_stdout);
    assert!(n.infos_per_tick > h.infos_per_tick && n.package_reads_max > h.package_reads_max);
    assert_eq!(n.park_index_targets, usize::MAX, "no parking natively");
    assert_eq!(n.check_targets(usize::MAX), None);
    assert_eq!(n.check_query_bytes(u64::MAX), None);
    assert!(!n.is_large(u32::MAX - 1));
    let mut idx = TargetIndex::default();
    idx.targets.push(gd_index::TargetSummary::new("//a:b", "x", gd_index::IndexSource::Query));
    assert_eq!(n.check_index_json(&idx), None);
}

#[test]
fn guard_checks_trip_strictly_above_the_limit() {
    let h = Limits::host();
    assert_eq!(h.check_targets(40_000), None);
    assert_eq!(h.check_targets(40_001), Some(TooLarge { guard: Guard::Targets, limit: 40_000, seen: 40_001 }));
    assert_eq!(h.check_query_bytes(96 << 20), None);
    assert_eq!(h.check_query_bytes((96 << 20) + 1).map(|t| t.guard), Some(Guard::QueryBytes));
    assert!(!h.is_large(9_999));
    assert!(h.is_large(10_000));
}

#[test]
fn index_json_len_matches_serde_and_stops_after_the_limit() {
    let mut idx = TargetIndex::default();
    for i in 0..500 {
        let mut t = gd_index::TargetSummary::new(&format!("//p{i}:t{i}"), "java_library", gd_index::IndexSource::Query);
        t.srcs = vec![format!("p{i}/A.java"), format!("p{i}/B.java")];
        idx.targets.push(t);
    }
    idx.deps.insert("//p1:t1".into(), vec!["//p2:t2".into()]);
    idx.finish();
    let exact = serde_json::to_string(&idx).unwrap().len() as u64;
    assert_eq!(index_json_len(&idx, u64::MAX), exact);
    let early = index_json_len(&idx, 1_000);
    assert!(early > 1_000 && early < exact, "{early} vs {exact}");
    let limits = Limits { max_index_json_bytes: exact, ..Limits::host() };
    assert_eq!(limits.check_index_json(&idx), None);
    let limits = Limits { max_index_json_bytes: exact - 1, ..Limits::host() };
    let t = limits.check_index_json(&idx).unwrap();
    assert_eq!((t.guard, t.limit), (Guard::IndexJson, exact - 1));
    assert!(t.seen > t.limit);
    // The persisted parts carry the same items (a few bytes of framing per part).
    let mut total = 0usize;
    persist::index_parts(&idx, persist::MAX_DATA_FILE_BYTES, |_, s| {
        total += s.len();
        Ok(())
    })
    .unwrap();
    assert!((total as u64).abs_diff(exact) < 64, "{total} vs {exact}");
}

#[test]
fn too_large_texts_and_meta_round_trip() {
    let t = TooLarge::new(Guard::Targets, 40_000usize, 40_001usize);
    assert_eq!(t.reason(), "The project view selects more than 40,000 targets, the limit of the in-IDE engine.");
    assert!(t.body().contains("Install gleisdreieck-daemon") && t.body().contains("narrow the project view"));
    assert_eq!(t.to_string(), t.reason());
    assert!(TooLarge::new(Guard::QueryBytes, 96u64 << 20, 0u64).reason().contains("96 MiB"));
    assert!(TooLarge::new(Guard::IndexJson, 12u64 << 20, 0u64).reason().contains("12 MiB"));
    assert_eq!(TooLarge::STATUS, "Bazel: repository too large for in-IDE mode");

    let mut m = Meta::new(ROOT);
    let plain = m.to_json();
    assert!(!plain.contains("too_large") && !plain.contains("large_build_files"), "v2.1 records unchanged: {plain}");
    m.too_large = Some(t);
    m.large_build_files = Some(12_000);
    let back = Meta::parse(ROOT, &m.to_json()).unwrap();
    assert_eq!(back, m);
    assert!(m.to_json().contains(r#""too_large":{"guard":"targets","limit":40000,"seen":40001}"#), "{}", m.to_json());
    // A guard of a newer version does not lose the record.
    let newer = m.to_json().replace(r#""guard":"targets""#, r#""guard":"memory","extra":1"#);
    let back = Meta::parse(ROOT, &newer).unwrap();
    assert_eq!(back.too_large.map(|t| t.guard), Some(Guard::Unknown));
    assert_eq!(back.last_sync_ms, m.last_sync_ms);
}

// ---- FakeIo scenarios: the target guard -----------------------------------------------------------------------------

/// Acceptance (CI): a quick sync whose query returns 40 001 targets stops at the guard: the query is killed, the
/// previous index stays (memory and files), outcome `TooLarge` with its status, notification and meta marker.
#[test]
fn quick_sync_with_40_001_targets_is_too_large_and_keeps_the_previous_index() {
    let mut io = io_with(&["01-info.json", "03-query.json"]);
    let (mut e, before) = quick_synced(&mut io, Limits::host());
    let index_files: Vec<(String, String)> = io
        .write_log()
        .iter()
        .filter(|(k, n)| k == "data" && n.starts_with("index-"))
        .map(|(_, n)| (n.clone(), io.data_file(n).unwrap().to_string()))
        .collect();
    assert!(!index_files.is_empty());
    let log_mark = io.write_log().len();

    io.push_transcript(query_transcript(&query_output(40_001, 0, 0)));
    e.submit(&mut io, ROOT, &Settings::default(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e);

    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, false)]);
    let query = io.spawned().last().unwrap();
    assert!(query.args.iter().any(|a| a == "query"));
    assert!(io.killed().contains(&query.id), "the query process is killed");
    assert_clean(&io);
    let t = TooLarge { guard: Guard::Targets, limit: 40_000, seen: 40_001 };
    let (text, tip) = last_status(&effects);
    assert_eq!(text, TooLarge::STATUS);
    assert_eq!(tip, t.reason());
    assert_eq!(notifications(&effects), vec![TooLarge::TITLE.to_string()]);
    assert!(outputs(&effects).contains("stopped (in-IDE limit: The project view selects more than 40,000 targets"));
    let p = e.project(ROOT).unwrap();
    assert_eq!(p.too_large, Some(t));
    assert_eq!(p.status, SyncStatus::Failed(t.reason()));
    assert!(p.is_large());
    assert_eq!(labels(&e), before, "previous index kept");
    assert!(index_writes_since(&io, log_mark).is_empty(), "nothing persisted");
    for (name, text) in &index_files {
        assert_eq!(io.data_file(name), Some(text.as_str()));
    }
    assert_eq!(stored_meta(&io).too_large, Some(t));
    assert!(stored_meta(&io).job_in_progress.is_none());
}

/// The guard stops reading before the end: 60 000 targets trip it at the first poll past 40 000.
#[test]
fn target_guard_stops_reading_early() {
    let mut io = io_with(&["01-info.json"]);
    io.push_transcript(query_transcript(&query_output(60_000, 0, 0)));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &Settings::default(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, false)]);
    let t = e.project(ROOT).unwrap().too_large.unwrap();
    assert_eq!(t.guard, Guard::Targets);
    assert!(t.seen > 40_000 && t.seen < 60_000, "{t:?}");
    assert!(e.project(ROOT).unwrap().index.targets.is_empty(), "nothing merged");
    assert_clean(&io);
}

/// The 40 001st target on a last line without a trailing newline is only parsed after the exit: the guard still
/// applies to the final count (verifier fix).
#[test]
fn target_guard_counts_a_last_line_without_newline() {
    let mut out = query_output(40_001, 0, 0);
    assert_eq!(out.pop(), Some('\n'));
    let mut io = io_with(&["01-info.json"]);
    io.push_transcript(query_transcript(&out));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &Settings::default(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, false)]);
    let t = e.project(ROOT).unwrap().too_large.unwrap();
    assert_eq!(t, TooLarge { guard: Guard::Targets, limit: 40_000, seen: 40_001 });
    assert!(e.project(ROOT).unwrap().index.targets.is_empty(), "nothing merged");
    assert_eq!(last_status(&effects).0, TooLarge::STATUS);
    assert_eq!(stored_meta(&io).too_large, Some(t));
    assert_clean(&io);
}

/// 40 000 targets pass, and a passing quick sync clears an earlier `TooLarge` marker.
#[test]
fn exactly_40_000_targets_pass_and_clear_the_marker() {
    let mut io = io_with(&["01-info.json"]);
    io.push_transcript(query_transcript(&query_output(40_001, 0, 0)));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &Settings::default(), Request::QuickSync).unwrap();
    run(&mut io, &mut e);
    assert!(stored_meta(&io).too_large.is_some());

    io.push_transcript(query_transcript(&query_output(40_000, 0, 0)));
    e.submit(&mut io, ROOT, &Settings::default(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, true)], "{}", outputs(&effects));
    let p = e.project(ROOT).unwrap();
    assert_eq!(p.index.targets.len(), 40_000);
    assert_eq!(p.too_large, None);
    assert_eq!(stored_meta(&io).too_large, None);
    assert_ne!(last_status(&effects).0, TooLarge::STATUS);
    assert_clean(&io);
}

/// `Limits::native()` has no guard: the same 40 001 targets sync.
#[test]
fn native_limits_sync_past_the_guard() {
    let mut io = io_with(&["01-info.json"]);
    io.push_transcript(query_transcript(&query_output(40_001, 0, 0)));
    let mut e = Engine::with_limits(Limits::native());
    e.submit(&mut io, ROOT, &Settings::default(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, true)]);
    assert_eq!(e.project(ROOT).unwrap().index.targets.len(), 40_001);
    assert_eq!(io.spawned().last().unwrap().lossless, Some(u32::MAX), "native query cap");
}

/// The query-bytes guard (scaled down: 96 MiB of transcript is too slow for a unit test).
#[test]
fn query_bytes_guard_stops_the_query() {
    let out = query_output(2_000, 0, 0);
    let limit = (out.len() / 2) as u64;
    let mut io = io_with(&["01-info.json"]);
    io.push_transcript(query_transcript(&out));
    let mut e = Engine::with_limits(Limits { max_query_bytes: limit, ..Limits::host() });
    e.submit(&mut io, ROOT, &Settings::default(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, false)]);
    let t = e.project(ROOT).unwrap().too_large.unwrap();
    assert_eq!((t.guard, t.limit), (Guard::QueryBytes, limit));
    assert!(t.seen > limit);
    assert_eq!(last_status(&effects).0, TooLarge::STATUS);
    assert!(io.killed().contains(&io.spawned().last().unwrap().id));
    assert_clean(&io);
}

// ---- FakeIo scenarios: the index JSON guard -------------------------------------------------------------------------

/// Acceptance (CI): a quick sync whose index JSON is over 12 MiB (20 000 targets, under the target and byte guards)
/// persists nothing and ends `TooLarge`; the previous index stays.
#[test]
fn quick_sync_with_index_json_over_12_mib_is_too_large() {
    let out = query_output(20_000, 12, 40);
    assert!((out.len() as u64) < Limits::host().max_query_bytes, "{}", out.len());
    let mut io = io_with(&["01-info.json", "03-query.json"]);
    let (mut e, before) = quick_synced(&mut io, Limits::host());
    let log_mark = io.write_log().len();
    io.push_transcript(query_transcript(&out));
    e.submit(&mut io, ROOT, &Settings::default(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, false)], "{}", outputs(&effects));
    let t = e.project(ROOT).unwrap().too_large.unwrap();
    assert_eq!((t.guard, t.limit), (Guard::IndexJson, 12 << 20));
    assert!(t.seen > 12 << 20);
    assert_eq!(last_status(&effects), (TooLarge::STATUS.to_string(), t.reason()));
    assert_eq!(labels(&e), before, "previous index kept");
    assert!(index_writes_since(&io, log_mark).is_empty(), "no index part written");
    assert_eq!(stored_meta(&io).too_large, Some(t));
    // Not killed: the query had ended normally.
    assert!(!io.killed().contains(&io.spawned().last().unwrap().id));
    assert_clean(&io);
}

/// The full sync's commit (S9) checks the final index: over the limit, nothing is committed (meta, index parts).
#[test]
fn full_sync_commit_over_the_index_json_limit_commits_nothing() {
    // The sizes of ws-minimal's query index and of its final (aspect-merged) index.
    let full = |limits: Limits| {
        let mut io =
            io_with(&["01-info.json", "02-build.json", "07-query.json", "04-mod.json", "05-mod.json", "06-build.json"]);
        io.push_transcript(transcript("09-mod.json"));
        let mut e = Engine::with_limits(limits);
        e.submit(&mut io, ROOT, &Settings::default(), Request::Sync { build: false }).unwrap();
        let effects = run(&mut io, &mut e);
        (io, e, effects)
    };
    let (_, e0, effects) = full(Limits::host());
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    let final_len = index_json_len(&e0.project(ROOT).unwrap().index, u64::MAX);
    let mut q = io_with(&["01-info.json", "07-query.json"]);
    let mut eq = Engine::new();
    eq.submit(&mut q, ROOT, &Settings::default(), Request::QuickSync).unwrap();
    run(&mut q, &mut eq);
    let query_len = index_json_len(&eq.project(ROOT).unwrap().index, u64::MAX);
    assert!(final_len > query_len, "{final_len} vs {query_len}");

    let (io, e, effects) = full(Limits { max_index_json_bytes: query_len, ..Limits::host() });
    assert_eq!(finished(&effects), vec![(JobKind::Sync, false)], "{}", outputs(&effects));
    let t = e.project(ROOT).unwrap().too_large.unwrap();
    assert_eq!((t.guard, t.limit), (Guard::IndexJson, query_len));
    let meta = stored_meta(&io);
    assert_eq!(meta.last_sync_ms, None, "not committed");
    assert_eq!(meta.too_large, Some(t));
    assert!(meta.job_in_progress.is_none());
    let snap_commit_index: Vec<String> = io
        .write_log()
        .iter()
        .filter(|(k, n)| k == "data" && n.starts_with("index-") && n.contains("-b"))
        .map(|(_, n)| n.clone())
        .collect();
    assert!(snap_commit_index.is_empty(), "{snap_commit_index:?}");
    assert_eq!(last_status(&effects).0, TooLarge::STATUS);
    assert_clean(&io);
}

// ---- open / auto-sync behaviour -------------------------------------------------------------------------------------

/// First open of a too-large repository: the quick sync trips the guard and the queued full sync is dropped (no
/// aspect build behind a known wall).
#[test]
fn first_open_drops_the_queued_full_sync_after_too_large() {
    let mut io = io_with(&["01-info.json"]);
    io.push_transcript(query_transcript(&query_output(40_001, 0, 0)));
    let mut e = Engine::new();
    let mut effects = e.open_project(&mut io, ROOT, &Settings::default()).effects;
    effects.extend(run(&mut io, &mut e));
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, false), (JobKind::Sync, false)]);
    assert_eq!(io.spawned().len(), 2, "info + query only: {:?}", io.spawned());
    assert!(!e.busy(ROOT));
    assert_eq!(last_status(&effects).0, TooLarge::STATUS);
    assert_clean(&io);
}

/// A root whose meta carries a `TooLarge` marker starts no automatic sync; a manual sync still runs.
#[test]
fn reopen_with_marker_starts_no_automatic_sync() {
    let mut io = io_with(&["01-info.json"]);
    let mut meta = Meta::new(ROOT);
    let t = TooLarge::new(Guard::Targets, 40_000u64, 52_000u64);
    meta.too_large = Some(t);
    meta.save(&mut io).unwrap();
    for sync_on_open in ["ifNeeded", "always"] {
        let s = Settings { sync_on_open: sync_on_open.into(), ..Settings::default() };
        let mut e = Engine::new();
        let tick = e.open_project(&mut io, ROOT, &s);
        assert!(!e.busy(ROOT), "{sync_on_open}");
        assert_eq!(tick.next_tick_ms, None);
        let tip = format!("{} This Bazel project has not been synced yet.", t.reason());
        assert_eq!(last_status(&tick.effects), (TooLarge::STATUS.to_string(), tip));
        assert_eq!(e.project(ROOT).unwrap().too_large, Some(t));
        assert!(e.submit(&mut io, ROOT, &s, Request::QuickSync).is_ok(), "manual sync allowed");
    }
}

/// Regression (WP24a-1 verification): a later failure while the `TooLarge` marker is set is not hidden behind the
/// "too large" status; the marker's reason stays in the tooltip, and the marker's own failure still shows "too large".
#[test]
fn later_failure_is_not_hidden_by_the_too_large_marker() {
    let t = TooLarge::new(Guard::Targets, 40_000u64, 52_000u64);
    let mut state = crate::ProjectState::new(ROOT);
    state.too_large = Some(t);
    state.status = SyncStatus::Failed(t.reason());
    assert_eq!(crate::engine::resting_status(&state, 0), (TooLarge::STATUS.to_string(), t.reason()));
    state.status = SyncStatus::Failed("ERROR: no such package 'x'".into());
    let (text, tip) = crate::engine::resting_status(&state, 0);
    assert_eq!(text, "Bazel: sync failed");
    assert_eq!(tip, format!("ERROR: no such package 'x'\n{}", t.reason()));
    state.status = SyncStatus::Syncing;
    assert_eq!(crate::engine::resting_status(&state, 0).0, "Bazel: syncing");

    // End to end: reopen with the marker, then a manual quick sync whose query fails.
    let mut io = io_with(&["01-info.json"]);
    let mut meta = Meta::new(ROOT);
    meta.too_large = Some(t);
    meta.save(&mut io).unwrap();
    io.push_transcript(Transcript::simple(
        &["query", "--query_file="],
        "",
        "ERROR: Skipping '//...': no such package 'broken'\n",
        7,
    ));
    let s = Settings::default();
    let mut e = Engine::new();
    e.open_project(&mut io, ROOT, &s);
    let mut effects = e.submit(&mut io, ROOT, &s, Request::QuickSync).unwrap().1.effects;
    effects.extend(run(&mut io, &mut e));
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, false)], "{}", outputs(&effects));
    let (text, tip) = last_status(&effects);
    assert_eq!(text, "Bazel: sync failed", "{tip}");
    assert!(tip.ends_with(&t.reason()), "{tip}");
    assert!(!tip.starts_with(&t.reason()), "the new failure comes first: {tip}");
    assert_eq!(e.project(ROOT).unwrap().too_large, Some(t), "the marker stays");
}

/// `note_build_files`: ≥ 10 000 BUILD files mark the root large (tooltip, meta); the first open then runs only the
/// guarded quick sync, no automatic full sync; fewer files clear the mark.
#[test]
fn large_build_file_count_skips_the_automatic_full_sync() {
    let mut io = io_with(&["01-info.json", "03-query.json"]);
    let mut e = Engine::new();
    let t = e.note_build_files(&mut io, ROOT, 9_999);
    assert!(t.effects.is_empty());
    assert_eq!(e.project(ROOT).unwrap().large_build_files, None);
    e.note_build_files(&mut io, ROOT, 10_000);
    assert_eq!(e.project(ROOT).unwrap().large_build_files, Some(10_000));
    assert!(e.project(ROOT).unwrap().is_large());
    assert_eq!(stored_meta(&io).large_build_files, Some(10_000));

    let mut effects = e.open_project(&mut io, ROOT, &Settings::default()).effects;
    effects.extend(run(&mut io, &mut e));
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, true)], "{}", outputs(&effects));
    let (_, tip) = last_status(&effects);
    assert!(tip.contains("Large repository (10,000+ BUILD files): no automatic full sync"), "{tip}");

    // A new engine (next session) knows it from the meta before the plugin's glob ran.
    let mut e2 = Engine::new();
    e2.preload(&mut io, ROOT, u32::MAX);
    assert_eq!(e2.project(ROOT).unwrap().large_build_files, Some(10_000));
    let t = e2.note_build_files(&mut io, ROOT, 120);
    assert!(t.effects.is_empty(), "not opened yet: no status");
    assert_eq!(e2.project(ROOT).unwrap().large_build_files, None);
    assert_eq!(stored_meta(&io).large_build_files, None);
}

// ---- HostIo::interrupt -----------------------------------------------------------------------------------------------

/// `HostIo::interrupt` defaults to `kill`.
#[test]
fn interrupt_defaults_to_kill() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["build"], "", "", 0).chunk(10_000, "", ""));
    let id =
        io.spawn(ROOT, &Spawn { program: "bazel".into(), args: vec!["build".into()], ..Spawn::default() }).unwrap();
    io.interrupt(id).unwrap();
    assert_eq!(io.killed(), &[id]);
}

/// A host whose `interrupt` differs from `kill` (the daemon: SIGINT).
#[derive(Debug, Default)]
struct SignalIo {
    inner: FakeIo,
    interrupted: Vec<ProcId>,
}

impl HostIo for SignalIo {
    fn now_ms(&self) -> u64 {
        self.inner.now_ms()
    }
    fn has_capability(&self, cap: &str) -> bool {
        self.inner.has_capability(cap)
    }
    fn trusted(&self, root: &str) -> bool {
        self.inner.trusted(root)
    }
    fn spawn(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError> {
        self.inner.spawn(root, s)
    }
    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError> {
        self.inner.poll(id)
    }
    fn kill(&mut self, id: ProcId) -> Result<(), IoError> {
        self.inner.kill(id)
    }
    fn interrupt(&mut self, id: ProcId) -> Result<(), IoError> {
        self.interrupted.push(id);
        Ok(())
    }
    fn release(&mut self, id: ProcId) {
        self.inner.release(id);
    }
    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError> {
        self.inner.read_project_file(root, rel)
    }
    fn project_exists(&mut self, root: &str, rel: &str) -> Result<bool, IoError> {
        self.inner.project_exists(root, rel)
    }
    fn write_project_file(&mut self, root: &str, rel: &str, text: &str) -> Result<(), IoError> {
        self.inner.write_project_file(root, rel, text)
    }
    fn find_project_files(&mut self, root: &str, glob: &str, limit: u32) -> Result<Vec<String>, IoError> {
        self.inner.find_project_files(root, glob, limit)
    }
    fn read_external(&mut self, abs: &str) -> Result<String, IoError> {
        self.inner.read_external(abs)
    }
    fn stat_external(&mut self, abs: &str) -> Result<Option<u64>, IoError> {
        self.inner.stat_external(abs)
    }
    fn data_dir(&mut self) -> Result<String, IoError> {
        self.inner.data_dir()
    }
    fn read_data(&mut self, name: &str) -> Result<Option<String>, IoError> {
        self.inner.read_data(name)
    }
    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError> {
        self.inner.write_data(name, text)
    }
    fn storage_get(&mut self, key: &str) -> Option<String> {
        self.inner.storage_get(key)
    }
    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError> {
        self.inner.storage_set(key, value)
    }
}

fn command(args: &[&str]) -> Request {
    Request::Command {
        args: args.iter().map(|a| a.to_string()).collect(),
        title: "cmd".into(),
        channel: "Bazel".into(),
        diagnostics: false,
    }
}

/// A command that runs for a minute.
fn long_command() -> Transcript {
    Transcript::simple(&["query", "//..."], "", "Loading: 0 packages loaded\n", 0).chunk(60_000, "", "")
}

/// A user cancel interrupts the running process (natively SIGINT); closing the project kills it; a guard kills it.
#[test]
fn cancel_interrupts_close_and_guards_kill() {
    let s = Settings::default();
    let mut io = SignalIo { inner: io_with(&[]), interrupted: Vec::new() };
    io.inner.push_transcript(long_command());
    let mut e = Engine::new();
    let (id, _) = e.submit(&mut io, ROOT, &s, command(&["query", "//..."])).unwrap();
    e.tick(&mut io, ROOT, &s);
    let pid = io.inner.live_handles()[0];
    e.submit(&mut io, ROOT, &s, Request::Cancel(id)).unwrap();
    assert_eq!(io.interrupted, vec![pid]);
    assert!(io.inner.killed().is_empty(), "cancel does not kill");
    assert!(io.inner.live_handles().is_empty(), "released at once");

    io.inner.push_transcript(long_command());
    e.submit(&mut io, ROOT, &s, command(&["query", "//..."])).unwrap();
    e.tick(&mut io, ROOT, &s);
    let pid = io.inner.live_handles()[0];
    e.close_project(&mut io, ROOT);
    assert_eq!(io.inner.killed(), &[pid]);
    assert_eq!(io.interrupted.len(), 1);

    let mut io = SignalIo { inner: io_with(&["01-info.json"]), interrupted: Vec::new() };
    io.inner.push_transcript(query_transcript(&query_output(500, 0, 0)));
    let mut e = Engine::with_limits(Limits { max_index_targets: 100, ..Limits::host() });
    e.submit(&mut io, ROOT, &s, Request::QuickSync).unwrap();
    for _ in 0..200 {
        io.inner.advance(500);
        if e.tick(&mut io, ROOT, &s).next_tick_ms.is_none() {
            break;
        }
    }
    assert!(io.interrupted.is_empty());
    assert_eq!(io.inner.killed().len(), 1);
    assert_eq!(e.project(ROOT).unwrap().too_large.map(|t| t.guard), Some(Guard::Targets));
}

// ---- other limits ---------------------------------------------------------------------------------------------------

/// `max_live_handles` and `max_lossless_bytes` come from the engine's limits.
#[test]
fn live_handles_and_lossless_cap_follow_the_limits() {
    let s = Settings::default();
    let limits = Limits { max_live_handles: 1, max_lossless_bytes: 1 << 20, ..Limits::host() };
    let mut io = io_with(&[]);
    let mut e = Engine::with_limits(limits);
    for root in ["/r1", "/r2"] {
        io.add_project_file(root, "MODULE.bazel", "");
        io.push_transcript(Transcript::simple(&["query", "//..."], "", "", 0).chunk(5_000, "", ""));
        e.submit(&mut io, root, &s, command(&["query", "//..."])).unwrap();
    }
    e.tick(&mut io, "/r1", &s);
    let t = e.tick(&mut io, "/r2", &s);
    assert_eq!(io.live_handles().len(), 1);
    let (text, tip) = last_status(&t.effects);
    assert_eq!(text, "Bazel: waiting for a free process slot");
    assert!(tip.contains("at most 1 Bazel processes"), "{tip}");
    for _ in 0..40 {
        io.advance(500);
        e.tick(&mut io, "/r1", &s);
        e.tick(&mut io, "/r2", &s);
    }
    assert_eq!(io.max_live_handles(), 1);
    assert_eq!(io.spawned().len(), 2);

    // Lossless runs are capped by `max_lossless_bytes` (the quick-sync query asks for `query_max_bytes`).
    let mut io = io_with(&["01-info.json", "03-query.json"]);
    let mut e = Engine::with_limits(limits);
    e.submit(&mut io, ROOT, &s, Request::QuickSync).unwrap();
    run(&mut io, &mut e);
    assert_eq!(io.spawned()[1].lossless, Some(1 << 20));
}

/// The index-JSON guard runs on the engine thread inside one tick (quick merge, quick index, S9 commit): its counting
/// pass over an index at the 12 MiB limit must fit the 200 ms slice in wasm (native × 5 rule, DESIGN.md §3.2), i.e.
/// ≤ 40 ms natively; asserted at 3×. Run with `scripts/perf.sh gd-engine`.
#[test]
#[ignore = "release-mode timing; run with scripts/perf.sh gd-engine"]
fn perf_index_json_guard_12mib() {
    let mut idx = TargetIndex::default();
    let mut i = 0usize;
    while index_json_len(&idx, u64::MAX) < 13 << 20 {
        for _ in 0..1_000 {
            let mut t =
                gd_index::TargetSummary::new(&format!("//p{i}:t{i}"), "java_library", gd_index::IndexSource::Query);
            t.build_file = Some(format!("p{i}/BUILD.bazel"));
            t.build_line = Some(1);
            t.srcs = (0..8).map(|j| format!("p{i}/src/main/java/com/example/p{i}/File{j}.java")).collect();
            idx.deps.insert(t.label.clone(), vec![format!("//p{}:t{}", i + 1, i + 1)]);
            idx.targets.push(t);
            i += 1;
        }
    }
    idx.finish();
    let limits = Limits::host();
    let runs = 5;
    let started = std::time::Instant::now();
    for _ in 0..runs {
        let t = limits.check_index_json(&idx).unwrap();
        assert_eq!(t.guard, Guard::IndexJson);
    }
    let per = started.elapsed() / runs;
    // Under the limit the pass covers the whole index (the common case of a passing sync).
    let under = Limits { max_index_json_bytes: 64 << 20, ..Limits::host() };
    let started = std::time::Instant::now();
    assert_eq!(under.check_index_json(&idx), None);
    let whole = started.elapsed();
    println!(
        "index JSON guard: {} targets, {:.1} MiB JSON: tripping at 12 MiB {per:?}, full pass {whole:?}",
        idx.targets.len(),
        index_json_len(&idx, u64::MAX) as f64 / f64::from(1 << 20)
    );
    assert!(per.as_millis() <= 3 * 40, "{per:?}");
    assert!(whole.as_millis() <= 3 * 45, "{whole:?}");
}
