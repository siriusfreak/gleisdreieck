//! WP11c build and diagnostic-command scenarios over `FakeIo` (§4.3, §4.4.3 step 4, §4.10).

use super::testkit::*;
use super::*;
use crate::fake::{FAKE_DATA, FAKE_EXEC_ROOT, FAKE_OUTPUT_BASE, FakeIo, Transcript};
use crate::{Engine, Request, Settings};
use gd_sync::model::ProjectModel;
use gd_sync::snapshot::Outcome;

fn build(patterns: &[&str]) -> Request {
    Request::Build { patterns: patterns.iter().map(|p| p.to_string()).collect(), title: String::new() }
}

fn diag_command(args: &[&str], title: &str) -> Request {
    Request::Command {
        args: args.iter().map(|a| a.to_string()).collect(),
        title: title.to_string(),
        channel: "Bazel Build".into(),
        diagnostics: true,
    }
}

/// The 8.2.0 ws-multilang broken build (transcript 12): stderr with javac/kotlinc/clang/go errors, exit 1, BEP.
fn broken_build_io() -> FakeIo {
    let mut io = FakeIo::new();
    add_workspace(&mut io);
    io.push_transcript(transcript(REC_MULTI, "01-info.json"));
    io.push_transcript(transcript(REC_MULTI, "12-build.json"));
    io
}

#[test]
fn build_runs_info_once_then_the_documented_argv() {
    let mut io = FakeIo::new();
    add_workspace(&mut io);
    io.add_project_file(ROOT, ".bazelproject", "directories:\n  .\nbuild_flags:\n  --copt=-O1\n");
    io.push_transcript(info_transcript());
    io.push_transcript(build_transcript(
        "INFO: Build completed successfully, 3 total actions\n",
        0,
        &bep_finished(0, "SUCCESS"),
    ));
    io.push_transcript(build_transcript("", 0, &bep_finished(0, "SUCCESS")));
    let mut e = Engine::new();
    let s = Settings { extra_flags: vec!["--config=ci".into()], ..Settings::default() };
    let (_, t) = e.submit(&mut io, ROOT, &s, build(&["//app:lib", "-//app:excluded", "//app:lib"])).unwrap();
    assert_eq!(t.next_tick_ms, Some(250));
    let effects = run(&mut io, &mut e, &s);

    let spawns = io.spawned();
    assert_eq!(spawns.len(), 2, "info, then the build");
    assert_eq!(spawns[0].args[0], "info");
    let h = h();
    let expected: Vec<String> = [
        "build".to_string(),
        format!("--tool_tag=gleisdreieck:{}", env!("CARGO_PKG_VERSION")),
        "--keep_going".into(),
        "--curses=no".into(),
        "--color=no".into(),
        "--noprogress_in_terminal_title".into(),
        "--copt=-O1".into(),
        "--config=ci".into(),
        format!("--build_event_json_file={FAKE_DATA}/bep-{h}-0.json"),
        "--build_event_json_file_upload_mode=wait_for_upload_complete".into(),
        format!("--target_pattern_file={FAKE_DATA}/targets-{h}.txt"),
    ]
    .to_vec();
    assert_eq!(spawns[1].args, expected);
    assert_eq!(spawns[1].lossless, None, "tail mode");
    assert_eq!(io.data_file(&names::targets(&h)), Some("//app:lib\n-//app:excluded\n"));
    assert_eq!(finished(&effects), vec![(JobKind::Build, true)]);
    // Success: "Build OK (<t>)" for 10 s, no notification, then the resting status.
    assert!(notifications(&effects).is_empty(), "{:?}", notifications(&effects));
    let st = statuses(&effects);
    let ok = st.iter().position(|t| t.starts_with("Bazel: build OK (")).unwrap();
    assert_eq!(st.last().map(String::as_str), Some("Bazel: not synced"), "{st:?}");
    assert!(ok < st.len() - 1);
    // An empty diagnostic set replaces the previous one.
    assert_eq!(build_diags(&effects), vec![Vec::new()]);
    // Output goes to "Bazel Build" with the command header.
    assert!(effects.iter().any(|e| matches!(e, Effect::Output { channel: "Bazel Build", text } if text.starts_with("[gleisdreieck] $ bazel build"))));
    assert!(e.project(ROOT).unwrap().info.is_some(), "bazel info is kept for the session");
    assert_clean(&io);

    // A second build reuses the session's `bazel info` and the next BEP slot.
    e.submit(&mut io, ROOT, &s, build(&["//app:lib"])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(io.spawned().len(), 3);
    assert!(io.spawned()[2].args.contains(&format!("--build_event_json_file={FAKE_DATA}/bep-{h}-1.json")));
    assert_eq!(finished(&effects), vec![(JobKind::Build, true)]);
    assert!(io.unused_transcripts().is_empty());
}

#[test]
fn build_ok_status_reverts_after_ten_seconds() {
    let mut io = FakeIo::new();
    io.push_transcript(info_transcript());
    io.push_transcript(build_transcript("", 0, &bep_finished(0, "SUCCESS")));
    let mut e = Engine::new();
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, build(&["//a"])).unwrap();
    let mut ticks = Vec::new();
    for _ in 0..60 {
        let t = io.tick(&mut e, ROOT, &s);
        let done = t.next_tick_ms.is_none();
        ticks.push(t);
        if done {
            break;
        }
    }
    let ok_at = ticks.iter().position(|t| statuses(&t.effects).iter().any(|x| x.starts_with(BUILD_OK_PREFIX))).unwrap();
    let back_at = ticks.iter().position(|t| statuses(&t.effects).iter().any(|x| x == "Bazel: not synced")).unwrap();
    // FakeIo steps 500 ms per tick: ≈ 10 s later (20 ticks), and nothing is left to do afterwards.
    assert!((19..=21).contains(&(back_at - ok_at)), "{ok_at} → {back_at}");
    assert_eq!(ticks.last().unwrap().next_tick_ms, None);
    // While waiting, the root asks for a timer but is not busy (other jobs may start at once).
    assert!(ticks[ok_at].next_tick_ms.is_some());
    assert!(!e.busy(ROOT));
}

/// Acceptance: a build with compiler errors (recorded, Bazel 8.2.0) publishes the errors of every language on the
/// right files, notifies "Build failed: N errors", and the next (successful) build replaces them with nothing.
#[test]
fn build_with_compiler_errors_then_replaced_on_next_build() {
    let mut io = broken_build_io();
    let mut e = Engine::new();
    let s = Settings::default();
    let patterns = ["//broken:java", "//broken:kotlin", "//broken:cpp", "//broken:go"];
    let (_, t) = e.submit(&mut io, ROOT, &s, build(&patterns)).unwrap();
    let mut effects = t.effects;
    effects.extend(run(&mut io, &mut e, &s));
    gd_core::golden::assert_golden("tests/golden/build_compiler_errors.jsonl", &jsonl(&effects));
    assert!(io.unmatched().is_empty(), "{:?}", io.unmatched());
    assert_clean(&io);

    let pubs = build_diags(&effects);
    let last = pubs.last().unwrap();
    let at: Vec<(String, u32, Severity)> =
        last.iter().flat_map(|f| f.diags.iter().map(|d| (d.path.replace(ROOT, "$W"), d.line, d.severity))).collect();
    for want in [
        ("$W/broken/java/Broken.java".to_string(), 5, Severity::Error),
        ("$W/broken/java/Broken.java".to_string(), 6, Severity::Error),
        ("$W/broken/kotlin/Broken.kt".to_string(), 4, Severity::Error),
        ("$W/broken/kotlin/Broken.kt".to_string(), 5, Severity::Error),
        ("$W/broken/cpp/broken.cpp".to_string(), 5, Severity::Error),
        ("$W/broken/cpp/broken.cpp".to_string(), 1, Severity::Warning),
        ("$W/broken/go/broken.go".to_string(), 4, Severity::Error),
        ("$W/broken/go/broken.go".to_string(), 5, Severity::Error),
    ] {
        assert!(at.contains(&want), "missing {want:?} in {at:#?}");
    }
    // kotlinc prints its errors twice (worker log): reported once.
    let kt5 = at.iter().filter(|(p, l, _)| p.ends_with("Broken.kt") && *l == 5).count();
    assert_eq!(kt5, 1, "{at:#?}");
    // Diagnostics already appeared while the build ran (stream parser), each publication a full replacement.
    assert!(pubs.len() >= 2, "live + final publications: {}", pubs.len());
    let errors = at.iter().filter(|(_, _, s)| *s == Severity::Error).count();
    let (level, body, actions) = notification(&effects, &format!("Build failed: {errors} errors")).unwrap();
    assert_eq!(level, Level::Error);
    assert!(body.contains("Problems"), "{body}");
    assert_eq!(actions, vec![UiAction::new("Show log", "show-log")]);
    assert_eq!(finished(&effects), vec![(JobKind::Build, false)]);
    assert!(statuses(&effects).contains(&"Bazel: build failed".to_string()));

    // The next build succeeds: its (empty) set replaces the errors.
    io.push_transcript(build_transcript("", 0, &bep_finished(0, "SUCCESS")));
    e.submit(&mut io, ROOT, &s, build(&patterns)).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(build_diags(&effects), vec![Vec::new()]);
    assert_eq!(finished(&effects), vec![(JobKind::Build, true)]);
}

/// A new failing build replaces the previous build's problems as soon as it reports its first one.
#[test]
fn next_failing_build_replaces_diagnostics_while_running() {
    let mut io = FakeIo::new();
    io.push_transcript(info_transcript());
    io.push_transcript(build_transcript("a/A.java:3: error: old problem\n", 1, &bep_finished(1, "BUILD_FAILURE")));
    let t2 = Transcript::simple(&["build", "--tool_tag="], "", "", 1)
        .chunk(500, "", "b/B.java:7: error: new problem\n    x();\n    ^\nINFO: still building\n")
        .chunk(3_000, "", "INFO: done\n")
        .write_from_arg("--build_event_json_file", &bep_finished(1, "BUILD_FAILURE"));
    io.push_transcript(t2);
    let mut e = Engine::new();
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, build(&["//a"])).unwrap();
    let first = run(&mut io, &mut e, &s);
    let paths = |f: &[FileDiags]| f.iter().map(|x| x.path.replace(ROOT, "$W")).collect::<Vec<_>>();
    assert_eq!(paths(build_diags(&first).last().unwrap()), vec!["$W/a/A.java"]);

    e.submit(&mut io, ROOT, &s, build(&["//b"])).unwrap();
    let mut live = None;
    for _ in 0..20 {
        let t = io.tick(&mut e, ROOT, &s);
        if let Some(f) = build_diags(&t.effects).first() {
            live = Some((f.clone(), e.busy(ROOT)));
            break;
        }
    }
    let (files, busy) = live.unwrap();
    assert!(busy, "published while the build still runs");
    assert_eq!(paths(&files), vec!["$W/b/B.java"], "the old set is replaced, not merged");
    let rest = run(&mut io, &mut e, &s);
    assert_eq!(paths(build_diags(&rest).last().unwrap()), vec!["$W/b/B.java"]);
}

/// Acceptance: `failure_notes` (aborted targets, failed actions without parsable stderr) become errors on the label's
/// BUILD file at its `name` line.
#[test]
fn failure_notes_land_on_build_files() {
    let mut io = FakeIo::new();
    commit_sync(&mut io, ProjectModel::default(), Outcome::Complete, &sample_index());
    io.push_transcript(info_transcript());
    let bep = [
        r#"{"id":{"actionCompleted":{"primaryOutput":"bazel-out/k8/bin/broken/out.txt","label":"//broken:fails"}},"action":{"success":false,"exitCode":1,"stderr":{"name":"stderr","uri":"file:///nowhere/stderr-1"},"type":"Genrule"}}"#,
        r#"{"id":{"targetConfigured":{"label":"//app:lib"}},"aborted":{"reason":"ANALYSIS_FAILURE","description":"no such target '//lib:missing'"}}"#,
        r#"{"id":{"targetConfigured":{"label":"//nowhere:x"}},"aborted":{"reason":"ANALYSIS_FAILURE","description":"no such package"}}"#,
        r#"{"id":{"buildFinished":{}},"finished":{"exitCode":{"name":"BUILD_FAILURE","code":1}},"lastMessage":true}"#,
    ]
    .join("\n")
        + "\n";
    io.push_transcript(build_transcript("ERROR: Build did NOT complete successfully\n", 1, &bep));
    let mut e = synced_engine(&mut io);
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, build(&["//..."])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let last = build_diags(&effects).pop().unwrap();
    let at: Vec<(String, u32, Severity, String)> = last
        .iter()
        .flat_map(|f| f.diags.iter().map(|d| (d.path.replace(ROOT, "$W"), d.line, d.severity, d.message.clone())))
        .collect();
    assert!(at.iter().any(|(p, l, s, m)| p == "$W/broken/BUILD"
        && *l == 4
        && *s == Severity::Error
        && m.starts_with("//broken:fails: action failure for bazel-out/k8/bin/broken/out.txt")));
    assert!(at.iter().any(|(p, l, _, m)| p == "$W/app/BUILD.bazel" && *l == 3 && m.contains("ANALYSIS_FAILURE")));
    assert_eq!(at.len(), 2, "{at:#?}");
    // The note without a BUILD location is logged; it still counts as an error.
    assert!(outputs(&effects).contains("build failure without a BUILD location: ANALYSIS_FAILURE: //nowhere:x"));
    assert!(notifications(&effects).contains(&"Build failed: 3 errors".to_string()), "{:?}", notifications(&effects));
}

/// The notes go on the `name = "…"` line of the target (§4.3), found from the query's rule-call line, or anywhere
/// in the package's BUILD file for targets the index does not know; single-line calls and quotes of both kinds.
#[test]
fn failure_notes_use_the_name_line() {
    let mut io = FakeIo::new();
    commit_sync(&mut io, ProjectModel::default(), Outcome::Complete, &sample_index());
    // //app:lib: call at line 3 (index), `name` at 5; //app:gen: unknown to the index, single-line call at 8.
    io.add_project_file(
        ROOT,
        "app/BUILD.bazel",
        "load(\"@rules_java//java:defs.bzl\", \"java_library\")\n\njava_library(\n    srcs = glob([\"x\"]),\n    name = 'lib',\n)\n\ngenrule(name = \"gen\", outs = [\"o\"], cmd = \"x\")\n",
    );
    // //broken:fails: the name is not found in the window (macro-generated) → the call line stays.
    io.add_project_file(ROOT, "broken/BUILD", "\n\n\nmy_macro(\n    name = \"other\",\n)\n");
    io.push_transcript(info_transcript());
    let bep = [
        r#"{"id":{"targetConfigured":{"label":"//app:lib"}},"aborted":{"reason":"ANALYSIS_FAILURE","description":"x"}}"#,
        r#"{"id":{"targetConfigured":{"label":"//app:gen"}},"aborted":{"reason":"ANALYSIS_FAILURE","description":"y"}}"#,
        r#"{"id":{"targetConfigured":{"label":"//broken:fails"}},"aborted":{"reason":"ANALYSIS_FAILURE","description":"z"}}"#,
        r#"{"id":{"buildFinished":{}},"finished":{"exitCode":{"name":"BUILD_FAILURE","code":1}},"lastMessage":true}"#,
    ]
    .join("\n")
        + "\n";
    io.push_transcript(build_transcript("", 1, &bep));
    let mut e = synced_engine(&mut io);
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, build(&["//..."])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let last = build_diags(&effects).pop().unwrap();
    let mut at: Vec<(String, u32)> =
        last.iter().flat_map(|f| f.diags.iter().map(|d| (d.label.clone().unwrap_or_default(), d.line))).collect();
    at.sort();
    assert_eq!(
        at,
        vec![("//app:gen".to_string(), 8), ("//app:lib".to_string(), 5), ("//broken:fails".to_string(), 4)],
        "{last:#?}"
    );
}

/// With an `fs.read` grant the failed action's stderr file is parsed (precise, labelled diagnostics); stream
/// messages at the same place are not duplicated.
#[test]
fn action_stderr_is_read_when_granted() {
    let mut io = FakeIo::new();
    io.grant(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    let stderr_abs = format!("{FAKE_EXEC_ROOT}/bazel-out/_tmp/actions/stderr-7");
    io.add_external_file(&stderr_abs, "app/src/main/java/a/A.java:12: error: cannot find symbol\n");
    io.push_transcript(info_transcript());
    let bep = format!(
        "{}\n{}\n",
        format_args!(
            r#"{{"id":{{"actionCompleted":{{"primaryOutput":"bazel-out/k8/bin/app/liblib.jar","label":"//app:lib"}}}},"action":{{"success":false,"exitCode":1,"stderr":{{"name":"stderr","uri":"file://{stderr_abs}"}},"type":"Javac"}}}}"#
        ),
        r#"{"id":{"buildFinished":{}},"finished":{"exitCode":{"name":"BUILD_FAILURE","code":1}},"lastMessage":true}"#
    );
    let stream = "ERROR: /x/app/BUILD.bazel:3:13: Building app/liblib.jar failed\n\
                  app/src/main/java/a/A.java:12: error: cannot find symbol\n";
    io.push_transcript(build_transcript(stream, 1, &bep));
    let mut e = Engine::new();
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, build(&["//app:lib"])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let last = build_diags(&effects).pop().unwrap();
    let java: Vec<&BuildDiag> =
        last.iter().filter(|f| f.path.ends_with("A.java")).flat_map(|f| f.diags.iter()).collect();
    assert_eq!(java.len(), 1, "{last:#?}");
    assert_eq!(java[0].label.as_deref(), Some("//app:lib"), "from the action's stderr file");
    assert_eq!(java[0].line, 12);
}

/// Acceptance: exit 39 is retried once (the retry succeeds); a second 39 is an error with [Retry].
#[test]
fn exit_39_retried_once() {
    let mut io = FakeIo::new();
    io.push_transcript(info_transcript());
    io.push_transcript(build_transcript("ERROR: lost inputs\n", 39, &bep_finished(39, "REMOTE_CACHE_EVICTED")));
    io.push_transcript(build_transcript("", 0, &bep_finished(0, "SUCCESS")));
    let mut e = Engine::new();
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, build(&["//app:lib"])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let builds: Vec<_> = io.spawned().iter().filter(|r| r.args[0] == "build").collect();
    assert_eq!(builds.len(), 2);
    assert_eq!(builds[0].args, builds[1].args, "the same command again");
    assert!(outputs(&effects).contains("remote cache evicted (exit 39): retrying once"));
    assert_eq!(finished(&effects), vec![(JobKind::Build, true)]);
    assert!(notifications(&effects).is_empty());
    assert_clean(&io);

    // Twice in a row: error with [Retry] (single target) and [Show log].
    for _ in 0..2 {
        io.push_transcript(build_transcript("", 39, &bep_finished(39, "REMOTE_CACHE_EVICTED")));
    }
    e.submit(&mut io, ROOT, &s, build(&["//app:lib"])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(io.spawned().iter().filter(|r| r.args[0] == "build").count(), 4);
    let (level, body, actions) = notification(&effects, "Build failed").unwrap();
    assert_eq!(level, Level::Error);
    assert!(body.contains("exit 39"), "{body}");
    assert!(actions.contains(&UiAction {
        label: "Retry".into(),
        command: "build-target".into(),
        arg: Some("//app:lib".into())
    }));
    assert_eq!(finished(&effects), vec![(JobKind::Build, false)]);
}

#[test]
fn bad_command_line_and_oom_are_reported() {
    let mut io = FakeIo::new();
    io.push_transcript(info_transcript());
    io.push_transcript(Transcript::simple(&["build", "--tool_tag="], "", "ERROR: Unrecognized option: --bogus\n", 2));
    io.push_transcript(build_transcript("", 33, &bep_finished(33, "OOM_ERROR")));
    let mut e = Engine::new();
    let s = Settings { extra_flags: vec!["--bogus".into()], ..Settings::default() };
    e.submit(&mut io, ROOT, &s, build(&["//a"])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let (_, body, _) = notification(&effects, "Build failed").unwrap_or_else(|| panic!("{effects:#?}"));
    assert!(
        body.contains("bad command line (exit 2)") && body.contains("ERROR: Unrecognized option: --bogus"),
        "{body}"
    );
    // No BEP at all (the client refused the options): the process exit decides.
    assert_eq!(finished(&effects), vec![(JobKind::Build, false)]);

    // Identical (root, title) notifications are rate-limited to one per 60 s (§4.10).
    io.advance(61_000);
    e.submit(&mut io, ROOT, &s, build(&["//a"])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let (_, body, _) = notification(&effects, "Build failed").unwrap();
    assert!(body.contains("out of memory"), "{body}");
}

#[test]
fn bep_exit_code_wins_over_the_process_status() {
    let mut io = FakeIo::new();
    io.push_transcript(info_transcript());
    // The client exits 0 but the BEP says the build failed (e.g. a wrapper script swallowed the code).
    io.push_transcript(build_transcript("", 0, &bep_finished(1, "BUILD_FAILURE")));
    let mut e = Engine::new();
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, build(&["//a"])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(finished(&effects), vec![(JobKind::Build, false)]);
}

#[test]
fn cancel_mid_build_kills_and_keeps_diagnostics() {
    let mut io = FakeIo::new();
    io.push_transcript(info_transcript());
    io.push_transcript(
        Transcript::simple(&["build", "--tool_tag="], "", "a/A.java:1: error: x\nINFO: more\n", 0)
            .chunk(60_000, "", "late\n"),
    );
    let mut e = Engine::new();
    let s = Settings::default();
    let (id, _) = e.submit(&mut io, ROOT, &s, build(&["//a"])).unwrap();
    let mut effects = Vec::new();
    for _ in 0..4 {
        effects.extend(io.tick(&mut e, ROOT, &s).effects);
    }
    assert!(e.busy(ROOT));
    let (_, t) = e.submit(&mut io, ROOT, &s, Request::Cancel(id)).unwrap();
    effects.extend(t.effects);
    assert_eq!(finished(&effects), vec![(JobKind::Build, false)]);
    assert!(statuses(&effects).contains(&"Bazel: cancelled".to_string()));
    // The live publication stays; no "cleared" set after a cancel.
    let pubs = build_diags(&effects);
    assert_eq!(pubs.len(), 1);
    assert!(notifications(&effects).is_empty());
    assert_clean(&io);
}

#[test]
fn info_failure_still_builds() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["info", "release"], "", "ERROR: bad\n", 2));
    io.push_transcript(build_transcript("a/A.java:1: error: x\n", 1, &bep_finished(1, "BUILD_FAILURE")));
    let mut e = Engine::new();
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, build(&["//a"])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert!(outputs(&effects).contains("bazel info failed"));
    let last = build_diags(&effects).pop().unwrap();
    assert_eq!(last[0].path, format!("{ROOT}/a/A.java"), "resolved against the project root");
    assert!(e.project(ROOT).unwrap().info.is_none());
}

#[test]
fn spawn_refusal_is_reported_by_the_core() {
    let mut io = FakeIo::new();
    io.push_transcript(info_transcript());
    io.push_transcript(build_transcript("", 0, &bep_finished(0, "SUCCESS")));
    let mut e = Engine::new();
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, build(&["//a"])).unwrap();
    let _ = run(&mut io, &mut e, &s);
    io.fail_next_spawn(IoError::Failed("pin changed".into()));
    e.submit(&mut io, ROOT, &s, build(&["//a"])).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(finished(&effects), vec![(JobKind::Build, false)]);
    assert!(notifications(&effects).contains(&"Bazel cannot start".to_string()));
}

// ---- Request::Command { diagnostics: true } ---------------------------------------------------------------------

#[test]
fn diagnostic_command_test_summaries() {
    let cases: [(i32, &str, Level, bool); 4] = [
        (0, "Tests //a:t: tests passed", Level::Info, true),
        (3, "Tests //a:t: tests failed", Level::Error, false),
        (4, "Tests //a:t: no tests", Level::Warning, true),
        (1, "Build failed: 1 error", Level::Error, false),
    ];
    for (code, title, level, ok) in cases {
        let mut io = FakeIo::new();
        io.push_transcript(Transcript::simple(&["test", "//a:t"], "", "a/T.java:2: error: boom\n", code));
        let mut e = Engine::new();
        let s = Settings::default();
        e.submit(&mut io, ROOT, &s, diag_command(&["test", "//a:t", "--test_output=errors"], "Tests //a:t")).unwrap();
        let effects = run(&mut io, &mut e, &s);
        let n = notification(&effects, title).unwrap_or_else(|| panic!("{code}: {:?}", notifications(&effects)));
        assert_eq!(n.0, level, "{code}");
        assert_eq!(finished(&effects), vec![(JobKind::Command, ok)], "{code}");
        // The argv is used verbatim (no tool tag, no BEP) on the requested channel.
        assert_eq!(io.spawned()[0].args, vec!["test", "//a:t", "--test_output=errors"]);
        assert!(effects.iter().any(|e| matches!(e, Effect::Output { channel: "Bazel Build", .. })));
        let last = build_diags(&effects).pop().unwrap();
        assert_eq!(last[0].path, format!("{ROOT}/a/T.java"));
    }
}

#[test]
fn diagnostic_command_run_failure_and_success() {
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["run"], "hello\n", "", 0));
    io.push_transcript(Transcript::simple(&["run"], "", "ERROR: Skipping '//x:y': no such target\n", 2));
    let mut e = Engine::new();
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, diag_command(&["run", "//x:y"], "Run //x:y")).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert!(notifications(&effects).is_empty());
    assert_eq!(finished(&effects), vec![(JobKind::Command, true)]);
    assert_eq!(build_diags(&effects), vec![Vec::new()]);
    e.submit(&mut io, ROOT, &s, diag_command(&["run", "//x:z"], "Run //x:z")).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let (_, body, _) = notification(&effects, "Run //x:z failed").unwrap();
    assert!(body.contains("no such target"), "{body}");
}

#[test]
fn plain_commands_keep_the_core_job() {
    // `diagnostics: false` (Run Anything `query`): no diagnostics effect at all.
    let mut io = FakeIo::new();
    io.push_transcript(Transcript::simple(&["query"], "//a:b\n", "", 0));
    let mut e = Engine::new();
    let s = Settings::default();
    let r = Request::Command {
        args: vec!["query".into(), "//...".into()],
        title: "q".into(),
        channel: "Bazel".into(),
        diagnostics: false,
    };
    e.submit(&mut io, ROOT, &s, r).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert!(build_diags(&effects).is_empty());
    assert_eq!(finished(&effects), vec![(JobKind::Command, true)]);
    assert!(e.submit(&mut io, ROOT, &s, diag_command(&[], "x")).is_err());
}

// ---- units -------------------------------------------------------------------------------------------------------

#[test]
fn build_job_validation_and_titles() {
    assert!(build_job(&[], "t").is_err());
    assert!(build_job(&["-//a/...".into()], "t").is_err());
    let j = build_job(&[" //a ".into(), "//a".into(), "-//a/x".into()], "").unwrap();
    assert_eq!(j.title(), "Build //a -//a/x");
    assert_eq!(j.kind(), JobKind::Build);
    assert_eq!(build_job(&["//a".into()], " Build all ").unwrap().title(), "Build all");
}

#[test]
fn package_prefix_cases() {
    assert_eq!(package_prefix(None, "/w"), "");
    assert_eq!(package_prefix(Some("/w"), "/w"), "");
    assert_eq!(package_prefix(Some("/w"), "/w/sub/dir"), "sub/dir/");
    assert_eq!(package_prefix(Some("/private/tmp/w"), "/tmp/w/sub"), "sub/");
    assert_eq!(package_prefix(Some("/elsewhere"), "/w"), "");
    assert_eq!(package_prefix(Some(""), "/w"), "");
}

#[test]
fn stream_scans_first_error_lines() {
    let mut s = StreamDiags::new("/w", "");
    s.feed("INFO: x\nERROR: first problem\n(12:00:01) ERROR: second\nERR");
    s.feed("OR: third\nERROR: fourth\n");
    s.finish();
    assert_eq!(s.errors, vec!["first problem", "second", "third"]);
}

#[test]
fn cmd_of_skips_startup_options() {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(cmd_of(&v(&["--noblock_for_lock", "test", "//x"])), Cmd::Test);
    assert_eq!(cmd_of(&v(&["coverage"])), Cmd::Coverage);
    assert_eq!(cmd_of(&v(&["run"])), Cmd::Run);
    assert_eq!(cmd_of(&[]), Cmd::Other);
}

#[test]
fn failure_reasons_are_readable() {
    assert_eq!(failure_reason(BazelStatus::BuildError, 2), "2 errors");
    assert_eq!(failure_reason(BazelStatus::BuildError, 0), "build errors (exit 1)");
    assert_eq!(failure_reason(BazelStatus::Fatal, 0), "Fatal");
    assert_eq!(plural(1, "error"), "1 error");
}

#[test]
fn diagnostics_are_bounded() {
    let mut s = StreamDiags::new("/w", "");
    let text: String = (0..(MAX_DIAGS + 50)).map(|i| format!("a/A.java:{}: error: e{i}\n", i + 1)).collect();
    s.feed(&text);
    s.finish();
    assert_eq!(s.diags.len(), MAX_DIAGS);
}
