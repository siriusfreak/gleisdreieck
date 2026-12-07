# WP31 — integration and runtime: daemon e2e, §13.3 checklist, R100k/R1M Ref numbers (2026-12-07)

Machine: the reference machine (§16.6-2): Apple M1 Max, 10 cores, 64 GiB, macOS; Bazel 8.2.0 via bazelisk; OpenIDEA
v0.1.58-nightly.20261205 (`openidea-server --stdio`, host mode of `docs/runtime-harness.md`). Other engineers' agents
ran concurrently: load average 6–15 during the measurements below, so latency tails are pessimistic.

## 0. Blocker found first: the shipped daemon is not integrated

`crates/gd-daemon/src/main.rs` (WP22, integrator lines) registers only the query handlers. Lanes (WP22b), indexer
(WP23) and sync/builds/runs (WP24b) are never started: the production `gleisdreieckd` serves an empty index forever
(`scripts/e2e-daemon.sh --engine stock`: `hello` passes, "the first full T1 did not complete within 30 s (Ready)").
Also missing: `impl sync::IndexAccess for index::Indexer` (WP23; `put_aspect` must run on the indexer thread).

WP31 may not edit `main.rs`, so `crates/gd-daemon/examples/gleisdreieckd_wired.rs` (new file) is `main.rs` plus exactly
the wiring lines the three packages requested in `docs/IFACE-CHANGES.md` and an `IndexAccess` adapter (snapshots from
the query context; `put_aspect` → error, so T2 results are not stored in the index but the model, model files, run
configurations and diagnostics are produced). Every result below uses this engine, installed as `gleisdreieckd` next
to the launcher. **Integrator**: copy its `Wiring` into `main.rs`; **WP23**: implement `IndexAccess for Indexer`.

## 1. What was built

| File | What |
|---|---|
| `tools/daemon-e2e/src/{main,rpc,golden,e2e,scale}.rs` | `daemon-e2e e2e` (v2.1 goldens in daemon mode), `reopen` (restart: no re-index), `scale` (end-to-end Ref run with an editor probe); typed `Session` over WP27's frame client; 21 unit tests incl. a scripted daemon |
| `scripts/e2e-daemon.sh` | fixture copy, launcher+engine side by side, isolated `HOME`, `ensure` like the plugin, scenarios `e2e`, `reopen`, `scale` (`--gen`) |
| `tools/daemon-e2e/runtime/checklist.mjs` | §13.3 checklist on the real nightly: plugin installs, adopts the root through an `editor-focused` event, starts the daemon with `process.start(ensure)` |
| `crates/gd-daemon/examples/gleisdreieckd_wired.rs` | the integrated daemon (§0) |

## 2. CI criterion — e2e against real Bazel reproduces the v2.1 goldens in daemon mode

`scripts/e2e-daemon.sh --work /tmp/gd-v3-wp31/e2e --repository-cache <warm clone> all`:

| Check | ws-multilang | ws-minimal |
|---|---|---|
| index (T1, in-scope, summaries + direct deps) vs `query/index.json` | PASS (25 targets) | **FAIL** (below) |
| sync (`sync.start{Full}`) | PASS 21.3 s cold | PASS |
| sync diagnostics vs golden effects | PASS | PASS |
| model files `.project`, `.classpath`, JDT prefs, `pyrightconfig.json` (+ `model.files` ownership hashes) | PASS | PASS (`.bazelbsp/.bazelproject`) |
| `.bazelbsp/` aspect files (`aspect.txt`) | PASS (43 files) | PASS |
| run configurations vs `outputBase/runconfigs.json` | PASS (19 + 1 out-of-scope extra) | **FAIL** (below) |
| index after sync vs `outputBase/index.json` | SKIP (no `put_aspect`, §0) | SKIP |
| build of broken targets: exit + `diagnostics.txt` | PASS (12 lines) | PASS |
| reopen: index served at once (0.4 ms), base unchanged, sync state, run configs, ownership | PASS | PASS |

ws-minimal failures are real daemon defects (not harness):
1. **Root-package targets are never indexed** (`//:all_docs`, `//:root_greeting`, `//:upper`):
   `gd_bazel_cli::index_query::parse_package_list` drops empty lines, but `bazel query //... --output=package` prints
   the root package as an empty line (verified with `od -c`). Owner WP23. Fix: keep a blank line as package `""`.
2. **`srcs` naming rules become source files**: `//lib:greetings` (`srcs = [":greetings_0", ":greetings_1"]`) gets
   `srcs: ["lib/greetings_0", …]` and no deps; v2.1 (`TargetIndex::from_query`) turns srcs that are rules into deps.
   `gd_store::TargetRecord::from_query` (WP21) cannot see the package's rule names. Owner WP21/WP23.
3. **Run configurations include `manual` and `no-ide` tests inside the scope tier** (`//tests:fail_test`,
   `timeout_test`, `broken_dep_test`, `noide_test` are interleaved before the golden's entries): the scope tier uses
   `scope_bits(//...)` without v2.1's `manual`/`no-ide` exclusion. Owner WP24b (`sync/runconfigs.rs`).
Also seen: the T1 index contains the aspect package `//.bazelbsp/config` (Bazel's package list after a sync;
`label.complete` offers `//.bazelbsp`); T0 skips `.bazelbsp` but the authoritative list does not. Owner WP23.

Normalisations (documented in `golden.rs`): targets sorted by label, dependency lists sorted (v2.1 keeps attribute
order), `graph.edges` without `data` edges (v2.1 `DEP_ATTRS`), runs dir → `$DATA`.

## 3. Ref — R100k end-to-end sync + search + owners (`--gen`, `--profile realistic`, seed 1)

Two runs (`scripts/e2e-daemon.sh --gen /tmp/gd-v3-wp31/r100k --scale R100k`), whole workspace as scope
(`largeRepoTargets` raised: closure 101 840 > 100 000):

| Metric | Run 1 | Run 2 | Budget |
|---|---|---|---|
| first full T1 (`root.open` → `t1_complete`, main lane) | 15.0 s (Bazel cold) | 4.4 s | — |
| T2 full scope (98 489 targets, closure ≈ 101 840) | 42.4 s | 29.0 s | ≤ 60 s PASS |
| daemon peak RSS during T2 | 225 MiB | 270 MiB | ≤ 512 MiB PASS |
| `target.search` p50 / p99 | 0.46 / 1.50 ms | 0.44 / 1.45 ms | PASS |
| `file.owners`/`label.resolve`/`package.lookup` p99 cold / cached | 0.050 / 0.050 ms | 0.043 / 0.045 ms | PASS |
| editor-class probe during T2 (owners + resolve every 20 ms) p99 / max | 16.2 / 41.4 ms | 10.9 / 22.4 ms | — |
| editor calls over the plugin's 8 ms read budget during T2 | 27 / 1 396 | 21 / 1 008 | — |
| editor errors during T2 | 4 | 3 × `deadline` | — |
| index on disk / RSS steady / idle CPU | 26.8 MB / 153 MiB / 0 % | | PASS |

## 4. Ref — R1M (`--profile realistic`, 1 000 001 targets, 50 004 packages; scope 4 subtrees = 17 932 targets)

`bench report --scale R1M --mode ref` on `scale-R1M.tsv` (one run, load 13–15):

| Metric | Measured | Budget | Status |
|---|---|---|---|
| first full T1 on main (package list + 17 shards + commit 8 s) | 98.8 s | (warm `qob` 35 s, cold 70 s) | MISS vs the cold row |
| daemon peak RSS during the first T1 | 523 MiB | — | (above the 512 MiB peak row) |
| index-dir peak during the first T1 (lower bound) | 1 583 MB | ≤ 1.2 GB | **MISS** |
| index on disk | 375 MB | ≤ 400 MB | PASS |
| T2 of 17 932 targets, closure ≈ 50 882 | 51.4 s = 1.01 ms / closure target | ≤ 3 ms | PASS |
| daemon peak RSS during that T2 | 543 MiB | ≤ 512 MiB | **MISS** |
| `target.search` p50 / p99 | 1.24 / 5.94 ms | 5 / 10 ms | PASS |
| lookups cold / cached p99 | 0.063 / 0.045 ms | 5 / 1 ms | PASS |
| `label.complete` + `tree.children` p99, `graph.edges` rdeps p99 | 0.098 / 0.098 ms | 5 / 10 ms | PASS |
| editor-class probe during T2: p99 / max; > 8 ms; errors | 13.3 / 45.8 ms; 54 / 1 820; 4 × `deadline` | p99 ≤ 3 ms (T1 + T2) | **MISS** |
| RSS steady (after T2 + suite, model loaded) | 350 MiB | ≤ 256 MiB | **MISS** |
| idle CPU | 0 % | ≤ 0.1 % | PASS |

Latencies are client round trips over the socket (upper bounds of the daemon side).

## 5. §13.3 runtime checklist (real nightly, host mode; `checklist.mjs`)

| # | Item | Result |
|---|---|---|
| 1 | approval shows `ipc:` + `process:gleisdreieck-daemon` | PARTIAL: package accepted with both, server pinned `process:` to `<bin>/gleisdreieck-daemon` (grants.json); host mode has no approval page (client is the consent authority) |
| 2 | `ensure` via `process.start` from the tick; detaches; survives the group kill | PASS: connected 0.6–1.8 s after the first focused BUILD file; daemon ppid 1, own process group, no launcher left; no provider call ≥ 50 ms on ws-multilang (one first call 95–283 ms on R100k, see 9) |
| 3 | close window → daemon keeps running; reopen → reconnect on the first call, no re-index | PASS (same pid, `built_at_ms` unchanged; reconnect within 1–3 rounds) |
| 4 | idle > 5 min (reclaim) → reconnect + resume | PASS on R100k: host logged "reclaimed after 301.8 s idle"; next action reconnected in 0.94 s, same daemon pid |
| 5 | engine upgraded while a sync runs → re-exec at idle, same pid, clients reconnect | PASS ("exiting: Upgrade" → "serving … (pid 48469, after an upgrade)", plugin reconnected) |
| 6 | launcher replaced → host denies start → `PinChanged` text | PASS ("gleisdreieck-daemon changed since you approved it") |
| 7 | plugin first, daemon afterwards → `Unpinned` text; re-selecting fixes it | PASS (exact §7.4 text + [Open permissions]; after re-sending the grant the daemon started and connected) |
| 8 | remote project over SSH | N/A here: no SSH host; host mode *is* the server side of a remote project and the daemon started under that server's `HOME` (items 2–7) |
| 9 | zero late editor results (Settings › Plugins "slow calls") also while T2 runs | **NOT MET reliably** on R100k: `plugin_list` is not available remotely, so "late" = provider round trip ≥ 50 ms (`edit_soft`, the only way a result is dropped; upper bound). ws-multilang: 0/648 during sync. R100k (scope `analytics`, 17.9 k): during T2 0/228, 2/168, 2/176, 0/72; idle 0/160, 0/160, 1/160, 2/160 |
| 10 | `kill -STOP` the daemon while typing 30 s: no trap/Failed, answers, `CONT` → service | PASS: 764 calls in 30 s, p99 12 ms, max 23 ms, none ≥ 50 ms, no crash; service again after `CONT`, same pid |

Observations for WP25/WP26 (item 9): calls ≥ 50 ms also occur without a sync and right after adoption on R100k, so
the T2 sync is not the cause; adoption still runs the v2.1 `engine.open_project` and the in-WASM BUILD-index warm-up
(the explore run shows a fallback `bazel info` that is then "killed (project closed)") before daemon mode is
selected. The status item is refused from providers ("requires an invoking window"), as in v2.1.

## 6. Open issues (owners)

- Integrator: wire `main.rs` (§0); WP23: `IndexAccess for Indexer`, root package, `.bazelbsp` in T1; WP21/WP23:
  srcs-that-are-rules; WP24b: `manual`/`no-ide` in run configurations.
- WP22/WP25: build id — the plugin sends `gleisdreieck-plugin-0.1.0`, the daemon accepts only its own (`0.1.0`)
  under proto 0.x; the runtime checklist used an engine built with `GD_BUILD_ID=gleisdreieck-plugin-0.1.0`.
- WP22/WP23: editor-class requests during T2 exceed the 5 ms server deadline (`deadline` errors) and the 8 ms plugin
  budget (≈ 2–3 % of calls); R1M peak/steady RSS and T1 disk peak miss §1.4.
- U-42 (WP24b) and the real-monorepo re-baseline (U-33/U-44) were not run by WP31.

Reproduce: `scripts/e2e-daemon.sh all`; `cargo xtask gen-scale --out D --targets 100000 --emit
workspace,query-ndjson` + `scripts/e2e-daemon.sh --gen D`; `node tools/daemon-e2e/runtime/checklist.mjs --help`
(engine built with `--build-id gleisdreieck-plugin-0.1.0`, plugin package = `plugin/` with a fresh wasm).

## 7. Independent verification (verifier, 2026-12-07)

Re-run on the same machine (load 7–13), private target dir, Bazel under `/tmp/gd-v3-verify-wp31`:

- `scripts/check.sh daemon-e2e`: OK (21 tests); `cargo clippy -p gd-daemon --examples -D warnings`: clean.
- Blocker reproduced: `--engine stock` → "the first full T1 did not complete within 60 s (Ready)".
- `scripts/e2e-daemon.sh all` (wired): ws-multilang e2e + reopen PASS; ws-minimal index FAIL (root package
  `//:all_docs`, `//:root_greeting`, `//:upper` missing; `//lib:greetings` srcs `lib/greetings_0/1` instead of deps)
  and run configurations FAIL (`broken_dep_test`, `fail_test`, `noide_test` inside the scope tier), as in §2.
- R100k (`--gen`, realistic, seed 1, whole workspace): T1 14.6 s, peak RSS 194 MiB; T2 98 489 targets / closure
  ≈ 101 840 in 33.1 s, peak RSS 250 MiB; search p50/p99 0.44/1.47 ms; lookups 0.04 ms; rss steady 150 MiB; idle CPU
  0 %. Editor probe during T2: p99 10.8 ms, max 25.7 ms, 23/1 174 calls over 8 ms, no errors.
- Runtime checklist on the nightly (R100k, scope `ads`, Bazel outputs cleaned first): items 1, 2 (detach/connect),
  3, 6, 10 PASS; item 9: idle 0/160 late, during a 25.5 s T2 2/788 calls ≥ 50 ms (`lsp_completion` 67 ms,
  `plugin_language_visuals` 71 ms) → **not met**; item 2 "no call blocked": the first `lsp_completion` after
  adoption takes 80–122 ms (3 runs). R1M was not re-measured.

Harness fixes by the verifier:
- `e2e.rs`: `index-after-sync` with no aspect records after a successful sync is now **FAIL**, not SKIP (the missing
  `put_aspect` made the CI e2e green while the v2.1 outputBase index golden cannot be reproduced). ws-multilang e2e
  therefore fails until WP23 implements `IndexAccess`.
- `golden.rs`: `Scope::tags_allowed` matches v2.1's `attr("tags", "^((?!manual|no-ide).)*$", …)`, i.e. substrings
  (`manual-only` excludes too), not only exact tags.
- `checklist.mjs`: `--ws` is canonicalised (a `/tmp/…` spelling made `status --project` report another root:
  `9-sync-ran` failed with `NeverSynced` and completion returned 0 items); `3-reconnect-no-reindex` no longer passes
  vacuously when `built_at_ms` is 0 on both sides (also requires no T1 shard/commit lines in the daemon log after the
  close); the `pin` phase works without `--alt-launcher` (launcher + one byte).

Further observations (not WP31 files): after a daemon restart `status.index` reports `built_at_ms 0`,
`disk_bytes 0` (WP23); `connection setup: Invalid argument (os error 22)` ×4 in the daemon log during the checklist run (likely
connections whose peer had already closed when they were accepted; harmless but logged as errors, WP22); `status --project` does not
canonicalise a symlinked project path (WP22).
