//! buildifier formatting through `MockHost::on_process` (docs/DESIGN.md §5.3 acceptance 3, 13a; §4.8).

use super::*;
use openidea_plugin::language_features::LanguageFeatures;
use openidea_plugin::mock::MockHost;
use openidea_plugin::{Position, ProcessOutput};
use std::cell::RefCell;
use std::rc::Rc;

const OPTS: FormatOptions = FormatOptions { tab_size: 4, insert_spaces: true };

fn doc(path: &str, text: &str) -> Document {
    Document { path: path.into(), language: "starlark".into(), version: 1, text: text.into() }
}

/// A host granting buildifier (MockHost::install grants only the capabilities that take no value).
fn granted() -> MockHost {
    MockHost::install().with_capabilities(&["project.read", "events", "storage", CAPABILITY])
}

fn ok(stdout: &str) -> Result<ProcessOutput, Error> {
    Ok(ProcessOutput { status: Some(0), stdout: stdout.into(), stderr: String::new() })
}

/// Applies SDK edits (UTF-16 positions) to `text`.
fn apply(text: &str, edits: &[TextEdit]) -> String {
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    let mut byte: Vec<(TextRange, &str)> = edits.iter().map(|e| (t.text_range(e.range), e.text.as_str())).collect();
    byte.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    let mut out = text.to_string();
    for (r, s) in byte {
        out.replace_range(r.as_usize(), s);
    }
    out
}

/// A buildifier that records its stdin and answers `stdout`.
fn fake_buildifier(mock: &MockHost, stdout: &'static str) -> Rc<RefCell<Vec<String>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let s = seen.clone();
    mock.on_process(PROGRAM, move |_args, stdin| {
        s.borrow_mut().push(stdin.unwrap_or_default().to_string());
        ok(stdout)
    });
    seen
}

#[test]
fn formats_the_whole_document_with_one_minimal_edit() {
    let mock = granted();
    let before = "load(\"//:defs.bzl\", \"x\")\n\ncc_library(name='a',srcs=[\"a.cc\"])\n";
    let after = "load(\"//:defs.bzl\", \"x\")\n\ncc_library(\n    name = \"a\",\n    srcs = [\"a.cc\"],\n)\n";
    let stdin = fake_buildifier(&mock, after);
    let mut p = Gleisdreieck::default();
    let d = doc("/project/pkg/BUILD.bazel", before);
    // Through the exported trait (exports.rs delegates to `editor::format::format`).
    let edits = LanguageFeatures::format(&mut p, &d, None, OPTS).unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].range.start, Position::new(2, 11), "the unchanged prefix is kept");
    assert_eq!(apply(before, &edits), after);
    assert_eq!(stdin.borrow().as_slice(), [before.to_string()]);
    let runs = mock.process_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].program, "buildifier");
    assert_eq!(runs[0].args, ["--path=pkg/BUILD.bazel", "--type=auto"]);
    assert_eq!(runs[0].cwd.as_deref(), Some("/project"), "cwd = project root (.buildifier.json)");
}

#[test]
fn a_range_request_still_formats_the_whole_document() {
    let mock = granted();
    fake_buildifier(&mock, "x = 1\ny = 2\n");
    let mut p = Gleisdreieck::default();
    let d = doc("/project/defs.bzl", "x=1\ny=2\n");
    let sel = Range::new(Position::new(1, 0), Position::new(1, 3));
    let edits = format(&mut p, &d, Some(sel), OPTS).unwrap();
    assert_eq!(apply(&d.text, &edits), "x = 1\ny = 2\n");
    assert_eq!(mock.process_runs()[0].args, ["--path=defs.bzl", "--type=auto"]);
}

#[test]
fn unchanged_or_empty_output_gives_no_edits() {
    let mock = granted();
    let text = "x = 1\n";
    fake_buildifier(&mock, "x = 1\n");
    let mut p = Gleisdreieck::default();
    assert!(format(&mut p, &doc("/project/a.bzl", text), None, OPTS).unwrap().is_empty());
    fake_buildifier(&mock, "");
    assert!(format(&mut p, &doc("/project/a.bzl", text), None, OPTS).unwrap().is_empty());
}

#[test]
fn a_failure_reports_the_first_stderr_line() {
    let mock = granted();
    mock.on_process(PROGRAM, |_, _| {
        Ok(ProcessOutput {
            status: Some(1),
            stdout: String::new(),
            stderr: "\n  <stdin>:3:7: syntax error near )\nmore details\n".into(),
        })
    });
    let mut p = Gleisdreieck::default();
    let err = format(&mut p, &doc("/project/BUILD", "x = (\n"), None, OPTS).unwrap_err();
    assert_eq!(err, Error::Failed("<stdin>:3:7: syntax error near )".into()));
    mock.on_process(PROGRAM, |_, _| Ok(ProcessOutput { status: Some(4), stdout: "x".into(), stderr: String::new() }));
    let err = format(&mut p, &doc("/project/BUILD", "x = 1\n"), None, OPTS).unwrap_err();
    assert_eq!(err, Error::Failed("buildifier failed (exit code 4)".into()));
    mock.on_process(PROGRAM, |_, _| Ok(ProcessOutput { status: None, stdout: String::new(), stderr: String::new() }));
    let err = format(&mut p, &doc("/project/BUILD", "x = 1\n"), None, OPTS).unwrap_err();
    assert_eq!(err, Error::Failed("buildifier was killed".into()));
    // A host error (e.g. buildifier not installed) is passed through.
    mock.on_process(PROGRAM, |_, _| Err(Error::NotFound("buildifier".into())));
    assert_eq!(format(&mut p, &doc("/project/BUILD", ""), None, OPTS), Err(Error::NotFound("buildifier".into())));
}

#[test]
fn a_rejected_auto_type_is_retried_with_the_file_name_type() {
    let mock = granted();
    mock.on_process(PROGRAM, |args, _| {
        if args.iter().any(|a| a == "--type=auto") {
            Ok(ProcessOutput {
                status: Some(2),
                stdout: String::new(),
                stderr: "buildifier: unrecognized input type auto; valid types are build, bzl, workspace, default\n"
                    .into(),
            })
        } else {
            ok("module(name = \"m\")\n")
        }
    });
    let mut p = Gleisdreieck::default();
    let d = doc("/project/MODULE.bazel", "module(name='m')\n");
    let edits = format(&mut p, &d, None, OPTS).unwrap();
    assert_eq!(apply(&d.text, &edits), "module(name = \"m\")\n");
    let runs = mock.process_runs();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].args, ["--path=MODULE.bazel", "--type=module"]);
    // A syntax error is not retried.
    mock.on_process(PROGRAM, |_, _| {
        Ok(ProcessOutput { status: Some(1), stdout: String::new(), stderr: "<stdin>:1:1: syntax error\n".into() })
    });
    assert!(format(&mut p, &d, None, OPTS).is_err());
    assert_eq!(mock.process_runs().len(), 3);
}

#[test]
fn without_the_grant_formatting_is_denied_and_notified_once() {
    let mock = MockHost::install().with_capabilities(&["project.read", "events", "storage"]);
    let mut p = Gleisdreieck::default();
    let d = doc("/project/BUILD", "x=1\n");
    DENIED_NOTIFIED.with(|n| n.set(false));
    for _ in 0..3 {
        assert_eq!(format(&mut p, &d, None, OPTS), Err(Error::Denied(CAPABILITY.into())));
    }
    let sent = mock.project_notifications();
    assert_eq!(sent.len(), 1, "one notification per instance");
    assert_eq!(sent[0].0, "/project");
    assert_eq!(sent[0].1.actions, [NotificationAction::new("Grant access", GRANT_COMMAND)]);
    assert!(mock.process_runs().is_empty(), "the mock refuses before running");
}

#[test]
fn another_refusal_is_returned_without_the_grant_notification() {
    let mock = granted();
    mock.on_process(PROGRAM, |_, _| Err(Error::Denied("project is not trusted".into())));
    let mut p = Gleisdreieck::default();
    DENIED_NOTIFIED.with(|n| n.set(false));
    let d = doc("/project/BUILD", "x=1\n");
    assert_eq!(format(&mut p, &d, None, OPTS), Err(Error::Denied("project is not trusted".into())));
    assert!(mock.project_notifications().is_empty(), "[Grant access] cannot help in Restricted Mode");
    assert!(mock.notifications().is_empty() && mock.notifications_with_actions().is_empty());
    assert!(!DENIED_NOTIFIED.with(Cell::get), "a later missing grant is still notified");
}

#[test]
fn other_languages_are_not_formatted() {
    let mock = granted();
    fake_buildifier(&mock, "changed\n");
    let mut p = Gleisdreieck::default();
    for lang in ["bazelrc", "bazelproject", "bazelversion", "java"] {
        let mut d = doc("/project/.bazelrc", "build --x\n");
        d.language = lang.into();
        assert_eq!(format(&mut p, &d, None, OPTS), Ok(Vec::new()));
    }
    assert!(mock.process_runs().is_empty());
}

#[test]
fn a_document_outside_every_project_uses_the_file_name_type() {
    let mock = granted();
    fake_buildifier(&mock, "x = 1\n");
    let mut p = Gleisdreieck::default();
    let edits = format(&mut p, &doc("/elsewhere/lib/rules.bzl", "x=1\n"), None, OPTS).unwrap();
    assert_eq!(edits.len(), 1);
    let runs = mock.process_runs();
    assert_eq!(runs[0].args, ["--path=rules.bzl", "--type=bzl"]);
    assert_eq!(runs[0].cwd, None);
}

#[test]
fn edits_use_utf16_columns() {
    let mock = granted();
    // "é" is 2 UTF-8 bytes / 1 UTF-16 unit, "😀" 4 bytes / 2 units.
    fake_buildifier(&mock, "x = \"é😀\"  # ok\n");
    let mut p = Gleisdreieck::default();
    let before = "x = \"é😀\" # ok\n";
    let edits = format(&mut p, &doc("/project/a.bzl", before), None, OPTS).unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].range.start, Position::new(0, 10));
    assert_eq!(apply(before, &edits), "x = \"é😀\"  # ok\n");
    // CRLF input normalised to LF.
    fake_buildifier(&mock, "a = 1\nb = 2\n");
    let before = "a = 1\r\nb = 2\r\n";
    let edits = format(&mut p, &doc("/project/a.bzl", before), None, OPTS).unwrap();
    assert_eq!(apply(before, &edits), "a = 1\nb = 2\n");
}

#[test]
fn minimal_edits() {
    assert_eq!(minimal_edit("abc", "abc"), None);
    let e = minimal_edit("abcdef", "abXYef").unwrap();
    assert_eq!((e.range, e.text.as_str()), (TextRange::new(2, 4), "XY"));
    let e = minimal_edit("aaa", "aaaa").unwrap();
    assert_eq!((e.range, e.text.as_str()), (TextRange::new(3, 3), "a"));
    let e = minimal_edit("abc\n", "").unwrap();
    assert_eq!((e.range, e.text.as_str()), (TextRange::new(0, 4), ""));
    // A shared leading byte of different characters is not split: é = C3 A9, è = C3 A8.
    let e = minimal_edit("xé", "xè").unwrap();
    assert_eq!((e.range, e.text.as_str()), (TextRange::new(1, 3), "è"));
    // A shared trailing byte (UTF-8 continuation 0x80) is not split either: À = C3 80, ŀ = C5 80.
    let e = minimal_edit("À!", "ŀ!").unwrap();
    assert_eq!((e.range, e.text.as_str()), (TextRange::new(0, 2), "ŀ"));
    // CRLF pairs of the document are never split.
    let e = minimal_edit("a\r\nb\r\n", "a\nb\n").unwrap();
    assert_eq!((e.range, e.text.as_str()), (TextRange::new(1, 6), "\nb\n"));
    let e = minimal_edit("a\r\n", "a\r\r\n").unwrap();
    assert_eq!((e.range, e.text.as_str()), (TextRange::new(1, 3), "\r\r\n"));
    for (a, b) in [("", "x"), ("x", ""), ("ab", "ba"), ("é😀é", "😀"), ("ab\r\n", "ab\n"), ("\r\n", "\n\r\n")] {
        let e = minimal_edit(a, b).unwrap();
        let mut s = a.to_string();
        s.replace_range(e.range.as_usize(), &e.text);
        assert_eq!(s, b, "{a:?} → {b:?}");
    }
}

#[test]
fn file_types() {
    assert_eq!(type_of("BUILD"), "build");
    assert_eq!(type_of("BUILD.bazel"), "build");
    assert_eq!(type_of("MODULE.bazel"), "module");
    assert_eq!(type_of("WORKSPACE"), "workspace");
    assert_eq!(type_of("WORKSPACE.bazel"), "workspace");
    assert_eq!(type_of("defs.bzl"), "bzl");
    assert_eq!(type_of("x.star"), "bzl");
    assert_eq!(type_of("REPO.bazel"), "default");
    assert_eq!(args(Some("a/BUILD"), "auto"), ["--path=a/BUILD", "--type=auto"]);
    assert_eq!(args(None, "bzl"), ["--type=bzl"]);
    assert!(auto_type_rejected("buildifier: unrecognized input type auto"));
    assert!(!auto_type_rejected("<stdin>:1:1: syntax error near auto"));
}
