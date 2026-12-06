# gleisdreieck

Bazel for [OpenIDEA](https://github.com/l0ng-ai/openidea): a Rust/WASM port of JetBrains'
[hirschgarten](https://github.com/JetBrains/hirschgarten) Bazel plugin — project sync with the IntelliJ aspect,
targets tool window, run/test/debug with a test tree, gutters, build problems, and Starlark / `.bazelproject` /
`.bazelrc` / `.bazelversion` editing. Plugin id `gleisdreieck.bazel`, plugin API 1.21.

> **Status: work in progress (preview).** The plugin targets OpenIDEA plugin API 1.21, i.e. OpenIDEA ≥ 0.1.58
> (currently the nightly channel). It has not been released to the plugin marketplace yet. Features that need changes
> in OpenIDEA itself are tracked upstream (DESIGN §1.4).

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
