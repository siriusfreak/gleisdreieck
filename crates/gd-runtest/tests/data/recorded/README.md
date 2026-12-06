# Recorded test transcripts (copy)

Copied unchanged from `fixtures/recorded/bazel-8.2.0/{ws-minimal,ws-multilang}/` (WP12a stage-1 recordings,
Bazel 8.2.0, see `fixtures/recorded/MANIFEST.md` for argv, exit codes and normalisation): `test-output/*.txt`
(merged console of `bazel test --test_output=all`), `testlogs/<variant>/**/test.xml`, `transcripts/NN-test.json`
(stream-separated chunks) and `run-scripts/*.sh` (`bazel run --script_path`). Kept here so the gd-runtest tests do
not depend on the uncommitted fixture tree; `tests/recorded.rs` also sweeps `fixtures/recorded/` when present.
