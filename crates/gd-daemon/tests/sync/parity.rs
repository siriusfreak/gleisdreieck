//! Parity with v2.1 (§11.2): `fake-bazel` replaying `fixtures/recorded/bazel-{7.5.0,8.2.0,9.3.3}`, the daemon's T2
//! produces the same `ProjectModel`, model files and sync diagnostics as the v2.1 engine (gd-cli's code path) on the
//! same replay, and — for 8.2.0, the version the goldens were recorded with — as the checked-in e2e goldens.

use crate::support::*;
use gd_engine::persist::Meta;
use gd_engine::{DiagSet, Effect, Engine, HostIo, Settings};
use gd_hostio_std::{EnvMode, StdHostIo, StdLimits};
use gd_proto::Event;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What a sync produced, normalised (`$WORKSPACE`, `$OUTPUT_BASE`, `$EXEC_ROOT`).
#[derive(Debug, Default)]
struct Result {
    ok: bool,
    model: serde_json::Value,
    files: BTreeMap<String, String>,
    diags: serde_json::Value,
    /// Error notifications (titles).
    errors: Vec<String>,
}

const MODEL_FILES: [&str; 4] = [".project", ".classpath", ".settings/org.eclipse.jdt.core.prefs", "pyrightconfig.json"];

fn read_files(ws: &Path, n: &Norm) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for f in MODEL_FILES {
        if let Ok(t) = std::fs::read_to_string(ws.join(f)) {
            out.insert(f.to_string(), n.apply(&t));
        }
    }
    out
}

fn norm_json(v: &serde_json::Value, n: &Norm) -> serde_json::Value {
    serde_json::from_str(&n.apply(&serde_json::to_string(v).unwrap())).unwrap()
}

fn sorted_diags(mut files: Vec<gd_proto::FileDiags>) -> Vec<gd_proto::FileDiags> {
    files.sort_by(|a, b| a.path.cmp(&b.path));
    for f in &mut files {
        f.diags.sort_by(|a, b| (a.line, a.column, &a.message).cmp(&(b.line, b.column, &b.message)));
    }
    files
}

/// The v2.1 engine (gd-cli's path: `open_project` = quick + full sync) on `ws` against fake-bazel.
fn v21(ws: &Path, state: &Path, env: &[(String, String)]) -> Result {
    let mut io = StdHostIo::with_limits(state, StdLimits::host()).unwrap();
    io.set_program("bazel", &fake_bazel().to_string_lossy());
    let mut vars: Vec<(String, String)> = std::env::vars().collect();
    vars.extend(env.iter().cloned());
    io.set_env(EnvMode::Clean(vars));
    let root = ws.to_string_lossy().to_string();
    let s = Settings::default();
    let mut engine = Engine::new();
    let t = engine.open_project(&mut io, &root, &s);
    let mut effects = t.effects;
    let mut next = t.next_tick_ms;
    let end = Instant::now() + Duration::from_secs(120);
    while (next.is_some() || engine.busy(&root)) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(u64::from(next.unwrap_or(50).min(50))));
        let t = engine.tick(&mut io, &root, &s);
        effects.extend(t.effects);
        next = t.next_tick_ms;
    }
    let finished: Vec<(gd_engine::JobKind, bool)> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::JobFinished { kind, ok, .. } => Some((*kind, *ok)),
            _ => None,
        })
        .collect();
    let ok = finished.iter().any(|(k, ok)| *k == gd_engine::JobKind::Sync && *ok);
    let errors: Vec<String> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Notify { level: gd_engine::Level::Error, title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect();
    let info = engine.project(&root).unwrap().info.clone().unwrap();
    let n = Norm::default()
        .path(&info.execution_root, "$EXEC_ROOT")
        .path(&info.output_base, "$OUTPUT_BASE")
        .path(&root, "$WORKSPACE");
    let model = match Meta::load(&mut io, &root).filter(|m| m.claims_snapshot()) {
        Some(meta) => {
            let shard0 = io.read_data(&meta.snap_name(0)).unwrap().unwrap();
            let v: serde_json::Value = serde_json::from_str(&shard0).unwrap();
            norm_json(&v["header"]["model"], &n)
        }
        None => serde_json::Value::Null,
    };
    // The sync job's last Sync diagnostics.
    let mut diags = None;
    for e in &effects {
        if let Effect::Diagnostics { set: DiagSet::Sync, files, replace: true, .. } = e {
            diags = Some(files.clone());
        }
    }
    let diags: Vec<gd_proto::FileDiags> = diags
        .unwrap_or_default()
        .into_iter()
        .map(|f| gd_proto::FileDiags { path: f.path, diags: f.diags.into_iter().map(Into::into).collect() })
        .collect();
    let diags = norm_json(&serde_json::to_value(sorted_diags(diags)).unwrap(), &n);
    io.shutdown();
    Result { ok, model, files: read_files(ws, &n), diags, errors }
}

/// The daemon's T2 on `ws`.
fn daemon(dir: &Path, ws: &Path, env: Vec<(String, String)>, ndjson: &str) -> (Result, String) {
    let state = dir.join("state");
    let packages = packages_of_ndjson(ndjson, &ws.to_string_lossy());
    let store = build_store(&state.join("index"), packages);
    let index = Arc::new(gd_daemon::sync::LocalIndex::new(store, None));
    let d = Daemon::start(dir, ws, &state, env, index, |_, _| {});
    let mut c = d.client();
    let job = c
        .call::<gd_proto::methods::SyncStart>(&gd_proto::methods::SyncStartParams {
            root: d.root(),
            mode: gd_proto::SyncMode::Full { build: false },
            interactive: true,
        })
        .unwrap();
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(120));
    let log = output_text(&events);
    let ok = match &fin {
        Some(Event::JobFinished { ok, .. }) => *ok,
        other => panic!("daemon sync did not finish: {other:?}\n{log}"),
    };
    let errors: Vec<String> = events
        .iter()
        .filter_map(|f| match &f.ev {
            Event::Notify { level: gd_proto::Level::Error, title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect();
    let p = d.wiring.ctx.with_root(&d.root(), |e| e.prepared.clone()).unwrap();
    let n = Norm::default()
        .path(&p.info.execution_root, "$EXEC_ROOT")
        .path(&p.info.output_base, "$OUTPUT_BASE")
        .path(&d.root(), "$WORKSPACE");
    let model = match gd_daemon::sync::model::load(&d.wiring.ctx.cfg.root_dir(&d.root())) {
        Some(saved) => norm_json(&serde_json::to_value(&saved.model).unwrap(), &n),
        None => serde_json::Value::Null,
    };
    let diags = norm_json(&serde_json::to_value(sorted_diags(sync_diags(&events).unwrap_or_default())).unwrap(), &n);
    // ModelWritten matches what is on disk (E-15 ledger).
    for f in &events {
        if let Event::ModelWritten { files } = &f.ev {
            for w in files {
                let text = std::fs::read_to_string(ws.join(&w.path)).unwrap();
                assert_eq!(gd_core::fnv1a64(text.as_bytes()), w.hash, "{}", w.path);
            }
        }
    }
    let files = read_files(ws, &n);
    d.stop();
    (Result { ok, model, files, diags, errors }, log)
}

fn parity(version: &str, ws_name: &str, expect_ok: bool) {
    let dir = scratch(&format!("par{}", version.get(..1).unwrap()));
    let fixture = repo().join("fixtures").join(ws_name);
    let rec = repo().join(format!("fixtures/recorded/bazel-{version}/{ws_name}"));
    let ndjson = std::fs::read_to_string(rec.join("query.ndjson")).unwrap();
    // Reference: v2.1 engine.
    let ws_a = dir.join("a").join(ws_name);
    copy_dir(&fixture, &ws_a, &["expected"]);
    let mut sa = replay_scenario(version, ws_name);
    sa["output_user_root"] = dir.join("a/out").to_string_lossy().to_string().into();
    let scen_a = write_scenario(&dir.join("a"), "replay", sa);
    let env_a = scenario_env(&scen_a, &dir.join("a/fake.log"));
    let reference = v21(&ws_a, &dir.join("a/state"), &env_a);
    // Daemon.
    let ws_b = dir.join("b").join(ws_name);
    copy_dir(&fixture, &ws_b, &["expected"]);
    let sb = replay_scenario(version, ws_name);
    let scen_b = write_scenario(&dir.join("b"), "replay", sb);
    let env_b = scenario_env(&scen_b, &dir.join("b/fake.log"));
    let (got, log) = daemon(&dir.join("b"), &ws_b, env_b, &ndjson);
    assert_eq!(reference.ok, expect_ok, "v2.1 reference outcome ({version} {ws_name})");
    assert_eq!(got.ok, reference.ok, "daemon outcome differs ({version} {ws_name})\n{log}");
    assert_eq!(got.errors, reference.errors, "error notifications differ ({version} {ws_name})");
    assert_eq!(got.model, reference.model, "ProjectModel differs ({version} {ws_name})\n{log}");
    assert_eq!(got.files, reference.files, "model files differ ({version} {ws_name})");
    assert_eq!(got.diags, reference.diags, "sync diagnostics differ ({version} {ws_name})");
    if version == "8.2.0" {
        // The checked-in v2.1 e2e goldens (recorded with real Bazel 8.2.0).
        let exp = fixture.join("expected/outputBase");
        let snap: serde_json::Value =
            serde_json::from_slice(&std::fs::read(exp.join("snapshot.json")).unwrap()).unwrap();
        let golden_model = snap.as_array().unwrap().iter().find_map(|s| s.get("header")).unwrap()["model"].clone();
        assert_eq!(got.model, golden_model, "ProjectModel differs from the e2e golden ({ws_name})");
        for f in MODEL_FILES {
            // 0.2.2: files that list jars contain only jars that exist; the replay has no Bazel outputs, so they are
            // compared with the v2.1 engine above and with the goldens by scripts/e2e.sh (real Bazel).
            if f == ".classpath" {
                continue;
            }
            let g = std::fs::read_to_string(exp.join("files").join(format!("{f}.golden"))).ok();
            assert_eq!(got.files.get(f).cloned(), g, "{f} differs from the e2e golden ({ws_name})");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_8_2_0_ws_minimal() {
    parity("8.2.0", "ws-minimal", true);
}

#[test]
fn parity_8_2_0_ws_multilang() {
    parity("8.2.0", "ws-multilang", true);
}

#[test]
fn parity_7_5_0_ws_minimal() {
    parity("7.5.0", "ws-minimal", true);
}

#[test]
fn parity_7_5_0_ws_multilang() {
    parity("7.5.0", "ws-multilang", true);
}

#[test]
fn parity_9_3_3_ws_minimal() {
    parity("9.3.3", "ws-minimal", true);
}

/// The recorded 9.3.3 sync build of ws-multilang fails (rules_go uses `CcInfo`, removed in Bazel 9): both
/// orchestrations must fail the same way and keep nothing.
#[test]
fn parity_9_3_3_ws_multilang() {
    parity("9.3.3", "ws-multilang", false);
}
