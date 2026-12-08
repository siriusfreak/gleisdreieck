# fixtures/recorded — index (WP12a stage 1)

Real outputs of Bazel on the fixture workspaces, in the layout of DESIGN.md §6.7. Every directory
`bazel-<ver>/<ws>/` has its own generated `MANIFEST.md` with the exact argv, exit code, duration and outputs of
every command and the normalisation applied (`$EXEC_ROOT`, `$OUTPUT_BASE`, `$OUTPUT_USER_ROOT`, `$DATA`,
`$WORKSPACE`, `$HOME`, `$DARWIN_USER_DIR`, host name `gd-host`, user `gd-user`). Verdicts on the unverified
assumptions: `VERIFICATION.md`. Bazel 6.x was never used (D11; the recorder refuses it).

Regenerate (≈ 2 min with warm caches, network for ws-multilang on a cold cache):
```
scripts/record-fixtures.sh                                                    # 8.2.0, full profile, both workspaces
scripts/record-fixtures.sh --keep-going --profile core --versions 7.5.0,9.3.3   # optional versions
scripts/record-fixtures.sh --check        # validate this tree (schema, writes, release ≥ 7, no host paths, ≤ 5 MiB)
scripts/record-fixtures.sh --self-test    # capture helper and normalisation, no Bazel
```
Recorded on macOS 26 arm64 (Darwin 27.2.0) with bazelisk; total size of `fixtures/recorded/` ≈ 2.7 MB (≤ 5 MiB);
nothing had to be trimmed (largest file: `bazel-8.2.0/ws-multilang/bep-sync.json`, 113 KB).

| Directory | Profile | Contents |
|---|---|---|
| `bazel-8.2.0/ws-minimal/` | full | sync sequence (6 transcripts), query/mod samples, build, build error, 8 test variants, 3 run scripts (22 transcripts) |
| `bazel-8.2.0/ws-multilang/` | full | sync sequence (7), query/mod samples, build, compiler errors, 8 test variants, 9 `run --script_path` calls incl. one rejected sharded test (29 transcripts) |
| `bazel-7.5.0/ws-minimal/`, `bazel-7.5.0/ws-multilang/` | core | sync sequence + query/mod samples (canonical repo names with `~`); `show_repo-all.txt` is **empty**: the batch names WORKSPACE-suffix repos from `dump_repo_mapping` and 7.5.0 rejects it with exit 2 (VERIFICATION.md) |
| `bazel-9.3.3/ws-minimal/` | core | sync sequence + query/mod samples incl. `show_repo*.ndjson` (`--output=streamed_jsonproto`) |
| `bazel-9.3.3/ws-multilang/` | core | **failing** sync: the fixture's rule versions (pinned for 8.2.0) do not load on 9.x (rules_kotlin 2.1.3 `JavaPluginInfo`, rules_go 0.54.1 `CcInfo`); partial quick-sync query (exit 3), `show_repo.ndjson` of the rule-set repos, a sync BEP with exit 1 and no info files |

## Files referenced by the acceptance criteria of other packages

Paths below are relative to `fixtures/recorded/`; `B8` = `bazel-8.2.0`, `MIN` = `ws-minimal`, `ML` = `ws-multilang`.

| Package / criterion | Files |
|---|---|
| WP6 info/semantics parsing (8.2.0; 7.x/9.x) | `bazel-{7.5.0,8.2.0,9.3.3}/{MIN,ML}/info.txt`, `…/semantics.txt` |
| WP6 `dump_repo_mapping` multi-line zip | `B8/{MIN,ML}/dump_repo_mapping-multi.txt` (requests in the MANIFEST argv: `"" bazel_tools googletest+ local_config_platform`), single: `…/dump_repo_mapping.txt` |
| Daemon T1 package list of an external repository (apparent vs canonical names) | `bazel-{7.5.0,8.2.0,9.3.3}/ML/package_list-rules_java.txt` (no `--consistent_labels`: `@rules_java//pkg` on every version), `…/package_list-rules_java-consistent.txt` (`@@rules_java~//pkg` on 7.5.0, `@@rules_java+//pkg` on 8.2.0/9.3.3), main repository `…/package_list-main-consistent.txt` (`@@//pkg`); captured by hand on 2026-12-08, recorded as the last ws-multilang transcripts by the script from then on |
| WP6 show_repo text + JSON | text: `B8/ML/show_repo.txt` (http_archive rule sets), `B8/{MIN,ML}/show_repo-all.txt` (local `bazel_tools`, extension repos); JSON: `bazel-9.3.3/ML/show_repo.ndjson` (rule sets), `bazel-9.3.3/ML/show_repo-all.ndjson` (http_archive, extension repos); `bazel-9.3.3/MIN/show_repo-all.ndjson` is **empty**: 9.3.3 prints nothing in JSON for the builtin `@@bazel_tools` (its text form has a stanza) |
| WP6 mod graph direct deps | `B8/ML/mod_graph.json`, `bazel-7.5.0/ML/mod_graph.json` (all have `apparentName`; the ≤ 7.4.1 case without it stays a hand sample — 7.4 is unsupported, D11) |
| WP6 streamed_jsonproto query lines | `bazel-*/*/query.ndjson` (expression: `query-expr.txt`); first quick sync with `Skipping '//.bazelbsp/...'` + exit 3: `B8/{MIN,ML}/transcripts/03-query.json` |
| WP6/WP11 options probe | `B8/{MIN,ML}/bep-probe.json` (`optionsParsed.cmdLine`) |
| WP7 recorded BEP | `B8/*/bep-*.json` (probe, sync, build, build-error, test-<variant>) |
| WP7 multi-level named sets | `B8/ML/bep-sync.json` (49 named sets, 29 with child `fileSets`; target + aspect `targetCompleted`) |
| WP7 `test_xml_locations` sharded + `--runs_per_test` | `B8/MIN/bep-test-custom-sharded.json` (2 shards × 2 runs), flaky attempts: `B8/MIN/bep-test-custom-flaky.json`, sharded gtest: `B8/ML/bep-test-cpp-sharded.json` |
| WP7 `failure_notes` (SKIPPED ignored) | `B8/MIN/bep-test-custom-skipped.json` (`aborted.reason = SKIPPED`), failed actions: `B8/{MIN,ML}/bep-build-error.json` |
| WP7 compiler parsers (javac, kotlinc, clang, go) | `B8/ML/build-error.txt` (merged console), `B8/ML/bep-build-error.json` (`actionCompleted.stderr`); compiler-style genrule error: `B8/MIN/build-error.txt` (gcc and rustc samples stay hand-written: no gcc/rustc toolchain in the fixtures) |
| WP7 console classification sharded/flaky/failed-to-build/timeout/skipped/cached | `B8/MIN/test-output/custom-{sharded,flaky,failed-to-build,timeout,skipped,cached,all}.txt`, `B8/ML/test-output/cpp-{sharded,failed-to-build}.txt` |
| WP7 JUnit parser: Bazel JUnit4, rules_go, pytest xunit1, gtest | `B8/ML/testlogs/java/…/test.xml`, `testlogs/{go,go-testv}/…`, `testlogs/python/python/pytest_test/test.xml`, `testlogs/{cpp,cpp-sharded}/…`; Bazel's generic XML: `testlogs/python/python/{test,failing_test}/test.xml`, `B8/MIN/testlogs/**` |
| WP8b info parsing per language, label in two configurations | `B8/ML/infos/*.json` (Java/Kotlin/Python/Go/C++, jvm_import with source jars), `B8/MIN/infos/*.json`; same label in two configurations: `B8/MIN/infos/{1872231567,75280208}.stamp.json` (`00000f1`/`00000f2`), `B8/ML/infos/1978985020.optional_current_cc_toolchain{,@darwin_arm64-fastbuild}.json` (same `00000f1`, two output directories) |
| WP10 parser on recorded transcripts incl. sharded and flaky | `B8/*/test-output/*.txt` with the matching `testlogs/<variant>/` and `transcripts/NN-test.json` (stream-separated chunks) |
| WP10 U-15 caveats, `lang_env(Go)` | `B8/ML/test-output/{java,go,go-testv,python}.txt` |
| WP10 `--script_path` parser (binary and test) | `B8/MIN/run-scripts/{tools-hello,tools-stamp,tests-pass_test}.sh`, `B8/ML/run-scripts/{java,kotlin,python,go,cpp}-*.sh` |
| WP11 FakeIo transcripts (full sync, failures) | `B8/MIN/transcripts/01…06`, `B8/ML/transcripts/01…07`, fatal sync failure: `bazel-9.3.3/ML/transcripts/07-build.json`, build with compiler errors: `B8/ML/transcripts/12-build.json` |
