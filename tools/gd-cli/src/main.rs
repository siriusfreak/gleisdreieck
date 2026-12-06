//! `gd-cli` (WP12b): `StdHostIo` (std::process with reader threads feeding buffers for `poll`, std::fs, a JSON file
//! for storage, a temp data dir) + a loop calling `Engine::tick(root)` with real sleeps (docs/DESIGN.md §2.4.14).
//!
//! Commands: `sync <ws> [--build] [--info-source auto|outputBase|query] --out <dir>`, `build <ws> <patterns…>`,
//! `runconfigs <ws>`, `testparse <transcript> [--xml-dir d]`, `record <ws> --bazel <ver>`.

#[cfg(target_family = "wasm")]
compile_error!("native only");

use std::process::ExitCode;

const USAGE: &str = "usage: gd-cli <sync|build|runconfigs|testparse|record> …  (see docs/DESIGN.md §2.4.14)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(cmd @ ("sync" | "build" | "runconfigs" | "testparse" | "record")) => {
            eprintln!("gd-cli {cmd}: not implemented yet (WP12b)");
            ExitCode::from(2)
        }
        Some(other) => {
            eprintln!("gd-cli: unknown command {other:?}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}
