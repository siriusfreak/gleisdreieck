# Runtime verification: M3 (project model) and the Appendix B runtime items

Date: 2026-12-06. Tester: runtime tester "m3-model". Runtime: OpenIDEA **v0.1.58-nightly.20261205**
(`openidea-server`, plugin API 1.21), driven by the harness in `docs/runtime-harness.md`. Plugin: `plugin/` at the
current tree (`plugin/dist/plugin.wasm` of 22:23, newer than every `*.rs`; package digest
`bdc618412c2649f85dc0d705f1fd0661bc4a0a2fc671fd2b67c6d6324c4177dc`). Bazel 8.2.0 via bazelisk.

Scope: DESIGN.md §6.6 item 4 (M3: settings patch + reopen, `.classpath` picked up by jdtls with Go to Definition into
guava sources), `pyrightconfig.json` picked up by basedpyright, `.gitignore` handling, and a verdict for every
Appendix B item marked "runtime".

## Result in one table

| Item | Verdict | One-line evidence |
|---|---|---|
| M3 settings patch (`apply-ide-settings`) + reopen | **PASS** | confirm prompt shows the exact diff; after reopen `settings_get` has all 5 tables; `project_roots` lists the excluded dirs |
| M3 `.project`/`.classpath` picked up by jdtls | **PASS, with 4 defects** | jdtls imports project `ws` from our files; Go to Definition on `Joiner` opens `Joiner.java` from `guava-32.0.1-jre-sources.jar` (not decompiled), but only after Build and Sync (F1, F2, F3, F4, F6) |
| M3 `pyrightconfig.json` picked up by basedpyright | **PASS** | all 8 import probes resolve (`python/libs`, pip `site-packages`, generated code in `bazel-bin`); negative control without the file: 4 × "Import … could not be resolved" |
| M3 `.gitignore` handling (`gitignore-add`) | **PASS as specified, but harmful** | appends the 4 missing entries under `# gleisdreieck (Bazel)`, idempotent; however ignoring `.classpath`/`pyrightconfig.json` stops the IDE from seeing their later rewrites (F5). The onboarding offer is missing on this fixture (F7) |
| U-2 Run Anything `start_run` from the `gd.ra` timer | **PASS** | `plugin_run_anything_run("bazel test //java:test")` → `windowRequest {kind:"run", args:["test","//java:test",…bep-run-adhoc-0.json]}` to window `main` |
| U-3 brackets / indent on Enter without `ui-mode` | **FAIL (host limitation; fallback H3)** | `foo(` → `foo()`, Enter inside → `foo(\n    x\n)`; but `def f():` + Enter → `def f():\ny` (no indent) |
| U-4 indexer rename + plugin `rename` provider | **PASS** | 3 Starlark renames (same file, rule from `.bzl`, rule from BUILD call site): 0 duplicate or overlapping edits |
| U-5 Restricted Mode and process calls | **NOT-TESTABLE** (remote host) | the stdio host refuses every plugin command in Restricted Mode before the plugin runs ("Project is in Restricted Mode. Trust the project to enable execution."), so `start` → `Denied` is unreachable |
| U-7 optional `fs.read:` grant for an absent path | **PASS** | `fs.read:~/.cache/bazel` granted although `~/.cache/bazel` does not exist on this Mac; install `{"failed":[]}` |
| U-8 JDWP attach once per run | **NOT-TESTABLE** | needs the window's run service + a debugger client; the harness has neither |
| U-9 built-in run gutters coexist with ours | **NOT-TESTABLE** | web mode renders no plugin gutters; in host mode our gutter list is complete (BUILD, Java, Python) and jdtls sends no code lenses |
| U-11 `[languages.pluginFormatters]` honoured from the project file | **PASS** | with the patch, Format Document on BUILD.bazel returns buildifier edits (sorted `srcs`); with the key removed: "no running language server supports formatting" |
| U-12 jdtls tolerates `.classpath` libs whose jars do not exist yet | **PASS (tolerates) / the jars really are missing** | after the default Sync all 12 jar libraries are missing: 13 project errors, `import com.google cannot be resolved`; jdtls recovers on its own after Build and Sync (F4) |
| U-13 writing `.classpath` makes the IDE re-list run configurations | **PASS, but FAIL once `.classpath` is gitignored** | creating `.classpath` → `fsChanged` + `projectRootsChanged` (the frontend's run list reloads on it); with our `/.classpath` entry in `.gitignore`: no event at all (F5) |
| U-14 `host::projects()` in client-less calls; window-bound event soon after open | **NOT-TESTABLE / PASS (emulated)** | warm-up has no observable output (no log); a posted `projectTreeExpanded` adopts the root at once |
| U-18 `prepareCommand` empty reply; snapshot args | **NOT-TESTABLE** | needs the window's run service |
| U-24 `project-tree-expanded` delivered right after subscription | **PASS (emulated + source)** | `plugin_event_kinds` contains `project-tree-expanded`; posting it adopts the root; the frontend posts it after every subscription refresh (`_ref/openidea-nightly/src/features/plugins/runtimeUi.tsx:455-464`) |
| U-25 client-less `gd.warm` timer delivered | **NOT-TESTABLE** | no observable signal: `on_warm_timer` logs nothing (`plugin/src/events.rs:362-405`) |

Defects in our code are listed under **Findings** (F1–F8).

## Setup and method

```sh
WS=$(scripts/runtime/copy-fixture.sh ws-multilang /tmp/gd-rt-m3-model/ws)     # /private/tmp/gd-rt-m3-model/ws
echo 'common --repository_cache=/tmp/gd-e2e-bazel/cache/repos' > $WS/user.bazelrc   # reuse the e2e download cache (gitignored)
OPENIDEA_LOG=info,ide_plugin=debug scripts/runtime/host-start.sh $WS 9104 /tmp/gd-rt-m3-model/home all
scripts/runtime/host-call.sh 9104 tools_install '{"name":"jdtls","request":70001,"onEvent":{"$channel":9001}}'        # jdtls 1.63.0-SNAPSHOT
scripts/runtime/host-call.sh 9104 tools_install '{"name":"basedpyright","request":70002,"onEvent":{"$channel":9002}}' # 1.40.2
```

- The stdio host does nothing until the window posts an event. As the window, I posted
  `plugin_post_events {events:[{kind:"projectTreeExpanded", value:[ws]}]}`. That is what the frontend sends after
  every subscription refresh.
- "Reopen" means stopping the host (`GD_KEEP_BAZEL=1 stop.sh`) and starting it again with the same home. There were
  3 host runs (run 1: first open, run 2: after the settings patch, run 3: pyright and `.gitignore` checks) and then
  one web-mode run for screenshots and U-3.
- The test scripts are in `tools/runtime-e2e/tests/m3-model/`:
  - `client.mjs` (daemon client)
  - `python-imports.mjs`, `settings-probe.mjs`, `format-starlark.mjs`
  - `u2-run-anything.mjs`, `u4-rename.mjs`, `u5-restricted.mjs`, `u13-classpath-relist.mjs`
  - `web-m3.mjs`, `web-goto.mjs`
- Evidence: screenshots are `target/runtime-shots/m3-model/m3-0*.png`. The JSON results, `.gitignore` before and
  after, the applied `settings.toml` and the server logs of every run are in
  `target/runtime-shots/m3-model/evidence/`. The run-1 event dump was lost through a shell globbing slip; its
  relevant lines are quoted below from the live session.

## §6.6 item 4: M3

### First open and sync (run 1)

Adoption on `projectTreeExpanded`: `contextChanged workspace=true` → status item → `bazel info` → quick sync → full
sync. About 2 minutes in total, mostly fetches from the shared repository cache. Notifications:

```
info  "Bazel sync finished: 25 targets"  [Apply recommended IDE settings, Open project view]
info  "Format BUILD and .bzl files with buildifier"
DEBUG gleisdreieck: jdtls nudge: not found: no language server `jdtls` is running for this project
```

Files written: `.project`, `.classpath` (`src` `java`, `kotlin`; 12 `lib` entries with `sourcepath`; `con`
`JavaSE-11`; `output` `bazel-ide-out`), and `pyrightconfig.json`. The `extraPaths` are:

- `python/libs`
- `bazel-bin` and two generated `bazel-bin/python/generated/*` roots
- 4 pip `site-packages`

The notification has **no "Add generated files to .gitignore" action** (F7).

### `.classpath` → jdtls, Go to Definition into guava (PASS after Build and Sync)

1. **After the default Sync.** jdtls imports the Eclipse project `ws` from our files. It then reports
   (diagnostics on the root):

   ```
   error Project 'ws' is missing required library: '…/bin/kotlin/binary.abi.jar'      (× 12 libraries)
   error The project cannot be built until build path errors are resolved
   Lib.java: error L3 The import com.google cannot be resolved / error L11 Joiner cannot be resolved
   ```

   `lsp_goto` on `Joiner` returns `[]`. Not one jar library exists after an analysis-only sync, not even the
   `header_*.jar` interface jars (checked with `os.path.exists` on every entry). Only `kotlin-stdlib.jar` (an
   external repository file) exists. See F4.
2. **Build and Sync** (`sync-build`, 11.7 s): `sync build: 60 info files (Success)`, `target graph: 58 targets, 45
   imported`. All jars now exist. jdtls picks them up by itself: the project errors are cleared and Lib.java has
   0 diagnostics. `.classpath` was **not** rewritten: it still names the `header_*` interface jars (F6).
3. **Go to Definition** on `Joiner` (Lib.java 11:14) returns
   `jdt://contents/header_guava-32.0.1-jre.jar/com.google.common.base/Joiner.java?…` with range 68:13-68:19.
   `lsp_virtual_document` gives `decompiled: false`, 512 lines, and the real source: the
   `Copyright (C) 2008 The Guava Authors` header and `public class Joiner {` with its Javadoc. **PASS.**
4. **`java/projectConfigurationUpdate` nudge** (`lsp:jdtls`). After `write-model` with jdtls running, the nudge
   logged no error (it logs only on failure, at debug) and jdtls republished its diagnostics.
5. **jdtls rewrites our `.project`** at its first start and again at every restart: it adds its own
   `org.eclipse.core.resources.regexFilterMatcher` filter (`node_modules|\.git|__CREATED_BY_JAVA_LANGUAGE_SERVER__`).
   From then on every sync reports (run 1 after Build and Sync, and again in run 2 after the reopen):
   ```
   [gleisdreieck] language-server files left unchanged (edited outside the plugin): .project
   warning "Language-server files were not updated" — ".project changed outside the plugin, so the sync left it
            unchanged. "Regenerate" …"  [Regenerate]
   ```
   "Regenerate" (`write-model`) overwrites the file. jdtls adds its filter again at the next restart
   (`.project` 663 → 916 bytes at 22:53:48 in run 2), so the warning comes back. See F2.
6. **Our `.project` resource filter does nothing in jdtls.** During the first import, jdtls refreshes into the
   `bazel-ws` convenience symlink:
   `Refreshing workspace - 80% Refreshing '/ws/bazel-ws/external/rules_go++go_sdk+main___download_0/src/cmd/fix'`.
   The installed jdtls registers only `org.eclipse.core.resources.regexFilterMatcher`; nothing provides
   `org.eclipse.ui.ide.multiFilter` (checked in the `plugin.xml` of `org.eclipse.core.resources_3.25.0` and
   `org.eclipse.jdt.ls.core_1.63.0`). See F3.
7. **jdtls copies BUILD files into its output folder, and the next sync imports them** (F1, blocker). jdtls'
   Java builder copies the non-Java resources of the source roots into the output folder `bazel-ide-out/`:
   `bazel-ide-out/BUILD` (a copy of `java/BUILD`), `Lib.kt`, `Bin.kt`, `Test.kt` and the `.class` files.
   `directories: .` covers `bazel-ide-out`, so the next sync (run 2) finds the package `//bazel-ide-out`. The
   effects:
   - the sync reports `target graph: 62 targets, 49 imported` (58/45 before) and writes `.classpath` with
     `<classpathentry kind="src" path="bazel-ide-out"/>` next to `<classpathentry kind="output" path="bazel-ide-out"/>`.
     jdtls then reports `Source folder 'java' in project 'ws' cannot output to distinct source folder 'bazel-ide-out'`
   - the targets view lists a package `bazel-ide-out`
   - the run configurations gain `test //bazel-ide-out:test`, `test //bazel-ide-out:failing_test` and
     `run //bazel-ide-out:binary`
   - `bazel build //bazel-ide-out/...` fails with
     `missing input file '//bazel-ide-out:com/example/multilang/Lib.java'`, so the user's `bazel build //...` and
     `bazel test //...` break as well

### `pyrightconfig.json` → basedpyright (PASS)

`tools/runtime-e2e/tests/m3-model/python-imports.mjs` runs Go to Definition on each import of `python/main/main.py`:

| import | resolved to |
|---|---|
| `my_lib2.util` / `bbb` | `ws/python/libs/my_lib2/util.py:1` / `:3` (extraPaths `python/libs`) |
| `packaging.version` / `Version` | `…/external/rules_python++pip+pip_312_packaging/site-packages/packaging/version.py:1` / `:161` |
| `urban.cities` / `print_cities` | `…/bin/python/generated/infrastructure/urban/cities.py:1` / `:4` |
| `artificial.plastics` / `print_plastics` | `…/bin/python/generated/materials/artificial/plastics.py:1` / `:4` |

The file has 0 diagnostics. As a negative control I moved the file away: basedpyright reported
`error L1: Import "my_lib2.util" could not be resolved` (and L2–L4) and every goto returned `[]`. After I put the file
back, everything resolved again (`basedpyright] Loading configuration file at …/ws/pyrightconfig.json`). After the
reopen with the patched interpreter (`Python 3.12` from the Bazel toolchain), it resolves too. Web screenshot:
`m3-06-main-py-problems.png` shows "No problems in this file" and basedpyright's `version=` inlay hint from
`packaging`.

Caveat for testers: basedpyright's root is the outermost directory with a marker
(`languages/python.toml`: `pyproject.toml, setup.py, setup.cfg, requirements.txt, Pipfile, pyrightconfig.json`).
If a Python file is opened while `pyrightconfig.json` is absent, the server root becomes `ws/python`
(`python/requirements.txt`) and stays there for the session. It then never reads our file, even after a server
restart.

### Settings patch + reopen (PASS)

`apply-ide-settings` → plugin event `promptRequested {kind:"confirm", title:"Apply recommended IDE settings?"}`. The
message lists the exact additions. Answering with `[]` (OK) writes `.openidea/settings.toml` (`evidence/settings.toml.applied`):

```toml
[projectStructure]
excluded = ["bazel-bin", "bazel-out", "bazel-testlogs", "bazel-ws", ".bazelbsp", "broken"]
[languages.java]
jdk = "…/external/rules_java++toolchains+remotejdk21_macos_aarch64"
[languages.python]
interpreter = "…/external/rules_python++python+python_3_12_aarch64-apple-darwin/bin/python3"
[languages.pluginFormatters]
starlark = "gleisdreieck.bazel"
[languageServers.gopls.settings]
directoryFilters = ["-bazel-bin", "-bazel-out", "-bazel-testlogs", "-bazel-ws", "-broken"]
```

The notification reads "Recommended IDE settings applied — … Reopen the project to apply it". Before the reopen,
`settings_get` has none of these values (as designed: they are read at open). After the reopen, `settings_get` has
every value (`evidence/settings-after.json`):

- `project_roots` lists `.bazelbsp`, `bazel-bin`, `bazel-out`, `bazel-testlogs`, `bazel-ws` and `broken` as excluded
  (the Project tree in `m3-01-project-tree.png` shows them shaded)
- basedpyright logs `Setting pythonPath … python_3_12…/bin/python3`
- the plugin formatter is used (U-11)
- the JDK path exists (`bin/java`)

Note: jdtls does not compile against that JDK. The `.classpath` container pins execution environment `JavaSE-11`;
the IDE registers the patched JDK as runtime `JavaSE-21`, and jdtls picks the installed JDK 17 instead (goto on
`java.util.List` resolves into `/Library/Java/JavaVirtualMachines/jdk-17.0.5.jdk/…`). See F8.

Running `apply-ide-settings` a second time is covered by unit tests; I did not repeat it at runtime.

### `.gitignore` (PASS as specified, see F5 and F7)

`gitignore-add` appended exactly the missing entries:

```
# gleisdreieck (Bazel)
/.project
/.classpath
/bazel-ide-out/
/pyrightconfig.json
```

`/.bazelbsp/` was already present, and the notification says "Added /.project, /.classpath, /bazel-ide-out/,
/pyrightconfig.json." The second run answers ".gitignore is up to date". The workspace copy is not a git repository.
The IDE honours `.gitignore` anyway: `fsChanged` reports `ignoreRules:[ws]` when it changes, and afterwards it drops
the creation and modification events of ignored files. Measured in run 3 with basedpyright rooted at `ws`:

| change to `pyrightconfig.json` | with our `.gitignore` block | without it |
|---|---|---|
| delete, then recreate | removal seen (4 import errors); **recreation never seen**: still 4 errors and 0 gotos after 45 s | `Loading configuration file …`, 0 errors, 8 gotos |
| in-place edit (drop `python/libs`) | **not seen**: 0 errors | seen: `Import "my_lib2.util" could not be resolved` |

The same happens to `.classpath` (U-13 below). See F5.

## Appendix B runtime items: details

- **U-2 (PASS).** `u2-run-anything.mjs`: `plugin_run_anything_run {prefix:"bazel", line:"bazel test //java:test"}` →
  `true`; within 2 s the window receives `plugin windowRequest {kind:"run", operation:"plugin-op-1", config:{id:
  "plugin:gleisdreieck.bazel:bz-adhoc-test", command:"bazel", args:["test","//java:test",
  "--build_event_json_file=…/bep-run-adhoc-0.json"], isTest:true}}` for window `main`. The timer path works, so
  `RA_VIA_TIMER = true` stays.
- **U-3 (FAIL, host limitation).** In the web UI on a new file `u3_probe.bzl` (language `starlark`):
  - `foo(` gives `foo()`, and Enter between the parentheses gives `foo(\n    x\n)`
  - `x = ["` gives `x = [""]`
  - `def f():` + Enter gives `def f():\ny`, with no indent

  `LanguageConfig` (`_ref/openidea-nightly/crates/ide-language/src/lib.rs:40-80`) has no on-enter or indent rules,
  so we cannot fix this; fallback **H3**. Screenshot `m3-07-u3-starlark-typing.png`.
- **U-4 (PASS).** `u4-rename.mjs` (`lsp_rename`, edits only computed):
  - `_test_codegen_files_py_impl`: 2 edits in rules.bzl
  - rule `test_codegen_files_py` from rules.bzl: definition plus BUILD
    `load(…, test_codegen_files_py = "codegen_files_py2")` (`preview:true`)
  - the same rule from its BUILD call site: the load alias plus the call

  0 duplicate or overlapping edits in each case (`evidence/u4.json`).
- **U-5 (NOT-TESTABLE).** `u5-restricted.mjs` without `OPENIDEA_TRUSTED_ROOT`: `plugin_sync_languages`,
  `plugin_sync_packages`, `plugin_post_events`, `lsp_completion` and `plugin_run_command` all fail with
  `{"kind":"unavailable","message":"Project is in Restricted Mode. Trust the project to enable execution."}`. In a
  second run I trusted the project (`project_trust_set`), installed the plugin and let it adopt the root, then
  revoked trust. The next `sync` command was refused by the host in the same way. In remote mode the host stops the
  plugin before it runs, so the plugin's "`Denied` from `start` ⇒ untrusted" path cannot be reached. It needs the
  desktop's local plugin host.
- **U-7 (PASS).** `ls ~/.cache/bazel` → "No such file or directory"; the `all` grants include
  `fs.read:~/.cache/bazel`. Install: `{"failed":[],"installed":["gleisdreieck.bazel"]}` in all 3 runs.
- **U-8, U-18 (NOT-TESTABLE).** The run request reaches the window (`windowRequest kind:"run"`, see U-2). Starting
  it, `prepareCommand` and debugging are the frontend's run service (`runtimeUi.tsx:994ff`), which the harness does
  not emulate.
- **U-9 (NOT-TESTABLE).** Host mode, `plugin_language_visuals`:
  - LibTest.java: 5 gutters (class, 2 methods, nested class and its method)
  - `java/BUILD`: 4 gutters (Run/Build/Test)
  - `python/test.py`: 4 gutters

  `lsp_code_lens` is `[]` for all three. The frontend's own run gutters and the overlap can be checked only in a
  window that renders plugin gutters; web mode on this nightly does not.
- **U-11 (PASS).** `format-starlark.mjs`: Format Document on BUILD.bazel after appending
  `filegroup(name="gd_fmt_probe",srcs=[ "b","a" ])` returns the buildifier edit
  `\n    name = "gd_fmt_probe",\n    srcs = [\n        "a",\n        "b",\n    ],\n`. Control: I set
  `languages.pluginFormatters = {}` with `settings_set`, and the same request failed with "no running language
  server supports formatting". The nightly has no other buildifier integration (`grep -r buildifier` in
  `crates/` and `src/` finds nothing). The probe edit was removed, and `settings.toml` was restored byte for byte.
- **U-12.** See the jdtls section above. jdtls tolerates missing jars: it imports the project, reports
  `missing required library` and recovers by itself once the jars appear, with no `.classpath` rewrite and no restart.
  The question in §4.2.6 ("interface jars exist after analysis-only syncs?") is answered **no**. See F4.
- **U-13 (PASS / FAIL when gitignored).** `u13-classpath-relist.mjs` plus a direct delete/restore test:
  - with `/.classpath` in `.gitignore`: delete → `fsChanged removed` (and `projectRootsChanged` the first time); the
    plugin's `write-model` recreating it → **no `fsChanged`, no `projectRootsChanged`**, and `project_roots` stays
    `python` only although `.classpath` names `java` and `kotlin`
  - without the entry: restore → `fsChanged created [.classpath]` + `projectRootsChanged`, and the roots become
    `java`, `kotlin`, … again

  The frontend reloads the run-configuration list on `projectRootsChanged`
  (`_ref/openidea-nightly/src/features/run/index.ts:1274`). Without the ignore entry U-13 holds; with it, it does not.
- **U-14 / U-24 / U-25.** Before any window event, the plugin started no process, set no status and sent no event
  (run 1: 20 s idle, only `subscriptionsChanged`). On the first `projectTreeExpanded` it adopted the root at once. In
  run 2 (meta present) it showed "Bazel: synced Last sync 14 min ago" immediately, ran `bazel info`, and logged "bazel
  info unchanged since the last complete sync: no sync needed". Whether that state came from warm-up (client-less
  `gd.warm`, `host::projects()`) or from adoption cannot be told apart: warm-up logs nothing. Adding a debug
  `host::log` in `on_warm_timer` would make U-25 testable.

## Findings (defects in our code)

**F1 (blocker): jdtls' output folder `bazel-ide-out/` becomes a Bazel package and a source root.** The `.classpath`
output folder lies inside the workspace, and nothing keeps Bazel or our model from treating it as source:

- `crates/gd-model-writers/src/lib.rs:30` (`DEFAULT_OUTPUT_DIR = "bazel-ide-out"`)
- the quick-sync expression excludes only `//<prefix>.bazelbsp/...` (`crates/gd-bazel-cli/src/builders.rs:287-297`)
- the model makes it a `src` root

jdtls copies non-Java resources (BUILD, `*.kt`) of every source root into it. After the next sync:

- ghost targets `//bazel-ide-out:*` appear in the targets view and the run configurations
- `.classpath` gets the invalid `src` = output `bazel-ide-out`
- `bazel build //...` fails (`missing input file '//bazel-ide-out:com/example/multilang/Lib.java'`)

Fix options:

- write `.settings/org.eclipse.jdt.core.prefs` with `org.eclipse.jdt.core.builder.resourceCopyExclusionFilter=*`
  (stops the copying)
- exclude the output dir in the query expression (`- //<prefix>bazel-ide-out/...`) and in the model's source-root
  detection
- offer a `.bazelignore` entry

**F2 (major): jdtls' own `.project` edit makes the plugin treat `.project` as user-owned forever.** jdtls adds a
`regexFilterMatcher` filter (`…|__CREATED_BY_JAVA_LANGUAGE_SERVER__`) at every start. The fnv1a64 ownership check
(`crates/gd-engine/src/model_write.rs:130`, `gd_model_writers::ownership`) then reports `User`. Every sync after the
first jdtls start warns "Language-server files were not updated", and "Regenerate" only lasts until the next jdtls
start. Fix: hash `.project` without the `<filter>` elements jdtls owns (args containing
`__CREATED_BY_JAVA_LANGUAGE_SERVER__`), or treat a file that differs from our output only by such filters as `Ours`.

**F3 (major): the `.project` `bazel-*` resource filter is a no-op in jdtls.** It uses matcher
`org.eclipse.ui.ide.multiFilter` (`crates/gd-model-writers/src/lib.rs:79-84`), which comes from the `org.eclipse.ui.ide`
bundle. jdtls does not ship that bundle; only `org.eclipse.core.resources.regexFilterMatcher` is registered. jdtls
therefore walks `bazel-ws/external/**` (Go SDK, toolchains, …) on import, which is expensive on large output bases.
Fix: emit `<id>org.eclipse.core.resources.regexFilterMatcher</id><arguments>bazel-.*</arguments>` (type 26).
`docs/research/verify-project-model.md:168` has the same template and needs the same correction.

**F4 (major): after the default Sync, every `.classpath` library points to a jar that does not exist.** The
analysis-only sync builds only `intellij-info` (`crates/gd-engine/src/sync/job.rs:1250`). The header and class jars
of dependencies are never built, so jdtls shows 13 project errors and every external import is unresolved. Go to
Definition into guava works only after "Build and Sync", and nothing tells the user. This is the Appendix B U-12
fallback ("write libs only after Build and Sync; notify") becoming necessary. Fix options:

- build the dependencies' compile jars during sync (an output group of the vendored aspect that holds them)
- or skip libs whose jar is missing and notify "Run Build and Sync to resolve libraries"

**F5 (major): `gitignore-add` ignores the very files whose live reload §4.2.6 relies on.** It appends `/.classpath`,
`/.project` and `/pyrightconfig.json` (`crates/gd-engine/src/model_write.rs:517-531`,
`crates/gd-model-writers/src/lib.rs:27`). OpenIDEA honours `.gitignore` even outside git and then drops create and
modify events for those files. After the user accepts the onboarding action:

- basedpyright no longer sees regenerated `pyrightconfig.json` (measured: edits and re-creation ignored)
- the IDE no longer re-detects roots from `.classpath` and sends no `projectRootsChanged` (U-13)
- jdtls gets no file events for `.classpath` (only the `lsp:jdtls` nudge remains)

Fix: write these entries to `.git/info/exclude`, or tell the user that ignoring the files disables their live
reload, or keep only `/.bazelbsp/` and `/bazel-ide-out/` in the patch.

**F6 (minor): "Build and Sync" does not switch libraries to class jars.** `ModelFns::REAL.build` =
`gd_sync::model::build` (`crates/gd-engine/src/sync/infos.rs:58`), which calls `build_with(…, &ModelOptions::default())`
(`crates/gd-sync/src/model.rs:487-489`). So `built` is always `false`, and `package_prefix` is always `""`. Observed:
after `sync-build`, `.classpath` still lists `header_guava-32.0.1-jre.jar` (the file was not rewritten). This
contradicts §4.2.6 ("class jar = `binary_jars[0]` after a Build and Sync"). The same call also drops the project-view
path prefix for projects opened below the workspace root (code reading; not exercised). Fix: pass
`ModelOptions { built: self.build_flag(cx), package_prefix: build::package_prefix(…) }` through `ModelFns`.

**F7 (minor): the onboarding notification omits "Add generated files to .gitignore" when only `.bazelbsp` is
ignored.** `GITIGNORE_MARKERS = [".bazelbsp"]` (`crates/gd-engine/src/sync/commit.rs:17`, check at `:61-63`). On
ws-multilang and ws-minimal, `.gitignore` already has `/.bazelbsp/`, so the action is never offered although
`.project`, `.classpath` and `pyrightconfig.json` were just generated and are not ignored. This partly contradicts
the comment on the constant ("offered when one is missing"). Whether to fix it depends on F5.

**F8 (minor): the patched `[languages.java] jdk` is not what jdtls compiles against.** `.classpath` pins
`JRE_CONTAINER/…/JavaSE-<language level>` (`crates/gd-model-writers/src/lib.rs:170-175`; here `JavaSE-11`). The IDE
registers the toolchain JDK as `JavaSE-21`, so jdtls binds `JavaSE-11` to whichever installed JDK is compatible (here
the system JDK 17). Fix: use the plain `JRE_CONTAINER` (default = the patched JDK) and set the source/target level
in `.settings/org.eclipse.jdt.core.prefs`, or name the container after the toolchain JDK's version.

## Host limitations and harness notes (not our defects)

- **Web mode on this nightly runs no code plugins.** In it, jdtls never answered: `lsp_goto` and `lsp_hover` came
  back `[]`/`null` because two jdtls instances were started for the same workspace (by the browser tab and by the
  `harness` language-sync client) and they contend for the workspace data. Go to Definition was therefore verified
  in host mode only. `m3-05-web-lib-java-goto-unavailable.png` shows the web editor without navigation.
- **Remote host and Restricted Mode.** The remote host refuses every plugin call in Restricted Mode (U-5).
- **The watcher honours `.gitignore` outside git repositories** and drops create/modify events of ignored files,
  while removal events still arrive (F5 depends on this).
- **basedpyright keeps the root it was started with** (see the pyright section).
- **jdtls always edits `.project`** (`java.project.resourceFilters`). The IDE does not let us switch that off.
- **The IDE's own index warns `index.redb is in use`** when web mode and the language-sync helper open the same
  project.

## Cleanup

All servers are stopped with `stop.sh`, and the Bazel servers of both workspace copies are shut down (no process of
`/tmp/gd-rt-m3-model` remains). I did not build the plugin (`plugin/dist/plugin.wasm` was current), so I created no
private target directory. I edited no repository source files. New files:

- `tools/runtime-e2e/tests/m3-model/*.mjs`
- this report
- `target/runtime-shots/m3-model/**`

The scratch copies in `/tmp/gd-rt-m3-model/` (`ws`, `ws-u5`, and homes with jdtls/basedpyright installed) are left
for re-runs.
