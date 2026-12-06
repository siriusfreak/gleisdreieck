//! `xtask gen-builtins` (WP3): merges the 17 `builtins@<ver>.json` + rules_go + rules_kotlin signature files into `crates/gd-builtins/data/builtins.json` and `data/stardoc/`, recording the SHA-256 of the 19 raw inputs.
//! WP0: placeholder; the owning package replaces the body.

use std::path::Path;

pub fn run(_root: &Path, _args: &[String]) -> Result<(), String> {
    Err("not implemented yet (WP3)".to_string())
}
