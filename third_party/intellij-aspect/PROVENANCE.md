# Provenance of third_party/intellij-aspect

| Item | Value |
|---|---|
| Upstream | https://github.com/JetBrains/intellij-aspect |
| Commit | `7a2dc9bdd3f75f135b1a79695fb8685f2fdb6362` (committed 2026-11-19T12:46:45+01:00, tree `f90c9416afa49ea4164e4680c8a2d0e68e0498d4`) |
| Obtained from | local clone `/tmp/hg-research/intellij-aspect` (origin `https://github.com/JetBrains/intellij-aspect.git`, HEAD = commit above, clean worktree) |
| Vendored on | 2026-12-06 by WP0.5 (DESIGN.md §5.1a) |
| License | Apache-2.0 (`LICENSE`, copied verbatim). `common/third_party/proto_common.bzl` carries a BSD-style notice from Google (protobuf), as in upstream; its BSD-3-Clause text is `common/third_party/LICENSE.protobuf` (from https://github.com/protocolbuffers/protobuf/blob/cbaf01ac1604e4bcb12552ca3b52fecd21f3e01b/LICENSE, DESIGN.md §7). |
| Patches | one, see `PATCHES.md` (D9) |

## What was copied

Exactly the content of IA's `archive_ide.zip` (`IA/BUILD` `pkg_zip(name = "archive_ide", srcs = ["//common", "//intellij", "//modules"])`,
`IA/private/rules/aspect_lib.bzl`): every `*.bzl` of `common/` (incl. `common/third_party/*.bzl`), `intellij/` and
`modules/`; plus `config/config.tpl` and `LICENSE`. Added (not part of IA): `common/third_party/LICENSE.protobuf` (DESIGN.md §7).

**Not copied** (deliberately): the upstream `common/BUILD`, `intellij/BUILD`, `modules/BUILD`, `config/BUILD`,
`config/config.bzl`, `config/extension.bzl`. The package BUILD files only declare IA's own packaging rules
(`//private/rules:aspect_lib`, not vendored); `archive_ide.zip` replaces them with a generated BUILD containing
`# generated BUILD file`, and a materialised deployment writes its own `config/{BUILD,config.bzl,aspect.bzl,
cc_debug_aspect.bzl}` (IA `sdk/lib/config.kt`). `config/config.bzl`/`extension.bzl` are the BCR flavour
(`@intellij_config` module extension), unused by a materialised deployment.

## SHA-256 per file (vendored content)

| File | SHA-256 | Status |
|---|---|---|
| `LICENSE` | `c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4` | identical |
| `common/actions.bzl` | `988f0dde352d82c4b827b493942518a4da130a43471a3e1cda2468d0438f5bcd` | identical |
| `common/artifact_location.bzl` | `b3bb3a4f1f79fe746a043162732db2ea7a872321cfadeb1d182ee3ee1b5ef442` | identical |
| `common/common.bzl` | `b8e576e2dc0a27ccb85f14e2b297c4337d6f311e584e2a24727d0fbdbb3b6f39` | identical |
| `common/dependencies.bzl` | `cace913ff5f976ab16b326ec03d63433ffdc9865d22f8ace8c439b51806898e0` | identical |
| `common/ide_info.bzl` | `05611c6c4df43ed6a595d38f158511d4277c6ebba01637cca61ba155cda2faf9` | patched (upstream `9349f6c7f86a1d0c50698ea18163b851327fee8b37193d2e4a017d34dd595deb`) |
| `common/make_variables.bzl` | `bf6872d61f0345431aa664c84ec87fc7a8f7b28542ab9303438e5e92c8b7fbfb` | identical |
| `common/output_groups.bzl` | `bf989aa68858faf61b25638b3d3f1cc0a0774e945d881e43fcae981f532d079b` | identical |
| `common/platform.bzl` | `13e61dd3589474506ef50fc8efc99de9cfdb82307d2b1a8caab444aee908951c` | identical |
| `common/provider.bzl` | `f392c506b5020bae27a2b79386a703b9db90b72308a4c8f6f59a49a58c5b9d11` | identical |
| `common/third_party/LICENSE.protobuf` | `6e5e117324afd944dcf67f36cf329843bc1a92229a8cd9bb573d7a83130fea7d` | not from IA: protobuf `LICENSE` @`cbaf01ac1604e4bcb12552ca3b52fecd21f3e01b` (the commit `proto_common.bzl` cites), DESIGN.md §7 item 2 |
| `common/third_party/proto_common.bzl` | `dfbef2ee3376ff358b3123b2814823bf1807699d43ec205fb71c02a77dfadcb2` | identical |
| `common/version.bzl` | `0e45e3b07335ff4748f0470a06c003740b49ac49bc9751fa1e030757530fcfce` | identical |
| `config/config.tpl` | `cc111517f3aa02125ff468d60e8b169b865db2963afeeb4e0ddcc31af5cd2233` | identical |
| `intellij/aspect.bzl` | `3b56ef3dffbe5eedc9981e7c7069d12209164605e26354501cb24f14df17a3dc` | identical |
| `intellij/modules.bzl` | `fca275b50ba802943c64a10ee6d7f5866a275def3fbd6b57bc6f8c7df5868037` | identical |
| `intellij/provider.bzl` | `19a41bab0e0213599c84c141485277c4e79bb1098450d67a9c16ab31a3aceb7e` | identical |
| `intellij/testing.bzl` | `75a2fd88163a4f067cdb42675d454c96fc461d091afdef047e600d3761398dd3` | identical |
| `modules/cc_debug_info.bzl` | `9bde0e2e3acd9e47adb655547eca18c3c4bcbb5416a7b117d37b2d2edc4298a4` | identical |
| `modules/cc_info.bzl` | `dd889fe404f5cad3b42f6ec7fb86d9765a3bead496199818512048b1e031e67f` | identical |
| `modules/cc_toolchain_info.bzl` | `e7900216ed2fdd07ebee070470465271bd59a4ee3157b05a5c2f9dc6a28c70b0` | identical |
| `modules/extra_rules_info.bzl` | `1bb2c3ee32951f6c849edf7929283ce34ab685e9720afdf3ab74dc1da1b6e85b` | identical |
| `modules/foreign_cc_info.bzl` | `fefa6a916524df7ae6bb0de615a03aa2f621a660ffc83dc2b72ebfd470a54e13` | identical |
| `modules/go_info.bzl` | `8dcd0297c31b58d6a512f7b27a39b64cf8110e9d73ec204667f3a7e06ec0b318` | identical |
| `modules/java_common_info.bzl` | `e3990de49915057637160132da25febe6152dbdbe029d1b5d13b1facd160a7ca` | identical |
| `modules/java_info.bzl` | `7bfb7fdfddc48a16ffd028b7331d817259ab8d5a1ec658c175bba607286110cc` | identical |
| `modules/java_toolchain_info.bzl` | `a48a80a32072a50f40b07aacc294ee64ee8b921da15b800dd769233e5ad25fb8` | identical |
| `modules/jvm_info.bzl` | `72d1f9c2a83bffa60dfd1c357bc26a90d693723be5af221aa446f965612c6710` | identical |
| `modules/kotlin_info.bzl` | `bf5ac24d21e41a5a9b3558093c9e85b2e601e24943784a48423c541eb4ddb37a` | identical |
| `modules/module.bzl` | `9b8c877de1f5a2883af592cd521af0a46b0a757ebfb97c6f4b2f82a02f68c0e3` | identical |
| `modules/platform_info.bzl` | `0b5a1e55a04c4bf977a2c22815542f9d535aeaa3e3b3735dd15751a01a3e4a67` | identical |
| `modules/proto_info.bzl` | `78fbd0de15c031ba16241ee20062aea8e1aa5d55231bdd9c2d1518863275f036` | identical |
| `modules/protobuf_info.bzl` | `eff9da0b29e0bec8e466865c12be825b2cdc9d1d3293dd600bd9c29c4ef99283` | identical |
| `modules/py_info.bzl` | `4cb588abd41aaa2999d6ebd876d2f09ec1972a20ac60dd55cd5cc52023426157` | identical |
| `modules/python_info.bzl` | `af0133c8d98ed07fc8b622a49437242b3d5995398be6f1f98ded3dba2e90d282` | identical |
| `modules/rules_proto_info.bzl` | `aeedc73517298dacb685a82449bf1d578a3f237fcedb38f54b0c60076e0c3663` | identical |
| `modules/run_info.bzl` | `1efb254af4ac0d27b8756f25fd23f1d90803161b4af9f1cddfbf809f4e7e8ee7` | identical |
| `modules/scala_info.bzl` | `d72391e5c2cda48962a39e89ed7128959747cdf88948295cb013b858239ffa4c` | identical |
| `modules/test_info.bzl` | `bad2245769738e9542b3c8a7660e98817289abeb9703a2f70bb4fc9a7f73f211` | identical |
