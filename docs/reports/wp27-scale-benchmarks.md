# WP27 — scale generator and benchmarks: acceptance and Ref measurements (2026-12-07)

Machine (the reference machine per §16.6-2): Apple M1 Max, 10 cores, 64 GiB RAM, APFS SSD, macOS (Darwin 27.2),
Bazel via bazelisk (`/opt/homebrew/bin/bazel`), benchmark servers under their own `--output_user_root`.
Raw script reports: [`perf-daemon-R100k.md`](perf-daemon-R100k.md) (CI run incl. `--shape-check --bazel`),
[`perf-daemon-R1M.md`](perf-daemon-R1M.md) (Ref, `--bazel`), [`perf-daemon-R5M.md`](perf-daemon-R5M.md) (Ref, generator).

## 1. Acceptance (kind CI, run locally per §16.6-2)

| Criterion | Command | Result |
|---|---|---|
| Generator deterministic (same seed → same bytes) | `cargo test -p xtask gen_scale` (`same_seed_same_bytes_independent_of_threads`: two `--emit all` trees, 1 vs 6 writer threads, byte-compared; seed 2 differs) | pass |
| `--emit query-ndjson` matches real `bazel query --output=streamed_jsonproto` on a generated 1 000-target workspace, Bazel 7.5.0, 8.2.0, 9.3.3 (structural diff) | `scripts/perf-daemon.sh --shape-check` (live) and `matches_recorded_bazel_query_output` (offline digests) | 983/983 records match for every version: 0 missing, 0 extra, 0 shape diffs, **0 value diffs**; 52 distinct record shapes; the files are **byte-identical** to Bazel's except the value of `$rule_implementation_hash`; `--output=package` lists equal; Bazel exits 3 for the broken package as expected |
| `perf-daemon.sh` prints every §1.4 metric with its kind and exits non-zero on a miss | `scripts/perf-daemon.sh --scale R1M --bazel` | 44 rows (all §1.4 daemon + plugin rows, plus the two §12.3 generator numbers) with kind, budget, value, status; exit 1 (two misses, §3); `bench::tests::report_statuses_and_exit_codes` covers PASS/MISS/BOUND-OK/PENDING/`--strict` |

Shape-check workspace: `gen-scale --targets 1000 --profile realistic --huge-package 100 --ext-repos 3 --ext-targets 60
--broken-packages 1 --seed 7 --bazel-version <v>`; query `kind(rule, //...)` with the §5.4.2 T1 flags and
`INDEX_ATTRS`. It covers macros (`generator_name`/`generator_function`, call-site locations), globs, `select()` (Bazel
prints the union of all branches), `outs` (`OUTPUT_LIST`), `main` (`LABEL`), explicit empty lists, plain `BUILD`
files, external module deps (`@@ext_000+` on 8/9, `@@ext_000~` on 7: `--bazel-version`), the huge macro package and a
broken package. External repos were also compared (`kind(rule, @ext_00<r>//...)`, 8.2.0): 0 diffs.

Aspect info files (`--emit infos`) were checked against the real patched intellij aspect
(`scripts/aspect-smoke.sh` on a generated 300-target workspace): the aspect writes infos only for `bin`/`my_test`
(88 files); after dropping `runtime_deps` from the generated `deps` (the real aspect does not report them for these
generic rules) all 88 are equal to ours, **file names included** (`_target_hash`). The generator still writes one
info per target (E-32), the `lib` ones in the same format.

## 2. Generator cost (§12.3; Ref)

| Run | Wall | Peak RSS | Output |
|---|---|---|---|
| R100k realistic, workspace + NDJSON | 6.1 s | 12.8 MiB | 279 770 files, 158 MB on disk (incl. 111 MB NDJSON) |
| R1M bare, NDJSON only | 15.3 s | 12.5 MiB | 1.3 GB |
| R1M realistic, workspace + NDJSON | **168–180 s (miss of "≤ 60 s")** | 22 MiB | 3 826 089 files; 1.82 GB on disk (464 MB of BUILD/.bzl content + 1.32 GB NDJSON) — the design estimated ≈ 4 M files / ≈ 6 GB |
| R5M bare, NDJSON only | 64 s | 34 MiB (≤ 64 MiB: pass) | 6.8 GB NDJSON |
| R100k `--emit all` (+ BEP, + 100 k info files) | 14 s | 28 MiB | |
| `perf_gen_scale_ndjson_100k` (release, in memory) | 0.70 s | | 111 MB |

The R1M realistic time is file creation: ~3.8 M empty source files at ~22 k files/s (APFS; measured best with 4
writer threads: 1 → 15 s, 2 → 9.9 s, 4 → 6.3 s, 8 → 8.1 s, 16 → 12.5 s per 280 k files). The NDJSON path alone is
4× under budget. Proposed re-baseline (architect): "≤ 60 s for R1M NDJSON; realistic workspace ≤ 4 min".

## 3. Bazel-side numbers at R1M realistic (Ref, `bench tax`, Bazel 8.2.0, 17 shards of ≤ 3 000 packages)

| Metric | Value | Budget | Note |
|---|---|---|---|
| T1 full, `qob`, cold (server started first, U-41) — Bazel only | 42.5 s | 70 s | lower bound of `t1_full_cold` (BOUND-OK) |
| T1 full, `qob`, second run — Bazel only | 30.9 s | 35 s | lower bound of `t1_full_warm_json`: **only 4 s left for parsing + indexing**; `--nokeep_state_after_build` makes every `qob` run reload packages |
| T1 full, main lane, cold / second run | 55.5 s / 61.4 s | (70 / 35) | main is slower than `qob` and the second run is not faster (1.7 GB heap after GC) |
| `streamed_jsonproto` volume of a full T1 | 1.32 GB (1 318 B/record) | | 2× the synthetic 675 B/target of scale-millions §1.2 (8 deps, 50 B labels) |
| Bazel heap after GC: main / `qob` | 1 746 MB / 27 MB | | |
| **Main-server tax, default lane `main` (R-3)** | **2 411 ms** per command (one-package query 126 ms → 2 538 ms) | 50 ms | **MISS**, 4× the synthetic R-3 value (0.61 s): globs and 3.8 M source files |
| Main-server tax with opt-in `qob` | −56 ms (noise; probe 126 → 70 ms) | 50 ms | pass |

At R100k (CI run): tax 119 ms on main, 0 ms with `qob`; `qob` T1 bounds 5.6 s cold / 3.6 s second run.

Closure of a project-view scope (S-2; `bench closure` on the R1M NDJSON, `--closure-ratio 0.05` default): 1 000
packages outside the core (≈ 18 000 targets) → closure ≈ 53 000 targets (2.9×); 5 000 packages (90 000 targets) →
128 000 (1.4×). The shared 5 % core (50 000 targets) dominates small scopes.

## 4. musl vs glibc allocator (E-14; `perf-daemon.sh --alloc-bench`, Linux aarch64 container, rust:1-slim)

Daemon-like workload (label strings, line splitting, `HashMap<String, Vec<u32>>`, sorting; best of 3):

| Threads | glibc | musl | musl / glibc |
|---|---|---|---|
| 1 | 0.401 s | 0.575 s | 1.43× |
| 8 | 0.485 s | 13.66 s | **28×** |

The daemon uses a query pool, indexer, reader/writer threads per connection: the Linux release should use the `-gnu`
triples (or musl only together with a different allocator, which §10.4 does not allow). Input for WP28.

## 5. Status of the remaining §1.4 rows

All daemon-side rows (RSS, index, T0, daemon T1, incremental, RPC latencies, T2/T3, P0 waits, idle CPU, ensure) and
the plugin rows are PENDING: `gleisdreieckd` and the plugin client are not implemented yet (WP21–WP26). The driver is
ready for them: `perf-daemon.sh --daemon [--load-sync]` starts the engine with a temp `HOME`, times `ensure` (cold and
running), and `daemon-e2e bench rpc` measures `t1_ready_wall`, `rss_peak`/`disk_peak_t1` lower bounds during the first
T1, `search_p50/p99` (1–12-byte query mix), `lookup_cold/cached`, `complete_tree_p99`, `graph_rdeps1_p99`,
`rss_steady`, `idle_cpu`, and `editor_under_load_p99` during `sync.start`; other packages can add rows with
`--results <tsv>` (format in `docs/IFACE-CHANGES.md`, WP27 entry). The RPC path is tested against a scripted daemon
speaking the §4.1 framing, not yet against `gleisdreieckd`.

## 6. Independent verification (2026-12-07, WP27 reviewer)

Re-run on the same machine while other packages ran Bazel benchmarks concurrently (load average ≈ 36 on 10 cores, so
Bazel wall times below are noisy upper values):

- Determinism: 50 000-target `--emit all` trees with 1 and 6 writer threads byte-identical (241 124 files); seed 2 differs.
- Shape check (`perf-daemon.sh --scale R100k --shape-check --bazel`, exit 0): 983/983 records, 0 diffs, byte-identical
  except `$rule_implementation_hash` for 7.5.0, 8.2.0, 9.3.3; digests equal the recorded ones. In addition the full
  R100k realistic workspace (100 001 records incl. the 50 000-target macro package) and `@ext_007//...` match
  `bazel query` 8.2.0 with 0 diffs, `--output=package` lists equal (5 001).
- BEP and infos (`--emit all`, 50 000 targets) decode with the real consumers: `gd_bep::BepReader` 246 362 events,
  0 invalid, exit SUCCESS; `output_group_files("intellij-info")` 49 693 files, all present; all 49 976 infos parse with
  `gd_sync::info::parse_json`.
- Generator: R1M NDJSON 12.1 s / 24.8 MiB; R1M realistic workspace **136.6 s** (3 826 089 files, 1.86 GB; miss of
  60 s confirmed); R5M bare NDJSON 101 s / 35.6 MiB (≤ 64 MiB).
- R1M `bench tax`: main-lane tax **2 248 ms** and **2 582 ms** in two runs (miss confirmed); `qob` heap 26 MB, main
  1 744 MB. The `qob` warm T1 bound was 36.2 s and 56.9 s under the concurrent load (> 35 s): re-measure on a quiet
  machine before the gate.
- Fixed in `bench.rs`: the R-3 idle baseline was taken after a single warm-up probe of a freshly started server
  (413 ms instead of ≈ 77 ms at R1M), which produced a negative `qob` tax (−337 ms) and underestimated the main tax;
  now 3 warm-up probes and the idle baseline is `min(before, after-qob)` (re-run: baseline 77 ms, `qob` tax 16 ms).
  `measure` now strips the `/usr/bin/time` block at the last ` real `, not the first.
