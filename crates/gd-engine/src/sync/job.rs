//! The sync job: one linear state machine for quick, full, partial and if-needed syncs (§4.1, §4.2, §4.10).
//!
//! Each [`Phase`] either does a bounded amount of CPU work and moves on ([`Step::Continue`] / [`Step::Yield`]), or
//! returns one Bazel invocation ([`Step::Run`]); the engine runs it, feeds [`Run`] through the job callbacks and calls
//! `step` again after the exit, which dispatches to the phase's `*_done` handler.

use super::diags::{self, BuildFailures};
use super::infos::{self, InfoError, ModelFns};
use super::query::{self, ErrLine, QueryAcc};
use super::session::{CachedAspect, LastQuery, SessionRef};
use super::view::{self, Placement, ViewData};
use super::{commit, repos};
use crate::engine::job::{Abort, BazelRun, BepRead, CHANNEL_BAZEL, Job, JobCx, JobEnd, RunExit, Step};
use crate::persist::{SnapshotCommit, names};
use crate::{DiagSet, Effect, Exit, IoError, JobKind, Level, SyncStatus, TooLarge, UiAction};
use gd_bazel_cli::mod_out::{ModuleDep, ShowRepo};
use gd_bazel_cli::{self as cli, BazelInfo, BazelStatus, Cmd, Common, EffectiveOptions, Invocation, Targets, timeouts};
use gd_bep::diagnostics::{BuildDiag, StreamParser};
use gd_bep::{BepModel, BepReader};
use gd_core::{BazelVersion, Severity, paths};
use gd_index::TargetIndex;
use gd_label::RepoMapping;
use gd_label::patterns::TargetPattern;
use gd_sync::aspect::{self, AspectConfig};
use gd_sync::graph::{Roots, TargetGraph};
use gd_sync::model::{ModelInputs, ModelOptions, ProjectModel};
use gd_sync::paths::PathResolver;
use gd_sync::reduce::InfoSummary;
use gd_sync::scope::SyncScope;
use gd_sync::snapshot::{self, Outcome, ShardReader, ShardWriter, SyncSnapshot};
use std::collections::{BTreeMap, BTreeSet};

/// The status line of an in-IDE sync with a JVM model: generated sources need the daemon (docs/DESIGN-v4-lsp.md D33).
pub const DAEMON_REQUIRED_LINE: &str =
    "Language servers: daemon-required (generated sources: proto/grpc code is materialised by gleisdreieck-daemon)";

/// `--tool_tag` value (Appendix A).
const TOOL_TAG: &str = concat!("gleisdreieck:", env!("CARGO_PKG_VERSION"));
/// S4 is skipped when a quick sync finished less than this long ago (§4.2.2).
const QUERY_FRESH_MS: u64 = 60_000;
/// Kept stderr tail (error messages, `show_repo` retries).
const STDERR_TAIL: usize = 64 << 10;
/// Unexpected `ERROR:` lines kept per run.
const MAX_ERRORS: usize = 20;
/// `show_repo` retries without a rejected repository (HG `resolveOneModuleBatch`).
const MAX_SHOW_RETRIES: u32 = 8;
/// CPU time per step before yielding (the engine slice is ≈ 200 ms).
const STEP_MS: u64 = 150;
/// Library jars whose existence S10 checks after an analysis-only sync (U-12).
const LIBRARY_JAR_CHECKS: usize = 32;
/// Most host `stat` calls of the library-jar plan (0.2.2, one step).
const MAX_PLAN_STATS: u32 = 4_000;

/// S10 seam for WP11c: writes the language-server files of a committed model (§4.2.6) and returns log lines.
pub(crate) type ModelWriter = fn(&mut JobCx<'_>, &ProjectModel) -> crate::model_write::SyncWrite;

/// What a sync job does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `sync-quick` (§4.2.1).
    Quick,
    /// Full sync S0–S11 (§4.2.2); `build` = also `intellij-build`.
    Full { build: bool },
    /// Re-open with `syncOnOpen = ifNeeded` after a complete sync: `bazel info`, then a full sync only if
    /// `execution_root` or `release` changed (§4.1).
    IfNeeded { build: bool },
    /// Partial sync of explicit patterns, merged into the previous snapshot (§4.2.4).
    Partial { patterns: Vec<String>, build: bool },
}

/// Why a sync ends with outcome `QueryOnly` (§4.2.3).
#[derive(Debug, Clone, PartialEq, Eq)]
enum QueryOnly {
    /// `project.write` is not granted (the aspect cannot be written).
    NoWrite,
    /// Setting `infoSource = query`.
    Setting,
    /// No `fs.read` grant covers the output base.
    NoRead(String),
}

impl QueryOnly {
    fn tooltip(&self) -> String {
        match self {
            Self::NoWrite => "Info source: query (grant 'project.write' for the aspect sync)".into(),
            Self::Setting => "Info source: query (setting infoSource)".into(),
            Self::NoRead(ob) => match output_base_grant(ob) {
                Some(g) => format!("Info source: query (grant '{g}' to read aspect results from {ob})"),
                None => format!(
                    "Info source: query (no 'fs.read' grant of the plugin covers {ob}: use gleisdreieck-daemon)"
                ),
            },
        }
    }

    /// Why a query-only sync wrote no language-server files (status tooltip, notification).
    fn model_reason(&self) -> String {
        match self {
            Self::NoWrite => "the sync was query-only: 'project.write' is not granted".into(),
            Self::Setting => "the sync was query-only: setting infoSource = query".into(),
            Self::NoRead(ob) => match output_base_grant(ob) {
                Some(g) => format!("the sync was query-only: '{g}' is not granted"),
                None => "the sync was query-only: the output base is outside the plugin's fs.read grants".into(),
            },
        }
    }
}

/// Whether the target index has Java, Kotlin, Scala or Python targets of the main repository (the languages whose
/// servers read the generated files).
fn model_languages_in_index(cx: &JobCx<'_>) -> bool {
    cx.state
        .index
        .targets
        .iter()
        .any(|t| !t.external && ["java_", "kt_jvm_", "scala_", "py_"].iter().any(|k| t.kind.starts_with(k)))
}

/// The `fs.read` grants the plugin declares for Bazel output bases (plugin.toml). `~` is the home directory where the
/// plugin runs (the remote machine for a remote project). `/private/var/tmp` (macOS' default output base) was dropped
/// in 0.1.6, because OpenIDEA 0.1.60 and older reject an absolute POSIX path in a manifest on Windows (issue #4), and
/// is back in 0.2.0, which requires OpenIDEA 0.1.61 (API 1.24): it accepts absolute paths of any OS everywhere (a
/// grant for another OS' path just grants nothing there).
pub const OUTPUT_BASE_GRANTS: [&str; 2] = ["fs.read:~/.cache/bazel", "fs.read:/private/var/tmp"];

/// The declared `fs.read` grant that covers an output base: `~/.cache/bazel` (Bazel's default on Linux, and on
/// any OS with `--output_user_root=<home>/.cache/bazel`), `/private/var/tmp` (the default on macOS); `None` when no
/// declared grant covers it (only gleisdreieck-daemon can read it then). `~` is the home directory of the user
/// running the plugin, recognised as `/Users/<name>`, `/home/<name>` or `/root`.
pub fn output_base_grant(output_base: &str) -> Option<&'static str> {
    let ob = gd_core::paths::normalize(output_base);
    let under = |dir: &str| ob == dir || ob.starts_with(&format!("{dir}/"));
    if under("/private/var/tmp") || under("/var/tmp") {
        return OUTPUT_BASE_GRANTS.get(1).copied();
    }
    let i = ob.find("/.cache/bazel")?;
    let home = ob.get(..i)?;
    let rest = ob.get(i + "/.cache/bazel".len()..)?;
    let segs: Vec<&str> = home.split('/').filter(|s| !s.is_empty()).collect();
    let home_like = matches!(segs.as_slice(), ["Users" | "home", _] | ["root"]);
    (home_like && (rest.is_empty() || rest.starts_with('/'))).then(|| OUTPUT_BASE_GRANTS.first().copied()).flatten()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    View,
    Info,
    Probe,
    Gazelle,
    Query,
    QuickMerge,
    QuickIndex,
    QuickRunConfigs,
    DumpRoot,
    DumpTransitive,
    ModuleFile,
    ModGraph,
    ShowRepo,
    WorkspaceExternal,
    Aspect,
    Build,
    PrevSnapshot,
    ReadInfos,
    Graph,
    LocalRepos,
    Index,
    PackageReads,
    Model,
    QueryOnlySnapshot,
    Shards,
    MergeIndex,
    Commit,
    CommitMeta,
    ModelFiles,
    /// 0.2.2: the compile jars of library targets ([`gd_sync::libjars`]), then the model files again.
    LibJars,
    Finish,
}

/// BEP of a running process.
#[derive(Debug, Default)]
struct BepAcc {
    reader: BepReader,
    model: BepModel,
    too_large: bool,
    unreadable: Option<IoError>,
}

/// What a [`Run`] collects besides stdout/stderr.
#[derive(Debug, Clone, Default)]
struct RunCfg {
    /// Streamed query NDJSON (workspace root for `location`s).
    query_ws: Option<String>,
    /// BEP JSON.
    bep: bool,
    /// Stderr diagnostics stream parser `(workspace root, execution root)`.
    stream: Option<(String, String)>,
}

/// Output of the process in flight.
#[derive(Debug, Default)]
struct Run {
    cfg: RunCfg,
    stdout: String,
    stdout_overflow: bool,
    err_line: String,
    stderr_tail: String,
    errors: Vec<String>,
    pattern_errors: Vec<(String, String)>,
    expected_skip: bool,
    query: Option<QueryAcc>,
    /// Stdout bytes of a query run (guard [`crate::Limits::max_query_bytes`]).
    query_bytes: u64,
    /// An in-IDE guard tripped while reading the query (the process was stopped).
    too_large: Option<TooLarge>,
    bep: Option<BepAcc>,
    stream: Option<StreamParser>,
    stream_diags: Vec<BuildDiag>,
    exit: Option<RunExit>,
}

impl Run {
    /// Discards the output of a run that is retried (exit 39), keeping its configuration.
    fn reset(&mut self) {
        let cfg = self.cfg.clone();
        *self = Run::with(cfg);
    }

    /// A run collecting what `cfg` asks for.
    fn with(cfg: RunCfg) -> Self {
        Run {
            query: cfg.query_ws.as_deref().map(QueryAcc::new),
            bep: cfg.bep.then(BepAcc::default),
            stream: cfg.stream.as_ref().map(|(ws, er)| StreamParser::new(ws, er)),
            cfg,
            ..Run::default()
        }
    }

    fn push_stdout(&mut self, s: &str, max: usize) {
        if self.stdout.len().saturating_add(s.len()) > max {
            self.stdout_overflow = true;
        } else {
            self.stdout.push_str(s);
        }
    }

    fn push_stderr(&mut self, s: &str, prefix: &str) {
        if s.is_empty() {
            return;
        }
        if let Some(p) = &mut self.stream {
            self.stream_diags.extend(p.feed(s));
        }
        self.stderr_tail.push_str(s);
        if self.stderr_tail.len() > STDERR_TAIL {
            let cut = self.stderr_tail.ceil_char_boundary(self.stderr_tail.len() - STDERR_TAIL / 2);
            self.stderr_tail = self.stderr_tail.split_off(cut);
        }
        self.err_line.push_str(s);
        let mut lines = std::mem::take(&mut self.err_line);
        let tail_start = lines.rfind('\n').map_or(0, |i| i + 1);
        let tail = lines.split_off(tail_start);
        for line in lines.lines() {
            self.classify(line, prefix);
        }
        self.err_line = if tail.len() > STDERR_TAIL { String::new() } else { tail };
    }

    fn flush_stderr(&mut self, prefix: &str) {
        let line = std::mem::take(&mut self.err_line);
        if !line.trim().is_empty() {
            self.classify(&line, prefix);
        }
        if let Some(p) = &mut self.stream {
            self.stream_diags.extend(p.finish());
        }
    }

    fn classify(&mut self, line: &str, prefix: &str) {
        match query::classify_error(line, prefix) {
            Some(ErrLine::ExpectedSkip) => self.expected_skip = true,
            Some(ErrLine::Pattern(s, m)) if self.pattern_errors.len() < MAX_ERRORS => self.pattern_errors.push((s, m)),
            Some(ErrLine::Other(m)) if self.errors.len() < MAX_ERRORS => self.errors.push(m),
            Some(ErrLine::Pattern(..) | ErrLine::Other(_)) | None => {}
        }
    }

    fn first_error(&self) -> Option<String> {
        self.errors.first().cloned().or_else(|| self.pattern_errors.first().map(|(_, m)| m.clone()))
    }

    fn status(&self) -> BazelStatus {
        self.exit.as_ref().map_or(BazelStatus::Killed, |e| e.status)
    }

    /// The runner stopped the process after its [`BazelRun::timeout_ms`].
    fn timed_out(&self) -> bool {
        self.exit.as_ref().is_some_and(|e| e.timed_out)
    }

    fn exit_text(&self) -> String {
        match self.exit.as_ref().map(|e| e.exit) {
            Some(Exit::Code(c)) => format!("exit {c}"),
            Some(Exit::Killed) | None => "killed".into(),
        }
    }
}

fn label_hash(label: &str) -> u64 {
    gd_core::fnv1a64(label.as_bytes())
}

/// `"1 error"`, `"3 errors"`.
fn plural(n: u32, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

fn usable(s: BazelStatus) -> bool {
    matches!(s, BazelStatus::Success | BazelStatus::QueryPartial | BazelStatus::NoTests)
}

/// The parked query index (S8b–S9): the same JSON as `persist::index_to_json`, in a buffer of exactly its length.
/// `serde_json::to_string` grows its buffer by doubling, so the park tick would briefly hold up to 2× the JSON and
/// keep up to half of it as dead capacity through the S8b–S9 memory peak; a counting pass sizes the buffer first.
fn parked_json(index: &TargetIndex) -> String {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    if serde_json::to_writer(&mut count, index).is_err() {
        return crate::persist::index_to_json(index);
    }
    let mut buf = Vec::with_capacity(count.0);
    match serde_json::to_writer(&mut buf, index).map(|()| String::from_utf8(buf)) {
        Ok(Ok(mut json)) => {
            json.shrink_to_fit();
            json
        }
        _ => crate::persist::index_to_json(index),
    }
}

/// Takes the session index without its lookup maps (they are rebuilt by `finish` when it is restored), so that they
/// are freed before the index is serialised for parking.
fn take_index_data(index: &mut TargetIndex) -> TargetIndex {
    let mut out = TargetIndex::default();
    out.targets = std::mem::take(&mut index.targets);
    out.deps = std::mem::take(&mut index.deps);
    *index = TargetIndex::default();
    out
}

/// HG `merge` of two outcomes (gd-sync's is private): `QueryOnly` wins, errors add up.
fn merge_outcomes(prev: &Outcome, new: &Outcome) -> Outcome {
    match (prev, new) {
        (Outcome::QueryOnly, _) | (_, Outcome::QueryOnly) => Outcome::QueryOnly,
        (Outcome::Partial { errors: a }, Outcome::Partial { errors: b }) => {
            Outcome::Partial { errors: a.saturating_add(*b) }
        }
        (Outcome::Partial { errors }, Outcome::Complete) | (Outcome::Complete, Outcome::Partial { errors }) => {
            Outcome::Partial { errors: *errors }
        }
        (Outcome::Complete, Outcome::Complete) => Outcome::Complete,
    }
}

/// Java `os.name` of the machine Bazel runs on, derived from the output base (the wasm plugin cannot ask its own OS,
/// IFACE-CHANGES WP8a).
fn os_of(info: &BazelInfo) -> String {
    let ob = info.output_base.as_str();
    let b = ob.as_bytes();
    // The host configuration in `bazel-bin` names the platform (`darwin_arm64-fastbuild`, `x64_windows-fastbuild`)
    // even when `--output_user_root` moves the output base (e.g. `/private/tmp/...`).
    let config = info.bazel_bin.rsplit_once("/bazel-out/").map_or("", |(_, c)| c);
    if config.contains("windows")
        || (b.len() >= 3 && b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':'))
    {
        "windows".into()
    } else if config.starts_with("darwin")
        || ["/private/var/", "/var/folders/", "/Users/"].iter().any(|p| ob.starts_with(p))
    {
        "mac os x".into()
    } else {
        "linux".into()
    }
}

/// A sync (see the module docs).
#[derive(Debug)]
pub(crate) struct SyncJob {
    mode: Mode,
    session: SessionRef,
    model_writer: Option<ModelWriter>,
    phase: Phase,
    run: Option<Run>,
    log: Vec<String>,
    /// Metadata commands that timed out (`"<what>: timed out after N s; continuing without …"`), shown in the final
    /// status tooltip.
    degraded: Vec<String>,
    // S1/S2
    view: ViewData,
    prefix: String,
    patterns: Vec<TargetPattern>,
    origins: Vec<view::Origin>,
    unsupported: Option<String>,
    route: Option<QueryOnly>,
    eff: EffectiveOptions,
    /// The model has a JVM part: the status says that generated sources need the daemon (D33).
    jvm_model: bool,
    /// The probe's `optionsParsed.cmdLine` (empty: skipped or failed; docs/DESIGN-v4-lsp.md §1.2).
    cmd_line: Vec<String>,
    probe_key: u64,
    /// [`CachedAspect::key`] of this sync (non-quick syncs, set at S2).
    aspect_key: u64,
    // S4
    /// `fnv1a64` of the query expression ([`LastQuery::key`]).
    query_key: u64,
    query_labels: Option<BTreeSet<u64>>,
    query_index: Option<TargetIndex>,
    // S5
    root_names: Option<BTreeMap<String, String>>,
    transitive: Vec<String>,
    transitive_maps: Vec<BTreeMap<String, String>>,
    direct: Vec<ModuleDep>,
    show_queue: Vec<Vec<String>>,
    show_current: Vec<String>,
    show_retries: u32,
    show_results: Vec<ShowRepo>,
    mapping: RepoMapping,
    /// [`CachedAspect::nonlocal`]: repositories S5/S8a learnt are not local.
    nonlocal: BTreeSet<String>,
    aspect: Option<AspectConfig>,
    // S7
    roots: Vec<String>,
    build_status: Option<BazelStatus>,
    bep_too_large: bool,
    files: Vec<String>,
    // S8
    resolver: Option<PathResolver>,
    next_file: usize,
    summaries: Vec<InfoSummary>,
    unreadable: u32,
    denied: bool,
    invalid: u32,
    prev_reader: Option<ShardReader>,
    prev_next: u32,
    prev: Option<SyncSnapshot>,
    header: Option<SyncSnapshot>,
    graph: Option<TargetGraph>,
    imported: BTreeSet<String>,
    s8a_requested: Vec<String>,
    reread: bool,
    // S8b
    build_files: Option<BTreeMap<String, String>>,
    aspect_index: Option<TargetIndex>,
    parked_index: Option<String>,
    /// Test override of [`crate::Limits::park_index_targets`] (the smaller one applies).
    pub(crate) park_threshold: usize,
    reads: Vec<String>,
    next_read: usize,
    packages: BTreeMap<String, String>,
    model: ProjectModel,
    /// [`ModelOptions::built`] of the model.
    built: bool,
    failures: BuildFailures,
    outcome: Outcome,
    // S9
    snapshot: Option<SyncSnapshot>,
    writer: Option<ShardWriter>,
    commit: Option<SnapshotCommit>,
    /// Non-external targets of a committed full sync: the onboarding notifications follow S10 (§4.1 step 5).
    onboarding: Option<usize>,
    // S10b (0.2.2)
    /// The written model, kept for the rewrite after the library-jar build.
    libjars_model: Option<ProjectModel>,
    // S11
    sync_diags: Vec<BuildDiag>,
}

impl SyncJob {
    /// A job in `mode` sharing `session`; `model_writer` is the S10 implementation (WP11c).
    pub(crate) fn new(mode: Mode, session: SessionRef, model_writer: Option<ModelWriter>) -> Self {
        Self {
            mode,
            session,
            model_writer,
            phase: Phase::View,
            run: None,
            log: Vec::new(),
            degraded: Vec::new(),
            view: ViewData::default(),
            prefix: String::new(),
            patterns: Vec::new(),
            origins: Vec::new(),
            unsupported: None,
            route: None,
            eff: EffectiveOptions::default(),
            jvm_model: false,
            cmd_line: Vec::new(),
            probe_key: 0,
            aspect_key: 0,
            query_key: 0,
            query_labels: None,
            query_index: None,
            root_names: None,
            transitive: Vec::new(),
            transitive_maps: Vec::new(),
            direct: Vec::new(),
            show_queue: Vec::new(),
            show_current: Vec::new(),
            show_retries: 0,
            show_results: Vec::new(),
            mapping: RepoMapping::main_only(""),
            nonlocal: BTreeSet::new(),
            aspect: None,
            roots: Vec::new(),
            build_status: None,
            bep_too_large: false,
            files: Vec::new(),
            resolver: None,
            next_file: 0,
            summaries: Vec::new(),
            unreadable: 0,
            denied: false,
            invalid: 0,
            prev_reader: None,
            prev_next: 0,
            prev: None,
            header: None,
            libjars_model: None,
            graph: None,
            imported: BTreeSet::new(),
            s8a_requested: Vec::new(),
            reread: false,
            build_files: None,
            aspect_index: None,
            parked_index: None,
            park_threshold: usize::MAX,
            reads: Vec::new(),
            next_read: 0,
            packages: BTreeMap::new(),
            model: ProjectModel::default(),
            built: false,
            failures: BuildFailures::default(),
            outcome: Outcome::Complete,
            snapshot: None,
            writer: None,
            commit: None,
            onboarding: None,
            sync_diags: Vec::new(),
        }
    }

    fn build_flag(&self, cx: &JobCx<'_>) -> bool {
        let b = match &self.mode {
            Mode::Full { build } | Mode::IfNeeded { build } | Mode::Partial { build, .. } => *build,
            Mode::Quick => false,
        };
        b || cx.settings.build_on_sync
    }

    /// `ModelOptions::built`: every target of the committed snapshot was built by a "Build and Sync" (class jars
    /// exist, §4.2.6). A partial "Build and Sync" only counts when the snapshot it is merged into was built too.
    fn model_built(&self, cx: &JobCx<'_>) -> bool {
        self.build_flag(cx) && self.header.as_ref().is_none_or(|h| matches!(h.scope, SyncScope::Full { build: true }))
    }

    fn is_full(&self) -> bool {
        matches!(self.mode, Mode::Full { .. } | Mode::IfNeeded { .. })
    }

    fn info<'b>(&self, cx: &'b JobCx<'_>) -> Option<&'b BazelInfo> {
        cx.state.info.as_ref()
    }

    fn release(&self, cx: &JobCx<'_>) -> Option<BazelVersion> {
        cx.state.info.as_ref().and_then(|i| i.release.clone())
    }

    fn note(&mut self, msg: impl Into<String>) {
        self.log.push(msg.into());
    }

    fn flush_log(&mut self, cx: &mut JobCx<'_>) {
        for l in self.log.drain(..) {
            cx.output(CHANNEL_BAZEL, &format!("[gleisdreieck] {l}\n"));
        }
    }

    fn common(&self) -> Common {
        let v = self.view.view();
        Common {
            tool_tag: TOOL_TAG.to_string(),
            color: false,
            build_flags: v.build_flags.clone(),
            sync_flags: v.sync_flags.clone(),
            debug_flags: v.debug_flags.clone(),
            user_flags: Vec::new(),
        }
    }

    /// Starts a Bazel run for the current phase.
    fn start(&mut self, mut run: BazelRun, label: &str, acc: Run) -> Step {
        run.label = label.to_string();
        self.run = Some(acc);
        Step::Run(run)
    }

    fn data_run(inv: &Invocation, lossless: Option<u32>) -> BazelRun {
        let mut r = BazelRun::new(inv.argv(), inv.cmd());
        r.lossless = lossless;
        r.stdout_to_channel = false;
        r
    }

    /// `r` with a time limit of `secs` ([`timeouts`]).
    fn timed(mut r: BazelRun, secs: u64) -> BazelRun {
        r.timeout_ms = Some(secs.saturating_mul(1000));
        r
    }

    /// A metadata command timed out and the sync continues with its fallback: log line, status, final tooltip.
    fn timed_out(&mut self, cx: &mut JobCx<'_>, secs: u64, what: &str, without: &str) {
        let msg = format!("{what}: timed out after {secs} s; continuing without {without}");
        cx.status(
            &format!("Bazel: {msg}"),
            "The Bazel command did not finish in time and was stopped; the sync continues with less information. The \
             Bazel server may still finish the stopped command before it runs the next one.",
        );
        self.note(msg.clone());
        self.degraded.push(msg);
    }

    // ---- endings -----------------------------------------------------------------------------------------------

    fn publish_diags(&mut self, cx: &mut JobCx<'_>) {
        let diags = std::mem::take(&mut self.sync_diags);
        let root = cx.root.to_string();
        cx.emit(Effect::Diagnostics { root, set: DiagSet::Sync, files: diags::group(diags), replace: true });
    }

    /// Puts a parked query index back (every ending: failure, cancel, close).
    fn unpark(&mut self, cx: &mut JobCx<'_>) {
        if let Some(json) = self.parked_index.take() {
            match crate::persist::index_from_json(&json) {
                Ok(mut i) => {
                    drop(json);
                    i.finish();
                    cx.state.index = i;
                }
                Err(e) => self.note(format!("cannot restore the parked query index: {e}")),
            }
        }
    }

    /// Starts over as a full sync (same `build` flag): a partial sync cannot be merged into the previous result
    /// (query-only or unreadable). The log so far is kept.
    fn restart_full(&mut self, why: &str) -> Step {
        let build = match &self.mode {
            Mode::Full { build } | Mode::IfNeeded { build } | Mode::Partial { build, .. } => *build,
            Mode::Quick => false,
        };
        let log = std::mem::take(&mut self.log);
        let threshold = self.park_threshold;
        *self = SyncJob::new(Mode::Full { build }, self.session.clone(), self.model_writer);
        self.log = log;
        self.park_threshold = threshold;
        self.note(format!("{why}: running a full sync instead"));
        Step::Continue
    }

    fn done(&mut self, cx: &mut JobCx<'_>, ok: bool, status: Option<(String, String)>) -> Step {
        self.unpark(cx);
        self.flush_log(cx);
        self.publish_diags(cx);
        self.session.borrow_mut().in_build_window = false;
        Step::Done(JobEnd { ok, status })
    }

    /// Ends with "sync failed" (previous snapshot kept) and an error notification.
    fn fail(&mut self, cx: &mut JobCx<'_>, title: &str, body: &str, actions: Vec<UiAction>) -> Step {
        let short: String = body.lines().next().unwrap_or(body).chars().take(300).collect();
        cx.state.status = SyncStatus::Failed(short);
        cx.notify(Level::Error, title, body, actions);
        self.done(cx, false, None)
    }

    /// Outcome `TooLarge` (§7.1): an in-IDE guard tripped. Nothing is committed (the previous snapshot and index files
    /// stay), the marker goes to the project state and the meta (no automatic sync at the next open), queued quick and
    /// full syncs are dropped (they would hit the same wall), status "Bazel: repository too large for in-IDE mode".
    fn too_large(&mut self, cx: &mut JobCx<'_>, t: TooLarge) -> Step {
        self.note(format!("sync stopped: {t}"));
        // A full sync right after must not skip S4 on the strength of this query (§4.2.2).
        self.session.borrow_mut().last_query = None;
        cx.state.too_large = Some(t);
        cx.state.status = SyncStatus::Failed(t.reason());
        cx.meta.too_large = Some(t);
        if let Err(e) = cx.save_meta() {
            self.note(format!("cannot save meta: {e}"));
        }
        cx.drop_queued_syncs();
        cx.notify_once(
            "too-large",
            Level::Warning,
            TooLarge::TITLE,
            &t.body(),
            vec![UiAction::new("Open project view", "open-project-view"), UiAction::new("Show log", "show-log")],
        );
        self.done(cx, false, None)
    }

    /// A quick or full sync passed the in-IDE guards: forget a `TooLarge` marker (state and meta). A partial sync
    /// covers only its own patterns and proves nothing about the project view, so it keeps the marker.
    fn guards_passed(&mut self, cx: &mut JobCx<'_>) {
        if matches!(self.mode, Mode::Partial { .. }) {
            return;
        }
        cx.state.too_large = None;
        if cx.meta.too_large.take().is_some()
            && let Err(e) = cx.save_meta()
        {
            self.note(format!("cannot save meta: {e}"));
        }
    }

    fn cancelled(&mut self, cx: &mut JobCx<'_>) -> Step {
        let tip = "The sync was cancelled; the previous sync is kept.".to_string();
        self.done(cx, false, Some(("Bazel: cancelled".into(), tip)))
    }

    // ---- S1 ----------------------------------------------------------------------------------------------------

    fn s1_view(&mut self, cx: &mut JobCx<'_>) -> Step {
        let (v, log) = view::load(cx);
        self.log.extend(log);
        self.sync_diags.extend(view::problem_diags(cx.root, &v));
        if let Some(b) = v.view().bazel_binary.clone() {
            cx.notify_once(
                "bazel-binary",
                Level::Info,
                "bazel_binary is not used",
                &format!(
                    "The project view sets bazel_binary: {b}. The plugin runs the granted 'bazel' or 'bazelisk' \
                     program instead (setting bazelProgram)."
                ),
                vec![UiAction::new("Open settings", "open-settings")],
            );
        }
        cx.state.view = Some(v.loaded.clone());
        self.view = v;
        self.phase = Phase::Info;
        Step::Continue
    }

    // ---- S2 ----------------------------------------------------------------------------------------------------

    fn s2_info(&mut self, cx: &mut JobCx<'_>) -> Step {
        // Quick and partial syncs reuse the session's `bazel info` (§4.2.1, §4.2.4); a full sync resolves it again (HG
        // `ProjectSyncTask.executeSyncPipeline`: `.bazelversion` or output-base changes) unless it is a few seconds old
        // (the quick sync of the same open).
        let now = cx.now();
        let stale = self.session.borrow().info_at_ms.is_none_or(|at| now.saturating_sub(at) >= QUERY_FRESH_MS);
        let fresh_needed =
            matches!(self.mode, Mode::IfNeeded { .. }) || cx.state.info.is_none() || (self.is_full() && stale);
        if !fresh_needed {
            return self.after_info(cx);
        }
        let inv = cli::info();
        let mut r = BazelRun::new(inv.argv(), Cmd::Info);
        r.stdout_to_channel = false;
        self.start(Self::timed(r, timeouts::INFO_S), "reading bazel info", Run::default())
    }

    fn info_done(&mut self, cx: &mut JobCx<'_>, run: Run) -> Step {
        let status = run.status();
        if run.timed_out() {
            let body = format!(
                "bazel info did not finish within {} s and was stopped. Check that Bazel can start in this workspace \
                 (e.g. `bazel info` in a terminal) and sync again.",
                timeouts::INFO_S
            );
            self.note(format!("bazel info timed out after {} s", timeouts::INFO_S));
            return self.fail(cx, "Bazel sync failed", &body, vec![UiAction::new("Show log", "show-log")]);
        }
        if status == BazelStatus::Killed {
            return self.cancelled(cx);
        }
        let parsed =
            if usable(status) { cli::parse_info(&run.stdout).map_err(|e| e.to_string()) } else { Err(String::new()) };
        match parsed {
            Ok(info) => {
                self.session.borrow_mut().info_at_ms = Some(cx.now());
                cx.state.workspace_root = Some(info.workspace.clone());
                cx.state.info = Some(info);
                self.after_info(cx)
            }
            Err(e) => {
                let first = run.first_error().unwrap_or(e);
                let stderr = run.stderr_tail.to_lowercase();
                if stderr.contains("only supported from within a workspace") || stderr.contains("within a workspace") {
                    return self.fail(
                        cx,
                        "Not a Bazel workspace",
                        "Open the Bazel workspace directory (the one containing MODULE.bazel) as the project.",
                        Vec::new(),
                    );
                }
                let body = if first.is_empty() {
                    format!("bazel info failed ({}).", run.exit_text())
                } else {
                    format!("bazel info failed: {first}")
                };
                self.fail(cx, "Bazel sync failed", &body, vec![UiAction::new("Show log", "show-log")])
            }
        }
    }

    fn after_info(&mut self, cx: &mut JobCx<'_>) -> Step {
        let Some(info) = cx.state.info.clone() else {
            return self.fail(cx, "Bazel sync failed", "bazel info is not available.", Vec::new());
        };
        // D11: one warning per project and version.
        if let Some(v) = &info.release
            && let Some(msg) = cli::unsupported_version_message(v)
        {
            let key = format!("unsupported-bazel-{v}");
            if !cx.meta.onboarding.get(&key).copied().unwrap_or(false) {
                cx.notify(Level::Warning, &format!("Bazel {v} is not supported"), &msg, Vec::new());
                cx.meta.onboarding.insert(key, true);
                if let Err(e) = cx.save_meta() {
                    self.note(format!("cannot save meta: {e}"));
                }
            }
            self.unsupported = Some(v.to_string());
        }
        match view::package_prefix(&info.workspace, cx.root) {
            Placement::Prefix(p) => self.prefix = p,
            Placement::WorkspaceBelowRoot => {
                return self.fail(
                    cx,
                    "Not a Bazel workspace",
                    "Open the Bazel workspace directory (the one containing MODULE.bazel) as the project.",
                    Vec::new(),
                );
            }
            Placement::Elsewhere => {
                let body =
                    format!("The project root {} is not inside the Bazel workspace {}.", cx.root, info.workspace);
                return self.fail(cx, "Bazel sync failed", &body, Vec::new());
            }
        }
        if !self.prefix.is_empty() {
            self.note(format!("project root is below the workspace root: package prefix //{}", self.prefix));
        }
        if let Mode::IfNeeded { build } = self.mode {
            let release = info.release.as_ref().map(ToString::to_string);
            let same = cx.meta.execution_root.as_deref() == Some(info.execution_root.as_str())
                && cx.meta.bazel_release == release;
            if same {
                self.note("bazel info unchanged since the last complete sync: no sync needed");
                return self.done(cx, true, None);
            }
            self.note("execution root or Bazel release changed since the last sync: full sync");
            self.mode = Mode::Full { build };
        }
        if !matches!(self.mode, Mode::Quick) {
            if self.prefix.is_empty() {
                if let Ok(text) = cx.io.read_project_file(cx.root, ".bazelignore")
                    && view::bazelignore_lists_aspect(&text, &self.prefix)
                {
                    let path = paths::join(cx.root, ".bazelignore");
                    let msg = ".bazelbsp must not be listed in .bazelignore";
                    self.sync_diags.push(view::diag(&path, 1, None, Severity::Error, msg));
                    return self.fail(
                        cx,
                        "Bazel sync failed",
                        ".bazelignore lists .bazelbsp: Bazel cannot load the aspect from an ignored directory. Remove \
                         the entry and sync again.",
                        vec![UiAction::new("Show log", "show-log")],
                    );
                }
            } else {
                self.note(".bazelignore lies above the project root and cannot be read: not checked");
            }
        }
        // Patterns.
        match &self.mode {
            Mode::Partial { patterns, .. } => {
                self.patterns = patterns.iter().filter_map(|p| gd_label::patterns::parse_pattern(p).ok()).collect();
            }
            _ => {
                let answers = view::build_file_answers(cx, self.view.view());
                let derived = view::patterns(self.view.view(), &self.prefix, &answers).and_then(|p| {
                    if p.iter().any(|t| !t.exclude) {
                        Ok(p)
                    } else {
                        Err("no `targets:` or derived `directories:` to sync".to_string())
                    }
                });
                match derived {
                    Ok(p) => self.patterns = p,
                    Err(e) => {
                        let d = view::file_diag(cx.root, &self.view, Severity::Error, &e);
                        self.sync_diags.push(d);
                        return self.fail(
                            cx,
                            "Bazel sync failed",
                            &format!("The project view selects no targets: {e}"),
                            vec![UiAction::new("Open project view", "open-project-view")],
                        );
                    }
                }
            }
        }
        self.origins = view::origins(self.view.view(), &self.prefix);
        if matches!(self.mode, Mode::Quick) {
            self.phase = Phase::Query;
            return Step::Continue;
        }
        self.aspect_key = self.aspect_key(cx, &info);
        if matches!(self.mode, Mode::Partial { .. })
            && self.session.borrow().aspect.as_ref().is_some_and(|c| c.key != self.aspect_key)
        {
            self.note(
                "MODULE.bazel, WORKSPACE, the Bazel version or the project view's aspect settings changed since the \
                 last full sync: repositories and rule sets are resolved again",
            );
        }
        self.route = self.choose_route(cx, &info);
        // A query-only snapshot has no aspect results: a partial result merged into it would only cover the partial
        // patterns (and keep the QueryOnly outcome), so the first aspect-capable sync after it is a full one.
        if matches!(self.mode, Mode::Partial { .. })
            && self.route.is_none()
            && cx.meta.claims_snapshot()
            && cx.meta.outcome == Some(Outcome::QueryOnly)
        {
            return self.restart_full("the previous sync was query-only");
        }
        match &self.route {
            None => {
                self.note(format!("info source: output base ({})", info.output_base));
                self.phase = Phase::Probe;
            }
            Some(q) => {
                self.note(q.tooltip());
                self.phase = if self.is_full() { Phase::Gazelle } else { Phase::Query };
            }
        }
        Step::Continue
    }

    /// [`CachedAspect::key`]: what S5 and the rule-set detection depend on — the `bazel info` release, paths and
    /// semantics, the MODULE/WORKSPACE files and `.bazelversion` (read at the workspace root), and the project view's
    /// aspect settings. A partial sync re-runs S5 when it differs from the cached one (§4.2.4).
    fn aspect_key(&self, cx: &mut JobCx<'_>, info: &BazelInfo) -> u64 {
        let v = self.view.view();
        let mut text = format!(
            "{:?}\u{0}{}\u{0}{}\u{0}{:?}\u{0}{}\u{0}{:?}\u{0}{:?}\u{0}{}",
            info.release,
            info.workspace,
            info.output_base,
            info.semantics,
            self.prefix,
            v.enabled_rules,
            v.aspects_attrs,
            v.drop_no_ide
        );
        for f in ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod", ".bazelversion"] {
            let content = if self.prefix.is_empty() {
                cx.io.read_project_file(cx.root, f)
            } else {
                cx.io.read_external(&paths::join(&info.workspace, f))
            };
            text.push_str(&format!("\u{0}{f}\u{1}"));
            if let Ok(c) = content {
                text.push_str(&c);
            }
        }
        gd_core::fnv1a64(text.as_bytes())
    }

    /// The session's S5/S6 results for a partial sync, when they were computed from the same inputs.
    fn cached_aspect(&self) -> Option<CachedAspect> {
        if !matches!(self.mode, Mode::Partial { .. }) {
            return None;
        }
        self.session.borrow().aspect.as_ref().filter(|c| c.key == self.aspect_key).cloned()
    }

    /// §4.2.3 info-source selection (+ S0 `project.write`), with the one-per-project grant notifications.
    fn choose_route(&self, cx: &mut JobCx<'_>, info: &BazelInfo) -> Option<QueryOnly> {
        if !cx.io.has_capability("project.write") {
            cx.notify_once(
                "grant-project-write",
                Level::Warning,
                "Full Bazel sync needs write access",
                "Full sync writes the IntelliJ aspect into .bazelbsp/ and the language-server files (.classpath, \
                 workspace.json, pyrightconfig.json) — grant 'project.write'. Until then the sync is query-only and \
                 Java, Kotlin and Python navigation work only within open files.",
                vec![UiAction::new("Grant access", "open-permissions")],
            );
            return Some(QueryOnly::NoWrite);
        }
        if cx.settings.info_source == "query" {
            return Some(QueryOnly::Setting);
        }
        match cx.io.stat_external(&info.output_base) {
            Ok(_) => None,
            Err(_) => {
                let ob = &info.output_base;
                let (body, actions) = match output_base_grant(ob) {
                    Some(g) => (
                        format!(
                            "Your Bazel output base ({ob}) is under '{}'. Grant it (Settings › Plugins › Bazel \
                             (gleisdreieck) › Permissions) so the plugin can read the aspect's results. Until then the \
                             sync is query-only: targets only, no .classpath, workspace.json or pyrightconfig.json, so \
                             Java, Kotlin and Python navigation work only within open files.",
                            g.trim_start_matches("fs.read:")
                        ),
                        vec![UiAction::new("Grant access", "open-permissions")],
                    ),
                    None => (
                        format!(
                            "Your Bazel output base ({ob}) is outside the directories this plugin may read (~/.cache/bazel \
                             and /private/var/tmp; set by --output_user_root or --output_base). Install \
                             gleisdreieck-daemon, which reads it directly. Until then the sync is query-only: targets \
                             only, no language-server files."
                        ),
                        vec![UiAction::new("How to install the daemon", "daemon-install-help")],
                    ),
                };
                cx.notify_once(
                    "grant-output-base",
                    Level::Warning,
                    "Bazel sync cannot read the output base",
                    &body,
                    actions,
                );
                Some(QueryOnly::NoRead(info.output_base.clone()))
            }
        }
    }

    // ---- S2b ---------------------------------------------------------------------------------------------------

    fn s2b_probe(&mut self, cx: &mut JobCx<'_>) -> Step {
        let rc = if self.prefix.is_empty() {
            cx.io.read_project_file(cx.root, ".bazelrc").unwrap_or_default()
        } else {
            String::new()
        };
        let v = self.view.view();
        let key_text = format!("{rc}\u{0}{}\u{0}{}", v.sync_flags.join("\u{1}"), v.build_flags.join("\u{1}"));
        self.probe_key = gd_core::fnv1a64(key_text.as_bytes());
        let cached = self.session.borrow().probe.clone();
        if let Some((k, eff, cmd_line)) = cached
            && k == self.probe_key
        {
            self.eff = eff;
            self.cmd_line = cmd_line;
            self.phase = Phase::Gazelle;
            return Step::Continue;
        }
        let name = names::probe_bep(cx.h);
        let abs = match cx.data_path(&name) {
            Ok(a) => a,
            Err(e) => {
                self.note(format!("options probe skipped (no data dir: {e})"));
                self.phase = Phase::Gazelle;
                return Step::Continue;
            }
        };
        let inv = cli::options_probe(&self.common(), &abs);
        let mut r = BazelRun::new(inv.argv(), Cmd::Build);
        r.bep = Some(name);
        let r = Self::timed(r, timeouts::OPTIONS_PROBE_S);
        self.start(r, "checking options", Run::with(RunCfg { bep: true, ..RunCfg::default() }))
    }

    fn probe_done(&mut self, cx: &mut JobCx<'_>, run: Run) -> Step {
        if run.timed_out() {
            self.timed_out(
                cx,
                timeouts::OPTIONS_PROBE_S,
                "checking options",
                "the effective --build_tag_filters/--remote_download_outputs",
            );
            self.phase = Phase::Gazelle;
            return Step::Continue;
        }
        if run.status() == BazelStatus::Killed {
            return self.cancelled(cx);
        }
        let cmd_line = run.bep.as_ref().and_then(|b| b.model.cmd_line().map(<[String]>::to_vec));
        match cmd_line {
            Some(cl) if usable(run.status()) => {
                self.eff = cli::parse_effective_options(&cl);
                self.cmd_line = cl.clone();
                self.note(format!(
                    "effective options: build_tag_filters={}, remote_download_outputs={}",
                    self.eff.build_tag_filters.as_deref().unwrap_or("(unset)"),
                    self.eff.remote_download_outputs.as_deref().unwrap_or("(unset)")
                ));
                self.session.borrow_mut().probe = Some((self.probe_key, self.eff.clone(), self.cmd_line.clone()));
            }
            _ => self.note(format!(
                "options probe failed ({}): effective --build_tag_filters/--remote_download_outputs unknown; a \
                 .bazelrc --build_tag_filters is overridden by the sync",
                run.exit_text()
            )),
        }
        self.phase = Phase::Gazelle;
        Step::Continue
    }

    // ---- S3 ----------------------------------------------------------------------------------------------------

    fn s3_gazelle(&mut self, _cx: &mut JobCx<'_>) -> Step {
        if !self.is_full() {
            self.phase = if self.route.is_some() { Phase::Query } else { self.after_query_phase() };
            return Step::Continue;
        }
        self.session.borrow_mut().in_build_window = true;
        let Some(label) = self.view.view().gazelle_target.clone().filter(|l| !l.trim().is_empty()) else {
            self.phase = Phase::Query;
            return Step::Continue;
        };
        let inv = cli::run_label(&self.common(), label.trim(), &[]);
        let r = BazelRun::new(inv.argv(), Cmd::Run);
        self.start(r, "running gazelle", Run::default())
    }

    fn gazelle_done(&mut self, cx: &mut JobCx<'_>, run: Run) -> Step {
        if run.status() == BazelStatus::Killed {
            return self.cancelled(cx);
        }
        if !usable(run.status()) {
            let label = self.view.view().gazelle_target.clone().unwrap_or_default();
            cx.notify(
                Level::Warning,
                "Gazelle failed",
                &format!("{label} failed ({}); the sync continues.", run.exit_text()),
                vec![UiAction::new("Show log", "show-log")],
            );
        }
        self.phase = Phase::Query;
        Step::Continue
    }

    // ---- S4 ----------------------------------------------------------------------------------------------------

    fn after_query_phase(&self) -> Phase {
        if matches!(self.mode, Mode::Partial { .. }) && self.route.is_none() {
            let cached = self.session.borrow().aspect.as_ref().is_some_and(|c| c.key == self.aspect_key);
            if cached { Phase::Aspect } else { Phase::DumpRoot }
        } else {
            Phase::DumpRoot
        }
    }

    fn s4_query(&mut self, cx: &mut JobCx<'_>) -> Step {
        if matches!(self.mode, Mode::Partial { .. }) && self.route.is_none() {
            self.phase = self.after_query_phase();
            return Step::Continue;
        }
        let expr = match gd_label::patterns::query_expression(&self.patterns) {
            Ok(e) => e,
            Err(e) => {
                return self.fail(
                    cx,
                    "Bazel sync failed",
                    &format!("No target pattern to query: {e:?}"),
                    vec![UiAction::new("Open project view", "open-project-view")],
                );
            }
        };
        let allow_manual = self.view.view().allow_manual_targets_sync;
        let full = cli::quick_sync_expression(&expr, &self.prefix, allow_manual);
        self.query_key = gd_core::fnv1a64(full.as_bytes());
        // §4.2.2 S4: skipped after a quick sync of the same expression less than 60 s ago (never after a partial
        // sync's query, which is not recorded).
        if self.is_full() {
            let now = cx.now();
            let mut s = self.session.borrow_mut();
            if let Some(lq) = s.last_query.as_mut()
                && lq.key == self.query_key
                && now.saturating_sub(lq.at_ms) < QUERY_FRESH_MS
            {
                self.query_labels = lq.labels.take();
                let secs = now.saturating_sub(lq.at_ms) / 1000;
                drop(s);
                self.note(format!("quick sync ran {secs} s ago: S4 skipped"));
                return self.after_query(cx);
            }
        }
        let name = names::query(cx.h);
        let abs = match cx.data_path(&name) {
            Ok(a) => a,
            Err(e) => return self.fail(cx, "Bazel sync failed", &format!("No plugin data directory: {e}"), Vec::new()),
        };
        let inv = cli::quick_sync_query(&abs);
        let mut r = Self::data_run(&inv, Some(cx.limits.query_max_bytes));
        r.files.push((name, full));
        let ws = self.info(cx).map(|i| i.workspace.clone()).unwrap_or_else(|| cx.root.to_string());
        self.start(r, "querying targets", Run::with(RunCfg { query_ws: Some(ws), ..RunCfg::default() }))
    }

    fn query_done(&mut self, cx: &mut JobCx<'_>, mut run: Run) -> Step {
        if let Some(t) = run.too_large {
            return self.too_large(cx, t);
        }
        let status = run.status();
        if status == BazelStatus::Killed {
            return self.cancelled(cx);
        }
        if run.expected_skip {
            self.note(format!(
                "expected: //{}.bazelbsp/... does not exist yet (the aspect is written by the full sync)",
                self.prefix
            ));
        }
        for (subject, msg) in &run.pattern_errors {
            let text = format!("{msg} (fix this project-view entry)");
            let os = view::origins_for(&self.origins, subject);
            if os.is_empty() {
                self.sync_diags.push(view::file_diag(cx.root, &self.view, Severity::Warning, &text));
            }
            for o in os {
                self.sync_diags.push(view::entry_diag(cx.root, &self.view, o, Severity::Warning, &text));
            }
        }
        if usable(status) {
            let acc = run.query.take().unwrap_or_default();
            if acc.invalid > 0 {
                self.note(format!("{} query output lines could not be parsed", acc.invalid));
            }
            let q = acc.finish();
            // Guard (§7.1) on the final count too: `on_output` counts complete lines only, so a last target whose
            // line has no trailing newline is only parsed here.
            if let Some(t) = cx.limits.check_targets(q.targets.len()) {
                return self.too_large(cx, t);
            }
            let n = q.targets.len();
            let complete = status == BazelStatus::Success
                || (status == BazelStatus::QueryPartial && run.errors.is_empty() && run.pattern_errors.is_empty());
            let labels: Option<BTreeSet<u64>> =
                complete.then(|| q.targets.iter().map(|t| label_hash(&t.label)).collect());
            // Only queries of the project view's patterns count as "a quick sync ran" for S4 (§4.2.2); a partial
            // sync's query (query-only route) covers only its own patterns.
            if !matches!(self.mode, Mode::Partial { .. }) {
                let lq = LastQuery { at_ms: cx.now(), key: self.query_key, labels: labels.clone() };
                self.session.borrow_mut().last_query = Some(lq);
            }
            self.query_labels = labels;
            self.note(format!("quick sync: {n} targets"));
            // Merging and persisting are sliced over the next ticks (merge, index JSON, run configurations).
            self.query_index = Some(q);
            self.phase = Phase::QuickMerge;
            return Step::Yield;
        } else {
            let first = run.first_error().unwrap_or_else(|| run.exit_text());
            let hard_stop = matches!(self.mode, Mode::Quick) || self.route.is_some();
            if hard_stop {
                let mut body = format!("bazel query failed: {first}");
                if status == BazelStatus::BadCommandLine
                    && let Some(v) = &self.unsupported
                {
                    body = format!("Bazel {v} is not supported. {body}");
                }
                return self.fail(
                    cx,
                    "Bazel sync failed",
                    &body,
                    vec![
                        UiAction::new("Show log", "show-log"),
                        UiAction::new("Open project view", "open-project-view"),
                    ],
                );
            }
            self.note(format!("quick-sync query failed ({first}); continuing with the aspect build"));
        }
        self.after_query(cx)
    }

    /// §4.2.1 step 4: the query index merged into the current one (aspect entries keep fields the query lacks).
    fn quick_merge(&mut self, cx: &mut JobCx<'_>) -> Step {
        // Guard (§7.1): a query index whose JSON alone is over the limit is dropped before it replaces anything.
        if let Some(t) = self.query_index.as_ref().and_then(|q| cx.limits.check_index_json(q)) {
            self.query_index = None;
            self.query_labels = None;
            return self.too_large(cx, t);
        }
        if let Some(q) = self.query_index.take() {
            let mut idx = std::mem::take(&mut cx.state.index);
            idx.merge(q);
            cx.state.index = idx;
        }
        self.phase = Phase::QuickIndex;
        Step::Yield
    }

    /// §4.2.1 step 4: `index-<h>.json`.
    fn quick_index(&mut self, cx: &mut JobCx<'_>) -> Step {
        // Guard (§7.1): the merged index is not persisted when its JSON is over the limit.
        if let Some(t) = cx.limits.check_index_json(&cx.state.index) {
            return self.too_large(cx, t);
        }
        self.guards_passed(cx);
        commit::persist_index(cx, &mut self.log);
        self.phase = Phase::QuickRunConfigs;
        Step::Yield
    }

    /// §4.2.1 step 4: `runconfigs-<h>.json` and the `IndexChanged` / `RunConfigsChanged` effects.
    fn quick_runconfigs(&mut self, cx: &mut JobCx<'_>) -> Step {
        commit::persist_runconfigs(cx, &mut self.log);
        self.after_query(cx)
    }

    fn after_query(&mut self, cx: &mut JobCx<'_>) -> Step {
        match (&self.mode, &self.route) {
            (Mode::Quick, _) => self.done(cx, true, None),
            (Mode::Partial { .. }, Some(q)) => {
                let tip = q.tooltip();
                self.done(cx, true, Some(("Bazel: synced (query only)".into(), tip)))
            }
            (_, Some(_)) => {
                self.phase = Phase::QueryOnlySnapshot;
                Step::Continue
            }
            (_, None) => {
                self.phase = self.after_query_phase();
                Step::Continue
            }
        }
    }

    // ---- S5 ----------------------------------------------------------------------------------------------------

    fn bzlmod(&self, cx: &JobCx<'_>) -> bool {
        cx.state.info.as_ref().is_some_and(|i| i.semantics.bzlmod(i.release.as_ref()))
    }

    fn s5_dump_root(&mut self, cx: &mut JobCx<'_>) -> Step {
        if !self.bzlmod(cx) {
            self.phase = Phase::WorkspaceExternal;
            return Step::Continue;
        }
        let inv = cli::mod_dump_repo_mapping(&[""]);
        let r = Self::timed(Self::data_run(&inv, Some(cx.limits.data_max_bytes)), timeouts::MOD_DUMP_REPO_MAPPING_S);
        self.start(r, "resolving repositories", Run::default())
    }

    fn dump_root_done(&mut self, cx: &mut JobCx<'_>, run: Run) -> Step {
        if run.timed_out() {
            let what = "resolving repositories (mod dump_repo_mapping)";
            self.timed_out(cx, timeouts::MOD_DUMP_REPO_MAPPING_S, what, "the repository mapping");
            self.phase = Phase::ModuleFile;
            return Step::Continue;
        }
        if run.status() == BazelStatus::Killed {
            return self.cancelled(cx);
        }
        let parsed = if usable(run.status()) {
            gd_bazel_cli::mod_out::parse_dump_repo_mapping(&run.stdout, 1).map_err(|e| e.to_string())
        } else {
            Err(run.first_error().unwrap_or_else(|| run.exit_text()))
        };
        match parsed.map(|v| v.into_iter().next().unwrap_or_default()) {
            Ok(root) => {
                self.transitive = repos::transitive_repos(&root);
                self.root_names = Some(root);
            }
            Err(e) => self.note(format!("mod dump_repo_mapping failed ({e}): repository mapping disabled")),
        }
        self.phase = if self.transitive.is_empty() { Phase::ModuleFile } else { Phase::DumpTransitive };
        Step::Continue
    }

    fn s5_dump_transitive(&mut self, cx: &mut JobCx<'_>) -> Step {
        let refs: Vec<&str> = self.transitive.iter().map(String::as_str).collect();
        let inv = cli::mod_dump_repo_mapping(&refs);
        let r = Self::timed(Self::data_run(&inv, Some(cx.limits.data_max_bytes)), timeouts::MOD_DUMP_REPO_MAPPING_S);
        self.start(r, "resolving repositories", Run::default())
    }

    fn dump_transitive_done(&mut self, cx: &mut JobCx<'_>, run: Run) -> Step {
        if run.timed_out() {
            let what = "resolving repositories (mod dump_repo_mapping of the rule sets)";
            self.timed_out(cx, timeouts::MOD_DUMP_REPO_MAPPING_S, what, "the rule sets' repository mappings");
            self.phase = Phase::ModuleFile;
            return Step::Continue;
        }
        if run.status() == BazelStatus::Killed {
            return self.cancelled(cx);
        }
        match gd_bazel_cli::mod_out::parse_dump_repo_mapping(&run.stdout, self.transitive.len()) {
            Ok(maps) if usable(run.status()) => self.transitive_maps = maps,
            Ok(_) | Err(_) => self.note(format!("mod dump_repo_mapping of {:?} failed", self.transitive)),
        }
        self.phase = Phase::ModuleFile;
        Step::Continue
    }

    /// The root module's direct dependencies from `MODULE.bazel` (+ its includes) without Bazel; `mod graph` only when
    /// the file cannot be used (it resolves the full module graph and may wait for a registry indefinitely).
    fn s5_module_file(&mut self, cx: &mut JobCx<'_>) -> Step {
        let workspace = cx.state.info.as_ref().map(|i| i.workspace.clone()).unwrap_or_default();
        let parsed = {
            let prefix_empty = self.prefix.is_empty();
            let root = cx.root.to_string();
            let io = &mut *cx.io;
            gd_sync::module_file::parse_root_module(&mut |rel: &str| {
                let r = if prefix_empty {
                    io.read_project_file(&root, rel)
                } else {
                    io.read_external(&paths::join(&workspace, rel))
                };
                match r {
                    Ok(t) => Ok(Some(t)),
                    Err(IoError::NotFound(_)) => Ok(None),
                    Err(e) => Err(e.to_string()),
                }
            })
        };
        match parsed {
            Ok(m) => {
                self.direct = m.direct_deps();
                self.note(format!(
                    "{}: {} direct module dependencies (mod graph not needed)",
                    m.files.join(", "),
                    self.direct.len()
                ));
                self.queue_rule_set_repos(cx);
                Step::Continue
            }
            Err(e) => {
                self.note(format!(
                    "the module dependencies cannot be read from MODULE.bazel ({e}): asking `bazel mod graph` (at most \
                     {} s)",
                    timeouts::MOD_GRAPH_S
                ));
                self.phase = Phase::ModGraph;
                Step::Continue
            }
        }
    }

    fn s5_mod_graph(&mut self, cx: &mut JobCx<'_>) -> Step {
        let inv = cli::mod_graph_json();
        let r = Self::timed(Self::data_run(&inv, Some(cx.limits.data_max_bytes)), timeouts::MOD_GRAPH_S);
        self.start(r, "resolving repositories", Run::default())
    }

    fn mod_graph_done(&mut self, cx: &mut JobCx<'_>, run: Run) -> Step {
        if run.timed_out() {
            self.timed_out(cx, timeouts::MOD_GRAPH_S, "resolving repositories (mod graph)", "the module graph");
            self.direct_from_mapping();
            self.queue_rule_set_repos(cx);
            return Step::Continue;
        }
        if run.status() == BazelStatus::Killed {
            return self.cancelled(cx);
        }
        // Bazel prints the graph even when the command reports errors (HG parses stdout regardless).
        match gd_bazel_cli::mod_out::parse_mod_graph_direct_deps(&run.stdout) {
            Ok((_, deps)) => self.direct = deps,
            Err(e) => {
                self.note(format!("mod graph failed ({}): {e}", run.exit_text()));
                self.direct_from_mapping();
            }
        }
        self.queue_rule_set_repos(cx);
        Step::Continue
    }

    /// Fallback direct dependencies: the module repositories of the root repository mapping.
    fn direct_from_mapping(&mut self) {
        let Some(root) = self.root_names.as_ref() else {
            self.note("no repository mapping either: rule sets are detected from the project view and builtins only");
            return;
        };
        self.direct = gd_sync::module_file::deps_from_repo_mapping(root);
        let names: Vec<&str> = self.direct.iter().map(|d| d.name.as_str()).collect();
        let msg = format!("module dependencies taken from the repository mapping: [{}]", names.join(", "));
        self.note(msg);
    }

    /// Queues the `mod show_repo` batches of the rule-set repositories of [`Self::direct`] and the project view's
    /// target repositories (S5), then goes on with them.
    fn queue_rule_set_repos(&mut self, cx: &JobCx<'_>) {
        let mut names = gd_sync::rulesets::repos_to_show(&self.direct);
        for r in repos::target_repos(self.view.view()) {
            if !names.contains(&r) {
                names.push(r);
            }
        }
        self.queue_show(cx, &names);
        self.phase = Phase::ShowRepo;
    }

    fn show_json(&self, cx: &JobCx<'_>) -> bool {
        self.release(cx).is_some_and(|v| v.major >= 9)
    }

    fn queue_show(&mut self, _cx: &JobCx<'_>, names: &[String]) {
        let mut sorted = names.to_vec();
        sorted.sort();
        sorted.dedup();
        self.show_queue = sorted.chunks(cli::SHOW_REPO_BATCH).map(<[String]>::to_vec).collect();
        self.show_queue.reverse();
    }

    /// One `mod show_repo` batch (S5 and S8a share it); `None` when the queue is empty.
    fn next_show(&mut self, cx: &JobCx<'_>) -> Option<Step> {
        let batch = self.show_queue.pop()?;
        let inv = cli::mod_show_repo(&batch, self.show_json(cx));
        self.show_current = batch;
        let r = Self::timed(Self::data_run(&inv, Some(cx.limits.data_max_bytes)), timeouts::MOD_SHOW_REPO_S);
        Some(self.start(r, "resolving repositories", Run::default()))
    }

    fn show_done(&mut self, cx: &mut JobCx<'_>, run: Run) -> Option<Step> {
        if run.timed_out() {
            // The remaining batches would most likely wait for the same thing.
            let mut skipped = std::mem::take(&mut self.show_current);
            skipped.extend(self.show_queue.drain(..).flatten());
            let without = format!("the definitions of {}", skipped.join(" "));
            self.timed_out(cx, timeouts::MOD_SHOW_REPO_S, "resolving repositories (mod show_repo)", &without);
            return None;
        }
        if run.status() == BazelStatus::Killed {
            return Some(self.cancelled(cx));
        }
        let mut batch = std::mem::take(&mut self.show_current);
        if usable(run.status()) {
            self.show_results.extend(repos::parse_show(&run.stdout, self.show_json(cx)));
        } else if self.show_retries < MAX_SHOW_RETRIES && repos::drop_bad_repo(&mut batch, &run.stderr_tail) {
            self.show_retries += 1;
            if !batch.is_empty() {
                self.show_queue.push(batch);
            }
        } else {
            self.note(format!("mod show_repo failed ({}): {}", run.exit_text(), run.first_error().unwrap_or_default()));
        }
        None
    }

    fn s5_show(&mut self, cx: &mut JobCx<'_>) -> Step {
        if let Some(s) = self.next_show(cx) {
            return s;
        }
        self.phase = Phase::WorkspaceExternal;
        Step::Continue
    }

    fn s5_workspace_external(&mut self, cx: &mut JobCx<'_>) -> Step {
        let ws_enabled = cx.state.info.as_ref().is_some_and(|i| i.semantics.workspace(i.release.as_ref()));
        if ws_enabled && self.view.view().enabled_rules.is_empty() {
            let inv = cli::workspace_external_query();
            let r = Self::timed(Self::data_run(&inv, Some(cx.limits.data_max_bytes)), timeouts::EXTERNAL_QUERY_S);
            return self.start(r, "resolving repositories", Run::default());
        }
        self.finish_mapping(cx)
    }

    fn workspace_external_done(&mut self, cx: &mut JobCx<'_>, run: Run) -> Step {
        if run.timed_out() {
            let what = "resolving repositories (query //external:*)";
            self.timed_out(cx, timeouts::EXTERNAL_QUERY_S, what, "the WORKSPACE rule-set names");
            return self.finish_mapping(cx);
        }
        if run.status() == BazelStatus::Killed {
            return self.cancelled(cx);
        }
        if usable(run.status()) {
            let names = gd_bazel_cli::query_out::workspace_ruleset_names(&run.stdout);
            self.direct.extend(gd_sync::rulesets::workspace_deps(&names));
        } else {
            self.note(format!("query //external:* failed ({})", run.exit_text()));
        }
        self.finish_mapping(cx)
    }

    fn finish_mapping(&mut self, cx: &mut JobCx<'_>) -> Step {
        let Some(info) = cx.state.info.clone() else {
            return self.fail(cx, "Bazel sync failed", "no bazel info", Vec::new());
        };
        self.mapping = match self.root_names.take() {
            Some(root) if self.bzlmod(cx) => {
                let names = repos::merge_name_maps(root, std::mem::take(&mut self.transitive_maps));
                repos::bzlmod_mapping(&info, names, &self.show_results, &mut self.nonlocal)
            }
            _ => repos::workspace_mapping(&info),
        };
        self.phase = Phase::Aspect;
        Step::Continue
    }

    // ---- S6 ----------------------------------------------------------------------------------------------------

    fn s6_aspect(&mut self, cx: &mut JobCx<'_>) -> Step {
        let Some(info) = cx.state.info.clone() else {
            return self.fail(cx, "Bazel sync failed", "no bazel info", Vec::new());
        };
        let cfg = match self.cached_aspect() {
            Some(c) => {
                self.mapping = c.mapping;
                self.nonlocal = c.nonlocal;
                c.cfg
            }
            None => {
                let v = self.view.view();
                let detected = gd_sync::rulesets::detect(
                    &self.mapping,
                    &v.enabled_rules,
                    info.release.as_ref(),
                    &info.semantics,
                    &self.direct,
                    &self.show_results,
                );
                for n in &detected.notes {
                    self.log.push(n.clone());
                    cx.notify_once(&format!("ruleset-note:{n}"), Level::Warning, "Bazel rule set", n, Vec::new());
                }
                AspectConfig {
                    dir: aspect::DIR_NAME.to_string(),
                    package_prefix: self.prefix.clone(),
                    bazel_version: info.release.clone().unwrap_or(cli::FALLBACK_VERSION),
                    os: os_of(&info),
                    bindings: detected.bindings,
                    attr_aspects: v.aspects_attrs.clone(),
                    drop_no_ide: v.drop_no_ide,
                }
            }
        };
        let files = aspect::materialize(&cfg);
        let total = files.len();
        let mut written = 0usize;
        for (path, text) in files {
            let current = cx.io.read_project_file(cx.root, &path).ok();
            if current.as_deref() == Some(text.as_str()) {
                continue;
            }
            if let Err(e) = cx.io.write_project_file(cx.root, &path, &text) {
                let actions = match e {
                    IoError::Denied(_) => vec![UiAction::new("Grant access", "open-permissions")],
                    _ => vec![UiAction::new("Show log", "show-log")],
                };
                return self.fail(
                    cx,
                    "Bazel sync failed",
                    &format!("Cannot write the aspect file {path}: {e}"),
                    actions,
                );
            }
            written += 1;
        }
        let names: Vec<&str> = cfg.bindings.keys().map(|r| r.ia_name()).collect();
        self.note(format!("aspect: {written} of {total} files written; rule sets: [{}]", names.join(", ")));
        self.session.borrow_mut().aspect = Some(CachedAspect {
            cfg: cfg.clone(),
            mapping: self.mapping.clone(),
            nonlocal: self.nonlocal.clone(),
            key: self.aspect_key,
        });
        self.aspect = Some(cfg);
        self.phase = Phase::Build;
        Step::Continue
    }

    // ---- S7 ----------------------------------------------------------------------------------------------------

    fn s7_build(&mut self, cx: &mut JobCx<'_>) -> Step {
        let Some(cfg) = self.aspect.clone() else { return self.fail(cx, "Bazel sync failed", "no aspect", Vec::new()) };
        let Some(info) = cx.state.info.clone() else {
            return self.fail(cx, "Bazel sync failed", "no bazel info", Vec::new());
        };
        let groups: Vec<&str> =
            if self.build_flag(cx) { vec!["intellij-info", "intellij-build"] } else { vec!["intellij-info"] };
        let targets_name = names::targets(cx.h);
        let bep_name = cx.next_bep_name();
        let paths = cx.data_path(&targets_name).and_then(|t| cx.data_path(&bep_name).map(|b| (t, b)));
        let (targets_abs, bep_abs) = match paths {
            Ok(p) => p,
            Err(e) => return self.fail(cx, "Bazel sync failed", &format!("No plugin data directory: {e}"), Vec::new()),
        };
        let version = info.release.clone().unwrap_or(cli::FALLBACK_VERSION);
        let inv = match cli::sync_build(
            &self.common(),
            &self.eff,
            &version,
            &aspect::aspect_label(&cfg),
            &groups,
            self.view.view().allow_manual_targets_sync,
            Targets::PatternFile(targets_abs),
            &bep_abs,
        ) {
            Ok(i) => i,
            Err(e) => return self.fail(cx, "Bazel sync failed", &format!("Invalid sync command: {e}"), Vec::new()),
        };
        let mut r = BazelRun::new(inv.argv(), Cmd::Build);
        r.bep = Some(bep_name);
        r.files.push((targets_name, gd_label::patterns::to_pattern_file(&self.patterns)));
        let acc = Run::with(RunCfg {
            bep: true,
            stream: Some((info.workspace.clone(), info.execution_root.clone())),
            ..RunCfg::default()
        });
        self.start(r, "syncing", acc)
    }

    fn build_done(&mut self, cx: &mut JobCx<'_>, mut run: Run) -> Step {
        let Some(info) = cx.state.info.clone() else {
            return self.fail(cx, "Bazel sync failed", "no bazel info", Vec::new());
        };
        let stream_diags = std::mem::take(&mut run.stream_diags);
        let bep = run.bep.take().unwrap_or_default();
        // BEP `Finished.exit_code` wins over the process status (hirschgarten-sync.md §7.3).
        let status = match (bep.model.exit(), run.exit.as_ref().map(|e| e.exit)) {
            (Some((code, _)), _) => (cx.hooks.status_of)(Some(code), Cmd::Build),
            (None, _) => run.status(),
        };
        self.build_status = Some(status);
        self.bep_too_large = bep.too_large;
        let files: Vec<String> = if bep.too_large || bep.unreadable.is_some() {
            Vec::new()
        } else {
            bep.model
                .output_group_files("intellij-info")
                .iter()
                .filter_map(|f| gd_bep::file_path(f, &info.execution_root))
                .collect()
        };
        if let Some(e) = &bep.unreadable {
            self.note(format!("cannot read the build event file: {e}"));
        }
        let retry = || vec![UiAction::new("Show log", "show-log"), UiAction::new("Retry", "sync")];
        let first = run.first_error().unwrap_or_else(|| format!("{} ({status:?})", run.exit_text()));
        match status {
            // Without a complete BEP (unreadable, or no `finished` event although Bazel exited) the info files are
            // unknown: committing would replace the previous snapshot with an empty one recorded as complete. Keep the
            // previous sync instead (like a build error without infos). An oversized BEP is §4.10's "partial" row.
            BazelStatus::Success | BazelStatus::NoTests | BazelStatus::QueryPartial | BazelStatus::TestsFailed
                if !bep.too_large && (bep.unreadable.is_some() || bep.model.exit().is_none()) =>
            {
                return self.fail(
                    cx,
                    "Bazel sync failed",
                    "The sync build finished but its build event file is incomplete or unreadable; the previous sync is kept.",
                    retry(),
                );
            }
            BazelStatus::Success | BazelStatus::NoTests | BazelStatus::QueryPartial | BazelStatus::TestsFailed => {}
            BazelStatus::BuildError if !files.is_empty() => {}
            BazelStatus::BuildError if bep.too_large => {}
            BazelStatus::BuildError => {
                return self.fail(
                    cx,
                    "Bazel sync failed",
                    &format!("The sync build failed without producing target information ({first}); the previous sync is kept."),
                    retry(),
                );
            }
            BazelStatus::Cancelled | BazelStatus::Killed => return self.cancelled(cx),
            BazelStatus::Oom => {
                return self.fail(
                    cx,
                    "Bazel sync failed",
                    "Bazel ran out of memory (exit 33). Set `shard_sync: true` in the project view to sync in smaller \
                     batches.",
                    vec![
                        UiAction::new("Open project view", "open-project-view"),
                        UiAction::new("Show log", "show-log"),
                    ],
                );
            }
            BazelStatus::BadCommandLine => {
                let body = match &self.unsupported {
                    Some(v) => format!("Bazel {v} is not supported: {first}"),
                    None => format!("Bazel rejected the sync command line: {first}"),
                };
                return self.fail(
                    cx,
                    "Bazel sync failed",
                    &body,
                    vec![
                        UiAction::new("Show log", "show-log"),
                        UiAction::new("Open project view", "open-project-view"),
                    ],
                );
            }
            BazelStatus::RemoteCacheEvicted => {
                return self.fail(
                    cx,
                    "Bazel sync failed",
                    "The remote cache evicted outputs twice (exit 39); the previous sync is kept.",
                    vec![UiAction::new("Retry", "sync")],
                );
            }
            BazelStatus::Fatal | BazelStatus::LockHeld => {
                return self.fail(cx, "Bazel sync failed", &format!("Bazel failed: {first}"), retry());
            }
        }
        self.files = files;
        // S11 inputs (failed actions, failure notes on BUILD files from the query locations) are taken now so that the
        // BEP model (all events and named sets) is not kept alive during S8 (D12).
        self.failures = diags::build_failures(
            cx.io,
            &bep.model,
            &info.workspace,
            &info.execution_root,
            &cx.state.index,
            stream_diags,
        );
        self.roots = bep.model.root_labels();
        drop(bep);
        self.resolver = Some(PathResolver::from_info(&info, &self.mapping));
        self.note(format!("sync build: {} info files ({status:?})", self.files.len()));
        self.phase = if matches!(self.mode, Mode::Partial { .. }) { Phase::PrevSnapshot } else { Phase::ReadInfos };
        Step::Continue
    }

    // ---- S8 ----------------------------------------------------------------------------------------------------

    fn s8_prev_snapshot(&mut self, cx: &mut JobCx<'_>) -> Step {
        if !cx.meta.claims_snapshot() {
            self.phase = Phase::ReadInfos;
            return Step::Continue;
        }
        let reader = self.prev_reader.get_or_insert_with(ShardReader::new);
        if self.prev_next < cx.meta.snapshot_shards {
            let name = cx.meta.snap_name(self.prev_next);
            let fed = match cx.io.read_data(&name) {
                Ok(Some(text)) => reader.feed(&text),
                Ok(None) => Err(format!("{name} is missing")),
                Err(e) => Err(e.to_string()),
            };
            if let Err(e) = fed {
                // Committing the partial result alone would drop the rest of the project (index, model files).
                return self.restart_full(&format!("previous snapshot unreadable ({e})"));
            }
            self.prev_next += 1;
            cx.status(&format!("Bazel: loading previous sync {}/{}", self.prev_next, cx.meta.snapshot_shards), "");
            return Step::Yield;
        }
        match self.prev_reader.take().map(ShardReader::finish) {
            Some(Ok(s)) => self.prev = Some(s),
            Some(Err(e)) => return self.restart_full(&format!("previous snapshot unreadable ({e})")),
            None => {}
        }
        self.phase = Phase::ReadInfos;
        Step::Continue
    }

    fn s8_read(&mut self, cx: &mut JobCx<'_>) -> Step {
        let Some(r) = self.resolver.clone() else {
            return self.fail(cx, "Bazel sync failed", "no resolver", Vec::new());
        };
        let start = cx.now();
        let mut n = 0usize;
        while self.next_file < self.files.len() && n < cx.limits.infos_per_tick {
            let Some(path) = self.files.get(self.next_file).cloned() else { break };
            self.next_file += 1;
            n += 1;
            match infos::read_summary(cx.io, &path, &r) {
                Ok(s) => self.summaries.push(s),
                Err(InfoError::Read(IoError::Denied(_))) => {
                    self.denied = true;
                    self.unreadable += 1;
                }
                Err(InfoError::Read(_)) => self.unreadable += 1,
                Err(InfoError::Parse(e)) => {
                    if self.invalid < 3 {
                        self.note(format!("invalid info file {path}: {e}"));
                    }
                    self.invalid += 1;
                }
            }
            if cx.now().saturating_sub(start) >= STEP_MS {
                break;
            }
        }
        if self.next_file < self.files.len() {
            cx.status(
                &format!(
                    "Bazel: reading target info {}/{}",
                    crate::engine::group_thousands(self.next_file as u64),
                    crate::engine::group_thousands(self.files.len() as u64)
                ),
                "Reading the aspect's info files",
            );
            return Step::Yield;
        }
        if self.unreadable > 0 || self.invalid > 0 {
            self.note(format!("{} info files unreadable, {} invalid", self.unreadable, self.invalid));
        }
        if self.denied {
            cx.notify_once(
                "grant-output-base",
                Level::Info,
                "Bazel sync needs read access to the output base",
                "Some info files could not be read: grant 'fs.read' for the Bazel output base.",
                vec![UiAction::new("Grant access", "open-permissions")],
            );
        }
        if !self.files.is_empty() && self.summaries.is_empty() {
            return self.fail(
                cx,
                "Bazel sync failed",
                "None of the aspect's info files could be read; the previous sync is kept.",
                vec![UiAction::new("Show log", "show-log"), UiAction::new("Retry", "sync")],
            );
        }
        self.phase = Phase::Graph;
        Step::Yield
    }

    fn s8_graph(&mut self, cx: &mut JobCx<'_>) -> Step {
        let mut summaries = std::mem::take(&mut self.summaries);
        let mut roots = std::mem::take(&mut self.roots);
        if let (Mode::Partial { patterns, build }, Some(prev)) = (&self.mode, self.prev.take()) {
            let partial = SyncSnapshot {
                version: snapshot::SNAPSHOT_VERSION,
                created_ms: cx.now(),
                bazel: cx.state.info.clone().unwrap_or_default(),
                repo_mapping: self.mapping.clone(),
                rule_sets: self.aspect.as_ref().map(|c| c.bindings.keys().copied().collect()).unwrap_or_default(),
                scope: SyncScope::Patterns { patterns: patterns.clone(), build: *build },
                outcome: Outcome::Complete,
                model: ProjectModel::default(),
                summaries,
                roots,
                config: None,
            };
            let prev_outcome = prev.outcome.clone();
            let mut merged = snapshot::merge(prev, partial);
            merged.outcome = prev_outcome;
            summaries = std::mem::take(&mut merged.summaries);
            roots = std::mem::take(&mut merged.roots);
            self.header = Some(merged);
        }
        let graph = TargetGraph::new(summaries, Roots::Bep(roots));
        self.imported = graph.imported(self.view.view().import_depth);
        self.note(format!("target graph: {} targets, {} imported", graph.len(), self.imported.len()));
        self.graph = Some(graph);
        self.phase = if self.bzlmod(cx) && !self.reread { Phase::LocalRepos } else { Phase::Index };
        Step::Yield
    }

    /// S8a: `mod show_repo` for canonical repositories seen in infos but not in the mapping (HG `extendRepoMapping`).
    fn s8a_local_repos(&mut self, cx: &mut JobCx<'_>) -> Step {
        if self.s8a_requested.is_empty() && self.show_queue.is_empty() {
            let unknown =
                self.graph.as_ref().map(|g| repos::unknown_repos(g, &self.mapping, &self.nonlocal)).unwrap_or_default();
            if unknown.is_empty() {
                self.phase = Phase::Index;
                return Step::Continue;
            }
            let names: Vec<String> =
                unknown.into_iter().take(repos::MAX_UNKNOWN_REPOS).map(|r| format!("@@{r}")).collect();
            self.s8a_requested = names.clone();
            self.show_results.clear();
            self.queue_show(cx, &names);
        }
        if let Some(s) = self.next_show(cx) {
            return s;
        }
        let Some(info) = cx.state.info.clone() else {
            return self.fail(cx, "Bazel sync failed", "no bazel info", Vec::new());
        };
        let requested = std::mem::take(&mut self.s8a_requested);
        let new_local =
            repos::add_show_results(&mut self.mapping, &mut self.nonlocal, &info, &self.show_results, &requested);
        // Partial syncs of this session start from the extended mapping (and do not ask about these repositories
        // again).
        if let Some(c) = self.session.borrow_mut().aspect.as_mut()
            && c.key == self.aspect_key
        {
            c.mapping = self.mapping.clone();
            c.nonlocal = self.nonlocal.clone();
        }
        if new_local > 0 {
            if matches!(self.mode, Mode::Partial { .. }) {
                self.note(format!(
                    "{new_local} local repositories discovered: run a full sync to resolve their sources"
                ));
            } else {
                // Paths were resolved without them: read the infos again with the extended resolver (rare).
                self.note(format!("{new_local} local repositories discovered: reading the info files again"));
                self.reread = true;
                if let Some(g) = self.graph.take() {
                    self.roots = g.roots().to_vec();
                }
                self.imported.clear();
                self.summaries.clear();
                self.next_file = 0;
                self.resolver = Some(PathResolver::from_info(&info, &self.mapping));
                self.phase = Phase::ReadInfos;
                return Step::Continue;
            }
        }
        self.phase = Phase::Index;
        Step::Continue
    }

    // ---- S8b ---------------------------------------------------------------------------------------------------

    fn s8b_index(&mut self, cx: &mut JobCx<'_>) -> Step {
        if self.graph.is_none() || self.resolver.is_none() {
            return self.fail(cx, "Bazel sync failed", "no graph", Vec::new());
        }
        let (Some(graph), Some(resolver)) = (&self.graph, &self.resolver) else { return Step::Continue };
        let Some(by_pkg) = self.build_files.take() else {
            // First tick: BUILD file names from the query locations, then (large graphs) park the query index.
            self.build_files = Some(infos::build_files_by_package(&cx.state.index));
            // The infos are not read again after S8a: free their paths.
            self.files = Vec::new();
            if graph.len() >= self.park_threshold.min(cx.limits.park_index_targets) {
                let data = take_index_data(&mut cx.state.index);
                self.parked_index = Some(parked_json(&data));
                drop(data);
                self.log.push(format!("{} targets: query index parked until the commit (memory)", graph.len()));
            }
            return Step::Yield;
        };
        let prefix = self.prefix.clone();
        let build_file_in =
            |dir: &str| by_pkg.get(dir).cloned().or_else(|| by_pkg.get(&format!("{prefix}{dir}")).cloned());
        let idx = gd_sync::index_from_graph(graph, &self.imported, &build_file_in);
        self.aspect_index = Some(idx);
        let fns = infos::model_fns(cx.io);
        let inputs = ModelInputs { graph, imported: &self.imported, resolver, view: self.view.view() };
        let mut reads = (fns.reads)(&inputs);
        reads.truncate(cx.limits.package_reads_max);
        self.reads = reads;
        self.phase = Phase::PackageReads;
        Step::Yield
    }

    fn s8b_package_reads(&mut self, cx: &mut JobCx<'_>) -> Step {
        let start = cx.now();
        let mut n = 0;
        while self.next_read < self.reads.len() && n < infos::PACKAGE_READS_PER_TICK {
            let Some(ws_rel) = self.reads.get(self.next_read).cloned() else { break };
            self.next_read += 1;
            n += 1;
            let Some(rel) = paths::strip_root(self.prefix.trim_end_matches('/'), &ws_rel).map(str::to_string) else {
                continue;
            };
            let rel = if self.prefix.is_empty() { ws_rel.clone() } else { rel };
            if let Ok(text) = cx.io.read_project_file(cx.root, &rel)
                && let Some(pkg) = infos::package_decl(&text)
            {
                self.packages.insert(ws_rel, pkg);
            }
            if cx.now().saturating_sub(start) >= STEP_MS {
                break;
            }
        }
        if self.next_read < self.reads.len() {
            cx.status(&format!("Bazel: reading sources {}/{}", self.next_read, self.reads.len()), "");
            return Step::Yield;
        }
        self.phase = Phase::Model;
        Step::Continue
    }

    /// The recorded configuration of this sync (docs/DESIGN-v4-lsp.md §1.2, D29).
    fn effective_config(&self, cx: &mut JobCx<'_>, info: &gd_bazel_cli::BazelInfo) -> gd_sync::config::EffectiveConfig {
        let c = self.common();
        let lock = ["MODULE.bazel.lock", "MODULE.bazel"]
            .iter()
            .find_map(|f| cx.io.read_project_file(cx.root, f).ok())
            .filter(|_| self.prefix.is_empty())
            .map(|t| gd_core::fnv1a64(t.as_bytes()));
        gd_sync::config::EffectiveConfig {
            cmd_line: self.cmd_line.clone(),
            sync_flags: c.sync_flags,
            build_flags: c.build_flags,
            startup: Vec::new(),
            bazel_binary: self.view.view().bazel_binary.clone(),
            bazel_release: info.release.as_ref().map(ToString::to_string),
            lock_hash: lock,
        }
    }

    fn s8b_model(&mut self, cx: &mut JobCx<'_>) -> Step {
        let Some(graph) = self.graph.take() else { return self.fail(cx, "Bazel sync failed", "no graph", Vec::new()) };
        let Some(resolver) = self.resolver.clone() else {
            return self.fail(cx, "Bazel sync failed", "no resolver", Vec::new());
        };
        let fns: ModelFns = infos::model_fns(cx.io);
        let inputs =
            ModelInputs { graph: &graph, imported: &self.imported, resolver: &resolver, view: self.view.view() };
        self.built = self.model_built(cx);
        // The in-IDE engine does not materialise generated sources (D33): no gensrc index.
        let opts = ModelOptions {
            package_prefix: self.prefix.clone(),
            built: self.built,
            gensrc: gd_sync::gensrc::GensrcIndex::default(),
        };
        let mut model = (fns.build)(&inputs, &self.packages, &opts);
        self.packages.clear();
        let info = cx.state.info.clone().unwrap_or_default();
        // A22: rules_go's packages driver, when the rule-set detection found rules_go or the workspace has Go targets.
        let uses_go = self.aspect.as_ref().is_some_and(|c| c.bindings.contains_key(&aspect::RuleSet::Go))
            || model.go.is_some()
            || cx.state.index.targets.iter().any(|t| gd_sync::rulesets::is_go_kind(&t.kind));
        model.go_driver = gd_sync::rulesets::go_driver(
            uses_go,
            gd_sync::rulesets::rules_go_repo(&self.mapping, &self.direct),
            self.view.view().bazel_binary.as_deref(),
            &info.workspace,
        );
        if let Some(d) = &mut model.go_driver {
            d.dirs = gd_sync::rulesets::go_load_dirs(self.view.view());
        }
        let config = self.effective_config(cx, &info);
        let this = match self.build_status {
            Some(BazelStatus::BuildError) => Outcome::Partial { errors: self.failures.errors.max(1) },
            _ if self.bep_too_large => Outcome::Partial { errors: self.failures.errors },
            _ => Outcome::Complete,
        };
        let (summaries, roots) = graph.into_parts();
        let snap = match self.header.take() {
            Some(mut h) => {
                h.outcome = merge_outcomes(&h.outcome, &this);
                h.summaries = summaries;
                h.roots = roots;
                h.model = model;
                h.bazel = info;
                h.repo_mapping = self.mapping.clone();
                h.created_ms = cx.now();
                h.config = Some(config);
                h
            }
            None => SyncSnapshot {
                version: snapshot::SNAPSHOT_VERSION,
                created_ms: cx.now(),
                bazel: info,
                repo_mapping: self.mapping.clone(),
                rule_sets: self.aspect.as_ref().map(|c| c.bindings.keys().copied().collect()).unwrap_or_default(),
                scope: match &self.mode {
                    Mode::Partial { patterns, build } => {
                        SyncScope::Patterns { patterns: patterns.clone(), build: *build }
                    }
                    _ => SyncScope::Full { build: self.build_flag(cx) },
                },
                outcome: this,
                model,
                summaries,
                roots,
                config: Some(config),
            },
        };
        self.outcome = snap.outcome.clone();
        self.snapshot = Some(snap);
        self.phase = Phase::Shards;
        Step::Yield
    }

    /// QueryOnly outcome of a full sync: a snapshot without summaries (the index is the query's).
    fn query_only_snapshot(&mut self, cx: &mut JobCx<'_>) -> Step {
        let info = cx.state.info.clone().unwrap_or_default();
        let mapping = if cx.state.repo_mapping.mode == gd_label::RepoMode::Unknown {
            RepoMapping::main_only(&info.workspace)
        } else {
            cx.state.repo_mapping.clone()
        };
        self.mapping = mapping.clone();
        self.outcome = Outcome::QueryOnly;
        self.snapshot = Some(SyncSnapshot {
            version: snapshot::SNAPSHOT_VERSION,
            created_ms: cx.now(),
            bazel: info,
            repo_mapping: mapping,
            rule_sets: Vec::new(),
            scope: SyncScope::Full { build: self.build_flag(cx) },
            outcome: Outcome::QueryOnly,
            model: ProjectModel::default(),
            summaries: Vec::new(),
            roots: Vec::new(),
            config: None,
        });
        self.phase = Phase::Shards;
        Step::Continue
    }

    // ---- S9 ----------------------------------------------------------------------------------------------------

    fn s9_shards(&mut self, cx: &mut JobCx<'_>) -> Step {
        let Some(snap) = &self.snapshot else { return self.fail(cx, "Bazel sync failed", "no snapshot", Vec::new()) };
        let writer = self.writer.get_or_insert_with(|| ShardWriter::new(snapshot::MAX_SHARD_BYTES));
        // The file set the committed meta does not use: the previous snapshot stays intact until the meta switches.
        let commit = self.commit.get_or_insert_with(|| SnapshotCommit::for_meta(cx.meta));
        match writer.next_shard(snap) {
            Some(text) => {
                if let Err(e) = commit.write_shard(cx.io, &text) {
                    return self.fail(
                        cx,
                        "Bazel sync failed",
                        &format!("Cannot save the sync result: {e}"),
                        Vec::new(),
                    );
                }
                let n = commit.shards();
                cx.status(&format!("Bazel: saving sync result ({n})"), "Writing the snapshot (one file per tick)");
                Step::Yield
            }
            None => {
                self.writer = None;
                self.phase = Phase::MergeIndex;
                Step::Yield
            }
        }
    }

    /// S9 after the shards: the index (query entries with the aspect entries merged over them).
    fn s9_merge_index(&mut self, cx: &mut JobCx<'_>) -> Step {
        // The shards are written: only the model is still needed (S10). Dropping the summaries first keeps the
        // index merge below from coexisting with them (D12).
        if let Some(s) = self.snapshot.take() {
            self.model = s.model;
        }
        if self.parked_index.is_some() {
            // Restoring the parked index takes its own tick.
            self.unpark(cx);
            return Step::Yield;
        }
        // The index: query entries (state) with the aspect entries merged over them; a full sync drops entries that
        // neither its complete query nor the aspect produced (deleted targets).
        let mut idx = std::mem::take(&mut cx.state.index);
        if self.is_full()
            && let Some(labels) = &self.query_labels
        {
            let imported = &self.imported;
            idx.targets.retain(|t| labels.contains(&label_hash(&t.label)) || imported.contains(&t.label));
            let keep: BTreeSet<&str> = idx.targets.iter().map(|t| t.label.as_str()).collect();
            let deps = std::mem::take(&mut idx.deps);
            idx.deps = deps.into_iter().filter(|(k, _)| keep.contains(k.as_str())).collect();
        }
        match self.aspect_index.take() {
            Some(a) => idx.merge(a),
            None => idx.finish(),
        }
        cx.state.index = idx;
        self.imported.clear();
        self.phase = Phase::Commit;
        Step::Yield
    }

    /// S9 commit order: index (this tick) → runconfigs → meta (the commit point).
    fn s9_commit(&mut self, cx: &mut JobCx<'_>) -> Step {
        let Some(mut commit) = self.commit.take() else {
            return self.fail(cx, "Bazel sync failed", "no commit", Vec::new());
        };
        // Guard (§7.1): an index over the limit is not persisted; the previous commit stays (the shards written so far
        // belong to the unused file set).
        if let Some(t) = cx.limits.check_index_json(&cx.state.index) {
            return self.too_large(cx, t);
        }
        if let Err(e) = commit.write_index(cx.io, &cx.state.index) {
            return self.fail(cx, "Bazel sync failed", &format!("Cannot save the target index: {e}"), Vec::new());
        }
        self.commit = Some(commit);
        self.phase = Phase::CommitMeta;
        Step::Yield
    }

    /// S9: runconfigs, then the meta record (commit point) and the effects.
    fn s9_commit_meta(&mut self, cx: &mut JobCx<'_>) -> Step {
        let Some(mut commit) = self.commit.take() else {
            return self.fail(cx, "Bazel sync failed", "no commit", Vec::new());
        };
        let version = self.release(cx);
        let view = cx.state.view.as_ref().map(|v| v.view.clone());
        let rc = commit::runconfigs_json(cx.io, cx.h, cx.settings, view.as_ref(), &cx.state.index, version.as_ref());
        if let Err(e) = commit.write_runconfigs(cx.io, &rc) {
            return self.fail(cx, "Bazel sync failed", &format!("Cannot save the run configurations: {e}"), Vec::new());
        }
        if let Some(info) = &cx.state.info {
            cx.meta.bazel_release = info.release.as_ref().map(ToString::to_string);
            cx.meta.execution_root = Some(info.execution_root.clone());
        }
        if self.is_full() && self.outcome != Outcome::QueryOnly {
            self.onboarding = Some(cx.state.index.targets.iter().filter(|t| !t.external).count());
        }
        let now = cx.now();
        // The commit point also clears a `TooLarge` marker of a quick or full sync (the index passed the guards).
        let marker = cx.meta.too_large;
        if !matches!(self.mode, Mode::Partial { .. }) {
            cx.meta.too_large = None;
        }
        if let Err(e) = commit.commit(cx.io, cx.meta, now, self.outcome.clone()) {
            cx.meta.too_large = marker;
            return self.fail(cx, "Bazel sync failed", &format!("Cannot save the sync state: {e}"), Vec::new());
        }
        cx.state.too_large = cx.meta.too_large;
        cx.state.repo_mapping = self.mapping.clone();
        cx.state.status = SyncStatus::Synced { at_ms: now, partial: self.outcome != Outcome::Complete };
        let root = cx.root.to_string();
        cx.emit(Effect::IndexChanged { root: root.clone() });
        cx.emit(Effect::RunConfigsChanged { root });
        self.session.borrow_mut().in_build_window = false;
        self.phase = Phase::ModelFiles;
        Step::Continue
    }

    // ---- S10 / S11 ---------------------------------------------------------------------------------------------

    fn s10_model_files(&mut self, cx: &mut JobCx<'_>) -> Step {
        let go_driver = if self.outcome == Outcome::QueryOnly { None } else { self.model.go_driver.clone() };
        self.jvm_model = self.model.java.is_some();
        // `.bazelbsp/flags`: the sync's flags for every helper that runs Bazel (docs/DESIGN-v4-lsp.md §1.2).
        if self.outcome != Outcome::QueryOnly && cx.io.has_capability("project.write") {
            let c = self.common();
            let text = gd_sync::config::flags_file(&c.sync_flags, &c.build_flags);
            let rel = gd_sync::config::FLAGS_REL;
            let current = cx.io.read_project_file(cx.root, rel).ok();
            if current.as_deref() != Some(text.as_str())
                && let Err(e) = cx.io.write_project_file(cx.root, rel, &text)
            {
                self.note(format!("cannot write {rel}: {e}"));
            }
        }
        let enabled = cx.settings.write_eclipse || cx.settings.write_pyright;
        let has_model = self.model.java.is_some() || self.model.python.is_some();
        // Why the language-server files were not written (None = written, or nothing to write).
        let mut not_written: Option<String> = None;
        if self.outcome == Outcome::QueryOnly {
            if model_languages_in_index(cx) {
                not_written = Some(
                    self.route.as_ref().map_or_else(|| "the sync was query-only".to_string(), QueryOnly::model_reason),
                );
            }
        } else if !has_model {
            if self.bep_too_large && model_languages_in_index(cx) {
                not_written = Some("the build event file was too large to read target information".into());
            }
        } else if !enabled {
            not_written = Some("settings writeEclipseFiles and writePyrightConfig are off".into());
        } else if !cx.io.has_capability("project.write") {
            not_written = Some("'project.write' is not granted".into());
        } else if let Some(w) = self.model_writer {
            let model = std::mem::take(&mut self.model);
            let libjars = !cx.settings.library_jars.trim().eq_ignore_ascii_case("off");
            if cx.settings.write_eclipse && !self.built && !libjars {
                self.check_library_jars(cx, &model);
            }
            let out = w(cx, &model);
            self.log.extend(out.log);
            if let Some(p) = out.problem {
                self.degraded.push(p);
            }
            if libjars && cx.settings.write_eclipse && model.java.is_some() {
                self.libjars_model = Some(model);
            }
        }
        if let Some(reason) = not_written {
            let line = format!("language-server files not written: {reason}");
            self.note(line.clone());
            self.degraded.push(line);
            // The route's own grant notification already explains a query-only sync.
            if self.outcome != Outcome::QueryOnly {
                cx.notify_once(
                    &format!("model-not-written:{reason}"),
                    Level::Warning,
                    "Language-server files were not written",
                    &format!(
                        "The Bazel sync finished, but {reason}. Without .classpath, workspace.json and \
                         pyrightconfig.json, Java, Kotlin and Python navigation work only within open files."
                    ),
                    vec![UiAction::new("Show log", "show-log")],
                );
            }
        }
        if let Some(n) = self.onboarding.take()
            && commit::onboarding(cx, n)
            && let Err(e) = cx.save_meta()
        {
            self.note(format!("cannot save meta: {e}"));
        }
        let (lines, meta_changed) = crate::go::after_sync(cx, go_driver.as_ref());
        self.log.extend(lines);
        if meta_changed && let Err(e) = cx.save_meta() {
            self.note(format!("cannot save meta: {e}"));
        }
        self.phase = if self.libjars_model.is_some() { Phase::LibJars } else { Phase::Finish };
        Step::Continue
    }

    /// S10b (0.2.2, as gleisdreieck-daemon): builds the companion aspect's `gd-compile-jars` group of the library
    /// targets whose jars do not exist, so that a plain sync resolves them (no "Build and Sync"); the model files are
    /// rewritten when it ends ([`Self::libjars_done`]).
    fn s10b_libjars(&mut self, cx: &mut JobCx<'_>) -> Step {
        let (Some(model), Some(cfg), Some(info)) =
            (self.libjars_model.as_ref(), self.aspect.clone(), cx.state.info.clone())
        else {
            self.phase = Phase::Finish;
            return Step::Continue;
        };
        let exists = {
            // At most MAX_PLAN_STATS host calls in this step (one WASM call; beyond: taken as existing).
            let cell = std::cell::RefCell::new((&mut *cx.io, 0u32));
            move |p: &str| {
                let mut c = cell.borrow_mut();
                if c.1 >= MAX_PLAN_STATS {
                    return true;
                }
                c.1 += 1;
                !matches!(c.0.stat_external(p), Ok(None) | Err(IoError::NotFound(_)))
            }
        };
        let plan = gd_sync::libjars::plan(model, &info.output_base, &exists, gd_sync::libjars::MAX_TARGETS);
        if plan.build.is_empty() {
            if plan.missing > 0 {
                self.note(format!(
                    "{} of {} library jars do not exist (left out of the language-server files)",
                    plan.missing, plan.total
                ));
            }
            self.libjars_model = None;
            self.phase = Phase::Finish;
            return Step::Continue;
        }
        for (path, text) in gd_sync::gensrc::materialize(&cfg) {
            if cx.io.read_project_file(cx.root, &path).ok().as_deref() != Some(text.as_str())
                && let Err(e) = cx.io.write_project_file(cx.root, &path, &text)
            {
                self.note(format!("library jars: cannot write {path}: {e}"));
                self.libjars_model = None;
                self.phase = Phase::Finish;
                return Step::Continue;
            }
        }
        self.note(format!(
            "library jars: {} of {} missing; building the compile jars of {} targets",
            plan.missing,
            plan.total,
            plan.build.len()
        ));
        let targets_name = names::targets(cx.h);
        let bep_name = cx.next_bep_name();
        let paths = cx.data_path(&targets_name).and_then(|t| cx.data_path(&bep_name).map(|b| (t, b)));
        let Ok((targets_abs, bep_abs)) = paths else {
            self.phase = Phase::Finish;
            return Step::Continue;
        };
        let version = info.release.clone().unwrap_or(cli::FALLBACK_VERSION);
        let label = gd_sync::gensrc::aspect_label(&cfg);
        let inv = match cli::sync_build_with(
            &self.common(),
            &self.eff,
            &version,
            &[label.as_str()],
            &[gd_sync::gensrc::COMPILE_JARS_GROUP],
            self.view.view().allow_manual_targets_sync,
            Targets::PatternFile(targets_abs),
            &bep_abs,
        ) {
            Ok(i) => i,
            Err(e) => {
                self.note(format!("library jars: invalid command: {e}"));
                self.phase = Phase::Finish;
                return Step::Continue;
            }
        };
        let text: String = plan.build.iter().map(|l| format!("{l}\n")).collect();
        let mut r = BazelRun::new(inv.argv(), Cmd::Build);
        r.bep = Some(bep_name);
        r.files.push((targets_name, text));
        self.start(r, "building library jars", Run::with(RunCfg { bep: true, ..RunCfg::default() }))
    }

    fn libjars_done(&mut self, cx: &mut JobCx<'_>, run: Run) -> Step {
        if matches!(run.status(), BazelStatus::Cancelled | BazelStatus::Killed) {
            // As in the daemon: the sync is committed, only the jar build stopped.
            self.note("library-jar build cancelled; the sync is kept");
        }
        self.note(format!("library jars build: {}", run.exit_text()));
        if let Some(e) = run.first_error() {
            self.note(format!("library jars build: {e}"));
        }
        if let (Some(model), Some(w)) = (self.libjars_model.take(), self.model_writer) {
            let out = w(cx, &model);
            self.log.extend(out.log);
        }
        self.phase = Phase::Finish;
        Step::Continue
    }

    /// U-12 (§4.2.6): an analysis-only sync does not build the dependencies' jars, so `.classpath` libraries may not
    /// exist yet (jdtls then cannot resolve external imports until they do). A sample of the library jars is checked;
    /// when some are missing, the user is told once per session to run "Build and Sync".
    fn check_library_jars(&mut self, cx: &mut JobCx<'_>, model: &ProjectModel) {
        let Some(java) = &model.java else { return };
        let (mut checked, mut missing) = (0u32, 0u32);
        for lib in java.libraries.iter().take(LIBRARY_JAR_CHECKS) {
            match cx.io.stat_external(&lib.class_jar) {
                Ok(Some(_)) => checked += 1,
                Ok(None) => {
                    checked += 1;
                    missing += 1;
                }
                Err(_) => {}
            }
        }
        if missing == 0 {
            return;
        }
        self.note(format!(
            "{missing} of {checked} checked library jars do not exist yet (the sync did not build them): run Build \
             and Sync"
        ));
        cx.notify_once(
            "libraries-not-built",
            Level::Info,
            "Run Build and Sync to resolve libraries",
            "The sync analysed the targets but did not build their dependencies, so some library jars listed in \
             .classpath do not exist yet and the Java language server cannot resolve their imports. Build and Sync \
             builds them.",
            vec![UiAction::new("Build and Sync", "sync-build")],
        );
    }

    fn s11_finish(&mut self, cx: &mut JobCx<'_>) -> Step {
        let failures = std::mem::take(&mut self.failures);
        self.sync_diags.extend(failures.diags);
        for u in failures.unplaced.iter().take(20) {
            self.note(format!("build failure without a BUILD location: {}", u.lines().next().unwrap_or_default()));
        }
        let mut tip = match &self.route {
            Some(q) => q.tooltip(),
            None => format!(
                "Info source: output base ({})",
                cx.state.info.as_ref().map(|i| i.output_base.as_str()).unwrap_or_default()
            ),
        };
        for d in &self.degraded {
            tip.push_str(&format!(" · {d}"));
        }
        if self.jvm_model {
            tip.push_str(&format!("\n{DAEMON_REQUIRED_LINE}"));
        }
        let status = match &self.outcome {
            Outcome::QueryOnly => Some(("Bazel: synced (query only)".to_string(), tip)),
            Outcome::Partial { .. } if self.bep_too_large => {
                cx.notify(
                    Level::Warning,
                    "Build event file too large",
                    "The sync's build event file exceeds 16 MiB and cannot be read; target information is missing. \
                     Use `shard_sync: true` in the project view.",
                    vec![UiAction::new("Open project view", "open-project-view")],
                );
                Some(("Bazel: synced (partial)".to_string(), tip))
            }
            Outcome::Partial { errors } if self.build_status == Some(BazelStatus::BuildError) => {
                cx.notify(
                    Level::Warning,
                    &format!("Bazel sync finished with {}", plural(*errors, "error")),
                    "Some targets failed to build; their information may be incomplete. The problems are listed as \
                     warnings.",
                    vec![UiAction::new("Show log", "show-log")],
                );
                Some((format!("Bazel: synced with {}", plural(*errors, "error")), tip))
            }
            _ => {
                // The info-source choice is shown in the status tooltip (§4.2.3).
                let (text, resting) = crate::engine::resting_status(cx.state, cx.now());
                Some((text, format!("{resting} · {tip}")))
            }
        };
        self.done(cx, true, status)
    }

    // ---- dispatch ----------------------------------------------------------------------------------------------

    fn run_done(&mut self, cx: &mut JobCx<'_>, run: Run) -> Step {
        match self.phase {
            Phase::Info => self.info_done(cx, run),
            Phase::Probe => self.probe_done(cx, run),
            Phase::Gazelle => self.gazelle_done(cx, run),
            Phase::Query => self.query_done(cx, run),
            Phase::DumpRoot => self.dump_root_done(cx, run),
            Phase::DumpTransitive => self.dump_transitive_done(cx, run),
            Phase::ModGraph => self.mod_graph_done(cx, run),
            Phase::ShowRepo | Phase::LocalRepos => self.show_done(cx, run).unwrap_or(Step::Continue),
            Phase::WorkspaceExternal => self.workspace_external_done(cx, run),
            Phase::Build => self.build_done(cx, run),
            Phase::LibJars => self.libjars_done(cx, run),
            _ => {
                self.note("internal: unexpected process exit");
                Step::Continue
            }
        }
    }

    fn step_phase(&mut self, cx: &mut JobCx<'_>) -> Step {
        match self.phase {
            Phase::View => self.s1_view(cx),
            Phase::Info => self.s2_info(cx),
            Phase::Probe => self.s2b_probe(cx),
            Phase::Gazelle => self.s3_gazelle(cx),
            Phase::Query => self.s4_query(cx),
            Phase::QuickMerge => self.quick_merge(cx),
            Phase::QuickIndex => self.quick_index(cx),
            Phase::QuickRunConfigs => self.quick_runconfigs(cx),
            Phase::DumpRoot => self.s5_dump_root(cx),
            Phase::DumpTransitive => self.s5_dump_transitive(cx),
            Phase::ModuleFile => self.s5_module_file(cx),
            Phase::ModGraph => self.s5_mod_graph(cx),
            Phase::ShowRepo => self.s5_show(cx),
            Phase::WorkspaceExternal => self.s5_workspace_external(cx),
            Phase::Aspect => self.s6_aspect(cx),
            Phase::Build => self.s7_build(cx),
            Phase::PrevSnapshot => self.s8_prev_snapshot(cx),
            Phase::ReadInfos => self.s8_read(cx),
            Phase::Graph => self.s8_graph(cx),
            Phase::LocalRepos => self.s8a_local_repos(cx),
            Phase::Index => self.s8b_index(cx),
            Phase::PackageReads => self.s8b_package_reads(cx),
            Phase::Model => self.s8b_model(cx),
            Phase::QueryOnlySnapshot => self.query_only_snapshot(cx),
            Phase::Shards => self.s9_shards(cx),
            Phase::MergeIndex => self.s9_merge_index(cx),
            Phase::Commit => self.s9_commit(cx),
            Phase::CommitMeta => self.s9_commit_meta(cx),
            Phase::ModelFiles => self.s10_model_files(cx),
            Phase::LibJars => self.s10b_libjars(cx),
            Phase::Finish => self.s11_finish(cx),
        }
    }
}

impl Job for SyncJob {
    fn kind(&self) -> JobKind {
        match self.mode {
            Mode::Quick => JobKind::QuickSync,
            Mode::Full { .. } | Mode::IfNeeded { .. } => JobKind::Sync,
            Mode::Partial { .. } => JobKind::PartialSync,
        }
    }

    fn title(&self) -> String {
        match &self.mode {
            Mode::Quick => "Quick sync".into(),
            Mode::Full { build: true } | Mode::IfNeeded { build: true } => "Build and sync".into(),
            Mode::Full { build: false } | Mode::IfNeeded { build: false } => "Sync".into(),
            Mode::Partial { patterns, .. } => match patterns.as_slice() {
                [one] => format!("Partial sync {one}"),
                many => format!("Partial sync ({} patterns)", many.len()),
            },
        }
    }

    fn tracked(&self) -> bool {
        true
    }

    fn step(&mut self, cx: &mut JobCx<'_>) -> Step {
        let step = match self.run.take() {
            Some(run) if run.exit.is_some() => self.run_done(cx, run),
            Some(_) => {
                self.note("internal: stepped while a process runs");
                self.done(cx, false, None)
            }
            None => self.step_phase(cx),
        };
        self.flush_log(cx);
        step
    }

    fn on_output(&mut self, cx: &mut JobCx<'_>, stdout: &str, stderr: &str) {
        let prefix = self.prefix.clone();
        let Some(run) = self.run.as_mut() else { return };
        match run.query.as_mut() {
            Some(q) => {
                // In-IDE guards (§7.1): stop reading and stop the query once the output or the target count is
                // over the limit; the accumulated targets are dropped at once (memory).
                run.query_bytes = run.query_bytes.saturating_add(u64::try_from(stdout.len()).unwrap_or(u64::MAX));
                let hit = cx.limits.check_query_bytes(run.query_bytes).or_else(|| {
                    q.feed(stdout);
                    cx.limits.check_targets(q.count())
                });
                if let Some(t) = hit {
                    run.query = None;
                    run.too_large = Some(t);
                    cx.stop_run(&format!("in-IDE limit: {t}"));
                }
            }
            None if run.too_large.is_some() => {}
            None => run.push_stdout(stdout, cx.limits.max_stdout),
        }
        run.push_stderr(stderr, &prefix);
    }

    fn on_bep(&mut self, _cx: &mut JobCx<'_>, bep: BepRead<'_>) {
        let Some(acc) = self.run.as_mut().and_then(|r| r.bep.as_mut()) else { return };
        match bep {
            BepRead::Text { text, .. } => {
                for e in acc.reader.feed_full_text(text) {
                    acc.model.apply(&e);
                }
            }
            BepRead::TooLarge { .. } => acc.too_large = true,
            BepRead::Unreadable(e) => acc.unreadable = Some(e),
        }
    }

    fn on_exit(&mut self, cx: &mut JobCx<'_>, exit: &RunExit) {
        let prefix = self.prefix.clone();
        if let Some(run) = self.run.as_mut() {
            run.flush_stderr(&prefix);
            if run.stdout_overflow {
                let mib = cx.limits.max_stdout >> 20;
                run.errors.push(format!("output larger than {mib} MiB was not read completely"));
            }
            run.exit = Some(exit.clone());
        }
    }

    fn on_retry(&mut self, _cx: &mut JobCx<'_>) {
        if let Some(run) = self.run.as_mut() {
            run.reset();
        }
    }

    fn on_abort(&mut self, cx: &mut JobCx<'_>, why: &Abort) {
        self.unpark(cx);
        self.session.borrow_mut().in_build_window = false;
        self.run = None;
        if let Abort::SpawnFailed(e) | Abort::PollFailed(e) = why {
            self.note(format!("sync stopped: {e}"));
        }
        self.flush_log(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review finding: the parked query index kept `serde_json`'s doubling buffer (up to 2× its length) alive through
    /// the S8b–S9 memory peak.
    #[test]
    fn parked_index_has_no_spare_capacity() {
        let mut idx = TargetIndex::default();
        for i in 0..2_000 {
            let mut t =
                gd_index::TargetSummary::new(&format!("//p{i}:t{i}"), "java_library", gd_index::IndexSource::Query);
            t.build_file = Some(format!("p{i}/BUILD.bazel"));
            idx.targets.push(t);
        }
        idx.finish();
        let json = parked_json(&idx);
        assert_eq!(json.capacity(), json.len());
        let mut back = crate::persist::index_from_json(&json).unwrap();
        back.finish();
        assert_eq!(back, idx);
    }

    #[test]
    fn os_from_info() {
        let info =
            |ob: &str, bin: &str| BazelInfo { output_base: ob.into(), bazel_bin: bin.into(), ..BazelInfo::default() };
        assert_eq!(os_of(&info("/private/var/tmp/_bazel_u/x", "")), "mac os x");
        assert_eq!(os_of(&info("/private/tmp/gd-e2e-bazel/x", "/e/bazel-out/darwin_arm64-fastbuild/bin")), "mac os x");
        assert_eq!(os_of(&info("/home/u/.cache/bazel/x", "/e/bazel-out/k8-fastbuild/bin")), "linux");
        assert_eq!(os_of(&info("C:/b/x", "")), "windows");
        assert_eq!(os_of(&info("/x", "/e/bazel-out/x64_windows-fastbuild/bin")), "windows");
    }

    /// The user report: macOS with `--output_user_root=~/.cache/bazel`; the grant is `~/.cache/bazel` on any OS.
    #[test]
    fn output_base_grants() {
        let g = output_base_grant;
        assert_eq!(g("/Users/me/.cache/bazel/_bazel_me/0123abcd"), Some("fs.read:~/.cache/bazel"));
        assert_eq!(g("/home/me/.cache/bazel/_bazel_me/0123abcd"), Some("fs.read:~/.cache/bazel"));
        assert_eq!(g("/root/.cache/bazel/_bazel_root/x"), Some("fs.read:~/.cache/bazel"));
        // macOS' default (declared again since 0.2.0, which requires OpenIDEA 0.1.61).
        assert_eq!(g("/private/var/tmp/_bazel_me/0123abcd"), Some("fs.read:/private/var/tmp"));
        assert_eq!(g("/var/tmp/_bazel_me/0123abcd"), Some("fs.read:/private/var/tmp"));
        assert_eq!(g("/Volumes/build/bazel/_bazel_me/x"), None);
        assert_eq!(g("/Users/me/.cache/bazelisk/x"), None);
        assert_eq!(g("/srv/ci/.cache/bazel/x"), None, "not a home directory");
        let tip = QueryOnly::NoRead("/Volumes/b/x".into()).tooltip();
        assert!(tip.contains("use gleisdreieck-daemon"), "{tip}");
        let tip = QueryOnly::NoRead("/Users/me/.cache/bazel/x".into()).tooltip();
        assert!(tip.contains("grant 'fs.read:~/.cache/bazel'"), "{tip}");
    }
}
