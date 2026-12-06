# Runtime verification: M2 sync (DESIGN.md §6.6 item 3, sync part)

Date: 2026-12-06. Runtime: OpenIDEA **v0.1.58-nightly.20261205** (`openidea-server --stdio`, plugin API 1.21), driven
headlessly by the harness of `docs/runtime-harness.md`. The plugin was built from this tree and was current
(`plugin/dist/plugin.wasm` was newer than every source file, so it was not rebuilt). Bazel 8.2.0 via bazelisk.
Workspace: copies of `fixtures/ws-multilang`.

**Result:** 2 FAIL, everything else in scope PASS. Neither failure blocks sync.

1. The window status item `bazel` is lost when a root is adopted from a call that is not a command or event.
   On a first open without the Bazel grant, the item never appears.
2. Every sync after the first one drops the BUILD line of every target from the index (`build_line`).

Root causes are below under **Findings**.

## How it was run

| run | port / home / workspace | what |
|---|---|---|
| 1 (interactive) | 9102, `/tmp/gd-rt-m2-sync/home`, `/private/tmp/gd-rt-m2-sync/ws` | `scripts/runtime/host-start.sh … required`, then `host-call.sh`: every item by hand, including cancel, autoSync, the view toolbar and the context commands. Grants were raised to `all` with `POST /resync`. Window requests were answered by `tools/runtime-e2e/tests/m2-sync/auto-answer.mjs 9102`. |
| 2 (scripted, fresh) | stdio only, `/tmp/gd-rt-m2-sync/run2/home`, `/private/tmp/gd-rt-m2-sync/run2/ws` | `node tools/runtime-e2e/tests/m2-sync/m2-sync.mjs <ws> <home>`: 29 checks, 27 PASS and 2 FAIL (the two findings). About 2 minutes. |

Both servers and both Bazel servers were stopped at the end (`scripts/runtime/stop.sh`, `bazel shutdown`).

**Evidence** is in `target/runtime-shots/m2-sync/`:

| file | contents |
|---|---|
| `m2-sync-report.json` | run 2 check results with details |
| `m2-sync-events.json` | every event the "window" received in run 2 |
| `sync-first-open.log` | the "Bazel" output channel of the first quick and full sync |
| `run1-events.json` | every event of run 1 |
| `run1-view-*.json` | targets view renders |
| `plugin-log-lines.txt` | plugin WARN lines of both runs |

**Screenshots:** none. Every plugin-made UI in scope (status item, Bazel tool window, problems from plugin
diagnostics, notifications) exists only in host mode. This nightly's web UI runs no plugin (`plugin_list` is `[]`,
see the harness doc), so a browser screenshot would show none of it. The UI state is shown by the host events
listed instead.

## Checklist

| # | item | verdict | evidence |
|---|---|---|---|
| 1 | **Grant permissions** | PASS | See details 1. |
| 2 | **Onboarding / detection** | PASS (notification, context, auto-sync); **FAIL** (status item on first open) | See details 2 and Finding 1. |
| 3 | **Quick sync** (also `sync-quick`) | PASS | See details 3. |
| 4 | **Full sync (aspect)** (`sync`, `sync-build`) | PASS | See details 4. |
| 5 | **Targets tool window: contents** | PASS | See details 5. The BUILD line in the Info tab disappears after a re-sync (Finding 2). |
| 6 | **Targets tool window: actions** | PASS | See details 6. |
| 7 | **Status item only in the Bazel window** | PASS (see Finding 1 for the first-open gap) | See details 7. |
| 8 | **Second non-Bazel project opened and closed while a sync runs** | PASS | See details 8. |
| 9 | **Build with errors → problems in the editor** | PASS | See details 9. |
| 10 | **Partial sync** (`sync-path`, autoSync) | PASS (the sync itself); **FAIL** (the index loses BUILD lines, Finding 2) | See details 10. |
| 11 | **MCP tools of the plugin** | PASS (`build_line` is null after a re-sync, Finding 2) | See details 11. |

### Details

1. **Grant permissions**
   - Installed with only `project.read events storage`: `{"failed":[],"installed":["gleisdreieck.bazel"]}`.
   - `sync` was refused with the notification "Bazel is not allowed to run", body "running Bazel is not allowed:
     grant 'process:bazel' or 'process:bazelisk' (Settings › Plugins)." and the action [Grant access →
     `open-permissions`]. No Bazel process was started.
   - `open-permissions` emits `openSettings {permissions:true}`.
   - After granting everything (`plugin_sync_packages` with all optional capabilities), the host restarted the
     plugin. The next window call adopted the root and the sync ran.

2. **Onboarding / detection**
   - Detection works:
     - `contextChanged workspace=true`.
     - Without grants: the notification "Bazel workspace detected", "Allow running bazel to import targets.",
       with [Grant access] and [Open project view].
     - With grants: `syncOnOpen=ifNeeded` starts a quick sync, then a full sync (§4.1 step 3).
     - After the first successful sync: "Bazel sync finished: 25 targets" with [Apply recommended IDE settings]
       and [Open project view], plus the buildifier formatter tip.
   - Re-open after a plugin restart (meta exists): `bazel info` runs, then the log reads "bazel info unchanged
     since the last complete sync: no sync needed" and the status is "Bazel: synced".
   - **FAIL:** §4.1 step 1 says the window gets the status item "Bazel: not synced". It never arrived.
     - The adopting call was a view render, followed by an `editorFocused` event and the `sync` and
       `open-permissions` commands.
     - Log: `WARN ide_plugin::wit_host: gleisdreieck: status item: invalid: can only ask the user from a command or
       event plugin=gleisdreieck.bazel`.
     - Run 2, check `first-open-status-item-shown`: the only status event was a `bazel-file` removal.

3. **Quick sync**
   - Output: `bazel query --query_file=… --output=streamed_jsonproto --keep_going …`, then exit 3 (QueryPartial)
     with "expected: //.bazelbsp/... does not exist yet", then `quick sync: 25 targets`.
   - This matches the golden `fixtures/ws-multilang/expected/outputBase/effects.jsonl`.
   - The `sync-quick` command later: exit 0, `quick sync: 25 targets`.

4. **Full sync (aspect)**
   - Steps: `info` → options probe → `mod dump_repo_mapping` / `mod graph` / `mod show_repo` → "aspect: 43 of 43
     files written; rule sets: [JAVA, KOTLIN, PYTHON, GO, CC]" → `bazel build --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect --output_groups=intellij-info …`.
   - Results: exit 0 after 36.1 s cold, "sync build: 60 info files (Success)", "target graph: 58 targets, 45
     imported", "language-server files written: .project, .classpath, pyrightconfig.json". All of this equals the
     golden.
   - Status sequence: running → reading bazel info → querying targets → checking options → resolving repositories →
     syncing 1/1 → saving sync result (1), (2) → "Bazel: synced". The tooltip names the info source (output base).
   - `sync-build` used `--output_groups=intellij-info,intellij-build` and compiled 88 actions.

5. **Targets tool window: contents**
   - Collapsed: packages `cpp go java kotlin python`. Status line "25 targets · synced just now · filter: all".
     Toolbar: Sync, Build and Sync, Filter, Collapse All (disabled until something is expanded), Open Project View.
   - Expanded `p:java` and `p:python`: targets with kind detail and icons (test / run / build). Sub-packages
     `python/generated`, `python/main` and folder `python/libs`.
   - Filter cycles "runnable" (16), "testable" (10), "all" (25).
   - Details of `tt://java:test`: tabs Info / BUILD / Query / Deps. Info lists "Test class:
     com.example.multilang.LibTest", "BUILD file: java/BUILD:20" after the first sync. BUILD shows the rule text.
     The Deps tab (`plugin_service_log`) streamed the `deps(//java:test)` lines and exited 0.
   - Package details: "4 targets (2 tests, 1 binaries)".
   - The busy state reads "Not synced · Bazel busy" while the onboarding sync runs (by design, §4.1).

6. **Targets tool window: actions**
   - Activate `tl://java:library`: `openLocation java/BUILD line 12` (`java_library(`).
   - `copy-label tt://java:test`: `copyToClipboard "//java:test"`.
   - `jump-to-build tb://python:binary`: `openLocation python/BUILD`.
   - Toolbar `open-pv`: `openLocation .bazelproject`. Toolbar `sync`: a full sync to "Bazel: synced".
   - `build-target //broken:java`: see item 9.
   - `save-run-config tt://java:test`: `upsertRunConfiguration` then `openEditConfigurations`, both window
     requests. When answered, it returns `bz-test-java-test` with the info notification "Saved run configuration
     "test //java:test"".
   - `sync-cancel` during the quick query: "killed (cancelled) after 17 ms", status "Bazel: cancelled". The tooltip
     says the server may still finish the command.

7. **Status item only in the Bazel window**
   - Every `windowStatusItemChanged id=bazel` event was for window `main`: about 120 events across both runs.
   - Window `second` (non-Bazel) received none. It only received a removal of `bazel-file` (`item: null`) when its
     project closed.
   - The status menu while busy has Sync / Build and Sync / Refresh target list / Cancel / Show log / Open project
     view / Settings.

8. **Second non-Bazel project during a sync**
   - Run 1: `sync-build` was started in `main`, and the run waited for "Bazel: syncing". At 22:38:13 a trusted
     `/tmp/gd-rt-m2-sync/other` was opened in window `second`, with `main.py` opened (python gutter provider
     called).
   - `sync` in `second` was refused: "…/other is not a Bazel workspace (no MODULE.bazel, WORKSPACE, BUILD or
     .bazelproject at its root)".
   - `close_project` in `second` ran at 22:38:16, while the aspect build was at 37/88.
   - The sync went on to 88/88 and to "Bazel: synced" with "sync build: 60 info files (Success)". Run 2 confirms
     this (`sync-survives-second-project`).

9. **Build with errors → problems in the editor**
   - `build-target` of `//broken:{java,kotlin,cpp,go}` (manual targets).
   - Diagnostics with `source plugin:gleisdreieck.bazel`, matching the golden `expected/build/diagnostics.txt`:
     - `Broken.java`: L5 "incompatible types: int cannot be converted to String", L6 "cannot find symbol".
     - `Broken.kt`: L4 and L5.
     - `broken.cpp`: L1 warning `#warning`, L5 error.
     - `broken.go`: L4 and L5.
     - `broken/BUILD`: L8, L14, L20, L27.
   - Status "Bazel: build failed", tooltip "Build //broken:java failed after 545 ms: 3 errors", view badge "!".
     The notification "Build failed: 3 errors" with [Show log].
   - Each build replaces the previous build's set (the Java problems clear when the Kotlin build runs).
   - Identical notification titles within 60 s are rate-limited (DESIGN §4.10, `engine.rs:52`). The Kotlin and Go
     builds ("Build failed: 3 errors" again) showed no notification of their own, only the status item and the
     problems.

10. **Partial sync** (`sync-path`, autoSync)
    - `sync-path {"path":".../python"}`: `targets-<h>.txt` = `//python/...`, aspect build "14 info files", merged
      with the previous snapshot ("loading previous sync 1/2, 2/2"), "target graph: 58 targets", "Bazel: synced".
    - `sync-path p:go`: `//go/...`, 6 info files.
    - autoSync=notify (the default): a BUILD edit gives "Bazel: out of date" with tooltip "Bazel files changed since
      the last sync" and view badge "!".
    - autoSync=partial: a `python/BUILD` edit ran "Partial sync //python:all" by itself.
    - autoSync=off: no reaction.
    - **FAIL:** see Finding 2.

11. **MCP tools of the plugin** (`scripts/runtime/mcp.sh`)
    - All four tools are listed.
    - `bazel_targets {"kind":"test"}` returns the 10 tests. `{"package":"//python"}` and `{"query":"lib"}` work.
      The query also matches externals such as `@@rules_cc+//:empty_lib`.
    - `bazel_target_info //java:test` returns kind, test_class, srcs, deps and the BUILD path. Unknown labels give
      "not found: … is not in the last sync".
    - `bazel_owners` works with a relative or an absolute path: direct `//java:library`, plus 3 executables.
    - `bazel_query` returns `rdeps(//..., //java:library)` with `label_kind` or `label`. A syntax error gives "bazel
      query failed (exit Some(2)): … premature end of input".

## Findings (our code)

### Finding 1: the `bazel` status item is dropped when a non-interactive call adopts the root

**Seen:**
- The first call from a window is often a view render or a provider call (document open). Adoption runs there,
  and `Engine::open_project` returns the `Status` effect "Bazel: not synced".
- `effects::apply` (`plugin/src/effects.rs:78-83`) sees a bound call and calls `show_status`.
- `set_window_status_item_menu` is refused by the host, which allows it only from commands and events (`require_window`
  → `require_interactive`, `_ref/openidea/crates/ide-plugin/src/wit_host.rs:609-623`).
- `effects::show_status` (`plugin/src/effects.rs:112-116`) only logs the error. The text is not stashed in
  `ProjectUi.status`, so `adopt_invoking` (`plugin/src/events.rs:319-321`) has nothing to show on the next
  interactive call.

**Effect:**
- The item appears only once a job emits a new status from a tick or command.
- Without a Bazel grant, or with `syncOnOpen=never`, that never happens. The user then never sees the item, nor its
  menu entry "Grant permissions".
- Each plugin restart repeats this for the first window call.

**Fix:** when the host refuses the item, keep `(text, tooltip)` in `p.roots[root].status` (in `effects::show_status`,
or in the `Effect::Status` arm), so the next command or event of that window shows it. Keep it again if that attempt
fails too.

### Finding 2: every sync after the first drops `build_line` from the target index

**Seen:**
- `gd_index::merge_one` (`crates/gd-index/src/lib.rs:563-600`) merges two `IndexSource::Aspect` entries with
  `_ => new`. That keeps the newer aspect entry as it is, and aspect entries have no BUILD line.
- After the first sync every entry is `Aspect`. Partial syncs, and full syncs at S9 (`s9_merge_index`,
  `crates/gd-engine/src/sync/job.rs:1759-1761`), therefore merge Aspect over Aspect.
- Result: `build_line` becomes null for **all** targets, also those outside the partial scope.

**Measured** with `index-<h>.json` and MCP `bazel_target_info //java:test`: line 20 after `sync-quick`, `null` after
`sync-path p:go`, still `null` after a following full sync (its S4 quick sync was skipped, "quick sync ran … ago").
Only a later quick sync restores the lines.

**Effect:**
- The MCP `bazel_target_info` `build_line` and `build_location.line` are null.
- The targets view Info tab loses ":<line>".
- Build failure notes lose the known rule position (`known_call` in `crates/gd-engine/src/build.rs:383`); the
  fallback searches the BUILD text.
- Gutters and jump-to-build still work, because they fall back to parsing the BUILD file.

**Fix:** in the `(Aspect, Aspect)` case, fill the fields only the query provides from the old entry: at least
`build_line` (when `build_file` is unchanged), and `build_file` too.

## Observations (not defects of our code)

- **Host and harness**
  - Window requests (`windowRequest`: `upsertRunConfiguration`, `openEditConfigurations`) block the plugin until
    the window answers. Left unanswered, the plugin "timed out after 5s" and was restarted ("crashed (1),
    restarting in 1s"). A real window answers. The harness now has `tests/m2-sync/auto-answer.mjs`, and
    `m2-sync.mjs` answers in process.
  - Plugin settings changes reach the plugin only through the window's `plugin_post_events {settingsChanged}`; the
    host's `settings_set` alone does not deliver them. Until a bound tick re-reads the settings, the root keeps the
    old values. With the event posted, autoSync=off/partial took effect at once.
  - `settings_set` with the key `plugins.gleisdreieck.bazel.autoSync` writes a nested TOML table
    (`plugins.gleisdreieck.bazel`), not the plugin id. Use the key `plugins` with a JSON object.
  - Re-syncing a package with fewer grants does not revoke grants (`grants.json` keeps the union), and
    `plugin_set_capability` is not available remotely. A degraded-grant test needs a fresh home.
  - Plugin UI cannot be rendered in this nightly's web mode, so there are no screenshots (see above).
- **Plugin behaviour worth a look (outside this scope)**
  - The `save-run-config` draft built right after a plugin restart lacks the
    `--remote_download_regex=.*/test\.log|xml|lcov` flags. The draft before the restart, and the exported
    configurations, have them. The effective options probe had not run yet in the new instance (run/launch area).
  - A targets view render from a non-Bazel window answers "Not synced: run Bazel: Sync Project.". The view's `when`
    clause hides it in a real window.
  - The `.bazelproject` warning "Section 'python_code_generator_rule_names' is not supported" matches hirschgarten,
    which ignores that section (hirschgarten-sync.md §170).
