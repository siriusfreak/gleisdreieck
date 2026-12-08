use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, abs, export_to_host, plugin, plugin_with, sample_targets, summary};
use openidea_plugin::mock::MockHost;

const BUILD: &str = r#"load("@rules_java//java:defs.bzl", "java_binary", "java_library", "java_test")

java_library(
    name = "lib",
    srcs = ["Lib.java"],
)

java_test(
    name = "FooTest",
    srcs = ["FooTest.java"],
)

java_binary(
    name = "app",
    srcs = ["App.java"],
)

my_macro_test(
    name = "unsynced_test",
)

exports_files(["x"])
"#;

const FOO_TEST: &str = r#"package com.x;

import org.junit.Test;

public class FooTest {
  @Test
  public void testA() {}

  @Test
  public void testB() {}

  private void helper() {}
}
"#;

fn doc(path: &str, language: &str, text: &str) -> Document {
    Document { path: path.to_string(), language: language.to_string(), version: 1, text: text.to_string() }
}

fn arg(a: &GutterAction) -> Value {
    serde_json::from_str(a.argument.as_deref().unwrap()).unwrap()
}

#[test]
fn build_file_targets_get_test_run_or_build_actions() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let acts = actions(&mut p, &doc(&abs("java/com/x/BUILD.bazel"), "starlark", BUILD));
    let summary: Vec<(u32, &str, &str)> =
        acts.iter().map(|a| (a.line, a.icon.as_deref().unwrap(), a.tooltip.as_str())).collect();
    assert_eq!(
        summary,
        [
            (2, BUILD_ICON, "Build //java/com/x:lib"),
            (7, "run", "Test //java/com/x:FooTest"),
            (12, "run", "Run //java/com/x:app"),
            (17, "run", "Test //java/com/x:unsynced_test"),
        ]
    );
    assert!(acts.iter().all(|a| a.command == COMMAND));
    let a = arg(&acts[1]);
    assert_eq!(a["root"], ROOT);
    assert_eq!(a["label"], "//java/com/x:FooTest");
    assert_eq!(a["kind"], "java_test");
    assert_eq!(a["file"], abs("java/com/x/BUILD.bazel"));
    assert_eq!(a["line"], 7);
    // Unsynced targets: kind from the callee (guess_kind).
    assert_eq!(arg(&acts[3])["kind"], "my_macro_test");
    // Root package labels are `//:name`.
    let root_acts = actions(&mut p, &doc(&abs("BUILD"), "starlark", "sh_binary(name = \"tool\")\n"));
    assert_eq!(root_acts[0].tooltip, "Run //:tool");
}

#[test]
fn only_build_files_and_served_languages_get_actions() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    assert!(actions(&mut p, &doc(&abs("defs.bzl"), "starlark", BUILD)).is_empty());
    assert!(actions(&mut p, &doc(&abs("java/com/x/BUILD.bazel"), "markdown", BUILD)).is_empty());
    assert!(actions(&mut p, &doc(&abs("README.md"), "java", FOO_TEST)).is_empty());
    // A source file no target owns: cheap early exit.
    assert!(actions(&mut p, &doc(&abs("java/com/y/Other.java"), "java", FOO_TEST)).is_empty());
    // Outside every project.
    assert!(actions(&mut p, &doc("/elsewhere/java/com/x/FooTest.java", "java", FOO_TEST)).is_empty());
}

#[test]
fn java_test_file_gets_class_and_method_actions_for_its_target() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let acts = actions(&mut p, &doc(&abs("java/com/x/FooTest.java"), "java", FOO_TEST));
    let tips: Vec<(u32, &str)> = acts.iter().map(|a| (a.line, a.tooltip.as_str())).collect();
    assert_eq!(
        tips,
        [
            (4, "Bazel: test FooTest (//java/com/x:FooTest)"),
            (6, "Bazel: test FooTest.testA (//java/com/x:FooTest)"),
            (9, "Bazel: test FooTest.testB (//java/com/x:FooTest)"),
        ]
    );
    let a = arg(&acts[1]);
    assert_eq!(a["labels"], json!(["//java/com/x:FooTest"]));
    assert_eq!(a["mode"], "test");
    assert_eq!(a["filter"]["testFilter"], "com.x.FooTest.testA$");
    assert_eq!(a["name"], "FooTest.testA");
    assert_eq!(arg(&acts[0])["filter"]["testFilter"], "com.x.FooTest");
    // Cached by content: a second call answers the same.
    assert_eq!(actions(&mut p, &doc(&abs("java/com/x/FooTest.java"), "java", FOO_TEST)), acts);
}

#[test]
fn several_targets_in_one_file_get_one_target_per_class() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut a = summary("//kt:a_test", "kt_jvm_test", 1, &["kt/com/x/Tests.kt"]);
    a.test_class = Some("com.x.ATest".into());
    let mut b = summary("//kt:b_test", "kt_jvm_test", 9, &["kt/com/x/Tests.kt"]);
    b.test_class = Some("com.x.BTest".into());
    let mut all = sample_targets();
    all.extend([a, b]);
    let mut p = plugin_with(ALL_CAPS, all);
    let text = "package com.x\n\nimport org.junit.Test\n\nclass ATest {\n  @Test fun a() {}\n}\n\nclass BTest {\n  @Test fun b() {}\n}\n\nclass Other {\n  @Test fun c() {}\n}\n";
    let acts = actions(&mut p, &doc(&abs("kt/com/x/Tests.kt"), "kotlin", text));
    let by_line: Vec<(u32, Value)> = acts.iter().map(|x| (x.line, arg(x)["labels"].clone())).collect();
    assert_eq!(
        by_line,
        [
            (4, json!(["//kt:a_test"])),
            (5, json!(["//kt:a_test"])),
            (8, json!(["//kt:b_test"])),
            (9, json!(["//kt:b_test"])),
            // No target runs `Other`: all candidates are kept (HG JvmEntryPointMatcher).
            (12, json!(["//kt:a_test", "//kt:b_test"])),
            (13, json!(["//kt:a_test", "//kt:b_test"])),
        ]
    );
    assert_eq!(acts[4].tooltip, "Bazel: test Other (2 targets)");
}

#[test]
fn main_entries_run_the_owning_binary() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let text = "package com.x;\n\npublic class App {\n  public static void main(String[] args) {}\n}\n";
    let acts = actions(&mut p, &doc(&abs("java/com/x/App.java"), "java", text));
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert_eq!(acts[0].tooltip, "Bazel: run main (//java/com/x:app)");
    let a = arg(&acts[0]);
    assert_eq!(a["mode"], "run");
    assert_eq!(a["filter"]["testFilter"], Value::Null);
}

#[test]
fn the_source_gutter_command_launches_with_the_filter_and_picks_among_targets() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let acts = actions(&mut p, &doc(&abs("java/com/x/FooTest.java"), "java", FOO_TEST));
    command(&mut p, &host.invocation(), acts[1].argument.as_deref()).unwrap();
    let runs = host.configuration_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].2, ["--test_filter=com.x.FooTest.testA$"]);
    // Several targets: a pick; cancelling starts nothing, choosing one launches it.
    let two = json!({"root": ROOT, "labels": ["//java/com/x:FooTest", "//java/com/x:BarTest"], "mode": "test",
        "filter": {"testFilter": "X", "testArgs": [], "testEnv": [["K", "V"]]}, "name": "X"})
    .to_string();
    host.answer_next_prompt(None);
    command(&mut p, &host.invocation(), Some(&two)).unwrap();
    assert_eq!(host.configuration_runs().len(), 1);
    host.answer_next_prompt(Some(&["//java/com/x:BarTest"]));
    command(&mut p, &host.invocation(), Some(&two)).unwrap();
    let runs = host.configuration_runs();
    assert_eq!(runs.len(), 2);
    let bar = gd_runtest::ids::config_id(gd_runtest::ids::ConfigKind::Test, "//java/com/x:BarTest");
    assert_eq!(runs[1].1, bar);
    assert_eq!(runs[1].2, ["--test_filter=X", "--test_env=K=V"]);
}

#[test]
fn the_build_gutter_command_offers_target_actions() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let acts = actions(&mut p, &doc(&abs("java/com/x/BUILD.bazel"), "starlark", BUILD));
    // FooTest → "test" runs the listed per-target configuration.
    host.answer_next_prompt(Some(&["test"]));
    command(&mut p, &host.invocation(), acts[1].argument.as_deref()).unwrap();
    let foo = gd_runtest::ids::config_id(gd_runtest::ids::ConfigKind::Test, "//java/com/x:FooTest");
    assert_eq!(host.configuration_runs()[0].1, foo);
    // "copy" copies the label.
    host.answer_next_prompt(Some(&["copy"]));
    command(&mut p, &host.invocation(), acts[2].argument.as_deref()).unwrap();
    assert_eq!(host.clipboard().as_deref(), Some("//java/com/x:app"));
    // A library has no run/test/save/debug entries.
    host.answer_next_prompt(Some(&["debug"]));
    assert!(command(&mut p, &host.invocation(), acts[0].argument.as_deref()).is_err());
    // Cancelled pick: nothing happens.
    host.answer_next_prompt(None);
    assert_eq!(command(&mut p, &host.invocation(), acts[0].argument.as_deref()).unwrap(), None);
}

#[test]
fn the_gutter_command_without_argument_explains_itself() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    assert_eq!(command(&mut p, &host.invocation(), None).unwrap(), None);
    assert_eq!(host.notifications().len(), 1);
    assert!(command(&mut p, &host.invocation(), Some("not json")).is_err());
}

#[test]
fn filter_json_round_trips() {
    let f = FilterArgs {
        test_filter: Some("^TestX$".into()),
        test_args: vec!["a::b".into()],
        test_env: vec![("GO_TEST_WRAP_TESTV".into(), "1".into())],
    };
    assert_eq!(filter_from_json(Some(&filter_json(&f))), f);
    assert_eq!(filter_from_json(None), FilterArgs::default());
    assert_eq!(filter_from_json(Some(&json!({"testEnv": [["only-key"]]}))), FilterArgs::default());
}

#[test]
#[ignore = "timing (scripts/perf.sh)"]
fn perf_gutters_on_a_large_test_file() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let mut text = String::from("package com.x;\n\npublic class FooTest {\n");
    for i in 0..3000 {
        text.push_str(&format!("  @Test\n  public void test{i}() {{ int x = {i}; }}\n\n"));
    }
    text.push_str("}\n");
    let mut build = String::new();
    for i in 0..1500 {
        build.push_str(&format!("java_test(\n    name = \"t{i}\",\n    srcs = [\"T{i}.java\"],\n)\n\n"));
    }
    let mut worst = std::time::Duration::ZERO;
    for v in 0..5 {
        let mut d = doc(&abs("java/com/x/FooTest.java"), "java", &text);
        d.version = v;
        d.text.push_str(&" ".repeat(v as usize));
        let t = std::time::Instant::now();
        let n = actions(&mut p, &d).len();
        println!("source: {:?}", t.elapsed());
        worst = worst.max(t.elapsed());
        assert_eq!(n, 3001);
        let mut b = doc(&abs("java/com/x/BUILD.bazel"), "starlark", &build);
        b.version = v;
        b.text.push_str(&"\n".repeat(v as usize));
        let t = std::time::Instant::now();
        assert_eq!(actions(&mut p, &b).len(), 1500);
        println!("build: {:?}", t.elapsed());
        worst = worst.max(t.elapsed());
    }
    println!("worst gutter call: {worst:?} (budget 10 ms native)");
    assert!(worst < std::time::Duration::from_millis(30), "{worst:?}");
}

mod daemon {
    use super::*;
    use crate::run::launch::remote::testkit::{DaemonPlugin, daemon_plugin, mirror_peer, peer, sample_index};
    use gd_proto::methods::{self as m, Method};
    use gd_proto::testkit::Script;

    #[test]
    fn gutters_are_the_fallback_gutters_with_one_blocking_rpc() {
        let host = MockHost::install().with_capabilities(ALL_CAPS);
        let mut local = plugin(ALL_CAPS);
        let build = doc(&abs("java/com/x/BUILD.bazel"), "starlark", BUILD);
        let src = doc(&abs("java/com/x/FooTest.java"), "java", FOO_TEST);
        let want_build = actions(&mut local, &build);
        let want_src = actions(&mut local, &src);
        drop(host);
        let mut d = daemon_plugin(mirror_peer(sample_index()), 10);
        assert_eq!(actions(&mut d.p, &build), want_build);
        assert_eq!(d.sent(m::LabelResolve::NAME), 1, "one batch for every target of the file");
        assert!(DaemonPlugin::waited_us("gutter") <= 8_000);
        // Cached: no further RPC.
        assert_eq!(actions(&mut d.p, &build), want_build);
        assert_eq!(d.sent(m::LabelResolve::NAME), 1);
        assert_eq!(actions(&mut d.p, &src), want_src);
        assert_eq!(d.sent(m::FileOwners::NAME), 1, "owners and executables in one fill");
        assert!(DaemonPlugin::waited_us("gutter") <= 8_000);
    }

    #[test]
    fn a_silent_daemon_costs_eight_ms_and_guesses_from_the_rule_class() {
        let peer = peer();
        peer.fallback(|r| if r.method == m::HelloM::NAME { Script::Default } else { Script::Silence });
        let mut d = daemon_plugin(peer, 10);
        let acts = actions(&mut d.p, &doc(&abs("java/com/x/BUILD.bazel"), "starlark", BUILD));
        let tips: Vec<&str> = acts.iter().map(|a| a.tooltip.as_str()).collect();
        assert_eq!(tips[1], "Test //java/com/x:FooTest");
        assert_eq!(tips[2], "Run //java/com/x:app");
        let waited = DaemonPlugin::waited_us("gutter");
        assert!(waited <= 8_000, "{waited}");
        // Sources: unknown owners → no actions (the next edit/save/focus asks again).
        assert!(actions(&mut d.p, &doc(&abs("java/com/x/FooTest.java"), "java", FOO_TEST)).is_empty());
        assert!(DaemonPlugin::waited_us("gutter") <= 8_000);
        let _ = m::FileOwners::NAME;
    }

    /// The sample index plus `//java/com/x:tool`, a `java_binary` written through a macro: its rule-class guess
    /// (`my_tool_macro`: build only) differs from what the index knows (runnable).
    fn index_with_macro_target() -> gd_index::TargetIndex {
        let mut index = gd_index::TargetIndex::default();
        index.targets = sample_targets();
        index.targets.push(summary("//java/com/x:tool", "java_binary", 27, &[]));
        index.finish();
        index
    }

    fn build_with_macro() -> String {
        format!("{BUILD}\nmy_tool_macro(\n    name = \"tool\",\n)\n")
    }

    fn versioned(path: &str, language: &str, text: &str, version: u64) -> Document {
        Document { path: path.to_string(), language: language.to_string(), version, text: text.to_string() }
    }

    /// The IPC wait (µs) of one gutter call.
    fn waited(d: &mut DaemonPlugin, document: &Document) -> (Vec<GutterAction>, u64) {
        crate::daemon::conn::meter::reset();
        let acts = actions(&mut d.p, document);
        (acts, DaemonPlugin::waited_us("gutter"))
    }

    /// Gate G4-1: typing in a BUILD file adds a name the index cannot know yet in every call. Only the first call for
    /// the file waits for the daemon; later calls answer at once (the new names as one fire-and-forget fill), even
    /// while the daemon is too busy to answer, and keep every marker.
    #[test]
    fn typing_in_a_build_file_waits_for_the_daemon_only_once() {
        let mut d = daemon_plugin(mirror_peer(index_with_macro_target()), 11);
        let path = abs("java/com/x/BUILD.bazel");
        let base = build_with_macro();
        let (want, _) = waited(&mut d, &versioned(&path, "starlark", &base, 1));
        assert_eq!(d.sent(m::LabelResolve::NAME), 1, "the first call resolves the file's targets");
        let tool = want.iter().find(|a| a.tooltip.ends_with(":tool")).unwrap();
        assert_eq!(tool.tooltip, "Run //java/com/x:tool");
        // T2 keeps the daemon busy: a resolve is not answered within the provider's 8 ms.
        d.peer.on(m::LabelResolve::NAME, |_| Script::Silence);
        for i in 0..6u64 {
            let text = format!("{base}\nfilegroup(\n    name = \"typed_{i}\",\n)\n");
            let (acts, us) = waited(&mut d, &versioned(&path, "starlark", &text, 2 + i));
            assert!(us < 1_000, "round {i}: the call waited {us} µs for the daemon");
            assert_eq!(&acts[..want.len()], &want[..], "round {i}: the markers stay, with their icons");
            assert_eq!(acts.len(), want.len() + 1);
            assert_eq!(acts.last().unwrap().tooltip, format!("Build //java/com/x:typed_{i}"));
        }
        let typed: Vec<_> =
            d.peer.requests().into_iter().filter(|r| r.method == m::LabelResolve::NAME).skip(1).collect();
        assert!(!typed.is_empty(), "the typed names went out as fills");
        assert!(typed[0].params.to_string().contains("typed_0"), "{}", typed[0].params);
    }

    /// Gate G4-1: T2 commits the package of an open BUILD file (its resolutions are evicted) while the daemon is busy:
    /// the next call neither waits nor loses a marker or an icon (the macro target stays runnable).
    #[test]
    fn an_evicted_build_file_keeps_its_markers_without_waiting() {
        let mut d = daemon_plugin(mirror_peer(index_with_macro_target()), 11);
        let path = abs("java/com/x/BUILD.bazel");
        let text = build_with_macro();
        let (want, _) = waited(&mut d, &versioned(&path, "starlark", &text, 1));
        d.client.with(|c| {
            let g = c.meta.g + 1;
            c.caches.evict_packages(&["java/com/x".to_string()], g);
        });
        d.peer.on(m::LabelResolve::NAME, |_| Script::Silence);
        let (acts, us) = waited(&mut d, &versioned(&path, "starlark", &text, 2));
        assert!(us < 1_000, "waited {us} µs");
        assert_eq!(acts, want);
        assert_eq!(arg(acts.iter().find(|a| a.tooltip.ends_with(":tool")).unwrap())["kind"], "java_binary");
        assert_eq!(d.sent(m::LabelResolve::NAME), 2, "the misses went out as one fill");
        // A file seen for the first time still gets its one blocking RPC (and a silent daemon costs ≤ 8 ms).
        let other = abs("java/com/y/BUILD.bazel");
        let (acts, us) = waited(&mut d, &versioned(&other, "starlark", "java_test(name = \"t\")\n", 1));
        assert_eq!(acts.len(), 1);
        assert!((1_000..=8_000).contains(&us), "{us}");
    }

    /// Gate G4-1: the owners of an open source file are evicted by T2 while the daemon is busy: its test markers stay
    /// and the call does not wait; the owners go out as one fill.
    #[test]
    fn an_evicted_source_file_keeps_its_markers_without_waiting() {
        let mut d = daemon_plugin(mirror_peer(sample_index()), 10);
        let src = versioned(&abs("java/com/x/FooTest.java"), "java", FOO_TEST, 1);
        let (want, _) = waited(&mut d, &src);
        assert_eq!(want.len(), 3);
        d.client.with(|c| {
            let g = c.meta.g + 1;
            c.caches.evict_packages(&["java/com/x".to_string()], g);
            assert!(c.caches.owners.is_empty());
        });
        d.peer.on(m::FileOwners::NAME, |_| Script::Silence);
        let (acts, us) = waited(&mut d, &versioned(&src.path, "java", FOO_TEST, 2));
        assert!(us < 1_000, "waited {us} µs");
        assert_eq!(acts, want);
        assert_eq!(d.sent(m::FileOwners::NAME), 2);
    }

    /// Gate G4-1: a BUILD file with thousands of targets resolves one bounded batch per call (≤ 1 800 bytes of
    /// labels), waits only in the first call, and shows a marker for every target from the start.
    #[test]
    fn large_build_files_resolve_one_bounded_batch_per_call() {
        let mut d = daemon_plugin(mirror_peer(sample_index()), 10);
        let path = abs("java/com/x/BUILD.bazel");
        let mut text = String::new();
        for i in 0..2_000 {
            text.push_str(&format!("java_test(\n    name = \"t{i}\",\n)\n"));
        }
        for v in 1..=3u64 {
            let (acts, us) = waited(&mut d, &versioned(&path, "starlark", &text, v));
            assert_eq!(acts.len(), 2_000);
            if v > 1 {
                assert!(us < 1_000, "call {v} waited {us} µs");
            }
        }
        let batches: Vec<_> = d.peer.requests().into_iter().filter(|r| r.method == m::LabelResolve::NAME).collect();
        assert_eq!(batches.len(), 3, "one batch per call");
        for b in &batches {
            let labels = b.params["labels"].as_array().unwrap();
            let bytes: usize = labels.iter().map(|l| l.as_str().unwrap().len() + 3).sum();
            assert!(bytes <= MAX_RESOLVE_BYTES && labels.len() > 100, "{} labels, {bytes} bytes", labels.len());
        }
    }

    #[test]
    fn a_daemon_that_closes_mid_call_does_not_spin_the_provider() {
        // EOF reads return at once without spending budget: the wait loop must still end (a spinning provider
        // overruns the host deadline and traps the instance, §6.0).
        let peer = peer();
        peer.on(m::LabelResolve::NAME, |_| Script::Close);
        let mut d = daemon_plugin(peer, 10);
        let acts = actions(&mut d.p, &doc(&abs("java/com/x/BUILD.bazel"), "starlark", BUILD));
        let tips: Vec<&str> = acts.iter().map(|a| a.tooltip.as_str()).collect();
        assert_eq!(tips[1], "Test //java/com/x:FooTest");
        assert!(DaemonPlugin::waited_us("gutter") <= 8_000);
    }
}

/// The arguments are serialised without a JSON tree; they must stay byte for byte what `json!` produced.
#[test]
fn action_arguments_are_the_json_of_their_parts() {
    let f = FilterArgs {
        test_filter: Some("com.x.FooTest#testA$".into()),
        test_args: vec!["--a".into()],
        test_env: vec![("K".into(), "v\"q".into())],
    };
    let labels = vec!["//java/com/x:FooTest".to_string()];
    let arg = SourceArg { filter: FilterOut::of(&f), labels: &labels, mode: "test", name: "testA", root: "/p" };
    let want = json!({"root": "/p", "labels": labels, "mode": "test", "filter": filter_json(&f), "name": "testA"});
    assert_eq!(serde_json::to_string(&arg).unwrap(), want.to_string());
    let none = FilterArgs::default();
    let arg = SourceArg { filter: FilterOut::of(&none), labels: &labels, mode: "run", name: "main", root: "/p" };
    let want = json!({"root": "/p", "labels": labels, "mode": "run", "filter": filter_json(&none), "name": "main"});
    assert_eq!(serde_json::to_string(&arg).unwrap(), want.to_string());
    let b = BuildArg { file: "/p/BUILD", kind: "java_test", label: "//:t", line: 3, root: "/p" };
    let want = json!({"root": "/p", "label": "//:t", "kind": "java_test", "file": "/p/BUILD", "line": 3});
    assert_eq!(serde_json::to_string(&b).unwrap(), want.to_string());
}
