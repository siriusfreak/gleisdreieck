//! Bazel command lines and output parsers (docs/DESIGN.md §2.4.8, WP6): argv builders (exact hirschgarten flag order,
//! BEP JSON instead of binary), `bazel info` / starlark-semantics / version handling, query/mod output parsers,
//! exit-code mapping. (The aquery info route — `sync_aquery`, `aquery_out` — was cut by WP0.5: U-21 false.)
//!
//! Ports of (Apache-2.0, JetBrains s.r.o. and contributors) `HG/intellij.bazel.backend/src/org/jetbrains/bazel/
//! bazelrunner/{BazelRunner,BazelCommand,BazelInfoResolver,ModuleResolver}.kt`, `server/bsp/managers/
//! {BazelBspAspectsManager,BazelExternalRulesetsQuery}.kt` and `intellij.bazel.commons/.../{BazelStatus,BazelInfo}.kt`;
//! changes: JSON BEP and JSON/NDJSON query output (the host's process API returns strings), argv validation for the
//! host's 256 × 4 096 B limits, pure functions instead of a runner.
//!
//! Every function is pure and total: parsers never panic on arbitrary input (mutation-tested), builders never touch
//! the file system — a pattern file to write is returned in [`Invocation::pattern_file`].

use gd_core::BazelVersion;
use std::fmt;

mod bazel_info;
mod builders;
pub mod flags;
pub mod index_query;
pub mod mod_out;
pub mod query_out;
pub mod query_proto;
mod semantics;
pub mod startup;
mod status;

pub use bazel_info::{FALLBACK_VERSION, editor_version, parse_info, unsupported_version_message};
pub use builders::{
    BEP_UPLOAD_WAIT, COMPILE_JARS_GROUP, GENSRC_GROUP, MAX_INLINE_TARGETS, SHOW_REPO_BATCH, aquery_cpp_compile, build,
    cquery_files, fetch_repos, info, is_busy_lock_line, is_expected_bazelbsp_skip, mod_dump_repo_mapping,
    mod_graph_json, mod_show_repo, mod_show_repo_batches, options_probe, parse_effective_options, query,
    quick_sync_expression, quick_sync_query, run_label, sync_build, sync_build_with, validate,
    workspace_external_query,
};
pub use status::{is_usable, status_of};

#[cfg(test)]
mod tests;

/// Parsed `bazel info starlark-semantics` (`StarlarkSemantics{name=value, …}`; Bazel prints only non-default
/// values, so `None` means "the release's default").
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct StarlarkSemantics {
    /// `enable_bzlmod=`.
    pub enable_bzlmod: Option<bool>,
    /// `enable_workspace=`.
    pub enable_workspace: Option<bool>,
    /// `incompatible_autoload_externally=[…]`, items trimmed (prefixes such as `+`, `@`, `-` kept).
    pub autoload_externally: Option<Vec<String>>,
    /// `incompatible_disable_autoloads_in_main_repo=`.
    pub disable_autoloads_in_main_repo: Option<bool>,
    /// `experimental_starlark_type_syntax=`.
    pub type_syntax: Option<bool>,
    /// `experimental_starlark_types=[…]` (flag `--experimental_starlark_types_allowed_paths`).
    pub types_allowed_paths: Option<Vec<String>>,
    /// `incompatible_disallow_empty_glob=`.
    pub disallow_empty_glob: Option<bool>,
    /// The whole value as printed (trimmed).
    pub raw: String,
}

/// `bazel info` values used by the plugin.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct BazelInfo {
    /// `release` (`None` for `development version` or an unparsable value).
    pub release: Option<BazelVersion>,
    /// `execution_root`.
    pub execution_root: String,
    /// `output_base`.
    pub output_base: String,
    /// `workspace`.
    pub workspace: String,
    /// `bazel-bin` (`""` when not printed).
    pub bazel_bin: String,
    /// `bazel-testlogs` (`""` when not printed).
    pub bazel_testlogs: String,
    /// `output_path` (`""` when not printed).
    pub output_path: String,
    /// `starlark-semantics`.
    pub semantics: StarlarkSemantics,
}

/// The keys requested by [`info()`], in argv order.
pub const INFO_KEYS: &[&str] = &[
    "release",
    "execution_root",
    "output_base",
    "workspace",
    "bazel-bin",
    "bazel-testlogs",
    "output_path",
    "starlark-semantics",
];

/// The Bazel launcher the plugin runs (one granted `process:` capability).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Program {
    /// `bazel` (often bazelisk installed under that name).
    Bazel,
    /// `bazelisk`.
    Bazelisk,
}

impl Program {
    /// `"process:bazel"` / `"process:bazelisk"`.
    pub fn capability(self) -> &'static str {
        match self {
            Self::Bazel => "process:bazel",
            Self::Bazelisk => "process:bazelisk",
        }
    }

    /// `"bazel"` / `"bazelisk"`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Bazel => "bazel",
            Self::Bazelisk => "bazelisk",
        }
    }
}

/// Program choice for the `bazelProgram` setting (`auto|bazel|bazelisk`, §3.9): an explicit choice is used only when
/// its capability is granted; `auto` (and any unknown value) prefers `bazel`, then `bazelisk` (HG searches `PATH` for
/// `bazel` first, `BazeliskDownloadingBazelExecutableProvider.kt:41-55`). `None` = no usable program granted.
pub fn choose_program(setting: &str, has_cap: &dyn Fn(&str) -> bool) -> Option<Program> {
    let granted = |p: Program| has_cap(p.capability()).then_some(p);
    match setting.trim() {
        "bazel" => granted(Program::Bazel),
        "bazelisk" => granted(Program::Bazelisk),
        _ => granted(Program::Bazel).or_else(|| granted(Program::Bazelisk)),
    }
}

/// Options shared by every builder (project view + settings).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Common {
    /// `"gleisdreieck:<ver>"` (→ `--tool_tag=<value>`; omitted when empty).
    pub tool_tag: String,
    /// `--color=yes` (Run window) or `--color=no` (plugin jobs whose output is parsed). The sync build and the options
    /// probe always use `--color=no` (Appendix A).
    pub color: bool,
    /// Project view `build_flags` (build-like commands: build, sync, probe, run, cquery, aquery; not info/query/mod).
    pub build_flags: Vec<String>,
    /// Project view `sync_flags` (sync build and options probe).
    pub sync_flags: Vec<String>,
    /// Project view `debug_flags` ([`build()`] with `debug`).
    pub debug_flags: Vec<String>,
    /// Setting `extraBazelFlags` (user-visible builds).
    pub user_flags: Vec<String>,
}

/// Target patterns of a build-like command.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Targets {
    /// No targets (e.g. an empty build).
    None,
    /// Patterns on the command line after `--` (excludes as `-pattern`). [`Targets::spill`] moves more than
    /// [`MAX_INLINE_TARGETS`] of them into a pattern file.
    Inline(Vec<String>),
    /// `--target_pattern_file=<abs path>`; the caller has written the file (one pattern per line,
    /// `gd_label::patterns::to_pattern_file`).
    PatternFile(String),
}

/// `startup` options go **before** the command (e.g. `--noblock_for_lock`); `args` start with the command.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Invocation {
    /// Startup options (before the command word).
    pub startup: Vec<String>,
    /// The command word followed by its options and arguments.
    pub args: Vec<String>,
    /// `(path, contents to write first)`.
    pub pattern_file: Option<(String, String)>,
}

impl Invocation {
    /// `startup ++ args`.
    pub fn argv(&self) -> Vec<String> {
        let mut v = Vec::with_capacity(self.startup.len() + self.args.len());
        v.extend(self.startup.iter().cloned());
        v.extend(self.args.iter().cloned());
        v
    }

    /// The command (`args[0]`) as a [`Cmd`] (`mod` for `mod dump_repo_mapping` etc.).
    pub fn cmd(&self) -> Cmd {
        self.args.first().map_or(Cmd::Other, |c| Cmd::from_word(c))
    }

    /// Sets [`Invocation::pattern_file`] (the second result of [`Targets::spill`]).
    pub fn with_pattern_file(mut self, pattern_file: Option<(String, String)>) -> Self {
        self.pattern_file = pattern_file;
        self
    }
}

impl Targets {
    /// Pattern-file switch: up to [`MAX_INLINE_TARGETS`] patterns stay [`Targets::Inline`]; more become
    /// [`Targets::PatternFile`]`(file)` and the second result is `Some((file, one pattern per line))`, the file to
    /// write before spawning ([`Invocation::with_pattern_file`]). No patterns → [`Targets::None`].
    pub fn spill(patterns: Vec<String>, file: &str) -> (Targets, Option<(String, String)>) {
        if patterns.is_empty() {
            return (Targets::None, None);
        }
        if patterns.len() <= MAX_INLINE_TARGETS {
            return (Targets::Inline(patterns), None);
        }
        let mut contents = String::new();
        for p in &patterns {
            contents.push_str(p);
            contents.push('\n');
        }
        (Targets::PatternFile(file.to_string()), Some((file.to_string(), contents)))
    }
}

/// Effective options from the probe (§4.2.2 S2b): `None` = unknown (probe skipped or failed) or not set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EffectiveOptions {
    /// Last `--build_tag_filters=` value.
    pub build_tag_filters: Option<String>,
    /// Last `--remote_download_outputs=` value (`--remote_download_{minimal,toplevel,all}` count as well).
    pub remote_download_outputs: Option<String>,
}

/// Errors of builders ([`validate`]) and parsers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// More than [`MAX_ARGS`] arguments.
    TooManyArgs,
    /// Argument `i` (index into [`Invocation::argv`]) is longer than [`MAX_ARG_BYTES`].
    ArgTooLong(usize),
    /// Unparsable Bazel output.
    Parse(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyArgs => write!(f, "more than {MAX_ARGS} arguments"),
            Self::ArgTooLong(i) => write!(f, "argument {i} is longer than {MAX_ARG_BYTES} bytes"),
            Self::Parse(m) => write!(f, "cannot parse Bazel output: {m}"),
        }
    }
}

impl std::error::Error for CliError {}

/// Host limit: arguments per process (verify-process-fs §0, `wit_host.rs:391-392`).
pub const MAX_ARGS: usize = 256;
/// Host limit: bytes per argument.
pub const MAX_ARG_BYTES: usize = 4096;

/// The quick-sync query attributes (`--proto:output_rule_attrs`).
pub const QUICK_SYNC_ATTRS: &str = "name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,importpath,embed,generator_name";

/// Stderr markers of a server busy with another command (U-6, U-23).
pub const BUSY_LOCK_MARKERS: &[&str] = &["Another command (pid=", "Another command is running"];

/// Time limits of the sync's metadata commands, in seconds (time spent waiting for the server lock does not count).
/// Each command has a fallback when it fails; a timeout takes that fallback instead of letting the sync wait
/// indefinitely (e.g. `mod graph` resolving the full, unpruned module graph against an unreachable registry).
pub mod timeouts {
    /// `bazel info` (may start the server; bazelisk may download Bazel first). No fallback: the sync fails.
    pub const INFO_S: u64 = 300;
    /// The `build --nobuild` options probe (the first command that resolves the module graph after a change).
    pub const OPTIONS_PROBE_S: u64 = 180;
    /// `mod dump_repo_mapping` (root and transitive).
    pub const MOD_DUMP_REPO_MAPPING_S: u64 = 120;
    /// `mod graph --output=json` (only a fallback when `MODULE.bazel` cannot be read).
    pub const MOD_GRAPH_S: u64 = 45;
    /// One `mod show_repo` batch.
    pub const MOD_SHOW_REPO_S: u64 = 90;
    /// `query //external:*` (WORKSPACE rule-set names).
    pub const EXTERNAL_QUERY_S: u64 = 120;
}

/// `--output=` of [`query()`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueryOutput {
    /// `label`.
    Label,
    /// `label_kind`.
    LabelKind,
    /// `streamed_jsonproto` (one JSON target per line).
    StreamedJsonProto,
    /// `streamed_proto` (varint-delimited `Target` messages, [`query_proto`]; v3 T1, WP23).
    StreamedProto,
    /// `package` (one package per line; the authoritative package list, v3 T1).
    Package,
}

impl QueryOutput {
    /// The `--output=` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Label => "label",
            Self::LabelKind => "label_kind",
            Self::StreamedJsonProto => "streamed_jsonproto",
            Self::StreamedProto => "streamed_proto",
            Self::Package => "package",
        }
    }
}

/// The Bazel command of an invocation (exit codes depend on it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cmd {
    /// `build`.
    Build,
    /// `test`.
    Test,
    /// `coverage`.
    Coverage,
    /// `run`.
    Run,
    /// `query` and `cquery`.
    Query,
    /// `aquery` (Later: A24).
    Aquery,
    /// `mod`.
    Mod,
    /// `info`.
    Info,
    /// Anything else.
    Other,
}

impl Cmd {
    /// The command for a Bazel command word (`"build"` → `Build`, `"cquery"` → `Query`, …).
    pub fn from_word(word: &str) -> Cmd {
        match word {
            "build" => Self::Build,
            "test" => Self::Test,
            "coverage" => Self::Coverage,
            "run" => Self::Run,
            "query" | "cquery" => Self::Query,
            "aquery" => Self::Aquery,
            "mod" => Self::Mod,
            "info" => Self::Info,
            _ => Self::Other,
        }
    }
}

/// Outcome of a Bazel process (exit code interpreted per [`Cmd`], <https://bazel.build/run/scripts#exit-codes>).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum BazelStatus {
    /// 0.
    Success,
    /// 3 for test/coverage.
    TestsFailed,
    /// 3 for (a)query `--keep_going` (and any other non-test command: HG "partial success with keep_going").
    QueryPartial,
    /// 4.
    NoTests,
    /// 1.
    BuildError,
    /// 2.
    BadCommandLine,
    /// 8.
    Cancelled,
    /// 9: `--noblock_for_lock` and another command holds the server lock [U-23].
    LockHeld,
    /// 33.
    Oom,
    /// 39: retry once.
    RemoteCacheEvicted,
    /// 36, 37, 38, 45 and others.
    Fatal,
    /// No exit code (signal) or the host's `-1` for a killed child.
    Killed,
}
