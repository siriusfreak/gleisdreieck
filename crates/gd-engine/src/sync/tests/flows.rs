//! Successful flows: first open with and without grants, recorded quick → full sync, commit order, re-open, partial
//! sync merge, QueryOnly routes.

use super::*;
use crate::fake::FAKE_OUTPUT_BASE;
use crate::{Request, SyncStatus};
use gd_sync::snapshot::{Outcome, ShardReader};

/// Reads the committed snapshot back.
fn stored_snapshot(io: &FakeIo, root: &str) -> gd_sync::snapshot::SyncSnapshot {
    let meta = stored_meta(io, root).unwrap();
    let mut r = ShardReader::new();
    for n in 0..meta.snapshot_shards {
        r.feed(io.data_file(&meta.snap_name(n)).unwrap()).unwrap();
    }
    r.finish().unwrap()
}

#[test]
fn first_open_without_grants() {
    let mut io = io_with(&[]);
    io.revoke("process:bazel");
    let mut e = Engine::new();
    let s = settings();
    let t = e.open_project(&mut io, ROOT, &s);
    gd_core::golden::assert_golden("tests/golden/sync_open_no_grants.jsonl", &jsonl(&t.effects));
    assert_eq!(statuses(&t.effects), vec!["Bazel: no permission"]);
    assert_eq!(notifications(&t.effects), vec!["Bazel workspace detected"]);
    assert_eq!(t.next_tick_ms, None, "nothing queued");
    assert!(e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).is_err());
    assert!(io.spawned().is_empty());
}

/// Acceptance: first open with grants (quick → full), replaying the recorded ws-minimal session (Bazel 8.2.0), and
/// the full sync writing all files in commit order.
#[test]
fn first_open_with_grants_quick_then_full_recorded() {
    let mut io = FakeIo::from_transcripts(&format!("{REC}/transcripts"));
    assert!(io.load_errors().is_empty(), "{:?}", io.load_errors());
    add_tree(&mut io, ROOT, concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/ws-minimal"));
    io.grant(crate::sync::FAKE_MODEL_CAPABILITY);
    io.grant(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    let mut e = Engine::new();
    let s = settings();
    let mut effects = e.open_project(&mut io, ROOT, &s).effects;
    effects.extend(run(&mut io, &mut e, ROOT));
    gd_core::golden::assert_golden("tests/golden/sync_first_open.jsonl", &jsonl(&effects));

    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, true), (JobKind::Sync, true)]);
    // The order of WP12a's recording: info, query (exit 3), probe, mod dump, aspect build (S4 skipped: the quick
    // sync ran < 60 s ago; the module dependencies come from MODULE.bazel, no `mod graph`; S8a asks show_repo about
    // @@bazel_tools-like unknown repos only when there are any).
    let spawns = spawn_summary(&io);
    assert_eq!(
        &spawns[..5],
        &["info release", "query --query_file", "build --tool_tag", "mod dump_repo_mapping", "build --tool_tag"]
    );
    assert!(!spawns.iter().any(|s| s.starts_with("mod graph")), "{spawns:?}");
    assert!(outputs(&effects).contains("MODULE.bazel: 0 direct module dependencies (mod graph not needed)"));
    assert!(io.unmatched().is_empty(), "{:?}", io.unmatched());
    assert_clean(&io);

    // U-19: the expected skip of the first quick sync produces no diagnostic.
    assert!(outputs(&effects).contains("expected: //.bazelbsp/... does not exist yet"));
    for d in effects.iter().filter_map(|e| match e {
        Effect::Diagnostics { files, .. } => Some(files),
        _ => None,
    }) {
        assert!(d.is_empty(), "{d:?}");
    }

    // The default project view was created and the aspect materialised.
    assert!(io.project_file(ROOT, ".bazelbsp/.bazelproject").is_some());
    assert!(io.project_file(ROOT, ".bazelbsp/config/aspect.bzl").is_some());

    // Commit order: shards → index → runconfigs → meta (the quick sync's own index/runconfigs come first).
    let mut writes = commit_writes(&io);
    let h = h();
    // The onboarding flags are saved once more after S10 (the notification follows the language-server files).
    assert_eq!(writes.pop().as_deref(), Some(keys::meta(&h).as_str()));
    let tail: Vec<&str> = writes.iter().rev().take(4).rev().map(String::as_str).collect();
    assert_eq!(tail, vec![names::snap(&h, 1), names::index(&h), names::runconfigs(&h), keys::meta(&h)]);
    assert!(writes.contains(&names::snap(&h, 0)));
    let snap0 = writes.iter().position(|w| *w == names::snap(&h, 0)).unwrap();
    assert!(writes[snap0..].iter().filter(|w| **w == names::index(&h)).count() == 1);

    let meta = stored_meta(&io, ROOT).unwrap();
    assert_eq!(meta.outcome, Some(Outcome::Complete));
    assert_eq!(meta.bazel_release.as_deref(), Some("8.2.0"));
    assert_eq!(meta.execution_root.as_deref(), Some(crate::fake::FAKE_EXEC_ROOT));
    assert!(meta.job_in_progress.is_none());
    assert!(meta.onboarding.get(crate::sync::commit::FLAG_FIRST_SYNC).copied().unwrap_or(false));
    let snap = stored_snapshot(&io, ROOT);
    assert_eq!(snap.outcome, Outcome::Complete);
    assert!(snap.summaries.len() >= 7, "{}", snap.summaries.len());
    assert!(snap.summaries.iter().any(|s| s.label == "//lib:upper"));

    let p = e.project(ROOT).unwrap();
    assert!(matches!(p.status, SyncStatus::Synced { partial: false, .. }));
    assert!(p.index.get("//lib:upper").is_some());
    assert_eq!(p.index.get("//lib:upper").unwrap().build_file.as_deref(), Some("lib/BUILD.bazel"));
    assert!(notifications(&effects).iter().any(|n| n.starts_with("Bazel sync finished:")));
    let index_json = io.data_file(&names::index(&h)).unwrap();
    assert!(index_json.contains("//lib:upper"));
    let rc: Vec<gd_runtest::configs::ConfigSpec> =
        serde_json::from_str(io.data_file(&names::runconfigs(&h)).unwrap()).unwrap();
    assert!(rc.iter().any(|c| c.name.contains("//tests:pass_test")));

    // The status ends "synced", the tooltip names the info source (§4.2.3).
    assert_eq!(
        last_status(&effects),
        ("Bazel: synced".to_string(), format!("Last sync just now · Info source: output base ({FAKE_OUTPUT_BASE})"))
    );
    assert!(!e.busy(ROOT));
}

/// The first quick sync before `.bazelbsp/` exists: exit 3 with only the expected skip is a plain success (U-19).
#[test]
fn first_quick_sync_without_bazelbsp() {
    let mut io = io_with(&["01-info.json", "03-query.json"]);
    let mut e = Engine::new();
    let s = settings();
    let (_, t) = e.submit(&mut io, ROOT, &s, Request::QuickSync).unwrap();
    let mut effects = t.effects;
    effects.extend(run(&mut io, &mut e, ROOT));
    gd_core::golden::assert_golden("tests/golden/sync_quick_first.jsonl", &jsonl(&effects));
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, true)]);
    assert_eq!(sync_diags(&effects), Some(vec![]), "no diagnostic for the expected skip");
    assert!(!notifications(&effects).iter().any(|n| n.contains("failed")));
    let p = e.project(ROOT).unwrap();
    assert!(p.index.targets.len() >= 10, "{}", p.index.targets.len());
    assert_eq!(p.status, SyncStatus::NeverSynced, "a quick sync alone commits no snapshot");
    // The query file holds the quoted, filtered expression.
    let q = io.data_file(&names::query(&h())).unwrap();
    assert_eq!(q, r#"attr("tags", "^((?!manual|no-ide).)*$", kind(rule, "//...")) - "//.bazelbsp/...""#);
    assert!(io.spawned()[1].lossless == Some(128 << 20));
    assert!(effects.iter().any(|e| matches!(e, Effect::IndexChanged { .. })));
    assert!(effects.iter().any(|e| matches!(e, Effect::RunConfigsChanged { .. })));
}

/// A full sync from a fresh session: info, probe, query, mod, build; the second sync of the session reuses the
/// probe and `bazel info`.
#[test]
fn full_sync_then_cached_probe_and_info() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)]);
    let first = io.spawned().len();
    // Second sync 2 min later: `bazel info` again (HG resolves it at every sync), the probe is cached.
    io.advance(120_000);
    io.push_transcript(transcript("01-info.json"));
    io.push_transcript(transcript("07-query.json"));
    io.push_transcript(transcript("04-mod.json"));
    io.push_transcript(transcript("06-build.json"));
    e.submit(&mut io, ROOT, &s, Request::Sync { build: true }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)]);
    let later: Vec<String> = spawn_summary(&io).into_iter().skip(first).collect();
    assert_eq!(later, vec!["info release", "query --query_file", "mod dump_repo_mapping", "build --tool_tag"]);
    let build = io.spawned().last().unwrap();
    assert!(build.args.contains(&"--output_groups=intellij-info,intellij-build".to_string()));
    assert!(build.args.iter().any(|a| a.starts_with("--target_pattern_file=")));
    assert_eq!(io.data_file(&names::targets(&h())), Some("//...\n"));
    assert_clean(&io);
}

/// Re-open with `syncOnOpen = ifNeeded` after a complete sync: `bazel info` only, unless it changed.
#[test]
fn reopen_if_needed_runs_info_only_when_unchanged() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    run(&mut io, &mut e, ROOT);
    let n = io.spawned().len();

    // New session, same info: one `bazel info`, then nothing.
    io.push_transcript(transcript("01-info.json"));
    let mut e2 = Engine::new();
    let mut effects = e2.open_project(&mut io, ROOT, &s).effects;
    effects.extend(run(&mut io, &mut e2, ROOT));
    assert_eq!(spawn_summary(&io)[n..], ["info release".to_string()]);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)]);
    assert!(outputs(&effects).contains("no sync needed"));
    assert!(notifications(&effects).is_empty(), "{:?}", notifications(&effects));

    // New session, another execution root: the check continues as a full sync.
    let n = io.spawned().len();
    let info = transcript("01-info.json");
    let mut changed = info.clone();
    for c in &mut changed.chunks {
        c.stdout = c.stdout.replace("execution_root: $EXEC_ROOT", "execution_root: $EXEC_ROOT-moved");
    }
    io.push_transcript(changed);
    for t in ["02-build.json", "07-query.json", "04-mod.json", "06-build.json"] {
        io.push_transcript(transcript(t));
    }
    let mut e3 = Engine::new();
    let mut effects = e3.open_project(&mut io, ROOT, &s).effects;
    effects.extend(run(&mut io, &mut e3, ROOT));
    assert!(outputs(&effects).contains("execution root or Bazel release changed"));
    assert_eq!(spawn_summary(&io).len() - n, 5, "{:?}", &spawn_summary(&io)[n..]);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)]);
}

/// Acceptance: partial sync merge — the previous snapshot is read back, the partial infos win per label, other
/// targets are kept and the scope stays `Full`.
#[test]
fn partial_sync_merges_into_previous_snapshot() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    run(&mut io, &mut e, ROOT);
    let before = stored_snapshot(&io, ROOT);
    let n_before = before.summaries.len();

    // The partial build only reports //lib's infos; one of them changed its tags.
    let infos: Vec<(String, String)> = recorded_infos()
        .into_iter()
        .filter(|(abs, _)| abs.contains("/bin/lib/"))
        .map(|(abs, text)| {
            let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
            v["tags"] = serde_json::json!(["changed"]);
            (abs, v.to_string())
        })
        .collect();
    assert!(!infos.is_empty());
    let abs: Vec<String> = infos.iter().map(|(a, _)| io.substitute(a)).collect();
    let abs_ref: Vec<&str> = abs.iter().map(String::as_str).collect();
    let bep = mini_bep(&["//lib:upper"], &abs_ref, &[], (0, "SUCCESS"));
    io.push_transcript(build_transcript("", 0, &bep, &infos));
    io.advance(1_000);
    let (_, t) = e
        .submit(&mut io, ROOT, &s, Request::SyncPatterns { patterns: vec!["//lib/...".into()], build: false })
        .unwrap();
    let mut effects = t.effects;
    effects.extend(run(&mut io, &mut e, ROOT));
    gd_core::golden::assert_golden("tests/golden/sync_partial.jsonl", &jsonl(&effects));
    assert_eq!(finished(&effects), vec![(JobKind::PartialSync, true)], "{}", outputs(&effects));
    // Only the build ran (S5 and S6 reuse the session's aspect configuration).
    assert_eq!(spawn_summary(&io).last().unwrap(), "build --tool_tag");
    let build = io.spawned().last().unwrap();
    assert!(build.args.contains(&"--aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect".to_string()));
    assert_eq!(io.data_file(&names::targets(&h())), Some("//lib/...\n"));

    let after = stored_snapshot(&io, ROOT);
    assert_eq!(after.summaries.len(), n_before, "other targets are kept");
    assert_eq!(after.scope, gd_sync::scope::SyncScope::Full { build: false });
    let changed: Vec<&str> = after
        .summaries
        .iter()
        .filter(|s| s.tags.first().map(String::as_str) == Some("changed"))
        .map(|s| s.label.as_str())
        .collect();
    assert!(!changed.is_empty() && changed.iter().all(|l| l.starts_with("//lib:")), "{changed:?}");
    assert!(after.summaries.iter().any(|s| s.label.starts_with("//tests:")));
    assert_eq!(stored_meta(&io, ROOT).unwrap().outcome, Some(Outcome::Complete));
    assert_clean(&io);
}

/// Acceptance: missing `project.write` → `QueryOnly` (no aspect written, one grant notification).
#[test]
fn missing_project_write_is_query_only() {
    let mut io = io_with(&["01-info.json", "03-query.json"]);
    io.revoke("project.write");
    let mut e = Engine::new();
    let s = settings();
    let mut effects = e.open_project(&mut io, ROOT, &s).effects;
    effects.extend(run(&mut io, &mut e, ROOT));
    gd_core::golden::assert_golden("tests/golden/sync_query_only_no_write.jsonl", &jsonl(&effects));
    assert_eq!(finished(&effects), vec![(JobKind::QuickSync, true), (JobKind::Sync, true)]);
    assert_eq!(notifications(&effects), vec!["Full Bazel sync needs write access"]);
    assert_eq!(last_status(&effects).0, "Bazel: synced (query only)");
    assert!(io.project_file(ROOT, ".bazelbsp/config/aspect.bzl").is_none());
    assert!(io.project_file(ROOT, ".bazelbsp/.bazelproject").is_none(), "no write without project.write");
    let meta = stored_meta(&io, ROOT).unwrap();
    assert_eq!(meta.outcome, Some(Outcome::QueryOnly));
    assert!(stored_snapshot(&io, ROOT).summaries.is_empty());
    assert!(e.project(ROOT).unwrap().index.get("//lib:upper").is_some());
    assert_eq!(spawn_summary(&io), vec!["info release", "query --query_file"]);
}

/// Acceptance: `infoSource = auto` without an `fs.read` grant for the output base → `QueryOnly` and one grant
/// notification (not repeated by the next sync).
#[test]
fn auto_info_source_without_fs_read_is_query_only_once() {
    let mut io = io_with(&["01-info.json", "07-query.json"]);
    io.revoke(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    gd_core::golden::assert_golden("tests/golden/sync_query_only_no_read.jsonl", &jsonl(&effects));
    assert_eq!(notifications(&effects), vec!["Bazel sync needs read access to the output base"]);
    let (text, tip) = last_status(&effects);
    assert_eq!(text, "Bazel: synced (query only)");
    assert!(tip.contains("fs.read") && tip.contains(FAKE_OUTPUT_BASE), "{tip}");
    assert_eq!(stored_meta(&io, ROOT).unwrap().outcome, Some(Outcome::QueryOnly));
    assert!(io.project_file(ROOT, ".bazelbsp/config/aspect.bzl").is_none());

    io.advance(120_000);
    io.push_transcript(transcript("01-info.json"));
    io.push_transcript(transcript("07-query.json"));
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert!(notifications(&effects).is_empty(), "once per project: {:?}", notifications(&effects));
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)]);
}

/// `infoSource = query`: stop after S4.
#[test]
fn query_setting_stops_after_s4() {
    let mut io = io_with(&["01-info.json", "07-query.json"]);
    let mut e = Engine::new();
    let mut s = settings();
    s.info_source = "query".into();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = io.run_until_idle(&mut e, ROOT, &s, 500);
    assert!(notifications(&effects).is_empty());
    assert_eq!(last_status(&effects).1, "Info source: query (setting infoSource)");
    assert_eq!(stored_meta(&io, ROOT).unwrap().outcome, Some(Outcome::QueryOnly));
}

/// A full sync drops index entries of deleted targets (neither in the complete query nor in the aspect result).
#[test]
fn full_sync_drops_deleted_targets_from_the_index() {
    let mut io = full_sync_io(transcript("06-build.json"));
    let mut e = Engine::new();
    let s = settings();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    run(&mut io, &mut e, ROOT);
    assert!(e.project(ROOT).unwrap().index.get("//lib:upper").is_some());
    // The next query no longer reports //lib:upper and the aspect neither.
    io.advance(120_000);
    io.push_transcript(transcript("01-info.json"));
    let mut q = transcript("07-query.json");
    for c in &mut q.chunks {
        c.stdout = c.stdout.lines().filter(|l| !l.contains("\"@@//lib:upper\"")).map(|l| format!("{l}\n")).collect();
    }
    io.push_transcript(q);
    io.push_transcript(transcript("04-mod.json"));
    let infos: Vec<(String, String)> =
        recorded_infos().into_iter().filter(|(a, _)| !a.ends_with(".upper.intellij-info.txt")).collect();
    let abs: Vec<String> = infos.iter().map(|(a, _)| io.substitute(a)).collect();
    let abs_ref: Vec<&str> = abs.iter().map(String::as_str).collect();
    io.push_transcript(build_transcript("", 0, &mini_bep(&["//lib:words"], &abs_ref, &[], (0, "SUCCESS")), &infos));
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)]);
    let idx = &e.project(ROOT).unwrap().index;
    assert!(idx.get("//lib:upper").is_none(), "deleted target removed");
    assert!(idx.get("//lib:words").is_some());
}
