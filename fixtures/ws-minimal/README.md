# ws-minimal

Offline Bazel workspace (no `bazel_dep`) used by the aspect smoke test (`scripts/aspect-smoke.sh`), the WP0.5 spikes
(`fixtures/recorded/VERIFICATION.md`), the stage-1 recordings (`scripts/record-fixtures.sh`) and e2e. `.bazelversion`
pins 8.2.0 (DESIGN.md D11). v0 written by WP0.5; completed by WP12a. "Offline" = builds with
`--repository_disable_download` once the repository cache holds Bazel's implicit modules.

| Package | Targets |
|---|---|
| `//` | `config_setting` `is_opt` + `select`, custom non-executable rule `greeting` (`defs.bzl`), `filegroup` `all_docs`, `alias` `upper`, `constraint_setting`/`constraint_value` `feature_unavailable` (no platform has it) |
| `lib/` | `genrule` `upper` with a `tools` dep, `filegroup` `words`, `greeting`, macro `greeting_set` (two greetings + filegroup) |
| `tools/` | executable `genrule` `stamp`, executable custom rule `script_binary` `hello` (run configs, `bazel run --script_path`) |
| `tests/` | executable custom test rule `script_test` (writes a bash script): `pass_test`, `fail_test` (manual), `sharded_test` (`shard_count = 2`), `flaky_test` (fails every other attempt, `flaky = True`, `local`), `noide_test` (`no-ide`), `timeout_test` (manual, sleeps 30 s: TIMEOUT with `--test_timeout=2`), `skipped_test` (incompatible: SKIPPED), `broken_dep_test` (manual, FAILED TO BUILD); `test_suite` `all_tests` |
| `broken/` | `manual` genrules failing with a compiler-style `file:line:col: error:` message, and one depending on it |

`flaky_test` keeps its state in `/tmp/gd-ws-minimal-flaky.marker` (delete it for a deterministic first failure).
