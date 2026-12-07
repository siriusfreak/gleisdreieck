use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, export_to_host, plugin};
use openidea_plugin::Event;
use openidea_plugin::mock::MockHost;

fn labels(items: &[RunAnythingItem]) -> Vec<String> {
    items.iter().map(|i| i.label.clone()).collect()
}

#[test]
fn suggest_completes_the_command_then_labels() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    assert_eq!(
        labels(&host.run_anything_suggest(&mut p, "bazel", "bazel ")),
        ["bazel build", "bazel test", "bazel run", "bazel query", "bazel sync", "bazel coverage"]
    );
    assert_eq!(labels(&host.run_anything_suggest(&mut p, "bazel", "bazel te")), ["bazel test"]);
    let tests = host.run_anything_suggest(&mut p, "bazel", "bazel test FooT");
    assert_eq!(labels(&tests), ["bazel test //java/com/x:FooTest"]);
    assert_eq!(tests[0].line.as_deref(), Some("bazel test //java/com/x:FooTest"));
    assert_eq!(tests[0].detail.as_deref(), Some("java_test"));
    // `run` offers binaries only; a new word lists everything of that kind.
    let runs = labels(&host.run_anything_suggest(&mut p, "bazel", "bazel run "));
    assert_eq!(runs, ["bazel run //:tool", "bazel run //java/com/x:app"]);
    // Earlier words are kept.
    let more = labels(&host.run_anything_suggest(&mut p, "bazel", "bazel test -c opt //go"));
    assert_eq!(more, ["bazel test -c opt //go/pkg:pkg_test"]);
    assert!(host.run_anything_suggest(&mut p, "bazel", "bazel test --test_").is_empty());
    assert!(host.run_anything_suggest(&mut p, "bazel", "bazel sync x").is_empty());
}

#[test]
fn run_claims_bazel_commands_only() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    assert!(!host.run_anything_run(&mut p, "bazel", "bazel frobnicate"));
    assert!(!host.run_anything_run(&mut p, "bazel", "bazel"));
    assert!(host.timers().is_empty());
}

#[test]
fn timer_path_starts_the_run_from_the_timer_event() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    assert!(run_with(&mut p, ROOT, "bazel", "bazel test //java/com/x:FooTest --test_output=errors", true));
    assert!(host.configuration_runs().is_empty(), "start_run cannot run inside run()");
    assert_eq!(host.timers().get(crate::events::RA_TIMER), Some(&250));
    let ev = host.fire_timer(crate::events::RA_TIMER).expect("timer event");
    assert_eq!(ev, Event::Timer(crate::events::RA_TIMER.into()));
    crate::events::route(&mut p, &[ev], &host.invocation());
    let runs = host.configuration_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].1, "bz-adhoc-test");
    assert_eq!(
        runs[0].2[..3],
        ["test".to_string(), "//java/com/x:FooTest".to_string(), "--test_output=errors".to_string()]
    );
    assert!(p.pending.run_anything.is_none());
    // A second timer without a stashed line does nothing.
    on_timer(&mut p, &host.invocation());
    assert_eq!(host.configuration_runs().len(), 1);
}

#[test]
fn fallback_path_notifies_with_a_run_action() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    assert!(run_with(&mut p, ROOT, "bazel", "bazel run //java/com/x:app -- --port=1", false));
    assert!(host.timers().is_empty());
    let n = host.notifications_with_actions();
    assert_eq!(n.len(), 1);
    let dbg = format!("{n:?}");
    assert!(dbg.contains("run-target") && dbg.contains("runAnything"), "{dbg}");
    // The action runs the command, which starts the run.
    let arg = serde_json::json!({"runAnything": "run //java/com/x:app -- --port=1", "root": ROOT}).to_string();
    crate::commands::route(&mut p, "run-target", &host.invocation(), Some(&arg)).unwrap();
    let runs = host.configuration_runs();
    assert_eq!(runs[0].1, "bz-adhoc-run");
    assert_eq!(runs[0].2.last().map(String::as_str), Some("--port=1"));
}

#[test]
fn shipped_path_is_the_timer() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    const { assert!(RA_VIA_TIMER) };
    assert!(host.run_anything_run(&mut p, "bazel", "bazel build //java/com/x:lib"));
    assert!(host.timers().contains_key(crate::events::RA_TIMER));
}

#[test]
fn errors_from_the_timer_are_notified() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    assert!(run_with(&mut p, ROOT, "bazel", "bazel coverage //java/com/x:FooTest", true));
    on_timer(&mut p, &host.invocation());
    assert!(format!("{:?}", host.notifications()).contains("not supported"));
    assert!(run_with(&mut p, ROOT, "bazel", "bazel test 'unclosed", true));
    on_timer(&mut p, &host.invocation());
    assert_eq!(host.notifications().len(), 2);
}

#[test]
fn completion_offers_labels_flags_and_commands_in_utf16_spans() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let text = "test //java/com/x:Foo";
    let items = complete(&mut p, ROOT, "bazel", "arguments", text, text.encode_utf16().count() as u32);
    assert_eq!(items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["//java/com/x:FooTest"]);
    assert_eq!((items[0].replace_start, items[0].replace_end), (5, 21));
    // Flags of the command (first word), replacing only the token.
    let text = "ü test --test_outp --x";
    let caret = "ü test --test_outp".encode_utf16().count() as u32;
    let flags = complete(&mut p, ROOT, "bz-t-0123456789abcdef", "arguments", text, caret);
    assert!(flags.iter().any(|i| i.label == "--test_output"), "{flags:?}");
    assert!(flags.iter().all(|i| (i.replace_start, i.replace_end) == (7, caret)));
    // Mode from the config id when the text has no command.
    let run_flags =
        complete(&mut p, ROOT, "plugin:gleisdreieck.bazel:bz-r-0123456789abcdef", "arguments", "--run_und", 9);
    assert!(run_flags.iter().any(|i| i.label == "--run_under"), "{run_flags:?}");
    // Commands at the start; nothing after `--`, nothing for other fields.
    let c = complete(&mut p, ROOT, "bazel", "arguments", "t", 1);
    assert_eq!(c.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["test"]);
    assert!(complete(&mut p, ROOT, "bazel", "arguments", "run //x -- //java", 17).is_empty());
    assert!(complete(&mut p, ROOT, "bazel", "env", "//java", 6).is_empty());
    assert!(complete(&mut p, ROOT, "bazel", "arguments", "", 99).len() <= 200);
}

mod daemon {
    use super::*;
    use crate::run::launch::remote::testkit::{DaemonPlugin, daemon_plugin, mirror_peer, peer, sample_index};
    use gd_proto::methods::{self as m, Method};
    use gd_proto::testkit::Script;

    #[test]
    fn suggestions_and_completion_use_the_quick_search() {
        let mut d = daemon_plugin(mirror_peer(sample_index()), 10);
        let tests = d.host.run_anything_suggest(&mut d.p, "bazel", "bazel test FooT");
        assert_eq!(labels(&tests), ["bazel test //java/com/x:FooTest"]);
        assert_eq!(tests[0].detail.as_deref(), Some("java_test"));
        let runs = labels(&d.host.run_anything_suggest(&mut d.p, "bazel", "bazel run "));
        assert_eq!(runs, ["bazel run //:tool", "bazel run //java/com/x:app"]);
        assert_eq!(d.sent(m::TargetSearchQuick::NAME), 2);
        let req = d.peer.requests().into_iter().find(|r| r.method == m::TargetSearchQuick::NAME).unwrap();
        assert!(req.params::<m::TargetSearchQuick>().unwrap().page.limit <= 50);
        let items = complete(&mut d.p, ROOT, "bz-adhoc-test", "arguments", "test //java/com/x:Foo", 21);
        assert_eq!(items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["//java/com/x:FooTest"]);
        assert!(DaemonPlugin::waited_us("suggest") <= 150_000);
    }

    #[test]
    fn a_silent_daemon_costs_150_ms_per_popup_call() {
        let peer = peer();
        peer.fallback(|r| if r.method == m::HelloM::NAME { Script::Default } else { Script::Silence });
        let mut d = daemon_plugin(peer, 10);
        assert!(d.host.run_anything_suggest(&mut d.p, "bazel", "bazel test Foo").is_empty());
        let waited = DaemonPlugin::waited_us("suggest");
        assert!((140_000..=150_000).contains(&waited), "{waited}");
        assert!(complete(&mut d.p, ROOT, "bz-adhoc-test", "arguments", "test //a", 8).is_empty());
        assert!(DaemonPlugin::waited_us("suggest") <= 150_000);
    }
}
