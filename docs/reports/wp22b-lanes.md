# WP22b — Bazel lanes: acceptance report (2026-12-07)

Machine: Apple M1 Max (10 cores, 64 GiB), macOS (Darwin 27.2) — the reference machine (§16.6 item 2). Toolchain
1.100.0. Private target dir `target/wp22b` (deleted afterwards). Every criterion of WP22b is kind **CI** and was run
locally against `fake-bazel` (WP27b); the U-32 check (§15, assigned to WP22b/WP23 for 7.5 and 9.3) ran against real
Bazel. Code: `crates/gd-daemon/src/lanes/{mod,sched,runner,lane,heap,clock}.rs`,
`crates/gd-bazel-cli/src/{startup,flags}.rs`; tests `crates/gd-daemon/src/lanes/tests.rs` (state machine, manual clock),
`crates/gd-daemon/tests/lanes/` (process level, fake-bazel and real Bazel).

## Commands

```
source scripts/env.sh; export CARGO_TARGET_DIR=target/wp22b
scripts/check.sh gd-daemon gd-bazel-cli               # OK (policy greps, fmt, clippy native + wasm, tests)
cargo clippy -p gd-daemon -p gd-bazel-cli --all-targets --no-deps -- -D warnings
cargo clippy -p gd-bazel-cli --target wasm32-wasip2 --no-deps -- -D warnings
cargo test -p gd-daemon -p gd-bazel-cli               # gd-daemon: 80 unit (34 lanes), 16 lanes integration, …
cargo test -p gd-daemon --test lanes -- --nocapture   # prints the MEASURE lines below
GD_REAL_BAZEL_VERSIONS=7.5.0,8.2.0,9.3.3 GD_REAL_BAZEL_ROOT=/tmp/gd-v3-wp22b \
  cargo test -p gd-daemon --test lanes real_bazel -- --ignored --nocapture
```
The integration tests build fake-bazel once into `$CARGO_TARGET_DIR/fake-bazel-for-tests` (or use `$GD_FAKE_BAZEL`).
The lanes suite was run 6 times (3 in a row) and twice more under 12 busy-looping processes: no failure.

## CI criteria (§12.1 WP22b)

"Fake clock": every threshold is asserted exactly (one tick before and at the value) on the pure state machine with
`ManualClock`; the process-level tests use the real clock and real thresholds (and `ScaledClock` ×10 for the 15 s P2
requeue).

| Criterion | Tests | Result |
|---|---|---|
| P0 starts ≤ 2 s + SIGINT latency behind a P2 T1 shard | `p0_starts_within_2s_plus_sigint_behind_a_p2_t1_shard`; unit `p0_preempts_p2_t1_shard_after_2s_and_shard_resumes_after_quiet` | P0 started **2.32–2.36 s** after submit (SIGINT → exit 8 of the fake: 0.32–0.35 s); shard requeued (attempt 2) 2.01–2.07 s after the P0 job (quiet period); fake log `interrupted: true` |
| P1 preempts a P2 T1 shard after 500 ms | `p1_preempts_a_p2_t1_shard_after_500ms`; unit `p1_preempts_t1_shard_after_500ms_but_not_t2` | shard ended 0.71–0.78 s after the P1 submit (500 ms + SIGINT), P1 started at once (main, `--noblock_for_lock`); P1 never preempts a T2 shard; plain P2 jobs are never preempted |
| P0 interrupts a T2 shard after 5 s, requeued at the head | `p0_interrupts_a_t2_shard_after_5s_and_it_is_requeued_at_the_head`; unit `p0_interrupts_t2_shard_after_5s_and_requeues_it_at_the_head` | interrupted after **5.34–5.37 s**, P0 started at the same moment; order in the fake log `shard-a, user, shard-a` (shard B still queued) |
| Exit 9 on main reroutes P1 to `qob` (or parks it) without blocking other jobs | `exit9_on_main_reroutes_p1_to_qob`, `exit9_on_main_parks_p1_and_p0_still_runs`, `p2_exit9_requeue_after_15s_on_a_scaled_clock`; unit `exit9_*` | terminal build holds the main lock: exit 9 after 25–29 ms; reroute → done in `qob` after 58–71 ms (qob argv has `--notrack_incremental_state --nokeep_state_after_build`, main argv never); with `qob` off the P1 job parks, a P0 build starts at once and waits with Bazel's "Waiting for it to complete" (status "queued behind …"), status `waiting: another Bazel command is running (pid N)` names the terminal client's pid, retry after 5.02–5.07 s succeeds; P2 requeue after 15 s (1.50 s wall at ×10) |
| Consecutive P2 commands leave ≥ 250 ms | `consecutive_p2_commands_leave_250ms_on_main`; unit `p2_gap_on_main_only_and_quiet_after_p1` | gaps 272–325 ms (scheduler) / 293–363 ms (fake-bazel's own start/end stamps); no gap on `qob` |
| A unit test fails if the `qob` options meet the main output base, or `qob` is asked to build | gd-bazel-cli `startup::tests::{qob_options_never_on_main, qob_never_builds}`, gd-daemon `lane::tests::compose_and_recheck`, runtime `lane_assertions_stop_bad_commands_before_spawn` | pass; at runtime such a command ends as `BadCommandLine` and is never spawned (absent from the fake log). Two layers: `startup::for_lane`/`check` and `security::argv::check_lane` before every spawn |
| `allowBazelShutdown = ask` never shuts main down without a reply | `heap_policy_ask_on_main_and_qob_restart`; unit `main_heap_ask_never_shuts_down_without_a_reply`, `main_heap_always_and_never` | main heap 900/1000 MB after a T2 shard → probe → one `Notify` "Bazel is using 0.9 GB of 1.0 GB. …" [Restart Bazel] [Not now]; main commands stay `build, info` for 3 s; after `heap_reply(true)` one `--noblock_for_lock shutdown` (exit 0). `qob` at 800/1000: `query, info, shutdown, query, info, shutdown` (shutdown before the next shard) |
| SIGINT cancel ends the fake server command | `sigint_cancel_ends_the_fake_server_command`, `sigkill_after_5s_when_sigint_is_ignored` | exit 8 after 235–320 ms, fake log `interrupted: true`, a `--noblock_for_lock info` right after gets the lock (exit 0); a client ignoring SIGINT is SIGKILLed with its group after 5.08 s |
| Orphan recovery kills only exact (pid, start time) matches | `orphan_recovery_kills_only_exact_pid_and_start_time_matches` | the runner's journal records (`pgid == pid`, start time = `sys::process_start_time`) fed to `journal::recover_entries` (WP22): the exact entry → `Interrupted` (client exits 8), the entry with start time + 1 → `Reused`, that client keeps running; `done` records after every reap (no unfinished entries) |

Also covered: exit 39 retried once (`exit39_is_retried_once`), "discarding analysis cache" → one `Notify` per root and
session naming `--define` (`discarding_analysis_cache_notifies_once_per_root_and_session`), the `DaemonHostIo`
admission ticket (`external_admission_ticket`: admitted 5.20–5.28 s behind a T2 shard, `job.cancel` SIGINTs the
externally spawned process group, release frees the lane), `After::Again`, `qob` crash (33/37) → shutdown before the
retry, `queryServer` switch moves queued index jobs, FIFO among P0, cancel of queued/running jobs, root cancel,
status contribution, program resolution, spawn failure, submissions after a stop.

## Ref: U-32 on real Bazel (bazelisk, `USE_BAZEL_VERSION`, private `--output_user_root` under `/tmp/gd-v3-wp22b`)

Through the lanes themselves: a terminal `bazel build //:slow` (an 8 s genrule) holds the main lock; a P1 reroutable
query on main; then `info server_pid`, heap probes of both lanes, a SIGINT cancel of a running build, `shutdown` of
both servers.

| | 7.5.0 | 8.2.0 | 9.3.3 |
|---|---|---|---|
| `--noblock_for_lock` → exit 9 with "Another command (pid=N) is running. Exiting immediately." | 58 ms | 55–69 ms | 58 ms |
| Main server restarted by it | no (same `server_pid`) | no | no |
| Rerouted query done in `qob` (first `qob` server start included) | 3.2 s | 5.9–6.2 s | 5.8 s |
| Heap probe main / `qob` (`used-heap-size-after-gc`/`max-heap-size`) | 32 / 17 179 MB; 23 / 2 147 MB | 33 / 17 179; 23 / 2 147 | 23 / 17 179; 19 / 2 147 |
| SIGINT to the client's group during a build → exit 8 | 23 ms | 24–44 ms | 34 ms |
| `--macos_qos_class=utility` (the `qob` background priority) accepted | yes | yes | yes |

U-32 holds on 7.5.0 and 9.3.3 as on 8.2.0. Note: Bazel prints heap sizes in decimal MB (`-Xmx2048m` → `2147MB`); the
70 % ratio is unit-free, the status fields carry Bazel's values.

## Design notes and deviations

- **`qob` priority**: §5.2 says the `qob` server is started "under nice 10". The daemon may run nothing but Bazel and
  git (§8.3) and `setpriority` before `exec` needs `unsafe` outside `sys/`, so the `qob` startup options carry Bazel's
  own `--macos_qos_class=utility` (macOS) / `--batch_cpu_scheduling --io_nice_level=7` (Linux), never on main.
- **`qob` commands** = `query`, `info` **and `shutdown`** (heap policy, OOM recovery need it). WP22's
  `security::argv::QOB_COMMANDS` lists only `query`/`info`; `lanes::lane::compose` exempts exactly `shutdown` on `qob`
  from that re-check. `build`/`test`/`run`/`coverage`/`cquery`/`aquery` stay impossible.
- **`qob` query options** are added to `query` only (not to `info`/`shutdown`, where they are not command options).
- **No `--noblock_for_lock` on `qob`**: the daemon is its only client; P1/P2 there wait like P0.
- **Maintenance jobs** (heap probe, server shutdown) are P2 at the head of P2; on `qob` they skip the 2 s quiet period
  so the restart always precedes the next shard; on main the probe obeys the quiet period and the 250 ms gap. The
  user-accepted main restart is P1 with `--noblock_for_lock` (parked while the lock is held); `always` restarts only
  as P2 with no P0/P1 queued and skips on exit 9.
- **Heap notification episodes**: `ask` notifies once per episode; an episode ends when a probe is ≤ 70 % or the
  server pid changed. [Not now] suppresses until then.
- **Journal**: one `spawn`/`done` pair per process; its `job` field is the run id (unique per attempt), so several
  attempts of one job never hide each other in `journal::unfinished`.
- **`qob` heap default without `qob_heap_mib`**: `min(25 % RAM, 8 GiB)` on Linux (`/proc/meminfo`); macOS has no safe
  way to read `hw.memsize` outside `sys/` and the daemon may not run `sysctl`, so the default is 4 GiB there (open
  issue: a `sys::total_memory_bytes()` in WP22's `sys/unix.rs`).
- **Reroute** applies to P1 jobs flagged `reroute_to_qob` that ran on main while `qob` is enabled; with §16.6 (qob
  opt-in, `Index` jobs go to `qob` directly when enabled) this mostly matters for jobs queued before the switch.

## Open issues

- Wiring in `crates/gd-daemon/src/main.rs` (integrator): `lanes::Wiring::start(cx)?` + `extensions.push(w.extension())`
  in `wire`, `w.sink.set_hub(running.hub.clone())` in `started`, and hand `w.lanes` to WP23/WP24b.
- The heap notification's buttons use the plugin command `daemon-bazel-restart` (arg `"no"` = [Not now]); WP25 has to
  map it to `bazel.command{args: ["shutdown"]}` or to a daemon call of `Lanes::heap_reply` (no method exists for it in
  the §4.9 catalogue).
- `sys::total_memory_bytes()` for the macOS `qob` heap default (WP22).

## Independent verification (2026-12-07)

`scripts/check.sh gd-daemon gd-bazel-cli` was re-run and passed. The fake-bazel suite passed 7 times (once with 12
busy-looping processes) and reproduced the numbers above: P0 behind T1 2.36–2.41 s; P1 preemption 0.66–0.76 s; T2
interrupt 5.26–5.39 s; exit 9 21–44 ms; reroute 61–106 ms; park retry 5.02–5.08 s; P2 gap 260–325 ms; cancel
0.27–0.35 s; SIGKILL 5.08 s. Real Bazel (U-32): exit 9 after 68 / 55 / 134 ms on 7.5.0 / 8.2.0 / 9.3.3, with the
holder's pid and an unchanged server pid. The rerouted query ran in `qob`, where `-Xmx2048m` reads as 2147 MB.
SIGINT cancel gave exit 8 after 25 / 137 / 29 ms.

The verifier fixed three defects:
- `runner.rs`: the child was reaped (`wait`) before `alive` was cleared. In that window `RunHandle::signal` could hit a
  pid or process group the kernel had already reused. The child is now reaped with `try_wait` under the `alive` lock.
- `mod.rs::fill_status`: every queued job went into `status`. `status` cannot be paged and its reply is capped at
  16 KiB, so a full T1/T2 queue made it fail with `TooLarge`. The list is now capped at 32 entries / 6 KiB
  (test `status_queued_list_is_bounded`).
- `mod.rs`: a ticket was marked admitted before the lanes snapshot was published, so `job.list` could still show the
  job as queued; `external_admission_ticket` failed 1 in 8 runs. The snapshot is now published first.
