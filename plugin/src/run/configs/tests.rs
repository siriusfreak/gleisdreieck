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

mod daemon {
    use super::*;
    use crate::run::launch::remote::testkit::{DaemonPlugin, RUNS_DIR, daemon_plugin, peer, sample_index};
    use gd_proto::methods::{self as m, Method};
    use gd_proto::testkit::Script;

    /// The sample index's specs as the daemon would list them.
    fn sample_specs() -> Vec<ConfigSpec> {
        let prefs = configs::Prefs { max: 100, bep_dir: "/daemon/bep".into(), ..Default::default() };
        configs::export(&sample_index(), &gd_bazel_cli::Common::default(), &prefs)
    }

    /// A daemon listing `specs` in pages of `per_page`.
    fn listing_peer(specs: Vec<ConfigSpec>, per_page: usize) -> gd_proto::testkit::ScriptedPeer {
        let peer = peer();
        peer.on_typed::<m::RunconfigsList>(move |p| {
            let from: usize = p.page.cursor.as_deref().and_then(|c| c.parse().ok()).unwrap_or(0);
            let end = (from + per_page).min(specs.len());
            Ok(gd_proto::Page {
                items: specs[from..end].iter().cloned().map(Into::into).collect(),
                next: (end < specs.len()).then(|| end.to_string()),
                total: Some(specs.len() as u64),
                ..Default::default()
            })
        });
        peer
    }

    fn silent() -> gd_proto::testkit::ScriptedPeer {
        let peer = peer();
        peer.fallback(|r| if r.method == m::HelloM::NAME { Script::Default } else { Script::Silence });
        peer
    }

    fn cache_text() -> Option<String> {
        openidea_plugin::host::fs::read_file(&cache_path(ROOT)?).ok()
    }

    #[test]
    fn the_export_is_served_from_the_cache_file_with_a_silent_daemon() {
        let mut d = daemon_plugin(silent(), 10);
        write_cache(ROOT, sample_specs());
        let t = std::time::Instant::now();
        let v = execution_configurations(&mut d.p, ROOT);
        assert!(t.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(v.len(), 10);
        assert_eq!(d.sent(m::RunconfigsList::NAME), 0);
        assert!(DaemonPlugin::waited_us("export") < 1000);
        // Per-target BEP files are named in the daemon's run directory.
        let foo = gd_runtest::ids::config_id(gd_runtest::ids::ConfigKind::Test, "//java/com/x:FooTest");
        let t = v.iter().find(|c| c.launch.config.id == foo).unwrap();
        let want = format!("--build_event_json_file={}", crate::run::launch::remote_config_bep(RUNS_DIR, ROOT, &foo));
        assert!(t.launch.config.args.contains(&want), "{:?}", t.launch.config.args);
        assert!(want.starts_with(&format!("--build_event_json_file={RUNS_DIR}/")));
    }

    #[test]
    fn a_missing_file_costs_one_list_rpc_and_the_tick_writes_the_file() {
        let mut d = daemon_plugin(listing_peer(sample_specs(), 4), 10);
        assert!(cache_text().is_none());
        let v = execution_configurations(&mut d.p, ROOT);
        assert_eq!(d.sent(m::RunconfigsList::NAME), 1);
        assert_eq!(v.len(), 4, "the first page");
        assert!(DaemonPlugin::waited_us("export") <= 500_000);
        assert!(p_refresh(&d).stale);
        // Ticks: one page per tick, claimed by the next; then the file holds every entry.
        let mut ticks = 0;
        while on_tick(&mut d.p, ROOT) {
            ticks += 1;
            assert!(ticks < 20);
        }
        assert!(DaemonPlugin::waited_us("configs_tick") <= 10_000);
        let written: Vec<ConfigSpec> = serde_json::from_str(&cache_text().unwrap()).unwrap();
        assert_eq!(written, sample_specs());
        assert_eq!(p_refresh(&d).fetched_gen, Some(0));
        let before = d.sent(m::RunconfigsList::NAME);
        assert!(!on_tick(&mut d.p, ROOT), "nothing to do while the generation stands");
        // A new index generation refreshes again (debounced).
        d.client.with(|c| c.meta.g = 5);
        crate::daemon::sys::set_now_ms(Some(crate::daemon::sys::now_ms() + REFRESH_EVERY_MS + 1));
        assert!(on_tick(&mut d.p, ROOT));
        crate::daemon::sys::set_now_ms(None);
        assert_eq!(d.sent(m::RunconfigsList::NAME), before + 1);
        // The export now serves the whole list from the file.
        assert_eq!(execution_configurations(&mut d.p, ROOT).len(), 10);
    }

    /// Ticks until the page in flight is answered; returns the ticks spent.
    fn settle(d: &mut DaemonPlugin) -> usize {
        let mut ticks = 0;
        while on_tick(&mut d.p, ROOT) {
            ticks += 1;
            assert!(ticks < 50);
        }
        ticks
    }

    #[test]
    fn a_failing_list_is_retried_after_the_refresh_interval_not_every_tick() {
        let peer = peer();
        let answers = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = answers.clone();
        let specs = sample_specs();
        peer.on_typed::<m::RunconfigsList>(move |_| {
            // NotReady (T1 running) twice, then the list.
            if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
                return Err(gd_proto::RpcError::new(gd_proto::ErrorCode::NotReady, "index not ready").retry(500));
            }
            Ok(gd_proto::Page { items: specs.iter().cloned().map(Into::into).collect(), ..Default::default() })
        });
        let mut d = daemon_plugin(peer, 10);
        let t0 = crate::daemon::sys::now_ms();
        crate::daemon::sys::set_now_ms(Some(t0));
        invalidate(&mut d.p, ROOT);
        assert!(on_tick(&mut d.p, ROOT), "the first refresh is sent at once");
        settle(&mut d);
        assert_eq!(d.sent(m::RunconfigsList::NAME), 1);
        assert!(p_refresh(&d).stale, "still to do");
        // Further ticks within the interval send nothing (previously: one recomputing request per tick).
        for _ in 0..10 {
            assert!(!on_tick(&mut d.p, ROOT));
        }
        invalidate(&mut d.p, ROOT);
        assert!(!on_tick(&mut d.p, ROOT), "an invalidation does not bypass the backoff");
        assert_eq!(d.sent(m::RunconfigsList::NAME), 1);
        // After the interval: asked again (fails again), then again after another interval (succeeds).
        crate::daemon::sys::set_now_ms(Some(t0 + REFRESH_EVERY_MS));
        assert!(on_tick(&mut d.p, ROOT));
        settle(&mut d);
        assert_eq!(d.sent(m::RunconfigsList::NAME), 2);
        assert!(!on_tick(&mut d.p, ROOT));
        crate::daemon::sys::set_now_ms(Some(t0 + 2 * REFRESH_EVERY_MS));
        assert!(on_tick(&mut d.p, ROOT));
        settle(&mut d);
        crate::daemon::sys::set_now_ms(None);
        assert_eq!(d.sent(m::RunconfigsList::NAME), 3);
        let r = p_refresh(&d);
        assert!(!r.stale && r.retry_at_ms == 0 && r.fetched_gen == Some(0), "{r:?}");
        let written: Vec<ConfigSpec> = serde_json::from_str(&cache_text().unwrap()).unwrap();
        assert_eq!(written, sample_specs());
    }

    fn p_refresh(d: &DaemonPlugin) -> Refresh {
        d.p.exported.refresh_of(ROOT).cloned().unwrap_or_default()
    }

    #[test]
    fn a_missing_file_and_a_silent_daemon_give_the_ad_hoc_entries_after_500_ms() {
        let mut d = daemon_plugin(silent(), 10);
        let v = execution_configurations(&mut d.p, ROOT);
        assert_eq!(ids(&v), ["bz-adhoc-test", "bz-adhoc-run", "bz-adhoc-build"]);
        let waited = DaemonPlugin::waited_us("export");
        assert!((400_000..=500_000).contains(&waited), "{waited}");
        let _ = m::RunconfigsList::NAME;
    }
}
