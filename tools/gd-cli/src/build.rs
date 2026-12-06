//! `gd-cli build <ws> <patterns…>`: a plugin build (`Request::Build`, §4.3) against real Bazel. Prints the
//! diagnostics of the build (`path:line[:col]: severity: message`) to stdout, the job result to stderr, and with
//! `--out <dir>` writes `effects.jsonl` / `effects-all.jsonl` / `bazel.log` like `gd-cli sync`. The state dir
//! (`--state`) may hold a previous sync of the same workspace (the build then uses its index, e.g. for the `name =`
//! line of failure notes). Exit code 0 when the build job finished ok, 1 when it failed or was cancelled.

use crate::args::{Args, Spec};
use crate::session::{self, Session, write_out};
use gd_engine::{DiagSet, Effect, Request};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Usage line.
pub const USAGE: &str = "gd-cli build <ws> <patterns…> [--out <dir>] [--state <dir>] [--title <t>] [common flags]";

/// The build diagnostics after the last replacing publication, as `path:line[:col]: severity: message` lines (files
/// by path, diagnostics by line, column and message: actions finish in any order).
pub fn diagnostic_lines(effects: &[Effect], n: &crate::normalise::Normaliser) -> Vec<String> {
    let mut files: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in effects {
        if let Effect::Diagnostics { set: DiagSet::Build, files: fs, replace, .. } = e {
            if *replace {
                files.clear();
            }
            for f in fs {
                let mut diags: Vec<_> = f.diags.iter().collect();
                diags.sort_by(|a, b| (a.line, a.column, &a.message).cmp(&(b.line, b.column, &b.message)));
                let lines = diags
                    .into_iter()
                    .map(|d| {
                        let col = d.column.map(|c| format!(":{c}")).unwrap_or_default();
                        let msg = d.message.lines().next().unwrap_or_default();
                        n.apply(&format!("{}:{}{col}: {:?}: {msg}", f.path, d.line, d.severity))
                    })
                    .collect();
                files.insert(f.path.clone(), lines);
            }
        }
    }
    files.into_values().flatten().collect()
}

/// `gd-cli build …`.
pub fn main(argv: &[String]) -> Result<ExitCode, String> {
    let values: Vec<&str> = session::COMMON_VALUES.iter().copied().chain(["out", "title"]).collect();
    let a = Args::parse(argv, &Spec { values: &values, switches: session::COMMON_SWITCHES })?;
    let Some((ws, patterns)) = a.positional.split_first() else { return Err(format!("usage: {USAGE}")) };
    if patterns.is_empty() {
        return Err(format!("no target patterns\nusage: {USAGE}"));
    }
    let mut settings = session::settings_from(&a)?;
    settings.sync_on_open = "never".to_string();
    let out = a.value("out").map(PathBuf::from);
    let scratch = std::env::temp_dir().join(format!("gd-cli-build-{}", std::process::id()));
    let default_state = out.as_ref().map_or_else(|| scratch.clone(), |o| o.join("state"));
    let mut s = Session::open(ws, &a, &default_state, settings)?;
    let mut driven = s.open_project();
    let title = a.value("title").map_or_else(|| format!("Build {}", patterns.join(" ")), str::to_string);
    let built = s.run(Request::Build { patterns: patterns.to_vec(), title })?;
    driven.effects.extend(built.effects.iter().cloned());
    driven.timed_out |= built.timed_out;
    let n = s.normaliser();
    for l in diagnostic_lines(&built.effects, &n) {
        println!("{l}");
    }
    if let Some(out) = &out {
        write_out(out, "effects.jsonl", &crate::sync::golden_effects(&driven.effects, &n))?;
        write_out(out, "effects-all.jsonl", &session::effects_jsonl(&driven.effects, &n))?;
        let log: String = driven
            .effects
            .iter()
            .filter_map(|e| match e {
                Effect::Output { text, .. } => Some(n.apply(text)),
                _ => None,
            })
            .collect();
        write_out(out, "bazel.log", &log)?;
    }
    crate::sync::summary(&built);
    let clean = s.finish();
    if out.is_none() && a.value("state").is_none() {
        let _ = std::fs::remove_dir_all(Path::new(&scratch));
    }
    Ok(if built.all_ok() && clean { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gd_engine::FileDiags;
    use gd_engine::gd_bep::diagnostics::BuildDiag;
    use gd_engine::gd_core::Severity;

    fn diag(path: &str, line: u32, msg: &str) -> FileDiags {
        FileDiags {
            path: path.into(),
            diags: vec![BuildDiag {
                path: path.into(),
                line,
                column: Some(3),
                severity: Severity::Error,
                message: format!("{msg}\ndetail"),
                label: None,
            }],
        }
    }

    #[test]
    fn last_replacing_publication_wins() {
        let mut n = crate::normalise::Normaliser::new();
        n.path("/w", "$WORKSPACE");
        let effects = vec![
            Effect::Diagnostics {
                root: "/w".into(),
                set: DiagSet::Build,
                files: vec![diag("/w/a.c", 1, "old")],
                replace: true,
            },
            Effect::Diagnostics {
                root: "/w".into(),
                set: DiagSet::Build,
                files: vec![diag("/w/b.c", 2, "new")],
                replace: true,
            },
            Effect::Diagnostics {
                root: "/w".into(),
                set: DiagSet::Build,
                files: vec![diag("/w/c.c", 4, "more")],
                replace: false,
            },
            Effect::Diagnostics {
                root: "/w".into(),
                set: DiagSet::Sync,
                files: vec![diag("/w/s", 1, "sync")],
                replace: true,
            },
        ];
        assert_eq!(
            diagnostic_lines(&effects, &n),
            vec!["$WORKSPACE/b.c:2:3: Error: new", "$WORKSPACE/c.c:4:3: Error: more"]
        );
    }
}
