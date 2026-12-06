# Daemon split map: current implementation vs. `gleisdreieck-daemon`

Status: research note, 2026-12-06. Input: the code in `crates/`, `plugin/src/`, `tools/gd-cli/` as of today
(DESIGN.md v2.1). No code was changed. Line numbers are those of today's tree; other engineers are editing it, so treat
them as approximate.

Goal of the note: for monorepos with millions of Bazel targets, decide per crate/module what moves into a native
per-workspace daemon (reached over the WIT `ipc` interface: `connect(name)`, `connection.read(max, timeout-ms)` /
`write`, capability `ipc:<path>`), what stays in the WASM plugin, and what is a shared crate used in both modes (the
in-WASM engine stays as the fallback for small repos).

Legend used in the tables:

- **N** = number of targets, **F** = number of source files, **P** = number of packages / BUILD files, **R** = number of
  external repositories.
- **wasm** = lives in the plugin instance's linear memory (256 MiB limit, a trap kills every Bazel child, D12).
- **data-dir** = flat file in `fs::plugin_dir()` written via `HostIo::write_data` (read back via `read_data`, which on
  the real host is `host::fs::read_file`, **16 MiB cap**); **storage** = `host::storage` key.
- Placement: **D** = daemon (in daemon mode), **W** = stays in wasm, **D+W** = shared crate compiled into both.

---

## 1. Definitive findings (summary)

1. **The in-wasm engine has hard walls far below "millions"; several are reached at tens of thousands of targets, not
   at the memory limit.** In order of appearance:
   - `index-<h>.json` is read at warm-up with **one** `read_data` call and one `serde_json::from_str`
     (`crates/gd-engine/src/engine.rs:612-627`). On the real host that read is capped at 16 MiB; when it fails the
     engine calls `meta.forget_snapshot()` and the project is "never synced" again at every session. `TargetIndex` JSON
     carries label, kind, tags, langs, srcs, main/test class, build file/line and the `deps` map (≈ 300–500 B/target,
     estimate) → the wall is at roughly **35 000–55 000 targets**.
   - The quick-sync query is a lossless stream capped at `QUERY_MAX_BYTES = 128 MiB`
     (`crates/gd-engine/src/sync/job.rs:38`); `streamed_jsonproto` with the quick-sync attributes is ≈ 1–3 KB per rule
     (estimate) → killed at ≈ 50 000–130 000 targets.
   - The sync build's BEP is read whole every 2 s and once at exit, capped at `BEP_MAX_BYTES = 16 MiB`
     (`engine.rs:50`; `BepReader::feed_full_text` re-reads the whole file, `crates/gd-bep/src/lib.rs:197`). The
     aspect build emits TargetConfigured/TargetCompleted + named sets per target → the BEP is too large at roughly
     10 000–20 000 aspect roots; the sync then ends `Partial` with "bep_too_large" and **no info files**
     (`sync/job.rs:1296`).
   - `find_project_files` is capped at 10 000 results (`FIND_CAP`, `crates/gd-engine/src/hostio.rs:116`), so the
     plugin's `BuildIndex` is "partial" beyond 10 000 BUILD files and falls back to ≤ 2 probes per provider call.
   - Memory: DESIGN's own acceptance is ≤ 128 MiB peak for a 50 000-target sync (§2.4.10), i.e. ≈ 2.6 KB/target at
     peak; the steady-state `TargetIndex` (targets + `deps` + `IndexMaps` with cloned label and file keys) is
     ≈ 1.2–1.6 KB/target (estimate from the struct layout). **1 M targets ≈ 1.5 GB resident, ≈ 2.6 GB sync peak**:
     10× the instance limit.
   - Time: S8 reads info files 300 per tick (`sync/infos.rs:11`, `Step::Yield` at `sync/job.rs:1465`) with ≥ 250 ms
     between ticks → **≥ 14 min of pure timer wait for 1 M info files**, before any parsing; one `read_external` host
     call per file.
   - Linear per-call scans that are fine at 50 000 and not at 1 M: `TargetIndex::search` lower-cases every label and
     name per query (`crates/gd-index/src/lib.rs:504`, used by search provider, Run Anything 300 ms, MCP);
     `World::target_labels` scans all targets with `starts_with` (`plugin/src/world.rs:767-798`, completion, 50 ms);
     `ui::targets::tree_items` groups **all** targets on every render (`plugin/src/ui/targets.rs:125`);
     `gd_runtest::configs::export` collects and sorts all runnable targets on every refresh
     (`crates/gd-runtest/src/configs.rs:118`).
2. **Everything whose size grows with N lives in exactly four places**: `ProjectState.index` (`TargetIndex`, wasm +
   `index-<h>.json`), the sync job's transient state (`SyncJob`: `query_index`, `summaries`, `graph`, `snapshot`,
   `aspect_index`, `parked_index`; wasm only), the snapshot shards (`snap-<h>-<n>.json`, data-dir) and the BEP models
   (`gd_bep::BepModel` in the engine and in `plugin/src/run/launch.rs` for test runs). Plus three things that grow with
   P/F: `BuildIndex` (wasm), `ProjectModel` (`GoModel.packages` lists every Go file; persisted inside snapshot shard 0)
   and `SyncSession.last_query.labels` (`BTreeSet<u64>`, wasm). Every editor-side cache is already bounded (DocCache
   LRU 64, WorldCache LRU 256 / 16 MiB, listing cap 5 000).
3. **`HostIo` (`crates/gd-engine/src/hostio.rs`) is the complete side-effect seam of gd-engine**: 20 methods (clock,
   capabilities, trust, spawn/poll/kill/release, project files, external files, data dir, storage). Three
   implementations exist: `SdkHostIo` (`plugin/src/hostio.rs`), `StdHostIo` (`tools/gd-cli/src/hostio.rs`, std::process
   with reader threads + std::fs + JSON storage file) and `FakeIo` (`crates/gd-engine/src/fake.rs`, transcript replay).
   gd-engine **already runs natively today** under `gd-cli` against real Bazel; nothing in it is wasm-specific.
4. **gd-engine is single-threaded by construction but needs no rewrite to run in a multi-threaded daemon**: `Engine` is
   `!Send` only because of `SessionRef = Rc<RefCell<SyncSession>>` (`sync/session.rs:42`, the only `Rc`/`RefCell` in
   the crate) and `Box<dyn Job>` without a `Send` bound (`engine/job.rs:147`). The daemon runs one `Engine` (one root:
   the daemon is per workspace) on a dedicated **engine thread** (actor), created on that thread, driven by a loop like
   `gd-cli`'s `driver::drive`; RPC threads talk to it over channels. What does have to be rewritten is the **data
   layer** of the sync (S4 index accumulation, S8 info reading, S8b/S9 graph/index/snapshot persistence, warm-up index
   load) and the **read side** (index queries must be served from a store shared with RPC threads, not from
   `Engine::project(root).index`).
5. **Reuse estimate for gd-engine** (≈ 7 950 production lines; ≈ 5 350 more are tests/FakeIo): ≈ 70 % reusable
   unchanged (job runner, queue, cancel/kill discipline, exit-39 retry, lock detection, recovery, notifications
   rate-limit, file-change classification, build job + diagnostics, run-config refresh, model writing, project-view
   handling, repo mapping/S5, aspect materialisation S6), ≈ 15 % needs parametrisation (hard-coded host limits:
   `BEP_MAX_BYTES`, `MAX_LOSSLESS_BYTES`, `QUERY_MAX_BYTES`, `DATA_MAX_BYTES`, `MAX_STDOUT`, `MAX_LIVE_HANDLES`,
   `INFOS_PER_TICK`, `PACKAGE_READS_MAX`, `SLICE_MS`, `PARK_INDEX_TARGETS`, `FIND_CAP` handling), ≈ 15 % (≈ 1 200 lines in
   `sync/job.rs` S4/S8/S8b/S9, `sync/infos.rs`, `sync/query.rs`, `sync/commit.rs`, `persist.rs`, the BEP read in
   `engine.rs`) must be replaced by a streaming, store-backed pipeline in daemon mode while keeping the current code
   path for the wasm fallback.
6. **`tools/gd-cli` is a usable seed** (≈ 3 700 lines): `StdHostIo` (process reader threads, process-group kill, atomic
   writes, glob walk, storage file), `driver::drive` (the tick loop), `session.rs` (Bazel binary resolution, version
   guard, engine setup) carry over. It deliberately **emulates the host limits** (8 handles, 16 MiB reads, 1 MiB tail,
   10 000 find results, `MAX_WALK = 200 000`; `tools/gd-cli/src/hostio.rs:27-38`) — the daemon must turn these into
   configuration, add wake-on-output instead of fixed sleeps, a socket server, multi-client effect fan-out, a
   persistent store, lifecycle (lock file, idle exit, version handshake) and file watching.
7. **The plugin seam is narrow but spread out**: 39 `engine.*` call sites in 19 plugin files, ≈ 25 of them read
   `ProjectState.index` directly (`targets_for_file`, `executables_for_file`, `package`, `packages`, `search`, `get`,
   `deps_of`, `targets.iter()`). Introducing one facade (an `EngineBackend` enum `Local(Engine) | Remote(DaemonClient)`
   and an `IndexQuery` trait with the eight lookups above) is the main plugin refactor; editor/Starlark code is
   untouched except `World::target_labels` / `is_file` / `is_dir` fallbacks.

---

## 2. Data that grows with N / F / P — complete inventory

| # | Structure | Defined in | Lives in | Grows with | Persisted as | Current bound / wall |
|---|---|---|---|---|---|---|
| 1 | `TargetIndex { targets: Vec<TargetSummary>, deps: BTreeMap<String, Vec<String>>, maps: IndexMaps }` | `crates/gd-index/src/lib.rs:126-160` | wasm (`ProjectState.index`, `crates/gd-engine/src/api.rs` `ProjectState`) | N (+ N×deps, F for `by_file`) | `index-<h>.json` (whole, compact JSON, `persist::index_to_json`) | read cap 16 MiB at warm-up (one read); ~1.2–1.6 KB/target in memory |
| 2 | `IndexMaps { by_label, by_file, by_package, dependents, packages }` | `gd-index/src/lib.rs:143-158` | wasm | N, F, P (keys are cloned `String`s) | rebuilt by `finish()` | `finish` 50 k ≤ 200 ms native (`perf_finish_50k`) |
| 3 | `SyncJob` S4: `query_index: Option<TargetIndex>`, `query_labels: Option<BTreeSet<u64>>` | `crates/gd-engine/src/sync/job.rs:314-315` | wasm, during a sync | N | — | lossless query stream ≤ 128 MiB |
| 4 | `QueryAcc { targets, deps, batch(512) }` | `crates/gd-engine/src/sync/query.rs:12-22` | wasm, during S4 | N | — | as 3 |
| 5 | `SyncJob` S7: `roots: Vec<String>`, `files: Vec<String>` (info file paths) | `sync/job.rs:329-332` | wasm | N | — | needs BEP ≤ 16 MiB |
| 6 | `BepModel { named_sets, events }` | `crates/gd-bep/src/lib.rs:260-264` | wasm (engine BEP read; `plugin/src/run/launch.rs` for test runs) | N (TargetCompleted, named sets) | `bep-<h>-<slot>.json`, `bep-run-*.json` written by Bazel | 16 MiB read cap; whole file re-read every 2 s |
| 7 | `SyncJob` S8: `summaries: Vec<InfoSummary>` | `sync/job.rs:336` | wasm | N (each with deps, srcs, jars) | shards | ≈ 1–2 KB/target |
| 8 | `TargetGraph { targets: Vec<InfoSummary>, fwd/rev CSR (u32), roots }` | `crates/gd-sync/src/graph.rs:17-29` | wasm, S8–S9 | N + edges | — (rebuilt from shards for partial sync) | CSR is compact; the `InfoSummary`s are not |
| 9 | `imported: BTreeSet<String>` | `sync/job.rs:344`, `graph.imported()` | wasm | imported N | — | |
| 10 | `SyncSnapshot { summaries, model, repo_mapping, roots, … }` | `crates/gd-sync/src/snapshot.rs:14-37` | wasm (S9, and `prev` for partial syncs) | N | `snap-<h>-0..n.json`, ≤ 8 MiB per shard, one per tick | shard 0 = header incl. the whole `ProjectModel` |
| 11 | `ProjectModel` (`JvmModel.libraries`, `source_roots`; `PyModel.extra_paths`; `GoModel.packages: Vec<(String, Vec<String>)>`) | `crates/gd-sync/src/model.rs:30-104` | wasm | imported modules / jars / **every Go file** | inside shard 0; written out as `.classpath`, `.project`, `pyrightconfig.json`, `.openidea/settings.toml` | header shard must fit one shard read |
| 12 | `packages: BTreeMap<String,String>` (S8b `package` declarations) | `sync/job.rs:355` | wasm | ≤ 2 000 reads (`PACKAGE_READS_MAX`) | — | bounded (silently partial beyond) |
| 13 | `parked_index: Option<String>` (index parked as JSON ≥ 20 000 targets) | `sync/job.rs:51-54, 351, 1580` | wasm | N | — | a memory workaround that already shows the pressure at 20 k |
| 14 | `SyncSession.last_query.labels: BTreeSet<u64>` | `crates/gd-engine/src/sync/session.rs:12-19` | wasm, whole session | N (≈ 30–40 B/entry in a BTreeSet) | — | |
| 15 | `RepoMapping` | `gd-label` | wasm, `ProjectState` + snapshot header | R | shard 0 | `MAX_UNKNOWN_REPOS = 4 000` |
| 16 | `BuildIndex` / `RootIndex { packages, plain_build, markers, bzl, dirs }` | `plugin/src/buildindex.rs:63-80` | wasm | P + `.bzl` files + implied dirs | — (rebuilt every session from 4 globs) | 10 000 per glob (`FIND_CAP`) → partial |
| 17 | Run configurations `Vec<ConfigSpec>` | `crates/gd-runtest/src/configs.rs:118` | data-dir | bounded (`maxRunConfigurations` 300, `MAX_ENTRIES` 1 000) but computed from all N | `runconfigs-<h>.json` ≤ 4 MiB | export sorts all runnable targets |
| 18 | `Meta.written` (generated files → hash), `onboarding` | `crates/gd-engine/src/persist.rs` | wasm + storage `v1/p/<h>/meta` | small | storage | bounded |
| 19 | Diagnostics sets (`Effect::Diagnostics`, `published`) | `api.rs`, `plugin/src/state.rs` | wasm | failing files | — | `MAX_DIAGS = 5 000` (`build.rs:41`) |
| 20 | Editor caches: `DocCache` (LRU 64), `WorldCache` (LRU 256 / 16 MiB), package listings (5 000 cap), `.bazelversion`, probes | `plugin/src/doccache.rs`, `plugin/src/world.rs:38-50` | wasm | bounded | — | already bounded |
| 21 | `TreeState` (expanded keys, filter) | `plugin/src/ui/targets.rs` | wasm | user actions | — | bounded; but rendering is O(N) |
| 22 | `tests: HashMap<config id, TestStreamParser>`, `test_xml`, `pending`, `exported` | `plugin/src/state.rs` | wasm | concurrent runs / tests in one run | — | per run |

Everything in rows 1–15 and 17 is the daemon's; rows 16, 19 are daemon-backed with a bounded wasm cache; rows 18 is
shared (the daemon owns `meta`, the plugin only needs status); rows 20–22 stay in wasm.

---

## 3. Per-crate map

Each row: (a) N/F-scaling data and where it lives, (b) plugin features using it and their latency budget (§3.2 of
DESIGN: editor providers 50 ms soft / 500 ms hard; commands/events/timers 5 s with ≤ 200 ms slices; search 2 s; Run
Anything / run-config completion 300 ms; export 2 s without window; MCP 5 s), (c) placement.

### 3.1 Leaf crates

| Crate | (a) Scaling data | (b) Used by (latency) | (c) Placement | Notes for the daemon |
|---|---|---|---|---|
| `gd-core` (paths, `Vfs`, `BazelVersion`, fnv, shell words, ANSI) | none | everything | **D+W** | unchanged |
| `gd-starlark-syntax` (lexer, parser, AST, highlight, folding, outline, query) | per document only | all Starlark providers (50 ms; parse cached per version), indexer | **W** (optionally D) | D only if the daemon later builds a project-wide loads/symbol index (`World::is_loaded_elsewhere` is "always true" today, `plugin/src/world.rs` table) |
| `gd-starlark-sema` (diag, completion, nav, hover, rename, xfile, index edges) | per document; consults `World` | completion/diagnostics/hover/definition/rename/indexer (50 ms; rename 5 s) | **W** | its `World` trait is the seam: `target_labels`, `resolve_label` (via `Vfs::is_file/is_dir`), `bzl_labels`, `glob`, `package_files` may be answered by daemon RPC on a cache miss (see §5) |
| `gd-builtins` | static tables | completion/hover/diagnostics | **W** | daemon does not need it |
| `gd-label` (labels, patterns, `RepoMapping`, globs, resolver over `Vfs`) | `RepoMapping` ∝ R | editor resolution (50 ms), sync S5 | **D+W** | daemon owns the mapping; the plugin receives it (R-sized, small) after each sync |
| `gd-projectview` (parse/model/check/complete/edit/locate/derived_patterns) | per file | `.bazelproject` editor (50 ms), sync S1 | **D+W** | daemon loads the view for sync; plugin keeps the editor |
| `gd-bazelrc` (lexer, flags, version) | per file | `.bazelrc` / `.bazelversion` editor | **W** | not used by gd-engine |
| `gd-bazel-cli` (argv builders, `BazelInfo`, `query_out` line parser, `mod_out`, `status_of`, options probe) | none (line parsers stream) | engine jobs; plugin `start_run` argv (via `gd-runtest::argv`) | **D+W** | the query parser is line-based and already streams; the daemon should lift `--target_pattern_file` / sharding limits (`scope::MAX_TARGET_SHARD_SIZE = 10 000`) |
| `gd-bep` (`BepReader`, `BepModel`, diagnostics `StreamParser`, progress, console, junit, lcov) | `BepModel` ∝ N (row 6) | engine sync/build (timer slices); plugin test runs `run/launch.rs` (BEP of `start_run` processes), test tree XML | **D+W** | daemon: tail the BEP file incrementally from a byte offset instead of `feed_full_text` of the whole file; reduce `BepModel` to what the job needs (stream info-file paths to S8 instead of collecting `output_group_files` at exit). Plugin keeps `StreamParser`/junit for runs it launches itself |
| `gd-index` (`TargetIndex`, `TargetSummary`, lookups, search, `display_label`, `guess_kind`, `langs_for_*`) | rows 1–2 | gutter, status item on focus, completion, label resolution `is_file`, targets view, search, Run Anything, MCP, run-config export, file notes (see §4) | **D+W** | `TargetSummary` stays the wire/value type. Daemon replaces the in-memory `Vec` + `HashMap<String,…>` with an on-disk store (label-interned ids, sorted label table, file→ids and package→ids postings, CSR reverse edges, a prefix/trigram search structure). Wasm fallback keeps today's struct unchanged |

### 3.2 `gd-sync`

| Module | (a) Scaling data | (b) Called from | (c) Placement |
|---|---|---|---|
| `aspect` (materialise `.bazelbsp`, `AspectConfig`) | none | sync S6 | **D** (also W for fallback) |
| `rulesets` (detect rule sets from `bazel mod`/WORKSPACE) | ∝ R | sync S5 | **D** (W fallback) |
| `info` (`TargetIdeInfo`, JSON + textproto parsers) | one file at a time | S8 | **D** (W fallback). Pure, `Send`: parallelisable across threads |
| `reduce` (`InfoSummary`) | one per target | S8 | **D** (W fallback). Pure; ideal for a worker pool |
| `paths` (`PathResolver`) | ∝ R | S8, model | **D+W** |
| `graph` (`TargetGraph`, `imported`, `executables_for`, `rdeps`) | rows 8–9, all `InfoSummary`s in memory | S8–S9; not used by the plugin at all | **D**. For 1 M keep the CSR but store summaries out of line (ids + on-disk records); `graph.rs` itself is a good base |
| `scope` (`file_kind`, `classify`, `shard`) | none | `files_changed` (engine), partial sync | **D+W** (classification is cheap; the plugin may pre-filter events) |
| `snapshot` (`SyncSnapshot`, `ShardWriter`/`ShardReader`, `merge`) | row 10 | S9, partial-sync merge, warm-up check | **W only** (fallback format). Daemon: replace JSON shards by the store; partial sync = in-place update of the affected packages instead of `merge(prev, partial)` of two whole snapshots |
| `index_from_graph` | builds a second `TargetIndex` (`aspect_index`) | S8b | **D** (W fallback); in the daemon it writes store rows directly |
| `model` (`ProjectModel`, `package_reads_needed`, `build_with`) | row 11 | S8b/S10 | **D** (W fallback). `MAX_PACKAGE_READS = 2 000` can be lifted natively |

### 3.3 `gd-model-writers`

(a) Text ∝ model size (`.classpath` lists every jar, `pyrightconfig.json` every extra path). (b) S10 and the
`write-model` / `apply-ide-settings` / `add-gitignore` commands (5 s; writes need `project.write`). (c) **D** in daemon
mode (the daemon writes project files directly with `std::fs`; the ownership rule stays — hashes in `meta.written`),
**W** in fallback. Pure functions: no change needed.

### 3.4 `gd-runtest`

| Module | (a) | (b) | (c) |
|---|---|---|---|
| `configs` (`export`, `for_target`, `adhoc`) | iterates all N, emits ≤ 300/1 000 | engine S9 and `runconfigs::refresh`; plugin export reads the JSON file (2 s, no window) | **D+W**: daemon computes, writes `runconfigs-<h>.json` (or answers an RPC); plugin export keeps reading a file — the file path must be readable by the plugin (plugin data dir, or the daemon's state dir under an `fs.read:` grant) |
| `argv`, `filter`, `ids`, `script` | none | launches (`start_run`), gutter, Run Anything | **W** (also D for engine `Command` jobs) |
| `detect` (lang, test/main scan, candidates) | per document | gutter for source files (50 ms) | **W** — needs the owning targets of the file: one RPC/cached answer (§5) |
| `testtree` (`TestStreamParser`, `select_tests`, `TargetLookup`) | per run | `test_results.parse` per output chunk (50/500 ms), `select_tests` (5 s) | **W**. `TargetLookup::lang_of/location` use `index.get(label)`: in daemon mode prefetch the `TargetSummary`s of the launched labels when the run starts (labels are known in `pending`), so parsing never does RPC |

### 3.5 `gd-engine` (module by module)

| Module | Lines | (a) Scaling data | Role / features | (c) Placement and reuse |
|---|---|---|---|---|
| `hostio.rs` | 116 | — | the seam (§6) | **D+W** unchanged; daemon gets a new impl |
| `api.rs` | 263 | `ProjectState.index` | `Settings`, `Request`, `Effect`, `Tick`, `ProjectState`, `SyncStatus` | **D+W**: becomes the RPC vocabulary. Needs `Deserialize` on `Effect` and `Serialize/Deserialize` on `Request`/`Settings`/`SyncStatus` (today only `Effect` is `Serialize`, for goldens). `ProjectState.index` must stop being the read path in daemon mode |
| `engine.rs` | ≈ 1 110 | `projects: BTreeMap<String, Project>` (one per root), `live` handles | queue, tick/time slice, runner, BEP polling, lock detection, notify rate limit, recovery, preload, open/close project | **D (and W fallback), reused**. Change: limits from a config struct instead of consts; preload must not read a whole JSON index (store open instead); BEP read incremental; `close_project` semantics differ (daemon keeps running when the window closes — kill only on explicit cancel/shutdown) |
| `engine/job.rs`, `engine/command.rs`, `engine/hooks.rs` | ≈ 530 | — | `Job` trait, `JobCx`, `BazelRun`, `Step` | **reused unchanged** |
| `persist.rs` | ≈ 250 prod | writes index/shards/runconfigs/meta | commit order, names, meta | **W fallback as is**; daemon needs a `Store` behind the same commit order (shards → index → runconfigs → meta). Names/keys stay for the fallback |
| `sync/job.rs` | ≈ 2 035 | rows 3, 5, 7–14 | S0–S11 state machine | **split**: S1/S2/S2b/S3/S5/S6/S7 control flow, error handling, notifications and retries reusable (≈ 60 %); S4 accumulation, S8 sequential reads, S8b index merge/parking, S9 snapshot/index write must become store-backed and streaming in daemon mode |
| `sync/query.rs` | ≈ 165 prod | row 4 | streamed query → index | daemon: stream rows into the store per batch (the batch loop already exists) |
| `sync/infos.rs` | ≈ 200 | — | `read_summary` (read → parse → reduce, per file) | daemon: same function on a thread pool over `std::fs` (no `HostIo` needed for pure reads) |
| `sync/commit.rs`, `sync/diags.rs`, `sync/repos.rs`, `sync/view.rs`, `sync/session.rs` | ≈ 870 | session `last_query.labels` ∝ N | commit/onboarding, S11 diags, S5/S8a, S1, session | reusable; `session.rs` is the one `Rc<RefCell>` (fine on an engine thread) |
| `build.rs` | ≈ 780 | diagnostics ≤ 5 000 | plugin builds, `Command` with diagnostics | **D, reused** |
| `changes.rs` | ≈ 373 | ≤ 2 000 paths per call | `files_changed` classification, debounced partial sync, "Build OK" revert | **D, reused**; in daemon mode the events can come from the plugin (`files-changed`) and/or a native watcher |
| `runconfigs.rs` | ≈ 234 | export over N | `runconfigs-<h>.json` refresh | **D, reused** (export input becomes the store) |
| `model_write.rs` | ≈ 584 | — | S10, write-model, apply-ide-settings, gitignore | **D, reused** |
| `fake.rs` | 1 185 | — | `FakeIo` transcript replay | **reused for daemon tests** (the same recorded transcripts drive the daemon's engine) |

---

## 4. Plugin modules: what they read and what they need from a daemon

| Plugin module | Reads (today) | Feature / budget | Daemon mode |
|---|---|---|---|
| `events.rs` (12 engine calls) | `engine.tick/open_project/close_project/files_changed/preload/recover/busy` | timers `gd.tick.<h>`, `gd.warm`, files-changed, project open/close (5 s, ≤ 200 ms slices) | tick → **drain the daemon connection** (`read(max, 0)`), apply effects; `files_changed` → forward batch; open → connect/handshake/spawn daemon; close → disconnect (daemon keeps running) |
| `effects.rs` | applies `Effect`s; `index.targets_for_file` for `FileNotes`; `BuildIndex.add_index_packages(&state.index)` | status item, notifications, diagnostics, badges (window-bound) | unchanged for effects (they arrive over RPC); `FileNotes` already computed by the daemon; `add_index_packages` replaced by daemon package queries |
| `world.rs` (`SdkWorld`) | `TargetIndex` (`targets_for_file` for `is_file`, `package`, linear `target_labels`), `BuildIndex`, WorldCache, DocCache | all Starlark providers (50 ms) | `target_labels(prefix)` and "is this a package / BUILD dir" → RPC with a 10–20 ms read timeout, answers cached per index generation; miss/timeout = *unknown* (the World already supports unknown) |
| `buildindex.rs` | `find_files` × 4 globs (10 000 cap) + `index.packages()` | label resolution, `bzl_labels`, `file_label`, indexer | daemon keeps the full package/BUILD/.bzl set (from the query's `location`s + a native walk/watch); plugin keeps a bounded LRU of answered directories; the 4 globs are skipped in daemon mode |
| `doccache.rs`, `editor/*` (starlark, projectview, bazelrc, bazelversion, format) | documents; `editor/projectview.rs` reads `index.packages()` and `index.get()` for completion/diagnostics of `targets:`/`directories:` | editor (50 ms) | projectview completion → RPC prefix query; everything else unchanged |
| `run/gutter.rs` | `targets_for_file`, `executables_for_file` | gutter actions (50 ms) | one RPC `owners(file)` returning `{direct, executables(≤5)}`, cached per (file, generation); prefetched on `EditorFocused` |
| `ui/status.rs` | same two lookups | `bazel-file` status item on focus (event, 5 s) | same RPC as gutter (warm the cache) |
| `run/commands.rs`, `commands.rs` | `targets_for_file`, `executables_for_file`, `package` | run/test/build file or package commands (5 s) | same RPC |
| `run/launch.rs` | `BepModel`/`BepReader`/`StreamParser` on run BEP | test/run launches via host `start_run` (Run window) | keep in wasm for small runs; for `bazel test //big/...` the BEP can exceed 16 MiB → let the daemon read it and send results (option) |
| `run/tests.rs` (`TargetLookup`) | `index.get(label)` | `test_results.parse` (50/500 ms) | prefetch summaries for launched labels |
| `run/configs.rs` | `runconfigs-<h>.json` from data dir | export (2 s, no window) | unchanged if the daemon writes the file where the plugin can read it |
| `run/anything.rs` | `index.search(q, …)` | Run Anything suggest / complete (300 ms) | RPC `search(q, limit)` with ~100 ms timeout; daemon uses a real prefix/trigram index |
| `ui/search.rs` | `index.search` | search provider (2 s) | RPC `search` |
| `ui/targets.rs` | `tree_items(&index)` over all targets; `package_info` scans all targets; `deps_of` | targets tool window render/detail (5 s) | RPC `children(node, filter)` per expanded node, `counts(node)`, `target(label)`; never ship N items |
| `ui/mcp.rs` | `search(usize::MAX)`, `deps_of`, `targets_for_file`, `executables_for_file` | MCP tools (5 s, read-only) | RPC; daemon can add rdeps/transitive queries cheaply |
| `hostio.rs` (`SdkHostIo`) | — | engine host in fallback mode | stays (fallback); daemon mode needs a new `ipc` client module instead |
| `state.rs` | `engine: gd_engine::Engine` | — | `engine: EngineBackend` (`Local` / `Remote`) |

Plugin call-site count (non-test): 39 `engine.*` / `run::index(...)` uses in 19 files (`events.rs` 12, `commands.rs` 7,
`ui/targets.rs` 6, `run/launch.rs` 5, `run/mod.rs` 3, `run/gutter.rs` 3, 2 each in `ui/status.rs`, `ui/mcp.rs`,
`run/commands.rs`, `run/anything.rs`, `effects.rs`, `editor/projectview.rs`; 1 each elsewhere).

Index lookups the plugin actually needs (the `IndexQuery` trait): `get(label)`, `targets_for_file(rel)`,
`executables_for_file(rel)`, `package(pkg)`, `packages()` (→ paged/prefix in remote mode), `search(q, limit)`,
`deps_of(label)`, prefix scan for `target_labels`, plus "children/counts of a tree node". Nine operations; all exist on
`TargetIndex` today except the tree ones, so `Local` is a thin wrapper.

---

## 5. Latency classes for RPC (what the wasm side may wait for)

| Class | Budget | Calls in this class | Rule in daemon mode |
|---|---|---|---|
| Editor providers | 50 ms soft / 500 ms hard; a call > 500 ms kills all children (D12 — in daemon mode Bazel children are the daemon's and survive) | completion `target_labels`, label `is_file`/`is_dir`, gutter, projectview completion | wasm cache first; on miss one RPC with `read(…, timeout ≤ 20 ms)`; timeout → *unknown*, schedule a prefetch, never block twice in one call |
| Run Anything / run-config completion | 300 ms | `search` | one RPC, timeout ≈ 150 ms |
| Search provider, export | 2 s | `search`, run configs | RPC / file read |
| Commands, view render, MCP | 5 s | tree children, target details, owners, MCP queries | RPC, paged results (`ipc` read/write is ≤ 1 MiB per call) |
| Timer ticks | 5 s, ≤ 200 ms work | effect drain, status | non-blocking `read(max, 0)` loop; the tick timer keeps running while a job is active (`next_tick_ms` today) so effects are picked up every 250–500 ms |

Consequences: (1) the protocol must be length-prefixed and resumable across calls (a partial frame stays buffered in
the plugin); (2) requests carry an id; replies to a request that timed out are discarded by id; (3) every reply
carries the index **generation** so the plugin can drop caches on `IndexChanged`.

---

## 6. `HostIo` and native reuse of gd-engine

### 6.1 The abstraction

`crates/gd-engine/src/hostio.rs` defines `trait HostIo` (object-safe, passed as `&mut dyn HostIo` to every engine
entry point):

| Group | Methods | Notes |
|---|---|---|
| Clock / policy | `now_ms`, `has_capability`, `trusted` | the engine's only clock; capability/trust checks gate every Bazel run |
| Processes | `spawn(root, &Spawn) -> ProcId` (non-blocking; `lossless: Some(max)` = stream with backpressure, `None` = tail mode), `poll(id) -> Chunk` (≤ 1 MiB/stream, exit only after drain), `kill` (process group), `release` | the engine enforces one Bazel process per root and ≤ `MAX_LIVE_HANDLES = 4` |
| Project files | `read_project_file` (≤ 16 MiB, unsaved text wins), `project_exists`, `write_project_file` (needs `project.write`), `find_project_files(glob, limit)` (≤ `FIND_CAP = 10 000`) | |
| External files | `read_external`, `stat_external` | `fs.read:` grants (output base, info files) |
| Data dir / storage | `data_dir`, `read_data`, `write_data` (flat names, atomic), `storage_get/set` | snapshot shards, index, runconfigs, BEP files; meta in storage |

Implementations: `SdkHostIo` (plugin, thread-local process registry), `StdHostIo` (gd-cli), `FakeIo` (tests,
transcripts). All engine side effects go through it; there is no `#[cfg(target_family = "wasm")]` in gd-engine.

### 6.2 How the daemon reuses gd-engine natively

- **Threading model (no engine rewrite):** one engine thread per daemon (= per workspace) owns `Engine` +
  `DaemonHostIo`. It runs a loop like `gd-cli`'s `driver::drive`: block on a channel with timeout
  `next_tick_ms` (or until a process reader thread signals output), call `engine.tick(io, root, settings)`, fan out
  `Tick.effects` to all connected plugin windows, and process queued RPC commands (`submit`, `files_changed`,
  `refresh_run_configs`, `open_project`). `Engine` is created on that thread, so `Rc<RefCell<SyncSession>>` and
  `Box<dyn Job>` (no `Send`) are not a problem. If a `Send` engine is ever wanted: `SessionRef` → `Arc<Mutex<_>>` and
  `trait Job: Debug + Send` — two mechanical changes.
- **Read side (new):** RPC threads must not ask the engine thread for index data (the engine thread can be inside a
  200 ms CPU slice or a 1 M-row merge). The sync's commit step writes a new **store generation**; readers hold an
  `Arc` to the current generation (swap on commit). This replaces `Engine::project(root).index` for queries.
- **Time slicing:** `SLICE_MS`, `INFOS_PER_TICK`, `Step::Yield`, `TICK_PENDING_MS = 250` exist only because the host is
  single-threaded with a 5 s call budget. Natively the driver can re-tick immediately when the engine reports pending
  work (`next_tick_ms == TICK_PENDING_MS`), which already removes the 14-minute S8 wait without touching the engine;
  a parallel S8 (thread pool over `info::parse_* + reduce`) is the real fix.
- **Limits:** move the hard-coded constants listed in §1.5 into a `Limits` struct (defaults = host values; the daemon
  passes "unbounded"/large values), the same way `Hooks` (`engine/hooks.rs`) already injects behaviour.
- **What the daemon's `HostIo` does differently from `StdHostIo`:** no 8-handle/16 MiB/10 000 caps, `trusted` and
  `has_capability` mirror the plugin's state (sent in the handshake: trust, `process:bazel[isk]`, `project.write`, the
  `fs.read` grants) so the daemon does not run Bazel in a project the host considers restricted; `storage_*` → the
  daemon state dir; `data_dir` → the daemon state dir (BEP files, runconfigs); processes are not window-bound.

### 6.3 Reusable vs. rewrite (gd-engine, production code ≈ 7 950 lines)

| Part | ≈ Lines | Verdict |
|---|---|---|
| `engine/job.rs`, `engine/command.rs`, `engine/hooks.rs`, `api.rs` | 790 | reuse (add serde for RPC) |
| `engine.rs` runner/queue/recovery/notify/open/close | 1 110 | reuse; parametrise limits; incremental BEP; daemon-specific close semantics |
| `build.rs`, `changes.rs`, `runconfigs.rs`, `model_write.rs` | 1 970 | reuse |
| `sync/commit.rs`, `diags.rs`, `repos.rs`, `view.rs`, `session.rs`, `mod.rs` | 1 030 | reuse |
| `sync/job.rs` control flow S0–S7, S10, S11 | ≈ 1 200 | reuse |
| `sync/job.rs` S4/S8/S8b/S9 data handling, `sync/query.rs`, `sync/infos.rs`, `persist.rs` index/snapshot writes, preload | ≈ 1 200–1 400 | **replace in daemon mode** behind a `SyncStore` seam (two impls: today's JSON shards/index for wasm, the on-disk store for the daemon) |
| `TargetIndex` (gd-index, 800 lines) as query engine | — | keep for wasm; daemon needs a new store + query layer (≈ new code) |
| `TargetGraph` (gd-sync) | 530 | CSR part reusable; summaries out of line |

New code in the daemon (not in gd-engine): socket server + framing + protocol crate (shared with the plugin), store
(index, graph, summaries, packages, search), parallel S8, BEP tailer, file watcher, lifecycle.

---

## 7. `tools/gd-cli` as the seed of `gleisdreieck-daemon`

| gd-cli part | File (lines) | Carry over | Change |
|---|---|---|---|
| `StdHostIo` | `hostio.rs` (1 082) | process spawn with one reader thread per pipe, process-group SIGKILL (`kill_group`), lossless/tail buffering, `write_atomic`, `glob_match`/walk, storage JSON, external read | drop host-limit emulation (`MAX_HANDLES`, `MAX_READ_BYTES`, `TAIL_BYTES`, `FIND_CAP`, `MAX_WALK`) or make it configurable; add a wake-up signal from reader threads; recording (`RecordedRun`, `ExternalRead`) stays useful for diagnostics/transcripts |
| `driver::drive` | `driver.rs` (122) | the tick loop and cancel handling | becomes the engine-thread loop: wait on channel/condvar instead of `sleep(next_tick_ms)`; run forever, broadcast effects |
| `session.rs` | (312) | Bazel binary resolution (`$GD_BAZEL`, `--bazel-bin`), version guard, engine/settings setup | settings come from the plugin handshake/`settings-changed` |
| `sync.rs`, `build.rs`, `runconfigs.rs` | (531) | command flows (open → quick+full sync → write outputs) | become RPC handlers / smoke tests |
| `record.rs`, `replay_tests.rs`, `normalise.rs`, `testparse.rs` | (1 292) | test and transcript tooling | keep as dev tooling for the daemon |
| `args.rs`, `main.rs` | (197) | CLI parsing | add `serve --socket <path> --workspace <ws>` |

Missing entirely: socket listener (`std::os::unix::net::UnixListener`), framing/protocol, multi-client fan-out,
single-instance lock per workspace, idle shutdown, version handshake, file watching, the store.

---

## 8. Placement summary

| Mode | Daemon (native) | WASM plugin |
|---|---|---|
| **Daemon mode** | gd-engine (jobs, sync, build, changes, runconfigs, model writing), gd-sync, gd-model-writers, gd-bep (job BEP), gd-bazel-cli, gd-projectview (load), gd-label (mapping), gd-runtest `configs`, gd-index types + **new store/query layer**, package/BUILD set, search | gd-starlark-syntax/sema, gd-builtins, editors (projectview, bazelrc, bazelversion, buildifier), `World` with bounded caches + RPC fallback, gutter/status/commands via RPC, test tree parsing (`gd-runtest::testtree/detect/argv`), run launches (`start_run`), UI views (paged), effects application, ipc client |
| **Fallback (no daemon)** | — | today's full stack unchanged (`Engine` + `SdkHostIo`), with today's walls (§1.1) |

Shared crates (compiled into both binaries): gd-core, gd-label, gd-projectview, gd-bazel-cli, gd-bep, gd-index (types +
fallback index), gd-sync, gd-model-writers, gd-runtest, gd-engine, plus a new protocol crate (request/reply/effect
frames, generation numbers).

---

## 9. Open points found while mapping (not decided here)

1. **Daemon lifetime vs. host process rules.** If the plugin starts the daemon with `host::start`, the child is bound
   to the window and killed on window close and on idle reclaim (300 s without calls); `kill` targets the child's
   process group. The daemon must detach (new session/process group) or be started outside the host; whether the host
   tolerates a detached grandchild is unverified.
2. **Security boundary.** Today every Bazel run is gated by the host (`trusted`, `process:` capability, `fs.read:`
   grants). A daemon runs with the user's full rights; it must apply the trust/capability state the plugin reports and
   refuse when the plugin reports Restricted Mode.
3. **`ipc` limits** (`io.wit`): ≤ 8 connections per plugin, ≤ 1 MiB per read/write, connections closed when the
   plugin instance stops (idle reclaim) → reconnect on next call, effects buffered in the daemon until then.
4. **Who writes the files the plugin reads without a window** (`runconfigs-<h>.json` for the 2 s export): plugin data
   dir path must be passed to the daemon, or the plugin needs an `fs.read:` grant for the daemon state dir.
5. **Header shard size**: in the wasm fallback, shard 0 carries the whole `ProjectModel` (`GoModel.packages` lists every
   Go file); for large Go repos it can exceed the 8 MiB shard target / 16 MiB read cap independently of N.
6. **Mode selection**: the fallback should be chosen by measured size (e.g. quick-sync row count or index JSON size
   approaching 16 MiB) as well as daemon availability, since the fallback fails silently at ≈ 35–55 k targets
   (§1.1, first bullet).
