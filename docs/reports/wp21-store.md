# WP21 — store `gd-store` and `gd_index::query::rank`: acceptance (2026-12-07)

DESIGN-v3-daemon §12.1 WP21. Per §16.6, "CI" criteria run locally, and Ref criteria run on this machine (macOS
aarch64, 10 cores, 64 GiB, SSD). Toolchain 1.100.0 (`scripts/env.sh`).

The machine was shared with other engineers during every run. Load averages were 5–23 on 10 cores, as recorded with
each run. So timings, and parallel search above all, are pessimistic.

## Criteria of kind CI

| Criterion | Test | Result |
|---|---|---|
| Oracle: 200 random workspaces (≤ 20 000 targets each). Every query agrees with `TargetIndex`: `get`, `targets_for_file`, `executables_for_file`, `package`, **ordered** search top-50 and the next page. Checked on the base, after random overlay deltas, after reopen and replay, after compaction, and after deltas on the compacted base | `tests::oracle::oracle_200_workspaces` | pass. It is not vacuous: 856 k non-empty owner answers, 82 k executables found via dependents, 19 k non-empty searches, 7 k second pages (asserted > 100 each). Deltas cover `Replace`, large `Replace` diffed into patches (threshold 8 in the test), explicit `Patch`, `Delete` and new packages. Extra runs passed: seeds 201–1200 and 1201–2000 (release); the first exposed two bugs, both fixed (below) |
| The same for the parallel search path (≥ 50 000 targets; shortest-label-first slices, shared/seeded bound, label-tie pruning) | `tests::oracle::oracle_parallel_search` | pass, with natural names and with every label padded to equal length (all ties decided by bytes). It asserts that ≥ 5 queries take the pruned path. 24 extra workspaces pass (`GD_STORE_PAR_SEEDS=12`) |
| `TargetIndex` goldens byte-identical | `gd-index query::rank::tests::target_index_search_is_unchanged`; all `gd-index` tests; plugin `cargo test -p gleisdreieck search` | the new `TargetIndex::search` equals the verbatim v2.1 body on 60 random indexes × 14 queries (Unicode, `@@//`, unfinished indexes); 27/27 gd-index tests and the 3 plugin search tests pass |
| Failpoints crash at every step of commit, overlay rewrite and compaction; reopen succeeds | `tests::crash::crash_at_every_step_of_a_base_commit`, `…_of_compaction_and_appends` | `FailPoint("*")` is armed at hit 0..n of each operation: base build + commit with overlay rewrite (≥ 10 steps), compaction, overlay append, aspect batch, and aspect batch with segment compaction. After every crash, the reopen shows the old or the new state (fingerprint: every summary + edges + counts), and redoing the operation gives the new state. `failpoint_coverage` asserts all 19 failpoints are reachable |
| An edit applied during a full base build survives the commit | `tests::crash::edits_during_a_full_build_survive_the_commit` | An edit newer than its shard survives. An older edit never hides fresher base data. A new package the build never saw survives. `needs_compaction()` is false while a builder is open. A held old snapshot still reads its retired base, and the base directory goes away when the snapshot drops |
| A resumed build after a crash equals an uninterrupted one | `tests::crash::a_resumed_build_equals_an_uninterrupted_one` | three crash variants (plain kill, crash inside `shard_done` after the spill, crash while spilling a run); partial junk records of the interrupted attempt are spilled before the crash; re-run with the same and with a new attempt number → identical fingerprint |
| Format test round-trips every `EdgeKind` at the maximum id | `base::tests::edge_words_round_trip_every_kind_at_max_id`, `tests::crash::every_edge_kind_round_trips` | the 3-bit kind and the 29-bit id are both preserved at `2^29 − 1`. A store with all 5 kinds to targets and to ext labels reads back every edge and every masked reverse edge |
| `rdeps` of an ext label work | `tests::api::base_reads`, `every_edge_kind_round_trips`, `external_repo_bases` | `@@maven//:guava` reverse edges via `node_id`, and the same with the repository indexed as its own base |

Other tests: `tests::api::*` (base reads, overlay + reopen + compaction, 200-target patch, aspect records with segment
compaction, stale/meta, external repository bases), `torn_overlay_tail_and_format_mismatch`, codec, cache and extsort
units. `cargo test -p gd-store -p gd-index`: 27 + 27 passed (≈ 60 s; the oracle is ≈ 35 s of it).
`cargo clippy -p gd-store -p gd-index --all-targets -D warnings`, and wasm clippy of `gd-index`, are both clean.
`cargo fmt -p gd-store -p gd-index --check` is clean.
`scripts/check.sh gd-store gd-index` stops at the workspace-wide `cargo fmt --all --check`, on files of other packages:
`crates/gd-daemon/tests/server.rs` and `tools/fake-bazel/src/{bep,run}.rs`.

## Ref measurements

Input: `cargo run -p xtask -- gen-scale --targets N --profile realistic --emit query-ndjson`, generated in 39 s for R1M
and 66 s for R5M:

| Scale | Targets | Packages | Files | NDJSON size | Largest package |
|---|---|---|---|---|---|
| R1M | 1 000 001 | 50 001 | 3.7 M | 1.3 GB | 100 000 targets |
| R5M | 5 000 001 | 250 001 | — | 6.8 GB | 100 000 targets |

Command (release; 3× assertions per v2.1 §6.1):

```
GD_STORE_NDJSON=<out>/query GD_STORE_INDEX=<dir> GD_STORE_SCALE=R1M|R5M GD_STORE_RESULTS=<tsv> \
  CARGO_PROFILE_RELEASE_STRIP=false cargo test --release -p gd-store -- --ignored --nocapture --exact tests::perf::perf_ref
```

`perf_ref` runs three child processes, so each one's memory is its own:

1. The first build, into an empty store.
2. A fresh process opens that index and serves it: a reader thread searches it every 50 ms while a full rebuild runs.
   The design's "with an old snapshot served" is measured here.
3. Queries, a patch, compaction and closure.

The NDJSON is parsed by a streaming pipeline inside the measured process, as the daemon's indexer will do: 8 parse
threads, small bounded queues, records → `TargetRecord::from_query` → `add_package`, and `shard_done` every 3 000
packages.

**Memory metric.** "RSS" below is the macOS **physical footprint** (`footprint -p`), which is the number the OS
charges. `ps` RSS additionally counts freed pages that the allocator has marked reusable (`MADV_FREE`); those numbers
are shown in parentheses.

A counting allocator (`crates/gd-store/tests/alloc_peak.rs`) measures the live heap of an R1M build at a peak of
**150 MiB**.

| Metric (final run) | R1M | Budget | R5M | Budget |
|---|---|---|---|---|
| Build, old snapshot open and queried | **9.3 s** (feed + sort 1.5 s, merge + write 7.8 s) | 20 s | **56.5 s** (11.7 + 44.8 s) | 120 s |
| Build into an empty store | 9.2 s | — | 64.5 s | — |
| Peak footprint of that build (ps RSS) | **400 MiB** (604) | 512 MiB | **1 117 MiB** (1 312) | 1.5 GiB |
| Index on disk (T1, no aspect records) | **314 MB** | 400 MB | **1 576 MB** | 2 GB |
| Open (MANIFEST + resident arrays) | **57 ms** | 1 s | **265 ms** | 3 s |
| Steady footprint (index open, block cache warm) | **150 MiB** (152) | 256 MiB | **561 MiB** (562; 192 MiB cache) | 768 MiB |
| Search p50 / p99: 1 200 queries, 1–12 bytes, 50 hits | **1.1 / 4.4 ms** | 5 / 10 ms | **5.2 / 26.1 ms** | 15 / 30 ms |
| `file.owners` p99, block cache cleared before each / warm | **0.038 / 0.009 ms** | 5 / 1 ms | 0.059 / 0.021 ms | same |
| `label.resolve` + `package.lookup` p99, cold | **0.005 ms** | 5 ms | 0.005 ms | same |
| `tree.children` page p99, incl. the 100 k-target package's first page | **0.21 ms** | 5 ms | 0.19 ms | 5 ms |
| `label.complete` (`//core/`, 100 items) | 0.11 ms | 5 ms | 0.005 ms (no such path at R5M) | 5 ms |
| `Patch` of the 100 000-target package (10 changed, 1 removed): time / overlay growth | **109 ms / 1 KB** | 200 ms / 2 MB | 100 ms / 1 KB | — |
| Compaction (full rewrite of base + overlay) | 9.4 s | — | **51.4 s** | report; partition if > 60 s |
| `closure_size` from 20 roots | 11 ms (44 733 nodes) | — | 54 ms (195 733 nodes) | — |

Search p99 by query length:

| Scale | 1 B | 2 B | 3 B | 4 B | 5 B | 6 B | 7 B | 8 B | 9 B | 10 B | 11 B | 12 B |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| R1M (ms) | 3.2 | 2.8 | 5.8 | 4.4 | 4.0 | 4.4 | 4.4 | 4.4 | 2.3 | 4.2 | 1.7 | 1.6 |
| R5M (ms) | 38.3 | 14.2 | 22.3 | 26.1 | 21.2 | 26.8 | 30.0 | 47.9 | 20.4 | 19.1 | 16.7 | 10.8 |

The R5M run had a load average of 23 when it started. Earlier R1M runs under load averages of 10–20 measured p99 at
7.5–12.8 ms.

**Compaction at R5M takes 51 s, under 60 s.** By the §5.6.4 rule, package-range partitioning is not triggered.

The raw TSV rows (the `daemon-e2e bench` results format) were written to `GD_STORE_RESULTS` and can be re-created
with the command above.

## How search meets the budget

These are WP21's implementation choices; ranking is unchanged and equals v2.1.

- **Lowercased arena and `memchr::memmem`.** A lowercased copy of `names.arena` is kept, but only when names contain
  uppercase. That costs 18 MB at R1M and 93 MB at R5M, and both scales stay within the steady budget. Substring scans
  use `memchr::memmem` on it. The rarest-byte `memchr2` anchor was 3–5× slower on frequent letters.
- **Dense queries.** A query counts as dense when a 1 MiB sample says it occurs in more than 4 % of the names. Such
  queries visit packages shortest-possible-label first (path length + shortest name, cached per base):
  - The first 512 packages run on the calling thread, and their k-th best key and label seed every worker.
  - Workers also share an atomic bound.
  - A package whose shortest label cannot beat the bound is checked only for name prefixes (or exact names), or
    skipped. Ties on length are broken by comparing the package prefix with the worst label.
  - The page is still exact, but `total` is then `None`.
- **Selective queries** keep the plain chunk scan, with exact totals.
- **1–2-byte queries** use a per-base first-two-bytes count table. When the names starting with the query fill the
  page, only the prefix pass runs (S-19).

## Bugs the extended oracle runs found (fixed)

1. A `Replace` that was turned into a patch was diffed against the snapshot from before the batch. Earlier entries of
   the same `apply` batch were therefore ignored. Entries are now converted against the in-batch overlay.
2. An overlay package without targets shares its `id_base` with the next package. Removing it deleted that package's
   `by_id` entry. Removal now checks `Arc::ptr_eq`.
3. Search pruning bounded label-only candidates by `plen + max(qlen, shortest name)`. Their names need not contain the
   query, so the bound is now `plen + shortest`.

## Deviations from the design text

- **Search thread pool.** Search uses scoped threads per query (`cores − 2` workers pulling 4 × chunks or 512-package
  slices), not a persistent pool. Spawning costs about 0.1–0.2 ms per query.
- **Edge join.** The edge sort-merge join is single-threaded, not partitioned by `hash(dst_pkg)`. The build budgets
  are met anyway.
- **Resident package and directory data.** `pkgs.seg` and `dirs.seg` paths are stored plainly and kept fully resident:
  6 MB at R1M and 35 MB at R5M, within the §5.8 rows. `attrs.idx` is paged.
- **Extra base files.** These were added: `kinds.seg`, `rhash.seg` (record hashes for patches), `files.bidx`,
  `files.ids`, `deps.off`, `rdeps.off` and `base.json`.
- **macOS memory metric.** The physical footprint is reported as "RSS", with `ps` RSS alongside. Retention by the
  allocator was halved first: run buffers and merge buffers are now recycled instead of re-grown.
- The API semantics and additions are listed in `docs/IFACE-CHANGES.md` under "WP21".

## Independent verification (2026-12-07)

Re-run by the WP21 verifier on the same machine (load average 5–14 from other engineers).

- `scripts/check.sh gd-store gd-index`: policy greps, workspace fmt, clippy native + wasm and all tests pass (a later
  re-run stopped at workspace fmt on other packages' files, `gd-bazel-cli/src/{flags,startup}.rs`; the remaining
  steps pass when run directly). `cargo test -p gd-store -p gd-index`: 34 + 27 pass. `perf_r100k` passes.
- `perf_ref` re-measured over freshly generated realistic NDJSON:

| Metric | R1M | R5M (clean run) |
|---|---|---|
| Build, old snapshot served | 9.2 s | 53.6 s |
| Peak footprint (ps RSS) | 410 MiB (612) | 1 062 MiB (1 266) |
| Open | 57 ms | 257 ms |
| Steady footprint | 150 MiB | 561 MiB |
| Search p50 / p99 | 1.1 / 4.4 ms | 4.8 / 24.6 ms |
| Owners cold p99 | 0.04 ms | 0.07 ms |
| `Patch` of the 100 k package | 108 ms, +1 KB | 140 ms, +1 KB |
| Index size | 314 MB | 1 576 MB |
| Compaction | 10.1 s | 51.8 s |

  An earlier R5M run, taken while the verifier's own debug builds ran in parallel, measured search p99 61 ms (MISS)
  and compaction 58.8 s: the R5M p99 and the 60 s partitioning threshold both have little headroom under load.
  The R1M peak is within 512 MiB as physical footprint only; `ps` RSS (612 MiB) exceeds it.

Defects fixed by the verifier (regression tests in `src/tests/review.rs`, `extsort::tests::merges_many_runs_in_passes`):

1. Search: `TopK` reserved `offset + limit` slots from the client's cursor: `k + 1` overflowed (panic) for a cursor
   near `usize::MAX`, and a cursor like `1000000000000` aborted the process on allocation. Capacity is now bounded.
2. Tree: `m:<pkg>#<cursor>` with a huge cursor overflowed `from + TREE_PAGE`; `complete` overflowed `limit + n` for
   `limit = usize::MAX`. Saturating now.
3. Overlay: a failed append (ENOSPC, EIO) left a partial frame; every later append was then lost at the next replay.
   The log is truncated back on error. A checksummed frame that does not decode is now cut off at open as well.
   The same rollback applies to aspect segment appends (the offsets of later records would have been shifted).
4. Overlay log growth: repeated saves of one package keep every superseded record in the log, which is replayed
   in full at open, but none of the compaction thresholds saw it. Log bytes above `overlay_hard_bytes` now count as
   compaction pressure.
5. `compact` while a `BaseBuilder` is open is now a no-op. Before, it would fold edits into a base that the
   build's commit then replaces, which loses them (S-5).
6. External sort: every `shard_done` spills a run, and the final merge opened all runs at once, with 256 KiB
   buffers each. Hundreds of shards (small or halved shards) would hit the default macOS limit of 256
   descriptors (launchd services get 256) and use a lot of memory. Runs are now merged in passes of at most 64.
