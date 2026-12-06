# ws-minimal

Offline Bazel workspace (no `bazel_dep`) used by the aspect smoke test (`scripts/aspect-smoke.sh`), the WP0.5 spikes
(`fixtures/recorded/VERIFICATION.md`) and later e2e/recording. `.bazelversion` pins 8.2.0 (DESIGN.md D11).
v0 written by WP0.5; owned and completed by WP12a.

Contents: `config_setting` + `select`, custom rule `greeting` and macro `greeting_set` (`defs.bzl`), `filegroup`,
`alias`, `genrule` with a `tools` dep, executable custom test rule `script_test` (passing, failing/manual, sharded,
flaky, `no-ide`), `test_suite`.
