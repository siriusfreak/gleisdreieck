# Runtime check: M2 run/test (DESIGN §6.6 item 3, run/test part) on the real OpenIDEA nightly

- **Date**: 2026-12-06. **IDE**: `openidea-server 0.1.58-nightly.20261205 (protocol 4)`, host mode (`--stdio`, the code-plugin
  host a desktop window uses; docs/runtime-harness.md). **Plugin**: `plugin/` at this tree (`plugin/dist/plugin.wasm`
  of 22:23, newer than every source file, so not rebuilt), grants `all`.
- **Workspace**: copy of `fixtures/ws-multilang` at `/private/tmp/gd-rt-m2-run/ws` (plus a `.e2e.bazelrc` with
  `common --repository_cache=/private/tmp/gd-e2e-bazel/cache/repos/v1`, so the BCR, Maven, PyPI and toolchain downloads came from the
  recording cache). Bazel 8.2.0, own output base `/private/var/tmp/_bazel_sirius/c0170312…`. Port 9103, home
  `/tmp/gd-rt-m2-run/home`. Server and Bazel are stopped (`scripts/runtime/stop.sh`).
- **Sync first**: "Bazel: Sync Project" → notification "Bazel sync finished: 25 targets", status "Bazel: synced"
  (`evidence/sync-events.json`).

## How the window's Run feature was emulated

`host-daemon.mjs` does not handle a plugin's `start_run`. The host turns that call into a plugin event
`windowRequest {kind:"run", operation, config, debug}` (`OI-nightly/crates/ide-host/src/plugins/api.rs:2097-2163`), and only
a window acts on it. So `tools/runtime-e2e/tests/m2-run/window-daemon.mjs` was added. It keeps the same JSON API and plays
the desktop's Run feature as the nightly frontend does:

- `run.pluginStart` → `run_start(config, onOutput)`, from `src/features/run/index.ts:1070-1103`.
- For test configurations with `params.framework == "plugin"`, the console lines are sent to
  `plugin_parse_test_results(config.id, chunk)` in sequential batches of at most 16 000 characters. This follows
  `src/features/run/store.ts:827-836` and `testing/plugin.ts:82-…`. The test tree is then built from the plugin's events
  with display-name paths, as `PluginTestEvents.map` does.
- Debug follows `debugPluginJava` (`src/features/run/javaDebug.ts:221-268`). The first "Listening for transport dt_socket
  at address: N" sets the attach port, once per run.
- `plugin_finish_operation` and `plugin_answer_command` are called as the desktop calls them.

Scripts are in `tools/runtime-e2e/tests/m2-run/`:

| script | role |
|---|---|
| `window-start.sh`, `window-daemon.mjs`, `client.mjs` | harness |
| `gutters.sh` | gutter actions |
| `gutter-run.mjs` | gutter click, then quick pick, then run and tree |
| `gutter-pick.mjs` | the Save and Debug… entries of the pick |
| `listed-run.mjs` | run a listed configuration |
| `rerun-failed.mjs` | `rerunFailedConfig` |
| `rerun-session.mjs` | the Rerun button |
| `debug.mjs` | `run.prepare` in debug mode, then the run, then a `jdb` attach and a breakpoint |
| `run-anything.mjs` | Run Anything |
| `console-links.mjs` | console links |
| `render-evidence.mjs` | renders the PNGs |

**Screenshots**: this nightly's web mode runs no plugin (docs/runtime-harness.md), so no plugin UI can be photographed.
The PNGs in `target/runtime-shots/m2-run/m2-run-0*.png` are renderings of the host-mode data that the window received
(run configuration list, gutter actions, test trees, jdb transcript, console link clicks). Each one is labelled as a
rendering. The raw evidence is in `target/runtime-shots/m2-run/evidence/` (one JSON per check, plus events and server logs).

## Verdicts

| # | item | verdict |
|---|---|---|
| 1 | Run configurations listed | **PASS** |
| 2 | Gutter ▶ in BUILD files | **PASS** |
| 3 | Gutter ▶ in Java / Python test sources | **PASS** |
| 4 | Test run with test tree | **PASS** with one **FAIL** case: the first Java run after an IDE restart (F1) |
| 5 | Rerun failed (and the Rerun button) | **FAIL** (F2). The `select_tests` argv is correct. |
| 6 | JVM debug with a custom port, attach and breakpoint | **PASS** (attach made with `jdb`; the IDE's java-debug attach is NOT-TESTABLE headless) |
| 7 | Run Anything "bazel …" (timer path) | **PASS** |
| 8 | Console links to source | **PASS** for main-repo labels of synced targets. **FAIL** for unsynced targets (F3) and external labels (F4). |
| – | Build errors from runs in the editor (seen on the way) | **PASS** |

### 1. Run configurations listed: PASS

`run_configs` (what the window lists) returns 19 plugin configurations (`evidence/run_configs.json`):

- the three ad-hoc ones: `plugin:gleisdreieck.bazel:bz-adhoc-test|run|build` ("Bazel test/run/build (plugin)");
- 10 `bz-t-<hex16>` configurations "test //…" (`isTest`, `params.framework = "plugin"`) for cpp, go, java, kotlin and python;
- 6 `bz-r-<hex16>` configurations "run //…".

Each per-target configuration has its own `--build_event_json_file=…/bep-run-<hex16>.json`. Test configurations carry
`--test_output=all --curses=no --color=yes` and the three `--remote_download_regex` flags (Bazel 8). Go configurations add
`--test_env=GO_TEST_WRAP_TESTV=1`. MCP `get_run_configurations` shows the same list (`evidence/mcp_run_configs.json`).

Choosing a listed configuration twice (Run, then Rerun of the same listed configuration without the plugin's launch
parameter) gives a correct, fresh tree each time (`listed-run.mjs`, `evidence/listed-py-{1,2}.json`). The host sends
`run-started` for these runs, so the plugin resets its parser.

### 2. Gutter ▶ in BUILD files: PASS

`plugin_language_visuals` (`evidence/gutters.txt`) gives:

- `java/BUILD`: "Run //java:binary" (L6, `run`), "Build //java:library" (L13, `icons/build.svg`), "Test //java:test"
  (L20) and "Test //java:failing_test" (L32);
- `python/BUILD`: 5 actions;
- `go/`, `kotlin/` and `cpp/BUILD`: their tests.

Clicking "Test //java:failing_test" runs the `gutter` command. It opens the quick pick "//java:failing_test" with the
items `test`, `build`, `save`, `copy`, `reveal` and `debug`. Answering `test` makes the plugin call `start_run` on the
listed `bz-t-40914165579b1b42` (not the ad-hoc configuration), as §4.4.3 step 2 requires. The pick's other entries:

- **Debug…**: it sends `openEditConfigurations {configId: "plugin:gleisdreieck.bazel:bz-t-40914165579b1b42"}` and the
  notification "Press Debug to start the session …".
- **Save as run configuration**: it sends `upsertRunConfiguration` with a `bazel` draft (`mode`, `targets`,
  `debugPort 5005` …), then `openEditConfigurations` of the saved id, and shows the notification "Saved Bazel
  configurations show console output only…" (`gutter-pick.mjs`).

### 3. Gutter ▶ in Java / Python test sources: PASS

| file | gutter actions | filter |
|---|---|---|
| `LibTest.java` | class L8 and each `@Test` method | `--test_filter=com.example.multilang.LibTest[.method$]` |
| `FailingTest.java` | class and each `@Test` method | the same form |
| `Bin.java` | `main` L9: "Bazel: run main (//java:binary)" | none |
| `python/test.py` | `LibTest` and its methods | `--test_arg=LibTest[.test_x]` |
| `python/failing_test.py` | `FailingTest` and its methods | the same form |
| `pytest_test.py` | each function | `--test_arg=python/pytest_test.py::test_x` |
| `bin.py` | `main` | none |

Go, Kotlin (backtick names) and C++ (TEST/TEST_F/TEST_P/TYPED_TEST) sources get their actions too. Runs started from
these gutters:

- LibTest class → `//java:test` with the filter → tree `LibTest › joinsParts ✓, addsNumbers ✓`.
- `FailingTest.fails` → only `fails` runs.
- Python `FailingTest` → `test_fails ✗, test_passes ✓`.
- Python `FailingTest.test_fails` → only that case.
- Kotlin `greets by name` → only that case (a filter with spaces works).

Notes, not defects:

- `LibTest.Nested` / `nestedCase` get gutter actions. The fixture says the outer class's JUnit4 runner never runs them,
  so they match no test.
- The pytest method gutter adds `--test_arg=python/pytest_test.py::test_fails`, but the fixture's `__main__` calls
  `pytest.main([__file__, …])` without `sys.argv`, so all five cases ran (`evidence/gutter-pytest-method.json`). That is
  a property of the fixture's test script.
- For unittest targets `PYTEST_ADDOPTS` is set as well. It has no effect there.

### 4. Test run with test tree: PASS, with FAIL case F1

Trees built from the plugin's `plugin_parse_test_results` events (renderings in `m2-run-03`/`04`):

```
▸ //java:failing_test  [failed] @java/BUILD:32 — FAILED in 0.2s
  ▸ com.example.multilang.FailingTest @FailingTest.java:7
    • fails  [failed] @FailingTest.java:15 — deliberate failure expected:<5> but was:<4>   (expected 5 / actual 4)
    • passes [passed] @FailingTest.java:9
▸ //python:pytest_test [failed] @python/BUILD:34
  ▸ python/pytest_test.py
    • test_add ✓ • test_add_param[1-1-2] ✓ • test_add_param[2-2-4] ✓ • test_fails ✗ • test_skipped (skipped)
▸ //go:failing_test [failed] @go/BUILD:26
  ▸ TestFailing [failed] @failing_test.go:5   • small ✓  • big_one ✗ @failing_test.go:7
  • TestPassing ✓ @failing_test.go:14
▸ //kotlin:test [passed]  ▸ com.example.kotlin.LibTest  • greets by name ✓
```

Locations point into the project (BUILD line, source lines), with no parse errors and no `null` answers. The JUnit
expected/actual values are filled in. The host closes the run's operation itself on exit (`execution.rs:1229-1236`), so
the window's own `plugin_finish_operation` answers `false` (a duplicate report), which is expected.

**FAIL (F1): the first Java test run after an IDE restart has an incomplete tree.** Steps: restart the server (the same
home, synced workspace, `run_configs` listed), click "Test //java:failing_test", answer `test`. The tree is
`//java:failing_test › FailingTest › fails ✗` and the passing case **`passes` is missing**
(`evidence/restart2-java-failing.json`, rendering `m2-run-03`). With `bazel info` already loaded in the session (any
second run), the same click gives the full tree (`evidence/gutter-java-failing-2.json`). The Bazel JUnit runner prints
only dots for passing cases, so they come from test.xml alone (§4.4.4), and the plugin found no test.xml on that first
run. Root cause in the findings (F1).

Seen on the way (expected by the design, not a defect): right after a restart, before the window has listed the run
configurations (`run_configs`), a gutter test falls back to a plugin job. The output goes to "Bazel Build" with the
notification "bazel test //java:failing_test --test_output=all: tests failed" and there is no tree (§4.4.3 step 4,
`NotFound`). A desktop window lists the configurations at startup.

### 5. Rerun failed: FAIL (F2)

`plugin_select_tests` returns the right argv:

| language | failed paths sent | argv added |
|---|---|---|
| Java | `[["//java:failing_test","com.example.multilang.FailingTest","fails"]]` | `--test_filter=com.example.multilang.FailingTest.fails$` |
| Python | `FailingTest › test_fails` | `--test_arg=FailingTest.test_fails` |
| Go | `TestFailing › big_one` | `--test_filter=^TestFailing$/^big_one$` |

Each rerun ran only those cases.

The tree of the rerun is broken when the rerun is started the way the desktop starts it. `rerunFailedConfig`
(`src/features/run/testing/rerun.ts:252-262`) and the Run tool window's **Rerun** button reuse the session's config, which
still carries `params["plugin.operation"]` from the plugin's `start_run`. For such a config the host emits neither
`run-started` nor `run-exited` to the plugin: the operation path finds the finished operation gone, and the user-run path
is skipped because `plugin.operation` is set (`OI-nightly/crates/ide-host/src/ops/run.rs:340-381`). The plugin keeps
feeding the previous run's parser, so every event refers to ids this run never started:

```
?? orphan {"id":"T://java:failing_test","text":"attempt 3","type":"output"}
?? orphan {"id":"C://java:failing_test:com.example.multilang.FailingTest:fails", "type":"failed", …}
```

`PluginTestEvents.map` throws "Unknown test id" on these, and the frontend drops the plugin parser for that run. Results:

- Rerun Failed of Java: `evidence/rerun-java-keep.json`.
- Rerun Failed of Python: `evidence/rerun-py-keep.json`.
- Rerun button of Python: `evidence/rerun-session-py.json`.
- The same reruns without the stale parameter (as a user-started listed configuration) give correct trees
  (`evidence/rerun-java-strip.json`, `rerun-go-strip.json`).

Rendering: `m2-run-05-rerun-failed.png`.

### 6. JVM debug, custom port: PASS (attach with jdb; IDE java-debug attach NOT-TESTABLE)

The desktop's flow is `run.debugConfig` → the type's `prepareLaunch` (the plugin command `run.prepare` with the
snapshot `mode: "debug"`) → patch → `debugPluginJava` → run → attach at the banner. `debug.mjs` follows it:

- **Saved Bazel configuration, `debugPort = 5123`** (`kind plugin:gleisdreieck.bazel:bazel`, `//java:failing_test`):
  - `run.prepare` → `{"args":["test","//java:failing_test","--curses=no","--color=yes",…,"--test_arg=--wrapper_script_flag=--debug=5123","--test_output=streamed","--test_strategy=exclusive","--test_timeout=9999","--nocache_test_results","--test_sharding_strategy=disabled"],"isTest":true,"javaDebug":{"port":5123,"timeoutMs":60000}}`.
  - Bazel printed `Listening for transport dt_socket at address: 5123`.
  - `jdb -attach 127.0.0.1:5123` with `stop at com.example.multilang.FailingTest:16` gave
    **`Breakpoint hit: "thread=main", com.example.multilang.FailingTest.fails(), line=16`**, with the stack through
    JUnit. After `cont` the test finished (exit 3).
  - Evidence: `evidence/debug-saved-5123.json`, `m2-run-06-jvm-debug.png`.
- **Listed `bz-t` for //java:test** (port from the `javaDebugPort` setting, 5005): the banner showed port 5005, the
  breakpoint at `LibTest:11` was hit, and the tree was built from the summary and test.xml (`addsNumbers ✓, joinsParts ✓`).
- **`bz-r` for //java:binary**: `… -- --wrapper_script_flag=--debug=5005`, the banner appeared, and the breakpoint at
  `Bin:10` was hit.
- **Python target**: `run.prepare` refuses with "Debugging Python Bazel targets is not supported yet" (B13).
- **Re-attach on the second banner** (the WP14 question in §4.4.5): `debugPluginJava` attaches only once per run
  (`if (attachedPort !== null) return;`, `javaDebug.ts:235-236`). No second banner was printed in these runs.

NOT-TESTABLE headless: the IDE's own java-debug adapter attach (`debug.attach`) needs the desktop UI, so `jdb` stood in.
JDWP on the requested port was verified.

### 7. Run Anything "bazel …": PASS

`plugin_run_anything_suggest` (prefix `bazel`):

| typed | suggestions |
|---|---|
| `bazel` | build, test, run, query, sync, coverage |
| `bazel te` | `bazel test` |
| `bazel test ` | 10 test labels |
| `bazel test //py` | 3 |
| `bazel test //python:f` | `//python:failing_test` |
| `bazel query //ja` | 4 |

`plugin_run_anything_run` returns `true` at once. The timer `gd.ra` then calls `start_run` in an interactive event, which
is the U-2 timer path:

- `bazel test //python:test` → `bz-adhoc-test` with the user's argv as typed, plus `--build_event_json_file=…/bep-run-adhoc-0.json`.
  It exits 0 with the tree `//python:test ✓`. There are no per-case nodes because the user's argv has no
  `--test_output`.
- `bazel run //java:binary` → `bz-adhoc-run`, which prints `sum=5 args=`.
- `bazel query kind(test, //java/...)` → output channel "Bazel" (`//java:failing_test`, `//java:test`).
- `bazel build //broken:java //broken:cpp --keep_going` → `bz-adhoc-build`, exit 1. It gives the build problems below.

### 8. Console links: PASS for synced main-repo labels; FAIL F3 and F4

`plugin_console_links` lists 2 accepted rules (`open-label`): `@[@A-Za-z0-9_.~+-]*//…:…` and `//…:…`. The links were
applied, as `evidence/console-links.json` shows, to the real console lines of every run. The matching works like
`src/ui/consoleRules.ts`, and each click works like `ConsoleView.tsx:80-87`: plugin command
`{"text","line","argument":null}`.

| text clicked | console line | result |
|---|---|---|
| `//java:failing_test` | `Analyzing: target //java:failing_test …` | `openLocation java/BUILD:32` ✓ |
| `//python:failing_test`, `//java:test`, `//python:test`, `//java:binary` | (various) | their BUILD lines ✓ |
| `//broken:java` | `ERROR: …/broken/BUILD:8:13: Building broken/libjava.jar … failed` | `openLocation /private/tmp/gd-rt-m2-run/ws/broken/java` line 1: **a directory** (F3) |
| `//broken:cpp` | (same kind of line) | `…/broken/cpp`: **a directory** (F3) |
| `@maven//:org_hamcrest_hamcrest_core` | `[20 / 40] Stamping the manifest of @maven//:…` | **error** "only labels of the main repository (//package:target) open" (F4) |

The IDE's own links handle source paths in Bazel output: absolute `ERROR: /…/BUILD:8:13`, `(see …/test.log)`, and
workspace-relative `broken/java/Broken.java:5:`. They are not plugin rules and were not exercised headless.

### Build errors in the editor (seen while testing Run Anything): PASS

`bazel build //broken:java //broken:cpp` → `diagnostics` events from the plugin (source `bazel`):

- `broken/java/Broken.java` L5 "incompatible types: int cannot be converted to String" and L6 "cannot find symbol";
- `broken/cpp/broken.cpp` L1 warning `#warning` and L5 "use of undeclared identifier 'undefined_symbol'".

They arrive once from the streamed output and once more from BEP with `code: "//broken:java"`/`"//broken:cpp"`
(`evidence/events-session2.json` events 268-272).

## Findings (defects in our code)

### F1 (major): the first test run after an IDE restart misses the test.xml-only cases (all passing Java/JUnit cases)

**Root cause**, in three parts:

1. **`bazel info` is not loaded on restart.** `gd-engine` sets `ProjectState.info` only in a sync or build job
   (`crates/gd-engine/src/sync/job.rs:585`, `crates/gd-engine/src/build.rs:485`). The committed snapshot header
   (`snap-<h>-0.json`, read by `model_write.rs:257-266 committed()`) holds the last `bazel info`, but `preload` and
   `open_project` do not restore it.
2. **So the test.xml fallback is skipped.** `plugin/src/run/tests.rs:173` takes `testlogs` from `state.info` only, and
   finds none. `Lookup::test_xml` (`tests.rs:319-334`) therefore skips the `<bazel-testlogs>/<pkg>/<name>/test.xml`
   fallback.
3. **The BEP route loses the race.** The BEP map is filled only by the root tick every 2 s
   (`launch.rs:28 BEP_READ_INTERVAL_MS`, `poll_live` `launch.rs:505-518`). The summary line arrives within a fraction of
   a second of BEP's `TestResult`. Nothing merges the XML after `run-exited` reads the BEP for the last time
   (`launch.rs:461`, `read_bep(…, true)` in `run_exited`).

The plugin starts its own `bazel info` only after the user's run begins, and that call then waits for it ("Another
command … is running").

### F2 (major): Rerun Failed Tests and Rerun of a plugin-launched run produce an invalid test tree

**Root cause**: `plugin/src/run/tests.rs:154` resets the per-config parser only on `run-started`, or when
`starts_invocation(chunk)` holds (`tests.rs:209-215`: "INFO: Invocation ID:" / "Starting local Bazel server"). Bazel
8.2 with a warm server prints neither line; none of the 20+ runs here contained them. The host does not send
`run-started` for configurations that keep the launch's `plugin.operation` param, and the desktop's Rerun / Rerun Failed
do keep it. The plugin therefore continues the finished parser ("attempt 2/3") and emits events for ids not started in
the new run, which the frontend rejects.

The host side (stale `plugin.operation` suppresses both run events) belongs in an upstream note. The plugin must be
robust either way.

### F3 (minor): a console/label link to an unsynced target whose name equals a subdirectory opens the directory

**Root cause**: `plugin/src/ui/commands.rs:157-166` ("source-file label") accepts any existing path
(`project.exists(rel)`), including directories. This happens before the `definition()` fallback (`:168`), which would
find `java_library(name = "java")` at `broken/BUILD:8`. It hits every target outside the project view or not yet synced
(`//broken:java`, `//broken:cpp` here). Monorepos often have such names (`//foo:bar` next to `foo/bar/`).

### F4 (minor): the repo-qualified console link rule creates links that always fail

**Root cause**: `plugin/src/events.rs:90` (`LABEL_LINK_PATTERN`, registered at `:144`) links `@repo//pkg:t`. The
handler `plugin/src/ui/commands.rs:147-150` refuses every label that `norm_label` does not map to `//…`. Bazel progress
lines are full of `@maven//:…`, `@rules_java+…` labels, so every click on them gives "only labels of the main
repository (//package:target) open".

## Host limitations / notes (not our defects)

- The web mode of this nightly runs no plugin, so no plugin UI was rendered. The PNGs are data renderings.
- In host mode a window must play the Run feature (`windowRequest run`). `window-daemon.mjs` does that, following the
  nightly frontend.
- The desktop's Rerun / Rerun Failed reuse `plugin.operation` from the original launch, and the host then sends no
  `run-started`/`run-exited` for the rerun (`ops/run.rs:340-381`). Worth an upstream issue: strip the param for reruns,
  or treat a finished operation as a user run.
- `plugin_finish_operation` from the window answers `false` because the host has already finished the operation on
  `RunExited`. Harmless.
- The IDE's java-debug attach was not exercised: there is no desktop UI, so `jdb` attached to the same port instead.
  `debugPluginJava` attaches once per run (source-verified).
- Saved `bazel` configurations have no `--build_event_json_file` and get no tree (H16, by design).
