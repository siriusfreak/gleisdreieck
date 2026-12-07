//! Ref measurements of WP24b with **real Bazel** (`/opt/homebrew/bin/bazel`, bazelisk; `USE_BAZEL_VERSION` 8.2.0),
//! ignored by default. Output user root `/tmp/gd-v3-wp24b/out`, repository cache `/tmp/gd-v3-wp24b/repos` (deleted
//! by the caller when done).
//!
//! - `ref_real_t2_t3`: a generated `--profile realistic` workspace (`GD24B_REF_TARGETS`, default 20 000) and a scope
//!   (`GD24B_REF_SCOPE`, default 2 000 targets of the first packages): T2 cold and warm (time per closure target),
//!   then T3 on a file whose closure is analysed (request → `AnalysisReady`), then U-42: a T2 shard interrupted by a
//!   P0 command after its 5 s wait and requeued vs. the same shard size fresh.

use crate::support::*;
use crate::t2::{sync, xtask};
use gd_proto::Event;
use gd_proto::methods::{self as m};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BAZEL: &str = "/opt/homebrew/bin/bazel";
const ROOT: &str = "/tmp/gd-v3-wp24b";

fn env_u64(k: &str, d: u64) -> u64 {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

struct Ws {
    dir: PathBuf,
    ws: PathBuf,
    data: PathBuf,
}

fn workspace(targets: u64) -> Ws {
    let dir = PathBuf::from(format!("{ROOT}/ws-{targets}"));
    let data = dir.join("gen");
    if !data.join("manifest.json").exists() {
        std::fs::create_dir_all(&dir).unwrap();
        let st = std::process::Command::new(xtask())
            .args(["gen-scale", "--out"])
            .arg(&data)
            .args(["--targets", &targets.to_string(), "--emit", "workspace,query-ndjson", "--profile", "realistic"])
            .args(["--ext-repos", "2", "--ext-targets", "200", "--huge-package", "0"])
            .status()
            .unwrap();
        assert!(st.success());
    }
    let ws = data.join("workspace").canonicalize().unwrap();
    std::fs::write(
        ws.join(".bazelrc"),
        format!("startup --output_user_root={ROOT}/out\ncommon --repository_cache={ROOT}/repos\n"),
    )
    .unwrap();
    std::fs::write(ws.join(".bazelversion"), "8.2.0\n").unwrap();
    Ws { dir, ws, data }
}

fn daemon(w: &Ws, state: &Path) -> Daemon {
    let index_dir = state.join("index");
    let store = if index_dir.join("MANIFEST").exists() {
        gd_store::Store::open(gd_store::StoreConfig::new(&index_dir)).unwrap()
    } else {
        let ndjson = std::fs::read_to_string(w.data.join("query/main.ndjson")).unwrap();
        build_store(&index_dir, packages_of_ndjson(&ndjson, &w.ws.to_string_lossy()))
    };
    let index = Arc::new(gd_daemon::sync::LocalIndex::new(store, None));
    let env = vec![("USE_BAZEL_VERSION".to_string(), "8.2.0".to_string())];
    Daemon::start(&w.dir, &w.ws, state, env, index, |s, l| {
        s.program = PathBuf::from(BAZEL);
        l.program = PathBuf::from(BAZEL);
    })
}

fn first_packages(w: &Ws, want: u64) -> Vec<String> {
    let tsv = std::fs::read_to_string(w.data.join("query/packages.tsv")).unwrap();
    let mut dirs = Vec::new();
    let mut n = 0;
    for l in tsv.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() < 4 || f[0].is_empty() {
            continue;
        }
        dirs.push(f[0].to_string());
        n += f[3].parse::<u64>().unwrap_or(0);
        if n >= want {
            break;
        }
    }
    dirs
}

fn timed_sync(c: &mut gd_daemon::server::client::Client, root: &str) -> (Duration, String, bool) {
    let (total, _, out, ok) = timed_sync2(c, root);
    (total, out, ok)
}

/// (total, from the first shard's start to the end, output, ok).
fn timed_sync2(c: &mut gd_daemon::server::client::Client, root: &str) -> (Duration, Duration, String, bool) {
    let t0 = Instant::now();
    let job = sync(c, root, true);
    let (events, fin) = wait_job(c, job, Duration::from_secs(3600));
    let total = t0.elapsed();
    let out = output_text(&events);
    let ok = matches!(fin, Some(Event::JobFinished { ok: true, .. }));
    // Shard time = the aspect build's own "after N s" line.
    let shard = out
        .lines()
        .filter(|l| l.contains("info files"))
        .filter_map(|l| l.split(" after ").nth(1))
        .filter_map(|r| r.split(' ').next())
        .filter_map(|x| x.parse::<f64>().ok())
        .sum::<f64>();
    (total, Duration::from_secs_f64(shard), out, ok)
}

fn closure_of(out: &str) -> u64 {
    out.lines()
        .find(|l| l.contains("analysis closure"))
        .and_then(|l| l.rsplit(['≈', '>']).next())
        .map(|s| s.trim().replace(',', ""))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

#[test]
#[ignore = "Ref: real Bazel (see the module docs)"]
fn ref_real_t2_t3() {
    let targets = env_u64("GD24B_REF_TARGETS", 20_000);
    let want = env_u64("GD24B_REF_SCOPE", 2_000);
    let w = workspace(targets);
    let dirs = first_packages(&w, want);
    let mut view = String::from("directories:\n");
    for d in &dirs {
        view.push_str(&format!("  {d}\n"));
    }
    view.push_str("derive_targets_from_directories: true\n");
    std::fs::write(w.ws.join(".bazelproject"), &view).unwrap();
    let state = w.dir.join("state");
    let _ = std::fs::remove_dir_all(state.join("sync"));
    let _ = std::fs::remove_dir_all(state.join("jobs"));
    let d = daemon(&w, &state);
    let mut c = d.client_with(|o| o.settings.large_repo_targets = 10_000_000);
    let root = d.root();
    let (cold, out, ok) = timed_sync(&mut c, &root);
    assert!(ok, "{out}");
    let closure = closure_of(&out);
    let (warm, out2, ok2) = timed_sync(&mut c, &root);
    assert!(ok2, "{out2}");
    eprintln!(
        "REF t2 targets={targets} scope_dirs={} closure={closure} cold_s={:.1} warm_s={:.1} warm_ms_per_closure_target={:.2}",
        dirs.len(),
        cold.as_secs_f64(),
        warm.as_secs_f64(),
        warm.as_secs_f64() * 1000.0 / closure.max(1) as f64
    );
    if env_u64("GD24B_REF_T3", 1) == 0 {
        d.stop();
        return;
    }
    // T3 on a file of a package right after the scope (its dependencies are in the analysed closure).
    let tsv = std::fs::read_to_string(w.data.join("query/packages.tsv")).unwrap();
    let next_pkg = tsv
        .lines()
        .filter_map(|l| l.split('\t').next())
        .find(|p| !p.is_empty() && !dirs.iter().any(|d| d == p))
        .unwrap()
        .to_string();
    let snap = gd_daemon::sync::IndexAccess::snapshot(&*d.index).unwrap();
    let pid = snap.package("", &next_pkg).unwrap();
    let page =
        snap.package_targets(pid, &gd_index::KindFilter::Any, &gd_index::PageReq { cursor: None, limit: 50 }).unwrap();
    let t = page.items.iter().find(|t| !t.flags.has(gd_index::TargetFlags::MANUAL)).unwrap();
    let id = snap.target_id(&t.label).unwrap();
    let file = snap.summary(id).unwrap().srcs.first().cloned().unwrap();
    for round in 0..2 {
        let t0 = Instant::now();
        let job = c
            .call::<m::AnalysisEnable>(&m::AnalysisEnableParams {
                root: root.clone(),
                files: vec![file.clone()],
                labels: vec![],
                deps: gd_proto::DepsMode::External,
            })
            .unwrap();
        let mut ready = None;
        let end = Instant::now() + Duration::from_secs(600);
        while Instant::now() < end {
            if let Ok(f) = c.next_event(Duration::from_millis(100)) {
                match &f.ev {
                    Event::AnalysisReady { files, .. } if files.contains(&file) && ready.is_none() => {
                        ready = Some(t0.elapsed())
                    }
                    Event::JobFinished { job: j, ok, .. } if *j == job => {
                        assert!(*ok);
                        break;
                    }
                    _ => {}
                }
            }
        }
        let Some(ready) = ready else {
            let out = c.call::<m::JobOutput>(&m::JobOutputParams { job, after: 0, max_bytes: 0 }).unwrap();
            panic!("no AnalysisReady for {file}:\n{}", out.text);
        };
        eprintln!("REF t3 round={round} file={file} request_to_analysis_ready_s={:.2}", ready.as_secs_f64());
    }
    // U-42: one shard of the next packages, interrupted by a P0 command after its 5 s wait, requeued.
    d.stop();
    let _ = std::fs::remove_dir_all(w.dir.join("state/sync"));
}

#[test]
#[ignore = "Ref: real Bazel (see the module docs)"]
fn ref_real_requeued_shard() {
    let targets = env_u64("GD24B_REF_TARGETS", 20_000);
    let want = env_u64("GD24B_REF_SCOPE", 2_000);
    let w = workspace(targets);
    let tsv = std::fs::read_to_string(w.data.join("query/packages.tsv")).unwrap();
    // Two disjoint package sets of ≈ `want` targets after the T2 scope's.
    let mut sets: Vec<Vec<String>> = vec![Vec::new(), Vec::new(), Vec::new()];
    let mut n = [0u64; 3];
    let mut i = 0;
    for l in tsv.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() < 4 || f[0].is_empty() {
            continue;
        }
        if i < 3 {
            sets[i].push(f[0].to_string());
            n[i] += f[3].parse::<u64>().unwrap_or(0);
            if n[i] >= want {
                i += 1;
            }
        }
    }
    let state = w.dir.join("state-u42");
    let _ = std::fs::remove_dir_all(state.join("sync"));
    let _ = std::fs::remove_dir_all(state.join("jobs"));
    let d = daemon(&w, &state);
    // One shard per set (≤ 10 000 targets): long enough to be preempted.
    let mut c = d.client_with(|o| {
        o.settings.large_repo_targets = 10_000_000;
        o.settings.target_shard_size = 10_000;
    });
    let root = d.root();
    let view = |dirs: &[String]| {
        let mut v = String::from("directories:\n");
        for d in dirs {
            v.push_str(&format!("  {d}\n"));
        }
        v + "derive_targets_from_directories: true\n"
    };
    // Warm-up (server start, repository rules) on set 0.
    std::fs::write(w.ws.join(".bazelproject"), view(&sets[0])).unwrap();
    let (_, out, ok) = timed_sync(&mut c, &root);
    assert!(ok, "{out}");
    // Fresh: set 1 (the aspect build's own time).
    std::fs::write(w.ws.join(".bazelproject"), view(&sets[1])).unwrap();
    let (_, fresh, out, ok) = timed_sync2(&mut c, &root);
    assert!(ok, "{out}");
    // Interrupted: set 2; a P0 command arrives at ≈ 1/3 of the fresh time and interrupts the shard after 5 s.
    std::fs::write(w.ws.join(".bazelproject"), view(&sets[2])).unwrap();
    let job = sync(&mut c, &root, false);
    let started = Instant::now();
    let running = crate::t2::wait_event(
        &mut c,
        |e| matches!(e, Event::JobProgress { phase, .. } if phase == "shard"),
        Duration::from_secs(600),
    );
    assert!(running.is_some());
    // Wait until the shard's Bazel command really runs (the lanes' running job).
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        let st = c.call::<m::Status>(&m::RootRef { root: root.clone() }).unwrap();
        if st.running.as_ref().is_some_and(|j| j.title.starts_with("Sync shard")) || Instant::now() > until {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let shard_start = Instant::now();
    // Interrupt the shard (SIGINT to Bazel's process group, as the scheduler's preemption does) at 60 % of the fresh
    // shard's time, then run the same scope again: the second shard's own time vs. the fresh one.
    std::thread::sleep(fresh.mul_f64(0.6).max(Duration::from_millis(300)));
    c.call::<m::JobCancel>(&m::JobRef { job }).unwrap();
    let (seen, fin) = wait_job(&mut c, job, Duration::from_secs(600));
    let interrupted = matches!(fin, Some(Event::JobFinished { ok: false, .. }));
    assert!(interrupted, "the shard ended before the interrupt: {}", output_text(&seen));
    let first = shard_start.elapsed();
    // Let the server finish cancelling (a requeued shard runs after the P0 job, not right after the SIGINT).
    std::thread::sleep(Duration::from_secs(env_u64("GD24B_REF_PAUSE_S", 3)));
    let (_, requeued, out, ok) = timed_sync2(&mut c, &root);
    assert!(ok, "{out}");
    for l in out.lines().filter(|l| l.contains("Analyzed") || l.contains("Another command") || l.contains("info files"))
    {
        eprintln!("REF u42 requeued: {l}");
    }
    eprintln!(
        "REF u42 fresh_shard_s={:.2} interrupted_after_s={:.2} requeued_shard_s={:.2} ratio={:.2} total_s={:.1}",
        fresh.as_secs_f64(),
        first.as_secs_f64(),
        requeued.as_secs_f64(),
        requeued.as_secs_f64() / fresh.as_secs_f64(),
        started.elapsed().as_secs_f64()
    );
    d.stop();
}

/// T3 with real Bazel 8.2.0 on `fixtures/ws-multilang` (repository cache: a clone of the e2e cache in
/// `/tmp/gd-v3-wp24b/repos-ml`): the project view leaves `kotlin/` out; T2 analyses the rest; T3 of a Kotlin file
/// whose dependency closure (the Java library) is already analysed, request → `AnalysisReady`, cold and warm.
#[test]
#[ignore = "Ref: real Bazel (see the module docs)"]
fn ref_real_t3_multilang() {
    let dir = PathBuf::from(format!("{ROOT}/ml"));
    let ws = dir.join("ws-multilang");
    if !ws.exists() {
        copy_dir(&repo().join("fixtures/ws-multilang"), &ws, &["expected"]);
    }
    let ws = ws.canonicalize().unwrap();
    std::fs::write(
        ws.join(".e2e.bazelrc"),
        format!("startup --output_user_root={ROOT}/out\ncommon --repository_cache={ROOT}/repos-ml\n"),
    )
    .unwrap();
    let view = std::fs::read_to_string(repo().join("fixtures/ws-multilang/.bazelproject")).unwrap();
    std::fs::write(ws.join(".bazelproject"), view.replace("  -broken\n", "  -broken\n  -kotlin\n")).unwrap();
    let state = dir.join("state");
    let _ = std::fs::remove_dir_all(&state);
    let ndjson =
        std::fs::read_to_string(repo().join("fixtures/recorded/bazel-8.2.0/ws-multilang/query.ndjson")).unwrap();
    let store = build_store(&state.join("index"), packages_of_ndjson(&ndjson, &ws.to_string_lossy()));
    let index = Arc::new(gd_daemon::sync::LocalIndex::new(store, None));
    let env = vec![("USE_BAZEL_VERSION".to_string(), "8.2.0".to_string())];
    let d = Daemon::start(&dir, &ws, &state, env, index, |s, l| {
        s.program = PathBuf::from(BAZEL);
        l.program = PathBuf::from(BAZEL);
    });
    let mut c = d.client();
    let root = d.root();
    let (t2, out, ok) = timed_sync(&mut c, &root);
    assert!(ok, "{out}");
    eprintln!("REF ml t2_s={:.1}", t2.as_secs_f64());
    let file = "kotlin/Lib.kt".to_string();
    for round in 0..3 {
        if round == 2 {
            // A new file content does not matter for analysis; a second T3 of the same target is the warm case.
        }
        let t0 = Instant::now();
        let job = c
            .call::<m::AnalysisEnable>(&m::AnalysisEnableParams {
                root: root.clone(),
                files: vec![file.clone()],
                labels: vec![],
                deps: gd_proto::DepsMode::External,
            })
            .unwrap();
        let mut ready = None;
        let end = Instant::now() + Duration::from_secs(600);
        while Instant::now() < end {
            if let Ok(f) = c.next_event(Duration::from_millis(50)) {
                match &f.ev {
                    Event::AnalysisReady { files, .. } if files.contains(&file) && ready.is_none() => {
                        ready = Some(t0.elapsed())
                    }
                    Event::JobFinished { job: j, ok, .. } if *j == job => {
                        assert!(*ok);
                        break;
                    }
                    _ => {}
                }
            }
        }
        let out = c.call::<m::JobOutput>(&m::JobOutputParams { job, after: 0, max_bytes: 0 }).unwrap();
        let Some(ready) = ready else { panic!("no AnalysisReady for {file}:\n{}", out.text) };
        let build = out.text.lines().find(|l| l.contains("info files")).unwrap_or_default().to_string();
        eprintln!("REF ml t3 round={round} request_to_analysis_ready_s={:.2} ({build})", ready.as_secs_f64());
    }
    d.stop();
}
