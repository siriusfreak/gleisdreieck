//! `xtask gen-flags` (WP5): extracts `@Option` annotations of hirschgarten `KnownFlags.kt` into `crates/gd-bazelrc/data/flags.json`.
//! WP0: placeholder; the owning package replaces the body.

use std::path::Path;

pub fn run(_root: &Path, _args: &[String]) -> Result<(), String> {
    Err("not implemented yet (WP5)".to_string())
}
