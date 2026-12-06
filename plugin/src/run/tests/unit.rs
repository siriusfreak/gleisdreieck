use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, export_to_host, load_index, plugin, summary};
use crate::state::{CapSet, ProjectUi};
use openidea_plugin::mock::MockHost;
use std::collections::BTreeSet;

const ML: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../fixtures/recorded/bazel-8.2.0/ws-multilang");
const WS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../fixtures/ws-multilang");
const ADHOC: &str = "bz-adhoc-test";

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// A plugin for the ws-multilang Java tests (`//java:test`, `//java:failing_test`).
fn java_plugin(host: &MockHost) -> Gleisdreieck {
    let mut p = Gleisdreieck {
        caps: CapSet::from_capabilities(&ALL_CAPS.iter().map(|c| (*c).to_string()).collect::<Vec<_>>()),
        ..Default::default()
    };
    p.roots.insert(ROOT.to_string(), ProjectUi::default());
    let mut t = summary("//java:test", "java_test", 20, &["java/com/example/multilang/LibTest.java"]);
    t.test_class = Some("com.example.multilang.LibTest".into());
    let mut f = summary("//java:failing_test", "java_test", 32, &["java/com/example/multilang/FailingTest.java"]);
    f.test_class = Some("com.example.multilang.FailingTest".into());
    load_index(&mut p, ROOT, vec![t, f]);
    for name in ["LibTest", "FailingTest"] {
        let rel = format!("java/com/example/multilang/{name}.java");
        host.add_file(&rel, &read(&format!("{WS}/{rel}")));
    }
    p
}

/// Feeds a console transcript the way the IDE does: whole lines, chunks of ≤ 16 000 characters.
fn feed_console(p: &mut Gleisdreieck, config: &str, text: &str) -> Vec<PluginTestEvent> {
    let mut out = Vec::new();
    let mut chunk = String::new();
    for line in text.lines() {
        if chunk.len() + line.len() + 1 > 16_000 {
            out.extend(parse(p, config, &chunk));
            chunk.clear();
        }
        chunk.push_str(line);
        chunk.push('\n');
    }
    if !chunk.is_empty() {
        out.extend(parse(p, config, &chunk));
    }
    out
}

/// Parents before children, every node started once, statuses only for started nodes, locations in the root.
fn check_tree(events: &[PluginTestEvent]) -> BTreeSet<String> {
    let mut started = BTreeSet::new();
    for e in events {
        match e {
            PluginTestEvent::SuiteStarted(s) | PluginTestEvent::TestStarted(s) => {
                if let Some(parent) = &s.parent {
                    assert!(started.contains(parent), "{} before its parent {parent}", s.id);
                }
                assert!(started.insert(s.id.clone()), "{} started twice", s.id);
                if let Some(l) = &s.location {
                    assert!(l.path.starts_with("/project/"), "{l:?}");
                }
            }
            PluginTestEvent::Passed(TestPassed { id, .. })
            | PluginTestEvent::Failed(TestFailed { id, .. })
            | PluginTestEvent::Skipped(TestSkipped { id, .. })
            | PluginTestEvent::Output(TestOutput { id, .. }) => assert!(started.contains(id), "status of {id}"),
            PluginTestEvent::Other { .. } => {}
        }
    }
    started
}

fn start_of<'a>(events: &'a [PluginTestEvent], id: &str) -> &'a TestStart {
    events
        .iter()
        .find_map(|e| match e {
            PluginTestEvent::SuiteStarted(s) | PluginTestEvent::TestStarted(s) if s.id == id => Some(s),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{id} not started"))
}

#[test]
fn java_run_builds_the_tree_from_console_and_bep_test_xml() {
    let host = MockHost::install().with_capabilities(&[ALL_CAPS, &["fs.read:/out"]].concat());
    let mut p = java_plugin(&host);
    new_run(&mut p, ADHOC, ROOT);
    host.add_external_file("/out/test/test.xml", &read(&format!("{ML}/testlogs/java/java/test/test.xml")));
    host.add_external_file("/out/failing/test.xml", &read(&format!("{ML}/testlogs/java/java/failing_test/test.xml")));
    let key = run_key(Some(ROOT), ADHOC);
    p.test_xml.insert(&key, "//java:test", 1, 1, 1, "/out/test/test.xml");
    p.test_xml.insert(&key, "//java:failing_test", 1, 1, 1, "/out/failing/test.xml");
    let events = feed_console(
        &mut p,
        &format!("plugin:gleisdreieck.bazel:{ADHOC}"),
        &read(&format!("{ML}/test-output/java.txt")),
    );
    let ids = check_tree(&events);
    assert!(ids.contains("T://java:test") && ids.contains("T://java:failing_test"), "{ids:?}");
    // Passing Java cases exist only in test.xml (the JUnit4 runner prints dots).
    let case = "C://java:test:com.example.multilang.LibTest:joinsParts";
    assert!(ids.contains(case), "{ids:?}");
    // Locations: the target at its BUILD line, the case at its method in the scanned source.
    let t = start_of(&events, "T://java:test");
    let tl = t.location.as_ref().unwrap();
    assert_eq!((tl.path.as_str(), tl.range.start.line), ("/project/java/BUILD.bazel", 19));
    let c = start_of(&events, case);
    let cl = c.location.as_ref().expect("case location");
    assert_eq!(cl.path, "/project/java/com/example/multilang/LibTest.java");
    let src = read(&format!("{WS}/java/com/example/multilang/LibTest.java"));
    let want = src.lines().position(|l| l.contains("void joinsParts")).unwrap() as u32;
    assert_eq!(cl.range.start.line, want);
    // The failure with expected/actual.
    let failed = events.iter().find_map(|e| match e {
        PluginTestEvent::Failed(f) if f.id.ends_with(":fails") => Some(f),
        _ => None,
    });
    let failed = failed.expect("failed case");
    assert_eq!((failed.expected.as_deref(), failed.actual.as_deref()), (Some("5"), Some("4")));
    assert!(events.iter().any(|e| matches!(e, PluginTestEvent::Failed(f) if f.id == "T://java:failing_test")));
    // The final line finished the run.
    assert!(p.test_xml.configs.get(&key).unwrap().finished);
}

#[test]
fn without_test_xml_the_java_tree_has_targets_and_failed_cases() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = java_plugin(&host);
    let events = feed_console(&mut p, ADHOC, &read(&format!("{ML}/test-output/java.txt")));
    let ids = check_tree(&events);
    assert!(ids.contains("T://java:test"));
    assert!(!ids.iter().any(|i| i.contains("joinsParts")), "{ids:?}");
    assert!(ids.iter().any(|i| i.ends_with(":fails")), "{ids:?}");
}

#[test]
fn every_recorded_transcript_gives_a_valid_tree_in_any_chunking() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    for ws in ["ws-minimal", "ws-multilang"] {
        let dir = format!("{ML}/../{ws}/test-output");
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let text = read(path.to_str().unwrap());
            let mut p = plugin(ALL_CAPS);
            let whole = check_tree(&feed_console(&mut p, ADHOC, &text));
            assert!(!whole.is_empty(), "{path:?}");
            // Split into small arbitrary pieces (partial lines included).
            let mut q = plugin(ALL_CAPS);
            let mut events = Vec::new();
            let bytes: Vec<char> = text.chars().collect();
            for piece in bytes.chunks(97) {
                events.extend(parse(&mut q, ADHOC, &piece.iter().collect::<String>()));
            }
            let pieces = check_tree(&events);
            assert_eq!(whole, pieces, "{path:?}");
        }
    }
}

#[test]
fn mutated_transcripts_never_panic() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let text = read(&format!("{ML}/test-output/go-testv.txt"));
    for (i, m) in gd_core::testutil::mutate(&text, 7, 40).into_iter().enumerate() {
        let mut p = plugin(ALL_CAPS);
        let _ = parse(&mut p, ADHOC, &m);
        let _ = parse(&mut p, ADHOC, "\u{0}\u{1b}[31m==================== Test output for //x:\n");
        assert!(p.tests.contains_key(&run_key(Some(ROOT), ADHOC)), "mutation {i}");
    }
}

#[test]
fn a_finished_config_restarts_at_the_next_invocation() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let text = "//go/pkg:pkg_test    PASSED in 0.1s\nExecuted 1 out of 1 test: 1 test passes.\n";
    let first = check_tree(&parse(&mut p, ADHOC, text));
    assert!(first.contains("T://go/pkg:pkg_test"));
    // Same parser: the target node is not started again.
    let again = parse(&mut p, ADHOC, "INFO: Analyzed 1 target\n");
    assert!(again.is_empty());
    // A new invocation in the same config: a fresh tree.
    let next = parse(&mut p, ADHOC, &format!("INFO: Invocation ID: 1234\n{text}"));
    assert!(check_tree(&next).contains("T://go/pkg:pkg_test"));
}

#[test]
fn select_tests_uses_the_exported_args_or_the_newest_adhoc_run() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let id = gd_runtest::ids::config_id(gd_runtest::ids::ConfigKind::Test, "//java/com/x:FooTest");
    let paths = vec![vec!["//java/com/x:FooTest".to_string(), "com.x.FooTest".to_string(), "testA".to_string()]];
    let argv = select_tests(&mut p, &crate::run::full_config_id(&id), &paths).unwrap();
    assert_eq!(argv[..2], ["test".to_string(), "//java/com/x:FooTest".to_string()]);
    assert!(argv.contains(&"--test_filter=com.x.FooTest.testA$".to_string()), "{argv:?}");
    assert!(argv.iter().any(|a| a.starts_with("--build_event_json_file=")), "base flags kept: {argv:?}");
    // Ad-hoc without any run (e.g. after a restart): a fresh argv for the selected labels.
    let fresh = select_tests(&mut p, ADHOC, &paths).expect("argv built afresh");
    assert_eq!(fresh[..2], ["test".to_string(), "//java/com/x:FooTest".to_string()]);
    assert!(fresh.contains(&"--test_filter=com.x.FooTest.testA$".to_string()), "{fresh:?}");
    assert!(fresh.iter().any(|a| a.starts_with("--build_event_json_file=") && a.contains("bep-run-adhoc-")));
    // Ad-hoc: the newest run of the selected labels is the base.
    let l = crate::run::launch::Launch::new(ROOT, gd_runtest::argv::Mode::Test, vec!["//go/pkg:pkg_test".into()]);
    p.exported.forget(ROOT);
    crate::run::launch::launch(&mut p, &host.invocation(), l).unwrap();
    let go = vec![vec!["//go/pkg:pkg_test".to_string(), "TestA".to_string(), "sub".to_string()]];
    let argv = select_tests(&mut p, ADHOC, &go).unwrap();
    assert!(argv.contains(&"--test_filter=^TestA$/^sub$".to_string()), "{argv:?}");
    // Mixed languages cannot be expressed.
    let mixed = vec![paths[0].clone(), go[0].clone()];
    assert_eq!(select_tests(&mut p, ADHOC, &mixed), None);
}

#[test]
fn locations_outside_the_root_and_without_index_are_omitted() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let p = plugin(ALL_CAPS);
    let state = p.engine.project(ROOT);
    let mut xml = BTreeMap::new();
    let mut scans = ScanCache::default();
    let mut l = Lookup {
        config: ADHOC,
        root: Some(ROOT),
        ws_root: Some(ROOT.to_string()),
        index: state.map(|s| &s.index),
        testlogs: None,
        xml: &mut xml,
        scans: &mut scans,
        reads_left: READS_PER_CALL,
        bep: None,
    };
    assert_eq!(l.location("//java/com/x:FooTest", Some("S"), Some("c"), Some(("../../etc/passwd", 3))), None);
    assert_eq!(
        l.location("//java/com/x:FooTest", Some("S"), Some("c"), Some(("java/com/x/FooTest.java", 3))),
        Some(("/project/java/com/x/FooTest.java".to_string(), 2))
    );
    assert_eq!(l.location("//nowhere:x", None, None, None), None);
    // Unreadable sources cost a read each (the rejected hint above fell back to the sources too); at most
    // READS_PER_CALL per call, then no more reads.
    assert_eq!(l.location("//java/com/x:FooTest", Some("com.x.FooTest"), Some("testA"), None), None);
    assert_eq!(l.reads_left, 0);
    assert_eq!(l.location("//java/com/x:BarTest", Some("com.x.BarTest"), Some("testA"), None), None);
    assert_eq!(l.reads_left, 0);
    drop(host);
}

#[test]
fn test_xml_reads_are_capped_at_one_mib() {
    let host = MockHost::install().with_capabilities(&[ALL_CAPS, &["fs.read:/out"]].concat());
    host.add_external_file("/out/big.xml", &"x".repeat((1 << 20) + 1));
    host.add_external_file("/out/ok.xml", "<testsuites/>");
    let mut xml = BTreeMap::new();
    xml.insert((ADHOC.to_string(), "//a:b".to_string(), 1, 1), (1, "/out/big.xml".to_string()));
    xml.insert((ADHOC.to_string(), "//a:c".to_string(), 1, 1), (1, "/out/ok.xml".to_string()));
    let mut scans = ScanCache::default();
    let mut l = Lookup {
        config: ADHOC,
        root: Some(ROOT),
        ws_root: None,
        index: None,
        testlogs: Some("/out/testlogs".into()),
        xml: &mut xml,
        scans: &mut scans,
        reads_left: 0,
        bep: None,
    };
    assert_eq!(l.test_xml("//a:b", 1, 1), None);
    assert_eq!(l.test_xml("//a:c", 1, 1).as_deref(), Some("<testsuites/>"));
    // Fallback: bazel-testlogs/<pkg>/<name>/test.xml, unsharded only.
    host.add_external_file("/out/testlogs/a/d/test.xml", "<testsuites></testsuites>");
    assert!(l.test_xml("//a:d", 1, 1).is_some());
    assert_eq!(l.test_xml("//a:d", 2, 1), None);
}

#[test]
fn scan_cache_reuses_scans_by_content_and_is_bounded() {
    let mut c = ScanCache::default();
    let a = c.scan("/p/A.java", Lang::Java, "class ATest { @Test void t() {} }");
    let b = c.scan("/p/A.java", Lang::Java, "class ATest { @Test void t() {} }");
    assert!(std::rc::Rc::ptr_eq(&a, &b));
    let changed = c.scan("/p/A.java", Lang::Java, "class ATest {}");
    assert!(!std::rc::Rc::ptr_eq(&a, &changed));
    for i in 0..(MAX_SCANS + 10) {
        c.scan(&format!("/p/{i}.go"), Lang::Go, "package x");
    }
    assert_eq!(c.len(), MAX_SCANS);
}

#[test]
fn xml_map_keeps_the_newest_attempt() {
    let mut m = XmlMap::default();
    m.insert("c", "//a:b", 1, 1, 2, "/two");
    m.insert("c", "//a:b", 1, 1, 1, "/one");
    assert_eq!(m.get("c", "//a:b", 1, 1), Some("/two"));
    m.insert("c", "//a:b", 0, 0, 3, "/three");
    assert_eq!(m.get("c", "//a:b", 1, 1), Some("/three"), "0 = 1-based default");
    m.reset_config("c", Some("/r"));
    assert_eq!(m.get("c", "//a:b", 1, 1), None);
    assert_eq!(m.root_of("c"), Some("/r"));
}

/// `rerun.ts` reuses a session config that still carries `plugin.operation`, and the host then sends no
/// `run-started`: the plugin sees only the console of the new Bazel invocation (runtime-m2-run §5).
#[test]
fn a_rerun_without_run_started_gets_a_fresh_tree_at_the_new_invocation() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = java_plugin(&host);
    let text = read(&format!("{ML}/test-output/java.txt"));
    let first = feed_console(&mut p, ADHOC, &text);
    assert!(check_tree(&first).contains("T://java:failing_test"));
    // Warm-server Bazel 8 output: no `Invocation ID`, no `Starting local Bazel server`.
    assert!(!text.contains("Invocation ID") && !text.contains("Starting local"));
    let second = feed_console(&mut p, ADHOC, &text);
    let ids = check_tree(&second);
    assert!(ids.contains("T://java:failing_test") && ids.iter().any(|i| i.ends_with(":fails")), "{ids:?}");
    // Even with every progress/INFO line filtered out, the first test output line starts the new tree.
    let bare: String =
        text.lines().skip_while(|l| !gd_core::strip_ansi(l).starts_with("FAIL:")).flat_map(|l| [l, "\n"]).collect();
    let third = feed_console(&mut p, ADHOC, &bare);
    assert!(check_tree(&third).contains("T://java:failing_test"));
    // `--show_timestamps`.
    assert!(starts_invocation("(12:34:56) \u{1b}[32mINFO: \u{1b}[0mAnalyzed 2 targets\n"));
    assert!(starts_invocation("Computing main repo mapping: \n"));
    assert!(!starts_invocation("JUnit4 Test Runner\n.E\nThere were tests whose specified size is too big\n"));
}

#[test]
fn a_finished_tree_is_not_restarted_by_its_own_trailer() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let text = "//go/pkg:pkg_test    PASSED in 0.1s\nExecuted 1 out of 1 test: 1 test passes.\n";
    check_tree(&parse(&mut p, ADHOC, text));
    let tail = "There were tests whose specified size is too big. Use the --test_verbose_timeout_warnings command \
                line option to see which ones these are.\n";
    assert!(parse(&mut p, ADHOC, tail).is_empty());
    assert!(p.test_xml.configs.get(&run_key(Some(ROOT), ADHOC)).unwrap().finished, "still the finished run");
}

/// First run after an IDE restart: no `bazel info` yet (no bazel-testlogs fallback), and the summary line arrives
/// before the root's 2 s tick read the BEP event naming the test.xml.
#[test]
fn passing_java_cases_come_from_the_runs_bep_even_before_the_tick_read_it() {
    let host = MockHost::install().with_capabilities(&[ALL_CAPS, &["fs.read:/out"]].concat());
    let mut p = java_plugin(&host);
    assert!(p.engine.project(ROOT).unwrap().info.is_none(), "no bazel info in this session");
    export_to_host(&mut p, &host);
    let ctx = host.invocation();
    let l = crate::run::launch::Launch::new(ROOT, gd_runtest::argv::Mode::Test, vec!["//java:failing_test".into()]);
    let crate::run::launch::Launched::Run { op, config } = crate::run::launch::launch(&mut p, &ctx, l).unwrap() else {
        panic!("not started")
    };
    assert!(config.starts_with("bz-t-"), "{config}");
    host.add_external_file("/out/failing/test.xml", &read(&format!("{ML}/testlogs/java/java/failing_test/test.xml")));
    let bep = p.pending.get(&op).unwrap().bep.clone().unwrap();
    let started = r#"{"id":{"started":{}},"started":{"uuid":"u","buildToolVersion":"8.2.0","command":"test"}}"#;
    let result = serde_json::json!({
        "id": {"testResult": {"label": "//java:failing_test", "run": 1, "shard": 1, "attempt": 1}},
        "testResult": {"testActionOutput": [{"name": "test.xml", "uri": "file:///out/failing/test.xml"}],
                       "status": "FAILED"}
    });
    host::fs::write_file(&bep, &format!("{started}\n{result}\n")).unwrap();
    let events =
        feed_console(&mut p, &crate::run::full_config_id(&config), &read(&format!("{ML}/test-output/java.txt")));
    let ids = check_tree(&events);
    let passes = "C://java:failing_test:com.example.multilang.FailingTest:passes";
    assert!(ids.contains(passes), "{ids:?}");
    assert!(events.iter().any(|e| matches!(e, PluginTestEvent::Passed(t) if t.id == passes)));
}
