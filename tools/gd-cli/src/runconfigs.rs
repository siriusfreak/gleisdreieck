//! `gd-cli runconfigs <ws>`: prints the exported run configurations (`runconfigs-<h>.json`, §4.4.1) of a workspace
//! as pretty JSON. Uses the index of `--state` (a previous `gd-cli sync`) when there is one, else runs a quick sync
//! first. `--normalise` replaces host paths by placeholders (as in the e2e goldens).

use crate::args::{Args, Spec};
use crate::session::{self, Session};
use gd_engine::Request;
use gd_engine::persist::names;
use std::process::ExitCode;

/// Usage line.
pub const USAGE: &str = "gd-cli runconfigs <ws> [--state <dir>] [--normalise] [common flags]";

/// `gd-cli runconfigs …`.
pub fn main(argv: &[String]) -> Result<ExitCode, String> {
    let switches: Vec<&str> = session::COMMON_SWITCHES.iter().copied().chain(["normalise"]).collect();
    let a = Args::parse(argv, &Spec { values: session::COMMON_VALUES, switches: &switches })?;
    let [ws] = a.positional.as_slice() else { return Err(format!("usage: {USAGE}")) };
    let mut settings = session::settings_from(&a)?;
    settings.sync_on_open = "never".to_string();
    let scratch = std::env::temp_dir().join(format!("gd-cli-runconfigs-{}", std::process::id()));
    let mut s = Session::open(ws, &a, &scratch, settings)?;
    let mut ok = !s.open_project().timed_out;
    let empty = s.engine.project(&s.root).is_none_or(|p| p.index.targets.is_empty());
    if empty {
        let quick = s.run(Request::QuickSync)?;
        crate::sync::summary(&quick);
        ok = quick.all_ok();
    }
    // Rewrites the file when settings (`--setting`) changed the export since the sync; effects are not needed here.
    let _ = s.engine.refresh_run_configs(&mut s.io, &s.root, &s.settings);
    let text = s.data(&names::runconfigs(&s.h())).unwrap_or_else(|| "[]".to_string());
    let text = session::pretty_json(&text);
    if a.has("normalise") {
        print!("{}", s.normaliser().apply(&text));
    } else {
        print!("{text}");
    }
    ok &= s.finish();
    if a.value("state").is_none() {
        let _ = std::fs::remove_dir_all(&scratch);
    }
    Ok(if ok { ExitCode::SUCCESS } else { ExitCode::from(1) })
}
