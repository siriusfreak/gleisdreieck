//! BEP JSON recorded with Bazel 8.2.0 (WP7 and WP0.5; see `tests/data/README.md`): every stream decodes completely,
//! incrementally, and the model answers match the recordings.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_bep::{BepEvent, BepFile, BepModel, BepReader, Payload, TestStatus};

const EXEC_ROOT: &str = "/OB/execroot/_main";

fn data(rel: &str) -> String {
    let path = format!("{}/tests/data/{rel}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn bep_files() -> Vec<String> {
    let dir = format!("{}/tests/data/bep", env!("CARGO_MANIFEST_DIR"));
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".json"))
        .collect();
    names.sort();
    names
}

fn load(name: &str) -> (Vec<BepEvent>, BepModel) {
    let text = data(&format!("bep/{name}"));
    let mut reader = BepReader::new();
    let events = reader.feed_full_text(&text);
    assert_eq!(reader.invalid_lines(), 0, "{name}");
    assert_eq!(reader.consumed(), text.len(), "{name}");
    let mut model = BepModel::new();
    for e in &events {
        model.apply(e);
    }
    (events, model)
}

fn short(p: &Payload) -> String {
    match p {
        Payload::Started { command, build_tool_version, .. } => format!("Started {command} {build_tool_version}"),
        Payload::OptionsParsed { cmd_line } => format!("OptionsParsed {} options", cmd_line.len()),
        Payload::Progress { stdout, stderr } => format!("Progress out={} err={}", stdout.len(), stderr.len()),
        Payload::NamedSet { id, files, file_sets } => {
            format!("NamedSet {id} files={:?} sets={file_sets:?}", files.iter().map(|f| &f.name).collect::<Vec<_>>())
        }
        Payload::TargetConfigured { label, kind, tags } => format!("TargetConfigured {label} {kind:?} {tags:?}"),
        Payload::TargetCompleted { label, aspect, success, output_groups, .. } => {
            format!("TargetCompleted {label} aspect={aspect:?} success={success} groups={output_groups:?}")
        }
        Payload::ActionCompleted { label, primary_output, success, exit_code, stderr, mnemonic } => format!(
            "ActionCompleted {label:?} {primary_output:?} success={success} exit={exit_code:?} stderr={:?} {mnemonic:?}",
            stderr.as_ref().map(|f| &f.name)
        ),
        Payload::TestResult { label, run, shard, attempt, status, cached, outputs, .. } => format!(
            "TestResult {label} run={run} shard={shard} attempt={attempt} {status:?} cached={cached} outputs={:?}",
            outputs.iter().map(|f| &f.name).collect::<Vec<_>>()
        ),
        Payload::TestSummary { label, overall, total_run, failed, passed } => {
            format!("TestSummary {label} {overall:?} runs={total_run} failed={} passed={}", failed.len(), passed.len())
        }
        Payload::Aborted { label, reason, description } => {
            format!("Aborted {label:?} {reason} {:?}", description.lines().next().unwrap_or(""))
        }
        Payload::Finished { exit_code, exit_name } => format!("Finished {exit_code} {exit_name}"),
        Payload::Configuration { id, mnemonic, is_tool, .. } => {
            format!("Configuration {} {mnemonic} tool={is_tool}", id.get(..8).unwrap_or(id))
        }
        Payload::Other(kind) => format!("Other {kind}"),
    }
}

/// Golden summary of every recorded stream (one line per event, then the model's answers).
#[test]
fn recorded_streams_golden() {
    for name in bep_files() {
        let (events, model) = load(&name);
        assert!(events.last().is_some_and(|e| e.last), "{name}: lastMessage");
        let mut out = String::new();
        for e in &events {
            out.push_str(&short(&e.payload));
            out.push('\n');
        }
        out.push_str("--- model\n");
        out.push_str(&format!("exit: {:?}\n", model.exit()));
        out.push_str(&format!("roots: {:?}\n", model.root_labels()));
        for group in ["intellij-info", "default"] {
            let files: Vec<String> =
                model.output_group_files(group).iter().filter_map(|f| gd_bep::file_path(f, EXEC_ROOT)).collect();
            out.push_str(&format!("{group}: {files:?}\n"));
        }
        for loc in model.test_xml_locations(EXEC_ROOT) {
            out.push_str(&format!("test.xml: {loc:?}\n"));
        }
        for note in model.failure_notes() {
            out.push_str(&format!("note: {note:?}\n"));
        }
        gd_core::golden::assert_golden(&format!("tests/golden/bep/{}.txt", name.trim_end_matches(".json")), &out);
    }
}

#[test]
fn recorded_streams_incremental_equals_whole() {
    for name in bep_files() {
        let text = data(&format!("bep/{name}"));
        let whole = BepReader::new().feed_full_text(&text);
        let mut rng = gd_core::testutil::Lcg::new(name.len() as u64);
        let mut r = BepReader::new();
        let mut got = Vec::new();
        let mut end = 0;
        while end < text.len() {
            end = (end + 1 + rng.below(4096)).min(text.len());
            while !text.is_char_boundary(end) {
                end += 1;
            }
            got.extend(r.feed_full_text(text.get(..end).unwrap()));
        }
        assert_eq!(got, whole, "{name}");
    }
}

#[test]
fn sync_intellij_info_closure() {
    let (_, model) = load("bep-sync.json");
    let mut names: Vec<String> = model.output_group_files("intellij-info").into_iter().map(|f| f.name).collect();
    names.sort();
    // The 8 info files of the aspect smoke test (VERIFICATION.md); one root set is two levels deep.
    assert_eq!(
        names,
        vec![
            "lib/1586866677.words.intellij-info.txt",
            "lib/612038030.upper.intellij-info.txt",
            "tests/1464792058.pass_test.intellij-info.txt",
            "tests/148690694.sharded_test.intellij-info.txt",
            "tests/1493207031.noide_test.intellij-info.txt",
            "tests/581045761.flaky_test.intellij-info.txt",
            "tools/1872231567.stamp.intellij-info.txt",
            "tools/75280208.stamp.intellij-info.txt",
        ]
    );
    let paths: Vec<String> =
        model.output_group_files("intellij-info").iter().filter_map(|f| gd_bep::file_path(f, EXEC_ROOT)).collect();
    assert!(paths.iter().all(|p| p.starts_with("/OB/execroot/_main/bazel-out/") && p.ends_with(".intellij-info.txt")));
    assert_eq!(paths.len(), 8);
    assert_eq!(model.root_labels().len(), 14);
    assert_eq!(model.exit(), Some((0, "SUCCESS".into())));
    assert!(model.failure_notes().is_empty());
}

#[test]
fn sharded_runs_per_test_and_flaky_attempts() {
    let (_, model) = load("bep-test-all.json");
    let base = "/OB/execroot/_main/bazel-out/darwin_arm64-fastbuild/testlogs/tests";
    let locs = model.test_xml_locations(EXEC_ROOT);
    let sharded: Vec<(u32, u32, u32, String)> =
        locs.iter().filter(|l| l.0 == "//tests:sharded_test").map(|(_, s, r, a, p)| (*s, *r, *a, p.clone())).collect();
    assert_eq!(
        sharded,
        vec![
            (1, 1, 1, format!("{base}/sharded_test/shard_1_of_2_run_1_of_2/test.xml")),
            (1, 2, 1, format!("{base}/sharded_test/shard_1_of_2_run_2_of_2/test.xml")),
            (2, 1, 1, format!("{base}/sharded_test/shard_2_of_2_run_1_of_2/test.xml")),
            (2, 2, 1, format!("{base}/sharded_test/shard_2_of_2_run_2_of_2/test.xml")),
        ]
    );
    let flaky: Vec<(u32, u32, u32, String)> =
        locs.iter().filter(|l| l.0 == "//tests:flaky_test").map(|(_, s, r, a, p)| (*s, *r, *a, p.clone())).collect();
    assert_eq!(
        flaky,
        vec![
            (1, 1, 1, format!("{base}/flaky_test/run_1_of_2/test_attempts/attempt_1.xml")),
            (1, 1, 2, format!("{base}/flaky_test/run_1_of_2/test_attempts/attempt_2.xml")),
            (1, 1, 3, format!("{base}/flaky_test/run_1_of_2/test.xml")),
            (1, 2, 1, format!("{base}/flaky_test/run_2_of_2/test.xml")),
        ]
    );
    let statuses: Vec<(String, TestStatus)> = model
        .test_summaries()
        .into_iter()
        .filter_map(|p| match p {
            Payload::TestSummary { label, overall, .. } => Some((label.clone(), *overall)),
            _ => None,
        })
        .collect();
    assert!(statuses.contains(&("//tests:flaky_test".into(), TestStatus::Flaky)));
    assert!(statuses.contains(&("//tests:fail_test".into(), TestStatus::Failed)));
    assert_eq!(model.exit(), Some((3, "TESTS_FAILED".into())));
}

#[test]
fn failed_build_notes() {
    let (_, model) = load("bep-build-fail.json");
    let notes = model.failure_notes();
    assert_eq!(
        notes,
        vec![
            (
                Some("//nope:missing".into()),
                "ANALYSIS_FAILURE: //nope:missing\nno such package 'nope': BUILD file not found in any of the following directories. Add a BUILD file to a directory to mark it as a package.\n - nope".into()
            ),
            (
                Some("//broken:silent_fail".into()),
                "//broken:silent_fail: action failure for bazel-out/darwin_arm64-fastbuild/bin/broken/silent_fail.txt".into()
            ),
            (
                Some("//broken:compile_err".into()),
                "//broken:compile_err: action failure for bazel-out/darwin_arm64-fastbuild/bin/broken/compile_err.o".into()
            ),
        ]
    );
    // The genrule's stderr file holds compiler-style output: with a reader it becomes diagnostics, not a note.
    let stderr = "broken/src.c:3:5: error: use of undeclared identifier 'y'\n    y = 1;\n    ^\nbroken/src.c:4:1: warning: unused variable\n";
    let read = |f: &BepFile| f.uri.as_ref().map(|_| stderr.to_string());
    let notes = model.failure_notes_with(&read);
    assert_eq!(notes.len(), 2);
    let diags = model.action_diagnostics(&read, "/WS", EXEC_ROOT);
    assert_eq!(diags.len(), 2);
    assert_eq!((diags[0].path.as_str(), diags[0].line, diags[0].column), ("/WS/broken/src.c", 3, Some(5)));
    assert_eq!(diags[0].label.as_deref(), Some("//broken:compile_err"));
    assert_eq!(model.exit(), Some((1, "BUILD_FAILURE".into())));
}

#[test]
fn aborts_without_description_and_ignored_reasons_give_no_notes() {
    // INCOMPLETE aborts without description (targets not built after the first failure, no --keep_going).
    let (events, model) = load("bep-build-nobuild.json");
    assert!(events.iter().any(|e| matches!(&e.payload, Payload::Aborted { reason, .. } if reason == "INCOMPLETE")));
    assert!(model.failure_notes().iter().all(|(_, m)| !m.starts_with("INCOMPLETE")));
    // Analysis failure without --keep_going: the root cause has a description, the dependant has none.
    let (_, model) = load("bep-build-noanalyze.json");
    let notes = model.failure_notes();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].1.starts_with("ANALYSIS_FAILURE: //nope:missing\n"));
    assert_eq!(model.exit(), Some((1, "PARSING_FAILURE".into())));
}

#[test]
fn compile_failures_with_real_stderr() {
    for (bep, stderr, label, expected) in [
        ("bep-java-compile.json", "compiler/javac-bazel.txt", "//:calc", 3),
        ("bep-langs-compile.json", "compiler/clang-bazel.txt", "//ccerr:bad", 3),
    ] {
        let (_, model) = load(bep);
        let text = data(stderr);
        let read = |f: &BepFile| f.uri.as_ref().map(|_| text.clone());
        let diags: Vec<_> = model
            .action_diagnostics(&read, "/WS", EXEC_ROOT)
            .into_iter()
            .filter(|d| d.label.as_deref() == Some(label))
            .collect();
        assert_eq!(diags.len(), expected, "{bep}: {diags:#?}");
        assert!(model.failure_notes_with(&read).iter().all(|(l, _)| l.as_deref() != Some(label)), "{bep}");
    }
}

#[test]
fn options_probe_cmd_line() {
    let (_, model) = load("bep-probe.json");
    let cmd = model.cmd_line().unwrap();
    assert!(cmd.contains(&"--build_tag_filters=-slow".to_string()));
    assert!(cmd.contains(&"--nobuild".to_string()));
    assert_eq!(model.exit(), Some((0, "SUCCESS".into())));
    assert!(model.root_labels().is_empty());
}

#[test]
fn language_test_results() {
    let (_, model) = load("bep-langs-test.json");
    let labels: Vec<String> = model.test_xml_locations(EXEC_ROOT).into_iter().map(|l| l.0).collect();
    assert_eq!(labels, vec!["//cc:calc_test", "//go:calc_test", "//py:calc_test"]);
    let (_, model) = load("bep-java-test.json");
    assert_eq!(model.test_results().len(), 2);
}
