//! Replay of recorded Bazel transcripts (`fixtures/recorded/bazel-<v>/<ws>/{transcripts,stage2/transcripts}/*.json`,
//! docs/DESIGN.md §6.7, the format `gd_engine::fake::FakeIo` reads) as a real process: chunks with their recorded
//! timing (scaled), the recorded exit, and the `writes` (BEP from `--build_event_json_file`, aspect info files at
//! `$EXEC_ROOT/…`) with every placeholder replaced by this fake's real paths.
//!
//! Selection: a transcript is a candidate when its `argv_prefix` matches the command-line arguments (startup options
//! excluded, or included for hand-written prefixes) element by element — equal, or the prefix element ends with `=`
//! and the argument starts with it. Among candidates the score is the prefix length, then the number of recorded
//! `argv` elements present in the actual argv (after placeholder substitution); ties go to load order.
//! `select = unused-first` (default) prefers transcripts not used yet in this scenario state (like FakeIo, which
//! needs one transcript per spawn) and falls back to used ones; `best-match` ignores usage (stateless).

use crate::ctx::{Ctx, Stop};
use crate::scenario::Replay;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// One output chunk.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Chunk {
    /// Stdout text.
    pub stdout: String,
    /// Stderr text.
    pub stderr: String,
    /// Delay after the previous chunk (or the start), ms.
    pub after_ms: u64,
}

/// A produced file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct WriteSpec {
    /// Flag naming the target path.
    pub from_arg: Option<String>,
    /// Target path (placeholders allowed).
    pub abs: Option<String>,
    /// Content file relative to the recording directory.
    pub file: Option<String>,
    /// Inline content.
    pub text: Option<String>,
}

/// A transcript.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Transcript {
    /// Argument prefix.
    pub argv_prefix: Vec<String>,
    /// Full recorded argv (scoring only).
    pub argv: Vec<String>,
    /// Output chunks.
    pub chunks: Vec<Chunk>,
    /// Exit code or `"killed"`.
    pub exit: serde_json::Value,
    /// Files written.
    pub writes: Vec<WriteSpec>,
    /// Extension: the invocation's target patterns (residue + `--target_pattern_file` lines) must equal this set;
    /// such a transcript outranks one without `patterns`.
    pub patterns: Option<Vec<String>>,
    /// Inherit from this transcript file (inline transcripts only); own fields override when non-empty.
    pub from: Option<String>,
    /// Recorded duration (informational).
    pub duration_ms: Option<u64>,
}

/// A loaded transcript.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// Identity (`<path>` or `inline:<n>`).
    pub id: String,
    /// Transcript.
    pub t: Transcript,
    /// Base for `writes[].file`.
    pub base: PathBuf,
}

fn load_file(path: &Path) -> Result<Loaded, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let t: Transcript = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let base = dir.parent().unwrap_or(dir).to_path_buf();
    Ok(Loaded { id: path.display().to_string(), t, base })
}

/// Loads every transcript of the replay section for `version`.
/// `by_version[version]`, when present, replaces the top-level `dirs`/`files`; inline transcripts always apply.
pub fn load(
    r: &Replay,
    version: &str,
    resolve: &dyn Fn(&str) -> Result<PathBuf, String>,
) -> Result<Vec<Loaded>, String> {
    let mut out = Vec::new();
    let (dirs, files) = match r.by_version.get(version) {
        Some(v) => (v.dirs.clone(), v.files.clone()),
        None => (r.dirs.clone(), r.files.clone()),
    };
    for d in dirs {
        let dir = resolve(&d)?;
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        paths.sort();
        for p in paths {
            out.push(load_file(&p)?);
        }
    }
    for f in files {
        out.push(load_file(&resolve(&f)?)?);
    }
    for (i, v) in r.transcripts.iter().enumerate() {
        let mut t: Transcript =
            serde_json::from_value(v.clone()).map_err(|e| format!("replay.transcripts[{i}]: {e}"))?;
        let mut base = resolve(".")?;
        if let Some(from) = t.from.clone() {
            let parent = load_file(&resolve(&from)?)?;
            base = parent.base;
            let p = parent.t;
            if t.argv_prefix.is_empty() {
                t.argv_prefix = p.argv_prefix;
            }
            if t.argv.is_empty() {
                t.argv = p.argv;
            }
            if t.chunks.is_empty() {
                t.chunks = p.chunks;
            }
            if t.exit.is_null() {
                t.exit = p.exit;
            }
            if t.writes.is_empty() {
                t.writes = p.writes;
            }
            if t.patterns.is_none() {
                t.patterns = p.patterns;
            }
        }
        out.push(Loaded { id: format!("inline:{i}"), t, base });
    }
    Ok(out)
}

fn prefix_matches(prefix: &[String], args: &[String]) -> bool {
    prefix.len() <= args.len()
        && prefix.iter().zip(args).all(|(p, a)| p == a || (p.ends_with('=') && a.starts_with(p.as_str())))
}

/// Placeholder table for this invocation, longest names first.
pub fn placeholders(ctx: &Ctx) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = vec![
        ("$WORKSPACE".into(), ctx.workspace.to_string_lossy().into()),
        ("$EXEC_ROOT".into(), ctx.exec_root().to_string_lossy().into()),
        ("$OUTPUT_BASE".into(), ctx.ob.to_string_lossy().into()),
        ("$OUTPUT_USER_ROOT".into(), ctx.our.to_string_lossy().into()),
    ];
    let data = ["build_event_json_file", "query_file", "target_pattern_file", "script_path"]
        .iter()
        .find_map(|f| ctx.inv.opt(f))
        .and_then(|p| ctx.cwd_path(p).parent().map(|d| d.to_string_lossy().into_owned()));
    if let Some(d) = data {
        v.push(("$DATA".into(), d));
    }
    if let Ok(h) = std::env::var("HOME") {
        v.push(("$HOME".into(), h));
    }
    v.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
    v
}

/// Replaces placeholders.
pub fn subst(s: &str, ph: &[(String, String)]) -> String {
    let mut out = s.to_string();
    for (k, v) in ph {
        if out.contains(k.as_str()) {
            out = out.replace(k.as_str(), v);
        }
    }
    out
}

/// Picks the transcript for this invocation; records its use in `<state_dir>/replay-used.json`.
pub fn select(ctx: &Ctx, all: &[Loaded], best_match: bool) -> Option<usize> {
    let ph = placeholders(ctx);
    let cmd_args: Vec<String> = ctx.inv.command_argv().to_vec();
    let full: Vec<String> = ctx.inv.argv.clone();
    let actual: BTreeSet<&str> = full.iter().map(String::as_str).collect();
    let pats: BTreeSet<String> = crate::run::patterns(ctx).into_iter().collect();
    let mut cands: Vec<(usize, u64)> = Vec::new();
    for (i, l) in all.iter().enumerate() {
        let prefix: Vec<String> = l.t.argv_prefix.iter().map(|p| subst(p, &ph)).collect();
        if prefix.is_empty() || !(prefix_matches(&prefix, &cmd_args) || prefix_matches(&prefix, &full)) {
            continue;
        }
        let bonus = match &l.t.patterns {
            Some(p) if p.iter().cloned().collect::<BTreeSet<String>>() == pats => 500_000,
            Some(_) => continue,
            None => 0,
        };
        let hits = l.t.argv.iter().filter(|a| actual.contains(subst(a, &ph).as_str())).count() as u64;
        cands.push((i, bonus + prefix.len() as u64 * 1000 + hits));
    }
    if cands.is_empty() {
        return None;
    }
    let best = |c: &[(usize, u64)]| {
        c.iter().copied().fold(None::<(usize, u64)>, |b, x| match b {
            Some(b) if b.1 >= x.1 => Some(b),
            _ => Some(x),
        })
    };
    if best_match {
        return best(&cands).map(|b| b.0);
    }
    let lock_path = ctx.state_dir.join("replay.lock");
    let _ = std::fs::create_dir_all(&ctx.state_dir);
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path).ok();
    if let Some(l) = &lock {
        let _ = l.lock();
    }
    let used_path = ctx.state_dir.join("replay-used.json");
    let mut used: BTreeSet<String> =
        std::fs::read_to_string(&used_path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let unused: Vec<(usize, u64)> =
        cands.iter().copied().filter(|(i, _)| all.get(*i).is_some_and(|l| !used.contains(&l.id))).collect();
    let pick = best(&unused).or_else(|| best(&cands)).map(|b| b.0);
    if let Some(l) = pick.and_then(|i| all.get(i)) {
        used.insert(l.id.clone());
        let _ = std::fs::write(&used_path, serde_json::to_string(&used).unwrap_or_default());
    }
    drop(lock);
    pick
}

/// Plays a transcript; returns the exit code (`None` = "killed").
pub fn play(ctx: &mut Ctx, l: &Loaded, derive_stderr: bool) -> Result<Option<i32>, Stop> {
    let ph = placeholders(ctx);
    let mut console = String::new();
    for c in &l.t.chunks {
        ctx.sleep(c.after_ms)?;
        if !c.stdout.is_empty() {
            ctx.print(subst(&c.stdout, &ph).as_bytes())?;
            ctx.flush()?;
        }
        if !c.stderr.is_empty() {
            let text = subst(&c.stderr, &ph);
            ctx.eprint(&text);
            console.push_str(&text);
        }
    }
    let mut writes: Vec<&WriteSpec> = l.t.writes.iter().filter(|w| w.from_arg.is_none()).collect();
    writes.extend(l.t.writes.iter().filter(|w| w.from_arg.is_some()));
    let mut written = 0u64;
    for w in writes {
        let target = match (&w.from_arg, &w.abs) {
            (Some(flag), _) => ctx.inv.opt(flag.trim_start_matches("--")).map(|p| ctx.cwd_path(p)),
            (None, Some(abs)) => Some(PathBuf::from(subst(abs, &ph))),
            _ => None,
        };
        let Some(target) = target else { continue };
        let content = match (&w.text, &w.file) {
            (Some(t), _) => t.clone(),
            (None, Some(f)) => std::fs::read_to_string(l.base.join(f)).map_err(|e| Stop::Io(format!("{f}: {e}")))?,
            _ => String::new(),
        };
        if let Some(d) = target.parent() {
            std::fs::create_dir_all(d)?;
        }
        let content = subst(&content, &ph);
        std::fs::write(&target, &content)?;
        written += 1;
        if derive_stderr && w.from_arg.as_deref() == Some("--build_event_json_file") {
            written += derive_action_stderr(&content, &console)?;
        }
    }
    ctx.note("replay_writes", written);
    Ok(match &l.t.exit {
        serde_json::Value::Null => Some(0),
        serde_json::Value::Number(n) => Some(n.as_i64().unwrap_or(0) as i32),
        _ => None,
    })
}

/// The console block Bazel printed for the failed action of `label`: the lines after its `ERROR: … (from target
/// <label>) …` line up to the next Bazel message line, without the sandbox hint.
fn console_block(console: &str, label: &str) -> Option<String> {
    let marker = format!("(from target {label})");
    let mut lines = console.lines();
    lines.by_ref().find(|l| l.starts_with("ERROR: ") && l.contains(&marker))?;
    let mut out = String::new();
    for l in lines {
        if ["ERROR: ", "INFO: ", "WARNING: ", "FAILED:", "Target ", "Use --verbose_failures"]
            .iter()
            .any(|p| l.starts_with(p))
        {
            break;
        }
        if l.starts_with("Use --sandbox_debug") || (out.is_empty() && l.trim().is_empty()) {
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    Some(out)
}

fn derive_action_stderr(bep: &str, console: &str) -> Result<u64, Stop> {
    let mut n = 0;
    for line in bep.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let Some(label) = v.pointer("/id/actionCompleted/label").and_then(serde_json::Value::as_str) else { continue };
        if v.pointer("/action/success").and_then(serde_json::Value::as_bool) == Some(true) {
            continue;
        }
        let Some(uri) = v.pointer("/action/stderr/uri").and_then(serde_json::Value::as_str) else { continue };
        let Some(path) = uri.strip_prefix("file://").map(PathBuf::from) else { continue };
        if path.exists() {
            continue;
        }
        if let Some(block) = console_block(console, label) {
            if let Some(d) = path.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(&path, block)?;
            n += 1;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn console_blocks() {
        let c = "INFO: x\nERROR: /w/BUILD:5:8: Executing genrule //b:f failed: (from target //b:f) cmd\n\n\
                 Use --sandbox_debug to see verbose messages\nb/in.txt:2:5: error: e\n  more\nINFO: Found 2 targets...\n";
        assert_eq!(console_block(c, "//b:f").as_deref(), Some("b/in.txt:2:5: error: e\n  more\n"));
        assert_eq!(console_block(c, "//b:g"), None);
    }

    #[test]
    fn prefixes() {
        assert!(prefix_matches(&v(&["query", "--query_file="]), &v(&["query", "--query_file=/x", "--keep_going"])));
        assert!(!prefix_matches(&v(&["query", "--query_file="]), &v(&["query"])));
        assert!(!prefix_matches(&v(&["build", "--x"]), &v(&["build", "--y"])));
        assert_eq!(
            subst(
                "$EXEC_ROOT/a $OUTPUT_BASE",
                &[("$EXEC_ROOT".into(), "/e".into()), ("$OUTPUT_BASE".into(), "/o".into())]
            ),
            "/e/a /o"
        );
    }
}
