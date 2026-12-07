//! The scenario library (`tools/fake-bazel/scenarios/*.json`): every scenario parses, documents what it serves and
//! carries a self-test (`selftest`: steps with expectations) that passes against the MiniGen layout or a fixture
//! workspace; together the self-tests cover every exit path WP22b/WP23/WP24b use.
//!
//! Step fields: `name`, `argv` (placeholders `${QUERY}` = file with `query`, `${TARGETS}` = file with `targets`,
//! `${BEP}` = BEP path of the step, `${QOB}` = `<sandbox>/state/qob`), `after_ms` (sleep first), `background`
//! (spawn, check at the end), `interrupt_after_ms` (SIGINT to the client), `kill_group_after_ms` (SIGKILL to its
//! process group), `workspace` (`fixture:<ws>`; first step only), `expect` {`exit` (code or `"killed"`), `stdout`,
//! `stderr`, `stderr_absent`, `bep`, `bep_absent` (substrings), `stdout_lines` [min, max], `longest_line` [min, max],
//! `min_ms`, `max_ms`, `stdout_same_as` (name of an earlier step)}.

mod common;

use common::{Env, MiniGen, Out, REPO, Sandbox, copy_fixture, kill};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

fn scenario_files() -> Vec<PathBuf> {
    let dir = Path::new(REPO).join("tools/fake-bazel/scenarios");
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    v.sort();
    v
}

struct Step<'a> {
    v: &'a Value,
    name: String,
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_string)).collect()
}

fn exit_of(v: &Value) -> Option<Option<i32>> {
    match v {
        Value::Number(n) => Some(Some(n.as_i64().unwrap() as i32)),
        Value::String(s) if s == "killed" => Some(None),
        _ => None,
    }
}

fn check(scn: &str, step: &Step<'_>, o: &Out, bep: &Path, outputs: &BTreeMap<String, String>) {
    let e = &step.v["expect"];
    let ctx = format!("{scn} / {}: stdout={:.300} stderr={}", step.name, o.stdout, o.stderr);
    if let Some(want) = exit_of(&e["exit"]) {
        assert_eq!(o.code, want, "{ctx}");
    }
    for s in strs(&e["stdout"]) {
        assert!(o.stdout.contains(&s), "stdout lacks {s:?}: {ctx}");
    }
    for s in strs(&e["stderr"]) {
        assert!(o.stderr.contains(&s), "stderr lacks {s:?}: {ctx}");
    }
    for s in strs(&e["stderr_absent"]) {
        assert!(!o.stderr.contains(&s), "stderr has {s:?}: {ctx}");
    }
    let bep_text = std::fs::read_to_string(bep).unwrap_or_default();
    for s in strs(&e["bep"]) {
        assert!(bep_text.contains(&s), "BEP lacks {s:?}: {ctx}\nBEP: {bep_text:.2000}");
    }
    for s in strs(&e["bep_absent"]) {
        assert!(!bep_text.contains(&s), "BEP has {s:?}: {ctx}");
    }
    if let Some(r) = e["stdout_lines"].as_array() {
        let n = o.stdout.lines().count() as u64;
        assert!(n >= r[0].as_u64().unwrap() && n <= r[1].as_u64().unwrap(), "{n} lines: {ctx}");
    }
    if let Some(r) = e["longest_line"].as_array() {
        let n = o.stdout.lines().map(str::len).max().unwrap_or(0) as u64;
        assert!(n >= r[0].as_u64().unwrap() && n <= r[1].as_u64().unwrap(), "longest line {n}: {scn} / {}", step.name);
    }
    if let Some(ms) = e["min_ms"].as_u64() {
        assert!(o.elapsed >= Duration::from_millis(ms), "took {:?}: {ctx}", o.elapsed);
    }
    if let Some(ms) = e["max_ms"].as_u64() {
        assert!(o.elapsed <= Duration::from_millis(ms), "took {:?}: {ctx}", o.elapsed);
    }
    if let Some(other) = e["stdout_same_as"].as_str() {
        assert_eq!(Some(&o.stdout), outputs.get(other), "{ctx}");
    }
}

fn run_selftest(file: &Path) -> BTreeSet<String> {
    let text = std::fs::read_to_string(file).unwrap();
    let scn: Value = serde_json::from_str(&text).unwrap();
    let name = file.file_stem().unwrap().to_string_lossy().to_string();
    assert!(scn["description"].as_str().is_some_and(|d| d.len() > 20), "{name}: description");
    assert!(!strs(&scn["serves"]).is_empty(), "{name}: serves");
    let steps = scn["selftest"].as_array().cloned().unwrap_or_default();
    assert!(!steps.is_empty(), "{name}: selftest");
    let sb = Sandbox::new(&format!("scn-{name}"));
    let env = match steps[0]["workspace"].as_str().and_then(|w| w.strip_prefix("fixture:")) {
        Some(ws) => {
            let dest = sb.path(ws);
            copy_fixture(ws, &dest);
            let dest = std::fs::canonicalize(&dest).unwrap();
            Env::with_ws(sb, dest, PathBuf::from("/nonexistent-generator"), &file.display().to_string())
        }
        None => {
            let gen_dir = sb.path("gen");
            let ws = MiniGen::default().write(&gen_dir);
            Env::with_ws(sb, ws, gen_dir, &file.display().to_string())
        }
    };
    let qob = env.sb.path("state/qob");
    let mut covered = BTreeSet::new();
    let mut outputs: BTreeMap<String, String> = BTreeMap::new();
    let mut background: Vec<(Child, Instant, usize, PathBuf)> = Vec::new();
    for (i, v) in steps.iter().enumerate() {
        if let Some(ms) = v["after_ms"].as_u64() {
            std::thread::sleep(Duration::from_millis(ms));
        }
        let bep = env.sb.path(&format!("bep-{i}.json"));
        let qf = env.file(&format!("q-{i}.txt"), v["query"].as_str().unwrap_or_default());
        let tf = env.file(&format!("t-{i}.txt"), v["targets"].as_str().unwrap_or_default());
        let argv: Vec<String> = strs(&v["argv"])
            .into_iter()
            .map(|a| {
                a.replace("${QUERY}", &qf)
                    .replace("${TARGETS}", &tf)
                    .replace("${BEP}", &bep.display().to_string())
                    .replace("${QOB}", &qob.display().to_string())
            })
            .collect();
        let our = format!("--output_user_root={}", env.our.display());
        let mut full: Vec<&str> = vec![our.as_str()];
        full.extend(argv.iter().map(String::as_str));
        let step = Step { v, name: v["name"].as_str().unwrap_or("?").to_string() };
        if let Some(e) = exit_of(&v["expect"]["exit"]) {
            covered.insert(e.map_or("killed".to_string(), |c| c.to_string()));
        }
        let mut cmd = env.command(&full);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
        let start = Instant::now();
        let mut child = cmd.spawn().unwrap();
        if v["background"].as_bool() == Some(true) {
            background.push((child, start, i, bep));
            continue;
        }
        // Drain the pipes while signals are scheduled (large outputs).
        let mut so = child.stdout.take().unwrap();
        let mut se = child.stderr.take().unwrap();
        let t_out = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = std::io::Read::read_to_end(&mut so, &mut b);
            b
        });
        let t_err = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = std::io::Read::read_to_end(&mut se, &mut b);
            b
        });
        if let Some(ms) = v["interrupt_after_ms"].as_u64() {
            std::thread::sleep(Duration::from_millis(ms).saturating_sub(start.elapsed()));
            kill("INT", child.id());
        }
        if let Some(ms) = v["kill_group_after_ms"].as_u64() {
            std::thread::sleep(Duration::from_millis(ms).saturating_sub(start.elapsed()));
            let _ = std::process::Command::new("/bin/kill").args(["-KILL", "--", &format!("-{}", child.id())]).status();
        }
        let status = child.wait().unwrap();
        let o = Out {
            code: status.code(),
            stdout: String::from_utf8_lossy(&t_out.join().unwrap()).into_owned(),
            stderr: String::from_utf8_lossy(&t_err.join().unwrap()).into_owned(),
            elapsed: start.elapsed(),
        };
        check(&name, &step, &o, &bep, &outputs);
        outputs.insert(step.name.clone(), o.stdout.clone());
    }
    for (child, start, i, bep) in background {
        let o = Out::wait(child, start);
        let v = &steps[i];
        check(&name, &Step { v, name: v["name"].as_str().unwrap_or("?").to_string() }, &o, &bep, &outputs);
    }
    covered
}

#[test]
fn every_scenario_passes_its_selftest_and_all_exit_paths_are_covered() {
    let files = scenario_files();
    assert!(files.len() >= 20, "{files:?}");
    let only = std::env::var("FAKE_BAZEL_SCENARIO_ONLY").ok();
    let mut covered = BTreeSet::new();
    for f in &files {
        if only.as_deref().is_some_and(|o| !f.to_string_lossy().contains(o)) {
            continue;
        }
        covered.extend(run_selftest(f));
    }
    if only.is_none() {
        // Exit paths used by WP22b/WP23/WP24b (§3.7, §5.3, §5.4): success, build failure, command-line error,
        // partial (keep_going / tests failed), no tests, analysis/query failure, interrupt, lock held (noblock),
        // OOM, internal error, remote cache evicted, death by signal.
        for want in ["0", "1", "2", "3", "4", "7", "8", "9", "33", "37", "39", "killed"] {
            assert!(covered.contains(want), "no scenario self-test covers exit {want}: {covered:?}");
        }
    }
}
