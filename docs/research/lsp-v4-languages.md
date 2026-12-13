# LSP v4: Bazel as the single source of truth for every language server

Date: 2026-12-13. This is read-only research. No code was changed.

Goal (product owner): **whatever a language server consumes is derived from the Bazel configuration, and only from it.** That covers source roots, classpath, generated code, compiler flags and plugins, toolchain versions, include paths, interpreters and build tags. For each language this document lists four things:
- what the server needs in order to be correct;
- what gleisdreieck passes today, with the code that does it;
- what the aspect, BEP, aquery or cquery can supply;
- the gap between them.

The sections are ranked by value for the reference user: bzlmod, Kotlin TeamCity plugins, Java, Go, a lot of proto/grpc, and two `rules_jvm_external` repositories.

Tags:
- **[code]**: read in this repository.
- **[aspect]**: read in `third_party/intellij-aspect`.
- **[OI]**: read in `_ref/openidea`.
- **[EXT]**: well-known behaviour of a third-party tool. It was not re-verified here.
- **[INFERRED]**: a reasoned guess that still needs a spike.

Abbreviations:
- `M` = `crates/gd-sync/src/model.rs`
- `R` = `crates/gd-sync/src/reduce.rs`
- `I` = `crates/gd-sync/src/info.rs`
- `W` = `crates/gd-model-writers/src/`
- `IA` = `third_party/intellij-aspect/`

---

## 0. TL;DR (ranked)

| # | Area | Today | Biggest gap | Fix (sketch) |
|---|---|---|---|---|
| 1 | **Generated JVM code (proto/grpc/APT/KSP)**, which affects both jdtls and kotlin-lsp | It arrives only as module output jars or `<label>_generated` jars. They exist only after "Build and Sync" (`M:796`, diagnosis B1/B8). | Without a full build, every `*Proto`/`*Grpc` type is unresolved in Java and Kotlin. | A companion aspect output group `gd-gensrc` that builds **only** the protoc/genrule actions (srcjars, no javac or kotlinc). Unpack the srcjars into `.bazelbsp/gensrc/…` and feed them as *generated source roots* to `.classpath` and `workspace.json` (§1). |
| 2 | **Kotlin (kotlin-lsp)** | Per-target modules, friends, `jvmTarget`/language version/opt-in/compiler plugins (`W/kotlin_lsp.rs:67`). | (a) The plugin jars of Maven-sourced compiler plugins point at `bazel-out` files that exist only after a build. (b) `apiVersion` is really the language version (aspect bug, `IA/modules/kotlin_info.bzl:281`). (c) There is no `javaSettings` language level per module. (d) KSP/kapt output appears only after a build. | Map plugin jars through `raw_repository_jar`, carry the language level from the toolchain, emit `javaSettings`, and use the gensrc route (§2). |
| 3 | **Java (jdtls)** | One flat Eclipse project. The level comes from javacopts only (`R:204`, `M:829`). The JDK goes through settings.toml once. | (a) The two Maven repos collide in one flat classpath (first entry wins). (b) There is no level when it is set by the toolchain or `--java_language_version` (B9). (c) The JDK API is the IDE's JRE_CONTAINER, not the Bazel bootclasspath. (d) No annotation processing. | Keep `toolchain.source_version`. Name the JRE container by the level. Add generated roots. Long-term, use per-module Eclipse projects (§3). |
| 4 | **Go (gopls)** | A `gopackagesdriver` wrapper plus settings (`W/go.rs:73`). | The wrapper runs `bazel run` **without the project view's `build_flags`/`--config`**. The driver therefore analyses a *different configuration* than the sync: build tags, cgo and `select()` differ, and the Bazel analysis cache is discarded on every switch. GOROOT is not passed, although the model has it (`M:1527`). | Write the sync's flags into the script: `GOPACKAGESDRIVER_BAZEL_FLAGS`/`_BUILD_FLAGS`/`_QUERY_FLAGS`, and `bazel run <flags>`. Set `GOROOT` from `GoModel.goroot` (§4). |
| 5 | **Proto (buf lsp)** | Nothing. `protobuf_target_info` is parsed as an opaque `Value` (`I:330`) and then dropped. | buf only knows import roots from `buf.yaml`, and Bazel's `strip_import_prefix`/`import_prefix` and external proto repositories are invisible to it. | Generate `buf.yaml` (v2, `modules[].path` + `excludes`) plus a `.bazelbsp/proto/` symlink tree of *external* import paths, both taken from `source_mappings` (§5). |
| 6 | **Flags/configuration consistency** (cross-cutting) | The sync runs one `bazel build --aspects … <sync_flags> <build_flags>`, and the model *is* that configuration. | No fingerprint of the effective options is stored with the model, so staleness after a `.bazelrc` or `--config` change is invisible. The Go driver and jdtls's JDK escape the configuration. | Store `optionsParsed.cmdLine` + `build_flags` + `MODULE.bazel.lock` hash in the snapshot, and mark the LSP files stale. Write one `.bazelbsp/flags` file that every helper reads (§8). |
| 7 | Python (basedpyright) | Global `extraPaths`; interpreter in settings.toml once. | No `pythonVersion`, no per-target `executionEnvironments`, generated `_pb2.py` only after a build, and pip hubs merged. | §6 |
| 8 | C/C++ (clangd) | Nothing. `c_ide_info` and `c_toolchain_ide_info` are dropped (`I:326-328`); the `compile_commands` writer has no producer (`W/lib.rs:548`). | Everything. | Build `compile_commands.json` from the aspect, or from aquery `CppCompile` (§7). |
| 9 | Scala (Metals) | Scala jars only reach jdtls (`M:796`). | There is no Metals route. | Bloop JSON or BSP (§9). This has no value for this user. |

The **single most valuable change** for this user is §1, generated sources without javac. Because the proto/grpc types are what every Kotlin and Java file imports, §2 and §3 are worth little until §1 exists.

---

## 1. Generated JVM code: proto, grpc, annotation processing, KSP

### 1.1 What the servers need
- **jdtls:** generated `.java` either as a source folder (`kind="src"`, and it compiles them itself) or as a class jar with a `sourcepath`.
- **kotlin-lsp:** generated sources as a module source root (`SourceRootData.generated=true` exists in the schema, `docs/research/kotlin-lsp-import.md` §2), or a library with CLASSES and SOURCES roots.

### 1.2 What we pass today [code]
- `java_proto_library` and `java_grpc_library` in the main repository are JVM modules without sources:
  - `is_jvm_module` is true because they are not external (`M:492`).
  - `module_needs_output_jar` → `unknown_without_sources` (`M:796-812`).
  - So their **output jar** goes on `.classpath` as `LibOrigin::Module`, with the `-src.jar` as `sourcepath`.
- APT and KSP output goes in as the `<label>_generated` library (`M:1041-1043`, `M:1226-1266`).
- `pick_jar` uses `interface_jars[0]` after an analysis-only sync (`M:732-739`). That jar exists only if something built it. The check samples 32 jars (diagnosis B1).
- Generated sources are never source roots: `Place::Output` is skipped (`M:800`, diagnosis B8).
- External proto libraries (`@com_google_googleapis//…:*_java_proto`) are libraries with `bazel-out` jars. `raw_repository_jar` cannot map them (`M:779-793`), because they are compiled, not downloaded.

### 1.3 What Bazel can provide
- **Aspect [aspect]:**
  - `java_common.jars[].source_jars` carries the protoc srcjar, for example `foo_proto-speed-src.jar` (`IA/modules/java_info.bzl:82-90`; seen in `verify-project-model.md:183`).
  - `generated_jars[].source_jars` carries the APT `generated_source_jar` (`java_info.bzl:97-105`), and for Kotlin also KSP's `additional_generated_source_jars` (`kotlin_info.bzl:206-227`).
  - All of these files are put into the **`intellij-build`** output group together with the class and compile jars (`java_info.bzl:107-130`, `kotlin_info.bzl:229-264`). There is no group for "sources only".
  - `intellij/aspect.bzl:114-122` also adds every non-source file in `srcs`, such as genrule outputs, to `intellij-build`.
- **The vendored aspect has only** `intellij-info`, `intellij-sync`, `intellij-build`, `intellij-debug` and `intellij-cc-tools` (`IA/common/output_groups.bzl:17-21`). The old bazelbuild/intellij `intellij-resolve-java` and `intellij-compile-java` groups are gone.
- **Cost model:**
  - A protoc srcjar costs one `GenProto`/`JavaProtoCompile`-class action per proto target. These are cheap and remote-cacheable.
  - The class jar needs javac or turbine over very large generated files. A Kotlin ABI jar needs kotlinc.
  - APT and KSP outputs *are* the output of javac or kotlinc. There is no cheap route for them; they need the real compile.
- **aquery:**
  - `bazel aquery 'mnemonic("GenProto|JavaProto.*|Genrule", deps(<scope>))' --output=jsonproto` lists the generated outputs and the actions that produce them.
  - That is useful for diagnostics ("which actions would gensrc run"), but it cannot build anything [EXT].

### 1.4 Gap and proposal
1. **Companion aspect, not a patch.** D9 allows exactly one patch to the vendored aspect (`IA/PATCHES.md`). Add our own file `.bazelbsp/gd_gensrc.bzl` with an aspect that propagates along `deps`/`exports`/`runtime_deps` and returns `OutputGroupInfo(gd-gensrc = …)`. It contains:
   - the `java_outputs[].source_jars` of JavaInfo targets **without source `srcs`** (proto, grpc, and custom rules that only wrap generated sources);
   - non-source files in `srcs` of `java_*`/`kt_jvm_*` (genrule `.java`/`.kt`/`.srcjar`);
   - Go `go_generated_srcs` (§4) and Python/C++ generated files (§6, §7) for the same mechanism.

   Run it in the sync build as a second `--aspects` value, with `--output_groups=intellij-info,gd-gensrc`. Add `--remote_download_regex` for `.*-src\.jar$|.*\.srcjar$`, as is already done for info files (`crates/gd-bazel-cli/src/builders.rs:23`).
2. **Unpack** each srcjar into `.bazelbsp/gensrc/jvm/<target-hash>/`, which is a native daemon job. Add it as:
   - `.classpath`: `kind="src"` with `path=".bazelbsp/gensrc/jvm/<h>"` and an Eclipse attribute `ignore_optional_problems=true`. The Eclipse classpath rule needs the folder to be inside the project, and it is.
   - `workspace.json`: a source root of the owning module (or of a synthetic module `gen.<label>`) with `"generated": true`.
   - Drop the module output jar for these targets. This removes the dependency on built jars for proto/grpc.
3. **Runtime libraries:** protobuf-java and grpc-java are ordinary Maven deps. They already resolve without a build through `raw_repository_jar`.
4. **APT and KSP stay build-only.** Document that. Optionally offer "Build generated code" as `bazel build --output_groups=intellij-build` scoped to the targets that have `has_api_generating_plugins` (`IA/modules/java_info.bzl:92-95`, field `java_provider.has_api_generating_plugins`, `I:93`).
5. **Size guard.** Generated proto code can be millions of lines. The jdtls indexing cost is real, so cap it and fall back to the srcjar-as-`sourcepath` + built jar route for oversized targets [INFERRED].

---

## 2. Kotlin: kotlin-lsp (`workspace.json`)

| Need | Today [code] | Bazel can provide | Gap |
|---|---|---|---|
| Source roots per module | `lsp_modules`: per-target or per-directory modules (`M:1152`) | `srcs` | ok |
| Classpath per module, two Maven repos | Per-module `libraries` closure, majority ordering, raw repository jars (`M:934`, `M:779`) | `deps` + `java_common.jars` | ok (jvm-spike §4 verified) |
| `internal` visibility | `associates` → `additionalVisibleModuleNames` (`W/kotlin_lsp.rs:91`) | `kotlin_target_info.associated_targets` | ok |
| `jvmTarget`, `languageVersion`, opt-ins, analysis `-X` flags | `kotlin_opts` (`M:886`); `-X` allow-list `ANALYSIS_X_FLAGS` (`M:861`) | `kotlinc_opts` = `kotlinc_options_to_flags(toolchain or target kt_kotlinc_options)` (`IA/modules/kotlin_info.bzl:38-49`) | ok, but the allow-list is hand-maintained and new analysis-relevant `-X` flags are dropped silently |
| `apiVersion` | Copied from the aspect | The aspect writes **`language_version` into `api_version`** (`kotlin_info.bzl:281`, "API version currently not exposed") | An `-api-version` in `kotlinc_opts` still wins (`M:906`). Otherwise apiVersion is wrong whenever the toolchain sets `api_version` ≠ `language_version`. Read it from `kotlinc_opts`/the toolchain in a companion aspect. |
| **Compiler plugins** (kotlinx-serialization, compose, allopen/noarg/Spring, parcelize) | `pluginClasspaths` + `pluginOptions` (`W/kotlin_lsp.rs:67-88`) | `kotlinc_plugin_infos[].plugin_jars/options` from `KtCompilerPluginInfo` (`kotlin_info.bzl:101-120`), including `exported_compiler_plugins` of direct deps | (a) The plugin jars are put in `intellij-build` only (`kotlin_info.bzl:236-239`). A Maven-sourced plugin (`@maven//:org_jetbrains_kotlin_kotlin_serialization_compiler_plugin_embeddable`) resolves to `bazel-out/…/processed_*.jar`/`header_*.jar`, which is **missing without a build**. `KotlinOpts.plugin_classpaths` is *not* passed through `raw_repository_jar` (`R:291-305`). (b) [INFERRED] IntelliJ-based K2 analysis (kotlin-lsp) by default loads only its **bundled** versions of known plugins, matched by jar name (serialization, compose, allopen, noarg, sam-with-receiver, lombok, parcelize, …). A `processed_` prefix or a custom plugin may not be recognised, and a custom (non-bundled) plugin is ignored. **Spike:** kotlinx-serialization from the rules_kotlin compiler repository versus from Maven. |
| Annotation processing / KSP output | `<label>_generated` library (`M:1243-1266`) | `generated_jars` incl. KSP `additional_generated_source_jars` (`kotlin_info.bzl:206-227`) | Exists only after a build (§1.4 item 4) |
| Generated proto/grpc Kotlin & Java | As libraries (module output jars excluded from `workspace.json`, `W/kotlin_lsp.rs` `library_roots`) | §1 | **Missing without a build:** the proto *module* gets no source root and its jar is excluded. So a `kt_jvm_library` depending on `java_proto_library` sees nothing until §1 lands. This is the top item for the TeamCity plugins. |
| JDK | One `bazel-jdk` SDK = the most frequent toolchain `java_home` (`M:1351`) | `java_toolchain_info.java_home_path`, `boot_classpath_java_home_path` (`IA/modules/java_toolchain_info.bzl:27-33`) | `boot_classpath_java_home_path` (the API the code compiles against with `--java_runtime_version`) is ignored. `source_version` is not kept (`R:247-264`). |
| Java language level per module | none (no `javaSettings`) | javacopts, toolchain `source_version` | Emit `JavaSettingsData.languageLevelId` (schema in `kotlin-lsp-import.md` §2) for mixed modules |
| Kotlin stdlib | `rules_kotlin_kotlin-stdlibs` from graph targets (`M:819`) | `kotlin_target_info.stdlib_jars` (`kotlin_info.bzl:130-180`) | `stdlib_jars` is parsed (`I:165`) but not used. Use it instead of the graph-label heuristic (diagnosis D3). |

---

## 3. Java: jdtls (`.project`, `.classpath`, `.settings/org.eclipse.jdt.core.prefs`)

| Need | Today [code] | Bazel can provide | Gap |
|---|---|---|---|
| Source roots | Package-root derivation (`M:323`, `M:635`) | `srcs` + package read | ok (diagnosis B6 edge cases remain) |
| Classpath | One flat project: transitive compile closure of all modules, majority ordering for duplicates (`M:1050-1082`, `M:934`) | Per-target `deps` | **Two `rules_jvm_external` repos:** jdtls resolves every file against one classpath, so the first version wins for all files (jvm-spike §0.4). The real fix is one Eclipse project per module group, with project references, which is a large change. Majority ordering is a mitigation. |
| Language level | `-source/-target/--release` from `javac_opts` only (`R:204-222`, `M:829`); `--enable-preview` kept but not written | `java_toolchain_info.source_version/target_version` (`IA/modules/java_toolchain_info.bzl:27-28`); `compilation_info.javac_options` already merges the toolchain's javacopts (`java_info.bzl:58-70`) | `source_version` is dropped in `reduce_jvm` (`R:263`), so `--java_language_version=21` with no javacopts gives no compliance (diagnosis B9). Also the **highest** level of all modules wins globally. |
| JDK API | `JRE_CONTAINER` default; the JDK only via `apply-ide-settings` + reopen (`W/settings.rs:75`) | `boot_classpath_java_home_path` | Name the container `JavaSE-<level>` (`W/lib.rs:160` `jre_container_name` exists) and point it at the Bazel bootclasspath JDK |
| Annotation processors (Lombok, AutoValue, Dagger, Immutables) | `_generated` jars after a build | `has_api_generating_plugins` only. Processor classes and path are **not** emitted by the aspect. aquery `Javac` + `--include_param_files` shows `--processors`/`--processorpath` [EXT] | jdtls runs no APT. Lombok in particular needs the `-javaagent` on jdtls itself, which is an OpenIDEA launch setting, not a project file [INFERRED]. |
| `--add-exports`/`--add-opens` | dropped | `java_common.javac_opts` (`java_info.bzl:49-70`) | Low value. jdtls ignores them for analysis mostly. |
| Generated sources | §1 | §1 | §1 |
| Kotlin classes from Java | Kotlin module output jars (`M:1037-1040`) | ABI jar needs kotlinc | Build-only. This is acceptable: kotlin-lsp serves `.kt` files. |

---

## 4. Go: gopls (rules_go `gopackagesdriver`)

| Need | Today [code] | Bazel can provide | Gap |
|---|---|---|---|
| Packages, files, import paths, deps | Delegated to rules_go's driver: `.bazelbsp/gopackagesdriver.sh` → `bazel run @rules_go//go/tools/gopackagesdriver` (`W/go.rs:73-118`). `GoModel.packages` is computed (`M:1506`) but **no writer uses it**. | The driver's own aspect (`go_pkg_info_aspect`, output groups `go_pkg_driver_json_file`, `_srcs`, `_export_file`, `_stdlib_json_file`) [EXT] | ok. The driver is the right source of truth for Go. |
| Build tags, cgo, GOOS/GOARCH, `select()` | Whatever `bazel run` without flags resolves to | `--@rules_go//go/config:tags=…`, `--define gotags=…`, `--platforms`, `--config=…` | **The script passes none of the project view's `build_flags`/`sync_flags`.** gopls's view can therefore differ from the sync and from the user's builds. The script also documents `GOPACKAGESDRIVER_BAZEL_BUILD_FLAGS` but leaves it to the user (`W/go.rs:82-87`). A configuration-changing difference also makes every driver call discard Bazel's analysis cache (the same effect `crates/gd-daemon/src/sync/flags.rs:1-4` guards against for `sync_flags`). **Fix:** bake `build_flags` into `GOPACKAGESDRIVER_BAZEL_BUILD_FLAGS` and `_QUERY_FLAGS` (the `bazel run` itself also gets them), and regenerate on change (`script_update`, `W/go.rs:176`, already exists). |
| Generated Go (go_proto_library, gomock, stringer genrules) | Through the driver, which builds `go_pkg_driver_srcs`/export files on demand [EXT] | aspect `go_target_info.sources` incl. `go_generated_srcs` (`IA/modules/go_info.bzl:47-63`) | ok, at the cost of driver builds. The first gopls load in a big repo triggers compiles of the deps' export data [EXT]. Optionally prebuild `go_pkg_driver_*` in the sync. |
| GOROOT / Go version | `GoModel.goroot` from `go_target_info.sdk_home_path` (`R:363-369`) — unused | ok | gopls runs `go env` and `go version` from PATH. rules_go's editor setup recommends pointing GOROOT at the Bazel SDK [EXT]. Write `[languages.go.modules.env] GOROOT` next to `GOPACKAGESDRIVER` (`W/settings.rs`). |
| Query scope | Driver default | project view `directories:` | `GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE` from `directories:` limits the driver's work [EXT] |

---

## 5. Proto: buf (`buf lsp serve`)

OpenIDEA runs `buf lsp serve` with root markers `buf.yaml`, `buf.work.yaml` and `buf.gen.yaml` and no `require-root-marker`, so it also starts at the project root without them (`_ref/openidea/languages/proto.toml:11-15`; `crates/ide-lsp/src/lib.rs:919-923`) [OI].

| Need | Today | Bazel can provide | Gap |
|---|---|---|---|
| Import roots (`import "foo/bar.proto"` → file) | none | `protobuf_target_info.source_mappings[] = {import_path, proto_file}` per `proto_library` (`IA/modules/protobuf_info.bzl:28-45`; `rules_proto_info.bzl` likewise), which reflects `strip_import_prefix`/`import_prefix` (`proto_common.get_import_path`) | `I:330` keeps it as `serde_json::Value`, and `reduce` drops it |
| External protos (googleapis, grpc, validate, envoy) | none | The same mappings for external `proto_library` targets. The files are under `$OB/external/<repo>/…` after fetch. | buf.yaml v2 module paths must be workspace-relative [EXT] |
| Well-known types | — | `@protobuf//:*_proto` | buf bundles the WKTs [EXT]. Skip them to avoid duplicates. |

**Proposal [INFERRED, needs a spike with buf ≥ 1.4x]:**
- Write `<root>/buf.yaml` (v2) under the ownership-hash rule, and never over a user's `buf.yaml`. It holds:
  - one module per distinct *import root* of workspace protos, i.e. the file path minus the import path: `.` for the default layout, `proto/` for `strip_import_prefix = "/proto"`, and so on;
  - `excludes: [bazel-*, .bazelbsp/gensrc]`;
  - one module `.bazelbsp/proto/ext`, a symlink tree `import_path → $OB/external/…/file` for external mappings only.
- buf follows symlinks by default (it has `--disable-symlinks`) [EXT].
- `import_prefix` (virtual paths) needs symlinks for workspace files too, because the import path is not a directory prefix. Put those into `.bazelbsp/proto/virt`, accepting that navigation opens the symlink path.
- Ship a `lint`/`breaking` section only if the user asks; it is not part of correctness.

---

## 6. Python: basedpyright (`pyrightconfig.json`)

| Need | Today [code] | Bazel can provide | Gap |
|---|---|---|---|
| Import roots | `imports` attr → workspace dirs + `bazel-bin/<dir>` for generated; `bazel-bin` (`M:1391-1446`) | `python_target_info.imports` / `py_ide_info.imports` (`IA/modules/python_info.bzl:47-112`) | Global only. Two targets with clashing top-level packages, or the same import root with different deps, are merged. Use `executionEnvironments` per root (shape in `verify-project-model.md` §c). |
| pip deps (rules_python `pip.parse`) | `site-packages` dirs of external `py_library` srcs, transitive (`M:1447-1490`) | srcs under `$OB/external/rules_python++pip+<hub>_<ver>_<pkg>/site-packages/…` (exist after fetch) | Two hubs (or two Python versions) are merged into one `extraPaths`, so the first one wins. Per-env split as above. |
| Interpreter / version | Interpreter → settings.toml `[languages.python] interpreter` once + reopen (`W/settings.rs:76`, `:240`). **Not** in `pyrightconfig.json` (`W/lib.rs:281-293`). | `python_target_info.interpreter(_path)`. `version` is the runtime's `python_version`, i.e. `"PY3"` (major only) (`python_info.bzl:105`). The minor version is in rules_python's `py_runtime.interpreter_version_info` [EXT], which the aspect does not emit. | Write `pythonVersion` into `pyrightconfig.json`. Get the minor version from a companion-aspect field, else from the toolchain repo name (`python_3_11`). |
| Generated Python (`py_proto_library`, genrules) | `bazel-bin` roots (exist only after a build) | `generated_sources` of source-less targets (`python_info.bzl:47-100`) and `intellij-build` | Build-only today. `gd-gensrc` (§1.4) can build `_pb2.py`/`_pb2_grpc.py` cheaply. Add `bazel-bin/external/<repo>` roots for external generated packages. |
| Stubs (`types-*`, `.pyi`) | via site-packages | — | ok |

---

## 7. C/C++: clangd (`compile_commands.json`)

clangd uses `compile_commands.json` as a root marker, and OpenIDEA adds no `--compile-commands-dir` when the file is at the project root (`verify-project-model.md` §e, `_ref/openidea/crates/ide-host/src/project.rs:142-159`). Never write `buildServer.json`, because sourcekit-lsp `replaces = ["clangd"]` (`_ref/openidea/languages/cpp.toml`) [OI].

| Need | Today | Aspect provides [aspect] | aquery provides | Gap |
|---|---|---|---|---|
| Per-file argv: defines, `-I`/`-iquote`/`-isystem` | nothing: `c_ide_info` is an opaque `Value` (`I:326`), not reduced | `compilation_context.{defines + local_defines, includes, quote_includes, system_includes + external_includes}`; rule `copts/conlyopts/cxxopts` (make-vars expanded) (`IA/modules/cc_info.bzl:36-80`) | exact `CppCompile` argv incl. feature-derived per-target flags (`aquery 'mnemonic("CppCompile", …)' --output=jsonproto --include_commandline`; builder already exists: `crates/gd-bazel-cli/src/builders.rs:338-353` (`aquery_cpp_compile`)) | everything |
| Compiler, toolchain flags, `-std=` | — | `c_toolchain_ide_info.{c_compiler, cpp_compiler, c_option, cpp_option (with --copt/--cxxopt), built_in_include_directory, sysroot, target_name}` and Xcode env (`IA/modules/cc_toolchain_info.bzl:81-163`) | in argv | — |
| Generated headers (`.pb.h`, genrule headers) | — | non-source `direct_headers` → `intellij-build` (`cc_info.bzl:109`); cc_proto via the aspect on `proto_library` (`cc_info.bzl:85-86`) | — | build-only. `gd-gensrc` can include them. |
| Hermetic toolchains (toolchains_llvm, zig, cross) | — | `c_compiler` path | argv[0] | clangd needs `--query-driver=<glob>` to ask a non-system driver for its builtin includes [EXT]. That is a launch arg, so the user must set it in `languageServers.clangd.args`, or the plugin writes `.clangd` `CompileFlags: Compiler`/adds `-isystem` for `built_in_include_directory` itself. |
| `directory` | — | — | execroot | `external/` and `bazel-out/` resolve against the execroot (`bazel info execution_root`) [code `W/lib.rs:546`]. Under bzlmod, `execroot/_main/external/*` symlinks may be missing before a build [INFERRED]. Rewrite `external/<repo>` → `$OB/external/<repo>` in the args. |

**Recommendation:** use the aspect route by default. It costs no extra Bazel command and uses the same configuration as the model. Use aquery as an "exact" option per shard, kept memory-bounded (D12, A24 note in `DESIGN.md:106`). The two routes take the same flags, so they stay consistent.

---

## 8. Keeping the model in sync with Bazel flags

**What already holds [code]:**
- Every LSP file is derived from one analysis:
  - `sync_build` = `bazel build --aspects=… --output_groups=intellij-info[,intellij-build] <sync_flags> <build_flags>` (`crates/gd-bazel-cli/src/builders.rs:186-224`);
  - `.bazelrc` (incl. `common --config=…`, `--enable_platform_specific_config`) applies automatically;
  - the options probe reads the rc-expanded `optionsParsed.cmdLine` from the BEP (`builders.rs:170-174`, DESIGN.md S2b).
- `select()` and platforms are resolved as the user's build would resolve them **with those flags**. Each info key carries its `configuration` (`I:29`).
- Multiple configurations of one label (target + exec, transitions) are merged, with the target configuration primary (`crates/gd-sync/src/graph.rs:5-7`, `:81`).

**Gaps:**
1. **Helpers outside the sync** ignore the flags:
   - the Go driver (§4);
   - jdtls's JRE (§3);
   - clangd's `--query-driver`, once it exists (§7).

   **Fix:** write `.bazelbsp/flags` (one flag per line: `sync_flags` + `build_flags` minus output-only flags). The driver script reads it at run time (`$(cat …)`), so a flag change needs no settings.toml edit and no reopen.
2. **No fingerprint.** Store `hash(optionsParsed.cmdLine, build_flags, sync_flags, MODULE.bazel.lock)` in the snapshot (`crates/gd-sync/src/snapshot.rs`). When the options probe after a `.bazelrc` change gives a different hash, show "Language-server files reflect old Bazel flags — Sync" in the status. The probe already reruns on `.bazelrc` changes (DESIGN.md S2b).
3. **`--config` per user.** `build_flags` from `.bazelproject` plus `try-import %workspace%/user.bazelrc` both reach the sync. Nothing else is needed, apart from documenting that `--config` belongs in `build_flags`, not in `sync_flags`: `sync_flags` that change the configuration discard the analysis cache (`crates/gd-daemon/src/sync/flags.rs:1-4`).
4. **Platform-specific `select()`** (e.g. linux-only srcs on a mac). The model shows the host platform's view, which matches what builds. A second platform would need a second sync with `--platforms`, which is out of scope.
5. **Staleness between syncs.** BUILD edits change deps but not the LSP files until the next sync. The daemon's T2/T3 incremental sync (DESIGN-v3 §5) already targets this. The writers are byte-stable, so frequent rewrites are cheap (`W/lib.rs:6-8`).

---

## 9. Scala: Metals (low value here)

- **Host [OI]:** `languages/scala.toml` markers are `build.sbt`, `build.sc`, `build.mill`, `project.scala`, `pom.xml` and `build.gradle`. There is no Bazel marker and no BSP client. `workspace/executeCommand` is refused, so `metals.bsp-switch` is impossible (`verify-project-model.md` §g).
- **Aspect [aspect]:**
  - `scala_target_info.{scalac_opts (toolchain + target + plugin options), compiler_classpath (the Scala version is derivable from the compiler jars), scalatest_classpath_targets}` (`IA/modules/scala_info.bzl:126-172`);
  - jars and generated jars through `java_common`.
  - It is parsed (`I:177`) but not reduced.
- **Route [INFERRED]:**
  - Write `.bloop/<module>.json` (Bloop config: sources, classpath, `scala.{version, options, jars}`, `java.options`, `platform.config.home`). Metals imports Bloop projects without sbt.
  - Bloop compiles independently of Bazel. That duplicates work but gives diagnostics.
  - Alternatively, use a third-party Bazel BSP server with `.bsp/*.json`.
  - Both need a spike and are irrelevant to the reference user.

---

## 10. Work items, in order

1. `gd-gensrc` companion aspect + srcjar unpack + generated source roots in `.classpath`/`workspace.json` (§1). This unblocks proto/grpc in Java and Kotlin without javac.
2. Go driver flags from `.bazelbsp/flags`, plus `GOROOT` (§4, §8.1). This is a small change and fixes a silent configuration mismatch.
3. Kotlin: pass plugin jars through `raw_repository_jar`; use `stdlib_jars`; fix `apiVersion`; emit `javaSettings`. Then run a spike on bundled-plugin recognition in kotlin-lsp (§2).
4. Java: keep `source_version`/`boot_classpath_java_home_path` in `JvmSummary`, and use a level-named JRE container (§3).
5. Options fingerprint + stale status (§8.2).
6. buf.yaml + proto symlink tree (§5; spike first).
7. Python `pythonVersion` + `executionEnvironments` (§6).
8. C/C++ `compile_commands.json` from `c_ide_info`/`c_toolchain_ide_info` (§7).
9. Scala/Bloop (§9), on demand only.
