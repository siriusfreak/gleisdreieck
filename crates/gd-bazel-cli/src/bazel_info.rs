//! `bazel info` output and the supported-version gate (ports of HG `BazelInfoResolver.parseBazelInfo` and
//! `commons/BazelInfo.kt` `BazelRelease`).

use crate::{BazelInfo, CliError, StarlarkSemantics};
use gd_core::BazelVersion;
use std::collections::HashMap;

/// Release assumed for version-dependent defaults when Bazel's is unknown (HG `BazelRelease.FALLBACK_VERSION`).
pub const FALLBACK_VERSION: BazelVersion = BazelVersion { major: 7, minor: 5, patch: 0, pre: None };

/// Oldest supported major release (D11; HG `OLDEST_SUPPORTED_MAJOR`).
const OLDEST_SUPPORTED_MAJOR: u32 = 7;

/// Minimal minor release per major (HG `MINIMAL_MINOR_VERSION`): 7.5, 8.2.
fn minimal_minor(major: u32) -> u32 {
    match major {
        7 => 5,
        8 => 2,
        _ => 0,
    }
}

/// One `key: value` line (HG regex `([\w-]+): (.*)`, matched against the whole line).
fn info_line(line: &str) -> Option<(&str, &str)> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let (key, value) = line.split_once(": ")?;
    let key_ok = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    key_ok.then_some((key, value))
}

/// Parses the stdout of [`crate::info()`]. Lines that are not `key: value` are ignored (the last value of a key
/// wins). `execution_root`, `output_base` and `workspace` are required; the other keys default to empty values and
/// `release` to `None` (e.g. `development version`).
pub fn parse_info(stdout: &str) -> Result<BazelInfo, CliError> {
    let map: HashMap<&str, &str> = stdout.lines().filter_map(info_line).collect();
    let required = |key: &str| {
        map.get(key)
            .map(|v| (*v).to_string())
            .ok_or_else(|| CliError::Parse(format!("`bazel info` printed no `{key}`")))
    };
    let optional = |key: &str| map.get(key).map(|v| (*v).to_string()).unwrap_or_default();
    Ok(BazelInfo {
        release: map.get("release").and_then(|r| BazelVersion::parse(r)),
        execution_root: required("execution_root")?,
        output_base: required("output_base")?,
        workspace: required("workspace")?,
        bazel_bin: optional("bazel-bin"),
        bazel_testlogs: optional("bazel-testlogs"),
        output_path: optional("output_path"),
        semantics: StarlarkSemantics::parse(map.get("starlark-semantics").copied().unwrap_or("")),
    })
}

/// D11: `Some(message)` for releases older than 7.5 / 8.2 (HG `BazelRelease.deprecated()` text); `None` when supported.
pub fn unsupported_version_message(v: &BazelVersion) -> Option<String> {
    if v.major < OLDEST_SUPPORTED_MAJOR {
        return Some(format!(
            "Bazel major version {} is deprecated; the oldest supported version is {OLDEST_SUPPORTED_MAJOR}.{}.",
            v.major,
            minimal_minor(OLDEST_SUPPORTED_MAJOR)
        ));
    }
    let min = minimal_minor(v.major);
    (v.minor < min).then(|| format!("Bazel-{0} versions older than {0}.{min} are unsupported.", v.major))
}

/// Editor-feature version when `bazel info` is unavailable: `info.release`, else the first line of `.bazelversion` if
/// it starts with `<major>.<minor>` (HG `BAZEL_VERSION_REGEX` `^(\d+)\.(\d+)(?:\.(\d+))?`; `latest`, `8.x`, forks →
/// `None`), else `None`.
pub fn editor_version(info: Option<&BazelInfo>, bazelversion_text: Option<&str>) -> Option<BazelVersion> {
    if let Some(v) = info.and_then(|i| i.release.clone()) {
        return Some(v);
    }
    let text = bazelversion_text?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let (major, rest) = leading_number(line)?;
    let (minor, rest) = leading_number(rest.strip_prefix('.')?)?;
    let patch = rest.strip_prefix('.').and_then(leading_number).map_or(0, |(p, _)| p);
    // Keeps a pre-release suffix (`9.0.0rc2`) when the whole token parses; otherwise the regex groups (`8.2.x` → 8.2.0).
    BazelVersion::parse(line).or(Some(BazelVersion::new(major, minor, patch)))
}

/// `^\d+` as a number and the rest.
fn leading_number(s: &str) -> Option<(u32, &str)> {
    let len = s.bytes().take_while(u8::is_ascii_digit).count();
    let n = s.get(..len)?.parse().ok()?;
    Some((n, s.get(len..)?))
}
