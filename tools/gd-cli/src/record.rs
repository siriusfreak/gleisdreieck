//! `gd-cli record <ws> --bazel <ver>` — stage-2 recording (docs/DESIGN.md §5.2 WP12b, §6.7): the real engine drives
//! a first open (quick sync + full sync with the **real** `gd_sync::aspect::materialize()`, not the hand-materialised
//! aspect of stage 1), a plugin build of `//...` and, with `--tests`, every exported per-target test configuration,
//! against real Bazel in a scratch copy of the workspace. Every process run becomes a FakeIo transcript in the §6.7
//! format, so `FakeIo::from_transcripts(<out>/transcripts)` replays the session through the engine.
//!
//! Output (default `fixtures/recorded/bazel-<ver>/<ws>/stage2/`, a sibling of the stage-1 files so their consumers
//! are not disturbed):
//! - `transcripts/<NN>-<cmd>.json`: `argv_prefix` (the full argv with every value that holds a host path, the root
//!   hash or the plugin version cut after its `=`, so the replay matches the engine's argv exactly up to those),
//!   `argv`, `chunks` (output grouped per 500 ms, ≤ 1 MiB per stream, UTF-8 kept whole; `after_ms` since the
//!   previous chunk; a final empty chunk carries the delay until the exit), `exit`, `duration_ms`, `writes`;
//! - `writes`: `from_arg` BEP/script files (`bep-<NN>-<cmd>.json`, `run-scripts/<NN>.sh`), every external file the
//!   engine read after that run (`abs`, info files in `infos/`, others in `external/`) and the test.xml files named by
//!   a test run's BEP (`testlogs/<NN>/…`);
//! - `info.txt` (stdout of the `bazel info` run), `effects.jsonl` (the session's effects in the e2e golden form),
//!   `session.json` (the requests submitted after the first open, for the replay) and `MANIFEST.md`.
//!
//! Bazel runs with a clean environment (HOME, USER=gd-user, LOGNAME=gd-user, LANG, TMPDIR=/tmp, PATH,
//! USE_BAZEL_VERSION — BEP copies the client environment) and the startup options `--output_user_root=<our>
//! --nohome_rc --nosystem_rc` (not part of the recorded argv). Everything is normalised like stage 1: `$EXEC_ROOT`,
//! `$OUTPUT_BASE`, `$OUTPUT_USER_ROOT`, `$DATA`, `$WORKSPACE`, `$HOME`, `$DARWIN_USER_DIR` (both `/private` spellings),
//! host name → `gd-host`, user name → `gd-user`. Bazel < 7 is refused (D11) and `bazel info release` must equal
//! `--bazel`.

use crate::args::{Args, Spec};
use crate::driver::Driven;
use crate::hostio::{EnvMode, ExternalRead, RecordedRun};
use crate::normalise::Normaliser;
use crate::session::{self, Session, write_out};
use gd_engine::gd_bep::{BepModel, BepReader};
use gd_engine::persist::names;
use gd_engine::{Exit, Request};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// Usage line.
pub const USAGE: &str = "gd-cli record <ws-minimal|ws-multilang|path> --bazel <ver> [--out <dir>] [--work <dir>] \
                         [--output-user-root <dir>] [--tests] [--no-build] [--no-clean] [--expunge] [--bazel-bin <path>] \
                         [--verbose]";

/// Output grouping window of the transcripts (as stage 1).
pub const BUCKET_MS: u64 = 500;
/// Most bytes per stream in one transcript chunk (the host's per-poll limit).
const CHUNK_BYTES: usize = 1 << 20;
/// Repository root (for the default fixture and output paths).
const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// One transcript chunk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecChunk {
    /// Stdout text.
    pub stdout: String,
    /// Stderr text.
    pub stderr: String,
    /// Delay since the previous chunk (the spawn for the first).
    pub after_ms: u64,
}

/// Moves the longest valid UTF-8 prefix of `carry` into a string; an incomplete trailing sequence stays in `carry`
/// (unless `last`), invalid bytes become U+FFFD.
fn utf8_take(carry: &mut Vec<u8>, last: bool) -> String {
    let cut = match std::str::from_utf8(carry) {
        Ok(_) => carry.len(),
        Err(e) if e.error_len().is_none() && !last => e.valid_up_to(),
        Err(_) => carry.len(),
    };
    let text = String::from_utf8_lossy(carry.get(..cut).unwrap_or_default()).into_owned();
    carry.drain(..cut);
    text
}

/// Splits `s` into pieces of at most `max` bytes on char boundaries.
fn split_text(s: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while rest.len() > max {
        let cut = rest.floor_char_boundary(max).max(1);
        let cut = if rest.is_char_boundary(cut) { cut } else { rest.ceil_char_boundary(cut) };
        let (head, tail) = rest.split_at(cut);
        out.push(head.to_string());
        rest = tail;
    }
    out.push(rest.to_string());
    out
}

/// Groups output events into [`BUCKET_MS`] windows (§6.7 chunks) and appends the final empty chunk carrying the
/// delay until the exit (`duration_ms`).
pub fn chunks_of(events: &[crate::hostio::OutputEvent], duration_ms: u64) -> Vec<RecChunk> {
    let mut out = Vec::new();
    let (mut carry_out, mut carry_err) = (Vec::new(), Vec::new());
    let mut prev_at = 0u64;
    let mut i = 0;
    while i < events.len() {
        let bucket = events.get(i).map_or(0, |e| e.0 / BUCKET_MS);
        let mut at = 0;
        while let Some((t, is_err, bytes)) = events.get(i).filter(|e| e.0 / BUCKET_MS == bucket) {
            if *is_err { &mut carry_err } else { &mut carry_out }.extend_from_slice(bytes);
            at = *t;
            i += 1;
        }
        let last = i >= events.len();
        let (o, e) = (utf8_take(&mut carry_out, last), utf8_take(&mut carry_err, last));
        let (os, es) = (split_text(&o, CHUNK_BYTES), split_text(&e, CHUNK_BYTES));
        for k in 0..os.len().max(es.len()) {
            out.push(RecChunk {
                stdout: os.get(k).cloned().unwrap_or_default(),
                stderr: es.get(k).cloned().unwrap_or_default(),
                after_ms: if k == 0 { at.saturating_sub(prev_at) } else { 0 },
            });
        }
        prev_at = at;
    }
    out.push(RecChunk { after_ms: duration_ms.saturating_sub(prev_at), ..RecChunk::default() });
    out
}

/// The `argv_prefix` of a recorded argv (already normalised): every element up to the end, with `--flag=value`
/// elements whose value holds a placeholder (`$…`), the root hash `<h>`/`hash` or the plugin version cut after the
/// `=`; the prefix ends before the first other element holding such a value.
pub fn argv_prefix(argv: &[String], hash: &str) -> Vec<String> {
    let volatile = |s: &str| s.contains('$') || (!hash.is_empty() && s.contains(hash)) || s.contains("<h>");
    let mut out = Vec::new();
    for a in argv {
        if let Some((flag, value)) = a.split_once('=')
            && flag.starts_with("--")
        {
            if volatile(value) || flag == "--tool_tag" {
                out.push(format!("{flag}="));
            } else {
                out.push(a.clone());
            }
        } else if volatile(a) {
            break;
        } else {
            out.push(a.clone());
        }
    }
    out
}

/// Short command name of an argv for the transcript file name (startup options skipped).
fn cmd_name(argv: &[String]) -> String {
    argv.iter().find(|a| !a.starts_with('-')).map_or_else(|| "bazel".to_string(), |c| c.replace(['/', ' '], "_"))
}

/// File name (inside the recording) for an external file the engine read.
fn external_name(abs_norm: &str, used: &mut BTreeSet<String>) -> String {
    let base = gd_engine::gd_core::paths::file_name(abs_norm);
    let mut name = if let Some(stem) = base.strip_suffix(".intellij-info.txt") {
        // Same label in two output directories: suffix the output directory (stage-1 convention).
        let mut n = format!("infos/{stem}.json");
        if used.contains(&n) {
            let outdir = abs_norm.split("/bazel-out/").nth(1).and_then(|r| r.split('/').next()).unwrap_or("dup");
            n = format!("infos/{stem}@{outdir}.json");
        }
        n
    } else {
        let flat: String = abs_norm
            .trim_start_matches('$')
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+' | '@') { c } else { '_' })
            .collect();
        format!("external/{flat}")
    };
    let mut k = 2;
    while used.contains(&name) {
        name = format!("{name}.{k}");
        k += 1;
    }
    used.insert(name.clone());
    name
}

/// A transcript (as JSON) plus the files it refers to (`rel path → content`).
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    /// File name below `transcripts/`.
    pub name: String,
    /// The transcript.
    pub json: Value,
    /// Normalised argv (for the manifest).
    pub argv: Vec<String>,
    /// Content files.
    pub files: Vec<(String, String)>,
}

/// test.xml files named by a test run's BEP: `(abs, content)` (read from disk now).
fn test_xmls(bep_text: &str, exec_root: &str) -> Vec<(String, String)> {
    let mut reader = BepReader::new();
    let mut model = BepModel::new();
    for e in reader.feed_full_text(bep_text) {
        model.apply(&e);
    }
    let mut out = Vec::new();
    for (_, _, _, _, path) in model.test_xml_locations(exec_root) {
        if let Ok(text) = std::fs::read_to_string(&path)
            && !out.iter().any(|(p, _)| p == &path)
        {
            out.push((path, text));
        }
    }
    out
}

/// Turns the recorded runs and reads of a session into transcripts. `n` normalises every text; `exec_root` is the
/// real execution root (test.xml lookup); `hash` the recording root's hash (cut from `argv_prefix`).
pub fn transcripts(
    runs: &[RecordedRun],
    reads: &[ExternalRead],
    n: &Normaliser,
    exec_root: &str,
    hash: &str,
) -> Vec<Recorded> {
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for (i, run) in runs.iter().enumerate() {
        let nn = format!("{:02}", i + 1);
        let argv: Vec<String> = run.args.iter().map(|a| n.apply(a)).collect();
        let cmd = cmd_name(&argv);
        let name = format!("{nn}-{cmd}.json");
        let mut files = Vec::new();
        let mut writes = Vec::new();
        for (flag, _path, text) in &run.outputs {
            let file =
                if flag == "--script_path" { format!("run-scripts/{nn}.sh") } else { format!("bep-{nn}-{cmd}.json") };
            files.push((file.clone(), n.apply(text)));
            writes.push(json!({"from_arg": flag, "file": file}));
            if flag == "--build_event_json_file" {
                for (abs, text) in test_xmls(text, exec_root) {
                    let rel = abs.split("/testlogs/").nth(1).unwrap_or("test.xml");
                    let file = format!("testlogs/{nn}/{rel}");
                    files.push((file.clone(), n.apply(&text)));
                    writes.push(json!({"abs": n.apply(&abs), "file": file}));
                }
            }
        }
        // External files read after this run ended and before the next one ended.
        let next_end = runs.get(i + 1).map_or(u64::MAX, |r| r.ended_ms);
        for r in reads.iter().filter(|r| (i == 0 || r.at_ms >= run.ended_ms) && r.at_ms < next_end) {
            let abs = n.apply(&r.abs);
            if writes.iter().any(|w| w.get("abs").and_then(Value::as_str) == Some(abs.as_str())) {
                continue;
            }
            let file = external_name(&abs, &mut used);
            files.push((file.clone(), n.apply(&r.text)));
            writes.push(json!({"abs": abs, "file": file}));
        }
        let chunks: Vec<Value> = chunks_of(&run.events, run.duration_ms)
            .into_iter()
            .map(|c| json!({"after_ms": c.after_ms, "stderr": n.apply(&c.stderr), "stdout": n.apply(&c.stdout)}))
            .collect();
        let exit = match run.exit {
            Exit::Code(c) => json!(c),
            Exit::Killed => json!("killed"),
        };
        let json = json!({
            "argv": argv,
            "argv_prefix": argv_prefix(&argv, hash),
            "chunks": chunks,
            "duration_ms": run.duration_ms,
            "exit": exit,
            "writes": writes,
        });
        out.push(Recorded { name, json, argv, files });
    }
    out
}

/// Copies a workspace for recording: no `bazel-*` symlinks, `.bazelbsp/`, `.e2e.bazelrc`, `expected/`, `.git`.
pub fn copy_workspace(src: &Path, dst: &Path) -> Result<(), String> {
    fn skip(name: &str) -> bool {
        name.starts_with("bazel-") || matches!(name, ".bazelbsp" | ".e2e.bazelrc" | "expected" | ".git")
    }
    fn walk(src: &Path, dst: &Path, top: bool) -> Result<(), String> {
        std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
        let rd = std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
        for e in rd.filter_map(Result::ok) {
            let name = e.file_name().to_string_lossy().into_owned();
            if top && skip(&name) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            let to = dst.join(&name);
            if ft.is_dir() {
                walk(&e.path(), &to, false)?;
            } else if ft.is_file() {
                std::fs::copy(e.path(), &to).map_err(|err| format!("{}: {err}", e.path().display()))?;
            }
        }
        Ok(())
    }
    if dst.exists() {
        std::fs::remove_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    walk(src, dst, true)
}

/// Resolves `ws-minimal` / `ws-multilang` to the fixture, anything else as a path.
fn resolve_ws(arg: &str) -> Result<PathBuf, String> {
    let p = Path::new(arg);
    if p.is_dir() && arg.contains('/') {
        return std::fs::canonicalize(p).map_err(|e| format!("{arg}: {e}"));
    }
    let fixture = Path::new(REPO).join("fixtures").join(arg);
    if fixture.is_dir() {
        return std::fs::canonicalize(&fixture).map_err(|e| format!("{}: {e}", fixture.display()));
    }
    std::fs::canonicalize(p).map_err(|e| format!("{arg}: {e}"))
}

/// The clean child environment of a recording.
fn clean_env(bazel: &str, version: &str) -> Vec<(String, String)> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let bin_dir = gd_engine::gd_core::paths::parent(bazel).filter(|d| !d.is_empty()).unwrap_or("/usr/local/bin");
    vec![
        ("HOME".into(), home),
        ("USER".into(), "gd-user".into()),
        ("LOGNAME".into(), "gd-user".into()),
        ("LANG".into(), "en_US.UTF-8".into()),
        ("TMPDIR".into(), "/tmp".into()),
        ("PATH".into(), format!("{bin_dir}:/usr/bin:/bin:/usr/sbin:/sbin")),
        ("USE_BAZEL_VERSION".into(), version.into()),
    ]
}

/// Runs an unrecorded maintenance command (`clean`, `shutdown`, `clean --expunge`) in `ws`.
fn maintenance(bazel: &str, startup: &[String], env: &[(String, String)], ws: &Path, args: &[&str]) {
    let _ = Command::new(bazel)
        .args(startup)
        .args(args)
        .current_dir(ws)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// `| transcript | argv | exit | duration | outputs |` rows.
fn manifest(ws_name: &str, ver: &str, recs: &[Recorded], notes: &[String]) -> String {
    let mut m = String::new();
    let _ = writeln!(m, "# Stage-2 recording — Bazel {ver}, {ws_name}\n");
    let _ = writeln!(
        m,
        "Generated by `gd-cli record {ws_name} --bazel {ver}` (WP12b, DESIGN.md §6.7). Do not edit by hand; re-run the \
         command instead.\n\nUnlike stage 1 (`../`, `scripts/record-fixtures.sh` with the hand-materialised aspect), these \
         transcripts are the processes the **engine itself** ran through `StdHostIo` on a first open of a scratch copy of \
         the workspace: quick sync, full sync with the aspect written by `gd_sync::aspect::materialize()`, then the \
         listed follow-up requests. `FakeIo::from_transcripts(\"…/stage2/transcripts\")` replays the session; \
         `tools/gd-cli` tests do exactly that and compare the effects with `effects.jsonl`.\n"
    );
    let _ = writeln!(
        m,
        "## Normalisation\nHost paths are replaced in every file, most specific first and in both the `/private/tmp` and \
         `/tmp` spelling: `$EXEC_ROOT`, `$OUTPUT_BASE`, `$OUTPUT_USER_ROOT`, `$DATA` (the plugin data dir), \
         `$WORKSPACE`, `$STATE`, `$HOME`, `$DARWIN_USER_DIR`; the host name becomes `gd-host` and the user name \
         `gd-user` (whole words). Bazel ran with a clean environment (HOME, USER=gd-user, LOGNAME=gd-user, LANG, \
         TMPDIR=/tmp, PATH, USE_BAZEL_VERSION) and the startup options `--output_user_root=$OUTPUT_USER_ROOT \
         --nohome_rc --nosystem_rc`, which are not part of the recorded argv. Data-dir file names keep the recording \
         root's hash; `argv_prefix` cuts every value holding a placeholder, that hash or the plugin version after its \
         `=`.\n"
    );
    let _ = writeln!(
        m,
        "## Transcripts\nFields: `argv_prefix`, `argv`, `chunks` (output grouped per {BUCKET_MS} ms; `after_ms` since the \
         previous chunk or the spawn; a final empty chunk carries the delay until the exit), `exit`, `duration_ms`, \
         `writes` (`from_arg` BEP/script files; `abs` = external files the engine read after the run — aspect info \
         files in `infos/`, others in `external/` — and the test.xml files of test runs in `testlogs/<NN>/`).\n"
    );
    for n in notes {
        let _ = writeln!(m, "- {n}");
    }
    if !notes.is_empty() {
        m.push('\n');
    }
    m.push_str("| Transcript | Command (normalised argv) | Exit | Duration | Outputs |\n|---|---|---|---|---|\n");
    for r in recs {
        let shown: Vec<String> = r
            .argv
            .iter()
            .map(|a| {
                if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-$<>".contains(c)) {
                    a.clone()
                } else {
                    format!("'{}'", a.replace('\'', "'\\''"))
                }
            })
            .collect();
        let exit = r.json.get("exit").map(|e| e.to_string().trim_matches('"').to_string()).unwrap_or_default();
        let dur = r.json.get("duration_ms").and_then(Value::as_u64).unwrap_or(0);
        let files: Vec<&str> = r.files.iter().map(|(f, _)| f.as_str()).collect();
        let outputs = if files.len() > 4 {
            format!("{} … ({} files)", files.get(..3).unwrap_or_default().join(", "), files.len())
        } else {
            files.join(", ")
        };
        let _ =
            writeln!(m, "| `transcripts/{}` | `bazel {}` | {exit} | {dur} ms | {outputs} |", r.name, shown.join(" "));
    }
    m
}

/// `gd-cli record …`.
pub fn main(argv: &[String]) -> Result<ExitCode, String> {
    let a = Args::parse(
        argv,
        &Spec {
            values: &["bazel", "out", "work", "output-user-root", "bazel-bin", "timeout"],
            switches: &["tests", "no-build", "no-clean", "expunge", "verbose"],
        },
    )?;
    let [ws_arg] = a.positional.as_slice() else { return Err(format!("usage: {USAGE}")) };
    let ver = a.value("bazel").ok_or_else(|| format!("--bazel <version> is required\nusage: {USAGE}"))?.to_string();
    session::guard_version(Some(&ver))?;
    let src = resolve_ws(ws_arg)?;
    let ws_name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "ws".into());
    let out = a
        .value("out")
        .map_or_else(|| Path::new(REPO).join(format!("fixtures/recorded/bazel-{ver}/{ws_name}/stage2")), PathBuf::from);
    let work = PathBuf::from(a.value("work").unwrap_or("/tmp/gd-e2e/record2")).join(&ver);
    let our = a.value("output-user-root").unwrap_or("/tmp/gd-e2e-bazel").to_string();
    let bazel = a.value("bazel-bin").map(str::to_string).unwrap_or_else(session::default_bazel);
    let copy = work.join(&ws_name);
    let state = work.join(format!("{ws_name}.state"));

    copy_workspace(&src, &copy)?;
    std::fs::write(copy.join(".bazelversion"), format!("{ver}\n")).map_err(|e| e.to_string())?;
    let lock = src.join("MODULE.bazel.lock");
    if lock.is_file() && session::pinned_version(&src).as_deref() == Some(ver.as_str()) {
        let _ = std::fs::copy(&lock, copy.join("MODULE.bazel.lock"));
    }
    let _ = std::fs::remove_dir_all(&state);
    let env = clean_env(&bazel, &ver);
    let startup = vec![format!("--output_user_root={our}"), "--nohome_rc".into(), "--nosystem_rc".into()];
    if !a.has("no-clean") {
        eprintln!("gd-cli: bazel clean + shutdown (not recorded)");
        maintenance(&bazel, &startup, &env, &copy, &["clean"]);
        maintenance(&bazel, &startup, &env, &copy, &["shutdown"]);
    }

    // The session: same flags as `gd-cli sync`, plus the recording host settings.
    let mut sargv = vec!["--state".to_string(), state.to_string_lossy().into_owned(), "--any-bazel".into()];
    sargv.extend(["--bazel-bin".to_string(), bazel.clone()]);
    if let Some(t) = a.value("timeout") {
        sargv.extend(["--timeout".to_string(), t.to_string()]);
    }
    if a.has("verbose") {
        sargv.push("--verbose".into());
    }
    let sa = Args::parse(&sargv, &Spec { values: session::COMMON_VALUES, switches: session::COMMON_SWITCHES })?;
    let mut s = Session::open(&copy.to_string_lossy(), &sa, &state, session::settings_from(&sa)?)?;
    s.io.set_env(EnvMode::Clean(env.clone()));
    s.io.set_startup(startup.clone());
    s.io.set_recording(true);

    let mut driven = s.open_project();
    let mut ok = driven.all_ok();
    let mut requests: Vec<Value> = Vec::new();
    let mut notes = vec![format!(
        "First open (`open_project`, syncOnOpen=ifNeeded): {}.",
        driven
            .finished()
            .iter()
            .map(|(k, ok)| format!("{k:?} {}", if *ok { "ok" } else { "FAILED" }))
            .collect::<Vec<_>>()
            .join(", ")
    )];
    let release = s.engine.project(&s.root).and_then(|p| p.info.as_ref()).and_then(|i| i.release.clone());
    if release.as_ref().map(ToString::to_string).as_deref() != Some(ver.as_str()) {
        s.io.shutdown();
        return Err(format!("bazel info release is {release:?}, expected {ver}"));
    }
    let extend = |d: Driven, driven: &mut Driven| {
        driven.effects.extend(d.effects);
        driven.timed_out |= d.timed_out;
    };
    if !a.has("no-build") {
        let d = s.run(Request::Build { patterns: vec!["//...".into()], title: "Build //...".into() })?;
        notes.push(format!("Then `Request::Build //...`: {}.", if d.all_ok() { "ok" } else { "FAILED" }));
        ok &= d.all_ok();
        requests.push(json!({"kind": "build", "patterns": ["//..."], "title": "Build //..."}));
        extend(d, &mut driven);
    }
    if a.has("tests") {
        let rc = s.data(&names::runconfigs(&s.h())).unwrap_or_default();
        let specs: Vec<Value> = serde_json::from_str(&rc).unwrap_or_default();
        for spec in specs.iter().filter(|c| c.get("id").and_then(Value::as_str).is_some_and(|i| i.starts_with("bz-t-")))
        {
            let args: Vec<String> = spec
                .get("args")
                .and_then(Value::as_array)
                .map(|v| v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let title = spec.get("name").and_then(Value::as_str).unwrap_or("test").to_string();
            requests.push(json!({"kind": "command", "args": args, "title": title}));
            let d =
                s.run(Request::Command { args, title: title.clone(), channel: "Bazel".into(), diagnostics: false })?;
            notes.push(format!(
                "Then the exported run configuration `{title}` as `Request::Command`: {}.",
                if d.all_ok() { "ok" } else { "failed (a test result, not a recording error)" }
            ));
            extend(d, &mut driven);
        }
    }
    s.io.shutdown();

    let n = s.normaliser();
    let exec_root =
        s.engine.project(&s.root).and_then(|p| p.info.as_ref()).map(|i| i.execution_root.clone()).unwrap_or_default();
    let recs = transcripts(s.io.runs(), s.io.reads(), &n, &exec_root, &s.h());
    if out.exists() {
        std::fs::remove_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    }
    let mut info_txt = String::new();
    for r in &recs {
        write_out(
            &out,
            &format!("transcripts/{}", r.name),
            &format!("{}\n", serde_json::to_string_pretty(&r.json).unwrap_or_default()),
        )?;
        for (f, text) in &r.files {
            write_out(&out, f, text)?;
        }
        if info_txt.is_empty() && r.argv.first().map(String::as_str) == Some("info") {
            info_txt = r.json["chunks"]
                .as_array()
                .map(|c| c.iter().filter_map(|x| x["stdout"].as_str()).collect())
                .unwrap_or_default();
        }
    }
    write_out(&out, "info.txt", &info_txt)?;
    write_out(&out, "effects.jsonl", &crate::sync::golden_effects(&driven.effects, &n))?;
    let session_json = json!({"bazel": ver, "workspace": ws_name, "requests": requests});
    write_out(
        &out,
        "session.json",
        &n.apply(&format!("{}\n", serde_json::to_string_pretty(&session_json).unwrap_or_default())),
    )?;
    let index_targets = s.engine.project(&s.root).map_or(0, |p| p.index.targets.len());
    notes.push(format!("Index after the session: {index_targets} targets."));
    write_out(&out, "MANIFEST.md", &manifest(&ws_name, &ver, &recs, &notes))?;
    let leaks = leak_check(&out);
    if a.has("expunge") {
        maintenance(&bazel, &startup, &env, &copy, &["clean", "--expunge"]);
        maintenance(&bazel, &startup, &env, &copy, &["shutdown"]);
    }
    crate::sync::summary(&driven);
    eprintln!("gd-cli: wrote {} ({} transcripts)", out.display(), recs.len());
    if !leaks.is_empty() {
        eprintln!("gd-cli: unnormalised host paths in: {}", leaks.join(" "));
        return Ok(ExitCode::from(1));
    }
    Ok(if ok && !driven.timed_out { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

/// Files below `dir` that still contain host paths (the stage-1 `--check` patterns).
pub fn leak_check(dir: &Path) -> Vec<String> {
    let pats = ["/private/tmp/", "/private/var/", "/Users/", "/home/", "/var/folders/"];
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.filter_map(Result::ok) {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(t) = std::fs::read_to_string(&p)
                && pats.iter().any(|x| t.contains(x))
            {
                out.push(p.display().to_string());
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn writes_by_abs(t: &Value) -> BTreeMap<String, String> {
        t["writes"]
            .as_array()
            .map(|w| {
                w.iter()
                    .filter_map(|x| Some((x["abs"].as_str()?.to_string(), x["file"].as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn chunks_group_per_window_and_keep_utf8() {
        let e = "é".as_bytes();
        let events = vec![
            (10, false, b"a".to_vec()),
            (20, true, b"x".to_vec()),
            (499, false, vec![e[0]]),
            (600, false, vec![e[1], b'\n']),
        ];
        let c = chunks_of(&events, 1000);
        assert_eq!(c.len(), 3);
        assert_eq!((c[0].stdout.as_str(), c[0].stderr.as_str(), c[0].after_ms), ("a", "x", 499));
        assert_eq!((c[1].stdout.as_str(), c[1].after_ms), ("é\n", 101));
        assert_eq!((c[2].stdout.as_str(), c[2].after_ms), ("", 400), "final chunk carries the delay to the exit");
        let total: u64 = c.iter().map(|c| c.after_ms).sum();
        assert_eq!(total, 1000);
        assert_eq!(chunks_of(&[], 50), vec![RecChunk { after_ms: 50, ..RecChunk::default() }]);
    }

    #[test]
    fn big_windows_split_at_one_mib() {
        let big = vec![b'y'; CHUNK_BYTES + 10];
        let c = chunks_of(&[(5, false, big)], 5);
        assert_eq!(c.len(), 3);
        assert_eq!((c[0].stdout.len(), c[1].stdout.len(), c[1].after_ms), (CHUNK_BYTES, 10, 0));
    }

    #[test]
    fn prefix_cuts_volatile_values() {
        let argv = s(&[
            "build",
            "--tool_tag=gleisdreieck:0.1.0",
            "--aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect",
            "--build_event_json_file=$DATA/bep-abc-0.json",
            "--remote_download_regex=.*\\.intellij-info\\.txt$",
            "--target_pattern_file=$DATA/targets-abc.txt",
        ]);
        let p = argv_prefix(&argv, "abc");
        assert_eq!(
            p,
            s(&[
                "build",
                "--tool_tag=",
                "--aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect",
                "--build_event_json_file=",
                "--remote_download_regex=",
                "--target_pattern_file=",
            ])
        );
        assert_eq!(argv_prefix(&s(&["mod", "dump_repo_mapping", ""]), "abc"), s(&["mod", "dump_repo_mapping", ""]));
        assert_eq!(
            argv_prefix(&s(&["run", "--script_path", "$DATA/x.sh", "//a"]), "zz9"),
            s(&["run", "--script_path"])
        );
    }

    #[test]
    fn external_names_are_unique_and_stage1_like() {
        let mut used = BTreeSet::new();
        let a =
            external_name("$EXEC_ROOT/bazel-out/darwin_arm64-fastbuild/bin/lib/1.upper.intellij-info.txt", &mut used);
        let b = external_name(
            "$EXEC_ROOT/bazel-out/darwin_arm64-fastbuild-ST-1/bin/lib/1.upper.intellij-info.txt",
            &mut used,
        );
        assert_eq!(a, "infos/1.upper.json");
        assert_eq!(b, "infos/1.upper@darwin_arm64-fastbuild-ST-1.json");
        let c = external_name("$OUTPUT_BASE/external/rules_x+/BUILD.bazel", &mut used);
        assert_eq!(c, "external/OUTPUT_BASE_external_rules_x+_BUILD.bazel");
        assert_eq!(external_name("$OUTPUT_BASE/external/rules_x+/BUILD.bazel", &mut used), format!("{c}.2"));
    }

    #[test]
    fn reads_attach_to_the_run_that_ended_before() {
        let run = |args: &[&str], end: u64| RecordedRun {
            program: "bazel".into(),
            args: s(args),
            events: vec![(1, false, b"ok\n".to_vec())],
            exit: Exit::Code(0),
            duration_ms: 3,
            started_ms: end - 3,
            ended_ms: end,
            outputs: Vec::new(),
        };
        let runs = vec![run(&["info"], 100), run(&["build", "--tool_tag=x"], 200)];
        let reads = vec![
            ExternalRead {
                abs: "/ob/execroot/_main/bazel-out/k/bin/1.a.intellij-info.txt".into(),
                text: "{}".into(),
                at_ms: 250,
            },
            ExternalRead { abs: "/ob/external/r/BUILD".into(), text: "x".into(), at_ms: 150 },
        ];
        let mut n = Normaliser::new();
        n.path("/ob/execroot/_main", "$EXEC_ROOT").path("/ob", "$OUTPUT_BASE");
        let recs = transcripts(&runs, &reads, &n, "/ob/execroot/_main", "h");
        assert_eq!(recs.len(), 2);
        assert_eq!((recs[0].name.as_str(), recs[1].name.as_str()), ("01-info.json", "02-build.json"));
        let w0 = writes_by_abs(&recs[0].json);
        let w1 = writes_by_abs(&recs[1].json);
        assert_eq!(
            w0.get("$OUTPUT_BASE/external/r/BUILD").map(String::as_str),
            Some("external/OUTPUT_BASE_external_r_BUILD")
        );
        assert_eq!(
            w1.get("$EXEC_ROOT/bazel-out/k/bin/1.a.intellij-info.txt").map(String::as_str),
            Some("infos/1.a.json")
        );
        assert_eq!(recs[1].json["argv_prefix"], json!(["build", "--tool_tag="]));
        assert_eq!(recs[0].json["exit"], json!(0));
        assert_eq!(recs[0].json["chunks"][0]["stdout"], json!("ok\n"));
    }

    #[test]
    fn workspace_copy_skips_generated_dirs() {
        let d = std::env::temp_dir().join(format!("gd-cli-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let src = d.join("src");
        std::fs::create_dir_all(src.join("lib")).unwrap();
        std::fs::create_dir_all(src.join(".bazelbsp/config")).unwrap();
        std::fs::create_dir_all(src.join("expected/x")).unwrap();
        std::fs::write(src.join("lib/BUILD"), "x").unwrap();
        std::fs::write(src.join(".bazelbsp/config/BUILD"), "x").unwrap();
        std::fs::write(src.join(".e2e.bazelrc"), "x").unwrap();
        std::os::unix::fs::symlink("/tmp", src.join("bazel-out")).unwrap();
        copy_workspace(&src, &d.join("dst")).unwrap();
        assert!(d.join("dst/lib/BUILD").is_file());
        assert!(!d.join("dst/.bazelbsp").exists());
        assert!(!d.join("dst/expected").exists());
        assert!(!d.join("dst/.e2e.bazelrc").exists());
        assert!(!d.join("dst/bazel-out").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn leak_check_finds_host_paths() {
        let d = std::env::temp_dir().join(format!("gd-cli-leak-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a")).unwrap();
        std::fs::write(d.join("a/x.json"), "file:///Users/someone/x").unwrap();
        std::fs::write(d.join("ok.json"), "$WORKSPACE/x").unwrap();
        let l = leak_check(&d);
        assert_eq!(l.len(), 1);
        assert!(l[0].ends_with("a/x.json"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
