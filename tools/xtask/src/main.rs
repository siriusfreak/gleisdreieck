//! `cargo run -p xtask -- <subcommand> [args…]` (docs/DESIGN.md §2.4.14).
//!
//! The dispatcher is owned by WP0/the integrator; each subcommand lives in its own file owned by its package:
//! `gen_builtins.rs` (WP3), `gen_flags.rs` and `gen_pv_docs.rs` (WP5), `check_third_party.rs` (WP0),
//! `gen_scale.rs` (WP27, v3). Every subcommand module exposes `pub fn run(root: &Path, args: &[String]) -> Result<(), String>` where `root` is the
//! repository root.

#[cfg(target_family = "wasm")]
compile_error!("native only");

mod check_third_party;
mod gen_builtins;
mod gen_flags;
mod gen_pv_docs;
mod gen_scale;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

type Run = fn(&Path, &[String]) -> Result<(), String>;

/// `(name, owner, summary, entry point)`.
const SUBCOMMANDS: &[(&str, &str, &str, Run)] = &[
    (
        "gen-builtins",
        "WP3",
        "merge hirschgarten bazelSignatures into crates/gd-builtins/data/ (--hirschgarten <path>)",
        gen_builtins::run,
    ),
    ("gen-flags", "WP5", "generate crates/gd-bazelrc/data/flags.json from KnownFlags.kt", gen_flags::run),
    ("gen-pv-docs", "WP5", "generate crates/gd-projectview/src/docs.rs from BazelProjectViewBundle", gen_pv_docs::run),
    (
        "gen-scale",
        "WP27",
        "synthetic Bazel workspaces + query NDJSON/BEP/infos for the v3 scale benchmarks (--help)",
        gen_scale::run,
    ),
    (
        "check-third-party",
        "WP0",
        "verify third_party/** copies against PROVENANCE.md SHA-256 hashes ([--strict] [--root <dir>])",
        check_third_party::run,
    ),
];

/// The repository root: `tools/xtask/../..` (compile-time), overridable with `GD_ROOT`.
fn repo_root() -> PathBuf {
    if let Some(root) = std::env::var_os("GD_ROOT") {
        return PathBuf::from(root);
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest.ancestors().nth(2).map_or_else(|| manifest.to_path_buf(), Path::to_path_buf)
}

fn usage() -> String {
    let mut s = String::from("usage: cargo run -p xtask -- <subcommand> [args…]\n\nsubcommands:\n");
    for (name, owner, summary, _) in SUBCOMMANDS {
        s.push_str(&format!("  {name:<18} {summary} [{owner}]\n"));
    }
    s
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        eprint!("{}", usage());
        return ExitCode::from(2);
    };
    if matches!(cmd.as_str(), "-h" | "--help" | "help") {
        print!("{}", usage());
        return ExitCode::SUCCESS;
    }
    let Some((name, _, _, run)) = SUBCOMMANDS.iter().find(|(name, ..)| name == cmd) else {
        eprintln!("xtask: unknown subcommand {cmd:?}\n");
        eprint!("{}", usage());
        return ExitCode::from(2);
    };
    match run(&repo_root(), args.get(1..).unwrap_or_default()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask {name}: {e}");
            ExitCode::FAILURE
        }
    }
}
