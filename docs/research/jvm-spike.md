# JVM navigation spike: kotlin-lsp `workspace.json` and jdtls `.classpath` on a Bazel workspace

Date: 2026-12-08. Spike only: no repository source was changed. Follow-up to `jvm-navigation-diagnosis.md` and
`kotlin-lsp-import.md` (read those first).

Versions:
- kotlin-lsp: standalone `kotlin-server` **v271.3588.0** (macOS arm64). It is the latest GitHub release of
  `Kotlin/kotlin-lsp`, which is what OpenIDEA's installer picks (`crates/ide-tools/src/registry.rs`, rule
  `kotlin-server-*-aarch64.sit`; `locate` finds `bin/intellij-server`).
- jdtls: **1.64.0** (`jdt-language-server-1.64.0-202612071418.tar.gz`, SHA-256 checked). It is the latest milestone,
  picked the way OpenIDEA does (`crates/ide-tools/src/sources.rs` `jdtls_latest_milestone` + `latest.txt`).
- Bazel 8.2.0, rules_java 8.11.0, rules_kotlin 2.1.3, rules_jvm_external 6.7. Sync done by `gd-cli sync` from the
  current tree, both analysis-only and with `--build`.

Servers were driven over stdio by a small Python LSP client, in the way OpenIDEA launches them:
- kotlin-lsp: `intellij-server --stdio`, with no initialization options.
- jdtls: `jdtls -data <dir>`, with the `languages/java.toml` initialization options and settings.

`$OB` below stands for the Bazel output base.

---

## 0. TL;DR

1. **kotlin-lsp + a hand-written `workspace.json` at the project root works.** All four required navigations work from
   `.kt` files:
   - (i) a Kotlin class or member from another Bazel package → the workspace `.kt` file;
   - (ii) a Java class from Kotlin → the workspace `.java` file;
   - (iii) a Maven library class → the `-sources.jar` entry, or the class file when there is no source jar;
   - (iv) the Kotlin stdlib → `kotlin-stdlib-sources.jar`. JDK classes → the JDK's `src.zip`.

   Each definition answers in 0–130 ms. Without the file, kotlin-lsp reports
   `BLOCKED noBuildSystemFound` and every definition returns `[]`. That is the user's symptom (a).
2. **The recommended shape is per-target (or per-source-directory) modules with module dependencies**, not one flat module.
   The flat module works, but it reproduces the user's problem (c) inside kotlin-lsp: with two versions of a library, the
   first one in dependency order wins for every file. Per-target modules resolve each file against its own target's
   versions. They also give correct test/main scoping and `internal` visibility through `associates`.
3. **Own-target output jars:**
   - Leave them out of `workspace.json`. They duplicate module sources. On the fixture the module sources still won, but
     the jars are useless there.
   - Keep the Kotlin ones in `.classpath`. They are jdtls's only route from Java into Kotlin; without them
     `ServerBase cannot be resolved`.
   - In jdtls they do not hijack Java navigation. `src` entries come first, and a Java class in a mixed target still opens
     the workspace `.java` file, not the copy in `agent.abi.jar`.
4. **Duplicate library versions in `.classpath`: the first entry wins in jdtls.** The writer sorts by label, so
   `@maven//…` always beats `@maven_teamcity//…`, even for files whose target compiles against the other version. This
   is verified by swapping the order.
5. **Reload:**
   - kotlin-lsp re-imports by itself, in under 1 s, when an existing `workspace.json` that it already imported changes.
   - It does **not** notice a `workspace.json` created after it started with "no build system". In that case
     `intellij/reloadWorkspace` (params `{"initializationOptions": {}}`) imports it in about 0.5 s. Indexing follows,
     about 10 s cold, and only then do definitions resolve.
6. **(b) root cause:** "No language server available" means that no server attached to the document reached *Ready* within
   10 s (`START_WAIT`). For a `.java` file in a Bazel root this is jdtls not running: not installed, refused to launch, or
   still starting. A notable cause: **jdtls ≥ 1.63 needs Java 25** to run, and OpenIDEA sets a launch error when the
   JDK it picks is older. A `.java` file outside jdtls's source roots does **not** produce the message; it gets jdtls
   with errors instead (§6).
7. **(c) root cause:**
   - The source-root derivation is correct for conventional layouts. On the fixture, `java_library` with
     `src/main/java`, `java/`, and mixed `kt_jvm_library` with `src/main/java` + `src/main/kotlin` all produce Java roots.
   - So "no Java roots at all" means that no *imported* JVM module had `.java` workspace sources. The code paths that do
     that are in §7. One of them is a new bug: a module whose root lies in a project-view-excluded directory vanishes
     completely, with neither a root nor a jar.
   - The output jars and the mixed versions are by design (`module_needs_output_jar`, one flat Eclipse project sorted by
     label).

---

## 1. Setup

Scratch workspace: a copy of `fixtures/ws-multilang` with only `java/` and `kotlin/` kept. Python, Go and C++ were
removed from `MODULE.bazel`. Packages that mirror the report were added:

| Package | Target | Notes |
|---|---|---|
| `shared/spi` | `java_library` `shared-spi` | `src/main/java/com/acme/spi/Spi.java`; guava from `@maven` |
| `plugins/server-base` | `kt_jvm_library` `server-base`, `kt_jvm_test` `server-baseTest` (`associates`) | `src/main/kotlin`, `src/test/kotlin`; deps `//kotlin:library`, `//shared/spi`, `@maven` guava |
| `plugins/agent` | `kt_jvm_library` `agent` with **mixed** `.kt` (`src/main/kotlin`) and `.java` (`src/main/java`) | deps `server-base`, `@maven_teamcity//:com_google_guava_guava` (33.4.8-android, no sources), `@maven_teamcity//:org_jetbrains_kotlin_kotlin_stdlib` (2.2.0) |
| `tools/javaonly` | `java_library` | Java → Kotlin (`ServerBase`), Java → Java (`Spi`, `Lib`), Java → Java in a mixed target (`AgentJava`), guava |

There are two `rules_jvm_external` repos. `maven` has `fetch_sources = True` with guava 32.0.1-jre and junit 4.13.2.
`maven_teamcity` has `fetch_sources = False` with guava 33.4.8-android and kotlin-stdlib 2.2.0.

The generated `.classpath` (analysis-only sync) reproduces the report's shape:
- `*.abi.jar` of every Kotlin target, tests included (`server-baseTest.abi.jar`), with `-sources.jar`;
- `header_*.jar` of both Maven repos;
- `maven_teamcity` entries without `sourcepath`;
- rules_kotlin's stdlib.

The Java roots *are* present (`shared/spi/src/main/java`, `plugins/agent/src/main/java`, `tools/javaonly/src/main/java`,
`java`).

### EULA

- v271.3588.0 has `--eula=<hash>` and `--show-eula`. In this CLI bundle, however, `--show-eula` prints "Bundle is
  malformed: EULA.txt is missing".
- `com.intellij.ls.server.eula.EulaKt.enforceEulaAccepted` returns early when the classpath resource
  `/idea/EULA.hash` is absent, and it is absent from every jar. So **this build enforces nothing**: the server starts with
  plain `--stdio`, and its startup log shows `eulaHash=null`.
- No EULA was accepted or recorded. A later bundle that ships `EULA.hash` will refuse to start until `--eula=<sha256 of
  EULA.txt>` is passed once. OpenIDEA's `kotlin.toml` passes only `--stdio`, so this is a risk for the future.

### Side effects to know about

- kotlin-lsp keeps its index **and the last imported workspace model** per folder under
  `~/Library/Caches/JetBrains/IntelliJServer/workspaces/<hash>/`. On this fixture that was about 340 MB, mostly the JDK
  index.
- With that cache present, a restart *without* `workspace.json` reports `tool=json, status=FAILED ("the importer produced
  no workspace model")`, yet it **keeps navigating with the stale model**. All isolated runs below wiped this directory
  first.

---

## 2. kotlin-lsp results

Probes are `textDocument/definition` on `ServerBase.kt`, `ServerBaseTest.kt`, `Agent.kt` and `kotlin/Test.kt`.

| Probe | no `workspace.json` | flat (1 module) | per-target modules |
|---|---|---|---|
| (i) `Lib()` / `greet` (other package, Kotlin) | `[]` | `kotlin/Lib.kt` | `kotlin/Lib.kt` |
| (ii) `Spi` / `Spi.defaults()` (Java from Kotlin) | `[]` | `shared/spi/…/Spi.java` | same |
| (iii) `Joiner` (guava with sources) | `[]` | `guava-32.0.1-jre-sources.jar!/…/Joiner.java` | same |
| `ImmutableMap` in `agent` (Bazel compiles against 33.4.8-android) | `[]` | **32.0.1-jre** (wrong version: first library wins) | `guava-33.4.8-android.jar!/…/ImmutableMap.class` (right) |
| (iv) `listOf`, `uppercase` | `[]` | whichever stdlib comes first (the generated order gave `maven_teamcity` kotlin-stdlib **2.2.0**, decompiled) | rules_kotlin `kotlin-stdlib-sources.jar!/…/Collections.kt` |
| JDK `ConcurrentHashMap` | `[]` | `$OB/external/rules_java++toolchains+remotejdk21_macos_aarch64/lib/src.zip!…` with an `sdk` entry; with `inheritedSdk` and no `sdks`, the server picked a Homebrew JDK | same |
| `AgentJava` (Java in the same mixed target) | `[]` | workspace `.java` | same |
| test → main `internal fun secret()` | `[]` | resolves | resolves. Without `additionalVisibleModuleNames` it is flagged "Cannot access … it is internal"; with it, there is no error |
| `kotlin/Test.kt` (test target sharing the `kotlin/` directory with `library`) → `org.junit.Test` | `[]` | resolves | resolves **only if** the directory is one module holding the union of both targets' deps. Two modules with the same content root: one wins silently, and junit is "Unresolved reference" |
| Diagnostics on the opened files | none | 0 errors | 0 errors |

Timings and memory, on an M-series Mac with 10 CPUs:

| | cold (index cache wiped) | warm |
|---|---|---|
| `initialize` answered | 1.9–2.4 s | same |
| `workspaceImportState FINISHED` | 12–16 s (indexing the JDK and libraries) | 3.5–4 s |
| RSS of the server | 3.6–4.1 GB (`-Xmx2048m` from `intellij-server.vmoptions`, plus code cache and off-heap) | 0.9–1.0 GB |
| Index cache on disk | about 340 MB | — |

The first `FINISHED` arrives only after the initial indexing. `intellij/importLog` "Workspace imported successfully"
comes about 0.2 s after the import starts.

### Modelling facts established

- **Discovery.** `workspace.json` must sit in the LSP workspace folder, which is the project root in OpenIDEA for a Bazel
  tree. Nothing has to be passed at startup.
- **Optional parts.** `type` on modules (defaults to `JAVA_MODULE`) and `kotlinSettings` can be left out.
  - With no `kotlinSettings` at all, everything above worked.
  - Add `kotlinSettings` only where something differs from the defaults: `associates` friends, `isTestModule`, compiler
    arguments and plugins.
  - A list covering only some modules is accepted.
- **Strict decoding (confirmed).** One unknown key (`bogusKey` on a module) gives `status FAILED "Error parsing
  workspace.json"`. `intellij/importLog` (type 1) and `window/logMessage` carry the exact kotlinx.serialization message
  with the JSON path, so the plugin can surface it.
- **Missing jars and undefined libraries do not fail the import.** They give the warning `window/showMessage` "Couldn't
  resolve some dependencies: undefined-lib, missing (/…/missing.jar)", and the rest works.
- **Raw Maven jars.** `$OB/external/rules_jvm_external++maven+<repo>/v1/https/<host>/maven2/<group path>/<artifact>/<v>/<artifact>-<v>.jar`
  and its `-sources.jar` exist after the repository fetch, without any build.
  - Prefer them over the `bazel-out/…/header_*.jar` or `processed_*.jar` that `.classpath` uses. Those exist only after
    a build (diagnosis B1), and header jars drop method bodies.
  - The output jars of the Kotlin targets are not needed in `workspace.json` at all.
- **Own output jars in `workspace.json`** (flat variant with the 6 `*.abi.jar`/`*.jar` of in-scope targets added as
  libraries): sources still won for every probe, because `moduleSource` is listed first. The jars only add duplicate
  classes, so leave them out (`kotlin-lsp-import.md` §3).
- **Content root.** Using `<WORKSPACE>/` as a single content root with nested source roots also worked on the fixture,
  with the same timing. On a monorepo it would index every file and the `bazel-*` symlinks. Use one content root per
  source root, as recommended before.
- **The JDK entry matters.** An `sdk` with `homePath` set to the Bazel toolchain JDK
  (`$OB/external/rules_java++toolchains+remotejdk21_macos_aarch64`) gave the right JDK. `inheritedSdk` without `sdks`
  fell back to an unrelated system JDK.

---

## 3. kotlin-lsp reload behaviour

| Situation | Result |
|---|---|
| Started with no `workspace.json` (state `BLOCKED noBuildSystemFound`), then file written | **Not noticed.** No import and no `workspaceImportState` within 90 s; definitions stay `[]`. The server registers no file watcher with the client (no `client/registerCapability`) |
| Same, then `intellij/reloadWorkspace` `{"initializationOptions": {}}` | Result `null`; `workspaceImportState FINISHED` `tool=json SUCCESS` after **0.5 s**. Definitions are still `[]` right after the reload, because indexing takes about 11 s cold; once it ends, all probes resolve |
| Started with `workspace.json` (json SUCCESS), file then replaced (flat → per-target) | **Automatic re-import**: "Importing with Json" + `FINISHED` **0.8 s** after the write. Probes reflect the new model (stdlib with sources, android guava for `agent`) |
| Restart after the file was deleted, with the index cache present | `FAILED`, but the stale model is still served (§1) |

Plugin consequences:
- Write `workspace.json` on every sync. Rewrites are picked up by kotlin-lsp itself.
- After the *first* write, send `intellij/reloadWorkspace`. kotlin-lsp may already be running in BLOCKED state, for
  example after a `.kt` file was opened before the first full sync. This needs `lsp:kotlin-lsp` (`kotlin-lsp-import.md`
  §4).
- Without that capability, tell the user to restart the Kotlin server once.

---

## 4. Working `workspace.json` (per-target, verified verbatim)

This is the exact file that passed every probe in §2 (15 of 15), with the output base written as `$OB`. Substitute the
absolute output base; `<WORKSPACE>/` is the server's own macro.

Notes:
- Every `module` dependency mirrors a Bazel `deps` edge between imported targets.
- `kotlin` is one module for the `kotlin/` directory. It holds `library`, `binary` and `test` together, because they
  share the directory, and has the union of their deps.
- `plugins.server-base.test` gets `isTestModule` + `additionalVisibleModuleNames` from `associates`.
- `plugins.agent` sees only the `maven_teamcity` guava.

```json
{
  "modules": [
    {
      "name": "java",
      "dependencies": [
        {"type": "moduleSource"},
        {"type": "sdk", "name": "bazel-jdk", "kind": "JavaSDK"},
        {"type": "library", "name": "@maven//:com_google_guava_guava", "scope": "compile"}
      ],
      "contentRoots": [
        {"path": "<WORKSPACE>/java", "sourceRoots": [{"path": "<WORKSPACE>/java", "type": "java-source"}]}
      ]
    },
    {
      "name": "kotlin",
      "dependencies": [
        {"type": "moduleSource"},
        {"type": "sdk", "name": "bazel-jdk", "kind": "JavaSDK"},
        {"type": "library", "name": "@rules_kotlin//kotlin/compiler:kotlin-stdlib", "scope": "compile"},
        {"type": "library", "name": "@maven//:junit_junit", "scope": "compile"},
        {"type": "library", "name": "@maven//:org_hamcrest_hamcrest_core", "scope": "compile"}
      ],
      "contentRoots": [
        {"path": "<WORKSPACE>/kotlin", "sourceRoots": [{"path": "<WORKSPACE>/kotlin", "type": "java-source"}]}
      ]
    },
    {
      "name": "shared.spi",
      "dependencies": [
        {"type": "moduleSource"},
        {"type": "sdk", "name": "bazel-jdk", "kind": "JavaSDK"},
        {"type": "library", "name": "@maven//:com_google_guava_guava", "scope": "compile"}
      ],
      "contentRoots": [
        {"path": "<WORKSPACE>/shared/spi/src/main/java",
         "sourceRoots": [{"path": "<WORKSPACE>/shared/spi/src/main/java", "type": "java-source"}]}
      ]
    },
    {
      "name": "plugins.server-base",
      "dependencies": [
        {"type": "moduleSource"},
        {"type": "sdk", "name": "bazel-jdk", "kind": "JavaSDK"},
        {"type": "module", "name": "kotlin", "scope": "compile"},
        {"type": "module", "name": "shared.spi", "scope": "compile"},
        {"type": "library", "name": "@maven//:com_google_guava_guava", "scope": "compile"},
        {"type": "library", "name": "@rules_kotlin//kotlin/compiler:kotlin-stdlib", "scope": "compile"}
      ],
      "contentRoots": [
        {"path": "<WORKSPACE>/plugins/server-base/src/main/kotlin",
         "sourceRoots": [{"path": "<WORKSPACE>/plugins/server-base/src/main/kotlin", "type": "java-source"}]}
      ]
    },
    {
      "name": "plugins.server-base.test",
      "dependencies": [
        {"type": "moduleSource"},
        {"type": "sdk", "name": "bazel-jdk", "kind": "JavaSDK"},
        {"type": "module", "name": "plugins.server-base", "scope": "compile"},
        {"type": "module", "name": "shared.spi", "scope": "compile"},
        {"type": "library", "name": "@maven//:junit_junit", "scope": "compile"},
        {"type": "library", "name": "@maven//:org_hamcrest_hamcrest_core", "scope": "compile"},
        {"type": "library", "name": "@rules_kotlin//kotlin/compiler:kotlin-stdlib", "scope": "compile"}
      ],
      "contentRoots": [
        {"path": "<WORKSPACE>/plugins/server-base/src/test/kotlin",
         "sourceRoots": [{"path": "<WORKSPACE>/plugins/server-base/src/test/kotlin", "type": "java-test"}]}
      ]
    },
    {
      "name": "plugins.agent",
      "dependencies": [
        {"type": "moduleSource"},
        {"type": "sdk", "name": "bazel-jdk", "kind": "JavaSDK"},
        {"type": "module", "name": "plugins.server-base", "scope": "compile"},
        {"type": "module", "name": "shared.spi", "scope": "compile"},
        {"type": "library", "name": "@maven_teamcity//:com_google_guava_guava", "scope": "compile"},
        {"type": "library", "name": "@rules_kotlin//kotlin/compiler:kotlin-stdlib", "scope": "compile"}
      ],
      "contentRoots": [
        {"path": "<WORKSPACE>/plugins/agent/src/main/kotlin",
         "sourceRoots": [{"path": "<WORKSPACE>/plugins/agent/src/main/kotlin", "type": "java-source"}]},
        {"path": "<WORKSPACE>/plugins/agent/src/main/java",
         "sourceRoots": [{"path": "<WORKSPACE>/plugins/agent/src/main/java", "type": "java-source"}]}
      ]
    },
    {
      "name": "tools.javaonly",
      "dependencies": [
        {"type": "moduleSource"},
        {"type": "sdk", "name": "bazel-jdk", "kind": "JavaSDK"},
        {"type": "module", "name": "plugins.server-base", "scope": "compile"},
        {"type": "module", "name": "plugins.agent", "scope": "compile"},
        {"type": "module", "name": "shared.spi", "scope": "compile"},
        {"type": "module", "name": "java", "scope": "compile"},
        {"type": "library", "name": "@maven//:com_google_guava_guava", "scope": "compile"},
        {"type": "library", "name": "@rules_kotlin//kotlin/compiler:kotlin-stdlib", "scope": "compile"}
      ],
      "contentRoots": [
        {"path": "<WORKSPACE>/tools/javaonly/src/main/java",
         "sourceRoots": [{"path": "<WORKSPACE>/tools/javaonly/src/main/java", "type": "java-source"}]}
      ]
    }
  ],
  "libraries": [
    {"name": "@maven//:com_google_guava_guava", "type": null, "roots": [
      {"path": "$OB/external/rules_jvm_external++maven+maven/v1/https/repo1.maven.org/maven2/com/google/guava/guava/32.0.1-jre/guava-32.0.1-jre.jar"},
      {"path": "$OB/external/rules_jvm_external++maven+maven/v1/https/repo1.maven.org/maven2/com/google/guava/guava/32.0.1-jre/guava-32.0.1-jre-sources.jar", "type": "SOURCES"}]},
    {"name": "@maven//:junit_junit", "type": null, "roots": [
      {"path": "$OB/external/rules_jvm_external++maven+maven/v1/https/repo1.maven.org/maven2/junit/junit/4.13.2/junit-4.13.2.jar"},
      {"path": "$OB/external/rules_jvm_external++maven+maven/v1/https/repo1.maven.org/maven2/junit/junit/4.13.2/junit-4.13.2-sources.jar", "type": "SOURCES"}]},
    {"name": "@maven//:org_hamcrest_hamcrest_core", "type": null, "roots": [
      {"path": "$OB/external/rules_jvm_external++maven+maven/v1/https/repo1.maven.org/maven2/org/hamcrest/hamcrest-core/1.3/hamcrest-core-1.3.jar"}]},
    {"name": "@maven_teamcity//:com_google_guava_guava", "type": null, "roots": [
      {"path": "$OB/external/rules_jvm_external++maven+maven_teamcity/v1/https/repo1.maven.org/maven2/com/google/guava/guava/33.4.8-android/guava-33.4.8-android.jar"}]},
    {"name": "@rules_kotlin//kotlin/compiler:kotlin-stdlib", "type": null, "roots": [
      {"path": "$OB/external/rules_kotlin++rules_kotlin_extensions+com_github_jetbrains_kotlin_git/lib/kotlin-stdlib.jar"},
      {"path": "$OB/external/rules_kotlin++rules_kotlin_extensions+com_github_jetbrains_kotlin_git/lib/kotlin-stdlib-sources.jar", "type": "SOURCES"}]}
  ],
  "sdks": [
    {"name": "bazel-jdk", "type": "JavaSDK", "version": "21", "homePath": "$OB/external/rules_java++toolchains+remotejdk21_macos_aarch64", "additionalData": ""}
  ],
  "kotlinSettings": [
    {
      "name": "Kotlin", "module": "plugins.server-base.test", "isTestModule": true,
      "additionalVisibleModuleNames": ["plugins.server-base"],
      "sourceRoots": [], "configFileItems": [], "useProjectSettings": false, "implementedModuleNames": [],
      "dependsOnModuleNames": [], "productionOutputPath": null, "testOutputPath": null, "sourceSetNames": [],
      "externalProjectId": "", "isHmppEnabled": false, "pureKotlinSourceFolders": [], "kind": "default",
      "compilerArguments": "J{\"jvmTarget\":\"21\",\"languageVersion\":\"2.1\",\"apiVersion\":\"2.1\"}",
      "additionalArguments": null, "scriptTemplates": null, "scriptTemplatesClasspath": null,
      "outputDirectoryForJsLibraryFiles": null, "targetPlatform": null, "externalSystemRunTasks": [],
      "version": 5, "flushNeeded": false
    }
  ]
}
```

### Flat variant (verified; same `libraries` and `sdks`, no `kotlinSettings`)

All probes resolved except that `ImmutableMap` in `agent` went to the wrong guava (32.0.1-jre). The stdlib comes from the
first stdlib in the list.

```json
{
  "modules": [
    {
      "name": "bazel-workspace",
      "dependencies": [
        {"type": "moduleSource"},
        {"type": "sdk", "name": "bazel-jdk", "kind": "JavaSDK"},
        {"type": "library", "name": "@maven//:com_google_guava_guava", "scope": "compile"},
        {"type": "library", "name": "@maven//:junit_junit", "scope": "compile"},
        {"type": "library", "name": "@maven//:org_hamcrest_hamcrest_core", "scope": "compile"},
        {"type": "library", "name": "@maven_teamcity//:com_google_guava_guava", "scope": "compile"},
        {"type": "library", "name": "@rules_kotlin//kotlin/compiler:kotlin-stdlib", "scope": "compile"}
      ],
      "contentRoots": [
        {"path": "<WORKSPACE>/java", "sourceRoots": [{"path": "<WORKSPACE>/java", "type": "java-source"}]},
        {"path": "<WORKSPACE>/kotlin", "sourceRoots": [{"path": "<WORKSPACE>/kotlin", "type": "java-source"}]},
        {"path": "<WORKSPACE>/shared/spi/src/main/java", "sourceRoots": [{"path": "<WORKSPACE>/shared/spi/src/main/java", "type": "java-source"}]},
        {"path": "<WORKSPACE>/plugins/server-base/src/main/kotlin", "sourceRoots": [{"path": "<WORKSPACE>/plugins/server-base/src/main/kotlin", "type": "java-source"}]},
        {"path": "<WORKSPACE>/plugins/server-base/src/test/kotlin", "sourceRoots": [{"path": "<WORKSPACE>/plugins/server-base/src/test/kotlin", "type": "java-test"}]},
        {"path": "<WORKSPACE>/plugins/agent/src/main/kotlin", "sourceRoots": [{"path": "<WORKSPACE>/plugins/agent/src/main/kotlin", "type": "java-source"}]},
        {"path": "<WORKSPACE>/plugins/agent/src/main/java", "sourceRoots": [{"path": "<WORKSPACE>/plugins/agent/src/main/java", "type": "java-source"}]},
        {"path": "<WORKSPACE>/tools/javaonly/src/main/java", "sourceRoots": [{"path": "<WORKSPACE>/tools/javaonly/src/main/java", "type": "java-source"}]}
      ]
    }
  ],
  "libraries": ["… as in the per-target file …"],
  "sdks": ["… as in the per-target file …"]
}
```

(The two `"… as in …"` placeholders are elisions for this document, not valid file content.)

---

## 5. jdtls results (the plugin-generated `.classpath` and variants)

Launch: jdtls 1.64.0 on the JBR 25 shipped inside kotlin-server.
- On JDK 21 it does not start: `org.eclipse.core.filesystem … Require-Capability osgi.ee JavaSE 25`. The launcher's own
  check only asks for 21.
- OpenIDEA knows this: `crates/ide-sdk/src/java.rs` `jdtls_min_java` reads the bundles ("1.63 needs 25"), and
  `ide-sdk/src/jdtls.rs` sets `launch_error` if the chosen JDK is older.

Results: `ServiceReady` after 1.6–2.4 s, RSS 1.2–1.7 GB.

| Probe (from `.java`) | generated `.classpath` (analysis-only: `*.abi.jar`, `header_*`) | without own-target jars | Maven repos swapped (`maven_teamcity` first) | `shared/spi` root missing | no `.project` at the root |
|---|---|---|---|---|---|
| Java → Kotlin `ServerBase`, `describe()` (other package) | `jdt://contents/server-base.abi.jar/com.acme.server/ServerBase.kt` (attached `-sources.jar`, read-only; not the workspace file) | **`[]`**, "The import com.acme.server.ServerBase cannot be resolved" | as generated | as generated | wrong target (`java.lang.Object`) |
| Java → Java `Spi` (other package, `src/main/java`) | workspace `Spi.java` | same | same | **`[]`**, "com.acme.spi.Spi cannot be resolved" | `[]` |
| Java → Java `Lib.add` (`java/` root) | workspace `Lib.java` | same | same | same | `[]` |
| Java → `AgentJava` (Java in a mixed `kt_jvm_library`, also inside `agent.abi.jar`) | workspace `AgentJava.java` (the source folder beats the jar) | same | same | same | resolves (same-folder fallback) |
| `Strings` / `ImmutableList` (guava in both repos) | `header_guava-32.0.1-jre.jar` (**first wins**) | same | `header_guava-33.4.8-android.jar` (**first wins**) | 32.0.1 | `jdk.internal…Strings` (wrong) |
| Errors on the 3 opened files | 0 | 2 + 2 | 0 | 3 + 3 | 10 + 6 ("declared package … does not match the expected package """) |

Conclusions for `.classpath`:
- **Keep the Kotlin targets' output jars.** jdtls has no other way to see Kotlin classes. Java → Kotlin lands in the
  attached `.kt` inside the jar. Landing in the workspace `.kt` needs the class-folder trick of `kotlin-lsp-import.md`
  §5.
- Java targets' own jars are already left out (`module_needs_output_jar` is false for pure Java). Java classes inside
  mixed targets' jars are shadowed by the `src` entries, which come first. So own jars do not hijack jdtls navigation
  here.
- **Test targets' jars** (`*Test.abi.jar`) are harmless to resolution but useless: nothing depends on a test target.
  They can be dropped when the target is a test and has no dependents.
- **Version conflicts cannot be fixed in one Eclipse project.** JDT resolves a type from the first classpath entry
  that has it.
  - The current order is by label, so the alphabetically first repository wins.
  - Mitigations without per-module projects: order the libraries by how many in-scope modules depend on each version
    (the majority version first), or give the root module's `maven` repo priority.
  - The real fix is the per-target model (one Eclipse project per module). That is out of scope for jdtls in a single
    `.project`.
- **Missing `.project` = invisible project = nothing cross-package resolves.** This is what a user sees before the
  first successful write, or when `.project` is ignored (diagnosis C1/C2).

---

## 6. Root cause of (b): "No language server available" on a `.java` file

Code path in OpenIDEA:
1. `src/editor/lsp/lsp.ts` `NO_SERVER` / `unavailableText`: for an explicit action, any `unavailable` error that is *not*
   "X doesn't support Y" shows "No language server available".
2. In the backend, `crates/ide-lsp/src/lib.rs` `doc_targets` waits up to `START_WAIT` = **10 s** for each of the
   document's servers to be `Ready` (`targets_for` → `wait_ready`). With no ready server, `unsupported()` returns
   "no running language server supports …". An `RpcError::Closed` ("jdtls is not running") maps to the same text.

So the message means that **no server for that document was Ready within 10 s**. For `.java` in a Bazel root with our
`.project`, the server is jdtls, rooted at the project root (`find_root` takes the outermost marker). These states
produce the message:

| State | Why it happens |
|---|---|
| jdtls not installed, and no fallback (`java-analyzer`, `kmp-lsp`) installed | `install-hint` only; the server gives up as `Missing` |
| **jdtls installed but no JDK ≥ its bundles' requirement** | `jdtls_min_java` = 25 for 1.63+. `ide-sdk/src/jdtls.rs` sets `launch_error`, so jdtls never starts. A Bazel/TeamCity user typically has JDK 17/21 only. On this machine, a JDK 21 launch dies resolving OSGi bundles |
| jdtls still starting for more than 10 s | JDK download or prepare hook, a cold start on a big root, or a restart after a crash. The first Go to Definition fails, and later ones work |
| jdtls crashed or was stopped | `RpcError::Closed` |
| Project in Restricted Mode | `ensure_started` returns early for every server. Ruled out here, because kotlin-lsp ran |

A `.java` file *outside* jdtls's source roots (for example, the "no Java roots" case of (c)) does **not** produce this
message. jdtls still serves it, with "declared package does not match" or unresolved-import diagnostics. Files outside
the project root reuse a running jdtls (`server_for`).

**Action:** have the user open *Settings › Language Servers* and check jdtls's status message (missing, launch error
naming the Java version, or crashed). The plugin could detect a missing jdtls server through the host's server list, if
exposed, and say so in *Diagnose Java navigation* (diagnosis §4 item 3).

---

## 7. Root cause of (c): the `.classpath` contents

### Output jars of in-scope targets

These are by design. `crates/gd-sync/src/model.rs` `module_needs_output_jar` adds the jar of every module with Kotlin or
Scala sources, generated sources, or no JVM sources. That covers every `kt_jvm_library` and `kt_jvm_test`. Hence:
- `server-base.abi.jar`, `*Test.abi.jar`, and `shared-spi.abi.jar` (`.abi.jar` = rules_kotlin's interface jar, so
  `shared-spi` is a Kotlin target);
- `interface_jars[0]` because the sync was analysis-only (no `--build`).

They are needed for Java → Kotlin in jdtls (§5) and harmless to Java sources. They must **not** be copied into
`workspace.json`.

### Mixed Maven versions

Also by design: one flat Eclipse project, with `libraries.sort_by(name, class_jar)`. All transitive compile deps of all
modules are merged, so both repos' guava and both stdlibs are present, and `@maven` sorts before `@maven_teamcity`.
`maven_teamcity` jars have no `sourcepath` because that repo does not set `fetch_sources = True` (diagnosis B10).

### No Java source roots

The derivation is correct for the conventional layouts.
- `scan_jvm` + `conventional_root`: `x/src/main/java/...` → `x/src/main/java`. Because `src` is the first
  `JAVA_ROOTS` hit, the Maven layout wins over nested roots; with a `jetbrains.buildServer.*` package (not
  `com/org/net`) the result is still `src/main/java`.
- Tested on the fixture: `java_library` (`java/`, `shared/spi/src/main/java`, `tools/javaonly/src/main/java`) and a
  mixed `kt_jvm_library` (`plugins/agent/src/main/java` next to `src/main/kotlin`) all produce `kind="src"` entries.

A Java root is emitted only for a file that passes `is_jvm_module` (`jvm` summary + imported + workspace sources) and
lies outside every excluded directory. These paths remove all Java roots while keeping Kotlin ones (tested ones marked
✓):

| Path | Effect | Evidence |
|---|---|---|
| ✓ Java dir excluded in the project view (`directories: . / -shared`) while Kotlin targets depend on it | The root is dropped (`roots.retain(!excluded)`), **and** the module is not added as a library, because module labels are skipped in the library walk. The Java code vanishes from `.classpath`, and jdtls reports "com.acme.spi.Spi cannot be resolved". **This is a bug**, the excluded-directory sibling of diagnosis B4 | gd-cli sync with that view: no `shared/spi` root and no `libshared-spi*.jar` |
| ✓ `import_depth: 0` (or small) with `directories:` listing only the Kotlin plugin dirs | Java deps beyond the depth become libraries (`libshared-spi-hjar.jar`); only roots inside the listed dirs remain | gd-cli sync with `directories: plugins`, `import_depth: 0` |
| Project root opened below the workspace root | `rebase_model` drops roots outside (diagnosis B4) | code |
| Java sources only as generated files or `.srcjar` | `Place::Output` sources are never roots (diagnosis B8) | code |
| Java files under `src/main/kotlin` (allowed by kotlinc) | They are in the `src/main/kotlin` root. Java is still visible to jdtls; only the name says "kotlin" | `java_root_index` |

Not a cause:
- `directories: plugins` with the default `import_depth: -1` still imports the reachable Java modules (✓, `shared/spi`
  root present).
- The rules_java detection: Kotlin implies Java (`rulesets.rs` `TRANSITIVE`), and the user's `*.abi.jar` entries show
  that the Java aspect ran.

**What to ask the reporter:**
- their `.bazelproject` (`directories:` with `-` entries, `import_depth`, `targets`);
- where one Java file lives and the kind of its owning target;
- whether the project was opened at the `MODULE.bazel` directory.

---

## 8. Recommendations

### `workspace.json` shape (kotlin-lsp)

- **Modules.** One module per *source-directory group* of imported JVM targets.
  - Normally this is one per target.
  - Targets whose sources share a directory are merged into one module with the union of deps. IntelliJ silently keeps
    only one owner of a content root.
  - Name a module after its package plus target (`plugins.server-base`), or just the package after merging.
- **Dependencies.**
  - Bazel `deps`/`exports` between imported targets → `{"type":"module"}`.
  - External targets → `{"type":"library"}` named by label (`@maven//:com_google_guava_guava`).
  - All with scope `compile`. Test targets' deps stay on the test module.
  - `moduleSource` first, then the `sdk`.
- **Libraries.**
  - Raw repository jars plus their `-sources.jar` under `$OB/external/…`. They exist without a build.
  - The rules_kotlin stdlib with its sources.
  - **No** output jars of imported targets.
  - Keep `<label>_generated` (annotation processing) jars and targets beyond `import_depth`.
- **`sdks`.** One JavaSDK with `homePath` = the toolchain JDK (`JvmModel.jdk_home`), `roots` left out.
- **`kotlinSettings`.** Only for modules that need it: `associates` → `additionalVisibleModuleNames` + `isTestModule`;
  `kotlinc_opts` and plugins → `compilerArguments` (`kotlin-lsp-import.md` §3).
- **Content roots.** One per source root. Never `<WORKSPACE>/`.
- **Flat fallback.** A single module is acceptable as a first step. It already fixes symptom (a). Order its libraries so
  that, for each duplicated artifact, the version used by most modules comes first, and put the rules_kotlin stdlib
  before any Maven `kotlin-stdlib`.
- **Wiring.** Write the file on every sync. Send `intellij/reloadWorkspace` after the first write. Surface
  `intellij/importLog` type-1 lines and `FAILED` states, because decoding is strict.

### `.classpath` shape (jdtls)

Keep the flat project, with these changes:
1. Keep the Kotlin output jars. Optionally drop those of test targets without dependents.
2. Fix the excluded-directory hole: a module whose root is dropped (excluded directory, or outside the project root)
   must fall back to its jar as a `kind="lib"` entry. This needs per-module jars in `JvmModel`, as already noted for B4.
3. Order duplicated artifacts by majority use instead of by label, and log a warning naming the conflicting versions
   (`ProjectModel.warnings`, which currently has no consumer).
4. Use `sourcepath` from the raw `external/…-sources.jar` when the Bazel `source_jars` are missing. That depends on
   `fetch_sources`; nothing can be done when the repo never fetched sources.

### Docs and UX

- The user guide should name the jdtls Java requirement (≥ 25 for jdtls 1.63+) next to "install jdtls".
- It should explain "No language server available" on `.java` as "jdtls is not running".
- The Kotlin limitation text in `jvm-navigation-diagnosis.md` D1 is superseded by §2–§4 here, once the writer exists.
