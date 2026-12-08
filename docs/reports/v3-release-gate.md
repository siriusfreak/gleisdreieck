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

## Round 4 (2026-12-07/08, after the round-3 fixes): **NOT GREEN**

Verifier: one agent, alone on the reference machine (same hardware, Bazel 8.2.0, `openidea-server
0.1.58-nightly.20261205`, host mode). Budgets: §1.4 as re-baselined in v3.2 (§17). I used a private
`CARGO_TARGET_DIR=target/gate4` and ran Bazel only under output roots in `/tmp/gd-perf-gate4/…`. The R1M (seed 1,
3 826 089 files) and R100k workspaces were generated fresh in that directory. They were not taken from
`/tmp/gd-v3-gate3/perf`.

Afterwards I shut down every Bazel server and daemon. I deleted the output roots, daemon state and user HOMEs,
workspaces, the repository-cache clone and the target dir. No new output base appeared under
`/private/var/tmp/_bazel_sirius`: I compared the listing before and after.

Quiet-machine rule: every Ref run and every checklist run started at a 1-minute load of 1.77–2.00. The tool was
`quiet.sh`; `perf-daemon.sh` ran with `--quiet-wait`. One exception is listed under R100k.

Evidence is in `/tmp/gd-perf-gate4/ev/`: logs, TSVs, JSON, daemon and host logs, `run-ref.log` with the load at each
start, and the merged `report-R1M-merged.txt`. The tools are in `/tmp/gd-perf-gate4/tools/`: the round-3 tools with
paths changed, `run-ref.sh` (the sequence), `pfp.py` and `shim/footprint`.

**Tooling note: `footprint` hung system-wide during this round.** Every call blocked, including `sample`. Stale
`footprint` processes from an earlier fix loop (`fp-loop.sh perf_owners_ref`, 1.5–2.5 h old, targeting dead pids)
were still alive. I killed them, but the tool stayed hung. `bench` then falls back to RSS (labelled), and that happened
in the first R100k run.

Every later run had a `footprint` shim first on `PATH` (`tools/shim/footprint` → `pfp.py`). The shim prints the same
fields read directly from `proc_pid_rusage(RUSAGE_INFO_V4)`: `ri_phys_footprint` and `ri_lifetime_max_phys_footprint`.
That is exactly the rule-2 figure, and it agrees with the daemon's own `memory:` log lines (for example, footprint
87 MiB / RSS 344 MiB in both).

The first WP23 harness `qob` run started before the shim printed the `Footprint:` line the harness parses. Its
"physical footprint" values are therefore RSS (see G4-6).

### Verdict by gate step

| Step | Result |
|---|---|
| 1. `check.sh --all`, `build-plugin.sh` | **PASS**: policy greps, fmt, clippy native + wasm32-wasip2, 2 062 tests passed / 0 failed / 83 ignored, check-third-party 0 errors (6 min 25 s). `plugin.wasm` 6 992 253 bytes (6.67 of 12 MiB) |
| 2. `e2e-daemon.sh all` | **PASS**: 4/4 scenarios, 31 PASS + 1 SKIP (ws-minimal owns no model files), 3 min 41 s |
| 3. §13.3 checklist, real nightly | **FAIL** on R1M: item 9 (late results during T2) in **2 of 3 runs**. Item 2 passes in 3 of 3 R1M runs. R100k passes every item that can run here, including item 7. Items 1 and 8 cannot be verified here |
| 4. Ref R100k + R1M | **FAIL** on **ours** rows: steady RSS at R1M (every run), and the editor-class daemon-side p99 during T2 on `main` (1 of 4 scale runs). The T1 daemon share (G3-1) and the steady footprint (G3-2, footprint part) now pass |

### 1. Checks
`CARGO_FLAGS="--offline --locked" scripts/check.sh --all`: OK on the first run (`check-all.log`). `scripts/build-plugin.sh`:
OK.

### 2. Daemon e2e against the v2.1 goldens
`scripts/e2e-daemon.sh --work /tmp/gd-perf-gate4/e2e --output-user-root … --repository-cache <APFS clone of the warm
cache> all`: every check of round 3 passes again.
- ws-multilang: first T1 30 targets in 13.9 s, sync 36.8 s, 19 + 1 run configurations, reopen 5/5.
- ws-minimal: first T1 25 targets in 6.7 s, sync 5.2 s, reopen 4/4 + 1 SKIP.
- index after sync, broken-target build exit + diagnostics, model files, aspect files: PASS on both fixtures.

### 3. §13.3 runtime checklist (real nightly, host mode)
The shipped `tools/daemon-e2e/runtime/checklist.mjs` ran with the fresh `plugin/` (plugin.wasm from step 1). Each run
had a fresh copy of the daemon-profile launcher + engine (same build id) and a fresh user HOME, and every Bazel server
was shut down before it.
- R1M: scope `ads/{api,backend,client,common}` (17 909 targets, closure ≈ 19 121). Run a ran all phases; runs b and c
  ran `install,ensure,editor,sync` from a cold Bazel server.
- R100k: a copy of R100k-realistic with scope `analytics`, all phases, plus `unpinned` with its own server.

| # | Item | R100k | R1M |
|---|---|---|---|
| 1 | approval page | SKIP (host mode). Package accepted; `process:` pinned to `<bin>/gleisdreieck-daemon` | same (3 runs) |
| 2 | `ensure` from the tick, detach, survive the group kill, no call blocked | detached (ppid 1, own group, no launcher left), connected after 1.08 s; 20 calls, max 20.4 ms: PASS | **PASS in 3 of 3**: a 24 calls, max 26.0 ms, connected 1.75 s; b 20 calls, max 21.0 ms, 1.76 s; c 24 provider calls, max < 50 ms (the one ≥ 50 ms call was the host-only `doc_edit`, 55 ms), 1.56 s. No crash line (round 3: run b 5 of 28 ≥ 50 ms) |
| 3 | close → daemon runs; reopen → reconnect, no re-index | PASS (same pid, `built_at_ms` unchanged, no T1 lines, no crash) | PASS (run a) |
| 4 | idle > 5 min → reconnect + resume | PASS ("reclaimed after 302.8 s idle"; 0.55 s, same pid, 18 items) | PASS (301.9 s; 0.42 s, same pid, 24 items) |
| 5 | engine upgraded during a sync → re-exec at idle, same pid | PASS (10.0 s) | PASS (59.5 s) |
| 6 | launcher replaced → `PinChanged` text | PASS (exact text) | PASS |
| 7 | plugin first, daemon later → `Unpinned` text; re-selection fixes it | PASS (exact text + [Open permissions]; daemon for this root after re-selection, no crash) | not run (not scale-dependent) |
| 8 | remote project over SSH | SKIP: no SSH host | — |
| 9 | zero late editor results, also during T2 | idle 0/160 (p99 5.8 ms). During sync: **0/312** (p50 1.0 ms, p99 19.3 ms, max 25.9 ms): PASS | idle 0/160 in 3 of 3 (p99 5.1–5.7 ms). **During sync: FAIL in 2 of 3**: a **0/996** (p50 5.5, p99 27.3, max 49.9 ms): PASS; b **2/980** (p50 4.8, p99 33.1, max 79.9 ms: `lsp_completion` 58/76 ms; host-only `doc_edit` 80/53 ms); c **5/944** (p50 4.7, p99 44.1, max 186 ms: `plugin_language_visuals` 74/84, `lsp_completion` 57/54/65 ms; host-only `doc_edit` 186 ms) |
| 10 | `kill -STOP` 30 s while typing; `CONT` | PASS (752 calls, p99 11.4 ms, no trap; service again, 18 items) | PASS (760 calls, p99 8.5 ms; 24 items) |

**Where the late R1M calls come from.** The plugin's new per-call profile (`plugin/src/prof.rs`, debug lines in the
host log) shows the plugin's own time per call. The largest plugin call in each run's 10 s summaries:

| Run | Largest plugin call | Calls ≥ 25 ms |
|---|---|---|
| R1M b | 26.2 ms | 1 (`injections`) |
| R1M c | 19.5 ms | 0 |
| R100k | 16.0 ms | 0 |

During the sync windows the editor providers (`completion`, `hover`, `gutter_actions`, `injections`) took at most
14.4 ms per call in run c, and 0.3–0.6 ms on average. So the plugin's provider time is now small (round 3: median
provider call 8–9.5 ms, now 4.7–5.5 ms). The 54–84 ms round trips of b and c are spent in the host, outside the
plugin call. The host-only `doc_edit`, which never enters the plugin, reached 80 ms and 186 ms in the same windows.
This is CPU contention with Bazel analysis on the host side. Run a passed with a maximum of 49.9 ms, 0.1 ms under the
soft deadline.

### 4. Ref numbers against the re-baselined §1.4
Sources:
- `perf-daemon.sh --bazel --daemon --load-sync` at R100k (CI mode, 2 runs) and R1M (ref). For R1M the generator ran
  first on its own (quiet start), then the scope `.bazelproject` was written and the measured run reused the
  workspace;
- `e2e-daemon.sh --gen` scale runs of the shipped daemon on R1M with the 17 909-target scope: `main` ×4 (run 4 without
  the per-second `status` poller) and `separate` ×1 (`daemon.toml [settings] query_server`). There was also one R100k
  scale run with the whole workspace as scope;
- the WP23 harness `tests/index/perf.rs`: `qob` with
  `t0,t1,warm,cmp,tax,incr,bzl,huge,lock,reconcile,steady`, `main` with `t1,warm,tax,incr`, and two `qob` re-runs
  (`t1,warm`; `t1,steady,warm`) with a working footprint;
- `tests/editor_probe.rs` with `GD_PROBE_T1_CHURN=10` (T1 build **and** T2 shard) on `main`.

The new tooling now writes the daemon-side editor row (`editor_under_load_p99` from the `status.daemon.latency`
window), `ensure_*` before the Bazel steps, and harness steady values as INFO. G3-5, G3-6 and G3-7 are fixed.

`bench report` over all R1M results (`report-R1M-merged.txt`): 27 pass, 4 miss. The misses are:
- `rss_steady` 371 MiB;
- `editor_under_load_p99` 4 ms;
- `footprint_peak` / `rss_peak`, taken from the first harness `qob` run: test-process RSS 656 MiB, mislabelled as
  footprint (G4-6).

#### R100k
| Metric | Measured | Budget | Status |
|---|---|---|---|
| first full T1 (`main`), `root.open` → `t1_complete` | 9.1 s (scale), 14.8 s (perf); daemon share 0.69–0.94 s | — | — |
| T2 full scope, 98 489 targets, closure ≈ 101 840 | 33.8 s | ≤ 60 s | PASS |
| daemon peak during T2: footprint / RSS | 43 / 157 MiB (run peak 63 / 150 MiB) | ≤ 512 MiB | PASS |
| `target.search` p50 / p99 | 0.44–0.45 / 1.61–1.63 ms | (5 / 10 ms at R1M) | PASS |
| lookups cold / cached; complete+tree; rdeps (p99) | 0.032 / 0.032; 0.074; 0.084 ms | 5 / 1; 5; 10 ms | PASS |
| editor-class during T2, **daemon side** | scale: 1 160 calls, p99 ≤ 0.5 ms, 2 > 3 ms, 1 > 5 ms; perf: 4 200 calls, p99 ≤ 0.2 ms, 0 > 3 ms | p99 ≤ 3 ms | PASS |
| steady footprint / RSS; idle CPU | 14 / 26 MiB (perf, 3 phases); 17 / 150 MiB after T2 + suite; idle CPU ≤ 0.0997 % | — | PASS |
| `ensure` running / cold | 15 / 88 ms (run 1), cold 72 ms (run 2); first exec 533 ms (INFO) | CI 900 / 1 500 ms | PASS |
| generator; main tax `main` / `qob`; decoding CPU | 6.5 s, 14.0 MiB; +117 / +0.23 ms; 0.15 s | — | PASS / INFO |

Two caveats on R100k:
- Perf run 1 passed `quiet.sh` at load 1.97, but its own check after a cargo rebuild read 3.98. `perf-daemon` exports
  `CARGO_PROFILE_RELEASE_STRIP=false`, which changes the release profile and so triggered the rebuild. It also fell
  back to RSS (the `footprint` hang). This is CI mode, and every row passes.
- Run 2 started at load 1.91. It reused run 1's index, so its T1 row (0.001 s) is not a T1 measurement. Its steady
  and `ensure` rows are valid.

#### R1M
| §1.4 row (bound) | Measured | Budget | Status |
|---|---|---|---|
| Generator, realistic workspace (FS) | 83.3 s, 21.1 MiB, 3 826 089 files | ≤ 4 min, ≤ 64 MiB | PASS |
| T0 walk (FS) | harness median of 3: 2.33 s. Shipped daemon, first walk: 2.38, 2.39, 2.41, 2.40, 2.38, 2.36 s | ≤ 3 s | PASS |
| Reconciliation (ours) | 0.162 s (3 affected packages; no git in the generated workspace) | ≤ 1 s | PASS |
| T1 full `qob`, warm (Bazel guard) | 41.5, 41.9, 41.2 s (harness) | ≤ 55 s | PASS |
| T1 full `qob`, cold (Bazel guard) | 48.1, 48.8, 48.7 s (harness); shipped daemon 50.9 s, including T0 and the `qob` start | ≤ 70 s | PASS |
| T1 full on `main` (Bazel guard) | harness cold 72.2 s, warm 61.4 s; shipped daemon 87.7, 79.4, 80.3, 82.3 s; perf 79.6 s | ≤ 100 s | PASS |
| **T1 daemon share (ours, any lane)** | **`main` 7.67, 7.79, 7.58, 7.73 s (scale), 8.12 s (perf)**; `qob` 4.08 s. Commit 2.87–3.32 s (`qob` 2.58 s), was 7.7–8.1 s; indexer 43–48 ms between shards; the ≈ 0.3 s × 17 gaps are unchanged | ≤ 10 s | **PASS** (G3-1 fixed) |
| T1 decoding CPU (ours, WP29) | 1.81 s (worst of 4) | ≤ 2 s | PASS |
| Main tax `qob` (ours) | −1.99 ms (bench), −2.00 ms (harness) | ≤ 50 ms | PASS |
| Main tax `main` (Bazel guard) | +2 143 ms (bench), +2 377 ms (harness) | ≤ 3.0 s | PASS |
| One BUILD edit → `IndexChanged` | `qob` 0.210 s median, 0.26 s worst; `main` 2.52 s median, 2.54 s worst | `qob` ≤ 1 s; `main` ≤ 3.5 s | PASS |
| `.bzl` loaded by 100 packages (`qob`) | 0.31 s | ≤ 3 s | PASS |
| Save of the 100 000-target package (`qob`) | 1.81 s, overlay growth 0.0 MB, no compaction | ≤ 5 s, ≤ 2 MB | PASS |
| Delta while a terminal build holds the main lock | 0.205 s | completes | PASS |
| T1 equal to one unsharded `kind(rule, //...)` | 0 missing, 0 differing of 1 000 001 | 0 | PASS |
| `target.search` p50 / p99 (client round trip) | worst of 6 runs 1.24 / 5.72 ms (p99 4.12, 5.55, 5.42, 5.18, 5.72, 4.35) | 5 / 10 ms | PASS |
| lookups cold / cached; complete+tree; rdeps (p99) | ≤ 0.059 / ≤ 0.042; ≤ 0.089; ≤ 0.090 ms | 5 / 1; 5; 10 ms | PASS |
| Index on disk | 375 MB (`index.stats`), 315 MB (harness) | ≤ 400 MB | PASS |
| On-disk peak during the first full T1 | ≥ 641–665 MB (1 s samples) | ≤ 1.2 GB | PASS (lower bound) |
| Memory peak, footprint (RSS) | shipped daemon: `main` 200 (384), 203 (390), 202 (387), 202 (389) MiB; `qob` 201 (383); perf 199 (382). Harness test process: `main` cold 318 (518), warm with the old generation served 350 (603); `qob` cold 330 (491) and 333 (490), warm 301 (580) and 336 (569). The first harness `qob` run (all steps, three T0 walks plus `steady` in the same process) reached RSS 613 / **656** MiB, footprint not captured (G4-6) | ≤ 512 MiB; RSS ≤ 640 MiB | PASS for the shipped daemon and the harness re-runs (lower bounds); one harness RSS value over the RSS line, test process (G4-6) |
| Memory steady, footprint | perf: 88 MiB after the first T1 + suite, 88 after T2, 88 in a fresh daemon; scale after T2 + suite: 90, 93, 92, 92 (`main`), 86 (`qob`) MiB, unchanged 60–90 s later | ≤ 256 MiB | **PASS** (G3-2 footprint part fixed; round 3: up to 313) |
| **Memory steady, RSS** | **perf 344 MiB** (after T1 + suite and after T2); 143 MiB in a fresh daemon; **scale 361, 371, 369, 370 (`main`), 362 (`qob`) MiB**, unchanged 60–90 s later. The daemon's post-job release frees nothing (`memory: released after jobs … RSS 344 -> 344 MiB (allocator: 0)`) | ≤ 320 MiB | **MISS** in every long-lived run (G4-3) |
| **Editor-class request during T2 on `main`, daemon side** (dispatch → written) | perf: 6 000 calls, p99 ≤ 2 ms, 31 > 3 ms, 9 > 5 ms. Scale: run 1 1 682 calls, p99 ≤ 3 ms (13 > 3 ms, 1 > 5 ms); run 2 1 192, ≤ 3 ms (10, 1); **run 3 1 282, p99 ≤ 4 ms (16 > 3 ms, 3 > 5 ms)**; run 4 (no poller) 1 332, ≤ 3 ms (11, 3). Runs 1, 2 and 4 pass with 0.77–0.84 % of calls over 3 ms, close to the 1 % edge. Every slow sample is `file.owners` handler `run` 3.5–6.6 ms (one `write` 3.2 ms). `qob`: 372 calls, p99 ≤ 0.3 ms, 0 > 3 ms | p99 ≤ 3 ms | **MISS** in 1 of 4 scale runs (G4-2) |
| Editor-class request while a T1 build **and** a T2 shard run (`editor_probe`, `GD_PROBE_T1_CHURN=10`, `main`) | 594 calls, 1 T1 generation committed inside the T2 window, daemon p99 ≤ 0.4 ms, 0 > 3 ms (client p99 5.8 ms) | p99 ≤ 3 ms | PASS (warm index, T2 19.8 s) |
| T2, 17 909-target scope (closure ≈ 19 121): wall time per closure target | `main` 44.9 s → 2.35 ms (first analysis on that server), 32.6 → 1.70, 35.8 → 1.87, 36.4 → 1.90 ms; `qob` 11.3 s → 0.59 ms | ≤ 3 ms (warm) | PASS |
| T2 daemon peak (footprint / RSS) | 96 / 363, 98 / 371, 97 / 368, 98 / 368 MiB; `qob` 90 / 364 | ≤ 512 / 640 MiB | PASS |
| Idle CPU | 0–0.0999 % (perf and scale) | ≤ 0.1 % | PASS (at the `ps` resolution) |
| `ensure` running / cold | 8.3 / 52 ms (medians; worst 14.5 / 58.8 ms); first exec of the new binary 364 ms (INFO, excluded) | 300 / 500 ms | PASS (G3-6 fixed) |
| Index open after restart; T3 one file; P0 wait | not measured by any gate tool. `restart_idle_wall` 2.74 s includes the T0 walk + reconciliation (INFO) | ≤ 1 s; ≤ 1.5 s; CI | not verified this round |

### 5. Status of the round-3 findings
| Round 3 | Round 4 |
|---|---|
| G3-1 T1 daemon share on `main` | **Fixed**: 7.58–8.12 s in 5 runs (commit 2.9–3.3 s, was 7.7–8.1 s); `qob` 4.08 s |
| G3-2 steady memory | **Footprint fixed** (86–93 MiB, was up to 313 MiB). **RSS open** (G4-3): 344–371 MiB against 320 |
| G3-3 editor daemon-side p99 on `main` | **Improved, still open** (G4-2): p99 ≤ 3 ms in 3 of 4 scale runs and in perf, ≤ 4 ms in 1. Still `file.owners` handler time |
| G3-4 late editor results on R1M (items 2, 9) | **Item 2 fixed** (3 of 3 runs, max 26 ms). **Item 9 open** (G4-1): 2 of 3 runs fail, 2/980 and 5/944. The plugin's own call time is now ≤ 26 ms, and the remaining late calls are host-side |
| G3-5 daemon-side editor latency not in results | **Fixed** (`editor_under_load_p99` from the latency window, in perf and scale TSVs) |
| G3-6 `ensure_cold` method | **Fixed**: measured before Bazel after one warm-up exec; 52 ms (R1M), 72–88 ms (R100k) |
| G3-7 harness steady gates `rss_steady` | **Fixed** for steady (the shipped value gates). The merged report still takes the peak rows from the harness test process (G4-6) |
| G3-8 items 1, 8; index open / T3 / P0 rows | unchanged |

### 6. Findings (round 4)
Major:
- **G4-1 (plugin-daemon / host, WP25/WP31): §13.3 item 9 fails on R1M in 2 of 3 runs.** The counts are 2/980 and
  5/944 provider round trips ≥ 50 ms (max 84 ms for a provider; the host-only `doc_edit` reached 186 ms). Run a
  passes at a 49.9 ms maximum. The plugin's own call time in those windows was ≤ 26.2 ms, with at most one call
  ≥ 25 ms per run (prof lines in the host log). The rest of each late round trip is spent in the host while Bazel
  analysis saturates the CPU.

  The §1.4 plugin row (R100k) passes: 0/312, max 25.9 ms. A further plugin change cannot remove host-side scheduling
  delay. So the owner has to decide: change the host (or its call priority), or keep item 9 at R1M as a gate item
  with this known exposure.
- **G4-2 (store / daemon-index, `file.owners`): editor-class daemon-side p99 during T2 on `main` at R1M.** It is
  ≤ 4 ms in 1 of 4 scale runs (16 of 1 282 calls > 3 ms). The other runs and perf are ≤ 2–3 ms, but with 0.77–0.84 %
  of calls over 3 ms, so the row sits at the edge. Every slow sample is `file.owners` handler time (3.5–6.6 ms). This
  matches the store report: the thread is descheduled under Bazel load.
- **G4-3 (daemon-core / store): steady RSS at R1M is 344–371 MiB** (≤ 320 MiB, rule 2) in every long-lived daemon,
  while the footprint is 86–93 MiB. A fresh daemon on the same index sits at 143 MiB RSS. The gap is freed allocator
  pages that macOS has not yet reclaimed. With `MallocLargeCache=0` they stay counted in RSS, and
  `malloc_zone_pressure_relief` frees nothing (`allocator: 0` in the daemon's `memory:` lines). Either the daemon
  has to return them (for example by unmapping or `madvise`-ing large buffers itself, or by not growing them in the
  first T1 commit), or the RSS rule for macOS needs a design decision.

Minor:
- **G4-4 (other / e2e-tools): `bench` and the WP23 harness get memory from the `footprint` tool.** That tool can hang
  system-wide, and it did here, as seen before under load. `bench` falls back to RSS and labels it. The harness
  (`tests/index/perf.rs` `footprint()`) falls back to RSS silently and still prints "physical footprint". Both should
  read `ri_phys_footprint` / `ri_lifetime_max_phys_footprint` via `proc_pid_rusage`, as the daemon's `memory:` line
  already does.
- **G4-5 (plugin-daemon): two tick calls of 50.5 and 56.7 ms on R1M** (run a, upgrade phase, during a sync). The
  time went to synchronous storage writes (`d.flush_stores` 37.5 ms) and the run-config cache write
  (`configs.write_cache` 25.3 ms). They are not editor results, so the checklist does not count them, but any editor
  call queued behind such a tick is delayed by that much.
- **G4-6 (other, WP23 harness / bench report): the merged report gates `footprint_peak`/`rss_peak` on the harness
  test process.** The first full `qob` sequence held three T0 walks and a reopened index in the same process. It
  reached RSS 656 MiB (> 640), and its footprint was RSS because of G4-4. Re-runs gave 301–336 MiB footprint and
  569–580 MiB RSS. The shipped daemon peaks at 199–203 / 382–390 MiB. The harness values should be INFO, like the
  steady ones, or come from a process that runs with the daemon's allocator environment.
- **G4-7 (other): unchanged from G3-8.** Items 1 and 8 cannot be verified on this machine. Index open after a
  restart, T3 one-file and the P0 wait are not measured by any gate tool. The git paths of reconciliation are not
  exercised.

Reproduce: `/tmp/gd-perf-gate4/tools/run-ref.sh <steps>` runs the steps in order, each after `quiet.sh`:
- perf: `perf100k`, `gen1m`, `perf1m`;
- scale: `main1..3`, `qob`, `s100k`;
- harness: `hqob`, `hmain`;
- checklist: `cla`, `clb`, `clc`, `cl100k`.

Put `tools/shim` (with `pfp.py`) first on `PATH` while `footprint` hangs. The extra runs were:
- `NOPOLL=1 TAIL=60 scale.sh … r1m-main4`;
- the probe: `GD_PROBE_SOCKET=… GD_PROBE_WS=… GD_PROBE_LANE=main GD_PROBE_T1_CHURN=10 cargo test --profile daemon -p
  gd-daemon --test editor_probe -- --ignored --nocapture` against a daemon ensured on the `main4` index;
- `harness.sh qob t1,warm` and `harness.sh qob t1,steady,warm`.

## Round 5 (2026-12-08, after the round-4 fixes): **NOT GREEN**

Verifier: one agent, alone on the reference machine (same hardware, Bazel 8.2.0, `openidea-server
0.1.58-nightly.20261205`, host mode). Budgets: §1.4 as re-baselined in v3.2 (§17). I used a private
`CARGO_TARGET_DIR=target/gate5` and ran Bazel only under output roots in `/tmp/gd-perf-gate5/…`. The R1M (seed 1,
3 826 089 files) and R100k workspaces were generated fresh there.

Afterwards I shut down every Bazel server and daemon. I deleted the output roots, daemon state, user HOMEs,
workspaces, the repository-cache clone and the target dir. No new output base appeared under
`/private/var/tmp/_bazel_sirius` (listing compared before and after).

Quiet-machine rule: every Ref run and every checklist run started at a 1-minute load of 1.73–2.00 (`quiet.sh`;
`perf-daemon.sh --quiet-wait`). One exception: the R100k `unpinned` run read 2.14 at its start, and that item does
not depend on load. Evidence is in `/tmp/gd-perf-gate5/ev/`: logs, TSVs, JSON, daemon and host logs, `run-ref.log`
with the load at each start, and the merged `report-R1M-merged.{txt,md}`. The tools are in
`/tmp/gd-perf-gate5/tools/`: the round-4 tools with paths changed, plus `run-ref2.sh` (adds `main4` without the
poller and `clunpinned`). The system `footprint` tool still hangs (`timeout 15 footprint <pid>` → 124). `bench`
read memory through its own `proc_pid_rusage` reader. The `tools/shim/footprint` shim was first on `PATH` for the
harness and `fpsample.sh`.

### Verdict by gate step

| Step | Result |
|---|---|
| 1. `check.sh --all`, `build-plugin.sh` | **PASS on the second run**. The first run failed in `gd-daemon --test server` `fast_path_acks_ride_with_the_reply_not_the_writer_thread` (`writer_acks` +2, expected 0). The re-run was OK: policy greps, fmt, clippy native + wasm32-wasip2, 2 074 tests passed / 0 failed / 89 ignored, check-third-party 0 errors (4 min 57 s). That test alone fails in **13 of 60** runs at load 2–3.5 (G5-3). `plugin.wasm` 7 008 063 bytes (6.68 of 12 MiB) |
| 2. `e2e-daemon.sh all` | **PASS**: 4/4 scenarios, 31 PASS + 1 SKIP (ws-minimal owns no model files), 3 min 39 s |
| 3. §13.3 checklist, real nightly | **FAIL** on R1M: item 9 (late results during T2) in **2 of 3 runs** (1/940, 1/972; run c 0/960). Item 2 passes in 3 of 3 R1M runs. R100k passes every item that can run here, including item 7. Items 1 and 8 cannot be verified here |
| 4. Ref R100k + R1M | **FAIL** on one **ours** row: the editor-class daemon-side p99 during T2 on `main` at R1M, in **2 of 4** scale runs (G4-2 open). Steady RSS (G4-3) now passes in every run. `p0_wait_t1` shows MISS (2 059 ms), but that is a tool error: by the row's own definition the value is 0 ms (G5-2). `t3_one_file` (Bazel guard) misses at 3.13 s (G5-1) |

### 1. Checks
`CARGO_FLAGS="--offline --locked" scripts/check.sh --all`:
- Run 1 (`check-all-1.log`) failed after 3 min 9 s, in the server test named above:
  `ReplyWrites { editor_inline: 1, editor_handoff: 0, writer_acks: 1 } → { editor_inline: 101, editor_handoff: 0, writer_acks: 3 }`.
- Run 2 (`check-all-2.log`) was OK.

`git diff` shows no change to `crates/gd-daemon/src/server/` or `tests/server.rs` in this round. So the flake is not
new code, but it is in the gate's suite (G5-3). `scripts/build-plugin.sh`: OK.

### 2. Daemon e2e against the v2.1 goldens
`scripts/e2e-daemon.sh --work /tmp/gd-perf-gate5/e2e --output-user-root … --repository-cache <APFS clone of the warm
cache> all`:
- ws-multilang: first T1 30 targets in 12.2 s, sync 36.6 s, 20 run configurations after the restart, reopen 5/5.
- ws-minimal: first T1 25 targets in 7.0 s, sync 4.8 s, reopen 5 checks passed + 1 SKIP (model ownership: no model files).
- index after sync, broken-target build exit + diagnostics, model files, aspect files: PASS on both fixtures.

### 3. §13.3 runtime checklist (real nightly, host mode)
Same setup as round 4:
- the shipped `checklist.mjs`, the fresh `plugin/`, a fresh copy of the daemon-profile launcher + engine per run,
  a fresh user HOME, and no Bazel server left running before a run;
- R1M with scope `ads/{api,backend,client,common}` (17 909 targets, closure ≈ 19 121). Run a ran all phases; b and c
  ran `install,ensure,editor,sync` from a cold Bazel server;
- R100k (scope `analytics`) with all phases, plus `unpinned` with its own server.

| # | Item | R100k | R1M |
|---|---|---|---|
| 1 | approval page | SKIP (host mode). Package accepted; `process:` pinned to `<bin>/gleisdreieck-daemon` | same (3 runs) |
| 2 | `ensure` from the tick, detach, survive the group kill, no call blocked | detached (ppid 1, own group), connected after 1.37 s; 24 calls, max 26.2 ms: PASS | **PASS in 3 of 3**: a 20 calls, max 20.9 ms, connected 2.0 s; b 20, max 18.0 ms, 1.74 s; c 20, max 13.0 ms, 1.69 s. No crash line |
| 3 | close → daemon runs; reopen → reconnect, no re-index | PASS (same pid, `built_at_ms` unchanged, no T1 lines) | PASS (run a) |
| 4 | idle > 5 min → reconnect + resume | PASS (0.52 s, same pid, 18 items) | PASS ("reclaimed after 302.6 s idle"; 0.44 s, same pid, 24 items) |
| 5 | engine upgraded during a sync → re-exec at idle, same pid | PASS (11.0 s) | PASS (51.0 s) |
| 6 | launcher replaced → `PinChanged` text | PASS (exact text) | PASS |
| 7 | plugin first, daemon later → `Unpinned` text; re-selection fixes it | PASS (exact text + [Open permissions]; daemon after re-selection) | not run (not scale-dependent) |
| 8 | remote project over SSH | SKIP: no SSH host | — |
| 9 | zero late editor results, also during T2 | idle 0/160 (p99 5.2 ms). During sync: **0/308** (p50 1.1, p99 25.3, max 38.4 ms): PASS | idle 0/160 in 3 of 3 (p99 6.7–11.7 ms). **During sync: FAIL in 2 of 3**: a **1/940** (p50 6.1, p99 27.6, max 62.9 ms: `lsp_completion` 63 ms); b **1/972** (p50 5.4, p99 35.4, max 80.1 ms: `plugin_language_visuals` 80 ms; host-only `doc_edit` 56 ms); c **0/960** (p50 5.3, p99 23.6, max 64.1 ms, all of it host-only `doc_edit` 53/64 ms): PASS |
| 10 | `kill -STOP` 30 s while typing; `CONT` | PASS (756 calls, p99 10.6 ms; 18 items) | PASS (756 calls, p99 10.9 ms, no trap; 24 items) |

**Plugin side (prof lines in the host log).** The largest plugin call over a whole run was:
- R1M a: 21.2 ms (`completion`, inside the sync window);
- R1M b: 15.5 ms;
- R1M c: 21.9 ms (`handle_events`).

The late 63 and 80 ms round trips were therefore at least 40–60 ms in the host, which is G4-1 unchanged.

**G4-5 is fixed on R1M.** No tick (`handle_events`) reached 25 ms in any run, including run a's upgrade phase
during a sync (round 4: 50.5 and 56.7 ms). Per 10 s window, `d.flush_stores` took at most 4.8 ms in total, and
`configs.write_cache` at most 17.9 ms (once, at connect).

### 4. Ref numbers against the re-baselined §1.4
Sources:
- `perf-daemon.sh --bazel --daemon --load-sync` at R100k (CI mode) and R1M (ref; generator run first on its own).
  It now includes `bench steady` (index open) and `bench jobs` (T3, P0 waits, re-index + T2 peak);
- `e2e-daemon.sh --gen` scale runs on R1M with the 17 909-target scope: `main` ×4 (run 4 `NOPOLL`) and
  `separate` ×1, plus one R100k scale run (whole workspace);
- the WP23 harness: `qob` with `t0,t1,warm,cmp,tax,incr,bzl,huge,lock,reconcile,steady`, and `main` with
  `t1,warm,tax,incr`.

`bench report` over all R1M results (`report-R1M-merged.txt`): 30 pass, 3 miss (`editor_under_load_p99` 4 ms,
`t3_one_file`, `p0_wait_t1`), 3 bound-ok, 17 pending (plugin CI rows, `t2_*` ids and the NDJSON-only generator;
the T2 values are in the table below). Harness memory values are now INFO (G4-6 fixed).

#### R100k
| Metric | Measured | Budget | Status |
|---|---|---|---|
| first full T1 (`main`), `root.open` → `t1_complete` | 8.8 s (scale), 11.2 s (perf); daemon share 0.66–0.70 s | — | — |
| T2 full scope, 98 489 targets, closure ≈ 101 840 | 31.6 s | ≤ 60 s | PASS |
| daemon peak during T2: footprint / RSS | 45 / 155 MiB; perf re-index + T2 peak ≥ 61 / 189 MiB | ≤ 512 MiB | PASS |
| `target.search` p50 / p99 | 0.44 / 1.59 ms | (5 / 10 ms at R1M) | PASS |
| lookups cold / cached; complete+tree; rdeps (p99) | 0.035 / 0.032; 0.079; 0.085 ms | 5 / 1; 5; 10 ms | PASS |
| editor-class during T2, **daemon side** | scale: 1 092 calls, p99 ≤ 1 ms, 2 > 3 ms, 1 > 5 ms; perf: 929 500 calls, p99 ≤ 0.2 ms | p99 ≤ 3 ms | PASS |
| steady footprint / RSS; idle CPU | perf worst 23 / 51 MiB; scale 22 / 43 MiB; idle CPU ≤ 0.0999 % | — | PASS |
| index open; T3 one file; P0 behind T1 / T2 | 0.006 s; 1.14 s median (worst 3.24 s); 247 ms / 0.17 s | CI 3 s; 1.5 s; CI 1 500 ms / 15 s | PASS |
| `ensure` running / cold | 11.3 / 74.8 ms (medians); first exec 293 ms (INFO) | CI 900 / 1 500 ms | PASS |
| generator; main tax `main` / `qob`; decoding CPU | 6.96 s, 13.2 MiB; +119 / −5.8 ms; 0.15 s | — | PASS / INFO |

#### R1M
| §1.4 row (bound) | Measured | Budget | Status |
|---|---|---|---|
| Generator, realistic workspace (FS) | 82.5 s, 22.5 MiB, 3 826 089 files | ≤ 4 min, ≤ 64 MiB | PASS |
| T0 walk (FS) | harness median of 3: 2.33 s. Shipped daemon, first walk: 2.35, 2.48, 2.41, 2.38, 2.39, 2.39 s | ≤ 3 s | PASS |
| Reconciliation (ours) | 0.164 s (3 affected packages; no git in the generated workspace) | ≤ 1 s | PASS |
| T1 full `qob`, warm (Bazel guard) | 41.8 s (harness) | ≤ 55 s | PASS |
| T1 full `qob`, cold (Bazel guard) | 48.5 s (harness); shipped daemon 51.0 s, including T0 and the `qob` start | ≤ 70 s | PASS |
| T1 full on `main` (Bazel guard) | harness cold 73.0 s, warm 61.6 s; shipped daemon 86.4, 80.2, 80.6, 79.3 s; perf 80.0 s | ≤ 100 s | PASS |
| T1 daemon share (ours, any lane) | `main` 7.73, 7.55, 7.94, 7.59 s (scale), 7.92 s (perf); `qob` 3.96 s; commit 2.8–3.1 s | ≤ 10 s | PASS |
| T1 decoding CPU (ours, WP29) | 1.81 s (worst of 4) | ≤ 2 s | PASS |
| Main tax `qob` (ours) | −0.94 ms (bench), +0.45 ms (harness) | ≤ 50 ms | PASS |
| Main tax `main` (Bazel guard) | +2 166 ms (bench), +2 372 ms (harness) | ≤ 3.0 s | PASS |
| One BUILD edit → `IndexChanged` | `qob` 0.214 s median, 0.24 s worst; `main` 2.48 s median, 2.56 s worst | `qob` ≤ 1 s; `main` ≤ 3.5 s | PASS |
| `.bzl` loaded by 100 packages (`qob`) | 0.30 s | ≤ 3 s | PASS |
| Save of the 100 000-target package (`qob`) | 1.91 s, overlay growth 0.0 MB, no compaction | ≤ 5 s, ≤ 2 MB | PASS |
| Delta while a terminal build holds the main lock | 0.200 s | completes | PASS |
| T1 equal to one unsharded `kind(rule, //...)` | 0 missing, 0 differing of 1 000 001 | 0 | PASS |
| `target.search` p50 / p99 (client round trip) | worst of 6 runs 1.24 / 6.10 ms (p99 4.53, 5.69, 6.10, 5.76, 5.17, 4.95) | 5 / 10 ms | PASS |
| lookups cold / cached; complete+tree; rdeps (p99) | ≤ 0.064 / ≤ 0.057; ≤ 0.095; ≤ 0.088 ms | 5 / 1; 5; 10 ms | PASS |
| Index on disk | 375 MB (`index.stats`), 315 MB (harness) | ≤ 400 MB | PASS |
| **Index open after restart (ours)** | **0.004 s** (`bench steady`: first `root.open` of a fresh daemon → `t1_complete` + a search answered). `restart_idle_wall` 2.7 s includes the T0 walk + reconciliation (INFO) | ≤ 1 s | **PASS** (first measured) |
| On-disk peak during a full T1 | ≥ 641 MB (first T1), ≥ 917 MB (re-index with the old generation kept, 1 s samples) | ≤ 1.2 GB | PASS (lower bound) |
| Memory peak, footprint (RSS) | shipped daemon: `main` 200 (387), 201 (390), 200 (384), 201 (384) MiB; `qob` 200 (385); perf first T1 200 (380); perf re-index + T2 ≥ 140 (356). The T2 shard did not overlap the old generation in any of 304 polls, so that is a lower bound. Harness test process (INFO): footprint 336–357, RSS 523–684 MiB | ≤ 512 MiB; RSS ≤ 640 MiB | PASS for the shipped daemon (lower bounds) |
| Memory steady, footprint | perf: 112 (after T1 + suite), 116 (after T2), 92 (fresh daemon) MiB; scale 95, 94, 93, 95 (`main`), 91 (`qob`) MiB | ≤ 256 MiB | PASS. The perf value is 24–28 MiB above round 4's 88 MiB: still far under budget, and matches the store's new page cache |
| **Memory steady, RSS** | **perf 137, 148, 114 MiB; scale 147, 147, 147, 145 (`main`), 143 (`qob`) MiB**. The daemon log shows the release: `RSS 342 -> 112`, `372 -> 147`, `370 -> 146`, `373 -> 146` MiB; up to 81 pauses of at most 1.08 ms each; `restored 0` | ≤ 320 MiB | **PASS** (G4-3 fixed; round 4: 344–371) |
| **Editor-class request during T2 on `main`, daemon side** (dispatch → written) | perf: 408 300 calls, p99 ≤ 0.75 ms (615 > 3 ms, 200 > 5 ms). Scale: **run 1 1 576 calls, p99 ≤ 4 ms (17 > 3 ms = 1.08 %, 3 > 5 ms); run 2 1 132, ≤ 4 ms (13 = 1.15 %, 8 > 5 ms)**; run 3 1 334, ≤ 3 ms (6, 2); run 4 (no poller) 1 372, ≤ 3 ms (10 = 0.73 %, 1). The slow samples are `file.owners` (`run` 3.0–8.6 ms) and, new in this round, `label.resolve` (`run` 1.8–5.2 ms) plus `write` stages of 1.5–1.9 ms. `qob`: 378 calls, p99 ≤ 0.3 ms, 0 > 3 ms | p99 ≤ 3 ms | **MISS** in 2 of 4 scale runs (G4-2 open) |
| T3 one file, closure analysed, no T2 running (Bazel guard) | **3.13 s median of 5 (3.01–3.18 s; worst 13.77 s)**, `main` lane after a full T1 on `main`, including the 400 ms coalescer. R100k 1.14 s | ≤ 1.5 s | **MISS** (guard; G5-1) |
| P0 job behind T1 / behind a T2 shard (CI, ours) | **T1: tool reports 2 059 ms**. The P0 client started 2 059 ms after submission; the `main`-lane command ahead of it (running 502 ms at submission) was logged done at 2 063 ms. The wait beyond that command is therefore 0 ms. T2: 1.95 s | ≤ 500 ms + one T1 shard; ≤ 5 s + interrupt | T1 **PASS by the row's definition** (the tool's MISS is G5-2); T2 PASS |
| T2, 17 909-target scope (closure ≈ 19 121): wall time per closure target | `main` 43.1 s → 2.25 ms, 31.8 → 1.66, 35.4 → 1.85, 36.2 → 1.89 ms; `qob` 11.1 s → 0.58 ms | ≤ 3 ms (warm) | PASS |
| T2 daemon peak (footprint / RSS) | 101 / 372, 103 / 374, 97 / 371, 99 / 364 MiB; `qob` 97 / 372 | ≤ 512 / 640 MiB | PASS |
| Idle CPU | 0–0.0999 % (perf and scale) | ≤ 0.1 % | PASS (at the `ps` resolution) |
| `ensure` running / cold | 6.7 / 65.4 ms (medians; worst 15.5 / 108 ms); first exec 295 ms (INFO) | 300 / 500 ms | PASS |

### 5. Status of the round-4 findings
| Round 4 | Round 5 |
|---|---|
| G4-1 late editor results on R1M (item 9) | **Open**. Fails in 2 of 3 runs (1/940, 1/972), each with one call of 63–80 ms. Plugin calls stay ≤ 21.9 ms, and the rest of the time is in the host. No plugin-side fix was made, as the fix report says |
| G4-2 editor daemon-side p99 on `main` (R1M) | **Open**. p99 ≤ 4 ms in 2 of 4 scale runs (1.08 %, 1.15 % over 3 ms); ≤ 3 ms in 2 runs and in perf. The store's page-cache change did not move it, as its report expects. Slow `label.resolve` samples and `write` stages point to the thread being descheduled under Bazel load |
| G4-3 steady RSS at R1M | **Fixed**: 114–148 MiB in every run (was 344–371), against 320 MiB |
| G4-4 memory reading without `footprint` | **`bench` fixed**: memory comes from its `proc_pid_rusage` reader while `footprint` still hangs. **The harness is still open**: `tests/index/perf.rs` still calls `footprint`. This round's harness values came through the shim |
| G4-5 storage/run-config writes in ticks | **Fixed on R1M**: largest tick 21.9 ms over 3 runs (was 50.5/56.7 ms); `d.flush_stores` ≤ 4.8 ms per 10 s window |
| G4-6 harness peaks gate the merged report | **Fixed**: harness peaks and steady values are INFO; the merged report gates on the shipped daemon |
| G4-7 unmeasured rows, items 1 and 8 | **Partly fixed**. Index open (0.004 s), T3 and the P0 waits are now measured. T3 misses its guard (G5-1); the P0 T1 value is mis-computed (G5-2). Items 1 and 8 still cannot be verified here, and the git paths of reconciliation are still not exercised |

### 6. Findings (round 5)
Major:
- **G4-1 (plugin-daemon / host, WP25/WP31): open.** §13.3 item 9 fails on R1M in 2 of 3 runs: one provider round
  trip of 63 ms (`lsp_completion`) and one of 80 ms (`plugin_language_visuals`). The plugin's own call time was
  ≤ 21.9 ms. The decision asked for in round 4 still stands: change the host (or its call priority), or accept the
  exposure for item 9 at R1M.
- **G4-2 (store / daemon-core, `file.owners` and `label.resolve` handlers): open.** The editor-class daemon-side
  p99 during T2 on `main` at R1M is ≤ 4 ms in 2 of 4 scale runs, with 1.08 % and 1.15 % of calls over 3 ms. The
  other two runs and perf pass, so the row sits right at the 1 % edge. This round, slow `label.resolve` handler runs
  (up to 5.2 ms) and 1.5–1.9 ms `write` stages also show up. Handlers that do no extra I/O are slow too, so the
  remaining tail is CPU scheduling of the answering thread under Bazel analysis, not page-cache misses.

Minor:
- **G5-1 (other / sync, WP24b `bench jobs`): `t3_one_file` misses its Bazel guard at R1M.** The median is 3.13 s
  (worst 13.77 s) against 1.5 s; R100k is 1.14 s. The run is on the `main` lane right after a full T1 on `main`, so
  every Bazel command pays the main tax (+2.17 s here). 0.4 s coalescer + 2.2 s tax + ≈ 0.5 s analysis accounts for
  the median. The v3.2 evidence (0.66–0.71 s) did not carry the tax. The row has to name its lane condition, or the
  guard has to include the main tax (§17.4). The 13.77 s first file needs its own explanation.
- **G5-2 (other / e2e-tools, `tools/daemon-e2e/src/jobs.rs` `p0_value`): `p0_wait_t1` is mis-computed.**
  `p0_value` keeps only blockers whose `done` stamp is `<= spawned_ms`. The blocker's done event is journaled a few
  ms after the P0 client spawns (here at 2 063 ms against 2 059 ms), so it is dropped. The tool then reports the whole
  2 059 ms wait as "beyond one T1 shard", and the row shows a MISS. By the row's definition the value is 0 ms. The fix:
  match the blocker the P0 job actually waited for (for example `done <= spawned_ms + ε`, or the last `main`-lane
  command to end before the spawn by job order).
- **G5-3 (daemon-core, `server/conn.rs`): a flaky test in the gate's `check.sh --all`.**
  `fast_path_acks_ride_with_the_reply_not_the_writer_thread` fails in 13 of 60 runs (`writer_acks` +1 or +2). The
  likely race:
  1. After every inline write, `write_now` calls `cv.notify_one()`.
  2. Under load, the woken writer thread can run after the reader has already staged the next request's `Ack`
     (`stage_ack`).
  3. The writer then takes that `Ack` and writes it alone, during the handler's run.

  The same race in production costs an extra write per affected request. If the writer is still writing when the
  reply is ready, the editor reply is queued behind it, which is the round-2 hand-off that the fast path removed. The
  fix: do not wake the writer after an inline write unless a partial frame or queued frames remain, or do not let the
  writer take an `Ack` while a fast-path request is in flight.
- **G4-4 (other, WP23 harness): open part.** `tests/index/perf.rs` `footprint()` still uses the hanging `footprint`
  tool and labels its RSS fallback as "physical footprint". It should use `gd_daemon::sys::footprint_bytes()`.
- **G4-7: unchanged remainder.** Items 1 and 8 cannot be verified on this machine. The git paths of reconciliation are
  not exercised: the generated workspace has no `.git`.

Reproduce: `/tmp/gd-perf-gate5/tools/run-ref.sh perf100k gen1m perf1m main1 main2 main3 qob hqob cla clb clc s100k
cl100k hmain`, then `run-ref2.sh main4 clunpinned`. Each step runs after `quiet.sh`. Put `tools/shim` first on
`PATH` while `footprint` hangs. Merged report: `daemon-e2e bench report --scale R1M perf-results-R1M.tsv
r1m-main{1,2,3,4}.tsv r1m-qob.tsv h-qob.jsonl h-main.jsonl`. Flake rate: run the `server` test binary with the
filter `fast_path_acks` 60 times.

## Round 6 (2026-12-08, after the round-5 fixes): **NOT GREEN**

Verifier: one agent, alone on the reference machine (same hardware, Bazel 8.2.0, `openidea-server
0.1.58-nightly.20261205`, host mode). Budgets: §1.4 and §13.3 in the working tree, including the §17.7 definitions
added by the round-5 fixes (T3 per lane, P0 blocker by journal order, item 9 attribution). I used a private
`CARGO_TARGET_DIR=target/g6` and ran Bazel only under output roots in `/tmp/gd-fin-g6/…`. The R1M (seed 1) and R100k
workspaces were generated fresh there.

Afterwards I shut down every Bazel server and daemon. I deleted the output roots, daemon state, user HOMEs, workspaces,
the repository-cache clone and the target dir. No new output base appeared under `/private/var/tmp/_bazel_sirius`
(listing compared before and after).

Quiet-machine rule: every Ref run and every checklist run started at a 1-minute load of 1.70–2.00 (`run-ref.log`).
The qob T3 bench ran right after its scale run, at load 5.2; it passes, so the value counts (rule 1). Every daemon of
this round logged `sched: request threads capped at priority 20 (cur 20, base 20; USER_INTERACTIVE is 47)`: the agent
harness clamps every process it starts. So all latency rows below were measured with the QoS classes of S-18
ineffective (see G4-2). Evidence: `/tmp/gd-fin-g6/ev/`. Tools: `/tmp/gd-fin-g6/tools/` (round-5 tools with paths
changed; `run-ref.sh` also has `main4`, `clunpinned` and `qobt3`; `scale.sh` runs `bench jobs --steps t3 --t1-lane qob`
against the kept daemon when `T3LANE` is set; `harness.sh` now runs **without** the `footprint` shim on `PATH`). The
system `footprint` tool still hangs (`timeout 15 footprint <pid>` → 124).

### Verdict by gate step

| Step | Result |
|---|---|
| 1. `check.sh --all` ×2, `build-plugin.sh` | **PASS twice**: run 1 6 min 0 s, run 2 4 min 39 s; policy greps, fmt, clippy native + wasm32-wasip2, 2 079 tests passed / 0 failed / 91 ignored, check-third-party 0 errors. `plugin.wasm` 7 008 063 bytes (6.68 of 12 MiB) |
| 1a. G5-3 flake | **Fixed**: `fast_path_acks_ride_with_the_reply_not_the_writer_thread` passed **300 of 300** runs (load 4–6 at the time, from the e2e run and the builds; round 5: 13 of 60 failed at load 2–3.5) |
| 2. `e2e-daemon.sh all` | **PASS**: 4/4 scenarios, 31 PASS + 1 SKIP (ws-minimal owns no model files), 3 min 13 s |
| 3. §13.3 checklist, real nightly | **FAIL** on R1M: item 9 fails in **1 of 3** runs **even with the new attribution** (run a: one 99.9 ms `plugin_language_visuals` round trip with a 63.5 ms `gutter_actions` plugin call). R100k passes every item that can run here. Items 1 and 8 cannot be verified here |
| 4. Ref R100k + R1M | **FAIL** on one **ours** row: the editor-class daemon-side p99 during T2 on `main` at R1M misses in **1 of 4** scale runs (G4-2, 1.34 % over 3 ms). Every other measured row passes, including both T3 rows with the per-lane definition and `p0_wait_t1` (9 ms) |

### 1. Checks
`CARGO_FLAGS="--offline --locked" scripts/check.sh --all` passed twice (`check-all-{1,2}.log`). The formerly flaky test
was then run alone 300 times from the built test binary (`flake-300.log`): 0 failures. `scripts/build-plugin.sh`: OK.

### 2. Daemon e2e against the v2.1 goldens
`scripts/e2e-daemon.sh --work /tmp/gd-fin-g6/e2e --output-user-root … --repository-cache <APFS clone of the warm cache>
all`: e2e 11/11 and reopen 5/5 on ws-multilang; e2e 11/11 and reopen 5/5 (1 SKIP) on ws-minimal (`e2e.log`).

### 3. §13.3 runtime checklist (real nightly, host mode)
Same setup as round 5 (shipped `checklist.mjs` with the new item-9 attribution, fresh `plugin/`, fresh launcher +
engine copy and user HOME per run). R1M scope `ads/{api,backend,client,common}` (17 909 targets, closure ≈ 19 121):
run a all phases, b and c `install,ensure,editor,sync` from a cold Bazel server. R100k (scope `analytics`) all phases,
plus `unpinned`.

| # | Item | R100k | R1M |
|---|---|---|---|
| 1 | approval page | SKIP (host mode). Package accepted; `process:` pinned | same (3 runs) |
| 2 | `ensure` from the tick, detach, survive the group kill, no call blocked | connected after 1.08 s; 20 calls, max 23.0 ms: PASS | **PASS in 3 of 3**: a 20 calls, max 23.9 ms, 1.14 s; b 20, max 23.2 ms, 1.76 s; c 28, max 12.5 ms, 2.19 s. No crash line |
| 3 | close → daemon runs; reopen → reconnect, no re-index | PASS | PASS (run a) |
| 4 | idle > 5 min → reconnect + resume | PASS (0.40 s, same pid) | PASS (0.66 s, same pid, 24 items) |
| 5 | engine upgraded during a sync → re-exec at idle, same pid | PASS (8.6 s) | PASS (59.5 s) |
| 6 | launcher replaced → `PinChanged` text | PASS | PASS |
| 7 | plugin first, daemon later → `Unpinned` text; re-selection fixes it | PASS (exact text; daemon after re-selection) | not run (not scale-dependent) |
| 8 | remote project over SSH | SKIP: no SSH host | — |
| 9 | zero late editor results **attributable to the plugin or the daemon**, also during T2 | idle 0/160; during sync 0 late of 324 (p99 17.9, max 26.8 ms): PASS | idle 0 late in 3 of 3. **During sync: FAIL in 1 of 3**. a: **2 late of 980**, 1 attributable (below); b: 2 late of 976 (`lsp_completion` 79.6 ms, plugin 7.6 + daemon ≤ 3 ms; `plugin_language_visuals` 62.5 ms, plugin 14.1 + daemon ≤ 3 ms), both host-side stalls: PASS; c: 0 late of 960 (two host-only `doc_edit` 53/83 ms): PASS |
| 10 | `kill -STOP` 30 s while typing; `CONT` | PASS | PASS (752 calls, p99 10.8 ms, no trap) |

**The attributable late call (run a).** `plugin_language_visuals` took 99.9 ms at 07:57:26 Z. The host's profile window
ending 07:57:28 shows `gutter_actions max=63.5 ms` (71 calls, sum 160.7 ms); the daemon's editor-class bound for that
window is ≤ 5 ms. So the tool counts it, correctly by its definition: plugin 81.6 + daemon 5 ≥ 50 ms. The other late
call of run a (71.6 ms, plugin 13.9 ms) is a host-side stall. A 63.5 ms `gutter_actions` call is far above anything seen
in rounds 4–5 (≤ 21.9 ms). The plugin's IPC read budget is 8 ms, and the daemon answered within 5 ms, so most of that
call is probably the host thread descheduled inside the plugin call under Bazel load, with every process at the same
clamped priority. That is my reading, not a measurement: the `prof` line has no per-call span split.

Largest plugin call per run (host `prof` lines): a `gutter_actions` 63.5, `handle_events` 25.9 ms; b `injections`
19.8, `handle_events` 15.6 ms; c `gutter_actions` 28.5, `handle_events` 11.5 ms. Run a's 25.9 ms tick is the first
tick ≥ 25 ms since G4-5 was fixed. Without the round-5 attribution, item 9 would fail in 2 of 3 runs (a and b).

### 4. Ref numbers against §1.4
Sources:
- `perf-daemon.sh --bazel --daemon --load-sync` at R100k and R1M (`bench jobs --t1-lane main`);
- `e2e-daemon.sh --gen` scale runs on R1M with the 17 909-target scope: `main` ×4 (run 4 without the status poller),
  `separate` (qob) ×1 followed by `bench jobs --steps t3 --t1-lane qob` on the same daemon, plus one R100k scale run;
- the WP23 harness: `qob` with `t0,t1,warm,cmp,tax,incr,bzl,huge,lock,reconcile,steady`, and `main` with
  `t1,warm,tax,incr`, both without the `footprint` shim.

`bench report` over all R1M results (`report-R1M-merged.txt`): 33 pass, **1 miss** (`editor_under_load_p99`, 4 ms from
scale run 2), 3 bound-ok, 17 pending (plugin CI rows, `t2_*` ids, the NDJSON-only generator; the T2 values are in the
table). `perf-R1M.md` alone: 23 pass, 0 miss. `perf-R100k.md`: 6 pass, 0 miss (CI rows).

#### R100k (quick regression)
| Metric | Measured | Budget | Status |
|---|---|---|---|
| first full T1 (`main`) | 8.5 s (scale), 10.9 s (perf); daemon share 0.65 s | — | — |
| T2 full scope, 98 489 targets, closure ≈ 101 840 | 31.7 s; daemon peak 55 / 163 MiB (footprint / RSS) | ≤ 60 s; ≤ 512 MiB | PASS |
| `target.search` p50 / p99; lookups; complete+tree; rdeps | 0.44 / 1.57 ms; ≤ 0.032 ms; 0.072 ms; 0.086 ms | — | PASS |
| editor-class during T2, daemon side | scale: 1 126 calls, p99 ≤ 0.5 ms, 0 > 3 ms; perf: 1 184 500 calls, p99 ≤ 0.2 ms | p99 ≤ 3 ms | PASS |
| steady footprint / RSS; idle CPU | 23 / 47 MiB; ≤ 0.099 % | — | PASS |
| index open; T3 one file (`main`); P0 behind T1 / T2 | 0.002 s; 1.09 s median; 7 ms / 0.16 s | CI 3 s; 1.5 s + tax; CI 1 500 ms / 15 s | PASS |
| first T3 after the restart (`t3_one_file_prep`, INFO) | 3.27 s, 5 Bazel commands | — | INFO |
| `ensure` running / cold | 13.6 / 56.9 ms (medians) | CI 900 / 1 500 ms | PASS |

#### R1M: final status of every §1.4 row
| §1.4 row (bound) | Measured | Budget | Status |
|---|---|---|---|
| Memory steady (ours) | footprint: perf 113, scale 95, 95, 94, 95 (`main`), 89 (`qob`) MiB. RSS: perf 148, scale 144, 149, 143, 147, 141 MiB | ≤ 256 MiB; RSS ≤ 320 | PASS |
| Memory peak (ours) | shipped daemon footprint 202–203 MiB (RSS 375–394) in every run; perf ≥ 200 (≥ 383). Lower bounds: the T2 shard did not overlap the old generation. Harness test process (INFO): footprint 302–377, RSS 505–653 MiB | ≤ 512 MiB; RSS ≤ 640 | PASS (lower bound) |
| Index on disk (ours) | 375 MB (`index.stats`), 315 MB (harness) | ≤ 400 MB | PASS |
| On-disk peak during a full T1 (ours) | ≥ 913 MB (re-index with the old generation kept, 1 s samples) | ≤ 1.2 GB | PASS (lower bound) |
| Index open after restart (ours) | 0.004 s | ≤ 1 s | PASS |
| T0 walk (FS) | harness median of 3: 2.36 s (first 2.86 s); shipped daemon 2.38–2.42 s | ≤ 3 s | PASS |
| Reconciliation (ours) | 0.171 s (3 affected packages) | ≤ 1 s | PASS |
| T1 full `qob`, warm (Bazel) | 41.2 s (harness) | ≤ 55 s | PASS |
| T1 full `qob`, cold (Bazel) | 48.4 s (harness); shipped daemon 51.7 s including T0 and the `qob` start | ≤ 70 s | PASS |
| T1 full, `main` lane (Bazel) | harness cold 72.6 s, warm 61.9 s; shipped daemon 84.1, 80.8, 80.6, 79.5 s; perf 79.0 s | ≤ 100 s | PASS |
| T1 daemon share (ours) | `main` 7.57, 7.81, 7.62, 7.79 s (scale), 8.03 s (perf); `qob` 3.96 s | ≤ 10 s | PASS |
| T1 decoding CPU (ours) | 1.80 s (worst of 4) | ≤ 2 s | PASS |
| Main tax `qob` (ours) | −2.99 ms (bench), −1.37 ms (harness) | ≤ 50 ms | PASS |
| Main tax `main` (Bazel) | +2 159 ms (bench), +2 372 ms (harness) | ≤ 3.0 s | PASS |
| One BUILD edit → `IndexChanged` | `qob` 0.243 s median (worst 0.27); `main` 2.56 s (worst 2.59) | `qob` ≤ 1 s; `main` ≤ 3.5 s | PASS |
| `.bzl` loaded by 100 packages (`qob`) | 0.33 s | ≤ 3 s | PASS |
| Save of the 100 000-target package (`qob`) | 1.84 s, overlay growth 0.0 MB, no compaction | ≤ 5 s, ≤ 2 MB | PASS |
| `target.search` p50 / p99 (client round trip) | perf 1.20 / 4.14 ms; worst over all runs 1.28 / 6.00 ms | 5 / 10 ms | PASS |
| `file.owners`, `label.resolve`, `package.lookup` | cold ≤ 0.073 ms, cached ≤ 0.045 ms (p99) | 5 / 1 ms | PASS |
| `label.complete`, `tree.children` | ≤ 0.099 ms (p99) | ≤ 5 ms | PASS |
| `graph.edges` rdeps depth 1 | ≤ 0.090 ms (p99) | ≤ 10 ms | PASS |
| **Editor-class request during T2, daemon side (ours)** | Scale `main`: run 1 1 436 calls, 13 > 3 ms (0.91 %), p99 ≤ 3 ms; **run 2 1 194 calls, 16 > 3 ms (1.34 %), p99 ≤ 4 ms**; run 3 1 224, 12 (0.98 %), ≤ 3 ms; run 4 (no poller) 1 153, 11 (0.95 %), ≤ 3 ms. Perf: 463 800 calls, p99 ≤ 0.5 ms (412 > 3 ms, 144 > 5 ms). `qob`: 372 calls, 0 > 3 ms | p99 ≤ 3 ms | **FAIL** in 1 of 4 scale runs (G4-2). All runs at the QoS clamp |
| T3 one file, T1 on `qob` (Bazel) | **0.81 s** median of 5 (0.72–1.36 s), no preparation run | ≤ 1.5 s | **PASS** (first measured) |
| T3 one file, T1 on `main` (Bazel) | **3.10 s** median of 5 (2.99–3.12 s), one Bazel command each; limit 1.5 s + this run's 2 159 ms tax = 3.66 s | ≤ 1.5 s + main tax (≤ 3.0 s) | **PASS** |
| First T3 after a daemon restart (`t3_one_file_prep`, INFO) | 13.55 s: 5 Bazel commands at +0.4, +3.4, +5.9, +8.5, +11.0 s. This reproduces round 5's 13.77 s and the §17.7 explanation (§17.6 follow-up 7) | — | INFO |
| T2 20k scope (closure ≈ 19 121): wall time per closure target; daemon peak | `main` 39.1 s → 2.04 ms, 32.8 → 1.72, 32.3 → 1.69, 32.3 → 1.69 ms; `qob` 11.0 s → 0.58 ms. Peak 96–100 / 359–371 MiB | ≤ 3 ms; ≤ 512 / 640 MiB | PASS |
| T2 full-scope R100k | 31.7 s, 55 / 163 MiB | ≤ 60 s; ≤ 512 MiB | PASS |
| P0 job behind T1 / behind a T2 shard (CI, ours) | T1: **9 ms** (waited 2 142 ms; the main-lane job ahead of it was done 2 133–2 138 ms after submission, before the P0 spawn in the journal). T2: 1.95 s | ≤ 500 ms + one T1 shard; ≤ 5 s + interrupt | PASS (G5-2 fixed) |
| Idle CPU (ours) | 0–0.0995 % (perf and scale) | ≤ 0.1 % | PASS (at the `ps` resolution) |
| R5M column | not run (R5M is INFO or stretch for the store; no R5M workspace generated) | — | NOT-VERIFIABLE |

Two tool notes, neither of which changes a status:
- In the merged report, `t3_one_file_main` takes the harness's `main_tax` (2 372 ms; limit 3.87 s), not the tax of the
  perf run that measured the T3 (2 159 ms; limit 3.66 s). §1.4 says "measured in the same run", so the perf report's
  3.66 s is the right limit. 3.10 s passes either limit.
- `perf-daemon.sh` copies `ws/*/log/daemon.log` to one file. With the R100k and R1M state in one `--work` HOME, the
  glob matches two files and the copy fails. I copied both logs by hand (`perf-r1m-daemon.log`, `perf-r100k-daemon.log`).

#### Plugin table (§1.4, WASM plugin in daemon mode)
| Row | Evidence this round | Status |
|---|---|---|
| Linear memory ≤ 64 MiB | `plugin/tests/daemon_memory.rs` `full_caches_stay_within_the_plugin_memory_budget` passes in `check.sh` (CI) | PASS |
| Editor provider cache hit ≤ 3 ms; miss ≤ 10 ms p99 (8 ms read); ≤ 1 blocking RPC | not measured by any gate tool (`bench report`: PENDING, owner WP25) | NOT-VERIFIABLE |
| Non-command plugin call, total IPC wait ≤ 10 ms | not measured (the host's `prof` call times include more than IPC waits; largest call 63.5 ms in R1M run a) | NOT-VERIFIABLE |
| Run Anything ≤ 150 ms; search ≤ 300 ms; export ≤ 500 ms; user command ≤ 1 s | not measured (PENDING, owners WP25/26) | NOT-VERIFIABLE |
| Late editor results during T2 on R100k, attributable | 0 late of 324 (R100k checklist) | PASS |
| Reconnect; `ensure` running ≤ 300 ms; cold ≤ 500 ms | item 4 PASS; `ensure` 8.1 ms median (worst 12.9); cold 65.3 ms (worst 97.5) | PASS |

#### §13.3 final status
| # | Item | Status |
|---|---|---|
| 1 | approval page | NOT-VERIFIABLE (host mode has no approval page; package acceptance and `process:` pin PASS) |
| 2 | `ensure` from the tick, detach, no call blocked | PASS (R1M 3/3, R100k) |
| 3 | close/reopen, no re-index | PASS |
| 4 | idle > 5 min → reconnect | PASS |
| 5 | engine upgrade during sync → re-exec, same pid | PASS |
| 6 | launcher replaced → `PinChanged` | PASS |
| 7 | plugin first → `Unpinned`; re-selection fixes it | PASS (R100k) |
| 8 | remote over SSH | NOT-VERIFIABLE (no SSH host) |
| 9 | zero attributable late editor results, also during T2 | **FAIL** on R1M (1 of 3 runs, 1 attributable call of 980); PASS on R100k |
| 10 | `kill -STOP`/`CONT` while typing | PASS |

### 5. Status of the round-5 findings
| Round 5 | Round 6 |
|---|---|
| G4-1 late editor results on R1M (item 9) | **Open**. With the new attribution, 1 of 3 runs still fails: its late call has a 63.5 ms plugin call (`gutter_actions`) in it. Raw late provider results: 2, 2, 0 per run. The attribution moved run b from FAIL to PASS |
| G4-2 editor daemon-side p99 on `main` (R1M) | **Open**. 1 of 4 scale runs over (1.34 %); the other three at 0.91–0.98 %, right under the 1 % edge (round 5: 2 of 4). The `file.owners` and priority changes did not clearly move it. Every daemon logged the priority-20 clamp, so this round cannot show whether the QoS classes help. An unclamped run is still needed |
| G4-3 steady RSS | Fixed, still holds (141–149 MiB) |
| G4-4 harness `footprint` | **Fixed**: the harness ran without the shim, did not hang, and labels its values "physical footprint (proc_pid_rusage)" |
| G4-5 ticks | Holds with one edge case: one 25.9 ms `handle_events` in R1M run a (round 5: ≤ 21.9 ms) |
| G4-7 items 1 and 8 | Unchanged: cannot be verified here |
| G5-1 T3 one file | **Fixed by definition and measured**: `qob` 0.81 s ≤ 1.5 s; `main` 3.10 s ≤ 3.66 s. The 13.77 s outlier reproduced as `t3_one_file_prep` 13.55 s (5 Bazel commands); fixing it is §17.6 follow-up 7 (WP24b), INFO for the gate |
| G5-2 `p0_wait_t1` | **Fixed**: 9 ms (R1M), 7 ms (R100k) |
| G5-3 flaky server test | **Fixed**: 0 of 300 failures; `check.sh --all` green twice |

### 6. Findings (round 6)
Major:
- **G4-2 (daemon-core / store): open.** Same edge as round 5: 0.91–1.34 % of editor calls over 3 ms during T2 on `main`
  at R1M, 1 of 4 runs over the 1 % that p99 ≤ 3 ms allows. Every measurement ran under the agent harness's priority-20
  clamp (logged by the new `sched:` line), so the gate cannot judge the QoS classes. To close it: either a Ref run with
  the daemon started outside the clamp (from a terminal or the IDE), or a further cut in per-call CPU.
- **G4-1 (plugin / host): open.** With the round-5 attribution, item 9 still fails in 1 of 3 R1M runs because one
  provider round trip had a 63.5 ms `gutter_actions` plugin call inside it. To decide: the attribution counts the
  plugin's whole call time, and the host's `prof` time includes descheduling. The plugin should log its own split
  (IPC wait vs CPU) for calls over 20 ms, so the next round can tell plugin work from scheduling.

Minor:
- **G6-1 (other / e2e-tools, `bench report`):** in a merged report, `t3_one_file_main` uses whichever `main_tax` the
  merge keeps, not the one from the run that measured the T3. Pair them by source file, or gate the row only in the
  per-run report.
- **G6-2 (other / scripts, `perf-daemon.sh`):** the daemon-log copy fails when one `--work` holds both scales; copy
  each workspace's log by its state-dir hash.

Reproduce: `/tmp/gd-fin-g6/tools/run-ref.sh perf100k gen1m perf1m main1 main2 main3 main4 qobt3 cla clb clc hqob hmain
s100k cl100k clunpinned`, after `scripts/e2e-daemon.sh --work /tmp/gd-fin-g6/e2e …` (it provides `e2e/bin`). Put
`tools/shim` first on `PATH` for `fpsample.sh`; the harness no longer needs it. Merged report: `daemon-e2e bench report
--scale R1M perf-results-R1M.tsv r1m-main{1,2,3,4}.tsv r1m-qob.tsv r1m-qob-t3.tsv h-qob.jsonl h-main.jsonl`.
