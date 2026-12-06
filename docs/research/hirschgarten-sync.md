# Hirschgarten (JetBrains Bazel plugin): the import/sync pipeline

Research notes for a slimmed-down Rust/WASM reimplementation in OpenIDEA.

* Source studied: `/Users/sirius/repos/gleisdreieck/_ref/hirschgarten`, HEAD `4ca16fd5` (2026-12-05).
* The aspect is **not** in that repo. It lives in a separate Apache-2.0 repo, `JetBrains/intellij-aspect`.
  Hirschgarten pins it in `MODULE.bazel:16-22` (`bazel_dep(name="intellij_aspect_sdk")` + `git_override(commit="7a2dc9bdd3f75f135b1a79695fb8685f2fdb6362")`).
  The same thing appears as the maven jar `org.jetbrains.intellij.deps.bazel:intellij-aspect-sdk:0.0.50` (`aspect-sdk/intellij.libraries.bazel.aspect.sdk.iml`).
  I cloned that commit read-only to `/tmp/hg-research/intellij-aspect` (git needed `GIT_CONFIG_GLOBAL=/dev/null` because of an https→ssh rewrite).
  Paths below that start with `intellij-aspect/` refer to that clone.
* Path abbreviations used below:
  * `HG/` = `_ref/hirschgarten/`
  * `BE/` = `HG/intellij.bazel.backend/src/org/jetbrains/bazel/`
  * `CM/` = `HG/intellij.bazel.commons/src/org/jetbrains/bazel/`
  * `PV/` = `HG/intellij.bazel.projectview/src/org/jetbrains/bazel/languages/projectview/`
  * `IA/` = `intellij-aspect/`

---

## 0. TL;DR: the minimal core for a Rust/WASM port

All the plugin has to do is spawn `bazel` and read and write files.

1. **Find bazel.** Use the `bazel_binary:` project-view section. Otherwise search `PATH` for `bazel`, then `bazelisk`. Otherwise download bazelisk 1.30.0 with a pinned sha256 (§2).
2. **`bazel info release execution_root output_base workspace bazel-bin starlark-semantics`** (§3).
   * Parse `key: value` lines.
   * Get bzlmod on/off from `starlark-semantics` (`enable_bzlmod=…`, `enable_workspace=…`, `incompatible_autoload_externally=[…]`).
3. **Read `.bazelproject`** (§4). For the core you need `targets`, `directories`, `derive_targets_from_directories`, `build_flags`, `sync_flags`, `import_depth`, `allow_manual_targets_sync`, `enabled_rules`, `bazel_binary`.
4. **Discover rule sets and the repo mapping** (§5). With bzlmod:
   * `bazel mod dump_repo_mapping ""` gives one JSON object, apparent→canonical, for the root module.
   * Optionally `bazel mod graph --output=json` gives the direct deps.
   * Decide which of `rules_java`, `rules_kotlin`, `rules_python`, `rules_go`, `protobuf`, `rules_cc` are present.
   * Otherwise use the `enabled_rules` section, or `bazel query //external:* --output=streamed_jsonproto` (WORKSPACE).
5. **Materialize the aspect** into `<workspace>/.bazelbsp/` (§6). Vendor `IA/common`, `IA/intellij`, `IA/modules`. Rewrite the `load()` lines:
   * `//x` becomes `//.bazelbsp/x`.
   * `@rules_kotlin` becomes `@@<canonical>`.
   * Drop the loads for builtin rules.

   Then generate `.bazelbsp/config/{BUILD,config.bzl,aspect.bzl}` and enable only the modules for the detected rule sets.
   **Recommended change for Rust:** make `ide_info.bzl` write `json.encode(...)` instead of `proto.encode_text(...)`, so Rust can read target info with `serde_json` (§6.6).
6. **Run the sync build** (§7):
   ```
   bazel build --tool_tag=<name>:<ver> \
     --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect \
     --output_groups=intellij-info[,intellij-build]   # +intellij-build only for "Build & resync"
     --keep_going --norun_validations --skip_incompatible_explicit_targets \
     [--build_manual_tests]  <sync_flags...>  --build_tag_filters=-no-ide \
     --curses=no --color=no --noprogress_in_terminal_title  <build_flags...> \
     --build_event_json_file=<plugin-dir>/bep.json \
     --build_event_json_file_upload_mode=wait_for_upload_complete \
     --target_pattern_file=<file with one pattern per line, "-pattern" for excludes>
   ```
   Exit codes 0 and 3 (partial success with `--keep_going`) both count as usable.
7. **Parse the BEP** (§8). For each `TargetComplete` event, take output group `intellij-info` → `fileSets[].id`, then follow the `NamedSetOfFiles` closure. Every file whose name ends with `.intellij-info.txt` is one target. Its path is `execution_root/<pathPrefix…>/<name>` (or the `file://` URI).
   * The root targets are the labels of the `TargetComplete` events.
8. **Read each info file.** It is one `TargetIdeInfo` (textproto, or JSON if you patched it). Resolve the `ArtifactLocation`s to absolute paths (§9.1).
9. **Map to the IDE model** (§9):
   * targets from the workspace or a local repo become modules; their `srcs` become source roots;
   * external JVM targets become libraries (class jars, ijars, source jars from `java_common.jars`);
   * deps come from `deps[]`;
   * Python source roots come from the `imports` attribute; Go packages are keyed by `go_target_info.import_path`.

OpenIDEA-specific constraints are in §13 (16 MiB read cap, string-only process stdout, `fs.read:` grant for the output base, and so on).

---

## 1. Where the code lives (module map)

The old standalone "bazel-bsp" server (`server/` dir) **no longer exists** in this checkout. It has been folded into the IDE process:
* `BE/server/bsp/BazelServerFacadeImpl.kt` is the in-process "server".
* `HG/intellij.bazel.core/src/org/jetbrains/bazel/server/connection/DefaultBazelServerConnection.kt` creates a fresh facade (BazelRunner + BazelInfo + ProjectView) for each task.
* The old *templated* `.bzl` aspect files are gone. They were replaced by the modular, mostly non-templated `intellij-aspect`; only the `load()` lines are rewritten.

| Module | Role in sync |
|---|---|
| `HG/intellij.bazel.backend` | Everything that runs bazel: `bazelrunner/` (command building, process launch, `bazel info`, `bazel mod`), `server/` (aspect deploy + build, BEP, diagnostics, bzlmod repo mapping, sharding, phased query), `sync/` (sync task orchestration, partial sync, snapshot, aspect output → `BuildTarget` mapping) |
| `HG/intellij.bazel.commons` | Shared model: `BazelPathsResolver`, `RepoMapping`, `ProjectView` + section keys (`languages/projectview/ProjectViewExtensions.kt`, `ProjectViewTargets.kt`), `BazelStatus`, `Constants`, BSP-like protocol classes (`bsp/protocol/*`: `BuildTarget`, `OutputLocation`, `Diagnostic`, …), `BazeliskDownload` |
| `HG/intellij.bazel.projectview` | `.bazelproject` lexer, parser, PSI, checker, section registry (`ProjectViewSectionProvider.kt`), import resolution, file location (`project/ProjectViewFileLocalizer.kt`) |
| `HG/intellij.bazel.bazelisk` | `BazeliskDownloadingBazelExecutableProvider.kt`: finds bazel on PATH or downloads bazelisk |
| `HG/aspect-sdk` | Only a Bazel/iml wrapper around the external `intellij-aspect-sdk` jar (`@intellij_aspect_sdk//:sdk_deploy.jar`). The jar bundles `archive_ide.zip` (the `.bzl` sources) and the Kotlin deploy helpers `com.intellij.aspect.lib.*` |
| `HG/java/intellij.bazel.java.sync` | JVM language plugin (`workspace/sync/java/JavaLanguagePlugin.kt`, `kotlin/KotlinLanguagePlugin.kt`, `scala/…`), rule-set registration (`*RuleSetPlugin.kt`), JVM importer (`workspace/importer/*`: modules, libraries, source roots, deps) |
| `HG/python/backend/src` | `sync/PythonLanguagePlugin.kt`, `sync/PythonRuleSetPlugin.kt`, `BazelPythonWorkspaceImporter.kt` |
| `HG/golang/intellij.bazel.golang.backend/src/sync` | `GoLanguagePlugin.kt`, `GoRuleSetPlugin.kt`, `GoWorkspaceImporter.kt`, `RunGazelleTargetBeforeSyncHook.kt` |
| `HG/clion/...` | C/C++ (only when CLion is enabled): `CcRuleSetProvider.kt` |
| `HG/misc/intellij.bazel.protoedit/src/target/ProtobufRuleSetPlugin.kt` | protobuf / legacy `rules_proto` rule sets |
| `HG/intellij.bazel.core` | UI and actions (`action/registered/BazelSyncActions.kt`: Resync, Build & Resync), build task (`server/tasks/BuildTargetTask.kt`), sync hooks (`flow/sync/DirectoriesSyncHook.kt`) |
| `HG/protobuf/src/proto/...` | Vendored Bazel protos: `build_event_stream.proto`, `build.proto` (query), `deps.proto` (jdeps), … |
| `IA/` (external) | The aspect itself: `intellij/aspect.bzl` (graph walker), `modules/*.bzl` (per-language), `common/*.bzl`, `sdk/proto/{ide_info,common,aspect}.proto` (output schema), `sdk/lib/*.kt` (deploy/templating) |

The docs in `HG/docs/dev/project_sync_flow.md` are a stub. `HG/docs/guides/phased_sync.md` describes the two-phase (query → aspect) sync.

---

## 2. Finding the bazel binary (bazelisk)

* `BE/bazelrunner/BazelRunner.kt:32-42` (`BazelRunner.create`) picks the first match:
  1. `projectView.bazelBinary`, resolved against the workspace root (`bazel_binary:` section);
  2. otherwise `BazelExecutableProvider.computeBazelExecutableOrFail(project)` (`CM/workspace/BazelExecutableProvider.kt:15-23`), which asks the `org.jetbrains.bazel.bazelExecutableProvider` EP.
* The only implementation is `HG/intellij.bazel.bazelisk/src/org/jetbrains/bazel/bazelisk/BazeliskDownloadingBazelExecutableProvider.kt`:
  * `:41-55`: unless a download is forced, search `PATH` for **`bazel` first, then `bazelisk`** (`BazelEnvironmentService.findInPath`, `CM/sync/BazelEnvironmentService.kt:55-58`).
    * The search walks the PATH directories in order. Within one directory the name order applies (`findExecutableInPath`, `:83-88`). Windows uses `.exe`.
    * PATH comes from an **interactive login shell** environment, with a 5 s timeout and `System.getenv()` as fallback (`:36-50`).
  * Otherwise download bazelisk from GitHub releases (`CM/sync/environment/BazeliskDownload.kt:32-64`):
    * `VERSION = "1.30.0"`.
    * Asset `bazelisk-{darwin|linux|windows}-{amd64|arm64}[.exe]`; URL `https://github.com/bazelbuild/bazelisk/releases/download/v1.30.0/<asset>`.
    * Hard-coded sha256 per asset (`:35-42`).
    * Cached at `<IDE system dir>/bazel-plugin/bazelisk-1.30.0`. The checksum is verified, the file is chmod +x, it is moved atomically, and the download is retried 3 times with 2 s × attempt backoff (`:58-135`).
* **Bazel version:** `bazel info release` (§3). If that fails, read `.bazelversion` (`BazelRelease.orFromBazelVersionFile`), then fall back to a default version.
* Every process (`BE/bazelrunner/DefaultBazelProcessLauncher.kt:10-35`):
  * cwd = workspace root;
  * the parent environment is NOT inherited; the env is `TERM=xterm-256color` + login-shell env + proxy vars (`BazelProxyForwarding`) + per-command env;
  * optionally runs under a PTY (`enablePty`, which also switches `--curses=yes`).

---

## 3. `bazel info`

`BE/bazelrunner/BazelInfoResolver.kt`:
* Runs `bazel info release execution_root output_base workspace bazel-bin starlark-semantics` (`:26-31`). Common flags are added (§7.1). `build_flags` are **not** passed to `info` (only build/test/run/cquery/aquery/config/coverage set `inheritWorkspaceOptions`, `BazelRunner.kt:56-121`).
* Parsing: regex `([\w-]+): (.*)` per stdout line (`:163`).
* `starlark-semantics` is a big `StarlarkSemantics{...}` string. It is searched with:
  * `findBoolean`: `(?<![\w+-])NAME=(true|false)\b`
  * `findList`: `NAME=\[([^]]*)]`
* What is derived from it (`:92-144`):
  * `isBzlModEnabled = enable_bzlmod ?: (major >= 7)`
  * `isWorkspaceEnabled = enable_workspace ?: (major <= 7)`
  * `externalAutoloads`:
    * empty if `incompatible_disable_autoloads_in_main_repo` (default true for Bazel ≥ 9);
    * otherwise `incompatible_autoload_externally=[…]`, with `+`/`@` stripped;
    * otherwise the default for Bazel 8: `rules_python, rules_java, rules_android`.
* `isConfigurationSupportEnabled` (`BE/server/sync/configuration.kt:17-27`): Bazel ≥ 9, ≥ 8.5, or ≥ 7.7. These versions expose `ctx.configuration.short_id`, which the aspect writes into `TargetKey.configuration`. Older versions use the fallback ids `00000f1`/`00000f2`.
* The resulting model is `BazelInfo(execRoot, outputBase, workspaceRoot, bazelBin, release, isBzlModEnabled, isWorkspaceEnabled, externalAutoloads, …)`.

---

## 4. Project view (`.bazelproject`)

### 4.1 Which file is used

`PV/project/ProjectViewFileLocalizer.kt:35-93` (`pickProjectViewFileForProject`) picks the first match:
1. the file the project was opened with, if it has the `.bazelproject` extension;
2. the system property `bazel.project.view.file.path`;
3. `<root>/.bazelproject`;
4. `<root>/projectview.bazelproject` (legacy);
5. `<root>/.bazelbsp/.bazelproject`. This one is created from a template if missing and is per-user, not committed.

The template (`PV/project/ProjectViewFileUtils.kt:9-38`) is `<root>/tools/intellij/.managed.bazelproject` if it exists, otherwise:
```
derive_targets_from_directories: true
directories: .
```

### 4.2 Syntax

Lexer `PV/lexer/ProjectViewLexerBase.kt`, parser `PV/parser/ProjectViewParser.kt`:

* **Section header:** an identifier at column 0 immediately followed by `:` (`getIdentifierToken`, `:96-108`).
* **Value:** the text after the colon on the same line (one item). Further items are on following lines **indented** with spaces or tabs (`parseListItems`, `:63-73`). Blank lines inside a list are allowed.
* **Item:** the whole rest of the line, `trim()`ed (`ProjectViewSectionType.kt:109-110`).
* **Comment:** `#` that comes before any non-whitespace character on the line, including indented lines.
  A `#` after content on the same line is part of the item: `//a:b # x` becomes the item `//a:b # x`. Treat that as unsupported.
* **Imports:** `import <path>` and `try_import <path>`. The path is relative to the **project root** (`imports/ImportFactory.kt:18-36`):
  * a path that normalizes outside the root is ignored (`OutsideOfProjectRoot`);
  * a missing file is `Unresolved` (an error for `import`, silent for `try_import`);
  * import cycles are skipped (`ProjectViewFactory.kt:168-181`).
* **Merge semantics** (`ProjectViewFactory.kt:145-188`): sections are processed in file order, and an import is expanded in place.
  * For a list section, the new values are **appended** to the existing list.
  * For a scalar section, the **later value wins**.
* **Error handling:** an indented line outside a list is an error ("Indented lines must be items of a list section.").
* **Unknown section names are silently ignored** (`ProjectViewSection.findByPsi` returns null, `ProjectViewFactory.kt:216-220`). This applies to legacy Google-plugin sections like `workspace_type`, `java_language_level`, `additional_languages` and `python_code_generator_rule_names`; they still appear in some test data (`HG/pluginTests/testData/projectview/github_bazel_scripts_ij.bazelproject`, `HG/integrationTests/testProjects/simpleMultiLanguageTest/.bazelproject`).
* **Value typing** (`PV/ProjectViewSectionType.kt`):
  * `int`: `toIntOrNull`.
  * `boolean`: strict `true` or `false`.
  * `label`: `Label.parseOrNull`.
  * `path`: `toNioPathOrNull`.
  * `flag`: a raw string, validated against `KnownFlags` only as a warning.
  * `enum`: case-insensitive.
  * `excludable()`: a leading `-` means excluded.
  * A **scalar section with more than one item reads as null**, i.e. it is ignored (`Scalar.readFrom(values) = values.singleOrNull()`, `:39-41`).
  * Unparsable list items are dropped (`list().readFrom` uses `mapNotNull`).

### 4.3 All sections

Registered in `PV/ProjectViewSectionProvider.kt:21-49`; keys and defaults in `CM/languages/projectview/ProjectViewExtensions.kt` and `ProjectViewTargets.kt`. No other module registers more sections.

| Section | Type | Default | Semantics / where used |
|---|---|---|---|
| `targets` | list of excludable labels | `[]` | Target patterns for the sync build. `-//x/...` excludes. Passed to `bazel build` through `--target_pattern_file` (include lines and `-pattern` lines). With `derive_targets_from_directories` this list is extended (below). Excluded recursive patterns whose dir has no BUILD file are dropped first (`CM/commons/TargetCollection.kt:58-69`). A target in an external repo (`@foo//...`) marks that repo "treated as internal" (`BE/workspace/BazelRepoMappingUtils.kt:212-222`) |
| `directories` | list of excludable paths (relative to the workspace) | `[.]` if empty | Content roots and excludes for the IDE (`BE/server/sync/BspProjectMapper.kt` `workspaceDirectories`). Also the source of derived targets |
| `derive_targets_from_directories` | bool | false | `targets += //dir/...` for each included dir (`.` → `//...`) and `-//dir/...` for each excluded dir. It is an error if there are only excluded dirs (`ProjectViewTargets.kt:18-73`) |
| `build_flags` | list of flags | `[]` | Appended to **every** build/test/run/coverage/cquery/aquery/config command, sync included (`BazelRunner.buildBazelCommand`, `:153-155`). Not passed to `query`, `info` or `mod` |
| `sync_flags` | list of flags | `[]` | Only for the sync aspect build (`BazelBspAspectsManager.kt:194-196`). Placed **before** `build_flags` on the command line |
| `debug_flags` | list of flags | `[]` | Added to build/run/test in debug mode (`HG/intellij.bazel.core/.../server/tasks/BuildTargetTask.kt`) |
| `bazel_binary` | path | null | Overrides bazel discovery (§2) |
| `allow_manual_targets_sync` | bool | false | Adds `--build_manual_tests` to the sync build. Query-based expansion stops filtering `manual` (`BazelCommand.Query.queryString`, `:273-290`). Phased sync keeps manual targets |
| `import_depth` | int | -1 | BFS depth from the root targets over the dependency graph when choosing targets to import as modules (`WorkspaceTargetGraph.findAllTargetsAtDepth`, `BE/sync/workspace/snapshot/WorkspaceTargetGraph.kt:209-266`). Negative means unlimited, and then runtime deps are followed too |
| `enabled_rules` | list of strings | `[]` | Apparent rule-set names. If non-empty, rule-set discovery skips bazel (`mod graph`/`query //external:*`). `rules_kotlin` or `rules_scala` imply `rules_java` (`BazelExternalRulesetsQuery.kt:72-80`, `RepoMapping.kt:27-30`) |
| `aspects_attrs` | list of strings | null (= `*`) | `attr_aspects` of the generated aspect, i.e. which attributes the aspect walks |
| `drop_no_ide` | bool | false | Targets tagged `no-ide` become "tombstones" (just key and tags); the aspect stops walking through them |
| `shard_sync` | bool | false | Split the sync build into shards (`ProjectResolver.kt:230-302`) |
| `target_shard_size` | int | 1000 | Targets per shard, capped at 10000 (`BazelBuildTargetSharder.kt`) |
| `sharding_approach` | enum `expand_and_shard`/`query_and_shard`/`shard_only` | null → `query_and_shard` | How wildcard patterns are expanded before sharding |
| `index` | list of glob patterns | `[]` | Extra files under `directories` to index (`*` = all). Falls back to the deprecated `index_all_files_in_directories` / `index_additional_files_in_directories` |
| `gazelle_target` | label | null | `bazel run <label>` before each sync (`RunGazelleTargetBeforeSyncHook.kt`) |
| `import_run_configurations` | list of `.xml` files | `[]` | IntelliJ run-config XML import (IDE-specific) |
| `run_config_run_with_bazel` | bool | feature flag (true) | Run configs via `bazel run` vs native |
| `dot_idea_directory_location` | path | null | IntelliJ `.idea` location (IDE-specific) |
| `test_sources` (deprecated) | list of globs | `[]` | Marks matching source roots as test roots (JVM `SourceRootBuilder`) |
| `python_debug_flags` (deprecated) | flags | `[]` | Merged into `debug_flags` |
| `index_all_files_in_directories`, `index_additional_files_in_directories` (deprecated) | bool / list | | Replaced by `index` |

**`directories` priority logic**, used for the IDE content roots (`BspProjectMapper.workspaceDirectories`):
* Excludes always include `<root>/.bazelbsp` and the `bazel-*` convenience symlinks.
* Paths implied by targets beat `directories` entries. A non-recursive target includes only its package dir.
* Subpackages are found with `bazel query 'buildfiles(set("<pattern>" ...))'`.
* Priority, lowest to highest: `includedAdditionally < excludedAdditionally < included(dirs, recursive) < excluded(dirs, recursive) < includedFromTargets < excludedFromTargets < technical excludes`.

---

## 5. Rule-set discovery and external repositories (bzlmod / WORKSPACE)

The aspect contains `load("@rules_kotlin//…")` and similar lines. It must load only rule sets that exist, and must name them in a form visible from the main repo. All of this happens in `ProjectResolver.buildProjectWithAspectAndSetup` (`BE/server/sync/ProjectResolver.kt:100-184`).

### 5.1 Repo mapping (bzlmod)

`BE/server/bzlmod/RepoMapping.kt`:
* `calculateRepoNameMappingOnly` (`:32-84`):
  * `bazel mod dump_repo_mapping ""` (`ModuleResolver.getRepoMappings`, `BE/bazelrunner/ModuleResolver.kt:305-335`). Stdout has **one JSON object per requested repo** (`{"rules_java":"rules_java+","":"",…}`), zipped with the sorted request list. This needs Bazel ≥ 7.1.
  * When `rules_kotlin`/`rules_scala` are present but `rules_java` is not directly mapped, it also calls `dump_repo_mapping <canonical rules_kotlin>` and merges the result.
* `extendRepoMappingByPathInfo` (`:86-154`):
  * Repos named in `targets` (e.g. `@mylib//...`) are resolved with `bazel mod show_repo`. A `local_repository` (i.e. `local_path_override`) becomes a **local repo with a source path**.
  * Every other canonical repo maps to `output_base/external/<canonical>`.
* `extendRepoMapping` (`:170-216`), after the aspect build: for canonical repos seen in target labels, call `show_repo` to find more local repos (excluding `bazel_tools`).
* `ModuleResolver.resolveModules` (`:178-276`), i.e. `bazel mod show_repo`:
  * Arguments are `@@canonical`, `@apparent` or names, batched in groups of 4000 (POSIX) or by 6000 characters (Windows).
  * Bazel ≥ 9 gets `--output=streamed_jsonproto` (NDJSON with `canonicalName`, `repoRuleName`, `attribute[]`); older versions print text stanzas, parsed by `## name:` + `local_repository(`/`http_archive` + `path = "…"`, `urls = […]`, `strip_prefix = "…"`.
  * With > 64 canonical names on Bazel ≥ 8.6/9 it uses `--all_repos`.
  * A bad repo is retried without it (`BAD_REPO_PATTERNS`).
* Model: `BzlmodRepoMapping(canonicalRepoNameToLocalPath, apparentRepoNameToCanonicalName, canonicalRepoNameToPath, nonLocalCanonicalRepoNames)`, or `RepoMappingDisabled` for WORKSPACE.

### 5.2 Which rule sets exist

`BE/server/bsp/managers/BazelExternalRulesetsQuery.kt`:
* If `enabled_rules` is non-empty, use it (plus implied `rules_java`).
* **bzlmod** (`:182-252`):
  * `bazel mod graph --output=json`, then the `name`/`apparentName` of the **direct** deps of the root module, plus the root module's own name (for the case where the project *is* rules_kotlin), plus `rules_java` when it is under `rules_kotlin`/`rules_scala`.
  * Errors are demoted to warnings; partial JSON is still parsed.
  * Bazel ≤ 7.4.1 has no `apparentName`; it is derived from the repo mapping (`key` `name@ver` → `name~`/`name+`).
* **WORKSPACE** (`:89-180`): `bazel query //external:* --output=streamed_jsonproto --order_output=no --proto:output_rule_attrs=name,generator_function`. Take the `name` attribute of rules whose class contains `git_repository`, or `http_archive` not produced by a non-`http_archive` macro.

### 5.3 Known rule sets

`BE/util/BazelRuleSetProvider.kt`, EP `org.jetbrains.bazel.bazelRuleSetProvider`:

| aspect `Rules` | apparent names | bundled (Bazel < 8 builtin) | autoload hints (Bazel 8 builtin via autoload) | host URL prefix (for `show_repo` http_archive matching) | file |
|---|---|---|---|---|---|
| JAVA | `rules_java` | yes | `JavaInfo, java_common, JavaPluginInfo, java_binary, java_library` | `https://github.com/bazelbuild/rules_java/` | `HG/java/.../sync/java/JavaBazelRuleSetPlugin.kt` |
| KOTLIN | `rules_kotlin`, `io_bazel_rules_kotlin` | no | – | `https://github.com/bazelbuild/rules_kotlin/` | `.../kotlin/KotlinRuleSetPlugin.kt` |
| SCALA | `rules_scala`, `io_bazel_rules_scala` | no | – | `https://github.com/bazel-contrib/rules_scala/` | `.../scala/ScalaBazelRuleSetPlugin.kt` |
| PYTHON | `rules_python` | yes | `PyInfo` | `https://github.com/bazel-contrib/rules_python/` | `HG/python/backend/src/sync/PythonRuleSetPlugin.kt` |
| GO | `rules_go`, `io_bazel_rules_go` | no | – | `https://github.com/bazel-contrib/rules_go/` | `HG/golang/.../sync/GoRuleSetPlugin.kt` |
| PROTO | `protobuf` (min. version 27, regex `.*/(?:download\|tags)/v(\d+)\..*`) | yes | – | `https://github.com/protocolbuffers/protobuf/` | `HG/misc/intellij.bazel.protoedit/src/target/ProtobufRuleSetPlugin.kt` |
| LEGACY_RULES_PROTO | `rules_proto` (deprecated) | no | – | … | same |
| CC / FOREIGN_CC | `rules_cc` / `rules_foreign_cc` | yes / no | `CcInfo` / – | … | `HG/clion/.../CcRuleSetProvider.kt` (only with CLion) |

`BazelRuleSet.isBundledFor` (`:32-42`): false if the rule set is not bundled; true on Bazel < 8; on Bazel ≥ 8, true only if the rule set has autoload hints and one of its names or hints is in `externalAutoloads`.

`BazelBspAspectsManager.calculateRulesets` (`BE/server/bsp/managers/BazelBspAspectsManager.kt:80-117`), per rule set:
1. If a `show_repo` http_archive URL starts with the rule set's host URL, use that **canonical** name. If the version is below `minimalVersion`, fall back to builtin or drop the rule set.
2. Otherwise, if one of its apparent names was discovered, use the **apparent** name.
3. Otherwise, if `isBundledFor`, use **builtin** (no load).
4. Otherwise the rule set is not supported and its aspect module is not enabled.

---

## 6. The aspect

### 6.1 Deployment (materialized into the workspace)

* `BazelBspAspectsManager.deployIntelliJAspect` (`:127-161`) calls `com.intellij.aspect.lib.deployAspectZip(workspaceRoot, Path(".bazelbsp"), AspectConfig(...))` (`IA/sdk/lib/deploy.kt:46-94`). `AspectConfig` (`IA/sdk/lib/config.kt:25-52`) holds:
  * `bazelVersion`
  * `repoMapping: Map<Rules,String>`: rule set → `"@" + canonical`, giving `@@rules_kotlin+`. With bzlmod the apparent name is mapped through `dump_repo_mapping`; WORKSPACE keeps `@io_bazel_rules_kotlin`.
  * `useBuiltin: Set<Rules>`: rule sets without a canonical name. **JAVA is always builtin on Bazel ≤ 7**, because the rules_java of that era gives incomplete info.
  * `rulesets`: all detected rule sets.
  * `attrAspects`: the `aspects_attrs` section.
  * `dropNoIde`: the `drop_no_ide` section.
* The `archive_ide.zip` inside the jar holds `common/`, `intellij/` and `modules/`, each with a generated empty `BUILD` (`IA/BUILD` `pkg_zip(name="archive_ide")`, `IA/private/rules/aspect_lib.bzl`).
* Every extracted file goes through **load transformers** (`IA/sdk/lib/loads.kt`, `transformers.kt`):
  * `TransformRelativePaths`: `load("//common:x.bzl", …)` becomes `load("//.bazelbsp/common:x.bzl", …)`. `:rel` loads are unchanged.
  * `TransformExternalRepositories`: `@rules_kotlin`, `@rules_java`, `@rules_python`, `@rules_go`, `@protobuf`, `@rules_cc`, `@rules_foreign_cc`, `@rules_scala`, `@rules_proto` and `@platforms` become the mapped name.
  * `TransformBuiltinRules`: **delete** loads from builtin rule-set repos. When the deleted load provided a constant, `TransformFieldLoad` prepends:
    * `CC_TOOLCHAIN_TYPE = Label("@bazel_tools//tools/cpp:toolchain_type")`
    * `PYTHON_TOOLCHAIN_TYPE = Label("@bazel_tools//tools/python:toolchain_type")`
    * `JAVA_SEMANTICS = struct(JAVA_TOOLCHAIN_TYPE = Label("@bazel_tools//tools/jdk:toolchain_type"))`

    Builtin symbols such as `JavaInfo`/`PyInfo`/`CcInfo` resolve as globals.
  * `TransformScalaToolchainType`: rewrites `SCALA_TOOLCHAIN_TYPE = "<repo>//scala:toolchain_type"`.
  * `TransformPlatformsRepository`: rewrites `PLATFORM_* = "@platforms//…"` (canonical `@@platforms` when builtin).
  * The load regex is `^load\("([^"]+)",([^)]+)\)$`, so **each load must be on a single line**.
* Then `writeAspectConfig` (`IA/sdk/lib/config.kt:59-140`) writes:
  * `.bazelbsp/config/BUILD`: `load("//.bazelbsp/modules:module.bzl","intellij_module")` + `intellij_module.container(name="module_container", visibility=public)`
  * `.bazelbsp/config/config.bzl`: `config = struct(bazel_version = "<ver>", os = "<os.name lowercased>")`. It replaces the BCR flavour, which reads `@intellij_config` from a module extension (`IA/config/extension.bzl`). `common/version.bzl` parses this for `bazel_version.geq/le`; `common/actions.bzl` uses `os` (Windows `cmd /C copy` vs `sh -c cp`).
  * `.bazelbsp/config/aspect.bzl`, for example:
    ```python
    # generated by //sdk/lib/config.kt - do not edit
    load("//.bazelbsp/intellij:aspect.bzl", "intellij_configure_aspect")
    load("//.bazelbsp/modules:run_info.bzl", run_info = "module")
    load("//.bazelbsp/modules:java_info.bzl", java_info = "module")
    ...
    intellij_aspect = intellij_configure_aspect(
        modules = [run_info, test_info, extra_rules_info, java_info, java_toolchain_info, java_common_info, jvm_info, kotlin_info, python_info],
        container = "//.bazelbsp/config:module_container",
        # attr_aspects = [...]   when aspects_attrs set
        # drop_no_ide = True     when drop_no_ide set
    )
    ```
    `modulesFor(rulesets)` (`IA/sdk/lib/definition.kt:81-84`) keeps every module whose `rulesets` list is empty or intersects the detected rule sets. The order comes from `IA/config/BUILD` `aspect_ide` = `MODULES` (`IA/intellij/modules.bzl:34-52`) + `rules_proto_info`.
  * `.bazelbsp/config/cc_debug_aspect.bzl`: the debug aspect for C++ (not used in sync).
* Files are written only if their content differs (`writeFileIfContentDiffers`), to avoid invalidating Bazel's analysis cache.
* **Aspect label passed to bazel:** `--aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect` (`resolveAspectLabel`, `BazelBspAspectsManager.kt:236-238`; `INTELLIJ_ASPECT.location.toString()` = `config:aspect.bzl%intellij_aspect`).
* Pitfalls:
  * `.bazelbsp` must **not** be listed in `.bazelignore`, or sync errors out (`BazelWorkspaceResolver.reportIgnoredBazelBsp`, `BE/sync/workspace/mapper/BazelWorkspaceResolver.kt:109-119`).
  * Info files whose label starts with `//.bazelbsp` are ignored (`AspectBazelProjectMapper.kt:60-63`).
* Alternatives, not used by hirschgarten:
  * BCR `bazel_dep(name="intellij_aspect")` with `--aspects=@intellij_aspect//config:aspect.bzl%intellij_aspect` (needs a user MODULE.bazel edit);
  * a local registry (`--registry`, `--distdir`).

  hirschgarten does **not** use `--override_repository` or `--inject_repository`.

Module table (`IA/modules/*.bzl`):

| module file | rulesets | TargetIdeInfo field | external loads |
|---|---|---|---|
| run_info | always | `executable_info` | – |
| test_info | always | `test_info` | – |
| extra_rules_info | always | `extra_rule` | – |
| java_info | JAVA | `java_provider` (+ feeds `java_common`) | `@rules_java//java:defs.bzl`, `…/java_plugin_info.bzl` |
| java_toolchain_info | JAVA | `java_toolchain_info` | `@rules_java//java:defs.bzl`, `…/java_semantics.bzl` |
| java_common_info | JAVA/KOTLIN/SCALA | `java_common` | – |
| jvm_info | JAVA/KOTLIN/SCALA | `jvm_target_info` | – |
| kotlin_info | KOTLIN | `kotlin_target_info` | `@rules_kotlin//kotlin/internal:defs.bzl`, `:opts.bzl` |
| scala_info | SCALA | `scala_target_info` | – |
| python_info | PYTHON | `python_target_info` (used by JB plugin) | `@rules_python//python:defs.bzl`, `…/private:toolchain_types.bzl` |
| py_info | PYTHON | `py_ide_info` (CLwB only) | `@rules_python//python:defs.bzl` |
| go_info | GO | `go_target_info` | `@rules_go//go:def.bzl`, `@rules_go//go/private:common.bzl` |
| protobuf_info / rules_proto_info → proto_info | PROTO / LEGACY_RULES_PROTO | `protobuf_target_info` | `@protobuf//bazel/common:*`, `@rules_proto//proto:defs.bzl` |
| cc_info, cc_toolchain_info, foreign_cc_info | CC / FOREIGN_CC | `c_ide_info`, `c_toolchain_ide_info`, `foreign_cc` | `@rules_cc//…`, `@bazel_tools//tools/build_defs/cc:action_names.bzl` |
| platform_info, cc_debug_info | debug aspect only | | |

### 6.2 Core walker logic (`IA/intellij/aspect.bzl`)

* `intellij_configure_aspect(modules, container, attr_aspects=None, drop_no_ide=False)` (`:170-197`) creates the aspect:
  * `attr_aspects = ["*"]`: walk every attribute.
  * `toolchains_aspects` is the union of the modules' toolchain types. It is removed on Bazel < 9 (`intellij_common.aspect`, `IA/common/common.bzl:160-168`) because of crashes.
  * `required_aspect_providers` = the modules' providers, e.g. `[JavaInfo]`.
  * The private attr `_container` points at the module container target, with every module aspect attached. This is how each module contributes its `func` without walking the graph itself (`IA/modules/module.bzl:25-40`).
  * `provides = [IntelliJInfo]`.
* `_implemenation(target, ctx)` (`:129-159`):
  1. With `drop_no_ide` and a `no-ide` tag, write a **tombstone** info file (`key` + `tags`) and stop.
  2. Collect compile-time deps from the `deps` attribute (`COMPILE_TIME_DEPS=["deps"]`) and toolchain deps (Bazel 8+, `ctx.rule.toolchains`).
  3. `_run_modules` (`:68-83`): call each module's `func(target, ctx, results)` in `intellij_provider.ORDERED` order (`IA/common/provider.bzl:56-77`). Later modules can read earlier results via `lookup_self`; e.g. `java_common` aggregates the `internal_value.java_common` of the java/kotlin/scala results.
  4. `_merge_target_info` (`:85-127`):
     * if no module produced a value for a field, **no info file** is written (filegroups etc. produce none);
     * otherwise `info[field] = result.value` and `info["deps"] = serialized dependency list`;
     * the non-source files of `srcs` are added to the `intellij-build` output group;
     * then `ide_info.write`.

     Analysis-test targets are skipped.
  5. `_merge_dependencies` (`:28-53`): merge the **outputs** (output groups) of every dependency in every attribute, plus toolchains. The output groups are therefore **transitive**: requesting `intellij-info` on a top-level target yields the info files of the whole transitive closure.
* Dependencies (`IA/common/dependencies.bzl`): `Dependency.DependencyType` is `COMPILE_TIME=0, RUNTIME=1, TOOLCHAIN=2, EXPORTED_COMPILE_TIME=3, TOOL=4`. Attributes per module:
  * generic: `deps` = compile;
  * java: `jars`, `_jvm`, `runtime_jdk` = compile; `exports` = exported; `runtime_deps` = runtime; `_java_toolchain` = toolchain;
  * kotlin: `associates` = compile; `exports` = exported; `resource_jars` = runtime;
  * go: `embed` = compile;
  * genrule: `tools` = tool.

  Only deps that carry `IntelliJInfo` count. A plain source file label is not a dep.
* **Target key** (`IA/common/common.bzl:149-158`):
  * `label` is `str(label)`, with the `@@`/`@` prefix stripped for the main repo; external repos stay as `@@canonical//pkg:name`;
  * `configuration` is `ctx.configuration.short_id`, or `00000f1`, or `00000f2` for exec configs (detected by `-exec` in `genfiles_dir.path`);
  * `aspect_ids` are the non-intellij aspect ids. For example a `java_proto_library` aspect gives a second key for the same proto label.

### 6.3 Output groups (`IA/common/output_groups.bzl`)

| group | content | requested when |
|---|---|---|
| `intellij-info` | the `*.intellij-info.txt` files (transitive) | always |
| `intellij-build` | generated files needed for indexing: class/ijar/source jars of JVM targets, jdeps copies, generated `srcs`, Kotlin stdlib jars and compiler-plugin classpath, Python runfiles for generated-only targets, JVM resources, Go sources | `build=true` ("Build & Resync") |
| `intellij-sync` | plain source files | registry `bazel.sync.request.sources` (default **false**) |
| `intellij-debug`, `intellij-cc-tools` | C++ debug | debug aspect |

`from_files` puts source files into `intellij-sync` and generated files into `intellij-build` (`:36-40`).

### 6.4 Info file naming and writing (`IA/common/ide_info.bzl`)

* The file is `<abs(hash(label,config,aspect_ids,intellij_aspect_ids))>.<target-name-basename[:200]>.intellij-info.txt`, declared in the target's package output dir (`ctx.actions.declare_file`), e.g. `bazel-out/darwin_arm64-fastbuild/bin/foo/123456.lib.intellij-info.txt` (`:62-73`).
* Content: `proto.encode_text(struct(**info))`, where `info` is the module fields plus common fields (`:29-60`):
  * `build_file_artifact_location` (root = `ctx.label.workspace_root`, relative = `<pkg>/BUILD`; **always `BUILD`, even when the file is `BUILD.bazel`**);
  * `features`, `kind` (rule class), `tags`, `key`, `workspace_name`, `generator_name`, `testonly`, `env_inherit`, `env` (make-variable expanded);
  * **`srcs`**: every file of the `srcs` attribute, source and generated.
* Hirschgarten reads it with `com.intellij.aspect.lib.readTargetFromFile` (`IA/sdk/lib/readtarget.kt`): protobuf `TextFormat` with unknown fields allowed.

### 6.5 Output schema (`IA/sdk/proto/ide_info.proto`, `common.proto`)

```
ArtifactLocation { relative_path=2; is_source=3; root_path=4; is_external=5 }
  // root_path: "" for main-repo sources; "external/<repo>" or "../<repo>" for external sources;
  // "bazel-out/<cfg>/bin" (+ "/external/<repo>") for generated files.  (artifact_location.bzl:30-78)
TargetIdeInfo {
  kind=1; key=2 TargetKey{label=1, aspect_ids=3, configuration=4}; build_file_artifact_location=3;
  deps=4 repeated Dependency{target=1 TargetKey, dependency_type=2};
  srcs=50; tags=5; features=6; test_info=7{size}; workspace_name=100; testonly=101; generator_name=1500;
  env=70 map; env_inherit=80; executable_info=93{executable_file, runfiles_manifest};
  c_ide_info=120; foreign_cc=123; c_toolchain_ide_info=121; py_ide_info=130;
  python_target_info=131 { interpreter=1 AL; interpreter_path=8; version=2; imports=3; generated_sources=5; main=6; main_module=7 }
  jvm_target_info=182 { jvm_flags=7; main_class=8; args=9; resource_strip_prefix=13; test_class=14; resources=60 }
  java_provider=180 { full_compile_jars=1; has_api_generating_plugins=2 }
  java_toolchain_info=181 { source_version=1; target_version=2; java_home_path=6; boot_classpath_java_home_path=7; is_exec_config=5 }
  java_common=183 { javac_opts=1; jars=2 JvmOutputs{binary_jars=1, interface_jars=2, source_jars=3}; generated_jars=3; jdeps=4; jvm_target=1004 }
  kotlin_target_info=190 { language_version=100; api_version=200; associated_targets=301; kotlinc_opts=400;
                           stdlibs=500(depr); stdlib_jars=501 JvmOutputs; kotlinc_plugin_infos=600{plugin_jars, kotlinc_plugin_options{plugin_id, option_value}};
                           module_name=700; exported_compiler_plugin_targets=602 }
  scala_target_info=195 { scalac_opts; compiler_classpath; scalatest_classpath_targets }
  protobuf_target_info=200 { source_mappings{import_path, proto_file} }
  go_target_info=210 { import_path=1; sdk_home_path=2 AL (the `go` binary); sources=6; embed=7 TargetKey }
  extra_rule=220 { is_extra }
}
```

An example (textproto of a `java_library` in the main repo; field order is not significant; enums are encoded as ints because `encode_enum` drops 0):
```
build_file_artifact_location { is_source: true relative_path: "app/BUILD" root_path: "" }
deps { target { label: "//lib:util" configuration: "a1b2c3d" } }
deps { dependency_type: 3 target { label: "@@rules_jvm_external++maven+maven//:com_google_guava_guava" configuration: "a1b2c3d" } }
deps { dependency_type: 2 target { label: "@@rules_java++toolchains+local_jdk//:jdk" configuration: "e4f5a6b" } }
java_common { jvm_target: true javac_opts: "-source" ...
  jars { binary_jars { relative_path: "app/libapp.jar" root_path: "bazel-out/darwin_arm64-fastbuild/bin" }
         interface_jars { relative_path: "app/libapp-hjar.jar" root_path: "bazel-out/darwin_arm64-fastbuild/bin" }
         source_jars { relative_path: "app/libapp-src.jar" root_path: "bazel-out/darwin_arm64-fastbuild/bin" } }
  jdeps { relative_path: "app/libapp.jdeps.intellij-generated-123" root_path: "bazel-out/.../bin" } }
java_provider { full_compile_jars {...} }
jvm_target_info { main_class: "" resources {...} }
key { configuration: "a1b2c3d" label: "//app:app" }
kind: "java_library"
srcs { is_source: true relative_path: "app/src/com/x/Main.java" root_path: "" }
tags: "manual"  testonly: false  workspace_name: "_main"
```

### 6.6 Per-language module logic (summaries)

* **java_info** (`IA/modules/java_info.bzl:155-211`). Applies to targets with `JavaInfo`. Targets of `java_binary`/`java_test`/`java_plugin` without the provider still get deps and are marked.
  * `jars` = `JavaInfo.java_outputs[]` → {class_jar, compile_jar (ijar/hjar), source_jars}.
  * `generated_jars` = the annotation-processing outputs `generated_class_jar`/`generated_source_jar`.
  * `full_compile_jars` = `JavaInfo.full_compile_jars`.
  * `javac_opts` come from `compilation_info.javac_options` (make-variable expanded) plus `--add-opens`, falling back to the `javacopts`/`add_exports`/`add_opens` attrs.
  * `jdeps`: each `java_output.jdeps` is **copied** to `<name>.intellij-generated-<hash>` (`_get_jdeps`, `:133-153`), so the file is materialized even with in-memory jdeps or remote execution.
  * `has_api_generating_plugins` comes from `JavaPluginInfo`.
* **kotlin_info** (`IA/modules/kotlin_info.bzl:261-324`). Applies to targets with `KtJvmInfo`.
  * jars come from `KtJvmInfo.outputs.jars`.
  * Annotation-processing / KSP generated jars come from `annotation_processing.{class_jar,source_jar}`, `additional_generated_source_jars` and `all_output_jars`.
  * `kotlinc_opts` = `kotlinc_options_to_flags(target kotlinc_opts or toolchain opts)`, with the toolchain `jvm_target` injected; javac opts likewise.
  * `associated_targets` (`associates` plus their exports).
  * Compiler plugins are direct `plugins` plus deps' `exported_compiler_plugins` → plugin jars + `-P plugin:<id>:<value>` options.
  * `stdlib_jars` come from the toolchain's `jvm_stdlibs` JavaInfo.
  * `module_name`.
* **jvm_info** (`IA/modules/jvm_info.bzl`). Runs only when a JVM module produced a result.
  * Fields: `args`, `main_class`, `test_class`, `jvm_flags`.
  * `resource_strip_prefix` is a string, or for rules_kotlin a Target whose name is used.
  * `resources` = files of the `resources` attr (or `files` for `*_resources` rules).
* **java_common_info**: concatenates `javac_opts`, `jars`, `generated_jars` and `jdeps` from java/kotlin/scala, and ORs `jvm_target`.
* **java_toolchain_info**: on `JavaToolchainInfo` targets, records `source_version`, `target_version`, `java_home_path` (`java_runtime.java_home`), `_bootclasspath_info._system_path` and `is_exec_config`. These targets are reached through toolchain deps.
* **python_info** (`IA/modules/python_info.bzl:47-128`). Applies to targets with `PyInfo`.
  * `imports` = the `imports` attribute, **relative to the package dir**.
  * If the target has **no `srcs` files** (e.g. a generated/wheel library), `PyInfo.imports` (`<workspace>/<pkg>/<import>`) is remapped back to attr form, and every `default_runfiles` file becomes a `generated_sources` entry (also in `intellij-build`).
  * `version`, `interpreter`, `interpreter_path` come from the Python toolchain's `py3_runtime`.
  * `main`, `main_module`.
* **go_info** (`IA/modules/go_info.bzl:87-122`). Applies to the go rule kinds (`go_library/binary/test/source/proto_library/wrap_cc/…`, `gazelle_binary`), or any target with an `OutputGroupInfo.go_generated_srcs`.
  * `sources`: `srcs` files; `go_wrap_cc` outputs; `go_generated_srcs`.
  * `import_path`: the `importpath` attr, or the legacy `_go_prefix` + pkg + name (`:66-80`).
  * `sdk_home_path` = the `go` binary of the SDK (the SDK home is two dirs up).
  * `embed` = keys of embedded targets.
* **extra_rules_info**: marks `sh_binary`, `sh_library`, `genrule` and `intellij_plugin_*` so they get an info file.
* **run_info**: `executable_info` for non-exec targets that have `files_to_run.executable`.
* **test_info**: `size` for `*_test` kinds.

**Recommended change for the Rust port:** in the vendored copy of `IA/common/ide_info.bzl:71`, replace `proto.encode_text(struct(**info))` with `json.encode(struct(**info))`. Starlark `json.encode` handles structs, lists, dicts and ints. Field names are the proto snake_case names, and enums are ints.

---

## 7. The sync build

### 7.1 Command line

Assembled by `BazelRunner.buildBazelCommand` (`BE/bazelrunner/BazelRunner.kt:123-158`) and `BazelCommand.Build.buildExecutionDescriptor` (`BE/bazelrunner/BazelCommand.kt:156-174`). In order:
```
<bazel> build
  --tool_tag=bazelbsp:3.2.0                                   (BazelCommand.options init; Constants.NAME/VERSION)
  --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect      (BazelBspAspectsManager.kt:184-192)
  --output_groups=intellij-info[,intellij-sync][,intellij-build]   (ProjectResolver.kt:206-212)
  --keep_going --norun_validations --skip_incompatible_explicit_targets
  [--build_manual_tests]                                       (allow_manual_targets_sync)
  <sync_flags...>
  [--remote_download_outputs=toplevel]                         (only if effective value was "minimal")
  --build_tag_filters=<existing,>-no-ide
  --curses=no --color=yes --noprogress_in_terminal_title       (or --curses=yes --color=yes with PTY)
  <build_flags...>
  --build_event_binary_file=<tmp>/bazel-bep-outputXXXX --build_event_binary_file_upload_mode=wait_for_upload_complete --bes_outerr_buffer_size=10   (BazelCommand.useBes :102-111)
  --target_pattern_file=<IDE temp>/targets-XXXX               (one line per pattern; excludes as "-pattern")
```

* **Empty build trick** (`BazelBspAspectsManager.fetchFilesFromOutputGroups`, `:198-218`). The same command is run **first with no targets**, and the BEP `OptionsParsed.cmd_line` is read. This learns the effective `--build_tag_filters` and `--remote_download_outputs` after `.bazelrc` expansion. The empty run also surfaces Bazel's "discarding analysis cache" warning for telemetry.
* **Build & Resync** = `ProjectSyncScope.Full(build=true)` (`HG/intellij.bazel.core/.../action/registered/BazelSyncActions.kt:25-31`). It adds the `intellij-build` group, so jars and generated sources are actually built and downloaded. Plain **Resync** (`build=false`) only builds the info files. Their cheap actions are the jdeps copies and the text writes; analysis still runs, but the compilation of the project's own sources does not.

### 7.2 Sharding

`ProjectResolver.buildProjectWithAspect`, `:196-308`. With `shard_sync: true`:
* `BazelBuildTargetSharder.expandAndShardTargets` (`BE/server/sync/sharding/*`) works per approach:
  * `query_and_shard`: `bazel query '"//a/..." + "//b:c" - "//x/..."' --output=label --keep_going`, wrapped in `attr("tags","^((?!manual).)*$", …)` unless manual targets are allowed (`BazelCommand.kt:262-291`);
  * `expand_and_shard`: walks package directories, then the same query;
  * `shard_only`: no query.
* Shards have `min(target_shard_size, 10000)` targets each.
* Per shard: optionally `bazel shutdown` first (registry `bazel.shutdown.before.shard.build`, default true), then the build.
* On OOM (exit 33) the shard is halved and retried.
* BEP named-set ids are prefixed with the shard number (`BepOutput.renameNamedSets`) and the results are merged.
* With phased sync, the first phase's target list is reused (`allTargets`).

### 7.3 Exit status

`CM/commons/BazelStatus.kt`:

| exit code | status |
|---|---|
| 0, 3 (partial with keep_going), 4 (no tests) | SUCCESS |
| 1 | BUILD_ERROR |
| 2 | BAD_COMMAND_LINE_ARGUMENTS |
| 8 | CANCEL |
| 33 | OOM_ERROR |
| anything else | FATAL_ERROR |

The BEP `Finished.exit_code` takes precedence over the process exit code (`ExecuteService.kt:102`). A failed sync build still produces a usable (partial) project:
* `SyncWorkspaceUpdater.kt:30-47`: an error with zero targets is FATAL and the previous snapshot is kept;
* an error with some targets is PARTIAL.

### 7.4 After the build

`ProjectResolver.resolve`, `:69-96`:
* `bazel config --dump_all --output=json` (plus build_flags). Its `CoreOptions` give `cpu`/`compilation_mode`/`platform_suffix` names for configuration ids (`configuration.kt:82-100`). On failure the BEP `Configuration` events are used instead.
* The info file paths and the root targets are taken from the BEP output.

---

## 8. BEP handling

* **Reading** (`BE/server/sync/ExecuteService.kt:61-117`, `BE/server/bep/BepReader.kt`, `BE/server/bsp/utils/DelimitedMessageStream.kt`):
  * A temp file is passed via `--build_event_binary_file`.
  * A coroutine **tails the file while bazel runs**: varint-length-delimited `BuildEvent` protos, polled every 10 ms with a 30 s per-message timeout. It stops once bazel has exited and no bytes remain.
  * The schema is `HG/protobuf/src/proto/java/com/google/devtools/build/lib/buildeventstream/proto/build_event_stream.proto`.
* **Events used** (`BE/server/bep/BepServer.kt:113-131`):
  * `started`: resets state; `build_tool_version`; server pid (used to kill the server on cancel).
  * `options_parsed.cmd_line`: the effective options.
  * `progress.stderr`/`stdout`: progress `[n / m]` parsing (`BuildProgressParser`) and analysis-cache-discard detection.
  * `named_set_of_files` (`fetchNamedSet`, `:240-264`): stores `id → (files filtered to *.intellij-info.txt, child set ids)`. A file's path is `execRoot / path_prefix… / name` (`resolveOutput`; external prefixes resolve to `output_base`).
  * `completed` (TargetComplete, `consumeCompletedEvent`, `:472-511`):
    * `rootTargets += key(label, configuration, aspect ids minus intellij ones)`;
    * the `intellij-info` output group's `file_sets` ids go into `infoOutputGroupFileSets` (`BepOutputBuilder.storeTargetOutputGroups`, `:27-32`).

    Note: when an aspect is used, Bazel emits TargetComplete for the target **and** for the target+aspect (`id.target_completed.aspect` set). Both are consumed.
  * `configuration`: id → mnemonic/platform/cpu/is_tool.
  * `action` (ActionExecuted) → diagnostics (§11).
  * `aborted` → diagnostics.
  * `finished` → build status and the overall diagnostic.
* **Collecting info files** (`BepOutput.filesByInfoOutputGroup`, `BE/server/bep/BepOutput.kt:24-46`): BFS over the named-set DAG from all root file-set ids, taking the union of the files.

**For the Rust port:** `--build_event_json_file=<path>` writes NDJSON with proto3-JSON camelCase fields, which is much easier to read:
* `id.namedSet.id`, `namedSetOfFiles.files[].{name,uri,pathPrefix[]}`, `namedSetOfFiles.fileSets[].id`;
* `id.targetCompleted.{label,aspect,configuration.id}`, `completed.outputGroup[].{name,fileSets[].id,incomplete}`;
* `optionsParsed.cmdLine[]`, `finished.exitCode.{code,name}`;
* `id.actionCompleted.{label,primaryOutput}`, `action.{success,stderr.uri}`;
* `aborted.{reason,description}`, `started.buildToolVersion`.

Use `--build_event_json_file_upload_mode=wait_for_upload_complete`, so the file is complete when bazel exits. Reading after exit is simpler than tailing.

---

## 9. Mapping aspect output to the project model

### 9.1 Artifact paths

`CM/commons/BazelPathsResolver.kt:56-99` (`resolve(ArtifactLocation, localRepos)`):
1. If `root_path` starts with `external/` or `../` and the repo (segment 1) is a **local repo** (`local_path_override`), rewrite to `<local path>/<relative_path>` in the source tree.
2. A `relative_path` starting with `/` that exists is used as-is.
3. `is_source` and not external: `workspaceRoot / relative_path`.
4. `root_path` starting with `external/`: `output_base / root_path / relative_path`.
5. Otherwise (generated): `execution_root / root_path / relative_path`. A path starting with `external` goes under `output_base`.

`OutputLocationParserWithoutHardlink` (`CM/../bsp/protocol/OutputLocationParserWithoutHardlink.kt`) turns locations into a typed `OutputLocation`:
* `Workspace(rel)`
* `Output(root under bazel-out, rel)`
* `External(repo, rel, siblingLayout)`
* `Host(abs)`

It also strips `/proc/self/cwd` and parses execroot strings such as `java_home_path` and `interpreter_path`.

Hirschgarten hard-links outputs (jars, generated sources) into an IDE cache, because Bazel can GC them under `--remote_download_minimal` (`CM/sync/BazelOutFileHardLinks.kt`).

### 9.2 Generic target

`AspectBazelProjectMapper.createWorkspaceTarget`, `BE/sync/workspace/mapper/AspectBazelProjectMapper.kt:70-130`:
* `BuildTarget(info{key, kind, generatorName, testonly, tags, workspaceName}, dependencies, sources, resources, data)`:
  * `dependencies` = `deps[]` mapped to `DependencyLabel(key, COMPILE|EXPORTED_COMPILE_TIME|RUNTIME|TOOLCHAIN)` (`CM/label/DependencyLabel.kt:42-51`);
  * `sources` = `srcs` that **exist on disk**; missing generated sources are kept as `MissingGeneratedSources`;
  * `resources` = `jvm_target_info.resources`;
  * `data` = language plugin data.
* Kind and languages (`inferTargetKind`, `:210-226`):
  * the rule name is looked up in the `TargetKindProvider` tables, else guessed: `*_test`/`*test_suite` → TEST, `*_binary` → BINARY, else LIBRARY;
  * an `executable_info` promotes a library to BINARY;
  * languages are added per plugin (`java_common.jvm_target` → Java, `kotlin_target_info` → Kotlin, `python_target_info` → Python, `go_target_info` → Go).
* **Root targets** = the BEP TargetComplete keys. Macro-generated targets referenced via an alias are linked through `generator_name` (`WorkspaceTargetGraph.kt:329-380`).
* **Which targets are imported**: BFS from the root targets up to `import_depth` (`findAllTargetsAtDepth`, `:209-266`):
  * the edges are compile + exported deps; all deps when depth < 0;
  * "relaxed" expansion matches deps by (label, configuration) and ignores aspect ids.

### 9.3 JVM (Java/Kotlin/Scala)

`HG/java/intellij.bazel.java.sync/src/workspace/...`:

* **Language data** (`sync/java/JavaLanguagePlugin.kt`, `JvmBuildTarget`):
  * javacOpts; binary/interface/source jars; generated jars;
  * jdeps jars: the `deps.proto` `Dependencies` from each jdeps file, keeping `EXPLICIT`/`IMPLICIT` entries;
  * main/test class, jvm flags, args, env;
  * `resource_strip_prefix`;
  * strict-deps mode: ERROR for pure Java, WARNING when mixed with Kotlin/Scala;
  * plus `JavaToolchainData` (source/target version, java_home) and `JavaProviderData`.
* **Kotlin** (`sync/kotlin/KotlinLanguagePlugin.kt`): languageVersion, apiVersion, associates, moduleName, `kotlincOptions` (= kotlinc_opts + `-Xplugin=<abs jar>` + `-P plugin:id:value`), stdlib jars, inferred `-sources.jar` siblings, KSP source jars (`*ksp-gensrc.jar`).
* **Modules vs libraries** (`importer/JvmBuildTargetResolver.kt`, `JvmImportPlan.kt`, `DependencyBuilder.kt`):
  * Every imported target with a JVM kind becomes **a module**. The name comes from the `ide-module-name=<n>` tag, then an explicit rules_kotlin `module_name`, then the default naming.
  * A dependency on a target that is **not** imported becomes a **library** made from that target's jars: class jars (`binary_jars`), ijars, source jars. `empty.jar`-only targets are skipped. Maven coordinates come from tags or the jar path.
  * Imported targets also get output-jar libraries when they:
    * have only non-JVM sources,
    * are an unknown rule kind without sources,
    * or have API-generating plugins.
  * Annotation-processor output becomes a `<label>_generated` library.
  * The Kotlin stdlib becomes one library per toolchain (`rules_kotlin_kotlin-stdlibs[-<cfg>]`).
  * Jars that appear only in jdeps (injected by rules) become extra libraries, minus jars already reachable transitively.
  * **All module and library deps are marked exported** (`DependencyBuilder.export()`), to mimic Bazel's transitive classpath.
  * `java_proto_library` deps are treated as exported.
  * Duplicates of the same (label, config) that differ only in aspect ids (e.g. proto + java aspect) are merged (`WorkspaceTargetMerger`).
  * A jar that a source module produces is replaced by a module dep ("library shadowing").
* **Source roots** (`importer/SourceRootBuilder.kt`, `JavaSourceRootMerger.kt`):
  * Start with **one source root per source file**, `packagePrefix=""`, with `packageMatchesDirectory=false` for plain files. The root type is test if the target is a test (`testonly` or test rule type) or matches `test_sources`.
  * Then (registry `bazel.merge.source.roots`, default **true**) merge them into directory roots where that is unambiguous:
    * use the conventional rules_java root (`BazelConventionalRoots.javaRootIndex`: first `java`/`javatests`/`src`/`testsrc` segment, with Maven `src/{main,test}/{java,resources}` handling, a copy of `rules_java` `_java_segments`);
    * otherwise use the deepest common directory under the package;
    * never merge into a directory that contains foreign JVM sources, a BUILD file, resources, or files shared by several targets;
    * a generated file is merged only into its parent dir.
  * The content root is the parent dir of each source root.
  * Package names can be read cheaply with `JvmPackageNameParser` (regex `^\s*package\s+([\p{L}0-9_.]+)`).
* **JDK**: from the `java_toolchain_info.java_home_path` of the toolchain deps (`JdkResolver`).
* **Language level**: `-target`/`--target`/`--release` in javacopts, else the toolchain `source_version`.

### 9.4 Python

`HG/python/backend/src/BazelPythonWorkspaceImporter.kt`, `sync/PythonLanguagePlugin.kt`, `PythonImportUtils.kt`:

* **One module per Python target** within `import_depth`.
* **Source roots** (`computeSourceRootPaths`):
  * For each `imports` entry, the path is `<repo root>/<package>/<import>`, normalized. It is also tried under `bazel-bin` (or `bazel-bin/external/<repo>`) for generated code, and kept only if it is a directory.
  * Every source or generated file not under those roots becomes a single-file root.
  * External (non-local) repos get no import roots.
* **External deps**: sources of non-local external Python targets are grouped into their nearest `site-packages` dir and become **libraries**, one per external target.
* **Interpreter**: `interpreter_path`, or the `interpreter` artifact of the first target that has one, becomes a Python SDK.
* For a generated `.py`, a sibling `.pyi` is preferred.

### 9.5 Go

`HG/golang/intellij.bazel.golang.backend/src/sync/GoWorkspaceImporter.kt`, `GoLanguagePlugin.kt`:
* One synthetic module (`GO_WORKSPACE_MODULE_NAME`) whose **content roots** are the parent dirs of all in-workspace Go sources.
* `BazelGoPackageEntity` per **import path**: the targets sharing an `importpath` are merged (`go_test` with `embed` inherits the embedded library's import path), with their sources and the import paths of their direct deps.
* External sources become a synthetic library (`GoExternalLibraryManager`).
* The SDK is `dirname(dirname(sdk_home_path))`.

### 9.6 Partial and incremental sync

`BE/sync/SyncWorkspaceUpdater.kt`, `CM/sync/ProjectSyncScope.kt`:

* **Scopes:**
  * `Full(build, phased)`
  * `Targets(patterns, build)`: an additive merge; removals are not handled.
  * `Files(files, build)`: promoted by `effectiveScope` (`:122-153`).
* **File classification** (`SyncFileClassifier.kt:79-109`):
  * Full resync for `MODULE.bazel`/`.lock`/`REPO.bazel`, `WORKSPACE*`, `.bazelproject`, `.bazelrc`/`.bazelignore`/`.bazelversion`/`.bazeliskrc`, or a `.bzl` outside known repos.
  * `BUILD(.bazel)`: the pattern `//pkg:all`.
  * A directory: `//dir/...`.
  * A source file: its file label (`//pkg:rel/path`, using the nearest enclosing BUILD), then the owning targets via `bazel query 'same_pkg_direct_rdeps("//p:f" + …)' --output=streamed_proto --consistent_labels=true --keep_going`. The owners are rule targets whose non-`nodep` label attrs mention the file (`FileToTargetQuery.kt:20-87`).
  * A `.bzl` file: `bazel query 'rbuildfiles("a/b.bzl",…)' --universe_scope=//...:*,@@repo//...:* --order_output=no --consistent_labels=true --output=label --keep_going`, each result BUILD becoming `<pkg>:all` (`BuildfilesQuery.kt:26-63`).
* **Partial resolve**: the same aspect build with only those patterns, then `WorkspaceSnapshotBuilder.merge(previous, incomplete)`, where the newer snapshot wins per key (`snapshot/WorkspaceSnapshotBuilder.kt:70-122`). The TODO in `SyncWorkspaceUpdater.kt:54-59` notes that BEP still returns the full transitive closure, so all info files are re-read.
* **Phased sync** (opt-in, `docs/guides/phased_sync.md`):
  * Phase 1: `bazel query <targets…> --output=streamed_proto --keep_going` (`FirstPhaseProjectResolver.kt:23-50`). Mapping (`PhasedBazelProjectMapper.kt`): deps from the attrs `deps, jars, exports, associates, proc_macro_deps, runtime_deps`; sources = `srcs` labels converted `//a/b:c.java` → `a/b/c.java` if the file exists (following `filegroup`-like deps); resources likewise; `manual` and `no-ide` targets are skipped unless allowed.
  * Phase 2: the aspect sync, reusing phase 1's target list for sharding.
* **Persistence**: snapshots are stored in an MVStore (`BE/sync/workspace/persistence/mvstore/*`), so the next IDE start skips sync.

---

## 10. Pre/post-sync steps

The full order is in `BE/sync/task/ProjectSyncTask.kt:249-471`:
1. Save documents; delete `.bazelbsp/synthetic_targets/*`.
2. Pre-sync hooks: validate the project view, run `gazelle_target`.
3. `bazel info` (cached per connection).
4. Repo mapping (§5.1); this runs only for full syncs and the first phase.
5. Rule sets and aspect deploy (§5–6).
6. The build or builds (§7).
7. `bazel config` (§7.4).
8. Read the info files in parallel, then map them (§9.2).
9. `extendRepoMapping` (`show_repo` for newly seen canonical repos).
10. Snapshot.
11. VFS refresh.
12. Language importers (Java, Python, Go, …).
13. Sync hooks: directories, index section, run-config import, protobuf.
14. Apply the workspace model.
15. Post-sync hooks.

---

## 11. Build and error reporting

* **Build** (`HG/intellij.bazel.core/src/org/jetbrains/bazel/server/tasks/BuildTargetTask.kt:117-130` (`DefaultBuildTargetTask`)): `bazel build --tool_tag… <debug_flags if debug> --keep_going --curses… --color=yes <build_flags> <BEP flags> --target_pattern_file=…` through `ExecuteService.compile` (`ExecuteService.kt:139-146`, `build` `:233-249`). There is no aspect here.
* **Build & Resync**: see §7.1.
* **Diagnostics from BEP** (`BepServer.kt`):
  * `ActionExecuted` (`consumeActionCompletedEvent`, `:406-443`): read `action.stderr` (a `file://` URI read from disk, or inline `contents`), strip ANSI, and run `DiagnosticsService.extractDiagnostics(lines, label)`.
    * During **sync**, errors are demoted to warnings (`:461-463`).
    * If nothing parses and the action failed, the plugin emits `"<label>: action failure for <primaryOutput>\n<stderr>"`.
  * `Aborted` (`:526-556`): reasons `NO_ANALYZE`, `NO_BUILD`, `SKIPPED` are ignored; `REMOTE_ENVIRONMENT_FAILURE`, `INCOMPLETE` become warnings.
    * Without a description, the event is grouped by root cause (child `unconfiguredLabel`) and reported at `Finished`.
    * During sync, a failing *pattern* gives a warning plus advice to fix the project view.
  * `Finished` (`:361-392`): a non-success gives the diagnostic `"Build result: <NAME> (<code>)\n<failureDetail>"`, which is a warning in sync and an error otherwise.
* **Parsers** (`BE/server/diagnostics/`), tried in order on the action stderr lines; the first parser that consumes a line wins:
  * `CompilerDiagnosticParser`:
    * header regex `^((?:[a-zA-z]:[\/\\])?[^:\r\n]+):(\d+)(?::(\d+))?: ([a-zA-Z ]+): (.*)$` (path, line, optional column, level, message);
    * continuation lines are indented lines or a `^` marker line, or up to 30 lines until a `^` marker;
    * the column comes from the `^` position if missing;
    * level `warning` → WARNING, anything else → ERROR.

    This covers javac, kotlinc, gcc/clang and Go errors. Example: `server/Foo.kt:12:18: error: type mismatch`.
  * `IntelliJRunnerOutputParser`, `Scala3CompilerDiagnosticParser`: tool-specific.
  * `AllCatchParser`: skips the line.
  * Paths are made absolute against the **workspace root** (`DiagnosticsService.mapDiagnostics`, `:25-34`). Execroot-relative paths for main-repo sources equal workspace-relative ones.
  * If nothing parsed and `onlyFromParsedOutput` is false, the whole output becomes one diagnostic.
  * `BazelOutputMessageParser`, for Bazel's own console output (used on `bazel mod graph` stderr): lines `^(?:\(\d\d:\d\d:\d\d\)\s)?ERROR:\s*(.*)$` plus following non-ERROR lines. A location comes from `<path>:<line>:<col>: msg` or `File "<path>", line N, column M`.
* Test results come from BEP `TestResult` → `test.xml` (`run/testResults/TestXmlParser.kt`). They are not needed for sync.

---

## 12. Bazel commands used (complete list)

| Purpose | Command | Where |
|---|---|---|
| info | `bazel info release execution_root output_base workspace bazel-bin starlark-semantics` | `BazelInfoResolver.kt:26-43` |
| repo mapping | `bazel mod dump_repo_mapping "" [<canonical>...]` | `ModuleResolver.getRepoMappings` |
| module graph | `bazel mod graph --output=json` | `BazelExternalRulesetsQuery.kt:194-204` |
| repo definitions | `bazel mod show_repo [--output=streamed_jsonproto] [--all_repos] <names>` | `ModuleResolver.resolveOneModuleBatch` |
| WORKSPACE rule sets | `bazel query //external:* --output=streamed_jsonproto --order_output=no --proto:output_rule_attrs=name,generator_function` | `BazelExternalRulesetsQuery.kt:101-123` |
| sync (aspect) | `bazel build … --aspects=… --output_groups=…` (twice: empty, then real) | `BazelBspAspectsManager.fetchFilesFromOutputGroups` |
| configurations | `bazel config --dump_all --output=json` | `configuration.kt:82-100` |
| shard expansion | `bazel query '<a> + <b> - <c>' --output=label --keep_going` (+ manual filter) | `WildcardTargetExpander.queryIndividualTargets` |
| shard memory | `bazel shutdown` | `ProjectResolver.runBazelShutDown` |
| phased sync | `bazel query <targets> --output=streamed_proto --keep_going` | `FirstPhaseProjectResolver.kt` |
| partial sync | `bazel query 'same_pkg_direct_rdeps(...)' --output=streamed_proto --consistent_labels=true`; `bazel query 'rbuildfiles(...)' --universe_scope=… --output=label` | `FileToTargetQuery.kt`, `BuildfilesQuery.kt` |
| content roots | `bazel query 'buildfiles(set(<patterns>))'` | `BspProjectMapper.getSubPackages` |
| build | `bazel build <targets> --keep_going` + BEP | `ExecuteService.build` |
| gazelle | `bazel run <gazelle_target>` | `RunGazelleTargetPreSyncHook` |

Query expressions longer than 8000 characters are written to `--query_file` (`BazelCommand.kt:368-391`). The build always uses `--target_pattern_file`.

---

## 13. Porting notes for OpenIDEA (Rust, WASM)

These are the relevant host APIs:
* `wit/io.wit` `interface process` (`:155-242`):
  * `run`, `run-command`, `run-captured` (capture up to 128 MiB), `start`/`start-stream` (a `child` resource with `poll`/`wait`/`kill`, at most 8 children);
  * stdout and stderr are **`string`** (UTF-8);
  * the program must be granted via the `process:<program>` capability (pinned by path + hash; the user can choose the executable in Settings).
* `wit/fs.wit`:
  * `read-file`/`read-bytes` (≤ 16 MiB), `read-dir` (≤ 4096 entries), `write-file`/`write-bytes`, `plugin-dir()`;
  * paths outside projects need `fs.read:<dir>` / `fs.write:<dir>` grants, and **symlinks are resolved before the grant check** (`plugins/README.md:400-420`).

Implications:

1. **Binary query output.** Never use `--output=streamed_proto`/`proto` with string stdout. Use:
   * `--output=label` / `label_kind` / `streamed_jsonproto` for queries;
   * `--output=json` for `mod graph` and `config`;
   * `--output=streamed_jsonproto` for `mod show_repo` on Bazel ≥ 9.
2. **BEP.** Write `--build_event_json_file` into `plugin-dir()`; no grant is needed for that dir. After bazel exits, read it with `fs.read-file`.
   * The **16 MiB cap** limits project size. A rough budget is ~60–80k file entries per BEP. Mitigations:
     * shard the build (`target_shard_size`) so each BEP stays small;
     * request only `intellij-info` (not `intellij-build`) in the build that produces the BEP;
     * or fall back to binary BEP (`--build_event_binary_file` + `read-bytes` + prost with the vendored `build_event_stream.proto`), roughly 3× more compact.
   * For live progress, use `start-stream` and parse `[n / m]` from stderr (`--curses=no`; consider `--color=no`).
3. **Reading info files.** They live under `execution_root/bazel-out/...`, which is inside `output_base`, outside the project. The `<ws>/bazel-out` symlink resolves there, so the plugin needs an `fs.read:` grant for the output-user-root:
   * Linux default: `~/.cache/bazel`.
   * macOS default: `/private/var/tmp/_bazel_<user>`. `~/` is supported, `$USER` is not, so a broader grant or a user-provided path is needed.
   * Users with `--output_user_root` must configure it.

   The same grant is needed to index external sources, jars and the Go/Python SDKs.
4. **Writing the aspect.** `.bazelbsp/**` is inside the project, so use `project.write-file` (needs `project.write`).
   * Write only when the content changed, to keep Bazel's analysis cache.
   * Suggest adding `.bazelbsp/` to `.gitignore`.
   * Check that `.bazelignore` does not list it.
5. **Target info parsing.** Patch `ide_info.bzl` to `json.encode`, then use `serde_json` with structs mirroring §6.5; all fields optional/default. Otherwise you need a protobuf **text-format** parser (e.g. `protobuf` crate text_format, or a small hand-written one).
6. **Simplified rule-set detection.** In bzlmod mode, the keys of `bazel mod dump_repo_mapping ""` are the root module's visible apparent names. Map `rules_java`, `rules_kotlin`, `rules_python`, `rules_go`, `protobuf` and `rules_cc` to their canonical values and emit `@@<canonical>` in the rewritten loads.
   * `rules_kotlin` needs `rules_java` too; get its canonical name via `bazel mod dump_repo_mapping <rules_kotlin canonical>`.
   * For Java/Python on Bazel 7, use builtin (strip the loads and inject the toolchain-type constants as in §6.1).
   * On Bazel 8, builtin is fine if autoload covers it.
   * On Bazel ≥ 9 without a direct `rules_java` dep, hirschgarten **drops Java support**. Consider looking up `rules_java` transitively instead.
   * WORKSPACE mode: honour `enabled_rules`, or run `query //external:*`.
7. **Minimal mapping, per language:**
   * *Java/Kotlin*:
     * module = workspace target with `java_common.jvm_target`; source roots = its `srcs` with `is_source`, directory-merged with `javaRootIndex` or package-declaration inference;
     * module deps = `deps` targets that are themselves workspace modules;
     * libraries = for every external dep (transitively, since everything is exported), the `java_common.jars[].{binary_jars, interface_jars, source_jars}`;
     * Kotlin extras: `kotlin_target_info.{kotlinc_opts, stdlib_jars, associated_targets}`;
     * JDK = `java_toolchain_info.java_home_path` (execroot-relative; strip `/proc/self/cwd/`).
     * Note: jars only exist after a build. Without "build", the IDE can still index sources; library jars appear after "Build & Resync", or when you add `intellij-build` to the output groups.
   * *Python*: source roots = `<repo>/<pkg>/<imports[i]>` dirs plus single files; external deps = `site-packages` dirs from external `srcs`; interpreter = `python_target_info.interpreter_path` / `interpreter`.
   * *Go*: package = `go_target_info.import_path`; files = `sources`; deps = import paths of `deps`; GOROOT = `dirname(dirname(sdk_home_path))`. Possibly simpler: `rules_go`'s `gopackagesdriver` for gopls instead of the aspect.
8. **Diagnostics.**
   * The cheapest path is `CompilerDiagnosticParser` (§11) on the build's stderr, plus `ERROR:` lines (`BazelOutputMessageParser`).
   * For per-action precision, use the BEP JSON `action` events. `stderr.uri` is a `file://` path under the output base, which needs the same `fs.read` grant.
9. **Partial sync.** For "sync this file", use `same_pkg_direct_rdeps` → patterns → the same aspect build → merge by target key (§9.6). Full resync on changes to MODULE/WORKSPACE/.bazelproject/.bazelrc.

### Open questions

* Does OpenIDEA's `project.read-file` follow the `bazel-out` symlink, or refuse it? The fs.wit docs say symlinks are resolved and then grant-checked, so most likely it needs an `fs.read` grant for the output base.
* `process` stdout is a `string`. What happens with invalid UTF-8 (lossy or error)? This matters for query/BEP if a binary format slips in.
* Can `fs.read:` grants be added dynamically after `bazel info` reports `output_base`? Settings lets the user choose the *process* executable; it is unclear whether paths can be granted the same way.
* License: intellij-aspect is Apache-2.0, so vendoring the `.bzl` files (with attribution) is fine. Hirschgarten itself is Apache-2.0 too.
