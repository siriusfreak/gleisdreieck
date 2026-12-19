# gleisdreieck — Design: a Bazel plugin for OpenIDEA (port of JetBrains hirschgarten)

Status: **design baseline v2.1** (2026-12-06; v1 revised after the feasibility, parity and work-breakdown reviews;
v2.1 applies the WP0.5 verdicts and the §5.1a exit rule — see "Review resolution" at the end). This document is the single source of truth for the implementation.
Audience: engineers who implement one work package (§5). Read §0, §2.1–2.3, your package in §5, and the research
notes your package lists. Nothing here requires building OpenIDEA.

---

## 0. Ground rules, decisions, conventions

### 0.1 Fixed decisions (do not revisit without the architect)

| # | Decision |
|---|---|
| D1 | Target plugin API **1.21**: `engines.openidea = "^1.21"`. SDK = `openidea-plugin` from tag `v0.1.58-nightly.20261205`, **vendored** at `<repo>/vendor/openidea-plugin` (byte-identical to the tag; see `vendor/openidea-plugin/VENDORED.md`). Depend on it by path. |
| D2 | Toolchain Rust **1.100.0** with `wasm32-wasip2` (`rust-toolchain.toml`). Source `scripts/env.sh` before cargo (the `~/.cargo/bin` proxies are broken on this machine). |
| D3 | Do **not** build OpenIDEA or `ide-host`. Never modify anything under `<repo>/_ref`. |
| D4 | Pure logic lives in SDK-free crates that compile natively **and** for `wasm32-wasip2`; one thin cdylib plugin crate glues them to the host. |
| D5 | Plugin id `gleisdreieck.bazel`; display name "Bazel (gleisdreieck)". |
| D6 | Starlark support is **our own** lexer/parser/semantics (port of hirschgarten), exposed through `syntax-provider` + editor providers. No `ui-mode` (it would disable provider highlights, verify-starlark-plumbing §2.2). **0.1.6:** `ui-mode = "Python"` after all (issue #2): provider highlights were never re-requested in remote windows (docs/UPSTREAM.md R1, l0ng-ai/openidea#11157); the window's Python mode plus our semantic tokens colour Starlark everywhere. No Starlark language server is declared in MVP. |
| D7 | Project model reaches language servers only through files those servers read: Eclipse `.project`/`.classpath` (Java, live), `pyrightconfig.json` (Python, live), and a **one-time, user-confirmed** `.openidea/settings.toml` patch (static settings, needs reopen). verify-project-model.md is authoritative. |
| D8 | All Bazel invocations by the plugin are **non-blocking jobs** (`host::start` + timer polling). No blocking `run*` call for `bazel` except inside MCP tools (documented limit). |
| D9 | Aspect = vendored JetBrains `intellij-aspect` @ `7a2dc9bdd3f75f135b1a79695fb8685f2fdb6362` with **one patch**: `ide_info.bzl` writes `json.encode(struct(**info))` instead of `proto.encode_text(...)`. |
| D10 | Project license: **Apache-2.0** (compatible with every copied source; §7). |
| D11 | Supported Bazel versions = hirschgarten's: **7.5+, 8.2+, 9.x** (`HG/intellij.bazel.commons/src/org/jetbrains/bazel/commons/BazelInfo.kt:70-74`). Older releases get one warning notification (text of HG `deprecated()`); sync still runs but there are **no Bazel 6 code paths** (no `label_kind` fallback). Fixtures and e2e pin 8.2.0; e2e must never run on the locally cached 6.1.0. |
| D12 | Runtime limits are design inputs (§3.2): 256 MiB linear memory, 5·10⁹ fuel per call, 500 ms hard limit for editor calls, panics abort. A trap or rebuild **kills every child process** of the plugin. |

### 0.2 Source-of-truth precedence
`verify-*.md` > this document's "verified" statements > other research notes. Where the notes and `verify-*.md`
disagree, the verify files win (they list corrections). Items still unverified are tagged **[U-n]** and collected in
Appendix B with the work package that must verify them.

### 0.3 Research notes (all in `<repo>/docs/research/`)
- `verify-process-fs.md` (process/fs/timers/budgets — **authoritative**)
- `verify-project-model.md` (language-server routes — **authoritative**)
- `verify-starlark-plumbing.md` (languages, providers, indexer, buildifier, manifest — **authoritative**)
- `verify-run-test-ui.md` (run configs, test tree, gutters, views, status, notifications, settings, MCP — **authoritative**)
- `hirschgarten-sync.md` (sync pipeline, aspect, BEP, mapping)
- `hirschgarten-languages.md` (Starlark, labels, builtins, inspections, bazelrc, projectview)
- `hirschgarten-run-ui.md` (run/test/debug command lines, filters, UI)
- `openidea-plugin-api.md`, `openidea-plugin-patterns.md`, `openidea-host-internals.md` (API reference; see corrections)

### 0.4 Conventions used in this document
- Paths: `HG/` = `_ref/hirschgarten/`, `OI/` = `_ref/openidea/`, `IA/` = intellij-aspect (copy at `third_party/intellij-aspect/`).
- **Offsets**: all logic crates use **UTF-8 byte offsets** (`gd_core::TextRange`). Conversion to OpenIDEA's
  0-based line / **UTF-16** column happens only in the plugin crate (`gd_core::LineIndex`). The syntax-provider export
  takes UTF-8 offsets directly.
- "Project root" = the OpenIDEA project root; "workspace root" = Bazel workspace root (`bazel info workspace`).
- Labels are written canonical-internally as `@@<canonical repo>//<pkg>:<name>`; main repo = `@@//pkg:name`.
- Rust signatures in this document are normative for **public** APIs. Private structure is up to the implementer.
  Add public items freely; do not change or remove the listed ones without updating this document.

---

## 1. Goals & scope

### 1.1 Goals
1. Port **as much of hirschgarten as API 1.21 allows**: Bazel project import (sync with the intellij aspect),
   targets tool window, run/test/debug configurations with a test tree, gutters, build with problem reporting, and the
   full Starlark / `.bazelproject` / `.bazelrc` / `.bazelversion` editing experience.
2. Degrade gracefully: every feature has a documented fallback when a capability is refused
   (`process:bazel`, `project.write`, `fs.read:<output base>`, `run.output`) or the project is untrusted.
3. Keep all non-trivial logic natively unit-testable (`cargo test`) and drive end-to-end tests against a real
   `bazel` without OpenIDEA through a native host shim (`tools/gd-cli`).
4. Produce a precise list of host changes to propose upstream for what the API cannot do (§1.4).

### 1.2 Non-goals (v1)
Windows support (designs keep paths abstract, but nothing is tested on Windows); Android/mobile-install; IntelliJ
`.idea` run-config import; JetBrains devkit/monorepo features; hotswap; profiler; Scala code insight; a BSP server.

### 1.3 Feature-parity matrix

Status legend: **MVP** = in the first complete release (milestones M1–M3, §5.4); **Later** = designed, scheduled after
MVP; **Host Hn** = impossible or unreasonable without host change *Hn* (§1.4), with the best interim behaviour noted;
**Cut** = removed from scope by a verdict (row kept for traceability; nothing of it is implemented).

#### A. Project import / sync

| # | hirschgarten feature | OpenIDEA mechanism | Status | Notes |
|---|---|---|---|---|
| A1 | Detect Bazel workspace on open (MODULE.bazel / WORKSPACE / WORKSPACE.bazel / WORKSPACE.bzlmod) | `activation = on-startup-finished`; `Project::exists`; `when = workspaceContains:…` for views/menus | MVP | §4.1 |
| A2 | Find bazel binary (PATH `bazel` → `bazelisk`) | optional caps `process:bazel`, `process:bazelisk`; user may pick a custom executable per project in Settings › Plugins | MVP | binary pinned by hash (verify-process-fs §1.2) |
| A3 | `bazel_binary:` project-view section | cannot exec arbitrary paths; notify user to choose that file as the `process:bazel` executable (`open_permissions`) | MVP (advisory) | |
| A4 | Download bazelisk when missing | — | Host H8 | interim: notification with install hint |
| A5 | `bazel info` (+ starlark-semantics parse) | job (`host::start`) | MVP | |
| A6 | Project view file selection / template creation (`.bazelbsp/.bazelproject`) | `project.write-file` | MVP | in-memory default if `project.write` refused |
| A7 | Repo mapping (bzlmod `mod dump_repo_mapping`, `mod graph` + `mod show_repo` for rule-set repos, post-aspect `show_repo` for local repos) | jobs | MVP | WORKSPACE mode: `enabled_rules` / `query //external:*` (MVP-lite) |
| A8 | Rule-set detection (java/kotlin/python/go/proto/cc/scala) incl. URL match + version gates (protobuf ≥ 27) | `gd-sync::rulesets` | MVP | HG `ProjectResolver.kt:118-145`, `BazelBspAspectsManager.kt:80-117` |
| A9 | Materialize aspect into `.bazelbsp/` with load rewriting, write-if-changed | `project.write-file` (creates dirs) | MVP | requires `project.write`; else query-only sync |
| A10 | Sync build with aspect + BEP, read `*.intellij-info.txt` | job + BEP JSON in `plugin-dir`; info files read via `fs.read:` grant on the output base | MVP | info source "outputBase" (§4.2.3) |
| A10b | (new) grant-free info retrieval | (was: `bazel aquery --aspects … --include_file_write_contents --output=streamed_jsonproto`) | **Cut (WP0.5: U-21 false)** | aquery has no line-delimited JSON output on 7.5/8.2/9.3; whole-document `jsonproto` violates D12. Without an `fs.read` grant the sync is query-only (§4.2.3) |
| A11 | Phased sync (query first) | `bazel query --output=streamed_jsonproto` → target index | MVP | always runs as phase 1 ("quick sync") |
| A12 | Build & Resync (`intellij-build` output group) | same job + output group | MVP | |
| A13 | Sharded sync (`shard_sync`, OOM retry) | sequential jobs over pattern shards | Later | |
| A14 | Partial sync of packages / directories | patterns `//pkg:all`, `//dir/...` + snapshot merge | MVP | |
| A15 | Partial sync of a source file (owner query `same_pkg_direct_rdeps`) | `bazel query … --output=label` | Later | |
| A16 | `.bzl` change → `rbuildfiles` scope | query | Later | MVP: notify "sync needed" |
| A17 | Gazelle pre-sync (`gazelle_target`) | `bazel run <label>` job | MVP | |
| A18 | Snapshot persistence (skip sync on restart) | sharded JSON in `fs::plugin_dir()` + `storage` meta | MVP | ≤ 16 MiB per file → sharded |
| A19 | Auto-sync on startup when no snapshot / execroot changed | setting `syncOnOpen` | MVP | |
| A20 | Java/Kotlin modules, source roots, libraries, JDK → IDE | Eclipse `.project` + `.classpath` (live), `[languages.java] jdk` once | MVP | jdtls sees Kotlin as jars; kotlin-lsp gets `workspace.json` (A23) |
| A21 | Python source roots, external site-packages, interpreter | `pyrightconfig.json` (live); `[languages.python] interpreter` once | MVP | never clobber a user-owned file |
| A22 | Go packages for gopls | rules_go's packages driver: `.bazelbsp/gopackagesdriver.sh` + `GOPACKAGESDRIVER` and gopls `directoryFilters` via settings.toml once ("Configure Go", §4.2.6) | MVP | executable bit: daemon mode 0755; in-IDE optional `process:/bin/chmod`, else the user runs the shown `chmod`; reopen needed ([#8400](https://github.com/l0ng-ai/openidea/issues/8400)) |
| A23 | Kotlin code insight | kotlin-lsp's JSON importer: `<project root>/workspace.json` (live; `gd_model_writers::kotlin_lsp`), one module per group of imported JVM targets sharing a source root, transitive module/library dependencies, `associates` → friend modules, Bazel toolchain JDK as SDK; written when the model has Kotlin; optional `lsp:kotlin-lsp` sends `intellij/reloadWorkspace` once per session | MVP (0.1.2) | strict decoder: only the keys verified against kotlin-server 271 (docs/research/jvm-spike.md §4); JetBrains calls the JSON import temporary; Kotlin jars stay on `.classpath` for Java → Kotlin in jdtls |
| A24 | C/C++ (`compile_commands.json`) | aquery `CppCompile` → own generator, or hedron `refresh_all` | Later | never write `buildServer.json`; aquery output must be parsed memory-bounded (no `streamed_jsonproto`, U-21) |
| A25 | Scala (Metals/BSP) | — | Host H1 | out of scope |
| A26 | Exclude `bazel-*` and `-dir` project-view entries | settings.toml `[projectStructure] excluded` (once, reopen); `.project` resource filter (live) | MVP | symlinked dirs are already not indexed |
| A27 | External repos as "External Libraries" | Java libs in `.classpath` only | Host H1 | targets view lists external targets |
| A28 | Hard-link outputs into IDE cache | not needed (no remote-minimal mitigation possible) | Later | |
| A29 | "Unsynced file" banner / tab colour / tree marks | `decorations.set_file_note` "not in sync" | MVP-lite | editor banners: Host H10 |
| A30 | Load other project view ("Load Project View") | storage override + resync | MVP | |

#### B. Run / test / debug / build

| # | hirschgarten feature | OpenIDEA mechanism | Status | Notes |
|---|---|---|---|---|
| B1 | Bazel run-config type with editor | `[[contributes.runConfigTypes]] id="bazel"` + `web/run-config.html` + `prepareCommand` | MVP | §4.4.2 |
| B2 | Configurations for targets | `execution-configurations` export (≤ 1000, ids `bz-…`) + two ad-hoc configs | MVP | list reloads only on IDE triggers (verify-run-test-ui C5) |
| B3 | `bazel run` binary | Run tool window via `run.start` | MVP | |
| B4 | `bazel test` + test tree | `framework="plugin"` + `test-results.parse` over console text; test.xml (location from the run's BEP) enrichment when grant exists | MVP | §4.4.4; exported `bz-*` configs only |
| B5 | Test filters from gutter (Java/Kotlin class+method, Go test/subtest, Python pytest/unittest, gtest incl. `TEST_P`/typed) + JVM entry-point and Python main-file target matching | `gd-runtest::detect` + `filter` | MVP | Catch2: Later |
| B6 | Rerun failed / run selected tests | `select_tests` → full argv | MVP | |
| B7 | Run "all tests in directory" | `//dir/...` via ad-hoc test config | MVP | |
| B8 | Build target / package / file / project | plugin job + Output channel + diagnostics | MVP | §4.3 |
| B9 | Diagnostics from build (javac/kotlinc/clang/go, `ERROR:` lines) | `diagnostics.publish` + BEP action stderr (grant) or console parsing | MVP | |
| B10 | Clickable labels/paths in consoles | `set_console_links` (labels); built-in file:line links | MVP | |
| B11 | Build progress | status-bar item updated per tick (tasks cannot span ticks) | MVP | |
| B12 | JVM debug (JDWP) | `runConfigTypes.prepareCommand` → `javaDebug{port}` + `--test_arg=--wrapper_script_flag=--debug=<p>` (tests) / `-- --wrapper_script_flag=--debug=<p>` (binaries); `matchConfigPrefix="bz-"` | MVP | only from the IDE **Debug** button; gutter-initiated debug: Host H4 |
| B13 | Python / Go / C++ debug | attach-child cannot see processes exec'd by the bazel client | Host H4 | Later experimental: `--script_path` + `process:bash` wrapper |
| B14 | `--script_path` run mode ("Run with Bazel" = false) | script in plugin-dir, parser `gd-runtest::script` | Later | needs a shell capability |
| B15 | Coverage (`bazel coverage`, LCOV) | job + `fs.read` LCOV + editor decorations + coverage view | Later | native coverage view: Host H13 |
| B16 | Starlark (analysis) debugger | needs a DAP adapter | Host H14 | |
| B17 | Synthetic run targets (main in a library) | write `.bazelbsp/synthetic_targets/...` | Later | |
| B18 | Run Anything `bazel …` | `runAnything` + timer workaround for `start_run` [U-2, source-verified] | MVP | fallback path behind one constant |
| B19 | Run-config arguments completion (labels, flags) | `run-configuration-completion` | MVP | |
| B20 | Save target as named run config | `run.upsert_configuration` + `open_edit_configurations` | MVP | saved configs are user-runnable only (C9) and get **console output only, no test tree** (Host H16) |
| B21 | Hotswap, profiler | — | Host H13 | out of scope |
| B22 | `import_run_configurations` (XML) | upsert | Later | |

#### C. UI

| # | hirschgarten feature | OpenIDEA mechanism | Status | Notes |
|---|---|---|---|---|
| C1 | Bazel tool window: target tree, filter (all/runnable/testable), lazy packages, double-click run/test/build | `[[contributes.views]] id="targets"` tree + toolbar buttons + `viewItem.context` menus + `details` pane | MVP | §4.6 |
| C2 | Tool-window search | native speed search on tree; Search Everywhere tab | MVP | |
| C3 | File Targets status-bar widget | `set_window_status_item_menu("bazel-file", …)` on `editor-focused` | MVP | |
| C4 | Sync status widget/menu | per-window `set_window_status_item_menu("bazel", …)` from that root's window calls | MVP | never the global item (it shows in every window) |
| C5 | Search Everywhere "Bazel" (targets) | `[[contributes.searchCategories]] id="targets"` | MVP | not in the "All" tab |
| C6 | Actions: Resync, Build&Resync, Resync files/dirs, Copy label, Jump to BUILD, Add/Exclude dir in project view, Open project view, New Bazel package, Load project view | commands + menus + keymaps (§3.8) | MVP | |
| C7 | Settings pages | `[contributes.settings] schema` | MVP | |
| C8 | Notifications with actions | `notify_with_actions` / `Project::notify` | MVP | |
| C9 | Bazel log ("Collect Bazel logs") | Output channel "Bazel" (argv + stderr of every job) | MVP | |
| C10 | Project tree: Bazel package icons, `.bazelignore`d marks | `set_file_icons` (≤ 10 000) / `set_file` | Later | |
| C11 | Extra tree nodes "Excluded/Unimported directories" | `projectViewPanes` (plugin pane only) | Later | built-in pane: Host H1 |
| C12 | Editor banner "unresolved imports → Build & Resync" | notification instead | Host H10 | |
| C13 | Proxy forwarding to Bazel | env add-only; cannot override existing vars | Later | |
| C14 | New project wizard | `[[contributes.fileTemplates]]` for BUILD.bazel / MODULE.bazel / .bazelproject | MVP (templates only) | |
| C15 | (new) MCP tools for agents | `[[contributes.mcpTools]]` read-only tools | MVP | |
| C16 | (new) Agent skill | `[[contributes.skills]] skills/bazel/SKILL.md` | MVP | |

#### D. Languages

| # | hirschgarten feature | OpenIDEA mechanism | Status | Notes |
|---|---|---|---|---|
| D1 | Starlark file types (BUILD, WORKSPACE, *.bzl, *.bazel, *.bzlmod, *.star, *.bzl.template) | `languages/starlark.toml` | MVP | verified snippet |
| D2 | Lexer + indent lexer + error-tolerant parser | `gd-starlark-syntax` | MVP | |
| D3 | Lexical highlighting | `syntax-provider.highlights` | MVP | |
| D4 | Semantic highlighting (named args, BUILD callees, def names, type params) | `semantic-tokens` kind | MVP | |
| D5 | Commenter | `line-comment = "#"` | MVP | |
| D6 | Brace matching / auto-close / smart indent on Enter | no language-TOML keys exist | Host H3 | [U-3] what CodeMirror does without `ui-mode` |
| D7 | Folding (calls with `fn(name)` placeholder, lists, `# region`) | `syntax-provider.folding` (no placeholder text in API) | MVP | |
| D8 | Structure view | `syntax-provider.outline` | MVP | |
| D9 | Builtins completion / quick doc / signature help (17 Bazel versions + rules_go + rules_kotlin) | `gd-builtins` + `completion`/`hover`/`signature-help` | MVP | |
| D10 | Label resolution / Go to definition (labels, `load()`, locals, struct fields) | `definition` kind + plugin-owned BUILD index | MVP | |
| D11 | Completion: labels, package files for `srcs/hdrs/src`, `load()` paths & symbols, visibility, named args of user `def` | `completion` kind | MVP | |
| D12 | BCR completion in `bazel_dep` | `net:bcr.bazel.build` | Later | |
| D13 | Annotators + 22 inspections | `diagnostics` kind | MVP core set (§4.7.4); rest Later | |
| D14 | Quick fixes (glob `allow_empty`, bazelrc delete/rename flag, projectview merge/replace) | `code-actions` kind | MVP | |
| D15 | Find Usages | document indexer for `bzl/bazel/bzlmod/star/sky` files, `BUILD`/`WORKSPACE`/`.bazelrc` by name (API 1.24, 0.2.0) | done (0.2.0) | host graph ≤ 20 000 files / 200 000 associations per plugin and project; 0.2.1 keeps a budget (plugin/src/navindex.rs: 18 000 files, 160 000 anchors, synced scope and `.bzl` first, ≤ 2 048 anchors per file) and checks every anchor against the host rules (DESIGN-v4-lsp.md §2.9, UPSTREAM S1) |
| D16 | Rename (targets, locals, load symbols, file moves) | `rename` kind (1.21) + plugin-owned index | MVP (targets/locals) | interplay with indexer rename [U-4]; file-move rebinding Later |
| D17 | buildifier formatting | `formatting` kind + `process:buildifier` (stdin) | MVP | user must select the plugin formatter once |
| D18 | buildifier lint | `diagnostics.publish` on save | Later | |
| D19 | Shell injection into `genrule(cmd=…)` | `injections` kind → `shellscript` | MVP | |
| D20 | Extend selection | `selection-ranges` kind | MVP | |
| D21 | Document links (labels → files) | `document-links` kind | MVP | |
| D22 | Java class names in `main_class` etc. | `Project::symbols` | Later | |
| D23 | Go import → BUILD target navigation | — | Later | |
| D24 | `.bazelrc` language (lexer, completion, flag annotations, quick fixes, imports) | `languages/bazelrc.toml` + providers | MVP | flags DB generated from `KnownFlags.kt` |
| D25 | `.bazelversion` language + "new version" inspection | language + diagnostics | MVP syntax; inspection Later (`net`) | |
| D26 | `.bazelproject` language (all sections, imports, checks, completion, docs, quick fixes, suppressions) | `languages/bazelproject.toml` + providers | MVP | |
| D27 | BazelQuery language | — | Later | |
| D28 | Starlark type-syntax inspections | sema | Later | |

### 1.4 Host changes to propose upstream (OpenIDEA)

Filed upstream on 2026-12-06 as l0ng-ai/openidea#8400–#8416 (H1–H17 in order); index in [`UPSTREAM.md`](UPSTREAM.md).

| Id | Change | Unblocks |
|---|---|---|
| H1 | **Project-model provider extension point**: a plugin publishes modules (source/test/resource roots, excluded dirs, libraries with source jars, module deps, JDK/language level, Python paths, Go packages) consumed by root detection, jdtls/kotlin-lsp/pyright/gopls config hooks, run classpath, debugger `sourcePaths` and External Libraries. Alternatively a capability-gated writable `ProjectStructureSettings` with live reload. | A20–A27, C11 |
| H2 | `[[contributes.documentIndexers]]` matching by `filenames` / language id (not only `Path::extension()`). | D15 (BUILD, WORKSPACE, dotfiles) |
| H3 | Language TOML keys for brackets / auto-close pairs / indent rules, **or** allow `ui-mode` and syntax-provider highlights together. | D6 |
| H4 | `run.start(debug=true)` runs the config type's `prepareCommand` in debug mode and honours `javaDebug`; plus a `debugger: attach-port{kind, host, port}` variant and/or `attach-child` that may match the root pid. | B12 (gutter debug), B13 |
| H5 | `run.refresh-configurations()` so a plugin can make the IDE re-list its dynamic configurations. | B2 staleness |
| H6 | Long-running plugin-owned processes that survive idle reclaim, and tasks that can span calls (progress across timer ticks). | B11, A10 robustness |
| H7 | Runtime-scoped read grants, e.g. `fs.read:setting:<key>` or a user-approved grant for a path the plugin discovered (`bazel info output_base`). | A10 without broad `/private/var/tmp` grant, B4 test.xml, B9, B15 |
| H8 | Plugin-provided executables (downloaded into plugin-dir, hash-pinned on approval). | A4 |
| H9 | A `references` provider kind for plugin languages (Find Usages). | D15 |
| H10 | Editor notification banners API. | A29, C12 |
| H11 | Ranged/offset reads (`fs.read-range`) to tail files > 16 MiB. | BEP of very large builds |
| H12 | Run-gutter producer hook so native ▶ on Java/Kotlin/Python/Go tests can route to plugin configurations (and be suppressed). | B5 duplicates |
| H13 | Coverage/profiler API (publish coverage data into the IDE's coverage view). | B15, B21 |
| H14 | Plugin-implemented or plugin-contributed debug adapters for plugin languages (Starlark debug protocol bridge). | B16 |
| H15 | `hidden = true` for `[[contributes.commands]]` (kept out of Search Everywhere/keymap editor but still executable). A `when` cannot be used: it is *enablement* (`src/platform/actions.ts:37-41, 268`) and console links/gutters run through `executeAction`. | helper commands `gutter`, `open-label`, `run.prepare`, `status-menu` |
| H16 | Test-results routing (`test-results.parse`, `select_tests`) for configurations of a plugin's `runConfigTypes` (today only detected/exported ids are routed: `OI/crates/ide-host/src/plugins/api.rs:4429-4446`). | B4/B6 for saved configs (B20) |
| H17 | Plugin timers and processes owned by a **project** (not by the window of the call that created them), or a window-independent background lane. Today closing a window kills the processes it spawned and drops its timers (`api.rs:1085-1105`, `mod.rs:2140-2150`). | A10/B8 robustness with several projects (worked around by per-root timers, §3.4) |

---

## 2. Repository layout

### 2.1 Tree

```
<repo>/
├── Cargo.toml                  # workspace (§2.2)
├── Cargo.lock                  # committed; CI uses --locked
├── rust-toolchain.toml         # existing: 1.100.0 + wasm32-wasip2
├── LICENSE                     # Apache-2.0 (project license)
├── NOTICE                      # attributions (§7)
├── README.md
├── docs/DESIGN.md, docs/research/*.md
├── scripts/
│   ├── env.sh                  # existing: PATH to the pinned toolchain
│   ├── check.sh                # fmt + clippy (native & wasm) + tests (§6.1)
│   ├── build-plugin.sh         # wasm build → plugin/dist/plugin.wasm (+ size report)
│   ├── e2e.sh                  # gd-cli against fixtures with real bazel (§6.5)
│   ├── record-fixtures.sh      # stage-1 recorder (bash only) into fixtures/recorded/ (§6.7)
│   ├── aspect-smoke.sh         # live aspect check on ws-minimal with Bazel 8.2.0 (WP0.5, WP8a)
│   └── perf.sh                 # release-mode timing tests (`#[ignore]`d `perf_*` tests, §6.1)
├── vendor/openidea-plugin/     # existing vendored SDK (own [workspace]; excluded from ours)
├── third_party/
│   ├── intellij-aspect/        # IA @7a2dc9bd: common/ intellij/ modules/ config/config.tpl, LICENSE, PATCHES.md
│   └── hirschgarten/           # LICENSE (WP0) + one dir per area, each with its own owner:
│       └── <area>/             #   area ∈ {starlark-syntax (WP1), starlark-sema (WP4), builtins (WP3), projectview, bazelrc (WP5)}
│                               #   each: PROVENANCE.md, testdata/** (copied pluginTests inputs), docs/** (bundles, READMEs);
│                               #   StarlarkBundle.properties lives in starlark-syntax/docs/ (WP4 reads it from there)
├── crates/                     # pure logic, no SDK, native + wasm32-wasip2
│   ├── gd-core/                # shared primitives
│   ├── gd-starlark-syntax/     # lexer, indent lexer, parser, AST, highlights, outline, folding, selection
│   ├── gd-label/               # labels, repo mapping, package/label resolution, globs, target patterns
│   ├── gd-builtins/            # builtin rule/function data + completion/hover/signature engine (data/)
│   ├── gd-starlark-sema/       # scopes, resolution, inspections, fixes, rename, index edges, injections
│   ├── gd-projectview/         # .bazelproject parse/model/imports/checks/completion/docs
│   ├── gd-bazelrc/             # .bazelrc + .bazelversion languages, flag database (data/)
│   ├── gd-bazel-cli/           # argv builders, info/semantics/version, query/mod output parsers, exit codes
│   ├── gd-bep/                 # BEP JSON reader/model, diagnostics extraction, progress, JUnit XML, LCOV, console
│   ├── gd-index/               # TargetIndex/TargetSummary/Lang (compact target index used by 5 packages)
│   ├── gd-sync/                # aspect materialization, rule sets, target info, graph, model mapping, snapshot
│   ├── gd-model-writers/       # .project/.classpath, pyrightconfig.json, settings.toml patch, .gitignore, compile_commands
│   ├── gd-runtest/             # source→target→filter, config ids/argv, test-output→test-tree, rerun, script_path parser
│   └── gd-engine/              # host-agnostic job orchestration over a HostIo trait; caches; persistence
├── plugin/                     # THE plugin package directory; also the cdylib crate "gleisdreieck"
│   ├── Cargo.toml  src/        # glue only (§3)
│   ├── plugin.toml             # §3.8
│   ├── languages/{starlark,bazelrc,bazelproject,bazelversion}.toml
│   ├── settings.schema.json    # §3.9
│   ├── icons/*.svg  web/run-config.html  skills/bazel/SKILL.md  mcp/*.schema.json  templates/*
│   ├── LICENSE  NOTICE         # copies, shipped in the package
│   └── dist/plugin.wasm        # build output (gitignored by existing **/dist/)
├── tools/
│   ├── gd-cli/                 # native binary: StdHostIo + gd-engine, drives real bazel (e2e, recording)
│   ├── xtask/                  # native binary; main.rs dispatcher (WP0) + src/{gen_builtins.rs (WP3), gen_flags.rs,
│   │                           #   gen_pv_docs.rs (WP5), check_third_party.rs (WP0)} — each owner edits only its file
│   └── manifest-check/         # OPTIONAL, excluded from workspace; path-depends on _ref/openidea/crates/ide-extension
└── fixtures/
    ├── ws-minimal/             # offline Bazel workspace (genrule, filegroup, custom test rule, macros, aliases)
    ├── ws-multilang/           # Java/Kotlin/Python/Go/C++ (derived from HG integrationTests/testProjects/simpleMultiLanguageTest)
    ├── editor/<lang>/          # samples + goldens, owned by the language's WP: starlark (WP1), starlark-sema (WP4),
    │                           #   bazelrc / projectview / bazelversion (WP5)
    └── recorded/bazel-<ver>/<ws>/   # captured real outputs, normative layout in §6.7 (WP12a)
```

### 2.2 Workspace manifest (normative)

```toml
# <repo>/Cargo.toml
[workspace]
resolver = "3"
members = ["crates/*", "plugin", "tools/gd-cli", "tools/xtask"]
exclude = ["vendor", "tools/manifest-check", "_ref"]   # vendor has its own [workspace]

[workspace.lints.clippy]                  # every crate linked into the wasm: `[lints] workspace = true`
unwrap_used = "deny"
expect_used = "deny"
panic = "deny"
todo = "deny"                             # WP0 stubs carry a crate-level allow (§5.1) that the owner removes
indexing_slicing = "deny"
string_slice = "deny"

[workspace.package]
edition = "2024"
version = "0.1.0"
license = "Apache-2.0"
rust-version = "1.100"
publish = false

[workspace.dependencies]
openidea-plugin = { path = "vendor/openidea-plugin" }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
regex-lite = "0.1"          # small, wasm-friendly; use instead of `regex` in logic crates
quick-xml = "0.41"          # JUnit XML (gd-bep)
toml_edit = "0.25"          # settings.toml patching (gd-model-writers)
toml = "0.9"                # manifest lint tests only (plugin dev-dependency)
gd-core = { path = "crates/gd-core" }
# ... one entry per crate in crates/

[profile.release]
opt-level = "s"
lto = true
strip = true
codegen-units = 1
panic = "abort"
```
`clippy.toml` at the root sets `allow-unwrap-in-tests`, `allow-expect-in-tests`, `allow-panic-in-tests` and
`allow-indexing-slicing-in-tests = true`. `tools/gd-cli` and `tools/xtask` do not inherit the clippy lints and start with
`#[cfg(target_family = "wasm")] compile_error!("native only");` so a mistaken wasm build fails loudly.
Rationale (D12): any panic anywhere in the instance aborts it, the rebuild kills all running Bazel children and counts
toward the 3-failure limit — the panic rules apply to **every** logic crate, not only parsers.
Verified on this machine (2026-12-06): a workspace with `exclude = ["vendor"]` and a path dependency on
`vendor/openidea-plugin` resolves offline and `cargo check --target wasm32-wasip2` succeeds. All listed crates are in the
local registry cache. **Dependency policy for logic crates**: only `serde`, `serde_json`, `regex-lite`, `quick-xml`,
`toml_edit` (and workspace crates). No threads, no `std::process`, no `std::fs` in logic crates (use the traits below);
`std::time::Instant` is allowed only in `gd-engine` behind `HostIo::now_ms` (never call the clock directly).
`regex-lite` has no look-around or back-references: HG regexes that use them (e.g. the `starlark-semantics`
`findBoolean` look-behind) are re-implemented by hand.

### 2.3 Crate dependency graph

```
gd-core ◄── everything
gd-starlark-syntax ─► core
gd-label ─► core
gd-builtins ─► core
gd-starlark-sema ─► core, starlark-syntax, label, builtins
gd-bazelrc ─► core
gd-projectview ─► core, label, bazelrc (flag db)
gd-bazel-cli ─► core, label
gd-bep ─► core
gd-index ─► core, label, bazel-cli (query_out types)
gd-sync ─► core, starlark-syntax (MODULE.bazel), label, bazel-cli, projectview, bep, index
gd-model-writers ─► core, sync (model types)
gd-runtest ─► core, label, index, bep (junit/console/BEP test results), bazel-cli (argv, Common)
gd-engine ─► core, label, projectview, bazel-cli, bep, index, sync, model-writers, runtest
plugin "gleisdreieck" ─► all crates + openidea-plugin
tools/gd-cli ─► gd-engine (+ all it re-exports)
tools/xtask ─► serde_json, gd-builtins (types), gd-bazelrc (types)
```
WP0 (§5.1) creates every crate with the public signatures below as `todo!()` stubs so all packages compile against
each other from day one; the hub crates then get early **v0** implementations (§5.4) so dependants test against real
code within the first week.

### 2.4 Crate specifications

Signatures use `Result<T, E>` with crate-local error enums deriving `Debug + Clone + PartialEq` and implementing
`std::fmt::Display`. All public data types derive `Debug, Clone, PartialEq` and, where they cross persistence or
fixtures, `serde::{Serialize, Deserialize}` (marked "serde").

#### 2.4.1 `gd-core` — shared primitives (WP0)

```rust
pub struct TextRange { pub start: u32, pub end: u32 }               // UTF-8 byte offsets, serde
impl TextRange { pub fn new(s: u32, e: u32) -> Self; pub fn len(&self) -> u32; pub fn contains(&self, off: u32) -> bool;
                 pub fn contains_inclusive(&self, off: u32) -> bool; pub fn cover(self, o: TextRange) -> Self; }
pub struct Pos16 { pub line: u32, pub character: u32 }              // 0-based line, UTF-16 column
pub struct LineIndex { /* line start offsets */ }
impl LineIndex {
    pub fn new(text: &str) -> Self;
    pub fn line_of(&self, offset: u32) -> u32;
    pub fn line_start(&self, line: u32) -> Option<u32>;
    pub fn to_pos16(&self, text: &str, offset: u32) -> Pos16;       // clamps to char boundary
    pub fn from_pos16(&self, text: &str, pos: Pos16) -> Option<u32>;
    pub fn line_count(&self) -> u32;
}
pub enum Severity { Error, Warning, Info, Hint }                    // serde
pub struct Edit { pub range: TextRange, pub text: String }
pub struct Fix { pub title: String, pub edits: Vec<Edit>, pub preferred: bool }
pub struct Diag { pub range: TextRange, pub severity: Severity, pub code: String, pub message: String,
                  pub unnecessary: bool, pub deprecated: bool, pub fixes: Vec<Fix> }
pub struct BazelVersion { pub major: u32, pub minor: u32, pub patch: u32, pub pre: Option<String> } // serde, Ord
impl BazelVersion { pub fn parse(s: &str) -> Option<Self>;          // "8.2.0", "release 8.2.0", "9.0.0rc2", "8.2.0-pre.2025"
                    pub fn at_least(&self, major: u32, minor: u32, patch: u32) -> bool; }
pub enum CompletionKind { Function, Keyword, Variable, Field, Module, File, Folder, Value, Property, Snippet, Text }
pub struct CompletionCandidate { pub label: String, pub insert: String, pub snippet: bool, pub kind: CompletionKind,
    pub detail: Option<String>, pub doc_markdown: Option<String>, pub sort: Option<String>,
    pub replace: Option<TextRange>, pub filter: Option<String> }
pub struct HoverContent { pub markdown: String, pub range: Option<TextRange> }
pub struct SignatureInfo { pub label: String, pub doc_markdown: Option<String>,
    pub params: Vec<(String /*label*/, Option<String> /*doc*/)>, pub active_param: Option<u32> }

/// Read-only file-system view used by logic crates. Paths are absolute, '/'-separated.
/// `None` = **unknown** (the plugin's budget-limited cache could not answer). Callers must never turn an unknown into
/// a negative claim: `gd_label::Resolver` returns `Resolved::Unknown` and sema suppresses diagnostics on it.
pub trait Vfs {
    fn read(&self, path: &str) -> Option<String>;                    // None = absent or unknown
    fn is_file(&self, path: &str) -> Option<bool>;
    fn is_dir(&self, path: &str) -> Option<bool>;
    fn list_dir(&self, path: &str) -> Option<Vec<DirEntry>>;          // sorted by name; None = absent or unknown
}
pub struct DirEntry { pub name: String, pub is_dir: bool }
pub struct MemVfs { /* BTreeMap<String, String> + implicit dirs */ }  // test helper, implements Vfs
impl MemVfs { pub fn new() -> Self; pub fn with(self, path: &str, text: &str) -> Self; pub fn add(&mut self, path: &str, text: &str); }
pub mod paths {
    pub fn normalize(p: &str) -> String;                              // resolves "." and "..", keeps leading '/'
    pub fn join(base: &str, rel: &str) -> String;
    pub fn parent(p: &str) -> Option<&str>;
    pub fn file_name(p: &str) -> &str;
    pub fn strip_root<'a>(root: &str, p: &'a str) -> Option<&'a str>; // relative part if p is under root
    pub fn is_within(root: &str, p: &str) -> bool;
}
pub fn fnv1a64(bytes: &[u8]) -> u64;
pub fn hex16(v: u64) -> String;                                       // 16 lowercase hex digits
pub fn strip_ansi(s: &str) -> std::borrow::Cow<'_, str>;
pub fn split_shell_words(s: &str) -> Result<Vec<String>, String>;    // '…', "…", backslash escapes (run-config flags)
pub mod testutil {                                                    // shared by all packages' tests (no `rand` dep)
    pub struct Lcg(u64); impl Lcg { pub fn new(seed: u64) -> Self; pub fn next_u32(&mut self) -> u32; }
    pub fn mutate(text: &str, seed: u64, n: usize) -> Vec<String>;   // byte deletions/insertions/truncations, UTF-8 safe
}
pub mod golden {
    /// Compares `actual` with the file at `path` (crate-relative); with `UPDATE_GOLDEN=1` rewrites it instead.
    pub fn assert_golden(path: &str, actual: &str);
}
```
Fixtures: unit tests only (UTF-16 surrogate pairs, CRLF, empty text, ANSI sequences, shell quoting).
`testutil`/`golden` are compiled always (tiny) so integration tests of other crates can use them.

#### 2.4.2 `gd-starlark-syntax` (WP1)

Port of `HG/intellij.bazel.languages/src/org/jetbrains/bazel/languages/starlark/{lexer,parser,psi}` semantics
(hirschgarten-languages.md §3–§6, §17). Hand-written; no parser generator.

```rust
pub enum FileKind { Build, Module, Workspace, Repo, Vendor, Extension /* .bzl, .star, WORKSPACE.bzlmod, *.bzl.template */ }
pub fn file_kind(file_name: &str) -> FileKind;          // exact map of HG BazelFileType (§2.2 of the note); `*.MODULE.bazel`
                                                        // (Bazel ≥ 7.2 `include()` segments) → Module

pub mod lexer {
    pub enum TokenKind { Ident, Int, Float, String, Bytes, Comment, Keyword(Kw), ReservedKeyword(Kw), Op(Op),
        LParen, RParen, LBracket, RBracket, LBrace, RBrace, Comma, Colon, Semicolon, Dot, Arrow, Ellipsis,
        LineContinuation, Newline, Whitespace, BadChar,
        // synthetic (logical stream only):
        Indent, Dedent, InconsistentDedent, StatementBreak, Eof }
    pub enum Kw { And, Break, Continue, Def, Elif, Else, For, If, In, Lambda, Load, Not, Or, Pass, Return,
                  None, True, False, /* reserved: */ As, Assert, Async, Await, Class, Del, Except, Finally, From,
                  Global, Import, Is, Nonlocal, Raise, Try, While, With, Yield }
    pub struct Token { pub kind: TokenKind, pub range: gd_core::TextRange }
    pub struct StringInfo { pub raw: bool, pub bytes: bool, pub triple: bool, pub quote: char, pub terminated: bool,
                            pub content: gd_core::TextRange }
    pub fn lex(text: &str) -> Vec<Token>;                   // physical tokens, lossless (ranges tile the text)
    pub fn logical(text: &str, tokens: &[Token]) -> Vec<Token>; // + Indent/Dedent/StatementBreak, bracket recovery (HG StarlarkIndentingLexer)
    pub fn string_info(text: &str, tok: &Token) -> Option<StringInfo>;
    pub fn unescape(text: &str, info: &StringInfo) -> String;
}
pub mod ast {
    // Owned tree; every node carries `range: TextRange`. Names below are normative; fields may be added.
    pub struct File { pub stmts: Vec<Stmt>, pub range: TextRange }
    pub enum Stmt { Expr(ExprStmt), Assign(AssignStmt), AugAssign(AugAssignStmt), TypeDecl(TypeDeclStmt),
        Load(LoadStmt), Def(DefStmt), If(IfStmt), For(ForStmt), Return(ReturnStmt), Pass(TextRange),
        Break(TextRange), Continue(TextRange), TypeAlias(TypeAliasStmt), Error(ErrorNode) }
    pub enum Expr { Ident(Ident), Int(Literal), Float(Literal), Str(StrLit), Bytes(StrLit), Bool(Literal), None_(TextRange),
        List(ListExpr), Tuple(TupleExpr), Dict(DictExpr), Paren(Box<Expr>, TextRange), ListComp(Comp), DictComp(Comp),
        Generator(Comp), Call(CallExpr), Dot(DotExpr), Index(IndexExpr), Slice(SliceExpr), Unary(UnaryExpr),
        Binary(BinaryExpr), Cond(CondExpr), Lambda(LambdaExpr), Star(StarExpr), Ellipsis(TextRange), Error(ErrorNode) }
    pub struct Ident { pub name: String, pub range: TextRange }
    pub struct StrLit { pub value: String /*unescaped*/, pub raw: bool, pub triple: bool, pub terminated: bool,
                        pub range: TextRange, pub content_range: TextRange }
    pub struct CallExpr { pub callee: Box<Expr>, pub args: Vec<Arg>, pub lparen: TextRange, pub rparen: Option<TextRange>, pub range: TextRange }
    pub enum Arg { Positional(Expr), Named { name: Ident, value: Expr, range: TextRange }, Star(Expr, TextRange), StarStar(Expr, TextRange) }
    pub struct LoadStmt { pub module: Option<StrLit>, pub symbols: Vec<LoadSymbol>, pub range: TextRange }
    pub struct LoadSymbol { pub local: Option<Ident> /* alias = "..." */, pub name: StrLit }
    pub struct DefStmt { pub name: Ident, pub type_params: Vec<Ident>, pub params: Vec<Param>, pub ret: Option<Expr>,
                         pub body: Vec<Stmt>, pub colon: Option<TextRange>, pub range: TextRange }
    pub enum ParamKind { Mandatory, Optional, Varargs, KwOnlyMarker, Kwargs }
    pub struct Param { pub kind: ParamKind, pub name: Option<Ident>, pub ty: Option<Expr>, pub default: Option<Expr>, pub range: TextRange }
    pub struct ExprStmt { pub expr: Expr, pub range: TextRange }
    pub struct AssignStmt { pub targets: Vec<Expr>, pub ty: Option<Expr>, pub value: Option<Expr>, pub range: TextRange }
    pub struct AugAssignStmt { pub target: Expr, pub op: TextRange, pub value: Option<Expr>, pub range: TextRange }
    pub struct TypeDeclStmt { pub name: Ident, pub ty: Expr, pub range: TextRange }
    pub struct TypeAliasStmt { pub name: Ident, pub params: Vec<Ident>, pub value: Option<Expr>, pub range: TextRange }
    pub struct IfStmt { pub cond: Option<Expr>, pub then: Vec<Stmt>, pub elifs: Vec<(Option<Expr>, Vec<Stmt>)>,
                        pub else_: Option<Vec<Stmt>>, pub range: TextRange }
    pub struct ForStmt { pub target: Option<Expr>, pub iter: Option<Expr>, pub body: Vec<Stmt>, pub range: TextRange }
    pub struct ReturnStmt { pub value: Option<Expr>, pub range: TextRange }
    pub struct ErrorNode { pub message: String, pub range: TextRange }
    // Expression structs (Literal, ListExpr, TupleExpr, DictExpr, Comp, DotExpr, IndexExpr, SliceExpr, UnaryExpr,
    // BinaryExpr, CondExpr, LambdaExpr, StarExpr) carry their children as `Option<Box<Expr>>` where the parser may have
    // recovered, plus `range`; WP0 writes them in iface-v1 and WP1 may only add fields.
    // WP1 additions (docs/IFACE-CHANGES.md WP1-1/2): `BinOp::Pow` (`**`, reported by the unsupported-syntax inspection),
    // `DictEntry::double_star: bool` (`{**d}`: operand in `key`, `value: None`), `AugAssignStmt::ty: Option<Expr>`.
    // `AssignStmt::targets` holds exactly one entry (the whole left side; no chained assignment in Starlark).
    pub trait Visitor { fn visit_stmt(&mut self, s: &Stmt) {} fn visit_expr(&mut self, e: &Expr) {} }
    pub fn walk_file(f: &File, v: &mut dyn Visitor);
}
pub struct SyntaxError { pub range: TextRange, pub message: String }   // messages from HG StarlarkBundle parser.*
pub struct Parse { pub file: ast::File, pub tokens: Vec<lexer::Token>, pub errors: Vec<SyntaxError> }
pub fn parse(text: &str) -> Parse;                                       // never panics, total on any input

pub mod query {                                                          // helpers used by sema/runtest/plugin
    pub struct RuleCall<'a> { pub call: &'a ast::CallExpr, pub callee_name: &'a str, pub name: Option<&'a ast::StrLit> }
    pub fn top_level_calls(f: &ast::File) -> Vec<RuleCall<'_>>;           // expression statements at file top level
    pub fn named_arg<'a>(c: &'a ast::CallExpr, name: &str) -> Option<&'a ast::Expr>;
    pub fn string_list(e: &ast::Expr) -> Vec<&ast::StrLit>;              // list/tuple of string literals (+ concatenations)
    pub enum NodeRef<'a> { Stmt(&'a ast::Stmt), Expr(&'a ast::Expr), Arg(&'a ast::Arg), Param(&'a ast::Param) }
    pub fn path_at(f: &ast::File, offset: u32) -> Vec<NodeRef<'_>>;      // innermost last
    pub struct BuildTarget { pub kind: String, pub name: String, pub name_range: TextRange, pub callee_range: TextRange,
                             pub call_range: TextRange, pub tags: Vec<String>, pub line: u32 }
    pub fn build_targets(p: &Parse, text: &str) -> Vec<BuildTarget>;     // BUILD-file rule targets (call with name="lit")
}
pub mod highlight {
    pub enum HlKind { Keyword, String, StringSpecial, Escape, Number, Constant, Comment, DocComment, Function,
                      FunctionCall, Builtin, Variable, Property, Attribute, Operator, Punctuation }
    impl HlKind { pub fn as_sdk_str(self) -> &'static str; }             // exact syntax-provider kind strings
    pub struct HlToken { pub range: TextRange, pub kind: HlKind }
    pub fn highlights(text: &str) -> Vec<HlToken>;                       // lexical only; sorted, non-overlapping
}
pub mod outline {
    pub struct OutlineItem { pub name: String, pub detail: Option<String>, pub kind: &'static str /* SDK symbol kind */,
                             pub range: TextRange, pub name_range: TextRange, pub parent: Option<usize> }
    pub fn outline(p: &Parse, kind: FileKind, text: &str) -> Vec<OutlineItem>; // HG StructureView: defs, type aliases, top-level assigned names, rule targets (detail = rule kind)
}
pub mod folding {
    pub enum FoldKind { Region, Comment, Imports }
    pub struct Fold { pub start_line: u32, pub end_line: u32, pub kind: FoldKind }
    pub fn folds(p: &Parse, text: &str, li: &gd_core::LineIndex) -> Vec<Fold>; // calls, lists, dicts, defs, `# region`, comment runs, load blocks (Imports)
}
pub fn selection_ranges(p: &Parse, text: &str, offset: u32) -> Vec<TextRange>;  // innermost → outermost; string content step
```
Dependencies: `gd-core`. Fixtures: `third_party/hirschgarten/starlark-syntax/testdata/{parser,folding}/**` (copied inputs),
`fixtures/editor/starlark/*.{bzl,BUILD}` + goldens (`*.highlights.txt`, `*.outline.txt`, `*.folds.txt`,
`*.ast.txt`) compared with `UPDATE_GOLDEN=1` support. Performance test (`perf_*`, §6.1): 5 000-line BUILD parses in
< 20 ms native release. Wasm runs 3–5× slower and the hard limit is 500 ms, so every editor path budgets ≤ 10 ms native.

#### 2.4.3 `gd-label` (WP2)

Port of `HG/intellij.bazel.commons/.../label/Label.kt`, `LabelValidator.kt`, `RepoMapping.kt`, `BazelRepoMappingUtils.kt`,
`C/languages/starlark/references/LabelResolveUtils.kt`, `globbing/StarlarkGlob.kt` (hirschgarten-languages.md §8, §9.3).

```rust
pub enum Repo { Main, Apparent(String), Canonical(String) }                       // serde
pub enum PackageSpec { Exact(Vec<String>), Recursive(Vec<String>) }               // "//a/b" vs "//a/b/..."
pub enum TargetSpec { Single(String), AllRules /* :all, :... */, AllTargets /* :*, :all-targets */, Implicit }
pub struct Label { pub repo: Option<Repo> /* None = relative label */, pub package: PackageSpec, pub target: TargetSpec }
pub enum LabelError { Empty, SpaceInTarget, WildcardWithTarget, Invalid(String) }
pub fn parse(s: &str) -> Result<Label, LabelError>;                               // exact HG LabelParser.parseImpl algorithm
impl Label {
    pub fn is_relative(&self) -> bool;
    pub fn target_name(&self) -> Option<&str>;                                    // Implicit → last package segment
    pub fn package_path(&self) -> String;                                         // "a/b"
    pub fn to_canonical_string(&self, mapping: &RepoMapping, from_repo: &str) -> Option<String>; // "@@repo//a:b"
    pub fn display_short(&self, mapping: &RepoMapping) -> String;                 // HG toShortString
}
pub fn validate_target_name(name: &str) -> bool;                                  // HG LabelValidator regex
pub enum RepoMode { Bzlmod, Workspace, Unknown }                                  // serde
pub struct RepoMapping {                                                          // serde
    pub mode: RepoMode,
    pub apparent_to_canonical: std::collections::BTreeMap<String, String>,       // root module view; "" -> ""
    pub canonical_to_path: std::collections::BTreeMap<String, String>,           // "" -> workspace root; others abs
    pub local_repos: std::collections::BTreeSet<String>,                         // canonical names with source paths
}
impl RepoMapping {
    pub fn main_only(workspace_root: &str) -> Self;
    pub fn canonical_of(&self, apparent: &str) -> Option<&str>;
    pub fn apparent_of(&self, canonical: &str) -> Option<&str>;
    pub fn repo_path(&self, canonical: &str, output_base: Option<&str>) -> Option<String>; // fallback output_base/external/<c>
    pub fn repo_of_path(&self, abs: &str) -> Option<&str>;                        // canonical name whose path contains abs
}
pub const WORKSPACE_FILES: [&str; 4] = ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod"];
pub const BUILD_FILES: [&str; 2] = ["BUILD.bazel", "BUILD"];                      // BUILD.bazel wins
pub struct PackageInfo { pub repo_root: String, pub package: String /* "" = root pkg */, pub build_file: String }
pub fn find_repo_root(vfs: &dyn Vfs, path: &str) -> Option<String>;              // WORKSPACE_FILES + REPO.bazel marker
pub fn find_package(vfs: &dyn Vfs, path: &str) -> Option<PackageInfo>;           // nearest ancestor dir with BUILD file
pub fn build_file_in(vfs: &dyn Vfs, dir: &str) -> Option<String>;
pub struct Resolver<'a> { pub vfs: &'a dyn Vfs, pub mapping: &'a RepoMapping, pub output_base: Option<&'a str> }
pub enum Resolved { Target { build_file: String, name: String }, File(String), Package { build_file: String },
                    Unresolved(String), Unknown /* a Vfs answer was None: never report as unresolved */ }
impl<'a> Resolver<'a> {
    /// HG resolveLabel: `only_files` = inside load(). For targets returns the BUILD file + name; the caller
    /// (sema) locates the `name = "…"` literal by parsing that BUILD file.
    pub fn resolve(&self, label_text: &str, containing_file: &str, only_files: bool) -> Resolved;
    pub fn label_for_file(&self, abs: &str) -> Option<String>;                    // "@@c//pkg:rel/path" (short form via display_short)
    pub fn label_for_target(&self, build_file: &str, name: &str) -> Option<String>;
}
pub mod glob {
    pub struct GlobSpec { pub include: Vec<String>, pub exclude: Vec<String>, pub exclude_directories: bool,
                          pub allow_empty: Option<bool> }
    pub fn matches(pattern: &str, rel_path: &str) -> bool;                       // *, ?, ** segment; no [..]
    pub fn expand(vfs: &dyn Vfs, package_dir: &str, spec: &GlobSpec) -> Vec<String>; // stops at sub-packages
    pub fn default_allow_empty(version: Option<&gd_core::BazelVersion>, disallow_empty_glob: Option<bool>) -> bool;
        // explicit `--incompatible_disallow_empty_glob` (StarlarkSemantics) wins; else major < 8
}
pub mod patterns {
    pub struct TargetPattern { pub exclude: bool, pub text: String }             // "-//x/..." → exclude
    pub fn parse_pattern(s: &str) -> Result<TargetPattern, LabelError>;
    pub fn to_pattern_file(p: &[TargetPattern]) -> String;                        // one per line, "-" prefix for excludes
    /// `"<i1>" + "<i2>" - "<x1>"`: every pattern double-quoted (`"` and `\` escaped), all includes first, then all
    /// excludes (Bazel ≥ 8 canonical names such as `@@rules_java+//...` contain the union operator `+`).
    /// Err if there is no include.
    pub fn query_expression(p: &[TargetPattern]) -> Result<String, LabelError>;
    /// Project-view path → pattern for a project root below the workspace root: `prefix` = "" or "sub/";
    /// "." → `//<prefix>...`, "d" → `//<prefix>d/...`. Explicit labels are not prefixed.
    pub fn directory_pattern(prefix: &str, project_rel_dir: &str) -> String;
}
```
Dependencies: `gd-core`. Fixtures: table-driven tests mirroring `HG/pluginTests/test/.../ResolveFileTargetToVirtualFileTest.kt`
(11 cases), label parse cases from hirschgarten-languages.md §8.1 consequences, `MemVfs` workspaces with external repo dirs,
glob cases ported from `StarlarkGlob` behaviour, query-expression goldens with `@@rules_java+//...`, `//a:b+c` and an
exclusion listed first, and an "unknown" `Vfs` (→ `Resolved::Unknown`).

#### 2.4.4 `gd-builtins` (WP3)

Data: hirschgarten `bazelSignatures/builtins/builtins@{17 versions}.json`, `rules_go@v0.61.1.json`,
`rules_kotlin@v2.4.0.json` (schema: hirschgarten-languages.md §7.2). `tools/xtask gen-builtins` merges them into
`crates/gd-builtins/data/builtins.json` (deduplicated: each distinct function definition stored once with the list of
Bazel versions that contain it) and copies the stardoc files to `data/stardoc/`. Embedded with `include_str!`.

```rust
pub enum Env { Bzl, Build, Module, Repo, Vendor }
pub struct EnvSet(u8);                                     // bit set; impl contains(Env)
pub fn env_for_file_name(file_name: &str) -> Env;           // HG Environment.from: BUILD*→Build, MODULE.bazel/*.MODULE.bazel/
                                                           // WORKSPACE*→Module, REPO.bazel→Repo, VENDOR.bazel→Vendor, else Bzl
                                                           // (no syntax-crate dep; WP4 owns a consistency test against
                                                           // gd_starlark_syntax::file_kind over all HG file names)
pub enum Origin { Bazel, RulesGo, RulesKotlin, Synthetic }
pub enum ParamKind { Normal, VarArgs, KwArgs }
pub struct Param { pub name: String, pub doc_html: Option<String>, pub default: Option<String>, pub named: bool,
                   pub positional: bool, pub required: bool, pub aliases: Vec<String>, pub kind: ParamKind }
pub struct Function { pub name: String, pub doc_html: Option<String>, pub env: EnvSet, pub params: Vec<Param>,
                      pub return_type: Option<String>, pub origin: Origin }
impl Function { pub fn is_statement_like(&self) -> bool;    // no return type / NoneType
                pub fn signature_line(&self) -> String; }   // "cc_library(name, srcs=[], ...)"
pub struct Builtins { /* name → Vec<Function> for the selected version */ }
pub const AVAILABLE_VERSIONS: &[&str];                      // the 17 shipped versions, ascending
pub fn select_version(project: Option<&gd_core::BazelVersion>) -> &'static str; // greatest ≤ project; earliest if older; latest if None
pub fn builtins(version: &str) -> &'static Builtins;        // lazily built, cached per version (OnceLock map)
impl Builtins {
    pub fn get(&self, name: &str, env: Env) -> Option<&Function>;
    pub fn get_any(&self, name: &str) -> Option<&Function>;  // ignoring env (for "not available in X" checks)
    pub fn all(&self, env: Env) -> impl Iterator<Item = &Function>;
    pub fn is_known_global(&self, name: &str) -> bool;       // incl. Starlark core names (True/len/...)
}
pub mod docs {
    pub fn html_to_markdown(html: &str) -> String;           // links "/x" → "https://bazel.build/x"
    pub fn function_hover(f: &Function) -> String;           // "```starlark\n<signature>\n```\n\n<doc>"
    pub fn param_hover(f: &Function, p: &Param) -> String;
}
pub mod complete {
    use gd_core::CompletionCandidate;
    pub fn function_candidates(b: &Builtins, env: Env, statement_position: bool) -> Vec<CompletionCandidate>;
        // insert "name($0)" snippet; glob/exports_files/licenses → `name(["$0"])` (HG)
    pub fn argument_candidates(f: &Function, already: &[&str]) -> Vec<CompletionCandidate>;
        // "name = $0," ; default '' / "" / [] / {} → caret inside (HG StarlarkArgumentCompletionContributor)
    pub fn signature(f: &Function, active_arg: ActiveArg) -> gd_core::SignatureInfo;
    pub enum ActiveArg { Positional(u32), Named(String), None }
}
```
Dependencies: `gd-core`, `serde`, `serde_json`. Fixtures: the merged data file itself (round-trip test against the 17 raw
files when `_ref/hirschgarten` exists; otherwise a committed SHA-256 list of the 19 raw inputs in
`third_party/hirschgarten/builtins/PROVENANCE.md` is checked against the generator's recorded input hashes), version
selection table, completion goldens for a BUILD and a MODULE.bazel context. Memory/time budget: `builtins("9.3.0")` first
call ≤ 150 ms native release (`perf_*`), ≤ 40 MB heap. In the plugin it is **never** called inside `activate` or an editor
call: the first load is a warm-up tick step (§3.6); until then providers answer without builtins.

#### 2.4.5 `gd-starlark-sema` (WP4)

Port of hirschgarten Starlark semantics (`C/languages/starlark/{references,completion,documentation,annotation,
inspection,quickFixes,rename}`; hirschgarten-languages.md §9–§16).

```rust
use gd_core::{TextRange, Diag, Fix, Edit, CompletionCandidate, HoverContent, SignatureInfo};
use gd_starlark_syntax::{Parse, FileKind};

pub struct Analysis { /* scopes, bindings, reference → binding map, load table */ }
pub fn analyze(p: &Parse, kind: FileKind) -> Analysis;      // pure, per document

/// Everything sema needs from the outside world. Implemented by the plugin (cached, budget-safe) and by tests.
pub trait World {
    fn file_path(&self) -> &str;                              // absolute path of the analysed document
    fn builtins(&self) -> &gd_builtins::Builtins;
    fn bazel_version(&self) -> Option<&gd_core::BazelVersion>;
    fn resolve_label(&self, label: &str, only_files: bool) -> gd_label::Resolved; // relative to file_path
    fn read_parsed(&self, abs_path: &str) -> Option<std::rc::Rc<(String, Parse)>>; // cached other Starlark file
    fn target_labels(&self, prefix: &str, limit: usize) -> Vec<TargetHint>;     // synced/queried targets
    fn package_files(&self, package_dir: &str, limit: usize) -> Vec<String>;    // rel paths, stops at sub-packages
    fn bzl_labels(&self, prefix: &str, limit: usize) -> Vec<String>;            // load() path completion
    fn glob(&self, package_dir: &str, spec: &gd_label::glob::GlobSpec) -> Option<Vec<String>>; // None = unknown (don't report)
    fn label_display(&self, canonical: &str) -> String;                         // apparent short form
    fn is_loaded_elsewhere(&self, symbol: &str) -> bool { false }               // unused-decl check for top-level .bzl names
    // WP4 additions (provided methods, docs/IFACE-CHANGES.md):
    fn document_text(&self) -> Option<&str> { None }      // text of the analysed document (quote char of unterminated
                                                          // strings, source snippets, escape-exact dict keys)
    fn file_label(&self, abs_path: &str) -> Option<String> { None } // "@@<repo>//<pkg>:<rel>" from path + BuildIndex only
                                                          // (§4.7.6); None → no index edges / no cross-file target rename
    fn disallow_empty_glob(&self) -> Option<bool> { None } // starlark-semantics `incompatible_disallow_empty_glob`
                                                          // (None = not reported → Bazel-version default)
}
pub struct TargetHint { pub label: String, pub kind: String, pub is_test: bool, pub is_executable: bool }
pub struct DefTarget { pub path: String, pub range: Option<TextRange> /* None = start of file */ }

pub fn completions(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Vec<CompletionCandidate>;
pub fn hover(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Option<HoverContent>;
pub fn signature_help(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Option<SignatureInfo>;
pub fn definition(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Vec<DefTarget>;
pub fn document_highlights(p: &Parse, a: &Analysis, offset: u32) -> Vec<(TextRange, bool /*write*/)>;
pub fn document_links(p: &Parse, w: &dyn World) -> Vec<(TextRange, String /*abs path*/)>;  // label strings resolving to files
pub fn diagnostics(p: &Parse, a: &Analysis, w: &dyn World) -> Vec<Diag>;  // syntax errors + inspections (§4.7.4), code = inspection id
pub fn code_actions(p: &Parse, a: &Analysis, w: &dyn World, range: TextRange) -> Vec<Fix>;
pub enum SemKind { NamedArgument, FunctionDeclaration, BuildCallee, TypeParameter, TypeKeyword, Parameter, LoadedSymbol }
pub fn semantic_tokens(p: &Parse, a: &Analysis, kind: FileKind) -> Vec<(TextRange, SemKind)>;
pub struct RenamePlan { pub in_file: Vec<Edit>, pub target_rename: Option<TargetRename> }
pub struct TargetRename { pub canonical_label: String, pub old_name: String, pub new_name: String }
pub fn prepare_rename(p: &Parse, a: &Analysis, offset: u32) -> Option<(TextRange, String)>;
pub fn rename(p: &Parse, a: &Analysis, w: &dyn World, offset: u32, new_name: &str) -> Result<RenamePlan, String>;
pub fn label_reference_edits(text: &str, p: &Parse, w: &dyn World, rename: &TargetRename) -> Vec<Edit>; // used per other file
pub struct IndexEdges { pub definitions: Vec<(String, TextRange)>, pub references: Vec<(String, TextRange)> }
pub fn index_edges(p: &Parse, a: &Analysis, w: &dyn World) -> IndexEdges;  // keys §4.7.6
pub fn injections(p: &Parse) -> Vec<TextRange>;                             // genrule cmd/cmd_bash string contents → "shellscript"
pub fn validate_call(sig: &CallSignature, call: &gd_starlark_syntax::ast::CallExpr) -> Vec<Diag>; // HG §14.1 algorithm
pub struct CallSignature { pub name: String, pub params: Vec<SigParam>, pub doc_markdown: Option<String> }
pub struct SigParam { pub name: String, pub kind: gd_builtins::ParamKind, pub required: bool, pub positional: bool,
                      pub named: bool, pub aliases: Vec<String> }
impl CallSignature { pub fn from_builtin(f: &gd_builtins::Function) -> Self; pub fn from_def(d: &gd_starlark_syntax::ast::DefStmt) -> Self; }
```
`World` answers that are unknown (`Resolved::Unknown`, `glob` → `None`, `read_parsed` → `None`, an empty `Builtins`
before the warm-up) never produce diagnostics. WP4 additions: `pub mod codes` (the diagnostic codes of §4.7.4, `codes::ALL`);
`document_links` ranges are the string **contents**.
Dependencies: `gd-core`, `gd-starlark-syntax`, `gd-label`, `gd-builtins`. Fixtures: `third_party/hirschgarten/starlark-sema/
testdata/{annotation,inspection,quickFixes,references,completion}/**` inputs (re-expressed as Rust table tests: expected diagnostic
codes + ranges), `fixtures/editor/starlark/*` with `TestWorld` over `MemVfs`.

#### 2.4.6 `gd-projectview` (WP5)

Port of `HG/intellij.bazel.projectview` (hirschgarten-sync.md §4; hirschgarten-languages.md §26).

```rust
pub enum ItemKind { Section, Import { optional: bool }, Comment, Blank, Error }
pub struct Section { pub name: String, pub name_range: TextRange, pub items: Vec<(String, TextRange)>, pub range: TextRange }
pub struct PvFile { pub sections: Vec<Section>, pub imports: Vec<(bool /*try*/, String, TextRange)>, pub errors: Vec<Diag> }
pub fn parse(text: &str) -> PvFile;                                  // HG lexer/parser rules incl. "# not a comment after content"
pub fn highlights(text: &str) -> Vec<(TextRange, &'static str /* SDK highlight kind */)>;
pub fn outline(text: &str) -> Vec<(String, TextRange, TextRange)>;
pub struct Excludable<T> { pub value: T, pub excluded: bool }       // serde
pub enum ShardingApproach { ExpandAndShard, QueryAndShard, ShardOnly }
pub struct ProjectView {                                             // serde; defaults per hirschgarten-sync.md §4.3
    pub targets: Vec<Excludable<String>>, pub directories: Vec<Excludable<String>>,
    pub derive_targets_from_directories: bool, pub build_flags: Vec<String>, pub sync_flags: Vec<String>,
    pub debug_flags: Vec<String>, pub bazel_binary: Option<String>, pub allow_manual_targets_sync: bool,
    pub import_depth: i32, pub enabled_rules: Vec<String>, pub aspects_attrs: Option<Vec<String>>, pub drop_no_ide: bool,
    pub shard_sync: bool, pub target_shard_size: u32, pub sharding_approach: Option<ShardingApproach>,
    pub index: Vec<String>, pub gazelle_target: Option<String>, pub import_run_configurations: Vec<String>,
    pub run_config_run_with_bazel: Option<bool>, pub test_sources: Vec<String>,
}
pub struct LoadedView { pub view: ProjectView, pub files: Vec<String>, pub problems: Vec<(String /*file*/, Diag)> }
pub fn load(root_rel: &str, read: &mut dyn FnMut(&str) -> Option<String>) -> LoadedView; // imports in place, cycles skipped, outside-root ignored
pub enum Located { Existing(String), CreateDefault { path: String, contents: String } }
pub fn locate(override_path: Option<&str>, exists: &dyn Fn(&str) -> bool, read: &mut dyn FnMut(&str) -> Option<String>) -> Located;
pub const DEFAULT_PATH: &str = ".bazelbsp/.bazelproject";
pub fn default_template() -> String;                                 // header comment + derive_targets_from_directories: true + directories: .
pub struct SectionDef { pub name: &'static str, pub list: bool, pub ty: ValueType, pub doc_markdown: &'static str,
                        pub deprecated: Option<&'static str> }
pub enum ValueType { Bool, Int, Path, ExcludablePath, Label, ExcludableLabel, Flag(&'static [&'static str] /*commands*/), Str, Glob, Enum(&'static [&'static str]) }
pub fn sections() -> &'static [SectionDef];
pub struct PvContext<'a> { pub exists: &'a dyn Fn(&str) -> bool, pub is_dir: &'a dyn Fn(&str) -> bool,
                           pub target_labels: &'a dyn Fn(&str) -> Vec<String> }
pub fn diagnostics(text: &str, ctx: &PvContext) -> Vec<Diag>;       // ids: unsupported_section, invalid_value, missing_path, unknown_flag,
                                                                     // flag_not_allowed, unresolved_import, deprecation; honours "# suppress: id"
pub fn completions(text: &str, offset: u32, ctx: &PvContext) -> Vec<CompletionCandidate>;
pub fn hover(text: &str, offset: u32) -> Option<HoverContent>;      // section docs, flag docs (via gd-bazelrc)
pub fn code_actions(text: &str, range: TextRange) -> Vec<Fix>;      // merge duplicate sections, replace deprecated index_* by index
pub fn document_links(text: &str) -> Vec<(TextRange, String /*project-rel path*/)>;
/// The **only** implementation of project-view → sync patterns (hirschgarten-sync.md §4.3). Project-view paths are
/// project-root-relative; `package_prefix` ("" or "sub/") maps them into the workspace (`.` → `//sub/...`).
/// `has_build_file` takes project-relative dirs. Includes first, excludes after; Err when there are only excludes.
pub fn derived_patterns(view: &ProjectView, package_prefix: &str, has_build_file: &dyn Fn(&str) -> Option<bool>)
    -> Result<Vec<gd_label::patterns::TargetPattern>, String>;
pub fn edit_directories(text: &str, project_rel_dir: &str, include: bool) -> Vec<Edit>; // Add/Exclude actions (HG semantics)
pub fn line_of_entry(text: &str, section: &str, value: &str) -> Option<TextRange>; // for sync-time pattern diagnostics
```
Dependencies: `gd-core`, `gd-label`, `gd-bazelrc` (flag lookup). Fixtures: `HG/pluginTests/testData/projectview/**`
(copied), docs text from `BazelProjectViewBundle.properties` generated into `src/docs.rs` by `xtask gen-pv-docs`.

#### 2.4.7 `gd-bazelrc` (WP5)

```rust
pub mod rc {
    pub struct RcFlag { pub name: String /* "--foo" or "-c" */, pub value: Option<String>, pub range: TextRange, pub name_range: TextRange }
    pub struct RcLine { pub command: String, pub config: Option<String>, pub command_range: TextRange, pub flags: Vec<RcFlag> }
    pub struct RcImport { pub optional: bool, pub path: String, pub range: TextRange }
    pub struct RcFile { pub lines: Vec<RcLine>, pub imports: Vec<RcImport>, pub errors: Vec<Diag> }
    pub fn parse(text: &str) -> RcFile;                                // HG Bazelrc.flex states, `\` continuations
    pub fn highlights(text: &str) -> Vec<(TextRange, &'static str /*SDK kind*/)>;
    pub fn diagnostics(rc: &RcFile) -> Vec<Diag>;                      // unknown / undocumented / no-op / deprecated / old-name / not-applicable
    pub fn completions(text: &str, offset: u32, declared_configs: &[String]) -> Vec<CompletionCandidate>;
    pub fn hover(text: &str, offset: u32) -> Option<HoverContent>;
    pub fn code_actions(text: &str, range: TextRange) -> Vec<Fix>;     // delete no-op flag, rename old→new
    pub fn import_targets(rc: &RcFile, file_dir: &str, workspace_root: &str) -> Vec<(TextRange, String)>; // %workspace%
    pub fn declared_configs(rc: &RcFile) -> Vec<String>;
    pub const COMMANDS: &[(&str, &str)];                                // name, description (HG list)
}
pub mod flags {
    pub enum FlagType { Bool, TriState, Int, Double, Path, Duration, Str, Label, OneOf(Vec<String>), Unknown }
    pub struct Flag { pub name: String, pub old_name: Option<String>, pub abbrev: Option<char>, pub help: String,
                      pub value_help: Option<String>, pub default: Option<String>, pub ty: FlagType,
                      pub commands: Vec<String>, pub effect_tags: Vec<String>, pub metadata_tags: Vec<String>,
                      pub allow_multiple: bool }
    pub struct FlagRef<'a> { pub flag: &'a Flag, pub negated: bool, pub via_old_name: bool }
    pub fn lookup(text: &str) -> Option<FlagRef<'static>>;            // "--foo", "--nofoo", "--foo=bar", "--old"
    pub fn for_command(cmd: &str) -> impl Iterator<Item = &'static Flag>;
    pub fn is_starlark_flag(text: &str) -> bool;                       // ^(--|--(no)?[@/].*)$
}
pub mod version {
    pub enum VersionSpec { Semver(gd_core::BazelVersion), Latest(Option<u32>), LastGreen, LastRc, Rolling, Other(String) }
    pub struct BazelVersionFile { pub fork: Option<String>, pub spec: VersionSpec, pub range: TextRange }
    pub fn parse(text: &str) -> Option<BazelVersionFile>;
    pub fn diagnostics(text: &str) -> Vec<Diag>;
}
```
Data: `crates/gd-bazelrc/data/flags.json` generated by `xtask gen-flags` from
`HG/intellij.bazel.projectview/src/org/jetbrains/bazel/languages/bazelrc/flags/KnownFlags.kt` (regex extraction of `@Option`
annotations; ~1035 flags). Fixtures: `HG/pluginTests/testData/bazelrc/**`, `HG/pluginTests/testData/bazelversion/**`.

#### 2.4.8 `gd-bazel-cli` (WP6)

```rust
pub struct StarlarkSemantics { pub enable_bzlmod: Option<bool>, pub enable_workspace: Option<bool>,
    pub autoload_externally: Option<Vec<String>>, pub disable_autoloads_in_main_repo: Option<bool>,
    pub type_syntax: Option<bool>, pub types_allowed_paths: Option<Vec<String>>,
    pub disallow_empty_glob: Option<bool> /* incompatible_disallow_empty_glob= */, pub raw: String }   // serde
impl StarlarkSemantics { pub fn parse(s: &str) -> Self;
    pub fn bzlmod(&self, v: Option<&BazelVersion>) -> bool;          // default major >= 7
    pub fn workspace(&self, v: Option<&BazelVersion>) -> bool;       // default major <= 7
    pub fn external_autoloads(&self, v: Option<&BazelVersion>) -> Vec<String>; }
pub struct BazelInfo { pub release: Option<BazelVersion>, pub execution_root: String, pub output_base: String,
    pub workspace: String, pub bazel_bin: String, pub bazel_testlogs: String, pub output_path: String,
    pub semantics: StarlarkSemantics }                                  // serde
pub const INFO_KEYS: &[&str] = &["release","execution_root","output_base","workspace","bazel-bin","bazel-testlogs","output_path","starlark-semantics"];
pub fn parse_info(stdout: &str) -> Result<BazelInfo, CliError>;     // regex ([\w-]+): (.*)
/// D11: Some(message) for releases older than 7.5 / 8.2 (HG `BazelInfo.deprecated()` text); None when supported.
pub fn unsupported_version_message(v: &BazelVersion) -> Option<String>;
/// Editor-feature version when `bazel info` is unavailable: info.release, else `.bazelversion` (Semver), else None.
pub fn editor_version(info: Option<&BazelInfo>, bazelversion_text: Option<&str>) -> Option<BazelVersion>;

pub enum Program { Bazel, Bazelisk }
impl Program { pub fn capability(self) -> &'static str; pub fn name(self) -> &'static str; }
pub fn choose_program(setting: &str /* auto|bazel|bazelisk */, has_cap: &dyn Fn(&str) -> bool) -> Option<Program>;

pub struct Common { pub tool_tag: String /* "gleisdreieck:<ver>" */, pub color: bool, pub build_flags: Vec<String>,
                    pub sync_flags: Vec<String>, pub debug_flags: Vec<String>, pub user_flags: Vec<String> }
pub enum Targets { None, Inline(Vec<String>), PatternFile(String /*abs path*/) }
/// `startup` options go **before** the command (e.g. `--noblock_for_lock`); `args` start with the command.
pub struct Invocation { pub startup: Vec<String>, pub args: Vec<String>,
                        pub pattern_file: Option<(String, String)> /* path, contents to write first */ }
impl Invocation { pub fn argv(&self) -> Vec<String>; }                // startup ++ args
/// Effective options from the probe (§4.2.2 S2b): `None` = unknown (probe skipped or failed).
pub struct EffectiveOptions { pub build_tag_filters: Option<String>, pub remote_download_outputs: Option<String> }
pub enum CliError { TooManyArgs, ArgTooLong(usize), Parse(String) }
pub const MAX_ARGS: usize = 256; pub const MAX_ARG_BYTES: usize = 4096;
// Builders (exact flag order = hirschgarten-sync.md §7.1 / hirschgarten-run-ui.md §0, with our BEP JSON instead of binary):
pub fn info() -> Invocation;
/// `bazel build --nobuild --build_event_json_file=<bep>` with no targets + sync_flags + build_flags (the sync build's
/// configuration, as HG's empty build): BEP `OptionsParsed` yields the effective (rc-expanded) options [U-22];
/// `parse_effective_options(cmd_line)` reads it.
pub fn options_probe(c: &Common, bep_json: &str) -> Invocation;
pub fn parse_effective_options(cmd_line: &[String]) -> EffectiveOptions;
/// `eff` merges `--build_tag_filters=<existing>,-no-ide` (existing from build_flags, else sync_flags, else the probe; those
/// flags are dropped from build_flags/sync_flags so a later build_flags value cannot drop `-no-ide`) and, on Bazel ≥ 7,
/// adds `--remote_download_regex=.*\.intellij-info\.txt$` (+ `--remote_download_outputs=toplevel` if the effective value
/// is `minimal`). Inline lists > 200 targets: `Targets::spill(patterns, file)` → pattern file (WP6, additive).
pub fn sync_build(c: &Common, eff: &EffectiveOptions, v: &BazelVersion, aspect_label: &str, groups: &[&str],
                  allow_manual: bool, patterns: Targets, bep_json: &str) -> Result<Invocation, CliError>;
pub fn build(c: &Common, patterns: Targets, bep_json: &str, debug: bool) -> Result<Invocation, CliError>;
/// `noblock` = startup `--noblock_for_lock` (MCP, details pane: fail fast instead of waiting for the server lock [U-23]).
pub fn query(expr_file: &str, output: QueryOutput, keep_going: bool, noblock: bool, extra: &[String]) -> Invocation;
/// The quick-sync query (§4.2.1): `--output=streamed_jsonproto --keep_going --consistent_labels
/// --proto:output_rule_attrs=<QUICK_SYNC_ATTRS> --proto:default_values=false --noproto:rule_inputs_and_outputs`.
pub fn quick_sync_query(expr_file: &str) -> Invocation;
pub const QUICK_SYNC_ATTRS: &str = "name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,importpath,embed,generator_name";
/// `kind(rule, <expr>)`, wrapped in `attr("tags", "^((?!manual|no-ide).)*$", …)` (or only `no-ide` when
/// `allow_manual`), minus `"//<prefix>.bazelbsp/..."`. While `<prefix>.bazelbsp/` does not exist that term makes
/// every supported version print `ERROR: Skipping '//<prefix>.bazelbsp/...': no targets found beneath …` and exit 3
/// with complete results [U-19, WP0.5]; §4.2.1 treats that line as expected.
pub fn quick_sync_expression(patterns_expr: &str, prefix: &str, allow_manual: bool) -> String;
pub const BUSY_LOCK_MARKERS: &[&str] = &["Another command (pid=", "Another command is running"];   // stderr detection
pub enum QueryOutput { Label, LabelKind, StreamedJsonProto }
pub fn cquery_files(c: &Common, expr_file: &str) -> Invocation;
/// Later (A24, compile_commands). aquery has no `streamed_jsonproto` (U-21 false): its output must be consumed
/// memory-bounded (D12) — e.g. per-shard `jsonproto` far below the 128 MiB lossless cap, or `streamed_proto` — never
/// one unbounded document. The output parser is designed with A24, not now.
pub fn aquery_cpp_compile(c: &Common, query_file: &str) -> Invocation;
pub fn mod_dump_repo_mapping(repos: &[&str]) -> Invocation;           // "" = root module
pub fn mod_show_repo(names: &[String], streamed_json: bool) -> Invocation;
pub fn mod_graph_json() -> Invocation;
pub fn workspace_external_query() -> Invocation;                      // //external:* streamed_jsonproto (WORKSPACE)
pub fn run_label(c: &Common, label: &str, program_args: &[String]) -> Invocation; // gazelle etc.
pub fn validate(inv: &Invocation) -> Result<(), CliError>;            // 256 args × 4096 B (verify-process-fs §0)

pub enum Cmd { Build, Test, Coverage, Run, Query, Aquery /* Later: A24 */, Mod, Info, Other }
pub enum BazelStatus { Success, TestsFailed /* 3 for test/coverage */, QueryPartial /* 3 for (a)query --keep_going */,
    NoTests /* 4 */, BuildError /* 1 */, BadCommandLine /* 2 */, Cancelled /* 8 */,
    LockHeld /* 9: `--noblock_for_lock` and another command holds the server lock [U-23] */, Oom /* 33 */,
    RemoteCacheEvicted /* 39: retry once */, Fatal /* 36, 37, 38, 45 and others */, Killed }
pub fn status_of(code: Option<i32>, cmd: Cmd) -> BazelStatus;       // None / -1 → Killed; hirschgarten-sync.md §7.3 table
pub fn is_usable(s: BazelStatus) -> bool;                             // Success | QueryPartial | NoTests (sync/query view)

pub mod query_out {
    pub struct QueryTarget { pub label: String, pub kind: TargetKindQ, pub rule_class: Option<String>,
                             pub attrs: std::collections::BTreeMap<String, AttrValue>, pub location: Option<String> } // serde
    pub enum TargetKindQ { Rule, SourceFile, GeneratedFile, PackageGroup, Other }
    pub enum AttrValue { Str(String), Int(i64), Bool(bool), Labels(Vec<String>), Strings(Vec<String>), Other }
    pub fn parse_streamed_jsonproto_line(line: &str) -> Result<QueryTarget, CliError>; // one NDJSON object
    pub fn parse_label_kind(stdout: &str) -> Vec<(String /*kind*/, String /*label*/)>;
    pub fn parse_labels(stdout: &str) -> Vec<String>;
}
pub mod mod_out {
    pub fn parse_dump_repo_mapping(stdout: &str, requested: usize) -> Result<Vec<std::collections::BTreeMap<String, String>>, CliError>;
    pub enum ShowRepo { Local { canonical: String, path: String }, Http { canonical: String, urls: Vec<String>, strip_prefix: Option<String> }, Other { canonical: String, rule: String } }
    pub fn parse_show_repo_text(stdout: &str) -> Vec<ShowRepo>;      // Bazel < 9 stanzas
    pub fn parse_show_repo_json(stdout: &str) -> Vec<ShowRepo>;      // Bazel >= 9 streamed_jsonproto
    pub struct ModuleDep { pub name: String, pub apparent_name: Option<String>, pub version: String }
    pub fn parse_mod_graph_direct_deps(json: &str) -> Result<(String /*root name*/, Vec<ModuleDep>), CliError>;
}
```
Dependencies: `gd-core`, `gd-label`, `serde_json`. Fixtures: `fixtures/recorded/bazel-<ver>/<ws>/{info.txt,
semantics.txt,dump_repo_mapping.txt,show_repo.*,mod_graph.json,query.ndjson}` (§6.7; 8.2.0 is
mandatory, 7.x/9.x optional because each extra version costs ≈ 0.5 GB of disk); until WP12a delivers them, hand-written
minimal samples in `crates/gd-bazel-cli/tests/data/`. Golden argv tests for every builder.

#### 2.4.9 `gd-bep` (WP7)

```rust
pub struct BepFile { pub name: String, pub uri: Option<String>, pub path_prefix: Vec<String>, pub inline: Option<String> } // serde
pub enum TestStatus { Passed, Flaky, Timeout, Failed, Incomplete, RemoteFailure, FailedToBuild, ToolHaltedBeforeTesting, NoStatus }
pub enum Payload {
    Started { command: String, build_tool_version: String, uuid: String },
    OptionsParsed { cmd_line: Vec<String> },
    Progress { stdout: String, stderr: String },
    NamedSet { id: String, files: Vec<BepFile>, file_sets: Vec<String> },
    TargetConfigured { label: String, kind: Option<String>, tags: Vec<String> },
    TargetCompleted { label: String, aspect: Option<String>, config: Option<String>, success: bool,
                      output_groups: Vec<(String /*name*/, Vec<String> /*file_set ids*/, bool /*incomplete*/)> },
    ActionCompleted { label: Option<String>, primary_output: Option<String>, success: bool, exit_code: Option<i32>,
                      stderr: Option<BepFile>, mnemonic: Option<String> },
    TestResult { label: String, run: u32, shard: u32, attempt: u32, status: TestStatus, cached: bool,
                 duration_ms: Option<u64>, outputs: Vec<BepFile> },
    TestSummary { label: String, overall: TestStatus, total_run: u32, failed: Vec<BepFile>, passed: Vec<BepFile> },
    Aborted { label: Option<String>, reason: String, description: String },
    Finished { exit_code: i32, exit_name: String },
    Configuration { id: String, mnemonic: String, platform: String, cpu: String, is_tool: bool },
    Other(String /* event id kind */),
}
pub struct BepEvent { pub payload: Payload, pub last: bool }
pub struct BepReader { /* partial-line buffer, consumed byte count */ }
impl BepReader { pub fn new() -> Self;
    pub fn feed_full_text(&mut self, whole_file: &str) -> Vec<BepEvent>; // handles re-reads of a growing file (skips consumed prefix)
    pub fn consumed(&self) -> usize; }
pub struct BepModel { /* named sets, roots, tests, actions, finished */ }
impl BepModel { pub fn new() -> Self; pub fn apply(&mut self, e: &BepEvent);
    pub fn output_group_files(&self, group: &str) -> Vec<BepFile>;   // BFS closure over named sets from TargetCompleted
    pub fn root_labels(&self) -> Vec<String>;
    pub fn failed_actions(&self) -> Vec<&Payload>;
    pub fn test_results(&self) -> Vec<&Payload>;
    /// test.xml per (label, shard, run, attempt) from `TestResult.outputs[name == "test.xml"]` (authoritative location;
    /// path guessing from `bazel-testlogs` is only a fallback because it ignores the configuration).
    pub fn test_xml_locations(&self, exec_root: &str) -> Vec<(String /*label*/, u32 /*shard*/, u32 /*run*/, u32 /*attempt*/, String /*abs*/)>;
    /// `Aborted` events except NO_ANALYZE / NO_BUILD / SKIPPED, and failed actions without parsable stderr, as
    /// `(label, message)` — turned into diagnostics on the label's BUILD file (§4.2.2 S11, §4.3).
    pub fn failure_notes(&self) -> Vec<(Option<String>, String)>;
    pub fn exit(&self) -> Option<(i32, String)>; }
pub fn file_path(f: &BepFile, exec_root: &str) -> Option<String>;     // file:// URI decode, else exec_root/prefix/name

pub mod diagnostics {
    pub struct BuildDiag { pub path: String /*abs*/, pub line: u32 /*1-based*/, pub column: Option<u32>,
                           pub severity: gd_core::Severity, pub message: String, pub label: Option<String> } // serde
    pub fn parse_compiler_output(text: &str, label: Option<&str>, workspace_root: &str, exec_root: &str) -> Vec<BuildDiag>; // HG CompilerDiagnosticParser
    pub fn parse_bazel_messages(text: &str, workspace_root: &str) -> Vec<BuildDiag>;   // HG BazelOutputMessageParser (ERROR: lines, File "x", line N)
    pub struct StreamParser { /* line buffer + pending multi-line diag */ }   // incremental use over polled stderr
    impl StreamParser { pub fn new(ws: &str, exec_root: &str) -> Self; pub fn feed(&mut self, chunk: &str) -> Vec<BuildDiag>; pub fn finish(&mut self) -> Vec<BuildDiag>; }
    pub fn dedup(d: &mut Vec<BuildDiag>);
}
pub mod progress {
    pub struct Progress { pub done: u64, pub total: u64, pub detail: String }
    pub fn parse_line(line: &str) -> Option<Progress>;                // "[1,234 / 5,678] ..." with optional "(hh:mm:ss) "
    pub fn phase(line: &str) -> Option<&'static str>;                 // Loading / Analyzing / Building / Testing
}
pub mod console {
    pub enum ConsoleLine<'a> {
        TestOutputHeader { label: &'a str, shard: Option<(u32, u32)>, run: Option<(u32, u32)> }, // "(shard 2 of 4)", "(run 1 of 3)"
        TestOutputFooter,
        Summary { label: &'a str, status: TestStatus, cached: bool, seconds: Option<f64>,
                  failed_of: Option<(u32, u32)> /* "FAILED in 2 out of 3", "FLAKY, failed in 1 out of 2" */ },
        StatsOverRuns { label: Option<&'a str> },                                         // "Stats over 4 runs: max = …"
        Other }
    pub fn classify(line: &str) -> ConsoleLine<'_>;   // input ANSI-stripped; also FAILED TO BUILD, SKIPPED, NO STATUS
}
pub mod junit {
    pub struct TestCase { pub name: String, pub class_name: Option<String>, pub time_s: Option<f64>,
                          pub failure: Option<Failure>, pub skipped: Option<String>, pub stdout: Option<String>,
                          pub file: Option<String>, pub line: Option<u32> }
    pub struct Failure { pub message: String, pub kind: Option<String>, pub details: String, pub is_error: bool }
    pub struct TestSuite { pub name: String, pub cases: Vec<TestCase>, pub suites: Vec<TestSuite>, pub time_s: Option<f64> }
    pub fn parse(xml: &str) -> Result<Vec<TestSuite>, String>;       // <testsuites>/<testsuite> nesting
}
pub mod lcov {
    pub struct FileCoverage { pub path: String, pub lines: Vec<(u32 /*1-based*/, u64 /*hits*/)> }
    pub fn parse(text: &str) -> Vec<FileCoverage>;
}
```
BEP JSON is read whole (≤ 16 MiB, host limit) but decoded event by event with `serde_json::Deserializer::from_str(..)
.into_iter()`-style streaming per line, never into one `Value` tree (D12).
Dependencies: `gd-core`, `serde_json`, `quick-xml`, `regex-lite`. Fixtures: `fixtures/recorded/**/bep-*.json`, javac /
kotlinc / clang / go error samples (`crates/gd-bep/tests/data/compiler/*.txt` with expected JSON), JUnit XML from Bazel
JUnit4, rules_go, pytest (xunit1), gtest; LCOV sample.

#### 2.4.10 `gd-sync` (WP8a aspect/rulesets, WP8b info/graph/snapshot, WP8c model)

```rust
pub mod aspect {
    pub struct AspectSource { pub rel_path: &'static str, pub contents: &'static str }   // include_str! of third_party/intellij-aspect
    pub fn sources() -> &'static [AspectSource];
    pub enum RuleSet { Java, Kotlin, Scala, Python, Go, Proto, LegacyRulesProto, Cc, ForeignCc }   // serde, Ord
    pub enum Binding { Canonical(String) /* "@@rules_java+" */, Apparent(String) /* "@io_bazel_rules_kotlin" */, Builtin }
    pub struct AspectConfig { pub dir: String /* project-rel, e.g. ".bazelbsp" or "sub/.bazelbsp" */,
        pub package_prefix: String /* "" or "sub/" when project root is below workspace root */,
        pub bazel_version: gd_core::BazelVersion, pub os: String, pub bindings: std::collections::BTreeMap<RuleSet, Binding>,
        pub attr_aspects: Option<Vec<String>>, pub drop_no_ide: bool }
    pub fn materialize(cfg: &AspectConfig) -> Vec<(String /*project-rel path*/, String /*contents*/)>;
        // every IA file with loads rewritten (IA sdk/lib transformers: relative, external repos, builtin removal + constant
        // injection, scala toolchain, platforms), empty BUILD per dir, config/{BUILD,config.bzl,aspect.bzl}; header comment
    pub fn aspect_label(cfg: &AspectConfig) -> String;  // "//<prefix>.bazelbsp/config:aspect.bzl%intellij_aspect"
    pub fn rewrite_load_line(line: &str, cfg: &AspectConfig) -> Option<String>; // None = delete line
}
pub mod rulesets {
    pub struct Detected { pub bindings: std::collections::BTreeMap<aspect::RuleSet, aspect::Binding>, pub notes: Vec<String> }
    /// Which direct deps (from `mod graph --output=json`) need `mod show_repo` (they map to a known rule set by name).
    pub fn repos_to_show(direct: &[gd_bazel_cli::mod_out::ModuleDep]) -> Vec<String>;
    /// Exact port of HG `calculateRulesets` (`ProjectResolver.kt:118-145`, `BazelBspAspectsManager.kt:80-117`):
    /// http_archive URL-prefix match first (top-level `strip_prefix` only), then the version gate (protobuf ≥ 27, else
    /// PROTO is dropped in favour of LEGACY_RULES_PROTO/builtin), then the apparent name, then builtin;
    /// "JAVA always builtin on Bazel <= 7"; kotlin/scala imply java (hirschgarten-sync.md §5.2/§5.3).
    pub fn detect(mapping: &gd_label::RepoMapping, enabled_rules: &[String], version: Option<&gd_core::BazelVersion>,
                  semantics: &gd_bazel_cli::StarlarkSemantics, direct: &[gd_bazel_cli::mod_out::ModuleDep],
                  show_repo: &[gd_bazel_cli::mod_out::ShowRepo]) -> Detected;
}
pub mod info {                                             // serde mirror of IA sdk/proto/ide_info.proto (snake_case, all optional)
    pub struct ArtifactLocation { pub relative_path: String, pub is_source: bool, pub root_path: String, pub is_external: bool }
    pub struct TargetKey { pub label: String, pub configuration: Option<String>, pub aspect_ids: Vec<String> }
    pub struct Dependency { pub target: TargetKey, pub dependency_type: i32 }
    pub struct TargetIdeInfo { pub key: TargetKey, pub kind: Option<String>, pub build_file_artifact_location: Option<ArtifactLocation>,
        pub deps: Vec<Dependency>, pub srcs: Vec<ArtifactLocation>, pub tags: Vec<String>, pub testonly: bool,
        pub generator_name: Option<String>, pub env: std::collections::BTreeMap<String, String>, pub env_inherit: Vec<String>,
        pub executable_info: Option<serde_json::Value>, pub test_info: Option<serde_json::Value>,
        pub java_common: Option<JavaCommon>, pub java_provider: Option<serde_json::Value>, pub java_toolchain_info: Option<JavaToolchain>,
        pub jvm_target_info: Option<JvmTargetInfo>, pub kotlin_target_info: Option<KotlinTargetInfo>,
        pub python_target_info: Option<PythonTargetInfo>, pub go_target_info: Option<GoTargetInfo>,
        pub c_ide_info: Option<serde_json::Value>, pub protobuf_target_info: Option<serde_json::Value>, pub extra_rule: Option<serde_json::Value> }
    // JavaCommon { javac_opts, jars: Vec<JvmOutputs{binary_jars, interface_jars, source_jars}>, generated_jars, jdeps, jvm_target }
    // JvmTargetInfo { jvm_flags, main_class, args, test_class, resource_strip_prefix, resources } … (hirschgarten-sync.md §6.5)
    // WP0 writes all sub-structs field by field from IA `sdk/proto/ide_info.proto` into iface-v1 (no `todo` types).
    pub fn parse_json(text: &str) -> Result<TargetIdeInfo, String>;
    pub fn parse_textproto(text: &str) -> Result<TargetIdeInfo, String>;   // fallback for unpatched aspects / tests
}
pub mod reduce {                                           // D12: a full TargetIdeInfo lives only while one file is processed
    /// Compact, serde, persisted per target: label, kind, build_file (resolved, §4.2.2 S8), tags, testonly, deps
    /// (label + compile/runtime), srcs (resolved), jvm {main_class, test_class, jars (class, interface, source),
    /// generated jars, javac_opts, jdk home}, python {imports, main_file}, go {importpath}, executable, external.
    /// WP8b additions (serde default, IFACE-CHANGES WP8b-1): `generator_name` (alias-root linking),
    /// python {interpreter, generated_sources}, go {embed, goroot}; `javac_opts` keeps only the language-level options.
    pub struct InfoSummary { /* fields as listed; WP0 writes them in iface-v1 */ }
    pub fn reduce(info: &info::TargetIdeInfo, r: &paths::PathResolver) -> InfoSummary;
}
pub mod paths {
    pub struct PathResolver { pub workspace_root: String, pub exec_root: String, pub output_base: String,
                              pub local_repos: std::collections::BTreeMap<String, String> }
    pub enum Place { Workspace(String /*rel*/), Output(String /*abs*/), External { repo: String, abs: String }, Absolute(String) }
    impl PathResolver { pub fn resolve(&self, a: &info::ArtifactLocation) -> Place;   // hirschgarten-sync.md §9.1
                        pub fn abs(&self, a: &info::ArtifactLocation) -> String;
                        pub fn exec_path(&self, s: &str) -> String; }                // strips /proc/self/cwd, execroot-relative
}
pub mod graph {
    pub struct TargetGraph { /* key → InfoSummary, rdeps */ }
    pub enum Roots { Bep(Vec<String>) /* TargetCompleted labels */ }   // `Query` variant cut with A10b (WP0.5)
    impl TargetGraph { pub fn new(summaries: Vec<reduce::InfoSummary>, roots: Roots) -> Self;  // drops //<prefix>.bazelbsp targets
        pub fn imported(&self, import_depth: i32) -> std::collections::BTreeSet<String>;     // BFS (compile+exported; all if < 0)
        pub fn executables_for(&self, label: &str, cap: usize) -> Vec<String>;               // HG ExecutableTargetsComputer (cap 5)
        /// Canonical repos referenced by info labels that are not in `mapping.local_repos` (S8a: batched `mod show_repo`,
        /// ≤ 4 000 names per call, to discover `local_path_override`/`local_repository` modules — HG `extendRepoMapping`).
        pub fn unknown_repos(&self, mapping: &gd_label::RepoMapping) -> Vec<String>;
        pub fn get(&self, label: &str) -> Option<&reduce::InfoSummary>; pub fn len(&self) -> usize; }
}
pub mod scope {
    pub enum SyncScope { Full { build: bool }, Patterns { patterns: Vec<String>, build: bool } }   // serde
    pub enum ChangeClass { NeedsFull, Patterns(Vec<String>), OwnersOf(Vec<String>) /* Later */, Ignore }
    /// hirschgarten-sync.md §9.6 + `.bazeliskrc` and `*.MODULE.bazel` → NeedsFull.
    pub fn classify(changed_rel_paths: &[String], packages: &dyn Fn(&str) -> Option<String>) -> ChangeClass;
    // Sync patterns come from `gd_projectview::derived_patterns` only (no second implementation here).
    pub fn shard(p: &[gd_label::patterns::TargetPattern], size: usize) -> Vec<Vec<gd_label::patterns::TargetPattern>>;
}
/// Aspect-side index construction (the index types live in `gd-index`, §2.4.10a).
pub fn index_from_graph(g: &graph::TargetGraph, imported: &std::collections::BTreeSet<String>,
                        build_file_in: &dyn Fn(&str /*ws-rel pkg dir*/) -> Option<String>) -> gd_index::TargetIndex;
    // build_file: the aspect always reports `<pkg>/BUILD`; the real name (BUILD vs BUILD.bazel) comes from
    // `build_file_in` (plugin: BuildIndex; gd-cli: fs) or the query `location` already in the index.
pub mod model {                                                   // serde; language-server-facing
    pub struct ProjectModel { pub java: Option<JvmModel>, pub python: Option<PyModel>, pub go: Option<GoModel>,
                              pub excluded_dirs: Vec<String>, pub warnings: Vec<String> }
    pub struct SourceRoot { pub path: String /* ws-rel dir */, pub test: bool, pub excluding: Vec<String> }
    pub struct JvmLibrary { pub name: String, pub class_jar: String /*abs*/, pub source_jar: Option<String> }
    pub struct JvmModel { pub source_roots: Vec<SourceRoot>, pub libraries: Vec<JvmLibrary>, pub java_level: Option<String>,
                          pub jdk_home: Option<String>, pub kotlin_present: bool }
    pub struct PyModel { pub extra_paths: Vec<String>, pub interpreter: Option<String>, pub exclude: Vec<String> }
    pub struct GoModel { pub packages: Vec<(String /*import path*/, Vec<String> /*files*/)>, pub goroot: Option<String> }
    pub struct ModelInputs<'a> { pub graph: &'a graph::TargetGraph, pub imported: &'a std::collections::BTreeSet<String>,
        pub resolver: &'a paths::PathResolver, pub view: &'a gd_projectview::ProjectView }
    /// Two-phase so the engine can time-slice file reads (≤ 200 per tick, ≤ 2 000 total):
    /// 1. ws-rel Java/Kotlin files whose `package` line is needed (ambiguous source roots only);
    pub fn package_reads_needed(inputs: &ModelInputs) -> Vec<String>;
    /// 2. the model, given the package declarations that could be read (missing entries → convention fallback).
    pub fn build(inputs: &ModelInputs, packages: &std::collections::BTreeMap<String, String>) -> ProjectModel;
        // source roots: rules_java convention first (java/, javatests/, src/{main,test}/{java,kotlin}), package declaration
        // when ambiguous, nested roots → `excluding`; libraries = jars of non-imported JVM deps (§4.2.6)
}
pub mod snapshot {
    /// No raw infos are persisted (D12): `summaries` are the reduced records.
    pub struct SyncSnapshot { pub version: u32 /* = 2 */, pub created_ms: u64, pub bazel: gd_bazel_cli::BazelInfo,
        pub repo_mapping: gd_label::RepoMapping, pub rule_sets: Vec<aspect::RuleSet>, pub scope: scope::SyncScope,
        pub outcome: Outcome, pub model: model::ProjectModel, pub summaries: Vec<reduce::InfoSummary>,
        pub roots: Vec<String> /* graph roots, serde default; WP8b-2: partial-sync merge rebuilds the graph */ }   // serde
        // the TargetIndex is persisted separately (index-<h>.json) and not duplicated here
    pub enum Outcome { Complete, Partial { errors: u32 }, QueryOnly }
    pub fn merge(prev: SyncSnapshot, partial: SyncSnapshot) -> SyncSnapshot;          // newer wins per key
    /// Incremental: header shard first, then summaries in chunks; `next_shard` returns ≤ max_bytes (8 MiB) per call so
    /// the engine writes one shard per tick and never holds all shard strings at once.
    pub struct ShardWriter { /* cursor */ }
    impl ShardWriter { pub fn new(max_bytes: usize) -> Self; pub fn next_shard(&mut self, s: &SyncSnapshot) -> Option<String>; }
    pub struct ShardReader { /* partial snapshot */ }
    impl ShardReader { pub fn new() -> Self; pub fn feed(&mut self, shard: &str) -> Result<(), String>;
                       pub fn finish(self) -> Result<SyncSnapshot, String>; }
}
```
Dependencies: `gd-core`, `gd-label`, `gd-bazel-cli`, `gd-projectview`, `gd-bep`, `gd-index`, `serde`, `serde_json`.
Fixtures: `fixtures/recorded/bazel-8.2.0/ws-multilang/infos/*.json` (real aspect output, §6.7), hand-written `TargetIdeInfo`
JSON for unit tests, golden `materialize()` output tree in `crates/gd-sync/tests/data/aspect-golden/` for three configs
(bzlmod Bazel 8 with java+python+go; WORKSPACE Bazel 7.5 builtin java; project below workspace root).
Memory acceptance (D12): processing a synthetic 50 000-target info set file by file (reduce → graph → index → model →
shards) peaks ≤ 128 MiB heap natively (measured with a counting global allocator in the test); `index_from_graph`,
`TargetIndex::finish` and one `next_shard` call each ≤ 200 ms for 50 000 targets (`perf_*`, release).

> **Open issue — 128 MiB budget not met (measured 2026-12-06, release, counting allocator).** `index_from_graph`
> returns an **unfinished** index (no lookup maps; the engine only merges it, and `merge` finishes the destination),
> which cut its retained size from 81 to 50 MiB. `crates/gd-sync/tests/memory.rs` (50 000 targets): peak
> **149.8 MiB** (was 182.2) = 100 MiB gd-sync pipeline (88 MiB reduced summaries, ≈1.8 KiB per target: deps,
> resolved jar/source paths, struct size; content, not slack) + 50 MiB aspect index. The test guards ≤ 160 MiB
> combined and ≤ 56 MiB for the aspect index. Through the engine (`gd-engine/tests/sync_memory.rs`): peak
> **213.8 MiB** (was 249.5, then 234.3). The park step now takes the query index's data without its lookup maps and
> serialises it into an exactly sized buffer (no doubling reallocation, no dead capacity kept through S8b–S9), which
> removed the 234.3 MiB park-tick peak. The peak is now flat at 211–214 MiB from the end of S8 (summaries + the
> finished query index that editor lookups still use) through the S8b index tick (summaries + aspect index + ≈ 32 MiB
> parked JSON). Going below 128 MiB needs representation changes (interned dep labels, boxed language summaries, a
> compact `TargetSummary`) or building the aspect index only after the graph is gone; not done. Parking the query
> index already at the end of S7 would save ≈ 45 MiB during S8 but leave editor lookups empty for the whole S8 (tens of
> seconds at 50 000 targets); not done. Why it is safe under the 256 MiB wasm instance limit (D12): the figure is
> native 64-bit — on wasm32 every pointer/`usize`/`String`/`Vec` header halves, so the same data needs less (not measured on wasm32);
> the native margin is ≈ 42 MiB (16 %) for dlmalloc fragmentation and the wasm stack; and 50 000 targets is the D12
> sizing point, not a typical project (2 000 targets peak < 40 MiB, `sync_memory_small`). The regression guard in
> `sync_memory.rs` fails above 232 MiB.

#### 2.4.10a `gd-index` (WP2b — early delivery, implemented in week 1)

Moved out of `gd-sync` because WP10, WP11, 13a and 13b all consume it.
```rust
pub enum Lang { Java, Kotlin, Scala, Python, Go, Cc, Proto, Shell, Other }               // serde
pub struct TargetSummary { pub label: String /* display form "//a:b" or "@@r//a:b"; `@@//a:b` normalised to "//a:b" */,
    pub kind: String, pub is_test: bool, pub is_executable: bool, pub tags: Vec<String>, pub langs: Vec<Lang>,
    pub srcs: Vec<String> /* workspace-rel source files */, pub main_class: Option<String>, pub test_class: Option<String>,
    pub main_file: Option<String> /* py_binary/py_test: `main` attr, else `<name>.py` (ws-rel) */,
    pub build_file: Option<String> /* workspace-rel, real file name */, pub build_line: Option<u32> /* from query location, 1-based */,
    pub external: bool, pub source: IndexSource }                                         // serde
pub enum IndexSource { Query, Aspect }
pub struct TargetIndex { pub targets: Vec<TargetSummary>,
    pub deps: std::collections::BTreeMap<String, Vec<String>>, // label → direct deps (display form); edges for
                                                     // executables_for_file; serde default (IFACE-CHANGES WP2b-1)
    /* + maps built by finish() */ }                                                 // serde (targets + deps)
impl TargetIndex {
    pub fn from_query(targets: &[gd_bazel_cli::query_out::QueryTarget], workspace_root: &str) -> Self; // phase 1; keeps `location`
    pub fn merge(&mut self, newer: TargetIndex);               // per label, newer wins; aspect keeps fields the query lacks
    pub fn finish(&mut self);                                  // builds by_label, by_file, by_package, executables
    pub fn get(&self, label: &str) -> Option<&TargetSummary>;
    pub fn targets_for_file(&self, ws_rel: &str) -> Vec<&TargetSummary>;
    pub fn executables_for_file(&self, ws_rel: &str) -> Vec<&TargetSummary>;   // direct executables else dependents (≤ 5)
    pub fn package(&self, pkg: &str) -> Vec<&TargetSummary>;
    pub fn packages(&self) -> Vec<&str>;                       // primary package list for completion/resolution (§3.6)
    pub fn search(&self, query: &str, limit: usize) -> Vec<&TargetSummary>;   // substring on label + short name, ranked
}
pub fn guess_kind(rule_class: &str) -> (bool /*test*/, bool /*executable*/); // *_test/test_suite → test; *_binary → exec
```
Dependencies: `gd-core`, `gd-label`, `gd-bazel-cli` (query_out types), `serde`. Tests: from_query over hand-written NDJSON,
merge precedence, `executables_for_file` HG semantics (same-package preference, cap 5), search ranking.

#### 2.4.11 `gd-model-writers` (WP9)

```rust
pub const GENERATED_MARK: &str = "generated by gleisdreieck (Bazel sync) - do not edit";
pub fn eclipse_project(name: &str) -> String;                           // javanature + bazel-* resource filter (verify-project-model §b)
pub struct EclipseOpts { pub jre_container: Option<String> /* "JavaSE-21" */, pub output_dir: String /* "bazel-ide-out" */ }
pub fn eclipse_classpath(m: &gd_sync::model::JvmModel, o: &EclipseOpts) -> String; // src (+test attr, excluding=), lib (+sourcepath), con, output
pub enum Ownership { Absent, Ours, User }
pub fn ownership(current: Option<&str>, last_written_hash: Option<u64>) -> Ownership; // fnv1a64 of last write
pub fn pyright_config(m: &gd_sync::model::PyModel, existing: Option<&str>, own: Ownership) -> Result<Option<String>, String>;
    // Absent/Ours → full file; User → None (caller offers merge); merge_pyright for explicit merge action
pub fn merge_pyright(existing: &str, m: &gd_sync::model::PyModel) -> Result<String, String>;
pub struct RecommendedSettings { pub excluded: Vec<String>, pub java_jdk: Option<String>, pub python_interpreter: Option<String>,
    pub go_packages_driver: Option<String>, pub gopls_directory_filters: Vec<String>, pub plugin_formatter: Option<(String, String)> }
pub fn settings_toml_patch(existing: Option<&str>, r: &RecommendedSettings) -> Result<String, String>;
    // toml_edit; preserves user keys/comments; merges arrays (dedup) instead of replacing; validates value types (verify-project-model §a.3)
pub fn gitignore_patch(existing: Option<&str>, entries: &[&str]) -> Option<String>;   // None if all present
pub struct CppCompile { pub file: String, pub args: Vec<String> }
pub fn compile_commands(actions: &[CppCompile], exec_root: &str) -> String;           // Later (A24)
```
Dependencies: `gd-core`, `gd-sync`, `toml_edit`, `serde_json`. Fixtures: golden outputs for the ws-multilang model, merge cases
(existing user settings with comments, existing `files.exclude`, invalid existing TOML → error, user-owned pyrightconfig).

#### 2.4.12 `gd-runtest` (WP10)

```rust
pub mod ids {
    pub const PREFIX: &str = "bz-";                                   // = runConfigTypes.matchConfigPrefix
    pub const ADHOC_TEST: &str = "bz-adhoc-test"; pub const ADHOC_RUN: &str = "bz-adhoc-run"; pub const ADHOC_BUILD: &str = "bz-adhoc-build";
    pub enum ConfigKind { Test, Run }
    pub fn config_id(kind: ConfigKind, label: &str) -> String;       // "bz-t-<hex16>" / "bz-r-<hex16>"; matches [a-z0-9][a-z0-9._-]{0,63}
    pub fn is_valid_id(id: &str) -> bool;
    pub fn bep_file_for(config_id: &str) -> String;                   // "bep-run-<hex16 of id>.json": one BEP file per config
}
pub mod detect {
    pub use gd_index::Lang;
    pub fn lang_for_path(path: &str) -> Lang;
    pub enum EntryKind { TestClass { fqcn: String }, TestMethod { fqcn: String, method: String }, GoTest { name: String },
        GoSubtest { path: Vec<String> }, PyTestFunc { class: Option<String>, func: String }, PyTestClass { class: String },
        Gtest { suite: String, name: Option<String>, kind: GtestKind }, Main,
        UnittestMethod { class: String, method: String }, UnittestClass { class: String } }   // WP10-1 (IFACE-CHANGES)
    pub enum GtestKind { Test, TestF, TestP, TypedTest, TypedTestP }  // WP10-1: selects the gtest filter form
    pub struct Entry { pub line: u32 /*0-based*/, pub kind: EntryKind }
    pub fn scan(lang: Lang, text: &str) -> Vec<Entry>;               // regex/line scanners (§4.5.2); gtest entries record
                                                                     // TEST/TEST_F/TEST_P/TYPED_TEST/TYPED_TEST_P
    /// HG `JvmEntryPointMatcher`: does `fqcn` (binary name) match the target's `test_class`/`main_class`, or — when unset —
    /// the class derived the rules_java way (`_java_segments`: java/, javatests/, src/main/java/, …, + target name) or the
    /// rules_kotlin way? `None` = cannot tell.
    pub fn entry_class_matches(t: &gd_index::TargetSummary, fqcn: &str) -> Option<bool>;
    /// Candidates for one gutter entry: targets answering `Some(true)` win; if none does, all are kept (HG). Python
    /// `Main` entries only in a target's `main_file` (HG `PythonBazelRunUtils.kt:33-81`).
    pub fn filter_candidates<'a>(cands: Vec<&'a gd_index::TargetSummary>, entry: &EntryKind, ws_rel_path: &str)
        -> Vec<&'a gd_index::TargetSummary>;
}
pub mod filter {
    pub struct FilterArgs { pub test_filter: Option<String>, pub test_args: Vec<String>, pub test_env: Vec<(String, String)> }
    /// hirschgarten-run-ui.md §4.3 with two corrections: Go anchors **each level** (`^TestX$/^sub$`, regex-escaped,
    /// spaces → `_`); gtest uses `*/Suite.Name/*` for TEST_P, `Suite/*.Name` for TYPED_TEST, `*/Suite/*.Name` for
    /// TYPED_TEST_P (CIDR patterns, joined with `:`).
    pub fn for_entry(lang: Lang, e: &detect::EntryKind, ws_rel_path: &str) -> FilterArgs;
    pub fn for_rerun(lang: Lang, failed: &[Vec<String>]) -> FilterArgs;  // A.b$|C.d$, ^A$|^B$, ^A$/^s$, Suite.T:Suite.U, pytest ids
    pub fn lang_env(lang: Lang) -> Vec<(String, String)>;            // Go: GO_TEST_WRAP_TESTV=1; Python: PYTEST_ADDOPTS junitxml (HG)
}
pub mod argv {
    pub enum Mode { Build, Test, Run, Coverage }
    pub enum TestOutput { All, Errors, Streamed, Summary }
    pub struct Request { pub mode: Mode, pub labels: Vec<String>, pub filter: filter::FilterArgs, pub bazel_flags: Vec<String>,
        pub program_args: Vec<String>,
        /// User env (run-config `env` param, HG `HasEnv`): run → client env of the process; test → `--test_env=K=V`;
        /// build → `--action_env=K=V` (HG warning: changes can invalidate Bazel caches).
        pub env: Vec<(String, String)>,
        pub bep_json: Option<String>, pub test_output: TestOutput, pub debug: Option<Debug>,
        pub version: Option<gd_core::BazelVersion> /* ≥ 7: test configs add --remote_download_regex for test.{log,xml,lcov} */ }
    pub enum Debug { JavaTest { port: u16 }, JavaBinary { port: u16 } }
    pub fn args(req: &Request, common: &gd_bazel_cli::Common) -> Vec<String>;  // canonical shape: [cmd, labels…, flags…, (-- program args)]
    /// Tests: removes every `--test_output=*`, never uses `--java_debug` (fixed port 5005, KnownFlags.kt:12285), and adds
    /// before any `--`: `--test_arg=--wrapper_script_flag=--debug=<p> --test_output=streamed --test_strategy=exclusive
    /// --test_timeout=9999 --nocache_test_results --test_sharding_strategy=disabled`.
    /// Binaries: inserts `--wrapper_script_flag=--debug=<p>` immediately after `--` (creating `--`), HG `JvmRunHandler.kt:120-130`.
    pub fn debug_patch(args: &[String], d: &Debug) -> Vec<String>;
}
pub mod configs {
    pub struct ConfigSpec { pub id: String, pub name: String, pub args: Vec<String>, pub test: bool, pub plugin_tests: bool }
    pub struct Prefs { pub max: usize, pub recent: Vec<String>, pub bep_dir: String, pub test_output: argv::TestOutput,
        pub version: Option<gd_core::BazelVersion> /* WP10-2: ≥ 7 → --remote_download_regex (table §4.4.1) */ }
    pub fn export(index: &gd_index::TargetIndex, common: &gd_bazel_cli::Common, prefs: &Prefs) -> Vec<ConfigSpec>;
        // each per-target config gets its own BEP file `<bep_dir>/ids::bep_file_for(id)` (static args, no slot sharing)
        // ad-hoc configs first, then recent, then tests/binaries by label; ≤ prefs.max; all ids valid (§4.4.1)
}
pub mod testtree {
    pub enum TestEvent { SuiteStarted { id: String, parent: Option<String>, name: String, location: Option<(String, u32)> },
        TestStarted { id: String, parent: Option<String>, name: String, location: Option<(String, u32)> },
        Passed { id: String, duration_ms: Option<u32> },
        Failed { id: String, duration_ms: Option<u32>, message: String, expected: Option<String>, actual: Option<String> },
        Skipped { id: String, reason: Option<String> }, Output { id: String, text: String } }
    /// `test_xml` answers from an in-memory map the plugin fills from the run's BEP (`BepModel::test_xml_locations`,
    /// read in the root's tick, §4.4.4), falling back to the `bazel-testlogs` path guess; it never reads BEP itself.
    pub trait TargetLookup { fn lang_of(&self, label: &str) -> Option<Lang>;
        fn test_xml(&mut self, label: &str, shard: u32, run: u32) -> Option<String /* XML text ≤ 1 MiB */>; // shard/run 1-based
        /// WP10-3 (defaulted, returns None): (abs path in the project root, 0-based line) of a node; suite None = target,
        /// case None = suite, Some("") suite = case below the target; hint = test.xml file/line (ws-rel, 1-based).
        fn location(&mut self, label: &str, suite: Option<&str>, case: Option<&str>, hint: Option<(&str, u32)>)
            -> Option<(String, u32)> { None } }
    pub struct TestStreamParser { /* partial line, current target block, emitted ids */ }
    impl TestStreamParser { pub fn new() -> Self;
        pub fn feed(&mut self, chunk: &str, lookup: &mut dyn TargetLookup) -> Vec<TestEvent>;  // parents always before children
        pub fn finish(&mut self, lookup: &mut dyn TargetLookup) -> Vec<TestEvent>; }
    pub fn select_tests(base_args: &[String], paths: &[Vec<String>], lang_of: &dyn Fn(&str) -> Option<Lang>) -> Option<Vec<String>>;
    pub mod text {                                                   // per-language console parsers → TestEvent
        pub trait TextParser { fn feed_line(&mut self, label: &str, line: &str) -> Vec<super::TestEvent>;
                               fn finish(&mut self, label: &str) -> Vec<super::TestEvent>; }
        pub fn parser_for(lang: super::super::detect::Lang) -> Box<dyn TextParser>; // go -v, gtest, junit4 text, pytest -v, unittest -v
    }
}
pub mod script {
    pub struct ExecutableInfo { pub cwd: String, pub env: Vec<(String, String)>, pub unset: Vec<String>, pub argv: Vec<String>, pub is_test: bool }
    pub fn parse_run_script(text: &str) -> Result<ExecutableInfo, String>;   // HG ExecutableInfo.fromBazelRunScript (bash form)
}
```
Dependencies: `gd-core`, `gd-label`, `gd-index`, `gd-bep` (console, junit, BEP test results), `gd-bazel-cli` (Common), `regex-lite`.
Test-tree ids (WP10): a case without a suite (a Go test without subtests) is `C:<label>::<case>` below `T:<label>`;
a Go test with subtests is the suite `S:<label>:TestX` with cases `sub`, `sub/deeper` (same shape as rules_go's XML).
Additive helpers (no frozen item removed): see `docs/IFACE-CHANGES.md` "WP10".
Fixtures: source snippets per language (`crates/gd-runtest/tests/data/src/*`), console transcripts of `bazel test
--test_output=all` for Java/Go/Python/C++ (recorded by WP12a), JUnit XML samples, `bazel run --script_path` outputs.

#### 2.4.13 `gd-engine` (WP11)

Host-agnostic orchestration. **All** side effects go through `HostIo`; the engine returns `Effect`s for UI. The plugin
implements `HostIo` with the SDK (§3.3); `tools/gd-cli` implements it with `std`.

```rust
pub type ProcId = u32;
pub struct Spawn { pub program: String, pub args: Vec<String>, pub env: Vec<(String, String)>,
                   pub lossless: Option<u32> /* Some(max total bytes ≤ 128 MiB): start_stream with backpressure (query
                                                stdout); None: host::start tail mode (build stderr; data may be dropped) */ }
pub enum Exit { Code(i32), Killed }
pub struct Chunk { pub stdout: String, pub stderr: String, pub exit: Option<Exit> }
pub enum IoError { Denied(String), NotFound(String), Invalid(String), Failed(String), Cancelled }
pub trait HostIo {
    fn now_ms(&self) -> u64;
    fn has_capability(&self, cap: &str) -> bool;
    fn trusted(&self, root: &str) -> bool;
    fn spawn(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError>;       // non-blocking; see Spawn::lossless
    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError>;                    // non-blocking, ≤ 1 MiB per stream
    fn kill(&mut self, id: ProcId) -> Result<(), IoError>;
    fn release(&mut self, id: ProcId);                                          // drop handle (frees one of 8 slots)
    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError>;
    fn project_exists(&mut self, root: &str, rel: &str) -> Result<bool, IoError>;
    fn write_project_file(&mut self, root: &str, rel: &str, text: &str) -> Result<(), IoError>;  // project.write
    /// Host cap: at most 10 000 results (`MAX_FIND`, `OI/crates/ide-plugin/src/wit_host.rs:385`). A result of exactly
    /// `FIND_CAP` means "truncated": callers mark their data partial and fall back to lazy per-directory probes.
    fn find_project_files(&mut self, root: &str, glob: &str, limit: u32) -> Result<Vec<String>, IoError>;
    fn read_external(&mut self, abs: &str) -> Result<String, IoError>;          // fs.read grant (Denied if none)
    fn stat_external(&mut self, abs: &str) -> Result<Option<u64>, IoError>;     // size; Denied if no grant
    fn data_dir(&mut self) -> Result<String, IoError>;                         // fs::plugin_dir()
    fn read_data(&mut self, name: &str) -> Result<Option<String>, IoError>;     // flat names only (no mkdir)
    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError>;
    fn storage_get(&mut self, key: &str) -> Option<String>;
    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError>;
}
pub const FIND_CAP: u32 = 10_000;
pub mod persist {                                     // the ONLY place data-dir names and storage keys are spelled
    pub mod names { pub fn snap(h: &str, n: u32) -> String; pub fn index(h: &str) -> String; pub fn runconfigs(h: &str) -> String;
                    pub fn bep(h: &str, slot: u8) -> String; pub fn probe_bep(h: &str) -> String;
                    pub fn targets(h: &str) -> String; pub fn query(h: &str) -> String; }   // Appendix A
    pub mod keys { pub fn meta(h: &str) -> String; pub fn recent(h: &str) -> String; pub fn pv(h: &str) -> String; }
    pub fn root_hash(root: &str) -> String;           // hex16(fnv1a64(root))
}
pub struct Settings { pub program: String, pub sync_on_open: String, pub info_source: String, pub build_on_sync: bool,
    pub auto_sync: String, pub write_eclipse: bool, pub write_pyright: bool, pub test_output: String,
    pub extra_flags: Vec<String>, pub java_debug_port: u16, pub max_run_configs: usize, pub project_view_file: String,
    pub file_notes: bool }                                                     // mirrors §3.9; **per root** (§3.3)
impl Default for Settings { /* exactly the §3.9 defaults ("auto", "ifNeeded", "auto", false, "notify", true, true,
                               "all", [], 5005, 300, "", true) — not derived */ }
pub type JobId = u64;
pub enum JobKind { QuickSync, Sync, PartialSync, Build, Command, Gazelle, ModelWrite }
pub enum Request { QuickSync, Sync { build: bool }, SyncPatterns { patterns: Vec<String>, build: bool },
    Build { patterns: Vec<String>, title: String },
    /// Any other Bazel command run as a plugin job (Run Anything `query`, the `start_run` fallback `test`/`run`):
    /// argv verbatim after the program; output to `channel`; `diagnostics` = feed the stream parser (DiagSet::Build).
    /// Tool tag, UI flags and BEP are added by the engine only for `Build` and syncs.
    Command { args: Vec<String>, title: String, channel: String, diagnostics: bool },
    Cancel(JobId), WriteModel, ApplyIdeSettings, AddGitignore }
pub enum Level { Info, Warning, Error }
pub struct UiAction { pub label: String, pub command: String, pub arg: Option<String> }
pub enum DiagSet { Sync, Build }
pub struct FileDiags { pub path: String /*abs*/, pub diags: Vec<gd_bep::diagnostics::BuildDiag> }
#[derive(serde::Serialize)]       // Effect and all its parts: goldens compare serialised JSONL text (no Deserialize needed)
pub enum Effect {
    Notify { root: Option<String>, level: Level, title: String, body: String, actions: Vec<UiAction> },
    Status { root: String, text: String, tooltip: String },   // state is in the text; SDK StatusItem has no busy/error
    Output { channel: &'static str /* "Bazel" | "Bazel Build" */, text: String },
    Diagnostics { root: String, set: DiagSet, files: Vec<FileDiags>, replace: bool },
    IndexChanged { root: String },
    RunConfigsChanged { root: String },
    FileNotes { root: String, unsynced: Vec<String> /*abs*/ },
    JobFinished { root: String, job: JobId, kind: JobKind, ok: bool },
}
/// Per root. `next_tick_ms`: None = no timer needed for this root; 250 while lossless output is pending (drain).
pub struct Tick { pub effects: Vec<Effect>, pub next_tick_ms: Option<u32> }
#[derive(Default)]
pub struct Engine { /* projects, per-root job queue (one bazel command at a time per workspace), caches */ }
impl Engine {
    pub fn new() -> Self;
    /// Cheap, spawn-free: reads `meta` and `index-<h>.json` for one root in slices (warm-up, §3.6). Returns true when done.
    pub fn preload(&mut self, io: &mut dyn HostIo, root: &str, budget_ms: u32) -> bool;
    /// Called once the root is "adopted" (first call from its window, §3.6): detect, maybe auto-sync.
    pub fn open_project(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings) -> Tick;
    /// Kills and releases this root's processes explicitly (they may not be bound to the closing window).
    pub fn close_project(&mut self, io: &mut dyn HostIo, root: &str) -> Tick;
    pub fn submit(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings, r: Request) -> Result<(JobId, Tick), String>;
    /// Advances **only this root's** jobs (spawn, poll, parse, persist); ≤ ~200 ms CPU per call (time-sliced via
    /// `now_ms`). Within the slice it loops `poll` while full 1 MiB chunks come back (lossless drain).
    pub fn tick(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings) -> Tick;
    pub fn files_changed(&mut self, io: &mut dyn HostIo, root: &str, s: &Settings, abs_paths: &[String]) -> Tick;
    pub fn project(&self, root: &str) -> Option<&ProjectState>;
    pub fn busy(&self, root: &str) -> bool;                                       // a Bazel job is queued or running
    pub fn recover(&mut self, io: &mut dyn HostIo, root: &str) -> Tick;           // interrupted job (meta) → notify
    /// WP11c (additive): the exact `+`/`-` line diff `ApplyIdeSettings` would make to `.openidea/settings.toml`, for
    /// the plugin's `host::confirm`; `Ok(None)` = nothing to change, `Err` = not patchable (nothing would be written).
    pub fn ide_settings_preview(&self, io: &mut dyn HostIo, root: &str) -> Result<Option<String>, String>;
    /// WP11c (additive): rewrites `runconfigs-<h>.json` from the in-memory index when settings / MRU / view changed
    /// it (call after `settings-changed` and MRU updates); `RunConfigsChanged` only when the file changed.
    pub fn refresh_run_configs(&self, io: &mut dyn HostIo, root: &str, s: &Settings) -> Tick;
}
pub struct ProjectState { pub root: String, pub workspace_root: Option<String>, pub info: Option<gd_bazel_cli::BazelInfo>,
    pub view: Option<gd_projectview::LoadedView>, pub index: gd_index::TargetIndex,
    pub repo_mapping: gd_label::RepoMapping, pub status: SyncStatus, pub active_job: Option<(JobId, JobKind)>,
    pub last_bep_dir: String }
pub enum SyncStatus { NeverSynced, Syncing, Synced { at_ms: u64, partial: bool }, OutOfDate, Failed(String) }
pub mod fake {                                       // feature "fake" (dev-dependency of gd-engine tests and plugin tests)
    /// Replays transcripts in the normative format of §6.7 (argv prefix → chunks, exit, files the process writes);
    /// stepped clock (`now_ms` += 500 per tick); in-memory project/data files; capability and trust toggles.
    pub struct FakeIo { /* … */ }
    impl FakeIo { pub fn from_transcripts(dir: &str) -> Self; }
    impl super::HostIo for FakeIo { /* … */ }
}
```
Dependencies: all non-editor crates. Fixtures: `FakeIo` transcripts from `fixtures/recorded/bazel-<ver>/<ws>/transcripts/`
(§6.7) plus hand-written ones; golden effect sequences (JSONL, normalised: durations → `<T>`, paths → `$WORKSPACE`/
`$OUTPUT_BASE`/`$DATA`) for: first open (no snapshot), full sync success, sync with partial failure (exit 1 with infos),
fatal failure keeping previous snapshot, cancelled sync, partial sync merge, build with compiler errors, missing
capabilities. Memory acceptance as in §2.4.10 for a whole synthetic 50 000-target sync through FakeIo.

#### 2.4.14 `tools/gd-cli` (WP12b) and `tools/xtask` (WP0 dispatcher; WP3/WP5 subcommands)

`gd-cli` (native only, WP12b): `StdHostIo` (std::process with reader threads feeding buffers for `poll`, std::fs, a JSON
file for storage, a temp data dir) + a loop calling `Engine::tick(root)` with real sleeps.
Commands: `gd-cli sync <ws> [--build] [--info-source auto|outputBase|query] --out <dir>` (writes snapshot,
index, generated model files and a normalised `effects.jsonl`), `gd-cli build <ws> <patterns…>`, `gd-cli runconfigs <ws>`,
`gd-cli testparse <transcript> [--xml-dir d]`, `gd-cli record <ws> --bazel <ver>` (stage-2 recording into
`fixtures/recorded/bazel-<ver>/<ws>/stage2/`, §6.7 — a subdirectory so the stage-1 files other packages' tests read stay
untouched; it adds `session.json` (requests after the first open) and `effects.jsonl`, and gd-cli's tests replay it
through FakeIo). WP12b additions (IFACE-CHANGES "WP12b"): common flags `--state <dir>` (reuse plugin state across
invocations), `--bazel-bin`, `--startup <opt>`, `--grant/--revoke <cap>`, `--setting key=value`, `--timeout`,
`--cancel-after <ms>`, `--untrusted`, `--verbose`, `--any-bazel` (the pinned version must otherwise be ≥ 7, D11);
`sync` writes `effects.jsonl` in a stable e2e form (engine log lines instead of Bazel's console, statuses without
progress counters) plus `effects-all.jsonl`, `bazel.log`, `index.json`, `runconfigs.json`, `snapshot.json`,
`meta.json`, `files/<rel>.golden`, `aspect.txt`. `scripts/e2e.sh` runs on a scratch copy (`/tmp/gd-e2e/e2e/<ws>`, its
`.e2e.bazelrc` is written there, not into `fixtures/<ws>/`), goldens in `fixtures/<ws>/expected/<scenario>/`.
`xtask` (dispatcher by WP0; one file per subcommand, each owned by its WP): `gen-builtins` (WP3), `gen-flags`,
`gen-pv-docs` (WP5), `check-third-party` (WP0; verifies copied files against PROVENANCE hashes, run by `scripts/check.sh`).

---

## 3. Plugin crate architecture (`plugin/`, crate `gleisdreieck`)

### 3.1 Module layout

```
plugin/src/
├── lib.rs            # mod declarations; static EXPORTED_KINDS list shared with the manifest lint test
├── exports.rs        # FROZEN after WP0 (integrator only): `register_plugin!` and EVERY SDK trait impl of §3.12 as
│                     #   one-line delegations, e.g. `fn gutter_actions(&mut self, d) -> … { run::gutter::actions(self, d) }`,
│                     #   `fn format(..) { editor::format::format(self, ..) }`. Sub-packages implement free functions only.
├── state.rs          # FROZEN struct (WP0): Gleisdreieck fields (§3.3); each field's type is owned by its module's package
├── hostio.rs         # SdkHostIo: impl gd_engine::HostIo over openidea_plugin::host (§3.4)
├── effects.rs        # apply gd_engine::Effect → notifications, window status items, badge, output, diagnostics, views, notes
├── commands.rs       # FROZEN prefix router (WP0): run.*|gutter|save-run-config|test-*|run-*|target-actions → run::commands;
│                     #   view.*|status-menu|copy-label|jump-to-build|open-label → ui::commands; pv-*|new-package →
│                     #   editor::commands; everything else (sync*, build*, write-model, …) → 13c's own handlers
├── events.rs         # FROZEN router (WP0): Timer("gd.tick.<h>"|"gd.warm") → 13c; Timer("gd.ra") → run::anything::on_timer;
│                     #   FilesChanged → editor::on_files_changed then 13c; EditorFocused → ui::status::on_editor_focused;
│                     #   run-* → run::launch; SettingsChanged/ProjectClosed/ProjectTreeExpanded → 13c (adoption, §3.6)
├── convert.rs        # TextRange/LineIndex ⇄ SDK Range/Position; Diag→Diagnostic; Candidate→CompletionItem; HlKind→Token
├── doccache.rs       # (path, version) → Rc<(text, Parse, Analysis, LineIndex, highlights)>, LRU 64
├── world.rs          # SdkWorld: impl gd_starlark_sema::World (BUILD index, parsed-file cache, target index); documents
│                     #   which questions are answered from caches (and return "unknown" on a miss) vs. the host
├── buildindex.rs     # plugin-owned package/BUILD index (quick-sync packages + find_files + files-changed)
├── editor/
│   ├── mod.rs        # on_files_changed, commands
│   ├── starlark.rs   # starlark functions behind the trait delegations (syntax, providers, hover, diagnostics,
│   │                 # semantic tokens, language features, rename, injections, indexer)
│   ├── projectview.rs, bazelrc.rs, bazelversion.rs
│   └── format.rs     # buildifier
├── run/
│   ├── commands.rs   # run-related commands
│   ├── configs.rs    # ExecutionConfigurations export (cached file in plugin-dir)
│   ├── tests.rs      # TestResults (TestStreamParser per config id), select_tests, BEP test.xml map
│   ├── prepare.rs    # "run.prepare" command (runConfigTypes.prepareCommand)
│   ├── gutter.rs     # gutter_actions for starlark + source languages, "gutter" command
│   ├── anything.rs   # RunAnything (+ timer path / fallback, const RA_VIA_TIMER) and RunConfigurationCompletion
│   └── launch.rs     # start_run helpers (adhoc vs per-target config), pending-run bookkeeping
└── ui/
    ├── commands.rs   # view/status/label commands
    ├── targets.rs    # Views (tree) + Details for "targets"
    ├── status.rs     # window status items "bazel" and "bazel-file", view badge
    ├── search.rs     # SearchProvider "targets"
    └── mcp.rs        # McpProvider
```
Ownership: 13c owns `lib.rs`, `exports.rs`, `state.rs`, `commands.rs`, `events.rs` after WP0 wrote them; any change to the
frozen parts goes through the integrator. 13a-1/13a-2 own `editor/**` and the editor files above; 13b owns `run/**` and `ui/**`.

### 3.2 Call model and budget rules (from verify-process-fs §3, verify-run-test-ui §1–§9)

| Entry point | Budget | Window? | Rule |
|---|---|---|---|
| `activate` | 5 s | **no** (`Invocation::default()`, `OI/crates/ide-plugin/src/runtime.rs:2385-2396`) | subscribe, read storage meta, arm `gd.warm`; nothing else (§3.6) |
| commands / event batches / **timer ticks** | 5 s | commands/events: the invoking window; timers: the window of the call that armed them (`api.rs:3864-3876`) | never block on bazel; ≤ ~200 ms of CPU work per call, then return |
| inside `begin_task` | 60 s renewed by `report` | — | only for user-visible, bounded work (e.g. writing model files); tasks end when the call returns |
| syntax-provider, providers, `test-results.parse`, gutter actions | 50 ms soft / **500 ms hard** | no | answer from caches; never spawn; ≤ 2 small `project.read_file` calls; native budget ≤ 10 ms (wasm is 3–5× slower) |
| formatting, rename, code-action resolve, `select_tests` | 5 s | rename/resolve: may prompt | buildifier = one blocking `run_process` |
| `execution_configurations` export | 2 s, **no window**, trusted only | no | read `runconfigs-<h>.json` (`persist::names::runconfigs`) from plugin-dir or memory; never query bazel |
| search provider | 2 s | no | in-memory index |
| Run Anything `suggest` / run-config completion | 300 ms | no | in-memory index |
| MCP tool calls | 5 s, non-interactive | no | read-only tools; `bazel --noblock_for_lock query` blocking with ~4 s timeout |
| idle reclaim | 300 s without calls | — | an active job keeps its root's 500 ms timer → never reclaimed mid-job |
| **resource limits** (all calls, `OI/crates/ide-plugin/src/types.rs:621-631`) | 256 MiB linear memory; 5·10⁹ fuel per call; growth failure traps | — | a trap, a hard-limit interrupt or a panic **rebuilds the instance, dropping every `Child` handle (= killing all Bazel jobs)** and counts toward the 3-failure limit |

Consequences baked into the design:
1. **One synchronous instance**: a slow provider delays everything — and a provider call over 500 ms kills running jobs.
   Every editor path is O(document) + cached lookups; parse/highlights are cached per document version.
2. **All Bazel runs are jobs** driven by `gd_engine::Engine::tick(root)` from that root's own timer `gd.tick.<h>` (§3.4).
3. **Warm-up is time-sliced**: `activate` only arms `gd.warm`; index, `BuildIndex` and builtins are loaded in the first
   warm-up ticks (≤ 200 ms each; the builtins load is one indivisible step of ≤ 150 ms native). Providers called earlier answer without builtins/index (no diagnostics that need them).
4. **No panics anywhere**: workspace clippy lints (§2.2) deny `unwrap`/`expect`/`panic`/`todo`/indexing/string slicing in
   non-test code of **every** crate linked into the wasm; mutation tests cover every parser (§6.1).
5. **Memory**: nothing holds a whole sync in memory: info files are reduced one by one (`gd_sync::reduce`), query
   output is consumed line by line, snapshot shards are written one per tick, BEP is decoded event by event.

### 3.3 State

```rust
#[derive(Default)]
pub struct Gleisdreieck {
    engine: gd_engine::Engine,                        // per-project sync/index/jobs (impl Default)
    roots: std::collections::BTreeMap<String, ProjectUi>, // per root, see below
    global_settings: gd_engine::Settings,             // client-less fallback (impl Default with §3.9 values)
    caps: CapSet,                                     // from Context::capabilities at activate
    warm: Warmup,                                     // remaining warm-up steps (roots to preload, builtins)
    docs: doccache::DocCache,                         // parsed open documents (13a)
    world_cache: world::WorldCache,                   // parsed BUILD/.bzl files (LRU 256, invalidated by files-changed) (13a)
    build_index: buildindex::BuildIndex,              // per root: package dirs + BUILD file paths (13a)
    builtins_version: Option<&'static str>,
    ui: ui::targets::TreeState,                       // expanded keys, filter (All|Runnable|Testable), per view (13b)
    tests: std::collections::HashMap<String, gd_runtest::testtree::TestStreamParser>, // key = config id (13b)
    test_xml: run::tests::XmlMap,                     // (config id, label, shard, run) → abs test.xml from the run's BEP (13b)
    pending: run::launch::Pending,                    // op-id ↔ (root, labels, filter, bep path), Run Anything line (13b)
    exported: run::configs::Exported,                 // ids last returned by the export, per root (13b)
    published: std::collections::BTreeMap<(String, u8), Vec<String>>, // (root, DiagSet) → paths we published (to clear)
}
#[derive(Default)]
pub struct ProjectUi {
    settings: gd_engine::Settings,   // read with settings.get in a call invoked from this root's window (project over
                                     // global resolves from the call's workspace_root, wit_host.rs:2742-2744)
    adopted: bool,                   // a call from this root's window has been seen (§3.6)
    tick_armed: bool,                // gd.tick.<h> pending
    status: Option<(String, String)>,// last Status effect not yet shown (applied at the next window-bound call)
}
```
Per-project data lives inside `Engine` (`ProjectState`). Caches are invalidation-driven:

| Cache | Key | Invalidated by |
|---|---|---|
| `DocCache` | (path, document version) | new version; LRU 64 |
| `WorldCache` (other files' parses) | abs path | `files-changed` for that path; LRU 256 |
| `BuildIndex` | root | `files-changed` create/remove of `BUILD`/`BUILD.bazel`; full rebuild on `OutOfDate` |
| `TargetIndex` | root | engine `IndexChanged` effect |
| builtins | version string | never (static) |
| glob results | (package dir, spec hash) | `files-changed` under that dir |

`BuildIndex` sources, in order: `TargetIndex::packages()` (quick-sync query; primary), then
`find_files("**/BUILD", 10000)` and `find_files("**/BUILD.bazel", 10000)` (two globs — `**/BUILD*` would also match
`BUILD.md`). A result of exactly `FIND_CAP` marks the index **partial**: `World`/`Vfs` answers for directories not in
the index become *unknown* and fall back to lazy per-directory `Project::exists` probes (≤ 2 per provider call).

### 3.4 Process orchestration

`SdkHostIo` maps the trait onto the SDK:

| `HostIo` | SDK |
|---|---|
| `spawn` | `lossless: None` → `host::start(&cmd, Some(&project))` (**tail mode**: keeps the last 1 MiB unread, no lifetime cap); `lossless: Some(n)` → `host::start_stream(&cmd, Some(&project), Some(ProcessOptions{max_output_bytes: Some(n), buffer_bytes: Some(4 << 20)}))` (backpressure; child killed above `n`) |
| `poll` | `child.poll(1 << 20)`; status `-1` → `Exit::Killed` |
| `kill` / `release` | `child.kill()` / drop the `Child` (frees one of the 8 handle slots) |
| `read_project_file` / `write_project_file` / `project_exists` / `find_project_files` | `Project::{read_file, write_file, exists, find_files}` (`find_files` capped at 10 000) |
| `read_external` / `stat_external` | `host::fs::{read_file, stat}` (Denied without `fs.read:` grant) |
| `data_dir` / `read_data` / `write_data` | `host::fs::{plugin_dir, read_file, write_file}` with flat names |
| `storage_*` | `host::storage::{get, set}` |
| `trusted` | probe: a failed `start` with `Denied`/`Invalid("…Restricted…")` marks the root untrusted [U-5] |

**Window binding (normative).** The host binds every timer and every process to the window of the call that created
it: setting a timer id again replaces it (timers are per plugin, keyed by id, ≤ 16 pending), a window's project close
drops its timers, and closing a window kills the processes it spawned (`OI/crates/ide-host/src/plugins/api.rs:3864-3876,
3928-3937, 1085-1105`; `mod.rs:2140-2150`). Therefore:
- One timer **per root**: `gd.tick.<h>` (`<h>` = `persist::root_hash(root)`; ≤ 4 roots supported → ≤ 4 + `gd.warm` +
  `gd.ra` timers).
- `gd.tick.<h>` is armed **only** from a call whose `host::invoking_project()` is that root (a command, event or view
  event from its window, or that root's own tick). `Engine::tick(root)` is called only from `Timer("gd.tick.<h>")`, so
  every process of a root is spawned in, and bound to, that root's window.
- Any event from a root's window while `engine.busy(root)` and `!tick_armed` re-arms it (self-healing).
- `ProjectClosed(root)` → `engine.close_project` kills and releases that root's handles explicitly; `cancel_schedule`.
- Window-only APIs (`set_window_status_item_menu`, `set_view_badge`, `start_run`, notifications with actions) are used
  only in window-bound calls; `Status` effects produced elsewhere are kept in `ProjectUi.status` and shown at the next
  window-bound call of that root.

Tick loop (in `events.rs` → 13c):
```
on Event::Timer("gd.tick.<h>") (root r = root of <h>):
    ui.tick_armed = false
    s = ui.settings (re-read via settings.get in this call: it is window-bound)
    tick = engine.tick(&mut io, r, &s)
    effects::apply(r, tick.effects)                         // window-bound: status item, badge, notifications
    if let Some(ms) = tick.next_tick_ms { host::schedule("gd.tick.<h>", max(ms, 250)); ui.tick_armed = true }
on any command/event invoked from root r's window:
    adopt(r) if !adopted (§3.6); if engine.busy(r) && !tick_armed { schedule("gd.tick.<h>", 250) }
```
Engine job rules (normative for WP11):
- **One Bazel command at a time per workspace** (the Bazel server serialises anyway); a FIFO queue per root. Jobs of
  different roots run concurrently (≤ 4 children total; 8 is the hard host limit, counting unreleased handles).
- Each tick: loop `poll` while a full 1 MiB chunk comes back and the ≈ 200 ms slice allows (a single poll per 500 ms
  would cap draining at ≈ 2 MiB/s and stall bazel on the 4 MiB pipe); `next_tick_ms = 250` while output is pending.
- Each poll: append stderr to the `Bazel` output channel (prefixed once by `$ bazel <argv>`), feed
  `gd_bep::progress` → status text `"Bazel: <phase> 1,234/5,678"`, feed `gd_bep::diagnostics::StreamParser` for build jobs,
  detect `BUSY_LOCK_MARKERS` → status "Bazel: waiting for another command".
- BEP JSON is read from plugin-dir only (a) every 2 s while running if `stat` size grew, and (b) once after exit.
  Files > 16 MiB cannot be read (verify-process-fs §3.5): the engine then falls back to stderr-only diagnostics and, for
  sync, to sharded re-runs (Later) — it reports `Partial` with a warning.
- Timeouts: none for bazel itself (builds are long); the user cancels via the status menu (`sync-cancel`) → `kill()`
  (SIGKILL to the client's process group). The Bazel server survives but **keeps executing the killed command to
  completion** (it cannot be cancelled from the plugin: no SIGINT in the host API) [U-6, WP0.5 PARTIAL]. The next job
  of that workspace then waits for the server lock and prints `Another command (pid=N) is running. Waiting for it to
  complete on the server (server_pid=M)...` (matched by `BUSY_LOCK_MARKERS`) → status "Bazel: waiting for another
  command". That wait is expected, not a hang: no watchdog, no failure notification. After a cancel the status
  tooltip says that the Bazel server may still finish the cancelled command first.
- Exit 39 (remote cache eviction) → the job is retried once.
- Data-dir file names are flat and **reused** (there is no delete API), always built with `gd_engine::persist::names`:
  `bep-<h>-<slot>.json` (slot 0..3 round-robin), `bep-probe-<h>.json`, `targets-<h>.txt`, `query-<h>.txt`.

### 3.5 Persistence

| What | Where (`persist::names` / `persist::keys`) | Format / size |
|---|---|---|
| Sync snapshot | `fs::plugin_dir()/snap-<h>-<n>.json` (file set 0) or `snap-<h>-b<n>.json` (file set 1), n = 0.. | `gd_sync::snapshot::ShardWriter` (≤ 8 MiB each, one per tick); count and file set stored in meta |
| Target index (editor/run fast path) | file set 0: `index-<h>.json`, then `index-<h>-<n>.json`; file set 1: `index-<h>-b<n>.json` | `TargetIndex` serde split into parts of ≤ 8 MiB (`persist::index_parts`; each part is a `TargetIndex` JSON with a slice of `targets`/`deps`); part count stored in meta (0 in older records = the single file `index-<h>.json`) |
| Exported run configurations | `runconfigs-<h>.json` | `Vec<ConfigSpec>` ≤ 4 MiB (written by the engine, read by 13b) |
| Project meta | `storage` key `v1/p/<h>/meta` | JSON: `{root, last_sync_ms, outcome, bazel_release, snapshot_shards, written: {path: fnv hash}, onboarding: {…}, job_in_progress?}` |
| Recent targets | `storage` key `v1/p/<h>/recent` | up to 50 labels (MRU); written by 13b, read by the engine for `configs::Prefs.recent` |
| Project-view override | `storage` key `v1/p/<h>/pv` | project-relative path |
| Published build diagnostics | `storage` key `v1/p/<h>/diags` | JSON `{root, sets: [path → diagnostics] per DiagSet}`; written by the plugin when it changes, deleted when empty / on close; read by a re-instantiated plugin to clear them |
| "Not in Bazel sync" notes | `storage` key `v1/p/<h>/notes` | JSON `{root, files}` (≤ the plugin's note cap); same lifecycle as `diags` |

Write order at sync end: shards → index → runconfigs → meta (meta last = commit point). On load, a meta whose shard count
does not match existing files, or whose snapshot version is not 2, is treated as "never synced".
The host refuses plugin-dir reads and writes over 16 MiB (`sandbox::MAX_READ_BYTES`/`MAX_WRITE_BYTES`), hence the index
parts (a 50 000-target index is ≈ 33 MiB of JSON). A commit writes its shards and index parts into the file set the
committed meta does **not** use (`SnapshotCommit::for_meta`); only the meta write switches `meta.slot`. A cancel, crash or
write error before that point leaves the previous commit intact and consistent. The quick sync's index (§4.2.1 step 4)
goes to that uncommitted file set as well.

### 3.6 Activation and events

```toml
activation = ["on-startup-finished", "on-view:targets", "on-language:starlark",
              "on-language:bazelproject", "on-language:bazelrc"]
```
`activate(ctx)` (no window, 5 s budget — do almost nothing):
1. `caps = ctx.capabilities`; `global_settings` from `settings.get` (global values only in this call).
2. `host::subscribe_paths_with_options("files-changed", ["**/BUILD", "**/BUILD.bazel", "**/*.bzl", "MODULE.bazel",
   "**/*.MODULE.bazel", "MODULE.bazel.lock", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod", "REPO.bazel",
   "**/*.bazelproject", "**/.bazelrc", "**/*.bazelrc", ".bazelversion", ".bazeliskrc", ".bazelignore"], debounce 500 ms)`.
3. `host::subscribe` `EditorFocused`, `SettingsChanged`, `ProjectClosed`, `RunStarted`, `RunExited`,
   `ProjectTreeExpanded` (delivered per window, also for folders already expanded at subscription [U-24]); `RunOutput`
   if `run.output` granted.
4. `host::set_console_links(&events::console_links())` (label rules → `open-label` / `copy-label`, Appendix A).
5. `host::schedule("gd.warm", 50)` (client-less timer; it never spawns and never touches window APIs).

**Warm-up** (`Timer("gd.warm")`, ≤ 200 ms per tick, re-armed until done): for each `host::projects()` root with a
workspace marker: `engine.preload` (meta + `index-<h>.json` in slices), `BuildIndex` from the index's packages (then the
two `find_files` globs), then `builtins(select_version(editor_version))`. Then `engine.recover(root)` notifications are
queued for adoption.

**Adoption** of a root = the first command, event or view event whose `host::invoking_project()` is that root
(`ProjectTreeExpanded` and `EditorFocused` normally arrive right after startup; any user action also counts): read that
root's `ProjectUi.settings` (project-over-global resolution only works in calls from its window), then
`engine.open_project(root, settings)` (detection, status item, onboarding, `syncOnOpen`), apply effects, arm
`gd.tick.<h>` if needed. Until adoption, no Bazel process runs for that root. [U-14]

Event handling (`events.rs` router):
| Event | Action |
|---|---|
| `Timer("gd.warm")` | warm-up step (above) |
| `Timer("gd.tick.<h>")` | engine tick for that root (§3.4) |
| `Timer("gd.ra")` | Run Anything deferred start (§4.4.6) |
| `FilesChanged` | invalidate caches (13a); `engine.files_changed` for the root containing the paths (status OutOfDate / auto partial sync per setting); a job it queues starts at that root's next window-bound call if this call is not bound to that root's window |
| `EditorFocused(Some(path))` | adoption; update `bazel-file` window status item from `TargetIndex::targets_for_file` |
| `Other{kind:"project-tree-expanded"}` | adoption only |
| `Other{kind:"settings-changed"}` | re-read settings of the invoking root (and `global_settings`) |
| `ProjectClosed(root)` | `engine.close_project` (kills and releases that root's jobs), `cancel_schedule("gd.tick.<h>")`, drop `ProjectUi` |
| `RunStarted` / `RunExited` | pending-run bookkeeping; while a `bz-*` run of root r is live, its tick reads that run's BEP every 2 s for test.xml locations; after exit, read it once more for diagnostics |
| `Other{kind:"run-output"}` | for runs of our configs: feed compiler-diagnostic stream parser → `Diagnostics{set: Build}` |

### 3.7 Capabilities

| Capability | Req/opt | Used for | Without it |
|---|---|---|---|
| `project.read` | required | everything in the project | — |
| `events` | required | files-changed, editor-focused, settings, timers do not need it | — |
| `storage` | required | meta, recent targets | — |
| `process:bazel` | optional | all Bazel jobs, run configs (program `bazel`) | use `process:bazelisk`; if neither: editor features only |
| `process:bazelisk` | optional | same, program `bazelisk` | — |
| `process:buildifier` | optional | formatting | formatting returns an error notice once |
| `project.write` | optional (high) | `.bazelbsp/` aspect + project view, `.project/.classpath`, `pyrightconfig.json`, settings.toml (on request), `.gitignore` (on request), BUILD edits from actions | query-only sync; no model files |
| `fs.read:~/.cache/bazel` | optional (high) | Linux default output base: info files, action stderr, test.xml, LCOV | query-only sync (info source `query`); console-only diagnostics/tests |
| `fs.read:/private/var/tmp` | optional (high) | macOS default output base (same) | same |
| `run.output` | optional (medium) | diagnostics from Run-window builds/tests | no editor problems from Run-window runs |
| `clipboard` | optional (medium) | Copy Target Label | label shown in a notification instead |
| `editor.read` | optional (medium) | target under the caret for `copy-label`, `target-actions`, `build-file`, `jump-to-build` from `editor.context` (`TextEditor::selections`/`document`, `SDK/src/host.rs:2270-2278`) | act on all targets of the file / its owning targets, and say so in the picker title |
| `lsp:jdtls` | optional (high) | `java/projectConfigurationUpdate` nudge after `.classpath` writes | rely on jdtls file watching |

Derived automatically (do not list): none (no language servers / debuggers in our language TOMLs).
Reasons (`[capabilities.reasons]`, ≤ 500 chars each) are in §3.8. Missing-grant UX: one notification per project and
capability class with action **Grant access** → command `open-permissions` → `host::open_permissions()`.

### 3.8 `plugin/plugin.toml` (normative)

```toml
id = "gleisdreieck.bazel"
name = "Bazel (gleisdreieck)"
version = "0.1.0"
description = "Bazel for OpenIDEA: project sync with the IntelliJ aspect, targets tool window, run/test/debug with a test tree, gutters, build problems, and Starlark/.bazelproject/.bazelrc/.bazelversion editing. A port of JetBrains' hirschgarten."
authors = ["gleisdreieck contributors"]
license = "Apache-2.0"
categories = ["languages", "frameworks", "tools"]
icon = "icons/bazel.svg"
engines.openidea = "^1.21"
wasm = "dist/plugin.wasm"
activation = ["on-startup-finished", "on-view:targets", "on-language:starlark", "on-language:bazelproject", "on-language:bazelrc"]

[capabilities]
required = ["project.read", "events", "storage"]
optional = ["process:bazel", "process:bazelisk", "process:buildifier", "project.write",
            "fs.read:~/.cache/bazel", "fs.read:/private/var/tmp", "run.output", "clipboard", "editor.read", "lsp:jdtls"]

[capabilities.reasons]
"process:bazel" = "Runs bazel (info, query, mod, build, test, run) for project sync, builds and run configurations."
"process:bazelisk" = "Same as bazel, when you use bazelisk as the launcher."
"process:buildifier" = "Formats BUILD, .bzl and MODULE.bazel files with buildifier (Reformat Code, after selecting the plugin formatter)."
"project.write" = "Writes the IntelliJ aspect into .bazelbsp/, the default project view, and Java/Python language-server files (.project, .classpath, pyrightconfig.json). Other files only when you click an action."
"fs.read:~/.cache/bazel" = "Reads sync results, test reports and compiler messages from Bazel's default output directory on Linux."
"fs.read:/private/var/tmp" = "Reads sync results, test reports and compiler messages from Bazel's default output directory on macOS."
"run.output" = "Turns compiler errors printed by Bazel runs in the Run window into editor problems."
"clipboard" = "Copies Bazel target labels."
"editor.read" = "Finds the Bazel target under the caret for Copy Label, Jump to BUILD and Build/Target actions."
"lsp:jdtls" = "Asks the Java language server to reload the generated .classpath after a sync."

# ---------------- languages ----------------
[[contributes.languages]]
path = "languages/starlark.toml"
[[contributes.languages]]
path = "languages/bazelrc.toml"
[[contributes.languages]]
path = "languages/bazelproject.toml"
[[contributes.languages]]
path = "languages/bazelversion.toml"

# Declare ONLY kinds that are exported (verify-starlark-plumbing §3.1).
[[contributes.providers]]
kinds = ["completion", "definition", "code-actions", "hover", "diagnostics", "semantic-tokens", "formatting",
         "signature-help", "document-links", "document-highlights", "selection-ranges", "gutter-actions", "rename", "injections"]
languages = ["starlark"]
[[contributes.providers]]
kinds = ["completion", "definition", "code-actions", "hover", "diagnostics", "document-links"]
languages = ["bazelproject", "bazelrc"]
[[contributes.providers]]
kinds = ["diagnostics", "completion"]
languages = ["bazelversion"]
[[contributes.providers]]
kinds = ["gutter-actions"]
languages = ["java", "kotlin", "python", "go", "cpp", "c", "scala"]

[[contributes.documentIndexers]]
extensions = ["bzl", "bazel", "bzlmod", "star"]

[[contributes.markerIcons]]
id = "bazel-build"
icon = "icons/build.svg"

# ---------------- run / test ----------------
[[contributes.runConfigurations]]
files = ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod"]

[[contributes.runConfigTypes]]
id = "bazel"
label = "Bazel"
group = "Build Tools"
icon = "icons/bazel.svg"
web = "web/run-config.html"
layout = "embedded"
height = 420
command = "bazel"
args = []
prepareCommand = "run.prepare"
matchConfigPrefix = "bz-"
defaults = { mode = "test", targets = "", bazelFlags = "", programArgs = "", testFilter = "", env = "", debugPort = "5005" }

[[contributes.runAnything]]
prefix = "bazel"
title = "Bazel"

# ---------------- views / search / status ----------------
[[contributes.views]]
id = "targets"
title = "Bazel"
icon = "icons/bazel.svg"
location = "right"
detail = true
when = "workspaceContains:MODULE.bazel || workspaceContains:WORKSPACE || workspaceContains:WORKSPACE.bazel || workspaceContains:WORKSPACE.bzlmod"

[[contributes.searchCategories]]
id = "targets"
title = "Bazel Targets"

# ---------------- settings ----------------
[contributes.settings]
schema = "settings.schema.json"

# ---------------- commands ----------------
[[contributes.commands]]
id = "sync"
title = "Bazel: Sync Project"
icon = "refresh"
[[contributes.commands]]
id = "sync-build"
title = "Bazel: Build and Sync Project"
[[contributes.commands]]
id = "sync-quick"
title = "Bazel: Refresh Target List (query)"
[[contributes.commands]]
id = "sync-path"
title = "Bazel: Sync Selected Packages"
[[contributes.commands]]
id = "sync-cancel"
title = "Bazel: Cancel Running Bazel Command"
[[contributes.commands]]
id = "build-target"
title = "Bazel: Build Target…"
[[contributes.commands]]
id = "build-file"
title = "Bazel: Build Targets of Current File"
[[contributes.commands]]
id = "build-path"
title = "Bazel: Build Selected Packages"
[[contributes.commands]]
id = "build-all"
title = "Bazel: Build Project View Targets"
[[contributes.commands]]
id = "test-target"
title = "Bazel: Test Target…"
[[contributes.commands]]
id = "test-path"
title = "Bazel: Run All Tests in Directory"
[[contributes.commands]]
id = "run-target"
title = "Bazel: Run Target…"
[[contributes.commands]]
id = "target-actions"
title = "Bazel: Target Actions…"
[[contributes.commands]]
id = "gutter"
title = "Bazel: Target Actions at Gutter Line (internal)"
[[contributes.commands]]
id = "copy-label"
title = "Bazel: Copy Target Label"
[[contributes.commands]]
id = "jump-to-build"
title = "Bazel: Jump to BUILD File"
[[contributes.commands]]
id = "open-label"
title = "Bazel: Open Label…"
[[contributes.commands]]
id = "open-project-view"
title = "Bazel: Open Project View File"
[[contributes.commands]]
id = "load-project-view"
title = "Bazel: Use This Project View"
[[contributes.commands]]
id = "pv-add-dir"
title = "Bazel: Add to Project View Directories"
[[contributes.commands]]
id = "pv-exclude-dir"
title = "Bazel: Exclude from Project View Directories"
[[contributes.commands]]
id = "new-package"
title = "Bazel: New Bazel Package…"
[[contributes.commands]]
id = "save-run-config"
title = "Bazel: Save as Run Configuration"
[[contributes.commands]]
id = "write-model"
title = "Bazel: Regenerate Language Server Files"
[[contributes.commands]]
id = "apply-ide-settings"
title = "Bazel: Apply Recommended IDE Settings…"
[[contributes.commands]]
id = "gitignore-add"
title = "Bazel: Add Generated Files to .gitignore"
[[contributes.commands]]
id = "show-log"
title = "Bazel: Show Log"
[[contributes.commands]]
id = "open-permissions"
title = "Bazel: Grant Permissions…"
[[contributes.commands]]
id = "open-settings"
title = "Bazel: Settings"
[[contributes.commands]]
id = "run.prepare"
title = "Bazel: Prepare Launch (internal)"
[[contributes.commands]]
id = "status-menu"
title = "Bazel: Status…"

# ---------------- menus ----------------
[[contributes.menus]]
menu = "mainToolbar"
command = "sync"
[[contributes.menus]]
menu = "tools"
command = "sync"
[[contributes.menus]]
menu = "tools"
command = "sync-build"
[[contributes.menus]]
menu = "tools"
command = "apply-ide-settings"
[[contributes.menus]]
menu = "tools"
command = "write-model"
[[contributes.menus]]
menu = "tools"
command = "show-log"
[[contributes.menus]]
menu = "editor.context"
command = "copy-label"
[[contributes.menus]]
menu = "editor.context"
command = "jump-to-build"
[[contributes.menus]]
menu = "editor.context"
command = "target-actions"
[[contributes.menus]]
menu = "editorTab.context"
command = "sync-path"
[[contributes.menus]]
menu = "projectView.context"
command = "sync-path"
[[contributes.menus]]
menu = "projectView.context"
command = "build-path"
[[contributes.menus]]
menu = "projectView.context"
command = "test-path"
when = "resourceIsDir"
[[contributes.menus]]
menu = "projectView.context"
command = "pv-add-dir"
when = "resourceIsDir"
[[contributes.menus]]
menu = "projectView.context"
command = "pv-exclude-dir"
when = "resourceIsDir"
[[contributes.menus]]
menu = "projectView.context"
command = "new-package"
when = "resourceIsDir"
[[contributes.menus]]
menu = "projectView.context"
command = "load-project-view"
when = "resourceFilename == .bazelproject || resourceExtname == .bazelproject"
# target tree: keys "tt:<label>" test, "tb:<label>" binary, "tl:<label>" other, "p:<pkg>" package, "r:<repo>" repo
[[contributes.menus]]
menu = "viewItem.context"
view = "targets"
command = "test-target"
when = "viewItemKind == tt"
[[contributes.menus]]
menu = "viewItem.context"
view = "targets"
command = "run-target"
when = "viewItemKind == tb"
[[contributes.menus]]
menu = "viewItem.context"
view = "targets"
command = "build-target"
when = "viewItemKind == tt || viewItemKind == tb || viewItemKind == tl"
[[contributes.menus]]
menu = "viewItem.context"
view = "targets"
command = "copy-label"
when = "viewItemKind == tt || viewItemKind == tb || viewItemKind == tl"
[[contributes.menus]]
menu = "viewItem.context"
view = "targets"
command = "jump-to-build"
when = "viewItemKind == tt || viewItemKind == tb || viewItemKind == tl"
[[contributes.menus]]
menu = "viewItem.context"
view = "targets"
command = "save-run-config"
when = "viewItemKind == tt || viewItemKind == tb"
[[contributes.menus]]
menu = "viewItem.context"
view = "targets"
command = "build-path"
when = "viewItemKind == p"
[[contributes.menus]]
menu = "viewItem.context"
view = "targets"
command = "test-path"
when = "viewItemKind == p"
[[contributes.menus]]
menu = "viewItem.context"
view = "targets"
command = "sync-path"
when = "viewItemKind == p"

# ---------------- keymaps (hirschgarten: Ctrl+Alt+G then H / J; every stroke needs Ctrl/Alt/Meta,
# OI/crates/ide-host/src/plugins/ui_points.rs:397-421 — one invalid binding rejects the whole package) ----------------
[[contributes.keymaps]]
command = "copy-label"
key = "Ctrl+Alt+G Ctrl+Alt+H"
mac = "Meta+Alt+G Meta+Alt+H"
[[contributes.keymaps]]
command = "jump-to-build"
key = "Ctrl+Alt+G Ctrl+Alt+J"
mac = "Meta+Alt+G Meta+Alt+J"

# ---------------- templates, MCP, skills ----------------
[[contributes.fileTemplates]]
id = "build-bazel"
name = "Bazel BUILD file"
fileName = "BUILD.bazel"
path = "templates/BUILD.bazel.txt"
[[contributes.fileTemplates]]
id = "module-bazel"
name = "Bazel MODULE file"
fileName = "MODULE.bazel"
path = "templates/MODULE.bazel.txt"
variables = [{ name = "MODULE_NAME", prompt = "Module name" }]
[[contributes.fileTemplates]]
id = "bazelproject"
name = "Bazel project view"
fileName = ".bazelproject"
path = "templates/bazelproject.txt"

[[contributes.mcpTools]]
name = "bazel_targets"
description = "List Bazel targets known to the IDE (from the last sync), filtered by a substring or package."
inputSchema = "mcp/bazel_targets.schema.json"
readOnly = true
destructive = false
[[contributes.mcpTools]]
name = "bazel_target_info"
description = "Show kind, tags, sources, test/main class and BUILD location of one Bazel target."
inputSchema = "mcp/bazel_target_info.schema.json"
readOnly = true
destructive = false
[[contributes.mcpTools]]
name = "bazel_owners"
description = "Find the Bazel targets that contain a source file, and the runnable/test targets depending on them."
inputSchema = "mcp/bazel_owners.schema.json"
readOnly = true
destructive = false
[[contributes.mcpTools]]
name = "bazel_query"
description = "Run `bazel query <expr> --output=label_kind` in the project (short timeout; warm server needed)."
inputSchema = "mcp/bazel_query.schema.json"
readOnly = true
destructive = false

[[contributes.skills]]
path = "skills/bazel/SKILL.md"
```
Notes: no static `[[contributes.statusBar]]` and no global status item (both show in every window, Bazel or not);
items are per-window and set dynamically (§4.6). Helper commands (`gutter`, `run.prepare`, `open-label`, `status-menu`)
stay visible in Search Everywhere: a `when` would hide nothing but **disable** them (`when` is enablement,
`OI/src/platform/actions.ts:37-41, 268`), and gutters/console links run through `executeAction`; hiding needs H15. Each
handles `arg == None` gracefully (`gutter`/`run.prepare`: info message; `open-label`: `host::pick`/input of a label;
`status-menu`: opens the menu as a pick). `open-label`'s argument is the console-link JSON
`{"text": <matched label>, "line": <line text>, "argument": null}` (`OI/src/features/run/ConsoleView.tsx:83-86`) or a plain
label string from other callers. The
`fs.read:/private/var/tmp` grant is meaningless on Linux and vice versa; whether install-time validation canonicalises
non-existent grant paths is [U-7]. Manifest rules are checked by our own lint test (§6.3) because `openidea-plugin check`
is unavailable.

### 3.9 `plugin/settings.schema.json` (normative keys)

| Key | Type / enum | Default | Meaning |
|---|---|---|---|
| `bazelProgram` | `auto`/`bazel`/`bazelisk` | `auto` | which granted `process:` capability to use (`auto`: bazel, else bazelisk) |
| `syncOnOpen` | `ifNeeded`/`always`/`never` | `ifNeeded` | `ifNeeded`: full sync when no snapshot or `execution_root` changed; always a quick sync first |
| `infoSource` | `auto`/`outputBase`/`query` | `auto` | how aspect results are obtained (§4.2.3) |
| `buildOnSync` | boolean | `false` | add `intellij-build` output group (= "Build and Sync") to every sync |
| `autoSync` | `off`/`notify`/`partial` | `notify` | reaction to BUILD/.bzl/MODULE changes |
| `writeEclipseFiles` | boolean | `true` | generate `.project`/`.classpath` when Java/Kotlin targets exist |
| `writePyrightConfig` | boolean | `true` | generate `pyrightconfig.json` when Python targets exist |
| `testOutput` | `all`/`errors`/`streamed`/`summary` | `all` | `--test_output` for test configurations |
| `extraBazelFlags` | array of strings | `[]` | appended to user-visible build/test/run commands |
| `javaDebugPort` | integer | `5005` | JDWP port for Debug |
| `maxRunConfigurations` | integer (10–990) | `300` | per-target configurations exported (plus 3 ad-hoc) |
| `projectViewFile` | string | `""` | project-relative override of the project view path |
| `unsyncedFileNotes` | boolean | `true` | project-tree note "not in Bazel sync" on unsynced source files |

### 3.10 Language definitions (`plugin/languages/*.toml`)

Exactly the verified snippets of verify-starlark-plumbing §1.3 **minus** the `[[language-servers]]` blocks (D6):
`starlark.toml` (`extensions = ["bzl","bazel","bzlmod","star","sky"]`, `filenames = ["BUILD","WORKSPACE","*.bzl.template"]`,
`line-comment = "#"`, indent 4 spaces, scratch template), `bazelrc.toml` (`extensions = ["bazelrc"]`,
`filenames = [".bazelrc"]`), `bazelproject.toml` (indent 2), `bazelversion.toml`. **No `ui-mode`, no `tree-sitter`,
no `formatter`.**

### 3.11 Package layout (what ships in the `.oiplugin`)

```
plugin/
  plugin.toml  settings.schema.json  LICENSE  NOTICE
  dist/plugin.wasm
  languages/starlark.toml bazelrc.toml bazelproject.toml bazelversion.toml
  icons/bazel.svg build.svg test.svg package.svg  (≤ 16 KiB / 64 KiB, no scripts)
  web/run-config.html        (plain HTML + inline JS, relative URLs only, no build step)
  templates/BUILD.bazel.txt MODULE.bazel.txt bazelproject.txt
  mcp/bazel_targets.schema.json bazel_target_info.schema.json bazel_owners.schema.json bazel_query.schema.json
  skills/bazel/SKILL.md      (front matter: name: bazel, description: …)
```
The aspect `.bzl` files, builtins data and flag database are **embedded in the wasm** (`include_str!`); no API exposes the
install directory path.

### 3.12 Export registration

In `plugin/src/exports.rs` (frozen after WP0, §3.1). Feasibility probe: all 17 exports together compile and link for
wasm32-wasip2 (feasibility review, "Checked and fine").
```rust
register_plugin!(Gleisdreieck,
    syntax, providers, hover, diagnostics, semantic_tokens, language_features, rename, injections, indexing,
    views, details, execution_configurations, test_results, run_anything, run_configuration_completion, search, mcp);
```
Trait ↔ kind mapping: `Providers` = completion, definition, code-actions; `LanguageFeatures` = formatting, signature-help,
document-links, document-highlights, selection-ranges, gutter-actions; others 1:1. Each trait method dispatches on
`doc.language` (`starlark` / `bazelproject` / `bazelrc` / `bazelversion` / source languages for gutters) and returns empty
results for languages it does not serve. `gutter_actions` delegates to `run::gutter` (13b) although it sits in the same
`impl LanguageFeatures` block as `format` (13a) — the reason the impls live in one integrator-owned file.

---

## 4. Behaviour specifications

### 4.1 Open-project detection and onboarding

**Detection** (marker check in warm-up; everything user-visible at adoption, §3.6):
- *Bazel project*: the project root contains `MODULE.bazel`, `WORKSPACE`, `WORKSPACE.bazel` or `WORKSPACE.bzlmod`
  (`Project::exists`).
- *Possibly inside a workspace*: no marker, but `BUILD`/`BUILD.bazel` or `.bazelproject` at the root. Paths above the
  root cannot be read, so this is confirmed only by `bazel info workspace` (first quick sync). If `info.workspace` is an
  ancestor of the root, the aspect directory becomes `<root>/.bazelbsp` with label prefix `//<root rel to ws>/`, and the
same prefix maps project-view paths (`.` → `//<prefix>...`, `gd_projectview::derived_patterns`).
- *Unsupported*: the workspace is **below** the project root (`bazel info` fails from the root) → notification
  "Open the Bazel workspace directory (the one containing MODULE.bazel) as the project".

**First open (no `v1/p/<h>/meta`)**:
1. Window status item `bazel` (of that root's window): "Bazel: not synced"; `set_context("workspace", true)`.
2. No `process:bazel`/`process:bazelisk` grant → notification *"Bazel workspace detected"* — "Allow running bazel to
   import targets." Actions: **Grant access** (`open-permissions`), **Open project view**. Editor features work anyway.
3. Granted and trusted, `syncOnOpen != never` → **quick sync** (§4.2.1) at once, then **full sync** (§4.2.2) when
   `project.write` is granted. Without `project.write`: notification "Full sync writes the IntelliJ aspect into
   .bazelbsp/ — grant 'project.write' for libraries, Python paths and test data" [Grant access]; outcome `QueryOnly`.
4. Project view: located per `gd_projectview::locate` (setting `projectViewFile` → `.bazelproject` →
   `projectview.bazelproject` → `.bazelbsp/.bazelproject`). If none exists and `project.write` is granted, create
   `.bazelbsp/.bazelproject` from `tools/intellij/.managed.bazelproject` or the default template; never overwrite.
5. After the first successful full sync, **one** notification "Bazel sync finished: N targets" with actions
   **Apply recommended IDE settings** (`apply-ide-settings`), **Add generated files to .gitignore** (`gitignore-add`, only
   if `.bazelbsp/` etc. are not ignored), **Open project view**. A second, info-level notification (once per install)
   explains selecting the buildifier plugin formatter (§4.8). Flags in `meta.onboarding` prevent repeats.

**Bazel version** (D11): after the first `bazel info`, `unsupported_version_message(release)` → one warning notification
per project and version; sync still runs.

**Re-open (meta exists)**: `index-<h>.json` already preloaded (warm-up), status "Bazel: synced <age>". `syncOnOpen = ifNeeded`:
run `bazel info`; start a full sync only if `execution_root` or `release` changed, the snapshot version is older, or the
last outcome was not `Complete`. `always`: full sync. `never`: nothing.

**Interrupted job recovery**: `meta.job_in_progress` set at job start and cleared at the end; found at warm-up, shown at adoption →
notification "The last Bazel sync was interrupted" [Sync] and status "out of date". With `syncOnOpen = ifNeeded` nothing
starts automatically then (a sync that kills the instance is not restarted at every adoption); `always` still syncs.
A submitted `Sync` equal to the running one returns that job instead of queueing a second.

**Re-adoption in the same host session**: idle reclaim (300 s) and plugin restarts (grant changes) create a new
instance whose first event adopts the root again. With `Engine::set_host_session(token)` the engine stores the token
(`meta.session`) and the shown once-per-session notification keys (`meta.session_once`); an adoption with the stored
token skips `syncOnOpen` and those notifications. API 1.21 has no host-session id; the token source is the plugin's
(open issue: request a session id in the activation `context` upstream, §1.4).

### 4.2 Sync

#### 4.2.1 Quick sync (phase 1, always first; also command `sync-quick`)
1. `bazel info` (if not cached in this session) → `BazelInfo`.
2. Patterns = `gd_projectview::derived_patterns(view, prefix, has_build_file)` (targets + derived directories; excluded
   recursive patterns without BUILD dropped; includes first). Expression =
   `gd_bazel_cli::quick_sync_expression(query_expression(patterns), prefix, allow_manual_targets_sync)` — every pattern
   double-quoted, `manual`/`no-ide` targets filtered (`no-ide` always), `//<prefix>.bazelbsp/...` excluded — written to
   `query-<h>.txt`.
3. `gd_bazel_cli::quick_sync_query` (`--output=streamed_jsonproto --keep_going --consistent_labels
   --proto:output_rule_attrs=<QUICK_SYNC_ATTRS> --proto:default_values=false --noproto:rule_inputs_and_outputs`;
   `build_flags` are **not** passed to query), `Spawn.lossless = Some(128 MiB)`; NDJSON parsed per line per poll (one
   `QueryTarget` at a time, reduced into the index immediately). `location` is kept (BUILD file + line for gutters,
   jump-to-BUILD and search).
4. `TargetIndex::from_query` (normalises `@@//pkg:x` → `//pkg:x`) → merge into the current index (aspect entries keep
   precedence for fields the query lacks). Effects `IndexChanged`, `RunConfigsChanged`. Persist `index-<h>.json` and
   `runconfigs-<h>.json`.
Exit 3 (`QueryPartial`, keep_going) is usable; pattern errors → diagnostics on the matching `targets:`/`directories:`
line of the project view (`line_of_entry`); other failures → §4.10. Exception [U-19, WP0.5]: before the aspect is
materialised (first quick sync, or no `project.write`), `ERROR: Skipping '//<prefix>.bazelbsp/...': no targets found
beneath '<prefix>.bazelbsp'` is expected — it is logged, produces no diagnostic, and the resulting exit 3 is a normal
success when it is the only error.

#### 4.2.2 Full sync (commands `sync`, `sync-build`; auto on open)
Steps executed by the engine state machine (each Bazel step is one job; CPU steps are time-sliced across ticks):

| Step | Action |
|---|---|
| S0 | Preconditions: trusted; program granted; `project.write` (else outcome `QueryOnly` after S4); no other job for the root (queue). Write `meta.job_in_progress`. |
| S1 | Load project view (`gd_projectview::load`, imports resolved relative to the project root). Problems → `Diagnostics{set: Sync}` on the view files. Advisory if `bazel_binary:` is set (A3). |
| S2 | `bazel info …` (§2.4.8 `INFO_KEYS`). Version check (D11). Compute aspect dir/prefix (§4.1). Check `.bazelignore` at `info.workspace` does not list `<prefix>.bazelbsp` (error otherwise); if it lies above the project root (unreadable), skip the check and log it. |
| S2b | Options probe once per session and after `.bazelrc` changes: `options_probe` (`bazel build --nobuild`, no targets, build_flags, BEP to `bep-probe-<h>.json`) → `parse_effective_options(OptionsParsed.cmd_line)` → effective `--build_tag_filters` and `--remote_download_outputs` [U-22, verified by WP0.5]. Use BEP `optionsParsed.cmdLine` (rc-expanded); `explicitCmdLine` lacks rc values. The probe exits 0 with `WARNING: Usage: bazel build <options> <targets>.` and `Analyzed 0 targets` — both expected, not errors; it does not discard the analysis cache. Failure → `EffectiveOptions` unknown, logged. |
| S3 | `gazelle_target` set → `bazel run <label>` (build flags apply). Failure = warning, continue. |
| S4 | Quick sync (§4.2.1) if not run in the last 60 s. |
| S5 | Repo mapping and rule-set inputs. bzlmod (`semantics.bzlmod(release)`): `bazel mod dump_repo_mapping ""` (+ the canonical `rules_kotlin`/`rules_scala` repos when present but `rules_java` is not directly visible); the root module's direct deps from `MODULE.bazel` + `include()`d segments (`gd_sync::module_file`, Starlark parser, no Bazel/network; v0.1.1 — `bazel mod graph --output=json` resolves the full unpruned graph and could wait on a registry indefinitely), `bazel mod graph --output=json` only when the file cannot be used (45 s limit, then the module repos of the root repo mapping). Every metadata command (info, probe, mod dump/show_repo, `//external:*`) has a time limit (`gd_bazel_cli::timeouts`, lock waits excluded) that routes to its failure fallback, logged and shown in the status; `bazel mod show_repo [--output=streamed_jsonproto on ≥ 9] @@<canonical>…` for `rulesets::repos_to_show(direct)` **plus** external repos named in `targets` (one batched call) → URLs/strip_prefix for rule-set matching and local repos. WORKSPACE: `enabled_rules`, else `bazel query //external:* --output=streamed_jsonproto --order_output=no --proto:output_rule_attrs=name,generator_function`. |
| S6 | `rulesets::detect(…, direct, show_repo)` (URL match, protobuf ≥ 27 gate, …) → `AspectConfig` → `aspect::materialize` → for each file: read current, **write only if different** (keeps Bazel's analysis cache). |
| S7 | Aspect results per info source (§4.2.3). Groups: `intellij-info` (+ `intellij-build` when `build` or `buildOnSync`). |
| S8 | Read + parse + **reduce** infos one at a time (`info::parse_json` → `reduce::reduce`, ≤ 300 files per tick; the full `TargetIdeInfo` is dropped immediately) → `TargetGraph::new(summaries, roots)` with roots = `Roots::Bep(TargetCompleted labels)` → `imported(import_depth)`. |
| S8a | `graph.unknown_repos(mapping)` non-empty (bzlmod) → one batched `bazel mod show_repo` (≤ 4 000 names) → add `Local` results to `RepoMapping.local_repos` before path resolution (HG `extendRepoMapping`). |
| S8b | `index_from_graph` (BUILD file names via `BuildIndex`/query `location`) merged over the query index → `model::package_reads_needed` → reads time-sliced (≤ 200 per tick, ≤ 2 000 total, `read_project_file`) → `model::build(inputs, packages)`. |
| S9 | Persist: snapshot shards (one `ShardWriter::next_shard` per tick) → index → runconfigs → meta (commit). Effects `IndexChanged`, `RunConfigsChanged`, `Status{Synced}`, `FileNotes` (unsynced files of open editors only). |
| S10 | Model files (§4.2.6) if granted and enabled. |
| S11 | Diagnostics from failed actions (BEP `ActionCompleted` stderr via `read_external` when granted, else the stderr stream parser) and `BepModel::failure_notes` (aborted targets, unparsed failed actions → `"<label>: action failure for <primaryOutput>"` on the label's BUILD file at its `name` line) as **warnings** (`DiagSet::Sync`, replace). Clear `meta.job_in_progress`. |

Exit handling: BEP `Finished.exit_code` wins over the process status. `Success|NoTests` → continue;
`BuildError` with ≥ 1 info file → continue with `Outcome::Partial{errors}`; with 0 info files → **keep the previous
snapshot**, status "sync failed" (hirschgarten-sync.md §7.3). `Cancelled`/`Killed` → keep previous, status "cancelled".

#### 4.2.3 Info sources (`infoSource` setting)
- **outputBase** (hirschgarten behaviour). Command (WP6 `sync_build`):
  ```
  <bazel> build --tool_tag=gleisdreieck:<ver> --aspects=//<prefix>.bazelbsp/config:aspect.bzl%intellij_aspect
    --output_groups=intellij-info[,intellij-build] --keep_going --norun_validations --skip_incompatible_explicit_targets
    [--build_manual_tests] <sync_flags…> --build_tag_filters=<effective>,-no-ide --curses=no --color=no
    --noprogress_in_terminal_title <build_flags…> --remote_download_regex=.*\.intellij-info\.txt$
    [--remote_download_outputs=toplevel  # only if the effective value is minimal]
    --build_event_json_file=<data>/bep-<h>-<slot>.json
    --build_event_json_file_upload_mode=wait_for_upload_complete --target_pattern_file=<data>/targets-<h>.txt
  ```
  (`<effective>` = an existing `--build_tag_filters` from build_flags, else from the S2b probe, else omitted — then a
  `.bazelrc` value is overridden; that gap is logged. `--remote_download_regex` keeps info files on disk under
  `--remote_download_minimal`; WP0.5 verified that adding it keeps the analysis cache [U-22].)
  After exit: read BEP → `BepModel::output_group_files("intellij-info")` → `file_path(...)` → `read_external` each.
  Requires a `fs.read:` grant covering the real output base (macOS `/private/var/tmp`, Linux `~/.cache/bazel`).
- **query**: stop after S4; outcome `QueryOnly` (targets, kinds, srcs, test/main classes; no jars, no Python imports).
- **auto**: `outputBase` if `stat_external(info.output_base)` succeeds; else `query` (outcome `QueryOnly`, with the
  one-per-project "Grant access" notification for the output-base `fs.read` grant). The choice is shown in the status
  tooltip.

There is no grant-free info source: the aquery route (A10b) was cut by WP0.5 because `aquery` has no
`streamed_jsonproto` output on 7.5/8.2/9.3 (U-21 false) and whole-document `jsonproto` is banned by D12.

#### 4.2.4 Partial sync (`sync-path`; `autoSync = partial`)
- Selection → patterns (project-relative paths + `prefix`): directory → `//<prefix>dir/...`; BUILD file → `//pkg:all`; other file → `//<owning pkg>:all`
  (owner query `same_pkg_direct_rdeps` is Later, A15). Patterns outside the project view are allowed (hirschgarten adds them).
- Steps S2 (cached info reused within the session unless MODULE/WORKSPACE changed), S6 (no-op when unchanged), S7 with
  those patterns, S8 with `snapshot::merge(previous, partial)` (newer wins per target key; removals not detected — a full
  sync fixes them), S9–S11.
- Auto partial sync debounces 2 s after the last BUILD change and coalesces packages.

#### 4.2.5 File-change classification (`files-changed`)
| Changed | Effect |
|---|---|
| `MODULE.bazel(.lock)`, `*.MODULE.bazel`, `WORKSPACE*`, `REPO.bazel`, `.bazelrc`/`*.bazelrc`, `.bazelversion`, `.bazeliskrc`, `.bazelignore`, project-view files (incl. imports) | status **out of date (full)**; `autoSync ≠ off` → notification "Bazel configuration changed" [Sync] (never automatic) |
| `BUILD`, `BUILD.bazel` | packages → `autoSync = partial`: partial sync; `notify`: status out of date + view badge "!". **Ignored** while a full sync of that root is between S3 and S9 (gazelle rewrites; the running sync covers them) |
| `*.bzl` | out of date (full) — `rbuildfiles` scoping is Later |
| files under `<prefix>.bazelbsp/` or files whose content hash equals our last write | ignored |
| new source files not in the index | `FileNotes` when `unsyncedFileNotes` |

#### 4.2.6 Language-server files (S10; also command `write-model`)
Ownership rule for every generated file: write if absent, or if `fnv1a64(current) == meta.written[path]` (ours);
otherwise it is user-owned → do not touch; one notification offering an explicit merge/overwrite action.
- **Java/Kotlin** (`writeEclipseFiles`, model has JVM targets): `.project` (javanature, `bazel-*` resource filter) and
  `.classpath`:
  - `kind="src"` per source root (package roots; rules_java segment convention `java/`, `javatests/`, `src/`, `testsrc/`,
    Maven `src/{main,test}/{java,kotlin}`; otherwise derived from the `package` declaration; nested roots get
    `excluding="child/"`; `test="true"` attribute when every owning target is a test).
  - `kind="lib"` for jars of JVM dependencies that are not imported modules (external or beyond `import_depth`, or
    modules whose sources all lie in excluded directories or outside the project root), of generated/annotation-processing
    jars, of non-test modules jdtls cannot read from sources (Kotlin, Scala, generated sources: jdtls' only view of their
    classes), and Kotlin stdlib jars: class jar = `binary_jars[0]` after a "Build and Sync", otherwise
    `interface_jars[0]` (exists after analysis-only syncs? [U-12]); rules_jvm_external's `header_`/`processed_` jars are
    replaced by the downloaded jar under `<output_base>/external/<repo>/…` (exists after the fetch); `sourcepath` =
    `source_jars[0]`. All absolute (`exec_root`/`output_base` based; jdtls reads them itself, no plugin grant needed).
    Order: by name, except that the versions of one artifact (same target name in two repositories) are adjacent with
    the one most modules reach first (jdtls takes a type from the first entry); conflicts go to `ProjectModel.warnings`
    (logged as `model: …`).
  - `kind="con"` JRE container `JavaSE-<level>`; `kind="output" path="bazel-ide-out"`.
  - Afterwards, with `lsp:jdtls`, send `java/projectConfigurationUpdate` for the root `.project` URI (best effort).
  - **kotlin-lsp** (A23, model has Kotlin): `workspace.json` (`gd_model_writers::kotlin_lsp`): modules =
    `JvmModel.modules` (imported JVM targets grouped by shared source roots, transitive module and library
    dependencies, Kotlin stdlib first, friends from `associates`, compiler settings), libraries = the model's
    libraries without module output jars, `sdks` = the toolchain JDK. Ownership as above; JSON has no comment, so the
    explicit request replaces a user-owned file only when `kotlin_lsp::looks_generated`. With `lsp:kotlin-lsp` the
    plugin sends `intellij/reloadWorkspace` once per session.
  - A sync that ends without writing these files (query-only route, settings off, no `project.write`, write errors)
    warns with the reason and keeps it in the status tooltip.
- **Python** (`writePyrightConfig`, model has Python targets): `pyrightconfig.json` with `include ["."]`,
  `exclude ["**/node_modules","**/__pycache__","**/.*","bazel-*",".bazelbsp"]`, `extraPaths` = import roots
  (`<pkg>/<imports>`), `bazel-bin`, external `site-packages` dirs (absolute).
- **settings.toml** — never automatic. `apply-ide-settings` shows `host::confirm` with the exact diff summary, then writes
  `.openidea/settings.toml` via `settings_toml_patch`: `[projectStructure] excluded += [bazel-bin, bazel-out,
  bazel-testlogs, bazel-<ws>, .bazelbsp]` (+ `-dir` entries of the project view), `[languages.java] jdk` (toolchain
  `java_home`), `[languages.python] interpreter`, `[languages.pluginFormatters] starlark = "gleisdreieck.bazel"` [U-11],
  and with Go (A22) `[languages.go.modules.env] GOPACKAGESDRIVER` (absolute path of the driver script; the host passes
  the value to gopls `build.env` verbatim) plus `[languageServers.gopls.settings] directoryFilters` (`-` + every
  `excluded` entry; merged like the other arrays because the host replaces a whole array when it merges
  `languageServers.gopls.settings` over its derived gopls settings). A `GOPACKAGESDRIVER` of the user's own (also in
  `[languageServers.gopls.env]`) is never replaced. Then notification "Reopen the project to apply" (settings are read
  only at open; verify-project-model §a.2).
- **Go packages driver (A22)** (`gd_model_writers::go`). The sync sets `ProjectModel::go_driver` when the rule-set
  detection found rules_go or the index/graph has `go_*` targets; `rules_go` = the apparent name the root module uses
  (`bazel_dep(name = "rules_go")` / its `repo_name` from MODULE.bazel or `mod graph`, else the repository mapping, else
  `io_bazel_rules_go` in WORKSPACE mode), `bazel` = the project view's `bazel_binary` (absolute). The script
  `.bazelbsp/gopackagesdriver.sh` is `#!/usr/bin/env bash` + `exec <bazel> run --tool_tag=gleisdreieck:gopackagesdriver
  -- @<rules_go>//go/tools/gopackagesdriver "$@"` (with `bazel_binary`: also `GOPACKAGESDRIVER_BAZEL` defaulted to it;
  rules_go's `GOPACKAGESDRIVER_BAZEL_*` variables pass through and are documented in the script).
  - After a sync with Go and no configured driver: one notification "Go navigation needs the rules_go packages driver"
    [Configure Go] (`go-configure`), once per project (`onboarding["go-driver-prompted"]`, engine meta / daemon root
    meta); closing it counts as dismissed (notifications report no dismissal), the command stays in the Tools menu.
  - `go-configure` writes the script and the Go-only settings patch (`RecommendedSettings::go_only`), then says to
    reopen the project (OpenIDEA has no plugin-executable action that reopens a project: `ide-commands` would be
    needed for any host action, and none reloads `settings.toml`). Daemon mode: `model.configure_go` (script mode 0755).
    In-IDE: the plugin writes the files and runs `/bin/chmod 755 .bazelbsp/gopackagesdriver.sh` with the project root
    as working directory when the optional `process:/bin/chmod` is granted (an absolute program path is a valid
    `process:` capability; the grant pins the file by path + hash, so an OS update that replaces `/bin/chmod` needs a
    new approval); otherwise the notification shows `chmod 755 '<root>/.bazelbsp/gopackagesdriver.sh'`.
    `apply-ide-settings` writes (and chmods) the script the same way before the settings that name it.
  - Every sync with Go rewrites an existing script whose text differs (rules_go's name or `bazel_binary` changed) and
    recreates a deleted one while the settings point at it (daemon: mode 0755, also fixing a non-executable script;
    in-IDE: the host keeps the mode of a replaced file, a recreated one gets a once-per-session chmod notification).
    A sync never creates an unconfigured script.
- `.gitignore` (`gitignore-add`): appends missing `/.bazelbsp/`, `/bazel-ide-out/` and, once it sets `GOPACKAGESDRIVER` to
  our script (an absolute per-machine path), `/.openidea/settings.toml` (only those we generated) under a
  `# gleisdreieck (Bazel)` header. Never `/.project`, `/.classpath` or `/pyrightconfig.json`: OpenIDEA honours
  `.gitignore` (also outside git) and drops create/modify events of ignored files, so jdtls and pyright would stop
  reloading them after a sync (runtime M3). Those three entries are removed from our block when earlier versions added them.
- `.project` ownership ignores the `<filter>` jdtls adds at every start (`…__CREATED_BY_JAVA_LANGUAGE_SERVER__`);
  a rewrite keeps it.

### 4.3 Build

Commands: `build-target` (arg label, or `host::pick` over the index), `build-file` (owning targets of the active editor's
file; BUILD file → all its targets), `build-path` (selection → patterns), `build-all` (project-view patterns). Also from
gutters, the targets view and Run Anything (`bazel build …` uses the ad-hoc config, §4.4.3).

Plugin-driven build (engine `Request::Build`):
```
<bazel> build --tool_tag=… --keep_going --curses=no --color=no --noprogress_in_terminal_title <build_flags…>
  <extraBazelFlags…> --build_event_json_file=<data>/bep-<h>-<slot>.json --target_pattern_file=<data>/targets-<h>.txt
```
- Output: channel **"Bazel Build"** (cleared at start; `output_reveal` when started from a window command), progress in
  the `bazel` status item ("Building 412/1,203").
- Diagnostics: stream parser over stderr during the run; after exit, BEP `ActionCompleted` failures: if stderr file is
  readable (grant) → precise per-action parse; else rely on the stream. Paths: absolute, workspace-relative or execroot-
  relative (`bazel-out/...` paths are dropped unless they map back to sources). `BepModel::failure_notes` (aborted
  targets, failed actions without parsable stderr) become errors on the label's BUILD file at its `name` line. Published
  under `DiagSet::Build` (replace), error severity per parser.
- End: notification only on failure ("Build failed: N errors" [Show log] [Problems are in the editor]) — success shows
  status text "Build OK (12 s)" for 10 s.
- Cancel: `sync-cancel` kills the client.

### 4.4 Run / Test / Debug / Coverage

#### 4.4.1 Exported configurations (`execution_configurations(project_root)`)
- Returns `[]` unless a Bazel program capability is granted (entries with ungranted programs are dropped anyway).
- Source: in-memory `ProjectState.index` or `runconfigs-<h>.json` (no Bazel calls; 2 s budget).
- Entries (`gd_runtest::configs::export`), program = chosen program name, `cwd = None`, `env = []`, output mode `Pipes`:

| id | name | args | test / framework |
|---|---|---|---|
| `bz-adhoc-test` | "Bazel test (plugin)" | `[]` | test, `plugin` |
| `bz-adhoc-run` | "Bazel run (plugin)" | `[]` | — |
| `bz-adhoc-build` | "Bazel build (plugin)" | `[]` | — |
| `bz-t-<hex16>` | "test //pkg:name" | `test //pkg:name --build_event_json_file=<data>/bep-run-<hex16 of id>.json --test_output=<testOutput> --curses=no --color=yes <lang --test_env> [--remote_download_regex=.*/test\.log --remote_download_regex=.*/test\.xml --remote_download_regex=.*/test\.lcov (≥ 7)] <build_flags> <extraBazelFlags>` | test, `plugin` |
| `bz-r-<hex16>` | "run //pkg:name" | `run //pkg:name --build_event_json_file=<data>/bep-run-<hex16 of id>.json --curses=no --color=yes <build_flags> <extraBazelFlags>` | — |

  Each per-target config has its **own** BEP file (`ids::bep_file_for(id)`; the set of names is bounded by
  `maxRunConfigurations` and reused), so concurrent runs never share one. Ad-hoc runs pass their BEP path in the
  `start_run` extra args (`bep-run-adhoc-<n>.json`, n = 0..3 round-robin).
  Order: ad-hoc, recent (MRU), tests, binaries; at most `maxRunConfigurations` per-target entries. Every entry is
  validated individually (id regex, name ≤ 128 UTF-16 units without control chars, ≤ 256 args of ≤ 4 096 bytes) and
  dropped if invalid — one invalid entry would discard the whole list (verify-run-test-ui C6).
- Staleness: the IDE re-lists only on its own triggers (C5). Writing `.classpath` at sync end triggers
  `projectRootsChanged` in practice, which re-lists [U-13]. The plugin never assumes a per-target id is listed: it keeps
  the ids returned by the last export call (`exported`) and uses ad-hoc configs otherwise.

#### 4.4.2 Run-config type "Bazel" (saved configurations)
- Form `web/run-config.html` edits `params`: `mode` (build/test/run), `targets` (space-separated, split with HG
  `TargetListParser` regex), `bazelFlags`, `programArgs`, `testFilter`, `env` (KEY=VALUE lines; run → process env,
  test → `--test_env`, build → `--action_env`, with HG's cache-invalidation warning), `debugPort`. It `patch`es `params` and a preview
  of `args`, sets `isTest = (mode == "test")`, and `setErrors({targets})` when empty.
- **`run.prepare`** (prepareCommand) receives the snapshot JSON; it is the single source of truth for argv:
  - saved `bazel` configs: args = `gd_runtest::argv::args(Request from params)`; reply `{"args": [...], "isTest": …}`.
  - dynamic `bz-…` configs (via `matchConfigPrefix`): no change in run mode (reply empty).
  - `mode == "debug"`: JVM targets only (index `langs`): reply `{"args": debug_patch(args), "javaDebug": {"port": p,
    "timeoutMs": 60000}}` — tests: no `--java_debug` (it hard-codes port 5005), all `--test_output=*` removed, then
    `--test_arg=--wrapper_script_flag=--debug=<p> --test_output=streamed --test_strategy=exclusive --test_timeout=9999
    --nocache_test_results --test_sharding_strategy=disabled`; binaries: `--wrapper_script_flag=--debug=<p>` right after
    `--` [U-8]. Non-JVM → error "Debugging <lang> Bazel targets is not supported yet" (B13).
- `save-run-config` (view/gutter): `upsert_run_configuration(RunConfigDraft{type_id: "bazel", name, params, …})` then
  `open_edit_configurations(saved id)`. Saved configs are run by the user (C9) and show **console output only**: the
  host routes `test-results.parse`/`select_tests` only to exported ids (`OI/crates/ide-host/src/plugins/api.rs:4429-4446`),
  so they get no test tree (Host H16). The `save-run-config` confirmation says so and points to the exported `bz-t-*`
  config for a tree.

#### 4.4.3 Launching from the plugin (gutter, targets view, commands, Run Anything)
1. Build a `gd_runtest::argv::Request` (mode, labels, filter, flags, env). BEP path = the per-target config's own
   `bep-run-<hex16 of id>.json`, or for ad-hoc runs `bep-run-adhoc-<n>.json` passed in the `start_run` extra args.
2. Single test/binary label whose `bz-t-`/`bz-r-` id is in `exported` → `start_run(id, extra)` with
   `extra` = filter args (`--test_filter=…`, `--test_arg=…`, `--test_env=…`).
3. Otherwise → `start_run("bz-adhoc-<mode>", argv::args(req))`.
4. `NotFound` from `start_run` (list not loaded yet) → retry with the ad-hoc id; if that fails too → engine
   `Request::Command{args: argv, channel: "Bazel Build", diagnostics: true}` plugin job with a summary notification (no
   test tree); exit 3 of `test` is reported as "tests failed" (`BazelStatus::TestsFailed`), 4 as "no tests".
5. Record `pending[op-id] = {root, config id, labels, mode, bep}`; MRU `recent` update; `RunConfigsChanged` is *not*
   needed. `run-exited` → read that BEP for diagnostics (build failures) and drop the entry.

#### 4.4.4 Test tree (`test_results.parse(config, chunk)`, `select_tests`)
- One `TestStreamParser` per config id (`bz-t-*`, `bz-adhoc-test`; saved `bazel` configs are not routed by the host,
  H16). Labels of ad-hoc runs come from the newest `pending` entry of that config.
- Parsing (`gd_runtest::testtree`), parents always emitted before children, ids `T:<label>`, `S:<label>:<suite>`,
  `C:<label>:<suite>:<case>`:
  1. Console blocks `==================== Test output for //x:y[ (shard i of n)| (run i of n)]:` … `=====…` (from
     `--test_output=all|errors`; ANSI stripped first) are fed to a
     language text parser chosen by the target's `Lang` (Go `=== RUN`/`--- PASS/FAIL`, gtest `[ RUN ]`/`[ OK ]`/`[ FAILED ]`,
     JUnit4 text, pytest `-v`, unittest `-v`).
  2. At a block footer and at summary lines (`//x:y  PASSED in 0.4s`, `FAILED`, `FAILED in 2 out of 3`, `TIMEOUT`,
     `FLAKY, failed in 1 out of 2`, `NO STATUS`, `FAILED TO BUILD`, `SKIPPED`, `(cached) PASSED`, `Stats over N runs`):
     if a `fs.read` grant covers the file, read test.xml (≤ 1 MiB) and emit the authoritative JUnit tree (replacing
     text-derived children that were not yet reported); always set the target node status from the summary.
     **Location of test.xml**: from the run's own BEP (`TestResult.testActionOutput[name="test.xml"]` per label, shard,
     run, attempt), which the root's tick reads every 2 s while a `bz-*` run is live (`RunStarted`…`RunExited`) into
     `Gleisdreieck.test_xml`; the parser (50 ms budget) never reads BEP itself. Fallback when BEP has no entry yet:
     `<bazel-testlogs>/<pkg>/<name>/test.xml` (wrong under `-c opt`/`--platforms`/`--config`, so only a fallback).
     Test configs on Bazel ≥ 7 add `--remote_download_regex` for `test.log`/`test.xml`/`test.lcov` so cached results
     are downloaded.
     Per-language reality (WP0.5, U-15 true with caveats): **Java** (Bazel JUnit4 runner) prints only dots and
     failures — passing cases come from test.xml alone, so without a `fs.read` grant a Java tree shows the target node
     plus failed cases; **Go** shows passing cases only with `-test.v` (in text **and** in rules_go's test.xml), which
     `filter::lang_env` enables via `--test_env=GO_TEST_WRAP_TESTV=1` (WP12a confirms on ws-multilang; if it does not
     take effect, WP10 switches to `--test_arg=-test.v`); **Python** has per-case data only from the test's own
     verbose output or from `PYTEST_ADDOPTS` junitxml (pytest); plain `unittest` gets Bazel's generic one-testcase
     test.xml, which must not replace text-derived cases; **custom/sh** tests get the same generic XML; **gtest** has
     full text and XML. **Flaky** attempts repeat an identical `Test output for //x:y:` header with no attempt
     marker: count blocks per label to number attempts. `Stats over N runs` also follows sharded targets.
  3. `location` only for files under the project root (else the host rejects the whole batch); line from a cached scan.
  4. On any internal error the parser returns `[]` for the rest of the run (never `null`-equivalent panics).
- `select_tests(config, paths)`: group paths by label; per language filter (`filter::for_rerun`); returns the full argv:
  `test <labels> <base flags of the config> <filters>`; `None` for mixed-language selections that cannot be expressed.

#### 4.4.5 Debug
- **JVM (MVP)**: user selects a `bz-t-*`/`bz-r-*` or saved Bazel config and presses **Debug** → `run.prepare` adds the
  JDWP flags (`argv::debug_patch`, §4.4.2) and `javaDebug` → the IDE attaches `java-debug` when Bazel prints "Listening
  for transport dt_socket at address: <port>" — which requires `--test_output=streamed` (with `all` the banner would sit
  in test.log until the suspended test ends, i.e. never). Consequence: a debug test run has no "Test output for" blocks,
  so its tree is built from summary lines + test.xml only. Source lookup relies on jdtls knowing the sources
  (`.classpath`). WP0.5 verified both banners (test and binary, requested port) [U-8]; after a debugger detaches the
  JDWP agent prints the banner **a second time** while the VM runs on, so the attach must trigger once per run —
  WP14 checks that the host's `javaDebug` attach does not re-attach on the second banner (else: propose a host change, §1.4).
- Gutters cannot start a debug session (C3). The gutter pick's "Debug…" entry calls `open_edit_configurations(id)` for
  the target's listed `bz-` config (or saves one with `save-run-config` first) and shows an info notification
  "Press Debug to start the session".
- Python/Go/C++: Host H4 (B13). Later experimental route documented in Appendix C.

#### 4.4.6 Run Anything (`bazel …`)
- `suggest`: first word completion (`build`, `test`, `run`, `query`, `sync`, `coverage`), then labels from the index
  matching the last token (≤ 100).
- `run(project, prefix, line)`: stash `line` in `pending.run_anything`, `host::schedule("gd.ra", 250)`, return `true`.
  On `Timer("gd.ra")` (an interactive event call) → `build|test|run` via §4.4.3 with the user's argv verbatim
  (`split_shell_words`), `sync` → `Request::Sync`, `query` → `Request::Command{args, channel: "Bazel"}`.
  U-2 is **source-verified**: `run()` gets `client = Some(window)`, `schedule` stores that client, the timer event is
  delivered with `interactive = true`, so `start_run`'s `require_window()` passes (`OI/crates/ide-host/src/plugins/
  mod.rs:1656-1675, 2372-2385`, `OI/crates/ide-plugin/src/runtime.rs:1538-1550, 2597`, `wit_host.rs:609-623`).
  The fallback (notification with action "Run" → command → `start_run`) is implemented too, selected by one
  `const RA_VIA_TIMER: bool = true` in `run/anything.rs`, with MockHost tests for both paths; WP14 confirms at runtime.

#### 4.4.7 Run-configuration argument completion
`complete(project, config, "arguments", text, caret)`: token under caret → labels (`//`, `:`, `@`) from the index; `--`
flags from `gd_bazelrc::flags::for_command(<first word or config mode>)`; ≤ 200 items, 300 ms.

#### 4.4.8 Coverage (Later, B15)
Command `coverage-target`: plugin job `bazel coverage --combined_report=lcov [--instrumentation_filter=…] <labels>`;
read `<output_path>/_coverage/_coverage_report.dat` (grant) → `gd_bep::lcov` → editor decorations set `gd-coverage`
(`added` style for hit lines, `removed` for missed) on open files + a "Coverage" tab in the targets view group; command
`coverage-clear`.

### 4.5 Gutter

#### 4.5.1 BUILD files (`gutter_actions` for `starlark`)
Only for files whose `file_kind` is `Build`. For each `query::build_targets` entry (top-level call with `name="lit"`):
- kind from the index (`label = //<pkg>:<name>`), else `index::guess_kind(callee)`;
- test → icon `run`, tooltip "Test //pkg:name"; executable → `run`, "Run //pkg:name"; otherwise
  `icons/build.svg`, "Build //pkg:name";
- `command = "gutter"`, `argument = {"root","label","kind","file","line"}` (JSON).
Clicking runs `gutter`, which shows `host::pick` with: primary action (Test/Run/Build), Build, Save as run configuration,
Copy label, Show in Bazel view, "Debug…" (explanation, §4.4.5). Picking runs §4.3/§4.4.3.

#### 4.5.2 Source files (`java`, `kotlin`, `python`, `go`, `cpp`, `c`, `scala`)
- Workspace-relative path → `TargetIndex::targets_for_file`; none → no actions (cheap early exit).
- `detect::scan(lang, text)` (cached by document version) → entries:
  Java/Kotlin/Scala `@Test`/`@ParameterizedTest`/JUnit3 `testX` methods and their classes, `main`; Go `func TestX(t
  *testing.T)` and `t.Run("sub", …)` chains, `func main` in package main; Python `def test_*`, `class Test*`/
  `unittest.TestCase` subclasses and methods, `if __name__ == "__main__":`; C/C++ `TEST`, `TEST_F`, `TEST_P`,
  `TYPED_TEST`, `TYPED_TEST_P`.
- Candidate targets: test entries → owning test targets (else `executables_for_file` tests); `Main` → owning binaries
  (else `executables_for_file`); then `detect::filter_candidates` (HG `JvmEntryPointMatcher`: the class under the caret
  vs. each target's `test_class`/`main_class` or derived class — matching targets win, else all are kept; Python `Main`
  only in a target's `main_file`). Filter = `filter::for_entry` (hirschgarten-run-ui.md §4.3: `com.x.FooTest.testBar$`,
  Go `^TestX$/^sub$` (each level anchored and escaped, spaces → `_`), pytest `--test_arg=<path>::Class::func`, unittest
  `Class.func`, gtest `Suite.Name` / `*/Suite.Name/*` (TEST_P) / `Suite/*.Name` (TYPED_TEST) / `*/Suite/*.Name`
  (TYPED_TEST_P)).
- One action per entry line: icon `run`, tooltip "Bazel: test FooTest.testBar (//pkg:foo_test)" or "(3 targets)";
  argument JSON `{root, labels[], mode, filter}`; click → pick when several targets, then §4.4.3.
- Built-in run gutters of the IDE may also appear (H12, [U-9]).

### 4.6 Targets tool window, status items, search

**View `targets`** (`render`): flat `TreeItem` list, parents first, ≤ 20 000 items.
- Keys: `d:<dir>` (directory that only contains packages), `p:<pkg>` (package; label `//pkg`), `tt:<label>` (test),
  `tb:<label>` (binary), `tl:<label>` (other rule); external targets are omitted in MVP (hirschgarten shows main-repo only).
- Lazy: initially top-level dirs/packages (`expandable`, not expanded); `Expand(key)` adds the key to
  `TreeState.expanded` and calls `refresh_view`; children = sub-dirs/packages + targets of that package (sorted by name).
- Filter (toolbar button `filter`) cycles All → Runnable → Testable; status line "1,234 targets · synced 5 min ago ·
  filter: testable" or "Syncing… 120/400" or "Not synced".
- Toolbar: `sync` (icon refresh), `sync-build`, `filter`, `collapse`, `open-pv`.
- `Activate(key)`: `tt` → test; `tb` → run; `tl` → jump to the BUILD definition; `p`/`d` → toggle expansion.
- Context menus: §3.8 (`viewItemKind` = key prefix).
- Badge (`set_view_badge`, window-bound calls of that root only): "!" while out of date or after a failed sync;
  cleared after success.
- **Details** (`detail(view, key)`): tab "Info" (`Pane::Text`: label, kind, tags, test/main class, BUILD file, srcs ≤ 50,
  dependency count), tab "BUILD" (`Pane::Text`: the rule call text), tab "Query" (`ProcessLog{program: <bazel>,
  args: ["--noblock_for_lock", "query", "--output=build", label]}`), tab "Deps" (`ProcessLog{args:
  ["--noblock_for_lock", "query", "deps(<label>)", "--output=label_kind"]}`) — the IDE runs the program itself (needs
  the process grant). Toggles are not used for these (`LogToggle.args` are **appended**, `SDK/src/details.rs:9-11`).
  While `engine.busy(root)` both return `Pane::Message("Bazel is busy (sync/build running) — try again when it
  finishes")` instead of a `ProcessLog`; if another command holds the lock anyway, `--noblock_for_lock` makes Bazel exit
  9 within ≈ 0.1 s printing `Another command (pid=N) is running. Exiting immediately.` in the log, without restarting
  the server [U-23, verified by WP0.5].

**Status items** (both per window, `set_window_status_item_menu`, set only in calls bound to that root's window, §3.4):
`bazel`: text "Bazel: synced" / "Bazel: syncing 120/400" /
"Bazel: out of date" / "Bazel: sync failed" / "Bazel: not synced"; menu = header "Bazel", Sync, Build and Sync, Refresh
target list, Cancel (when busy), separator, Show log, Open project view, Settings, Grant permissions (if missing).
State is encoded in the text (the SDK `StatusItem` has only `text`, `tooltip`, `command`).
`bazel-file` (on `editor-focused`): text = short label of the first owning
target (hidden when none); menu = per direct target a header + Build/Test/Run/Copy label/Jump to BUILD, then a
separator and the executable dependents (≤ 5).

**Search Everywhere** (`search("targets", q, limit)`): `TargetIndex::search` → `SearchItem{title: label, description:
kind, target: Location(BUILD file, name range) if cheaply known else Command{"jump-to-build", label}}`.

### 4.7 BUILD / .bzl / MODULE.bazel editing (language `starlark`)

#### 4.7.1 Syntax provider
`highlights` = `gd_starlark_syntax::highlight::highlights` mapped to SDK kinds (keywords incl. `load`, `def`, `None/True/
False` → `keyword`/`constant`; strings, numbers, comments; `def` names → `function`; calls → `function-call`; known
builtins → `builtin`; operators/punctuation). `outline` = `outline::outline` (defs, type aliases, top-level assignments,
BUILD rule targets with detail = rule kind). `folding` = `folding::folds`. All UTF-8 offsets, sorted, non-overlapping.

#### 4.7.2 Completion (`completion`)
In order of the hirschgarten contributors (hirschgarten-languages.md §11): builtin functions for the file's environment
(statement position: all; expression position: only functions with a return type); named arguments of the called builtin
or user `def` (minus those already given; snippet insertion rules); names visible in scope; `load()` symbols of the
loaded file; `load("…")` paths = `.bzl` labels of known repos; label strings in lists = targets from the index and
targets parsed from the current file and package (`:name`), relative-first; package files for `srcs`/`hdrs`/`src`/`data`
(extended vs HG); visibility values (`//visibility:public|private`, `//pkg:__pkg__`, `//pkg:__subpackages__` built from
**packages**, fixing the HG quirk). No auto-popup inside numbers.

#### 4.7.3 Navigation, hover, signature help, links, highlights, selection
- `definition`: label strings → target `name` literal (BUILD parsed through `World::read_parsed`), file, or BUILD file
  (macro-generated targets); `load` file/symbols; identifiers → binding (incl. through `load` to the other file);
  `a.b` on `struct(...)` assignments; `archive_override/git_override` → `bazel_dep`.
- `hover`: builtin function/param docs (Markdown converted from HTML), rule-call summary for label strings resolving to a
  target (kind + attributes, first 40 lines), user `def` signature + docstring.
- `signature-help`: builtins and user defs; active parameter by position/name.
- `document-links`: label strings that resolve to files (Ctrl-click opens).
- `document-highlights`, `selection-ranges` (string-content step included).

#### 4.7.4 Diagnostics (`diagnostics`, ≈ 300 ms after edits; codes = inspection ids)
MVP set: `syntax` (parser errors), `unterminated-string`, `load-placement`, `load-params`, `load-private-symbol`,
`unresolved-load-symbol`, `def-in-build`, `statement-placement`, `control-flow`, `param-validation`, `call-validation`
(builtins not shadowed by a resolvable symbol + user defs; environment availability; hirschgarten-languages.md §14.1),
`unused-declaration` (tag `unnecessary`), `glob-empty` (error when `allow_empty` is false; warning per empty include
pattern; fix), `undefined-variable`, `binding-conflict` (not BUILD/WORKSPACE), `invalid-assignment-target`,
`assignment-arity`, `dict-key`, `unsupported-python-syntax`, `reserved-keyword`.
Later: `load-cycle`, `recursion`, `mutation-during-iteration`, `frozen-mutation`, `referenced-before-assignment`,
`type-syntax`, `unavailable-type-syntax`. Messages are the English texts of `StarlarkBundle.properties`.

#### 4.7.5 Code actions
`glob-empty` → insert `allow_empty = True`; `load-params` duplicate → remove; `unused-declaration` on load symbol → remove
symbol; `call-validation` unknown named arg → "Remove argument". Non-editing actions (copy label, show in view) are
`editor.context` menu commands, not code actions (code actions must carry edits).

#### 4.7.6 Document indexer (`indexing`, files `*.bzl`, `*.bazel`, `*.bzlmod`, `*.star`)
`index()` runs on the same single instance as the editor providers, so it is **O(file) with no cross-file reads and no
dependence on the synced repo mapping** (a sync would otherwise silently invalidate keys of unchanged files). Keys are
canonical label strings (`@@<repo>//<pkg>:<name>`; main repo `@@//pkg:name`), derived only from the file's own
project-relative path (package = nearest directory known to contain a BUILD file per `BuildIndex`, else the file's
directory) and its label strings; files outside the main repo and `@repo` labels are keyed by apparent name —
external-repo keys are best effort:
- definitions: BUILD(.bazel) rule targets at the `name` literal **content** range; each `.bzl` file defines its own file
  key at range 0..0; top-level `.bzl` symbols define `<file key>#<symbol>` at the name.
- references: label-position strings → key of the canonical label (target or file; same namespace in Bazel), covering
  only the target-name part; `load()` module string → file key; load symbol strings and identifiers bound by a load →
  `<file key>#<symbol>`.
Extensionless `BUILD`/`WORKSPACE` cannot be indexed (H2): navigation into/out of them goes through the `definition`
provider and the plugin-owned `BuildIndex`.

#### 4.7.7 Rename (`rename`, 1.21)
- `prepare_rename`: locals, parameters, top-level `.bzl` symbols, load aliases, BUILD target names (the `name` literal or a
  label string resolving to a target). `None` elsewhere.
- `rename`: in-file edits; target renames validated with `validate_target_name` and conflict check in the package; other
  files: `Project::search_text(old_name, whole word, include **/BUILD,**/BUILD.bazel,**/*.bzl,**/*.bazel)` (≤ 2 000 hits)
  → parse candidates → `label_reference_edits`. Load-symbol renames update `load()` strings in loaders found the same way.
  Duplicate edits with the host's indexer rename are possible [U-4]; if observed, restrict the provider to files the
  indexer cannot see (extensionless BUILD/WORKSPACE) and local symbols.

#### 4.7.8 Semantic tokens
Mapping written with SDK enums only (`SDK/src/semantic_tokens.rs`; never hand-written strings — the wire names are
`type-parameter`, `default-library`): `NamedArgument` → `TokenKind::Parameter`, `FunctionDeclaration` →
`TokenKind::Function` + `TokenModifier::Declaration`, `BuildCallee` → `TokenKind::Function` +
`TokenModifier::DefaultLibrary` when builtin else `TokenKind::Macro`, `TypeParameter` → `TokenKind::TypeParameter`,
`TypeKeyword` → `TokenKind::Keyword`, `LoadedSymbol` → `TokenKind::Function`. One line per token (split multi-line ranges).

#### 4.7.9 Injections
`genrule(cmd = …, cmd_bash = …)` string-literal contents (also `+`-concatenations and `"sep".join([...])` parts) →
language `shellscript`.

### 4.8 buildifier formatting (`formatting` kind)
- `format(doc, range, options)`: always whole document (buildifier has no range mode).
  `Project::run_process("buildifier", ["--path=<ws-rel path>", "--type=auto"], Some(text))` — cwd = project root so
  `.buildifier.json`/tables are honoured. [U-10] If `--type=auto` is rejected, use `--type=` from `FileKind`
  (`build|bzl|module|workspace|default`).
- Exit 0 + non-empty stdout → one minimal edit (common prefix/suffix trimmed); exit 0 + empty → no edits; non-zero →
  `Err(Failed(first stderr line))`; missing grant → `Err(Denied("process:buildifier"))` + one-time notification [Grant access].
- The plugin formatter is used only after the user selects it (Settings › Editor › Code Style › Formatter › Plugin
  Formatters) or via the settings.toml patch [U-11]. Format-on-save follows the IDE setting.
- Lint on save (`buildifier --lint=warn --mode=check --format=json`) is Later (D18).

### 4.9 `.bazelproject`, `.bazelrc`, `.bazelversion` editing

**`.bazelproject`** (`gd_projectview`): highlights (section keywords, `import`/`try_import`, comments, `-` exclusions,
flags as `attribute`, labels/paths as `string`); outline (sections); completion (section names at column 0 with `: `;
values by `ValueType`: targets from the index with `-` variants, directories from `BuildIndex` package dirs and `.`,
flags valid for the section's commands minus those present, `true/false`, enum values, rule-set names); hover (section
docs from `BazelProjectViewBundle.properties`, flag help); diagnostics (problem ids of §2.4.6 incl. `# suppress:`);
code actions (merge duplicate sections, deprecated `index_*` → `index`, `python_debug_flags` → `debug_flags`);
document links and `definition` for `import` paths and targets.
Commands `pv-add-dir` / `pv-exclude-dir` apply `edit_directories` to the **active** project view via
`project.write_file` (refused while the file is dirty → notification "Save the project view first"), then mark the
project out of date. `load-project-view` stores the override and runs a full sync. `open-project-view` opens it.

**`.bazelrc`** (`gd_bazelrc::rc`): highlights (commands, `:config`, flags, values, imports, comments; unknown flags as
`attribute` + diagnostic), completion (commands at line start, configs declared in this file and imports, flags for the
line's command), hover (flag help, type, default, commands, tags), diagnostics (unknown → warning; undocumented → info;
no-op → info + fix delete; deprecated → warning; old name → info + fix rename; not applicable to command → info),
document links for `import`/`try-import` (`%workspace%` = workspace root).

**`.bazelversion`**: highlights (fork prefix, version); diagnostics for unparsable content; "newer version available"
(net) is Later (D25).

### 4.10 Error reporting

| Situation | Status item | Notification | Other |
|---|---|---|---|
| No `process:bazel`/`bazelisk` grant | "Bazel: no permission" | once per project: [Grant access] | editor features still work |
| Program pin changed / not found (host error text) | "Bazel: cannot start" | error with host message [Grant access] | |
| Untrusted project | "Bazel: restricted mode" | once: "Trust the project to run Bazel" | no processes, no configs |
| No `project.write` during full sync | "Bazel: synced (query only)" | once [Grant access] | outcome `QueryOnly` |
| Project-view problems | — | — | diagnostics in the view file |
| `.bazelbsp` in `.bazelignore` | "Bazel: sync failed" | error [Open .bazelignore] | |
| Bazel older than 7.5 / 8.2 (D11) | unchanged | warning once: "Bazel <v> is not supported; update to …" | `BadCommandLine` then reads "Bazel <v> is not supported" |
| Waiting for the Bazel server lock (`BUSY_LOCK_MARKERS`), e.g. after a cancel while the server finishes the killed command [U-6] | "Bazel: waiting for another command" | none | no watchdog; not a failure |
| Bazel exit 2 (bad command line) | "sync failed" | error: first `ERROR:` line [Show log] [Open project view] | full stderr in "Bazel" |
| Exit 1 with some targets | "synced with N errors" | warning [Show log] | sync diagnostics as warnings |
| Exit 1 without targets / fatal (36, 37, 38, 45, …) | "sync failed" | error [Show log] [Retry] | previous snapshot kept |
| Exit 39 (remote cache eviction) | unchanged | none (retried once); after a second 39: error [Retry] | |
| Exit 33 (OOM) | "sync failed" | error suggesting `shard_sync: true` [Open project view] | |
| Cancelled / killed | "cancelled" | none | |
| BEP > 16 MiB | "synced (partial)" | warning "Build event file too large; use shard_sync" | stderr-only diagnostics |
| Build failure | "Build failed" | error "Build failed: N errors" [Show log] | editor problems (`DiagSet::Build`) |

Rules: every Bazel job logs `[gleisdreieck] $ <program> <args>` and `[gleisdreieck] exit <code> (<status>) after <t>`
to channel **Bazel**; identical (title, root) notifications at most once per 60 s; persistent states live in the status
item; plugin-internal failures return `Err(Failed(msg))` from commands (shown as "<title> failed: msg") and are logged
with `host::log(Warn, …)`. Diagnostics we published are tracked per (root, set) and cleared by publishing empty lists.

### 4.11 MCP tools and skill
- `bazel_targets {query?: string, package?: string, kind?: "test"|"binary"|"any", limit?: int ≤ 500}` → JSON array of
  `{label, kind, tags}` from the index.
- `bazel_target_info {label}` → `TargetSummary` JSON + BUILD location.
- `bazel_owners {path}` → `{direct: [...], executables: [...]}`.
- `bazel_query {expression, output?: "label"|"label_kind"}` → blocking `Project::run_process` of
  `bazel --noblock_for_lock query …` (call budget ≈ 4.7 s; the host returns `Err` instead of trapping,
  `OI/crates/ide-plugin/src/wit_host.rs:2037-2061`); while `engine.busy(root)` or on exit 9 (`status_of` →
  `LockHeld`, U-23) → "Bazel is busy (a sync or build is running); try again later"; timeout → error "query did not finish within 5 s; run it in a terminal".
  Requires trust and the program grant.
- MCP calls are non-interactive: no `start_run`, no prompts (C4). A `bazel_build` tool is Later.
- `skills/bazel/SKILL.md` (`name: bazel`): how to build/test/run in this repository with `bazel`, label syntax, where
  BUILD files live, use of the MCP tools above, never editing `.bazelbsp/` or generated `.classpath`/`pyrightconfig.json`.

---

## 5. Work breakdown

### 5.0 Rules for all packages
- Each package **owns** the files listed; touching another package's files requires the architect. Shared files
  (root `Cargo.toml`, `Cargo.lock`, `NOTICE`, `clippy.toml`, `docs/DESIGN.md`) belong to WP0/the integrator. A package
  owns its crate's `Cargo.toml` **except** `[dependencies]` (it may add `[dev-dependencies]` from the §2.2 list,
  `[[test]]`/bench entries and features such as `gd-engine/fake`). **Do not add dependencies** beyond §2.2; ask first
  (Cargo.lock conflicts). Deterministic randomness and goldens come from `gd_core::testutil` / `gd_core::golden`.
- Code against the public APIs in §2.4 as frozen in **`iface-v1`** (the git tag WP0 creates); later interface changes
  only through the architect, who updates this document first.
- Until a dependency lands, use its **v0** (§5.4) or your own fakes (`MemVfs`, hand-written `TargetIndex`, recorded text
  samples). WP0 stubs are `todo!()` and must never be reached by your tests.
- Definition of done for every package: `scripts/check.sh <crate>` green — `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings` (native) and `cargo clippy --target wasm32-wasip2 -- -D warnings`,
  `cargo test -p <crate>`; the WP0 stub allow-line removed from your `lib.rs`; workspace panic lints (§2.2) pass; no
  `unsafe`; public items documented; copied third-party inputs recorded in the area's `PROVENANCE.md`; for WP1, WP3,
  WP4, WP8b, 13a-1 also `scripts/perf.sh <crate>` green.
- Timing assertions are `#[ignore]`d tests named `perf_*`, run by `scripts/perf.sh` (`cargo test --release -- --ignored
  --test-threads=1 perf_`); each asserts 3× its budget and prints the measured value. No timing assertions in plain
  `cargo test`.
- Source the toolchain first: `source <repo>/scripts/env.sh`.
- Sizes: S ≤ 3 engineer-days, M ≤ 2 weeks, L ≤ 4 weeks. Nothing is XL; XL work was split.
- Crates shared by sub-packages (`gd-sync`: WP8a/8b/8c; `gd-engine`: WP11a/b/c): `lib.rs` (module declarations and
  re-exports, written by WP0) belongs to the integrator; each sub-package owns exactly its module files.

### 5.1 WP0 — Workspace skeleton, frozen interfaces and plugin scaffolding (prerequisite; integrator; M, 2–3 days)
**Owns**: root `Cargo.toml`, `Cargo.lock`, `clippy.toml`, `LICENSE`, `NOTICE`, `README.md`,
`scripts/{check.sh,build-plugin.sh,perf.sh}`, `crates/*/Cargo.toml` `[dependencies]` + initial `src/lib.rs` stubs,
`crates/gd-core` (complete), `plugin/Cargo.toml`, `plugin/src/{lib.rs,exports.rs,state.rs,commands.rs,events.rs}`
(frozen parts, §3.1), initial copies of `plugin/plugin.toml` and `plugin/settings.schema.json` (verbatim §3.8/§3.9),
`tools/{gd-cli,xtask}/Cargo.toml` + `main.rs` (xtask: complete dispatcher, empty `gen_builtins.rs`, `gen_flags.rs`,
`gen_pv_docs.rs`; WP0 implements `check_third_party.rs`), `third_party/hirschgarten/LICENSE` + empty area dirs, `.gitignore`.
**Tasks**:
- Create every crate of §2.1 with the public types/functions of §2.4; bodies `todo!()`; **types complete** (including the
  AST statement/expression structs, `info` sub-structs from IA `ide_info.proto`, `reduce::InfoSummary`,
  `CallSignature`, `Settings`/`Engine` `Default` impls). Each stub `lib.rs` starts with
  `#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP` (clippy `-D warnings`
  rejects unused parameters of stubs; verified with 1.100.0).
- `plugin/src/exports.rs`: `register_plugin!` + every trait impl as one-line delegations to module functions that WP0
  creates as stubs in `editor/`, `run/`, `ui/`; `state.rs` with all fields and `Default` stub types per module; the
  command/event prefix routers.
- Implement `gd-core` fully (incl. `testutil`, `golden`); declare all workspace and per-crate dependencies so
  `Cargo.lock` is final; write `NOTICE` (§7) and copy hirschgarten's `LICENSE`; tag `iface-v1`.
**Acceptance**: `scripts/check.sh --all` green on the pure stub workspace (fmt, clippy native + wasm with the stub
allow-lines, tests); `cargo check --workspace --exclude gd-cli --exclude xtask --target wasm32-wasip2` passes; a wasm
build of `gd-cli`/`xtask` fails with the `compile_error!`; `cargo test -p gd-core` passes (LineIndex UTF-16/CRLF, paths,
shell words, ANSI, hashes, mutate determinism); `xtask check-third-party` runs in `check.sh`.

### 5.1a WP0.5 — Spikes that decide scope (one engineer, S, 2 days, in parallel with WP0; before WP6/WP8/WP10 freeze)
**Owns**: `third_party/intellij-aspect/**` (moved here from WP8 so the `/tmp` clone no longer matters),
`scripts/aspect-smoke.sh`, the initial `fixtures/ws-minimal/` (handed to WP12a at the end), `fixtures/recorded/VERIFICATION.md`.
**Tasks**:
1. Copy IA @7a2dc9bd `common/ intellij/ modules/ config/config.tpl LICENSE` into `third_party/intellij-aspect/` (source:
   `/tmp/hg-research/intellij-aspect`, else `git clone https://github.com/JetBrains/intellij-aspect` + checkout with
   `GIT_CONFIG_GLOBAL=/dev/null`), apply the D9 patch, write `PATCHES.md` and `PROVENANCE.md` (commit, SHA-256 per file).
2. Hand-materialise the aspect (loads fixed by hand) into a copy of ws-minimal; `aspect-smoke.sh` runs
   `bazel build --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect --output_groups=intellij-info //...` with
   Bazel 8.2.0 (`--output_user_root=/tmp/gd-e2e-bazel`) and checks every `*.intellij-info.txt` is valid JSON.
3. Verdicts (three Bazel commands each at most), written to `VERIFICATION.md`:
   - U-1 (aquery shows the aspect's FileWrites of deps with contents) and U-21 (`aquery --output=streamed_jsonproto`
     exists and carries `--include_file_write_contents` output);
   - U-22 (`bazel build --nobuild` without targets writes `OptionsParsed` to BEP; `--remote_download_regex` does not
     discard the analysis cache);
   - U-23 (`--noblock_for_lock` fails fast and does not restart the server);
   - U-8 (JDWP banner with `--test_arg=--wrapper_script_flag=--debug=<p>` + `--test_output=streamed`), U-15, U-19, U-6.
**Exit rule**: if U-1 **or** U-21 is false, A10b, `sync_aquery`, `aquery_out`, the `aquery` value of `infoSource`
(`auto` then means outputBase → query) and the two aquery scenarios of WP11b are removed from scope **before** anyone
implements them; the architect updates this document the same day.
**Outcome (2026-12-06)**: U-1 true, **U-21 false** → exit rule applied in v2.1 (A10b cut; see "v2.1 — WP0.5 exit rule
applied" at the end). Verdicts and logs: `fixtures/recorded/VERIFICATION.md`.

### 5.2 Parallel packages

#### WP1 — Starlark syntax (`crates/gd-starlark-syntax`, `third_party/hirschgarten/starlark-syntax/`, `fixtures/editor/starlark/`) — L
- **Depends on**: gd-core. **v0 (day 3)**: `lex`, `logical`, `parse`, `ast`, `query` helpers, without recovery polish.
  **Read**: hirschgarten-languages.md §2–§6, §17, §29; verify-starlark-plumbing.md §2;
  HG `intellij.bazel.languages/src/org/jetbrains/bazel/languages/starlark/{lexer/Starlark.flex,lexer/StarlarkIndentingLexer.kt,
  lexer/IndentStack.kt,parser/Starlark.bnf,parser/StarlarkParserUtil.kt,folding/StarlarkFoldingBuilder.kt}`,
  `intellij.bazel.languages/resources/messages/StarlarkBundle.properties`, `C/languages/starlark/structureView/`.
- **Tasks**: lossless lexer; logical token stream with HG bracket recovery; recursive-descent parser with HG error
  recovery and messages (incl. type syntax, lambdas, comprehensions, `*`/`**` args, soft `type`); AST + visitor;
  `query` helpers; highlights; outline; folding; selection ranges; `file_kind`; copy the parser/folding test inputs and
  `StarlarkBundle.properties` into `third_party/hirschgarten/starlark-syntax/{testdata,docs}`.
- **Acceptance**: (1) for every input under `third_party/hirschgarten/starlark-syntax/testdata/parser/{complex,
  expression,function,statement,types}` the parser reports no errors where the golden `.txt` has no `PsiErrorElement`,
  and the number of top-level statements equals the golden's count of lines matching `^  Starlark\w+\(` (depth-1 nodes,
  excluding `PsiWhiteSpace`, `PsiComment` and `PsiElement`); (2) for `parser/recovery/*` at least one error is reported
  and all later top-level statements are still present; (3) `parse` never panics on 10 000 `testutil::mutate` mutations
  of the corpus; (4) highlights tile no overlapping ranges and use only SDK kind strings; (5) folding matches the intent of
  HG `testData/starlark/folding` (calls, lists, `# region`); (6) `perf_`: 5 000-line BUILD parses in < 20 ms (release).
- **Tests**: lexer table tests (all literal forms, unterminated strings, line continuation, tabs → next multiple of 8),
  goldens in `fixtures/editor/starlark/` (`*.ast.txt`, `*.highlights.txt`, `*.outline.txt`, `*.folds.txt`).

#### WP2 — Labels and resolution (`crates/gd-label`) — M
- **Depends on**: gd-core. **v0 (day 3)**: `parse`, `patterns` (incl. quoted `query_expression`, `directory_pattern`),
  `RepoMapping`. **Read**: hirschgarten-languages.md §8, §9.3; hirschgarten-sync.md §4.3 (`targets`), §5.1, §9.1;
  HG `intellij.bazel.commons/src/org/jetbrains/bazel/label/{Label.kt,LabelValidator.kt}`, `commons/RepoMapping.kt`,
  `intellij.bazel.backend/src/org/jetbrains/bazel/workspace/BazelRepoMappingUtils.kt`,
  `C/languages/starlark/references/LabelResolveUtils.kt`, `C/languages/starlark/globbing/{StarlarkGlob,StarlarkGlobCall}.kt`.
- **Tasks**: label parser (exact HG algorithm + documented quirks), canonical/short display, repo mapping, repo-root and
  package discovery over `Vfs` (unknown-aware), `Resolver::resolve` (all branches of HG `resolveLabel`, + `Unknown`),
  file/target label computation, globs (Bazel UnixGlob semantics, sub-package boundaries, `exclude_directories`,
  allow_empty default by version and semantics flag), target patterns + pattern file + quoted query expression.
- **Acceptance**: all 11 cases of HG `ResolveFileTargetToVirtualFileTest` reproduced over `MemVfs`; label parse table
  (≥ 40 cases incl. `@@repo//...:all`, `@@rules_java+//...`, `-//x/...`, `:foo`, `sub:x`, `@foo`, spaces → error);
  external repo resolution via `canonical_to_path` and output_base fallback; `//x` inside an external repo resolves
  within that repo; unknown `Vfs` answers → `Resolved::Unknown`; glob tests (`**`, `*`, `?`, excludes, sub-package cut,
  directories excluded by default); query-expression goldens (quoting, includes-first, only-excludes → Err).
- **Tests**: as above, table-driven; no fixtures beyond `MemVfs`.

#### WP2b — Target index (`crates/gd-index`) — S, by WP2's engineer, implemented (not stubbed) by day 5
- **Depends on**: gd-core, gd-label v0, gd-bazel-cli `query_out` types (iface-v1). **Read**: §2.4.10a; hirschgarten-sync.md
  §9.2 (ExecutableTargetsComputer); HG `intellij.bazel.backend/.../ExecutableTargetsComputer.kt` if present.
- **Tasks**: everything in §2.4.10a.
- **Acceptance**: `from_query` over hand-written NDJSON (incl. `@@//` normalisation, `location` → `build_file`/`build_line`,
  `main`/`<name>.py` → `main_file`); merge precedence; `executables_for_file` HG semantics (same-package preference, cap 5);
  search ranking table; serde round trip.

#### WP3 — Builtins (`crates/gd-builtins`, `tools/xtask/src/gen_builtins.rs`, `third_party/hirschgarten/builtins/`) — M
- **Depends on**: gd-core. **Read**: hirschgarten-languages.md §7, §11 (builtin rows), §12, §14.1; HG
  `intellij.bazel.core/resources/bazelSignatures/**`, `C/languages/starlark/bazel/{BazelGlobalFunctions.kt,
  BazelBuiltinFunctionProvider.kt,BazelStardocFunctionProvider.kt,StarlarkTypeCheckFunctions.kt}`,
  `C/languages/starlark/completion/{BazelGlobalFunctionCompletionContributor,StarlarkArgumentCompletionContributor}.kt`,
  `C/languages/starlark/documentation/*`.
- **Tasks**: `xtask gen-builtins --hirschgarten <path>` producing deterministic `data/builtins.json` (dedup by content
  hash; version lists) and `data/stardoc/*.json`, recording SHA-256 of the 19 raw inputs in PROVENANCE; loader with
  per-version cache; env filtering; synthetic `load` entry; HTML→Markdown; completion/argument/signature engine;
  `select_version`.
- **Acceptance**: generated data < 6 MiB; for every shipped version, `builtins(v)` returns exactly the function/param
  set of the raw file (when `_ref/hirschgarten` exists; otherwise the recorded input hashes are checked against the
  committed PROVENANCE list); version selection table (7.4 → 7.5.0, 8.3.2 → 8.3.0, 11.0 → 10.0.0, None → 10.0.0);
  completion goldens for BUILD vs MODULE vs .bzl contexts; `glob(["$0"])` insertion; `perf_`: first `builtins()` call
  ≤ 150 ms (release).
- **Tests**: unit + goldens in `crates/gd-builtins/tests/`.

#### WP4 — Starlark semantics (`crates/gd-starlark-sema`, `third_party/hirschgarten/starlark-sema/`, `fixtures/editor/starlark-sema/`) — L
- **Depends on**: gd-core, **WP1 v0** (real parser; hand-built ASTs are not realistic for 18 inspections), WP2 v0, WP3
  (a `TestWorld` with a tiny hand-written `Builtins` until WP3 lands). Starts in earnest on day 3.
  **Read**: hirschgarten-languages.md §9–§16, §20; verify-starlark-plumbing.md §3, §5;
  HG `C/languages/starlark/{references,completion,documentation,annotation,inspection,quickFixes,rename,findusages,
  index}/**`, `L/starlark/psi/StarlarkBindings.kt`, `pluginTests/testData/starlark/{annotation,inspection,quickFixes,
  references,completion}/**`, `intellij.bazel.core/resources/inspectionDescriptions/*.html`.
- **Tasks**: scopes/bindings (Starlark spec), resolution incl. through `load`, completion, hover, signature help,
  definition, highlights, links, all MVP inspections of §4.7.4 with HG messages (read from
  `third_party/hirschgarten/starlark-syntax/docs/StarlarkBundle.properties`), code actions of §4.7.5, semantic tokens,
  rename planning + cross-file label edits, index edges (§4.7.6 keys, O(file)), injections, `CallSignature`; the
  `env_for_file_name` ↔ `file_kind` consistency test.
- **Acceptance**: each MVP inspection has ≥ 3 positive and ≥ 2 negative cases (ported from HG test data where present);
  call-validation reproduces HG §14.1 on its tests; `definition` on every label form of HG `ResolveFileTargetToVirtualFile`
  and `ExternalRepoResolveTest` scenarios (over `MemVfs`); unknown `World` answers produce no diagnostics; completion
  goldens for named args (`name = "$0"` rules), `load` symbols, `srcs` files, visibility; `perf_`: all functions < 10 ms
  on a 2 000-line BUILD (release); mutation test: no panic on 2 000 mutated inputs.
- **Tests**: `tests/` with `TestWorld` implementing `World` over `MemVfs` + recorded index; goldens in
  `fixtures/editor/starlark-sema/`.

#### WP5 — Project view and bazelrc languages (`crates/gd-projectview`, `crates/gd-bazelrc`, xtask `gen_flags.rs`, `gen_pv_docs.rs`, `third_party/hirschgarten/{projectview,bazelrc}/`, `fixtures/editor/{projectview,bazelrc,bazelversion}/`) — L
- **Depends on**: gd-core, WP2 v0. **v0 (end of week 1)**: `parse`, `load`, `derived_patterns`.
  **Read**: hirschgarten-sync.md §4; hirschgarten-languages.md §24–§26; HG
  `intellij.bazel.projectview/src/org/jetbrains/bazel/languages/{projectview,bazelrc}/**` (`README.md`,
  lexer/parser/checker/sections/imports/completion), `intellij.bazel.projectview/resources/messages/
  BazelProjectViewBundle.properties`, `L/bazelrc/**`, `C/languages/bazelrc/**`, `L/bazelversion/**`,
  `pluginTests/testData/{projectview,bazelrc,bazelversion}/**`,
  `HG/intellij.bazel.commons/src/org/jetbrains/bazel/languages/projectview/ProjectViewTargets.kt`.
- **Tasks**: `.bazelproject` lexer/parser (HG rules incl. inline-`#`), model + typed reading (scalar with > 1 item → None,
  unparsable list items dropped), imports/try_import with root-relative resolution, cycle skip, merge semantics, locate
  + template, all sections and docs, diagnostics with suppressions, completion, hover, code actions, `derived_patterns`
  (the only implementation; with `package_prefix`), `edit_directories`, `line_of_entry`; `.bazelrc`
  lexer/parser/highlight/diagnostics/completion/hover/fixes/import links; flag DB generation from `KnownFlags.kt` into
  `data/flags.json`; `.bazelversion` parsing/diagnostics; the editor sample fixtures of the three languages.
- **Acceptance**: every file in HG `testData/projectview` parses with the HG-expected section values (hand-written
  expectations); import cycle and outside-root cases; `derived_patterns` matches hirschgarten-sync.md §4.3 table
  (incl. error when only excludes, includes-first ordering, prefix "sub/" with `.` → `//sub/...`); `edit_directories`
  add/exclude/remove-exclusion cases; bazelrc parser on HG `testData/bazelrc/parser` inputs; flag DB ≥ 1 000 flags,
  lookups for `--nofoo`, `--foo=bar`, old names; diagnostics for unknown/no-op/deprecated/old-name flags with fixes;
  mutation tests for both parsers.
- **Tests**: unit + goldens under each crate's `tests/`.

#### WP6 — Bazel CLI (`crates/gd-bazel-cli`) — M
- **Depends on**: gd-core, WP2 v0. **v0 (day 3)**: builders, `status_of`, `parse_info`, `query_out` line parser.
  **Read**: hirschgarten-sync.md §2, §3, §5, §7, §12, §13; hirschgarten-run-ui.md §0; verify-process-fs.md §0, §2;
  HG `intellij.bazel.backend/src/org/jetbrains/bazel/bazelrunner/{BazelRunner,BazelCommand,BazelInfoResolver,
  ModuleResolver}.kt`, `server/bsp/managers/BazelExternalRulesetsQuery.kt`, `commons/BazelStatus.kt`, `commons/BazelInfo.kt`;
  `fixtures/recorded/VERIFICATION.md` (U-19, U-22, U-23).
- **Tasks**: everything in §2.4.8: semantics parser (incl. `disallow_empty_glob`), info parser, version gate
  (`unsupported_version_message`, `editor_version`), program choice, all builders with exact flag order (startup vs
  command options, quick-sync query, options probe, effective-option merge), argv validation (256 × 4 096), status mapping
  per command (incl. 9 → `LockHeld`), query/mod output parsers. (`sync_aquery`/`FileWriteStream` were cut by WP0.5.)
- **Acceptance**: golden argv for each builder (incl. `build_flags` vs `sync_flags` order, `--build_tag_filters` merge with
  probe/flags values, `--remote_download_regex` on ≥ 7, `--build_manual_tests`, pattern-file switch when > 200 targets,
  `--noblock_for_lock` before the command); `status_of` table incl. 3 for test vs query, 9, 39, 36/37/38/45; info/semantics
  parsing on recorded outputs of Bazel 8.2.0 (7.x/9.x when recorded; hand samples until WP12a); `dump_repo_mapping`
  multi-line zip; show_repo text + JSON; mod graph direct deps incl. missing `apparentName` (Bazel ≤ 7.4.1);
  streamed_jsonproto query line parsing on the WP0.5 sample shape (`type`, `rule.{name,ruleClass,location}`,
  `rule.attribute[].{name,type,stringValue,stringListValue,explicitlySpecified,nodep}`; unset attributes absent; the
  extra `$rule_implementation_hash` attribute ignored; `location` absolute); mutation tests for every parser.
- **Tests**: unit + `tests/data/` samples.

#### WP7 — BEP, diagnostics, test reports (`crates/gd-bep`) — M
- **Depends on**: gd-core. **v0 (end of week 1)**: `BepReader`, `BepModel`, `console`.
  **Read**: hirschgarten-sync.md §8, §11; hirschgarten-run-ui.md §3; verify-process-fs.md §3.5;
  HG `intellij.bazel.backend/src/org/jetbrains/bazel/server/{bep/*,diagnostics/*}`, `backend/run/testResults/TestXmlParser.kt`,
  `HG/protobuf/src/proto/.../build_event_stream.proto` (field names for proto3 JSON camelCase).
- **Tasks**: incremental NDJSON reader (re-read of growing file, partial last line, event-by-event decoding), payload
  decoding for all listed events, model with named-set closure, `test_xml_locations`, `failure_notes`, URI/path
  resolution, compiler/Bazel message parsers (HG regexes, continuation rules, caret column, dedup), streaming parser,
  progress/phase parsing, console line classification incl. shard/run/attempt variants, JUnit XML, LCOV.
- **Acceptance**: parses recorded BEP JSON (hand-written samples covering every payload until WP12a);
  `output_group_files("intellij-info")` equals the expected set on a multi-level named-set sample; `test_xml_locations`
  on a sharded + `--runs_per_test` sample; `failure_notes` ignores NO_ANALYZE/NO_BUILD/SKIPPED; compiler parsers on javac,
  kotlinc, clang, gcc, go, rustc-like samples produce exact (path, line, col, severity, message); console classification on
  sharded/flaky/failed-to-build transcripts; JUnit parser on Bazel JUnit4, rules_go, pytest xunit1, gtest XML samples;
  mutation tests for BEP/JUnit/console parsers.
- **Tests**: unit + `tests/data/`.

#### WP8a — Aspect materialisation and rule sets (`crates/gd-sync` modules `aspect`, `rulesets`; `scripts/aspect-smoke.sh` extension) — M
- **Depends on**: WP0.5 (vendored IA), gd-core, WP2 v0, WP6 v0 (`ShowRepo`, `ModuleDep`). **Read**: hirschgarten-sync.md
  §5–§6; IA `sdk/lib/{deploy,config,loads,transformers,definition}.kt`, `config/config.tpl`; HG
  `intellij.bazel.backend/src/org/jetbrains/bazel/server/sync/ProjectResolver.kt:118-145`,
  `.../BazelBspAspectsManager.kt:80-117`.
- **Tasks**: `materialize` with all load transformers; `aspect_label`; `rewrite_load_line`; `rulesets::{repos_to_show,
  detect}` (exact `calculateRulesets`).
- **Acceptance**: golden `materialize` trees for the three configs of §2.4.10; hand-written load-rewrite table tests
  citing IA `sdk/lib/{loads,transformers}.kt` file:line per case (IA has no `sdk/lib` unit tests at 7a2dc9bd);
  rule-set table incl. protobuf 21 → PROTO dropped and LEGACY_RULES_PROTO/builtin used with no `@protobuf//bazel` load in
  the golden, `repo_name = "io_bazel_rules_go"` matched by URL; **A1 (live)**: `scripts/aspect-smoke.sh` materialises
  with `materialize()` (not by hand) into a temp copy of `fixtures/ws-minimal`, builds with Bazel 8.2.0, and every
  produced `*.intellij-info.txt` parses with `info::parse_json`.

#### WP8b — Target info, graph, snapshot (`crates/gd-sync` modules `info`, `reduce`, `paths`, `graph`, `scope`, `snapshot`, `index_from_graph`) — L
- **Depends on**: gd-core, WP2 v0, WP2b, WP5 v0 (`ProjectView`), WP6 v0, WP7 v0 (types). **Read**: hirschgarten-sync.md
  §6, §8–§9; IA `sdk/proto/{ide_info,common}.proto`; `fixtures/recorded/VERIFICATION.md` "Aspect smoke" (WP0.5 JSON
  observations: `None` fields are **absent**, not `null`; enum value 0, e.g. `dependency_type` compile, is absent;
  main-repo labels `//pkg:name`, external `@@canonical//…`; one label can have two infos in different configurations,
  e.g. target and exec `00000f2`).
- **Tasks**: info serde + textproto fallback; `reduce`; path resolver; graph + roots + import depth + executables +
  `unknown_repos`; scope classification (incl. `.bazeliskrc`, `*.MODULE.bazel`) + sharding; `index_from_graph` (BUILD
  file names); snapshot merge + `ShardWriter`/`ShardReader`.
- **Acceptance**: `TargetGraph::imported` BFS cases (depth 0/1/−1, exported deps; `Roots::Bep`);
  `reduce` keeps exactly the fields consumers need (golden per language from WP0.5's smoke output); `parse_json` accepts
  absent optional fields/enum zero values and a label present in two configurations; snapshot shard round
  trip at 1 MiB shard size; memory acceptance of §2.4.10 (≤ 128 MiB peak for 50 000 synthetic targets) and `perf_`
  budgets; mutation test on `parse_json`; later re-run against `fixtures/recorded/bazel-8.2.0/ws-multilang/infos/`.

#### WP8c — Project model (`crates/gd-sync` module `model`) — M, assigned to WP9's engineer
- **Depends on**: WP8b types (iface-v1), WP5 v0. **Read**: verify-project-model.md §b–§c; HG
  `java/intellij.bazel.java.sync/src/workspace/importer/{SourceRootBuilder,JavaSourceRootMerger,JvmBuildTargetResolver,
  DependencyBuilder}.kt`, `python/backend/src/BazelPythonWorkspaceImporter.kt`.
- **Tasks**: `package_reads_needed` + `build` for Java/Kotlin/Python (Go model data only).
- **Acceptance**: `ProjectModel` for a hand-written ws-multilang summary set: expected source roots (`java/` root, test
  attribute, nested excluding), libraries (external guava with source jar), Python extraPaths; ambiguous roots resolved
  from a provided `packages` map and by convention when it is empty.

#### WP9 — Model writers (`crates/gd-model-writers`) — S/M (same engineer as WP8c)
- **Depends on**: gd-core, gd-sync model types (iface-v1). **Read**: verify-project-model.md (all; §a.3 hazards, §b
  templates, §c), hirschgarten-sync.md §9.3–§9.4.
- **Tasks**: `.project`/`.classpath` generation (escaping, ordering, nested-root `excluding`, test attribute, lib
  `sourcepath`, JRE container, output dir), ownership helper, pyright full/merge, settings.toml patch with `toml_edit`
  (preserve comments, array merge with dedup, repeat `files.exclude` defaults if that key is touched, refuse to write when
  the existing file does not parse — return an error instead), `.gitignore` patch, `compile_commands` writer.
- **Acceptance**: XML output well-formed (parsed back with quick-xml in tests) and byte-stable; settings patch on 6
  existing-file scenarios (absent, empty, with comments, with conflicting `excluded`, invalid TOML, with `[languages.java]`)
  produces the expected text; pyright merge keeps user keys.
- **Tests**: unit + goldens.

#### WP10 — Run/test mapping (`crates/gd-runtest`) — L
- **Depends on**: gd-core, WP2 v0, WP2b, WP6 v0 (`Common`), WP7 v0 (console, junit, `test_xml_locations`).
  **Read**: hirschgarten-run-ui.md (all); verify-run-test-ui.md §0, §1, §3, §4, §6, §7, §16; HG
  `java/intellij.bazel.java.core/src/java/ui/gutters/*` (incl. `JvmEntryPointMatcher.kt`),
  `java/intellij.bazel.java.core/src/jvm/run/JvmRunHandler.kt`, `golang/.../run/BazelGoRunConfigurationProducer.kt`,
  `python/.../run/PythonBazelRunUtils.kt`, `clion/intellij.bazel.clion.test.google/src/GoogleTestSupport.kt`,
  `core/utils/ExecutableInfo.kt`, `core/run/config/TargetListParser.kt`, `javacore/jvm/run/DefaultJvmTestRerunExtension.kt`;
  `fixtures/recorded/VERIFICATION.md` (U-8, U-15 per-language table).
- **Tasks**: config ids + per-config BEP names; per-language source scanners; entry-point/main-file matching; filters
  (entry + rerun, corrected Go and gtest forms); argv builder incl. language env, user env mapping,
  `--remote_download_regex`, debug patch; export list composition and validation; `TestStreamParser` (block/summary
  detection incl. shard/run variants, `text` parsers per language, JUnit enrichment via `TargetLookup`, parent-first
  invariant, id scheme of §4.4.4); `select_tests`; `--script_path` parser.
- **Acceptance**: ids always match `[a-z0-9][a-z0-9._-]{0,63}` (property test over 10 000 `testutil::Lcg` labels);
  scanner goldens for Java (nested classes, JUnit3/4/5), Kotlin (backtick names), Go (subtests), Python (pytest/unittest),
  C++ gtest (TEST/TEST_F/TEST_P/TYPED_TEST/TYPED_TEST_P); `filter_candidates` on "one `java_test` per class with
  `glob(["*.java"])`" → exactly one target, and on a py_binary with three files → `Main` only in the main file; filter
  strings as hirschgarten-run-ui.md §4.3 except the two documented corrections; debug argv golden asserting no
  `--test_output=all` and no `--java_debug`; parser on recorded transcripts (incl. sharded and flaky) emits valid trees
  (no child before parent, unique ids) and correct statuses; the U-15 caveats of §4.4.4: Java dots-only text +
  per-method XML → cases only from XML, flaky attempts with identical headers numbered by count, Bazel's generic
  one-testcase XML (unittest, sh) never replaces text-derived cases, `lang_env(Go)` = `GO_TEST_WRAP_TESTV=1`;
  `select_tests` argv for JVM/Go/Python/gtest; script parser on bash scripts for a binary and a test.
- **Tests**: unit + `tests/data/` (transcripts recorded by WP12a; hand-written until then).

#### WP11a — Engine core (`crates/gd-engine`: `HostIo`, `persist`, `fake`, job runner, queue, persistence, recovery) — M
- **Depends on**: iface-v1 of all non-editor crates. **Read**: verify-process-fs.md (all), this document §3.2–§3.6, §6.7;
  `fixtures/recorded/VERIFICATION.md` U-6 (a killed command keeps running on the server; the next job waits on the lock).
- **Tasks**: `HostIo`, `persist::{names,keys}`, `Effect` (serde), `Engine` skeleton with per-root queues and per-root
  `tick`, spawn/poll/drain loop, kill/release discipline, BEP polling, meta commit order, interrupted-job recovery,
  notification rate limiting, time slicing (≤ 200 ms CPU per tick via `now_ms`), `fake::FakeIo` replaying §6.7
  transcripts (incl. `writes`) with a stepped clock.
- **Acceptance**: never more than one Bazel process per root; never more than 4 live handles; every handle released after
  exit; `close_project` kills only that root's processes; drain loop empties a 20 MiB lossless transcript in ≤ 10 ticks;
  golden effect JSONL for a trivial `Request::Command` job.

#### WP11b — Sync state machines (`crates/gd-engine` modules `sync/**`) — L
- **Depends on**: WP11a, WP6 v0, WP7 v0, WP8a/WP8b (v0 or iface-v1 + fakes), WP5 v0. **Read**: hirschgarten-sync.md
  §7–§10; this document §4.1–§4.2, §4.10; `fixtures/recorded/VERIFICATION.md` (U-6, U-19, U-22).
- **Tasks**: quick sync, full sync S0–S11 (incl. S2b probe, S5 mod graph/show_repo, S8a local repos, time-sliced S8b
  reads, one shard per tick), partial sync merge, info-source selection.
- **Acceptance** (scenario tests with golden `Effect` JSONL): first open without grants; first open with grants (quick →
  full); sync success writing all files in commit order; exit 1 with infos → partial; fatal keeps previous snapshot;
  cancel mid-build; next job after a cancel waits on the lock (`BUSY_LOCK_MARKERS` → "waiting for another command",
  no failure, U-6); partial sync merge; missing `project.write` → `QueryOnly`; `infoSource = auto` with `fs.read`
  denied → `QueryOnly` + one grant notification; first quick sync without `.bazelbsp/` (expected `Skipping
  '//.bazelbsp/...'` line, exit 3 → success, no diagnostic, U-19); interrupted job recovery; unsupported Bazel version
  warning; project below the workspace root (prefix applied to query and aspect label); memory acceptance through FakeIo.

#### WP11c — Builds, changes, run configs, model requests (`crates/gd-engine` modules `build.rs`, `changes.rs`, `runconfigs.rs`, `model_write.rs`) — M
- **Depends on**: WP11a, WP8c/WP9 (iface-v1), WP10 (`configs::export`). **Read**: this document §4.2.4–§4.3, §4.4.1.
- **Tasks**: `Request::Build` and `Request::Command` jobs, gazelle, file-change classification (incl. ignoring BUILD
  changes during S3–S9), auto partial sync debounce, `runconfigs-<h>.json`, `WriteModel`, `ApplyIdeSettings`,
  `AddGitignore` requests.
- **Acceptance**: BUILD change with `autoSync=notify|partial`; build with compiler errors → diagnostics replaced on the
  next build; `failure_notes` diagnostics; exit 39 retried once; model-write ownership cases (ours/user/absent).

#### WP12a — Fixtures and stage-1 recording (`fixtures/{ws-minimal,ws-multilang,recorded}/**`, `scripts/record-fixtures.sh`) — M, week 1
- **Depends on**: WP0.5 (ws-minimal v0, vendored IA). **Read**: §6.5, §6.7; hirschgarten-sync.md §7–§8; HG
  `integrationTests/testProjects/{simpleMultiLanguageTest,simpleJavaTest,simplePythonTest,starlarkResolveTest}`.
- **Tasks**: complete `fixtures/ws-minimal` (offline: `genrule`, `filegroup`, `alias`, `config_setting`, `test_suite`, a
  custom Starlark rule + macro in `defs.bzl`, a custom executable test rule writing a script, a sharded test and a flaky
  test; `.bazelversion` 8.2.0); `fixtures/ws-multilang` (copy/adapt HG simpleMultiLanguageTest — Apache-2.0, provenance in
  `fixtures/ws-multilang/PROVENANCE.md` — Java lib/bin/test, Kotlin, Python + pip dep, Go lib/bin/test, C++ lib/bin/gtest
  incl. TEST_P; `.bazelproject`); `record-fixtures.sh` (bash only, no Rust) capturing into the §6.7 layout for Bazel 8.2.0
  (7.x/9.x optional, disk permitting): info, mod (`dump_repo_mapping`, `show_repo`, `graph`), quick-sync query NDJSON,
  aspect info files via the **hand-materialised** aspect from WP0.5, BEP JSON of sync/build/test,
  `bazel test --test_output=all` transcripts per language (incl. sharded/flaky), test.xml files, `bazel run
  --script_path` scripts, FakeIo transcripts; path normalisation (`$OUTPUT_BASE`, `$EXEC_ROOT`, `$WORKSPACE`).
- **Acceptance**: recordings committed (≤ 5 MiB total, large files trimmed) with `MANIFEST.md`; every file referenced by
  WP6/WP7/WP8b/WP10 acceptance exists; never recorded with Bazel 6.1.0. WP0.5 follow-ups recorded in
  `VERIFICATION.md`: Go test transcript + test.xml with `--test_env=GO_TEST_WRAP_TESTV=1` (passing cases visible?),
  `TIMEOUT` and `SKIPPED` summary samples (not observed by WP0.5), U-19 re-run on ws-multilang (Java/Python/Go attributes).

#### WP12b — Native host, e2e and stage-2 recording (`tools/gd-cli`, `scripts/e2e.sh`) — M, after WP11b
- **Depends on**: WP11a/b (WP11c for `build`/`runconfigs` commands). **Read**: §2.4.14, §6.5.
- **Tasks**: `StdHostIo` and the `gd-cli` commands of §2.4.14; `e2e.sh` comparing `gd-cli sync` outputs (index, model,
  generated files, normalised effects) to goldens; re-record with `gd-cli record` (real `materialize()`).
- **Acceptance**: `scripts/e2e.sh minimal` passes offline after the first Bazel download; `scripts/e2e.sh multilang`
  passes with network when ≥ 5 GB are free; verdicts for [U-6], [U-15], [U-19] re-confirmed in `VERIFICATION.md`.

### 5.3 WP13 — Integration: plugin crate, manifest, package assets (`plugin/**`)
Starts right after WP0 against stubs/v0s; four engineers with disjoint files (frozen files of §3.1 are integrator-owned):
- **13a-1 Starlark editor** (L): `editor/{mod.rs,starlark.rs}`, `convert.rs`, `doccache.rs`, `world.rs`, `buildindex.rs`,
  `languages/starlark.toml`; syntax provider, starlark providers, document indexer, rename, injections. Depends on WP1 v0,
  WP3, WP4, WP2b.
- **13a-2 Other languages + formatting** (M): `editor/{projectview,bazelrc,bazelversion,format}.rs`,
  `languages/{bazelrc,bazelproject,bazelversion}.toml`, buildifier formatting. Depends on WP5.
- **13b Run/test/UI glue** (L): `run/**`, `ui/**`, `web/run-config.html`, `icons/`, `templates/`, `mcp/`, `skills/`; JVM
  debug (`run.prepare` + WP10 `debug_patch`); both Run Anything paths (`RA_VIA_TIMER`). Depends on WP10, WP2b, WP11 APIs.
- **13c Host/engine glue and manifest** (M): `lib.rs`, `hostio.rs`, `effects.rs`, the non-frozen parts of
  `commands.rs`/`events.rs` (sync/build handlers, warm-up, adoption, per-root timers), later edits of `plugin.toml` and
  `settings.schema.json` (via the integrator), `plugin/LICENSE`/`NOTICE` copies, `scripts/build-plugin.sh` usage.
  **Walking skeleton in week 1**: activate, warm-up, adoption, `sync` command → `gd.tick.<h>` → one stub job, window
  status item, one Starlark highlight via the syntax provider, built to wasm under the 12 MiB budget.
**Read**: all four `verify-*.md`; this document §3, §4; `vendor/openidea-plugin/src/{lib,host,mock,execution,views,
providers,language_features,syntax,indexing,details,semantic_tokens}.rs`; examples in `_ref/openidea/plugins/official/
{solidity,test-runner,checkstyle,todo-finder,git-toolbox}` and fixtures in `_ref/openidea/crates/ide-plugin/tests/
fixtures/{run-anything,search,detail-views,view-badge,run-output,data-tools}`.
**Acceptance**:
1. `scripts/build-plugin.sh` produces `plugin/dist/plugin.wasm` (release, wasm32-wasip2) ≤ 12 MiB (13c, from week 1).
2. Manifest lint test (§6.3) passes (13c).
3. MockHost tests (§6.2): 13c — activation does only subscriptions + `gd.warm`; adoption; `sync` command → engine spawn
   recorded with the exact argv inside `Timer("gd.tick.<h>")`; tick applying effects (window status item, output,
   notification); `ProjectClosed` kills only that root's jobs; missing-capability notifications. 13b —
   `execution_configurations` returns only valid ids and nothing without the program grant; `run.prepare` debug/run
   replies; gutter actions on a BUILD file and a Java test file (one target per class); targets view
   render/expand/filter; details tabs incl. the busy message; search; Run Anything timer path **and** fallback path;
   MCP query busy message. 13a — buildifier formatting via `on_process`; providers on sample documents (`perf_`: each
   call < 10 ms native release on fixtures); providers before warm-up answer without builtins and without panics.
4. Optional `tools/manifest-check` run against `_ref/openidea/crates/ide-extension` passes (if disk allows).

### 5.3a WP14 — Runtime bring-up (gated on access to any OpenIDEA build ≥ API 1.21; a prebuilt binary is fine — D3 only forbids building it here) — M
**Owns**: `docs/runtime-verification.md`, the §6.6 checklist.
**Tasks**: install the package; walk §6.6 and every Appendix B item marked "runtime"; record a verdict per item; file
fixes against 13a/13b/13c (e.g. flip `RA_VIA_TIMER`, U-4 rename restriction).
**Acceptance**: every runtime U-n has a verdict; M2/M3 sections of §6.6 pass.

### 5.4 Order, dependencies and milestones

```
Day 0-3   WP0 (stubs + allow-lines, exports/state/routers, plugin.toml copy, xtask dispatcher, gd-core) ─┐
Day 0-2   WP0.5 spikes (IA vendoring, live aspect smoke, U-1/U-21/U-22/U-23/U-8/U-15/U-19/U-6)  ── done: A10b cut
Day 3     v0: WP2 (parse/patterns/RepoMapping), WP1 (lex/parse/ast), WP6 (builders/status/info/query line)
Day 5     WP2b gd-index (implemented)
Week 1    v0: WP7 (BepReader/BepModel/console), WP5 (parse/load/derived_patterns); WP12a fixtures + stage-1 recordings;
          13c walking skeleton in wasm
Week 2+   WP3 ─┐
          WP1 ─┼─► WP4 ─► 13a-1          WP5 ─► 13a-2
          WP2 ─┘
          WP0.5 ─► WP8a ─┐
          WP2b, WP5v0, WP6v0, WP7v0 ─► WP8b ─┬─► WP8c ─► WP9
                                             └─► WP11b
          WP2b, WP6v0, WP7v0 ─► WP10 ─► WP11c, 13b
          WP0 ─► WP11a ─► WP11b ─► WP11c ─► WP12b (e2e)
          13c (skeleton ─► full after WP11a)
Then      WP14 runtime bring-up gates M1–M3
```
Edges in full: WP2 → WP4/WP5/WP6/WP8/WP10; WP2b → WP8b/WP10/13a-1/13b; WP3 → WP4/13a-1; WP5 → WP8b/WP8c/WP11b/13a-2;
WP6/WP7 → WP8/WP10/WP11; WP8 → WP9/WP11b; WP10 → WP11c/13b; WP11 → WP12b/13b/13c. Each v0 is "implemented, not
stubbed, unit-tested on the happy path". Critical paths: **sync** WP0 → WP6v0/WP7v0/WP2v0 → WP8b → WP11b → WP12b/13c;
**editor** WP0 → WP1v0 → WP4 → 13a-1.

Milestones (each is "the listed packages merged **and** the matching WP14 checklist section passes" once a runtime
exists; before that, "merged + MockHost/e2e green"):
- **M1 Languages**: WP1, WP2, WP3, WP4 (core inspections), WP5, 13a-1, 13a-2 → Starlark/.bazelproject/.bazelrc/.bazelversion editing.
- **M2 Sync & run**: WP2b, WP6, WP7, WP8a, WP8b, WP10, WP11a–c, WP12a/b, 13b, 13c → quick/full sync, targets view,
  status, run/test/test tree, gutters, build with problems, search, Run Anything, MCP, skill, **JVM debug**.
- **M3 Model**: WP8c, WP9, 13c (model-write path, `apply-ide-settings`, `.gitignore`) → `.classpath`,
  `pyrightconfig.json`, IDE settings patch.
- **Later**: everything marked Later in §1.3.

---

## 6. Testing and verification strategy

There is **no OpenIDEA build** locally; verification is layered so that only a short runtime checklist remains.

### 6.1 Native unit tests (every logic crate)
`cargo test --workspace` on the host. Logic crates have no SDK dependency, so all parsing, mapping, argv, test-tree and
orchestration logic is covered natively. Golden files: `UPDATE_GOLDEN=1 cargo test -p <crate>` rewrites them; reviews
diff them (`gd_core::golden::assert_golden`). Robustness: deterministic mutation tests (`gd_core::testutil::mutate`) for
every parser **and** every function reachable from an editor call (Starlark syntax + sema, project view, bazelrc,
bazelversion, BEP, JUnit, console, query NDJSON, info JSON) asserting "no panic, bounded output" — a panic in any
linked crate aborts the instance and kills running Bazel jobs (D12).
`scripts/check.sh` = `cargo fmt --check` + `cargo clippy --workspace --all-targets -D warnings` +
`cargo clippy --workspace --exclude gd-cli --exclude xtask --target wasm32-wasip2 -D warnings` + `cargo test --workspace`
+ `cargo run -p xtask -- check-third-party`. `scripts/perf.sh [crate]` = `cargo test --release [-p crate] -- --ignored
--test-threads=1 perf_` (timing tests only; 3× budget asserted, real value printed).

### 6.2 SDK MockHost tests (plugin crate)
`openidea_plugin::mock::MockHost` (native only) enforces capabilities and records calls. Use
`MockHost::install().with_capabilities(&[...])` (grants exactly the listed value capabilities, e.g. `process:bazel`),
`add_file`, `open_editor`, `on_process` (blocking runs only: buildifier, MCP query), `set_setting`, `fire_timer`,
`process_runs()`, `notifications_with_actions()`, `status_items()`, `diagnostics()`, `refreshed_views()`,
`configuration_runs()`, `timers()`. Mock children from `start`/`start_stream` print `"started: <program>\n"` and exit 0
and **cannot be scripted** (openidea-plugin-patterns.md §5): therefore orchestration correctness is proven in
`gd-engine` with `FakeIo`, and plugin tests only assert the glue (argv handed to `start` inside the right root's timer,
per-root timer re-arming, effect application, adoption). MockHost does not model window binding of timers/processes or
the 256 MiB/fuel limits; those are covered by engine tests (§2.4.10 memory acceptance) and WP14.

### 6.3 Manifest and package checks (no `openidea-plugin check` available)
A plugin-crate test parses `plugin/plugin.toml` with `toml` and asserts: id/command/view/config ids match
`[a-z0-9][a-z0-9._-]{0,63}`; categories ≤ 3; every referenced file exists (languages, icons ≤ 64 KiB, web, schemas,
templates, skill with front matter `name: bazel`); every menu/keymap command is declared; every command referenced by
notifications/gutters/status menus/console links is declared; every keymap passes a verbatim port of
`validate_binding` (`OI/crates/ide-host/src/plugins/ui_points.rs:397-421`: one or two strokes, each with Ctrl/Alt/Meta
unless a function key) — a single invalid contribution rejects the whole package (`ide-extension/src/registry.rs:265-268`);
`when` clauses use only known context keys (`resourceExtname` is `""` for dotfiles, so `.bazelproject` needs
`resourceFilename`); `plugin/LICENSE` and `plugin/NOTICE` are byte-identical to the root copies; provider kinds ⊆ the
exported-trait table of §3.12 (`EXPORTED_KINDS` in `lib.rs` shared with the test); language TOMLs contain only keys of the
verified `LanguageConfig` schema (`id, name, extensions, filenames, first-line, line-comment, block-comment, indent,
scratch-template`) and no `ui-mode`; settings schema keys equal §3.9. Optional: `tools/manifest-check` (excluded from the
workspace) path-depends on `_ref/openidea/crates/ide-extension` and runs the real `Manifest::parse` — the method
verify-starlark-plumbing §9 used.

### 6.4 Wasm build
`scripts/build-plugin.sh`: `cargo build -p gleisdreieck --release --target wasm32-wasip2`, copy
`target/wasm32-wasip2/release/gleisdreieck.wasm` → `plugin/dist/plugin.wasm`, print size (budget ≤ 12 MiB; builtins
data dominates). CI also runs `cargo clippy --target wasm32-wasip2` for all logic crates.

### 6.5 End-to-end with real Bazel (no IDE)
`/opt/homebrew/bin/bazel` is bazelisk; it downloads the version in `.bazelversion` (8.2.0 for fixtures; only 6.1.0 is
cached today and is **never** used: D11). `scripts/e2e.sh` writes `fixtures/<ws>/.e2e.bazelrc` (gitignored, imported via `try-import`) with
`startup --output_user_root=/tmp/gd-e2e-bazel` to keep disk usage contained, then runs
`target/debug/gd-cli sync fixtures/<ws> --info-source <s> --out /tmp/gd-e2e/<ws>-<s>` for `s ∈ {outputBase, query}`
and diffs normalised outputs against `fixtures/<ws>/expected/`. `--clean` runs `bazel clean --expunge` and
`bazel shutdown`. Disk: ws-minimal ≈ 0.5 GB (Bazel install base), ws-multilang ≈ 2–3 GB (JDK, Python, Go, Kotlin
toolchains) — run multilang only when ≥ 5 GB are free. `gd-cli testparse` replays recorded transcripts through
`TestStreamParser` and prints the resulting tree for review.

### 6.6 Runtime checklist (WP14; first time an OpenIDEA build ≥ API 1.21 is available)
Install the package from `plugin/` (Settings › Plugins › install from folder / `openidea-plugin link`) and walk
Appendix B items marked "runtime", plus, recording each verdict in `docs/runtime-verification.md`:
1. *Install*: package accepted (keymaps, menus, `when` clauses); activation without errors; warm-up and adoption.
2. *M1*: Starlark highlighting/completion/diagnostics/rename, `.bazelproject` completion, buildifier formatting.
3. *M2*: grant permissions; open `fixtures/ws-multilang`; quick + full sync; targets view, status item only in the Bazel
   window; open a second (non-Bazel) project and close it while a sync runs in the first — the sync survives; gutter
   test run with tree; rerun failed; JVM Debug (custom port); build errors in editor; Run Anything (timer path).
4. *M3*: settings patch + reopen; `.classpath` picked up by jdtls (Go to Definition into guava sources).

### 6.7 Recorded fixtures and FakeIo transcripts (normative; produced by WP12a/WP12b, consumed by WP6–WP11)
```
fixtures/recorded/
├── VERIFICATION.md                     # WP0.5 / WP12a/b verdicts for U-n
└── bazel-<ver>/<ws>/                   # ver ∈ {8.2.0 (mandatory), 7.x, 9.x (optional; ≈ 0.5 GB disk each)}; ws ∈ {ws-minimal, ws-multilang}
    ├── MANIFEST.md                     # how each file was produced (exact argv), normalisation applied
    ├── info.txt  semantics.txt  dump_repo_mapping.txt  show_repo.{txt,ndjson}  mod_graph.json
    ├── query.ndjson                    # quick-sync query output
    ├── infos/*.json                    # aspect info files (JSON, D9)
    ├── bep-{sync,build,test,probe}.json
    ├── test-output/<lang>[-sharded|-flaky].txt   testlogs/<lang>/test.xml   run-scripts/*.sh
    └── transcripts/<NN>-<cmd>.json     # FakeIo replay (below)
```
Transcript format (one file per process run, matched in order of `NN` by `argv_prefix`):
```json
{ "argv_prefix": ["build", "--tool_tag="],
  "chunks": [ {"stdout": "", "stderr": "INFO: Analyzed 12 targets
", "after_ms": 500} ],
  "exit": 0,                                   // or "killed"
  "writes": [ {"from_arg": "--build_event_json_file", "file": "bep-sync.json"},
              {"abs": "$OUTPUT_BASE/execroot/_main/bazel-out/…/x.intellij-info.txt", "file": "infos/x.json"} ] }
```
`writes` makes files the process produces (BEP, info files) appear in FakeIo's data dir/external fs when the transcript
reaches its exit. Placeholders `$WORKSPACE`, `$OUTPUT_BASE`, `$EXEC_ROOT`, `$DATA` are substituted by FakeIo. Effects
goldens are JSONL with durations normalised to `<T>`.

---

## 7. Licensing

- **Project license**: Apache-2.0 (`LICENSE` at the root and in `plugin/`). All copied sources are Apache-2.0 or
  BSD-3-Clause, both compatible.
- **NOTICE** (root and `plugin/NOTICE`, shipped in the package) lists:
  1. *intellij-aspect* — "Copyright 2026 JetBrains s.r.o.", Apache-2.0, https://github.com/JetBrains/intellij-aspect,
     commit `7a2dc9bdd3f75f135b1a79695fb8685f2fdb6362`; files under `third_party/intellij-aspect/` and the copies written
     into users' `.bazelbsp/`. Modified: `common/ide_info.bzl` (JSON output) and `load()` lines rewritten at
     materialisation.
  2. *proto_common helpers* in `intellij-aspect/common/third_party/proto_common.bzl` — "Copyright 2024 Google Inc.",
     BSD-3-Clause (protobuf); keep its header verbatim and include the protobuf BSD license text in
     `third_party/intellij-aspect/common/third_party/LICENSE.protobuf`.
  3. *hirschgarten* — "Copyright JetBrains s.r.o. and contributors", Apache-2.0, https://github.com/JetBrains/hirschgarten,
     commit `4ca16fd596039bd219c4b000f22984a6ba64b612`: the `fixtures/ws-multilang` workspace (adapted from
     `integrationTests/testProjects/simpleMultiLanguageTest`, provenance in its `PROVENANCE.md`), derived data (`gd-builtins/data/*` from `bazelSignatures/**`,
     `gd-bazelrc/data/flags.json` from `KnownFlags.kt`, project-view/inspection texts from `*.properties`/`*.html`), test
     inputs under `third_party/hirschgarten/**/testdata`, and Rust ports of its algorithms (label parser, indent lexer,
     parser recovery, glob, call validation, diagnostics parsers, test filters, ExecutableInfo parser, IA `sdk/lib` load
     transformers).
  4. *Bazel* — "Copyright The Bazel Authors", Apache-2.0: rule/flag documentation inside the builtins and flag data;
     `StarlarkGlob` semantics (port of Bazel `UnixGlob`); `build_event_stream.proto` field names.
  5. *rules_go* and *rules_kotlin* — "Copyright The Bazel Authors", Apache-2.0: stardoc-derived signatures.
  6. *OpenIDEA plugin SDK* (`vendor/openidea-plugin`) — Apache-2.0, tag `v0.1.58-nightly.20261205`.
- **Per-file rules (Apache-2.0 §4)**: copied files keep their license headers; modified copies get an added line
  `# Modified by gleisdreieck contributors, 2026: <what changed>` (aspect files) or a module doc comment in Rust ports
  ("Port of <HG path> (Apache-2.0, JetBrains s.r.o. and contributors); changes: …"). Generated `.bazelbsp/**` files start
  with `# Generated by gleisdreieck from JetBrains intellij-aspect (Apache-2.0). Do not edit.` followed by the original
  header. Each `third_party/**/PROVENANCE.md` records source URL, commit, path and SHA-256 of every copied file;
  `xtask check-third-party` verifies them.
- hirschgarten and intellij-aspect have no NOTICE files of their own, so only their LICENSE text and attribution must be
  carried; NOTICE above provides the attribution.

---

## Appendix A — Normative constants

| Item | Value |
|---|---|
| tool tag | `--tool_tag=gleisdreieck:<plugin version>` |
| aspect label | `//<prefix>.bazelbsp/config:aspect.bzl%intellij_aspect` |
| output groups | `intellij-info`, `intellij-build` |
| supported Bazel | 7.5+, 8.2+, 9.x (D11) |
| sync filters | `--keep_going --norun_validations --skip_incompatible_explicit_targets --build_tag_filters=[<effective>,]-no-ide --remote_download_regex=.*\.intellij-info\.txt$` |
| quick-sync query | `attr("tags", "^((?!manual\|no-ide).)*$", kind(rule, "<p1>" + "<p2>" - "<x1>")) - "//<prefix>.bazelbsp/..."`; `--output=streamed_jsonproto --keep_going --consistent_labels --proto:output_rule_attrs=<QUICK_SYNC_ATTRS> --proto:default_values=false --noproto:rule_inputs_and_outputs` |
| test download flags (≥ 7) | `--remote_download_regex=.*/test\.log --remote_download_regex=.*/test\.xml --remote_download_regex=.*/test\.lcov` |
| JVM debug (test) | `--test_arg=--wrapper_script_flag=--debug=<p> --test_output=streamed --test_strategy=exclusive --test_timeout=9999 --nocache_test_results --test_sharding_strategy=disabled` (no `--java_debug`, no other `--test_output`) |
| JVM debug (binary) | `-- --wrapper_script_flag=--debug=<p> <program args>` |
| lock-free startup option | `--noblock_for_lock` (MCP query, details tabs) |
| UI flags (plugin jobs) | `--curses=no --color=no --noprogress_in_terminal_title` |
| UI flags (Run window) | `--curses=no --color=yes` |
| timer ids | `gd.tick.<h>` (per root; 500 ms while jobs run, 250 ms while output pending), `gd.warm` (client-less warm-up), `gd.ra` (Run Anything) |
| data-dir files (`gd_engine::persist::names`) | `snap-<h>-<n>.json` / `snap-<h>-b<n>.json`, `index-<h>.json` / `index-<h>-<n>.json` / `index-<h>-b<n>.json`, `runconfigs-<h>.json`, `bep-<h>-<0..3>.json`, `bep-probe-<h>.json`, `bep-run-<hex16 of config id>.json`, `bep-run-adhoc-<0..3>.json`, `targets-<h>.txt`, `query-<h>.txt` |
| storage keys | `v1/p/<h>/meta`, `v1/p/<h>/recent`, `v1/p/<h>/pv`, `v1/p/<h>/diags`, `v1/p/<h>/notes` |
| config ids | `bz-adhoc-{test,run,build}`, `bz-t-<hex16>`, `bz-r-<hex16>` |
| view item keys | `d:`, `p:`, `tt:`, `tb:`, `tl:` |
| output channels | `Bazel`, `Bazel Build` |
| status items | `bazel`, `bazel-file` (both per window; never the global item) |
| keymaps | `Ctrl+Alt+G Ctrl+Alt+H` / `Meta+Alt+G Meta+Alt+H` (copy label); `…+J` (jump to BUILD) |
| resource limits (host) | 256 MiB memory, 5·10⁹ fuel per call, 500 ms editor hard limit, 10 000 `find_files` results, 16 timers, 8 process handles |
| diagnostic regex (compiler) | `^((?:[a-zA-Z]:[\/\\])?[^:\r\n]+):(\d+)(?::(\d+))?: ([a-zA-Z ]+): (.*)$` |
| Bazel message regex | `^(?:\(\d\d:\d\d:\d\d\)\s)?ERROR:\s*(.*)$` |
| progress regex | `\[(?<done>[.,0-9]+)\s*/\s*(?<total>[.,0-9]+)\]\s*(?<detail>.*)` |
| console label links | three rules, in this order (an overlapping later match is dropped; one rule with an optional `(?:@@?repo)?` prefix is refused by the host's backtracking estimate): `@@?//[A-Za-z0-9_\-./+]*:[A-Za-z0-9_\-./+=,@~]+` → `open-label`; `@[@A-Za-z0-9_.~+-]+//[A-Za-z0-9_\-./+]*:[A-Za-z0-9_\-./+=,@~]+` (other repositories) → `copy-label` (`open-label` opens main-repository labels only; without this rule the third would link the `//…` tail); `//[A-Za-z0-9_\-./+]*:[A-Za-z0-9_\-./+=,@~]+` → `open-label` (`events::console_links`) |

## Appendix B — Unverified assumptions register

| Id | Assumption | Verify by | Fallback if false |
|---|---|---|---|
| U-1 | **Resolved (true, WP0.5, 8.2.0)**: `bazel aquery --aspects … --include_file_write_contents` lists the aspect's FileWrite actions of transitive deps (incl. a `data` dep and an exec-config tool) with full contents (checked with whole-document `jsonproto`; the only streamable formats are binary, see U-21) | — | moot: A10b cut by U-21 |
| U-2 | **Resolved (true, WP14 runtime)**: `start_run` works from the `Timer` event scheduled by Run Anything `run()` (`bazel test //python:test` → `bz-adhoc-test` run via `gd.ra`; `docs/runtime-verification.md`) | — | (was: flip `RA_VIA_TIMER` to the notification-action fallback; not needed) |
| U-3 | **Resolved (false, WP14 runtime; host limitation)**: brackets/quotes auto-close and Enter between brackets indents, but `def f():` + Enter does not indent (`LanguageConfig` has no on-enter/indent rules; `docs/runtime-verification.md` R18) | — | applied: H3 ([#8402](https://github.com/l0ng-ai/openidea/issues/8402)) requested; nothing the plugin can do |
| U-4 | **Resolved (true, WP14 runtime)**: indexer-based rename and the plugin `rename` provider do not double-edit (3 Starlark renames, 0 duplicate or overlapping edits; `docs/runtime-verification.md`) | — | (was: restrict provider, §4.7.7) |
| U-5 | How Restricted Mode surfaces to process calls. **WP14 runtime: not testable** on the remote host, which refuses every plugin call in Restricted Mode before the plugin runs ("Project is in Restricted Mode…"; `docs/runtime-verification.md`) | desktop runtime | treat any `Denied` from `start` as untrusted (applied) |
| U-6 | **Resolved (partial, WP0.5)**: the server survives SIGKILL of the client process group, but the killed command runs on to completion; the next command waits for the lock (`Another command (pid=N) is running. Waiting for it to complete on the server …`) | WP12b re-confirms | applied: busy status via `BUSY_LOCK_MARKERS`, no watchdog, no failure (§3.4, §4.10) |
| U-7 | **Resolved (true, WP14 runtime)**: an optional `fs.read:~/.cache/bazel` grant for a path absent on the OS does not break install (`{"failed":[]}`) | — | (was: OS-specific grants as the user's choice) |
| U-8 | **Resolved (true, WP0.5)**: `--test_arg=--wrapper_script_flag=--debug=<p>` + `--test_output=streamed` (test) and `bazel run … -- --wrapper_script_flag=--debug=<p>` (java_binary) print the JDWP banner with port `<p>`; the banner repeats after a debugger detaches | WP14 runtime: banner with a custom port (5123) and a `jdb` attach + breakpoint verified; the IDE's own attach-once is not testable headless (source-verified, `javaDebug.ts`) | (was: `--jvmopt=-agentlib:jdwp=…` / `--run_under`) |
| U-9 | Built-in run gutters coexist with ours. **WP14 runtime: not testable** (this nightly's web mode renders no plugin gutters; in host mode our list is complete and jdtls sends no run code lenses) | desktop runtime | none needed |
| U-10 | `buildifier --type=auto --path=<p>` with stdin | WP13 if buildifier is installed | kind-based `--type` |
| U-11 | **Resolved (true, WP14 runtime)**: `[languages.pluginFormatters]` is honoured from the project settings file (Format Document → buildifier edits with the key only in `.openidea/settings.toml`) | — | (was: omit from the patch) |
| U-12 | **Resolved (true, WP14 runtime)**: jdtls tolerates `.classpath` libs whose jars do not exist yet and recovers by itself once they are built; after an analysis-only sync most jars are missing, so S10 notifies "Run Build and Sync to resolve libraries" (applied fallback) | — | applied: notify after a sync that did not build (libs are still written) |
| U-13 | **Resolved (true, WP14 runtime)**: writing `.classpath` gives `fsChanged` + `projectRootsChanged`, on which the window re-lists run configurations; holds with the plugin's `.gitignore` block, which no longer ignores the language-server files | — | ad-hoc configs cover it |
| U-14 | **Resolved (true, WP14 runtime)**: the client-less warm-up finds the root through `host::projects()` and preloads the index; no Bazel process before adoption; adoption on the first window-bound event | — | (was: adopt on the first user action) |
| U-15 | **Resolved (true with per-language caveats, WP0.5)**: markers incl. shard/run/flaky/cached/NO STATUS/FAILED TO BUILD observed; BEP lists test.xml for every result; Java text is dots-only, Go needs `-test.v`, Python/sh get Bazel's generic XML (§4.4.4) | WP12a (Go with `GO_TEST_WRAP_TESTV`, TIMEOUT, SKIPPED) | text-only tree |
| U-16 | **Resolved (false for dotfiles)**: `resourceExtname` includes the dot but is `""` for `.bazelproject` (`OI/src/features/plugins/uiPoints.tsx:185-189`) | — | `resourceFilename == .bazelproject \|\| resourceExtname == .bazelproject` (applied) |
| U-17 | **Resolved (true)**: `\|\|` is valid in `when`; `viewItemKind` = key part before the first `:` (`uiPoints.tsx:244`) | — | — |
| U-18 | `prepareCommand` empty reply leaves dynamic configs unchanged; snapshot args exclude appended `run.start` args. **WP14 runtime: not testable** headless (needs the window's run service) | desktop runtime | do not use prepare for dynamic configs except debug |
| U-19 | **Resolved (true, WP0.5)**: quick-sync `query --output=streamed_jsonproto` output identical on 7.5.0/8.2.0/9.3.3 apart from `location` and the rule hash; `--proto:output_rule_attrs` honoured; without `.bazelbsp/` the exclusion term yields `Skipping …` + exit 3 (§4.2.1) | WP12a re-runs on ws-multilang | (was: per-version adapters) |
| U-20 | **Resolved (false, blocker)**: every chord stroke needs Ctrl/Alt/Meta (`ui_points.rs:397-421`) | — | `Ctrl+Alt+G Ctrl+Alt+H` (applied) + lint test |
| U-21 | **Resolved (false, WP0.5)**: `aquery --output=streamed_jsonproto` does not exist on 7.5.0, 8.2.0, 9.3.3 (`Invalid output format`; valid: proto, streamed_proto, textproto, jsonproto, text, summary[, commands]) | — | applied (§5.1a exit rule, v2.1): A10b, `sync_aquery`, `aquery_out`, `Roots::Query`, `infoSource = aquery` cut; `auto` = outputBase → query |
| U-22 | **Resolved (true, WP0.5)**: `bazel build --nobuild` without targets exits 0 and writes BEP `optionsParsed` whose `cmdLine` has the rc-expanded options (`explicitCmdLine` does not); `--remote_download_regex` keeps the analysis cache | — | (was: no probe / drop the regex flag) |
| U-23 | **Resolved (true, WP0.5)**: `--noblock_for_lock` exits **9** in < 0.1 s with `Another command (pid=N) is running. Exiting immediately.`; server pid unchanged, holder unaffected | — | (was: busy check only); `BazelStatus::LockHeld` |
| U-24 | **Resolved (true, WP14 runtime, emulated + source)**: `project-tree-expanded` is posted per window after every subscription refresh (`runtimeUi.tsx:455-464`) and adopts the root at once | — | adoption on `EditorFocused`/first command (also implemented) |
| U-25 | **Resolved (true, WP14 runtime)**: the client-less `gd.warm` timer is delivered and may call `host::projects()`/read storage and data files (pre-adoption providers answer from the index only the timer preloads) | — | warm-up on the first window-bound call instead |

## Appendix C — Experimental route for Python/Go/C++ debugging (Later, B13)
`bazel run --script_path=<data>/run-<h>.sh <label>` (plugin job) writes a launcher script into plugin-dir (readable
without grants); `gd_runtest::script::parse_run_script` yields binary, cwd, env. A run configuration with program
`bash` (new optional capability `process:bash`) and args `["-c", "bash \"$0\"; exit $?", "<script>"]` keeps the real
binary a **descendant** of the run's root process, so `debugger: attach-child{kind: "python"|"go"|"native",
command-contains: "<binary name>"}` can match it (verify-run-test-ui C1). Go needs `--compilation_mode=dbg
--dynamic_mode=off`; tests need `--test_sharding_strategy=disabled` and `TESTBRIDGE_TEST_ONLY` for filters. Ship only after
H4 is refused upstream and the route is proven at runtime.


---

## Review resolution (v1 → v2)

Every claim was checked against the source before being accepted. Key ones re-verified by the architect:
`ui_points.rs:397-421` and `registry.rs:265-268` (keymaps), `types.rs:621-631` (limits), `wit_host.rs:385` (find cap),
`api.rs:3864-3876, 3928-3937, 1085-1105` and `mod.rs:2140-2150` (window binding), `api.rs:4425-4446` (test-result
routing), `wit_host.rs:609-623, 747-750` (window-only APIs), `details.rs:9-11` (toggles append), `uiPoints.tsx:185-189`
(`resourceExtname`), `KnownFlags.kt` `java_debug` and `JvmRunHandler.kt` (`--wrapper_script_flag=--debug=<p>`),
`BazelInfo.kt:70-74` (7.5/8.2 minimum), `language_features.rs:122-164` (`gutter_actions` in `LanguageFeatures`),
`actions.ts:37-41, 268` and `ConsoleView.tsx:83-86` (command `when` = enablement; console links use `executeAction`).

### Feasibility review (`docs/review-feasibility.md`)
| # | Resolution |
|---|---|
| F1 | **Accepted (blocker).** Keymaps → `Ctrl+Alt+G Ctrl+Alt+H` / `Meta+Alt+G Meta+Alt+H` (and `…J`) (§3.8); `validate_binding` port in the lint test (§6.3); U-20 resolved false. |
| F2 | **Accepted.** Per-root timers `gd.tick.<h>`, armed only from that root's window; `Engine::tick(root)`; explicit kill/release in `close_project`; self-healing re-arm; client-less `gd.warm` for warm-up; adoption model (§3.3, §3.4, §3.6, §2.4.13); H17 proposed. |
| F3 | **Accepted.** `bazel` is a per-window status item; badge/window APIs only in window-bound calls with deferred `ProjectUi.status`; `Effect::Status` lost `busy`/`error` (§4.6, §2.4.13, Appendix A). |
| F4 | **Accepted.** D12 + "resource limits" row (§3.2); infos reduced per file (`gd_sync::reduce`), no raw infos in the snapshot (v2), `ShardWriter`/`ShardReader`; aquery only as line-fed `streamed_jsonproto` (`FileWriteStream`, U-21; aquery route cut in v2.1); quick-sync query attribute limits; 128 MiB peak-heap acceptance for 50 000 targets (§2.4.10, WP8b, WP11b). |
| F5 | **Accepted.** Workspace clippy panic lints for every wasm-linked crate (§2.2), mutation tests extended to sema/projectview/bazelrc/bep/runtest (§6.1), native editor budget ≤ 10 ms, parse+highlights cached per version (§3.2). |
| F6 | **Accepted.** Saved `bazel` configs: console only, removed from the §4.4.4 parser list, B20 note; H16 proposed. The optional "pin as per-target export" idea is not adopted (recent-MRU export already covers it). |
| F7 | **Accepted.** Two globs, 10 000 cap = truncated → partial index + lazy probes; quick-sync packages primary (§3.3, `HostIo` doc, `FIND_CAP`). |
| F8 | **Accepted.** `activate` only subscribes/reads meta/arms `gd.warm`; index, `BuildIndex`, builtins loaded time-sliced (§3.6, `Engine::preload`). |
| F9 | **Accepted.** Separate "Query"/"Deps" tabs, no toggles; busy → `Pane::Message`; `--noblock_for_lock` (§4.6). |
| F10 | **Accepted.** `resourceFilename == .bazelproject \|\| resourceExtname == .bazelproject`; U-16 resolved. |
| F11 | **Accepted.** Optional `editor.read` + reason + whole-file fallback (§3.7, §3.8). |
| F12 | **Accepted.** `RunStarted`/`RunExited` subscribed in `activate` (§3.6). |
| F13 | **Accepted.** Settings per root (`ProjectUi.settings`), read in window-bound calls; `global_settings` fallback (§3.3). |
| F14 | **Accepted.** Poll loop within a ≈ 200 ms slice; 250 ms re-tick while output is pending (§3.4). |
| F15 | **Accepted.** One BEP file per per-target config (`ids::bep_file_for`), ad-hoc BEP via `start_run` extra args (§4.4.1, §4.4.3). |
| F16 | **Partly rejected.** The `when = <never true>` trick would *disable* the helper commands (`when` is enablement, `actions.ts:268`) and break gutters/console links that go through `executeAction`. Kept visible, titled "(internal)"/"…", `arg == None` handled, `open-label` argument format specified (§3.8); H15 (`hidden = true`) proposed. |
| F17 | **Accepted.** `runconfigs-<h>.json` everywhere via `persist::names`; semantic tokens via SDK enums (§4.7.8). |
| F18 | **Accepted.** Indexer O(file), no cross-file reads, no dependence on the synced mapping; external keys best effort (§4.7.6). |
| F19 | **Accepted.** `compile_error!` for wasm in `gd-cli`/`xtask` (§2.2); explicit `--exclude` kept in `check.sh`. |
| U-1/U-2 | U-2 marked source-verified; U-1 + new U-21 decided by the WP0.5 spike with a hard exit rule. |

### Parity review (`docs/review-parity.md`)
| # | Resolution |
|---|---|
| P1 | **Accepted (blocker).** `debug_patch` drops `--java_debug` and all `--test_output`, uses `--test_arg=--wrapper_script_flag=--debug=<p>` + streamed/exclusive/no-cache/no-sharding; binaries `--wrapper_script_flag=--debug=<p>` after `--`; U-8 reworded; golden test (§2.4.12, §4.4.2, §4.4.5, Appendix A). |
| P2 | **Accepted.** Quoted patterns, includes first, Err on only-excludes (`query_expression`, §2.4.3, §4.2.1). |
| P3 | **Accepted.** S5 runs `mod graph` + `show_repo` on rule-set repos; `rulesets::detect` ports `calculateRulesets` (URL, protobuf ≥ 27 gate); WP8a acceptance case (§2.4.10, §4.2.2). |
| P4 | **Accepted.** D11: 7.5+/8.2+/9.x, warning for older, no Bazel 6 paths, e2e never on 6.1.0. |
| P5 | **Accepted.** `package_prefix` in `derived_patterns`, `directory_pattern`, partial-sync patterns; `.bazelignore` checked at `info.workspace` (§2.4.6, §4.1, §4.2.2, §4.2.4). |
| P6 | **Accepted, MVP.** `entry_class_matches`/`filter_candidates`, `TargetSummary.main_file` (§2.4.10a, §2.4.12, §4.5.2). |
| P7 | **Accepted** (conditional on U-1/U-21). `outputs(".*\.intellij-info\.txt", deps(…))`, `Roots::Query`, no `--output_groups` (§4.2.3, §2.4.10). **Superseded in v2.1**: U-21 false, aquery route cut. |
| P8 | **Accepted.** test.xml location from the run's BEP (`test_xml_locations`, read in the root's tick, never in the 50 ms parser), path guess as fallback; `--remote_download_regex` for test outputs on ≥ 7 (§4.4.1, §4.4.4). |
| P9 | **Accepted.** `--remote_download_regex=.*\.intellij-info\.txt$` (+ toplevel when minimal); effective options via a `--nobuild` BEP probe (S2b, U-22) instead of `canonicalize-flags`, which does not reliably include rc files; documented gap when the probe fails. |
| P10 | **Accepted.** `TestsFailed`/`QueryPartial`, `status_of(code, cmd)`, 36/37/38/45 fatal, 39 retried once (§2.4.8, §3.4, §4.10). |
| P11 | **Accepted.** Go filter anchors each level, escapes, spaces → `_` (§2.4.12, §4.5.2). |
| P12 | **Accepted.** gtest `TEST_P`/`TYPED_TEST`/`TYPED_TEST_P` patterns (§2.4.12, §4.5.2). |
| P13 | **Accepted.** manual/no-ide filter, `.bazelbsp` exclusion, `output_rule_attrs`, `@@//` normalisation, `location` kept (§2.4.8, §4.2.1, Appendix A). |
| P14 | **Accepted.** Real BUILD file name via `BuildIndex`/query `location` in `index_from_graph` (§2.4.10). |
| P15 | **Accepted.** `editor_version` (info → `.bazelversion` → latest); `disallow_empty_glob` in semantics, precedence in `default_allow_empty` (§2.4.3, §2.4.8). |
| P16 | **Accepted.** S8a post-aspect `show_repo` for unknown canonical repos (§4.2.2, `TargetGraph::unknown_repos`). |
| P17 | **Accepted.** `.bazeliskrc`, `**/*.MODULE.bazel` watched and classified full; `*.MODULE.bazel` → Module; BUILD changes during S3–S9 ignored (§3.6, §4.2.5, §2.4.2, §2.4.4). |
| P18 | **Accepted.** `--noblock_for_lock` for MCP/details (U-23), `BUSY_LOCK_MARKERS` status for engine jobs (§3.4, §4.6, §4.10, §4.11). |
| P19 | **Accepted.** `BepModel::failure_notes` → diagnostics in sync (warnings) and builds; pattern errors on project-view lines (§2.4.9, §4.2.1, §4.2.2, §4.3). |
| P20 | **Accepted.** Shard/run/attempt/flaky/stats variants in `console::classify`; sharded + flaky fixtures (§2.4.9, §4.4.4, WP12a). |
| P21 | **Accepted.** `env` param with HG mapping and warning (§2.4.12, §3.8, §4.4.2). |

### Work-breakdown review (`docs/review-work-breakdown.md`)
| # | Resolution |
|---|---|
| W1 | **Accepted (blocker).** Frozen `plugin/src/exports.rs` with all trait impls as delegations (§3.1, §3.12, WP0). |
| W2 | **Accepted (blocker).** WP0 writes `state.rs`, prefix routers, `plugin.toml`/`settings.schema.json` copies; later changes via the integrator (§3.1, §5.1, §5.3). |
| W3 | **Accepted.** xtask dispatcher + per-owner files; `check-third-party` owned by WP0 and run in `check.sh`. |
| W4 | **Accepted.** `fixtures/editor/<lang>/` owned by the language WPs; WP12a owns ws-*/recorded. |
| W5 | **Accepted.** `third_party/hirschgarten/<area>/` with one owner each; `StarlarkBundle.properties` in starlark-syntax (§2.1). |
| W6 | **Accepted.** Crate `Cargo.toml` owned by the WP except `[dependencies]`; `gd_core::{testutil, golden}` (§2.4.1, §5.0). |
| W7 | **Accepted (blocker).** Stub allow-line incl. `clippy::todo`; `check.sh --all` green on the stub workspace in WP0 acceptance. |
| W8 | **Accepted.** AST/info/`CallSignature`/`InfoSummary` types completed or assigned to WP0 for `iface-v1`; `Default` for `Settings` (§3.9 values) and `Engine`; WP0 re-estimated at 2–3 days. |
| W9 | **Accepted.** `Request::Command{args, title, channel, diagnostics}`; `QueryPurpose` deleted. |
| W10 | **Accepted.** `model::package_reads_needed` + `build(inputs, packages)`; perf budgets for `finish`/`next_shard`/`index_from_graph`. |
| W11 | **Accepted.** `gd_engine::persist::{names, keys}`; `recent` written by 13b, read by the engine (§3.5). |
| W12 | **Accepted.** `derived_patterns` (WP5) is the only implementation; `scope::sync_patterns` removed; `env_for_file_name` ↔ `file_kind` consistency test in WP4. |
| W13 | **Accepted.** `Vfs` returns `Option<bool>`; `Resolved::Unknown`; sema suppresses diagnostics on unknown (§2.4.1, §2.4.3, §2.4.5). |
| W14 | **Accepted.** New crate `gd-index` (WP2b, implemented by day 5); `gd_sync::index_from_graph` (§2.4.10a). |
| W15 | **Accepted.** Normative transcript format with `writes` (§6.7); FakeIo replays it. |
| W16 | **Accepted.** `Effect` derives `Serialize`; JSONL goldens; stepped clock; `<T>`/path normalisation. |
| W17 | **Accepted.** Live aspect smoke test in WP0.5 (hand-materialised) and WP8a acceptance "A1 (live)" (real `materialize()`); load-rewrite tables cite IA `sdk/lib` file:line. |
| W18 | **Accepted.** Two-stage recording (bash stage 1 with hand-materialised aspect; `gd-cli record` stage 2); "`std::process`" wording dropped. |
| W19 | **Accepted.** One layout `fixtures/recorded/bazel-<ver>/<ws>/…` with `MANIFEST.md`; 7.x/9.x optional (disk). |
| W20 | **Accepted.** `perf_*` tests `#[ignore]`d, `scripts/perf.sh`, 3× budget asserted. |
| W21 | **Accepted.** Top-level count = lines matching `^  Starlark\w+\(`; goldens read from `third_party/`; builtins inputs checked by recorded hashes. |
| W22 | **Accepted.** Dated v0 deliveries and a complete edge list (§5.4); WP4 starts on WP1 v0. |
| W23 | **Accepted.** WP0.5 spike (2 days) with an exit rule for aquery; IA vendoring moved there. U-2 is source-verified, but both Run Anything paths are still built behind `RA_VIA_TIMER` (cheap insurance). |
| W24 | **Accepted.** S/M/L sizes; WP8 → 8a/8b/8c, WP11 → 11a/11b/11c, 13a → 13a-1/13a-2. |
| W25 | **Accepted.** WP12a (week 1) / WP12b (after WP11b). |
| W26 | **Accepted.** WP14 runtime bring-up (prebuilt OpenIDEA allowed; D3 forbids only building it) + 13c walking skeleton in week 1; milestones require the WP14 section once a runtime exists. |
| W27 | **Accepted.** JVM debug moved to M2 (13b + WP10); M3 = WP8c + WP9 + 13c model path; LICENSE/NOTICE identity in the lint test. |

### v2.1 — WP0.5 exit rule applied (2026-12-06)
Source: `fixtures/recorded/VERIFICATION.md` (WP0.5 spike + independent re-verification on 7.5.0/8.2.0/9.3.3).
- **U-1 true, U-21 false → §5.1a exit rule applied.** `aquery --output=streamed_jsonproto` does not exist on any
  supported version; only whole-document `jsonproto` (banned by D12/F4) and binary `streamed_proto` (no protobuf decoder
  in §2.2) carry FileWrite contents. Removed: A10b (now **Cut** in §1.3), `gd_bazel_cli::sync_aquery`,
  `gd_bazel_cli::aquery_out` (`FileWrite`, `FileWriteStream`), `gd_sync::graph::Roots::Query` (`Roots` keeps only
  `Bep`), the `aquery` value of `infoSource` (§3.9 and `plugin/settings.schema.json`; `auto` = `outputBase` if
  `stat_external(output_base)` succeeds, else `query` → `QueryOnly`), the aquery bullet of §4.2.3, the aquery
  scenarios of WP11b, `aquery_filewrites.ndjson` (§2.4.8, §6.7, WP12a), `gd-cli --info-source aquery` (§2.4.14,
  §6.5), aquery mentions in §3.2/§3.7/§6.1. Kept: `Cmd::Aquery` and `aquery_cpp_compile` for A24 (Later), with the
  note that their output must be parsed memory-bounded. No grant-free info source remains: without an `fs.read` grant
  on the output base the full sync is query-only.
- **U-22 true** (both parts): S2b reads `optionsParsed.cmdLine`; the probe's usage warning and exit 0 are expected;
  `--remote_download_regex` stays (§4.2.2, §4.2.3).
- **U-23 true**: exit code 9 → new `BazelStatus::LockHeld` (§2.4.8; WP6 `status_of` table); MCP `bazel_query` and the
  details tabs report "busy" on it (§4.6, §4.11).
- **U-6 partial**: the server survives the client kill but finishes the killed command; the next job waits on the
  lock. §3.4/§4.10: that wait is a busy status, not a hang (no 30 s watchdog); WP11b scenario added.
- **U-8 true**: debug flags unchanged; the JDWP banner repeats after a detach → WP14 checks the host attaches once
  (§4.4.5).
- **U-15 true with caveats**: §4.4.4 documents Java dots-only text (tree from test.xml), Go `-test.v` via
  `GO_TEST_WRAP_TESTV=1`, generic Bazel XML for unittest/sh, identical flaky headers; WP10 acceptance extended; WP12a
  records the Go/TIMEOUT/SKIPPED follow-ups.
- **U-19 true**: no per-version adapters; WP6 parses the observed field set. New: the `.bazelbsp` exclusion term makes
  the first quick sync (no `.bazelbsp/` yet) print `Skipping '//.bazelbsp/...'` and exit 3 — handled as expected in
  §4.2.1 (WP11b scenario).
- WP8b gets the aspect-smoke JSON observations (absent `None` fields and enum zeros, label forms, one label in two
  configurations).
- Stubs updated in the same change (`gd-bazel-cli`, `gd-sync::graph`, `gd-engine` docs, `plugin/settings.schema.json`,
  `tools/gd-cli`); `docs/WP0-NOTES.md` open issue 6 resolved, so `iface-v1` can be tagged.
