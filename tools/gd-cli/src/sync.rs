//! `gd-cli sync <ws> [--build] [--info-source auto|outputBase|query] --out <dir>` (docs/DESIGN.md §2.4.14, §6.5): a
//! first open of the workspace exactly as the plugin does it (`open_project` with `syncOnOpen = ifNeeded` → quick
//! sync, then full sync) against real Bazel, then the outputs below, normalised (paths → placeholders, root hash →
//! `<h>`, plugin version → `<V>`, durations → `<T>`):
//!
//! | File | Content |
//! |---|---|
//! | `effects.jsonl` | the effects in the stable e2e form of [`golden_effects`] (compared by `scripts/e2e.sh`) |
//! | `effects-all.jsonl` | every effect, normalised (for review) |
//! | `bazel.log` | text of the output channels |
//! | `index.json` | `index-<h>.json` (pretty) |
//! | `runconfigs.json` | `runconfigs-<h>.json` (pretty) |
//! | `snapshot.json` | the snapshot shards `snap-<h>-<n>.json` merged into one array (pretty) |
//! | `meta.json` | the meta record without its timestamps |
//! | `files/<rel>.golden` | every generated project file except the aspect (`.project`, `.classpath`, `pyrightconfig.json`, `.bazelbsp/project-structure.json`, …) |
//! | `aspect.txt` | `<rel> <bytes> <hex16 fnv1a64>` of every file written below `.bazelbsp/` |
//!
//! The state dir (`--state`, default `<out>/state`) is wiped first unless `--state` is given, so the run is a first
//! open. Exit code 0 when every job of the open finished ok.

use crate::args::{Args, Spec};
use crate::driver::Driven;
use crate::normalise::Normaliser;
use crate::session::{self, Session, write_out};
use gd_engine::persist::{Meta, names};
use gd_engine::{DiagSet, Effect, Level};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;

/// Usage line.
pub const USAGE: &str = "gd-cli sync <ws> [--build] [--info-source auto|outputBase|query] --out <dir> [--state <dir>] \
                         [--bazel-bin <path>] [--startup <opt>]… [--grant <cap>]… [--revoke <cap>]… \
                         [--setting key=value]… [--timeout <ms>] [--cancel-after <ms>] [--verbose] [--any-bazel]";

/// Status texts that only report progress of the running command (console phases, counters); their number and order
/// depend on timing.
pub fn is_progress_status(text: &str) -> bool {
    let phase = matches!(
        text.strip_prefix("Bazel: "),
        Some("Loading" | "Analyzing" | "Building" | "Testing") // gd_bep::progress::phase of the console
    );
    phase || text.chars().any(|c| c.is_ascii_digit()) || text.contains('…') || text.ends_with("...")
}

/// Indexes of `Diagnostics` publications superseded by a later one of the same set within the same job (live
/// publications during a build: their number depends on timing).
fn superseded_diagnostics(effects: &[Effect]) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let mut last: BTreeMap<DiagSet, usize> = BTreeMap::new();
    for (i, e) in effects.iter().enumerate() {
        match e {
            Effect::Diagnostics { set, replace: true, .. } => {
                if let Some(prev) = last.insert(*set, i) {
                    out.insert(prev);
                }
            }
            Effect::JobFinished { .. } => last.clear(),
            _ => {}
        }
    }
    out
}

/// A `Diagnostics` effect with files sorted by path and diagnostics by (line, column, message): actions finish in
/// any order.
fn sorted_diagnostics(e: &Effect) -> Effect {
    let mut e = e.clone();
    if let Effect::Diagnostics { files, .. } = &mut e {
        files.sort_by(|a, b| a.path.cmp(&b.path));
        for f in files.iter_mut() {
            f.diags.sort_by(|a, b| (a.line, a.column, &a.message).cmp(&(b.line, b.column, &b.message)));
        }
    }
    e
}

/// The stable e2e form of an effect sequence: engine log lines (`[gleisdreieck] …`) instead of whole `Output` texts
/// (Bazel's own console depends on caches and timing), statuses without progress counters and without repeats, only
/// the last diagnostics publication per set and job (sorted), notification bodies and status tooltips cut to their
/// first line, and the other effects unchanged. Everything passes through `n`.
pub fn golden_effects(effects: &[Effect], n: &Normaliser) -> String {
    let mut out = String::new();
    let mut last_status: Option<String> = None;
    let superseded = superseded_diagnostics(effects);
    let push = |e: &Effect, out: &mut String| {
        out.push_str(&n.apply(&serde_json::to_string(e).unwrap_or_default()));
        out.push('\n');
    };
    for (i, e) in effects.iter().enumerate() {
        match e {
            Effect::Diagnostics { .. } if superseded.contains(&i) => {}
            Effect::Diagnostics { .. } => push(&sorted_diagnostics(e), &mut out),
            Effect::Output { channel, text } => {
                // Bazel's own console lines are not compared, nor the engine's summaries of repeated ones (their
                // count depends on how long Bazel waited, e.g. for a first download).
                let ours = |l: &&str| {
                    l.starts_with("[gleisdreieck]") && !l.starts_with("[gleisdreieck] (previous line repeated ")
                };
                for line in text.lines().filter(ours) {
                    push(&Effect::Output { channel, text: format!("{line}\n") }, &mut out);
                }
            }
            Effect::Status { text, .. } => {
                if is_progress_status(text) {
                    continue;
                }
                let key = n.apply(text);
                if last_status.as_deref() == Some(key.as_str()) {
                    continue;
                }
                last_status = Some(key);
                // Tooltips carry the running command line or progress details: keep only the first line.
                let mut e = e.clone();
                if let Effect::Status { tooltip, .. } = &mut e {
                    *tooltip = tooltip.lines().next().unwrap_or_default().to_string();
                }
                push(&e, &mut out);
            }
            Effect::Notify { body, .. } => {
                // The body may quote the first error line, whose choice depends on which action failed first.
                let mut e = e.clone();
                if let Effect::Notify { body: b, .. } = &mut e {
                    *b = body.lines().next().unwrap_or_default().to_string();
                }
                push(&e, &mut out);
            }
            _ => push(e, &mut out),
        }
    }
    out
}

/// Concatenated output-channel text.
fn channel_log(effects: &[Effect], n: &Normaliser) -> String {
    let mut out = String::new();
    for e in effects {
        if let Effect::Output { channel, text } = e {
            for line in n.apply(text).lines() {
                out.push_str(&format!("[{channel}] {line}\n"));
            }
        }
    }
    out
}

/// Writes the outputs of a finished first open (see the module docs).
pub fn write_outputs(s: &mut Session, driven: &Driven, out: &Path) -> Result<(), String> {
    let n = s.normaliser();
    let h = s.h();
    write_out(out, "effects.jsonl", &golden_effects(&driven.effects, &n))?;
    write_out(out, "effects-all.jsonl", &session::effects_jsonl(&driven.effects, &n))?;
    write_out(out, "bazel.log", &channel_log(&driven.effects, &n))?;
    let index = s.data(&names::index(&h)).unwrap_or_default();
    write_out(out, "index.json", &n.apply(&session::pretty_json(&index)))?;
    let rc = s.data(&names::runconfigs(&h)).unwrap_or_default();
    write_out(out, "runconfigs.json", &n.apply(&session::pretty_json(&rc)))?;
    let meta = s.meta();
    let mut shards = Vec::new();
    for i in 0..meta.as_ref().map_or(0, |m| m.snapshot_shards) {
        let text = s.data(&names::snap(&h, i)).unwrap_or_default();
        shards.push(serde_json::from_str::<serde_json::Value>(&text).unwrap_or(serde_json::Value::Null));
    }
    let mut snap = serde_json::Value::Array(shards);
    // `lock_hash`: the hash of the copy's MODULE.bazel.lock, which Bazel rewrites as the registries change.
    zero_keys(&mut snap, &["created_ms", "lock_hash"]);
    let snap = serde_json::to_string(&snap).unwrap_or_default();
    write_out(out, "snapshot.json", &n.apply(&session::pretty_json(&snap)))?;
    write_out(out, "meta.json", &n.apply(&meta_json(meta.as_ref())))?;
    // Generated files: the final content of every path written through the host.
    let written: BTreeSet<String> = s.io.project_writes().iter().cloned().collect();
    let mut aspect = String::new();
    let files_dir = out.join("files");
    let _ = std::fs::remove_dir_all(&files_dir);
    for rel in &written {
        let Ok(text) = std::fs::read_to_string(Path::new(&s.root).join(rel)) else { continue };
        let text = n.apply(&text);
        // `.bazelbsp/project-structure.json` (Project Structure hand-over) is reviewed as a file golden.
        let reviewed = rel == ".bazelbsp/.bazelproject" || rel == gd_engine::gd_model_writers::project_structure::FILE;
        if rel.starts_with(".bazelbsp/") && !reviewed {
            let hash = gd_engine::gd_core::hex16(gd_engine::gd_core::fnv1a64(text.as_bytes()));
            aspect.push_str(&format!("{rel} {} {hash}\n", text.len()));
        } else {
            write_out(&files_dir, &golden_name(rel), &text)?;
        }
    }
    write_out(out, "aspect.txt", &aspect)?;
    Ok(())
}

/// File name of a generated file inside `files/`: always `<rel>.golden`, so that a golden directory inside a fixture
/// workspace never creates Bazel packages or loadable files, and no tool (Bazel, pyright, jdtls, the engine's own
/// project-file probes in tests that load the fixture tree) mistakes a golden `pyrightconfig.json` / `.classpath` /
/// `BUILD` for a real one.
pub fn golden_name(rel: &str) -> String {
    format!("{rel}.golden")
}

/// Sets every value of the named keys (at any depth) to 0: timestamps in otherwise deterministic JSON.
pub fn zero_keys(v: &mut serde_json::Value, keys: &[&str]) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                if keys.contains(&k.as_str()) && !x.is_null() {
                    *x = serde_json::Value::from(0);
                } else {
                    zero_keys(x, keys);
                }
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(|x| zero_keys(x, keys)),
        _ => {}
    }
}

/// The meta record without timestamps (`last_sync_ms`, `job_in_progress.started_ms`).
fn meta_json(meta: Option<&Meta>) -> String {
    let Some(m) = meta else { return "null\n".to_string() };
    let mut m = m.clone();
    m.last_sync_ms = m.last_sync_ms.map(|_| 0);
    if let Some(j) = &mut m.job_in_progress {
        j.started_ms = 0;
    }
    session::pretty_json(&m.to_json())
}

/// Prints a one-screen summary of a driven run to stderr.
pub fn summary(driven: &Driven) {
    for e in &driven.effects {
        if let Effect::Notify { level, title, body, .. } = e
            && *level != Level::Info
        {
            eprintln!("gd-cli: {level:?}: {title}: {}", body.lines().next().unwrap_or_default());
        }
    }
    for (kind, ok) in driven.finished() {
        eprintln!("gd-cli: {kind:?}: {}", if ok { "ok" } else { "FAILED" });
    }
    if driven.timed_out {
        eprintln!("gd-cli: timed out");
    }
}

/// `gd-cli sync …`.
pub fn main(argv: &[String]) -> Result<ExitCode, String> {
    let values: Vec<&str> = session::COMMON_VALUES.iter().copied().chain(["out"]).collect();
    let switches: Vec<&str> = session::COMMON_SWITCHES.iter().copied().chain(["build"]).collect();
    let a = Args::parse(argv, &Spec { values: &values, switches: &switches })?;
    let [ws] = a.positional.as_slice() else { return Err(format!("usage: {USAGE}")) };
    let out = a.value("out").ok_or_else(|| format!("--out is required\nusage: {USAGE}"))?;
    let out = Path::new(out);
    let mut settings = session::settings_from(&a)?;
    settings.build_on_sync |= a.has("build");
    let default_state = out.join("state");
    if a.value("state").is_none() {
        let _ = std::fs::remove_dir_all(&default_state);
    }
    let mut s = Session::open(ws, &a, &default_state, settings)?;
    let driven = s.open_project();
    write_outputs(&mut s, &driven, out)?;
    summary(&driven);
    let clean = s.finish();
    Ok(if driven.all_ok() && clean { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gd_engine::JobKind;

    fn status(text: &str, tooltip: &str) -> Effect {
        Effect::Status { root: "/w".into(), text: text.into(), tooltip: tooltip.into() }
    }

    #[test]
    fn golden_effects_are_stable() {
        let mut n = Normaliser::new();
        n.path("/w", "$WORKSPACE").durations(true);
        let effects = vec![
            status("Bazel: running", "Sync"),
            status("Bazel: building 3/10", "Sync"),
            status("Bazel: building 7/10", "Sync"),
            status("Bazel: running", "Sync\n$ bazel build"),
            Effect::Output {
                channel: "Bazel",
                text:
                    "INFO: x\n[gleisdreieck] (previous line repeated 19 more times)\n[gleisdreieck] exit 0 (Success) \
                       after 1.2 s\n"
                        .into(),
            },
            Effect::Diagnostics { root: "/w".into(), set: DiagSet::Sync, files: vec![], replace: true },
            Effect::JobFinished { root: "/w".into(), job: 2, kind: JobKind::Sync, ok: true },
        ];
        let g = golden_effects(&effects, &n);
        let lines: Vec<&str> = g.lines().collect();
        assert_eq!(lines.len(), 4, "{g}");
        assert!(lines[0].contains("\"Bazel: running\""));
        assert!(lines[1].contains("[gleisdreieck] exit 0 (Success) after <T>\\n"));
        assert!(lines[2].contains("$WORKSPACE"));
        assert!(lines[3].contains("JobFinished"));
    }

    #[test]
    fn only_the_last_publication_per_job_is_kept_sorted() {
        use gd_engine::FileDiags;
        use gd_engine::gd_bep::diagnostics::BuildDiag;
        let d = |line: u32| BuildDiag {
            path: "/w/a".into(),
            line,
            column: None,
            severity: gd_engine::gd_core::Severity::Error,
            message: format!("m{line}"),
            label: None,
        };
        let pubn = |lines: &[u32]| Effect::Diagnostics {
            root: "/w".into(),
            set: DiagSet::Build,
            files: vec![
                FileDiags { path: "/w/b".into(), diags: vec![] },
                FileDiags { path: "/w/a".into(), diags: lines.iter().map(|l| d(*l)).collect() },
            ],
            replace: true,
        };
        let done = Effect::JobFinished { root: "/w".into(), job: 1, kind: JobKind::Build, ok: false };
        let effects = vec![pubn(&[3]), pubn(&[5, 1]), done.clone(), pubn(&[]), done];
        let g = golden_effects(&effects, &Normaliser::new());
        let lines: Vec<&str> = g.lines().collect();
        assert_eq!(lines.len(), 4, "{g}");
        assert!(lines[0].find("\"line\":1").unwrap() < lines[0].find("\"line\":5").unwrap(), "{}", lines[0]);
        assert!(lines[0].find("/w/a").unwrap() < lines[0].find("/w/b").unwrap());
        assert!(!lines[0].contains("\"line\":3"));
    }

    #[test]
    fn golden_names_never_create_packages() {
        assert_eq!(golden_name("pyrightconfig.json"), "pyrightconfig.json.golden");
        assert_eq!(golden_name(".classpath"), ".classpath.golden");
        assert_eq!(golden_name("a/BUILD.bazel"), "a/BUILD.bazel.golden");
        assert_eq!(golden_name(".bazelbsp/.bazelproject"), ".bazelbsp/.bazelproject.golden");
    }

    #[test]
    fn timestamps_are_zeroed_at_any_depth() {
        let mut v = serde_json::json!([{"header": {"created_ms": 17, "x": {"created_ms": null}}, "created_ms": 3}]);
        zero_keys(&mut v, &["created_ms"]);
        assert_eq!(v, serde_json::json!([{"header": {"created_ms": 0, "x": {"created_ms": null}}, "created_ms": 0}]));
    }

    #[test]
    fn meta_without_timestamps() {
        let mut m = Meta::new("/w");
        m.last_sync_ms = Some(123);
        let j = meta_json(Some(&m));
        assert!(j.contains("\"last_sync_ms\": 0"), "{j}");
        assert_eq!(meta_json(None), "null\n");
    }
}
