//! Binary BEP (`--build_event_binary_file`) decoder and streaming tail (docs/DESIGN-v3-daemon.md §5.7, §12 WP29;
//! wasm-safe, no I/O).
//!
//! The binary file holds `build_event_stream.BuildEvent` messages, each preceded by its length as a base-128 varint
//! (`writeDelimitedTo`). It carries exactly the events of `--build_event_json_file` (Bazel writes both from the same
//! event stream; both flags can be given to one invocation), so this decoder yields **the same [`BepEvent`]** as the
//! JSON decoder ([`BepReader`](crate::BepReader), [`BepTail`](crate::tail::BepTail)) for every event — record-identical,
//! tested on fixtures recorded with both flags at once (Bazel 7.5.0 / 8.2.0 / 9.3.3) — at about half the bytes and
//! without JSON parsing.
//!
//! A minimal protobuf wire reader (no crate) covers the `BuildEvent`, `BuildEventId` and payload subsets the JSON
//! decoder reads (field numbers below, from `HG/protobuf/src/proto/java/.../build_event_stream.proto`); everything else
//! is skipped by wire type. proto3 semantics are mirrored exactly: a scalar equal to its default is "absent" (JSON
//! omits it), `oneof` members and messages keep presence, enums arrive as numbers (mapped like the JSON decoder maps
//! numeric enums), `int64` as varints, `Duration` as `{seconds, nanos}` (converted through the decimal form JSON
//! prints, so milliseconds round identically), `bytes` raw (JSON: base64).
//!
//! [`BepProtoTail`] is the binary twin of [`BepTail`](crate::tail::BepTail): same [`TailItem`]s, same skip list
//! ([`SKIP_KINDS`]: a skipped event is recognised from the id at the start of its message and skipped **without being
//! buffered**, whatever its size; the ≈ 55 MB `pattern` event at 1 M targets costs no memory), same per-event limit
//! (`max_line`, natively 64 MiB → [`TailItem::TooLarge`]). For skipped and too-large events the top-level fields are
//! still walked as they stream past, so a `lastMessage` flag on them is never missed.

use crate::tail::{HEAD_BYTES, NATIVE_MAX_LINE, SKIP_KINDS, TailItem};
use crate::{BepEvent, BepFile, Payload, TestStatus};

// ---------------------------------------------------------------------------------------------------------------
// Wire reader (the same minimal reader as gd_bazel_cli::query_proto; gd-bep does not depend on gd-bazel-cli)
// ---------------------------------------------------------------------------------------------------------------

const WT_VARINT: u8 = 0;
const WT_I64: u8 = 1;
const WT_LEN: u8 = 2;
const WT_I32: u8 = 5;

/// Malformed protobuf (the event is skipped and counted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Bad;

#[derive(Debug, Clone, Copy)]
struct Rd<'a> {
    b: &'a [u8],
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Rd { b }
    }

    fn is_empty(&self) -> bool {
        self.b.is_empty()
    }

    #[inline]
    fn varint(&mut self) -> Result<u64, Bad> {
        if let Some((&b0, rest)) = self.b.split_first()
            && b0 < 0x80
        {
            self.b = rest;
            return Ok(u64::from(b0));
        }
        let (v, n) = varint_prefix(self.b).map_err(|_| Bad)?;
        self.b = self.b.get(n..).unwrap_or(&[]);
        Ok(v)
    }

    #[inline]
    fn key(&mut self) -> Result<(u32, u8), Bad> {
        let k = self.varint()?;
        let field = u32::try_from(k >> 3).map_err(|_| Bad)?;
        if field == 0 {
            return Err(Bad);
        }
        Ok((field, (k & 7) as u8))
    }

    #[inline]
    fn len_bytes(&mut self) -> Result<&'a [u8], Bad> {
        let n = usize::try_from(self.varint()?).map_err(|_| Bad)?;
        let (a, rest) = self.b.split_at_checked(n).ok_or(Bad)?;
        self.b = rest;
        Ok(a)
    }

    fn skip(&mut self, wt: u8) -> Result<(), Bad> {
        match wt {
            WT_VARINT => self.varint().map(drop),
            WT_I64 => {
                self.b = self.b.get(8..).ok_or(Bad)?;
                Ok(())
            }
            WT_LEN => self.len_bytes().map(drop),
            WT_I32 => {
                self.b = self.b.get(4..).ok_or(Bad)?;
                Ok(())
            }
            _ => Err(Bad),
        }
    }

    /// Calls `f(field, wire type, rd)` for every field; `f` must consume the value (or call `rd.skip(wt)`).
    fn each(mut self, mut f: impl FnMut(u32, u8, &mut Rd<'a>) -> Result<(), Bad>) -> Result<(), Bad> {
        while !self.is_empty() {
            let (field, wt) = self.key()?;
            f(field, wt, &mut self)?;
        }
        Ok(())
    }

    fn string(&mut self) -> Result<String, Bad> {
        Ok(self.str()?.to_string())
    }

    fn str(&mut self) -> Result<&'a str, Bad> {
        std::str::from_utf8(self.len_bytes()?).map_err(|_| Bad)
    }
}

/// Why a varint prefix could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VarintErr {
    /// The bytes end inside the varint.
    Truncated,
    /// More than 10 bytes.
    TooLong,
}

#[inline]
fn varint_prefix(b: &[u8]) -> Result<(u64, usize), VarintErr> {
    let mut v = 0u64;
    for (i, &byte) in b.iter().enumerate() {
        if i >= 10 {
            return Err(VarintErr::TooLong);
        }
        v |= u64::from(byte & 0x7f) << (7 * i as u32);
        if byte < 0x80 {
            return Ok((v, i + 1));
        }
    }
    if b.len() >= 10 { Err(VarintErr::TooLong) } else { Err(VarintErr::Truncated) }
}

/// proto3 `int32`/`int64` from a varint.
fn int64(v: u64) -> i64 {
    v as i64
}

fn int32(v: u64) -> i64 {
    i64::from(v as u32 as i32)
}

/// proto3 implicit presence: the default value is "absent" (what JSON omits).
fn nonzero(v: i64) -> Option<i64> {
    (v != 0).then_some(v)
}

fn non_empty(s: String) -> Option<String> {
    if s.is_empty() { None } else { Some(s) }
}

// ---------------------------------------------------------------------------------------------------------------
// Event ids
// ---------------------------------------------------------------------------------------------------------------

/// `BuildEventId` oneof variants: field number → the JSON key (camelCase), which is the event "id kind".
const ID_KINDS: &[(u32, &str)] = &[
    (1, "unknown"),
    (2, "progress"),
    (3, "started"),
    (4, "pattern"),
    (5, "targetCompleted"),
    (6, "actionCompleted"),
    (7, "testSummary"),
    (8, "testResult"),
    (9, "buildFinished"),
    (10, "patternSkipped"),
    (11, "unstructuredCommandLine"),
    (12, "optionsParsed"),
    (13, "namedSet"),
    (14, "workspaceStatus"),
    (15, "configuration"),
    (16, "targetConfigured"),
    (17, "fetch"),
    (18, "structuredCommandLine"),
    (19, "unconfiguredLabel"),
    (20, "buildToolLogs"),
    (21, "configuredLabel"),
    (22, "buildMetrics"),
    (23, "workspace"),
    (24, "buildMetadata"),
    (25, "convenienceSymlinksIdentified"),
    (26, "targetSummary"),
    (28, "execRequest"),
    (29, "testProgress"),
];

/// The event id kind (JSON key) of a `BuildEventId` oneof field number; `None` for numbers this decoder does not
/// know (newer Bazel), which are reported as `"id<N>"`.
pub fn id_kind_name(field: u32) -> Option<&'static str> {
    ID_KINDS.iter().find(|(f, _)| *f == field).map(|(_, n)| *n)
}

fn kind_string(field: u32) -> String {
    id_kind_name(field).map_or_else(|| format!("id{field}"), str::to_string)
}

/// The union of the `BuildEventId` variant fields the decoder reads (as the JSON decoder's `RawId`).
#[derive(Debug, Default)]
struct Id {
    label: String,
    configuration: Option<String>,
    aspect: String,
    primary_output: String,
    id: String,
    pattern: Vec<String>,
    run: i64,
    shard: i64,
    attempt: i64,
}

/// `ConfigurationId` / `NamedSetOfFilesId`: `id` = 1.
fn id_of(b: &[u8]) -> Result<String, Bad> {
    let mut id = String::new();
    Rd::new(b).each(|f, wt, rd| {
        if f == 1 && wt == WT_LEN {
            id = rd.string()?;
            Ok(())
        } else {
            rd.skip(wt)
        }
    })?;
    Ok(id)
}

/// Decodes the variant `field` of a `BuildEventId` (field numbers per variant message).
fn decode_id_variant(field: u32, b: &[u8]) -> Result<Id, Bad> {
    let mut id = Id::default();
    // (label, aspect, configuration, run, shard, attempt, primary_output, id, pattern) field numbers; 0 = absent.
    let (label, aspect, config, run, shard, attempt, primary, idf, pattern) = match field {
        5 => (1, 2, 3, 0, 0, 0, 0, 0, 0),       // targetCompleted
        6 => (2, 0, 3, 0, 0, 0, 1, 0, 0),       // actionCompleted
        7 | 26 => (1, 0, 2, 0, 0, 0, 0, 0, 0),  // testSummary, targetSummary
        8 => (1, 0, 5, 2, 3, 4, 0, 0, 0),       // testResult
        29 => (1, 0, 2, 3, 4, 5, 0, 0, 0),      // testProgress
        13 | 15 => (0, 0, 0, 0, 0, 0, 0, 1, 0), // namedSet, configuration
        16 => (1, 2, 0, 0, 0, 0, 0, 0, 0),      // targetConfigured
        19 => (1, 0, 0, 0, 0, 0, 0, 0, 0),      // unconfiguredLabel
        21 => (1, 0, 2, 0, 0, 0, 0, 0, 0),      // configuredLabel
        4 | 10 => (0, 0, 0, 0, 0, 0, 0, 0, 1),  // pattern, patternSkipped
        _ => (0, 0, 0, 0, 0, 0, 0, 0, 0),
    };
    Rd::new(b).each(|f, wt, rd| {
        if wt == WT_LEN {
            if f == label {
                id.label = rd.string()?;
            } else if f == aspect {
                id.aspect = rd.string()?;
            } else if f == config {
                id.configuration = Some(id_of(rd.len_bytes()?)?);
            } else if f == primary {
                id.primary_output = rd.string()?;
            } else if f == idf {
                id.id = rd.string()?;
            } else if f == pattern {
                id.pattern.push(rd.string()?);
            } else {
                rd.skip(wt)?;
            }
        } else if wt == WT_VARINT && (f == run || f == shard || f == attempt) {
            let v = int32(rd.varint()?);
            if f == run {
                id.run = v;
            } else if f == shard {
                id.shard = v;
            } else {
                id.attempt = v;
            }
        } else {
            rd.skip(wt)?;
        }
        Ok(())
    })?;
    Ok(id)
}

/// `(oneof field number, variant bytes)` of a `BuildEventId` (the last variant wins; `None` when none is set).
fn id_variant(b: &[u8]) -> Result<Option<(u32, &[u8])>, Bad> {
    let mut v = None;
    Rd::new(b).each(|f, wt, rd| {
        if wt == WT_LEN {
            v = Some((f, rd.len_bytes()?));
            Ok(())
        } else {
            rd.skip(wt)
        }
    })?;
    Ok(v)
}

// ---------------------------------------------------------------------------------------------------------------
// Payloads
// ---------------------------------------------------------------------------------------------------------------

// BuildEvent field numbers.
const E_ID: u32 = 1;
const E_LAST_MESSAGE: u32 = 20;
const E_PROGRESS: u32 = 3;
const E_ABORTED: u32 = 4;
const E_STARTED: u32 = 5;
const E_ACTION: u32 = 7;
const E_COMPLETED: u32 = 8;
const E_TEST_SUMMARY: u32 = 9;
const E_TEST_RESULT: u32 = 10;
const E_OPTIONS_PARSED: u32 = 13;
const E_FINISHED: u32 = 14;
const E_NAMED_SET: u32 = 15;
const E_CONFIGURATION: u32 = 17;
const E_CONFIGURED: u32 = 18;

/// `build_event_stream.File`.
fn file(b: &[u8]) -> Result<BepFile, Bad> {
    let mut out = BepFile::default();
    let mut uri = None;
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_LEN) => out.name = rd.string()?,
            (2, WT_LEN) => uri = Some(rd.string()?),
            // `bytes` (JSON: base64), decoded lossily like the JSON decoder does after base64.
            (3, WT_LEN) => out.inline = Some(String::from_utf8_lossy(rd.len_bytes()?).into_owned()),
            (4, WT_LEN) => out.path_prefix.push(rd.string()?),
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    out.uri = uri.and_then(non_empty);
    Ok(out)
}

fn test_status(n: i64) -> TestStatus {
    match n {
        1 => TestStatus::Passed,
        2 => TestStatus::Flaky,
        3 => TestStatus::Timeout,
        4 => TestStatus::Failed,
        5 => TestStatus::Incomplete,
        6 => TestStatus::RemoteFailure,
        7 => TestStatus::FailedToBuild,
        8 => TestStatus::ToolHaltedBeforeTesting,
        _ => TestStatus::NoStatus,
    }
}

/// `Aborted.AbortReason` name by number (as the JSON decoder maps numeric reasons).
fn abort_reason(n: i64) -> &'static str {
    match n {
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
}

/// A `google.protobuf.Duration` in milliseconds, computed from the decimal text proto3 JSON prints for it (so it
/// rounds exactly like the JSON decoder's `"0.431s"` parsing); negative durations are `None`.
fn duration_ms(b: &[u8]) -> Result<Option<u64>, Bad> {
    let (mut seconds, mut nanos) = (0i64, 0i64);
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_VARINT) => seconds = int64(rd.varint()?),
            (2, WT_VARINT) => nanos = int32(rd.varint()?),
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    if seconds < 0 || nanos < 0 {
        return Ok(None);
    }
    let Ok(secs) = format!("{seconds}.{nanos:09}").parse::<f64>() else { return Ok(None) };
    if !secs.is_finite() {
        return Ok(None);
    }
    let ms = (secs * 1000.0).round();
    Ok(if ms > u64::MAX as f64 { None } else { Some(ms as u64) })
}

fn u32_or_zero(v: i64) -> u32 {
    u32::try_from(v).unwrap_or(0)
}

fn progress(b: &[u8]) -> Result<Payload, Bad> {
    let (mut stdout, mut stderr) = (String::new(), String::new());
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_LEN) => stdout = rd.string()?,
            (2, WT_LEN) => stderr = rd.string()?,
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    Ok(Payload::Progress { stdout, stderr })
}

fn started(b: &[u8]) -> Result<Payload, Bad> {
    let (mut uuid, mut version, mut command) = (String::new(), String::new(), String::new());
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_LEN) => uuid = rd.string()?,
            (3, WT_LEN) => version = rd.string()?,
            (5, WT_LEN) => command = rd.string()?,
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    Ok(Payload::Started { command, build_tool_version: version, uuid })
}

fn options_parsed(b: &[u8]) -> Result<Payload, Bad> {
    let mut cmd_line = Vec::new();
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (3, WT_LEN) => cmd_line.push(rd.string()?),
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    Ok(Payload::OptionsParsed { cmd_line })
}

fn named_set(b: &[u8], id: Id) -> Result<Payload, Bad> {
    let (mut files, mut file_sets) = (Vec::new(), Vec::new());
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_LEN) => files.push(file(rd.len_bytes()?)?),
            (2, WT_LEN) => file_sets.push(id_of(rd.len_bytes()?)?),
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    Ok(Payload::NamedSet { id: id.id, files, file_sets })
}

fn configured(b: &[u8], id: Id) -> Result<Payload, Bad> {
    let (mut kind, mut tags) = (String::new(), Vec::new());
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_LEN) => kind = rd.string()?,
            (3, WT_LEN) => tags.push(rd.string()?),
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    let kind = kind.strip_suffix(" rule").map(str::to_string).unwrap_or(kind);
    Ok(Payload::TargetConfigured { label: id.label, kind: non_empty(kind), tags })
}

fn output_group(b: &[u8]) -> Result<(String, Vec<String>, bool), Bad> {
    let (mut name, mut sets, mut incomplete) = (String::new(), Vec::new(), false);
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_LEN) => name = rd.string()?,
            (3, WT_LEN) => sets.push(id_of(rd.len_bytes()?)?),
            (4, WT_VARINT) => incomplete = rd.varint()? != 0,
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    Ok((name, sets, incomplete))
}

fn completed(b: &[u8], id: Id) -> Result<Payload, Bad> {
    let (mut success, mut groups) = (false, Vec::new());
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_VARINT) => success = rd.varint()? != 0,
            (2, WT_LEN) => groups.push(output_group(rd.len_bytes()?)?),
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    Ok(Payload::TargetCompleted {
        label: id.label,
        aspect: non_empty(id.aspect),
        config: id.configuration.and_then(non_empty),
        success,
        output_groups: groups,
    })
}

fn action(b: &[u8], id: Id) -> Result<Payload, Bad> {
    let (mut success, mut exit_code, mut stderr, mut label, mut mnemonic) =
        (false, 0i64, None, String::new(), String::new());
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_VARINT) => success = rd.varint()? != 0,
            (2, WT_VARINT) => exit_code = int32(rd.varint()?),
            (4, WT_LEN) => stderr = Some(file(rd.len_bytes()?)?),
            (5, WT_LEN) => label = rd.string()?,
            (8, WT_LEN) => mnemonic = rd.string()?,
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    let label = if id.label.is_empty() { label } else { id.label };
    Ok(Payload::ActionCompleted {
        label: non_empty(label),
        primary_output: non_empty(id.primary_output),
        success,
        exit_code: nonzero(exit_code).and_then(|c| i32::try_from(c).ok()),
        stderr,
        mnemonic: non_empty(mnemonic),
    })
}

fn test_result(b: &[u8], id: Id) -> Result<Payload, Bad> {
    let (mut status, mut cached_locally, mut millis, mut duration, mut outputs, mut cached_remotely) =
        (0i64, false, 0i64, None, Vec::new(), false);
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (2, WT_LEN) => outputs.push(file(rd.len_bytes()?)?),
            (3, WT_VARINT) => millis = int64(rd.varint()?),
            (4, WT_VARINT) => cached_locally = rd.varint()? != 0,
            (5, WT_VARINT) => status = int64(rd.varint()?),
            (8, WT_LEN) => {
                cached_remotely = false;
                Rd::new(rd.len_bytes()?).each(|f, wt, rd| {
                    match (f, wt) {
                        (6, WT_VARINT) => cached_remotely = rd.varint()? != 0,
                        _ => rd.skip(wt)?,
                    }
                    Ok(())
                })?;
            }
            (11, WT_LEN) => duration = Some(duration_ms(rd.len_bytes()?)?),
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    let duration_ms = nonzero(millis).and_then(|m| u64::try_from(m).ok()).or(duration.flatten());
    Ok(Payload::TestResult {
        label: id.label,
        run: u32_or_zero(id.run),
        shard: u32_or_zero(id.shard),
        attempt: u32_or_zero(id.attempt),
        status: test_status(status),
        cached: cached_locally || cached_remotely,
        duration_ms,
        outputs,
    })
}

fn test_summary(b: &[u8], id: Id) -> Result<Payload, Bad> {
    let (mut overall, mut total, mut passed, mut failed) = (0i64, 0i64, Vec::new(), Vec::new());
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_VARINT) => total = int32(rd.varint()?),
            (3, WT_LEN) => passed.push(file(rd.len_bytes()?)?),
            (4, WT_LEN) => failed.push(file(rd.len_bytes()?)?),
            (5, WT_VARINT) => overall = int64(rd.varint()?),
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    Ok(Payload::TestSummary {
        label: id.label,
        overall: test_status(overall),
        total_run: u32_or_zero(total),
        failed,
        passed,
    })
}

fn aborted(b: &[u8], kind: &str, id: Id) -> Result<Payload, Bad> {
    let (mut reason, mut description) = (0i64, String::new());
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_VARINT) => reason = int64(rd.varint()?),
            (2, WT_LEN) => description = rd.string()?,
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    // HG `BepServer.getLabelForAbortedEvent` (as the JSON decoder).
    let label = match kind {
        "targetConfigured" | "unconfiguredLabel" | "configuredLabel" | "testResult" => non_empty(id.label),
        "pattern" | "patternSkipped" => id.pattern.into_iter().find(|p| !p.is_empty()),
        _ => None,
    };
    Ok(Payload::Aborted { label, reason: abort_reason(reason).to_string(), description })
}

fn finished(b: &[u8]) -> Result<Payload, Bad> {
    let (mut overall_success, mut exit) = (false, None::<(String, i64)>);
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_VARINT) => overall_success = rd.varint()? != 0,
            (3, WT_LEN) => {
                let (mut name, mut code) = (String::new(), 0i64);
                Rd::new(rd.len_bytes()?).each(|f, wt, rd| {
                    match (f, wt) {
                        (1, WT_LEN) => name = rd.string()?,
                        (2, WT_VARINT) => code = int32(rd.varint()?),
                        _ => rd.skip(wt)?,
                    }
                    Ok(())
                })?;
                exit = Some((name, code));
            }
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    // proto3: `overall_success = false` is absent, so only an exit code makes a failure (as in JSON).
    let _ = overall_success;
    let (code, name) = match exit {
        Some((name, code)) => (i32::try_from(code).unwrap_or(0), name),
        None => (0, String::new()),
    };
    let name = if name.is_empty() && code == 0 { "SUCCESS".to_string() } else { name };
    Ok(Payload::Finished { exit_code: code, exit_name: name })
}

fn configuration(b: &[u8], id: Id) -> Result<Payload, Bad> {
    let (mut mnemonic, mut platform, mut cpu, mut is_tool) = (String::new(), String::new(), String::new(), false);
    Rd::new(b).each(|f, wt, rd| {
        match (f, wt) {
            (1, WT_LEN) => mnemonic = rd.string()?,
            (2, WT_LEN) => platform = rd.string()?,
            (3, WT_LEN) => cpu = rd.string()?,
            (5, WT_VARINT) => is_tool = rd.varint()? != 0,
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    Ok(Payload::Configuration { id: id.id, mnemonic, platform, cpu, is_tool })
}

/// Decodes one `BuildEvent` message (without its length prefix) exactly as the JSON decoder decodes the JSON form of
/// the same event. `None` for malformed protobuf.
pub fn decode_event(msg: &[u8]) -> Option<BepEvent> {
    decode(msg).ok()
}

fn decode(msg: &[u8]) -> Result<BepEvent, Bad> {
    let mut id_bytes = None;
    let mut last = false;
    // Payload messages by BuildEvent field number (only those the JSON decoder reads; the last occurrence wins).
    let mut payloads: [Option<&[u8]>; 19] = [None; 19];
    Rd::new(msg).each(|f, wt, rd| {
        match (f, wt) {
            (E_ID, WT_LEN) => id_bytes = Some(rd.len_bytes()?),
            (E_LAST_MESSAGE, WT_VARINT) => last = rd.varint()? != 0,
            (f, WT_LEN) if (f as usize) < payloads.len() => {
                let b = rd.len_bytes()?;
                if let Some(slot) = payloads.get_mut(f as usize) {
                    *slot = Some(b);
                }
            }
            _ => rd.skip(wt)?,
        }
        Ok(())
    })?;
    let (field, id) = match id_bytes.map(id_variant).transpose()?.flatten() {
        Some((field, bytes)) => (Some(field), decode_id_variant(field, bytes)?),
        None => (None, Id::default()),
    };
    let get = |f: u32| payloads.get(f as usize).copied().flatten();
    // Same precedence as the JSON decoder (`decode::to_payload`).
    let payload = if let Some(b) = get(E_ABORTED) {
        aborted(b, field.and_then(id_kind_name).unwrap_or(""), id)?
    } else if let Some(b) = get(E_STARTED) {
        started(b)?
    } else if let Some(b) = get(E_OPTIONS_PARSED) {
        options_parsed(b)?
    } else if let Some(b) = get(E_PROGRESS) {
        progress(b)?
    } else if let Some(b) = get(E_NAMED_SET) {
        named_set(b, id)?
    } else if let Some(b) = get(E_CONFIGURED) {
        configured(b, id)?
    } else if let Some(b) = get(E_COMPLETED) {
        completed(b, id)?
    } else if let Some(b) = get(E_ACTION) {
        action(b, id)?
    } else if let Some(b) = get(E_TEST_RESULT) {
        test_result(b, id)?
    } else if let Some(b) = get(E_TEST_SUMMARY) {
        test_summary(b, id)?
    } else if let Some(b) = get(E_FINISHED) {
        finished(b)?
    } else if let Some(b) = get(E_CONFIGURATION) {
        configuration(b, id)?
    } else {
        Payload::Other(field.map(kind_string).unwrap_or_default())
    };
    Ok(BepEvent { payload, last })
}

/// The event id kind of a `BuildEvent` message from its first bytes (the `id` field, which Bazel writes first):
/// `"pattern"`, `"namedSet"`, … `None` when the head does not show it.
pub fn id_kind(head: &[u8]) -> Option<String> {
    id_field(head).map(kind_string)
}

/// The `BuildEventId` oneof field number of a message head (see [`id_kind`]).
fn id_field(head: &[u8]) -> Option<u32> {
    let mut rd = Rd::new(head);
    while !rd.is_empty() {
        let (f, wt) = rd.key().ok()?;
        if f == E_ID && wt == WT_LEN {
            // Only inside the id (an empty id must not read the next top-level key); the head may cut it short.
            let n = usize::try_from(rd.varint().ok()?).ok()?;
            let mut id = Rd::new(rd.b.get(..n).unwrap_or(rd.b));
            let (vf, vwt) = id.key().ok()?;
            return (vwt == WT_LEN).then_some(vf);
        }
        rd.skip(wt).ok()?;
    }
    None
}

/// `last_message` of a complete message (top-level fields only); `false` when malformed.
fn last_flag(msg: &[u8]) -> bool {
    let mut last = false;
    let _ = Rd::new(msg).each(|f, wt, rd| {
        if f == E_LAST_MESSAGE && wt == WT_VARINT {
            last = rd.varint()? != 0;
            Ok(())
        } else {
            rd.skip(wt)
        }
    });
    last
}

/// The oneof field number of an id kind name (`"pattern"` → 4; `"id<N>"` → N); `None` for names that are no id kind.
fn kind_field(name: &str) -> Option<u32> {
    ID_KINDS
        .iter()
        .find(|(_, n)| *n == name)
        .map(|(f, _)| *f)
        .or_else(|| name.strip_prefix("id").and_then(|n| n.parse().ok()))
}

// ---------------------------------------------------------------------------------------------------------------
// Streaming tail
// ---------------------------------------------------------------------------------------------------------------

/// Walks the top-level fields of a message as its bytes stream past (nothing buffered) to see `last_message`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Scan {
    /// Reading a field key (`v` so far, `n` bytes).
    Key { v: u64, n: u32 },
    /// Reading a varint value of field `field`.
    Varint { field: u32, v: u64, n: u32 },
    /// Reading a length prefix.
    Len { v: u64, n: u32 },
    /// Skipping `0` more bytes of a value.
    Skip(u64),
    /// Malformed: ignore the rest.
    Dead,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Scanner {
    st: Scan,
    last: bool,
}

impl Scanner {
    fn new() -> Self {
        Scanner { st: Scan::Key { v: 0, n: 0 }, last: false }
    }

    fn feed(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while !rest.is_empty() {
            if let Scan::Skip(n) = self.st {
                let take = usize::try_from(n).map_or(rest.len(), |n| n.min(rest.len()));
                rest = rest.get(take..).unwrap_or(&[]);
                let left = n.saturating_sub(take as u64);
                self.st = if left == 0 { Scan::Key { v: 0, n: 0 } } else { Scan::Skip(left) };
                continue;
            }
            if self.st == Scan::Dead {
                return;
            }
            let Some((&b, after)) = rest.split_first() else { return };
            rest = after;
            self.st = match self.st {
                Scan::Key { v, n } => match accumulate(v, n, b) {
                    Err(()) => Scan::Dead,
                    Ok(Err((v, n))) => Scan::Key { v, n },
                    Ok(Ok(k)) => match (k >> 3, (k & 7) as u8) {
                        (0, _) => Scan::Dead,
                        (f, WT_VARINT) => Scan::Varint { field: u32::try_from(f).unwrap_or(0), v: 0, n: 0 },
                        (_, WT_I64) => Scan::Skip(8),
                        (_, WT_LEN) => Scan::Len { v: 0, n: 0 },
                        (_, WT_I32) => Scan::Skip(4),
                        _ => Scan::Dead,
                    },
                },
                Scan::Varint { field, v, n } => match accumulate(v, n, b) {
                    Err(()) => Scan::Dead,
                    Ok(Err((v, n))) => Scan::Varint { field, v, n },
                    Ok(Ok(v)) => {
                        if field == E_LAST_MESSAGE {
                            self.last = v != 0;
                        }
                        Scan::Key { v: 0, n: 0 }
                    }
                },
                Scan::Len { v, n } => match accumulate(v, n, b) {
                    Err(()) => Scan::Dead,
                    Ok(Err((v, n))) => Scan::Len { v, n },
                    Ok(Ok(0)) => Scan::Key { v: 0, n: 0 },
                    Ok(Ok(len)) => Scan::Skip(len),
                },
                Scan::Skip(_) | Scan::Dead => Scan::Dead,
            };
        }
    }
}

/// One varint byte: `Ok(Ok(value))` when complete, `Ok(Err((v, n)))` to continue, `Err` when longer than 10 bytes.
#[allow(clippy::type_complexity)]
fn accumulate(v: u64, n: u32, b: u8) -> Result<Result<u64, (u64, u32)>, ()> {
    if n >= 10 {
        return Err(());
    }
    let v = v | (u64::from(b & 0x7f) << (7 * n));
    if b < 0x80 { Ok(Ok(v)) } else { Ok(Err((v, n + 1))) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    /// Reading a length prefix (`buf` holds the first bytes of a split one).
    Len,
    /// Collecting a message of `len` bytes into `buf`; `decided` once its head was checked against the skip list.
    Body { len: usize, decided: bool },
    /// Streaming past a skipped or too-large message: `remaining` bytes left.
    Drop { remaining: u64, total: u64, kind: String, skipped: bool, scan: Scanner },
    /// A length prefix was not a varint: framing lost, the rest is ignored.
    Broken,
}

/// After an event, a buffer whose capacity grew beyond this is released (steady memory stays small).
const KEEP_CAPACITY: usize = 1 << 20;

/// Streaming binary BEP reader: the binary twin of [`BepTail`](crate::tail::BepTail) (same items, skip list and
/// limits), fed with the bytes appended to `--build_event_binary_file` since the last call.
#[derive(Debug, Clone)]
pub struct BepProtoTail {
    /// Skipped id kinds as `BuildEventId` field numbers.
    skip: Vec<u32>,
    max_line: usize,
    offset: u64,
    buf: Vec<u8>,
    mode: Mode,
    invalid: u64,
    ignored: u64,
    finished: bool,
}

impl BepProtoTail {
    /// `skip_kinds`: event id kinds skipped without materialising, whatever their size. `max_line`: any other event
    /// longer than this many bytes is reported as [`TailItem::TooLarge`].
    pub fn new(skip_kinds: &[&str], max_line: usize) -> Self {
        BepProtoTail {
            skip: skip_kinds.iter().filter_map(|s| kind_field(s)).collect(),
            max_line,
            offset: 0,
            buf: Vec::new(),
            mode: Mode::Len,
            invalid: 0,
            ignored: 0,
            finished: false,
        }
    }

    /// [`SKIP_KINDS`] and [`NATIVE_MAX_LINE`].
    pub fn native() -> Self {
        Self::new(SKIP_KINDS, NATIVE_MAX_LINE)
    }

    /// Bytes fed so far (the daemon's next `read_at` offset).
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Messages that were not valid `BuildEvent`s (or ended the stream truncated).
    pub fn invalid_events(&self) -> u64 {
        self.invalid
    }

    /// Bytes ignored after the framing was lost (a length prefix that is not a varint).
    pub fn ignored_bytes(&self) -> u64 {
        self.ignored
    }

    /// Whether the event with `last_message` was seen.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Capacity of the internal message buffer (bounded by the largest decoded event, released after 1 MiB).
    pub fn buffer_capacity(&self) -> usize {
        self.buf.capacity()
    }

    fn is_skipped(&self, field: Option<u32>) -> bool {
        field.is_some_and(|f| self.skip.contains(&f))
    }

    /// Feed bytes appended to the file since the last call; items are appended to `out` in stream order.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<TailItem>) {
        self.offset = self.offset.saturating_add(bytes.len() as u64);
        let mut rest = bytes;
        while !rest.is_empty() {
            match &mut self.mode {
                Mode::Broken => {
                    self.ignored = self.ignored.saturating_add(rest.len() as u64);
                    return;
                }
                Mode::Len if self.buf.is_empty() => match varint_prefix(rest) {
                    Ok((len, n)) => {
                        rest = rest.get(n..).unwrap_or(&[]);
                        // Fast path: a small, complete message straight from the chunk.
                        if let Some(l) = usize::try_from(len).ok().filter(|&l| l <= HEAD_BYTES.min(self.max_line))
                            && let Some((msg, after)) = rest.split_at_checked(l)
                        {
                            self.whole(msg, out);
                            rest = after;
                        } else {
                            self.start(len, out);
                        }
                    }
                    Err(VarintErr::Truncated) => {
                        self.buf.extend_from_slice(rest);
                        return;
                    }
                    // `rest` (bad prefix included) is counted by the `Broken` arm next.
                    Err(VarintErr::TooLong) => self.broken(0),
                },
                Mode::Len => {
                    let Some((&b, after)) = rest.split_first() else { return };
                    rest = after;
                    self.buf.push(b);
                    match varint_prefix(&self.buf) {
                        Ok((len, _)) => {
                            self.buf.clear();
                            self.start(len, out);
                        }
                        Err(VarintErr::Truncated) => {}
                        Err(VarintErr::TooLong) => {
                            let prefix = self.buf.len();
                            self.buf.clear();
                            self.broken(prefix);
                        }
                    }
                }
                Mode::Body { len, decided } => {
                    let (len, decided) = (*len, *decided);
                    // Collect up to the head first (to check the skip list), then up to the whole message.
                    let target = if decided { len } else { len.min(HEAD_BYTES) };
                    let need = target.saturating_sub(self.buf.len());
                    let (part, after) = rest.split_at_checked(need).unwrap_or((rest, &[]));
                    self.buf.extend_from_slice(part);
                    rest = after;
                    if self.buf.len() < target {
                        return;
                    }
                    if self.buf.len() >= len {
                        let msg = std::mem::take(&mut self.buf);
                        self.whole(&msg, out);
                        self.buf = msg;
                        self.buf.clear();
                        if self.buf.capacity() > KEEP_CAPACITY {
                            self.buf = Vec::new();
                        }
                        self.mode = Mode::Len;
                    } else {
                        // Head complete, message longer than the head.
                        let field = id_field(&self.buf);
                        let skipped = self.is_skipped(field);
                        if skipped || len > self.max_line {
                            let mut scan = Scanner::new();
                            scan.feed(&self.buf);
                            let remaining = (len - self.buf.len()) as u64;
                            self.buf.clear();
                            let kind = field.map(kind_string).unwrap_or_default();
                            self.mode = Mode::Drop { remaining, total: len as u64, kind, skipped, scan };
                        } else {
                            self.mode = Mode::Body { len, decided: true };
                        }
                    }
                }
                Mode::Drop { remaining, total, kind, skipped, scan } => {
                    let take = usize::try_from(*remaining).map_or(rest.len(), |r| r.min(rest.len()));
                    let (part, after) = rest.split_at_checked(take).unwrap_or((rest, &[]));
                    scan.feed(part);
                    rest = after;
                    *remaining = remaining.saturating_sub(take as u64);
                    if *remaining == 0 {
                        let id_kind = std::mem::take(kind);
                        let bytes = *total;
                        let item = if *skipped {
                            TailItem::Skipped { id_kind, bytes }
                        } else {
                            TailItem::TooLarge { id_kind, bytes }
                        };
                        let last = scan.last;
                        self.mode = Mode::Len;
                        out.push(item);
                        if last {
                            self.mark_finished(out);
                        }
                    }
                }
            }
        }
    }

    /// End of stream (Bazel exited): a message cut off by the end of the file is counted as invalid.
    pub fn end_of_stream(&mut self, out: &mut Vec<TailItem>) {
        let _ = out;
        let pending = match &self.mode {
            Mode::Len => !self.buf.is_empty(),
            Mode::Body { .. } | Mode::Drop { .. } => true,
            Mode::Broken => false,
        };
        if pending {
            self.invalid += 1;
        }
        self.buf = Vec::new();
        if self.mode != Mode::Broken {
            self.mode = Mode::Len;
        }
    }

    /// A message of known length `len` starts after its prefix.
    fn start(&mut self, len: u64, out: &mut Vec<TailItem>) {
        match usize::try_from(len) {
            Ok(0) => self.whole(&[], out),
            Ok(len) => self.mode = Mode::Body { len, decided: len <= HEAD_BYTES && len <= self.max_line },
            Err(_) => {
                // Longer than the address space: certainly too large; the kind is unknown until the head arrives,
                // which the Drop scanner does not keep — report it without a kind.
                self.mode = Mode::Drop {
                    remaining: len,
                    total: len,
                    kind: String::new(),
                    skipped: false,
                    scan: Scanner::new(),
                };
            }
        }
    }

    /// A complete message (≤ head size, or collected in full).
    fn whole(&mut self, msg: &[u8], out: &mut Vec<TailItem>) {
        let field = id_field(msg);
        let skipped = self.is_skipped(field);
        if skipped || msg.len() > self.max_line {
            let (id_kind, bytes) = (field.map(kind_string).unwrap_or_default(), msg.len() as u64);
            out.push(if skipped {
                TailItem::Skipped { id_kind, bytes }
            } else {
                TailItem::TooLarge { id_kind, bytes }
            });
            if last_flag(msg) {
                self.mark_finished(out);
            }
            return;
        }
        match decode_event(msg) {
            Some(e) => {
                let last = e.last;
                out.push(TailItem::Event(e));
                if last {
                    self.mark_finished(out);
                }
            }
            None => self.invalid += 1,
        }
    }

    /// Framing lost. `consumed`: bytes of the bad prefix already taken out of the chunk (a split prefix); the rest of
    /// the chunk is counted by the `Broken` arm of [`Self::feed`] (counting it here too doubled the count).
    fn broken(&mut self, consumed: usize) {
        self.mode = Mode::Broken;
        self.invalid += 1;
        self.ignored = self.ignored.saturating_add(consumed as u64);
    }

    fn mark_finished(&mut self, out: &mut Vec<TailItem>) {
        self.finished = true;
        out.push(TailItem::Finished);
    }
}

/// Decodes a whole binary BEP file (nothing skipped, no size limit): the events in order; malformed messages are
/// dropped. The binary counterpart of [`BepReader::feed_full_text`](crate::BepReader::feed_full_text).
pub fn decode_all(bytes: &[u8]) -> Vec<BepEvent> {
    let mut t = BepProtoTail::new(&[], usize::MAX);
    let mut items = Vec::new();
    t.feed(bytes, &mut items);
    t.end_of_stream(&mut items);
    items
        .into_iter()
        .filter_map(|i| match i {
            TailItem::Event(e) => Some(e),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests;
