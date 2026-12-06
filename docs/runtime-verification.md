# Runtime verification (DESIGN.md §6.6, WP14): consolidated final run

- **Date**: 2026-12-06/07.
- **IDE**: OpenIDEA `openidea-server 0.1.58-nightly.20261205` (protocol 4, plugin API 1.21), the official release
  binary, driven headlessly by the harness of `docs/runtime-harness.md`. Port **9110**; homes and workspace copies
  under `/tmp/gd-rt-final/` (one fresh `fixtures/ws-*` copy and home per block).
- **Plugin**: `plugin/` of this tree after the final fix round.
  - Install, M1, M2 sync and M2 run/test ran on build 1 (`plugin.wasm` 5,885,755 bytes, package digest `1f8163b6…`).
  - M3 and the regression checks of the M3 findings ran on build 2 (5,886,848 bytes, digest `8937d8d2…`). Build 2
    adds two fixes made during this verification (see "Fixes made during this run"). Neither touches what the
    earlier blocks checked.
- **Bazel**: 8.2.0 through bazelisk; every workspace copy has its own output base (repository cache
  `/private/tmp/gd-e2e-bazel/cache/repos/v1` through `user.bazelrc`).
- **Grants**: `all` unless noted. The M2 sync block starts with `required` only and grants the rest later.
- **Language servers** (M3): jdtls 1.63.0 and basedpyright 1.40.2, installed through `tools_install`.

Host mode (`openidea-server --stdio`, the code-plugin host a desktop window talks to) runs the plugin. The harness
plays the window's part: events, prompt answers, the Run feature (`tests/m2-run/window-daemon.mjs`), and
`projectTreeExpanded` for adoption. This nightly's web mode runs no plugin code, so it was used only for U-3.

## Result

| | PASS | FAIL | NOT-TESTABLE |
|---|---|---|---|
| §6.6 checklist (28 items below) | 26 | 0 | 2 |
| Earlier runtime FAILs re-checked (18) | 17 | 1 (U-3, host limitation) | 0 |
| Appendix B runtime items (14) | 10 | 1 (U-3, host limitation) | 3 |

No defect of ours is open at runtime. The only FAIL is U-3, which needs host support (H3).

## §6.6 checklist

### 1. Install

| # | Item | Verdict | Evidence |
|---|---|---|---|
| 1.1 | Package accepted (manifest, assets, SVGs, wasm against the API 1.21 WIT) | **PASS** | `plugin_sync_packages` → `{"failed":[],"installed":["gleisdreieck.bazel"]}` (every host start, both builds); `plugin_sync_languages` → 4 languages, 0 rejected (`final/install-m1/pre.json` `install.*`) |
| 1.2 | Keymaps, menus, `when` clauses accepted | **PASS** (validation) | A single invalid binding or `when` rejects the whole package (`ui_points.rs` `validate_binding` / `validate_when`), and the package installed |
| 1.3 | Menus, keymaps and `when` clauses take effect in a window | **NOT-TESTABLE** | Host mode has no menus. Web mode of this nightly hosts no code plugins (`plugin_list` stubbed) |
| 1.4 | Activation without errors | **PASS** | 8 `subscriptionsChanged`; 3 console-link rules accepted (`@@?//…` open, `@repo//…` copy, `//…` open). No plugin WARN/ERROR in any server log of this run (`final/logs/`). The earlier "status item: invalid" WARN is gone (regression R1) |
| 1.5 | Warm-up (client-less `gd.warm`) | **PASS** | Reopen: before any window-bound call, cross-package label completion answers `//python/libs/my_lib2:my_lib2, //python/libs/my_lib:my_lib` and `.bazelproject` `targets:` lists the synced Python targets. The target index is only preloaded by the warm timer (`events.rs` `on_warm_timer` → `engine.preload`). No Bazel output before adoption (`final/install-m1/warm-reopen.json`) |
| 1.6 | Adoption | **PASS** | First call = targets view render: the status item arrives at the next interactive call (event 16), then quick + full sync. Reopen: `editor-focused` adoption → status "Bazel: synced", `bazel info` only ("unchanged since the last complete sync: no sync needed"). No-grant first open: the `bazel` item ("no permission" with "Grant permissions") is shown (`m2-sync` check `first-open-status-item-shown`) |

### 2. M1 editor

| # | Item | Verdict | Evidence (`final/install-m1/{pre,post,extras}.json`) |
|---|---|---|---|
| 2.1 | Highlighting | **PASS** | Lexical: keyword/string/comment/functionCall/attribute. Semantic: loaded symbols `function`, BUILD callees `function+defaultLibrary`, named arguments `parameter`. Parameter **references** are now plain `parameter` (`68:36 ctx parameter`, `69:7 ctx parameter`; earlier `parameter+declaration`, regression R3). Shell injection for `genrule cmd` |
| 2.2 | Completion | **PASS** | Rules/builtins at statement position, attributes minus the given ones, labels (own package, cross-package after sync, `//` root), `load()` paths and symbols, `srcs` files, visibility. After sync, `py_test(name = "test", deps = [":▮"])` no longer offers `:test` (`post.completion.label.ownPackage` = `:binary :library :failing_test :pytest_test`; regression R2) |
| 2.3 | Diagnostics | **PASS** | 0 diagnostics on all 13 clean Starlark files, before and after sync. An unsaved edit publishes `glob-empty` (+ quick fix "Set allow_empty = True"), `unresolved-load-symbol`, `unused-declaration`, `call-validation` (+ "Remove argument"), `undefined-variable`, `syntax`; a revert clears them |
| 2.4 | Rename | **PASS** | Target `library` → 4 edits; local → 3 edits; `.bzl` symbol → definition + aliased BUILD load (`preview:true`) |
| 2.5 | `.bazelproject` completion | **PASS** | 26 section names, `directories:` → BuildIndex packages, `targets:` → synced labels, booleans; diagnostics `unsupported_section` / `invalid_value` with quick fixes; hover docs |
| 2.6 | buildifier formatting | **PASS** | `lsp_format` on an unsaved `filegroup(...)` → one minimal edit equal to the buildifier CLI; `MODULE.bazel` → the same; formatted `rules.bzl` → `[]`. Also from the project settings file after the patch (U-11) |

Also re-checked here and unchanged: `.bazelrc` (completion, hover, `unknown_flag`/`flag_not_applicable`, renamed-flag
quick fix, `try-import` links), `.bazelversion`, go to definition (labels, loads, external `defs.bzl` after sync),
hover, outline, folding, selection ranges.

### 3. M2 sync, targets view, run and test

Sync part: `tools/runtime-e2e/tests/m2-sync/m2-sync.mjs` on a fresh copy and home gives **29/29 PASS**
(`final/m2-sync/checks.txt`, `m2-sync/m2-sync-report.json`). Run/test part: `tests/m2-run/*` against
`window-daemon.mjs` (`final/m2-run/`).

| # | Item | Verdict | Evidence |
|---|---|---|---|
| 3.1 | Grant permissions | **PASS** | With `required` grants: onboarding "Bazel workspace detected" with `open-permissions`; sync refused ("not allowed to run", no `$ bazel`); the status item is shown; `open-permissions` opens the permission page; granting all starts quick + full sync |
| 3.2 | Open ws-multilang; quick + full sync | **PASS** | `quick sync: 25 targets`; `sync build: 60 info files (Success)`; `target graph: 58 targets, 45 imported`; "Bazel sync finished: 25 targets" |
| 3.3 | Targets view | **PASS** | Packages cpp/go/java/kotlin/python, expand, filter cycle, detail tabs with `BUILD file: java/BUILD:20`, activate → `openLocation java/BUILD:12`, copy label, save run config |
| 3.4 | Status item only in the Bazel window | **PASS** | No `bazel` item in window `second`; the targets view there answers "not a Bazel workspace" |
| 3.5 | Second (non-Bazel) project opened and closed while a sync runs | **PASS** | `sync-build` in `main` finishes ("Bazel: synced") after `second` closed |
| 3.6 | Gutter test run with tree | **PASS** | Gutter ▶ in BUILD (java 4, python 5) and in Java/Python/Go/Kotlin sources (class/method filters). "Test //java:failing_test" → pick → `test` → `bz-t-40914165579b1b42` → `FailingTest › fails ✗ (expected:<5> but was:<4>), passes ✓`. Python and Go subtests the same. **First Java run after an IDE restart** has the full tree, `passes ✓` included (`restart-java-failing.json`; regression R4) |
| 3.7 | Rerun failed | **PASS** | Rerun Failed with the session's `plugin.operation` kept (as the desktop does): Java → `fails ✗` only, Python → `test_fails ✗` only, `errors=[]`, 0 orphans. The Rerun button: full tree again, 0 orphans (`rerun-*-keep.json`, `rerun-session-*.json`; regression R5) |
| 3.8 | JVM Debug, custom port | **PASS** | Saved config, port 5123: `run.prepare` → `--test_arg=--wrapper_script_flag=--debug=5123 …`; banner `Listening for transport dt_socket at address: 5123`; `jdb` breakpoint `FailingTest:16` hit (`debug-saved-5123.json`) |
| 3.9 | The IDE's own java-debug attach | **NOT-TESTABLE** | Needs the desktop UI; `jdb` attached to the same JDWP port instead |
| 3.10 | Build errors in the editor | **PASS** | `bazel build //broken:java //broken:cpp --keep_going` → diagnostics on `Broken.java` L5/L6 and `broken.cpp` L1 (warning) and L5 (error); `m2-sync` `build-errors-in-editor` |
| 3.11 | Run Anything (timer path, U-2) | **PASS** | Suggestions (`bazel te` → `bazel test`, 10 test labels, …); `bazel test //python:test` → `bz-adhoc-test` run via the `gd.ra` timer, exit 0, tree `//python:test ✓` |
| 3.12 | Console links | **PASS** | `//java:failing_test` → `java/BUILD:32`; unsynced `//broken:java` → `broken/BUILD:8` (not the directory; regression R6); `@maven//:org_hamcrest_hamcrest_core` → `copy-label` → `copyToClipboard` (no error; regression R7) |
| 3.13 | Partial sync and BUILD lines | **PASS** | `sync-path p:go` → `//go/...`; `build_line` of `//java:test` is 20 before and after (regression R8); BUILD change with autoSync=notify → "out of date" |
| 3.14 | Plugin MCP tools | **PASS** | 4 tools listed; `bazel_targets`, `bazel_owners`, `bazel_query` answer |

### 4. M3 project model

`tools/runtime-e2e/tests/final/m3-final.mjs` (`model`, `settings`, `reopen` phases) on a fresh copy with a fresh
output base: 16/16 PASS (`final/m3-model-fresh.{txt,json}`, `final/m3-{settings,reopen}-fresh.json`).

| # | Item | Verdict | Evidence |
|---|---|---|---|
| 4.1 | Settings patch + reopen | **PASS** | `apply-ide-settings` → confirm prompt → `.openidea/settings.toml` with `[projectStructure] excluded`, `[languages.java] jdk` (remotejdk21), `[languages.python] interpreter`, `[languages.pluginFormatters]`, gopls `directoryFilters`; after the reopen `settings_get` has them and Format Document uses buildifier (U-11). jdtls then compiles against the patched JDK: `java.util.List` → `…/remotejdk21_macos_aarch64/lib/jrt-fs.jar` (regression R16) |
| 4.2 | `.classpath` picked up by jdtls (Go to Definition into guava sources) | **PASS** | After the default sync: 13 libraries, 12 jars missing, notification "Run Build and Sync to resolve libraries" with a `sync-build` action (R12). After Build and Sync: class jars (`processed_*`, no `header_*`), all exist (R14); `Joiner` → `jdt://contents/processed_guava-32.0.1-jre.jar/…/Joiner.java`, `decompiled:false`, 512 lines with the Guava copyright header |

Also checked: `pyrightconfig.json` → basedpyright resolves `my_lib2.util`, pip `packaging.version` and both generated
packages in `bazel-bin`. `.gitignore`, `.project` and `bazel-ide-out` are covered under regressions R9–R15.

## Regression checks of earlier runtime FAILs (docs/reports/runtime-*.md)

| Id | Earlier finding | Now | Evidence |
|---|---|---|---|
| R1 | install-m1 F1 / m2-sync Finding 1: the `bazel` status item is lost when a non-interactive call (view render, provider) adopts the root; never shown without the Bazel grant | **PASS** | No "status item: invalid" WARN. After a render-first adoption, the item arrives at the next interactive call. The no-grant first open shows it (`first-open-status-item-shown`) |
| R2 | install-m1 F2: a target is offered as a dependency of itself after sync | **PASS** | `post.completion.label.ownPackage` has no `:test` (earlier: `…, :test`) |
| R3 | install-m1 F3: parameter references carry the `declaration` modifier | **PASS** | References are `parameter` without `declaration` |
| R4 | m2-run F1: the first Java test run after an IDE restart has no test.xml-only cases | **PASS** | `restart-java-failing.json`: `fails ✗` and `passes ✓` |
| R5 | m2-run F2: Rerun Failed / Rerun of a plugin-launched run gives an invalid tree (orphans, "attempt 2/3") | **PASS** | Java and Python, keep mode: correct trees, `errors=[]`, 0 orphans |
| R6 | m2-run F3: a label link to an unsynced target named like a subdirectory opens the directory | **PASS** | `//broken:java` → `broken/BUILD:8`, `//broken:cpp` → `broken/BUILD:20` |
| R7 | m2-run F4: the repo-qualified link rule makes links that always fail | **PASS** | External labels → `copy-label` (tooltip "Copy the label (only targets of the main repository open)") |
| R8 | m2-sync Finding 2: every sync after the first drops `build_line` | **PASS** | `index-build-line-kept-after-partial-sync`: 20 → 20 |
| R9 | m3 F1 (blocker): jdtls copies BUILD into `bazel-ide-out/`, which becomes a Bazel package | **PASS** (build 2) | `.settings/org.eclipse.jdt.core.prefs` with `resourceCopyExclusionFilter=*` is written. After jdtls built and the project was synced twice more, `bazel-ide-out/` has no BUILD, there are no `//bazel-ide-out` run configurations, and the graph stays at 58/45. Build 1 (without the engine change) still failed: `bazel-ide-out/BUILD`, `test //bazel-ide-out:test` etc. (`m3-model-run1.txt`) |
| R10 | m3 F2: jdtls' `.project` filter makes `.project` user-owned forever | **PASS** | jdtls' `__CREATED_BY_JAVA_LANGUAGE_SERVER__` filter is present, and the re-sync gives no "Language-server files were not updated" |
| R11 | m3 F3: the `.project` `bazel-*` filter is a no-op in jdtls | **PASS** | `org.eclipse.core.resources.regexFilterMatcher` with `bazel-(?!ide-out$).*` |
| R12 | m3 F4: after the default Sync the library jars do not exist and nothing tells the user | **PASS** (build 2) | Fresh output base: "Run Build and Sync to resolve libraries" + Bazel log `12 of 13 checked library jars do not exist yet`. Build 1 stayed silent: see fix 1 below |
| R13 | m3 F5: `gitignore-add` ignores `.classpath`/`.project`/`pyrightconfig.json` and breaks their live reload | **PASS** | The block holds only `/bazel-ide-out/` (`/.bazelbsp/` was already ignored); U-13 holds with the block in place |
| R14 | m3 F6: Build and Sync does not switch libraries to class jars | **PASS** | 13 libraries, 0 `header_*`, 0 missing after `sync-build` |
| R15 | m3 F7: the gitignore action is not offered when only `.bazelbsp` is ignored | **PASS** | "Bazel sync finished" offers `gitignore-add` |
| R16 | m3 F8: `.classpath` pins `JavaSE-<level>`, so jdtls compiles against another JDK | **PASS** (build 2) | `<classpathentry kind="con" path="org.eclipse.jdt.launching.JRE_CONTAINER"/>` + level 11 in the JDT prefs. Before the patch: the default JDK; after it: remotejdk21 |
| R17 | m3 U-13 FAIL once `.classpath` is gitignored | **PASS** | With our `.gitignore` block, deleting `.classpath` and `write-model` → `fsChanged` + `projectRootsChanged` |
| R18 | m3 U-3: no indent after `def f():` + Enter | **FAIL** (host limitation) | Web UI, `u3_probe.bzl` (`starlark`): `foo(` → `foo()`, Enter inside → `foo(\n    x\n)`, `x = ["` → `x = [""]`, but `def f():` + Enter → `def f():\ny` (`target/runtime-shots/final-u3-typing.png`). `LanguageConfig` has no on-enter/indent rules; fallback H3 ([#8402](https://github.com/l0ng-ai/openidea/issues/8402)) |

## Appendix B runtime items

| Id | Verdict | Evidence |
|---|---|---|
| U-2 | **PASS** | `plugin_run_anything_run` → `true`, then the `gd.ra` timer's `start_run` reaches the window and the run starts (`bz-adhoc-test`, exit 0). `RA_VIA_TIMER = true` stays |
| U-3 | **FAIL** (host limitation) | R18; fallback H3 [#8402](https://github.com/l0ng-ai/openidea/issues/8402) |
| U-4 | **PASS** | 3 renames (private impl, public rule from `.bzl`, the rule from its BUILD call site): 2 edits each, 0 duplicate/overlapping edits |
| U-5 | **NOT-TESTABLE** | Without a trusted root, the remote host refuses every plugin call before the plugin runs ("Project is in Restricted Mode. Trust the project to enable execution.": languages, install, events, completion, commands). `start` → `Denied` is unreachable (`final/u5-restricted.json`) |
| U-7 | **PASS** | `fs.read:~/.cache/bazel` granted while `~/.cache/bazel` does not exist; install `{"failed":[]}` |
| U-8 | **PASS** (JDWP) / attach-once NOT-TESTABLE | Banner with the requested port 5123 and a working `jdb` attach. Attach once per run is source-verified (`javaDebug.ts`); no second banner in these runs |
| U-9 | **NOT-TESTABLE** | Web mode renders no plugin gutters; in host mode our gutter list is complete and jdtls sends no run code lenses |
| U-11 | **PASS** | Format Document returns buildifier edits with `[languages.pluginFormatters]` from `.openidea/settings.toml` only (the home's global settings lack the key) |
| U-12 | **PASS** | jdtls imports the project with 12 missing jars and recovers by itself after Build and Sync. The plugin now tells the user (R12) |
| U-13 | **PASS** | R17 (also with our `.gitignore` block) |
| U-14 | **PASS** | The warm timer found the root through `host::projects()` and preloaded the index; no Bazel process before adoption (`preAdoption_bazelOutput: 0`). Adoption follows the first window-bound event |
| U-18 | **NOT-TESTABLE** | Needs the window's run service (prepare for dynamic configs); the harness only emulates `run.prepare` for debug |
| U-24 | **PASS** (emulated + source) | Posting `projectTreeExpanded` (what the frontend sends after every subscription refresh, `runtimeUi.tsx:455-464`) adopts the root at once (M3 runs) |
| U-25 | **PASS** | 1.5: only the warm timer preloads the index, and pre-adoption providers answer from it |

## Fixes made during this run

1. **The S10 library-jar check was silent on the real host** (R12, build 1). For a missing path under an `fs.read`
   grant, the host answers `invalid("<path>: no such file")` (sandbox `resolve`), not `not-found`. The engine
   counted the stat as an error and reported nothing. `plugin/src/hostio.rs` `io_error` now maps that refusal to
   `NotFound`, which also fixes `read_external`. Test: `hostio::tests::a_missing_file_outside_the_project_is_not_found`.
2. **m3 F1/F8 were fixed in gd-model-writers but not wired in gd-engine** (R9, R16, build 1). `model_write.rs` now
   writes `.settings/org.eclipse.jdt.core.prefs` (`eclipse_jdt_core_prefs`) next to `.project`/`.classpath`, with the
   same ownership rules, and passes `EclipseOpts { jre_container: None, .. }`. The `model_write` tests and the e2e
   goldens (`fixtures/ws-*/expected/{outputBase,query}`) are updated. Both were reviewed: besides this change, the
   e2e diffs are only the earlier fix round's expected changes (meta fields `index_parts`/`session`/`slot`,
   onboarding after S10, the `show_repo` list, the jar notification).
3. **Stage-2 recordings re-recorded** with `gd-cli record` (ws-minimal `--tests`, ws-multilang): the engine changes
   of the fix round (onboarding after S10, root-visible `show_repo`) made the replay tests fail. The recorder now
   records files it only `stat`s, so replay sees the same library-jar answer (`hostio.rs`
   `recording_keeps_stat_only_files_and_fills_them_when_read`).
4. Cross-area requests from the fix reports: `Facts`/`SdkWorld::disallow_empty_glob` (plugin); the indexer skips
   texts `doccache::parsable` refuses; `big_build` perf input calls native rules without `load()`;
   `persist::keys::{PREFIX, diags, notes}` used by `effects.rs`; `ModelJob::gitignore` uses
   `sync::commit::gitignore_entries`; docs (IFACE-CHANGES, DESIGN §2.4.5, §3.5, Appendix A).

## Known host limitations (not our defects)

| Limitation | Effect | Upstream |
|---|---|---|
| No on-enter/indent rules for plugin languages | U-3: no indent after `:` + Enter in Starlark | H3 [#8402](https://github.com/l0ng-ai/openidea/issues/8402) |
| The desktop's Rerun / Rerun Failed keep `plugin.operation`, so the host sends no `run-started`/`run-exited` | The plugin resets its parser itself now (R5) | (host note in `runtime-m2-run.md`) |
| A plugin cannot ask the IDE to re-list dynamic run configurations | Relies on `projectRootsChanged` after `.classpath` writes (U-13) | H5 [#8404](https://github.com/l0ng-ai/openidea/issues/8404) |
| `run.start` with `debug = true` does not prepare/attach like the Debug button | Debug goes through `run.prepare` + the window | H4 [#8403](https://github.com/l0ng-ai/openidea/issues/8403) |
| Saved `bazel` configurations get no test tree | console output only | H16 [#8415](https://github.com/l0ng-ai/openidea/issues/8415) |
| Timers and child processes are owned by the calling window | closing another window during a sync does not stop it (3.5); closing the owning window does | H17 [#8416](https://github.com/l0ng-ai/openidea/issues/8416) |
| No progress task that outlives its call | status item instead of a progress bar | H6 [#8405](https://github.com/l0ng-ai/openidea/issues/8405) |
| `find-files` does not report truncation; no `Project::list_dir` | glob checks may be "unknown" on huge packages | (requested by the plugin-world fix report; not filed yet) |
| No host-session id for plugin re-instantiation | `Engine::set_host_session` is unused by the plugin | (requested by the gd-engine fix report; not filed yet) |
| Remote host in Restricted Mode refuses all plugin calls | U-5 not testable | — |
| Web mode of this nightly runs no code plugins | no screenshots of plugin UI; menus/`when`/gutters (U-9) not testable | — |
| The IDE honours `.gitignore` outside git and drops create/modify events of ignored files | why `gitignore-add` ignores only generated directories (R13) | — |

## Remaining known issues (not runtime failures)

- **Memory**: the 50k-target engine sync peaks at about 214 MiB natively, above the 128 MiB budget and about 40 MiB
  under the 256 MiB wasm cap (DESIGN §2.4.10). Getting under the budget needs smaller data representations.
- **Window id**: the same root in two windows can keep a stale status item, because `Invocation` has no window id
  (plugin-effects finding 2).
- **Host session**: `Engine::set_host_session` is not called (no host-session id in API 1.21). Re-adoption after an
  idle reclaim repeats the open logic.
- **Parser limits**: there is no limit on the number of errors or statements. The plugin bounds parse input
  (`doccache::parsable`), but files read from disk up to 1 MiB are not token-checked.
- **Glob checks**: a truncated host file walk that still contains every known file is trusted. Ignored files
  directly in a package directory are invisible to `glob-empty`.
- **UTF-16 columns** of build diagnostics depend on the compiler, and `BuildDiag` does not record which one produced
  them.
- **Harness note**: always pass the physical workspace path (`/private/tmp/…`) to `host-start.sh`/`window-start.sh`.
  A restart with `/tmp/…` opened a second root, and the plugin showed no gutters for documents under `/private/tmp`.

## How to reproduce

```sh
source scripts/env.sh; CARGO_FLAGS="--offline --locked" scripts/build-plugin.sh
R=/tmp/gd-rt-final
# Install + M1 (home settings with [languages.pluginFormatters] starlark = "gleisdreieck.bazel")
WS=$(scripts/runtime/copy-fixture.sh ws-multilang $R/m1/ws); scripts/runtime/host-start.sh $WS 9110 $R/m1/home all
node tools/runtime-e2e/tests/install-m1/m1.mjs 9110 $WS --phase pre   # then --phase adopt, --phase post; extras.mjs
GD_KEEP_BAZEL=1 scripts/runtime/stop.sh $R/m1/home; scripts/runtime/host-start.sh $WS 9110 $R/m1/home all
node tools/runtime-e2e/tests/install-m1/warm.mjs 9110 $WS reopen; scripts/runtime/stop.sh $R/m1/home
# M2 sync (stdio, no port)
node tools/runtime-e2e/tests/m2-sync/m2-sync.mjs $(scripts/runtime/copy-fixture.sh ws-multilang $R/m2s/ws) $R/m2s/home
# M2 run/test
WS=$(scripts/runtime/copy-fixture.sh ws-multilang $R/m2r/ws); bash tools/runtime-e2e/tests/m2-run/window-start.sh $WS 9110 $R/m2r/home all
#   sync command, run_configs, then gutter-run.mjs / rerun-failed.mjs / rerun-session.mjs / run-anything.mjs /
#   console-links.mjs / debug.mjs; restart (GD_KEEP_BAZEL=1 stop.sh + window-start.sh) → gutter-run.mjs java/BUILD 32
# M3 (jdtls + basedpyright installed in the home)
WS=$(scripts/runtime/copy-fixture.sh ws-multilang $R/m3b/ws); scripts/runtime/host-start.sh $WS 9110 $R/m3b/home all
node tools/runtime-e2e/tests/final/m3-final.mjs 9110 $WS model    # then: settings; restart; reopen
# U-3 (web) and U-5
scripts/runtime/start.sh <ws-minimal copy with empty u3_probe.bzl> 9110 $R/u3/home; node tools/runtime-e2e/tests/final/u3-web.mjs $R/u3/home
node tools/runtime-e2e/tests/m3-model/u5-restricted.mjs <ws-minimal copy> $R/u5/home
```

Evidence: `target/runtime-shots/final/` (JSON per check, server logs), `target/runtime-shots/install-m1/`,
`target/runtime-shots/m2-sync/`, `target/runtime-shots/final-u3-typing.png`. The earlier evidence is kept in
`target/runtime-shots/_prev/`.
