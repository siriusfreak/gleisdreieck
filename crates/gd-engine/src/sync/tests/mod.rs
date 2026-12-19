//! WP11b scenario tests over `FakeIo` (DESIGN §2.4.13 goldens, WP11b acceptance). Recorded transcripts come from
//! `fixtures/recorded/bazel-8.2.0/ws-minimal` (WP12a); hand-written ones cover the failure paths.

mod flows;
mod review;
mod scenarios;
mod timeouts;

use crate::fake::{FAKE_DATA, FAKE_EXEC_ROOT, FAKE_OUTPUT_BASE, FAKE_WORKSPACE, FakeIo, Transcript};
use crate::persist::{self, Meta, keys, names};
use crate::{Effect, Engine, JobKind, Settings};
use std::path::Path;

pub(super) const ROOT: &str = FAKE_WORKSPACE;
pub(super) const REC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/recorded/bazel-8.2.0/ws-minimal");
const WS_MINIMAL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/ws-minimal");

pub(super) fn h() -> String {
    persist::root_hash(ROOT)
}

pub(super) fn settings() -> Settings {
    // The recorded transcripts have no library-jar build (0.2.2 `libraryJars`; its own tests turn it on).
    Settings { library_jars: "off".into(), ..Settings::default() }
}

/// Adds every UTF-8 file of `dir` below `root` (Bazel convenience symlinks and `.git` skipped).
pub(super) fn add_tree(io: &mut FakeIo, root: &str, dir: &str) {
    fn walk(io: &mut FakeIo, root: &str, base: &Path, dir: &Path) {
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
    walk(io, root, Path::new(dir), Path::new(dir));
}

/// A recorded file of the ws-minimal recording.
pub(super) fn rec(name: &str) -> String {
    std::fs::read_to_string(format!("{REC}/{name}")).unwrap()
}

/// A recorded transcript with its `writes` contents loaded (FakeIo's loader semantics).
pub(super) fn transcript(name: &str) -> Transcript {
    let mut t: Transcript = serde_json::from_str(&rec(&format!("transcripts/{name}"))).unwrap();
    t.name = name.to_string();
    for w in &mut t.writes {
        if w.text.is_none()
            && let Some(f) = &w.file
        {
            w.text = Some(rec(f));
        }
    }
    t
}

/// FakeIo with the ws-minimal sources, the fake model, `fs.read` on the output base and the given transcripts.
pub(super) fn io_with(transcripts: &[&str]) -> FakeIo {
    let mut io = FakeIo::new();
    add_tree(&mut io, ROOT, WS_MINIMAL);
    io.grant(super::FAKE_MODEL_CAPABILITY);
    io.grant(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    for t in transcripts {
        io.push_transcript(transcript(t));
    }
    io
}

/// The full-sync sequence of a fresh session with `.bazelbsp/` present: info, probe, query (exit 0), mod dump (the
/// module dependencies come from MODULE.bazel), then `build` (the sync build) and the `show_repo` of S8a.
pub(super) fn full_sync_io(build: Transcript) -> FakeIo {
    let mut io = io_with(&["01-info.json", "02-build.json", "07-query.json", "04-mod.json"]);
    io.push_transcript(build);
    io.push_transcript(transcript("09-mod.json"));
    io
}

/// Runs ticks until the root is idle; all effects.
pub(super) fn run(io: &mut FakeIo, e: &mut Engine, root: &str) -> Vec<Effect> {
    io.run_until_idle(e, root, &settings(), 2_000)
}

pub(super) fn finished(effects: &[Effect]) -> Vec<(JobKind, bool)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::JobFinished { kind, ok, .. } => Some((*kind, *ok)),
            _ => None,
        })
        .collect()
}

pub(super) fn statuses(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Status { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn last_status(effects: &[Effect]) -> (String, String) {
    effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::Status { text, tooltip, .. } => Some((text.clone(), tooltip.clone())),
            _ => None,
        })
        .unwrap_or_default()
}

pub(super) fn notifications(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Notify { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn outputs(effects: &[Effect]) -> String {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Output { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// The last `Diagnostics { set: Sync }` effect's files `(path, [(line, message)])`.
/// `(path, [(line, message)])` per file.
pub(super) type FileLines = Vec<(String, Vec<(u32, String)>)>;

pub(super) fn sync_diags(effects: &[Effect]) -> Option<FileLines> {
    effects.iter().rev().find_map(|e| match e {
        Effect::Diagnostics { set: crate::DiagSet::Sync, files, .. } => Some(
            files
                .iter()
                .map(|f| (f.path.clone(), f.diags.iter().map(|d| (d.line, d.message.clone())).collect()))
                .collect(),
        ),
        _ => None,
    })
}

pub(super) fn stored_meta(io: &FakeIo, root: &str) -> Option<Meta> {
    io.storage_value(&keys::meta(&persist::root_hash(root))).and_then(|t| Meta::parse(root, t))
}

/// Normalised JSONL (paths → placeholders, durations → `<T>`, plugin version → `<V>`).
pub(super) fn jsonl(effects: &[Effect]) -> String {
    let mut out = String::new();
    for e in effects {
        let line = serde_json::to_string(e).unwrap();
        out.push_str(&normalise(&line));
        out.push('\n');
    }
    out
}

pub(super) fn normalise(s: &str) -> String {
    let s = s
        .replace(FAKE_DATA, "$DATA")
        .replace(FAKE_EXEC_ROOT, "$EXEC_ROOT")
        .replace(FAKE_OUTPUT_BASE, "$OUTPUT_BASE")
        .replace(FAKE_WORKSPACE, "$WORKSPACE")
        .replace(&h(), "<h>")
        .replace(concat!("gleisdreieck:", env!("CARGO_PKG_VERSION")), "gleisdreieck:<V>");
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(i) = rest.find("after ") {
        let (head, tail) = rest.split_at(i + "after ".len());
        out.push_str(head);
        if tail.starts_with(|c: char| c.is_ascii_digit()) {
            let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == ' ')).unwrap_or(tail.len());
            out.push_str("<T>");
            rest = tail.get(end..).unwrap_or_default();
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// Every spawned handle was released and none is live.
pub(super) fn assert_clean(io: &FakeIo) {
    assert!(io.live_handles().is_empty(), "live handles: {:?}", io.live_handles());
    let mut spawned: Vec<_> = io.spawned().iter().map(|s| s.id).collect();
    let mut released = io.released().to_vec();
    spawned.sort_unstable();
    released.sort_unstable();
    assert_eq!(spawned, released);
}

/// Spawned commands as `"<cmd> <second arg>"`.
pub(super) fn spawn_summary(io: &FakeIo) -> Vec<String> {
    io.spawned()
        .iter()
        .map(|s| {
            let first = s.args.iter().position(|a| !a.starts_with('-')).unwrap_or(0);
            let cmd = s.args.get(first).cloned().unwrap_or_default();
            let next = s.args.get(first + 1).cloned().unwrap_or_default();
            let next = next.split('=').next().unwrap_or_default().to_string();
            format!("{cmd} {next}")
        })
        .collect()
}

/// A minimal BEP JSON: `started`, one `TargetCompleted` per label (all sharing one named set with `infos`),
/// optional extra lines, `finished`.
pub(super) fn mini_bep(labels: &[&str], infos: &[&str], extra: &[String], exit: (i32, &str)) -> String {
    let mut lines = vec![
        r#"{"id":{"started":{}},"started":{"uuid":"u","command":"build","buildToolVersion":"8.2.0"}}"#.to_string(),
    ];
    let files: Vec<String> = infos.iter().map(|p| format!(r#"{{"name":"x","uri":"file://{p}"}}"#)).collect();
    lines.push(format!(r#"{{"id":{{"namedSet":{{"id":"0"}}}},"namedSetOfFiles":{{"files":[{}]}}}}"#, files.join(",")));
    for l in labels {
        lines.push(format!(
            r#"{{"id":{{"targetCompleted":{{"label":"{l}","aspect":"//.bazelbsp/config:aspect.bzl%intellij_aspect"}}}},"completed":{{"success":true,"outputGroup":[{{"name":"intellij-info","fileSets":[{{"id":"0"}}]}}]}}}}"#
        ));
    }
    lines.extend(extra.iter().cloned());
    lines.push(format!(
        r#"{{"id":{{"buildFinished":{{}}}},"lastMessage":true,"finished":{{"exitCode":{{"code":{},"name":"{}"}}}}}}"#,
        exit.0, exit.1
    ));
    lines.join("\n") + "\n"
}

/// The recorded aspect info files of ws-minimal: `(abs path with placeholders, contents)`.
pub(super) fn recorded_infos() -> Vec<(String, String)> {
    transcript("06-build.json").writes.into_iter().filter_map(|w| Some((w.abs?, w.text?))).collect()
}

/// A sync-build transcript whose BEP is `bep` and which writes `infos`.
pub(super) fn build_transcript(stderr: &str, exit: i32, bep: &str, infos: &[(String, String)]) -> Transcript {
    let mut t =
        Transcript::simple(&["build", "--tool_tag="], "", stderr, exit).write_from_arg("--build_event_json_file", bep);
    for (abs, text) in infos {
        t = t.write_abs(abs, text);
    }
    t
}

/// The data-dir file names of the snapshot commit in write order.
pub(super) fn commit_writes(io: &FakeIo) -> Vec<String> {
    let h = h();
    io.write_log()
        .iter()
        .filter(|(kind, n)| {
            (kind == "data" && (n.starts_with("snap-") || *n == names::index(&h) || *n == names::runconfigs(&h)))
                || (kind == "storage" && *n == keys::meta(&h))
        })
        .map(|(_, n)| n.clone())
        .collect()
}
