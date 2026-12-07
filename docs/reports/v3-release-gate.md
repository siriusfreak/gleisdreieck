# v3 release gate

## Round 1 (2026-12-07): **NOT GREEN**

Verifier: one agent, alone on the reference machine (Apple M1 Max, 10 cores, 64 GiB, APFS, macOS; Bazel 8.2.0 via
bazelisk; OpenIDEA `openidea-server 0.1.58-nightly.20261205`, host mode). Budgets: `docs/DESIGN-v3-daemon.md` §1.4 as
re-baselined in v3.2 (§17). Private `CARGO_TARGET_DIR=target/gate1`, Bazel only under `--output_user_root`s in
`/tmp/gd-v3-gate1/…` (all shut down and deleted afterwards; no new output base under `/private/var/tmp/_bazel_sirius`).
Quiet-machine rule (§1.4 rule 1): every Ref run below started at a 1-minute load average of 1.77–2.00. The only
exceptions are R100k run 1 (3.29) and the R100k checklist, which are marked. Memory is the macOS physical footprint
(`footprint`, sampled every 0.5 s on the daemon pid, plus `phys_footprint_peak`), with RSS reported next to it (§1.4
rule 2). Raw evidence (logs, TSVs, checklist JSON): `/tmp/gd-v3-gate1/evidence/`. The generated workspaces stay in
`/tmp/gd-v3-gate1/perf/`.

### Verdict by gate step

| Step | Result |
|---|---|
| 1. `CARGO_FLAGS="--offline --locked" scripts/check.sh --all`, `scripts/build-plugin.sh` | **PASS**: policy greps, fmt, clippy native + wasm32-wasip2, 1 993 tests passed / 0 failed / 71 ignored, check-third-party 0 errors. `plugin.wasm` 6.61 MiB of 12 MiB. Nothing needed fixing |
| 2. `scripts/e2e-daemon.sh all` (v2.1 goldens, real Bazel) | **PASS**: 4/4 scenarios, 32 checks, including index-after-sync with analysed targets on both fixtures |
| 3. §13.3 runtime checklist on the real nightly | **FAIL**: plugin crash loop on R1M (host `edit_hard` 500 ms), a crash after reopen on R100k, late editor results during sync (items 2 and 9) |
| 4. Ref R100k + R1M (re-baselined budgets) | **FAIL** on **ours** rows: editor-class latency during T2, daemon share of T1 on `main`, memory peak (footprint, 2 of 5 runs), RSS ≤ 1.25 × steady, first-T1 disk peak. Decoding CPU is not measured by any tool |

### 1. Checks

`scripts/check.sh --all`: OK on the first run. 1 993 passed, 0 failed, 71 ignored. `scripts/build-plugin.sh`: OK,
6 928 680 bytes.

### 2. Daemon e2e against the v2.1 goldens

`scripts/e2e-daemon.sh --work /tmp/gd-v3-gate1/e2e --repository-cache <clone of the warm cache> all` (cold Bazel, 3 min 34 s):

| Check | ws-multilang | ws-minimal |
|---|---|---|
| hello, first T1 | PASS (30 targets, 12.1 s) | PASS (25 targets, 6.7 s) |
| index (T1) vs `query/index.json` | PASS | PASS (root package and `srcs`-are-rules fixed) |
| sync, sync diagnostics | PASS (37.3 s) | PASS (5.2 s) |
| model files + ownership | PASS (4 files) | PASS (1 file) |
| aspect files | PASS | PASS |
| run configurations (in-scope prefix) | PASS (19 + 1 out-of-scope) | PASS (11 + the 4 manual/no-ide tests after them) |
| **index after sync (aspect summaries, analysed targets)** | PASS | PASS |
| build of broken targets: exit + diagnostics | PASS | PASS |
| reopen: index served at once, no re-index, sync state, run configurations, ownership | PASS (5/5) | PASS (4/4, ownership SKIP: no owned files) |

The daemon logs have no errors, warnings or "connection setup" lines.

### 3. §13.3 runtime checklist (real nightly, host mode)

Engine and launcher come from the same tree as the plugin, so the build ids match. Run 1:
`tools/daemon-e2e/runtime/checklist.mjs` on a copy of R100k-realistic with scope `analytics` (≈ 18 k targets),
user HOME `/tmp/gd-v3-gate1/uh`. Run 2: the same items on R1M-realistic with scope `ads/{api,backend,client,common}`
(17.9 k targets), using a private copy of the harness patched for the APFS `BUILD`/`build/` clash (§5, F-15).

| # | Item | R100k | R1M |
|---|---|---|---|
| 1 | approval page shows `ipc:` + `process:` | PASS as far as host mode allows (package accepted, grant pinned to `<bin>/gleisdreieck-daemon`; host mode has no approval page) | PASS (same) |
| 2 | `ensure` from the tick, detach, survive group kill, no call blocked | detached (ppid 1, own group) + connected in 1.4–2.0 s: PASS. **No call blocked: FAIL**: `plugin_language_visuals` 75 ms; repro `lsp_completion` 149 ms | **FAIL**: 19 plugin crashes "timed out after 500ms", no daemon for 80 s, never connected (0 sessions); 38 of 1 100 calls ≥ 50 ms, max 506 ms |
| 3 | close → daemon keeps running; reopen → reconnect, no re-index | checks PASS (same pid, `built_at_ms` unchanged, no T1 lines), **but the host log shows a plugin crash ("timed out after 500ms") ≈ 1 s after every reopen (2 of 2 runs)**. Probe: calls take up to 441 ms after reopen on R100k, none ≥ 50 ms on ws-multilang | FAIL (never connected) |
| 4 | idle > 5 min → reconnect + resume | PASS ("reclaimed after 300.4 s idle"; reconnect 0.83 s, same pid) | not run |
| 5 | engine upgraded during a sync → re-exec at idle, same pid | PASS (6.9 s) | not run |
| 6 | launcher replaced → `PinChanged` text | PASS (exact §7.4 text) | not run |
| 7 | plugin first, daemon later → `Unpinned` text; re-selection fixes it | PASS (exact text + [Open permissions]; daemon for this root after re-selection; re-run with no other daemon alive, see F-16) | not run |
| 8 | remote project over SSH | N/A: no SSH host. Host mode is the server side of a remote project (items 2–7 ran under the server's `HOME`) | — |
| 9 | zero late editor results, also during T2 | idle 0/160: PASS. **During sync: FAIL**, 6/348 provider calls ≥ 50 ms (`plugin_language_visuals` 155 ms, `lsp_hover` 114 ms, `lsp_completion` 72/63/60 ms) | **FAIL**: idle 0/160 but completion returned 0 items (not in daemon mode); the sync never ran (`NeverSynced`) |
| 10 | `kill -STOP` the daemon for 30 s while typing; `CONT` | PASS: 748 calls, p99 11.8 ms, max 16.2 ms, no trap; service again, same pid | not run |

The R100k checklist started at load 1.95, then ran its own Bazel. The R1M checklist started at load 1.97.

### 4. Ref numbers against the re-baselined §1.4

R100k = `--profile realistic`, seed 1, 100 001 targets, 5 004 packages. R1M = realistic, 1 000 001 targets,
50 004 packages, 3 826 089 files. Sources:
- `perf-daemon.sh --bazel` (R-3 tax, Bazel-only shards);
- the WP23 harness `tests/index/perf.rs` (`qob` and `main`);
- three `e2e-daemon.sh --gen` runs of the shipped daemon on R1M: `main` ×2 and `separate` ×1 (`daemon.toml`);
- two such runs on R100k.

"Daemon share" (rule 3) = the log span from the package list to the commit, minus Bazel time. Bazel time is the
package-list gap (including server start) plus the Σ Bazel ms of all shards.

#### R100k (CI/Ref, the end-to-end sync row)

| Metric | Run 1 (load 3.29) | Run 2 (load 1.80) | Budget | Status |
|---|---|---|---|---|
| first full T1 (`main`), `root.open` → `t1_complete` | 15.5 s (Bazel cold) | 8.1 s; daemon share 1.1 s | — | — |
| T2 full scope, 98 489 targets, closure ≈ 101 840 | 36.0 s | 31.2 s | ≤ 60 s | PASS |
| daemon peak during T2: footprint / RSS | 170 / 211 MiB | 172 / 204 MiB | ≤ 512 MiB | PASS |
| `target.search` p50 / p99 | 0.45 / 1.61 ms | 0.46 / 1.61 ms | (5 / 10 ms at R1M) | PASS |
| lookups cold / cached p99; complete+tree; rdeps | 0.044 / 0.042; 0.089; 0.084 ms | 0.045 / 0.044; 0.34; 0.31 ms | 5 / 1; 5; 10 ms | PASS |
| **editor probe during T2** (owners + resolve every 20 ms): p99 / max; calls > 8 ms; daemon `deadline` errors (> 5 ms on the daemon side) | 13.8 / 58.6 ms; 21 of 1 168; **5** | 11.9 / 29.7 ms; 25 of 1 022; **1** | zero late results | **FAIL** |
| steady after T2 + suite: footprint / RSS; idle CPU | 131 / 211 MiB; 0 % | 109 / 205 MiB; 0 % | — | PASS |

#### R1M (Ref)

| §1.4 row (bound) | Measured | Budget | Status |
|---|---|---|---|
| Generator, realistic workspace (FS) | 87.4 s, 21.7 MiB, 1.82 GB on disk | ≤ 4 min, ≤ 64 MiB | PASS |
| T0 walk (FS) | harness median of 3: 2.37 s. **Shipped daemon, first walk: 3.05, 4.09, 2.43, 3.17 s** | ≤ 3 s | PASS by the harness method; F-9 |
| Reconciliation (ours) | 0.16 s (no git in the generated workspace; the git paths were not exercised) | ≤ 1 s | PASS |
| T1 full `qob`, warm, end-to-end (Bazel guard) | 47.2 s (harness, `streamed_proto`) | ≤ 55 s | PASS |
| T1 full `qob`, cold (Bazel guard) | 54.2 s (harness); shipped daemon 56.2 s | ≤ 70 s | PASS |
| T1 full on `main` (Bazel guard) | harness cold 77.7 s, warm 67.0 s; shipped daemon 83.9 s, 83.8 s | ≤ 100 s | PASS |
| **T1 daemon share (ours, any lane)** | `qob` 9.3 s (56.2 − 46.9). **`main` 12.4 s, 12.5 s** (83.9 − 71.5; 83.8 − 71.3), made up of the commit 7.6–8.0 s + ≈ 0.3 s between shards × 17 | ≤ 10 s | **MISS** on `main` |
| T1 decoding CPU (ours, WP29) | not measured: no tool or log reports it | ≤ 2 s | **PENDING** (F-7) |
| Main tax `qob` (ours) | −0.7 ms (bench), −0.2 ms (harness) | ≤ 50 ms | PASS |
| Main tax `main` (Bazel guard) | +2 273 ms (bench, 68 → 2 341 ms), +2 384 ms (harness, 71 → 2 456 ms) | ≤ 3.0 s | PASS. Not yet shown in the status tooltip (F-6) |
| One BUILD edit → `IndexChanged` | `qob` 0.185 s median, 0.29 s worst; `main` 2.51 s median, 2.55 s worst | `qob` ≤ 1 s; `main` ≤ 3.5 s | PASS |
| `.bzl` loaded by 100 packages (`qob`) | 0.25 s | ≤ 3 s | PASS |
| Save of the 100 000-target package (`qob`) | 1.87 s, overlay growth 0.0 MB, no compaction | ≤ 5 s, ≤ 2 MB | PASS |
| Delta while a terminal build holds the main lock | 0.22 s | completes | PASS |
| T1 equal to one unsharded `kind(rule, //...)` | 0 mismatches of 1 000 001 | 0 | PASS |
| `target.search` p50 / p99 (shipped daemon, client round trip) | 1.24 / 4.93, 1.24 / 5.64, 1.24 / 4.27 ms | 5 / 10 ms | PASS |
| lookups cold / cached; complete+tree; rdeps depth 1 (p99) | ≤ 0.144 / ≤ 0.056; ≤ 0.099; ≤ 0.083 ms | 5 / 1; 5; 10 ms | PASS |
| **Memory peak, footprint (ours)** (RSS in brackets) | harness: `qob` cold 441 (714), `qob` warm 397 (710), **`main` cold 580 (704)**, `main` warm 342 (585). Shipped daemon, T1 + T2: **`main` run 1 599 (730)**, `main` run 2 373 (579), `qob` 428 (581). Run 1's workspace had 5 broken packages (F-14); the peak sits at the full-T1 commit | footprint ≤ 512 MiB; RSS ≤ 640 MiB | **MISS** (2 of 5 footprints, 4 of 7 RSS) |
| Memory steady (ours) | fresh process on the R1M index: 133 MiB footprint / 190 MiB RSS. Shipped daemon after T2 + suite: footprint 143–175 MiB; **RSS average 374, 391, 484 MiB** | footprint ≤ 256 MiB; RSS ≤ 320 MiB | footprint PASS; **RSS MISS** |
| Index on disk (ours) | 315 MB (harness), 375 MB (`index.stats`) | ≤ 400 MB | PASS |
| **On-disk peak during the first full T1 (ours)** | ≥ 1 562, 1 582, 1 641 MB (sampled lower bounds) | ≤ 1.2 GB | **MISS** (open in §17.3) |
| **Editor-class request during T1 + T2 (ours)**, daemon side | no daemon-side histogram exists. Client round trip during T2: p99 15.8 / 14.2 ms (`main`), 11.3 ms (`qob`); calls > 8 ms 52/1 508, 43/1 300, 6/396; daemon `deadline` errors (> 5 ms on the daemon side) **11, 8, 0** | p99 ≤ 3 ms | **MISS** (`deadline` errors prove > 5 ms on the daemon side); not verifiable as specified (F-2) |
| T2, 17 909-target scope (closure ≈ 19 121): wall time per closure target | `main` 36.3 s → 1.90 ms; `qob` 11.4 s → 0.60 ms; run 1 43.1 s → 2.26 ms (Partial, broken package in scope) | ≤ 3 ms | PASS |
| T2 daemon peak during T2 | footprint ≤ 340 MiB in all runs (timeline); RSS 594 / 598 / 745 MiB | ≤ 512 MiB | footprint PASS |
| Idle CPU | 0 % | ≤ 0.1 % | PASS |

`perf-daemon.sh`/`bench report` still uses the v3.1 table (F-8): it prints MISS for the generator (60 s) and the
`main` tax (50 ms), and has no daemon-share, decoding, footprint or quiet-machine rows. The statuses above come from
the v3.2 table, applied by hand.

### 5. Findings

Blockers:
- **F-1 (plugin-daemon / plugin-ui, WP25/WP26 adoption): on R1M the plugin crash-loops in the real IDE.** Every
  adoption attempt exceeds the host's 500 ms `edit_hard` limit. The instance is killed ("crashed (1), restarting in
  1s: timed out after 500ms" ×19 in 2.5 min). `ensure` starts only after 80 s, the daemon then receives about 325
  sessions/min (each instance dies), the plugin never stays connected, and the sync never runs. On R100k the same
  path costs up to 441 ms and kills the instance once after every project reopen (2 of 2 runs). On ws-multilang
  nothing reaches 50 ms. Scale-dependent work runs inside edit-path calls before or around daemon mode. WP31
  already noted that adoption runs the v2.1 `engine.open_project` and the in-WASM BUILD-index warm-up first
  (`plugin/src/events.rs`, warm-up/adoption). Evidence: `checklist-r1m.json`, `checklist-reopen.json`, the
  reopen probe in §3.

Major:
- **F-2 (daemon-core, WP22/WP22b): editor-class requests miss the server deadline while T2 runs.** R1M had 11 and 8
  `deadline` errors on `main` (8 ms plugin budget exceeded by 43–52 calls, p99 14–16 ms round trip). R100k had 5 and
  1, so "zero late results" fails even at R100k. There is still no daemon-side latency histogram, so the §1.4 p99
  ≤ 3 ms (dispatch → written) row cannot be verified (§17.3 next step not done).
- **F-3 (plugin-daemon / plugin-ui): items 2 and 9 at plugin level.** First calls after adoption take 75–149 ms
  (R100k). During the R100k sync, 6 of 348 provider calls took ≥ 50 ms (max 155 ms), so results are dropped
  (host `edit_soft`).
- **F-4 (daemon-index, WP23): the T1 daemon share on `main` is 12.4–12.5 s** (≤ 10 s, any lane). `qob` is 9.3 s.
  The cost is the commit (7.6–8.0 s) plus ≈ 0.3 s of daemon time between consecutive shards, which do not overlap
  (17 shards).
- **F-5 (store / daemon-index, WP21/WP23): R1M memory.** (a) The first full T1 peaks at 580 MiB footprint (harness,
  `main`) and 599 MiB (shipped daemon, workspace with 5 failing packages), against ≤ 512 MiB. The other runs were
  342–441 MiB. The peak is at the full-T1 commit. (b) RSS ≤ 1.25 × budget fails. The peak was 704–730 MiB against
  640 MiB. Steady RSS after T2 was 374–484 MiB against 320 MiB, while the footprint was 143–175 MiB. (c) The
  first-T1 disk peak is ≥ 1.56–1.64 GB against 1.2 GB (open in §17.3).
- **F-6 (plugin-ui, WP25 follow-up 1): the §7.4 status-tooltip "Index:" line is not implemented.** `grep` finds no
  "uses your Bazel server" in `plugin/src`. The §1.4 `main`-tax row requires the tax to be shown there.
- **F-7 (daemon-index / other, WP29/WP27): T1 decoding CPU ≤ 2 s cannot be measured.** No tool emits it and the
  daemon log does not report it.
- **F-8 (other, WP27 follow-up 2): `perf-daemon.sh`/`bench.rs` still carry the v3.1 budgets.** It gives wrong
  verdicts (generator, `main` tax) and lacks the v3.2 rows (bound, daemon share, decoding, footprint memory,
  reconciliation, guards, quiet-machine check).

Minor:
- **F-9 (daemon-index): the T0 walk inside the shipped daemon is slower than the harness.** First walk 2.43–4.09 s
  (3 of 4 runs > 3 s) against a harness median of 2.37 s. Probably the background QoS of the startup walk; the guard
  is ≤ 3 s.
- **F-10 (other, e2e-tools): `daemon-e2e scale` samples memory as RSS only.** Its peak is the lifetime RSS maximum,
  and `rss_steady` is RSS. Rule 2 needs footprint, so this gate sampled footprint externally.
- **F-11 (other, WP23 harness): `tests/index/perf.rs` is not idempotent.** It appends `wp23_probe_0` and similar
  genrules to the workspace. A second run creates duplicate targets: 5 broken packages, and T2 Partial in a later
  run. This gate restored the files by hand.
- **F-12 (other, e2e-tools): `checklist.mjs` reopen phase ignores plugin crashes.** It never checks the host's
  "crashed" lines, so the F-1 crash on R100k passed as `3-reconnect-no-reindex`.
- **F-13 (other, e2e-tools): `checklist.mjs` `lockInfo()` takes any live lock in the run directory.** A daemon of
  another root can make `2-ensure-detached` or `7-reselect-fixes` pass. It happened here once; the item was re-run
  with no other daemon.
- **F-14 (daemon-index / store): the peak with failing packages is about 225 MiB higher** (599 vs 373 MiB footprint,
  same workspace otherwise). Worth checking whether the `PKG_FAILED` path rebuilds records in memory at commit.
- **F-15 (other, e2e-tools): `checklist.mjs` picks a directory as the BUILD file.** It takes `BUILD` when only
  `build/` exists (APFS is case-insensitive), so it fails on every generated R1M workspace.
- **F-16 (other): §13.3 item 8 (SSH) cannot run on this machine; item 1 cannot run in host mode.** Both are
  unverified as written.

Reproduce: `/tmp/gd-v3-gate1/tools/` contains these scripts: `scale.sh` (an e2e `--gen` run with a footprint sampler),
`harness.sh`, `share.py`, `fpsample.sh`, `quiet.sh`, `reopen-probe.mjs` and `checklist-patched.mjs`.

## Round 2 (2026-12-07, after the round-1 fixes): **NOT GREEN**

Verifier: one agent, alone on the reference machine (same hardware, Bazel 8.2.0, `openidea-server
0.1.58-nightly.20261205`, host mode). Budgets: §1.4 as re-baselined in v3.2 (§17). Private `CARGO_TARGET_DIR=target/gate2`;
Bazel only under `--output_user_root`s in `/tmp/gd-v3-gate2/…`. All servers were shut down and the roots and target dir
deleted afterwards. No new output base appeared under `/private/var/tmp/_bazel_sirius`. Quiet-machine rule:
every Ref run below started at a 1-minute load of 1.80–1.99 (`quiet.sh`). The only exception is the planned second
R100k scale run: the machine did not get quiet within 15 min (macOS system processes, load 3.5), so that run was
skipped. Memory is the physical footprint (`footprint`, sampled every 0.5 s), with RSS next to it. Evidence (logs,
TSVs, JSON, daemon logs, per-second `status.daemon.latency` readings) is in `/tmp/gd-v3-gate2/evidence/`; tools are
in `/tmp/gd-v3-gate2/tools/`. The generated workspaces stay in `/tmp/gd-v3-gate2/perf/`.

### Verdict by gate step

| Step | Result |
|---|---|
| 1. `check.sh --all`, `build-plugin.sh` | **PASS**: policy greps, fmt, clippy native + wasm32-wasip2, 2 020 tests passed / 0 failed / 73 ignored, check-third-party 0 errors. `plugin.wasm` 6 943 252 bytes (6.62 of 12 MiB). Nothing needed fixing |
| 2. `e2e-daemon.sh all` | **PASS**: 4/4 scenarios, including index-after-sync with analysed targets on both fixtures. No errors in the daemon logs |
| 3. §13.3 checklist, real nightly | **FAIL**: item 2 (late first calls at adoption, R100k and R1M) and item 9 (late results during T2 on R1M, once on R100k). The crash loop (F-1) is gone. Items 1 and 8 cannot be verified here |
| 4. Ref R100k + R1M | **FAIL** on **ours** rows: T1 daemon share on `main`, steady RSS (and one footprint reading), editor-class daemon-side p99 during T2 on `main`, `target.search` p99 in 1 of 4 runs. The "T1 build **and** T2 shard" condition is not exercised by any tool |

### 1. Checks
`CARGO_FLAGS="--offline --locked" scripts/check.sh --all`: OK on the first run, 6 min 14 s. The `unsafe` hit in
`crates/gd-store/src/tests/mod.rs` that the WP31 fixer reported is gone. `scripts/build-plugin.sh`: OK.

### 2. Daemon e2e against the v2.1 goldens
`scripts/e2e-daemon.sh --work /tmp/gd-v3-gate2/e2e --output-user-root … --repository-cache <clone of the warm cache> all`:

| Check | ws-multilang | ws-minimal |
|---|---|---|
| hello, first T1 | PASS (30 targets, 10.0 s) | PASS (25 targets, 6.7 s) |
| index (T1) vs golden | PASS | PASS |
| sync, sync diagnostics | PASS (21.0 s) | PASS (2.6 s) |
| model files + ownership, aspect files | PASS | PASS |
| run configurations | PASS (19 + 1 out of scope) | PASS (11 + 4) |
| **index after sync (aspect summaries, analysed targets)** | PASS | PASS |
| broken-target build: exit + diagnostics | PASS | PASS |
| reopen: served at once, no re-index, sync state, run configurations, ownership | PASS (5/5) | PASS (4/4, ownership SKIP: no owned files) |

### 3. §13.3 runtime checklist (real nightly, host mode)
Plugin `plugin/` with the fresh wasm; daemon binaries from the same tree (profile `daemon`), so the build ids match.
R100k: a copy of R100k-realistic. R1M: the generated workspace itself. Both use a `.bazelproject` scope, as in
round 1: R100k `analytics` (17.9 k targets), R1M `ads/{api,backend,client,common}` (17 909 targets, closure ≈ 19 121).
Without a scope, R100k's default `directories: .` (98 489 targets) makes the plugin refuse the sync ("This scope
analyses ≈ 101,840 targets … Choose a smaller project scope"), and `9-sync-ran` fails. That happened in the
first, unscoped run, `checklist-r100k-a.json`.

The checklist's "service again" signal is `lastCompletion > 0` for `srcs = ["//`. In round 1 those 67 items were
package **files**. The Issue-1 fix turned off package-file completion in large projects, and daemon-mode completion
of `//` returns no items: `remote_target_labels` keeps only `Target` items, and `label.complete("//")` returns
packages. So `10-cont-service` and `4-idle-reconnect` failed even though the daemon was serving
(`checklist-r100k.json`, sessions 1, same pid). The gate therefore used a private copy, `checklist-p.mjs`. Its only
change: completion at `srcs = [":` (own-package targets through `label.complete`) instead of `"//`.

| # | Item | R100k | R1M |
|---|---|---|---|
| 1 | approval page | SKIP (host mode has no approval page). Package accepted; `process:` pinned to `<bin>/gleisdreieck-daemon` | same |
| 2 | `ensure` from the tick, detach, survive the group kill, no call blocked | detached (ppid 1, own group, no launcher left), connected in 0.5–1.5 s: PASS. **No call blocked: FAIL in 4 of 5 runs**: the first completion around adoption took 170, 76, 84 and 184 ms (one probe run was clean, max 31 ms). No host crash line in any run | detached, connected after 8.6 s. **FAIL**: 14 of 40 calls ≥ 50 ms, max 503 ms (`plugin_language_visuals`), `lsp_completion` 236–347 ms, `lsp_hover` up to 227 ms. **No crash**: F-1 is fixed |
| 3 | close → daemon runs; reopen → reconnect, no re-index | PASS (same pid, `built_at_ms` unchanged, no T1 lines, no crash; 0.36 s) | PASS (0.58 s) |
| 4 | idle > 5 min → reconnect + resume | PASS ("reclaimed after 301.3 s idle"; 0.73 s, same pid) | PASS (1.79 s) |
| 5 | engine upgraded during a sync → re-exec at idle, same pid | PASS (8.5 s) | PASS (56.2 s) |
| 6 | launcher replaced → `PinChanged` text | PASS | PASS |
| 7 | plugin first, daemon later → `Unpinned` text; re-selection fixes it | PASS (exact text + [Open permissions]; daemon connected after re-selection, no crash) | not run (no scale dependence) |
| 8 | remote project over SSH | SKIP: no SSH host | — |
| 9 | zero late editor results, also during T2 | idle 0/160: PASS. During sync: 0/204 and 0/196, **but 1/212 (`lsp_completion` 59 ms) in the first scoped run** | idle 0/160 (p99 21 ms): PASS. **During sync: FAIL**, 6/916 provider calls ≥ 50 ms (max 70 ms; `doc_edit` 95 ms), p50 8.7 ms, p99 48 ms |
| 10 | `kill -STOP` 30 s while typing; `CONT` | PASS (752 calls, p99 12.5 ms, no trap; service again, 18 items) | PASS (752 calls, p99 12.8 ms; 24 items) |

### 4. Ref numbers against the re-baselined §1.4
Sources:
- `perf-daemon.sh --bazel --daemon --load-sync`, at R100k (CI mode) and R1M (ref);
- the WP23 harness `tests/index/perf.rs`: `qob` with all steps, `main` with `t1,warm,tax,incr`;
- `e2e-daemon.sh --gen` scale runs of the shipped daemon on R1M: `main` ×2 and `separate` ×1. A first `main` run
  without a scope started a 1 953-shard whole-workspace T2 and was aborted after its T1;
- one such run on R100k with the whole workspace as scope.

Daemon-side editor latency comes from `status.daemon.latency`, read every second. The bucket difference spans the
readings that bracket the running sync job.

**Tool caveat (G2-7).** `bench report` keeps the *last* exact value of an id when several results files are merged.
The merged `report-R1M-merged.txt` therefore prints `t1_daemon_share` 9.22 s (the `qob` run) as PASS and hides the
three `main` misses. Statuses below use the worst value per row, applied by hand.

#### R100k
| Metric | Measured | Budget | Status |
|---|---|---|---|
| first full T1 (`main`), `root.open` → `t1_complete` | 14.5 s (scale), 11.4 s (perf); daemon share 0.99 s | — | — |
| T2 full scope, 98 489 targets, closure ≈ 101 840 | 35.2 s | ≤ 60 s | PASS |
| daemon peak during T2: footprint / RSS | 147 / 187 MiB | ≤ 512 MiB | PASS |
| `target.search` p50 / p99 | 0.45 / 1.60 ms | (5 / 10 ms at R1M) | PASS |
| lookups cold / cached; complete+tree; rdeps (p99) | 0.037 / 0.035; 0.074; 0.092 ms | 5 / 1; 5; 10 ms | PASS |
| editor probe during T2, **daemon side** (dispatch → written) | 1 242 calls: p99 ≤ 0.75 ms, 1 > 3 ms, **0 > 5 ms, 0 `deadline`** (round 1: 5 and 1) | p99 ≤ 3 ms | PASS |
| same, client round trip | p99 5.56 ms, max 30 ms, 9 calls > 8 ms; `perf-daemon --load-sync`: 4 400 calls, p99 1.46 ms, 0 errors | — | INFO |
| T1 decoding CPU (all shards) | 0.15 s | — | INFO |
| main tax `main` / `qob` | +118 ms / −0.13 ms | — | INFO |
| steady footprint / RSS; idle CPU | 110 / 183 MiB; 0.099 % | — | PASS |
| `ensure` running / cold | 194 / 546 ms | CI 900 / 1 500 ms | PASS |
| generator | 7.0 s, 12.7 MiB | — | PASS |

#### R1M
| §1.4 row (bound) | Measured | Budget | Status |
|---|---|---|---|
| Generator, realistic workspace (FS) | 82.7 s, 22.3 MiB, 1 819 MB, 3 826 089 files | ≤ 4 min, ≤ 64 MiB | PASS |
| T0 walk (FS) | harness median of 3: 2.39 s. Shipped daemon first walk: 2.42, 2.43, 3.06, 3.16 s | ≤ 3 s | PASS by the harness; **2 of 4 daemon walks over** (G2-9) |
| Reconciliation (ours) | 0.167 s (`files.changed{reconcile}`, 3 affected packages) | ≤ 1 s | PASS |
| T1 full `qob`, warm (Bazel guard) | 46.9 s (harness) | ≤ 55 s | PASS |
| T1 full `qob`, cold (Bazel guard) | 55.4 s (harness; first `qob` start 0.99 s excluded); shipped daemon 58.1 s (including the start) | ≤ 70 s | PASS |
| T1 full on `main` (Bazel guard) | harness cold 79.1 s, warm 67.8 s; shipped daemon 91.1, 87.6, 86.1 s (`root.open` → ready); perf-daemon 91.0 s | ≤ 100 s | PASS |
| **T1 daemon share (ours, any lane)** | `qob` 9.22 s. **`main` 12.68, 13.64, 12.47 s**: commit 7.7–8.7 s, plus about 0.2–0.3 s between consecutive shards × 17 | ≤ 10 s | **MISS** on `main` (G2-3) |
| T1 decoding CPU (ours, WP29) | 1.82 s (worst of 4 lanes/runs; 0.5 s / 1 M targets in the decoder); F-7 fixed | ≤ 2 s | PASS |
| Main tax `qob` (ours) | −4.5 ms (bench), +0.6 ms (harness) | ≤ 50 ms | PASS |
| Main tax `main` (Bazel guard) | +2 201 ms (bench), +2 436 ms (harness) | ≤ 3.0 s | PASS. Tooltip line now implemented (`plugin/src/ui/status.rs`; F-6 fixed; checked in code and unit tests, not visible in host mode) |
| One BUILD edit → `IndexChanged` | `qob` 0.207 s median, 0.27 s worst; `main` 2.60 s, 2.65 s worst | `qob` ≤ 1 s; `main` ≤ 3.5 s | PASS |
| `.bzl` loaded by 100 packages (`qob`) | 0.32 s | ≤ 3 s | PASS |
| Save of the 100 000-target package (`qob`) | 1.77 s, overlay growth 0.0 MB, no compaction | ≤ 5 s, ≤ 2 MB | PASS |
| Delta while a terminal build holds the main lock | 0.24 s | completes | PASS |
| T1 equal to one unsharded `kind(rule, //...)` | **1 mismatch**: the query has 1 000 002 records. The extra one is `//.bazelbsp/config:module_container`, which the T2 sync writes into the workspace. The index has 1 000 001 | 0 | see G2-10 |
| `target.search` p50 / p99 (client round trip) | perf 1.22 / 4.45; `qob` 1.23 / 4.59; `main` run 2 1.25 / 5.63; **`main` run 1 1.60 / 14.2 ms** (daemon side ≤ 15 ms, 219 of 2 000 over 5 ms; suite right after T2) | 5 / 10 ms | **MISS** in 1 of 4 runs (G2-6) |
| lookups cold / cached; complete+tree; rdeps (p99) | ≤ 0.104 / ≤ 0.224; ≤ 0.116; ≤ 0.099 ms | 5 / 1; 5; 10 ms | PASS |
| Memory peak, footprint (RSS) | shipped daemon `main` run 1: 465 (598) MiB at the full-T1 commit / during T2; run 2: 276 (455); `qob`: 300 (511); perf: 360 (493); harness warm re-index with the old generation served: 311 / 341 (591 / 538) MiB. The §1.4 condition (re-index + old generation + T2 shard at once) is not exercised by any tool | ≤ 512 MiB; RSS ≤ 640 MiB | PASS as measured (lower bounds); F-5a fixed |
| Memory steady, footprint | after T2 + suite: 214, 175, 252 MiB; 90 s later 173, 153, 162 MiB. **perf-daemon (10 s after the suite that follows the first T1, no T2): 356 MiB** | ≤ 256 MiB | **MISS** 1 of 4 (G2-4) |
| Memory steady, RSS | **429, 392, 465 MiB** after T2 + suite (396, 384, 390 MiB 60–90 s later); **523 MiB** (perf) | ≤ 320 MiB | **MISS** (G2-4) |
| Index on disk | 315 MB (harness), 375 MB (`index.stats`) | ≤ 400 MB | PASS |
| On-disk peak during the first full T1 | ≥ 641 MB (1 s samples, 4 runs) | ≤ 1.2 GB | PASS (lower bound; F-5c fixed: round 1 was ≥ 1 562 MB) |
| **Editor-class request during T2, daemon side** (dispatch → written) | `main` run 1: 2 042 calls, p99 ≤ 2.0 ms, 6 > 3 ms, 2 > 5 ms (`deadline` ×2, handler `run` 5.3–7.9 ms in `file.owners`). **`main` run 2: 1 328 calls, p99 ≤ 4.0 ms**, 17 > 3 ms, 3 > 5 ms (`deadline` ×1; one `queue` 32.6 ms, the others handler time 4.7–5.8 ms). `qob`: 368 calls, p99 ≤ 0.5 ms. Client round trip p99 10.4 / 7.9 / 9.0 ms; 31 / 11 / 6 calls > 8 ms | p99 ≤ 3 ms | **MISS** in 1 of 2 `main` runs; "T1 **and** T2" never measured (G2-5). F-2's histogram now exists |
| T2, 17 909-target scope (closure ≈ 19 121): wall time per closure target, warm | `main` run 2 36.0 s → 1.88 ms; `qob` 11.0 s → 0.58 ms. (`main` run 1, the first analysis of this scope on that server: 58.2 s → 3.04 ms) | ≤ 3 ms (warm) | PASS (warm) |
| T2 daemon peak (footprint / RSS) | 465 / 598, 247 / 455, 293 / 491 MiB | ≤ 512 / 640 MiB | PASS |
| Idle CPU | 0–0.099 % | ≤ 0.1 % | PASS |
| `ensure` running / cold | 218 / 420 ms | 300 / 500 ms | PASS |

### 5. Status of the round-1 findings
| Round 1 | Round 2 |
|---|---|
| F-1 crash loop on R1M, crash after reopen on R100k | **Fixed**: no host crash/timeout line in any run (R100k ×4, R1M ×1, reopen PASS on both) |
| F-2 editor-class latency during T2 | **Partly fixed**: histogram exists; R100k 0 `deadline`; R1M `main` still misses in 1 of 2 runs (G2-5) |
| F-3 plugin late calls (items 2, 9) | **Open** (G2-1, G2-2) |
| F-4 T1 daemon share on `main` | **Open** (G2-3): 12.5–13.6 s |
| F-5 memory / disk | peak footprint and disk peak **fixed**; RSS steady **open**, footprint steady 1 of 4 (G2-4) |
| F-6 tooltip line | **Fixed** (code + unit tests) |
| F-7 decoding CPU not measurable | **Fixed**: 1.82 s, PASS |
| F-8 v3.1 budget table | **Fixed** (v3.2 table, bound column, quiet check), but see G2-7 |
| F-9 T0 walk in the daemon | **Open** (minor): 2 of 4 over 3 s |
| F-10 scale RSS only | **Fixed** (footprint + RSS) |
| F-11 harness not idempotent | **Fixed** (no leftover probes; `WsEdits`) |
| F-12, F-13, F-15 checklist crash lines, lock of this root, BUILD dir | **Fixed** |
| F-14 failing packages | not reproduced (no broken packages in these workspaces) |
| F-16 items 1 and 8 | unchanged: not verifiable on this machine |

### 6. Findings (round 2)
Major:
- **G2-1 (plugin-daemon, WP25): calls around adoption are still late (§13.3 item 2).** R100k: the first
  `lsp_completion` after the daemon connects takes 76–184 ms in 4 of 5 runs. The in-WASM answer (14 items) comes
  first, then the switch to daemon mode (18 items). R1M: 14 of 40 calls ≥ 50 ms in the 8.6 s before the connection,
  max 503 ms. Nothing crashes any more. Evidence: `checklist-r100k*.json`, `checklist-r1m.json`; reproduce with
  `/tmp/gd-v3-gate2/tools/adopt-probe.mjs` (2 runs: clean, then 184 ms).
- **G2-2 (plugin-daemon / daemon-core): late editor results during T2 (item 9).** R1M: 6 of 916 provider calls
  ≥ 50 ms during the sync (p50 8.7 ms, p99 48 ms). R100k: 1 of 212 in one of three runs.
- **G2-3 (daemon-index / store, WP23/WP21): T1 daemon share on `main` is 12.5–13.6 s** (≤ 10 s; `qob` 9.2 s). The
  commit alone is 7.7–8.7 s. The shard gaps on `main` (the 250 ms lane pause, §5.3.2) add ≈ 4–5 s over 17 shards.
  With the pause as specified, `main` can pass only if the commit drops below ≈ 5 s.
- **G2-4 (store / daemon-core): steady memory.** RSS after T2 + suite is 392–465 MiB, and still 384–396 MiB 60–90 s
  later, against 320 MiB. Footprint after a first T1 and the suite without T2 (perf-daemon `bench rpc`) is 356 MiB,
  against 256 MiB. After T2 + suite the footprint is 175–252 MiB.
- **G2-5 (daemon-core, WP22/22b): editor-class daemon-side p99 during T2 on `main` at R1M is ≤ 4 ms in run 2**
  (≤ 3 ms). There are still 1–2 `deadline` replies per run, mostly handler time 4.7–7.9 ms in `file.owners`, plus one
  32.6 ms pool queue. No tool runs the §1.4 condition of a T1 build **and** a T2 shard at the same time
  (`bench rpc --load-sync` is T2 only, so the row stays UB-OVER/unmeasured).
- **G2-6 (store, WP21): `target.search` p99 14.2 ms in 1 of 4 R1M runs** (≤ 10 ms). The daemon-side time was in the
  handler (219 of 2 000 over 5 ms), right after a `main`-lane T2, on a quiet start.
- **G2-7 (other / e2e-tools, WP27): `bench report` merges results last-wins.** A later passing run hides an earlier
  miss (`t1_daemon_share`, `search_p99`, `footprint_steady` in the merged R1M report). The gate path
  `perf-daemon.sh --results …` needs worst-of for exact values.

Minor:
- **G2-8 (other / e2e-tools, WP31; plugin-daemon): `checklist.mjs` service checks depend on package-file
  completion.** The Issue-1 fix disabled package-file completion in large projects, so `"//` completes to nothing in
  daemon mode, and `10-cont-service` / `4-idle-reconnect` false-fail. The checklist also sets no sync scope, so on
  R100k the plugin refuses the default whole-workspace scope. For the product: in daemon mode `//` gives no
  completion at all, because only `Target` items are kept. v2.1 lists targets there.
- **G2-9 (daemon-index): T0 walk inside the shipped daemon is 3.06–3.16 s in 2 of 4 runs** (FS guard ≤ 3 s;
  harness 2.39 s). Same as F-9.
- **G2-10 (daemon-index): T1 omits the `//.bazelbsp/...` packages the sync generates.** The T2 sync writes
  `.bazelbsp/config/BUILD` with `module_container`. Bazel's `//...` includes it and the index does not, so the
  harness `cmp` reports 1 mismatch. Decide whether this is intended. If it is, exclude it in the comparison.
- **G2-11 (other): items 1 and 8 of §13.3 remain unverifiable on this machine** (host mode, no SSH host).

Reproduce: `/tmp/gd-v3-gate2/tools/`: `scale.sh` (e2e `--gen` run with a footprint sampler and a per-second
`status.daemon.latency` poller; `TAIL=s` keeps sampling after the run), `latwin.py` (daemon-side editor latency over
the sync window), `harness.sh`, `quiet.sh`, `checklist-p.mjs`, `adopt-probe.mjs`, `sync-probe.mjs`.

## Round 3 (2026-12-07, after the round-2 fixes): **NOT GREEN**

Verifier: one agent, alone on the reference machine (same hardware, Bazel 8.2.0, `openidea-server
0.1.58-nightly.20261205`, host mode). Budgets: §1.4 as re-baselined in v3.2 (§17). Private `CARGO_TARGET_DIR=target/gate3`;
Bazel only under `--output_user_root`s in `/tmp/gd-v3-gate3/…`. All Bazel servers and daemons were shut down, and the
output roots, daemon state directories, workspace copies and the target dir were deleted afterwards. No new output base
appeared under `/private/var/tmp/_bazel_sirius` (listing compared before and after). Quiet-machine rule: every Ref run
started at a 1-minute load of 1.82–1.99 (`quiet.sh`). Memory is the physical footprint (`footprint`, sampled every
0.5 s), with RSS next to it. Evidence (logs, TSVs, JSON, daemon logs, per-second `status.daemon.latency` readings) is in
`/tmp/gd-v3-gate3/evidence/`; tools are in `/tmp/gd-v3-gate3/tools/`. The generated workspaces stay in
`/tmp/gd-v3-gate3/perf/`.

### Verdict by gate step

| Step | Result |
|---|---|
| 1. `check.sh --all`, `build-plugin.sh` | **PASS**: policy greps, fmt, clippy native + wasm32-wasip2, 2 034 tests passed / 0 failed / 75 ignored, check-third-party 0 errors (6 min 12 s). `plugin.wasm` 6 949 578 bytes (6.63 of 12 MiB). Nothing needed fixing |
| 2. `e2e-daemon.sh all` | **PASS**: 4/4 scenarios, 31 PASS + 1 SKIP (ws-minimal owns no model files), including index-after-sync with analysed targets on both fixtures. No errors in the daemon logs |
| 3. §13.3 checklist, real nightly | **FAIL** on R1M: item 9 (late results during T2) in 2 of 2 runs, item 2 (late calls around adoption) in 1 of 2 runs. R100k passes every item that can run here. Items 1 and 8 cannot be verified here |
| 4. Ref R100k + R1M | **FAIL** on **ours** rows: T1 daemon share on `main`, steady memory (RSS in every run, footprint in 1 of 5), and the editor-class daemon-side p99 during T2 on `main` |

### 1. Checks
`CARGO_FLAGS="--offline --locked" scripts/check.sh --all`: OK on the first run. `scripts/build-plugin.sh`: OK.

### 2. Daemon e2e against the v2.1 goldens
`scripts/e2e-daemon.sh --work /tmp/gd-v3-gate3/e2e --output-user-root … --repository-cache <clone of the warm cache> all`
(3 min 41 s):

| Check | ws-multilang | ws-minimal |
|---|---|---|
| hello, first T1 | PASS (30 targets, 13.4 s) | PASS (25 targets, 6.6 s) |
| index (T1) vs golden | PASS | PASS |
| sync, sync diagnostics | PASS (38.5 s) | PASS (6.4 s) |
| model files + ownership, aspect files | PASS | PASS |
| run configurations | PASS (19 + 1 out of scope) | PASS (11 + 4) |
| **index after sync (aspect summaries, analysed targets)** | PASS | PASS |
| broken-target build: exit + diagnostics | PASS | PASS |
| reopen: served at once, no re-index, sync state, run configurations, ownership | PASS (5/5) | PASS (4/4, ownership SKIP: no owned files) |

### 3. §13.3 runtime checklist (real nightly, host mode)
This round used the shipped `tools/daemon-e2e/runtime/checklist.mjs` with its new `--scope` option. The private copy
from round 2 was not needed (G2-8 fixed). The plugin is `plugin/` with the fresh wasm, and the daemon binaries come from
the same tree (profile `daemon`), so the build ids match.
- R100k: a copy of R100k-realistic with scope `analytics`.
- R1M: the generated workspace with scope `ads/{api,backend,client,common}` (17 909 targets, closure ≈ 19 121).
- R1M run b: a second run of the phases `install,ensure,editor,sync`, with a fresh user HOME and a cold Bazel server.

| # | Item | R100k | R1M |
|---|---|---|---|
| 1 | approval page | SKIP (host mode). Package accepted; `process:` pinned to `<bin>/gleisdreieck-daemon` | same |
| 2 | `ensure` from the tick, detach, survive the group kill, no call blocked | detached (ppid 1, own group, no launcher left), connected after 1.1 s; 20 calls, max 20 ms: PASS. `adopt-probe.mjs` ×3 (daemon stopped first, 162 calls each): **0 provider calls ≥ 50 ms**, max 36 ms (round 2: 76–184 ms in 4 of 5) | run a: connected after 1.4 s, 16 calls, max 34 ms: PASS. **Run b: FAIL**, 5 of 28 calls ≥ 50 ms (`plugin_language_visuals` 393 ms, `lsp_completion` 196/164 ms, `lsp_hover` 178/66 ms); connected after 2.5 s. No crash line in either run |
| 3 | close → daemon runs; reopen → reconnect, no re-index | PASS (same pid, `built_at_ms` unchanged, no T1 lines, no crash; connected after 0.57 s) | PASS (0.58 s) |
| 4 | idle > 5 min → reconnect + resume | PASS ("reclaimed after 301.5 s idle"; 0.70 s, same pid, 18 index items) | PASS (303.7 s; 1.63 s, same pid, 24 items) |
| 5 | engine upgraded during a sync → re-exec at idle, same pid | PASS (8.2 s) | PASS (61.0 s) |
| 6 | launcher replaced → `PinChanged` text | PASS (exact text) | PASS |
| 7 | plugin first, daemon later → `Unpinned` text; re-selection fixes it | PASS (exact text + [Open permissions]; daemon for this root after re-selection, no other daemon alive) | not run (not scale-dependent) |
| 8 | remote project over SSH | SKIP: no SSH host | — |
| 9 | zero late editor results, also during T2 | idle 0/160 (p99 17 ms). During sync: **0/256** (p99 30 ms, max 47 ms): PASS | idle 0/160 (p99 15 ms): PASS. **During sync: FAIL** in both runs: a 18/1 084 (p50 8.0 ms, p99 66 ms, max 126 ms); b 7/912 (p50 9.5 ms, p99 46 ms, max 98 ms). Slow calls are `lsp_completion`, `lsp_hover`, `plugin_language_visuals`, and also the host-only `doc_edit` (55/59 ms) |
| 10 | `kill -STOP` 30 s while typing; `CONT` | PASS (756 calls, p99 11.6 ms, no trap; service again, 18 items) | PASS (756 calls, p99 11.1 ms; 24 items) |

During both R1M sync windows the daemon side was within or near its budget. Run a: editor n = 302, p99 ≤ 2.5 ms,
0 > 5 ms. Run b: n = 270, p99 ≤ 4 ms, 1 > 5 ms (`label.resolve` 7.2 ms). So the ≥ 50 ms results come from the
plugin/host path, not the daemon. During the sync the median provider call sits at the plugin's fixed 8 ms read budget
(idle: 1.2–1.6 ms). The host's own file index of the 3.8 M-file workspace had finished before the sync started
(server.log), so it does not explain the late calls.

Caveat for R1M run a: three idle daemons from an `ensure` timing probe were still alive (0 % CPU, ≈ 250 MiB RSS each)
until about the middle of the run. Run b had none, and it confirms the item-9 failure.

### 4. Ref numbers against the re-baselined §1.4
Sources:
- `perf-daemon.sh --bazel --daemon --load-sync` at R100k (CI mode) and R1M (ref; the generator ran fresh);
- the WP23 harness `tests/index/perf.rs`: `qob` with `t0,t1,warm,cmp,tax,incr,bzl,huge,lock,reconcile,steady`, and
  `main` with `t1,warm,tax,incr`;
- `e2e-daemon.sh --gen` scale runs of the shipped daemon on R1M with the 17 909-target scope: `main` ×3 (run 3 without
  the per-second `status` poller, read from the daemon log's 60 s latency lines instead) and `separate` ×1
  (`daemon.toml`);
- one R100k scale run with the whole workspace as scope;
- the new `tests/editor_probe.rs` with `GD_PROBE_T1_CHURN` (the "T1 build **and** T2 shard" condition), twice on `main`.

`bench report` over all R1M results files (`report-R1M-merged.txt`) now gates with the worst value and lists every value
(G2-7 fixed). It agrees with the statuses below. One exception is `rss_steady`, where it picks up the harness's
in-process value (see G3-7).

#### R100k
| Metric | Measured | Budget | Status |
|---|---|---|---|
| first full T1 (`main`), `root.open` → `t1_complete` | 14.7 s (scale); daemon share 0.97–0.99 s | — | — |
| T2 full scope, 98 489 targets, closure ≈ 101 840 | 36.1 s | ≤ 60 s | PASS |
| daemon peak during T2: footprint / RSS | 151 / 180 MiB | ≤ 512 MiB | PASS |
| `target.search` p50 / p99 | 0.44–0.45 / 1.58–1.60 ms | (5 / 10 ms at R1M) | PASS |
| lookups cold / cached; complete+tree; rdeps (p99) | ≤ 0.057 / ≤ 0.050; ≤ 0.108; ≤ 0.096 ms | 5 / 1; 5; 10 ms | PASS |
| editor probe during T2, **daemon side** (dispatch → written) | 1 292 calls: p99 ≤ 0.75 ms, 1 > 3 ms, **0 > 5 ms, 0 `deadline`** | p99 ≤ 3 ms | PASS |
| same, client round trip | p99 6.68 ms, max 12.3 ms, 8 calls > 8 ms; `bench rpc --load-sync`: 6 300 calls, p99 ≤ 0.76 ms, 0 errors | — | INFO |
| T1 decoding CPU / main tax `main` / `qob` | 0.15 s / +125 ms / −5.3 ms | — | INFO |
| steady footprint / RSS; idle CPU | 92 / 117 MiB (perf), 103 / 176 MiB (after T2 + suite); idle CPU 0 % (perf). The scale run's 0.20 % includes the gate's own `status` poller, which calls once a second | — | PASS |
| `ensure` running / cold | 217 / 440 ms | CI 900 / 1 500 ms | PASS |
| generator | 6.7 s, 14.1 MiB | — | PASS |

#### R1M
| §1.4 row (bound) | Measured | Budget | Status |
|---|---|---|---|
| Generator, realistic workspace (FS) | 84.5 s, 21.9 MiB, 3 826 089 files | ≤ 4 min, ≤ 64 MiB | PASS |
| T0 walk (FS) | harness median of 3: 2.35 s. Shipped daemon, first walk: 2.40, 2.41, 2.42, 2.40, 2.40 s | ≤ 3 s | PASS (G2-9 fixed) |
| Reconciliation (ours) | 0.164 s (`files.changed{reconcile}`, 3 affected packages; no git in the generated workspace, so the git paths were not exercised) | ≤ 1 s | PASS |
| T1 full `qob`, warm (Bazel guard) | 46.1 s (harness) | ≤ 55 s | PASS |
| T1 full `qob`, cold (Bazel guard) | 52.8 s (harness; first `qob` start 1.02 s excluded); shipped daemon 57.8 s, including T0 and the `qob` start | ≤ 70 s | PASS |
| T1 full on `main` (Bazel guard) | harness cold 77.3 s, warm 67.2 s; shipped daemon 86.8, 84.8, 85.4 s (`root.open` → ready) | ≤ 100 s | PASS |
| **T1 daemon share (ours, any lane)** | `qob` 9.18 s. **`main` 12.59, 12.55, 12.65 s (scale), 13.00 s (perf)**: commit 7.7–8.1 s, plus ≈ 0.3 s between consecutive shards × 17 (indexer itself 41–64 ms in total) | ≤ 10 s | **MISS** on `main` (G3-1) |
| T1 decoding CPU (ours, WP29) | 1.78 s | ≤ 2 s | PASS |
| Main tax `qob` (ours) | −0.73 ms (bench), +0.45 ms (harness) | ≤ 50 ms | PASS |
| Main tax `main` (Bazel guard) | +2 215 ms (bench), +2 410 ms (harness, 69 → 2 479 ms) | ≤ 3.0 s | PASS |
| One BUILD edit → `IndexChanged` | `qob` 0.196 s median, 0.22 s worst; `main` 2.55 s median, 2.59 s worst | `qob` ≤ 1 s; `main` ≤ 3.5 s | PASS |
| `.bzl` loaded by 100 packages (`qob`) | 0.30 s | ≤ 3 s | PASS |
| Save of the 100 000-target package (`qob`) | 1.78 s, overlay growth 0.0 MB, no compaction | ≤ 5 s, ≤ 2 MB | PASS |
| Delta while a terminal build holds the main lock | 0.20 s | completes | PASS |
| T1 equal to one unsharded `kind(rule, //...)` | 0 missing, 0 differing of 1 000 001 (`.bazelbsp` excluded by design) | 0 | PASS (G2-10 closed) |
| `target.search` p50 / p99 (client round trip) | worst of 5 runs 1.24 / 6.10 ms (p99 6.10, 5.37, 5.47, 5.98, 4.65) | 5 / 10 ms | PASS (G2-6 not reproduced) |
| lookups cold / cached; complete+tree; rdeps (p99) | ≤ 0.065 / ≤ 0.039; ≤ 0.104; ≤ 0.088 ms | 5 / 1; 5; 10 ms | PASS |
| Index on disk | 375 MB (`index.stats`), 315 MB (harness) | ≤ 400 MB | PASS |
| On-disk peak during the first full T1 | ≥ 672 MB (1 s samples) | ≤ 1.2 GB | PASS (lower bound) |
| Memory peak, footprint (RSS) | shipped daemon: `main` 274 (434), 294 (484), 397 (557) MiB; `qob` 314 (508); perf 278 (473). Harness, test process: `qob` cold 319 (549), warm with the old generation served 283 (565); `main` 244 (437), 263 (484). No tool runs the full §1.4 condition (re-index + old generation + T2 shard at once) | ≤ 512 MiB; RSS ≤ 640 MiB | PASS as measured (lower bounds) |
| **Memory steady, footprint** | after T2 + suite: 169, 183, 216 (`main`), 254 (`qob`) MiB; 90 s later: 146, 155, 161 MiB. **perf-daemon (10 s after the suite that follows the first T1, no T2): 313 MiB**. Harness `steady` (index reopened in the process that just built T1): 269 MiB | ≤ 256 MiB | **MISS** (perf 313; G3-2) |
| **Memory steady, RSS** | **389, 406, 429, 465 MiB** after T2 + suite; **381–394 MiB** 90 s later; **523 MiB** (perf) | ≤ 320 MiB | **MISS** (G3-2) |
| **Editor-class request during T2 on `main`, daemon side** (dispatch → written) | run 1: 1 580 calls, **p99 ≤ 5 ms**, 35 > 3 ms, 8 > 5 ms, 1 `deadline`; run 2: 1 284 calls, **p99 ≤ 4 ms**, 24 > 3 ms, 4 > 5 ms, 1 `deadline`; run 3 (no poller, daemon log): 1 216 calls, **p99 ≤ 4 ms**, 20 > 3 ms, 3 > 5 ms. Every slow sample in run 3 is handler time of `file.owners` (`run` 3.1–6.8 ms; `queue` ≤ 1.3 ms, `write` ≤ 1.5 ms). `qob`: 386 calls, p99 ≤ 0.75 ms, 0 > 3 ms | p99 ≤ 3 ms | **MISS** on `main` in 3 of 3 runs (G3-3) |
| Editor-class request while a T1 build **and** a T2 shard run (`editor_probe`, `GD_PROBE_T1_CHURN`, `main`) | churn 10: 506 calls, 1 T1 generation committed inside the T2 window, daemon p99 ≤ 0.2 ms, 0 > 3 ms; churn 20 with a cold Bazel server: 382 calls, 1 generation, p99 ≤ 0.2 ms, 0 > 3 ms (client p99 3.4–3.5 ms) | p99 ≤ 3 ms | PASS (T2 was warm: 11.8–15.3 s) |
| T2, 17 909-target scope (closure ≈ 19 121): wall time per closure target | `main` 42.4 s → 2.22 ms (first analysis on that server), 35.6 s → 1.86 ms, 36.3 s → 1.90 ms; `qob` 11.0 s → 0.58 ms | ≤ 3 ms (warm) | PASS |
| T2 daemon peak (footprint / RSS) | 220 / 434, 294 / 484, 397 / 557, 314 / 490 MiB | ≤ 512 / 640 MiB | PASS |
| Idle CPU | 0.099 % (perf), 0–0.100 % (scale) | ≤ 0.1 % | PASS (at the `ps` resolution: 10 ms over 10 s) |
| `ensure` running / cold | 143 ms / **655 ms** in `perf-daemon.sh` (the first exec of a freshly built engine, right after the Bazel step; end load 17.7). Re-measured on a quiet machine with fresh HOMEs: 449, 49, 105 ms cold; 5–11 ms running | 300 / 500 ms | PASS on the quiet re-measure; see G3-6 |
| Index open after restart; T3 one file; P0 wait | not measured by any gate tool (perf-daemon: PENDING) | ≤ 1 s; ≤ 1.5 s; CI | not verified this round |

### 5. Status of the round-2 findings
| Round 2 | Round 3 |
|---|---|
| G2-1 late calls around adoption (item 2) | **Fixed on R100k** (checklist + 3 probes: max 36 ms). **Open on R1M**: 1 of 2 runs has 5 calls ≥ 50 ms, max 393 ms (G3-4) |
| G2-2 late results during T2 (item 9) | **Fixed on R100k** (0/256; the §1.4 plugin row). **Open on R1M**: 18/1 084 and 7/912 (G3-4) |
| G2-3 T1 daemon share on `main` | **Open** (G3-1): 12.55–13.0 s, unchanged (deferred by the owner) |
| G2-4 steady memory | **Open** (G3-2). The `MallocSpaceEfficient=1` mitigation from the store report is not in the tree (no hit for `MallocSpaceEfficient`/`MallocLargeCache` in `crates/`, `tools/`, `scripts/`) |
| G2-5 editor daemon-side p99 on `main` | **Open** (G3-3): p99 ≤ 4–5 ms in 3 of 3 runs. The T1 + T2 condition now has a tool and passes |
| G2-6 search p99 | **Not reproduced**: ≤ 6.1 ms in 5 runs |
| G2-7 bench merge last-wins | **Fixed**: worst of N, with all values in the note |
| G2-8 checklist service checks and scope | **Fixed**: the shipped checklist ran unmodified with `--scope`; `10-cont-service` and `4-idle-reconnect` pass |
| G2-9 T0 walk in the daemon | **Fixed**: 2.40–2.42 s in 5 runs |
| G2-10 `.bazelbsp` in the T1 comparison | **Closed**: excluded by design in the harness; 0 mismatches |
| G2-11 items 1 and 8 | unchanged: not verifiable on this machine |

### 6. Findings (round 3)
Major:
- **G3-1 (daemon-index / store, WP23/WP21): the T1 daemon share on `main` is 12.55–13.0 s** (≤ 10 s; `qob` 9.18 s).
  The commit (`commit_base`, single-threaded) takes 7.7–8.1 s in every run, and the 17 shard gaps add ≈ 0.3 s each (the
  250 ms lane pause plus ≈ 50 ms). The indexer's own time between shards is 41–64 ms in total. This matches the
  deferral in the WP23 fix report: the commit has to drop to ≈ 4.5 s or less, or overlap with the shards.
- **G3-2 (daemon-core (process environment) / store): steady memory at R1M.** RSS after T2 + suite is 389–465 MiB,
  still 381–394 MiB 90 s later, against 320 MiB. The perf-daemon steady footprint (first T1 + suite, no T2) is 313 MiB,
  against 256 MiB. The `qob` run is at 254 MiB. The store report's root cause is the allocator keeping freed large
  blocks, and its fix is `MallocSpaceEfficient=1` in the daemon's environment (measured there: 111 MiB footprint /
  260 MiB RSS). That fix has not been applied.
- **G3-3 (store / daemon-index: the `file.owners` handler): editor-class daemon-side p99 during T2 on `main` at R1M is
  ≤ 4–5 ms in 3 of 3 runs** (≤ 3 ms). There are 3–8 calls > 5 ms per run and one `deadline` in 2 runs. The run without
  the gate's `status` poller misses the same way, so the poller does not cause it. Every slow sample is handler `run`
  time of `file.owners` (`executables: true`), 3.1–6.8 ms. Queue and write time are fixed (≤ 1.5 ms), which confirms
  the daemon-core fix. The misses happen during the first T2 analysis right after the first full T1. The churn probe
  (T1 + T2 on a warmed index) has p99 ≤ 0.2 ms.
- **G3-4 (plugin-daemon, WP25/WP26): late editor results on R1M (§13.3 items 2 and 9).** Item 9 fails in 2 of 2 runs:
  18/1 084 and 7/912 provider calls ≥ 50 ms, max 126 ms. During the sync the median provider call is 8–9.5 ms (the
  plugin's fixed read budget), against 1.2–1.6 ms idle. The daemon side was p99 ≤ 2.5–4 ms in the same windows, so the
  time is spent on the plugin/host path. The host-only `doc_edit` also reached 55–59 ms, so some of it is CPU
  contention with Bazel analysis. Item 2 fails in 1 of 2 R1M runs: 5 of 28 calls ≥ 50 ms, max 393 ms
  (`plugin_language_visuals`), before the connection at 2.5 s. This matches the open case of the adoption fix report
  ("one case needs a hook in another area"). R100k, the scale of the §1.4 plugin row, passes both items.

Minor:
- **G3-5 (other / e2e-tools): no gate tool writes the daemon-side editor latency into the results.** `bench report`
  shows `editor_under_load_p99` as UB-OVER (client round trip). `editor_probe.rs` prints the daemon-side histogram
  but writes no TSV, and the scale TSV records only round trips. The daemon-side figures above come from
  `latwin.py`/the daemon log and were applied by hand.
- **G3-6 (other / e2e-tools, WP27): `perf-daemon.sh` measures `ensure_cold` as the first exec of a freshly built engine,
  right after the Bazel step.** That gave 655 ms (MISS, against 500 ms). A quiet re-measure gave 449, 49 and 105 ms. The
  first launch of a new binary also pays for the macOS code-signature check. Measure it before `--bazel`, or after one
  warm-up exec.
- **G3-7 (other, WP23 harness): the harness `steady` step measures the process that just built T1** (footprint 269 /
  RSS 551 MiB), not a fresh daemon. The merged `bench report` therefore gates `rss_steady` on that value. Emit it under
  its own id, or reopen in a fresh process.
- **G3-8 (other): items 1 and 8 of §13.3 remain unverifiable on this machine** (host mode, no SSH host). Index open
  after a restart, T3 one-file and the P0 wait rows are not measured by any gate tool. The git paths of
  reconciliation are not exercised, because the generated workspace has no `.git`. The harness note still says
  "status with pathspecs".

Reproduce: `/tmp/gd-v3-gate3/tools/` contains:
- `scale.sh`: an e2e `--gen` run with a footprint sampler and a per-second `status.daemon.latency` poller. `NOPOLL=1`
  turns the poller off, and `TAIL=s` keeps sampling after the run;
- `latwin.py`, `share.py`, `harness.sh`, `quiet.sh`, `adopt-probe.mjs`, `sync-probe.mjs` and `fpsample.sh`.

The R1M checklist runs are `node tools/daemon-e2e/runtime/checklist.mjs --ws <R1M> --scope
ads/api,ads/backend,ads/client,ads/common …`. The T1 + T2 probe is `GD_PROBE_SOCKET=… GD_PROBE_WS=… GD_PROBE_LANE=main
GD_PROBE_T1_CHURN=10|20 cargo test --profile daemon -p gd-daemon --test editor_probe -- --ignored --nocapture`.
