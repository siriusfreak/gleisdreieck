# gleisdreieck — Design v3 (delta): `gleisdreieck-daemon` for monorepos with millions of Bazel targets

Status: **design delta v3.1** (2026-12-06; revises v3.0 after the reviews
[`review-v3-feasibility.md`](review-v3-feasibility.md), [`review-v3-scale.md`](review-v3-scale.md) and
[`review-v3-engineering.md`](review-v3-engineering.md); every issue and its resolution is listed in §16), with the
**v3.2 re-baseline** of the §1.4 budgets from the measured implementation (2026-12-07, §17). This document
extends [`DESIGN.md`](DESIGN.md) v2.1; it does not replace it.
Where this document says nothing, v2.1 holds. Where a v3 section names a v2.1 section as **superseded in daemon
mode**, v2.1 still holds **unchanged in fallback mode** (§7).
Inputs: [`research/verify-daemon-host.md`](research/verify-daemon-host.md) (host facts, authoritative for host
behaviour), [`research/scale-millions.md`](research/scale-millions.md) (measurements, tiers, index format),
[`research/daemon-split-map.md`](research/daemon-split-map.md) (what moves where). Source precedence of v2.1 §0.2 applies;
`verify-daemon-host.md` ranks with the other `verify-*.md` files.
Audience: the engineers of WP19–WP31 (§12). Read §0, §2, §6.0 (plugin IPC discipline), your package in §12 and the
sections it lists. Review issue ids used below: `F-*` feasibility, `S-*` scale, `E-*` engineering (§16).

---

## 0. Decisions added in v3

| # | Decision |
|---|---|
| D13 | Large repositories are served by a **native per-workspace daemon** (`gleisdreieckd`, started through the stable launcher `gleisdreieck-daemon`). The WASM plugin becomes a thin client (UI, per-file Starlark editing, RPC). The v2.1 in-WASM engine stays, unchanged in behaviour, as the **fallback** for small repos and for hosts where the daemon is unavailable (§7). |
| D14 | Transport = host `ipc` interface (`ipc:<path>`, API ≥ 1.4) over a **Unix domain socket** in one flat, fixed directory `~/.cache/gleisdreieck/run/` (on Linux hosts whose home directory
is not on a local filesystem: `$XDG_RUNTIME_DIR/gleisdreieck/`, a second optional grant, §3.2). **Never TCP**, no loopback WebSocket, no other listener. Windows named pipes are designed (§3.10) but ship later (WP30); Windows uses the fallback until then. |
| D15 | There is no host push for IPC. The plugin **polls**: every reply carries the session's latest event sequence number; timers drain events while the daemon is busy (§4.4, §6.5). |
| D16 | Protocol = 16-byte-header (with request id) length-prefixed **JSON** frames, typed methods in the new shared crate `gd-proto`. Every reply is bounded (editor ≤ 16 KiB, default ≤ 256 KiB, hard ≤ 1 MiB − 16) and every list is **paged**. "Send me the index" does not exist. |
| D17 | Interactive questions (search, owners, completion, resolution, tree, graph) are answered **only from the daemon's index**, never by running Bazel. Bazel is never on the editor path. |
| D18 | Data tiers (scale-millions §6): **T0** filesystem package skeleton, **T1** global target index from sharded streamed queries kept current per package (lazy-first, then background full), **T2** aspect sync **scoped by the project view**, sharded, **T3** on-demand per-file analysis (Query Sync model). A T2 sync whose **estimated analysis closure** (not merely its scope; S-2) exceeds `largeRepoTargets` (default 100 000) never starts automatically. |
| D19 | The index is a **hand-rolled on-disk store** (`gd-store`): immutable sorted segments + per-package overlay + compaction, resident block indexes, `pread` + block cache. No database or search crate. `fst` is the only pre-approved addition, and only if WP21 benchmarks miss §1.4. |
| D20 | Daemon concurrency uses `std` threads and channels only (no async runtime). New dependencies: `libc` (Unix system calls, native crates only), the `raw_value` **feature** of `serde_json`, `memchr` (already in `Cargo.lock`). `windows-sys` comes with WP30. Nothing else (§10.4). |
| D21 | The host pins `process:` programs by path **and file hash**. The pinned program is the small, frozen **launcher** `gleisdreieck-daemon` (released once as `launcher-v1`; release pipelines re-attach that artifact byte for byte, never rebuild it), which only locates and `exec`s the engine `gleisdreieckd` installed **next to it** (§3.1). Engine upgrades therefore do not require re-approval (§3.6). |
| D22 | The daemon **mirrors the host's consent** as a *cooperative* guard, not a security boundary (§8.1): it runs Bazel only for project roots that a connected client reports as trusted and granted (`process:bazel`/`bazelisk`), and writes project files only for roots that report `project.write`. The daemon executes nothing but Bazel and a fixed read-only `git` argv set, with daemon-composed, validated arguments (§8). The security boundary is the private run directory, the 0600 socket and the peer-uid check. |
| D23 | One daemon per **Bazel workspace** (canonical workspace root). Several project roots, IDE windows, IDE instances and CLI clients share it. One Bazel command at a time per output base, across all of them; the daemon has **two Bazel lanes** (main output base, and the separate query output base `qob` used for indexing in large repos, §5.3). |
| D24 | The index format is **portable and versioned** (workspace-relative paths only, little-endian, explicit format version), so a CI-built index can later be imported and brought up to date by delta (Later, §5.6.8). Seeding a new git worktree from a sibling worktree's local index is **in scope** (M5, §5.6.8). |
| D25 | **Plugin IPC discipline** (v3.1, F-B2/E-8): the plugin has one call queue per instance, so outside explicit user commands and the search/Run Anything popups **no plugin call waits on IPC for more than 10 ms in total**, and editor providers read for at most **8 ms** measured with the monotonic clock. No long polls, no `begin_task` held across daemon waits, `ensure` started with `process.start` and polled from ticks. Writes never block: credit-based flow control (§4.6). Normative in §6.0. |
| D26 | **The user's Bazel server is not ours to tax** (v3.1, S-1/S-4): in large repositories (T0 > 10 000 packages, or last T1 > 200 000 targets) all T1 indexing runs on the separate query output base `qob` with `--notrack_incremental_state --nokeep_state_after_build`; those flags are never sent to the main output base; the daemon never shuts down the main server without asking; configuration-affecting `sync_flags` disable automatic T3 (§5.3). |
| D27 | **Protocol compatibility** (v3.1, E-9): proto **0.x** (exact match + `build_id`) until the first daemon release, then 1.0; every wire type is owned by `gd-proto` (no re-exported internal types), all structs tolerate unknown fields, all enums have an `Unknown` catch-all, events are decoded item by item; a **bootstrap subset** (frame header, `hello`, `ping`, `daemon.shutdown`, the `ensure` argv/JSON) never changes; the daemon serves proto majors N and N−1 (§4.11). |
| D28 | **Daemon-native sync** (v3.1, E-4): the daemon's own scheduler owns the Bazel lanes and runs T1/T2/T3/heap probes as daemon-native code over the pure crates (gd-bazel-cli, gd-bep, gd-sync, gd-runtest). gd-engine runs inside the daemon only for user builds/tests/commands, reaching Bazel through `DaemonHostIo` (whose spawns the scheduler admits as P0 on the main lane). gd-engine's `Job` stays private; the v3.0 `SyncBackend` refactor of `sync/job.rs` is dropped (§11.2). |

---

## 1. Goals, non-goals, scale targets

### 1.1 Goals
1. Full plugin functionality (v2.1 §1.3 MVP rows) on main repositories of **1 M targets**, and browse/search/navigate/run
   on **5 M targets**, with IDE responsiveness independent of repository size.
2. Analysis-backed language-server models (`.classpath`, `pyrightconfig.json`, …) for the **project scope** (project
   view), plus **on-demand** analysis of files the user opens outside the scope.
3. Survive the host's process rules: idle reclaim, window close, plugin restarts, and our own daemon crashes, without
   losing index work or leaving orphaned Bazel clients.
4. Keep the fallback in-WASM engine for small repositories without the daemon, with explicit guards so that it fails
   **loudly and early** instead of silently at 35–55 k targets (daemon-split-map §1.1).
5. Reuse the existing `gd-*` crates: gd-engine runs natively inside the daemon, behind seams added in v3.

### 1.2 Non-goals (v3.0)
- Whole-repository aspect sync at 1 M+ targets (measured 224 s and 9.8 GB Bazel heap on synthetic 1 M; real repositories
  are 2–5× worse). Users scope with the project view; T3 fills gaps.
- Remote/CI-built index import (format prepared, D24; feature Later).
- Windows daemon (WP30, Later). Windows users get the fallback.
- A native file watcher in the daemon (no `notify` crate, no inotify use). Change detection uses plugin
  `files-changed` events, `git`, and stat sweeps (§5.5.1).
- Cross-workspace features (one daemon never serves two workspaces).
- Analysis of external repositories beyond what T2/T3 aspects reach.

### 1.3 Scale model (reference repositories)

| Name | Targets (main repo) | Packages | Source files | `.bzl` | Avg deps / target | Label length | Use |
|---|---|---|---|---|---|---|---|
| R100k | 100 000 | 10 000 | 400 000 | 300 | 8 | ≈ 50 B | CI perf, T2 full-scope tests |
| R1M | 1 000 000 | 50 000 | 4 000 000 | 1 500 | 8 | ≈ 50 B | primary acceptance |
| R5M | 5 000 000 | 250 000 | 20 000 000 | 5 000 | 8 | ≈ 50 B | stretch acceptance (store and T1 only) |

Typical T2 scope on R1M/R5M: 20 000–200 000 targets. External repositories: 0–200, 10²–10⁵ targets each, indexed on
demand. Synthetic workspaces are produced by the WP27 generator (§12.3).

### 1.4 Budgets (acceptance numbers; **re-baselined in v3.2**, 2026-12-07, §17)

The v3.1 numbers were provisional (S-12). v3.2 (§17) re-baselines them from the Ref runs on the reference machine
(§16.6-2: Apple M1 Max, 10 cores, 64 GiB RAM, APFS SSD, macOS) with Bazel 8.2.0 on the synthetic `--profile realistic`
workspaces, which remain the gating numbers (§16.6-3). The real-monorepo check (U-33/U-44) is still open and only
informs the rows marked **Bazel**. Each number has an acceptance **kind** (E-17 as amended by §16.6-2): **CI** = run
locally against `fake-bazel` (WP27b) and generator output, at most R100k, asserted at 3×; **Ref** = measured on the
reference machine with real Bazel, report from `scripts/perf-daemon.sh` / `scripts/e2e-daemon.sh` checked into
`docs/reports/`, asserted at 1×; **INFO** = reported, not gating. Ref workspaces use the generator's
`--profile realistic` (§12.3), never the bare profile. R5M rows that need a 5 M-target Bazel load are INFO: R5M is
stretch acceptance for the store and T1, and its realistic workspace (≈ 20 M files) is not generated for the gate.

Each row also has a **bound** (v3.2, §17.1):
- **ours**: time or memory spent in daemon code. Gated strictly. A miss is a defect in our code. It is not
  re-baselined without a new design decision.
- **Bazel** / **FS**: dominated by Bazel's own loading/analysis or by the filesystem. These rows are **guards**, set at
  the measured worst case plus a margin. They catch regressions in how we drive Bazel (more or larger commands, lost
  overlap, wrong flags), not Bazel's own speed. The daemon's share of a Bazel-bound row is a separate **ours** row.

Measurement rules (v3.2):
1. A Ref run starts on a quiet machine: 1-minute load average ≤ 2, no other Bazel server busy. A value measured under
   load counts only if it passes. All v3.2 evidence was taken under load 5–52 from concurrent work, so the guards are
   conservative.
2. Memory on macOS is the **physical footprint** (`proc_pid_rusage` `ri_phys_footprint`; peak
   `ri_lifetime_max_phys_footprint`), the figure macOS itself uses for memory pressure. `ps` RSS also counts freed
   allocator pages that macOS reclaims lazily. RSS is reported and must stay ≤ 1.25 × the budget. On Linux the budget
   applies to RSS.
3. **Daemon share** of a Bazel-bound job = its end-to-end wall time minus the wall time of its Bazel commands (from
   the daemon log).
4. **Main tax** = the R-3 method (S-1): a one-package `bazel query` on the user's main server after a full T1, minus
   the same probe on an idle graph (3 warm-ups; baseline = the lower of before-T1 and after-`qob`; WP27 `bench tax`).
5. **P0 waits** (`bench jobs`, §17.7) come from the daemon's job journal. The main-lane command the P0 job waited for
   is the one whose `done` record comes before the P0 job's `spawn` record in the journal. A `done` record has no
   time stamp, so its end is taken as the earlier bound of the two journal reads around it. That errs high by at most
   one 5 ms poll.

Daemon process (excluding Bazel's own JVM):

| Metric | R1M | R5M | Kind | Bound |
|---|---|---|---|---|
| Memory steady (index open, idle, block cache warm; also after T2/T3 jobs have finished) | ≤ 256 MiB | ≤ 768 MiB | Ref | ours |
| Memory peak (full T1 re-index **with the old generation still served**, edge arrays included, plus one T2 shard in flight) | ≤ 512 MiB | ≤ 1.5 GiB | Ref | ours |
| Index on disk (T0+T1, without aspect records) | ≤ 400 MB | ≤ 2 GB | Ref | ours |
| On-disk peak during a full T1 rebuild (old base + new base + runs; S-17) | ≤ 1.2 GB | ≤ 6 GB | Ref | ours |
| Index open after restart (MANIFEST + resident arrays) | ≤ 1 s | ≤ 3 s | Ref | ours |
| T0 walk (packages, BUILD files, `load()` edges) | ≤ 3 s | ≤ 15 s | Ref | FS |
| Reconciliation (daemon start, first `root.open`, `vcs-changed`; §5.5.1 strategy of v3.2, U-43) on the realistic checkout (3.8 M files at R1M) | ≤ 1 s | ≤ 5 s | Ref | ours |
| T1 full, end-to-end (package list → MANIFEST commit), `qob`, Bazel warm, `streamed_proto` | ≤ 55 s | ≤ 275 s (INFO) | Ref | Bazel |
| T1 full, end-to-end, `qob`, Bazel cold (first `qob` start excluded, U-41) | ≤ 70 s | ≤ 6 min, in the background (INFO) | Ref | Bazel |
| T1 full, end-to-end, **`main` lane** (default, §16.6-4), cold or warm | ≤ 100 s | INFO | Ref | Bazel |
| T1 full, **daemon share** (any lane) | ≤ 10 s | ≤ 50 s | Ref | ours |
| T1 full, `streamed_proto` decoding, CPU time over all shards (WP29) | ≤ 2 s | ≤ 10 s | Ref | ours |
| **Main tax** after a full T1 with `queryServer = separate` (`qob`) | ≤ 50 ms | ≤ 50 ms | Ref | ours |
| **Main tax** after a full T1 with `queryServer = main` (default): reported in the status tooltip and `docs/daemon-install.md` (§5.3.6, §7.4); guard | ≤ 3.0 s | INFO | Ref | Bazel |
| T1 incremental, one BUILD file changed → `IndexChanged`, after the 2 s debounce, main lock free (U-45) | `qob` ≤ 1 s; `main` ≤ 3.5 s (guard) | `qob` ≤ 2 s; `main` INFO | Ref | ours (`qob`) / Bazel (`main`) |
| T1 incremental, `.bzl` loaded by 100 packages | `qob` ≤ 3 s after debounce; `main` INFO | same | Ref | ours (`qob`) |
| T1 incremental, save of a 100 000-target macro package (S-6) | `qob` ≤ 5 s; overlay growth ≤ 2 MB per save; no full compaction; `main` INFO | same | Ref | ours (`qob`) |
| `target.search`, 50 hits, query mix of 1–12 bytes (daemon side) | p50 ≤ 5 ms, p99 ≤ 10 ms | p50 ≤ 15 ms, p99 ≤ 30 ms | Ref | ours |
| `file.owners`, `label.resolve`, `package.lookup` (daemon side) | ≤ 1 ms cached block, ≤ 5 ms cold | same | Ref | ours |
| `label.complete`, `tree.children` page | ≤ 5 ms | ≤ 5 ms | Ref | ours |
| `graph.edges` rdeps depth 1, ≤ 500 rows | ≤ 10 ms | ≤ 20 ms | Ref | ours |
| Editor-class request while a T1 build **and** a T2 shard run (Bazel saturating the cores; S-18), daemon-side time from dispatch to reply written | p99 ≤ 3 ms | p99 ≤ 5 ms | Ref | ours |
| T3 one file, closure already analysed, no T2 shard running, the root's S1–S6 preparation cached: request → `AnalysisReady`. T1 on `qob` (`queryServer = separate`: the main server holds no T1 graph) | ≤ 1.5 s | ≤ 1.5 s | Ref | Bazel |
| Same, T1 on **`main`** (default). T3 always runs on the main lane, so it pays the main tax once (§17.7) | ≤ 1.5 s + the main tax measured in the same run (at most its 3.0 s guard) | INFO | Ref | Bazel |
| T2: 20 000-target scope in R1M-realistic, closure measured and reported (S-2) | ≤ 3 ms wall time per **closure** target warm; daemon peak ≤ 512 MiB | — | Ref | Bazel; memory ours |
| T2: full-scope sync of R100k (scope = closure) | ≤ 60 s; daemon peak ≤ 512 MiB | — | CI (fake-bazel) + Ref | ours |
| P0 job (IDE build) waiting behind background work | ≤ 500 ms + one T1 shard; behind a T2 shard ≤ 5 s + interrupt (§5.3.2) | same | CI | ours |
| Idle CPU (no clients, no jobs) | ≤ 0.1 % average; no busy wake-ups | same | Ref | ours |

Bazel-side figures (not ours; reported in the status tooltip): after a full T1 at R1M-realistic the user's main server
retains ≈ 1.74 GB of heap (`queryServer = main`), against 26–27 MB in `qob` with `--nokeep_state_after_build` while the
main server stays untouched (WP27, perf-daemon R1M). Real repositories may be 2–5× heavier (U-33). Policy in
§5.3.5–5.3.6; the main-lane trade-off is spelled out for the product owner in §17.4.

WASM plugin in daemon mode (all IPC waits measured with the monotonic clock, §6.0):

| Metric | Budget |
|---|---|
| Linear memory, steady, at any repository size | ≤ 64 MiB (of 256 MiB); client caches ≤ 32 MiB (§6.7) |
| Editor provider, cache hit (wasm) | ≤ 3 ms (native measurement × 5 rule, v2.1 §3.2) |
| Editor provider, cache miss, one RPC | ≤ 10 ms p99 in total; **fixed 8 ms read budget**; miss → *unknown*, never a block |
| RPCs per editor provider call | ≤ 1 blocking; prefetches are fire-and-forget |
| Any non-command, non-popup plugin call (ticks, events, exports, providers): total IPC wait | ≤ 10 ms (D25) |
| Run Anything suggest / run-config completion | ≤ 150 ms |
| Search provider | one RPC per call, read ≤ 300 ms |
| `execution_configurations` export | cache file + at most one ≤ 500 ms RPC |
| User command (view render/detail, `daemon-*` commands) | ≤ 1 s blocking; MCP `bazel_query` ≤ 3 s (§6.0) |
| Late editor results (Settings › Plugins) while a T2 sync runs on R100k, **attributable to the plugin or the daemon** (§13.3 item 9). Host-side stalls are reported, not counted | 0 |
| Reconnect after daemon restart | first tick after the restart; `ensure` against a running daemon ≤ 300 ms; cold start to socket ready ≤ 500 ms (both measured in the launcher, not in a plugin call) |

---

## 2. Architecture overview

```
                OpenIDEA host (desktop, or openidea-server for remote projects)
 ┌────────────────────────────────────────────────────────────────────────────────┐
 │ WASM plugin "gleisdreieck" (thin in daemon mode)                               │
 │  editor/* (Starlark, .bazelproject, .bazelrc) ─ World ─┐                       │
 │  run/* (launch via start_run, test tree)               ├─ IndexQuery ──┐       │
 │  ui/* (targets view, search, status, MCP)              │               │       │
 │  events.rs/effects.rs ── Backend::{Local(Engine) | Remote(daemon::Client)}     │
 │                     fallback: v2.1 Engine+SdkHostIo   │ ipc read/write (≤1 MiB) │
 └───────────────────────────────────────────────────────┼────────────────────────┘
      process.start "gleisdreieck-daemon ensure" (polled) │ ~/.cache/gleisdreieck/run/<h12>.sock (0600, dir 0700)
                                                          ▼
 ┌────────────────────────────────────────────────────────────────────────────────┐
 │ gleisdreieckd (one per Bazel workspace; detached: own process group/session)   │
 │  listener + sessions + outboxes ── dispatch ─┬─ query pool ─► gd-store Snapshot│
 │                                              └─ engine thread: gd_engine::Engine│
 │  index/: T0 walker, T1 full + lazy + delta     + DaemonHostIo (std processes)  │
 │  sync/:  T2 shards, T3 coalescer, info pool     lanes: main + qob, P0/P1/P2    │
 │  gd-store: segments + overlay + aspect records  model writers (std::fs)        │
 └───────────────┬────────────────────────────────────────────────────────────────┘
                 │ argv only, daemon-composed (bazel/bazelisk, git read-only)
                 ▼
        bazel client ─► main Bazel server (user's; builds, T2/T3)  +  qob server (T1 indexing, large repos)
                        one command at a time per output base
```

Modes per project root: **Daemon** (all Bazel work, index, sync, model files in the daemon; plugin keeps editing, UI,
run launches) or **Fallback** (v2.1 unchanged, with guards, §7). Selection: §7.2.

Data flow on first open of an R1M repository: `ensure` (started with `process.start`, polled from ticks) → daemon binds
socket (≤ 500 ms) → T0 walk (≤ 3 s; packages tree, hint names) → **lazy T1** for packages the user touches (focus, tree
expansion, label resolution) at priority P1 in `qob` → **background full T1** in `qob` (P2; authoritative package list
first, then project-view packages, then the rest) → T2 on the main server only for the project-view scope whose
estimated closure is below `largeRepoTargets` (or after explicit confirmation) → T3 per opened file on demand.

---

## 3. Process model

### 3.1 Binaries

| Binary | Crate | Role | Changes |
|---|---|---|---|
| `gleisdreieck-daemon` | `tools/gd-launcher` (std + `libc`; released once as `launcher-v1`) | The **only** program the host pins (`process:gleisdreieck-daemon`). Finds the engine (lookup below) and `exec`s it with the same argv (Unix `exec` keeps the pid the host tracks). ≤ 200 lines; no protocol knowledge. | Practically never. A change is a deliberate `launcher-v2` with release notes "requires re-approval". Release pipelines download and re-attach the `launcher-v1` artifact and verify its sha256; they never rebuild it (E-13). |
| `gleisdreieckd` | `crates/gd-daemon` (`[[bin]]`, built with `[profile.daemon]`, §10.1) | Engine: `ensure`, `serve`, `stop`, `status`, `print-meta`, `index` subcommands. | Every release. |

Engine lookup in the launcher (v3.1, F-M6/E-2/E-12; first match wins; each candidate must be a regular file owned by
the current uid or root, not group/world-writable, in a directory with the same property). `D` = the directory of the
launcher path **as invoked** (`argv[0]` if absolute, else `current_exe()`), with the final component **not** resolved;
the host spawns the pinned path with only its parent canonicalised (`_ref/openidea/crates/ide-extension/src/ledger.rs:475-491`),
so for Homebrew `D` is `/opt/homebrew/bin`. `R` = the directory of `realpath(launcher)`.
1. `D/gleisdreieckd` — `cargo install` (both in `~/.cargo/bin`), `install.sh` (both in `~/.local/bin`), Homebrew (the
   `gleisdreieck-daemon` formula installs `bin/gleisdreieckd`, which Homebrew links next to the launcher's link).
2. `D/../libexec/gleisdreieck/gleisdreieckd` — release tarball layout extracted in place.
3. `R/gleisdreieckd`, then `R/../libexec/gleisdreieck/gleisdreieckd` — a launcher symlinked from elsewhere.
4. Debug builds only (`cfg(debug_assertions)`): `$GLEISDREIECK_ENGINE` (absolute path). Release launchers ignore it.

There is no version scan of a shared directory (the v3.0 rule "highest semver under `~/.local/share/…`" is removed: it
let any writer of that directory run code through the approved launcher and could pick an incompatible major). The
engine is trusted exactly like the launcher; replacing it is equivalent to replacing the launcher (§8.8).
Nothing found → exit 3 with `{"ok":false,"code":"engine_missing",…}` on stdout (§3.3 JSON).

### 3.2 Paths and discovery

All paths are computed by `gd_proto::paths` (pure, compiled into plugin, daemon and tests; the launcher does not need
them).

| Item | Path | Notes |
|---|---|---|
| Run directory | `~/.cache/gleisdreieck/run/` | 0700, owner = uid, not a symlink (checked with `lstat` on every start; parents `~/.cache/gleisdreieck` likewise, created 0700). Fixed: the host's `ipc:` grant matches the parent directory textually. Never honours `XDG_CACHE_HOME` (the grant is static). |
| Run directory, non-local home (Linux) | `$XDG_RUNTIME_DIR/gleisdreieck/` | Used when `statfs(~/.cache)` reports NFS/CIFS/FUSE/AFS (F-M8, E-24). Second optional grant `ipc:$XDG_RUNTIME_DIR/gleisdreieck/*` (the host expands `$XDG_RUNTIME_DIR/`, `capability.rs:240-266`). The plugin tries this name first; the host answers cleanly when the variable is unset. macOS: no equivalent; the host-id rule below prevents cross-host damage. |
| Lock | `run/<w12>.lock` | **Next to the socket** in the fixed run dir (F-M7, E-5), never in the env-dependent state dir. `flock`ed for the server's lifetime. Content (rewritten by the holder): `{pid, host_id, boot_id, state_dir, version, started_ms}`. `host_id` = `/etc/machine-id` or `IOPlatformUUID`. |
| Workspace socket | `run/<w12>.sock` | `w12` = first 12 hex chars of `gd_core` fnv1a64 (`persist::root_hash`) of the **canonical** workspace root (`realpath`). 0600. |
| Temporary bind name | `run/<w12>.t` | Bound under the lock, then `rename`d to `<w12>.sock`; shorter than the final name, so the length limit below covers it (F-m3, E-6). |
| Project alias | `run/<p12>.sock` → symlink to `<w12>.sock` | `p12` = same hash of the **project root string exactly as the host reports it**; `ensure` hashes its raw `--project` argument without canonicalising (closes U-38). Created for every root the daemon has served whose `p12 ≠ w12`; also for `serve --workspace X` (both X as given and `realpath(X)`) and `serve --alias <root>…`. Persisted in `<state>/aliases.json` and recreated at every `serve` start; **left in place on exit** (a dangling alias fails `connect` harmlessly) (F-m4, E-25). `connect()` follows the symlink; the host's grant check only looks at the text. |
| State directory | `$GLEISDREIECK_STATE_DIR` else `${XDG_CACHE_HOME:-~/.cache}/gleisdreieck/ws/<w16>/`; non-local home: `/var/tmp/gleisdreieck-<uid>/ws/<w16>/` | 0700: `daemon.json`, `log/`, `index/`, `jobs/`, `bep/`, `runs/`, `shards/`, `qob/` (separate query output base, §5.3.6), `aliases.json`, `storage.json`. Recorded in the lock file; a `serve`/`ensure` that computes a different state dir while the lock is held reports `already_running{pid, state_dir}` and starts nothing. |
| Daemon config (optional) | `~/.config/gleisdreieck/daemon.toml` | Bazel program path override, `[env]` overrides, resource limits (`qob_heap_mib`, `disk_budget_gb`, block cache), `trust_all_from_cli`. Never written by the daemon. |
| Per-user registry | `~/.cache/gleisdreieck/daemons.json` | Live daemons `{w12, pid, workspace, git_common_dir, last_active_ms}`; used for worktree seeding and LRU idle exit (S-10). |

The plugin connects to `gd_proto::paths::socket_for_project(root)`: first the `$XDG_RUNTIME_DIR/gleisdreieck/<p12>.sock`
form (Linux only), then `"~/.cache/gleisdreieck/run/" + p12 + ".sock"` (unexpanded `~/` form; the host expands it with
the server process's `$HOME`). If that fails and the plugin's root string has an ancestor directory containing
`MODULE.bazel`/`REPO.bazel`/`WORKSPACE*` (found with `project.read`), it also tries the hash of that ancestor string. The
plugin never reads environment variables.

Path length (F-m3, E-6): `sun_path` is 104 bytes on macOS and 108 on Linux including the NUL; following
verify-daemon-host §1.2 the limit is **96 bytes for the longest name ever bound** (`<w12>.sock`, 17 characters).
`gd_proto::paths::max_home_len()` = 96 − 42 = **54** characters of `$HOME` for the `~/.cache` form (unit-tested on both
OSes). Longer → `code = "path_too_long"`; the plugin then uses the fallback and tells the user the computed limit (§7.4).
Hash collisions (48 bits, per user) are detected in `hello`: the daemon reports its workspace root and the plugin
verifies that its project root lies inside it (§4.3).

### 3.3 Who starts the daemon

1. **The plugin** (normal case): `process.start("gleisdreieck-daemon", ["ensure", "--project", <root>, "--proto",
   <major>, "--client", "openidea/<plugin version>", "--deadline-ms", "3000", "--json"])` — **non-blocking** (v3.1,
   F-M4/E-23; `process.start` returns a `child` handle, `_ref/openidea/wit/io.wit:202-230`). Started only from the root's
   tick timer `gd.tick.<h>` or a command; the plugin then polls `child.wait(0)` and reads its stdout from later ticks
   (each poll ≤ 1 ms, D25). The handle uses one of the 8 process slots for ≤ 3 s. If the host kills the launcher's group
   (window close, idle reclaim, leader exit — `api.rs:694-706`), the server is unaffected once it has called `setsid`; if
   it had not yet, the next tick simply runs `ensure` again. Never from providers, exports, MCP or `gd.warm`.
2. **The user**: `gleisdreieck-daemon serve --workspace <dir> [--alias <root>…]` in a terminal, or a launchd/systemd user
   unit written by `install.sh --service` (`serve --foreground`; §9.5). The plugin then needs only the `ipc:` grant.
3. **CLI tools** (`gleisdreieck-daemon status|stop|index`) talk to a running daemon over the same socket.

`ensure` algorithm (engine side, after the launcher's `exec`). All waits share the `--deadline-ms` budget (default
3000 ms, hard cap 3 s); when it runs out `ensure` prints `starting` (the server keeps starting) instead of blocking.
1. Resolve the workspace: walk up from `--project` (canonicalised for the walk only) to the first directory containing
   `MODULE.bazel`, `REPO.bazel`, `WORKSPACE`, `WORKSPACE.bazel` or `WORKSPACE.bzlmod`. None → `no_workspace`.
2. Compute `w12`, `p12` (from the **raw** `--project` string), run and state directories; choose the run directory by
   `statfs` (§3.2); harden directories (§8.2); check the path length.
3. Try to connect to `<w12>.sock` and send `hello` (bootstrap subset, §4.11). Compatible → create/refresh the `<p12>.sock`
   alias (via `root.alias`; the running daemon creates it), print the result, exit 0. A daemon that reports
   `upgrade_pending` is handled by §3.6 without waiting.
4. Otherwise open `run/<w12>.lock` and `flock(LOCK_EX|LOCK_NB)`:
   - Held, and its content names another `host_id` → `other_host{host}` (never touch that host's socket; F-M8, E-24).
   - Held by this host → another `ensure`/`serve` is starting the daemon: poll-connect every 20 ms within the deadline,
     then step 3, else `starting`.
   - Acquired → remove a stale `<w12>.sock` (only now, under the lock) and start the server **passing the locked fd**
     (E-23: `flock` locks belong to the open file description, so there is no unlocked gap between `ensure` and the
     server; 20 concurrent `ensure`s start exactly one server):
     `sys::spawn_detached(current_exe(), ["serve", "--workspace", ws, "--from-ensure", "--lock-fd", "3"])`, the only
     `unsafe` in the daemon besides the other `sys/` calls. Its `pre_exec` closure does exactly, in this order:
     `setsid()` (failure is fatal: the child exits 70), `dup2(lock_fd, 3)`, then closes every fd ≥ 4 — `close_range(4,
     ~0)` on Linux ≥ 5.9, otherwise a loop up to `sysconf(_SC_OPEN_MAX)` computed **before** `fork` (F-B1, E-1). There
     is **no `process_group(0)`**: Rust's std calls `setpgid` before the `pre_exec` closures (`library/std/src/sys/
     process/unix/unix.rs:347` vs `:388`), which makes the child a group leader for which `setsid` fails with `EPERM`
     (reproduced by the feasibility probe; the host's own daemon calls only `setsid`, `crates/ide-host/src/daemon.rs:
     187-193`). `O_CLOEXEC` alone is not enough: it covers only fds we open, and an inherited host pipe fd would keep the
     host's reader blocked. stdin/stdout/stderr = `/dev/null` / append-only `log/daemon.log`, `current_dir(state dir)`,
     environment = inherited minus `GLEISDREIECK_*` debug variables, plus `daemon.toml [env]` overrides.
5. Wait until the socket accepts and answers `ping` (poll every 20 ms within the deadline). The launcher process must not
   exit earlier: the host SIGKILLs the launcher's process group when it exits (verify-daemon-host §2.3), and the server
   has left that group by then.
6. Print one JSON line and exit 0. Deadline reached → print `{"ok":false,"code":"starting","retry_ms":250}` and exit 3.

`ensure` output (stdout, one line, ≤ 4 KiB; part of the frozen bootstrap subset, §4.11; the engine ignores unknown
`--flags`):
```json
{"ok":true,"socket":"/Users/u/.cache/gleisdreieck/run/1a2b3c4d5e6f.sock","alias":"/Users/u/.cache/gleisdreieck/run/9f8e7d6c5b4a.sock",
 "workspace":"/src/mono","pid":4242,"version":"3.0.0","proto":{"major":1,"minor":0},"started":true,"upgrade_pending":false}
{"ok":false,"code":"no_workspace|path_too_long|unsafe_dir|crash_loop|incompatible|engine_missing|other_host|already_running|starting|lock_failed|bad_args","message":"…","retry_ms":250}
```
Exit codes: 0 ok, 2 usage, 3 error (JSON printed in both 0 and 3). The plugin's reaction (§7.2): `starting`,
`lock_failed`, a host timeout/kill or a missing JSON line → **still Ensuring**, retry on a later tick (backoff); only
`no_workspace | path_too_long | unsafe_dir | crash_loop | incompatible | engine_missing | other_host | already_running`
lead to fallback.

`serve` startup order (socket first, work later): take or inherit `run/<w12>.lock` (a `serve` without `--lock-fd` first
does `ensure` step 3 — connect + `hello` — and exits with `already_running` if a daemon answers; E-5) → write the lock
content (`setsid` was done by `spawn_detached`; a terminal `serve` stays in the terminal's session, so Ctrl-C stops
it) → bind `run/<w12>.t` under `umask(0o177)`, `rename` to
`<w12>.sock` → recreate aliases from `aliases.json` → write `daemon.json` (pid, version, proto, socket, state dir,
host id, started_ms) → set `SO_SNDBUF` ≥ 1 MiB on accepted sockets (F-m10) → accept connections → open the index
**asynchronously** (phase `OpeningIndex`; requests that need it get `not_ready{phase}`) → recover the job journal (§3.7)
→ start T0/T1 per §5.4.

### 3.4 Single instance

- `run/<w12>.lock` (`flock`, via `File::try_lock`, std ≥ 1.89) in the **fixed** run directory guarantees one server
  per workspace regardless of `XDG_CACHE_HOME`/`GLEISDREIECK_STATE_DIR` (F-M7, E-5), and serialises `ensure` races
  (tested with 20 concurrent `ensure`s plus one terminal `serve` with a different `XDG_CACHE_HOME`, WP22). The lock fd
  is handed from `ensure` to the server (§3.3), so there is no unlocked window.
- The socket file is removed and re-created only by the lock holder, and only when the lock content names this host.
- Every start runs `ensure` step 3 (connect + `hello`) before binding, so a live daemon is never displaced.
- Shared home directories (F-M8, E-24): on Linux a non-local home moves the run and state directories to local storage
  (§3.2). In all cases the lock content and `daemon.json` carry `host_id` + `boot_id`; a lock or socket owned by another
  host is never unlinked; `ensure` answers `other_host{host}` → `FallbackReason::OtherHost` (§7.4). U-31 (does `flock`
  work across hosts on NFS) remains open, but correctness no longer depends on it.

### 3.5 Idle exit and shutdown

- Idle = no connected sessions **and** no running or queued job (including background T1/T2) **and** no session
  disconnected within the last `idle_exit` (default 30 min; each session sends `daemonIdleExitMinutes` in `hello`, the
  daemon uses the maximum; CLI `serve --idle-exit 0` disables it).
- The plugin's idle reclaim (5 min without calls) closes its connections; 30 min keeps the daemon (and its index
  resident) for the next activation.
- Graceful exit: stop accepting, cancel nothing that is not idle, flush the overlay log, write MANIFEST if a commit is
  pending, remove `<w12>.sock` (aliases stay, §3.2), release the lock, exit 0.
- Several daemons (worktrees, S-10): each daemon registers in `~/.cache/gleisdreieck/daemons.json`; when more than 3
  are alive, the least recently active one uses an idle exit of 5 min instead of `idle_exit`.
- Linux `KillUserProcesses=yes` (systemd-logind) kills even `setsid` processes at SSH logout (F-m8); `docs/daemon-install.md`
  documents `loginctl enable-linger` or the `install.sh --service` unit for remote dev boxes.
- Also exit when: the workspace root disappears; the state directory is deleted; `daemon.shutdown` is received (from
  the plugin command `daemon-stop`, `gleisdreieck-daemon stop`, or an upgrade, §3.6). SIGTERM/SIGINT: abrupt but safe
  (commits are atomic, §5.6.5); `shutdown` is the graceful path. SIGPIPE is ignored (Rust default).

### 3.6 Versions, handshake and upgrades

- Protocol versioning and the skew policy are normative in §4.11 (D27). In short: proto 0.x with exact match until the
  first daemon release; afterwards the daemon serves majors N and N−1, new fields/variants/methods only in minors,
  unknown method → `unknown_method` error (never a disconnect), and the bootstrap subset never changes.
- `daemon.version` (semver of `gleisdreieckd`), `build_id` and `index_format` are reported in `hello`; an index format
  change makes the new engine rebuild the index in the background (T0 is immediate) while it serves `not_ready` for
  index methods only until T0 is in.
- **Upgrade of the engine** (brew/cargo/install.sh replaced `gleisdreieckd`; v3.1, E-23): the running daemon keeps its
  inode and continues. It checks the `(dev, inode, mtime)` of the engine path the launcher resolved (recorded at start)
  every 60 s and on every `hello`. When it changed, the daemon sets `upgrade_pending` and, at its next idle point (no
  running job; queued background work is persisted and resumed), emits `Restarting{reason: "upgrade"}` to all sessions,
  flushes, and **re-execs itself through the launcher** (`exec(launcher, ["serve", "--workspace", ws, "--lock-fd", "3",
  "--from-upgrade"])`, the lock fd kept open across `exec`). The pid and session stay the same; clients reconnect
  transparently on their next tick (§3.7). `ensure` never waits for an upgrade; it reports `upgrade_pending` and returns.
- The plugin no longer runs `ensure` "once per IDE session" to catch upgrades (that marker was lost on every instance
  reclaim, F-m1); it runs `ensure` only when `connect` fails.
- A running daemon whose proto major is newer than N+1 of the plugin, or older than the plugin's N−1 →
  `incompatible`; the plugin says which side to update (§7.4) and uses the fallback.
- **Upgrade of the launcher** (rare, `launcher-v2`): the host denies the start ("changed since it was approved"); the
  plugin shows the re-approval guidance (§7.4 `PinChanged`). A running daemon is unaffected (the host checks the pin
  only at spawn, `api.rs:1525-1541`).

### 3.6a Self-update (0.2.2)

`gleisdreieckd self-update --to <V> [--check] [--allow-downgrade]` is a **stable CLI subcommand**, not part of the 0.x
protocol (later engines keep it, whatever the protocol becomes); the plugin reaches it through the hash-pinned
launcher-v1 (`process:gleisdreieck-daemon`), which forwards every subcommand to the engine and is never rebuilt
(`crates/gd-daemon/src/lifecycle/selfupdate.rs`, plugin `daemon/update.rs`).

Trust chain:

1. The plugin chooses only the version: its own (`self-update --to <plugin version>`); it never passes a URL, a hash or
   a file, and never `--allow-downgrade`.
2. The engine downloads from the fixed base `https://github.com/siriusfreak/gleisdreieck/releases/download/daemon-v<V>/`
   with the system `curl --proto =https --tlsv1.2 -fsSL` (proxy environment honoured; no TLS code in the daemon, the
   no-network rule of §8 for the daemon's own code stands): the tarball of its triple, `SHA256SUMS`,
   `SHA256SUMS.sig`. Debug builds (tests) only may point it at another base and key (`GD_TEST_SELF_UPDATE_BASE`,
   `GD_TEST_SELF_UPDATE_PUBKEY`, `cfg(debug_assertions)`).
3. `SHA256SUMS.sig` must be a prehashed Ed25519 minisign signature by the daemon release key, whose public half is
   compiled in (`packaging/daemon-release-key.pub`; the private key lives only on the release machine,
   `~/.config/gleisdreieck/daemon-release-key`, mode 0600; `scripts/sign-sums.sh` signs with OpenSSL 3,
   deterministically, in `scripts/release-daemon.sh`). Verification: the `minisign-verify` crate (no dependencies).
4. The tarball's SHA-256 must be the one the signed `SHA256SUMS` lists.
5. Install only into the engine's own install.sh layout: launcher and engine side by side, the directory owned by the
   user and not group/world-writable (the launcher's rule). Homebrew (`/Cellar/`, brew prefixes) and cargo
   (`$CARGO_HOME/bin`) installs are reported `managed` with their command; anything else `unsupported_layout`.
6. The release's launcher must be byte-identical to the installed one, else `launcher_mismatch` ("re-run install.sh"):
   the pinned launcher is never replaced. Lower versions are refused (`downgrade_refused`) unless `--allow-downgrade`.
7. `gleisdreieckd` and gleisdreieck's own `gopackagesdriver` shim are replaced atomically (temporary file in the same
   directory, fsync, rename). Running daemons pick the new engine up through the engine-change re-exec of §3.6 at
   their next idle point (a running sync is not interrupted); the plugin re-probes Incompatible roots every 20 s for
   5 min and reconnects.

Plugin side: any build-id mismatch is a warning naming both versions (status tooltip, notification, both self-checks).
Daemon older: `daemonUpdate` = `ask` (*Update now*, *Always update automatically* — stored in plugin storage because a
plugin cannot write settings —, *Not now*), `auto`, `never`; daemon newer: "update the plugin". Engines before 0.2.2
answer `self-update` with a usage error: the plugin offers the one-time install.sh (or Homebrew) command. The run is a
host process polled from the root's tick (≤ 15 min), never blocking a call. Tests: unit tests (versions, layouts,
signature, hash, triple, downgrade, atomic install), the plugin flow (mismatch → notification → command → result →
reconnect), and packaging/tests/e2e.sh `selfupdate` (debug engines with two build ids, a signed fake release on a
file:// base: install, re-exec with the same pid, reconnect; tampered sums, other launcher, downgrade).

### 3.7 Crash recovery

| Failure | Detection | Recovery |
|---|---|---|
| Daemon crash / kill | Plugin: the dead-connection rules of §6.0 (the host's `read` returns the same empty vector on timeout and on EOF, `_ref/openidea/crates/ide-host/src/plugins/ipc.rs:98-121`, so EOF is never observed directly; F-m2, E-7). `ensure`: socket file exists but `connect` is refused and the lock is free. | Plugin marks the connection dead, fails pending requests as *unknown*, reconnects on the next tick with backoff 1, 2, 4 … 60 s (`ensure` if `connect` fails). New daemon: deletes `index/tmp-*` (but not `index/build-<g>/` directories referenced by `jobs/t1.json`, §5.6.3), opens the last committed MANIFEST, replays the overlay log up to the last valid record (checksummed, §5.6.4), recovers the job journal. |
| Bazel clients orphaned by a daemon crash | `jobs/journal.jsonl` records `{job, pid, pgid, process start time, argv0, lane, started_ms}` before every spawn and a `done` record after reaping (E-30). | On start, for unfinished entries whose pid is alive **and** whose process start time matches exactly (Linux `/proc/<pid>/stat` field 22; macOS `proc_pidinfo`), send SIGINT to the pgid (only if the pgid leader also matches), SIGKILL after 5 s. `comm` is not used (bazelisk renames, Linux truncates to 15 bytes, pids are reused). The job is reported `Interrupted` (`Notify` "The last Bazel sync was interrupted" [Resume] — the v2.1 `meta.job_in_progress` behaviour). |
| Crash loop | `ensure` keeps `crash.json` (start times and exit status from `daemon.json`/log tail). | ≥ 3 abnormal exits within 10 min → `ensure` answers `crash_loop` until `ensure --force` (plugin command `daemon-restart`). The plugin switches the root to fallback with a notification [Show daemon log] [Retry] (§7.4). |
| Plugin instance reclaimed or crashed | Daemon: connection EOF. | Session kept **detached** for 10 min with its outbox (§4.4); `hello{resume}` re-attaches and receives missed events, otherwise `reset` → plugin re-fetches `status` and `diagnostics.get`. Interactive jobs owned only by that session continue; output stays in the job log (`job.output`). |
| Bazel server OOM / crash (exit 33/37) | Exit code. | T1 shard in `qob`: `bazel --output_base=qob shutdown`, retry the **same** shard once (the heap is cumulative, so halving cannot help; S-1), then mark its packages failed. T1 on the main server: never shut it down automatically (§5.3.5); mark failed and recommend `queryServer = separate`. T2: HG halve-and-retry for the current and remaining shards + notification with the suggested `targetShardSize` (§5.4.3). |
| Partial frames after a timeout | Plugin keeps partial bytes in its `FrameDecoder` across calls. | Replies to requests that already timed out are recognised by the header id (§4.1) and either fill caches (editor class) or are skipped without JSON decoding. |
| A plugin `write` failed or was cancelled | Host error on `write` (including `cancelled`: the host drops `write_all` mid-way, `ipc.rs:81-97`, so a partial frame may be on the wire; F-M3). | Close the connection and reconnect on the next tick (`hello{resume}`). A `cancelled` **read** keeps the connection. |
| Instance rebuilt (idle reclaim, interrupt, crash) | Connections die with the instance (F-m1). | `activate()` re-arms the root tick at 250 ms; a provider with no connection may do `connect` + a pipelined `hello{resume}` + `root.open` in one write with the 8 ms editor read; otherwise it answers *unknown*. |

### 3.8 Several windows, IDEs and project roots

- One plugin instance per IDE process serves all its windows. It keeps **one connection per workspace daemon**
  (≤ 4 roots supported, v2.1 §3.4 → ≤ 4 connections; the host allows 8; 1 is reserved for bootstrap).
- One daemon serves many **sessions** (plugin instances of different IDE processes, local and remote-server instances
  of the same user on the same machine, CLI). Each session registers the roots it shows (`root.open`), with that
  root's settings, trust and grants.
- Routing: workspace-level events (index, status) go to every session; root-level events (diagnostics, notes, file
  notes) go to sessions that opened that root; `Output` and `JobFinished` go to the session that submitted the job
  (others see status only).
- Settings (E-26): a job uses the settings snapshot of the root that submitted it. Settings are classified in
  `gd_proto::WireSettings` docs:
  - **workspace-level, index-affecting** (`extra_flags` as far as they feed `query_flags_hash`, `index_external_repos`,
    `query_server`, `large_repo_targets`): `daemon.toml` wins, otherwise the first session that opened the workspace;
    a later session with different values gets one `Notify` ("Another IDE window uses different indexing settings for
    this workspace: <keys>. The daemon keeps <values>.") and its values are ignored, so two IDEs never alternate full
    re-indexes;
  - **per-root / per-job** (everything else): the last `root.open`/`root.update` wins and the daemon logs it.
- One Bazel command at a time per output base across all sessions (D23); the status shows "queued behind a sync started
  from another window" when a job waits for another session's job.
- `root.close` from the last session that opened a root cancels that root's **interactive** jobs (build/test/command);
  background index work continues until idle exit (§3.5).

### 3.9 Remote / SSH projects

The plugin runs on `openidea-server` on the project machine (verify-daemon-host §1.6). Consequences, all handled by the
same code path:
- The daemon, its socket and Bazel run on the project machine; `~/` expands to the server user's home.
- `gleisdreieck-daemon` must be on the **server's** `PATH` when the grants are synced, or chosen in Settings › Plugins;
  the onboarding texts say "on the machine where the project is located (for remote projects: the server)".
- Daemon state lives on the project machine; nothing crosses the network except the host's own traffic.

### 3.10 Windows (design only; WP30)

- Transport: `\\.\pipe\gleisdreieck-<w12>` and alias pipes are impossible, so the plugin uses
  `\\.\pipe\gleisdreieck-<p12>` and the daemon creates one pipe server instance per served project-root hash.
  Grant: `ipc:\\.\pipe\gleisdreieck-*` (added to the manifest only when WP30 ships).
- Pipe created with `FILE_FLAG_FIRST_PIPE_INSTANCE` (squatting → refuse and report), `PIPE_REJECT_REMOTE_CLIENTS`, and
  a DACL granting only the current user SID; peer check via `GetNamedPipeClientProcessId` + token user SID. The plugin
  cannot verify the server (H23).
- Detach: the launcher spawns an intermediate with `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP |
  CREATE_BREAKAWAY_FROM_JOB`, which starts the server and exits before the launcher, so `taskkill /T` from the tracked
  pid cannot reach the server (verify-daemon-host §2.3, untested). If `CreateProcess` fails with ACCESS_DENIED (the IDE
  runs in a job without breakaway permission), retry without `CREATE_BREAKAWAY_FROM_JOB` (F-m9).
- The daemon always keeps one spare listening instance per pipe name: the host opens a pipe once without
  `WaitNamedPipe` (`ipc.rs:53`) and would get `ERROR_PIPE_BUSY` (F-m9).
- **Gate** (E-35): run configurations (`ConfigSpec` argv) come from the daemon and the plugin launches them, so a
  squatted machine-global pipe would give another user code execution. WP30 ships only with H23, or with a per-user
  secret that the daemon writes to a user-ACL'd file the plugin reads (`fs.read` grant) and that `hello` must echo.
- Launcher: no `exec` on Windows; it spawns the engine, waits, and propagates the exit code and stdout.
- Cancellation of Bazel: `GenerateConsoleCtrlEvent` is unreliable for detached consoles → `bazel` client kill + wait
  for lock (v2.1 behaviour).

---

## 4. RPC protocol (`gd-proto`)

### 4.1 Transport and framing

- One full-duplex byte stream per connection (host `ipc` connection ↔ `UnixStream` in the daemon).
- Frame = **16-byte header** + payload (v3.1, F-m11: the id lets a reader skip or stash a frame without parsing JSON):

| Bytes | Field | Value |
|---|---|---|
| 0–1 | magic | `b"GD"` |
| 2 | kind | 1 = request, 2 = response, 3 = event (only for sessions that asked for push, i.e. CLI/tests; the plugin never does), 4 = **ack** (flow-control credit, no payload) |
| 3 | flags | bit 0 reserved (compression, not in v1); bit 1 = editor-class reply |
| 4–7 | `len` | payload length, `u32` little-endian, `len ≤ MAX_FRAME − 16` |
| 8–15 | `id` | `u64` little-endian: request id (kinds 1, 2), event seq (3), **total bytes consumed** on this connection (4) |

- `MAX_FRAME = 1 MiB` (the host's per-`write` cap). Payload = UTF-8 JSON (`serde_json`). The daemon writes whole frames
  from a per-connection writer thread and, at frame boundaries, sends queued editor-class replies first.
- Bad magic, oversize `len`, or invalid JSON → the receiver closes the connection (the daemon logs it).
- The host's `read` returns what one `read` syscall delivers (verify-daemon-host §1.4; confirmed: ≤ 8 KiB per read with
  macOS default buffers, one read for 256 KiB with `SO_SNDBUF` = 1 MiB; U-35 closed). The daemon sets `SO_SNDBUF` ≥ 1 MiB.
  A frame can still arrive in pieces over several reads and calls; the plugin keeps a `FrameDecoder` per connection and
  passes `max_bytes` = the bytes the current frame still needs (the host zero-allocates `min(max, 1 MiB)` per read,
  `ipc.rs:109`).
- Flow control: §4.6.

```rust
// crates/gd-proto/src/frame.rs  (wasm + native) — part of the frozen bootstrap subset (§4.11)
pub const MAGIC: [u8; 2] = *b"GD";
pub const HEADER_LEN: usize = 16;
pub const MAX_FRAME: usize = 1 << 20;
#[derive(Debug, Clone, Copy, PartialEq, Eq)] #[repr(u8)]
pub enum FrameKind { Request = 1, Response = 2, Event = 3, Ack = 4 }
#[derive(Debug, Clone, PartialEq)]
pub struct Header { pub kind: FrameKind, pub flags: u8, pub len: u32, pub id: u64 }
#[derive(Debug, Clone, PartialEq)]
pub struct Frame { pub header: Header, pub payload: Vec<u8> }
#[derive(Debug, Clone, PartialEq)]
pub enum FrameError { BadMagic, BadKind(u8), TooLarge(u32), Truncated }
pub fn encode(kind: FrameKind, flags: u8, id: u64, payload: &[u8], out: &mut Vec<u8>) -> Result<(), FrameError>;
pub struct FrameDecoder { /* buf: Vec<u8>, max: usize, stash: VecDeque<Frame> (≤ 1.25 MiB total) */ }
impl FrameDecoder {
    pub fn new(max_frame: usize) -> Self;
    pub fn push(&mut self, bytes: &[u8]);
    /// Bytes still needed to complete the frame at the head of the buffer (for `read(max_bytes)`).
    pub fn need(&self) -> usize;
    /// Next complete frame, if any. Errors are fatal for the connection.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, FrameError>;
    /// Editor path: return the frame with this id if complete; other complete frames are moved to the stash
    /// (by header only, never JSON-decoded here) for the next tick.
    pub fn take_id(&mut self, id: u64) -> Result<Option<Frame>, FrameError>;
    pub fn buffered(&self) -> usize;
}
```

### 4.2 Envelopes and the method trait

```rust
// crates/gd-proto/src/lib.rs
pub const PROTO: ProtoVersion = ProtoVersion { major: 0, minor: 1 };   // 0.x until the first daemon release (§4.11)
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtoVersion { pub major: u16, pub minor: u16 }

/// Wire request payload: {"m":"target.search","d":1000,"x":262144,"p":{…}}  (the id is in the frame header)
#[derive(Serialize, Deserialize)]
pub struct WireRequest<'a> {
    pub m: &'a str,                    // method name (Method::NAME)
    #[serde(default)] pub d: u32,      // server deadline in ms from receipt; 0 = class default
    #[serde(default)] pub x: u32,      // max reply payload bytes; 0 = class default; clamped to Method::MAX_REPLY
    #[serde(borrow)] pub p: &'a serde_json::value::RawValue,   // serde_json feature "raw_value"
}
/// Wire response payload: {"g":42,"e":118,"r":{…}} or {"g":42,"e":118,"err":{"code":"busy","msg":"…"}}
#[derive(Serialize, Deserialize)]
pub struct WireResponse<'a> {
    #[serde(default)] pub g: u64,      // T1 index generation the answer was computed on
    #[serde(default)] pub ag: u64,     // aspect generation (S-9: aspect commits never bump `g`)
    #[serde(default)] pub e: u64,      // latest event seq queued for this session (poll hint, §4.4)
    #[serde(borrow, default)] pub r: Option<&'a serde_json::value::RawValue>,
    #[serde(default)] pub err: Option<RpcError>,
}
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)] #[serde(default)]
pub struct RpcError { pub code: ErrorCode, pub msg: String, pub retry_ms: Option<u32> }
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)] #[serde(rename_all = "snake_case")]
pub enum ErrorCode { UnknownMethod, BadParams, NotReady, Busy, Deadline, Cancelled, TooLarge, Denied, Untrusted,
                     NotFound, Version, #[default] Internal, #[serde(other)] Unknown }

pub trait Method {
    const NAME: &'static str;
    const CLASS: CallClass;            // exactly one class per method (E-28: methods used from two classes are split)
    /// Upper bound of the reply payload in bytes. Pageable replies stop at an item boundary below
    /// min(MAX_REPLY, request.x) and return a cursor; non-pageable ones fail with TooLarge.
    const MAX_REPLY: u32;
    type Params: Serialize + DeserializeOwned;
    type Reply: Serialize + DeserializeOwned;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallClass { Session, Editor, Interactive, Search, Export, Command, Mcp, Job, Poll }
pub struct ClassBudget { pub client_wait_ms: u32, pub server_deadline_ms: u32, pub max_reply: u32 }
impl CallClass { pub const fn budget(self) -> ClassBudget; }   // values: table §4.5

/// Typed helpers used by both sides.
pub fn encode_request<M: Method>(id: u64, p: &M::Params, deadline_ms: u32, max: u32, out: &mut Vec<u8>) -> Result<(), ProtoError>;
pub fn decode_reply<M: Method>(resp: &WireResponse<'_>) -> Result<M::Reply, ProtoError>;
```
Methods are zero-sized types declared with a `methods!` macro in `gd_proto::methods` (one line per row of §4.9), so
the daemon's dispatch table and the plugin's typed client are generated from the same list. Serde rules for every wire
type are normative in §4.11 and enforced by a lint test.

### 4.3 Session handshake

The first request on a connection must be `hello`; anything else → `Version` error and close. `hello`, `ping` and
`daemon.shutdown` belong to the frozen bootstrap subset (§4.11).

```rust
pub struct Hello { pub proto: ProtoVersion, pub client: ClientInfo, pub resume: Option<Resume>,
                   pub idle_exit_min: u32, pub push: bool /* false for the plugin */ }
pub struct ClientInfo { pub kind: ClientKind, pub version: String, pub build_id: String, pub api: String, pub instance: String }
pub enum ClientKind { Plugin, Cli, Test, #[serde(other)] Unknown }
/// `token` = the 128-bit random `resume_token` from `HelloReply` (E-36); the plugin keeps it in host storage so it
/// survives instance reclaim.
pub struct Resume { pub session: u64, pub token: String, pub after: u64 }
pub struct HelloReply { pub proto: ProtoVersion, pub daemon: DaemonInfo, pub session: u64, pub resume_token: String,
                        pub resumed: bool, pub gen: u64, pub ev: u64, pub limits: WireLimits }
pub struct DaemonInfo { pub version: String, pub build_id: String, pub pid: u32, pub started_ms: u64, pub workspace: String,
                        pub state_dir: String, pub runs_dir: String, pub host_id: String, pub index_format: u32,
                        pub features: Vec<String>, pub upgrade_pending: bool, pub env_path: String, pub env_hash: u64 }
pub struct WireLimits { pub max_frame: u32, pub max_inflight: u32, pub max_files_changed: u32, pub max_unacked: u32 }
```
Then, per project root of this session:
```rust
pub struct RootOpen { pub root: String, pub trusted: bool, pub grants: Grants, pub settings: WireSettings,
                      pub pv_override: Option<String>,
                      /// v2.1 `meta.written` of this root (path → fnv1a64), so model files written in fallback mode stay
                      /// ours after a Fallback → Daemon switch (E-15).
                      pub written: BTreeMap<String, u64> }
pub struct Grants { pub bazel: bool, pub bazelisk: bool, pub project_write: bool, pub run_output: bool }
/// v2.1 §3.9 keys + the v3 keys of §9.3; each key documented as workspace-level or per-root (§3.8). Owned by gd-proto;
/// `From` impls to gd_engine::Settings / DaemonSettings live in gd-daemon.
pub struct WireSettings { /* bazel_program, sync_on_open, info_source, build_on_sync, auto_sync, write_eclipse,
    write_pyright, test_output, extra_flags, sync_flags, java_debug_port, max_run_configs, project_view_file, file_notes,
    engine, idle_exit_min, large_repo_targets, target_shard_size, analysis_on_open, allow_bazel_shutdown,
    index_external_repos, query_server, recent */ }
pub struct RootState { pub root: String, pub workspace_rel: String /* "" or "sub/dir/" (the v2.1 prefix) */,
                       pub status: WorkspaceStatus, pub gen: u64,
                       /// Top 32 source-file extensions seen in T1 `srcs` (S-8): the plugin subscribes to their creation
                       /// and deletion (§5.5.1).
                       pub src_exts: Vec<String>,
                       /// Resolved Bazel program for this root: absolute path + blake3 (E-11, F-m5).
                       pub bazel: Option<BazelProgram> }
pub struct BazelProgram { pub path: String, pub blake3: String, pub changed_since_first_use: bool }
```
The daemon rejects a root that is not equal to or below its workspace (`NotFound`, message "different workspace") —
this also catches `p12` hash collisions; the plugin then falls back for that root.

### 4.4 Events (server push, polled by the plugin)

- The daemon appends events to a per-session **outbox** with a monotonically increasing `seq`. Every response header
  carries `e` = the newest seq; the plugin calls `events.poll` from its tick timer when `e > last_seen` (§6.5).
- Coalescing in the outbox (keeps it small and makes slow clients cheap):
  - `Status` per root: only the newest is kept.
  - `JobProgress` per job: newest kept.
  - `Output` per job: appended up to 64 KiB pending, then `truncated: true` (the full text stays in the job log, ≤ 8 MiB
    ring per job, readable with `job.output`).
  - `Diagnostics` with `replace: true` drops earlier undelivered parts of the same (root, set).
  - `IndexChanged`: merged (union of package lists; > 1000 packages → `All`).
- Outbox bounds: 4 MiB or 10 000 events per session, and a **global** outbox budget of 32 MiB (E-27). Overflow drops the
  oldest coalescible events of the largest outbox first and appends `Overflow{dropped}`; the plugin then re-fetches
  `status` and `diagnostics.get` (as on `reset`).
- Detached sessions keep their outbox for 10 min (§3.7).
- `events.poll { after, wait_ms, max_bytes }` acknowledges everything ≤ `after` and returns events after it. **`wait_ms`
  must be 0 for `ClientKind::Plugin`** (the daemon rejects anything else with `BadParams`, so long polls cannot regress;
  F-B2, E-8); CLI/test sessions may long-poll up to 2000 ms.
- `EventsPage.events` is `Vec<Box<RawValue>>`; the client decodes each item separately and skips kinds it does not know
  (§4.11).

```rust
pub struct EventFrame { pub seq: u64, pub root: Option<String>, pub ev: Event }
#[serde(tag = "t")]
pub enum Event {
    Status { text: String, tooltip: String, phase: Phase, busy: bool },
    Notify { level: Level, title: String, body: String, actions: Vec<UiAction>, key: Option<String> /* dedupe */ },
    Output { channel: Channel, job: Option<JobId>, text: String, truncated: bool },
    Diagnostics { set: DiagSet, files: Vec<FileDiags>, replace: bool, part: u16, parts: u16 },
    IndexChanged { gen: u64, scope: ChangeScope },
    RunConfigsChanged { gen: u64 },
    FileNotes { unsynced: Vec<String> },
    JobStarted { job: JobId, kind: JobKind, title: String, owner_session: u64 },
    JobProgress { job: JobId, phase: String, done: u64, total: Option<u64> },
    JobFinished { job: JobId, kind: JobKind, ok: bool, outcome: Outcome },
    AnalysisReady { aspect_gen: u64, files: Vec<String> /* ws-rel */ },
    ModelWritten { files: Vec<WrittenFile> /* {path, hash}: the plugin updates meta.written (E-15) */ },
    Restarting { reason: String },
    Overflow { dropped: u64 },
    #[serde(other)] Unknown,
}
pub enum ChangeScope { All, Packages(Vec<String>) }   // ≤ 1000 packages, else All
pub enum Channel { Bazel, BazelBuild, #[serde(other)] Unknown }   // v2.1 output channels
pub enum Phase { Starting, OpeningIndex, Walking, Indexing { done: u64, total: Option<u64> }, Ready,
                 Syncing { shard: u32, shards: u32 }, Degraded(String), #[serde(other)] Unknown }
```
`Level`, `UiAction`, `DiagSet`, `FileDiags`, `JobKind`, `Outcome` are **gd-proto-owned wire copies** of the gd-engine
types (owned strings instead of `&'static str`, an `Unknown` variant on every enum, E-9); the daemon converts every
`gd_engine::Effect` 1:1 (`Notify→Notify`, `Status→Status`, `Output→Output`, `Diagnostics→Diagnostics` split into
parts of ≤ 500 files / ≤ 256 KiB, `IndexChanged→IndexChanged`, `RunConfigsChanged`, `FileNotes`, `JobFinished`). The
plugin converts them back into `gd_engine::Effect` and reuses `effects::apply` unchanged; `Unknown` variants are dropped.

### 4.5 Call classes, timeouts and sizes

The host gives IPC **no unwind grace** (an IPC op that runs to the call deadline traps the instance,
verify-daemon-host §1.4), the plugin has **one call queue**, and the 50 ms editor soft deadline starts when a call is
**queued** (`_ref/openidea/crates/ide-plugin/src/actor.rs:158-170`, `crates/ide-host/src/plugins/providers.rs:454-466`),
which the plugin cannot observe; the store deadline a provider sees is the 500 ms hard one. Therefore (v3.1, F-B2,
F-M2) the client waits are **fixed per class**, not derived from a remaining-budget estimate, and are measured with
`std::time::Instant` (the WASI monotonic clock), never `SdkHostIo::now_ms` (`SystemTime`). The rules are in §6.0; the
wrapper `plugin/src/daemon/conn.rs` is the only code that calls `Connection::read`/`write` and asserts them (tested).

| Class | Plugin entry points (host budget) | Client wait (total per plugin call) | Server deadline `d` | Max reply | Notes |
|---|---|---|---|---|---|
| Session | `hello`, `root.*`, `ping` (tick/command, 5 s) | ≤ 10 ms from ticks (reply collected on a later tick otherwise); ≤ 1000 ms from commands | 800 ms | 16 KiB | pipelined `hello`+`root.open` in one write |
| Editor | providers, syntax, gutter, `test-results.parse` lookups (50 ms soft from submission / 500 ms hard) | **8 ms**, fixed | **5 ms** | **16 KiB** | ≤ 1 blocking RPC per call; miss → *unknown* + async fill (§6.4) |
| Interactive | Run Anything suggest, run-config completion (300 ms incl. interrupt at +50 ms) | 150 ms | 120 ms | 64 KiB | |
| Search | search provider (2 s **including queueing**, `limit` 1–200; `search.rs:76-90`) | one RPC, ≤ 300 ms | 250 ms | 64 KiB | 200 hits ≈ 30 KiB: one page |
| Export | `execution_configurations` export (2 s from call start) | ≤ 500 ms, one RPC; otherwise serve the cache file (§6.6) | 400 ms | 256 KiB | |
| Command | user commands, view render/detail (5 s) | ≤ 1000 ms total | 800 ms | 256 KiB per page | paging continues on the next user action, not in a loop |
| MCP | MCP tool calls (5 s) | ≤ 1000 ms; `bazel_query` ≤ 3000 ms (submitted as a job, then polled with ≤ 5 ms reads) | 900 ms / job | 256 KiB | agent-initiated; the 3 s stall matches v2.1's blocking query |
| Job | `sync.start`, `build.start`, … from ticks/commands | ≤ 10 ms from ticks; ≤ 1000 ms from commands | 500 ms | 4 KiB | returns a `JobId`; work is asynchronous |
| Poll | timer drain (5 s budget) | ≤ 10 ms of IPC wait per tick, reads of 0–2 ms | — | 256 KiB | `wait_ms = 0` always |

Bootstrap (`ensure`) is a process started with `process.start` and polled; it never blocks a plugin call (§3.3).

### 4.6 Backpressure, flow control and limits

- **Plugin writes never block** (v3.1, F-M3). The host's IPC `write` has no timeout parameter and gets the call's
  remaining time with no grace (`wit_host.rs:3399-3404`, `io.wit:251`); macOS AF_UNIX buffers are 8 KiB, so a write
  larger than the free buffer blocks until the daemon reads, and a stalled daemon (SIGSTOP, debugger, swap) would trap
  the instance; three traps mark the plugin Failed for the session, Starlark editing included. Therefore:
  - **Credit**: the daemon sends an `Ack` frame (kind 4, `id` = total bytes consumed on the connection) after every
    complete frame it reads and at least every 2 KiB of a partial frame. The plugin keeps **unacknowledged bytes ≤ 4 KiB**
    (`WireLimits::max_unacked`). Bytes beyond the credit wait in the connection's send queue (≤ 1 MiB) and are written
    on later calls/ticks as credit arrives.
  - Editor-class requests are ≤ 2 KiB and are written only if they fit the current credit; otherwise the provider
    answers *unknown* (and the request is not queued).
  - Large logical requests (`files.changed`, `build.start` with many patterns) are split at the method level into
    chunks of ≤ 4 KiB (`files.changed{…, more: true}`, `build.stage{stage_id, patterns}` + `build.start{stage_id}`), sent
    from ticks/commands as credit permits.
  - Any plugin `write` error, including `cancelled`, closes the connection (a partial frame may be on the wire) and
    reconnects on the next tick.
- **The daemon never applies backpressure by not reading.** Each connection has a reader thread that reads
  continuously into a bounded buffer (4 MiB); a client exceeding it is disconnected (it gets an error, not a hang).
- **Global byte budgets** (E-27, enforced with shared atomic counters): connection rx + tx buffers ≤ 64 MiB in total,
  outboxes ≤ 32 MiB in total. Past a budget the largest consumer is disconnected (rx/tx) or overflowed (outbox) first.
  Per connection: rx ≤ 4 MiB, tx ≤ 8 MiB.
- Per session at most `max_inflight = 16` requests in progress; more → immediate `Busy{retry_ms}`.
- Query pool queue > 64 → `Editor`/`Interactive` requests get `Busy` (they are retried by the async-fill path);
  `Command`/`Search` wait in the queue until their deadline.
- Search (S-19): the server keeps only the newest pending `target.search*` per session (older pending ones are answered
  `Cancelled`); the client cancels its previous search id when it issues a new one from the same view.
- Writer side: a client that does not read for 30 s while its tx queue is full is disconnected (its session detaches,
  §3.7).

### 4.7 Deadlines and cancellation

- Each request carries `d`; the daemon attaches a `CancelToken { flag: AtomicBool, deadline: Instant }` to the work
  item. Scans (search, BFS, tree) check it every 4096 items. Past the deadline the daemon stops and replies `Deadline`
  (the plugin has usually given up already and skips it by header id).
- `cancel { ids }` cancels in-flight requests of the same session (no-op for finished ones).
- Jobs: `job.cancel { job }` → the daemon sends **SIGINT** to the Bazel client's process group (Bazel aborts the command
  on the server, unlike the host's SIGKILL — fixes U-6 in daemon mode), SIGKILL to the group after 5 s, then marks the
  job `Cancelled`.

### 4.8 Errors

`NotReady` carries the phase in `msg` and `retry_ms`; `Denied` = consent missing (no trust, no `project.write`, no
Bazel grant reported for the root); `Untrusted` = root not reported trusted; `Version` = method not available in this
minor or handshake mismatch; `Unknown` = an error code newer than this client. Every handler maps internal errors to
`Internal` with a log line id; request handlers and jobs run inside `catch_unwind` (the daemon profile uses
`panic = "unwind"`, E-29), so a panic in std or a dependency becomes `Internal`, never a daemon abort. Same lint set as
v2.1 §2.2 plus `#![deny(unsafe_code)]` outside `sys/`.

### 4.9 Method catalogue (normative; proto 0.1, declared 1.0 at the first daemon release)

Sizes are `MAX_REPLY`. "Page" = `Page<T>` (§4.10) with an opaque cursor. A cursor **pins** the `Arc<Snapshot>` it was
created on in a per-session table (TTL 60 s, ≤ 8 pinned snapshots per daemon, oldest evicted first), so paging finishes
on a consistent view even while commits continue (S-9); only an evicted or expired cursor restarts at the first page with
`restarted: true`. Methods used from two call classes in v3.0 are split (E-28): one class and one `MAX_REPLY` per method.

| # | Method | Class | Params (summary) | Reply | Max reply |
|---|---|---|---|---|---|
| 1 | `hello` | Session | `Hello` | `HelloReply` | 8 KiB |
| 2 | `ping` | Session | — | `{ now_ms }` | 64 B |
| 3 | `root.open` | Session | `RootOpen` | `RootState` | 16 KiB |
| 4 | `root.update` | Session | `RootOpen` (full replacement) | `RootState` | 16 KiB |
| 5 | `root.close` | Session | `{ root }` | `()` | 64 B |
| 6 | `root.alias` | Session | `{ project_root }` (from `ensure`) | `{ alias }` | 1 KiB |
| 7 | `events.poll` | Poll | `{ after, wait_ms (0 for plugins), max_bytes }` | `EventsPage { events: Vec<RawValue>, next, more, reset }` | 256 KiB |
| 8 | `status` | Command | `{ root }` | `WorkspaceStatus` | 16 KiB |
| 9 | `cancel` | Session | `{ ids: Vec<u64> }` | `()` | 64 B |
| 10 | `daemon.shutdown` | Session | `{ reason: ShutdownReason, force }` | `()` | 64 B |
| 11 | `daemon.log` | Command | `{ after_offset, max_bytes }` | `TextPage` | 256 KiB |
| 12 | `target.brief` | Editor | `{ labels ≤ 64 }` | `Vec<Option<TargetBriefWire>>` | 16 KiB |
| 12b | `target.info` | Command | `{ labels ≤ 64 }` | `Vec<Option<TargetWire>>` | 256 KiB |
| 13 | `label.resolve` | Editor | `{ from_pkg, labels ≤ 256 }` | `Vec<Resolution>` | 16 KiB |
| 14 | `label.complete` | Editor | `{ prefix, from_pkg, mode: Labels \| Packages \| Directories \| Bzl, kinds: KindFilter, limit ≤ 100 }` | `Completions { items, complete }` | 16 KiB |
| 14b | `label.complete_ui` | Interactive | same as #14 | `Completions` | 64 KiB |
| 15 | `package.lookup` | Editor | `{ dirs ≤ 256 }` | `Vec<DirState>` | 16 KiB |
| 16 | `package.targets` | Command | `{ pkg, filter: KindFilter, page }` | `Page<TargetBrief>` (≤ 500) | 256 KiB |
| 17 | `buildfile.prefetch` | Interactive | `{ path }` (ws-rel BUILD/.bzl) | `BuildFileFacts` | 128 KiB |
| 18 | `file.owners` | Editor | `{ paths ≤ 32, executables: bool }` (answered synchronously from T0/T1, never `Pending` for a known package; U-40 is false) | `Vec<Owners>` | 16 KiB |
| 19 | `file.executables` | Editor | `{ path, limit ≤ 5 }` | `Vec<TargetBrief>` (HG semantics, = `TargetIndex::executables_for_file`) | 4 KiB |
| 20 | `target.search` | Search | `{ query, filter: SearchFilter, page }` (limit ≤ 200) | `Page<SearchHit>` | 64 KiB |
| 20b | `target.search_quick` | Interactive | same, limit ≤ 50 | `Page<SearchHit>` | 64 KiB |
| 21 | `tree.children` | Command | `{ root, node: NodeKey, filter: TreeFilter, page }` (≤ 500) | `Page<TreeNode>` | 256 KiB |
| 22 | `tree.reveal` | Command | `{ root, target: RevealTarget }` | `Vec<NodeKey>` (ancestors) | 4 KiB |
| 23 | `graph.edges` | Command | `{ label, dir: Deps \| Rdeps, kinds: EdgeMask, depth ≤ 3, page }`; BFS capped at 100 000 visited nodes → `total: None, truncated: true`; the frontier lives in the pinned cursor (S-20) | `Page<EdgeRow>` | 256 KiB |
| 24 | `index.stats` | Command | — | `IndexStats` | 4 KiB |
| 25 | `sync.start` | Job | `{ root, mode: SyncMode, interactive /* priority only */ }` | `JobId` | 4 KiB |
| 26 | `analysis.enable` | Job | `{ root, files ≤ 256 \| labels ≤ 256, deps: DepsMode }` | `JobId` | 4 KiB |
| 27 | `analysis.hint` | Job | `{ root, files ≤ 16, reason: Opened \| Focused }` | `HintReply { in_scope, analysed, queued }` | 1 KiB |
| 28 | `files.changed` | Job | `{ root, changes: Vec<FileChange> (≤ 4 KiB per request), more: bool, reconcile: bool }`; `reconcile: true` (no list) = "run the reconciliation of §5.5.1" (VCS change, bursts > 2 000 paths, watcher overflow) | `{ affected_packages, full }` | 4 KiB |
| 29 | `build.start` | Job | `{ root, patterns ≤ 100 \| stage_id, title }` | `JobId` | 4 KiB |
| 29b | `build.stage` | Job | `{ stage_id, patterns (≤ 4 KiB per request) }`, ≤ 10 000 patterns per stage, staged items expire after 60 s | `()` | 64 B |
| 30 | `bazel.command` | Job | `{ root, args ≤ 512, title, channel, diagnostics }` | `JobId` | 4 KiB |
| 31 | `bazel.query` | Mcp | `{ root, expression ≤ 64 KiB, output: Label \| LabelKind \| Package, limit ≤ 10 000, timeout_ms ≤ 2800 }` (runs in `qob` when enabled, else main with `--noblock_for_lock`) | `QueryResult { lines, truncated, exit }` | 256 KiB |
| 32 | `job.list` | Command | `{ root? }` | `Vec<JobInfo>` | 16 KiB |
| 33 | `job.cancel` | Job | `{ job }` | `()` | 64 B |
| 34 | `job.output` | Command | `{ job, after, max_bytes }` | `TextPage` | 256 KiB |
| 35 | `runconfigs.list` | Export | `{ root, page }` (≤ 300; at most `max_run_configs` ≤ 1 200 in total, top-k by the v2.1 sort key, scope first; S-16) | `Page<ConfigSpecWire>` | 256 KiB |
| 36 | `runconfigs.for_target` | Interactive | `{ root, label, debug_port: Option<u16> }` | `ConfigSpecWire` | 16 KiB |
| 37 | `run.bep_poll` | Poll | `{ root, path (under runs_dir), after }` | `RunBepPage { results: Vec<TestResultWire>, diags: Vec<FileDiags>, finished, next }` | 256 KiB |
| 38 | `output.read` | Command | `{ root, path (abs, under output base/execroot/testlogs), offset, max_bytes }` | `TextPage` | 512 KiB |
| 39 | `model.write` | Job | `{ root, files: Vec<ModelFile>, force }` | `JobId` | 4 KiB |
| 40 | `model.ide_settings_preview` | Command | `{ root }` | `Option<String>` (diff) | 64 KiB |
| 41 | `model.apply_ide_settings` | Job | `{ root }` | `WriteReport` | 16 KiB |
| 42 | `model.add_gitignore` | Job | `{ root }` | `WriteReport` | 16 KiB |
| 43 | `model.files` | Command | `{ root }` | `Vec<GeneratedFile { path, owned, hash }>` | 16 KiB |
| 46 | `index.repo` | Job | `{ root, repo }` (explicit "Index @repo" action, S-21) | `JobId` | 4 KiB |
| 44 | `diagnostics.get` | Command | `{ root, set, page }` | `Page<FileDiags>` | 256 KiB |
| 45 | `scope.suggest` | Command | `{ root, from: OpenFiles(Vec<String>) \| WorkingSet \| Dirs(Vec<String>) }` | `ScopeSuggestion { view_text, targets_estimate, closure_estimate }` | 16 KiB |
| 47 | `model.configure_go` | Job | `{ root }` ("Configure Go", DESIGN.md A22: `.bazelbsp/gopackagesdriver.sh` mode 0755 + the Go part of `.openidea/settings.toml`; `NotReady` before a sync, `BadParams` without Go) | `WriteReport` | 16 KiB |

MCP tools (v2.1 §4.11) in daemon mode: `bazel_targets` → `target.search`, `bazel_target_info` → `target.info`,
`bazel_owners` → `file.owners`, `bazel_query` → `bazel.query` (P0; in `qob` when enabled, otherwise main with
`--noblock_for_lock`, `Busy` when the lock is held);
new read-only tool `bazel_rdeps {label, depth ≤ 3, limit ≤ 500}` → `graph.edges{Rdeps}`.

### 4.10 Shared value types

Pure types used by the plugin's `IndexQuery` (§6.3) live in **gd-index** (wasm-safe) and are **not** wire types (v3.1,
E-9). `gd-proto` owns a wire copy of each (`TargetBriefWire`, `TargetWire`, `ResolutionWire`, `SearchHitWire`, …, plus
`TargetSummaryWire`, `ConfigSpecWire`, `SuitesWire` instead of the gd-index/gd-runtest/gd-bep types v3.0 embedded) with
`From` impls in both directions in `gd_proto::convert`, so a field change in an internal crate cannot silently change the
protocol. The listing below shows the gd-index side; the wire copies have the same fields plus the §4.11 serde rules.

```rust
// crates/gd-index/src/query.rs (new, additive)
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)] #[serde(transparent)]
pub struct TargetFlags(pub u16);
impl TargetFlags {
    pub const TEST: u16 = 1; pub const EXECUTABLE: u16 = 2; pub const MANUAL: u16 = 4; pub const NO_IDE: u16 = 8;
    pub const TESTONLY: u16 = 16; pub const EXTERNAL: u16 = 32; pub const IN_SCOPE: u16 = 64; pub const ANALYSED: u16 = 128;
    pub const HINT: u16 = 256 /* T0 name only, not confirmed by Bazel */; pub const STALE: u16 = 512 /* package queued for re-query */;
    pub const PKG_FAILED: u16 = 1024 /* last query of the package failed; previous data shown */;
    pub fn has(self, f: u16) -> bool;
}
pub struct TargetBrief { pub label: String, pub kind: String, pub flags: TargetFlags,
                         pub build_file: Option<String>, pub line: Option<u32> }
pub struct TargetWire { pub summary: TargetSummaryWire, pub flags: TargetFlags, pub deps: u32, pub rdeps: u32,
                        pub generator: Option<(String, String)> }
/// `Missing` only when the name is not a target, not a declared output (`outs`/`out`), not an existing source file and
/// not prefixed by any target name of an indexed package (implicit outputs such as `foo_deploy.jar`); otherwise `Unknown`
/// (S-22).
pub enum Resolution { Target { kind: String, flags: TargetFlags }, File, Output, Package, Missing, Unknown }
pub enum DirState { Package { build_file: String }, Dir { has_packages_below: bool }, Missing, Unknown }
pub struct Owners { pub path: String, pub direct: Vec<TargetBrief> /* ≤ 20 */, pub executables: Vec<TargetBrief> /* ≤ 5 */,
                    pub in_scope: bool, pub analysed: bool }
pub struct Completion { pub text: String, pub kind: CompletionKind, pub detail: Option<String> }
pub enum CompletionKind { Target, Package, Directory, Repo, BzlFile }
pub struct Completions { pub items: Vec<Completion>, pub complete: bool }
pub struct SearchFilter { pub kind: KindFilter, pub repo: Option<String>, pub in_scope_only: bool }
pub enum KindFilter { Any, Test, Executable, Runnable /* test or executable */, Kind(String) }
pub struct SearchHit { pub target: TargetBrief, pub score: u32, pub matched: Vec<(u16, u16)> /* byte ranges in label */ }
#[serde(transparent)] pub struct NodeKey(pub String);   // v2.1 view keys "d:", "p:", "tt:", "tb:", "tl:" + "r:<repo>", "m:<pkg>#<cursor>" (more…)
pub struct TreeNode { pub key: NodeKey, pub label: String, pub kind: TreeKind, pub expandable: bool,
                      pub count: Option<u32>, pub flags: TargetFlags }
pub enum TreeKind { Repo, Dir, Package, Test, Binary, Other, More }
pub struct TreeFilter { pub kind: KindFilter, pub scope_only: bool }
pub struct PageReq { pub cursor: Option<String>, pub limit: u32 }
pub struct Page<T> { pub items: Vec<T>, pub next: Option<String>, pub total: Option<u64>, pub gen: u64, pub restarted: bool,
                     pub truncated: bool }
pub struct EdgeRow { pub from: String, pub to: String, pub depth: u8, pub kind: EdgeKind }
pub enum EdgeKind { Compile, Runtime, Data, Exports, Other }   // 5 kinds: 3 bits in the CSR (§5.6.1); wire copy adds Unknown
#[serde(transparent)] pub struct EdgeMask(pub u8);
pub enum Lookup<T> { Ready(T), Pending, Unavailable(String) }
```
Remaining `gd-proto` types (excerpt; full list in `gd_proto::methods`):
```rust
pub type JobId = u64;
pub enum SyncMode { Quick, Full { build: bool }, Paths { paths: Vec<String> }, Patterns { patterns: Vec<String> },
                    Reindex { scope: ReindexScope } }
pub enum ReindexScope { All, Packages(Vec<String>), ExternalRepo(String) }
pub enum DepsMode { External /* Query Sync EXTERNAL_DEPENDENCIES */, SelfOnly }
pub struct FileChange { pub path: String /* ws-rel */, pub kind: ChangeKind }
pub enum ChangeKind { Created, Modified, Deleted }
pub struct BuildFileFacts { pub pkg: String, pub labels: Vec<(String, Resolution)> /* ≤ 2000 */,
                            pub loads: Vec<(String, bool /* exists */)>, pub gen: u64 }
pub struct WorkspaceStatus { pub phase: Phase, pub text: String, pub tooltip: String, pub busy: bool,
    pub index: IndexStats, pub running: Option<JobInfo>, pub queued: Vec<JobInfo>, pub bazel: BazelState,
    pub sync: SyncStatusWire, pub daemon: DaemonHealth }
pub struct IndexStats { pub gen: u64, pub aspect_gen: u64, pub targets: u64, pub packages: u64, pub files: u64,
    pub hint_packages: u64, pub stale_packages: u64, pub failed_packages: u64, pub external_repos: u32,
    pub analysed_targets: u64, pub built_at_ms: u64, pub commit: Option<String>, pub t1_complete: bool,
    pub disk_bytes: u64, pub disk_budget_bytes: u64 /* S-17 */ }
pub struct BazelState { pub release: Option<String>, pub server_pid: Option<u32>, pub heap_used_mb: Option<u32>,
    pub heap_max_mb: Option<u32>, pub lock_holder: Option<String>, pub qob: Option<QobState> }
pub struct QobState { pub server_pid: Option<u32>, pub heap_used_mb: Option<u32>, pub heap_max_mb: Option<u32>, pub disk_bytes: u64 }
pub struct DaemonHealth { pub rss_mb: u32, pub uptime_s: u64, pub sessions: u32, pub version: String }
pub struct JobInfo { pub job: JobId, pub kind: JobKind, pub title: String, pub priority: Priority,
                     pub root: String, pub started_ms: Option<u64>, pub session: u64 }
pub enum Priority { P0Interactive, P1Incremental, P2Background, #[serde(other)] Unknown }
pub struct TestResultWire { pub label: String, pub status: String, pub shard: u32, pub run: u32, pub attempt: u32,
                            pub xml: Option<SuitesWire> /* parsed in the daemon; gd-proto copy of gd_bep::junit::Suites */ }
pub enum ModelFile { Eclipse, Pyright }
pub struct WriteReport { pub written: Vec<String>, pub skipped_user_owned: Vec<String>, pub unchanged: Vec<String> }
pub struct TextPage { pub text: String, pub next: u64, pub eof: bool }
```

### 4.11 Compatibility rules (normative; D27, E-9)

- **Serde rules** (a lint test in `gd-proto` walks every wire type):
  - every struct has `#[serde(default)]` (all fields defaultable) and no `deny_unknown_fields`;
  - every wire enum is either a string enum with `#[serde(other)] Unknown`, or internally tagged with an `Unknown`
    catch-all; lists of heterogeneous items (`EventsPage.events`) are `Vec<Box<RawValue>>`, decoded item by item, with
    unknown kinds skipped;
  - new fields, variants and methods only in a **minor** version; a client checks `features`/`proto.minor` before
    using them.
- **Bootstrap subset**, frozen forever and independent of the major: the 16-byte frame header, `hello`/`HelloReply`
  (fields may only be added), `ping`, `daemon.shutdown{reason, force}`, the `ensure` argv and its JSON line. The engine
  ignores unknown `ensure` flags. This is what a new `ensure` or plugin uses against an old daemon and vice versa.
- **Versioning**: proto **0.x** with exact `major.minor` match plus a `build_id` check until the first daemon release
  (no compatibility promises during development); then 1.0. From 1.0 the daemon serves majors **N and N−1**;
  `incompatible` is never returned to a plugin within one major of the daemon.
- **Goldens**: `fixtures/proto/<version>/` keeps request/reply/event goldens of every released version forever. CI: the
  current daemon serves all historical plugin goldens; the current plugin decodes all historical daemon goldens.
- **Freeze**: `iface-v3` (day 3) freezes the crate-level Rust APIs of §5.6.7 and §6.3 and the protocol's *shape*
  (method list, classes, bootstrap subset); method parameters and replies stay editable under the 0.x rule until the
  first release.

---

## 5. Daemon internals (`crates/gd-daemon`)

### 5.1 Module layout

```
crates/gd-daemon/
├── Cargo.toml            # [[bin]] name = "gleisdreieckd"; [lib] for tests; native only (compile_error! on wasm)
└── src/
    ├── main.rs           # subcommands: ensure | serve | stop | status | print-meta | index (Later: export/import)   [WP22]
    ├── config.rs         # DaemonConfig (paths, limits, daemon.toml incl. [env]), DaemonSettings (from WireSettings) [WP22]
    ├── sys/unix.rs       # the ONLY unsafe: spawn_detached (setsid + fd hygiene), getuid, peer uid (getpeereid /
    │                     # SO_PEERCRED), kill(-pgid, sig), umask, statfs (local fs?), process start time,
    │                     # thread QoS (QOS_CLASS_UTILITY / setpriority)                                         [WP22]
    ├── server/           # listener.rs, conn.rs (reader/writer threads, acks), session.rs, outbox.rs, dispatch.rs,
    │                     # budgets.rs (global byte budgets), cursors.rs (pinned snapshots)                      [WP22]
    ├── lifecycle/        # ensure.rs, lock.rs, idle.rs, upgrade.rs (re-exec), journal.rs, crashloop.rs, registry.rs [WP22]
    ├── security/         # validate.rs (paths, labels, patterns), argv.rs (Bazel argv policy), dirs.rs (hardening)  [WP22]
    ├── lanes/            # sched.rs (priorities, preemption, lock/exit-9 handling, P2 gaps), runner.rs (process
    │                     # runner: spawn in own pgid, SIGINT, reap, journal), lane.rs (main | qob), heap.rs     [WP22b]
    ├── engine_thread.rs  # owns gd_engine::Engine + DaemonHostIo (user builds/tests/commands only); Effect → Event  [WP24b]
    ├── hostio.rs         # DaemonHostIo: gd_hostio_std::StdHostIo; spawns are admitted by lanes::sched as P0      [WP24b]
    ├── index/            # t0_walk.rs, t1_full.rs, t1_lazy.rs, t1_delta.rs, changes.rs (git/stat/reconcile),
    │                     # extrepo.rs, records.rs, seed.rs (worktree seeding)                                   [WP23]
    ├── sync/             # scope.rs (closure estimate), shards.rs, infos_pool.rs, t2.rs, t3.rs, model.rs, flags.rs [WP24b]
    ├── query/            # handlers.rs (read-side methods over gd_store::Snapshot)                              [WP22 skeleton, WP21/23 handlers]
    └── runs.rs           # run.bep_poll, output.read                                                            [WP24b]
```

### 5.2 Threads

| Thread | Count | Owns | Blocks on |
|---|---|---|---|
| main / listener | 1 | `UnixListener`, lifecycle, idle timer, engine-change check | `accept` (with a 1 s wake for idle checks) |
| connection reader | 1 per connection (≤ 32) | `FrameDecoder`, rx buffer ≤ 4 MiB, ack counter | `read` |
| connection writer | 1 per connection | tx queue ≤ 8 MiB (editor-class replies first) | channel |
| dispatcher | 1 | session table, outboxes, cursor table, routing | channel |
| query pool | `clamp(cores/2, 2, 8)` | nothing (borrows `Arc<Snapshot>`) | channel |
| search pool | `max(cores − 2, 1)`, persistent (S-19) | chunk scans of `names.arena` | channel (no `thread::scope` per request) |
| scheduler | 1 | both lanes, queues, preemption timers | channel `recv_timeout(next_deadline)` |
| process runner | 2 reader threads per live child | pipes | `read` |
| engine thread | 1 | `gd_engine::Engine`, `DaemonHostIo` (user builds/tests/commands) | channel `recv_timeout(next_tick)` |
| indexer | 1 (background QoS) | T1 record parser, external-sort runs, `BaseBuilder` | channel from the T1 jobs |
| info pool (S8) | `clamp(cores/2, 2, 8)` (background QoS) | nothing | channel of info-file paths |
| store writer | 1 (background QoS during compaction) | `gd_store::Store` (overlay appends, commits, compaction) | channel |

Rules: RPC read requests never touch the scheduler or the engine thread; they read the current `Arc<Snapshot>` (swapped
by the store writer at each commit). Background threads (T0 walk, indexer, info pool, store writer while compacting)
run at `QOS_CLASS_UTILITY` (macOS) / `setpriority(PRIO_PROCESS, tid, 10)` (Linux), and the `qob` Bazel server is started
under `nice 10` (never the main server), so editor-class requests keep their p99 while Bazel saturates the cores (S-18).
`gd_engine::Engine` is created on the engine thread and never moves (`Rc<RefCell>` and `Box<dyn Job>` without `Send` are
fine; daemon-split-map §1.4).

### 5.3 Bazel orchestration (WP22b "Bazel lanes")

#### 5.3.1 Two lanes, one scheduler
The daemon's own scheduler (`lanes/sched.rs`, D28) owns every Bazel invocation. A **lane** is one output base with at
most one running command: **main** (the user's output base: user builds/tests/commands, T2, T3, `bazel info`, and T1 in
small repos) and **qob** (`<state>/qob`: all T1 work in large repos, MCP `bazel.query`; §5.3.6). The two lanes run
concurrently; within a lane commands are serialised (D23). Daemon-native jobs (T1 shards, lazy/delta queries, T2
shards, T3 batches, heap probes) are built directly from gd-bazel-cli builders and run by `lanes/runner.rs` (own process
group, SIGINT, reap, journal, exit-39 retry, lock-marker detection). gd-engine jobs reach Bazel only through
`DaemonHostIo::spawn`: it returns a handle at once; the process is started when the scheduler admits it as P0 on the main
lane (until then reads return nothing and the status says "queued behind …"). gd-engine's `Job` trait stays private
(E-4).

#### 5.3.2 Priorities and preemption

| Priority | Jobs | Rule |
|---|---|---|
| P0 Interactive | user builds/tests/commands, MCP `bazel.query`, T3 batches, `sync.start{interactive}` | FIFO among P0; always next on its lane |
| P1 Incremental | lazy package queries, T1 deltas after edits, quick sync on open | next when no P0 waits on that lane |
| P2 Background | full T1 shards, T2 shards, external-repo indexing, heap probes | only when no P0/P1 waits on that lane for ≥ 2 s |

Preemption (v3.1, S-2, S-3, E-22):
- A running **P2 T1 shard** is interrupted (SIGINT, requeued; shards are idempotent, §5.6.3 attempt tags) when a P0 job
  has waited 2 s **or a P1 job has waited 500 ms** on the same lane.
- A running **T2 shard** is interrupted when a P0 job has waited **5 s**: SIGINT, requeue the same shard at the head of
  P2, resume after the P0 job. Skyframe keeps completed analysis across an interrupted command [E]; U-42 verifies that a
  requeued shard is cheap. Shards are sized so that this rarely triggers (§5.4.3).
- Consecutive P2 commands on the main lane leave a **250 ms gap**, so an external client blocked in Bazel's `flock`
  (the user's terminal) gets the lock.

#### 5.3.3 Server lock and external Bazel clients
- The daemon is the only Bazel client of the plugin; the plugin never spawns Bazel in daemon mode except host
  `start_run` launches (Run window) and ProcessLog detail tabs — those use `--noblock_for_lock` as in v2.1.
- **P1 and P2** jobs on the main lane add the startup option `--noblock_for_lock` (exit 9 at once, no server restart;
  measured, scale review R-6). On exit 9: a P1 T1 job is rerouted to `qob` when `qob` is enabled; otherwise it is parked
  and retried every 5 s while the lane keeps serving jobs that need no main server; P2 is requeued after 15 s. Status:
  "waiting: another Bazel command is running (pid N)". Only P0 jobs wait for the lock, showing `BUSY_LOCK_MARKERS`
  status (v2.1 §3.4). So a 20-minute terminal build stalls neither lazy fills nor deltas in large repos.

#### 5.3.4 Cancellation
SIGINT to the client's process group, SIGKILL after 5 s (§4.7). The journal records every spawn (§3.7).

#### 5.3.5 Bazel heap policy
- **qob**: heap probe (`bazel info used-heap-size-after-gc max-heap-size`, ≈ 0.3 s) after **every** T1 shard; > 70 % of
  max → `bazel --output_base=qob shutdown` before the next shard (cheap: `qob` holds no user state).
- **main**: probe after each T2 shard and after a full T1 on main. Setting `allowBazelShutdown = never | ask | always`,
  default **`ask`** (S-4): above 70 % the daemon sends a `Notify` "Bazel is using n GB of m GB. Restart the Bazel server
  to free memory? Your next build will re-analyse." [Restart Bazel] [Not now]; `always` restarts only when no P0/P1 job is
  queued **and** the main lock is free (`--noblock_for_lock` probe). The daemon never shuts down the main server
  silently: it cannot see the user's terminal, and a shutdown discards the user's analysis cache.
- `--discard_analysis_cache` is not used (no measurable effect, scale-millions §1.3). `--build_event_publish_all_actions`
  is never set.
- **Configuration-affecting `sync_flags`** (S-4; measured: a `--define` alternating with the user's build discards the
  analysis cache in both directions, R-8): `gd_bazel_cli::flags::analysis_neutral(flag)` holds an allowlist
  (`--keep_going`, `--build_tag_filters`, `--output_groups`, `--aspects`, `--norun_validations`,
  `--skip_incompatible_explicit_targets`, UI/BEP/progress flags, `--tool_tag`, `--remote_download_*`). If the root's
  `sync_flags` contain anything else, T3 is never automatic (`analysisOnOpen` acts as `ask`, with the text "Your sync
  flags differ from your build flags; each analysis discards Bazel's analysis cache."). The process runner also scans
  stderr for `discarding analysis cache` and sends one `Notify` per root and session naming the flag.

#### 5.3.6 Query lane `qob` (separate output base)
Setting `queryServer = auto | main | separate` (default `auto`; workspace-level, §3.8).
**§16.6-4 supersedes the `auto` rule below: `auto` means `main` in every repository; `separate` is opt-in.** The
measured cost of that default (the main tax, ≈ 2.4 s per Bazel command at R1M-realistic) and the trade-off are in
§17.4; the status tooltip states it (§7.4).
- `auto` = `separate` **before the first full T1** when the T0 package count is > 10 000 (≈ 200 k targets) or the last T1
  count was > 200 000 (S-1); otherwise `main`.
- Every `qob` command: startup options `--output_base=<state>/qob --max_idle_secs=600
  --host_jvm_args=-Xmx<qob_heap_mib>` (`daemon.toml`, default `min(25 % RAM, 8 GiB)`), command options
  `--notrack_incremental_state --nokeep_state_after_build`. Measured on synthetic 1 M (scale review R-2…R-4): retained
  heap 72 MB instead of 562 MB, next one-package query 0.14 s instead of 0.71 s, full load +14 % time.
- Those two command options are **never** sent to the main output base (they wipe the user's analysis graph, R-5); a
  unit test in `gd_bazel_cli::index_query` fails if they are combined with the main output base.
- `qob` runs only `query` and `info`, never `build` (a build in another output base re-points the workspace's `bazel-*`
  symlinks, R-10); asserted in `security/argv.rs`.
- Cost, documented in the status tooltip and `docs/daemon-install.md`: a second JVM (heap capped as above) while
  indexing; external repositories are materialised a second time (downloads shared through the repository cache, but
  repository rules such as pip/npm/go_repository run again). The first `qob` start is a visible background job
  ("Preparing index server…"); U-41 measures it on a real bzlmod monorepo.
- With `queryServer = main` (small repos), T1 runs on the main lane with `--noblock_for_lock` and without the two
  options; the tax of a fully loaded graph is then accepted because the repository is small.

### 5.4 Data tiers

#### 5.4.1 T0 — package skeleton (no Bazel)
- Parallel walk (`std::thread::scope`, one work-stealing queue of directories, background QoS) from the workspace root:
  - skips `bazel-*` convenience symlinks, `.git`, `<prefix>.bazelbsp` (S-14), the state/qob directories, directories
    listed in `.bazelignore` and `REPO.bazel` `ignore_directories` (Bazel 8+), packages named in `--deleted_packages`
    of the workspace `.bazelrc` chain (parsed with gd-bazelrc, `common`/`build`/`query` sections), and stops at nested
    repository boundaries (a directory below the root containing `MODULE.bazel`/`REPO.bazel`/`WORKSPACE*`) (E-33);
    does not follow symlinks to directories (Bazel's recursive patterns do; the authoritative package list of §5.4.2
    reconciles this);
  - collects `BUILD`/`BUILD.bazel` (package), `*.bzl`, `MODULE.bazel`, `*.MODULE.bazel`, `WORKSPACE*`.
- `EPERM` while walking (macOS TCC: a launchd-started daemon and a workspace under `~/Documents`/`~/Desktop`, F-m8) →
  status "Cannot read <dir>: grant Full Disk Access to gleisdreieckd or move the repository" instead of a silent gap.
- Each BUILD and `.bzl` file is parsed with `gd-starlark-syntax` (native) for `load()` statements (exact, static) and,
  in BUILD files, literal `name = "…"` arguments of top-level calls (flag `HINT`, kind = callee name). We compute load
  edges ourselves because Bazel's `subinclude` output omits `BUILD.bazel` files (scale-millions §1.4).
- Output: a base generation with packages, directories, `.bzl` files, load CSR (package → `.bzl`, `.bzl` → `.bzl`) and
  hint targets. Per package: `build_hash` (fnv1a64 of content), mtime, size.
- Cost: ≤ 3 s at 50 000 BUILD files (§1.4); results are usable immediately (tree, `package.lookup`, `bzl` completion,
  jump to BUILD, unverified names in completion with a "(not yet indexed)" detail).

#### 5.4.2 T1 — global target index
Runs on the `qob` lane in large repos, on main otherwise (§5.3.6). Query flags (`gd_bazel_cli::index_query`, new):
`query --query_file=<state>/shards/q-<n>.txt --keep_going --order_output=no --consistent_labels --relative_locations
--output=streamed_jsonproto --proto:output_rule_attrs=<INDEX_ATTRS> --proto:default_values=false
--noproto:rule_inputs_and_outputs` (`streamed_proto` after WP29), plus the `qob` options of §5.3.6. `INDEX_ATTRS =
QUICK_SYNC_ATTRS + ",generator_function,data,outs,out"` (attributes for flags, srcs, edges, run/test classes, and
declared outputs indexed as file-kind entries so that labels of generated files resolve, S-22). Expression per shard:
`kind(rule, set(//a:all //b:all …))` (packages ≤ 3 000 per shard, chosen to give 50 k–100 k targets; `manual`/`no-ide`
are **kept** and flagged). `.bazelbsp` is excluded by T0, not by query subtraction.

Three ways T1 data is produced:
1. **Lazy** (P1): any request that touches a package with only T0 data (resolution, completion, tree expansion, owners
   of an opened file, search with a package-path query) answers from T0 (`Unknown`/`HINT`) and enqueues that package.
   Requests are coalesced for 100 ms into one query of ≤ 200 packages. Packages of the project view, of opened files
   and of expanded tree nodes come first. On commit: `IndexChanged{Packages}`, so the plugin's caches refill.
2. **Background full** (P2): after T0, when the index is missing, older than the current format/attribute set, or after
   a `Full` change (§5.5.2). Steps:
   1. **Authoritative package list** (S-14): `bazel query //... --output=package --keep_going --order_output=no`
      (1.72 s at 1 M, scale-millions §1.2). This list, not T0's, defines the shards; T0 only sets the order. Differences
      from T0 are logged (symlinked directories, `--deleted_packages`).
   2. Shards in order: project-view packages, then the rest in path order. Each shard streams records into the indexer
      thread → sorted run files (≤ 64 MiB buffer) → external merge into a new base (§5.6.3). Runs live in
      `index/build-<g>/`, which is listed in `jobs/t1.json` together with the shard cursor, so a restart resumes and
      `open` does not delete them (S-5). Records carry `(shard, attempt)`; the merge drops attempts that never reached
      `shard_done` (an interrupted shard's partial records are never duplicated).
   3. The previous generation is served until the new MANIFEST is committed; overlay records newer than the base
      survive the commit (§5.6.4).
3. **Delta** (P1): per-package re-query after changes (§5.5).

Exit handling (S-14): exit 0 → all packages ok; exit 3 (`keep_going`) → packages named in `ERROR: <path>/BUILD[.bazel]:…`
and `no such package '…'` lines are flagged `PKG_FAILED` (their previous records are kept) **without halving**; exit
2/7 with errors that cannot be attributed to packages → halve the shard and retry, down to single packages; exit 33/37
→ §3.7 (qob: shutdown + retry once); exit 9 → §5.3.3. Line policy (S-11): the query reader accepts lines up to 64 MiB
(natively); a longer line marks its package `PKG_FAILED` with reason `too_large`. Parse errors of a record → skip and
count (status tooltip).

External repositories (`indexExternalRepos = onDemand`, S-21): `@repo//...` is indexed into its own segment set
**implicitly** (label resolution/completion, a search naming `@repo`, T2 needs it) only when the repository is already
fetched (`<output_base>/external/<canonical>/` and its `@<canonical>.marker` exist); otherwise the reply says
`complete: false` and the UI offers "Index @repo" (`index.repo`, which may download). Repo segments are keyed by the
repo's spec hash from `MODULE.bazel.lock` and invalidated per repo (§5.5.2). `never` disables it.

#### 5.4.3 T2 — scoped aspect sync
- Scope = v2.1 `derived_patterns(view)` evaluated **against the T1 index** (no expansion query; HG phased-sync style),
  as a `Snapshot::scope_iter` iterator (no `Vec<String>` of millions of labels; S-16).
- **Closure estimate** (S-2): the aspect propagates along `deps`/`runtime_deps`/`exports`, so Bazel analyses the
  transitive closure, which in a monorepo is often much larger than the scope. Before starting, the daemon computes
  `Snapshot::closure_size(scope, depth = view.import_depth, cap = 2 × largeRepoTargets)` by BFS over `deps.csr` (an
  estimate: toolchains and implicit deps are not in the index). If the **closure** exceeds `largeRepoTargets` (default
  100 000) — or the view is missing or `//...` — the sync does not start: `Notify` "This scope analyses ≈ N targets (M in
  scope). Choose a smaller project scope for analysis." [Suggest scope] (`scope.suggest` from open files/working set →
  opens a generated `.bazelproject` for review) [Reduce import depth] [Open project view] [Sync anyway].
- Sharding when the scope exceeds 5 000 targets: port of HG `calculateTargetBatches` (new `gd_sync::scope::batch_labels`):
  sort labels, one repository per batch, packages kept together; then **dependencies first** — shards ordered by a
  topological order of the closure from the CSR, so later shards hit the analysis cache (S-2).
- **Adaptive shard size** (S-2): start at `targetShardSize` (default 1 000), then scale each next shard so the previous
  shard's measured wall time approaches 5 s (clamp 100–10 000). Shards are preemptible (§5.3.2).
- Per shard: the v2.1 `sync_build` argv with `--target_pattern_file=<state>/shards/t2-<n>.txt` and
  `--build_event_json_file=<state>/bep/t2-<n>.json` (binary BEP after WP29). Default output group is `intellij-info`
  only (v2.1 golden `crates/gd-bazel-cli/tests/golden/argv.txt:4`); `intellij-build` (jars) only with `buildOnSync` /
  "Build and Sync", in which case shard times grow accordingly. The BEP is **tailed** while Bazel runs (`gd_bep::tail`,
  §5.7); info-file paths from `namedSetOfFiles`/`targetCompleted` go to the info pool as they appear; the pool runs
  `gd_sync::info::parse_json` + `reduce::reduce` in parallel and sends `InfoSummary` records to the store writer (aspect
  records, §5.6.2). Each finished shard is committed (bumps `aspect_gen`, not `gen`; `AnalysisReady`), so work survives a
  cancel and progress is real. The shard's BEP file is deleted after the commit (the last failed one is kept; S-17).
- Exit 33 (OOM) → halve current and remaining shards, `Notify` with the suggested `target_shard_size`. Heap policy
  between shards (§5.3.5). Resumable from `jobs/t2-<h>.json` (`Notify` "Sync interrupted at shard k/n" [Resume]).
- Orchestration is daemon-native (D28, `sync/t2.rs`): S5/S6 (patterns, argv) via gd-sync/gd-bazel-cli builders, S7–S9
  via the BEP tail, the info pool and the store, S10/S11 (model files, effects) via `model::build_with` and the native
  model writers (`MAX_PACKAGE_READS` lifted via a parameter). gd-engine's sync job is not used in daemon mode.
- Aspect output pruning by project scope (Query Sync `_target_within_project_scope`) is **Later**, gated by the
  validation backlog item 3 of scale-millions §9.

#### 5.4.4 T3 — on-demand analysis
- Triggers: `analysis.enable` (command "Enable Analysis for This File", the FileNotes/notification action) and
  `analysis.hint` on focus/open with setting `analysisOnOpen = off | ask | auto` (default `ask`: a `Notify` with key
  `analysis:<pkg>` "This file is outside the synced scope" [Enable analysis] [Always for opened files]). `auto` is
  downgraded to `ask` while the root's `sync_flags` are configuration-affecting (§5.3.5).
- Owners from the index (`file.owners`); more than 8 direct owners → the first 8 by (same package as the file,
  non-test first), and the notification says so.
- Coalescing window 400 ms, ≤ 50 targets per batch, same aspect and pipeline as T2, priority P0 on the main lane; a
  running T2 shard is interrupted after 5 s (§5.3.2), so T3 waits at most ≈ 5 s + its own time.
- Result: aspect records committed, `AnalysisReady{files}`, model files updated (regenerated natively from the aspect
  records; `.classpath`/`pyrightconfig.json` writes are atomic and only when content changed).

### 5.5 Incremental updates

#### 5.5.1 Change sources
1. **Plugin events**: `files.changed` from the plugin's `files-changed` subscription — the v2.1 §3.6 globs (BUILD,
   `.bzl`, config) **plus** creation/deletion of source files with the extensions in `RootState.src_exts`
   (S-8; `.bazelignore`d and dot-directories excluded; only `Created`/`Deleted` are forwarded). Batched ≤ 4 KiB per
   request (§4.6); BUILD/`.bzl` changes debounced 2 s, source-file changes 10 s, coalesced per package; a created or
   deleted source file marks its owning package `STALE` and schedules a P1 re-query (globs may change).
2. **Reconciliation** (F-M9, S-8) runs (a) at daemon start, (b) on the first `root.open` of a root that had no session
   (the user may have switched branches with the IDE closed), (c) on `files.changed{reconcile: true}`, sent by the plugin
   for its `vcs-changed` event (`wit/events.wit:23`), for any burst over 2 000 paths and for watcher overflow, and (d)
   every 10 min while idle at background priority (stat sweep only). Steps (v3.2; U-43 was false, §17.5): when the
   index has a recorded commit and git is present: `git rev-parse HEAD`; if HEAD moved, `git diff --name-only -z
   <commit> HEAD -- <pathspecs>` with pathspecs `':(glob)**/BUILD' ':(glob)**/BUILD.bazel' ':(glob)**/*.bzl'
   MODULE.bazel '*.MODULE.bazel' 'WORKSPACE*' .bazelrc .bazelversion` (a tree diff: 17 ms at R1M). For the working
   tree: when the repository has `core.fsmonitor = true` (git's builtin monitor), `git status --porcelain=v1 -z
   --untracked-files=normal` **without** pathspecs, filtered in the daemon (0.33–0.54 s on 3.8 M files; magic
   pathspecs bypass the untracked cache and took 8–15 s); otherwise a stat sweep of the known BUILD/`.bzl` files (mtime +
   size vs. the package table; 51 506 files in 0.2 s at R1M) plus a background T0 re-walk for new packages. Without git
   or on any non-zero git exit: the same stat sweep and re-walk. Budget: §1.4 "Reconciliation". git hardening: §8.3.
3. **Explicit**: `sync.start{Reindex}` (command `index-rebuild`).

#### 5.5.2 Affected packages (port of Query Sync `AffectedPackagesCalculator`; new pure module `gd_sync::affected`)
```rust
pub struct Change { pub path: String /* ws-rel */, pub kind: ChangeKind }
pub enum ChangeKind { Created, Modified, Deleted }
pub trait LoadGraph {                                   // implemented by gd_store::Snapshot and by a test fake
    fn package_of_build_file(&self, path: &str) -> Option<String>;
    fn parent_package(&self, dir: &str) -> Option<String>;
    fn packages_loading(&self, bzl: &str, limit: usize) -> Result<Vec<String>, Truncated>;   // reverse closure over bzl→bzl
    fn packages_using_repo(&self, repo: &str, limit: usize) -> Result<Vec<String>, Truncated>; // loads + ext edges
    fn package_count(&self) -> usize;
}
pub enum Affected { Packages { modified: BTreeSet<String>, added: BTreeSet<String>, deleted: BTreeSet<String> },
                    Full(FullReason) }
pub enum FullReason { RootModule, LoadingOptions(Vec<String>), BazelVersion, IndexFormat, TooManyPackages(usize) }
pub struct Context<'a> { pub bazelrc_before: Option<&'a gd_bazelrc::Options>, pub bazelrc_after: Option<&'a gd_bazelrc::Options>,
                         pub lock_before: Option<&'a str>, pub lock_after: Option<&'a str> }
pub fn affected_packages(changes: &[Change], g: &dyn LoadGraph, cx: &Context<'_>) -> Affected;
```
(The trait and types are part of the `iface-v3` freeze, written by WP19; E-3.)
Rules (v3.1, S-7):
- BUILD modified → its package; BUILD created → new package + parent package (targets may move); BUILD deleted → drop
  package + re-query parent; `.bzl` modified/created/deleted → packages in the reverse load closure (exact, from T0).
- `.bazelrc` (and imported rc files): diff the parsed options; only **loading-relevant** options under
  `common`/`build`/`query` (`--deleted_packages`, `--package_path`, `--enable_bzlmod`, `--enable_workspace`,
  `--repo_env`, `--incompatible_*`) → `Full(LoadingOptions)`; everything else → no-op for T1.
- `MODULE.bazel.lock`: diff the per-repo specs; affected = `packages_using_repo` of each changed repo (+ its repo
  segments are invalidated). Root `MODULE.bazel`, `WORKSPACE*`, `REPO.bazel`, `.bazelignore` → `Full(RootModule)`;
  `.bazelversion`/`.bazeliskrc` → `Full(BazelVersion)`. `*.MODULE.bazel` includes → treated like root `MODULE.bazel`.
- `TooManyPackages` only when affected packages > **20 %** of `package_count()` (not an absolute 2 000).
- Source files never affect T1 directly (see §5.5.1 item 1).
- Debounce: a `.bzl` whose reverse closure exceeds 1 000 packages, and any package with > 5 000 targets, is re-queried
  only after its file has been unchanged on disk for 10 s; it is marked `STALE` meanwhile (S-6, S-7).

#### 5.5.3 Applying deltas
Affected packages are re-queried in batches of ≤ 500 (P1) → `PackageDelta` records (`Replace`, or `Patch` for packages
with > 5 000 targets, §5.6.4) → overlay → `IndexChanged{Packages}`. `Full` (v3.1, S-7) = (1) mark every package `STALE`
(one MANIFEST flag, O(1)), (2) immediately re-query at P1 the packages of open files and the project view, (3) rebuild
the base in the background (P2, `qob` in large repos) as in §5.4.2; the old generation plus the fresh P1 overlay records
are served meanwhile, and the commit rule of §5.6.4 keeps the fresher ones. Status "Index: refreshing (<reason>)".

### 5.6 On-disk store (`crates/gd-store`)

#### 5.6.1 Layout
```
<state>/index/
├── MANIFEST                 # JSON; written to MANIFEST.tmp, fsync, rename, fsync(dir) = the commit point
├── base-<g>/                # immutable; one directory per full build (main repo)
│   ├── strings.seg          # interned kinds, tags, repo names, generator functions → u32 ids
│   ├── pkgs.seg             # sorted package paths, front-coded blocks of 64 + PkgRow[] (fixed 32 B)
│   ├── dirs.seg             # sorted directories (ancestors of packages) + child ranges, front-coded blocks of 64
│   ├── targets.hot          # TargetRow[] (fixed 16 B), ids in (package, name) order
│   ├── names.arena          # short names, '\0'-separated, in target-id order (search scan target)
│   ├── attrs.idx / attrs.cold   # u64 offsets per target / LEB128 varint records (cold attributes)
│   ├── files.seg            # sorted ws-rel source paths, front-coded blocks of 64; files.own = CSR file → targets
│   ├── deps.csr / rdeps.csr # offsets u32[N+1] (deps) / u32[N+N_ext+1] (rdeps, so "who uses @maven//:guava" works)
│   │                        # + edges u32[M]; edge kind in the top 3 bits (5 EdgeKinds; ids < 2^29; S-15, E-21)
│   ├── ext.seg              # labels referenced but not indexed (external, unknown) → ids ≥ N
│   └── loads.csr / rloads.csr / bzl.seg   # T0 load graph (package → .bzl, .bzl → .bzl, reverse)
├── repos/<canonical>/base-<g>/   # external repositories, same layout, on demand
├── overlay.log              # append-only PackageDelta records, each: len u32 | fnv1a64 u64 | payload
├── aspect/ai-<n>.seg + aspect.idx   # T2/T3 InfoSummary records (JSON lines) + sorted (label hash u64 → seg u16, off u48);
│                            # segments are compacted when live/total < 50 % (S-17)
├── build-<g>/               # spilled runs of an in-progress full T1, referenced by jobs/t1.json (kept across restarts)
├── model/                   # persisted ProjectModel parts for incremental model writes (JSON)
└── tmp-*/                   # in-progress compactions/segment writes; deleted on open
```
Record layouts (little-endian):
```rust
#[repr(C)] pub struct TargetRow { pub name_off: u32, pub pkg: u32, pub kind: u16, pub flags: u16, pub line: u32 }   // 16 B
#[repr(C)] pub struct PkgRow { pub first_target: u32, pub n_targets: u32, pub name_block: u32, pub build_kind: u8,
    pub state: u8 /* ok | failed | hint | stale */, pub _pad: u16, pub build_hash: u64, pub loads_off: u32, pub _pad2: u32,
    pub query_seq: u64 /* daemon-wide counter assigned when the package's query STARTED (S-5) */ } // 40 B
```
Rows are read with explicit `u32::from_le_bytes` decoding (no transmute; no `unsafe` in gd-store). Overlay and external
nodes are never stored in segment files; in memory a node is `enum NodeRef { Base(u32), Overlay(u32), Ext(u32) }` (E-21).
A format test round-trips every `EdgeKind` at the maximum id. Format constant: 2 (v3.0's 2-bit layout is never written).
Cold attribute record (varints): tags (string ids), srcs (file ids), main_class, test_class, main, importpath,
generator name, generator function, build-file kind.
MANIFEST fields: `format`, `gen`, `created_ms`, `workspace` (informational only), `bazel_release`, `attrs_hash`,
`query_flags_hash`, `commit` (git HEAD at index time), `git_common_dir`, `base`, `base_query_seq`, `repos: [{name,
spec_hash, base, gen}]`, `overlay_len`, `aspect: {segments, idx, aspect_gen}`, `t1_complete`, `all_stale`, `t0_walk_ms`.

#### 5.6.2 Resident vs. paged (memory, §5.8)
Resident: `targets.hot`, `names.arena`, `deps.csr`/`rdeps.csr` **offsets**, every block index (first key per 64-entry
block of `pkgs`, `dirs`, `files`, `bzl`), `PkgRow[]`, `strings.seg`, `aspect.idx`, the overlay maps. Paged through a
sharded LRU **block cache** (`std::os::unix::fs::FileExt::read_at`, 64 KiB blocks, default 64 MiB at ≤ 1 M targets,
192 MiB above; setting in `daemon.toml`): `attrs.cold`, CSR edges, front-coded blocks, `files.own`, aspect records.
No `mmap` (no `memmap2`).

#### 5.6.3 Building a base (external sort)
Indexer: records from the query stream → `TargetRecord`s (labels split into package/name, strings interned per run,
tagged `(shard, attempt)`) → buffer ≤ 64 MiB (128 MiB above 1 M) → sort by (package, name) → spill a run file into
`index/build-<g>/` → at the end, k-way merge of runs (dropping attempts without `shard_done`) → write the node segments
in one pass into `build-<g>/` (target ids assigned in order).
**Edges** (S-13) are resolved by an external **sort-merge join**, not per-edge lookups: the merge emits `(dst_label,
src_id, kind)` records into edge runs, sorted by `dst_label`; these are merge-joined against the sorted `label → id`
stream of the merged targets; unmatched labels get ext ids in the same pass. The work is partitioned by
`hash(dst_package)` across `cores − 2` threads (background QoS). `deps.csr` is then built by a counting pass over
`(src_id, dst_id)` and `rdeps.csr` by a second counting pass sized `N + N_ext + 1`. Then fsync → rename `build-<g>/` to
`base-<g>/` → MANIFEST commit (with the overlay rewrite of §5.6.4 in the same commit).
T0 data (hint packages without T1 records, load graph) is merged in. Peak memory = old snapshot still served + 2 run
buffers + merge heads + edge-join buffers + the resident arrays of the new base, budgeted in §5.8 and asserted by WP21
at R5M **with** an old snapshot served.

#### 5.6.4 Overlay and compaction
- `PackageDelta { Replace(PackageRecord) | Patch { pkg, upserts: Vec<TargetRecord>, removes: Vec<String> } | Delete }`,
  each carrying the package's `query_seq`, appended to `overlay.log`. **Patch** (S-6) is used for packages with more
  than 5 000 targets: the new records are diffed against the old ones by `(name, fnv1a64(record))`, so a save of a
  100 000-target macro package appends only the targets that changed. The in-memory overlay (`BTreeMap<String,
  Arc<PackageBlock>>` + reverse-edge additions `HashMap<label, Vec<NodeRef>>`) is rebuilt on open by replaying the log
  (records with a bad checksum or truncated tail are discarded).
- Reads check the overlay first; base rows of replaced/deleted packages are hidden (patched packages: per target);
  reverse edges from base are filtered by "source package replaced", plus overlay additions.
- Overlay target ids are `NodeRef::Overlay(k)`, valid only within one `Snapshot`.
- **Base/overlay commit rule** (S-5): when a new base commits, exactly the overlay records with `query_seq >
  base_query_seq(pkg)` survive (edits that arrived after their package's shard ran); `overlay.log` is rewritten with
  them atomically as part of the MANIFEST commit. Older overlay records never hide fresher base data. WP21 failpoint
  test: an edit during a full T1 survives the commit, and a crash at every step yields the old or the new state.
- **Compaction** (store writer thread, background QoS): thresholds are counted in **changed targets**, not record bytes
  (S-6): overlay > 10 % of base targets, or > 2 000 packages replaced, or overlay memory > 64 MiB at ≤ 1 M targets / 128 MiB above (hard
  cap). At most one compaction per 10 minutes unless the hard cap is exceeded. `needs_compaction()` is false while a `BaseBuilder` is
  open (S-5: never two external sorts at once). Compaction = merge base + overlay into `base-<g+1>` (same pipeline as
  §5.6.3, without Bazel), commit, truncate the log. Old base directories are deleted when the last `Snapshot`
  referencing them drops (`Arc` count; pinned cursors hold at most 8 snapshots for ≤ 60 s).
- Partitioning the base into package-range segments (so compaction rewrites only touched partitions) is **Later**,
  triggered if WP21's R5M compaction exceeds 60 s or the WP27 realistic profile shows more than one compaction per hour.

#### 5.6.5 Crash safety
Only two mutation points: MANIFEST rename (atomic; the overlay rewrite is written to `overlay.log.<g>` first and
referenced by the new MANIFEST) and overlay appends (checksummed). Fault-injection hook `gd_store::testing::FailPoint`
(feature `failpoints`) is used by WP21 tests to crash at every step; reopening must yield either the old or the new
generation, never an error.

#### 5.6.6 Search, completion, tree, graph
- **Search** (`target.search*`): parallel scan of `names.arena` on the persistent search pool in `cores − 2` chunks
  aligned at `\0`; ASCII case-insensitive match via `memchr2(lower, upper)` on the first query byte + verify; queries
  with `/` or `:` match package paths (block-decoded `pkgs.seg` scan) and then names within matching packages. Short
  queries (S-19): 1 byte → name-prefix only, 2 bytes → prefix + word boundary. **Ranking** (E-20) is one pure function
  shared by fallback and daemon, `gd_index::query::rank(query, label, name, repo) -> RankKey`, a total order equal to
  today's `TargetIndex::search` order (`crates/gd-index/src/lib.rs:500-540`): exact name or label > name prefix > name
  substring > label prefix > label substring, then main repository first, shorter label, label bytes. `TargetIndex`
  is refactored onto it without changing its output (its goldens stay byte-identical). Word-boundary and
  test/executable boosts and subsequence matching are Later, for both modes at once. Top-k per chunk with a bounded
  heap; overlay names searched separately and merged. If p99 misses §1.4, add a trigram posting list over `names.arena`
  at compaction (≈ 3–4× arena size).
- **Completion** (`label.complete`): `//a/b` → `dirs.seg`/`pkgs.seg` prefix range (binary search over block keys, scan
  within blocks); `//a/b:` and `:x` → names of that package (contiguous id range, binary search); `@` → repo list;
  `@repo//…` → that repo's segments, or `complete: false` + implicit indexing only if the repo is already fetched
  (§5.4.2). Mode `Bzl` → `bzl.seg`.
- **Tree** (`tree.children`): `dirs.seg` child ranges give immediate sub-directories/packages; a package node lists its
  targets (contiguous ids) filtered by flags; > 500 → `m:<pkg>#<cursor>` "more…" node. `scope_only` filters by
  `IN_SCOPE` (computed per root from the project view and cached as a bitset per generation: 1 bit × N).
- **Graph**: `executables_for_file` = owners from `files.own`; executable owners first (same package preferred), else
  BFS over `rdeps` (base + overlay), stopping at 5 results or 10 000 visited nodes or the deadline (v2.1 semantics).
  `graph.edges` pages CSR rows with edge-kind masks; `depth ≤ 3`; BFS capped at 100 000 visited nodes (`truncated`),
  frontier kept in the pinned cursor (S-20).
- **Closure** (`closure_size`, S-2): BFS over `deps.csr` (+ overlay) from a set of roots, honouring a depth limit and a
  cap; returns `(count, capped)`. Also yields the topological order used for T2 shard ordering.

#### 5.6.7 Store API (normative)
```rust
// crates/gd-store/src/lib.rs   (native only; deps: gd-core, gd-label, gd-index, memchr)
pub struct StoreConfig { pub dir: std::path::PathBuf, pub block_cache_bytes: usize, pub run_buffer_bytes: usize,
                         pub compaction: CompactionPolicy }
pub struct CompactionPolicy { pub overlay_fraction: f32 /* 0.10 of base targets, counted in changed targets */,
    pub overlay_hard_bytes: u64 /* 64 MiB ≤ 1 M, 128 MiB above */, pub packages: u32 /* 2000 */,
    pub min_interval_s: u32 /* 600 */, pub patch_threshold_targets: u32 /* 5000 */ }
#[derive(Debug, Clone, PartialEq)]
pub enum StoreError { Io(String), Corrupt(String), Format { found: u32, expected: u32 }, Cancelled, Deadline }
pub type Generation = u64;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)] pub struct TargetId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)] pub struct PkgId(pub u32);

pub struct PackageRecord { pub repo: String /* "" = main */, pub pkg: String, pub build_file: String,
    pub build_hash: u64, pub state: PkgState, pub loads: Vec<String>, pub targets: Vec<TargetRecord> }
pub enum PkgState { Ok, Failed, Hint, Stale }
pub struct TargetRecord { pub name: String, pub kind: String, pub flags: gd_index::TargetFlags, pub line: u32,
    pub tags: Vec<String>, pub srcs: Vec<String> /* ws-rel */, pub deps: Vec<(String /* label */, gd_index::EdgeKind)>,
    pub main_class: Option<String>, pub test_class: Option<String>, pub main: Option<String>,
    pub importpath: Option<String>, pub generator: Option<(String, String)> }
impl TargetRecord { pub fn from_query(t: &gd_bazel_cli::query_out::QueryTarget, ws: &str) -> Option<Self>; }

pub struct Store { /* writer side: owned by the store-writer thread */ }
impl Store {
    pub fn open(cfg: StoreConfig) -> Result<Store, StoreError>;          // replays overlay, drops tmp-*
    pub fn snapshot(&self) -> std::sync::Arc<Snapshot>;
    /// Resumes the `build-<g>` directory named in `resume` if present (S-5).
    pub fn begin_base(&self, meta: BaseMeta, resume: Option<BuildResume>) -> Result<BaseBuilder, StoreError>;
    pub fn commit_base(&mut self, b: BaseBuilder) -> Result<Generation, StoreError>;
    pub fn apply(&mut self, deltas: Vec<DeltaEntry>) -> Result<Generation, StoreError>;
    /// Bumps the aspect generation only; the T1 generation is unchanged (S-9).
    pub fn put_aspect(&mut self, batch: Vec<gd_sync::reduce::InfoSummary>) -> Result<u64 /* aspect_gen */, StoreError>;
    pub fn mark_all_stale(&mut self) -> Result<Generation, StoreError>;          // `Full`, §5.5.3
    pub fn needs_compaction(&self) -> bool;
    pub fn compact(&mut self, cancel: &CancelToken) -> Result<Generation, StoreError>;
    pub fn set_meta(&mut self, f: impl FnOnce(&mut ManifestMeta)) -> Result<(), StoreError>;
}
pub struct BaseMeta { pub repo: String, pub bazel_release: Option<String>, pub attrs_hash: u64,
                      pub commit: Option<String>, pub t0: Option<T0Data> }
pub struct BaseBuilder { /* external sort */ }
impl BaseBuilder {
    pub fn add_package(&mut self, p: PackageRecord, shard: u32, attempt: u32, query_seq: u64) -> Result<(), StoreError>; // any order; spills sorted runs
    pub fn shard_done(&mut self, shard: u32, attempt: u32) -> Result<BuildResume, StoreError>;   // persisted in jobs/t1.json
    pub fn progress(&self) -> (u64 /* targets */, u64 /* bytes spilled */);
}
pub enum PackageDelta { Replace(PackageRecord),
                        Patch { repo: String, pkg: String, upserts: Vec<TargetRecord>, removes: Vec<String> },
                        Delete { repo: String, pkg: String } }
pub struct DeltaEntry { pub query_seq: u64, pub delta: PackageDelta }   // `Store::apply` takes Vec<DeltaEntry>
pub struct CancelToken { /* AtomicBool + deadline */ }

/// Immutable read view; Send + Sync; cheap to clone via Arc. All methods are bounded by the token.
pub struct Snapshot { /* base(s) + overlay generation + resident arrays + block cache handle */ }
impl Snapshot {
    pub fn generation(&self) -> Generation;
    pub fn stats(&self) -> IndexCounts;                       // plain counts; mapped to gd_proto::IndexStats by the daemon
    pub fn target_id(&self, label: &str) -> Option<TargetId>;
    pub fn brief(&self, id: TargetId) -> Result<gd_index::TargetBrief, StoreError>;
    pub fn summary(&self, id: TargetId) -> Result<gd_index::TargetSummary, StoreError>;   // hot + cold (+ aspect if any)
    pub fn aspect(&self, label: &str) -> Result<Option<gd_sync::reduce::InfoSummary>, StoreError>;
    pub fn package(&self, repo: &str, pkg: &str) -> Option<PkgId>;
    pub fn package_targets(&self, pkg: PkgId, filter: &gd_index::KindFilter, page: &gd_index::PageReq)
        -> Result<gd_index::Page<gd_index::TargetBrief>, StoreError>;
    pub fn dir_state(&self, dir: &str) -> gd_index::DirState;
    pub fn resolve(&self, from_pkg: &str, label: &str) -> gd_index::Resolution;
    pub fn owners(&self, ws_rel: &str, t: &CancelToken) -> Result<Vec<TargetId>, StoreError>;
    pub fn executables_for_file(&self, ws_rel: &str, limit: usize, t: &CancelToken) -> Result<Vec<TargetId>, StoreError>;
    pub fn edges(&self, id: TargetId, dir: Direction, mask: gd_index::EdgeMask, t: &CancelToken)
        -> Result<Vec<(TargetId, gd_index::EdgeKind)>, StoreError>;
    pub fn search(&self, q: &str, f: &gd_index::SearchFilter, limit: usize, cursor: Option<&str>, t: &CancelToken)
        -> Result<gd_index::Page<gd_index::SearchHit>, StoreError>;
    pub fn complete(&self, prefix: &str, from_pkg: &str, mode: CompleteMode, limit: usize, t: &CancelToken)
        -> Result<gd_index::Completions, StoreError>;
    pub fn children(&self, node: &gd_index::NodeKey, f: &gd_index::TreeFilter, scope: Option<&ScopeBits>,
        page: &gd_index::PageReq, t: &CancelToken) -> Result<gd_index::Page<gd_index::TreeNode>, StoreError>;
    pub fn iter_runnable(&self) -> impl Iterator<Item = TargetId> + '_;      // run-config export input (top-k, S-16)
    /// T2 scope as an iterator (no Vec of millions of labels; S-16); feeds `batch_labels` directly.
    pub fn scope_iter<'a>(&'a self, patterns: &'a [gd_label::TargetPattern]) -> impl Iterator<Item = TargetId> + 'a;
    pub fn closure_size(&self, roots: &[TargetId], depth: Option<u32>, cap: u64, t: &CancelToken)
        -> Result<(u64, bool /* capped */), StoreError>;
    pub fn closure_topo(&self, roots: &[TargetId], cap: u64, t: &CancelToken) -> Result<Vec<TargetId>, StoreError>;
    pub fn aspect_generation(&self) -> u64;
}
impl gd_sync::affected::LoadGraph for Snapshot { /* … */ }
pub enum Direction { Deps, Rdeps }
pub enum CompleteMode { Labels, Packages, Directories, Bzl }
pub struct ScopeBits { /* bitset over TargetId for one root's project view, per generation */ }
```
`IndexCounts` is a plain counts struct defined in gd-store (targets, packages, files, hint/stale/failed packages,
analysed targets, external repos); gd-store does not depend on gd-proto.

#### 5.6.8 Portability (D24) and worktree seeding
Every stored path is workspace-relative; labels are canonical (`@@//…` normalised as in gd-index); no host-specific data
besides MANIFEST's informational `workspace`.
- **Worktree seeding** (S-10, M5, `index/seed.rs`): when a workspace has no index, the daemon runs `git rev-parse
  --git-common-dir`; if `daemons.json` or another state directory records the same common dir with a committed index at
  commit C, it copies that base (hard links where the filesystem allows) and applies the delta `C..HEAD` (§5.5.1
  reconciliation) instead of a full T1. Each worktree still has its own daemon and main output base.
- Later: `gleisdreieckd index export|import --at <commit>` and a CI job that publishes the index; import = copy + delta
  `commit..HEAD`.

### 5.7 BEP streaming (`gd_bep::tail`, new module, wasm-safe)
```rust
pub struct BepTail { /* byte offset, partial-line buffer, skip state */ }
pub enum TailItem { Event(serde_json::Value), Skipped { id_kind: String, bytes: u64 }, TooLarge { id_kind: String, bytes: u64 }, Finished }
impl BepTail {
    /// `skip_kinds`: event id kinds skipped without materialising, whatever their size.
    /// `max_line`: any other line longer than this is reported as `TooLarge` (natively 64 MiB; in wasm 1 MiB).
    pub fn new(skip_kinds: &[&str], max_line: usize) -> Self;
    /// Feed bytes appended to the file since the last call (the daemon reads with read_at from `offset()`).
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<TailItem>);
    pub fn offset(&self) -> u64;
}
pub const SKIP_KINDS: &[&str] = &["pattern", "expanded", "progress", "structuredCommandLine",
                                  "unstructuredCommandLine", "optionsParsed"];
```
- v3.1 (S-11): only the kinds in `SKIP_KINDS` are skipped (the `pattern`/`expanded` event is one line of ≈ 55 MB at
  1 M targets); the skipper recognises the event id kind from the first 256 bytes. Every other kind is materialised up
  to `max_line` (64 MiB natively), so a large `namedSetOfFiles` or `targetCompleted` is never dropped silently. A
  `TooLarge` item marks the job `Partial` with "N BEP events exceeded 64 MiB".
- The engine's BEP handling in daemon mode (user builds) and the daemon's T2/T3 use `BepTail` (read only new bytes each
  tick) instead of `BepReader::feed_full_text` on the whole file (v2.1 §3.4); `BEP_MAX_BYTES` does not apply natively.
- Info-file paths are emitted to S8 as `namedSetOfFiles`/`targetCompleted` arrive (no `BepModel` accumulation of all
  named sets). Binary BEP decoding is WP29.

### 5.8 Memory caps (daemon)

| Component | R1M | R5M | Enforcement |
|---|---|---|---|
| `targets.hot` (16 B × N) | 16 MB | 80 MB | resident |
| `names.arena` (≈ 15 B × N) | 15 MB | 75 MB | resident |
| CSR offsets (fwd 4 B × N, rev 4 B × (N + N_ext)) | ≈ 9 MB | ≈ 45 MB | resident |
| Block indexes + `PkgRow[]` (40 B) + `strings` | ≈ 7 MB | ≈ 35 MB | resident |
| Block cache | 64 MiB | 192 MiB | LRU, configured |
| Overlay | ≤ 64 MiB | ≤ 128 MiB | compaction hard cap (§5.6.4) |
| Scope bitsets (1 bit × N per open root, ≤ 4) | 0.5 MB | 2.5 MB | per generation |
| Aspect index (16 B × analysed targets; sized by **closure**, S-2) | ≤ 16 MB (1 M) | ≤ 16 MB (cap 1 M analysed; above → scope warning) | resident |
| Pinned cursor snapshots (≤ 8, ≤ 60 s) | resident arrays shared; ≤ 32 MiB extra | ≤ 96 MiB extra | cursor table |
| Run-config top-k cache (≤ 1 200 × ~500 B per root) | ≤ 3 MB | ≤ 3 MB | bounded heap (S-16) |
| Engine + sync transient (queues, current shard, model) | ≤ 64 MiB | ≤ 96 MiB | `Limits` |
| Connections (rx + tx, all connections) | ≤ 64 MiB | ≤ 64 MiB | global budget (§4.6) |
| Outboxes (all sessions) | ≤ 32 MiB | ≤ 32 MiB | global budget → `Overflow` |
| **Steady total (target)** | **≈ 200 MiB ≤ 256** | **≈ 650 MiB ≤ 768** | WP27 bench (Ref) |
| Full T1 build extra: 2 × run buffer + merge heads + new resident arrays | + ≈ 200 MiB | + ≈ 480 MiB | `run_buffer_bytes` = 64 MiB (≤ 1 M) / 128 MiB |
| Full T1 build extra: edge-join buffers + new edge arrays being written (S-13) | + ≈ 64 MiB | + ≈ 320 MiB | partitioned join, streamed to disk |
| **Peak (target; old snapshot served, no concurrent compaction)** | **≤ 512 MiB** | **≤ 1.5 GiB** | WP21 + WP27 bench (Ref) |

### 5.9 Engine reuse and `DaemonHostIo` (v3.1, D28, E-4)
- gd-engine runs in the daemon **only** for user-initiated builds, tests, `bazel.command` and Run Anything (the v2.1
  build + diagnostics behaviour). Syncs (T2), T1, T3, heap probes and model writes are daemon-native (§5.3, §5.4).
- `DaemonHostIo` implements `gd_engine::HostIo` (already public) over `gd_hostio_std::StdHostIo` (extracted from
  `tools/gd-cli`, §10.2) with `StdLimits::native()`: no 8-handle/16 MiB/10 000-result emulation, a wake channel from
  reader threads to the engine thread, processes in their own process group, `interrupt` = SIGINT. Its `spawn` is
  admitted by the scheduler as a P0 request on the main lane (§5.3.1); the engine's existing lock-wait handling covers
  the wait.
- gd-engine changes needed: `Limits` + `Engine::with_limits`, the §7.1 guards + `Outcome::TooLarge`, and
  `HostIo::interrupt` (default = `kill`). `Job`, `JobCx`, `Step`, `BazelRun` stay `pub(crate)`
  (`crates/gd-engine/src/engine/job.rs:21-183`); no `submit_job`, no `SyncBackend`, no `serialize_roots`. Every public
  surface change is recorded in `docs/IFACE-CHANGES.md`.
- `trusted(root)` and `has_capability(cap)` answer from the consent mirror (§8.5): the requesting root's
  `RootOpen.trusted`/`Grants`. `fs.read:` capabilities are answered `true` for paths under the output base (the daemon
  reads them natively; the host grant is not involved).
- `data_dir`/`read_data`/`write_data` map to `<state>/data/`; `storage_*` to `<state>/storage.json` (meta, recent
  targets per root). The plugin sends MRU updates via `root.update` (settings carry `recent`).

### 5.10 Model files and run configurations
- Model files (`.project`, `.classpath`, `pyrightconfig.json`, `.bazelbsp/**`, on request `.openidea/settings.toml`,
  `.gitignore`) are written by the daemon with `std::fs` (atomic temp + rename, permissions preserved) under the v2.1
  ownership rule (`meta.written` hash), only for roots reporting `project.write` (§8.6). They reach jdtls/pyright like
  `project.write` output (verify-daemon-host §5).
- Ownership ledger across modes (E-15): `RootOpen.written` carries the plugin's v2.1 `meta.written` map, which the daemon
  merges into `storage.json`; every daemon write is reported as `ModelWritten{files: [{path, hash}]}`, and the plugin
  updates `meta.written`. So a file written in fallback mode is still ours after a Fallback → Daemon switch, and vice
  versa (WP24b acceptance test in both directions).
- `runconfigs.list` computes the top `max_run_configs` (≤ 1 200) runnable targets by the v2.1 sort key with a bounded
  heap over `Snapshot::iter_runnable`, scope first, via `gd_runtest::configs::export_from(iter)`; only those are cached,
  per (root, generation, settings hash) (S-16).

### 5.11 Logging
`log/daemon.log` (0600, rotation 2 × 8 MiB): one line per request class summary per minute, every job, every error with
an id; never environment variables or file contents. `daemon.log` RPC pages it for the plugin's "Show Daemon Log"
command (the plugin has no `fs.read` grant for the state directory).

---

## 6. The WASM plugin in daemon mode

### 6.0 IPC discipline (normative; D25)

Host facts this rests on (verified against `_ref/openidea`, HEAD `6b0490cc`): calls into one plugin instance are queued
and never concurrent; a provider queued behind a long call is dropped at 50 ms like a slow one, the soft deadline being
set at submission (`crates/ide-plugin/src/actor.rs:158-170`, `crates/ide-host/src/plugins/providers.rs:454-466`); a task
is the same call extended to 60 s, not a thread; IPC `read`/`write` get the call's remaining time with no unwind grace
and a deadline overrun traps the instance (`crates/ide-plugin/src/wit_host.rs:3399-3409`); `read` returns an empty
vector both on timeout and on EOF (`crates/ide-host/src/plugins/ipc.rs:98-121`); a cancelled `write` may leave a partial
frame (`ipc.rs:81-97`).

Rules (asserted by `conn.rs` and by WP25 tests with a `ScriptedPeer` that never answers):
1. **Total IPC wait per plugin call** (time spent inside `read`/`write`/`connect`, measured with `std::time::Instant`):
   - editor providers: ≤ 8 ms, one blocking RPC at most;
   - ticks, event handlers, exports, providers other than search: ≤ 10 ms;
   - search provider ≤ 300 ms, Run Anything / run-config completion ≤ 150 ms (popups: the user is not typing in an
     editor meanwhile);
   - user commands and view render/detail ≤ 1 s; MCP ≤ 1 s, `bazel_query` ≤ 3 s.
2. **No long polls** (`events.poll{wait_ms: 0}` always) and **no `begin_task` held across daemon waits**: daemon job
   progress is shown through the status item and `Status` events, re-armed by the tick (v2.1 B11 style). A host task is
   only used for a user command that itself completes within the rule-1 budget.
3. **Writes never block** (§4.6): credit ≤ 4 KiB unacknowledged; editor requests ≤ 2 KiB and only within credit.
4. **Requests are fire-and-collect**: a call writes its request(s) and returns; replies are collected by the next
   provider/tick with reads of 0–2 ms (`FrameDecoder::take_id` for the editor path; other frames stay stashed).
5. **Dead connection** (F-m2, E-7) — the connection is dead when: a `write` fails (`failed`/EPIPE, or `cancelled`, which
   may have left a partial frame); or two reads with timeout ≥ 5 ms return empty in < 1 ms (presumed EOF; confirmed by
   writing a `ping`); or requests are overdue by more than `d + 50 ms` three times in a row and a `ping` sent from the
   next tick gets no reply within 1 s (collected over ticks). A `cancelled` **read** (ordinary when typing supersedes a
   completion, `actor.rs:291-299`) keeps the connection.
6. **`ensure`** is started with `process.start` from a tick or command and polled with `child.wait(0)` (§3.3).
7. **Connect + handshake** may be pipelined: `connect`, then one write of `hello{resume}` + `root.open`, collected later.

### 6.1 What stays in WASM
- Starlark/`.bazelproject`/`.bazelrc`/`.bazelversion` editing (gd-starlark-syntax/sema, gd-builtins, gd-projectview,
  gd-bazelrc), buildifier formatting (`process:buildifier`, blocking run as in v2.1).
- Run launches via host `start_run`, test-tree parsing (`gd_runtest::testtree`), gutters, status items, notifications,
  diagnostics publication, views, search provider, MCP — all reading **through `IndexQuery`** (§6.3).
- Effects application (`effects.rs`) — fed from daemon events converted back into `gd_engine::Effect`.
- Not in WASM in daemon mode: `gd_engine::Engine` for that root, `TargetIndex`, `BuildIndex` globs, snapshot shards,
  BEP reading of syncs, `fs.read:` output-base reads.

### 6.2 New plugin modules (`plugin/src/daemon/`)

| File | Content |
|---|---|
| `conn.rs` | `DaemonConn`: `openidea_plugin::host::Connection` behind a `Transport` trait seam, `FrameDecoder` (+ stash), next id, credit counter and send queue (§4.6), `read_bounded` (the only `read` call site; enforces §6.0 with a per-call `IpcBudget` measured by `Instant`), dead-connection detection |
| `client.rs` | `Client`: typed `call::<M>(params, class) -> Result<M::Reply, CallError>`, `send::<M>` (fire-and-forget with pending id), `pump(budget)` dispatching replies to the pending map, `last_gen`, `last_ev` |
| `bootstrap.rs` | per-root state machine (§7.2): connect (XDG runtime name, `~/.cache` name, workspace-ancestor hash) → pipelined hello + root.open; `ensure` via `process.start` + `wait(0)` polling; backoff; resume token kept in host storage |
| `cache.rs` | editor caches (§6.4, §6.7), per-package validity, invalidation only by `IndexChanged` |
| `events.rs` | `drain(root)`: `events.poll{wait_ms: 0}`, per-item `Event → gd_engine::Effect` (unknown kinds skipped), status/busy bookkeeping, `ModelWritten` → `meta.written` |
| `remote_index.rs` | `RemoteIndex: gd_index::IndexQuery` (§6.3) |

`state.rs` (frozen file; WP19 integrator change): `ProjectUi` gains `mode: Mode` and `daemon: Option<daemon::RootLink>`;
`Gleisdreieck` gains `daemons: BTreeMap<String /* w12 */, daemon::Client>` (≤ 4). `engine: gd_engine::Engine` stays
for fallback roots.
```rust
pub enum Mode { Probing, Ensuring { since_ms: u64 }, Daemon, Reconnecting { attempt: u32, next_ms: u64 },
                Fallback(FallbackReason) }
pub enum FallbackReason { Forced /* engine = inIde */, NoIpcGrant, NotInstalled, NoProcessGrant, PinChanged,
    /// The `process:` grant has no pin: the launcher was not on PATH when the permission was allowed (F-M5, E-10).
    /// Detected from the host's `failed` text "was not found on PATH when this permission was allowed"
    /// (`_ref/openidea/crates/ide-host/src/plugins/api.rs:1532-1540`).
    Unpinned,
    /// The workspace's daemon runs on another host sharing this home directory (F-M8, E-24).
    OtherHost { host: String },
    /// A daemon with a different state directory holds the workspace lock (F-M7, E-5).
    AlreadyRunning { state_dir: String },
    PathTooLong { limit: u32 }, UnsafeDir, CrashLoop, Incompatible { daemon: String, side: UpdateSide }, NoWorkspace,
    Windows, Other(String) }
```

### 6.3 `IndexQuery` (one seam for every index read)
```rust
// crates/gd-index/src/query.rs
pub trait IndexQuery {
    fn generation(&self) -> u64;
    fn get(&mut self, label: &str) -> Lookup<Option<TargetSummary>>;
    fn targets_for_file(&mut self, ws_rel: &str) -> Lookup<Vec<TargetBrief>>;
    fn executables_for_file(&mut self, ws_rel: &str) -> Lookup<Vec<TargetBrief>>;
    fn package(&mut self, pkg: &str, filter: &KindFilter, page: &PageReq) -> Lookup<Page<TargetBrief>>;
    fn dir_state(&mut self, dir: &str) -> Lookup<DirState>;
    fn resolve(&mut self, from_pkg: &str, label: &str) -> Lookup<Resolution>;
    fn complete(&mut self, prefix: &str, from_pkg: &str, mode: CompleteMode, limit: usize) -> Lookup<Completions>;
    fn search(&mut self, q: &str, f: &SearchFilter, page: &PageReq) -> Lookup<Page<SearchHit>>;
    fn deps_of(&mut self, label: &str, page: &PageReq) -> Lookup<Page<EdgeRow>>;
    fn tree_children(&mut self, node: &NodeKey, f: &TreeFilter, page: &PageReq) -> Lookup<Page<TreeNode>>;
}
impl IndexQuery for TargetIndex { /* always Ready; thin wrappers over today's methods (fallback mode) */ }
```
`RemoteIndex` is constructed per call with the call's class and IPC budget: `RemoteIndex::new(&mut client, &mut cache,
CallClass::Editor, IpcBudget::editor())`. Every plugin read of `ProjectState.index` (daemon-split-map §4 counted 39 call
sites; a grep now finds 50–70 candidate lines and the code is still changing, E-37) is replaced by `backend.index(class)`
returning `&mut dyn IndexQuery`. Instead of a count, a lint test (WP25, extended by WP26) fails on any direct
`ProjectState.index`/`engine.` read outside the `backend` and fallback modules, so new call sites cannot bypass the
seam. `Pending`/`Unavailable` are handled at each call site with the
behaviour already used for "not synced" (no gutter, *unknown* in sema, "Loading…" view row).

### 6.4 Editor features within 50 ms

Cache-first; at most one blocking RPC per provider call (≤ 8 ms, §6.0); misses are filled asynchronously.

| Feature | Cache (key → value) | Prefetch trigger | Miss behaviour |
|---|---|---|---|
| Label resolution in BUILD/.bzl (`World::resolve_label`, diagnostics) | `(from_pkg, label) → Resolution`, LRU 32 768 | `buildfile.prefetch` on `EditorFocused` / document open of a BUILD file (all string labels of the file, ≤ 2 000), sent from the event call and collected by the next tick | `Unknown` → no "unresolved label" diagnostic (sema already supports unknown) |
| Package/dir existence (`World::is_dir`, `Vfs`) | `dir → DirState`, LRU 16 384 | same prefetch + `package.lookup` batch of the file's referenced dirs | `Unknown` |
| Label completion (`World::target_labels`) | `(prefix bucket, from_pkg, mode) → Completions`, LRU 512 | on focus: own package targets (`package.targets`) and `//` top-level dirs | local-only items (current file's names, builtins); `complete: false` → no "incomplete" marker possible, so the list is re-requested at the next keystroke |
| `.bazelproject` completion of `targets:`/`directories:` | same completion cache (mode Packages/Directories) | on focus of a `.bazelproject` | as above |
| Gutter for BUILD and source files, `bazel-file` status | `file → Owners`, LRU 4 096 | `file.owners{executables}` + `analysis.hint` on `EditorFocused` | the provider's one blocking `file.owners` RPC (daemon answers from T0/T1 in ≤ 3 ms), so misses are rare; a miss stays empty until the next edit/save/tab switch, because the host re-requests line markers only then and offers plugins no refresh call (U-40 is **false**, F-m7; upstream H26) |
| `test-results.parse` lookups (`TargetLookup`) | `label → TargetBrief` | at `start_run`: `target.brief` of the launched labels | `Other` language default |

Cache validity (v3.1, S-9): entries are valid **per package**, not per global generation. The only evictions are
`IndexChanged{Packages}` (exactly those packages) and `IndexChanged{All}` (everything); the plugin records
`evicted_at[pkg] = gen` and stores a reply's entries only if the reply's `g ≥ evicted_at[pkg]`. Aspect commits change
`ag`, never `g`, and evict nothing in these caches. WP25 test: with a daemon commit every 500 ms, the editor hit rate
over a 1 000-call replay is ≥ 95 %.

Async fill (normative algorithm, `cache.rs`):
```
lookup(key):                                 // budget = IpcBudget::editor() = 8 ms total, monotonic
  if cache.get(key) → Ready
  client.collect_own(0 ms)                   // take_id() for pending ids only; other frames stay stashed (F-m11)
  if cache.get(key) → Ready
  if pending.contains(key) or blocking_rpcs_this_call ≥ 1 or credit < request size → Pending
  id = client.send(request(key), d = 5 ms, x = 16 KiB);  pending.insert(key, id)
  client.collect_own(budget.left())           // returns early when id arrives; never longer than 8 ms in total
  cache.get(key) → Ready, else → Pending (the reply fills the cache when the next tick or provider collects it)
```
Each provider call starts with `client.collect_own(0)`; full decoding of stashed frames (events, prefetch replies)
happens only on ticks.

### 6.5 Timers and event drain
- Root tick `gd.tick.<h>` in daemon mode: collect replies + `events.poll{wait_ms: 0}` while `e > last_seen`, with ≤ 10 ms
  total IPC wait and bounded decode work per tick; apply effects in the window-bound call (v2.1 §3.4 window binding
  unchanged); poll a running `ensure` child; re-arm **250 ms** while replies are pending or credit is exhausted, 500 ms
  while the daemon reports `busy`, 2 s for 30 s after the last busy status, then stop (so idle reclaim can happen).
- `activate()` re-arms the root tick at 250 ms, so a rebuilt instance reconnects without waiting for the next user
  command (F-m1).
- Any window-bound call whose reply header shows `e > last_seen` arms the root's tick at 250 ms if not armed.
- Daemon jobs are shown in the status item (text, busy spinner, tooltip with shard k/n), not with `begin_task`
  (§6.0 rule 2).
- `files-changed` → `files.changed` (chunks ≤ 4 KiB, sent from ticks as credit permits); `vcs-changed` and bursts over
  2 000 paths → `files.changed{reconcile: true}` (§5.5.1). The subscription adds source-file creation/deletion for the
  extensions in `RootState.src_exts`.

### 6.6 UI over RPC
- **Targets view**: only expanded nodes are fetched (`tree.children`, ≤ 500 per page, "more…" nodes); render cost is
  O(visible). Filter toggle adds "Project scope only" (default on when `targets > largeRepoTargets`). Detail tabs: `Info`
  from `target.info`, `Deps` from `graph.edges` (instead of a ProcessLog query), `Query`/`BUILD` unchanged. Each
  render/expansion is a Command-class call (≤ 1 s); a page that does not arrive in time renders a "Loading…" row and the
  tick refreshes the view.
- **Search Everywhere**: `target.search` (Search class: one RPC per call, read ≤ 300 ms, limit ≤ 200; the previous search
  id is cancelled). **Run Anything**: `target.search_quick` (Interactive, ≤ 50).
- **`execution_configurations` export (2 s, no window)**: serves `runconfigs-<h>.json` from its data dir (≤ 4 MiB,
  v2.1 name), which ticks refresh in the background on `RunConfigsChanged` (`runconfigs.list` pages collected over
  ticks); at most one ≤ 500 ms `runconfigs.list` RPC when the file is missing (F-m6).
- **Test runs** launched with `start_run`: the plugin passes `--build_event_json_file=<runs_dir>/<config id hex>.json`
  (path from `hello`) and calls `run.bep_poll` (Poll class) from its tick while the run is live; test.xml contents
  arrive parsed, so no `fs.read` grant and no 16 MiB cap are needed. Runs whose BEP the daemon cannot see (daemon gone)
  fall back to the v2.1 path.
- **MCP**: §4.9 mapping; `bazel_query` is submitted as a job and polled within 3 s (§6.0).

### 6.7 Plugin memory caps (daemon mode)

| Item | Cap |
|---|---|
| Resolution cache | 32 768 entries (≈ 3 MB) |
| Dir-state cache | 16 384 entries (≈ 1.5 MB) |
| Completion cache | 512 entries × ≤ 100 items (≈ 5 MB) |
| BuildFileFacts | 64 files, ≤ 8 MB total |
| Owners cache | 4 096 files (≈ 1.5 MB) |
| Tree pages (expanded nodes only) | ≤ 20 000 items (≈ 3 MB) |
| Frame decoder per connection (buffer + stash) | ≤ 1.25 MiB |
| Send queue per connection (credit-limited) | ≤ 1 MiB |
| Pending requests | ≤ 256 |
| Run-config cache file | ≤ 4 MiB (on disk; ≤ 1 page in memory) |
| **Total** | **≤ 32 MiB**, independent of repository size |

---

## 7. Fallback mode (in-WASM engine)

### 7.1 What it is
v2.1 unchanged (Engine + `SdkHostIo` + `TargetIndex` + JSON shards), plus guards so the known walls are hit
deliberately:

| Guard (`gd_engine::Limits::host()`) | Value | On hit |
|---|---|---|
| `max_index_targets` | 40 000 | S4 stops reading, kills the query, keeps the previous index; outcome `TooLarge` |
| `max_query_bytes` | 96 MiB (below the 128 MiB stream cap) | same |
| `max_index_json_bytes` | 12 MiB (below the 16 MiB read cap) | do not persist a bigger index; `TooLarge` |
| BUILD files from `find_files` | 10 000 (= host cap) | repo marked *large* (status tooltip), no auto full sync |
| BEP file | 16 MiB (v2.1) | `Partial` + warning (v2.1) |

`TooLarge` (new `Outcome`/`SyncStatus::Failed` text): status "Bazel: repository too large for in-IDE mode"; editing
keeps working; the targets view shows one row "Large repository — install gleisdreieck-daemon or narrow the project
view" with actions. A project view whose quick-sync stays under the guards still syncs normally.

### 7.2 Mode selection (per root, setting `engine = auto | daemon | inIde`, default `auto`)
```
on adoption(root), and on activate() for roots without a connection:
  inIde                                  → Fallback(Forced)
  Windows host (path style \\)           → Fallback(Windows)                  [until WP30]
  ipc grant missing/denied               → Fallback(NoIpcGrant)
  connect(socket candidates, §3.2) ok    → pipelined hello/root.open → Daemon
  connect fails:
     process grant present               → Ensuring: process.start(ensure) → poll child.wait(0) from ticks
                                            ok                              → connect → Daemon
                                            starting | lock_failed | host timeout/kill | no JSON
                                                                            → stay Ensuring, retry (250 ms, 1 s, 2 s, 4 s …)
                                            no_workspace | path_too_long | unsafe_dir | crash_loop | incompatible
                                            | engine_missing | other_host | already_running
                                                                            → Fallback(<code>)  (§7.4 message)
     host start error "…was not found on PATH when this permission was allowed…"
                                         → Fallback(Unpinned) when a daemon was seen before (it is installed),
                                           else Fallback(NotInstalled) (the host text is the same for both)
     host start error: the approved file is missing → Fallback(NotInstalled)
     a command submitting a job meanwhile starts ensure at once (a start error decides now), else the job is
     queued until the decision (daemon or local engine) and runs there
     host start error "changed since it was approved"
                                         → Fallback(PinChanged)
     else (no process grant)             → Fallback(NotInstalled | NoProcessGrant)
Daemon → dead connection (§6.0 rule 5) → Reconnecting (1, 2, 4 … 60 s; ensure after the 2nd failure)
       → 3 failures within 10 min or crash_loop → Fallback(CrashLoop)
Fallback(*) → re-probe on: command daemon-connect / daemon-restart, settings change, every sync request (≤ once per 10 min)
engine = daemon: same, but never Fallback: the root stays editor-only with an error status instead.
```
Switching Fallback → Daemon: `engine.close_project(root)` (kills local jobs), drop the local index from memory (files
stay for a later fallback), invalidate caches, send `meta.written` in `RootOpen.written` (§5.10), status "Bazel:
connected to daemon". Daemon → Fallback: `engine.preload` + `open_project` with `syncOnOpen` honoured only if the root
is not marked large/`TooLarge`.

### 7.3 Small repositories with the daemon available
`auto` prefers the daemon whenever it is reachable: one code path, better cancellation and no host caps. Users who do
not want a background process set `engine = inIde`.

### 7.4 User messaging (exact texts; notifications are once per root and reason, keyed in `meta.onboarding`)

| Situation | Notification / status |
|---|---|
| Large repo (BUILD files ≥ 10 000 or `TooLarge`) and `NotInstalled` | "Large Bazel repository" — "This repository is too large for the in-IDE engine. Install gleisdreieck-daemon on the machine where the project is located to index all targets." [Install instructions] (`host::open_url` docs) [Grant access] [Keep in-IDE mode] |
| `NoIpcGrant` / `NoProcessGrant` and large | same text, primary action [Grant access] |
| `PinChanged` (host: "changed since it was approved") | "gleisdreieck-daemon changed since you approved it" — "Confirm it again in Settings › Plugins to keep using the daemon." [Grant access] |
| `Unpinned` (F-M5, E-10; only with evidence of an installed daemon, else `NotInstalled`: silent on small repositories, *Connect to daemon* shows "gleisdreieck-daemon is not installed" [Install instructions] [Open permissions]) | "gleisdreieck-daemon was installed after you allowed it" — "Clear 'process:gleisdreieck-daemon' in Settings › Plugins and select it again. If the daemon is not on PATH, choose its file there." [Open permissions] (`host::open_permissions`) |
| `OtherHost` | "gleisdreieck-daemon for this workspace runs on <host>, which shares your home directory. Using the in-IDE engine here. Set GLEISDREIECK_STATE_DIR to a local directory or use a local home to run a daemon on this machine." [Show daemon log] |
| `AlreadyRunning` | "A gleisdreieck-daemon started with a different cache directory (<state_dir>) already serves this workspace. Stop it (`gleisdreieck-daemon stop`) or start it the same way as the IDE." [Show daemon log] |
| `PathTooLong` | "Cannot use gleisdreieck-daemon: your home directory path is too long for a local socket (limit <computed> characters). Using the in-IDE engine." |
| `UnsafeDir` | "~/.cache/gleisdreieck/run must be a private directory (owner only). Fix its permissions or delete it." [Show daemon log] |
| `CrashLoop` | "gleisdreieck-daemon stopped unexpectedly 3 times. Using the in-IDE engine for now." [Show daemon log] [Retry] |
| `Incompatible` | `side = Daemon`: "This plugin needs a newer gleisdreieck-daemon (running: x.y)." [Install instructions]; `side = Plugin`: "gleisdreieck-daemon x.y needs a newer plugin: update the plugin." (Never shown within one proto major of each other, §4.11.) |
| Bazel program changed (E-11, F-m5) | One status warning per root: "The daemon runs Bazel from <path> (changed since first use)." [Restart daemon]; the tooltip always shows the daemon's Bazel path. |
| Analysis cache discarded (S-4) | "Your sync flags (<flag>) differ from your build flags; each analysis discards Bazel's analysis cache." [Open settings] |
| Status tooltip line | "Engine: daemon 3.0.0 (pid 4242) · 1,203,442 targets · index gen 57" or "Engine: in-IDE (small-repo mode) — <reason>" |
| Status tooltip, index server line (v3.2, §17.4; always in daemon mode) | `queryServer` resolves to `main` and the last T1 has ≤ 200 000 targets: "Index: uses your Bazel server (queryServer = main)." — `main` and more than 200 000 targets: "Index: uses your Bazel server (queryServer = main). With <n> targets loaded, every Bazel command in this workspace can start a few seconds later (about 2.5 s at 1 million targets). Set queryServer = separate to avoid this; indexing then runs a second Bazel server." — `separate`: "Index: separate Bazel server (queryServer = separate)." The value is the one the daemon resolved (`daemon.toml [settings]` wins over the IDE, §3.8). |

---

## 8. Security

### 8.1 Threat model (v3.1, E-11)
Same-user processes are trusted (they can already run anything as the user). **Whoever can connect to the socket can run
code as the user** — `bazel.command` allows `run`, `--run_under`, repository overrides and output-path flags, exactly as
the host labels `ipc:` "equivalent to running arbitrary code" (verify-daemon-host §1.3). The security boundary is
therefore: the 0700 run directory, the 0600 socket and the peer-uid check (§8.2). Defended: other local users,
cross-user socket squatting, path traversal through RPC parameters, resource exhaustion by a buggy client, cross-host
damage on shared homes (§3.4). **Not** defended, and not claimed: a same-uid process, or another plugin holding an
`ipc:` grant to this directory, impersonating the IDE. The consent mirror (§8.5) is a cooperative guard that keeps the
daemon's behaviour aligned with what the user enabled in the IDE; its inputs (`trusted`, grants) are client-reported.

### 8.2 Socket and directories
- **No TCP** anywhere: the daemon has no `TcpListener`/`TcpStream` code (CI grep check in `scripts/check.sh`); no
  loopback WebSocket (rejected in D14/D15).
- Run and state directories: created 0700; on every start `lstat` checks: directory, not a symlink, owner = `getuid()`,
  `mode & 0o077 == 0`; else `unsafe_dir`, no start. Same for `~/.cache/gleisdreieck`.
- Socket: bound under `umask(0o177)` → 0600, then renamed into place while holding the lock.
- Aliases: only `run/[0-9a-f]{12}.sock` symlinks pointing to a sibling `[0-9a-f]{12}.sock` created by this daemon;
  removed on exit.
- **Peer validation** on every accept: peer uid (`getpeereid` on macOS, `SO_PEERCRED` on Linux) must equal the
  daemon's uid; otherwise close and log.

### 8.3 What the daemon executes
- **Bazel**: program = `bazel` or `bazelisk` (per root `bazelProgram` enum from RPC), resolved on the **daemon's**
  `PATH` at start, or an absolute path from `daemon.toml` only (never from the repository or RPC). This bypasses the
  host's `process:bazel` hash pin and any per-project executable chosen in Settings › Plugins (F-m5, E-11), so the
  daemon records the resolved path and blake3 per root at first use, reports them in `RootState.bazel` and `status`,
  and raises a status warning with [Restart daemon] when the hash changes (§7.4). The daemon's `PATH`/`env_hash` are
  reported in `hello` and `status`; an IDE "Reload Environment" does not reach a running daemon, so `daemon-restart`
  is offered and `daemon.toml [env]` documented (E-34). Startup options are composed by the daemon only
  (`--noblock_for_lock`, `--output_base=<state>/qob`, `--max_idle_secs`, `--host_jvm_args=-Xmx…` for `qob`).
- **git**: only `rev-parse HEAD`, `rev-parse --git-common-dir`, `diff --name-only -z --no-ext-diff --no-textconv
  <commit> HEAD -- <pathspecs>`, `status --porcelain=v1 -z --untracked-files=normal --` with optional pathspecs (v3.2:
  run without pathspecs, and only when `core.fsmonitor = true`, §5.5.1), each with
  `-c core.hooksPath=/dev/null`, `GIT_OPTIONAL_LOCKS=0`, `GIT_TERMINAL_PROMPT=0`, `cwd = workspace` (E-31). fsmonitor
  (S-8): `-c core.fsmonitor=false` only when the repository's `core.fsmonitor` is a hook path (it would run a command);
  when it is boolean `true` (git's builtin daemon) it is allowed, because disabling it makes `status` lstat 4–20 M index
  entries. `<commit>` must match `^[0-9a-f]{40,64}$`. Any non-zero exit (including "dubious ownership") → "no git" →
  stat sweep.
- Nothing else. buildifier stays in the plugin (host-pinned `process:buildifier`).

### 8.4 Bazel argument policy (`security/argv.rs`)
This policy is defence in depth against confused settings and buggy clients, not against attackers (§8.1).
- Typed methods (`sync.start`, `build.start`, `analysis.*`, `runconfigs.*`) compose argv from typed values:
  target patterns validated by `gd_label::TargetPattern::parse` (no leading `-` other than exclusion syntax, no NUL,
  ≤ 32 KiB each, ≤ 10 000; > 100 go to `--target_pattern_file`); `extraBazelFlags`/`sync_flags` entries must start with
  `--`, contain no NUL/newline, and must not be startup options (Bazel rejects them after the command anyway; we reject
  early). Path-taking flags (`--run_under`, `--script_path`, `--build_event_*_file`, `--execution_log_*_file`,
  `--override_repository`, `--output_base`-like options) are accepted only when their path lies under the workspace,
  the output base or the state directory.
- `bazel.command` (Run Anything, the `start_run` fallback): requires a trusted root (client-reported); subcommand ∈
  {`build`, `test`, `run`, `coverage`, `query`, `cquery`, `aquery`, `info`, `mod`, `fetch`, `version`, `config`,
  `clean` (without `--expunge*`), `shutdown`}; the same path-flag rule; ≤ 512 args, each ≤ 32 KiB, no NUL; logged with
  the session id. (v3.0's `interactive: true` requirement is dropped: it was self-asserted.) `qob` accepts only `query`
  and `info` (§5.3.6).
- `bazel.query`: expression ≤ 64 KiB, passed via `--query_file`; output format from the enum only.
- Arguments are always passed as argv (`std::process::Command`), never through a shell.

### 8.5 Consent mirror (D22)
- Cooperative, not a boundary (§8.1). A root's Bazel work requires `trusted && (bazel || bazelisk)` from that root's
  latest `RootOpen` of the requesting session. Background T1/T2 for the workspace require at least one attached or recently detached (≤ 10 min) session
  with such a root, or `serve --trust` from the CLI / `trust_all_from_cli` in `daemon.toml`.
- Plugins do not run in Restricted Mode; the plugin reports `trusted` from its v2.1 probe (U-5) and sends
  `root.update` when it changes. Any `Untrusted` → the daemon cancels that root's queued jobs.

### 8.6 File writes and reads
- Writes only: model files (§5.10) under a root that reports `project.write`, `.bazelbsp/**` there, and the state
  directory. Never under `.git/`. Ownership-hash rule for every generated file (v2.1 §4.2.6); a file whose on-disk hash
  differs from our last write is user-owned and never touched (this replaces `project.write`'s unsaved-buffer guard,
  which the daemon cannot see; autosave never overwrites a newer disk file).
- RPC paths: workspace-relative, normalised (`gd_core::paths`), no `..`, no absolute paths, no NUL, no `\` on Unix.
  Absolute paths are accepted only where documented: `root.open.root` (must canonicalise to the workspace or below),
  `output.read.path` (must canonicalise into the output base, execution root or `bazel-testlogs` tree),
  `run.bep_poll.path` (must be directly under `runs_dir`).

### 8.7 Resource limits
Sessions ≤ 32, in-flight per session ≤ 16, frame ≤ 1 MiB, rx 4 MiB, tx 8 MiB, outbox 4 MiB per connection/session,
and global budgets rx + tx ≤ 64 MiB and outboxes ≤ 32 MiB (§4.6, E-27); job log 8 MiB ring per job, ≤ 64 jobs queued
per root; pinned cursor snapshots ≤ 8; disk: `disk_budget_gb` (default 10, `daemon.toml`) covering index, aspect
segments, BEP files and `qob`, reported in `IndexStats.disk_bytes` with a status warning at 80 % (S-17).

### 8.8 Supply chain
Release binaries are built by GitHub Actions from a tag (with `--remap-path-prefix`, so no checkout paths are embedded),
published with `SHA256SUMS` and GitHub artifact attestations (`gh attestation verify`); the Homebrew formulas pin
sha256. The launcher artifact is the `launcher-v1` release asset, re-attached and sha256-verified, never rebuilt (E-13).
macOS: Developer ID signing and notarization (`notarytool`, checked with `codesign -v`/`spctl -a` in CI) if the project
has an Apple Developer account (product-owner decision, §16.5); otherwise `install.sh` (curl does not set
`com.apple.quarantine`) and Homebrew are the only supported macOS paths, and `docs/daemon-install.md` documents
`xattr -d com.apple.quarantine` for browser downloads (F-m8, E-14). The launcher refuses engines in group/world-writable
locations (§3.1). The engine is trusted exactly like the launcher: the host pins only the launcher, so anyone able to
replace the engine next to it could equally replace the launcher (E-12).

---

## 9. Distribution and onboarding

### 9.1 Artifacts (v3.1: F-M6, E-2, E-12, E-13, E-14)
- GitHub release `launcher-v1` (once): `gleisdreieck-daemon-launcher-<triple>` binaries + `SHA256SUMS`. Every later
  release **re-attaches** these exact files (downloaded and sha256-verified by the workflow) — the launcher is never
  rebuilt, so toolchain or runner changes cannot change its hash.
- GitHub release `daemon-v<ver>`: `gleisdreieck-daemon-<ver>-<triple>.tar.gz` with `bin/gleisdreieck-daemon` (the
  `launcher-v1` binary), `bin/gleisdreieckd`, `LICENSE`, `NOTICE`. Triples: `aarch64-apple-darwin`,
  `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu` (glibc 2.17 baseline) or `-musl` (WP27 benchmarks musl's allocator
  against glibc under the multi-threaded query/info pools first and picks the one that meets §1.4),
  `aarch64-unknown-linux-*` likewise; `x86_64-pc-windows-msvc` with WP30 (Windows packaging — winget/scoop/MSI — TBD
  with WP30).
- `install.sh` (in the release and the repo; recommended on macOS because curl downloads carry no quarantine):
  installs both binaries into `~/.local/bin` (the launcher only if absent or a different `launcher-vN`; the engine
  always), prints the PATH hint, and with `--service` writes a launchd agent (`~/Library/LaunchAgents/…`) or systemd
  user unit running `gleisdreieck-daemon serve --workspace <dir> --alias <dir>` (the no-`process:` path, §9.5).
- Homebrew tap `gleisdreieck/tap`: `gleisdreieck-launcher` (installs the `launcher-v1` binary as
  `bin/gleisdreieck-daemon`; practically never updated) and `gleisdreieck-daemon` (depends on the launcher; installs
  `bin/gleisdreieckd`, which Homebrew links next to the launcher's link in `$(brew --prefix)/bin`, found by lookup rule
  1). `brew upgrade gleisdreieck-daemon` therefore never changes the pinned file.
- Cargo, two commands with fixed tags (cargo reinstalls a git package whenever the resolved revision changes, so one
  combined command would rebuild and re-hash the launcher on every upgrade):
  `cargo install --locked --git https://github.com/<org>/gleisdreieck --tag launcher-v1 gd-launcher` (once) and
  `cargo install --locked --profile daemon --git https://github.com/<org>/gleisdreieck --tag daemon-v<ver> gd-daemon`
  (per upgrade). A cargo-built launcher is pinned by its own local hash, which stays stable as long as that first
  command is not re-run.

### 9.2 Manifest delta (`plugin/plugin.toml`)
```toml
[capabilities]
optional = [ …v2.1…, "ipc:~/.cache/gleisdreieck/run/*", "ipc:$XDG_RUNTIME_DIR/gleisdreieck/*",
             "process:gleisdreieck-daemon" ]

[capabilities.reasons]
"ipc:~/.cache/gleisdreieck/run/*" = "Talks to gleisdreieck-daemon, a background helper you install separately that indexes large Bazel repositories, runs syncs and builds, and answers target searches."
"ipc:$XDG_RUNTIME_DIR/gleisdreieck/*" = "Talks to gleisdreieck-daemon when your home directory is on a network filesystem (Linux)."
"process:gleisdreieck-daemon" = "Starts gleisdreieck-daemon for the open Bazel workspace when it is not running yet."
```
Both are high-risk, asked once at install/update (verify-daemon-host §1.3). `engines.openidea` stays `^1.21` (≥ 1.4
needed for `ipc`). Declaring the grants is harmless when the daemon is not installed. The `fs.read:` grants of v2.1
remain for fallback mode.

### 9.3 Settings delta (`plugin/settings.schema.json`)

| Key | Type / enum | Default | Meaning |
|---|---|---|---|
| `engine` | `auto`/`daemon`/`inIde` | `auto` | §7.2 |
| `daemonIdleExitMinutes` | integer 5–1440 | 30 | §3.5 |
| `largeRepoTargets` | integer ≥ 1 000 | 100 000 | estimated analysis **closure** above this: aspect sync needs an explicit scope (§5.4.3); targets view defaults to scope-only |
| `targetShardSize` | integer 100–10 000 | 1 000 | T2 initial shard size; adapted towards 5 s per shard (daemon mode) |
| `analysisOnOpen` | `off`/`ask`/`auto` | `ask` | T3 trigger (§5.4.4); `auto` acts as `ask` while `sync_flags` are configuration-affecting |
| `allowBazelShutdown` | `never`/`ask`/`always` | `ask` | main-server heap policy (§5.3.5); `qob` is always restarted freely |
| `indexExternalRepos` | `onDemand`/`never` | `onDemand` | §5.4.2 |
| `queryServer` | `auto`/`main`/`separate` | `auto` | §5.3.6; workspace-level (§3.8) |

### 9.4 Commands delta
`daemon-status` (status details incl. versions and Bazel heap), `daemon-connect` (re-probe), `daemon-restart`
(`daemon.shutdown{Restart}` + `ensure --force`, started with `process.start` and polled), `daemon-stop`, `daemon-log` (pages `daemon.log` into the `Bazel`
output channel), `enable-analysis` (current file, T3), `index-rebuild` (`sync.start{Reindex{All}}`), `suggest-scope`
(`scope.suggest` → open the proposed project view as an unsaved document for review). Status menu gains "Engine: …" and
"Restart daemon".

### 9.5 Guidance flow (v3.1: F-M5, E-10)
`docs/daemon-install.md` (WP28) starts with: **"Install gleisdreieck-daemon first, then install or update the plugin.
If you installed the plugin first, re-select 'process:gleisdreieck-daemon' in Settings › Plugins after installing the
daemon."** The host pins `process:` grants to path and hash **at grant time**; a grant made while the launcher was not
on PATH has no pin, and installing later approves nothing (`api.rs:1532-1540`). Remote projects heal themselves (the
server re-resolves unpinned programs on every sync, `remote.rs:116-131`).
1. First adoption of a root, daemon reachable → nothing to say (status tooltip only).
2. Not reachable, small repo → fallback silently (tooltip says why).
3. Not reachable, large repo → §7.4 "Large Bazel repository" notification (once).
4. Grants missing → [Grant access] → `host::open_permissions()`.
5. After install: `daemon-connect` / the next sync request re-probes. If the start fails with the host's "not found on
   PATH when this permission was allowed" text → `Unpinned` notification with the exact re-selection steps (§7.4);
   [Retry] alone can never fix it.
6. No-`process:` path (first class): `install.sh --service` (or a hand-written unit) runs `serve --workspace <dir>
   --alias <dir>`; the plugin then needs only the unpinned `ipc:` grant. Caveats documented: macOS TCC denies a
   launchd-started daemon access to `~/Documents`/`~/Desktop` (T0 reports it, §5.4.1); Linux remote boxes need
   `loginctl enable-linger` (§3.5).
7. Remote projects: identical, texts say "on the machine where the project is located".

### 9.6 Future
- **#8407 (H8)**, plugin-provided hash-pinned downloads: the plugin would download the release tarball for the host's
  platform and the host would pin it; manual installation becomes optional. The launcher layout stays for manual
  installs.
- **H21** (below), host-managed plugin services, would replace `ensure`'s detaching and make Windows straightforward.

---

## 10. Repository changes

### 10.1 New crates and tools

| Path | Kind | Targets | Depends on | Owner |
|---|---|---|---|---|
| `crates/gd-proto` | lib | native + wasm32-wasip2 (workspace lints) | gd-core; gd-index, gd-runtest, gd-bep only for `convert` (`From` impls); serde, serde_json (`raw_value`). Owns every wire type (D27). | WP19 stubs, WP20 |
| `crates/gd-store` | lib | native only | gd-core, gd-label, gd-index, gd-bazel-cli (query_out), gd-sync (InfoSummary, affected), memchr | WP19 API skeleton, WP21 |
| `crates/gd-hostio-std` | lib | native only | gd-engine (HostIo trait), gd-core | WP24a-2 (moved from `tools/gd-cli/src/hostio.rs`) |
| `crates/gd-daemon` | lib + bin `gleisdreieckd` | native only | gd-proto, gd-store, gd-hostio-std, gd-engine and the logic crates, serde_json, libc | WP22 / WP22b / WP23 / WP24b (module ownership in §5.1) |
| `tools/gd-launcher` | bin `gleisdreieck-daemon` | native only; released once as `launcher-v1` | std, libc | WP22 |
| `tools/fake-bazel` | bin `bazel` (test double; E-16) | native only | gd-core, serde_json; reads the generator's `query-ndjson`/`bep-json`/`infos` | WP27b |
| `tools/daemon-e2e` | test harness (bin) | native only | gd-proto | WP31 |
| `tools/xtask/src/gen_scale.rs` | xtask subcommand `gen-scale` | native | gd-core | WP27 |
| `docs/research/artifacts/` | copies of `/tmp/gd-daemon-probe/probe.py`, `/tmp/gd-scale-tools/{gen.py,bench.sh,bepstat.py}`, `/tmp/gd-review-probe/`, `/tmp/gd-review-scale/huge` generator inputs (E-18) | — | — | WP19 |
| `packaging/` (`install.sh`, `homebrew/*.rb`, launchd/systemd unit templates), `.github/workflows/release-daemon.yml`, `.github/workflows/ci.yml`, `docs/daemon-install.md` | files | — | — | WP28 (CI workflow: WP19) |

Native-only crates start with `#[cfg(target_family = "wasm")] compile_error!("native only");` and are excluded from the
wasm check in `scripts/check.sh` (like gd-cli). gd-store, gd-proto and gd-daemon inherit the workspace clippy lints
(panic-free daemon); `unsafe` is allowed only in `gd-daemon/src/sys/` and `tools/gd-launcher/src/sys.rs`
(`#![deny(unsafe_code)]` crate-wide with a module-level `allow`, each block commented).
Root `Cargo.toml` (WP19, E-29) gains `[profile.daemon]` (`inherits = "release"`, `opt-level = 3`, `panic = "unwind"`):
the release profile stays `opt-level = "s"`, `panic = "abort"` for the wasm plugin, which would size-optimise the daemon
and abort it, for all sessions, on any panic the lints cannot see. Release CI and `cargo install --profile daemon` use it.

### 10.2 Changes to existing crates (additive; fallback behaviour unchanged)

| Crate | Change |
|---|---|
| `gd-index` | new module `query` (§4.10, §6.3): `TargetFlags`, `TargetBrief`, `Resolution`, `DirState`, `Page`, `PageReq`, `NodeKey`, `TreeNode`, `SearchFilter`, `KindFilter`, `EdgeKind`/`EdgeMask`, `EdgeRow`, `Completion(s)`, `CompleteMode`, `Lookup`, trait `IndexQuery` + `impl IndexQuery for TargetIndex` (WP19 writes all of it, E-3); `query::rank` with `TargetIndex::search` refactored onto it, output byte-identical (E-20; WP21) |
| `gd-engine` | `Limits` (all hard-coded host constants: `BEP_MAX_BYTES`, `MAX_LOSSLESS_BYTES`, `QUERY_MAX_BYTES`, `DATA_MAX_BYTES`, `MAX_STDOUT`, `MAX_LIVE_HANDLES`, `INFOS_PER_TICK`, `PACKAGE_READS_MAX`, `SLICE_MS`, `PARK_INDEX_TARGETS`, `FIND_CAP` handling) + the §7.1 guards + `Outcome::TooLarge` + `Engine::with_limits` (WP24a-1); `HostIo::interrupt` (default = `kill`). No `submit_job`, `SyncBackend`, `serialize_roots` or public `Job` (D28, E-4). Each change recorded in `docs/IFACE-CHANGES.md`. |
| `gd-bep` | module `tail` with skip kinds (§5.7) |
| `gd-bazel-cli` | `INDEX_ATTRS` (+ `outs,out`), `index_query(...)` builder (`--query_file`, lane-aware: `qob` options only with the `qob` output base, unit-tested), `package_list_query()`, `heap_info()` builder, `startup::{noblock_for_lock, output_base, max_idle_secs, host_jvm_xmx}` helpers, `flags::analysis_neutral` allowlist (§5.3.5); WP29: `query_proto` decoder |
| `gd-sync` | `scope::batch_labels` (HG `calculateTargetBatches` on labels, accepting an iterator + a topological rank), module `affected` (§5.5.2; types by WP19, rules by WP23), `model::build_with` accepting an iterator of summaries; `MAX_PACKAGE_READS` via a parameter |
| `gd-bazelrc` | `Options::loading_relevant_diff(&self, other) -> Vec<String>` and `deleted_packages()` (§5.4.1, §5.5.2) |
| `gd-runtest` | `configs::export_from(iter: impl Iterator<Item = TargetSummary>, common, prefs, limit)` (bounded top-k); `export` becomes a wrapper |
| `tools/gd-cli` | uses `gd-hostio-std` (no behaviour change; keeps host-emulating limits via `StdLimits::host()`) |
| `plugin` | `daemon/` modules (§6.2), `state.rs`/`events.rs`/`effects.rs` router additions (WP19 integrator), `Backend` dispatch at every index read (lint-enforced, §6.3), manifest/settings/commands deltas (§9.2–9.4) |

### 10.3 Unchanged
gd-core (except a `paths` helper re-export if needed), gd-starlark-syntax, gd-starlark-sema (its `World` already
supports *unknown*), gd-builtins, gd-projectview, gd-label, gd-model-writers.

### 10.4 New dependencies (each justified)

| Dependency | Where | Reason | Alternative rejected |
|---|---|---|---|
| `libc` 0.2 | gd-daemon, gd-launcher (native only, `cfg(unix)`) | `setsid`, `close_range`/`close`, `dup2`, `getuid`, peer uid (`getpeereid`/`SO_PEERCRED`), `kill(-pgid, SIGINT)`, `umask`, `statfs`, `setpriority`/`pthread_set_qos_class_self_np`, `proc_pidinfo`, `setsockopt(SO_SNDBUF)`. Tiny, no transitive deps. | `/bin/kill` subprocesses (gd-cli does this) cannot cover peer credentials, `getuid` or `setsid`; `UnixStream::peer_cred` is not stable |
| `serde_json` feature `raw_value` | gd-proto | decode the envelope once, then the typed payload, without an intermediate `Value` (saves fuel in wasm) | `Value` round trip (2× parse) |
| `memchr` 2 (already in `Cargo.lock`) | gd-store | `memchr2`/`memmem` for the name scan | `str::find` (slower, no two-byte candidate search) |
| `windows-sys` (WP30 only) | gd-daemon, gd-launcher on Windows | named pipes, DACLs, process creation flags | — |
| — `fst` | not now | only if WP21 misses §1.4 search/completion numbers | |
| — `tokio`, `notify`, `redb`, `rusqlite`, `tantivy`, `memmap2`, `blake3`, `crossbeam` | rejected | std threads/channels, `read_at`, fnv hashing and our own segments suffice (D19, D20) | |

The v2.1 dependency policy for logic crates (§2.2) is unchanged; gd-proto and gd-index stay within it (serde/serde_json).

---

## 11. Migration of gd-engine features

### 11.1 Feature map

| v2.1 feature (section) | Daemon mode | Fallback mode |
|---|---|---|
| Quick sync (§4.2.1) | replaced by T0 + lazy/full T1 (§5.4); `sync.start{Quick}` = T1 delta of the project-view packages | unchanged + guards |
| Full sync S0–S11 (§4.2.2) | daemon-native T2 (`sync/t2.rs`, D28): S4 = T1 (no per-sync query); S5/S6 via gd-sync/gd-bazel-cli builders; S7–S9 sharded, tailing BEP, parallel S8, store commit per shard; S10/S11 via `model::build_with` + model writers + events | unchanged |
| Info sources (§4.2.3) | `outputBase` always available natively (no `fs.read` grant); `query` = T1 only | unchanged |
| Partial sync (§4.2.4) | `sync.start{Paths/Patterns}` → T2 batch for those targets (closure-guarded); merge per target in the aspect store (no whole-snapshot merge) | unchanged |
| File-change classification (§4.2.5) | `gd_sync::affected` (§5.5.2); `.bzl`, `.bazelrc` and lockfile changes are incremental unless loading-relevant (no longer "full") | unchanged |
| Model files (§4.2.6) | daemon writes (§5.10) | unchanged |
| Build + diagnostics (§4.3) | `build.start` → gd-engine build job in the daemon (P0, main lane); diagnostics as events | unchanged |
| Exported configs (§4.4.1) | `runconfigs.list` + plugin cache file | unchanged |
| Run/test launches (§4.4.3) | plugin `start_run`; BEP via `run.bep_poll` | unchanged |
| Run Anything `bazel …` (§4.4.6) | `bazel.command` | unchanged |
| Gutters/status (§4.5, §4.6) | `file.owners` cache | unchanged |
| Targets view/search (§4.6) | paged RPC (§6.6) | unchanged (≤ 40 000 targets) |
| Starlark resolution (§4.7) | RPC-backed `World` caches (§6.4) | unchanged |
| MCP (§4.11) | RPC mapping + `bazel_rdeps` | unchanged |
| Persistence (§3.5) | store + `<state>/storage.json`; plugin storage only for `recent` MRU and onboarding flags | unchanged |
| Recovery (§4.1) | journal (§3.7) | unchanged |
| Cancel (§3.4, U-6) | SIGINT, server actually aborts | unchanged (SIGKILL, waits for lock) |

### 11.2 No `SyncBackend` seam (v3.1, E-4, D28)
v3.0 planned to move S4/S8/S8b/S9 of `crates/gd-engine/src/sync/job.rs` (≈ 2 000 lines, still being changed by v2.1
work) behind a new `SyncBackend` trait and to make gd-engine's crate-private `Job` model public. That is a refactor, not
an additive change, and it would freeze files other engineers are editing. v3.1 drops it: the daemon implements T2
natively from the same pure functions the engine uses (gd-sync `scope`/`info`/`reduce`/`model`, gd-bazel-cli
`sync_build`, gd-bep), so gd-engine's sync job is untouched and runs only in fallback mode. Parity is proven by tests,
not by shared orchestration code: WP24b replays the recorded v2.1 Bazel fixtures (`fixtures/recorded/bazel-{7.5.0,
8.2.0,9.3.3}`) through `fake-bazel` and requires the same `ProjectModel`, model files and diagnostics as the v2.1 gd-cli
e2e goldens. If the two orchestrations later drift, extracting a shared trait is reconsidered once v2.1 stops changing
`sync/job.rs`.

### 11.3 Phases
1. **M4 Daemon index** (WP19, WP20–WP23, WP22b, WP24a-1/2/3, WP25, WP27, WP27b): daemon lifecycle, protocol, store, Bazel lanes,
   T0/T1 (lazy, full in `qob`, delta), plugin client under the §6.0 discipline; search, tree, owners, gutters,
   completion and resolution in daemon mode. User builds go through the daemon's gd-engine. Until M5, `sync.start{Full}` in
   daemon mode answers with the status "Analysis sync for daemon mode arrives with M5" (index features work; users who
   need analysis on a small repo set `engine = inIde`).
2. **M5 Daemon sync & run** (WP24b, WP26, WP31): T2 sharded scoped sync with closure guard and preemption, T3, heap
   policy, model files, run configs, test BEP via daemon, MCP, worktree seeding; runtime checklist §13.3.
3. **M6 Scale & distribution** (WP28, WP29): release pipeline, Homebrew, binary decoders, R5M acceptance (Ref kind).
4. **M7 Windows** (WP30), gated on H23 or the per-user secret (§3.10).

---

## 12. Work breakdown

v2.1 §5.0 rules apply (ownership, `scripts/check.sh`, `perf_*` tests, sizes S/M/L). Interfaces in §4 (shape, per
§4.11), §5.5.2 (`gd_sync::affected` types), §5.6.7, §6.3 and the `gd-index::query` types are written as stubs by
**WP19** and frozen as git tag **`iface-v3`** on day 3; changes only through the architect, who updates this document
first. Every acceptance criterion is of kind **CI** (hosted runner, `fake-bazel`, ≤ R100k, asserted at 3× the §1.4
budget) or **Ref** (reference machine, 1×, report checked into `docs/reports/`) (E-17). Milestone gates name the kinds
they need (§12.2). Every package owns its files exclusively; shared files belong to WP19 (E-3).

### 12.1 Packages

#### WP19 — v3 integrator and day-1 host spike — M (days 0–3, then integrator role through M5)
- **Owns**: root `Cargo.toml`/`Cargo.lock` (new members, `libc`, `[profile.daemon]`), `scripts/check.sh` (no-TCP grep,
  native-only exclusions, new lints), `.github/workflows/ci.yml`, `docs/UPSTREAM.md` (H18–H26), `docs/IFACE-CHANGES.md`
  v3 entries, `docs/research/artifacts/**`, the plugin's `state.rs`/`events.rs`/`effects.rs`/`exports.rs` router edits,
  and all `iface-v3` stubs: `gd_index::query` (types, `IndexQuery`, `impl IndexQuery for TargetIndex`),
  `gd_sync::affected` types + `LoadGraph`, the `gd_store` API skeleton (§5.6.7, bodies `todo!()` behind a feature),
  `gd_proto::methods` list and frame header.
- **Depends on**: none.
- **Spike** (E-19), using the existing runtime harness (`docs/runtime-harness.md`, `scripts/runtime/`,
  `tools/runtime-e2e`) in host mode before the freeze: a minimal plugin build doing `connect`/`write`/`read(timeout)`
  against a Python echo server in `~/.cache/gleisdreieck/run/`; it measures empty-read semantics (EOF vs timeout), the
  trap when a `write` blocks to the deadline (H19), alias-symlink `connect`, `process.start` of a detaching launcher from
  a timer with `wait(0)` polling (U-37), survival across window close and idle reclaim (U-30), and, with Bazel 8.2.0 on
  the synthetic 1 M workspace, the single-package query latency after one BUILD edit (U-45) and the main-server tax
  after a full load (U-44 method). Results in `docs/reports/v3-spike.md`; the architect adjusts §1.4/§6.0 before the
  freeze.
- **Acceptance** (CI): `cargo check` of the whole workspace with all stubs, wasm clippy green, `check.sh` green;
  artifacts copied from `/tmp` and cited by repo path; spike report merged.

#### WP20 — Protocol crate (`crates/gd-proto/**`, `fixtures/proto/**`) — M
- **Depends on**: WP19.
- **Tasks**: frame codec (16-byte header, `Ack`, `take_id`, stash), envelopes, `Method` trait + `methods!` list (§4.9),
  all wire types owned in gd-proto with `convert` `From` impls (§4.10), event types, `paths` (`hash12`,
  `socket_candidates`, `max_home_len`), serde lint test (§4.11), compatibility harness (historical goldens),
  `testkit::ScriptedPeer` (in-memory duplex with scripted replies, silence, close, partial reads, credit stalls; the SDK
  mock's IPC is an echo buffer, H22).
- **Acceptance** (CI): round-trip of every method and event with golden JSON in `fixtures/proto/0.1/`; decoding with
  added unknown fields and unknown enum variants succeeds (events skipped item by item); `FrameDecoder` property test
  over every split point of 1 000 random frame sequences; rejects bad magic/oversize; wasm clippy green;
  `perf_decode_search_page`: 64 KiB `Page<SearchHit>` decode ≤ 1 ms native.

#### WP21 — Store (`crates/gd-store/**`, `gd_index::query::rank`) — L
- **Depends on**: WP19 (API skeleton, `gd-index::query`, `LoadGraph`); WP27 `query-ndjson` for perf.
- **Tasks**: §5.6 completely (segments, external sort with attempt tags and resumable `build-<g>`, sort-merge edge join,
  overlay with `query_seq` commit rule, `Patch` deltas, compaction policy, aspect records with `aspect_gen` and segment
  compaction, search with the shared rank, short-query modes, complete, tree, graph with caps, `closure_size`/
  `closure_topo`, `scope_iter`, `LoadGraph`), failpoints; refactor `TargetIndex::search` onto `rank` without output
  change.
- **Acceptance**: (CI) oracle tests: for 200 random workspaces (≤ 20 000 targets each) every query agrees with
  `gd_index::TargetIndex` (get, targets_for_file, executables_for_file, package, **ordered** search top-50 lists) before
  and after random overlay deltas and after compaction; `TargetIndex` goldens byte-identical; failpoint test crashes at
  every step of commit, overlay rewrite and compaction and reopens successfully; an edit applied during a full base
  build survives the commit; a resumed build after a crash equals an uninterrupted one; format test round-trips every
  `EdgeKind` at the maximum id; `rdeps` of an ext label work. (Ref, R1M-realistic NDJSON; memory as defined in §1.4
  rule 2, v3.2) build ≤ 20 s with peak memory ≤ 512 MiB (RSS ≤ 640 MiB) **with an old snapshot served**, open ≤ 1 s,
  steady memory ≤ 256 MiB, search p50 ≤ 5 / p99 ≤ 10 ms over a
  1–12-byte query mix, owners/resolve ≤ 5 ms cold, tree page ≤ 5 ms, `Patch` of one 100 000-target package ≤ 200 ms
  and ≤ 2 MB of overlay; (Ref, R5M) build ≤ 120 s, peak ≤ 1.5 GiB (RSS ≤ 1.9 GiB) with an old snapshot served,
  search p99 ≤ 30 ms on a quiet machine, steady ≤ 768 MiB, compaction time reported (decides §5.6.4 partitioning; a
  clean run above 54 s, 90 % of the trigger, makes partitioning a planned item, §17.3).

#### WP22 — Daemon core and launcher (`crates/gd-daemon/src/{main.rs,config.rs,sys/**,server/**,lifecycle/**,security/**,query/handlers.rs skeleton}`, `tools/gd-launcher/**`) — L
- **Depends on**: WP19, WP20.
- **Tasks**: §3 (ensure with deadline and lock-fd handoff, serve, lock in the run dir, host id, idle exit, registry,
  upgrade re-exec, journal with start times, crash loop, persisted aliases, hardening, non-local home), §4 server side
  (sessions with resume tokens, outboxes, dispatch, acks/credit, global byte budgets, pinned cursors, cancellation,
  `catch_unwind`), §8.2–8.4, §8.7, launcher with the §3.1 lookup.
- **Acceptance** (CI): host-kill emulation through the **real** code path (the test spawns the launcher binary with a
  `process_group(0)` + piped stdio, as the host does, runs `ensure`, waits for exit, `kill(-pgid, SIGKILL)`) → daemon
  alive with `getsid(server) == server pid` and `getpgid(server) != launcher pid`, the host-side reader sees EOF on both
  pipes (no inherited fds), socket answers; 20 concurrent `ensure` plus one `serve` started with a different
  `XDG_CACHE_HOME` → exactly one daemon, the other reports `already_running`; idle exit; stale socket recovery; a lock
  whose content names another host id is never broken and yields `other_host`; `max_home_len()` = 54 on both OSes and a
  54-character HOME binds; engine replaced on disk → re-exec at idle with the same pid; version matrix per §4.11;
  peer-uid mismatch closes (stub peer-cred provider); unsafe dir (0755, symlink, foreign owner) refused; launcher finds
  the engine in the cargo, install.sh, tarball and Homebrew (symlinked `bin/`) layouts and ignores
  `$GLEISDREIECK_ENGINE` in release builds; frame fuzz (1 M random frames) never panics; a client that stops reading
  is disconnected without affecting others; global byte budgets hold with 32 sessions. (Ref) `ensure` against a running
  daemon ≤ 300 ms, cold start to `ping` ≤ 500 ms, request p99 overhead (ping) ≤ 0.5 ms with 16 concurrent sessions.

#### WP22b — Bazel lanes (`crates/gd-daemon/src/lanes/**`, gd-bazel-cli `startup::*`/`flags::analysis_neutral`/lane-aware builders) — M
- **Depends on**: WP19, WP27b (fake Bazel).
- **Tasks**: §5.3 completely: two lanes, process runner (own pgid, SIGINT/SIGKILL, reap, journal), priorities,
  preemption rules, `--noblock_for_lock` handling for P1/P2, exit-9 reroute/park, 250 ms P2 gap, heap policy for both
  lanes, `qob` options and assertions, stderr scan for "discarding analysis cache", `DaemonHostIo` admission hook.
- **Acceptance** (CI, against `fake-bazel` with a fake clock): P0 starts ≤ 2 s + SIGINT latency behind a P2 T1 shard;
  P1 preempts a P2 T1 shard after 500 ms; P0 interrupts a T2 shard after 5 s and the shard is requeued at the head;
  exit 9 on main reroutes P1 to `qob` (or parks it) without blocking other jobs; consecutive P2 commands leave ≥ 250 ms;
  a unit test fails if `--notrack_incremental_state`/`--nokeep_state_after_build` are combined with the main output
  base, and if `qob` is asked to `build`; `allowBazelShutdown = ask` never shuts main down without a reply; SIGINT cancel
  ends the fake server command; orphan recovery kills only exact (pid, start time) matches.

#### WP23 — Indexer T0/T1 (`crates/gd-daemon/src/index/**`, rules in `crates/gd-sync/src/affected.rs`, gd-bazel-cli `index_query`/`package_list_query`/`INDEX_ATTRS`, gd-bazelrc helpers) — L
- **Depends on**: WP21, WP22, WP22b, WP24a-2, WP27b.
- **Tasks**: §5.4.1, §5.4.2, §5.5 (lazy coalescer, authoritative package list, full sharded build in `qob` with resume,
  delta with `Patch`, reconciliation incl. first-`root.open` and `vcs-changed`, git pathspecs and fsmonitor policy,
  source-file create/delete handling, `.bazelrc`/lockfile diffs, 20 % threshold, `Full` = stale + priority re-query +
  background rebuild, external repos only when fetched, failure handling without halving), `affected_packages` rules;
  M5: worktree seeding (§5.6.8).
- **Acceptance**: (CI) `affected` unit tests mirror Query Sync's `AffectedPackagesCalculatorTest` cases plus
  `BUILD.bazel` load edges, `.bazelrc` option diffs and lockfile repo diffs; T0 honours `.bazelignore`,
  `--deleted_packages` and nested repository markers (both added to the "equal to one unsharded `//...` query" test);
  against `fake-bazel`: a broken package is flagged `PKG_FAILED` without halving; an interrupted shard's records are
  not duplicated; restart mid-T1 resumes from `build-<g>`; an edit during a full T1 survives; a 3 MiB query line is
  parsed, a 65 MiB one marks `too_large`; worktree seeding copies and deltas (M5). (Ref, real Bazel 8.2.0 on
  R1M-realistic; v3.2 numbers, §1.4/§17) T0 ≤ 3 s; full T1 end-to-end in `qob` ≤ 55 s warm and ≤ 70 s cold, on `main`
  ≤ 100 s, daemon share ≤ 10 s on every lane; results equal to one unsharded `//...` query (labels, kinds, srcs, deps);
  main tax after a full T1 ≤ 50 ms with `qob`, and with `main` reported with guard ≤ 3.0 s; one BUILD edit →
  `IndexChanged{[pkg]}` after debounce with the main lock free (U-45) ≤ 1 s in `qob`, ≤ 3.5 s on `main`; a `.bzl` loaded
  by 100 packages ≤ 3 s (`qob`); a save of the 100 000-target package ≤ 5 s (`qob`), overlay growth ≤ 2 MB, no full
  compaction; a P1 delta completes while a terminal `bazel build` holds the main lock (`qob`); reconciliation with the
  §5.5.1 v3.2 strategy ≤ 1 s on the 3.8 M-file checkout (U-43 false; `git status` with pathspecs is not used).

#### WP24a — Engine seams and shared pieces — split in three independent packages (E-4)
- **WP24a-1 — `Limits`, guards, `TooLarge`** (`crates/gd-engine/src/limits.rs` + additive edits) — S. Depends on none;
  ships first (also helps v2.1 users). Acceptance (CI): all existing gd-engine goldens, FakeIo scenarios and gd-cli e2e
  pass unchanged; new FakeIo scenarios for `TooLarge` at 40 001 targets and for index JSON > 12 MiB; `HostIo::interrupt`
  default = kill.
- **WP24a-2 — `gd-hostio-std`** (`crates/gd-hostio-std/**`, `tools/gd-cli/src/hostio.rs` removal) — S. Depends on none.
  Acceptance (CI): gd-cli e2e byte-identical with `StdLimits::host()`; `StdLimits::native()` lifts the caps.
- **WP24a-3 — `BepTail`, `batch_labels`, `export_from`** (`crates/gd-bep/src/tail.rs`, `gd_sync::scope::batch_labels`,
  `gd_runtest::configs::export_from`) — S. Depends on none. Acceptance (CI): `BepTail` with a 60 MB single `pattern` line
  fed in 4 KiB pieces (memory ≤ 2 MiB, skipped), a 3 MiB `namedSetOfFiles` line yields its files, a 65 MiB other line
  yields `TooLarge`; `batch_labels` matches HG test vectors and respects a topological rank; `export_from` top-k equals
  the first k of the full v2.1 export.

#### WP24b — Daemon sync T2/T3, builds, runs (`crates/gd-daemon/src/{engine_thread.rs,hostio.rs,sync/**,runs.rs}`) — L
- **Depends on**: WP21, WP22, WP22b, WP24a-1, WP24a-2, WP24a-3, WP27b. (Not on WP23: T2 tests use a store built from
  generator NDJSON.)
- **Tasks**: engine thread + `DaemonHostIo` + consent mirror (user builds/tests/commands); daemon-native T2 (closure
  estimate and guard, dependency-first shard order, adaptive shard size, preemptible shards, per-shard commit with
  `aspect_gen`, BEP tail, info pool, BEP file deletion, OOM halving, resume); T3 coalescer with the `sync_flags` rule;
  model files with the cross-mode ownership ledger (§5.10); run configs (top-k); `run.bep_poll`, `output.read`.
- **Acceptance**: (CI, `fake-bazel` replaying `fixtures/recorded/bazel-{7.5.0,8.2.0,9.3.3}`) the daemon T2 produces the
  same `ProjectModel`, model files and diagnostics as the v2.1 gd-cli e2e goldens; recorded FakeIo transcripts of v2.1
  builds replayed through the engine thread produce the same effect sequence (as events); closure guard fires for a
  20-target scope whose closure exceeds `largeRepoTargets`; OOM (exit 33 from fake-bazel) halves shards; kill -9 of the
  daemon mid-T2 → restart offers Resume and continues at the shard; fallback-written model file → switch → daemon
  rewrite succeeds, and the reverse; a configuration-affecting `sync_flags` entry downgrades `analysisOnOpen = auto`.
  (CI + Ref) R100k full-scope sync ≤ 60 s, daemon peak ≤ 512 MiB. (Ref) 20 000-target scope in R1M-realistic: closure
  reported, ≤ 3 ms per closure target warm; T3 on an analysed file ≤ 1.5 s. (CI, v3.2) a preempted T2 shard is requeued
  as **the same shard** (same pattern file, head of P2), also after a daemon restart, and the remaining scope is not
  re-cut. (Ref, INFO until a workspace with ≥ 10 s shards exists) cost of a requeued shard vs a fresh one, reported
  (U-42; §17.5).

#### WP25 — Plugin daemon client (`plugin/src/daemon/**`, `plugin/src/world.rs`; manifest/settings/commands deltas; router edits via WP19) — L
- **Depends on**: WP19, WP20 (testkit).
- **Tasks**: §6.0–6.5, §7.2–7.4, bootstrap with `process.start` and reconnect, credit/send queue, dead-connection
  rules, Backend dispatch at the non-UI index reads, `World` caches and async fill, event drain, mode switching,
  notifications, the `IndexQuery` lint.
- **Acceptance** (CI; MockHost + `ScriptedPeer` via the `Transport` seam): MockHost records the IPC wait of every entry
  point: editor ≤ 8 ms and every non-command, non-popup entry point ≤ 10 ms with a peer that never answers; a peer that
  stops reading never makes a `write` block (credit) and never traps; silent, closed and slow peers are classified per
  §6.0 rule 5 (no reconnect storm on slow replies; dead peer detected); a cancelled write reconnects, a cancelled read
  does not; a provider call never issues more than one blocking RPC; cache-hit path ≤ 0.6 ms native; editor hit rate
  ≥ 95 % over a 1 000-call replay with a commit every 500 ms; instance rebuild → reconnect + resume on the first tick;
  every §7.2 transition (including `Unpinned`, `PinChanged`, `OtherHost`, `starting` → stay Ensuring) and every §7.4
  message tested; wasm linear memory with full caches ≤ 64 MiB (5 M-target scripted peer).

#### WP26 — Plugin UI over RPC (`plugin/src/ui/{targets,search,mcp}.rs`, `plugin/src/run/{anything,configs,gutter,launch,tests}.rs`, `plugin/src/editor/projectview.rs`) — M
- **Depends on**: WP25 (consumes the `World` and client APIs; does not edit `world.rs`).
- **Tasks**: §6.6, paged targets view with scope filter and "more…" nodes, Deps tab via `graph.edges`, export from the
  cache file, test BEP via `run.bep_poll` from ticks, search with cancel-previous, MCP mapping + `bazel_rdeps`.
- **Acceptance** (CI): the `IndexQuery` lint extended to UI modules (no `targets.iter()`/unpaged `packages()` outside
  the fallback module); targets view render with a 5 M-target peer ≤ 20 ms plugin side per expansion; search one RPC
  ≤ 300 ms; export served from the cache file within 2 s with a silent peer; MCP tools return identical JSON shapes as
  v2.1.

#### WP27 — Scale generator and benchmarks (`tools/xtask/src/gen_scale.rs`, `scripts/perf-daemon.sh`, `tools/daemon-e2e/src/bench.rs`) — M
- **Depends on**: WP20 (bench client) for the bench driver only; the generator depends on nothing.
- **Tasks**: §12.3 generator incl. `--profile realistic`, `--huge-package`, `--select-ratio`, `--ext-repos`,
  `--emit infos`; bench driver (RPC latency histograms under concurrent T1 + T2, RSS sampling via `ps -o rss=` every
  100 ms, peak via `/usr/bin/time -l|-v`, main-server tax with the R-3 method, disk peak); musl vs glibc allocator
  benchmark; Ref runs per §1.4 with reports in `docs/reports/`.
- **Acceptance** (CI): generator deterministic (same seed → same bytes); its `--emit query-ndjson` matches the field set
  and shape of real `bazel query --output=streamed_jsonproto` on a generated 1 000-target workspace for each of the
  recorded Bazel versions 7.5.0, 8.2.0, 9.3.3 (structural diff); `perf-daemon.sh` prints every §1.4 metric with its kind
  and exits non-zero on a miss.

#### WP27b — Fake Bazel (`tools/fake-bazel/**`) — M
- **Depends on**: WP27 (`--emit` modes).
- **Tasks** (E-16): a native `bazel` executable driven by `FAKE_BAZEL_SCENARIO=<json>`: `query --query_file` streams the
  generator's NDJSON for the requested packages (and `--output=package`); `info` keys; `build … --aspects
  --build_event_json_file` writes the generator's BEP and info files incrementally with configurable pacing; a lock file
  emulating the server lock (blocks, or exit 9 with `--noblock_for_lock`); per-output-base state (main vs `qob`);
  scripted exit codes per invocation and `ERROR: <pkg>/BUILD:` / `no such package` lines; SIGINT → exit 8 after a delay;
  "discarding analysis cache" when flags change between invocations; `shutdown`, `version`.
- **Acceptance** (CI): scenario files for every exit path used by WP22b/23/24b; the v2.1 gd-cli e2e scenarios pass
  against it where they do not need real compilation.

#### WP28 — Distribution (`packaging/**`, `.github/workflows/release-daemon.yml`, `docs/daemon-install.md`) — M
- **Depends on**: WP22.
- **Acceptance**: a tag produces the tarballs + `SHA256SUMS` + attestations; the launcher inside every release is the
  `launcher-v1` asset (sha256 equal, CI-checked; never rebuilt); release builds use `--remap-path-prefix`; on macOS and
  Linux `brew install`, `install.sh` and the two `cargo install` commands each produce a working
  `gleisdreieck-daemon ensure`; the launcher's blake3 is unchanged after `brew upgrade gleisdreieck-daemon`, after a
  second `cargo install` of a newer `daemon-v*` tag, and after `install.sh` of a newer engine; `install.sh --service`
  units start the daemon and the plugin connects with only the `ipc:` grant; if the product owner provides an Apple
  Developer ID: `codesign -v`/`spctl -a` pass for notarized macOS artifacts; `docs/daemon-install.md` starts with the
  install-order rule (§9.5).

#### WP29 — Binary decoders (`crates/gd-bazel-cli/src/query_proto.rs`, `crates/gd-bep/src/proto.rs`) — M (M6)
- **Tasks**: minimal protobuf varint/length-delimited reader (~300 lines, no crate) for `Target`/`Rule`/`Attribute`
  subsets of `build.proto` and the BEP events we use.
- **Acceptance**: (CI) record-identical to the JSON paths on recorded fixtures; (Ref) ≥ 300 MB/s per core; decoding of
  an R1M full T1 ≤ 2 s CPU (v3.2; the v3.1 "R1M T1 in `qob` ≤ 18 s warm" is withdrawn as Bazel-bound, §17.2).

#### WP30 — Windows (`crates/gd-daemon/src/sys/windows.rs`, launcher, plugin grant) — L (M7)
- §3.10. **Gate**: H23, or the per-user secret file. Acceptance: daemon survives `taskkill /T` of the launcher's tree;
  breakaway-denied jobs fall back to non-breakaway start; a spare pipe instance is always listening; pipe DACL denies
  another user; plugin works in daemon mode on Windows 11.

#### WP31 — Integration and runtime (`tools/daemon-e2e/**`, `scripts/e2e-daemon.sh`, checklist §13.3) — M
- **Depends on**: WP22–WP26 (runtime checklist items that only need WP22/WP25 start as soon as those land).
- **Acceptance**: (CI) e2e against real Bazel on `fixtures/ws-multilang` reproduces the v2.1 e2e goldens in daemon mode
  (index, run configs, model files, diagnostics); (Ref) R100k end-to-end sync + search + owners; zero late editor
  results (Settings › Plugins) while a T2 sync runs on R100k; §13.3 checklist executed on the runtime harness.

### 12.2 Order and milestones
```
Day 0-3   WP19 (stubs, spike, artifacts, CI) ─┬─► WP20 ──┬─► WP22 ──┬──────────────┬─► WP23 ──┐
                                               │          │          │              │          ├─► WP31
                                               │          └─► WP25 ──┴─► WP26 ──────┼──────────┤
                                               ├─► WP21 ─────────────────────────────┼─► WP24b ─┘
          WP27 generator ─► WP27b fake-bazel ──┴─► WP22b ───────────────────────────┘   (WP23 also needs WP21, WP22b)
          WP24a-1, WP24a-2, WP24a-3 (independent, start day 0) ──► WP23 (24a-2), WP24b (all three)
Then      WP28 (after WP22), WP29 (M6), WP30 (M7, gated on H23)
```
The graph is acyclic: WP22b (scheduler, runner) is below both WP23 and WP24b; WP24b no longer depends on WP23; the
store API, `LoadGraph` and `gd-index::query` are WP19 stubs, so WP21/WP23/WP25 do not wait for each other's types.
Critical path: WP19 → WP21 → WP23 → WP31 (in parallel: WP27 → WP27b → WP22b → WP23/WP24b).
Gates: **M4** = WP19–WP23, WP22b, WP24a-*, WP25, WP27, WP27b merged with all CI criteria green and the WP21/WP23 Ref
reports at R1M recorded (misses re-baselined by the architect, §1.4); **M5** = + WP24b, WP26, WP31 with CI and R1M Ref;
**M6** = + WP28, WP29 and R5M Ref; **M7** = WP30.

### 12.3 Synthetic benchmark generator (`cargo xtask gen-scale`)
```
cargo xtask gen-scale --out <dir> --targets 1000000 [--profile bare|realistic (default realistic for perf-daemon.sh)]
    [--packages <n> (default targets/20)] [--seed 1] [--deps-avg 8] [--srcs-avg 4] [--label-len 50] [--depth 3..6]
    [--kinds lib:70,bin:10,test:20] [--build-bazel-ratio 0.95] [--macro-ratio 0.2] [--glob-ratio 0.5]
    [--select-ratio 0.1] [--huge-package 100000] [--ext-repos 50 --ext-targets 20000] [--closure-ratio <r>]
    [--manual-ratio 0.02] [--no-ide-ratio 0.01] [--bzl-files 1500 --bzl-depth 3] [--broken-packages 0]
    [--with-sources] [--emit workspace|query-ndjson|bep-json|infos|all]
```
- `--profile realistic` (S-12) = `--with-sources --glob-ratio 0.5 --huge-package 100000 --select-ratio 0.1 --ext-repos
  50 --ext-targets 20000`, deps to earlier packages tuned to a measured closure ratio, 50 B labels. It is the profile of
  every Ref number; `bare` (no sources, no globs) is only for store-only CI runs.
- **workspace**: `MODULE.bazel`, `.bazelversion` (8.2.0), `tools/defs.bzl` with Starlark rules `lib`/`bin`/`my_test`
  having attributes `srcs`, `deps`, `runtime_deps`, `data`, `main_class`, `test_class`, `main`, `importpath`, `outs` (so
  `INDEX_ATTRS` yields realistic records), macros that create 2–5 targets (`generator_function`), one macro package with
  `--huge-package` targets, `select()` on a config setting, local external repositories, the `ide` aspect of
  `docs/research/artifacts/scale-gen.py` (one JSON per target, propagates along `deps`/`runtime_deps`) for T2/T3
  benchmarks; package paths with realistic fan-out (`a/b/c/…` depth 3–6) and label lengths ≈ 50 B; deps within the
  package, to earlier packages, and long chains; a `.bzl` load DAG (depth `--bzl-depth`); 5 % plain `BUILD` files (the
  subinclude quirk); optional broken packages; source files with `--with-sources` (needed for globs and T2).
- **query-ndjson**: the exact `streamed_jsonproto` shape Bazel emits for that workspace with `INDEX_ATTRS` and our flags,
  generated without Bazel (store benchmarks for R5M without a 5 M Bazel load; `fake-bazel` input).
- **bep-json**: a BEP JSON stream of an aspect build over the workspace, including the single-line `pattern` event
  (55 MB at 1 M), `namedSetOfFiles`/`targetCompleted` per target (BEP tail and S8 benchmarks). **infos** (E-32): the
  aspect output files (one JSON per target) the info pool reads.
- Deterministic (`gd_core::testutil` rng), streaming output (generator memory ≤ 64 MiB at 5 M). Wall time on the
  reference machine (v3.2, §17.2; bound FS): `--emit query-ndjson` alone ≤ 60 s at R1M and ≤ 3 min at R5M; the R1M
  realistic workspace (`--emit workspace,query-ndjson`) ≤ 4 min, because APFS creates ≈ 22 000 files/s at best and the
  workspace has 3.83 M files. Measured cost on disk (WP27): 3.83 M files / 1.82–1.86 GB at R1M (464 MB of BUILD/`.bzl`
  content + 1.32 GB NDJSON; the v3.1 estimate was ≈ 6 GB); R5M ≈ 20 M files, not generated for the gate. Hence Ref
  only; CI uses ≤ R100k or `bare`/NDJSON.

### 12.4 Consolidated acceptance numbers
§1.4 is normative (re-baselined in v3.2, §17; the `perf-daemon.sh` row table follows it); each number is owned as follows: store numbers WP21; daemon request
overhead, start/ensure WP22; scheduling and preemption WP22b; T0, T1 full/incremental, main-server tax WP23;
T2/T3/heap WP24b; plugin latency, IPC discipline and memory WP25/WP26; Ref enforcement and reports WP27.

---

## 13. Testing strategy (delta to v2.1 §6)

### 13.1 Native
- gd-proto: goldens per version, compatibility harness (§4.11), split-frame property tests, fuzzing of the decoder
  (deterministic rng, 10⁶ cases in `perf_`).
- gd-store: oracle against `TargetIndex` (ordered results via the shared rank), failpoints incl. base/overlay races,
  perf on generated NDJSON.
- gd-daemon: lifecycle tests with real processes in temp HOMEs (`HOME` overridden per test, injected host ids), host-kill
  emulation through the real launcher/`ensure` path, scheduler tests with a fake clock against **`fake-bazel`**
  (WP27b), engine-thread replays of the recorded FakeIo transcripts (`fixtures/recorded/**`).
- Two acceptance kinds (§1.4, E-17): CI on hosted runners (3×, ≤ R100k, fake Bazel) and Ref on the reference machine
  (1×, real Bazel, reports in `docs/reports/`).

### 13.2 Plugin
MockHost + `Transport` seam + `gd_proto::testkit::ScriptedPeer`. The SDK's mock IPC is an echo buffer and does not
expand `~/` (vendor `mock.rs:1448-1490`), so it cannot stand in for a daemon (H22). The MockHost wrapper records the
IPC wait of every entry point and asserts §6.0.

### 13.3 Runtime checklist (added to v2.1 §6.6; runs on the existing runtime harness, `docs/runtime-harness.md`)
Items 1–4 and 9–10 are first exercised by the WP19 spike (E-19); the full list by WP31.
1. Install-time approval shows `ipc:` and `process:gleisdreieck-daemon` on the high-risk page.
2. `ensure` started with `process.start` from the root's tick: daemon detaches; no plugin call blocks; the daemon
   survives the host killing the launcher's group.
3. Close the window → daemon keeps running; reopen → reconnect on the first tick, no re-index (U-30).
4. Leave the IDE idle > 5 min (plugin reclaimed) → next action reconnects and resumes the session (resume token from
   storage).
5. Upgrade the engine while a sync runs → `upgrade_pending`, re-exec at idle with the same pid, clients reconnect.
6. Replace the launcher binary → host denies start; the plugin shows the `PinChanged` text.
7. Install the plugin first, the daemon afterwards → `Unpinned` text; re-selecting the grant fixes it (F-M5, E-10).
8. Remote project over SSH: daemon starts on the server, socket under the server user's home (or
   `$XDG_RUNTIME_DIR` on a network home).
9. Editor latency on R1M: completion/diagnostics/gutters show **zero** late editor results **attributable to the
   plugin or the daemon** in Settings › Plugins, also while a T2 sync runs (F-B2). A result is *late* when its provider
   round trip reaches the host's soft deadline (50 ms, `edit_soft`). The host then drops the result and lists a
   "slow call". A late result is *attributable* when the plugin's time plus the daemon's time reaches that deadline:
   - plugin time: from the host's `prof` lines (10 s windows that overlap the round trip). It is the sum of the largest
     call of each plugin call the request can run, plus one tick (`handle_events`) it may queue behind;
   - daemon time: the largest editor-class handler time (dispatch → written) in the daemon `latency` windows that
     overlap the round trip.

   Both are upper bounds. A late call that no profile window or no daemon window covers counts as attributable. Every
   other late result is a **host-side stall**. The checklist reports each one with its round trip and its plugin and
   daemon shares, and the item does not fail on it. Document commands (`doc_edit`) are reported and never counted.
   **Known host limitation** (gate G4-1, rounds 4–5): on R1M during a T2 sync, about 1 call in 950 took 63–80 ms in
   the host. The plugin spent ≤ 22 ms of that time (its largest call in the whole run) and the daemon ≤ 3 ms. The
   rest was the host's own work: its `doc_edit` or LSP path and the scheduling of provider calls. Neither the plugin
   nor the daemon can reduce it. The fix belongs to the host (§17.6 follow-up 8).
10. `kill -STOP` the daemon while typing in a BUILD file for 30 s: no plugin trap, no Failed state; providers answer
    *unknown*; `kill -CONT` → normal service (F-M3).

---

## 14. Upstream requests (new; to be filed as H18–H26 in `docs/UPSTREAM.md` by WP19)

| Id | Change | Why (evidence) | Unblocks |
|---|---|---|---|
| H18 | An `ipc-readable` event (or `events.watch-ipc(connection)`) that activates the plugin when a connection has data | No IPC event exists; the plugin must poll with timers ≥ 250 ms (verify-daemon-host §3) | push latency, idle reclaim while waiting |
| H19 | Give IPC `read`, **`write`** and `connect` the same unwind grace as process/net (`io_timeout = remaining − 250 ms`), a `timeout-ms` parameter on `write`, and return a timeout instead of trapping | An IPC op that reaches the deadline traps the instance (crash counter) (`wit_host.rs:3399-3409` vs `2041-2047`); `write` has no timeout at all (`io.wit:251`, F-M3) | robustness against a stalled daemon; would let §4.6 credits be relaxed |
| H20 | Re-confirm a changed pinned `process:` program **in place** (prompt) or pin by publisher signature/directory, instead of `denied` until the grant is cleared in Settings | Every upgrade of a pinned binary breaks starts (`ledger.rs:380-397`) | daemon upgrades without the launcher split |
| H21 | Plugin **services**: `[[contributes.services]]` — a declared long-lived helper the host starts on demand, keeps across windows and idle reclaim, restarts with backoff, stops on IDE exit or idle, with a host-chosen IPC endpoint; job objects on Windows | Today a helper must detach itself (`setsid`, stdio redirection, waiting launcher) to survive group kills (verify-daemon-host §2.2–2.3); Windows is untested | replaces `ensure` detaching; Windows; overlaps H6/H8/H17 |
| H22 | SDK MockHost: scriptable IPC peers (register a handler per socket name), `~/` expansion in grant matching | The mock IPC is an echo buffer (`vendor/openidea-plugin/src/mock.rs:1448-1490`) | plugin tests without a test-only transport seam |
| H23 | `connection.peer()` → `{uid or SID, pid}` | Windows pipe names are machine-global; the plugin cannot verify who serves a pipe (verify-daemon-host §1.7) | secure Windows transport |
| H24 | `host::call_deadline_ms()` (remaining budget of the current call, **including the soft deadline and time already spent queued**) | The plugin cannot see the 50 ms soft deadline, which starts at submission (`actor.rs:164`), so v3.1 uses fixed budgets (§6.0, F-M2) | exact IPC timeouts |
| H25 | Re-resolve **unpinned** `process:` grants when the program appears on PATH (as remote projects already do, `remote.rs:116-131`), or return a distinct `not-pinned` error kind | The common install order "plugin first, daemon later" leaves a grant without a pin that only re-selection in Settings fixes (`api.rs:1532-1540`, F-M5, E-10) | onboarding without manual re-selection |
| H26 | `editor.refresh-line-markers(path)` (or emit `documentIndexesChanged` for a plugin) | Line markers are re-requested only on edit/save/tab switch (`lineMarkerGutter.ts:180-235`); an async-filled gutter stays empty (F-m7, U-40 false) | gutters after a cache miss |

Effect on existing requests: in daemon mode **H7** (runtime `fs.read` grants) and **H11** (ranged reads) are no longer
needed (the daemon reads the output base and large BEPs natively); **H6/H17** matter only for the fallback; **H8**
(#8407) would make daemon installation automatic (§9.6).

---

## 15. Unverified assumptions (continues v2.1 Appendix B)

| Id | Assumption | Verify by | Fallback if false |
|---|---|---|---|
| U-30 | A detached daemon survives window close and idle reclaim in the real IDE. **Confirmed by code** (every host kill targets `-pgid` of the launcher: `ide-core/src/process.rs:162-174, 305-315`, `api.rs:694-706, 1074, 1270`); runtime confirmation pending | WP19 spike, §13.3 items 2–4 | start the daemon outside the IDE (`install.sh --service`) |
| U-31 | `File::try_lock` (flock) works on the user's home filesystem (NFS homes) | WP22 test on NFS if available | correctness no longer depends on it: local run/state dirs on non-local homes and host-id checks (§3.4) |
| U-32 | `--noblock_for_lock` and a second `--output_base` behave as described on 7.5/8.2/9.3. **Confirmed** on 8.2.0 (scale review R-4…R-6) and on 7.5.0 and 9.3.3 (WP22b verification: exit 9 with the holder's pid, server pid unchanged, `qob` queries) | — | `queryServer = main` only |
| U-33 | Real repositories are 2–5× the synthetic costs. **Open** (v3.2): not run yet. §1.4 was re-baselined on the synthetic realistic profile, which gates (§16.6-3) | measure on a large OSS monorepo (`bazelbuild/bazel` at an 8.x tag, §16.6-3) before the release, informative | only **Bazel** guard rows and the tooltip figure change; **ours** rows never (§17.5) |
| U-34 | Query output with `--order_output=no` is grouped per package. **True** for 8.2.0 `streamed_proto` at R1M (WP23: no package in two groups); split detection stays | — | external sort already copes; only the lazy coalescer's streaming commit would wait for shard end |
| U-35 | ~~A host `read` returns at most one socket-buffer worth of bytes~~ **Confirmed** (≤ 8 KiB per read with macOS defaults; one read with `SO_SNDBUF` = 1 MiB; feasibility probe) | — | — (daemon sets `SO_SNDBUF`; decoder handles any split) |
| U-36 | `EditorFocused` arrives early enough for prefetch before the first gutter/provider call | WP19 spike / WP31 | the provider's single blocking RPC (§6.4) |
| U-37 | ~~`process.run-command` of the launcher is allowed from the window-bound tick~~ **Confirmed**: `process.*` checks only the capability (no window, interactive or trust gate; `wit_host.rs:2316-2338`); v3.1 uses `process.start` anyway | — | — |
| U-38 | ~~The plugin's project-root string equals the string `ensure` hashes~~ **Closed by design**: `ensure` hashes the raw `--project` argument (§3.2) | — | — |
| U-39 | Generated BUILD/.bzl edits by gazelle during sync are coalesced correctly by the 2 s debounce | WP23 | ignore BUILD changes during an S3–S9 window (v2.1 rule) |
| U-40 | ~~The host re-requests gutter actions after an async fill~~ **False** (`lineMarkerGutter.ts:180-235`, `navigation.rs:196-208`): handled by a synchronous `file.owners` (§6.4); upstream H26 | — | — |
| U-41 | The first `qob` start on a real bzlmod monorepo finishes in ≤ 5 min, and re-running repository rules there is acceptable | WP23 on a real repo | `queryServer = main` with the tax documented, or a shared `--repository_cache`/vendor dir recommendation |
| U-42 | A SIGINT-interrupted aspect build keeps completed Skyframe analysis, so a requeued T2 shard is cheap. **Unverified** (v3.2, §17.5): R100k shards run 3.4–3.7 s, under the 5 s preemption, so preemption never fired; a forced interrupt + resume was confounded by re-cutting the scope (a deviation, fixed by the v3.2 WP24b criterion). Impact bounded: adaptive sizing aims at 5 s shards, so a preemption costs at most about one shard | WP24b on a workspace with ≥ 10 s shards (INFO) | raise the P0 wait before interrupting T2 to 15 s and shrink shards, if a requeued shard costs more than a fresh one |
| U-43 | `git status -- <pathspec>` limits the index refresh to matching entries (≤ 3 s on a 1 M-file checkout). **False** (WP23, confirmed by its verifier): 10.4–15 s on 3.83 M files, 8.3 s with the builtin fsmonitor (magic pathspecs bypass the untracked cache) | — | **applied** (v3.2, §5.5.1): `git diff` for HEAD moves; `git status` without pathspecs only with `core.fsmonitor = true`; otherwise stat sweep + background T0 re-walk; 0.16–0.54 s measured |
| U-44 | Main-server per-command overhead with a fully loaded **real** repo (globs) — decides the `qob` threshold. **Measured on the synthetic realistic profile** (v3.2): +2.25–2.58 s at R1M, +119 ms at R100k, +0.66–1.0 s on bare 1 M (+0.09–0.13 s with `--watchfs`); real repo open with U-33 | WP19 spike method, WP23/WP31 on a real repo | §17.4: product-owner choice of the default lane |
| U-45 | Single-package query latency after one BUILD edit at R1M (Bazel re-checks the tree; 1.6 s measured only for `//...` at 100 k). **Measured** (v3.2): edit → `IndexChanged` 0.19–0.31 s in `qob`, 2.51–2.60 s on `main` (R1M-realistic); bare 1 M on main 0.86–0.90 s, 0.16–0.18 s with `--watchfs` | `--watchfs` on R1M-realistic (WP27, INFO) | applied: ≤ 1 s kept for `qob`, `main` gated as a guard (≤ 3.5 s) |
| U-46 | Homebrew links a formula's `bin/gleisdreieckd` next to another formula's launcher link and keeps the launcher's bytes untouched across upgrades (no relocation/re-signing) | WP28 | add lookup rule `D/../opt/gleisdreieck-daemon/libexec/gleisdreieck/gleisdreieckd` (Homebrew's stable `opt/` link) and install the engine in `libexec` |


---

## 16. Review resolution (v3.0 → v3.1)

Three reviews of v3.0 were resolved here: [`review-v3-feasibility.md`](review-v3-feasibility.md) (F-*: 2 blockers, 8
majors, 11 minors), [`review-v3-scale.md`](review-v3-scale.md) (S-*: 2 blockers, 11 majors, 9 minors) and
[`review-v3-engineering.md`](review-v3-engineering.md) (E-*: 3 blockers, 21 majors, 13 minors). Verdicts: **A** =
accepted as proposed, **A′** = accepted with a different or narrower fix (reason given), **D** = deferred with a
trigger, **R** = rejected (reason given). The v3.0 text is kept outside the repository at
`/tmp/DESIGN-v3-daemon.v3.0.md` only for diffing; git history is authoritative.

### 16.1 Verification of disputed points (against source)

| Claim | Checked | Result |
|---|---|---|
| std runs `setpgid` before `pre_exec` closures (F-B1, E-1) | `~/.rustup/…/library/std/src/sys/process/unix/unix.rs:346-351` (`setpgid`) vs `:388` (closures); probe `/tmp/gd-review-probe/setsid` | **Confirmed.** `process_group(0)` + `setsid` = EPERM. |
| Soft deadline starts at submission; one call queue (F-B2, F-M2, E-8) | `_ref/openidea/crates/ide-plugin/src/actor.rs:158-170` (`give_up = now + wait`, job skipped after it); `providers.rs:454-466` (`submit(Some(soft))`, closure gets `hard`) | **Confirmed.** |
| IPC `write` has no own timeout, gets `remaining()`; cancelled writes are dropped mid-way (F-M3) | `wit_host.rs:3399-3404`; `plugins/ipc.rs:81-97` (`select!` over `write_all`) | **Confirmed.** |
| `read` returns empty on timeout and on EOF (F-m2, E-7) | `plugins/ipc.rs:98-121` (`read` count 0 → empty; `sleep(timeout)` → empty) | **Confirmed.** |
| Unpinned `process:` grant fails forever with a `Failed` text (F-M5, E-10) | `plugins/api.rs:1525-1541` | **Confirmed** (text quoted in §6.2). |
| Pin keeps the file name as found, parent canonicalised (F-M6, E-2) | `ide-extension/src/ledger.rs:475-491` (`canonical_dir`) | **Confirmed**; lookup now uses the invoked path. |
| Host keeps its own daemon lock next to the socket (F-M7) | `ide-host/src/daemon.rs:70-80`; host daemon uses only `setsid` (`:185-193`) | **Confirmed.** |
| `ipc:$XDG_RUNTIME_DIR/…` grants exist (F-M8) | `ide-extension/src/capability.rs:240-266` | **Confirmed.** |
| `process.start` + `child.wait(timeout)` exist (F-M4) | `_ref/openidea/wit/io.wit:202-230` | **Confirmed.** |
| Search: limit 1–200, 2 s including queueing (F-m6) | `plugins/search.rs:76-95, 130-136` | **Confirmed.** |
| T2 builds jars, so shards take minutes (S-2) | `crates/gd-bazel-cli/tests/golden/argv.txt:4` (`--output_groups=intellij-info`), `crates/gd-engine/src/api.rs:41` (`build_on_sync: false`) | **Disputed in part**: by default T2 builds only `intellij-info`; jars only with `buildOnSync`. The closure argument stands, so the fix is adopted. |
| Scale measurements R-1…R-10 | artifacts in `/tmp/gd-review-scale/` (`nb.err`: "Another command (pid=…) is running. Exiting immediately."; `huge.out`: 79 455 523 bytes) | Corroborated; treated as measured on synthetic data (hence §1.4 stays provisional). |
| gd-engine `Job`/`JobCx`/`Step`/`BazelRun` are crate-private (E-4) | `crates/gd-engine/src/engine/job.rs:21, 53, 147, 183` | **Confirmed.** |
| `TargetIndex::search` ranking differs from v3.0 §5.6.6 (E-20) | `crates/gd-index/src/lib.rs:500-540` | **Confirmed.** |
| Release profile `opt-level = "s"`, `panic = "abort"` (E-29) | root `Cargo.toml:50-55` | **Confirmed.** |
| No `.github/` (E-17); `/tmp`-only inputs (E-18) | `ls` | **Confirmed** (`probe.py`, `gen.py` exist only under `/tmp`). |
| "39 call sites" (E-37) | `grep -rn 'engine\.\|run::index' plugin/src` → 70 lines today | Count is stale; replaced by a lint. |

### 16.2 Feasibility review (F-*)

| Id | Issue | Verdict | Resolution |
|---|---|---|---|
| F-B1 | `process_group(0)` + `setsid` → EPERM, daemon never starts | A | §3.3 step 4: `setsid` only, fatal on failure; fd hygiene; WP22 test through the real path asserts `getsid`/`getpgid`. |
| F-B2 | Blocking IPC (long polls, `ensure`, search pages, commands, ticks) starves editor providers | A | D25 + §6.0: ≤ 10 ms IPC wait outside commands/popups, no long polls (`wait_ms = 0`, daemon-enforced), no `begin_task` across waits, `ensure` via `process.start`, search one RPC ≤ 300 ms, commands ≤ 1 s; WP25/WP31 acceptance. |
| F-M2 | Read-timeout rule cannot see the soft deadline; wall clock | A | §4.5/§6.0: fixed 8 ms editor budget, server `d` = 5 ms, `Instant`; per-entry budget table; H24 reworded. |
| F-M3 | IPC `write` can trap; cancelled writes desync the stream | A | §4.6 credit-based flow control (`Ack` frames, ≤ 4 KiB unacked, method-level chunking, `build.stage`); any write error → reconnect, cancelled read keeps; H19 extended to `write`/`connect`; checklist item 10. |
| F-M4 | `ensure` waits exceed the budget; timeout misread as fallback | A | §3.3: `process.start` + polling, `--deadline-ms` ≤ 3 s, `starting` code; §7.2 maps only hard errors to fallback. |
| F-M5 | Grant made before install has no pin; [Retry] never fixes it | A | `FallbackReason::Unpinned` + §7.4 text + [Open permissions]; §9.5 install-order rule; upstream H25; checklist item 7. |
| F-M6 | Homebrew engine not found; `cargo install --git` re-pins | A′ | §3.1 lookup by invoked path (engine formula installs `bin/gleisdreieckd`, rule 1); `opt/` rule kept as U-46 fallback; §9.1 two tagged cargo commands; releases re-attach `launcher-v1`; WP28 blake3 checks. |
| F-M7 | Lock in env-dependent state dir → two daemons | A | §3.2/§3.4: `run/<w12>.lock`, state dir recorded in the lock, `already_running`. |
| F-M8 | Shared NFS homes: cross-host socket deletion, shared index | A | §3.2: `statfs` → `$XDG_RUNTIME_DIR` run dir (second grant) + `/var/tmp` state on Linux; host id in lock/`daemon.json`; never unlink another host's socket; `OtherHost`. |
| F-M9 | Index stale for changes made with no session attached | A | §5.5.1 reconciliation on first `root.open` after no session, on `vcs-changed`, on bursts > 2 000, and every 10 min idle. |
| F-m1 | No reconnect path after instance rebuild | A′ | `activate()` re-arms tick; pipelined `hello{resume}` + `root.open` from a provider (8 ms); resume token in host storage. The "ensure once per session" marker is removed instead of persisted: the daemon detects engine upgrades itself (§3.6). |
| F-m2 | Dead connection not detectable via EOF | A | §6.0 rule 5 (merged with E-7). |
| F-m3 | Temp bind name exceeds path limit | A | `run/<w12>.t`; limit 96 bytes on the longest bound name; `max_home_len()` = 54. |
| F-m4 | User-started daemon unreachable for sub-roots/non-canonical roots | A | §3.2: `serve --alias`, aliases for X and `realpath(X)`, persisted `aliases.json`; plugin also tries the workspace-ancestor hash; `ensure` hashes the raw `--project` (U-38 closed). |
| F-m5 | Consent mirror bypasses the host's `process:bazel` pin | A′ | §8.3: path + blake3 recorded per root, `RootState.bazel`, status warning on change; absolute paths only from `daemon.toml` (not from `WireSettings`, per E-11). |
| F-m6 | Search/export/MCP class numbers contradict host budgets | A | §4.5: Search one RPC ≤ 300 ms, limit ≤ 200; Export cache file + ≤ 500 ms; MCP ≤ 1 s, `bazel_query` ≤ 3 s as a polled job. |
| F-m7 | U-40 false: async gutter not re-requested | A | §6.4 synchronous `file.owners` within the 8 ms RPC, prefetch on focus; U-40 marked false; upstream H26. |
| F-m8 | logind, TCC, Gatekeeper | A | §3.5 linger docs; §5.4.1 EPERM status; §8.8 signing/notarization or `install.sh`/`xattr` (PO decision §16.5). |
| F-m9 | Windows breakaway failure, `ERROR_PIPE_BUSY` | A | §3.10: retry without breakaway; spare listening instance. |
| F-m10 | U-35/U-37 confirmed, U-30 code-confirmed, U-40 false | A | §15 updated; `SO_SNDBUF` ≥ 1 MiB; `max_bytes` = bytes still needed. |
| F-m11 | No id in header; editor pumps decode big frames | A | §4.1 16-byte header with id; `FrameDecoder::take_id` + stash; editor-class replies first; flags bit 1. (Unsolicited replies are bounded by the existing class `MAX_REPLY`; prefetch replies ≤ 128 KiB are collected on ticks only.) |

### 16.3 Scale review (S-*)

| Id | Issue | Verdict | Resolution |
|---|---|---|---|
| S-1 | Full T1 on the main server taxes every user command; OOM at 5 M; halving useless | A | D26, §5.3.6: `auto` = `qob` before the first full T1 above 10 000 packages / 200 k targets; `qob` with `--notrack_incremental_state --nokeep_state_after_build`, `-Xmx` cap, `nice`, query/info only; never those flags on main (unit test); exit 33 → `qob` shutdown + retry once; heap probe after every `qob` shard; §1.4 T1 budgets restated for `qob` (+14 %) and a ≤ 50 ms main-server tax budget; U-41. |
| S-2 | T2 cost follows the closure; shards not preemptible | A′ | §5.4.3 closure estimate (`closure_size`) drives the guard; dependency-first order; adaptive shard size; T2 preemptible after a 5 s P0 wait (U-42); aspect index sized by closure; budget replaced by "20 k scope in R1M-realistic, per closure target". The "T2 compiles jars" premise holds only with `buildOnSync` (§16.1). |
| S-3 | P1 blocks behind user builds; P1 cannot preempt P2; ≤ 1 s unrealistic | A | §5.3.2–5.3.3: `--noblock_for_lock` for P1/P2, exit 9 → `qob` or park; P1 preempts P2 T1 after 500 ms; 250 ms P2 gap; §1.4 qualified, R5M ≤ 2 s; U-45. |
| S-4 | Automatic `bazel shutdown`; config `sync_flags` discard the analysis cache | A | `allowBazelShutdown = never|ask|always`, default `ask`, automatic only for `qob`; `flags::analysis_neutral` allowlist disables automatic T3; stderr scan + `Notify`. |
| S-5 | Overlay vs base race, resume deletes runs, duplicate records | A | `query_seq` in `PkgRow`/deltas; commit rule keeps newer overlay records; no compaction while a `BaseBuilder` is open; runs in `build-<g>/` referenced by `jobs/t1.json`; `(shard, attempt)` tags; WP21 failpoint test. |
| S-6 | Huge packages blow delta/overlay/compaction | A′ | `PackageDelta::Patch` above 5 000 targets; thresholds in changed targets, hard cap 64/128 MiB, ≤ 1 compaction / 10 min; 10 s debounce + `STALE`; generator `--huge-package`; WP23 acceptance. Base partitioning **D** (trigger: R5M compaction > 60 s or > 1 compaction/hour in the realistic profile). |
| S-7 | Full re-index triggers too coarse | A′ | 20 % threshold; `.bazelrc` diff of loading-relevant options; lockfile per-repo diff; root `MODULE.bazel` stays `Full`. `Full` = mark all `STALE` + immediate priority re-query + background base rebuild (rather than re-querying everything through the overlay, which costs the same as a rebuild plus overlay overhead). The "dirty in an editor" rule became an on-disk 10 s debounce for wide `.bzl` closures. |
| S-8 | No source-file events; startup `git status` does not scale | A | Source-file create/delete subscription by `src_exts`; periodic idle reconciliation; fsmonitor allowed when builtin; pathspecs (U-43). |
| S-9 | Global generation churn empties caches and restarts cursors | A | Per-package cache validity; `aspect_gen` separate from `g`; cursors pin snapshots (≤ 8, 60 s); WP25 hit-rate test. |
| S-10 | Worktrees multiply daemons, indexes, T1s | A′ | `daemons.json` registry + LRU idle exit at > 3 daemons (M4); seeding from a sibling worktree's index via `--git-common-dir` (M5, not M4, to keep the critical path). |
| S-11 | BEP/query readers drop long lines silently | A | `BepTail` skip list + 64 MiB native limit + `TooLarge` → `Partial`; T1 reader 64 MiB → `PKG_FAILED(too_large)`; WP24a-3 tests. |
| S-12 | Benchmarks cannot see real cost drivers | A | `--profile realistic` default for Ref numbers; main-server tax metric; §1.4 marked provisional until U-33/U-44 are measured, re-baselined before the M4 gate. |
| S-13 | Edge resolution at 5 M underspecified; ext rdeps impossible | A | Sort-merge join partitioned by `hash(dst_pkg)`; `rdeps` offsets `N + N_ext + 1`; edge rows in §5.8; WP21 peak asserted with an old snapshot. |
| S-14 | T0 package list ≠ Bazel's; halving cascades | A | Authoritative `//... --output=package` list first; attributable errors → `PKG_FAILED` without halving; `.bazelbsp` in the T0 skip list (merged with E-33). |
| S-15 | 2-bit edge kind cannot hold 5 kinds | A | 3 bits, format bump (merged with E-21). |
| S-16 | O(N) run-config cache and `labels_in_scope` | A | Top-k (≤ 1 200) run configs; `scope_iter` iterator. |
| S-17 | No disk budget | A | BEP deletion per shard; aspect segment compaction; `disk_budget_gb` (default 10) + `IndexStats.disk_bytes` + 80 % warning; on-disk peak row in §1.4. |
| S-18 | CPU contention vs editor p99 | A | Background QoS/`setpriority`; `qob` under `nice`; p99 measured while T1 + T2 run. |
| S-19 | Short queries and per-keystroke search | A | Cancel-previous rule; newest-pending-only per session; 1–2-byte modes; persistent search pool; 1–12-byte bench mix. |
| S-20 | `graph.edges` depth 3 on hubs | A | 100 000-visit cap, `truncated`, frontier in the pinned cursor. |
| S-21 | Lazy external repo indexing may trigger huge fetches | A | Implicit only for fetched repos (marker check); explicit `index.repo` otherwise; segments keyed by lockfile spec hash. |
| S-22 | Generated-file labels resolve as `Missing` | A′ | `outs,out` in `INDEX_ATTRS` (`Resolution::Output`); `Missing` only when not a target, output, existing file, or a target-name-prefixed implicit output; otherwise `Unknown`. (Making every unknown name `Unknown` would remove true diagnostics too.) |

### 16.4 Engineering review (E-*)

| Id | Issue | Verdict | Resolution |
|---|---|---|---|
| E-1 | `setsid` EPERM; leaked host fds | A | Same as F-B1, plus explicit fd closing (`close_range` / loop with `_SC_OPEN_MAX` computed before fork) and the lock fd at 3. |
| E-2 | Homebrew layout not found | A′ | Fixed via the invoked-path rule and `bin/gleisdreieckd` (F-M6) instead of a `lib/gleisdreieck/` path; `opt/` rule as U-46 fallback. |
| E-3 | WP cycles, double ownership, unowned files | A | WP19 integrator owns stubs and shared files; WP22b Bazel lanes below WP23/WP24b; WP24b no longer depends on WP23; `world.rs` → WP25 only; §12.2 graph acyclic. |
| E-4 | gd-engine reuse understated; one queue vs two lanes; WP24a too big | A′ | D28: `Job` stays private; daemon-native T1/T2/T3 over pure crates; engine only for user builds via `DaemonHostIo` admission; `SyncBackend` dropped (not deferred, §11.2); two lanes in WP22b; WP24a split into 24a-1/2/3; `IFACE-CHANGES.md` entries. |
| E-5 | Lock in env-dependent dir; `serve` can hijack the socket | A | Same as F-M7, plus `serve` connects + `hello` before binding. |
| E-6 | Temp socket name overflow; limit above host guidance | A | Same as F-m3; computed limit in the §7.4 text. |
| E-7 | EOF indistinguishable from timeout | A | §6.0 rule 5; WP25 silent/closed/slow peer tests. |
| E-8 | Long polls inside tasks block providers | A | Same as F-B2; daemon rejects `wait_ms > 0` from `ClientKind::Plugin`. |
| E-9 | No forward-compatibility rules; borrowed wire types; early 1.0 freeze; no skew policy | A | D27, §4.11: serde rules + lint, `Unknown` variants, per-item events, wire types owned by gd-proto, frozen bootstrap subset, proto 0.x until first release, N/N−1 skew, historical goldens CI; `iface-v3` freezes shape only. |
| E-10 | Plugin-first install leaves an unpinned grant | A | Same as F-M5; `install.sh --service` as a first-class no-`process:` path; checklist item 7. |
| E-11 | Consent mirror is not a boundary; unapproved Bazel; `bazel.command` is code execution | A | §8.1 rewritten honestly; Bazel path + blake3 reported and change-warned; non-PATH programs only from `daemon.toml`; path-taking flags filtered as defence in depth; `interactive` requirement dropped. |
| E-12 | `$GLEISDREIECK_ENGINE` and semver scan bypass the pin | A′ | Env var only in debug builds; semver scan removed; engine next to the launcher. The `engines/proto<N>/` coexistence idea is **R**: the N/N−1 skew policy makes parallel engines unnecessary. |
| E-13 | `cargo install --git` re-installs the launcher; rebuilt launcher not byte-identical | A | Two tagged cargo commands; releases re-attach the `launcher-v1` asset; `--remap-path-prefix`; WP28 sha256/blake3 checks. |
| E-14 | macOS unsigned binaries; musl allocator; Windows packaging | A | Signing/notarization if an Apple account exists (PO decision), else `install.sh`/brew + `xattr` docs; WP27 musl vs glibc benchmark decides the Linux triple; Windows packaging TBD with WP30. |
| E-15 | Ownership hashes split between plugin and daemon | A | `RootOpen.written` merge + `ModelWritten{path, hash}`; WP24b test in both directions. |
| E-16 | No fake Bazel | A | WP27b `tools/fake-bazel`; WP22b/23/24b CI acceptance against it. |
| E-17 | Acceptance numbers have no machine/CI | A | CI vs Ref kinds on every criterion; Ref reports in `docs/reports/`; generator disk/inode cost stated; reference machine and CI hosting are PO decisions. |
| E-18 | Inputs only in `/tmp` | A | WP19 copies them to `docs/research/artifacts/` and the design cites repo paths (not done in this revision: no tree changes outside this document). |
| E-19 | Runtime checks deferred to the end | A | WP19 day-1 spike on the existing runtime harness (U-30, U-35–U-38, H19, U-44, U-45). |
| E-20 | Oracle test cannot pass with different rankings | A′ | One shared `rank` = today's `TargetIndex` order (fallback goldens unchanged); oracle compares ordered top-50. v3.0's word-boundary/boost ranking is deferred to a later change applied to both modes. |
| E-21 | 2-bit edge kind; overlay ids could reach CSR | A | 3 bits, `NodeRef` enum never stored in segments, format round-trip test. |
| E-22 | ≤ 1 s incremental unmeasured and blocked by scheduling | A | P1 preempts P2 T1; T2 interruptible; budget qualified; U-45 measured in the WP19 spike; `--watchfs` evaluated. |
| E-23 | `ensure` exceeds 4 s; unlocked gap; synchronous upgrade | A | `--deadline-ms`, `starting`; locked fd passed to the server; upgrade by daemon self re-exec through the launcher at idle. |
| E-24 | Shared network homes | A | Same as F-M8 (`other_host`, `OtherHost`, host id + boot id). |
| E-25 | Aliases vanish on exit | A | Persisted `aliases.json`, recreated at start, left in place on exit; `serve --alias`. |
| E-26 | Last-update-wins settings cause re-index thrash | A | §3.8 workspace-level vs per-root settings; first session or `daemon.toml` wins for index-affecting keys, `Notify` to the later session. |
| E-27 | Memory-cap arithmetic inconsistent | A | Global byte budgets (rx + tx ≤ 64 MiB, outboxes ≤ 32 MiB) with largest-first eviction; §5.8 rows corrected; WP22 test. |
| E-28 | One `CLASS`/`MAX_REPLY` per method vs dual-class methods | A | Methods split: `target.brief`/`target.info`, `label.complete`/`label.complete_ui`, `target.search`/`target.search_quick`. |
| E-29 | Release profile is size-optimised and aborting | A | `[profile.daemon]` (`opt-level = 3`, `panic = "unwind"`) + `catch_unwind` around handlers and jobs. |
| E-30 | Orphan detection by `comm` unreliable | A | (pid, pgid, process start time) exact match; pgid leader check. |
| E-31 | git hardening flags | A′ | `--no-ext-diff --no-textconv`, `GIT_TERMINAL_PROMPT=0`, non-zero exit → stat sweep. `core.untrackedCache=false` is **R**: it is a performance cache, not an execution vector, and disabling it slows `status` on huge trees (S-8). |
| E-32 | Generator lacks info files; one Bazel version | A | `--emit infos`; shape diff against 7.5.0, 8.2.0, 9.3.3. |
| E-33 | T0 ignores `--deleted_packages` and nested repos | A | §5.4.1 (merged with S-14). |
| E-34 | Environment frozen at daemon start | A′ | `env_path`/`env_hash` in `hello`/`status`, `daemon-restart` offered, `daemon.toml [env]`. Automatic comparison with the IDE's environment is not possible (the plugin cannot read environment variables). |
| E-35 | Windows pipe server not authenticated | A | WP30 gated on H23 or a per-user secret file. |
| E-36 | Guessable resume ids | A | 128-bit `resume_token`, kept by the plugin in host storage. |
| E-37 | "39 call sites" stale and unenforced | A | Count removed; lint in WP25 and WP26. |

### 16.5 Decisions for the product owner

1. **macOS signing**: provide an Apple Developer ID for signing + notarization (WP28), or accept `install.sh` and
   Homebrew as the only supported macOS install paths.
2. **Reference machine and CI**: which concrete machine runs the Ref acceptance (self-hosted runner vs documented
   manual runs), and whether the project gets a GitHub Actions CI at all (the repository has no `.github/` today).
3. **Real monorepo for U-33/U-44**: which large open-source Bazel monorepo is used to re-baseline §1.4 before the M4
   gate.
4. **`qob` by default in large repositories**: a second Bazel JVM (heap capped at `min(25 % RAM, 8 GiB)`) and a second
   run of repository rules, in exchange for an untaxed main server. Alternative: `main` by default with the measured
   7× per-command tax.
5. **`allowBazelShutdown = ask`** as default (vs. `always`/`never`).
6. **M4 scope**: daemon mode ships index features first; analysis sync (T2) in daemon mode arrives with M5.
7. **Search ranking**: keep the v2.1 ranking in both modes for 3.0 (no word-boundary/test boosts until a later joint
   change).
8. **Onboarding**: accept "install the daemon before the plugin" plus the `Unpinned` re-selection flow, promote
   `install.sh --service` as the no-`process:` path, and file H25 upstream.
9. **Windows**: wait for H23 or ship with a per-user secret file (needs an extra `fs.read` grant).
10. **Defaults with user-visible cost**: `disk_budget_gb = 10`, worktree seeding in M5, `largeRepoTargets = 100 000`
    applied to the analysis closure.


### 16.6 Product owner decisions (2026-12-07) — normative, supersede conflicting text above

1. **macOS signing**: no Apple Developer ID. Supported macOS install paths: `install.sh` and the Homebrew tap (plus
   `cargo install`). No notarization steps anywhere.
2. **No GitHub Actions.** Nothing under `.github/`. Every acceptance criterion of kind **CI** is run locally via
   `scripts/check.sh` / `scripts/perf-daemon.sh` / `scripts/e2e-daemon.sh` on this machine (macOS aarch64); kind **Ref**
   also runs on this machine (it is the reference machine). WP19 does not create `ci.yml`; WP28 replaces
   `release-daemon.yml` with a local `scripts/release-daemon.sh` that builds the release artifacts locally:
   `aarch64-apple-darwin` and `x86_64-apple-darwin` natively (rustup targets), Linux `x86_64`/`aarch64` (`-musl` or
   `-gnu`) via `cargo-zigbuild` if it can be installed cheaply, otherwise Linux artifacts are documented as "build from
   source" for now; outputs tarballs + `SHA256SUMS` (no attestations); uploaded with `gh release` only by the integrator.
3. **Real monorepo** for re-baselining: WP19/WP31 pick a large open-source Bazel monorepo that builds with Bazel 8.x and
   is cheap to fetch (for example bazelbuild/bazel itself); the synthetic R1M/R5M profiles remain the gating numbers.
4. **Query output base**: `qob` is an opt-in setting; the default is `main` (shared with the user's builds) in all repos.
   The status tooltip and docs explain the per-command tax and how to enable `qob`.
5. `allowBazelShutdown = ask` (default as proposed).
6. **Scope: everything at once.** There is no index-only release: M4 and M5 are merged into one release gate
   (= WP19–WP28, WP29, WP31; T0–T3, builds, runs, UI over RPC, distribution). WP30 (Windows) stays deferred (waits for H23).
7. Search ranking: keep the v2.1 ranking in both modes (as proposed).
8. Onboarding: accepted ("install the daemon first", `Unpinned` re-selection flow, `install.sh --service`). H18–H26 are
   filed upstream by the integrator (not by WP19).
9. Windows: wait for H23.
10. Defaults with visible cost: accepted as proposed (`disk_budget_gb = 10`, worktree seeding, `largeRepoTargets =
    100 000` on the analysis closure).

---

## 17. v3.2 re-baseline (2026-12-07)

The architect re-baselined §1.4 after implementation, as §1.4 and §12.2 required. The evidence is the Ref runs on the
reference machine (Apple M1 Max, 10 cores, 64 GiB, APFS SSD, macOS; Bazel 8.2.0 via bazelisk), recorded in
[`reports/v3-implementation-verification.md`](reports/v3-implementation-verification.md) (WP21, WP23, WP24b, WP27,
WP29, WP31 sections), [`reports/wp23-indexer.md`](reports/wp23-indexer.md),
[`reports/wp27-scale-benchmarks.md`](reports/wp27-scale-benchmarks.md),
[`reports/wp29-binary-decoders.md`](reports/wp29-binary-decoders.md), [`reports/wp24b-sync.md`](reports/wp24b-sync.md),
[`reports/wp21-store.md`](reports/wp21-store.md), [`reports/wp31-integration.md`](reports/wp31-integration.md),
[`reports/perf-daemon-R1M.md`](reports/perf-daemon-R1M.md), [`reports/perf-daemon-R5M.md`](reports/perf-daemon-R5M.md)
and [`reports/v3-spike.md`](reports/v3-spike.md). Concurrent work kept the load average at 5–52 during every run, so
every figure below is an upper bound. No real monorepo was measured (U-33 open), so the synthetic realistic profile
gates, as §16.6-3 says.

### 17.1 Principle
1. **Split Bazel-bound time from our time.** Where Bazel or the filesystem dominates a row, the row becomes a
   **guard**: the measured worst case plus a margin (≈ 10–20 %). It catches regressions in how we drive Bazel (more or
   larger commands, lost overlap of parsing and querying, wrong flags), not Bazel's own speed. The daemon's part becomes
   a separate row with bound **ours**.
2. **Our budgets stay strict.** No **ours** row was loosened. Where our code misses, the miss stays an open defect
   (§17.3).
3. **Measure the right thing.** Memory on macOS is the physical footprint (§1.4 rule 2), and Ref runs start on a quiet
   machine (§1.4 rule 1). The budgets themselves stay the same.

### 17.2 Changed budgets (old → new)

| § / row | v3.1 | v3.2 | Bound | Evidence (R1M-realistic unless noted) | Reason |
|---|---|---|---|---|---|
| §1.4 T1 full, `qob`, warm | ≤ 35 s | end-to-end ≤ 55 s (guard) + daemon share ≤ 10 s | Bazel + ours | 46.2–49.1 s end-to-end (WP23, verifier). Breakdown: package list 13.5 s + 17 shards 26.5 s of Bazel + store commit 7.7 s. Bazel shards alone 30.9 s (perf-daemon) | With `--nokeep_state_after_build` (S-1) the package list loads all 50 000 packages and every shard loads its packages again. Bazel alone is ≈ 40 s; the daemon's part is ≈ 8 s |
| §1.4 T1 full, `streamed_proto` (WP29) | ≤ 18 s | withdrawn; decoding ≤ 2 s CPU (ours) | ours | bare 1 M: 21.1–26.7 s of Bazel; realistic: 87.9 s under load 20–52; decoding 0.5–2.0 s (JSON 4.9–7.9 s) | The binary format removes our decoding cost, but Bazel's package loading is the floor |
| §1.4 T1 full R5M, warm / cold | ≤ 175 s (≤ 90 s) / ≤ 6 min | ≤ 275 s / ≤ 6 min, INFO; daemon share ≤ 50 s (ours) | Bazel + ours | never measured (no 5 M-target Bazel load) | 5 × the R1M guard. R5M is store and T1 stretch acceptance; the store side is gated by WP21's R5M rows |
| §1.4 T1 full on `main` (new row) | — | ≤ 100 s (guard) | Bazel | 77.7 s, 79.2 s (WP23), 98.8 s (WP31, load 13–15); Bazel shards alone 55.5 s cold / 61.4 s warm | `main` is the default lane (§16.6-4) and had no row |
| §1.4 main tax | ≤ 50 ms (one row) | `qob` ≤ 50 ms (ours); `main`: reported, guard ≤ 3.0 s | ours / Bazel | `main`: +2 248, +2 408, +2 411, +2 461, +2 582 ms (probe 67–126 ms → 2.48–2.54 s); `qob`: −56 to +16 ms; R100k `main` +119 ms | The tax on `main` is Bazel re-checking 50 000 loaded packages and 3.8 M glob inputs before each command. We cannot reduce it on `main`; we only decide whether to load the user's server (§17.4) |
| §1.4 one BUILD edit → `IndexChanged` | ≤ 1 s (main lock free) | `qob` ≤ 1 s; `main` ≤ 3.5 s (guard) | ours / Bazel | `qob` 0.19–0.31 s; `main` 2.51–2.60 s | Every command on `main` pays the tax once |
| §1.4 `.bzl` by 100 packages; save of the 100 000-target package | ≤ 3 s; ≤ 5 s | unchanged for `qob`; `main` INFO | ours | `qob` 0.30 s; 1.84–1.86 s | On `main` each adds one tax; not measured there |
| §1.4 memory peak R1M / R5M | ≤ 512 MiB / ≤ 1.5 GiB "RSS" | same numbers, as **footprint**; RSS ≤ 1.25 × (640 MiB / 1.9 GiB) | ours | store build 410 MiB footprint / 612 MiB RSS (WP21); warm T1 with the old generation served 442–457 / 498–513 (WP23); cold T1 with T0 hint base 462 / 611; R5M 1 062 / 1 266 | macOS RSS counts freed allocator pages it reclaims lazily (up to 200 MiB here). Footprint is what the system charges the process. The budget is not raised |
| §1.4 memory steady | "index open, idle, cache warm" | same, and explicitly also after T2/T3 jobs have finished | ours | 162–186 MiB RSS / 104–130 MiB footprint (WP23); 350 MiB RSS after T2 + model (WP31, footprint not taken) | Clarification; WP31's figure is an open item (§17.3) |
| §1.4 editor-class request under T1 + T2 | p99 ≤ 3 / 5 ms | same; measured daemon-side (dispatch → reply written) | ours | 13.3 ms p99 client round trip at R1M, 4 `deadline` errors (WP31) | Round trips include the probe client's own scheduling under load. Stays an open item (§17.3) |
| §1.4 reconciliation (new row, from U-43) | `git status` with pathspecs ≤ 3 s (§5.5.1, WP23) | ≤ 1 s R1M / ≤ 5 s R5M, v3.2 strategy | ours | pathspecs: 10.4–15 s (8.3 s with fsmonitor). New: 0.16 s (no git), 0.21–0.22 s (`git diff` + stat sweep of 51 506 files), 0.54 s (fsmonitor `git status`) | U-43 false (§17.5) |
| §12.3 generator | ≤ 60 s for R1M | NDJSON alone ≤ 60 s R1M, ≤ 3 min R5M; R1M realistic workspace ≤ 4 min; memory ≤ 64 MiB at 5 M unchanged | FS | NDJSON R1M 12.1–15.3 s; R5M 64–101 s; realistic R1M 136.6–180 s (3.83 M files; APFS ≈ 22 000 files/s at best with 4 writer threads); memory 22–36 MiB | File creation on APFS, not our code. Disk estimate corrected: 1.82–1.86 GB, not ≈ 6 GB |
| §12.1 WP24b U-42 criterion | requeued shard ≤ 20 % of a fresh one (Ref) | (CI) requeued as the same shard, scope not re-cut; (Ref, INFO) cost reported | ours | not shown: 3.4–3.7 s shards never preempted; a forced resume re-cut the scope into 5 shards (10.4 s vs 3.4 s) | §17.5 |

Unchanged and passing (for the record): T0 2.34–2.41 s; cold `qob` T1 52.4–56.5 s; index on disk 314–375 MB; open
57 ms (R5M 257 ms); search R1M p50/p99 1.1/4.4 ms; lookups ≤ 0.07 ms; T3 0.66–0.71 s; T2 20 000 scope 0.23–1.01 ms
per closure target; T2 R100k 6.6–42.4 s, footprint 416–445 MiB; idle CPU ≤ 0.011 %; `ensure` and cold start.

### 17.3 Kept strict: misses that remain open defects
| Row | Measured | Owner | Next step |
|---|---|---|---|
| R5M `target.search` p99 ≤ 30 ms | 24.6 ms clean, 61 ms with the verifier's own builds running | WP21 | Re-run on a quiet machine for the release gate. 18 % headroom, so no budget change |
| R5M compaction vs the 60 s partitioning trigger (§5.6.4) | 51.8 s clean, 58.8 s loaded | WP21 | Trigger unchanged. A clean Ref run above 54 s (90 %) makes package-range partitioning a planned item for the next release. Compaction is background work, not a user-facing budget |
| Editor-class request during T1 + T2, p99 ≤ 3 ms (R1M) | 13.3 ms p99 / 45.8 ms max round trip; 54 of 1 820 calls over 8 ms; 4 `deadline` | WP22/WP23 | Add a daemon-side latency histogram (dispatch → written) to `status`/bench. Then fix contention on the read path if the daemon side misses |
| Memory peak during T1/T2 and steady after T2 (R1M) | 523 / 543 / 350 MiB **RSS** (WP31; no footprint taken) | WP27 (meter), WP24b, WP21 | Re-measure as footprint. If it still misses: the T2 model step holds ≈ 3 KiB per scope target (WP24b), and aspect compaction holds all live records (WP21) |
| On-disk peak during the first full T1 ≤ 1.2 GB | ≥ 1 583 MB (WP31, lower bound) | WP21/WP23 | Find what coexists at the peak (runs, new base, hint base) and release runs per merge pass |
| Plugin: zero late editor results; first call after adoption | 2 of 788 calls ≥ 50 ms during T2; 80–122 ms first call | WP25/WP26 | Not re-baselined (plugin budgets, §1.4 second table) |

### 17.4 The main-lane tax: the trade-off for the product owner
**What it is.** With `queryServer = main` (the default, §16.6-4), the daemon's full T1 runs on the user's own Bazel
server. Afterwards that server keeps every package of the repository loaded. Before each command, Bazel checks every
loaded package and every file its globs matched. So **every** Bazel command in that workspace starts later: terminal
builds, IDE builds and tests, run configurations, and the daemon's own index updates. The tax lasts until the Bazel
server restarts (`bazel shutdown`, the server's idle timeout, a changed startup option). It comes back with the next
full T1 on `main`: a new index format, a `MODULE.bazel`/`.bazelrc` change, a `.bzl` change that affects many packages,
or *Rebuild Index*.

**Measured** (synthetic realistic, Bazel 8.2.0; one-package query as the probe):

| | `main` (default) | `separate` (`qob`, opt-in) |
|---|---|---|
| Extra time per Bazel command after a full index, R1M | **+2.25 to +2.58 s** (≈ 0.1 s → ≈ 2.5 s) | none measurable (−56 to +16 ms) |
| Same, R100k | +0.12 s | none |
| Bazel heap retained in the user's server after indexing | ≈ 1.74 GB | untouched (`qob` keeps 26–27 MB) |
| Full index (T1) | 78–99 s | 46–49 s warm, 52–56 s cold |
| One BUILD edit → index updated | 2.5–2.6 s | 0.2–0.3 s |
| Extra processes | none | a second Bazel JVM while indexing; heap capped at `min(25 % RAM, 8 GiB)`; it exits 10 min after the last index query |
| External repositories | fetched once | repository rules run a second time for `qob` (downloads shared through the repository cache). Time of the first `qob` start on a real bzlmod repository not measured (U-41) |
| Disk | — | a second output base in the state directory, counted against `disk_budget_gb` |

The tax grows with the number of source files under globs, not just with targets: 0.66–1.0 s on the bare 1 M
workspace (no globs), 2.4 s on the realistic one (3.8 M files). Real repositories may be heavier (U-33/U-44 open).

**Mitigation without `qob`.** Bazel's own `--watchfs` (file-system events instead of scanning). In the WP19 spike on
the bare 1 M workspace it cut the tax from 0.66–1.0 s to 0.09–0.13 s, and a BUILD-edit query from 0.86–0.90 s to
0.16–0.18 s. It is not measured on the realistic profile yet (follow-up 2). It belongs in `common --watchfs` in the
workspace or user `.bazelrc`, so that the user's commands and the daemon's commands agree. Commands that alternate
with and without it make Bazel re-scan. The daemon never adds `--watchfs` on its own: it changes change detection for
all of the user's commands.

**Options** (the decision is the product owner's; §16.6-4 stands until it changes):
- **(a) Keep `main` as the default** (current). The cost is visible in the status tooltip (§7.4) and in
  `docs/daemon-install.md`. Users of large repositories pay ≈ 2.5 s per Bazel command at 1 M targets until they opt
  in to `separate`.
- **(b) Restore the v3.1 `auto` rule: `separate` when T0 has more than 10 000 packages or the last T1 had more than
  200 000 targets, `main` below.** At R100k the tax is 0.12 s, so small and medium repositories keep the cheaper
  setup.
- **(c) Keep `main` as the default, plus a one-time notification** per workspace once the last T1 has more than
  200 000 targets: "Indexing loaded this repository into your Bazel server; each Bazel command now starts about <t> s
  later. Use a separate query server?" [Use separate server] [Keep].

**Architect's recommendation: (b).** At 1 M targets, (a) puts a multi-second delay on every build and test the user
starts, including outside the IDE, where nothing explains it. The cost of `qob` is bounded and temporary: a second JVM
that exits when idle, one more fetch of external repositories, and disk counted against the budget. Below the
threshold (b) behaves like (a). If the product owner keeps (a), then (c) at least explains the delay where it happens.

### 17.5 Unverified assumptions: status after v3.2
| Id | Status | Consequence |
|---|---|---|
| U-32 | Confirmed on 7.5.0, 8.2.0 and 9.3.3 | — |
| U-33 | Open. Not run; `bazelbuild/bazel` at an 8.x tag is the candidate (§16.6-3) | Run once before the release (informative). It can move only **Bazel** guards and the tooltip figure; a 2–5× heavier real repo makes the main tax larger and strengthens §17.4 (b) |
| U-34 | True for 8.2.0 `streamed_proto` at R1M | Split detection stays as a safety net |
| U-41 | Open (first `qob` start on a real bzlmod repo) | Measured with U-33. It matters only for `separate` |
| U-42 | Unverified. R100k T2 shards ran 3.4–3.7 s, so the 5 s preemption never fired. A forced SIGINT at 60 % and resume took 10.4 s against 3.4 s fresh, because the resumed sync re-cut the rest of the scope into 5 shards of ≈ 2 s fixed cost each. That re-cut deviates from §5.3.2 ("requeue the same shard") | The 5 s rule stays. WP24b's criterion now requires the same-shard requeue (CI) and reports the cost (INFO). Adaptive sizing aims at 5 s shards, so a preemption costs at most about one shard. The §15 fallback (15 s, smaller shards) applies only if a requeued shard proves more expensive than a fresh one |
| U-43 | **False**, confirmed twice: `git status` with the §5.5.1 pathspecs took 10.4–15 s on 3.83 M files (8.3 s with builtin fsmonitor; plain `git status` 32 s) | Replaced in §5.5.1/§8.3: `git diff` for HEAD moves (17 ms); `git status` without pathspecs only with `core.fsmonitor = true` (0.33–0.54 s); otherwise a stat sweep (0.21 s) plus a background T0 re-walk. New §1.4 row ≤ 1 s |
| U-44 | Measured on the synthetic realistic profile (§17.4); real repository open with U-33 | §17.4 |
| U-45 | Measured: `qob` 0.19–0.31 s; `main` 2.51–2.60 s at R1M-realistic; bare 1 M on `main` 0.86–0.90 s, with `--watchfs` 0.16–0.18 s | ≤ 1 s kept for `qob`; `main` is a guard |

### 17.7 Metric definitions refined after release-gate round 5 (2026-12-08)
These changes define more precisely what three rows measure. No number of an **ours** row changes.

| Row | Before | Now | Why (gate round 5) |
|---|---|---|---|
| §1.4 T3 one file | One row, ≤ 1.5 s (guard), any lane | **Per lane of the T1.** With T1 on `qob`, ≤ 1.5 s. With T1 on `main`, ≤ 1.5 s + the main tax measured in the same run (`main_tax`, at most its 3.0 s guard); R5M INFO. Both rows assume the root's S1–S6 preparation is cached | G5-1: 3.13 s median at R1M on `main` = 0.4 s coalescer + 2.17 s tax + ≈ 0.55 s analysis. The v3.2 evidence (0.66–0.71 s) carried no tax. T3 runs on the main lane whatever `queryServer` says, so after a full T1 on `main` it pays the tax once, like the BUILD-edit row (§17.2) |
| §1.4 T3, first request after a daemon restart | Inside the median | Reported on its own as `t3_one_file_prep` (INFO). `bench jobs` finds it by the job journal: more than one Bazel command for one file. Another file replaces it in the row | The 13.77 s outlier was this case. The new daemon process had no cached S1–S6 (the cache is in memory only), so the first T3 also ran `bazel info`, the options probe and the `mod` commands. A reproduction at R100k (job journal) shows 5 Bazel commands for that first file (3.34 s) and 1 for each later file (1.08–1.17 s). At R1M on `main` each extra command pays the ≈ 2.2–2.4 s tax: 3.1 s + 4 × ≈ 2.6 s ≈ 13.8 s. The cost is ours (WP24b follow-up 7 below), but it is a once-per-process cost, not the steady T3 latency the row gates |
| §1.4 P0 behind T1 / T2 | Blocker = a main-lane command whose `done` record the tool saw no later than the P0 spawn | Blocker = the main-lane command whose `done` record comes before the P0 spawn record in the journal (§1.4 rule 5) | G5-2: the daemon writes `done` before it frees the lane. The tool, however, stamped the record when it read it, 4 ms after the daemon's `started_ms` of the P0 spawn. So the tool dropped the blocker and reported the whole 2 059 ms wait as a miss. By the row's definition the value is ≈ 0 ms |
| §13.3 item 9 | Zero late results | Zero late results attributable to the plugin or the daemon. Host-side stalls are reported with their split and documented as a known host limitation | G4-1: the remaining late calls (1 in ≈ 950 at R1M during T2) spent ≤ 22 ms in the plugin and ≤ 3 ms in the daemon. The other 40–60 ms were in the host |

### 17.6 Follow-ups (owners; none of them changes a budget above)
1. **WP25**: the status tooltip "Index:" line of §7.4, from the daemon's resolved `queryServer` and the last T1 count.
   If `status`/`RootState` does not carry the resolved lane yet, WP20/WP22 add it as an additive field (§4.11) and
   log it in `docs/IFACE-CHANGES.md`.
2. **WP27**: `perf-daemon.sh`/`bench.rs` row table to v3.2 (bound column, `main` and `qob` rows, guards, daemon
   share, decoding, reconciliation, generator rows). Memory sampled as footprint and RSS. A quiet-machine check at
   start (load average ≤ 2, else mark the run INFO). `bench tax --watchfs` at R1M-realistic (INFO, for §17.4).
3. **WP23** (optional, measured gain −13.5 s warm at R1M): reuse the last authoritative package list for a full T1
   when T0's package set and the `.bazelrc`/`.bazelignore`/`REPO.bazel` inputs are unchanged. The warm guard then
   tightens to ≈ 45 s in the next re-baseline.
4. **WP24b**: requeue a preempted or resumed T2 shard as the same shard (§17.5 U-42).
5. **WP31**: re-measure the R1M rows of §17.3 with the new meters on a quiet machine; run U-33/U-41/U-44 on the real
   repository and append the results to `docs/reports/`.
6. **Product owner**: decide §17.4 (a), (b) or (c). The result is recorded as §16.6-4 in a later revision.
7. **WP24b** (gate G5-1, §17.7): the first T3 after a daemon restart must not re-run S1–S6 while its inputs are
   unchanged. Two ways: persist `Prepared` per root with its `inputs_key` and the Bazel release, or prepare in the
   background (P2) after the first `root.open` of a synced root. Expected gain at R1M on `main`: ≈ 10 s on that first
   T3 (4 commands, each paying the tax), and the same after every 1 h `PREPARED_TTL_S` expiry.
8. **WP19/host**: file the host-side provider stall of §13.3 item 9 as an upstream request (a new H-item in §14 and
   `docs/UPSTREAM.md`): provider calls
   should not wait behind the host's own `doc_edit`/LSP work past the 50 ms soft deadline.
