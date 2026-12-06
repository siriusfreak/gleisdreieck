//! `.bazelversion` editor features (docs/DESIGN.md §4.9; 13a-2): glue to `gd_bazelrc::version`.
//!
//! - highlights: fork prefix (`namespace`), `/`, version (`number` for SemVer, `constant` for bazelisk keywords).
//! - diagnostics: empty file / first line, content bazelisk cannot use, extra lines (`version::diagnostics`).
//! - completion (first line only): the bazelisk keywords `latest`, `latest-1`, `last_green`, `last_rc`, `rolling` and
//!   the Bazel release of the last sync (`bazel info release`) when the engine knows it. "Newer version available"
//!   needs the network and is Later (D25).

use super::projectview::common::{self, HostCtx};
use crate::convert::Text;
use crate::state::Gleisdreieck;
use gd_core::{LineIndex, TextRange};
use openidea_plugin::providers::{CompletionItem, CompletionKind, Document};
use openidea_plugin::syntax;
use openidea_plugin::{Diagnostic, Position};

/// bazelisk's version keywords with their meaning.
const KEYWORDS: &[(&str, &str)] = &[
    ("latest", "the latest Bazel release"),
    ("latest-1", "the release before the latest one"),
    ("last_green", "the last commit that passed Bazel's CI"),
    ("last_rc", "the latest release candidate"),
    ("rolling", "the latest rolling release"),
];

fn to32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Syntax-provider highlights.
pub fn highlights(_p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Token> {
    common::tokens(text, gd_bazelrc::version::highlights(text))
}

fn item(label: &str, detail: &str, sort: &str, replace: openidea_plugin::Range) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        detail: Some(detail.to_string()),
        kind: Some(CompletionKind::Value),
        insert_text: label.to_string(),
        snippet: false,
        replace: Some(replace),
        sort_text: Some(sort.to_string()),
        filter_text: None,
        documentation: None,
        additional_edits: Vec::new(),
    }
}

/// The `.bazelversion` spelling bazelisk downloads for a `bazel info release`: release candidates without a dash
/// (`9.0.0rc2`, the name of the release on releases.bazel.build), rolling releases with it (`9.0.0-pre.20250105.2`);
/// other suffixes of local or packaged builds (`8.2.1-homebrew`) are not downloadable, so only the numbers are kept.
fn bazelisk_version(v: &gd_core::BazelVersion) -> String {
    let base = format!("{}.{}.{}", v.major, v.minor, v.patch);
    match v.pre.as_deref() {
        Some(rc) if rc.strip_prefix("rc").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) => {
            format!("{base}{rc}")
        }
        Some(pre) if pre.starts_with("pre.") => format!("{base}-{pre}"),
        _ => base,
    }
}

/// Completion on the first line: the synced Bazel release first, then the bazelisk keywords. The typed text from
/// the start of the line (after leading blanks and a byte-order mark) is replaced.
pub fn completion(p: &mut Gleisdreieck, doc: &Document, at: Position, _trigger: Option<&str>) -> Vec<CompletionItem> {
    let text = doc.text.as_str();
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    let off = t.offset(at) as usize;
    if li.line_of(to32(off)) != 0 {
        return Vec::new();
    }
    let line = text.get(..off).unwrap_or("");
    let body = line.trim_start_matches('\u{feff}');
    let start = off - body.trim_start().len();
    let typed = text.get(start..off).unwrap_or("");
    if typed.contains('/') || typed.contains(char::is_whitespace) {
        return Vec::new();
    }
    let replace = t.range(TextRange::new(to32(start), to32(off)));
    let mut out = Vec::new();
    let ctx = HostCtx::of(p, &doc.path);
    let release = ctx.root.as_deref().and_then(|r| p.engine.project(r)).and_then(|s| s.info.as_ref()?.release.clone());
    if let Some(v) = release {
        out.push(item(&bazelisk_version(&v), "the Bazel release of the last sync", "0", replace));
    }
    out.extend(KEYWORDS.iter().enumerate().map(|(i, (k, d))| item(k, d, &format!("1{i}"), replace)));
    out
}

/// Diagnostics for unparsable content.
pub fn diagnostics(_p: &mut Gleisdreieck, doc: &Document) -> Vec<Diagnostic> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    gd_bazelrc::version::diagnostics(&doc.text).iter().map(|d| crate::convert::diagnostic(&t, d)).collect()
}

#[cfg(test)]
#[allow(clippy::string_slice)]
mod tests {
    use super::*;
    use openidea_plugin::Severity;
    use openidea_plugin::mock::MockHost;

    fn doc(text: &str) -> Document {
        Document {
            path: "/project/.bazelversion".into(),
            language: "bazelversion".into(),
            version: 1,
            text: text.into(),
        }
    }

    #[test]
    fn highlights_split_fork_and_version() {
        let _mock = MockHost::install();
        let mut p = Gleisdreieck::default();
        let text = "JetBrains/8.2.1-jb_1\n";
        let hl = highlights(&mut p, text);
        let kinds: Vec<(&str, syntax::Highlight)> = hl.iter().map(|t| (&text[t.range.clone()], t.kind)).collect();
        assert_eq!(
            kinds,
            [
                ("JetBrains", syntax::Highlight::Namespace),
                ("/", syntax::Highlight::Punctuation),
                ("8.2.1-jb_1", syntax::Highlight::Number)
            ]
        );
        let hl = highlights(&mut p, "last_green");
        assert_eq!(hl[0].kind, syntax::Highlight::Constant);
        assert!(highlights(&mut p, "").is_empty());
    }

    #[test]
    fn fixtures_match_the_crate_goldens() {
        let _mock = MockHost::install();
        let mut p = Gleisdreieck::default();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/editor/bazelversion");
        for name in ["empty", "fork", "invalid", "latest"] {
            let text = std::fs::read_to_string(dir.join(format!("{name}.bazelversion"))).unwrap();
            let ds = diagnostics(&mut p, &doc(&text));
            let expected = gd_bazelrc::version::diagnostics(&text);
            assert_eq!(ds.len(), expected.len(), "{name}");
            for (d, e) in ds.iter().zip(&expected) {
                assert_eq!(d.code.as_deref(), Some(e.code.as_str()), "{name}");
                assert_eq!(d.message, e.message, "{name}");
            }
        }
    }

    #[test]
    fn diagnostics_report_invalid_and_extra_lines() {
        let _mock = MockHost::install();
        let mut p = Gleisdreieck::default();
        let ds = diagnostics(&mut p, &doc("8.2.0 beta\n"));
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].severity, Severity::Error);
        assert_eq!(ds[0].range.start, Position::new(0, 0));
        assert_eq!(ds[0].range.end, Position::new(0, 10));
        let ds = diagnostics(&mut p, &doc("8.2.0\n7.0.0\n"));
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].severity, Severity::Info);
        assert_eq!(ds[0].range.start, Position::new(1, 0));
        assert!(diagnostics(&mut p, &doc("8.2.0\n")).is_empty());
        assert_eq!(diagnostics(&mut p, &doc("")).len(), 1);
    }

    #[test]
    fn completion_offers_keywords_on_the_first_line_only() {
        let _mock = MockHost::install();
        let mut p = Gleisdreieck::default();
        let items = completion(&mut p, &doc("la"), Position::new(0, 2), None);
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["latest", "latest-1", "last_green", "last_rc", "rolling"]);
        let r = items[0].replace.unwrap();
        assert_eq!((r.start, r.end), (Position::new(0, 0), Position::new(0, 2)));
        // Leading blanks are kept; a fork prefix or a second line gets nothing.
        let items = completion(&mut p, &doc("  8"), Position::new(0, 3), None);
        assert_eq!(items[0].replace.unwrap().start, Position::new(0, 2));
        assert!(completion(&mut p, &doc("JetBrains/8"), Position::new(0, 11), None).is_empty());
        assert!(completion(&mut p, &doc("8.2.0\n"), Position::new(1, 0), None).is_empty());
        assert_eq!(completion(&mut p, &doc("\u{feff}"), Position::new(0, 1), None).len(), KEYWORDS.len());
    }

    #[test]
    fn the_synced_release_is_spelled_the_way_bazelisk_downloads_it() {
        let v = |s: &str| bazelisk_version(&gd_core::BazelVersion::parse(s).unwrap());
        assert_eq!(v("release 8.2.1"), "8.2.1");
        assert_eq!(v("release 9.0.0rc2"), "9.0.0rc2");
        assert_eq!(v("release 9.0.0-pre.20250105.2"), "9.0.0-pre.20250105.2");
        assert_eq!(v("release 8.2.1-homebrew"), "8.2.1");
        assert_eq!(v("release 7.4"), "7.4.0");
    }
}
