# gleisdreieck

Bazel for [OpenIDEA](https://github.com/l0ng-ai/openidea): a Rust/WASM port of JetBrains'
[hirschgarten](https://github.com/JetBrains/hirschgarten) Bazel plugin — project sync with the IntelliJ aspect,
targets tool window, run/test/debug with a test tree, gutters, build problems, and Starlark / `.bazelproject` /
`.bazelrc` / `.bazelversion` editing. Plugin id `gleisdreieck.bazel`, plugin API 1.24.

> **Status: 0.2.1.** Needs **OpenIDEA 0.1.61 or later (stable)**, plugin API 1.24; on OpenIDEA 0.1.58–0.1.60 the
> registry keeps offering 0.1.6 (API 1.21). Install it from
> Settings › Plugins › Available (publisher `gleisdreieck`) or from the `.oiplugin` of a
> [GitHub release](https://github.com/siriusfreak/gleisdreieck/releases). Features that need changes in OpenIDEA itself
> are tracked upstream ([`docs/UPSTREAM.md`](docs/UPSTREAM.md)).

**Using it:** [`docs/user-guide.md`](docs/user-guide.md) (install, permissions, `.bazelproject`, sync, run/test/debug,
large repositories, known limitations). The optional daemon for very large repositories:
[`docs/daemon-install.md`](docs/daemon-install.md). Changes: [`CHANGELOG.md`](CHANGELOG.md).

## What it does and why it asks for each permission

The plugin imports a Bazel workspace into OpenIDEA and runs Bazel for you. It asks only for `project.read`, `events`
and `storage` up front; everything else is optional and asked for when a feature needs it. Every capability in
[`plugin/plugin.toml`](plugin/plugin.toml) is listed here, with the risk OpenIDEA's package checker gives it:

| Permission | Risk | Why |
|---|---|---|
| `project.read`, `events`, `storage` (required) | low | reads the workspace's BUILD/MODULE/project view files; follows file and editor events; keeps its own index and settings |
| `process:bazel`, `process:bazelisk` | high | runs Bazel (`info`, `query`, `mod`, `build`, `test`, `run`) for sync, builds and run configurations; sync starts Bazel in the project, which applies its `.bazelrc` and runs repository rules |
| `process:buildifier` | high | formats BUILD, `.bzl` and `MODULE.bazel` files with buildifier |
| `process:gleisdreieck-daemon` | high | starts the optional [gleisdreieck-daemon](docs/daemon-install.md) for the workspace when it is not running; when the daemon is older than the plugin, runs `gleisdreieck-daemon self-update --to <plugin version>` (setting `daemonUpdate`, see [What the daemon update downloads](#what-the-daemon-update-downloads)) |
| `process:chmod` | high | runs only `chmod 755 .bazelbsp/gopackagesdriver.sh` in the project root, when you click *Configure Go* or confirm *Apply Recommended IDE Settings* in a Go workspace (in-IDE engine, without the daemon; both write that script first), so that gopls can run the Go packages driver; without it the notification shows the command to run yourself |
| `ipc:~/.cache/gleisdreieck/run/*`, `ipc:$XDG_RUNTIME_DIR/gleisdreieck/*` | high | talks to gleisdreieck-daemon over its private Unix socket (no network) |
| `project.write` | high | writes into the project; see [Files it writes](#files-it-writes) for the complete list. On every sync: `.bazelbsp/` (aspect, flags, Go packages driver, generated sources, `project-structure.json`; the self-check reports when you run it), the default project view `.bazelbsp/.bazelproject` (only when there is none) and the language-server files `.project`, `.classpath`, `.settings/org.eclipse.jdt.core.prefs`, `java-analyzer.toml`, `workspace.json`, `pyrightconfig.json` (under the ownership rule of [Files it writes](#files-it-writes): a file you edited after the plugin wrote it, or one of your own, is left alone). **Automatically, in one case** (with gleisdreieck-daemon): a sync of a Go workspace writes `GOPACKAGESDRIVER` (+ `GOROOT`, gopls `directoryFilters`) into `.openidea/settings.toml` when gopls would not find the daemon's `gopackagesdriver` shim and no driver is configured, and writes it again on later such syncs if you delete it (the notice is shown only the first time); values you set are never overwritten. Everything else only when you click an action: `.gitignore` (including `/.openidea/settings.toml` once that file holds this machine's driver path), the Go keys and `.bazelbsp/gopackagesdriver.sh` on *Configure Go* or *Apply Recommended IDE Settings*, other `.openidea/settings.toml` changes, new BUILD files, project view edits |
| `project.structure` | high | after every sync, gives OpenIDEA's **Project Structure** the Bazel model (API 1.24): source, test and resource folders (generated sources in `.bazelbsp/gensrc` included), excluded folders (`bazel-*`, the plugin's `.bazelbsp/` internals, the project view's exclusions), Bazel's jars with their source jars as libraries (*External Libraries*), and one module per classpath world with its Java level, JDK (only one the IDE lists) and dependencies. OpenIDEA keeps it in memory only, never writes it to `.openidea/settings.toml`, merges it under your own Project Structure (your marks and libraries win) and removes it when the plugin is disabled or uninstalled. The checker rates it high because libraries reach the run classpath. Without it the generated language-server files below remain the only model |
| `build.read` | low | OpenIDEA describes this permission as "Read the project's resolved Maven and Gradle dependencies": it unlocks the whole `build.*` read API. The plugin uses exactly one call of it, `build.sdks("jdk")`, to list the JDKs OpenIDEA knows (no Maven or Gradle project, dependency or other part of the build model is read), so that Project Structure gives each module a JDK the IDE lists with the major version of Bazel's Java toolchain (the project's active one first) when the toolchain's own JDK (`remotejdk25_…`) is not one of them. Without it that module JDK is left to the IDE |
| `fs.read:~/.cache/bazel` | high | reads (never writes) sync results, test reports and compiler messages from Bazel's default output directory on Linux (`~` is the home directory where the plugin runs: the Linux side for a WSL or SSH project), or on macOS with `--output_user_root` there. Not needed with gleisdreieck-daemon, which reads any output base itself |
| `fs.read:/private/var/tmp` | high | **macOS only** (grants nothing on Linux or Windows): the same, for Bazel's default output directory on macOS (`/private/var/tmp/_bazel_$USER`). Not needed with gleisdreieck-daemon. Declared again since 0.2.0: 0.1.6 had dropped it because OpenIDEA 0.1.60 and older reject an absolute POSIX path in a manifest on Windows; 0.2.0 requires OpenIDEA 0.1.61, which accepts it |
| `lsp:jdtls` | high | asks the Java language server to reload the generated `.classpath` after a sync (`java/projectConfigurationUpdate`), and checks whether it is running when you open a Java file |
| `lsp:kotlin-lsp` | high | asks kotlin-lsp to re-read the generated `workspace.json` after the first sync (`intellij/reloadWorkspace`), and checks whether it is running when you open a Kotlin file |
| `lsp:java-analyzer` | high | **status check only**: sends java-analyzer (the Java server of recent OpenIDEA builds) one notification no server implements (`gleisdreieck/probe`); "not found" means it is not running. Used by *Bazel: Language Support Status*, the self-check and the "server not running" notice. No request that reads or changes files. Optional because java-analyzer re-reads `java-analyzer.toml` by itself: without the grant everything works, the status says "unknown" |
| `lsp:gopls` | high | **status check only**, the same `gleisdreieck/probe` notification to gopls: tells you when gopls started before the Go packages driver existed (then it needs one restart) and fills the self-check's server list. No request that reads or changes files. Optional: Go works without it, you only miss that notice |
| `run.output`, `clipboard`, `editor.read` | medium / medium / low | compiler errors printed in the Run window become editor problems; Copy Target Label and Copy Self-Check Report; the target under the caret |

The checker rates every `lsp:` grant high because a granted plugin could send any request to that server, which reads
and changes the project's files; this plugin sends only the messages named above.

It asks for no `network:` permission and sends nothing anywhere; Bazel itself may download dependencies as your
workspace configures it. *Copy Self-Check Report* puts a report on the clipboard for you to paste into a bug report;
it is built only from fixed check names, status codes, counts, tool versions and hashed paths, never from diagnostics
or module, symbol, target or file names (those stay in the local *Open report*). Paths are hashed with a random key
kept in the daemon's state directory (never in the report), so a guessed path cannot be confirmed from its hash. It
copies only a report whose first line marks the current shareable format; an older report (0.1.4's had names) is
refused, and the daemon deletes it when the project opens or syncs.

### What the daemon update downloads

While plugin and daemon must have the same version (protocol 0.x), a mismatch is shown as a warning naming both
versions; the in-IDE engine is used meanwhile. When the daemon is older, setting `daemonUpdate` decides: `ask`
(default: *Update now*, *Always update automatically* — remembered in the plugin's storage —, *Not now*), `auto`
(update without asking, then "daemon updated 0.2.1 → 0.2.2") or `never` (only the warning, with the command to copy;
`never` also overrides an earlier *Always*). *Bazel: Update Daemon* runs it on demand.

The plugin itself downloads nothing: it runs the approved launcher with `self-update --to <the plugin's version>` and
never passes a URL, a hash or a file. The daemon engine then downloads, with the system `curl` (your proxy variables
apply), from the fixed address `https://github.com/siriusfreak/gleisdreieck/releases/download/daemon-v<version>/` the
release tarball for your platform, `SHA256SUMS` and `SHA256SUMS.sig`; it installs only if `SHA256SUMS.sig` is a valid
Ed25519 signature by the gleisdreieck daemon release key compiled into the engine
([`packaging/daemon-release-key.pub`](packaging/daemon-release-key.pub)) and the tarball's SHA-256 is the one listed.
It refuses a lower version, a directory writable by other users, and any install it does not own: Homebrew and cargo
installs are never changed (the notification shows `brew upgrade siriusfreak/tap/gleisdreieck-daemon` or the cargo
command), and it never replaces the launcher OpenIDEA pinned (a release with a new launcher says to re-run install.sh).
It replaces `gleisdreieckd` (and its own `gopackagesdriver` shim) next to the launcher atomically; running daemons
switch to it when idle, without interrupting a sync. Each run is logged to `~/.cache/gleisdreieck/self-update.log`.
Daemons 0.2.0 and 0.2.1 cannot update themselves: the notification then offers the one-time command
`curl -fsSL https://github.com/siriusfreak/gleisdreieck/releases/download/daemon-v<version>/install.sh | sh -s -- --version <version>`.

### Files it writes

With `project.write` granted (in-IDE engine and gleisdreieck-daemon alike, unless noted):

| File | When | Your own content |
|---|---|---|
| `.bazelbsp/` (IntelliJ aspect, the companion aspect `gd/` (generated sources and, since 0.2.2, library compile jars), `flags`, `project-structure.json` (the Project Structure handed to OpenIDEA with `project.structure`), `model-files.json` (the ownership records of the language-server files below); with the daemon also `gopackagesdriver.sh`, `go-packages`, `gensrc/` and `self-check.md`/`.txt`, while the in-IDE engine writes `gopackagesdriver.sh` on *Configure Go* or *Apply Recommended IDE Settings* (Go workspace) and keeps it current afterwards; the driver script itself writes `gopackagesdriver.log`/`.state`) | every sync (self-check reports: when you run it) | the directory is the plugin's own |
| `.bazelbsp/.bazelproject` | first sync, only when no project view exists | an existing `.bazelproject`, `projectview.bazelproject` or `.bazelbsp/.bazelproject` is used, not changed |
| `.project`, `.classpath`, `.settings/org.eclipse.jdt.core.prefs`, `java-analyzer.toml`, `workspace.json`, `pyrightconfig.json` | every sync, for the languages present | **ownership rule** (in-IDE engine and daemon alike): written when absent; when exactly what the plugin last wrote (its hash is recorded in the plugin's storage, the daemon's state and `.bazelbsp/model-files.json`, which both engines read, so switching engines keeps the record); or, only when no record exists at all, when it carries the plugin's full `generated by gleisdreieck (Bazel sync) - do not edit` mark (`workspace.json` has no comments: when it has the shape of the plugin's file). **A file you edited after the plugin wrote it is kept** by every sync, and the Bazel log, a notification and the self-check (`user_edited`) say so; to hand it back, delete it or run *Bazel: Regenerate Language Server Files*. A file with neither a record nor the mark is yours and never replaced (*Regenerate* only merges the project paths into a `pyrightconfig.json` of yours, keeping your keys) |
| `.openidea/settings.toml`: `[languages.go.modules.env] GOPACKAGESDRIVER` = `<root>/.bazelbsp/gopackagesdriver.sh`, `GOROOT` = the Bazel Go SDK, `[languageServers.gopls.settings] directoryFilters` += `-bazel-bin`, `-bazel-out`, `-bazel-testlogs`, `-bazel-<workspace>`, `-.bazelbsp` and the project view's excluded directories | **automatically**: a sync of a Go workspace with gleisdreieck-daemon, when gopls would not find the daemon's `gopackagesdriver` shim (another program of that name comes first on `PATH`, or the shim could not be installed) and no `GOPACKAGESDRIVER` is configured. The "reopen the project once" notice is shown the first time only; if you delete the keys, the next such sync writes them again **without a notice** (to keep them out, set `GOPACKAGESDRIVER = "off"` or a driver of your own there, or do not grant `project.write`). Also when you click *Configure Go*, and as part of *Apply Recommended IDE Settings* (after you confirm the shown diff) | a `GOPACKAGESDRIVER` or `GOROOT` of your own (in `[languages.go.modules.env]` or `[languageServers.gopls.env]`) is never overwritten; `directoryFilters` entries are only appended; other keys and comments are kept; an unparsable file is not touched |
| `.openidea/settings.toml`: `projectStructure.excluded`, `languages.java.jdk`, `languages.python.interpreter`, `languages.pluginFormatters.starlark`, and in a Go workspace the Go keys of the row above (the in-IDE engine also writes `.bazelbsp/gopackagesdriver.sh` and runs `chmod 755` on it with `process:chmod`) | only when you click *Apply Recommended IDE Settings* and confirm the shown diff | arrays are merged, other keys and comments kept; a `GOPACKAGESDRIVER` or `GOROOT` of your own is kept |
| `.gitignore` | only when you click *Add Generated Files to .gitignore* or *Stop Ignoring Language Server Files in .gitignore* | appends a marked block (`/.bazelbsp/`, `/bazel-ide-out/`, `/workspace.json`, and `/.openidea/settings.toml` when that file holds this machine's absolute driver path) / un-ignore lines |
| an empty `BUILD.bazel`; the project view | only when you click *New Bazel Package…*, *Add to / Exclude from Project View Directories*, or *Open Project View File* (creates `.bazelbsp/.bazelproject` when none exists) | the project view is edited in place, refused while it has unsaved changes |

Outside the project, gleisdreieck-daemon (a separate program you install; not covered by the plugin's grants) installs
its `gopackagesdriver` shim into `~/.local/bin` after a Go sync when gopls would find no `gopackagesdriver` at all, or
refreshes an older copy of its own shim; it never replaces another program of that name.

The design is [`docs/DESIGN.md`](docs/DESIGN.md) (normative); research notes are in [`docs/research/`](docs/research/).

## Layout

| Path | What |
|---|---|
| `crates/gd-*` | SDK-free logic crates (native + `wasm32-wasip2`), see DESIGN §2.4 |
| `plugin/` | the plugin package directory and the cdylib crate `gleisdreieck` (glue only, DESIGN §3) |
| `tools/gd-cli` | native host shim driving real Bazel (e2e, recording) |
| `tools/xtask` | developer tasks: `gen-builtins`, `gen-flags`, `gen-pv-docs`, `check-third-party` |
| `third_party/` | vendored intellij-aspect and hirschgarten inputs, each with `PROVENANCE.md` |
| `vendor/openidea-plugin` | the vendored OpenIDEA plugin SDK (own workspace) |
| `fixtures/` | Bazel workspaces, editor samples and recorded Bazel outputs |

## Building and checking

```sh
source scripts/env.sh            # pinned Rust 1.100.0 with wasm32-wasip2 (the ~/.cargo/bin proxies are broken here)
scripts/check.sh --all           # fmt, clippy (native + wasm), tests, xtask check-third-party
scripts/check.sh gd-core         # the same for one or more packages
scripts/build-plugin.sh          # release wasm → plugin/dist/plugin.wasm (+ size report, budget 12 MiB)
scripts/perf.sh [crate]          # #[ignore]d perf_* timing tests in release mode
cargo run -p xtask -- --help
```

All scripts source `scripts/env.sh` themselves and pass extra cargo flags from `CARGO_FLAGS` (e.g.
`CARGO_FLAGS=--offline`).

## License

Apache-2.0 (`LICENSE`); third-party attributions in `NOTICE`.
