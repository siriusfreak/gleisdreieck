//! T2/T3 behaviour against `fake-bazel` over `gen-scale` workspaces: shards and per-shard commits, the closure guard
//! and [Sync anyway], OOM halving, cancel + resume, preemption by a user build, T3 and the `sync_flags` rule.

use crate::support::*;
use gd_daemon::server::client::Client;
use gd_proto::methods::{self as m};
use gd_proto::{Event, EventFrame, Outcome, SyncMode};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The xtask binary (gen-scale), built once.
pub fn xtask() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let root = repo();
            let target = std::env::var("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| root.join("target"))
                .join("xtask-for-tests");
            let cargo = option_env!("CARGO").unwrap_or("cargo");
            let st = Command::new(cargo)
                .current_dir(&root)
                .args(["build", "--offline", "-q", "-p", "xtask", "--target-dir"])
                .arg(&target)
                .status()
                .unwrap();
            assert!(st.success(), "building xtask failed");
            target.join("debug/xtask")
        })
        .clone()
}

/// A generated workspace.
pub struct Gen {
    pub dir: PathBuf,
    pub data: PathBuf,
    pub ws: PathBuf,
    pub ndjson: String,
}

pub fn generate(tag: &str, targets: u32, args: &[&str]) -> Gen {
    let dir = scratch(tag);
    let data = dir.join("gen");
    let st = Command::new(xtask())
        .args(["gen-scale", "--out"])
        .arg(&data)
        .args(["--targets", &targets.to_string(), "--emit", "all"])
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(st.success());
    let ws = data.join("workspace").canonicalize().unwrap();
    let ndjson = std::fs::read_to_string(data.join("query/main.ndjson")).unwrap();
    Gen { dir, data, ws, ndjson }
}

impl Gen {
    /// A scenario over the generator data (info files in place).
    pub fn scenario(&self, name: &str, mut extra: serde_json::Value) -> Vec<(String, String)> {
        let obj = extra.as_object_mut().unwrap();
        obj.insert("generator".into(), self.data.to_string_lossy().to_string().into());
        obj.entry("infos").or_insert_with(|| "in-place".into());
        let p = write_scenario(&self.dir, name, extra);
        scenario_env(&p, &self.dir.join(format!("{name}.log")))
    }

    pub fn log(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.log"))
    }

    /// A daemon over this workspace with its store built from the generator's NDJSON.
    pub fn daemon(
        &self,
        env: Vec<(String, String)>,
        tweak: impl FnOnce(&mut gd_daemon::sync::SyncConfig, &mut gd_daemon::lanes::LanesConfig),
    ) -> Daemon {
        let state = self.dir.join("state");
        let index_dir = state.join("index");
        let store = if index_dir.join("MANIFEST").exists() {
            gd_store::Store::open(gd_store::StoreConfig::new(&index_dir)).unwrap()
        } else {
            build_store(&index_dir, packages_of_ndjson(&self.ndjson, &self.ws.to_string_lossy()))
        };
        let index = Arc::new(gd_daemon::sync::LocalIndex::new(store, None));
        Daemon::start(&self.dir, &self.ws, &state, env, index, tweak)
    }

    pub fn view(&self, text: &str) {
        std::fs::write(self.ws.join(".bazelproject"), text).unwrap();
    }
}

pub fn sync(c: &mut Client, root: &str, interactive: bool) -> u64 {
    c.call::<m::SyncStart>(&m::SyncStartParams {
        root: root.into(),
        mode: SyncMode::Full { build: false },
        interactive,
    })
    .unwrap()
}

fn finished(ev: &Option<Event>) -> (bool, Outcome) {
    match ev {
        Some(Event::JobFinished { ok, outcome, .. }) => (*ok, outcome.clone()),
        other => panic!("job did not finish: {other:?}"),
    }
}

fn notifies(events: &[EventFrame]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|f| match &f.ev {
            Event::Notify { title, body, .. } => Some((title.clone(), body.clone())),
            _ => None,
        })
        .collect()
}

/// `--target_pattern_file` contents are deleted after each shard; the fake's log keeps each build's argv and the
/// number of targets it built (`units`).
fn aspect_builds(log: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| {
            v["event"] == "end"
                && v["command"] == "build"
                && v["argv"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x.as_str().is_some_and(|s| s.starts_with("--aspects="))))
        })
        .collect()
}

#[test]
fn t2_shards_commit_per_shard_and_clean_up() {
    let g = generate("shards", 1_000, &[]);
    g.view("directories:\n  .\nderive_targets_from_directories: true\n");
    let env = g.scenario("ok", serde_json::json!({}));
    // A 1 ms target wall time keeps the adaptive size at its minimum (100): many shards.
    let d = g.daemon(env, |s, _| {
        s.shard_threshold = 100;
        s.shard_target = Duration::from_millis(1);
    });
    let mut c = d.client_with(|o| o.settings.target_shard_size = 200);
    let job = sync(&mut c, &d.root(), true);
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(120));
    let out = output_text(&events);
    let (ok, outcome) = finished(&fin);
    assert!(ok, "{outcome:?}\n{out}");
    assert_eq!(outcome, Outcome::Complete);
    let ready: Vec<u64> = events
        .iter()
        .filter_map(|f| match &f.ev {
            Event::AnalysisReady { aspect_gen, .. } => Some(*aspect_gen),
            _ => None,
        })
        .collect();
    let builds = aspect_builds(&g.log("ok"));
    assert!(builds.len() >= 4, "sharded: {} builds\n{out}", builds.len());
    assert_eq!(ready.len(), builds.len(), "one aspect commit (AnalysisReady) per shard");
    assert!(ready.windows(2).all(|w| w[0] < w[1]), "aspect_gen grows per shard: {ready:?}");
    // Every scope target (not manual / no-ide) has an aspect record; the T1 generation did not change.
    let snap = gd_daemon::sync::IndexAccess::snapshot(&*d.index).unwrap();
    assert_eq!(snap.aspect_generation(), *ready.last().unwrap());
    let summaries = std::fs::read_to_string(d.wiring.ctx.cfg.root_dir(&d.root()).join("summaries.txt")).unwrap();
    assert!(summaries.lines().count() >= 900, "{}", summaries.lines().count());
    for l in summaries.lines().take(50) {
        assert!(snap.aspect(l).unwrap().is_some(), "{l}");
    }
    // BEP files deleted after their commit, resume record cleared, model saved.
    let bep_left: Vec<_> = std::fs::read_dir(d.state.join("bep")).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(bep_left.is_empty(), "{bep_left:?}");
    assert!(!d.state.join("jobs").join(format!("t2-{}.json", gd_proto::paths::hash16(&d.root()))).exists());
    assert!(d.wiring.ctx.cfg.root_dir(&d.root()).join("model.json").exists());
    // The first shard has the configured size, later ones the adaptive minimum.
    let first = builds[0]["units"].as_u64().unwrap();
    assert!((100..=200).contains(&first), "{}", builds[0]);
    // status reports the sync.
    let st = c.call::<m::Status>(&m::RootRef { root: d.root() }).unwrap();
    assert!(matches!(st.sync, gd_proto::SyncStatusWire::Synced { partial: false, .. }), "{:?}", st.sync);
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

/// docs/DESIGN-v4-lsp.md §1.4 (WP41): a sync records its configuration (`fresh`, `.bazelbsp/flags`); an options check
/// with a different options key makes the model `stale(options)` naming the flag (status `OutOfDate`, one
/// notification with [Sync]); the same key again makes it `fresh`. An old model (no recorded configuration) is
/// `stale(options)` after `root.open`.
#[test]
fn lsp_state_after_sync_and_options_check() {
    let g = generate("lsp-state", 100, &[]);
    g.view("directories:\n  .\nderive_targets_from_directories: true\nbuild_flags:\n  --define=a=b\n");
    let env = g.scenario("ok", serde_json::json!({}));
    let d = g.daemon(env, |_, _| {});
    let mut c = d.client();
    let job = sync(&mut c, &d.root(), true);
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(120));
    assert!(finished(&fin).0, "{}", output_text(&events));
    let st = c.call::<m::Status>(&m::RootRef { root: d.root() }).unwrap();
    let lsp = st.lsp.clone().expect("status.lsp after a sync");
    assert_eq!(lsp.state, "fresh", "{lsp:?}");
    assert_eq!(lsp.line, "Language servers: up to date");
    let flags = std::fs::read_to_string(Path::new(&d.root()).join(".bazelbsp/flags")).unwrap();
    assert_eq!(flags, "--define=a=b\n");
    let ctx = &d.wiring.ctx;
    let meta = ctx.meta(&d.root());
    let old = meta.config.clone().expect("recorded configuration");
    let mut new = old.clone();
    new.cmd_line.push("--config=ci".into());
    gd_daemon::sync::lsp_state::apply_check(ctx, &d.root(), &old, &new, meta.lsp.cheap_key ^ 1);
    let st = c.call::<m::Status>(&m::RootRef { root: d.root() }).unwrap();
    let lsp = st.lsp.clone().unwrap();
    assert_eq!((lsp.state.as_str(), lsp.reason.as_str()), ("stale(options)", "+--config=ci"));
    assert_eq!(st.sync, gd_proto::SyncStatusWire::OutOfDate);
    let mut seen = Vec::new();
    while let Ok(f) = c.next_event(Duration::from_millis(500)) {
        seen.push(f);
    }
    let notes = notifies(&seen);
    assert!(notes.iter().any(|(t, _)| t == "Bazel options changed since the last sync"), "{notes:?}");
    gd_daemon::sync::lsp_state::apply_check(ctx, &d.root(), &old, &old, meta.lsp.cheap_key);
    assert_eq!(c.call::<m::Status>(&m::RootRef { root: d.root() }).unwrap().lsp.unwrap().state, "fresh");
    // A model of 0.1.x: no configuration recorded, model.json without a version.
    let dir = ctx.cfg.root_dir(&d.root());
    let mut saved: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("model.json")).unwrap()).unwrap();
    saved.as_object_mut().unwrap().remove("version");
    std::fs::write(dir.join("model.json"), saved.to_string()).unwrap();
    let _ = ctx.update_meta(&d.root(), |m| m.config = None);
    gd_daemon::sync::lsp_state::mark_old_model(ctx, &d.root());
    assert_eq!(c.call::<m::Status>(&m::RootRef { root: d.root() }).unwrap().lsp.unwrap().state, "stale(options)");
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

#[test]
fn closure_guard_fires_for_a_20_target_scope_and_sync_anyway_overrides() {
    let g = generate("guard", 1_000, &[]);
    // 20 explicitly listed targets whose closure exceeds largeRepoTargets.
    let packages = packages_of_ndjson(&g.ndjson, &g.ws.to_string_lossy());
    let store = build_store(&g.dir.join("probe-index"), packages);
    let snap = store.snapshot();
    let mut labels: Vec<String> = Vec::new();
    for id in snap.scope_iter(&[gd_label::patterns::parse_pattern("//...").unwrap()]) {
        let b = snap.brief(id).unwrap();
        if !b.flags.has(gd_index::TargetFlags::MANUAL) && !b.flags.has(gd_index::TargetFlags::NO_IDE) {
            labels.push(b.label.trim_start_matches("@@").to_string());
        }
    }
    labels.reverse(); // later packages depend on earlier ones: a bigger closure
    labels.truncate(20);
    let ids: Vec<_> = labels.iter().map(|l| snap.target_id(l).unwrap()).collect();
    let (closure, _) = snap.closure_size(&ids, None, 1_000_000, &gd_store::CancelToken::new()).unwrap();
    assert!(closure > 40, "closure {closure}");
    let large = closure - 1;
    drop(snap);
    drop(store);
    let mut view = String::from("derive_targets_from_directories: false\ntargets:\n");
    for l in &labels {
        view.push_str(&format!("  {l}\n"));
    }
    g.view(&view);
    let env = g.scenario("guard", serde_json::json!({}));
    let d = g.daemon(env, |_, _| {});
    let mut c = d.client_with(|o| o.settings.large_repo_targets = large);
    // Automatic (non-interactive) sync: stopped by the guard, no build.
    let job = sync(&mut c, &d.root(), false);
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(60));
    let (ok, outcome) = finished(&fin);
    assert!(!ok);
    assert_eq!(outcome, Outcome::TooLarge);
    let n = notifies(&events);
    let (_, body) = n.iter().find(|(t, _)| t == "Analysis scope too large").expect("guard notification");
    assert!(body.contains("(20 in scope)"), "{body}");
    assert!(body.contains(&gd_daemon::sync::group_thousands(closure)), "{body} / closure {closure}");
    assert!(aspect_builds(&g.log("guard")).is_empty(), "no aspect build ran");
    // Another automatic sync is still stopped; an interactive one = [Sync anyway] (same scope, within 10 min).
    let job = sync(&mut c, &d.root(), false);
    let (_, fin) = wait_job(&mut c, job, Duration::from_secs(60));
    assert_eq!(finished(&fin).1, Outcome::TooLarge);
    let job = sync(&mut c, &d.root(), true);
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(120));
    let (ok, _) = finished(&fin);
    assert!(ok, "{}", output_text(&events));
    assert_eq!(aspect_builds(&g.log("guard")).len(), 1);
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

#[test]
fn oom_halves_the_shard_and_the_rest() {
    let g = generate("oom", 1_000, &[]);
    g.view("directories:\n  .\nderive_targets_from_directories: true\n");
    let env = g.scenario(
        "oom",
        serde_json::json!({"rules": [{"name": "t2-oom", "when": {"command": ["build"], "args_contain": ["--aspects="], "times": 1}, "then": {"exit": 33, "stop_after": 1}}]}),
    );
    let d = g.daemon(env, |s, _| s.shard_threshold = 100);
    let mut c = d.client_with(|o| o.settings.target_shard_size = 400);
    let job = sync(&mut c, &d.root(), true);
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(120));
    let out = output_text(&events);
    let (ok, _) = finished(&fin);
    assert!(ok, "{out}");
    let n = notifies(&events);
    let (_, body) = n.iter().find(|(t, _)| t == "Bazel ran out of memory").expect("OOM notification");
    assert!(body.contains("to 200"), "suggested size: {body}");
    assert!(out.contains("exit 33 (out of memory): shard split, next shards ≤ 200 targets"), "{out}");
    let builds = aspect_builds(&g.log("oom"));
    assert_eq!(builds[0]["exit"], 33);
    assert!(builds.iter().skip(1).all(|b| b["exit"] == 0), "{builds:?}");
    // Halves: the next two builds are the two halves (≤ 200 targets each).
    for b in builds.iter().skip(1).take(2) {
        let units = b["units"].as_u64().unwrap_or(0);
        assert!(units <= 200, "{b}");
    }
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

#[test]
fn cancel_keeps_committed_shards_and_resume_continues() {
    let g = generate("cancel", 1_000, &[]);
    g.view("directories:\n  .\nderive_targets_from_directories: true\n");
    let env = g.scenario(
        "slow",
        serde_json::json!({"pacing": {"build_start_ms": 50, "build_chunk_targets": 20, "build_chunk_ms": 20}}),
    );
    let small = |s: &mut gd_daemon::sync::SyncConfig, _: &mut gd_daemon::lanes::LanesConfig| {
        s.shard_threshold = 100;
        s.shard_target = Duration::from_millis(1);
    };
    let d = g.daemon(env.clone(), small);
    let mut c = d.client_with(|o| o.settings.target_shard_size = 100);
    let job = sync(&mut c, &d.root(), true);
    // Cancel after the second commit.
    let mut commits = 0;
    let mut seen = Vec::new();
    let end = Instant::now() + Duration::from_secs(60);
    while commits < 2 && Instant::now() < end {
        if let Ok(f) = c.next_event(Duration::from_millis(200)) {
            if matches!(f.ev, Event::AnalysisReady { .. }) {
                commits += 1;
            }
            seen.push(f);
        }
    }
    assert_eq!(commits, 2);
    c.call::<m::JobCancel>(&m::JobRef { job }).unwrap();
    let (_, fin) = wait_job(&mut c, job, Duration::from_secs(30));
    assert_eq!(finished(&fin), (false, Outcome::Cancelled));
    let rf = gd_daemon::sync::shards::ResumeFiles::new(&d.state, &d.root()).load().expect("resume record kept");
    assert!(rf.header.shards_done >= 2);
    let done_before = rf.done.len();
    drop(c);
    d.stop();
    // A new daemon on the same state: the resume notification, then the sync continues at the next shard.
    let d = g.daemon(env, small);
    let mut c = d.client_with(|o| o.settings.target_shard_size = 100);
    let first = wait_until_event(
        &mut c,
        |e| matches!(e, Event::Notify { title, .. } if title.starts_with("Sync interrupted at shard")),
    );
    assert!(first.is_some(), "resume notification");
    let before = aspect_builds(&g.log("slow")).len();
    let job = sync(&mut c, &d.root(), true);
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(120));
    let out = output_text(&events);
    assert!(finished(&fin).0, "{out}");
    assert!(out.contains(&format!("resuming the interrupted sync at shard {}", rf.header.shards_done + 1)), "{out}");
    let after: Vec<_> = aspect_builds(&g.log("slow")).into_iter().skip(before).collect();
    let built: u64 = after.iter().map(|b| b["units"].as_u64().unwrap_or(0)).sum();
    let summaries = std::fs::read_to_string(d.wiring.ctx.cfg.root_dir(&d.root()).join("summaries.txt")).unwrap();
    assert!(
        built as usize + done_before >= summaries.lines().count() / 2,
        "built {built} after resume, {done_before} done"
    );
    assert!((built as usize) < summaries.lines().count(), "the committed shards were not built again ({built})");
    assert!(gd_daemon::sync::shards::ResumeFiles::new(&d.state, &d.root()).load().is_none());
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

fn wait_until_event(c: &mut Client, f: impl Fn(&Event) -> bool) -> Option<Event> {
    wait_event(c, f, Duration::from_secs(30))
}

/// The first event matching `f` within `timeout`.
pub fn wait_event(c: &mut Client, f: impl Fn(&Event) -> bool, timeout: Duration) -> Option<Event> {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if let Ok(e) = c.next_event(Duration::from_millis(200))
            && f(&e.ev)
        {
            return Some(e.ev);
        }
    }
    None
}

/// The child side of [`kill_9_mid_t2_then_restart_offers_resume`]: a daemon running a slow T2 until it is killed.
#[test]
#[ignore = "child process of kill_9_mid_t2_then_restart_offers_resume"]
fn child_daemon_for_kill_test() {
    let Ok(dir) = std::env::var("GD24B_CHILD_DIR") else { return };
    let dir = PathBuf::from(dir);
    let g = Gen {
        dir: dir.clone(),
        data: dir.join("gen"),
        ws: dir.join("gen/workspace").canonicalize().unwrap(),
        ndjson: std::fs::read_to_string(dir.join("gen/query/main.ndjson")).unwrap(),
    };
    let env = g.scenario(
        "kill",
        serde_json::json!({"pacing": {"build_start_ms": 50, "build_chunk_targets": 10, "build_chunk_ms": 30}}),
    );
    let d = g.daemon(env, |s, _| {
        s.shard_threshold = 100;
        s.shard_target = Duration::from_millis(1);
    });
    let mut c = d.client_with(|o| o.settings.target_shard_size = 100);
    let _job = sync(&mut c, &d.root(), false);
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// kill -9 of the daemon mid-T2 → the restarted daemon offers [Resume] and continues at the next shard.
#[test]
fn kill_9_mid_t2_then_restart_offers_resume() {
    let g = generate("kill9", 1_000, &[]);
    g.view("directories:\n  .\nderive_targets_from_directories: true\n");
    let state = g.dir.join("state");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "t2::child_daemon_for_kill_test", "--ignored", "--nocapture", "--test-threads=1"])
        .env("GD24B_CHILD_DIR", &g.dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let root = g.ws.to_string_lossy().to_string();
    let files = gd_daemon::sync::shards::ResumeFiles::new(&state, &root);
    let committed = wait_until(|| files.load().is_some_and(|r| r.header.shards_done >= 2), Duration::from_secs(60));
    child.kill().unwrap(); // SIGKILL
    let _ = child.wait();
    assert!(committed, "the child committed two shards");
    let before = files.load().unwrap();
    // As `serve` does at start: interrupt the orphaned Bazel client of the shard in flight.
    let _ = gd_daemon::lifecycle::journal::recover(&state, Duration::from_secs(5));
    let env = g.scenario("kill", serde_json::json!({}));
    let d = g.daemon(env, |s, _| s.shard_threshold = 100);
    let mut c = d.client_with(|o| o.settings.target_shard_size = 100);
    let note = wait_until_event(
        &mut c,
        |e| matches!(e, Event::Notify { title, .. } if title.starts_with("Sync interrupted at shard")),
    );
    let Some(Event::Notify { title, actions, .. }) = note else { panic!("no resume notification") };
    assert!(title.starts_with(&format!("Sync interrupted at shard {}/", before.header.shards_done + 1)), "{title}");
    assert_eq!(actions[0].label, "Resume");
    assert_eq!(actions[0].command, "sync");
    let builds_before = aspect_builds(&g.log("kill")).len();
    let job = sync(&mut c, &d.root(), true);
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(120));
    let out = output_text(&events);
    assert!(finished(&fin).0, "{out}");
    assert!(
        out.contains(&format!("resuming the interrupted sync at shard {}", before.header.shards_done + 1)),
        "{out}"
    );
    let resumed: u64 =
        aspect_builds(&g.log("kill")).iter().skip(builds_before).map(|b| b["units"].as_u64().unwrap_or(0)).sum();
    let all =
        std::fs::read_to_string(d.wiring.ctx.cfg.root_dir(&d.root()).join("summaries.txt")).unwrap().lines().count();
    assert!(
        resumed as usize + before.done.len() <= all + 100,
        "only the rest was built: {resumed} + {}",
        before.done.len()
    );
    assert!((resumed as usize) < all - 150, "the committed shards were skipped ({resumed} of {all})");
    for l in &before.summaries {
        assert!(
            std::fs::read_to_string(d.wiring.ctx.cfg.root_dir(&d.root()).join("summaries.txt"))
                .unwrap()
                .contains(l.as_str())
        );
    }
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

/// P0 user build while a T2 shard runs: the shard is interrupted after the 5 s P0 wait, requeued, and the sync still
/// completes; the build reaches the engine thread through `DaemonHostIo` admission.
#[test]
fn user_build_preempts_a_t2_shard() {
    let g = generate("preempt", 400, &[]);
    g.view("directories:\n  .\nderive_targets_from_directories: true\n");
    // One slow shard (all 400 targets, 40 ms each ≈ 16 s), SIGINT ends it after 200 ms.
    let env = g.scenario("pre", serde_json::json!({"pacing": {"build_start_ms": 100, "build_chunk_targets": 1, "build_chunk_ms": 40}, "sigint": {"delay_ms": 200}}));
    let d = g.daemon(env, |_, _| {});
    let mut c = d.client();
    let job = sync(&mut c, &d.root(), false);
    let running = wait_until_event(&mut c, |e| matches!(e, Event::JobProgress { phase, .. } if phase == "shard"));
    assert!(running.is_some(), "the shard started");
    std::thread::sleep(Duration::from_millis(800));
    let t0 = Instant::now();
    let label = g
        .ndjson
        .lines()
        .next()
        .and_then(|l| l.split("\"name\":\"@@").nth(1))
        .and_then(|r| r.split('"').next())
        .unwrap();
    let build = c
        .call::<m::BuildStart>(&m::BuildStartParams {
            root: d.root(),
            patterns: vec![label.to_string()],
            stage_id: None,
            title: "Build".into(),
        })
        .unwrap();
    let (events_b, fin_b) = wait_job(&mut c, build, Duration::from_secs(60));
    let waited = t0.elapsed();
    let (ok_b, _) = finished(&fin_b);
    assert!(ok_b, "{}", output_text(&events_b));
    assert!(waited < Duration::from_secs(9), "P0 waits ≤ 5 s + interrupt behind a T2 shard ({waited:?})");
    assert!(waited >= Duration::from_secs(3), "the shard was preempted, not finished first ({waited:?})");
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(120));
    assert!(finished(&fin).0, "{}", output_text(&events));
    let builds = aspect_builds(&g.log("pre"));
    assert!(builds.len() >= 2, "the shard was requeued: {builds:?}");
    assert_eq!(builds[0]["exit"], 8, "first attempt interrupted");
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

fn hint(c: &mut Client, root: &str, files: &[String]) -> gd_proto::HintReply {
    c.call::<m::AnalysisHint>(&m::AnalysisHintParams {
        root: root.into(),
        files: files.to_vec(),
        reason: gd_proto::HintReason::Opened,
    })
    .unwrap()
}

/// A source file of a target in another package than `pkg` (from the index).
fn outside_file(g: &Gen, pkg: &str) -> (String, String) {
    for p in packages_of_ndjson(&g.ndjson, &g.ws.to_string_lossy()) {
        if p.pkg == pkg || p.pkg.starts_with(&format!("{pkg}/")) {
            continue;
        }
        for t in &p.targets {
            if t.flags.has(gd_index::TargetFlags::MANUAL) || t.flags.has(gd_index::TargetFlags::NO_IDE) {
                continue;
            }
            if let Some(src) = t.srcs.first() {
                return (src.clone(), format!("//{}:{}", p.pkg, t.name));
            }
        }
    }
    panic!("no source file outside {pkg}")
}

/// T3: `analysis.hint` per `analysisOnOpen` (auto → analysed; configuration-affecting `sync_flags` downgrade `auto`
/// to `ask`; off → nothing), `analysis.enable`, the model merge, the time from request to `AnalysisReady`.
#[test]
fn t3_on_demand_analysis_and_the_sync_flags_rule() {
    let g = generate("t3", 1_000, &[]);
    let first_pkg = g
        .ndjson
        .lines()
        .next()
        .and_then(|l| l.split("\"name\":\"@@//").nth(1))
        .and_then(|r| r.split(':').next())
        .unwrap()
        .to_string();
    g.view(&format!("directories:\n  {first_pkg}\nderive_targets_from_directories: true\n"));
    let env = g.scenario("t3", serde_json::json!({}));
    let d = g.daemon(env, |_, _| {});
    let root = d.root();
    let mut c = d.client_with(|o| o.settings.analysis_on_open = "auto".into());
    let job = sync(&mut c, &root, true);
    let (_, fin) = wait_job(&mut c, job, Duration::from_secs(60));
    assert!(finished(&fin).0);
    let (file, label) = outside_file(&g, &first_pkg);
    // Configuration-affecting sync flags: auto acts as ask.
    let mut bad = d.client_with(|o| {
        o.settings.analysis_on_open = "auto".into();
        o.settings.sync_flags = vec!["--define=x=1".into()];
    });
    let r = hint(&mut bad, &root, std::slice::from_ref(&file));
    assert!(r.queued.is_empty() && r.analysed.is_empty() && r.in_scope.is_empty(), "{r:?}");
    let note = wait_until_event(
        &mut bad,
        |e| matches!(e, Event::Notify { title, .. } if title == "This file is outside the synced scope"),
    );
    let Some(Event::Notify { body, actions, key, .. }) = note else { panic!("ask notification") };
    assert!(body.contains(gd_daemon::sync::flags::FLAGS_TEXT), "{body}");
    assert_eq!(actions[0].command, "enable-analysis");
    assert_eq!(actions[0].arg.as_deref(), Some(file.as_str()));
    assert!(key.unwrap().starts_with("analysis:"));
    // off: nothing.
    let mut off = d.client_with(|o| o.settings.analysis_on_open = "off".into());
    let r = hint(&mut off, &root, std::slice::from_ref(&file));
    assert!(r.queued.is_empty());
    // auto: queued and analysed (P0 batch after the 400 ms window).
    let t0 = Instant::now();
    let r = hint(&mut c, &root, std::slice::from_ref(&file));
    assert_eq!(r.queued, vec![file.clone()]);
    let ready = wait_until_event(&mut c, |e| matches!(e, Event::AnalysisReady { files, .. } if files.contains(&file)));
    let elapsed = t0.elapsed();
    assert!(ready.is_some(), "AnalysisReady for {file}");
    eprintln!("T3 (fake-bazel): hint → AnalysisReady {elapsed:?}");
    let done = wait_until_event(&mut c, |e| matches!(e, Event::JobFinished { kind: gd_proto::JobKind::Analysis, .. }));
    assert!(matches!(done, Some(Event::JobFinished { ok: true, .. })), "{done:?}");
    let snap = gd_daemon::sync::IndexAccess::snapshot(&*d.index).unwrap();
    assert!(snap.aspect(&label).unwrap().is_some(), "{label} analysed");
    let summaries = std::fs::read_to_string(d.wiring.ctx.cfg.root_dir(&root).join("summaries.txt")).unwrap();
    assert!(summaries.lines().any(|l| l == label || l == format!("@@{label}")), "the model includes the T3 target");
    // Now analysed: a second hint reports it and queues nothing.
    let r = hint(&mut c, &root, std::slice::from_ref(&file));
    assert_eq!(r.analysed, vec![file.clone()]);
    assert!(r.queued.is_empty());
    // analysis.enable (explicit command) for labels.
    let job = c
        .call::<m::AnalysisEnable>(&m::AnalysisEnableParams {
            root: root.clone(),
            files: vec![],
            labels: vec![label.clone()],
            deps: gd_proto::DepsMode::External,
        })
        .unwrap();
    let (_, fin) = wait_job(&mut c, job, Duration::from_secs(60));
    assert!(finished(&fin).0);
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

/// The other WP24b methods over a synced generated workspace: run configurations (top-k, paging, one target, JVM
/// debug patch), `scope.suggest`, `model.files`/`model.write`/IDE settings/`.gitignore`, `job.list`, `status`.
#[test]
fn run_configs_scope_suggest_and_model_methods() {
    let g = generate("rpc", 1_000, &[]);
    g.view("directories:\n  .\nderive_targets_from_directories: true\n");
    let env = g.scenario("rpc", serde_json::json!({}));
    let d = g.daemon(env, |_, _| {});
    let root = d.root();
    let mut c = d.client_with(|o| o.settings.max_run_configs = 50);
    let job = sync(&mut c, &root, true);
    let (_, fin) = wait_job(&mut c, job, Duration::from_secs(60));
    assert!(finished(&fin).0);
    // runconfigs.list: 3 ad-hoc + 50 per-target, paged.
    let p1 = c
        .call::<m::RunconfigsList>(&m::RunconfigsListParams {
            root: root.clone(),
            page: gd_proto::PageReq { cursor: None, limit: 20 },
        })
        .unwrap();
    assert_eq!(p1.total, Some(53));
    assert_eq!(p1.items.len(), 20);
    let mut all = p1.items.clone();
    let mut next = p1.next.clone();
    while let Some(cur) = next {
        let p = c
            .call::<m::RunconfigsList>(&m::RunconfigsListParams {
                root: root.clone(),
                page: gd_proto::PageReq { cursor: Some(cur), limit: 20 },
            })
            .unwrap();
        all.extend(p.items);
        next = p.next;
    }
    assert_eq!(all.len(), 53);
    assert!(all.iter().filter(|s| s.test).count() >= 20, "tests first (v2.1 sort key)");
    let bep_dir = d.state.join("runs").to_string_lossy().to_string();
    assert!(
        all.iter().filter(|s| !s.args.is_empty()).all(|s| s.args.iter().any(|a| a.contains(&bep_dir))),
        "BEP into runs_dir"
    );
    let one = all.iter().find(|s| s.test && !s.args.is_empty()).unwrap();
    let label = one.name.split_whitespace().last().unwrap().to_string();
    let spec = c
        .call::<m::RunconfigsForTarget>(&m::ForTargetParams {
            root: root.clone(),
            label: label.clone(),
            debug_port: None,
        })
        .unwrap();
    assert_eq!(&spec, one);
    // scope.suggest from an open file.
    let (file, _) = outside_file(&g, "-none-");
    let s = c
        .call::<m::ScopeSuggest>(&m::ScopeSuggestParams {
            root: root.clone(),
            from: gd_proto::ScopeFrom::OpenFiles { files: vec![file.clone()] },
        })
        .unwrap();
    let dir = gd_core::paths::parent(&file).unwrap();
    assert!(s.view_text.contains(&format!("  {dir}\n")), "{}", s.view_text);
    assert!(s.targets_estimate > 0 && s.closure_estimate >= s.targets_estimate, "{s:?}");
    // Model methods (the generated rules have no Java/Python model: nothing to write).
    let files = c.call::<m::ModelFiles>(&m::RootRef { root: root.clone() }).unwrap();
    assert!(files.is_empty(), "{files:?}");
    let job =
        c.call::<m::ModelWriteM>(&m::ModelWriteParams { root: root.clone(), files: vec![], force: false }).unwrap();
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(10));
    assert!(finished(&fin).0);
    assert!(notifies(&events).iter().any(|(t, _)| t == "No language-server files to write"));
    let preview = c.call::<m::ModelIdeSettingsPreview>(&m::RootRef { root: root.clone() }).unwrap();
    let rep = c.call::<m::ModelApplyIdeSettings>(&m::RootRef { root: root.clone() }).unwrap();
    assert_eq!(rep.written.is_empty(), preview.is_none());
    assert!(c.call::<m::ModelIdeSettingsPreview>(&m::RootRef { root: root.clone() }).unwrap().is_none(), "applied");
    let rep = c.call::<m::ModelAddGitignore>(&m::RootRef { root: root.clone() }).unwrap();
    assert_eq!(rep.written, vec![".gitignore".to_string()]);
    assert!(std::fs::read_to_string(g.ws.join(".gitignore")).unwrap().contains("/.bazelbsp/"));
    let rep = c.call::<m::ModelAddGitignore>(&m::RootRef { root: root.clone() }).unwrap();
    assert_eq!(rep.unchanged, vec![".gitignore".to_string()]);
    // A22: no Go in the generated workspace → "Configure Go" explains instead of writing.
    let err = c.call::<m::ModelConfigureGo>(&m::RootRef { root: root.clone() }).unwrap_err();
    assert!(err.to_string().contains("rules_go"), "{err}");
    assert!(!g.ws.join(".bazelbsp/gopackagesdriver.sh").exists());
    // run.bep_poll only below the runs directory.
    let bad = c.call::<m::RunBepPoll>(&m::BepPollParams { root: root.clone(), path: "/etc/passwd".into(), after: 0 });
    assert!(bad.is_err());
    let none = c
        .call::<m::RunBepPoll>(&m::BepPollParams { root: root.clone(), path: format!("{bep_dir}/x.json"), after: 0 })
        .unwrap();
    assert!(none.results.is_empty() && !none.finished);
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

/// Regression: a sync started right after the previous one's `JobFinished` is a new job (the root was released
/// only after the event, so the finished job's id came back and its waiter hung).
#[test]
fn back_to_back_syncs_get_new_jobs() {
    let g = generate("b2b", 200, &[]);
    g.view("directories:\n  .\nderive_targets_from_directories: true\n");
    let env = g.scenario("b2b", serde_json::json!({}));
    let d = g.daemon(env, |_, _| {});
    let mut c = d.client();
    let mut last = 0;
    for _ in 0..3 {
        let job = sync(&mut c, &d.root(), true);
        assert_ne!(job, last, "a new job");
        let (_, fin) = wait_job(&mut c, job, Duration::from_secs(60));
        assert!(finished(&fin).0);
        last = job;
    }
    // Two concurrent requests start one sync.
    let a = sync(&mut c, &d.root(), true);
    let b = sync(&mut c, &d.root(), true);
    assert_eq!(a, b);
    let (_, fin) = wait_job(&mut c, a, Duration::from_secs(60));
    assert!(finished(&fin).0);
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

/// `sync.start{Quick | Reindex}` are the indexer's: `unknown_method` without it, forwarded when wired.
#[test]
fn index_sync_modes_are_forwarded() {
    let g = generate("t1fw", 100, &[]);
    let env = g.scenario("t1fw", serde_json::json!({}));
    let d = g.daemon(env, |_, _| {});
    let mut c = d.client();
    let p = |mode| m::SyncStartParams { root: d.root(), mode, interactive: true };
    let r = c.call::<m::SyncStart>(&p(SyncMode::Quick));
    assert!(
        matches!(r, Err(gd_daemon::server::client::ClientError::Rpc(ref e)) if e.code == gd_proto::ErrorCode::UnknownMethod),
        "{r:?}"
    );
    d.wiring.set_t1(Arc::new(|_, p| match p.mode {
        SyncMode::Reindex { .. } => Ok(4242),
        _ => Ok(4241),
    }));
    assert_eq!(c.call::<m::SyncStart>(&p(SyncMode::Quick)).unwrap(), 4241);
    assert_eq!(c.call::<m::SyncStart>(&p(SyncMode::Reindex { scope: gd_proto::ReindexScope::All })).unwrap(), 4242);
    let r = c.call::<m::SyncStart>(&p(SyncMode::Patterns { patterns: vec!["--bad".into()] }));
    assert!(
        matches!(r, Err(gd_daemon::server::client::ClientError::Rpc(ref e)) if e.code == gd_proto::ErrorCode::BadParams),
        "{r:?}"
    );
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}

/// `job.cancel` of a T3 job interrupts its running aspect build (SIGINT), instead of letting it run to the end.
#[test]
fn cancelling_t3_interrupts_its_build() {
    let g = generate("t3cancel", 200, &[]);
    g.view("directories:\n  .\nderive_targets_from_directories: true\n");
    // Every built target takes 20 s; SIGINT ends the build after 100 ms.
    let env = g.scenario(
        "t3c",
        serde_json::json!({"pacing": {"build_start_ms": 50, "build_chunk_targets": 1, "build_chunk_ms": 20_000}, "sigint": {"delay_ms": 100}}),
    );
    let d = g.daemon(env, |_, _| {});
    let root = d.root();
    let mut c = d.client();
    let label = g
        .ndjson
        .lines()
        .next()
        .and_then(|l| l.split("\"name\":\"@@").nth(1))
        .and_then(|r| r.split('"').next())
        .unwrap()
        .to_string();
    let job = c
        .call::<m::AnalysisEnable>(&m::AnalysisEnableParams {
            root: root.clone(),
            files: vec![],
            labels: vec![label],
            deps: gd_proto::DepsMode::External,
        })
        .unwrap();
    let log = g.log("t3c");
    let started = wait_until(
        || {
            std::fs::read_to_string(&log).unwrap_or_default().lines().any(|l| {
                l.contains("\"command\":\"build\"") && l.contains("--aspects=") && !l.contains("\"event\":\"end\"")
            })
        },
        Duration::from_secs(30),
    );
    assert!(started, "the T3 aspect build started: {}", std::fs::read_to_string(&log).unwrap_or_default());
    let t0 = Instant::now();
    c.call::<m::JobCancel>(&m::JobRef { job }).unwrap();
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(30));
    let (ok, outcome) = finished(&fin);
    assert!(!ok && outcome == Outcome::Cancelled, "{outcome:?}\n{}", output_text(&events));
    assert!(t0.elapsed() < Duration::from_secs(5), "cancelled while Bazel ran ({:?})", t0.elapsed());
    let builds = aspect_builds(&log);
    assert_eq!(builds.len(), 1, "{builds:?}");
    assert_eq!(builds[0]["exit"], 8, "interrupted, not finished");
    d.stop();
    let _ = std::fs::remove_dir_all(&g.dir);
}
