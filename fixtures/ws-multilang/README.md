# ws-multilang

Multi-language Bazel fixture workspace (DESIGN.md §2.1, §5.2 WP12a), adapted from JetBrains hirschgarten
`integrationTests/testProjects/simpleMultiLanguageTest` (Apache-2.0; see `PROVENANCE.md`). `.bazelversion` pins
8.2.0 (D11). Unlike ws-minimal it needs the network on a cold cache (BCR modules, Maven, PyPI, Go SDK, JDK, Kotlin
compiler) and ≈ 2–3 GB of disk under the output user root (`scripts/e2e.sh` / `scripts/record-fixtures.sh` use
`--output_user_root=/tmp/gd-e2e-bazel` via `.e2e.bazelrc`).

| Package | Targets |
|---|---|
| `java/` | `java_library` `library` (guava from Maven, with source jars), `java_binary` `binary`, `java_test` `test` (JUnit4, passing; nested test class) and `failing_test` (one failing case); sources below the `java/` source root (`com.example.multilang`) |
| `kotlin/` | `kt_jvm_library`, `kt_jvm_binary`, `kt_jvm_test` `test` (JUnit4, backtick names, one failing case) |
| `python/` | `py_library`, `py_binary`, `py_test` `test` (unittest -v), `failing_test`, `pytest_test` (pip dependency pytest, xunit1 XML into `$XML_OUTPUT_FILE`); `libs/my_lib{,2}` (`imports = ["../"]`), generated-code rules (`generated/`, `rules/rules.bzl`) and `main/` (pip dependency `packaging`) from HG |
| `go/` | `go_library` (`importpath`), `go_binary`, `go_test` `test` (subtests incl. `big one`) and `failing_test` |
| `cpp/` | `cc_library`, `cc_binary`, `cc_test` `test` (googletest TEST/TEST_F/TEST_P/TYPED_TEST, `shard_count = 2`) and `failing_test` |
| `broken/` | deliberately broken `manual` targets (javac, kotlinc, clang incl. a `#warning`, go compile errors; a `cc_test` that fails to build), excluded by `.bazelproject`; only for build-error recordings |

`bazel test //...` exits 3 on purpose (each language has a failing case). Recordings: `fixtures/recorded/bazel-<ver>/ws-multilang/`.
