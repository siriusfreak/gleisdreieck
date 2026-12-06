use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, plugin};
use openidea_plugin::mock::MockHost;

fn ids(v: &[PluginExecutionConfiguration]) -> Vec<String> {
    v.iter().map(|c| c.launch.config.id.clone()).collect()
}

#[test]
fn nothing_without_a_bazel_program_grant() {
    let _host = MockHost::install().with_capabilities(&["project.read", "events", "storage"]);
    let mut p = plugin(&["project.read", "events", "storage"]);
    assert!(execution_configurations(&mut p, ROOT).is_empty());
    assert!(p.exported.get(ROOT).is_none());
}

#[test]
fn bazelisk_is_used_when_only_it_is_granted() {
    let _host = MockHost::install().with_capabilities(&["project.read", "process:bazelisk"]);
    let mut p = plugin(&["project.read", "process:bazelisk"]);
    let v = execution_configurations(&mut p, ROOT);
    assert!(!v.is_empty());
    assert!(v.iter().all(|c| c.launch.config.program == "bazelisk"));
    // An explicit `bazel` setting without the grant exports nothing.
    p.roots.get_mut(ROOT).unwrap().settings.program = "bazel".into();
    assert!(execution_configurations(&mut p, ROOT).is_empty());
}

#[test]
fn computed_from_the_index_when_no_file_exists() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let v = execution_configurations(&mut p, ROOT);
    let ids = ids(&v);
    assert_eq!(&ids[..3], ["bz-adhoc-test", "bz-adhoc-run", "bz-adhoc-build"]);
    let foo = gd_runtest::ids::config_id(gd_runtest::ids::ConfigKind::Test, "//java/com/x:FooTest");
    let app = gd_runtest::ids::config_id(gd_runtest::ids::ConfigKind::Run, "//java/com/x:app");
    assert!(ids.contains(&foo) && ids.contains(&app), "{ids:?}");
    // Libraries, genrules and external targets get no per-target entry.
    assert_eq!(ids.len(), 3 + 7, "{ids:?}");
    for c in &v {
        let rc = &c.launch.config;
        assert!(gd_runtest::ids::is_valid_id(&rc.id), "{}", rc.id);
        assert_eq!(rc.program, "bazel");
        assert_eq!(rc.cwd, None);
        assert_eq!(c.output_mode, OutputMode::Pipes);
        assert_eq!(rc.framework.as_deref() == Some("plugin"), rc.test, "{}", rc.id);
    }
    let t = v.iter().find(|c| c.launch.config.id == foo).unwrap();
    assert_eq!(t.launch.config.name, "test //java/com/x:FooTest");
    assert_eq!(t.launch.config.args[..2], ["test".to_string(), "//java/com/x:FooTest".to_string()]);
    // Per-root BEP file name (two windows exporting the same label never share one).
    let h = gd_engine::persist::root_hash(ROOT);
    let plain = gd_runtest::ids::bep_file_for(&foo);
    let bep = format!(
        "--build_event_json_file=/openidea/plugin-data/mock/files/bep-run-{h}-{}",
        plain.strip_prefix("bep-run-").unwrap()
    );
    assert!(t.launch.config.args.contains(&bep), "{:?}", t.launch.config.args);
    assert_eq!(p.exported.args_of(Some(ROOT), &foo).unwrap().1, t.launch.config.args.as_slice(), "recorded as sent");
    assert!(p.exported.has(ROOT, &foo));
    assert!(!p.exported.has(ROOT, "bz-t-0000000000000000"));
}

#[test]
fn the_engine_file_wins_and_invalid_entries_are_dropped_individually() {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    let h = gd_engine::persist::root_hash(ROOT);
    let file = format!("/openidea/plugin-data/mock/files/{}", gd_engine::persist::names::runconfigs(&h));
    let specs = serde_json::json!([
        {"id": "bz-adhoc-test", "name": "Bazel test (plugin)", "args": [], "test": true, "plugin_tests": true},
        {"id": "bz-t-0123456789abcdef", "name": "test //a:b", "args": ["test", "//a:b"], "test": true, "plugin_tests": true},
        {"id": "BAD ID", "name": "x", "args": [], "test": false, "plugin_tests": false},
        {"id": "bz-r-0123456789abcdef", "name": "", "args": ["run"], "test": false, "plugin_tests": false},
        {"id": "bz-r-1123456789abcdef", "name": "run\u{0007}", "args": ["run"], "test": false, "plugin_tests": false},
        {"id": "bz-t-0123456789abcdef", "name": "duplicate", "args": [], "test": true, "plugin_tests": true}
    ]);
    openidea_plugin::host::fs::write_file(&file, &specs.to_string()).unwrap();
    let v = execution_configurations(&mut p, ROOT);
    assert_eq!(ids(&v), ["bz-adhoc-test", "bz-t-0123456789abcdef"]);
    assert_eq!(v[1].launch.config.args, ["test", "//a:b"]);
    drop(host);
}

#[test]
fn adhoc_only_before_the_first_sync() {
    let _host = MockHost::install().with_capabilities(ALL_CAPS);
    let mut p = crate::state::Gleisdreieck {
        caps: crate::state::CapSet::from_capabilities(&["process:bazel".to_string()]),
        ..Default::default()
    };
    let v = execution_configurations(&mut p, "/elsewhere/");
    assert_eq!(ids(&v), ["bz-adhoc-test", "bz-adhoc-run", "bz-adhoc-build"]);
    assert!(p.exported.has("/elsewhere", "bz-adhoc-run"));
}

#[test]
fn per_target_bep_files_are_named_per_root_and_other_names_are_kept() {
    let id = "bz-t-0123456789abcdef";
    let plain = gd_runtest::ids::bep_file_for(id);
    let tail = plain.strip_prefix("bep-run-").unwrap();
    let mut args: Vec<String> = vec![
        "test".into(),
        "//a:b".into(),
        format!("--build_event_json_file=/data/{plain}"),
        "--build_event_json_file=/data/bep-run-adhoc-1.json".into(),
        "--".into(),
        format!("--build_event_json_file=/data/{plain}"),
    ];
    let mut a = args.clone();
    root_bep_file("aaaa", id, &mut a);
    root_bep_file("bbbb", id, &mut args);
    assert_eq!(a[2], format!("--build_event_json_file=/data/bep-run-aaaa-{tail}"));
    assert_eq!(args[2], format!("--build_event_json_file=/data/bep-run-bbbb-{tail}"));
    assert_ne!(a[2], args[2], "two roots, two files");
    assert_eq!(a[3], "--build_event_json_file=/data/bep-run-adhoc-1.json");
    assert_eq!(a[5], format!("--build_event_json_file=/data/{plain}"), "program args after -- untouched");
    // Idempotent: an already per-root name is kept.
    let before = a.clone();
    root_bep_file("aaaa", id, &mut a);
    assert_eq!(a, before);
}
