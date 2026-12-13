//! (Ref, manual) Editor-class latency under a synthetic CPU load (docs/DESIGN-v3-daemon.md §1.4 "editor-class request
//! p99 ≤ 3 ms" during T2, §17.3; release gate G4-2). No Bazel: a store of `GD_LOAD_PKGS` packages (default 20 000,
//! 8 targets each: libraries with cross-package deps, a test and a binary in every other package) is served by the
//! real read handlers over the real server, while
//! - a T2 stand-in on a background-QoS thread commits aspect batches (`put_aspect` + snapshot install, like the
//!   indexer) every `GD_LOAD_COMMIT_MS` (default 200 ms) and two background-QoS threads burn CPU like the info pool;
//! - `GD_LOAD_BURNERS` default-QoS threads (default: cores + 2) spin over a 4 MiB buffer each (Bazel's analysis),
//!   in a separate process (this test binary, re-run as `burner_process`) that also maps and unmaps 8 MiB buffers,
//!   runs three times as many threads in 0.5–4 ms bursts and stats/reads a tree of small files on two more threads
//!   (Bazel's many short-running threads, allocation and file-system traffic);
//!   `GD_LOAD_PROC=0` runs plain spinning threads in this process instead;
//! - one editor connection sends `file.owners{executables}` + `label.resolve` (8 labels) every `GD_LOAD_INTERVAL_MS`
//!   (default 5 ms) for `GD_LOAD_SECS` (default 30 s).
//!
//! It prints the daemon-side editor-class histogram (dispatch → written) of a quiet phase and of the loaded phase,
//! with stage maxima and the slowest requests of the daemon's latency window.
//!
//! ```text
//! cargo test -p gd-daemon --release --test editor_cpu_load -- --ignored --nocapture
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_daemon::query::handlers::{self, QueryContext};
use gd_daemon::server::client::Client;
use gd_daemon::server::{DaemonState, HandlerTable, Server, ServerOptions};
use gd_index::{EdgeKind, TargetFlags};
use gd_proto::methods;
use gd_proto::{ClassLatency, ClientKind, latency_diff, latency_percentile_us};
use gd_store::{BaseMeta, PackageRecord, PkgState, Store, StoreConfig, TargetRecord};
use gd_sync::reduce::{DepKind, DepSummary, InfoSummary, JarSummary, JvmSummary};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// A small deterministic generator.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n.max(1)
    }
}

fn pkg_path(i: usize) -> String {
    format!("svc{}/mod{}/p{i}", i % 37, i % 211)
}

fn target(name: &str, kind: &str) -> TargetRecord {
    let (test, exec) = gd_index::guess_kind(kind);
    let mut f = 0;
    if test {
        f |= TargetFlags::TEST;
    }
    if exec {
        f |= TargetFlags::EXECUTABLE;
    }
    TargetRecord {
        name: name.to_string(),
        kind: kind.to_string(),
        flags: TargetFlags(f),
        line: 3,
        tags: Vec::new(),
        srcs: Vec::new(),
        deps: Vec::new(),
        main_class: None,
        test_class: None,
        main: None,
        importpath: None,
        generator: None,
    }
}

/// Package `i`: libraries `lib0..lib5` (3 sources each, deps on libraries of lower packages and on the previous
/// library), and in every other package a test and a binary over the libraries.
fn package(i: usize, rng: &mut Lcg) -> PackageRecord {
    let p = pkg_path(i);
    let mut targets = Vec::new();
    for l in 0..6 {
        let mut t = target(&format!("lib{l}"), "java_library");
        t.srcs = (0..3).map(|s| format!("{p}/src/L{l}_{s}.java")).collect();
        if l > 0 {
            t.deps.push((format!("//{p}:lib{}", l - 1), EdgeKind::Compile));
        }
        if i > 0 {
            for _ in 0..3 {
                let q = rng.below(i);
                t.deps.push((format!("//{}:lib{}", pkg_path(q), rng.below(6)), EdgeKind::Compile));
            }
        }
        targets.push(t);
    }
    if i.is_multiple_of(2) {
        let mut t = target("tests", "java_test");
        t.srcs = vec![format!("{p}/test/AllTests.java")];
        t.deps = (0..6).map(|l| (format!("//{p}:lib{l}"), EdgeKind::Compile)).collect();
        targets.push(t);
        let mut b = target("app", "java_binary");
        b.deps = vec![(format!("//{p}:lib5"), EdgeKind::Runtime)];
        targets.push(b);
    }
    PackageRecord {
        repo: String::new(),
        pkg: p.clone(),
        build_file: format!("{p}/BUILD.bazel"),
        build_hash: gd_core::fnv1a64(p.as_bytes()),
        state: PkgState::Ok,
        loads: Vec::new(),
        targets,
    }
}

fn summary(pkg: &str, lib: usize, round: u64) -> InfoSummary {
    let label = format!("//{pkg}:lib{lib}");
    let jar = |k: &str| Some(format!("/out/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin/{pkg}/{k}lib{lib}.jar"));
    InfoSummary {
        label,
        kind: "java_library".into(),
        build_file: Some(format!("{pkg}/BUILD")),
        tags: vec![format!("round{round}")],
        deps: (0..4).map(|d| DepSummary { label: format!("//{pkg}:dep{d}"), kind: DepKind::Compile }).collect(),
        srcs: (0..3).map(|s| gd_sync::paths::Place::Workspace(format!("{pkg}/src/L{lib}_{s}.java"))).collect(),
        jvm: Some(JvmSummary {
            jars: vec![JarSummary { class_jar: jar(""), interface_jar: jar("hjar-"), source_jar: jar("src-") }],
            javac_opts: vec!["--release".into(), "21".into()],
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn editor(c: &mut Client) -> Option<ClassLatency> {
    let st = c.call::<methods::Status>(&methods::RootRef { root: String::new() }).unwrap();
    st.daemon.latency.into_iter().find(|l| l.class == "editor")
}

fn report(tag: &str, before: Option<&ClassLatency>, after: Option<&ClassLatency>) {
    let Some(a) = after else { return };
    let b = before.map(|b| b.buckets.clone()).unwrap_or_default();
    let w = latency_diff(&a.buckets, &b);
    let n: u64 = w.iter().sum();
    let over = |bound: u32| -> u64 {
        w.iter().skip(gd_proto::LATENCY_BOUNDS_US.partition_point(|&x| x <= bound)).sum::<u64>()
    };
    println!(
        "{tag}: daemon editor n={n} p50≤{}µs p99≤{}µs >3ms={} ({:.2} %) >5ms={}; since start max {}µs, stage max µs: \
         inbox {} queue {} run {} write {}",
        latency_percentile_us(&w, 50.0),
        latency_percentile_us(&w, 99.0),
        over(3_000),
        over(3_000) as f64 * 100.0 / n.max(1) as f64,
        over(5_000),
        a.max_us,
        a.inbox_max_us,
        a.queue_max_us,
        a.run_max_us,
        a.write_max_us
    );
}

/// Spins over a 4 MiB buffer until `stop` (cache and memory traffic like a JVM's analysis threads).
fn burn(stop: &AtomicBool, sink: &AtomicU64) {
    let mut buf = vec![1u64; 512 * 1024];
    let mut x = 0u64;
    while !stop.load(Ordering::Relaxed) {
        x ^= sweep(&mut buf);
    }
    sink.fetch_add(x, Ordering::Relaxed);
}

/// One pass over `buf` (a few hundred µs for 4 MiB).
fn sweep(buf: &mut [u64]) -> u64 {
    let mut x = 0u64;
    for (i, v) in buf.iter_mut().enumerate().step_by(7) {
        *v = v.wrapping_mul(31).wrapping_add(i as u64);
        x ^= *v;
    }
    x
}

/// Bursts of 0.5–4 ms of work separated by 50–500 µs sleeps until `stop`: like Bazel's analysis threads these block
/// often, so the scheduler does not decay them below a mostly idle request thread of the same priority.
fn burn_bursty(seed: u64, stop: &AtomicBool, sink: &AtomicU64) {
    let mut buf = vec![1u64; 64 * 1024];
    let mut rng = Lcg(seed);
    let mut x = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let until = Instant::now() + Duration::from_micros(500 + rng.below(3_500) as u64);
        while Instant::now() < until {
            x ^= sweep(&mut buf);
        }
        if rng.below(4) == 0 {
            let v = vec![x; 256 * 1024];
            x ^= v[rng.below(v.len())];
        }
        std::thread::sleep(Duration::from_micros(50 + rng.below(450) as u64));
    }
    sink.fetch_add(x, Ordering::Relaxed);
}

/// Spins over a 4 MiB buffer and maps/unmaps a fresh 8 MiB buffer every few rounds.
fn burn_alloc(stop: &AtomicBool, sink: &AtomicU64) {
    let mut x = 0u64;
    let mut round = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let mut buf = vec![round; 1024 * 1024];
        for _ in 0..4 {
            x ^= sweep(&mut buf);
        }
        round += 1;
    }
    sink.fetch_add(x, Ordering::Relaxed);
}

/// Stats and reads the files below `dir` until `stop`.
fn burn_fs(dir: &std::path::Path, stop: &AtomicBool, sink: &AtomicU64) {
    let mut n = 0u64;
    while !stop.load(Ordering::Relaxed) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            n += std::fs::metadata(&p).map_or(0, |m| m.len());
            n += std::fs::read(&p).map_or(0, |b| b.len() as u64);
        }
    }
    sink.fetch_add(n, Ordering::Relaxed);
}

/// The Bazel stand-in process of [`editor_latency_under_cpu_load`] (runs only with `GD_BURNER_CHILD` set, until
/// killed): `GD_BURNER_CHILD` threads alternate spinning and 8 MiB allocations, three times as many work in bursts,
/// two more stat and read small files.
#[test]
#[ignore = "helper process of editor_latency_under_cpu_load"]
fn burner_process() {
    let Some(n) = std::env::var("GD_BURNER_CHILD").ok().and_then(|v| v.parse::<usize>().ok()) else { return };
    let dir = std::env::temp_dir().join(format!("gd-burner-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..2000 {
        std::fs::write(dir.join(format!("f{i}")), vec![b'x'; 512 + i % 4096]).unwrap();
    }
    let stop = Arc::new(AtomicBool::new(false));
    let sink = Arc::new(AtomicU64::new(0));
    let mut hs = Vec::new();
    for i in 0..n {
        let (stop, sink) = (stop.clone(), sink.clone());
        hs.push(std::thread::spawn(move || if i % 2 == 0 { burn(&stop, &sink) } else { burn_alloc(&stop, &sink) }));
    }
    for i in 0..3 * n {
        let (stop, sink) = (stop.clone(), sink.clone());
        hs.push(std::thread::spawn(move || burn_bursty(i as u64 + 1, &stop, &sink)));
    }
    for _ in 0..2 {
        let (stop, sink, dir) = (stop.clone(), sink.clone(), dir.clone());
        hs.push(std::thread::spawn(move || burn_fs(&dir, &stop, &sink)));
    }
    // The parent kills this process; stop on our own after 10 minutes at the latest.
    std::thread::sleep(Duration::from_secs(600));
    stop.store(true, Ordering::Relaxed);
    for h in hs {
        h.join().unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

struct Child(std::process::Child, PathBuf);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

#[test]
#[ignore = "Ref benchmark: editor latency under a synthetic CPU load (prints numbers; tens of seconds)"]
fn editor_latency_under_cpu_load() {
    let n_pkgs = env("GD_LOAD_PKGS", 20_000) as usize;
    let secs = env("GD_LOAD_SECS", 30);
    let interval = Duration::from_millis(env("GD_LOAD_INTERVAL_MS", 5));
    let commit_every = Duration::from_millis(env("GD_LOAD_COMMIT_MS", 200));
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let burners = env("GD_LOAD_BURNERS", cores as u64 + 2) as usize;

    let dir = PathBuf::from(format!("/tmp/gd-editor-load-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let ws = std::fs::canonicalize(dir.join("ws")).unwrap();

    // The index.
    let t = Instant::now();
    let mut store = Store::open(StoreConfig::new(dir.join("index"))).unwrap();
    let mut b = store.begin_base(BaseMeta::default(), None).unwrap();
    let mut rng = Lcg(7);
    for i in 0..n_pkgs {
        b.add_package(package(i, &mut rng), (i / 2000) as u32, 0, 1).unwrap();
        if (i + 1).is_multiple_of(2000) {
            b.shard_done((i / 2000) as u32, 0).unwrap();
        }
    }
    if !n_pkgs.is_multiple_of(2000) {
        b.shard_done((n_pkgs / 2000) as u32, 0).unwrap();
    }
    store.commit_base(b).unwrap();
    println!("index: {n_pkgs} packages in {:.1} s", t.elapsed().as_secs_f64());
    // Under a process QoS clamp every thread runs at the clamp's priority and the classes order nothing.
    let prio = std::thread::spawn(|| {
        gd_daemon::sys::set_editor_qos();
        gd_daemon::sys::thread_priority()
    })
    .join()
    .unwrap();
    println!(
        "a USER_INTERACTIVE thread here runs at (current, base, max) priority {prio:?} (unclamped: 47 in a foreground app, else 37)"
    );

    // The server with the read handlers.
    let info = gd_proto::DaemonInfo {
        version: gd_daemon::config::VERSION.into(),
        pid: std::process::id(),
        workspace: ws.to_string_lossy().to_string(),
        state_dir: dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let state = Arc::new(DaemonState::new(info, ws.clone(), dir.clone(), None, false));
    let query = Arc::new(QueryContext::new(state.clone()));
    query.install(store.snapshot());
    let mut table = HandlerTable::new();
    handlers::register(&mut table, query.clone());
    let socket = dir.join("s.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let server = Server::start(listener, state, ServerOptions { table, ..Default::default() }).unwrap();
    let mut status = Client::connect(&socket).unwrap();
    status.hello(ClientKind::Test, "status", false).unwrap();

    let probe = |stop: Arc<AtomicBool>| {
        let socket = socket.clone();
        std::thread::spawn(move || {
            let mut c = Client::connect(&socket).unwrap();
            c.hello(ClientKind::Plugin, "editor", false).unwrap();
            let d = gd_proto::CallClass::Editor.budget().server_deadline_ms;
            let mut rng = Lcg(11);
            let (mut calls, mut errors) = (0u64, 0u64);
            while !stop.load(Ordering::Relaxed) {
                let i = rng.below(n_pkgs);
                let p = pkg_path(i);
                let file = format!("{p}/src/L{}_{}.java", rng.below(6), rng.below(3));
                let q = methods::OwnersParams { paths: vec![file], executables: true };
                let id = c.send_with::<methods::FileOwners>(&q, d, 0).unwrap();
                let f = c.wait_reply(id, Duration::from_secs(5)).unwrap();
                errors += u64::from(gd_proto::decode_reply_payload::<methods::FileOwners>(&f.payload).is_err());
                let labels: Vec<String> = (0..8).map(|k| format!(":lib{}", k % 7)).collect();
                let q = methods::ResolveParams { from_pkg: p, labels };
                let id = c.send_with::<methods::LabelResolve>(&q, d, 0).unwrap();
                c.wait_reply(id, Duration::from_secs(5)).unwrap();
                calls += 2;
                std::thread::sleep(interval);
            }
            (calls, errors)
        })
    };

    // Quiet phase.
    let quiet_secs = (secs / 3).max(3);
    let b0 = editor(&mut status);
    let stop = Arc::new(AtomicBool::new(false));
    let h = probe(stop.clone());
    std::thread::sleep(Duration::from_secs(quiet_secs));
    stop.store(true, Ordering::Relaxed);
    let (calls, errors) = h.join().unwrap();
    let b1 = editor(&mut status);
    println!("quiet {quiet_secs} s: {calls} calls, {errors} errors");
    report("quiet", b0.as_ref(), b1.as_ref());

    // Loaded phase: T2 stand-in, info-pool stand-ins, default-QoS burners, the probe.
    let stop = Arc::new(AtomicBool::new(false));
    let sink = Arc::new(AtomicU64::new(0));
    let mut bg = Vec::new();
    let mut child = None;
    if env("GD_LOAD_PROC", 1) == 1 {
        let c = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "burner_process", "--nocapture"])
            .env("GD_BURNER_CHILD", burners.to_string())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let tmp = std::env::temp_dir().join(format!("gd-burner-{}", c.id()));
        child = Some(Child(c, tmp));
    } else {
        for _ in 0..burners {
            let (stop, sink) = (stop.clone(), sink.clone());
            bg.push(std::thread::spawn(move || burn(&stop, &sink)));
        }
    }
    for _ in 0..2 {
        let (stop, sink) = (stop.clone(), sink.clone());
        bg.push(std::thread::spawn(move || {
            gd_daemon::sys::set_background_qos();
            let mut k = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let s = summary(&pkg_path(k as usize % n_pkgs), (k % 6) as usize, k);
                let j = serde_json::to_vec(&s).unwrap();
                let back: InfoSummary = serde_json::from_slice(&j).unwrap();
                sink.fetch_add(back.label.len() as u64, Ordering::Relaxed);
                k += 1;
            }
        }));
    }
    let commits = Arc::new(AtomicU64::new(0));
    let t2 = {
        let (stop, query, commits) = (stop.clone(), query.clone(), commits.clone());
        std::thread::spawn(move || {
            gd_daemon::sys::set_background_qos();
            let mut next = 0usize;
            let mut round = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let batch: Vec<InfoSummary> = (0..600)
                    .map(|k| {
                        let i = (next + k) / 6 % n_pkgs;
                        summary(&pkg_path(i), (next + k) % 6, round)
                    })
                    .collect();
                next += 600;
                round += 1;
                store.put_aspect(batch).unwrap();
                query.install(store.snapshot());
                commits.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(commit_every);
            }
            store
        })
    };
    std::thread::sleep(Duration::from_secs(1));
    let l0 = editor(&mut status);
    let pstop = Arc::new(AtomicBool::new(false));
    let h = probe(pstop.clone());
    let w0 = server.stats().unwrap().reply_writes;
    std::thread::sleep(Duration::from_secs(secs));
    pstop.store(true, Ordering::Relaxed);
    let (calls, errors) = h.join().unwrap();
    let l1 = editor(&mut status);
    let w1 = server.stats().unwrap().reply_writes;
    stop.store(true, Ordering::Relaxed);
    for h in bg {
        h.join().unwrap();
    }
    let store = t2.join().unwrap();
    drop(child);
    println!(
        "loaded {secs} s ({burners} default-QoS burners{} on {cores} cores, 2 background burners, {} aspect commits): \
         {calls} calls, {errors} errors; reply writes {w0:?} → {w1:?}",
        if env("GD_LOAD_PROC", 1) == 1 { " + 3x bursty + 2 file-system threads in a separate process" } else { "" },
        commits.load(Ordering::Relaxed)
    );
    report("loaded", l0.as_ref(), l1.as_ref());
    drop(store);
    server.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
