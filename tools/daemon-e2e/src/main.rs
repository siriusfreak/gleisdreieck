//! `daemon-e2e` — the daemon end-to-end harness (WP31) and the benchmark driver (`bench.rs`, WP27); docs/DESIGN-v3-
//! daemon.md §12.1 WP27/WP31, §13.3. Native only; talks to a running `gleisdreieckd` over its Unix socket with the
//! frozen §4.1 framing.
//!
//! ```text
//! daemon-e2e bench …      WP27 benchmark driver of scripts/perf-daemon.sh (see bench.rs)
//! daemon-e2e e2e …        daemon-mode e2e against real Bazel, compared with the v2.1 goldens (e2e.rs)
//! daemon-e2e reopen …     after a daemon restart: index served from disk, no new full T1 (e2e.rs)
//! daemon-e2e scale …      end-to-end Ref run on a generated workspace: T1, sync, search, owners (scale.rs)
//! ```
//! Driven by `scripts/e2e-daemon.sh`.

#[cfg(target_family = "wasm")]
compile_error!("native only");

mod bench;
mod e2e;
mod golden;
mod rpc;
mod scale;

fn usage() -> String {
    format!(
        "usage: daemon-e2e <bench|e2e|reopen|scale> …\n{}\n{}\n(bench: see `daemon-e2e bench`)",
        e2e::USAGE,
        scale::USAGE
    )
}

fn run(f: fn(&[String]) -> Result<i32, String>, args: &[String]) -> i32 {
    match f(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("daemon-e2e: {e}");
            if e.contains("is required") || e.starts_with("unexpected argument") || e.contains("needs a value") {
                eprintln!("{}", usage());
                2
            } else {
                1
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let code = match args.first().map(String::as_str) {
        // `daemon-e2e bench …` (WP27): benchmark driver of scripts/perf-daemon.sh.
        Some("bench") => bench::cli(rest),
        Some("e2e") => run(e2e::e2e, rest),
        Some("reopen") => run(e2e::reopen, rest),
        Some("scale") => run(scale::scale, rest),
        _ => {
            eprintln!("{}", usage());
            2
        }
    };
    std::process::exit(code);
}
