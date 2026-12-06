//! The `.bazelversion` language (hirschgarten `BazelVersionLiteral.kt`; bazelisk syntax `[fork/]version` on the first
//! line, version = `latest`, `latest-N`, `last_green`, `last_rc`, `rolling`, a SemVer or anything else bazelisk
//! understands, e.g. `7.x` or `9.0.0rc2`).

use gd_core::{BazelVersion, Diag, Severity, TextRange};

/// The version part of a `.bazelversion`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionSpec {
    /// `MAJOR.MINOR.PATCH[-pre]` (IntelliJ `SemVer.parseFromText` rules: `9.0.0rc2` is [`VersionSpec::Other`]).
    Semver(BazelVersion),
    /// `latest` (`None`) or `latest-N`.
    Latest(Option<u32>),
    LastGreen,
    LastRc,
    Rolling,
    Other(String),
}

/// A parsed `.bazelversion`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BazelVersionFile {
    /// `JetBrains` in `JetBrains/8.2.1-jb_1`.
    pub fork: Option<String>,
    pub spec: VersionSpec,
    /// The trimmed literal on the first line (fork included).
    pub range: TextRange,
}

/// Diagnostic codes.
pub mod codes {
    pub const EMPTY: &str = "bazelversion_empty";
    pub const INVALID: &str = "bazelversion_invalid";
    pub const EXTRA_LINES: &str = "bazelversion_extra_lines";
}

/// IntelliJ `SemVer.parseFromText`: `major.minor.patch` with an optional `-pre-release`.
fn semver(s: &str) -> Option<BazelVersion> {
    let (major, rest) = s.split_once('.')?;
    let (minor, rest) = rest.split_once('.')?;
    let (patch, pre) = match rest.split_once('-') {
        Some((p, pre)) => (p, Some(pre.to_string())),
        None => (rest, None),
    };
    let num = |t: &str| -> Option<u32> {
        if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) { None } else { t.parse().ok() }
    };
    Some(BazelVersion { major: num(major)?, minor: num(minor)?, patch: num(patch)?, pre })
}

fn spec_of(v: &str) -> VersionSpec {
    match v {
        "latest" => return VersionSpec::Latest(None),
        "last_green" => return VersionSpec::LastGreen,
        "last_rc" => return VersionSpec::LastRc,
        "rolling" => return VersionSpec::Rolling,
        _ => {}
    }
    if let Some(n) = v.strip_prefix("latest-")
        && !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit())
        && let Ok(n) = n.parse()
    {
        return VersionSpec::Latest(Some(n));
    }
    match semver(v) {
        Some(sv) => VersionSpec::Semver(sv),
        None => VersionSpec::Other(v.to_string()),
    }
}

/// `(start, end)` of the trimmed first line, after a byte-order mark.
fn first_line(text: &str) -> (usize, usize) {
    let bom = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    let line_end = text.get(bom..).and_then(|t| t.find('\n')).map_or(text.len(), |i| bom + i);
    let line = text.get(bom..line_end).unwrap_or("");
    let lead = line.len() - line.trim_start().len();
    let trimmed = line.trim();
    (bom + lead, bom + lead + trimmed.len())
}

fn to32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Parses the first line; `None` when it is blank.
pub fn parse(text: &str) -> Option<BazelVersionFile> {
    let (s, e) = first_line(text);
    let lit = text.get(s..e).filter(|l| !l.is_empty())?;
    // hirschgarten: `(?:([^/]+)/)?(.+)` — a fork needs a non-empty name and a non-empty rest.
    let (fork, version) = match lit.split_once('/') {
        Some((f, v)) if !f.is_empty() && !v.is_empty() => (Some(f.to_string()), v),
        _ => (None, lit),
    };
    let spec = if version.contains('/') { VersionSpec::Other(version.to_string()) } else { spec_of(version) };
    Some(BazelVersionFile { fork, spec, range: TextRange::new(to32(s), to32(e)) })
}

fn valid_chars(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '*'))
}

/// Problems: an empty file (bazelisk then uses the latest release), a literal bazelisk cannot use (whitespace, `/`
/// in the version, characters outside `[A-Za-z0-9._+*-]`), and content after the first line (ignored by bazelisk).
pub fn diagnostics(text: &str) -> Vec<Diag> {
    let mut out = Vec::new();
    match parse(text) {
        None => {
            if text.trim_start_matches('\u{feff}').trim().is_empty() {
                out.push(Diag::new(
                    TextRange::new(0, to32(text.len())),
                    Severity::Warning,
                    codes::EMPTY,
                    "The .bazelversion file is empty: bazelisk uses the latest Bazel release",
                ));
            } else {
                let (s, e) = first_line(text);
                out.push(Diag::new(
                    TextRange::new(to32(s), to32(e)),
                    Severity::Warning,
                    codes::EMPTY,
                    "The first line of .bazelversion is empty: bazelisk uses the latest Bazel release",
                ));
            }
        }
        Some(f) => {
            let lit = text.get(f.range.start as usize..f.range.end as usize).unwrap_or("");
            let version_ok = match &f.spec {
                VersionSpec::Other(v) => valid_chars(v),
                _ => true,
            };
            let fork_ok = f
                .fork
                .as_deref()
                .is_none_or(|k| k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')));
            if !version_ok || !fork_ok {
                out.push(Diag::new(
                    f.range,
                    Severity::Error,
                    codes::INVALID,
                    format!("'{lit}' is not a Bazel version bazelisk understands ([fork/]version)"),
                ));
            }
        }
    }
    let (_, e) = first_line(text);
    let rest_start = text.get(e..).and_then(|r| r.find('\n')).map(|i| e + i + 1);
    if let Some(rs) = rest_start
        && let Some(rest) = text.get(rs..)
        && !rest.trim().is_empty()
    {
        let lead = rest.len() - rest.trim_start().len();
        let s = rs + lead;
        let e = rs + rest.trim_end().len();
        out.push(Diag::new(
            TextRange::new(to32(s), to32(e.max(s))),
            Severity::Info,
            codes::EXTRA_LINES,
            "bazelisk reads only the first line of .bazelversion; the rest is ignored",
        ));
    }
    out
}

/// `(range, SDK highlight kind)`: fork (`namespace`), `/` (`punctuation`), version (`number` for SemVer, `constant`
/// for `latest`/`last_green`/`last_rc`/`rolling`, `string` otherwise).
pub fn highlights(text: &str) -> Vec<(TextRange, &'static str)> {
    let Some(f) = parse(text) else { return Vec::new() };
    let mut out = Vec::new();
    let mut start = f.range.start;
    if let Some(fork) = &f.fork {
        let fe = start + to32(fork.len());
        out.push((TextRange::new(start, fe), "namespace"));
        out.push((TextRange::new(fe, fe + 1), "punctuation"));
        start = fe + 1;
    }
    let kind = match f.spec {
        VersionSpec::Semver(_) => "number",
        VersionSpec::Latest(_) | VersionSpec::LastGreen | VersionSpec::LastRc | VersionSpec::Rolling => "constant",
        VersionSpec::Other(_) => "string",
    };
    out.push((TextRange::new(start, f.range.end), kind));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(s: &str) -> VersionSpec {
        parse(s).unwrap().spec
    }

    #[test]
    fn hirschgarten_literal_cases() {
        // BazelVersionLiteralParserTest
        assert_eq!(spec("8.2.1"), VersionSpec::Semver(BazelVersion::new(8, 2, 1)));
        assert_eq!(
            spec("8.2.1-rc1"),
            VersionSpec::Semver(BazelVersion { major: 8, minor: 2, patch: 1, pre: Some("rc1".into()) })
        );
        let f = parse("JetBrains/8.2.1-jb_20250522_59").unwrap();
        assert_eq!(f.fork.as_deref(), Some("JetBrains"));
        assert_eq!(
            f.spec,
            VersionSpec::Semver(BazelVersion { major: 8, minor: 2, patch: 1, pre: Some("jb_20250522_59".into()) })
        );
        assert_eq!(spec("4.*"), VersionSpec::Other("4.*".into()));
        assert_eq!(spec("4.+"), VersionSpec::Other("4.+".into()));
        assert_eq!(spec("latest"), VersionSpec::Latest(None));
        assert_eq!(spec("latest-2"), VersionSpec::Latest(Some(2)));
        assert_eq!(spec("last_green"), VersionSpec::LastGreen);
        assert_eq!(spec("last_rc"), VersionSpec::LastRc);
        assert_eq!(spec("rolling"), VersionSpec::Rolling);
    }

    #[test]
    fn hirschgarten_testdata_files() {
        // pluginTests/testData/bazelversion/**/.bazelversion
        let f = parse("MyFork/8.2.0").unwrap();
        assert_eq!(f.fork.as_deref(), Some("MyFork"));
        assert_eq!(f.spec, VersionSpec::Semver(BazelVersion::new(8, 2, 0)));
        assert_eq!(parse("MyFork/9999.0.0").unwrap().spec, VersionSpec::Semver(BazelVersion::new(9999, 0, 0)));
        assert_eq!(parse("123.4.5").unwrap().spec, VersionSpec::Semver(BazelVersion::new(123, 4, 5)));
        assert!(diagnostics("MyFork/8.2.0").is_empty());
    }

    #[test]
    fn edge_cases() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("\n8.2.0"), None);
        assert_eq!(spec("9.0.0rc2"), VersionSpec::Other("9.0.0rc2".into()));
        assert_eq!(spec("8.2"), VersionSpec::Other("8.2".into()));
        let f = parse("  \u{feff}x").unwrap();
        assert_eq!(f.spec, VersionSpec::Other("\u{feff}x".into()));
        let f = parse("\u{feff} 8.2.0 \r\nrest").unwrap();
        assert_eq!(f.range, TextRange::new(4, 9));
        assert_eq!(parse("/8.2.0").unwrap().fork, None);
        assert_eq!(parse("fork/").unwrap().fork, None);
        assert_eq!(parse("a/b/c").unwrap().spec, VersionSpec::Other("b/c".into()));
    }

    #[test]
    fn diagnostics_cases() {
        let codes_of = |t: &str| diagnostics(t).into_iter().map(|d| d.code).collect::<Vec<_>>();
        assert_eq!(codes_of(""), vec![codes::EMPTY]);
        assert_eq!(codes_of("\n\n8.2.0"), vec![codes::EMPTY, codes::EXTRA_LINES]);
        assert!(codes_of("8.2.0\n").is_empty());
        assert!(codes_of("7.x").is_empty());
        assert!(codes_of("latest-1").is_empty());
        assert_eq!(codes_of("8.2.0 # pinned"), vec![codes::INVALID]);
        assert_eq!(codes_of("a/b/c"), vec![codes::INVALID]);
        assert_eq!(codes_of("8.2.0\nmore\n"), vec![codes::EXTRA_LINES]);
        let d = &diagnostics("8.2.0\n  more  \n")[0];
        assert_eq!(d.range, TextRange::new(8, 12));
    }

    #[test]
    fn highlight_parts() {
        assert_eq!(
            highlights("fork/8.2.0"),
            vec![
                (TextRange::new(0, 4), "namespace"),
                (TextRange::new(4, 5), "punctuation"),
                (TextRange::new(5, 10), "number")
            ]
        );
        assert_eq!(highlights("latest"), vec![(TextRange::new(0, 6), "constant")]);
        assert!(highlights("").is_empty());
    }

    #[test]
    fn mutations_do_not_panic() {
        for seed in 0..50 {
            for m in gd_core::testutil::mutate("JetBrains/8.2.1-jb_1\nlatest\n", seed, 20) {
                let _ = parse(&m);
                let _ = diagnostics(&m);
                for (r, _) in highlights(&m) {
                    assert!(r.start <= r.end && r.end as usize <= m.len());
                }
            }
        }
    }
}
