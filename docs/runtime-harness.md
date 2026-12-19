# Runtime harness: the real OpenIDEA, headless

Runs **OpenIDEA 0.1.61** (plugin API 1.24, rpc protocol 5; the official `openidea-server-macos-aarch64.gz` of the
v0.1.61 release, unpacked to `~/Downloads/openidea-server-0.1.61/openidea-server` after checking its `.sha256`) on
this Mac without a desktop window, installs our plugin package (`plugin/`) into it and drives it. For agents testing
gleisdreieck end to end. gleisdreieck 0.2.x needs API 1.24; to run the older 0.1.58 nightly (protocol 4) set
`GD_NIGHTLY_DIR=~/Downloads/openidea-nightly-20261205 GD_RPC_PROTOCOL=4`. The sections below were written against
that nightly; what changed for 0.1.61 is listed first.

**0.1.61 (2026-12-18, gleisdreieck 0.2.0 checks):**

- Project Structure: `host-call.sh <port> project_roots` lists the contributed folders with
  `detectedFrom: "plugin:gleisdreieck.bazel"`; `sdk_project_libraries '{"request":1,"onGroups":{"$channel":9}}'`
  lists *External Libraries* (one `library` group per contributed jar). Streaming arguments take
  `{"$channel": <any id>}`.
- Document index: the frontend drives it, so in host mode call `plugin_navigation_files` (the matched files, by
  extension and by `filenames`) and then `plugin_navigation_index '{"paths":[…],"request":N}'` before
  `lsp_references` / `lsp_rename` (`onPartial` is a channel too).
- Document index at scale (0.2.1): `plugin_navigation_files` truncates its inventory at 20 000 paths; feed it to
  `plugin_navigation_index` in batches of 128 (the frontend's `INDEX_BATCH_SIZE`) and count "association limit" /
  "invalid navigation anchors" lines in the server log. A `cargo xtask gen-scale --targets 250000 --packages 55000
  --emit workspace` tree reproduces the monorepo case (0.2.0: 14 911 skipped documents in one pass, 0.2.1: none).
  Without `gleisdreieck-daemon` on PATH, `process:gleisdreieck-daemon` is granted without a program, like a desktop
  whose login-shell PATH lacks `~/.local/bin`: the plugin shows "OpenIDEA did not find gleisdreieck-daemon".
- Language servers: `host-call.sh <port> ASYNC tools_install '{"name":"java-analyzer","request":1,"onEvent":{"$channel":1}}'`
  (and `kotlin-lsp`) installs them into `<home>/data/tools`; `lsp_goto` then answers from the real servers.

Everything lives in `scripts/runtime/*.sh` and `tools/runtime-e2e/` (Node + Playwright; not part
of the cargo workspace). Screenshots go to `target/runtime-shots/`.

## The one thing to know first

| mode | what runs | our plugin's wasm | use it for |
|---|---|---|---|
| **host** (`host-start.sh`, `StdioHost`) | `openidea-server --stdio`: the server a desktop window talks to for a remote project; it hosts the desktop's **code plugins** next to the project (`crates/ide-host/src/plugins/remote_host.rs`) | **runs** (activation, providers, commands, views, bazel processes, MCP tools) | all plugin behaviour |
| **web** (`start.sh`, Playwright) | `openidea-server --web` + the nightly's frontend in headless Chromium | **does not run**: web mode of this nightly starts no plugin host (`plugin_list` is stubbed to `[]`, other `plugin_*` commands answer "the plugin host has shut down"; `crates/ide-host/src/web_server/commands.rs:412`) | the real UI: language detection of plugin languages (synced with `plugin_sync_languages`), editor, Find Action, Problems, Run console, Settings |
| **MCP** (both modes) | the IDE's built-in MCP server, enabled per home | the plugin's MCP tools exist in host mode | a robust second channel (problems, run configurations, runs, plugin tools) |

So: **plugin E2E = host mode** (the plugin talks to the same host code as in the desktop; only the
window is missing, and the harness plays the window's part). Web mode only tests what the window
shows without the plugin. The `links.json` / `OPENIDEA_PLUGINS_DIR` mechanism of
`openidea-plugin link` is read by the **desktop** plugin host only. Neither server mode reads it:
host mode installs a package the client sends (`plugin_sync_packages`, which validates it the same
way Install Plugin from Disk does), and web mode has no code-plugin host at all.

## Setup (once per machine; idempotent)

```sh
scripts/runtime/setup.sh
```

1. Gunzips `~/Downloads/openidea-nightly-20261205/openidea-server-macos-aarch64.gz` (checks
   the `.sha256` next to it) to `…/openidea-server`, `chmod +x`, removes `com.apple.quarantine`.
   `openidea-server --version` → `openidea-server 0.1.58-nightly.20261205 (protocol 4)`.
2. The web frontend of the same tag: `GIT_CONFIG_GLOBAL=/dev/null git -C _ref/openidea worktree add
   _ref/openidea-nightly v0.1.58-nightly.20261205`, then in it `pnpm install --frozen-lockfile &&
   pnpm build` (tsc + `vite build` → `_ref/openidea-nightly/dist`; no Rust). Skipped when
   `dist/index.html` exists (`GD_REBUILD_FRONTEND=1` forces it). mise.toml pins node 22.23.5 / pnpm
   11.28.12. The build also works with the node 26 on PATH.
3. `tools/runtime-e2e`: `npm ci` (playwright 1.64.1, smol-toml, @noble/hashes) and
   `npx playwright install chromium`.

Build the plugin before starting anything: `CARGO_FLAGS="--offline --locked" scripts/build-plugin.sh`
(→ `plugin/dist/plugin.wasm`).

## Isolation: one port, one home, one workspace copy per tester

```sh
WS=$(scripts/runtime/copy-fixture.sh ws-minimal /tmp/t1/ws)   # prints the physical path (/private/tmp/…)
```

- `<home>` is the server's `OPENIDEA_SERVER_HOME` (`config/`, `data/`, caches, installed plugin,
  grants, MCP discovery). Never share it and never use `~/.openidea`: the user's own OpenIDEA runs there.
- Ports: pick distinct ones per tester (for example 188xx). The MCP server always gets a free port (it is written to
  `<home>/data/mcp/server.json`).
- Always test on a **copy**. The IDE autosaves editor changes, and the plugin writes `.bazelbsp/`.
- Every workspace copy gets its own Bazel output base (`/private/var/tmp/_bazel_$USER/<md5>`) and Bazel
  server. `stop.sh` runs `bazel shutdown` there (`GD_KEEP_BAZEL=1` keeps it).
- Paths: macOS `/tmp` is `/private/tmp`; the IDE reports physical paths, so use what
  `copy-fixture.sh` prints.

## Host mode: the plugin actually running

### Shell (long-lived daemon + JSON API)

```sh
scripts/runtime/host-start.sh "$WS" 18811 /tmp/t1/home            # grants: all (default) | required | none | a,b,c
scripts/runtime/host-call.sh 18811 doc_language "{\"path\":\"$WS/BUILD.bazel\",\"firstLine\":null}"
#   {"ok":true,"data":{"language":"starlark","uiMode":null}}
scripts/runtime/host-call.sh 18811 doc_open "{\"path\":\"$WS/BUILD.bazel\"}"          # → DocumentInfo, id 1
scripts/runtime/host-call.sh 18811 lsp_completion '{"request":1,"doc":1,"pos":{"line":0,"col":0},"trigger":null}'
scripts/runtime/host-call.sh 18811 lsp_hover '{"request":2,"doc":1,"pos":{"line":11,"col":2}}'
scripts/runtime/host-call.sh 18811 lsp_semantic_tokens '{"doc":1}'
scripts/runtime/host-call.sh 18811 plugin_run_command '{"pluginId":"gleisdreieck.bazel","commandId":"sync","arg":null,"editor":null,"paths":null,"settingsScope":null,"commandChain":null,"request":null}'
scripts/runtime/host-call.sh 18811 POST /wait '{"contains":"target graph:","timeoutMs":300000}'
scripts/runtime/host-call.sh 18811 plugin_view_render '{"pluginId":"gleisdreieck.bazel","view":"targets","viewport":null,"doc":null,"editor":null}'
scripts/runtime/host-call.sh 18811 plugin_language_visuals '{"doc":1}'                # gutter actions (run/build icons)
scripts/runtime/host-call.sh 18811 GET '/log?grep=gleisdreieck'                       # plugin log lines
scripts/runtime/host-call.sh 18811 GET '/events?since=0'                              # everything the "window" received
CARGO_FLAGS="--offline --locked" scripts/build-plugin.sh && scripts/runtime/host-call.sh 18811 POST /resync   # hot reinstall
scripts/runtime/stop.sh /tmp/t1/home
```

`host-call.sh <port> <command> [json]` posts to `/invoke` and accepts any **project-host command**
in `_ref/openidea-nightly/src/bindings.ts` (argument names as in `__TAURI_INVOKE("<cmd>", {…})`; positions
are `{line, col}` 0-based; `request` is any unique number). Desktop-only commands answer
`command X is not available remotely`. Daemon routes: `GET /health`, `POST /invoke`,
`POST /invoke {async:true}` → `GET /result?id=` (or `host-call.sh <port> ASYNC <cmd> [json]`),
`GET /events?since=N`, `POST /wait {method?,type?,contains?,since?,timeoutMs?}`,
`GET /log?since=N&grep=RE`, `POST /resync {grants?}`, `POST /stop`.

What the window would show arrives as events (`/events`):

| UI element | how to read / act on it in host mode |
|---|---|
| editor language | `doc_language`, `doc_open(...).language` |
| problems | `event` type `diagnostics`, `source: "plugin-provider:gleisdreieck.bazel"`, after `doc_open` / `doc_edit` |
| highlighting | `lsp_semantic_tokens {doc}` (LSP-encoded), `plugin_language_visuals {doc}` (injections, colours) |
| completion / hover / goto / rename / format | `lsp_completion`, `lsp_hover`, `lsp_goto`, `lsp_rename`, `lsp_format` (plugin providers are merged in like a language server; "no running language server supports hover" means *no result*) |
| gutter icons | `plugin_language_visuals {doc}` → `gutterActions: [[pluginId, {line, icon, tooltip, command, argument}]]`; **click** = `plugin_run_command {commandId: <command>, arg: <argument>, editor:{path,language,selections,visibleLines}}` |
| quick picks / input boxes | plugin event `promptRequested {promptId, prompt:{kind,title,items:[{key,label}]}}` → `plugin_answer_prompt {promptId, answer:[key]}` (the command call blocks until then: use async) |
| Bazel tool window (targets view) | `plugin_view_render {pluginId, view:"targets", …}` → `{body:{kind:"tree",value:[…]}, status, toolbar}`; clicks/toolbar: `plugin_view_event`; refreshes: plugin event `viewChanged` |
| status bar item | plugin event `windowStatusItemChanged` (`id: "bazel"`, text + menu) |
| Bazel / Bazel Build output | plugin event `outputChanged {channel, text}` (full text each time) |
| notifications | plugin event `notification {level,title,body,actions}` |
| console links | `plugin_console_links` |
| run configurations | MCP `get_run_configurations` / `execute_run_configuration` |
| capability prompts | none: in host mode the client is the authority, so the grants are what the harness syncs (`host-start.sh … <grants>`, `POST /resync {"grants":"…"}`) |

### Node (one process, full control): `tools/runtime-e2e/lib/stdio-host.mjs`

```js
import { StdioHost } from "./lib/stdio-host.mjs";
const h = new StdioHost({ server, home, logFile: `${home}/server.log`, trustedRoot: ws }).start();
await h.initialize(); await h.openProject(ws);
await h.syncLanguages(pluginDir);                         // plugin_sync_languages (else BUILD.bazel = plaintext!)
await h.syncPackage(pluginDir, { granted: [...] });       // plugin_sync_packages (install + grants)
await h.invoke(cmd, args); h.events; h.waitEvent(pred); h.pluginLog("gleisdreieck.bazel");
h.runCommand(id, cmd, {arg, editor}); await h.nextPrompt(since); await h.answerPrompt(promptId, ["test"]);
h.outputChannel("Bazel"); h.notifications(); await h.stop();
```

Ready-made:

```sh
node tools/runtime-e2e/smoke-host.mjs "$WS" /tmp/t1/home [--sync] [--grants all|required|none|a,b]
node tools/runtime-e2e/examples/gutter-test.mjs "$WS" /tmp/t2/home   # sync → gutter → quick pick "test" → bazel test passes
```

### Grants and capabilities

`grants=all` grants the manifest's `required` + every `optional` capability, which is what a user who
clicked every Grant would have: `project.read events storage process:bazel process:bazelisk
process:buildifier project.write fs.read:~/.cache/bazel fs.read:/private/var/tmp run.output clipboard
editor.read lsp:jdtls …`. `fs.read:/private/var/tmp` covers the macOS output base `/private/var/tmp/_bazel_$USER`
(0.1.6 had dropped it, issue #4; 0.2.0 declares it again since OpenIDEA 0.1.61 accepts absolute paths of any OS). `process:<p>` grants are pinned by the server to the program found
on `PATH` (with its hash) in `<home>/data/remote-plugins/grants.json`. The scripts put
`/opt/homebrew/bin` (bazel = bazelisk, buildifier) on `PATH`. Use `required` / a list to test
degraded paths ("no process:bazel").

## MCP channel (both modes)

`start.sh` / `host-start.sh` / `smoke-host.mjs` write `<home>/config/settings.toml`:

```toml
[mcpServer]
enabled = true
address = "127.0.0.1"
fixedPort = false            # a free port per server → <home>/data/mcp/server.json {address,port,token,pid,version}
fixedToken = false
runWithoutConfirmation = true
```

```sh
scripts/runtime/mcp.sh /tmp/t1/home --list
scripts/runtime/mcp.sh /tmp/t1/home get_run_configurations
scripts/runtime/mcp.sh /tmp/t1/home gleisdreieck_bazel__bazel_targets '{"kind":"test"}'   # host mode only
scripts/runtime/mcp.sh /tmp/t1/home execute_run_configuration '{"configurationName":"…"}'
```

Transport (`tools/runtime-e2e/lib/mcp.mjs`): `POST http://127.0.0.1:<port>/mcp`,
`Authorization: Bearer <token>`, header `x-openidea-project: <workspace>`, JSON-RPC 2.0
(`initialize`, `tools/list`, `tools/call`). Stdio bridge for MCP clients:
`OPENIDEA_SERVER_HOME=<home> openidea-server --mcp-stdio --project <ws>`. 54 built-in tools in web
mode, 58 in host mode (plus `gleisdreieck_bazel__bazel_targets|bazel_target_info|bazel_owners|bazel_query`).
`get_project_problems` / `get_file_problems` list what a **window** reported (`mcp_report_problems`),
so they are empty in host mode (no window). Read diagnostics events there instead.

## Web mode: the real UI with Playwright

```sh
scripts/runtime/start.sh "$WS" 18801 /tmp/t3/home      # prints http://127.0.0.1:18801/?token=gd-18801
node tools/runtime-e2e/smoke-web.mjs /tmp/t3/home      # JSON report + target/runtime-shots/web-*.png
scripts/runtime/stop.sh /tmp/t3/home
```

`start.sh` runs `openidea-server --web --host 127.0.0.1 --port <port> --home <home> --web-dir
_ref/openidea-nightly/dist --project <ws> --token gd-<port>` (`GD_WEB_TOKEN` overrides; the
token in `?token=` sets a cookie). It waits for `/api/health` and writes `<home>/runtime.env`
(URL, TOKEN, PID, WORKSPACE, LOG). It then registers the plugin's four languages
(`bin/web-sync-languages.mjs`: a second WebSocket client, window `harness`, opens the project
because `plugin_sync_languages` is a trusted command). Never use the window label `main` for a
helper client: it supersedes the browser tab.

`tools/runtime-e2e/lib/ide.mjs` (`launch({url, token})` → `{browser, page, ide}`):

| helper | does |
|---|---|
| `ide.open()`, `waitForProject()` | loads the URL with the token; waits for the Project tree |
| `openFile(rel)`, `openFromTree(name)` | Go to File (⇧⌘O) / double-click in the tree; waits for `textbox "Editor for …"` |
| `runAction(name)` | Find Action (⇧⌘A), picks the option starting with `name` |
| `searchEverywhere(q, {tab})` | option texts |
| `editorText()`, `highlights()`, `gotoLine(l,c)` | rendered `.cm-line` text; spans with their classes (syntax/plugin/`cm-lintRange-*`) |
| `gutterMarkers()`, `clickGutter(line, nth)` | non-line-number gutter elements with 1-based line, classes, label |
| `stripeButtons()`, `openToolWindow(id, title)` | `[data-stripe-button=<id>]`, else Find Action `<title>`; returns `region "<title>"` |
| `problems("file" or "project")` | Problems tool window rows |
| `runConsole()` | text of the Run tool window's `role=log` console |
| `openSettings(page)`, `pluginsPage()`, `grantCapabilities(name, caps)`, `approvePrompt()` | Settings dialog / Plugins page (aria snapshot) / consent buttons |
| `languageOf(path)`, `responses(cmd)`, `events(type)` | the tab's own WebSocket traffic, e.g. `doc_open` → `language` |
| `statusBar()`, `notifications()`, `screenshot(name)` | evidence → `target/runtime-shots/<prefix>-<name>.png` |

Keys: the frontend reads `navigator.platform` (`MacIntel` in headless Chromium on macOS), so
shortcuts use `Meta` (`ide.mod`). Selectors: ARIA roles and names, `data-stripe-button`, and
CodeMirror classes only. CSS-module classes (`_stripeButton_fm7wz_328`) change with every build.
`grantCapabilities`/`approvePrompt` follow the desktop's consent UI and cannot be exercised on this
nightly's web mode (it lists no code plugins: "No local plugin packages").

## Plugin logs

- **Host mode**: the server's stderr, which is `<home>/server.log` (`host-start.sh`, `smoke-host.mjs`) or `h.stderr`. Plugin
  `host::log` lines and host-side refusals carry `plugin=gleisdreieck.bazel`, e.g.
  `WARN ide_plugin::wit_host: gleisdreieck: … plugin=gleisdreieck.bazel`.
  `grep 'plugin=gleisdreieck.bazel' <home>/server.log`, or `host-call.sh <port> GET '/log?grep=gleisdreieck'`.
  More detail: `OPENIDEA_LOG=info,ide_plugin=debug,ide_host::plugins=debug scripts/runtime/host-start.sh …`.
- Install/validation result: the `plugin_sync_packages` answer `{installed, failed:[{id,error}], missing, removed}`
  (`host-start.sh` prints it in `/health` → `install`). A rejected manifest/wasm shows up in `failed`.
- The plugin's output channels ("Bazel", "Bazel Build"): `outputChanged` events. Notifications:
  `notification` events. Storage/scratch files: `<home>/data/remote-plugins/.data/gleisdreieck.bazel/`.
  Installed package: `<home>/data/remote-plugins/gleisdreieck.bazel/`; grants: `…/remote-plugins/grants.json`.
- **Web mode**: `<home>/server.log` (no plugin lines: the wasm doesn't run). Browser console errors: `ide.consoleErrors`.

## Smoke result (2026-12-06, ws-minimal, plugin at this tree)

Host (`smoke-host.mjs --sync` on a fresh copy, about 20 s including the Bazel server start):

- `plugin_sync_packages` → `{"failed":[],"installed":["gleisdreieck.bazel"]}`: manifest, assets,
  SVGs and wasm linking against the API 1.21 WIT are accepted. `plugin_sync_languages` →
  `{"languages":4,"rejected":[]}`.
- `doc_language`: BUILD.bazel, defs.bzl, MODULE.bazel → `starlark`; .bazelrc → `bazelrc`;
  .bazelversion → `bazelversion`.
- completion 125 items; 35 semantic tokens (`function`, `parameter`, `macro`); diagnostics from
  `plugin-provider:gleisdreieck.bazel` on an unsaved edit (`error L40: Variable
  'undefined_symbol_xyz' is not defined.`, `hint L39: Load value "nothing" is never used`).
- "Bazel: Sync Project" runs real bazel (`info`, `query`, `mod`, aspect build): `quick sync: 16 targets`,
  `target graph: 7 targets, 7 imported`. The targets view renders packages `//`, `lib`, `tests`, `tools`.
  The four plugin MCP tools are listed and answer.
- Gutter → quick pick → `test` → `bazel test //tests:pass_test` → notification "tests passed" (`examples/gutter-test.mjs`).
- Plugin log: one remaining WARN (below).

Web (`smoke-web.mjs`): the Project tree loads. `doc_open` of BUILD.bazel answers `"language":"starlark"`, and the
frontend sends `plugin_activation_event {kind:"language", value:"starlark"}`. Comment with Line Comment
toggles `#`. The Problems view, MCP `run_command` → Run tool window console text, and Settings ›
Plugins ("No local plugin packages": no code-plugin host in web mode) all work. Screenshots: `target/runtime-shots/web-0*.png`.

## Plugin fixes made with the harness

- **Console link rule refused** (`WARN … console links: invalid: console link rule 0: pattern
  "(?:@@?[A-Za-z0-9_.~+-]*)?//…" could take too long on a long line`): the host's backtracking
  estimate (`crates/ide-host/src/plugins/console_rules.rs`) multiplies the optional `(?:@@?…*)?`
  group past its limit. `plugin/src/events.rs` now registers two rules: `@[@A-Za-z0-9_.~+-]*//…`
  (repo-qualified, first, so it wins overlaps) and `//…` (main repo). `plugin_console_links`
  shows both accepted. Test `events::tests` updated (25 passed).

## Findings left open (plugin behaviour, not the harness)

- `WARN … gleisdreieck: status item: invalid: can only ask the user from a command or event`: the
  window status item (`ui/status.rs`, `set_window_status_item_menu`) is set from a non-interactive
  call: opening a document (provider call → root adoption → `show_status`). The host's `require_window`
  refuses that (`wit_host.rs:609-623`). The item then appears only after a command/event.
- `plugin_run_targets` is `[]` (the plugin contributes run configs via `runConfigTypes`/MCP, not run targets): expected?
- Before the first sync the targets view status reads "Not synced · Bazel busy": the plugin starts
  bazel on its own right after activation (warm-up / quick sync).

## Known flakiness and limits

- Web mode cannot test plugin UI (gutter icons, semantic colours, Bazel tool window, plugin
  problems, capability consent). That needs a nightly whose web mode hosts code plugins, or the
  desktop app (DMG) driven through its Tauri MCP bridge (`_ref/openidea` skill `verify`). The
  desktop app opens real windows, so it is not headless.
- Host mode has no window, so `get_project_problems`/`get_file_problems` (MCP) are empty and editor
  `visibleLines`/selection come from what the test passes in `editor`.
- CodeMirror and the Run console render only rows near the viewport: `editorText()`/`runConsole()`
  see visible lines (enough for fixtures; scroll for long files/output).
- First bazel call per workspace copy starts a Bazel server (about 10 s). Bazelisk needs 8.2.0 cached
  (it is on this machine). Each copy costs an output base. Stop with `stop.sh` (shuts Bazel down).
- `plugin_run_command` for commands that open prompts blocks until the prompt is answered: call it
  async (`ASYNC`, or don't await in Node) and answer `promptRequested`.
- Run console text renders a moment after the Run tab appears: `runConsole({contains})` polls (an
  early version read it too soon and saw ""). Prefer waiting on content over fixed sleeps everywhere.
- A second WebSocket client with window `main` supersedes the browser tab (use `harness`).
- Ports: `start.sh`/`host-start.sh` refuse a port in use. Stale `<home>/*.pid` are detected. A
  `SIGKILL`ed daemon leaves `openidea-server --stdio` to exit on stdin EOF.
- The web token is predictable (`gd-<port>`) and the server binds 127.0.0.1 only: fine for local
  tests, not for anything reachable from elsewhere.
