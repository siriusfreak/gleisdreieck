# PROVENANCE — fixtures/ws-multilang

Adapted from **JetBrains hirschgarten** (https://github.com/JetBrains/hirschgarten), Apache-2.0,
"Copyright JetBrains s.r.o. and contributors", commit `4ca16fd596039bd219c4b000f22984a6ba64b612`, directory
`integrationTests/testProjects/simpleMultiLanguageTest/` (DESIGN.md §7, NOTICE item 3; license text: root `LICENSE`,
`third_party/hirschgarten/LICENSE`). `python/rules/rules.bzl` additionally carries its original
"Copyright 2024 The Bazel Authors" Apache-2.0 header (copied verbatim).

Changes by gleisdreieck contributors, 2026 (Apache-2.0 §4(b)):
- `MODULE.bazel`: rule versions chosen for Bazel 8.2.0 (rules_java 8.11.0, rules_kotlin 2.1.3, rules_python 1.4.1,
  rules_go 0.54.1, rules_cc 0.1.1, platforms 0.0.11), added rules_jvm_external 6.7 (guava 32.0.1-jre + junit 4.13.2
  with source jars), googletest 1.17.0, Python 3.12 toolchain and Go SDK 1.24.5; removed the `requests`
  `http_archive` and the zig `hermetic_cc_toolchain` (local auto-configured C++ toolchain instead); pip lock reduced
  to pytest and its pure-Python dependencies plus `packaging`.
- `.bazelrc`: zig toolchain lines removed, `.e2e.bazelrc` import added. `.bazelproject`: `-broken` excluded.
- Java sources moved below the `java/` source root into package `com.example.multilang` (HG used `package java;`,
  which cannot run) with real code and JUnit4 tests; Kotlin/Go/C++ files given real code, packages and tests;
  `python/lib.py`, `python/test.py`, `python/main/*`, `python/BUILD` extended with real tests (unittest, pytest).
- New files: tests with failing cases, `cpp/lib.h`, the `broken/` package, root `BUILD.bazel`, `.gitignore`, `README.md`.

SHA-256 = hash of the file as committed here; `Upstream SHA-256` = hash of the HG file it derives from.

| File | SHA-256 | Status | Upstream path | Upstream SHA-256 |
|---|---|---|---|---|
| `.bazelproject` | c5ba1a8ccddd1ebf6f8a8e9b326d3fe5cb3a451817c7cdb0fc1e7487503342f0 | modified | `.bazelproject` | 4af12b238497064daf8c0f8bf0d09b2a5f73a3c15dd3568223e0805819a78b5e |
| `.bazelrc` | 95ef4f02ca36548919bd03123dc48335cabe9cccd810521611edc80fb0758463 | modified | `.bazelrc` | 90fd6add286f02cfcaf529a0b676e89e6d1733aba5ac84f6acbf2158cd284c61 |
| `.bazelversion` | f922c99da0270b7f7f991fab950ea9e8989b1cd6dac55ef7d7180c1724095548 | verbatim | `.bazelversion` | f922c99da0270b7f7f991fab950ea9e8989b1cd6dac55ef7d7180c1724095548 |
| `.gitignore` | b4af0f84273bf93f76e61486f185eeb88276ddae599ed03a3a48b37062dafef0 | new | — | — |
| `BUILD.bazel` | f4497a562747c3ecc5239f9684c27f074a87297c011fb5246e0a8fc6c3230b94 | new | — | — |
| `MODULE.bazel` | 2e373a2d468c36d1ae958c959fb5d5cc2df690ac0d55c5234dbdae88a432f9d2 | modified | `MODULE.bazel` | 0cb7db2cdf611f40cad559fcb08cfab5e52edf16f174b676093394bbe5c97cc2 |
| `broken/BUILD` | 2c6febd81a2152d19499daf2387afea0ff8f3db6c56c90255457093d5493ee1e | new | — | — |
| `broken/cpp/broken.cpp` | efc2d618b2b88e24be4046dfd513e54e7946ee72612d8a150c96fcd389f8b8a4 | new | — | — |
| `broken/cpp/broken_test.cpp` | deac66ccb79f6d31c0fa7d358de48e083c15c02ff50ec1ebd4b64314b9e6e196 | new | — | — |
| `broken/go/broken.go` | d01cc59413cb8e395db6cf2933e7548e47fda2a5181698b92f68b1416b6310de | new | — | — |
| `broken/java/Broken.java` | b34ea65236719c2866ed3ef0135cb181e6e53bc9831a3e67d634ea79f6a3f2c4 | new | — | — |
| `broken/kotlin/Broken.kt` | d5fd0544e868ec9b9b61938ed17e54b4a1c6d0f2670a6123d51bdbeb5d57e947 | new | — | — |
| `cpp/BUILD` | a34722268f2e64a76d3eebdf96e71ede670277a70dfd893c976cc75f6ad672d0 | modified | `cpp/BUILD` | 7c89792b89cfb560fc8a1a4f03ad0d71ca0194ebb90481090cc234010182dba1 |
| `cpp/failing_test.cpp` | f95bc6299ade1774ffe847d065e1a44ff815e5d84618cab6f13ca4d2e772cf9f | new | — | — |
| `cpp/lib.cpp` | f679bbba78566900aa13491cddff7c1faa9e87d41ef26bb8790efa7939478b85 | modified | `cpp/lib.cpp` | e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 |
| `cpp/lib.h` | 7d3f6b054669bb4f670ddb2e85f6e045d984c027274ccf9d3cc8868c2ca913b0 | new | — | — |
| `cpp/main.cpp` | e203fe442e703d6d9841efd3713f821fd8dd3508b4a605b6f71463e92fcdd46b | modified | `cpp/main.cpp` | 0b9996a0f920c1518a7870c0ba6351a17d2772db57e3746ad5aaf6b0dbd6c717 |
| `cpp/test.cpp` | b3d822f89a71517b078cbd6dcf917c84a43ef3a193a8eef067a08a2d4747b6fe | modified | `cpp/test.cpp` | 0b9996a0f920c1518a7870c0ba6351a17d2772db57e3746ad5aaf6b0dbd6c717 |
| `go/BUILD` | 501ca3dda017b297eb0f394b9cb7483838a4cd6e76e654e3e88c736262d7be4e | modified | `go/BUILD` | a464d90984f59c0f745c49dcc70b624f0c86897710d92d1fd86720e73375752b |
| `go/bin.go` | efccc4ef77e1922406ce46c23a47c4eb03d75c4b088164094597eaa1629f4b67 | modified | `go/bin.go` | d3fc10cc251a03a4c673d74cb66b20262cb6567a2687b9247b50210a32f259ba |
| `go/failing_test.go` | b03ab31d3d964416a2f66d7173432f1967aa2099c0519d426740ceb7b3c857df | new | — | — |
| `go/lib.go` | c9a228e08571cbddd512e8c2c085f717fc3506399127e7e51bfd2a52135b52ee | modified | `go/lib.go` | c94d4b307af5bba81b88e0edf10d64613a1926e5ce8d6e8309df836223ec4cbb |
| `go/lib_test.go` | 5b21d99347b6933da861e3329f17a0d530709bc7f2cfe23d23a96d81309f33de | modified | `go/test.go` | c4ec0d8f4e979fc69302af5f42fac9f8ac7cd6a9859178229484cedabbcf8149 |
| `java/BUILD` | 81332962bbef0c8f23995a905b7914b4330e73f9759d2eb4fe84b7777f09b5f1 | modified | `java/BUILD` | a1870ca11e958300f2c3f8d1d4ce011ea89e0207433a39c55724200e027f538c |
| `java/com/example/multilang/Bin.java` | f517b3d263b695e49d14d6039db56f2c2bed204a10dadba0bd8315ca109cb234 | modified | `java/Bin.java` | 79714501d0ca05c6852c5a24670a438043c9c66487e8fb95bce1cf27ec078455 |
| `java/com/example/multilang/FailingTest.java` | 70438ace82457df9776555adadf69d3992a3b6e191b03dcb490c52527a15056f | new | — | — |
| `java/com/example/multilang/Lib.java` | 6aa204dc7f46265ec899dbcb85bd1a4271c2cc106ec4c77afa1cb8823e7f2afa | modified | `java/Lib.java` | 92f67fdaf70fdb181ace11e87d98de83b978183ffb465d422bcf20df31eec421 |
| `java/com/example/multilang/LibTest.java` | 4e1f2615849f00a504711cd525632bd1061245b1197677eca0f322cd78c19724 | modified | `java/Test.java` | 3d4c9714582ac3bbaf6fbea8e5f3dc04bfd897089b72ff787c23296d80d442a6 |
| `kotlin/BUILD` | d0dbd7987958b0c1006dd402e6cd9b434b1eba4323433fee6df12e96bc50b4cf | modified | `kotlin/BUILD` | 038ab43525c9958059aecb1c9cb7e6dd5717bf1c293a0a0516e2494200b7f4e0 |
| `kotlin/Bin.kt` | 16d4b88d64f054cd1edc4f41a52128792c7869fa655838b2ffa09f2da4aedcb0 | modified | `kotlin/Bin.kt` | 4bd1fe5f9e803a990841a420009ec8daf06fbb61e21c1716078d4b71a86f98b9 |
| `kotlin/Lib.kt` | 56c1b85459d7f2040ac226ab1a658c5a54c135eb7873f4d01f59147a321b3cbf | modified | `kotlin/Lib.kt` | f6a8630481eb107a1b12196d3fabdb5a71a4a040f6a08f9040b2c1ae7ca76063 |
| `kotlin/Test.kt` | 6914116a71aed4e8cebd16d4df852b30d5972200a9736cb1eec7ec81b8a1d5fb | modified | `kotlin/Test.kt` | 9b8b00dfb3cf6daa9734dd016d02e0fc87f199ae539aab30a9ca2c4bc75e830b |
| `python/BUILD` | 87d57886d53ad5b2259b94f0f01746cd66fbe7c2801a3a07529a17039ff3f1fd | modified | `python/BUILD` | 67a052d0c668490dfbd46e14baafe60bc87465f10de10428d48e1a6943aeceac |
| `python/bin.py` | 11238c8185db0854e35abde150c8a9bddccd5f79ea1198555e2777a6bc8ae175 | verbatim | `python/bin.py` | 11238c8185db0854e35abde150c8a9bddccd5f79ea1198555e2777a6bc8ae175 |
| `python/failing_test.py` | 248bdf3beff1059a4e4737f0c41c8f019bd44c978c91f578e8e61b6810efdd07 | new | — | — |
| `python/generated/BUILD` | 4b53ca8d2e1af33990de32368cc542fa2526acb9ef696a90408c88b1ed3aae96 | verbatim | `python/generated/BUILD` | 4b53ca8d2e1af33990de32368cc542fa2526acb9ef696a90408c88b1ed3aae96 |
| `python/lib.py` | 65012d118c9a071717428cebd64b90b1b40e488a2e05abc7477a95a6c358d5ac | modified | `python/lib.py` | 3b1b0d60585d81fd3a9e45ab6b5ebe811cbed8160420bcd3988ef7f34e5221e2 |
| `python/libs/my_lib/BUILD` | 1aa4c1d22974466ecf944c612c0c9ffcee1b719e9f60c0ac7a77a6e7570c207c | verbatim | `python/libs/my_lib/BUILD` | 1aa4c1d22974466ecf944c612c0c9ffcee1b719e9f60c0ac7a77a6e7570c207c |
| `python/libs/my_lib/__init__.py` | e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 | verbatim | `python/libs/my_lib/__init__.py` | e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 |
| `python/libs/my_lib/util.py` | 98e0621eb690e95521eb488d0298635b04f1559a34f39a106747b080698cd517 | verbatim | `python/libs/my_lib/util.py` | 98e0621eb690e95521eb488d0298635b04f1559a34f39a106747b080698cd517 |
| `python/libs/my_lib2/BUILD` | 3a1133f98ffd981f4ebacde70ab966032068b6d8bcc54f4f532001a3249695e7 | verbatim | `python/libs/my_lib2/BUILD` | 3a1133f98ffd981f4ebacde70ab966032068b6d8bcc54f4f532001a3249695e7 |
| `python/libs/my_lib2/__init__.py` | e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 | verbatim | `python/libs/my_lib2/__init__.py` | e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 |
| `python/libs/my_lib2/util.py` | 8a1b433a165a63e18b16c39eaec36629fe32c5c2a09a2a965b49d0298e719037 | verbatim | `python/libs/my_lib2/util.py` | 8a1b433a165a63e18b16c39eaec36629fe32c5c2a09a2a965b49d0298e719037 |
| `python/main/BUILD` | 124d2edb57e9498fee3fb73cfc940227c871887e139d6ff2dd0d8f3acd40c774 | modified | `python/main/BUILD` | 968cc70926e3ffcd78ff7872deb17238f6fc03ac4b6ec4b92ddd18ba8b763871 |
| `python/main/main.py` | 2ccc377296328ea37d72e7ef804558aeca4e09bcaba99c09d30bf3b4c6d08da3 | modified | `python/main/main.py` | 0cf599fff99e75bbce317457177cd3f18443962af3c911eee53b5ec09fc267bb |
| `python/pytest_test.py` | 28ef8ab51955d58e20ac45b6a3192c26297d95939703640e6da884f1fdcc6c75 | new | — | — |
| `python/requirements.txt` | a9a2802fa9a414c38ff2487b83b848acd4abfe24fd04cb1a1e31d60dde2a17de | modified | `python/requirements.txt` | fbac63e42c0c54c6ea7a2b8e9ab4f8f19b955d3e552c4adeeb243c8485346f3d |
| `python/rules/BUILD` | e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 | verbatim | `python/rules/BUILD` | e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 |
| `python/rules/rules.bzl` | 03d6867a4836fbde2f5f8c0c1cf0c720e960f92f7260071afac6a6e666ef5ee9 | verbatim | `python/rules/rules.bzl` | 03d6867a4836fbde2f5f8c0c1cf0c720e960f92f7260071afac6a6e666ef5ee9 |
| `python/test.py` | 434729d4ec7db5f2b7833d4537079b788e59e8e4f64aea1735aac82235d3bc27 | modified | `python/test.py` | c9bfc65c13d96aa9197e68c0889e4ed18409684d66caa0d46c77032aebdc5ad8 |
