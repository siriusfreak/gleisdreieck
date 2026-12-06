use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, export_to_host, plugin};
use gd_runtest::ids::{ConfigKind, config_id};
use openidea_plugin::mock::MockHost;

const DATA: &str = "/openidea/plugin-data/mock/files";

fn foo_id() -> String {
    config_id(ConfigKind::Test, "//java/com/x:FooTest")
}

#[test]
fn a_listed_per_target_config_is_started_with_the_filter_only() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let f = gd_runtest::filter::FilterArgs { test_filter: Some("com.x.FooTest.testA$".into()), ..Default::default() };
    let l = Launch::new(ROOT, Mode::Test, vec!["//java/com/x:FooTest".into()]).with_filter(f);
    let r = launch(&mut p, &host.invocation(), l).unwrap();
    let id = foo_id();
    let Launched::Run { op, config } = r else { panic!("{r:?}") };
    assert_eq!(config, id);
    let runs = host.configuration_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].1, id);
    assert_eq!(runs[0].2, ["--test_filter=com.x.FooTest.testA$"]);
    assert!(!runs[0].3, "never debug");
    let pending = p.pending.get(&op).unwrap();
    assert_eq!(pending.labels, ["//java/com/x:FooTest"]);
    assert_eq!(pending.bep.as_deref(), Some(format!("{DATA}/{}", ids::bep_file_for(&id)).as_str()));
    assert!(pending.args.ends_with(&["--test_filter=com.x.FooTest.testA$".to_string()]));
    // MRU (`v1/p/<h>/recent`) updated.
    assert_eq!(recent(ROOT), ["//java/com/x:FooTest"]);
    // A new tree for that config.
    assert!(p.test_xml.is_token(&id, &op));
}

#[test]
fn unlisted_targets_use_the_adhoc_config_with_the_full_argv() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    p.exported.forget(ROOT);
    let r =
        launch(&mut p, &host.invocation(), Launch::new(ROOT, Mode::Test, vec!["//go/pkg:pkg_test".into()])).unwrap();
    assert!(matches!(r, Launched::Run { ref config, .. } if config == "bz-adhoc-test"), "{r:?}");
    let runs = host.configuration_runs();
    assert_eq!(runs[0].1, "bz-adhoc-test");
    let args = &runs[0].2;
    assert_eq!(args[..2], ["test".to_string(), "//go/pkg:pkg_test".to_string()]);
    assert!(args.contains(&format!("--build_event_json_file={DATA}/bep-run-adhoc-0.json")), "{args:?}");
    assert!(args.contains(&"--test_output=all".to_string()));
    assert!(args.contains(&"--color=yes".to_string()));
    // Go: the language env of the export (GO_TEST_WRAP_TESTV).
    assert!(args.contains(&"--test_env=GO_TEST_WRAP_TESTV=1".to_string()), "{args:?}");
    // The next ad-hoc run uses the next BEP slot.
    launch(&mut p, &host.invocation(), Launch::new(ROOT, Mode::Run, vec!["//java/com/x:app".into()])).unwrap();
    let runs = host.configuration_runs();
    assert_eq!(runs[1].1, "bz-adhoc-run");
    assert!(runs[1].2.contains(&format!("--build_event_json_file={DATA}/bep-run-adhoc-1.json")));
}

#[test]
fn run_anything_argv_is_verbatim_with_the_bep_before_the_separator() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let raw: Vec<String> = ["run", "//java/com/x:app", "-c", "opt", "--", "--port=1"].map(String::from).to_vec();
    let mut l = Launch::new(ROOT, Mode::Run, vec!["//java/com/x:app".into()]);
    l.raw = Some(raw);
    launch(&mut p, &host.invocation(), l).unwrap();
    let runs = host.configuration_runs();
    assert_eq!(runs[0].1, "bz-adhoc-run", "verbatim argv never uses the per-target config");
    assert_eq!(
        runs[0].2,
        [
            "run",
            "//java/com/x:app",
            "-c",
            "opt",
            &format!("--build_event_json_file={DATA}/bep-run-adhoc-0.json"),
            "--",
            "--port=1"
        ]
    );
}

#[test]
fn not_found_falls_back_to_adhoc_then_to_a_plugin_job() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    // The export ran (ids remembered) but the IDE has not listed anything yet: every start_run is NotFound.
    crate::run::configs::execution_configurations(&mut p, ROOT);
    let r = launch(&mut p, &host.invocation(), Launch::new(ROOT, Mode::Test, vec!["//java/com/x:FooTest".into()]));
    assert!(host.configuration_runs().is_empty());
    match r {
        Ok(Launched::Job(_)) => assert!(p.engine.busy(ROOT)),
        Ok(other) => panic!("{other:?}"),
        // Until the host I/O of 13c is wired the engine refuses the job; it must not be NotFound.
        Err(e) => assert!(!matches!(e, Error::NotFound(_)), "{e:?}"),
    }
}

#[test]
fn other_start_errors_are_returned() {
    let host = MockHost::install().with_capabilities(&["project.read"]);
    let mut p = plugin(&["project.read", "process:bazel"]);
    // The mock refuses `process:bazel` → Denied (not a fallback case).
    host.set_execution_configurations(crate::run::configs::execution_configurations(&mut p, ROOT));
    let r = launch(&mut p, &host.invocation(), Launch::new(ROOT, Mode::Run, vec!["//java/com/x:app".into()]));
    assert!(matches!(r, Err(Error::Denied(_))), "{r:?}");
    // Without any program grant nothing is attempted.
    let mut q = plugin(&["project.read"]);
    let r = launch(&mut q, &host.invocation(), Launch::new(ROOT, Mode::Run, vec!["//java/com/x:app".into()]));
    assert!(matches!(r, Err(Error::Failed(ref m)) if m.contains("process:bazel")), "{r:?}");
}

#[test]
fn recent_list_is_mru_bounded_and_skips_non_runnable_labels() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let ctx = host.invocation();
    push_recent(&mut p, &ctx, ROOT, &["//java/com/x:app".into()]);
    push_recent(&mut p, &ctx, ROOT, &["//java/com/x:FooTest".into(), "//java/com/x:lib".into(), "//x/...".into()]);
    push_recent(&mut p, &ctx, ROOT, &["//java/com/x:app".into()]);
    assert_eq!(recent(ROOT), ["//java/com/x:app", "//java/com/x:FooTest"]);
    let key = persist::keys::recent(&persist::root_hash(ROOT));
    let many: Vec<String> = (0..60).map(|i| format!("//x:t{i}")).collect();
    host::storage::set(&key, &serde_json::to_string(&many).unwrap()).unwrap();
    push_recent(&mut p, &ctx, ROOT, &["//java/com/x:app".into()]);
    let r = recent(ROOT);
    assert_eq!(r.len(), MAX_RECENT);
    assert_eq!(r[0], "//java/com/x:app");
}

fn bep_test_result(label: &str, shard: u32, attempt: u32, xml: &str) -> String {
    serde_json::json!({
        "id": {"testResult": {"label": label, "run": 1, "shard": shard, "attempt": attempt}},
        "testResult": {"testActionOutput": [{"name": "test.xml", "uri": format!("file://{xml}")}], "status": "PASSED"}
    })
    .to_string()
}

#[test]
fn live_runs_read_their_bep_for_test_xml_locations_and_exit_drops_them() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let ctx = host.invocation();
    let r = launch(&mut p, &ctx, Launch::new(ROOT, Mode::Test, vec!["//java/com/x:FooTest".into()])).unwrap();
    let Launched::Run { op, config } = r else { panic!() };
    let bep = p.pending.get(&op).unwrap().bep.clone().unwrap();
    let started = r#"{"id":{"started":{}},"started":{"uuid":"u","buildToolVersion":"8.2.0","command":"test"}}"#;
    let line1 = bep_test_result("//java/com/x:FooTest", 1, 1, "/out/a1/test.xml");
    host::fs::write_file(&bep, &format!("{started}\n{line1}\n")).unwrap();
    on_run_event(
        &mut p,
        "run-started",
        &serde_json::json!({"id": op, "config": crate::run::full_config_id(&config), "debug": false}).to_string(),
        &ctx,
    );
    assert!(poll_live(&mut p, ROOT));
    assert_eq!(p.test_xml.get(&config, "//java/com/x:FooTest", 1, 1), Some("/out/a1/test.xml"));
    // A second attempt (flaky) replaces the first; reads are throttled to every 2 s.
    let line2 = bep_test_result("//java/com/x:FooTest", 1, 2, "/out/a2/test.xml");
    host::fs::write_file(&bep, &format!("{started}\n{line1}\n{line2}\n")).unwrap();
    assert!(poll_live(&mut p, ROOT));
    assert_eq!(p.test_xml.get(&config, "//java/com/x:FooTest", 1, 1), Some("/out/a1/test.xml"), "throttled");
    on_run_event(
        &mut p,
        "run-exited",
        &serde_json::json!({"id": op, "config": crate::run::full_config_id(&config), "status": 0, "killed": false})
            .to_string(),
        &ctx,
    );
    assert_eq!(p.test_xml.get(&config, "//java/com/x:FooTest", 1, 1), Some("/out/a2/test.xml"), "final read");
    assert!(!p.pending.get(&op).unwrap().live, "kept (for reruns) but no longer live");
    assert!(!poll_live(&mut p, ROOT));
}

#[test]
fn ended_adhoc_runs_can_be_rerun_and_reruns_inherit_their_context() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    p.exported.forget(ROOT);
    let ctx = host.invocation();
    let r = launch(&mut p, &ctx, Launch::new(ROOT, Mode::Test, vec!["//go/pkg:pkg_test".into()])).unwrap();
    let Launched::Run { op, config } = r else { panic!() };
    assert_eq!(config, ids::ADHOC_TEST);
    let bep = p.pending.get(&op).unwrap().bep.clone();
    let full = crate::run::full_config_id(&config);
    let exited = serde_json::json!({"id": op, "config": full, "status": 3, "killed": false});
    on_run_event(&mut p, "run-exited", &exited.to_string(), &ctx);
    // Rerun of a failed case after the run ended (the IDE calls select_tests then).
    let go = vec![vec!["//go/pkg:pkg_test".to_string(), "TestA".to_string()]];
    let argv = crate::run::tests::select_tests(&mut p, &full, &go).expect("argv of the ended run");
    assert!(argv.contains(&"--test_filter=^TestA$".to_string()), "{argv:?}");
    // The rerun's run-started (an op the plugin did not launch) inherits root, argv and BEP file.
    let started = serde_json::json!({"id": "run-99", "config": full, "debug": false});
    on_run_event(&mut p, "run-started", &started.to_string(), &ctx);
    let rerun = p.pending.get("run-99").unwrap();
    assert_eq!(rerun.root, ROOT);
    assert_eq!(rerun.labels, ["//go/pkg:pkg_test"]);
    assert_eq!(rerun.mode, Some(Mode::Test));
    assert_eq!(rerun.bep, bep);
    assert!(crate::run::tests::select_tests(&mut p, &full, &go).is_some(), "a second rerun works too");
}

#[test]
fn user_started_runs_of_exported_configs_get_a_fresh_tree_and_bep_tracking() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let ctx = host.invocation();
    let id = foo_id();
    p.tests.insert(id.clone(), gd_runtest::testtree::TestStreamParser::new());
    p.test_xml.insert(&id, "//java/com/x:FooTest", 1, 1, 1, "/old/test.xml");
    let data = serde_json::json!({"id": "run-7", "config": crate::run::full_config_id(&id), "debug": false});
    on_run_event(&mut p, "run-started", &data.to_string(), &ctx);
    assert!(!p.tests.contains_key(&id), "a new parser for the new run");
    assert_eq!(p.test_xml.get(&id, "//java/com/x:FooTest", 1, 1), None);
    let run = p.pending.get("run-7").unwrap();
    assert_eq!(run.labels, ["//java/com/x:FooTest"]);
    assert_eq!(run.mode, Some(Mode::Test));
    assert_eq!(run.bep.as_deref(), Some(format!("{DATA}/{}", ids::bep_file_for(&id)).as_str()));
    // Other plugins' runs are ignored.
    on_run_event(&mut p, "run-started", r#"{"id":"run-8","config":"plugin:other:bz-t-1","debug":false}"#, &ctx);
    assert!(p.pending.get("run-8").is_none());
    // Garbage is ignored.
    on_run_event(&mut p, "run-started", "{not json", &ctx);
    on_run_event(&mut p, "run-exited", r#"{"id":"run-404","config":"x","status":1,"killed":false}"#, &ctx);
}

#[test]
fn run_output_of_our_configs_feeds_the_diagnostics_stream() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let ctx = host.invocation();
    let out = serde_json::json!({
        "runId": "run-3",
        "configId": crate::run::full_config_id("bz-adhoc-build"),
        "stream": "stderr",
        "text": "java/com/x/Lib.java:3: error: cannot find symbol\n"
    });
    on_run_event(&mut p, "run-output", &out.to_string(), &ctx);
    let s = p.pending.streams.get("run-3").expect("stream state");
    assert_eq!(s.root, ROOT);
    on_run_event(&mut p, "run-exited", r#"{"id":"run-3","config":"x","status":1,"killed":false}"#, &ctx);
    assert!(!p.pending.streams.contains_key("run-3"));
    // Another plugin's run output is ignored.
    let other = serde_json::json!({"runId": "run-4", "configId": "plugin:x:y", "stream": "stdout", "text": "a\n"});
    on_run_event(&mut p, "run-output", &other.to_string(), &ctx);
    assert!(!p.pending.streams.contains_key("run-4"));
}

#[test]
fn pending_runs_are_bounded() {
    let mut pend = Pending::default();
    for i in 0..(MAX_PENDING + 5) {
        pend.insert(&format!("op-{i}"), PendingRun { config: "bz-adhoc-test".into(), ..PendingRun::default() });
    }
    assert_eq!(pend.runs().len(), MAX_PENDING);
    assert!(pend.get("op-0").is_none());
    assert_eq!(pend.newest_of("bz-adhoc-test").map(|r| r.seq), Some((MAX_PENDING + 5) as u64));
    pend.forget_root("");
    assert!(pend.runs().is_empty());
}

#[test]
fn ours_recognises_full_short_and_saved_ids() {
    assert_eq!(ours("plugin:gleisdreieck.bazel:bz-t-0123456789abcdef"), Some("bz-t-0123456789abcdef"));
    assert_eq!(ours("bz-adhoc-test"), Some("bz-adhoc-test"));
    assert_eq!(ours("plugin:gleisdreieck.bazel:bazel:abcd1234"), Some("bazel:abcd1234"));
    assert_eq!(ours("plugin:other.plugin:bz-t-1"), None);
    assert_eq!(ours("app"), None);
}
