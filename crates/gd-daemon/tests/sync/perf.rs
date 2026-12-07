//! `perf_*` measurements of WP24b (ignored by default; `scripts/perf.sh`-style runs in release):
//!
//! - `perf_t2_full_scope`: full-scope T2 over a generated workspace (`GD24B_PERF_TARGETS`, default 100 000 =
//!   R100k; `GD24B_PERF_PROFILE` = `realistic` (default) or `bare`) against fake-bazel with `infos: in-place`:
//!   wall time `sync.start` → `JobFinished` and the daemon process's peak RSS (sampled every 20 ms) — §1.4 "T2:
//!   full-scope sync of R100k ≤ 60 s; daemon peak ≤ 512 MiB" (CI asserted at 3×, Ref at 1×).
//! - `perf_t2_scope_20k`: a 20 000-target scope (`directories:` of the first packages) in a larger workspace
//!   (`GD24B_PERF_TARGETS`, e.g. 1 000 000): the closure estimate and the time per closure target.
//!
//! `GD24B_PERF_DIR` keeps the generated data between runs (generation and the store build are not measured).

use crate::support::*;
use crate::t2::{Gen, sync, xtask};
use gd_proto::Event;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn env_u64(k: &str, d: u64) -> u64 {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

/// The generated workspace and its store (built once, outside the measurement).
fn prepared(targets: u64) -> Gen {
    let profile = std::env::var("GD24B_PERF_PROFILE").unwrap_or_else(|_| "realistic".into());
    let dir = std::env::var("GD24B_PERF_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(format!("/tmp/gd24b-perf-{targets}-{profile}")));
    let data = dir.join("gen");
    if !data.join("manifest.json").exists() {
        std::fs::create_dir_all(&dir).unwrap();
        let t0 = Instant::now();
        let mut cmd = std::process::Command::new(xtask());
        cmd.args(["gen-scale", "--out"]).arg(&data).args([
            "--targets",
            &targets.to_string(),
            "--emit",
            "all",
            "--profile",
            &profile,
        ]);
        assert!(cmd.status().unwrap().success());
        eprintln!("perf: generated {targets} ({profile}) in {:.1} s", t0.elapsed().as_secs_f64());
    }
    let ws = data.join("workspace").canonicalize().unwrap();
    // The NDJSON is not kept (≈ 110 MB at R100k would count as daemon memory).
    let g = Gen { dir: dir.clone(), data, ws, ndjson: String::new() };
    let index = dir.join("state/index");
    if !index.join("MANIFEST").exists() {
        let t0 = Instant::now();
        let _ = std::fs::remove_dir_all(dir.join("state"));
        let ndjson = std::fs::read_to_string(g.data.join("query/main.ndjson")).unwrap();
        drop(build_store(&index, packages_of_ndjson(&ndjson, &g.ws.to_string_lossy())));
        eprintln!(
            "perf: store built in {:.1} s (rerun to measure without the build's memory)",
            t0.elapsed().as_secs_f64()
        );
    }
    g
}

struct Peak {
    stop: Arc<AtomicBool>,
    peak: Arc<AtomicU64>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Peak {
    fn start() -> Peak {
        let stop = Arc::new(AtomicBool::new(false));
        let peak = Arc::new(AtomicU64::new(0));
        let (s, p) = (stop.clone(), peak.clone());
        let thread = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                p.fetch_max(gd_daemon::sys::rss_bytes(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        Peak { stop, peak, thread: Some(thread) }
    }

    fn finish(mut self) -> u64 {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.peak.load(Ordering::Relaxed)
    }
}

/// macOS `phys_footprint_peak` of this process (the allocator's free-but-retained pages excluded, as WP21 measured;
/// `None` elsewhere).
fn footprint_peak() -> Option<u64> {
    let out =
        std::process::Command::new("/usr/bin/footprint").args(["-p", &std::process::id().to_string()]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.trim_start().starts_with("phys_footprint_peak:"))?;
    let mut it = line.split_whitespace().skip(1);
    let n: f64 = it.next()?.parse().ok()?;
    let unit = it.next().unwrap_or("KB");
    let mul = match unit {
        "B" => 1.0,
        "KB" => 1024.0,
        "MB" => 1024.0 * 1024.0,
        "GB" => 1024.0 * 1024.0 * 1024.0,
        _ => 1024.0,
    };
    Some((n * mul) as u64)
}

fn run_sync(g: &Gen, view: &str, tag: &str) -> (Duration, u64, u64, String) {
    g.view(view);
    let _ = std::fs::remove_dir_all(g.dir.join("state/sync"));
    let _ = std::fs::remove_dir_all(g.dir.join("state/jobs"));
    let env = g.scenario(tag, serde_json::json!({}));
    let base_rss = gd_daemon::sys::rss_bytes();
    let peak = Peak::start();
    let threads = env_u64("GD24B_INFO_THREADS", 0) as usize;
    let d = g.daemon(env, |s, _| {
        if threads > 0 {
            s.info_threads = threads;
        }
    });
    // The measurement is of the sync, not of the closure guard (the R100k closure is ≈ 102 k with ext nodes).
    let mut c = d.client_with(|o| o.settings.large_repo_targets = 10_000_000);
    let t0 = Instant::now();
    let job = sync(&mut c, &d.root(), true);
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(1800));
    let wall = t0.elapsed();
    let peak = peak.finish();
    let out = output_text(&events);
    assert!(matches!(fin, Some(Event::JobFinished { ok: true, .. })), "{out}");
    let shards = events.iter().filter(|f| matches!(f.ev, Event::AnalysisReady { .. })).count() as u64;
    d.stop();
    eprintln!("perf: rss before {} MiB", base_rss >> 20);
    (wall, peak, shards, out)
}

#[test]
#[ignore = "perf: run in release (see the module docs)"]
fn perf_t2_full_scope() {
    let targets = env_u64("GD24B_PERF_TARGETS", 100_000);
    let g = prepared(targets);
    let (wall, peak, shards, out) = run_sync(&g, "directories:\n  .\nderive_targets_from_directories: true\n", "full");
    let fp = footprint_peak();
    let scope_line = out.lines().find(|l| l.contains("scope:")).unwrap_or_default().to_string();
    eprintln!(
        "PERF t2_full_scope targets={targets} wall_s={:.1} rss_peak_mib={} footprint_peak_mib={} shards={shards} {scope_line}",
        wall.as_secs_f64(),
        peak >> 20,
        fp.map_or(-1, |f| (f >> 20) as i64)
    );
    let factor = if cfg!(debug_assertions) { 3 } else { 1 };
    assert!(wall <= Duration::from_secs(60 * factor), "{wall:?}");
    // The memory budget is asserted on the footprint where it exists (macOS keeps freed pages of the info parsers
    // resident until memory pressure; they are reused, see docs/reports/wp24b-sync.md), else on the RSS.
    let measured = fp.unwrap_or(peak);
    assert!(measured <= (512 << 20) * factor, "{} MiB", measured >> 20);
}

#[test]
#[ignore = "perf: run in release on a large workspace (see the module docs)"]
fn perf_t2_scope_20k() {
    let targets = env_u64("GD24B_PERF_TARGETS", 1_000_000);
    let g = prepared(targets);
    // The first packages (path order) up to ≈ 20 000 targets.
    let tsv = std::fs::read_to_string(g.data.join("query/packages.tsv")).unwrap();
    let mut dirs = Vec::new();
    let mut n = 0u64;
    for l in tsv.lines() {
        let mut it = l.split('\t');
        let (Some(pkg), Some(_), Some(_), Some(cnt)) = (it.next(), it.next(), it.next(), it.next()) else { continue };
        if pkg.is_empty() {
            continue;
        }
        dirs.push(pkg.to_string());
        n += cnt.parse::<u64>().unwrap_or(0);
        if n >= 20_000 {
            break;
        }
    }
    let mut view = String::from("directories:\n");
    for d in &dirs {
        view.push_str(&format!("  {d}\n"));
    }
    view.push_str("derive_targets_from_directories: true\n");
    let (wall, peak, shards, out) = run_sync(&g, &view, "s20k");
    let scope_line = out.lines().find(|l| l.contains("scope:")).unwrap_or_default().to_string();
    // "scope: N targets (…), analysis closure ≈ M"
    let closure: u64 = scope_line
        .rsplit(['≈', '>'])
        .next()
        .map(|s| s.trim().replace(',', ""))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let per = wall.as_secs_f64() * 1000.0 / closure.max(1) as f64;
    eprintln!(
        "PERF t2_scope_20k targets={targets} wall_s={:.1} peak_mib={} shards={shards} closure={closure} ms_per_closure_target={per:.3} {scope_line}",
        wall.as_secs_f64(),
        peak >> 20
    );
}

/// A store built from NDJSON streamed package by package (the generator writes a package's records together), for
/// R1M without holding the 1 GB text.
fn stream_store(ndjson: &std::path::Path, ws: &str, index: &std::path::Path) -> gd_store::Store {
    use std::io::BufRead;
    let mut store = gd_store::Store::open(gd_store::StoreConfig::new(index)).unwrap();
    let mut b = store.begin_base(gd_store::BaseMeta::default(), None).unwrap();
    let f = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(ndjson).unwrap());
    let mut cur: Option<gd_store::PackageRecord> = None;
    let mut seq = 0u64;
    for line in f.lines() {
        let line = line.unwrap();
        let mut pk = packages_of_ndjson(&line, ws);
        let Some(p) = pk.pop() else { continue };
        match cur.as_mut() {
            Some(c) if c.repo == p.repo && c.pkg == p.pkg => c.targets.extend(p.targets),
            _ => {
                if let Some(done) = cur.replace(p) {
                    seq += 1;
                    b.add_package(done, 0, 1, seq).unwrap();
                }
            }
        }
    }
    if let Some(done) = cur {
        b.add_package(done, 0, 1, seq + 1).unwrap();
    }
    b.shard_done(0, 1).unwrap();
    store.commit_base(b).unwrap();
    store
}

/// The daemon side of "20 000-target scope in R1M": the scope from the T1 index (`scope_iter` with the wildcard
/// rules) and the closure estimate (`closure_size`, cap 2 × 100 000) and the dependency-first order
/// (`closure_topo`) on a 1 M-target store, cold and warm.
#[test]
#[ignore = "perf: run in release on R1M NDJSON (see the module docs)"]
fn perf_scope_and_closure_r1m() {
    let targets = env_u64("GD24B_PERF_TARGETS", 1_000_000);
    let dir = PathBuf::from(format!("/tmp/gd24b-perf-{targets}-ndjson"));
    let data = dir.join("gen");
    if !data.join("manifest.json").exists() {
        std::fs::create_dir_all(&dir).unwrap();
        let st = std::process::Command::new(xtask())
            .args(["gen-scale", "--out"])
            .arg(&data)
            .args(["--targets", &targets.to_string(), "--emit", "query-ndjson", "--profile", "bare"])
            .status()
            .unwrap();
        assert!(st.success());
    }
    let index = dir.join("index");
    let ws = "/w";
    let store = if index.join("MANIFEST").exists() {
        gd_store::Store::open(gd_store::StoreConfig::new(&index)).unwrap()
    } else {
        let t0 = Instant::now();
        let s = stream_store(&data.join("query/main.ndjson"), ws, &index);
        eprintln!("perf: R1M store built in {:.1} s", t0.elapsed().as_secs_f64());
        s
    };
    let snap = store.snapshot();
    let tsv = std::fs::read_to_string(data.join("query/packages.tsv")).unwrap();
    let mut dirs = std::collections::BTreeSet::new();
    let mut n = 0u64;
    for l in tsv.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() < 4 || f[0].is_empty() {
            continue;
        }
        dirs.insert(f[0].to_string());
        n += f[3].parse::<u64>().unwrap_or(0);
        if n >= 20_000 {
            break;
        }
    }
    let patterns = gd_daemon::sync::scope::dir_patterns(&dirs);
    for round in ["cold", "warm"] {
        if round == "cold" {
            snap.clear_cache();
        }
        let t0 = Instant::now();
        let sc = gd_daemon::sync::scope::compute(&snap, &patterns, false);
        let t_scope = t0.elapsed();
        let t1 = Instant::now();
        let est = gd_daemon::sync::scope::estimate(&snap, &sc.ids, -1, 100_000, &gd_store::CancelToken::new());
        let t_closure = t1.elapsed();
        let t2 = Instant::now();
        let topo = snap.closure_topo(&sc.ids, 400_000, &gd_store::CancelToken::new()).unwrap();
        let t_topo = t2.elapsed();
        eprintln!(
            "PERF scope_closure_r1m round={round} targets={targets} scope={} closure={} capped={} scope_ms={:.0} closure_ms={:.0} topo_ms={:.0} topo_len={}",
            est.scope,
            est.closure,
            est.capped,
            t_scope.as_secs_f64() * 1000.0,
            t_closure.as_secs_f64() * 1000.0,
            t_topo.as_secs_f64() * 1000.0,
            topo.len()
        );
    }
}

/// A whole-repository scope at R1M (a missing or `//...` view, which the closure guard stops): `scope::compute`
/// keeps ids only (S-16), so deciding not to sync does not cost ≈ 75 B × 1 M labels plus their joined copy.
#[test]
#[ignore = "perf: run in release on R1M NDJSON (see perf_scope_and_closure_r1m)"]
fn perf_scope_whole_repo_r1m() {
    let targets = env_u64("GD24B_PERF_TARGETS", 1_000_000);
    let index = PathBuf::from(format!("/tmp/gd24b-perf-{targets}-ndjson/index"));
    assert!(index.join("MANIFEST").exists(), "run perf_scope_and_closure_r1m first");
    let store = gd_store::Store::open(gd_store::StoreConfig::new(&index)).unwrap();
    let snap = store.snapshot();
    let patterns = vec![gd_label::patterns::parse_pattern("//...").unwrap()];
    let before = gd_daemon::sys::rss_bytes();
    let peak = Peak::start();
    let t0 = Instant::now();
    let sc = gd_daemon::sync::scope::compute(&snap, &patterns, false);
    let t_scope = t0.elapsed();
    let est = gd_daemon::sync::scope::estimate(&snap, &sc.ids, -1, 100_000, &gd_store::CancelToken::new());
    let peak = peak.finish();
    eprintln!(
        "PERF scope_whole_repo_r1m targets={targets} scope={} closure={}{} scope_ms={:.0} labels_kept={} rss_before_mib={} rss_peak_mib={}",
        est.scope,
        if est.capped { ">" } else { "" },
        est.closure,
        t_scope.as_secs_f64() * 1000.0,
        sc.labels.len(),
        before >> 20,
        peak >> 20
    );
    assert!(sc.labels.is_empty() && sc.ids.len() > gd_daemon::sync::scope::EAGER_LABELS);
    assert!(gd_daemon::sync::scope::guard(&est, 100_000, false, true, snap.stats().targets).is_some());
}
