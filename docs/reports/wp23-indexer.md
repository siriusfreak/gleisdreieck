# WP23 — Indexer T0/T1: acceptance report (2026-12-07)

Machine (the reference machine, §16.6-2): Apple M1 Max, 10 cores, 64 GiB, APFS SSD, macOS; shared with other
packages' builds and Bazel benchmarks (load average 7–21 during the Ref runs, so wall times carry noise). Real Bazel =
bazelisk (`/opt/homebrew/bin/bazel`) with `.bazelversion` 8.2.0 and a private `--output_user_root`; `qob` under the
state directory. Workspace: `cargo run --release -p xtask -- gen-scale --targets 1000000 --profile realistic
--huge-package 100000 --emit workspace` (50 004 packages, 1 502 `.bzl`, 3 826 089 files, 1 000 001 rule targets).

## What was built

- `crates/gd-daemon/src/index/**` — the indexer thread (store writer) and its jobs on the WP22b lanes:
  `t0_walk` (parallel walk, `.bazelignore`, `REPO.bazel ignore_directories` globs, `--deleted_packages` of the
  `.bazelrc` chain, nested repository markers, `bazel-*`/`.git`/`.bazelbsp`/state dirs skipped, symlinks not
  followed, EPERM reported; persisted `T0State` with what each package was indexed with), `scan` (total Starlark
  scanner: loads, hint targets, string literals), `records` (streamed JSON or `streamed_proto` → per-package
  records, 64 MiB line policy, stderr attribution), `t1_full` (authoritative package list, shards of ≤ 3 000 packages
  in recency/path order as P2 `T1Shard` jobs streaming into `BaseBuilder` with `(shard, attempt)` tags and
  backpressure, `jobs/t1.json` resume, exit 3 → `PKG_FAILED` without halving, unattributable errors → halving, 33/37 →
  one retry, U-34 split detection → re-query, rule-less packages indexed locally), `t1_delta` (100 ms lazy
  coalescer, ≤ 500-package P1 deltas with `query_seq`, `Replace`/`Patch`/`Delete`, compaction trigger), `changes`
  (`files.changed` debounces 2 s / 10 s, 10 s settle for wide `.bzl` closures and > 5 000-target packages,
  `affected_packages` on the pre-change graph, `Full` = mark stale + priority re-query + background rebuild,
  reconciliation via git or stat sweep, startup diff by content), `extrepo` (implicit indexing of fetched
  repositories, `index.repo`, lockfile invalidation), `seed` (worktree seeding), `rpc` (`files.changed`,
  `index.repo`, `sync.start` T1 modes, server extension, wiring).
- `crates/gd-daemon/src/query/handlers.rs` — bodies of all 15 read methods (with lazy-fill touches).
- `crates/gd-sync/src/affected.rs` — the §5.5.2 rules + `changed_repos` (lockfile diff).
- `crates/gd-bazelrc/src/options.rs` — `Options` bodies. `crates/gd-bazel-cli/src/index_query.rs` — T1 builders.
- Tests: `crates/gd-daemon/tests/index/{main,support,perf}.rs`, `src/index/tests.rs` and per-module unit tests.

## CI criteria (run locally, §16.6-2)

Commands: `cargo test -p gd-sync -p gd-bazelrc -p gd-bazel-cli` (all pass), `cargo test -p gd-daemon --lib --test
index` (138 + 10 pass, 1 ignored = the Ref harness), clippy native (4 crates, all targets) and wasm32-wasip2 (gd-sync,
gd-bazel-cli, gd-bazelrc) with `-D warnings`: clean; rustfmt clean for every file of this package. `scripts/check.sh
gd-daemon gd-sync gd-bazel-cli gd-bazelrc` stops at the workspace-wide `cargo fmt --check` on WP24b's files
(`crates/gd-daemon/src/sync/model.rs`, `tests/sync/*`), so its remaining steps were run directly (above).

| Criterion | Test | Result |
|---|---|---|
| `affected` mirrors Query Sync's `AffectedPackagesCalculatorTest` + `BUILD.bazel` load edges, `.bazelrc` option diffs, lockfile repo diffs | `gd-sync` `affected::tests::{qs_*, build_bazel_load_edges_and_shadowed_build, bazelrc_option_diffs, lockfile_repo_diffs, too_many_packages_is_relative, root_module_files_are_full, …}` (17) | PASS |
| T0 honours `.bazelignore`, `--deleted_packages`, nested repository markers (also `REPO.bazel` globs), in the "equal to one unsharded `//...` query" test | `index::tests::t0_walk_rules`; `tests/index full_t1_equals_one_unsharded_query_and_t0_rules` (gen-scale 3 000 targets, 20-package shards, compared label/kind/srcs/deps with one unsharded fake-bazel query) | PASS |
| Broken package flagged `PKG_FAILED` without halving | same test: `failed_packages == broken.txt`, one query per planned shard, exit 3 seen | PASS |
| Errors naming no package halve the shard | `unattributable_errors_halve_down_to_single_packages` (20 → … → 1, the package flagged, the rest indexed exactly) | PASS |
| Interrupted shard's records not duplicated; edit during a full T1 survives | `interrupted_shard_not_duplicated_and_edit_during_full_t1_survives` (a P1 delta preempts a paced P2 shard after 500 ms; exact equality afterwards; the delta's extra target survives the base commit; `IndexChanged{[pkg]}`) | PASS |
| Restart mid-T1 resumes from `build-<g>` | `restart_mid_t1_resumes_from_the_build_directory` (stop after ≥ 3 shards; one `build-*` dir kept; after restart only the remaining shards run, the package list is not re-run; result equals the unsharded query) | PASS |
| 3 MiB line parsed, 65 MiB marks `too_large` | `records::tests::line_policy_3_and_65_mib`; `huge_query_lines_3_mib_parsed_65_mib_too_large` (fake-bazel `huge_records`) | PASS |
| Worktree seeding copies and deltas | `worktree_seeding_copies_the_index_and_applies_the_delta` (no package list/shards after seeding, exactly one delta query for the one changed BUILD, bases hard-linked, index equal) | PASS |
| `qob` options never on main | `gd_bazel_cli::index_query::tests::qob_options_never_with_the_main_output_base` | PASS |
| Also | lazy fill + coalescing + deletion (`lazy_fill_and_deltas_…`), P1 delta in `qob` while fake main lock held (`p1_delta_completes_in_qob_…`), git reconciliation (`reconciliation_via_git_finds_unreported_edits`), every read method + `files.changed` + `IndexChanged` through the real server/client (`rpc_read_methods_and_index_events_through_the_server`) | PASS |

## Ref criteria (real Bazel 8.2.0, R1M-realistic; `tests/index/perf.rs`, `--profile daemon`)

Run: `GD_PERF_WS=<gen>/workspace GD_PERF_STATE=<dir> GD_LOG_STDERR=1 cargo test --profile daemon -p gd-daemon --test
index perf_r1m_real_bazel -- --ignored --nocapture` (steps via `GD_PERF_STEPS`). Lane `qob` (opt-in), format
`streamed_proto` unless noted.

| Metric | Budget | Measured | Status |
|---|---|---|---|
| T0 walk (50 004 packages, 3.9 M entries) | ≤ 3 s | 2.34 s (median of 3; 2.6–3.4 s inside the daemon under load) | PASS |
| Full T1 in `qob`, cold (first `qob` start excluded, 1.0–1.2 s) | ≤ 70 s | 55.8 s, 56.5 s | PASS |
| Full T1 in `qob`, warm | ≤ 35 s | 46.9 s, 48.0 s, 49.1 s | **MISS** (breakdown below) |
| Result equals one unsharded `kind(rule, //...)` (labels, kinds, srcs, deps) | equal | 1 000 001 records, 0 missing, 0 differing | PASS |
| Main-server tax after a full T1, `qob` | ≤ 50 ms | +2 ms (68 → 70 ms) | PASS |
| Main-server tax after a full T1, default lane `main` (PO §16.6-4) | ≤ 50 ms | +2 461 ms (67 → 2 528 ms); T1 on main 79.2 s | MISS (known; why `qob` exists) |
| One BUILD edit → `IndexChanged{[pkg]}` after the 2 s debounce, main lock free (U-45) | ≤ 1 s | median 0.19 s, worst 0.26 s (5 edits) | PASS |
| `.bzl` loaded by 100 packages | ≤ 3 s | 0.30 s (`tools/bzl/l0/f107.bzl`, 100 packages, one batch) | PASS |
| Save of the 100 000-target package | ≤ 5 s, ≤ 2 MB overlay, no full compaction | 1.86 s after debounce + 10 s settle (13.9 s from the save); overlay growth < 0.05 MB (`Patch`); no new base | PASS |
| P1 delta while a terminal `bazel build` holds the main lock (`qob`) | completes | 0.38 s; the terminal build was still running | PASS |
| Reconciliation with git on a 3.83 M-file checkout (U-43) | ≤ 3 s | 0.54 s (builtin fsmonitor: `git status` without pathspecs) / 0.22 s (no fsmonitor: `git diff` + stat sweep of 51 506 files) | PASS (strategy changed, below) |
| RSS peak, full T1 with the old generation served | ≤ 512 MiB | 498 MiB RSS / 442 MiB footprint (cold, T0 hint base: 611 RSS / 462 footprint) | PASS |
| RSS steady (index open after restart, cache warmed) | ≤ 256 MiB | 162 MiB RSS / 104 MiB footprint; ready (T0 walk + reconciliation) 3.2 s | PASS |
| Index on disk | ≤ 400 MB | 315 MB | PASS |

**Warm T1 breakdown** (daemon log, three runs alike): authoritative package list `//... --output=package` 13.5 s
(with `--nokeep_state_after_build` it loads all 50 000 packages, and every shard loads its packages again), 17 shards
26.5 s of Bazel (1.3–1.5 s each, the 100 000-target one 3.0 s; parsing overlaps), store commit 7.7 s. Bazel alone is
40 s, so 35 s is out of reach with the §5.4.2 flow on this machine. Options for the architect: reuse the last
authoritative list when T0's package set is unchanged (−13.5 s), or run the package list in `qob` without
`--nokeep_state_after_build` so the shards hit the loaded packages (trades the S-1 heap goal), or re-baseline to
≈ 50 s. The cold number already includes the same list.

**Memory fixes found by the Ref run**: hint targets are collected only when there is no base yet (1 M strings at
R1M were otherwise held until the next walk), and shard bodies apply backpressure (≤ 8 MiB of parsed records pending
for the builder). Before: 748–772 MiB RSS peak; after: 498 MiB.

## Unverified assumptions settled

- **U-34** (`--order_output=no` output grouped per package): true for 8.2.0 `streamed_proto` at R1M — no package
  appeared in two groups (the split-group re-query never ran). The indexer still detects and repairs splits.
- **U-43** (pathspecs make `git status` fast): **false** here. With the §5.5.1 pathspecs `git status` took 11–15 s on
  3.83 M files (plain `git status`: 32 s), also with builtin fsmonitor + untracked cache (≈ 10 s: magic pathspecs
  bypass the untracked cache), while `git status` without pathspecs under builtin fsmonitor takes 0.33 s. The daemon
  therefore uses: `git rev-parse HEAD`; `git diff --name-only <recorded> HEAD -- <pathspecs>` when HEAD moved (tree
  diff, 17 ms); for the working tree `git status` **without** pathspecs (filtered in the daemon) when `core.fsmonitor
  = true`, else a stat sweep of the known BUILD/`.bzl` files plus a background T0 re-walk for new packages.
- **U-45**: a one-package delta in `qob` after one BUILD edit: 0.19 s median.

## Deviations from the design text

1. T0 parses with a dedicated scanner (`index/scan.rs`), not `gd-starlark-syntax`: gd-daemon does not depend on it and
   adding it would change `Cargo.lock` (integrator-owned).
2. Startup reconciliation compares the fresh T0 walk with the persisted T0 state by content hash (exact, catches
   uncommitted edits); git is used for HEAD and for (b)/(c)/(d) as described above. Worktree seeding uses the same
   content diff instead of `git diff C..HEAD`.
3. `TooManyPackages` needs > 20 % **and** > 100 packages (`TOO_MANY_MIN`), so tiny repositories never re-index for one
   edit.
4. Bazel's package list omits rule-less and broken packages: broken ones (named by the list's errors or known to T0)
   are queried and flagged; rule-less ones are indexed as empty without a query (`LOCAL_SHARD`).
5. `PKG_FAILED` keeps the previous records rebuilt from the snapshot's read API; `importpath` and the generator are
   lost until the next good query (the store exposes no record accessor).
6. Source-file creations/deletions re-query the owning package after 10 s; the package is not flagged `STALE` in the
   store meanwhile (that needs a `Replace` with reconstructed records; not worth it for 10 s).
7. Read handlers: `file.owners.in_scope` = false and `tree.children.scope_only` ignored (no per-root `ScopeBits` yet);
   `target.info.generator` = None; `graph.edges` computes the whole BFS (≤ 100 000 visited) on the first page.
8. `sync.start` is registered for the T1 modes only (WP24b takes the method over and forwards `Quick`/`Reindex`).

## Open issues

- Full T1 warm misses 35 s (above). Main-lane tax 2.46 s is inherent to `queryServer = main` (PO decision: `qob`
  opt-in).
- Wiring into `main.rs` (integrator; lines in `docs/IFACE-CHANGES.md`, WP23 entry).
- External repositories: implicit indexing needs `bazel info output_base` (asked once) and the `@<canonical>.marker`
  convention; covered by unit logic but not by a real-Bazel test. `index.repo` with an apparent name resolves the
  canonical name from the package list.
- Not measured here: Bazel 7.5/9.3 (WP22b did U-32), R5M.

## Independent verification (2026-12-07)

Re-run by the WP23 verifier on the same machine (load 7–18), fresh R1M-realistic workspace (`gen-scale --targets
1000000 --profile realistic --huge-package 100000`, 50 004 packages, 3 826 089 files), Bazel 8.2.0, private
`--output_user_root`; harness `tests/index/perf.rs` (`--profile daemon`), `streamed_proto`.

| Metric | Budget | Verifier | Result |
|---|---|---|---|
| T0 walk | ≤ 3 s | 2.41 s (median of 3) | PASS |
| Full T1 `qob`, cold | ≤ 70 s | 52.4 s | PASS |
| Full T1 `qob`, warm | ≤ 35 s | 46.2 s, 46.6 s | **MISS** |
| Equal to one unsharded `kind(rule, //...)` | 0 | 0 mismatches / 1 000 001 | PASS |
| Main-server tax, `qob` | ≤ 50 ms | −2 ms (70 → 68 ms) | PASS |
| Main-server tax, `main` (the default lane, PO §16.6-4) | ≤ 50 ms | +2 408 ms (68 → 2 477 ms); T1 on main 77.7 s | **MISS** |
| One BUILD edit → `IndexChanged`, `qob` | ≤ 1 s | 0.22 s median, 0.31 s worst | PASS |
| One BUILD edit → `IndexChanged`, `main` (default) | ≤ 1 s | 2.51 s median, 2.60 s worst (every main command pays the tax) | **MISS** |
| `.bzl` loaded by 100 packages | ≤ 3 s | 0.30 s | PASS |
| Save of the 100 000-target package | ≤ 5 s, ≤ 2 MB, no compaction | 1.84 s after debounce + settle; overlay < 0.05 MB; none | PASS |
| P1 delta while a terminal build holds the main lock | completes | 0.22 s | PASS |
| `git status` **with** the §5.5.1 pathspecs (U-43 as written) | ≤ 3 s | 10.4–13.1 s (fsmonitor off), 8.3 s (builtin fsmonitor) | **MISS** (U-43 false, confirmed) |
| Reconciliation as implemented | ≤ 3 s | 0.21 s (`git diff` + stat sweep), 0.54 s (builtin fsmonitor `git status`), 0.16 s (no git) | PASS |
| RSS steady (fresh process, restart) | ≤ 256 MiB | 186 MiB RSS / 130 MiB footprint | PASS |
| RSS peak, warm full T1 with the old generation served (fresh process) | ≤ 512 MiB | 513 MiB RSS / 457 MiB footprint | borderline (RSS +0.9 MiB) |
| Index on disk | ≤ 400 MB | 315 MB | PASS |

Defects found and fixed by the verifier (tests added):
1. A BUILD/`.bzl` change that arrived while the delta of the same package was already running was dropped by the
   in-flight de-duplication (`queue_delta`), and `mark_indexed` then recorded the new hash, so the index kept the
   older content silently (also invisible to `sync.start{Quick}`). Now such packages are re-queried when the running
   query ends, if their BUILD hash or the load epoch (`.bzl`/`.bazelrc`/lockfile change) moved since submission.
   Test `second_edit_while_the_first_delta_runs_is_queried_again` (fails without the fix).
2. `graph.edges` ran the whole BFS on the first page and kept every row (edges to already visited nodes are not
   capped by the 100 000-visit cap: millions of rows/hundreds of MB on a hub at depth 3). Now the frontier lives in
   the pinned cursor and each page expands only what it emits (S-20). Unit tests compare the lazy pages with the
   eager BFS and check the cap.
3. Paged read replies ignored the reply limit (`target.search` 200 hits with long labels exceed its 64 KiB; any
   page with a small client `x`) and failed with `TooLarge`; they now return a smaller page with a cursor;
   `file.owners` (16 KiB editor reply) trims trailing executables/owners to fit.
4. Repository names from request labels reached `<output_base>/external/<name>` and query patterns unvalidated
   (`is_repo_name`); shard readers waiting on backpressure could hold the lanes' shutdown for 60 s after the indexer
   thread stopped (`PENDING_STOPPED`).
