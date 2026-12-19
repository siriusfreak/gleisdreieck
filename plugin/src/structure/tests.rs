//! `project-structure.set` against the MockHost: the grant, the hand-over file, de-duplication, clearing, and the
//! retry without module JDKs.

use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, plugin};
use gd_engine::gd_model_writers::project_structure::{Dependency, Library, Module};
use openidea_plugin::mock::MockHost;

fn caps(extra: &[&'static str]) -> Vec<&'static str> {
    let mut c = ALL_CAPS.to_vec();
    c.extend_from_slice(extra);
    c
}

fn sample() -> Contribution {
    Contribution {
        version: ps::VERSION,
        source_roots: vec!["java/app".into(), ".bazelbsp/gensrc/jvm/1".into()],
        test_roots: vec!["javatests/app".into()],
        excluded: vec!["bazel-bin".into(), "bazel-out".into()],
        libraries: vec![Library {
            name: "@maven//:guava".into(),
            classes: vec!["/ob/guava.jar".into()],
            sources: vec!["/ob/guava-sources.jar".into()],
            scope: "compile".into(),
        }],
        modules: vec![Module {
            path: ".".into(),
            world: "maven".into(),
            jdk: Some("/ob/external/remotejdk21".into()),
            language_level: Some("21".into()),
            dependencies: vec![Dependency {
                kind: "library".into(),
                target: "@maven//:guava".into(),
                scope: "compile".into(),
            }],
        }],
        ..Contribution::default()
    }
}

fn file() -> String {
    gd_core::paths::join(ROOT, ps::FILE)
}

#[test]
fn applied_with_the_grant_once_per_text_and_cleared_when_the_file_goes() {
    forget(ROOT);
    let c = caps(&[CAP]);
    let h = MockHost::install().with_capabilities(&c);
    let p = plugin(&c);
    assert_eq!(apply(&p, ROOT), Outcome::NoModel);
    assert_eq!(h.project_structure(), None);
    h.add_file(&file(), &sample().to_json());
    let out = apply(&p, ROOT);
    assert_eq!(out, Outcome::Applied { roots: 3, excluded: 2, libraries: 1, modules: 1, jdk: true });
    let sent = h.project_structure().expect("sent");
    assert_eq!(sent, to_sdk(&sample()));
    assert_eq!(sent.libraries[0].sources, ["/ob/guava-sources.jar"]);
    assert_eq!(sent.modules[0].dependencies[0].kind, "library");
    // The same text again: not sent (the host would not re-apply it either).
    assert_eq!(apply(&p, ROOT), Outcome::Unchanged);
    // A changed model is sent.
    let mut changed = sample();
    changed.excluded.push("experimental".into());
    h.add_file(&file(), &changed.to_json());
    assert!(matches!(apply(&p, ROOT), Outcome::Applied { excluded: 3, .. }));
    assert_eq!(h.project_structure().map(|s| s.excluded.len()), Some(3));
    assert_eq!(
        last(ROOT).map(|o| o.line()).as_deref(),
        Some("project structure: applied (3 roots, 3 excluded, 1 libraries, 1 modules)")
    );
    // The file goes away (files no longer written): what was applied is cleared (a host without the file).
    let h = MockHost::install().with_capabilities(&c);
    h.add_file("/project/MODULE.bazel", "module(name = \"x\")\n");
    assert_eq!(apply(&p, ROOT), Outcome::Cleared);
    assert_eq!(h.project_structure(), None);
    assert_eq!(apply(&p, ROOT), Outcome::NoModel);
}

#[test]
fn nothing_is_sent_without_the_grant() {
    forget(ROOT);
    let h = MockHost::install().with_capabilities(ALL_CAPS);
    h.add_file(&file(), &sample().to_json());
    let p = plugin(ALL_CAPS);
    assert_eq!(apply(&p, ROOT), Outcome::NotGranted);
    assert_eq!(h.project_structure(), None);
    assert!(Outcome::NotGranted.line().contains("no project.structure grant"));
}

#[test]
fn an_unreadable_file_is_not_sent() {
    forget(ROOT);
    let c = caps(&[CAP]);
    let h = MockHost::install().with_capabilities(&c);
    h.add_file(&file(), "{\"version\": 99}");
    let p = plugin(&c);
    assert!(matches!(apply(&p, ROOT), Outcome::Failed(_)));
    assert_eq!(h.project_structure(), None);
}

#[test]
fn an_unlisted_jdk_is_retried_without_module_jdks() {
    let _h = MockHost::install().with_capabilities(&caps(&[CAP]));
    let mut calls: Vec<ProjectStructure> = Vec::new();
    let mut refused = false;
    let out = send(&sample(), &mut refused, |s| {
        calls.push(s.clone());
        if s.modules.iter().any(|m| m.jdk.is_some()) {
            Err(Error::Invalid("module \".\": \"/ob/external/remotejdk21\" is not a JDK the IDE lists".into()))
        } else {
            Ok(())
        }
    })
    .unwrap();
    assert_eq!(out, Outcome::Applied { roots: 3, excluded: 2, libraries: 1, modules: 1, jdk: false });
    assert_eq!(calls.len(), 2);
    assert!(refused);
    assert_eq!(calls[1].modules[0].jdk, None);
    assert_eq!(calls[1].modules[0].language_level.as_deref(), Some("21"), "the level stays");
    // Any other refusal is not retried.
    let mut n = 0;
    let err = send(&sample(), &mut refused, |_| {
        n += 1;
        Err(Error::Invalid("two libraries are named \"x\"".into()))
    });
    assert!(err.is_err());
    assert_eq!(n, 1);
}

fn jdk(path: &str, version: Option<&str>, active: bool) -> SdkInfo {
    SdkInfo {
        kind: "jdk".into(),
        name: format!("jdk {}", version.unwrap_or("?")),
        path: format!("{path}/bin/java"),
        version: version.map(str::to_string),
        source: "user".into(),
        home: Some(path.into()),
        active,
    }
}

/// The user's log: `remotejdk25_macos_aarch64 is not a JDK the IDE lists` on every sync. With `build.read` a listed JDK
/// of the same major version replaces it (the active one first); without a match the module JDK is left out.
#[test]
fn an_unlisted_toolchain_jdk_becomes_a_listed_one_of_the_same_version() {
    let mut c = sample();
    c.modules[0].jdk = Some("/ob/external/rules_java++toolchains+remotejdk25_macos_aarch64".into());
    let listed = [
        jdk("/Library/Java/JavaVirtualMachines/zulu-21.jdk/Contents/Home", Some("21.0.5"), true),
        jdk("/Library/Java/JavaVirtualMachines/temurin-25.jdk/Contents/Home", Some("25.0.1"), false),
        jdk("/Users/u/.sdkman/candidates/java/25.0.1-oracle", Some("25.0.1"), true),
    ];
    let chosen = choose_jdks(&c, &listed);
    assert_eq!(chosen.modules[0].jdk.as_deref(), Some("/Users/u/.sdkman/candidates/java/25.0.1-oracle"));
    // A listed toolchain home stays.
    let mut c2 = sample();
    c2.modules[0].jdk = Some(listed[1].home.clone().unwrap());
    assert_eq!(choose_jdks(&c2, &listed).modules[0].jdk, c2.modules[0].jdk);
    // No JDK of that version: left to the IDE; the level stays.
    let out = choose_jdks(&c, &listed[..1]);
    assert_eq!(out.modules[0].jdk, None);
    assert_eq!(out.modules[0].language_level.as_deref(), Some("21"));
    // `local_jdk` has no version in its name: the module's language level decides.
    c.modules[0].jdk = Some("/ob/external/local_jdk".into());
    assert_eq!(
        choose_jdks(&c, &listed).modules[0].jdk.as_deref(),
        Some("/Library/Java/JavaVirtualMachines/zulu-21.jdk/Contents/Home")
    );
    assert_eq!(major_of("1.8.0_392"), Some(8));
    assert_eq!(major_of("openjdk 17.0.2"), Some(17));
    assert_eq!(toolchain_major("/x/remote_jdk17_linux"), Some(17));
}

/// Through the host: with `build.read` the contribution is accepted at once with a listed JDK; without it the refusal
/// is retried once and later syncs of the session leave module JDKs out at once (one log line, not one per sync).
#[test]
fn the_module_jdk_is_settled_once_per_session() {
    forget(ROOT);
    let c = caps(&[CAP, SDKS_CAP]);
    let h = MockHost::install().with_capabilities(&c);
    h.set_sdks(vec![jdk("/jdks/temurin-21", Some("21.0.5"), false)]);
    h.add_file(&file(), &sample().to_json());
    let out = apply(&plugin(&c), ROOT);
    assert!(matches!(out, Outcome::Applied { jdk: true, .. }), "{out:?}");
    assert_eq!(h.project_structure().unwrap().modules[0].jdk.as_deref(), Some("/jdks/temurin-21"));

    forget(ROOT);
    let h = MockHost::install().with_capabilities(&caps(&[CAP]));
    let mut sent: Vec<Option<String>> = Vec::new();
    let mut host_set = |s: &ProjectStructure| {
        sent.push(s.modules[0].jdk.clone());
        if s.modules[0].jdk.is_some() {
            Err(Error::Invalid("\"/x\" is not a JDK the IDE lists".into()))
        } else {
            Ok(())
        }
    };
    let out = send_for(ROOT, &sample(), None, &mut host_set).unwrap();
    assert!(matches!(out, Outcome::Applied { jdk: false, .. }), "{out:?}");
    let out = send_for(ROOT, &sample(), None, &mut host_set).unwrap();
    assert!(matches!(out, Outcome::Applied { jdk: false, .. }), "{out:?}");
    assert_eq!(sent.len(), 3, "the second sync sends without the JDK at once: {sent:?}");
    let logs = h.logs().iter().filter(|(_, l)| l.contains("without module JDKs")).count();
    assert_eq!(logs, 1, "logged once");
}
