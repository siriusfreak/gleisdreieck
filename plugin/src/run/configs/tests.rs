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
        let (text, h) = file_text(sample_specs());
        write_cache(ROOT, &text, h, &mut BTreeMap::new());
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

    /// A refresh that returns the list this instance already wrote does not write the file again (one host write of up
    /// to 4 MiB on a root tick, gate G3-4); a missing file is written again.
    #[test]
    fn an_unchanged_list_is_not_written_again() {
        let mut d = daemon_plugin(listing_peer(sample_specs(), 10), 10);
        invalidate(&mut d.p, ROOT);
        settle(&mut d);
        assert!(cache_text().is_some());
        // A marker shows whether the next refresh rewrites the file.
        let path = cache_path(ROOT).unwrap();
        openidea_plugin::host::fs::write_file(&path, "[]").unwrap();
        d.client.with(|c| c.meta.g = 9);
        crate::daemon::sys::set_now_ms(Some(crate::daemon::sys::now_ms() + REFRESH_EVERY_MS + 1));
        settle(&mut d);
        assert_eq!(cache_text().as_deref(), Some("[]"), "same list: not written again");
        assert_eq!(p_refresh(&d).fetched_gen, Some(9));
        // Missing (here: unreadable as a list) → the export asks the daemon and the next refresh writes it.
        let _ = execution_configurations(&mut d.p, ROOT);
        crate::daemon::sys::set_now_ms(Some(crate::daemon::sys::now_ms() + REFRESH_EVERY_MS + 1));
        settle(&mut d);
        crate::daemon::sys::set_now_ms(None);
        let written: Vec<ConfigSpec> = serde_json::from_str(&cache_text().unwrap()).unwrap();
        assert_eq!(written, sample_specs());
    }

    /// While the editor providers run, the complete list waits for a pause of `EDITOR_QUIET_MS` before it is written
    /// (one host write of up to 4 MiB on a tick, gate G3-4), and the tick keeps running until it is.
    #[test]
    fn the_file_is_written_in_a_pause_of_the_editor() {
        let mut d = daemon_plugin(listing_peer(sample_specs(), 10), 10);
        let t0 = crate::daemon::sys::now_ms();
        crate::daemon::sys::set_now_ms(Some(t0));
        crate::prof::note_editor_call();
        invalidate(&mut d.p, ROOT);
        for _ in 0..5 {
            assert!(on_tick(&mut d.p, ROOT), "busy until written");
        }
        assert!(cache_text().is_none(), "typing: not written yet");
        crate::daemon::sys::set_now_ms(Some(t0 + crate::daemon::bootstrap::EDITOR_QUIET_MS));
        on_tick(&mut d.p, ROOT);
        crate::daemon::sys::set_now_ms(None);
        let written: Vec<ConfigSpec> = serde_json::from_str(&cache_text().unwrap()).unwrap();
        assert_eq!(written, sample_specs());
    }

    /// A reopened project and a rebuilt instance find their unchanged list on disk and do not write it again (gate
    /// G4-5: one 21–25 ms host write each at R1M); the rebuilt instance reads the file once instead. A changed list
    /// is written, as bytes.
    #[test]
    fn an_unchanged_file_is_not_rewritten_after_a_reopen_or_an_instance_rebuild() {
        let mut d = daemon_plugin(listing_peer(sample_specs(), 10), 10);
        crate::daemon::bootstrap::forget_pending_stores();
        crate::prof::set_sim_io(0, 0);
        invalidate(&mut d.p, ROOT);
        settle(&mut d);
        assert_eq!(crate::prof::sim_io().writes, 1);
        let path = cache_path(ROOT).unwrap();
        // Project closed and reopened.
        d.p.exported.forget(ROOT);
        let next = crate::daemon::sys::now_ms() + REFRESH_EVERY_MS + 1;
        crate::daemon::sys::set_now_ms(Some(next));
        invalidate(&mut d.p, ROOT);
        settle(&mut d);
        assert_eq!(
            crate::prof::sim_io(),
            crate::prof::SimIo { writes: 1, ..Default::default() },
            "nothing read or written"
        );
        // Instance rebuilt: the file is read once and found unchanged.
        d.p.exported = Exported::default();
        crate::daemon::sys::set_now_ms(Some(next + REFRESH_EVERY_MS + 1));
        invalidate(&mut d.p, ROOT);
        settle(&mut d);
        assert_eq!((crate::prof::sim_io().writes, crate::prof::sim_io().reads), (1, 1));
        // Another rebuild finds a different file (written by the in-IDE engine meanwhile): written again, as bytes.
        d.p.exported = Exported::default();
        openidea_plugin::host::fs::write_file(&path, "[]").unwrap();
        crate::daemon::sys::set_now_ms(Some(next + 2 * (REFRESH_EVERY_MS + 1)));
        invalidate(&mut d.p, ROOT);
        settle(&mut d);
        crate::daemon::sys::set_now_ms(None);
        assert_eq!((crate::prof::sim_io().writes, crate::prof::sim_io().reads), (2, 2));
        let bytes = openidea_plugin::host::fs::read_bytes(&path).unwrap();
        assert_eq!(serde_json::from_slice::<Vec<ConfigSpec>>(&bytes).unwrap(), sample_specs());
    }

    /// The cache write keeps `WRITE_SPACING_MS` from other deferred host writes (a storage value written by the same
    /// or another root's tick), so one tick never makes two (gate G4-5: 37.5 + 25.3 ms within 5 s at R1M).
    #[test]
    fn the_file_write_keeps_its_distance_from_other_deferred_writes() {
        let mut d = daemon_plugin(listing_peer(sample_specs(), 10), 10);
        crate::daemon::bootstrap::forget_pending_stores();
        let t0 = crate::daemon::sys::now_ms();
        crate::daemon::sys::set_now_ms(Some(t0));
        crate::daemon::bootstrap::note_deferred_write();
        invalidate(&mut d.p, ROOT);
        for _ in 0..5 {
            assert!(on_tick(&mut d.p, ROOT), "busy until written");
        }
        assert!(cache_text().is_none(), "a storage write was just made");
        crate::daemon::sys::set_now_ms(Some(t0 + crate::daemon::bootstrap::WRITE_SPACING_MS));
        assert!(!on_tick(&mut d.p, ROOT));
        crate::daemon::sys::set_now_ms(None);
        assert!(cache_text().is_some());
        assert!(!crate::daemon::bootstrap::deferred_write_due(crate::daemon::sys::now_ms()), "and it counts as one");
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

    /// `n` per-target entries of the size a large workspace exports (≈ 400 bytes each; 1 200 ≈ 0.5 MB of JSON).
    fn big_specs(n: usize, salt: &str) -> Vec<ConfigSpec> {
        (0..n)
            .map(|i| {
                let label = format!("//ads/api/alpha/service_{i}/handlers:handler_{i}_test{salt}");
                ConfigSpec {
                    id: gd_runtest::ids::config_id(gd_runtest::ids::ConfigKind::Test, &label),
                    name: format!("test {label}"),
                    args: vec![
                        "test".into(),
                        "--build_event_json_file=/Users/someone/Library/Application Support/OpenIDEA/plugins/data/\
                         gleisdreieck.bazel/bep-run-0123456789abcdef.json"
                            .into(),
                        "--build_event_publish_all_actions".into(),
                        "--test_output=errors".into(),
                        "--remote_download_regex=.*/testlogs/.*".into(),
                        "--color=yes".into(),
                        "--curses=no".into(),
                        "--".into(),
                        label,
                    ],
                    test: true,
                    plugin_tests: true,
                }
            })
            .collect()
    }

    /// Cache-file writes and reads (each costing simulated time) and tick times of one root at R1M (gate G4-5): the
    /// first refresh, six T2 commits with an unchanged list, a project close + reopen, an instance rebuild, then a
    /// changed list.
    fn simulate_cache_session(write_ms: u64, read_ms: u64) -> ([u64; 5], u64, usize, u64) {
        let list = std::sync::Arc::new(std::sync::Mutex::new(big_specs(MAX_REMOTE_CONFIGS, "")));
        let peer = peer();
        let l = list.clone();
        peer.on_typed::<m::RunconfigsList>(move |p| {
            let specs = l.lock().unwrap();
            let from: usize = p.page.cursor.as_deref().and_then(|c| c.parse().ok()).unwrap_or(0);
            let end = (from + 300).min(specs.len());
            Ok(gd_proto::Page {
                items: specs[from..end].iter().cloned().map(Into::into).collect(),
                next: (end < specs.len()).then(|| end.to_string()),
                total: Some(specs.len() as u64),
                ..Default::default()
            })
        });
        let mut d = daemon_plugin(peer, 10);
        crate::daemon::bootstrap::forget_pending_stores();
        let t0 = crate::daemon::sys::now_ms();
        crate::prof::set_sim_io(write_ms, read_ms);
        let mut writes = [0; 5];
        let (mut slow, mut longest) = (0, 0);
        let mut now = t0;
        let mut step = |d: &mut DaemonPlugin, i: usize, gen_bump: bool| {
            now += REFRESH_EVERY_MS + 1;
            crate::daemon::sys::set_now_ms(Some(now));
            if gen_bump {
                d.client.with(|c| c.meta.g += 1);
            } else {
                invalidate(&mut d.p, ROOT);
            }
            let before = crate::prof::sim_io().writes;
            for _ in 0..50 {
                let t = std::time::Instant::now();
                let busy = on_tick(&mut d.p, ROOT);
                let ms = t.elapsed().as_millis() as u64;
                longest = longest.max(ms);
                slow += usize::from(ms >= crate::prof::SLOW_CALL_MS);
                if !busy {
                    break;
                }
                now += 250;
                crate::daemon::sys::set_now_ms(Some(now));
            }
            writes[i] += crate::prof::sim_io().writes - before;
        };
        step(&mut d, 0, false);
        for _ in 0..6 {
            step(&mut d, 1, true);
        }
        d.p.exported.forget(ROOT);
        step(&mut d, 2, false);
        d.p.exported = Exported::default();
        step(&mut d, 3, false);
        *list.lock().unwrap() = big_specs(MAX_REMOTE_CONFIGS, "x");
        step(&mut d, 4, false);
        let reads = crate::prof::sim_io().reads;
        crate::daemon::sys::set_now_ms(None);
        crate::prof::set_sim_io(0, 0);
        assert!(cache_text().is_some_and(|t| t.contains("_testx")), "the changed list is on disk");
        (writes, reads, slow, longest)
    }

    /// `cargo test -p gleisdreieck perf_config_cache_writes -- --ignored --nocapture`: cache-file writes, reads and
    /// slow ticks of a simulated R1M session (gate G4-5), each write costing 0 or 25 ms and each read 0 or 5 ms.
    #[test]
    #[ignore = "perf report"]
    fn perf_config_cache_writes() {
        for (w, r) in [(0, 0), (25, 5)] {
            let (writes, reads, slow, longest) = simulate_cache_session(w, r);
            println!(
                "write {w:>2} ms, read {r} ms: cache writes first/commits/reopen/rebuild/changed {writes:?} (total {}), \
                 reads {reads}, ticks ≥ 25 ms {slow}, longest {longest} ms",
                writes.iter().sum::<u64>()
            );
        }
    }
}
