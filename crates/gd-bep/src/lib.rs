#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Build Event Protocol (JSON) reader and model, build diagnostics, progress, console classification, JUnit XML and
//! LCOV (docs/DESIGN.md §2.4.9, WP7).
//!
//! BEP JSON is read whole (≤ 16 MiB, host limit) but decoded event by event, never into one `Value` tree (D12).

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct BepFile {
    pub name: String,
    pub uri: Option<String>,
    pub path_prefix: Vec<String>,
    pub inline: Option<String>,
}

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

#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    Started {
        command: String,
        build_tool_version: String,
        uuid: String,
    },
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
    TargetConfigured {
        label: String,
        kind: Option<String>,
        tags: Vec<String>,
    },
    TargetCompleted {
        label: String,
        aspect: Option<String>,
        config: Option<String>,
        success: bool,
        /// `(name, file_set ids, incomplete)`.
        output_groups: Vec<(String, Vec<String>, bool)>,
    },
    ActionCompleted {
        label: Option<String>,
        primary_output: Option<String>,
        success: bool,
        exit_code: Option<i32>,
        stderr: Option<BepFile>,
        mnemonic: Option<String>,
    },
    TestResult {
        label: String,
        run: u32,
        shard: u32,
        attempt: u32,
        status: TestStatus,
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

#[derive(Debug, Clone, PartialEq)]
pub struct BepEvent {
    pub payload: Payload,
    pub last: bool,
}

/// Incremental NDJSON reader: partial-line buffer, consumed byte count.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BepReader {
    consumed: usize,
}

impl BepReader {
    pub fn new() -> Self {
        todo!()
    }

    /// Handles re-reads of a growing file (skips the consumed prefix).
    pub fn feed_full_text(&mut self, whole_file: &str) -> Vec<BepEvent> {
        todo!()
    }

    pub fn consumed(&self) -> usize {
        todo!()
    }
}

/// Named sets, roots, tests, actions, finished.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BepModel {
    named_sets: BTreeMap<String, (Vec<BepFile>, Vec<String>)>,
    events: Vec<Payload>,
}

impl BepModel {
    pub fn new() -> Self {
        todo!()
    }

    pub fn apply(&mut self, e: &BepEvent) {
        todo!()
    }

    /// BFS closure over named sets from TargetCompleted.
    pub fn output_group_files(&self, group: &str) -> Vec<BepFile> {
        todo!()
    }

    pub fn root_labels(&self) -> Vec<String> {
        todo!()
    }

    pub fn failed_actions(&self) -> Vec<&Payload> {
        todo!()
    }

    pub fn test_results(&self) -> Vec<&Payload> {
        todo!()
    }

    /// test.xml per (label, shard, run, attempt) from `TestResult.outputs[name == "test.xml"]` (authoritative location;
    /// path guessing from `bazel-testlogs` is only a fallback because it ignores the configuration).
    /// `(label, shard, run, attempt, abs path)`.
    pub fn test_xml_locations(&self, exec_root: &str) -> Vec<(String, u32, u32, u32, String)> {
        todo!()
    }

    /// `Aborted` events except NO_ANALYZE / NO_BUILD / SKIPPED, and failed actions without parsable stderr, as
    /// `(label, message)` — turned into diagnostics on the label's BUILD file (§4.2.2 S11, §4.3).
    pub fn failure_notes(&self) -> Vec<(Option<String>, String)> {
        todo!()
    }

    pub fn exit(&self) -> Option<(i32, String)> {
        todo!()
    }
}

/// `file://` URI decode, else `exec_root/prefix/name`.
pub fn file_path(f: &BepFile, exec_root: &str) -> Option<String> {
    todo!()
}

pub mod diagnostics {
    /// One compiler/Bazel message located in a file.
    #[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
    pub struct BuildDiag {
        /// Absolute.
        pub path: String,
        /// 1-based.
        pub line: u32,
        pub column: Option<u32>,
        pub severity: gd_core::Severity,
        pub message: String,
        pub label: Option<String>,
    }

    /// HG `CompilerDiagnosticParser`.
    pub fn parse_compiler_output(
        text: &str,
        label: Option<&str>,
        workspace_root: &str,
        exec_root: &str,
    ) -> Vec<BuildDiag> {
        todo!()
    }

    /// HG `BazelOutputMessageParser` (`ERROR:` lines, `File "x", line N`).
    pub fn parse_bazel_messages(text: &str, workspace_root: &str) -> Vec<BuildDiag> {
        todo!()
    }

    /// Incremental use over polled stderr: line buffer + pending multi-line diagnostic.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct StreamParser {
        workspace_root: String,
        exec_root: String,
        line_buf: String,
        pending: Option<BuildDiag>,
    }

    impl StreamParser {
        pub fn new(ws: &str, exec_root: &str) -> Self {
            todo!()
        }

        pub fn feed(&mut self, chunk: &str) -> Vec<BuildDiag> {
            todo!()
        }

        pub fn finish(&mut self) -> Vec<BuildDiag> {
            todo!()
        }
    }

    #[allow(clippy::ptr_arg)] // WP0 stub: the implementation removes elements (needs the Vec API)
    pub fn dedup(d: &mut Vec<BuildDiag>) {
        todo!()
    }
}

pub mod progress {
    #[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
    pub struct Progress {
        pub done: u64,
        pub total: u64,
        pub detail: String,
    }

    /// `"[1,234 / 5,678] ..."` with optional `"(hh:mm:ss) "`.
    pub fn parse_line(line: &str) -> Option<Progress> {
        todo!()
    }

    /// Loading / Analyzing / Building / Testing.
    pub fn phase(line: &str) -> Option<&'static str> {
        todo!()
    }
}

pub mod console {
    use super::TestStatus;

    #[derive(Debug, Clone, PartialEq)]
    pub enum ConsoleLine<'a> {
        /// `"(shard 2 of 4)"`, `"(run 1 of 3)"`.
        TestOutputHeader {
            label: &'a str,
            shard: Option<(u32, u32)>,
            run: Option<(u32, u32)>,
        },
        TestOutputFooter,
        /// `failed_of`: `"FAILED in 2 out of 3"`, `"FLAKY, failed in 1 out of 2"`.
        Summary {
            label: &'a str,
            status: TestStatus,
            cached: bool,
            seconds: Option<f64>,
            failed_of: Option<(u32, u32)>,
        },
        /// `"Stats over 4 runs: max = …"`.
        StatsOverRuns {
            label: Option<&'a str>,
        },
        Other,
    }

    /// Input ANSI-stripped; also FAILED TO BUILD, SKIPPED, NO STATUS.
    pub fn classify(line: &str) -> ConsoleLine<'_> {
        todo!()
    }
}

pub mod junit {
    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct TestCase {
        pub name: String,
        pub class_name: Option<String>,
        pub time_s: Option<f64>,
        pub failure: Option<Failure>,
        pub skipped: Option<String>,
        pub stdout: Option<String>,
        pub file: Option<String>,
        pub line: Option<u32>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct Failure {
        pub message: String,
        pub kind: Option<String>,
        pub details: String,
        pub is_error: bool,
    }

    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct TestSuite {
        pub name: String,
        pub cases: Vec<TestCase>,
        pub suites: Vec<TestSuite>,
        pub time_s: Option<f64>,
    }

    /// `<testsuites>`/`<testsuite>` nesting.
    pub fn parse(xml: &str) -> Result<Vec<TestSuite>, String> {
        todo!()
    }
}

pub mod lcov {
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct FileCoverage {
        pub path: String,
        /// `(1-based line, hits)`.
        pub lines: Vec<(u32, u64)>,
    }

    pub fn parse(text: &str) -> Vec<FileCoverage> {
        todo!()
    }
}
