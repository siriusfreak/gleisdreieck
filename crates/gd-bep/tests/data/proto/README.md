# WP29 fixtures: binary and JSON BEP of the same invocation

Owner: WP29. Recorded by `crates/gd-bazel-cli/tests/data/proto/record.sh` (do not edit by hand). Each
`bazel-<v>/<run>.{json,bin}` pair comes from ONE Bazel invocation with both `--build_event_json_file` and
`--build_event_binary_file` on `fixtures/ws-minimal` (Bazel 7.5.0, 8.2.0, 9.3.3); `MANIFEST.txt` lists argv and exit
code. Runs: `build-all`, `build-error`, `test` (pass + fail), `test-cached`, `test-sharded` (`--runs_per_test=2`),
`test-flaky`, `test-timeout`, `sync` (intellij aspect, `intellij-info`). Host and login names are replaced by
`gd-host`/`gd-user` in both forms. The two files hold the same events in a different interleaving (separate
transports), so tests compare them as multisets.
