use super::*;
use crate::state::{CapSet, ProjectUi};
use openidea_plugin::mock::MockHost;

fn line(json: &str) -> EnsureLine {
    EnsureLine::parse(json).unwrap()
}

#[test]
fn ensure_codes_map_to_fallback_reasons() {
    assert_eq!(reason_of(&line(r#"{"ok":true}"#)), None);
    for retry in ["starting", "lock_failed", "bad_args", "some_new_code"] {
        assert_eq!(reason_of(&line(&format!(r#"{{"ok":false,"code":"{retry}"}}"#))), None, "{retry}");
    }
    assert_eq!(
        reason_of(&line(r#"{"ok":false,"code":"path_too_long"}"#)),
        Some(FallbackReason::PathTooLong { limit: 54 })
    );
    assert_eq!(
        reason_of(&line(r#"{"ok":false,"code":"incompatible"}"#)),
        Some(FallbackReason::Incompatible { daemon: "?".into(), side: UpdateSide::Daemon })
    );
    assert_eq!(
        reason_of(&line(r#"{"ok":false,"code":"other_host"}"#)),
        Some(FallbackReason::OtherHost { host: String::new() })
    );
}

#[test]
fn engine_setting_values() {
    assert_eq!(EngineSetting::parse(None), EngineSetting::Auto);
    assert_eq!(EngineSetting::parse(Some("auto")), EngineSetting::Auto);
    assert_eq!(EngineSetting::parse(Some("daemon")), EngineSetting::Daemon);
    assert_eq!(EngineSetting::parse(Some("inIde")), EngineSetting::InIde);
    assert_eq!(EngineSetting::parse(Some("nonsense")), EngineSetting::Auto);
}

#[test]
fn socket_candidates_follow_section_3_2() {
    let _host = MockHost::install();
    let mut p = Gleisdreieck { caps: CapSet::from_capabilities(&[paths::IPC_GRANT.to_string()]), ..Default::default() };
    let c = socket_candidates(&p, "/src/mono/sub");
    assert_eq!(c, [format!("~/.cache/gleisdreieck/run/{}.sock", paths::hash12("/src/mono/sub"))]);
    // With the XDG grant (Linux non-local homes) its name comes first.
    p.caps = CapSet::from_capabilities(&[paths::IPC_GRANT.to_string(), paths::IPC_GRANT_XDG.to_string()]);
    let c = socket_candidates(&p, "/src/mono/sub");
    assert_eq!(c.len(), 2);
    assert!(c[0].starts_with("$XDG_RUNTIME_DIR/gleisdreieck/"));
    assert!(has_ipc_grant(&p));
    assert!(!has_ipc_grant(&Gleisdreieck::default()));
}

#[test]
fn hello_and_root_open_parameters() {
    let host = MockHost::install();
    let h = hello_params(Some(gd_proto::Resume { session: 3, token: "t".into(), after: 9 }), 45);
    assert_eq!(h.proto, PROTO);
    assert_eq!(h.client.kind, gd_proto::ClientKind::Plugin);
    assert_eq!(h.idle_exit_min, 45);
    assert!(!h.push);
    assert_eq!(h.resume.unwrap().after, 9);
    assert_eq!(hello_params(None, 30).client.instance, hello_params(None, 30).client.instance, "one id per instance");
    // root.open carries grants, settings, trust and the fallback's `meta.written` (E-15).
    let caps: Vec<String> = ["process:bazelisk", "project.write"].iter().map(|s| s.to_string()).collect();
    let mut p = Gleisdreieck { caps: CapSet::from_capabilities(&caps), ..Default::default() };
    p.roots.insert("/project".into(), ProjectUi::default());
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    super::super::events::record_written(&mut io, "/project", &[(".classpath".into(), 5)]);
    host.set_setting("largeRepoTargets", "250000");
    link(&mut p, "/project").v3 = read_v3_settings();
    let o = root_open_params(&mut p, "/project");
    assert_eq!(o.root, "/project");
    assert!(o.trusted);
    assert!(!o.grants.bazel && o.grants.bazelisk && o.grants.project_write && !o.grants.run_output);
    assert_eq!(o.settings.large_repo_targets, 250_000);
    assert_eq!(o.settings.bazel_program, "auto");
    assert_eq!(o.written.get(".classpath"), Some(&5));
}

#[test]
fn roots_and_resume_tokens_persist_in_host_storage() {
    let _host = MockHost::install();
    let mut p = Gleisdreieck::default();
    p.roots.insert("/a".into(), ProjectUi { mode: Mode::Daemon, ..Default::default() });
    p.roots.insert("/b".into(), ProjectUi { mode: Mode::Fallback(FallbackReason::Forced), ..Default::default() });
    p.roots
        .insert("/c".into(), ProjectUi { mode: Mode::Reconnecting { attempt: 1, next_ms: 0 }, ..Default::default() });
    persist_roots(&p);
    assert_eq!(persisted_roots(), ["/a", "/c"]);
    assert!(stored_resume("abc").is_none());
    store_resume("abc", &gd_proto::Resume { session: 2, token: "tok".into(), after: 7 });
    assert_eq!(stored_resume("abc").unwrap().token, "tok");
}

#[test]
fn crash_window_counts_recent_deaths_only() {
    let _host = MockHost::install();
    let mut p = Gleisdreieck::default();
    sys::set_now_ms(Some(1_000_000));
    assert!(!note_death(&mut p, "/r"));
    sys::set_now_ms(Some(1_000_000 + 300_000));
    assert!(!note_death(&mut p, "/r"));
    sys::set_now_ms(Some(1_000_000 + 700_000)); // the first one is older than 10 min
    assert!(!note_death(&mut p, "/r"));
    sys::set_now_ms(Some(1_000_000 + 800_000));
    assert!(note_death(&mut p, "/r"));
    sys::set_now_ms(None);
}
