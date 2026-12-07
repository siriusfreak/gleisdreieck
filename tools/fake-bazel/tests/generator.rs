//! `query` and `build` over generator output (MiniGen layout = `gen-scale` layout).

mod common;

use common::{Env, MiniGen};
use std::collections::BTreeSet;

const T1: &[&str] = &[
    "--keep_going",
    "--order_output=no",
    "--consistent_labels",
    "--relative_locations",
    "--output=streamed_jsonproto",
    "--proto:default_values=false",
    "--noproto:rule_inputs_and_outputs",
];

fn t1_query(env: &Env, expr: &str, extra: &[&str]) -> common::Out {
    let qf = env.file("q.txt", expr);
    let qarg = format!("--query_file={qf}");
    let mut args = vec!["query", qarg.as_str()];
    args.extend_from_slice(T1);
    args.extend_from_slice(extra);
    env.run(&args)
}

fn labels(out: &str) -> BTreeSet<String> {
    out.lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["rule"]["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn t1_shard_streams_exactly_the_requested_packages() {
    let env = Env::mini("t1-shard", &MiniGen::default(), "{}");
    let o = t1_query(&env, "kind(rule, set(//p0/sub:all //p2/sub:all))", &[]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let l = labels(&o.stdout);
    assert_eq!(l.len(), 10);
    assert!(l.iter().all(|x| x.starts_with("@@//p0/sub:") || x.starts_with("@@//p2/sub:")));
    // Lines are the generator's bytes.
    let main = std::fs::read_to_string(env.gen_dir.join("query/main.ndjson")).unwrap();
    for line in o.stdout.lines() {
        assert!(main.lines().any(|m| m == line));
    }
    assert!(o.stderr.contains("Starting local Bazel server (8.2.0) and connecting to it..."));
    // Second command: no server start.
    let o = t1_query(&env, "kind(rule, //p1/sub:all)", &[]);
    assert_eq!(o.code, Some(0));
    assert!(!o.stderr.contains("Starting local Bazel server"));
    let ends = env.ends();
    assert_eq!(ends.len(), 2);
    assert_eq!(ends[0]["records"], 10);
    assert_eq!(ends[0]["lane"], "main");
    assert_eq!(ends[0]["source"], "generator");
}

#[test]
fn broken_and_missing_packages_exit_3_with_bazel_texts() {
    let env = Env::mini("t1-broken", &MiniGen::default(), "{}");
    let o = t1_query(&env, "kind(rule, set(//p0/sub:all //broken/b0:all //no/such:all))", &[]);
    assert_eq!(o.code, Some(3), "{}", o.stderr);
    assert_eq!(labels(&o.stdout).len(), 5);
    let ws = env.ws.display().to_string();
    assert!(
        o.stderr.contains(&format!("ERROR: {ws}/broken/b0/BUILD.bazel:5:12: name 'UNDEFINED_SOURCES' is not defined")),
        "{}",
        o.stderr
    );
    assert!(o.stderr.contains("ERROR: package contains errors: broken/b0: name 'UNDEFINED_SOURCES' is not defined"));
    assert!(o.stderr.contains("ERROR: Skipping '//no/such:all': no such package 'no/such': BUILD file not found"));
    assert!(o.stderr.contains("WARNING: --keep_going specified, ignoring errors. Results may be inaccurate"));
    // Without --keep_going: exit 7, no output.
    let o = env.run(&["query", "set(//p0/sub:all //no/such:all)", "--output=label"]);
    assert_eq!(o.code, Some(7));
    assert!(o.stdout.is_empty());
    assert!(o.stderr.contains("no such package 'no/such'"));
    // Syntax error: exit 2.
    let o = env.run(&["query", "kind(rule, set("]);
    assert_eq!(o.code, Some(2));
    assert!(o.stderr.contains("ERROR: Error while parsing 'kind(rule, set(': premature end of input"));
    // Scenario-level failing package (exists in the data).
    let mut env2 = Env::mini("t1-broken2", &MiniGen::default(), r#"{"broken_packages":["p1/sub"]}"#);
    env2.scenario = r#"{"broken_packages":["p1/sub"]}"#.into();
    let o = t1_query(&env2, "kind(rule, //...)", &[]);
    assert_eq!(o.code, Some(3));
    assert!(o.stderr.contains("package contains errors: p1/sub"));
    assert!(!labels(&o.stdout).iter().any(|l| l.contains("p1/sub")));
}

#[test]
fn package_list_patterns_set_operations_and_outputs() {
    let env = Env::mini("t1-pkg", &MiniGen::default(), "{}");
    let o = env.run(&["query", "//...", "--output=package", "--keep_going", "--order_output=no"]);
    assert_eq!(o.code, Some(3), "broken package → exit 3");
    assert_eq!(o.lines(), vec!["p0/sub", "p1/sub", "p2/sub", "p3/sub"]);
    let o = env.run(&["query", "//p1/... + //p2/sub:t3 - //p1/sub:t0", "--output=label", "--consistent_labels"]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(o.lines(), vec!["@@//p1/sub:t1", "@@//p1/sub:t2", "@@//p1/sub:t3", "@@//p1/sub:t4", "@@//p2/sub:t3"]);
    let o = env.run(&["query", "kind(my_test, //p0/...)", "--output=label_kind"]);
    assert_eq!(o.lines(), vec!["my_test rule //p0/sub:t4"]);
    let o = env.run(&["query", "filter('t[12]$', //p0/sub:all) ^ //p0/sub:t2", "--output=label"]);
    assert_eq!(o.lines(), vec!["//p0/sub:t2"]);
    let o = env.run(&["query", "//p0/sub:nope", "--keep_going", "--output=label"]);
    assert_eq!(o.code, Some(3));
    assert!(o.stderr.contains("no such target '//p0/sub:nope'"));
    let o = env.run(&["query", "deps(//p0/sub:t1)"]);
    assert_eq!(o.code, Some(2));
    let o = env.run(&["query", "//p0/sub:all", "--output=xml"]);
    assert_eq!(o.code, Some(2));
    // External repository (apparent and canonical names).
    let o = t1_query(&env, "kind(rule, @ext_000//...)", &[]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(labels(&o.stdout).len(), 3);
    let o = env.run(&["query", "@@ext_000+//lib:e1", "--output=label", "--consistent_labels"]);
    assert_eq!(o.lines(), vec!["@@ext_000+//lib:e1"]);
    let o = env.run(&["query", "@nope//...", "--keep_going"]);
    assert_eq!(o.code, Some(3));
    assert!(o.stderr.contains("No repository visible as '@nope'"));
}

#[test]
fn location_label_and_attribute_options() {
    let env = Env::mini("t1-opts", &MiniGen::default(), "{}");
    let o = env.run(&["query", "//p1/sub:t1", "--output=streamed_jsonproto", "--consistent_labels"]);
    let ws = env.ws.display().to_string();
    assert!(o.stdout.contains(&format!("\"location\":\"{ws}/p1/sub/BUILD.bazel:4:4\"")), "{}", o.stdout);
    let o = env.run(&["query", "//p1/sub:t1", "--output=streamed_jsonproto", "--relative_locations"]);
    assert!(o.stdout.contains("\"name\":\"//p1/sub:t1\""), "{}", o.stdout);
    assert!(o.stdout.contains("\"stringListValue\":[\"//p1/sub:t0\"]"));
    let o = env.run(&[
        "query",
        "//p1/sub:t1",
        "--output=streamed_jsonproto",
        "--relative_locations",
        "--consistent_labels",
        "--proto:output_rule_attrs=name",
    ]);
    let v: serde_json::Value = serde_json::from_str(o.stdout.trim()).unwrap();
    let names: Vec<&str> =
        v["rule"]["attribute"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["name", "$rule_implementation_hash"]);
    assert!(o.stdout.starts_with("{\"type\":\"RULE\",\"rule\":{\"name\":"), "key order kept");
}

#[test]
fn huge_records_are_injected() {
    let scenario = r#"{"huge_records":[{"package":"p0/sub","bytes":3145728},{"package":"p1/sub","bytes":70000000,"name":"huger"}]}"#;
    let env = Env::mini("t1-huge", &MiniGen::default(), scenario);
    let o = t1_query(&env, "kind(rule, set(//p0/sub:all //p1/sub:all))", &[]);
    assert_eq!(o.code, Some(0));
    let lens: Vec<usize> = o.stdout.lines().map(str::len).collect();
    assert_eq!(lens.len(), 12);
    assert!(lens.iter().any(|l| (3_145_728..3_145_800).contains(l)));
    assert!(lens.iter().any(|l| (70_000_000..70_000_100).contains(l)));
    for l in o.stdout.lines() {
        serde_json::from_str::<serde_json::Value>(l).unwrap();
    }
}

#[test]
fn aspect_build_writes_bep_and_info_files_incrementally() {
    let env =
        Env::mini("t2-build", &MiniGen::default(), r#"{"pacing":{"build_chunk_targets":1,"build_chunk_ms":150}}"#);
    let tf = env.file("targets.txt", "//p1/sub:t1\n@@//p2/sub:t0\n");
    let bep = env.sb.path("bep.json");
    let args = [
        "build".to_string(),
        "--tool_tag=gleisdreieck:0.1.0".into(),
        "--aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect".into(),
        "--output_groups=intellij-info".into(),
        "--keep_going".into(),
        format!("--build_event_json_file={}", bep.display()),
        format!("--target_pattern_file={tf}"),
    ];
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let start = std::time::Instant::now();
    let child = env.spawn(&argv);
    // While the build runs, the BEP already holds complete lines for the first target.
    assert!(common::wait_until(std::time::Duration::from_secs(5), || {
        std::fs::read_to_string(&bep).unwrap_or_default().contains("\"aspect\":\"//.bazelbsp")
    }));
    let partial = std::fs::read_to_string(&bep).unwrap();
    assert!(!partial.contains("{\"id\":{\"buildFinished\""), "still running");
    let o = common::Out::wait(child, start);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    let text = std::fs::read_to_string(&bep).unwrap();
    let events: Vec<serde_json::Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    for l in text.lines() {
        assert!(l.starts_with("{\"id\":"), "id first: {l}");
    }
    let kinds: Vec<String> =
        events.iter().map(|e| e["id"].as_object().unwrap().keys().next().unwrap().clone()).collect();
    assert_eq!(kinds.first().map(String::as_str), Some("started"));
    assert_eq!(kinds.last().map(String::as_str), Some("buildMetrics"));
    assert_eq!(events.last().unwrap()["lastMessage"], true);
    // Closure: p1/sub:t1 → t0 → p0/sub:t0; p2/sub:t0 → p1/sub:t0 (already emitted) — children before parents.
    let sets: Vec<String> =
        events.iter().filter_map(|e| e["id"]["namedSet"]["id"].as_str().map(str::to_string)).collect();
    assert_eq!(sets.len(), 4, "{sets:?}");
    let pos = |id: &str| sets.iter().position(|s| s == id).unwrap();
    assert!(pos("0") < pos("5") && pos("5") < pos("6"));
    assert_eq!(
        events.iter().filter(|e| e["id"]["targetCompleted"]["aspect"].is_string()).count(),
        2,
        "two top-level targets"
    );
    // Info files of every set exist in the execution root.
    let ob = env.main_ob();
    for e in &events {
        for f in e["namedSetOfFiles"]["files"].as_array().into_iter().flatten() {
            let uri = f["uri"].as_str().unwrap();
            let p = uri.strip_prefix("file://").unwrap();
            assert!(p.starts_with(&ob.display().to_string()), "{p}");
            assert!(std::path::Path::new(p).is_file(), "{p}");
        }
    }
    let fin = events.iter().find(|e| e["id"]["buildFinished"].is_object()).unwrap();
    assert_eq!(fin["finished"]["exitCode"]["name"], "SUCCESS");
    // Convenience symlinks.
    assert!(env.ws.join("bazel-bin").symlink_metadata().is_ok());
    let end = env.ends().into_iter().find(|e| e["command"] == "build").unwrap();
    assert_eq!(end["named_sets"], 4);
    assert_eq!(end["units"], 2);
}

#[test]
fn build_patterns_errors_and_plain_builds() {
    let env = Env::mini("t2-patterns", &MiniGen::default(), "{}");
    let bep = env.sb.path("b.json");
    let bep_arg = format!("--build_event_json_file={}", bep.display());
    let o =
        env.run(&["build", &bep_arg, "--keep_going", "//p0/...", "-//p0/sub:t3", "//broken/b0:broken", "//p9/sub:x"]);
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(o.stderr.contains("UNDEFINED_SOURCES"));
    assert!(o.stderr.contains("no such target '//p9/sub:x'"));
    assert!(o.stderr.contains("ERROR: Build did NOT complete successfully"));
    let text = std::fs::read_to_string(&bep).unwrap();
    assert!(!text.contains("namedSet"), "plain build: no aspect outputs");
    assert_eq!(text.matches("\"targetCompleted\":{\"label\":\"//p0/sub:").count() / 2, 4);
    assert!(text.contains("\"name\":\"BUILD_FAILURE\""));
    // --nobuild probe: synthetic BEP with optionsParsed.
    let o = env.run(&["build", "--nobuild", "--tool_tag=x", &bep_arg]);
    assert_eq!(o.code, Some(0));
    let text = std::fs::read_to_string(&bep).unwrap();
    assert!(text.contains("\"optionsParsed\":{\"cmdLine\":[\"--nobuild\",\"--tool_tag=x\""), "{text}");
    // test / run without data: generic.
    let script = env.sb.path("run.sh");
    let o = env.run(&["run", &format!("--script_path={}", script.display()), "//p0/sub:t0"]);
    assert_eq!(o.code, Some(0));
    assert!(std::fs::read_to_string(&script).unwrap().contains("//p0/sub:t0"));
    let o = env.run(&["test", "//p0/sub:t4", &bep_arg]);
    assert_eq!(o.code, Some(0));
}

/// A target that exists in the query data but has no top-level events in `sync.json` (the generator's `//...` build
/// skips `manual`-tagged targets; external targets are never in it) is still built when named explicitly, as real
/// Bazel does: synthesised events, its own named set (a dependency's set in the generator's BEP) attached. Wildcards
/// keep skipping it.
#[test]
fn explicitly_named_manual_and_external_targets_are_built() {
    let env = Env::mini("t2-manual", &MiniGen::default(), "{}");
    // Make //p1/sub:t2 look `manual`: drop its targetConfigured/targetCompleted events (its namedSet "7" stays).
    let sync = env.gen_dir.join("bep").join("sync.json");
    let text = std::fs::read_to_string(&sync).unwrap();
    let kept: Vec<&str> =
        text.lines().filter(|l| !(l.contains("\"label\":\"//p1/sub:t2\"") && !l.contains("\"pattern\""))).collect();
    std::fs::write(&sync, kept.join("\n") + "\n").unwrap();
    let tf = env.file("targets.txt", "//p1/sub:t2\n//p1/sub:t3\n@ext_000//lib:e1\n@@ext_000+//lib:all\n");
    let bep = env.sb.path("bep.json");
    let o = env.run(&[
        "build",
        "--aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect",
        "--output_groups=intellij-info",
        "--keep_going",
        &format!("--build_event_json_file={}", bep.display()),
        &format!("--target_pattern_file={tf}"),
    ]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(!o.stderr.contains("no such target"), "{}", o.stderr);
    let text = std::fs::read_to_string(&bep).unwrap();
    let events: Vec<serde_json::Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let completed = |label: &str| {
        events
            .iter()
            .find(|e| e["id"]["targetCompleted"]["label"] == label && e["id"]["targetCompleted"]["aspect"].is_string())
            .unwrap_or_else(|| panic!("no aspect targetCompleted for {label}: {text}"))
            .clone()
    };
    let m = completed("//p1/sub:t2");
    assert_eq!(m["completed"]["outputGroup"][0]["fileSets"][0]["id"], "7", "own set attached");
    assert_eq!(m["id"]["targetCompleted"]["aspect"], "//.bazelbsp/config:aspect.bzl%intellij_aspect");
    assert_eq!(m["id"]["targetCompleted"]["configuration"]["id"], "cfg0123");
    // Its set and its closure are written before it (children first).
    let set_pos = events.iter().position(|e| e["id"]["namedSet"]["id"] == "7").expect("set 7 written");
    let t_pos = events.iter().position(|e| e["id"]["targetCompleted"]["label"] == "//p1/sub:t2").unwrap();
    assert!(set_pos < t_pos);
    // External targets: synthesised, no outputs, each once.
    for e in ["@@ext_000+//lib:e0", "@@ext_000+//lib:e1", "@@ext_000+//lib:e2"] {
        let c = completed(e);
        assert_eq!(c["completed"]["success"], true);
        assert!(c["completed"]["outputGroup"].is_null());
    }
    assert_eq!(
        text.matches("{\"id\":{\"targetConfigured\":{\"label\":\"@@ext_000+//lib:e1\"}}").count(),
        1,
        "deduplicated"
    );
    // Wildcards still skip the "manual" target; unknown names and repositories still fail.
    let o = env.run(&["build", &format!("--build_event_json_file={}", bep.display()), "//p1/..."]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(!std::fs::read_to_string(&bep).unwrap().contains("\"label\":\"//p1/sub:t2\""));
    let o = env.run(&["build", "--keep_going", "@ext_000//lib:nope", "@nope//x:y", "@ext_000//nope:all"]);
    assert_eq!(o.code, Some(1), "{}", o.stderr);
    assert!(o.stderr.contains("no such target '@@ext_000+//lib:nope'"), "{}", o.stderr);
    assert!(o.stderr.contains("No repository visible as '@nope'"), "{}", o.stderr);
    assert!(o.stderr.contains("no such package '@@ext_000+//nope'"), "{}", o.stderr);
    // An unreadable --target_pattern_file fails the command like Bazel (exit 2), not an empty build.
    let missing = env.sb.path("no-such-targets.txt");
    let o = env.run(&["build", &format!("--target_pattern_file={}", missing.display())]);
    assert_eq!(o.code, Some(2), "{}", o.stderr);
    assert!(o.stderr.contains("ERROR: I/O error reading from"), "{}", o.stderr);
}
