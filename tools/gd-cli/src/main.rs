//! `gd-cli` (WP12b): `gd_hostio_std::StdHostIo` with `StdLimits::host()` (std::process with reader threads feeding
//! buffers for `poll`, std::fs, a JSON file for storage, a state dir holding the plugin data dir) + a loop calling
//! `Engine::tick(root)` with real sleeps (docs/DESIGN.md §2.4.14). Drives real Bazel for the e2e tests (§6.5,
//! `scripts/e2e.sh`) and the stage-2 recordings (§6.7).
//!
//! Commands:
//! - `sync <ws> [--build] [--info-source auto|outputBase|query] --out <dir>`: first open (quick + full sync); writes
//!   snapshot, index, run configurations, generated model files and normalised effects ([`sync`]).
//! - `build <ws> <patterns…>`: a plugin build (`Request::Build`); prints diagnostics ([`build`]).
//! - `runconfigs <ws>`: the exported run configurations (after a quick sync when no index exists) ([`runconfigs`]).
//! - `testparse <transcript> [--xml-dir d]`: replays a recorded `bazel test` transcript through `TestStreamParser`
//!   and prints the test tree ([`testparse`]).
//! - `record <ws> --bazel <ver>`: stage-2 recording of the real engine sync (real `materialize()`) as FakeIo
//!   transcripts into `fixtures/recorded/bazel-<ver>/<ws>/stage2/` ([`record`]).

#[cfg(target_family = "wasm")]
compile_error!("native only");

mod args;
mod build;
mod driver;
mod normalise;
mod record;
#[cfg(test)]
mod replay_tests;
mod runconfigs;
mod session;
mod sync;
mod testparse;

use std::process::ExitCode;

const USAGE: &str = "usage: gd-cli <command> …   (docs/DESIGN.md §2.4.14)";

fn usage() -> String {
    [
        USAGE,
        "",
        sync::USAGE,
        build::USAGE,
        runconfigs::USAGE,
        testparse::USAGE,
        record::USAGE,
        "",
        "Bazel: --bazel-bin, else $GD_BAZEL, else `bazel` on PATH. The pinned version (.bazelversion or",
        "USE_BAZEL_VERSION) must be ≥ 7 (D11) unless --any-bazel.",
    ]
    .join("\n")
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let result = match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => {
            println!("{}", usage());
            Ok(ExitCode::SUCCESS)
        }
        Some("sync") => sync::main(rest),
        Some("build") => build::main(rest),
        Some("runconfigs") => runconfigs::main(rest),
        Some("testparse") => testparse::main(rest),
        Some("record") => record::main(rest),
        Some(other) => Err(format!("unknown command {other:?}\n{}", usage())),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("gd-cli: {e}");
            ExitCode::from(2)
        }
    }
}
