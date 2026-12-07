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
