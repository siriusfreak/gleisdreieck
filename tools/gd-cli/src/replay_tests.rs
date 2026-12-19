//! Replays the committed stage-2 recordings (`fixtures/recorded/bazel-<ver>/<ws>/stage2/`, written by `gd-cli record`)
//! through `FakeIo` + the engine and checks that the engine reproduces the recorded session: every transcript is
//! used, no spawn goes unmatched, and the effects (e2e golden form) equal the recorded `effects.jsonl`. This ties the
//! live behaviour seen by `gd-cli` to the deterministic engine tests: when the engine's argv or effects change, the
//! replay fails until the recording is refreshed with `gd-cli record`.

use crate::normalise::Normaliser;
use crate::sync::golden_effects;
use gd_engine::fake::{FAKE_DATA, FAKE_EXEC_ROOT, FAKE_OUTPUT_BASE, FAKE_WORKSPACE, FakeIo};
use gd_engine::{Effect, Engine, Request, Settings};
use std::path::{Path, PathBuf};

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// Adds the workspace sources below `root` (as `gd-cli record` copied them).
fn add_tree(io: &mut FakeIo, root: &str, base: &Path, dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let top = p.parent() == Some(base);
        if name.starts_with("bazel-")
            || name == ".git"
            || (top && matches!(name.as_str(), ".bazelbsp" | ".e2e.bazelrc" | "expected"))
        {
            continue;
        }
        if p.is_dir() {
            add_tree(io, root, base, &p);
        } else if let Ok(text) = std::fs::read_to_string(&p) {
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            io.add_project_file(root, &rel, &text);
        }
    }
}

fn fake_normaliser() -> Normaliser {
    let mut n = Normaliser::new();
    n.path(FAKE_DATA, "$DATA")
        .path(FAKE_EXEC_ROOT, "$EXEC_ROOT")
        .path(FAKE_OUTPUT_BASE, "$OUTPUT_BASE")
        .path(FAKE_WORKSPACE, "$WORKSPACE")
        .literal(&gd_engine::persist::root_hash(FAKE_WORKSPACE), "<h>")
        .literal(&format!("gleisdreieck:{}", env!("CARGO_PKG_VERSION")), "gleisdreieck:<V>")
        .durations(true);
    n
}

/// Replays one stage-2 directory; returns (recorded effects, replayed effects, io).
fn replay(stage2: &Path) -> (String, String, FakeIo) {
    let session: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(stage2.join("session.json")).unwrap()).unwrap();
    let ws = session["workspace"].as_str().unwrap();
    let ver = session["bazel"].as_str().unwrap();
    let mut io = FakeIo::from_transcripts(&stage2.join("transcripts").to_string_lossy());
    assert!(io.load_errors().is_empty(), "{:?}", io.load_errors());
    let src = Path::new(REPO).join("fixtures").join(ws);
    add_tree(&mut io, FAKE_WORKSPACE, &src, &src);
    io.add_project_file(FAKE_WORKSPACE, ".bazelversion", &format!("{ver}\n"));
    io.grant(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    // The recordings predate 0.2.2's library-jar build (`libraryJars`).
    let s = Settings { library_jars: "off".into(), ..Settings::default() };
    let mut e = Engine::new();
    let mut effects: Vec<Effect> = e.open_project(&mut io, FAKE_WORKSPACE, &s).effects;
    effects.extend(io.run_until_idle(&mut e, FAKE_WORKSPACE, &s, 100_000));
    for r in session["requests"].as_array().unwrap() {
        let req = match r["kind"].as_str().unwrap() {
            "build" => Request::Build {
                patterns: r["patterns"].as_array().unwrap().iter().map(|p| p.as_str().unwrap().to_string()).collect(),
                title: r["title"].as_str().unwrap().to_string(),
            },
            "command" => Request::Command {
                args: r["args"].as_array().unwrap().iter().map(|a| io.substitute(a.as_str().unwrap())).collect(),
                title: r["title"].as_str().unwrap().to_string(),
                channel: "Bazel".into(),
                diagnostics: false,
            },
            k => panic!("unknown request kind {k}"),
        };
        let (_, t) = e.submit(&mut io, FAKE_WORKSPACE, &s, req).unwrap();
        effects.extend(t.effects);
        effects.extend(io.run_until_idle(&mut e, FAKE_WORKSPACE, &s, 100_000));
    }
    let recorded =
        refilter(&crate::normalise::durations(&std::fs::read_to_string(stage2.join("effects.jsonl")).unwrap()));
    (recorded, refilter(&golden_effects(&effects, &fake_normaliser())), io)
}

/// Applies the current status filter of [`golden_effects`] to an already written golden file (recordings made with
/// an older filter stay comparable): progress statuses dropped, consecutive equal status texts collapsed,
/// notification bodies cut to their first line.
fn refilter(jsonl: &str) -> String {
    let mut out = String::new();
    let mut last: Option<String> = None;
    for line in jsonl.lines() {
        let mut v: serde_json::Value = serde_json::from_str(line).unwrap();
        if let Some(body) = v.pointer_mut("/Notify/body")
            && let Some(first) = body.as_str().map(|b| b.lines().next().unwrap_or_default().to_string())
        {
            *body = serde_json::Value::from(first);
            out.push_str(&serde_json::to_string(&v).unwrap());
            out.push('\n');
            continue;
        }
        if let Some(text) = v.get("Status").and_then(|s| s.get("text")).and_then(|t| t.as_str()) {
            if crate::sync::is_progress_status(text) || last.as_deref() == Some(text) {
                continue;
            }
            last = Some(text.to_string());
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Every committed stage-2 directory.
fn stage2_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(versions) = std::fs::read_dir(Path::new(REPO).join("fixtures/recorded")) else { return out };
    for v in versions.filter_map(Result::ok) {
        let Ok(wss) = std::fs::read_dir(v.path()) else { continue };
        for w in wss.filter_map(Result::ok) {
            let d = w.path().join("stage2");
            if d.join("session.json").is_file() {
                out.push(d);
            }
        }
    }
    out.sort();
    out
}

fn first_difference(a: &str, b: &str) -> String {
    for (i, (x, y)) in a.lines().zip(b.lines()).enumerate() {
        if x != y {
            return format!("line {}:\n  recorded: {x}\n  replayed: {y}", i + 1);
        }
    }
    format!("lengths differ: recorded {} lines, replayed {} lines", a.lines().count(), b.lines().count())
}

#[test]
fn stage2_recordings_replay_through_the_engine() {
    let dirs = stage2_dirs();
    assert!(
        dirs.iter().any(|d| d.ends_with("bazel-8.2.0/ws-minimal/stage2")),
        "the mandatory 8.2.0 ws-minimal stage-2 recording is missing: {dirs:?}"
    );
    for d in dirs {
        let (recorded, replayed, io) = replay(&d);
        assert!(io.unmatched().is_empty(), "{}: unmatched spawns {:?}", d.display(), io.unmatched());
        assert!(io.unused_transcripts().is_empty(), "{}: unused {:?}", d.display(), io.unused_transcripts());
        assert!(io.live_handles().is_empty(), "{}: live handles", d.display());
        assert!(recorded == replayed, "{}: effects differ, {}", d.display(), first_difference(&recorded, &replayed));
    }
}

#[test]
fn stage2_sync_ends_complete_with_the_recorded_index() {
    for d in stage2_dirs() {
        let (_, _, io) = replay(&d);
        let h = gd_engine::persist::root_hash(FAKE_WORKSPACE);
        let meta = io.storage_value(&gd_engine::persist::keys::meta(&h)).unwrap();
        let meta = gd_engine::persist::Meta::parse(FAKE_WORKSPACE, meta).unwrap();
        assert_eq!(meta.outcome, Some(gd_engine::gd_sync::snapshot::Outcome::Complete), "{}", d.display());
        let index = io.data_file(&gd_engine::persist::names::index(&h)).unwrap();
        let index = gd_engine::persist::index_from_json(index).unwrap();
        assert!(!index.targets.is_empty(), "{}", d.display());
        // The aspect info files of the recording were all used (they are `abs` writes of the sync build).
        let infos = std::fs::read_dir(d.join("infos")).map(|r| r.count()).unwrap_or(0);
        assert!(infos > 0, "{}: no info files recorded", d.display());
    }
}
