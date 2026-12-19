//! `daemon-e2e` — the daemon end-to-end harness (WP31) and the benchmark driver (`bench.rs`, WP27); docs/DESIGN-v3-
//! daemon.md §12.1 WP27/WP31, §13.3. Native only; talks to a running `gleisdreieckd` over its Unix socket with the
//! frozen §4.1 framing.
//!
//! ```text
//! daemon-e2e bench …      WP27 benchmark driver of scripts/perf-daemon.sh (see bench.rs)
//! daemon-e2e e2e …        daemon-mode e2e against real Bazel, compared with the v2.1 goldens (e2e.rs)
//! daemon-e2e reopen …     after a daemon restart: index served from disk, no new full T1 (e2e.rs)
//! daemon-e2e nested …     a project view below the root chosen during the session (0.2.1, e2e.rs)
//! daemon-e2e scale …      end-to-end Ref run on a generated workspace: T1, sync, search, owners (scale.rs)
//! daemon-e2e lsp …        v4 language-server steps on a fixture copy (lsp.rs; tools/lsp-probe/run.sh)
//! ```
//! Driven by `scripts/e2e-daemon.sh`.

#[cfg(target_family = "wasm")]
compile_error!("native only");

mod bench;
mod e2e;
mod golden;
mod jobs;
mod lsp;
mod rpc;
mod scale;

fn usage() -> String {
    format!(
        "usage: daemon-e2e <bench|e2e|reopen|nested|scale|lsp> …\n{}\n{}\n{}\n{}\n(bench: see `daemon-e2e bench`)",
        e2e::USAGE,
        e2e::NESTED_USAGE,
        scale::USAGE,
        lsp::USAGE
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
        Some("nested") => run(e2e::nested, rest),
        Some("scale") => run(scale::scale, rest),
        Some("lsp") => run(lsp::lsp, rest),
        _ => {
            eprintln!("{}", usage());
            2
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    fn node() -> Option<&'static str> {
        Command::new("node").arg("--version").output().ok().filter(|o| o.status.success()).map(|_| "node")
    }

    /// The §13.3 checklist harness helpers (`runtime/checklist-lib.mjs`): their own `node --test` suite, and the
    /// workspace key they find a root's lock and log by must be `gd_proto::paths` (else the harness watches nothing).
    #[test]
    fn checklist_harness_helpers() {
        let Some(node) = node() else {
            println!("node not on PATH; skipping the checklist helper tests");
            return;
        };
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime");
        let out = Command::new(node).arg("--test").arg(dir.join("checklist-lib.test.mjs")).output().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        for ws in ["/private/tmp/gd-v3-gate1/perf/gen-R1M-realistic-60aedd35f0/workspace", "/Users/ü/ws ä"] {
            let lib = dir.join("checklist-lib.mjs");
            let script = format!(
                "const m = await import({:?}); process.stdout.write(m.hash12({ws:?}) + ' ' + m.hash16({ws:?}));",
                format!("file://{}", lib.display())
            );
            let out = Command::new(node).args(["--input-type=module", "-e", &script]).output().unwrap();
            let got = String::from_utf8_lossy(&out.stdout).to_string();
            assert_eq!(got, format!("{} {}", gd_proto::paths::hash12(ws), gd_proto::paths::hash16(ws)), "{ws}");
        }
    }
}
