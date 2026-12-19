//! The engine thread (user builds through `DaemonHostIo`) and the model-file ownership ledger across modes (E-15).

use crate::support::*;
use gd_engine::persist::Meta;
use gd_engine::{Effect, Engine, Request, Settings};
use gd_hostio_std::{EnvMode, StdHostIo, StdLimits};
use gd_proto::methods::{self as m};
use gd_proto::{Event, EventFrame};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A comparable trace: `[gleisdreieck]` log lines (durations cut), the final diagnostics per set, notifications,
/// job end.
#[derive(Debug, PartialEq, Default)]
struct Trace {
    log: Vec<String>,
    diags: Vec<gd_proto::FileDiags>,
    notify: Vec<(String, String)>,
    ok: Option<bool>,
}

fn log_line(text: &str, n: &Norm) -> Vec<String> {
    text.lines()
        .filter(|l| l.starts_with("[gleisdreieck]"))
        .map(|l| {
            let l = n.apply(l);
            match l.find(" after ") {
                Some(i) => format!("{} after <T>", l.get(..i).unwrap()),
                None => l,
            }
        })
        .collect()
}

fn norm_diags(f: gd_proto::FileDiags, n: &Norm) -> gd_proto::FileDiags {
    serde_json::from_str(&n.apply(&serde_json::to_string(&f).unwrap())).unwrap()
}

fn sorted(mut files: Vec<gd_proto::FileDiags>) -> Vec<gd_proto::FileDiags> {
    files.sort_by(|a, b| a.path.cmp(&b.path));
    for f in &mut files {
        f.diags.sort_by(|a, b| (a.line, a.column, &a.message).cmp(&(b.line, b.column, &b.message)));
    }
    files
}

fn v21_build(ws: &Path, state: &Path, env: &[(String, String)], patterns: &[&str]) -> Trace {
    let mut io = StdHostIo::with_limits(state, StdLimits::host()).unwrap();
    io.set_program("bazel", &fake_bazel().to_string_lossy());
    let mut vars: Vec<(String, String)> = std::env::vars().collect();
    vars.extend(env.iter().cloned());
    io.set_env(EnvMode::Clean(vars));
    let root = ws.to_string_lossy().to_string();
    let s = Settings { sync_on_open: "never".into(), ..Settings::default() };
    let mut engine = Engine::new();
    let _ = engine.open_project(&mut io, &root, &s);
    let req = Request::Build { patterns: patterns.iter().map(|p| p.to_string()).collect(), title: "Build".into() };
    let (_, t) = engine.submit(&mut io, &root, &s, req).unwrap();
    let mut effects = t.effects;
    let mut next = t.next_tick_ms;
    let end = Instant::now() + Duration::from_secs(60);
    while (next.is_some() || engine.busy(&root)) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(u64::from(next.unwrap_or(50).min(50))));
        let t = engine.tick(&mut io, &root, &s);
        effects.extend(t.effects);
        next = t.next_tick_ms;
    }
    let n = Norm::default()
        .path(&root, "$WORKSPACE")
        .path(&state.join("data").to_string_lossy(), "$DATA")
        .literal(&gd_engine::persist::root_hash(&root), "<h>");
    let mut tr = Trace::default();
    for e in effects {
        match e {
            Effect::Output { text, .. } => tr.log.extend(log_line(&text, &n)),
            Effect::Diagnostics { set: gd_engine::DiagSet::Build, files, replace, .. } => {
                let w: Vec<gd_proto::FileDiags> = files
                    .into_iter()
                    .map(|f| {
                        norm_diags(
                            gd_proto::FileDiags { path: f.path, diags: f.diags.into_iter().map(Into::into).collect() },
                            &n,
                        )
                    })
                    .collect();
                if replace {
                    tr.diags = w;
                } else {
                    tr.diags.extend(w);
                }
            }
            Effect::Notify { title, body, .. } => {
                tr.notify.push((title, n.apply(body.lines().next().unwrap_or_default())))
            }
            Effect::JobFinished { ok, .. } => tr.ok = Some(ok),
            _ => {}
        }
    }
    tr.diags = sorted(tr.diags);
    io.shutdown();
    tr
}

fn daemon_trace(events: &[EventFrame], ws: &str, state: &str) -> Trace {
    let n =
        Norm::default().path(ws, "$WORKSPACE").path(state, "$DATA").literal(&gd_engine::persist::root_hash(ws), "<h>");
    let mut tr = Trace::default();
    for f in events {
        match &f.ev {
            Event::Output { text, .. } => tr.log.extend(log_line(text, &n)),
            Event::Diagnostics { set: gd_proto::DiagSet::Build, files, replace, part, .. } => {
                let w: Vec<gd_proto::FileDiags> = files.iter().map(|x| norm_diags(x.clone(), &n)).collect();
                if *replace && *part == 0 {
                    tr.diags = w;
                } else {
                    tr.diags.extend(w);
                }
            }
            Event::Notify { title, body, .. } => {
                tr.notify.push((title.clone(), n.apply(body.lines().next().unwrap_or_default())))
            }
            Event::JobFinished { ok, .. } => tr.ok = Some(*ok),
            _ => {}
        }
    }
    tr.diags = sorted(tr.diags);
    tr
}

/// A v2.1 build (the e2e `build` scenario of ws-multilang, recorded with Bazel 8.2.0) replayed through the daemon's
/// engine thread gives the same effect sequence — log lines, compiler diagnostics, notifications, job end — as the
/// v2.1 engine on gd-cli's host, as events.
#[test]
fn engine_thread_replays_a_v21_build_identically() {
    let dir = scratch("eng");
    let fixture = repo().join("fixtures/ws-multilang");
    let patterns = ["//broken:java", "//broken:kotlin", "//broken:cpp", "//broken:go"];
    let ws_a = dir.join("a/ws-multilang");
    copy_dir(&fixture, &ws_a, &["expected"]);
    // The recorded e2e build of the broken targets (stage 1, exit 1 with compiler errors).
    let rec = repo().join("fixtures/recorded/bazel-8.2.0/ws-multilang/transcripts");
    let build_scenario = || {
        serde_json::json!({
            "version": "8.2.0",
            "time_scale": 0,
            "replay": {
                "files": [rec.join("01-info.json").to_string_lossy(), rec.join("12-build.json").to_string_lossy()],
                "derive_action_stderr": true
            }
        })
    };
    let mut sa = build_scenario();
    sa["output_user_root"] = dir.join("a/out").to_string_lossy().to_string().into();
    let scen_a = write_scenario(&dir.join("a"), "replay", sa);
    let state_a = dir.join("a/state");
    let reference = v21_build(&ws_a, &state_a, &scenario_env(&scen_a, &dir.join("a/fake.log")), &patterns);
    assert_eq!(
        reference.ok,
        Some(false),
        "the broken targets fail: {reference:#?}\n{}",
        std::fs::read_to_string(dir.join("a/fake.log")).unwrap_or_default()
    );
    assert!(reference.diags.len() >= 3, "{reference:?}");
    let ws_b = dir.join("b/ws-multilang");
    copy_dir(&fixture, &ws_b, &["expected"]);
    let scen_b = write_scenario(&dir.join("b"), "replay", build_scenario());
    let state_b = dir.join("b/state");
    let store = build_store(&state_b.join("index"), Vec::new());
    let index = Arc::new(gd_daemon::sync::LocalIndex::new(store, None));
    let d = Daemon::start(
        &dir.join("b"),
        &ws_b,
        &state_b,
        scenario_env(&scen_b, &dir.join("b/fake.log")),
        index,
        |_, _| {},
    );
    let mut c = d.client();
    let job = c
        .call::<m::BuildStart>(&m::BuildStartParams {
            root: d.root(),
            patterns: patterns.iter().map(|p| p.to_string()).collect(),
            stage_id: None,
            title: "Build".into(),
        })
        .unwrap();
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(60));
    assert!(fin.is_some(), "{}", output_text(&events));
    // The engine's data files live in the daemon's state dir (`<state>/data`).
    let got = daemon_trace(&events, &d.root(), &state_b.join("data").to_string_lossy());
    let reference_norm = reference;
    assert_eq!(got.ok, reference_norm.ok);
    assert_eq!(got.diags, reference_norm.diags, "build diagnostics");
    assert_eq!(got.notify, reference_norm.notify, "notifications");
    assert_eq!(got.log, reference_norm.log, "log lines");
    // job.output keeps the job's text; job.list no longer shows it.
    let out = c.call::<m::JobOutput>(&m::JobOutputParams { job, after: 0, max_bytes: 0 }).unwrap();
    assert!(out.text.contains("[gleisdreieck] $ bazel build"), "{}", out.text);
    assert!(out.eof);
    let jobs = c.call::<m::JobList>(&m::JobListParams { root: None }).unwrap();
    assert!(jobs.iter().all(|j| j.job != job));
    // diagnostics.get pages the build set.
    let page = c
        .call::<m::DiagnosticsGet>(&m::DiagnosticsGetParams {
            root: d.root(),
            set: gd_proto::DiagSet::Build,
            page: gd_proto::PageReq { cursor: None, limit: 2 },
        })
        .unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.total, Some(got.diags.len() as u64));
    assert_eq!(page.next.as_deref(), Some("2"));
    d.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// `build.stage` + `build.start{stage_id}`, `bazel.command` policy, untrusted roots.
#[test]
fn staged_builds_command_policy_and_consent() {
    let dir = scratch("stage");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("MODULE.bazel"), "module(name = \"w\")\n").unwrap();
    let scen = write_scenario(&dir, "s", serde_json::json!({}));
    let state = dir.join("state");
    let store = build_store(&state.join("index"), Vec::new());
    let index = Arc::new(gd_daemon::sync::LocalIndex::new(store, None));
    let d = Daemon::start(
        &dir,
        &ws.canonicalize().unwrap(),
        &state,
        scenario_env(&scen, &dir.join("fake.log")),
        index,
        |_, _| {},
    );
    let mut c = d.client();
    for chunk in [vec!["//a:1".to_string(), "//a:2".into()], vec!["//b/...".to_string()]] {
        c.call::<m::BuildStage>(&m::BuildStageParams { stage_id: 7, patterns: chunk }).unwrap();
    }
    let job = c
        .call::<m::BuildStart>(&m::BuildStartParams {
            root: d.root(),
            patterns: vec![],
            stage_id: Some(7),
            title: "Staged".into(),
        })
        .unwrap();
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(30));
    assert!(fin.is_some(), "{}", output_text(&events));
    let log = fake_log(&dir.join("fake.log"));
    let build = log.iter().find(|(cmd, _)| cmd == "build").expect("build ran");
    let file = build.1.iter().find_map(|a| a.strip_prefix("--target_pattern_file=")).expect("pattern file");
    let text = std::fs::read_to_string(file).unwrap();
    for p in ["//a:1", "//a:2", "//b/..."] {
        assert!(text.lines().any(|l| l == p), "{p} in {text}");
    }
    // A stage is consumed by its build.
    let e = c.call::<m::BuildStart>(&m::BuildStartParams {
        root: d.root(),
        patterns: vec![],
        stage_id: Some(7),
        title: String::new(),
    });
    assert!(
        matches!(e, Err(gd_daemon::server::client::ClientError::Rpc(ref r)) if r.code == gd_proto::ErrorCode::BadParams),
        "{e:?}"
    );
    // At most 8 open stages per session (a buggy client cannot park unbounded patterns for the stage TTL).
    for id in 100..108 {
        c.call::<m::BuildStage>(&m::BuildStageParams { stage_id: id, patterns: vec!["//a:1".into()] }).unwrap();
    }
    let e = c.call::<m::BuildStage>(&m::BuildStageParams { stage_id: 108, patterns: vec!["//a:1".into()] });
    assert!(
        matches!(e, Err(gd_daemon::server::client::ClientError::Rpc(ref r)) if r.code == gd_proto::ErrorCode::BadParams),
        "{e:?}"
    );
    c.call::<m::BuildStage>(&m::BuildStageParams { stage_id: 100, patterns: vec!["//a:2".into()] })
        .expect("an open stage still grows");
    // bazel.command: the §8.4 policy.
    for bad in [vec!["clean", "--expunge"], vec!["shell"], vec!["build", "--output_base=/etc"]] {
        let r = c.call::<m::BazelCommand>(&m::BazelCommandParams {
            root: d.root(),
            args: bad.iter().map(|s| s.to_string()).collect(),
            title: String::new(),
            channel: gd_proto::Channel::Bazel,
            diagnostics: false,
        });
        assert!(r.is_err(), "{bad:?} must be refused");
    }
    let job = c
        .call::<m::BazelCommand>(&m::BazelCommandParams {
            root: d.root(),
            args: vec!["version".into()],
            title: "bazel version".into(),
            channel: gd_proto::Channel::Bazel,
            diagnostics: false,
        })
        .unwrap();
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(30));
    assert!(matches!(fin, Some(Event::JobFinished { ok: true, .. })), "{}", output_text(&events));
    assert!(output_text(&events).contains("Build label"), "the command's output reaches the session");
    // Untrusted / no grant.
    let mut u = d.client_with(|o| o.trusted = false);
    let r = u.call::<m::BuildStart>(&m::BuildStartParams {
        root: d.root(),
        patterns: vec!["//a:1".into()],
        stage_id: None,
        title: String::new(),
    });
    assert!(
        matches!(r, Err(gd_daemon::server::client::ClientError::Rpc(ref e)) if e.code == gd_proto::ErrorCode::Untrusted),
        "{r:?}"
    );
    let mut g = d.client_with(|o| o.grants.bazel = false);
    let r = g.call::<m::SyncStart>(&m::SyncStartParams {
        root: d.root(),
        mode: gd_proto::SyncMode::Full { build: false },
        interactive: true,
    });
    assert!(
        matches!(r, Err(gd_daemon::server::client::ClientError::Rpc(ref e)) if e.code == gd_proto::ErrorCode::Denied),
        "{r:?}"
    );
    d.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

fn daemon_sync(dir: &Path, ws: &Path, written: std::collections::BTreeMap<String, u64>) -> Vec<EventFrame> {
    let rec = repo().join("fixtures/recorded/bazel-8.2.0/ws-multilang");
    let ndjson = std::fs::read_to_string(rec.join("query.ndjson")).unwrap();
    let state = dir.join("state");
    let _ = std::fs::remove_dir_all(&state);
    let store = build_store(&state.join("index"), packages_of_ndjson(&ndjson, &ws.to_string_lossy()));
    let index = Arc::new(gd_daemon::sync::LocalIndex::new(store, None));
    let scen = write_scenario(dir, "replay", replay_scenario("8.2.0", "ws-multilang"));
    let d = Daemon::start(dir, ws, &state, scenario_env(&scen, &dir.join("fake.log")), index, |_, _| {});
    let mut c = d.client_with(|o| o.written = written);
    let job = c
        .call::<m::SyncStart>(&m::SyncStartParams {
            root: d.root(),
            mode: gd_proto::SyncMode::Full { build: false },
            interactive: true,
        })
        .unwrap();
    let (events, fin) = wait_job(&mut c, job, Duration::from_secs(120));
    assert!(matches!(fin, Some(Event::JobFinished { ok: true, .. })), "{}", output_text(&events));
    d.stop();
    events
}

fn v21_sync(ws: &Path, state: &Path, written: &std::collections::BTreeMap<String, u64>) -> Vec<Effect> {
    let dir = state.parent().unwrap();
    let mut s = replay_scenario("8.2.0", "ws-multilang");
    s["output_user_root"] = dir.join("out-v21").to_string_lossy().to_string().into();
    let scen = write_scenario(dir, "replay-v21", s);
    let mut io = StdHostIo::with_limits(state, StdLimits::host()).unwrap();
    io.set_program("bazel", &fake_bazel().to_string_lossy());
    let mut vars: Vec<(String, String)> = std::env::vars().collect();
    vars.extend(scenario_env(&scen, &dir.join("fake-v21.log")));
    io.set_env(EnvMode::Clean(vars));
    let root = ws.to_string_lossy().to_string();
    // The plugin's `meta.written` as `ModelWritten` left it (E-15).
    let mut meta = Meta::new(&root);
    for (p, h) in written {
        meta.written.insert(p.clone(), format!("{h:016x}"));
    }
    meta.save(&mut io).unwrap();
    let st = Settings::default();
    let mut engine = Engine::new();
    let _ = engine.open_project(&mut io, &root, &st);
    let (_, t) = engine.submit(&mut io, &root, &st, Request::Sync { build: false }).unwrap();
    let mut effects = t.effects;
    let mut next = t.next_tick_ms;
    let end = Instant::now() + Duration::from_secs(120);
    while (next.is_some() || engine.busy(&root)) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(u64::from(next.unwrap_or(50).min(50))));
        let t = engine.tick(&mut io, &root, &st);
        effects.extend(t.effects);
        next = t.next_tick_ms;
    }
    io.shutdown();
    effects
}

const NOT_UPDATED: &str = "Language-server files were not updated";

/// E-15 forward: a file the in-IDE fallback wrote (its hash in `RootOpen.written`) is rewritten by the daemon after
/// the switch; without that record the same file is the user's and is left alone.
#[test]
fn fallback_written_model_file_is_rewritten_by_the_daemon() {
    let dir = scratch("led-f");
    let fixture = repo().join("fixtures/ws-multilang");
    let stale = "{\n  \"include\": [\"written-by-the-fallback\"]\n}\n";
    // Control: not in the ledger → user-owned.
    let ws = dir.join("c/ws-multilang");
    copy_dir(&fixture, &ws, &["expected"]);
    std::fs::write(ws.join("pyrightconfig.json"), stale).unwrap();
    let events = daemon_sync(&dir.join("c"), &ws, Default::default());
    assert_eq!(std::fs::read_to_string(ws.join("pyrightconfig.json")).unwrap(), stale);
    assert!(events.iter().any(|f| matches!(&f.ev, Event::Notify { title, .. } if title == NOT_UPDATED)));
    // The fallback's record → ours → rewritten, reported with its hash.
    let ws = dir.join("w/ws-multilang");
    copy_dir(&fixture, &ws, &["expected"]);
    std::fs::write(ws.join("pyrightconfig.json"), stale).unwrap();
    let written =
        std::collections::BTreeMap::from([("pyrightconfig.json".to_string(), gd_core::fnv1a64(stale.as_bytes()))]);
    let events = daemon_sync(&dir.join("w"), &ws, written);
    let now = std::fs::read_to_string(ws.join("pyrightconfig.json")).unwrap();
    assert_ne!(now, stale, "rewritten");
    assert!(!events.iter().any(|f| matches!(&f.ev, Event::Notify { title, .. } if title == NOT_UPDATED)));
    let reported: Vec<(String, u64)> = events
        .iter()
        .filter_map(|f| match &f.ev {
            Event::ModelWritten { files } => Some(files.iter().map(|w| (w.path.clone(), w.hash)).collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(reported.contains(&("pyrightconfig.json".to_string(), gd_core::fnv1a64(now.as_bytes()))), "{reported:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// E-15 reverse: files the daemon wrote (reported by `ModelWritten`, recorded by the plugin in `meta.written`, and in
/// the shared `.bazelbsp/model-files.json`) are rewritten by the in-IDE fallback after a Daemon → Fallback switch;
/// without any record the fallback leaves them.
#[test]
fn daemon_written_model_file_is_rewritten_by_the_fallback() {
    let dir = scratch("led-r");
    let fixture = repo().join("fixtures/ws-multilang");
    let ws = dir.join("ws-multilang");
    copy_dir(&fixture, &ws, &["expected"]);
    // The daemon syncs with a narrower view (go/ excluded too): its pyrightconfig.json differs from the full view's.
    let full_view = std::fs::read_to_string(ws.join(".bazelproject")).unwrap();
    std::fs::write(ws.join(".bazelproject"), full_view.replace("  -broken\n", "  -broken\n  -go\n")).unwrap();
    let events = daemon_sync(&dir, &ws, Default::default());
    let daemon_text = std::fs::read_to_string(ws.join("pyrightconfig.json")).unwrap();
    let written: std::collections::BTreeMap<String, u64> = events
        .iter()
        .filter_map(|f| match &f.ev {
            Event::ModelWritten { files } => Some(files.iter().map(|w| (w.path.clone(), w.hash)).collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(written.get("pyrightconfig.json"), Some(&gd_core::fnv1a64(daemon_text.as_bytes())));
    std::fs::write(ws.join(".bazelproject"), &full_view).unwrap();
    // Control: no record anywhere (neither the plugin's nor the shared `.bazelbsp/model-files.json`) → user-owned.
    let shared = ws.join(gd_model_writers::ledger::FILE);
    let saved = std::fs::read_to_string(&shared).expect("the daemon wrote the shared ledger");
    assert_eq!(
        gd_model_writers::ledger::parse(&saved).get("pyrightconfig.json"),
        Some(&gd_core::fnv1a64(daemon_text.as_bytes()))
    );
    std::fs::remove_file(&shared).unwrap();
    let effects = v21_sync(&ws, &dir.join("v21-a"), &Default::default());
    assert_eq!(std::fs::read_to_string(ws.join("pyrightconfig.json")).unwrap(), daemon_text);
    assert!(effects.iter().any(|e| matches!(e, Effect::Notify { title, .. } if title == NOT_UPDATED)));
    // Review of 0.2.1: the shared ledger alone (the plugin's record never arrived, or its storage is fresh) → ours →
    // rewritten for the full view.
    std::fs::write(&shared, &saved).unwrap();
    let effects = v21_sync(&ws, &dir.join("v21-b"), &Default::default());
    let after = std::fs::read_to_string(ws.join("pyrightconfig.json")).unwrap();
    assert_ne!(after, daemon_text, "the fallback rewrote the daemon's file");
    assert!(!effects.iter().any(|e| matches!(e, Effect::Notify { title, .. } if title == NOT_UPDATED)));
    // With the plugin's record as well: the same.
    std::fs::write(ws.join("pyrightconfig.json"), &daemon_text).unwrap();
    std::fs::write(&shared, &saved).unwrap();
    let effects = v21_sync(&ws, &dir.join("v21-c"), &written);
    assert_eq!(std::fs::read_to_string(ws.join("pyrightconfig.json")).unwrap(), after);
    assert!(!effects.iter().any(|e| matches!(e, Effect::Notify { title, .. } if title == NOT_UPDATED)));
    let _ = std::fs::remove_dir_all(&dir);
}
