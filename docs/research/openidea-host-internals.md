# OpenIDEA host internals — what a Bazel plugin can and cannot leverage

Scope: the OpenIDEA *host* (Rust crates, `src-tauri`, `languages/*.toml`, `java/`, plus the
frontend where behaviour lives there) as seen from a sandboxed Wasm plugin that wants to
re-implement JetBrains' hirschgarten Bazel plugin. All paths below are relative to
`_ref/openidea/` unless stated otherwise. Plugin API version at time of reading:
`openidea:plugin@1.21.0` (`wit/*.wit`, `plugins/README.md` line ~38).

Legend used in the gap analysis: **POSSIBLE** (plugin API alone), **PARTIAL** (possible
with workarounds / reduced fidelity / hacks), **HOST CHANGE** (impossible without changing
OpenIDEA).

---------------------------------------------------------------------------------------------

## 0. TL;DR

1. **No Bazel/Starlark support exists in the host.** The only mentions are file icons
   (`src/ui/icons.tsx:232,1235,1354`: `BUILD`, `WORKSPACE`, `.bazelrc`, `.bazelversion`,
   `*.bazel`, `*.bzl` → `fileTypes/bazel`), a spell-dictionary word
   (`crates/ide-spell/src/dict/cspell-terms.txt:543`), and comments in
   `languages/{c,cpp,objective-c,objective-cpp}.toml` / `docs/en/languages/cpp.mdx:48`
   saying a bare `.bsp/` dir "also belongs to sbt, Mill and Bazel" and is therefore *not*
   used. No `languages/starlark.toml`, no Starlark tree-sitter grammar, no BUILD
   filename claim (python.toml claims only `SConstruct`, `SConscript`).
2. **Languages**: a plugin may contribute `languages/<id>.toml` (same format as built-ins).
   It gets detection, comments, indent, `ui-mode` (CodeMirror highlighting — `ui-mode =
   "Python"` works for Starlark), language servers and a DAP debugger (each program gated
   by a `process:` grant). **`tree-sitter = "python"` in a plugin language is silently
   ignored** (host builds its grammar map only from built-in definitions — see §1.4), so
   structure view / folding / symbol tags for Starlark must come from the plugin's own
   `syntax-provider` export or a Starlark LSP (starpls / bazel-lsp).
3. **Code insight is entirely LSP-based** (jdtls, kotlin-lsp, basedpyright/pyright, gopls,
   metals, clangd, rust-analyzer...). There is **no generic project-model extension point**:
   project model is either the language server's own importer (Maven/Gradle in jdtls,
   go.mod in gopls, Cargo in rust-analyzer...) or the host's hard-coded config hook
   (`crates/ide-host/src/project.rs:306`) that injects Project Structure settings into
   jdtls / pyright / clangd. A plugin cannot call that hook or write IDE settings through
   the API. **The host has no BSP client** (only sourcekit-lsp / Metals are BSP clients
   themselves).
4. Viable Bazel → language-server routes all go **through files the servers read
   natively**: Eclipse `.project`/`.classpath` (jdtls + host root detection),
   `compile_commands.json` (clangd), `rust-project.json` (rust-analyzer),
   `pyrightconfig.json` (basedpyright/pyright), `.bsp/*.json` (Metals ↔ bazel-bsp),
   `GOPACKAGESDRIVER` env (gopls) — the last needs settings, not a file.
5. **Run/test/debug**: plugins can contribute run configurations (static detectors, dynamic
   `execution-configurations`, custom forms `runConfigTypes`), parse test output into the
   IDE test tree (`test-results` export), add gutter ▶ actions in any language
   (`gutter-actions`), and debug via `attach-child` (`dotnet|node|python|go|native|java`)
   or the 1.21 `javaDebug` loopback JDWP attach from `prepareCommand`. Host's own gutter
   ▶ producers are hard-coded TS and have no plugin hook.
6. **UI**: plugins get declarative tool windows (tree/list/form/table/html), project-view
   *panes* that regroup real file nodes (API 1.21), status items, output channels, log
   tabs, terminals, notifications, Search Everywhere categories, document indexers
   (extension-matched only — files named `BUILD`/`WORKSPACE` cannot be indexed).
7. Sandbox realities that bite Bazel specifically: `bazel-out`/`bazel-bin`/`bazel-testlogs`
   are symlinks **outside** the project root → `project.read-file` refuses them
   (`crates/ide-plugin/src/sandbox.rs:120`); need `fs.read:<output_base>` grants or
   to pipe data through `bazel` stdout. Long-running children (a BSP server, `ibazel`)
   die on 5-minute idle reclaim. Commands get 5 s; tasks 60 s renewable.

---------------------------------------------------------------------------------------------

## 1. Language definitions (`languages/*.toml`) and how a plugin language gets editor features

### 1.1 Format and registry

* Struct: `LanguageConfig` in `crates/ide-language/src/lib.rs:40` (kebab-case TOML).
  Fields: `id`, `name`, `extensions`, `filenames` (exact or `*`/`?` globs), `first-line`
  regex, `line-comment`, `block-comment = [open, close]`, `indent = {tab-size,
  insert-spaces}`, `ui-mode` (line 59), `framework-ui-modes`, `framework-files`,
  `tree-sitter` (line 69), `[[language-servers]]` (`LanguageServerConfig`, line 160),
  `[debugger]` (`DebuggerConfig`, line 271), `formatter` (only `prettier|oxfmt|ruff`),
  `scratch-template`, `[rainbow-brackets]`.
* `LanguageServerConfig` notable fields: `command`, `args`, `env`, `root-markers` (supports
  `file#table` TOML/JSON key probes, one `*` patterns), `require-root-marker`, `fallback`,
  `replaces`, `features` (restrict server to e.g. `["code-action"]`), `code-action-kinds`,
  `connect` (TCP LSP, `${port}`, `${root}`), `joins`, `files` globs,
  `initialization-options`, `settings` (answers `workspace/configuration`), `max-java`.
  `pinned: Option<ProgramPin>` is set by the plugin host only (line 301).
* Built-ins are compiled in via `include_str!` — table `BUILTIN` at
  `crates/ide-language/src/registry.rs:11`. 99 files in `languages/`.
* Users can override/add definitions in `<config>/languages/*.toml` (read once at startup;
  `docs/en/languages/adding.mdx`).
* Server root resolution: outermost folder with a root marker, else the project root
  (`crates/ide-lsp/src/lib.rs` ~818-833, `server_for`). So a server without matching
  markers still starts at the project root unless `require-root-marker = true`.

### 1.2 Bundled tree-sitter grammars

`crates/ide-language/Cargo.toml` + `crates/ide-language/src/syntax/grammars.rs:48`
(`SPECS`): bash, c, cmake, cpp, csharp, css, dart, elixir, fsharp(+signature), gdscript, go,
graphql, haskell, hcl, html, java, javascript, json, kotlin, lua, make, markdown, nix,
objc, ocaml(+interface), odin, php, prisma, proto, python, ruby, rust, scala, swift, toml,
tsx, typescript, xml, yaml, zig. **No starlark.** Queries live in
`crates/ide-language/queries/<grammar>/{outline,highlights}.scm`. "A new grammar has to be
compiled into the IDE" (`docs/en/languages/adding.mdx:71`).

Python grammar spec (grammars.rs, `name: "python"`): fold bodies `block`, imports
`import_statement` etc. Starlark is syntactically a Python subset, so the Python grammar
would parse BUILD/.bzl well — but see 1.4.

### 1.3 Plugin-contributed languages (`[[contributes.languages]]`)

* Extension point: `crates/ide-language/src/plugin_point.rs` (`POINT_ID = "languages"`).
  Decl is just `path = "languages/<id>.toml"`; parsed by the same `LanguageConfig`.
* Every `language-servers.command` and `debugger.command` becomes a required-ish
  `process:<program>` capability (`required_capabilities`, plugin_point.rs ~150); an
  ungranted server/debugger is dropped, the language still works (`effective()`).
* Overlay semantics (`PluginLanguages`, `LanguageRegistry::attach_plugins` registry.rs:298):
  **built-in and user definitions win on id, extension and filename clashes** (test
  `registry_overlay_follows_the_store_and_the_grants`, plugin_point.rs ~205-250).
  → A plugin **cannot add a language server to `java`/`kotlin`/`python`/`go`**, cannot
  change their root markers or init options.
* Nothing built-in claims `BUILD`, `BUILD.bazel`, `WORKSPACE`, `WORKSPACE.bazel`,
  `MODULE.bazel`, `*.bzl`, `*.bazel`, `*.star`, `*.sky`, `.bazelrc`, `.bazelproject` →
  a plugin can claim all of them. Filename matching is exact-case
  (`Tables::build`, registry.rs ~204; lookup `by_name.get(file_name)` ~443).
  `BUILD.bazel`/`MODULE.bazel` are matched via extension `bazel`.
* Users can also map files to a plugin language in Settings › File Types.
* Activation: `activation = ["on-language:starlark"]` loads the Wasm on first file open
  (example: `plugins/official/solidity/plugin.toml`).

### 1.4 Where each editor feature comes from (important for Starlark)

| Feature | Source | Works for a plugin language? |
|---|---|---|
| Instant highlighting | Frontend CodeMirror mode named by `ui-mode` — `findLanguageDescription` in `src/editor/core/cm/languages.ts:461` resolves contributed modes, the IDE's own `OWN_MODES`, then `@codemirror/language-data` (`BUILTIN_MODES`, line 459) | **Yes.** `ui-mode = "Python"` gives Lezer Python highlighting + its indentation rules. (From memory, `@codemirror/language-data`'s Python entry already lists `BUILD`, `bzl` and `/^(BUCK\|BUILD)$/`, but node_modules was not installed to verify; irrelevant once the plugin sets `ui-mode`.) If `uiMode` is null and infos are loaded the frontend returns no mode (line 472), so **unclaimed BUILD files are plain text today**. |
| Highlighting w/o ui-mode | Backend: tree-sitter `highlights.scm` for grammars with no CodeMirror mode, else plugin `syntax-provider.highlights` (`crates/ide-language/src/syntax/cache.rs:244` `.or_else(external::highlights)`) | Yes via `syntax-provider` (Solidity example: `plugins/official/solidity/src/lib.rs`, hand-written lexer). |
| Line/block comment toggle | `line-comment` / `block-comment` → `LanguageInfo` (lib.rs ~330) | Yes. |
| Indentation | `indent` table + CodeMirror mode's indent service | Yes (`ui-mode = "Python"` brings Python block indentation). |
| Brace matching / rainbow brackets | CodeMirror generic bracket matching; `[rainbow-brackets]` uses node names of the ui-mode grammar | Yes. |
| Structure view (outline), folding | tree-sitter `outline.scm` / folds, else plugin `syntax-provider.outline/folding` (`cache.rs:209,226`), plus LSP `documentSymbol`/`foldingRange`, plus `language-features.folding` merge | Yes via `syntax-provider` or LSP. **Not via `tree-sitter = "python"`** — see next row. |
| `tree-sitter = "<grammar>"` mapping | `Syntax::with_languages` (`crates/ide-language/src/syntax/mod.rs:113-145`) maps definitions' `tree-sitter` fields to grammars; the host constructs it **once from built-in configs only**: `Syntax::new()` → `LanguageRegistry::load(None).all()` (mod.rs:106-109), used by `Host::syntax()` (`crates/ide-host/src/lib.rs:351`). No other code reads `cfg.tree_sitter` (grep `\.tree_sitter[^:_a-z]`). | **No (silently ignored).** The docs' plugin-language section (`docs/en/plugins/guides/language-features.mdx` "Plugin languages join the registry like built-in ones…") lists detection, comments, indent, `ui-mode`, `framework-ui-modes`, servers, debugger — not tree-sitter. HOST CHANGE needed to reuse the Python grammar (or to bundle `tree-sitter-starlark`). |
| Project symbol index (Go to Symbol, Search Everywhere › Symbols) | `crates/ide-index/src/worker.rs:1016` `syntax.has_symbols(lang)` → `Syntax::tags` (tree-sitter only) | **No** for Starlark (no grammar). Alternatives: LSP `workspace/symbol` (`lsp_workspace_symbols`, `crates/ide-host/src/ops/lsp.rs:1359`) if the Starlark LS supports it; or a plugin `searchCategories` tab. |
| Extend selection, syntax errors, scopes/locals (`ide-syntax`) | tree-sitter | No (LSP `selectionRange` or `language-features.selection-ranges` instead). |
| Spell-check regions, literals | tree-sitter | No. |
| Formatting | LSP, or `formatter = {tool=prettier\|oxfmt\|ruff}` only (`FormatterConfig`), or plugin `language-features.format` | buildifier via `language-features.format` + `process:buildifier`, or via an LSP that formats (starpls/bazel-lsp call buildifier). |
| Semantic colouring, hover, completion, inlay, code lens, rename, references... | LSP + plugin providers (`[[contributes.providers]]`, any language id incl. built-ins or `"*"`) | Yes. |

Recommended Starlark language TOML (plugin-side):
```toml
id = "starlark"            # avoid "bazel" so a separate bazelrc / bazelproject language can exist
name = "Starlark"
extensions = ["bzl", "bazel", "star", "sky"]           # BUILD.bazel, WORKSPACE.bazel, MODULE.bazel via "bazel"
filenames = ["BUILD", "WORKSPACE", "BUCK"]
line-comment = "#"
indent = { tab-size = 4, insert-spaces = true }
ui-mode = "Python"
# tree-sitter = "python"   # currently ignored for plugin languages (see 1.4)
[[language-servers]]       # each needs process:<cmd>
name = "starpls"
command = "starpls"
args = ["server"]
root-markers = ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "REPO.bazel"]
```
Note: a `.bzl` symbol index for "go to load() target / label" must be built by the plugin
(document indexer can't see `BUILD`, see §5) or delegated to the LS.

---------------------------------------------------------------------------------------------

## 2. Code insight and project model

### 2.1 Per-language servers (from `languages/*.toml`)

| Language | Servers (order; fallback = only if earlier ones missing) | Root markers | Debugger |
|---|---|---|---|
| Java (`languages/java.toml`) | `jdtls` (+ OpenIDEA bundles from `java/`: `java-usages`, `kotlin-bridge`, `jvm-inspect`, patched Lombok; java-debug bundle when installed); fallback `java-analyzer` (l0ng-ai native server, imports Maven/Gradle **or a `java-analyzer.toml`**, has `java-analyzer dap`); fallback `kmp-lsp` (syntactic) | jdtls: `pom.xml, build.gradle(.kts), settings.gradle(.kts), build.xml, .project`; java-analyzer adds `java-analyzer.toml` | `java-debug` inside jdtls (`vscode.java.startDebugSession`) |
| Kotlin (`kotlin.toml`) | `kotlin-lsp` (JetBrains), fallback `kotlin-language-server` (fwcd, `max-java = 21`), fallback `kmp-lsp` | gradle/maven files only | `kotlin-debug-adapter`; kotlin-lsp's own DAP (`crates/ide-lsp/src/kotlin_lsp.rs`, `crates/ide-dap/src/kotlin_lsp.rs`) |
| Scala (`scala.toml`) | `metals` | `build.sbt, build.sc, build.mill, project.scala, pom.xml, build.gradle` | none |
| Python (`python.toml`) | `basedpyright` (fallbacks `pyright`, `ty`, `pyrefly`), `ruff` (require marker), `pylsp` (refactor code actions only) | `pyproject.toml, setup.py, setup.cfg, requirements.txt, Pipfile, pyrightconfig.json` | `debugpy` |
| Go (`go.toml`) | `gopls` | `go.work, go.mod` | `delve` (`dlv dap`, tcp) |
| C/C++/ObjC (`c.toml`, `cpp.toml`…) | `sourcekit-lsp` (only with `buildServer.json`, `replaces = ["clangd"]`), `clangd --background-index` | clangd: `compile_commands.json, compile_flags.txt, .clangd, CMakeLists.txt, meson.build, Makefile` | `lldb-dap` (codelldb also known) |
| Rust (`rust.toml`) | `rust-analyzer` | `Cargo.toml, rust-project.json` | `codelldb` |
| Swift (`swift.toml`) | sourcekit-lsp; `.bsp`/`buildServer.json` markers; host can generate xcode BSP config (`crates/ide-host/src/ops/xcode_bsp.rs`) | | |

There are **no built-in semantic analyzers** apart from tree-sitter-based helpers (Python
facts/fixtures in `crates/ide-language/src/syntax/python_*.rs`, `ide-syntax` LSP fallback
structure service, `ide-analysis` duplicates/SSR). Everything semantic is LSP.

### 2.2 How project model is discovered (host side)

* **Build-tool models (hard-coded)**: `crates/ide-build` — "Build tool models for the
  Maven, Gradle and sbt tool windows… Build › Build Project for Maven, Gradle, Cargo, Go
  and TypeScript" (`crates/ide-build/src/lib.rs:1-6`); `enum BuildTool` is closed. Own
  incremental javac build for Maven/Gradle (`crates/ide-build/src/jbuild/mod.rs`).
  Maven/Gradle sync runs build tools with init scripts (`gradle-model.gradle`,
  `gradle-compile-cp.init.gradle`, `java/java-build` Maven extension).
* **Source/test/resource/excluded roots ("content roots")**:
  `crates/ide-workspace/src/roots/{mod,detect,maven,gradle,eclipse,java}.rs`. `detect`
  walks real directories (symlinks are neither file nor dir → **`bazel-*` symlinks are
  never descended**), recognises `BUILD_FILES` (`detect.rs:122`: pom.xml, **`.classpath`**,
  build.gradle*, settings.gradle*, Cargo.toml, go.mod, pyproject.toml, setup.py/cfg,
  Pipfile, requirements.txt, package.json, composer.json) and `ROOT_NAMES` heuristics
  (`src`, `main`, `test`, `java`, `kotlin`, `scala`, `resources`, …). Eclipse
  `.classpath` is parsed natively (`roots/eclipse.rs`: `kind="src"` folders with `test`
  attribute, `output`, `kind="lib"` jars, project refs).
* User marks merge over detection: `ProjectRoots::compute` (`roots/mod.rs` ~80) using
  `ProjectStructureSettings` (`crates/ide-core/src/settings.rs:2384`): `source_roots`,
  `test_roots`, `resource_roots`, `test_resource_roots`, `excluded`, `unmarked`,
  `content_roots` (absolute extra roots), `dependencies` (other projects),
  `member_dependencies`, `exclude_files`, `compiler_output`, `modules` (per-module JDK,
  language level, output dirs, extra deps — `ModuleStructureSettings` line 2329),
  `libraries` (`ProjectLibrary`: class jars/dirs, sources, javadocs, scope — line 2273),
  `facets`, `artifacts`. Stored in `<project>/.openidea/settings.toml` (layering:
  `crates/ide-workspace/src/settings.rs:45`).
* **The config hook** (`lsp.set_config_hook`, `crates/ide-host/src/project.rs:306`) is the
  single place where project model reaches servers. Per server start it applies, among
  others: `configure_clangd_database` (project.rs:142: uses root `compile_commands.json`
  or `.clangd CompilationDatabase`, else CMake build dir), Python `extraPaths` from
  attached dependency projects/interpreter paths, Maven profiles for jdtls, and for jdtls:
  * `ide_lsp::jdtls::configure_source_paths` (`crates/ide-lsp/src/jdtls.rs:68`) ←
    `ide_workspace::roots::unmanaged_java_source_paths` (`roots/java.rs:7`): **only when
    the server root has no pom/gradle/`.project`**, user-marked Source/Test roots become
    `java.project.sourcePaths` of jdtls's *invisible project*.
  * `configure_project_structure` (jdtls.rs:81): Project Structure `libraries` →
    `java.project.referencedLibraries.include` (+ `sources` attachments), module/project
    `compiler_output` → `java.project.outputPath`, Web facet `WEB-INF/lib/**/*.jar`.
  * JDK: `ide_sdk::apply::module_jdk` / `jdtls_jdk` / language level; all detected JDKs are
    registered as jdtls runtimes (`docs/en/languages/java.mdx` "JDK detection").
  * Run classpath for Java launches: `crates/ide-host/src/ops/java.rs:150,250,571`
    `apply_library_classpath(... project_structure.libraries ...)`, otherwise from jdtls
    `java.project.*` commands or java-analyzer `java-analyzer/projectClasspath`
    (`crates/ide-lsp/src/java_project.rs:17`).
* **There is no plugin hook in the config hook** (grep of `project.rs` for `plugin`: only
  injections & diagnostics). No `servers_hook` from plugins either (`set_servers_hook`
  used only by Arduino and tests, `crates/ide-lsp/src/lib.rs:4633`).
* **BSP**: no BSP client anywhere in `crates/` (grep `bsp|buildServer|buildTarget`:
  only `crates/ide-host/src/ops/xcode_bsp.rs`, which *generates* a config for
  sourcekit-lsp). The C-family TOMLs deliberately ignore `.bsp/` because Bazel writes it.
* `ide-workspace/src/dependencies/{cargo,go,maven,npm,pypi,python}.rs` (External
  Libraries) — closed set.
* JetBrains run-config import (`crates/ide-run/src/import/jetbrains.rs`) handles
  Python/Node/Java/Go/... types; **Bazel run configurations are skipped**.

### 2.3 What a plugin can influence (API surface relevant to project model)

* Read-only build info: `wit/workspace.wit` `interface build` — `dependencies` (Maven /
  Gradle graph only), `sdks` (installed JDKs/toolchains incl. `active`), `artifacts`
  (API 1.21). Requires `build.read`. **No write API** for roots, libraries, JDK, modules.
* `wit/views.wit` `interface settings` — only the plugin's **own** settings (`get`,
  `open`, `open-permissions`). No API to change IDE/project settings.
* `wit/host.wit:239` `interface language-servers` — `request`/`notify` to a running
  server by name, needs `lsp:<server>` + trusted project; **all standard LSP namespaces
  are refused** (`workspace/*`, `textDocument/*`, …; so no `workspace/executeCommand`,
  no `workspace/didChangeConfiguration`). Server-specific methods pass, e.g. jdtls
  `java/projectConfigurationUpdate`, `java/buildWorkspace`; Metals `metals/*`. Never starts
  a server. Semantic queries (definition/references/hover/document-symbols) API 1.21.
* `workspace.project.write-file` (`project.write`, high risk) can create files anywhere in
  the project except `.git` (`crates/ide-plugin/src/sandbox.rs:313`
  `resolve_writable_in_root` → `reaches_git_dir`). `.openidea/` is only protected for
  *background document edits* (`background_control_name`, sandbox.rs:210), **not** for
  `write-file`. So technically a plugin could write `.openidea/settings.toml`
  (Project Structure, `[languageServers.<name>]` env/init options, even new servers for
  built-in languages — `LanguageServerSettings` with `languages`/`root_markers`,
  `crates/ide-core/src/settings.rs:863`). This **circumvents the `process:` pinning model**
  and is not reload-triggering in a documented way; treat as an unsupported hack, needs a
  host API instead.

### 2.4 Realistic per-language Bazel integration routes (files servers read natively)

| Lang | Route | Plugin feasibility |
|---|---|---|
| Java | (a) Generate Eclipse `.project` + `.classpath` per Bazel "module" (src folders, `kind="lib"` jars incl. `bazel-out/.../*.jar` or copies, output folder). jdtls imports Eclipse projects (`.project` is a jdtls root marker) and the host's own root detection reads `.classpath` (`roots/eclipse.rs`). (b) Invisible project: Project Structure source roots + libraries → jdtls settings (needs settings write; user-driven or hack). (c) `java-analyzer.toml` — format lives in external repo `l0ng-ai/java-analyzer` (not vendored; verify whether it can express classpath/source roots). | (a) PARTIAL (pollutes tree; must be gitignored; jdtls must find jars via symlinked paths it can read — fine, jdtls is outside the sandbox). (b) needs HOST CHANGE for clean API. (c) unknown. |
| Kotlin | kotlin-lsp only imports Gradle/Maven (root markers). JetBrains kotlin-lsp may support a JSON workspace description — **unverified**. | HOST CHANGE / external server work. |
| Scala | Metals is a BSP client: write `.bsp/bazelbsp.json` (bazel-bsp / hirschgarten server) and Metals can connect (its `window/showMessageRequest` choice is handled by `crates/ide-lsp/src/message_requests.rs`). Root falls back to project root without markers. | PARTIAL (depends on Metals+bazel-bsp behaviour; cannot add `.bsp` root marker to scala). |
| Python | Write `pyrightconfig.json` (`extraPaths`, `executionEnvironments`) — basedpyright reads it, it's also a root marker; config file wins over IDE-sent settings. | POSSIBLE (file write). |
| Go | gopls + rules_go `GOPACKAGESDRIVER` env (or gopls setting `build.env`). Only settable via user Settings › Language Servers (env/init options) or the settings.toml hack. Inherited from IDE env if the user launches with it. | PARTIAL. |
| C/C++ | Generate `compile_commands.json` at root (e.g. hedron extractor run via `process:bazel`) → clangd picks it (`configure_clangd_database`, project.rs:142). | POSSIBLE. |
| Rust | Generate `rust-project.json` (rules_rust `gen_rust_project`) → rust-analyzer root marker. | POSSIBLE. |
| Starlark | Plugin language + starpls / bazel-lsp + plugin providers. | POSSIBLE (minus tree-sitter, §1.4). |

---------------------------------------------------------------------------------------------

## 3. Run configurations, gutter icons, test runners, debugger

### 3.1 Native model

* `RunConfig` (`crates/ide-run/src/lib.rs:44`): `id`, `name`, `kind` (`npm|cargo|gradle|
  maven|go|python|pytest|make|shell|…|plugin`), `command`, `args`, `cwd`, `env`,
  `detected`, `is_test`, `debug_adapter`, `allow_parallel`, `extras: RunExtras` (module,
  `params`, folder, `before_launch: Vec<BeforeLaunchTask>`, `build_policy`, compound,
  env files, emulate terminal, stop command, run target…). User configs persist in
  `.openidea/run.toml` / `run.local.toml`.
* Detection: `crates/ide-run/src/detect.rs:20+` — node, deno, cargo, gradle, maven, go,
  cmake, dotnet, swiftpm, xcode, zig… closed set; external detection via
  `ExternalDetection` implemented for plugins (`crates/ide-host/src/plugins/run_detectors.rs:158`).
* **Gutter ▶ icons** are frontend-only regex heuristics: `src/features/run/runGutter.ts`
  (`hasGutterTargets`), `src/features/run/targets.ts:54` `targetLanguage` (cs, rs, js/ts,
  py, php, go, java/kt/kts/scala/groovy, rb). Clicking resolves to an existing project
  configuration via `src/features/run/producers.ts` / `contextRun` — **no plugin hook**;
  in a Bazel project these show "Nothing to run here".
* Test tree parsers: frontend `src/features/run/testing/index.ts` — `frameworkFor` (line 84)
  picks by kind/command regex; `createTestParser` (~216) has cargo, js, playwright,
  cypress, pytest, unittest, phpunit (TeamCity messages, `teamcity.ts`), go, jvm, ruby,
  zig, swift, gtest/catch2/doctest/ctest; default = combined parser. `framework = "plugin"`
  routes output to the plugin `test-results` export. JUnit XML reports are read natively
  only for Maven/Gradle (`crates/ide-run/src/junit.rs`).
* Debugger: `crates/ide-dap` DAP client (`DebugManager`), adapters per language
  `[debugger]`; Java via java-debug in jdtls, Remote JVM Debug (attach/listen; JDWP relay
  `crates/ide-dap/src/jdwp.rs`), `crates/ide-jdwp` (JDWP codec for memory view),
  attach-to-process classification `crates/ide-dap/src/attach.rs` (`AttachKind::{Unity,
  Java, Node, Python, Dotnet, Go, Native}`; Java detected by `-agentlib:jdwp=` in the
  command line, `jdwp_address` line 60). Java sessions get every project Source/Test root
  as `sourcePaths` when the adapter's own model lacks the file
  (`crates/ide-host/src/ops/debug.rs:450-475`).

### 3.2 Plugin integration points (all in `wit/run.wit`, `wit/run-targets.wit`, `wit/exports.wit`)

* `[[contributes.runDetectors]]` — static, no code; marker `files` at root, one `command`
  (= `process:` grant), `args`, `test`, `framework`, `outputMode`.
* `[[contributes.runConfigurations]] files=[…]` + export `run-configurations` /
  `launch-configurations` (env + `debugger`) / `execution-configurations` (API 1.18, adds
  output mode). Up to 1000 entries/4 MiB; refreshed when configs are listed; runs without a
  window and can't prompt. `program` must be a granted `process:` program
  (`run_detectors.rs:184-190`). Kind becomes `"plugin"`, id `plugin:<plugin>:<id>`.
* Debugger variants (`launch-configurations.debugger`):
  * `launch(language-id)` → `debug_adapter` = that language's `[debugger].adapter`
    (`crates/ide-host/src/plugins/api.rs:4453`); the *program launched under the debugger
    is the configuration's program* (the approved one, e.g. `bazel`) → **not usable to
    debug a `bazel-bin/...` binary directly**.
  * `attach-child{kind, command-contains}` — host accepts
    `ATTACH_KINDS = ["dotnet","node","python","go","native","java"]`
    (`crates/ide-host/src/plugins/execution.rs:589`; `"java"` added in 1.21 per
    `docs/en/plugins/versioning.mdx:38`, WIT comment still lists 5). Candidates are
    **descendants of the run's pid, root excluded** (`ide_core::process::descendants`
    `skip(1)`, `crates/ide-core/src/process.rs:268`; `debug_attach_target`,
    execution.rs:1139). Caveat: `bazel run` makes the client `exec` the binary in-place
    (same pid) → not a descendant; use `--script_path` + a wrapper that forks, or
    `bazel test`'s forked test runner, or `--run_under`.
* `[[contributes.runConfigTypes]]` (API 1.20/1.21) — custom Run/Debug form rendered by a
  package web page (`openidea.runConfig.get/patch/...`), `prepareCommand` (receives `mode`
  run|debug) may return a JSON patch plus transient **`javaDebug {host?, port?,
  timeoutMs?}` (loopback JDWP attach)** and `logFiles` tails; `ownsBeforeLaunch`,
  `matchConfigPrefix`, `stopCommand` (`plugins/README.md` ~3090-3130). This is the best
  fit for "Bazel run/test with Debug" on JVM: run `bazel run --java_debug …` /
  `--jvmopt=-agentlib:jdwp=…server=y,suspend=y,address=localhost:5005` and return
  `javaDebug {port: 5005}`.
* `run.start / start-with-options / stop / upsert-configuration /
  open-edit-configurations` — start owned configs from commands (gutter actions, tree
  views); `run-exited`, `run-started`, `run-output` events (1.21).
* `test-results` export: `parse(config, chunk)` → suite/test start, passed, failed
  (expected/actual, location), skipped, output; `select-tests` returns full argv for
  rerun-failed / run single test. 10k events/4 MiB per batch.
* `run-configuration-completion` (argument field completion, e.g. target labels),
  `run-anything-provider` (`[[contributes.runAnything]] prefix = "bazel"`),
  `run-target-validation`, `run-targets.register` (argv wrapper for *all* runs of the
  project, e.g. `bazel run --run_under`? — debugging plugin targets is invalid).
* Gutter ▶ for any language: `language-features.gutter-actions` (`wit/language-features.wit:81`:
  `line, icon, tooltip, command, argument`) or `providers.line-markers` (`icon: run`),
  or `code-lenses`; declared via `[[contributes.providers]] kinds = ["gutter-actions"],
  languages = ["java","kotlin","python","go","starlark",…]`. Clicks run the plugin's own
  commands → `run.start`. Native ▶ icons will also appear (no way to suppress them).
* Console: `set-console-rules` (colours) and `set-console-links` (API 1.21; regex →
  plugin command) for `ERROR: /path/BUILD:12:3:` style output; `output.append` channels;
  `views.open-log-tab`; `views.open-terminal-session(-in)`.

### 3.3 Bazel-specific constraints

* Test XML (`bazel-testlogs/**/test.xml`) and `bazel-out` live behind symlinks outside the
  project → `project.read-file` refuses (`sandbox.rs:120` `resolve_in_root` canonicalizes
  and requires the real path under root). Needs `fs.read:<path>` (resolved real path; `~/`
  allowed; whole-FS grants refused — `docs/en/plugins/capabilities.mdx` ~103). macOS default
  output root `/private/var/tmp/_bazel_$USER` cannot be expressed per-user statically
  (could grant `fs.read:/private/var/tmp` or ask users to set `--output_user_root` under
  `~/`). Alternative: stream results from stdout (`--test_output=streamed`, BEP via
  `--build_event_json_file` written *inside* the project, e.g. `.bazel-ide/bep.json`).
* Process limits (`wit/io.wit:155+`): cwd is always the project root (or plugin data dir);
  `run-captured` up to 128 MiB per stream; at most 8 live children; env may only add
  variables; children die when the plugin is reclaimed (5 min idle,
  `docs/en/plugins/lifecycle.mdx:24`), on disable, or window close.
* Call budgets: commands/events/activation 5 s; inside `host::begin_task` 60 s renewed by
  each `report`/`is_cancelled` (`lifecycle.mdx` "Background work"). A blocking
  `process.run` of a multi-minute `bazel build` would exceed it — use `start-stream` + poll
  loop with `task.report`.

---------------------------------------------------------------------------------------------

## 4. Project view and tool windows

* Native tool windows are TypeScript features registered with `registerToolWindow`
  (`src/workbench/contributions.ts:5,475`); features in `src/features/*` (project-tree,
  build-tools (Maven/Gradle/sbt), run, debugger, services, dependencies, …). Closed set.
* Plugin tool windows: `[[contributes.views]] location = left|right|bottom|services`
  (`docs/en/plugins/guides/views.mdx`), rendered by the IDE from `view-provider.render`
  (`wit/views.wit`): body = `message | tree(list<tree-item>) | list | form | table | html`
  (sandboxed frame with `postMessage`), toolbar buttons, status line; events `button,
  activate, select, expand, collapse, field, cell, …`. Lazy children via `expandable` +
  `expand`. `views.refresh/reveal/set-badge/post-message`. Good enough for a **Bazel
  Targets tree** and a **Sync** view.
* Project view: `[[contributes.projectViewPanes]]` (API 1.21) + export
  `project-view-provider.modify-children` (`wit/project-view.wit`) can reorder/hide/group
  *real* file/dir nodes under virtual folders in a plugin-owned pane — **cannot inject
  non-file nodes** (e.g. targets) into the tree, nor change the built-in "Project" pane.
  `project-view.refresh/select-in`; `projectViewContext` menus; `project-tree-expanded`
  event (1.21); `decorations.set-file(-note/-icon)` for per-file badges/notes/icons
  (`wit/decorations.wit`).
* Excluding `bazel-*` symlinks: the index/search/vfs walkers use `follow_links(false)`
  (`crates/ide-vfs/src/lib.rs:358`, `crates/ide-index/src/filter.rs:55`,
  `crates/ide-search/src/engine.rs:226`), and `.gitignore` is honoured, so they are not
  indexed. They still appear as entries in the tree; marking them Excluded needs the user
  (Project Structure) — no plugin API.
* Other UI points: status bar items (`ui.set-status-item`, `[[contributes.statusBar]]`),
  notifications with action buttons, `ui.pick/input/confirm`, `[[contributes.dialogs]]`,
  `editorPanels`, `overlays`, `customEditors` (e.g. a `.bazelproject` editor),
  `[[contributes.settings]]` pages, menus/keymaps/commands.

---------------------------------------------------------------------------------------------

## 5. Indexing and Search Everywhere

* Host index: `crates/ide-index` (redb + nucleo), files + symbols from tree-sitter tags only
  (`worker.rs:1016`). Search Everywhere also uses LSP `workspace/symbol`
  (`crates/ide-host/src/ops/lsp.rs:1359`).
* `[[contributes.documentIndexers]] extensions = [...]` + export `document-indexer.index`
  (`wit/indexing.wit`): per-document `definitions`/`references`/`aliases`/`markers`
  keyed by plugin strings; host answers Go to Declaration, Find Usages, Rename skipping,
  gutter markers without calling the plugin again. Limits 4096 anchors/doc, one indexer per
  plugin, `project.read`, trusted projects. **Matching is by file extension only**
  (`crates/ide-host/src/plugins/navigation.rs:747-798`, 1-32 alnum extensions; match at
  ~283 uses `path.extension()`), so `BUILD`/`WORKSPACE` (no extension) are **not
  indexable**; `BUILD.bazel`, `MODULE.bazel`, `*.bzl` are. Perfect fit otherwise for
  label → target navigation (`"//pkg:name"` references → `name = "…"` definitions) and
  `load("//x:defs.bzl", "sym")` navigation.
* `[[contributes.searchCategories]] id, title` + export `search-provider.search`
  (API 1.13, `wit/search.wit`): a custom Search Everywhere tab returning items with a
  `location` or a plugin `command` target → "Bazel Targets" tab. 1-200 results, cancelled
  on new query.
* `workspace.project.symbols(query, limit)` / `find-files` / `search-text` for plugin-side
  lookups.

---------------------------------------------------------------------------------------------

## 6. Existing Bazel / Starlark / BSP mentions (exhaustive grep `-ri bazel|starlark|BUILD.bazel`)

* `src/ui/icons.tsx:232` (`"file-bazel": "fileTypes/bazel"`), `:1235` (names `build
  workspace .bazelrc .bazelversion`), `:1354` (extensions `bazel bzl`);
  `src/ui/icons.test.tsx:332` (`BUILD.bazel` → `file-bazel`).
* `THIRD_PARTY_LICENSES.md:51` (expui `fileTypes/bazel` icon from intellij-community).
* `crates/ide-spell/src/dict/cspell-terms.txt:543` (`bazel`).
* `languages/c.toml:22`, `cpp.toml:27`, `objective-c.toml:14`, `objective-cpp.toml:14`,
  `docs/{en,zh}/languages/cpp.mdx:48`: "`.bsp` directory also belongs to sbt, Mill and
  Bazel" → only `buildServer.json` triggers sourcekit-lsp.
* No other hits in `crates/`, `src-tauri/`, `java/`, `languages/`, `plugins/`.

---------------------------------------------------------------------------------------------

## 7. Gap analysis — hirschgarten feature → OpenIDEA plugin feasibility

| Bazel feature (hirschgarten) | Verdict | How / what blocks it |
|---|---|---|
| Detect BUILD/WORKSPACE/MODULE.bazel/.bzl as Starlark | **POSSIBLE** | `[[contributes.languages]]` (§1.3); nothing built-in claims these names. Icons already exist. |
| Starlark highlighting, comments, indent, bracket matching | **POSSIBLE** | `ui-mode = "Python"`, `line-comment = "#"`, `indent`. Or `syntax-provider` highlights for Starlark-specific token kinds. |
| Starlark structure view / folding | **POSSIBLE** | `syntax-provider` outline/folding (hand-written parser in Wasm) or LSP. |
| Reuse tree-sitter Python grammar for Starlark (`tree-sitter = "python"`) | **HOST CHANGE** | `Syntax` built from built-in defs only (`syntax/mod.rs:106-145`, `ide-host/src/lib.rs:351`). Fix: rebuild `Syntax::with_languages` from the effective registry incl. plugin/user languages on `plugin_languages_changed`, or bundle `tree-sitter-starlark`. |
| Starlark symbols in Go to Symbol / project index | **PARTIAL** | No grammar → not in `ide-index`. Use LSP `workspace/symbol` (starpls) or a `searchCategories` tab. |
| Starlark completion / hover / go-to-def / references / rename / diagnostics | **POSSIBLE** | Starlark LS in the language TOML (`process:starpls`) and/or plugin providers (`completion`, `hover`, `definition`, `rename-provider`, `diagnostics-provider`, `semantic-tokens`, `inlay-hints`). |
| Label navigation `"//pkg:target"` → target definition; `load()` navigation | **PARTIAL** | `document-indexer` works for `*.bzl`, `BUILD.bazel`, `MODULE.bazel`, but **not extensionless `BUILD`/`WORKSPACE`** (extension-only matching, navigation.rs:747-798). Fallback: `providers.definition` resolving on demand (reads files via `project.read-file`). Host fix: allow `filenames`/`languages` in `documentIndexers`. |
| buildifier formatting / lint | **POSSIBLE** | `language-features.format` + `process:buildifier`; lint via `diagnostics-provider` or `diagnostics.publish`; quick fixes via `code-actions`. |
| `.bazelrc`, `.bazelproject` (project view file) languages + completion | **POSSIBLE** | Separate plugin languages + providers; `.bazelproject` could also be a `customEditor`. |
| Project import / sync (`bazel query`, aspects, BEP) | **PARTIAL** | Run `bazel` via `process:bazel` (`start-stream`, task with progress, ≤128 MiB output). Aspect outputs under `bazel-out` need `fs.read:` grant or must be redirected into the project. 5-min idle reclaim kills long-lived children; budgets need task heartbeats. |
| Use a BSP server (bazel-bsp / hirschgarten server) as the model engine | **PARTIAL** | No host BSP client. Plugin can speak JSON-RPC over a child's stdio (`process.start` + `write`/`poll`), but the child dies on reclaim/disable; plugin must restart and re-sync. A host-side BSP client would be a HOST CHANGE. |
| Feed Java source roots / classpath / output dirs / JDK to code insight | **PARTIAL → HOST CHANGE for a clean path** | No API to set Project Structure, libraries, module JDK or jdtls settings. Workarounds: generate Eclipse `.project`/`.classpath` (jdtls imports; host parses `.classpath` for roots) or `java-analyzer.toml` (format unverified). JDK per module cannot be set except via `.classpath` JRE container / settings hack. Needs a host "project model provider" extension point feeding `ProjectStructureSettings`-like data into the config hook (`project.rs:306`) and `ops/java.rs` run classpath. |
| Kotlin code insight in Bazel projects | **HOST CHANGE** (or upstream LS work) | kotlin-lsp/fwcd import only Gradle/Maven; plugin can't add servers or markers to `kotlin`. |
| Scala via Metals + BSP | **PARTIAL** | Write `.bsp/*.json` for bazel-bsp; Metals at project root may connect. Untested; can't add markers to `scala`. |
| Python code insight (deps from external repos, generated code) | **POSSIBLE/PARTIAL** | Generate `pyrightconfig.json` with `extraPaths` (paths under `bazel-bin`/external may be outside the root — pyright reads them fine, plugin only writes the file). Interpreter selection is IDE-owned. |
| Go code insight | **PARTIAL** | Needs `GOPACKAGESDRIVER` for gopls: only via user settings (Language Servers env) or IDE env; no plugin API. |
| C/C++ code insight | **POSSIBLE** | Generate `compile_commands.json` at root; clangd picks it (`project.rs:142`). |
| Rust code insight | **POSSIBLE** | Generate `rust-project.json`. |
| Exclude `bazel-*` / convenience symlinks from the tree | **PARTIAL** | Already not indexed/searched (no symlink following); hiding/marking excluded needs user action or settings hack. A plugin `projectViewPanes` pane can omit them in its own pane only. |
| "Bazel Targets" tool window (tree, filter, actions) | **POSSIBLE** | `[[contributes.views]]` tree body + toolbar + events; `set-badge`; context via commands. |
| Inject targets into the native Project tree | **HOST CHANGE** | `project-view-provider` only regroups real file nodes into virtual folders in a plugin pane. |
| Run/build/test configurations (`bazel run/build/test //t`) | **POSSIBLE** | `execution-configurations` (dynamic) / `runDetectors` / `runConfigTypes` (custom form with target field, `run-configuration-completion` for labels) / `run.upsert-configuration`. |
| Gutter ▶ on BUILD targets and on test classes/methods in .java/.kt/.py/.go | **POSSIBLE (with duplicate native icons)** | `gutter-actions` / `line-markers` providers for any language id; native regex ▶ icons can't be suppressed and won't resolve to Bazel configs (`src/features/run/producers.ts` has no plugin hook). |
| Test results tree (incl. rerun failed / run single) | **POSSIBLE/PARTIAL** | `framework = "plugin"` + `test-results.parse` on streamed output; `select-tests` → `--test_filter`. Reading `test.xml` requires `fs.read:` to the output base. |
| Debug JVM targets/tests | **PARTIAL** | `runConfigTypes.prepareCommand` returning `javaDebug {port}` (1.21) or `attach-child kind="java"` (JDWP in cmdline; pid must be a descendant of the run). Needs jdtls + java-debug running; breakpoints/source lookup depend on jdtls knowing the sources (Eclipse metadata route) — host adds project Source/Test roots as `sourcePaths` (`ops/debug.rs:450-475`). Built-in "Remote JVM Debug" config also works manually. |
| Debug Python/Go/C++ targets | **PARTIAL** | `attach-child` `python|go|native` to descendants of the run; `bazel run` exec-in-place pid caveat; `launch(lang)` debugs the approved program (bazel), not the built binary. |
| Starlark debugger (Bazel `--experimental_skylark_debug` protocol) | **PARTIAL** | Only via a DAP adapter: plugin language `[debugger]` pointing at an external Starlark-DAP bridge program (`process:` grant). No custom debug protocol in Wasm. |
| Build console with clickable errors, problems from build | **POSSIBLE** | Run console + `set-console-links`; `diagnostics.publish(path, …)`; `output` channels / `open-log-tab`. |
| Hotswap, coverage, profiler integration for Bazel runs | **HOST CHANGE** (mostly) | Coverage/profiler launch plans are host-coded (`crates/ide-coverage`, `crates/ide-profiler`); Java hotswap tied to jdtls/run classpath (`crates/ide-run/src/java_hotswap.rs`). |
| Auto re-sync on BUILD/MODULE changes | **POSSIBLE** | `events.subscribe-paths("files-changed", ["**/BUILD", "**/BUILD.bazel", "**/*.bzl", "MODULE.bazel"])`, `watched-files-changed`, `on-schedule`. |
| Sync status/progress UI | **POSSIBLE** | `begin_task` (progress in background tasks), status bar item, notifications with actions. |
| Search Everywhere: targets | **POSSIBLE** | `searchCategories` tab; Run Anything `bazel` prefix (`runAnything`). |
| External repos (`@maven//:…`, `external/`) browsing as libraries | **HOST CHANGE** | External Libraries is a closed set (`ide-workspace/src/dependencies/*`); `ProjectStructureSettings.content_roots` could show them but is not plugin-writable. Plugin tree view is the only option. |
| Multi-project/JDK selection per target | **HOST CHANGE** | `build.sdks` is read-only; module JDK only via Project Structure. |
| Import hirschgarten `.idea` Bazel run configs | **HOST CHANGE / plugin re-import** | `crates/ide-run/src/import/jetbrains.rs` skips unknown types; plugin could parse `.idea/runConfigurations/*.xml` itself and `upsert-configuration`. |

### 7.1 Highest-value host changes to request upstream

1. **Project-model provider extension point**: let a plugin publish modules (source / test /
   resource roots, excluded dirs, output dirs, libraries with sources, module deps, JDK /
   language level) consumed by `ProjectRoots`, the jdtls config hook
   (`ide_lsp::jdtls::configure_source_paths` / `configure_project_structure`), Python
   `extraPaths`, run classpath (`ops/java.rs`), debugger `sourcePaths` and External
   Libraries. Alternatively, a writable subset of `ProjectStructureSettings` behind a
   capability.
2. **Language-server config contribution for built-in languages**: allow a plugin to add
   env / init options / settings / extra root markers (e.g. `GOPACKAGESDRIVER`,
   `.bsp` for Metals, `MODULE.bazel` markers for jdtls invisible projects) — today only
   user settings can (`LanguageServerSettings`, `settings.rs:863`).
3. **Honour `tree-sitter = "<bundled>"` in plugin/user language definitions** (rebuild
   `Syntax` from the effective registry), or bundle `tree-sitter-starlark`.
4. **`documentIndexers` by language id / filenames**, not just extensions.
5. A **BSP client** in the host (or long-lived plugin-owned processes exempt from idle
   reclaim) and a sanctioned way to read Bazel's output base (`bazel info output_base`-scoped
   read grant).
6. Run gutter producer hook so native ▶ on Java/Kotlin/Python/Go tests can route to plugin
   configurations instead of "Nothing to run here".

---------------------------------------------------------------------------------------------

## 8. File index (quick reference)

* Language definitions & registry: `languages/*.toml`; `crates/ide-language/src/lib.rs`
  (structs), `registry.rs` (BUILTIN, overlay, detection), `plugin_point.rs` (plugin
  languages + process pins), `syntax/{mod,grammars,external,cache,highlight}.rs`.
* Frontend language modes: `src/editor/core/cm/languages.ts` (461 `findLanguageDescription`),
  `src/features/plugins/languageVisuals.ts`.
* LSP manager: `crates/ide-lsp/src/lib.rs` (routing ~880-1000, hooks ~4624-4633),
  `jdtls.rs`, `java_project.rs`, `kotlin_lsp.rs`, `message_requests.rs`.
* Project open & config hook: `crates/ide-host/src/project.rs` (142 clangd, 306 hook,
  ~384 jdtls source paths/project structure).
* Roots: `crates/ide-workspace/src/roots/*.rs`; settings: `crates/ide-core/src/settings.rs`
  (2273 `ProjectLibrary`, 2329 `ModuleStructureSettings`, 2384 `ProjectStructureSettings`,
  863 `LanguageServerSettings`); `crates/ide-workspace/src/settings.rs:45` layering.
* Build tools: `crates/ide-build/src/{lib,maven,gradle,sbt,sync}.rs`, `jbuild/`.
* Run: `crates/ide-run/src/{lib,detect,junit}.rs`, `import/jetbrains.rs`;
  frontend `src/features/run/{runGutter,targets,producers}.ts`, `testing/index.ts`.
* Debug: `crates/ide-dap/src/{lib,attach,jdwp,adapter}.rs`,
  `crates/ide-host/src/ops/debug.rs`.
* Plugin host glue: `crates/ide-host/src/plugins/{run_detectors,execution,api,navigation,
  project_view,views,search,mod}.rs`; sandbox `crates/ide-plugin/src/sandbox.rs`;
  WIT host bindings `crates/ide-plugin/src/wit_host.rs` (1207 `write_file`).
* Plugin docs: `plugins/README.md`, `docs/en/plugins/{manifest,capabilities,lifecycle,
  versioning}.mdx`, `docs/en/plugins/guides/*.mdx`, `docs/en/languages/{adding,java}.mdx`.
* Example plugins: `plugins/official/solidity` (language + syntax-provider + runDetectors),
  `plugins/official/test-runner` (gutter → `run.start`, test-results), `checkstyle`
  (process + diagnostics), `mybatis` (on-demand `definition` + `line-markers` + `completion`
  providers across Java/XML, no document indexer). A document-indexer fixture lives under
  `crates/ide-plugin/tests/fixtures/` / `docs/en/plugins/guides/indexing.mdx`.
