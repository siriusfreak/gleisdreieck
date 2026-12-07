//! Server emulation: start/restart, info, heap/OOM, lock (wait, `--noblock_for_lock`, linger after a client kill),
//! lanes, SIGINT, analysis-cache discards, scripted rules, misc commands.

mod common;

use common::{Env, MiniGen, Out, kill, wait_until};
use std::os::unix::process::CommandExt;
use std::time::{Duration, Instant};

#[test]
fn server_start_restart_info_and_shutdown() {
    let env = Env::mini("srv-life", &MiniGen::default(), "{}");
    let o = env.run(&["info", "server_pid", "release", "used-heap-size-after-gc", "max-heap-size"]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert!(o.stderr.contains("Starting local Bazel server (8.2.0) and connecting to it..."));
    let pid1 = o.lines()[0].strip_prefix("server_pid: ").unwrap().to_string();
    assert_eq!(o.lines()[1], "release: release 8.2.0");
    assert_eq!(o.lines()[2], "used-heap-size-after-gc: 64MB");
    assert_eq!(o.lines()[3], "max-heap-size: 8192MB");
    let o = env.run(&["info", "server_pid"]);
    assert_eq!(o.stdout.trim(), pid1, "single key → bare value; same server");
    assert!(o.stderr.is_empty(), "{}", o.stderr);
    // Startup options changed → restart with Bazel's warning; -Xmx sets the max heap.
    let o = env.run(&["--host_jvm_args=-Xmx2g", "info", "server_pid", "max-heap-size"]);
    assert!(
        o.stderr
            .contains("WARNING: Running Bazel server needs to be killed, because the startup options are different.")
    );
    assert_ne!(o.lines()[0], format!("server_pid: {pid1}"));
    assert_eq!(o.lines()[1], "max-heap-size: 2048MB");
    // --noblock_for_lock / --max_idle_secs are client options: no restart.
    let o = env.run(&["--host_jvm_args=-Xmx2g", "--noblock_for_lock", "--max_idle_secs=600", "info", "release"]);
    assert!(!o.stderr.contains("Starting"), "{}", o.stderr);
    // shutdown → next command starts a new server.
    assert_eq!(env.run(&["--host_jvm_args=-Xmx2g", "shutdown"]).code, Some(0));
    let o = env.run(&["--host_jvm_args=-Xmx2g", "info", "release"]);
    assert!(o.stderr.contains("Starting local Bazel server"));
    // Unknown key → exit 2.
    let o = env.run(&["--host_jvm_args=-Xmx2g", "info", "nope"]);
    assert_eq!(o.code, Some(2));
    assert!(o.stderr.contains("ERROR: unknown key: 'nope'"));
    // Every key prints.
    let o = env.run(&["--host_jvm_args=-Xmx2g", "info"]);
    assert!(o.lines().len() >= 25 && o.stdout.contains("execution_root: ") && o.stdout.contains("bazel-bin: "));
    // Output base named like Bazel: <output_user_root>/<md5(workspace)>.
    let ob = env.main_ob();
    assert_eq!(ob.parent().unwrap(), std::fs::canonicalize(&env.our).unwrap());
    assert_eq!(ob.file_name().unwrap().len(), 32);
}

#[test]
fn idle_server_dies_after_max_idle_secs() {
    let env = Env::mini("srv-idle", &MiniGen::default(), "{}");
    env.run(&["--max_idle_secs=1", "info", "release"]);
    std::thread::sleep(Duration::from_millis(1300));
    let o = env.run(&["--max_idle_secs=1", "info", "release"]);
    assert!(o.stderr.contains("Starting local Bazel server"), "{}", o.stderr);
}

#[test]
fn heap_model_qob_and_oom() {
    let scenario = r#"{"heap":{"base_mb":50,"query_kb_per_record":10240,"max_mb":200}}"#;
    let env = Env::mini("srv-heap", &MiniGen::default(), scenario);
    let qob = env.sb.path("state/qob");
    let qob_arg = format!("--output_base={}", qob.display());
    // Main: 5 records × 10 MB retained.
    assert_eq!(env.run(&["query", "//p0/sub:all"]).code, Some(0));
    assert_eq!(env.run(&["info", "used-heap-size-after-gc"]).stdout.trim(), "100MB");
    // qob with --nokeep_state_after_build: back to the base after the command.
    let o = env.run(&[
        &qob_arg,
        "query",
        "//p0/sub:all + //p1/sub:all",
        "--notrack_incremental_state",
        "--nokeep_state_after_build",
    ]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    assert_eq!(env.run(&[&qob_arg, "info", "used-heap-size-after-gc"]).stdout.trim(), "50MB");
    let end = env.ends().into_iter().find(|e| e["lane"] == "qob").unwrap();
    assert_eq!(end["output_base"], std::fs::canonicalize(&qob).unwrap().display().to_string());
    // Main: 100 + 15 × 10 = 250 > 200 → OOM, exit 33, server gone.
    let o = env.run(&["query", "//p1/... + //p2/... + //p3/...", "--output=label"]);
    assert_eq!(o.code, Some(33), "{}", o.stderr);
    assert!(o.stderr.contains("FATAL: bazel ran out of memory and crashed"));
    let o = env.run(&["info", "used-heap-size-after-gc"]);
    assert!(o.stderr.contains("Starting local Bazel server"));
    assert_eq!(o.stdout.trim(), "50MB");
}

#[test]
fn lock_wait_noblock_and_independent_lanes() {
    let scenario = r#"{"rules":[{"name":"hold","when":{"command":["build"]},"then":{"hold_ms":1500}}]}"#;
    let env = Env::mini("srv-lock", &MiniGen::default(), scenario);
    env.run(&["info", "release"]);
    let start = Instant::now();
    let holder = env.spawn(&["build", "//p0/sub:t0"]);
    let holder_pid = holder.id();
    assert!(wait_until(Duration::from_secs(5), || env
        .log()
        .iter()
        .any(|v| v["command"] == "build" && v["event"] == "start")));
    std::thread::sleep(Duration::from_millis(200));
    // --noblock_for_lock: exit 9 at once.
    let o = env.run(&["--noblock_for_lock", "query", "//p0/sub:all"]);
    assert_eq!(o.code, Some(9));
    assert_eq!(o.stderr, format!("Another command (pid={holder_pid}) is running. Exiting immediately.\n"));
    assert!(o.elapsed < Duration::from_millis(1000));
    // qob is another lane: not blocked.
    let qob = format!("--output_base={}", env.sb.path("state/qob").display());
    let o = env.run(&[&qob, "--noblock_for_lock", "query", "//p0/sub:all", "--nokeep_state_after_build"]);
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    // Blocking client waits with Bazel's message.
    let o = env.run(&["query", "//p0/sub:t0", "--output=label"]);
    assert_eq!(o.code, Some(0));
    assert!(o.stderr.contains(&format!(
        "Another command (pid={holder_pid}) is running. Waiting for it to complete on the server (server_pid="
    )));
    assert!(start.elapsed() >= Duration::from_millis(1500));
    let o = Out::wait(holder, start);
    assert_eq!(o.code, Some(0));
    let waited = env.ends().into_iter().find(|e| e["lock_waited_ms"].is_u64()).unwrap();
    assert!(waited["lock_waited_ms"].as_u64().unwrap() >= 500);
}

#[test]
fn sigint_exits_8_and_closes_the_bep() {
    let scenario = r#"{"pacing":{"build_chunk_targets":1,"build_chunk_ms":300,"query_chunk_records":1,"query_chunk_ms":200},"sigint":{"delay_ms":300}}"#;
    let env = Env::mini("srv-int", &MiniGen::default(), scenario);
    env.run(&["info", "release"]);
    // Query.
    let start = Instant::now();
    let c = env.spawn(&["query", "//p0/...", "--output=label"]);
    std::thread::sleep(Duration::from_millis(500));
    let t = Instant::now();
    kill("INT", c.id());
    let o = Out::wait(c, start);
    assert_eq!(o.code, Some(8), "{}", o.stderr);
    assert!(
        t.elapsed() >= Duration::from_millis(300) && t.elapsed() < Duration::from_millis(1500),
        "{:?}",
        t.elapsed()
    );
    assert!(o.stderr.contains("Bazel caught interrupt signal; cancelling pending invocation."));
    assert!(o.stderr.contains("ERROR: query interrupted"));
    assert!(!o.lines().is_empty() && o.lines().len() < 5, "partial output: {:?}", o.lines());
    // Build: BEP closed with INTERRUPTED.
    let bep = env.sb.path("int.json");
    let c =
        env.spawn(&["build", "--aspects=//a:b.bzl%x", &format!("--build_event_json_file={}", bep.display()), "//..."]);
    std::thread::sleep(Duration::from_millis(700));
    kill("INT", c.id());
    let o = Out::wait(c, start);
    assert_eq!(o.code, Some(8));
    let text = std::fs::read_to_string(&bep).unwrap();
    assert!(text.contains("\"name\":\"INTERRUPTED\""), "{text}");
    assert!(
        text.trim_end()
            .ends_with("\"lastMessage\":true,\"buildMetrics\":{\"targetMetrics\":{\"targetsConfigured\":\"2\"}}}")
            || text.contains("\"lastMessage\":true")
    );
    // The lock is free again.
    assert_eq!(env.run(&["--noblock_for_lock", "info", "release"]).code, Some(0));
    let ends = env.ends();
    assert_eq!(ends.iter().filter(|e| e["interrupted"] == true).count(), 2);
}

#[test]
fn ignored_sigint_needs_sigkill_and_linger_keeps_the_lock() {
    let scenario = r#"{"rules":[{"when":{"command":["build"]},"then":{"hold_ms":30000,"ignore_sigint":true,"linger_after_kill_ms":1200}}]}"#;
    let env = Env::mini("srv-kill", &MiniGen::default(), scenario);
    env.run(&["info", "release"]);
    let our = format!("--output_user_root={}", env.our.display());
    let mut cmd = env.command(&[&our, "build", "//p0/sub:t0"]);
    cmd.process_group(0).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let mut c = cmd.spawn().unwrap();
    assert!(wait_until(Duration::from_secs(5), || env.log().iter().any(|v| v["command"] == "build")));
    std::thread::sleep(Duration::from_millis(300));
    kill("INT", c.id());
    std::thread::sleep(Duration::from_millis(500));
    assert!(c.try_wait().unwrap().is_none(), "SIGINT ignored");
    // SIGKILL to the client's process group (as the host/daemon does).
    let _ = std::process::Command::new("/bin/kill").args(["-KILL", "--", &format!("-{}", c.id())]).status();
    let _ = c.wait();
    let t = Instant::now();
    let o = env.run(&["info", "release"]);
    assert_eq!(o.code, Some(0));
    assert!(o.stderr.contains("Waiting for it to complete on the server"), "{}", o.stderr);
    assert!(t.elapsed() >= Duration::from_millis(900), "{:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn killing_only_the_client_cancels_the_server_command() {
    let scenario = r#"{"rules":[{"when":{"command":["build"]},"then":{"hold_ms":30000}}]}"#;
    let env = Env::mini("srv-client-kill", &MiniGen::default(), scenario);
    env.run(&["info", "release"]);
    let mut c = env.spawn(&["build", "//p0/sub:t0"]);
    assert!(wait_until(Duration::from_secs(5), || env.log().iter().any(|v| v["command"] == "build")));
    std::thread::sleep(Duration::from_millis(200));
    kill("KILL", c.id());
    let _ = c.wait();
    // The worker notices that its client is gone and ends the command: the lock is free well before the hold ends.
    let t = Instant::now();
    assert!(wait_until(Duration::from_secs(5), || env.ends().iter().any(|e| e["command"] == "build")));
    let o = env.run(&["info", "release"]);
    assert_eq!(o.code, Some(0));
    assert!(t.elapsed() < Duration::from_secs(5));
    let end = env.ends().into_iter().find(|e| e["command"] == "build").unwrap();
    assert_eq!(end["client_gone"], true);
}

#[test]
fn analysis_cache_discard_warning() {
    let env = Env::mini("srv-discard", &MiniGen::default(), "{}");
    assert!(!env.run(&["build", "//p0/sub:t0"]).stderr.contains("discarding"));
    assert!(!env.run(&["build", "--keep_going", "--output_groups=x", "//p0/sub:t0"]).stderr.contains("discarding"));
    let o = env.run(&["build", "--define=a=1", "//p0/sub:t0"]);
    assert!(o.stderr.contains("WARNING: Build option --define has changed, discarding analysis cache (this can be expensive, see https://bazel.build/advanced/performance/iteration-speed)."), "{}", o.stderr);
    assert!(!env.run(&["build", "--define=a=1", "//p0/sub:t1"]).stderr.contains("discarding"));
    let o = env.run(&["build", "//p0/sub:t0"]);
    assert!(o.stderr.contains("Build option --define has changed"));
    let o = env.run(&["build", "--//flags:x=1", "//p0/sub:t0"]);
    assert!(o.stderr.contains("Build option --//flags:x has changed"), "{}", o.stderr);
    assert_eq!(env.ends().iter().filter(|e| e["discarded_analysis_cache"].is_string()).count(), 3);
}

#[test]
fn lane_assertions() {
    let env = Env::mini("srv-lanes", &MiniGen::default(), "{}");
    let qob = format!("--output_base={}", env.sb.path("state/qob").display());
    let o = env.run(&[&qob, "build", "//p0/sub:t0"]);
    assert_eq!(o.code, Some(2));
    assert!(o.stderr.contains("lane assertion: 'build' must never run in the query output base"));
    let o = env.run(&["query", "//p0/sub:t0", "--nokeep_state_after_build"]);
    assert_eq!(o.code, Some(2));
    assert!(o.stderr.contains("--nokeep_state_after_build must never be sent to the main output base"));
    let o = env.run(&["query", "//p0/sub:t0", "--notrack_incremental_state"]);
    assert_eq!(o.code, Some(2));
    assert_eq!(env.ends().iter().filter(|e| e["lane_violation"].is_string()).count(), 3);
    let env = Env::mini("srv-lanes-off", &MiniGen::default(), r#"{"lane_assertions":false}"#);
    assert_eq!(env.run(&["query", "//p0/sub:t0", "--nokeep_state_after_build"]).code, Some(0));
}

#[test]
fn rules_script_exits_partial_output_and_crashes() {
    let scenario = r#"{"rules":[
        {"name":"oom2","when":{"command":["query"],"lane":"main","nth":2},"then":{"exit":33,"stop_after":3}},
        {"name":"ice","when":{"command":["query"],"patterns_contain":["//p3/"]},"then":{"exit":37}},
        {"name":"evict","when":{"command":["build"],"times":1},"then":{"exit":39}},
        {"name":"fail","when":{"command":["build"],"args_contain":["--define=x"]},"then":{"exit":1,"work":false,"stderr":"ERROR: scripted\n"}},
        {"name":"unattributable","when":{"command":["query"],"patterns_contain":["//p2/"]},"then":{"exit":2,"work":false}}
    ]}"#;
    let env = Env::mini("srv-rules", &MiniGen::default(), scenario);
    let q = |p: &str| env.run(&["query", p, "--output=label"]);
    assert_eq!(q("//p0/...").code, Some(0));
    let o = q("//p1/...");
    assert_eq!(o.code, Some(33), "nth=2");
    assert_eq!(o.lines().len(), 3, "stopped after 3 records");
    assert!(o.stderr.contains("ran out of memory"));
    let o = q("//p0/...");
    assert_eq!(o.code, Some(0));
    assert!(o.stderr.contains("Starting local Bazel server"), "server restarted after the OOM crash");
    let o = q("//p3/...");
    assert_eq!(o.code, Some(37));
    assert!(o.stderr.contains("FATAL: bazel crashed due to an internal error"));
    assert_eq!(o.lines().len(), 5, "exit after the full output");
    let o = q("//p2/...");
    assert_eq!(o.code, Some(2));
    assert!(o.stdout.is_empty());
    assert!(o.stderr.contains("ERROR: Unrecognized option"));
    let o = env.run(&["build", "//p0/sub:t0"]);
    assert_eq!(o.code, Some(39));
    assert!(o.stderr.contains("Build without the Bytes"));
    assert_eq!(env.run(&["build", "//p0/sub:t0"]).code, Some(0), "times=1");
    let o = env.run(&["build", "--define=x=1", "//p0/sub:t0"]);
    assert_eq!(o.code, Some(1));
    assert!(o.stderr.ends_with("ERROR: scripted\n"));
    let rules: Vec<String> = env.ends().iter().filter_map(|e| e["rule"].as_str().map(str::to_string)).collect();
    assert_eq!(rules, vec!["oom2", "ice", "unattributable", "evict", "fail"]);
}

#[test]
fn misc_commands() {
    let env = Env::mini("srv-misc", &MiniGen::default(), "{}");
    let o = env.run(&["version"]);
    assert!(o.stdout.starts_with("Build label: 8.2.0\n"));
    let o = env.run(&["--version"]);
    assert_eq!(o.stdout, "bazel 8.2.0\n");
    let mut env79 = Env::mini("srv-misc79", &MiniGen::default(), r#"{"version":"7.5.0"}"#);
    env79.extra_env.push(("USE_BAZEL_VERSION".into(), "9.3.3".into()));
    assert_eq!(env79.run(&["--version"]).stdout, "bazel 7.5.0\n", "scenario wins");
    let mut env9 = Env::mini("srv-misc9", &MiniGen::default(), "{}");
    env9.extra_env.push(("USE_BAZEL_VERSION".into(), "9.3.3".into()));
    assert_eq!(env9.run(&["info", "release"]).stdout, "release 9.3.3\n");
    assert_eq!(env.run(&["clean"]).code, Some(0));
    let o = env.run(&["clean", "--expunge"]);
    assert_eq!(o.code, Some(0));
    assert!(env.run(&["info", "release"]).stderr.contains("Starting"), "expunge stops the server");
    let o = env.run(&["frobnicate"]);
    assert_eq!(o.code, Some(2));
    assert!(o.stderr.contains("Command 'frobnicate' not found"));
    assert_eq!(env.run(&["cquery", "//p0/sub:t0"]).code, Some(0));
    // Outside a workspace.
    let mut c = env.command(&["build", "//x"]);
    c.current_dir(env.sb.path("tmp"));
    let o = c.output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("only supported from within a workspace"));
    // Scenario errors.
    let mut bad = Env::mini("srv-misc-bad", &MiniGen::default(), r#"{"nope":1}"#);
    assert_eq!(bad.run(&["info"]).code, Some(2));
    bad.scenario = "/no/such/scenario.json".into();
    assert!(bad.run(&["info"]).stderr.contains("scenario"));
    // .bazelrc startup options are honoured.
    std::fs::write(env.ws.join(".bazelrc"), "try-import %workspace%/.e2e.bazelrc\n").unwrap();
    let our2 = env.sb.path("our-rc");
    std::fs::write(env.ws.join(".e2e.bazelrc"), format!("startup --output_user_root={}\n", our2.display())).unwrap();
    let o = env.command(&["info", "output_base"]).output().unwrap();
    let ob = String::from_utf8_lossy(&o.stdout).trim().to_string();
    assert!(ob.starts_with(&std::fs::canonicalize(&our2).unwrap().display().to_string()), "{ob}");
}
