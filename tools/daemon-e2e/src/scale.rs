//! `daemon-e2e scale …` — the end-to-end Ref run of WP31 on a generated workspace (docs/DESIGN-v3-daemon.md §12.1
//! WP31: "(Ref) R100k end-to-end sync + search + owners"; §1.4 rows of T1, T2, search and lookups). Like a plugin on a
//! first open: `root.open`, the first full T1, then `sync.start{Full}` (the plugin's Sync) while an editor-class probe
//! (`file.owners`, `label.resolve`, as the plugin's providers send them) runs on a second connection, then the
//! search/owners suite of the WP27 bench. Appends measurements to a results TSV (`bench report` reads it).
//!
//! Memory is sampled as the macOS physical footprint (§1.4 rule 2; RSS next to it, RSS alone on Linux); the daemon
//! share of the first T1 comes from the daemon log (rule 3, `bench::share_measurements`).
//!
//! The editor probe counts calls whose round trip exceeds the plugin's fixed 8 ms editor read budget (§6.0, D25):
//! such a call would make the provider answer *unknown* — the daemon-side bound of "late editor results". The §1.4
//! editor row itself is daemon-side (dispatch → reply written): it comes from the `status.daemon.latency` window
//! around T2 (`editor_under_load_p99`). Steady memory is sampled after [`bench::STEADY_SETTLE_S`].

use crate::bench::{self, Histogram, Measurement, RpcClient};
use crate::rpc::{Session, plugin_root_open};
use gd_proto::methods::{self as m, Method};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Usage.
pub const USAGE: &str = "\
daemon-e2e scale  --socket <sock> --workspace <ws> --ndjson <main.ndjson> --scale <R100k|R1M|n> --out <results.tsv>
                  [--sync full|none] [--large-repo-targets <n>] [--iterations 2000] [--timeout-s 3600]
                  [--editor-budget-ms 8] [--settle-s 60] [--idle-seconds 10]";

/// Editor-class probe results.
#[derive(Debug, Default)]
pub struct Probe {
    /// Round trips (µs).
    pub hist: Histogram,
    /// Calls over the budget.
    pub over_budget: u64,
    /// Error replies by code (`Deadline` = the daemon's 5 ms editor deadline, §4.5).
    pub errors: std::collections::BTreeMap<String, u64>,
}

/// Runs editor-class calls on `c` until `stop` is set; every round trip above `budget` is counted.
pub fn editor_probe(c: &mut dyn RpcClient, corpus: &bench::Corpus, stop: &AtomicBool, budget: Duration) -> Probe {
    let mut p = Probe::default();
    let d = gd_proto::CallClass::Editor.budget().server_deadline_ms;
    let mut i = 0usize;
    while !stop.load(Ordering::Relaxed) {
        let mut one = |method: &str, params: serde_json::Value| {
            let t = Instant::now();
            let r = bench::timed(c, &mut p.hist, method, &params, d);
            if t.elapsed() > budget {
                p.over_budget += 1;
            }
            let code = match r {
                Some(bench::Reply { error: Some((code, _)), .. }) => Some(code),
                Some(_) => None,
                None => Some("transport".to_string()),
            };
            if let Some(code) = code {
                *p.errors.entry(code).or_default() += 1;
            }
        };
        if let Some(f) = corpus.files.get(i % corpus.files.len().max(1)) {
            let q = m::OwnersParams { paths: vec![f.clone()], executables: true };
            one(m::FileOwners::NAME, serde_json::to_value(q).unwrap_or_default());
        }
        if let Some((pkg, labels)) = corpus.resolve.get(i % corpus.resolve.len().max(1)) {
            let q = m::ResolveParams { from_pkg: pkg.clone(), labels: labels.clone() };
            one(m::LabelResolve::NAME, serde_json::to_value(q).unwrap_or_default());
        }
        i += 1;
        // A typing user: one provider round every 20 ms.
        std::thread::sleep(Duration::from_millis(20));
    }
    p
}

struct A {
    vals: std::collections::BTreeMap<String, String>,
}

impl A {
    fn parse(args: &[String]) -> Result<A, String> {
        let mut vals = std::collections::BTreeMap::new();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let Some(k) = a.strip_prefix("--") else { return Err(format!("unexpected argument {a:?}")) };
            let v = it.next().ok_or_else(|| format!("--{k} needs a value"))?;
            vals.insert(k.to_string(), v.clone());
        }
        Ok(A { vals })
    }
    fn req(&self, k: &str) -> Result<&str, String> {
        self.vals.get(k).map(String::as_str).ok_or_else(|| format!("--{k} is required"))
    }
    fn num<T: std::str::FromStr>(&self, k: &str, d: T) -> Result<T, String> {
        match self.vals.get(k) {
            None => Ok(d),
            Some(v) => v.parse().map_err(|_| format!("--{k}: not a number: {v}")),
        }
    }
}

/// `daemon-e2e scale …`.
pub fn scale(args: &[String]) -> Result<i32, String> {
    let a = A::parse(args)?;
    let socket = PathBuf::from(a.req("socket")?);
    let ws = std::fs::canonicalize(a.req("workspace")?).map_err(|e| e.to_string())?.to_string_lossy().to_string();
    let scale = a.req("scale")?.to_string();
    let out = PathBuf::from(a.req("out")?);
    let iterations: usize = a.num("iterations", 2000)?;
    let timeout = Duration::from_secs(a.num("timeout-s", 3600)?);
    let budget = Duration::from_micros((a.num::<f64>("editor-budget-ms", 8.0)? * 1000.0) as u64);
    let sync = a.vals.get("sync").map_or("full", String::as_str).to_string();
    let corpus = bench::load_corpus(Path::new(a.req("ndjson")?), 5000, 1)?;
    let mut s = Session::connect(&socket)?;
    let pid = s.daemon_pid();
    let state = PathBuf::from(s.daemon_field("state_dir"));
    let mut ms: Vec<Measurement> = Vec::new();
    let note = |n: &str| format!("WP31 end-to-end; {n}");

    let mut open = plugin_root_open(&ws);
    open.settings.large_repo_targets = a.num("large-repo-targets", open.settings.large_repo_targets)?;
    let sampler = bench::Sampler::start(pid, Some(state.join("index")));
    let t = Instant::now();
    s.call::<m::RootOpenM>(&open)?;
    let stats = s.wait_t1(&ws, timeout)?;
    let t1 = t.elapsed().as_secs_f64();
    let t1_peaks = sampler.stop();
    println!(
        "T1: {} targets, {} packages in {t1:.1} s; peak {} MiB, peak RSS {:.0} MiB",
        stats.targets,
        stats.packages,
        t1_peaks.mem.map_or("?".to_string(), |(b, k)| format!("{k} {:.0}", b as f64 / (1u64 << 20) as f64)),
        t1_peaks.rss_kib as f64 / 1024.0
    );
    ms.push(Measurement::new(
        "e2e_t1_first_index",
        &scale,
        t1,
        "s",
        &note("root.open -> t1_complete (T0 + full T1, main lane)"),
    ));
    // The first T1 has no old generation to serve and no T2 shard: lower bounds of the §1.4 peak rows.
    ms.extend(bench::memory_measurements(
        &t1_peaks,
        "footprint_peak:bound",
        "rss_peak:bound",
        &scale,
        &note("daemon process during the first T1"),
    ));
    ms.push(Measurement::new(
        "disk_peak_t1:bound",
        &scale,
        t1_peaks.disk_bytes as f64 / 1e6,
        "MB",
        &note("index dir during the first T1 (1 s samples)"),
    ));
    if let Ok(log) = std::fs::read_to_string(state.join("log/daemon.log")) {
        ms.extend(bench::share_measurements(&log, &scale, &note("daemon log of the first T1")));
    }
    ms.push(Measurement::new(
        "index_disk",
        &scale,
        stats.disk_bytes as f64 / 1e6,
        "MB",
        &note("index.stats disk_bytes"),
    ));

    if sync == "full" {
        s.drain()?;
        let sampler = bench::Sampler::start(pid, None);
        // The editor probe on a second connection (a second plugin call queue would be the same socket; the daemon
        // serves editor-class requests first, §4.5).
        let stop = Arc::new(AtomicBool::new(false));
        let probe = {
            let (mut c, _) = bench::FrameClient::connect(&socket)?;
            let stop = stop.clone();
            let corpus = corpus.clone();
            std::thread::spawn(move || editor_probe(&mut c, &corpus, &stop, budget))
        };
        // The daemon-side window of the §1.4 editor row (dispatch -> reply written) around T2.
        let lat_before = bench::daemon_latency(&mut BenchSession(&mut s), "editor").ok().flatten();
        let t = Instant::now();
        let job = s.call::<m::SyncStart>(&m::SyncStartParams {
            root: ws.clone(),
            mode: gd_proto::SyncMode::Full { build: false },
            interactive: true,
        });
        let fin = job.and_then(|job| s.wait_job(job, timeout));
        let t2 = t.elapsed().as_secs_f64();
        stop.store(true, Ordering::Relaxed);
        let p = probe.join().map_err(|_| "editor probe panicked".to_string())?;
        let t2_peaks = sampler.stop();
        let fin = fin?;
        if let Ok(Some(after)) = bench::daemon_latency(&mut BenchSession(&mut s), "editor") {
            let w = bench::latency_window(lat_before.as_ref(), &after);
            println!(
                "editor-class requests during T2, daemon side: {} requests, p50 <= {} us, p99 <= {} us, {} > 3 ms, {} > 5 ms; {}",
                w.count, w.p50_us, w.p99_us, w.over_3ms, w.over_5ms, w.stages
            );
            ms.extend(bench::editor_window_measurements(&w, &scale, &note("editor probe during T2 (sync.start Full)")));
        }
        let scope = s.events.iter().rev().find_map(|f| match &f.ev {
            gd_proto::Event::Output { text, .. } => text.lines().find(|l| l.contains("] scope: ")).map(str::to_string),
            _ => None,
        });
        println!(
            "T2: ok={} {:?} in {t2:.1} s; peak {} MiB, peak RSS {:.0} MiB; {}",
            fin.ok,
            fin.outcome,
            t2_peaks.mem.map_or("?".to_string(), |(b, k)| format!("{k} {:.0}", b as f64 / (1u64 << 20) as f64)),
            t2_peaks.rss_kib as f64 / 1024.0,
            scope.as_deref().unwrap_or("")
        );
        println!(
            "editor probe during T2: {} calls, p50 {:.2} ms, p90 {:.2} ms, p99 {:.2} ms, max {:.2} ms, {} over {:?}, \
             errors {:?}",
            p.hist.len(),
            p.hist.pct_ms(50.0),
            p.hist.pct_ms(90.0),
            p.hist.pct_ms(99.0),
            p.hist.pct_ms(100.0),
            p.over_budget,
            budget,
            p.errors
        );
        let outcome = format!("ok={} outcome={:?}; {}", fin.ok, fin.outcome, scope.unwrap_or_default());
        ms.push(Measurement::new(
            "t2_full_e2e",
            &scale,
            t2,
            "s",
            &note(&format!("sync.start Full -> JobFinished; {outcome}")),
        ));
        ms.extend(bench::memory_measurements(
            &t2_peaks,
            "t2_full_e2e_peak",
            "t2_full_e2e_peak_rss",
            &scale,
            &note("daemon process during T2"),
        ));
        // Lower bounds of the §1.4 peak rows (no full T1 re-index runs next to this T2).
        ms.extend(bench::memory_measurements(
            &t2_peaks,
            "footprint_peak:bound",
            "rss_peak:bound",
            &scale,
            &note("daemon process during T2"),
        ));
        if fin.ok && bench::Scale::parse(&scale) == Ok(bench::Scale::Small(100_000)) {
            // §1.4 "T2: full-scope sync of R100k (scope = closure)": the whole workspace is the scope here.
            ms.push(Measurement::new(
                "t2_full_r100k",
                &scale,
                t2,
                "s",
                &note(&format!("whole-workspace sync; {outcome}")),
            ));
            ms.extend(bench::memory_measurements(
                &t2_peaks,
                "t2_full_r100k_peak",
                "t2_full_r100k_peak_rss",
                &scale,
                &note("daemon process during the whole-workspace T2"),
            ));
        }
        let pn = format!("{} editor calls during T2, errors {:?}", p.hist.len(), p.errors);
        ms.push(Measurement::new("editor_during_t2_p99", &scale, p.hist.pct_ms(99.0), "ms", &note(&pn)));
        ms.push(Measurement::new("editor_during_t2_max", &scale, p.hist.pct_ms(100.0), "ms", &note(&pn)));
        ms.push(Measurement::new(
            "editor_over_8ms_during_t2",
            &scale,
            p.over_budget as f64,
            "count",
            &note(&format!(
                "calls over the plugin's {} ms editor read budget (would answer unknown); {pn}",
                budget.as_millis()
            )),
        ));
        if !fin.ok {
            bench::append_results(&out, &ms)?;
            return Err(format!("sync failed: {:?}", fin.outcome));
        }
    }

    let suite = bench::run_suite(&mut BenchSession(&mut s), &corpus, &ws, iterations, 1);
    for x in bench::suite_measurements(&suite, &scale) {
        println!("{}: {:.3} {} ({})", x.id, x.value, x.unit, x.note);
        ms.push(x);
    }
    ms.extend(bench::steady_measurements(
        pid,
        a.num("settle-s", bench::STEADY_SETTLE_S)?,
        a.num("idle-seconds", 10.0)?,
        &scale,
        &note("after the suite, no jobs"),
    ));
    bench::append_results(&out, &ms)?;
    Ok(0)
}

/// Lets the bench suite run on a [`Session`]'s connection.
struct BenchSession<'a>(&'a mut Session);

impl RpcClient for BenchSession<'_> {
    fn call(&mut self, method: &str, params: &serde_json::Value, d: u32) -> Result<bench::Reply, String> {
        self.0.raw(method, params, d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client whose every call takes `delay`.
    struct Slow(Duration, u32);

    impl RpcClient for Slow {
        fn call(&mut self, _m: &str, _p: &serde_json::Value, _d: u32) -> Result<bench::Reply, String> {
            std::thread::sleep(self.0);
            self.1 += 1;
            Ok(bench::Reply { bytes: 2, result: Some(serde_json::json!([])), error: None })
        }
    }

    #[test]
    fn probe_counts_calls_over_the_budget() {
        let corpus = bench::Corpus {
            files: vec!["a/x.java".into()],
            resolve: vec![("a".into(), vec![":x".into()])],
            ..Default::default()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let h = std::thread::spawn(move || {
            let mut c = Slow(Duration::from_millis(3), 0);
            editor_probe(&mut c, &corpus, &s2, Duration::from_millis(1))
        });
        std::thread::sleep(Duration::from_millis(120));
        stop.store(true, Ordering::Relaxed);
        let p = h.join().unwrap();
        assert!(p.hist.len() >= 2, "{}", p.hist.len());
        assert_eq!(p.over_budget, p.hist.len() as u64);
        assert!(p.errors.is_empty());
        let mut c = Slow(Duration::ZERO, 0);
        let stop = AtomicBool::new(true);
        assert!(editor_probe(&mut c, &bench::Corpus::default(), &stop, Duration::from_millis(8)).hist.is_empty());
    }

    #[test]
    fn args() {
        let a = A::parse(&["--iterations".into(), "7".into()]).unwrap();
        assert_eq!(a.num("iterations", 1usize).unwrap(), 7);
        assert_eq!(a.num("x", 2usize).unwrap(), 2);
        assert!(a.req("socket").is_err());
        assert!(A::parse(&["--iterations".into(), "x".into()]).unwrap().num("iterations", 1usize).is_err());
    }
}
