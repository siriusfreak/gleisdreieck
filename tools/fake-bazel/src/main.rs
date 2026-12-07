//! `fake-bazel` (bin `bazel`; docs/DESIGN-v3-daemon.md §12.1 WP27b, review issue E-16): a native test double of the
//! Bazel client + server for the daemon's process-level tests (lanes, T1, T2, recovery) and the v2.1 `gd-cli` e2e
//! scenarios, driven by `FAKE_BAZEL_SCENARIO=<json | path>`. The scenario format, the scenario library
//! (`tools/fake-bazel/scenarios/`) and which acceptance criterion each scenario serves are documented in
//! `tools/fake-bazel/README.md`.
//!
//! What it emulates:
//! - **Workspace and output base** like Bazel: the workspace is the nearest ancestor of the cwd with `MODULE.bazel` /
//!   `REPO.bazel` / `WORKSPACE[.bazel]`; startup options come from `<ws>/.bazelrc` (`startup` lines, `import`,
//!   `try-import %workspace%/…`, `--bazelrc=`) and the command line; the output base is `--output_base` or
//!   `<output_user_root>/<md5(workspace)>`; `--output_user_root` defaults to the scenario's, else
//!   `$TMPDIR/fake-bazel-out` (never the real Bazel cache).
//! - **Server** per output base (`<output_base>/fake-bazel/server.json`): "Starting local Bazel server (V) and
//!   connecting to it..." on the first command, a restart when the server-relevant startup options change or after
//!   `--max_idle_secs`, a synthetic `server_pid`, a heap model (`info used-heap-size-after-gc max-heap-size`,
//!   `--host_jvm_args=-Xmx…`, `--nokeep_state_after_build`, exit 33 above the max), the analysis-cache key (Bazel's
//!   "WARNING: Build option --define has changed, discarding analysis cache …" when analysis-affecting options change
//!   between commands), `shutdown`, `clean [--expunge]`.
//! - **The server lock** `<output_base>/lock` (`flock`): a second client waits with "Another command (pid=N) is
//!   running. Waiting for it to complete on the server (server_pid=S)..." or, with `--noblock_for_lock`, prints
//!   "… Exiting immediately." and exits 9 (texts measured with Bazel 8.2.0). `main` and `qob` (an output base whose
//!   directory is named `qob`) are independent lanes; `build`/`test`/`run` in `qob` and the `qob`-only options on main
//!   fail with exit 2 (lane assertions, §5.3.6).
//! - **SIGINT** → "Bazel caught interrupt signal; cancelling pending invocation.", exit 8 after a configurable delay
//!   (BEP closed with `INTERRUPTED`). Because `unsafe` (and so `signal(2)`) is not allowed outside the daemon's `sys`
//!   modules, the client process `exec`s a tiny `/bin/sh` relay (same pid) that traps SIGINT and runs the worker
//!   (this binary again) as an asynchronous list, which ignores SIGINT; the trap creates a cancel file the worker
//!   polls every 5 ms.
//! - **`query`** over the generator output (`cargo xtask gen-scale`, WP27): `--query_file` / expression, the
//!   expression subset of `query.rs`, `--output=streamed_jsonproto|label|label_kind|package`, `--keep_going` (exit 3
//!   with Bazel's `ERROR: <ws>/<pkg>/BUILD.bazel:<l>:<c>: …` / `no such package` lines) or exit 7, syntax errors
//!   exit 2, `--relative_locations`, `--consistent_labels`, `--proto:output_rule_attrs` filtering, paced output.
//! - **`build`** (`--aspects … --build_event_json_file`, `--target_pattern_file`) over the generator's BEP and info
//!   files: per selected target its event group and the named-set closure (children first), info files copied into
//!   the execution root before the set that names them, written and flushed incrementally with pacing; other builds,
//!   `test`, `run --script_path` get a synthetic BEP (`started`, `optionsParsed`, `pattern`, `buildFinished`).
//! - **Replay** of recorded transcripts (`fixtures/recorded/**`), so that the v2.1 e2e scenarios run against it.
//! - **Rules**: scripted exit codes, console text, delays, holds, partial output (`stop_after`), failing packages,
//!   over-long records, ignored SIGINT, server crash, heap — per matching invocation (`nth`, `times`).
//! - **Invocation log** (`FAKE_BAZEL_LOG` or the scenario's `log`): one JSON line at start and one at end of every
//!   invocation (argv, lane, output base, exit, duration, units, source, rule, server start, lock wait, interrupts).

#[cfg(target_family = "wasm")]
compile_error!("native only");

mod bep;
mod cli;
mod ctx;
mod exits;
mod gendata;
mod md5;
mod query;
mod regex;
mod replay;
mod run;
mod scenario;
mod server;

use std::os::unix::process::CommandExt;
use std::process::Command;

/// Marks the worker process (set by the client before exec'ing the relay).
const WORKER_ENV: &str = "FAKE_BAZEL_WORKER";
/// Skips the Perl step that resets an inherited SIG_IGN for SIGINT.
const NO_PERL_ENV: &str = "FAKE_BAZEL_NO_PERL";
/// Disables the SIGINT relay (the worker runs in the client process; SIGINT then kills it like any process).
const NO_RELAY_ENV: &str = "FAKE_BAZEL_NO_RELAY";

/// The relay: `$1` = worker executable, the rest = Bazel's argv. SIGINT creates the cancel file; the worker (an
/// asynchronous list, so SIGINT is ignored there) notices it. The loop re-waits after an interrupted `wait`.
const RELAY: &str = r#"w="$1"; shift
c="$FAKE_BAZEL_CANCEL"
i=0
trap 'i=1; : > "$c"' INT
"$w" "$@" &
p=$!
while :; do
  i=0
  wait "$p"
  r=$?
  [ "$i" = 1 ] || break
done
rm -f "$c"
exit "$r"
"#;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(server::HOLD_ARG) {
        std::process::exit(server::holder_main(args.get(1..).unwrap_or_default()));
    }
    if std::env::var_os(WORKER_ENV).is_some() || std::env::var_os(NO_RELAY_ENV).is_some() {
        std::process::exit(run::worker(args));
    }
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    let cancel = std::env::temp_dir().join(format!("fake-bazel-{pid}-{nanos}.int"));
    if let Ok(exe) = std::env::current_exe() {
        // A process started with SIGINT ignored (e.g. an asynchronous list of a non-interactive shell, or a parent
        // that ignores SIGINT) passes SIG_IGN on, and a shell cannot trap a signal ignored on entry. Perl resets the
        // disposition to the default before exec'ing the relay (one extra exec, same pid, ≈ 5 ms).
        let perl = ["/usr/bin/perl", "/bin/perl"].into_iter().find(|p| std::path::Path::new(p).is_file());
        let mut cmd = match perl {
            Some(perl) if std::env::var_os(NO_PERL_ENV).is_none() => {
                let mut c = Command::new(perl);
                c.args(["-e", "$SIG{INT}='DEFAULT'; exec {$ARGV[0]} @ARGV or exit 127", "/bin/sh"]);
                c
            }
            _ => Command::new("/bin/sh"),
        };
        let err = cmd
            .arg("-c")
            .arg(RELAY)
            .arg("fake-bazel")
            .arg(&exe)
            .args(&args)
            .env(WORKER_ENV, "1")
            .env(run::CANCEL_ENV, &cancel)
            .env(run::CLIENT_PID_ENV, pid.to_string())
            .exec();
        // exec failed (no /bin/sh): run in-process without the SIGINT relay.
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            format!("fake-bazel: relay unavailable: {err}\n").as_bytes(),
        );
    }
    std::process::exit(run::worker(args));
}
