# OpenIDEA plugin patterns (research notes for the Bazel port)

Source studied: `/Users/sirius/repos/gleisdreieck/_ref/openidea` at commit `6b0490cc` (2026-12-06), workspace
version `0.1.57` (`Cargo.toml:8`). Paths below are relative to that checkout unless absolute.
Paths cited as `README.md:N` mean `plugins/README.md` line N (the canonical 4,524-line plugin guide).

The single most useful document is `plugins/README.md`. The SDK's own `sdk/rust/openidea-plugin/README.md`
is short (115 lines) and only covers additions. `plugins/indexing.md` covers background document indexers.

---------------------------------------------------------------------------------------------------

## 0. TL;DR for the Bazel plugin

* A plugin is a directory with `plugin.toml` + (optional) a Rust `cdylib` crate compiled to
  `wasm32-wasip2` (a component directly, no cargo-component / wasm-tools), copied to `dist/plugin.wasm`.
* Depend on the SDK crate `openidea-plugin` (`sdk/rust/openidea-plugin`, edition 2024, deps: `serde`,
  `serde_json`, and `wit-bindgen 0.63` only on wasm32). Pin it **by path** to our `_ref` checkout, or by
  git `rev` — **not** by the latest tag if we want API 1.21 (see §2.3).
* Implement `Plugin` (+ optional traits), finish with `register_plugin!(MyPlugin, providers, views, ...)`.
* Unit-test with `cargo test` on the host target: the same `host::*` calls hit `mock::MockHost`.
* Every host call is synchronous and blocks the plugin's single instance. Commands get 5 s; with an open
  `Task` 60 s, renewed on every `task.report()`. Editor providers get 50 ms soft / 500 ms hard. The
  run-configurations export gets **2 s** (`crates/ide-host/src/plugins/execution.rs:415-418`).
* Processes: only programs declared as `process:<program>` capabilities; they run in the project root
  (or the plugin data dir); no shell. `bazel`/`bazelisk` would be `process:bazel` / `process:bazelisk`.
* There is **no API to push a project model** (content roots, libraries, classpath) into the IDE. Language
  intelligence comes from language servers declared in `languages/*.toml` (and plugin providers).
  `build.read` is read-only and Maven/Gradle only.
* There is **no built-in Starlark/Bazel language** in `languages/` (99 files, none match). A plugin language
  can reuse the bundled Python tree-sitter grammar + CodeMirror mode (`tree-sitter = "python"`,
  `ui-mode = "Python"`) — see §6.

---------------------------------------------------------------------------------------------------

## 1. Toolchain and repository-level build

### 1.1 Rust toolchain pin
* No `rust-toolchain.toml` in the repo (checked: none exists).
* `mise.toml` pins `rust = { version = "1.100.0", profile = "minimal", components = ["rustfmt", "clippy"] }`
  (also `node = "22.23.5"`, `npm:pnpm = "11.28.12"`).
* Root `Cargo.toml`: `rust-version = "1.96"`, `members = ["crates/*", "src-tauri"]`,
  `exclude = ["sdk", "plugins", "vendor"]` → plugins and the SDK are **not** in the IDE workspace; each
  plugin crate carries its own empty `[workspace]` table.
* CI (`.github/workflows/ci.yml:312-360`, job "Plugins (SDK, official, fixtures)") uses
  `dtolnay/rust-toolchain@… # stable` with `targets: wasm32-wasip2, components: clippy, rustfmt`, then for
  every `sdk/rust/openidea-plugin plugins/official/*/ crates/ide-plugin/tests/fixtures/*/` with a Cargo.toml:
  ```sh
  cargo fmt --check --manifest-path "$dir/Cargo.toml"
  cargo clippy --locked --all-targets --manifest-path "$dir/Cargo.toml" -- -D warnings
  cargo clippy --locked --target wasm32-wasip2 --manifest-path "$dir/Cargo.toml" -- -D warnings
  cargo test --locked --manifest-path "$dir/Cargo.toml"
  ```
  Good template for our own CI. `Cargo.lock` is checked in for every plugin (`--locked`).
* `rustfmt.toml` exists at repo root (official plugins use a wide line width ~120).

### 1.2 `plugins/build.sh` (workspace-level build script)
`plugins/build.sh` (156 lines). Behaviour:
* Ensures `rustup target add wasm32-wasip2`.
* `plugins/build.sh` → builds every `plugins/official/*/plugin.toml` and
  `crates/ide-plugin/tests/fixtures/*/plugin.toml` directory that has `Cargo.toml` (and/or `web-src/package.json`).
* `plugins/build.sh official/solidity` → one plugin (path under `plugins/`, repo-relative, or any path).
* Build step per plugin:
  ```sh
  name=$(sed -n 's/^name *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
  CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$dir/target}" \
    cargo build --manifest-path "$dir/Cargo.toml" --release --target wasm32-wasip2
  cp "$target/wasm32-wasip2/release/${name//-/_}.wasm" "$dir/dist/plugin.wasm"
  fingerprint "$dir" > "$dir/dist/plugin.wasm.sources"   # sha256 over plugin files + SDK + wit/
  ```
* `--check` mode (CI): builds with `--locked`, and fails `STALE` if `dist/plugin.wasm.sources` does not
  match the current fingerprint (builds are not byte-reproducible, so fingerprints are compared, not bytes).
  The fingerprint covers git-visible files of the plugin (minus `dist/ target/ web/ web-src/`), plus
  `sdk/rust/openidea-plugin/{Cargo.toml,src,wit}` and `wit/`.
* Web pages: if `web-src/package.json` exists, `pnpm install --frozen-lockfile --ignore-workspace && pnpm run
  build` into `web/` (not checked in); checks every `web = "…"` entry exists and uses only relative URLs
  (Vite `base: "./"`).
* `CARGO_TARGET_DIR` (if set) is shared across plugins.

In the openidea repo `dist/plugin.wasm` is **checked in** (official plugins are small: solidity's is
189,132 bytes). For our repo we can decide independently; `openidea-plugin link` needs the wasm to exist.

---------------------------------------------------------------------------------------------------

## 2. Project layout

### 2.1 Canonical layout (Rust code plugin)
```
my-plugin/
├─ plugin.toml            # manifest (required)
├─ Cargo.toml             # crate-type = ["cdylib", "rlib"]; own [workspace]
├─ Cargo.lock             # checked in (CI uses --locked)
├─ .gitignore             # "/target"
├─ src/lib.rs             # impl Plugin + register_plugin!
├─ dist/plugin.wasm       # build output, referenced by `wasm = "dist/plugin.wasm"`
├─ dist/plugin.wasm.sources  # (openidea repo convention, from plugins/build.sh)
├─ languages/<id>.toml    # optional: [[contributes.languages]] path
├─ settings.schema.json   # optional: [contributes.settings] schema
├─ icons/*.svg            # optional: icon, fileIcons, markerIcons, view icons
├─ templates/*            # optional: fileTemplates
├─ locales/<tag>.json     # optional: translations (English source text → translation)
├─ skills/<n>/SKILL.md    # optional: agent skills (API 1.15)
└─ web-src/ → web/        # optional: web views (Vite project built into web/)
```
Examples: `plugins/official/solidity/` (language + syntax + runDetectors), `plugins/official/graphviz/`
(language + web custom editor + fileIcons + fileTemplates), `plugins/official/regex-tester/` (html view +
settings, `src/page.html` included with `include_str!`).

### 2.2 Cargo.toml (exact, from `openidea-plugin new` template `crates/ide-host/src/bin/openidea-plugin/templates.rs:115-135`, identical in official plugins)
```toml
[package]
name = "openidea-plugin-openidea-solidity"   # template: "openidea-plugin-" + id with '.' → '-'
version = "0.1.0"
edition = "2024"
publish = false

# A plugin builds on its own (target wasm32-wasip2), outside any IDE workspace.
[workspace]

[lib]
crate-type = ["cdylib", "rlib"]   # cdylib → the component; rlib → cargo test / integration tests

[dependencies]
openidea-plugin = { path = "../../../sdk/rust/openidea-plugin" }   # official plugins (path)
# new plugins outside the tree: { git = "https://github.com/l0ng-ai/openidea", tag = "vX.Y.Z" }

[profile.release]
opt-level = "s"
lto = true
strip = true
codegen-units = 1
panic = "abort"
```
Third-party crates are fine (regex-tester depends on `regex`; many use `serde_json`). Keep size and the
256 MiB memory cap in mind. The built file is `target/wasm32-wasip2/release/<crate_name_with_underscores>.wasm`
(`[lib] name` wins if set — `main.rs:300-310`, `crate_name()`).

### 2.3 SDK version pinning (path vs git tag) — important
* `openidea-plugin new` (`main.rs:240-260`, `sdk_dependency`) writes:
  * `{ path = "<relative path>" }` when `--sdk PATH` is given or the new plugin is inside the source tree
    the tool was built from;
  * otherwise `{ git = "https://github.com/l0ng-ai/openidea", tag = "v<CARGO_PKG_VERSION>" }`.
* The SDK crate is `version = "0.1.0"`, `publish = false` (not on crates.io).
* **API versions:** `wit/` and the SDK are `openidea:plugin@1.21.0` (`ENGINE_VERSION = "1.21.0"` in
  `crates/ide-extension/src/manifest.rs:37`, `API_VERSION = "1.21"` in `sdk/.../src/lib.rs:359`), but the
  latest *released* snapshot is **1.20.0** (`sdk/rust/openidea-plugin/tests/api/released/*.wit` say
  `package openidea:plugin@1.20.0`). README calls 1.21 "in development on `main`" (`README.md:446-450`).
* A component's API version = the highest `openidea:plugin/*@x.y` it imports/exports. Install and
  `openidea-plugin check` **refuse a newer minor than the IDE implements** (`README.md:4171-4176`, rule 4).
  So: building against main's SDK (1.21) produces a plugin that only loads in an IDE built from main (or a
  release ≥ the one shipping 1.21). Building against the latest release tag (very likely `v0.1.57`, since 1.19 shipped with 0.1.56 per `README.md:505` and the released snapshot is 1.20 — verify the tag's `wit/` version) gives 1.20 and loses 1.21 APIs
  (`host::schedule` timers, `set_view_badge`, `start_run` → `run-started`, `stop_run`,
  `upsert_run_configuration`, `Project::sdks`, `set_console_links`, `run.output`, `project_view`, ...).
* Recommendation for gleisdreieck: `openidea-plugin = { path = "../_ref/openidea/sdk/rust/openidea-plugin" }`
  (relative to our plugin crate) while developing against our own IDE build from `_ref`; switch to
  `{ git = "https://github.com/l0ng-ai/openidea", rev = "<sha>" }` or a tag once 1.21 is released. Set
  `engines.openidea = "^1.21"` if we use any 1.21 API (and generally the lowest API we actually need).
* `wit/` and `sdk/rust/openidea-plugin/wit/` are identical (verified with `diff -rq`; enforced by
  `crates/ide-plugin/tests/api_compat.rs`).

### 2.4 plugin.toml — full field reference (from `README.md:82-135`, contribution table `README.md:137-160`)
```toml
id = "acme.word-tools"            # [a-z0-9][a-z0-9_-]*, dotted namespaces allowed
name = "Word Tools"
version = "1.2.0"                 # semver
description = "…"
authors = ["You <you@example.com>"]
homepage = "https://example.com"  # optional
license = "MIT"                   # optional
change-notes = "1.2.0 — …"
categories = ["tools"]            # ≤3 of: languages, themes, icon-themes, linters, vcs, ai, frameworks, tools, other
icon = "icon.svg"                 # optional, ≤16 KiB sanitised SVG (needs engines ^1.2)
icon-dark = "icon_dark.svg"
engines.openidea = "^1.0"         # API requirement
wasm = "dist/plugin.wasm"         # omit for data-only plugins
activation = ["on-language:markdown"]

[capabilities]
required = ["project.read", "editor.write"]
optional = ["net:api.example.com"]

[capabilities.reasons]            # API 1.19: one sentence per capability, 1–500 chars
"net:api.example.com" = "Tests a model profile against the provider's API."

[[contributes.commands]]
id = "count"                      # [a-z0-9][a-z0-9._-]*
title = "Word Tools: Count Words"
category = "Word Tools"
when = "editorFocus"              # optional
icon = "icons/run.svg"            # optional (used by toolbar menus)

[[depends]]                       # API 1.5
id = "acme.base"
version = "^1.0"
optional = false
```
Contribution points (`[[contributes.<point>]]`), abbreviated from `README.md:139-174`:
`commands`, `themes`, `iconThemes`, `languages {path}`, `runDetectors`, `runConfigurations {files}`,
`javaAgents`, `devices`, `skills`, `mcpTools`, `snippets`, `providers {kinds, languages}`, `secrets`,
`menus {menu, command, view?, when?, submenu?}`, `keymaps {command, key, mac?}`,
`statusBar {id, text?, icon?, tooltip?, command?, align?, priority?}`, `settings {schema | pages}`,
`views {id, title, icon?, location, web?, group?, when?, secondary?, detail?, header?}`,
`projectViewPanes`, `customEditors`, `editorPanels`, `overlays`, `runAnything {prefix, title?}`, `dialogs`,
`runConfigTypes`, `cloneSources`, `fileIcons`, `fileTemplates`, `commitChecks`, `serverCommands`,
`documentIndexers {extensions}`, `markerIcons`, `searchCategories`.
Menus: `editor.context`, `projectView.context`, `editorTab.context`, `viewItem.context` (needs `view`),
`tools`, `commit.message`; 1.4: `editor.title`, `mainToolbar`, `problems.context`, `searchResults.context`;
1.18: `services.context`, `services.toolbar`; 1.19: `openIn`; 1.21: `git.branches.popup`,
`git.branch.context`, `customEditor.toolbar`, `database.*.context`.
`when` keys include `workspaceContains:<exact relative path>` (e.g. `workspaceContains:MODULE.bazel`),
`plugin.<id>.<key>` set via `host::set_context`, `viewItem`/`viewItemKind` (in `viewItem.context`), and in 1.21
`resourcePath`, `resourceFilename`, `resourceExtname`, `resourceDir`, `resourceIsDir`, `resourceSelectionCount`
for `projectView.context`/`editorTab.context`/`openIn`.
A manifest is validated as a whole; one bad contribution rejects the package. Unknown contribution types are
skipped with a warning (newer API).

### 2.5 Activation (`README.md:330-349`)
| Event | Fires when |
|---|---|
| `on-command:<id>` (or `on-command:*`) | command runs (implied for every command) |
| `on-language:<id>` | a file of that language opens (`*` any) |
| `on-file:<glob>` | a project file matching the glob opens |
| `on-view:<id>` | one of the plugin's views shown |
| `on-schedule:<secs>` | every ≥60 s → `Event::Scheduled` |
| `on-event:<kind>` | workbench event (`file-saved`, `files-changed`, `vcs-changed`, `run-exited`, …) |
| `on-startup-finished` | shortly after workbench ready (use sparingly) |

Instances are created lazily, **reclaimed after 5 min idle** (`deactivate` runs; children processes are
killed; timers, subscriptions, status items, decorations, run targets survive). "Keep nothing in memory you
can't rebuild in `activate`" — persist in `host::storage` or `host::fs::plugin_dir()`.

### 2.6 Capabilities (`README.md:351-442`)
Key ones for us: `project.read` (low), `project.write` (high; atomic writes inside projects, never `.git`),
`editor.read`, `editor.write`, `events`, `storage` (64 MiB/plugin), `process:<program>` (high),
`fs.read:<path>`/`fs.write:<path>` (outside projects, e.g. `~/.cache/bazel` for output base), `vcs.read`,
`net:<host>`, `secrets`, `lsp:<server>` (high, API 1.9: talk to a running language server),
`code.semantics` (1.21: read LSP definition/references), `run.output` (1.21: receive run console output),
`clipboard`, `ide.commands`. Missing capability → `Error::Denied("<capability>")`; the plugin keeps running.
`process:` programs are resolved to an absolute path on grant and **content-hash pinned**; a replaced binary
(e.g. bazelisk auto-update of itself — bazelisk downloads bazel elsewhere, so probably fine; but a brew
upgrade of `bazelisk` would change the pin) needs re-approval. Language-server `command`s and runDetector
`command`s derive `process:` capabilities automatically (optional).
`host::fs::plugin_dir()` (API 1.3): private dir, no grant needed — good for caches larger than `storage`.

---------------------------------------------------------------------------------------------------

## 3. The `openidea-plugin` CLI

Source: `crates/ide-host/src/bin/openidea-plugin/main.rs` (1198 lines) and `templates.rs` (282 lines).
Not a separate `[[bin]]` entry (auto-discovered from `src/bin/openidea-plugin/main.rs`).
Install: `cargo install --path crates/ide-host --bin openidea-plugin` (in a checkout) or
`cargo install --locked --git https://github.com/l0ng-ai/openidea ide-host --bin openidea-plugin`
(`README.md:44-49`). In-tree also: `cargo run -p ide-host --bin openidea-plugin -- check <dir>`.

```
openidea-plugin new <dir> [--template command|theme|icon-theme|language] [--id ID] [--name NAME] [--sdk PATH]
openidea-plugin build [dir] [--debug]   # cargo → dist/plugin.wasm (manifest's `wasm` path), then `check`
openidea-plugin check [dir|package]     # validate as Install-from-Disk would; also .oiplugin
openidea-plugin link [dir] | unlink [dir] | links
openidea-plugin keygen <key-file>
openidea-plugin endorse <new-public-key> --key OLD --publisher ID
openidea-plugin pack [dir] [--key F --publisher ID] [--out FILE]   # <id>-<version>.oiplugin
openidea-plugin index <dir> [--publisher ID --name NAME --key F [--previous-key F]] [--out FILE] [--download-base URL]
openidea-plugin merge <index> <other-index> --keep ID [--out FILE]
openidea-plugin --version   # prints tool version and plugin API
```
* `new` (`main.rs:153-211`): slugifies the dir name for the id, title-cases the name, refuses a non-empty
  dir, writes template files, then `Manifest::load` to make sure the result is valid. `command` template
  files: `plugin.toml`, `Cargo.toml`, `src/lib.rs` (two commands + two mock-host tests), `.gitignore`
  (`/target`), `README.md`. Language template: `plugin.toml` + `languages/<slug>.toml`.
* `build` (`main.rs:271-318`): loads the manifest; no Cargo.toml + `wasm` set → error "build the component
  with your toolchain, then run check"; requires `wasm = …`; `ensure_wasm_target()` via rustup; runs
  `$CARGO build --manifest-path … --target wasm32-wasip2 [--release]` with `CARGO_TARGET_DIR` (default
  `<dir>/target`); copies `<target>/wasm32-wasip2/<profile>/<crate_name>.wasm` to the manifest's `wasm`
  path; then `check`. Error hint if `.wasm` missing: "is `crate-type = ["cdylib"]` set?".
* `check` (`main.rs:335-395`): builds a scratch `PluginHost`, `preview_install(dir)`, compiles the
  component with `PluginEngine`, `check_component` (imports only plugin API + WASI, every import exists
  with identical signature, exports the plugin world; reports "plugin API x.y"), prints categories,
  activation, contributions, every capability with risk and description, warnings, then `ok`.
* `link` (`main.rs:450-488`): appends the canonical folder to `links.json` in `$OPENIDEA_PLUGINS_DIR`
  (default `<app-data>/ai.l0ng.openidea/plugins`); prints a note if the wasm isn't built yet. Edit loop:
  `openidea-plugin build` → Settings › Plugins › Reload. Linked plugins get capabilities granted per folder.
* Other install paths (`README.md:3983-4022`): Settings › Plugins › Install Plugin from Disk… (folder) or
  from Package File… (`.oiplugin` / zip); project plugins in `<project>/.openidea/plugins/<name>/`
  (trusted projects only). Logs: `host::log` + `eprintln!` → IDE log; verbose with
  `RUST_LOG=info,ide_plugin=trace`.

---------------------------------------------------------------------------------------------------

## 4. The Rust SDK (`sdk/rust/openidea-plugin`)

Files (`src/`, 10k+ lines): `lib.rs` (2219; bindings, `Plugin`, macros, export glue), `host.rs` (2937;
host API, wasm `imp` at 7-1580, public wrappers from 1581), `mock.rs` (4494; MockHost), `types.rs` (1251),
`execution.rs` (440; run configs/test results/run targets/Run Anything), `views.rs` (442), `providers.rs`
(261), `language_features.rs` (371), `details.rs` (77), `diagnostics.rs` (46), `syntax.rs`, `indexing.rs`,
`hover.rs`, `inlay_hints.rs`, `semantic_tokens.rs`, `search.rs`, `project_view.rs`, `endpoints.rs`,
`file_actions.rs`, `commit.rs`, `sse.rs`, `text.rs`.

### 4.1 Plugin trait (`src/lib.rs:363-381`)
```rust
pub trait Plugin: 'static {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> { Ok(()) }   // subscribe, restore state
    fn deactivate(&mut self) {}
    fn run_command(&mut self, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error>; // required
    fn handle_events(&mut self, _events: &[Event], _ctx: &Invocation) {}
}
```
* `Ok(Some(text))` from a command is shown to the user. `Err("msg".into())` / `?` on a `String` →
  `Error::Failed`. `Error::{Denied(cap), Stale, NotFound, Invalid, Cancelled, Failed}` (`types.rs:6-15`);
  `Cancelled`/`Denied` don't count as plugin failure.
* `Context { plugin_id, plugin_version, api_version, capabilities }` with `ctx.has("cap")` (`types.rs:133-146`).
* `Invocation` (`host.rs:1586-1617`): `project() -> Option<Project>`, `editor() -> Option<TextEditor>`,
  `selected_paths() -> Vec<String>` (Project view / editor-tab menus; arg = first path),
  `git_action_context()` (1.21).
* The type must be `Default` (one instance per Wasm instance, created via `Default::default()`).

### 4.2 `register_plugin!` (`src/lib.rs:385-399`, optional exports `src/lib.rs:402-470`)
```rust
register_plugin!(MyPlugin);                                    // commands + events only
register_plugin!(MyPlugin, syntax);                            // + syntax-provider
register_plugin!(MyPlugin, providers, views, details, diagnostics, language_features, run_configurations, test_results);
```
Valid export idents: `syntax`, `providers`, `completion_list`, `completion_resolve`, `rename`, `views`,
`details`, `indexing`, `semantic_tokens`, `hover`, `inlay_hints`, `diagnostics`, `syntax_decorations`,
`language_features`, `hover_actions`, `file_actions`, `injections`, `commit_checks`, `search`,
`project_view`, `endpoints`, `mcp`, `run_configurations`, `launch_configurations`,
`execution_configurations`, `test_results`, `run_anything`, `run_target_validation`,
`run_configuration_completion`. Each ident requires the corresponding trait impl on the type.
On non-wasm targets the macro exports nothing (keeps the type "used"), so `cargo test` works.

### 4.3 How the bindings work
`lib.rs` runs `wit_bindgen::generate!` once per world (`plugin`, `syntax`, `editor-providers`,
`views-provider`, `indexing`, `details`, `semantic-tokens`, `editor-diagnostics`, `hover`, `commit-checks`,
`inlay-hints`, `syntax-decorations`, `file-actions-provider`, `endpoints`, `search`,
`project-view-exports`, `completion-list-exports`, …), each `#[cfg(target_arch = "wasm32")]`, sharing types
via `with: { "openidea:plugin/types@1.21.0": crate::bindings::openidea::plugin::types, … }`. WIT world
`plugin` (`wit/plugin.wit:13-50`) imports `log ui storage fs workspace editor decorations invocation vcs
build commit events tasks diagnostics net secrets process ipc output auth command-runner language-servers
views project-view-types project-view run run-targets database mcp settings extensions agents` and exports
`lifecycle`, `commands`, `event-handler` (`wit/exports.wit:3-31`). Other languages can target the same world
(componentize-py, jco, TinyGo) and then run `openidea-plugin check`.

### 4.4 Host API overview (`host.rs` public wrappers; table at `README.md:465-1095`)
Free functions in `openidea_plugin::host`:
* UI: `notify(level, title, body)`, `notify_with_actions(level, title, body, &[NotificationAction])`
  (≤3 buttons → plugin commands), `set_status_item(id, &StatusItem{text, tooltip, command})` (≤8),
  `remove_status_item`, `set_window_status_item`, `set_status_item_menu` (1.14), `set_context(key, val)`,
  `pick(title, &[PickItem])`, `pick_many`, `input(prompt, value)`, `input_multiline`, `confirm`,
  `pick_file`, `pick_directory`, `open_url`, `copy_to_clipboard`, `read_clipboard`, `locale()`,
  `set_console_rules(&[ConsoleRule])` (1.12), `set_console_links(&[ConsoleLinkRule])` (1.21),
  `open_settings(page)` / `open_permissions()` (1.19), `log(level, msg)`.
* Output channel (1.4): `output_append(channel, text)`, `output_clear`, `output_reveal` (32 channels,
  1 MiB ring each).
* Views: `refresh_view(view)`, `reveal_view(view)`, `post_view_message(view, text)`,
  `set_view_badge(view, Some("3"))` (1.21), `open_location(path, line, col)`, `open_editor(path, sel)`,
  `open_editors()`, `open_diff`, `open_file_diff`, `open_content_tab`, `open_log_tab(key, title, &ProcessLog)`,
  `open_terminal(title, program, args)`, `open_terminal_session(key, title, &Command)`,
  `open_terminal_session_in(key, title, &Command, cwd_rel)` (1.18), `write_terminal(key, text)`,
  `refresh_project_view`, `select_in_project_view`.
* Run: `start_run(config, &args, debug) -> run id`, `start_run_with_options`, `stop_run(id)` (1.21),
  `upsert_run_configuration(&RunConfigDraft)` (1.21), `open_edit_configurations(id)` (1.21),
  `register_run_target(&project, &PluginRunTarget)`, `register_run_target_with_overrides`, `unregister_run_target`.
* Processes: `run_process(program, &args, stdin)` (plugin data dir), `run_command(&Command, Some(&project),
  stdin)`, `run_captured(&cmd, project, stdin, Some(ProcessOptions{max_output_bytes, buffer_bytes}))` (1.15,
  up to 128 MiB), `start(&cmd, project) -> Child`, `start_stream(&cmd, project, options) -> Child` (1.15).
* Events/timers: `subscribe(EventKind)`, `unsubscribe`, `subscribe_paths(kind, &globs)`,
  `subscribe_paths_with_options(kind, &SubscriptionOptions{debounce_ms,..})` (1.18), `watch_paths(&paths)`
  (1.18, outside project, needs `fs.read`), `schedule(id, after_ms)` / `cancel_schedule(id)` (1.21).
* Tasks: `begin_task(title, cancellable) -> Task` with `report(done, total, msg)`, `is_cancelled()`.
* Data: `storage::{get,set,delete,keys}`, `fs::{plugin_dir, read_file, read_bytes, stat, read_dir,
  write_file, write_bytes}`, `setting(key)` (JSON), `setting_bool`, `setting_string`, `setting_number`,
  `secret_is_set`, `secret_set`, `secret_delete`.
* Diagnostics/decorations: `publish_diagnostics(path, &[Diagnostic])`, `problems(path)`,
  `set_decorations(path, set, &[Decoration])` (+ markdown/styled/actionable variants), `clear_decorations(set)`,
  `set_file_decoration`, `set_file_note`, `set_file_icon(s)`.
* Projects: `projects()`, `project_of(abs_path)`, `invoking_project()` (1.18).
* Net: `fetch(&HttpRequest)`, `fetch_stream`, `WebSocket::connect`, `ipc_connect`, `begin_loopback`.
* Misc: `execute_command(id, arg)` (`ide.commands` for IDE actions), `extension_contributions(point)`,
  `pending_commit`, `set_commit_message`, `mcp_stdio_command`, `fork_agent_session`, `start_agent_task`.

`Project` methods (`host.rs:1620-1890`): `root()`, `read_file(path)` (abs or project-relative, UTF-8,
≤16 MiB, unsaved editor text wins), `read_bytes`, `write_file` (`project.write`), `exists`, `stat`,
`find_files(glob, limit)` (honours .gitignore), `search_text(&TextQuery, limit)`, `symbols(query, limit)`,
`document(path)` / `apply_document_edits(path, version, edits)`, `run_process(program, &args, stdin)`
(runs **in the project root**), `vcs_status/remotes/roots/repository_at/fetch/log/blame/diff`,
`notify(level, title, body, &actions)` (1.5), `generation()` (1.18), `build_dependencies`, `sdks(kind)`
(1.21), `artifacts`, `language_server_request/notify` (`lsp:<server>`), `lsp_definition`,
`lsp_references`, `lsp_hover_info`, `lsp_document_symbols` (1.21, `code.semantics`), database APIs.

`TextEditor` (`host.rs:2248-2318`): `path()`, `language()`, `document() -> Document{version, text}`,
`selections()`, `visible_lines()` (1.21), `apply_edits(version, &[TextEdit]) -> new version` (Stale if
changed), `transform_selections(|s| …)` (retries once), `set_selections`, `reveal`.

Coordinates: 0-based lines, **UTF-16 columns** everywhere except the `syntax-provider` export (UTF-8 byte
offsets). Helpers in `openidea_plugin::text`: `offset(text, Position) -> Option<usize>`,
`position(text, byte_offset) -> Position`, `position_utf16(text, u16_offset)`, `escape_json`, `unescape_json`.

### 4.5 Limits that shape the design (`README.md:3764-3787`, `crates/ide-plugin/src/types.rs:595-631`)
```rust
Limits { fuel: 5_000_000_000, timeout: 5s, background: 60s, edit_soft: 50ms, edit_hard: 500ms,
         memory_bytes: 256 MiB, restart_backoff: 1s (doubling), max_failures: 3, idle_timeout: Some(300s) }
```
* `tasks.begin` extends the running call to 60 s; **each `task.report()` renews it to now+60 s and rescales
  fuel** (`crates/ide-plugin/src/wit_host.rs:1968-2000`, `renew_background` at 2021-2032). So a long command
  is OK as long as it keeps reporting.
* Blocking host I/O (`process.run`, `net.fetch`) gets the remaining budget as its timeout
  (`io_timeout`, `wit_host.rs:2041-2045`) → a single blocking `run_process` cannot exceed ~60 s even
  inside a task. For long `bazel` invocations use `start`/`start_stream` + poll loop with `task.report`.
* Calls into one instance are serialized ("calls are queued, never run concurrently in one instance").
  While a long command runs, the same plugin's providers are queued and dropped at 50 ms
  (`README.md:1937-1945`). Prefer short commands + `host::schedule` timers (≥250 ms) + `Child` handles kept
  in plugin memory, so the instance stays responsive. (Children die on idle reclaim — 5 min unused — and
  max 8 children per plugin.)
* Three consecutive crashes → plugin Failed for the session. A panic drops the instance.
* `run-configurations` / `launch-configurations` / `execution-configurations` exports: **2 s** budget, no
  window/prompt context; called on configuration listing when one of the declared marker `files` exists at
  the project root (`crates/ide-host/src/plugins/execution.rs:394-426`). Answer from cache.
* Search provider: 2 s background budget. Run Anything suggest: 300 ms. Run config completion: 300 ms.

### 4.6 Events (`README.md:1636-1700`, `types.rs:411-446,611-635`)
`Event` variants: `DocumentChanged`, `WebSocketReady`, `FileOpened(path)`, `FileSaved(path)`,
`FilesChanged(FilesChanged{project, generation, created, modified, removed})`, `EditorFocused(Option<path>)`,
`ActionPerformed`, `VcsChanged(root)`, `Scheduled`, `Timer(id)` (1.21), `ProjectClosed(root)`,
`WatchedFilesChanged`, `Other{kind, data}` (JSON; e.g. `run-exited`, `run-started`, `run-output`,
`terminal-exited`, `settings-changed`, `file-closed`, `caret-moved`, `problems-changed`).
Accessors: `event.run_exited() -> Option<RunExited{id, config, status, killed}>`, `run_started()`,
`terminal_exited()`, `content_tab_action()` (`execution.rs:283-305`). `#[non_exhaustive]` → always add `_` arm.
Subscribe in `activate` with `host::subscribe(EventKind::FilesChanged)` or declare
`activation = ["on-event:files-changed"]`; narrow with `host::subscribe_paths("files-changed",
&["**/BUILD", "**/BUILD.bazel", "**/*.bzl", "MODULE.bazel"])`. Owned run/terminal completions arrive without
subscription. Idle plugins get batches after 2 s; `files-changed` is pre-debounced (100 ms quiet / 1 s max).

---------------------------------------------------------------------------------------------------

## 5. Unit testing with the mock host (`src/mock.rs`)

* `MockHost::install()` — installs a thread-local mock with **every value-less capability granted**
  and project root `/project` (`mock.rs:447-456`). Note `process:<x>` and `net:<x>` are value
  capabilities → use `.with_capabilities(&["project.read", "process:bazel", …])` which grants **exactly**
  those (`mock.rs:463-467`).
* Setup: `add_file(rel_path, text)`, `add_file_bytes`, `add_dir`, `add_project(root)`,
  `set_project_root(Some(root))`, `open_editor(abs_path, language, text, &[(l0,c0,l1,c1)])`,
  `type_in_editor(text)` (makes versions stale), `select_paths(&[..])`, `set_setting(key, json)`,
  `set_locale`, `set_symbols(root, ..)`, `set_vcs_status(Some(..))`, `set_vcs_reads(..)`,
  `fail_fetch(..)`, `set_secret`, `declare_secret`, `set_run_configurations(..)`,
  `set_execution_configurations`, `answer_next_prompt(Some(&["key"]))`, `set_unattended`.
* Handlers: `on_process("bazel", |args, stdin| Ok(ProcessOutput{status: Some(0), stdout, stderr}))`,
  `on_search(|query, limit| Ok(TextSearch{..}))`, `on_fetch(|req| ..)`, `on_command`, `on_own_command`,
  `set_language_server_response`.
* Inspect: `notifications()`, `notifications_with_actions()`, `status_items()`, `storage()`,
  `diagnostics()` (published), `provider_diagnostics()`, `process_runs()` (`ProcessRun{program, args, env, cwd}`;
  `cwd = Some("/project")` for project runs, `None` for data dir), `tasks()` (`MockTask{title, reports,
  cancelled, ended}`), `refreshed_views()`, `view_messages()`, `revealed_views()`, `view_badges()`,
  `opened_locations()`, `output()`, `logs()`, `context_keys()`, `subscriptions()`, `path_subscriptions()`,
  `timers()` / `fire_timer(id) -> Option<Event>`, `configuration_runs()` (`(plugin?, config, args, debug)`),
  `run_targets()`, `terminals()`, `finish_terminal(key) -> Option<Event>`, `log_tabs()`, `decorations()`,
  `cancel_tasks()`.
* Provider helpers: `refresh_diagnostics(&mut provider)`, `provider_document()`, `completion_list(..)`,
  `run_anything_suggest/run`, `validate_run_target`.
* `mock.invocation()` → `Invocation<'static>` for calling `run_command`, `handle_events`, `render`, `handle`.
* Child processes in the mock: `start`/`start_stream` return a child whose stdout is
  `"started: <program>\n"`, `wait` gives status 0 (`mock.rs:3789-3815`; `tests/api15_process_streaming.rs`).
  Output **cannot be scripted** → keep output parsing in pure functions and test those directly.
* Gate tests: `#[cfg(test)] mod tests` (or `#[cfg(all(test, not(target_arch = "wasm32")))]`, as checkstyle
  does). `mock` only exists on non-wasm targets.

Canonical example (`crates/ide-host/src/bin/openidea-plugin/templates.rs:166-187`):
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    #[test]
    fn counts_lines() {
        let host = MockHost::install();
        host.open_editor("/project/src/main.rs", "rust", "fn main() {\n}\n", &[]);
        let out = Main::default().run_command("line-count", &host.invocation(), None).unwrap();
        assert_eq!(out.as_deref(), Some("2 lines in /project/src/main.rs"));
    }
}
```
Process + diagnostics test (checkstyle, `plugins/official/checkstyle/src/lib.rs:290-318`):
```rust
let host = MockHost::install().with_capabilities(&["project.read", "events", "storage", "process:checkstyle"]);
host.add_file("src/A.java", text);
host.on_process("checkstyle", |args, _| {
    assert_eq!(&args[..4], ["-f", "xml", "-c", GOOGLE]);
    Ok(ProcessOutput { status: Some(1), stdout: REPORT.into(), stderr: String::new() })
});
let mut p = Checkstyle::default();
p.handle_events(&[Event::FileSaved("/project/src/A.java".into())], &host.invocation());
assert_eq!(host.process_runs()[0].cwd.as_deref(), Some("/project"));
assert_eq!(host.diagnostics()["/project/src/A.java"].len(), 2);
assert!(host.tasks()[0].ended);
```
Missing capability test (checkstyle `a_missing_checkstyle_is_reported_once`): grant without
`process:checkstyle`, expect a notification containing `"process:checkstyle"`.

Integration tests against the real Wasm host live in `crates/ide-host/tests/plugins.rs` (loads checked-in
components of official plugins + fixtures; `cargo test -p ide-host --test plugins`).

---------------------------------------------------------------------------------------------------

## 6. Languages (solidity, graphviz; `README.md:3923-3981`)

`[[contributes.languages]] path = "languages/<id>.toml"` — same format as the IDE's `languages/*.toml`,
parsed as `ide_language::LanguageConfig` (`crates/ide-language/src/lib.rs:37-83`), validated by
`crates/ide-language/src/plugin_point.rs:133-152` (only id/name/first-line checks). Fields (kebab-case):
`id`, `name`, `extensions`, `filenames` (exact names, e.g. `BUILD`), `first-line` (regex),
`line-comment`, `block-comment = ["/*","*/"]`, `indent = { tab-size, insert-spaces }`,
`ui-mode` (CodeMirror mode name for instant highlighting), `framework-ui-modes`, `framework-files`,
`tree-sitter` (bundled grammar name — list in `crates/ide-language/src/syntax/grammars.rs`: rust,
typescript, tsx, javascript, **python**, go, java, kotlin, scala, c, cpp, …, bash, json, yaml, toml,
proto, …; a user language mapping onto a bundled grammar is tested in
`crates/ide-language/src/syntax/tests.rs:93-101`), `[[language-servers]]`, `[debugger]`, `formatter`,
`scratch-template`, `rainbow-brackets`.
`[[language-servers]]` fields (`lib.rs:160-230`): `name`, `command`, `args`, `env`, `requires-env`,
`root-markers` (supports `file#table`), `require-root-marker`, `initialization-options`, `settings`,
`install-hint`, `connect`, `fallback`, `replaces`, `dynamic-documents`, `language-id`, `features`,
`code-action-kinds`. Each `command` needs (and auto-derives as optional) `process:<command>`.
Plugin languages can't override built-in ids/extensions/filenames.

Solidity (`plugins/official/solidity/languages/solidity.toml`):
```toml
id = "solidity"
name = "Solidity"
extensions = ["sol"]
line-comment = "//"
block-comment = ["/*", "*/"]
indent = { tab-size = 4, insert-spaces = true }

[[language-servers]]
name = "solidity-language-server"
command = "nomicfoundation-solidity-language-server"
args = ["--stdio"]
root-markers = ["hardhat.config.ts", "foundry.toml", "remappings.txt", "package.json"]
install-hint = "npm install -g @nomicfoundation/solidity-language-server"

[[language-servers]]
name = "solc"
command = "solc"
args = ["--lsp"]
root-markers = ["foundry.toml", "remappings.txt"]
fallback = true
```
Graphviz (`plugins/official/graphviz/languages/dot.toml`) borrows a CodeMirror mode: `ui-mode = "C"`.
Python built-in (`languages/python.toml`): `ui-mode = "Python"`, `tree-sitter = "python"`.

**Starlark sketch** (to verify at runtime): `id = "starlark"`, `extensions = ["bzl", "star", "bazel"]`,
`filenames = ["BUILD", "WORKSPACE", "BUCK"]` (`BUILD.bazel`, `MODULE.bazel`, `WORKSPACE.bazel` have the
`bazel` extension), `line-comment = "#"`, `ui-mode = "Python"`, `tree-sitter = "python"`, plus
`[[language-servers]]` for `starpls` / `bazel-lsp` with `root-markers = ["MODULE.bazel", "WORKSPACE",
"WORKSPACE.bazel"]`. Alternatively a hand-written lexer via `syntax-provider` like Solidity.

Syntax provider (for languages without a grammar; solidity `src/lib.rs:13-33`):
```rust
use openidea_plugin::syntax::{Fold, FoldKind, Highlight, Symbol, SymbolKind, SyntaxProvider, Token, bracket_folds};
impl SyntaxProvider for Solidity {
    fn highlights(&mut self, _language: &str, text: &str) -> Vec<Token> { highlights(text) } // Token{range: Range<usize> (UTF-8 bytes), kind: Highlight}
    fn outline(&mut self, _language: &str, text: &str) -> Vec<Symbol> { outline(text) }     // Symbol{name, detail, kind, range, name_range, parent: Option<usize>}
    fn folding(&mut self, _language: &str, text: &str) -> Vec<Fold> { folding(text) }       // Fold{start_line, end_line, kind}
}
register_plugin!(Solidity, syntax);
```
Runs on the editing path once per document version (cached); keep linear (`large_inputs_stay_linear` test).
`activation = ["on-language:solidity"]`. `Highlight` categories in `src/syntax.rs:13-75`.

---------------------------------------------------------------------------------------------------

## 7. Run configurations, runs and tests

### 7.1 Static run detectors — data only (solidity `plugin.toml`; `README.md:3968-3981`)
```toml
[[contributes.runDetectors]]
id = "forge-test"
name = "forge test"
files = ["foundry.toml"]   # offered when any of these exists at the project root
command = "forge"          # one program; derives optional process:forge
args = ["test"]
test = true                # results go to the test tree
# framework = "plugin"     # (1.4) route output to the plugin's TestResults::parse
# outputMode = "pty"       # (1.18) or "pipes"
```

### 7.2 Dynamic configurations export (test-runner, `plugins/official/test-runner/src/lib.rs`)
```toml
engines.openidea = "^1.4"
[capabilities]
required = ["process:openidea-example-tests"]
[[contributes.runConfigurations]]
files = ["example.tests"]        # 1-16 marker files at the project root
[[contributes.providers]]
kinds = ["gutter-actions"]
languages = ["plaintext", "text"]
```
```rust
impl RunConfigurations for TestRunner {
    fn configurations(&mut self, _root: &str) -> Vec<PluginRunConfiguration> {
        vec![PluginRunConfiguration {
            id: "tests".into(), name: "Example tests".into(),
            program: "openidea-example-tests".into(),   // must be a declared + granted process:
            test: true, framework: Some("plugin".into()),
            ..Default::default()                        // args: Vec<String>, cwd: Option<String> (project-contained)
        }]
    }
}
impl Plugin for TestRunner {
    fn run_command(&mut self, _id: &str, _ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let args = arg.into_iter().map(str::to_owned).collect::<Vec<_>>();
        host::start_run("tests", &args, false).map(Some)   // short id or "plugin:<plugin>:<config>"
    }
}
register_plugin!(TestRunner, run_configurations, test_results, language_features);
```
Variants (pick one, the newest wins: execution > launch > run, `crates/ide-plugin/src/runtime.rs:1615-1660`):
* `RunConfigurations::configurations(root) -> Vec<PluginRunConfiguration>` (1.4)
* `LaunchConfigurations::launch_configurations(root) -> Vec<PluginLaunchConfiguration{config, env, debugger}>`
  (1.9; `Debugger::Launch{language}` or `Debugger::AttachChild{kind: "dotnet"|"node"|"python"|"go"|"native", command_contains}`)
* `ExecutionConfigurations::execution_configurations(root) -> Vec<PluginExecutionConfiguration{launch, output_mode}>` (1.18)
Validation (`crates/ide-host/src/plugins/execution.rs:526-556`): ≤1000 entries / 4 MiB; **id must match
`[a-z0-9][a-z0-9._-]*`, ≤64 chars** (`ide-extension/src/manifest.rs:640-648`) → Bazel labels must be encoded
(e.g. hash or sanitized slug); name ≤128; program non-empty, no whitespace; ≤256 args each ≤4 KiB; cwd inside
root; env append-only (≤64, no existing names like PATH); `test` + `Pty` rejected.
Only trusted projects; 2 s budget; no prompts. A superseded project `generation` → `Error::Stale` (1.18).

### 7.3 Test results parsing (`execution.rs:142-282`)
```rust
impl TestResults for TestRunner {
    fn parse(&mut self, _config: &str, chunk: &str) -> Vec<PluginTestEvent> {   // chunks, not lines: buffer partial lines
        self.pending.push_str(chunk);
        let mut events = vec![];
        while let Some(end) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=end).collect();
            // → PluginTestEvent::{SuiteStarted, TestStarted(TestStart{id, parent, name, location}),
            //    Passed(TestPassed{id, duration_ms}), Failed(TestFailed{id, duration_ms, message, expected, actual, location}),
            //    Skipped, Output(TestOutput{id, text}), Other{kind, data}}
        }
        events
    }
    fn select_tests(&mut self, config: &str, tests: &[Vec<String>]) -> Option<Vec<String>> {
        // full replacement argv for test-tree name paths (Rerun Failed, run from tree); None = unsupported
    }
}
```
Bounds: 10,000 events / 4 MiB per batch, editor-provider budget per batch; a failing parser falls back to
built-in parsers. Locations: absolute project-contained paths, 0-based lines, UTF-16 cols; parent must exist
first. (For Bazel: parse `bazel test` console output, or read `bazel-testlogs/**/test.xml` after `run-exited`.)

### 7.4 Starting/observing runs (from commands/events only)
* `host::start_run(config, &extra_args, debug) -> Result<String /*run id*/>`; `start_run_with_options(config,
  &args, &RunStartOptions{debug, output_mode})` (1.18); `stop_run(id)` (1.21). Events `run-started` (1.21),
  `run-exited {id, config, status, killed}` are delivered to the owner without subscription.
* `run.output` capability + `host::subscribe(EventKind::RunOutput)` → `Event::Other{kind:"run-output", data:
  {runId, configId, stream, text}}` (1.21; chunks ≤16 KiB; fixture `crates/ide-plugin/tests/fixtures/run-output`).
* `host::set_console_links(&[ConsoleLinkRule::new(r"//[\w/]+:\w+", "open-label").tooltip("…")])` (1.21)
  makes regex matches in Run/Debug consoles clickable → runs a declared command with JSON arg
  `{text, line, argument}`. `set_console_rules(&[ConsoleRule::new(re).foreground("red").whole_line()])` (1.12) styles lines.
* `RunConfigurationCompletion::complete(project, config, field, text, caret)` (1.18) completes the Arguments
  field (≤200 items, 300 ms) — e.g. complete target labels.
* `RunAnything` (1.18): `[[contributes.runAnything]] prefix = "bazel"`; `suggest(project, prefix, text)` (300 ms)
  and `run(project, prefix, line) -> bool` (fixture `run-anything`).
* `[[contributes.runConfigTypes]]` (1.20): custom Run/Debug configuration form as a web page
  (`openidea.runConfig.get/patch/setErrors/onChange`), `command`, `args`, `prepareCommand` (returns a JSON patch;
  1.21 can return `javaDebug {host, port}` to attach JDWP and `logFiles`), `matchConfigPrefix`
  (`README.md:3089-3135`). Closest analogue to hirschgarten's Bazel run configuration type.
* `host::upsert_run_configuration(&RunConfigDraft{id, type_id, name, command, args, cwd, env, params,
  allow_parallel})` (1.21) saves a configuration of the plugin's own runConfigTypes.
* Run targets: `host::register_run_target(&project, &PluginRunTarget{id, name, program, args,
  workdir_args, container_root, commands})` (container-runner) — wrappers like DDEV; probably not needed.
* Terminals: `host::open_terminal_session(key, title, &host::Command::new("bazel").args(["run", label]))`
  → operation id; `terminal-exited {id, key, status, closed}` event (container-runner `src/lib.rs`).
* Log tab: `host::open_log_tab(key, title, &ProcessLog::new("bazel", &["build", "//..."]).toggle("v",
  "Verbose", &["--subcommands"]))` — IDE runs the program (PTY) and streams output into a read-only editor
  tab (5,000 lines). Good for a "Bazel console".

---------------------------------------------------------------------------------------------------

## 8. Spawning processes and reading output

Grant: `[capabilities] required = ["process:checkstyle"]` (or optional). The program name is resolved on the
host `PATH` at grant time and pinned by content hash. Runs without a shell; cwd = project root
(`Project::run_process`, `host::run_command(&cmd, Some(&project), stdin)`) or the plugin data directory
(`host::run_process`). **No arbitrary cwd for `process.*`**; terminals (`open_terminal_session_in`) and run
configs (`cwd`) can use a project subdirectory. Env vars are append-only (an inherited name like `PATH` is an
error).

One-shot (checkstyle `src/lib.rs:153-177`):
```rust
let task = host::begin_task(&format!("Checkstyle: {name}"), true);   // allows 60 s, cancellable
let args = vec!["-f".to_owned(), "xml".into(), "-c".into(), config, path.to_owned()];
let out = project.run_process("checkstyle", &args, None)?;           // ProcessOutput{status, stdout, stderr}
if task.is_cancelled() { return Err(Error::Cancelled); }
if !out.stdout.contains("<checkstyle") {
    return Err(Error::Failed(format!("checkstyle: {}", out.stderr.lines().next().unwrap_or("no report"))));
}
```
Default capture: 16 MiB stdout (error if exceeded). Large output (e.g. `bazel query --output=streamed_proto`):
`host::run_captured(&Command::new("bazel").args([...]), Some(&project), None,
Some(ProcessOptions { max_output_bytes: Some(128 << 20), buffer_bytes: None }))` (1.15). Strings are UTF-8 —
binary proto output would need a text format (`--output=streamed_jsonproto`, `label_kind`, `xml`).

Long-running / streaming (`host.rs:2105-2226`):
```rust
let child = host::start_stream(&host::Command::new("bazel").args(["build", "//..."]), Some(&project), None)?;
let task = host::begin_task("Bazel build", true);
loop {
    let chunk = child.wait(500)?;            // or child.poll(max_bytes)
    consume(&chunk.stdout, &chunk.stderr);   // ≤1 MiB per stream per read; complete chars only
    task.report(0, None, Some("building")); // renews the 60 s budget
    if task.is_cancelled() { child.kill()?; return Err(Error::Cancelled); }
    if chunk.status.is_some() { break; }    // status arrives with the last chunk
}
```
Non-blocking alternative (keeps providers responsive): store `Child` in `self`, return from the command, and
poll on `host::schedule("bazel-poll", 500)` timers (`Event::Timer("bazel-poll")` in `handle_events`;
fixture `crates/ide-plugin/tests/fixtures/timers`). Max 8 children; dropping a `Child` kills the process; idle
reclaim, plugin stop or closing the invoking window kills them; unpolled output keeps the last 1 MiB/stream.

---------------------------------------------------------------------------------------------------

## 9. Diagnostics

Published (checkstyle — on save; license-header — on open/save/scan):
```rust
let range = Range::new(Position::new(p.line, start), Position::new(p.line, end));
let d = Diagnostic::new(range, Severity::Warning, p.message.clone()).code(p.check.clone());
// fields: range, severity, message, code, source, unnecessary, deprecated, related: Vec<RelatedInformation>
host::publish_diagnostics(path /*absolute*/, &diagnostics)?;   // replaces this plugin's problems for the file; [] clears
```
Needs `project.read`. Producer id `plugin:<plugin-id>` (Problems view + squiggles).
Event-driven trigger (checkstyle `handle_events`): filter `Event::FileSaved(p) if p.ends_with(".java")`,
dedupe, run; `Err(Cancelled)` → stop (newer save wins). `activation = ["on-event:file-saved", "on-command:*"]`,
capabilities `["project.read", "events", "storage", "process:checkstyle"]`.
Resolve the project of a path (checkstyle/mybatis/license-header use the same helper):
```rust
fn project_of(path: &str) -> Option<Project> {
    host::projects().ok()?.into_iter()
        .filter(|p| p.root().is_ok_and(|r| is_under(path, &r)))
        .max_by_key(|p| p.root().map(|r| r.len()).unwrap_or(0))
}
```
(or simply `host::project_of(path)`, which needs no capability to obtain).

While typing (1.3, `README.md:1998-2044`): `kinds = ["diagnostics"]`, `impl DiagnosticsProvider { fn
diagnostics(&mut self, doc: &Document) -> Vec<Diagnostic> }`, `register_plugin!(P, diagnostics)`; called ~300 ms
after edits, editor budget, ≤5,000 per doc; producer `plugin-provider:<id>`. Test with
`MockHost::refresh_diagnostics(&mut p)` + `provider_diagnostics()`.

Quick fixes (checkstyle `code_actions`): `kinds = ["code-actions"]`, return `CodeAction{title, kind:
Some("quickfix"), preferred, edits: vec![(abs_path, vec![TextEdit{range, text}])], data: None}`; lazy edits via
`data` + `resolve_code_action` (command budget; may `host::pick`/`confirm`). Plugin memory (last results) is
shared between events and providers in the one instance.

---------------------------------------------------------------------------------------------------

## 10. Editor providers: completion, goto-definition, gutter markers (mybatis)

Manifest (`plugins/official/mybatis/plugin.toml`):
```toml
engines.openidea = "^1.4"
wasm = "dist/plugin.wasm"
activation = ["on-command:*"]
[capabilities]
required = ["project.read"]
[[contributes.providers]]
kinds = ["definition", "line-markers", "completion"]   # also inline-completion, code-actions, semantic-tokens, hover, inlay-hints, diagnostics, …
languages = ["java", "xml"]                            # editor language ids; "*" any
```
Trait (`sdk/.../src/providers.rs`): `Providers { completion(doc, at, trigger) -> Vec<CompletionItem>,
completion_list(..) -> CompletionList{items, incomplete} (1.16), inline_completion, code_actions,
resolve_code_action, definition(doc, at) -> Vec<Location>, line_markers(doc) -> Vec<LineMarker> }`, all
defaulted; `Document { path (absolute), language, version, text (unsaved) }`. Register `providers`.

Gutter markers + definition (`mybatis/src/lib.rs:1021-1056`):
```rust
impl Providers for Navigator {
    fn line_markers(&mut self, doc: &Document) -> Vec<LineMarker> {
        let icon = if doc.language == "xml" { "implementing" } else { "implemented" };
        self.links(doc).into_iter()
            .map(|(n, target, tip)| LineMarker { line: n.range.start.line, icon: Some(icon.into()),
                                                 tooltip: format!("Go to {tip}"), target: Some(target) })
            .collect()
    }
    fn definition(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        self.links(doc).into_iter().filter(|(n, ..)| contains(n.range, at)).map(|(_, l, _)| l).collect()
    }
}
```
Line-marker icons: icon names, aliases `navigate`, `implemented`, `implementing`, `overridden`, `overriding`,
`run`, or a package SVG declared in `[[contributes.markerIcons]] id, icon, iconDark` (1.3). A marker navigates
to `target` on click; for command clicks use `gutter-actions` (§11).

Completion (`mybatis/src/lib.rs:1058-1136`):
```rust
CompletionItem {
    replace: Some(Range::new(start, at)),            // replace typed prefix; None = word at caret
    detail: Some("sql".into()),
    ..CompletionItem::new(&name, CompletionKind::Variable)  // label, kind; insert_text = label
}
// also: snippet: bool + insert_text "$1/${1:x}/$0", sort_text, filter_text, documentation (Markdown), additional_edits
```
Typical cursor logic: `let cursor = text::offset(&doc.text, at)?; let before = &doc.text[..cursor];`, look back
for a trigger (`#{`, `refid="`), compute `start` by subtracting the UTF-16 length of the typed part.

Budget strategy used by mybatis (must answer in ~50 ms): cache cross-file lookups in the instance
(`BTreeMap<root, BTreeMap<key, (Instant, Option<path>)>>`, negative results TTL 30 s, ≤1024 entries), prefer
`project.find_files("**/UserMapper.xml", 64)` (index-backed) over `project.search_text(&TextQuery{pattern,
regex: true, case_sensitive: true, include: vec!["**/*.xml".into()], ..Default::default()}, 64)` (reads files),
cap fan-out (`MAX_OTHER_MAPPERS = 32`). A dropped `line-markers` call keeps the previous markers until the
next edit; saving re-asks line markers in visible editors of the same root.

Mock test pattern: `host.add_file(...)` + `host.on_search(|q, _| …)` to emulate Find in Files, then call
`n.line_markers(&Document{..})`, `n.definition(&doc, Position::new(5, 15))`.

Cross-file alternatives:
* **Document indexers** (`plugins/indexing.md`; fixture `crates/ide-plugin/tests/fixtures/indexer`):
  `[[contributes.documentIndexers]] extensions = ["bzl", "bazel"]`, `impl DocumentIndexer { fn index(&mut self,
  doc) -> Edges { definitions, references, aliases, markers } }`, `register_plugin!(P, indexing)`. Host resolves
  Go to Declaration, gutter markers, **Find Usages and Rename (1.3)** from memory with no plugin calls. Keys are
  plugin strings (e.g. canonical labels `//pkg:target`), anchors must cover exactly the name (UTF-16).
  Limits: 2 MiB/doc, 20k files/graph, 4,096 defs+refs and 4,096 markers per doc. Caveat: matched by
  **extension** — extension-less `BUILD`/`WORKSPACE` files likely aren't indexed (verify).
* `Project::symbols(query, limit)` (1.3) fuzzy in-memory symbol index; `language_features::LanguageFeatures`
  (1.4): `document_links` (Ctrl-click to paths/URLs — great for labels → BUILD files), `code_lenses`,
  `document_symbols`, `folding`, `implementation`, `type_definition`, `gutter_actions`, `formatting`,
  `signature_help`, `document_highlights`, `selection_ranges`, `colors`.
* `HoverProvider` (`kinds = ["hover"]`, `register_plugin!(P, hover)`), `InlayHints`, `SemanticTokens`.
* `search::SearchProvider` + `[[contributes.searchCategories]]` (1.13) → a "Targets" tab in Search Everywhere
  (2 s budget; items target a `Location` or a plugin `Command{id, arg}`).

---------------------------------------------------------------------------------------------------

## 11. Commands, menus, keymaps, gutter actions, code lenses

```toml
[[contributes.commands]]
id = "check"
title = "Checkstyle: Check Current File"
category = "Checkstyle"

[[contributes.menus]]
menu = "editor.context"          # or projectView.context, editorTab.context, tools, viewItem.context (+ view = "<id>")
command = "word-count"
when = "resourceFilename == BUILD"   # 1.21 keys for projectView/editorTab/openIn
submenu = "Bazel"                    # 1.3 context-menu grouping

[[contributes.keymaps]]
command = "insert-date"
key = "Ctrl+Alt+D"
mac = "Meta+Alt+D"

[[contributes.statusBar]]          # static item; or set at runtime with host::set_status_item
id = "hello"
text = "Hello"
tooltip = "Word count of the active file"
command = "word-count"
```
Commands appear in Find Action before code loads; arguments come via `arg` (menus over files: first selected
path; `viewItem.context`: the item key; gutter/code lens/notification/console-link: their `argument`).
Gutter run buttons (test-runner, `language_features::GutterAction{line, icon: Some("run"), tooltip, command,
argument}` under `kinds = ["gutter-actions"]`, `register_plugin!(P, language_features)`). Code lenses
(blame-annotations: `CodeLens{range, title, command, argument}` under `kinds = ["code-lenses"]`). Hover-revealed
line actions (1.14, `HoverActions`).

---------------------------------------------------------------------------------------------------

## 12. Tool window views (tree / list / table / form / html / web)

Declare + implement (`README.md:2559-2760`; `sdk/.../src/views.rs`):
```toml
[[contributes.views]]
id = "todos"
title = "TODO Example"
icon = "search"                 # icon name or package SVG
location = "right"              # left | right | bottom | services
# group = "bazel"  when = "workspaceContains:MODULE.bazel"  secondary = true  detail = true (1.3)
# web = "web/index.html"        # web page instead of code-rendered body
```
```rust
impl Views for TodoFinder {
    fn render(&mut self, view: &str, viewport: Option<Viewport>, ctx: &Invocation) -> Result<View, Error> { … }
    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> { … }
}
register_plugin!(TodoFinder, views);
```
* `View { toolbar: Vec<Button>, body: Body, status: Option<String> }`; builders `View::new(body)
  .button(Button::new("refresh", "Refresh").icon("refresh").enabled(b)).status("…")`, `View::message(text)`.
* `Body::{Message(String), Tree(Vec<TreeItem>), List(Vec<ListItem>), Form(Vec<Field>), Table(Table),
  Html(String), Other{kind, data}}`; `Body::sortable_table(&table, sort)`. `#[non_exhaustive]`.
* `TreeItem::new(key, label).parent(key).icon("folder").detail("3").expandable(expanded)` — flat list,
  parents before children; lazy children: answer `ViewEvent::Expand(key)` by recording state and
  `host::refresh_view(view)` (hello fixture `crates/ide-plugin/tests/fixtures/hello/src/lib.rs:56-97`).
* `ListItem::new(key, label).icon(..).detail(..)`; `Table{columns, total_rows, first_row, rows, editable}`
  with `Viewport::range(viewport, total, default_rows)` paging.
* `ViewEvent::{Button(id), Activate(key), Select(key), Expand(key), Collapse(key), Field(key, value),
  Cell{row,column,value}, InsertRow(u32), DeleteRows(Vec<u32>), Message(text), Other{kind,data}}` +
  `table_select()`, `table_activate()`, `sort()`, `closed()`.
* `viewItem.context` menus give tree/list items right-click commands (arg = item key; `when` can use
  `viewItemKind` = key up to first `:`, so keys like `target://foo:bar` → kind `target`).
* `detail = true` (1.3) / `location = "services"`: implement `details::Details::detail(view, key, ctx) ->
  Vec<Tab>` (≤8 tabs; `Pane::Message`, `Pane::Text` ≤1 MiB, `Pane::Log(ProcessLog)` follows a process like
  Docker logs) and `register_plugin!(P, views, details)`.
* `ctx.editor()` in a tool-window render/handle is the window's active text editor.
* Re-render: `host::refresh_view(view)`; reveal: `host::reveal_view(view)`; badge: `host::set_view_badge`.

todo-finder list view (`plugins/official/todo-finder/src/lib.rs`): render runs `search_text` afresh (no
instance state mixing windows), item key = JSON-serialized `Location`, `Activate(key)` →
`host::open_location(&loc.path, loc.range.start.line, loc.range.start.character)`.

HTML body (regex-tester, `plugins/official/regex-tester/src/lib.rs:186-215`): `Body::Html(page)` with page from
`include_str!("page.html")`, sandboxed frame (opaque origin, inline scripts/styles only, no network, no IDE
API), talks via `openidea.postMessage(text)` / `openidea.onMessage(fn)` ↔ `ViewEvent::Message(text)` /
`host::post_view_message(VIEW, &json)`. Don't re-render an html view to update it (reloads the frame) — post
messages. Theme via CSS vars `--openidea-bg`, `--openidea-fg`, `--openidea-accent`, … (`README.md:2733-2748`).
Web views (`web = "web/index.html"`, `README.md:2857-2945`) are full package pages (Vite, relative URLs), with
`window.openidea` (`postMessage/onMessage`, `document.*` for custom editors, `saveFile`, `openFile`), plus
`open-log-tab` / PTY bridges. graphviz is the complete example.
Project view panes (1.21, `projectViewPanes` + `ProjectViewProvider::modify_children`) can regroup the Project
tree with virtual folders — possible "Bazel targets" pane.

---------------------------------------------------------------------------------------------------

## 13. Settings, storage, notifications, status bar, tasks

Settings (`README.md:3584-3747`):
```toml
[contributes.settings]
title = "Regex Tester"
schema = "settings.schema.json"
```
```json
{ "properties": {
    "ignoreCase": { "type": "boolean", "title": "Ignore case by default", "default": false },
    "owner": { "type": "string", "title": "Copyright holder", "description": "…", "default": "" },
    "shell": { "type": "string", "enum": ["sh", "bash"], "default": "sh" },
    "tailLines": { "type": "integer", "title": "Log lines", "default": 200 } } }
```
Types: `boolean`, `string` (`enum`, `multiline`), `number`, `integer`; 1.3: `[[contributes.settings.pages]]`
(id, title, schema) + `actions` (title, command), `group`, arrays of strings, object tables; 1.21:
`presentation` (select/radio/segmented/slider/color/checkbox-list), `enumOptions`, `minimum/maximum/step`,
`when`. Read: `host::setting_bool("ignoreCase").unwrap_or(false)`, `setting_string`, `setting_number`,
`setting(key) -> Option<String /*JSON*/>` (project value over global, else default). Changes:
`settings-changed` event (JSON array of keys). Test: `host.set_setting("owner", "\"ACME\"")` (JSON).
No custom web settings pages; secrets go in `[[contributes.secrets]]`, not settings.

Storage: `host::storage::{get(key) -> Option<String>, set(key, val), delete, keys(prefix)}` (needs `storage`;
64 MiB; survives restarts; per plugin not per version). Idiom (git-toolbox): key prefixes like
`"last-fetch:" + root`; JSON values via serde_json (timers fixture). Larger caches: `host::fs::plugin_dir()`
+ `fs::write_file/read_file` (no grant needed inside it).

Notifications: `host::notify(NotificationLevel::{Info,Warning,Error}, title, body)` (to invoking window or all
windows); `host::notify_with_actions(level, title, body, &[NotificationAction::new("Sync", "sync").argument(root)])`;
`project.notify(level, title, body, &actions)` (1.5) for background work targeting one project.

Status bar (git-toolbox): `host::set_status_item("branch", &StatusItem{ text, tooltip: Some(..), command:
Some("fetch".into()) })`, `host::remove_status_item("branch")`; window-scoped `set_window_status_item`;
menus `set_status_item_menu(id, &item, &[StatusMenuEntry])` (1.14). Kept while the plugin is idle.

Background tasks (git-toolbox `fetch`, license-header `scan`):
```rust
let task = host::begin_task("Fetching", true);
for (i, p) in projects.iter().enumerate() {
    if task.is_cancelled() { return Err(Error::Cancelled); }
    task.report(i as u32, Some(total), Some(&name));
    …
}
task.report(total, Some(total), None);   // dropping `task` ends it
```
Scheduled work: `activation = ["on-schedule:300", …]` → `Event::Scheduled` in `handle_events`; iterate
`host::projects()`. One-shot timers: `host::schedule(id, ms)` → `Event::Timer(id)` (1.21, no capability,
≤16 pending, 250 ms–24 h, survive idle reclaim).

Output channel (container-runner): `host::output_append("wrapper", "…\n")?; host::output_reveal("wrapper")?;`.

---------------------------------------------------------------------------------------------------

## 14. Official plugin digest

| Plugin | API | Shows | Key files |
|---|---|---|---|
| solidity | ^1.0 | language toml + LSP servers, `syntax-provider` lexer, 3 `runDetectors` | `plugins/official/solidity/{plugin.toml,languages/solidity.toml,src/lib.rs}` (709 lines, 5 tests) |
| test-runner | ^1.4 | `runConfigurations` export, `start_run` with filter arg, `TestResults::parse/select_tests`, `gutter-actions` | `plugins/official/test-runner/src/lib.rs` (111) + fake `openidea-example-tests` script |
| checkstyle | ^1.0 | one-shot process in a task on `file-saved`, XML report parsing, `publish_diagnostics`, `code-actions` quick fixes, storage for config choice | `plugins/official/checkstyle/src/lib.rs` (384) |
| container-runner | ^1.4 | `register_run_target`, `open_terminal_session`, `terminal-exited`, window status item, output channel | `plugins/official/container-runner/src/lib.rs` (59) |
| mybatis | ^1.4 | `definition`, `line-markers`, `completion` across files; caching for the 50 ms budget | `plugins/official/mybatis/src/lib.rs` (1838), `src/kotlin.rs` |
| todo-finder | ^1.4 | `search_text`, `problems`, list view, `open_location`, `searchResults.context` menu | `plugins/official/todo-finder/src/lib.rs` (79) |
| git-toolbox | ^1.0 | `on-schedule`, `vcs_status/fetch`, task progress, status bar item, storage, degrade without `vcs.write` | `plugins/official/git-toolbox/src/lib.rs` (323) |
| blame-annotations | ^1.4 | `vcs_blame`, `set_decorations` line-end labels, `code-lenses` | `plugins/official/blame-annotations/src/lib.rs` (74) |
| license-header | ^1.0 | file-opened/saved events, settings schema, project scan in a task, quick fix | `plugins/official/license-header/src/lib.rs` (422) |
| regex-tester | ^1.0 | `Body::Html` + postMessage protocol, settings, editor selection | `plugins/official/regex-tester/src/{lib.rs,page.html}` |
| graphviz | ^1.0 | web custom editor (Vite `web-src/`), language, fileIcons, fileTemplates, problems from page | `plugins/official/graphviz/` |
| key-promoter | ^1.0 | `events.input` action-performed, storage | `plugins/official/key-promoter/src/lib.rs` |
| ai-completion | ^1.0 | `inline-completion`, `host::fetch` + `{{secret:api-key}}` header, optional `net:` caps | `plugins/official/ai-completion/src/lib.rs` |
| csv-editor | — | custom editor sharing the text document, settings | `plugins/official/csv-editor/` |
| android-devices | — | data-only `devices` contribution + shell script | `plugins/official/android-devices/` |

Fixtures worth reading (`crates/ide-plugin/tests/fixtures/`, 58 dirs): `hello` (commands, menus, keymaps,
statusBar, tree view, details), `jobs` (process-backed tree view, terminal, settings, context keys,
notification actions, console rules, pickers), `execution` (runDetectors + runConfigurations, `start_run`,
terminal sessions, content tabs, run targets), `run-output` (console links, `run.output`), `timers`,
`indexer`, `symbols` (definition provider via `Project::symbols`), `settings-pages`, `settings-controls`,
`grouped-views`, `detail-views`, `tables`, `project-view`, `search`, `run-anything`, `web-log`, `web-pty`,
`files-events`, `path-events`, `watch-paths`, `private-dir`, `language-toy` (data-only language),
`language-features`, `diagnostics`, `hover`, `inlay-hints`, `decorations`, `lsp-requests`, `code-semantics`,
`misbehave` (traps/spins/allocs — what the sandbox does). Fixture Cargo.toml uses
`openidea-plugin = { path = "../../../../../sdk/rust/openidea-plugin" }`.

---------------------------------------------------------------------------------------------------

## 15. Implications / open questions for the Bazel (hirschgarten) port

1. **No project-model API.** hirschgarten's core (sync → IntelliJ modules, libraries, source roots, JDK) has no
   equivalent; OpenIDEA delegates semantics to language servers. A port must instead (a) generate files the
   LSPs understand (e.g. `compile_commands.json` for clangd, `pyrightconfig.json`, a jdtls/Eclipse or
   Kotlin-LSP workspace description) via `project.write` / `run_process`, and/or (b) configure/talk to servers
   via language definitions and `lsp:<server>` requests. Confirm what the IDE's Java support (jdtls,
   `crates/ide-lsp/src/jdtls.rs`) can consume.
2. **Budgets.** `bazel query/aquery/build` must run as streamed children with `task.report()` heartbeats or
   via timers; cache results in `fs::plugin_dir()`/storage; the run-configurations export (2 s) and editor
   providers (50 ms) must answer purely from cache.
3. **Run configs.** Bazel labels → run configuration ids need encoding (`[a-z0-9._-]{1,64}`). Program is a
   single `process:` program (`bazel` or `bazelisk`); `args = ["test", "//pkg:target", …]`, `test = true`,
   `framework = "plugin"` to parse output. Marker files at project root: `MODULE.bazel`, `WORKSPACE`,
   `WORKSPACE.bazel`. Custom form via `runConfigTypes` (1.20) + `prepareCommand` (`javaDebug` JDWP attach, 1.21).
4. **cwd.** `process.*` always runs in the project root (or plugin data dir). If the Bazel workspace isn't the
   project root, use run configs' `cwd`, terminals' `open_terminal_session_in`, or open the workspace as the project.
5. **Starlark language** via plugin `languages/starlark.toml` (Python tree-sitter + CodeMirror Python mode,
   optional starpls LSP) + plugin providers/indexer for label navigation & completion.
6. **API level.** Many convenient APIs are 1.21 (unreleased): timers, run-started/stop_run,
   console links, run.output, view badges, upsert_run_configuration, project-view panes. Decide early whether
   we target 1.21 (path SDK + IDE from main) or 1.20 (latest release tag, presumably `v0.1.57`; verify).
