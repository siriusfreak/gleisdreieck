# kotlin-lsp project import for Bazel: `workspace.json`

Date: 2026-12-08. Read-only research.

Sources:
- kotlin-lsp mirror `github.com/Kotlin/kotlin-lsp`, HEAD `e582fe85` (2026-12-08).
- The last open-source snapshot of the importers, `83101227` (the parent of `88848ea2` "LSP-2147: move build tools implementation out of community", 2026-11-04).
- The shipped standalone server **v271.3588.0** (macOS arm64). Its checksum was verified and its classes were inspected with `javap`. It was not run (see §6).
- OpenIDEA `_ref/openidea`.

Tags: **CONFIRMED-src** = read in source. **CONFIRMED-bin** = seen in the v271.3588.0 jar. **INFERRED** = not verified.

This **corrects** `verify-project-model.md` §(f) ("no usable route") and DESIGN.md A23. kotlin-lsp has a JSON importer, and a plugin can drive it with a file.

---

## 0. TL;DR

1. **kotlin-lsp accepts project models in these formats today:** Gradle (incl. KMP and AGP), Maven, JPS (`.idea/modules.xml`), and **JSON (`workspace.json`)**. There is also a `JavaShell` driver and a `JavaCommand` driver, which never auto-detects (CONFIRMED-src, `features-impl/kotlin/src/com/jetbrains/ls/imports/WorkspaceImportLanguageServerExtension.kt`).
   - The Kotlin server has **no Bazel importer**. The client test `vscode-extension-core/src/buildTaskContribution.test.ts:14` says: "the Kotlin server has no Bazel import".
   - The type list `gradle, maven, bazel, jps, gomodules, json` comes from the shared VS Code client, which also serves JetBrains' commercial "Java and Kotlin by IntelliJ IDEA" product. That product does have Bazel import.
2. **Discovery.** `JsonDriver.canImportWorkspace(dir) = (dir / "workspace.json").exists()`. The driver type is `"json"`, and it is `isConflictAverse`. `dir` is each LSP workspace folder (`rootUri`).
   - In a Bazel repo, OpenIDEA roots kotlin-lsp at the **project root**, because no Gradle or Maven marker is found there. So `<project root>/workspace.json` is picked up with **no host change**. (CONFIRMED-src + CONFIRMED-bin)
3. **Reload.** `JsonTool` declares `workspace.json` as its only watched build script (`BuildScriptToWatch.FileToWatch`). The server watches it itself and re-imports when it changes, with no reopen. (CONFIRMED-src)
   - INFERRED: if the server started while no `workspace.json` existed, the file appearing later may not be noticed. The plugin can then send `intellij/reloadWorkspace` through the host `language-servers.request` API (see §4).
4. **Schema** (§2).
   - Strict kotlinx.serialization `Json.Default`: an unknown key, or a missing non-default field, fails the **whole** import with "error.parsing.workspace.json" (CONFIRMED-bin).
   - It is an IntelliJ workspace model in JSON. It has `modules` (content roots, source roots, dependencies), `libraries` (CLASSES/SOURCES roots), `sdks` (a JDK by `homePath`), `kotlinSettings` (compiler arguments incl. **compiler plugins**), and `javaSettings`.
5. **Stability risk.**
   - JetBrains calls the JSON importer "a temporary makeshift solution [that] might be dropped" (issues #153 and #28, comments by JetBrains contributors).
   - Its source has been closed since 2026-11-04, but the v271.3588.0 binary still contains it, with the same schema as the last open source.
6. **jdtls.** Java→Kotlin *resolution* already works through the Kotlin `kt_jvm_library` jars on `.classpath`. Java→Kotlin *navigation* goes to decompiled classes, or to the `.kt` inside the `-sources.jar`, not to the workspace file.
   - OpenIDEA maps jdtls hits in **class folders** (not jars) back to project `.kt` files (`crates/ide-lsp/src/lib.rs:541-576`, `library_source::folder_class`).
   - The OpenIDEA `kotlin-bridge` is Maven-only and host-driven. A plugin cannot use it, but its class-folder trick can be copied (§5).

**Recommended route:**
- Add a byte-stable `kotlin_lsp_workspace(&JvmModel, …) -> String` writer to `gd-model-writers`.
- Write `<project root>/workspace.json` whenever `kotlin_present`, under the existing ownership-hash rules, and add it to the gitignore entries.
- Start with **one flat module** that mirrors the `.classpath` model, minus in-workspace module output jars. Move to per-target modules later.
- Keep `.classpath` as is.
- Optionally add `lsp:kotlin-lsp` so the plugin can send `intellij/reloadWorkspace`.

---

## 1. How the server finds and loads the file

| Fact | Evidence |
|---|---|
| File name is exactly `workspace.json`, in the import folder (the LSP workspace folder) | `JsonDriver.kt` (snapshot) `(projectFileOrDirectory / "workspace.json").exists()`. `javap -c JsonDriver` in v271.3588.0 shows `ldc "workspace.json"` and type `"json"` |
| Re-import on change, done by the server | `JsonTool.sync` emits `UpdateWorkspaceModel(storage, listOf(FileToWatch(workspaceJson)))`. Client comment (`autoReloadWorkspace.ts:89`): build files "are declared server-side … the server watches them itself and reloads". RELEASES: "avoids repeated imports when file watcher events are lost" |
| Conflict-averse: it steps aside when another importer matches the same folder | `JsonDriver.isConflictAverse = true`, documented as "A `workspace.json` names the build system that produced it, so it steps aside for that build system". JPS is also averse. Gradle (`build.gradle*`/`settings.gradle*`) and Maven (`pom.xml`) are not |
| Path macros | `<WORKSPACE>/` (the folder that holds `workspace.json`, with symlinks resolved by `repatriate`), `<MAVEN_REPO>/`, `<HOME>/`. Absolute paths are also accepted (`toAbsolutePath`, `conversion.kt:663`) |
| Missing-dependency reporting | A library that some module depends on but that is not defined, or whose root is missing on disk, is reported as "Couldn't resolve some dependencies" (`postProcessWorkspaceData`) |
| Project JDK fallback | `fixMissingProjectSdk(defaultSdkPath)`. With no SDK defined, `inheritedSdk` uses the `defaultSdk` init option, or detection |
| Debug helper | LSP command `exportWorkspace [dir]` writes `<dir>/workspace.json` from the live model (`LSExportWorkspaceCommandDescriptorProvider.kt`). Use it on a Gradle project to get golden examples, or to round-trip our file |
| Forcing the importer (optional) | Initialization options `buildTools: {"<folder uri>": "json"}` or `projects: [{"type":"json","path":"file:///…"}]` (`initializationSettings.ts`). In OpenIDEA these go through `[languageServers.kotlin-lsp] initializationOptions` in settings, which take effect only after a restart or reopen |

### OpenIDEA side: does anything block it?

- **Launch.** `languages/kotlin.toml` uses `command = "kotlin-lsp"` with `args = ["--stdio"]`. There are no initializationOptions (`crates/ide-lsp/src/lib.rs:1349-1416`; only jdtls gets extra options). `ide-sdk/src/apply.rs` has no kotlin-lsp-specific configuration. Nothing in the launch blocks the JSON importer.
- **Root.** `server_for` (`crates/ide-lsp/src/lib.rs:807-860`) sets `root = find_root(project_root_for(path), path, root_markers)`. With no `settings.gradle*`/`build.gradle*`/`pom.xml` above the file, the root is `project_root_for(path)`: the deepest content root containing the file, else the opened project root. `workspaceFolders` is `[root]` (`server_workspace_roots`, `lib.rs:770`). So the file must be at the **opened project root**, which the plugin already uses for `.classpath`.
  - **Pitfall 1.** A nested `pom.xml` or `build.gradle` anywhere in the repo makes files below it get their own kotlin-lsp instance, rooted there. That instance runs the Gradle or Maven import and never sees our file.
  - **Pitfall 2.** A root `pom.xml` or `build.gradle*` makes the JSON importer step aside. A root `.idea/modules.xml` makes it compete with JPS, and which of the two averse drivers wins is unknown. Force it with `buildTools` if needed.
- **Import state.** It is already surfaced. `intellij/workspaceImportState` and `intellij/importLog` are handled in `crates/ide-lsp/src/handler.rs:835-839` and `kotlin_lsp.rs`, so the progress UI and debug wait also work for a JSON import.
- **Plugin access.** `wit/host.wit:239` `language-servers.request(project, "kotlin-lsp", method, params)`. `plugin_requests.rs` lets any method through unless its namespace is an LSP namespace. `intellij/reloadWorkspace` is allowed; `workspace/executeCommand` is not. It needs a new optional capability `lsp:kotlin-lsp`, next to the existing `lsp:jdtls`.
- **`.openidea/workspace.json`** (`ide-workspace/src/workspace.rs:9`) is a different file in a different directory. There is no clash.

---

## 2. Schema (v271.3588.0 = last open source, `workspace-import/src/com/jetbrains/ls/imports/json/model.kt`)

`R` = required key: no default, so it must be present even when `null`. Everything else may be omitted.

```
WorkspaceData { modules[], libraries[], sdks[], kotlinSettings[], javaSettings[], externalSystem: String? }
ModuleData   { name R, type="JAVA_MODULE", coordinate?, dependencies[], contentRoots[], facets[],
               externalProjectPath?, externalProjectId? }
DependencyData (discriminator "type"):
   {"type":"moduleSource"} | {"type":"inheritedSdk"} | {"type":"sdk", name R, kind R ("JavaSDK")}
 | {"type":"module", name R, scope R, isExported=false, isTestJar=false}
 | {"type":"library", name R, scope R, isExported=false}        scope ∈ compile|test|runtime|provided
ContentRootData { path R, excludedPatterns[], excludedUrls[] (ignored on import), sourceRoots[] }
SourceRootData  { path R, type R, packagePrefix="", generated=false, relativeOutputPath="" }
                 type ∈ java-source | java-test | java-resource | java-test-resource   (Kotlin dirs use java-source)
LibraryData     { name R, type R (String? → write null), roots R[], level="project", module?, excludedRoots[], properties? }
LibraryRootData { path R, type="CLASSES" | "SOURCES", inclusionOptions="root_itself" }
SdkData         { name R, type R ("JavaSDK"), version R (String?), homePath R (String?), additionalData R (""),
                  roots? }   ← omit roots (null) to have them computed from homePath; [] means "no roots"
KotlinSettingsData { name R ("Kotlin"), sourceRoots R[], configFileItems R[], module R, useProjectSettings R,
   implementedModuleNames R[], dependsOnModuleNames R[], additionalVisibleModuleNames R[] (friend modules),
   productionOutputPath R?, testOutputPath R?, sourceSetNames R[], isTestModule R, externalProjectId R,
   isHmppEnabled R, pureKotlinSourceFolders R[], kind R ("default"), compilerArguments R?, additionalArguments R?,
   scriptTemplates R?, scriptTemplatesClasspath R?, copyJsLibraryFiles=false, outputDirectoryForJsLibraryFiles R?,
   targetPlatform R? (null → derived from jvmTarget), externalSystemRunTasks R[], version R (5), flushNeeded R }
   compilerArguments = "J" + JSON of K2JVMCompilerArguments, e.g.
     J{"jvmTarget":"21","languageVersion":"2.1","apiVersion":"2.1","optIn":[...],
       "pluginClasspaths":["/abs/plugin.jar"],"pluginOptions":["plugin:<id>:<key>=<value>"]}
   additionalArguments = raw "-X…" flags string
JavaSettingsData { module R, inheritedCompilerOutput R, excludeOutput R, languageLevelId R ("JDK_21", "JDK_1_8"),
                   manifestAttributes R {}, compilerOutputs[], compilerOutputsForTests[], compilerArguments[] }
```

Lessons from upstream issues:
- `#90`: a library dependency with `scope: "runtime"`, plus a source root of type `"SOURCE"`, meant nothing resolved. Use `compile` and `java-source`.
- `#85`: `MISSING_DEPENDENCY_SUPERCLASS` came from a module without a JDK. Always add the `sdk` dependency.
- `#106`: compiler plugins go through `pluginClasspaths`.

---

## 3. Example: what our writer would emit

The Bazel workspace is opened at its root. The output base is `/ob` (as in the `gd-model-writers` eclipse fixture). Targets:
- `//kotlin:library`: `kt_jvm_library`, `srcs = glob(["src/main/kotlin/**/*.kt"])`, deps `@maven//:com_google_guava_guava`, `plugins = ["//:serialization_plugin"]`.
- `//kotlin:library_test`: `kt_jvm_test`, `associates = [":library"]`, deps `@maven//:junit_junit`.
- The rules_kotlin toolchain sets `jvm_target = "21"` and `language_version = "2.1"`.

Phase 1 is one flat module. It is the same information as `.classpath`, without `//kotlin:library`'s own output jar, because its sources are in the module. Bazel paths are illustrative.

```json
{
  "modules": [
    {
      "name": "bazel-workspace",
      "type": "JAVA_MODULE",
      "dependencies": [
        { "type": "moduleSource" },
        { "type": "sdk", "name": "bazel-jdk", "kind": "JavaSDK" },
        { "type": "library", "name": "@maven//:com_google_guava_guava", "scope": "compile" },
        { "type": "library", "name": "@maven//:junit_junit", "scope": "compile" },
        { "type": "library", "name": "rules_kotlin_kotlin-stdlibs", "scope": "compile" }
      ],
      "contentRoots": [
        {
          "path": "<WORKSPACE>/kotlin/src/main/kotlin",
          "sourceRoots": [ { "path": "<WORKSPACE>/kotlin/src/main/kotlin", "type": "java-source" } ]
        },
        {
          "path": "<WORKSPACE>/kotlin/src/test/kotlin",
          "sourceRoots": [ { "path": "<WORKSPACE>/kotlin/src/test/kotlin", "type": "java-test" } ]
        }
      ],
      "externalProjectPath": "<WORKSPACE>/"
    }
  ],
  "libraries": [
    {
      "name": "@maven//:com_google_guava_guava",
      "type": null,
      "roots": [
        { "path": "/ob/external/rules_jvm_external++maven+maven/v1/guava/guava-32.0.1-jre.jar" },
        { "path": "/ob/external/rules_jvm_external++maven+maven/v1/guava/guava-32.0.1-jre-sources.jar", "type": "SOURCES" }
      ]
    },
    {
      "name": "@maven//:junit_junit",
      "type": null,
      "roots": [ { "path": "/ob/external/rules_jvm_external++maven+maven/v1/junit/junit-4.13.2.jar" } ]
    },
    {
      "name": "rules_kotlin_kotlin-stdlibs",
      "type": null,
      "roots": [
        { "path": "/ob/external/rules_kotlin++rules_kotlin_extensions+com_github_jetbrains_kotlin/lib/kotlin-stdlib.jar" },
        { "path": "/ob/external/rules_kotlin++rules_kotlin_extensions+com_github_jetbrains_kotlin/lib/kotlin-stdlib-sources.jar", "type": "SOURCES" }
      ]
    }
  ],
  "sdks": [
    {
      "name": "bazel-jdk",
      "type": "JavaSDK",
      "version": "21",
      "homePath": "/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64",
      "additionalData": ""
    }
  ],
  "kotlinSettings": [
    {
      "name": "Kotlin",
      "sourceRoots": [],
      "configFileItems": [],
      "module": "bazel-workspace",
      "useProjectSettings": false,
      "implementedModuleNames": [],
      "dependsOnModuleNames": [],
      "additionalVisibleModuleNames": [],
      "productionOutputPath": null,
      "testOutputPath": null,
      "sourceSetNames": [],
      "isTestModule": false,
      "externalProjectId": "",
      "isHmppEnabled": false,
      "pureKotlinSourceFolders": [],
      "kind": "default",
      "compilerArguments": "J{\"jvmTarget\":\"21\",\"languageVersion\":\"2.1\",\"apiVersion\":\"2.1\",\"optIn\":[],\"pluginClasspaths\":[\"/ob/external/rules_kotlin++rules_kotlin_extensions+com_github_jetbrains_kotlin/lib/kotlinx-serialization-compiler-plugin.jar\"],\"pluginOptions\":[]}",
      "additionalArguments": null,
      "scriptTemplates": null,
      "scriptTemplatesClasspath": null,
      "outputDirectoryForJsLibraryFiles": null,
      "targetPlatform": null,
      "externalSystemRunTasks": [],
      "version": 5,
      "flushNeeded": false
    }
  ],
  "javaSettings": [
    {
      "module": "bazel-workspace",
      "inheritedCompilerOutput": false,
      "excludeOutput": true,
      "languageLevelId": "JDK_21",
      "manifestAttributes": {}
    }
  ]
}
```

Phase 2, per-target modules (hirschgarten-style):
- One module per imported target, e.g. `kotlin.library` and `kotlin.library_test`.
- `{"type":"module","name":"kotlin.library","scope":"compile"}` replaces jar dependencies between workspace targets.
- `associates` maps to `"additionalVisibleModuleNames": ["kotlin.library"]` plus `"isTestModule": true` on the test's `kotlinSettings`.
- Each module gets its own `compilerArguments` and plugins.
- Requires de-duplicating content roots when several targets share a directory. Hirschgarten merges them. In IntelliJ, two modules must not own the same content root.

### Writer rules (all derived from §2)
- Emit every `R` key, with `null` where allowed. Emit no other keys. Sort everything so the output is byte-stable.
- Content roots = the top-level source roots, one per root, each listing its nested source roots. **Never** use `<WORKSPACE>/` as a content root: kotlin-lsp would index the whole monorepo.
- Libraries:
  - Drop the outputs of imported workspace modules (`module_needs_output_jar` jars). Those are for jdtls only. Here they would duplicate the module's own classes.
  - Keep `<label>_generated` jars (annotation processing and kapt output), external jars, jars beyond `import_depth`, and the stdlib.
  - Prefer full class jars over `header_*`/ijar jars when both are known.
  - Always add `SOURCES` roots.
- Use dependency scope `compile`. Use `test` only for test-only dependencies, once the model tracks them. Never use `runtime`.
- SDK = `JvmModel.jdk_home`, with `roots` omitted. If `jdk_home` is unknown, use `{"type":"inheritedSdk"}` and omit `sdks`. The server falls back to `defaultSdk` or detection.
- Compiler arguments:
  - Take `jvmTarget`, `languageVersion`, `apiVersion`, `optIn`, `pluginClasspaths` and `pluginOptions` from the aspect's `kotlin_target_info`: `kotlinc_opts`, `language_version`, `kotlinc_plugin_infos[].plugin_jars`/`kotlinc_plugin_options` (`third_party/intellij-aspect/modules/kotlin_info.bzl:265-300`).
  - The reducer currently keeps only `kotlin: bool` (`crates/gd-sync/src/reduce.rs:237`). Extend `InfoSummary`/`JvmModel` to keep them.
  - In the flat phase, use the most common value.
- Use `<WORKSPACE>/` for paths inside the project root. Use absolute paths for output-base paths. Apply `rebase_model` first when the project root is below the workspace root.

---

## 4. Plugin wiring (no host change)

1. Sync. When `JvmModel.kotlin_present`, write `<project root>/workspace.json` through the same ownership/hash path as `.classpath` (`gd_model_writers::ownership`). Add `/workspace.json` to `GITIGNORE_ENTRIES`. Never overwrite a user-owned file. An Nx repo, for example, has its own `workspace.json`; there, report "Kotlin model not written (workspace.json is user-owned)".
2. Later syncs only rewrite the file. kotlin-lsp re-imports by itself.
3. Optional fallback, for the first write after kotlin-lsp already started without a model:
   - Add optional capability `lsp:kotlin-lsp` with reason "Asks the Kotlin language server to re-read the generated workspace.json after a sync".
   - Call `language-servers.request(project, "kotlin-lsp", "intellij/reloadWorkspace", {"initializationOptions": {}})`. `not-found` means the server is not running, so it will read the file when it starts.
   - Caveat: the reload replaces the server's initialization options with the ones sent. OpenIDEA sends none by default, so `{}` is equivalent. User-set `[languageServers.kotlin-lsp] initializationOptions` would be lost until the next restart.
4. Optional settings patch, for repos with a root `pom.xml`/`build.gradle` or `.idea/modules.xml`: `[languageServers.kotlin-lsp] initializationOptions = { buildTools = { "file:///<root>" = "json" } }`. It is applied on reopen. INFERRED: the URI must match exactly, with or without a trailing slash.

## 5. jdtls and Java→Kotlin

- **Resolution already works.** `module_needs_output_jar` puts Kotlin targets' jars, with `sourcepath=<…>-sources.jar`, on `.classpath` (`crates/gd-sync/src/model.rs:660`, fixture `crates/gd-model-writers/tests/data/eclipse/classpath.xml`). JDT reads the class files, so Java sees Kotlin types and members, and gets completion for them.
- **Navigation lands in a library view, not the project file.**
  - OpenIDEA's `library_sources` (`crates/ide-lsp/src/lib.rs:541`) rewrites `jdt://contents/…` hits to project `.kt` files **only when the class comes from a class folder** (`library_source::folder_class` requires `folder.is_dir()`, then calls `project_class_source(root, pkg, class)`).
  - For jar entries you get the decompiled class. With an attached `-sources.jar`, the "attached source" virtual document shows the `.kt` inside the jar (`source_in_archive`), read-only.
- **kotlin-bridge does not apply.**
  - `java/kotlin-bridge` is a JDT delegate command, `openidea.kotlin.replace`. Its arguments are absolute *directories*.
  - The host drives it only for Maven projects (`crates/ide-host/src/kotlin_bridge.rs`, `crates/ide-build/src/kotlin_bridge.rs` isolated Maven build).
  - Plugins cannot call `workspace/executeCommand` (`plugin_requests.rs`), and nothing gives Bazel targets to the bridge.
- **Fix we can do ourselves (optional).** Copy the bridge's trick:
  - Unzip each Kotlin module's full class jar into `.bazelbsp/kotlin-classes/<target-hash>/`. Do it only when the jar hash changes.
  - Emit `<classpathentry kind="lib" path="/abs/.bazelbsp/kotlin-classes/<hash>" sourcepath="…-sources.jar"/>` instead of the jar.
  - JDT then reports class-folder handles, and OpenIDEA jumps to the workspace `.kt`.
  - Costs: extraction I/O on each sync, and `project_class_source` walking the source tree on each navigation (slow on big monorepos). Check the JDT handle format in a real session first (INFERRED from `folder_class`).
- Kotlin→Java navigation is solved by §3: kotlin-lsp analyzes Java sources in the module's source roots natively.

## 6. Risks

1. **Upstream durability.** JetBrains calls JSON import "temporary … might be dropped". The source has been closed since 2026-11-04, and the schema is unversioned. Mitigations:
   - Gate the feature on the `kotlin-lsp --version`.
   - Keep the `.classpath` path.
   - Add an e2e golden test that imports our file and round-trips it through `exportWorkspace`.
   - Re-check the jar with `javap` (§2) when kotlin-lsp is upgraded.
2. **Strict decoding.** One wrong key or type silently disables everything. The server reports a parse error, which shows in `intellij/importLog` and as a FAILED folder in `workspaceImportState`. The plugin should read that back and surface it, or at least log it.
3. **Root detection.** Nested Gradle or Maven builds split the repo into several kotlin-lsp instances. A root Gradle/Maven/JPS model wins over JSON. See §1 pitfalls.
4. **First write after start.** INFERRED: may need `intellij/reloadWorkspace` or a server restart (§4.3).
5. **Compiler plugins.** INFERRED from IntelliJ K2 behaviour: only plugins bundled with the IDE are loaded (serialization, compose, all-open/no-arg, parcelize, …), matched by jar name. rules_kotlin jar names must match, and custom plugins are ignored. Verify serialization and compose on a sample.
6. **Flat-module trade-offs.** Phase 1 shows no `internal`-visibility errors across targets. Main and test separation is by root type only, and test-only dependencies are visible everywhere. Duplicate classes appear if module output jars leak into `libraries`.
7. **Unbuilt jars.** Jars that are not built yet raise "Couldn't resolve some dependencies". Write only the jars the sync built (`opts.built`), as `.classpath` already does.
8. **Scale.** Indexing cost follows content roots plus libraries. Keep to the imported set (project view `directories`/`import_depth`).
9. **EULA.** v271 standalone requires a one-time `--eula=<hash>` acceptance per user and machine (`intellij-server --help`). OpenIDEA's `kotlin.toml` passes only `--stdio`, so a first-time user's server may refuse to start. This is unrelated to our file, but it affects testing. I did **not** accept the EULA, so the server was not run here. The live behaviour in §1 and §4 (watcher, first-write reload) still needs a manual check.

## 7. Suggested work items

- `gd-sync`:
  - Keep the Kotlin fields of `kotlin_target_info` (opts, language/api version, plugin jars and options, associates, stdlib_jars).
  - Tag `JvmLibrary` origin as module-output, generated, external or stdlib.
- `gd-model-writers`: add `kotlin_lsp_workspace()` with golden tests (`tests/data/kotlin-lsp/workspace.json`), and `GITIGNORE_ENTRIES += "/workspace.json"`.
- plugin: write the file on sync. Optional: `lsp:kotlin-lsp` plus the `intellij/reloadWorkspace` fallback, and surfacing import failure.
- docs: update `verify-project-model.md` §(f) and DESIGN.md A23 from "no route" to "workspace.json".
- Later: per-target modules; the class-folder jdtls navigation trick (§5).

Local artefacts, read-only:
- `/tmp/klsp-research/kotlin-lsp` (HEAD)
- `/tmp/klsp-research/snap` (last open importer source, incl. `workspace-import/test/testData/**/workspace.json`)
- `/tmp/klsp-dl/x/kotlin-server-271.3588.0` (unpacked release)
- `/tmp/klsp-dl/wi` (extracted `com/jetbrains/ls/imports/json/*.class`)

## 8. Spike result (2026-12-13, WP45): compiler plugins from Maven, `generated` source roots, `javaSettings`

Setup: `fixtures/ws-proto` synced by gleisdreieck-daemon (no prior `bazel build`), kotlin-server **271.3588.0** driven
by `tools/lsp-probe` (`intellij-server --stdio`). rules_kotlin 2.1.9 runs the Kotlin **2.1.21** compiler (not the
embeddable one), so the plugin artifact is `org.jetbrains.kotlin:kotlin-serialization-compiler-plugin:2.1.21` from a
second `rules_jvm_external` repository (`maven_tc`), applied with `kt_compiler_plugin`.

- **A Maven-named plugin jar is applied.** `pluginClasspaths` names the downloaded
  `…/maven_tc/v1/…/kotlin-serialization-compiler-plugin-2.1.21.jar` (the `processed_` jar mapped back through
  `raw_repository_jar`). With it, `Settings.serializer()` of a `@Serializable` class resolves and `Settings.kt` has 0
  errors. Control: the same `workspace.json` without `pluginClasspaths` gives `Unresolved reference 'serializer'`.
  Whether kotlin-lsp loads that jar or substitutes its bundled serialization plugin by name cannot be told apart from
  outside; either way a Maven-sourced kotlinx-serialization works. A custom (non-bundled) plugin was not tested; the
  status does not flag it yet.
- **`sourceRoots[].generated = true`** is accepted (no import error); the materialised protoc and grpc-kotlin sources
  under `.bazelbsp/gensrc/jvm/<h>` resolve from `.kt` files (`HelloRequest.newBuilder`, `GreeterCoroutineStub`).
- **`javaSettings`** with `languageLevelId: "JDK_21"`, `inheritedCompilerOutput`, `excludeOutput` and
  `manifestAttributes: {}` per module is accepted.
- **rules_kotlin fills `KtJvmInfo.language_version` with the toolchain's API version** (`jvm/compile.bzl`:
  `language_version = toolchains.kt.api_version`), so the IA aspect's `language_version` *and* `api_version` both carry
  the API version. The companion aspect reads both from the toolchain (`gd_kotlin`); a toolchain with
  `api_version = "1.9"`, `language_version = "2.1"` now gives `"apiVersion":"1.9","languageVersion":"2.1"`.
- **Supertypes resolve in the declaring module.** A use of a generated grpc-kotlin stub reported "Cannot access
  'io.grpc.kotlin.AbstractCoroutineStub' which is a supertype …" until the `gen.` module also listed the libraries of
  the modules depending on it (`widen_generated_modules`): the generated code's own runtime was built from source.
