//! Parses aspect info files with `gd_sync::info::parse_json` (used by `scripts/aspect-smoke.sh --parse-check`,
//! DESIGN.md §5.2 WP8a acceptance "A1 (live)"; native tool, not part of the plugin).
//!
//! `parse_infos FILE…` prints `ok <label>` or `BAD <file>: <error>` per file; exit 0 when every file parses, 1 when
//! one does not (or cannot be read), 2 without arguments.

#[cfg(target_family = "wasm")]
compile_error!("native only");

use std::process::ExitCode;

fn main() -> ExitCode {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        eprintln!("usage: parse_infos FILE…");
        return ExitCode::from(2);
    }
    let mut bad = 0usize;
    for f in &files {
        match std::fs::read_to_string(f).map_err(|e| e.to_string()).and_then(|t| gd_sync::info::parse_json(&t)) {
            Ok(info) => println!("ok   {}", info.key.label),
            Err(e) => {
                println!("BAD  {f}: {e}");
                bad += 1;
            }
        }
    }
    println!("== parse_json: {} of {} info files parsed", files.len() - bad, files.len());
    if bad == 0 { ExitCode::SUCCESS } else { ExitCode::from(1) }
}
