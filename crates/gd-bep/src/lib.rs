//! Build Event Protocol (JSON) reader and model, build diagnostics, progress, console classification, JUnit XML and
//! LCOV (docs/DESIGN.md §2.4.9, WP7).
//!
//! BEP JSON is read whole (≤ 16 MiB, host limit) but decoded event by event, never into one `Value` tree (D12).
//! Behaviour follows hirschgarten (`HG/intellij.bazel.backend/src/org/jetbrains/bazel/server/{bep,diagnostics}`,
//! `run/testResults/TestXmlParser.kt`), adapted from the binary BEP stream to `--build_event_json_file` (proto3 JSON,
//! camelCase field names, int64 values as strings).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub mod console;
mod decode;
pub mod diagnostics;
pub mod junit;
pub mod lcov;
pub mod progress;
pub mod proto;
pub mod tail;

/// A `build_event_stream.File`: `uri` (`file://…` locally, `bytestream://…` remotely), the output-root relative
/// `path_prefix` segments + `name`, or `inline` contents (decoded from proto `bytes`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct BepFile {
    pub name: String,
    pub uri: Option<String>,
    pub path_prefix: Vec<String>,
    pub inline: Option<String>,
}

/// `build_event_stream.TestStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TestStatus {
    Passed,
    Flaky,
    Timeout,
    Failed,
    Incomplete,
    RemoteFailure,
    FailedToBuild,
    ToolHaltedBeforeTesting,
    NoStatus,
}

impl TestStatus {
    /// From the proto enum name (`"PASSED"`, `"FAILED_TO_BUILD"`, …); unknown names are `NoStatus`.
    pub fn from_bep_name(name: &str) -> Self {
        match name {
            "PASSED" => Self::Passed,
            "FLAKY" => Self::Flaky,
            "TIMEOUT" => Self::Timeout,
            "FAILED" => Self::Failed,
            "INCOMPLETE" => Self::Incomplete,
            "REMOTE_FAILURE" => Self::RemoteFailure,
            "FAILED_TO_BUILD" => Self::FailedToBuild,
            "TOOL_HALTED_BEFORE_TESTING" => Self::ToolHaltedBeforeTesting,
            _ => Self::NoStatus,
        }
    }

    /// The proto enum name.
    pub fn bep_name(self) -> &'static str {
        match self {
            Self::Passed => "PASSED",
            Self::Flaky => "FLAKY",
            Self::Timeout => "TIMEOUT",
            Self::Failed => "FAILED",
            Self::Incomplete => "INCOMPLETE",
            Self::RemoteFailure => "REMOTE_FAILURE",
            Self::FailedToBuild => "FAILED_TO_BUILD",
            Self::ToolHaltedBeforeTesting => "TOOL_HALTED_BEFORE_TESTING",
            Self::NoStatus => "NO_STATUS",
        }
    }

    /// `Passed` and `Flaky` (the target passed eventually).
    pub fn is_success(self) -> bool {
        matches!(self, Self::Passed | Self::Flaky)
    }
}

/// The decoded payload of one BEP event (only the fields the plugin uses).
#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    Started {
        command: String,
        build_tool_version: String,
        uuid: String,
    },
    /// `optionsParsed.cmdLine`: the effective (rc-expanded) options.
    OptionsParsed {
        cmd_line: Vec<String>,
    },
    Progress {
        stdout: String,
        stderr: String,
    },
    NamedSet {
        id: String,
        files: Vec<BepFile>,
        file_sets: Vec<String>,
    },
    /// `kind` is `configured.targetKind` without the trailing `" rule"` (`"genrule rule"` → `"genrule"`).
    TargetConfigured {
        label: String,
        kind: Option<String>,
        tags: Vec<String>,
    },
    /// One per target and one per target+aspect (`aspect` set) when `--aspects` is used.
    TargetCompleted {
        label: String,
        aspect: Option<String>,
        config: Option<String>,
        success: bool,
        /// `(name, file_set ids, incomplete)`.
        output_groups: Vec<(String, Vec<String>, bool)>,
    },
    /// Without `--build_event_publish_all_actions` Bazel reports failed actions only.
    ActionCompleted {
        label: Option<String>,
        primary_output: Option<String>,
        success: bool,
        exit_code: Option<i32>,
        stderr: Option<BepFile>,
        mnemonic: Option<String>,
    },
    /// One per (run, shard, attempt); ids are 1-based as Bazel writes them (0 when absent).
    TestResult {
        label: String,
        run: u32,
        shard: u32,
        attempt: u32,
        status: TestStatus,
        /// `cachedLocally` or `executionInfo.cachedRemotely`.
        cached: bool,
        duration_ms: Option<u64>,
        outputs: Vec<BepFile>,
    },
    TestSummary {
        label: String,
        overall: TestStatus,
        total_run: u32,
        failed: Vec<BepFile>,
        passed: Vec<BepFile>,
    },
    /// `label` per HG `getLabelForAbortedEvent`: the id's `targetConfigured`, `unconfiguredLabel`,
    /// `configuredLabel` or `testResult` label, else the first pattern; `None` for other ids. `reason` is the
    /// `AbortReason` name (`"ANALYSIS_FAILURE"`, `"NO_BUILD"`, …).
    Aborted {
        label: Option<String>,
        reason: String,
        description: String,
    },
    Finished {
        exit_code: i32,
        exit_name: String,
    },
    Configuration {
        id: String,
        mnemonic: String,
        platform: String,
        cpu: String,
        is_tool: bool,
    },
    /// Event id kind.
    Other(String),
}

/// One decoded event; `last` = `lastMessage` (the final event of the stream).
#[derive(Debug, Clone, PartialEq)]
pub struct BepEvent {
    pub payload: Payload,
    pub last: bool,
}

/// Incremental NDJSON reader: partial-line buffer, consumed byte count.
///
/// The host can only re-read the whole (growing) file, so [`BepReader::feed_full_text`] is called with the complete
/// current text each time; only complete lines past the consumed prefix are decoded. A rewritten file (shorter than
/// the consumed prefix, or with a different first line — data-dir names are reused) restarts from the beginning.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BepReader {
    consumed: usize,
    /// Length (incl. newline) and FNV hash of the first line, to detect a rewritten file.
    head: Option<(usize, u64)>,
    invalid: usize,
}

impl BepReader {
    /// A reader at the start of the file.
    pub fn new() -> Self {
        Self::default()
    }

    /// Handles re-reads of a growing file (skips the consumed prefix).
    ///
    /// A trailing line without `'\n'` is decoded only when it already is a complete JSON object (a proper prefix of
    /// an object is never valid JSON); otherwise it waits for the next call. Lines that do not decode are skipped
    /// and counted ([`BepReader::invalid_lines`]).
    pub fn feed_full_text(&mut self, whole_file: &str) -> Vec<BepEvent> {
        let rewritten = match self.head {
            Some((len, hash)) => whole_file.get(..len).is_none_or(|s| gd_core::fnv1a64(s.as_bytes()) != hash),
            None => false,
        };
        if rewritten || whole_file.len() < self.consumed || !whole_file.is_char_boundary(self.consumed) {
            *self = Self::default();
        }
        let mut events = Vec::new();
        let mut rest = whole_file.get(self.consumed..).unwrap_or("");
        while !rest.is_empty() {
            let (line, advance, complete) = match rest.find('\n') {
                Some(i) => (rest.get(..i).unwrap_or(""), i + 1, true),
                None => (rest, rest.len(), false),
            };
            let trimmed = line.trim();
            if !complete {
                // Possibly still being written: take it only if it is already a whole event.
                if !trimmed.ends_with('}') {
                    break;
                }
                match decode::decode_line(trimmed) {
                    Some(e) => events.push(e),
                    None => break,
                }
            } else if !trimmed.is_empty() {
                match decode::decode_line(trimmed) {
                    Some(e) => events.push(e),
                    None => self.invalid += 1,
                }
            }
            if self.consumed == 0 {
                // The first line (the `started` event) identifies this file.
                self.head = whole_file.get(..advance).map(|s| (advance, gd_core::fnv1a64(s.as_bytes())));
            }
            self.consumed += advance;
            rest = rest.get(advance..).unwrap_or("");
        }
        events
    }

    /// Bytes of the file consumed so far (complete lines).
    pub fn consumed(&self) -> usize {
        self.consumed
    }

    /// Number of complete lines that were not valid BEP JSON objects.
    pub fn invalid_lines(&self) -> usize {
        self.invalid
    }
}

/// Abort reasons that never become diagnostics (HG `BepServer.abortReasonsToIgnore`).
pub const IGNORED_ABORT_REASONS: &[&str] = &["NO_ANALYZE", "NO_BUILD", "SKIPPED"];

/// Abort reasons reported as warnings rather than errors (HG `BepServer.abortReasonWarnOnly`).
pub const WARNING_ABORT_REASONS: &[&str] = &["REMOTE_ENVIRONMENT_FAILURE", "INCOMPLETE"];

/// Named sets, roots, tests, actions, finished.
///
/// Keeps named sets plus the payloads the queries below need (target/test/abort/finish events and failed actions);
/// `Progress` and `Other` events are not retained. A `Started` event resets the model (HG `consumeBuildStartedEvent`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BepModel {
    named_sets: BTreeMap<String, (Vec<BepFile>, Vec<String>)>,
    events: Vec<Payload>,
}

impl BepModel {
    /// An empty model.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one event (in stream order).
    pub fn apply(&mut self, e: &BepEvent) {
        match &e.payload {
            Payload::Started { .. } => {
                self.named_sets.clear();
                self.events.clear();
                self.events.push(e.payload.clone());
            }
            Payload::NamedSet { id, files, file_sets } => {
                self.named_sets.insert(id.clone(), (files.clone(), file_sets.clone()));
            }
            Payload::Progress { .. } | Payload::Other(_) => {}
            Payload::ActionCompleted { success: true, .. } => {}
            p => self.events.push(p.clone()),
        }
    }

    /// BFS closure over named sets from TargetCompleted.
    ///
    /// Union over every `TargetCompleted` (target and target+aspect) of the files reachable from its `group`
    /// output-group file sets (HG `BepOutput.filesByInfoOutputGroup`); each file once, in BFS order.
    pub fn output_group_files(&self, group: &str) -> Vec<BepFile> {
        let mut queue: VecDeque<&str> = VecDeque::new();
        for p in &self.events {
            if let Payload::TargetCompleted { output_groups, .. } = p {
                for (name, sets, _) in output_groups {
                    if name == group {
                        queue.extend(sets.iter().map(String::as_str));
                    }
                }
            }
        }
        let mut visited: BTreeSet<&str> = BTreeSet::new();
        let mut seen: BTreeSet<(&Option<String>, &Vec<String>, &String)> = BTreeSet::new();
        let mut out = Vec::new();
        while let Some(id) = queue.pop_front() {
            if !visited.insert(id) {
                continue;
            }
            let Some((files, children)) = self.named_sets.get(id) else { continue };
            for f in files {
                if seen.insert((&f.uri, &f.path_prefix, &f.name)) {
                    out.push(f.clone());
                }
            }
            queue.extend(children.iter().map(String::as_str));
        }
        out
    }

    /// Labels of all `TargetCompleted` events (successful or not), sorted, each once (HG `rootTargets`).
    pub fn root_labels(&self) -> Vec<String> {
        let set: BTreeSet<&str> = self
            .events
            .iter()
            .filter_map(|p| match p {
                Payload::TargetCompleted { label, .. } if !label.is_empty() => Some(label.as_str()),
                _ => None,
            })
            .collect();
        set.into_iter().map(str::to_string).collect()
    }

    /// `ActionCompleted` events with `success == false`, in stream order.
    pub fn failed_actions(&self) -> Vec<&Payload> {
        self.events.iter().filter(|p| matches!(p, Payload::ActionCompleted { success: false, .. })).collect()
    }

    /// All `TestResult` events, in stream order.
    pub fn test_results(&self) -> Vec<&Payload> {
        self.events.iter().filter(|p| matches!(p, Payload::TestResult { .. })).collect()
    }

    /// All `TestSummary` events, in stream order.
    pub fn test_summaries(&self) -> Vec<&Payload> {
        self.events.iter().filter(|p| matches!(p, Payload::TestSummary { .. })).collect()
    }

    /// test.xml per (label, shard, run, attempt) from `TestResult.outputs[name == "test.xml"]` (authoritative location;
    /// path guessing from `bazel-testlogs` is only a fallback because it ignores the configuration).
    /// `(label, shard, run, attempt, abs path)`, sorted.
    pub fn test_xml_locations(&self, exec_root: &str) -> Vec<(String, u32, u32, u32, String)> {
        self.test_output_locations(exec_root, "test.xml")
    }

    /// Like [`BepModel::test_xml_locations`] for any test action output (`"test.log"`, `"test.lcov"`, …).
    pub fn test_output_locations(&self, exec_root: &str, output: &str) -> Vec<(String, u32, u32, u32, String)> {
        let mut out: Vec<(String, u32, u32, u32, String)> = Vec::new();
        for p in &self.events {
            if let Payload::TestResult { label, run, shard, attempt, outputs, .. } = p {
                for f in outputs.iter().filter(|f| f.name == output) {
                    if let Some(path) = file_path(f, exec_root) {
                        out.push((label.clone(), *shard, *run, *attempt, path));
                    }
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// `Aborted` events except NO_ANALYZE / NO_BUILD / SKIPPED, and failed actions without parsable stderr, as
    /// `(label, message)` — turned into diagnostics on the label's BUILD file (§4.2.2 S11, §4.3).
    ///
    /// Messages follow HG `BepServer`: `"<REASON>: <label>\n<description>"` and
    /// `"<label>: action failure for <primary output>[\n<stderr>]"`. Aborts without a label or without a
    /// description are skipped (HG reports those only grouped by root cause, which needs child ids the frozen
    /// payload does not carry). Without a reader only inline stderr can be inspected, so a failed action whose
    /// stderr is a file is always reported; use [`BepModel::failure_notes_with`] to read it.
    pub fn failure_notes(&self) -> Vec<(Option<String>, String)> {
        self.failure_notes_with(&|_| None)
    }

    /// [`BepModel::failure_notes`] with a reader for stderr files (`None` = unreadable): failed actions whose stderr
    /// yields compiler diagnostics are omitted (they are reported by [`BepModel::action_diagnostics`]).
    pub fn failure_notes_with(&self, read: &dyn Fn(&BepFile) -> Option<String>) -> Vec<(Option<String>, String)> {
        let mut notes = Vec::new();
        for p in &self.events {
            match p {
                Payload::Aborted { label: Some(label), reason, description }
                    if !IGNORED_ABORT_REASONS.contains(&reason.as_str()) && !description.is_empty() =>
                {
                    notes.push((Some(label.clone()), format!("{reason}: {label}\n{description}")));
                }
                Payload::ActionCompleted { label, primary_output, success: false, stderr, mnemonic, .. } => {
                    let text = stderr.as_ref().and_then(|f| f.inline.clone().or_else(|| read(f)));
                    let text = text.map(|t| gd_core::strip_ansi(&t).into_owned());
                    if let Some(t) = &text
                        && diagnostics::has_compiler_diagnostics(t)
                    {
                        continue;
                    }
                    let output = primary_output.as_deref().or(mnemonic.as_deref()).unwrap_or("");
                    let mut msg = match label {
                        Some(l) => format!("{l}: action failure for {output}"),
                        None => format!("action failure for {output}"),
                    };
                    if let Some(t) = text.as_deref().map(str::trim_end).filter(|t| !t.is_empty()) {
                        msg.push('\n');
                        msg.push_str(t);
                    }
                    notes.push((label.clone(), msg));
                }
                _ => {}
            }
        }
        notes
    }

    /// Compiler diagnostics of failed actions (HG `consumeActionCompletedEvent`): stderr from `inline` or `read`,
    /// ANSI-stripped, through [`diagnostics::parse_compiler_output`] with the action's label; deduplicated.
    pub fn action_diagnostics(
        &self,
        read: &dyn Fn(&BepFile) -> Option<String>,
        workspace_root: &str,
        exec_root: &str,
    ) -> Vec<diagnostics::BuildDiag> {
        let mut out = Vec::new();
        for p in &self.events {
            if let Payload::ActionCompleted { label, success: false, stderr: Some(f), .. } = p {
                let Some(text) = f.inline.clone().or_else(|| read(f)) else { continue };
                out.extend(diagnostics::parse_compiler_output(&text, label.as_deref(), workspace_root, exec_root));
            }
        }
        diagnostics::dedup(&mut out);
        out
    }

    /// `(exit code, exit name)` of the `Finished` event, if seen.
    pub fn exit(&self) -> Option<(i32, String)> {
        self.events.iter().rev().find_map(|p| match p {
            Payload::Finished { exit_code, exit_name } => Some((*exit_code, exit_name.clone())),
            _ => None,
        })
    }

    /// `optionsParsed.cmdLine` (effective options incl. rc files; `gd_bazel_cli::parse_effective_options` input).
    pub fn cmd_line(&self) -> Option<&[String]> {
        self.events.iter().find_map(|p| match p {
            Payload::OptionsParsed { cmd_line } => Some(cmd_line.as_slice()),
            _ => None,
        })
    }

    /// The `Started` event (`command`, `build_tool_version`, `uuid`), if seen.
    pub fn started(&self) -> Option<&Payload> {
        self.events.iter().find(|p| matches!(p, Payload::Started { .. }))
    }

    /// `Configuration` events, in stream order.
    pub fn configurations(&self) -> Vec<&Payload> {
        self.events.iter().filter(|p| matches!(p, Payload::Configuration { .. })).collect()
    }

    /// `(label, kind, tags)` of every `TargetConfigured` event, in stream order.
    pub fn configured_targets(&self) -> Vec<(&str, Option<&str>, &[String])> {
        self.events
            .iter()
            .filter_map(|p| match p {
                Payload::TargetConfigured { label, kind, tags } => {
                    Some((label.as_str(), kind.as_deref(), tags.as_slice()))
                }
                _ => None,
            })
            .collect()
    }
}

/// `file://` URI decode, else `exec_root/prefix/name`.
///
/// Non-`file` URIs (`bytestream://…`) fall back to `path_prefix`/`name` when a prefix is present; an execroot-relative
/// path under `external/` resolves against the output base (HG `BazelPathsResolver.resolveOutput`). `None` when no
/// local path can be derived (inline contents only, remote file without prefix, empty name).
pub fn file_path(f: &BepFile, exec_root: &str) -> Option<String> {
    if let Some(uri) = f.uri.as_deref() {
        if let Some(rest) = uri.strip_prefix("file://") {
            // Skip an authority ("file://localhost/x"); "file:///x" has none.
            let path = if rest.starts_with('/') { rest } else { rest.find('/').and_then(|i| rest.get(i..))? };
            let decoded = percent_decode(path);
            // "file:///C:/x" on Windows.
            let bytes = decoded.as_bytes();
            if bytes.len() >= 3
                && bytes.first() == Some(&b'/')
                && bytes.get(1).is_some_and(u8::is_ascii_alphabetic)
                && bytes.get(2) == Some(&b':')
            {
                return decoded.get(1..).map(str::to_string);
            }
            return Some(decoded);
        }
        if f.path_prefix.is_empty() {
            return None;
        }
    } else if f.path_prefix.is_empty() && f.inline.is_some() {
        return None;
    }
    if f.name.is_empty() || exec_root.is_empty() {
        return None;
    }
    let mut rel = f.path_prefix.join("/");
    if !rel.is_empty() {
        rel.push('/');
    }
    rel.push_str(&f.name);
    let rel = gd_core::paths::normalize(&rel);
    if (rel == "external" || rel.starts_with("external/"))
        && let Some(output_base) = output_base_of(exec_root)
    {
        return Some(gd_core::paths::join(output_base, &rel));
    }
    Some(gd_core::paths::join(exec_root, &rel))
}

/// `<output_base>` for an execution root `<output_base>/execroot/<workspace name>`.
fn output_base_of(exec_root: &str) -> Option<&str> {
    let parent = gd_core::paths::parent(exec_root)?;
    if gd_core::paths::file_name(parent) == "execroot" { gd_core::paths::parent(parent) } else { None }
}

/// Decodes `%XX` escapes (invalid escapes are kept literally; invalid UTF-8 is replaced).
fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%'
            && let (Some(h), Some(l)) = (bytes.get(i + 1).and_then(|c| hex(*c)), bytes.get(i + 2).and_then(|c| hex(*c)))
        {
            out.push(h << 4 | l);
            i += 3;
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests;
