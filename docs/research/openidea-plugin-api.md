# OpenIDEA plugin API: reference notes for the Bazel (hirschgarten) port

Research notes for porting JetBrains' hirschgarten Bazel plugin to OpenIDEA as a new Rust/WASM plugin.
Everything below comes from reading the sources under `_ref/openidea` (read-only). Paths are relative to
`/Users/sirius/repos/gleisdreieck/_ref/openidea` unless stated otherwise.

Primary sources (all read in full):

- `wit/*.wit`: 35 files, package `openidea:plugin@1.21.0`.
- `plugins/README.md`: 4524 lines, the canonical plugin guide.
- `plugins/indexing.md`: background document indexers.

Secondary sources (read to fill gaps; cited where used):
`docs/en/plugins/{manifest,versioning,architecture}.mdx`, `docs/en/plugins/guides/{commands,run-targets}.mdx`,
`crates/ide-language/src/{lib.rs,plugin_point.rs,syntax/mod.rs,registry.rs}`, `crates/ide-extension/src/capability.rs`,
`plugins/official/solidity/`, `sdk/rust/openidea-plugin/src/lib.rs`.

Conventions used here:

- "README:L123" means `plugins/README.md` line 123.
- "`file.wit`:L12" means `wit/file.wit` line 12.
- **[INFERENCE]** marks a conclusion drawn from code or behaviour that the docs do not state outright.

---

## 0. TL;DR for the Bazel port

| Need (hirschgarten feature) | OpenIDEA mechanism | Verdict |
|---|---|---|
| Run `bazel`/`bazelisk` CLI | `process:<program>` capability + `process.run/run-command/run-captured` (one-shot) or `process.start/start-stream` (child handle, poll) | Supported. Must be a **trusted** project. cwd is the **project root** only (or plugin data dir). Env vars can only be **added**. 8 children max. |
| Stream build output to the user | (a) `run.start` of a plugin run configuration → native Run tool window (Stop/Rerun, console rules/links); (b) `views.open-log-tab` / Services `process-log` (IDE runs the program itself); (c) `views.open-terminal-session(-in)`; (d) `output.append` channel fed by polling a `child`; (e) `run-output` event (API 1.21, `run.output` cap) to observe Run output | Supported. Several options. |
| Parse build output (BEP) | Pass a path in `fs.plugin-dir()` as `--build_event_json_file=…` / `--build_event_binary_file`. Read it back with `fs.read-file/read-bytes` (no grant needed inside plugin-dir) | Supported **[INFERENCE: plugin-dir paths may be passed as process args, README:L434]** |
| Run configurations for targets | Static `[[contributes.runDetectors]]`; dynamic `run-configurations` / `launch-configurations` / `execution-configurations` exports; `run.upsert-configuration` (saved configs of own `runConfigTypes`); custom form web page (`runConfigTypes`) | Supported. |
| Gutter ▶ on `*_test`/`*_binary` rules | `language-features.gutter-actions` (icon `run`, runs a plugin command → `run.start`), or `hover-actions`, or code lenses | Supported. Note: `providers.line-markers` only *navigate*; clickable commands need `gutter-actions`. |
| Test tree | `framework = "plugin"` + `test-results` export (`parse` output chunks into suite/test events; `select-tests` for rerun-failed) | Supported. PTY rejected for tests. |
| Debug | `launch-configurations.debugger`: `launch(<language id>)` or `attach-child{kind}` (`dotnet/node/python/go/native`, `java` in 1.21). JDWP attach via `runConfigTypes.prepareCommand` returning `javaDebug` (1.21) | Partially. No arbitrary DAP config from plugin. |
| Starlark/BUILD language | `[[contributes.languages]]` → `languages/<id>.toml` (detection, comments, indent, `ui-mode`, LSP servers, debugger). Syntax via `syntax-provider` export (hand lexer) or `ui-mode = "Python"` CodeMirror mode. LSP: e.g. `starpls` / `bazel-lsp` declared in the toml (needs `process:` grant) | Supported. **No TextMate, no plugin-supplied tree-sitter grammar.** |
| Go-to-definition / completion / hover / references in BUILD files | `providers` (completion, definition, code-actions, line-markers), `completion-list`/`completion-resolve`, `hover-provider`, `language-features` (implementation, type-definition, symbols, links…), `rename-provider`, `document-indexer` (cross-file anchors → Go to Declaration, Find Usages, Rename) | Supported. **No direct "references" provider kind**: Find Usages only via the document-indexer graph or the LSP. 50 ms soft / 500 ms hard budget. |
| Bazel tool window (targets tree) | `[[contributes.views]]` + `view-provider` export, body `tree(list<tree-item>)`, toolbar buttons, `viewItem.context` menus, `detail = true` side panes, `views.set-badge` | Supported (declarative). Or a `web` view for custom UI. |
| Project tree filtering by targets/directories | `[[contributes.projectViewPanes]]` + `project-view-provider.modify-children` (virtual folders), file decorations / notes / icons | Supported (API 1.21). |
| File watching (BUILD, .bzl, MODULE.bazel, .bazelrc, .bazelproject) | `events.subscribe-paths(-with-options)("files-changed", globs)`; out-of-project files via `events.watch-paths` (needs `fs.read:<path>`) | Supported. |
| **Project model: source roots, jars, SDKs, module deps for Java/Kotlin/Python/Go** | **No WIT API.** The `build` interface is read-only (Maven/Gradle graph, SDK list, WAR artifacts). **But** `project.write` can write `<project>/.openidea/settings.toml`, whose `[projectStructure]` (sourceRoots, testRoots, excluded, contentRoots, libraries with jars and sources, per-module JDK) and `[languages.*]` (Java JDK, Python interpreter and sys.path, Go env → gopls `build.env`) feed jdtls, gopls and the rest | **Gap in the API, with a promising unofficial path.** See §11.3 (verify hot-reload). |
| Read files in `bazel-out`/external repos | `fs.read:<path>` grants (absolute or `~/…`, declared in manifest) and `fs.read-*`. `project.read-file` refuses symlinks escaping the root, so the `bazel-*` convenience symlinks cannot be followed through it | Supported with broad grants. |
| Sync notifications / status | `ui.notify*`, `ui.set-status-item(-menu)`, `tasks.begin` progress, `output` channels | Supported. |

---

## 1. Runtime model

### 1.1 Components and worlds

- A plugin is a **WebAssembly component** (wasmtime, component model, WASI preview 2), built for
  `wasm32-wasip2`. Base world `plugin` (`plugin.wit`:L13-50) imports 30 host interfaces and exports
  `lifecycle`, `commands`, `event-handler`.
- Each optional feature is a separate world `plugin-<x>` = `include plugin` + one export, plus an
  export-only twin used by SDK macros (`plugin.wit`:L52-246, and in `completion-list.wit`,
  `completion-resolve.wit`, `hover-actions.wit`, `rename.wit`). A component can export many optional
  interfaces at once. The Rust SDK does this with `register_plugin!(MyPlugin, providers, views, indexing, …)`
  (README:L1905, `sdk/rust/openidea-plugin/src/lib.rs`:L385).
- The host only calls optional exports that the manifest declares (provider `kinds`, views, etc.).
- **All 1.x calls are synchronous.** Host calls block the plugin instance. Providers get the **whole
  document text** on every call. WASI 0.3 async is planned for 2.0 (README:L4180-4184).
- Coordinates: 0-based lines, **UTF-16** columns everywhere (`types.wit`:L3-4). Exceptions:
  `syntax-provider` uses UTF-8 byte offsets (`exports.wit`:L33-36), and `run-configuration-completion`
  uses UTF-16 offsets into a string.
- One instance per plugin, on its own thread. Calls are **queued, never concurrent**. Commands, events,
  views and providers share memory, but a long command delays providers, which are dropped after 50 ms
  (README:L1945-1951, L3779-3780).

### 1.2 Sandbox and limits (README:L3764-3787)

- No preopened dirs, no env vars, no network, no inherited stdio. From WASI only clocks and randomness.
  `eprintln!` goes to the IDE log.
- **CPU**: fuel of about 5·10⁹ wasm instructions per call. It scales with the background wall-clock
  budget once a `tasks` handle is open and is renewed on each `task.report`.
- **Time**:
  - Commands, activation, deactivation: 5 s.
  - Editor providers: 50 ms soft (result dropped), 500 ms hard (interrupted).
  - Inside an open task: 60 s, renewed by each `report`/`is-cancelled` (`events.wit`:L111-125).
  - Formatting and code-action/file-action resolution, rename, `select-tests`: 5 s command budget.
  - Search Everywhere provider: 2 s.
  - Run Anything / run-config completion: 300 ms.
- **Memory**: 256 MiB of linear memory.
- **Crash policy**: a panic, trap, permission violation or exceeded limit drops the instance. Restarts
  back off 1 s, 2 s, … and three crashes in a row mark the plugin *Failed* for the session.
- **Idle reclaim**: an instance unused for 5 minutes is reclaimed (`deactivate` runs). Keep nothing in
  memory you can't rebuild in `activate` (README:L345-349). Reclaim **kills child processes**
  (`io.wit`:L198-201). It keeps subscriptions, watches, timers, decorations, status items, run targets,
  terminal sessions and diagnostics.
- Waiting on UI prompts (`ui.pick`, `input`, `confirm`, `pick-directory`, `pick-file`,
  `database.connect`, `commit.*`, `auth.loopback.wait`) is excluded from the budget.

### 1.3 Remote projects (README:L3749-3762)

Plugin code runs where the project is (on `openidea-server`). File, process and net calls act on the
remote machine, and `process:` programs are resolved on the remote PATH. Secrets stay on the desktop.
Project plugins (`.openidea/plugins`) don't run remotely, and storage starts empty on the server.
Several features are unavailable remotely:

- `diagnostics.problems` returns empty.
- Log tabs opened by code don't run.
- Java agents are skipped.
- Nothing is watched over the network (`watch-paths`).

### 1.4 Trust

Many calls require a **trusted project**: `process.*`, `vcs.*` reads, `build.*`, `language-servers.*`,
`run-targets`, `database`, `document-indexer`, `code.semantics`, `run.output`. In Restricted Mode,
`readOnly = false` MCP tools are hidden.

---

## 2. The manifest (`plugin.toml`)

### 2.1 Top-level fields (README:L84-135; `docs/en/plugins/manifest.mdx`)

| Field | Notes |
|---|---|
| `id` | Dotted segments of `[a-z0-9][a-z0-9_-]*`, ≤ 64 chars. The prefix before the first `.` is the publisher namespace, and signed packages must use their publisher's prefix. |
| `name`, `version` (semver), `description`, `authors`, `homepage`, `license`, `change-notes` | Plain metadata. |
| `description-file`, `change-notes-file` | Markdown files ≤ 256 KiB, with per-locale siblings. Needs `^1.18`. |
| `categories` | ≤ 3 of `languages, themes, icon-themes, linters, vcs, ai, frameworks, tools, other`. |
| `icon`, `icon-dark` | SVG ≤ 16 KiB, sanitised. Needs `^1.2`. |
| `engines.openidea` | Semver requirement on the plugin API, e.g. `"^1.21"`. **Required.** |
| `wasm` | Path to the component. Omit it for data-only plugins. |
| `activation` | List of activation events (§2.4). |
| `[capabilities]` | `required = [...]`, `optional = [...]`. `[capabilities.reasons]` (API 1.19) gives one sentence per capability, 1-500 chars, translatable. |
| `[[depends]]` | `id`, `version?` (semver req), `optional?` (API 1.5). |
| `[[extension-points]]` | `id` (must be `<plugin id>.<name>`), `description`, `required = [...]`, `fields = {name = type}`. Types: `string`, `boolean`, `integer`, `number`, `string-list` (API 1.5). |
| `[[contributes.<point>]]` | Contribution points (§2.2). |

Other manifest rules:

- All paths are package-relative and may not leave the package.
- The manifest is validated as a whole: one invalid contribution means nothing installs.
- Unknown contribution kinds are skipped with a warning (README:L128-131).
- Item ids match `[a-z0-9][a-z0-9._-]*`, ≤ 64 chars. Inside the IDE a command's action id is
  `plugin.<plugin id>.<command id>`.

### 2.2 Contribution points (complete list; README:L137-171 + manifest.mdx)

| Point | Fields | Code? | API |
|---|---|---|---|
| `commands` | `id`, `title`, `category?`, `when?`, `icon?` (1.4: built-in icon name or package SVG) | to run them | 1.0 |
| `keymaps` | `command`, `key`, `mac?` (`Ctrl+Alt+C`, chords `Meta+K Meta+C`). `key="Escape"` with a required `when` runs after the editor's Escape handling (1.10). | no | 1.0 |
| `menus` | `menu`, `command`, `when?`, `view?` (viewItem.context, customEditor.toolbar), `submenu?` (1.3, context menus), `projectViewContext?` (1.21, projectView.context) | no | 1.0+ |
| `statusBar` | `id`, `text?`, `icon?`, `iconDark?` (1.21), `tooltip?`, `command?`, `align?`, `priority?` | no | 1.0 |
| `settings` | `schema` (JSON) or `pages` (1.3: `[[contributes.settings.pages]]` `id`, `title`, `schema`, `[[…actions]]` `title`, `command`), `title?` | no | 1.0/1.3 |
| `views` | `id`, `title`, `icon?`, `location` (`left`, `right`, `bottom`, `services`), `web?`, `frames?` (1.16), `group?`, `when?`, `secondary?`, `header?` (`none`/`default`), `detail?` (1.3) | without `web` | 1.0/1.3 |
| `customEditors` | `id`, `title`, `patterns`, `priority` (`default`/`option`), `layout?` (`tab`/`split`/`preview`), `web?`, `frames?`, `binary?` (1.16) | without `web` | 1.0 |
| `projectViewPanes` | `id`, `title`, `weight?` | yes (`project-view-provider`) | 1.21 |
| `editorPanels` | `id`, `web`, `width` (40-400), `when?`, `frames?`. Needs `editor.read`. | no | 1.9 |
| `overlays` | `id`, `web`, `width`, `height` (40-800), `anchor?`, `when?`, `interactive?` | no | 1.18 |
| `dialogs` | `id`, `title`, `web`, `width` (320-1600), `height` (200-1200), `popup?` (1.21) | no | 1.18 |
| `languages` | `path` → `languages/<id>.toml` (§10) | no | 1.0 |
| `providers` | `kinds = [...]`, `languages = [...]` (`"*"` = any) | yes | 1.0+ |
| `documentIndexers` | `extensions = [...]` | yes (`document-indexer`) | 1.2 |
| `markerIcons` | `id`, `icon`, `iconDark?`, `markers?` (≤ 16 key prefixes), `tooltip?` | no | 1.3 |
| `runDetectors` | `id`, `name`, `files` (root marker files), `command` (→ `process:<command>`), `args?`, `test?`, `framework?` (`"plugin"`, 1.4), `outputMode?` (`pipes`/`pty`, 1.18) | no | 1.0 |
| `runConfigurations` | `files` (marker files gating the `run-configurations` export) | yes | 1.4 |
| `runConfigTypes` | `id`, `label`, `web`, `layout?` (`embedded`/`full`), `height?` (120-1200), `icon?`, `iconDark?`, `group?`, `command?`, `args?`, `prepareCommand?`, `matchConfigPrefix?`, `defaults?`, `ownsWorkingDirectory?`, `ownsEnvironment?`, `ownsBeforeLaunch?` (1.21), `stopCommand?` | no | 1.20 |
| `runAnything` | `prefix` (one lowercase word ≤ 32), `title?` | yes (`run-anything-provider`) | 1.18 |
| `devices` | `id`, `name`, `command`, `args?`, `appliesTo` (regex), `runArgs?`, `env?`, `prepare?` | no | 1.21 |
| `javaAgents` | `path` (jar), `args?`, `vmOptions?` (1.14), `jdk?` (1.14), `executor?` (1.18) | no | 1.10 |
| `serverCommands` | `server`, `command`, `run` (route an LSP client-side command to a plugin command; needs `lsp:<server>`) | yes | 1.9 |
| `endpoints` | `files` (globs) | yes (`endpoints-provider`) | 1.3 |
| `searchCategories` | `id`, `title` | yes (`search-provider`) | 1.13 |
| `commitChecks` | `id`, `title` | yes (`commit-checker`) | 1.3 |
| `mcpTools` | `name` (`[a-z0-9_]{1,40}`), `description`, `inputSchema`, `readOnly`, `destructive` | yes (`mcp-provider`) | 1.4 |
| `secrets` | `name`, `label`, `description?` | to use them | 1.0 |
| `snippets` | `language`, `path` (VS Code-style JSON) | no | 1.4 |
| `fileTemplates` | `id`, `name`, `extension`, `path`, `fileName?`, `variables = [{name, prompt}]` (1.3) | no | 1.0/1.3 |
| `fileIcons` | `id`, `patterns`, `icon`, `iconDark?` | no | 1.0 |
| `themes` | `path`, `editor-scheme?` | no | 1.0 |
| `iconThemes` | `id`, `label`, `path` | no | 1.0 |
| `skills` | `path` (`skills/<name>/SKILL.md`) | no | 1.15 |
| `cloneSources` | `id`, `label`, `icon?`, `web` | no | 1.21 |
| `"<owner>.<point>"` | Fields declared by another plugin's `[[extension-points]]` | no | 1.5 |

Declared contributions (commands, menus, keymaps, status items, settings, views) are live **before** any
plugin code loads (README:L214-219).

### 2.3 Menu locations (`docs/en/plugins/guides/commands.mdx`:L160-176; README:L154)

| `menu` | API |
|---|---|
| `editor.context`, `projectView.context`, `editorTab.context`, `tools` | 1.0 |
| `viewItem.context` (needs `view`; arg = item key; `when` can use `viewItem`, `viewItemKind`) | 1.2 |
| `commit.message` | 1.3 |
| `editor.title`, `mainToolbar`, `problems.context`, `searchResults.context` | 1.4 |
| `services.context`, `services.toolbar` (IDE's own Services nodes; JSON arg of selected services) | 1.18 |
| `openIn` | 1.19 |
| `runConsole.toolbar` (Run/Debug console toolbar) | 1.21 |
| `git.branches.popup`, `git.branch.context`, `customEditor.toolbar` | 1.21 |
| `database.table.context` (1.20), `database.source.context`, `database.schema.context`, `database.column.context` (1.21) | 1.20/1.21 |

Command arguments by menu:

- `projectView.context` / `editorTab.context`: `ctx.selected-paths()` lists the selection and the string
  arg is the first path (README:L1108-1109). With `projectViewContext = true` (1.21) the arg is JSON
  `{viewId, nodes:[{id, kind, path?}]}` (README:L2509-2516).
- `problems.context` / `searchResults.context`: arg is JSON `{path, line, column}` (README:L2335-2339).

`when` clauses accept:

- the built-in keys (`editorFocus`, `editorLangId == x`, …)
- `workspaceContains:<exact relative path>` (README:L221-226). Useful for `MODULE.bazel`/`WORKSPACE`.
- plugin keys `plugin.<id>.<key>` set via `ui.set-context`
- 1.21 file keys `resourcePath`, `resourceFilename`, `resourceExtname`, `resourceDir`, `resourceIsDir`,
  `resourceSelectionCount` (README:L458-461)
- `projectViewId`, `projectViewNodeKind`
- `serviceKind` and friends (services menus)
- `vim.mode`

### 2.4 Activation events (README:L330-349)

| Event | Fires when |
|---|---|
| `on-command:<id>` | the command runs (implied for every command) |
| `on-language:<id>` | a file of that language opens (`*` = any) |
| `on-file:<glob>` | a project file matching the glob opens |
| `on-view:<id>` | one of the plugin's views is shown |
| `on-schedule:<secs>` | every secs ≥ 60 → `event::scheduled`. Activates but does not keep alive. |
| `on-event:<kind>` | a workbench event of that kind (§7) |
| `on-startup-finished` | shortly after the workbench is ready (use sparingly) |

Code is instantiated lazily. Until then the plugin is *Inactive*.

### 2.5 Capabilities (README:L351-442; `crates/ide-extension/src/capability.rs`)

Every capability is checked at call time. A missing grant returns `error::denied("<capability>")` and
the plugin keeps running.

| Capability | Risk | Gates |
|---|---|---|
| `project.read` | low | `project.root/read-file/read-bytes/exists/stat/find-files/symbols/search-text/generation`, `workspace.projects`, `diagnostics.publish/problems`, `editor.open`, `views.open-location`, decorations, project-view panes, document indexers |
| `project.write` | high | `project.write-file`: create/replace text files inside open projects (never inside `.git`). API 1.3. |
| `fs.read:<path>` | high | `fs.read-file/read-bytes/stat/read-dir` and `events.watch-paths` outside projects. `<path>` is absolute or `~/…`, a dir (recursive) or a file. Symlinks are resolved before the check. `/` or `C:\` is refused. |
| `fs.write:<path>` | high | `fs.write-file/write-bytes` outside projects. Does not imply read. API 1.3. |
| `editor.read` | low | `text-editor.document/selections/visible-lines`, `editor.open-editors`, `document-at`, editor panels, syntax-decorations snapshots |
| `editor.write` | medium | `text-editor.apply-edits`, `editor.apply-edits-at` |
| `vcs.read` / `vcs.write` | low / medium | git status/log/blame/diff/remotes/roots/repository-at, `commit.pending-commit`; fetch, set-commit-message |
| `build.read` | low | `build.dependencies` (1.10), `build.sdks`, `build.artifacts` (1.21). Read-only, trusted. |
| `storage` | low | `storage.*` (64 MiB) |
| `events` | low | `events.subscribe` and most event kinds, `watch-paths` |
| `events.input` | medium | `action-performed`, `input-mode-changed` |
| `process:<program>` | high | `process.*`, `views.open-terminal*`, `open-log-tab`, Services `process-log`, run configurations, run targets, devices, language servers/debuggers in plugin language definitions. `<program>` is a bare name or an absolute path; relative paths with `/` are refused. **Derived automatically** from `runDetectors.command`, language `language-servers[].command`, `debugger.command`, and `devices.command/prepare[0]` (optional, refusable). On grant the program is resolved to an absolute path and its **content hash pinned**, then re-verified before every start. The user can choose the executable globally or per project (README:L2417-2422). |
| `lsp:<server>` | high | `language-servers.request/notify` to a running server by name; `serverCommands` |
| `code.semantics` | low | `language-servers.definition/type-definition/implementations/references/hover-info/document-symbols` (1.21) |
| `net:<host>` / `net.http:<host>` / `net:ask` / `net:setting:<key>` / `net.http:setting:<key>` | medium | `net.fetch`, `fetch-stream`, websockets; `frames` origins |
| `ipc:<path>` | high | Unix sockets / named pipes (`~/`, `$TMPDIR/`, `$XDG_RUNTIME_DIR/` expanded; `*` only in last segment). Never TCP. |
| `secrets` | medium | `{{secret:name}}` in headers, `secrets.set/delete/is-set` |
| `clipboard` / `clipboard.read` | medium | copy / read (user-initiated only) |
| `ide.commands` | high | `command-runner.execute` of IDE actions or other plugins' commands (own commands exempt) |
| `database.sources` / `database.schema` / `database.query` | medium / medium / high | database interface |
| `agents` | medium | `agents.fork-session/start-task` |
| `run.output` | medium | `run-output` events with stdout/stderr of runs and debug sessions (1.21) |
| `java.agent` | high | Derived from `[[contributes.javaAgents]]`. Must not be listed. |

Always available without a capability: logging, notifications, status bar items, tasks, output
channels, context keys, console rules/links, `ui.pick/input/confirm`, `views.*` (except where noted),
`run.*` (but the program needs `process:`), `events.schedule`, `extensions.contributions`.

### 2.6 API version gates (minimum `engines.openidea` per feature)

From README §3 changelog (L446-900), `docs/en/plugins/versioning.mdx`, and per-function "(API x.y)"
notes in the WIT. Install refuses a manifest using a feature whose minimum is above its declared range.

| API | Relevant additions |
|---|---|
| 1.0 | commands, keymaps, menus (`editor.context`, `projectView.context`, `editorTab.context`, `tools`), status bar, settings `schema`, views (tree/list/form/table/message/html), custom editors, languages, `syntax-provider`, `providers` (completion, inline-completion, code-actions, definition, line-markers), `runDetectors`, themes/icon themes/file icons/templates, `process.run`, `net.fetch`, `storage`, `events`, `tasks`, `diagnostics.publish` |
| 1.2 | manifest `icon`, `viewItem.context` menu, document indexers, `ui.pick/input/confirm`, context keys, `invocation.selected-paths` |
| 1.3 | `process.run-command/start` (child handles, env), `fs` interface (`plugin-dir`, read/write), `project.write`, `files-changed` event, `subscribe-paths`, `workspace.symbols`, semantic-tokens / hover / inlay-hints / diagnostics provider kinds, file-actions, markerIcons, settings pages, view `group`/`when`/`header`/`secondary`/`detail`, `location = "services"` + `detail-provider`, `open-log-tab` web op, web PTY, content tabs (web), endpoints, commit API, indexer Find Usages/Rename, `ui.pick-directory`, `workspace.open-project` |
| 1.4 | `run.start`, `run-configurations` export, `test-results` export (`framework = "plugin"`), `run-targets`, terminal sessions, `output` channels, `command-runner`, `language-features` (formatting, signature help, highlights, links, code lenses, selection ranges, folding, colors, document symbols, implementation, type-definition, gutter-actions), injections, snippets, `editor.title`/`mainToolbar`/`problems.context`/`searchResults.context` menus, decorations, `search-text`, `problems`, vcs log/blame/diff, MCP tools, `net.http:`, `ipc:`, `ide.commands`, `file-closed`/`settings-changed`/`run-exited`/`terminal-exited`/`content-tab-action` events, window status items |
| 1.5 | `[[depends]]`, `[[extension-points]]`, `extensions.contributions`, `ui.notify-project`, `project.read-bytes`, `net:ask`, `run-target-validation`, `register-with-overrides` |
| 1.6 | websockets, `editor.document-at/apply-edits-at`, `document-changed` |
| 1.7 | `views.open-diff` |
| 1.8 | `problems-changed`, `decorations.set-file-icon(s)` |
| 1.9 | `launch-configurations` (env + debugger), `language-servers.request/notify` (`lsp:`), `serverCommands`, editor panels |
| 1.10 | `build.dependencies` (`build.read`), `javaAgents`, `views.open-file-diff`, Escape keymaps |
| 1.11 | `ui.read-clipboard` |
| 1.12 | `ui.set-console-rules` |
| 1.13 | `searchCategories` + `search-provider` |
| 1.14 | `hover-actions`, status item menus, javaAgent `vmOptions`/`jdk` |
| 1.15 | `process.run-captured`/`start-stream` (lossless, backpressure), `caret-moved`, skills, agents fork |
| 1.16 | `completion-list-provider` (incomplete lists), `pick-file`, markdown decorations, `frames`, binary custom editors, `vcs.repository-at/roots` |
| 1.17 | `decorations.set-styled` |
| 1.18 | `execution-configurations` (output mode pipes/pty), `run.start-with-options`, `run-configuration-completion`, `runAnything`, `events.subscribe-paths-with-options` (debounce), `events.watch-paths` + `watched-files-changed`, `project.generation` + stale rejection, `project-closed`, `open-terminal-session-in`, `workspace.invoking-project`, overlays, dialogs, `services.context/toolbar`, javaAgent `executor`, `net:setting:`, `description-file` |
| 1.19 | `[capabilities.reasons]`, `settings.open/open-permissions`, `openIn` menu, `net.fetch-stream` |
| 1.20 | `runConfigTypes` (custom run-config web forms), `syntax-decorations-provider`, database table menus/schema |
| 1.21 (in development on `main`; package version of the WIT read) | `run.stop`, `run.upsert-configuration`, `run.open-edit-configurations`, `run-started` event, `run-exited` for user-launched runs, `run-output` event (`run.output`), `ui.set-console-links`, `runConsole.toolbar` menu, `prepareCommand` mode + `javaDebug` JDWP attach + `logFiles`, `ownsBeforeLaunch`, `"java"` attach-child kind, `projectViewPanes` + `project-view-provider` + `project-view.refresh/select-in`, `project-tree-expanded` event, `events.schedule/cancel-schedule` timers, `views.set-badge`, `completion-resolve-provider`, `rename-provider`, `code.semantics` LSP queries, `build.sdks/artifacts`, `text-editor.visible-lines`, `decorations.set-actionable`, settings `presentation`/`enumOptions`/`when`, `devices`, `cloneSources`, dialog `popup`, git branch menus, `open-revision-comparison`, `statusBar.icon` |

**Released vs. in-development** (README:L4149-4151):

- Released and frozen:
  - 1.0–1.10 (OpenIDEA 0.1.36–0.1.47)
  - 1.13 (0.1.49)
  - 1.16 (0.1.52)
  - 1.17 (0.1.53)
  - 1.18 (0.1.54)
  - 1.19 (0.1.56)
- In development: 1.21 (on `main`). README text is inconsistent about the status of 1.11, 1.12, 1.14
  and 1.15.

A component built against unreleased WIT will not load in released IDEs. Build against the SDK tag of
the oldest IDE you target (`docs/en/plugins/versioning.mdx`).

**Recommendation [INFERENCE]**: the Bazel port realistically needs ≥ 1.18 (watch-paths, debounce,
execution-configurations, generation) and benefits greatly from 1.21 (project-view panes, `run.stop`,
`upsert-configuration`, `run-output`, timers, `code.semantics`, badges). Target `^1.21` and track `main`.

---

## 3. Host imports (functions a plugin can call)

The format below is `interface.function(params) -> result`, then gate and notes.
`error` = `types.error` variant `denied(cap) | stale | not-found(s) | invalid(s) | cancelled | failed(s)`
(`types.wit`:L8-18).

### 3.1 `types` (`types.wit`)

- `position {line, character}`, `range {start, end}`, `text-edit {range, text}`, `location {path, range}`.
- `log-level` (trace…error), `notification-level` (info, warning, error).
- `card-action {icon?, label, tooltip?, command, argument?}` (1.21).
- `extension {kind, data(JSON)}`: carried by `other` cases of growing variants.
- `context {plugin-id, plugin-version, api-version, capabilities}` is passed to `lifecycle.activate`.

### 3.2 `log` (`host.wit`:L4-8)

- `log(level, message)`. Goes to the IDE log tagged with the plugin id. Debug/trace lines are visible
  with `RUST_LOG=info,ide_plugin=trace`.

### 3.3 `ui` (`host.wit`:L10-214), no capability unless noted

Notifications and status bar:

- `show-notification(level, title, body)` shows a balloon in the invoking window, or every window when
  there is none.
- `notify(level, title, body, actions: list<notification-action{label, command, argument?}>) -> result`
  allows ≤ 3 actions. Each runs a declared command. Labels ≤ 256 B, args ≤ 64 KiB.
- `notify-project(project, …)` (1.5) targets the most recently focused window of that project, and
  works from background work.
- `set-status-item(id, status-item{text, tooltip?, command?})` / `remove-status-item(id)` apply to all
  windows. At most 8 items, kept while idle.
- `set-window-status-item` / `remove-window-status-item` (1.4) set an invoking-window override.
- `set-status-item-menu(id, item, list<status-menu-entry>)`, `set-window-status-item-menu` (1.14).
  Entries are `action{label, description?, command, argument?}`, `separator` or `header(s)`, ≤ 64.

Console rules and links:

- `set-console-rules(list<console-rule>)` (1.12) highlights Run/Debug console lines.
  - Rule fields: regex ≤ 512 B (JS/Rust common subset, no catastrophic backtracking), `ignore-case`,
    `foreground`/`background` palette names, `styles` (`bold italic underline strikethrough dim`),
    `whole-line`, `enabled`.
  - ≤ 100 rules. The plugin never sees the output.
- `set-console-links(list<console-link-rule{pattern, ignore-case, command, argument?, tooltip?, foreground?, styles, enabled}>)` (1.21)
  turns matches into links. A click runs a declared command with JSON arg
  `{text, line, argument}`. Built-in file/URL links win overlaps. **Useful for Bazel error lines and
  `//pkg:target` labels.**

Context keys:

- `set-context(key, context-value{flag|number|text})` sets `plugin.<id>.<key>` for `when` clauses,
  per window or global. ≤ 100 keys.
- `remove-context(key)`.

Clipboard and browser:

- `copy-to-clipboard(text)` requires `clipboard`.
- `read-clipboard() -> clipboard-content{text?, image?}` (1.11) requires `clipboard.read` and a
  user-initiated call.
- `open-url(url)` (http/https).

Prompts (only from a command or event of a window, or code-action resolution; waiting is excluded from
the budget):

- `pick(title, list<pick-item{key, label, description?}>) -> option<key>`
- `pick-many`
- `input(prompt, value?)`
- `input-multiline`
- `confirm(title, body) -> bool`
- `pick-directory(title, initial?)` returns an absolute path.
- `pick-file(title, file-dialog{save, name?, filters})` (1.16).

Locale:

- `locale() -> BCP47`.

### 3.4 `storage` (`host.wit`:L219-227), requires `storage`

- `get`, `set`, `delete`, `keys(prefix)`. Up to 64 MiB. Survives restarts and reclaim.

### 3.5 `command-runner` (`host.wit`:L230-236)

- `execute(id, arg?) -> option<string>`. Runs IDE actions or `plugin.<id>.<cmd>`. Own commands are
  free. Others need `ide.commands`. Window commands/events only, ≤ 8 nested calls.
- Java-agent executors: `pluginExecutor.<plugin id>.run|debug` with a config id (README:L3491-3494).

### 3.6 `language-servers` (`host.wit`:L239-281)

- `request(project, server, method, params?) -> JSON` and `notify(…)` (1.9).
  - Need `lsp:<server>` and trust.
  - **Only server-specific methods** are allowed. `initialize`, `shutdown`, `$/…` and any method whose
    first segment is an LSP namespace (`textDocument`, `workspace`, `window`, `callHierarchy`, …) are
    `invalid`.
  - The call never starts a server (`not-found` if it isn't running).
  - Method ≤ 256 B, params ≤ 1 MiB.
- Read-only semantic queries through running servers (1.21, `code.semantics`, trusted; results outside
  project roots dropped):
  - `definition(project, path, position) -> list<location>`
  - `type-definition`
  - `implementations`
  - `references(project, path, at, limit)`
  - `hover-info -> option<markdown>`
  - `document-symbols(project, path) -> list<symbol-info>`. Also works on read-only `jdt://` URIs.

### 3.7 `output` (`host.wit`:L284-292)

- `append(channel, text)`, `clear(channel)`, `reveal(channel)`. `reveal` only works from a window
  command/event.
- Per-plugin read-only Output tabs: ≤ 32 channels, 1 MiB UTF-8 ring buffer each (1.4).

### 3.8 `fs` (`fs.wit`:L13-55)

Files outside projects. Paths are absolute or `~/…`.

- `plugin-dir() -> path`: private owner-only (0700) dir. No grant is needed to read or write under it.
  It survives restarts, updates and reclaim, and is removed on uninstall. Paths under it can be passed
  to approved processes and to `open-location` (README:L421-437).
- `read-file(path) -> string`: decoded as the editor would, ≤ 16 MiB. Unsaved editor contents win.
- `read-bytes(path)`: ≤ 16 MiB.
- `stat(path) -> file-stat{kind(file|directory|symlink|other), size, modified?}`.
- `read-dir(path) -> list<dir-entry{name, kind}>`: sorted, ≤ 4096 entries.
- `write-file(path, text)` and `write-bytes(path, bytes)`: atomic, keep encoding and BOM, ≤ 16 MiB.
  Refused while the editor holds unsaved changes. Need `fs.write:<path>`.
- Reads need `fs.read:<path>` except for plugin-dir and the install dir (read-only).

### 3.9 `workspace` (`workspace.wit`:L3-120)

Free functions:

- `open-project(path, new-window)` (no capability).
- `project-of(path) -> option<project>`: the deepest open project containing the path.
- `invoking-project() -> option<project>` (1.18).
- `projects() -> list<project>` (requires `project.read`).

`resource project`, all methods requiring `project.read`:

- `root() -> string`.
- `search-text(text-query{pattern, regex, case-sensitive, whole-word, include, exclude}, limit) -> text-search{matches: list<text-match{location, line}>, limit-hit}`.
  ≤ 10,000 matches, 4 MiB.
- `read-file(path)`: absolute or root-relative, UTF-8, ≤ 16 MiB, unsaved contents win. **Paths
  leaving the root are refused, including via symlinks** (README:L1016). So `bazel-bin/…` convenience
  symlinks cannot be read this way.
- `read-bytes(path)` (1.5): read from disk.
- `write-file(path, text)`: requires **`project.write`**. Creates parent dirs. `invalid` if the editor
  is dirty. Never writes `.git`.
- `exists(path)`, `stat(path)`.
- `find-files(glob, limit) -> list<abs path>`: honours ignore/excludes.
- `symbols(query, limit) -> list<symbol-info{name, kind, container?, location}>`: fuzzy search over the
  in-memory index, never starts an LSP, ≤ 1000.
- `generation() -> u64` (1.18): monotonic and bumped on file changes. Registering run targets or
  configurations discovered at an older generation fails with `stale`.

### 3.10 `editor` (`workspace.wit`:L122-185)

- `open-editors() -> list<open-editor{path, language, dirty, active}>`. Needs `editor.read` and a
  window call.
- `open(path, selection?)` and `open-as-text(path, selection?)` (1.19). Window calls only.
- `document-at(project, rel-path) -> document{version, text}` (1.6). Needs `project.read` and
  `editor.read`, works from background.
- `apply-edits-at(project, rel-path, version, edits) -> new version` (1.6). Needs `editor.write`.
  Non-undoable.
- `resource text-editor`:
  - `path`
  - `language`
  - `document()` (`editor.read`)
  - `selections()`
  - `visible-lines()` (1.21)
  - `apply-edits(version, edits) -> version` (one undoable change, `stale` if outdated; `editor.write`)
  - `set-selections(ranges)` and `reveal(range)` (no capability; commands/events only)

### 3.11 `invocation` (`workspace.wit`:L188-210)

`resource invocation` methods:

- `project()`
- `editor()`
- `selected-paths()`: Project-view or tab multi-selection.
- `git-action-context()` (1.21, `vcs.read`).

### 3.12 `vcs` (`workspace.wit`:L213-270), requires `vcs.read` (+ trust for most)

- `status(project) -> repository-status`
- `remotes`
- `roots`
- `repository-at(project, path)`
- `log(project, path?, limit ≤ 1000)`
- `blame(project, path)`
- `diff(project, path?, against?)`: ≤ 4 MiB.
- `fetch(project)`: needs `vcs.write`.

### 3.13 `build` (`workspace.wit`:L274-390), requires `build.read` + trust

**Read-only. "No call runs a build tool."**

- `dependencies(project, module?) -> list<dependency-node{group, artifact, version, scope, status, requested-version?, parent?}>`.
  Flat Maven/Gradle graph from what the IDE already resolved. ≤ 100,000 nodes.
- `sdks(project, kind?) -> list<sdk-info{kind, name, path, version?, source, home?, active}>` (1.21).
  - Kinds: `jdk`, `maven`, `python`, `node`, `php`, `package-manager`, `rust`, `go`, `typescript`,
    `ruby`, `zig`, `dotnet`, `flutter`, `xcode`.
  - Useful to discover the JDK/Python/Go the IDE uses (e.g. to pass `--java_runtime_version` or set
    `JAVA_HOME` for bazel).
- `artifacts(project) -> list<artifact-info>` (1.21): WAR modules and Project Structure artifacts.
- **There is no setter**: no API to add modules, source roots, libraries or SDKs. See §11.6.

### 3.14 `decorations` (`decorations.wit`), requires `project.read` (1.4+)

Styles: `highlight search added modified removed warning error info typo weak underline strikethrough muted`.

Editor sets:

- `set(path, set-id, list<decoration{range, style, hover?, after?}>)`
- `set-markdown` (1.16)
- `set-styled` (1.17): `#rrggbb[aa]` colors.
- `set-actionable` (1.21): ≤ 4 `card-action` buttons per item.
- `clear(set-id)`.
- Limits: ≤ 50 editor sets per plugin, ≤ 10,000 items per file, 4 MiB metadata.

Project-tree sets:

- `set-file(path, set-id, file-decoration{badge?(≤ 2 chars), style, tooltip?})`
- `clear-file(set-id)`
- `set-file-note(path, set-id, note ≤ 200 chars, tooltip?)` (1.7)
- `set-file-icon(path, set-id, icon-id, tooltip?)` and `set-file-icons(set-id, list<(path, icon)>)`
  (1.8, ≤ 10,000; icon ids from `[[contributes.fileIcons]]`)
- Limits: ≤ 50 tree sets.

Lifetime: sets are withdrawn on disable or crash and kept on idle reclaim.

**Bazel use:** mark BUILD packages and target dirs in the tree, show "not in project view" notes,
show sync-state labels.

### 3.15 `diagnostics` (`io.wit`:L4-44)

- `publish(path, list<diagnostic>)`: replaces this plugin's problems for a file. Needs `project.read`.
  - Producer `plugin:<id>`.
  - `diagnostic{range, severity(error|warning|info|hint), message, code?, source?, tags(unnecessary|deprecated), related: list<{location, message}>}`.
- `problems(path?) -> list<file-problems{path, source, diagnostics}>`: snapshot of all producers.
  Needs `project.read` and a window. Empty for remote projects.
- **Bazel use:** publish compiler errors parsed from BEP/stderr onto source files.

### 3.16 `net` (`io.wit`:L47-137)

- `fetch(request{method, url, headers, body?, timeout-ms?}) -> response{status, headers, body ≤ 8 MiB}`.
  README says 16 MiB.
  - `{{secret:name}}` in header values is filled in by the host.
  - Redirects are re-checked.
- `fetch-stream(req) -> response-stream` (1.19): `status`, `headers`, `read(max-bytes ≤ 1 MiB, timeout-ms) -> body-chunk{bytes, done}`, `close`. ≤ 8 open.
- `websocket-connect(project, websocket-request{url, headers, subprotocol}) -> websocket`: `id`, `send`,
  `drain(limit) -> {messages, closed}`, `close`. ≤ 8. Woken by the `websocket-ready` event.

### 3.17 `secrets` (`io.wit`:L142-149)

- `set(name, value)` (1.4), `delete(name)`, `is-set(name)`. Values are never readable by the plugin.

### 3.18 `process` (`io.wit`:L155-242), requires `process:<program>` + trusted project

The core of a build-tool integration.

Records:

- `output {status: option<s32> (none = killed by signal), stdout, stderr}`. 4 MiB each per WIT; README
  says up to 16 MiB stdout fails if exceeded.
- `command {program, args, env: list<(k, v)>}`:
  - `env` is **append-only**. A key already in the prepared environment (including the login-shell
    `PATH`) is an error.
  - ≤ 64 entries, names ≤ 256 B, values ≤ 4 KiB.
- `process-options {max-output-bytes? (≤ 128 MiB, default 16 MiB), buffer-bytes? (default 256 KiB, max 4 MiB)}` (1.15).
- `chunk {stdout, stderr, status?}`: the first chunk with a status is the final one. ≤ 1 MiB per
  stream per read. Unpolled output keeps the last 1 MiB (lossy, except with `start-stream`).

Functions:

- `run(program, args, cwd: option<project>, stdin?) -> output`. Blocks.
  - **cwd = project root** (or the plugin data dir when none). There is no subdirectory cwd.
  - Cancelled with the task or call. Use it inside a task for slow work.
- `run-command(command, cwd?, stdin?) -> output` (1.3): adds env.
- `run-captured(command, cwd?, stdin?, options?) -> output` (1.15): lossless up to `max-output-bytes`,
  explicit error on overflow.
- `start(command, cwd?) -> child` (1.3): piped stdin/stdout/stderr.
- `start-stream(command, cwd?, options?) -> child` (1.15): **backpressure**, so no head truncation.
  The child blocks on its pipe when the unread buffer is full.
- `resource child`:
  - `poll(max-bytes) -> chunk`
  - `wait(timeout-ms) -> chunk` (0 = check)
  - `write(text)` (stdin)
  - `close-stdin()`
  - `kill()`
  - Dropping the handle kills the process.
  - **≤ 8 children per plugin** (the 9th `start` is `invalid`).
  - Processes die when the plugin stops, is disabled or is **reclaimed**, and when the invoking window
    closes.

The program is the file the user approved (pinned path + hash), re-verified before every start. The
user can pick the executable per project in Settings › Plugins.

### 3.19 `ipc` (`io.wit`:L247-260)

- `connect(name) -> connection{write(bytes ≤ 1 MiB), read(max, timeout-ms), close}`. Needs
  `ipc:<path>`. ≤ 8. Unix sockets and named pipes only.
- **[INFERENCE]** This could talk to a long-running helper over a Unix socket. Bazel's own server
  socket is gRPC over a TCP port, so it is not directly reachable.

### 3.20 `auth` (`io.wit`:L264-277)

- `begin-loopback(path) -> loopback{redirect-uri, wait(timeout-ms)}`. OAuth redirect on 127.0.0.1.
  ≤ 2. Window calls only.

### 3.21 `views` (`views.wit`:L124-217), no capability unless noted

- `refresh(view)`: re-render the view or custom editors.
- `reveal(view)`: bring the view to front, or open a dialog. Window calls only.
- `set-badge(view, badge?)` (1.21): ≤ 4 chars, `>99` shows as `99+`.
- `post-message(view, message)`: to an html/web view script.
- `open-terminal(title, program, args)`: Terminal tab in the project root, approved `process:`.
- `open-terminal-session(key, title, command) -> op-id` (1.4): keyed. Emits `terminal-exited`.
- `open-terminal-session-in(key, title, command, cwd-rel)` (1.18): cwd is a project subdir.
- `write-terminal(key, text)` (1.4): trusted project only.
- `open-log-tab(key, title, process-log{program, args, toggles: list<log-toggle{id, label, args}>})`:
  read-only streaming log editor tab.
  - The **IDE runs the program** (approved `process:`) in the project root and follows its output
    (ANSI stripped, 5000 lines).
  - ≤ 32 tabs per window. Window calls only.
  - **Not available in remote projects yet** (README:L3217-3232).
- `open-content-tab(content-tab{key, title, file-name?, language?, content, read-only, actions})` and
  `reply-content-tab(request-id, content-tab-reply)` (1.4): plugin-owned editor tab. Content ≤ 1 Mi
  UTF-16 units, ≤ 16 actions.
- `open-diff(content-diff, file-name?)` (1.7) and `open-file-diff(file-diff, file-name?)` (1.10): each
  side ≤ 8 MiB.
- `open-revision-comparison(revision-comparison)` (1.21, `vcs.read`).
- `open-location(path, line, column)`: needs `project.read`. Plugin-dir and install-dir paths are
  allowed too.

### 3.22 `settings` (`views.wit`:L221-236)

- `get(key) -> option<JSON>`: project value over global, else the schema default.
- `open(page?)` (1.19).
- `open-permissions()` (1.19).

### 3.23 `events` and `tasks` (`events.wit`)

`events`:

- `subscribe(kind)` and `unsubscribe(kind)`: needs `events`; lasts the session and survives reclaim.
- `subscribe-paths(kind, globs)` (1.3) for `file-opened`, `file-saved`, `document-changed`,
  `files-changed`.
  - Globs are project-relative, ORed, ≤ 64 patterns of ≤ 1024 B.
  - An empty list pauses.
- `subscribe-paths-with-options(kind, subscription-options{globs, debounce-ms?})` (1.18): host-side
  debounce, up to a 5 s cap during continuous changes.
- `watch-paths(paths)` (1.18): files or dirs **outside** the project.
  - Each path needs an `fs.read:` grant. Paths inside the project are `invalid`.
  - ≤ 32 paths. Directories are watched non-recursively.
  - Delivers `watched-files-changed`. Window/project-scoped calls only.
- `schedule(id, after-ms)` (1.21): one-shot timer delivering a `timer` event (JSON id) in the
  scheduling window.
  - 250 ms ≤ delay ≤ 24 h, ≤ 16 pending.
  - Wakes an idle plugin. No capability needed.
- `cancel-schedule(id)`.

`tasks`:

- `begin(title, cancellable) -> task`.
- `task.report(done, total?, message?)` and `task.is-cancelled()`.
- Shown in the status bar. While it is open, the call's budget is 60 s, renewed by each report.
  Dropping the task ends it.

### 3.24 `run` (`run.wit`:L4-51), owned configurations; window command/event only

- `start(config, args, debug) -> run-id`.
  - `config` is the short id or `plugin:<plugin>:<config>`.
  - `args` are appended after the configuration's args.
  - Shows in the window's normal **Run tool window**; the IDE owns Stop and Rerun.
  - `run-started` and `run-exited{id, config, status, killed}` events follow.
  - Invalid from activation or providers.
- `start-with-options(config, args, start-options{debug, output-mode?: pipes|pty})` (1.18).
- `stop(id)` (1.21).
- `upsert-configuration(run-config-draft{id?, type-id, name, command?, args, cwd?, env, params, allow-parallel}) -> saved id`
  (1.21): creates or updates a saved configuration of the plugin's own `runConfigTypes` in the
  invoking project.
- `open-edit-configurations(config-id?)` (1.21).

### 3.25 `run-targets` (`run-targets.wit`), API 1.4/1.5

Argv wrappers (e.g. `ddev exec`, docker) through which the IDE runs PHP/Node/Composer configurations.

- `register(project, run-target{id, name, program, args, workdir-args, container-root?, commands: list<(name, argv)>})`
- `register-with-overrides(project, run-target-with-overrides)` (1.5)
- `unregister(project, id)`
- Limits: ≤ 32 per plugin/project. Debugging on plugin targets is `invalid`. They prompt "Use X for
  running PHP / Node…".
- **Not relevant to Bazel** except as a curiosity.

### 3.26 `project-view` (`project-view.wit`:L31-41), API 1.21

- `refresh(view-id, directory?)`
- `select-in(view-id, path, focus?)`: `view-id = "project"` selects in the built-in pane.

### 3.27 Other host interfaces (less relevant)

- `commit` (`commit.wit`, needs `vcs.read`/`vcs.write`): `pending-commit()` and
  `set-commit-message(revision, msg)`.
- `database` (`database.wit`): owned data sources, schema inspection, queries.
- `mcp.stdio-command()`.
- `extensions.contributions(point) -> list<contribution{plugin, data JSON}>` (1.5): reads other
  plugins' contributions to this plugin's extension points.
- `agents.fork-session` and `start-task`.

---

## 4. Exports (interfaces a plugin implements)

The table is `world` → export, then the SDK `register_plugin!` flag, the manifest declaration, the
budget and notes.

### 4.1 Always (base world `plugin`; `exports.wit`:L3-31)

- `lifecycle.activate(context) -> result<_, error>` and `deactivate()`. Subscribe to events and
  restore state here. Contributions are declared in the manifest, not registered here.
- `commands.run(id, invocation, arg?) -> result<option<string>, error>`. Errors show as
  "<title> failed: …". `cancelled` and `denied` are not counted as failures.
- `event-handler.handle(list<event>, invocation)`: batches, oldest first, per window.

### 4.2 Language and editor features

All editor-path providers have a 50 ms soft / 500 ms hard budget unless noted. Every plugin declaring
a kind is asked in parallel and results merge with the LSP.

| Export (file) | World / SDK flag | Declared with | Functions |
|---|---|---|---|
| `syntax-provider` (`exports.wit`:L37-75) | `plugin-syntax` / `syntax` | a plugin language without a bundled grammar | `highlights(language, text) -> list<token{start, end (UTF-8 bytes), kind}>`, `outline -> list<symbol{name, detail?, kind, start, end, name-start, name-end, parent?}>`, `folding -> list<fold{start-line, end-line, kind}>`. Highlight kinds: keyword, string, string-special, escape, regexp, atom, number, constant, comment, doc-comment, function, function-call, builtin, type, namespace, variable, self-variable, property, attribute, macro, label, tag, operator, punctuation. Runs once per document version (cached). |
| `providers` (`providers.wit`) | `plugin-providers` / `providers` | `kinds` ⊂ `completion`, `inline-completion`, `code-actions`, `definition`, `line-markers` | `completion(doc, at, trigger?) -> list<completion-item>`, `inline-completion(doc, at) -> option<inline-suggestion>` (exempt from 50 ms, cancelled on typing), `code-actions(doc, selection) -> list<code-action>`, `resolve-code-action(doc, action) -> result<code-action>` (command budget, may prompt), `definition(doc, at) -> list<location>`, `line-markers(doc) -> list<line-marker{line, icon?, tooltip, target?: location}>` |
| `completion-list-provider` (`completion-list.wit`) | `plugin-completion-list` / `completion_list` | `completion` kind (1.16) | `completion(...) -> completion-list{items, incomplete}`. Called *instead of* `providers.completion`. |
| `completion-resolve-provider` (`completion-resolve.wit`) | `plugin-completion-resolve` / `completion_resolve` (1.21) | `completion` | `completion -> resolvable-completion-list{items: list<{item, data?}>, incomplete}`, `resolve(doc, item-ref) -> result<completion-item>` |
| `hover-provider` (`hover.wit`) | `plugin-hover` / `hover` (1.3) | `hover` kind (any language, incl. non-plugin ones) | `hover(doc, at) -> option<hover-content{markdown ≤ 64 KiB, range?}>`. Shown under the LSP hover. |
| `diagnostics-provider` (`diagnostics.wit`) | `plugin-diagnostics` / `diagnostics` (1.3) | `diagnostics` kind | `diagnostics(doc) -> list<diagnostic>`, ≤ 5,000. Asked ~300 ms after open or edit. Docs > 2 MiB are excluded. Producer `plugin-provider:<id>`. |
| `semantic-tokens-provider` (`semantic.wit`) | `plugin-semantic-tokens` / `semantic_tokens` (1.3) | `semantic-tokens` | `semantic-tokens(doc) -> list<{range (one line), kind (LSP type), modifiers}>`, ≤ 65,536. Wins over the LSP on overlap. |
| `inlay-hints-provider` (`inlay.wit`) | `plugin-inlay-hints` / `inlay_hints` (1.3) | `inlay-hints` | `inlay-hints(doc, visible range) -> list<{position, label, kind(type\|parameter\|other), tooltip?, padding-left, padding-right}>`, ≤ 10,000 |
| `language-features` (`language-features.wit`) | `plugin-language-features` / `language_features` (1.4) | kinds `formatting`, `signature-help`, `document-highlights`, `document-links`, `code-lenses`, `selection-ranges`, `folding`, `colors`, `document-symbols`, `implementation`, `type-definition`, `gutter-actions` | `format(doc, range?, options) -> result<list<text-edit>>` (5 s), `signature-help`, `document-highlights`, `document-links(doc) -> list<{range, target: abs path \| rel path \| http(s) URL}>`, `code-lenses(doc) -> list<{range, title, command, argument?}>`, `selection-ranges`, `folding`, `colors`, `color-presentations`, `document-symbols` (only when the LSP has none), `implementation`, `type-definition`, `gutter-actions(doc) -> list<gutter-action{line, icon?, tooltip, command, argument?}>` |
| `hover-actions` (`hover-actions.wit`) | `plugin-hover-actions` / `hover_actions` (1.14) | `hover-actions` | `hover-actions(doc) -> list<{line, start-line, end-line, icon?, label, tooltip?, command, argument?}>`. Left-edge buttons revealed on hover. |
| `syntax-decorations-provider` (`syntax-decorations.wit`) | `plugin-syntax-decorations` / `syntax_decorations` (1.20) | `syntax-decorations` + `editor.read` | `syntax-decorations(decoration-request{document, ranges ≤ 32, nodes ≤ 8192 of the editor's own tree}) -> list<syntax-mark{range, token(rainbow-1..5), foreground?{dark, light}}>` |
| `injections` (`injections.wit`) | `plugin-injections` / `injections` (1.4) | `injections` | `injections(doc) -> list<{range, language}>`. Embedded languages route plugin providers and LSPs into masked virtual docs. |
| `file-actions` (`file-actions.wit`) | `plugin-file-actions` / `file_actions` (1.3) | `code-actions` | `code-actions(doc, selection) -> list<file-action{title, kind?, preferred, operations: create\|rename\|delete, edits, open?, data?}>`, `resolve` |
| `rename-provider` (`rename.wit`) | `plugin-rename` / `rename` (1.21) | `rename` | `prepare-rename(doc, at) -> option<{range, placeholder?}>` (only when the LSP has none), `rename(doc, at, new-name) -> result<list<file-edit>>` (command budget). Edits are merged into the LSP rename. |
| `document-indexer` (`indexing.wit`) | `plugin-indexing` / `indexing` (1.2) | `documentIndexers.extensions`, `project.read`, trusted | `index(document{path, text, symbols}) -> edges{definitions, references, aliases, markers}` (§5) |

Provider `document` records are `{path (absolute), language, version, text}` everywhere.

### 4.3 Run, test, tools

| Export | World / SDK flag | Declared with | Functions |
|---|---|---|---|
| `run-configurations` (`run.wit`:L54-67) | `plugin-run-configurations` / `run_configurations` (1.4) | `runConfigurations.files` | `configurations(project-root) -> list<run-configuration{id, name, program, args, cwd?, test, framework?}>`. ≤ 1000 entries / 4 MiB. The last valid list is kept on failure. No window or prompts. Entries whose `program` isn't granted are hidden. |
| `launch-configurations` (`run.wit`:L71-107) | `plugin-launch-configurations` / `launch_configurations` (1.9) | same | adds `env` (append-only, ≤ 64) and `debugger: option<launch(lang-id) \| attach-child{kind, command-contains?} \| other>`. Preferred over `run-configurations`. |
| `execution-configurations` (`run.wit`:L111-133) | `plugin-execution-configurations` / `execution_configurations` (1.18) | same | adds `output-mode: pipes\|pty`. Preferred over both above. |
| `test-results` (`run.wit`:L136-161) | `plugin-test-results` / `test_results` (1.4) | `framework = "plugin"` on a detector or configuration | `parse(config, chunk) -> list<test-event>` where the events are `suite-started(test-start{id, parent?, name, location?})`, `test-started`, `passed{id, duration-ms?}`, `failed{id, duration-ms?, message, expected?, actual?, location?}`, `skipped{id, reason?}`, `output{id, text}` and `other`. Chunks are arbitrary (keep partial lines). Editor budget per batch, ≤ 10,000 events / 4 MiB. Failure falls back to the built-in parsers. `select-tests(config, list<list<name>>) -> option<full argv>` (5 s) enables Rerun Failed and running tree selections. |
| `run-configuration-completion` (`exports.wit`:L103-126) | `plugin-run-configuration-completion` / `run_configuration_completion` (1.18) | n/a | `complete(project, config, field ("arguments"), text, caret) -> list<{label, detail?, insert?, replace-start, replace-end}>`. 300 ms, ≤ 200 items. **Bazel: complete target labels and flags.** |
| `run-anything-provider` (`exports.wit`:L79-99) | `plugin-run-anything` / `run_anything` (1.18) | `runAnything.prefix` (e.g. `bazel`) | `suggest(project, prefix, text) -> list<{label, detail?, line?}>` (300 ms, 100 items), `run(project, prefix, line) -> bool` (claims the line; can call `run.start` or terminals) |
| `run-target-validation` (`exports.wit`:L129-145) | `plugin-run-target-validation` / `run_target_validation` (1.5) | nothing | `validate(project, target-id, launch-info{operation, program, cwd}) -> result<_, string>` |
| `view-provider` (`views.wit`:L240-247) | `plugin-views` / `views` | `views`, `customEditors` (non-web), `cloneSources`, dialogs | `render(view, viewport?, invocation) -> result<view>`, `handle(view, view-event, invocation)` (§6) |
| `detail-provider` (`details.wit`) | `plugin-details` / `details` (1.3) | views with `location = "services"` or `detail = true` | `detail(view, key, invocation) -> result<list<tab{id, label, body: message\|text(≤ 1 MiB)\|log(process-log)}>>`, ≤ 8 tabs |
| `project-view-provider` (`project-view.wit`:L49-55) | `plugin-project-view` / `project_view` (1.21) | `projectViewPanes` + `project.read` | `modify-children(view-id, parent: native-node{id, path, label, kind}, children, settings JSON, invocation) -> option<list<projection-node{id, parent?, kind: existing-node \| virtual-folder{label, icon?}}>>` |
| `search-provider` (`search.wit`) | `plugin-search` / `search` (1.13) | `searchCategories` | `search(category, query, limit 1..200, invocation) -> result<search-page{items: {id, title, description?, target: location \| command{id, arg?}}, has-more}>`. 2 s budget. **Bazel: a "Targets" tab in Search Everywhere.** |
| `endpoints-provider` (`endpoints.wit`) | `plugin-endpoints` / `endpoints` (1.3) | `endpoints.files` | HTTP routes. Not relevant. |
| `commit-checker` (`commit.wit`:L57-75) | `plugin-commit-checks` / `commit_checks` | `commitChecks` | `check(check, draft, invocation) -> list<commit-problem>` |
| `mcp-provider` (`mcp.wit`) | `plugin-mcp` / `mcp` (1.4) | `mcpTools` | `call(tool, arguments JSON, invocation) -> result<string>`. **[INFERENCE] Bazel could expose `query`/`build` tools to agents.** |

---

## 5. Document indexer (`plugins/indexing.md`, `indexing.wit`)

- The host calls `index(doc)` in cancellable background batches of ≤ 16 files: on project open (reusing
  the project index for discovery), then for changed files.
- It keeps a project-wide graph and answers the following **without calling the plugin again**:
  - Go to Declaration / Ctrl-click
  - gutter markers
  - (API 1.3) Find Usages and Rename
- `doc` is `{path, text (editor text if open), symbols (host tree-sitter symbols: name, kind, container?, range)}`.
- The return value `edges` has four parts:
  - `definitions: list<anchor{key, range}>`: where keys are declared.
  - `references`: ranges that navigate to definitions of the same key.
  - `aliases: list<{prefix#, target#}>`: inheritance-like key prefix mapping.
  - `markers`: gutter icons navigating to definitions. They are branded by `[[contributes.markerIcons]]`
    with `markers = ["prefix#"]`.
- Keys are opaque plugin strings compared as-is.
- **Bazel mapping [INFERENCE]**: in BUILD files, `name = "foo"` ranges in package `//a/b` would be
  definitions with key `//a/b:foo`. Label strings `"//a/b:foo"` / `":foo"` (resolved to canonical
  labels) would be references. `load("//x:defs.bzl", "sym")` symbols map `.bzl` defs to keys.
  - This gives cross-file Go to Declaration, Find Usages and Rename of targets without an LSP.
  - Anchors must cover **exactly the name** without quotes. For `":foo"`, cover `foo` only.
- Limits:
  - 2 MiB per document
  - 20,000 files per graph
  - 4,096 definitions+references and 4,096 markers per document
  - 256 aliases
  - 200,000 entries per graph
  - 16 graphs
  - 256 candidates per lookup
  - Over a limit means the document is not indexed.
- The indexer only sees documents with the declared `extensions`. **[INFERENCE] `BUILD` / `BUILD.bazel`
  have no extension (or `.bazel`). Whether `extensions` can match extensionless filenames is unclear.**
  `BUILD.bazel` and `*.bzl` are fine. Plain `BUILD` and `WORKSPACE` need verification.

---

## 6. Views (tool windows)

Types in `view-types` (`views.wit`:L10-121):

- `view {toolbar: list<button{id, label, icon?, enabled}>, body, status?}`
- `body` variant:
  - `message(s)`
  - `tree(list<tree-item{key, parent?, label, icon?, detail?, expandable, expanded}>)`: flat list,
    parents first. Lazy children: mark `expandable`, receive `expand(key)`, then re-render.
  - `list(list<list-item>)`
  - `form(list<field{key, label, value: text|multiline|checkbox|choice|other}>)`
  - `table{columns, total-rows, first-row, rows, editable}`: virtualised via `viewport`.
  - `html(string)`: sandboxed iframe, `postMessage`.
  - `other(extension)`: sortable table, read-only form labels (1.3).
- `view-event` variant:
  - `button(id)`, `activate(key)` (double-click/Enter), `select(key)`, `expand`, `collapse`
  - `field(key, value)`, `cell`, `insert-row`, `delete-rows`
  - `message` (html)
  - `other`: `table-select`, `table-activate`, `sort`, dialog `closed`.
- Rendering is native (theme, keyboard, speed search).
- `viewItem.context` menus give per-node right-click commands with the node key as arg; `when` can test
  `viewItemKind` (key prefix before `:`, so use keys like `target://a:b`, `pkg://a`).
- `detail = true` (1.3) shows a side pane from `detail-provider` for the selected item. Tabs can be
  `process-log`, e.g. `bazel query --output=build //a:b` or a live build log.
- `location = "services"` puts the tree in the Services tool window (1.3).
- Web views (`web = "dir/index.html"`) for complex UIs (no code required). Their API is:
  - `window.openidea.postMessage/onMessage`
  - `document.*` for custom editors
  - `saveFile/openFile`
  - theme CSS variables (README:L2733-2749, L2857-2945)
- Grouped tool windows: views with the same `group` share one window with tabs (1.3).
- Badges: `views.set-badge`.

Project view panes (1.21; README:L2468-2516) add an entry in the Project tool window's pane menu.

- The plugin reshapes each directory's direct children:
  - keep native nodes (icons, git status, actions kept)
  - group them into virtual folders
  - omit them, which appends them at the end
- **[INFERENCE] It cannot hide files** (omitted children still show).
- **Bazel use:** a "Bazel targets"/"Project view directories" pane that reorders or groups packages.

---

## 7. Events (README:L1636-1701; `events.wit`:L18-63; README:L3371-3383)

`event` variant: `file-opened(path)`, `file-saved(path)`, `editor-focused(path?)`,
`action-performed{action, title, source, shortcut?}`, `vcs-changed(root)`, `scheduled`,
`other(extension{kind, data JSON})`.

| Kind | Cap | API | Data |
|---|---|---|---|
| `file-opened`, `file-saved`, `editor-focused`, `vcs-changed` | events | 1.0 | path / root |
| `action-performed`, `input-mode-changed` | events.input | 1.0/1.4 | |
| `files-changed` | events | 1.3 | `{created, modified, removed, project (1.18), generation (1.18)}`. Absolute paths. Debounced by the watcher (100 ms quiet, ≤ 1 s burst) and bypasses the idle 2 s delay. Excluded/ignored paths follow watcher rules. |
| `document-changed` | events + project.read + editor.read | 1.6 | versioned UTF-16 replacements. Only via `subscribe-paths`. |
| `file-closed`, `settings-changed` | events | 1.4 | path; changed keys |
| `extensions-changed` | none | 1.5 | point ids |
| `websocket-ready` | events | 1.6 | |
| `problems-changed` | | 1.8 | |
| `caret-moved` | events | 1.15 | `{path, line, col, settled}` |
| `project-closed` | events | 1.18 | root |
| `watched-files-changed` | events | 1.18 | `{project, created, modified, removed}` |
| `run-exited` | none (own runs) | 1.4 | `{id, config, status, killed}`. User-launched plugin configurations from 1.21. |
| `run-started` | none | 1.21 | `{id, config, debug}` |
| `run-output` | **run.output** + trusted | 1.21 | `{runId, configId, stream (stdout\|stderr\|system or DAP category), text}`. ≤ 16 KiB per chunk. Only runs started after subscribing. |
| `terminal-exited` | none | 1.4 | `{id, key, status, closed}` |
| `content-tab-action` | none | 1.4 | `{requestId, key, action, content}` |
| `timer` | none | 1.21 | id |
| `project-tree-expanded` | events | 1.21 | array of absolute paths |
| `scheduled` | none | 1.0 | `on-schedule` |

Batching: a running plugin gets events within a fraction of a second. An idle plugin collects them for
2 s before it is woken. Unknown kinds are rejected by `subscribe` with `invalid`.

---

## 8. Consolidated limits

| Item | Limit |
|---|---|
| Wasm memory | 256 MiB |
| Fuel | ~5·10⁹ instructions per call (scales in tasks) |
| Command / activate / deactivate | 5 s |
| Task-backed call | 60 s, renewed by `report` |
| Editor providers | 50 ms soft, 500 ms hard |
| Formatting, resolve, rename, select-tests | 5 s |
| Search provider | 2 s |
| Run Anything / run-config completion | 300 ms |
| Idle reclaim | 5 min unused |
| Process children | 8 per plugin |
| `process.run` output | 4 MiB per stream (WIT) / 16 MiB (README); `run-captured` ≤ 128 MiB |
| Child unpolled buffer | last 1 MiB per stream (`start`); backpressure with `start-stream` (buffer ≤ 4 MiB) |
| Env additions | ≤ 64; no override of inherited vars (incl. `PATH`, `LD_PRELOAD`) |
| Storage | 64 MiB |
| fs read/write | 16 MiB per file; `read-dir` ≤ 4096 entries |
| `find-files` | `limit` |
| `search-text` | ≤ 10,000 matches, 4 MiB |
| `symbols` | ≤ 1000 |
| Output channels | 32 × 1 MiB ring |
| Status items | 8; menus ≤ 64 entries |
| Context keys | 100 |
| Console rules / links | 100 each, regex ≤ 512 B, first 2000 chars of a line |
| Notification actions | 3 |
| Decorations | 50 editor + 50 tree sets, 10,000 items/file, 4 MiB |
| Diagnostics provider | 5,000 per document; message 4 KiB |
| Semantic tokens | 65,536 |
| Inlay hints | 10,000; label 256 B |
| Language-feature lists | 10,000 |
| Run configurations export | 1000 / 4 MiB |
| Test events | 10,000 / 4 MiB per batch |
| Log tab / process-log | 5000 lines; ≤ 32 tabs per window |
| Terminal / web PTY sessions | 8 per plugin |
| Run targets | 32 per plugin/project |
| Watch paths | 32 |
| Path globs | 64 × 1024 B |
| Timers | 16 pending, 250 ms – 24 h |
| WebSockets / streams / IPC | 8 each |
| LSP request | method 256 B, params 1 MiB |
| Detail tabs | 8 |
| Content tab | 1 Mi UTF-16 units |
| Diff side | 8 MiB |

---

## 9. Running a build tool and streaming output: design options for Bazel

1. **Run tool window** (best UX for `bazel run/test/build`).
   - Provide configurations via `execution-configurations` (or `runDetectors` for fixed ones like
     `bazel build //...`).
   - `program = "bazel"` (or `bazelisk`), `args = ["test", "//pkg:target", …]`, `cwd` (project-relative).
   - Launch with `run.start(config, extra args, debug)` from a command, gutter action or tool-window
     button.
   - The IDE owns Stop and Rerun. `ui.set-console-rules` and `set-console-links` style and linkify the
     output.
   - With `run.output` (1.21) the plugin can follow stdout/stderr through `run-output` events (16 KiB
     chunks) to parse progress or errors and publish diagnostics.
   - For tests, `framework = "plugin"` + `test-results.parse` builds the test tree from output.
     **[INFERENCE]** Better: parse the BEP file or `test.xml` after `run-exited`. But the test tree
     only comes from `parse` events on output chunks, so the parser must work from console text (e.g.
     Bazel's `--test_output=streamed` or the `PASSED`/`FAILED in` summary lines). Any helper wrapper
     program would need its own `process:` grant, so wrappers add user friction. A JUnit `test.xml`
     can be read after `run-exited` to publish diagnostics, but not to build the test tree
     retroactively.
   - Debug: `debugger = attach-child{kind: "java" (1.21) | "go" | "python" | "native"}` for
     `bazel run` of a binary. Or `launch(<lang>)`. Or `runConfigTypes.prepareCommand` returning
     `javaDebug{host, port}` for JDWP attach (`--java_debug` / `--jvmopt=-agentlib:jdwp=…`) (1.21).
2. **Plugin-driven background sync** (`bazel query`, `bazel aquery`, `bazel build --aspects=…`
   `--output_groups=…` like hirschgarten's BSP server).
   - Use `tasks.begin` + `process.start-stream`, or `run-captured` for bounded outputs.
   - Write BEP or aspect outputs to files under `fs.plugin-dir()`. Read them with `fs.read-bytes`.
   - Mirror progress to `output.append("Bazel Sync", …)` and `task.report`.
   - **Caveat [INFERENCE]**: a single synchronous call can run at most 60 s per renewal window and
     blocks all providers (dropped at 50 ms) for its duration. Prefer short polling calls driven by
     `events.schedule` timers (≥ 250 ms) holding the `child` resource in plugin memory between calls.
     Note that idle reclaim (5 min unused) kills children, so keep timers or events flowing.
   - Alternatively a command loop inside a task, renewing with `report`. Simpler, but the editor
     providers stall.
3. **Terminal / log tab**:
   - `views.open-terminal-session(-in)` runs an interactive `bazel run`.
   - `views.open-log-tab` / Services `process-log` give a read-only, IDE-managed live log (the IDE
     spawns the program; the plugin never sees output).
4. **Constraints**:
   - `process:bazel` (high risk) must be granted. The program is pinned by hash, so a bazelisk update
     requires re-approval.
   - The project must be trusted.
   - cwd is fixed to the project root for `process.*`. Terminals can use project subdirs.
     **[INFERENCE] The Bazel workspace root must be the OpenIDEA project root**, or the plugin must use
     `bazel --output_base`… plus `-C`-like flags. Bazel has no `-C`, so the workspace must be the
     project root (or an ancestor; bazel searches upward from cwd for `MODULE.bazel`/`WORKSPACE`, so
     a project opened at a subdirectory still works).
   - The env cannot override `PATH`, `JAVA_HOME` if set, etc. It can only add new variables.
     Use bazel flags (`--action_env`, `--host_jvm_args`) instead.

---

## 10. Contributing a language (Starlark / BUILD / .bazelrc / .bazelproject)

Declaration: `[[contributes.languages]] path = "languages/starlark.toml"`. The file uses the IDE's own
language format, struct `LanguageConfig` in `crates/ide-language/src/lib.rs`:L36-82. Fields:

- `id`: `[A-Za-z0-9._+-]`, ≤ 64.
- `name`.
- `extensions`, `filenames` (exact names, e.g. `BUILD`, `BUILD.bazel`, `WORKSPACE`, `MODULE.bazel`,
  `.bazelrc`), `first-line` (regex).
- `line-comment`, `block-comment`, `indent{tab-size, insert-spaces}`.
- `ui-mode`: name of a CodeMirror/Lezer language from `@codemirror/language-data` for instant UI
  highlighting. `"Python"` is in the allowed list (`registry.rs`:L580-720). There is no Starlark mode.
- `framework-ui-modes`, `framework-files`.
- `tree-sitter`: grammar name (see caveat below).
- `[[language-servers]]` (`LanguageServerConfig`, `lib.rs`:L140-265):
  - `name`, `command`, `args`, `env`, `requires-env`, `root-markers` (supports `file#table`),
    `require-root-marker`, `initialization-options`, `settings`, `install-hint`, `connect` (TCP),
    `fallback`, `replaces`, `dynamic-documents`, `language-id`, `joins`, `files`, `features`,
    `code-action-kinds`, `max-java`, …
  - Each `command` derives an optional `process:` capability. A server is only started while granted
    and is pinned (`plugin_point.rs`:L78-100).
- `[debugger]`: `adapter`, `command`, `args`, `transport` (`stdio`/`tcp`), `connect`, `install-hint`.
- `formatter{tool, parser, range}`, `scratch-template`, `rainbow-brackets`.

Rules (README:L3923-3942):

- Plugin languages cannot replace built-in or user definitions. Their ids, extensions and filenames
  win. The user can remap in Settings › File Types.
- **Check `filenames` conflicts:** `python.toml` claims `SConstruct`/`SConscript` only, so `BUILD` is
  free **[INFERENCE]**. Verify no built-in claims `.bzl`, `BUILD`, `WORKSPACE`, `MODULE.bazel`.
  `languages/` has no Bazel/Starlark definition. A grep for "bazel" in `languages/` only hits C/C++
  root markers.

Syntax highlighting options:

1. `syntax-provider` export (world `plugin-syntax`), the documented path for languages without a
   bundled grammar (README:L3944-3966). Hand-written lexer, flat tokens in UTF-8 offsets, plus outline
   and folds. Add `activation = ["on-language:starlark"]`. Example: `plugins/official/solidity`.
2. `ui-mode = "Python"` for client-side CodeMirror highlighting (Starlark is a Python dialect).
3. Semantic tokens (`semantic-tokens` kind) layered on top, and `syntax-decorations` (1.20) for theme
   rainbow marks.
4. `tree-sitter = "python"`. **[INFERENCE, likely does NOT work for plugin languages]**: the host
   builds its grammar map with `Syntax::new()` from the built-in registry only
   (`crates/ide-host/src/lib.rs`:L351, `crates/ide-language/src/syntax/mod.rs`:L106-135). A plugin
   language's `tree-sitter` field is therefore probably ignored. Bundled grammars: rust, typescript,
   tsx, javascript, python, go, java, kotlin, scala, c, cpp, objc, csharp, swift, ruby, php, lua, dart,
   zig, odin, elixir, haskell, ocaml, fsharp, bash, html, xml, css, json, yaml, toml, markdown, hcl,
   nix, proto, graphql, prisma, make, cmake, gdscript. No starlark. Test empirically before relying on
   it.
5. **No TextMate grammar support anywhere in the plugin API.** Snippets use VS Code JSON format
   (`[[contributes.snippets]]`).

Language intelligence for Starlark:

- **LSP route**: declare `starpls` or `bazel-lsp` under `[[language-servers]]` in the language toml.
  The user grants `process:starpls`. The IDE then provides completion, hover, definition, references,
  rename, etc. natively. `lsp:<name>` enables custom requests.
- **Plugin route**: `providers` (`completion`, `definition`, `code-actions`, `line-markers`),
  `hover-provider`, `diagnostics-provider`, `language-features` (`document-symbols`, `document-links`
  for label strings, `folding`, `formatting` via buildifier: `process:buildifier` with stdin,
  `code-lenses`, `gutter-actions`), `rename-provider`, `document-indexer` (cross-file targets), and
  `completion-list` (incomplete lists for label completion).
- **References/Find Usages**: there is no plugin "references" provider kind. Find Usages comes only
  from LSP servers or the document-indexer graph.
- `document-symbols` is used only when the LSP returns none. Structure falls back to the
  `syntax-provider` outline.
- Formatting: `formatting` kind (5 s budget). The user selects the plugin formatter in Settings ›
  Code Style › Formatter › Plugin Formatters. It takes precedence over automatic formatters.

Gutter run markers on rules (`java_test`, `py_binary`, …):

- `language-features.gutter-actions` (icon alias `run`) → a declared command with argument = label →
  `run.start` / `upsert-configuration`. Buttons go inert after an edit until re-answered.
- `providers.line-markers` with `icon = "run"` only navigates (`target: location`), so it is not
  useful for running.
- Code lenses ("Run test | Debug") and `hover-actions` (1.14) are alternatives.

**Java/Kotlin/Python/Go source files** (gutter ▶ on test classes inside Bazel projects): providers can
declare `languages = ["java", "kotlin", …]` for built-in languages. `gutter-actions`, `code-lenses`
and `hover` apply to any declared language. A plugin can add ▶ markers on JUnit classes that run
`bazel test //pkg:FooTest --test_filter=…`. **[INFERENCE]** The IDE's built-in Java run markers would
coexist and run via its own (non-Bazel) launcher.

---

## 11. Project model, source roots, classpath: the main gap

### 11.1 What the WIT API offers

- `build` interface: **read-only** Maven/Gradle dependency graph, SDK list, WAR artifacts
  (`workspace.wit`:L272-390).
- `workspace.project` gives a root and file access. `symbols` reads the host's index, which uses the
  project's built-in detection.
- File templates infer `$PACKAGE$` from **built-in** source-root rules (README:L254-256).
- Icon themes mention folders "with a role (source root, excluded, module)" (README:L3835-3836), but
  those roles come from built-in importers.

### 11.2 What does NOT exist

There is no API to do any of the following:

- declare modules, content/source/test/resource roots, or excluded folders
- add libraries or jars to a module's classpath
- set a module/project SDK or JDK
- register a build-system importer like Maven/Gradle
- feed BSP data to the Java (jdtls), Kotlin (kotlin-lsp), Python (basedpyright) or Go (gopls) support

The language definitions of built-in languages cannot be replaced or extended by plugins (README:L3932-3935).

### 11.3 Key finding: the project settings file is plugin-writable

This comes from reading code beyond the README.

- OpenIDEA keeps a **Project Structure model** in the layered settings: defaults → global
  `settings.toml` → **`<project>/.openidea/settings.toml`** (`crates/ide-core/src/settings.rs`:L1-2;
  `crates/ide-workspace/src/settings.rs`:L45-51).
- `Settings.project_structure: ProjectStructureSettings` (`settings.rs`:L2383-2413, serde camelCase,
  so the TOML table is `[projectStructure]`) has these fields:
  - `sourceRoots`, `testRoots`, `resourceRoots`, `testResourceRoots`, `excluded`, `unmarked`: all
    project-relative.
  - `contentRoots`: absolute extra roots, shown and searched with the project.
  - `dependencies`: other project paths.
  - `memberDependencies`.
  - `excludeFiles`.
  - `compilerOutput`.
  - `modules: {"<rel path>" = {jdk, languageLevel, compilerOutput, testCompilerOutput, dependencies}}`
    (`settings.rs`:L2329-2340).
  - `libraries: [{name, classes (jars/dirs, globs ok), sources, javadocs, scope}]`
    (`settings.rs`:L2273-2282).
  - `facets`, `artifacts`.
- jdtls consumes this model. `crates/ide-lsp/src/jdtls.rs`:L80-200 `configure_project_structure`
  maps `libraries[].classes` → jdtls `java.project.referencedLibraries.include` (+ `sources`
  attachments) and `compilerOutput` → `java.project.outputPath`. jdtls also treats a `.classpath`
  file as a Java project marker (`crates/ide-lsp/src/jdtls/configuration.rs`:L193).
- `Settings.languages` holds per-language toolchains:
  - `languages.java.jdk`, `languageLevel` (`settings.rs`:L2071-2091)
  - `languages.python.interpreter`, `interpreterPaths` (`sys.path` additions per interpreter,
    `settings.rs`:L1864-1881)
  - `languages.go.goroot`, `gopath`, `buildTags`, `modules.env`. **`modules.env` entries are copied
    into gopls `build.env`** (`crates/ide-sdk/src/apply.rs`:L1369-1374). [INFERENCE] That means
    `GOPACKAGESDRIVER` (rules_go's gopackagesdriver) could be set this way, because go/packages reads
    `GOPACKAGESDRIVER` from the configured env.
- **`project.write-file` may write `.openidea/settings.toml`.** `sandbox::resolve_writable_in_root`
  (`crates/ide-plugin/src/sandbox.rs`:L313-325) refuses only paths outside the root and git's own
  files. The `.openidea`/`.idea`/`.vscode` refusal (`sandbox.rs`:L209-213) applies **only** to
  background document edits (`editor.apply-edits-at`).
- **[INFERENCE, must verify]** A Bazel plugin with `project.write` could perform "sync" by
  rewriting `[projectStructure]` and `[languages.*]` in `.openidea/settings.toml`. This file is the
  closest OpenIDEA analogue of IntelliJ's module model. Open questions:
  - (a) whether the IDE hot-reloads the file on external change, or only on reopen. Look in
    `crates/ide-workspace/src/settings.rs` for a watcher.
  - (b) whether a project file may set every key. `settings.rs`:L1021 notes that "a project's own
    settings.toml cannot change the IDE-wide list…", so some keys are global-only.
  - (c) merge conflicts with the user's own edits. Write with a TOML-preserving editor and own only
    the keys the plugin sets.
  - (d) whether root detection of Maven/Gradle overrides these entries (`unmarked` exists for
    user-unmarked auto roots).
- There is no general BSP client. The only BSP code is Xcode's (`crates/ide-host/src/ops/xcode_bsp.rs`),
  so hirschgarten's BSP server approach cannot be plugged into the host directly.

### 11.4 Other possible workarounds [INFERENCE, all need verification]

1. **Generate the files language servers natively read**, with `project.write` (high-risk; trusted
   project; refuses `.git`; `invalid` if the editor is dirty):
   - **Java (jdtls)**: Eclipse `.project` + `.classpath` with `<classpathentry kind="src" path="…">`
     and `kind="lib" path="<abs jar>"` entries. Jars would point into `bazel-out`/output_base
     (absolute paths). jdtls imports Eclipse projects. Need to check how OpenIDEA configures jdtls
     (`languages/java.toml`:L33+, and the `java/` bundles) and whether its own Maven/Gradle import
     would conflict. Alternatively a generated `pom.xml`/Gradle stub is too hacky.
   - **Python (basedpyright/pyright)**: `pyrightconfig.json` with `extraPaths` and `executionEnvironments`
     pointing to `bazel-bin/...runfiles` or external repos. Note `pyproject.toml#tool.basedpyright`
     takes precedence.
   - **Go (gopls)**: needs `GOPACKAGESDRIVER` env (rules_go's gopackagesdriver) for the gopls process.
     Plugins can't change built-in server env. A `go.work`/`go.mod` stub is not viable. Possibly
     `.vscode`-style gopls settings are not read. **Likely a gap.**
   - **Kotlin (kotlin-lsp)**: unknown configuration surface. Probably a gap.
   - **C/C++ (clangd)**: generate `compile_commands.json` (hedron's compile-commands extractor approach)
     via `bazel aquery`. clangd reads it from the root or `build/`. **This one works well**: the
     `c.toml`/`cpp.toml` root markers already mention bazel files (grep hit in `languages/c.toml` and
     `cpp.toml`).
2. **`lsp:<server>` custom requests**: `language-servers.request(project, "jdtls", "java/…", params)`
   for server-specific methods (e.g. `java/projectConfigurationUpdate`, `java/buildWorkspace`). LSP
   namespaces (`workspace/executeCommand`, `workspace/didChangeConfiguration`) are **blocked**
   (`host.wit`:L248-253). So jdtls `java.project.referencedLibraries` settings cannot be pushed this
   way.
3. **Read files outside the project** (external repos, generated sources) with
   `fs.read:<output_base>` grants, e.g. `fs.read:~/.cache/bazel` on Linux or
   `fs.read:/private/var/tmp` on macOS. These must be declared statically in the manifest (`~/`
   allowed, `/` refused; `crates/ide-extension/src/capability.rs`:L395-399). `views.open-location`
   and `editor.open` only open project/plugin-dir/install-dir paths, so **[INFERENCE] external
   sources cannot be opened in an editor** unless copied into `plugin-dir` (which `open-location`
   accepts). `language-servers.definition` drops results outside project roots.
4. **Upstream contribution** (the cleanest long-term option): README:L4117-4123 says a plugin needing a new IDE extension point (a new
   `contributes.<point>`) should bring that extension point to the OpenIDEA repo as its own PR. A
   "project model / source roots / libraries" contribution point would be the clean solution for the
   Bazel port.

---

## 12. Tool-window tree for Bazel targets: concrete recipe

```toml
engines.openidea = "^1.21"
wasm = "dist/plugin.wasm"
activation = ["on-startup-finished"]   # or on-event:files-changed / on-view:bazel-targets
[capabilities]
required = ["project.read", "events", "storage", "process:bazel"]
optional = ["project.write", "run.output", "fs.read:~/.cache/bazel", "code.semantics"]

[[contributes.views]]
id = "bazel-targets"
title = "Bazel"
icon = "icons/bazel.svg"
location = "right"
detail = true
when = "workspaceContains:MODULE.bazel || workspaceContains:WORKSPACE || workspaceContains:WORKSPACE.bazel"

[[contributes.commands]]
id = "sync"
title = "Bazel: Sync Project"
icon = "refresh"
[[contributes.commands]]
id = "build-target"
title = "Bazel: Build Target"
[[contributes.menus]]
menu = "viewItem.context"
view = "bazel-targets"
command = "build-target"
when = "viewItemKind == target"
[[contributes.menus]]
menu = "mainToolbar"
command = "sync"

[[contributes.languages]]
path = "languages/starlark.toml"
[[contributes.providers]]
kinds = ["definition", "completion", "gutter-actions", "code-lenses", "document-links", "hover", "diagnostics", "formatting"]
languages = ["starlark"]
[[contributes.documentIndexers]]
extensions = ["bzl", "bazel"]
[[contributes.runConfigurations]]
files = ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel"]
[[contributes.runAnything]]
prefix = "bazel"
[[contributes.searchCategories]]
id = "targets"
title = "Bazel Targets"
```

Rust: `register_plugin!(Bazel, views, details, providers, language_features, hover, diagnostics, indexing, execution_configurations, test_results, run_anything, run_configuration_completion, search, syntax)`.

Note: the `[[contributes.providers]]` block mixes `providers`-kinds and `language-features`-kinds; each
kind maps to its export (§4.2).

---

## 13. Development and packaging (README:L42-80, L3983-4123)

- Tooling:
  - `openidea-plugin new|build|check|link|unlink|links|pack|keygen|index|merge|endorse`.
  - `build` = `cargo build --release --target wasm32-wasip2` + copy + `check`.
  - `link` registers a dev folder in `links.json`. Then use Settings › Plugins › Reload.
- Rust SDK: `sdk/rust/openidea-plugin` (git tag dependency). `MockHost` for native `cargo test`
  (enforces capabilities, versioned docs, records calls).
- Cargo profile recommended: `opt-level="s"`, `lto`, `strip`, `panic="abort"`, `crate-type = ["cdylib", "rlib"]`.
- Packages are `<id>-<version>.oiplugin` zips, optionally Ed25519-signed (`SIGNATURE.json`).
  Marketplaces are a static `index.json`.
- Install sources:
  - Settings › Plugins (folder or `.oiplugin`)
  - linked dev folders
  - project plugins in `<project>/.openidea/plugins/<name>/` (trusted projects only, not remote)
- Versioning rules (README:L4147-4184):
  - Released types and signatures never change. Hosts may add imports. Exports never gain functions.
  - The component's API version = the highest `openidea:plugin/*` version it imports or exports. A
    newer minor than the IDE is refused.
- Translations: `locales/<tag>.json` maps English source text to translations.
- Settings schema types: `boolean`, `string` (`enum`, `multiline`), `number`, `integer`, arrays and
  object tables (1.3); `presentation`, `enumOptions`, `when` (1.21). Read with `settings.get(key)`.
  ≤ 32 pages, 200 settings.
