# WP29 — binary decoders (`gd_bazel_cli::query_proto`, `gd_bep::proto`): acceptance report

Date 2026-12-07. Machine: the reference machine (10-core Apple Silicon, macOS), **heavily shared** during every run
(load average 20–52 on 10 cores from concurrent packages), so wall times below carry ±50 % noise; decoder numbers are
best-of-3. Profiles: `release` (what `scripts/perf.sh` runs; `opt-level = "s"`) and `daemon` (`opt-level = 3`, what
`gleisdreieckd` ships with, §10.1).

## Criteria

| Criterion (§12 WP29) | Kind | Result |
|---|---|---|
| Record-identical to the JSON paths on recorded fixtures | CI | **PASS** — 18 query pairs (Bazel 7.5.0/8.2.0/9.3.3 × {fixture `proto` ws, ws-minimal} × {`//...:*` all attributes, T1 `INDEX_ATTRS` shape, quick-sync shape}), 24 BEP pairs (same 3 versions × 8 invocations incl. the intellij-aspect sync, each one invocation writing both files): every record/event equal; `BepProtoTail` ≡ `BepTail` items; `BepModel` answers equal. Plus 1 000 000 / 1 000 000 records identical on the research R1M dump (`perf_query_proto_r1m_dump`, label spelling canonicalised: that binary dump lacked `--consistent_labels`). |
| ≥ 300 MB/s per core | Ref | **PASS** (table below): query views 590–1013 MB/s, owned `QueryTarget` 283–624 MB/s (≥ 300 on T1-shaped records; 283–318 on the all-attributes stress mix); binary BEP 620–1721 MB/s |
| R1M T1 in `qob` ≤ 18 s warm | Ref | **MISS** — Bazel-bound, not decoder-bound (below). `streamed_proto` saves 1.5× on the bare workspace and 3.5–6.5 s of decoding per full T1 on the realistic one, but Bazel itself needs > 18 s. |

## Decoder throughput (one core)

| Test | release | daemon |
|---|---|---|
| `perf_query_proto_decode_64mib` (recorded 8.2.0 outputs ×N, 130 560 targets): views / owned | 590 / 283 MB/s | 635 / 318 MB/s |
| `perf_query_proto_r1m_dump` (`/tmp/gd-scale/out-1m-sp-attrs`, 316 MB, 1 M targets): views / owned; JSON twin (677 MB) owned | 1013 / 624 MB/s; JSON 554 MB/s = 1.22 s | 816 / 611 MB/s; JSON 1.17 s |
| `perf_bep_proto_decode_64mib` (recorded binary BEP ×N, 202 516 events; JSON twin 128 MiB) | 1701 MB/s, 0.19 µs/event (JSON 1.38 µs/event) | 1721 MB/s |
| `perf_bep_proto_r1m_aspect_build` `bep1m.bin` (1.02 GB, 5 M decoded + 2 M skipped events), `BepProtoTail::native()` | 730 MB/s overall, 639 MB/s of decoded events, peak buffer 2 258 B | 772 / 676 MB/s |
| same, `bep100k.bin` | 707 / 620 MB/s | 696 / 611 MB/s |

Per target the binary path costs 0.3–0.4 µs (views) / 0.5 µs (owned) against 1.2 µs for JSON; per BEP event 0.19 µs
against 1.4 µs.

## Full T1 query + decode in `qob` (`tests/data/proto/t1-ref.sh`, Bazel 8.2.0, 17 shards of ≤ 3 000 packages)

Each run = authoritative package list + 17 shard queries (`--notrack_incremental_state --nokeep_state_after_build`,
`INDEX_ATTRS`, `--order_output=no`), stdout decoded while streaming by `examples/t1_sink.rs` (views for proto, the
v2.1 JSON parser for JSON). Store indexing (WP21/WP23) is **not** included. Raw rows at the end of this
report.

| Workspace | Format | cold | warm 1 | warm 2 | bytes | decode time |
|---|---|---|---|---|---|---|
| R1M realistic (`gen-scale --profile realistic`, 3.8 M files) | `streamed_proto` | 112.8 s | 147.7 s | **87.9 s** | 897 MB | 1.0–2.0 s |
| | `streamed_jsonproto` | 89.3 s | **85.3 s** | 135.2 s | 1 318 MB | 4.9–7.9 s |
| R1M bare (research `ws1m`, no globs/sources) | `streamed_proto` | 26.3 s | **21.5 s** | — | 316 MB | 0.6–0.7 s |
| | `streamed_jsonproto` | 36.6 s | 33.1 s | — | 742 MB | 2.7–2.8 s |

Reading: on the realistic workspace the runs are dominated by Bazel package loading under machine load (the spread
between rounds of the same format is larger than the format difference); WP27 measured the Bazel side alone at 30.9 s
warm on a quieter machine (`wp27-scale-benchmarks.md` §3), which already exceeds 18 s: with
`--nokeep_state_after_build` every `qob` T1 reloads all packages. The binary format removes the decode cost (≈ 1 s
instead of 5–8 s per full T1) and 32 % of the bytes; on the bare workspace, where serialisation is a larger share,
the whole T1 is 1.54× faster (21.5 s vs 33.1 s). Proposed re-baseline for the architect: "T1 full warm, `streamed_proto`:
≤ JSON − decode time, decode ≤ 2 s at R1M"; the absolute ≤ 18 s needs either `qob` state kept between T1 runs
(trade-off with S-1's heap goal) or a quiet machine re-measurement once WP23 has the real pipeline.

## Findings for other packages
- BEP JSON and binary files of one invocation hold the same events in **different orders** (independent transports;
  even `targetCompleted` events swap). Consumers must not depend on sibling order (recorded in IFACE-CHANGES).
- Bazel 7.5.0 prints non-ASCII BUILD strings double-encoded (Latin-1 internals) in both formats; 8.2.0/9.3.3 print
  UTF-8. The decoders pass strings through unchanged.
- WP23: switch `index_query` to `--output=streamed_proto` and read with `StreamedProtoReader::feed_views`
  (no allocation per record; `TooLarge { label }` gives the package for `PKG_FAILED(too_large)`). WP24b: add
  `--build_event_binary_file` and tail with `BepProtoTail::native()`. WP27b: `query_proto::encode_target` can emit
  `streamed_proto` from fake-bazel.

## Reproduce
```
crates/gd-bazel-cli/tests/data/proto/record.sh [7.5.0 8.2.0 9.3.3]       # fixtures (both crates)
cargo test -p gd-bazel-cli --test query_proto; cargo test -p gd-bep --test proto   # CI criterion
scripts/perf.sh gd-bazel-cli gd-bep                                       # throughput (needs /tmp/gd-scale for the R1M rows)
cargo run --release -p xtask -- gen-scale --out /tmp/gd-v3-wp29/r1m --targets 1000000 --profile realistic --emit workspace
crates/gd-bazel-cli/tests/data/proto/t1-ref.sh /tmp/gd-v3-wp29/r1m/workspace --rounds 3
```

## Raw T1 rows

R1M realistic:
```
{"format": "proto", "run": "cold", "round": 1, "wall_s": 112.77, "shards": 17, "bytes": 896705496, "targets": 1000001, "invalid": 0, "too_large": 0, "decode_s": 1.97, "decode_mb_per_s": 454}
{"format": "json", "run": "cold", "round": 1, "wall_s": 89.28, "shards": 17, "bytes": 1317971484, "targets": 1000001, "invalid": 0, "too_large": 0, "decode_s": 6.24, "decode_mb_per_s": 211}
{"format": "proto", "run": "warm", "round": 2, "wall_s": 147.74, "shards": 17, "bytes": 896705496, "targets": 1000001, "invalid": 0, "too_large": 0, "decode_s": 1.02, "decode_mb_per_s": 879}
{"format": "json", "run": "warm", "round": 2, "wall_s": 85.26, "shards": 17, "bytes": 1317971484, "targets": 1000001, "invalid": 0, "too_large": 0, "decode_s": 4.9, "decode_mb_per_s": 269}
{"format": "proto", "run": "warm", "round": 3, "wall_s": 87.91, "shards": 17, "bytes": 896705496, "targets": 1000001, "invalid": 0, "too_large": 0, "decode_s": 1.37, "decode_mb_per_s": 652}
{"format": "json", "run": "warm", "round": 3, "wall_s": 135.23, "shards": 17, "bytes": 1317971484, "targets": 1000001, "invalid": 0, "too_large": 0, "decode_s": 7.92, "decode_mb_per_s": 166}
```
R1M bare (`/tmp/gd-scale/ws1m`):
```
{"format": "proto", "run": "cold", "round": 1, "wall_s": 26.27, "shards": 17, "bytes": 316049490, "targets": 1000000, "invalid": 0, "too_large": 0, "decode_s": 0.68, "decode_mb_per_s": 466}
{"format": "json", "run": "cold", "round": 1, "wall_s": 36.64, "shards": 17, "bytes": 741999450, "targets": 1000000, "invalid": 0, "too_large": 0, "decode_s": 2.66, "decode_mb_per_s": 279}
{"format": "proto", "run": "warm", "round": 2, "wall_s": 21.48, "shards": 17, "bytes": 316049490, "targets": 1000000, "invalid": 0, "too_large": 0, "decode_s": 0.6, "decode_mb_per_s": 529}
{"format": "json", "run": "warm", "round": 2, "wall_s": 33.07, "shards": 17, "bytes": 741999450, "targets": 1000000, "invalid": 0, "too_large": 0, "decode_s": 2.81, "decode_mb_per_s": 264}
```

## Independent verification (2026-12-07, load 7–17 on 10 cores)
- CI: `cargo fmt -p gd-bazel-cli -p gd-bep --check`, clippy native (all targets) + wasm32-wasip2 `-D warnings` clean;
  216 tests pass. `scripts/check.sh gd-bazel-cli gd-bep` itself stops at its workspace-wide policy grep on
  `crates/gd-daemon/src/server/conn.rs:106` (`std::net::Shutdown`, not WP29's).
- Throughput re-measured (release): query views 641 / owned 310 MB/s (64 MiB mix); R1M dump views 1013 / owned
  641 MB/s, 1 000 000 records identical; binary BEP 1752 MB/s (64 MiB), `bep1m.bin` 741 MB/s, peak buffer 2 258 B.
- T1 `qob`, bare `ws1m`, `streamed_proto`: cold 26.7 s, warm 24.2 s / 21.1 s; decode 0.5–0.75 s → MISS of ≤ 18 s
  confirmed as Bazel-bound.
- External mutation fuzz (4 500 mutated recorded streams, random chunking and limits, debug + release): no panic,
  results identical for every chunking.
- Fixed: `ignored_bytes()` counted the rest of the chunk twice when the framing was lost (both decoders; tests now
  assert the exact count); `gd_bep::proto` `id_field` read past an empty `BuildEventId` into the next top-level field
  (now bounded to the id; unit test added).
