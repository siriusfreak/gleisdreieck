//! S11: sync diagnostics from failed actions and BEP failure notes (HG `BepServer`: errors are demoted to warnings
//! during sync), and grouping into [`FileDiags`].

use crate::{FileDiags, HostIo};
use gd_bep::diagnostics::{self, BuildDiag};
use gd_bep::{BepFile, BepModel, Payload};
use gd_core::{Severity, paths};
use gd_index::TargetIndex;
use std::collections::BTreeMap;

/// At most this many action stderr files are read (each read is ≤ 16 MiB; one tick).
const MAX_STDERR_FILES: usize = 64;
/// Total action stderr text held at once (D12: 64 files × 16 MiB would exceed the instance). Beyond it the stderr
/// stream parser's diagnostics are used instead.
const MAX_STDERR_BYTES: u64 = 8 << 20;

fn file_key(f: &BepFile) -> String {
    format!("{}\u{0}{}\u{0}{}", f.uri.as_deref().unwrap_or_default(), f.path_prefix.join("/"), f.name)
}

/// The result of S11.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct BuildFailures {
    /// Warnings (demoted errors) on source and BUILD files.
    pub diags: Vec<BuildDiag>,
    /// Errors before demotion (compiler errors + failure notes): the `errors` of `Outcome::Partial`.
    pub errors: u32,
    /// Failure notes whose label has no known BUILD file (logged only).
    pub unplaced: Vec<String>,
}

/// Diagnostics of a finished sync build: compiler messages of failed actions from their stderr files when `fs.read`
/// covers them (`stream` — the stderr stream parser's results — otherwise), plus `failure_notes` placed on the label's
/// BUILD file at its `name` line (from the index's query `location`).
pub(crate) fn build_failures(
    io: &mut dyn HostIo,
    model: &BepModel,
    workspace: &str,
    exec_root: &str,
    index: &TargetIndex,
    stream: Vec<BuildDiag>,
) -> BuildFailures {
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    let mut read_any = false;
    let mut denied = false;
    let mut budget = MAX_STDERR_BYTES;
    for p in model.failed_actions().into_iter().take(MAX_STDERR_FILES) {
        let Payload::ActionCompleted { stderr: Some(f), .. } = p else { continue };
        if f.inline.is_some() {
            read_any = true;
            continue;
        }
        let Some(path) = gd_bep::file_path(f, exec_root) else { continue };
        match io.stat_external(&path) {
            Ok(Some(n)) if n > budget => {
                // Too much text to hold: fall back to the stream parser (like a missing grant).
                denied = true;
                break;
            }
            Err(crate::IoError::Denied(_)) => {
                denied = true;
                continue;
            }
            _ => {}
        }
        match io.read_external(&path) {
            Ok(t) => {
                read_any = true;
                budget = budget.saturating_sub(u64::try_from(t.len()).unwrap_or(u64::MAX));
                texts.insert(file_key(f), t);
            }
            Err(crate::IoError::Denied(_)) => denied = true,
            Err(_) => {}
        }
    }
    let read = |f: &BepFile| texts.get(&file_key(f)).cloned();
    let mut out = BuildFailures::default();
    let mut diags = if read_any && !denied {
        model.action_diagnostics(&read, workspace, exec_root)
    } else {
        let mut s = stream;
        diagnostics::dedup(&mut s);
        s
    };
    out.errors = u32::try_from(diags.iter().filter(|d| d.severity == Severity::Error).count()).unwrap_or(u32::MAX);
    for (label, msg) in model.failure_notes_with(&read) {
        out.errors = out.errors.saturating_add(1);
        match label.as_deref().and_then(|l| build_location(index, workspace, l)) {
            Some((path, line)) => diags.push(BuildDiag {
                path,
                line,
                column: None,
                severity: Severity::Error,
                message: msg,
                label: label.clone(),
            }),
            None => out.unplaced.push(msg),
        }
    }
    for d in &mut diags {
        if d.severity == Severity::Error {
            d.severity = Severity::Warning;
        }
    }
    diagnostics::dedup(&mut diags);
    out.diags = diags;
    out
}

/// `(abs BUILD file, 1-based line)` of a label: its own query location, else the BUILD file of its package at line 1.
pub(crate) fn build_location(index: &TargetIndex, workspace: &str, label: &str) -> Option<(String, u32)> {
    if let Some(t) = index.get(label)
        && let Some(b) = &t.build_file
    {
        return Some((paths::join(workspace, b), t.build_line.unwrap_or(1)));
    }
    let display = gd_index::display_label(label);
    let pkg = display.strip_prefix("//")?.split_once(':').map_or("", |(p, _)| p);
    index.package(pkg).into_iter().find_map(|t| t.build_file.as_ref()).map(|b| (paths::join(workspace, b), 1))
}

/// Groups diagnostics per file (sorted by path; diagnostics in input order).
pub(crate) fn group(diags: Vec<BuildDiag>) -> Vec<FileDiags> {
    let mut by: BTreeMap<String, Vec<BuildDiag>> = BTreeMap::new();
    for d in diags {
        by.entry(d.path.clone()).or_default().push(d);
    }
    by.into_iter().map(|(path, diags)| FileDiags { path, diags }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeIo;
    use gd_bep::BepReader;

    fn model_of(lines: &[&str]) -> BepModel {
        let text = lines.join("\n") + "\n";
        let mut r = BepReader::new();
        let mut m = BepModel::new();
        for e in r.feed_full_text(&text) {
            m.apply(&e);
        }
        m
    }

    fn index() -> TargetIndex {
        let mut idx = TargetIndex::default();
        let mut t = gd_index::TargetSummary::new("//broken:fails", "genrule", gd_index::IndexSource::Query);
        t.build_file = Some("broken/BUILD.bazel".into());
        t.build_line = Some(4);
        idx.targets.push(t);
        idx.finish();
        idx
    }

    const ACTION: &str = r#"{"id":{"actionCompleted":{"primaryOutput":"bazel-out/k8/bin/broken/out.txt","label":"//broken:fails"}},"action":{"success":false,"exitCode":1,"stderr":{"name":"stderr","uri":"file:///e/stderr-1"},"type":"Genrule"}}"#;
    const ABORTED: &str = r#"{"id":{"targetConfigured":{"label":"//broken:other"}},"aborted":{"reason":"ANALYSIS_FAILURE","description":"missing input"}}"#;

    #[test]
    fn action_stderr_read_when_granted() {
        let mut io = FakeIo::new();
        io.grant("fs.read:/e");
        io.add_external_file("/e/stderr-1", "broken/x.c:3:5: error: boom\n");
        let f = build_failures(&mut io, &model_of(&[ACTION]), "/w", "/e", &index(), Vec::new());
        assert_eq!(f.errors, 1);
        assert_eq!(f.diags.len(), 1);
        assert_eq!(f.diags[0].path, "/w/broken/x.c");
        assert_eq!(f.diags[0].severity, Severity::Warning, "sync demotes errors");
    }

    #[test]
    fn oversized_action_stderr_falls_back_to_the_stream() {
        let mut io = FakeIo::new();
        io.grant("fs.read:/e");
        let big = "broken/x.c:3:5: error: boom\n".repeat((MAX_STDERR_BYTES as usize) / 20);
        io.add_external_file("/e/stderr-1", &big);
        let stream = vec![BuildDiag {
            path: "/w/s.c".into(),
            line: 2,
            column: None,
            severity: Severity::Error,
            message: "from the stream".into(),
            label: None,
        }];
        let f = build_failures(&mut io, &model_of(&[ACTION]), "/w", "/e", &index(), stream);
        assert!(f.diags.iter().any(|d| d.path == "/w/s.c"), "{:?}", f.diags);
        assert!(!f.diags.iter().any(|d| d.path == "/w/broken/x.c"));
    }

    #[test]
    fn notes_without_grant_use_the_stream_and_build_files() {
        let mut io = FakeIo::new();
        let stream = vec![BuildDiag {
            path: "/w/a.c".into(),
            line: 1,
            column: None,
            severity: Severity::Error,
            message: "e".into(),
            label: None,
        }];
        let f = build_failures(&mut io, &model_of(&[ACTION, ABORTED]), "/w", "/e", &index(), stream);
        // The stream diagnostic + the unparsed action note on //broken:fails' BUILD file line 4; the abort of an
        // unknown label in the same package lands on that BUILD file's first line.
        assert_eq!(f.errors, 3);
        let at: Vec<(&str, u32)> = f.diags.iter().map(|d| (d.path.as_str(), d.line)).collect();
        assert!(at.contains(&("/w/a.c", 1)));
        assert!(at.contains(&("/w/broken/BUILD.bazel", 4)));
        assert!(at.contains(&("/w/broken/BUILD.bazel", 1)));
        assert!(f.diags.iter().all(|d| d.severity == Severity::Warning));
        let g = group(f.diags);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].path, "/w/a.c");
    }

    #[test]
    fn unknown_packages_are_unplaced() {
        let mut io = FakeIo::new();
        let aborted = ABORTED.replace("//broken:other", "//nowhere:x");
        let f = build_failures(&mut io, &model_of(&[&aborted]), "/w", "/e", &index(), Vec::new());
        assert_eq!(f.unplaced.len(), 1);
        assert!(f.diags.is_empty());
    }
}
