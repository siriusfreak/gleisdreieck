//! Time limits of the sync's metadata commands (`gd_bazel_cli::timeouts`): a command that never finishes is stopped
//! and the sync continues with that step's fallback; waiting for the server lock does not count; repeated progress
//! lines do not flood the console.

use super::*;
use crate::fake::TranscriptChunk;
use crate::{HostIo, Request};
use gd_bazel_cli::timeouts;

/// The root repository mapping of a project with two rule-set modules (no transitive dump needed).
const ROOT_MAPPING: &str = r#"{"":"","ws_minimal":"","bazel_tools":"bazel_tools","rules_java":"rules_java+","py":"rules_python+","maven":"rules_jvm_external++maven+maven"}"#;

/// A Bazel command that prints `(hh:mm:ss) no actions running` every second for ten minutes before it would end.
fn hanging(argv_prefix: &[&str], stdout_at_end: &str) -> Transcript {
    let mut t = Transcript::simple(argv_prefix, "", "Computing main repo mapping: \n", 0);
    for s in 1..600u64 {
        let line = format!("({:02}:{:02}:{:02}) no actions running\n", 10 + s / 3600, (s / 60) % 60, s % 60);
        t.chunks.push(TranscriptChunk { stdout: String::new(), stderr: line, after_ms: 1_000 });
    }
    t.chunk(1_000, stdout_at_end, "")
}

/// ws-minimal whose MODULE.bazel declares `rules_java` and `rules_python` (as `py`), info/probe/query transcripts.
fn io_with_module(module: &str) -> FakeIo {
    let mut io = io_with(&["01-info.json", "02-build.json", "07-query.json"]);
    io.add_project_file(ROOT, "MODULE.bazel", module);
    io
}

fn spawned_with(io: &FakeIo, prefix: &[&str]) -> Vec<Vec<String>> {
    io.spawned()
        .iter()
        .map(|s| s.args.clone())
        .filter(|a| a.len() >= prefix.len() && a.iter().zip(prefix).all(|(x, y)| x == y))
        .collect()
}

/// The reported bug: `mod graph` never finishes. With a MODULE.bazel the parser cannot use, the sync falls back to
/// `mod graph`, stops it after the time limit and continues with the repository mapping's module names; the rule-set
/// repositories are still asked with `mod show_repo` and the sync completes.
#[test]
fn mod_graph_never_finishes_sync_completes_after_timeout() {
    let module = "module(name = \"ws_minimal\")\nbazel_dep(name = \"rules_java\", version = \"8.11.0\")\n\
                  bazel_dep(name = \"rules_python\", version = \"1.4.1\", repo_name = \"py\")\n\
                  [bazel_dep(name = n) for n in EXTRA]\n";
    let mut io = io_with_module(module);
    io.push_transcript(Transcript::simple(&["mod", "dump_repo_mapping"], &format!("{ROOT_MAPPING}\n"), "", 0));
    io.push_transcript(hanging(&["mod", "graph"], "{}"));
    io.push_transcript(Transcript::simple(&["mod", "show_repo"], "", "", 0));
    io.push_transcript(transcript("06-build.json"));
    io.push_transcript(transcript("09-mod.json"));
    let mut e = Engine::new();
    let s = settings();
    let started = io.now_ms();
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    let spawns = spawn_summary(&io);
    let graph = spawns.iter().position(|s| s == "mod graph").expect("mod graph ran");
    assert_eq!(spawns.get(graph + 1).map(String::as_str), Some("mod show_repo"), "{spawns:?}");
    assert!(spawns.iter().skip(graph).any(|s| s == "build --tool_tag"), "{spawns:?}");
    // Stopped after the limit, not after the 10 minutes the command would have taken.
    let elapsed = io.now_ms() - started;
    assert!(elapsed < 120_000, "{elapsed} ms");
    assert_eq!(io.killed().len(), 1, "the mod graph process is stopped");

    let out = outputs(&effects);
    assert!(out.contains("cannot be read from MODULE.bazel"), "{out}");
    assert!(out.contains(&format!("asking `bazel mod graph` (at most {} s)", timeouts::MOD_GRAPH_S)), "{out}");
    let msg = format!(
        "resolving repositories (mod graph): timed out after {} s; continuing without the module graph",
        timeouts::MOD_GRAPH_S
    );
    assert!(out.contains(&format!("[gleisdreieck] {msg}\n")), "{out}");
    assert!(out.contains("module dependencies taken from the repository mapping: [rules_java, rules_python]"), "{out}");
    assert!(out.contains("[gleisdreieck] stopped (timed out after 45 s"), "{out}");
    // The rule sets of the mapping's modules are asked about.
    let show = spawned_with(&io, &["mod", "show_repo"]);
    assert_eq!(show.first().map(|a| a[2..].to_vec()), Some(vec!["@py".to_string(), "@rules_java".to_string()]));
    // Status while it continues, and the final tooltip.
    assert!(statuses(&effects).contains(&format!("Bazel: {msg}")), "{:?}", statuses(&effects));
    let (_, tooltip) = last_status(&effects);
    assert!(tooltip.contains(&msg), "{tooltip}");
    // ≈ 45 identical progress lines are collapsed in the console.
    assert!(out.matches("no actions running").count() <= 2, "{out}");
    assert!(out.contains("[gleisdreieck] (previous line repeated "), "{out}");
    assert_clean(&io);
}

/// A usable MODULE.bazel: no `mod graph` at all; the same rule-set repositories are asked about.
#[test]
fn module_file_replaces_mod_graph() {
    let module = "module(name = \"ws_minimal\")\nJAVA = \"8.11.0\"\nbazel_dep(name = \"rules_java\", version = JAVA)\n\
                  include(\"//:py.MODULE.bazel\")\n";
    let mut io = io_with_module(module);
    io.add_project_file(
        ROOT,
        "py.MODULE.bazel",
        "bazel_dep(name = \"rules_python\", version = \"1.4.1\", repo_name = \"py\")\n",
    );
    io.push_transcript(Transcript::simple(&["mod", "dump_repo_mapping"], &format!("{ROOT_MAPPING}\n"), "", 0));
    io.push_transcript(Transcript::simple(&["mod", "show_repo"], "", "", 0));
    io.push_transcript(transcript("06-build.json"));
    io.push_transcript(transcript("09-mod.json"));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    assert!(spawned_with(&io, &["mod", "graph"]).is_empty());
    let out = outputs(&effects);
    assert!(
        out.contains("MODULE.bazel, py.MODULE.bazel: 2 direct module dependencies (mod graph not needed)"),
        "{out}"
    );
    let show = spawned_with(&io, &["mod", "show_repo"]);
    assert_eq!(show.first().map(|a| a[2..].to_vec()), Some(vec!["@py".to_string(), "@rules_java".to_string()]));
    assert!(!out.contains("timed out"), "{out}");
    assert_clean(&io);
}

/// `mod dump_repo_mapping` hangs: stopped after its limit, the repository mapping is disabled (its failure fallback)
/// and the sync still completes; a `mod show_repo` that first waits 100 s for the server lock is not stopped.
#[test]
fn dump_repo_mapping_timeout_and_lock_wait_not_counted() {
    let mut io =
        io_with_module("module(name = \"ws_minimal\")\nbazel_dep(name = \"rules_java\", version = \"8.11.0\")\n");
    io.push_transcript(hanging(&["mod", "dump_repo_mapping"], &format!("{ROOT_MAPPING}\n")));
    let lock =
        "Another command (pid=4242) is running. Waiting for it to complete on the server (server_pid=99187)...\n";
    let show = Transcript::simple(&["mod", "show_repo"], "", lock, 0).chunk(100_000, "", "").chunk(1_000, "", "");
    io.push_transcript(show);
    io.push_transcript(transcript("06-build.json"));
    io.push_transcript(transcript("09-mod.json"));
    let mut e = Engine::new();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    let out = outputs(&effects);
    let msg = format!(
        "resolving repositories (mod dump_repo_mapping): timed out after {} s; continuing without the repository \
         mapping",
        timeouts::MOD_DUMP_REPO_MAPPING_S
    );
    assert!(out.contains(&msg), "{out}");
    assert_eq!(out.matches("timed out after").count(), 2, "only the dump (log line + stop line): {out}");
    assert!(statuses(&effects).contains(&"Bazel: waiting for another command".to_string()));
    let show = spawned_with(&io, &["mod", "show_repo"]);
    assert_eq!(show.first().map(|a| a[2..].to_vec()), Some(vec!["@rules_java".to_string()]));
    assert_eq!(io.killed().len(), 1, "only the dump is stopped");
    assert_clean(&io);
}

/// A command that waited for the server lock and then hangs printing only lines that are neither progress nor a phase
/// (`no actions running`): the clock restarts at its first line after the lock message, so it is still stopped.
#[test]
fn hang_after_a_lock_wait_still_times_out() {
    let mut io =
        io_with_module("module(name = \"ws_minimal\")\nbazel_dep(name = \"rules_java\", version = \"8.11.0\")\n");
    io.push_transcript(Transcript::simple(&["mod", "dump_repo_mapping"], &format!("{ROOT_MAPPING}\n"), "", 0));
    let lock =
        "Another command (pid=4242) is running. Waiting for it to complete on the server (server_pid=99187)...\n";
    let mut show = Transcript::simple(&["mod", "show_repo"], "", lock, 0);
    for s in 30..600u64 {
        let line = format!("(10:{:02}:{:02}) no actions running\n", s / 60, s % 60);
        let after_ms = if s == 30 { 30_000 } else { 1_000 };
        show.chunks.push(TranscriptChunk { stdout: String::new(), stderr: line, after_ms });
    }
    io.push_transcript(show.chunk(1_000, "", ""));
    io.push_transcript(transcript("06-build.json"));
    io.push_transcript(transcript("09-mod.json"));
    let mut e = Engine::new();
    let started = io.now_ms();
    e.submit(&mut io, ROOT, &settings(), Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, ROOT);
    assert_eq!(finished(&effects), vec![(JobKind::Sync, true)], "{}", outputs(&effects));
    let out = outputs(&effects);
    let msg = format!("resolving repositories (mod show_repo): timed out after {} s", timeouts::MOD_SHOW_REPO_S);
    assert!(out.contains(&msg), "{out}");
    let elapsed = io.now_ms() - started;
    assert!(
        elapsed < 300_000,
        "stopped ≈ 30 s lock wait + {} s, not after 600 s: {elapsed} ms",
        timeouts::MOD_SHOW_REPO_S
    );
    assert_eq!(io.killed().len(), 1, "the show_repo process is stopped");
    assert_clean(&io);
}
