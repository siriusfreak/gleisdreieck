#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Bazel command lines and output parsers (docs/DESIGN.md §2.4.8, WP6): argv builders (exact hirschgarten flag order,
//! BEP JSON instead of binary), `bazel info` / starlark-semantics / version handling, query/mod output parsers,
//! exit-code mapping. (The aquery info route — `sync_aquery`, `aquery_out` — was cut by WP0.5: U-21 false.)

use gd_core::BazelVersion;
use std::fmt;

/// Parsed `bazel info starlark-semantics`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct StarlarkSemantics {
    pub enable_bzlmod: Option<bool>,
    pub enable_workspace: Option<bool>,
    pub autoload_externally: Option<Vec<String>>,
    pub disable_autoloads_in_main_repo: Option<bool>,
    pub type_syntax: Option<bool>,
    pub types_allowed_paths: Option<Vec<String>>,
    /// `incompatible_disallow_empty_glob=`.
    pub disallow_empty_glob: Option<bool>,
    pub raw: String,
}

impl StarlarkSemantics {
    pub fn parse(s: &str) -> Self {
        todo!()
    }

    /// Default: major >= 7.
    pub fn bzlmod(&self, v: Option<&BazelVersion>) -> bool {
        todo!()
    }

    /// Default: major <= 7.
    pub fn workspace(&self, v: Option<&BazelVersion>) -> bool {
        todo!()
    }

    pub fn external_autoloads(&self, v: Option<&BazelVersion>) -> Vec<String> {
        todo!()
    }
}

/// `bazel info` values used by the plugin.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct BazelInfo {
    pub release: Option<BazelVersion>,
    pub execution_root: String,
    pub output_base: String,
    pub workspace: String,
    pub bazel_bin: String,
    pub bazel_testlogs: String,
    pub output_path: String,
    pub semantics: StarlarkSemantics,
}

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

/// Regex `([\w-]+): (.*)`.
pub fn parse_info(stdout: &str) -> Result<BazelInfo, CliError> {
    todo!()
}

/// D11: `Some(message)` for releases older than 7.5 / 8.2 (HG `BazelInfo.deprecated()` text); `None` when supported.
pub fn unsupported_version_message(v: &BazelVersion) -> Option<String> {
    todo!()
}

/// Editor-feature version when `bazel info` is unavailable: info.release, else `.bazelversion` (Semver), else None.
pub fn editor_version(info: Option<&BazelInfo>, bazelversion_text: Option<&str>) -> Option<BazelVersion> {
    todo!()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Program {
    Bazel,
    Bazelisk,
}

impl Program {
    /// `"process:bazel"` / `"process:bazelisk"`.
    pub fn capability(self) -> &'static str {
        todo!()
    }

    /// `"bazel"` / `"bazelisk"`.
    pub fn name(self) -> &'static str {
        todo!()
    }
}

/// `setting` = `auto|bazel|bazelisk`.
pub fn choose_program(setting: &str, has_cap: &dyn Fn(&str) -> bool) -> Option<Program> {
    todo!()
}

/// Options shared by every builder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Common {
    /// `"gleisdreieck:<ver>"`.
    pub tool_tag: String,
    pub color: bool,
    pub build_flags: Vec<String>,
    pub sync_flags: Vec<String>,
    pub debug_flags: Vec<String>,
    pub user_flags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Targets {
    None,
    Inline(Vec<String>),
    /// Absolute path.
    PatternFile(String),
}

/// `startup` options go **before** the command (e.g. `--noblock_for_lock`); `args` start with the command.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Invocation {
    pub startup: Vec<String>,
    pub args: Vec<String>,
    /// `(path, contents to write first)`.
    pub pattern_file: Option<(String, String)>,
}

impl Invocation {
    /// `startup ++ args`.
    pub fn argv(&self) -> Vec<String> {
        todo!()
    }
}

/// Effective options from the probe (§4.2.2 S2b): `None` = unknown (probe skipped or failed).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EffectiveOptions {
    pub build_tag_filters: Option<String>,
    pub remote_download_outputs: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    TooManyArgs,
    ArgTooLong(usize),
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

pub const MAX_ARGS: usize = 256;
pub const MAX_ARG_BYTES: usize = 4096;

// Builders (exact flag order = hirschgarten-sync.md §7.1 / hirschgarten-run-ui.md §0, with our BEP JSON instead of
// binary):

pub fn info() -> Invocation {
    todo!()
}

/// `bazel build --nobuild --build_event_json_file=<bep>` with no targets + build_flags: BEP `OptionsParsed` yields the
/// effective (rc-expanded) options [U-22]; `parse_effective_options(cmd_line)` reads it.
pub fn options_probe(c: &Common, bep_json: &str) -> Invocation {
    todo!()
}

pub fn parse_effective_options(cmd_line: &[String]) -> EffectiveOptions {
    todo!()
}

/// `eff` merges `--build_tag_filters=<existing>,-no-ide` (existing from build_flags, else from the probe) and, on
/// Bazel ≥ 7, adds `--remote_download_regex=.*\.intellij-info\.txt$` (+ `--remote_download_outputs=toplevel` if the
/// effective value is `minimal`).
#[allow(clippy::too_many_arguments)]
pub fn sync_build(
    c: &Common,
    eff: &EffectiveOptions,
    v: &BazelVersion,
    aspect_label: &str,
    groups: &[&str],
    allow_manual: bool,
    patterns: Targets,
    bep_json: &str,
) -> Result<Invocation, CliError> {
    todo!()
}

pub fn build(c: &Common, patterns: Targets, bep_json: &str, debug: bool) -> Result<Invocation, CliError> {
    todo!()
}

/// `noblock` = startup `--noblock_for_lock` (MCP, details pane: fail fast instead of waiting for the server lock
/// [U-23]).
pub fn query(expr_file: &str, output: QueryOutput, keep_going: bool, noblock: bool, extra: &[String]) -> Invocation {
    todo!()
}

/// The quick-sync query (§4.2.1): `--output=streamed_jsonproto --keep_going --consistent_labels
/// --proto:output_rule_attrs=<QUICK_SYNC_ATTRS> --proto:default_values=false --noproto:rule_inputs_and_outputs`.
pub fn quick_sync_query(expr_file: &str) -> Invocation {
    todo!()
}

pub const QUICK_SYNC_ATTRS: &str = "name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,importpath,embed,generator_name";

/// `kind(rule, <expr>)`, wrapped in `attr("tags", "^((?!manual|no-ide).)*$", …)` (or only `no-ide` when
/// `allow_manual`), minus `"//<prefix>.bazelbsp/..."`. While `<prefix>.bazelbsp/` does not exist that term makes
/// every supported version print `ERROR: Skipping '//<prefix>.bazelbsp/...': no targets found beneath …` and exit 3
/// with complete results [U-19, WP0.5]; §4.2.1 treats that line as expected.
pub fn quick_sync_expression(patterns_expr: &str, prefix: &str, allow_manual: bool) -> String {
    todo!()
}

/// Stderr markers of a server busy with another command.
pub const BUSY_LOCK_MARKERS: &[&str] = &["Another command (pid=", "Another command is running"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueryOutput {
    Label,
    LabelKind,
    StreamedJsonProto,
}

pub fn cquery_files(c: &Common, expr_file: &str) -> Invocation {
    todo!()
}

/// Later (A24, compile_commands). aquery has no `streamed_jsonproto` (U-21 false): its output must be consumed
/// memory-bounded (D12) — e.g. per-shard `jsonproto` far below the 128 MiB lossless cap, or `streamed_proto` — never
/// one unbounded document. The output parser is designed with A24, not now.
pub fn aquery_cpp_compile(c: &Common, query_file: &str) -> Invocation {
    todo!()
}

/// `""` = root module.
pub fn mod_dump_repo_mapping(repos: &[&str]) -> Invocation {
    todo!()
}

pub fn mod_show_repo(names: &[String], streamed_json: bool) -> Invocation {
    todo!()
}

pub fn mod_graph_json() -> Invocation {
    todo!()
}

/// `//external:*` streamed_jsonproto (WORKSPACE).
pub fn workspace_external_query() -> Invocation {
    todo!()
}

/// Gazelle etc.
pub fn run_label(c: &Common, label: &str, program_args: &[String]) -> Invocation {
    todo!()
}

/// 256 args × 4096 B (verify-process-fs §0).
pub fn validate(inv: &Invocation) -> Result<(), CliError> {
    todo!()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cmd {
    Build,
    Test,
    Coverage,
    Run,
    Query,
    /// Later: A24.
    Aquery,
    Mod,
    Info,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum BazelStatus {
    Success,
    /// 3 for test/coverage.
    TestsFailed,
    /// 3 for (a)query `--keep_going`.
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
    Killed,
}

/// `None` / -1 → Killed; hirschgarten-sync.md §7.3 table.
pub fn status_of(code: Option<i32>, cmd: Cmd) -> BazelStatus {
    todo!()
}

/// Success | QueryPartial | NoTests (sync/query view).
pub fn is_usable(s: BazelStatus) -> bool {
    todo!()
}

pub mod query_out {
    use super::CliError;
    use std::collections::BTreeMap;

    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct QueryTarget {
        pub label: String,
        pub kind: TargetKindQ,
        pub rule_class: Option<String>,
        pub attrs: BTreeMap<String, AttrValue>,
        pub location: Option<String>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
    pub enum TargetKindQ {
        Rule,
        SourceFile,
        GeneratedFile,
        PackageGroup,
        Other,
    }

    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub enum AttrValue {
        Str(String),
        Int(i64),
        Bool(bool),
        Labels(Vec<String>),
        Strings(Vec<String>),
        Other,
    }

    /// One NDJSON object.
    pub fn parse_streamed_jsonproto_line(line: &str) -> Result<QueryTarget, CliError> {
        todo!()
    }

    /// `(kind, label)`.
    pub fn parse_label_kind(stdout: &str) -> Vec<(String, String)> {
        todo!()
    }

    pub fn parse_labels(stdout: &str) -> Vec<String> {
        todo!()
    }
}

pub mod mod_out {
    use super::CliError;
    use std::collections::BTreeMap;

    pub fn parse_dump_repo_mapping(stdout: &str, requested: usize) -> Result<Vec<BTreeMap<String, String>>, CliError> {
        todo!()
    }

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub enum ShowRepo {
        Local { canonical: String, path: String },
        Http { canonical: String, urls: Vec<String>, strip_prefix: Option<String> },
        Other { canonical: String, rule: String },
    }

    /// Bazel < 9 stanzas.
    pub fn parse_show_repo_text(stdout: &str) -> Vec<ShowRepo> {
        todo!()
    }

    /// Bazel >= 9 streamed_jsonproto.
    pub fn parse_show_repo_json(stdout: &str) -> Vec<ShowRepo> {
        todo!()
    }

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub struct ModuleDep {
        pub name: String,
        pub apparent_name: Option<String>,
        pub version: String,
    }

    /// `(root name, direct deps)`.
    pub fn parse_mod_graph_direct_deps(json: &str) -> Result<(String, Vec<ModuleDep>), CliError> {
        todo!()
    }
}
