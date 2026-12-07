//! (Ref, manual) Editor-class latency against a running daemon while a full Sync (T2) runs (docs/DESIGN-v3-daemon.md
//! §1.4 "editor-class request under T1 + T2", §17.3): `root.open`, wait for the first full T1, `sync.start{Full}`
//! while a second connection sends `file.owners` + `label.resolve` every 20 ms (as `daemon-e2e scale` does), then
//! prints the client round trips and the daemon-side histogram of `status.daemon.latency` for the T2 window.
//!
//! ```text
//! GD_PROBE_SOCKET=<run>/<hash>.sock GD_PROBE_WS=<workspace> \
//!   cargo test -p gd-daemon --profile daemon --test editor_probe -- --ignored --nocapture
//! ```
//!
//! `GD_PROBE_T1_CHURN=<n>` (1–40) exercises the §1.4 condition "while a T1 build **and** a T2 shard run": every 3 s of
//! the T2 window a comment line is appended to the next `n` BUILD files of the workspace and `files.changed` is sent,
//! so T1 delta queries run during the sync (concurrently with the T2 shards on `qob`, between them on `main`). Every
//! touched BUILD file is restored (and announced) at the end; the run prints how many T1 generations were committed
//! inside the T2 window. It writes to the workspace: use it on generated workspaces only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_daemon::server::client::Client;
use gd_proto::methods;
use gd_proto::{ClassLatency, ClientKind, Event, latency_diff, latency_percentile_us};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn settings() -> gd_proto::WireSettings {
    gd_proto::WireSettings {
        bazel_program: "auto".into(),
        sync_on_open: "ifNeeded".into(),
        info_source: "auto".into(),
        auto_sync: "notify".into(),
        write_eclipse: true,
        write_pyright: true,
        test_output: "all".into(),
        java_debug_port: 5005,
        max_run_configs: 300,
        file_notes: true,
        engine: "daemon".into(),
        idle_exit_min: 30,
        large_repo_targets: 10_000_000,
        target_shard_size: 1_000,
        analysis_on_open: "ask".into(),
        allow_bazel_shutdown: "ask".into(),
        index_external_repos: true,
        query_server: std::env::var("GD_PROBE_LANE").unwrap_or_else(|_| "main".into()),
        ..Default::default()
    }
}

fn connect(sock: &Path) -> Client {
    let mut c = Client::connect(sock).unwrap();
    c.hello(ClientKind::Test, "editor-probe", false).unwrap();
    c
}

/// Source files (non-BUILD) and packages of the workspace, at most `max` each.
fn corpus(ws: &Path, max: usize) -> (Vec<String>, Vec<String>) {
    let (mut files, mut pkgs) = (Vec::new(), Vec::new());
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(ws.join(&rel)) else { continue };
        let mut names: Vec<_> = rd.flatten().collect();
        names.sort_by_key(|e| e.file_name());
        for e in names {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name.starts_with("bazel-") {
                continue;
            }
            let r = rel.join(&name);
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(r);
            } else if name == "BUILD" || name == "BUILD.bazel" {
                if pkgs.len() < max {
                    pkgs.push(rel.to_string_lossy().to_string());
                }
            } else if files.len() < max {
                files.push(r.to_string_lossy().to_string());
            }
        }
    }
    (files, pkgs)
}

/// The BUILD file of package directory `pkg` (workspace-relative).
fn build_file(ws: &Path, pkg: &str) -> Option<String> {
    ["BUILD.bazel", "BUILD"]
        .iter()
        .map(|n| if pkg.is_empty() { n.to_string() } else { format!("{pkg}/{n}") })
        .find(|r| ws.join(r).is_file())
}

/// T1 churn during T2 (`GD_PROBE_T1_CHURN`): edits BUILD files and announces them; restores them on [`Churn::restore`].
struct Churn {
    ws: PathBuf,
    root: String,
    files: Vec<String>,
    per_round: usize,
    next: usize,
    round: u64,
    saved: std::collections::BTreeMap<String, Vec<u8>>,
    last: Option<Instant>,
}

impl Churn {
    fn new(ws: &Path, root: &str, pkgs: &[String]) -> Option<Churn> {
        let per_round: usize = std::env::var("GD_PROBE_T1_CHURN").ok()?.parse().ok()?;
        let per_round = per_round.clamp(1, 40);
        let files: Vec<String> =
            pkgs.iter().step_by((pkgs.len() / 400).max(1)).filter_map(|p| build_file(ws, p)).collect();
        (!files.is_empty()).then(|| Churn {
            ws: ws.to_path_buf(),
            root: root.to_string(),
            files,
            per_round,
            next: 0,
            round: 0,
            saved: Default::default(),
            last: None,
        })
    }

    fn announce(&self, c: &mut Client, paths: Vec<String>) {
        for chunk in paths.chunks(40) {
            let changes = chunk
                .iter()
                .map(|p| gd_proto::FileChange { path: p.clone(), kind: gd_proto::ChangeKind::Modified })
                .collect();
            let q = methods::FilesChangedParams { root: self.root.clone(), changes, more: false, reconcile: false };
            c.call::<methods::FilesChanged>(&q).unwrap();
        }
    }

    /// Every 3 s: one round of edits.
    fn tick(&mut self, c: &mut Client) {
        if self.last.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            return;
        }
        self.last = Some(Instant::now());
        self.round += 1;
        let mut paths = Vec::new();
        for _ in 0..self.per_round {
            let rel = self.files[self.next % self.files.len()].clone();
            self.next += 1;
            let path = self.ws.join(&rel);
            let Ok(cur) = std::fs::read(&path) else { continue };
            self.saved.entry(rel.clone()).or_insert_with(|| cur.clone());
            let mut new = cur;
            new.extend_from_slice(format!("\n# gd editor probe: T1 churn round {}\n", self.round).as_bytes());
            std::fs::write(&path, new).unwrap();
            paths.push(rel);
        }
        self.announce(c, paths);
    }

    fn restore(&mut self, c: &mut Client) {
        let saved = std::mem::take(&mut self.saved);
        for (rel, bytes) in &saved {
            std::fs::write(self.ws.join(rel), bytes).unwrap();
        }
        self.announce(c, saved.into_keys().collect());
    }
}

fn editor(c: &mut Client) -> Option<ClassLatency> {
    let st = c.call::<methods::Status>(&methods::RootRef { root: String::new() }).unwrap();
    st.daemon.latency.into_iter().find(|l| l.class == "editor")
}

#[test]
#[ignore = "needs a running daemon: GD_PROBE_SOCKET, GD_PROBE_WS"]
fn editor_latency_during_full_sync() {
    let sock = PathBuf::from(std::env::var("GD_PROBE_SOCKET").expect("GD_PROBE_SOCKET"));
    let ws = std::fs::canonicalize(std::env::var("GD_PROBE_WS").expect("GD_PROBE_WS")).unwrap();
    let root = ws.to_string_lossy().to_string();
    let mut s = connect(&sock);
    let open = gd_proto::RootOpen {
        root: root.clone(),
        trusted: true,
        grants: gd_proto::Grants { bazel: true, bazelisk: true, project_write: true, run_output: true },
        settings: settings(),
        pv_override: None,
        written: Default::default(),
    };
    s.call::<methods::RootOpenM>(&open).unwrap();
    let t = Instant::now();
    loop {
        let st = s.call::<methods::Status>(&methods::RootRef { root: root.clone() }).unwrap();
        if st.index.t1_complete && st.index.stale_packages == 0 && !matches!(st.phase, gd_proto::Phase::Indexing { .. })
        {
            println!("T1 ready after {:.1} s: {} targets", t.elapsed().as_secs_f64(), st.index.targets);
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(1800), "T1 did not finish: {:?}", st.phase);
        std::thread::sleep(Duration::from_millis(250));
    }
    let (files, pkgs) = corpus(&ws, 3000);
    let mut labels: Vec<(String, Vec<String>)> = Vec::new();
    for p in pkgs.iter().step_by((pkgs.len() / 200).max(1)) {
        let q = methods::PackageTargetsParams { pkg: p.clone(), ..Default::default() };
        if let Ok(page) = s.call::<methods::PackageTargets>(&q) {
            let ls: Vec<String> = page.items.iter().take(8).map(|b| b.label.clone()).collect();
            if !ls.is_empty() {
                labels.push((p.clone(), ls));
            }
        }
    }
    println!("corpus: {} files, {} packages with labels", files.len(), labels.len());
    let before = editor(&mut s);
    let stop = Arc::new(AtomicBool::new(false));
    let probe = {
        let stop = stop.clone();
        let sock = sock.clone();
        std::thread::spawn(move || {
            // GD_PROBE_QOS=1: the probe runs at the QoS of an IDE's UI thread (separates the client's own scheduling
            // from the daemon's in the round trips).
            if std::env::var_os("GD_PROBE_QOS").is_some() {
                gd_daemon::sys::set_editor_qos();
            }
            let mut c = connect(&sock);
            let d = gd_proto::CallClass::Editor.budget().server_deadline_ms;
            let (mut rt, mut errors, mut i) = (Vec::new(), std::collections::BTreeMap::<String, u64>::new(), 0usize);
            while !stop.load(Ordering::Relaxed) {
                let mut one = |id: u64, c: &mut Client| {
                    let t = Instant::now();
                    let f = c.wait_reply(id, Duration::from_secs(5)).unwrap();
                    rt.push(t.elapsed());
                    if let Ok((_, Err(gd_proto::ProtoError::Rpc(e)))) =
                        gd_proto::decode_reply_payload::<methods::Ping>(&f.payload)
                    {
                        *errors.entry(format!("{:?}", e.code)).or_default() += 1;
                    }
                };
                let q = methods::OwnersParams { paths: vec![files[i % files.len()].clone()], executables: true };
                let id = c.send_with::<methods::FileOwners>(&q, d, 0).unwrap();
                one(id, &mut c);
                let (pkg, ls) = &labels[i % labels.len()];
                let q = methods::ResolveParams { from_pkg: pkg.clone(), labels: ls.clone() };
                let id = c.send_with::<methods::LabelResolve>(&q, d, 0).unwrap();
                one(id, &mut c);
                i += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            (rt, errors)
        })
    };
    let mut churn = Churn::new(&ws, &root, &pkgs);
    let gen0 = s.call::<methods::Status>(&methods::RootRef { root: root.clone() }).unwrap().index.generation;
    let t = Instant::now();
    let job = s
        .call::<methods::SyncStart>(&methods::SyncStartParams {
            root: root.clone(),
            mode: gd_proto::SyncMode::Full { build: false },
            interactive: true,
        })
        .unwrap();
    let mut after = 0;
    let fin = 'wait: loop {
        assert!(t.elapsed() < Duration::from_secs(1800), "T2 did not finish");
        std::thread::sleep(Duration::from_millis(200));
        if let Some(ch) = churn.as_mut() {
            ch.tick(&mut s);
        }
        loop {
            let p = gd_proto::EventsPoll { after, wait_ms: 0, max_bytes: 200 * 1024 };
            let page = s.call::<methods::EventsPollM>(&p).unwrap();
            after = page.next.max(after);
            for f in gd_proto::decode_events(&page).frames {
                if let Event::JobFinished { job: j, ok, outcome, .. } = f.ev
                    && j == job
                {
                    break 'wait (ok, outcome);
                }
            }
            if !page.more {
                break;
            }
        }
    };
    stop.store(true, Ordering::Relaxed);
    let (mut rt, errors) = probe.join().unwrap();
    let after_l = editor(&mut s);
    let gen1 = s.call::<methods::Status>(&methods::RootRef { root: root.clone() }).unwrap().index.generation;
    if let Some(mut ch) = churn {
        ch.restore(&mut s);
        println!(
            "T1 churn: {} rounds of {} BUILD files; T1 generations committed during T2: {} ({gen0} → {gen1}); \
             BUILD files restored",
            ch.round,
            ch.per_round,
            gen1.saturating_sub(gen0)
        );
    }
    println!("T2: ok={} {:?} in {:.1} s", fin.0, fin.1, t.elapsed().as_secs_f64());
    rt.sort();
    let pct = |p: f64| rt[((rt.len() as f64 * p / 100.0).ceil() as usize).clamp(1, rt.len()) - 1].as_secs_f64() * 1e3;
    println!(
        "client: {} calls, p50 {:.2} ms, p99 {:.2} ms, max {:.2} ms, {} over 8 ms, errors {errors:?}",
        rt.len(),
        pct(50.0),
        pct(99.0),
        pct(100.0),
        rt.iter().filter(|d| **d > Duration::from_millis(8)).count()
    );
    if let Some(a) = after_l {
        let b = before.map(|b| b.buckets).unwrap_or_default();
        let w = latency_diff(&a.buckets, &b);
        let over = |bound: u32| -> u64 {
            w.iter().skip(gd_proto::LATENCY_BOUNDS_US.partition_point(|&x| x <= bound)).sum::<u64>()
        };
        println!(
            "daemon (T2 window): {} requests, p50 ≤ {} µs, p99 ≤ {} µs, over 3 ms {}, over 5 ms {}; since start: max \
             {} µs, stage p99/max µs: inbox {}/{} queue {}/{} run {}/{} write {}/{}",
            w.iter().sum::<u64>(),
            latency_percentile_us(&w, 50.0),
            latency_percentile_us(&w, 99.0),
            over(3_000),
            over(5_000),
            a.max_us,
            a.inbox_p99_us,
            a.inbox_max_us,
            a.queue_p99_us,
            a.queue_max_us,
            a.run_p99_us,
            a.run_max_us,
            a.write_p99_us,
            a.write_max_us
        );
    }
}
