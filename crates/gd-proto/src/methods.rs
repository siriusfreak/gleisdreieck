//! Method catalogue (docs/DESIGN-v3-daemon.md §4.9, normative; proto 0.1). One zero-sized type per method, declared
//! with `methods!`: name, call class (exactly one, E-28), `MAX_REPLY`, params and reply. The daemon's dispatch
//! table and the plugin's typed client are generated from the same list ([`ALL`], [`crate::for_each_method!`]).
//! `iface-v3` (WP19) freezes names, classes and sizes; params/replies stay editable under 0.x (§4.11). Owner: WP20.

use crate::CallClass;
use crate::events::{EventsPage, EventsPoll};
use crate::types::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// A protocol method.
pub trait Method {
    /// Wire name (`target.search`).
    const NAME: &'static str;
    /// Call class.
    const CLASS: CallClass;
    /// Upper bound of the serialised reply (`r`) in bytes. Pageable replies stop at an item boundary below
    /// `min(MAX_REPLY, request.x)` and return a cursor; non-pageable ones fail with `TooLarge`.
    const MAX_REPLY: u32;
    /// Parameters.
    type Params: Serialize + DeserializeOwned;
    /// Reply.
    type Reply: Serialize + DeserializeOwned;
}

/// Catalogue entry (for dispatch tables, docs and the compatibility harness).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodInfo {
    /// Wire name.
    pub name: &'static str,
    /// Call class.
    pub class: CallClass,
    /// `MAX_REPLY`.
    pub max_reply: u32,
    /// Member of the frozen bootstrap subset (§4.11).
    pub bootstrap: bool,
}

const KIB: u32 = 1024;

/// Declares the method types, [`ALL`] and [`for_each_method!`].
macro_rules! methods {
    ($( $(#[$doc:meta])* $ty:ident = $name:literal, $class:ident, $max:expr, $boot:literal, $params:ty => $reply:ty; )*) => {
        $(
            $(#[$doc])*
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
            pub struct $ty;
            impl Method for $ty {
                const NAME: &'static str = $name;
                const CLASS: CallClass = CallClass::$class;
                const MAX_REPLY: u32 = $max;
                type Params = $params;
                type Reply = $reply;
            }
        )*
        /// Every method in catalogue order.
        pub const ALL: &[MethodInfo] = &[
            $( MethodInfo { name: $name, class: CallClass::$class, max_reply: $max, bootstrap: $boot } ),*
        ];
    };
}

methods! {
    /// #1 Handshake (bootstrap subset).
    HelloM = "hello", Session, 8 * KIB, true, Hello => HelloReply;
    /// #2 Liveness (bootstrap subset).
    Ping = "ping", Session, 64, true, NoParams => Pong;
    /// #3 Register a project root of this session.
    RootOpenM = "root.open", Session, 16 * KIB, false, RootOpen => RootState;
    /// #4 Replace a root's settings/grants.
    RootUpdate = "root.update", Session, 16 * KIB, false, RootOpen => RootState;
    /// #5 Unregister a root.
    RootClose = "root.close", Session, 64, false, RootRef => ();
    /// #6 Create/refresh the `<p12>.sock` alias (from `ensure`).
    RootAlias = "root.alias", Session, KIB, false, RootAliasParams => AliasReply;
    /// #7 Drain events (`wait_ms = 0` for plugins).
    EventsPollM = "events.poll", Poll, 256 * KIB, false, EventsPoll => EventsPage;
    /// #8 Workspace status.
    Status = "status", Command, 16 * KIB, false, RootRef => WorkspaceStatus;
    /// #9 Cancel in-flight requests of this session.
    Cancel = "cancel", Session, 64, false, CancelParams => ();
    /// #10 Graceful shutdown (bootstrap subset).
    DaemonShutdown = "daemon.shutdown", Session, 64, true, ShutdownParams => ();
    /// #11 Page the daemon log.
    DaemonLog = "daemon.log", Command, 256 * KIB, false, LogParams => TextPage;
    /// #12 Briefs of up to 64 labels.
    TargetBrief = "target.brief", Editor, 16 * KIB, false, LabelsParams => Vec<Option<TargetBriefWire>>;
    /// #12b Full target info of up to 64 labels.
    TargetInfo = "target.info", Command, 256 * KIB, false, LabelsParams => Vec<Option<TargetWire>>;
    /// #13 Resolve up to 256 labels written in a package.
    LabelResolve = "label.resolve", Editor, 16 * KIB, false, ResolveParams => Vec<ResolutionWire>;
    /// #14 Label completion (editor).
    LabelComplete = "label.complete", Editor, 16 * KIB, false, CompleteParams => CompletionsWire;
    /// #14b Label completion (popups).
    LabelCompleteUi = "label.complete_ui", Interactive, 64 * KIB, false, CompleteParams => CompletionsWire;
    /// #15 Directory states of up to 256 dirs.
    PackageLookup = "package.lookup", Editor, 16 * KIB, false, DirsParams => Vec<DirStateWire>;
    /// #16 Targets of a package (≤ 500 per page).
    PackageTargets = "package.targets", Command, 256 * KIB, false, PackageTargetsParams => Page<TargetBriefWire>;
    /// #17 Facts of one BUILD/.bzl file for the editor caches.
    BuildfilePrefetch = "buildfile.prefetch", Interactive, 128 * KIB, false, PathParams => BuildFileFacts;
    /// #18 Owners of up to 32 files (synchronous from T0/T1).
    FileOwners = "file.owners", Editor, 16 * KIB, false, OwnersParams => Vec<OwnersWire>;
    /// #19 HG `getExecutableTargetsForFile`.
    FileExecutables = "file.executables", Editor, 4 * KIB, false, ExecutablesParams => Vec<TargetBriefWire>;
    /// #20 Search (limit ≤ 200).
    TargetSearch = "target.search", Search, 64 * KIB, false, SearchParams => Page<SearchHitWire>;
    /// #20b Run Anything search (limit ≤ 50).
    TargetSearchQuick = "target.search_quick", Interactive, 64 * KIB, false, SearchParams => Page<SearchHitWire>;
    /// #21 Targets-view children (≤ 500 per page).
    TreeChildren = "tree.children", Command, 256 * KIB, false, TreeChildrenParams => Page<TreeNodeWire>;
    /// #22 Ancestor node keys of a target/file/package.
    TreeReveal = "tree.reveal", Command, 4 * KIB, false, TreeRevealParams => Vec<String>;
    /// #23 Dependency/reverse-dependency rows (depth ≤ 3, BFS cap 100 000).
    GraphEdges = "graph.edges", Command, 256 * KIB, false, GraphEdgesParams => Page<EdgeRowWire>;
    /// #24 Index counters.
    IndexStatsM = "index.stats", Command, 4 * KIB, false, NoParams => IndexStats;
    /// #25 Start a sync (T1 delta or closure-guarded T2).
    SyncStart = "sync.start", Job, 4 * KIB, false, SyncStartParams => JobId;
    /// #26 On-demand analysis (T3) of files or labels.
    AnalysisEnable = "analysis.enable", Job, 4 * KIB, false, AnalysisEnableParams => JobId;
    /// #27 Opened/focused files (T3 hint).
    AnalysisHint = "analysis.hint", Job, KIB, false, AnalysisHintParams => HintReply;
    /// #28 File changes (≤ 4 KiB per request) or a reconciliation request.
    FilesChanged = "files.changed", Job, 4 * KIB, false, FilesChangedParams => FilesChangedReply;
    /// #29 Start a user build.
    BuildStart = "build.start", Job, 4 * KIB, false, BuildStartParams => JobId;
    /// #29b Stage build patterns (≤ 4 KiB per request, ≤ 10 000 per stage).
    BuildStage = "build.stage", Job, 64, false, BuildStageParams => ();
    /// #30 Run Anything `bazel …`.
    BazelCommand = "bazel.command", Job, 4 * KIB, false, BazelCommandParams => JobId;
    /// #31 MCP `bazel_query`.
    BazelQuery = "bazel.query", Mcp, 256 * KIB, false, BazelQueryParams => QueryResult;
    /// #32 Jobs.
    JobList = "job.list", Command, 16 * KIB, false, JobListParams => Vec<JobInfo>;
    /// #33 Cancel a job (SIGINT to Bazel's process group).
    JobCancel = "job.cancel", Job, 64, false, JobRef => ();
    /// #34 Page a job's output log.
    JobOutput = "job.output", Command, 256 * KIB, false, JobOutputParams => TextPage;
    /// #35 Exported run configurations (≤ 300 per page, ≤ 1 200 in total).
    RunconfigsList = "runconfigs.list", Export, 256 * KIB, false, RunconfigsListParams => Page<ConfigSpecWire>;
    /// #36 The run configuration of one target.
    RunconfigsForTarget = "runconfigs.for_target", Interactive, 16 * KIB, false, ForTargetParams => ConfigSpecWire;
    /// #37 Poll a run's BEP (test results parsed in the daemon).
    RunBepPoll = "run.bep_poll", Poll, 256 * KIB, false, BepPollParams => RunBepPage;
    /// #38 Read an output-base file (test logs).
    OutputRead = "output.read", Command, 512 * KIB, false, OutputReadParams => TextPage;
    /// #39 Write model files.
    ModelWriteM = "model.write", Job, 4 * KIB, false, ModelWriteParams => JobId;
    /// #40 Preview `.openidea/settings.toml` changes (diff).
    ModelIdeSettingsPreview = "model.ide_settings_preview", Command, 64 * KIB, false, RootRef => Option<String>;
    /// #41 Apply `.openidea/settings.toml` changes.
    ModelApplyIdeSettings = "model.apply_ide_settings", Job, 16 * KIB, false, RootRef => WriteReport;
    /// #42 Add generated files to `.gitignore`.
    ModelAddGitignore = "model.add_gitignore", Job, 16 * KIB, false, RootRef => WriteReport;
    /// #43 Generated files and their ownership.
    ModelFiles = "model.files", Command, 16 * KIB, false, RootRef => Vec<GeneratedFile>;
    /// #46 Index one external repository (explicit action, S-21).
    IndexRepo = "index.repo", Job, 4 * KIB, false, IndexRepoParams => JobId;
    /// #44 Page a diagnostics set.
    DiagnosticsGet = "diagnostics.get", Command, 256 * KIB, false, DiagnosticsGetParams => Page<FileDiags>;
    /// #45 Suggest a project-view scope.
    ScopeSuggest = "scope.suggest", Command, 16 * KIB, false, ScopeSuggestParams => ScopeSuggestion;
    /// #47 "Configure Go" (DESIGN.md A22): `.bazelbsp/gopackagesdriver.sh` (mode 0755) and `GOPACKAGESDRIVER` +
    /// gopls `directoryFilters` in `.openidea/settings.toml`. Added after 0.1.1 (an older daemon answers `UnknownMethod`).
    ModelConfigureGo = "model.configure_go", Job, 16 * KIB, false, RootRef => WriteReport;
    /// #48 Labels among a file's owning targets and their direct dependencies whose generated code is not built
    /// (docs/DESIGN-v4-lsp.md §2.1 "Targeted build"). Added in 0.2 (an older daemon answers `UnknownMethod`).
    GensrcCheck = "gensrc.check", Editor, 16 * KIB, false, RootPathParams => Vec<String>;
    /// #49 "Build generated sources": builds exactly these labels' `gd-gensrc` (and, for annotation processing,
    /// `intellij-build`) outputs with the recorded flags, then rewrites the language-server files.
    BuildGenerated = "build.generated", Job, 4 * KIB, false, LabelsRootParams => JobId;
    /// #50 "Bazel: Run Self-Check": active checks of the language-server setup of a root (model files, coverage of a
    /// file, the Go packages driver run like gopls, headless java-analyzer/kotlin-lsp). Writes
    /// `.bazelbsp/self-check.md` and the shareable `.bazelbsp/self-check.txt` (since 0.1.5 an allow-list of status
    /// codes, numbers, tool versions and salted path hashes, first line [`SELF_CHECK_TXT_MARKER`]), then notifies.
    /// Added in 0.1.4.
    SelfCheckStart = "selfcheck.start", Job, 4 * KIB, false, SelfCheckParams => JobId;
    /// #51 Who holds the Bazel server lock of the root's output base (`<output_base>/lock`): the client's pid and
    /// command line, whether it is one of the daemon's own jobs or a gleisdreieck helper. `None` = nobody (0.2.1).
    BazelLock = "bazel.lock", Command, 16 * KIB, false, RootRef => Option<BazelLockHolder>;
    /// #52 Interrupts the Bazel client holding the root's server lock with SIGINT (Bazel stops the command; the
    /// server keeps running), after checking that `pid` still holds the lock and is a `bazel` client of this user
    /// (0.2.1). The daemon's own jobs are cancelled like `job.cancel`.
    BazelInterrupt = "bazel.interrupt", Job, 64, false, BazelInterruptParams => ();
}

/// Calls `$m! { $crate::methods::HelloM, … }` with every method type in catalogue order (for generated dispatch tables
/// and typed clients). Kept equal to [`ALL`] by a test.
#[macro_export]
macro_rules! for_each_method {
    ($m:ident) => {
        $m! {
            $crate::methods::HelloM, $crate::methods::Ping, $crate::methods::RootOpenM, $crate::methods::RootUpdate,
            $crate::methods::RootClose, $crate::methods::RootAlias, $crate::methods::EventsPollM,
            $crate::methods::Status, $crate::methods::Cancel, $crate::methods::DaemonShutdown,
            $crate::methods::DaemonLog, $crate::methods::TargetBrief, $crate::methods::TargetInfo,
            $crate::methods::LabelResolve, $crate::methods::LabelComplete, $crate::methods::LabelCompleteUi,
            $crate::methods::PackageLookup, $crate::methods::PackageTargets, $crate::methods::BuildfilePrefetch,
            $crate::methods::FileOwners, $crate::methods::FileExecutables, $crate::methods::TargetSearch,
            $crate::methods::TargetSearchQuick, $crate::methods::TreeChildren, $crate::methods::TreeReveal,
            $crate::methods::GraphEdges, $crate::methods::IndexStatsM, $crate::methods::SyncStart,
            $crate::methods::AnalysisEnable, $crate::methods::AnalysisHint, $crate::methods::FilesChanged,
            $crate::methods::BuildStart, $crate::methods::BuildStage, $crate::methods::BazelCommand,
            $crate::methods::BazelQuery, $crate::methods::JobList, $crate::methods::JobCancel,
            $crate::methods::JobOutput, $crate::methods::RunconfigsList, $crate::methods::RunconfigsForTarget,
            $crate::methods::RunBepPoll, $crate::methods::OutputRead, $crate::methods::ModelWriteM,
            $crate::methods::ModelIdeSettingsPreview, $crate::methods::ModelApplyIdeSettings,
            $crate::methods::ModelAddGitignore, $crate::methods::ModelFiles, $crate::methods::IndexRepo,
            $crate::methods::DiagnosticsGet, $crate::methods::ScopeSuggest, $crate::methods::ModelConfigureGo,
            $crate::methods::GensrcCheck, $crate::methods::BuildGenerated, $crate::methods::SelfCheckStart,
            $crate::methods::BazelLock, $crate::methods::BazelInterrupt
        }
    };
}

// ------------------------------------------------------------------------------------------------ params & replies

/// No parameters (`{}`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct NoParams {}

/// `ping` reply.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Pong {
    /// Daemon wall clock (ms since the epoch).
    pub now_ms: u64,
}

/// A root.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct RootRef {
    /// Project root.
    pub root: String,
}

/// `root.alias` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct RootAliasParams {
    /// Raw `--project` of `ensure`.
    pub project_root: String,
}

/// `root.alias` reply.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct AliasReply {
    /// Alias socket path.
    pub alias: String,
}

/// `cancel` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct CancelParams {
    /// Request ids.
    pub ids: Vec<u64>,
}

/// `daemon.shutdown` parameters (bootstrap subset).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ShutdownParams {
    /// Why.
    pub reason: ShutdownReason,
    /// Also when jobs run.
    pub force: bool,
}

/// `daemon.log` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct LogParams {
    /// Byte offset.
    pub after_offset: u64,
    /// Maximum bytes.
    pub max_bytes: u32,
}

/// Labels (≤ 64).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct LabelsParams {
    /// Labels.
    pub labels: Vec<String>,
}

/// `label.resolve` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ResolveParams {
    /// Package the labels are written in.
    pub from_pkg: String,
    /// Labels (≤ 256).
    pub labels: Vec<String>,
}

/// `label.complete*` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct CompleteParams {
    /// Typed prefix.
    pub prefix: String,
    /// Package of the file.
    pub from_pkg: String,
    /// What to complete.
    pub mode: CompleteModeWire,
    /// Kind filter.
    pub kinds: KindFilterWire,
    /// Maximum items (≤ 100).
    pub limit: u32,
}

/// `package.lookup` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct DirsParams {
    /// Workspace-relative directories (≤ 256).
    pub dirs: Vec<String>,
}

/// `package.targets` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct PackageTargetsParams {
    /// Package.
    pub pkg: String,
    /// Kind filter.
    pub filter: KindFilterWire,
    /// Page.
    pub page: PageReq,
}

/// One path.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct PathParams {
    /// Workspace-relative path.
    pub path: String,
}

/// `file.owners` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct OwnersParams {
    /// Workspace-relative paths (≤ 32).
    pub paths: Vec<String>,
    /// Also compute executables.
    pub executables: bool,
}

/// `file.executables` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ExecutablesParams {
    /// Workspace-relative path.
    pub path: String,
    /// Maximum (≤ 5).
    pub limit: u32,
}

/// `target.search*` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SearchParams {
    /// Query.
    pub query: String,
    /// Filter.
    pub filter: SearchFilterWire,
    /// Page (limit ≤ 200 / ≤ 50).
    pub page: PageReq,
}

/// `tree.children` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TreeChildrenParams {
    /// Root (scope).
    pub root: String,
    /// Node key (empty = top level).
    pub node: String,
    /// Filter.
    pub filter: TreeFilterWire,
    /// Page (≤ 500).
    pub page: PageReq,
}

/// `tree.reveal` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TreeRevealParams {
    /// Root.
    pub root: String,
    /// What to reveal.
    pub target: RevealTarget,
}

/// `graph.edges` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct GraphEdgesParams {
    /// Start label.
    pub label: String,
    /// Direction.
    pub dir: GraphDir,
    /// `gd_index::EdgeMask` bits (0 = all).
    pub kinds: u8,
    /// Depth (1–3).
    pub depth: u8,
    /// Page.
    pub page: PageReq,
}

/// `gensrc.check` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct RootPathParams {
    /// Root.
    pub root: String,
    /// Root-relative file.
    pub path: String,
}

/// `build.generated` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct LabelsRootParams {
    /// Root.
    pub root: String,
    /// Labels (≤ 64).
    pub labels: Vec<String>,
}

/// The optional grants the self-check reports by name (`SelfCheckParams::grants`); anything else is ignored in the
/// copied report.
pub const SELF_CHECK_GRANTS: [&str; 10] = [
    "project.write",
    "process:bazel",
    "process:gleisdreieck-daemon",
    "process:chmod",
    "fs.read:~/.cache/bazel",
    "lsp:java-analyzer",
    "lsp:jdtls",
    "lsp:kotlin-lsp",
    "lsp:gopls",
    "project.structure",
];

/// The language servers the self-check asks about (`lsp:<name>` grants, `SelfCheckParams::servers`).
pub const SELF_CHECK_SERVERS: [&str; 4] = ["java-analyzer", "jdtls", "kotlin-lsp", "gopls"];

/// What the checked file is: `source` (a language a Bazel target compiles), `project_view`, `build` (BUILD, `.bzl`,
/// MODULE/WORKSPACE files) or `other` (documents, configuration).
pub fn self_check_file_kind(file: &str) -> &'static str {
    // 0.2.2: files gleisdreieck or Bazel generate (`.bazelbsp/gensrc/…`, `.bazelbsp/aspects/…`, the `bazel-*`
    // convenience symlinks, jdtls' `bazel-ide-out/`) are nobody's sources.
    let file = file.trim_start_matches("./").trim_start_matches('/');
    if file.split('/').any(|c| c == ".bazelbsp") || file.split('/').next().is_some_and(|c| c.starts_with("bazel-")) {
        return "generated";
    }
    let name = file.rsplit('/').next().unwrap_or(file);
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    if ext == "bazelproject" {
        return "project_view";
    }
    if matches!(
        name,
        "BUILD" | "BUILD.bazel" | "MODULE.bazel" | "WORKSPACE" | "WORKSPACE.bazel" | "WORKSPACE.bzlmod" | "REPO.bazel"
    ) || matches!(ext, "bzl" | "bazelrc" | "star")
        || name == ".bazelrc"
    {
        return "build";
    }
    const SOURCE: [&str; 24] = [
        "java", "kt", "kts", "scala", "groovy", "go", "py", "pyi", "c", "cc", "cpp", "cxx", "h", "hh", "hpp", "hxx",
        "m", "mm", "rs", "ts", "tsx", "js", "proto", "swift",
    ];
    if SOURCE.contains(&ext) { "source" } else { "other" }
}

/// Prefix of the run line of a self-check report: `run: plugin=0.2.1 daemon=0.2.1 ran_at_ms=1797…` (0.2.1).
pub const SELF_CHECK_RUN_PREFIX: &str = "run: ";

/// `ran_at_ms` of a report's run line, if any.
pub fn self_check_ran_at_ms(report: &str) -> Option<u64> {
    let line = report.lines().find(|l| l.starts_with(SELF_CHECK_RUN_PREFIX))?;
    line.split_whitespace().find_map(|w| w.strip_prefix("ran_at_ms="))?.parse().ok()
}

/// The report with its run time as an age (`ran_at_ms=…` → `ran 7 min ago`), for showing and copying.
pub fn self_check_with_age(report: &str, now_ms: u64) -> String {
    let Some(at) = self_check_ran_at_ms(report) else { return report.to_string() };
    let secs = now_ms.saturating_sub(at) / 1000;
    let age = match secs {
        0..=119 => format!("ran {secs} s ago"),
        120..=7199 => format!("ran {} min ago", secs / 60),
        _ => format!("ran {} h ago", secs / 3600),
    };
    report.replacen(&format!("ran_at_ms={at}"), &age, 1)
}

/// Format version of the self-check reports. 2 (0.1.5): the shareable report is an allow-list with salted path
/// hashes. Reports without the current marker line (0.1.4 wrote raw names into `.bazelbsp/self-check.txt`) are never
/// copied by the plugin and are deleted by the daemon.
pub const SELF_CHECK_FORMAT: u32 = 2;

/// First line of the shareable report (`.bazelbsp/self-check.txt`), written only by the daemon's shareable renderer.
/// The plugin copies the file only when it starts with exactly this line.
pub const SELF_CHECK_TXT_MARKER: &str = "# gleisdreieck self-check: shareable report, format 2";

/// First line of the full report (`.bazelbsp/self-check.md`).
pub const SELF_CHECK_MD_MARKER: &str = "# gleisdreieck self-check: full report (stays on this machine), format 2";

/// Whether `text` (a report file's content) starts with the marker line `marker` (`SELF_CHECK_TXT_MARKER`,
/// `SELF_CHECK_MD_MARKER`), i.e. was written by this format's renderer.
pub fn self_check_report_is_current(text: &str, marker: &str) -> bool {
    text.split('\n').next().map(|l| l.trim_end_matches('\r')) == Some(marker)
}

/// `selfcheck.start` parameters: what only the plugin knows, plus the file to check.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SelfCheckParams {
    /// Root.
    pub root: String,
    /// Root-relative file to check (the focused editor's), if any.
    pub file: Option<String>,
    /// Active probes (Go driver run, headless servers); `false` = only what is on disk ("Language Support Status").
    pub active: bool,
    /// Unused since 0.1.5 (kept for the wire format): the copied report is always built from fixed codes, numbers,
    /// tool versions and hashed paths, never from names.
    pub reveal: bool,
    /// Plugin version.
    pub plugin_version: String,
    /// IDE API version / host.
    pub host: String,
    /// Optional capabilities granted (`name`), and missing (`!name`).
    pub grants: Vec<String>,
    /// Language servers as the plugin sees them (`gopls=running`, `jdtls=not running`, `kotlin-lsp=no grant`).
    pub servers: Vec<String>,
    /// The plugin's last nudge results (`kotlin-lsp intellij/reloadWorkspace: ok`).
    pub nudges: Vec<String>,
}

/// `sync.start` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SyncStartParams {
    /// Root.
    pub root: String,
    /// Mode.
    pub mode: SyncMode,
    /// User-initiated (priority only).
    pub interactive: bool,
}

/// `analysis.enable` parameters (`files` or `labels`, ≤ 256 each).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct AnalysisEnableParams {
    /// Root.
    pub root: String,
    /// Workspace-relative files.
    pub files: Vec<String>,
    /// Labels.
    pub labels: Vec<String>,
    /// Dependency mode.
    pub deps: DepsMode,
}

/// `analysis.hint` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct AnalysisHintParams {
    /// Root.
    pub root: String,
    /// Workspace-relative files (≤ 16).
    pub files: Vec<String>,
    /// Why.
    pub reason: HintReason,
}

/// `files.changed` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct FilesChangedParams {
    /// Root.
    pub root: String,
    /// Changes (≤ 4 KiB per request).
    pub changes: Vec<FileChange>,
    /// More chunks follow.
    pub more: bool,
    /// Run the §5.5.1 reconciliation instead of applying a list.
    pub reconcile: bool,
}

/// `build.start` parameters (`patterns` ≤ 100, or a staged `stage_id`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BuildStartParams {
    /// Root.
    pub root: String,
    /// Patterns.
    pub patterns: Vec<String>,
    /// Staged patterns ([`BuildStage`]).
    pub stage_id: Option<u64>,
    /// Title.
    pub title: String,
}

/// `build.stage` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BuildStageParams {
    /// Stage id (client-chosen).
    pub stage_id: u64,
    /// Patterns (≤ 4 KiB per request).
    pub patterns: Vec<String>,
}

/// `bazel.command` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BazelCommandParams {
    /// Root.
    pub root: String,
    /// Arguments after the program (≤ 512).
    pub args: Vec<String>,
    /// Title.
    pub title: String,
    /// Output channel.
    pub channel: Channel,
    /// Parse diagnostics.
    pub diagnostics: bool,
}

/// `bazel.query` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BazelQueryParams {
    /// Root.
    pub root: String,
    /// Query expression (≤ 64 KiB).
    pub expression: String,
    /// Output format.
    pub output: QueryOutput,
    /// Maximum lines (≤ 10 000).
    pub limit: u32,
    /// Timeout (≤ 2800 ms).
    pub timeout_ms: u32,
}

/// `job.list` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct JobListParams {
    /// Only this root.
    pub root: Option<String>,
}

/// A job.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct JobRef {
    /// Job id.
    pub job: JobId,
}

/// The holder of a Bazel server lock (`bazel.lock`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BazelLockHolder {
    /// The Bazel client's pid (from `<output_base>/lock`, alive).
    pub pid: u32,
    /// One of the daemon's own jobs (its title in `job_title`).
    pub ours: bool,
    /// The daemon job's title when `ours`.
    pub job_title: String,
    /// A gleisdreieck helper (`--tool_tag=gleisdreieck:…`, e.g. the Go packages driver gopls runs).
    pub helper: bool,
    /// The client's command line (`ps`), at most 300 characters; stays on this machine (never in shareable text).
    pub command: String,
    /// How long the lock has been held, when the lock file says (ms).
    pub held_ms: Option<u64>,
}

/// `bazel.interrupt` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BazelInterruptParams {
    /// Root.
    pub root: String,
    /// The pid `bazel.lock` named (must still hold the lock).
    pub pid: u32,
}

/// `job.output` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct JobOutputParams {
    /// Job id.
    pub job: JobId,
    /// Byte offset.
    pub after: u64,
    /// Maximum bytes.
    pub max_bytes: u32,
}

/// `runconfigs.list` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct RunconfigsListParams {
    /// Root.
    pub root: String,
    /// Page (≤ 300).
    pub page: PageReq,
}

/// `runconfigs.for_target` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ForTargetParams {
    /// Root.
    pub root: String,
    /// Target label.
    pub label: String,
    /// Debug port (JVM).
    pub debug_port: Option<u16>,
}

/// `run.bep_poll` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BepPollParams {
    /// Root.
    pub root: String,
    /// BEP file (under `runs_dir`).
    pub path: String,
    /// Byte offset.
    pub after: u64,
}

/// `output.read` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct OutputReadParams {
    /// Root.
    pub root: String,
    /// Absolute path under the output base / execroot / testlogs.
    pub path: String,
    /// Byte offset.
    pub offset: u64,
    /// Maximum bytes.
    pub max_bytes: u32,
}

/// `model.write` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ModelWriteParams {
    /// Root.
    pub root: String,
    /// Files.
    pub files: Vec<ModelFile>,
    /// Overwrite user-owned files.
    pub force: bool,
}

/// `index.repo` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct IndexRepoParams {
    /// Root.
    pub root: String,
    /// Repository (apparent or canonical).
    pub repo: String,
}

/// `diagnostics.get` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct DiagnosticsGetParams {
    /// Root.
    pub root: String,
    /// Set.
    pub set: DiagSet,
    /// Page.
    pub page: PageReq,
}

/// `scope.suggest` parameters.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ScopeSuggestParams {
    /// Root.
    pub root: String,
    /// Starting point.
    pub from: ScopeFrom,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn catalogue_is_complete_and_unique() {
        assert_eq!(ALL.len(), 56);
        let names: BTreeSet<&str> = ALL.iter().map(|m| m.name).collect();
        assert_eq!(names.len(), ALL.len(), "duplicate method name");
        let boot: Vec<&str> = ALL.iter().filter(|m| m.bootstrap).map(|m| m.name).collect();
        assert_eq!(boot, ["hello", "ping", "daemon.shutdown"]);
        // Editor-class replies are ≤ 16 KiB (§4.5); no reply exceeds the frame.
        for m in ALL {
            if m.class == CallClass::Editor {
                assert!(m.max_reply <= 16 * KIB, "{}", m.name);
            }
            assert!(m.max_reply as usize <= crate::MAX_FRAME - crate::HEADER_LEN, "{}", m.name);
        }
        assert_eq!(<TargetSearch as Method>::NAME, "target.search");
        assert_eq!(<FileOwners as Method>::CLASS, CallClass::Editor);
    }

    #[test]
    fn for_each_method_lists_every_type() {
        macro_rules! count {
            ($($t:path),*) => { [$(<$t as Method>::NAME),*] };
        }
        let names = crate::for_each_method!(count);
        let all: Vec<&str> = ALL.iter().map(|m| m.name).collect();
        assert_eq!(names.to_vec(), all);
    }

    #[test]
    fn self_check_markers() {
        let v = format!("format {SELF_CHECK_FORMAT}");
        assert!(SELF_CHECK_TXT_MARKER.ends_with(&v) && SELF_CHECK_MD_MARKER.ends_with(&v));
        let txt = format!("{SELF_CHECK_TXT_MARKER}\n\nbody\n");
        assert!(self_check_report_is_current(&txt, SELF_CHECK_TXT_MARKER));
        assert!(self_check_report_is_current(&format!("{SELF_CHECK_TXT_MARKER}\r\n"), SELF_CHECK_TXT_MARKER));
        assert!(!self_check_report_is_current(&txt, SELF_CHECK_MD_MARKER));
        // 0.1.4 and pre-review 0.1.5 reports, a marker that is not the first line, a different format version.
        assert!(!self_check_report_is_current("# gleisdreieck self-check\n\n", SELF_CHECK_TXT_MARKER));
        assert!(!self_check_report_is_current(&format!("x\n{SELF_CHECK_TXT_MARKER}\n"), SELF_CHECK_TXT_MARKER));
        assert!(!self_check_report_is_current(&format!(" {SELF_CHECK_TXT_MARKER}"), SELF_CHECK_TXT_MARKER));
        assert!(!self_check_report_is_current(&format!("{SELF_CHECK_TXT_MARKER}0\n"), SELF_CHECK_TXT_MARKER));
        assert!(!self_check_report_is_current("", SELF_CHECK_TXT_MARKER));
    }
}
