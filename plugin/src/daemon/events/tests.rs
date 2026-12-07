use super::*;
use gd_proto::{
    BuildDiagWire, Channel, FileDiags, JobKind, Level, Outcome, Phase, SeverityWire, UiAction, WrittenFile,
};

fn frame(seq: u64, root: Option<&str>, ev: Event) -> EventFrame {
    EventFrame { seq, root: root.map(str::to_string), ev }
}

#[test]
fn every_event_kind_converts() {
    let r = "/ws";
    let status =
        Event::Status { text: "Bazel: indexing".into(), tooltip: "t".into(), phase: Phase::Walking, busy: true };
    assert_eq!(
        to_effects(r, &status),
        [Effect::Status { root: r.into(), text: "Bazel: indexing".into(), tooltip: "t".into() }]
    );
    let notify = Event::Notify {
        level: Level::Warning,
        title: "T".into(),
        body: "B".into(),
        actions: vec![UiAction { label: "Retry".into(), command: "daemon-connect".into(), arg: Some("x".into()) }],
        key: None,
    };
    match &to_effects(r, &notify)[..] {
        [Effect::Notify { root, level, actions, .. }] => {
            assert_eq!(root.as_deref(), Some(r));
            assert_eq!(*level, gd_engine::Level::Warning);
            assert_eq!(actions[0].arg.as_deref(), Some("x"));
        }
        other => panic!("{other:?}"),
    }
    let out = Event::Output { channel: Channel::BazelBuild, job: Some(3), text: "x".into(), truncated: true };
    match &to_effects(r, &out)[..] {
        [Effect::Output { channel, text }] => {
            assert_eq!(*channel, "Bazel Build");
            assert!(text.starts_with('x') && text.contains("truncated"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(channel_name(&Channel::Unknown), "Bazel");
    let diag = BuildDiagWire {
        path: "/ws/a.java".into(),
        line: 3,
        column: Some(2),
        severity: SeverityWire::Warning,
        message: "m".into(),
        label: None,
    };
    let diags = |part| Event::Diagnostics {
        set: gd_proto::DiagSet::Build,
        files: vec![FileDiags { path: "/ws/a.java".into(), diags: vec![diag.clone()] }],
        replace: true,
        part,
        parts: 2,
    };
    match &to_effects(r, &diags(0))[..] {
        [Effect::Diagnostics { set, files, replace, .. }] => {
            assert_eq!(*set, gd_engine::DiagSet::Build);
            assert!(*replace);
            assert_eq!(files[0].diags[0].severity, gd_core::Severity::Warning);
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(&to_effects(r, &diags(1))[..], [Effect::Diagnostics { replace: false, .. }]));
    let unknown_set =
        Event::Diagnostics { set: gd_proto::DiagSet::Unknown, files: vec![], replace: true, part: 0, parts: 1 };
    assert!(to_effects(r, &unknown_set).is_empty());
    assert_eq!(
        to_effects(r, &Event::IndexChanged { generation: 2, scope: ChangeScope::All }),
        [Effect::IndexChanged { root: r.into() }]
    );
    assert_eq!(
        to_effects(r, &Event::RunConfigsChanged { generation: 2 }),
        [Effect::RunConfigsChanged { root: r.into() }]
    );
    assert_eq!(
        to_effects(r, &Event::FileNotes { unsynced: vec!["/ws/x".into()] }),
        [Effect::FileNotes { root: r.into(), unsynced: vec!["/ws/x".into()] }]
    );
    for (k, want) in [
        (JobKind::QuickSync, gd_engine::JobKind::QuickSync),
        (JobKind::Sync, gd_engine::JobKind::Sync),
        (JobKind::PartialSync, gd_engine::JobKind::PartialSync),
        (JobKind::Build, gd_engine::JobKind::Build),
        (JobKind::Gazelle, gd_engine::JobKind::Gazelle),
        (JobKind::ModelWrite, gd_engine::JobKind::ModelWrite),
        (JobKind::Index, gd_engine::JobKind::Sync),
        (JobKind::Query, gd_engine::JobKind::Command),
        (JobKind::Unknown, gd_engine::JobKind::Command),
    ] {
        let e = Event::JobFinished { job: 9, kind: k, ok: true, outcome: Outcome::Complete };
        assert_eq!(to_effects(r, &e), [Effect::JobFinished { root: r.into(), job: 9, kind: want, ok: true }]);
    }
    // Plugin-internal or unknown kinds give no effect.
    for e in [
        Event::JobStarted { job: 1, kind: JobKind::Sync, title: String::new(), owner_session: 1 },
        Event::JobProgress { job: 1, phase: String::new(), done: 0, total: None },
        Event::AnalysisReady { aspect_gen: 1, files: vec![] },
        Event::ModelWritten { files: vec![] },
        Event::Overflow { dropped: 1 },
        Event::Unknown,
    ] {
        assert!(to_effects(r, &e).is_empty(), "{e:?}");
    }
}

#[test]
fn pages_route_events_and_evict_caches() {
    let mut caches = Caches::default();
    caches.dirs.put("a".into(), "a", gd_index::DirState::Missing);
    caches.dirs.put("b".into(), "b", gd_index::DirState::Missing);
    let roots = vec!["/ws".to_string(), "/ws/sub".to_string()];
    let frames = vec![
        frame(
            1,
            None,
            Event::IndexChanged { generation: 5, scope: ChangeScope::Packages { packages: vec!["a".into()] } },
        ),
        frame(
            2,
            Some("/ws/sub"),
            Event::Status { text: "s".into(), tooltip: String::new(), phase: Phase::Ready, busy: true },
        ),
        frame(3, Some("/other"), Event::FileNotes { unsynced: vec![] }),
        frame(
            4,
            Some("/ws"),
            Event::ModelWritten { files: vec![WrittenFile { path: ".classpath".into(), hash: 255 }] },
        ),
        frame(5, None, Event::Restarting { reason: "upgrade".into() }),
        frame(6, None, Event::Unknown),
    ];
    let d = apply_page(&mut caches, &frames, &roots);
    assert!(!caches.dirs.contains(&"a".to_string()));
    assert!(caches.dirs.contains(&"b".to_string()));
    // Workspace events go to both roots, root events to that root, other roots' events nowhere.
    let index_changed: Vec<&String> =
        d.effects.iter().filter(|(_, e)| matches!(e, Effect::IndexChanged { .. })).map(|(r, _)| r).collect();
    assert_eq!(index_changed, ["/ws", "/ws/sub"]);
    assert_eq!(d.busy, [("/ws/sub".to_string(), true)]);
    assert!(!d.effects.iter().any(|(_, e)| matches!(e, Effect::FileNotes { .. })));
    assert_eq!(d.written, [("/ws".to_string(), vec![(".classpath".to_string(), 255)])]);
    assert!(d.restarting);
    assert_eq!(d.skipped, 1);
    // Overflow and `All` evict everything.
    let d = apply_page(&mut caches, &[frame(7, None, Event::Overflow { dropped: 3 })], &roots);
    assert!(d.refetch);
    assert!(caches.dirs.is_empty());
}

#[test]
fn model_written_updates_meta_written() {
    let host = openidea_plugin::mock::MockHost::install();
    let mut io = crate::hostio::SdkHostIo::new(&crate::state::CapSet::default());
    record_written(&mut io, "/ws", &[(".classpath".into(), 0xabc), ("pyrightconfig.json".into(), 1)]);
    let meta = gd_engine::persist::Meta::load(&mut io, "/ws").unwrap();
    assert_eq!(meta.written.get(".classpath").map(String::as_str), Some("0000000000000abc"));
    // And back into `RootOpen.written`.
    let w = written_of(&mut io, "/ws");
    assert_eq!(w.get(".classpath"), Some(&0xabc));
    assert_eq!(w.get("pyrightconfig.json"), Some(&1));
    assert!(written_of(&mut io, "/none").is_empty());
    record_written(&mut io, "/ws", &[]);
    drop(host);
}
