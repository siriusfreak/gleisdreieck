use super::*;

fn n(reason: FallbackReason, large: bool) -> Notice {
    fallback_notice(&reason, large).unwrap_or_else(|| panic!("no notice for {reason:?}"))
}

fn commands(n: &Notice) -> Vec<&str> {
    n.actions.iter().map(|a| a.command.as_str()).collect()
}

/// Every §7.4 text, verbatim.
#[test]
fn every_section_7_4_message() {
    let large = n(FallbackReason::NotInstalled, true);
    assert_eq!(large.title, "Large Bazel repository");
    assert_eq!(
        large.body,
        "This repository is too large for the in-IDE engine. Install gleisdreieck-daemon on the machine where the \
         project is located to index all targets."
    );
    assert_eq!(commands(&large), [cmd::INSTALL_HELP, cmd::OPEN_PERMISSIONS, cmd::KEEP_IN_IDE]);
    assert_eq!(large.actions[0].label, "Install instructions");
    assert_eq!(large.actions[2].label, "Keep in-IDE mode");
    for r in [FallbackReason::NoIpcGrant, FallbackReason::NoProcessGrant] {
        let g = n(r, true);
        assert_eq!(g.body, large.body);
        assert_eq!(g.actions[0].label, "Grant access", "primary action");
    }
    // Small repositories fall back silently.
    for r in [
        FallbackReason::NotInstalled,
        FallbackReason::NoIpcGrant,
        FallbackReason::NoProcessGrant,
        FallbackReason::Forced,
    ] {
        assert!(fallback_notice(&r, false).is_none());
    }
    let pin = n(FallbackReason::PinChanged, false);
    assert_eq!(pin.title, "gleisdreieck-daemon changed since you approved it");
    assert_eq!(pin.body, "Confirm it again in Settings › Plugins to keep using the daemon.");
    assert_eq!(pin.actions[0].label, "Grant access");
    let unpinned = n(FallbackReason::Unpinned, false);
    assert_eq!(unpinned.title, "gleisdreieck-daemon was installed after you allowed it");
    assert_eq!(
        unpinned.body,
        "Clear 'process:gleisdreieck-daemon' in Settings › Plugins and select it again. If the daemon is not on PATH, \
         choose its file there."
    );
    assert_eq!(
        (unpinned.actions[0].label.as_str(), commands(&unpinned)[0]),
        ("Open permissions", cmd::OPEN_PERMISSIONS)
    );
    let other = n(FallbackReason::OtherHost { host: "build-7".into() }, false);
    assert_eq!(
        other.body,
        "gleisdreieck-daemon for this workspace runs on build-7, which shares your home directory. Using the in-IDE \
         engine here. Set GLEISDREIECK_STATE_DIR to a local directory or use a local home to run a daemon on this \
         machine."
    );
    assert_eq!(other.actions[0].label, "Show daemon log");
    let running = n(FallbackReason::AlreadyRunning { state_dir: "/x/state".into() }, false);
    assert_eq!(
        running.body,
        "A gleisdreieck-daemon started with a different cache directory (/x/state) already serves this workspace. \
         Stop it (`gleisdreieck-daemon stop`) or start it the same way as the IDE."
    );
    assert_eq!(commands(&running), [cmd::LOG]);
    let long = n(FallbackReason::PathTooLong { limit: 54 }, false);
    assert_eq!(
        long.body,
        "Cannot use gleisdreieck-daemon: your home directory path is too long for a local socket (limit 54 \
         characters). Using the in-IDE engine."
    );
    let unsafe_dir = n(FallbackReason::UnsafeDir, false);
    assert_eq!(
        unsafe_dir.body,
        "~/.cache/gleisdreieck/run must be a private directory (owner only). Fix its permissions or delete it."
    );
    let crash = n(FallbackReason::CrashLoop, false);
    assert_eq!(crash.body, "gleisdreieck-daemon stopped unexpectedly 3 times. Using the in-IDE engine for now.");
    assert_eq!(commands(&crash), [cmd::LOG, cmd::CONNECT]);
    assert_eq!(crash.actions[1].label, "Retry");
    let newer_daemon = n(FallbackReason::Incompatible { daemon: "0.9".into(), side: UpdateSide::Daemon }, false);
    // 0.2.2: both versions, and the update actions.
    let pv = super::super::update::PLUGIN_VERSION;
    assert!(newer_daemon.body.starts_with(&format!("gleisdreieck-daemon 0.9 is older than the plugin {pv};")));
    let labels: Vec<&str> = newer_daemon.actions.iter().map(|a| a.label.as_str()).collect();
    assert_eq!(labels, ["Update now", "Always update automatically", "Not now"]);
    let newer_plugin = n(FallbackReason::Incompatible { daemon: "4.1".into(), side: UpdateSide::Plugin }, false);
    assert!(
        newer_plugin.body.starts_with(&format!(
            "gleisdreieck-daemon 4.1 is newer than the plugin {pv}: update the plugin in Settings"
        ))
    );
    let bazel = bazel_changed_notice("/opt/homebrew/bin/bazel");
    assert_eq!(bazel.body, "The daemon runs Bazel from /opt/homebrew/bin/bazel (changed since first use).");
    assert_eq!((bazel.actions[0].label.as_str(), commands(&bazel)[0]), ("Restart daemon", cmd::RESTART));
    let ac = analysis_cache_notice("--config=asan");
    assert_eq!(
        ac.body,
        "Your sync flags (--config=asan) differ from your build flags; each analysis discards Bazel's analysis cache."
    );
    assert_eq!(ac.actions[0].label, "Open settings");
    // Tooltip lines.
    assert_eq!(
        engine_line_daemon("3.0.0", 4242, 1_203_442, 57),
        "Engine: daemon 3.0.0 (pid 4242) · 1,203,442 targets · index gen 57"
    );
    assert_eq!(
        engine_line_fallback(&FallbackReason::NotInstalled),
        "Engine: in-IDE (small-repo mode) — gleisdreieck-daemon is not installed"
    );
}

#[test]
fn every_reason_has_a_key_and_a_text_and_actions_are_declared() {
    let reasons = [
        FallbackReason::Forced,
        FallbackReason::NoIpcGrant,
        FallbackReason::NotInstalled,
        FallbackReason::NoProcessGrant,
        FallbackReason::PinChanged,
        FallbackReason::Unpinned,
        FallbackReason::OtherHost { host: "h".into() },
        FallbackReason::AlreadyRunning { state_dir: "s".into() },
        FallbackReason::PathTooLong { limit: 54 },
        FallbackReason::UnsafeDir,
        FallbackReason::CrashLoop,
        FallbackReason::Incompatible { daemon: "1".into(), side: UpdateSide::Daemon },
        FallbackReason::NoWorkspace,
        FallbackReason::Windows,
        FallbackReason::Other("x".into()),
    ];
    let manifest: toml::Value =
        toml::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")).unwrap()).unwrap();
    let declared: Vec<&str> =
        manifest["contributes"]["commands"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    let mut keys = std::collections::BTreeSet::new();
    for r in &reasons {
        assert!(keys.insert(onboarding_key(r, false)), "{r:?}");
        assert!(!reason_text(r).is_empty());
        for large in [false, true] {
            if let Some(n) = fallback_notice(r, large) {
                assert!(n.actions.len() <= 3);
                for a in &n.actions {
                    assert!(declared.contains(&a.command.as_str()), "{} not declared", a.command);
                }
            }
        }
    }
    assert_eq!(onboarding_key(&FallbackReason::NotInstalled, true), "daemon.not_installed.large");
    for c in [
        cmd::CONNECT,
        cmd::RESTART,
        cmd::STOP,
        cmd::STATUS,
        cmd::LOG,
        cmd::ENABLE_ANALYSIS,
        cmd::INDEX_REBUILD,
        cmd::SUGGEST_SCOPE,
    ] {
        assert!(declared.contains(&c), "{c}");
    }
    assert_eq!(thousands(0), "0");
    assert_eq!(thousands(999), "999");
    assert_eq!(thousands(1000), "1,000");
    assert_eq!(thousands(5_000_000), "5,000,000");
}
