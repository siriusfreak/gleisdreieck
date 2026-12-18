# gleisdreieck — Design v4 (delta): Bazel as the single source of truth for language servers

Status: **draft v4.0**, 2026-12-13; **0.2.0 (unreleased, 2026-12-18)**: Project Structure and BUILD-file indexing
through the host API of OpenIDEA 0.1.61 (plugin API 1.24), [§2.9](#29-project-structure-and-the-document-index-through-the-host-api-020).
A delta on [`DESIGN.md`](DESIGN.md) v2.1 and
[`DESIGN-v3-daemon.md`](DESIGN-v3-daemon.md) v3.2. Where this document is silent, they hold.

Inputs:
- [`research/lsp-v4-languages.md`](research/lsp-v4-languages.md) (per-language gaps, cited as **L§n**);
- [`research/lsp-v4-openidea-control.md`](research/lsp-v4-openidea-control.md) (host control surface, cited as **C§n**);
- [`research/lsp-v4-prior-art.md`](research/lsp-v4-prior-art.md) (other tools and licenses, cited as **P§n**);
- [`research/jvm-spike.md`](research/jvm-spike.md) and [`research/kotlin-lsp-import.md`](research/kotlin-lsp-import.md).

Code claims were re-checked against the tree at `bac8684`:
- The Go driver script has no flags. `driver_script` emits a bare `bazel run --tool_tag=… -- @rules_go//…`
  (`crates/gd-model-writers/src/go.rs:73-105`).
- `GoModel.goroot` is computed (`crates/gd-sync/src/model.rs:1527`) and never read by a writer.
- `reduce_jvm` keeps neither `source_version` nor `boot_classpath_java_home_path`
  (`crates/gd-sync/src/reduce.rs:247-267`).
- Kotlin plugin jars go through `r.abs`, not `raw_repository_jar` (`reduce.rs:291-299`).
- The aspect writes `language_version` into `api_version` (`third_party/intellij-aspect/modules/kotlin_info.bzl:281`).
- The vendored aspect has only the output groups `intellij-info`, `-sync`, `-build`, `-debug` and `-cc-tools`
  (`common/output_groups.bzl:17-21`).
- `inputs_key` hashes only the top-level `.bazelrc`, so imported rc files are missed (`crates/gd-daemon/src/sync/prep.rs:226-238`).
- The options probe keeps only two parsed values of `optionsParsed.cmdLine` and discards the rest (`prep.rs:538-560`).
- The snapshot has no options fingerprint (`crates/gd-sync/src/snapshot.rs:14-36`).
- The only server nudges are `java/projectConfigurationUpdate` (`plugin/src/effects.rs:501`) and
  `intellij/reloadWorkspace` (`plugin/src/jvm.rs:34`).

---

## 0. Decisions added in v4

| # | Decision |
|---|---|
| D29 | **One recorded configuration per project root.** The daemon records the effective Bazel configuration of each sync as an `EffectiveConfig` (§1.2). Its hash is the **options key**. Every file a language server consumes is derived from the snapshot taken under that key and from nothing else: no hand-written defaults, no IDE JRE, no flag-less helper invocations. |
| D30 | **One LSP model, many channels.** The pure crates turn the snapshot into one `LspModel` (`gd-sync`). Byte-stable writers in `gd-model-writers` render it into per-server **channels**: files that the server re-reads by itself (§1.3). Writers never call Bazel. |
| D31 | **Files first, nudges second, settings last.** We prefer a watched file. We send a reload nudge only through methods the host allows (`lsp:` own-namespace methods, C§1). `.openidea/settings.toml` is used only for launch-time values that have no file channel, and it is reported as "needs reopen" until upstream N7 lands. |
| D32 | **Generated sources come from our own companion aspect** `gd_gensrc` with output group `gd-gensrc`. It is not a patch of the vendored aspect: D9 allows only one patch. The group builds generator actions only (protoc, grpc plugin, genrule), never javac or kotlinc. The daemon materialises the outputs under `.bazelbsp/gensrc/`, as unpacked srcjars plus hard links, so they survive `bazel clean` and output-base churn. |
| D33 | **The daemon is the producer.** The in-IDE engine (WASM fallback) runs the same pure code. It does not materialise gensrc and does not run aquery. In fallback mode those channels say "daemon required" in the status instead of being silently incomplete. |
| D34 | **Java supports both servers.** Upstream `main` prefers java-analyzer, with jdtls as `fallback = true` (C§0). We emit `java-analyzer.toml` *and* `.project`/`.classpath` from the same JVM model. Whichever server runs, it reads its own file. Per-module correctness (two `rules_jvm_external` repos) comes first through java-analyzer modules. jdtls keeps the flat project plus majority ordering until a spike proves multi-project worth it (§2.3). |
| D35 | **Our own C/C++ generator.** `compile_commands.json` comes from aspect `c_ide_info`/`c_toolchain_ide_info`, with an optional aquery mode. No code, port or bundling of hedronvision's extractor, because its license is source-available and forbids redistribution (P§2.1). kiron1 (MIT) and carve (Apache-2.0) may be read as references. |
| D36 | **One proto server: buf**, the host's built-in `proto` server. A plugin cannot add a server to a built-in language (C§5), and protols would run next to buf. protols is the documented fallback if the buf spike fails (§2.5). |

---

## 1. Principle and architecture

### 1.1 Data flow

```
 .bazelrc (+imports, user.bazelrc)  ─┐
 --config / build_flags / sync_flags ─┼─► EffectiveConfig ─► options key ──────────────┐
 MODULE.bazel(.lock), .bazelversion ─┘        (D29)                                    │
                                                                                       ▼
 BUILD/.bzl ─► T0/T1 index ─► T2 sync: bazel build --aspects=IA,gd_gensrc               snapshot v3
                                       --output_groups=intellij-info,gd-gensrc  ───►   (summaries +
                                       <sync_flags> <build_flags>                       EffectiveConfig)
                                                                                       │
                       gensrc materialiser (daemon) ◄── BEP gd-gensrc files             ▼
                       .bazelbsp/gensrc/{jvm,py,cc}/<h>/  ─────────────────────►  LspModel (gd-sync, pure)
                                                                                       │
             ┌──────────────┬──────────────┬────────────────┬────────────┬────────────┼──────────────┐
             ▼              ▼              ▼                ▼            ▼            ▼              ▼
     .project/.classpath  java-analyzer  workspace.json  .bazelbsp/flags  pyright     buf.yaml +    compile_
     (jdtls)              .toml          (kotlin-lsp)    + gopackages-    config      .bazelbsp/    commands.json
                                                         driver.sh (gopls)(basedpyright) proto/   (clangd)
             │              │              │
             └── nudges (plugin, lsp:<server>): java/projectConfigurationUpdate,
                 java-analyzer/* reload, intellij/reloadWorkspace — after the daemon's ModelWritten event
```

### 1.2 The recorded configuration

`EffectiveConfig`, a new type in `gd-sync`, persisted in the snapshot header (`SNAPSHOT_VERSION` 2 → 3) and on the wire
in `gd-proto`. Fields:
- `cmd_line`: the probe's full `optionsParsed.cmdLine`, already rc-expanded with every `--config` applied (S2b). Today it is
  parsed and then dropped. Keep it.
- `sync_flags`, `build_flags`: from the project view, and the `syncFlags` setting.
- `startup`: `bazel_binary` and the startup options.
- `bazel_release`.
- `lock_hash`: the hash of `MODULE.bazel.lock`, or of `MODULE.bazel` when there is no lock.

The **options key** is `fnv1a64` of the canonical encoding of these fields.

Two keys, so staleness is cheap to detect:
- **Cheap key**, with no Bazel call: `inputs_key` (`prep.rs:226`), extended with the rc files `gd-bazelrc` resolves
  through `import`/`try-import` (`%workspace%/user.bazelrc`, `~/.bazelrc`) and with `MODULE.bazel.lock`. When it
  changes, the daemon reruns the options probe, which is one `build --nobuild`.
- **Options key**, from the probe. If it differs from the snapshot's key, the model is **stale(options)**.

`.bazelbsp/flags` is written per project root: one argument per line. It holds `sync_flags` + `build_flags`, minus the
flags that do not change the configuration: `--build_tag_filters`, `--output_groups`, `--aspects`, BEP flags,
`--remote_download_*` and `--keep_going`. `.bazelrc` is *not* expanded into this file. Every helper runs Bazel in the
same workspace, so the rc applies to it anyway, and expanding it would apply it twice. Helpers that run Bazel read this
file when they run, so a flag change needs no settings edit and no reopen. Today the only such helper is the Go driver.

### 1.3 Channels

| Channel | Server | Re-read live by | Nudge (allowed today) | Launch-time values (settings.toml, reopen until N7) |
|---|---|---|---|---|
| `.project`, `.classpath`, `.settings/org.eclipse.jdt.core.prefs` | jdtls (fallback on `main`) | jdtls watchers; git-ignored files reach them only on `main` builds with #9588 (C§0) | `java/projectConfigurationUpdate` (in use) | `java.configuration.runtimes` (Bazel JDK per level) |
| `java-analyzer.toml` | java-analyzer (default on `main`) | the server re-imports on change (C§3) | `java-analyzer/*` reload method: confirm the exact name in the WP48 spike | — |
| `workspace.json` | kotlin-lsp | the server's own watcher | `intellij/reloadWorkspace` (in use; it replaces the init options, kotlin-lsp-import §4) | — |
| `.bazelbsp/gopackagesdriver.sh` + `.bazelbsp/flags` | gopls | the driver is called again on `.go`/`go.mod` changes | none: everything is `workspace/executeCommand` | `GOPACKAGESDRIVER`, `GOROOT`, `directoryFilters` |
| `pyrightconfig.json` → `extends` `.bazelbsp/pyright.json` | basedpyright | its config watcher; whether it watches the `extends` target is UNVERIFIED (WP51) | none | `[languages.python] interpreter` |
| `buf.yaml` + `.bazelbsp/proto/` | buf | its own watcher (SERVER) | none | — |
| `compile_commands.json` (root) | clangd | re-read on change (UNVERIFIED, WP53) | none | `--query-driver` only for exotic toolchains |

Every file follows the existing ownership rule (`gd_model_writers::ownership` plus a hash ledger): we write a file when it
is absent or still ours, and we never overwrite a file the user owns. Writes are byte-stable, so a frequent rewrite is free.

### 1.4 Staleness and status

The daemon keeps, per root, an `LspState` with the options key, the snapshot generation, and, per channel,
`{file, hash, state, reason}`. `state` is one of:
- `fresh`;
- `stale(options)`: the options key changed (for example `--config` in `.bazelrc` or `build_flags`). The reason names
  the changed flags, from a diff of the two `cmd_line`s;
- `stale(build)`: BUILD/.bzl edits touched targets in scope. `affected.rs` computes them, and T2 incremental re-syncs
  them under the D26 budget rules;
- `incomplete(gensrc)`: gensrc outputs are missing for N targets;
- `needs-reopen`: a settings.toml value changed;
- `daemon-required`: fallback mode (D33).

The plugin shows it in the Bazel status widget and in the sync tool window: "Language servers: up to date", or
"stale: --config=ci changed in .bazelrc [Sync]".
- `stale(options)` never re-syncs automatically when the repo is large (D26). It offers [Sync].
- `stale(build)` follows the existing `analysisOnOpen`/T2 rules.

The daemon emits `ModelWritten{root, channels}`. The plugin answers it by sending the nudges of §1.3 for the channels
that changed. A `not-found` reply means "the server will read the file when it starts".

---

## 2. Per-language plan (ranked for the reference repo)

The reference repo: bzlmod, Kotlin TeamCity plugins, Java, Go, a lot of proto/grpc, and two `rules_jvm_external` repos.

### 2.1 Generated sources (blocks everything JVM)

**Aspect** `gd_gensrc.bzl`:
- It is our own file, embedded and written next to the IA files under `.bazelbsp/`.
- It propagates along `deps`, `exports` and `runtime_deps`, and returns `OutputGroupInfo(gd-gensrc = …)`.
- The group contains:
  - JVM: `java_outputs[].source_jars` of JavaInfo targets **without source `srcs`**, which are `java_proto_library`,
    `java_grpc_library`, `kt_jvm_proto_library`/grpc-kotlin and wrapper rules. Also the non-source `.java`/`.kt`/`.srcjar`
    files in the `srcs` of `java_*`/`kt_jvm_*` (genrule outputs);
  - Python: the `.py` of `py_proto_library`/genrule;
  - C/C++: non-source headers (`.pb.h`, genrule headers). These are used from M-C.
- Go is excluded, because rules_go's driver already builds generated Go.

**Sync.** The aspect runs as a second `--aspects` value in the T2 sync build, with
`--output_groups=intellij-info,gd-gensrc` and `--remote_download_regex` extended to `.*(-src\.jar|\.srcjar)$`. A
per-root setting `generatedSources = auto|off`, default `auto`, turns it off.

**Materialiser** (daemon, `sync/gensrc.rs`):
- A srcjar is **unpacked** into `.bazelbsp/gensrc/jvm/<target-hash>/`. A generated plain file is **hard-linked** into
  `.bazelbsp/gensrc/<lang>/<target-hash>/<rel>`. On EXDEV it falls back to an APFS `clonefile`, then to a copy.
- Both are our own inodes, so `bazel clean` and remote-cache eviction do not remove them. This is hirschgarten's
  `intellij-hardlinks` idea (P§4).
- The content key is (path, size, mtime, digest from BEP when present). An unchanged srcjar is skipped. Each target
  directory is written to a temp dir and renamed in one step. Directories of targets that vanished are removed.
- Size guard: a per-target and a total cap, defaults 20k files / 200 MB total, configurable. A target over the cap is
  **not** unpacked. It keeps the old route (built jar plus srcjar `sourcepath`) and is listed in the status.

**Model**:
- `.classpath`: `kind="src"` with `path=".bazelbsp/gensrc/jvm/<h>"` and the attribute `ignore_optional_problems`.
- `workspace.json`: a generated source root (`"generated": true`) in a synthetic module `gen.<label>`, which the
  depending modules list.
- `java-analyzer.toml`: the directory goes in the owning module's `sources`.
- The module output jar of a gensrc'd target is dropped from all three, so proto/grpc no longer need a built jar.
- APT/KSP output stays build-only, because it *is* javac/kotlinc output (L§1.4.4).

**Targeted build.** This is the port of hirschgarten's `UnresolvedImportChecker` (P§4).
- When a `.java`, `.kt`, `.py` or `.cc` file is opened, the plugin asks the daemon whether the file's owning target or
  its direct deps have missing generated outputs. Missing means a gensrc'd target over the cap, a target with
  `has_api_generating_plugins` and no `_generated` jar, or a KSP target.
- If so, it shows **"Generated code for //x:y is not built [Build generated sources]"**. Today that is a notification;
  it becomes an editor banner when H10/#8409 lands.
- The action runs `bazel build --output_groups=gd-gensrc` for gensrc targets and `intellij-build` for APT/KSP targets,
  scoped to exactly those labels. The run uses the recorded flags and the daemon's Bazel lane. Then the channels are
  rewritten and nudged.

### 2.2 Kotlin (kotlin-lsp, `workspace.json`)

1. **Compiler plugin jars.** Map `KotlinOpts.plugin_classpaths` through `raw_repository_jar`, the same as library
   jars (`model.rs:779`).
   - A Maven-sourced kotlinx-serialization, allopen or noarg plugin then points at the downloaded jar in
     `$OB/external/…`, not at `bazel-out/…/processed_*.jar`.
   - Plugins from the rules_kotlin compiler repository are already source files in external repositories.
   - Spike, part of WP45: does kotlin-lsp 271 accept a Maven-named plugin jar, or does it substitute its bundled copy by
     name? A non-bundled custom plugin is reported in the status as "not applied by kotlin-lsp".
2. **Language vs API version.** `languageVersion` comes from `KtJvmInfo`. `apiVersion` comes from, in order:
   `-api-version` in `kotlinc_opts`; then the toolchain's `api_version`, which `gd_gensrc.bzl` reads from the Kotlin
   toolchain and emits as a small `gd_kotlin` field in its own info file; then **omitted** (kotlinc defaults it to the
   language version). Never copy the aspect's `api_version` again (`kotlin_info.bzl:281`).
3. **`javaSettings`.** Emit one entry per module: `languageLevelId` = `JDK_<level>`. The level comes from the module's
   javacopts, else from the toolchain `source_version`, which WP49 keeps.
4. **Stdlib.** Use `kotlin_target_info.stdlib_jars` (parsed at `info.rs:165`, unused today) instead of the graph-label
   heuristic (`model.rs:817`).
5. **The `-X` allow-list** stays. A dropped `-X` flag is logged once per sync, so a new analysis-relevant flag gets noticed.

### 2.3 Java (java-analyzer and jdtls)

1. **Levels and JDK.**
   - `reduce_jvm` keeps `source_version`, `target_version` and `boot_classpath_java_home_path`.
   - Per-module level: from javacopts (`-source`/`--release`), else the toolchain `source_version`. This fixes
     `--java_language_version` (diagnosis B9).
   - The JDK whose API the code compiles against is `boot_classpath_java_home_path`, not `java_home_path`.
2. **java-analyzer channel** (new writer `gd-model-writers/src/java_analyzer.rs`).
   - It writes `[[module]] name/root/sources/test_sources/classpath/language_level/output`.
   - Modules are **classpath worlds**: groups of JVM targets whose compile closures agree on every Maven coordinate.
     In practice these are keyed by the set of `rules_jvm_external` repos in the closure plus the level. The reference
     repo needs about two (`maven` and `maven_teamcity`), not one module per target. This keeps it bounded for
     millions of targets.
   - A source root claimed by two worlds goes to the majority world, and the conflict is listed in the status.
   - Nudge: the `java-analyzer/*` reload method, with an optional `lsp:java-analyzer` grant.
   - It is written when the model has Java, independent of which server is installed.
3. **jdtls channel.**
   - It keeps one flat project with majority ordering, and the D34 caveat goes in the user guide.
   - The JRE container is named `JavaSE-<level>` (`jre_container_name`, `writers/lib.rs:160`).
   - `java.configuration.runtimes = [{name: "JavaSE-<level>", path: <bootclasspath JDK>}]` goes in
     `[languageServers.jdtls] settings`. It is a settings key, so it is live once N7 or N1 exists. Until then it needs a
     reopen.
   - **Per-world Eclipse projects** (one `.project` per world under `.bazelbsp/eclipse/<world>/`, with linked source
     folders and project references) are a **conditional** work package. Do it only if the WP48 spike shows that
     java-analyzer is unusable for the user, and only after jdtls is shown to accept linked folders that overlap the root
     project.
4. **Annotation processors** stay build-only (§2.1, targeted build). Lombok needs a jdtls `-javaagent`, which is a
   launch setting outside our scope.

### 2.4 Go (gopls via rules_go `gopackagesdriver`)

1. **Same flags.** The driver script reads `.bazelbsp/flags` when it runs:
   - `mapfile -t F < "$root/.bazelbsp/flags"`;
   - it exports `GOPACKAGESDRIVER_BAZEL_BUILD_FLAGS` and `GOPACKAGESDRIVER_BAZEL_QUERY_FLAGS` from it, unless the user
     set them;
   - it runs `bazel run "${F[@]}" --tool_tag=… -- @rules_go//go/tools/gopackagesdriver`.

   The script text no longer depends on the flags, so a flag change never rewrites it. The driver then analyses the
   recorded configuration (build tags, cgo, `select()`) and shares the sync's analysis cache.
2. **Query scope.** Set `GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE` from the project view `directories:`, written into the
   script. That value is stable.
3. **GOROOT.** Write `[languages.go.modules.env] GOROOT = <GoModel.goroot>` next to `GOPACKAGESDRIVER` in the same
   "Configure Go" patch. It needs a reopen until N7. The driver's stdlib packages already come from Bazel's SDK.
4. **Flag change while gopls runs.** gopls caches package metadata, and we cannot nudge it (C§1). The status says
   "restart gopls" (status widget) until N4/N3.

### 2.5 Proto (buf)

- From `protobuf_target_info.source_mappings` (parsed at `info.rs:330`, dropped today), reduce a `ProtoModel`:
  - the import roots of workspace protos (`file path − import path`);
  - the external mappings;
  - the `import_prefix` virtual paths.
- Write a root `buf.yaml` v2 **only when the repo has none** (ownership rule; listed in `.gitignore`). It holds:
  - one module per workspace import root;
  - `excludes: [bazel-*, .bazelbsp/gensrc]`;
  - a module `.bazelbsp/proto/ext`: a symlink tree `import_path → $OB/external/…`, external mappings only, and no
    well-known types (buf bundles them);
  - `.bazelbsp/proto/virt` for `import_prefix` paths.
- A repo with its own `buf.yaml` (rules_buf users) is left alone and reported.
- **Spike gate (WP50).** Does buf ≥ 1.76 resolve imports through the symlinked `ext` module? If not, the fallback is
  protols with a generated `protols.toml` `include_paths` (P§8), which needs a user-side `[languageServers.protols]`
  entry. The user guide covers it, and the plugin offers to patch it once.

### 2.6 Python (basedpyright)

- Our data moves to **`.bazelbsp/pyright.json`**, fully owned and rewritten freely. It holds `extraPaths`,
  `executionEnvironments`, `pythonVersion` and `exclude`.
- The root `pyrightconfig.json` holds only `{"extends": ".bazelbsp/pyright.json"}` when we own it. A user-owned file
  gets a one-time offer to add the `extends` line (this is the Fuchsia pattern, P§7).
- Spike: does basedpyright re-read on a change of the extended file? If not, rewrite the root file byte-identically on
  each change, but only when we own it.
- **`pythonVersion`:** from the companion aspect field `gd_py.version` (`interpreter_version_info` of the resolved
  `py_runtime`), else from the toolchain repo name (`python_3_11`), else omitted.
- **pip hubs and versions:** one `executionEnvironments` entry per import root, with its own `extraPaths` closure. Two
  hubs are no longer merged.
- Generated `_pb2.py`/`_pb2_grpc.py` come from `gd-gensrc` (hard-linked tree).
- The interpreter is set through settings.toml (reopen until N7).

### 2.7 C/C++ (clangd)

- **Reduce** `c_ide_info` and `c_toolchain_ide_info` (dropped at `info.rs:326-328` today) into `CcModel`:
  - per target: `defines`, `-I`/`-iquote`/`-isystem`, `copts`/`conlyopts`/`cxxopts`;
  - per toolchain: compiler path, `c_option`/`cpp_option`, `built_in_include_directory` and the sysroot.
- **Writer:** `compile_commands.json` at the root, one entry per source file, `directory` = the execroot, through the
  existing `compile_commands` writer (`writers/lib.rs:548`), fed from `CcModel`.
  - `external/<repo>` is rewritten to `$OB/external/<repo>`, because bzlmod execroot symlinks may be missing before a
    build.
  - Builtin includes are added as explicit `-isystem`, so `--query-driver` is not needed.
- **Exact mode** (setting `cc.compileCommands = aspect|aquery`): sharded, memory-bounded aquery `CppCompile`
  (`builders.rs:338-353`, A24/U-21), with `cc_wrapper.sh`/`wrapped_clang` de-wrapping written by us (kiron1 used as a
  MIT reference only).
- Never write `buildServer.json`.
- Generated headers come from `gd-gensrc`. The argv keeps their `bazel-out` paths, and the targeted build makes them
  exist.

### 2.9 Project Structure and the document index through the host API (0.2.0)

OpenIDEA 0.1.61 (plugin API 1.24) ships two host changes we contributed: `project-structure.set` behind the
`project.structure` grant ([l0ng-ai/openidea#9995](https://github.com/l0ng-ai/openidea/pull/9995), H1 #8400) and
`filenames` in `[[contributes.documentIndexers]]` ([#9998](https://github.com/l0ng-ai/openidea/pull/9998), H2
#8401). kotlin-lsp's root markers include `workspace.json` since [#10052](https://github.com/l0ng-ai/openidea/pull/10052)
(N8/N9). 0.2.0 requires `engines.openidea = "^1.24"`.

**Flow.** The writer of the language-server files (in-IDE engine S10, daemon S10) also writes
`.bazelbsp/project-structure.json` (`gd_model_writers::project_structure`, byte-stable, rewritten only on change,
recorded in `meta.written` / `ModelWritten`). The plugin (`plugin/src/structure.rs`) reads it after every successful
sync or model write and when a project is adopted (the host keeps a contribution in memory only), skips a text it
already applied this session, and calls `project.set_structure`. A file is the one hand-over both engines share: a
large model does not fit a daemon reply frame (1 MiB), the host reads ≤ 16 MiB. Without the optional grant nothing is
sent. A file that disappeared clears what was applied. The host clears the contribution itself on disable/uninstall
(verified: reinstalling the package in host mode left 0 plugin roots until the next sync).

**Contents.** Source/test roots = the JVM source roots (generated `.bazelbsp/gensrc/…` included) + Python import roots
inside the project; resource roots = existing Maven-layout `src/{main,test}/resources` next to a source root;
excluded = `bazel-bin|out|testlogs|<ws>` (at the workspace root), `bazel-ide-out`, the aspect folders
`.bazelbsp/{common,config,intellij,modules,gd}`, the project view's `-dir`s; libraries = every class jar except module
output jars, with its source jar, scope `test` when only test modules use it, names = target labels (made unique);
modules = one per classpath world (`java_analyzer::worlds`): the largest is the root module `.`, the others sit at the
common folder of their sources or `.bazelbsp/worlds/<name>`; language level; JDK = the Bazel Java toolchain's home;
dependencies = the world's jars in classpath order, then the worlds it uses. The host accepts only a JDK
`build.sdks` lists, so on "is not a JDK the IDE lists" the plugin retries once without module JDKs (the levels stay;
observed on 0.1.61 with `remotejdk21`). Over 100 000 entries the libraries are dropped (warning in the log).

**Who reads what (OpenIDEA 0.1.61 source, checked):**

| Consumer | Reads from the contribution | Our decision |
|---|---|---|
| Project roots / Project view marks, index scope, search, watcher exclusions (`project.rs` `roots()`, `exclude_globs`) | source/test/resource/excluded | via the host (the host also derives source roots from `.classpath`; both agree) |
| External Libraries (`ide-sdk/libraries.rs` `project_structure_groups`) | libraries (class + source jars), one group per library | via the host (named groups with sources; the `.classpath` group stays for jdtls) |
| jdtls (`jdtls.rs` `configure_project_structure`, `configure_source_paths`) | libraries → `java.project.referencedLibraries`, roots → `sourcePaths` — both only for an *invisible* project (no `.project`); module `.` JDK/level → runtime and compiler compliance | **keep `.project`/`.classpath`/JDT prefs**: they carry per-root test flags, source attachments, output folder and the `bazel-*` resource filter; with `.project` jdtls ignores `referencedLibraries`/`sourcePaths` |
| java-analyzer (`java_project.rs` `send_java_libraries`) | libraries, flat, sent with `java-analyzer/replaceLibraries` for the project root; java-analyzer attaches them to the module whose root is the longest prefix (last on a tie) | **keep `java-analyzer.toml`** (classpath worlds, per-world dependencies, level, JDK). Its last module `openidea-project-structure` is an empty sink that absorbs the flat list, so worlds are not polluted. Without a toml (in-IDE engine) java-analyzer now gets the jars from the host: Go to Definition into guava's sources works there for the first time |
| kotlin-lsp | nothing (reads `workspace.json` only) | **keep `workspace.json`** (per-module dependencies, compiler arguments, friends) |
| Run classpath of IDE-launched Java runs (`ops/java.rs` `apply_library_classpath`, `run/java_file.rs`) | libraries by scope (flat), module JDK | via the host; Bazel run configurations are unaffected (they run `bazel`) |
| Build Project (`ide-build/compile/structure.rs`) | root module `.` dependencies, libraries | via the host (not a Bazel build; informational) |
| MCP `read_file` readable roots (`mcp/tool.rs`) | library classes/sources | via the host |
| Debugger | no direct reader (no `sourcePaths` from Project Structure in 0.1.61); an IDE-started Java debug session gets the run-classpath row; sources come from jdtls/java-analyzer as before | n/a; Bazel debug runs are unchanged |
| pyright/basedpyright, gopls | nothing | keep `pyrightconfig.json` and the Go driver |

Module dependencies are consumed only by Build Project in 0.1.61; we send them for forward compatibility (a host that
gives java-analyzer per-module libraries can use them unchanged). kotlin-lsp modules (one per source directory) are
not mirrored as host modules: no host consumer reads them and they can be tens of thousands.

**Document index.** `[[contributes.documentIndexers]]` declares `extensions = ["bzl", "bazel", "bzlmod", "star",
"sky", "bazelrc"]` and `filenames = ["BUILD", "WORKSPACE", ".bazelrc"]`. Starlark files keep the §4.7.6 keys
(DESIGN.md); `.bazelrc` files declare `bazelrc-config:<name>` at every `cmd:<name>` and reference it at every
`--config=<name>` (`gd_bazelrc::rc::index_edges`). The host answers Find Usages, Rename and Go to Declaration from
the graph (`ops/lsp.rs` `indexed_symbol`, merged with provider answers; overlapping provider edits are dropped). The
Starlark rename provider therefore returns in-file edits only when the host graph covers the project (BUILD index
complete and ≤ 20 000 Starlark files, the host's per-plugin `MAX_FILES`), and keeps its bounded cross-file search
otherwise. Verified on 0.1.61 (host mode, ws-proto): Find Usages of `greeter_java_proto` lists the definition and
the uses in `proto/BUILD`, `java/BUILD`, `kotlin/BUILD`; Rename edits all five; Find Usages of a config in `.bazelrc`
finds its `--config=` use in another rc file. (The desktop frontend drives indexing with `plugin_navigation_files` /
`plugin_navigation_index`; the host-mode harness calls them itself.)

### 2.8 Scala: deferred

No value for the reference user. When needed, the daemon could speak minimal BSP for Metals v2 (P§9). That is not
planned in v4.

---

## 3. Upstream

### 3.1 Existing issues that matter

| Issue | Why |
|---|---|
| #9588 (fixed on `main`) | Git-ignored model files now reach server watchers. Keep `without_live_model_entries` for older builds, and drop it once the minimum host includes the fix. |
| H1 [#8400](https://github.com/l0ng-ai/openidea/issues/8400) | Project Structure without a reopen. **Done**: `project-structure.set` (API 1.24, OpenIDEA 0.1.61, [#9995](https://github.com/l0ng-ai/openidea/pull/9995)); used since 0.2.0 (§2.9). Follow-ups: java-analyzer gets the libraries flat for the project root (per-module libraries from module dependencies would let us drop the sink module); External Libraries also lists the `.classpath` group. |
| H2 [#8401](https://github.com/l0ng-ai/openidea/issues/8401) | Document indexers by file name. **Done**: `filenames` (API 1.24, [#9998](https://github.com/l0ng-ai/openidea/pull/9998)); BUILD/WORKSPACE/.bazelrc indexed since 0.2.0 (§2.9). |
| H10 [#8409](https://github.com/l0ng-ai/openidea/issues/8409) | Editor banner for "Build generated sources for //x:y". |
| H17 [#8416](https://github.com/l0ng-ai/openidea/issues/8416), H18 [#8438](https://github.com/l0ng-ai/openidea/issues/8438), H24 [#8444](https://github.com/l0ng-ai/openidea/issues/8444) | Waking the plugin on `ModelWritten`, so nudges go out promptly without a window. |
| H21 [#8441](https://github.com/l0ng-ai/openidea/issues/8441) | Host-managed daemon process. |
| #9452 (open, not ours) | A per-language server picker (java-analyzer vs jdtls). It makes D34's "both" explicit for users. |

### 3.2 New requests (one issue each, per upstream CONTRIBUTING)

| Id | Title | Rationale | Class |
|---|---|---|---|
| **N7** (file first) | Settings: apply external changes to `.openidea/settings.toml` without reopening the project | The file is cached and never watched (`settings.rs:366-368`), and only the Settings UI reloads it. Generated settings (`GOPACKAGESDRIVER`, `GOROOT`, interpreter, jdtls runtimes) and `git pull` take effect only on a reopen. The proposal: watch the file and run the existing `apply_setting` for each changed top-level key. It needs no WIT change, it is the smallest of the seven, and it makes every write we already do live. | **Blocker** for "kept live" of every settings-borne value |
| N1 | Plugin API: layer `workspace/configuration` settings onto a built-in language server, applied live (`language-servers.set-settings`) | Removes our edits to a user-visible file. The layer sits under the user's settings and uses the existing `didChangeConfiguration` path (`lib.rs:4732-4744`). It supersedes N7 for plugin use. | Important (cleaner successor to N7) |
| N4 | Plugin API: restart a running built-in language server (`language-servers.restart`) | `lsp_restart` exists but only the status widget reaches it. Needed for gopls after a flag change, for kotlin-lsp started before `workspace.json`, and for java-analyzer workspace folders. | Important |
| N6 | Plugin API: event when a language server becomes ready or restarts for a project | Without it, a nudge sent before the server is ready is lost, and the plugin must poll. | Nice-to-have |
| N3 | Plugin API: allow named `workspace/executeCommand` commands per granted server (`lsp:<server>:<command>`) | gopls (`gopls.*`) and jdtls (`java.project.*`) can only be reloaded through executeCommand. | Nice-to-have |
| N2 | Plugin API: set a built-in server's environment, extra args and initializationOptions, restarting it on change | Launch-only values: clangd `--query-driver`, gopls process env, kotlin-lsp `buildTools`. | Nice-to-have |
| N5 | Plugin API: contribute OSGi bundles to jdtls, appended to OpenIDEA's own | We do not plan a jdtls bundle (salesforce BJLS is archived; P§3). File it only if per-world Eclipse projects fail. | Deferred |

Filing order: N7, then N4, N1, N6, N3, N2. N5 only on need. Each issue cites the host lines from C§2–C§8 and the
user-visible symptom. Record them in `docs/UPSTREAM.md` as a new "v4 LSP" table.

---

## 4. Work packages and milestones

Conventions:
- WP numbers continue after v3 (WP31) and start at WP40.
- Every package owns the files listed for it. A package that has to touch a file another package owns asks that owner.
- "Real-server check" means driving the real server over stdio with the `scripts/lsp-probe` harness (WP40), the way
  jvm-spike §1 did. A check passes on `textDocument/definition` targets and on a zero count of unresolved-symbol
  diagnostics.

### M-A: one configuration, Go flags, generated JVM code, Kotlin fixes

| WP | Scope | Owns | Acceptance |
|---|---|---|---|
| WP40 | LSP probe harness + fixture | `scripts/lsp-probe/` (stdio client, JSON expectations), `fixtures/ws-multilang/proto/`: `proto_library` → java/grpc-java/kt-grpc/go/py, two Maven repos, Kotlin serialization plugin from Maven | One command runs jdtls 1.64, java-analyzer, kotlin-lsp 271, gopls and basedpyright against a synced fixture and prints pass/fail per probe. Plain shell + Python, no new build tooling. |
| WP41 | `EffectiveConfig`, options key, `.bazelbsp/flags`, `LspState` and status | `gd-sync/src/snapshot.rs` (v3), new `gd-sync/src/config.rs`, `gd-daemon/src/sync/prep.rs` (`inputs_key` + rc imports + lock), new `gd-daemon/src/sync/lsp_state.rs`, `gd-proto` (`ModelWritten`, `LspState`), plugin status widget | (1) Adding `common --config=x` to `user.bazelrc` gives `stale(options)` naming the flag within one probe and no other Bazel command. (2) Sync gives `fresh`. (3) The snapshot v2 → v3 load triggers a re-sync, with no crash. (4) `.bazelbsp/flags` is byte-stable across no-op syncs. |
| WP42 | Go: driver reads the flags, query scope, GOROOT | `gd-model-writers/src/go.rs`, `settings.rs` (GOROOT), `gd-daemon/src/sync/model.rs` (`go_after_sync`), `gd-engine/src/model_write.rs` (fallback) | Real-server check: with `build_flags: --@rules_go//go/config:tags=fixture`, gopls resolves a symbol defined only in a `//go:build fixture` file. The driver's Bazel stderr has no "discarding analysis cache" after a sync. The script is unchanged when `build_flags` change. |
| WP43 | `gd_gensrc.bzl` + sync wiring | new `gd-sync/aspect/gd_gensrc.bzl` (embedded), `gd-sync/src/aspect.rs`, `gd-bazel-cli/src/builders.rs` (second aspect, group, download regex), BEP collection of `gd-gensrc` files | On the WP40 fixture, the analysis sync plus gensrc runs **zero** `Javac`/`KotlinCompile`/`Turbine` actions (checked with `--execution_log_json_file`) and produces every proto/grpc srcjar. Bazel 7.5, 8.2 and 9.3 all pass (`scripts/aspect-smoke.sh`). |
| WP44 | Gensrc materialiser + JVM model wiring | new `gd-daemon/src/sync/gensrc.rs`; `gd-sync/src/model.rs` (generated roots, drop module jars); `gd-model-writers/src/lib.rs`, `kotlin_lsp.rs` | Real-server check, with **no prior `bazel build`**: definitions of `FooProto.newBuilder`, `FooGrpc.newStub` and a grpc-kotlin stub resolve into `.bazelbsp/gensrc` from `.java` (jdtls) and `.kt` (kotlin-lsp), with 0 unresolved diagnostics. `bazel clean` keeps them. A no-op re-sync rewrites 0 files. A target over the cap appears in the status. |
| WP45 | Kotlin fixes | `gd-sync/src/reduce.rs` (`reduce_kotlin`), `model.rs` (`kotlin_opts`, stdlib), `gd_gensrc.bzl` (`gd_kotlin.api_version` field, coordinated with WP43), `kotlin_lsp.rs` (`javaSettings`) | Real-server check: `@Serializable` `Foo.serializer()` resolves with the plugin taken from Maven and no build. A toolchain `api_version = "1.9"` with language 2.1 gives `apiVersion: "1.9"`. `javaSettings` holds `JDK_21` for the mixed module. The stdlib comes from `stdlib_jars`. The spike result on bundled-plugin matching is written into `kotlin-lsp-import.md`. |
| WP46 | Targeted "Build generated sources" | daemon RPC `BuildGenerated{labels}` (`gd-daemon/src/sync/rpc.rs`), `gd-sync/src/affected.rs` (missing-output check), plugin `editor/` notification | Opening a file whose dependency has missing APT/KSP output names that label. The action builds exactly those labels (BEP target list) and the server resolves after the nudge. |
| WP47 | File N7 upstream (then N4, N1, N6, N3, N2) | `docs/UPSTREAM.md` | Issues filed with host line references. N7 on day 1 of M-A. |

Host changes for M-A: **none required.** N7 makes GOROOT live. Until then: "Configure Go", then reopen once, as today.

**M-A as implemented (2026-12-13).** Differences from the table above, found while building it:
- The probe harness lives in `tools/lsp-probe/` (`run.sh` copies a fixture, syncs it through gleisdreieck-daemon with
  `daemon-e2e lsp`, then drives jdtls, kotlin-lsp and gopls; basedpyright and java-analyzer are wired but unprobed until
  M-B). The fixture is `fixtures/ws-proto` (Bazel 8.2) plus `fixtures/ws-proto-mini` for the companion aspect on Bazel
  7.5/8.2/9.3 (the grpc-kotlin, rules_go and rules_foreign_cc versions of `ws-proto` do not load on 7.5 and 9.3).
- "Zero `Javac`/`KotlinCompile`/`Turbine`" holds for the target configuration. Code generators that are themselves
  JVM programs (grpc-kotlin's `GeneratorRunner`) are compiled once in the exec configuration.
- `java_proto_library` merges its `JavaInfo` without outputs: the aspect takes the protoc srcjar from the `JavaInfo`
  the proto aspect attached to its `deps`, and records the generated code's compile classpath (the proto runtime).
- A `gen.` module also lists the libraries of the modules that depend on it (`widen_generated_modules`): kotlin-lsp
  resolves supertypes in the declaring module, and runtimes built from source in another module (BCR grpc-java and
  protobuf override `@maven//:io_grpc_*`/`protobuf_java`) have no jar before a build.
- The Go driver also exports `GOTAGS` from `--@rules_go//go/config:tags=`/`--define=gotags=`: rules_go's driver filters
  files by build tags itself, so the `bazel build` flags alone did not make `//go:build` files visible.
- rules_kotlin puts the toolchain's API version into `KtJvmInfo.language_version`; both versions come from the
  toolchain (`gd_kotlin`) in daemon mode.
- Only main-repository targets are materialised; external generated JVM code keeps its jar. The caps are the defaults
  of §2.1 (not yet settings).

**Zero-touch follow-up (0.1.4, 2026-12-13).** User feedback on 0.1.3: after a sync every non-stdlib Go import was red
(gopls running, no driver), java-analyzer, not jdtls, served Java, and kotlin-lsp resolved nothing. Changes:
- **Go needs no setting** (research/go-zero-touch.md): gopls runs a `gopackagesdriver` found on `PATH` when
  `GOPACKAGESDRIVER` is unset, and OpenIDEA's server `PATH` always includes `~/.local/bin` and `/opt/homebrew/bin`. A
  global shim (`packaging/shim/gopackagesdriver`; tarball, install.sh, Homebrew; the daemon installs or refreshes it
  after a Go sync; `gleisdreieckd install-gopackagesdriver`) runs a synced workspace's `.bazelbsp/gopackagesdriver.sh`
  and answers `NotHandled` elsewhere. Every Go sync writes the script and `.bazelbsp/go-packages`; Configure Go stays
  for the in-IDE engine and for manual use. Only when another `gopackagesdriver` comes first does the sync write
  `GOPACKAGESDRIVER` into settings.toml itself, with one "reopen once" notice.
- **§2.4 item 2 is reverted:** `GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE` made rules_go answer gopls' initial `./... builtin`
  with an empty stdout ("unexpected end of JSON input"). The script translates `./...` into the synced Go packages,
  logs to `.bazelbsp/gopackagesdriver.log`, records `.bazelbsp/gopackagesdriver.state` (status tooltip, self-check) and
  turns an empty answer into exit 1 with the driver's own error.
- **WP48 java-analyzer** landed in 0.1.4 (research/java-analyzer.md): `java-analyzer.toml` with classpath worlds; no
  reload method exists, the server watches the file. JVM modules are computed for Java-only models too.
- **Observability:** *Bazel: Run Self-Check* (`selfcheck.start`) and *Bazel: Language Support Status*; channel state
  `blocked` for kotlin-lsp modules below a nested Gradle/Maven file (N8; since 0.2.0 only without a root
  `workspace.json`, which roots kotlin-lsp on OpenIDEA 0.1.61+, #10052); a
  "gopls runs without the driver" notice with `lsp:gopls`. Since 0.1.5 (registry review of the 0.1.4 listing) the
  copied report is an allow-list: each `Check` carries a fixed title, hint and status code plus `Fact`s (numbers,
  yes/no, fixed words, digit-only tool versions, hashed paths); raw diagnostics, server messages, stderr and every
  name go only to the local `.bazelbsp/self-check.md` (`selfcheck.rs`, test `shareable_report_carries_no_sentinel`).
  Path hashes are SipHash-2-4 under a per-state-directory random salt (`<state>/selfcheck-salt`). Both reports start
  with a format marker line (`SELF_CHECK_{TXT,MD}_MARKER`, format 2); the plugin copies only a `.txt` with it, and the
  daemon deletes unmarked (0.1.4) reports on `root.open` and sync start.

### M-B: Java per module (both servers), proto, Python

| WP | Scope | Owns | Acceptance |
|---|---|---|---|
| WP48 | java-analyzer spike, then writer | new `gd-model-writers/src/java_analyzer.rs`, `gd-sync/src/model.rs` (classpath worlds), plugin `jvm.rs` (`lsp:java-analyzer` nudge), `plugin.toml` | Real-server check on the jvm-spike layout: `ImmutableMap` in `plugins/agent` → guava **33.4.8-android**, in `shared/spi` → **32.0.1-jre**. An edit of `java-analyzer.toml` re-imports with no restart. The world count is ≤ the number of Maven repos × levels on the fixture. Spike notes (reload method name, JDK key, root timing) go into `research/`. |
| WP49 | Java levels and JDK | `reduce.rs` (`reduce_jvm`), `model.rs` (`jvm_level`), `writers/lib.rs` (JRE container), `settings.rs` (jdtls runtimes) | `--java_language_version=21` with no javacopts gives compliance 21 in prefs, in `java-analyzer.toml` and in `javaSettings`. A JDK `String` definition opens the bootclasspath JDK's `src.zip`. |
| WP50 | Proto via buf (spike gate) | `reduce.rs`/`info.rs` (`source_mappings`), new `gd-model-writers/src/buf.rs`, `gd-daemon/src/sync/proto.rs` (symlink tree) | Real-server check with `buf lsp serve`: go-to-definition on `import "google/api/annotations.proto"` (external) and on a `strip_import_prefix` workspace proto resolves. A user `buf.yaml` is never touched. If the gate fails, deliver `protols.toml` + a user-guide entry instead. |
| WP51 | Python | `model.rs` (Py envs), `writers/lib.rs` (`pyright.json` + `extends`), `gd_gensrc.bzl` (`gd_py.version`, coordinated with WP43) | Real-server check with basedpyright: a `_pb2` import resolves with no build. Two pip hubs resolve per root. `pythonVersion` = `3.11` on the fixture. A change of the `extends` file is picked up live (or the fallback rule applies). |
| WP52 | (conditional) jdtls per-world projects | `writers/lib.rs`, `gd-daemon/src/sync/model.rs` | Only if WP48 fails. The same check as WP48, on jdtls. |

Host changes for M-B: none required. N7 (or N1) makes the jdtls runtimes and the Python interpreter live.
`lsp:java-analyzer` is a manifest grant, not a host change.

### M-C: C/C++

| WP | Scope | Owns | Acceptance |
|---|---|---|---|
| WP53 | `CcModel` + `compile_commands.json` (aspect route) | `info.rs`/`reduce.rs` (cc), `model.rs`, `writers/lib.rs` (`compile_commands`), `gd_gensrc.bzl` (cc headers) | Real-server check with clangd on `fixtures/ws-multilang/cpp` plus a `cc_proto_library`: there are 0 `pp_file_not_found`, and definitions into a `.pb.h` and into an external repo header resolve. It works for toolchains_llvm and Apple CC. Root-file live re-read is verified. |
| WP54 | aquery exact mode | `gd-bazel-cli/src/builders.rs` (`aquery_cpp_compile`), new `gd-daemon/src/sync/cc_aquery.rs` (sharded, bounded) | On the fixture, the argv matches the aspect route up to feature flags. Peak RSS stays within the D12 budget on R1M. No Hedron-derived code, checked in review. |

Host changes for M-C: none, unless a toolchain needs `--query-driver`. That is user settings today, and N2 later.

Dependencies:
- WP40 comes before every real-server check.
- WP41 comes before WP42.
- WP43 → WP44 → WP46.
- WP43 comes before WP45, WP51 and WP53, for their aspect fields.
- WP48 gates WP52.

---

## 5. Risks and open questions for the product owner

1. **Gensrc volume and IDE indexing.** Unpacking googleapis/envoy-scale proto Java can mean millions of lines, which
   jdtls, java-analyzer and kotlin-lsp then index. The default cap is 200 MB in total, and targets over it fall back to
   built jars. **Decision needed:** should external-repo protos be unpacked by default, or only workspace protos?
2. **First gensrc build cost.** If the repo builds `protoc` and `protoc-gen-grpc-java` from source (no prebuilt protoc
   toolchain), the first sync compiles C++ for minutes. **Question:** does the reference repo use a prebuilt protoc
   (`toolchains_protoc` / proto toolchain resolution)? If not, should gensrc stay opt-in?
3. **java-analyzer vs jdtls.** Per-module correctness for two Maven repos lands only on java-analyzer (D34). jdtls
   users keep the "first version wins" caveat unless WP52 runs. **Question:** which Java server does the team actually
   run, and is jdtls per-module worth M-B time?
4. **Files written into the repo.** v4 adds root files (`java-analyzer.toml`, `buf.yaml`, `compile_commands.json`, a
   reduced `pyrightconfig.json`). All are ownership-guarded and git-ignored. **Question:** is writing root `buf.yaml`
   acceptable for repos that don't use buf in CI, or should proto support wait for protols, which needs user-side
   settings?
5. **Upstream dependency for full liveness.** Go GOROOT, the Python interpreter and jdtls runtimes stay "reopen once"
   until N7 or N1 is merged, and gopls flag changes need a manual restart until N4. **Question:** ship M-A with these
   documented, or hold the release for N7?

### 5.1 Product-owner decisions (2026-12-13)

1. **Java server: jdtls first.** The team runs jdtls (Settings › Java shows the JDT LS section; JDK = Auto, which
   downloads Temurin when no suitable JDK exists, so OpenIDEA handles the Java 25 runtime of jdtls ≥ 1.63). java-analyzer
   support for upstream `main` stays (WP48), but jdtls is the priority; WP52 (per-world Eclipse projects) is no longer
   conditional on WP48 failing.
2. **protoc from source is acceptable.** `gd-gensrc` must work when the repo builds `protoc` (and its plugins) from
   source. Instead of avoiding that build, the first generated-sources build says that it may compile protoc and take
   minutes (notification and sync status); generated sources stay on by default (`generatedSources = auto`).
3. **No root `buf.yaml`.** The proto server configuration stays under `.bazelbsp/` (M-B, WP50 changes accordingly).
4. **External-repo `.proto` files are unpacked by default**, within the ~200 MB cap (M-B, WP50).
5. **Ship M-A without waiting for upstream N7 (#9954).** Until it lands, a GOROOT/`GOPACKAGESDRIVER` change needs one
   reopen; Bazel flag changes need none (the driver reads `.bazelbsp/flags`), but a running gopls keeps its package
   cache until it restarts.
