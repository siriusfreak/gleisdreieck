# DESIGN.md review: API feasibility and correctness

Reviewer lens: every API, manifest, budget and sandbox claim in `docs/DESIGN.md`, checked against the real host and SDK
source (`_ref/openidea/crates/**`, `_ref/openidea/src/**`, `vendor/openidea-plugin/**`, which is byte-identical to the
`_ref` SDK), plus the wasm32-wasip2 constraints on the logic crates.
Paths: `OI/` = `/Users/sirius/repos/gleisdreieck/_ref/openidea/`, `SDK/` = `/Users/sirius/repos/gleisdreieck/vendor/openidea-plugin/`.

## Checked and fine (no action needed)

- **All 17 exports together compile and link.** A throwaway crate at `/tmp/gd-probe` (outside the repo) implements every trait
  and calls `register_plugin!(G, syntax, providers, hover, diagnostics, semantic_tokens, language_features, rename,
  injections, indexing, views, details, execution_configurations, test_results, run_anything,
  run_configuration_completion, search, mcp)`. `cargo build --offline --target wasm32-wasip2` passes. The largest
  in-tree user of `register_plugin!` exports only 6, so this was the riskiest unproven claim in §3.12.
- **Manifest top level and the following points pass validation as written:** `plugin.toml` top-level keys, capability
  strings (including `fs.read:~/.cache/bazel` and the `[capabilities.reasons]` keys), activation events, categories,
  provider kinds (all 14 exist in `ProviderKind`), `documentIndexers`, `markerIcons`, `runConfigurations`,
  `runConfigTypes` (all keys are camelCase fields of `RunConfigTypeDecl`), `runAnything`, `views` (`detail`, `when`),
  `searchCategories`, `mcpTools` (the namespaced name is 37 bytes, under 64), `skills`, `fileTemplates` (`fileName`,
  `variables`), menu ids, and `viewItem.context` + `view`.
  - Sources: `OI/crates/ide-extension/src/manifest.rs:206-520`, `OI/crates/ide-extension/src/capability.rs:345-427`,
    `OI/crates/ide-host/src/plugins/{ui_points.rs,providers.rs:219-292,navigation.rs:784-799,mcp.rs:25-60,search.rs:23-40,skills.rs:50-71,execution.rs:369-391}`.
- **The host links full WASI p2** (`wasmtime_wasi::p2::add_to_linker_sync`, `OI/crates/ide-plugin/src/runtime.rs:804`), so
  `std::time`, `HashMap` RandomState and `OnceLock` work in wasm. There are no preopened directories, so `std::fs` fails
  at runtime, which matches the "no `std::fs`" rule. Threads and `std::process` compile but fail at runtime, so the ban
  in §2.2 is correct.
- **U-2 (Run Anything → timer → `start_run`) can be settled from source.**
  - Run Anything `run()` is called with `client = Some(window)` but `interactive = false`
    (`OI/crates/ide-host/src/plugins/mod.rs:1656-1675`, `OI/crates/ide-plugin/src/runtime.rs:1538-1550`).
  - `schedule` stores that client (`OI/crates/ide-plugin/src/wit_host.rs:1910-1914`,
    `OI/crates/ide-host/src/plugins/api.rs:3874`). The timer is then queued per (plugin, client)
    (`OI/crates/ide-host/src/plugins/mod.rs:2372-2385`).
  - `handle_events` sets `interactive = true` (`OI/crates/ide-plugin/src/runtime.rs:2597`), so `require_window()`
    passes (`OI/crates/ide-plugin/src/wit_host.rs:609-623`).
  - Downgrade U-2 to "source-verified; confirm at runtime".
- **U-17:** `||` is valid in when clauses (`OI/crates/ide-extension/src/when.rs`). The client sets `viewItemKind` to the
  part of the key before the first `:` (`OI/src/features/plugins/uiPoints.tsx:244`), so `tt://a:b` gives `tt`. Settled.
- **MCP `bazel_query` with a blocking `run_process` is safe.** The host gives blocking process calls `remaining − grace`
  and returns `Err` instead of trapping (`OI/crates/ide-plugin/src/wit_host.rs:2037-2061, 2395`).

## Issues

1. **[blocker] Keymap chords `Ctrl+Alt+G H` / `Meta+Alt+G H` are refused, and this rejects the whole package.**
   - Evidence: DESIGN.md:1672-1679.
   - `validate_binding` requires Ctrl, Alt or Meta in **every** stroke of a chord. The second stroke `H` has none
     (`OI/crates/ide-host/src/plugins/ui_points.rs:400-421`, error at :419).
   - A failed declaration aborts the whole contribution set with `?` (`OI/crates/ide-extension/src/registry.rs:265-268`).
     The plugin would not install at all.
   - U-20 is therefore already answered: false.
   - Fix: use modifiers in both strokes, e.g. `key = "Ctrl+Alt+G Ctrl+Alt+H"`, `mac = "Meta+Alt+G Meta+Alt+H"` (same for
     `J`), or single strokes such as `Ctrl+Alt+Shift+C`. Add a lint test that ports `validate_binding` (§6.3). Mark U-20
     resolved.

2. **[major] The single per-plugin `gd.tick` timer, and every process the engine spawns, are bound to whichever window
   made the call. Closing that window silently stops or kills other projects' jobs.**
   - Evidence: DESIGN.md:1284-1293 (one `gd.tick`, `timer_armed: bool`), 1220, 1292-1293.
   - Timers are per plugin and keyed by id, so setting `gd.tick` again replaces it (`api.rs:3870`). Each timer carries
     the setting call's client (`api.rs:3874`) and is dropped when that window's project closes (`mod.rs:2147-2150`).
   - Processes record the spawning call's client (`api.rs:3936-3937`) and are killed when that window closes
     (`api.rs:1091-1105`).
   - Failure case: window B's tick spawns project A's queued sync. Closing B kills A's bazel, and the only tick timer
     disappears while `timer_armed` stays `true`, so A's job never finishes.
   - Fix:
     - Use one timer per root, `gd.tick.<h>` (at most 16 pending; fine for at most 4 roots).
     - Arm it only from a call whose client belongs to that root: a command or event in that root's window, or
       `invoking_project()` matching it. Keep `armed` per root.
     - Spawn a root's jobs only inside that root's tick.
     - Re-arm on any event from that root's window while a job is active.
     - In `ProjectClosed(root)`, kill and release that root's handles explicitly.
     - Add a `HostIo::window_of(root)` notion, or pass the invoking root into `Engine::tick(root, …)`.

3. **[major] The global `bazel` status item and the badge cannot represent per-project state.**
   - Evidence: DESIGN.md:144, 1139, 2076-2078.
   - `set_status_item_menu` is global and shows in every window, Bazel or not (`SDK/src/host.rs:2353-2355, 2672-2674`).
     That contradicts the reason given at DESIGN.md:1727-1730.
   - `set_window_status_item*` and `set_view_badge` need an invoking window and a command or event call
     (`OI/crates/ide-plugin/src/wit_host.rs:747-750`, `SDK/src/host.rs:2451`), so they fail in `activate` and in ticks
     without a client.
   - Fix:
     - Make `bazel` a **window** item (`set_window_status_item_menu`), set from that root's tick or event (issue 2).
     - Never set the global item; if one is needed, set it once to an empty or neutral state.
     - Drop `busy`/`error` from `Effect::Status`: `StatusItem` has only `text`, `tooltip` and `command`
       (`SDK/src/types.rs:149-154`). Encode the state in the text instead.

4. **[major] The design never mentions the 256 MiB linear-memory cap or the 5·10⁹ fuel per call, and several data paths
   will exceed the memory cap on real monorepos.**
   - Evidence: DESIGN.md:992, 808, 1876, 1830, 1308.
   - Limits are in `OI/crates/ide-plugin/src/types.rs:621-631` (`memory_bytes: 256 << 20`, `fuel: 5_000_000_000`).
     Growth failure traps (`trap_on_grow_failure(true)`, `runtime.rs:1308-1313`).
   - A trap rebuilds the instance, which kills all bazel children (`ChildRes` drop → `release_process`,
     `wit_host.rs:362-366`) and counts toward the 3-crash limit.
   - Problem paths:
     - `SyncSnapshot.infos: Vec<TargetIdeInfo>` with `serde_json::Value` fields. 10⁴–10⁵ info files at 5–20 KB each is
       already hundreds of MB.
     - `snapshot::to_shards` and `from_shards` hold the whole snapshot plus all shard strings at once.
     - `aquery_out::parse_file_writes(jsonproto: &str)` takes a single up-to-128 MiB JSON document. Parsed into a
       `Value` tree, it is 2–4 times that.
     - The quick-sync `streamed_jsonproto` keeps every rule attribute.
   - Fix:
     - Add a "Resource limits" row to §3.2: 256 MiB memory, 5·10⁹ fuel per call, a trap kills children.
     - Do not persist raw `infos`. Reduce each info file to `TargetSummary` and model rows as soon as it is read, and
       write shards incrementally (one shard per tick).
     - Make `parse_file_writes` a streaming scanner fed per poll chunk, or require `aquery --output=streamed_jsonproto`
       (one action per line, Bazel ≥ 7; verify in WP12, add to U-1).
     - Add `--proto:output_rule_attrs=srcs,tags,main_class,test_class,…` and `--noproto:rule_inputs_and_outputs` to the
       quick-sync query.
     - Give WP8 and WP11 an acceptance test: peak heap ≤ 128 MiB on a synthetic 50 000-target workspace.

5. **[major] Any provider call over 500 ms, or any panic or trap, kills running bazel jobs. The design treats these as
   latency or "no panics in parsers" problems only.**
   - Evidence: DESIGN.md:1222, 1235-1236, 2236.
   - `edit_hard` calls are interrupted and the instance is rebuilt (`types.rs:606-607, 626`). The rebuild drops all
     `Child` handles, which kills the processes.
   - `panic = "abort"` plus wasm means any panic in any logic crate (slicing at a non-char boundary, `todo!()` stubs,
     index out of range) has the same effect.
   - Fix:
     - Bring all logic crates linked into the plugin under the panic rules, not only parsers: deny
       `clippy::{unwrap_used, expect_used, indexing_slicing, string_slice, panic, todo}` in non-test code.
     - Extend the mutation and fuzz tests to sema, projectview, bazelrc, bep and runtest.
     - Run syntax-provider and edit-path work against a wasm-adjusted budget: native ≤ 10 ms, assuming wasm is 3–5×
       slower.
     - Cache highlights and parse per document version.

6. **[major] Saved "Bazel"-type configurations get no test tree and no `select_tests`.**
   - Evidence: DESIGN.md:1992, 1978-1979.
   - Test-result routing calls `run_configuration(client, owner, id)`, which only finds **detected** (exported) ids
     (`OI/crates/ide-host/src/plugins/api.rs:4429-4446`). It also requires `framework == "plugin"`
     (`execution.rs:429-450`).
   - Configs created by `upsert_run_configuration` get ids `plugin:<plugin>:<type>:<uuid8>`, which are never detected.
     `parse_test_results` returns an error or `None` for them.
   - Fix: state that saved configs show console output only, and remove them from the §4.4.4 parser list. For a tree,
     the user should run the exported `bz-t-*` config. Optional: make `save-run-config` export the target as a pinned
     per-target `bz-` config (added to `recent`, so it is always in the export list) instead of a custom-type config.
     Alternatively, propose a host change: test-results routing for `runConfigTypes` configs.

7. **[major] `find_files` is silently capped at 10 000 results.**
   - Evidence: DESIGN.md:1332 (`find_files("**/BUILD*", 200000)`), 1115.
   - `limit.min(MAX_FIND)` with `MAX_FIND = 10_000` (`OI/crates/ide-plugin/src/wit_host.rs:385, 1171`).
   - Large repos have more than 10 k BUILD files, so `BuildIndex`, package completion and label resolution are silently
     incomplete. The glob also matches files such as `BUILD.md` and `BUILDING.txt`.
   - Fix:
     - Use two globs, `**/BUILD` and `**/BUILD.bazel`.
     - Treat a result of exactly 10 000 as truncated: mark the index partial and fall back to lazy per-directory
       `Project::exists` probes.
     - Prefer the package list from the quick-sync query (`TargetIndex::packages`) as the primary source.
     - Document the cap on `HostIo::find_project_files`.

8. **[major] The `activate` warm-up can exceed the 5 s budget, and a failed activation disables the plugin.**
   - Evidence: DESIGN.md:1331-1333.
   - Warm-up does `projects()` × (`exists` + read `index-<h>.json`, up to MBs) + `find_files` (walks the tree when the
     project index is cold, `api.rs:3402-3440`) + parsing about 6 MiB of builtins JSON in wasm, all inside `activate`
     (`runtime.rs:2393`, 5 s).
   - Fix: `activate` only subscribes, reads storage meta and arms a per-root warm-up tick. Load the index, `BuildIndex`
     and builtins time-sliced in the first ticks. Providers that run before warm-up answer without builtins.

9. **[major] Details "Query" tab: the toggle builds an invalid command line, and the tab bypasses the one-command-per-
   workspace rule.**
   - Evidence: DESIGN.md:2072-2074.
   - `LogToggle.args` are **appended** to `args` (`SDK/src/details.rs:9-11`). The result is
     `query --output=build //a:b query deps(//a:b)`.
   - The IDE starts the `ProcessLog` on selection, outside the engine queue, so it blocks on the server lock during a
     sync.
   - Fix: use two separate tabs, `["query","--output=build",label]` and
     `["query","deps(<label>)","--output=label_kind"]`. Use toggles only for appended flags (e.g. `--keep_going`). While
     a job runs on that root, return `Pane::Message("Bazel is busy…")` instead of a `Log`.

10. **[minor] `when = "resourceExtname == .bazelproject"` never matches the default file name.**
    - Evidence: DESIGN.md:1623, 2621.
    - The client computes `resourceExtname` from `lastIndexOf(".")` and keeps it only if the index is above 0
      (`OI/src/features/plugins/uiPoints.tsx:185-189`). For `.bazelproject` the index is 0, so the extension is `""`.
    - Fix: `when = "resourceFilename == .bazelproject || resourceExtname == .bazelproject"`. Close U-16 as "includes the
      dot; dotfiles have none".

11. **[minor] Caret-based commands need `editor.read`, which the design does not declare.**
    - Evidence: DESIGN.md:1348-1363, 1587-1595.
    - `copy-label`, `target-actions` and `build-file` from `editor.context` in a BUILD file need the target under the
      caret. `TextEditor::selections()` and `document()` need `editor.read` (`SDK/src/host.rs:2270-2278`).
    - Fix: add optional `editor.read` with a reason. If it is not granted, act on the whole file (all targets, or the
      owning targets) and say so.

12. **[minor] Missing subscriptions for `RunExited` and `RunStarted`.**
    - Evidence: DESIGN.md:1329 vs 1345.
    - Runs the plugin started report `run-exited` without a subscription (`execution.rs:302-322`). Runs the **user**
      started (Run button on `bz-*`) need `EventKind::RunExited`, and `run-started` always needs a subscription
      (`execution.rs:1352-1365, 1403-1404`).
    - Fix: subscribe `RunExited` and `RunStarted` in `activate` step 3.

13. **[minor] One settings snapshot is wrong when several projects are open.**
    - Evidence: DESIGN.md:1244, 1325.
    - `settings.get` resolves "project over global" from the **call's** `workspace_root`
      (`OI/crates/ide-plugin/src/wit_host.rs:2742-2744`). In `activate` and in client-less ticks it returns global
      values only.
    - Fix: keep `Settings` per root, read in a call whose invocation is that root (its window's tick or event), and
      re-read on `settings-changed` per window.

14. **[minor] The lossless drain rate is too low for large query and aquery outputs.**
    - Evidence: DESIGN.md:1276, 1830.
    - One `poll(1 MiB)` per 500 ms tick is about 2 MiB/s. With a 4 MiB pipe buffer, bazel stalls and a 100 MiB query
      takes over 50 s just to drain.
    - Fix: in each tick, loop `poll` while a full chunk comes back and the time slice (≈ 200 ms) allows. Make the next
      tick sooner (250 ms) while output is pending.

15. **[minor] Exported per-target configs bake a fixed `bep-run-<slot>.json` into their args.**
    - Evidence: DESIGN.md:1958.
    - Two concurrent runs of configs that share a slot overwrite each other's BEP, and the slot cannot rotate because
      the args are static.
    - Fix: give each per-target config its own file (`bep-run-<hex16>.json`; names are reused, so the count stays
      bounded by `maxRunConfigurations`). Pass the BEP path in `start_run` extra args only for ad-hoc runs.

16. **[minor] Helper commands show up in the Command palette.**
    - Affected: `run.prepare`, `gutter`, `open-label`, `status-menu` (DESIGN.md:1513-1565).
    - Console-link clicks pass the argument as JSON `{text, line, argument}` (`OI/src/features/run/ConsoleView.tsx:86`).
      `open-label` must parse that; the design does not say so.
    - Fix: give helper commands a `when` that is never true (e.g. `when = "plugin.gleisdreieck.bazel.internal"`;
      `CommandDecl.when`, `OI/crates/ide-host/src/plugins/points.rs:26-28`). Handle `arg == None` gracefully, and
      specify the `open-label` argument format.

17. **[minor] Naming inconsistencies that will cause bugs.**
    - Evidence: DESIGN.md:1224 vs 1310 (`p-<h>-runconfigs.json` vs `runconfigs-<h>.json`); DESIGN.md:2149-2151
      (`typeParameter`, `defaultLibrary`).
    - The SDK strings are `type-parameter` and `default-library` (`SDK/src/semantic_tokens.rs:30-58, 84-97`).
    - Fix: use `runconfigs-<h>.json` everywhere. Write the semantic-token mapping in terms of
      `TokenKind::TypeParameter` / `TokenModifier::DefaultLibrary` so nobody hand-writes strings.

18. **[minor] The document indexer runs on the same single instance as the editor providers.**
    - Evidence: DESIGN.md:2128-2137.
    - Initial indexing of thousands of `.bzl`/`.bazel` files queues behind or ahead of provider calls. Keys that depend
      on `RepoMapping` change after a sync, but files are re-indexed only when they change.
    - Fix: make `index()` O(file) with no cross-file reads. Derive keys only from the file's own path relative to the
      project and its label strings, falling back to the main repo when unsure. Do not depend on the synced mapping.
      Document that external-repo keys are best effort.

19. **[minor] The `gd-cli` and `xtask` exclusion from wasm builds is not enforced.**
    - Evidence: DESIGN.md:2247, 2502.
    - `std::process` and `std::thread` compile on wasip2, so a wasm build of the workspace "succeeds" while the tools
      would fail at runtime.
    - Fix: keep the explicit `--exclude` in `scripts/check.sh`, and add
      `#[cfg(target_family = "wasm")] compile_error!("native only");` to both `main.rs` files so a mistaken wasm build
      fails loudly.

## Appendix B updates implied by source reading

- U-2: source-verified (see "Checked and fine"). The runtime check is a formality.
- U-16: false for dotfiles (issue 10).
- U-17: verified.
- U-20: false, and a blocker (issue 1).
- New U-21: `aquery --output=streamed_jsonproto` is available on Bazel ≥ 7 (needed by issue 4).
