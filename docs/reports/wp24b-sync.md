# WP24b — daemon sync T2/T3, builds, runs: acceptance and measurements (2026-12-07)

Machine: the reference machine (§16.6-2): Apple M1 Max, 10 cores, 64 GiB, APFS, macOS. CI criteria run locally
(§16.6-2), against `tools/fake-bazel` (WP27b). Other packages' builds and tests ran concurrently (load 4–9).
Code: `crates/gd-daemon/src/{engine_thread.rs, hostio.rs, runs.rs, sync/**}`; tests `crates/gd-daemon/tests/sync/`.
Interfaces: `docs/IFACE-CHANGES.md` (WP24b).

## 1. What was built

- **Engine thread + `DaemonHostIo`** (§5.9): gd-engine (`Limits::native()`) on its own thread runs user builds
  (`build.start`, `build.stage`) and commands (`bazel.command`); every spawn is admitted by the lanes as P0 on main
  (`Lanes::admit`), cancel = SIGINT to the process group (SIGKILL after 5 s), the consent mirror answers `trusted` /
  `has_capability` per root. Effects become events 1:1 (output and job end to the submitting session, diagnostics
  and status to the root's sessions); a job log ring per job (`job.output`), `job.list`, `job.cancel`.
- **T2** (§5.4.3): S1–S6 natively (view, `bazel info`, options probe, gazelle, repository mapping, aspect files;
  ports of gd-engine's crate-private code), scope from the T1 index, closure estimate and guard ([Sync anyway]),
  one pattern shard up to 5 000 targets / dependency-first adaptive label shards above, preemptible T2-class lanes
  jobs, BEP tailed while Bazel runs, info files parsed by a thread pool as their `targetCompleted` arrives, one
  `put_aspect` commit per shard (`AnalysisReady`), BEP file deleted after the commit, OOM halving, resume after a crash
  or cancel, S8a local repositories, model (`model::build_with`), model files under the cross-mode ownership ledger
  (`ModelWritten`), sync diagnostics, status, onboarding notifications.
- **T3** (§5.4.4): `analysis.enable` / `analysis.hint` (`analysisOnOpen` off/ask/auto, auto → ask while the
  `sync_flags` are configuration-affecting), owners (≤ 8 per file), 400 ms coalescing, ≤ 50 targets per P0 batch,
  `AnalysisReady{files}`, the model merged and the model files rewritten.
- **Run configurations** (top-k by the v2.1 sort key, scope first, cached per root/generation/settings),
  `runconfigs.for_target` (+ JVM debug patch), **`run.bep_poll`** (stateless tail of a run's BEP under
  `<state>/runs`, test.xml parsed in the daemon, compiler diagnostics), **`output.read`**, `model.*`,
  `diagnostics.get`, `scope.suggest`.

## 2. Acceptance (§12.1 WP24b)

| Criterion | Kind | Test (`cargo test -p gd-daemon --test sync`) | Result |
|---|---|---|---|
| fake-bazel replaying `fixtures/recorded/bazel-{7.5.0,8.2.0,9.3.3}`: the daemon T2 produces the same `ProjectModel`, model files and diagnostics as v2.1 | CI | `parity::parity_{7_5_0,8_2_0,9_3_3}_ws_{minimal,multilang}` | **pass, 6/6.** Each runs the v2.1 engine (gd-cli's path: `open_project` → quick + full sync on `StdHostIo`) and the daemon on two copies of the fixture against the same replay and compares the normalised model, `.project`/`.classpath`/JDT prefs/`pyrightconfig.json` and the final Sync diagnostics; 8.2.0 also against the checked-in e2e goldens (`fixtures/*/expected/outputBase/{snapshot.json,files/*.golden}`). 9.3.3 ws-multilang: the recorded sync build fails in reality (rules_go uses `CcInfo`, removed in Bazel 9); both fail identically ("Bazel sync failed", same diagnostics, nothing kept). |
| Recorded v2.1 builds replayed through the engine thread give the same effect sequence (as events) | CI | `engine::engine_thread_replays_a_v21_build_identically` | **pass**: the e2e build of `//broken:{java,kotlin,cpp,go}` (8.2.0 recording, exit 1, compiler errors) through `build.start` → engine thread → `DaemonHostIo` → lanes vs. the v2.1 engine on `StdHostIo`: identical `[gleisdreieck]` log lines, build diagnostics, notifications, job outcome. Also `staged_builds_command_policy_and_consent` (`build.stage`, the §8.4 command policy, Untrusted/Denied). |
| Closure guard fires for a 20-target scope whose closure exceeds `largeRepoTargets` | CI | `t2::closure_guard_fires_for_a_20_target_scope_and_sync_anyway_overrides` | **pass**: 20 explicit targets, `largeRepoTargets` = closure − 1: `Outcome::TooLarge`, "Analysis scope too large … ≈ N targets (20 in scope)", no aspect build; a second automatic sync is still stopped; an interactive one ([Sync anyway]) runs. |
| OOM (exit 33 from fake-bazel) halves shards | CI | `t2::oom_halves_the_shard_and_the_rest` | **pass**: shard of 400 → exit 33 → two halves of ≤ 200 run next, later shards ≤ 200, one "Bazel ran out of memory" notification naming 200. |
| kill -9 of the daemon mid-T2 → restart offers Resume and continues at the shard | CI | `t2::kill_9_mid_t2_then_restart_offers_resume` (the daemon runs in a child process of the test binary, SIGKILLed after ≥ 2 committed shards; journal recovery as `serve` does) | **pass**: "Sync interrupted at shard k/n" [Resume → `sync`]; the next sync logs "resuming the interrupted sync at shard k" and builds only the labels not yet committed; the committed summaries are kept. Also `cancel_keeps_committed_shards_and_resume_continues` (`job.cancel` mid-sync). |
| Fallback-written model file → switch → daemon rewrite succeeds, and the reverse | CI | `engine::fallback_written_model_file_is_rewritten_by_the_daemon`, `engine::daemon_written_model_file_is_rewritten_by_the_fallback` | **pass** both ways, each with a control: without the other side's record the file is user-owned ("Language-server files were not updated", content kept); with `RootOpen.written` (forward) / `ModelWritten` recorded into the v2.1 `meta.written` (reverse) it is rewritten and no notification appears. |
| A configuration-affecting `sync_flags` entry downgrades `analysisOnOpen = auto` | CI | `t2::t3_on_demand_analysis_and_the_sync_flags_rule` | **pass**: `--define=x=1` → `analysis.hint` queues nothing and offers [Enable analysis] with the flags text; `off` → nothing; `auto` without it → queued, `AnalysisReady{files}`, aspect record and model updated; `analysis.enable` (labels). |
| R100k full-scope sync ≤ 60 s, daemon peak ≤ 512 MiB | CI (3×) + Ref | `perf::perf_t2_full_scope` (ignored; R100k `--profile realistic`, fake-bazel `infos: in-place`) | **pass**. Ref (`--profile daemon`, release fake): **7.9–9.9 s**, footprint peak **433–448 MiB**, RSS peak 483–496 MiB (3 runs; 98 489 scope targets, closure ≈ 101 840, 12–13 shards). CI (debug daemon + debug fake): 46.4 s (≤ 180), footprint 332 MiB. |
| 20 000-target scope in R1M-realistic: closure reported, ≤ 3 ms per closure target warm | Ref | §3 | **pass with caveats** (§3): real Bazel 0.24 ms / closure target warm (R100k realistic, closure 20 752); daemon side at R1M 0.08 ms / closure target (closure 19 814). |
| T3 on an analysed file ≤ 1.5 s | Ref | `real::ref_real_t3_multilang` (real Bazel 8.2.0) | **pass: 0.66–0.71 s** request → `AnalysisReady` (3 rounds; 400 ms coalescing window + 0.2 s aspect build). fake-bazel: 0.49 s. |
| An interrupted and requeued T2 shard costs ≤ 20 % of a fresh one (U-42) | Ref | `real::ref_real_requeued_shard` (real Bazel 8.2.0) | **not shown** (§3): the generated shards are too short to be preempted; open. |

Also: `t2_shards_commit_per_shard_and_clean_up` (one `AnalysisReady` per shard with growing `aspect_gen`, every scope
target has an aspect record, BEP files deleted, resume record cleared, first shard = `targetShardSize`, later ones
adaptive), `user_build_preempts_a_t2_shard` (P0 build behind a running shard: admitted after the 5 s wait + SIGINT,
the shard is requeued (first attempt exit 8) and the sync completes), `back_to_back_syncs_get_new_jobs`,
`index_sync_modes_are_forwarded`, `run_configs_scope_suggest_and_model_methods`; 30 unit tests in the modules.

Checks: `cargo fmt` (`rustfmt` on WP24b's files only), `cargo clippy -p gd-daemon --all-targets --no-deps` clean for
WP24b's files (the crate-wide `-D warnings` run currently stops at other packages' warnings in `src/index/` and
`src/query/`), `cargo test -p gd-daemon --lib --test sync`: all pass.

## 3. Ref measurements with real Bazel and at R1M

All with `cargo test --profile daemon -p gd-daemon --test sync -- --ignored <test> --nocapture`; real Bazel =
`/opt/homebrew/bin/bazel` (bazelisk, Bazel 8.2.0), output user root `/tmp/gd-v3-wp24b/out` (deleted afterwards).

| Measurement | Result |
|---|---|
| **20 000-target scope, real Bazel** (`real::ref_real_t2_t3`, `GD24B_REF_TARGETS=100000 GD24B_REF_SCOPE=20000 GD24B_REF_T3=0`, R100k `--profile realistic`, the first 1 999 packages) | closure reported **20 752** (scope 20 000 + ext nodes); T2 cold 11.8 s (incl. server start), **warm 4.9 s = 0.24 ms per closure target** (budget 3 ms). Caveat: the generator's custom rules (`lib`/`bin`/`my_test`) are analysed and the aspect traverses them, but the IntelliJ aspect writes no info files for them (0 info files), so info parsing is not in this number; the R100k fake-bazel run (§2) measures that side: ≈ 0.08 ms per target. Bazel loads only the closure's packages, so R1M vs R100k changes the daemon side only (next row). |
| **20 000-target scope at R1M, daemon side** (`perf::perf_scope_and_closure_r1m`, R1M bare NDJSON, 1 M-target store) | scope 19 410 targets of 1 999 packages: `scope::compute` **1.54 s** cold and warm (WP21's `scope_iter` matches every package against the 1 999 directory patterns), closure **19 814**, `closure_size` 5 ms, `closure_topo` 7 ms — together 0.08 ms per closure target. |
| **T3 on an analysed file, real Bazel** (`real::ref_real_t3_multilang`, ws-multilang, `kotlin/` outside the view, T2 of the rest first) | request → `AnalysisReady` **0.66 / 0.66 / 0.71 s** (budget 1.5 s): 400 ms coalescing window + 0.2 s aspect build (5 info files). T2 of the fixture: 23.9 s cold. |
| **U-42: interrupted + requeued shard ≤ 20 % of a fresh one** (`real::ref_real_requeued_shard`, R100k realistic, ≈ 10 000-target shards) | **not shown.** A fresh shard of the generated rules takes only 3.4–3.7 s, below the 5 s P0 preemption rule, so the scheduler never preempts it (a P0 command simply runs first). Interrupting at 60 % with SIGINT (`job.cancel`, the same signal path) and resuming gave 10.4 s for the requeued work vs 3.4 s fresh (ratio 3.1), but the resumed run was cut into 5 shards of ≈ 2 s fixed cost each, so it does not isolate Skyframe's reuse of completed analysis. Needs a workspace whose shards take ≥ 10 s with rules the aspect understands (open issue, §5). |

R100k full-scope runs (fake-bazel, §2): `GD_FAKE_BAZEL=<release fake> ... perf_t2_full_scope` (the first run builds the
store and is discarded; 3 measured runs).

## 4. Memory notes (R100k)

- Summaries are committed per shard and **not** kept in memory during the shards; the model step reads them back
  from the store (≈ 2–4 KiB each in memory; keeping them cost ≈ 400 MiB at R100k and put the peak at ≈ 800 MiB).
- During the shards the RSS grows ≈ 3 KiB per parsed info file although nothing is kept: freed allocations of the
  parser threads that macOS returns only under memory pressure (seen dropping back mid-run). The footprint
  (`phys_footprint_peak`, as WP21 measured) is ≈ 50 MiB below the RSS; the perf test asserts on it.
- WP21's aspect-segment compaction holds all live records in memory while it rewrites (`aspect.rs` `compact`): with
  repeated full syncs it adds ≈ 80 MiB transiently at R100k (open issue for WP21).

## 5. Deviations and open issues

- Store writer: T2/T3 commit through `sync::IndexAccess`; WP23's indexer owns the store writer but has no
  `put_aspect` yet → integrator/WP23 (IFACE-CHANGES). `LocalIndex` serves the tests.
- `DaemonInfo.runs_dir` is empty (WP22); it must be `runs::runs_dir(state)` for WP26's run BEP paths.
- `config::DaemonSettings` parses `analysisOnOpen = off` as `Auto` (WP22); WP24b parses the wire value itself.
- `MAX_PACKAGE_READS` (2 000) is not lifted: `gd_sync::model::package_reads_needed` has no parameter (gd-sync is not
  WP24b's); same result as v2.1.
- Engine builds in daemon mode have no T1 index inside gd-engine, so build failure notes without a console
  `ERROR: <BUILD>:line` location are logged instead of placed on the BUILD file (compiler/console diagnostics are
  unaffected).
- Extension callbacks read small files on first use (`meta.json`, the resume header) on the dispatcher thread.
- U-42 (§3) is not measured conclusively; also the adaptive shard size of a *resumed* sync (5 shards for one
  10 000-target scope) should be looked at with that measurement.
- At R1M, WP21's `Snapshot::scope_iter` takes 1.5 s for a 2 000-directory view (patterns × packages); fine for T2,
  worth an index for T3/`scope.suggest` on huge views (WP21).
- Not wired in `main.rs` yet (integrator, see IFACE-CHANGES).

## 6. Independent verification (2026-12-07)

Re-run by the verifier on the same machine (other packages building concurrently): `scripts/check.sh gd-daemon` OK
(fmt, clippy `-D warnings`, 147 unit + 21 `sync` tests). R100k full scope (release, release fake): 6.6–10.6 s, footprint
416–445 MiB, RSS 467–490 MiB (5 runs); debug: 27.7 s, footprint 444 MiB. Real Bazel 8.2.0: T3 0.69–0.71 s; 20 000-target
scope of R100k-realistic: closure 20 026, warm 4.6 s = 0.23 ms per closure target (info files: same caveat as §3).
R1M daemon side: scope 19 410, closure 19 814, `scope::compute` 1.44 s, closure 4 ms, topo 6 ms. U-42 not re-run.

Fixes made during verification (tests added where noted):
- `run.bep_poll`: a BEP line longer than one 16 MiB read (the `pattern`/`expanded` event at ≈ 1 M targets) left
  `next` unchanged forever; it is now stepped over. Pages are bounded by the request's reply limit for results **and**
  diagnostics (before: results could overshoot by one test.xml and diagnostics were unbounded → `TooLarge` on every
  retry); a single oversized result is sent without its parsed XML (`runs.rs` tests).
- T3: `job.cancel` (and the root closing) only took effect between batches; the running aspect build is now interrupted
  (SIGINT) once all coalesced requests are cancelled (`t2::cancelling_t3_interrupts_its_build`: 21.7 s before, < 2 s now).
- `scope::compute` no longer keeps every label of a huge scope nor joins them for the key (streamed fnv, same key):
  R1M `//...` → +19 MiB instead of +68 MiB for the labels alone (+≈ 45 MiB for the joined copy before); ×5 at R5M
  (`perf_scope_whole_repo_r1m`). Labels are materialised only when the sync really starts.
- `analysis.hint`: the scope bitset (`scope_iter`, 1.4 s at R1M for a 2 000-directory view) is cached per root and
  index generation instead of recomputed on every focus change.
- Finished jobs' logs: at most 32 MiB in total (64 × 8 MiB rings could reach 512 MiB); duplicate `finish` ignored.
- `build.stage`: at most 8 open stages and 8 MiB of patterns per stage per session.
- The engine thread cancels a build whose submitter already timed out (the client had been told it did not start).
- The BEP of a running command is tailed every 100 ms even while stderr is busy (before: only when the channel was
  idle for 100 ms).
- `sync.start`/`analysis.*` check the root's `sync_flags` with the §8.4 policy (`check_user_flags`).
- Resume-record counters use saturating arithmetic (a corrupt record cannot overflow).

Open (not fixed here): T2 model step holds every summary of the scope in memory (≈ 3 KiB per target: R100k peak
≈ 440 MiB footprint, so a 150 k+ target scope exceeds 512 MiB); `runconfigs.list` recomputes over all runnable
targets on every new aspect generation without a deadline check (not measured at R1M); U-42.
