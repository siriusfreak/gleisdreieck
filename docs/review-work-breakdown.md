# Review of DESIGN.md: work breakdown, parallelisation and engineering plan

Scope: DESIGN.md §2.3–§2.4 (crate interfaces), §3.1/§3.3/§3.12 (plugin module ownership), §5 (work packages), §6
(testing). All line numbers refer to `docs/DESIGN.md` at review time. Checks I ran: the SDK trait and macro shapes in
`vendor/openidea-plugin/src/{lib,language_features,providers}.rs`; a throwaway crate with `todo!()` stubs under
`cargo clippy -D warnings` (toolchain 1.100.0); the layout of the HG test data and the IA checkout in `/tmp/hg-research`.

Severity: **blocker** means parallel work stalls or collides on day 1; **major** means rework, a blocked critical path
or an acceptance test nobody can run; **minor** means friction or inconsistency.

---

## A. File ownership: places where packages are not actually disjoint

### 1. `impl LanguageFeatures` must be one block, but its methods are split between 13a and 13b. **blocker**
- Evidence: DESIGN.md:1781-1782 maps `LanguageFeatures` to formatting, signature-help, document-links,
  document-highlights, selection-ranges **and gutter-actions**. DESIGN.md:2445-2448 gives formatting and the editor
  providers to 13a, and `run/gutter.rs` (gutter-actions) to 13b. In the SDK, `gutter_actions` is a method of the same
  trait as `format`, `signature_help` and the rest (`vendor/openidea-plugin/src/language_features.rs:122-164`). Rust
  allows only one `impl LanguageFeatures for Gleisdreieck`, so both sub-packages have to edit the same block.
- Fix: WP0 adds `plugin/src/exports.rs`, owned by the integrator and frozen after WP0. It holds **every** SDK trait impl
  listed in §3.12 as a one-line delegation, for example `fn gutter_actions(&mut self, d) { run::gutter::actions(self, d) }`
  and `fn format(..) { editor::format::format(self, ..) }`. The same file holds `register_plugin!`. 13a and 13b
  then implement only free functions in their own modules. Add `exports.rs` to the 13c list and change §3.1 to match.

### 2. Shared plugin hot spots: `state.rs`, `commands.rs`, `events.rs`, `effects.rs` and `plugin.toml` belong to 13c, but 13a and 13b must change them. **blocker**
- Evidence: the `Gleisdreieck` struct (DESIGN.md:1241-1256) has fields whose types belong to 13a (`DocCache`,
  `WorldCache`, `BuildIndex`) and to 13b (`TreeState`, `Pending`, `Exported`, `tests`). `run_command` and
  `handle_events` are single trait methods (`vendor/.../lib.rs:376-379`). Most command ids are 13b's (gutter, run,
  save-run-config) or 13a's (pv-add-dir, pv-exclude-dir). Events `Timer("gd.ra")` and `EditorFocused` go to 13b, and
  `FilesChanged` cache invalidation goes to 13a (DESIGN.md:1336-1346). The menus and commands of `plugin.toml`
  (DESIGN.md:1471-1680) are mostly 13b features.
- Fix (WP0 task):
  - (a) Write `state.rs` with every field and `Default` stub types in each module (`editor::DocCache`,
    `ui::targets::TreeState`, ...). Each module owner may change the private contents of its own types but not the
    struct.
  - (b) `commands.rs` becomes a fixed prefix router: `run.*|gutter|save-run-config` go to `run::commands::handle`,
    `view.*|status.*|copy-label|jump-to-build` go to `ui::commands::handle`, `pv-*|format.*` go to
    `editor::commands::handle`, and the rest stay in 13c. Do the same for `events.rs` with
    `editor::on_files_changed`, `ui::status::on_editor_focused` and `run::anything::on_timer`.
  - (c) WP0 copies the normative `plugin.toml` and `settings.schema.json` from §3.8/§3.9 verbatim on day 1. Changes
    after that go through the integrator.

### 3. `tools/xtask` is one binary shared by WP3 and WP5, and `check-third-party` has no owner. **major**
- Evidence: DESIGN.md:1170 "(WP3/WP5)", DESIGN.md:2285, DESIGN.md:2316. WP0 owns `main.rs` (DESIGN.md:2243).
  `check-third-party` (DESIGN.md:1177 and DESIGN.md:2574) is assigned to no package.
- Fix: WP0 writes the complete `tools/xtask/src/main.rs` dispatcher and empty
  `src/{gen_builtins.rs (WP3), gen_flags.rs, gen_pv_docs.rs (WP5), check_third_party.rs (WP0)}`. Each owner touches
  only its own file. Assign `check-third-party` to WP0 and run it in `scripts/check.sh`.

### 4. `fixtures/**` belongs to WP12, but WP1, WP4 and WP5 own subtrees of it. **major**
- Evidence: WP12 owns `fixtures/**` (DESIGN.md:2425). WP1 owns `fixtures/editor/starlark/` (DESIGN.md:2268) and WP4
  owns `fixtures/editor/starlark-sema/` (DESIGN.md:2314). WP12 writes `fixtures/editor/{bazelrc,projectview}`
  (DESIGN.md:2432), yet WP5 is the package whose tests consume them (DESIGN.md:2327-2332).
- Fix: narrow WP12 to `fixtures/{ws-minimal,ws-multilang,recorded}/**`. Assign `fixtures/editor/<lang>/` to the
  language owners: starlark → WP1, starlark-sema → WP4, bazelrc/projectview/bazelversion → WP5.

### 5. Three different layouts for `third_party/hirschgarten`. **major**
- Evidence:
  - The tree (DESIGN.md:234-235) has a single `PROVENANCE.md`, `docs/` and `testdata/`.
  - The crate specs use `third_party/hirschgarten/testdata/starlark/{parser,folding}` (DESIGN.md:482, DESIGN.md:653).
  - The packages own `third_party/hirschgarten/starlark-syntax/`, `starlark-sema/` and `{projectview,bazelrc}/`
    (DESIGN.md:2252, DESIGN.md:2300, DESIGN.md:2316).
  - `StarlarkBundle.properties` is needed by both WP1 (parser messages) and WP4 (inspection messages, DESIGN.md:2121).
- Fix: make it normative that `third_party/hirschgarten/<area>/{PROVENANCE.md, testdata/**, docs/**}` uses
  area ∈ {starlark-syntax, starlark-sema, builtins, projectview, bazelrc}, one owner per area. WP1 owns the
  `StarlarkBundle.properties` copy and WP4 reads it through `../starlark-syntax/docs/`. The root holds only `LICENSE`
  (WP0). Update §2.1 and §2.4.2/§2.4.5 to match.

### 6. WP0 owns every `crates/*/Cargo.toml`, and the "no new dependencies" rule leaves out common test needs. **minor**
- Evidence: DESIGN.md:2229-2231 and DESIGN.md:2242. Packages need `[dev-dependencies]`, `[[test]]`/bench entries and
  features (for example `gd-engine/fake`). Three packages need a deterministic RNG: mutation tests (DESIGN.md:2263,
  DESIGN.md:2499) and the random-label property test (DESIGN.md:2402).
- Fix: the WP owns its crate's `Cargo.toml` except `[dependencies]`. WP0 adds `gd_core::testutil::{Lcg, mutate(text,
  seed, n)}` and `gd_core::golden::assert_golden(path, actual)` with `UPDATE_GOLDEN` handling, so five packages don't
  each write their own.

## B. Interfaces too vague for independent implementation

### 7. WP0's `todo!()` stubs fail the Definition of Done. **blocker**
- Evidence: DESIGN.md:2232-2236 requires `cargo clippy -- -D warnings` per crate, and DESIGN.md:2244 asks for
  `todo!()` bodies. I checked with toolchain 1.100.0: `pub fn f(a: u32) -> u32 { todo!() }` fails clippy with
  `-D warnings` (`unused variable: a`). Every package would be red from day 1 until it replaces every stub, including
  stubs of functions it does not own.
- Fix: WP0 puts `#![cfg_attr(not(feature = "complete"), allow(unused_variables, dead_code))]`, or simply
  `#![allow(unused_variables)]`, at the top of each stub `lib.rs`. The owning WP removes it as part of its DoD. Also add
  `scripts/check.sh --all` green on the pure stub workspace to WP0's acceptance (DESIGN.md:2247).

### 8. Several stub types are incomplete, so WP0 cannot write them in "~1 day" without making interface decisions. **major**
- Evidence:
  - `QueryPurpose` is used but never defined (DESIGN.md:1131).
  - `IfStmt, ForStmt, AssignStmt … analogous` (DESIGN.md:444) and `CallSignature { /* … */ }` (DESIGN.md:651).
  - `JavaCommon`/`JvmTargetInfo`/`KotlinTargetInfo`/`PythonTargetInfo`/`GoTargetInfo` and the rest exist only as comments
    (DESIGN.md:924-925).
  - `testtree::text` is an empty module (DESIGN.md:1080).
  - `Settings` and `Engine` have no `Default`, yet `#[derive(Default)] Gleisdreieck` needs one (DESIGN.md:1241), and
    `register_plugin!` needs `Default` (`vendor/.../lib.rs:389`). A derived `Default` for `Settings` gives `""`, not the
    §3.9 defaults.
- Fix: complete these in DESIGN.md before WP0 starts, or state that WP0 decides them and publishes "interface v1"
  (tag `iface-v1`), with later changes only through the architect. Add
  `impl Default for Settings { /* §3.9 values */ }` and `impl Default for Engine` to §2.4.13. Re-estimate WP0 at 2–3
  days.

### 9. `Request` cannot express Run Anything's `bazel test`/`run`/`query` jobs. **major**
- Evidence: the fallback in §4.4.3 step 4 is a "Request::Build-style plugin job (`bazel test …`)" (DESIGN.md:1986-1987),
  and Run Anything `query` is a "plugin job printing results" (DESIGN.md:2022). `Request::Build` only takes
  `{patterns, title}` (DESIGN.md:1130-1132).
- Fix: replace `Query{expr, purpose}` with `Command { args: Vec<String>, title: String, channel: &'static str,
  diagnostics: bool }`. The engine adds tool tag, UI flags and BEP itself only for `Build`. Delete `QueryPurpose`.

### 10. `model::build` takes a synchronous callback, so the engine cannot time-slice it. **major**
- Evidence: `build(inputs, package_of: &mut dyn FnMut(&str) -> Option<String>)` (DESIGN.md:984-986), while S8 requires
  "package-declaration reads ≤ 200 per tick, ≤ 2 000 total" (DESIGN.md:1849). A single call cannot spread its reads
  across timer ticks. WP8 and WP11 would each assume the other handles it.
- Fix: split it into
  `pub fn package_reads_needed(inputs: &ModelInputs) -> Vec<String>` (ws-rel files whose `package` line is needed) and
  `pub fn build(inputs: &ModelInputs, packages: &BTreeMap<String, String>) -> ProjectModel`.
  The engine reads the files in slices with `HostIo::read_project_file` and then calls `build` once. The same applies
  to `TargetIndex::finish` and `snapshot::to_shards`: add a WP8 acceptance budget for each (e.g. ≤ 200 ms for 50 000
  synthetic targets, native release). Otherwise WP11 cannot meet "≤ 1 s CPU per tick" (DESIGN.md:2414).

### 11. The data-dir file name of the run-config cache differs between writer and reader. **major**
- Evidence: §3.2 says `p-<h>-runconfigs.json` (DESIGN.md:1224). §3.5 and Appendix A say `runconfigs-<h>.json`
  (DESIGN.md:1310, DESIGN.md:2591). WP11 writes the file and 13b reads it.
- Fix: one constant module `gd_engine::persist::names` (`snap(h, n)`, `index(h)`, `runconfigs(h)`, `bep(h, slot)`,
  `bep_run(slot)`, `targets(h)`, `query(h)`) plus `persist::keys` for the storage keys (`meta`, `recent`, `pv`). Both
  plugin and engine must use these. That also settles who writes `v1/p/<h>/recent`: 13b writes it through
  `persist::keys::recent` (DESIGN.md:1988), and the engine reads it for `configs::Prefs.recent` (DESIGN.md:1064).

### 12. The same feature is assigned twice: `gd_projectview::derived_patterns` (WP5) and `gd_sync::scope::sync_patterns` (WP8). **major**
- Evidence: identical signatures at DESIGN.md:697 and DESIGN.md:948. Both packages have acceptance tests on the same
  hirschgarten-sync.md §4.3 table (DESIGN.md:2328).
- Fix: WP5 owns the logic. `scope::sync_patterns` becomes a one-line re-export, or is removed. Likewise
  `gd_builtins::env_for_file_name` (DESIGN.md:564) duplicates `gd_starlark_syntax::file_kind` (DESIGN.md:404): add a
  consistency test in WP4, which depends on both.

### 13. `Vfs` has no "unknown" answer, so the plugin's budgeted cache yields false "unresolved" diagnostics. **major**
- Evidence: `Vfs::is_file/is_dir -> bool` (DESIGN.md:373-378). `Resolver::resolve` and `find_package` walk ancestors
  through `Vfs` (DESIGN.md:524-532). Providers may make "≤ 2 small `project.read_file` calls" (DESIGN.md:1222). So the
  plugin's `Vfs` must answer from `BuildIndex`/`WorldCache`, and a cache miss can only say `false` → "unresolved label".
  `World::glob` already has `None = unknown` (DESIGN.md:625), so the pattern exists but is not applied to `Vfs`.
- Fix: add `fn completeness(&self, dir: &str) -> Known { Yes, No, Unknown }` to `Vfs`, or make `is_file` return
  `Option<bool>`. `Resolver` then returns `Resolved::Unknown`, sema suppresses diagnostics on `Unknown`, and 13a's
  `world.rs` documents which questions go to the host and which go to the cache. Give it to WP2 (trait change) and 13a
  (implementation).

### 14. `TargetIndex` sits inside `gd-sync` (the largest package, WP8) but is used by five packages. **major**
- Evidence: `gd_sync::index` (DESIGN.md:951-972) is used by WP10 (`detect::Lang`, `configs::export`), WP11, 13a
  (`World::target_labels`, gutters) and 13b (view, search, status, MCP). Until WP8 lands, `from_query` and `finish` are
  `todo!()`, so WP10 cannot build a single index in a test, and WP8 is the most loaded package.
- Fix: move `index` (plus `Lang`, `guess_kind`) into a small crate `crates/gd-index` with deps core, label and
  bazel-cli `query_out` types. Assign it to WP2's engineer as an early deliverable (implemented in week 1, not stubbed).
  `gd-sync` then only provides `TargetIndex::from_graph` as a free function `index_from_graph(...)`.

### 15. FakeIo has no script format, so WP12 recordings cannot drive WP11 scenarios. **major**
- Evidence: "FakeIo scripts built from `fixtures/recorded/**` (process outputs keyed by argv prefix)"
  (DESIGN.md:1166, DESIGN.md:2415-2416). The format is never defined. Several jobs also communicate through **files the
  process writes** (BEP JSON at `--build_event_json_file=<path>`, info files in the output base), which a stdout/stderr
  transcript cannot express.
- Fix: define `fixtures/recorded/<bazel>/<ws>/transcripts/<NN>-<cmd>.json`:
  `{argv_prefix: [...], chunks: [{stdout, stderr, after_ms}], exit: 0|"killed", writes: [{from_arg: "--build_event_json_file", file: "bep.json"} | {abs: "$OUTPUT_BASE/...", file: "infos/x.json"}]}`.
  FakeIo (WP11) replays it and `record-fixtures.sh`/`gd-cli record` (WP12) produce it. Make it a shared normative
  section in §6.

### 16. Effects have no serialised form, so golden effect sequences are unspecified. **minor**
- Evidence: WP11 acceptance is "golden `Effect` sequences" (DESIGN.md:2417), and gd-cli writes `effects.jsonl`
  (DESIGN.md:1175). `Effect` is not marked serde, and `Output.channel: &'static str` (DESIGN.md:1140) cannot be
  deserialised. Status texts contain durations ("Build OK (12 s)", DESIGN.md:1943) and `created_ms`.
- Fix: `#[derive(Serialize)]` on `Effect` and its parts, and compare goldens as serialised JSONL text, which doesn't
  need `Deserialize`. FakeIo uses a stepped clock (`now_ms` += 500 per tick). gd-cli normalises
  `\d+ ?(ms|s|min)` → `<T>` and the paths → `$WORKSPACE`/`$OUTPUT_BASE`/`$DATA`.

## C. Acceptance criteria nobody can test, or that test the wrong thing

### 17. Nobody checks the aspect against a real Bazel until e2e, and the IA "sdk/lib tests" it refers to don't exist. **major**
- Evidence:
  - WP8's acceptance is "golden `materialize` trees" (DESIGN.md:2373). Goldens produced by our own code are
    self-confirming.
  - "unit cases ported from `sdk/lib` tests if present" (DESIGN.md:2374): IA @7a2dc9bd has no tests in `sdk/lib`, only
    integration tests under `testing/tests/**`.
  - The D9 patch (`common/ide_info.bzl:71`, `proto.encode_text(struct(**info))` → `json.encode`) is never run by any
    package before WP12's e2e, which comes after WP11.
- Fix: add WP8 acceptance item "A1 (live)": `scripts/aspect-smoke.sh` materialises into a temporary copy of
  `fixtures/ws-minimal` and runs
  `bazel build --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect --output_groups=intellij-info //...` with
  Bazel 8.2.0. Every produced `*.intellij-info.txt` must parse with `info::parse_json`. For load rewriting, write table
  tests by hand from `sdk/lib/{loads,transformers}.kt` and cite file:line per case.

### 18. The recording plan is circular: "recorded fixtures in week 1" needs WP8's `materialize`. **major**
- Evidence: DESIGN.md:2481 says recordings land in week 1. But recording aspect info files, aquery FileWrites, and the
  sync BEP (DESIGN.md:2433-2435) needs a materialised aspect, which is WP8's `materialize` (`todo!()` until WP8 lands).
  WP12 also offers two recorders: `record-fixtures.sh` "via plain `std::process`" (a shell script cannot use
  `std::process`) and `gd-cli record` (DESIGN.md:1176, DESIGN.md:2426).
- Fix: record in two stages.
  - Week 1, `record-fixtures.sh` (bash, no Rust): info, mod, query NDJSON, plain build BEP, test transcripts,
    test.xml, `--script_path`. Use a **hand-materialised** aspect for infos and aquery: copy the IA files with
    hand-fixed loads into `fixtures/ws-*/.bazelbsp`, gitignored and produced by the script.
  - After WP8: re-record with `gd-cli record`.
  Drop the "`std::process`" wording.

### 19. Recorded-fixture layout disagrees across three packages. **major**
- Evidence: WP6 uses `fixtures/recorded/{bazel-7.7,bazel-8.2,bazel-9}/{info.txt,…}`, keyed by version
  (DESIGN.md:811-812). WP8 uses `fixtures/recorded/ws-multilang/infos/`, keyed by workspace (DESIGN.md:1000,
  DESIGN.md:2379). gd-cli uses `--out fixtures/recorded/<name>` (DESIGN.md:1176).
- Fix: make `fixtures/recorded/bazel-<ver>/<ws>/{info.txt, semantics.txt, dump_repo_mapping.txt, show_repo.*,
  mod_graph.json, query.ndjson, label_kind.txt, aquery_filewrites.json, infos/*.json, bep-{sync,build,test}.json,
  test-output/<lang>.txt, testlogs/<lang>/test.xml, run-scripts/*.sh, transcripts/*.json (#15)}` normative, with a
  `MANIFEST.md`. Note the disk cost: each extra Bazel version needs its own install base (~0.5 GB). Make 7.x and 9.x
  optional and say so in WP6's acceptance, which currently requires "7.x, 8.x, 9.x" (DESIGN.md:2342). Until then,
  hand samples are the gate.

### 20. Timing assertions in debug and unit tests will be flaky. **minor**
- Evidence: "< 20 ms (release, native)" (DESIGN.md:2266), "≤ 150 ms native debug" (DESIGN.md:2297), "< 10 ms on a
  2 000-line BUILD" (DESIGN.md:2312), "each call < 20 ms native debug" (DESIGN.md:2464). `cargo test` runs debug
  builds in parallel threads.
- Fix: put all timing tests behind `#[ignore]` and run them with `scripts/perf.sh`
  (`cargo test --release -- --ignored --test-threads=1 perf_`). Each assertion uses 3× its budget, and the real
  budget is printed. The DoD runs perf.sh only for WP1, WP3, WP4 and 13a.

### 21. WP1's parser acceptance "top-level element count" is not defined against the golden format. **minor**
- Evidence: DESIGN.md:2260-2262. The HG goldens are PSI dumps (`FILE` followed by two-space-indented nodes, including
  `PsiWhiteSpace`/`PsiComment`; I checked `pluginTests/testData/starlark/parser/complex/*.txt`).
- Fix: define it as the "number of lines matching `^  Starlark\w+\(` (depth-1 nodes, excluding `PsiWhiteSpace`,
  `PsiComment` and `PsiElement`)". Read the goldens from the copied `third_party/hirschgarten/starlark-syntax/testdata`,
  not from `_ref`. The same applies to WP3: its acceptance is skipped when `_ref` is missing (DESIGN.md:2295), so
  commit a checksum of the 19 raw inputs and test the generated data against that.

## D. Ordering, critical path and package size

### 22. "All of WP1–WP12 start in parallel" understates real dependencies; the §5.4 diagram is missing edges. **major**
- Evidence: DESIGN.md:2469-2481.
  - Missing edges: WP2 → WP5/WP6/WP8/WP10; WP5 → WP8 (`ProjectView` in `scope`/`model`); WP6/WP7 → WP10; WP3 → 13a.
  - WP4 must "use small hand-built ASTs" (DESIGN.md:2301). Hand-building ASTs for ≥ 3+2 cases × 18 inspections is not
    realistic, so WP4 is in practice serial after WP1.
  - WP11 cannot run a single scenario while `gd_bazel_cli::sync_build` and the other functions it calls are `todo!()`
    stubs.
- Fix: add **early "v0" deliveries** with dates and re-draw the DAG:
  - Day 3:
    - gd-label `parse`/`patterns`/`RepoMapping` (WP2).
    - gd-index (#14).
    - gd-starlark-syntax `lex`/`parse`/`ast` without recovery polish (WP1).
    - gd-bazel-cli builders, `status_of`, `parse_info` (WP6).
  - Week 1: gd-bep `BepReader`/`BepModel`/`console` (WP7), gd-projectview `parse`/`load`/`derived_patterns` (WP5).

  Each v0 is "implemented, not stubbed, unit-tested on the happy path". The real critical path then is
  WP0 → WP6v0/WP7v0/WP2v0 → WP8 → WP11 → WP12b/13c, and the editor path WP0 → WP1v0 → WP4 → 13a.

### 23. The riskiest assumptions are scheduled last. **major**
- Evidence: U-1 (aquery) feeds A10b, `sync_aquery`/`aquery_out` (DESIGN.md:772, DESIGN.md:806-809) and two WP11
  scenarios (DESIGN.md:2420-2421). Its verdict is a WP12 deliverable, due at the end (DESIGN.md:2441). U-8, U-15 and
  U-19 shape WP10 and WP6 parsers the same way. The aspect copy lives only in `/tmp/hg-research/intellij-aspect`
  (DESIGN.md:2362-2364).
- Fix: add **WP0.5 "spikes", 2 days, one engineer, before WP6/WP8/WP10 freeze**:
  - (a) Copy IA into `third_party/intellij-aspect/` with PROVENANCE (moved here from WP8, so `/tmp` no longer matters).
  - (b) Apply the D9 patch to a hand-materialised aspect on ws-minimal with Bazel 8.2.0 (#17).
  - (c) Verify U-1: run aquery with `--include_file_write_contents` and check that deps' FileWrites appear.
  - (d) Verify U-19, U-8 and U-15 with three Bazel commands each.

  Write the verdicts to `fixtures/recorded/VERIFICATION.md`. If U-1 is false: delete A10b, `sync_aquery`, `aquery_out`
  and the two scenarios from scope before anyone implements them.
- U-2 cannot be checked without a running IDE (verify-run-test-ui.md:268-269). Implement **both** the timer path and
  the fallback (notification action → `start_run`) in 13b, selected by one `const RA_TIMER: bool`, with MockHost tests
  for both paths. A runtime verdict then means flipping one constant.

### 24. WP8, WP11 and 13a are each several engineer-weeks; WP0 is underestimated; nothing is sized. **major**
- Evidence: WP8 covers aspect, rulesets, info serde with textproto fallback, paths, graph, scope, index, model and
  snapshot (DESIGN.md:2368-2372). WP11 covers all state machines, persistence, recovery, FakeIo and 14 scenario groups
  (DESIGN.md:2412-2422). 13a covers the providers of four languages plus world, buildindex, indexer, rename and buildifier
  (DESIGN.md:2445-2447). Only WP0 has an estimate ("~1 day", DESIGN.md:2240).
- Fix: give each package S/M/L/XL sizes and split the XL ones:
  - WP8 → WP8a: aspect + rulesets + PROVENANCE + the live smoke test (#17). WP8b: info/paths/graph/snapshot.
    WP8c: `model` (source roots, libraries), given to WP9's engineer, who consumes it anyway.
  - WP11 → WP11a: HostIo/FakeIo/job runner/queue/persistence/recovery. WP11b: quick/full/partial sync state machine.
    WP11c: build, files-changed, runconfigs, model-write requests.
  - 13a → 13a-1: Starlark editor (world, buildindex, doccache, providers, indexer, rename).
    13a-2: projectview/bazelrc/bazelversion providers and buildifier.

### 25. WP12 mixes week-1 work (fixtures, recording) with post-WP11 work (gd-cli e2e). **major**
- Evidence: DESIGN.md:2425-2441. Its acceptance needs `scripts/e2e.sh` passing, which needs the full engine.
- Fix: split it.
  - **WP12a** (week 1): ws-minimal, ws-multilang (record provenance from HG `integrationTests/testProjects/
    simpleMultiLanguageTest`, Apache-2.0, in `fixtures/ws-multilang/PROVENANCE.md`), stage-1 `record-fixtures.sh`,
    layout #19.
  - **WP12b** (after WP11b): `StdHostIo`, `gd-cli`, `e2e.sh`, stage-2 recording.

### 26. There is no package for runtime verification and the Appendix B items marked "runtime". **major**
- Evidence: §6.6 (DESIGN.md:2539-2543) and U-2, 3, 4, 9, 11, 13, 14, 16, 17, 18, 20 (DESIGN.md:2607-2625) have no
  owner, no time and no exit criterion. Every 13x acceptance is a MockHost or static check (DESIGN.md:2455-2465). As a
  result, M2 and M3 can be declared "done" without the plugin ever having loaded in OpenIDEA.
- Fix: add **WP14 "Runtime bring-up"**, gated on access to any OpenIDEA build ≥ API 1.21 (a prebuilt binary is fine;
  D3 only forbids building it here). It owns the §6.6 checklist, records a verdict for each runtime U-n in
  `docs/runtime-verification.md`, and opens fixes against 13a/b/c. Define M2/M3 as "WP14 checklist sections 1–n pass",
  not "packages merged". Also add a **walking skeleton** to 13c in week 1: activate, `sync` command, `gd.tick`
  timer, one status item and one Starlark highlight, built to wasm under the 12 MiB budget. This finds SDK and
  manifest surprises before 13a/13b build on top.

### 27. The milestone composition is inconsistent with ownership. **minor**
- Evidence: M3 lists "WP9 + 13c → … JVM debug" (DESIGN.md:2487). JVM debug is `run/prepare.rs` in 13b
  (DESIGN.md:1205, DESIGN.md:2008-2011) plus WP10 `debug_patch`. M2 already includes 13c (DESIGN.md:2485).
- Fix: M3 = WP9 + WP8c + 13c (model-write path, `apply-ide-settings`, `.gitignore`) and move JVM debug to M2 with 13b
  and WP10. Also make NOTICE consistency checkable: `plugin/LICENSE` and `plugin/NOTICE` (13c) must stay
  byte-identical to the root copies (WP0). Add that assertion to the manifest lint test (§6.3).

---

## Proposed revised order (summary)

```
Day 0-2  WP0 (stubs w/ allow(unused), exports.rs/state.rs/routers, plugin.toml copy, xtask dispatcher, gd-core+testutil)
Day 0-2  WP0.5 spikes (IA vendoring, D9 smoke, U-1/U-8/U-15/U-19 verdicts)        ← decides A10b scope
Day 1-3  v0: gd-label, gd-index, syntax lex/parse, bazel-cli builders              ┐
Week 1   v0: gd-bep reader/model/console, projectview parse/load; WP12a fixtures   │ all other WPs continue in parallel
         13c walking skeleton in wasm                                              ┘
Week 2+  WP4 (on real parser), WP8a/b/c, WP9, WP10; WP11a → WP11b → WP11c
Then     WP12b e2e; 13a-1/13a-2/13b/13c full; WP14 runtime bring-up gates M1–M3
```
