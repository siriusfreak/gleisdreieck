# Runtime verification: DESIGN.md §6.6 items 1 (Install) and 2 (M1 editor)

- **Date**: 2026-12-06
- **IDE**: OpenIDEA `openidea-server 0.1.58-nightly.20261205` (protocol 4, plugin API 1.21), the official release binary
- **Plugin**: `plugin/` as of this tree, `plugin/dist/plugin.wasm` built 22:23, newer than every source file (package digest `bdc61841…`). It was not rebuilt.
- **Fixture**: copies of `fixtures/ws-multilang` under `/private/tmp/gd-rt-install-m1/{ws,ws2,ws3,ws4}`, home `/tmp/gd-rt-install-m1/home`, port 9101
- **Harness**: host mode (`scripts/runtime/host-start.sh`, the real plugin host `openidea-server --stdio`) for everything the plugin does. Web mode (`start.sh` + Playwright) was used only for what the window shows without the plugin; see docs/runtime-harness.md for why.
- **buildifier**: installed with `brew install buildifier` (10.2.0, 6.6 MB bottle). The plugin formatter was selected through `[languages.pluginFormatters] starlark = "gleisdreieck.bazel"` in `<home>/config/settings.toml`, which is the U-11 patch.

## How to reproduce

```sh
WS=$(scripts/runtime/copy-fixture.sh ws-multilang /tmp/gd-rt-install-m1/ws)
mkdir -p /tmp/gd-rt-install-m1/home/config   # settings.toml: [mcpServer] as in common.sh + [languages.pluginFormatters] starlark = "gleisdreieck.bazel"
scripts/runtime/host-start.sh "$WS" 9101 /tmp/gd-rt-install-m1/home all
node tools/runtime-e2e/tests/install-m1/m1.mjs 9101 "$WS" --phase pre    # install + M1 (first window call adopts: see F1)
node tools/runtime-e2e/tests/install-m1/m1.mjs 9101 "$WS" --phase adopt  # editor-focused adoption
node tools/runtime-e2e/tests/install-m1/m1.mjs 9101 "$WS" --phase post   # waits for "target graph:", repeats M1
node tools/runtime-e2e/tests/install-m1/extras.mjs 9101 "$WS"            # injections, selection ranges, quick fixes
# restart on the same home/ws → warm.mjs … reopen; fresh home + new copy → warm.mjs … first-open
node tools/runtime-e2e/tests/install-m1/warm.mjs 9101 "$WS" reopen
scripts/runtime/stop.sh /tmp/gd-rt-install-m1/home
# web: scripts/runtime/start.sh <copy> 9101 <home>; node tools/runtime-e2e/tests/install-m1/web-langs.mjs <home>
```

Evidence (all under `target/runtime-shots/install-m1/`):

| file | contents |
|---|---|
| `pre.json` | install report, language ids, and every M1 check before the first sync completed (the sync started at the first window call) |
| `post.json` | the same M1 checks after the full sync (`target graph: 58 targets, 45 imported`) |
| `adopt.json` | events after the `editor-focused` event |
| `extras.json` | genrule shell injections, selection ranges, `glob-empty` and `.bazelrc` quick fixes |
| `warm-reopen.json` | re-open: warm-up preload before adoption, adoption through an event, `syncOnOpen=ifNeeded` |
| `warm-first-open.json` | first open on a fresh copy, adoption through an event: no plugin WARN |
| `server-run{1,2-reopen,3-first-open,4-render-adoption}.log` | server stderr (plugin `host::log` lines carry `plugin=gleisdreieck.bazel`) |
| `web-0{1..7}-*.png` | web UI: project tree, and BUILD, rules.bzl, MODULE.bazel, .bazelproject, .bazelrc and .bazelversion open in the editor |

Host mode has no window, so "screenshots" of plugin behaviour are not possible on this nightly. The JSON files above
hold the exact host answers instead: highlight kinds, decoded semantic tokens, completion labels, hover markdown,
goto locations, rename `WorkspaceEdit`s, diagnostics events and `lsp_format` edits.

## Verdicts

### 1. Install

| Item | Verdict | Evidence |
|---|---|---|
| Package accepted (manifest, assets, SVGs, wasm linked against API 1.21) | **PASS** | `plugin_sync_packages` → `{"failed":[],"installed":["gleisdreieck.bazel"],"missing":[],"removed":[]}`. It goes through `install_from_dir`, the same validation as Install from Disk (`remote_host.rs:434`). |
| Keymaps accepted (`Meta+Alt+G Meta+Alt+H` / `…J`) | **PASS** (validation) | A single invalid binding rejects the whole package (`ui_points.rs:399 validate_binding`). The package installed. |
| Menus and `when` clauses accepted | **PASS** (validation) | `validate_when` runs for every menu `when` (`ui_points.rs:301`). The package installed. Whether the clauses take effect (`resourceIsDir`, `viewItemKind == tt`, `resourceFilename == .bazelproject …`) is **NOT-TESTABLE**: this nightly's web mode runs no plugin host, and host mode has no menus. |
| Languages registered | **PASS** | `plugin_sync_languages` → `{"languages":4,"rejected":[],"unresolved":[]}`. `doc_language`: BUILD.bazel, BUILD, MODULE.bazel, *.bzl → `starlark`; `.bazelproject` → `bazelproject`; `.bazelrc` → `bazelrc`; `.bazelversion` → `bazelversion` (`pre.json` `install.langIds`). In the web UI the editor opens all six fixture files with these ids (`web-0*.png`, `doc_open.language`). |
| Activation without errors | **FAIL** (minor; see F1) | The activation itself is clean: 8 `subscriptionsChanged` events, both console-link rules accepted (`plugin_console_links`, two patterns, `enabled:true`), and no plugin log line until the first window call. Then, when that first call is the targets view render (`plugin_view_render`), the plugin logs `WARN ide_plugin::wit_host: gleisdreieck: status item: invalid: can only ask the user from a command or event plugin=gleisdreieck.bazel`. This happens every time (runs 1, 4 and 5). When adoption comes from an `editor-focused` event instead (runs 2 and 3), the log has no plugin lines at all. |
| Warm-up (client-less `gd.warm`, U-25) | **PASS** | Run 3 (fresh copy, no window call): after 10 s, `.bazelproject` directory completion already lists the BuildIndex packages (`broken cpp go java kotlin python …`), and builtin hover (`select`) works. Run 2 (re-open): before adoption, cross-package label completion `//python/libs/` returns `//python/libs/my_lib2:my_lib2, //python/libs/my_lib:my_lib`, so the index was preloaded by warm-up. |
| No Bazel before adoption (U-14) | **PASS** | Runs 2 and 3: 0 `outputChanged` events before the first window-bound call (`warm-*.json` `preAdoption_bazelOutput: 0`). |
| Adoption | **PASS** with F1 | Through `editor-focused` (`plugin_set_active_file`): `contextChanged workspace=true` and status `Bazel: not synced` (first open) or `Bazel: synced` (re-open), then quick + full sync on first open. On re-open (`syncOnOpen=ifNeeded`) it runs only `bazel info` → "bazel info unchanged since the last complete sync: no sync needed". `bazel-file` for `python/lib.py` → header `//python:library` with Build/Copy label/Jump to BUILD and the 3 tests using it. Through the targets view render (the first call in run 1), adoption works but its status item is refused (F1). With `required` grants (no `process:bazel`), the `bazel` status item ("no permission") **never** appears, even after a later `editor-focused` event. Only the "Bazel workspace detected" notification arrives (run 5). |

### 2. M1 editor (Starlark, `.bazelproject`, `.bazelrc`, `.bazelversion`, buildifier)

| Item | Verdict | Evidence (`pre.json` / `post.json` / `extras.json`) |
|---|---|---|
| Lexical highlighting (syntax provider) | **PASS** | `doc_highlights` on python/BUILD: `load`=keyword, strings=string, `#…`=comment, `py_binary`=functionCall, `name`/`srcs`=attribute, punctuation/operator. On rules.bzl: `def`/`if`/`else` keyword, def name=function, `ctx.actions`=property, `declare_file`=functionCall, `"""\` escape, triple-quoted strings. |
| Semantic highlighting | **PASS** (cosmetic F3) | `lsp_semantic_tokens` (the host's merged plugin tokens are **absolute** `[line,col,len,type,mods]`, not LSP deltas: `ide-host/src/plugins/semantic_tokens.rs merge`): loaded symbols → `function`; BUILD callees → `function+defaultLibrary`; named-argument names and their `=` → `parameter` (HG port, intended); def names → `function+declaration`; parameters → `parameter+declaration`, references included (F3). |
| Completion: rules / builtins | **PASS** | At statement position in BUILD.bazel, `glob filegroup genrule cc_library java_library py_binary load exports_files package select` are all offered (Bazel 8.2.0 builtins + rules_go/rules_kotlin, `statement.has`). |
| Completion: attributes | **PASS** | Inside `filegroup(name=…, srcs=…, ▮)`: `data compatible_with … visibility`, minus `name`/`srcs` already given, then expression globals. Signature help `filegroup(name, srcs=[], data=[], …)`, active parameter 0. For rules loaded from `@rules_python` (`py_library`), no attributes are offered before or after sync (the loaded binding shadows the builtin, and the external definition is `py_library = _py_library`). This is in line with D11 (builtin / user `def` only), so it is noted, not failed. |
| Completion: labels | **PASS** (minor F2) | Own package `[":▮library"]` → `:binary :library :failing_test :pytest_test` (own target excluded). Cross-package `"//python/libs/▮"`: `[]` before the first sync (index-only by design §4.7.2), then `//python/libs/my_lib2:my_lib2 //python/libs/my_lib:my_lib`. `"//▮"` → all 25 workspace targets. Visibility → `//visibility:public|private`. `srcs` → package files (incl. files in subdirectories without BUILD, e.g. `expected/…`) plus `:gen`. After sync, the own target `:test` shows up in its own `deps` (F2). |
| Completion: `load()` paths and symbols | **PASS** | `load("//python/rules:▮` → `//python/rules:rules.bzl`; symbol position → `test_codegen_files_py`. |
| Diagnostics (clean files) | **PASS** | No plugin diagnostics on any of the 13 unmodified Starlark files of the fixture, before and after sync (no false positives). |
| Diagnostics (errors) | **PASS** | An unsaved edit published `glob-empty` (error + per-pattern warning), `unresolved-load-symbol`, `unused-declaration` (hint), `call-validation` ("Cannot find a parameter with name: 'bogus_attr'."), `undefined-variable`, `def-in-build`, `unterminated-string`, and `syntax` ("<expression> expected, got ')'"). Reverting clears them (`items: []`). Quick fixes: "Remove argument", "Set allow_empty = True". |
| Go to definition: labels | **PASS** | `":library"` → `python/BUILD:13:12` (name literal). `"//python/libs/my_lib2"` → `python/libs/my_lib2/BUILD:4:12`. `"//python/generated:generated_files_lib"` → `generated/BUILD:13:12`. `"bin.py"` → `python/bin.py`. `@rules_python//python:defs.bzl`: nothing before sync, `…/external/rules_python+/python/defs.bzl` after sync. |
| Go to definition: `load()` | **PASS** | Load path → `python/rules/rules.bzl:1`; load symbol `"test_codegen_files_py"` → rules.bzl:160; call `test_codegen_directory_py(` → rules.bzl:147; identifier `_test_codegen_directory_py_impl` → rules.bzl:68; alias `RulesPythonPyInfo(` → the load (before sync) or `defs.bzl:28` in rules_python (after sync). Document links: srcs files, and after sync also the external `defs.bzl`. |
| Rename | **PASS** | `prepare_rename` ranges are correct. Target `library` → `library2`: 4 edits (name + 3 `":library"` references) in python/BUILD, `preview:false`. Local `setup_init_file` → 3 edits. `.bzl` top-level `test_codegen_files_py` → rules.bzl definition + generated/BUILD `load(…, test_codegen_files_py = "codegen_files_py")`, an alias that keeps the BUILD call valid, `preview:true`. Edits were not applied (the fixture copy is unchanged on disk). |
| Outline / structure | **PASS** | python/BUILD → 5 targets `struct binary (py_binary)` …; rules.bzl → 3 constants, 2 `def`s with `(ctx)`, 2 rules. `.bazelproject` → sections as `key`. |
| Folding | **PASS** | python/BUILD: `imports 1-2`, one region per call, nested list. rules.bzl: license comment block, defs, nested calls/lists, comment pairs. |
| Hover docs | **PASS** | `genrule` → signature + full Bazel docs. Param `name` of `filegroup` → "Parameter of `filegroup` (required)…". `select`, `rule(`, `depset(` → builtin docs. User def → its signature. Label `":library"` / `"//python/libs/my_lib2"` → rule-call summary with the BUILD path. `attr.bool` → none: module members are not in the builtins data (same as HG), so this is noted, not failed. |
| Shell injection (`genrule cmd`) | **PASS** | `plugin_language_visuals.injections`: two `shellscript` ranges for `"echo hi > $@ && " + "cat $(location :x)"`. |
| Selection ranges | **PASS** | String content → string → list → argument → call args → call → file. |
| `.bazelproject` completion | **PASS** | Section names at column 0 (26 incl. `import`/`try_import`). `directories:` values → BuildIndex package dirs. `targets:` values `//py▮` → the 10 python targets (from the quick-sync index; empty before the first sync). Booleans → `true false`. |
| `.bazelproject` diagnostics | **PASS** | `unsupported_section` for an unknown section, and `invalid_value` "'maybe' is not one of the accepted variants: true, false". Quick fixes: "# suppress:" and merge duplicate `directories` sections. On the clean fixture: one warning, `Section 'python_code_generator_rule_names' is not supported` (L9). HG's plugin sources do not define this section either; it occurs only in HG's test project. So this matches HG and is not a false positive. |
| `.bazelproject` hover | **PASS** | `derive_targets_from_directories` and `import_depth` → section docs. |
| `.bazelrc` | **PASS** | No diagnostics on the fixture. Highlights: `try-import`/`common` keyword, flags attribute, paths string. Completion: commands at line start (`common … try-import`), flags for `--enable_pl▮`, configs `--config=▮` → `ci` (declared in the file). Hover on `--enable_platform_specific_config` → type, default, help, commands. Diagnostics: `unknown_flag` (warning) ×2, `flag_not_applicable` (info). Quick fix: renamed flag → `--incompatible_strict_action_env`. Document links and goto for `try-import %workspace%/…` work. |
| `.bazelversion` | **PASS** | `8.2.0` → number, no diagnostics. Completion: `8.2.0 latest latest-1 last_green last_rc rolling`. `not a version!!` → error `bazelversion_invalid`. |
| buildifier formatting | **PASS** | `lsp_format` (plugin formatter selected via `[languages.pluginFormatters]`, U-11 works from the global settings file) on an unsaved `filegroup(name="x",srcs=["b.txt","a.txt"],…)` → a single minimal edit, identical to `buildifier --path=BUILD.bazel --type=auto` (sorted srcs, one argument per line). `MODULE.bazel` → the same edit as the buildifier CLI (`module(` split). rules.bzl is already formatted → `[]`. No plugin log lines. |

## Findings in our code

**F1 (FAIL, activation/adoption): adoption from a non-interactive call loses the `bazel` window status item.**
The targets view `render` (`plugin/src/ui/targets.rs:247`) and Search Everywhere (`plugin/src/ui/search.rs:22`) call
`events::adopt_invoking`. On the first call from a window this runs `adopt` (`plugin/src/events.rs:330-358`), and
`effects::apply` (`plugin/src/effects.rs:78-83`) shows the `Effect::Status` at once because the call is bound to the
root's window. The host allows `set_window_status_item_menu` only in commands, view events and events
(`ide-plugin/src/wit_host.rs:609-623`; `interactive = true` only in `runtime.rs:2407/2582/2597`; provider and view
render calls are not interactive). So `ui/status.rs:51` fails. `effects::show_status` (`effects.rs:112-116`) only
logs the error, and nothing is stashed in `ProjectUi.status` for the next interactive call. When a sync follows, the
next tick sets the item again about 300 ms later (run 1). Without a follow-up tick the item never appears: with the
`required` grants, "Bazel: no permission" was never shown, even after an `editor-focused` event (run 5). In the
desktop, an open Bazel tool window or a search can make the view render the first window call.
Fix: when the status item cannot be set (an `Invalid` error from a non-interactive call), store it in
`ProjectUi.status` so the next interactive call shows it (`adopt_invoking` already does that). Alternatively, make
render/search only mark the root for adoption and run `adopt` from the next command, event or view event.

**F2 (minor): label completion offers a target to itself after sync.** `target_candidates`
(`crates/gd-starlark-sema/src/complete.rs:189-213`) skips the enclosing call's own `name` only for targets parsed from
the file (line 195). The index candidates (line 206, from `World::target_labels`, `plugin/src/world.rs:767-779`) are
not filtered. After a sync, `py_test(name = "test", deps = [":▮"])` therefore offers `:test`, a self-dependency.
Before the sync it does not. Fix: also skip `t.label == format!(":{own}")` (and the absolute form for the own package)
in the index loop.

**F3 (cosmetic): parameter references carry the `declaration` modifier.** `tokens.rs:64` maps references of
parameters to the same `SemKind::Parameter` as the declarations (`tokens.rs:52`), and `plugin/src/convert.rs:300` maps
it to `parameter + declaration`. So every `ctx` use in rules.bzl is tagged `parameter+declaration`. Themes that style
declarations differently would show every use as a declaration. Fix: give references a separate kind (or only the
binding range) without `TokenModifier::Declaration`.

## Host limitations and notes (not our defects)

- Web mode of this nightly runs no plugin code (`plugin_list` stubbed). Plugin highlighting, gutter icons, menus,
  keymaps, `when` clauses in action, and the status bar cannot be seen in a browser. All plugin checks above therefore
  ran in host mode (`--stdio`).
- `lsp_semantic_tokens` returns the host's merged plugin tokens with **absolute** positions (`semantic_tokens.rs
  merge` pushes `[line, col, len, type, mods]` without delta encoding). docs/runtime-harness.md calls them
  "LSP-encoded"; decode them as absolute.
- Document links before the first sync covered only the first srcs files of python/BUILD (`bin.py`, `lib.py`). After
  sync all files plus the external `defs.bzl` were linked. This is consistent with the per-call file-read budget of
  providers (§3.2: at most 2 small reads); it was not investigated further.
- The status/notification UI that the plugin sends (`windowStatusItemChanged`, `notification`) was read from host
  events. There are no capability prompts in host mode (the client is the authority).
- Each workspace copy has its own Bazel output base under `/private/var/tmp/_bazel_sirius/`. The servers of ws, ws2
  and ws3 were shut down (ws4 never ran Bazel), but the output bases remain on disk.
