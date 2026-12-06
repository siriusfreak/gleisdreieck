use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, abs, export_to_host, plugin};
use openidea_plugin::mock::MockHost;

fn cmd(p: &mut Gleisdreieck, host: &MockHost, id: &str, arg: Option<&str>) -> Result<Option<String>, Error> {
    crate::commands::route(p, id, &host.invocation(), arg)
}

#[test]
fn test_and_run_target_accept_labels_view_keys_and_picks() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    cmd(&mut p, &host, "test-target", Some("tt://java/com/x:FooTest")).unwrap();
    cmd(&mut p, &host, "run-target", Some("@@//java/com/x:app")).unwrap();
    host.answer_next_prompt(Some(&["//go/pkg:pkg_test"]));
    cmd(&mut p, &host, "test-target", None).unwrap();
    host.answer_next_prompt(None);
    cmd(&mut p, &host, "run-target", None).unwrap();
    let runs: Vec<String> = host.configuration_runs().into_iter().map(|r| r.1).collect();
    let id = |k, l| gd_runtest::ids::config_id(k, l);
    assert_eq!(
        runs,
        [
            id(ConfigKind::Test, "//java/com/x:FooTest"),
            id(ConfigKind::Run, "//java/com/x:app"),
            id(ConfigKind::Test, "//go/pkg:pkg_test"),
        ]
    );
}

#[test]
fn test_path_runs_all_tests_below_a_directory() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    cmd(&mut p, &host, "test-path", Some("p:java/com/x")).unwrap();
    cmd(&mut p, &host, "test-path", Some("d:java")).unwrap();
    cmd(&mut p, &host, "test-path", Some(&abs("go"))).unwrap();
    host.select_paths(&[&abs("py"), &abs("cc")]);
    cmd(&mut p, &host, "test-path", None).unwrap();
    cmd(&mut p, &host, "test-path", Some("p:")).unwrap();
    let runs = host.configuration_runs();
    assert!(runs.iter().all(|r| r.1 == "bz-adhoc-test"));
    let labels: Vec<Vec<String>> = runs.iter().map(|r| prepare_labels(&r.2)).collect();
    assert_eq!(
        labels,
        [vec!["//java/com/x/..."], vec!["//java/..."], vec!["//go/..."], vec!["//py/...", "//cc/..."], vec!["//..."]]
    );
    assert_eq!(dir_pattern("."), "//...");
}

fn prepare_labels(args: &[String]) -> Vec<String> {
    crate::run::prepare::labels_of_args(args)
}

#[test]
fn save_run_config_upserts_a_bazel_config_and_opens_it() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let saved = cmd(&mut p, &host, "save-run-config", Some("tt://java/com/x:FooTest")).unwrap().unwrap();
    let drafts = host.saved_run_configs();
    let d = &drafts[&saved];
    assert_eq!(d.type_id, "bazel");
    assert_eq!(d.name, "test //java/com/x:FooTest");
    assert_eq!(d.command.as_deref(), Some("bazel"));
    let param = |k: &str| d.params.iter().find(|(pk, _)| pk == k).map(|(_, v)| v.as_str());
    assert_eq!(param("mode"), Some("test"));
    assert_eq!(param("targets"), Some("//java/com/x:FooTest"));
    assert_eq!(param("debugPort"), Some("5005"));
    assert_eq!(d.args[..2], ["test".to_string(), "//java/com/x:FooTest".to_string()]);
    assert_eq!(host.opened_edit_configurations(), [Some(saved)]);
    let n = host.notifications();
    assert!(n.iter().any(|n| format!("{n:?}").contains("console output only")), "{n:?}");
    assert!(cmd(&mut p, &host, "save-run-config", None).is_err());
}

#[test]
fn debug_entry_opens_the_listed_config_or_saves_one() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let ctx = host.invocation();
    perform(&mut p, &ctx, ROOT, "//java/com/x:FooTest", "debug").unwrap();
    let foo = gd_runtest::ids::config_id(ConfigKind::Test, "//java/com/x:FooTest");
    assert_eq!(host.opened_edit_configurations(), [Some(crate::run::full_config_id(&foo))]);
    assert!(format!("{:?}", host.notifications()).contains("Press Debug"));
    // Not listed: saved first.
    p.exported.forget(ROOT);
    perform(&mut p, &ctx, ROOT, "//java/com/x:app", "debug").unwrap();
    assert_eq!(host.saved_run_configs().len(), 1);
    // Non-JVM targets are refused with the B13 message.
    let e = perform(&mut p, &ctx, ROOT, "//go/pkg:pkg_test", "debug").unwrap_err();
    assert!(e.to_string().contains("Go"), "{e}");
}

#[test]
fn target_actions_use_the_build_file_caret_or_the_owning_targets() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let build =
        "java_library(\n    name = \"lib\",\n)\n\njava_binary(\n    name = \"app\",\n    srcs = [\"App.java\"],\n)\n";
    host.open_editor(&abs("java/com/x/BUILD.bazel"), "starlark", build, &[(6, 4, 6, 4)]);
    host.answer_next_prompt(Some(&["copy"]));
    cmd(&mut p, &host, "target-actions", None).unwrap();
    assert_eq!(host.clipboard().as_deref(), Some("//java/com/x:app"));
    // Without editor.read: a pick over every target of the BUILD file.
    p.caps = crate::state::CapSet::from_capabilities(&["process:bazel".to_string(), "clipboard".to_string()]);
    host.answer_next_prompt(Some(&["//java/com/x:lib"]));
    host.answer_next_prompt(Some(&["copy"]));
    cmd(&mut p, &host, "target-actions", None).unwrap();
    assert_eq!(host.clipboard().as_deref(), Some("//java/com/x:lib"));
    // A source file: its owners plus executable dependents.
    host.open_editor(&abs("java/com/x/Lib.java"), "java", "class Lib {}", &[]);
    let (labels, _) = editor_targets(&mut p, &host.invocation(), ROOT).unwrap();
    assert_eq!(labels[0], "//java/com/x:lib");
    assert!(labels.contains(&"//java/com/x:app".to_string()), "{labels:?}");
    // An argument skips the target pick; "run" launches.
    host.answer_next_prompt(Some(&["run"]));
    cmd(&mut p, &host, "target-actions", Some("//java/com/x:app")).unwrap();
    assert_eq!(host.configuration_runs().len(), 1);
}

#[test]
fn run_anything_fallback_arrives_through_run_target() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    export_to_host(&mut p, &host);
    let arg = serde_json::json!({"runAnything": "test //go/pkg:pkg_test --test_output=errors", "root": ROOT});
    cmd(&mut p, &host, "run-target", Some(&arg.to_string())).unwrap();
    let runs = host.configuration_runs();
    assert_eq!(runs[0].1, "bz-adhoc-test");
    assert_eq!(
        runs[0].2[..3],
        ["test".to_string(), "//go/pkg:pkg_test".to_string(), "--test_output=errors".to_string()]
    );
}

#[test]
fn unknown_run_commands_are_not_found() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    assert!(matches!(cmd(&mut p, &host, "run-nothing", None), Err(Error::NotFound(_))));
    assert!(matches!(perform(&mut p, &host.invocation(), ROOT, "//a:b", "dance"), Err(Error::Invalid(_))));
}
