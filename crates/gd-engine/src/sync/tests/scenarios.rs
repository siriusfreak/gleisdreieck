//! Failure and edge scenarios: exit 1 with infos, fatal failures, cancel, lock wait, recovery, unsupported versions,
//! project below the workspace root, project-view problems, `.bazelignore`, exit codes of §4.10.

use super::*;
use crate::{Exit, Level, Request, SyncStatus};
use gd_sync::snapshot::Outcome;

/// Runs a first full sync of ws-minimal to completion and returns the engine.
fn synced(io: &mut FakeIo) -> Engine {
    let mut e = Engine::new();
    e.submit(io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    e
}

/// Queues the transcripts of a second full sync in the same session (info, query, mod dump, mod graph) + `build`.
fn second_sync(io: &mut FakeIo, build: Transcript) {
    io.advance(120_000);
    io.push_transcript(transcript("01-info.json"));
    io.push_transcript(transcript("07-query.json"));
    io.push_transcript(transcript("04-mod.json"));
    io.push_transcript(transcript("05-mod.json"));
    io.push_transcript(build);
}

const FAILED_ACTION: &str = r#"{"id":{"actionCompleted":{"primaryOutput":"bazel-out/k8/bin/broken/out.txt","label":"//broken:fails"}},"action":{"success":false,"exitCode":1,"stderr":{"name":"stderr","uri":"file:///fake/output_base/execroot/_main/bazel-out/_tmp/actions/stderr-1"},"type":"Genrule"}}"#;

/// Acceptance: exit 1 with info files → `Partial{errors}`, warnings on BUILD files, "synced with N errors".
#[test]
fn exit_1_with_infos_is_partial() {
    let infos = recorded_infos();
    let mut io = full_sync_io(Transcript::simple(&["never"], "", "", 0));
    let abs: Vec<String> = infos.iter().map(|(a, _)| io.substitute(a)).collect();
    let abs_ref: Vec<&str> = abs.iter().map(String::as_str).collect();
    let bep =
        mini_bep(&["//lib:upper", "//broken:fails"], &abs_ref, &[FAILED_ACTION.to_string()], (1, "BUILD_FAILURE"));
    let stderr = "ERROR: $WORKSPACE/broken/BUILD.bazel:1:8: Executing genrule //broken:fails failed: (Exit 1)\n";
    io.push_transcript(build_transcript(stderr, 1, &bep, &infos));
    io.add_external_file(
        "/fake/output_base/execroot/_main/bazel-out/_tmp/actions/stderr-1",
        "broken/input.txt:1:1: error: cannot use this input\n",
    );
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    gd_core::golden::assert_golden("tests/golden/sync_partial_exit1.jsonl", &jsonl(&effects));
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)]);
    let meta = stored_meta(&io, ROOT).unwrap();
    assert_eq!(meta.outcome, Some(Outcome::Partial { errors: 1 }));
    assert_eq!(last_status(&effects).0, "Bazel: synced with 1 error");
    assert!(notifications(&effects).contains(&"Bazel sync finished with 1 error".to_string()));
    let diags = sync_diags(&effects).unwrap();
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].0, format!("{ROOT}/broken/input.txt"));
    let Effect::Diagnostics { files, replace, .. } =
        effects.iter().rev().find(|e| matches!(e, Effect::Diagnostics { .. })).unwrap()
    else {
        unreachable!()
    };
    assert!(*replace);
    assert_eq!(files[0].diags[0].severity, gd_core::Severity::Warning, "sync demotes errors");
    assert!(matches!(e.project(ROOT).unwrap().status, SyncStatus::Synced { partial: true, .. }));
}

/// Acceptance: a fatal failure keeps the previous snapshot (meta and shards untouched), status "sync failed".
#[test]
fn fatal_failure_keeps_previous_snapshot() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = synced(&mut io);
    let h = h();
    let meta = stored_meta(&io, ROOT).unwrap();
    let shards: Vec<String> =
        (0..meta.snapshot_shards).map(|n| io.data_file(&names::snap(&h, n)).unwrap().to_string()).collect();
    second_sync(
        &mut io,
        Transcript::simple(&["build", "--tool_tag="], "", "FATAL: bazel crashed due to an internal error\n", 37),
    );
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    gd_core::golden::assert_golden("tests/golden/sync_fatal.jsonl", &jsonl(&effects));
    assert_eq!(finished(&effects), vec![(JobKind::Sync, false)]);
    assert_eq!(notifications(&effects), vec!["Bazel sync failed"]);
    assert_eq!(last_status(&effects).0, "Bazel: sync failed");
    assert!(last_status(&effects).1.contains("bazel crashed due to an internal error"), "{:?}", last_status(&effects));
    let after = stored_meta(&io, ROOT).unwrap();
    assert_eq!(after.last_sync_ms, meta.last_sync_ms);
    assert_eq!(after.snapshot_shards, meta.snapshot_shards);
    assert!(after.job_in_progress.is_none());
    for (n, s) in shards.iter().enumerate() {
        assert_eq!(io.data_file(&names::snap(&h, n as u32)).unwrap(), s);
    }
    assert!(matches!(e.project(ROOT).unwrap().status, SyncStatus::Failed(_)));
    // The previous targets are still there.
    assert!(e.project(ROOT).unwrap().index.get("//lib:upper").is_some());
    assert_clean(&io);
}

/// Exit 1 without any info file: like a fatal failure.
#[test]
fn exit_1_without_infos_fails() {
    let bep = mini_bep(&[], &[], &[], (1, "BUILD_FAILURE"));
    let mut io = full_sync_io(build_transcript("ERROR: no such target '//x:y'\n", 1, &bep, &[]));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, false)]);
    assert!(stored_meta(&io, ROOT).unwrap().last_sync_ms.is_none());
    assert_eq!(last_status(&effects).0, "Bazel: sync failed");
}

/// §4.10 rows: exit 2, 33, a second 39 and the BEP size limit.
#[test]
fn exit_code_table() {
    let cases: [(i32, &str, &str); 3] = [
        (2, "ERROR: Unrecognized option: --bogus\n", "rejected the sync command line"),
        (33, "", "out of memory"),
        (39, "", "evicted"),
    ];
    for (code, stderr, needle) in cases {
        let mut io = full_sync_io(Transcript::simple(&["build", "--tool_tag="], "", stderr, code));
        if code == 39 {
            io.push_transcript(Transcript::simple(&["build", "--tool_tag="], "", stderr, code));
        }
        let mut e = Engine::new();
        e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
        let effects = run(&mut io, &mut e, ROOT);
        assert_eq!(finished(&effects), vec![(JobKind::Sync, false)], "exit {code}");
        let body = effects
            .iter()
            .find_map(|e| match e {
                Effect::Notify { level: Level::Error, body, .. } => Some(body.clone()),
                _ => None,
            })
            .unwrap();
        assert!(body.contains(needle), "exit {code}: {body}");
        if code == 39 {
            assert_eq!(io.spawned().iter().filter(|s| s.args.iter().any(|a| a.starts_with("--aspects="))).count(), 2);
        }
    }
}

#[test]
fn oversized_bep_is_partial_with_warning() {
    let mut io = full_sync_io(build_transcript("", 0, &"x".repeat((16 << 20) + 1), &[]));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)]);
    assert!(notifications(&effects).contains(&"Build event file too large".to_string()));
    assert_eq!(last_status(&effects).0, "Bazel: synced (partial)");
    assert!(matches!(stored_meta(&io, ROOT).unwrap().outcome, Some(Outcome::Partial { .. })));
}

/// Acceptance: cancel mid-build — the process is killed, nothing is committed, status "cancelled".
#[test]
fn cancel_mid_build() {
    let build = transcript("06-build.json").chunk(60_000, "", "INFO: still building\n");
    let mut io = full_sync_io(build);
    let mut e = Engine::new();
    let s = settings();
    let (id, _) = e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let mut effects = Vec::new();
    for _ in 0..200 {
        effects.extend(io.tick(&mut e, ROOT, &s).effects);
        if io.spawned().iter().any(|p| p.args.iter().any(|a| a.starts_with("--aspects="))) {
            break;
        }
    }
    io.advance(1_000);
    effects.extend(io.tick(&mut e, ROOT, &s).effects);
    assert!(e.busy(ROOT));
    let (_, t) = e.submit(&mut io, ROOT, &s, Request::Cancel(id)).unwrap();
    effects.extend(t.effects);
    effects.extend(run(&mut io, &mut e, ROOT));
    gd_core::golden::assert_golden("tests/golden/sync_cancel.jsonl", &jsonl(&effects));
    assert_eq!(finished(&effects), vec![(JobKind::Sync, false)]);
    assert_eq!(last_status(&effects).0, "Bazel: cancelled");
    assert_eq!(io.killed().len(), 1);
    let meta = stored_meta(&io, ROOT).unwrap();
    assert!(meta.last_sync_ms.is_none() && meta.job_in_progress.is_none());
    assert!(!e.busy(ROOT));
    assert!(!e.sync_session(ROOT).unwrap().borrow().in_build_window);
    assert_clean(&io);
}

/// Acceptance: the next job after a cancel waits on the server lock (U-6): status "waiting for another command",
/// no failure, and the job then succeeds.
#[test]
fn next_job_after_cancel_waits_on_the_lock() {
    let build = transcript("06-build.json").chunk(60_000, "", "");
    let mut io = full_sync_io(build);
    let mut e = Engine::new();
    let s = settings();
    let (id, _) = e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    for _ in 0..200 {
        io.tick(&mut e, ROOT, &s);
        if io.spawned().iter().any(|p| p.args.iter().any(|a| a.starts_with("--aspects="))) {
            break;
        }
    }
    e.submit(&mut io, ROOT, &s, Request::Cancel(id)).unwrap();
    // The server still runs the killed build: the next command blocks on the lock for 23 s (VERIFICATION U-6).
    let lock =
        "Another command (pid=4242) is running. Waiting for it to complete on the server (server_pid=99187)...\n";
    let mut q = transcript("03-query.json");
    q.chunks.insert(0, crate::fake::TranscriptChunk { stdout: String::new(), stderr: lock.into(), after_ms: 100 });
    if let Some(c) = q.chunks.get_mut(1) {
        c.after_ms += 23_000;
    }
    io.push_transcript(q);
    let (_, t) = e.submit(&mut io, ROOT, &s, Request::QuickSync).unwrap();
    let mut effects = t.effects;
    effects.extend(run(&mut io, &mut e, ROOT));
    gd_core::golden::assert_golden("tests/golden/sync_lock_wait.jsonl", &jsonl(&effects));
    assert!(statuses(&effects).contains(&"Bazel: waiting for another command".to_string()));
    assert!(notifications(&effects).is_empty(), "no failure: {:?}", notifications(&effects));
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, true)]);
}

/// Acceptance: interrupted job recovery — a sync that never finished (IDE stopped) is reported at the next open.
#[test]
fn interrupted_sync_is_recovered() {
    let build = transcript("06-build.json").chunk(60_000, "", "");
    let mut io = full_sync_io(build);
    let s = settings();
    {
        let mut e = Engine::new();
        e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
        for _ in 0..50 {
            io.tick(&mut e, ROOT, &s);
        }
        assert!(e.busy(ROOT));
        assert!(stored_meta(&io, ROOT).unwrap().job_in_progress.is_some());
        // The engine is dropped without close_project (plugin trap / IDE crash).
    }
    let mut e = Engine::new();
    let mut s2 = s.clone();
    s2.sync_on_open = "never".into();
    let t = e.open_project(&mut io, ROOT, &s2);
    gd_core::golden::assert_golden("tests/golden/sync_recovery.jsonl", &jsonl(&t.effects));
    assert_eq!(notifications(&t.effects), vec!["The last Bazel sync was interrupted"]);
    assert_eq!(last_status(&t.effects).0, "Bazel: out of date");
    assert!(stored_meta(&io, ROOT).unwrap().job_in_progress.is_none());
}

/// Acceptance: unsupported Bazel version → one warning per project and version; the sync still runs.
#[test]
fn unsupported_version_warns_once() {
    let mut info = transcript("01-info.json");
    for c in &mut info.chunks {
        c.stdout = c.stdout.replace("release 8.2.0", "release 7.4.1");
    }
    let mut io = io_with(&[]);
    io.push_transcript(info.clone());
    io.push_transcript(transcript("03-query.json"));
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(notifications(&effects), vec!["Bazel 7.4.1 is not supported"]);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, true)]);
    let warn = effects.iter().find_map(|e| match e {
        Effect::Notify { level, body, .. } => Some((*level, body.clone())),
        _ => None,
    });
    assert_eq!(warn.as_ref().map(|w| w.0), Some(Level::Warning));
    // A new session: the flag in meta suppresses the repeat.
    io.push_transcript(info);
    io.push_transcript(transcript("03-query.json"));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &s, Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert!(notifications(&effects).is_empty());
}

/// Acceptance: project below the workspace root — the prefix is applied to the query, the target patterns and the
/// aspect label; the aspect lives in `<root>/.bazelbsp`.
#[test]
fn project_below_the_workspace_root() {
    let root = format!("{FAKE_WORKSPACE}/sub");
    let mut io = FakeIo::new();
    io.grant(crate::sync::FAKE_MODEL_CAPABILITY);
    io.grant(&format!("fs.read:{}", crate::fake::FAKE_OUTPUT_BASE));
    io.add_project_file(&root, "BUILD.bazel", "genrule(name = 'g', outs = ['g.txt'], cmd = 'touch $@')\n");
    io.add_project_file(
        &root,
        ".bazelproject",
        "directories:\n  .\n  -nested\n\nderive_targets_from_directories: true\n",
    );
    io.add_project_file(&root, "nested/BUILD", "");
    io.push_transcript(transcript("01-info.json"));
    io.push_transcript(Transcript::simple(&["build", "--tool_tag="], "", "", 0));
    let line = r#"{"type":"RULE","rule":{"name":"@@//sub:g","ruleClass":"genrule","location":"$WORKSPACE/sub/BUILD.bazel:1:8","attribute":[]}}"#;
    io.push_transcript(Transcript::simple(&["query", "--query_file="], &format!("{line}\n"), "", 0));
    io.push_transcript(transcript("04-mod.json"));
    io.push_transcript(transcript("05-mod.json"));
    let info_path = format!("{}/bazel-out/k8-fastbuild/bin/sub/g.intellij-info.txt", crate::fake::FAKE_EXEC_ROOT);
    let info = r#"{"key":{"label":"@@//sub:g"},"kind":"genrule","build_file_artifact_location":{"relative_path":"sub/BUILD","is_source":true}}"#;
    let bep = mini_bep(&["//sub:g"], &[&info_path], &[], (0, "SUCCESS"));
    io.push_transcript(build_transcript("", 0, &bep, &[(info_path.clone(), info.to_string())]));
    let mut e = Engine::new();
    e.submit(&mut io, &root, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, &root);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    let hh = persist::root_hash(&root);
    let q = io.data_file(&names::query(&hh)).unwrap();
    assert_eq!(
        q,
        r#"attr("tags", "^((?!manual|no-ide).)*$", kind(rule, "//sub/..." - "//sub/nested/...")) - "//sub/.bazelbsp/...""#
    );
    assert_eq!(io.data_file(&names::targets(&hh)), Some("//sub/...\n-//sub/nested/...\n"));
    let build = io.spawned().last().unwrap();
    assert!(
        build.args.contains(&"--aspects=//sub/.bazelbsp/config:aspect.bzl%intellij_aspect".to_string()),
        "{:?}",
        build.args
    );
    assert!(io.project_file(&root, ".bazelbsp/config/aspect.bzl").is_some());
    assert!(outputs(&effects).contains("package prefix //sub/"));
    let p = e.project(&root).unwrap();
    assert_eq!(p.index.get("//sub:g").unwrap().build_file.as_deref(), Some("sub/BUILD.bazel"));
}

/// The workspace below the project root is unsupported (§4.1).
#[test]
fn workspace_below_root_is_reported() {
    let mut io = io_with(&[]);
    let mut info = transcript("01-info.json");
    for c in &mut info.chunks {
        c.stdout = c.stdout.replace("workspace: $WORKSPACE", "workspace: $WORKSPACE/inner");
    }
    io.push_transcript(info);
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(notifications(&effects), vec!["Not a Bazel workspace"]);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, false)]);
}

/// `bazel info` failing outside a workspace.
#[test]
fn info_outside_a_workspace() {
    let mut io = io_with(&[]);
    io.push_transcript(Transcript::simple(
        &["info"],
        "",
        "ERROR: The 'info' command is only supported from within a workspace (below a directory having a MODULE.bazel file).\n",
        2,
    ));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(notifications(&effects), vec!["Not a Bazel workspace"]);
}

/// `.bazelignore` listing `.bazelbsp` fails the full sync with an error on the file.
#[test]
fn bazelignore_with_bazelbsp_fails() {
    let mut io = io_with(&["01-info.json"]);
    io.add_project_file(ROOT, ".bazelignore", "node_modules\n.bazelbsp/\n");
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, false)]);
    let d = sync_diags(&effects).unwrap();
    assert_eq!(d[0].0, format!("{ROOT}/.bazelignore"));
    assert_eq!(io.spawned().len(), 1);
}

/// Pattern errors of the quick-sync query become warnings on the project-view entry; problems of the view file
/// itself are reported too.
#[test]
fn query_pattern_errors_point_at_the_view_entry() {
    let mut io = io_with(&["01-info.json"]);
    io.add_project_file(ROOT, ".bazelproject", "targets:\n  //lib/...\n  //nope/...\n\nbogus_section: 1\n");
    let stderr = "ERROR: Skipping '//nope/...': no targets found beneath 'nope'\nWARNING: --keep_going specified\n";
    let line = r#"{"type":"RULE","rule":{"name":"@@//lib:words","ruleClass":"filegroup","location":"$WORKSPACE/lib/BUILD.bazel:1:1","attribute":[]}}"#;
    io.push_transcript(Transcript::simple(&["query", "--query_file="], &format!("{line}\n"), stderr, 3));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    gd_core::golden::assert_golden("tests/golden/sync_pattern_errors.jsonl", &jsonl(&effects));
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, true)]);
    let d = sync_diags(&effects).unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].0, format!("{ROOT}/.bazelproject"));
    let lines: Vec<u32> = d[0].1.iter().map(|(l, _)| *l).collect();
    assert!(lines.contains(&3), "pattern error on the //nope/... line: {d:?}");
    assert!(lines.contains(&5), "unsupported section: {d:?}");
    assert!(e.project(ROOT).unwrap().index.get("//lib:words").is_some());
}

/// A failing quick sync (exit 2) reports the first `ERROR:` line.
#[test]
fn quick_sync_bad_command_line() {
    let mut io = io_with(&["01-info.json"]);
    io.push_transcript(Transcript::simple(&["query", "--query_file="], "", "ERROR: Invalid query expression\n", 2));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, false)]);
    let body = effects.iter().find_map(|e| match e {
        Effect::Notify { body, actions, .. } => Some((body.clone(), actions.len())),
        _ => None,
    });
    assert_eq!(body, Some(("bazel query failed: Invalid query expression".to_string(), 2)));
}

/// A project view with only excludes selects nothing (`derived_patterns` error) → error on the view file.
#[test]
fn view_with_only_excludes_fails() {
    let mut io = io_with(&["01-info.json"]);
    io.add_project_file(ROOT, ".bazelproject", "directories:\n  -lib\nderive_targets_from_directories: true\n");
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::QuickSync).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, false)]);
    assert_eq!(sync_diags(&effects).unwrap()[0].0, format!("{ROOT}/.bazelproject"));
}

/// Gazelle (S3) runs first; its failure is a warning and the sync continues.
#[test]
fn gazelle_failure_is_a_warning() {
    let mut io = io_with(&["01-info.json", "02-build.json"]);
    io.add_project_file(
        ROOT,
        ".bazelproject",
        "directories:\n  .\nderive_targets_from_directories: true\ngazelle_target: //:gazelle\n",
    );
    io.push_transcript(Transcript::simple(&["run", "--tool_tag="], "", "ERROR: no such target '//:gazelle'\n", 1));
    for t in ["07-query.json", "04-mod.json", "05-mod.json", "06-build.json", "09-mod.json"] {
        io.push_transcript(transcript(t));
    }
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert!(notifications(&effects).contains(&"Gazelle failed".to_string()));
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)]);
    let s = spawn_summary(&io);
    assert_eq!(&s[..4], &["info release", "build --tool_tag", "run --tool_tag", "query --query_file"]);
    let run_args = &io.spawned()[2].args;
    assert_eq!(run_args.last().map(String::as_str), Some("//:gazelle"));
}

/// The options probe's effective `--build_tag_filters` is merged into the sync build.
#[test]
fn probe_tag_filters_reach_the_sync_build() {
    let probe_bep = r#"{"id":{"started":{}},"started":{"uuid":"u","command":"build"}}
{"id":{"optionsParsed":{}},"optionsParsed":{"cmdLine":["--build_tag_filters=-slow","--remote_download_minimal"]}}
{"id":{"buildFinished":{}},"lastMessage":true,"finished":{"exitCode":{"name":"SUCCESS"}}}
"#;
    let mut io = io_with(&["01-info.json"]);
    io.push_transcript(
        Transcript::simple(&["build", "--tool_tag="], "", "", 0).write_from_arg("--build_event_json_file", probe_bep),
    );
    for t in ["07-query.json", "04-mod.json", "05-mod.json", "06-build.json", "09-mod.json"] {
        io.push_transcript(transcript(t));
    }
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)]);
    let build = io.spawned().iter().find(|s| s.args.iter().any(|a| a.starts_with("--aspects="))).unwrap();
    assert!(build.args.contains(&"--build_tag_filters=-slow,-no-ide".to_string()), "{:?}", build.args);
    assert!(build.args.contains(&"--remote_download_outputs=toplevel".to_string()));
    let probe = &io.spawned()[1];
    assert!(probe.args.contains(&"--nobuild".to_string()));
    assert!(probe.args.iter().any(|a| a.contains("bep-probe-")));
}

/// A killed sync process (not cancelled by the user) ends as "cancelled" without committing.
#[test]
fn killed_build_keeps_previous() {
    let mut io = full_sync_io(Transcript::simple(&["build", "--tool_tag="], "", "", 0).killed());
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, false)]);
    assert_eq!(last_status(&effects).0, "Bazel: cancelled");
    assert!(stored_meta(&io, ROOT).unwrap().last_sync_ms.is_none());
}

/// S8a: canonical repositories referenced by infos but unknown to the mapping are asked with one `show_repo`; a local
/// result makes the sync read the infos again with the extended resolver.
#[test]
fn local_repositories_are_discovered() {
    let mut infos = recorded_infos();
    let dep_info = r#"{"key":{"label":"@@mylib+//:lib"},"kind":"java_library","srcs":[{"relative_path":"Lib.java","is_source":true,"root_path":"external/mylib+"}]}"#;
    let dep_abs = format!("{}/bazel-out/k8/bin/external/mylib+/lib.intellij-info.txt", crate::fake::FAKE_EXEC_ROOT);
    infos.push((dep_abs.clone(), dep_info.to_string()));
    let show = "## @@mylib+:\nlocal_repository(\n  name = \"mylib+\",\n  path = \"third_party/mylib\",\n)\n";
    let mut io = io_with(&["01-info.json", "02-build.json", "07-query.json", "04-mod.json", "05-mod.json"]);
    let abs: Vec<String> = infos.iter().map(|(a, _)| io.substitute(a)).collect();
    let abs_ref: Vec<&str> = abs.iter().map(String::as_str).collect();
    io.push_transcript(build_transcript(
        "",
        0,
        &mini_bep(&["//lib:upper", "@@mylib+//:lib"], &abs_ref, &[], (0, "SUCCESS")),
        &infos,
    ));
    io.push_transcript(Transcript::simple(&["mod", "show_repo"], show, "", 0));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    let show_args = &io.spawned().last().unwrap().args;
    assert_eq!(show_args, &vec!["mod".to_string(), "show_repo".into(), "@@mylib+".into()]);
    assert!(outputs(&effects).contains("1 local repositories discovered"));
    let p = e.project(ROOT).unwrap();
    assert!(p.repo_mapping.local_repos.contains("mylib+"));
    assert_eq!(p.repo_mapping.canonical_to_path["mylib+"], format!("{ROOT}/third_party/mylib"));
    let lib = p.index.get("@@mylib+//:lib").unwrap();
    assert_eq!(lib.srcs, vec!["third_party/mylib/Lib.java"], "resolved into the workspace after the re-read");
}

/// The session's "between S3 and S9" flag (WP11c ignores BUILD changes then).
#[test]
fn build_window_flag_spans_s3_to_s9() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let mut seen = false;
    for _ in 0..500 {
        io.tick(&mut e, ROOT, &s);
        seen |= e.sync_session(ROOT).unwrap().borrow().in_build_window;
        if !e.busy(ROOT) {
            break;
        }
    }
    assert!(seen);
    assert!(!e.sync_session(ROOT).unwrap().borrow().in_build_window);
}

/// Closing the project mid-sync kills only that process; the marker stays for the next open.
#[test]
fn close_mid_sync_keeps_the_marker() {
    let build = transcript("06-build.json").chunk(60_000, "", "");
    let mut io = full_sync_io(build);
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    for _ in 0..50 {
        io.tick(&mut e, ROOT, &s);
    }
    let t = e.close_project(&mut io, ROOT);
    assert_eq!(finished(&t.effects), vec![(JobKind::Sync, false)]);
    assert!(stored_meta(&io, ROOT).unwrap().job_in_progress.is_some());
    assert_eq!(io.killed().len(), 1);
    assert!(matches!(io.spawned().last().map(|_| Exit::Killed), Some(Exit::Killed)));
    assert_clean(&io);
}

/// Large graphs park the query index during S8b–S9 (D12); the result equals the unparked sync, and a cancel while it
/// is parked puts it back.
#[test]
fn parked_query_index_is_restored() {
    let unparked = {
        let mut io = full_sync_io(transcript("06-build.json"));
        let mut e = Engine::new();
        e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
        run(&mut io, &mut e, ROOT);
        e.project(ROOT).unwrap().index.clone()
    };
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = Engine::new();
    e.preload(&mut io, ROOT, 200);
    let session = e.sync_session(ROOT).unwrap();
    let mut job = crate::sync::SyncJob::new(crate::sync::Mode::Full { build: false }, session, None);
    job.park_threshold = 1;
    e.push_job(ROOT, None, Box::new(job));
    let effects = run(&mut io, &mut e, ROOT);
    assert!(outputs(&effects).contains("query index parked"));
    assert_eq!(e.project(ROOT).unwrap().index, unparked);

    // Cancel while parked (during the shard writes).
    io.advance(120_000);
    second_sync(&mut io, transcript("06-build.json"));
    let s = settings();
    let session = e.sync_session(ROOT).unwrap();
    let mut job = crate::sync::SyncJob::new(crate::sync::Mode::Full { build: false }, session, None);
    job.park_threshold = 1;
    let id = e.push_job(ROOT, None, Box::new(job));
    let mut parked_seen = false;
    for _ in 0..500 {
        let t = io.tick(&mut e, ROOT, &s);
        if statuses(&t.effects).iter().any(|s| s.starts_with("Bazel: saving sync result")) {
            parked_seen = e.project(ROOT).unwrap().index.targets.is_empty();
            break;
        }
    }
    assert!(parked_seen, "the index is parked while the shards are written");
    e.submit(&mut io, ROOT, &s, Request::Cancel(id)).unwrap();
    assert_eq!(e.project(ROOT).unwrap().index.targets.len(), unparked.targets.len());
}

/// Robustness: mutated query output, BEP and info files never panic the engine; every sync ends with `JobFinished`
/// and releases its processes (D12: a panic would abort the instance and kill every Bazel child).
#[test]
fn mutated_outputs_never_panic() {
    let query = transcript("07-query.json");
    let query_text: String = query.chunks.iter().map(|c| c.stdout.as_str()).collect();
    let bep = rec("bep-sync.json");
    let infos = recorded_infos();
    let q_mut = gd_core::testutil::mutate(&query_text, 11, 12);
    let b_mut = gd_core::testutil::mutate(&bep, 12, 12);
    for (i, (q, b)) in q_mut.iter().zip(&b_mut).enumerate() {
        let mut io = io_with(&["01-info.json", "02-build.json"]);
        io.push_transcript(Transcript::simple(&["query", "--query_file="], q, "", 0));
        io.push_transcript(transcript("04-mod.json"));
        io.push_transcript(transcript("05-mod.json"));
        let mutated: Vec<(String, String)> = infos
            .iter()
            .enumerate()
            .map(|(k, (a, t))| (a.clone(), gd_core::testutil::mutate(t, (i * 31 + k) as u64, 1).remove(0)))
            .collect();
        io.push_transcript(build_transcript("", 0, b, &mutated));
        io.push_transcript(Transcript::simple(&["mod", "show_repo"], "", "", 0));
        let mut e = Engine::new();
        e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
        let effects = run(&mut io, &mut e, ROOT);
        assert_eq!(finished(&effects).len(), 1, "case {i}");
        assert!(!e.busy(ROOT));
        assert_clean(&io);
    }
}

/// A sync build that exits 0 but whose BEP file is empty (no `finished` event; the engine blanks the slot before the
/// spawn): the info files are unknown, so the previous snapshot is kept (no empty snapshot committed as `Complete`).
#[test]
fn unreadable_bep_keeps_previous_snapshot() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = synced(&mut io);
    let h = h();
    let meta = stored_meta(&io, ROOT).unwrap();
    let shards: Vec<String> =
        (0..meta.snapshot_shards).map(|n| io.data_file(&names::snap(&h, n)).unwrap().to_string()).collect();
    second_sync(&mut io, Transcript::simple(&["build", "--tool_tag="], "", "INFO: Build completed successfully\n", 0));
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, false)], "{}", outputs(&effects));
    assert_eq!(last_status(&effects).0, "Bazel: sync failed");
    let after = stored_meta(&io, ROOT).unwrap();
    assert_eq!(after.last_sync_ms, meta.last_sync_ms);
    assert_eq!(after.outcome, meta.outcome);
    for (n, s) in shards.iter().enumerate() {
        assert_eq!(io.data_file(&names::snap(&h, n as u32)).unwrap(), s);
    }
    assert!(e.project(ROOT).unwrap().index.get("//lib:upper").is_some());
    assert_clean(&io);
}

/// Review finding (engine-host): a cancel during S9, after the new sync has written shards, must leave the previous
/// commit readable. The new shards and index go to the other file set; only the meta switches sets.
#[test]
fn cancel_during_s9_keeps_the_previous_commit() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = synced(&mut io);
    let meta = stored_meta(&io, ROOT).unwrap();
    let files: Vec<String> = (0..meta.snapshot_shards).map(|n| meta.snap_name(n)).chain(meta.index_names()).collect();
    let before: Vec<String> = files.iter().map(|f| io.data_file(f).unwrap().to_string()).collect();
    second_sync(&mut io, transcript("06-build.json"));
    io.push_transcript(transcript("09-mod.json"));
    let s = settings();
    let (id, _) = e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let mut saving = false;
    for _ in 0..2_000 {
        let t = io.tick(&mut e, ROOT, &s);
        if statuses(&t.effects).iter().any(|x| x.starts_with("Bazel: saving sync result")) {
            saving = true;
            break;
        }
        assert!(t.next_tick_ms.is_some(), "the sync ended before S9: {}", outputs(&t.effects));
    }
    assert!(saving, "S9 reached");
    e.submit(&mut io, ROOT, &s, Request::Cancel(id)).unwrap();
    let _ = run(&mut io, &mut e, ROOT);

    let after = stored_meta(&io, ROOT).unwrap();
    assert_eq!(
        (after.slot, after.snapshot_shards, after.last_sync_ms),
        (meta.slot, meta.snapshot_shards, meta.last_sync_ms)
    );
    for (f, text) in files.iter().zip(&before) {
        assert_eq!(io.data_file(f), Some(text.as_str()), "{f} of the committed snapshot was overwritten");
    }
    // A re-open loads the previous snapshot completely.
    let mut e2 = Engine::new();
    assert!(e2.preload(&mut io, ROOT, u32::MAX));
    assert!(e2.project(ROOT).unwrap().index.get("//lib:upper").is_some());
    assert!(matches!(e2.project(ROOT).unwrap().status, SyncStatus::Synced { .. }));
    let mut r = gd_sync::snapshot::ShardReader::new();
    for n in 0..after.snapshot_shards {
        r.feed(io.data_file(&after.snap_name(n)).unwrap()).unwrap();
    }
    assert!(r.finish().is_ok());

    // The next complete sync commits the other file set and switches to it.
    second_sync(&mut io, transcript("06-build.json"));
    io.push_transcript(transcript("09-mod.json"));
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    let next = stored_meta(&io, ROOT).unwrap();
    assert_eq!(next.slot, 1 - meta.slot);
    assert!(next.shards_present(&mut io));
    let mut e3 = Engine::new();
    assert!(e3.preload(&mut io, ROOT, u32::MAX));
    assert!(e3.project(ROOT).unwrap().index.get("//lib:upper").is_some());
}
