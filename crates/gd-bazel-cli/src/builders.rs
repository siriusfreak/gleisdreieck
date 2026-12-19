//! Argv builders. Flag order follows hirschgarten (`BazelRunner.buildBazelCommand`: command options, then
//! `--curses=no --color=… --noprogress_in_terminal_title`, then `build_flags`, then the BES flags; hirschgarten-sync.md
//! §7.1, hirschgarten-run-ui.md §0) with JSON BEP files instead of binary ones; the sync build follows DESIGN.md §4.2.3
//! exactly. `info`, `query` and `mod` get no `Common` options (as recorded in `fixtures/recorded/*/MANIFEST.md`).

use crate::{
    CliError, Common, EffectiveOptions, INFO_KEYS, Invocation, MAX_ARG_BYTES, MAX_ARGS, QUICK_SYNC_ATTRS, QueryOutput,
    Targets,
};
use gd_core::BazelVersion;

/// Inline target lists longer than this belong in a pattern file ([`Targets::spill`](crate::Targets::spill)).
pub const MAX_INLINE_TARGETS: usize = 200;

/// Repository names per `bazel mod show_repo` call ([`mod_show_repo_batches`]): the host's 256-argument limit minus
/// `mod show_repo --output=…`.
pub const SHOW_REPO_BATCH: usize = MAX_ARGS - 3;

/// Makes Bazel finish writing the BEP file before it exits.
pub const BEP_UPLOAD_WAIT: &str = "--build_event_json_file_upload_mode=wait_for_upload_complete";

/// Regex of aspect outputs kept on disk under `--remote_download_minimal` (Bazel ≥ 7, Appendix A).
const INFO_DOWNLOAD_REGEX: &str = r"--remote_download_regex=.*\.intellij-info\.txt$";

/// The same with the generated sources of the companion aspect's `gd-gensrc` output group (docs/DESIGN-v4-lsp.md
/// §2.1): its records, source jars and generated `.java`/`.kt` files.
const GENSRC_DOWNLOAD_REGEX: &str =
    r"--remote_download_regex=.*\.intellij-info\.txt$|.*\.gd-gensrc\.json$|.*-src\.jar$|.*\.srcjar$|.*\.(java|kt)$";

/// The companion aspect's output group (`gd_sync::gensrc::OUTPUT_GROUP`).
pub const GENSRC_GROUP: &str = "gd-gensrc";

/// The companion aspect's compile-jar group (`gd_sync::gensrc::COMPILE_JARS_GROUP`, 0.2.2).
pub const COMPILE_JARS_GROUP: &str = "gd-compile-jars";

/// Its outputs kept on disk under `--remote_download_minimal`: the jars.
const JARS_DOWNLOAD_REGEX: &str = r"--remote_download_regex=.*\.jar$";

/// The tag every IDE-excluded target carries.
const NO_IDE_TAG: &str = "-no-ide";

/// Small argv accumulator.
struct Args(Vec<String>);

impl Args {
    fn new(cmd: &str) -> Self {
        Self(vec![cmd.to_string()])
    }

    fn push(&mut self, a: impl Into<String>) -> &mut Self {
        self.0.push(a.into());
        self
    }

    fn extend<'a>(&mut self, it: impl IntoIterator<Item = &'a String>) -> &mut Self {
        self.0.extend(it.into_iter().cloned());
        self
    }

    fn tool_tag(&mut self, c: &Common) -> &mut Self {
        let tag = c.tool_tag.trim();
        if !tag.is_empty() {
            let tag = tag.strip_prefix("--tool_tag=").unwrap_or(tag);
            self.0.push(format!("--tool_tag={tag}"));
        }
        self
    }

    /// `--curses=no --color=yes|no --noprogress_in_terminal_title` (non-PTY variant of HG).
    fn ui(&mut self, color: bool) -> &mut Self {
        self.push("--curses=no")
            .push(if color { "--color=yes" } else { "--color=no" })
            .push("--noprogress_in_terminal_title")
    }

    fn bep(&mut self, bep_json: &str) -> &mut Self {
        if !bep_json.is_empty() {
            self.push(format!("--build_event_json_file={bep_json}")).push(BEP_UPLOAD_WAIT);
        }
        self
    }

    /// Targets go last: inline after `--` (so `-pattern` excludes are not read as options), or a pattern file.
    fn targets(&mut self, t: Targets) -> &mut Self {
        match t {
            Targets::None => {}
            Targets::Inline(v) if v.is_empty() => {}
            Targets::Inline(v) => {
                self.push("--");
                self.0.extend(v);
            }
            Targets::PatternFile(p) => {
                self.push(format!("--target_pattern_file={p}"));
            }
        }
        self
    }

    fn done(self) -> Invocation {
        Invocation { startup: Vec::new(), args: self.0, pattern_file: None }
    }
}

/// Value of the last `--name=value` or `--name value` in `flags`.
fn last_value(flags: &[String], name: &str) -> Option<String> {
    let eq = format!("--{name}=");
    let bare = format!("--{name}");
    let mut found = None;
    let mut it = flags.iter().peekable();
    while let Some(f) = it.next() {
        if let Some(v) = f.strip_prefix(&eq) {
            found = Some(v.to_string());
        } else if *f == bare
            && let Some(v) = it.peek()
            && !v.starts_with("--")
        {
            found = Some((*v).clone());
            it.next();
        }
    }
    found
}

/// `flags` without any `--name=value` / `--name value` occurrence.
fn without(flags: &[String], name: &str) -> Vec<String> {
    let eq = format!("--{name}=");
    let bare = format!("--{name}");
    let mut out = Vec::with_capacity(flags.len());
    let mut it = flags.iter().peekable();
    while let Some(f) = it.next() {
        if f.starts_with(&eq) {
            continue;
        }
        if *f == bare {
            if it.peek().is_some_and(|v| !v.starts_with("--")) {
                it.next();
            }
            continue;
        }
        out.push(f.clone());
    }
    out
}

/// Last `--remote_download_outputs` value incl. the expansion flags `--remote_download_{minimal,toplevel,all}`.
fn remote_download_outputs(flags: &[String]) -> Option<String> {
    let mut found = None;
    let mut it = flags.iter().peekable();
    while let Some(f) = it.next() {
        if let Some(v) = f.strip_prefix("--remote_download_outputs=") {
            found = Some(v.to_string());
        } else if f == "--remote_download_outputs" {
            if let Some(v) = it.peek()
                && !v.starts_with("--")
            {
                found = Some((*v).clone());
                it.next();
            }
        } else if let Some(v) = f.strip_prefix("--remote_download_")
            && matches!(v, "minimal" | "toplevel" | "all")
        {
            found = Some(v.to_string());
        }
    }
    found
}

/// `bazel info <INFO_KEYS>`.
pub fn info() -> Invocation {
    let mut a = Args::new("info");
    for k in INFO_KEYS {
        a.push(*k);
    }
    a.done()
}

/// `bazel build --nobuild` without targets: BEP `optionsParsed.cmdLine` yields the effective (rc-expanded) options
/// [U-22]; read it with [`parse_effective_options`].
///
/// `build --tool_tag=T --nobuild <sync_flags> --curses=no --color=no --noprogress_in_terminal_title <build_flags>
/// --build_event_json_file=<bep> --build_event_json_file_upload_mode=wait_for_upload_complete`.
/// It carries the sync build's configuration flags (`sync_flags` + `build_flags`, as HG's empty build does) so that
/// the effective values are those of the sync build and the probe does not change the analysis configuration.
pub fn options_probe(c: &Common, bep_json: &str) -> Invocation {
    let mut a = Args::new("build");
    a.tool_tag(c).push("--nobuild").extend(&c.sync_flags).ui(false).extend(&c.build_flags).bep(bep_json);
    a.done()
}

/// Effective `--build_tag_filters` and `--remote_download_outputs` from BEP `optionsParsed.cmdLine` (last value wins;
/// HG `BazelBspAspectsManager.fetchFilesFromOutputGroups`).
pub fn parse_effective_options(cmd_line: &[String]) -> EffectiveOptions {
    EffectiveOptions {
        build_tag_filters: last_value(cmd_line, "build_tag_filters"),
        remote_download_outputs: remote_download_outputs(cmd_line),
    }
}

/// The aspect sync build (DESIGN.md §4.2.3):
/// `build --tool_tag=T --aspects=<aspect> --output_groups=<g1,g2> --keep_going --norun_validations
/// --skip_incompatible_explicit_targets [--build_manual_tests] <sync_flags> --build_tag_filters=[<existing>,]-no-ide
/// --curses=no --color=no --noprogress_in_terminal_title <build_flags> [--remote_download_regex=.*\.intellij-info\.txt$
/// (≥ 7)] [--remote_download_outputs=toplevel] --build_event_json_file=<bep> --build_event_json_file_upload_mode=…
/// <targets>`.
///
/// `<existing>` = the last `--build_tag_filters` of `build_flags`, else of `sync_flags`, else the probe's (`eff`);
/// those flags are removed from `sync_flags`/`build_flags` because the merged value replaces them (otherwise a
/// `build_flags` value after ours would drop `-no-ide`). `--remote_download_outputs=toplevel` is added when the
/// effective value (flags, else probe) is `minimal`.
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
    sync_build_with(c, eff, v, &[aspect_label], groups, allow_manual, patterns, bep_json)
}

/// [`sync_build`] with several aspects (`--aspects=a,b`: the IA aspect and the companion `gd_gensrc` aspect,
/// docs/DESIGN-v4-lsp.md §2.1). With the [`GENSRC_GROUP`] output group, `--remote_download_regex` also keeps the
/// generated sources on disk. Also the targeted "Build generated sources" build (§2.1, WP46): the same argv with the
/// `gd-gensrc`/`intellij-build` groups and exactly the labels to build.
#[allow(clippy::too_many_arguments)]
pub fn sync_build_with(
    c: &Common,
    eff: &EffectiveOptions,
    v: &BazelVersion,
    aspects: &[&str],
    groups: &[&str],
    allow_manual: bool,
    patterns: Targets,
    bep_json: &str,
) -> Result<Invocation, CliError> {
    let existing = last_value(&c.build_flags, "build_tag_filters")
        .or_else(|| last_value(&c.sync_flags, "build_tag_filters"))
        .or_else(|| eff.build_tag_filters.clone())
        .filter(|f| !f.trim().is_empty());
    let tag_filters = match existing {
        Some(f) => format!("--build_tag_filters={},{NO_IDE_TAG}", f.trim().trim_end_matches(',')),
        None => format!("--build_tag_filters={NO_IDE_TAG}"),
    };
    let download = remote_download_outputs(&c.build_flags)
        .or_else(|| remote_download_outputs(&c.sync_flags))
        .or_else(|| eff.remote_download_outputs.clone());
    let sync_flags = without(&c.sync_flags, "build_tag_filters");
    let build_flags = without(&c.build_flags, "build_tag_filters");

    let mut a = Args::new("build");
    let aspects: Vec<&str> = aspects.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    a.tool_tag(c).push(format!("--aspects={}", aspects.join(",")));
    if !groups.is_empty() {
        a.push(format!("--output_groups={}", groups.join(",")));
    }
    a.push("--keep_going").push("--norun_validations").push("--skip_incompatible_explicit_targets");
    if allow_manual {
        a.push("--build_manual_tests");
    }
    a.extend(&sync_flags).push(tag_filters).ui(false).extend(&build_flags);
    if v.major >= 7 {
        a.push(if groups.contains(&COMPILE_JARS_GROUP) {
            JARS_DOWNLOAD_REGEX
        } else if groups.contains(&GENSRC_GROUP) {
            GENSRC_DOWNLOAD_REGEX
        } else {
            INFO_DOWNLOAD_REGEX
        });
    }
    if download.as_deref() == Some("minimal") {
        a.push("--remote_download_outputs=toplevel");
    }
    a.bep(bep_json).targets(patterns);
    let inv = a.done();
    validate(&inv)?;
    Ok(inv)
}

/// `fetch --tool_tag=T --repo=@@<r>…` (Bazel ≥ 7.1, bzlmod): fetches exactly these repositories (0.2.2: Maven
/// downloads a sync expected but did not find, e.g. with a remote repository cache).
pub fn fetch_repos(c: &Common, canonical: &[String]) -> Result<Invocation, CliError> {
    let mut a = Args::new("fetch");
    a.tool_tag(c);
    for r in canonical {
        a.push(format!("--repo=@@{}", r.trim_start_matches('@')));
    }
    let inv = a.done();
    validate(&inv)?;
    Ok(inv)
}

/// Plugin-driven build (DESIGN.md §4.3): `build --tool_tag=T --keep_going --curses=no --color=…
/// --noprogress_in_terminal_title <build_flags> [<debug_flags> if debug] <user_flags> --build_event_json_file=<bep>
/// --build_event_json_file_upload_mode=… <targets>` (BEP flags omitted when `bep_json` is empty).
pub fn build(c: &Common, patterns: Targets, bep_json: &str, debug: bool) -> Result<Invocation, CliError> {
    let mut a = Args::new("build");
    a.tool_tag(c).push("--keep_going").ui(c.color).extend(&c.build_flags);
    if debug {
        a.extend(&c.debug_flags);
    }
    a.extend(&c.user_flags).bep(bep_json).targets(patterns);
    let inv = a.done();
    validate(&inv)?;
    Ok(inv)
}

/// `[--noblock_for_lock] query --query_file=<expr_file> --output=<o> [--keep_going] <extra>`. `noblock` makes the
/// client fail fast with exit 9 instead of waiting for the server lock (MCP, details pane) [U-23].
pub fn query(expr_file: &str, output: QueryOutput, keep_going: bool, noblock: bool, extra: &[String]) -> Invocation {
    let mut a = Args::new("query");
    a.push(format!("--query_file={expr_file}")).push(format!("--output={}", output.as_str()));
    if keep_going {
        a.push("--keep_going");
    }
    a.extend(extra);
    let mut inv = a.done();
    if noblock {
        inv.startup.push("--noblock_for_lock".to_string());
    }
    inv
}

/// The quick-sync query (§4.2.1): `query --query_file=<f> --output=streamed_jsonproto --keep_going
/// --consistent_labels --proto:output_rule_attrs=<QUICK_SYNC_ATTRS> --proto:default_values=false
/// --noproto:rule_inputs_and_outputs` (no `build_flags`).
pub fn quick_sync_query(expr_file: &str) -> Invocation {
    let extra = [
        "--consistent_labels".to_string(),
        format!("--proto:output_rule_attrs={QUICK_SYNC_ATTRS}"),
        "--proto:default_values=false".to_string(),
        "--noproto:rule_inputs_and_outputs".to_string(),
    ];
    query(expr_file, QueryOutput::StreamedJsonProto, true, false, &extra)
}

/// `//<prefix>.bazelbsp/...` with `prefix` normalised to `""` or `"dir/"`.
fn bazelbsp_pattern(prefix: &str) -> String {
    let p = prefix.trim().trim_matches('/');
    if p.is_empty() { "//.bazelbsp/...".to_string() } else { format!("//{p}/.bazelbsp/...") }
}

/// `attr("tags", "^((?!manual|no-ide).)*$", kind(rule, <expr>)) - "//<prefix>.bazelbsp/..."` (only `no-ide` when
/// `allow_manual`; HG `BazelCommand.Query.excludeManualTargetsQueryString` plus our `no-ide` filter). While
/// `<prefix>.bazelbsp/` does not exist that term makes every supported version print `ERROR: Skipping
/// '//<prefix>.bazelbsp/...': no targets found beneath …` and exit 3 with complete results [U-19, WP0.5]
/// ([`is_expected_bazelbsp_skip`]). `patterns_expr` must be a non-empty query expression
/// (`gd_label::patterns::query_expression`).
pub fn quick_sync_expression(patterns_expr: &str, prefix: &str, allow_manual: bool) -> String {
    let tags = if allow_manual { "no-ide" } else { "manual|no-ide" };
    format!(
        "attr(\"tags\", \"^((?!{tags}).)*$\", kind(rule, {})) - \"{}\"",
        patterns_expr.trim(),
        bazelbsp_pattern(prefix)
    )
}

/// Whether a stderr line is the expected `ERROR: Skipping '//<prefix>.bazelbsp/...': no targets found beneath …` of a
/// quick sync that ran before the aspect directory existed (§4.2.1).
pub fn is_expected_bazelbsp_skip(line: &str, prefix: &str) -> bool {
    let line = gd_core::strip_ansi(line);
    let Some(rest) = line.trim().strip_prefix("ERROR:") else {
        return false;
    };
    let expected = format!("Skipping '{}': no targets found beneath", bazelbsp_pattern(prefix));
    rest.trim_start().starts_with(&expected)
}

/// Whether a stderr line says that the server is busy with another command (wait or, with `--noblock_for_lock`,
/// exit 9).
pub fn is_busy_lock_line(line: &str) -> bool {
    crate::BUSY_LOCK_MARKERS.iter().any(|m| line.contains(m))
}

/// `cquery --tool_tag=T --query_file=<f> --output=files --keep_going --curses=no --color=… --noprogress_in_terminal_title
/// <build_flags>` (output files of the configured targets; cquery inherits `build_flags` like HG).
pub fn cquery_files(c: &Common, expr_file: &str) -> Invocation {
    let mut a = Args::new("cquery");
    a.tool_tag(c)
        .push(format!("--query_file={expr_file}"))
        .push("--output=files")
        .push("--keep_going")
        .ui(c.color)
        .extend(&c.build_flags);
    a.done()
}

/// Later (A24, compile_commands): `aquery --tool_tag=T --query_file=<f> --output=jsonproto --include_commandline
/// --noinclude_artifacts --keep_going --curses=no --color=… --noprogress_in_terminal_title <build_flags>`. aquery has
/// no `streamed_jsonproto` (U-21 false): the caller must keep each document small (per-shard expressions, far below
/// the 128 MiB lossless cap, D12). The output parser is designed with A24.
pub fn aquery_cpp_compile(c: &Common, query_file: &str) -> Invocation {
    let mut a = Args::new("aquery");
    a.tool_tag(c)
        .push(format!("--query_file={query_file}"))
        .push("--output=jsonproto")
        .push("--include_commandline")
        .push("--noinclude_artifacts")
        .push("--keep_going")
        .ui(c.color)
        .extend(&c.build_flags);
    a.done()
}

/// `mod dump_repo_mapping <repos…>` (`""` = root module). The output has one JSON object per requested repository
/// **in argument order** ([`crate::mod_out::parse_dump_repo_mapping`]); needs Bazel ≥ 7.1.
pub fn mod_dump_repo_mapping(repos: &[&str]) -> Invocation {
    let mut a = Args::new("mod");
    a.push("dump_repo_mapping");
    for r in repos {
        a.push(*r);
    }
    a.done()
}

/// `mod show_repo [--output=streamed_jsonproto] <names…>` (names `@@canonical`, `@apparent` or module names; sorted and
/// deduplicated as in HG `ModuleResolver.resolveModules`). JSON output exists on Bazel ≥ 9 only
/// (8.2 rejects it, fixtures/recorded/VERIFICATION.md).
pub fn mod_show_repo(names: &[String], streamed_json: bool) -> Invocation {
    let mut sorted: Vec<&String> = names.iter().collect();
    sorted.sort();
    sorted.dedup();
    let mut a = Args::new("mod");
    a.push("show_repo");
    if streamed_json {
        a.push("--output=streamed_jsonproto");
    }
    a.extend(sorted);
    a.done()
}

/// [`mod_show_repo`] split into calls of at most [`SHOW_REPO_BATCH`] names each (sorted, deduplicated), so that each
/// stays within the host's argument limit. Empty `names` → no call.
pub fn mod_show_repo_batches(names: &[String], streamed_json: bool) -> Vec<Invocation> {
    let mut sorted: Vec<String> = names.to_vec();
    sorted.sort();
    sorted.dedup();
    sorted.chunks(SHOW_REPO_BATCH).map(|chunk| mod_show_repo(chunk, streamed_json)).collect()
}

/// `mod graph --output=json`.
pub fn mod_graph_json() -> Invocation {
    let mut a = Args::new("mod");
    a.push("graph").push("--output=json");
    a.done()
}

/// WORKSPACE rule sets (§4.2.2 S5; HG `BazelWorkspaceExternalRulesetsQueryImpl`): `query //external:*
/// --output=streamed_jsonproto --order_output=no --proto:output_rule_attrs=name,generator_function`
/// ([`crate::query_out::workspace_ruleset_names`]).
pub fn workspace_external_query() -> Invocation {
    let mut a = Args::new("query");
    a.push("//external:*")
        .push("--output=streamed_jsonproto")
        .push("--order_output=no")
        .push("--proto:output_rule_attrs=name,generator_function");
    a.done()
}

/// `run --tool_tag=T --curses=no --color=… --noprogress_in_terminal_title <build_flags> <label> [-- <program_args>]`
/// (gazelle etc.; HG `BazelCommand.Run`).
pub fn run_label(c: &Common, label: &str, program_args: &[String]) -> Invocation {
    let mut a = Args::new("run");
    a.tool_tag(c).ui(c.color).extend(&c.build_flags).push(label);
    if !program_args.is_empty() {
        a.push("--").extend(program_args);
    }
    a.done()
}

/// The host's process limits (verify-process-fs §0): at most [`MAX_ARGS`] arguments of at most [`MAX_ARG_BYTES`]
/// bytes each (startup options count).
pub fn validate(inv: &Invocation) -> Result<(), CliError> {
    let n = inv.startup.len() + inv.args.len();
    if n > MAX_ARGS {
        return Err(CliError::TooManyArgs);
    }
    match inv.startup.iter().chain(&inv.args).position(|a| a.len() > MAX_ARG_BYTES) {
        Some(i) => Err(CliError::ArgTooLong(i)),
        None => Ok(()),
    }
}
