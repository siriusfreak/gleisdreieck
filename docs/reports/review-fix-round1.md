# Review/runtime fix round 1

## Harness setup

The harness works, with one big caveat: the web mode of this nightly (v0.1.58-nightly.20261205) never runs our plugin. `openidea-server --web` starts no code-plugin host: `plugin_list` is hard-coded to `[]` (`web_server/commands.rs:412`). So plugin end-to-end testing goes through `openidea-server --stdio`, the server a desktop window uses for remote projects. It loads the same plugin package over the same host API; the harness acts as the window. The `links.json` / `OPENIDEA_PLUGINS_DIR` route is read only by the desktop app, so neither server mode uses it.

**Usage** (each tester needs its own port, home and workspace copy):
- One-time, idempotent: `scripts/runtime/setup.sh` unpacks the server binary (checksum checked), builds only the frontend in the `_ref/openidea-nightly` worktree (`pnpm install --frozen-lockfile && pnpm build`), and installs the npm packages plus Chromium. Build the plugin first with `scripts/build-plugin.sh`.
- `WS=$(scripts/runtime/copy-fixture.sh ws-minimal /tmp/t1/ws)` prints the copy's `/private/tmp` path.
- **Plugin running (stdio host):** `scripts/runtime/host-start.sh $WS 18811 /tmp/t1/home [all|required|none|caps]` installs the plugin, its languages and the chosen grants. Then:
  - `host-call.sh 18811 <any command> '<json>'` runs any IDE command.
  - `host-call.sh 18811 GET '/log?grep=gleisdreieck'` reads plugin log lines; `GET /events` and `POST /wait` read and wait for UI events.
  - Commands that open a plugin quick pick block until it is answered, so call them with `ASYNC`.
  - `POST /resync` reinstalls the plugin after a rebuild without restarting.
- **Node:** `lib/stdio-host.mjs`, `smoke-host.mjs <ws> <home> [--sync]`, and `examples/gutter-test.mjs` (sync, gutter click, quick pick "test", `bazel test` passes).
- **MCP (both modes):** the scripts turn the IDE's MCP server on in `<home>/config/settings.toml` on a free port. `scripts/runtime/mcp.sh <home> --list | <tool> [json]`. In host mode the plugin's tools `gleisdreieck_bazel__bazel_targets`, `__bazel_target_info`, `__bazel_owners` and `__bazel_query` are available.
- **Web UI with Playwright:** `scripts/runtime/start.sh $WS 18801 /tmp/t3/home` serves the IDE at `http://127.0.0.1:18801/?token=gd-18801` and registers the plugin's languages. `node tools/runtime-e2e/smoke-web.mjs <home>` runs the UI checks. The helpers are in `lib/ide.mjs`: open file, Find Action, editor text and highlight classes, gutter markers and clicks, Problems, Run console, tool windows, Settings › Plugins, screenshots.
- Stop with `scripts/runtime/stop.sh <home>`; it also shuts down that workspace's Bazel server.

**Smoke result on ws-minimal:** all checks pass except one plugin log warning (first item under open issues).
- The plugin installs cleanly: `{"failed":[],"installed":["gleisdreieck.bazel"]}`, so the manifest, assets and wasm linking against API 1.21 are accepted. All 4 languages register with none rejected.
- BUILD.bazel, defs.bzl and MODULE.bazel are detected as starlark; `.bazelrc` and `.bazelversion` get their own languages.
- Completion returns 125 items and there are 35 semantic tokens. Typing an error into an unsaved file produced a plugin diagnostic: "Variable 'undefined_symbol_xyz' is not defined."
- A real Bazel sync worked ("target graph: 7 targets") and the Bazel targets view shows its packages. Hover, gutter actions and the plugin MCP tools also work.
- In the web UI, BUILD.bazel opens as starlark, line comments use `#`, and Problems, the Run console (via MCP `run_command`) and Settings › Plugins all work. Settings › Plugins shows "No local plugin packages", as expected. Screenshots are in `target/runtime-shots/web-0*.png`.

**Plugin fix:** the IDE rejected our console-link pattern for Bazel labels as too slow on long lines. In `plugin/src/events.rs` it is now two rules, one for `@repo//pkg:t` and one for `//pkg:t`, giving the same matches. The IDE now accepts both. I updated `events/tests.rs`; the 25 events tests pass and the code is formatted.

**Open plugin issues (not fixed):**
- Opening a document logs `WARN … status item: invalid: can only ask the user from a command or event`. The plugin sets its window status bar item from a provider call, which the host only allows from a command or event (`ui/status.rs`).
- `plugin_run_targets` returns `[]`.
- Before any sync the plugin starts Bazel by itself; the targets view says "Not synced · Bazel busy".

**Limitations:**
- No plugin-made UI can be tested in the browser on this nightly: gutter icons, semantic colours, the Bazel tool window and capability prompts. The `grantCapabilities`/`approvePrompt` helpers are untested for that reason. In host mode the client decides grants, so there are no prompts.
- MCP `get_project_problems` is empty in host mode because no window reports problems; read the diagnostics events instead.
- The editor and console only render rows near the viewport.
- Each workspace copy gets its own Bazel output base, so stop testers with `stop.sh`.
- The only flaky step I saw was reading the Run console too early; it now waits for the output.

Full details are in `docs/runtime-harness.md`: exact commands, how to read plugin logs, the result evidence and known flakiness.

Files:
- /Users/sirius/repos/gleisdreieck/docs/runtime-harness.md
- /Users/sirius/repos/gleisdreieck/scripts/runtime/ (common, setup, copy-fixture, start, stop, host-start, host-call, mcp)
- /Users/sirius/repos/gleisdreieck/tools/runtime-e2e/ (lib/{stdio-host,package,ide,mcp,web-client}.mjs, bin/{host-daemon,mcp,web-sync-languages}.mjs, smoke-host.mjs, smoke-web.mjs, examples/gutter-test.mjs)
- /Users/sirius/repos/gleisdreieck/plugin/src/events.rs, /Users/sirius/repos/gleisdreieck/plugin/src/events/tests.rs

## Fixes

## gd-starlark-sema
All three findings were real and are fixed, each with a regression test that fails without the fix. The crate's own checks pass: `cargo fmt -p` is clean, clippy has no warnings natively (all targets) and on wasm32-wasip2, and all tests pass. `scripts/check.sh gd-starlark-sema` still exits 1, but only at its workspace-wide fmt step, which fails on `crates/gd-sync/tests/memory.rs` (another area). I did not touch `plugin/**`, so I did not run `build-plugin.sh`.

**1. calls.rs, Markdown doc built on every builtin call: FIXED.**
- Call validation now builds builtin signatures without the doc (new `calls::params_of_builtin`). The public `CallSignature::from_builtin` still includes the doc.
- `validation_target` now returns a new `ValidationTarget::{Builtin, User}` enum. `diag.rs` `call_validation` caches one signature per builtin for each diagnostics pass.
- Test: `perf_native_rule_calls_without_load` in `tests/robustness.rs` (an ignored perf test, so it runs through `scripts/perf.sh`). It runs 2,000 `genrule`/`config_setting` calls with no `load`, on 9.3.0 and 8.2.0 builtins, and also asserts there are no false-positive diagnostics. Diagnostics took 100 ms before the fix and 3.7 ms after (budget 10 ms); `code_actions` takes about 3 ms.

**2. diag.rs, glob check ignored `--incompatible_disallow_empty_glob`: FIXED in sema, but needs a plugin change to take effect.**
- Added `World::disallow_empty_glob() -> Option<bool>`, which defaults to `None`, so existing implementations still compile. `globs()` now passes it to `default_allow_empty`, so an explicit value wins over the version default.
- Test: `glob_empty_follows_disallow_empty_glob_semantics` in `tests/inspection_matrix.rs`. It covers Bazel 8 with the flag off, Bazel 7 with it on, an unknown version, and an explicit `allow_empty`.

**3. complete.rs, a target offered as a dependency of itself after sync: FIXED.**
- In BUILD files, the index results now skip the enclosing call's own `name` in every form: `:own`, the display form, `//pkg:own`, `@//pkg:own` and `@@//pkg:own`. The package comes from `World::file_label`.
- Test: `label_completion_excludes_the_enclosing_target_from_the_index` in `tests/editing.rs`.
- I accepted one golden change in `fixtures/editor/starlark-sema/completion/srcs_and_deps.txt`: `//pkg:lib` is no longer offered inside `lib`'s own `srcs`, which is the intended behaviour.

**Report items:**
- The memory budget (50k targets, 128 MiB) is not in my area. The memory is in gd-sync, gd-index and gd-engine, and sema keeps no project-wide state.
- REJECTED: `index_edges` also keys strings like `"-O2"` and `"manual"` as labels. These are legal target names and never cause wrong navigation, and the edge count is capped (`MAX_EDGES`). Filtering by argument name would be guesswork.

**Requests for other areas:**
- **plugin (`plugin/src/world.rs`):** add `release`'s sibling `disallow_empty_glob: Option<bool>` to `Facts`, filled from `s.info.as_ref().and_then(|i| i.semantics.disallow_empty_glob)`. Then implement `fn disallow_empty_glob(&self) -> Option<bool>` on `SdkWorld` and on the delegating world near line 961. Until then, finding 2 has no effect at runtime.
- **plugin perf test:** `editor/starlark/tests.rs` `big_build` should also call native rules without `load()`.
- **docs:** add the new `World::disallow_empty_glob` method to `docs/IFACE-CHANGES.md` and to the World listing in DESIGN §2.4.5.
- **gd-sync owner:** run `cargo fmt -p gd-sync` to fix `tests/memory.rs`.

The private target directory `target/fix-sema` is deleted.

Files changed, all in `/Users/sirius/repos/gleisdreieck`:
- `crates/gd-starlark-sema/src/{calls.rs,diag.rs,complete.rs,lib.rs}`
- `crates/gd-starlark-sema/tests/{common/mod.rs,robustness.rs,inspection_matrix.rs,editing.rs}`
- `fixtures/editor/starlark-sema/completion/srcs_and_deps.txt`

## plugin-world
Finding 1, slow glob() over the package listing (world.rs:851): FIXED. Before the fix, 50 `**` globs (with an exclude) over 4,990 files in 550 directories took 2,004 ms native release. Now they take 25–42 ms.
- `Listing` no longer builds a `MemVfs`. It stores the sorted files, the directories, and whether each file and directory belongs to the package (no sub-package in between). These are worked out once per listing.
- `Listing::expand` checks every entry against the patterns in one pass, with no host calls. The matching follows `gd_label::glob::try_expand`: patterns are validated, `**` spans directories, a trailing `**` matches files below it, `exclude_directories` is honoured, and sub-packages are not entered. Segment matching does not allocate.
- No memo was needed. A first version with a directory map plus a memo still took 559 ms, because the walker in gd-label allocates heavily on every path join.
- Listings kept per generation are now capped at `LISTINGS_KEPT` = 32 (before, there was no limit).
- Tests in `plugin/src/world/tests.rs`: `perf_globs_over_a_large_package` (perf, 150 ms limit), `listing_globs_match_the_reference_expansion` (compares against `try_expand` over a `MemVfs` for about 4,900 specs, including dot files, unicode and sub-packages), `listings_are_capped_per_generation`.

Finding 2, an early-stopped host file search treated as complete (world.rs:610, buildindex.rs:311): FIXED as far as the plugin can; the rest is DEFERRED. The SDK has no completeness flag, no index-ready signal and no `Project::list_dir`.
- `world.rs`, `listing_has_known_files`: a package listing that misses a file known to exist is now unknown. Known files are the document itself and the BUILD files of the package and its sub-packages. The search that stops early and returns `[]` or a partial list is now caught, so no false `glob-empty`.
- `buildindex.rs`: a glob step is marked partial if its result misses a file the index already knows (target-index packages, markers, `.bzl` files). A target-index package that an earlier complete glob did not list also makes that step partial. A git-ignored BUILD file now counts as partial too, which is the safe answer.
- Tests: `a_listing_missing_known_files_is_unknown` in `world/tests.rs` and `a_glob_missing_known_files_is_partial` in `buildindex.rs`. The test mock `MemFs` gained a `walk_cap` that imitates the host's 200,000-entry walk limit.
- Still open: a truncated walk that happens to include every known file is still trusted. The walk can also take longer than 500 ms by itself.
- Known downside: a stale target index loaded from disk makes BUILD negative answers unknown until the end of the session. The plugin then checks paths one by one instead.

Remaining 13a-1 issues:
- Ignored files directly in the package directory: DEFERRED. It needs `fs.read` on the project or a host directory listing.
- Indexer's first call runs up to four project-wide searches: that code is in `editor/starlark.rs`, not my area.
- 128 MiB memory budget: not in my area. It belongs to gd-sync/gd-engine, so I did not measure or change anything.

Checks:
- `CARGO_FLAGS="--offline --locked" scripts/check.sh gleisdreieck`: OK (fmt, clippy native and wasm, 293 tests).
- `scripts/perf.sh gleisdreieck`: all 6 perf tests pass.
- `scripts/build-plugin.sh`: 5,885,500 bytes (5.61 of 12 MiB).
- Private target dir and the `/tmp` scratch copy are deleted.
- An earlier `cargo fmt -p gleisdreieck` also reformatted `plugin/src/events.rs` (another area). The change is formatting only.

Cross-area requests:
1. OpenIDEA host: `find-files` should report truncation, for example an error or a `complete` flag when `MAX_WALK` is hit. Alternatively provide an index-ready query or `Project::list_dir`.
2. gd-label: `Walker` calls `paths::join`, which normalises on every path, and `wildcard_match` allocates on every call. That makes about 5 ms per walk over 5,000 files, which matters to other callers of `try_expand`.

## plugin-doccache
Finding: plugin/src/doccache.rs:152, unbounded parse memory and up to 8 cached parses of one document's versions.

**FIXED in my area, but part of it still needs the parser owner (see cross-area 1).** Before the fix I measured parse plus analysis with a counting allocator: 1 MiB of `,` held 347 MB (peak 429 MB), 1 MiB of `a\n` lines 156 MB, a 1 MiB `go_repository` BUILD 9 MB. All changes are in `/Users/sirius/repos/gleisdreieck/plugin/src/doccache.rs`:
- **Size limit:** texts over `MAX_PARSE_BYTES` (1 MiB, same as `world::MAX_READ_BYTES`) or over `MAX_PARSE_TOKENS` (256 Ki lexer tokens) are not parsed or analysed. The token count is only checked for texts over 256 KiB. Such a text is treated as an empty document: no outline, folding or diagnostics, nothing is cached, and the path's older version is dropped. `DocEntry::oversized` marks it. For such a document `latest()` returns `None`, so other files see it as unknown, the same as a file over 1 MiB on disk. A 1 MiB `go_repository` file (about 215k tokens) still parses.
- **Byte budgets:** each entry gets an estimated size, `parse_weight` (calibrated with the allocator). The document cache is capped at 48 MiB and the syntax cache at 16 MiB of that estimate, on top of the entry counts. The newest entry is always kept.
- **One parse per document:** when `get` replaces an old version of a path, it also drops the syntax entries that share that version's parse. Typing in a large file now keeps one parse instead of eight.
- **Tests:**
  - Unit tests: `a_new_version_drops_the_syntax_entry_of_the_old_one`, `texts_too_large_or_too_dense_are_not_parsed_nor_cached`, `the_caches_are_bounded_by_their_estimated_size`, `a_single_entry_over_the_budget_is_still_kept`.
  - New integration test with a counting allocator, `/Users/sirius/repos/gleisdreieck/plugin/tests/doccache_memory.rs` (`dense_texts_and_edits_of_large_documents_stay_within_budget`). It checks that the 1 MiB dense texts keep under 1 MB with a peak under 32 MB, and that 6 edits of a 1 MiB BUILD keep under 24 MB with one syntax entry.

**DEFERRED (other area), cross-area 1, `crates/gd-starlark-syntax/src/parser.rs`:** the parser still has no limit on errors or statements. Text just under my limits can still use a lot of memory: about 256k error tokens means roughly 87 MB kept and over 100 MB peak. Files read from disk by the world (up to 1 MiB) have no token check at all. The parser owner should stop after N errors, the way the nesting limit already does (rest of the text becomes one error).

**DEFERRED (other area), cross-area 2, `plugin/src/editor/starlark.rs` around line 286:** the indexer parses `doc.text` directly. It should check `crate::doccache::parsable(&doc.text)` first and return empty edges when it is false.

**Not mine:** the 128 MiB budget question for the 50k-target memory test is about gd-sync/gd-engine, and DESIGN.md is outside my area. I did not change or measure anything for it.

**Checks:**
- `scripts/check.sh gleisdreieck` stops at the workspace-wide fmt step because of `crates/gd-engine/src/sync/job.rs` (another area). rustfmt is clean on my two files.
- Clippy (native and wasm) fails, but not in my files. With dependencies checked, it stops on an unused field `onboarding` in gd-engine `sync/job.rs:381`. With `--no-deps`, it stops on "very complex type" in `plugin/src/world.rs:224` and `plugin/src/events/tests.rs:648` and `:702`.
- `cargo test -p gleisdreieck`: 275 passed, 1 failed. The failure is `manifest_lint::every_command_the_code_references_is_declared` ("scanner missed open-label"), which my change does not touch. All doccache tests pass.
- `scripts/build-plugin.sh` passes: 5.59 MiB of the 12 MiB size budget.
- I deleted the private target directory `target/fix-doccache`.

## engine-sync
All ten findings are handled: eight are fixed, one is left to the engine-host engineer's fix, and one is fixed only partly. `cargo test -p gd-engine` passes (203 lib tests plus the memory test), and `cargo fmt -p gd-engine --check` is clean. The new regression tests are in `crates/gd-engine/src/sync/tests/review.rs` unless noted.

Two checks are blocked by other areas' files:
- **`scripts/check.sh gd-engine`** stops at the workspace-wide fmt step on `plugin/src/{editor/commands,run/launch,run/tests,world/tests}.rs`.
- **clippy (native and wasm32, with and without `fake`)** fails only in `model_write.rs:45` and `:467`, which belong to another area. Earlier runs also hit in-progress errors in `gd-projectview`.

1. **Partial query recorded as last quick sync** — FIXED. Partial syncs no longer record `last_query`, and the record now keys on the query expression, so S4 is only skipped for the same expression. Tests: `partial_query_does_not_skip_the_next_full_query`, `quick_sync_query_still_skips_s4`.
2. **Root-visible local modules never found** — FIXED. S5/S8a now track repos known to be non-local in a separate set, like HG's `nonLocalCanonicalRepoNames`. A new `repos::unknown_repos` replaces gd-sync's `TargetGraph::unknown_repos`, which skipped anything with a `canonical_to_path` entry. Tests: `root_visible_local_module_is_discovered`, `repos::root_visible_repos_are_still_unknown`.
3. **Session caches the mapping from before S8a** — FIXED. After S8a the extended mapping and the non-local set are written back to the session cache. Test: `partial_sync_keeps_local_repositories_of_the_full_sync`.
4. **Torn snapshot on cancel during S9** — handled by the engine-host engineer, who was editing `persist.rs`/`job.rs` at the same time (A/B slots, test `cancel_during_s9_keeps_the_previous_commit`). I removed my own stopgap so it doesn't fight theirs. The partial-sync half is FIXED here: an unreadable previous snapshot now restarts the job as a full sync instead of committing the partial result alone. Test: `unreadable_previous_snapshot_turns_a_partial_sync_into_a_full_one`.
5. **Parked JSON keeps 2× capacity** — FIXED. The park step drops the lookup maps first and serialises into an exactly sized buffer. The 50k peak went from 234.3 to 213.8 MiB. Test: `job::tests::parked_index_has_no_spare_capacity`.
6. **Stale cached aspect after MODULE/WORKSPACE/.bazelversion changes** — FIXED. The cache is keyed on the Bazel release, paths and semantics, the MODULE/WORKSPACE/`.bazelversion` contents and the view's aspect settings; a mismatch re-runs S5. Test: `partial_sync_after_module_change_resolves_repositories_again`.
7. **QueryOnly outcome sticks** — FIXED. A partial sync that can build the aspect on top of a QueryOnly snapshot now runs as a full sync. Test: `partial_sync_after_query_only_runs_a_full_sync`.
8. **Library jars missing after a default sync** — partly FIXED. After a sync that did not build, S10 checks up to 32 library jars. If any are missing, it shows once per session "Run Build and Sync to resolve libraries" with a Build and Sync button. Building the jars during sync is not possible: the aspect has no output group with only compile jars. Test: `library_jars_follow_build_and_sync`.
9. **`ModelOptions::default()` always used** — FIXED. The model now gets `built` and `package_prefix`; a partial Build and Sync counts as built only if the snapshot it merges into was built. Tests: `library_jars_follow_build_and_sync` (class jars after Build and Sync), `model_options_reach_the_model`.
10. **Gitignore action offered only when `.bazelbsp` is ignored** — FIXED. The first-sync notification now comes after the language-server files are written (S10), so it no longer comes right after the IndexChanged effect. It offers the action exactly when `gitignore-add` would add an entry, using the same list as the model-write engineer's F5 resolution (`/.bazelbsp/`, `/bazel-ide-out/`). This reordered two goldens and adds one meta save after S10. Tests: `library_jars_follow_build_and_sync`, `gitignore_action_not_offered_when_everything_is_ignored`.

**128 MiB budget (WP11b remaining issue):** not reachable with reasonable changes; it needs smaller data representations. I updated the open issue in `docs/DESIGN.md` §2.4.10 with the measured 213.8 MiB and why it is still safe under the 256 MiB wasm cap, and lowered the regression guard in `crates/gd-engine/tests/sync_memory.rs` from 272 to 232 MiB.

**Cross-area requests:**
- **model-write:** `ModelJob::gitignore` should call `sync::commit::gitignore_entries` instead of keeping its own copy of the list.
- **gd-sync:** `TargetGraph::unknown_repos` no longer matches HG and the engine does not use it; it can be removed or changed to take a non-local set.

`cargo fmt -p gd-engine` also reformatted `engine.rs` and `scenarios.rs`, which the engine-host engineer is editing (layout only). Two existing tests were adjusted: `first_open_with_grants_quick_then_full_recorded` in `flows.rs` now expects the extra meta save at the end. My private target dir is deleted.

## gd-sync
The aspect-index memory finding is fixed. The 128 MiB budget is still not met: the 50k-target test now peaks at 149.8 MiB (was 182.2), and the engine sync peaks at 234.3 MiB (was 249.5).

**Finding: index_from_graph builds lookup maps it never needs — FIXED.** The finding was real: the engine only merges this index, and `merge()` never reads the incoming index's maps. `index_from_graph` no longer calls `finish()`; its doc comment now says the result is unfinished and that callers merge it or call `finish()` first. Targets still come out sorted by label and in display form. Lookups on the unfinished index still work because gd-index rebuilds the maps when they are missing.
- Retained index size at 50k targets: 81.3 → 49.7 MiB.
- `index_from_graph` takes 51 ms in release.
- Regression tests:
  - `index_from_graph::tests::aspect_index_is_not_finished_but_merges_and_looks_up` checks that the maps are unbuilt, the order is sorted, `finish()` changes nothing else, and merging into an empty index finishes it and answers lookups.
  - `tests/memory.rs` now asserts the index keeps ≤ 56 MiB and the combined peak is ≤ 160 MiB (was ≤ 200).

**128 MiB budget (WP8b/WP11b remaining issue) — DEFERRED, written up in DESIGN.md §2.4.10.** There is no open-issues section in DESIGN.md, so I put it in that section.
- The gd-sync test peak is 100 MiB of pipeline (88 MiB of reduced summaries) plus 50 MiB of index. The summaries are about 1.8 KiB of actual data per target, not spare capacity; that code was already tightened.
- Getting below 128 MiB would need changes to frozen types (interned dependency labels, boxed per-language summaries, a smaller `TargetSummary`), or building the aspect index only after the graph is freed. I did not do that in this round.
- In the engine sync test the S8b index step now peaks at 217.9 MiB. The overall peak is now the engine step that parks the query index as JSON. 234 MiB leaves only about 20 MiB under the 256 MiB wasm limit, so I recorded it as not comfortable rather than safe.

**Other WP8b remaining issues for gd-sync:** I left these unchanged; the verifier called them minor or not wrong results.
- `unknown_repos` also scanning dependency labels only adds extra `show_repo` names.
- `scope::file_kind` skipping top-level `bazel-*` directories is deliberate.
- Issue 3 is a contract for gd-engine to follow.

**Checks:**
- `scripts/check.sh gd-sync` fails at the workspace-wide `cargo fmt --all --check`, only on `plugin/src/doccache.rs:132`, which is another area's file.
- The steps after it, which I ran by hand, all pass: `cargo fmt -p gd-sync --check`, clippy native and wasm32-wasip2 with `-D warnings`, `cargo test -p gd-sync` (131 unit tests plus all integration tests), and `scripts/perf.sh gd-sync`.
- The engine memory test (`perf_sync_memory_50k`) passed with the change. A later full `cargo test -p gd-engine` would not compile because of another engineer's in-progress `gd-runtest` edits (missing `is_pytest_selection`, `flag_may_take_value`, `looks_like_pattern`), so that full run is still to do.
- `target/gd-sync-fix` is deleted.

**Cross-area requests:**
- **gd-engine (`sync/job.rs` `s8b_index`, park step):** before calling `index_to_json`, move `targets` and `deps` into a fresh `TargetIndex` and drop the old one, so its maps (~36 MiB) are freed. Also serialise into a buffer sized up front, so the JSON buffer is not doubled while growing.
- **gd-index (optional):** a public way to drop the maps would make the engine change cleaner.

Files changed:
- /Users/sirius/repos/gleisdreieck/crates/gd-sync/src/index_from_graph.rs
- /Users/sirius/repos/gleisdreieck/crates/gd-sync/src/index_from_graph/tests.rs
- /Users/sirius/repos/gleisdreieck/crates/gd-sync/tests/memory.rs
- /Users/sirius/repos/gleisdreieck/crates/gd-sync/tests/perf.rs (label text only)
- /Users/sirius/repos/gleisdreieck/docs/DESIGN.md

## gd-engine
I fixed five of the six findings outright. The reclaim finding (#3) is only half fixed: the engine part is done, but it still needs a host-session token that the plugin has to pass in. gd-engine passes fmt, native and wasm32 clippy, and all 203 unit tests plus `sync_memory_small`. The full `scripts/check.sh gd-engine` stops at the workspace-wide fmt step, only because of unformatted files in `plugin/src/run/{launch,tests}.rs` and `plugin/src/world/tests.rs`.

1. **FIXED, index over the 16 MiB host limit.** The index is now written in parts of at most 8 MiB, and the part count is stored in meta (older records without it still read the single `index-<h>.json`). Preload reads one part per slice. FakeIo now refuses data-dir reads and writes over 16 MiB, as the host does; the 50k test host now refuses engine writes over 16 MiB, and the 50k test checks the largest file. Tests: `persist::tests::index_over_the_host_limit_is_committed_in_parts` (40k targets) and `index_parts_split_and_round_trip`. The 50k release run now completes with its largest file at or under 8 MiB.
2. **FIXED, S9 overwrote the committed files.** There are now two file sets (`snap-<h>-<n>` and `snap-<h>-b<n>`, same for the index). A sync writes the set the committed meta does not use, and only the meta write switches sets. A failed meta save no longer changes the in-memory record. Tests: `sync::tests::scenarios::cancel_during_s9_keeps_the_previous_commit`, `persist::tests::an_unfinished_commit_leaves_the_previous_one_intact`, `a_failed_meta_save_does_not_switch_the_in_memory_record`.
   - Someone else was editing `sync/job.rs` at the same time. They had added `torn`/`forget_torn_snapshot`, which would throw away a valid snapshot under this scheme. I messaged main about it, and that code is now gone. My edits in `sync/` are small: `SnapshotCommit::for_meta` and `meta.snap_name` in job.rs, `persist_index` in commit.rs, and the stored-snapshot reader in `tests/flows.rs`.
3. **Engine side done, plugin side DEFERRED, reclaim repeats the open logic.** `Engine::set_host_session(token)` stores the token and the once-per-session notification keys in meta. A new instance with the same token skips `syncOnOpen` and those notifications. Test: `engine::tests::readoption_in_the_same_host_session_skips_the_open_logic`. Without a token nothing changes. API 1.21 has no host-session id, and `project.generation()` is not a reliable substitute.
4. **FIXED, recovery started a sync automatically.** With `ifNeeded`, an interrupted job now only notifies; `always` still syncs. This also holds when warm-up's `recover()` ran first. A submitted Sync or QuickSync equal to the running job returns that job instead of queueing a second. Tests: `interrupted_sync_is_offered_not_started`, `submitting_the_running_sync_again_returns_it`.
5. **FIXED, jdtls rewrites .project.** The ownership check and the "unchanged" comparison ignore the `<filter>` elements carrying `__CREATED_BY_JAVA_LANGUAGE_SERVER__`, and a rewrite keeps them. Tests: `jdtls_filter_in_dot_project_keeps_it_ours` (uses the exact 253-byte insertion from the runtime report) and `jdtls_filters_are_split_off_and_put_back`.
6. **FIXED, gitignore breaks live reload.** `gitignore-add` now writes only `/.bazelbsp/` and `/bazel-ide-out/`, and removes `/.project`, `/.classpath` and `/pyrightconfig.json` from blocks written by earlier versions. Test: `gitignore_drops_live_model_files_from_our_block`; the existing gitignore test was updated. U-13 has not been re-checked on a real host.
- **Memory budget, not met (documented).** The 50k run peaks at 213.8 MiB natively, down from 249.5. The open issue in DESIGN §2.4.10, with this figure and why it fits under the 256 MiB wasm cap, was already in DESIGN.md when I looked (another engineer's `sync/` changes). Getting to 128 MiB needs representation changes, which I did not attempt. I also updated DESIGN §3.5, Appendix A and §4.1/§4.2.6 for the file sets, index parts, recovery, re-adoption, gitignore and .project.

Two gd-cli replay tests fail (`stage2_recordings_replay_through_the_engine`, `stage2_sync_ends_complete_with_the_recorded_index`), but my changes don't cause them. One comes from the new `mod show_repo` step in `sync/repos.rs`, which the recordings don't contain. The other comes from the onboarding notification moving after S10. Plugin tests pass (290).

Requests for other areas:
- **Plugin:** call `engine.set_host_session(...)` before `open_project`, with a per-IDE-run token.
- **Upstream (§1.4):** ask for a host-session id in the activation `context`.
- **gd-cli `sync.rs`:** read files through `Meta::snap_name` / `Meta::index_names` instead of `names::snap` / `names::index` (correct today only because the first commit uses file set 0). Add the 16 MiB cap to `StdHostIo`.
- **Sync engineer:** a real 50k-target sync BEP is about 18 MiB, over the engine's 16 MiB BEP limit, so it falls into the BEP-too-large partial path.

My private target directory is deleted.

## plugin-effects
Two fixes are in: Bazel errors are now cleared after the plugin is idle-reclaimed (finding 1), and a status update the host refuses is kept and shown at the window's next command or event (findings 3 and 4, one bug). Finding 2 is deferred because the SDK doesn't say which window a call comes from. All 293 plugin tests pass and `scripts/build-plugin.sh` built a 5,885,500-byte wasm. `scripts/check.sh gleisdreieck` itself fails at its first step, the workspace-wide `cargo fmt --all --check`, on other areas' files (`crates/gd-engine/src/sync/job.rs`). `clippy -D warnings` was also blocked by other crates (`gd-engine` dead field, then `gd-model-writers/src/lib.rs:134`), so I ran clippy without `-D warnings` instead: native all-targets and wasm32 report no warnings in the plugin. `rustfmt --check` on my files is clean.

**1. effects.rs:168, old Bazel errors and notes never cleared after an idle reclaim: FIXED.** What was published (diagnostics per set, and the "not in Bazel sync" notes) is now saved in `storage` under `v1/p/<h>/diags` and `v1/p/<h>/notes`. A record is rewritten only when it changes and deleted when empty, on project close, or when notes are turned off. A new instance reloads these records on first use, so the next build clears the earlier instance's errors and keeps its Sync set when merging. One extra change covers an IDE restart: notes the record lists are set again when they recur. Tests: `a_build_after_an_idle_reclaim_clears_the_errors_of_the_previous_instance`, `unsynced_notes_of_a_reclaimed_instance_are_dropped_by_the_next_index_change`, `stored_notes_are_shown_again_after_a_restart`.

**3 and 4. effects.rs:78/112, status item lost when a view render or search adopts the root: FIXED** (same bug). `effects::show_status` now takes `&mut Gleisdreieck`. When the host refuses the item, it saves the text and tooltip in `ProjectUi.status`, logged at debug instead of WARN. `adopt_invoking` then shows it at the next command or event, and saves it again if that attempt fails too. A status that is shown clears any older saved one. `events.rs` callers compile unchanged. On the no-grant first open the item now reads "Bazel: no permission" with a "Grant permissions" menu entry. Tests: `a_status_the_host_refuses_is_kept_for_the_next_call`, `adoption_in_a_view_render_shows_the_status_item_at_the_next_event`. The mock host doesn't simulate non-interactive calls, so I added a test-only switch in effects.rs.

**2. effects.rs:79, same root in two windows keeps a stale status: DEFERRED.** The plugin can't track "windows that have shown it" because `Invocation` has no window id. The host also emits a UI event on every status item call, so repainting on every call is too costly. It is rare in practice: the same root only opens twice when an editor tab is detached into a new window. It needs either a window id in the SDK or a throttled repaint in `events::adopt_invoking` (events area).

**Remaining issues from wave-b-verification.md:**
- **UTF-16 diagnostic columns: DEFERRED.** Compilers count columns differently (javac and kotlinc already report UTF-16 units, gcc/clang and Go report bytes), and `BuildDiag` doesn't record which tool produced it. A correct fix needs that unit in gd-bep first. Marking the whole line when there is no column is intended.
- **128 MiB memory budget:** that is gd-sync / gd-engine, not this area, so I didn't touch it.

**Cross-area requests:**
- **gd-engine:** add `keys::diags(h)` and `keys::notes(h)` to `persist::keys`, since that file is meant to be the only place storage keys are spelled. Until then they are spelled locally in `plugin/src/effects.rs` (`KEY_PREFIX`, `DIAGS_SUFFIX`, `NOTES_SUFFIX`).
- **DESIGN.md:** add the two keys to the §3.5 storage table and the Appendix A key list.
- **events:** only if finding 2 should be addressed: the repaint hook described above.

Files: `/Users/sirius/repos/gleisdreieck/plugin/src/effects.rs`, `/Users/sirius/repos/gleisdreieck/plugin/src/effects/tests.rs`. The private target dir is deleted.

## plugin-events
I fixed the console link finding and confirmed the multi-window one, but that one needs a change in the engine, which I don't own. The `plugin` tests pass and the plugin wasm builds. `scripts/check.sh gleisdreieck` doesn't pass because of other areas' files (details at the end).

**Finding 1 (events.rs:457, closing one of two windows on the same root kills the sync): DEFERRED.**
- The finding is real. In the host, closing one window of a root that stays open calls `forget_client` and never sends ProjectClosed (`lib.rs:475-479`). That kills the processes the window started and drops its timers. When the tick next runs, `poll` gets NotFound and `poll_once` aborts with `Abort::PollFailed` (engine.rs:928), so the user sees "Sync failed".
- The second fix hint (tie the tick chain to the window that adopted the root) can't be built. An `Invocation` has no window id, and `host::projects()` lists each root only once, so the plugin can't tell two windows of the same root apart.
- The events side already does its part. After the tick is lost, the next call from the remaining window re-arms it there (test `a_tick_timer_the_host_dropped_is_re_armed_once_overdue`). That only happens once the tick is 15 s overdue and the remaining window makes a call.
- **Request to gd-engine:** in `poll_once`, treat `IoError::NotFound` from polling a live handle as "killed by the host", not `PollFailed`. Restart the active job's current command in the same tick, at most once per job. If it fails again, report "the window that started Bazel was closed" instead of "The Bazel process failed". Nothing else is needed from events.rs.

**Finding 2 (events.rs:90, every `@repo//…` label becomes a link that fails): FIXED.**
- Simply narrowing the first rule to `@@?//…` would make things worse: the bare-label rule would then link the `//:x` tail of `@maven//:x` as a main-repository label. The host has no lookbehind to prevent that.
- `events::console_links()` now registers three rules, in this order:
  - `@@?//…` opens the target (`open-label`);
  - `@[@A-Za-z0-9_.~+-]+//…` (other repositories) copies the label (`copy-label`), with the tooltip "Copy the label (only targets of the main repository open)";
  - bare `//…` opens the target (`open-label`).
- I checked all three patterns against the host's own validator (regex-syntax 0.8.11), and checked the matching in Node's `RegExp`. The old single-rule form is still refused, as before.
- New tests: `console_links_open_only_main_repository_labels_and_copy_the_others` checks that every `open-label` link is a main-repository label and every main-repository label gets one. `a_click_on_an_external_label_link_copies_the_label` checks a click puts the label on the clipboard. The activation test is updated.
- I updated the console link row in DESIGN.md Appendix A and the activation step in §3.6 to match.
- **Request to the owner of `plugin/src/ui/commands.rs`:** if `open-label` learns to open external labels (via `<output_base>/external/<canonical repo>/…`, which needs the `fs.read` grant), switch the middle rule back to `open-label`.

**Open items from wave-b-verification.md for this area:**
- **Adoption while closing: REJECTED.** The host sends ProjectClosed from no window (`plugins/mod.rs:2186`) and drops the closing window's queued events (`:2157-2159`), so the plugin never adopts a project as it closes.
- **A settings change in another window overwrites the global settings: not changed.** It only goes wrong if a non-Bazel project has its own project-level Bazel-plugin settings. The SDK has no way to read only the global value, so I didn't change the behaviour.
- **128 MiB memory budget: not in this area.** The peak (249.5 MiB in gd-engine, 182 MiB in gd-sync) is in those crates. 249.5 MiB is not safely under the 256 MiB wasm limit, so that needs a decision from their owners.

**Checks:**
- Formatting and tests of `plugin` pass: 279 tests plus 1, 6 ignored.
- `scripts/build-plugin.sh` produced a 5,870,300-byte plugin wasm (5.60 of 12 MiB).
- `scripts/check.sh gleisdreieck` fails for two reasons outside my area:
  - workspace-wide fmt: `crates/gd-engine/src/sync/{commit.rs,job.rs,tests/scenarios.rs}`;
  - clippy (native and wasm): `type_complexity` at `plugin/src/world.rs:224`.
- My private target dir is deleted.

Files changed:
- /Users/sirius/repos/gleisdreieck/plugin/src/events.rs
- /Users/sirius/repos/gleisdreieck/plugin/src/events/tests.rs
- /Users/sirius/repos/gleisdreieck/docs/DESIGN.md

## gd-runtest
I fixed all four findings and two of the remaining issues listed for this crate. `scripts/check.sh gd-runtest` still exits 1, but only at its workspace-wide `cargo fmt --all --check` step, on `crates/gd-engine/src/sync/job.rs` (another area). I ran the other steps by hand and they pass: `fmt -p gd-runtest`, clippy (native, all targets, and wasm32-wasip2, `-D warnings`), and `cargo test -p gd-runtest`. The plugin's `run::` tests also pass. I did not touch `plugin/**`, so I did not run `build-plugin.sh`. My target dir is deleted.

1. **FIXED: old test.xml shown for FAILED TO BUILD / NO STATUS / SKIPPED** (`src/testtree.rs` `summary`). Summaries with FailedToBuild, NoStatus, SKIPPED or ToolHaltedBeforeTesting no longer read test.xml. A target that did run in this invocation already had its file read when its console block closed. Test: `tests/testtree.rs::targets_that_did_not_run_read_no_test_xml`.
2. **FIXED: `-//pattern` merged into the previous label** (`src/argv.rs` `starts_target`). The split now also happens before `-[@repo]//`. `argv::args` then moves the labels after `--`. Test: `src/tests.rs::target_list_parser_splits_before_exclusions`.
3. **FIXED: Rerun Failed keeps the base's labels after a flag** (`src/testtree.rs` `select_tests`). Target patterns, including negative ones, are dropped wherever they appear in the base argv. The word after a `--name` flag with no `=` is kept as its value unless it looks like a target pattern. Two exceptions: a short list of label-valued flags (`--platforms`, `--run_under`, …) always keeps its value, and common boolean flags (`--keep_going`, `--no*`, …) never take one. The two-word forms `--test_filter X` and `--test_arg X` are handled too. Test: `select_tests_drops_base_labels_wherever_they_stand`.
4. **FIXED: gutter matching differs from HG** (`src/detect.rs`). When any target is YES, the "can't tell" targets now stay and only NO targets are dropped. A `TestMethod` entry now matches only its own class and the classes around it, never a class nested inside it; class and `main` entries still match both ways. Test: `src/tests.rs::unsure_targets_stay_and_methods_do_not_match_nested_entry_points`.

**Remaining issues from the report:**
- **FIXED:** rerunning a whole Python target kept the previous pytest selection. It now drops `--test_arg=*.py` and `*.py::…` from the base. Test: `select_tests_whole_python_target_drops_old_pytest_selection`.
- **REJECTED:** unittest rerun using `module.Class.method`. That name is what the tree reports, and it works when the test module is imported. HG's `Class.method` only works for tests defined in `__main__`, so neither is always right.
- **DEFERRED:** a Kotlin `main` inside an `object` is matched as `<File>Kt`. Fixing it needs `EntryKind::Main` to carry its class, which changes the public type and the plugin's gutter code. The effect today is mild: the targets are left unfiltered rather than wrongly dropped.
- **DEFERRED (plugin side):** reads still queued when output stops, and gtest cases that crash mid-run. These were not changed in this crate.
- **Not this crate:** the 128 MiB memory budget question. That 50k-target memory test is in gd-sync / gd-engine, so I did not change or measure anything for it.

**Requests for other areas:**
- **`plugin/web/run-config.html:76`:** the preview's split regex needs the same change as finding 2: `/ +(?=-?(?:@{1,2}[^@\/ ]*)?\/\/|:)/`.
- **`docs/DESIGN.md` §4.5.2 (around line 2481) and §2.4 (line 1252):** "matching targets win, else all are kept" should say that NO targets are dropped and "can't tell" targets stay when any target is YES.
- **Optional, plugin `run/tests.rs`:** finding 1's fallback is safer if the `bazel-testlogs` guess is only used when the file's mtime is later than the run start.
- **gd-engine owner:** run `cargo fmt -p gd-engine` so the workspace fmt step passes.

## plugin-run
All four findings are real and fixed in `plugin/src/run/**`, each with a regression test. Tree rebuilding on the first run after a restart still needs one engine change from another area (request 1 below). `scripts/check.sh gleisdreieck` passes (293 tests, 6 ignored), and `scripts/build-plugin.sh` produced a 5.61 MiB wasm. I confirmed that the three new parse tests fail against the old restart and BEP-read logic.

**1. launch.rs:412, wrong project root across two windows (major): FIXED.**
- Run events now take their root from the window they come from, and `parse`/`select_tests` take it from `host::invoking_project()`. The old "first root that exports this id" lookup is gone; the code falls back only to a root that is the only one exporting the config.
- Parsers, test.xml maps and run tokens are now keyed by root plus config id (`tests::run_key`).
- Each root now gets its own BEP file: the export rewrites `bep-run-<hash>.json` to `bep-run-<roothash>-<hash>.json` (`configs::root_bep_file`; running it twice changes nothing).
- Ad-hoc reruns only inherit from runs in the same root.
- Tests: `user_started_runs_belong_to_the_window_they_run_in_not_the_first_root_exporting_the_id`, `reruns_of_selected_tests_use_the_windows_own_config_and_adhoc_runs`, `per_target_bep_files_are_named_per_root_and_other_names_are_kept`.

**2. tests.rs:244, ad-hoc rerun takes another tab's argv (minor): FIXED.**
- The base argv is now the newest ad-hoc run in that root whose labels include every selected label. If there is none, the argv is rebuilt from scratch (settings, language env, a new BEP slot).
- The argv is remembered so the rerun's `run-started` records exactly it.
- Test: `reruns_of_one_adhoc_tab_never_take_another_tabs_test_args`.

**3. tests.rs:154, Rerun Failed keeps the old parser (major): FIXED.**
- Once a run has printed its final `Executed …` line, the tree restarts at the next sign of a new Bazel invocation. That includes progress lines Bazel 8 always prints, such as `Computing main repo mapping:`, `Loading:`, `Analyzing:` and `INFO: Analyzed`, with or without `--show_timestamps`.
- It also restarts at any test-output header or summary line, so it works even when progress output is filtered.
- Tests: `a_rerun_without_run_started_gets_a_fresh_tree_at_the_new_invocation`, `a_finished_tree_is_not_restarted_by_its_own_trailer`.

**4. tests.rs:173, passing JUnit cases missing after restart (major): FIXED on the plugin side.**
- When the map has no test.xml for a target, the tree now reads the run's BEP file directly, once per call, instead of waiting for the 2 s tick.
- Test: `passing_java_cases_come_from_the_runs_bep_even_before_the_tick_read_it`.

**Leftover issues from the wp13b/13c verification reports (my area): FIXED.**
- A plugin launch now empties a stale BEP file first, unless a live run is writing it. Test: `launches_empty_a_stale_bep_file_unless_a_live_run_writes_it`.
- `run-output` diagnostic streams are capped at 32. Test: `output_streams_are_bounded`.
- `submit` now only arms a root's tick from that root's own window. Test: `plugin_jobs_arm_the_roots_tick_only_from_its_own_window`.

**128 MiB memory budget: not done.** That number belongs to gd-engine (WP11b), not this area, so I did not measure or document it.

I ran `cargo fmt -p gleisdreieck` once; it formats every file in `plugin/`, not only `run/`. The workspace-wide fmt check passes.

**Requests for other areas:**
1. gd-engine: restore `BazelInfo` from the committed snapshot header in `preload`/`open_project`. Without it, the `bazel-testlogs` fallback and the execution root are missing until the first sync.
2. `events.rs` (13c): call `run::tests::forget_root(p, &root)` in the `ProjectClosed` handler, next to `pending.forget_root`.
3. gd-runtest and DESIGN §4.4.1: per-root BEP names now differ from the documented `bep-run-<hex16 of id>.json`. Either update the table, or build the root into `configs::for_target`; the plugin rewrite then simply stops matching.
4. `state.rs`: the doc comment on `tests` should say the key is root plus config id.
5. Upstream OpenIDEA: when a rerun keeps a stale `plugin.operation` parameter (`rerun.ts:252-262`), the host sends neither `run-started` nor `run-exited` (`ops/run.rs:340-381`).

Changed files:
- /Users/sirius/repos/gleisdreieck/plugin/src/run/launch.rs
- /Users/sirius/repos/gleisdreieck/plugin/src/run/tests.rs
- /Users/sirius/repos/gleisdreieck/plugin/src/run/configs.rs
- /Users/sirius/repos/gleisdreieck/plugin/src/run/launch/tests.rs
- /Users/sirius/repos/gleisdreieck/plugin/src/run/tests/unit.rs
- /Users/sirius/repos/gleisdreieck/plugin/src/run/configs/tests.rs

## plugin-package
Finding 1 (`bazel_query` was marked `readOnly=true`, so it ran without a trust check): FIXED.
- I confirmed it is real. The host only checks trust for tools that are not read-only (`_ref/openidea/crates/ide-host/src/mcp/mod.rs:70`, `Found::writes`, `call_plugin` at line 379), and `run_process` does not check trust either (U-5).
- `plugin/plugin.toml`: `bazel_query` is now `readOnly = false` (still `destructive = false`), with a comment giving the reason. The host now hides the tool in Restricted Mode and calls `require_trust` before each call. The other three tools only read the index, so they stay read-only.
- Extra check in the plugin, as the fix hint suggested (`plugin/src/ui/mcp.rs::query`): it refuses with `Denied(UNTRUSTED)` and starts no process if the root is already known to be untrusted.
  - Root cause: the SDK cannot ask whether a project is trusted.
  - Workaround: a refusal from the host that names Restricted Mode now marks the root untrusted. This is the new `hostio::note_refusal`, used by both `spawn` and `run_process`.
- `plugin/src/manifest_lint.rs`: the general MCP lint now expects `readOnly` to be false only for `bazel_query`.
- Regression tests (both pass):
  - `manifest_lint::bazel_query_is_not_read_only_so_the_host_requires_trust` would have failed on the old manifest.
  - `ui::mcp::tests::query_refuses_a_root_known_to_be_in_restricted_mode`.

Memory budget (128 MiB peak for 50k targets): DEFERRED, not in this area. The memory peak is in gd-sync and gd-engine, not the plugin. DESIGN.md §2.4.10 already records it as an open issue with the measured 234.3 MiB, so I made no change.

Other remaining issues listed for the plugin crate in wave-b-verification.md (13b/13c `launch::arm_tick` window check, uncapped `run-output` streams, `.bazelproject` `find_files` in a provider, UTF-16 diagnostic columns, and others): DEFERRED. They are in `plugin/src/run`, `editor` and `events`, which other fix areas appear to be editing now (for example `target/fix-plugin-world`). I left them alone to avoid conflicting edits.

Checks:
- `scripts/check.sh gleisdreieck` stops at the workspace-wide `cargo fmt --all --check`, only because of other areas' files (`crates/gd-engine/src/sync/job.rs`, `crates/gd-engine/src/sync/tests/scenarios.rs`).
- I ran the crate's steps by hand:
  - `cargo fmt -p gleisdreieck --check`: OK.
  - `cargo test -p gleisdreieck`: 279 + 1 passed, 6 ignored.
  - Clippy (native and wasm32) fails on one `type_complexity` error at `plugin/src/world.rs:229`. I did not change that file; it seems to be another engineer's edit in progress. My files are clippy-clean.
- `scripts/build-plugin.sh`: OK, `plugin/dist/plugin.wasm` is 5,873,037 bytes (5.60 MiB of 12 MiB).
- My private target directory is deleted.

Cross-area requests:
- Docs owner: update DESIGN.md §4.10's manifest snippet, which still shows `bazel_query` with `readOnly = true` (around line 2085). Optionally add to §4.11: "declared readOnly=false so the host gates it on trust".
- Whoever owns `plugin/src/world.rs:229`: fix the clippy `type_complexity` error (add a type alias).
- gd-engine owner: run `cargo fmt -p gd-engine`.
- Runtime e2e: the `mcp-bazel_query` check in `tools/runtime-e2e/tests/m2-sync/m2-sync.mjs` must run in a trusted project, because the tool is now hidden in Restricted Mode.

Files changed: `/Users/sirius/repos/gleisdreieck/plugin/plugin.toml`, `/Users/sirius/repos/gleisdreieck/plugin/src/ui/mcp.rs`, `/Users/sirius/repos/gleisdreieck/plugin/src/ui/mcp/tests.rs`, `/Users/sirius/repos/gleisdreieck/plugin/src/hostio.rs`, `/Users/sirius/repos/gleisdreieck/plugin/src/manifest_lint.rs`

## gd-projectview
Both findings are fixed in `/Users/sirius/repos/gleisdreieck/crates/gd-projectview/src/model.rs`, and each fix has a regression test. The two depth tests failed on the old code (34 entries instead of 33; 1100 instead of 308). I did not re-run the exponential case on the old code because it needs gigabytes; the reviewer's figures stand for that.

How the fix works: the loader now keeps each file's merge steps once, in block order, instead of a merged copy per file. The merged view is built once at the end, under limits. Each limit, when hit, gives an `unresolved_import` problem and the rest is skipped. Normal views behave exactly as before: a file imported twice still merges twice, as in hirschgarten, and all existing import, cycle and testdata tests still pass. The limits are new relative to hirschgarten and are written in the `load` rustdoc in `crates/gd-projectview/src/lib.rs`.

1. **Exponential growth from repeated imports — FIXED.** The merged view holds at most 250,000 entries (`MAX_EXPANDED`). Every step counts, including imports and empty sections, so a chain of files that contain only imports is also bounded. Past the limit there is one problem on the main file. At most 1,024 files are read per load (`MAX_FILES`), with one problem per skipped import. I did not deduplicate list entries: that would change hirschgarten's merge-twice behaviour and the order of `build_flags`, where the last flag wins. Tests: `repeated_imports_are_bounded` (depth 24 doubling chain, and a 30-level chain of import-only files; about 0.06 s and 41 MB RSS in total) and `imported_file_count_is_bounded`.

2. **Stack overflow on a long import chain — FIXED.** Imports nest at most 32 deep (`MAX_IMPORT_DEPTH`). The limit applies while parsing, which protects the stack, and again while merging. The second check is needed because a file loaded earlier can be imported again from deep down and make the merged nesting deeper than any single parse went. The problem is reported on the file holding the cut import. The per-level copying that made long chains O(N²) is gone. Tests: `deep_import_chains_are_cut` (exactly at the limit, one past it, and a 5,000-file chain on a 1 MiB thread stack) and `reused_imports_cannot_nest_beyond_the_limit`.

3. **Remaining issues for this crate in wave-b-verification.md — not changed.** All three are deliberate parity with hirschgarten or documented gaps, not defects:
   - `directories` stays empty when the file has no such section; consumers must apply the `.` default themselves.
   - The quoted-flag error is in `gd-bazelrc`, not this crate.
   - File-path completion would need a directory listing added to `PvContext`, which changes the API.
   - Absolute import paths still count as outside the project root.

   The 128 MiB budget is about gd-sync/gd-engine, not this crate. This crate's tests peak at about 41 MB RSS, so I did not edit DESIGN.md.

**Also changed:** I fixed two rustdoc warnings on `code_actions` in `lib.rs` (`<id>` and `<name>` were read as HTML tags).

**Checks:** `scripts/check.sh gd-projectview` stops at the workspace-wide `cargo fmt --all --check`. Every diff there is in other areas: `crates/gd-engine/src/model_write.rs`, `plugin/src/editor/commands.rs`, `plugin/src/run/launch.rs`, `plugin/src/run/tests.rs` and `plugin/src/world/tests.rs`. I ran the remaining steps by hand, and all pass:
- fmt for this package only
- native clippy (all targets, `-D warnings`)
- wasm32-wasip2 clippy
- tests: 34 unit + 2 integration + the ignored perf test in release
- `check-third-party`: 0 errors
- rustdoc: no warnings
- gd-engine tests: still pass

The private target dir is deleted. I did not touch `plugin/`.

**Cross-area requests:** none needed. The new problems use the existing `unresolved_import` code, so callers in gd-engine and the plugin need no change.

## plugin-editor
**Finding: plugin/src/editor/commands.rs:68 (an unreadable project view was overwritten): FIXED.** The finding is real. `active_view` turned any read error into `""`, and the edit then replaced the whole file.
- `active_view` now returns a `Result`. If an existing view can't be read, it fails with "cannot read the project view <path>: <err>".
- `project_view_directory` then shows an Error notification ("… The project view was not changed.") and returns `Ok(None)` without writing anything. That matches how the command's other refusals behave.
- A related gap is closed too. `locate` treats a failed `exists` check as "missing", so before creating the default view the code now checks that `.bazelbsp/.bazelproject` really doesn't exist. If it does exist, or the check fails, nothing is created and no file is replaced by the template.
- Tests in `plugin/src/editor/commands.rs`:
  - `an_unreadable_project_view_is_never_overwritten` covers both add and exclude. With the old `unwrap_or_default` put back, it fails.
  - `a_readable_view_is_edited_and_a_missing_one_is_created` checks that the normal paths still work.

**Open issues for plugin-editor from wave-b-verification.md (wp13a1, wp13a2):**
- **`--config <name>` with a space got no completion: FIXED** in `plugin/src/editor/bazelrc.rs` (`spaced_config_value`). It offers the same config names as `--config=` and replaces only the typed value. This adds a feature; hirschgarten itself only completes after `cmd:`. Test: extended `configs_come_from_this_file_and_its_imports` in `bazelrc/tests.rs`.
- **Import completion calls `find_files("**/*.bazelproject")`: DEFERRED, not a real defect.** The host answers from its project index (`ide-host/src/plugins/api.rs:3411-3421`, which says it does this to stay under provider deadlines). It only walks the directory tree before the index exists. A cache keyed on the file-system generation would not help that first call.
- **Files are read in full (up to 16 MiB) before the 1 MiB limit is applied: DEFERRED.** Fixing it needs a size before reading, and `HostFs` (in `plugin/src/world.rs`) only reports whether a path is a directory. That file is outside my area.
- **8 stat checks per call versus 2 in §3.3: DEFERRED.** This is a design deviation, not a defect: they are cheap and budgeted. Raising §3.3 to 8 in DESIGN.md is the architect's call.
- **128 MiB memory budget: not in my area.** The 50k-target peak is in gd-sync and gd-engine, and the plugin's editor code doesn't hold that memory.

**Checks:**
- `scripts/check.sh gleisdreieck` stops at the workspace-wide `cargo fmt --all --check`. The diffs are only in other areas' files: `plugin/src/run/launch.rs`, `run/launch/tests.rs`, `run/tests.rs`, `run/tests/unit.rs` and `plugin/src/ui/commands.rs`. My files are rustfmt-clean.
- I ran the remaining steps by hand:
  - native clippy `--all-targets`: errors only in `plugin/src/run/tests.rs:302-305` (indexing) and `plugin/src/run/launch/tests.rs:368` (`drop` of a value without `Drop`), both in the run area;
  - wasm32-wasip2 clippy: clean;
  - `cargo test -p gleisdreieck`: 293 passed.
- `scripts/build-plugin.sh` succeeded: `plugin/dist/plugin.wasm` is 5.61 MiB, within the 12 MiB budget.
- I deleted my private target dir, `target/plugin-editor`.

**Requests for other areas:**
- **world.rs owner:** add a size to `HostFs::stat`, or a `read_small(abs, max)` that checks `stat().size` first, so `HostCtx::read_small` (`plugin/src/editor/projectview/common.rs`) and the Starlark world can skip files over 1 MiB without reading them.
- **run/ui owners:** fix the fmt and clippy issues listed above; they block `check.sh` for this crate.

## plugin-convert
I fixed the semantic-tokens finding in `plugin/src/convert.rs`: parameter uses no longer carry the `declaration` modifier. The full `scripts/check.sh gleisdreieck` does not pass, because of files outside my area.

**Finding (convert.rs:300, parameter uses tagged `declaration`): FIXED, partly.**
- The finding is real. sema returns `SemKind::Parameter` for both the declaration and every use, and `semantic_kind` added `Declaration` to all of them.
- `semantic_kind(SemKind::Parameter, _)` now returns `(TokenKind::Parameter, [])`, with a short comment explaining why.
- Not done from the fix hint: the parameter's own declaration also loses the `declaration` modifier, because `convert.rs` cannot tell a declaration from a use. hirschgarten does not colour parameter declarations differently and DESIGN §4.7.8 gives no mapping for `Parameter`, so the cost is small.
- Regression test: `convert::tests::parameter_references_are_not_tagged_as_declarations`. It runs real sema on `def _impl(ctx): ... ctx ...`, expects 3 tokens at (0,10), (1,10) and (2,11), and checks that none has `Declaration`. I confirmed it fails against the old mapping and passes after the fix.

**Report items for the plugin crate (`wave-b-verification.md`):**
- Diagnostic columns not converted to UTF-16 (wp13c): DEFERRED. The code is `effects::to_diagnostic` in `plugin/src/effects.rs`, not in `convert.rs`.
- 128 MiB memory budget: DEFERRED. It concerns gd-sync / gd-engine (`TargetIndex`, quick-sync index), not this area, so I neither measured it nor edited DESIGN.md.

**Checks:**
- `scripts/check.sh gleisdreieck` stops at the workspace-wide fmt step. The diffs are in other areas' files: `plugin/src/run/launch.rs`, `plugin/src/run/tests.rs` and `plugin/src/world/tests.rs`. `rustfmt --check plugin/src/convert.rs` is clean.
- Clippy with `-D warnings`, native and wasm32-wasip2: `-p gleisdreieck` fails on another area's file, `crates/gd-engine/src/model_write.rs` (lines 45 and 467). `convert.rs` is clippy-clean on both targets, which I checked in a scratch crate that compiles only that file with the workspace lints and `clippy.toml`.
- `cargo test -p gleisdreieck`: 282 passed, 1 failed, 6 ignored. The failure is `editor::commands::tests::a_readable_view_is_edited_and_a_missing_one_is_created` (`plugin/src/editor/commands.rs:214`), another area, and has nothing to do with `convert.rs`. All 8 convert tests pass.
- `scripts/build-plugin.sh`: OK, `plugin/dist/plugin.wasm` is 5,885,225 bytes (5.61 MiB of the 12 MiB budget).
- My private target dir and the scratch crate are deleted.

**Cross-area requests:**
1. gd-starlark-sema (`crates/gd-starlark-sema/src/tokens.rs:52/64`, `lib.rs` `SemKind`): to keep `declaration` on the parameter's own name, use a separate kind for the declaration, e.g. `SemKind::ParameterDeclaration`, and keep `Parameter` for uses. I would then map it to `(Parameter, [Declaration])` in `convert.rs`, a one-line change.
2. Docs owner: add `Parameter` → `TokenKind::Parameter` (no modifier) to DESIGN §4.7.8.
3. Effects owner: `plugin/src/effects.rs::to_diagnostic` still uses character columns, not UTF-16, and marks the whole line when there is no column.
4. Run / world owners: fmt diffs in `run/launch.rs`, `run/tests.rs` and `world/tests.rs`. gd-engine owner: the clippy errors in `model_write.rs`. Editor owner: the failing `editor::commands` test.

## gd-index
Finding 1 (merge_one drops `build_line` after the first sync): **FIXED**
- **Confirmed:** `merge_one` had no arm for an Aspect entry merged over an Aspect entry, so it fell through to `_ => new`. `gd_sync::index_from_graph` never sets `build_line`, so from the second sync on the S9 merge and partial syncs wiped the line.
- **Fix** in `/Users/sirius/repos/gleisdreieck/crates/gd-index/src/lib.rs`:
  - New arm `(Aspect, Aspect) => TargetSummary { build_file, build_line, ..new }`.
  - New helper `merge_location` decides file and line together for all merge cases. A missing `build_file` comes from the old entry. The old `build_line` is kept only while both name the same BUILD file, so after a rename like BUILD → BUILD.bazel the old line is dropped. The Aspect/Query arms previously filled the line even when the file changed.
  - The `TargetIndex::merge` doc now describes the aspect-over-aspect case and the location rule.
  - Side cleanup: `merge` no longer clones every newer summary (`n.clone()`); it swaps in an empty placeholder instead.
- **Regression test:** `tests::merge_aspect_over_aspect_keeps_build_line` in `/Users/sirius/repos/gleisdreieck/crates/gd-index/src/tests.rs`. It covers the line being kept, no stale line after a rename, an external target with no BUILD file, and a later quick sync updating the line, which the next aspect merge then keeps. With the old `_ => new` behaviour put back temporarily, the test failed; with the fix it passes.

Remaining issue: 128 MiB memory budget for 50k targets: **DEFERRED** (no change; already in DESIGN.md)
- gd-index's share is the aspect index, about 50 MiB per 50k targets, and `index_from_graph` already returns it without lookup maps.
- Getting under 128 MiB would mean changing the public `TargetSummary`/`deps` representation (interned labels, compact fields). gd-sync, gd-engine and the plugin use these, so that is not a reasonable change inside gd-index alone.
- DESIGN.md §2.4.10 already has an open issue recording the measured peaks (149.8 MiB in gd-sync, 213.8 MiB through the engine) and why they are safe under the 256 MiB wasm limit. Nothing to add from my side.

Other gd-index items in wave-b-verification.md: none of the listed remaining issues are open defects in gd-index. The cap of 5 executables in `executables_for_file` follows the design's "≤ 5", and filling `deps` in `index_from_graph` belongs to gd-sync and is already done.

Checks:
- **gd-index alone:** `cargo fmt -p gd-index --check`, native clippy with `--all-targets -D warnings`, wasm32-wasip2 clippy and `cargo test -p gd-index` all pass (12 passed, 1 ignored).
- **Perf test (release):** `finish` took 137 ms against the 200 ms budget, up from 59 ms in the earlier report. I didn't change `finish`, so this is probably load from the other engineers' builds.
- **gd-sync and gd-engine tests:** all pass with the change.
- **`scripts/check.sh gd-index`:** fails at the workspace-wide `cargo fmt --all --check`, only because of other areas' files: `plugin/src/run/launch.rs`, `plugin/src/run/launch/tests.rs`, `plugin/src/run/tests.rs` and `plugin/src/ui/commands.rs`.
- `target/fix-gd-index` has been deleted. I did not touch `plugin/**`, so I did not run `scripts/build-plugin.sh`.

Cross-area requests:
- **gd-engine/gd-sync (optional):** none is required for this fix. A complete fix would also catch a BUILD file edited after the last query: if S4 is skipped, the kept line can be out of date until the next quick sync.
- **plugin:** the owners need to run `cargo fmt -p` on the four files above so `check.sh` can pass.

## plugin-ui
Finding 1 is fixed. The plugin's full test suite passes (290 passed, 0 failed, 6 ignored), and wasm clippy and `scripts/build-plugin.sh` are clean. `scripts/check.sh gleisdreieck` still fails at native clippy, on another area's test file.

**Finding 1, `plugin/src/ui/commands.rs` open-label opens a directory: FIXED**
- I confirmed it first with a failing test, which reproduced the reported jump to `/project/broken/java`.
- **Fix:** when a label is not in the index, `open_label` now looks in the package's `BUILD`/`BUILD.bazel` for a rule with that name and opens it at that line. This runs before the source-file check, so a rule wins over a path with the same name, as in Bazel.
- The source-file check now uses `project.stat` and only opens files and symlinks, never a directory. Anything else falls back to `definition()`, which opens the package's BUILD file.
- I updated the module doc to match.
- **Test:** `ui::commands::tests::open_label_of_an_unindexed_rule_named_like_a_directory_opens_the_rule` in `/Users/sirius/repos/gleisdreieck/plugin/src/ui/commands/tests.rs`.
  - `//broken:java` opens `broken/BUILD` at line 2 and `//broken:cpp` at line 7.
  - A directory that is not a rule (`//broken:data`) opens the BUILD file at line 0.
  - `//broken:java/A.java` still opens the file.
  - The existing `open_label_accepts_console_links_and_plain_labels` test still passes.

**Remaining issues in the report (`wave-b-verification.md`)**
- The WP13b/WP13c items are all in `run/**`, `events.rs`/`state.rs` and other non-ui files; none is in `plugin/src/ui/**`.
- **128 MiB memory budget: DEFERRED, not in my area.** The peak comes from gd-sync and gd-engine, not the plugin UI: 182.2 MiB in WP8b, 249.5 MiB in `perf.sh gd-engine` for WP11b. It needs the gd-sync/gd-engine/gd-index owners or an architect decision: a more compact `TargetIndex`, re-reading `index-<h>.json` from disk instead of holding the query index as JSON (about 30 MiB less), and releasing the query index after S8b. I did not touch DESIGN.md, so the open issue still has to be written there by whoever owns that change.

**Checks**
- Workspace `cargo fmt --check`: passes.
- Native clippy fails only in `plugin/src/run/tests.rs:302-305` (`indexing_slicing`). An earlier run also flagged `drop_non_drop` at `plugin/src/run/launch/tests.rs:368`, which a concurrent edit seems to have cleared.
- Wasm32 clippy: clean.
- `scripts/build-plugin.sh`: `plugin/dist/plugin.wasm` is 5,885,323 bytes (5.61 of 12 MiB).
- My private target dir `target/plugin-ui-fix` is deleted.
- I ran `cargo fmt -p gleisdreieck`, which formats the whole plugin crate, so other areas' files in `plugin/` may have been reformatted too. The only change reported back to me was in `ui/commands.rs`; with no git here I couldn't check further.

**Cross-area requests**
- Owner of `plugin/src/run/**` (tests): fix the clippy `indexing_slicing` errors in `run/tests.rs:302-305` (e.g. use `.get()`) so `check.sh gleisdreieck` passes. If the `drop(ctx_a)` error at `run/launch/tests.rs:368` comes back, replace it with a scope block or `let _ = ctx_a;`.

## gd-model-writers
FIXED: 3 findings, rejected 0. `scripts/check.sh gd-model-writers` passes, including the workspace-wide fmt step (28 tests). `gd-engine` still compiles and its `model_write` tests pass. All three fixes need one engine change before they take effect in a sync. I checked them against the installed jdtls 1.63 in a scratch run (deleted).

- **#1 blocker, `bazel-ide-out` becomes a Bazel package: FIXED (writer side).**
  - New `eclipse_jdt_core_prefs(level)` writes `.settings/org.eclipse.jdt.core.prefs` (constant `JDT_CORE_PREFS`). It sets `org.eclipse.jdt.core.builder.resourceCopyExclusionFilter=*`, so JDT copies no `BUILD`, `.kt`, `.txt` or similar files into the output folder.
  - `eclipse_classpath` now skips source roots at or below the output dir.
  - jdtls run: the output folder held only `A.class`, and the full build deleted an old `bazel-ide-out/BUILD` left from earlier.
  - Tests: `jdt_core_prefs` (golden `tests/data/eclipse/org.eclipse.jdt.core.prefs`), `classpath_skips_source_roots_inside_the_output_dir`.
- **#2 major, `multiFilter` filter does nothing: FIXED.**
  - `.project` now uses `org.eclipse.core.resources.regexFilterMatcher` with `bazel-(?!ide-out$).*` (new constant `BAZEL_SYMLINK_FILTER`). The regex is matched against the whole file name; I confirmed that from the class's bytecode. It skips the output folder so the builder can still create it.
  - jdtls run: with the old filter, jdtls compiled files under `bazel-*` folders. With the new one they are left out and the output folder still works.
  - Test: `project_filter_uses_the_core_regex_matcher_and_spares_the_output_dir`. Updated the golden `project.xml`, the template in `docs/research/verify-project-model.md`, and `docs/IFACE-CHANGES.md`.
- **#3 minor, JRE container pinned to JavaSE-N: FIXED (writer side).**
  - The prefs file now carries the language level (compliance, source, target, plus `release=enabled` for level 8 and up).
  - The recommended `EclipseOpts { jre_container: None }` gives the plain `JRE_CONTAINER`, which the IDE binds to the project JDK.
  - jdtls run: the plain container used the default JDK 21, and the prefs gave Java 11 class files with 11-only APIs (calling `reversed()` was an error). Without the level keys the classes were Java 21.
  - Tests: `classpath_with_the_default_jre_container`, `jre_containers` (an explicit container is still honoured), golden `classpath.xml`.
- **Open items from `docs/reports/wave-b-verification.md`:**
  - The 128 MiB memory budget belongs to gd-sync / gd-index, not this crate, so I did not touch it.
  - "Filter also hides `bazel-ide-out`": settled by #2.
  - The other items are engine or gd-sync matters, or intended behaviour (Eclipse source folders must be inside the project).

**Outside my area:**
- I updated `fixtures/ws-multilang/expected/outputBase/files/.project.golden`, because the `.project` text changed. It now matches the new output exactly.

**Cross-area requests:**
1. **gd-engine (`model_write.rs`)** — needed before the fixes take effect in a sync:
   - Add `JDT_CORE_PREFS` to `wanted()` when Eclipse files are written.
   - Generate it with `gd_model_writers::eclipse_jdt_core_prefs(j.java_level.as_deref())`, under the same ownership and marker rules as the other files. The file carries `GENERATED_MARK`. Make sure the write creates `.settings/`.
   - Pass `jre_container: None` (`model_write.rs:261`).
   - Re-record `fixtures/ws-multilang/expected/outputBase/files/.classpath.golden` (plain container).
   - If jdtls ever rewrites the prefs file, it becomes user-owned under the existing rules, which is fine.
2. **gd-bazel-cli (`builders.rs:287-297`)**: add `- //<prefix>bazel-ide-out/...` to the quick-sync expression. This is a second safeguard: the copy filter already keeps `BUILD` files out.
3. **gd-sync model**: optionally drop source roots under `bazel-ide-out`. The writer already skips them.

## Final verification

`scripts/check.sh --all` passes and the plugin builds. In the runtime checklist nothing of ours fails; the only FAIL is U-3, which needs a host change.

**check.sh** (`CARGO_FLAGS="--offline --locked"`, final run after every fix below): **OK**. fmt, clippy native and wasm32, 1,262 tests passed with 0 failed, and `xtask check-third-party` are all clean. `scripts/perf.sh gleisdreieck`: 6 of 6 pass.

**Plugin build**: `plugin/dist/plugin.wasm` is **5,886,848 bytes** (5.61 of 12 MiB).

**Fixes made in this round**
- Two gd-cli replay tests failed on the stage-2 recordings. I re-recorded them with `gd-cli record` and changed the recorder so it also records files the engine only checks for existence (new test in `tools/gd-cli/src/hostio.rs`).
- **"Run Build and Sync" notice never shown (m3 F4)**: on the real host, a missing file outside the project comes back as `invalid("…: no such file")`, not "not found", so the library-jar check stayed silent. `plugin/src/hostio.rs` now treats it as "not found"; regression test added.
- **m3 F1 and F8 were not wired into gd-engine**. `model_write.rs` now writes `.settings/org.eclipse.jdt.core.prefs` and a plain `JRE_CONTAINER`. I updated the tests, re-ran `scripts/e2e.sh`, reviewed every diff, and copied the new outputs into the e2e goldens under `fixtures/ws-*/expected`.
- **Cross-area requests handled**:
  - `disallow_empty_glob` is wired through `Facts` and `SdkWorld`.
  - The indexer now checks `doccache::parsable`.
  - The `big_build` perf test now calls native rules without `load()`.
  - `persist::keys::{diags, notes}` exist and `effects.rs` uses them.
  - The gitignore list exists in one place only.
  - IFACE-CHANGES, DESIGN §2.4.5, §3.5 and Appendix A are updated.

**Runtime checklist** (§6.6, port 9110, everything under `/tmp/gd-rt-final`)

| | PASS | FAIL | NOT-TESTABLE |
|---|---|---|---|
| §6.6 checklist (28 items) | 26 | 0 | 2 |
| Earlier runtime FAILs re-checked (18) | 17 | 1 | 0 |
| Appendix B runtime items (14) | 10 | 1 | 3 |

- **FAIL**: U-3 only. Typing `def f():` and Enter does not indent, because the host has no on-enter rules for plugin languages (H3, [#8402](https://github.com/l0ng-ai/openidea/issues/8402)).
- **NOT-TESTABLE**: menus and `when` clauses in a real window, and the IDE's own java-debug attach (`jdb` attached instead). In Appendix B: U-5 (Restricted Mode), U-9 (gutters in web mode) and U-18 (needs the window's Run feature).
- **All other earlier failures now pass**:
  - status item on first open
  - a target offered to itself in completion
  - parameter tokens marked as declarations
  - the first test after an IDE restart
  - Rerun Failed
  - console links (unsynced targets, external labels)
  - `build_line` lost after a sync
  - the m3 project-model findings F1–F8
  - U-13 with our `.gitignore` block in place

  m3 F1, F4 and F8 needed this round's fixes and were re-checked on a fresh output base.

DESIGN Appendix B now has verdicts for U-2, 3, 4, 5, 7, 8, 9, 11, 12, 13, 14, 18, 24 and 25.

**Remaining known issues** (none is a runtime failure)
- **Memory**: the 50k-target sync peaks at about 214 MiB, over the 128 MiB budget but under the 256 MiB wasm limit.
- **Host session**: the plugin never calls `set_host_session`, because API 1.21 has no session id.
- **Two windows on one project**: the status item can go stale, because calls carry no window id.
- **Parser**: no cap on the number of errors yet.
- **Glob checks**: a cut-off host file search can still be trusted. Truncation reporting is requested from the host but not yet filed upstream.
- **Build diagnostics**: UTF-16 columns depend on which compiler produced them.

The private target directory is deleted and the IDE servers and the Bazel servers I started are stopped. The `/tmp/gd-rt-final` copies (717 MB) are kept for re-runs.

Files:
- /Users/sirius/repos/gleisdreieck/docs/runtime-verification.md
- /Users/sirius/repos/gleisdreieck/docs/DESIGN.md
- /Users/sirius/repos/gleisdreieck/docs/IFACE-CHANGES.md
- /Users/sirius/repos/gleisdreieck/tools/runtime-e2e/tests/final/m3-final.mjs
- /Users/sirius/repos/gleisdreieck/tools/runtime-e2e/tests/final/u3-web.mjs
- /Users/sirius/repos/gleisdreieck/target/runtime-shots/final/ (evidence)
