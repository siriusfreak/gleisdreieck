//! Unit tests for the reader, the model and path resolution, on hand-written BEP samples covering every payload.
//! Recorded Bazel 8.2.0 streams are exercised by `tests/recorded_bep.rs`.

use super::*;

const EXEC_ROOT: &str = "/ob/execroot/_main";

/// One event of each decoded kind plus a multi-level named-set DAG (sets 0 ← 1 ← 2, 3 shared) for two targets and
/// a target+aspect completion.
const ALL_PAYLOADS: &str = r#"{"id":{"started":{}},"started":{"uuid":"u-1","startTimeMillis":"1","buildToolVersion":"8.2.0","command":"build"}}
{"id":{"optionsParsed":{}},"optionsParsed":{"cmdLine":["--build_tag_filters=-slow","--keep_going"],"explicitCmdLine":["--keep_going"]}}
{"id":{"progress":{"opaqueCount":1}},"progress":{"stderr":"Analyzing: 2 targets\n","stdout":"out"}}
{"id":{"configuration":{"id":"cfg1"}},"configuration":{"mnemonic":"k8-fastbuild","platformName":"k8","cpu":"k8","makeVariable":{"A":"b"}}}
{"id":{"configuration":{"id":"cfg2"}},"configuration":{"mnemonic":"k8-opt-exec","platformName":"k8","cpu":"k8","isTool":true}}
{"id":{"targetConfigured":{"label":"//a:a"}},"configured":{"targetKind":"java_library rule","tag":["x","y"]}}
{"id":{"namedSet":{"id":"3"}},"namedSetOfFiles":{"files":[{"name":"dep/3.intellij-info.txt","uri":"file:///ob/execroot/_main/bazel-out/k8/bin/dep/3.intellij-info.txt","pathPrefix":["bazel-out","k8","bin"]}]}}
{"id":{"namedSet":{"id":"2"}},"namedSetOfFiles":{"files":[{"name":"c/2.intellij-info.txt","pathPrefix":["bazel-out","k8","bin"]}],"fileSets":[{"id":"3"}]}}
{"id":{"namedSet":{"id":"1"}},"namedSetOfFiles":{"files":[{"name":"b/1.intellij-info.txt","pathPrefix":["bazel-out","k8","bin"]}],"fileSets":[{"id":"2"},{"id":"3"}]}}
{"id":{"namedSet":{"id":"0"}},"namedSetOfFiles":{"files":[{"name":"a/0.intellij-info.txt","pathPrefix":["bazel-out","k8","bin"]},{"name":"a/a.jar","pathPrefix":["bazel-out","k8","bin"]}],"fileSets":[{"id":"1"}]}}
{"id":{"namedSet":{"id":"9"}},"namedSetOfFiles":{"files":[{"name":"a/liba.jar","pathPrefix":["bazel-out","k8","bin"]}]}}
{"id":{"targetCompleted":{"label":"//a:a","configuration":{"id":"cfg1"}}},"completed":{"success":true,"outputGroup":[{"name":"default","fileSets":[{"id":"9"}]}]}}
{"id":{"targetCompleted":{"label":"//a:a","aspect":"//.bazelbsp/config:aspect.bzl%intellij_aspect","configuration":{"id":"cfg1"}}},"completed":{"success":true,"outputGroup":[{"name":"intellij-info","fileSets":[{"id":"0"}]},{"name":"intellij-resolve-java","fileSets":[{"id":"9"}],"incomplete":true}]}}
{"id":{"targetCompleted":{"label":"//z:z","aspect":"//.bazelbsp/config:aspect.bzl%intellij_aspect","configuration":{"id":"cfg1"}}},"completed":{"success":true,"outputGroup":[{"name":"intellij-info","fileSets":[{"id":"3"},{"id":"missing"}]}]}}
{"id":{"actionCompleted":{"primaryOutput":"bazel-out/k8/bin/a/a.o","label":"//a:a","configuration":{"id":"cfg1"}}},"action":{"exitCode":1,"stderr":{"name":"stderr","uri":"file:///ob/execroot/_main/bazel-out/_tmp/actions/stderr-1"},"label":"//a:a","type":"CppCompile"}}
{"id":{"actionCompleted":{"primaryOutput":"bazel-out/k8/bin/a/ok.o","label":"//a:a"}},"action":{"success":true,"type":"CppCompile"}}
{"id":{"testResult":{"label":"//t:t","run":1,"shard":1,"attempt":1,"configuration":{"id":"cfg1"}}},"testResult":{"testActionOutput":[{"name":"test.log","uri":"file:///ob/execroot/_main/bazel-out/k8/testlogs/t/t/test.log"},{"name":"test.xml","uri":"file:///ob/execroot/_main/bazel-out/k8/testlogs/t/t/test.xml"}],"testAttemptDurationMillis":"431","status":"PASSED","cachedLocally":true}}
{"id":{"testSummary":{"label":"//t:t","configuration":{"id":"cfg1"}}},"testSummary":{"totalRunCount":1,"passed":[{"uri":"file:///ob/execroot/_main/bazel-out/k8/testlogs/t/t/test.log"}],"overallStatus":"PASSED"}}
{"id":{"unconfiguredLabel":{"label":"//nope:missing"}},"aborted":{"reason":"LOADING_FAILURE","description":"no such package 'nope'"}}
{"id":{"buildFinished":{}},"finished":{"finishTimeMillis":"2","exitCode":{"name":"BUILD_FAILURE","code":1}}}
{"id":{"buildMetrics":{}},"buildMetrics":{"actionSummary":{"actionsExecuted":"3"}}}
{"id":{"buildToolLogs":{}},"lastMessage":true,"buildToolLogs":{"log":[]}}
"#;

fn read_all(text: &str) -> (Vec<BepEvent>, BepModel) {
    let mut reader = BepReader::new();
    let events = reader.feed_full_text(text);
    assert_eq!(reader.invalid_lines(), 0);
    let mut model = BepModel::new();
    for e in &events {
        model.apply(e);
    }
    (events, model)
}

fn file(prefix: &[&str], name: &str, uri: Option<&str>) -> BepFile {
    BepFile {
        name: name.into(),
        uri: uri.map(str::to_string),
        path_prefix: prefix.iter().map(|s| s.to_string()).collect(),
        inline: None,
    }
}

#[test]
fn decodes_every_payload() {
    let (events, _) = read_all(ALL_PAYLOADS);
    let payloads: Vec<&Payload> = events.iter().map(|e| &e.payload).collect();
    assert_eq!(payloads.len(), 22);
    assert_eq!(
        payloads[0],
        &Payload::Started { command: "build".into(), build_tool_version: "8.2.0".into(), uuid: "u-1".into() }
    );
    assert_eq!(
        payloads[1],
        &Payload::OptionsParsed { cmd_line: vec!["--build_tag_filters=-slow".into(), "--keep_going".into()] }
    );
    assert_eq!(payloads[2], &Payload::Progress { stdout: "out".into(), stderr: "Analyzing: 2 targets\n".into() });
    assert_eq!(
        payloads[4],
        &Payload::Configuration {
            id: "cfg2".into(),
            mnemonic: "k8-opt-exec".into(),
            platform: "k8".into(),
            cpu: "k8".into(),
            is_tool: true
        }
    );
    assert_eq!(
        payloads[5],
        &Payload::TargetConfigured {
            label: "//a:a".into(),
            kind: Some("java_library".into()),
            tags: vec!["x".into(), "y".into()]
        }
    );
    assert_eq!(
        payloads[7],
        &Payload::NamedSet {
            id: "2".into(),
            files: vec![file(&["bazel-out", "k8", "bin"], "c/2.intellij-info.txt", None)],
            file_sets: vec!["3".into()]
        }
    );
    assert_eq!(
        payloads[12],
        &Payload::TargetCompleted {
            label: "//a:a".into(),
            aspect: Some("//.bazelbsp/config:aspect.bzl%intellij_aspect".into()),
            config: Some("cfg1".into()),
            success: true,
            output_groups: vec![
                ("intellij-info".into(), vec!["0".into()], false),
                ("intellij-resolve-java".into(), vec!["9".into()], true)
            ]
        }
    );
    assert_eq!(
        payloads[14],
        &Payload::ActionCompleted {
            label: Some("//a:a".into()),
            primary_output: Some("bazel-out/k8/bin/a/a.o".into()),
            success: false,
            exit_code: Some(1),
            stderr: Some(file(&[], "stderr", Some("file:///ob/execroot/_main/bazel-out/_tmp/actions/stderr-1"))),
            mnemonic: Some("CppCompile".into())
        }
    );
    match payloads[16] {
        Payload::TestResult { label, run, shard, attempt, status, cached, duration_ms, outputs } => {
            assert_eq!((label.as_str(), *run, *shard, *attempt), ("//t:t", 1, 1, 1));
            assert_eq!((*status, *cached, *duration_ms), (TestStatus::Passed, true, Some(431)));
            assert_eq!(outputs.len(), 2);
        }
        p => panic!("{p:?}"),
    }
    match payloads[17] {
        Payload::TestSummary { label, overall, total_run, failed, passed } => {
            assert_eq!((label.as_str(), *overall, *total_run), ("//t:t", TestStatus::Passed, 1));
            assert!(failed.is_empty());
            assert_eq!(passed.len(), 1);
        }
        p => panic!("{p:?}"),
    }
    assert_eq!(
        payloads[18],
        &Payload::Aborted {
            label: Some("//nope:missing".into()),
            reason: "LOADING_FAILURE".into(),
            description: "no such package 'nope'".into()
        }
    );
    assert_eq!(payloads[19], &Payload::Finished { exit_code: 1, exit_name: "BUILD_FAILURE".into() });
    assert_eq!(payloads[20], &Payload::Other("buildMetrics".into()));
    assert!(events[21].last);
    assert!(events[..21].iter().all(|e| !e.last));
}

#[test]
fn output_group_closure_over_multi_level_named_sets() {
    let (_, model) = read_all(ALL_PAYLOADS);
    let names: Vec<String> = model.output_group_files("intellij-info").into_iter().map(|f| f.name).collect();
    // BFS from {0 (//a:a aspect), 3, missing (//z:z)}: 0 → 1 → {2, 3}; each file once.
    assert_eq!(
        names,
        vec![
            "a/0.intellij-info.txt",
            "a/a.jar",
            "dep/3.intellij-info.txt",
            "b/1.intellij-info.txt",
            "c/2.intellij-info.txt"
        ]
    );
    let default: Vec<String> = model.output_group_files("default").into_iter().map(|f| f.name).collect();
    assert_eq!(default, vec!["a/liba.jar"]);
    assert!(model.output_group_files("nope").is_empty());
}

#[test]
fn model_queries() {
    let (_, model) = read_all(ALL_PAYLOADS);
    assert_eq!(model.root_labels(), vec!["//a:a".to_string(), "//z:z".to_string()]);
    assert_eq!(model.failed_actions().len(), 1, "successful actions are not retained");
    assert_eq!(model.test_results().len(), 1);
    assert_eq!(model.test_summaries().len(), 1);
    assert_eq!(model.exit(), Some((1, "BUILD_FAILURE".into())));
    assert_eq!(model.cmd_line().map(<[String]>::len), Some(2));
    assert!(matches!(model.started(), Some(Payload::Started { command, .. }) if command == "build"));
    assert_eq!(model.configurations().len(), 2);
    assert_eq!(
        model.configured_targets(),
        vec![("//a:a", Some("java_library"), &["x".to_string(), "y".to_string()][..])]
    );
    assert_eq!(
        model.test_xml_locations(EXEC_ROOT),
        vec![("//t:t".into(), 1, 1, 1, "/ob/execroot/_main/bazel-out/k8/testlogs/t/t/test.xml".into())]
    );
    assert_eq!(model.test_output_locations(EXEC_ROOT, "test.log").len(), 1);
}

#[test]
fn started_resets_the_model() {
    let (_, mut model) = read_all(ALL_PAYLOADS);
    model.apply(&BepEvent {
        payload: Payload::Started { command: "test".into(), build_tool_version: "8.2.0".into(), uuid: "u-2".into() },
        last: false,
    });
    assert!(model.root_labels().is_empty());
    assert!(model.output_group_files("intellij-info").is_empty());
    assert_eq!(model.exit(), None);
}

const SHARDED_RUNS: &str = r#"{"id":{"started":{}},"started":{"uuid":"u","buildToolVersion":"8.2.0","command":"test"}}
{"id":{"testResult":{"label":"//t:s","run":2,"shard":1,"attempt":1}},"testResult":{"testActionOutput":[{"name":"test.xml","uri":"file:///ob/execroot/_main/bazel-out/k8/testlogs/t/s/shard_1_of_2_run_2_of_2/test.xml"}],"status":"PASSED"}}
{"id":{"testResult":{"label":"//t:s","run":1,"shard":2,"attempt":1}},"testResult":{"testActionOutput":[{"name":"test.xml","uri":"file:///ob/execroot/_main/bazel-out/k8/testlogs/t/s/shard_2_of_2_run_1_of_2/test.xml"}],"status":"PASSED"}}
{"id":{"testResult":{"label":"//t:s","run":1,"shard":1,"attempt":1}},"testResult":{"testActionOutput":[{"name":"test.xml","uri":"file:///ob/execroot/_main/bazel-out/k8/testlogs/t/s/shard_1_of_2_run_1_of_2/test.xml"}],"status":"PASSED"}}
{"id":{"testResult":{"label":"//t:s","run":2,"shard":2,"attempt":1}},"testResult":{"testActionOutput":[{"name":"test.log","uri":"file:///x/test.log"},{"name":"test.xml","uri":"file:///ob/execroot/_main/bazel-out/k8/testlogs/t/s/shard_2_of_2_run_2_of_2/test.xml"}],"status":"FAILED"}}
{"id":{"testResult":{"label":"//t:f","run":1,"shard":1,"attempt":1}},"testResult":{"testActionOutput":[{"name":"test.xml","uri":"file:///ob/execroot/_main/bazel-out/k8/testlogs/t/f/test_attempts/attempt_1.xml"}],"status":"FAILED"}}
{"id":{"testResult":{"label":"//t:f","run":1,"shard":1,"attempt":2}},"testResult":{"testActionOutput":[{"name":"test.xml","uri":"file:///ob/execroot/_main/bazel-out/k8/testlogs/t/f/test.xml"}],"status":"PASSED"}}
{"id":{"testResult":{"label":"//t:remote","run":1,"shard":1,"attempt":1}},"testResult":{"testActionOutput":[{"name":"test.xml","uri":"bytestream://cache/blobs/abc/12"}],"status":"PASSED"}}
"#;

#[test]
fn test_xml_locations_sharded_runs_and_attempts() {
    let (_, model) = read_all(SHARDED_RUNS);
    let base = "/ob/execroot/_main/bazel-out/k8/testlogs/t";
    assert_eq!(
        model.test_xml_locations(EXEC_ROOT),
        vec![
            ("//t:f".into(), 1, 1, 1, format!("{base}/f/test_attempts/attempt_1.xml")),
            ("//t:f".into(), 1, 1, 2, format!("{base}/f/test.xml")),
            ("//t:s".into(), 1, 1, 1, format!("{base}/s/shard_1_of_2_run_1_of_2/test.xml")),
            ("//t:s".into(), 1, 2, 1, format!("{base}/s/shard_1_of_2_run_2_of_2/test.xml")),
            ("//t:s".into(), 2, 1, 1, format!("{base}/s/shard_2_of_2_run_1_of_2/test.xml")),
            ("//t:s".into(), 2, 2, 1, format!("{base}/s/shard_2_of_2_run_2_of_2/test.xml")),
        ]
    );
}

const FAILURES: &str = r#"{"id":{"started":{}},"started":{"uuid":"u","command":"build"}}
{"id":{"targetConfigured":{"label":"//skip:a"}},"aborted":{"reason":"NO_ANALYZE","description":"not analyzed"}}
{"id":{"targetCompleted":{"label":"//skip:b"}},"aborted":{"reason":"NO_BUILD","description":"not built"}}
{"id":{"testResult":{"label":"//skip:c"}},"aborted":{"reason":"SKIPPED","description":"skipped"}}
{"id":{"configuredLabel":{"label":"//nope:missing","configuration":{"id":"c"}}},"aborted":{"reason":"ANALYSIS_FAILURE","description":"no such package 'nope'"}}
{"id":{"targetConfigured":{"label":"//broken:dep"}},"children":[{"configuredLabel":{"label":"//nope:missing"}}],"aborted":{"reason":"ANALYSIS_FAILURE"}}
{"id":{"pattern":{"pattern":["//does/not/exist/..."]}},"aborted":{"reason":"LOADING_FAILURE","description":"no targets found beneath 'does/not/exist'"}}
{"id":{"targetCompleted":{"label":"//x:interrupted"}},"aborted":{"reason":"USER_INTERRUPTED","description":"interrupted"}}
{"id":{"targetConfigured":{"label":"//r:remote"}},"aborted":{"reason":"REMOTE_ENVIRONMENT_FAILURE","description":"remote down"}}
{"id":{"actionCompleted":{"primaryOutput":"bazel-out/k8/bin/a/silent.txt","label":"//a:silent"}},"action":{"exitCode":2,"type":"Genrule"}}
{"id":{"actionCompleted":{"primaryOutput":"bazel-out/k8/bin/a/parsable.o","label":"//a:parsable"}},"action":{"exitCode":1,"stderr":{"name":"stderr","contents":"YS9wLmM6MzoxOiBlcnJvcjogYmFkCg=="},"type":"CppCompile"}}
{"id":{"actionCompleted":{"primaryOutput":"bazel-out/k8/bin/a/unparsable.o","label":"//a:unparsable"}},"action":{"exitCode":1,"stderr":{"name":"stderr","contents":"c29tZXRoaW5nIHdlbnQgd3JvbmcK"},"type":"CppCompile"}}
{"id":{"actionCompleted":{"primaryOutput":"bazel-out/k8/bin/a/file.o","label":"//a:file"}},"action":{"exitCode":1,"stderr":{"name":"stderr","uri":"file:///ob/execroot/_main/bazel-out/_tmp/actions/stderr-7"},"type":"CppCompile"}}
{"id":{"buildFinished":{}},"finished":{"exitCode":{"name":"BUILD_FAILURE","code":1}}}
"#;

#[test]
fn failure_notes_follow_hg_rules() {
    let (_, model) = read_all(FAILURES);
    let notes = model.failure_notes();
    assert_eq!(
        notes,
        vec![
            (Some("//nope:missing".into()), "ANALYSIS_FAILURE: //nope:missing\nno such package 'nope'".into()),
            (
                Some("//does/not/exist/...".into()),
                "LOADING_FAILURE: //does/not/exist/...\nno targets found beneath 'does/not/exist'".into()
            ),
            (Some("//r:remote".into()), "REMOTE_ENVIRONMENT_FAILURE: //r:remote\nremote down".into()),
            (Some("//a:silent".into()), "//a:silent: action failure for bazel-out/k8/bin/a/silent.txt".into()),
            (
                Some("//a:unparsable".into()),
                "//a:unparsable: action failure for bazel-out/k8/bin/a/unparsable.o\nsomething went wrong".into()
            ),
            (Some("//a:file".into()), "//a:file: action failure for bazel-out/k8/bin/a/file.o".into()),
        ]
    );
    assert!(notes.iter().all(|(_, m)| !m.contains("NO_ANALYZE") && !m.contains("NO_BUILD") && !m.contains("SKIPPED")));
    assert!(WARNING_ABORT_REASONS.contains(&"REMOTE_ENVIRONMENT_FAILURE"));

    // With a reader the stderr file is inspected: parsable → no note, unparsable → note with the text.
    let parsable = |f: &BepFile| f.uri.as_ref().map(|_| "x/y.c:1:2: error: from file\n".to_string());
    let notes = model.failure_notes_with(&parsable);
    assert!(notes.iter().all(|(l, _)| l.as_deref() != Some("//a:file")));
    // Diagnostics only in generated files are dropped by `action_diagnostics`, so the note stays (with the text).
    let generated = |f: &BepFile| f.uri.as_ref().map(|_| "bazel-out/k8/bin/a/f.pb.cc:1:2: error: gen\n".to_string());
    assert!(
        model.action_diagnostics(&generated, "/ws", EXEC_ROOT).iter().all(|d| d.label.as_deref() != Some("//a:file"))
    );
    let notes = model.failure_notes_with(&generated);
    assert_eq!(
        notes.last(),
        Some(&(
            Some("//a:file".into()),
            "//a:file: action failure for bazel-out/k8/bin/a/file.o\nbazel-out/k8/bin/a/f.pb.cc:1:2: error: gen".into()
        ))
    );
    let unparsable = |f: &BepFile| f.uri.as_ref().map(|_| "\u{1b}[31mlinker crashed\u{1b}[0m\n".to_string());
    let notes = model.failure_notes_with(&unparsable);
    assert_eq!(
        notes.last(),
        Some(&(
            Some("//a:file".into()),
            "//a:file: action failure for bazel-out/k8/bin/a/file.o\nlinker crashed".into()
        ))
    );
}

#[test]
fn action_diagnostics_use_inline_and_reader() {
    let (_, model) = read_all(FAILURES);
    let read = |f: &BepFile| f.uri.as_ref().map(|_| "src/f.cc:9:3: warning: from file\n".to_string());
    let diags = model.action_diagnostics(&read, "/ws", EXEC_ROOT);
    assert_eq!(diags.len(), 2);
    assert_eq!((diags[0].path.as_str(), diags[0].line, diags[0].column), ("/ws/a/p.c", 3, Some(1)));
    assert_eq!(diags[0].label.as_deref(), Some("//a:parsable"));
    assert_eq!((diags[1].path.as_str(), diags[1].severity), ("/ws/src/f.cc", gd_core::Severity::Warning));
    assert_eq!(diags[1].label.as_deref(), Some("//a:file"));
}

#[test]
fn reader_incremental_growth_and_partial_lines() {
    let text = ALL_PAYLOADS;
    let mut whole = BepReader::new();
    let all = whole.feed_full_text(text);
    for step in [1usize, 5, 17, 100, 333] {
        let mut r = BepReader::new();
        let mut got = Vec::new();
        let mut end = 0;
        while end < text.len() {
            end = (end + step).min(text.len());
            while !text.is_char_boundary(end) {
                end += 1;
            }
            got.extend(r.feed_full_text(text.get(..end).unwrap()));
            // Re-reading the same prefix yields nothing new.
            assert!(r.feed_full_text(text.get(..end).unwrap()).is_empty());
        }
        assert_eq!(got, all, "step {step}");
        assert_eq!(r.consumed(), text.len());
    }
}

#[test]
fn reader_takes_complete_unterminated_last_line() {
    let mut r = BepReader::new();
    let line = r#"{"id":{"buildFinished":{}},"finished":{"exitCode":{"name":"SUCCESS"}}}"#;
    let events = r.feed_full_text(line);
    assert_eq!(events.len(), 1);
    assert_eq!(r.consumed(), line.len());
    // The newline arrives later: nothing new.
    assert!(r.feed_full_text(&format!("{line}\n")).is_empty());
    // A truncated object waits.
    let mut r = BepReader::new();
    assert!(r.feed_full_text(r#"{"id":{"buildFinished":{}},"finished":{"exitCode":{}"#).is_empty());
    assert_eq!(r.consumed(), 0);
}

#[test]
fn reader_restarts_on_rewritten_file() {
    let first = "{\"id\":{\"started\":{}},\"started\":{\"uuid\":\"a\",\"command\":\"build\"}}\n{\"id\":{\"buildFinished\":{}},\"finished\":{}}\n";
    let second = "{\"id\":{\"started\":{}},\"started\":{\"uuid\":\"b\",\"command\":\"test\"}}\n";
    let mut r = BepReader::new();
    assert_eq!(r.feed_full_text(first).len(), 2);
    // Shorter file: restart.
    let ev = r.feed_full_text(second);
    assert_eq!(ev.len(), 1);
    assert!(matches!(&ev[0].payload, Payload::Started { uuid, .. } if uuid == "b"));
    // Same length but different first line: restart too.
    let mut r = BepReader::new();
    r.feed_full_text(first);
    let other = first.replace("\"a\"", "\"z\"");
    assert_eq!(r.feed_full_text(&other).len(), 2);
}

#[test]
fn reader_counts_invalid_lines_and_skips_blank_ones() {
    let mut r = BepReader::new();
    let ev = r.feed_full_text("\n\nnot json\n[1]\n{\"id\":{\"workspace\":{}}}\r\n");
    assert_eq!(ev, vec![BepEvent { payload: Payload::Other("workspace".into()), last: false }]);
    assert_eq!(r.invalid_lines(), 2);
}

#[test]
fn file_paths() {
    assert_eq!(
        file_path(&file(&[], "x", Some("file:///ob/execroot/_main/bazel-out/a%20b/x%2Bc.txt")), EXEC_ROOT).as_deref(),
        Some("/ob/execroot/_main/bazel-out/a b/x+c.txt")
    );
    assert_eq!(file_path(&file(&[], "x", Some("file://localhost/tmp/x")), EXEC_ROOT).as_deref(), Some("/tmp/x"));
    assert_eq!(file_path(&file(&[], "x", Some("file:///C:/w/x.txt")), EXEC_ROOT).as_deref(), Some("C:/w/x.txt"));
    assert_eq!(file_path(&file(&[], "x", Some("file:///bad%zzescape")), EXEC_ROOT).as_deref(), Some("/bad%zzescape"));
    assert_eq!(
        file_path(&file(&["bazel-out", "k8", "bin"], "a/b.txt", None), EXEC_ROOT).as_deref(),
        Some("/ob/execroot/_main/bazel-out/k8/bin/a/b.txt")
    );
    assert_eq!(
        file_path(&file(&["bazel-out", "k8", "bin"], "a/b.txt", Some("bytestream://cache/blobs/1/2")), EXEC_ROOT)
            .as_deref(),
        Some("/ob/execroot/_main/bazel-out/k8/bin/a/b.txt")
    );
    assert_eq!(file_path(&file(&[], "test.xml", Some("bytestream://cache/blobs/1/2")), EXEC_ROOT), None);
    assert_eq!(
        file_path(&file(&[], "external/foo+/x.txt", None), EXEC_ROOT).as_deref(),
        Some("/ob/external/foo+/x.txt")
    );
    assert_eq!(
        file_path(&file(&[], "external/foo+/x.txt", None), "/weird/root").as_deref(),
        Some("/weird/root/external/foo+/x.txt")
    );
    let inline = BepFile { name: "stderr".into(), uri: None, path_prefix: vec![], inline: Some("x".into()) };
    assert_eq!(file_path(&inline, EXEC_ROOT), None);
    assert_eq!(file_path(&file(&["bazel-out"], "", None), EXEC_ROOT), None);
    assert_eq!(file_path(&file(&[], "a.txt", None), ""), None);
}

#[test]
fn test_status_names_roundtrip() {
    for s in [
        TestStatus::Passed,
        TestStatus::Flaky,
        TestStatus::Timeout,
        TestStatus::Failed,
        TestStatus::Incomplete,
        TestStatus::RemoteFailure,
        TestStatus::FailedToBuild,
        TestStatus::ToolHaltedBeforeTesting,
        TestStatus::NoStatus,
    ] {
        assert_eq!(TestStatus::from_bep_name(s.bep_name()), s);
    }
    assert_eq!(TestStatus::from_bep_name("WHATEVER"), TestStatus::NoStatus);
    assert!(TestStatus::Flaky.is_success() && !TestStatus::Failed.is_success());
}
