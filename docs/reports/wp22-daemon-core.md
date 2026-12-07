# WP22 — daemon core and launcher: acceptance report (2026-12-07)

Machine: Apple M1 Max (10 cores), macOS 27.2.1 — the reference machine (§16.6 item 2). Toolchain 1.100.0. Private
target dir `target/wp22` (deleted afterwards). All CI criteria run locally (§16.6: no GitHub Actions).

## Commands

```
source scripts/env.sh; export CARGO_TARGET_DIR=target/wp22
cargo fmt -p gd-daemon -p gd-launcher --check
cargo clippy --offline -p gd-daemon -p gd-launcher --all-targets --no-deps -- -D warnings
cargo test  --offline -p gd-daemon -p gd-launcher                    # 76 tests, 4 perf_ ignored
cargo test  --offline --release -p gd-launcher                        # release launcher ignores $GLEISDREIECK_ENGINE
CARGO_PROFILE_RELEASE_STRIP=false cargo test --offline --release -p gd-daemon -- --ignored --test-threads=1 --nocapture perf_
```
`scripts/check.sh` policy greps (no TCP/`std::net::`, `unsafe` only in `gd-daemon/src/sys/` and
`gd-launcher/src/sys.rs`): pass. `--no-deps` is needed because gd-store (WP21, in progress) currently has warnings.

## CI criteria (§12.1 WP22) — tests

| Criterion | Test | Result |
|---|---|---|
| Host-kill emulation through the real launcher (`process_group(0)` + piped stdio, `ensure`, wait, `kill(-pgid, SIGKILL)`) | `lifecycle::host_kill_emulation_through_the_real_launcher` | daemon alive, `getsid(pid) == pid`, `getpgid(pid) != launcher pid`, both host readers reach EOF, socket answers `ping` |
| 20 concurrent `ensure` + one `serve` with another `XDG_CACHE_HOME` → one daemon, the other `already_running` | `lifecycle::twenty_concurrent_ensures_and_a_serve_start_one_daemon` | pass (both race outcomes asserted) |
| Idle exit | `lifecycle::idle_exit_after_the_last_session_leaves` | exits 0.6–1.6 s after the last disconnect (period 600 ms, 1 s tick); socket removed, `exited: clean` |
| Stale socket recovery | `lifecycle::stale_socket_and_stale_lock_are_recovered` | pass |
| Lock naming another host never broken → `other_host` | `lifecycle::a_lock_of_another_host_is_never_broken` | pass (lock free and lock held; socket and lock content untouched; `serve` refuses too) |
| `max_home_len() = 54`; a 54-char `HOME` binds; 55 → `path_too_long{limit: 54}` | `lifecycle::home_of_54_characters_binds_and_55_is_too_long`, `config::tests::paths_and_limits` | pass (socket path exactly 96 bytes) |
| Engine replaced on disk → re-exec at idle, same pid | `lifecycle::engine_replaced_on_disk_reexecs_with_the_same_pid` | `Restarting{upgrade}` pushed, re-exec through the launcher, same pid, `from_upgrade`, `upgrade_pending` cleared |
| Version matrix (§4.11) | `server::version_matrix_in_hello`, `session::tests::version_matrix`, `lifecycle::version_mismatch_crash_loop_and_usage` | pass |
| Peer-uid mismatch closes (stub provider) | `server::peer_uid_mismatch_closes` | pass |
| Unsafe dir (0755, symlink, foreign owner) refused | `lifecycle::unsafe_directories_are_refused`, `security::dirs::tests::unsafe_dirs_are_refused` (stub uid for the foreign owner) | pass |
| Launcher finds the engine in cargo, install.sh, tarball, Homebrew (symlinked `bin/`) layouts; ignores `$GLEISDREIECK_ENGINE` in release | `gd-launcher/tests/layouts.rs` (debug and `--release`), unit tests | pass |
| Frame fuzz, 1 M random frames, no panic | `server::perf_frame_fuzz_1m` (release) + `frame_fuzz_small` (20 000, every run) | 1 000 000 frames over 31 806 connections in 66 s; 0 handler panics; daemon still serves |
| A client that stops reading is disconnected without affecting others | `server::a_client_that_stops_reading_is_disconnected_without_affecting_others` | stall (0.8 s test timeout) and tx-bound variants; other client's ping p99 < 50 ms (debug) |
| Global byte budgets hold with 32 sessions | `server::global_byte_budgets_hold_with_32_sessions` | connection budget: peak ≤ budget exactly (CAS reservation), largest consumers cut, the well-behaved session keeps working; outbox budget: ≤ 1 MiB, every session gets `Overflow` |

Also covered: sessions/resume/routing/long polls/push (`sessions_roots_routing_resume_and_polls`), in-flight bound,
`cancel`, deadlines, `catch_unwind` → `internal` with a log id, `too_large`, search coalescing
(`inflight_cancel_deadline_panic_and_coalescing`), workspace-level settings conflict (E-26), `daemon.shutdown` vs busy
jobs, journal recovery killing only exact (pid, start time) matches (`journal::tests`), crash loop, registry/LRU,
`daemon.toml`, argv policy, CLI parser (frozen `ensure` argv).

## Ref numbers (release, 1×)

| Metric | Budget | Measured |
|---|---|---|
| `ensure` against a running daemon (through the launcher, process wall time) | ≤ 300 ms | p50 5.8 ms, p95 6.3 ms, max 6.6 ms (30 runs) |
| Cold start to `ping`-ready socket (through the launcher) | ≤ 500 ms | p50 75 ms, p95 173 ms, max 173 ms (20 runs); first start after copying the binaries 419 ms (macOS one-time code assessment) |
| Request overhead (`ping`) with 16 concurrent sessions | p99 ≤ 0.5 ms | p50 0.158 ms, p99 0.345 ms, max 1.5 ms (80 000 round trips) |
| Idle CPU (no clients, no jobs) | ≤ 0.1 % | 0.006–0.009 % (1.1–1.9 ms CPU in 20 s) |

An earlier run of the same cold-start test measured p95 805 ms when the first run after installing the binaries was
included in the sample; the test now reports that first start separately.

## Independent verification (2026-12-07)

Re-ran everything above in a private target dir (`target/verify-wp22`, deleted afterwards): fmt/clippy clean for
`gd-daemon` + `gd-launcher` (`--no-deps`; `scripts/check.sh gd-daemon gd-launcher` still stops at workspace `fmt` on
`crates/gd-store/src/tests/perf.rs`, WP21), all tests pass in debug and the launcher tests in `--release`.

Defects found and fixed (each with a regression test):

| Defect | Fix | Test |
|---|---|---|
| `Msg::Open` was sent by the listener **after** the connection's reader thread started; the reader's `Frame`/`Closed` messages could reach the dispatcher first, so a pipelined `hello` was silently dropped (5 of 1 000 under load) and an early EOF left a dead entry (fd) behind | `Conn::spawn` announces the connection before starting its threads | `server::immediate_hello_and_immediate_close_are_not_lost` |
| Request payloads queued for / running in the query pool were released from the rx budgets at dispatch, so up to 32 × 16 × 1 MiB could sit uncounted behind slow handlers | `pool::RxHold`: the frame's bytes stay charged until the work item is dropped | `server::queued_request_payloads_count_against_the_rx_bound` |
| Journal recovery truncated `jobs/journal.jsonl` **after** its 5 s grace, in a thread that runs while the lanes may already journal new spawns → their records were lost | `journal::take_unfinished` (read + truncate) runs in `serve` before the server starts; `recover_entries` signals in the background | `journal::tests::records_written_during_recovery_survive` |
| Pinned cursors were bounded per snapshot only; one session could pin unboundedly many cursor states within the TTL | `cursors::MAX_PER_SESSION = 64` (LRU per session) | `cursors::tests::per_session_bound` |
| Outbox accounting used unchecked `-=` on the dispatcher thread (a drift would panic the single dispatcher in debug) | `saturating_sub` | — |

Ref re-measured after the fixes (release, same machine, other engineers' builds running concurrently):

| Metric | Budget | Measured |
|---|---|---|
| `ensure` against a running daemon | ≤ 300 ms | p50 5.5 ms, p95 6.0 ms (run 1); p50 19 ms, p95 55 ms (run 2, loaded machine) |
| Cold start to `ping` | ≤ 500 ms | p50 67 ms, p95 111–120 ms; first start after copying 344–471 ms |
| `ping` p99, 16 sessions | ≤ 0.5 ms | 0.307–0.326 ms |
| Idle CPU | ≤ 0.1 % | 0.008–0.011 % |
| Frame fuzz 1 M | no panic | pass; 57 s before the `Open` fix, 22 s after (dropped `hello`s no longer wait for client timeouts) |
