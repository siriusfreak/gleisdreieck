//! Ref run against real Bazel (U-32 on 7.5.0 / 8.2.0 / 9.3.3; docs/reports/wp22b-lanes.md): the lanes' own
//! `--noblock_for_lock` (exit 9 at once, no server restart, holder pid parsed), the reroute of a P1 job to `qob`
//! (`--output_base=<state>/qob` + `--notrack_incremental_state --nokeep_state_after_build`), the heap probe of both
//! lanes, and SIGINT cancellation latency of a running build.
//!
//! Ignored by default (needs bazelisk and the Bazel releases, ≈ 1 min per version):
//! `GD_REAL_BAZEL=/opt/homebrew/bin/bazel GD_REAL_BAZEL_VERSIONS=7.5.0,8.2.0,9.3.3 GD_REAL_BAZEL_ROOT=/tmp/gd-v3-wp22b
//! cargo test -p gd-daemon --test lanes real_bazel -- --ignored --nocapture`. Servers are shut down at the end; the
//! root directory is the caller's to delete.

use super::support::*;
use gd_daemon::config::QueryServer;
use gd_daemon::lanes::{Disposition, JobClass, JobSpec, LaneChoice, LaneKind, Lanes, LanesConfig, NullSink, Prio};
use gd_proto::JobKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn spec(prio: Prio, lane: LaneChoice) -> JobSpec {
    let mut sp = JobSpec::new(JobKind::Command, "real", prio);
    sp.lane = lane;
    sp.class = JobClass::Plain;
    sp
}

fn workspace(root: &Path, version: &str) -> (PathBuf, PathBuf) {
    let base = root.join(version);
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("MODULE.bazel"), "module(name = \"wp22b_real\")\n").unwrap();
    std::fs::write(
        ws.join("BUILD.bazel"),
        "genrule(name = \"slow\", outs = [\"slow.txt\"], cmd = \"sleep 8; echo $$GD_NONCE > $@\")\n\
         genrule(name = \"quick\", outs = [\"quick.txt\"], cmd = \"echo hi > $@\")\n",
    )
    .unwrap();
    std::fs::write(ws.join(".bazelrc"), format!("startup --output_user_root={}\n", base.join("out").display()))
        .unwrap();
    (ws, base.join("state"))
}

fn nonce() -> String {
    format!(
        "--action_env=GD_NONCE={}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    )
}

fn run_version(bazel: &Path, root: &Path, version: &str) {
    let (ws, state) = workspace(root, version);
    let env = vec![("USE_BAZEL_VERSION".to_string(), version.to_string())];
    let mut cfg = LanesConfig::new(&ws, &state, bazel);
    cfg.env = env.clone();
    cfg.query_server = QueryServer::Separate;
    cfg.qob_heap_mib = 2048;
    let lanes = Lanes::start(cfg, Arc::new(NullSink)).unwrap();
    let rec = Rec::new();
    let wait = |name: &str, attempt: u32, secs: u64| {
        assert!(rec.wait(|r| r.finished(name, attempt).is_some(), Duration::from_secs(secs)), "{version}: {name}");
        rec.finished(name, attempt).unwrap()
    };

    // 1. Warm the main server; remember its pid.
    lanes.submit(spec(Prio::P0, LaneChoice::Main), rec.body("pid1", s(&["info", "server_pid", "release"])));
    let e = wait("pid1", 1, 300);
    assert_eq!(e.code, Some(0), "{version}: {}", e.stderr_tail);
    let out = rec.stdout("pid1");
    let pid1 = out.lines().find_map(|l| l.strip_prefix("server_pid: ")).unwrap().trim().to_string();
    let release = out.lines().find_map(|l| l.strip_prefix("release: ")).unwrap().trim().to_string();
    assert!(release.contains(version), "{release}");

    // 2. A terminal build holds the main lock for ≈ 8 s.
    let mut terminal = std::process::Command::new(bazel)
        .args(["build", "//:slow", &nonce()])
        .current_dir(&ws)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let t0 = Instant::now();
    let mut delta = spec(Prio::P1, LaneChoice::Main);
    delta.reroute_to_qob = true;
    lanes.submit(delta, rec.body("delta", s(&["query", "//...", "--output=label"])));
    let first = wait("delta", 1, 60);
    let exit9 = rec.finished_at("delta", 1).unwrap() - t0;
    assert_eq!((first.code, first.disposition), (Some(9), Disposition::Rerouted), "{version}: {}", first.stderr_tail);
    assert!(first.stderr_tail.contains("Another command (pid="), "{}", first.stderr_tail);
    let holder = gd_bazel_cli::startup::lock_holder(&first.stderr_tail);
    let second = wait("delta", 2, 300);
    let in_qob = rec.finished_at("delta", 2).unwrap() - t0;
    assert_eq!((second.code, second.lane), (Some(0), LaneKind::Qob), "{version}: {}", second.stderr_tail);
    assert!(rec.stdout("delta").contains("//:slow"));
    let terminal_ok = terminal.wait().unwrap().success();

    // 3. The main server was not restarted by --noblock_for_lock.
    lanes.submit(spec(Prio::P0, LaneChoice::Main), rec.body("pid2", s(&["info", "server_pid"])));
    wait("pid2", 1, 120);
    let pid2 = rec.stdout("pid2").trim().to_string();

    // 4. Heap probes of both lanes.
    let probe = gd_bazel_cli::startup::heap_probe().args;
    lanes.submit(spec(Prio::P0, LaneChoice::Main), rec.body("heap-main", probe.clone()));
    lanes.submit(spec(Prio::P0, LaneChoice::Index), rec.body("heap-qob", probe));
    wait("heap-main", 1, 120);
    wait("heap-qob", 1, 120);
    let hm = gd_bazel_cli::startup::parse_heap(&rec.stdout("heap-main"));
    let hq = gd_bazel_cli::startup::parse_heap(&rec.stdout("heap-qob"));
    assert!(hm.ratio().is_some() && hq.ratio().is_some(), "{hm:?} {hq:?}");
    // Bazel prints decimal MB: -Xmx2048m = 2147 MB.
    assert!(matches!(hq.max_mb, Some(2000..=2200)), "qob -Xmx: {hq:?}");

    // 5. SIGINT cancel of a running build.
    let b = lanes.submit(spec(Prio::P0, LaneChoice::Main), rec.body("cancel", s(&["build", "//:slow", &nonce()])));
    std::thread::sleep(Duration::from_secs(4));
    let t1 = Instant::now();
    lanes.cancel(b);
    let c = wait("cancel", 1, 60);
    let cancel = rec.finished_at("cancel", 1).unwrap() - t1;
    assert!(c.cancelled);

    eprintln!(
        "MEASURE real {version}: exit 9 after {exit9:?} (holder pid {holder:?}, terminal ok {terminal_ok}); \
         rerouted query done in qob after {in_qob:?} (first qob start incl.); main server pid {pid1} → {pid2}; \
         heap main {hm:?}, qob {hq:?}; SIGINT cancel → exit {:?} after {cancel:?}",
        c.code
    );
    assert_eq!(pid1, pid2, "{version}: --noblock_for_lock must not restart the server");
    assert!(exit9 < Duration::from_secs(5), "{version}: {exit9:?}");
    assert_eq!(c.code, Some(8), "{version}: {}", c.stderr_tail);

    // 6. Shut both servers down (qob may run `shutdown`, never `build`).
    lanes.submit(spec(Prio::P0, LaneChoice::Main), rec.body("sd-main", s(&["shutdown"])));
    lanes.submit(spec(Prio::P0, LaneChoice::Index), rec.body("sd-qob", s(&["shutdown"])));
    assert_eq!(wait("sd-main", 1, 60).code, Some(0));
    assert_eq!(wait("sd-qob", 1, 60).code, Some(0));
    lanes.shutdown();
}

#[test]
#[ignore = "real Bazel (Ref run): see the module documentation"]
fn real_bazel() {
    let bazel = PathBuf::from(std::env::var("GD_REAL_BAZEL").unwrap_or_else(|_| "/opt/homebrew/bin/bazel".into()));
    let root = PathBuf::from(std::env::var("GD_REAL_BAZEL_ROOT").unwrap_or_else(|_| "/tmp/gd-v3-wp22b".into()));
    let versions = std::env::var("GD_REAL_BAZEL_VERSIONS").unwrap_or_else(|_| "8.2.0".into());
    for v in versions.split(',').map(str::trim).filter(|v| !v.is_empty()) {
        run_version(&bazel, &root, v);
    }
}
