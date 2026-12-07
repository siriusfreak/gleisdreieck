use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, make_busy, plugin};
use openidea_plugin::ProcessOutput;
use openidea_plugin::mock::MockHost;

fn json_of(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}

#[test]
fn targets_filters_by_query_package_kind_and_limit() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let ctx = host.invocation();
    let v = json_of(&call(&mut p, "bazel_targets", r#"{"kind":"test"}"#, &ctx).unwrap());
    let labels: Vec<&str> = v.as_array().unwrap().iter().map(|t| t["label"].as_str().unwrap()).collect();
    assert_eq!(
        labels,
        ["//cc:foo_test", "//go/pkg:pkg_test", "//java/com/x:BarTest", "//java/com/x:FooTest", "//py:test_mod"]
    );
    let v = json_of(&call(&mut p, "bazel_targets", r#"{"package":"//java/...","kind":"binary"}"#, &ctx).unwrap());
    assert_eq!(v, json!([{"label": "//java/com/x:app", "kind": "java_binary", "tags": []}]));
    let v = json_of(&call(&mut p, "bazel_targets", r#"{"query":"x:","limit":2}"#, &ctx).unwrap());
    assert_eq!(v.as_array().unwrap().len(), 2);
    let v = json_of(&call(&mut p, "bazel_targets", "", &ctx).unwrap());
    assert_eq!(v.as_array().unwrap().len(), 10, "external targets are listed too");
    assert!(call(&mut p, "bazel_targets", r#"{"kind":"lib"}"#, &ctx).is_err());
    assert!(call(&mut p, "bazel_targets", "{nope", &ctx).is_err());
}

#[test]
fn target_info_and_owners() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let ctx = host.invocation();
    let v = json_of(&call(&mut p, "bazel_target_info", r#"{"label":"@@//java/com/x:FooTest"}"#, &ctx).unwrap());
    assert_eq!(v["label"], "//java/com/x:FooTest");
    assert_eq!(v["test_class"], "com.x.FooTest");
    assert_eq!(v["type"], "test");
    assert_eq!(v["build_location"], json!({"path": "/project/java/com/x/BUILD.bazel", "line": 5}));
    assert_eq!(v["direct_deps"], json!(["//java/com/x:lib"]));
    assert!(matches!(call(&mut p, "bazel_target_info", r#"{"label":"//no:pe"}"#, &ctx), Err(Error::NotFound(_))));
    assert!(matches!(call(&mut p, "bazel_target_info", "{}", &ctx), Err(Error::Invalid(_))));
    let v = json_of(&call(&mut p, "bazel_owners", r#"{"path":"/project/java/com/x/Lib.java"}"#, &ctx).unwrap());
    assert_eq!(v["path"], "java/com/x/Lib.java");
    assert_eq!(v["direct"][0]["label"], "//java/com/x:lib");
    let exes: Vec<&str> = v["executables"].as_array().unwrap().iter().map(|e| e["label"].as_str().unwrap()).collect();
    assert_eq!(exes, ["//java/com/x:FooTest", "//java/com/x:app"]);
    let v = json_of(&call(&mut p, "bazel_owners", r#"{"path":"./java/com/x/Lib.java"}"#, &ctx).unwrap());
    assert_eq!(v["direct"][0]["label"], "//java/com/x:lib");
    assert!(call(&mut p, "bazel_owners", r#"{"path":"/elsewhere/x"}"#, &ctx).is_err());
    assert!(matches!(call(&mut p, "bazel_nothing", "{}", &ctx), Err(Error::NotFound(_))));
}

#[test]
fn query_runs_bazel_without_blocking_for_the_lock() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    host.on_process("bazel", |args, _| {
        assert_eq!(
            args[..3],
            ["--noblock_for_lock".to_string(), "query".to_string(), "deps(//java/com/x:app)".to_string()]
        );
        Ok(ProcessOutput {
            status: Some(0),
            stdout: "java_binary rule //java/com/x:app\n".into(),
            stderr: String::new(),
        })
    });
    let mut p = plugin(ALL_CAPS);
    let out = call(&mut p, "bazel_query", r#"{"expression":"deps(//java/com/x:app)"}"#, &host.invocation()).unwrap();
    assert_eq!(out, "java_binary rule //java/com/x:app\n");
    let run = &host.process_runs()[0];
    assert_eq!(run.cwd.as_deref(), Some(ROOT));
    assert!(run.args.contains(&"--output=label_kind".to_string()));
    assert!(call(&mut p, "bazel_query", r#"{"expression":"x","output":"xml"}"#, &host.invocation()).is_err());
}

#[test]
fn query_reports_busy_while_a_job_runs_or_the_lock_is_held() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    host.on_process("bazel", |_, _| {
        Ok(ProcessOutput {
            status: Some(9),
            stdout: String::new(),
            stderr: "Another command (pid=1) is running. Exiting immediately.\n".into(),
        })
    });
    let mut p = plugin(ALL_CAPS);
    let e = call(&mut p, "bazel_query", r#"{"expression":"//..."}"#, &host.invocation()).unwrap_err();
    assert_eq!(e, Error::Failed(BUSY.into()));
    make_busy(&mut p, ROOT);
    let before = host.process_runs().len();
    let e = call(&mut p, "bazel_query", r#"{"expression":"//..."}"#, &host.invocation()).unwrap_err();
    assert_eq!(e, Error::Failed(BUSY.into()));
    assert_eq!(host.process_runs().len(), before, "no process while busy");
}

#[test]
fn query_failures_timeouts_and_missing_grants() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    host.on_process("bazel", |args, _| {
        if args.iter().any(|a| a == "slow") {
            return Err(Error::Failed("timed out".into()));
        }
        Ok(ProcessOutput { status: Some(7), stdout: String::new(), stderr: "ERROR: bad expression\n".into() })
    });
    let mut p = plugin(ALL_CAPS);
    let e = call(&mut p, "bazel_query", r#"{"expression":"bad("}"#, &host.invocation()).unwrap_err();
    assert!(e.to_string().contains("bad expression"), "{e}");
    let e = call(&mut p, "bazel_query", r#"{"expression":"slow"}"#, &host.invocation()).unwrap_err();
    assert_eq!(e, Error::Failed(TIMEOUT.into()));
    let runs = host.process_runs().len();
    let e = call(&mut p, "bazel_query", r#"{"expression":"--output=build"}"#, &host.invocation()).unwrap_err();
    assert!(matches!(e, Error::Invalid(_)), "{e}");
    assert_eq!(host.process_runs().len(), runs, "option-like expressions never reach bazel");
    let mut q = plugin(&["project.read"]);
    assert!(matches!(call(&mut q, "bazel_query", r#"{"expression":"x"}"#, &host.invocation()), Err(Error::Denied(_))));
}

#[test]
fn unsynced_projects_say_so() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = crate::state::Gleisdreieck::default();
    let e = call(&mut p, "bazel_targets", "{}", &host.invocation()).unwrap_err();
    assert!(e.to_string().contains("not been synced"), "{e}");
    assert_eq!(tail("a\n\nb\nc\n", 2), "b\nc");
}

#[test]
fn query_refuses_a_root_known_to_be_in_restricted_mode() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    host.on_process("bazel", |_, _| Err(Error::Denied("the project is in Restricted Mode".into())));
    let mut p = plugin(ALL_CAPS);
    let e = call(&mut p, "bazel_query", r#"{"expression":"//..."}"#, &host.invocation()).unwrap_err();
    assert!(matches!(e, Error::Denied(_)), "{e}");
    let runs = host.process_runs().len();
    let e = call(&mut p, "bazel_query", r#"{"expression":"//..."}"#, &host.invocation()).unwrap_err();
    assert_eq!(e, Error::Denied(UNTRUSTED.into()));
    assert_eq!(host.process_runs().len(), runs, "no Bazel process in a root marked untrusted");
    // The index-only tools keep working in Restricted Mode.
    assert!(call(&mut p, "bazel_targets", "{}", &host.invocation()).is_ok());
    crate::hostio::forget_root(ROOT);
    let e = call(&mut p, "bazel_query", r#"{"expression":"//..."}"#, &host.invocation()).unwrap_err();
    assert!(e != Error::Denied(UNTRUSTED.into()), "trust is probed again once the root is forgotten");
}

mod daemon {
    use super::*;
    use crate::run::launch::remote::testkit::{DaemonPlugin, daemon_plugin, mirror_peer, peer, sample_index};
    use gd_proto::methods::{self as m, Method};
    use gd_proto::testkit::Script;

    const CALLS: &[(&str, &str)] = &[
        ("bazel_targets", r#"{"query": "test"}"#),
        ("bazel_targets", r#"{"query": "", "package": "//java", "kind": "test"}"#),
        ("bazel_targets", r#"{"kind": "binary", "limit": 2}"#),
        ("bazel_targets", r#"{"package": "java/com/x/..."}"#),
        ("bazel_target_info", r#"{"label": "//java/com/x:FooTest"}"#),
        ("bazel_target_info", r#"{"label": "@@//java/com/x:app"}"#),
        ("bazel_owners", r#"{"path": "java/com/x/Lib.java"}"#),
        ("bazel_owners", r#"{"path": "/project/py/test_mod.py"}"#),
        ("bazel_rdeps", r#"{"label": "//java/com/x:lib"}"#),
    ];

    #[test]
    fn tools_return_the_same_json_in_both_modes() {
        let host = MockHost::install().with_capabilities(ALL_CAPS);
        let mut local = plugin(ALL_CAPS);
        let want: Vec<String> =
            CALLS.iter().map(|(t, a)| call(&mut local, t, a, &host.invocation()).unwrap()).collect();
        drop(host);
        let mut d = daemon_plugin(mirror_peer(sample_index()), 10);
        let ctx = d.host.invocation();
        for ((tool, args), want) in CALLS.iter().zip(want) {
            let got = call(&mut d.p, tool, args, &ctx).unwrap();
            assert_eq!(json_of(&got), json_of(&want), "{tool} {args}");
        }
        assert!(DaemonPlugin::waited_us("mcp") <= 1_000_000);
        // Unknown labels: the v2.1 error.
        assert!(matches!(
            call(&mut d.p, "bazel_target_info", r#"{"label": "//no:pe"}"#, &ctx),
            Err(Error::NotFound(_))
        ));
    }

    #[test]
    fn rdeps_follow_reverse_edges_to_the_requested_depth() {
        let host = MockHost::install().with_capabilities(ALL_CAPS);
        let mut local = plugin(ALL_CAPS);
        let v = json_of(
            &call(&mut local, "bazel_rdeps", r#"{"label": "//java/com/x:lib", "depth": 3}"#, &host.invocation())
                .unwrap(),
        );
        let labels: Vec<&str> = v.as_array().unwrap().iter().map(|e| e["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["//java/com/x:FooTest", "//java/com/x:app"]);
        assert_eq!(v[0]["depth"], 1);
        assert_eq!(v[0]["via"], "//java/com/x:lib");
        assert!(call(&mut local, "bazel_rdeps", "{}", &host.invocation()).is_err());
        drop(host);
        // Daemon mode: `graph.edges{Rdeps}` with the depth and limit passed through; either row orientation works.
        let peer = peer();
        peer.on_typed::<m::GraphEdges>(|p| {
            assert_eq!((p.dir, p.depth), (gd_proto::GraphDir::Rdeps, 2));
            let row = |from: &str, to: &str, depth| gd_proto::EdgeRowWire {
                from: from.into(),
                to: to.into(),
                depth,
                kind: gd_proto::EdgeKindWire::Runtime,
            };
            Ok(gd_proto::Page {
                items: vec![row("//a:b", "//x:y", 1), row("//a:c", "//a:b", 2), row("//q:q", "//r:r", 2)],
                ..Default::default()
            })
        });
        let mut d = daemon_plugin(peer, 10);
        let ctx = d.host.invocation();
        let v = json_of(&call(&mut d.p, "bazel_rdeps", r#"{"label": "//x:y", "depth": 2}"#, &ctx).unwrap());
        assert_eq!(
            v,
            serde_json::json!([
                {"label": "//a:b", "depth": 1, "kind": "runtime_deps", "via": "//x:y"},
                {"label": "//a:c", "depth": 2, "kind": "runtime_deps", "via": "//a:b"},
            ])
        );
    }

    #[test]
    fn bazel_query_is_run_by_the_daemon_within_three_seconds() {
        let peer = peer();
        peer.on_typed::<m::BazelQuery>(|p| {
            let exit = if p.expression == "busy" {
                9
            } else if p.expression == "partial" {
                3
            } else {
                0
            };
            Ok(gd_proto::QueryResult { lines: vec!["java_library rule //a:b".into()], truncated: false, exit })
        });
        let mut d = daemon_plugin(peer, 10);
        let ctx = d.host.invocation();
        let out = call(&mut d.p, "bazel_query", r#"{"expression": "deps(//a:b)"}"#, &ctx).unwrap();
        assert_eq!(out, "java_library rule //a:b\n");
        let req = d.peer.requests().into_iter().find(|r| r.method == m::BazelQuery::NAME).unwrap();
        let params = req.params::<m::BazelQuery>().unwrap();
        assert_eq!(params.output, gd_proto::QueryOutput::LabelKind);
        assert!(params.timeout_ms <= 2800);
        assert_eq!(call(&mut d.p, "bazel_query", r#"{"expression": "busy"}"#, &ctx), Err(Error::Failed(BUSY.into())));
        let out = call(&mut d.p, "bazel_query", r#"{"expression": "partial"}"#, &ctx).unwrap();
        assert!(out.contains("(query finished with errors)"));
        // No local process is ever started for daemon-mode roots.
        assert!(d.host.process_runs().is_empty());
        // A daemon that does not answer: the v2.1 timeout text after ≤ 3 s of IPC wait, and the request is cancelled.
        let peer = super::super::super::super::run::launch::remote::testkit::peer();
        peer.on(m::BazelQuery::NAME, |_| Script::Silence);
        peer.on(m::Cancel::NAME, |_| Script::Silence);
        let mut d = daemon_plugin(peer, 10);
        let ctx = d.host.invocation();
        assert_eq!(call(&mut d.p, "bazel_query", r#"{"expression": "x"}"#, &ctx), Err(Error::Failed(TIMEOUT.into())));
        let waited = DaemonPlugin::waited_us("mcp");
        assert!((2_900_000..=3_000_000).contains(&waited), "{waited}");
        assert_eq!(d.sent(m::Cancel::NAME), 1);
        // Busy daemon error.
        let peer = super::super::super::super::run::launch::remote::testkit::peer();
        peer.on(m::BazelQuery::NAME, |_| Script::error(gd_proto::ErrorCode::Busy, "lock held"));
        let mut d = daemon_plugin(peer, 10);
        let ctx = d.host.invocation();
        assert_eq!(call(&mut d.p, "bazel_query", r#"{"expression": "x"}"#, &ctx), Err(Error::Failed(BUSY.into())));
    }

    #[test]
    fn a_silent_daemon_answers_tools_within_one_second() {
        let peer = peer();
        peer.fallback(|r| if r.method == m::HelloM::NAME { Script::Default } else { Script::Silence });
        let mut d = daemon_plugin(peer, 10);
        let ctx = d.host.invocation();
        for (tool, args) in CALLS {
            assert!(call(&mut d.p, tool, args, &ctx).is_err(), "{tool}");
        }
        assert!(DaemonPlugin::waited_us("mcp") <= 1_000_000);
        let _ = m::TargetSearch::NAME;
    }
}
