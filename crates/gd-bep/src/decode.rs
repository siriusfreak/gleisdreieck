//! Decoding of one BEP JSON line (proto3 JSON of `build_event_stream.BuildEvent`, camelCase field names) into a
//! [`Payload`]. Only the fields we use are declared; serde skips every other field without building a value tree.
//!
//! proto3 JSON details handled here: `int64` values arrive as strings (`"testAttemptDurationMillis": "431"`), default
//! values are omitted (`success: false`, `exitCode: 0`, `run: 0`), enums arrive as names (numbers are accepted too),
//! `bytes` arrive as base64 (`File.contents`).

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::{BepEvent, BepFile, Payload, TestStatus};

/// A proto3 JSON number: a JSON number or a decimal string (int64/uint64 are strings in proto3 JSON).
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Num {
    I(i64),
    U(u64),
    F(f64),
    S(String),
}

impl Num {
    fn as_i64(&self) -> Option<i64> {
        match self {
            Num::I(v) => Some(*v),
            Num::U(v) => i64::try_from(*v).ok(),
            Num::F(v) if v.is_finite() && v.fract() == 0.0 => Some(*v as i64),
            Num::F(_) => None,
            Num::S(s) => s.trim().parse().ok(),
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            Num::U(v) => Some(*v),
            _ => self.as_i64().and_then(|v| u64::try_from(v).ok()),
        }
    }

    fn as_u32(&self) -> Option<u32> {
        self.as_u64().and_then(|v| u32::try_from(v).ok())
    }

    fn as_i32(&self) -> Option<i32> {
        self.as_i64().and_then(|v| i32::try_from(v).ok())
    }
}

/// A proto3 JSON enum: the value name, or its number.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum EnumVal {
    Name(String),
    Number(i64),
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawConfigId {
    id: String,
}

/// Union of the fields of every `BuildEventId` variant we look at (the variant name is the map key).
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawId {
    label: String,
    configuration: Option<RawConfigId>,
    aspect: String,
    primary_output: String,
    /// `namedSet.id`, `configuration.id`.
    id: String,
    pattern: Vec<String>,
    run: Option<Num>,
    shard: Option<Num>,
    attempt: Option<Num>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawFile {
    name: String,
    uri: Option<String>,
    path_prefix: Vec<String>,
    /// base64 (proto3 `bytes`).
    contents: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawStarted {
    uuid: String,
    build_tool_version: String,
    command: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawOptions {
    cmd_line: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawProgress {
    stdout: String,
    stderr: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawNamedSet {
    files: Vec<RawFile>,
    file_sets: Vec<RawConfigId>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawConfigured {
    target_kind: String,
    tag: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawOutputGroup {
    name: String,
    file_sets: Vec<RawConfigId>,
    incomplete: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawCompleted {
    success: bool,
    output_group: Vec<RawOutputGroup>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawAction {
    success: bool,
    exit_code: Option<Num>,
    stderr: Option<RawFile>,
    label: String,
    #[serde(rename = "type")]
    mnemonic: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawExecutionInfo {
    cached_remotely: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawTestResult {
    status: Option<EnumVal>,
    cached_locally: bool,
    test_attempt_duration_millis: Option<Num>,
    /// proto3 JSON `Duration`, e.g. `"0.431s"`.
    test_attempt_duration: Option<String>,
    test_action_output: Vec<RawFile>,
    execution_info: Option<RawExecutionInfo>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawTestSummary {
    overall_status: Option<EnumVal>,
    total_run_count: Option<Num>,
    failed: Vec<RawFile>,
    passed: Vec<RawFile>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawAborted {
    reason: Option<EnumVal>,
    description: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawExitCode {
    name: String,
    code: Option<Num>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawFinished {
    exit_code: Option<RawExitCode>,
    overall_success: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawConfiguration {
    mnemonic: String,
    platform_name: String,
    cpu: String,
    is_tool: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawEvent {
    id: BTreeMap<String, RawId>,
    last_message: bool,
    started: Option<RawStarted>,
    options_parsed: Option<RawOptions>,
    progress: Option<RawProgress>,
    named_set_of_files: Option<RawNamedSet>,
    configured: Option<RawConfigured>,
    completed: Option<RawCompleted>,
    action: Option<RawAction>,
    test_result: Option<RawTestResult>,
    test_summary: Option<RawTestSummary>,
    aborted: Option<RawAborted>,
    finished: Option<RawFinished>,
    configuration: Option<RawConfiguration>,
}

/// Decodes one NDJSON line. `None` for malformed JSON or a JSON value that is not an event object.
pub(crate) fn decode_line(line: &str) -> Option<BepEvent> {
    let raw: RawEvent = serde_json::from_str(line).ok()?;
    let last = raw.last_message;
    Some(BepEvent { payload: to_payload(raw), last })
}

fn non_empty(s: String) -> Option<String> {
    if s.is_empty() { None } else { Some(s) }
}

fn to_file(f: RawFile) -> BepFile {
    BepFile {
        name: f.name,
        uri: f.uri.and_then(non_empty),
        path_prefix: f.path_prefix,
        inline: f.contents.map(|c| String::from_utf8_lossy(&base64_decode(&c)).into_owned()),
    }
}

fn test_status(v: Option<&EnumVal>) -> TestStatus {
    match v {
        None => TestStatus::NoStatus,
        Some(EnumVal::Name(n)) => TestStatus::from_bep_name(n),
        Some(EnumVal::Number(n)) => match n {
            1 => TestStatus::Passed,
            2 => TestStatus::Flaky,
            3 => TestStatus::Timeout,
            4 => TestStatus::Failed,
            5 => TestStatus::Incomplete,
            6 => TestStatus::RemoteFailure,
            7 => TestStatus::FailedToBuild,
            8 => TestStatus::ToolHaltedBeforeTesting,
            _ => TestStatus::NoStatus,
        },
    }
}

/// `build_event_stream.Aborted.AbortReason` names by number.
fn abort_reason(v: Option<&EnumVal>) -> String {
    match v {
        None => "UNKNOWN".to_string(),
        Some(EnumVal::Name(n)) => n.clone(),
        Some(EnumVal::Number(n)) => match n {
            1 => "USER_INTERRUPTED",
            2 => "TIME_OUT",
            3 => "REMOTE_ENVIRONMENT_FAILURE",
            4 => "INTERNAL",
            5 => "LOADING_FAILURE",
            6 => "ANALYSIS_FAILURE",
            7 => "SKIPPED",
            8 => "NO_ANALYZE",
            9 => "NO_BUILD",
            10 => "INCOMPLETE",
            11 => "OUT_OF_MEMORY",
            _ => "UNKNOWN",
        }
        .to_string(),
    }
}

/// Parses a proto3 JSON `Duration` (`"1.5s"`, `"0.000431s"`) into milliseconds.
fn duration_ms(s: &str) -> Option<u64> {
    let secs: f64 = s.trim().strip_suffix('s')?.parse().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    let ms = (secs * 1000.0).round();
    if ms > u64::MAX as f64 { None } else { Some(ms as u64) }
}

fn to_payload(raw: RawEvent) -> Payload {
    let RawEvent {
        id,
        last_message: _, // read by `decode_line`
        started,
        options_parsed,
        progress,
        named_set_of_files,
        configured,
        completed,
        action,
        test_result,
        test_summary,
        aborted,
        finished,
        configuration,
    } = raw;
    // A BuildEventId has exactly one variant; take the first (and only) entry.
    let (kind, rid) = id.into_iter().next().unwrap_or_default();

    if let Some(a) = aborted {
        // HG `BepServer.getLabelForAbortedEvent`: targetConfigured, unconfiguredLabel, configuredLabel, testResult,
        // then the first pattern. Other id kinds (targetCompleted, …) carry no label for diagnostics.
        let label = match kind.as_str() {
            "targetConfigured" | "unconfiguredLabel" | "configuredLabel" | "testResult" => non_empty(rid.label),
            "pattern" | "patternSkipped" => rid.pattern.into_iter().find(|p| !p.is_empty()),
            _ => None,
        };
        return Payload::Aborted { label, reason: abort_reason(a.reason.as_ref()), description: a.description };
    }
    if let Some(s) = started {
        return Payload::Started { command: s.command, build_tool_version: s.build_tool_version, uuid: s.uuid };
    }
    if let Some(o) = options_parsed {
        return Payload::OptionsParsed { cmd_line: o.cmd_line };
    }
    if let Some(p) = progress {
        return Payload::Progress { stdout: p.stdout, stderr: p.stderr };
    }
    if let Some(n) = named_set_of_files {
        return Payload::NamedSet {
            id: rid.id,
            files: n.files.into_iter().map(to_file).collect(),
            file_sets: n.file_sets.into_iter().map(|s| s.id).collect(),
        };
    }
    if let Some(c) = configured {
        let kind = c.target_kind.strip_suffix(" rule").map(str::to_string).unwrap_or(c.target_kind);
        return Payload::TargetConfigured { label: rid.label, kind: non_empty(kind), tags: c.tag };
    }
    if let Some(c) = completed {
        return Payload::TargetCompleted {
            label: rid.label,
            aspect: non_empty(rid.aspect),
            config: rid.configuration.map(|c| c.id).and_then(non_empty),
            success: c.success,
            output_groups: c
                .output_group
                .into_iter()
                .map(|g| (g.name, g.file_sets.into_iter().map(|s| s.id).collect(), g.incomplete))
                .collect(),
        };
    }
    if let Some(a) = action {
        let label = if rid.label.is_empty() { a.label } else { rid.label };
        return Payload::ActionCompleted {
            label: non_empty(label),
            primary_output: non_empty(rid.primary_output),
            success: a.success,
            exit_code: a.exit_code.as_ref().and_then(Num::as_i32),
            stderr: a.stderr.map(to_file),
            mnemonic: non_empty(a.mnemonic),
        };
    }
    if let Some(t) = test_result {
        let duration = t
            .test_attempt_duration_millis
            .as_ref()
            .and_then(Num::as_u64)
            .or_else(|| t.test_attempt_duration.as_deref().and_then(duration_ms));
        let cached = t.cached_locally || t.execution_info.is_some_and(|e| e.cached_remotely);
        return Payload::TestResult {
            label: rid.label,
            run: rid.run.as_ref().and_then(Num::as_u32).unwrap_or(0),
            shard: rid.shard.as_ref().and_then(Num::as_u32).unwrap_or(0),
            attempt: rid.attempt.as_ref().and_then(Num::as_u32).unwrap_or(0),
            status: test_status(t.status.as_ref()),
            cached,
            duration_ms: duration,
            outputs: t.test_action_output.into_iter().map(to_file).collect(),
        };
    }
    if let Some(s) = test_summary {
        return Payload::TestSummary {
            label: rid.label,
            overall: test_status(s.overall_status.as_ref()),
            total_run: s.total_run_count.as_ref().and_then(Num::as_u32).unwrap_or(0),
            failed: s.failed.into_iter().map(to_file).collect(),
            passed: s.passed.into_iter().map(to_file).collect(),
        };
    }
    if let Some(f) = finished {
        let (code, name) = match f.exit_code {
            Some(ec) => (ec.code.as_ref().and_then(Num::as_i32).unwrap_or(0), ec.name),
            None => (if f.overall_success == Some(false) { 1 } else { 0 }, String::new()),
        };
        let name = if name.is_empty() && code == 0 { "SUCCESS".to_string() } else { name };
        return Payload::Finished { exit_code: code, exit_name: name };
    }
    if let Some(c) = configuration {
        return Payload::Configuration {
            id: rid.id,
            mnemonic: c.mnemonic,
            platform: c.platform_name,
            cpu: c.cpu,
            is_tool: c.is_tool,
        };
    }
    Payload::Other(kind)
}

/// Standard (and URL-safe) base64 with optional padding; invalid characters are skipped.
pub(crate) fn base64_decode(s: &str) -> Vec<u8> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3 + 3);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for b in s.bytes() {
        if b == b'=' {
            break;
        }
        let Some(v) = val(b) else { continue };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip_samples() {
        assert_eq!(base64_decode("aGVsbG8gd29ybGQ="), b"hello world");
        assert_eq!(base64_decode("aGk"), b"hi");
        assert_eq!(base64_decode(""), b"");
        assert_eq!(base64_decode("_-8"), vec![0xff, 0xef]);
        assert_eq!(base64_decode("a\nGk="), b"hi");
    }

    #[test]
    fn duration_parsing() {
        assert_eq!(duration_ms("0.431s"), Some(431));
        assert_eq!(duration_ms("2s"), Some(2000));
        assert_eq!(duration_ms("x"), None);
        assert_eq!(duration_ms("-1s"), None);
    }

    #[test]
    fn numbers_as_strings_and_numbers() {
        let n: Num = serde_json::from_str("\"431\"").unwrap();
        assert_eq!(n.as_u64(), Some(431));
        let n: Num = serde_json::from_str("7").unwrap();
        assert_eq!(n.as_i32(), Some(7));
        let n: Num = serde_json::from_str("\"-3\"").unwrap();
        assert_eq!(n.as_u64(), None);
        assert_eq!(n.as_i64(), Some(-3));
    }

    #[test]
    fn unknown_event_is_other_with_id_kind() {
        let e = decode_line(r#"{"id":{"workspace":{}},"workspaceInfo":{"localExecRoot":"/x"}}"#).unwrap();
        assert_eq!(e.payload, Payload::Other("workspace".into()));
        assert!(!e.last);
    }

    #[test]
    fn last_message_flag() {
        let e = decode_line(r#"{"id":{"buildToolLogs":{}},"lastMessage":true,"buildToolLogs":{}}"#).unwrap();
        assert!(e.last);
    }

    #[test]
    fn non_objects_are_rejected() {
        assert!(decode_line("[1,2]").is_none());
        assert!(decode_line("{").is_none());
        assert!(decode_line("").is_none());
    }

    #[test]
    fn enums_as_numbers() {
        let e = decode_line(r#"{"id":{"testResult":{"label":"//a:b","run":2}},"testResult":{"status":4}}"#).unwrap();
        match e.payload {
            Payload::TestResult { status, run, shard, attempt, .. } => {
                assert_eq!(status, TestStatus::Failed);
                assert_eq!((run, shard, attempt), (2, 0, 0));
            }
            p => panic!("{p:?}"),
        }
        let e = decode_line(r#"{"id":{"targetConfigured":{"label":"//a:b"}},"aborted":{"reason":8}}"#).unwrap();
        assert_eq!(
            e.payload,
            Payload::Aborted { label: Some("//a:b".into()), reason: "NO_ANALYZE".into(), description: String::new() }
        );
    }

    #[test]
    fn inline_file_contents_are_base64_decoded() {
        let e = decode_line(
            r#"{"id":{"actionCompleted":{"primaryOutput":"bazel-out/x.o","label":"//a:b"}},
                "action":{"exitCode":1,"stderr":{"name":"stderr","contents":"YS5jOjE6MjogZXJyb3I6IHgK"},"type":"CppCompile"}}"#,
        )
        .unwrap();
        match e.payload {
            Payload::ActionCompleted { label, primary_output, success, exit_code, stderr, mnemonic } => {
                assert_eq!(label.as_deref(), Some("//a:b"));
                assert_eq!(primary_output.as_deref(), Some("bazel-out/x.o"));
                assert!(!success);
                assert_eq!(exit_code, Some(1));
                assert_eq!(stderr.and_then(|f| f.inline).as_deref(), Some("a.c:1:2: error: x\n"));
                assert_eq!(mnemonic.as_deref(), Some("CppCompile"));
            }
            p => panic!("{p:?}"),
        }
    }

    #[test]
    fn finished_defaults() {
        let e = decode_line(r#"{"id":{"buildFinished":{}},"finished":{"exitCode":{"name":"SUCCESS"}}}"#).unwrap();
        assert_eq!(e.payload, Payload::Finished { exit_code: 0, exit_name: "SUCCESS".into() });
        let e = decode_line(r#"{"id":{"buildFinished":{}},"finished":{"overallSuccess":false}}"#).unwrap();
        assert_eq!(e.payload, Payload::Finished { exit_code: 1, exit_name: String::new() });
    }
}
