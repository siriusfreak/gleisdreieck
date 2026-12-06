# Verified: run / test / UI plugin API shapes (OpenIDEA API 1.21)

Scope: what gleisdreieck needs for run configurations, test trees, gutters, tool windows,
status bar, notifications, settings, storage, Search Everywhere, MCP, skills and JDWP debug.
Every claim below was checked against source in `_ref/openidea` (WIT, Rust SDK, host crates,
frontend `src/`). Paths are relative to `_ref/openidea/` unless they start with `docs/` or `plugins/official`.

Markers:
- **CONFIRMED (code)**: read in the implementation, not only in docs.
- **DOC ONLY**: stated in `plugins/README.md`; the implementation was not traced.
- **UNCONFIRMED**: could not be verified statically. Needs a runtime check.
- **CONFLICT**: the README and the code disagree. The code is reported as authoritative.

SDK version: `sdk/rust/openidea-plugin/src/lib.rs:358` `pub const API_VERSION: &str = "1.21"`; WIT
package `openidea:plugin@1.21.0` (`wit/run.wit:1`).

---

## 0. Corrections to the existing research notes (read first)

| # | Note claim | Verified reality | Evidence |
|---|---|---|---|
| C1 | `openidea-plugin-api.md` §9 suggests `debugger = attach-child{kind:"java"}` for `bazel run` | `java` is accepted (`ATTACH_KINDS`), but the target must be a **descendant** of the run's process. `descendants()` skips the root pid. With `bazel test` the JVM is a child of the Bazel **server**, not of the client. With `bazel run` the client most likely `exec`s the binary, so the JVM is the root pid itself. Not usable for Bazel. | `crates/ide-host/src/plugins/execution.rs:589,1139-1179`; `crates/ide-core/src/process.rs:264-268`; `crates/ide-dap/src/attach.rs:141-144` (JVM only attachable when it has a JDWP agent) |
| C2 | "Plugins that call `run.start(config,args,true)` on attach-child/launch configs get the same Debug" (README:3311) | `run.start(debug=true)` fails with `invalid("this configuration has no debugger")` when `debug_adapter` is None. `run_configuration()` does **not** infer an adapter when `debugAttach` is set. So plugin-initiated debug of an **attach-child** config fails. It works only from the IDE's Debug button (frontend `debugAttachingToChild`). | `crates/ide-host/src/plugins/api.rs:2115-2117` vs `:4452-4466`; `src/features/run/index.ts:1088-1094` |
| C3 | JDWP attach via `runConfigTypes.prepareCommand` returning `javaDebug` (notes say "supported") | True only when the **user** presses Debug in the IDE. `prepareCommand` runs in the frontend `debugLaunch` path. A plugin's own `run.start(..., debug=true)` goes through `run.pluginStart`, which only honours `__pluginJavaDebug` if that param is already present. The plugin cannot set that param on dynamic configs. So **a gutter "Debug" button cannot start a JDWP-attached Bazel test through `run.start`.** | `src/features/plugins/views/runConfigForm.tsx:364-389`; `src/features/run/index.ts:238-266,1075-1099`; `src/features/debugger/actions.ts:608-640` |
| C4 | README: Run Anything `run()` "can use `host::start_run`, terminals …" | **CONFLICT.** `run_anything_run` uses a plain `call` with `interactive=false`. `run.start`, `run.stop`, `upsert-configuration` and `command-runner.execute` all call `require_window()` → `require_interactive()`, so they return `invalid("can only ask the user from a command or event")`. Workaround in §8. The same applies to MCP tool calls (`mcp_call`, non-interactive). | `crates/ide-plugin/src/runtime.rs:1538-1550,2623-2636,3548-3560`; `crates/ide-plugin/src/wit_host.rs:609-623,3196-3198,3424` |
| C5 | Notes imply the dynamic config list updates whenever the plugin's data changes | The export is called **only** when the frontend reloads run configs: project open, `projectRootsChanged`, an fs change matching a fixed `CONFIG_FILES` regex (**BUILD, MODULE.bazel, WORKSPACE are NOT in it**), certain settings changes, end of `build.running`, and the `run.reloadConfigs` action. No plugin API forces a reload. `command-runner.execute("run.reloadConfigs")` needs the high-risk `ide.commands`. | `crates/ide-host/src/ops/run.rs:32-44`; `src/features/run/index.ts:567-574,1034-1042,1274,1350-1385` |
| C6 | Run config ids (implicit: any string) | `validate_item_id`: `[a-z0-9][a-z0-9._-]*`, ≤ 64 chars. Bazel labels (`//a/b:c`) **must be encoded** (hash or escape). One invalid entry rejects the **whole** list (the last valid list is kept). Export call timeout is **2 s**, with no window. | `crates/ide-extension/src/manifest.rs:640-648`; `crates/ide-host/src/plugins/execution.rs:395-427,526-557` |
| C7 | Test parser receives "arbitrary chunks" | In practice the frontend sends **whole lines** (`line + "\n"`), stdout and stderr mixed with no stream tag, `system` lines excluded, ≤ 16 000 chars per chunk, strictly sequential. `parse` receives the **short** config id (host strips `plugin:<id>:`). Keep a partial-line buffer anyway. | `src/features/run/testing/plugin.ts:95-141`; `src/features/run/store.ts:826-874`; `crates/ide-host/src/plugins/execution.rs:429-523` |
| C8 | Run ids are uniform | `run.start` returns an **operation id** `plugin-op-N`. `run-exited`/`run-started` for plugin-started runs carry that id. User-launched runs and **all** `run-output` events use `run-N`, and `configId` is the **full** id `plugin:<plugin>:<config>`. `run.stop` accepts either form. At most 32 active operations per plugin. | `crates/ide-host/src/plugins/execution.rs:216-241,1244-1273,1352-1365,1375-1423`; `api.rs:2167-2200` |
| C9 | `upsert-configuration` creates configs the plugin can then `run.start` | `run.start` → `run_configuration()` only finds **detected/dynamic** ids (it errors `NotFound` if `detect()` lacks the id). Saved custom-type configs created by upsert can be run by the user, but **UNCONFIRMED/likely not** by `run.start`. | `crates/ide-host/src/plugins/api.rs:4429-4441` |
| C10 | gutter-actions refresh "like line markers" | gutter-actions are re-requested 300 ms after a doc change (max wait 1.2 s), when the editor is shown again, when navigation providers change (e.g. a plugin document-indexer batch), or when marker icons change. They are **not** re-requested on save or on plugin events. Line markers *are* re-asked on save. | `src/features/plugins/languageVisuals.ts:155-197`; `src/editor/coalescedRefresh.ts:9-34`; README:1915-1921 |
| C11 | `run-output` only for own runs | It is delivered to **every** plugin that holds `run.output` and subscribed, for **any** run or debug session in a trusted project. It is not limited to own configs. | `crates/ide-host/src/plugins/execution.rs:1284-1318`; README:1371-1380 |

---

## 1. Run configurations exported from code

### 1.1 WIT (three generations; the newest one exported wins)
`wit/run.wit:54-133`:
- `run-configurations.configurations(project-root) -> list<run-configuration{id,name,program,args,cwd?,test,framework?}>` (1.4)
- `launch-configurations` (1.9) adds `env: list<tuple<string,string>>` and `debugger: option<debugger>`, where
  `variant debugger { launch(string /*language id*/), attach-child(attach-child{kind, command-contains?}), other(extension) }`
- `execution-configurations` (1.18) adds `output-mode: output-mode` (`enum { pipes, pty }`).
  Precedence: execution > launch > run (`crates/ide-plugin/src/runtime.rs:1616-1650`).

### 1.2 SDK (`sdk/rust/openidea-plugin/src/execution.rs`, re-exported at crate root via `lib.rs:1974-1975`)
```rust
pub struct PluginRunConfiguration { pub id: String, pub name: String, pub program: String,
    pub args: Vec<String>, pub cwd: Option<String>, pub test: bool, pub framework: Option<String> } // :79-86
pub enum Debugger { Launch { language: String }, AttachChild { kind: String, command_contains: Option<String> } } // :209-221
pub struct PluginLaunchConfiguration { pub config: PluginRunConfiguration, pub env: Vec<(String,String)>, pub debugger: Option<Debugger> } // :223-231
pub enum OutputMode { #[default] Pipes, Pty } // :237-244
pub struct PluginExecutionConfiguration { pub launch: PluginLaunchConfiguration, pub output_mode: OutputMode } // :258-262
pub trait ExecutionConfigurations { fn execution_configurations(&mut self, project_root: &str) -> Vec<PluginExecutionConfiguration>; } // :271-273
// register: register_plugin!(T, execution_configurations, ...)   lib.rs:411
```

### 1.3 Manifest
```toml
[[contributes.runConfigurations]]          # API 1.4; needs `wasm`; 1-16 project-relative marker files
files = ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel"]   # offered when ANY exists at the project root (is_file)
[capabilities]
required = ["process:bazel"]               # or optional; entries whose program is not granted are silently dropped
```
`crates/ide-host/src/plugins/execution.rs:369-391` (decl), `:395-427` (refresh).
`crates/ide-host/src/plugins/run_detectors.rs:186-230` (`detect`: program must be pinned).

### 1.4 Constraints (CONFIRMED code: `execution.rs:526-617`, `run_detectors.rs:186-230`)
- ≤ 1000 entries, ≤ 4 MiB JSON. One invalid entry drops the whole refresh (`continue`), and the previous list stays.
- `id`: `[a-z0-9][a-z0-9._-]*`, ≤ 64, unique. Full id seen by the IDE: `plugin:<plugin-id>:<id>`.
- `name`: 1–128 UTF-16 units, no control characters.
- `program`: non-empty, ≤ 256, no whitespace. It must be a `process:<program>` capability that is granted (pinned).
- `args`: ≤ 256, each ≤ 4096 bytes, no NUL.
- `cwd`: project-relative (or absolute inside the root). It is joined to the root and must resolve inside it. Default: the project root.
- `env`: ≤ 64. A name may only be **added**: a name already in the IDE's environment (`PATH`, `JAVA_HOME` if set, …) makes the list invalid. Name ≤ 256 bytes, no `=`/NUL. Value ≤ 4096 bytes.
- `test && output_mode == Pty` is invalid.
- `debugger.launch(lang)`: lang `[A-Za-z0-9._-]{1,64}`. Debug uses that language's `[debugger]` adapter.
- `debugger.attach-child.kind` ∈ {`dotnet`,`node`,`python`,`go`,`native`,`java`}. `command-contains` is 1–256 bytes.
  (The WIT doc comment lists five kinds. The host also accepts `java`.)
- Called with **no window**, a 2 s timeout, and only in **trusted** projects. Answer from cached state (storage / plugin-dir), never by running `bazel query` inline.
- When the list is reloaded: see C5.

### 1.5 Output modes
`OutputMode::Pty` is the "terminal" mode. It is refused for tests, for debug launches, with stdin-file redirection, and on remote targets (`api.rs:2122-2146`; README:3314-3340). Precedence: user-saved override > `start-with-options.output_mode` > config default.

---

## 2. `run` host interface (start / stop / upsert / edit dialog)

WIT `wit/run.wit:4-51`. SDK `src/host.rs:2821-2844`:
```rust
host::start_run(config: &str, args: &[String], debug: bool) -> Result<String, Error>               // 1.4
host::start_run_with_options(config, &args, &RunStartOptions { debug, output_mode: Some(OutputMode::Pipes) }) // 1.18
host::stop_run(id: &str) -> Result<(), Error>                                                      // 1.21
host::upsert_run_configuration(&RunConfigDraft { id: None, type_id, name, command, args, cwd, env, params, allow_parallel }) -> Result<String, Error> // 1.21
host::open_edit_configurations(Some("plugin:gleisdreieck.bazel:t-1234")) -> Result<(), Error>        // 1.21
```
CONFIRMED behaviour (`crates/ide-plugin/src/wit_host.rs:3181-3285`; `crates/ide-host/src/plugins/api.rs:2097-2238`):
- All of these need `require_window()`: the call must come from a **command, view event or event handler** of a window. It fails from providers, configuration exports, Run Anything `run`, MCP calls and test parsers.
- `config`: the short id or `plugin:<plugin>:<id>`. Appended `args` ≤ 256 × 4096 B.
- `debug=true` needs a resolved `debug_adapter` (see C2/C3). It is refused on run targets and with Pty.
- Returns `plugin-op-N`. Completion arrives as a `run-exited` `Event::Other` with JSON `{id,config,status,killed}`. No subscription is needed for own runs (README:3389-3402). Decode it with `event.run_exited()` (`execution.rs:285-298`).
- `stop_run(id)` accepts `plugin-op-N` or `run-N`. It returns `NotFound` if no active run is owned.
- `upsert_run_configuration`: `type_id` must be one of **this plugin's** `[[contributes.runConfigTypes]]`. Otherwise `Denied`. A new id is generated as `plugin:<plugin>:<type>:<uuid8>` (`src/features/run/index.ts:1155-1166`). Limits: name ≤ MAX_TITLE, env ≤ 64, params ≤ 128 (`wit_host.rs:3236-3255`).

---

## 3. Run-config editor forms (`[[contributes.runConfigTypes]]`, API 1.20/1.21)

Manifest fields (`crates/ide-host/src/plugins/ui_points.rs:1490-1526`; README:3089-3135):
```toml
engines.openidea = "^1.21"
[[contributes.runConfigTypes]]
id = "bazel"                     # item-id rules; must not clash with a view/dialog id
label = "Bazel"
group = "Build Tools"            # optional
icon = "icons/bazel.svg"         # optional (+ iconDark)
web = "web/run-config.html"      # REQUIRED: the form page (?openidea=run-config)
layout = "embedded"              # or "full"
height = 360                     # 120-1200
command = "bazel"                # default program (needs process:bazel)
args = []                        # default args
debugAdapter = "java-debug"      # optional fallback adapter for Debug
ownsWorkingDirectory = false
ownsEnvironment = false
ownsBeforeLaunch = false         # 1.21
prepareCommand = "prepare-launch" # plugin command; runs before Run/Debug (frontend)
matchConfigPrefix = "t-"         # also applies this type (form + prepareCommand) to dynamic configs plugin:<id>:t-*
defaults = { targets = "" }      # params defaults
```
Page API (`src/features/plugins/views/frame-bridge.js:226-233`), all Promise-returning:
`openidea.runConfig.get()`, `.patch(patch)`, `.setErrors({field: msg})`, `.setHeight(px)`, `.onChange(fn)`.

`patch` / `prepareCommand` reply keys (`runConfigForm.tsx:120-218`): `name` (not in prepare replies), `command`,
`args[]` (≤ 256), `cwd`, `env{}` (≤ 64), `params{}` (merge; `null` deletes; ≤ 256 keys), `debugAdapter`, `isTest`,
`allowParallel`, `emulateTerminal`, `stopCommand`, `javaDebug{host?,port?,timeoutMs?}`, `logFiles[{id?,title,path}]` (≤ 8).

`prepareCommand` receives one JSON argument (`runConfigSnapshot`, `runConfigForm.tsx:69-96`):
`{id,name,kind,typeId,command,args,cwd,env,params,debugAdapter,isTest,allowParallel,emulateTerminal,stopCommand,detected,template,projectRoot,mode:"run"|"debug"}`.
It returns a JSON patch string, or empty for no change. It runs for user-initiated Run and Debug
(`src/features/run/store.ts:1244-1247`; `index.ts:238-252`) and for `run.start` without debug (via `startRun`).

Launch checks (`execution.rs:966-1040`): the program must be granted and pinned. Env may only add names, and
`LD_PRELOAD`/`DYLD_*` are refused. `cwd` must be inside the project. `stopCommand` is parsed without a shell and is regranted at Stop.

---

## 4. JDWP / Java debug for a run configuration (definitive)

Three mechanisms exist. For Bazel only (A) is practical:

**(A) `javaDebug` from `prepareCommand` (API 1.21). CONFIRMED (code), user-initiated Debug only.**
- `prepareCommand` returns `{"args":[...,"--java_debug"], "javaDebug":{"port":5005}}` when `mode == "debug"`.
- The frontend stores it as param `__pluginJavaDebug` (`src/workbench/contributions.ts:2242-2262`). The host must be loopback (`127.0.0.1`/`localhost`/`::1`), the port 1-65535 and `timeoutMs` 1000-60000.
- `debugPluginJava` (`src/features/run/javaDebug.ts:221-270`) starts the run, watches console lines with `jdwpListeningPort(line)`, and attaches `debug.attach` (`java-debug`) to that port.
  The trigger is the JVM banner "Listening for transport dt_socket at address: 5005", which Bazel's `--java_debug` prints. Without that line it falls back to `javaDebug.port`.
- Works for custom-type configs (`plugin:<id>:<type>`). It also works for **dynamic** configs whose id starts with `matchConfigPrefix` (`typeForConfig`, `src/features/run/types.ts:660-672`; `index.ts:240`).
- The plugin itself cannot trigger this from a gutter click with `run.start(debug=true)` (C3).
  **UNCONFIRMED workaround**: `command_runner::execute("debug.startConfig", Some(config_id))` from a command. This needs the high-risk `ide.commands`. The argument shape of `debug.startConfig` was not verified.

**(B) `debugger: attach-child{kind:"java"}`**: needs the JVM to be a descendant of the run process. Not the case for Bazel (C1).

**(C) `debugger: launch("java")`**: launches `program` under the Java language's DAP adapter in launch mode. Not applicable to `bazel`.

There is no "attach to arbitrary host:port" host call (`run.wit` has none). The `debugger` record has no port field.

---

## 5. Run output events and console links (API 1.21)

### Console links (`wit/host.wit:83-95,147-149`; SDK `types.rs:261-310`, `host.rs:2372`)
```rust
host::set_console_links(&[
    ConsoleLinkRule::new(r"//[A-Za-z0-9_\-./+]*:[A-Za-z0-9_\-./+=,@~]+", "open-label")
        .tooltip("Open BUILD target").style("underline"),
])?; // ≤ 100 rules, regex ≤ 512 B, Rust/JS common subset, first 2000 chars of a line; command must be declared
```
A click runs `plugin.<id>.<command>` with the argument
`{"text":<match>,"line":<whole line>,"argument":<rule.argument|null>}` (CONFIRMED `src/features/run/ConsoleView.tsx:79-87`).
Built-in file:line and URL links win where they overlap. The rules need no capability and are removed when the plugin stops.
`set_console_rules` (1.12) works the same way and handles colours only.

### run-output (`wit/events.wit:44-47`; SDK `types.rs:411-488`)
```toml
[capabilities]
optional = ["run.output"]   # medium risk; trusted projects only
```
```rust
host::subscribe(EventKind::RunOutput)?;
// in handle_events:
if let Event::Other { kind, data } = ev { if kind == "run-output" {
    let o: RunOutputEvent = serde_json::from_str(data)?; // {run_id:"run-N"|"debug-N", config_id:Option<full id>, stream:"stdout"|"stderr"|"system"|<DAP category>, text}
}}
```
The SDK has no `Event::run_output()` accessor, so decode `Other` yourself (CONFIRMED fixture `crates/ide-plugin/tests/fixtures/run-output/src/lib.rs:26-34`).
Chunks are cut to 16 KiB. Up to 64 chunks before start are buffered. Runs started before anyone subscribed are not followed (`execution.rs:34-115,1284-1318`).

Other 1.21 run events: `run-started` `{id,config,debug}` (`event.run_started()`); `run-exited` now also for **user-launched** runs of own configs (requires `^1.21`, `execution.rs:1375-1423`).

Run console toolbar buttons: `[[contributes.menus]] menu = "runConsole.toolbar"`, `command = "..."`, `when` can use `runConfigKind`, `runConfigId`, `runActive`, `runDebug` (`ui_points.rs:141`; `src/features/run/RunView.tsx:427-434`). DOC: absent from README (code-only).

---

## 6. Test results with `framework = "plugin"` (how chunks become a tree)

WIT `wit/run.wit:136-161`; SDK `execution.rs:146-201,275-283`; register `test_results`.
Requirements: the config has `test: true` **and** `framework: Some("plugin")`, and the project is trusted (`execution.rs:429-452`).

Pipeline (CONFIRMED):
1. The frontend `ConsoleModel.onLine` feeds every non-system stdout and stderr line to `PluginTestOutput.feed` (`store.ts:826-874`).
2. Lines are concatenated with `\n` and flushed as ≤ 16 000-char chunks in a microtask, one call at a time (`testing/plugin.ts:95-141`).
3. Host: chunk ≤ 64 KiB; the call runs under the **50 ms soft / 500 ms hard** editor budget; ≤ 4 MiB of events; any `location.path` must resolve inside the project root, otherwise the whole batch is rejected → fallback (`execution.rs:478-523`).
4. Mapping (`testing/plugin.ts:7-79`):
   - `suite-started`/`test-started` → tree node at path = parent's path + `name`. The parent must already exist, else "Invalid test parent" → this run **permanently** falls back to the built-in parsers. A duplicate name under the same parent with a different id gets ` [id]` appended. Depth ≤ 128, ≤ 100 000 nodes.
   - `passed`/`failed`/`skipped` → status. `failed` adds the message, `Expected:`/`Actual:` lines and the location. `output` → line attached to the node.
   - There is no "suite finished" event: suite status is derived from its children.
   - Any `null` return, error, or more than 1 MiB pending → fallback for the rest of the run.
5. The parse state lives in **plugin instance memory**, keyed by your choice of config id. Parallel runs of the same config interleave. The instance is reclaimed after 5 min idle (not during an active run, which keeps calling).

Rerun failed / run selection: `select_tests(config, tests: &[Vec<String>]) -> Option<Vec<String>>`.
- `tests` are display-name paths from the root suite to the test.
- Return the **full replacement argv**; command, env, cwd and target are preserved. `None` means unsupported.
- Limits: ≤ 10 000 paths, path length ≤ 128, 5 s command budget (`execution.rs:454-476`; frontend `testing/rerun.ts:253-263`).
- It enables Rerun Failed Tests and the test tree's Run/Debug entries.

Bazel implication: the tree can only come from console text. Use `--test_output=streamed` (serialises tests) or `--test_output=errors`/`all` plus the `//pkg:t  PASSED in 1.2s` summary lines. Names in `select_tests` must be reversible to `--test_filter` / targets, e.g. path `["//pkg:FooTest","com.x.FooTest","testBar"]`.

Official example: `plugins/official/test-runner/src/lib.rs:50-88` (parse with a pending buffer; `select_tests` maps paths to args).

---

## 7. Gutter: run ▶ in any file; line markers

### gutter-actions (clickable; runs a declared command)
WIT `wit/language-features.wit:79-87,113`; SDK `language_features.rs:84-90` + trait `LanguageFeatures::gutter_actions`; register `language_features`.
```toml
[[contributes.providers]]
kinds = ["gutter-actions"]                       # API 1.4
languages = ["java", "kotlin", "python", "go", "starlark", "*"]   # "*" = any language
```
Host (CONFIRMED):
- `crates/ide-host/src/ops/lsp.rs:2840-2876` requests gutter actions in the same call as injections, colours and hover-actions. Documents larger than 2 MiB get none (`ide-lsp/src/injections.rs:19`).
- Items are kept only if `line < lines` and `command` is one of **this plugin's declared commands** (`plugins/language_features.rs:312-338`).
- Budget: 50 ms soft (the result is dropped, the instance keeps running) and 500 ms hard (the instance is interrupted) (`crates/ide-plugin/src/types.rs:618-631`; `plugins/providers.rs:441-472`). All plugins run in parallel.
- When the frontend asks: see C10. After an edit the old buttons render at 50 % opacity and are inert until the new answer (`languageVisuals.ts:132`).
- A click runs the command with `arg = argument` in the editor's window context, so `run.start` is allowed (it goes through `run_command`).
- Icons: aliases `run`, `navigate`, `implemented`, `implementing`, `overridden`, `overriding`, registered icon names, or declared `[[contributes.markerIcons]]` SVG paths (README:1867-1882).
- UNCONFIRMED: whether built-in Java/Kotlin/Go run gutters show next to ours (likely both show).

Alternatives on the same export: `code_lenses` (inline "Run | Debug" text) and `hover-actions` (1.12/1.14, register `hover_actions`).

### line-markers (navigation only)
WIT `wit/providers.wit:62-69,83`. `LineMarker{line, icon: Option<String>, tooltip, target: Option<Location>}`. A click **navigates** to `target`; it cannot run a command. Register `providers`, kind `line-markers`. Same 50/500 ms budget. Re-asked on save of any file in the same project root for declared languages (README:1915-1921). Official example: `plugins/official/mybatis/src/lib.rs:1022`.

---

## 8. Run Anything (Ctrl Ctrl)

WIT `wit/exports.wit:79-99`; SDK `execution.rs:378-398`; register `run_anything`. Manifest:
```toml
[[contributes.runAnything]]   # API 1.18
prefix = "bazel"              # one lowercase word [a-z0-9._-], ≤ 32
title = "Bazel"
```
- `suggest(project, prefix, text)`: 300 ms. Only the first 100 entries are kept. A late answer is dropped.
- `run(project, prefix, line) -> bool`: `true` claims the line, `false` passes it to the shell. A trap or timeout also counts as claimed.
- **CONFLICT (C4)**: inside `run()`, `host::start_run` returns `Invalid` (non-interactive call).
  UNCONFIRMED workaround: stash the line in memory/storage, call `host::schedule("ra", 250)` (no capability, no interactivity check, keeps the invoking window: `wit_host.rs:1898-1913`), and call `start_run` when `Event::Timer("ra")` arrives in `handle_events` (interactive).
- Fixture: `crates/ide-plugin/tests/fixtures/run-anything/src/lib.rs` (it does not call `start_run`).

Arguments-field completion in Edit Configurations: `RunConfigurationCompletion::complete(project, config, field, text, caret)`. `field == "arguments"`, offsets are UTF-16, 300 ms, ≤ 200 items. Register `run_configuration_completion` (same fixture `:50-91`).

---

## 9. Tool window views

Manifest (README:137-231,2559-2815):
```toml
[[contributes.views]]
id = "targets"; title = "Bazel"; icon = "icons/bazel.svg"
location = "left"          # left | right | bottom | services
detail = true              # API 1.3: a side detail pane via the `details` export (tree/list only)
group = "bazel"            # API 1.3: tabs in one tool window (per plugin)
when = "workspaceContains:MODULE.bazel"
[[contributes.menus]]
menu = "viewItem.context"; view = "targets"; command = "build-target"
when = "viewItemKind == target"   # viewItemKind = key up to the first ':'; viewItem = the full key
activation = ["on-view:targets"]  # showing the view activates the plugin anyway
```
SDK `src/views.rs`:
- `TreeItem::new(key,label).parent(p).icon(i).detail(d).expandable(expanded)` (`:41-86`).
- `View::new(Body::Tree(items)).button(Button::new("refresh","Refresh").icon("refresh")).status("…")` (`:223-247`).
- `trait Views { fn render(&mut self, view, viewport: Option<Viewport>, ctx) -> Result<View,Error>; fn handle(&mut self, view, event: ViewEvent, ctx) -> Result<(),Error> }` (`:369-375`); register `views`.

Answers:
- **Lazy children**: the tree is one flat list, each item naming an earlier `parent`. `expandable=true, expanded=false` shows the arrow. `ViewEvent::Expand(key)` → store the key in an expanded set → `host::refresh_view(view)` → `render` emits the children with `expanded=true`. ≤ 20 000 items per view (`crates/ide-plugin/src/runtime.rs:2789-2790,3010-3013`).
- **Toolbar**: `View.toolbar: Vec<Button>` → `ViewEvent::Button(id)`. In Services it acts on the selected node.
- **Context menus**: `viewItem.context` menus. The command gets the item key as its argument. A shortcut with the view focused also passes the selected key.
- **Detail tabs**: `detail = true` (or `location="services"`) plus `impl details::Details { fn detail(&mut self, view, key, ctx) -> Result<Vec<Tab>,Error> }`, ≤ 8 tabs. `Pane::Message | Pane::Text(≤1 MiB) | ProcessLog{program,args,toggles}`, where the IDE runs the program itself and needs `process:<program>` (`src/details.rs:11-72`; WIT `wit/details.wit`). Register `details`.
- **Badges**: `host::set_view_badge(view, Some("3"))`, ≤ 4 chars, `>99` shows `99+`, `None`/`""`/`"0"` clears it (`host.rs:2447-2453`). Needs an invoking window. 1.21.
- **Refresh**: `host::refresh_view(view)` (no window needed; `host.rs:2020`). `host::reveal_view(view)` brings it to the front (window needed).
- `ViewEvent::Activate(key)` fires on double-click/Enter, `Select(key)` on selection (`views.rs:267-290`).
- Fixtures: `crates/ide-plugin/tests/fixtures/detail-views`, `view-badge`, `grouped-views`. Official: `plugins/official/todo-finder` (refresh_view), `csv-editor`/`regex-tester` (views).

---

## 10. Status bar items with menus

Static (`[[contributes.statusBar]]`, `ui_points.rs:455-500`): `id`, `text` (≤ 128 B), `icon`/`iconDark` (1.21), `tooltip` (≤ 1 KiB), `command`, `align = "left"|"right"` (default right), `priority` 0–1000.
Dynamic (WIT `wit/host.wit:14-40,121-135`; SDK `types.rs:149-185`, `host.rs:2353,2672-2679`):
```rust
host::set_status_item_menu("bazel", &StatusItem { text: "Bazel: synced".into(), tooltip: Some("…".into()), command: None }, &[
    StatusMenuEntry::Header("Bazel".into()),
    StatusMenuEntry::action("Sync project", "sync"),
    StatusMenuEntry::action("Build //app:main", "build-target").with_argument("//app:main"),
    StatusMenuEntry::Separator,
])?; // ≤ 64 entries; undeclared command → error, nothing changes
```
At most 8 items per plugin (SDK doc `host.rs:2352`). A per-window override is `set_window_status_item(_menu)` (needs a window).
Official example: `plugins/official/git-toolbox/src/lib.rs:81`.

---

## 11. Notifications with actions

WIT `wit/host.wit:98-119`; SDK `host.rs:2348,2643-2654`, `types.rs:867-881`, `Project::notify` (`host.rs:1776`).
```rust
host::notify_with_actions(NotificationLevel::Warning, "Bazel sync failed", &msg, &[
    NotificationAction::new("Show log", "show-sync-log"),
    NotificationAction::new("Retry", "sync").argument("full"),
])?; // ≤ 3 actions; label ≤ 256 B; argument ≤ 64 KiB; undeclared command rejects the whole call
project.notify(NotificationLevel::Info, "title", "body", &[])?; // from background work: one project's window (1.5)
```
No capability is needed. Without an invoking window the notification goes to every window.

---

## 12. Settings

Manifest: `[contributes.settings] schema = "settings.schema.json"`, or `[[contributes.settings.pages]]` with `id`, `title`, `schema` and `actions` (1.3). Types: `boolean`, `string` (`enum`, `multiline`), `number`, `integer`, `array` (of strings, or objects = table). 1.21 adds `presentation`, `enumOptions` and `when` (README:3584-3748).
Reading (WIT `wit/views.wit:221-236`; SDK `host.rs:2061-2097`):
```rust
host::setting("bazelBinary")            // Option<String> JSON ("\"bazelisk\"", "true", "3", arrays)
host::setting_string("bazelBinary")     // Option<String>
host::setting_bool("syncOnOpen")        // Option<bool>
host::setting_number("maxTargets")      // Option<f64>
host::open_settings(Some("general"))    // 1.19, needs a window
```
Values are the project value over the global value over the schema default. Change event: `EventKind::SettingsChanged` → `Event::Other{kind:"settings-changed", data: JSON array of keys}`. Official examples: `plugins/official/csv-editor/src/lib.rs:133,200`, `license-header/src/lib.rs:173`.

---

## 13. Storage
WIT `wit/host.wit:219-227`; SDK `host::storage::{get,set,delete,keys}` (`host.rs:2594-2614`). Needs the `storage` capability (low risk). 64 MiB total (keys + values UTF-8). Survives restarts and idle reclaim.
Larger caches go in `host::fs::plugin_dir()` (1.3), which needs no grant (README:415-433).

---

## 14. Search Everywhere contribution
```toml
[[contributes.searchCategories]]   # API 1.13
id = "targets"
title = "Bazel Targets"
```
SDK `src/search.rs`: `impl search::SearchProvider { fn search(&mut self, category, query, limit, ctx) -> Result<SearchPage,Error> }`, where `SearchItem{id,title,description,target: SearchTarget::Location(Location)|Command{id,arg}}`. Register `search`.
- 2 s budget, non-interactive, superseded queries cancelled. `limit` is 50, then up to 200 on "Show more".
- Results do **not** appear in the "All" tab (README:4276-4324).
- Fixture: `crates/ide-plugin/tests/fixtures/search/src/lib.rs`.

---

## 15. MCP tools and skills

MCP (README:1506-1564; WIT `wit/mcp.wit:10-16`; SDK `lib.rs:2131-2133`):
```toml
[[contributes.mcpTools]]
name = "bazel_query"            # [a-z0-9_]{1,40}; registered as gleisdreieck_bazel__bazel_query (≤ 64 B total)
description = "Run a bazel query in this project"
inputSchema = "mcp/bazel_query.schema.json"   # self-contained JSON Schema (object), ≤ 256 KiB
readOnly = true                 # false → hidden in Restricted Mode
destructive = false             # true → confirmation prompt per call
```
`impl McpProvider { fn call(&mut self, tool, arguments_json, ctx) -> Result<String,Error> }`, register `mcp`.
- 5 s command budget, result ≤ 4 MiB. Calls are **non-interactive** (`runtime.rs:3548-3560`), so `run.start` and prompts fail (C4).
- `run_process` etc. are bound by the same budget. Use `tasks.begin` + `report` for the 60 s background budget (UNCONFIRMED inside MCP calls).
- Fixture: `crates/ide-plugin/tests/fixtures/data-tools/plugin.toml:35-54`.

Skills (API 1.15, `crates/ide-host/src/plugins/skills.rs:1-11,89-160`; `crates/ide-agent/src/skills.rs:403-412,551-568`):
```toml
[[contributes.skills]]
path = "skills/bazel/SKILL.md"   # folder name [a-z0-9-]{1,64}; ≤ 256 files, ≤ 2 MiB, depth ≤ 16
```
`SKILL.md` front matter must contain `name: bazel` (equal to the folder name) and a non-empty `description`. There is no code; skills are staged into coding-agent sessions. An invalid entry is skipped with a warning.

---

## 16. Copy-ready skeleton (derived from `plugins/official/test-runner` + fixtures)

`Cargo.toml` (as `plugins/official/test-runner/Cargo.toml`, SDK from git):
```toml
[package]
name = "gleisdreieck"
version = "0.1.0"
edition = "2024"
publish = false
[workspace]
[lib]
crate-type = ["cdylib", "rlib"]
[dependencies]
openidea-plugin = { git = "<openidea repo url>", tag = "v0.1.58-nightly.20261205" }  # path = "../_ref/openidea/sdk/rust/openidea-plugin" locally
serde = { version = "1", features = ["derive"] }
serde_json = "1"
[profile.release]
opt-level = "s"
lto = true
strip = true
codegen-units = 1
panic = "abort"
```

`plugin.toml`:
```toml
id = "gleisdreieck.bazel"
name = "Bazel (gleisdreieck)"
version = "0.1.0"
engines.openidea = "^1.21"
wasm = "dist/plugin.wasm"
activation = ["on-file:**/BUILD", "on-file:**/BUILD.bazel", "on-file:**/MODULE.bazel", "on-view:targets"]

[capabilities]
required = ["project.read", "storage", "events"]
optional = ["process:bazel", "run.output"]

[[contributes.commands]]
id = "run-target"
title = "Bazel: Run Target"
[[contributes.commands]]
id = "test-target"
title = "Bazel: Test Target"
[[contributes.commands]]
id = "open-label"
title = "Bazel: Open Label"
[[contributes.commands]]
id = "sync"
title = "Bazel: Sync"
[[contributes.commands]]
id = "prepare-launch"
title = "Bazel: Prepare Launch"

[[contributes.runConfigurations]]
files = ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel"]

[[contributes.runConfigTypes]]
id = "bazel"
label = "Bazel"
web = "web/run-config.html"
command = "bazel"
prepareCommand = "prepare-launch"
matchConfigPrefix = "t-"

[[contributes.providers]]
kinds = ["gutter-actions"]
languages = ["*"]

[[contributes.runAnything]]
prefix = "bazel"

[[contributes.views]]
id = "targets"
title = "Bazel"
location = "left"
detail = true

[[contributes.menus]]
menu = "viewItem.context"
view = "targets"
command = "test-target"
when = "viewItemKind == t"

[[contributes.statusBar]]
id = "bazel"
text = "Bazel"
command = "sync"

[contributes.settings]
schema = "settings.schema.json"
```

`src/lib.rs`:
```rust
use openidea_plugin::language_features::{Document, GutterAction, LanguageFeatures};
use openidea_plugin::views::{Body, Button, TreeItem, View, ViewEvent, Viewport, Views};
use openidea_plugin::details::{Details, Pane, Tab};
use openidea_plugin::*;

#[derive(Default)]
pub struct Bazel { test_buf: String, expanded: std::collections::BTreeSet<String>, pending_ra: Option<String> }

/// Config ids must match [a-z0-9][a-z0-9._-]{0,63}: encode labels (C6).
fn cfg_id(kind: &str, label: &str) -> String {
    let h = label.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("t-{kind}-{h:016x}")
}

impl Plugin for Bazel {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        host::set_console_links(&[ConsoleLinkRule::new(r"//[\w\-./+]*:[\w\-./+=,@~]+", "open-label").style("underline")])?;
        let _ = host::subscribe(EventKind::RunExited);
        Ok(())
    }
    fn run_command(&mut self, id: &str, _ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        match id {
            "test-target" => host::start_run(&cfg_id("test", arg.unwrap_or_default()), &[], false).map(Some),
            "prepare-launch" => {
                let snap: serde_json::Value = serde_json::from_str(arg.unwrap_or("{}")).map_err(|e| e.to_string())?;
                if snap["mode"] == "debug" {
                    let mut args: Vec<String> = serde_json::from_value(snap["args"].clone()).unwrap_or_default();
                    args.push("--java_debug".into());
                    return Ok(Some(serde_json::json!({ "args": args, "javaDebug": { "port": 5005 } }).to_string()));
                }
                Ok(None)
            }
            "open-label" => { /* arg = {"text","line","argument"} → host::open_location(...) */ Ok(None) }
            _ => Err(Error::NotFound(id.into())),
        }
    }
    fn handle_events(&mut self, events: &[Event], _ctx: &Invocation) {
        for e in events {
            if let Event::Timer(t) = e && t == "ra" && let Some(line) = self.pending_ra.take() {
                let _ = host::start_run(&cfg_id("run", line.trim_start_matches("bazel run ").trim()), &[], false); // C4 workaround (UNCONFIRMED)
            }
            if let Some(x) = e.run_exited() { let _ = x; /* {id, config, status, killed} */ }
        }
    }
}

impl ExecutionConfigurations for Bazel {
    fn execution_configurations(&mut self, _root: &str) -> Vec<PluginExecutionConfiguration> {
        // From cached targets only (2 s budget, no window). One bad entry drops the whole list.
        let label = "//pkg:foo_test";
        vec![PluginExecutionConfiguration {
            launch: PluginLaunchConfiguration {
                config: PluginRunConfiguration {
                    id: cfg_id("test", label), name: format!("test {label}"), program: "bazel".into(),
                    args: vec!["test".into(), label.into(), "--test_output=streamed".into()],
                    cwd: None, test: true, framework: Some("plugin".into()),
                },
                env: vec![], debugger: None,
            },
            output_mode: OutputMode::Pipes, // Pty is refused for tests
        }]
    }
}

impl TestResults for Bazel {
    fn parse(&mut self, _config: &str, chunk: &str) -> Vec<PluginTestEvent> {
        self.test_buf.push_str(chunk);
        let mut out = vec![];
        while let Some(end) = self.test_buf.find('\n') {
            let line: String = self.test_buf.drain(..=end).collect();
            let _ = line; // map Bazel/JUnit lines → SuiteStarted/TestStarted/Passed/Failed (parents first!)
        }
        out.shrink_to_fit(); out
    }
    fn select_tests(&mut self, _config: &str, tests: &[Vec<String>]) -> Option<Vec<String>> {
        // tests: display-name paths; return the FULL argv
        let label = tests.first()?.first()?.clone();
        Some(vec!["test".into(), label, "--test_output=streamed".into()])
    }
}

impl LanguageFeatures for Bazel {
    fn gutter_actions(&mut self, doc: &Document) -> Vec<GutterAction> {
        // ≤ 50 ms: answer from cached file→targets index; never spawn processes here.
        let _ = doc; vec![GutterAction { line: 0, icon: Some("run".into()), tooltip: "Test //pkg:foo_test".into(),
            command: "test-target".into(), argument: Some("//pkg:foo_test".into()) }]
    }
}

impl RunAnything for Bazel {
    fn suggest(&mut self, _p: &str, prefix: &str, _text: &str) -> Vec<RunAnythingItem> {
        vec![RunAnythingItem { label: format!("{prefix} run //app:main"), ..Default::default() }]
    }
    fn run(&mut self, _p: &str, _prefix: &str, line: &str) -> bool {
        self.pending_ra = Some(line.into());
        host::schedule("ra", 250).is_ok() // start_run is Invalid here (C4)
    }
}

impl Views for Bazel {
    fn render(&mut self, _view: &str, _vp: Option<Viewport>, _ctx: &Invocation) -> Result<View, Error> {
        let mut items = vec![TreeItem::new("p://pkg", "//pkg").icon("folder").expandable(self.expanded.contains("p://pkg"))];
        if self.expanded.contains("p://pkg") { items.push(TreeItem::new("t://pkg:foo_test", "foo_test").parent("p://pkg").detail("java_test")); }
        Ok(View::new(Body::Tree(items)).button(Button::new("sync", "Sync").icon("refresh")).status("12 targets"))
    }
    fn handle(&mut self, view: &str, ev: ViewEvent, _ctx: &Invocation) -> Result<(), Error> {
        match ev {
            ViewEvent::Expand(k) => { self.expanded.insert(k); host::refresh_view(view); }
            ViewEvent::Collapse(k) => { self.expanded.remove(&k); }
            ViewEvent::Button(b) if b == "sync" => { /* start sync */ }
            _ => {}
        }
        Ok(())
    }
}
impl Details for Bazel {
    fn detail(&mut self, _view: &str, key: &str, _ctx: &Invocation) -> Result<Vec<Tab>, Error> {
        Ok(vec![Tab::new("info", "Info", Pane::Text(format!("{key}")))])
    }
}

register_plugin!(Bazel, execution_configurations, test_results, language_features, run_anything, views, details);
```
Note: an item key prefix `t:` gives `viewItemKind == t` for menus. Native tests use `openidea_plugin::mock::MockHost` (`plugins/official/test-runner/src/lib.rs:90-110`: `MockHost::install().with_capabilities(..)`, `mock.set_run_configurations(..)`, `mock.configuration_runs()`).

`web/run-config.html` (minimal form):
```html
<!doctype html><meta charset="utf-8">
<label>Targets <input id="t" style="width:100%"></label>
<script>
  const rc = openidea.runConfig;
  rc.get().then(c => { document.getElementById("t").value = (c.params && c.params.targets) || ""; });
  document.getElementById("t").addEventListener("input", e =>
    rc.patch({ params: { targets: e.target.value }, args: ["test", ...e.target.value.split(/\s+/).filter(Boolean)] }));
</script>
```

---

## 17. Still UNCONFIRMED (needs a running IDE)
1. The `run.start` call path for configs saved through `upsert-configuration` (C9): likely `NotFound`.
2. The Run Anything / MCP `schedule` → `Timer` → `start_run` workaround (C4).
3. Whether `bazel run` exec's into the JVM (C1), which decides if attach-child could ever see it. Recommendation: do not rely on it.
4. Coexistence of plugin gutter-actions with built-in Java/Kotlin/Go/Python run gutters.
5. `command_runner::execute("debug.startConfig", …)` argument shape, for plugin-initiated JDWP debug (needs `ide.commands`).
6. Whether any other frontend trigger re-lists dynamic configs, beyond those found in `src/features/run/index.ts` (C5).
