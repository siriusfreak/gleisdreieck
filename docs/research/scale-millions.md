# Scaling to monorepos with millions of Bazel targets: research and daemon strategy

Status: research note, 2026-12-06. Input for the `gleisdreieck-daemon` design (native per-workspace daemon, reached
from the plugin over `ipc:<path>`; see DESIGN.md v2.1 for the current in-WASM engine).
Path conventions: `HG/` = `_ref/hirschgarten`, `IJ@<sha>` = github.com/bazelbuild/intellij at that commit.
Every claim is tagged **[M]** measured here, **[S]** read in source (path given), **[D]** from docs or an issue (URL in §10),
or **[E]** an estimate or inference.

---

## 0. Verdict (TL;DR)

1. **No Bazel IDE integration analyses a multi-million-target repo.** hirschgarten's answer is *scope down*: the
   project view, `import_depth`, and opt-in sharding. Its in-memory model then covers only the synced targets.
   Google's Query Sync took the other route: query the project scope cheaply, then build dependencies **on demand**.
   It is the right model for us.
2. **Bazel query is cheap enough to index everything. The aspect is not.** On a synthetic repo
   (Apple Silicon, 10 cores, Bazel 8.2.0), **[M]**:
   - Query: 1 M targets list in **1.3 s** warm (label_kind, 32 MB) and **13.5 s** cold. The reduced-attribute
     `streamed_jsonproto` dump takes **11.7 s** for 676 MB, and `streamed_proto` takes **4.4 s** for 316 MB.
   - Aspect over the same 1 M targets: **224 s**, a **9.8 GB** Bazel heap after GC, 17 GB server RSS, and a 1.0 GB
     binary BEP (about 1.85 GB as JSON).
3. **Daemon strategy, four tiers:**
   - **T0**: filesystem package skeleton (instant).
   - **T1**: global target index from sharded, streamed, attribute-reduced `bazel query`, kept up to date per package
     from BUILD and `.bzl` changes.
   - **T2**: aspect sync limited to the project view, sharded by package (port of HG `calculateTargetBatches`), with
     OOM halving.
   - **T3**: per-file "enable analysis" on demand, Query Sync style, coalesced into small aspect builds.
4. **Index storage, no new crate:** immutable per-repo segment files.
   - Package-blocked, front-coded, sorted labels and file paths.
   - Block index kept resident. Reads use `FileExt::read_at` with an LRU block cache. Dependency edges in CSR `u32`
     arrays.
   - A per-package overlay for incremental updates, then compaction.
   - Name search is a linear SIMD-ish scan over a packed short-name arena: 15 MB at 1 M targets, about 5 ms.
   - If we accept one crate, take `fst` (immutable dictionaries, prefix and fuzzy search). `tantivy` is overkill.
     `rusqlite` and `redb` buy only incremental-write convenience.
5. **Memory targets (daemon process, excluding Bazel's JVM):**

   | Targets | Steady | Peak | On disk |
   |---|---|---|---|
   | 1 M | ≤ 256 MiB | ≤ 512 MiB | ≈ 250–400 MB |
   | 5 M | ≤ 768 MiB | ≤ 1.5 GiB | ≈ 1.2–2 GB |

   The WASM plugin never holds the global index. It keeps at most about 32 MiB of client caches, and each RPC
   response is at most 256 KiB.

---

## 1. Measurements (this machine, synthetic workspaces)

### 1.1 Setup **[M]**
- Hardware and Bazel: Apple Silicon, 10 cores, 64 GiB RAM, macOS, APFS. Bazel 8.2.0 through bazelisk, default
  JVM flags (max heap 17 GB).
- Generator: `/tmp/gd-scale-tools/gen.py`, kept outside the repo. Workspaces are in `/tmp/gd-scale/`.
  - `ws100k`: 10 000 packages × 10 targets, with real source files.
  - `ws1m`: 50 000 packages × 20 targets, with `srcs` labels but no files on disk (query does not need them).
- Rules: three Starlark rules (`lib`, `bin` (executable), `my_test`), each with `srcs` and `deps`.
  - Each target depends on its predecessor in the same package and on the same-named target in the previous package.
  - This gives long dependency chains, so the aspect touches the whole closure.
- Aspect: `ide` writes one small JSON file per target (label, kind, srcs, deps) into output group `ide_info`. It
  propagates along `deps`, a stand-in for the intellij aspect.
- **Caveat [E].** Real rules have about 2–5× more attributes and implicit dependencies (toolchains, `$`-attributes),
  and real labels are 2–3× longer (≈ 50 B against 22 B here). So:
  - Bazel heap and time per target will be **2–5× worse** in real repos.
  - Query output per target will be **1.5–3× larger**.
  - The ratios between the methods below should hold.

### 1.2 `bazel query` (server warm unless noted) **[M]**

| Query / flags | 100 k targets: time, bytes | 1 M targets: time, bytes | per target |
|---|---|---|---|
| cold `//...` `--output=label` (server start + loading) | 3.35 s | 13.5 s | — |
| `//...` `--output=label` | 0.34–0.45 s, 2.2 MB | 1.8–3.0 s, 22.5 MB | 22 B |
| `//...` `--output=label_kind --order_output=no` | 0.28 s, 3.1 MB | **1.33 s, 31.7 MB** | 32 B |
| `//...` `--output=package` | 0.32 s, 170 kB | 1.72 s, 0.85 MB | — |
| `//...` `streamed_jsonproto`, all attributes (no reduction) | 5.25 s, 292 MB | (≈ 55 s, 2.9 GB [E]) | 2.9 KB |
| `//...` `streamed_jsonproto --proto:output_rule_attrs=<9 attrs> --proto:default_values=false --noproto:rule_inputs_and_outputs --consistent_labels` | 1.37 s, 67.5 MB | **11.7 s, 676 MB** | 675 B |
| same as above but `streamed_proto` (binary, varint-delimited) | 0.68 s, 31 MB | **4.4 s, 316 MB** | 315 B |
| `//...:*` (rules and files) `label_kind` | 4.6 s, 7.4 MB, 210 k lines | — | — |
| subtree `//pkgs/g001/...` (2 000 targets, reduced JSON) | — | 0.75 s, 1.3 MB | — |
| one package `//p:all` | 0.31 s | 0.70 s | — |
| one label (pure per-invocation overhead) | 0.44–0.61 s | — | — |
| `deps(x, 2)` | — | 0.76 s | — |
| `same_pkg_direct_rdeps(file)` | — | 0.77 s | — |
| `rdeps(//..., x, 1)` | — | **7.4 s** | — |
| sky query `rbuildfiles(tools/defs.bzl) --universe_scope=//... --order_output=no` | 3.0–4.2 s (10 000 BUILD files) | — | — |
| `buildfiles(//...)` | 3.3 s | — | — |
| `//...` `label_kind` after editing one BUILD file | 1.6 s | — | — |

Bazel server cost of query loading alone **[M]**:
- `ws100k`: 100 MB heap after GC.
- `ws1m`: **565 MB heap after GC**, 3.9 GB RSS.

So loading costs about 0.5–0.6 KB of Bazel heap per (synthetic) target. **[E]** For real rules, plan on 1.5–3 GB of
heap per 1 M targets just to load them.

### 1.3 Aspect build and BEP **[M]**

| Run | Time | Bazel heap after GC | Server RSS | BEP |
|---|---|---|---|---|
| 100 k, whole repo, after `bazel shutdown` (action cache warm) | 26 s | 764 MB | 5.7 GB | JSON 185 MB (700 k events); binary 101 MB; JSON gzip 11.9 MB |
| 100 k, no-op rerun | 5 s | — | — | JSON 185 MB again (BEP is re-emitted in full even on a no-op) |
| **1 M, whole repo, cold analysis** | **224 s** | **9.8 GB** (peak 9.9 GB) | **17 GB** | binary **1.02 GB** (JSON ≈ 1.85 GB [E]) |
| 100 k in 10 shards × 10 k (`--target_pattern_file`) | 50 s total, 3–7 s per shard | grows ≈ 75 MB per shard: 108 → 788 MB | — | 18.9 MB JSON per shard |
| same with `--discard_analysis_cache` | 52 s | 140 → 697 MB (still grows) | — | — |
| one already-analysed target, warm | 0.56 s | — | — | — |

BEP composition for 100 k targets **[M]**:
- Event counts: `targetConfigured` ×200 k (target plus aspect, 285 B each), `targetCompleted` ×200 k (235 B),
  `namedSet` ×100 k (423 B), `progress` ×200 k (162 B).
- The one `pattern` (expanded) event is a **single 5.5 MB line** listing every expanded target. At 1 M that line is
  about 55 MB, and at 5 M about 275 MB.
- Any line-oriented reader with a per-line or per-read cap must stream inside a line, or skip that event without
  materialising it.

Conclusions **[M]/[E]**:
- **Whole-repo aspect sync is not viable beyond a few hundred thousand real targets.** At 1 M synthetic targets it
  already needs a 10 GB heap. Real rules would need 20–50 GB.
- Sharding bounds the per-invocation BEP size and the analysis peak, but **not** Bazel's retained heap. Heap grows
  monotonically across shards, which reproduces bazelbuild/bazel#19412, and `--discard_analysis_cache` saves only
  about 10%. Only `bazel shutdown` resets the heap, and it costs the analysis cache.
- On-demand analysis is cheap once the closure is analysed (0.56 s). Each Bazel invocation costs about 0.3–0.7 s of
  fixed overhead, and **the server runs one command at a time**, so requests must be batched and coalesced.

### 1.4 Bazel quirk found while measuring **[M]**
- `SOURCE_FILE.subinclude` (the `.bzl` files loaded by a BUILD file) appears in proto/JSON query output **only when the
  file is named `BUILD`**. It does not appear for `BUILD.bazel`.
  - Checked by querying `//zz:BUILD` against `//pkgs/...:BUILD.bazel`.
  - So Query Sync's reverse-subinclude map, which is built from that field, misses `BUILD.bazel` packages.
- We should compute load edges ourselves instead: our own Starlark parser over `load()` statements, which is exact
  because loads are static. Sky query `rbuildfiles` is the Bazel-side fallback.

---

## 2. hirschgarten (HG): what it does at scale

### 2.1 Scoping knobs **[S]**
- **Project view** (`HG/intellij.bazel.commons/src/org/jetbrains/bazel/languages/projectview/ProjectViewExtensions.kt`).
  - `targets`, `directories`, `derive_targets_from_directories`.
  - `import_depth`: default −1, meaning all transitive dependencies, runtime ones included.
  - `shard_sync`: default false. Its docs warn about the Bazel memory leak #19412.
  - `target_shard_size`: default 1000.
  - `sharding_approach`: default `QUERY_AND_SHARD`.
  - Also `allow_manual_targets_sync`, `enabled_rules`, `index` sections.
- **What is synced:** HG never indexes the repository. The target set it knows (the snapshot) is exactly the synced
  scope plus aspect-reached dependencies.

### 2.2 Phased sync (`HG/docs/guides/phased_sync.md`, `.../server/sync/firstPhase/FirstPhaseProjectResolver.kt`) **[S]**
- Phase 1 runs `bazel query <project-view targets> --output=streamed_proto --keep_going`:
  - with **all attributes** (no `output_rule_attrs` reduction),
  - with stdout fully **buffered** (`waitAndGetResult()`),
  - then parsed into `Map<Label, Build.Target>`, which keeps full protos in memory.
- The guide says phase 1 is "typically 10x–100x faster than the aspect phase". Our measurement agrees: query at 11.7 s
  against aspect at 224 s at 1 M is about 19×, and label_kind against aspect is about 170×.
- Phase 1's label list is reused to shard phase 2 (`ProjectSyncTask.allKnownTargets`).

### 2.3 Sharding (`HG/intellij.bazel.backend/src/org/jetbrains/bazel/server/sync/sharding/*`, `ProjectResolver.kt:196-308`) **[S]**
- Constants: `MAX_TARGET_SHARD_SIZE = 10000`; `PACKAGE_SHARD_SIZE = 500` packages per expansion query.
- Approaches:
  - `EXPAND_AND_SHARD`: a filesystem walk turns `//a/...` into `//pkg:all` per BUILD directory, skipping
    `.bazelbsp` and convenience symlinks. Then `bazel query --output=label --keep_going` runs in groups of 500
    packages.
  - `QUERY_AND_SHARD`: a single query.
  - `SHARD_ONLY`: no query.
- `calculateTargetBatches` (a good algorithm, worth porting as is):
  - Sort the labels and group them by repository. A batch never mixes repositories.
  - Keep each package's targets together and fill a batch up to the soft size.
  - A single package larger than 10 000 targets is chunked.
- Per shard:
  - optional `bazel shutdown`, behind registry flag `bazel.shutdown.before.shard.build`;
  - the build, through `--target_pattern_file`;
  - on OOM (exit 33), the shard and all remaining shards are halved and retried, and the user is told which
    `target_shard_size` to use;
  - BEP named-set ids are renamed by shard number before the results are merged.
- Every build uses `--target_pattern_file` (`BazelCommand.kt:165`). A query expression longer than 8 000 characters
  goes to `--query_file` (`MAX_INLINE_QUERY_EXPRESSION_LENGTH`).
- BEP is read through `--build_event_binary_file`. `--build_event_publish_all_actions` is deliberately left off to
  save Bazel memory (`BazelCommand.kt:108`, bazelbuild/bazel#21540).

### 2.4 What HG holds in memory **[S]**
- `TargetStorage` / `CachedSnapshotView` (`HG/intellij.bazel.backend/src/org/jetbrains/bazel/target/TargetStorage.kt`)
  builds over **all synced targets**:
  - `label2Key`, `target2Info`, `label2Info` hash maps;
  - lazily, `shortLabels`, `executableShortLabels` and `allTestableInfos` lists.
- The persistent snapshot (`.../sync/workspace/persistence/mvstore/SnapshotStorage.kt`):
  - Storage is one H2 **MVStore** file per snapshot, written to a temporary file and then atomically moved.
  - Tables: `id2PartialTarget`, `id2TargetContent`, `id2TargetData`, `file2KeyIds` (key = xxh3-64 of the absolute
    path), `executables`, a global `strings` table, `refs`, `meta`.
  - Values are Kryo frames.
  - The string table cut the database "~110mb -> ~60mb".
  - Full targets are loaded through a Caffeine weak-value cache.
  - The `WorkspaceTargetGraph` stays fully in memory (fastutil int maps).
- **Search:** Search Everywhere (`LabelSearchEverywhereContributor.kt`) scans `targetStorage.allTargets()` linearly.
- **Targets tree:** not lazy. `BazelAllTargetsWidgetFactory.updateVisibleTargets` filters `allTargetInfos()`, and
  `BuildTargetTree.generateTree` rebuilds a full `DefaultMutableTreeNode` tree on every update.
- **"targetUtils":** the older name for today's `TargetStorage` (`project.targetStorage`).
- **"BazelTargetsQuery":** does not exist in the current tree. The equivalents are `server/BazelQuery.kt`,
  `FirstPhaseProjectResolver.kt` and `WildcardTargetExpander.kt`.

**Implication:** HG's design scales to roughly the 10⁵ synced-target range. Its maps, eager tree and linear scans
assume the whole scope fits in a JVM heap. We cannot copy that part.

---

## 3. Google bazelbuild/intellij: Query Sync

Query Sync is documented in `docs/querysync.md`. Its code lived in `querysync/java/com/google/idea/blaze/qsync/**` and
`base/src/com/google/idea/blaze/base/qsync/**`.
- It was enabled with `use_query_sync: true` in the project view.
- It was **removed from bazelbuild/intellij on 2025-12-05** (commit `d4dd80cf01`, "chore(clean up): remove query sync
  (#8031)").
- The last tree that has it is `IJ@b1566066929a`. The design remains the best public reference for this problem.

### 3.1 Mechanics **[S]**
1. **Sync = query only.**
   - `QuerySpec.QueryStrategy` (`qsync/query/QuerySpec.java`):
     - queries `<dir>:*` (rules **and** source files) for every include, minus each exclude;
     - flags: `--output=streamed_proto --relative_locations=true --consistent_labels=true`, plus
       `--noproto:rule_inputs_and_outputs`.
   - Three strategies:
     - `PLAIN`: drops `no-ide` tags with `attr("tags", "[\[,]no-ide[\],]", $base)`.
     - `PLAIN_WITH_SAFE_FILTERS`.
     - `FILTERING_TO_KNOWN_AND_USED_TARGETS`:
       `let known = kind("source file|(_transition_)?(<supported rule classes>)", $base) in $known union ($base intersect allpaths($known, $unknown))`.
       It shrinks the output to supported rule kinds and the paths between them.
   - The result goes into a compact `Query.Summary` proto (`QuerySummaryImpl`, `PROTO_VERSION = 12`, labels
     interned). It is persisted with the project, and a version mismatch forces a full query.
2. **Incremental refresh**:
   - VCS-based: `VcsStateDiffer.getFilesChangedBetween(recent, earlier)` plus the working set.
   - `AffectedPackagesCalculator`:
     - A BUILD file **modify** marks its package.
     - **add** marks the package and records it as added.
     - **delete** marks it as deleted. A delete affects only the parent package.
     - A changed `.bzl` marks every BUILD file that includes it (reverse subinclude map).
     - Changes outside the project view mark the result "incomplete" and suggest a full sync.
   - `PartialProjectRefresh.applyDelta` re-queries **only the affected packages** (`includePackages`), then replaces
     rules and source files **per package** (it drops everything from deleted and re-queried packages, then adds the
     delta).
3. **Analysis on demand ("Enable Analysis")**:
   - `TargetsToBuild` resolves a file to its owning targets. A `SOURCE_FILE` with several owners is "ambiguous", and
     the user picks one.
   - `BazelDependencyBuilder` builds them with
     `--aspects=<qs-aspect>%collect_dependencies,%package_dependencies`, `--target_pattern_file`, `--keep_going`, and
     per-language `--output_groups`.
   - The aspect (`aspect/build_dependencies.bzl`, `_target_within_project_scope`, at `IJ@b07ad2a7`) gets the project's
     `include`/`exclude` package prefixes as parameters.
     - In-scope targets contribute nothing built: the IDE indexes their sources directly.
     - Only **out-of-scope dependencies'** artifacts are collected: jars, generated srcjars, AARs, cc compilation info.
   - `DependencyTrackingBehavior`: `EXTERNAL_DEPENDENCIES` vs `SELF`.
   - Actions exist for open files, the working set, direct reverse deps, and the whole project
     (`base/src/.../qsync/action/BuildDependencies*Action.java`).
   - "Enabling analysis for one file automatically extends these benefits to other files that share the same
     dependencies" (`docs/querysync.md`).
4. **Artifacts** are tracked and cached by digest (`qsync/deps/ArtifactTracker`, `artifacts/DigestMap`). A rebuild
   fetches only the changed artifacts.

### 3.2 What to take from Query Sync
- **Query is the source of truth for structure; the aspect is only for build outputs**, and only on demand.
- **The package is the unit of incrementality.** Re-query changed packages; a `.bzl` change maps to dependent packages
  through load edges.
- **Pass the project scope into the aspect** so in-scope targets do no output work.
  - Caveat [E]: Bazel still **analyses** the closure (`attr_aspects` propagation), so analysis cost stays roughly
    proportional to the closure. The saving is in outputs, downloads and BEP size.
- **Ambiguous owners**: let the user choose, then remember the choice.
- **Removed upstream:** Google dropped Query Sync together with the move of IntelliJ development to the JetBrains
  plugin. The removal was about plugin ownership, not a failure of the approach. **[D]** JetBrains' 2025 notes say all
  effort now goes into the new plugin.

---

## 4. Other tools

### 4.1 rules_go `gopackagesdriver` (`bazel-contrib/rules_go`, `go/tools/gopackagesdriver/bazel_json_builder.go`) **[S]**
- gopls calls the driver **per request**. Requests are usually `file=` queries.
- `fileQuery` maps a file to `kind("^(go_library|go_test|…) rule$", same_pkg_direct_rdeps("<file>"))`, with these
  flags:
  - `--consistent_labels --order_output=no --output=label`
  - `--nodep_deps --noimplicit_deps --notool_deps`
  - `--ui_event_filters=-info,-stderr --noshow_progress`
- The scope can be limited with `GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE`.
- `Build` runs `bazel build --aspects=<go_pkg_info_aspect> --output_groups=<mode-dependent> --keep_going`.
  - Fewer than 100 labels go inline; otherwise into `--target_pattern_file`.
  - It reads the per-package JSON files the aspect produced.
- **Lesson:** per-package, on-demand, and stateless, with Bazel's own caches doing the incrementality.
- **Weakness [D]:** every gopls request pays Bazel's invocation overhead and server lock. Third-party write-ups call
  it slow in big workspaces. Our measured floor is 0.3–0.7 s per invocation, and requests serialise behind any running
  build.

### 4.2 Starlark language servers **[S]**
- **starpls** (`withered-magic/starpls`, `crates/starpls_bazel/src/client.rs`): one `bazel query "kind('.* rule', ...)"`
  at startup, and only with `--enable_label_completions`. Labels are held in memory. At 1 M targets that is
  label-only output, about 1–3 s and 22–50 MB.
- **bazel-lsp** (`cameron-martin/bazel-lsp`, `src/workspace.rs`): runs its queries in a **separate output base**
  (`query_output_base`) "so they are not blocked by concurrent builds".
  - Cost [E]: a second Bazel server (≥ 1–4 GB RSS) plus a second loading of packages.
  - External repositories share the repository cache.

### 4.3 Code-intelligence indexers (Kythe, Sourcegraph SCIP, Glean) **[D]/[E]**
- These systems index huge Bazel monorepos **offline, in CI**:
  - Kythe extracts compilations through Bazel extractors or aspects into `.kzip` and indexes them in batch.
  - `scip-java` uses a Bazel aspect to produce SemanticDB, then SCIP.
- IDEs and code search **consume a prebuilt index** and do not compute it interactively.
- **Lesson:** our index format should be a **portable, versioned artifact**. A CI job could run
  `gleisdreieck-daemon index --out <dir>` at commit C, and a developer's daemon could fetch it and apply only the
  delta `C..HEAD`, Query Sync style. That covers 5 M+ repos without a cold 60 s+ query on each laptop.

### 4.4 Bazel facts that constrain the design
- **One command at a time per output base.** A query waits while a sync build runs. The startup option
  `--noblock_for_lock` makes it fail fast instead of waiting.
- `--order_output=no` is "generally the fastest option" and is **required for sky query**
  (`--universe_scope` / `--infer_universe_scope`). `rbuildfiles` and `allrdeps` exist only in sky query. **[D]**
- `streamed_proto` and `streamed_jsonproto` exist "to get around size limitations of protocol buffers" and to process
  output "while Bazel is still outputting". **[D]**
- Ordered `--output=label` is cheap at our sizes **[M]**. The cost of ordering shows up with graph-ordered outputs
  (`deps` ordering), so always pass `--order_output=no`.
- Attribute reduction cuts query output 4.3× and time 3.8×:
  `--proto:output_rule_attrs=<list>`, `--proto:default_values=false`, `--noproto:rule_inputs_and_outputs`. **[M]**
- `streamed_proto` is a further 2.1× smaller and 2.7× faster than `streamed_jsonproto`. **[M]**
- `--keep_going`: queries return exit 3 with partial results when some packages are broken. In a large monorepo some
  package is **always** broken, so treat exit 3 as success with diagnostics.
- Memory: bazelbuild/bazel#19412 ("Syncing a project in IntelliJ takes too much memory"). Heap grows across shards;
  the reporter's workaround was `--discard_analysis_cache`, which in our measurement saved little. The issue was
  closed as stale in 2026-05.
- BES/BEP memory: bazelbuild/bazel#21540. Removing `--build_event_publish_all_actions` "dramatically reduced memory
  usage".

---

## 5. What breaks in the current in-WASM design (DESIGN.md v2.1) at 1 M targets

| DESIGN item | Limit | At 1 M targets |
|---|---|---|
| §4.2.1 quick sync: `streamed_jsonproto`, `Spawn.lossless = Some(128 MiB)`, NDJSON parsed per poll in the plugin | 128 MiB lossless; 5e9 fuel per call; 256 MiB linear memory | 676 MB (synthetic), about 1–2 GB real [E]. Exceeds the cap and the parse fuel |
| `gd-index::TargetIndex` = `Vec<TargetSummary>` with owned `String`s plus `by_label`/`by_file`/`by_package` maps | 256 MiB WASM memory | ≈ 400–600 B heap per target [E], so 0.4–0.6 GB at 1 M. Does not fit |
| `index-<h>.json` persisted as one document | 16 MiB file read cap | hundreds of MB. Does not fit |
| §4.2.3 BEP JSON read line by line | 16 MiB read cap; one `pattern` line ≈ 55 MB at 1 M | needs in-line streaming or the binary BEP |
| Targets view `tree(list<tree-item>)` | flat list re-rendered on change | must show only expanded nodes; page large packages |
| Search (`TargetIndex::search`, linear) | 50 ms editor budget | must move to the daemon |
| Whole-scope aspect sync with `import_depth: -1` | 60 s task limit, 8 processes | 224 s and a 10 GB Bazel heap for a whole 1 M repo |

The fallback engine stays as it is for small repos. Proposed switch rule [E]: use the daemon when the `label_kind`
count exceeds 100 k targets, or when the query stream passes 64 MiB. Otherwise the in-WASM engine carries on.

---

## 6. Recommended daemon strategy

### 6.1 Tiers

| Tier | Content | How | Cost at 1 M [M/E] | Ready for |
|---|---|---|---|---|
| **T0 package skeleton** | Directories with `BUILD`/`BUILD.bazel`, a best-effort list of literal `name =` calls, `load()` edges | Parallel filesystem walk (std threads), honouring `.bazelignore` and convenience symlinks (as in HG `PackageLister`); `gd-starlark-syntax` parses each BUILD file and its `load()`s. No Bazel | 50 k BUILD files: ≈ 1–3 s [E] | Instant tree of packages, "jump to BUILD", the `.bzl` → packages map (§1.4) |
| **T1 global target index** | Every rule target of the main repo: label, kind, tags flags (test/manual/no-ide/testonly), BUILD line, `srcs` (file → target), dependency edges (`deps`, `runtime_deps`, `exports`, `data` selectable), `main_class`/`test_class`/`main`/`importpath`, `generator_name`/`generator_function` | Sharded streamed query (§6.2) | 4.4–12 s query plus about 2–5 s parse and write; Bazel loading heap ≈ 0.6–3 GB | Search Everywhere, the lazy targets tree, run gutters and run configs, file → owning targets, `executables_for_file`, label completion and resolution in BUILD files |
| **T2 scoped aspect sync** | `InfoSummary` (jars, Python imports, Go importpath, …) for targets in the project view and its `import_depth` closure | Today's aspect, sharded (§6.3) | Proportional to scope: about 26 s per 100 k synthetic targets | Language-server model files (`.classpath`, `pyrightconfig.json`, …) for the project scope |
| **T3 on-demand analysis** | Same records for owners of files the user opens outside T2 | Coalesced aspect builds (§6.4) | 0.5–1 s when already analysed; more when the closure is cold | Query Sync's "Enable Analysis", per file |

External repositories are indexed per repository **on demand**: `@maven//...` can hold 10⁴–10⁵ targets. Run
`bazel query '@repo//...'` the first time a label in that repository is resolved, searched with a repo prefix, or
reached by T2. Each such repository gets its own index segment.

### 6.2 T1: building the global index
1. **Shard by package list, not by `//...`.** Take the T0 package list (or `--output=package`, 1.7 s at 1 M) and cut
   it into shards of about 2 000–5 000 packages, which is about 50 k–100 k targets.
   - Run them one at a time:
     `bazel query --query_file=<f> --keep_going --order_output=no --consistent_labels --output=streamed_jsonproto --proto:output_rule_attrs=<ATTRS> --proto:default_values=false --noproto:rule_inputs_and_outputs --relative_locations`.
     Each `<f>` holds `"//a:all" + "//b:all" + …`, or uses `set()`.
   - Why shard:
     - Broken packages fail only their shard (exit 3 handling, retried as halves).
     - Progress is visible.
     - Output is bounded per process (≈ 35–70 MB).
     - Prioritisation is possible: project-view packages first, then the rest.
   - Loading is cumulative in Bazel's heap either way.
2. **Parse while streaming.** Use one line per `Target`, without holding the stdout buffer, through the existing
   `gd-bazel-cli::query_out` serde types.
   - v2: a hand-written minimal protobuf reader for `streamed_proto`. It needs about 15 field numbers of
     `Target`/`Rule`/`Attribute` from `build.proto`, about 300 lines, no new crate. This makes the query 2.7× faster
     and halves the bytes.
3. **Append records** to an external-sort run buffer (≤ 64 MiB). Spill sorted runs to disk, then do one k-way merge
   into immutable segments (§7). Peak daemon memory stays independent of repo size.
4. **Hand off:** keep serving the previous index until the new manifest is atomically renamed into place.
5. **Incremental by package (Query Sync model):**
   - BUILD file **modified** → re-query that package (`//p:all`, 0.3–0.7 s); replace the package's block in the
     overlay.
   - BUILD **added** → query the new package **and its parent package** (its globs and targets may have moved);
     update T0.
   - BUILD **deleted** → drop the package; re-query the parent.
   - `.bzl` **modified** → the affected packages are the reverse closure of `load()` edges from T0 (exact, cheap),
     then re-query them in batches.
     - When more than about 2 000 packages are affected, switch to a background re-index of those shards.
     - Fallback: sky query `rbuildfiles(<path>) --universe_scope=//... --order_output=no` (3–4 s at 100 k).
   - `MODULE.bazel`, `.bazelrc`, `WORKSPACE`, a Bazel version change, or the `PROTO_VERSION` of our index → full
     re-index in the background, old index still served.
   - **Detecting changes:**
     - Live: plugin `files-changed` events forwarded over RPC, debounced 2 s and coalesced per package.
     - On daemon start: `git diff --name-only <indexed-commit>` plus the dirty files of `git status`, as Query Sync's
       `VcsStateDiffer` does.
     - Without git: a stat sweep of BUILD/`.bzl` mtimes against the manifest, about 50 k stats in under 1 s.
   - **Cost to expect [M]:** after a BUILD edit, any `//...` query takes 1.6 s at 100 k, because Bazel re-checks the
     tree. Never re-query `//...` for a small change.
6. **Per-package BUILD parsing by us** (no Bazel) is **only a hint layer** (T0). BUILD files in real monorepos call
   macros, `glob()` and `select()` that we cannot evaluate faithfully, so Bazel query stays authoritative. We may show
   T0 names in the tree with an "unverified" marker until T1 arrives.

### 6.3 T2: aspect sync at scale
- **Scope is mandatory above a threshold.** If the project view is empty or `//...` and T1 counts more than about
  100 k targets [E], do not start a full aspect sync.
  - Propose a project view derived from the directory the user opened, or from the git working set.
  - This matches HG and Google practice (§2.1, §3).
- **Sharding on by default** when the scope exceeds about 5 k targets.
  - Port `calculateTargetBatches`: one repository per batch, packages kept together. Soft size 1 000 (HG default),
    hard cap 10 000.
  - Use `--target_pattern_file`, one BEP file per shard, and halve-and-retry on exit 33.
  - Take the label list from **T1**, as HG's phased sync does. No per-sync expansion query is needed.
- **Prune output work inside the aspect** (Query Sync's include/exclude parameters):
  - In-scope targets emit only `intellij-info`.
  - Out-of-scope dependencies emit only what the model needs (class/interface/source jars, Python imports).
  - `AspectConfig.attr_aspects` already exists in `gd-sync` and could also cut propagation edges.
  - Measure before deciding: pruning propagation saves analysis, but loses dependency jars unless they are taken
    from the root's `JavaInfo.transitive_compile_time_jars`.
- **Bazel memory policy:** heap grows across shards (§1.3). Run
  `bazel info used-heap-size-after-gc` between shards (≈ 0.3 s). If it exceeds a configurable fraction of
  `max-heap-size`, say 70%, run `bazel shutdown` before the next shard. This is HG's flag, applied adaptively.
  `--discard_analysis_cache` is not a remedy.
- **BEP:**
  - Prefer `--build_event_binary_file` (1.8× smaller); it needs the same minimal protobuf reader as §6.2. Until then,
    stream JSON.
  - Always stream within a line, and drop the `pattern` / `expanded` event without materialising it.
  - Never set `--build_event_publish_all_actions`.
  - Read info files as `namedSet` / `targetCompleted` events arrive, and commit each shard's summaries to the index as
    it finishes. Progress is visible and work survives a cancel.
- **Resumable:** persist the shard cursor and the per-shard outcome. A restart continues instead of starting over.

### 6.4 T3: on-demand analysis (per opened file)
- **Trigger:** the plugin reports `file-opened` / active editor → daemon → the file's owners in T1 have no T2 record.
- **Resolve owners from the index**, not Bazel: file → targets.
  - Ambiguous (several owners): pick by HG's executable rules or a remembered user choice, else ask.
- **Coalesce:** a 300–500 ms window, a batch of at most about 50 targets, the same aspect as T2, one Bazel invocation.
  - Priority: interactive T3 > T1 incremental > T2 background shards.
  - A running T2 shard is not cancelled for T3, because Bazel cannot run both. Queue T3 for the next slot; to bound
    latency, shards of about 1 000 targets take about 3–7 s.
- **Write the result** into the overlay, and update the model files incrementally: append `.classpath` libraries and
  `pyrightconfig` `extraPaths`.

### 6.5 Bazel lock contention
- The daemon is the only Bazel client per workspace in daemon mode; the plugin never spawns Bazel itself then.
- Interactive needs (search, owners, completion, tree) are answered **from the index, never from Bazel**. That removes
  most lock pressure.
- Optional `queryOutputBase` setting (bazel-lsp's approach): run T1 queries in a second output base. Lock-free, but
  it costs a second JVM of about 1–4 GB. Default: off. Offer it when the index exceeds 1 M targets **and** T2 shards
  run often.
- Use the startup option `--noblock_for_lock` for opportunistic background queries, then retry later.

### 6.6 Dependency graph queries
- Bazel `rdeps(//..., x, 1)` takes 7.4 s at 1 M **[M]**, so the daemon must answer graph questions itself:
  - Forward and reverse CSR arrays built from T1 `deps`-like attributes. With an average of 8 edges, that is
    4 B × 8 × 2 per target.
  - `executables_for_file`: BFS over reverse edges from the owners, stopping at 5 executables (HG semantics).
  - `import_depth`.
  - "Targets affected by this change".
- Query-level edges over-approximate configured edges (`select()` branches). That is acceptable for IDE navigation;
  T2 aspect edges override them inside the scope.

### 6.7 Plugin ↔ daemon RPC shape (thin plugin)
- **Transport:** `ipc` `connection.write` (≤ 1 MiB per write) and `read(max, timeout-ms)`. Frames are length-prefixed
  JSON. The plugin polls with a short timeout on its timer while jobs run, because there is no IPC-ready event (§3.19
  of `openidea-plugin-api.md`).
- **Every response is paged:**
  - ≤ 256 KiB and ≤ 500 items per call; editor-path calls (completion, line markers) return ≤ 50 items within a 20 ms
    server budget.
  - Methods: `index.search(q, limit)`, `index.children(node, cursor, limit)` (lazy tree: repo → package path
    segments → targets, with a "more…" node when a package holds more than 500 targets), `index.owners(file)`,
    `index.executables(file)`, `index.package(pkg)`, `index.resolve(label)`, `index.complete(prefix, limit)`.
  - Also: `sync.start(scope)`, `sync.cancel`, `analysis.enable(files)`, `events.since(seq)` (progress, status,
    diagnostics deltas), `model.files()`.
- **Targets view:** keep only the expanded nodes in the flat `tree(...)` list. Re-fetch children on `expand(key)`.

---

## 7. On-disk index format

### 7.1 Requirements
- Data is immutable after a full build and gets small per-package updates.
- Lookups:
  - exact by label;
  - by package;
  - prefix (completion, `//a/b` tree children);
  - substring or fuzzy on the short name (search);
  - file path → targets;
  - forward and reverse edges.
- The daemon may crash at any point and must restart without corrupt state.
- Native only; no WASM constraint applies to the daemon.

### 7.2 Recommendation: hand-rolled segments (no new crate)
Directory layout: `<cache>/gleisdreieck/<workspace-hash>/index/`.
- `MANIFEST` (JSON):
  - format version, Bazel version, workspace root, indexed git commit, query attribute set and flags hash;
  - list of segments per repository, overlay generation;
  - per-package `(build_file_hash, load_closure_hash)`.
  - Written to a temporary file, fsynced, then renamed. This rename is the atomic commit point.
- `pkgs.seg`:
  - Sorted package paths, front-coded in blocks of 64.
  - Per package: `[first_target_id, count]` and its BUILD file name. Package ids are dense `u32`.
- `targets.seg`: per package, the targets sorted by name. Fixed-width hot record (12 B):
  - `name_off: u32`, `pkg: u32`, `kind: u16` (interned), `flags: u16`.
  - A separate `build_line: u32[]`.
  - `name_arena`: all short names packed and `\0`-separated. This arena is the search scan target.
- `attrs.seg`: variable-length cold records, addressed by `target_id → offset (u32[] or u64[])`:
  - `srcs` as package-relative ids, tags ids, `main_class`, `test_class`, `main`, `importpath`, `generator_*`.
  - Encoded with LEB128 varints (`leb128fmt` is already in `Cargo.lock`, or about 20 own lines).
- `files.seg`: workspace-relative source paths, sorted and front-coded in 64-entry blocks, each mapping to a
  `target_id` list. This is file → owners.
- `deps.csr` / `rdeps.csr`: `offsets: u32[n+1]`, `edges: u32[m]`. The edge kind (compile/runtime/data) is packed in
  the top 2 bits, or kept in a parallel `u8[]`.
- `strings.seg`: interned kinds, tags, external labels.
- `aspect/<shard>.seg`: T2/T3 `InfoSummary` records (cold), keyed by `target_id`.
- `overlay/<gen>.seg` plus `overlay.idx`: package id → replacement package block. Tombstones cover deleted
  packages. New packages get ids above the base range.
  - Lookups check the overlay first.
  - Compaction (a full rewrite in the background) starts when the overlay passes 10% of the base or 50 MB.

Access:
- Resident: block indexes (the first key of each 64-entry block), the hot fixed arrays, and the name arena.
- Everything else: `std::os::unix::fs::FileExt::read_at` with an LRU block cache of 32–64 MiB. Without `mmap`, no
  `memmap2` is needed. `memmap2` would be a small, justified optional addition (zero-copy, page-cache-backed), but it
  is not required.

Search:
- **Substring and fuzzy over short names:** a parallel linear scan of `name_arena` (`std::thread::scope`, one chunk
  per core) with `memchr::memmem` (`memchr` is already in `Cargo.lock`).
  - Size: about 15 B × N; 15 MB at 1 M, 75 MB at 5 M.
  - Time [E]: about 2–5 ms at 1 M, 10–25 ms at 5 M on 10 cores.
  - Ranking: exact > prefix > word-boundary > substring > subsequence, with the test/executable boost from
    `gd-index`.
- **Label and package prefix:** binary search over block keys, then a scan within the block.
- If scanning ever misses the budget, add a trigram posting list over `name_arena`: about 3–4× the arena size, built
  at compaction.

### 7.3 Crate alternatives (only if the hand-rolled format proves costly)

| Crate | Fit | Cost | Verdict |
|---|---|---|---|
| `fst` | Immutable sorted sets and maps as FSTs: excellent compression, prefix, range, Levenshtein and regex automata; pure Rust, tiny | Immutable, so it needs base + overlay anyway (same as §7.2) | **Best single addition**, replacing front-coded label and path blocks plus fuzzy search |
| `redb` | Pure-Rust ACID B-tree KV; easy incremental per-package updates | Write amplification at the initial 1 M–5 M bulk load; no text search | Consider if overlay and compaction logic grows complex |
| `rusqlite` (bundled) | SQL, FTS5 trigram for substring search, mature | C build (bundled SQLite), about 1.5 MB, per-row overhead; slower bulk load | Only if we want ad-hoc queries; not needed |
| `tantivy` | Full-text engine | Large dependency tree, its own merge threads | Overkill for label search |
| H2 MVStore + Kryo (HG) | — | JVM only | Reference only: string interning halved HG's database size |

### 7.4 Sizes [E] (realistic: 50 B labels, 4 srcs, 8 deps per target)

| Part | Per target | 1 M | 5 M |
|---|---|---|---|
| Hot arrays + name arena (resident) | ≈ 31 B | 31 MB | 155 MB |
| Block indexes (resident) | ≈ 2 B | 2 MB | 10 MB |
| `attrs.seg` (cold) | ≈ 40–80 B | 40–80 MB | 200–400 MB |
| `files.seg` (4 files per target, front-coded) | ≈ 80–100 B | 80–100 MB | 400–500 MB |
| `deps.csr` + `rdeps.csr` | ≈ 64 B | 64 MB | 320 MB |
| Aspect summaries (scope only, e.g. 200 k targets × 1–2 KB) | — | 200–400 MB | 200–400 MB |
| **Total on disk** | | **≈ 250–400 MB + aspect** | **≈ 1.2–2 GB + aspect** |

---

## 8. Memory and latency targets (acceptance numbers for the daemon)

| Metric | 1 M targets | 5 M targets |
|---|---|---|
| Daemon RSS, steady (index open, idle) | ≤ 256 MiB | ≤ 768 MiB |
| Daemon RSS, peak (full re-index, external sort, one T2 shard in flight) | ≤ 512 MiB | ≤ 1.5 GiB |
| Index open after restart (manifest + resident arrays) | ≤ 1 s | ≤ 3 s |
| Full T1 index, Bazel server warm | ≤ 30 s (`streamed_jsonproto`), ≤ 15 s (`streamed_proto`) | ≤ 150 s / ≤ 75 s |
| Full T1 index, cold Bazel | ≤ 60 s | ≤ 5 min (in the background; T0 is usable at once) |
| Single-package incremental update | ≤ 1 s after the debounce | ≤ 1 s |
| `index.search` (50 results) | ≤ 10 ms | ≤ 30 ms |
| `index.owners(file)` / `index.resolve(label)` | ≤ 1 ms (cache hit), ≤ 5 ms (cold block) | same |
| Lazy tree children page | ≤ 5 ms | ≤ 5 ms |
| Bazel heap (not ours), loading only | ≈ 0.6 GB synthetic; 1.5–3 GB real [E] | ≈ 3 GB synthetic; 8–15 GB real [E] |
| Plugin (WASM) extra memory for the daemon client | ≤ 32 MiB | ≤ 32 MiB |

Memory checks:
- **[E]** A 5 M T1 load inside one Bazel server may need `--host_jvm_args=-Xmx` raised, or a sharded index with
  `bazel shutdown` between shards when `used-heap-size-after-gc` passes about 70% of `max-heap-size`. Use the same
  policy as T2 (§6.3).
- Report Bazel's heap in the status tooltip, so users see why we shard.

---

## 9. Validation backlog
1. Re-run §1 on a real large open-source monorepo (for example the Bazel repo itself, or a generated rules_java
   workspace) to replace the synthetic 2–5× factors with measured ones.
2. Prototype the minimal protobuf reader and measure `streamed_proto` and binary BEP parse throughput. Target
   ≥ 300 MB/s on one core.
3. Measure aspect pruning: include/exclude output-only vs `attr_aspects` cuts, for analysis time and heap at 100 k.
4. Check that `--noblock_for_lock` and a second `--output_base` behave as described on Bazel 7.5, 8.2 and 9.3.
5. Confirm which plugin events are available for `file-opened` / `active-editor` to drive T3. If they are missing,
   the editor providers' first call can act as the signal.

---

## 10. Sources

Local source (read this session):
- `HG/intellij.bazel.backend/src/org/jetbrains/bazel/server/sync/sharding/{BazelBuildTargetSharder,WildcardTargetExpander,PackageLister}.kt`
- `HG/intellij.bazel.backend/src/org/jetbrains/bazel/server/sync/ProjectResolver.kt:196-308`
- `HG/intellij.bazel.backend/src/org/jetbrains/bazel/server/sync/firstPhase/FirstPhaseProjectResolver.kt`
- `HG/intellij.bazel.backend/src/org/jetbrains/bazel/server/BazelQuery.kt`
- `HG/intellij.bazel.backend/src/org/jetbrains/bazel/bazelrunner/BazelCommand.kt:101-178,372-405`
- `HG/intellij.bazel.backend/src/org/jetbrains/bazel/sync/task/ProjectSyncTask.kt:87-110,349-392,524-528`
- `HG/intellij.bazel.backend/src/org/jetbrains/bazel/target/TargetStorage.kt`
- `HG/intellij.bazel.backend/src/org/jetbrains/bazel/sync/workspace/persistence/mvstore/SnapshotStorage.kt`
- `HG/intellij.bazel.backend/src/org/jetbrains/bazel/sync/workspace/snapshot/{WorkspaceSnapshot,WorkspaceTargetGraph,InMemoryFileToTargetMap,PathsTrie}.kt`
- `HG/intellij.bazel.core/src/org/jetbrains/bazel/ui/widgets/tool/window/{components/BuildTargetTree.kt,all/targets/BazelAllTargetsWidgetFactory.kt}`
- `HG/intellij.bazel.core/src/org/jetbrains/bazel/ui/widgets/LabelSearchEverywhereContributor.kt`
- `HG/intellij.bazel.commons/src/org/jetbrains/bazel/languages/projectview/ProjectViewExtensions.kt`
- `HG/intellij.bazel.projectview/src/org/jetbrains/bazel/languages/projectview/README.md`
- `HG/docs/guides/phased_sync.md`

Remote source (fetched this session with `gh`):
- Query Sync docs: https://github.com/bazelbuild/intellij/blob/b1566066929ad52e4a2d866413766d465f6dc25f/docs/querysync.md
- Query strategies: https://github.com/bazelbuild/intellij/blob/b1566066929ad52e4a2d866413766d465f6dc25f/querysync/java/com/google/idea/blaze/qsync/query/QuerySpec.java
- Partial refresh: https://github.com/bazelbuild/intellij/blob/b1566066929ad52e4a2d866413766d465f6dc25f/querysync/java/com/google/idea/blaze/qsync/PartialProjectRefresh.java
- Affected packages: https://github.com/bazelbuild/intellij/blob/b1566066929ad52e4a2d866413766d465f6dc25f/querysync/java/com/google/idea/blaze/qsync/AffectedPackagesCalculator.java
- `TargetsToBuild.java`, `DependencyTrackingBehavior.java`, `VcsStateDiffer.java` (same tree), and
  `base/src/com/google/idea/blaze/base/qsync/BazelDependencyBuilder.java`
- Aspect scoping: https://github.com/bazelbuild/intellij/blob/b07ad2a70833cfe8c8214f156e8351ab430f964b/aspect/build_dependencies.bzl (`_target_within_project_scope`)
- Removal: https://github.com/bazelbuild/intellij/commit/d4dd80cf01 ("chore(clean up): remove query sync (#8031)", 2025-12-05)
- gopackagesdriver: https://github.com/bazel-contrib/rules_go/blob/master/go/tools/gopackagesdriver/bazel_json_builder.go
- starpls: https://github.com/withered-magic/starpls/blob/main/crates/starpls_bazel/src/client.rs
- bazel-lsp: https://github.com/cameron-martin/bazel-lsp (`src/workspace.rs` `query_output_base`)
- Bazel issues: https://github.com/bazelbuild/bazel/issues/19412 and https://github.com/bazelbuild/bazel/issues/21540

Docs:
- Bazel query language (ordering, streamed outputs, sky query): https://bazel.build/query/language
- `.bazelproject` reference (sharding, import_depth): https://www.jetbrains.com/help/idea/bazelproject-reference.html
- JetBrains Bazel GA note: https://blog.jetbrains.com/idea/2025/07/bazel-ga-release/
- Editor integration overview: https://github.com/bazelbuild/rules_go/wiki/Editor-and-tool-integration
- Background, not re-verified this session: Kythe overview (https://kythe.io/docs/kythe-overview.html) and
  scip-java's Bazel aspect (https://sourcegraph.github.io/scip-java/).

Measurement artefacts (outside the repo, reproducible):
- `/tmp/gd-scale-tools/{gen.py,bench.sh,bepstat.py}`
- Workspaces: `/tmp/gd-scale/ws100k`, `/tmp/gd-scale/ws1m`
- Outputs: `/tmp/gd-scale/out-*`, `/tmp/gd-scale/bep100k.json`, `/tmp/gd-scale/bep1m.bin`
