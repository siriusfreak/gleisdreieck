# Recorded aspect infos (test inputs of `tests/reduce_golden.rs`)

A curated copy of `fixtures/recorded/bazel-8.2.0/{ws-multilang,ws-minimal}/infos/*.json` (WP12a stage-1 recording,
Bazel 8.2.0, vendored intellij-aspect with the D9 JSON patch; files keep the aspect's `<hash>.<name>` basename), so that
the per-language `reduce` goldens in `../reduce-golden/` do not depend on the uncommitted recording. Our own fixture
workspaces' output: no third-party content. Re-copy from the recording when it is re-recorded and run
`UPDATE_GOLDEN=1 cargo test -p gd-sync --test reduce_golden`.
