# gd-bep test data

Recorded with Bazel **8.2.0** (bazelisk, `--output_user_root=/tmp/gd-e2e-bazel`) on macOS arm64, 2026-12-06, by WP7,
unless noted. Workspaces: a copy of the materialised aspect-smoke `fixtures/ws-minimal` plus a scratch package
`broken/` (failing genrules, a dependency on a missing package, two `script_test`s depending on them), and copies of
the WP0.5 scratch workspaces `ws-java` (rules_java 8.11.0, JUnit4) and `ws-langs` (rules_cc + googletest 1.17.0,
rules_go 0.54.1, rules_python 1.4.1) with injected compile errors.

## Normalisation

- `<output_user_root>/<md5>/execroot/_main` → `/OB/execroot/_main`, other output-base paths → `/OB`;
  workspace paths → `/WS`; BEP file paths of the recording → `/DATA/`.
- BEP: `--client_env=…` options removed from `optionsParsed`/`structuredCommandLine`, `BUILD_HOST`/`BUILD_USER`
  values and host names replaced (`host`, `user`), `/Users/<name>` → `/HOME`. JSON re-serialised compactly, one
  event per line (field order and values otherwise unchanged).

## Files

| File | Command (all with `--curses=no --color=no --build_event_json_file=…`) |
|---|---|
| `bep/bep-sync.json` | `build --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect --output_groups=intellij-info,intellij-resolve-java --keep_going //lib/... //tests/... //tools/... //:all` |
| `bep/bep-build-fail.json`, `console/build-fail.txt` | `build --keep_going //broken/... //lib:upper` (exit 1) |
| `bep/bep-build-noanalyze.json` | `build //broken:missing_dep //lib:upper //tools:all` (analysis failure, no keep_going) |
| `bep/bep-build-nobuild.json` | `build //broken:compile_err //broken:depends_on_failure //lib:upper //broken:silent_fail` (INCOMPLETE aborts) |
| `bep/bep-test-all.json`, `console/test-all.txt` | `test --test_output=all --runs_per_test=2 --nocache_test_results //tests:sharded_test //tests:flaky_test //tests:fail_test //tests:pass_test` |
| `bep/bep-test-ftb.json`, `console/test-ftb.txt` | `test --keep_going --test_output=errors //broken:needs_broken_test //broken:analysis_broken_test //tests:pass_test` |
| `console/test.txt` | `test --keep_going --test_output=errors --runs_per_test=2 //tests:{sharded,flaky,fail,pass}_test` |
| `bep/bep-test-flaky.json` | WP0.5 U-15: `test --test_output=all //tests:pass_test //tests:fail_test //tests:sharded_test //tests:flaky_test` |
| `bep/bep-probe.json` | WP0.5 U-22: `build --nobuild` options probe (`user.bazelrc` sets `--build_tag_filters=-slow`) |
| `bep/bep-java-test.json`, `console/java-test.txt` | ws-java: `test --test_output=all //:CalcTest //:FailingTest` |
| `bep/bep-java-compile.json`, `console/java-compile.txt`, `compiler/javac-bazel.txt` | ws-java with errors in `Calc.java`: `build --keep_going --javacopt=-Xlint:unchecked //:calc`; the `.txt` is the action's stderr file |
| `bep/bep-langs-test.json`, `console/langs-test.txt` | ws-langs: `test --test_output=all --test_env=GO_TEST_WRAP_TESTV=1 //...` |
| `bep/bep-langs-compile.json`, `console/langs-compile.txt`, `compiler/{clang,go}-bazel.txt` | ws-langs with `ccerr/bad.cc` and `goerr/bad.go`: `build --keep_going //ccerr:bad //goerr:bad`; the `.txt` files are the actions' stderr files (clang output keeps its ANSI colours) |
| `junit/bazel-junit4*.xml` | `test.xml` of `//:FailingTest` / `//:CalcTest` (Bazel JUnit4 runner) |
| `junit/rules_go.xml`, `junit/gtest.xml`, `junit/bazel-fallback-py.xml` | `test.xml` of `//go:calc_test`, `//cc:calc_test`, `//py:calc_test` (unittest → Bazel-generated) |
| `junit/bazel-fallback-sh.xml` | `test.xml` of `//tests:fail_test` run 1 (Bazel-generated for a script test) |

Hand-written in the respective tool's format: `compiler/{gcc,kotlinc,rustc,scalac,javac-runner}.txt`,
`junit/pytest-xunit1.xml`. `compiler/*.expected.json` and `tests/golden/**` are goldens
(`UPDATE_GOLDEN=1 cargo test -p gd-bep` rewrites them).
