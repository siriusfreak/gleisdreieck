//! Bazel argv for run/test/build/coverage (DESIGN.md §4.4.1–§4.4.3) and the JVM debug patch (§4.4.2, HG
//! `JvmRunHandler.kt:120-130`, verified U-8).
//!
//! Canonical shape: `[cmd, labels…, flags…, (-- program args)]`. Flag order of a test config (§4.4.1):
//! `test <labels> --build_event_json_file=<bep> --test_output=<o> --curses=no --color=<c> <test env>
//! [--remote_download_regex ×3 (≥ 7)] <build_flags> <extraBazelFlags> <request flags> [--test_filter] [--test_arg…]`;
//! the explicit filter comes after the user's flags so it wins (HG `ExecuteService.test`).

use super::filter;

/// Bazel command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// `bazel build`.
    Build,
    /// `bazel test`.
    Test,
    /// `bazel run`.
    Run,
    /// `bazel coverage` (Later, B15).
    Coverage,
}

impl Mode {
    /// The Bazel command word.
    pub fn command(self) -> &'static str {
        match self {
            Mode::Build => "build",
            Mode::Test => "test",
            Mode::Run => "run",
            Mode::Coverage => "coverage",
        }
    }

    /// `"build"`, `"test"`, `"run"`, `"coverage"` (run-config `mode` param).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "build" => Some(Mode::Build),
            "test" => Some(Mode::Test),
            "run" => Some(Mode::Run),
            "coverage" => Some(Mode::Coverage),
            _ => None,
        }
    }
}

/// `--test_output` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum TestOutput {
    /// `--test_output=all` (default; every target's output block feeds the test tree).
    #[default]
    All,
    /// `--test_output=errors`.
    Errors,
    /// `--test_output=streamed` (serialises tests; JVM debug).
    Streamed,
    /// `--test_output=summary`.
    Summary,
}

impl TestOutput {
    /// The flag value (`all`, `errors`, `streamed`, `summary`).
    pub fn as_str(self) -> &'static str {
        match self {
            TestOutput::All => "all",
            TestOutput::Errors => "errors",
            TestOutput::Streamed => "streamed",
            TestOutput::Summary => "summary",
        }
    }

    /// Setting value → variant (`None` for unknown values).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "all" => Some(TestOutput::All),
            "errors" => Some(TestOutput::Errors),
            "streamed" => Some(TestOutput::Streamed),
            "summary" => Some(TestOutput::Summary),
            _ => None,
        }
    }
}

/// One launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The command.
    pub mode: Mode,
    /// Target patterns (excludes as `-pattern`).
    pub labels: Vec<String>,
    /// Test filter, test arguments and test env (from [`filter::for_entry`] / [`filter::for_rerun`]).
    pub filter: filter::FilterArgs,
    /// The run configuration's own Bazel flags (after `build_flags` and `extraBazelFlags`).
    pub bazel_flags: Vec<String>,
    /// `bazel run … -- <args>`; `--test_arg=<arg>` each for tests.
    pub program_args: Vec<String>,
    /// User env (run-config `env` param, HG `HasEnv`): run → client env of the process; test → `--test_env=K=V`;
    /// build → `--action_env=K=V` (HG warning: changes can invalidate Bazel caches).
    pub env: Vec<(String, String)>,
    /// `--build_event_json_file=<path>`.
    pub bep_json: Option<String>,
    /// `--test_output=` of test/coverage commands.
    pub test_output: TestOutput,
    /// JDWP debugging ([`debug_patch`]).
    pub debug: Option<Debug>,
    /// ≥ 7: test configs add `--remote_download_regex` for test.{log,xml,lcov}.
    pub version: Option<gd_core::BazelVersion>,
}

impl Request {
    /// A request with no filter, flags, env, BEP or debug.
    pub fn new(mode: Mode, labels: Vec<String>) -> Self {
        Request {
            mode,
            labels,
            filter: filter::FilterArgs::default(),
            bazel_flags: Vec::new(),
            program_args: Vec::new(),
            env: Vec::new(),
            bep_json: None,
            test_output: TestOutput::All,
            debug: None,
            version: None,
        }
    }
}

/// JDWP debugging of a JVM target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Debug {
    /// A JVM test (`bazel test`, JDWP agent through the test wrapper).
    JavaTest {
        /// JDWP listen port.
        port: u16,
    },
    /// A JVM binary (`bazel run`, JDWP agent through the launcher script).
    JavaBinary {
        /// JDWP listen port.
        port: u16,
    },
}

/// `--remote_download_regex` values of test configs (cached results are downloaded, §4.4.4).
pub const TEST_DOWNLOAD_REGEXES: [&str; 3] = [".*/test\\.log", ".*/test\\.xml", ".*/test\\.lcov"];

/// HG warning shown next to the env field of build configurations.
pub const ACTION_ENV_WARNING: &str =
    "Environment variables are passed with --action_env; changing them may invalidate Bazel caches.";

fn push_unique(out: &mut Vec<String>, flag: String) {
    if !out.contains(&flag) {
        out.push(flag);
    }
}

/// Canonical shape: `[cmd, labels…, flags…, (-- program args)]`.
///
/// Negative patterns (`-//x:y`) cannot precede flags, so when a label starts with `-` all labels go after a final
/// `--` (test/build/coverage). Run passes `program_args` after `--`; tests turn them into `--test_arg`s.
/// `--test_env` flags are de-duplicated (a repeated identical flag would change the option set and discard Bazel's
/// analysis cache). A `debug` request is passed through [`debug_patch`].
pub fn args(req: &Request, common: &gd_bazel_cli::Common) -> Vec<String> {
    let mut out: Vec<String> = vec![req.mode.command().to_string()];
    let trailing_labels = req.mode != Mode::Run && req.labels.iter().any(|l| l.starts_with('-'));
    if !trailing_labels {
        out.extend(req.labels.iter().cloned());
    }
    if let Some(bep) = &req.bep_json {
        out.push(format!("--build_event_json_file={bep}"));
    }
    let is_test = matches!(req.mode, Mode::Test | Mode::Coverage);
    if is_test {
        out.push(format!("--test_output={}", req.test_output.as_str()));
    }
    if req.mode == Mode::Build {
        out.push("--keep_going".to_string());
    }
    out.push("--curses=no".to_string());
    out.push(format!("--color={}", if common.color { "yes" } else { "no" }));
    if req.mode == Mode::Coverage {
        out.push("--combined_report=lcov".to_string());
    }
    if is_test {
        for (k, v) in filter::merge_env(&req.filter.test_env, &req.env) {
            push_unique(&mut out, format!("--test_env={k}={v}"));
        }
        if req.version.as_ref().is_some_and(|v| v.major >= 7) {
            for r in TEST_DOWNLOAD_REGEXES {
                out.push(format!("--remote_download_regex={r}"));
            }
        }
    }
    out.extend(common.build_flags.iter().cloned());
    out.extend(common.user_flags.iter().cloned());
    out.extend(req.bazel_flags.iter().cloned());
    match req.mode {
        Mode::Test | Mode::Coverage => {
            if let Some(f) = &req.filter.test_filter {
                out.push(format!("--test_filter={f}"));
            }
            for a in req.filter.test_args.iter().chain(&req.program_args) {
                out.push(format!("--test_arg={a}"));
            }
        }
        Mode::Build => {
            for (k, v) in &req.env {
                push_unique(&mut out, format!("--action_env={k}={v}"));
            }
        }
        Mode::Run => {}
    }
    if trailing_labels {
        out.push("--".to_string());
        out.extend(req.labels.iter().cloned());
    } else if req.mode == Mode::Run && !req.program_args.is_empty() {
        out.push("--".to_string());
        out.extend(req.program_args.iter().cloned());
    }
    match &req.debug {
        Some(d) => debug_patch(&out, d),
        None => out,
    }
}

/// The process environment of a launch: the user env for `run` (Bazel passes the client env to the binary, HG),
/// nothing otherwise (tests and builds get it through flags).
pub fn process_env(req: &Request) -> Vec<(String, String)> {
    if req.mode == Mode::Run { req.env.clone() } else { Vec::new() }
}

/// The filter flags of `filter` that `config_args` does not already contain: the `start_run` extra args for a
/// listed per-target configuration (§4.4.3 step 2).
pub fn extra_args(filter: &filter::FilterArgs, config_args: &[String]) -> Vec<String> {
    filter.flags().into_iter().filter(|f| !config_args.contains(f)).collect()
}

const DEBUG_TEST_FLAGS: [&str; 5] = [
    "--test_output=streamed",
    "--test_strategy=exclusive",
    "--test_timeout=9999",
    "--nocache_test_results",
    "--test_sharding_strategy=disabled",
];

/// Tests: removes every `--test_output=*`, never uses `--java_debug` (fixed port 5005, KnownFlags.kt:12285), and
/// adds before any `--`: `--test_arg=--wrapper_script_flag=--debug=<p> --test_output=streamed
/// --test_strategy=exclusive --test_timeout=9999 --nocache_test_results --test_sharding_strategy=disabled`.
/// Binaries: inserts `--wrapper_script_flag=--debug=<p>` immediately after `--` (creating `--`), HG
/// `JvmRunHandler.kt:120-130`.
///
/// Idempotent: an earlier debug patch (any port) is replaced.
pub fn debug_patch(args: &[String], d: &Debug) -> Vec<String> {
    let sep = args.iter().position(|a| a == "--");
    let (head, tail) = match sep {
        Some(i) => (args.get(..i).unwrap_or(&[]), args.get(i + 1..).unwrap_or(&[])),
        None => (args, &[][..]),
    };
    match *d {
        Debug::JavaTest { port } => {
            let mut out: Vec<String> = head
                .iter()
                .filter(|a| {
                    !a.starts_with("--test_output=")
                        && a.as_str() != "--java_debug"
                        && !a.starts_with("--test_arg=--wrapper_script_flag=--debug=")
                        && !DEBUG_TEST_FLAGS.contains(&a.as_str())
                })
                .cloned()
                .collect();
            out.push(format!("--test_arg=--wrapper_script_flag=--debug={port}"));
            out.extend(DEBUG_TEST_FLAGS.iter().map(|s| (*s).to_string()));
            if sep.is_some() {
                out.push("--".to_string());
                out.extend(tail.iter().cloned());
            }
            out
        }
        Debug::JavaBinary { port } => {
            let mut out: Vec<String> = head.iter().filter(|a| a.as_str() != "--java_debug").cloned().collect();
            out.push("--".to_string());
            out.push(format!("--wrapper_script_flag=--debug={port}"));
            out.extend(tail.iter().filter(|a| !a.starts_with("--wrapper_script_flag=--debug=")).cloned());
            out
        }
    }
}

/// HG `TargetListParser.parseString`: splits the run-config `targets` text on spaces that precede `[@repo]//` or
/// `:` (regex ` +(?=(?:@{1,2}[^@/ ]*)?//|:)`), so target names may contain spaces. Extension: an exclusion
/// `-[@repo]//…` also starts a new pattern (` +(?=-?(?:@{1,2}[^@/ ]*)?//|:)`), as the run-config form advertises
/// (`//lib/... -//lib/legacy/...`).
pub fn parse_target_list(text: &str) -> Vec<String> {
    let t = text.trim();
    if t.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = t.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b' ') {
            let mut j = i;
            while bytes.get(j) == Some(&b' ') {
                j += 1;
            }
            if starts_target(t.get(j..).unwrap_or("")) {
                if let Some(part) = t.get(start..i).filter(|p| !p.is_empty()) {
                    out.push(part.to_string());
                }
                start = j;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    if let Some(part) = t.get(start..).filter(|p| !p.is_empty()) {
        out.push(part.to_string());
    }
    out
}

/// `(?:@{1,2}[^@/ ]*)?//|:` at the start of `s`, or `-(?:@{1,2}[^@/ ]*)?//` (an exclusion).
fn starts_target(s: &str) -> bool {
    if s.starts_with("//") || s.starts_with(':') {
        return true;
    }
    if let Some(neg) = s.strip_prefix('-') {
        return !neg.starts_with(':') && !neg.starts_with('-') && starts_target(neg);
    }
    let rest = s.strip_prefix("@@").or_else(|| s.strip_prefix('@'));
    match rest {
        Some(r) => {
            let end = r.find(['@', '/', ' ']).unwrap_or(r.len());
            r.get(end..).is_some_and(|x| x.starts_with("//"))
        }
        None => false,
    }
}
