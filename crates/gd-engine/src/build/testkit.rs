//! Test helpers shared by the WP11c test modules (`build`, `changes`, `model_write`, `runconfigs`).

use crate::fake::{FAKE_DATA, FAKE_EXEC_ROOT, FAKE_OUTPUT_BASE, FAKE_WORKSPACE, FakeIo, Transcript};
use crate::persist::{self, Meta, keys, names};
use crate::{DiagSet, Effect, Engine, FileDiags, HostIo, JobKind, Level, ProjectState, Settings, UiAction};
use gd_index::{IndexSource, TargetIndex, TargetSummary};
use gd_sync::model::ProjectModel;
use gd_sync::snapshot::{Outcome, SNAPSHOT_VERSION, ShardWriter, SyncSnapshot};

/// The project root (= workspace root) of the tests.
pub(crate) const ROOT: &str = FAKE_WORKSPACE;
/// The WP12a recording of ws-multilang (Bazel 8.2.0).
pub(crate) const REC_MULTI: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/recorded/bazel-8.2.0/ws-multilang");

/// `persist::root_hash(ROOT)`.
pub(crate) fn h() -> String {
    persist::root_hash(ROOT)
}

/// A recorded transcript of `rec` with its `writes` contents loaded (FakeIo's loader semantics).
pub(crate) fn transcript(rec: &str, name: &str) -> Transcript {
    let text = std::fs::read_to_string(format!("{rec}/transcripts/{name}")).unwrap();
    let mut t: Transcript = serde_json::from_str(&text).unwrap();
    t.name = name.to_string();
    for w in &mut t.writes {
        if w.text.is_none()
            && let Some(f) = &w.file
        {
            w.text = Some(std::fs::read_to_string(format!("{rec}/{f}")).unwrap());
        }
    }
    t
}

/// `bazel info` stdout for the fake host.
pub(crate) fn info_stdout() -> String {
    format!(
        "release: release 8.2.0\nexecution_root: {FAKE_EXEC_ROOT}\noutput_base: {FAKE_OUTPUT_BASE}\nworkspace: \
         {FAKE_WORKSPACE}\nbazel-bin: {FAKE_EXEC_ROOT}/bazel-out/k8-fastbuild/bin\nbazel-testlogs: \
         {FAKE_EXEC_ROOT}/bazel-out/k8-fastbuild/testlogs\noutput_path: {FAKE_EXEC_ROOT}/bazel-out\n\
         starlark-semantics: StarlarkSemantics{{}}\n"
    )
}

/// A `bazel info` transcript.
pub(crate) fn info_transcript() -> Transcript {
    Transcript::simple(&["info", "release"], &info_stdout(), "", 0)
}

/// A BEP JSON file with only a `finished` event of `code`.
pub(crate) fn bep_finished(code: i32, name: &str) -> String {
    format!(
        r#"{{"id":{{"buildFinished":{{}}}},"finished":{{"exitCode":{{"name":"{name}","code":{code}}}}},"lastMessage":true}}"#
    ) + "\n"
}

/// A build transcript (`build --tool_tag=…`) with `stderr`, exit `code` and a BEP file `bep`.
pub(crate) fn build_transcript(stderr: &str, code: i32, bep: &str) -> Transcript {
    Transcript::simple(&["build", "--tool_tag="], "", stderr, code).write_from_arg("--build_event_json_file", bep)
}

/// A target summary with a BUILD location.
pub(crate) fn target(label: &str, kind: &str, build: &str, line: u32, srcs: &[&str]) -> TargetSummary {
    let mut t = TargetSummary::new(label, kind, IndexSource::Query);
    t.build_file = Some(build.to_string());
    t.build_line = Some(line);
    t.srcs = srcs.iter().map(|s| s.to_string()).collect();
    t
}

/// The index of the synced test project.
pub(crate) fn sample_index() -> TargetIndex {
    let mut idx = TargetIndex::default();
    idx.targets.push(target("//app:lib", "java_library", "app/BUILD.bazel", 3, &["app/src/main/java/a/A.java"]));
    idx.targets.push(target("//app:app_test", "java_test", "app/BUILD.bazel", 9, &["app/src/test/java/a/ATest.java"]));
    idx.targets.push(target("//broken:fails", "genrule", "broken/BUILD", 4, &[]));
    idx.finish();
    idx
}

/// A snapshot of the test project with `model`.
pub(crate) fn snapshot(model: ProjectModel, outcome: Outcome) -> SyncSnapshot {
    SyncSnapshot {
        version: SNAPSHOT_VERSION,
        created_ms: 0,
        bazel: gd_bazel_cli::parse_info(&info_stdout()).unwrap(),
        repo_mapping: ProjectState::new(ROOT).repo_mapping,
        rule_sets: Vec::new(),
        scope: gd_sync::scope::SyncScope::Full { build: false },
        outcome,
        model,
        summaries: Vec::new(),
        roots: Vec::new(),
        config: None,
    }
}

/// Stores a committed sync (meta, one snapshot shard, index) as a previous session would have left it.
pub(crate) fn commit_sync(io: &mut FakeIo, model: ProjectModel, outcome: Outcome, index: &TargetIndex) {
    let h = h();
    let snap = snapshot(model, outcome.clone());
    let mut w = ShardWriter::new(1 << 20);
    let mut n = 0;
    while let Some(shard) = w.next_shard(&snap) {
        io.write_data(&names::snap(&h, n), &shard).unwrap();
        n += 1;
    }
    io.write_data(&names::index(&h), &persist::index_to_json(index)).unwrap();
    let mut meta = Meta::load(io, ROOT).unwrap_or_else(|| Meta::new(ROOT));
    meta.last_sync_ms = Some(0);
    meta.outcome = Some(outcome);
    meta.snapshot_version = SNAPSHOT_VERSION;
    meta.snapshot_shards = n;
    meta.bazel_release = Some("8.2.0".into());
    meta.save(io).unwrap();
}

/// A model with a Kotlin module (kotlin-lsp `workspace.json`) on top of [`sample_model`].
pub(crate) fn sample_kotlin_model() -> ProjectModel {
    use gd_sync::model::{JvmModule, KotlinOpts};
    let mut m = sample_model();
    if let Some(j) = m.java.as_mut() {
        j.kotlin_present = true;
        j.modules = vec![JvmModule {
            name: "app".into(),
            roots: vec!["app/src/main/java".into()],
            libraries: vec!["guava".into()],
            kotlin: Some(KotlinOpts { language_version: Some("2.1".into()), ..Default::default() }),
            ..Default::default()
        }];
    }
    m.warnings = vec!["2 libraries are on the classpath in more than one version".into()];
    m
}

/// A model with a Java source root, a library and a Python path.
pub(crate) fn sample_model() -> ProjectModel {
    use gd_sync::model::{JvmLibrary, JvmModel, PyModel, SourceRoot};
    ProjectModel {
        java: Some(JvmModel {
            source_roots: vec![
                SourceRoot { path: "app/src/main/java".into(), test: false, excluding: Vec::new(), generated: false },
                SourceRoot { path: "app/src/test/java".into(), test: true, excluding: Vec::new(), generated: false },
            ],
            libraries: vec![JvmLibrary {
                name: "guava".into(),
                class_jar: format!("{FAKE_OUTPUT_BASE}/external/maven/guava.jar"),
                source_jar: Some(format!("{FAKE_OUTPUT_BASE}/external/maven/guava-sources.jar")),
                ..Default::default()
            }],
            java_level: Some("21".into()),
            jdk_home: Some("/jdk/21".into()),
            kotlin_present: false,
            modules: Vec::new(),
        }),
        python: Some(PyModel {
            extra_paths: vec!["python/libs".into(), "bazel-bin".into()],
            interpreter: Some("/usr/bin/python3".into()),
            exclude: Vec::new(),
        }),
        go: None,
        excluded_dirs: vec!["experimental".into()],
        warnings: Vec::new(),
        go_driver: None,
    }
}

/// An engine that has preloaded the committed sync of [`commit_sync`].
pub(crate) fn synced_engine(io: &mut FakeIo) -> Engine {
    let mut e = Engine::new();
    assert!(e.preload(io, ROOT, 1_000));
    e
}

/// The project-view and MODULE files of a minimal workspace.
pub(crate) fn add_workspace(io: &mut FakeIo) {
    io.add_project_file(ROOT, "MODULE.bazel", "module(name = \"w\")\n");
}

/// Normalised JSONL of effects: paths → placeholders, durations → `<T>`.
pub(crate) fn jsonl(effects: &[Effect]) -> String {
    let mut out = String::new();
    for e in effects {
        let line = serde_json::to_string(e).unwrap();
        out.push_str(&normalise(&line));
        out.push('\n');
    }
    out
}

fn normalise(s: &str) -> String {
    let s = s
        .replace(FAKE_DATA, "$DATA")
        .replace(FAKE_EXEC_ROOT, "$EXEC_ROOT")
        .replace(FAKE_OUTPUT_BASE, "$OUTPUT_BASE")
        .replace(FAKE_WORKSPACE, "$WORKSPACE")
        .replace(env!("CARGO_PKG_VERSION"), "<VER>");
    // Durations: "after 1.5 s", "OK (850 ms)", "in 2 min 5 s".
    let mut out = String::new();
    let mut rest = s.as_str();
    loop {
        let next = ["after ", "OK (", "in "]
            .iter()
            .filter_map(|m| rest.find(m).map(|i| (i, m.len())))
            .filter(|(i, l)| rest.get(i + l..).is_some_and(|t| t.starts_with(|c: char| c.is_ascii_digit())))
            .min();
        let Some((i, l)) = next else { break };
        let (head, tail) = rest.split_at(i + l);
        out.push_str(head);
        let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == ' ')).unwrap_or(tail.len());
        out.push_str("<T>");
        rest = tail.get(end..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// Titles of notifications.
pub(crate) fn notifications(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Notify { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect()
}

/// The notification with `title`: `(level, body, actions)`.
pub(crate) fn notification(effects: &[Effect], title: &str) -> Option<(Level, String, Vec<UiAction>)> {
    effects.iter().find_map(|e| match e {
        Effect::Notify { title: t, level, body, actions, .. } if t == title => {
            Some((*level, body.clone(), actions.clone()))
        }
        _ => None,
    })
}

/// Status texts.
pub(crate) fn statuses(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Status { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// `(kind, ok)` of finished jobs.
pub(crate) fn finished(effects: &[Effect]) -> Vec<(JobKind, bool)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::JobFinished { kind, ok, .. } => Some((*kind, *ok)),
            _ => None,
        })
        .collect()
}

/// Every `DiagSet::Build` publication (all are `replace`).
pub(crate) fn build_diags(effects: &[Effect]) -> Vec<Vec<FileDiags>> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Diagnostics { set: DiagSet::Build, files, replace, .. } => {
                assert!(*replace, "build diagnostics always replace the set");
                Some(files.clone())
            }
            _ => None,
        })
        .collect()
}

/// All output text.
pub(crate) fn outputs(effects: &[Effect]) -> String {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Output { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Ticks until the root is idle.
pub(crate) fn run(io: &mut FakeIo, e: &mut Engine, s: &Settings) -> Vec<Effect> {
    io.run_until_idle(e, ROOT, s, 400)
}

/// Every spawned handle was released and none is live.
pub(crate) fn assert_clean(io: &FakeIo) {
    assert!(io.live_handles().is_empty(), "live handles: {:?}", io.live_handles());
    let mut spawned: Vec<u32> = io.spawned().iter().map(|s| s.id).collect();
    let mut released = io.released().to_vec();
    spawned.sort_unstable();
    released.sort_unstable();
    assert_eq!(spawned, released);
}

/// Stored meta of the test root.
pub(crate) fn stored_meta(io: &FakeIo) -> Meta {
    Meta::parse(ROOT, io.storage_value(&keys::meta(&h())).unwrap()).unwrap()
}

/// Adds every UTF-8 file of `dir` below `root` (Bazel convenience symlinks and `.git` skipped).
pub(crate) fn add_tree(io: &mut FakeIo, root: &str, dir: &str) {
    fn walk(io: &mut FakeIo, root: &str, base: &std::path::Path, dir: &std::path::Path) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if name.starts_with("bazel-") || name == ".git" || name.starts_with(".e2e") {
                continue;
            }
            if p.is_dir() {
                walk(io, root, base, &p);
            } else if let Ok(text) = std::fs::read_to_string(&p) {
                let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                io.add_project_file(root, &rel, &text);
            }
        }
    }
    walk(io, root, std::path::Path::new(dir), std::path::Path::new(dir));
}
