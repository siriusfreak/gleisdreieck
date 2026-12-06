# Review: DESIGN-v3-daemon.md — scale realism (1 M / 5 M targets)

Reviewer lens: will the v3 daemon really handle 1 M and 5 M targets? Covered: Bazel query and aspect costs, index build
time, disk, incremental updates, memory, worst cases (huge packages, macros that generate 100 k targets, deep external
repos), and Bazel server lock contention with the user's own builds.
Reviewed: `docs/DESIGN-v3-daemon.md` (v3.0, 1 750 lines), checked against `docs/research/scale-millions.md`, `docs/DESIGN.md`
v2.1 and `crates/gd-bazel-cli/src/builders.rs`. No code or `_ref` files were changed.

## 0. New measurements made for this review

Machine: Apple Silicon, 10 cores, 64 GiB, Bazel 8.2.0. Workspace: the existing synthetic `/tmp/gd-scale/ws1m`
(50 000 packages × 20 targets, no globs, no source files on disk). Every run used a **private** `--output_base` under
`/tmp/gd-review-scale/`, so the shared default server was not touched. The servers were shut down afterwards and their
output bases deleted. My builds had re-pointed ws1m's `bazel-*` convenience symlinks; I restored them (see R-1).

| # | Measurement | Result |
|---|---|---|
| R-1 | One-package query `//pkgs/g000/p0000N:all`, warm server, **before** loading the repo | **0.10–0.11 s** |
| R-2 | Load the whole repo: `kind(rule, //pkgs/...)`, `label_kind`, `--order_output=no` | 6.38 s; heap after GC **28 → 562 MB** |
| R-3 | Same one-package query **after** R-2, server otherwise idle | **0.71–0.75 s** (7×); `bazel info` 0.12 → 0.25 s |
| R-4 | Same as R-2 in a fresh output base with `--notrack_incremental_state --nokeep_state_after_build` | 7.26 s (+14 %); heap after GC **72 MB**; next one-package query **0.14 s** |
| R-5 | On a server holding a user build: query with `--notrack_incremental_state`, then rebuild the same target | Graph wiped: "15 packages loaded, 138 targets configured" (was 0/0) |
| R-6 | `--noblock_for_lock` against a running server, then against a busy one | No server restart (same pid); busy → **exit 9** "Another command … Exiting immediately" |
| R-7 | Alternate a user build with v2.1 sync flags (`--keep_going --norun_validations --skip_incompatible_explicit_targets`, `--aspects/--output_groups`) | No analysis-cache discard |
| R-8 | Alternate a user build with a config flag (`--define=x=1`, an example of user `sync_flags`) | "Build option --define has changed, **discarding analysis cache**", in both directions |
| R-9 | One macro-generated package with **100 000 targets** (`/tmp/gd-review-scale/huge`); T1 query flags, `streamed_jsonproto` | Re-query after a BUILD edit **2.3 s**, **79 MB** of output (795 B/target) |
| R-10 | Build with a different `--output_base` | Re-points the workspace's `bazel-bin/out/testlogs/<ws>` symlinks to that output base |

---

## 1. Issues (most severe first)

### 1. [blocker] Full T1 on the main output base loads the whole repository into the user's Bazel server: every user command gets slower, and 5 M runs out of memory

**Where:** §5.3.6 (`queryServer = auto` picks `separate` only "when the last T1 count was > 2 000 000 or heap > 70 %"),
§5.3.5, §3.7 (T1 OOM → "halve and retry"), §1.4.

**Evidence:**
- Bazel keeps every loaded package in Skyframe between commands. After one full load of the synthetic 1 M repo, the
  user's server holds 562 MB more heap (R-2). Every later command costs 0.71 s instead of 0.10 s (R-3); that includes
  the user's terminal builds and our own lazy/delta queries.
- ws1m has no globs and no files on disk. A real repo also loads a node for every globbed directory, and Bazel checks
  all of them on every command, so the tax will be larger [E].
- At 5 M real targets the design expects 8–15 GB of loading heap (§1.4, scale-millions §8). On the reference 32 GiB
  machine the JVM default `-Xmx` is 25 % of RAM, which is 8 GiB (64 GiB gave 17 179 MB in R-2). So a full T1 OOMs partway
  through.
- The T1 OOM rule (halve and retry) cannot help, because the heap is cumulative across shards and not tied to shard
  size. The shards halve down to single packages and all of them fail.
- `auto` switches to `separate` only after a first full T1 has already loaded more than 2 M targets into the user's
  server.

**Fix (exact):**
1. Change §5.3.6. `auto` = `separate` **before** the first full T1 when the T0 package count is above 10 000 (about
   200 k targets), or when the last T1 count was above 200 000. `main` otherwise.
2. Run every qob command with `--output_base=<state>/qob --max_idle_secs=600`, plus the command flags
   `--notrack_incremental_state --nokeep_state_after_build` (R-4: 72 MB heap, 0.14 s per command, +14 % time). Add
   `--host_jvm_args=-Xmx<qobHeapMiB>` (new `daemon.toml` key; default `min(25 % RAM, 8 GiB)`).
3. Never send those two flags to the main output base. R-5 shows they wipe the user's analysis graph. Add a unit test in
   `gd_bazel_cli::index_query` that fails if they are combined with the main output base.
4. qob runs only `query` and `info`, never `build`. A build in another output base re-points the user's `bazel-*`
   symlinks (R-10). Assert this in `security/argv.rs`.
5. T1 exit 33 → `bazel --output_base=qob shutdown`, then retry the **same** shard once. Halving is only for exit 2/7
   with packages that cannot be attributed (issue 14).
6. In `sched.rs`, run the heap probe after **every** T1 shard in qob. If the heap is above 70 %, shut down qob (this is
   cheap, since qob holds no user state).
7. Document the qob cost in §5.3.6. External repos are materialised a second time (downloads are shared through the
   repository cache, but repository rules such as pip/npm/go_repository run again). The first qob start is a visible
   background job ("Preparing index server…"). Add U-41: measure the first qob start on a real bzlmod monorepo.
8. Re-state the §1.4 T1 budgets as qob numbers, and add a budget: "user's main-server per-command overhead added by
   the daemon ≤ 50 ms after full T1".

### 2. [blocker] T2 cost is set by the dependency closure, not the scope, but the guards and budgets look only at the scope; T2 shards build jars and cannot be preempted

**Where:** §5.4.3 (`largeRepoTargets` compares the **scope** size), §1.4 ("T2 scoped sync of a 100 000-target scope
(R100k synthetic) ≤ 60 s"), §5.3.2 ("T2 shards are never preempted … 3–7 s"), §5.8 (aspect index "≤ 400 k").

**Evidence:**
- The aspect propagates along `deps` (`attr_aspects`), so Bazel analyses the whole transitive closure (scale-millions
  §3.2 caveat). In a monorepo, a 20 000-target `directories:` scope commonly closes over a large share of the repo.
  That is close to the whole-repo case: 224 s and 9.8 GB synthetic, 20–50 GB real (scale-millions §1.3).
- The R100k budget measures a whole repo of 100 k targets, where scope equals closure, so it cannot represent "small
  scope in a 1 M repo".
- v2.1 sync builds the `intellij-build` output group (`builders.rs:222-226`, tests.rs:481), so T2 compiles jars and
  generated sources. A shard then takes minutes when cold, not 3–7 s.
- Because T2 shards are not preemptible, T3 ("≤ 1.5 s"), IDE-launched builds and MCP queries (all P0) wait for
  minutes.

**Fix (exact):**
1. Add `Snapshot::closure_size(roots: &[TargetId], depth: Option<u32>, cap: u64, t) -> (u64, bool /*capped*/)`, a BFS
   over `deps.csr` that honours `import_depth`.
2. In §5.4.3, apply `largeRepoTargets` to the **closure**. The notify text becomes "This scope analyses ≈ N targets
   (M in scope). …" with [Reduce import_depth] [Sync anyway].
3. Order shards dependencies-first: topological order of the closure from the CSR, so later shards hit the analysis
   cache.
4. Make T2 shards preemptible. When a P0 job has waited ≥ 5 s: SIGINT, requeue the same shard, and resume. Skyframe
   keeps completed nodes after an interrupt [E]; verify this as U-42 in WP24b.
5. Size shards adaptively. Start at `targetShardSize`, then scale so the measured wall time of the previous shard
   approaches 5 s (clamp 100–10 000).
6. Size the aspect index (§5.8) by closure. Drop the "≤ 400 k" bound, or make it a cap that triggers a scope warning.
7. Replace the R100k budget with "20 k scope in R1M (generator: deps to earlier packages), closure measured and
   reported". The acceptance is on wall time per **closure** target.

### 3. [major] Lock scheduling: P1 lazy/delta work blocks behind the user's builds, P1 cannot preempt P2, and the "≤ 1 s incremental" budget ignores both

**Where:** §5.3.2, §5.3.3 ("P0/P1 jobs wait for the lock"), §1.4 ("T1 incremental … ≤ 1 s after the 2 s debounce").

**Evidence:**
- A terminal `bazel build` of 10–20 minutes, or `ibazel`, holds the main lock. A waiting P1 job then stops the single
  workspace queue: lazy fills, deltas and T3 all stall, and newly opened packages stay `HINT`/`Unknown` for the whole
  build.
- P1 can sit behind a running P2 T1 shard (≤ 5 s, more when cold), because only P0 preempts.
- The per-command floor is 0.71 s at a loaded 1 M graph (R-3). Real graphs make it worse [E], so ≤ 1 s is not reachable
  at 5 M even when the server is idle.

**Fix (exact):**
1. Start every P1 query with `--noblock_for_lock` (R-6: exit 9 at once, no server restart). On exit 9, when qob is
   enabled, run it in qob; otherwise park the job, keep the queue moving for jobs that do not need the main server, and
   show "waiting for Bazel (pid N)".
2. P1 preempts a running P2 **T1** shard after 500 ms (shards are idempotent).
3. Leave a 250 ms gap between consecutive P2 commands, so that an external client blocked in `flock` gets the lock.
4. §1.4: qualify the incremental budgets as "main lock free, qob or idle main server". Add "incremental at 5 M ≤ 2 s
   (qob)".

### 4. [major] Daemon actions that throw away the user's Bazel state: automatic `bazel shutdown`, and `sync_flags` that discard the analysis cache on every T3

**Where:** §5.3.5 (`allowBazelShutdown` default `true`), §5.4.4 (`analysisOnOpen=auto`), v2.1 `sync_flags` in the sync
argv (`builders.rs:172`).

**Evidence:**
- `bazel shutdown` on the main server destroys the user's analysis cache and in-memory state, so their next build
  re-analyses everything, which takes minutes at 1 M. The guard "no P0/P1 queued" cannot see the user's terminal.
- R-8: a config flag in `sync_flags` (for example `--define`) discards the analysis cache **in both directions**. With
  T3 on every file open, the user's analysis cache is discarded on every alternation. R-7 shows that the built-in v2.1
  sync flags are safe; only user-supplied config flags trigger it.

**Fix (exact):**
1. Default `allowBazelShutdown` to `ask` (enum `never|ask|always`). Automatic shutdown applies only to qob.
2. In gd-bazelrc/gd-engine, classify `sync_flags` as "configuration-affecting" when they are not in an allowlist
   (`--keep_going`, `--build_tag_filters`, `--output_groups`, `--aspects`, `--norun_validations`,
   `--skip_incompatible_explicit_targets`, UI/BEP flags). If any are present, T3 is never automatic: `ask` with the text
   "Your sync flags differ from your build flags; each analysis discards Bazel's analysis cache".
3. The process reader scans stderr for `discarding analysis cache` and sends one `Notify` per root and session that
   names the flag.

### 5. [major] Overlay vs. base race: edits during a full T1 are lost or overwritten, resume deletes its own runs, and partial preempted shards duplicate records

**Where:** §5.4.2 ("served until the new MANIFEST is committed", "shard cursor persisted … resumes"), §5.6.4,
§3.7 ("deletes `index/tmp-*`"), §5.3.2 (P2 shards "interrupted … requeued").

**Evidence:**
- A full T1 runs for minutes (5 M cold: ≤ 5 min). The design does not say what happens to the overlay when the new
  base commits.
  - If the log is truncated, a delta that arrived after its package's shard ran is lost, and the package stays stale
    until it is edited again.
  - If the log is kept, older overlay records hide fresher base data.
- Lazy commits made before the first base exists go to the overlay. After 2 000 packages this starts a compaction (a
  full rewrite) **while** the full T1 builds a base, so two external sorts run at once and peak memory doubles beyond
  §5.8.
- Resume reads the shard cursor in `jobs/t1.json`, but the spilled runs of shards 0..k-1 live in `tmp-*`, which open
  deletes.
- A SIGINT-preempted shard has already streamed part of its records into the run buffer; the requeued shard writes
  them again.

**Fix (exact):**
1. Give each package a `query_seq: u64`, assigned when its query starts and stored in `PkgRow` (replace `queried_s`)
   and in `PackageDelta`.
2. Commit rule: after a base commits, keep exactly the overlay records with `query_seq > base.query_seq(pkg)`, and
   rewrite `overlay.log` with them (atomically, next to the MANIFEST commit).
3. `needs_compaction()` returns false while a `BaseBuilder` is open.
4. Store in-progress runs in `index/build-<g>/` (not `tmp-*`), listed in `jobs/t1.json`. Open deletes only directories
   not referenced there.
5. Tag records with `(shard, attempt)`. The merge drops attempts that never reached `shard_done`.
6. Add a WP21 failpoint test: an edit during a full T1 survives the commit.

### 6. [major] Huge packages (one macro, 100 k targets) break the delta budget, the overlay size model and compaction

**Where:** §5.5.3, §5.6.4 (`Replace(PackageRecord)`, compaction at 10 % / 50 MB / 2 000 packages), §5.8 (overlay
≤ 50 MB), §1.4.

**Evidence:**
- R-9: each save of that BUILD file costs a 2.3 s query and 79 MB of output.
  - The `Replace` record carries the whole package (tens of MB). Its resident `PackageBlock` plus the reverse-edge
    `HashMap` (100 k × 8 deps) take more than 50 MB.
  - So one or two saves trigger a **full** compaction: rewrite the entire base (≈ 2 GB at 5 M) with the +600 MiB peak.
- Packages like this exist in real monorepos: generated test-per-file packages, third_party aggregates. The generator
  has no such case.

**Fix (exact):**
1. Delta by target. For packages with more than 5 000 targets, diff the new records against the old ones by
   `(name, fnv1a64(record))` and append `PackageDelta::Patch { pkg, upserts, removes }`.
2. Count compaction thresholds in **changed targets**, not record bytes. Limit compaction to one per 10 minutes unless
   a hard cap (256 MB) is exceeded.
3. Partition the base by package range: about 64 range segments, each with its own `targets.hot`/CSR slice. Compaction
   then rewrites only the partitions with overlay entries.
4. Debounce deltas of packages above 5 000 targets for 10 s, and mark the package `STALE` in the meantime.
5. Add `--huge-package 100000` to `gen-scale`. WP23 acceptance: a save of that package gives `IndexChanged` in ≤ 5 s,
   the overlay grows ≤ 2 MB per save, and no full compaction runs.

### 7. [major] Full re-index triggers are too coarse for the real change rate (pulls, lockfile, `.bazelrc`, widely loaded `.bzl`)

**Where:** §5.5.2 (`MODULE.bazel(.lock)`, `.bazelrc`, … → `Full`; > 2 000 affected packages → `Full`), §5.5.3.

**Evidence:**
- In an active monorepo `MODULE.bazel.lock` changes on most pulls. Editing a core macro `.bzl` affects nearly every
  package, and a branch switch affects thousands of BUILD files.
- Each `Full` is a complete T1: 1–2 minutes real at 1 M, 5–25 minutes at 5 M. It also reloads the whole graph, and on
  the main server that adds the issue 1 tax.
- 2 000 is an absolute limit, so at 5 M (250 k packages) re-querying 5 000 packages (≈ 100 k targets, ~10 s) would be
  20× cheaper than `Full`.

**Fix (exact):**
1. `FullReason::TooManyPackages` applies only when affected packages are more than 20 % of all packages.
2. `.bazelrc` changes: diff the parsed options (gd-bazelrc). Only loading-relevant options under `common`/`query`/`build`
   force a re-index: `--deleted_packages`, `--package_path`, `--enable_bzlmod`/`--enable_workspace`, `--repo_env`,
   `--incompatible_*`. Everything else is a no-op.
3. `MODULE.bazel.lock`: diff the per-repo specs. The affected set is the packages whose T0 loads reference a changed
   repo, plus packages with edges into that repo's ext ids. Only a changed root `MODULE.bazel` gives `Full`.
4. `Full` itself becomes "mark all `STALE`, then re-query in priority order (open files, then the project view, then
   the rest)" over the overlay and compaction. It does not rebuild from scratch.
5. A `.bzl` that is dirty in an open editor is not reindexed until it has been saved and unchanged for 10 s.

### 8. [major] Change detection has gaps (no source-file events) and the startup `git status` does not scale

**Where:** §5.5.1, §5.5.2 ("a created/deleted source file marks its owning package `STALE`"), v2.1 `DESIGN.md:1661`
(subscription globs are BUILD/.bzl/config only).

**Evidence:**
- The plugin never subscribes to source files, so the §5.5.2 rule for created and deleted sources has no input. New
  files matched by `glob()` get no owners (no gutter, no T3) until their BUILD file is edited.
- The design also has no defence against host watcher overflow at 4–20 M files.
- Startup runs `git … -c core.fsmonitor=false status --untracked-files=normal` over the whole tree. With fsmonitor off,
  git lstats every index entry (4–20 M) and walks all untracked directories: tens of seconds warm, minutes cold [E].

**Fix (exact):**
1. Subscribe a second path set for creation and deletion of source files. Use the extensions seen in T1 `srcs` (top
   32, sent by the daemon in `RootState`) and ignore `.bazelignore` and dot-dirs. Forward to the daemon only
   `Created`/`Deleted`. The daemon coalesces them per package with a 10 s debounce.
2. Add a periodic reconciliation while the daemon is idle: every 10 minutes a stat sweep of BUILD/`.bzl` (250 k stats
   ≈ 3 s, at background priority). When `.git/HEAD` or the ref it points to changes (mtime check), run `git diff
   --name-only old new`.
3. git argv:
   - Keep `core.fsmonitor=false` only when the repository's value is a hook path. When it is boolean `true` (builtin
     daemon, no external command), allow it.
   - Add pathspecs `-- ':(glob)**/BUILD' ':(glob)**/BUILD.bazel' ':(glob)**/*.bzl' MODULE.bazel …`, so the index refresh
     is limited to those paths [E; verify in WP23 on a 1 M-file checkout, target ≤ 3 s].

### 9. [major] Editor caches and cursors use the global generation, which changes every few seconds at scale

**Where:** §6.4 ("Every reply carries `g`: entries of older generations are dropped lazily"), §4.9 ("a cursor from an
older generation restarts at the first page"), §5.4.2/5.4.3 (a commit per lazy batch, per delta and per T2 shard),
`put_aspect` returns a `Generation`.

**Evidence:**
- During the initial lazy fill, background T2 (a commit every few seconds per shard) and normal editing, `gen` moves
  continuously.
- Dropping every cache entry with an older `gen` contradicts "`IndexChanged{Packages}` evicts exactly those packages",
  and it turns most editor calls into misses. Gutters and diagnostics then flicker between known and *unknown*.
- Paged views (targets tree, 4-page search, run-config export) restart with `restarted: true` instead of finishing.

**Fix (exact):**
1. Cache validity is per package. Replies carry `pkg_gen` for the packages they touched, and the only eviction is
   `IndexChanged{Packages|All}`.
2. Aspect commits bump a separate `aspect_gen` and never change T1 `gen`.
3. A cursor pins its `Arc<Snapshot>` in a per-session table (TTL 60 s, ≤ 8 pinned snapshots per daemon, oldest evicted
   → `restarted`).
4. WP25 test: with a commit every 500 ms, an editor hit-rate of 95 % or more on a 1 000-call replay.

### 10. [major] Git worktrees multiply everything: one daemon, index, T1 and query server per worktree

**Where:** D23 (one daemon per canonical workspace root), §3.2 (`w12` from `realpath`), D24 (import is "Later").

**Evidence:** large-monorepo users routinely keep 3–5 worktrees. Each one gets:
- its own daemon (≤ 768 MiB steady at 5 M),
- its own full T1 (5 minutes cold at 5 M, with the issue 1 Bazel cost),
- its own ≈ 2 GB index,
- with qob, its own second JVM.

**Fix (exact):**
1. When a new workspace has no index, run `git rev-parse --git-common-dir`. If another state directory records the same
   common dir and its own commit C, copy that base (the format is already portable, D24) and apply the delta
   `C..HEAD` (§5.5.1 step 2). This moves D24 import from "Later" to M4 for local sources only.
2. Add a per-user registry `~/.cache/gleisdreieck/daemons.json`. With more than 3 live daemons, idle exit for the
   least recently used one drops to 5 minutes.

### 11. [major] BEP and query readers silently drop long lines other than `pattern`

**Where:** §5.7 (`BepTail::new(max_line = 1 MiB)`: "Lines longer than `max_line` are skipped"); the T1 query reader has
no stated line policy.

**Evidence:**
- Only the `pattern`/`expanded` event is known to be huge, about 55 MB at 1 M.
- A `namedSetOfFiles` with many direct files, or a `targetCompleted` for a target with huge outputs, can exceed 1 MiB.
  Skipping one breaks the named-set graph, and the info files of those targets disappear from the model without any
  error.
- In `streamed_jsonproto`, a target whose `srcs` glob matches 50 k files is one multi-MB line.

**Fix (exact):**
1. `BepTail::new(skip_kinds: &[&str], max_line: usize)`. Skip without materialising only `pattern`, `expanded`,
   `progress`, `structuredCommandLine`, `unstructuredCommandLine` and `optionsParsed`. Natively, materialise any other
   kind up to 64 MiB.
2. Beyond that limit, mark the job `Partial` with "N BEP events exceeded 64 MiB".
3. The T1 reader uses the same 64 MiB limit per line. Beyond it, mark the package `PKG_FAILED` with reason `too_large`.
4. WP24a test: a 3 MiB `namedSetOfFiles` line must yield its files.

### 12. [major] The acceptance benchmarks cannot see the real cost drivers, yet §1.4 is called normative

**Where:** §1.4, §12.3 (`gen-scale`: sources and globs only with `--with-sources`, defaults without them), WP21/WP23
acceptance on generated R1M, U-33.

**Evidence:**
- Every R1M/R5M number traces back to a repo with no globs, no files, 22 B labels and three trivial rules (scale-millions
  §1.1). The gaps that matter (issues 1, 2, 6, 8) are invisible there: the per-command Skyframe tax over globbed
  directories, closure-heavy analysis, huge packages, `select()`, toolchain implicit deps, and external repos.
- CI will go green while real repos miss the budgets by 2–5× (the design's own U-33 range).

**Fix (exact):**
1. `gen-scale` perf profile `--profile realistic` (the default for `perf-daemon.sh`): `--with-sources`,
   `--glob-ratio 0.5`, `--huge-package 100000`, `--select-ratio 0.1`, `--ext-repos 50 --ext-targets 20000`, deps to
   earlier packages giving a measured closure ratio, 50 B labels.
2. Record the main-server per-command overhead (R-3 method) as a §1.4 metric.
3. Mark §1.4 "provisional" until U-33 has been measured on one real open-source monorepo. The architect re-baselines
   before `iface-v3` freezes WP23/WP24b acceptance.

### 13. [major] Edge resolution while building a base at 5 M is underspecified and probably misses the 120 s / 1.5 GiB targets; reverse edges of external labels cannot be represented

**Where:** §5.6.3 ("CSR built from label → id lookups of the merged package table … `rdeps` by a second counting
pass"), §5.6.1 (`deps.csr` offsets `u32[N+1]`, `ext.seg` ids ≥ N), §5.8 ("+ ≈ 600 MiB").

**Evidence:**
- 5 M × 8 deps = 40 M label lookups. Each is a binary search over 250 k package-block keys, a front-coded block decode
  and a name search. At 2–4 µs each that is 80–160 s on one thread [E], against WP21's "R5M build ≤ 120 s".
- The forward edge array (160 MB) and the reverse edge array (160 MB) are not in the §5.8 peak. Peak = old snapshot
  (~600) + 2 × 128 MiB runs + new resident arrays (225) + 320 ≈ 1.4 GiB, before any concurrent compaction (issue 5).
- With offsets sized N+1, the reverse edges of `ext` ids ("who uses `@maven//:guava`") are unanswerable.

**Fix (exact):**
1. Resolve edges with an external sort-merge join. Emit `(dst_label, src_id, kind)` records, sort them by `dst_label`
   in runs, merge-join them against the sorted label → id stream from the target merge, and assign unmatched labels to
   ext ids in the same pass. Partition by `hash(dst_pkg)` across `cores − 2` threads.
2. Size `rdeps.csr` offsets to `N + N_ext + 1`.
3. Add "edge arrays" as a row of §5.8, and assert in WP21 that peak RSS at R5M is ≤ 1.5 GiB **with** an old snapshot
   served.

### 14. [minor] T0's package list is not Bazel's package list, and full T1 is built from it

**Where:** §5.4.1 ("does not follow symlinks to directories"), §5.4.2 (shards = T0 packages; `exit 2/7` → halve down to
single packages), `- "//<prefix>.bazelbsp/..."`.

**Evidence:**
- Bazel's recursive patterns follow symlinked directories and honour `--deleted_packages` from `.bazelrc` [D/E]. T0
  does neither, so full T1 silently omits or invents packages.
- One unknown package makes `set(//x:all …)` fail as a whole, and the halving cascade then costs about 12 extra
  invocations of ≥ 0.7 s each (R-3) per bad shard.
- `.bazelbsp` is subtracted in the query but not excluded in the T0 skip list.

**Fix (exact):**
1. Full T1 starts with `bazel query //... --output=package --keep_going --order_output=no` in qob (1.72 s at 1 M,
   scale-millions §1.2). That list is authoritative; T0 only sets the order. Log the differences from T0.
2. Classify `no such package '…'` and `ERROR: <path>/BUILD…` lines into `PKG_FAILED` without halving. Halve only when
   errors cannot be attributed.
3. Add `<prefix>.bazelbsp` to the T0 skip list and drop the query subtraction.

### 15. [minor] `EdgeKind` has 5 variants, but CSR edges reserve 2 bits for the kind

**Where:** §5.6.1 ("edge kind in the top 2 bits") vs. §4.10 `enum EdgeKind { Compile, Runtime, Data, Exports, Other }`.

**Evidence:** 5 > 2² — the format cannot store `Other`, or it aliases two kinds.

**Fix (exact):** use the top 3 bits (ids < 2²⁹ = 536 M, still ≫ 5 M + ext), or a parallel `u8` kind array. Bump the
`format` constant.

### 16. [minor] O(N) materialisations remain: run-config cache, `labels_in_scope`, `iter_runnable`

**Where:** §5.10 (run configs "cached per (root, generation, settings hash)"), §5.6.7
(`labels_in_scope(...) -> Vec<String>`).

**Evidence:**
- About 30 % of targets are runnable: 300 k at 1 M, 1.5 M at 5 M. ConfigSpecs at ~500 B each come to 150–750 MB, which
  is not in §5.8, and they are recomputed after every `gen` change.
- The plugin can consume at most 4 × 300 of them.
- "Sync anyway" at 5 M puts 5 M `String`s (≈ 400 MB) in one `Vec`.

**Fix (exact):**
1. `runconfigs.list` computes the top `max_run_configs` (≤ 1 200) by the v2.1 sort key with a bounded heap,
   scope-first, and caches only those.
2. `labels_in_scope` becomes `scope_iter(&self, patterns) -> impl Iterator<Item = TargetId>`, which feeds
   `batch_labels` directly.

### 17. [minor] No disk budget: per-shard BEP, append-only aspect segments, qob, rebuild peak

**Where:** §5.6.1, §5.4.3, §5.3.6, §1.4 (only "Index on disk (T0+T1)").

**Evidence:**
- About 19 MB of BEP JSON per 10 k-target shard (scale-millions §1.3), so roughly 1 GB per full T2 over a 500 k
  closure.
- `aspect/ai-*.seg` only grows, by the full T2 size on each re-sync.
- Rebuild peak = old base + new base + runs ≈ 3× the index (≈ 6 GB at 5 M).
- qob output base: several GB.

**Fix (exact):**
1. Delete `bep/t2-<n>.json` after the shard commits; keep the last failed one.
2. Compact aspect segments when live/total < 50 %.
3. Add `disk_budget_gb` to `daemon.toml` (default 10), report it in `IndexStats.disk_bytes`, and warn in the status
   tooltip at 80 %.
4. Add an "on-disk peak during full T1" row to §1.4.

### 18. [minor] CPU contention: background threads and Bazel compete with the editor p99 budgets

**Where:** §5.2 (T0 walk, indexer, compaction and info pool use all cores), §1.4 ("Editor-class request under
concurrent T1 indexing p99 ≤ 3 ms").

**Evidence:** during loading and analysis, Bazel's JVM saturates all cores. The daemon's own sort and parse threads add
to that, and the IDE and language servers index at the same time. The p99 numbers are only specified for an idle
machine.

**Fix (exact):**
1. Background threads (T0, indexer, store writer during compaction, info pool) set `QOS_CLASS_UTILITY` on macOS and
   `setpriority(PRIO_PROCESS, tid, 10)` on Linux, through `libc` in `sys/`.
2. Start the qob server under `nice` (never the main server).
3. WP27 measures the §1.4 p99 numbers while a T2 shard runs.

### 19. [minor] Search at 5 M: short queries and per-keystroke requests

**Where:** §5.6.6 (`memchr2` on the first byte, then verify), §5.2 (`thread::scope` per request), §4.7 (`cancel`
optional).

**Evidence:**
- For 1–2 character queries almost every byte is a candidate, so verification dominates.
- Search Everywhere issues a request per keystroke, and superseded searches keep using all `cores − 2` threads unless
  the plugin cancels them. Concurrent searches then multiply the threads.

**Fix (exact):**
1. Normative client rule: a new `target.search` from the same view cancels the previous id.
2. The server keeps only the newest pending search per session.
3. Queries of 1 byte run prefix-only over names, and 2 bytes run prefix plus word-boundary.
4. Use a persistent search pool of `cores − 2` threads instead of `thread::scope` per request.
5. The WP21 bench uses a query mix of 1–12 bytes.

### 20. [minor] `graph.edges` with depth ≤ 3 on hub targets

**Where:** §4.9 #23, §5.6.6.

**Evidence:** the rdeps of a base library at depth 3 cover most of the repo: 40 M edges at 5 M, read through a 192 MiB
block cache. Each page recomputes the BFS.

**Fix (exact):** cap visits at 100 k nodes and set `Page.total = None` plus `truncated`. Keep the BFS frontier in a
server-side cursor (the pinned snapshot from issue 9).

### 21. [minor] On-demand external repo indexing can start large fetches from an editor keystroke

**Where:** §5.4.2 ("`@repo//...` is queried … when a label of that repo is resolved or completed").

**Evidence:** querying a repo that has not been fetched runs its repository rules: network, possibly minutes, GBs for
`@npm`/`@pypi`/`@maven` with 10⁴–10⁵ targets. Repo segments also have no invalidation tied to the lockfile.

**Fix (exact):**
1. Implicit (lazy) indexing only for repos already fetched: check
   that `<output_base>/external/<canonical>/` and its `@<canonical>.marker` file exist. Otherwise reply
   `complete: false` and offer an "Index @repo" action.
2. Key repo segments by the repo spec hash from `MODULE.bazel.lock`, and invalidate them per repo (issue 7).

### 22. [minor] Reducing query attributes makes labels of generated files resolve as `Missing`

**Where:** §5.4.2 (`--noproto:rule_inputs_and_outputs`, `kind(rule, …)`), §4.10 `Resolution::Missing`.

**Evidence:** genrule `outs` and implicit outputs (`foo_deploy.jar`, `libfoo.a`) are not in the index. A label that
refers to them resolves as `Missing`, which becomes a false "unresolved label" diagnostic on every such reference. That
is common in large repos.

**Fix (exact):**
1. Add `outs,out` to `INDEX_ATTRS` and index them as file-kind entries.
2. Inside an indexed package, any other unknown name resolves as `Unknown`, never `Missing`.

---

## 2. What holds up

- Per-package T1 with load edges computed by us, the external-sort base, `read_at` plus a block cache, and the
  resident hot arrays are sound for memory (31 B/target resident).
- Answering interactive questions only from the index is right (Bazel `rdeps` takes 7.4 s at 1 M).
- `--noblock_for_lock` behaves as assumed (R-6: no restart, exit 9), which settles part of U-32.
- The built-in v2.1 sync flags do not discard the user's analysis cache (R-7).
- Streaming the 55 MB `pattern` line and committing each shard are the right mechanisms. Issues 1–13 adjust where they
  run and what they assume, not the overall architecture.

## 3. New unverified assumptions to add to §15

| Id | Assumption | Verify by |
|---|---|---|
| U-41 | The first qob start on a real bzlmod monorepo finishes in ≤ 5 min, and repository rules re-run acceptably | WP23 on a real repo |
| U-42 | A SIGINT-interrupted aspect build keeps completed Skyframe analysis, so a requeued T2 shard is cheap | WP24b: interrupt at 50 %, rerun, compare "targets configured" |
| U-43 | `git status -- <pathspec>` limits the index refresh to matching entries | WP23 on a 1 M-file checkout |
| U-44 | Main-server per-command overhead with a fully loaded real repo (globs) | Repeat the R-3 method on a real repo |
