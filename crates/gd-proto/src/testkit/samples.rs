//! One sample value of every params, reply and event type (the source of the `fixtures/proto/<version>/` goldens).
//! Each sample is built through its method type, so a params/reply type change fails to compile here or changes a
//! golden. Several samples per method (`<method>~<variant>`) cover the variants of the data enums.

use crate::events::{ChangeScope, Event, EventFrame, EventsPage, EventsPoll};
use crate::methods::{self as m, Method};
use crate::types::*;
use crate::{ErrorCode, PROTO, RpcError};
use serde_json::Value;
use std::collections::BTreeMap;

/// A named sample: golden name (`<method>` or `<method>~<variant>`), method name, JSON.
pub type Sample = (String, &'static str, Value);

fn p<M: Method>(variant: &str, v: M::Params) -> Sample {
    (name::<M>(variant), M::NAME, serde_json::to_value(v).unwrap_or(Value::Null))
}

fn r<M: Method>(variant: &str, v: M::Reply) -> Sample {
    (name::<M>(variant), M::NAME, serde_json::to_value(v).unwrap_or(Value::Null))
}

fn name<M: Method>(variant: &str) -> String {
    if variant.is_empty() { M::NAME.to_string() } else { format!("{}~{variant}", M::NAME) }
}

fn s(x: &str) -> String {
    x.to_string()
}

/// Latency buckets with `(bucket, count)` set, trailing zeros left out (as the daemon sends them).
fn latency_buckets(set: &[(usize, u64)]) -> Vec<u64> {
    let mut v = vec![0; set.iter().map(|(i, _)| i + 1).max().unwrap_or(0)];
    for &(i, n) in set {
        if let Some(b) = v.get_mut(i) {
            *b = n;
        }
    }
    v
}

fn brief(label: &str, kind: &str, flags: u16) -> TargetBriefWire {
    TargetBriefWire {
        label: s(label),
        kind: s(kind),
        flags,
        build_file: Some(format!("{}/BUILD.bazel", label.trim_start_matches("//").split(':').next().unwrap_or(""))),
        line: Some(12),
    }
}

fn settings() -> WireSettings {
    WireSettings {
        bazel_program: s("auto"),
        sync_on_open: s("ifNeeded"),
        info_source: s("auto"),
        build_on_sync: false,
        auto_sync: s("notify"),
        write_eclipse: true,
        write_pyright: true,
        test_output: s("errors"),
        extra_flags: vec![s("--config=ci")],
        sync_flags: vec![s("--keep_going")],
        java_debug_port: 5005,
        max_run_configs: 300,
        project_view_file: s(".bazelproject"),
        file_notes: true,
        engine: s("auto"),
        idle_exit_min: 30,
        large_repo_targets: 100_000,
        target_shard_size: 1000,
        analysis_on_open: s("auto"),
        allow_bazel_shutdown: s("ask"),
        index_external_repos: false,
        query_server: s("main"),
        recent: vec![s("//app:server"), s("bz-1a2b3c")],
        generated_sources: s("auto"),
        library_jars: s("auto"),
    }
}

fn root_open() -> RootOpen {
    RootOpen {
        root: s("/src/mono/app"),
        trusted: true,
        grants: Grants { bazel: true, bazelisk: true, project_write: true, run_output: true },
        settings: settings(),
        pv_override: Some(s("tools/ide/app.bazelproject")),
        written: BTreeMap::from([(s(".classpath"), 0x1234_5678_9abc_def0), (s("pyrightconfig.json"), 42)]),
    }
}

fn job_info(job: u64, kind: JobKind, priority: Priority, started: Option<u64>) -> JobInfo {
    JobInfo {
        job,
        kind,
        title: format!("job {job}"),
        priority,
        root: s("/src/mono/app"),
        started_ms: started,
        session: 3,
    }
}

fn index_stats() -> IndexStats {
    IndexStats {
        generation: 42,
        aspect_gen: 7,
        targets: 1_000_000,
        packages: 50_000,
        files: 4_000_000,
        hint_packages: 12,
        stale_packages: 3,
        failed_packages: 1,
        external_repos: 50,
        analysed_targets: 20_000,
        built_at_ms: 1_765_000_000_000,
        commit: Some(s("0123456789abcdef0123456789abcdef01234567")),
        t1_complete: true,
        disk_bytes: 380_000_000,
        disk_budget_bytes: 1_200_000_000,
    }
}

fn status(phase: Phase, sync: SyncStatusWire) -> WorkspaceStatus {
    WorkspaceStatus {
        phase,
        text: s("Bazel: indexing 40 %"),
        tooltip: s("1 000 000 targets"),
        busy: true,
        index: index_stats(),
        running: Some(job_info(9, JobKind::Index, Priority::P2Background, Some(1_765_000_000_500))),
        queued: vec![job_info(10, JobKind::Build, Priority::P0Interactive, None)],
        bazel: BazelState {
            release: Some(s("8.2.0")),
            server_pid: Some(777),
            heap_used_mb: Some(600),
            heap_max_mb: Some(4096),
            lock_holder: Some(s("bazel build //...")),
            qob: Some(QobState {
                server_pid: Some(778),
                heap_used_mb: Some(72),
                heap_max_mb: Some(2048),
                disk_bytes: 9,
            }),
        },
        sync,
        daemon: DaemonHealth {
            rss_mb: 210,
            uptime_s: 3600,
            sessions: 2,
            version: s("3.0.0"),
            latency: vec![ClassLatency {
                class: s("editor"),
                count: 3,
                p50_us: 300,
                p99_us: 6_000,
                max_us: 5_120,
                over_3ms: 1,
                over_5ms: 1,
                buckets: latency_buckets(&[(3, 1), (4, 1), (16, 1)]),
                inbox_p99_us: 25,
                inbox_max_us: 12,
                queue_p99_us: 5_000,
                queue_max_us: 4_700,
                run_p99_us: 300,
                run_max_us: 260,
                write_p99_us: 25,
                write_max_us: 20,
            }],
        },
        lsp: Some(LspStatusWire {
            state: s("stale(options)"),
            reason: s("+--config=ci"),
            line: s("Language servers: stale(options): +--config=ci"),
            options_key: s("00000000000000ff"),
        }),
    }
}

fn page_req() -> PageReq {
    PageReq { cursor: Some(s("c:42:abc")), limit: 50 }
}

fn page<T>(items: Vec<T>) -> Page<T> {
    Page { items, next: Some(s("c:42:def")), total: Some(1234), generation: 42, restarted: false, truncated: false }
}

fn diags() -> Vec<FileDiags> {
    vec![FileDiags {
        path: s("/src/mono/app/src/Main.java"),
        diags: vec![BuildDiagWire {
            path: s("/src/mono/app/src/Main.java"),
            line: 3,
            column: Some(7),
            severity: SeverityWire::Error,
            message: s("cannot find symbol"),
            label: Some(s("//app:server")),
        }],
    }]
}

fn suites() -> SuitesWire {
    vec![TestSuiteWire {
        name: s("com.example.MainTest"),
        cases: vec![
            TestCaseWire {
                name: s("testOk"),
                class_name: Some(s("com.example.MainTest")),
                time_s: Some(0.25),
                ..Default::default()
            },
            TestCaseWire {
                name: s("testBad"),
                class_name: Some(s("com.example.MainTest")),
                time_s: Some(0.5),
                failure: Some(FailureWire {
                    message: s("expected 1"),
                    kind: Some(s("java.lang.AssertionError")),
                    details: s("at MainTest.java:9"),
                    is_error: false,
                }),
                skipped: None,
                stdout: Some(s("log line")),
                file: Some(s("app/MainTest.java")),
                line: Some(9),
            },
        ],
        suites: vec![TestSuiteWire { name: s("nested"), ..Default::default() }],
        time_s: Some(0.75),
    }]
}

fn config(id: &str, test: bool) -> ConfigSpecWire {
    ConfigSpecWire {
        id: s(id),
        name: format!("{} //app:server", if test { "test" } else { "run" }),
        args: vec![s(if test { "test" } else { "run" }), s("//app:server")],
        test,
        plugin_tests: test,
    }
}

/// Params samples (every method at least once).
pub fn requests() -> Vec<Sample> {
    let labels = m::LabelsParams { labels: vec![s("//app:server"), s("@@rules_java+//java:runtime")] };
    let search = m::SearchParams {
        query: s("serv"),
        filter: SearchFilterWire { kind: KindFilterWire::Runnable, repo: Some(String::new()), in_scope_only: true },
        page: page_req(),
    };
    let root = || m::RootRef { root: s("/src/mono/app") };
    vec![
        p::<m::HelloM>(
            "",
            Hello {
                proto: PROTO,
                client: ClientInfo {
                    kind: ClientKind::Plugin,
                    version: s("0.3.0"),
                    build_id: s("b-1234"),
                    api: s("1.21"),
                    instance: s("i-9f8e"),
                },
                resume: Some(Resume { session: 3, token: s("00112233445566778899aabbccddeeff"), after: 118 }),
                idle_exit_min: 30,
                push: false,
            },
        ),
        p::<m::Ping>("", m::NoParams {}),
        p::<m::RootOpenM>("", root_open()),
        p::<m::RootUpdate>("", root_open()),
        p::<m::RootClose>("", root()),
        p::<m::RootAlias>("", m::RootAliasParams { project_root: s("/src/mono/app") }),
        p::<m::EventsPollM>("", EventsPoll { after: 118, wait_ms: 0, max_bytes: 262_144 }),
        p::<m::Status>("", root()),
        p::<m::Cancel>("", m::CancelParams { ids: vec![11, 12] }),
        p::<m::DaemonShutdown>("", m::ShutdownParams { reason: ShutdownReason::User, force: false }),
        p::<m::DaemonLog>("", m::LogParams { after_offset: 4096, max_bytes: 65_536 }),
        p::<m::TargetBrief>("", labels.clone()),
        p::<m::TargetInfo>("", labels),
        p::<m::LabelResolve>(
            "",
            m::ResolveParams { from_pkg: s("app"), labels: vec![s(":server"), s("//lib:util"), s("Main.java")] },
        ),
        p::<m::LabelComplete>(
            "",
            m::CompleteParams {
                prefix: s("//app:se"),
                from_pkg: s("app"),
                mode: CompleteModeWire::Labels,
                kinds: KindFilterWire::Kind { kind: s("java_binary") },
                limit: 50,
            },
        ),
        p::<m::LabelCompleteUi>(
            "",
            m::CompleteParams {
                prefix: s("ap"),
                from_pkg: String::new(),
                mode: CompleteModeWire::Packages,
                kinds: KindFilterWire::Any,
                limit: 100,
            },
        ),
        p::<m::LabelCompleteUi>(
            "dirs",
            m::CompleteParams {
                prefix: s("a"),
                from_pkg: String::new(),
                mode: CompleteModeWire::Directories,
                kinds: KindFilterWire::Test,
                limit: 10,
            },
        ),
        p::<m::LabelComplete>(
            "bzl",
            m::CompleteParams {
                prefix: s("//tools:"),
                from_pkg: s("app"),
                mode: CompleteModeWire::Bzl,
                kinds: KindFilterWire::Executable,
                limit: 10,
            },
        ),
        p::<m::PackageLookup>("", m::DirsParams { dirs: vec![s("app"), s("app/src"), s("nope")] }),
        p::<m::PackageTargets>(
            "",
            m::PackageTargetsParams { pkg: s("app"), filter: KindFilterWire::Test, page: page_req() },
        ),
        p::<m::BuildfilePrefetch>("", m::PathParams { path: s("app/BUILD.bazel") }),
        p::<m::FileOwners>(
            "",
            m::OwnersParams { paths: vec![s("app/src/Main.java"), s("lib/util.py")], executables: true },
        ),
        p::<m::FileExecutables>("", m::ExecutablesParams { path: s("app/src/Main.java"), limit: 5 }),
        p::<m::TargetSearch>("", search.clone()),
        p::<m::TargetSearchQuick>("", search),
        p::<m::TreeChildren>(
            "",
            m::TreeChildrenParams {
                root: s("/src/mono/app"),
                node: s("p:app"),
                filter: TreeFilterWire { kind: KindFilterWire::Any, scope_only: true },
                page: page_req(),
            },
        ),
        p::<m::TreeReveal>(
            "",
            m::TreeRevealParams { root: s("/src/mono/app"), target: RevealTarget::Label { label: s("//app:server") } },
        ),
        p::<m::TreeReveal>(
            "file",
            m::TreeRevealParams {
                root: s("/src/mono/app"),
                target: RevealTarget::File { path: s("app/src/Main.java") },
            },
        ),
        p::<m::TreeReveal>(
            "package",
            m::TreeRevealParams { root: s("/src/mono/app"), target: RevealTarget::Package { pkg: s("app") } },
        ),
        p::<m::GraphEdges>(
            "",
            m::GraphEdgesParams { label: s("//lib:util"), dir: GraphDir::Rdeps, kinds: 3, depth: 2, page: page_req() },
        ),
        p::<m::IndexStatsM>("", m::NoParams {}),
        p::<m::SyncStart>(
            "",
            m::SyncStartParams { root: s("/src/mono/app"), mode: SyncMode::Full { build: true }, interactive: true },
        ),
        p::<m::SyncStart>(
            "quick",
            m::SyncStartParams { root: s("/src/mono/app"), mode: SyncMode::Quick, interactive: false },
        ),
        p::<m::SyncStart>(
            "paths",
            m::SyncStartParams {
                root: s("/src/mono/app"),
                mode: SyncMode::Paths { paths: vec![s("app/src")] },
                interactive: true,
            },
        ),
        p::<m::SyncStart>(
            "patterns",
            m::SyncStartParams {
                root: s("/src/mono/app"),
                mode: SyncMode::Patterns { patterns: vec![s("//app/...")] },
                interactive: true,
            },
        ),
        p::<m::SyncStart>(
            "reindex",
            m::SyncStartParams {
                root: s("/src/mono/app"),
                mode: SyncMode::Reindex { scope: ReindexScope::Packages { packages: vec![s("app")] } },
                interactive: false,
            },
        ),
        p::<m::SyncStart>(
            "reindex_all",
            m::SyncStartParams {
                root: s("/src/mono/app"),
                mode: SyncMode::Reindex { scope: ReindexScope::All },
                interactive: false,
            },
        ),
        p::<m::SyncStart>(
            "reindex_repo",
            m::SyncStartParams {
                root: s("/src/mono/app"),
                mode: SyncMode::Reindex { scope: ReindexScope::ExternalRepo { repo: s("rules_java+") } },
                interactive: false,
            },
        ),
        p::<m::AnalysisEnable>(
            "",
            m::AnalysisEnableParams {
                root: s("/src/mono/app"),
                files: vec![s("app/src/Main.java")],
                labels: vec![],
                deps: DepsMode::External,
            },
        ),
        p::<m::AnalysisEnable>(
            "labels",
            m::AnalysisEnableParams {
                root: s("/src/mono/app"),
                files: vec![],
                labels: vec![s("//app:server")],
                deps: DepsMode::SelfOnly,
            },
        ),
        p::<m::AnalysisHint>(
            "",
            m::AnalysisHintParams {
                root: s("/src/mono/app"),
                files: vec![s("app/src/Main.java")],
                reason: HintReason::Opened,
            },
        ),
        p::<m::AnalysisHint>(
            "focused",
            m::AnalysisHintParams { root: s("/src/mono/app"), files: vec![s("a.py")], reason: HintReason::Focused },
        ),
        p::<m::FilesChanged>(
            "",
            m::FilesChangedParams {
                root: s("/src/mono/app"),
                changes: vec![
                    FileChange { path: s("app/BUILD.bazel"), kind: ChangeKind::Modified },
                    FileChange { path: s("app/New.java"), kind: ChangeKind::Created },
                    FileChange { path: s("app/Old.java"), kind: ChangeKind::Deleted },
                ],
                more: true,
                reconcile: false,
            },
        ),
        p::<m::FilesChanged>(
            "reconcile",
            m::FilesChangedParams { root: s("/src/mono/app"), changes: vec![], more: false, reconcile: true },
        ),
        p::<m::BuildStart>(
            "",
            m::BuildStartParams {
                root: s("/src/mono/app"),
                patterns: vec![s("//app:server")],
                stage_id: None,
                title: s("Build //app:server"),
            },
        ),
        p::<m::BuildStart>(
            "staged",
            m::BuildStartParams {
                root: s("/src/mono/app"),
                patterns: vec![],
                stage_id: Some(5),
                title: s("Build 4 000 targets"),
            },
        ),
        p::<m::BuildStage>("", m::BuildStageParams { stage_id: 5, patterns: vec![s("//a:b"), s("//c:d")] }),
        p::<m::BazelCommand>(
            "",
            m::BazelCommandParams {
                root: s("/src/mono/app"),
                args: vec![s("build"), s("//app/...")],
                title: s("bazel build //app/..."),
                channel: Channel::BazelBuild,
                diagnostics: true,
            },
        ),
        p::<m::BazelQuery>(
            "",
            m::BazelQueryParams {
                root: s("/src/mono/app"),
                expression: s("rdeps(//..., //lib:util, 1)"),
                output: QueryOutput::LabelKind,
                limit: 10_000,
                timeout_ms: 2800,
            },
        ),
        p::<m::BazelQuery>(
            "package",
            m::BazelQueryParams {
                root: s("/src/mono/app"),
                expression: s("//app/..."),
                output: QueryOutput::Package,
                limit: 100,
                timeout_ms: 1000,
            },
        ),
        p::<m::JobList>("", m::JobListParams { root: Some(s("/src/mono/app")) }),
        p::<m::JobCancel>("", m::JobRef { job: 9 }),
        p::<m::JobOutput>("", m::JobOutputParams { job: 9, after: 1024, max_bytes: 65_536 }),
        p::<m::RunconfigsList>("", m::RunconfigsListParams { root: s("/src/mono/app"), page: page_req() }),
        p::<m::RunconfigsForTarget>(
            "",
            m::ForTargetParams { root: s("/src/mono/app"), label: s("//app:server"), debug_port: Some(5005) },
        ),
        p::<m::RunBepPoll>(
            "",
            m::BepPollParams { root: s("/src/mono/app"), path: s("/state/runs/bz-1a2b3c.json"), after: 8192 },
        ),
        p::<m::OutputRead>(
            "",
            m::OutputReadParams {
                root: s("/src/mono/app"),
                path: s("/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/testlogs/app/t/test.log"),
                offset: 0,
                max_bytes: 524_288,
            },
        ),
        p::<m::ModelWriteM>(
            "",
            m::ModelWriteParams {
                root: s("/src/mono/app"),
                files: vec![ModelFile::Eclipse, ModelFile::Pyright],
                force: false,
            },
        ),
        p::<m::ModelIdeSettingsPreview>("", root()),
        p::<m::ModelApplyIdeSettings>("", root()),
        p::<m::ModelAddGitignore>("", root()),
        p::<m::ModelFiles>("", root()),
        p::<m::ModelConfigureGo>("", root()),
        p::<m::GensrcCheck>("", m::RootPathParams { root: s("/src/mono/app"), path: s("java/com/x/Client.java") }),
        p::<m::BuildGenerated>(
            "",
            m::LabelsRootParams { root: s("/src/mono/app"), labels: vec![s("//proto:greeter_java_proto")] },
        ),
        p::<m::SelfCheckStart>(
            "",
            m::SelfCheckParams {
                root: s("/src/mono/app"),
                file: Some(s("go/app/app.go")),
                active: true,
                reveal: false,
                plugin_version: s("0.1.4"),
                host: s("1.21"),
                grants: vec![s("lsp:gopls"), s("!lsp:java-analyzer")],
                servers: vec![s("gopls=running")],
                nudges: vec![],
            },
        ),
        p::<m::BazelLock>("", m::RootRef { root: s("/src/mono/app") }),
        p::<m::BazelInterrupt>("", m::BazelInterruptParams { root: s("/src/mono/app"), pid: 3561 }),
        p::<m::IndexRepo>("", m::IndexRepoParams { root: s("/src/mono/app"), repo: s("@rules_java") }),
        p::<m::DiagnosticsGet>(
            "",
            m::DiagnosticsGetParams { root: s("/src/mono/app"), set: DiagSet::Build, page: page_req() },
        ),
        p::<m::DiagnosticsGet>(
            "sync",
            m::DiagnosticsGetParams { root: s("/src/mono/app"), set: DiagSet::Sync, page: PageReq::default() },
        ),
        p::<m::ScopeSuggest>(
            "",
            m::ScopeSuggestParams {
                root: s("/src/mono/app"),
                from: ScopeFrom::OpenFiles { files: vec![s("app/src/Main.java")] },
            },
        ),
        p::<m::ScopeSuggest>(
            "working_set",
            m::ScopeSuggestParams { root: s("/src/mono/app"), from: ScopeFrom::WorkingSet },
        ),
        p::<m::ScopeSuggest>(
            "dirs",
            m::ScopeSuggestParams { root: s("/src/mono/app"), from: ScopeFrom::Dirs { dirs: vec![s("app")] } },
        ),
    ]
}

/// Reply samples (every method at least once).
pub fn replies() -> Vec<Sample> {
    let search_page = page(vec![
        SearchHitWire { target: brief("//app:server", "java_binary", 2 | 64), score: 1, matched: vec![(6, 10)] },
        SearchHitWire { target: brief("//app:server_test", "java_test", 1 | 16), score: 2, matched: vec![(6, 10)] },
    ]);
    let events_page = {
        let raw = events().into_iter().filter_map(|e| e.to_raw().ok()).collect();
        EventsPage { events: raw, next: 133, more: true, reset: false }
    };
    let completions = CompletionsWire {
        items: vec![
            CompletionWire {
                text: s("//app:server"),
                kind: CompletionKindWire::Target,
                detail: Some(s("java_binary")),
            },
            CompletionWire { text: s("//app/sub"), kind: CompletionKindWire::Package, detail: None },
            CompletionWire { text: s("//app/dir/"), kind: CompletionKindWire::Directory, detail: None },
            CompletionWire { text: s("@rules_java"), kind: CompletionKindWire::Repo, detail: None },
            CompletionWire { text: s("//tools:defs.bzl"), kind: CompletionKindWire::BzlFile, detail: None },
        ],
        complete: false,
    };
    let text = TextPage { text: s("INFO: Analyzed 3 targets\n"), next: 8192, eof: false };
    let report = WriteReport {
        written: vec![s(".classpath")],
        skipped_user_owned: vec![s(".project")],
        unchanged: vec![s("pyrightconfig.json")],
    };
    vec![
        r::<m::HelloM>(
            "",
            HelloReply {
                proto: PROTO,
                daemon: DaemonInfo {
                    version: s("3.0.0"),
                    build_id: s("b-1234"),
                    pid: 4242,
                    started_ms: 1_765_000_000_000,
                    workspace: s("/src/mono"),
                    state_dir: s("/Users/u/.cache/gleisdreieck/ws/0123456789abcdef"),
                    runs_dir: s("/Users/u/.cache/gleisdreieck/ws/0123456789abcdef/runs"),
                    host_id: s("4C4C4544-0042-3510-8051-B4C04F4E3732"),
                    index_format: 2,
                    features: vec![s("graph.edges"), s("index.repo")],
                    upgrade_pending: false,
                    env_path: s("/usr/local/bin:/usr/bin:/bin"),
                    env_hash: 0xfeed_beef,
                },
                session: 3,
                resume_token: s("00112233445566778899aabbccddeeff"),
                resumed: true,
                generation: 42,
                ev: 118,
                limits: WireLimits { max_frame: 1 << 20, max_inflight: 16, max_files_changed: 2000, max_unacked: 4096 },
            },
        ),
        r::<m::Ping>("", m::Pong { now_ms: 1_765_000_000_123 }),
        r::<m::RootOpenM>(
            "",
            RootState {
                root: s("/src/mono/app"),
                workspace_rel: s("app/"),
                status: status(Phase::Indexing { done: 20_000, total: Some(50_000) }, SyncStatusWire::NeverSynced),
                generation: 42,
                src_exts: vec![s("java"), s("py"), s("go")],
                bazel: Some(BazelProgram {
                    path: s("/opt/homebrew/bin/bazel"),
                    blake3: s("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"),
                    changed_since_first_use: false,
                }),
            },
        ),
        r::<m::RootUpdate>(
            "",
            RootState {
                root: s("/src/mono/app"),
                workspace_rel: String::new(),
                status: status(Phase::Ready, SyncStatusWire::Synced { at_ms: 1_765_000_000_000, partial: true }),
                generation: 43,
                src_exts: vec![],
                bazel: None,
            },
        ),
        r::<m::RootClose>("", ()),
        r::<m::RootAlias>("", m::AliasReply { alias: s("/Users/u/.cache/gleisdreieck/run/9f8e7d6c5b4a.sock") }),
        r::<m::EventsPollM>("", events_page),
        r::<m::Status>("", status(Phase::Syncing { shard: 2, shards: 5 }, SyncStatusWire::Syncing)),
        r::<m::Status>("starting", status(Phase::Starting, SyncStatusWire::OutOfDate)),
        r::<m::Status>("opening", status(Phase::OpeningIndex, SyncStatusWire::Failed { msg: s("exit 1") })),
        r::<m::Status>("walking", status(Phase::Walking, SyncStatusWire::NeverSynced)),
        r::<m::Status>("degraded", status(Phase::Degraded { reason: s("qob OOM") }, SyncStatusWire::NeverSynced)),
        r::<m::Cancel>("", ()),
        r::<m::DaemonShutdown>("", ()),
        r::<m::DaemonLog>("", text.clone()),
        r::<m::TargetBrief>("", vec![Some(brief("//app:server", "java_binary", 2)), None]),
        r::<m::TargetInfo>(
            "",
            vec![
                Some(TargetWire {
                    summary: TargetSummaryWire {
                        label: s("//app:server"),
                        kind: s("java_binary"),
                        is_test: false,
                        is_executable: true,
                        tags: vec![s("manual")],
                        langs: vec![s("Java")],
                        srcs: vec![s("app/src/Main.java")],
                        main_class: Some(s("com.example.Main")),
                        test_class: None,
                        main_file: None,
                        build_file: Some(s("app/BUILD.bazel")),
                        build_line: Some(12),
                        external: false,
                        source: s("query"),
                    },
                    flags: 2 | 4,
                    deps: 8,
                    rdeps: 1,
                    generator: Some((s("server"), s("java_service"))),
                }),
                None,
            ],
        ),
        r::<m::LabelResolve>(
            "",
            vec![
                ResolutionWire::Target { kind: s("java_binary"), flags: 2 },
                ResolutionWire::File,
                ResolutionWire::Output,
                ResolutionWire::Package,
                ResolutionWire::Missing,
                ResolutionWire::Unknown,
            ],
        ),
        r::<m::LabelComplete>("", completions.clone()),
        r::<m::LabelCompleteUi>("", completions),
        r::<m::PackageLookup>(
            "",
            vec![
                DirStateWire::Package { build_file: s("app/BUILD.bazel") },
                DirStateWire::Dir { has_packages_below: true },
                DirStateWire::Missing,
                DirStateWire::Unknown,
            ],
        ),
        r::<m::PackageTargets>(
            "",
            page(vec![brief("//app:server", "java_binary", 2), brief("//app:lib", "java_library", 0)]),
        ),
        r::<m::BuildfilePrefetch>(
            "",
            BuildFileFacts {
                pkg: s("app"),
                labels: vec![
                    (s(":lib"), ResolutionWire::Target { kind: s("java_library"), flags: 0 }),
                    (s("//nope:x"), ResolutionWire::Missing),
                ],
                loads: vec![(s("//tools:defs.bzl"), true), (s("//tools:gone.bzl"), false)],
                generation: 42,
            },
        ),
        r::<m::FileOwners>(
            "",
            vec![OwnersWire {
                path: s("app/src/Main.java"),
                direct: vec![brief("//app:lib", "java_library", 64)],
                executables: vec![brief("//app:server", "java_binary", 2 | 64)],
                in_scope: true,
                analysed: false,
            }],
        ),
        r::<m::FileExecutables>("", vec![brief("//app:server", "java_binary", 2)]),
        r::<m::TargetSearch>("", search_page.clone()),
        r::<m::TargetSearchQuick>(
            "",
            Page { restarted: true, truncated: false, next: None, total: None, ..search_page },
        ),
        r::<m::TreeChildren>(
            "",
            page(vec![
                TreeNodeWire {
                    key: s("tb://app:server"),
                    label: s("server"),
                    kind: TreeKindWire::Binary,
                    expandable: false,
                    count: None,
                    flags: 2,
                },
                TreeNodeWire {
                    key: s("tt://app:server_test"),
                    label: s("server_test"),
                    kind: TreeKindWire::Test,
                    expandable: false,
                    count: None,
                    flags: 1,
                },
                TreeNodeWire {
                    key: s("tl://app:lib"),
                    label: s("lib"),
                    kind: TreeKindWire::Other,
                    expandable: false,
                    count: None,
                    flags: 0,
                },
                TreeNodeWire {
                    key: s("p:app/sub"),
                    label: s("sub"),
                    kind: TreeKindWire::Package,
                    expandable: true,
                    count: Some(12),
                    flags: 0,
                },
                TreeNodeWire {
                    key: s("d:app/dir"),
                    label: s("dir"),
                    kind: TreeKindWire::Dir,
                    expandable: true,
                    count: Some(3),
                    flags: 0,
                },
                TreeNodeWire {
                    key: s("r:rules_java+"),
                    label: s("@rules_java"),
                    kind: TreeKindWire::Repo,
                    expandable: true,
                    count: None,
                    flags: 32,
                },
                TreeNodeWire {
                    key: s("m:app#500"),
                    label: s("more…"),
                    kind: TreeKindWire::More,
                    expandable: true,
                    count: Some(700),
                    flags: 0,
                },
            ]),
        ),
        r::<m::TreeReveal>("", vec![s("d:app"), s("p:app"), s("tb://app:server")]),
        r::<m::GraphEdges>(
            "",
            Page {
                truncated: true,
                total: None,
                ..page(vec![
                    EdgeRowWire { from: s("//app:lib"), to: s("//lib:util"), depth: 1, kind: EdgeKindWire::Compile },
                    EdgeRowWire { from: s("//app:server"), to: s("//app:lib"), depth: 2, kind: EdgeKindWire::Runtime },
                    EdgeRowWire { from: s("//app:t"), to: s("//lib:util"), depth: 1, kind: EdgeKindWire::Data },
                    EdgeRowWire { from: s("//app:x"), to: s("//lib:util"), depth: 1, kind: EdgeKindWire::Exports },
                    EdgeRowWire { from: s("//app:y"), to: s("//lib:util"), depth: 1, kind: EdgeKindWire::Other },
                ])
            },
        ),
        r::<m::IndexStatsM>("", index_stats()),
        r::<m::SyncStart>("", 9),
        r::<m::AnalysisEnable>("", 10),
        r::<m::AnalysisHint>(
            "",
            HintReply { in_scope: vec![s("a.java")], analysed: vec![s("b.java")], queued: vec![s("c.java")] },
        ),
        r::<m::FilesChanged>("", FilesChangedReply { affected_packages: 2, full: false }),
        r::<m::BuildStart>("", 11),
        r::<m::BuildStage>("", ()),
        r::<m::BazelCommand>("", 12),
        r::<m::BazelQuery>(
            "",
            QueryResult { lines: vec![s("java_library rule //lib:util")], truncated: false, exit: 0 },
        ),
        r::<m::JobList>(
            "",
            vec![
                job_info(9, JobKind::QuickSync, Priority::P1Incremental, Some(1)),
                job_info(10, JobKind::Sync, Priority::P2Background, None),
                job_info(11, JobKind::PartialSync, Priority::P0Interactive, None),
                job_info(12, JobKind::Command, Priority::P0Interactive, None),
                job_info(13, JobKind::Gazelle, Priority::P0Interactive, None),
                job_info(14, JobKind::ModelWrite, Priority::P1Incremental, None),
                job_info(15, JobKind::Analysis, Priority::P1Incremental, None),
                job_info(16, JobKind::Query, Priority::P0Interactive, None),
            ],
        ),
        r::<m::JobCancel>("", ()),
        r::<m::JobOutput>("", TextPage { eof: true, ..text.clone() }),
        r::<m::RunconfigsList>("", page(vec![config("bz-1a2b3c", false), config("bz-4d5e6f", true)])),
        r::<m::RunconfigsForTarget>("", config("bz-1a2b3c", false)),
        r::<m::RunBepPoll>(
            "",
            RunBepPage {
                results: vec![TestResultWire {
                    label: s("//app:server_test"),
                    status: s("FAILED"),
                    shard: 0,
                    run: 1,
                    attempt: 1,
                    xml: Some(suites()),
                }],
                diags: diags(),
                finished: true,
                next: 16_384,
            },
        ),
        r::<m::OutputRead>("", text),
        r::<m::ModelWriteM>("", 13),
        r::<m::ModelIdeSettingsPreview>("", Some(s("--- a\n+++ b\n"))),
        r::<m::ModelIdeSettingsPreview>("none", None),
        r::<m::ModelApplyIdeSettings>("", report.clone()),
        r::<m::ModelAddGitignore>("", report.clone()),
        r::<m::ModelConfigureGo>("", report),
        r::<m::GensrcCheck>("", vec![s("//java/apt:values")]),
        r::<m::BuildGenerated>("", 21),
        r::<m::SelfCheckStart>("", 22),
        r::<m::BazelLock>(
            "",
            Some(m::BazelLockHolder {
                pid: 3561,
                ours: false,
                job_title: String::new(),
                helper: false,
                command: s("bazel build //svc/..."),
                held_ms: Some(65_000),
            }),
        ),
        r::<m::BazelInterrupt>("", ()),
        r::<m::ModelFiles>(
            "",
            vec![
                GeneratedFile { path: s(".classpath"), owned: true, hash: 0x1234_5678_9abc_def0 },
                GeneratedFile { path: s(".project"), owned: false, hash: 0 },
            ],
        ),
        r::<m::IndexRepo>("", 14),
        r::<m::DiagnosticsGet>("", page(diags())),
        r::<m::ScopeSuggest>(
            "",
            ScopeSuggestion {
                view_text: s("directories:\n  app\n\nderive_targets_from_directories: true\n"),
                targets_estimate: 1200,
                closure_estimate: 18_000,
            },
        ),
    ]
}

/// One event frame of every event kind (seq 101…).
pub fn events() -> Vec<EventFrame> {
    let root = Some(s("/src/mono/app"));
    let evs = vec![
        (
            None,
            Event::Status {
                text: s("Bazel: ready"),
                tooltip: s("1 000 000 targets"),
                phase: Phase::Ready,
                busy: false,
            },
        ),
        (
            root.clone(),
            Event::Notify {
                level: Level::Warning,
                title: s("Bazel"),
                body: s("The last Bazel sync was interrupted"),
                actions: vec![UiAction { label: s("Resume"), command: s("sync"), arg: Some(s("/src/mono/app")) }],
                key: Some(s("interrupted")),
            },
        ),
        (
            root.clone(),
            Event::Output {
                channel: Channel::Bazel,
                job: Some(9),
                text: s("INFO: Build completed\n"),
                truncated: true,
            },
        ),
        (root.clone(), Event::Diagnostics { set: DiagSet::Sync, files: diags(), replace: true, part: 1, parts: 2 }),
        (
            None,
            Event::IndexChanged { generation: 43, scope: ChangeScope::Packages { packages: vec![s("app"), s("lib")] } },
        ),
        (None, Event::IndexChanged { generation: 44, scope: ChangeScope::All }),
        (root.clone(), Event::RunConfigsChanged { generation: 44 }),
        (root.clone(), Event::FileNotes { unsynced: vec![s("/src/mono/app/new/X.java")] }),
        (None, Event::JobStarted { job: 9, kind: JobKind::Build, title: s("Build //app:server"), owner_session: 3 }),
        (None, Event::JobProgress { job: 9, phase: s("analysing"), done: 120, total: Some(400) }),
        (None, Event::JobProgress { job: 10, phase: s("loading"), done: 1, total: None }),
        (None, Event::JobFinished { job: 9, kind: JobKind::Build, ok: true, outcome: Outcome::Complete }),
        (None, Event::JobFinished { job: 10, kind: JobKind::Sync, ok: false, outcome: Outcome::Partial { errors: 3 } }),
        (None, Event::JobFinished { job: 11, kind: JobKind::QuickSync, ok: true, outcome: Outcome::QueryOnly }),
        (None, Event::JobFinished { job: 12, kind: JobKind::Sync, ok: false, outcome: Outcome::TooLarge }),
        (None, Event::JobFinished { job: 13, kind: JobKind::Index, ok: false, outcome: Outcome::Cancelled }),
        (
            None,
            Event::JobFinished {
                job: 14,
                kind: JobKind::Analysis,
                ok: false,
                outcome: Outcome::Failed { msg: s("exit 1") },
            },
        ),
        (root.clone(), Event::AnalysisReady { aspect_gen: 8, files: vec![s("app/src/Main.java")] }),
        (
            root.clone(),
            Event::ModelWritten { files: vec![WrittenFile { path: s(".classpath"), hash: 0x1234_5678_9abc_def0 }] },
        ),
        (None, Event::Restarting { reason: s("upgrade") }),
        (root, Event::Overflow { dropped: 17 }),
        (
            None,
            Event::Notify {
                level: Level::Error,
                title: s("Bazel"),
                body: s("Index failed"),
                actions: vec![],
                key: None,
            },
        ),
        (None, Event::Notify { level: Level::Info, title: s("Bazel"), body: s("ok"), actions: vec![], key: None }),
        (None, Event::Output { channel: Channel::BazelBuild, job: None, text: s("x"), truncated: false }),
        (None, Event::Diagnostics { set: DiagSet::Build, files: vec![], replace: false, part: 1, parts: 1 }),
    ];
    evs.into_iter().enumerate().map(|(i, (root, ev))| EventFrame { seq: 101 + i as u64, root, ev }).collect()
}

/// Error-response samples (one per error code).
pub fn errors() -> Vec<(String, RpcError)> {
    [
        ErrorCode::UnknownMethod,
        ErrorCode::BadParams,
        ErrorCode::NotReady,
        ErrorCode::Busy,
        ErrorCode::Deadline,
        ErrorCode::Cancelled,
        ErrorCode::TooLarge,
        ErrorCode::Denied,
        ErrorCode::Untrusted,
        ErrorCode::NotFound,
        ErrorCode::Version,
        ErrorCode::Internal,
    ]
    .into_iter()
    .map(|c| {
        let name = serde_json::to_value(&c).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        let retry = matches!(c, ErrorCode::Busy | ErrorCode::NotReady).then_some(250);
        (name.clone(), RpcError { code: c, msg: format!("sample {name}"), retry_ms: retry })
    })
    .collect()
}
