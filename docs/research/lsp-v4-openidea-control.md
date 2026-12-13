# LSP v4: what a plugin (or its daemon) can control about OpenIDEA's built-in language servers at runtime

Read-only research, 2026-12-13. The question: without a project reopen, what can gleisdreieck change in the built-in
servers (jdtls, kotlin-lsp, gopls, basedpyright, clangd, metals, buf)? That covers settings, env, initializationOptions,
restart, extra servers and jdtls bundles. The goal is to let Bazel drive LSP configuration live.

Sources:
- `_ref/openidea` at `6b0490c` (2026-12-06, API 1.21). Paths below are relative to it unless they start with
  `plugin/`, `crates/gd-*` or `docs/`.
- Upstream `main` at `7e885f9d74` (2026-12-13, API 1.23), checked with
  `gh api repos/l0ng-ai/openidea/commits?path=…`. Section 0 lists what changed there.
- Tags:
  - **CODE**: read in the source.
  - **SERVER**: behaviour of the language server itself, not verified here.
  - **MAIN**: differs on upstream `main`.

---

## 0. Changes on upstream main since our ref (relevant ones only)

| Area | Status on `main` |
|---|---|
| `language-servers` WIT (`wit/host.wit`) and `crates/ide-lsp/src/plugin_requests.rs` | **Unchanged**: the interface text is identical and the file hash is the same. The method filter below still applies. |
| `crates/ide-sdk/src/apply.rs` | Maven and Gradle fixes only. `merge` and `server_protocol_overrides` behave the same (`apply.rs:922`, `:1882` on main). |
| `LspManager::reconfigure` | Same rule: a change in `settings` only is sent with `didChangeConfiguration`, and any other change restarts the server (main `lib.rs:5724-5764`). |
| **Git-ignored files** | **Fixed** by `cc10cf3cd6` "send git-ignored files to language servers (#9588)", 2026-12-11. A change under an ignored path now reaches a server when it matches a file-watch glob that server registered (`watched_files_changed_with_ignored`). Before this fix, the `.classpath`, `workspace.json` and `compile_commands.json` that we list in `.gitignore` never reached the servers' watchers: at `6b0490c`, `project.rs:3009-3021` passes only `created`/`modified`/`removed`/`generated`, while `FsBatch.ignored` (`ide-vfs/src/lib.rs:402-405`) is dropped. |
| **Java server order** | **Changed** by `ea994abc26` "Prefer java-analyzer for Java language support", 2026-12-06. `languages/java.toml` now lists `java-analyzer` first, with root markers `java-analyzer.toml`, `pom.xml`, …, `.project`, and gives **jdtls `fallback = true`**. jdtls now starts only when java-analyzer is not installed. With java-analyzer installed, our `lsp:jdtls` calls return `not-found` and the generated `.classpath` is not used (java-analyzer reads `.classpath` only as a PDE/Tycho supplement to a Maven import). See §6. |
| Plugin API 1.22/1.23 | Hidden commands, `ui.pick-at`, byte-range reads (closes our H11), web tabs, the Maven build model, and `workspace.reload-maven()` / `run-maven()` (`build.run`). `reload-maven` is the first case of a plugin triggering a build-tool reload. There is still no settings, restart or server-config API. |

---

## 1. The `lsp:<server>` capability: what a plugin may send

**API** (`vendor/openidea-plugin/wit/host.wit:238-282`, the same on main):
- `language-servers.request(project, server, method, params)` and `notify(...)`, against a server **already running**
  for the project. `server` is the `name` from `languages/<id>.toml`.
- Read-only semantic queries (`definition`, `references`, `hover-info`, …) need `code.semantics`, not `lsp:`.

**Gate** (`crates/ide-lsp/src/plugin_requests.rs:11-37`). `plugin_method_allowed` refuses these methods with
`invalid`:
- an empty method;
- anything starting with `$/`;
- `initialize`, `initialized`, `shutdown`, `exit`;
- any method whose first segment is one of `textDocument`, `workspace`, `window`, `notebookDocument`,
  `callHierarchy`, `typeHierarchy`, `completionItem`, `codeAction`, `codeLens`, `documentLink`, `inlayHint`,
  `workspaceSymbol`, `client`, `telemetry`.

The tests list exactly what is refused (`:94-128`), including `workspace/executeCommand`.

**Other rules:**
- **Target.** `plugin_target` (`plugin_requests.rs:42-59`) takes the running server of that name rooted at the project
  root, else the first one. It **never starts one** and returns `not-found` when none runs.
- **Host side** (`crates/ide-host/src/plugins/api.rs:3236-3263`): API ≥ 9 and a trusted project
  (`Denied("project is not trusted")`). The params must be JSON.
- **Server lookup** (`api.rs:4742-4767`): a request runs within the invocation's time budget. A notification is fire
  and forget. NotFound and Unavailable both map to `not-found`.
- **Risk.** `Lsp(_)` is High risk (`crates/ide-extension/src/capability.rs:66-68`, `:127`). The prompt reads "Send
  requests to the {server} language server, which reads and changes the project's files" (`:180-182`). Each grant
  covers one server name.

### What this means per server

| Server (`name`) | Allowed (own namespace) and useful to us | Refused, though we would want it |
|---|---|---|
| `jdtls` | `java/projectConfigurationUpdate` (we use it, `plugin/src/effects.rs:501`), `java/projectConfigurationsUpdate` (the host uses it too, `ide-lsp/src/jdtls.rs:1105-1109`), `java/buildWorkspace` (`jdtls.rs:1146-1160`), `java/classFileContents` | `workspace/didChangeConfiguration`. Also `workspace/executeCommand`, which carries every jdtls delegate command (`java.project.import`, `java.project.getClasspaths`, `java.project.addToSourcePath`, OpenIDEA's own `openidea.java.updateProjectConfigurations` / `openidea.java.refreshArchives`, `java/java-usages/plugin.xml:21-22`) |
| `kotlin-lsp` | `intellij/reloadWorkspace` (we use it, `plugin/src/jvm.rs:34`). Caveat from `docs/research/kotlin-lsp-import.md:250`: it replaces the server's initialization options with the ones sent | `workspace/executeCommand` (`exportWorkspace`, …) |
| `java-analyzer` (MAIN default) | `java-analyzer/*` (for example `java-analyzer/projectClasspath`, per its `docs/configuration.md`) | `workspace/didChangeConfiguration` |
| `gopls` | **nothing useful**: every gopls command goes through `workspace/executeCommand` | `workspace/didChangeConfiguration` (`buildFlags`, `env`, `directoryFilters`), `gopls.*` commands |
| `basedpyright` | nothing | `workspace/didChangeConfiguration` (`analysis.extraPaths`), `basedpyright.restartserver` (an executeCommand) |
| `clangd` | nothing (its extensions are `textDocument/switchSourceHeader`, `textDocument/ast` and `$/memoryUsage`, all refused) | `workspace/didChangeConfiguration` `compilationDatabaseChanges` |
| `metals` | `metals/*` notifications, which are UI-side state, not import | `build-import` / `build-connect` / `build-restart` (all executeCommand) |
| `buf` | nothing | — |

**Conclusion.** Only jdtls, kotlin-lsp and java-analyzer expose a reload method that a plugin may call. No server can
be reconfigured through `lsp:`, because every configuration path is in the `workspace/` namespace.

`[[contributes.serverCommands]]` (API 1.9, `crates/ide-host/src/plugins/ui_points.rs:1941-1970`, needs `lsp:<server>`)
works the other way round. It routes a command that the *server* puts in a lens, action or hint, and that no server
executes itself, to a plugin command. It does not let a plugin drive the server.

---

## 2. How server launch and config are built

A per-project hook builds each server's config: `lsp.set_config_hook(...)` in `crates/ide-host/src/project.rs:306-440`.
The order is:

1. **Settings source** (`project.rs:307-313`):
   - A workspace member re-reads its settings from disk (`SettingsStore::load`).
   - The **opened project uses the cached `settings.effective()`**, which is re-read only by `SettingsStore::reload`
     (`crates/ide-workspace/src/settings.rs:527-531`).
2. **`server_launch_overrides`** (`crates/ide-sdk/src/apply.rs:1834-1851`) applies the command and args from
   `[languageServers.<name>]`.
3. **`configure_server`** (`apply.rs:1243-…`) applies toolchain logic:
   - Python servers get `python.pythonPath`, `VIRTUAL_ENV` and `PATH` (`:1262-1281`).
   - gopls gets protocol **settings** `buildFlags`, `env` (from `languages.go.buildTags` and
     `languages.go.modules.env`) and `gofumpt`, plus env `GOROOT` / `GOPATH` (`apply.rs:1369-1397`; `ide-sdk/src/go.rs:9-36`).
     The comment says it outright: "Keep these in protocol settings so changes do not restart the server process."
4. **clangd.** `configure_clangd_database` (`project.rs:142-159`) adds `--compile-commands-dir=<cmake build dir>`
   only when the root has no `compile_commands.json` and no `.clangd` naming a database. This is decided when the
   server starts, through its args.
5. **Python extra paths.** `configure_python_extra_paths` (`apply.rs:1065`) sets them from attached dependency roots
   and the interpreter's user paths (`project.rs:349-358`).
6. **jdtls** (`project.rs:359-436`):
   - `configure_source_paths` and `configure_project_structure` (from `projectStructure`, the subject of H1 #8400).
   - Bundles = managed `java-debug` + `java-usages` + `jvm-inspect` + `kotlin-bridge` (`project.rs:391-396`).
     `configure_jdtls` merges them as `initializationOptions.bundles` (`ide-sdk/src/java.rs:483-493`, `:615`).
   - Lombok agent, JDK selection, Gradle and Maven settings.
   - The `-data` workspace key **includes `sourcePaths`, `outputPath` and `referencedLibraries`**
     (`java.rs:507-518`). Changing any of them means a new jdtls workspace and a full re-import.
7. **`server_protocol_overrides`** (`apply.rs:1854-1880`, called **last** at `project.rs:438`) applies
   `[languageServers.<name>]`:
   - `env` is extended.
   - `features` and `codeActionKinds` are replaced.
   - `initializationOptions` and `settings` are deep-merged with `merge` (`apply.rs:908-921`). **Arrays replace, they
     do not append.** So setting `languageServers.jdtls.initializationOptions.bundles` *drops* OpenIDEA's own four
     bundles unless the user lists them again, and their paths are versioned in the data dir (`java.rs:1818-1821`).

The schema of `[languageServers.<name>]` is `LanguageServerSettings` (`crates/ide-core/src/settings.rs:862-900`):

| Field | Effect |
|---|---|
| `enabled` | Off stops the server for every language. |
| `command` | Replaces the definition's executable. |
| `args` | Replaces the definition's arguments. |
| `env` | Added to the server's environment. |
| `initializationOptions` | Merged over the definition's options; "sent once at startup". |
| `settings` | Answers the server's `workspace/configuration` requests; "pushed with `workspace/didChangeConfiguration` without a restart". |
| `languages`, `rootMarkers` | Define a custom server. |
| `features`, `codeActionKinds` | Replace the definition's lists. |

What reaches the wire:
- At start: `initialize` with `initializationOptions`, then one `workspace/didChangeConfiguration` with
  `all_settings(cfg)` (`crates/ide-lsp/src/lib.rs:1262-1272`).
- For jdtls, `all_settings` takes `initializationOptions.settings` merged with `settings` (`ide-lsp/src/handler.rs:939-960`).

### When a change is applied live

`LspManager::reconfigure` (`ide-lsp/src/lib.rs:4694-4770`) recomputes each server's config through the hook:
- **Only `settings` differ**, and no jdtls source path was removed: the new config is stored and
  `workspace/didChangeConfiguration` is sent (`:4732-4744`). This is live.
- **Anything else differs** (`env`, `args`, `command`, `initializationOptions`, the locale): the server is
  **stopped and started again** (`:4746-4758`). This is a host-driven restart, still without a reopen.

What triggers `reconfigure`:
- A `settings_set` from the **Settings UI**: a key under `languages`, `tools`, `languageServers` or `projectStructure`
  (`crates/ide-host/src/ops/project.rs:532-553`). `settings_set` is a frontend IPC command (`ops/project.rs:139-155`),
  not part of the plugin API.
- Changes to `composer.json` or `tsconfig*.json` on disk (`project.rs:659-663`, `:2753-2758`).
- Changes to content roots or jdtls import roots (`lib.rs:695-726`).
- A Build/Maven reload (`ops/build.rs:830-843`).
- Trust changes and tool installs.

**Nothing watches `.openidea/settings.toml`.** There is no watcher, and the only `settings.reload()` callers are UI and
host commands (`ops/project.rs:223`, `:303`, `:412`, `:425`; `plugins/run_targets.rs:219`; `ops/agent.rs`). So what
our plugin or daemon writes there today (the Go packages driver, `plugin/src/go.rs:122-145`) reaches the servers only:
- on a project reopen;
- by accident, the next time the user changes any setting in the UI (the write re-reads every layer from disk,
  `settings.rs:527-531`), if that key happens to trigger `reconfigure`.

Our user guide's "reopen the project" (`docs/user-guide.md:213-214`) is therefore correct. Background document edits
also refuse `.openidea/**` (`crates/ide-plugin/src/sandbox.rs:175-176`, `:209-213`). `fs` writes with `project.write`
are the route we use today.

---

## 3. Files a server re-reads live (no settings, no restart)

The host forwards disk changes to running servers as `workspace/didChangeWatchedFiles`, matched against each server's
own registrations:
- the project watcher calls `watched_files_changed(&lsp, batch)` (`project.rs:658`, `:3009-3021`);
- the glob matcher is `ide-lsp/src/file_watch.rs`;
- roots outside the project get extra watchers (`project.rs:2707-2724`);
- a file open in the editor is skipped, unless the change is a deletion (`lib.rs:3645-3652`).

So any file that a server watches *itself* or *registers a watcher for* is a live channel. A native daemon can write
it directly.

| File | Server | Live? | Notes |
|---|---|---|---|
| `.classpath` / `.project` | jdtls | Yes through its registered watchers (SERVER), plus our explicit `java/projectConfigurationUpdate` | Was blocked when git-ignored at `6b0490c`; **fixed on MAIN** (#9588). Other failure modes are in `docs/research/jvm-navigation-diagnosis.md` §0.4. jdtls is a fallback on MAIN (§0). |
| `java-analyzer.toml` | java-analyzer (MAIN default) | **Yes**: "Changes to build files such as … `java-analyzer.toml` trigger reimport" (its `docs/configuration.md`) | `[[module]] name/root/sources/test_sources/classpath/language_level/output` selects a manual import. It is a natural Bazel target for Java (not Kotlin). Note that "java-analyzer gets its workspace folders only when it starts" (MAIN `lib.rs:933-934`). |
| `workspace.json` | kotlin-lsp | Yes. The server watches it itself (`docs/research/kotlin-lsp-import.md:24`). Our `intellij/reloadWorkspace` covers a file created after start | — |
| `pyrightconfig.json` / `pyproject.toml` | basedpyright | Yes through its own registered watchers (SERVER) | So `extraPaths`, `executionEnvironments` and so on can be driven from a file, **without** `.openidea/settings.toml`. A project `pyrightconfig.json` overrides settings (comment at `languages/python.toml:19-21`). |
| `compile_commands.json` at the root | clangd | Re-read on change (SERVER, UNVERIFIED) | A *different directory* needs `--compile-commands-dir`, which is an arg: restart only (`project.rs:142-159`). The frontend restarts clangd itself only for CMake profile switches (`src/features/run/clangdDatabase.ts:24-29`). |
| `go.mod` / `*.go` | gopls | Yes | `BUILD.bazel` changes are not watched by gopls (SERVER). With `GOPACKAGESDRIVER` the driver is called again on Go file and `go.mod` changes. The driver path itself is `env`, held in settings (§2). |
| `.bsp/*.json` | metals | Read at connect (SERVER) | Reconnecting is `build-connect`, an executeCommand, so it is refused. |
| `buf.yaml` | buf | Yes (SERVER) | — |
| `.openidea/settings.toml` | (host) | **No** | See §2. |

---

## 4. Restart

- There is no plugin API that restarts a server. `command-runner.execute` (High risk `ide.commands`) runs only
  registered IDE action ids, and **no action restarts a language server**. Restarts come from three places:
  - the status widget (`src/features/code-insight/ServerStatus.tsx:171` → `servers.ts:105-108`);
  - remote-dev "Restart Language Servers" (`src/features/remote-dev/environment.ts:30-63`);
  - the CMake clangd hook.
- The host already has what such an API would need:
  - `lsp_restart(window, server_id)` (`crates/ide-host/src/ops/lsp.rs:2598-2607`, `trust = trusted`);
  - `lsp_restart_named(name)` across projects (`:2617-2633`);
  - `lsp_stop` (`:2611-2614`).
- An indirect restart is possible: any `reconfigure` that sees a non-`settings` difference restarts the server (§2).
  A plugin cannot cause one today.

---

## 5. Coexisting servers and extra servers

- **Plugin languages** (`[[contributes.languages]]`, `crates/ide-language/src/plugin_point.rs:1-15`) can declare
  `[[language-servers]]`. Each program needs a `process:<program>` grant and is pinned to the approved file
  (`ide-language/src/lib.rs:264`, `:291`). The catch: **built-in definitions win on id and extension clashes**
  (`plugin_point.rs:13`, test `:251-264`). A plugin cannot add a server to `java`, `go`, `python` or `kotlin`. It can
  only serve its own language (our `starlark`/`bazel` files).
- **`joins = "<lang>"`** (`ide-language/src/lib.rs:217-222`) works in one direction: it lets *another language's*
  server also read this language's files. It does not let a plugin's server join Java.
- **The user** can add a custom server to a built-in language: `[languageServers.<name>] languages = ["java"]`,
  with `command` and `rootMarkers` (`apply.rs:1752-1765`, `:1787-1832`). It runs **next to** jdtls; `features` can
  narrow it. It is not pinned (`apply.rs:1839-1842`) and lives in settings, which the plugin cannot apply live (§2).
- On MAIN, which server serves Java is decided by install order (java-analyzer > jdtls). Upstream #9452 (open) asks
  for a per-language picker on the settings page.

---

## 6. jdtls bundles (the salesforce "Bazel Java language server" route)

- **Mechanism.** OpenIDEA builds four OSGi bundles into the binary:
  - `java/java-usages/plugin.xml` has `delegateCommandHandler`s such as `openidea.java.refreshArchives` and
    `openidea.java.updateProjectConfigurations`;
  - `jvm-inspect`, `kotlin-bridge`, plus the managed `java-debug`.

  `ide-sdk/src/java.rs:1818-1830` extracts them to the data dir and lists them in `initializationOptions.bundles`
  (`project.rs:391-396`; `java.rs:615`). The host calls their commands through `workspace/executeCommand`
  (`ide-lsp/src/jdtls.rs:965-984`).
- **No plugin contribution point** exists for jdtls bundles. Neither the 1.21 WIT nor MAIN's 1.23 WIT mentions bundles
  or jdtls.
- **The only route is user settings**: `[languageServers.jdtls] initializationOptions.bundles = [...]`, applied after
  `configure_jdtls`. Its problems:
  - arrays replace, so OpenIDEA's own bundles are lost;
  - it needs a restart;
  - it is a settings file that is not applied live.
- **salesforce/bazel-eclipse** is **archived** on GitHub; the last release is 1.5.3, from 2022-10.
  - `bundles/com.salesforce.bazel.eclipse.jdtls` contributes `org.eclipse.jdt.ls.core.importers`
    (`BazelProjectImporter`, order 200), `buildSupport` and delegate commands `java.bazel.syncProjects` /
    `java.bazel.updateClasspaths`.
  - It requires `com.salesforce.bazel.sdk`, `…eclipse.core`, `…importedsource` and logback bundles, so the list would
    hold several jars, and it needs `JavaSE-21`.
  - Its commands are executeCommand, which a plugin may not send (§1).
  - Its importer would compete with our `.classpath` model (two importers: Bazel order 200, the Eclipse one) and runs
    Bazel itself inside jdtls, which duplicates the daemon.
  - **Not recommended.** A tiny bundle of our own could work technically: an importer that reads the daemon's model,
    or a delegate command such as "reload Bazel model". It needs the contribution point N5 below, and the
    executeCommand allow-list N3.

---

## 7. Our filed upstream issues that matter here (`docs/UPSTREAM.md`)

All are open with the `planned` label unless noted. The maintainers' comment on #8400: they will design #8400–#8416
"as one additive API 1.x step", and draft PRs (a WIT change plus a host test) are welcome.

| Id | Issue | Why it matters for LSP control |
|---|---|---|
| H1 | [#8400](https://github.com/l0ng-ai/openidea/issues/8400) | Supply Project Structure (roots, excludes, libraries, module JDK) and apply it without a reopen. It feeds jdtls `sourcePaths`/`referencedLibraries`/`outputPath` (`ide-lsp/src/jdtls.rs:68-…`, `:81-…`) and Python extra paths. It is the main channel for Java/Python, but it does **not** cover server settings/env (gopls `GOPACKAGESDRIVER`, clangd args). |
| H5 | [#8404](https://github.com/l0ng-ai/openidea/issues/8404) | Re-list dynamic run configs. Not LSP; listed only because the same "invalidate" pattern fits N1/N2. |
| H17 | [#8416](https://github.com/l0ng-ai/openidea/issues/8416) | Project-owned timers and processes, so the plugin can schedule the post-sync `reloadWorkspace` / `projectConfigurationUpdate` without a window. |
| H18/H19/H24 | [#8438](https://github.com/l0ng-ai/openidea/issues/8438), [#8439](https://github.com/l0ng-ai/openidea/issues/8439), [#8444](https://github.com/l0ng-ai/openidea/issues/8444) | Daemon to plugin signalling: when the daemon finishes writing the model, the plugin must wake up and send the `lsp:` notification. #8439 is largely addressed on main (`810263af98`, #8477). |
| H21 | [#8441](https://github.com/l0ng-ai/openidea/issues/8441) | Host-managed helper processes for the daemon. |

None of the filed issues asks for live server settings, restart, executeCommand, server-ready events or bundles. N1–N7
below would be new.

---

## 8. Draft new host requests (one per issue, as upstream CONTRIBUTING asks)

**N1 — Plugin API: let a plugin layer `workspace/configuration` settings onto a built-in language server, applied live**
- A build-tool plugin knows things the server's settings must carry: gopls `env.GOPACKAGESDRIVER` / `directoryFilters`
  / `buildFlags`, basedpyright `analysis.extraPaths`, jdtls `java.project.*`. Today it can only write
  `.openidea/settings.toml`, which is read at project open.
- Proposal: `language-servers.set-settings(project, server, json)`, gated by `lsp:<server>`. It stores a per-plugin
  layer merged under the user's `[languageServers.<name>].settings`, and runs the existing `reconfigure` path
  (`ide-lsp/src/lib.rs:4732-4744`), which already pushes `workspace/didChangeConfiguration` without a restart.
- The layer is removed when the plugin is disabled. The user's own settings still win. It is visible in
  Settings › Language Servers.

**N2 — Plugin API: let a plugin set a built-in server's environment and initializationOptions, restarting it when they change**
- Some values are only read at launch: `GOPACKAGESDRIVER` as a process env, clangd `--compile-commands-dir`, jdtls
  bundles or JVM args, kotlin-lsp `projects`/`buildTools`.
- Proposal: `language-servers.set-launch(project, server, {env, args-append, initialization-options})`, gated by
  `lsp:<server>` (High risk, because it starts code). It is applied through `server_protocol_overrides`, before the
  user layer. The existing `reconfigure` restarts the server only when the result differs (`lib.rs:4746-4758`).
- This replaces "edit settings.toml, then reopen the project" (`docs/user-guide.md:213`) with one call after each sync.

**N3 — Plugin API: allow named `workspace/executeCommand` commands for a granted server (`lsp:<server>:<command>`)**
- `plugin_method_allowed` refuses every `workspace/*` method (`plugin_requests.rs:11-37`). Yet the reload and import
  operations of jdtls (`java.project.import`, `java.project.getClasspaths`), gopls (`gopls.*`), basedpyright and
  metals (`build-import`, `build-connect`) exist only as executeCommand.
- Proposal: a capability `lsp:<server>:<command>` (an exact id or a `prefix.*`) that lets
  `request(project, server, "workspace/executeCommand", {command, arguments})` through for those commands only.
- The approval dialog names the command. The host keeps its own `openidea.*` commands private unless listed.

**N4 — Plugin API: restart (or stop) a running built-in language server**
- The host already has `lsp_restart` / `lsp_restart_named` (`crates/ide-host/src/ops/lsp.rs:2598-2633`), but they are
  reachable only from the status widget. No IDE action id exists for `command-runner`.
- Several servers re-read their project model only at start: kotlin-lsp before `workspace.json` existed, clangd with a
  new database dir, java-analyzer's workspace folders, jdtls after a source-path removal.
- Proposal: `language-servers.restart(project, server)`, gated by `lsp:<server>`, limited by rate and to trusted
  projects. It returns `not-found` when the server is not running.

**N5 — Plugin API: contribute OSGi bundles to jdtls (`[[contributes.jdtlsBundles]]`), appended to OpenIDEA's own**
- jdtls extensions (project importers, delegate command handlers) are how build tools integrate with JDT LS. OpenIDEA
  ships four of its own (`project.rs:391-396`).
- A user's `initializationOptions.bundles` *replaces* them, because `merge` replaces arrays (`apply.rs:908-921`), and
  there is no plugin route.
- Proposal: plugin-packaged jars that the host extracts (hash-pinned like `process:` programs) and appends to
  `bundles`, gated by a High-risk capability ("runs code inside the Java language server"). Adding or removing one
  restarts jdtls.

**N6 — Plugin API: event when a language server becomes ready (or restarts) for a project**
- `request`/`notify` never start a server and return `not-found` before it runs (`plugin_requests.rs:47-55`). A
  reload sent at the wrong moment is therefore lost: kotlin-lsp's `reloadWorkspace` before import, or jdtls's
  `projectConfigurationUpdate` during its first import.
- Proposal: a `language-server-ready` event `{server, root, generation}`, delivered to plugins holding `lsp:<server>`.
  The host already marks ready in `lib.rs:1278-1285`.
- The plugin can then re-send its reload once, instead of polling.

**N7 — Settings: apply external changes to `.openidea/settings.toml` without a reopen**
- The project settings file is cached (`settings.rs:366-368`) and never watched. Only the Settings UI reloads it
  (`ops/project.rs:139-155`). Tools that generate it (a Bazel plugin writing `GOPACKAGESDRIVER`, a team's `git pull`)
  therefore take effect only on reopen.
- Proposal: watch the project's `.openidea/settings.toml`. On change, `reload()` and run the same `apply_setting` for
  the top-level keys that differ (`languageServers`, `languages`, `projectStructure`, …), which already reconfigures or
  restarts the affected servers.
- This one also fixes `git pull` and hand edits. It is the smallest change and would make the daemon's existing writes
  live with no new WIT.

N7 is likely the easiest to get accepted, and N1+N4 the most valuable. With N7, N3 (`java.project.*`, `gopls.*`) and
#8400, Bazel could drive every built-in server live.

---

## 9. What we can do today (no host change)

1. **Prefer files the server watches** over settings, because they are live:
   - `.classpath` + `java/projectConfigurationUpdate` (jdtls);
   - `workspace.json` + `intellij/reloadWorkspace` (kotlin-lsp);
   - **`pyrightconfig.json`** for basedpyright extra paths. It is a project file, it overrides settings and it is
     watched; this needs a check that the repo has no `[tool.basedpyright]`/`pyrightconfig.json` of its own;
   - root `compile_commands.json` for clangd.
2. **MAIN prefers java-analyzer.** Consider also writing `java-analyzer.toml` `[[module]]` entries (manual import;
   the server re-imports on change), and asking for `lsp:java-analyzer`. Scale is a concern: one module per target is
   too many in a monorepo with millions of targets, so modules would have to be grouped (per package root or per
   top-level directory). This needs a spike.
3. **After a sync**, keep sending `java/projectConfigurationUpdate` and `intellij/reloadWorkspace`. Treat `not-found`
   as "the server will read the file at start".
4. **gopls** still needs the settings.toml write plus a reopen (or N7/N1).
5. **Ignored files.** Once users are on a MAIN build with #9588, our `.gitignore` entries no longer hide the model
   files from the servers' watchers. On older builds, keep the existing `without_live_model_entries` handling
   (`crates/gd-daemon/src/sync/model.rs:599-640`).
