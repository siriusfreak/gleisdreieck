# WP24a-3 acceptance — `BepTail`, `batch_labels`, `export_from` (2026-12-07)

All criteria are of kind CI (DESIGN-v3-daemon §12.1 WP24a-3; run locally per §16.6). Machine: this macOS aarch64
reference machine. Toolchain 1.100.0 (`scripts/env.sh`).

| Criterion | Test | Result |
|---|---|---|
| 60 MB single `pattern` line in 4 KiB pieces: skipped, memory ≤ 2 MiB | `gd-bep/tests/tail.rs::pattern_line_60mb_is_skipped_in_bounded_memory` | 60 000 073-byte line (973 118 children) → one `Skipped{pattern}`; partial-line buffer peak **256 B** (asserted ≤ 2 MiB and ≤ 256 B + one piece) |
| 3 MiB `namedSetOfFiles` line yields its files | `…::named_set_3mib_yields_its_files` | all files decoded (`Payload::NamedSet`, first/last/count checked) at 64 MiB and 4 MiB limits; buffer released after the line |
| 65 MiB other line → `TooLarge` | `…::other_line_65mib_is_too_large` | one `TooLarge{targetCompleted}` with the exact length; buffer ≤ 64 MiB + 4 KiB while streaming, ≤ 1 MiB afterwards; the next event decodes |
| Recorded streams (Bazel 7.5/8.2/9.3, 20+ files) | `…::recorded_streams_tail_like_reader` | identical to `BepReader` per line, for piece sizes 1–16, 1–300, 1–8192 bytes and whole file |
| `batch_labels` matches HG test vectors | `gd-sync scope::batch::tests::hg_*` (7 HG `calculateTargetBatches` vectors + split rule + zero size) | pass; also equal to `scope::shard` on 200 random label sets |
| `batch_labels` respects a topological rank | `…::topological_rank_puts_dependencies_first`, `rank_chooses_between_repositories`, `adaptive_sizes_per_call` | pass |
| `export_from` top-k = first k of the full v2.1 export | `gd-runtest/tests/export_from.rs::top_k_equals_first_k_of_full_export` | 300 random indexes × 8 values of k (recent labels/ids, stale and duplicated recents, duplicate labels, externals, invalid entries) against the verbatim v2.1 algorithm; `export` unchanged |

Timing (`perf_*`, release, `--test-threads=1`; budgets chosen by WP24a-3, asserted at 3×):

| Test | Budget | Measured |
|---|---|---|
| `perf_bep_tail`: skip a 60 MB `pattern` line in 4 KiB pieces | ≤ 100 ms | 20.1 ms |
| `perf_bep_tail`: 16 MiB sync stream in 1 MiB pieces | ≤ 1 s | 32.5 ms |
| `perf_batch_labels_200k`: 200 000 ranked labels, soft size 1 000 | ≤ 300 ms | 70.3 ms |
| `perf_export_from_300k`: top 1 200 of 300 000 runnable targets (equal to the full export) | ≤ 300 ms | 27.3 ms |

Independent verification (2026-12-07): all criteria re-run and re-measured (`perf_bep_tail` 20.0 ms / 32.0 ms,
`perf_batch_labels_200k` 67.2 ms, `perf_export_from_300k` 25.8 ms). Fixed: while collecting a line, `Vec` doubling
could reserve up to 2 × `max_line` (96 MiB for a 48 MiB buffer plus a 15 MiB piece, i.e. large `read_at` pieces);
growth is now capped at `max_line` — regression test `gd-bep/tests/tail.rs::large_pieces_never_reserve_beyond_max_line`.
A 3 000-round random-chunking fuzz against a per-line reference model (all skip/too-large/invalid/`\r`/no-trailing-newline
cases, `max_line` 50 B–1 MiB) found no other difference.
