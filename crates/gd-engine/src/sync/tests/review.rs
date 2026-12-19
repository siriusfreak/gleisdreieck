//! Regression tests of the engine-sync review findings: S4 skip after a partial query, local repositories visible
//! from the root module, the session mapping after S8a, the cached aspect after MODULE changes, a query-only base of a
//! partial sync, an unreadable previous snapshot, model options, library jars of analysis-only syncs, the onboarding
//! `.gitignore` action.

use super::*;
use crate::fake::{FAKE_EXEC_ROOT, FAKE_OUTPUT_BASE};
use crate::{Request, SyncStatus, UiAction};
use gd_sync::snapshot::{Outcome, ShardReader, SyncSnapshot};

fn committed_snapshot(io: &FakeIo) -> SyncSnapshot {
    let meta = stored_meta(io, ROOT).unwrap();
    let mut r = ShardReader::new();
    for n in 0..meta.snapshot_shards {
        r.feed(io.data_file(&meta.snap_name(n)).unwrap()).unwrap();
    }
    r.finish().unwrap()
}

/// `07-query.json` reduced to the lines matching `keep`.
fn query_with(keep: impl Fn(&str) -> bool) -> Transcript {
    let mut q = transcript("07-query.json");
    for c in &mut q.chunks {
        c.stdout = c.stdout.lines().filter(|l| keep(l)).map(|l| format!("{l}\n")).collect();
    }
    q
}

/// Finding: a query-only partial sync recorded its query as "the last quick sync", so a full sync within 60 s
/// skipped S4 and dropped every target the partial patterns did not cover.
#[test]
fn partial_query_does_not_skip_the_next_full_query() {
    let mut io = io_with(&["01-info.json", "07-query.json"]);
    io.revoke("project.write");
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    run(&mut io, &mut e, ROOT);
    let n = e.project(ROOT).unwrap().index.targets.len();
    assert!(n > 2 && e.project(ROOT).unwrap().index.get("//lib:upper").is_some());

    // The full sync's own query is older than 60 s; the partial query is not.
    io.advance(70_000);
    io.push_transcript(query_with(|l| l.contains("\"@@//lib:words\"")));
    let req = Request::SyncPatterns { patterns: vec!["//lib:words".into()], build: false };
    e.submit(&mut io, ROOT, &s, req).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::PartialSync, true)], "{}", outputs(&effects));

    io.advance(5_000);
    io.push_transcript(transcript("01-info.json"));
    io.push_transcript(transcript("07-query.json"));
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    assert!(!outputs(&effects).contains("S4 skipped"), "{}", outputs(&effects));
    assert_eq!(spawn_summary(&io).last().unwrap(), "query --query_file");
    let idx = &e.project(ROOT).unwrap().index;
    assert_eq!(idx.targets.len(), n);
    assert!(idx.get("//lib:upper").is_some());
}

/// The recorded quick → full sequence still skips S4 (same expression, < 60 s).
#[test]
fn quick_sync_query_still_skips_s4() {
    let mut io = io_with(&["01-info.json", "07-query.json"]);
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::QuickSync).unwrap();
    run(&mut io, &mut e, ROOT);
    for t in ["02-build.json", "04-mod.json", "06-build.json", "09-mod.json"] {
        io.push_transcript(transcript(t));
    }
    io.advance(2_000);
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    assert!(outputs(&effects).contains("S4 skipped"));
}

/// Infos of ws-minimal plus `@@mylib+//:lib` (a `local_path_override` module at `third_party/mylib`).
fn infos_with_mylib() -> Vec<(String, String)> {
    let mut infos = recorded_infos();
    let dep_info = r#"{"key":{"label":"@@mylib+//:lib"},"kind":"java_library","srcs":[{"relative_path":"Lib.java","is_source":true,"root_path":"external/mylib+"}]}"#;
    let dep_abs = format!("{FAKE_EXEC_ROOT}/bazel-out/k8/bin/external/mylib+/lib.intellij-info.txt");
    infos.push((dep_abs, dep_info.to_string()));
    infos
}

const SHOW_MYLIB: &str = "## @@mylib+:\nlocal_repository(\n  name = \"mylib+\",\n  path = \"third_party/mylib\",\n)\n";

/// A full sync of ws-minimal where `mylib` is a direct `bazel_dep` (visible from the root module).
fn synced_with_root_visible_mylib(io: &mut FakeIo) -> Engine {
    let mut dump = transcript("04-mod.json");
    for c in &mut dump.chunks {
        c.stdout = c.stdout.replace(r#"{"":"","#, r#"{"":"","mylib":"mylib+","#);
    }
    assert!(dump.chunks.iter().any(|c| c.stdout.contains("mylib+")));
    for t in ["01-info.json", "02-build.json", "07-query.json"] {
        io.push_transcript(transcript(t));
    }
    io.push_transcript(dump);
    let infos = infos_with_mylib();
    let abs: Vec<String> = infos.iter().map(|(a, _)| io.substitute(a)).collect();
    let abs_ref: Vec<&str> = abs.iter().map(String::as_str).collect();
    let bep = mini_bep(&["//lib:upper", "@@mylib+//:lib"], &abs_ref, &[], (0, "SUCCESS"));
    io.push_transcript(build_transcript("", 0, &bep, &infos));
    io.push_transcript(Transcript::simple(&["mod", "show_repo"], SHOW_MYLIB, "", 0));
    let mut e = Engine::new();
    e.submit(io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    e
}

/// Finding: a `local_path_override` module visible from the root module got a `canonical_to_path` entry from S5, so
/// S8a never asked `mod show_repo` about it and its sources stayed unresolved.
#[test]
fn root_visible_local_module_is_discovered() {
    let mut io = io_with(&[]);
    let e = synced_with_root_visible_mylib(&mut io);
    let show_args = &io.spawned().last().unwrap().args;
    assert_eq!(show_args, &vec!["mod".to_string(), "show_repo".into(), "@@mylib+".into()]);
    let p = e.project(ROOT).unwrap();
    assert!(p.repo_mapping.local_repos.contains("mylib+"));
    assert_eq!(p.repo_mapping.canonical_to_path["mylib+"], format!("{ROOT}/third_party/mylib"));
    assert_eq!(p.index.get("@@mylib+//:lib").unwrap().srcs, vec!["third_party/mylib/Lib.java"]);
    assert_clean(&io);
}

/// Finding: the session cached the mapping from before S8a, so every partial sync asked `show_repo` again and lost
/// the local repositories the full sync had found.
#[test]
fn partial_sync_keeps_local_repositories_of_the_full_sync() {
    let mut io = io_with(&[]);
    let mut e = synced_with_root_visible_mylib(&mut io);
    let n = io.spawned().len();
    let infos: Vec<(String, String)> =
        infos_with_mylib().into_iter().filter(|(a, _)| a.contains("/bin/lib/") || a.contains("mylib+")).collect();
    let abs: Vec<String> = infos.iter().map(|(a, _)| io.substitute(a)).collect();
    let abs_ref: Vec<&str> = abs.iter().map(String::as_str).collect();
    let bep = mini_bep(&["//lib:upper", "@@mylib+//:lib"], &abs_ref, &[], (0, "SUCCESS"));
    io.push_transcript(build_transcript("", 0, &bep, &infos));
    io.advance(1_000);
    let req = Request::SyncPatterns { patterns: vec!["//lib/...".into()], build: false };
    e.submit(&mut io, ROOT, &settings(), req).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::PartialSync, true)], "{}", outputs(&effects));
    assert_eq!(spawn_summary(&io)[n..], ["build --tool_tag".to_string()], "no S5, no S8a show_repo");
    assert!(!outputs(&effects).contains("local repositories discovered"));
    let p = e.project(ROOT).unwrap();
    assert!(p.repo_mapping.local_repos.contains("mylib+"));
    assert_eq!(p.index.get("@@mylib+//:lib").unwrap().srcs, vec!["third_party/mylib/Lib.java"]);
}

/// Finding: partial syncs reused the cached aspect configuration and mapping after MODULE.bazel changed (§4.2.4
/// "unless MODULE/WORKSPACE changed"): S5 runs again then.
#[test]
fn partial_sync_after_module_change_resolves_repositories_again() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    run(&mut io, &mut e, ROOT);
    let partial_build = || {
        let infos: Vec<(String, String)> =
            recorded_infos().into_iter().filter(|(a, _)| a.contains("/bin/lib/")).collect();
        (infos, "//lib:upper")
    };
    let push_build = |io: &mut FakeIo| {
        let (infos, root) = partial_build();
        let abs: Vec<String> = infos.iter().map(|(a, _)| io.substitute(a)).collect();
        let abs_ref: Vec<&str> = abs.iter().map(String::as_str).collect();
        io.push_transcript(build_transcript("", 0, &mini_bep(&[root], &abs_ref, &[], (0, "SUCCESS")), &infos));
    };
    let req = || Request::SyncPatterns { patterns: vec!["//lib/...".into()], build: false };

    // Unchanged: only the build runs.
    let n = io.spawned().len();
    push_build(&mut io);
    io.advance(1_000);
    e.submit(&mut io, ROOT, &s, req()).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::PartialSync, true)], "{}", outputs(&effects));
    assert_eq!(spawn_summary(&io)[n..], ["build --tool_tag".to_string()]);

    // MODULE.bazel changed: S5 again before the build.
    let module = io.project_file(ROOT, "MODULE.bazel").unwrap().to_string();
    io.add_project_file(
        ROOT,
        "MODULE.bazel",
        &format!("{module}\nbazel_dep(name = \"rules_kotlin\", version = \"2.1.0\")\n"),
    );
    let n = io.spawned().len();
    io.push_transcript(transcript("04-mod.json"));
    io.push_transcript(Transcript::simple(&["mod", "show_repo", "@rules_kotlin"], "", "", 0));
    push_build(&mut io);
    io.advance(1_000);
    e.submit(&mut io, ROOT, &s, req()).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::PartialSync, true)], "{}", outputs(&effects));
    assert!(outputs(&effects).contains("MODULE.bazel, WORKSPACE, the Bazel version"));
    assert_eq!(
        spawn_summary(&io)[n..],
        ["mod dump_repo_mapping".to_string(), "mod show_repo".into(), "build --tool_tag".into()]
    );

    // The new configuration is cached again: the next partial sync only builds.
    let n = io.spawned().len();
    push_build(&mut io);
    io.advance(1_000);
    e.submit(&mut io, ROOT, &s, req()).unwrap();
    run(&mut io, &mut e, ROOT);
    assert_eq!(spawn_summary(&io)[n..], ["build --tool_tag".to_string()]);
}

/// Finding: after a query-only full sync, an aspect-capable partial sync kept the QueryOnly outcome (no S10, "synced
/// (query only)"). It now runs as a full sync.
#[test]
fn partial_sync_after_query_only_runs_a_full_sync() {
    let mut io = io_with(&["01-info.json", "07-query.json"]);
    io.revoke(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    run(&mut io, &mut e, ROOT);
    assert_eq!(stored_meta(&io, ROOT).unwrap().outcome, Some(Outcome::QueryOnly));

    io.grant(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    io.advance(120_000);
    for t in ["01-info.json", "02-build.json", "07-query.json", "04-mod.json", "06-build.json"] {
        io.push_transcript(transcript(t));
    }
    io.push_transcript(transcript("09-mod.json"));
    let req = Request::SyncPatterns { patterns: vec!["//lib/...".into()], build: false };
    e.submit(&mut io, ROOT, &s, req).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    assert!(outputs(&effects).contains("the previous sync was query-only: running a full sync instead"));
    assert_eq!(io.data_file(&names::targets(&h())), Some("//...\n"), "the project view's patterns");
    let meta = stored_meta(&io, ROOT).unwrap();
    assert_eq!(meta.outcome, Some(Outcome::Complete));
    let snap = committed_snapshot(&io);
    assert_eq!(snap.scope, gd_sync::scope::SyncScope::Full { build: false });
    assert!(snap.summaries.iter().any(|s| s.label.starts_with("//tests:")));
    assert_eq!(last_status(&effects).0, "Bazel: synced");
    assert!(matches!(e.project(ROOT).unwrap().status, SyncStatus::Synced { partial: false, .. }));
}

/// Finding: a partial sync whose claimed previous snapshot was unreadable committed the partial result alone (and
/// rewrote the language-server files from it). It now runs a full sync instead.
#[test]
fn unreadable_previous_snapshot_turns_a_partial_sync_into_a_full_one() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    run(&mut io, &mut e, ROOT);
    let n_before = committed_snapshot(&io).summaries.len();
    let meta = stored_meta(&io, ROOT).unwrap();
    io.put_data_file(&meta.snap_name(meta.snapshot_shards - 1), "{ torn");

    let infos: Vec<(String, String)> = recorded_infos().into_iter().filter(|(a, _)| a.contains("/bin/lib/")).collect();
    let abs: Vec<String> = infos.iter().map(|(a, _)| io.substitute(a)).collect();
    let abs_ref: Vec<&str> = abs.iter().map(String::as_str).collect();
    io.push_transcript(build_transcript("", 0, &mini_bep(&["//lib:upper"], &abs_ref, &[], (0, "SUCCESS")), &infos));
    io.advance(120_000);
    for t in ["01-info.json", "07-query.json", "04-mod.json", "06-build.json"] {
        io.push_transcript(transcript(t));
    }
    let req = Request::SyncPatterns { patterns: vec!["//lib/...".into()], build: false };
    e.submit(&mut io, ROOT, &s, req).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    assert!(outputs(&effects).contains("previous snapshot unreadable"), "{}", outputs(&effects));
    let snap = committed_snapshot(&io);
    assert_eq!(snap.summaries.len(), n_before, "the whole project, not only //lib");
    assert_eq!(snap.scope, gd_sync::scope::SyncScope::Full { build: false });
    assert_eq!(io.data_file(&names::targets(&h())), Some("//...\n"));
}

/// A Java library depending on an external jar (`@@maven//:guava`), with the real model.
fn java_infos() -> Vec<(String, String)> {
    let bin = format!("{FAKE_EXEC_ROOT}/bazel-out/k8-fastbuild/bin");
    let lib = r#"{"key":{"label":"@@//lib:j"},"kind":"java_library","build_file_artifact_location":{"relative_path":"lib/BUILD.bazel","is_source":true},"srcs":[{"relative_path":"lib/J.java","is_source":true}],"deps":[{"target":{"label":"@@maven//:guava"}}],"java_common":{"jars":[],"generated_jars":[],"javac_opts":[],"jvm_target":true}}"#;
    let jar = |name: &str| {
        format!(
            r#"{{"is_external":true,"is_source":false,"relative_path":"external/maven/{name}","root_path":"bazel-out/k8-fastbuild/bin"}}"#
        )
    };
    let guava = format!(
        r#"{{"key":{{"label":"@@maven//:guava"}},"kind":"jvm_import","java_common":{{"jars":[{{"binary_jars":[{}],"interface_jars":[{}],"source_jars":[]}}],"generated_jars":[],"javac_opts":[],"jvm_target":true}}}}"#,
        // not rules_jvm_external's `processed_`/`header_` names, which the model replaces by the downloaded jar
        jar("libguava.jar"),
        jar("libguava-hjar.jar")
    );
    vec![
        (format!("{bin}/lib/j.intellij-info.txt"), lib.to_string()),
        (format!("{bin}/external/maven/guava.intellij-info.txt"), guava),
    ]
}

fn java_sync(io: &mut FakeIo, e: &mut Engine, build: bool, fresh: bool) -> Vec<Effect> {
    if fresh {
        for t in ["01-info.json", "02-build.json", "07-query.json", "04-mod.json"] {
            io.push_transcript(transcript(t));
        }
    } else {
        io.advance(120_000);
        for t in ["01-info.json", "07-query.json", "04-mod.json"] {
            io.push_transcript(transcript(t));
        }
    }
    let infos = java_infos();
    let abs: Vec<String> = infos.iter().map(|(a, _)| io.substitute(a)).collect();
    let abs_ref: Vec<&str> = abs.iter().map(String::as_str).collect();
    io.push_transcript(build_transcript("", 0, &mini_bep(&["//lib:j"], &abs_ref, &[], (0, "SUCCESS")), &infos));
    // S8a asks about @@maven at every full sync (HG `extendRepoMapping` after `calculateRepoMapping`).
    io.push_transcript(Transcript::simple(&["mod", "show_repo"], "", "", 0));
    e.submit(io, ROOT, &settings(), Request::Sync { build }).unwrap();
    let effects = run(io, e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    effects
}

fn library_jars(io: &FakeIo) -> Vec<String> {
    let snap = committed_snapshot(io);
    snap.model.java.map(|j| j.libraries.into_iter().map(|l| l.class_jar).collect()).unwrap_or_default()
}

/// Findings: the model was always built with default options (no class jars after Build and Sync), and nothing told
/// the user that an analysis-only sync leaves the library jars unbuilt (U-12). Also: the onboarding offered the
/// `.gitignore` action only when `.bazelbsp` was not ignored, although `.classpath` had just been generated.
#[test]
fn library_jars_follow_build_and_sync() {
    let mut io = io_with(&[]);
    io.revoke(crate::sync::FAKE_MODEL_CAPABILITY);
    let mut e = Engine::new();
    let effects = java_sync(&mut io, &mut e, false, true);
    let jars = library_jars(&io);
    assert!(jars.iter().any(|j| j.ends_with("/libguava-hjar.jar")), "interface jar: {jars:?}");
    let notes: Vec<&Effect> = effects
        .iter()
        .filter(|e| matches!(e, Effect::Notify { title, .. } if title == "Run Build and Sync to resolve libraries"))
        .collect();
    assert_eq!(notes.len(), 1, "{:?}", notifications(&effects));
    let Effect::Notify { actions, .. } = notes[0] else { unreachable!() };
    assert_eq!(actions, &vec![UiAction::new("Build and Sync", "sync-build")]);
    // The first-sync notification follows S10: `.classpath` was written and is not ignored yet.
    assert!(stored_meta(&io, ROOT).unwrap().written.contains_key(".classpath"));
    let first = effects
        .iter()
        .find_map(|e| match e {
            Effect::Notify { title, actions, .. } if title.starts_with("Bazel sync finished") => Some(actions.clone()),
            _ => None,
        })
        .unwrap();
    assert!(first.iter().any(|a| a.command == "gitignore-add"), "{first:?}");

    // Build and Sync: class jars, no hint.
    let effects = java_sync(&mut io, &mut e, true, false);
    let jars = library_jars(&io);
    assert!(jars.iter().any(|j| j.ends_with("/libguava.jar")), "class jar: {jars:?}");
    assert!(!notifications(&effects).iter().any(|n| n.contains("Build and Sync")));
}

/// With every generated file already ignored the onboarding does not offer the `.gitignore` action.
#[test]
fn gitignore_action_not_offered_when_everything_is_ignored() {
    let mut io = io_with(&[]);
    io.add_project_file(ROOT, ".gitignore", "/.bazelbsp/\n/bazel-ide-out/\n");
    io.revoke(crate::sync::FAKE_MODEL_CAPABILITY);
    let mut e = Engine::new();
    let effects = java_sync(&mut io, &mut e, false, true);
    let first = effects
        .iter()
        .find_map(|e| match e {
            Effect::Notify { title, actions, .. } if title.starts_with("Bazel sync finished") => Some(actions.clone()),
            _ => None,
        })
        .unwrap();
    assert!(!first.iter().any(|a| a.command == "gitignore-add"), "{first:?}");
    assert!(
        stored_meta(&io, ROOT).unwrap().onboarding.get(crate::sync::commit::FLAG_FIRST_SYNC).copied() == Some(true)
    );
}

/// The model options reach the model: "Build and Sync" and the package prefix (fake model echo).
#[test]
fn model_options_reach_the_model() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: true }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    let w = committed_snapshot(&io).model.warnings;
    assert!(w.contains(&"options: built=true package_prefix=\"\"".to_string()), "{w:?}");
}

/// 0.2.2: with `libraryJars = auto` (the default) a plain sync builds the compile jars of the library targets whose
/// jars do not exist (the companion aspect's `gd-compile-jars` group, exactly those labels), rewrites the files, and
/// never asks for "Build and Sync".
#[test]
fn a_plain_sync_builds_the_missing_library_jars() {
    let mut io = io_with(&[]);
    io.revoke(crate::sync::FAKE_MODEL_CAPABILITY);
    let mut e = Engine::new();
    for t in ["01-info.json", "02-build.json", "07-query.json", "04-mod.json"] {
        io.push_transcript(transcript(t));
    }
    let infos = java_infos();
    let abs: Vec<String> = infos.iter().map(|(a, _)| io.substitute(a)).collect();
    let abs_ref: Vec<&str> = abs.iter().map(String::as_str).collect();
    io.push_transcript(build_transcript("", 0, &mini_bep(&["//lib:j"], &abs_ref, &[], (0, "SUCCESS")), &infos));
    io.push_transcript(Transcript::simple(&["mod", "show_repo"], "", "", 0));
    io.push_transcript(Transcript::simple(&["build"], "", "", 0));
    let s = Settings { library_jars: "auto".into(), ..settings() };
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = io.run_until_idle(&mut e, ROOT, &s, 2_000);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    let builds: Vec<String> =
        io.spawned().iter().map(|r| r.args.join(" ")).filter(|a| a.contains("gd-compile-jars")).collect();
    assert_eq!(builds.len(), 1, "{}", outputs(&effects));
    assert!(builds[0].contains("gd_gensrc.bzl%gd_gensrc_aspect"), "{}", builds[0]);
    assert!(io.project_file(ROOT, ".bazelbsp/gd/gd_gensrc.bzl").is_some(), "the companion aspect is written");
    assert!(outputs(&effects).contains("library jars:"), "{}", outputs(&effects));
    assert!(!notifications(&effects).iter().any(|n| n.contains("Build and Sync")));
}
