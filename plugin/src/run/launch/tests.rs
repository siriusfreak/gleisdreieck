use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, export_to_host, plugin};
use gd_runtest::ids::{ConfigKind, config_id};
use openidea_plugin::mock::MockHost;

const DATA: &str = "/openidea/plugin-data/mock/files";

fn foo_id() -> String {
    config_id(ConfigKind::Test, "//java/com/x:FooTest")
}

/// The per-root BEP file of a per-target config (`configs::root_bep_file`).
fn bep_of(root: &str, id: &str) -> String {
    let plain = ids::bep_file_for(id);
    format!("{DATA}/bep-run-{}-{}", persist::root_hash(root), plain.strip_prefix("bep-run-").unwrap())
}

fn key(id: &str) -> String {
    crate::run::tests::run_key(Some(ROOT), id)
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
    assert_eq!(pending.bep.as_deref(), Some(bep_of(ROOT, &id).as_str()));
    assert!(pending.args.ends_with(&["--test_filter=com.x.FooTest.testA$".to_string()]));
    // MRU (`v1/p/<h>/recent`) updated.
    assert_eq!(recent(ROOT), ["//java/com/x:FooTest"]);
    // A new tree for that config.
    assert!(p.test_xml.is_token(&key(&id), &op));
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
    assert_eq!(p.test_xml.get(&key(&config), "//java/com/x:FooTest", 1, 1), Some("/out/a1/test.xml"));
    // A second attempt (flaky) replaces the first; reads are throttled to every 2 s.
    let line2 = bep_test_result("//java/com/x:FooTest", 1, 2, "/out/a2/test.xml");
    host::fs::write_file(&bep, &format!("{started}\n{line1}\n{line2}\n")).unwrap();
    assert!(poll_live(&mut p, ROOT));
    assert_eq!(p.test_xml.get(&key(&config), "//java/com/x:FooTest", 1, 1), Some("/out/a1/test.xml"), "throttled");
    on_run_event(
        &mut p,
        "run-exited",
        &serde_json::json!({"id": op, "config": crate::run::full_config_id(&config), "status": 0, "killed": false})
            .to_string(),
        &ctx,
    );
    assert_eq!(p.test_xml.get(&key(&config), "//java/com/x:FooTest", 1, 1), Some("/out/a2/test.xml"), "final read");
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
    p.tests.insert(key(&id), gd_runtest::testtree::TestStreamParser::new());
    p.test_xml.insert(&key(&id), "//java/com/x:FooTest", 1, 1, 1, "/old/test.xml");
    let data = serde_json::json!({"id": "run-7", "config": crate::run::full_config_id(&id), "debug": false});
    on_run_event(&mut p, "run-started", &data.to_string(), &ctx);
    assert!(!p.tests.contains_key(&key(&id)), "a new parser for the new run");
    assert_eq!(p.test_xml.get(&key(&id), "//java/com/x:FooTest", 1, 1), None);
    let run = p.pending.get("run-7").unwrap();
    assert_eq!(run.labels, ["//java/com/x:FooTest"]);
    assert_eq!(run.mode, Some(Mode::Test));
    assert_eq!(run.bep.as_deref(), Some(bep_of(ROOT, &id).as_str()));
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

// ---------------------------------------------------------------- two windows on worktrees of one repository

const OTHER: &str = "/other";

/// A plugin with the sample index in `/project` and in `/other` (same labels, so the same config ids), both
/// exported; the invoking window is `/other`.
fn two_roots(host: &MockHost) -> Gleisdreieck {
    let mut p = plugin(ALL_CAPS);
    p.roots.insert(OTHER.to_string(), crate::state::ProjectUi::default());
    crate::run::testutil::load_index(&mut p, OTHER, crate::run::testutil::sample_targets());
    host.add_project(ROOT);
    host.set_project_root(Some(OTHER));
    // `/project` sorts first: the old `args_of(None, …)` lookup answered with it.
    crate::run::configs::execution_configurations(&mut p, ROOT);
    let other = crate::run::configs::execution_configurations(&mut p, OTHER);
    host.set_execution_configurations(other);
    p
}

#[test]
fn user_started_runs_belong_to_the_window_they_run_in_not_the_first_root_exporting_the_id() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = two_roots(&host);
    let ctx = host.invocation();
    let id = foo_id();
    assert_eq!(exported_root(&p, &id), None, "both roots export the id");
    let full = crate::run::full_config_id(&id);
    let data = serde_json::json!({"id": "run-b", "config": full, "debug": false});
    on_run_event(&mut p, "run-started", &data.to_string(), &ctx);
    let run = p.pending.get("run-b").unwrap();
    assert_eq!(run.root, OTHER);
    assert_eq!(run.bep.as_deref(), Some(bep_of(OTHER, &id).as_str()), "the window's own BEP file");
    assert_ne!(bep_of(OTHER, &id), bep_of(ROOT, &id), "two roots never share a BEP file");
    assert_eq!(p.test_xml.root_of(&crate::run::tests::run_key(Some(OTHER), &id)), Some(OTHER));
    // The test tree of that run resolves locations in the window's root (the host rejects the whole batch
    // otherwise).
    let events = crate::run::tests::parse(&mut p, &full, "//java/com/x:FooTest    PASSED in 0.1s\n");
    let start = events.iter().find_map(|e| match e {
        openidea_plugin::PluginTestEvent::SuiteStarted(s) => Some(s),
        _ => None,
    });
    let loc = start.and_then(|s| s.location.as_ref()).expect("target location");
    assert_eq!(loc.path, "/other/java/com/x/BUILD.bazel");
    // A run of the same label in the other window has its own parser state.
    host.set_project_root(Some(ROOT));
    let ctx_a = host.invocation();
    let data = serde_json::json!({"id": "run-a", "config": full, "debug": false});
    on_run_event(&mut p, "run-started", &data.to_string(), &ctx_a);
    assert_eq!(p.pending.get("run-a").unwrap().root, ROOT);
    assert!(
        p.tests.contains_key(&crate::run::tests::run_key(Some(OTHER), &id)),
        "starting the run in /project leaves /other's tree alone"
    );
    let events = crate::run::tests::parse(&mut p, &full, "//java/com/x:FooTest    PASSED in 0.1s\n");
    assert!(events.iter().any(|e| matches!(e, openidea_plugin::PluginTestEvent::SuiteStarted(s)
        if s.location.as_ref().is_some_and(|l| l.path == "/project/java/com/x/BUILD.bazel"))));
}

#[test]
fn reruns_of_selected_tests_use_the_windows_own_config_and_adhoc_runs() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = two_roots(&host);
    let id = foo_id();
    let paths = vec![vec!["//java/com/x:FooTest".to_string(), "com.x.FooTest".to_string(), "testA".to_string()]];
    let argv = crate::run::tests::select_tests(&mut p, &crate::run::full_config_id(&id), &paths).unwrap();
    assert!(argv.contains(&format!("--build_event_json_file={}", bep_of(OTHER, &id))), "{argv:?}");
    // Ad-hoc: a run in /project is not the base of a rerun in /other.
    host.set_project_root(Some(ROOT));
    let l = Launch::new(ROOT, Mode::Test, vec!["//go/pkg:pkg_test".into()]);
    host.set_execution_configurations(crate::run::configs::execution_configurations(&mut p, ROOT));
    p.exported.forget(ROOT);
    launch(&mut p, &host.invocation(), l).unwrap();
    host.set_project_root(Some(OTHER));
    let full = crate::run::full_config_id(ids::ADHOC_TEST);
    let started = serde_json::json!({"id": "run-b2", "config": full, "debug": false});
    on_run_event(&mut p, "run-started", &started.to_string(), &host.invocation());
    assert!(p.pending.get("run-b2").is_none(), "no ad-hoc run of /other to inherit from");
    let go = vec![vec!["//go/pkg:pkg_test".to_string(), "TestA".to_string()]];
    let argv = crate::run::tests::select_tests(&mut p, &full, &go).unwrap();
    let a_bep = p.pending.newest_in(ROOT, ids::ADHOC_TEST).unwrap().bep.clone().unwrap();
    assert!(!argv.contains(&format!("--build_event_json_file={a_bep}")), "not /project's run: {argv:?}");
}

#[test]
fn reruns_of_one_adhoc_tab_never_take_another_tabs_test_args() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    p.exported.forget(ROOT);
    let ctx = host.invocation();
    // Tab 1: a JVM test; tab 2 (newer): a pytest gutter run of one function.
    launch(&mut p, &ctx, Launch::new(ROOT, Mode::Test, vec!["//java/com/x:FooTest".into()])).unwrap();
    let py = gd_runtest::filter::FilterArgs { test_args: vec!["py/test_mod.py::test_x".into()], ..Default::default() };
    let l = Launch::new(ROOT, Mode::Test, vec!["//py:test_mod".into()]).with_filter(py);
    let Launched::Run { op: py_op, .. } = launch(&mut p, &ctx, l).unwrap() else { panic!() };
    let py_args = p.pending.get(&py_op).unwrap().args.clone();
    assert!(py_args.iter().any(|a| a == "--test_arg=py/test_mod.py::test_x"), "{py_args:?}");
    // Rerun Failed in tab 1.
    let full = crate::run::full_config_id(ids::ADHOC_TEST);
    let paths = vec![vec!["//java/com/x:FooTest".to_string(), "com.x.FooTest".to_string(), "testA".to_string()]];
    let argv = crate::run::tests::select_tests(&mut p, &full, &paths).unwrap();
    assert_eq!(argv[..2], ["test".to_string(), "//java/com/x:FooTest".to_string()]);
    assert!(!argv.iter().any(|a| a.starts_with("--test_arg=")), "{argv:?}");
    assert!(!argv.iter().any(|a| a.contains("PYTEST_ADDOPTS")), "{argv:?}");
    assert!(argv.contains(&"--test_filter=com.x.FooTest.testA$".to_string()), "{argv:?}");
    let py_bep = p.pending.get(&py_op).unwrap().bep.clone().unwrap();
    assert!(!argv.contains(&format!("--build_event_json_file={py_bep}")), "not the other run's BEP slot: {argv:?}");
    // The rerun's run-started records exactly that argv (labels, BEP file).
    let started = serde_json::json!({"id": "run-r", "config": full, "debug": false});
    on_run_event(&mut p, "run-started", &started.to_string(), &ctx);
    let rerun = p.pending.get("run-r").unwrap();
    assert_eq!(rerun.args, argv);
    assert_eq!(rerun.labels, ["//java/com/x:FooTest"]);
    // A label no run covers: built afresh (settings, language env, a new BEP slot), no stale flags.
    let go = vec![vec!["//go/pkg:pkg_test".to_string(), "TestA".to_string()]];
    let argv = crate::run::tests::select_tests(&mut p, &full, &go).unwrap();
    assert_eq!(argv[..2], ["test".to_string(), "//go/pkg:pkg_test".to_string()]);
    assert!(argv.contains(&"--test_env=GO_TEST_WRAP_TESTV=1".to_string()), "{argv:?}");
    assert!(!argv.iter().any(|a| a.starts_with("--test_arg=") || a.contains("PYTEST_ADDOPTS")), "{argv:?}");
}

#[test]
fn launches_empty_a_stale_bep_file_unless_a_live_run_writes_it() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let ctx = host.invocation();
    let bep = bep_of(ROOT, &foo_id());
    let old = bep_test_result("//java/com/x:FooTest", 1, 1, "/out/old/test.xml");
    host::fs::write_file(&bep, &format!("{old}\n")).unwrap();
    let Launched::Run { op, .. } =
        launch(&mut p, &ctx, Launch::new(ROOT, Mode::Test, vec!["//java/com/x:FooTest".into()])).unwrap()
    else {
        panic!()
    };
    assert_eq!(host::fs::read_file(&bep).unwrap(), "", "the previous run's events are gone");
    assert!(p.pending.get(&op).unwrap().live);
    // While that run is live a second launch leaves its file alone.
    host::fs::write_file(&bep, &format!("{old}\n")).unwrap();
    launch(&mut p, &ctx, Launch::new(ROOT, Mode::Test, vec!["//java/com/x:FooTest".into()])).unwrap();
    assert!(!host::fs::read_file(&bep).unwrap().is_empty());
}

#[test]
fn output_streams_are_bounded() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let ctx = host.invocation();
    for i in 0..(MAX_STREAMS + 8) {
        let out = serde_json::json!({
            "runId": format!("run-{i}"),
            "configId": crate::run::full_config_id("bz-adhoc-build"),
            "stream": "stdout",
            "text": "INFO: nothing\n"
        });
        on_run_event(&mut p, "run-output", &out.to_string(), &ctx);
    }
    assert_eq!(p.pending.streams.len(), MAX_STREAMS);
    assert!(!p.pending.streams.contains_key("run-0"), "the oldest went first");
    assert!(p.pending.streams.contains_key(&format!("run-{}", MAX_STREAMS + 7)));
}

#[test]
fn plugin_jobs_arm_the_roots_tick_only_from_its_own_window() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let tick = format!("{}{}", crate::events::TICK_TIMER_PREFIX, persist::root_hash(ROOT));
    // From another window: queued, but the tick is left to the root's own window.
    host.set_project_root(Some("/elsewhere"));
    let req = || gd_engine::Request::Command {
        args: vec!["build".into(), "//java/com/x:app".into()],
        title: "bazel build".into(),
        channel: BUILD_CHANNEL.into(),
        diagnostics: true,
    };
    crate::hostio::set_capabilities(&p.caps);
    submit(&mut p, &host.invocation(), ROOT, req()).unwrap();
    assert!(p.engine.busy(ROOT));
    assert!(!host.timers().contains_key(&tick), "{:?}", host.timers());
    host.set_project_root(Some(ROOT));
    submit(&mut p, &host.invocation(), ROOT, req()).unwrap();
    assert!(host.timers().contains_key(&tick), "{:?}", host.timers());
}

mod daemon_bep {
    use super::*;
    use crate::run::launch::remote::testkit::{RUNS_DIR, daemon_plugin, peer};
    use gd_proto::methods::{self as m, Method};
    use gd_proto::testkit::Script;

    fn remote_run(bep: &str, exited_ms: Option<u64>) -> PendingRun {
        PendingRun {
            root: ROOT.into(),
            config: "bz-adhoc-test".into(),
            bep: Some(bep.into()),
            live: exited_ms.is_none(),
            remote: Some(RemoteBep { exited_ms, ..RemoteBep::default() }),
            ..PendingRun::default()
        }
    }

    #[test]
    fn a_poll_in_flight_when_the_after_exit_window_closes_is_still_claimed() {
        let peer = peer();
        // The daemon never sees the end of this BEP (a killed Bazel).
        peer.on(m::RunBepPoll::NAME, |_| {
            Script::reply(&gd_proto::RunBepPage { next: 10, ..Default::default() }).after(5)
        });
        let mut d = daemon_plugin(peer, 0);
        let p = &mut d.p;
        let bep = format!("{RUNS_DIR}/x-adhoc-0.json");
        p.pending.insert("op1", remote_run(&bep, Some(crate::run::now_ms())));
        assert!(poll_live(p, ROOT));
        assert!(p.pending.get("op1").unwrap().remote.as_ref().unwrap().inflight.is_some());
        // The window closes before the reply is claimed.
        if let Some(rb) = p.pending.runs.get_mut("op1").and_then(|r| r.remote.as_mut()) {
            rb.exited_ms = Some(crate::run::now_ms() - REMOTE_AFTER_EXIT_MS - 1);
        }
        d.peer.advance(10);
        poll_live(p, ROOT);
        assert!(p.pending.get("op1").unwrap().remote.as_ref().unwrap().inflight.is_none());
        assert_eq!(d.client.with(|c| c.stashed_bytes()), 0, "no reply left in the stash");
        assert_eq!(d.client.with(|c| c.pending_count()), 0);
        assert!(!poll_live(p, ROOT));
        assert_eq!(
            d.peer.methods().iter().filter(|m| *m == m::RunBepPoll::NAME).count(),
            1,
            "no poll after the window"
        );
    }

    #[test]
    fn a_rerun_of_the_same_bep_file_stops_the_previous_run_s_polls() {
        let peer = peer();
        peer.on(m::RunBepPoll::NAME, |_| {
            Script::reply(&gd_proto::RunBepPage {
                results: vec![gd_proto::TestResultWire {
                    label: "//a:t".into(),
                    status: "PASSED".into(),
                    shard: 1,
                    run: 1,
                    attempt: 1,
                    xml: Some(Vec::new()),
                }],
                next: 10,
                ..Default::default()
            })
            .after(5)
        });
        let mut d = daemon_plugin(peer, 0);
        let p = &mut d.p;
        let bep = format!("{RUNS_DIR}/x-adhoc-0.json");
        p.pending.insert("old", remote_run(&bep, Some(crate::run::now_ms())));
        assert!(poll_live(p, ROOT));
        // The rerun writes the same file: the old run stops; its poll in flight is claimed and dropped.
        p.pending.insert("new", remote_run(&bep, None));
        assert!(p.pending.get("old").unwrap().remote.as_ref().unwrap().finished);
        let key = crate::run::tests::run_key(Some(ROOT), "bz-adhoc-test");
        d.peer.advance(10);
        poll_live(p, ROOT);
        assert!(p.pending.get("old").unwrap().remote.as_ref().unwrap().inflight.is_none());
        assert!(p.test_xml.inline(&key, "//a:t", 1, 1).is_none(), "the old run's page is dropped");
        let _ = m::RunBepPoll::NAME;
    }
}
