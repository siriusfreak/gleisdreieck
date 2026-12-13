# Prior art: how Bazel feeds language servers (input for LSP v4)

Date: 2026-12-13. Read-only research. Sources: GitHub API (`gh api`, repo metadata and licenses read on 2026-12-13), shallow clone of
`salesforce/bazel-eclipse` in `/tmp/lspv4-prior`, the local hirschgarten clone `_ref/hirschgarten` (`4ca16fd`, 2026-12-05), and
web pages linked inline.

Tags: **SRC** = read in source. **DOC** = from the project's README or docs. **REPORTED** = third-party article, not verified.

---

## 0. TL;DR

| Tool | Language / LS | Mechanism | Generated code | Flags / config | Status (2026-12) | License | Reuse in our daemon |
|---|---|---|---|---|---|---|---|
| rules_go `gopackagesdriver` | Go / gopls | `bazel query` + `bazel build --aspects=go_pkg_info_aspect --output_groups=go_pkg_driver_*` | yes (cgo + generated srcs built) | build tags, cgo via aspect | active (pushed today) | Apache-2.0 | **already used** (shell out via `GOPACKAGESDRIVER`) |
| hedronvision compile-commands-extractor | C/C++ / clangd | `bazel aquery` → compile_commands.json, header scan with the compiler | only if built first | exact compile argv | **unmaintained** (last real change 2024) | **source-available, NOT OSS** | **no** (no redistribution; do not copy) |
| helly25 fork of Hedron | same | same | same | same | maintained (2026-11) | inherits Hedron license | **no** |
| `mboworks/carve` | C/C++ / clangd | aquery + clang `DependencyScanningTool`; optional aspect shards | must be built for the scan | exact argv, de-Bazeled | pre-release (2026-12) | Apache-2.0 | shell-out possible, links LLVM; watch it |
| `kiron1/bazel-compile-commands` | C/C++ / clangd | `bazel aquery` → JSON (C++) | no build | exact argv | active (2026-12) | MIT | shell-out OK; **better: reimplement in Rust** |
| `salesforce/bazel-eclipse` (BJLS) | Java / jdtls | jdtls OSGi extension; IntelliJ aspects (`intellij-info-*` + `intellij-resolve-*`) | via generated/gen jars | javac opts from aspect | **archived 2026-06-02** | Apache-2.0 + EPL-2.0 | no (archived; we already write `.classpath`) |
| hirschgarten (JetBrains) | all JVM, Py, Go, C++ | own aspect; `intellij-sync` vs `intellij-build` groups; phased sync; missing-generated-sources check | "Build & Resync" | aspect info | active | Apache-2.0 | **already our base** (aspect); copy the missing-gen-sources UX |
| Google query sync (bazelbuild/intellij) | Java/Kotlin/C++ | `bazel query` for structure, per-target "Enable analysis" aspect `build_dependencies.bzl` (`qs_*` groups) | `qs_gensrcs` | `qs_cc_info` | **removed 2025-12-05** (#8031) | Apache-2.0 | design reference only |
| fwcd kotlin-language-server | Kotlin | Gradle/Maven only | — | — | **deprecated** (points to Kotlin/kotlin-lsp) | MIT | no |
| brexhq kotlin-language-server-bazel-support (+ VS Code ext.) | Kotlin | KLS fork; aspect-built classpath + symbol metadata, lazy compile | via aspect build | — | **archived 2026-04-30** | MIT | no; ideas only |
| Kotlin/kotlin-lsp | Kotlin | `workspace.json` JSON importer (no Bazel importer) | as jars | `kotlinSettings` | active | repo Apache-2.0; binary EULA (see kotlin-lsp-import.md) | **already used** |
| pyright + `extraPaths` | Python | static config | add `bazel-bin` dirs | — | pyright active | MIT | **already used** (`pyrightconfig.json`) |
| rules_python `venvs_site_packages` | Python | per-binary venv in runfiles | in runfiles | — | experimental flag | Apache-2.0 | optional: point pyright at a built venv |
| aspect rules_py `expose_venv_link` | Python | `bazel run //x:y.venv_link` → workspace symlink to venv | yes (runfiles) | — | active, v2 | Apache-2.0 | optional per-target venv (user opt-in in BUILD) |
| rules_uv `create_venv` | Python | `uv` venv from requirements lock | **no** (PyPI only) | — | active | Apache-2.0 | third-party deps only |
| coder3101/protols | Protobuf | tree-sitter LS; `include_paths` via `protols.toml`/CLI/initOptions; `protoc` for diagnostics | no | include paths | active (0.14.1, 2026-07) | MIT, Rust crate | **good fit**: we compute include paths |
| `buf lsp serve` | Protobuf | buf workspace (`buf.yaml`), `--config` accepts inline data | no | buf modules | active (v1.76.0, 2026-12-03) | Apache-2.0 | possible; external-repo protos UNVERIFIED |
| Metals + Bazel BSP | Scala, Java (v2) | BSP server (`bazel-bsp`, now a VirtusLab fork of hirschgarten) | BSP `buildTarget/sources` (generated) | BSP `scalacOptions`/`javacOptions` | Metals v2.0.0-RC1 (2026-10); JetBrains/bazel-bsp **archived** 2025-12 | Apache-2.0 | option: **daemon speaks BSP** (§9) |

Main conclusions for v4:

1. Every surviving open-source approach uses one of three data sources: `bazel query` (structure), an **aspect build**
   with dedicated output groups (classpath, generated sources, per-target info), or `bazel aquery` (exact compile command
   lines, C/C++). Our daemon already runs the first two. The missing piece is **aquery for C/C++** (A24 `compile_commands.json`).
2. Generated code is handled the same way everywhere: the aspect lists generated files; they are only usable once built;
   the IDE detects "missing generated outputs" and offers a build. Nobody makes generated code appear without a build.
3. Licenses: all candidates are Apache-2.0/MIT/EPL **except Hedron's extractor** (source-available, revocable, no
   redistribution of changes). Do not embed it, copy it, or port its code. kiron1 (MIT) and carve (Apache-2.0) are safe
   references.
4. The per-language "Bazel LS" projects (BJLS, Brex KLS, bazel-bsp) are all archived or merged. The trend is
   "generic LS + a build-metadata file/protocol" (gopls driver, `compile_commands.json`, `workspace.json`,
   `pyrightconfig.json`, BSP). This matches our design: the daemon writes the metadata, the stock LS does the rest.

---

## 1. rules_go `gopackagesdriver` (already used)

- Repo: `bazel-contrib/rules_go` `go/tools/gopackagesdriver`. Apache-2.0. Active (pushed 2026-12-13).
- Mechanism (SRC, `bazel_json_builder.go`, `aspect.bzl`):
  - Translates `go/packages` patterns (`file=`, import paths, `./...`) into `bazel query`:
    `kind("^(go_library|…) rule$", same_pkg_direct_rdeps(<file>))` or `attr(importpath, …, deps(…))`, with
    `--nodep_deps --noimplicit_deps --notool_deps --consistent_labels`.
  - Then `bazel build --aspects=…go_pkg_info_aspect --output_groups=…` with groups `go_pkg_driver_json_file`,
    `go_pkg_driver_srcs`, `go_pkg_driver_export_file`, `go_pkg_driver_stdlib_json_file`, `go_pkg_driver_stdlib_cache_dir`.
  - `compiled_go_files` includes `archive.source.srcs` **and `cgo_out_dir`**, so cgo and generated `.go` files (e.g.
    `go_proto_library`) are built and handed to gopls. Dependencies come as **export data** (`.x` files), so gopls does not
    type-check the transitive closure from source.
- Tuning via env: `GOPACKAGESDRIVER_BAZEL`, `GOPACKAGESDRIVER_BAZEL_FLAGS`, `…_QUERY_FLAGS`, `…_BUILD_FLAGS`,
  `GOPACKAGESDRIVER_RULES_GO_REPOSITORY_NAME` (DOC/SRC).
- Takeaway: the reference design for "LS asks per file, build system answers with an aspect". It runs a Bazel build on
  every unseen file, so it competes with the user's builds for the Bazel server lock. Our daemon already serialises Bazel
  calls; keep the driver on the same output base unless the opt-in query output base is set.

## 2. C/C++ for clangd: `compile_commands.json`

Bazel has **no built-in** compile_commands generator (no rules_cc feature found). Every tool uses `bazel aquery`
(`mnemonic("CppCompile|ObjcCompile", deps(<targets>))`, `--output=jsonproto`) or an aspect over `CcInfo`.

### 2.1 hedronvision/bazel-compile-commands-extractor
- Mechanism (DOC, `ImplementationReadme.md`): `bazel run :refresh_compile_commands` runs aquery, rewrites
  Bazel's wrapper scripts (`cc_wrapper.sh`, Apple `wrapped_clang`) into a direct compiler call, and finds each action's
  headers by running the compiler in preprocess mode (`-M`), so that header files also get entries. External
  workspaces go through an `external` symlink.
- Generated headers: must exist on disk, so you build first.
- Maintenance: the upstream repo's last real change was 2024; 2025 commits are pre-commit bot updates. carve's README calls
  it "no longer maintained". The maintained fork is `helly25/bazel-compile-commands-extractor` (pushed 2026-11).
- **License: custom "source-available" (`LICENSE.md`)**: free for personal/internal use; published changes are allowed only as
  a temporary means of contributing back, and Hedron owns them; no charging; revocable. GitHub reports it as `NOASSERTION`.
  The fork inherits it. **We must not bundle, redistribute, or port it.** At most, users can run it themselves.

### 2.2 kiron1/bazel-compile-commands
- MIT, C++, active (Bazel 8.9 bumps on 2026-12-10). Two tools: `bazel-compile-commands` (one-shot aquery → JSON)
  and a second watcher-style tool for automatic updates (DOC). It needs no build.
- Reuse: we could shell out to it, but the core (aquery jsonproto → `{directory, file, arguments}` plus wrapper
  de-Bazeling) is small. **Reimplement it in Rust in the daemon.** We already have `gd-bazel-cli` and proto decoding. The MIT
  license allows reading it as a reference (keep the attribution if any code is ported).

### 2.3 mboworks/carve (successor to the helly25 fork)
- Apache-2.0, C++23, "working, pre-release", not on BCR yet (DOC). Three layers: (A) CLI aquery refresh,
  (B) `bazel run //:refresh`, (C) `cc_carve_aspect`, an aspect that emits per-action shards for **sub-second
  incremental refresh** in large monorepos. It resolves headers in-process with clang's `DependencyScanningTool`.
- Notes from its design (DOC): "A working CDB does not require a full build; clangd resolves most headers itself.
  Generated headers, however, must exist on disk." Re-running aquery pays the full graph cost each time; the aspect
  layer avoids that.
- Reuse: licence-safe, but it links LLVM static archives, which is too heavy to embed. Its **layer-C idea (aspect emits
  per-target compile-command shards, daemon concatenates)** fits our aspect-based sync. Our aspect already visits
  `CcInfo` targets, so it could emit argv shards in an output group.

### 2.4 How the JetBrains/Google aspects do C++ (for comparison)
- bazelbuild/intellij (now described as the "CLion plugin for Bazel projects") `aspect/intellij_info_impl.bzl`
  `collect_cpp_info` (SRC) puts `c_ide_info` (defines, includes, quote/system/external includes, copts) into the info file.
  - `intellij-resolve-cpp` = `compilation_context.headers` (this builds generated headers);
  - `intellij-compile-cpp` = `compilation_outputs`.
- hirschgarten CLion (`clion/intellij.bazel.clion.common/src/workspace/{buildCompilerSettings,copts/applyCopts,buildEquivalenceClasses}.kt`)
  works from the same aspect data plus toolchain compiler info. It does not use aquery.
- To make generated headers exist without a full build, build `--output_groups=compilation_prerequisites_INTERNAL_`
  (Bazel's built-in group of cc compile inputs; UNVERIFIED on Bazel 9) or the aspect's `intellij-resolve-cpp`
  equivalent.

**Recommendation (A24):** run aquery in the daemon (scoped to project targets, sharded like sync), de-wrap
`cc_wrapper.sh`/`wrapped_clang`, and write `compile_commands.json`.
- Offer "Build generated headers" with the resolve-style output group.
- Make the incremental version an aspect output group (carve layer C) later.
- Never touch Hedron code.

## 3. Java: salesforce/bazel-eclipse (BEF + "Bazel Java Language Server", BJLS)

- Repo **archived 2026-06-02** (last commit is a SECURITY.md compliance upload). The VS Code wrapper
  `salesforce/bazel-vscode-java` (BSD-3) is archived on the same day. Forks are dormant (`eclipseguru/bazel-eclipse`
  last push 2026-02, 11 stars). The related `salesforce/bazel-jdt-java-toolchain` (ECJ as a Bazel Java toolchain, so JDT and
  Bazel diagnostics match) is still pushed (2026-07).
- License: Apache-2.0 (Google/Salesforce code) + EPL-2.0 (Eclipse-derived files), per `NOTICE`.
- Shape (SRC): an OSGi bundle (`com.salesforce.bazel.eclipse.jdtls`) that jdtls loads as an extension (a "project
  importer"). It is not a separate server. So it only works with a jdtls launched with the bundle in its `bundles` list.
- Classpath computation (SRC, `bundles/com.salesforce.bazel.sdk/.../IntellijAspects.java`,
  `core/model/discovery/*`):
  - It **runs aspects**: a vendored copy of the bazelbuild/intellij aspects (zip pinned to an upstream SHA; updated by
    `aspects/import/import-and-build.sh`, "quite some work" per their README). It runs
    `--aspects=…intellij_info_bundled.bzl%intellij_info_aspect,…java_classpath.bzl%java_classpath_aspect`.
  - Output groups: `intellij-info-<lang>` + `intellij-resolve-<lang>` (both requested by the per-package and
    per-target provisioning strategies), or `intellij-compile-<lang>`. Info files `*.intellij-info.txt` are found in the BEP.
  - `JavaAspectsClasspathInfo`: maps `-ijar.jar` → class jar, guesses `-src.jar` siblings, and collects
    `java_ide_info.generated_jars` + `filtered_gen_jar` + proto library jars as **generated code jars** on the
    classpath. In-project sources are Eclipse source folders. Generated `.srcjar` sources are not editable sources
    (there is a TODO about compiling them in Eclipse).
  - Provisioning strategies: project-per-package, project-per-target, BUILD-file-driven. Targets come from a
    `.bazelproject` view or from `bazel query` discovery.
- Reuse: none at code level (Java/OSGi, archived). Our `.classpath` writer already reproduces the useful part (jars from
  aspect info, source folders). The one idea to keep: **request the resolve group** (interface/gen jars of deps) as
  the "build for navigation" step, instead of a full build. That is our B1/B8 gap in `jvm-navigation-diagnosis.md`.

## 4. JetBrains hirschgarten: generated sources

(Detailed sync mechanics are in `hirschgarten-sync.md` §6. This section covers only the generated-code UX.)
- Output groups (`IA/common/output_groups.bzl`): `intellij-sync` = source files + info; `intellij-build` = generated
  files needed for indexing (class/ijar/source jars, generated `srcs`, Kotlin stdlib, Python runfiles for
  generated-only targets, Go sources). Normal sync requests only `intellij-sync`. "Build & Resync" adds `intellij-build`.
  hirschgarten has **no `intellij-resolve-*`** groups; those are Google-plugin names.
- Missing outputs are tracked explicitly (SRC):
  - `MissingGeneratedSources` (`intellij.bazel.backend/.../snapshot/MissingGeneratedSources.kt`) is attached to a target
    when its generated sources did not exist at sync time.
  - `UnresolvedImportChecker.fileHasMissingGeneratedCode` walks the file's owning targets **and their direct deps**. If
    any generated output does not exist on disk, `BuildAndResyncOnUnresolvedImportNotificationsProvider` shows
    "Unresolved imports detected" with a Build & Resync action. Per-language checkers exist for Java, JVM, Kotlin and Cc.
- `DefaultBazelOutputFileHardLinks` (`intellij-hardlinks` dir): it hard-links bazel-out artifacts into IDE storage so
  that indexing survives output-base churn (`bazel clean`, config switches, remote-cache eviction).
- Phased sync (`server/sync/firstPhase/FirstPhaseProjectResolver.kt`, setting "Enable phased sync"): a query-only first
  phase makes code browsable before the aspect build finishes. It is the surviving form of the query-sync idea.
- Reuse: licence-compatible (Apache-2.0, we are a port). Port two things:
  - the **missing-generated-outputs check**: per open file, look at the target and its direct deps, then show a precise
    "Build generated sources for //x:y" prompt instead of a global "Build and Sync";
  - optionally the **hard-link/copy** of jars we hand to jdtls/kotlin-lsp. This mitigates B1, where jars are
    missing/evicted with `--remote_download_minimal`.

## 5. Google query sync (bazelbuild/intellij)

- Status: **removed** from bazelbuild/intellij on 2025-12-05 (commit `d4dd80c`, #8031: "Query sync is deprecated for
  some time now"). The last tree with it is `b156606`. `docs/querysync.md` still describes it. Apache-2.0.
- Mechanism (DOC + SRC at `b156606`):
  1. **Sync** = `bazel query` only (no analysis). It builds the project structure (source roots, packages, in-project
     deps) from rule attributes. Navigation between project sources works immediately.
  2. **Enable Analysis** (per file/directory/BUILD): `BazelDependencyBuilder` writes `build_dependencies.bzl` (+ a
     generated per-project parameters `.bzl`) into the workspace and runs
     `bazel build --target_pattern_file=… --aspects=…%collect_dependencies,…%package_dependencies --keep_going`.
     The output groups are `qs_jars`, `qs_aars`, `qs_gensrcs`, `qs_info` (artifact info), `qs_cc_headers`, `qs_cc_info`.
  3. Out-of-project deps become jars and in-project deps stay sources. Enabling analysis for one file enables it for every file
     with the same dependency set.
- Takeaway: this maps to our scale design (millions of targets): query-built index for everything + on-demand aspect
  build per opened file's target. Google dropped it in the plugin, but the reason given is code cleanup, not that the
  design failed. hirschgarten's phased sync keeps a similar split.

## 6. Kotlin

- `fwcd/kotlin-language-server` (MIT): README now says it "can be considered **deprecated**" in favour of
  Kotlin/kotlin-lsp. It never supported Bazel upstream.
- `brexhq/kotlin-language-server-bazel-support` (the "bazel-kls" effort by smocherla-brex; MIT; the name
  `smocherla-brex/bazel-kls` 404s): **archived 2026-04-30**. Its README says Bazel support in kotlin-lsp is "still TBD".
  - Design (DOC): Gradle/Maven support was removed. A VS Code extension (`brexhq/bazel-kotlin-vscode-extension`, MIT,
    pushed 2026-08) runs "Bazel KLS Sync" on a directory. That is a `bazel build` with an aspect that **precomputes
    classpath and source/jar symbol metadata**. The server then compiles **lazily** (open files only, plus files reached
    by go-to-definition) while it indexes symbols globally from Bazel outputs. It requires `rules_jvm_external`
    `fetch_sources = True` for library sources. The debugger uses `cquery` for the runtime classpath.
- `Kotlin/kotlin-lsp`: no Bazel importer (open issue #28 "Bazel support?", updated 2026-04). We drive its JSON
  importer (`kotlin-lsp-import.md`). Nothing better exists.
- Takeaway: the Brex "lazy compile + aspect-provided symbol index" split is the same idea as query sync and Metals v2.
  There is nothing to reuse at code level.

## 7. Python

- **pyright `extraPaths`** (pyright MIT): this is what we do (`gd-model-writers` `pyrightconfig.json`). Fuchsia does the
  same with a build-generated base config holding paths of generated Python modules, which the checked-in config
  `extends` (fuchsia.googlesource.com `pyrightconfig.json`). The `extends` pattern is worth copying: it avoids the "user-owned
  file" conflict (B2-style) by putting our data in a separate file that the user's config extends. UNVERIFIED that
  OpenIDEA's pyright honours `extends` (pyright itself does).
- No maintained "bazel-pyright" project was found (GitHub search: no relevant repo). rules_python issue #1401
  "Smooth IDE support for python_rules" is still **open**.
- `rules_python` `--@rules_python//python/config_settings:venvs_site_packages=yes` (experimental; applies only to
  PyPI deps of `--bootstrap_impl=script` binaries): binaries get a real `site-packages` in runfiles. We could point
  pyright's `venv`/`venvPath` at a built binary's runfiles venv. This needs a build, is per-binary, and the API is marked experimental.
- `aspect-build/rules_py` v2 (Apache-2.0, active): `py_binary(expose_venv_link = True)` → `bazel run //x:y.venv_link`
  creates a workspace symlink to a complete venv (bin/activate, console scripts), "point your IDE at the printed venv path".
  This is opt-in in BUILD files. The daemon can detect `*.venv_link` targets in the query index and offer them as the interpreter.
- `bazel-contrib/rules_uv` `create_venv` (Apache-2.0): makes a venv from the requirements lock. It covers **PyPI deps only**,
  not first-party or generated code. Also `cedarai/rules_pyvenv` (Apache-2.0), `periareon/rules_venv` (MIT, global venv).
- `py_console_script_binary` (rules_python) only wraps entry points. It is irrelevant to LS resolution.
- hirschgarten Python: `python_target_info { imports, generated_sources, interpreter }` from the aspect,
  `PythonResolveIndexService`. Generated `.py` files come via the `intellij-build` group.
- Takeaway: keep `extraPaths` as the default. It covers first-party, `imports=` roots, pip repos under the output base,
  and generated files under `bazel-bin`. As options: (a) `extends`-style split config; (b) "use venv from target X" when
  rules_py `venv_link` or a `venvs_site_packages` binary is present.

## 8. Protobuf

- Bazel side: import paths are the workspace root, each external repo root, and `_virtual_imports/<name>` dirs under
  `bazel-bin` for `proto_library` with `strip_import_prefix`/`import_prefix`. All of this is in `ProtoInfo`
  (`transitive_proto_path`, `proto_source_root`). An aspect or `cquery --output=starlark` gives it without a build. The
  `_virtual_imports` copies exist only after a build.
- `coder3101/protols` (MIT, Rust, crates.io, 0.14.1 on 2026-07-11, active): tree-sitter based. `include_paths` come
  from `protols.toml` (workspace root), `--include-paths`, or LSP `initializationOptions`. It also uses `protoc` (path
  configurable) for diagnostics and `clang-format` for formatting. No Bazel issues were found. **Best fit**: the daemon writes
  `protols.toml` `include_paths` (or the plugin passes init options) from `ProtoInfo.transitive_proto_path`. It is
  embeddable as a crate in principle, but shelling out (stock binary) is simpler.
- `buf lsp serve` (bufbuild/buf, Apache-2.0, v1.76.0 on 2026-12-03, very active): resolves through a buf workspace
  (`buf.yaml` v2 modules + BSR deps). Recent `--config` flag takes a `buf.yaml` file *or data*. Mapping Bazel external
  repos (outside the workspace dir) into buf modules is **UNVERIFIED**. buf modules are path-relative and BSR-centric. Use it
  where the repo already has `buf.yaml` (often alongside `rules_buf`); otherwise prefer protols.

## 9. Metals + Bazel BSP (Scala, and now Java)

- `JetBrains/bazel-bsp` (Apache-2.0) was **archived 2025-12**; the code moved into hirschgarten, where the "server" now
  runs inside the plugin. Metals v1.6.1 switched to `org.virtuslab.bazel-bsp`, a VirtusLab fork of hirschgarten
  (`VirtusLab/bazel-bsp`, last push 2026-05-20). Metals writes `.bsp/bazelbsp.json` + `projectview.bazelproject` on
  auto-import. Limits (DOC): library sources need `fetch_sources = True`, references need semanticdb, and the Bazel server restarts if
  env differs.
- **Metals v2** (Apache-2.0, `scalameta/metals`, v2.0.0-RC1 2026-10-09): open-sourced by Databricks (blog 2026-08-11,
  REPORTED).
  - It adds **Java** support built on `javac` APIs, and a build-free "mbt index" for repo-wide features before any sync.
  - BSP is used only for metadata: deps, generated sources, test discovery, debug launch. Routine diagnostics do not go through BSP.
  - Java uses a "turbine-classpath" mode.
  - Scale claims: 285k Bazel JVM targets, 26M LOC.
  - Databricks' own Bazel BSP server (Go) is **not** open source.
- Other BSP servers: `ValdemarGr/mezel` (Scala, Apache-2.0), `spotify/sourcekit-bazel-bsp` (Swift/sourcekit-lsp,
  Apache-2.0, 442★), `uber/vscode-bazel-bsp` (VS Code client for bazel-bsp).
- Reuse: running VirtusLab's JVM BSP server from our daemon would duplicate our sync. The interesting option is the
  reverse: **the daemon implements a minimal BSP server** (`workspace/buildTargets`, `buildTarget/sources`,
  `dependencySources`, `javacOptions`/`scalacOptions`) backed by our model. That would plug Metals v2 (Scala + Java)
  and sourcekit-lsp-style clients in without per-LS file formats. Cost: a JSON-RPC server in the daemon and a
  `.bsp/<name>.json` connection file that launches `gleisdreieck-daemon bsp`. This is still a large item. Defer until a user needs
  Scala.

## 10. Embed vs shell out (summary)

| Candidate | Embed in daemon (Rust) | Shell out | Write config for stock LS |
|---|---|---|---|
| gopackagesdriver | no (Go) | **yes, current** | — |
| kiron1 / carve / Hedron | port idea only (kiron1 MIT, carve Apache) — **never Hedron** | kiron1/carve possible | daemon writes `compile_commands.json` itself |
| bazel-eclipse | no | no | `.classpath` (done) |
| hirschgarten aspect + UX | aspect already vendored (Apache) | — | — |
| query sync | design only | — | — |
| Brex KLS | no (archived) | no | `workspace.json` for kotlin-lsp (done) |
| rules_py / rules_python venvs | — | `bazel run //x:y.venv_link` on user request | pyright `venv`/`extraPaths` |
| protols | crate exists (MIT) | stock binary | **`protols.toml` include_paths** |
| buf | — | stock `buf lsp serve` | `buf.yaml` only when the repo has one |
| Metals / BSP | BSP server inside the daemon (later) | VirtusLab bazel-bsp (no: duplicates sync) | `.bsp/*.json` |

## Sources

- rules_go gopackagesdriver: https://github.com/bazel-contrib/rules_go/tree/master/go/tools/gopackagesdriver
- Hedron: https://github.com/hedronvision/bazel-compile-commands-extractor (LICENSE.md, ImplementationReadme.md); fork https://github.com/helly25/bazel-compile-commands-extractor
- carve: https://github.com/mboworks/carve
- kiron1: https://github.com/kiron1/bazel-compile-commands
- bazel-eclipse: https://github.com/salesforce/bazel-eclipse ; https://github.com/salesforce/bazel-vscode-java ; https://github.com/salesforce/bazel-jdt-java-toolchain
- bazelbuild/intellij aspect: https://github.com/bazelbuild/intellij/blob/master/aspect/intellij_info_impl.bzl ; query sync docs https://github.com/bazelbuild/intellij/blob/master/docs/querysync.md ; removal https://github.com/bazelbuild/intellij/commit/d4dd80cf016a6712a8d8ac2ce0f8fea879b652ad
- hirschgarten: https://github.com/JetBrains/hirschgarten (local `_ref/hirschgarten` @ 4ca16fd)
- Kotlin: https://github.com/fwcd/kotlin-language-server ; https://github.com/brexhq/kotlin-language-server-bazel-support ; https://github.com/brexhq/bazel-kotlin-vscode-extension ; https://github.com/Kotlin/kotlin-lsp/issues/28
- Python: https://github.com/bazel-contrib/rules_python/issues/1401 ; rules_python config_settings docs (`venvs_site_packages`) ; https://github.com/aspect-build/rules_py ; https://github.com/bazel-contrib/rules_uv ; https://fuchsia.googlesource.com/fuchsia/+/main/pyrightconfig.json ; https://periareon.github.io/rules_venv/global_venv.html
- Proto: https://github.com/coder3101/protols ; https://github.com/bufbuild/buf (CHANGELOG)
- Metals/BSP: https://scalameta.org/metals/docs/build-tools/bazel ; https://scalameta.org/metals/blog/2025/07/31/osmium ; https://databricks.com/blog/open-sourcing-metals-v2-databricks-java-and-scala-language-server-multi-million-line-codebases ; https://github.com/JetBrains/bazel-bsp ; https://github.com/VirtusLab/bazel-bsp ; https://github.com/ValdemarGr/mezel ; https://github.com/spotify/sourcekit-bazel-bsp
