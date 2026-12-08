//! WP23 acceptance against `fake-bazel` (docs/DESIGN-v3-daemon.md §12.1 WP23, kind CI): the full T1 equals one
//! unsharded `//...` query and T0 honours `.bazelignore`, `REPO.bazel` ignores, `--deleted_packages` and nested
//! repositories; broken packages are flagged `PKG_FAILED` without halving; errors naming no package halve the shard;
//! an interrupted shard's records are not duplicated and an edit during a full T1 survives the commit; a restart
//! mid-T1 resumes from `build-<g>`; a 3 MiB query line is parsed and a 65 MiB one marks `too_large`; lazy fills and
//! deltas announce `IndexChanged{packages}`; a P1 delta completes in `qob` while a terminal build holds the main lock;
//! worktree seeding copies an index and applies the delta.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod perf;
mod support;

use gd_bazel_cli::index_query::IndexFormat;
use gd_daemon::index::records::RecordReader;
use gd_daemon::index::t0_walk::T0State;
use gd_daemon::index::t1_full::T1Job;
use gd_index::{EdgeMask, KindFilter, PageReq, TargetFlags};
use gd_store::{CancelToken, Direction, Snapshot};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use support::{Env, GEN, Ix, wait_until};

const LONG: Duration = Duration::from_secs(180);

/// label → (kind, sorted srcs, sorted dep labels).
type Facts = BTreeMap<String, (String, Vec<String>, Vec<String>)>;

fn expected(stdout: &[u8]) -> Facts {
    let mut r = RecordReader::buffered(IndexFormat::Json, "/");
    r.feed(stdout);
    let mut out = Facts::new();
    for p in r.finish() {
        for t in p.targets {
            let label = if p.repo.is_empty() {
                format!("//{}:{}", p.pkg, t.name)
            } else {
                format!("@@{}//{}:{}", p.repo, p.pkg, t.name)
            };
            let mut srcs = t.srcs.clone();
            srcs.sort();
            let mut deps: Vec<String> = t.deps.iter().map(|(l, _)| gd_index::display_label(l)).collect();
            deps.sort();
            deps.dedup();
            out.insert(gd_index::display_label(&label), (t.kind.clone(), srcs, deps));
        }
    }
    out
}

/// Every non-hint target of the main-repository packages in `pkgs`, with its facts.
fn indexed(snap: &Snapshot, pkgs: &BTreeSet<String>) -> Facts {
    let t = CancelToken::new();
    let mut out = Facts::new();
    for p in pkgs {
        let Some(pid) = snap.package("", p) else { continue };
        let page =
            snap.package_targets(pid, &KindFilter::default(), &PageReq { cursor: None, limit: u32::MAX }).unwrap();
        for b in page.items {
            if b.flags.has(TargetFlags::HINT) {
                continue;
            }
            let id = snap.target_id(&b.label).unwrap();
            let s = snap.summary(id).unwrap();
            let mut srcs = s.srcs.clone();
            srcs.sort();
            let mut deps: Vec<String> = snap
                .edges(id, Direction::Deps, EdgeMask::ALL, &t)
                .unwrap()
                .into_iter()
                .filter_map(|(d, _)| snap.label(d))
                .map(|l| gd_index::display_label(&l))
                .collect();
            deps.sort();
            deps.dedup();
            out.insert(b.label.clone(), (s.kind.clone(), srcs, deps));
        }
    }
    out
}

fn listed_packages(env: &Env) -> Vec<String> {
    std::fs::read_to_string(env.gendir.join("query/packages.txt"))
        .unwrap()
        .lines()
        .map(|l| l.trim_start_matches("//").to_string())
        .collect()
}

fn broken(env: &Env) -> Vec<String> {
    std::fs::read_to_string(env.gendir.join("query/broken.txt"))
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn all_packages(env: &Env, ix: &Ix) -> BTreeSet<String> {
    let mut s: BTreeSet<String> = listed_packages(env).into_iter().collect();
    s.extend(
        T0State::load(&ix.ix.config().t0_path())
            .map(|t| t.packages.into_keys().collect::<Vec<_>>())
            .unwrap_or_default(),
    );
    s
}

fn shard_queries(env: &Env) -> Vec<serde_json::Value> {
    env.query_ends("/shards/q-")
}

fn assert_facts_equal(want: &Facts, got: &Facts) {
    let missing: Vec<&String> = want.keys().filter(|k| !got.contains_key(*k)).take(5).collect();
    let extra: Vec<&String> = got.keys().filter(|k| !want.contains_key(*k)).take(5).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "missing {missing:?}, extra {extra:?} ({} vs {})",
        want.len(),
        got.len()
    );
    for (k, w) in want {
        assert_eq!(got.get(k), Some(w), "{k}");
    }
}

#[test]
fn full_t1_equals_one_unsharded_query_and_t0_rules() {
    let env = Env::new("full", GEN, json!({}));
    let listed = listed_packages(&env);
    // T0 rules: --deleted_packages, a nested repository, REPO.bazel ignore_directories, .bazelignore (generated).
    let deleted = listed[3].clone();
    std::fs::write(env.ws.join(".bazelrc"), format!("build --deleted_packages=//{deleted}\ncommon --enable_bzlmod\n"))
        .unwrap();
    std::fs::create_dir_all(env.ws.join("nested/sub")).unwrap();
    std::fs::write(env.ws.join("nested/MODULE.bazel"), "module(name = \"nested\")\n").unwrap();
    std::fs::write(env.ws.join("nested/BUILD.bazel"), "lib(name = \"n\")\n").unwrap();
    std::fs::write(env.ws.join("nested/sub/BUILD.bazel"), "lib(name = \"s\")\n").unwrap();
    std::fs::create_dir_all(env.ws.join("tools/skipme/deep")).unwrap();
    std::fs::write(env.ws.join("tools/skipme/deep/BUILD"), "lib(name = \"x\")\n").unwrap();
    std::fs::write(env.ws.join("REPO.bazel"), "ignore_directories([\"**/skipme\"])\n").unwrap();
    let ix = Ix::start(&env, env.config(&env.ws, &env.state));
    assert!(ix.wait_complete(LONG), "full T1 did not complete: {:?}", ix.ix.shared().status());
    let t0 = T0State::load(&ix.ix.config().t0_path()).unwrap();
    assert!(!t0.packages.contains_key(&deleted), "--deleted_packages");
    assert!(!t0.packages.keys().any(|p| p.starts_with("nested")), "nested repository");
    assert!(!t0.packages.keys().any(|p| p.contains("skipme")), "REPO.bazel ignore_directories");
    assert!(!t0.packages.keys().any(|p| p.starts_with("third_party/ext")), ".bazelignore");
    assert!(t0.packages.len() >= listed.len() - 1);

    // The index equals one unsharded `kind(rule, //...)` (labels, kinds, srcs, deps).
    let want = expected(&env.unsharded(&env.ws));
    let snap = ix.snap();
    let got = indexed(&snap, &all_packages(&env, &ix));
    assert_facts_equal(&want, &got);

    // Broken packages: PKG_FAILED from exit 3 without halving (one query per planned shard).
    let stats = snap.stats();
    assert_eq!(stats.failed_packages, broken(&env).len() as u64, "{stats:?}");
    let plan_shards = all_packages(&env, &ix).len().div_ceil(20);
    let q = shard_queries(&env);
    assert_eq!(q.len(), plan_shards, "shard queries");
    assert!(q.iter().filter(|e| e["exit"] == 3).count() >= 1, "a shard with a broken package exits 3");
    assert!(!ix.ix.config().t1_job_path().exists(), "jobs/t1.json removed after the commit");
    ix.stop();
}

#[test]
fn unattributable_errors_halve_down_to_single_packages() {
    let probe = Env::new("halve-probe", GEN, json!({}));
    let listed = listed_packages(&probe);
    drop(probe);
    let bad = listed[25].clone();
    let env = Env::new(
        "halve",
        GEN,
        json!({"rules": [{"name": "bad-exit7", "when": {"command": ["query"], "patterns_contain": [format!("//{bad}:all")]},
            "then": {"exit": 7, "work": false, "stderr": "ERROR: Evaluation of query \"kind(rule, set(...))\" failed: errors were encountered while computing transitive closure\n"}}]}),
    );
    let ix = Ix::start(&env, env.config(&env.ws, &env.state));
    assert!(ix.wait_complete(LONG));
    let snap = ix.snap();
    // The shard of `bad` (20 packages) was halved 20 → 10 → 5 → 3 → 2 → 1: every other package is indexed, `bad` failed.
    let want = expected(&env.unsharded(&env.ws));
    let got = indexed(&snap, &all_packages(&env, &ix));
    let want_no_bad: Facts = want.into_iter().filter(|(k, _)| !k.starts_with(&format!("//{bad}:"))).collect();
    assert_facts_equal(&want_no_bad, &got);
    assert_eq!(snap.stats().failed_packages, broken(&env).len() as u64 + 1);
    let q = shard_queries(&env);
    let exit7 = q.iter().filter(|e| e["exit"] == 7).count();
    assert!((4..=6).contains(&exit7), "halving steps: {exit7}");
    ix.stop();
}

#[test]
fn huge_query_lines_3_mib_parsed_65_mib_too_large() {
    let probe = Env::new("huge-probe", GEN, json!({}));
    let listed = listed_packages(&probe);
    drop(probe);
    let (a, b) = (listed[10].clone(), listed[11].clone());
    let env = Env::new(
        "huge",
        GEN,
        json!({"huge_records": [{"package": a, "bytes": 3 << 20}, {"package": b, "bytes": (65 << 20) + 1, "name": "too_large"}]}),
    );
    let ix = Ix::start(&env, env.config(&env.ws, &env.state));
    assert!(ix.wait_complete(LONG));
    let snap = ix.snap();
    assert!(snap.target_id(&format!("//{a}:huge_record")).is_some(), "3 MiB record indexed");
    assert!(snap.target_id(&format!("//{b}:too_large")).is_none());
    assert_eq!(
        snap.stats().failed_packages,
        broken(&env).len() as u64 + 1,
        "the 65 MiB package is PKG_FAILED(too_large)"
    );
    let t0 = T0State::load(&ix.ix.config().t0_path()).unwrap();
    assert_eq!(t0.packages[&b].ix, gd_daemon::index::t0_walk::PkgIx::Failed);
    ix.stop();
}

/// Waits until `jobs/t1.json` lists at least `n` finished shards.
fn wait_shards_done(path: &Path, n: usize) -> bool {
    wait_until(|| T1Job::load(path).is_some_and(|j| j.done.len() >= n), LONG)
}

#[test]
fn interrupted_shard_not_duplicated_and_edit_during_full_t1_survives() {
    let probe = Env::new("edit-probe", GEN, json!({}));
    let mut listed = listed_packages(&probe);
    drop(probe);
    listed.sort();
    // A package of the first shard (path order), not its first one.
    let e = listed[5].clone();
    let env = Env::new(
        "edit",
        GEN,
        json!({
            "pacing": {"query_chunk_records": 25, "query_chunk_ms": 60},
            "rules": [{"name": "edited", "when": {"command": ["query"], "patterns_contain": [format!("kind(rule, set(//{e}:all))")]},
                "then": {"huge_records": [{"package": e, "bytes": 200, "name": "edited"}]}}]
        }),
    );
    let ix = Ix::start(&env, env.config(&env.ws, &env.state));
    let job = ix.ix.config().t1_job_path();
    assert!(wait_shards_done(&job, 1));
    // Edit a package of the done shard while later shards run: a P1 delta, which preempts the running P2 shard.
    let build = ["BUILD.bazel", "BUILD"].iter().map(|f| env.ws.join(&e).join(f)).find(|p| p.is_file()).unwrap();
    let mut text = std::fs::read_to_string(&build).unwrap();
    text.push_str("\n# edited\n");
    std::fs::write(&build, text).unwrap();
    let rel = build.strip_prefix(&env.ws).unwrap().to_string_lossy().to_string();
    let r = ix.ix.files_changed(
        vec![gd_proto::FileChange { path: rel, kind: gd_proto::ChangeKind::Modified }],
        false,
        Duration::from_secs(1),
    );
    assert_eq!(r.affected_packages, 1);
    assert!(wait_until(|| ix.snap().target_id(&format!("//{e}:edited")).is_some(), LONG), "delta applied");
    assert!(ix.wait_complete(LONG));
    let snap = ix.snap();
    assert!(snap.target_id(&format!("//{e}:edited")).is_some(), "the edit survived the base commit");
    // The preempted shard: interrupted once, re-run; its partial records are not in the index twice.
    let interrupted = shard_queries(&env).iter().filter(|q| q["interrupted"] == true || q["exit"] == 8).count();
    assert!(interrupted >= 1, "a shard was interrupted by the P1 delta");
    let mut want = expected(&env.unsharded(&env.ws));
    let got = indexed(&snap, &all_packages(&env, &ix));
    let edited = got.get(&format!("//{e}:edited")).cloned().unwrap();
    want.insert(format!("//{e}:edited"), edited);
    assert_facts_equal(&want, &got);
    assert_eq!(snap.stats().targets as usize, got.len() + hint_targets(&snap, &all_packages(&env, &ix)));
    // IndexChanged named the edited package.
    assert!(ix.sink.changed().iter().any(|c| c.as_ref().is_some_and(|p| p.contains(&e))));
    ix.stop();
}

fn hint_targets(snap: &Snapshot, pkgs: &BTreeSet<String>) -> usize {
    let mut n = 0;
    for p in pkgs {
        let Some(pid) = snap.package("", p) else { continue };
        let page =
            snap.package_targets(pid, &KindFilter::default(), &PageReq { cursor: None, limit: u32::MAX }).unwrap();
        n += page.items.iter().filter(|b| b.flags.has(TargetFlags::HINT)).count();
    }
    n
}

#[test]
fn restart_mid_t1_resumes_from_the_build_directory() {
    let env = Env::new("resume", GEN, json!({"pacing": {"query_chunk_records": 40, "query_chunk_ms": 40}}));
    let ix = Ix::start(&env, env.config(&env.ws, &env.state));
    let job = ix.ix.config().t1_job_path();
    assert!(wait_shards_done(&job, 3));
    let plan_shards = T1Job::load(&job).unwrap().shards.len();
    ix.stop();
    let at_stop = T1Job::load(&job).unwrap();
    assert!(at_stop.done.len() >= 3 && at_stop.done.len() < plan_shards, "{:?}", at_stop.done);
    let builds: Vec<String> = std::fs::read_dir(env.state.join("index"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("build-"))
        .collect();
    assert_eq!(builds.len(), 1, "the build directory survives the stop");
    let before = shard_queries(&env).len();
    let ix = Ix::start(&env, env.config(&env.ws, &env.state));
    assert!(ix.wait_complete(LONG));
    let after = shard_queries(&env).len() - before;
    assert_eq!(after, plan_shards - at_stop.done.len(), "only the remaining shards ran after the restart");
    assert!(env.query_ends("--output=package").len() == 1, "the package list ran once");
    let want = expected(&env.unsharded(&env.ws));
    assert_facts_equal(&want, &indexed(&ix.snap(), &all_packages(&env, &ix)));
    let built = ix.ix.shared().status();
    assert!(built.built_at_ms > 0 && built.disk_bytes > 0, "{built:?}");
    ix.stop();

    // A restarted indexer reports the persisted index (WP31: `built_at_ms` 0 / `disk_bytes` 0 after a restart).
    let ix = Ix::start(&env, env.config(&env.ws, &env.state));
    assert!(wait_until(|| ix.ix.shared().status().t1_complete, Duration::from_secs(30)), "reopened");
    let st = ix.ix.shared().status();
    assert!(st.disk_bytes > 0, "{st:?}");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    assert!(
        st.built_at_ms > 0 && st.built_at_ms <= now && built.built_at_ms.abs_diff(st.built_at_ms) < 60_000,
        "{st:?} vs {built:?}"
    );
    ix.stop();
}

#[test]
fn lazy_fill_and_deltas_before_and_after_a_full_t1() {
    let env = Env::new("lazy", GEN, json!({}));
    let mut cfg = env.config(&env.ws, &env.state);
    cfg.auto_full = false;
    let ix = Ix::start(&env, cfg);
    assert!(
        wait_until(|| ix.query.snapshot().is_ok_and(|s| s.stats().hint_packages > 0) && !ix.ix.busy(), LONG),
        "T0 base"
    );
    let listed = listed_packages(&env);
    let p = listed[7].clone();
    let snap = ix.snap();
    let pid = snap.package("", &p).unwrap();
    let briefs = snap.package_targets(pid, &KindFilter::default(), &PageReq::first(0)).unwrap();
    assert!(briefs.items.iter().all(|b| b.flags.has(TargetFlags::HINT)), "T0 hint targets before T1");
    ix.ix.touch(vec![p.clone(), p.clone()]);
    assert!(
        wait_until(
            || {
                let s = ix.snap();
                let pid = s.package("", &p).unwrap();
                let b = s.package_targets(pid, &KindFilter::default(), &PageReq::first(0)).unwrap();
                !b.items.is_empty() && b.items.iter().all(|b| !b.flags.has(TargetFlags::HINT))
            },
            LONG
        ),
        "lazy fill"
    );
    assert!(ix.sink.changed().iter().any(|c| c.as_deref() == Some(&[p.clone()][..])));
    let lazy_q = env.query_ends("/shards/d-");
    assert_eq!(lazy_q.len(), 1, "two touches coalesced into one query");

    // Delete a package: Delete delta + parent re-query; create a package: added + parent.
    let d = listed[9].clone();
    for f in ["BUILD.bazel", "BUILD"] {
        let _ = std::fs::remove_file(env.ws.join(&d).join(f));
    }
    let changes = vec![
        gd_proto::FileChange { path: format!("{d}/BUILD.bazel"), kind: gd_proto::ChangeKind::Deleted },
        gd_proto::FileChange { path: format!("{d}/BUILD"), kind: gd_proto::ChangeKind::Deleted },
    ];
    ix.ix.files_changed(changes, false, Duration::from_secs(1));
    assert!(wait_until(|| ix.snap().package("", &d).is_none(), LONG), "deleted package dropped");
    ix.stop();
}

/// A BUILD edit that arrives while the delta of an earlier edit of the same package runs is not dropped by the
/// in-flight de-duplication: the package is queried again after the running query ends (verifier regression).
#[test]
fn second_edit_while_the_first_delta_runs_is_queried_again() {
    let probe = Env::new("reedit-probe", GEN, json!({}));
    let mut listed = listed_packages(&probe);
    drop(probe);
    listed.sort();
    let e = listed[4].clone();
    let expr = format!("kind(rule, set(//{e}:all))");
    let env = Env::new(
        "reedit",
        GEN,
        json!({
            "rules": [
                {"name": "first", "when": {"command": ["query"], "patterns_contain": [expr.clone()], "nth": 1},
                 "then": {"delay_ms": 3000, "huge_records": [{"package": e, "bytes": 200, "name": "first"}]}},
                {"name": "second", "when": {"command": ["query"], "patterns_contain": [expr.clone()], "nth": 2},
                 "then": {"huge_records": [{"package": e, "bytes": 200, "name": "second"}]}}
            ]
        }),
    );
    let mut cfg = env.config(&env.ws, &env.state);
    cfg.auto_full = false;
    let ix = Ix::start(&env, cfg);
    assert!(wait_until(|| ix.query.snapshot().is_ok_and(|s| s.stats().hint_packages > 0) && !ix.ix.busy(), LONG));
    let build = ["BUILD.bazel", "BUILD"].iter().map(|f| env.ws.join(&e).join(f)).find(|p| p.is_file()).unwrap();
    let rel = build.strip_prefix(&env.ws).unwrap().to_string_lossy().to_string();
    let edit = |n: u32| {
        let mut text = std::fs::read_to_string(&build).unwrap();
        text.push_str(&format!("\n# edit {n}\n"));
        std::fs::write(&build, text).unwrap();
        ix.ix.files_changed(
            vec![gd_proto::FileChange { path: rel.clone(), kind: gd_proto::ChangeKind::Modified }],
            false,
            Duration::from_secs(1),
        );
    };
    edit(1);
    // The first delta is submitted after the 50 ms debounce and then sleeps 3 s inside fake-bazel.
    assert!(wait_until(|| !ix.lanes.jobs(None).is_empty(), Duration::from_secs(30)), "first delta submitted");
    std::thread::sleep(Duration::from_millis(500));
    edit(2);
    assert!(
        wait_until(|| ix.snap().target_id(&format!("//{e}:second")).is_some(), LONG),
        "the second edit was queried after the first query ended"
    );
    assert!(ix.settle(LONG));
    let snap = ix.snap();
    assert!(snap.target_id(&format!("//{e}:first")).is_none(), "the newer query replaced the older one");
    ix.stop();
}

#[test]
fn p1_delta_completes_in_qob_while_a_terminal_build_holds_the_main_lock() {
    let env = Env::new(
        "qob",
        GEN,
        json!({"rules": [{"name": "terminal-build", "when": {"command": ["build"], "args_contain": ["--tool_tag=terminal"]}, "then": {"hold_ms": 6000}}]}),
    );
    let mut cfg = env.config(&env.ws, &env.state);
    cfg.auto_full = false;
    let ix = Ix::start(&env, cfg);
    ix.lanes.set_query_server(gd_daemon::config::QueryServer::Separate);
    assert!(wait_until(|| ix.query.snapshot().is_ok_and(|s| s.stats().hint_packages > 0) && !ix.ix.busy(), LONG));
    // A terminal `bazel build` holds the main server lock for 6 s.
    let mut term = std::process::Command::new(support::fake_bazel())
        .args(["build", "--tool_tag=terminal", "//..."])
        .current_dir(&env.ws)
        .envs(env.env())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    assert!(wait_until(
        || env.log().iter().any(|e| e["event"] == "start" && e["command"] == "build"),
        Duration::from_secs(10)
    ));
    let p = listed_packages(&env)[4].clone();
    let started = std::time::Instant::now();
    ix.ix.touch(vec![p.clone()]);
    assert!(
        wait_until(
            || {
                let s = ix.snap();
                s.package("", &p).is_some_and(|pid| {
                    s.package_targets(pid, &KindFilter::default(), &PageReq::first(0))
                        .is_ok_and(|b| !b.items.is_empty() && !b.items[0].flags.has(TargetFlags::HINT))
                })
            },
            Duration::from_secs(5)
        ),
        "delta in qob while main is locked"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(term.try_wait().unwrap().is_none(), "the terminal build still holds the lock");
    let lanes: Vec<String> =
        env.query_ends("/shards/d-").iter().map(|e| e["lane"].as_str().unwrap_or("").to_string()).collect();
    assert_eq!(lanes, vec!["qob".to_string()]);
    let _ = term.wait();
    ix.stop();
}

#[test]
fn worktree_seeding_copies_the_index_and_applies_the_delta() {
    let env = Env::new("seed", GEN, json!({}));
    // Worktree 1 = the generated workspace with a `.git` directory; worktree 2 = a copy whose `.git` file points at a
    // worktree entry of the same repository.
    std::fs::create_dir_all(env.ws.join(".git/worktrees/w2")).unwrap();
    std::fs::write(env.ws.join(".git/worktrees/w2/commondir"), "../..\n").unwrap();
    let ix = Ix::start(&env, env.config(&env.ws, &env.state));
    assert!(ix.wait_complete(LONG));
    let want = expected(&env.unsharded(&env.ws));
    ix.stop();

    let gen2 = env.dir.join("gen2");
    std::fs::create_dir_all(&gen2).unwrap();
    std::os::unix::fs::symlink(env.gendir.join("query"), gen2.join("query")).unwrap();
    let ws2 = gen2.join("workspace");
    let st = std::process::Command::new("cp").args(["-R"]).arg(&env.ws).arg(&ws2).status().unwrap();
    assert!(st.success());
    std::fs::remove_dir_all(ws2.join(".git")).unwrap();
    std::fs::write(ws2.join(".git"), format!("gitdir: {}\n", env.ws.join(".git/worktrees/w2").display())).unwrap();
    let ws2 = std::fs::canonicalize(&ws2).unwrap();
    // One BUILD file differs in worktree 2.
    let listed = listed_packages(&env);
    let changed = listed[12].clone();
    let build = ["BUILD.bazel", "BUILD"].iter().map(|f| ws2.join(&changed).join(f)).find(|p| p.is_file()).unwrap();
    let mut t = std::fs::read_to_string(&build).unwrap();
    t.push_str("\n# worktree 2\n");
    std::fs::write(&build, t).unwrap();

    let state2 = env.state.parent().unwrap().join("w2");
    let mut cfg = env.config(&ws2, &state2);
    cfg.seed = true;
    let lists_before = env.query_ends("--output=package").len();
    let shards_before = shard_queries(&env).len();
    let ix2 = Ix::start(&env, cfg);
    assert!(wait_until(|| ix2.ix.shared().status().seeded_from.is_some(), Duration::from_secs(30)));
    assert!(ix2.settle(LONG));
    assert_eq!(env.query_ends("--output=package").len(), lists_before, "no full T1 after seeding");
    assert_eq!(shard_queries(&env).len(), shards_before);
    let deltas = env.query_ends("/shards/d-");
    assert_eq!(deltas.len(), 1, "exactly the changed package is re-queried");
    let snap = ix2.snap();
    assert!(ix2.ix.shared().status().t1_complete);
    assert_facts_equal(&want, &indexed(&snap, &all_packages(&env, &ix2)));
    // Base segments were hard-linked, not copied.
    let base = std::fs::read_dir(state2.join("index"))
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("base-"))
        .unwrap();
    let f = std::fs::read_dir(base.path()).unwrap().flatten().find(|e| e.file_type().unwrap().is_file()).unwrap();
    use std::os::unix::fs::MetadataExt;
    assert!(f.metadata().unwrap().nlink() >= 2, "hard link");
    ix2.stop();
}

/// The read handlers, `files.changed`, `index.stats` and `IndexChanged` events through the real server and client.
#[test]
fn rpc_read_methods_and_index_events_through_the_server() {
    use gd_daemon::server::client::Client;
    use gd_daemon::server::{HandlerTable, Server, ServerOptions};
    use gd_proto::methods::{self, *};
    use gd_proto::*;
    let env = Env::new("rpc", GEN, json!({}));
    let socket = env.dir.join("s.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let info =
        DaemonInfo { workspace: env.ws.to_string_lossy().to_string(), pid: std::process::id(), ..Default::default() };
    let state =
        std::sync::Arc::new(gd_daemon::server::DaemonState::new(info, env.ws.clone(), env.state.clone(), None, false));
    let query = std::sync::Arc::new(gd_daemon::query::handlers::QueryContext::new(state.clone()));
    let lanes = env.lanes(&env.ws, &env.state);
    let sink = std::sync::Arc::new(gd_daemon::lanes::HubSink::new(Some(state.clone())));
    let ix = gd_daemon::index::Indexer::start(
        env.config(&env.ws, &env.state),
        lanes.clone(),
        query.clone(),
        Some(state.clone()),
        sink.clone(),
    )
    .unwrap();
    let mut table = HandlerTable::new();
    gd_daemon::query::handlers::register(&mut table, query.clone());
    gd_daemon::index::rpc::register(&mut table, ix.clone());
    let opts = ServerOptions {
        table,
        extensions: vec![gd_daemon::index::rpc::extension(ix.clone())],
        ..ServerOptions::default()
    };
    let server = Server::start(listener, state, opts).unwrap();
    sink.set_hub(server.hub());
    let roots = server.roots();
    ix.set_gate(move || roots.background_allowed(false));

    let mut c = Client::connect(&socket).unwrap();
    c.hello(ClientKind::Test, "wp23", false).unwrap();
    let root = env.ws.to_string_lossy().to_string();
    let open = RootOpen {
        root: root.clone(),
        trusted: true,
        grants: Grants { bazel: true, ..Default::default() },
        ..Default::default()
    };
    c.call::<RootOpenM>(&open).unwrap();
    assert!(wait_until(|| ix.shared().status().t1_complete && !ix.busy() && lanes.jobs(None).is_empty(), LONG));

    // Pick a library with sources and a reverse dependency from the generator's query output.
    let want = expected(&env.unsharded(&env.ws));
    let (label, (kind, srcs, deps)) =
        want.iter().find(|(_, (_, s, d))| !s.is_empty() && d.iter().any(|x| want.contains_key(x))).unwrap();
    let dep = deps.iter().find(|x| want.contains_key(*x)).unwrap().clone();
    let pkg = label.trim_start_matches("//").split(':').next().unwrap().to_string();

    let briefs = c
        .call::<methods::TargetBrief>(&LabelsParams { labels: vec![label.clone(), "//no/such:thing".into()] })
        .unwrap();
    assert_eq!(briefs[0].as_ref().unwrap().kind, *kind);
    assert!(briefs[1].is_none());
    let info = c.call::<TargetInfo>(&LabelsParams { labels: vec![label.clone()] }).unwrap();
    assert_eq!(info[0].as_ref().unwrap().deps as usize, deps.len());
    let name = label.split(':').nth(1).unwrap();
    let res = c
        .call::<LabelResolve>(&ResolveParams { from_pkg: pkg.clone(), labels: vec![format!(":{name}"), label.clone()] })
        .unwrap();
    assert!(matches!(res[0], ResolutionWire::Target { .. }), "{res:?}");
    let comp = c
        .call::<LabelComplete>(&CompleteParams {
            prefix: format!("//{pkg}:{}", name.get(..2).unwrap()),
            from_pkg: String::new(),
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    assert!(comp.items.iter().any(|i| i.text.ends_with(name)), "{comp:?}");
    let dirs = c.call::<PackageLookup>(&DirsParams { dirs: vec![pkg.clone(), "nonexistent/dir".into()] }).unwrap();
    assert!(matches!(dirs[0], DirStateWire::Package { .. }), "{dirs:?}");
    // Paging pins the snapshot.
    let p1 = c
        .call::<PackageTargets>(&PackageTargetsParams {
            pkg: pkg.clone(),
            page: PageReq { cursor: None, limit: 2 },
            ..Default::default()
        })
        .unwrap();
    assert_eq!(p1.items.len(), 2);
    let p2 = c
        .call::<PackageTargets>(&PackageTargetsParams {
            pkg: pkg.clone(),
            page: PageReq { cursor: p1.next.clone(), limit: 500 },
            ..Default::default()
        })
        .unwrap();
    assert!(!p2.restarted);
    assert_eq!(p1.items.len() + p2.items.len(), p1.total.unwrap() as usize);
    let owners = c.call::<FileOwners>(&OwnersParams { paths: vec![srcs[0].clone()], executables: true }).unwrap();
    assert!(owners[0].direct.iter().any(|b| b.label == *label), "{owners:?}");
    let _ = c.call::<FileExecutables>(&ExecutablesParams { path: srcs[0].clone(), limit: 5 }).unwrap();
    let hits = c
        .call::<TargetSearch>(&SearchParams {
            query: name.to_string(),
            page: PageReq { cursor: None, limit: 5 },
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hits.items[0].target.label, *label, "exact name first");
    let build =
        ["BUILD.bazel", "BUILD"].iter().map(|f| format!("{pkg}/{f}")).find(|f| env.ws.join(f).is_file()).unwrap();
    let facts = c.call::<BuildfilePrefetch>(&PathParams { path: build.clone() }).unwrap();
    assert_eq!(facts.pkg, pkg);
    assert!(facts.loads.iter().all(|(_, ok)| *ok), "{:?}", facts.loads);
    assert!(facts.labels.iter().any(|(_, r)| matches!(r, ResolutionWire::Target { .. })));
    let top = c
        .call::<TreeChildren>(&TreeChildrenParams { root: root.clone(), node: String::new(), ..Default::default() })
        .unwrap();
    assert!(!top.items.is_empty());
    let pnode = c
        .call::<TreeChildren>(&TreeChildrenParams {
            root: root.clone(),
            node: format!("p:{pkg}"),
            ..Default::default()
        })
        .unwrap();
    assert!(
        pnode.items.iter().any(|n| n.label.contains(name)),
        "{:?}",
        pnode.items.iter().map(|n| &n.label).collect::<Vec<_>>()
    );
    let rev = c
        .call::<TreeReveal>(&TreeRevealParams {
            root: root.clone(),
            target: RevealTarget::Label { label: label.clone() },
        })
        .unwrap();
    assert_eq!(rev.last().unwrap(), &format!("p:{pkg}"));
    let rd = c
        .call::<GraphEdges>(&GraphEdgesParams {
            label: dep.clone(),
            dir: GraphDir::Rdeps,
            depth: 1,
            ..Default::default()
        })
        .unwrap();
    assert!(rd.items.iter().any(|r| r.to == *label), "{rd:?}");
    let stats = c.call::<IndexStatsM>(&NoParams {}).unwrap();
    assert!(stats.t1_complete && stats.targets as usize >= want.len(), "{stats:?}");

    // files.changed → delta → IndexChanged{[pkg]} in the session's outbox.
    let path = env.ws.join(&build);
    let mut t = std::fs::read_to_string(&path).unwrap();
    t.push_str("\n# rpc edit\n");
    std::fs::write(&path, t).unwrap();
    let r = c
        .call::<FilesChanged>(&FilesChangedParams {
            root: root.clone(),
            changes: vec![FileChange { path: build.clone(), kind: ChangeKind::Modified }],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r.affected_packages, 1);
    let mut after = 0;
    let deadline = std::time::Instant::now() + LONG;
    let mut got = false;
    while !got && std::time::Instant::now() < deadline {
        let page = c.call::<EventsPollM>(&EventsPoll { after, wait_ms: 0, max_bytes: 0 }).unwrap();
        after = page.next;
        got = page.events.iter().any(|raw| {
            serde_json::from_str::<EventFrame>(raw.get()).is_ok_and(|f| {
                matches!(&f.ev, Event::IndexChanged { scope: ChangeScope::Packages { packages }, .. } if packages.contains(&pkg))
            })
        });
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(got, "IndexChanged for the edited package");
    // sync.start{Reindex{Packages}} queues a delta and answers its job id.
    let job = c
        .call::<SyncStart>(&SyncStartParams {
            root: root.clone(),
            mode: SyncMode::Reindex { scope: ReindexScope::Packages { packages: vec![pkg.clone()] } },
            interactive: false,
        })
        .unwrap();
    assert!(job > 0);

    // External repositories (post-release: every one was indexed with 0 packages, since Bazel prints the packages of
    // a repository the root module sees by its apparent name without `--consistent_labels`; fake-bazel does too).
    // `index.repo` by apparent name: the package list names the canonical repository, and labels typed with the
    // apparent name resolve and complete against it.
    assert!(wait_until(|| lanes.jobs(None).is_empty() && !ix.busy(), LONG));
    let job = c
        .call::<SyncStart>(&SyncStartParams {
            root: root.clone(),
            mode: SyncMode::Reindex { scope: ReindexScope::ExternalRepo { repo: "ext_000".into() } },
            interactive: false,
        })
        .unwrap();
    assert!(job > 0);
    assert!(
        wait_until(
            || query.snapshot().is_ok_and(|s| s.indexed_repos().contains(&"ext_000+".to_string()))
                && lanes.jobs(None).is_empty()
                && !ix.busy(),
            LONG
        ),
        "@@ext_000+ indexed"
    );
    let snap = query.snapshot().unwrap();
    let ext_pkgs: Vec<String> = std::fs::read_to_string(env.gendir.join("query/ext/ext_000.ndjson"))
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| v.pointer("/rule/name").and_then(|n| n.as_str()).map(str::to_string))
        .filter_map(|l| l.split_once("//").and_then(|(_, r)| r.split_once(':')).map(|(p, _)| p.to_string()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    assert!(!ext_pkgs.is_empty());
    for p in &ext_pkgs {
        assert!(snap.package("ext_000+", p).is_some(), "@@ext_000+//{p} indexed");
    }
    assert_eq!(query.repos().canonical("ext_000").as_deref(), Some("ext_000+"), "learned from the package list");
    let pk = &ext_pkgs[0];
    let comp = c
        .call::<LabelComplete>(&CompleteParams {
            prefix: "@ext_000//".into(),
            from_pkg: String::new(),
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    assert!(!comp.items.is_empty() && comp.items.iter().all(|i| i.text.starts_with("@ext_000//")), "{comp:?}");
    assert!(comp.items.iter().any(|i| i.text == format!("@ext_000//{pk}")), "{comp:?}");
    let targets = c
        .call::<LabelComplete>(&CompleteParams {
            prefix: format!("@ext_000//{pk}:"),
            from_pkg: String::new(),
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    assert!(!targets.items.is_empty(), "{targets:?}");
    let ext_label = targets.items[0].text.clone();
    assert!(ext_label.starts_with(&format!("@ext_000//{pk}:")), "{targets:?}");
    let repos = c
        .call::<LabelComplete>(&CompleteParams {
            prefix: "@ext_0".into(),
            from_pkg: String::new(),
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    assert!(repos.items.iter().any(|i| i.text == "@ext_000//"), "{repos:?}");
    assert!(repos.items.iter().any(|i| i.text == "@@ext_000+//"), "{repos:?}");
    let res =
        c.call::<LabelResolve>(&ResolveParams { from_pkg: String::new(), labels: vec![ext_label.clone()] }).unwrap();
    assert!(matches!(res[0], ResolutionWire::Target { .. }), "{res:?}");
    let briefs = c.call::<methods::TargetBrief>(&LabelsParams { labels: vec![ext_label.clone()] }).unwrap();
    assert!(briefs[0].as_ref().is_some_and(|b| b.label.starts_with("@@ext_000+//")), "{briefs:?}");
    let in_pkg = c
        .call::<PackageTargets>(&PackageTargetsParams { pkg: format!("@ext_000//{pk}"), ..Default::default() })
        .unwrap();
    assert!(!in_pkg.items.is_empty());
    // By canonical name (the implicit path's key): `@@ext_001+//...`.
    c.call::<SyncStart>(&SyncStartParams {
        root: root.clone(),
        mode: SyncMode::Reindex { scope: ReindexScope::ExternalRepo { repo: "ext_001+".into() } },
        interactive: false,
    })
    .unwrap();
    assert!(
        wait_until(
            || query.snapshot().is_ok_and(|s| s.indexed_repos().contains(&"ext_001+".to_string()))
                && lanes.jobs(None).is_empty()
                && !ix.busy(),
            LONG
        ),
        "@@ext_001+ indexed"
    );
    let snap = query.snapshot().unwrap();
    assert!(snap.repos().contains(&"ext_001+".to_string()));
    let n = snap.stats();
    assert!(n.packages > 0, "{n:?}");
    ix.shutdown();
    lanes.shutdown();
    server.stop();
}

/// Post-release (§13.3 item 3 on ws-multilang): a workspace without `MODULE.bazel.lock` gets one from the first Bazel
/// command (the T1 package list). The lockfile "as last seen" stayed absent, so the next reconciliation (reopening the
/// project) diffed the new lockfile against nothing: every repository in it counted as changed, every package using
/// one was re-queried and the indexed external repositories were indexed again. The full T1 records the lockfile
/// Bazel left after its package list.
#[test]
fn a_lockfile_written_during_the_first_index_is_no_change() {
    let env = Env::new("lockfile", GEN, json!({}));
    let lock = |name: &str| format!("\"https://bcr.bazel.build/modules/{name}/1.0/MODULE.bazel\": \"h-{name}\"");
    let text = format!(
        "{{\"lockFileVersion\": 18, \"registryFileHashes\": {{{}, {}}}, \"moduleExtensions\": {{}}}}\n",
        lock("ext_000"),
        lock("ext_001")
    );
    let cfg = env.config(&env.ws, &env.state);
    let copy = cfg.lock_copy();
    let ix = Ix::start_gated(&env, cfg);
    // The T0 walk ran (its hint base is installed) with no lockfile in the workspace.
    assert!(wait_until(|| ix.query.snapshot().is_ok_and(|s| s.stats().packages > 0), LONG), "T0 base");
    assert!(ix.ix.flush(Duration::from_secs(10)));
    assert!(!copy.exists(), "no lockfile seen yet");
    // "Bazel" writes the lockfile before the first full T1 lists the packages.
    std::fs::write(env.ws.join("MODULE.bazel.lock"), &text).unwrap();
    ix.ix.set_gate(|| true);
    assert!(ix.wait_complete(LONG));
    assert_eq!(std::fs::read_to_string(&copy).ok().as_deref(), Some(text.as_str()), "recorded by the full T1");
    // Reopening: the reconciliation finds nothing to re-query.
    let deltas = env.query_ends("/shards/d-").len();
    let r = ix.ix.files_changed(vec![], true, Duration::from_secs(30));
    assert_eq!(r.affected_packages, 0, "{r:?}");
    assert!(ix.settle(LONG));
    assert_eq!(env.query_ends("/shards/d-").len(), deltas, "no delta query");
    // A real change of the lockfile afterwards is still one.
    std::fs::write(env.ws.join("MODULE.bazel.lock"), text.replace("h-ext_000", "h-ext_000-v2")).unwrap();
    let r = ix.ix.files_changed(vec![], true, Duration::from_secs(30));
    assert!(ix.settle(LONG));
    assert_ne!(
        std::fs::read_to_string(&copy).ok().as_deref(),
        Some(text.as_str()),
        "the changed lockfile is the one seen now ({r:?})"
    );
    ix.stop();
}

/// Reconciliation through git (§5.5.1 (b)/(c)): edits nobody reported are found by `files.changed{reconcile}`.
#[test]
fn reconciliation_via_git_finds_unreported_edits() {
    let env = Env::new("git", GEN, json!({}));
    let git = |args: &[&str]| {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(&env.ws)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        st.is_ok_and(|s| s.success())
    };
    if !git(&["init", "-q", "."]) {
        eprintln!("no git: skipped");
        return;
    }
    assert!(git(&["-c", "user.email=t@example.invalid", "-c", "user.name=t", "add", "-A"]));
    assert!(git(&["-c", "user.email=t@example.invalid", "-c", "user.name=t", "commit", "-q", "-m", "x"]));
    let mut cfg = env.config(&env.ws, &env.state);
    cfg.git = None;
    let ix = Ix::start(&env, cfg);
    assert!(ix.wait_complete(LONG));
    assert!(wait_until(|| ix.ix.shared().status().commit.is_some(), Duration::from_secs(10)), "HEAD recorded");
    let listed = listed_packages(&env);
    // One committed change (HEAD moves) and one uncommitted edit.
    let (a, b) = (listed[3].clone(), listed[8].clone());
    let fa = ["BUILD.bazel", "BUILD"].iter().map(|f| env.ws.join(&a).join(f)).find(|p| p.is_file()).unwrap();
    let fb = ["BUILD.bazel", "BUILD"].iter().map(|f| env.ws.join(&b).join(f)).find(|p| p.is_file()).unwrap();
    std::fs::write(&fa, std::fs::read_to_string(&fa).unwrap() + "\n# committed\n").unwrap();
    assert!(git(&["-c", "user.email=t@example.invalid", "-c", "user.name=t", "commit", "-q", "-am", "y"]));
    std::fs::write(&fb, std::fs::read_to_string(&fb).unwrap() + "\n# dirty\n").unwrap();
    let before = env.query_ends("/shards/d-").len();
    let r = ix.ix.files_changed(vec![], true, Duration::from_secs(30));
    assert_eq!(r.affected_packages, 2, "{r:?}");
    assert!(ix.settle(LONG));
    assert_eq!(env.query_ends("/shards/d-").len(), before + 1, "one delta batch for both packages");
    let changed: Vec<String> = ix.sink.changed().into_iter().flatten().flatten().collect();
    assert!(changed.contains(&a) && changed.contains(&b), "{changed:?}");
    ix.stop();
}
