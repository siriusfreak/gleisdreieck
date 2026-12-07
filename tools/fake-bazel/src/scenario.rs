//! The scenario (`FAKE_BAZEL_SCENARIO` = inline JSON or a path to a JSON file). Every field is optional; the empty
//! scenario is a plain fake Bazel over the generator output next to the workspace. See the crate docs (`main.rs`) for
//! the meaning of every field.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Environment variable naming the scenario.
pub const SCENARIO_ENV: &str = "FAKE_BAZEL_SCENARIO";

/// The whole scenario.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Scenario {
    /// Free text.
    pub description: String,
    /// Acceptance criteria / packages this scenario serves (documentation only).
    pub serves: Vec<String>,
    /// Bazel release the fake claims to be (default: `USE_BAZEL_VERSION`, else `.bazelversion`, else 8.2.0).
    pub version: Option<String>,
    /// `gen-scale --out` directory (default: the workspace's parent when it holds `query/packages.tsv`).
    pub generator: Option<String>,
    /// Default `--output_user_root` (default: `$TMPDIR/fake-bazel-out`).
    pub output_user_root: Option<String>,
    /// Scenario state (rule counters, replay usage, BEP index cache); default `<output_user_root>/fake-bazel-<hash>`.
    pub state_dir: Option<String>,
    /// Invocation log (JSON lines); `FAKE_BAZEL_LOG` overrides.
    pub log: Option<String>,
    /// Multiplier of every delay (pacing, start, hold, replay chunk timing); default 1.
    pub time_scale: Option<f64>,
    /// Configuration directory prefix (`<platform>-fastbuild`); default `darwin_arm64`.
    pub platform: Option<String>,
    /// Server emulation.
    pub server: ServerCfg,
    /// Output pacing.
    pub pacing: Pacing,
    /// SIGINT handling.
    pub sigint: SigintCfg,
    /// Heap model.
    pub heap: HeapCfg,
    /// Fail (exit 2) on `build`/`test`/`run` in the `qob` output base and on `--notrack_incremental_state` /
    /// `--nokeep_state_after_build` in any other output base (§5.3.6); default true.
    pub lane_assertions: Option<bool>,
    /// Directory name that marks the query output base (default `qob`).
    pub qob_dir_name: Option<String>,
    /// Option names whose change discards the analysis cache (default: [`DEFAULT_ANALYSIS_AFFECTING`]).
    pub analysis_affecting: Option<Vec<String>>,
    /// Packages that fail to load in addition to the generator's `broken.txt`.
    pub broken_packages: Vec<String>,
    /// Over-long query records injected into packages.
    pub huge_records: Vec<HugeRecord>,
    /// `bazel info` value overrides (`key → value`).
    pub info: BTreeMap<String, String>,
    /// Transcript replay.
    pub replay: Option<Replay>,
    /// Commands without a transcript (replay) or data: `generic` (default) or `error` (exit 2).
    pub unmatched: Option<String>,
    /// Scripted behaviour per invocation.
    pub rules: Vec<Rule>,
    /// Aspect info files of generator builds: `link` (default: hard-linked, else copied, into the execution root
    /// where real Bazel writes them) or `in-place` (BEP URIs point into the generator's `infos/`; no file is
    /// created; faster for large T2 runs).
    pub infos: Option<String>,
    /// Create `bazel-bin`/`bazel-out`/`bazel-testlogs`/`bazel-<ws>` after builds (default true).
    pub convenience_symlinks: Option<bool>,
    /// Self-test steps (read by the crate's tests only).
    pub selftest: Vec<serde_json::Value>,
}

/// Server emulation.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerCfg {
    /// Delay of a server start ("Starting local Bazel server …"), ms.
    pub start_ms: u64,
    /// After the client is killed (SIGKILL), the "server" keeps the command lock this long (U-6), ms. 0 = the lock
    /// is released with the client.
    pub linger_after_kill_ms: u64,
}

/// Output pacing (all 0 = as fast as possible).
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Pacing {
    /// Delay before a query prints its first record, ms.
    pub query_start_ms: u64,
    /// Records per chunk of query output (0 = no chunking).
    pub query_chunk_records: u64,
    /// Delay after every chunk of query output, ms.
    pub query_chunk_ms: u64,
    /// Delay before a build writes its first target, ms ("analysis").
    pub build_start_ms: u64,
    /// Targets per BEP chunk (0 = no chunking).
    pub build_chunk_targets: u64,
    /// Delay after every BEP chunk, ms.
    pub build_chunk_ms: u64,
    /// Delay of every other command (info, mod, generic commands), ms.
    pub command_ms: u64,
}

/// SIGINT handling.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SigintCfg {
    /// Delay between the interrupt and the exit, ms (default 200).
    pub delay_ms: Option<u64>,
    /// Exit code after an interrupt (default 8).
    pub exit: Option<i32>,
}

/// Heap model of a server (`info used-heap-size-after-gc`, OOM).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HeapCfg {
    /// Heap of a fresh server, MB (default 64).
    pub base_mb: Option<f64>,
    /// Retained heap per query record, KB (default 1.7: 1.7 GB after a 1 M-target T1 on main).
    pub query_kb_per_record: Option<f64>,
    /// Retained heap per built target, KB (default 50).
    pub build_kb_per_target: Option<f64>,
    /// Max heap, MB, unless `--host_jvm_args=-Xmx…` (default 8192). Above it the command fails with exit 33.
    pub max_mb: Option<f64>,
}

/// An over-long query record.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HugeRecord {
    /// Package (main repository, e.g. `a/b`).
    pub package: String,
    /// Line length in bytes (≥ 200).
    pub bytes: u64,
    /// Target name (default `huge_record`).
    pub name: Option<String>,
}

/// Transcript replay (docs/DESIGN.md §6.7 transcripts, as `gd_engine::fake::FakeIo` reads them).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Replay {
    /// Transcript directories (`*.json` in name order).
    pub dirs: Vec<String>,
    /// Single transcript files.
    pub files: Vec<String>,
    /// Inline transcripts (same format; `from` = a transcript file to inherit from).
    pub transcripts: Vec<serde_json::Value>,
    /// Per Bazel version: `{dirs, files}` used instead of the top-level ones when the fake runs as that version.
    pub by_version: BTreeMap<String, ReplaySet>,
    /// `unused-first` (default; like FakeIo, falling back to used ones) or `best-match` (stateless).
    pub select: Option<String>,
    /// After a replayed build, write the stderr file of every failed `actionCompleted` whose file does not exist
    /// (stage-1 recordings did not keep them) from the console block after Bazel's `ERROR: … (from target <label>)`
    /// line, as Bazel prints it.
    pub derive_action_stderr: bool,
}

/// Transcripts of one version.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReplaySet {
    /// Directories.
    pub dirs: Vec<String>,
    /// Files.
    pub files: Vec<String>,
}

/// A scripted invocation behaviour.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    /// Name (log, counters).
    pub name: String,
    /// Condition.
    pub when: When,
    /// Behaviour.
    pub then: Then,
}

/// Rule condition (every given field must hold).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct When {
    /// Command word(s).
    pub command: Vec<String>,
    /// `main` or `qob`.
    pub lane: Option<String>,
    /// Substrings that must each occur in some command option or residue argument.
    pub args_contain: Vec<String>,
    /// Substrings that must each occur in some startup option.
    pub startup_contain: Vec<String>,
    /// Substrings that must each occur in the target patterns / query expression (incl. `--target_pattern_file`
    /// and `--query_file` contents).
    pub patterns_contain: Vec<String>,
    /// Version the fake runs as.
    pub version: Option<String>,
    /// Fire only on the n-th matching invocation (1-based).
    pub nth: Option<u64>,
    /// Fire only on the first n matching invocations.
    pub times: Option<u64>,
}

/// Rule behaviour.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Then {
    /// Final exit code (overrides the natural one).
    pub exit: Option<i32>,
    /// Text printed to stdout at the end.
    pub stdout: Option<String>,
    /// Text printed to stderr at the end (default: Bazel's text for `exit`, see `exits::default_text`).
    pub stderr: Option<String>,
    /// Text printed to stderr before the work starts.
    pub stderr_start: Option<String>,
    /// Delay after taking the lock, before the work, ms.
    pub delay_ms: u64,
    /// Delay after the work, before the exit (holding the lock), ms.
    pub hold_ms: u64,
    /// Do the normal work (query output, BEP, …); default true.
    pub work: Option<bool>,
    /// Stop the work after this many units (query records, built targets) and fail with `exit`.
    pub stop_after: Option<u64>,
    /// Packages that fail to load in this invocation.
    pub fail_packages: Vec<String>,
    /// Over-long records injected in this invocation.
    pub huge_records: Vec<HugeRecord>,
    /// SIGINT is ignored (only SIGKILL ends the command).
    pub ignore_sigint: bool,
    /// Delay between SIGINT and exit, ms.
    pub sigint_delay_ms: Option<u64>,
    /// The server dies after this command (next command restarts it). Default true for exits 33 and 37.
    pub crash_server: Option<bool>,
    /// Heap after the command, MB.
    pub heap_mb: Option<f64>,
    /// Lock linger after a client kill, ms (overrides `server.linger_after_kill_ms`).
    pub linger_after_kill_ms: Option<u64>,
    /// Pacing for this invocation.
    pub pacing: Option<Pacing>,
}

/// Default analysis-affecting option names (a change discards the analysis cache, §5.3.5, R-8).
pub const DEFAULT_ANALYSIS_AFFECTING: &[&str] = &[
    "define",
    "copt",
    "cxxopt",
    "conlyopt",
    "linkopt",
    "javacopt",
    "compilation_mode",
    "c",
    "cpu",
    "platforms",
    "host_platform",
    "extra_toolchains",
    "action_env",
    "host_action_env",
    "features",
    "stamp",
    "config",
    "java_runtime_version",
    "java_language_version",
    "collect_code_coverage",
    "instrumentation_filter",
    "test_env",
];

/// A loaded scenario with its origin.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    /// The scenario.
    pub scenario: Scenario,
    /// Base for relative paths (the scenario file's directory, or the cwd for inline JSON).
    pub base: PathBuf,
    /// The raw text (hashed for the default state dir).
    pub text: String,
}

impl Loaded {
    /// Loads from `FAKE_BAZEL_SCENARIO` (absent → empty scenario).
    pub fn from_env(cwd: &Path) -> Result<Self, String> {
        match std::env::var(SCENARIO_ENV) {
            Ok(v) if !v.trim().is_empty() => Self::from_value(&v, cwd),
            _ => Ok(Self { base: cwd.to_path_buf(), ..Self::default() }),
        }
    }

    /// Loads inline JSON (starts with `{`) or a file path.
    pub fn from_value(v: &str, cwd: &Path) -> Result<Self, String> {
        let (text, base) = if v.trim_start().starts_with('{') {
            (v.to_string(), cwd.to_path_buf())
        } else {
            let p = cwd.join(v);
            let text = std::fs::read_to_string(&p).map_err(|e| format!("scenario {}: {e}", p.display()))?;
            (text, p.parent().map(Path::to_path_buf).unwrap_or_else(|| cwd.to_path_buf()))
        };
        let scenario: Scenario = serde_json::from_str(&text).map_err(|e| format!("scenario: {e}"))?;
        Ok(Self { scenario, base, text })
    }

    /// Expands `${VAR}` and resolves a relative path against the scenario's base.
    pub fn path(&self, p: &str) -> Result<PathBuf, String> {
        let p = expand_env(p)?;
        Ok(self.base.join(p))
    }

    /// Time scale (≥ 0).
    pub fn time_scale(&self) -> f64 {
        self.scenario.time_scale.filter(|s| s.is_finite() && *s >= 0.0).unwrap_or(1.0)
    }
}

/// Expands `${NAME}` from the environment (an unset variable is an error).
pub fn expand_env(s: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(rest.get(..i).unwrap_or_default());
        let after = rest.get(i + 2..).unwrap_or_default();
        let Some(end) = after.find('}') else {
            return Err(format!("unterminated ${{ in {s:?}"));
        };
        let name = after.get(..end).unwrap_or_default();
        let val = std::env::var(name).map_err(|_| format!("${{{name}}} is not set (scenario path {s:?})"))?;
        out.push_str(&val);
        rest = after.get(end + 1..).unwrap_or_default();
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_and_file() {
        let cwd = std::env::temp_dir();
        let l = Loaded::from_value(
            r#"{"version":"7.5.0","rules":[{"when":{"command":["query"]},"then":{"exit":3}}]}"#,
            &cwd,
        )
        .unwrap();
        assert_eq!(l.scenario.version.as_deref(), Some("7.5.0"));
        assert_eq!(l.scenario.rules.first().and_then(|r| r.then.exit), Some(3));
        assert_eq!(l.base, cwd);
        assert!(Loaded::from_value(r#"{"nope":1}"#, &cwd).unwrap_err().contains("unknown field"));
        let d = cwd.join(format!("fake-bazel-scn-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("s.json"), r#"{"time_scale":0}"#).unwrap();
        let l = Loaded::from_value(&d.join("s.json").to_string_lossy(), &cwd).unwrap();
        assert_eq!(l.time_scale(), 0.0);
        assert_eq!(l.base, d);
        assert_eq!(l.path("x/y").unwrap(), d.join("x/y"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn env_expansion() {
        let home = std::env::var("HOME").unwrap_or_default();
        assert_eq!(expand_env("a${HOME}b").unwrap(), format!("a{home}b"));
        assert!(expand_env("${FAKE_BAZEL_SURELY_UNSET_VAR}").is_err());
        assert!(expand_env("${x").is_err());
        assert_eq!(expand_env("plain").unwrap(), "plain");
    }
}
