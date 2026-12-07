//! Sync diagnostics (S11, DESIGN.md §4.2.2; DESIGN-v3-daemon §4.4): compiler messages of failed aspect actions and
//! BEP failure notes placed on the label's BUILD file (located through the T1 index instead of v2.1's query index),
//! errors demoted to warnings during sync (HG `BepServer`), grouped per file and split into event parts of ≤ 500 files
//! / ≤ 256 KiB. A port of gd-engine's crate-private `sync/diags.rs` with native file reads.

use gd_bep::diagnostics::{self, BuildDiag};
use gd_bep::{BepFile, BepModel, Payload};
use gd_core::{Severity, paths};
use gd_proto::FileDiags;
use gd_store::Snapshot;
use std::collections::BTreeMap;

/// At most this many action stderr files are read.
const MAX_STDERR_FILES: usize = 64;
/// Total action stderr text held at once; beyond it the stderr stream parser's diagnostics are used.
const MAX_STDERR_BYTES: u64 = 8 << 20;
/// Files per `Diagnostics` part (§4.4).
pub const PART_FILES: usize = 500;
/// Bytes per `Diagnostics` part (§4.4).
pub const PART_BYTES: usize = 256 << 10;

fn file_key(f: &BepFile) -> String {
    format!("{}\u{0}{}\u{0}{}", f.uri.as_deref().unwrap_or_default(), f.path_prefix.join("/"), f.name)
}

/// The result of S11 for one build.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildFailures {
    /// Warnings (demoted errors) on source and BUILD files.
    pub diags: Vec<BuildDiag>,
    /// Errors before demotion (the `errors` of `Outcome::Partial`).
    pub errors: u32,
    /// Failure notes whose label has no known BUILD file (logged only).
    pub unplaced: Vec<String>,
}

impl BuildFailures {
    /// Adds another shard's failures.
    pub fn extend(&mut self, other: BuildFailures) {
        self.diags.extend(other.diags);
        self.errors = self.errors.saturating_add(other.errors);
        self.unplaced.extend(other.unplaced);
    }
}

/// `(abs BUILD file, 1-based line)` of a label from the index: its own location, else its package's BUILD file at line
/// 1.
pub fn build_location(snap: Option<&Snapshot>, workspace: &str, label: &str) -> Option<(String, u32)> {
    let snap = snap?;
    let display = gd_index::display_label(label);
    if let Some(id) = snap.target_id(&display).or_else(|| snap.target_id(label))
        && let Ok(b) = snap.brief(id)
        && let Some(f) = &b.build_file
    {
        return Some((paths::join(workspace, f), b.line.filter(|l| *l > 0).unwrap_or(1)));
    }
    let rest = display.strip_prefix("//")?;
    let pkg = rest.split_once(':').map_or(rest, |(p, _)| p);
    let pid = snap.package("", pkg)?;
    let page =
        snap.package_targets(pid, &gd_index::KindFilter::Any, &gd_index::PageReq { cursor: None, limit: 1 }).ok()?;
    page.items.first().and_then(|t| t.build_file.clone()).map(|b| (paths::join(workspace, &b), 1))
}

/// Diagnostics of a finished sync build (v2.1 `build_failures`): compiler messages of failed actions from their stderr
/// files (the `stream` parser's results when they are too large), plus failure notes on BUILD files.
pub fn build_failures(
    model: &BepModel,
    workspace: &str,
    exec_root: &str,
    snap: Option<&Snapshot>,
    stream: Vec<BuildDiag>,
) -> BuildFailures {
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    let mut read_any = false;
    let mut too_much = false;
    let mut budget = MAX_STDERR_BYTES;
    for p in model.failed_actions().into_iter().take(MAX_STDERR_FILES) {
        let Payload::ActionCompleted { stderr: Some(f), .. } = p else { continue };
        if f.inline.is_some() {
            read_any = true;
            continue;
        }
        let Some(path) = gd_bep::file_path(f, exec_root) else { continue };
        if let Ok(m) = std::fs::metadata(&path)
            && m.len() > budget
        {
            too_much = true;
            break;
        }
        if let Ok(t) = std::fs::read_to_string(&path) {
            read_any = true;
            budget = budget.saturating_sub(u64::try_from(t.len()).unwrap_or(u64::MAX));
            texts.insert(file_key(f), t);
        }
    }
    let read = |f: &BepFile| texts.get(&file_key(f)).cloned();
    let mut out = BuildFailures::default();
    let mut diags = if read_any && !too_much {
        model.action_diagnostics(&read, workspace, exec_root)
    } else {
        let mut s = stream;
        diagnostics::dedup(&mut s);
        s
    };
    out.errors = u32::try_from(diags.iter().filter(|d| d.severity == Severity::Error).count()).unwrap_or(u32::MAX);
    for (label, msg) in model.failure_notes_with(&read) {
        out.errors = out.errors.saturating_add(1);
        match label.as_deref().and_then(|l| build_location(snap, workspace, l)) {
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

/// Groups diagnostics per file (sorted by path; diagnostics in input order) as wire values.
pub fn group(diags: Vec<BuildDiag>) -> Vec<FileDiags> {
    let mut by: BTreeMap<String, Vec<BuildDiag>> = BTreeMap::new();
    for d in diags {
        by.entry(d.path.clone()).or_default().push(d);
    }
    by.into_iter().map(|(path, diags)| FileDiags { path, diags: diags.into_iter().map(Into::into).collect() }).collect()
}

/// Splits a set into parts of ≤ [`PART_FILES`] files and ≤ [`PART_BYTES`] serialised bytes (always ≥ 1 part, so
/// an empty set still clears).
pub fn split_parts(files: Vec<FileDiags>) -> Vec<Vec<FileDiags>> {
    let mut parts: Vec<Vec<FileDiags>> = vec![Vec::new()];
    let mut size = 0usize;
    for f in files {
        let n = serde_json::to_vec(&f).map_or(0, |v| v.len());
        let full = parts.last().is_some_and(|p| !p.is_empty() && (p.len() >= PART_FILES || size + n > PART_BYTES));
        if full {
            parts.push(Vec::new());
            size = 0;
        }
        size += n;
        if let Some(p) = parts.last_mut() {
            p.push(f);
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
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

    const ABORTED: &str = r#"{"id":{"targetConfigured":{"label":"//broken:other"}},"aborted":{"reason":"ANALYSIS_FAILURE","description":"missing input"}}"#;

    #[test]
    fn notes_without_index_are_unplaced_and_errors_demoted() {
        let stream = vec![BuildDiag {
            path: "/w/a.c".into(),
            line: 1,
            column: None,
            severity: Severity::Error,
            message: "e".into(),
            label: None,
        }];
        let f = build_failures(&model_of(&[ABORTED]), "/w", "/e", None, stream);
        assert_eq!(f.errors, 2);
        assert_eq!(f.unplaced.len(), 1);
        assert!(f.diags.iter().all(|d| d.severity == Severity::Warning));
        let g = group(f.diags);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].path, "/w/a.c");
    }

    #[test]
    fn parts_are_bounded() {
        let files: Vec<FileDiags> =
            (0..1200).map(|i| FileDiags { path: format!("/w/f{i}"), diags: Vec::new() }).collect();
        let parts = split_parts(files);
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.len() <= PART_FILES));
        assert_eq!(split_parts(Vec::new()).len(), 1);
    }
}
