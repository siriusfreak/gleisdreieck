//! Replay of the recorded fixtures (`fixtures/recorded/bazel-<v>/<ws>/{transcripts,stage2/transcripts}`): every
//! transcript, invoked with its own argv in a copy of the fixture workspace, reproduces its stdout, stderr, exit
//! code and files with the fake's real paths.

mod common;

use common::{Env, REPO, Sandbox, copy_fixture};
use std::path::{Path, PathBuf};

fn transcripts(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    v.sort();
    v
}

fn subst(s: &str, ph: &[(&str, String)]) -> String {
    let mut out = s.to_string();
    for (k, v) in ph {
        out = out.replace(k, v);
    }
    out
}

/// Replays one transcript directory in order; returns the number of transcripts checked.
fn replay_dir(name: &str, ws_name: &str, dir: &Path, version: &str) -> usize {
    let sb = Sandbox::new(name);
    let ws = sb.path(ws_name);
    copy_fixture(ws_name, &ws);
    std::fs::write(ws.join(".bazelversion"), format!("{version}\n")).unwrap();
    let ws = std::fs::canonicalize(&ws).unwrap();
    let scenario = serde_json::json!({
        "replay": {"dirs": [dir.display().to_string()]},
        "time_scale": 0,
        "unmatched": "error",
    })
    .to_string();
    let data = sb.path("data");
    std::fs::create_dir_all(&data).unwrap();
    let gen_dir = sb.path("nogen");
    let env = Env::with_ws(sb, ws.clone(), gen_dir, &scenario);
    let ob = env.main_ob();
    let ph: Vec<(&str, String)> = vec![
        ("$EXEC_ROOT", ob.join("execroot/_main").display().to_string()),
        ("$OUTPUT_USER_ROOT", ob.parent().unwrap().display().to_string()),
        ("$OUTPUT_BASE", ob.display().to_string()),
        ("$WORKSPACE", ws.display().to_string()),
        ("$DATA", data.display().to_string()),
        ("$HOME", std::env::var("HOME").unwrap_or_default()),
    ];
    let mut n = 0;
    for t in transcripts(dir) {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&t).unwrap()).unwrap();
        let argv: Vec<String> = v["argv"].as_array().unwrap().iter().map(|a| subst(a.as_str().unwrap(), &ph)).collect();
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let o = env.run(&args);
        let mut want_out = String::new();
        let mut want_err = String::new();
        for c in v["chunks"].as_array().into_iter().flatten() {
            want_out.push_str(&subst(c["stdout"].as_str().unwrap_or_default(), &ph));
            want_err.push_str(&subst(c["stderr"].as_str().unwrap_or_default(), &ph));
        }
        let shown = t.display();
        assert_eq!(o.code, v["exit"].as_i64().map(|c| c as i32), "{shown}: {}", o.stderr);
        assert_eq!(o.stdout, want_out, "{shown}: stdout");
        assert_eq!(o.stderr, want_err, "{shown}: stderr");
        let base = t.parent().unwrap().parent().unwrap();
        for w in v["writes"].as_array().into_iter().flatten() {
            let target = if let Some(flag) = w["from_arg"].as_str() {
                let prefix = format!("{flag}=");
                PathBuf::from(argv.iter().find_map(|a| a.strip_prefix(&prefix)).unwrap())
            } else {
                PathBuf::from(subst(w["abs"].as_str().unwrap(), &ph))
            };
            let want = subst(&std::fs::read_to_string(base.join(w["file"].as_str().unwrap())).unwrap(), &ph);
            assert_eq!(std::fs::read_to_string(&target).unwrap_or_default(), want, "{shown}: {}", target.display());
        }
        n += 1;
    }
    let ends = env.ends();
    let replayed = ends.iter().filter(|e| e["source"].as_str().is_some_and(|s| s.starts_with("replay:"))).count();
    assert_eq!(replayed, n, "every transcript was selected for its own argv");
    n
}

#[test]
fn stage2_and_stage1_recordings_replay_exactly() {
    let rec = Path::new(REPO).join("fixtures/recorded");
    let mut total = 0;
    for (v, ws) in [
        ("8.2.0", "ws-minimal"),
        ("8.2.0", "ws-multilang"),
        ("7.5.0", "ws-minimal"),
        ("7.5.0", "ws-multilang"),
        ("9.3.3", "ws-minimal"),
        ("9.3.3", "ws-multilang"),
    ] {
        let base = rec.join(format!("bazel-{v}")).join(ws);
        total += replay_dir(&format!("rp1-{v}-{ws}"), ws, &base.join("transcripts"), v);
        let s2 = base.join("stage2/transcripts");
        if s2.is_dir() {
            total += replay_dir(&format!("rp2-{v}-{ws}"), ws, &s2, v);
        }
    }
    assert!(total > 100, "{total}");
}

#[test]
fn unmatched_error_killed_and_inline_from() {
    let sb = Sandbox::new("rp-inline");
    let ws = sb.path("ws-minimal");
    copy_fixture("ws-minimal", &ws);
    let ws = std::fs::canonicalize(&ws).unwrap();
    let rec = Path::new(REPO).join("fixtures/recorded/bazel-8.2.0/ws-minimal/transcripts/11-build.json");
    let scenario = serde_json::json!({
        "replay": {
            "transcripts": [
                {"argv_prefix": ["build", "--die"], "chunks": [{"stderr": "dying\n"}], "exit": "killed"},
                {"argv_prefix": ["build", "--tool_tag="], "from": rec.display().to_string()},
            ],
            "select": "best-match",
        },
        "time_scale": 0,
        "unmatched": "error",
    })
    .to_string();
    let env = Env::with_ws(sb, ws, PathBuf::from("/nonexistent"), &scenario);
    let o = env.run(&["build", "--die"]);
    assert_eq!(o.code, None, "killed by a signal");
    assert_eq!(o.stderr, "dying\n");
    let bep = env.sb.path("bep.json");
    let arg = format!("--build_event_json_file={}", bep.display());
    for _ in 0..2 {
        let o = env.run(&["build", "--tool_tag=gleisdreieck:0.1.0", "--keep_going", &arg, "//broken:fails"]);
        assert_eq!(o.code, Some(1), "best-match reuses the transcript: {}", o.stderr);
        assert!(std::fs::read_to_string(&bep).unwrap().contains("\"name\":\"BUILD_FAILURE\""));
    }
    let o = env.run(&["mod", "graph"]);
    assert_eq!(o.code, Some(2));
    assert!(o.stderr.contains("no transcript matches"), "{}", o.stderr);
    // info / shutdown stay native.
    assert_eq!(env.run(&["info", "server_pid"]).code, Some(0));
}
