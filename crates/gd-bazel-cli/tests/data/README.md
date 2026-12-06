# gd-bazel-cli test data

- `recorded/bazel-<ver>/<ws>/` — verbatim copies of WP12a recordings from `fixtures/recorded/bazel-<ver>/<ws>/`
  (`scripts/record-fixtures.sh`, normalised host paths; see that directory's `MANIFEST.md`). `argv.json` lists the
  `argv` and `exit` of every transcript in `transcripts/` (extracted, nothing else changed). Copied so that the
  parser tests do not depend on the fixture tree; `tests/recorded.rs` additionally sweeps `fixtures/recorded` when present.
- `hand/` — samples for shapes the recordings lack:
  - real Bazel output captured by WP6 (Bazel 8.2.0 unless noted; paths replaced by `$WORKSPACE`, `$OUTPUT_BASE`, …):
    `query-types.ndjson` (BOOLEAN/INTEGER/OUTPUT_LIST/STRING_DICT attributes, source/generated files, `select()`
    flattening, with and without `--consistent_labels`), `label_kind.txt`, `labels.txt`, `workspace_external.ndjson`
    (`query //external:*` with `--enable_workspace`, reduced to 9 lines), `show_repo-local-8.2.0.txt` and
    `mod_graph-local-override-8.2.0.json` (`local_path_override`), `semantics-8.2.0-flags.txt` (`--noenable_bzlmod
    --enable_workspace --incompatible_autoload_externally=… --incompatible_disallow_empty_glob=false
    --incompatible_disable_autoloads_in_main_repo`), `semantics-9.3.3-types.txt` (9.3.3,
    `--experimental_starlark_types_allowed_paths=//foo,//bar`), `info-partial.txt` (stdout of an `info` that crashed
    after printing `release`);
  - hand-written in Bazel's formats: `show_repo-hand.{txt,ndjson}` (git_repository, multi-line `urls`,
    `new_local_repository`, error stanza, malformed lines), `mod_graph-7.4.1-hand.json` (no `apparentName`, key-only dep).
