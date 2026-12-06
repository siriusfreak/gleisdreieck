use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, plugin};
use gd_runtest::ids::{ConfigKind, config_id};
use openidea_plugin::mock::MockHost;

/// The host's `runConfigSnapshot`: `typeId` is always the declared type; `kind` is `"plugin"` for exported (dynamic)
/// configurations and `plugin:<id>:bazel` for saved ones.
fn snapshot(id: &str, type_id: &str, mode: &str, args: &[&str], params: Value) -> String {
    let kind =
        if crate::run::short_config_id(id).starts_with("bz-") { "plugin" } else { "plugin:gleisdreieck.bazel:bazel" };
    json!({
        "id": id, "name": "x", "kind": kind, "typeId": type_id, "command": "bazel", "args": args,
        "cwd": null, "env": {}, "params": params, "debugAdapter": null, "isTest": false, "allowParallel": false,
        "emulateTerminal": false, "stopCommand": null, "detected": false, "template": false,
        "projectRoot": ROOT, "mode": mode
    })
    .to_string()
}

fn reply(r: Result<Option<String>, Error>) -> Value {
    serde_json::from_str(&r.unwrap().expect("a reply")).unwrap()
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

#[test]
fn dynamic_configs_are_unchanged_in_run_mode() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let id = crate::run::full_config_id(&config_id(ConfigKind::Test, "//java/com/x:FooTest"));
    let snap = snapshot(&id, "bazel", "run", &["test", "//java/com/x:FooTest", "--test_output=all"], json!({}));
    assert_eq!(prepare(&mut p, &host.invocation(), Some(&snap)).unwrap(), None);
}

#[test]
fn debug_of_a_jvm_test_config_patches_args_and_requests_java_debug() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    p.roots.get_mut(ROOT).unwrap().settings.java_debug_port = 5999;
    let id = crate::run::full_config_id(&config_id(ConfigKind::Test, "//java/com/x:FooTest"));
    let args =
        ["test", "//java/com/x:FooTest", "--build_event_json_file=/d/b.json", "--test_output=all", "--curses=no"];
    let snap = snapshot(&id, "bazel", "debug", &args, json!({}));
    let r = reply(prepare(&mut p, &host.invocation(), Some(&snap)));
    let a = strs(&r["args"]);
    assert_eq!(
        a,
        [
            "test",
            "//java/com/x:FooTest",
            "--build_event_json_file=/d/b.json",
            "--curses=no",
            "--test_arg=--wrapper_script_flag=--debug=5999",
            "--test_output=streamed",
            "--test_strategy=exclusive",
            "--test_timeout=9999",
            "--nocache_test_results",
            "--test_sharding_strategy=disabled"
        ]
    );
    assert!(!a.contains(&"--java_debug".to_string()));
    assert_eq!(r["javaDebug"], json!({"port": 5999, "timeoutMs": 60000}));
}

#[test]
fn debug_of_a_jvm_binary_puts_the_wrapper_flag_after_the_separator() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let id = crate::run::full_config_id(&config_id(ConfigKind::Run, "//java/com/x:app"));
    let snap =
        snapshot(&id, "bazel", "debug", &["run", "//java/com/x:app", "--curses=no", "--", "--port=1"], json!({}));
    let r = reply(prepare(&mut p, &host.invocation(), Some(&snap)));
    assert_eq!(
        strs(&r["args"]),
        ["run", "//java/com/x:app", "--curses=no", "--", "--wrapper_script_flag=--debug=5005", "--port=1"]
    );
    assert_eq!(r["javaDebug"]["port"], 5005);
}

#[test]
fn debug_of_other_languages_is_refused() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let id = crate::run::full_config_id(&config_id(ConfigKind::Test, "//go/pkg:pkg_test"));
    let snap = snapshot(&id, "bazel", "debug", &["test", "//go/pkg:pkg_test"], json!({}));
    let e = prepare(&mut p, &host.invocation(), Some(&snap)).unwrap_err();
    assert_eq!(e, Error::Failed("Debugging Go Bazel targets is not supported yet".into()));
    let snap = snapshot(&id, "bazel", "debug", &["test", "//py:test_mod"], json!({}));
    let e = prepare(&mut p, &host.invocation(), Some(&snap)).unwrap_err();
    assert!(e.to_string().contains("Python"), "{e}");
    let snap = snapshot(&id, "bazel", "debug", &["test", "//unknown:t"], json!({}));
    let e = prepare(&mut p, &host.invocation(), Some(&snap)).unwrap_err();
    assert!(e.to_string().contains("sync"), "{e}");
    let snap = snapshot(&id, "bazel", "debug", &["build", "//java/com/x:lib"], json!({}));
    assert!(prepare(&mut p, &host.invocation(), Some(&snap)).is_err());
}

#[test]
fn saved_configs_get_args_from_params() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let params = json!({
        "mode": "test", "targets": "//java/com/x:FooTest", "bazelFlags": "-c dbg --config='my cfg'",
        "programArgs": "a", "testFilter": "com.x.FooTest.testA$", "env": "A=1\n# comment\nB=x y", "debugPort": "6000"
    });
    let snap = snapshot("plugin:gleisdreieck.bazel:bazel:1234abcd", "bazel", "run", &[], params.clone());
    let r = reply(prepare(&mut p, &host.invocation(), Some(&snap)));
    assert_eq!(r["isTest"], true);
    assert!(r.get("command").is_none(), "bazel is granted and already the command");
    assert!(r.get("javaDebug").is_none());
    assert!(r.get("env").is_none(), "tests pass env as --test_env");
    let a = strs(&r["args"]);
    assert_eq!(a[..2], ["test".to_string(), "//java/com/x:FooTest".to_string()]);
    for want in [
        "--test_output=all",
        "--test_env=A=1",
        "--test_env=B=x y",
        "-c",
        "dbg",
        "--config=my cfg",
        "--test_filter=com.x.FooTest.testA$",
        "--test_arg=a",
    ] {
        assert!(a.contains(&want.to_string()), "{want} in {a:?}");
    }
    // Debug of the same saved config uses its own port.
    let snap = snapshot("plugin:gleisdreieck.bazel:bazel:1234abcd", "bazel", "debug", &[], params);
    let r = reply(prepare(&mut p, &host.invocation(), Some(&snap)));
    assert_eq!(r["javaDebug"]["port"], 6000);
    assert!(strs(&r["args"]).contains(&"--test_arg=--wrapper_script_flag=--debug=6000".to_string()));
}

#[test]
fn saved_run_configs_pass_env_to_the_process_and_switch_to_bazelisk() {
    let host = MockHost::install().with_capabilities(&["project.read", "process:bazelisk"]);
    let mut p = plugin(&["project.read", "process:bazelisk"]);
    let params = json!({"mode": "run", "targets": "//java/com/x:app", "programArgs": "--port 8080", "env": "PORT=1"});
    let snap = snapshot("plugin:gleisdreieck.bazel:bazel:1", "bazel", "run", &[], params);
    let r = reply(prepare(&mut p, &host.invocation(), Some(&snap)));
    assert_eq!(r["isTest"], false);
    assert_eq!(r["command"], "bazelisk");
    assert_eq!(r["env"], json!({"PORT": "1"}));
    let a = strs(&r["args"]);
    assert_eq!(a.last().map(String::as_str), Some("8080"));
    assert!(a.contains(&"--".to_string()));
}

#[test]
fn invalid_params_are_reported() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    for (params, needle) in [
        (json!({"mode": "test", "targets": "  "}), "no Bazel targets"),
        (json!({"mode": "deploy", "targets": "//a:b"}), "unknown mode"),
        (json!({"mode": "run", "targets": "//a:b", "env": "NOEQUALS"}), "KEY=VALUE"),
        (json!({"mode": "run", "targets": "//a:b", "bazelFlags": "'open"}), "bazelFlags"),
    ] {
        let snap = snapshot("plugin:gleisdreieck.bazel:bazel:1", "bazel", "run", &[], params);
        let e = prepare(&mut p, &host.invocation(), Some(&snap)).unwrap_err();
        assert!(e.to_string().contains(needle), "{e} / {needle}");
    }
    assert!(matches!(prepare(&mut p, &host.invocation(), Some("{not json")), Err(Error::Invalid(_))));
}

#[test]
fn no_argument_shows_an_info_message() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    assert_eq!(prepare(&mut p, &host.invocation(), None).unwrap(), None);
    assert_eq!(host.notifications().len(), 1);
}

#[test]
fn target_lists_and_env_follow_hirschgarten() {
    assert_eq!(
        labels_of_args(&["test".into(), "//a:b".into(), "//c:d".into(), "--x".into(), "//e:f".into()]),
        ["//a:b", "//c:d"]
    );
    assert_eq!(
        parse_env("A=1\n\n  B = 2\n").unwrap(),
        [("A".to_string(), "1".to_string()), ("B".to_string(), " 2".to_string())]
    );
    assert!(parse_env("A B=1").is_err());
}
