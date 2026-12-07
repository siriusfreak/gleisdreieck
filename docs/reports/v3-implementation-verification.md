# v3 daemon implementation — verifier reports

## wp19
Verdict: **PASS with fixes.** WP19's acceptance criteria hold. I re-ran every number I could measure and found two small bugs in the fallback `IndexQuery`, which I fixed and tested. The literal `scripts/check.sh --all` stops at the fmt step, but only because of another package's unformatted file.

**Per criterion**
- **`cargo check --workspace --all-targets`: PASS** — clean.
- **wasm clippy: PASS** — clean on every crate except the native-only list.
- **`check.sh`: PASS** for WP19's packages (gd-proto, gd-store, gd-index, gd-sync, gd-daemon, gd-launcher, fake-bazel, daemon-e2e, gleisdreieck), run step by step: fmt, native clippy, wasm clippy, 493 tests passed, 0 failed.
  - Whole workspace: clippy is clean, 1376 tests passed, 0 failed, 37 ignored, and check-third-party has 0 errors, matching the report.
  - `check.sh --all` itself fails at `cargo fmt --all --check` on `tools/xtask/src/gen_scale.rs:1033`. That file belongs to WP27, which is still working on it.
  - The two new policy greps catch TCP/WebSocket use and `unsafe` blocks, functions, impls and externs. They miss `#[unsafe(no_mangle)]`.
- **Root Cargo: PASS** — `Cargo.lock` only gained entries (libc 0.2.191 plus the new crates). `--profile daemon` builds, and the launcher prints the frozen `ensure` JSON line with exit 3.
- **Stubs: PASS** — all 50 methods with classes and reply limits as in §4.9, §4.5 budgets, every wire enum has an `Unknown` catch-all, every wire struct has `serde(default)`, the §5.6.7 store API, the `affected` types and `LoadGraph`, and the plugin hooks. No root can reach daemon mode, so plugin behaviour is still v2.1.
- **Artifacts: PASS** — all the §10.1 inputs are under `docs/research/artifacts/` with a README (492 KB).
- **Spike: PASS, reproduced** on the real nightly, while the machine was also busy with workspace tests:
  - 200-byte round trip: median 39 µs, p99 1.1 ms.
  - The alias symlink connects.
  - Empty read: 22–26 ms for a 20 ms timeout; 1–12 µs after the peer closes.
  - A blocked write, a 256 KiB echo write and a read past the call budget each crashed the plugin instance at 5.0 s, as reported.
  - `process.start`: 2.6 ms; `wait(0)`: 46 µs.
  - The daemon survived the group kill, closing the project, 330 s of idle reclaim and the server exiting.
- **Bazel 8.2.0 on the 1M workspace: PASS, reproduced** (my times are 20–50% slower because the machine was loaded):

| One-package query | Result |
|---|---|
| Before full load | 0.17–0.4 s |
| After full load (heap 33 → 568 MB, load 12.3 s) | 1.06–1.38 s |
| After load, with `--watchfs` | 0.18–0.29 s |
| On the separate query output base (heap 79 MB) | 0.25–0.55 s |
| After one BUILD edit (U-45), main server | 1.0–1.2 s |

  This confirms the §1.4 "tax ≤ 50 ms" row cannot hold when `main` is the default.

**Bugs fixed** (in `crates/gd-index/src/query.rs`, with tests in `query/tests.rs`, logged in `docs/IFACE-CHANGES.md`)
1. `resolve("//py")` returned `Package` even though `//py:py` exists. Bazel reads `//a/b` as `//a/b:b`, so it now answers `Target` when that target is indexed and `Package` otherwise.
2. Search treated an `@@//x` query differently from `TargetIndex::search`. That gave rank 4 with no match highlight; it now gives rank 3 with the correct match range. Hit order is unchanged.
3. Fallback search built a full result object for every match on every page, so an empty query copied the whole index each time. It now builds them only for the requested page.

**Remaining issues** (not fixed: other packages own them or they are minor)
- WP27 has to run fmt on `gen_scale.rs` before `check.sh --all` can go green.
- In the fallback index, `resolve` still says `Missing` for file names without an extension (for example `LICENSE` in `data`), which it cannot actually know. The v2.1 editor checks files through its own file view, but WP25/WP26 must not report `Missing` as an error without that check.
- For WP20/WP25:
  - `WireLimits` defaults to `max_unacked = 0` and there is no `MAX_UNACKED` constant. The client should clamp to at most 4 KiB and treat 0 as the default.
  - The design calls the path helper `socket_for_project`; the code has `socket_candidates`, and this naming change is not logged as a deviation.
  - `FrameDecoder::default()` has a maximum frame size of 0.
- gd-launcher has no crate-level `#![deny(unsafe_code)]` (§10.1). WP22 owns it; the grep covers it in the meantime.
- In the daemon profile, `strip = true` fails with a warning because `rust-objcopy` cannot find `libLLVM.dylib` in this toolchain, so the binaries are not stripped. That is a machine problem, not a code one.
- Not covered, as the report says: the install consent page, `EditorFocused` timing (U-36), §13.3 items 9–10, and U-44 on a real monorepo (handed to WP31).

Cleanup: the Bazel servers were shut down by the script, and I deleted `/tmp/gd-v3-verify-wp19`, `target/verify-wp19`, the spike plugin build output and the `~/.cache/gleisdreieck` directory my run created. Nothing is kept for a later package.

## wp24a1
**WP24a-1 verification: PASS on every acceptance criterion**, after one bug fix. The only e2e failure comes from my test environment, not the change.

**Criteria (run myself, own target dir and Bazel output root under `/tmp/gd-v3-verify-wp24a1`):**
- **Formatting and lint: PASS.** `cargo fmt -p gd-engine --check` and clippy with `-D warnings` (native all-targets and wasm32-wasip2) are clean. The workspace-wide fmt step in `scripts/check.sh` fails, but only on another package's file (`tools/xtask/src/gen_scale.rs`).
- **Goldens and FakeIo scenarios unchanged: PASS.** `cargo test -p gd-engine` gives 221 passed before my fix and 222 after; no golden files are modified. gd-cli tests: 31 passed (the report said 42; WP24a-2 has since moved some out). Plugin tests: 295 passed.
- **gd-cli e2e against Bazel 8.2.0: PASS.** All 6 ws-minimal scenarios pass (both syncs, build, runconfigs, testparse, U-6). ws-multilang sync-query, build and runconfigs pass. ws-multilang sync-outputBase differs only in the `.classpath` and `pyrightconfig.json` content hashes in `meta.json`. The files themselves match the golden once paths are normalised to `$EXEC_ROOT`; the hashes are taken over absolute paths that depend on the output root, and the goldens were recorded with the default `/tmp/gd-e2e-bazel`. I did not re-run unmodified HEAD.
- **TooLarge at 40 001 targets: PASS.** The query is killed, the previous index stays in memory and on disk, the meta marker is set and one notification is shown. Exactly 40 000 passes and clears the marker.
- **Index JSON over 12 MiB: PASS.** 20 000 targets: no index part is written. The full-sync save step is guarded too.
- **`HostIo::interrupt` defaults to kill: PASS.** The engine uses it only for a user cancel; close and the guards kill.
- **Timings (re-measured, release):**
  - 50 000-target sync with guards lifted: peak 213.8 MiB, same as reported.
  - 50 000-target sync with the guards: stops at 40 299 targets after 0.29 s, peak 41.8 MiB, 0 retained.
  - Index-JSON check: 8.1 ms at the 12 MiB limit.

**Bug fixed: the 40 000-target guard could be bypassed by one target.**
- The guard ran only while output was being read, and it counts complete lines only. A last target without a trailing newline is parsed after the process exits, so 40 001 targets could pass.
- Fix: in `crates/gd-engine/src/sync/job.rs` (`query_done`), the target guard now also runs on the final count, right after `acc.finish()`.
- New test `target_guard_counts_a_last_line_without_newline` in `crates/gd-engine/src/limits/tests.rs`. It fails without the fix and passes with it. fmt, both clippy runs and all tests pass again.

**Remaining issues (minor, not fixed):**
- If a later failure (say a partial sync) happens while the TooLarge marker is set, the status still shows "too large" and hides the new failure message.
- A partial sync that trips a guard sets the marker, but a passing partial sync never clears it.
- When the marker is cleared in the quick-sync step, the clear is saved before the index files are written. If that write fails, the marker is already gone.
- When the index-JSON guard trips at the full sync's save step, the new index stays in memory for the session (a documented deviation).
- `note_build_files` creates an engine entry for a root that was never opened.
- Still open from the report: the plugin doesn't call `note_build_files` yet (WP25/WP19), and the "Large repository" row (`TooLarge::ROW`) still needs WP26 to render it.
- The socket, threading, protocol and 1M+ target review points don't apply here: the engine is single-threaded with no sockets, and the native limits are meant only for daemon builds.

Cleanup is done: no Bazel servers remain, and `/tmp/gd-v3-verify-wp24a1` and `target/verify-wp24a1` are deleted. No later package needs them.

## wp24a2
WP24a-2 verdict: PASS. Both acceptance criteria hold, and I fixed 3 defects in the package's own files and re-ran everything.

**Acceptance**
- **gd-cli e2e byte-identical with `StdLimits::host()`: PASS.** I built the old gd-cli from the current tree with the HEAD versions of its files (including `hostio.rs`) put back, and the new one from the real tree with my fixes. I ran `scripts/e2e.sh --no-cargo all` with each, using my own Bazel root (Bazel 8.2.0).
  - Both runs: 9 passed, 1 failed. The failure is the same for both: multilang sync-outputBase does not match the checked-in goldens.
  - The cause is two hashes in `meta.json` that are taken from raw files containing the work-dir path. The normalised `.classpath.golden` and `pyrightconfig.json.golden` are the same in both runs. This is a gap in the e2e normalisation, not something this package caused.
  - Every other normalised output (.golden dirs, diagnostics, runconfigs, testparse) is identical under `diff -r`.
  - Running the new binary in the old run's work dir gave identical sync-outputBase goldens for both workspaces.
  - U-6: the server pid stayed the same in both runs; the next build waited 25 s (old) and 26 s (new).
- **`StdLimits::native()` lifts the caps: PASS.** The unit tests cover 12 handles, 302 arguments, 3 MiB in one poll, a read of 16 MiB + 1 byte, 10 050 find results and a `u32::MAX` lossless cap. The matching `host()` tests check the old limits and error texts.
- **Checks: PASS for this package's part.** fmt `-p gd-hostio-std -p gd-cli` is clean. Clippy with `-D warnings` on both crates and all targets is now clean in the real tree; the gd-index blocker is gone. A wasm32 build stops at `native only`, as intended.
  - `scripts/check.sh` itself fails at its workspace-wide `cargo fmt --all --check` step, because of other packages' unformatted files (`tools/xtask/src/gen_scale.rs`), so I ran its fmt, clippy and test steps per package.
  - WP19 has already added `gd-hostio-std` to `NATIVE_ONLY` in `check.sh`.
- **Tests: PASS.** gd-hostio-std: 32 passed, 3 ignored (the `perf_*` tests), stable over 8 runs on a heavily loaded machine (load about 33). gd-cli: 31 passed.
- **Perf (`scripts/perf.sh`): PASS.** Idle poll 0.05–0.07 µs. Lossless stream 592–1580 MiB/s depending on load, peak held 4.05 MiB. The new unpolled-tail test runs at about 4 400 MiB/s.

**Bugs fixed** (in `crates/gd-hostio-std/src/{pipe,host,fs,tests}.rs`)
1. **Slow tail mode in `native()`:** once the 16 MiB tail was full, every 64 KiB pipe read shifted the whole 16 MiB buffer in memory. A child writing while the engine was not polling got only 177 MiB/s (2 213 MiB/s with `host()`), with the reader thread using a full core. The stream buffer is now a ring buffer (`VecDeque`) trimmed before appending, so it never grows past the bound; it now runs at about 4 400 MiB/s. New tests: `tail_push_keeps_the_last_bytes_and_never_grows_past_the_bound`, `take_text_from_a_wrapped_ring_buffer` and `perf_native_tail_unpolled`.
2. **Possible hang with a tiny lossless bound:** a `lossless_buffer_bytes` of 1–3 could pause the reader on just an incomplete UTF-8 sequence, which a poll can never take, so the reader was never woken again. The bound is now at least 4. New test: `tiny_lossless_bound_still_delivers_multibyte_text`.
3. **Unbounded memory in `find_project_files` under `native()`:** the walk kept every match in the tree before cutting to `limit`. It now keeps only the `limit` smallest matches as it goes, with the same result. New test: `walk_keeps_only_the_smallest_matches_in_order`.

I added a note on these fixes under "WP24a-2" in `docs/IFACE-CHANGES.md`; no public API changed.

**Remaining issues** (not fixed)
- A native walk still starts at the project root even for `dir/**/BUILD`, so each call scans the whole checkout. The daemon only runs the engine for user builds, so this is low impact.
- The e2e `meta.json` hashes depend on the work dir, so the multilang golden fails anywhere except where it was recorded. That belongs to whoever owns e2e/fixtures.
- `write_atomic` names its temporary file by process id only, so two hosts in one process writing the same file at the same moment could collide. This is minor.

**Cleanup:** all Bazel servers are shut down, and `/tmp/gd-v3-wp24a2` plus both of my target directories are deleted. No later package needs them.

## wp24a3
**WP24a-3 verification: PASS.** I found and fixed one memory bug (details below). `scripts/check.sh gd-bep gd-sync gd-runtest` now passes as a single command: the fmt failures the engineer saw in other packages are gone.

**Results by criterion (all re-run with my own target dir):**
- **check.sh:** PASS. Policy greps, fmt, native clippy, wasm32-wasip2 clippy and tests all pass; 360 tests, 0 failed (359 plus the new regression test).
- **60 MB `pattern` line in 4 KiB pieces:** PASS. It comes back as one `Skipped{pattern}`, the line buffer peaks at 256 B (limit 2 MiB), and skipping takes 20.0 ms (budget 100 ms).
- **3 MiB `namedSetOfFiles` line:** PASS. Every file decodes at both the 64 MiB and 4 MiB limits, and the buffer is released afterwards.
- **65 MiB other line:** PASS. It yields `TooLarge{targetCompleted}` with the exact byte count, and the next event still decodes.
- **Recorded Bazel 7.5/8.2/9.3 streams:** PASS. The tail gives the same result as `BepReader` for every piece size tested.
- **My own fuzz test:** PASS. 3,000 rounds of random chunking against a line-by-line reference model, covering skipped kinds, too-large lines, invalid lines, `\r`, a missing final newline and `max_line` from 50 B to 1 MiB. No differences after the fix.
- **`batch_labels`:** PASS. I compared the port line by line with HG's `calculateTargetBatches` and its test file; all 7 test cases, the split rule, the rank ordering and the per-call shard size match.
- **`export_from` equals the first k of the v2.1 export:** PASS. I reviewed it against the verbatim copy of the old code (recent entries, duplicates, invalid configs, the pruning order). Memory stays at k+1 entries plus the recent-entry maps.
- **Timings (release):** tailing a 16 MiB stream takes 32.0 ms (budget 1 s), `batch_labels` on 200k labels 67.2 ms (300 ms), `export_from` on 300k targets 25.8 ms (300 ms).

**Bug fixed:**
- **Line buffer could reach twice `max_line`** (`crates/gd-bep/src/tail.rs`). While a line is buffered, the vector's automatic doubling could reserve about 2× the limit. Example: a 48 MiB buffer plus a 15 MiB piece reserved 96 MiB, measured. The daemon can hit this when it reads large pieces at once. Growth is now capped at `max_line`, and I corrected the `buffer_capacity` doc comment.
  - New regression test: `large_pieces_never_reserve_beyond_max_line` in `crates/gd-bep/tests/tail.rs`. It failed at 96 MiB before the fix and stays within 64 MiB after.
  - I added a verification note to `docs/reports/wp24a3-acceptance.md`.

**Remaining issues (none block acceptance):**
- **`progress` in the skip list:** user builds that go through `BepTail` with the default skip list lose progress and stdout text. WP24b needs its own skip list for those.
- **Shard size above 10,000:** `batch_labels` caps it at 10,000 where HG only caps per package. This is harmless because the design limits shards to 100–10,000.
- **`batch_labels` performance:** it copies each label's package name into a hash map key. That costs nothing at the design's largest scope of 200k labels, but would be slow at millions; T2 is blocked above 100k anyway.
- **Long whitespace-only lines:** these are reported as `TooLarge` with an empty kind when they arrive in pieces, and are ignored when they arrive whole. This is cosmetic.

Files changed: `crates/gd-bep/src/tail.rs`, `crates/gd-bep/tests/tail.rs`, `docs/reports/wp24a3-acceptance.md`. My scratch test file and `target/verify-wp24a3` are deleted. Cargo.lock was not touched and no Bazel was used.

## wp27
WP27 verification: **PASS** on all three CI criteria. Both Ref misses the engineer reported are real and reproduce. I fixed one measurement bug in `bench tax`.

**Checks**
- **Per-package checks: PASS.** `scripts/check.sh xtask daemon-e2e` cannot finish: its workspace-wide fmt step fails on other packages' files (`gd-bep/src/proto.rs`, and `gd-proto` cannot find its `convert` test module). I ran the steps per package instead: fmt clean for both; clippy `-D warnings` clean for xtask; daemon-e2e has no warnings of its own (only `gd-bep`, which is mid-edit elsewhere, has clippy errors); xtask 27 tests pass (1 ignored perf test), daemon-e2e 9 pass.
- **Deterministic: PASS.** A 50k-target tree with every output type, written with 1 and with 6 threads, came out byte-identical (241,124 files); seed 2 differs. No panics on bad arguments.
- **Matches real Bazel: PASS.** `perf-daemon.sh --scale R100k --shape-check --bazel` exits 0. On 7.5.0, 8.2.0 and 9.3.3, 983/983 records match with no diffs, the files are byte-identical apart from the rule hash, and the digests equal the recorded ones.
  - Beyond the criterion, the whole R100k realistic workspace (100,001 records, including the 50,000-target macro package) and `@ext_007//...` match real `bazel query` 8.2.0 with no diffs, and the 5,001 package lists are equal.
- **Downstream consumers: PASS.** The generated BEP stream (246,362 events, 0 invalid) and all 49,976 info files parse with the real `gd_bep` and `gd_sync::info` code. All 49,693 info files the BEP stream points to exist on disk.
- **Report and exit codes: PASS.** The report prints 44 metric rows with their kind. It exits 1 on a miss, 0 when only rows are pending, and 2 on a malformed results file.

**Ref numbers, measured again**
| What | My measurement | Budget |
|---|---|---|
| Generator R1M, NDJSON only | 12.1 s, 24.8 MiB | ≤ 60 s |
| Generator R1M, realistic workspace | **136.6 s** (3.83 M files, 1.86 GB) | ≤ 60 s — **miss** |
| Generator R5M NDJSON | 101 s, 35.6 MiB peak | ≤ 64 MiB — pass |
| Main-server tax, default `main` lane | **2,248 ms and 2,582 ms** | 50 ms — **miss** |
| Main-server tax, `qob` lane | 16 ms | 50 ms — pass |
| Bazel heap after T1, `main` / `qob` | 1,744 MB / 26 MB | — |

**Bug fixed** (`tools/daemon-e2e/src/bench.rs`)
- **Tax baseline:** the before-T1 baseline query ran after only one warm-up on a freshly started Bazel server. It measured 413 ms instead of about 77 ms. That gave a −337 ms `qob` tax and made the `main` tax look about 340 ms smaller than it is.
  - Now there are 3 warm-ups, and the baseline is the lower of the probe before any T1 and the probe after the `qob` run.
  - Re-run: baseline 77 ms, `qob` tax 16 ms.
- **Minor:** `measure` now finds the `/usr/bin/time` block at the last " real " in stderr rather than the first, so the program's own stderr is not cut off.
- I appended a verification section (§6) to `docs/reports/wp27-scale-benchmarks.md`.

**Remaining issues**
- **Generator time:** the realistic R1M workspace misses 60 s because of APFS file creation. The budget needs re-baselining by the architect.
- **Main-lane tax** of about 2.2–2.6 s misses 50 ms by 45–50×. This bears on product-owner decision 4 (`main` as the default lane).
- **Warm T1 in `qob` may miss 35 s:** I measured 36.2 s and 56.9 s for Bazel alone. Another package's Bazel runs were going at the same time (load average about 36 on 10 cores), so these are noisy upper values. Re-measure on a quiet machine before the release gate.
- **Daemon part not testable yet:** every daemon and plugin row is still PENDING. The `--daemon` path of `perf-daemon.sh` and the RPC suite have only run against a scripted fake daemon. The `ensure` call also omits `--proto` and `--client`.
- **check.sh:** blocked by other packages' fmt problems, as above.
- **Toolchain:** `rust-objcopy` fails to load `libLLVM.dylib`, so release builds can't strip. Harmless because `perf-daemon.sh` sets strip to false.

Cleanup: my Bazel servers are shut down, and `/tmp/gd-v3-verify-wp27*` and `target/verify-wp27` are deleted. Nothing is needed by a later package.

Files changed: `/Users/sirius/repos/gleisdreieck/tools/daemon-e2e/src/bench.rs`, `/Users/sirius/repos/gleisdreieck/docs/reports/wp27-scale-benchmarks.md`

## wp27b
WP27b verification: PASS, after two fixes to `tools/fake-bazel`. I re-ran every check myself after the fixes.

**Checks**
- `scripts/check.sh fake-bazel`: PASS, run in full. The workspace format check is clean now that the gd-store files are fixed. Policy greps, fmt, clippy `-D warnings`, 22 unit and 22 integration tests and check-third-party all pass. No `unsafe` or TCP in the crate, and `Cargo.lock` lists only gd-core, serde and serde_json for fake-bazel.
- **Criterion 1 (scenario files):** PASS. All 28 scenario files pass their self-tests. I added a copy of one scenario with a wrong expected exit (5 instead of 39) and the harness failed on it; the copy is deleted.
- **Criterion 2 (gd-cli e2e):** PASS. `tools/fake-bazel/e2e.sh all` gives 8/8 on ws-minimal (including u6 and u19 on 7.5.0 and 9.3.3) and 4/4 on ws-multilang. Multilang sync-outputBase passes only through the script's path-hash recomputation; I read that code and it fails on any other difference.
- **My measurements** (release build, R100k realistic workspace, 2 broken packages, 2 external repos):

| Measurement | Me | Engineer |
|---|---|---|
| Cost per invocation | 17 ms | 17 ms |
| Full T1 query, 99,986 records (exit 3) | 0.14 s warm | 0.31 s |
| SIGINT to exit 8, median / max | 33 / 54 ms (26 ms when sent to the process group) | 38 / 54 ms |
| T2, `infos: in-place`, every query label in 100 shards | 16.1 s, all shards exit 0 | 13 s |
| T2, hard-linked info files | 78.8 s | 51 s |

  SIGKILL to the client's process group leaves no survivors. The hard-linked T2 run is slower than reported but is not the mode the report recommends for the budget; in-place stays well under 60 s.

**Bugs fixed** (in `src/run.rs` and `src/bep.rs`, with new tests in `tests/generator.rs` and `src/bep.rs`)
1. **Wrong Bazel semantics, causing false T2 shard failures.** A target named explicitly but absent from the generator's top-level BEP events got "no such target" and exit 1. That covered 991 `manual` targets, the `config_setting` `//tools:opt`, and every external `@repo//…` target. External `:all` and `...` patterns silently built nothing. Real Bazel builds all of these when they are named, and the T2 scope (the closure) contains manual dependencies. Result before the fix: 50 of 100 R100k shards exited 1. Now these targets get generated `targetConfigured`/`targetCompleted` events that reuse the recorded configuration id and aspect name. Each also gets the named set that holds its info file; the BEP index now records which target owns each set (cache file renamed `bep-index-v2`). Wildcards still skip them, and unknown targets, packages and repositories still fail with Bazel's texts.
2. **Unreadable `--target_pattern_file` silently built nothing and exited 0.** It now prints `ERROR: I/O error reading from <f>` and exits 2.

The README and a new verification section in `docs/reports/wp27b-fake-bazel.md` are updated.

**Remaining issues** (none affect the CI scope of R100k or less)
- The BEP index is re-read on every build. That is fine at R100k but would take seconds per T2 shard at R1M.
- `//p:all` and `//p/...` build patterns scan every indexed target. The daemon's shards use explicit labels, so this doesn't matter there.
- Not modelled: `-k`, `--build_tag_filters`, and the error real Bazel gives when residue patterns and `--target_pattern_file` are both used.
- The engineer's open issues stand: `--output=streamed_proto` needs gd-bazel-cli, and a client started with SIGINT ignored can't be interrupted when Perl is missing.

My target dir and `/tmp` scratch are deleted. No Bazel was started and no lock-holder processes are left running.

Files:
- /Users/sirius/repos/gleisdreieck/tools/fake-bazel/src/run.rs
- /Users/sirius/repos/gleisdreieck/tools/fake-bazel/src/bep.rs
- /Users/sirius/repos/gleisdreieck/tools/fake-bazel/tests/generator.rs
- /Users/sirius/repos/gleisdreieck/tools/fake-bazel/README.md
- /Users/sirius/repos/gleisdreieck/docs/reports/wp27b-fake-bazel.md

## wp20
WP20 (gd-proto): **PASS**. Every acceptance criterion passes when I run it myself. The full `scripts/check.sh gd-proto` still fails, but the failures are only in other packages' unfinished files, as the engineer said. I ran it with `CARGO_FLAGS=--offline` in `target/verify-wp20`.

**check.sh** — the policy greps pass. It then stops at `cargo fmt --all --check`, and every diff is in files gd-proto doesn't own: `crates/gd-bazel-cli/src/query_proto/tests.rs`, `crates/gd-bazel-cli/tests/query_proto.rs`, `crates/gd-bep/src/proto.rs` and `crates/gd-bep/src/proto/tests.rs`. Clippy without `--no-deps` also fails, on 2 errors in `crates/gd-bep/src/proto.rs` (WP29): `collapsible_if` and `collapsible_match`. So I ran the remaining steps one at a time for gd-proto:
- `cargo fmt -p gd-proto --check`: clean.
- Native clippy `--all-targets -D warnings --no-deps`, with and without `testkit`: clean.
- wasm32-wasip2 clippy `--no-deps`, with and without `testkit`: clean.
- `cargo test -p gd-proto`, with and without `testkit`: 63 passed, 0 failed, 3 perf tests ignored. After my fix it is 64 passed.

**Acceptance:**
- **Round trip with goldens: PASS.** 162 goldens (68 requests, 55 replies, 12 errors, 25 events, plus `bootstrap.json` and `ensure.json`). The tests check that all 50 methods and all 14 event kinds have a golden.
- **Unknown fields and variants: PASS.** The tests ran green, and my own scan of the source found no rule violations (every struct `#[serde(default)]`, every enum has an `Unknown` catch-all). The only structs without `#[serde(default)]` are `WireRequest` and `WireResponse`; that is by design, since `m` and `p` are required.
- **`FrameDecoder` property test: PASS.** It tries every split point of 1 000 sequences (more than 100 000 checks). Bad magic, bad kind and oversize frames are rejected.
- **wasm clippy: PASS** (with `--no-deps`; without it, the gd-bep errors above stop the build).
- **`perf_decode_search_page`: PASS.** On a 65 554-byte page with 293 hits, two serial release runs gave a mean of 303 µs and 171 µs (best 158 µs). The machine was shared with other builds. The budget is 1 ms, asserted at 3 ms. Encoding the same page took 110–117 µs, and the 10⁶-case decoder fuzz took 402–534 ms with no panic.
- **Dependents: PASS.** `cargo check --all-targets` of gd-daemon, daemon-e2e and the plugin (`gleisdreieck`) passes, and daemon-e2e's tests pass (9/9).

**Bug fixed** (`crates/gd-proto/src/lib.rs`, `encode_reply_raw`): the reply size limit was only checked after the whole reply had been written to the output buffer. An oversized reply that can't be paged (possible at 1M–5M targets) was therefore copied in full, possibly many megabytes, before being rejected. It now writes through a bounded writer that stops as soon as the reply passes `min(limit, MAX_PAYLOAD)`. Going over the reply limit returns `TooLarge { len: limit+1, limit }`; going over the frame size returns `Frame(TooLarge)`. The output buffer is left unchanged in both cases. I added the test `reply_limit_is_exact_and_bounded` in `crates/gd-proto/src/tests/envelope.rs` and noted the change in the WP20 entry of `docs/IFACE-CHANGES.md`. All tests and clippy runs above passed again after the fix.

**Reviewed, no defect found:**
- **Frame decoder:** buffer compaction, `need()` (never 0), `take_id` (only matches responses), the stash cap (newest `Ack` only), no panics on random input.
- **Paths:** they match §3.2, and `max_home_len` = 54 with a real bind of a 96-byte socket path. Permissions (0600/0700, `lstat`) are the daemon's job, not this crate's, so I didn't check them here.
- **`ensure`:** the argv, the error codes and which codes switch to fallback match §3.3.
- **Event decoding:** items are decoded one at a time, and skipped items still count towards the highest `seq`.

**Remaining issues:**
1. The fmt and clippy failures in gd-bep and gd-bazel-cli belong to WP29 and the gd-bazel-cli owner.
2. Minor: `WireRequest.m` is a `&str` borrowed from the input, so a method name with JSON escapes fails to decode and the connection is closed. This is what the design specifies; our own encoder never writes such names.
3. Minor: the test in `methods.rs` checks `max_reply ≤ MAX_PAYLOAD` but leaves out the 96-byte envelope. The largest limit is 512 KiB, so there is plenty of room in practice.

No Bazel was used. I deleted `target/verify-wp20`.

## wp21
**WP21 verdict: PASS with caveats.** I re-ran every CI and Ref criterion and all pass. I found and fixed 6 real defects. Some issues remain open (listed at the end).

**Checks**
- `scripts/check.sh gd-store gd-index` passed on the first run (exit 0): policy greps, fmt, clippy native and wasm, tests.
- After my fixes, a re-run stopped at workspace fmt on other engineers' files (`gd-bazel-cli/src/{flags,startup}.rs`). The remaining steps, run directly for the two crates, pass: fmt, clippy native and wasm, 34 + 27 tests, `perf_r100k`.
- I could not re-run the plugin's search goldens: `plugin/src/ui/targets.rs` currently does not compile because of other engineers' work. gd-index's own test comparing the new search with the verbatim v2.1 code passes.

**CI criteria**
- Oracle over 200 workspaces (get, owners, executables, package, ordered top-50 and page 2; on the base, after deltas, after reopen, after compaction): PASS. I read the test and it is not vacuous.
- Parallel or pruned search: PASS. `TargetIndex` output unchanged: PASS.
- Crash at every step, edit during a build survives, resumed build equals an uninterrupted one, every `EdgeKind` at the max id, rdeps of an external label: all PASS.

**Ref criteria** (re-measured on freshly generated realistic NDJSON; load average 5–14 from other engineers)

| Metric | R1M | R5M |
|---|---|---|
| Build, old snapshot served | 9.2 s | 53.6 s |
| Peak memory (macOS footprint) | 410 MiB | 1 062 MiB |
| Open | 57 ms | 257 ms |
| Steady memory | 150 MiB | 561 MiB |
| Search p50 / p99 | 1.1 / 4.4 ms | 4.8 / 24.6 ms |
| Owners, cold | 0.04 ms | 0.07 ms |
| Patch of the 100 k-target package | 108 ms, +1 KB | 140 ms, +1 KB |
| Index size | 314 MB | 1.58 GB |
| Compaction | 10.1 s | 51.8 s |

All within budget, with two caveats:
- **R1M peak:** only as footprint. `ps` RSS is 612 MiB, over the 512 MiB budget.
- **R5M under load:** an earlier R5M run, while my own builds ran alongside, measured search p99 at 61 ms (budget 30) and compaction at 58.8 s (the partitioning threshold is 60 s). Both have little headroom.

**Bugs fixed** (each regression test fails before the fix and passes after; tests in `crates/gd-store/src/tests/review.rs` and `extsort.rs`)
1. A search cursor near `usize::MAX` panicked on overflow, and a cursor like `1000000000000` aborted the process on allocation (`search.rs`).
2. Tree cursor `m:<pkg>#<huge>` and `complete` with `limit = usize::MAX` overflowed (`tree.rs`).
3. A failed overlay append (disk full, I/O error) left a partial record, so every later append was lost on reopen. The log is now truncated back on error, and a record that fails to decode is cut off at open. The same rollback now applies to aspect appends, where a partial batch would have shifted later offsets.
4. The overlay log grew without bound: repeated saves of one package never triggered compaction, yet the whole log is read at open. Log size above the overlay cap now counts as compaction pressure.
5. `compact` while a base build is open could lose edits made during the build; it is now a no-op then.
6. The final merge of a build opened every spilled run at once, one per shard plus size spills. With hundreds of shards that exceeds the 256 open-file limit launchd services get on macOS, and costs 256 KiB of buffer per run. Runs are now merged in passes of at most 64.

**Remaining issues** (need an architect or engineer decision)
- `TargetRecord::from_query` treats a rule label in `srcs` (for example a filegroup) as a file. That gives a false owner and drops the edge, so `executables_for_file` differs from v2.1 in that case. Fixing it needs a "maybe-edge" step in the build's edge join.
- `resolve` never returns `Output`, because records have no outputs field.
- Search ignores `in_scope_only`, so the daemon has to over-fetch to fill a page.
- Aspect compaction holds all live aspect records in memory; a large T2 scope could reach hundreds of MB.
- If a commit fails after the MANIFEST rename, the writer keeps appending to the old log; it is not marked unusable.

I logged no interface changes. I added a verification section to `/Users/sirius/repos/gleisdreieck/docs/reports/wp21-store.md`. Generated data and `target/verify-wp21` are deleted, and I started no Bazel.

Files I changed:
- `/Users/sirius/repos/gleisdreieck/crates/gd-store/src/{store.rs,search.rs,tree.rs,aspect.rs,extsort.rs,lib.rs,tests/mod.rs,tests/review.rs}`

## wp22
WP22 verdict: **PASS**, after I fixed four defects in WP22's own files. With the fixes, every acceptance criterion and Ref number passes; I ran each one again myself.

**Checks**
- fmt and clippy are clean for `gd-daemon` and `gd-launcher`. Clippy needs `--no-deps` because gd-store (WP21) still has warnings.
- `scripts/check.sh gd-daemon gd-launcher` still fails at the workspace-wide `fmt` step, on `crates/gd-store/src/tests/perf.rs` (WP21's file, not WP22's).
- Tests: 76 of 76 passed in debug before my changes, 80 after (4 new regression tests). The server and lifecycle suites passed 4 more times in a row. Launcher release tests: 10 of 10.

**CI criteria, re-run:** all PASS.
- Host-kill through the real launcher: `getsid` equals the daemon pid, its pgid differs from the launcher's, both readers see EOF, and ping works.
- 20 `ensure`s plus a `serve` with another `XDG_CACHE_HOME`: exactly one daemon, the loser reports `already_running`.
- Also passing: idle exit, stale socket, other-host lock (never broken), `HOME` of 54 characters binds and 55 gives `path_too_long` with limit 54, engine replaced on disk re-execs with the same pid, version matrix, peer-uid stub, unsafe directories, the four launcher layouts (release ignores `$GLEISDREIECK_ENGINE`), stalled reader, and global byte budgets with 32 sessions.
- 1 M-frame fuzz: no panic. It took 57 s before my fixes and 22 s after; the gap was dropped `hello`s waiting for client timeouts.

**Ref numbers (release, this M1 Max):** all within budget. Other packages' heavy builds were running at the same time.

| Metric | Budget | Measured |
|---|---|---|
| `ensure` against a running daemon | ≤ 300 ms | p95 6.0 ms (run 1), 55 ms (run 2, loaded machine) |
| Cold start to ping | ≤ 500 ms | p50 67 ms, p95 111–120 ms |
| First start after copying the binaries | ≤ 500 ms | 344–471 ms |
| Ping p99, 16 sessions | ≤ 0.5 ms | 0.307–0.326 ms |
| Idle CPU | ≤ 0.1 % | 0.008–0.011 % |

**Bugs fixed (each with a regression test except the last)**
1. **Pipelined `hello` could be lost** (`server/conn.rs`, `listener.rs`). The listener told the dispatcher about a new connection only after the connection's reader thread had started. So a pipelined `hello` sometimes arrived first and was silently dropped: 5 of 1000 under CPU load, reproduced before the fix. An early EOF could also leave a dead entry and an open fd behind. `Conn::spawn` now registers the connection with the dispatcher before starting its threads.
2. **Queued requests escaped the byte budgets** (`dispatch.rs`, `pool.rs`). Requests waiting for or running in the query pool were no longer counted against the rx and global budgets, so up to 32 × 16 × 1 MiB could pile up uncounted. They now stay counted until answered.
3. **Journal recovery could erase new records** (`lifecycle/journal.rs`, `serve.rs`). Recovery emptied `jobs/journal.jsonl` only after its 5 s grace period, running alongside the lanes. Any Bazel spawn the new daemon journalled in that window would have been wiped. The journal is now read and emptied in `serve` before the server starts (`take_unfinished`); signalling still runs in the background (`recover_entries`). Both functions are new and additive.
4. **Cursors unbounded per session** (`server/cursors.rs`). They were capped only by snapshot count, so one session could pin unlimited cursor states. Now at most 64 per session (`MAX_PER_SESSION`), oldest evicted first.
5. **Outbox counter could underflow** (hardening). The dispatcher's outbox byte counter now uses saturating subtraction, so a miscount can't panic that thread.

**Remaining issues (not fixed)**
- Linux code paths were not compiled or tested, as the engineer said.
- Partial frames held in each connection's decoder (about 1 MiB) are not charged to the global budget: up to about 40 MiB across 40 connections.
- Pre-1.0 exact protocol matching: right after an engine upgrade, a new `ensure` talking to the old running daemon reports `incompatible` until that daemon re-execs (up to about 60 s).
- Ctrl-C on a terminal `serve` counts toward crash-loop detection.
- On log rotation, stderr is redirected to the log file even for a terminal `serve`.
- The "last sync was interrupted" notification is still open (belongs to WP22b/WP24b).

I appended a verification section to `/Users/sirius/repos/gleisdreieck/docs/reports/wp22-daemon-core.md`. Other changed files: `/Users/sirius/repos/gleisdreieck/crates/gd-daemon/src/server/{conn,listener,dispatch,pool,cursors}.rs`, `/Users/sirius/repos/gleisdreieck/crates/gd-daemon/src/lifecycle/{journal,serve}.rs` and `/Users/sirius/repos/gleisdreieck/crates/gd-daemon/tests/server.rs`. Cleanup is done: `target/verify-wp22` and the temporary directories are deleted, no daemons are left running, and no Bazel was used.

## wp22b
**WP22b verification: PASS, after three defects fixed.** `scripts/check.sh gd-daemon gd-bazel-cli` passes after the fixes (policy greps, fmt, native and wasm clippy, all tests). The fake-bazel suite passed 7 more times, once under 12 busy-looping processes. Real Bazel was run again on 7.5.0, 8.2.0 and 9.3.3.

| Criterion | Result | Evidence (my runs) |
|---|---|---|
| P0 behind a P2 T1 shard | PASS | starts after 2.36–2.41 s (SIGINT → exit 0.36–0.41 s); shard resumes ≥2 s later |
| P1 preempts a T1 shard | PASS | shard ends 0.66–0.76 s after the P1 arrives; P1 starts at once |
| P0 interrupts a T2 shard | PASS | after 5.26–5.39 s; start order is shard-a, user, shard-a |
| Exit 9 on main | PASS | exit 9 in 21–44 ms; rerouted to `qob` in 61–106 ms; parked retry after 5.02–5.08 s while a P0 still runs; P2 requeued after 15.0–15.7 s (sped-up clock) |
| ≥250 ms between P2 commands on main | PASS | 260–325 ms (282–378 ms in fake-bazel's log) |
| `qob` options on main / `qob` asked to build | PASS | `startup::qob_options_never_on_main` and `qob_never_builds` fail as required; at runtime both end as `BadCommandLine` and never start |
| `allowBazelShutdown = ask` | PASS | one notification, no shutdown over 50 probes or after "Not now"; one shutdown with `--noblock_for_lock` after "Restart" |
| SIGINT cancel | PASS | exit 8 after 0.27–0.35 s, lock free at once; a client that ignores SIGINT is killed after 5.08 s |
| Orphan recovery | PASS | the exact (pid, start time) entry is interrupted; the entry with a wrong start time is left alone and keeps running |
| Real Bazel (U-32) | PASS | exit 9 after 68 / 55 / 134 ms with the holder's pid; server pid unchanged; queries run in `qob` with `-Xmx2048m` (shows as 2147 MB); SIGINT gives exit 8 after 25 / 137 / 29 ms |

**Bugs fixed (only in this package's files):**
1. `crates/gd-daemon/src/lanes/runner.rs`: the child was reaped before the "alive" flag was cleared. In that gap a signal could reach a pid or process group the system had already given to another process. The child is now reaped with `try_wait` while holding the same lock that signalling uses.
2. `crates/gd-daemon/src/lanes/mod.rs` `fill_status`: every queued job went into the `status` reply. `status` can't be paged and is capped at 16 KiB, so a full T1/T2 queue would make it fail with `TooLarge`. The list is now capped at 32 entries / 6 KiB; new test `status_queued_list_is_bounded`.
3. `crates/gd-daemon/src/lanes/mod.rs`: a ticket was marked admitted before the lanes snapshot was updated, so `job.list` could still show the job as queued. `external_admission_ticket` failed 1 run in 8. The snapshot is now updated first, and 6 later runs passed.

I added a "verification" section to `/Users/sirius/repos/gleisdreieck/docs/reports/wp22b-lanes.md`. Bazel servers are shut down, and `/tmp/gd-v3-verify-wp22b` and `target/verify-wp22b` are deleted. No Cargo files changed.

**Remaining issues (not fixed):**
- **Integrator:** the three `lanes::Wiring` lines are still missing from `main.rs`, so the daemon doesn't use the lanes yet.
- **`job.list` handler (whoever writes it):** `Lanes::jobs()` returns every job with no cap, but `job.list` replies are capped at 16 KiB, so the handler must cap or page.
- **Panics:** if a job body panics in `command` or `finished`, the scheduler thread dies and both lanes stop for good. Low risk, but no `catch_unwind`.
- **Edge case:** a job rerouted to `qob` stays queued there if `queryServer` is switched back to `main`.
- **Architect sign-off needed:** the deviation from `nice 10` (Bazel's `--macos_qos_class=utility` on macOS instead) and the `shutdown` exemption on `qob`. WP22 still needs to add `shutdown` to its own `QOB_COMMANDS` list and provide `sys::total_memory_bytes()`.
- **WP25:** must map the `daemon-bazel-restart` plugin command.
- **U-32:** can be marked confirmed for 7.5.0 and 9.3.3 (8.2.0 was already confirmed).

## wp25
**WP25 verification: PASS once the 3 defects below were fixed.** I re-ran every acceptance criterion myself. All 390 plugin unit tests pass (7 ignored), plus the memory and doccache tests.

**Checks**
- `scripts/check.sh gleisdreieck`: the policy greps pass. The `fmt --check` step fails only on `tools/fake-bazel/**` (not a WP25 file), and the script stops there. I ran its remaining steps on the plugin: `cargo fmt -p gleisdreieck --check`, clippy native `--all-targets`, clippy wasm32-wasip2 and the tests are all clean after my changes.

**Acceptance (MockHost + ScriptedPeer)**
- **IPC wait:** PASS. With a daemon that never answers, editor calls stay ≤ 8 ms; adopt, tick, files_changed, settings_changed and project_closed each stay ≤ 10 ms (asserted from the meter; `activate` does no IPC).
- **Stalled daemon:** PASS. 1,500 changed files plus a 300-pattern build: 0 blocked writes, at most 4,096 unacknowledged bytes, and everything arrives in order once the daemon reads again.
- **Silent / slow / closed daemons:** PASS, but only after the client fix below. The slow daemon is kept (its ping is answered), the silent one is declared unresponsive after the 1 s ping timeout, and the closed one is caught by the ping write failing. Note that the end-to-end silent test also accepts `Daemon` as a final mode; the strict check is in the client tests.
- **Cancellations:** PASS. A cancelled write reconnects; a cancelled read keeps the connection.
- **One blocking RPC per provider call:** PASS.
- **Cache-hit path:** PASS. Release: mean 295–364 ns, worst 6–61 µs, against 0.6 ms.
- **Hit rate:** PASS. 99.0% hits, 100% of calls answered.
- **Instance rebuild:** PASS. It reconnects with the stored resume token on the first tick.
- **§7.2 transitions and §7.4 texts:** PASS. Every transition has a test, and I spot-checked the texts against the design.
- **Memory:** PASS. Full caches use 30.4 of 32 MiB; peak 40.1 MiB against the 64 MiB budget. This is measured natively, as a stand-in for wasm linear memory.

**Bugs fixed (WP25 files only, each with a new test)**
1. `client.rs` `check_health`: if the daemon dies while the 4 KiB credit is used up, the confirming ping can never be written. Its timeout clock was restarted on every tick, so the root stayed "connected" to a dead socket forever. It is now declared dead (`Dead::Eof`) 1 s after a suspected EOF. In `conn.rs`, a read that really waited now resets the fast-empty-read count, so stray quick empty reads can't add up to a false EOF.
2. `cache.rs` `evict_packages`: the owners cache was scanned once per changed package. One event naming 10,000 packages took about 340 ms in a release build, blocking the plugin and dropping editor calls. It is now one scan per event: 8–10 ms for the whole eviction.
3. `mod.rs` `on_files_changed`: if the connection had died while the tick was stopped (idle), it returned without re-arming the tick, so the reconnect never started.

I also made `backend::with_remote` answer `Unavailable` instead of panicking when a read nests inside another read of the same client; a panic would crash the plugin instance.

**Remaining issues (not fixed)**
- `try_connect` falls back to sending another workspace daemon's resume token. Both daemons run as the same user, so it is low risk, but it is unneeded.
- A bad `events.poll` page is never acknowledged, so it is re-polled every 250 ms.
- `Overflow` and `reset` evict with generation 0, so replies computed before them can still fill the cache.
- The engineer's open items stand: the status-menu hook, the `EditorFocused` prefetch trigger and `src_exts` subscription (router edits), the 4 × 32 MiB cache cap with 4 workspaces open, `note_build_files` not called, and the `IndexQuery` lint being a ratchet with allowances rather than the strict ban in §6.3.
- Nothing was run against a real daemon or the runtime harness (that is WP31's).
- I reviewed his one-line edits to `commands.rs`, `lib.rs` and `manifest_lint.rs` and they are fine.

No Bazel was used, and `target/verify-wp25` is deleted.

**Files changed:**
- `/Users/sirius/repos/gleisdreieck/plugin/src/daemon/client.rs`
- `/Users/sirius/repos/gleisdreieck/plugin/src/daemon/conn.rs`
- `/Users/sirius/repos/gleisdreieck/plugin/src/daemon/cache.rs`
- `/Users/sirius/repos/gleisdreieck/plugin/src/daemon/mod.rs`
- `/Users/sirius/repos/gleisdreieck/plugin/src/daemon/backend.rs`
- `/Users/sirius/repos/gleisdreieck/plugin/src/daemon/{client,cache,backend}/tests.rs`
- `/Users/sirius/repos/gleisdreieck/plugin/src/daemon/tests.rs`

## wp29
WP29 verification (`wp29`): FAIL. The two decoder criteria pass, but the R1M T1 time misses its ≤ 18 s budget because Bazel itself is too slow. I fixed two small bugs in the package's own files.

**Checks**
- `scripts/check.sh gd-bazel-cli gd-bep` does not get past its first step: the workspace-wide policy grep fails on `crates/gd-daemon/src/server/conn.rs:106` (`std::net::Shutdown`), which is not WP29's file.
- I ran its steps scoped to the two crates instead: fmt is clean, clippy native and wasm32-wasip2 with `-D warnings` are clean, and 216 tests pass with 0 failures. All of this was re-run after my fixes.

**Criteria**
1. **Record-identical to the JSON paths (CI): PASS.** All 18 query pairs and 24 BEP pairs match; the BEP pairs give the same `BepTail` items at every chunk size and the same `BepModel` answers. The fixtures are real: the `MANIFEST.txt` files record each Bazel invocation, and the `normalize.py` re-encoding checks out. The 1,000,000-record R1M dump also matched (`perf_query_proto_r1m_dump`).
2. **≥ 300 MB/s per core (Ref): PASS.** Re-measured in release at load 7–17 on 10 cores:

   | Test | Throughput |
   |---|---|
   | Query views, 64 MiB mix | 641 MB/s |
   | Owned `QueryTarget`, 64 MiB mix | 310 MB/s (just above the line) |
   | R1M dump, views / owned | 1013 / 641 MB/s |
   | Binary BEP, 64 MiB | 1752 MB/s |
   | `bep1m.bin` (1 GB) | 741 MB/s, peak buffer 2,258 B |

3. **R1M T1 in `qob` ≤ 18 s warm (Ref): FAIL (confirmed).** I re-ran `t1-ref.sh` on the bare `ws1m` with `streamed_proto`: cold 26.7 s, warm 24.2 s and 21.1 s. Decoding took only 0.5–0.75 s of that, so the time is Bazel's. The realistic R1M will be slower still (the engineer measured 88 s); I did not re-run it. The architect needs to restate this budget or allow `qob` to keep state between runs.

**Review**
- Malformed input can't panic: no `unsafe`, framing and lengths are checked, and records over 64 MiB are skipped without being buffered.
- Memory stays flat at millions of targets: one record buffer per reader, released above 1 MiB.
- Field numbers match `build.proto` and `build_event_stream.proto`, and the BEP decoder handles proto3 default values the way the JSON path does.
- I also fuzzed both decoders from outside the repo: 4,500 randomly mutated recorded streams, random chunk sizes and record limits, in debug and release. No panics, and the output was identical for every chunking.

**Bugs fixed**
1. **`ignored_bytes()` double-counted** in `query_proto.rs` and `gd-bep/src/proto.rs`. When a length prefix was not a varint, the rest of the chunk was counted twice (452 instead of 226 bytes in the test). `broken()` now counts only the prefix bytes already consumed, and both tests assert the exact count.
2. **An empty event id was misread** in `gd-bep/src/proto.rs` `id_field`. With an empty `BuildEventId` it read the next top-level field as the event kind (for example "progress"). It now reads only inside the id message; a unit test was added in `proto/tests.rs`.

I appended a verification section to `/Users/sirius/repos/gleisdreieck/docs/reports/wp29-binary-decoders.md`.

**Remaining issues**
- The ≤ 18 s T1 budget needs an architect decision.
- Owned decoding of the all-attributes mix sits at the 300 MB/s line (310 measured); the T1 path uses views, which are well above it.
- Follow-ups for other packages: WP23 should switch T1 to `streamed_proto` read with `feed_views`, and WP24b should tail `--build_event_binary_file`.
- The policy-grep failure in gd-daemon belongs to that package.
- Cleanup: my target dir and `/tmp/gd-v3-verify-wp29` are deleted and the qob Bazel server was shut down. No later package needs any of it.

## wp23
**WP23 verdict: FAIL.** Three Ref criteria miss under the default configuration. All CI criteria pass, and I fixed four real defects in WP23's files.

**CI (run locally)**
- `scripts/check.sh gd-daemon gd-sync gd-bazel-cli gd-bazelrc` stops at the workspace fmt step because of WP24b's `sync/model.rs` and `tests/sync/*`. Native clippy `--all-targets` also fails on WP24b's `tests/sync/real.rs:189`. So I ran the remaining steps myself on WP23's files and targets: rustfmt, clippy (native and wasm), and tests for gd-daemon, gd-sync, gd-bazel-cli and gd-bazelrc. All are clean and pass. After my fixes: lib 143/143, `--test index` 11/11 (1 ignored is the Ref harness), and the server, lanes and lifecycle tests pass.
- PASS: the `affected` tests (Query Sync cases, `BUILD.bazel` load edges, `.bazelrc` and lockfile diffs) and the T0 rules inside the "equal to one unsharded query" test.
- PASS with fake-bazel: `PKG_FAILED` without halving, halving down to one package, interrupted shard not duplicated, an edit during T1 survives, restart resumes, the 3 MiB / 65 MiB line policy, worktree seeding, P1 delta in `qob`, git reconciliation, and every method through the real server.

**Ref, re-measured** (fresh R1M-realistic workspace, Bazel 8.2.0, `streamed_proto`, load 7–18)
- PASS:
  - T0 walk 2.41 s.
  - Cold T1 in `qob` 52.4 s.
  - Equal to one unsharded query: 0 mismatches over 1 000 001 targets.
  - Main-server tax in `qob` −2 ms.
  - One BUILD edit in `qob` 0.22 s.
  - `.bzl` loaded by 100 packages 0.30 s.
  - Save of the 100 000-target package 1.84 s, under 0.05 MB of overlay, no compaction.
  - Delta while a terminal build holds the main lock 0.22 s.
  - Steady memory 186 MiB (130 MiB footprint).
  - Index on disk 315 MB.
- **FAIL:** warm T1 in `qob` takes 46.2–46.6 s against 35 s.
- **FAIL on `main`, which is the default lane per the product-owner decision:**
  - Main-server tax is +2 408 ms against 50 ms.
  - One BUILD edit takes 2.51 s against 1 s; the report doesn't show this one.
- **FAIL as written (U-43):** `git status` with the design's pathspecs takes 10.4–13.1 s, or 8.3 s with git's builtin fsmonitor. The engineer's replacement strategy passes at 0.21 s (`git diff` plus stat sweep) and 0.54 s (builtin fsmonitor).
- **Borderline:** peak memory during the warm T1 with the old index served is 513 MiB RSS against 512, though the physical footprint is 457 MiB.

**Bugs fixed** (in `index/{t1_delta,mod,changes,extrepo,t1_full,rpc}.rs` and `query/handlers.rs`)
1. **An edit was lost if it arrived while its package's delta query was running.** The later edit was dropped as a duplicate and the package recorded as current, so the index silently kept the older content, and Quick sync couldn't see it either. Such packages are now queried again when the running query ends, but only if their BUILD hash or a `.bzl`/`.bazelrc`/lockfile change moved meanwhile. A first version without that check made a T0 re-walk queue a redundant query, which an existing git-reconciliation test caught. New test `second_edit_while_the_first_delta_runs_is_queried_again` fails without the fix.
2. **`graph.edges` built the whole graph walk and every row on the first page.** Rows to already-visited nodes aren't covered by the 100 000-node cap, so memory was unbounded. The walk now advances page by page from the pinned cursor, as §4.9/S-20 specifies. Unit tests check it against the full walk and the cap.
3. **Paged replies ignored the reply limit and could fail as too large.** Examples: `target.search` with 200 long labels exceeds its 64 KiB, and `file.owners` can exceed its 16 KiB. They now return a smaller page with a cursor, and owners are trimmed to fit. Tests added.
4. Repository names from requests are now validated before they become a path under `external/` or a query pattern. Shard readers no longer hold up shutdown for 60 s after the indexer stops.

I logged the API notes in `docs/IFACE-CHANGES.md` and appended a verification section to `docs/reports/wp23-indexer.md`.

**Remaining issues**
- The warm-T1 miss and the `main`-lane tax and edit latency need the architect: the PO default of `main` breaks the tax and incremental budgets, and the U-43 target needs re-baselining.
- `main.rs` wiring is still missing, so the real daemon doesn't serve the index yet (integrator task). WP24b still needs to forward `sync.start` Quick/Reindex to `Indexer::sync_start`.
- Halving retries every unattributable failure down to single packages. If the error is systematic, such as a rejected flag, that can mean thousands of Bazel runs.
- External-repo indexing still has no real-Bazel test.
- The documented gaps remain: `in_scope` and `scope_only` aren't implemented, and packages aren't marked `STALE` while a source-file change waits.

I shut down all Bazel servers and deleted `/tmp/gd-v3-verify-wp23` and `target/verify-wp23`.

## wp24b
WP24b verification: **PASS, with two gaps** — the U-42 requeue criterion is still not shown, and the T2 model step has little memory headroom. I re-ran every criterion myself, fixed 10 defects in WP24b's own files, and after the fixes `scripts/check.sh gd-daemon` passes (fmt, clippy `-D warnings`, 147 unit tests, 21 sync tests).

**Criteria**
- **Parity, 3 Bazel versions × 2 fixtures (CI):** PASS, 6/6. 9.3.3 ws-multilang fails identically on both sides, because the recorded build itself fails.
- **Recorded v2.1 build through the engine thread (CI):** PASS. Staged builds, command policy and consent also pass.
- **Closure guard, OOM halving, kill -9 → Resume, model files both ways, `sync_flags` downgrade (CI):** all PASS.
- **R100k full scope ≤ 60 s, ≤ 512 MiB (CI + Ref):** PASS. Release: 6.6–10.6 s, footprint 416–445 MiB, RSS 467–490 MiB over 5 runs. Debug: 27.7 s, footprint 444 MiB. RSS is only about 25 MiB under the budget.
- **T3 on an analysed file ≤ 1.5 s (Ref, real Bazel 8.2.0):** PASS, 0.69–0.71 s.
- **20k scope ≤ 3 ms per closure target (Ref):** PASS with the engineer's caveat. Real Bazel: closure 20,026, warm 4.6 s = 0.23 ms per target, but the generated rules produce no info files, so parsing is not in that number. R1M daemon side: scope 19,410, closure 19,814, scope computation 1.44 s.
- **U-42, requeued shard ≤ 20 % of a fresh one (Ref):** FAIL / not shown. I did not re-run it.

**Bugs fixed**
1. `run.bep_poll` (`runs.rs`) could stall a test run's result polling forever:
   - A BEP line longer than one 16 MiB read (the `pattern` event at about 1M targets) left `next` unchanged on every poll; it is now skipped.
   - Diagnostics, and one result past the budget, could push a reply over the limit, so every retry got `TooLarge`. Pages now fit the request's reply limit, and one oversized result is sent without its parsed XML.
2. T3 `job.cancel` (and closing the root) never interrupted a running aspect build. New test: before the fix it took 21.7 s, now under 2 s.
3. `scope::compute` kept every label of a huge scope and joined them all into one string for the key. At R1M with `//...`, the labels alone cost 68 MiB (the joined string came on top of that); now 19 MiB. The key is the same; labels are filled in only when the sync actually starts.
4. `analysis.hint` rebuilt the scope bitset on every focus change (about 1.4 s at R1M); it is now cached per root and index generation.
5. Finished job logs could reach 64 × 8 MiB = 512 MiB; they are now capped at 32 MiB in total.
6. `build.stage` could hold unbounded patterns per session; now at most 8 open stages and 8 MiB per stage.
7. If the engine thread answered after the 400 ms submit timeout, the build ran although the client was told it had not started. The engine thread now cancels it; a microsecond window remains.
8. The BEP was only read when stderr had been quiet for 100 ms; it is now read every 100 ms regardless.
9. `sync.start` and `analysis.*` now check the root's `sync_flags` against the §8.4 argument policy.
10. Shard counters read from the resume record now use saturating arithmetic, so a corrupt record cannot overflow.

The Ref runs (T3 multilang, the 20k scope and R1M) ran with fixes 2–4 and 7–8 already in place. The R100k runs, the T3-cancel test and the final `check.sh` cover all ten.

**Remaining issues**
- The T2 model step holds every summary of the scope in memory, about 3 KiB per target. A scope above roughly 150k targets will exceed 512 MiB; that needs a change in gd-sync.
- `runconfigs.list` recomputes over all runnable targets on every new aspect generation, with no deadline check. I did not measure it at R1M.
- The engineer's open items still stand: `put_aspect` and `IndexAccess` from WP23, `runs_dir` and the `analysisOnOpen = off` parsing from WP22, wiring into `main.rs`, and WP21's compaction memory.

I appended a verification section to `/Users/sirius/repos/gleisdreieck/docs/reports/wp24b-sync.md`. New tests are in `crates/gd-daemon/src/{runs,sync/jobs,sync/scope}.rs` and `crates/gd-daemon/tests/sync/{t2,engine,perf}.rs`. Bazel servers are shut down, and `/tmp/gd-v3-wp24b`, the `/tmp` perf data and `target/verify-wp24b` are deleted.

## wp26
WP26 verdict: all five acceptance criteria PASS, re-measured on the M1 Max. I found 5 real defects in WP26's own files, fixed them and added a regression test for each.

**Check run:** `CARGO_FLAGS=--offline scripts/check.sh gleisdreieck` passed before my edits (424 tests, 9 `perf_` ignored, plus the memory tests). On the rerun after my fixes, `cargo fmt --check` and clippy `-D warnings` fail. The failures are in other engineers' unfinished files (`gd-bazel-cli`, `gd-bazelrc`, `gd-daemon`, `gd-sync`), not in the plugin. Run on the plugin alone: `cargo fmt -p gleisdreieck --check` is clean, clippy native and wasm32 report nothing in `plugin/`, and `cargo test -p gleisdreieck` passes 430 tests (424 + my 6).

| Criterion | Result | Evidence |
|---|---|---|
| Index lint extended to UI modules | PASS | lint test checks all 11 WP26 files; only fallback reads are allowed |
| Targets view, 5 M targets, ≤ 20 ms per expansion | PASS | release, 4 runs: p50 0.26–0.40 ms, worst 1.45–1.61 ms; fallback first render 86–91 ms, cached ~50 µs |
| Search: one RPC, ≤ 300 ms | PASS | search tests pass; previous search is cancelled; limit capped at 200 |
| Export from cache file within 2 s, silent daemon | PASS | 0 RPCs from the cache file; one RPC (≤ 500 ms) only when the file is missing |
| MCP JSON identical to v2.1 | PASS | 9 calls byte-identical in both modes; `bazel_query` stays within 3 s |

**Bugs fixed:**
1. **Gutter could hang the plugin** (`run/gutter.rs`). If the daemon closed the connection mid-call, the BUILD-file gutter's wait loop never ended, because empty reads spend no time budget. The host would then kill the plugin at its deadline. My test hung for over 60 s before the fix; it now stops after 3 empty reads.
2. **Replies mixed up after a reconnect** (`run/launch/remote.rs`). Request ids restart on every new connection, so a request left over from the old connection could take the new connection's reply with the same id, or cancel that request. Each request now records which connection it was sent on, and only cancels on its own connection.
3. **Test-run poll replies left in memory for good** (`run/launch.rs`). A poll still in flight when the 30 s after-exit window closed was never collected. Enough of these stop all reading from the daemon. Also, a rerun of the same config within that window let the old run read the new run's results file. Both are fixed.
4. **Targets view stuck on "Loading…"** (`ui/targets.rs`). If a page arrived late or came back busy while the background tick was idle, nothing restarted the tick. The view now starts it, and the tick refreshes the view.
5. **Line endings lost in test output** (`run/tests.rs`). Converting daemon test results back to JUnit XML turned CR LF into LF; carriage returns are now escaped.

**Still open:**
- **Reconnect fix has a gap:** it can't tell a resumed connection from the old one when the daemon's handshake reply is byte-identical. Closing that needs a connection counter in `daemon/client.rs` (WP25's file).
- **Export without a cache file:** nothing schedules the refresh, so every export makes one RPC of up to 500 ms until some tick writes the file.
- **Engineer's open items still pending:**
  - The integrator still needs to add the `bazel_rdeps` entry to `plugin.toml` and `manifest_lint.rs`, and lower the counts in `daemon/backend/tests.rs`.
  - Other packages' files still read the in-IDE index directly, so jump-to-build, the target actions and `run.prepare` don't work in daemon mode.
  - Fallback first render after an index change still takes about 90 ms; the fix belongs in gd-index.
- **Not verified:** no real daemon or IDE was run. Everything above was tested against scripted daemons only.

I appended a verification section to `/Users/sirius/repos/gleisdreieck/docs/reports/wp26-ui-over-rpc.md`. No Bazel was started, and `target/verify-wp26` is deleted.

## wp28
WP28 verification: 7 of 8 criteria PASS when I re-ran them on this machine (one is n/a). The plugin-connects-with-only-`ipc:` criterion FAILS with a default release build. The cause is in WP22/WP25 code, not WP28 files.

**Criteria:**
- **Tag gives tarballs + `SHA256SUMS`: PASS.** 4 triples built from the throwaway repo's `daemon-v0.1.0`/`daemon-v0.1.1` tags; `shasum -c` ok. Engines take about 30 s per triple (4 triples in 119 s with deps cached). After my time-zone fix, building the same tag under `TZ=America/New_York` gives an identical `SHA256SUMS`.
- **Launcher equals `launcher-v1`: PASS.** The committed `packaging/launcher-v1.sha256` matches a fresh build of the current tree for all 4 triples. The launcher rebuilds identically from another source and target directory, every tarball's launcher matches the asset, and a tampered asset is refused.
- **`--remap-path-prefix`: PASS.** The build-path grep passed for all 16 binaries.
- **`ensure` after install: PASS.** macOS: install.sh 98/103 ms, Homebrew 246/154 ms, cargo 587/308 ms. Linux in Docker: install.sh on arm64 and amd64 (glibc 2.31), and both cargo commands on arm64. Homebrew on Linux was not run (no environment here).
- **Launcher unchanged after `brew upgrade`, a second `cargo install`, and install.sh of a newer engine: PASS.** Same sha256 and same dev:inode:mtime in every case, on macOS and in the Linux containers (sha256 only there).
- **`install.sh --service`: launchd part PASS.** The agent runs with launchd as parent, launchd restarts it 30 s after `kill -9`, it stays down after `stop`, and uninstall removes it. I added a `systemd-analyze verify` run of the rendered unit on Debian bookworm, which passes.
- **Plugin connects with only `ipc:`: FAIL with a default build.** Not re-run on the IDE harness. The cause is in the code: the plugin sends build id `gleisdreieck-plugin-0.1.0` (`plugin/src/daemon/bootstrap.rs:307`), and `crates/gd-daemon/src/server/dispatch.rs:383-391` rejects any build id other than `0.1.0` under protocol 0.x. `--build-id` is only a stopgap.
- **Apple signing:** n/a (§16.6). **Docs start with the install-order rule:** PASS.
- **Checks:** `fmt`, `clippy -D warnings` and tests pass for gd-launcher (10 tests), and shellcheck is clean. The full `scripts/check.sh` fails at workspace `fmt` on files outside WP28 (`crates/gd-sync/src/affected.rs`, `crates/gd-bazelrc/src/options.rs`).

**Bugs fixed (in WP28 files only):**
1. `packaging/install.sh`: under `umask 002` (the Debian/Ubuntu default for user groups), `~/.local/bin` was created 0775. The launcher then refuses the engine and every `ensure` returns `engine_missing`; I reproduced this in Docker with the real launcher. The directory is now created under `umask 022`, and an existing group-writable one owned by the user is fixed with `chmod go-w`.
2. `packaging/install.sh`: the systemd `Environment=` line doubled `$`, but that line does not expand `$`, so a `$` in PATH became `$$`. It now has its own quoting.
3. `scripts/release-daemon.sh`: tarball mtimes depended on the builder's time zone, so releases were not reproducible across machines. Fixed with `TZ=UTC0`, and the e2e determinism check now builds its second copy in another time zone.
4. `packaging/install.sh`: downloads now also refuse redirects to non-HTTPS URLs.

`packaging/tests/run.sh` grew from 67 to 73 checks, all passing. Verification results are appended to `docs/reports/wp28-distribution.md`.

**Remaining issues:**
- The build-id mismatch above (WP22/WP25), the main blocker.
- `scripts/check.sh` does not run `packaging/tests/run.sh` (WP19).
- §3.1/§9.1 still say Homebrew uses lookup rule 1; the formula actually relies on rule 3 because `/opt/homebrew/bin` is group-writable (`drwxrwxr-x admin`).
- The engine needs glibc 2.30, not 2.17.
- Not tested: Homebrew on Linux, and systemd actually starting the service.
- The engineer's WP22 notes (`starting` right after `stop`, "first request was not hello") were not re-checked.

**Cleanup:** removed `/tmp/gd-v3-verify-wp28` (including zig and cargo-zigbuild), `target/verify-wp28`, the test tap and kegs, the launchd agent, `~/.cache/gleisdreieck`, and the Docker images this run pulled. No Bazel was used.

Files are in /Users/sirius/repos/gleisdreieck:
- packaging/install.sh
- packaging/tests/run.sh
- packaging/tests/e2e.sh
- scripts/release-daemon.sh
- docs/reports/wp28-distribution.md

## wp31
WP31 verdict: **FAIL**. The shipped `gleisdreieckd` never indexes. Even with the engineer's stand-in wired daemon, the CI e2e and the "zero late editor results" criterion both fail. I did not re-measure R1M.

**Acceptance criteria**
- **Checks:** PASS. `scripts/check.sh daemon-e2e` is OK (21 tests), clippy on the `gd-daemon` example is clean, and shellcheck on `e2e-daemon.sh` is clean.
- **Blocker:** confirmed. With `--engine stock`, the daemon answers `hello` but "the first full T1 did not complete within 60 s". `main.rs` wires only the query handlers, and nothing implements `IndexAccess` for the indexer.
- **CI e2e against the v2.1 goldens (wired engine):** FAIL.
  - ws-multilang: index, sync, diagnostics, model files, aspect files, run configs, build diagnostics and reopen all pass. But the index is never updated after sync: `analysed_targets` is 0, so T2 results are not stored.
  - ws-minimal: I reproduced both index defects (root-package targets missing; `srcs` that name rules become files instead of deps). Run configs also fail because `manual`/`no-ide` tests appear in the scope tier.
- **R100k Ref:** PASS. T1 took 14.6 s. T2 covered 98,489 targets in 33.1 s (budget 60 s), peak memory 250 MiB (budget 512). Search p50/p99 was 0.44/1.47 ms, lookups 0.04 ms, steady memory 150 MiB, idle CPU 0 %. During T2, 23 of 1,174 editor calls went over the 8 ms read budget (p99 10.8 ms), with no errors.
- **Zero late editor results during T2 on R100k:** FAIL. On the real nightly (scope `ads`, 25.5 s sync), 2 of 788 calls took 50 ms or more (67 and 71 ms). With the daemon idle it was 0 of 160.
- **§13.3 checklist:** I re-ran items 1, 2, 3, 6, 9 and 10; items 4, 5, 7 and 8 were not re-run.
  - Pass: 1 (host-mode caveat as reported), 3, 6, 10.
  - Item 2: the daemon detaches and connects in about 1.2 s, but the first completion or visuals call after adoption took 80–122 ms in all 3 runs.
  - Item 9: not met (above).
- **R1M:** not re-measured; the misses in the report are taken as given.

**Bugs fixed (WP31 files only)**
1. `tools/daemon-e2e/src/e2e.rs`: "index after sync" now fails instead of being skipped when no T2 results are stored, so the e2e can no longer go green without them.
2. `tools/daemon-e2e/src/golden.rs`: the `manual`/`no-ide` filter now matches v2.1's tag regex, which matches substrings (`manual-only` excludes a target too), not only exact tags. A test covers it.
3. `tools/daemon-e2e/runtime/checklist.mjs`, three fixes:
   - `--ws` is now resolved to its real path. A `/tmp/…` path made the sync check fail with `NeverSynced` and completion return 0 items.
   - The reopen "no re-index" check also passed when `built_at_ms` was 0 before and after. It now also requires that the daemon log shows no T1 work after the close.
   - The `pin` phase crashed without `--alt-launcher`; it now builds its own altered launcher.

   I re-ran it after the changes and the checks pass.

The verification is appended as §7 of `/Users/sirius/repos/gleisdreieck/docs/reports/wp31-integration.md`.

**Remaining issues**
- **Not WP31's to fix:** wiring `main.rs`; `IndexAccess` for the indexer; the root package and rule `srcs` in the index; `manual`/`no-ide` tests in run configs; the build-id mismatch between plugin and daemon.
- **Budgets:** slow editor calls during T2, the first-call stall after adoption, and the R1M memory and disk misses.
- **New observations:** after a daemon restart, `status` reports `built_at_ms` 0 and `disk_bytes` 0. The daemon logged "connection setup: Invalid argument (os error 22)" four times during a checklist run. `status --project` does not resolve a symlinked project path.
- **Process:** the stand-in daemon sits in `crates/gd-daemon/examples`, which belongs to WP22, not WP31.

I shut down all daemons and Bazel servers and deleted `/tmp/gd-v3-verify-wp31` and `target/verify-wp31`.