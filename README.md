# gleisdreieck

Bazel for [OpenIDEA](https://github.com/l0ng-ai/openidea): a Rust/WASM port of JetBrains'
[hirschgarten](https://github.com/JetBrains/hirschgarten) Bazel plugin — project sync with the IntelliJ aspect,
targets tool window, run/test/debug with a test tree, gutters, build problems, and Starlark / `.bazelproject` /
`.bazelrc` / `.bazelversion` editing. Plugin id `gleisdreieck.bazel`, plugin API 1.21.

> **Status: 0.1.0, first release.** Works on **OpenIDEA 0.1.58 or later (stable)**, plugin API 1.21. Install it from
> Settings › Plugins › Available (publisher `gleisdreieck`) or from the `.oiplugin` of a
> [GitHub release](https://github.com/siriusfreak/gleisdreieck/releases). Features that need changes in OpenIDEA itself
> are tracked upstream ([`docs/UPSTREAM.md`](docs/UPSTREAM.md)).

**Using it:** [`docs/user-guide.md`](docs/user-guide.md) (install, permissions, `.bazelproject`, sync, run/test/debug,
large repositories, known limitations). The optional daemon for very large repositories:
[`docs/daemon-install.md`](docs/daemon-install.md). Changes: [`CHANGELOG.md`](CHANGELOG.md).

## What it does and why it asks for each permission

The plugin imports a Bazel workspace into OpenIDEA and runs Bazel for you. It asks only for `project.read`, `events`
and `storage` up front; everything else is optional and asked for when a feature needs it:

| Permission | Risk | Why |
|---|---|---|
| `process:bazel`, `process:bazelisk` | high | runs Bazel (`info`, `query`, `mod`, `build`, `test`, `run`) for sync, builds and run configurations; sync starts Bazel in the project, which applies its `.bazelrc` and runs repository rules |
| `process:buildifier` | high | formats BUILD, `.bzl` and `MODULE.bazel` files with buildifier |
| `process:gleisdreieck-daemon` | high | starts the optional [gleisdreieck-daemon](docs/daemon-install.md) for the workspace when it is not running |
| `ipc:~/.cache/gleisdreieck/run/*`, `ipc:$XDG_RUNTIME_DIR/gleisdreieck/*` | high | talks to gleisdreieck-daemon over its private Unix socket (no network) |
| `project.write` | high | writes the IntelliJ aspect into `.bazelbsp/`, the default project view and the Java/Python language-server files (`.project`, `.classpath`, `pyrightconfig.json`); other files only when you click an action |
| `fs.read:/private/var/tmp`, `fs.read:~/.cache/bazel` | high | reads (never writes) sync results, test reports and compiler messages from Bazel's default output directory (macOS, Linux) |
| `lsp:jdtls` | high | asks the Java language server to reload the generated `.classpath` after a sync |
| `run.output`, `clipboard`, `editor.read` | medium / low | compiler errors printed in the Run window become editor problems; Copy Label; the target under the caret |

It asks for no `network:` permission and sends nothing anywhere; Bazel itself may download dependencies as your
workspace configures it.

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
