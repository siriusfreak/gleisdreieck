# Provenance of the copied hirschgarten project-view inputs (WP5)

| Item | Value |
|---|---|
| Upstream | https://github.com/JetBrains/hirschgarten |
| Commit | `4ca16fd596039bd219c4b000f22984a6ba64b612` |
| License | Apache-2.0 (`../LICENSE`) |
| Used by | `crates/gd-projectview` tests (`testdata/**`), `xtask gen-pv-docs` → `crates/gd-projectview/src/docs.rs` (`docs/BazelProjectViewBundle.properties`); `docs/README.md` is the upstream user documentation of the format |

Files are byte-identical copies. `testdata/**` = `pluginTests/testData/projectview/**`; `docs/BazelProjectViewBundle.properties` =
`intellij.bazel.projectview/resources/messages/BazelProjectViewBundle.properties`; `docs/README.md` =
`intellij.bazel.projectview/src/org/jetbrains/bazel/languages/projectview/README.md`.

| File | Upstream path | SHA-256 |
|---|---|---|
| `docs/BazelProjectViewBundle.properties` | `intellij.bazel.projectview/resources/messages/BazelProjectViewBundle.properties` | `76b9536c1b1e22ed555d807cc172fb75efed5a0f20bcc0bec47c3a97d8ade041` |
| `docs/README.md` | `intellij.bazel.projectview/src/org/jetbrains/bazel/languages/projectview/README.md` | `d5cc625792faa08f3436cfb78b423e550e6c10c8ec8b2f0f879d748243c65702` |
| `testdata/commenter/Comment.bazelproject` | `pluginTests/testData/projectview/commenter/Comment.bazelproject` | `d4ac405cf9d3514c85ded910a78e92bf06ce5857dd4708e5ad21313b2bed1897` |
| `testdata/commenter/CommentResult.bazelproject` | `pluginTests/testData/projectview/commenter/CommentResult.bazelproject` | `512a3b680ccc6375335493cacc41a8a10296951475496608118965eaccd3d37c` |
| `testdata/commenter/Uncomment.bazelproject` | `pluginTests/testData/projectview/commenter/Uncomment.bazelproject` | `d41f3b016473b4462226aa3d11a05a0efc5ebd92959708cc49de335f20a89cd4` |
| `testdata/commenter/UncommentNoSpace.bazelproject` | `pluginTests/testData/projectview/commenter/UncommentNoSpace.bazelproject` | `3a75ae67e472fd68fcb4022c2d3f26a48b3c12918d04db357322e9c07490a89f` |
| `testdata/commenter/UncommentNoSpaceResult.bazelproject` | `pluginTests/testData/projectview/commenter/UncommentNoSpaceResult.bazelproject` | `2d191722615a20dbef2ea3c6216473332ee3a4e7645e82f7815cc711246b75ea` |
| `testdata/commenter/UncommentResult.bazelproject` | `pluginTests/testData/projectview/commenter/UncommentResult.bazelproject` | `2d191722615a20dbef2ea3c6216473332ee3a4e7645e82f7815cc711246b75ea` |
| `testdata/empty.bazelproject` | `pluginTests/testData/projectview/empty.bazelproject` | `724ad3b0c961d2f21d103601f31e807ec424e07528a79ef83720c70c2691ae7b` |
| `testdata/externalTargets.bazelproject` | `pluginTests/testData/projectview/externalTargets.bazelproject` | `8594a408689a48b824d157400d8616955d10e70ad8095fddb1b78bc7c1617b19` |
| `testdata/file1.bazelproject` | `pluginTests/testData/projectview/file1.bazelproject` | `7308b011d58637e1a03c678eeea66261624e23dd5fd0ac28ae83eeff2cea6b58` |
| `testdata/file10ImportsEmptyWithRelativePath.bazelproject` | `pluginTests/testData/projectview/file10ImportsEmptyWithRelativePath.bazelproject` | `b34c49f24eb1dae3391ecb4259fe342ba2d40d8b55ad959e533bfb7b008b17f7` |
| `testdata/file11TryImportsNotExisting.bazelproject` | `pluginTests/testData/projectview/file11TryImportsNotExisting.bazelproject` | `f57b8dae7acea89200fb954c206e14628e2a057e6ffe5389e2873ff887c412c3` |
| `testdata/file12TryImportsFile2File3File4.bazelproject` | `pluginTests/testData/projectview/file12TryImportsFile2File3File4.bazelproject` | `d374163cf908e53c4c5d3b5a649c6811e4ab430abd0e3ab20dc4cb51e99ad51e` |
| `testdata/file2.bazelproject` | `pluginTests/testData/projectview/file2.bazelproject` | `d7b421cd3ab03cf2853adecfb61dd250f2f854dd720022d04610ad6be89f19f0` |
| `testdata/file3.bazelproject` | `pluginTests/testData/projectview/file3.bazelproject` | `cc1bd3ce786fa1ad40c99feb71949e02f464c301249d9357b298db4b7e37b278` |
| `testdata/file4ImportsFile1.bazelproject` | `pluginTests/testData/projectview/file4ImportsFile1.bazelproject` | `4afc890d35ccb35088585dfe3d84e3516bf0c0ad2d00a72ecf1ed5a125497a97` |
| `testdata/file5ImportsFile1File2File3.bazelproject` | `pluginTests/testData/projectview/file5ImportsFile1File2File3.bazelproject` | `3b279cc7cc96b872f2994a7c0554584c80d8b9f132df3788d20e346b05c7c3f6` |
| `testdata/file6ImportsFile2File3File4.bazelproject` | `pluginTests/testData/projectview/file6ImportsFile2File3File4.bazelproject` | `5df5aa87835cb1826e496dc7ef55a3c15d2e70e586d3199328a460034a9d5212` |
| `testdata/file7ImportsFile1.bazelproject` | `pluginTests/testData/projectview/file7ImportsFile1.bazelproject` | `dc42a3e01e0cb153e67e92ed6d1eabeff65fa4e1387fc0a99ab494cdd9003a81` |
| `testdata/file8ImportsEmpty.bazelproject` | `pluginTests/testData/projectview/file8ImportsEmpty.bazelproject` | `1ef7eaf540c481a4edd8f5e4460f1eb75485621a2f772a670a82b0fb68423f30` |
| `testdata/file9ImportsNotExisting.bazelproject` | `pluginTests/testData/projectview/file9ImportsNotExisting.bazelproject` | `021e76169e001dba2aea939acaf92ab46a7a718f6fb1e67775a2b65620bed8be` |
| `testdata/github_bazel_scripts_ij.bazelproject` | `pluginTests/testData/projectview/github_bazel_scripts_ij.bazelproject` | `f4bffbfdb760d23db48bf03db351b5e6fa751411a46e5c8f94eef267e383d847` |
| `testdata/parser/sections/Directories.bazelproject` | `pluginTests/testData/projectview/parser/sections/Directories.bazelproject` | `a487384189d042878e07a41f55a7f45c5ceb129fb47fa1447760358c94d2c39c` |
| `testdata/parser/sections/Directories.txt` | `pluginTests/testData/projectview/parser/sections/Directories.txt` | `6a363c55313a857aec23026070a0c1621a4897207c75d3fb4f8206d1768bd012` |
| `testdata/parser/sections/Import.bazelproject` | `pluginTests/testData/projectview/parser/sections/Import.bazelproject` | `d6ff2e7b07e3dc1f3b7a4fbde0ecad60f5065ec48d8d012224c683dc41d4b7af` |
| `testdata/parser/sections/Import.txt` | `pluginTests/testData/projectview/parser/sections/Import.txt` | `f4b99d7b021f7f52633204a543db87c3b0be97900fb99bff9d4ede26fad1e975` |
| `testdata/parser/sections/Index.bazelproject` | `pluginTests/testData/projectview/parser/sections/Index.bazelproject` | `a9528f8a0422a8211014cf32bf994574153cdd6b3897518560cdc7a99713175e` |
| `testdata/parser/sections/Index.txt` | `pluginTests/testData/projectview/parser/sections/Index.txt` | `1479ae756b6b656e71eb34a784da264e2f8c2eecc6af2e99a3ac4d90b2a1447c` |
| `testdata/parser/sections/ListValueInTheSameLine.bazelproject` | `pluginTests/testData/projectview/parser/sections/ListValueInTheSameLine.bazelproject` | `91f2f8f8d2df07971b1ec172717d3d9c73feb02ba5b71f112db15b43bd1f0422` |
| `testdata/parser/sections/ListValueInTheSameLine.txt` | `pluginTests/testData/projectview/parser/sections/ListValueInTheSameLine.txt` | `7c3cd746fedf70803c8b0506cd79e2795b66d6961e0dd5211beda6e41dc9d4d9` |
| `testdata/parser/sections/Minimal.bazelproject` | `pluginTests/testData/projectview/parser/sections/Minimal.bazelproject` | `321cd6ec01c5e8d71ceb733b9ef1b60ce6228c8312afd10618d5948aa9d2062f` |
| `testdata/parser/sections/Minimal.txt` | `pluginTests/testData/projectview/parser/sections/Minimal.txt` | `bf5c8c41b681a3c488610ec81793f8507b1a4122119592df860a5cf372644803` |
| `testdata/parser/sections/ShardSync.bazelproject` | `pluginTests/testData/projectview/parser/sections/ShardSync.bazelproject` | `52ddcfe7352a538dc687d7d9cd1f9c9d41aa0c8f905f574dcfa76cebdcac8678` |
| `testdata/parser/sections/ShardSync.txt` | `pluginTests/testData/projectview/parser/sections/ShardSync.txt` | `e328b07d8e9b0cd30de1676b93df737a5f81be422a9db8b9dde4471584dc3de0` |
| `testdata/parser/sections/SingleListValueInTheSameLine.bazelproject` | `pluginTests/testData/projectview/parser/sections/SingleListValueInTheSameLine.bazelproject` | `f4aed02c8a9ec44ce1c9b9141b4ad46f31bce84d22bdeb1d8041ac13bfdd6eae` |
| `testdata/parser/sections/SingleListValueInTheSameLine.txt` | `pluginTests/testData/projectview/parser/sections/SingleListValueInTheSameLine.txt` | `99baef8075ce354d7752edd28cf38dd408ff0558c533ee03cfb3ac1d0553fbca` |
| `testdata/parser/sections/TargetShardSize.bazelproject` | `pluginTests/testData/projectview/parser/sections/TargetShardSize.bazelproject` | `c56cab3ff7efa78e5650c532b00e2257c1047593355c6a9d550793f269d9e6e2` |
| `testdata/parser/sections/TargetShardSize.txt` | `pluginTests/testData/projectview/parser/sections/TargetShardSize.txt` | `46497c67857cff1ce177ba41bdf77442ee14808cfb4f8563921ee3e9dd7271b7` |
| `testdata/parser/sections/Targets.bazelproject` | `pluginTests/testData/projectview/parser/sections/Targets.bazelproject` | `d1f05f8483b5ef9e79a8c576b7dadfb1f6a7a85a75ea24ac581732e225bccdf8` |
| `testdata/parser/sections/Targets.txt` | `pluginTests/testData/projectview/parser/sections/Targets.txt` | `b8f0a9672386e4b75221926da56a85eef0e9be7f11601a7ec08ecedc5cc655d7` |
| `testdata/parser/sections/WrongSyntax.bazelproject` | `pluginTests/testData/projectview/parser/sections/WrongSyntax.bazelproject` | `ce893d1b815e4f8d36087f4bfabe813066a4052b2050640975651b06aa4c15b3` |
| `testdata/parser/sections/WrongSyntax.txt` | `pluginTests/testData/projectview/parser/sections/WrongSyntax.txt` | `ce2314315eabce1c78cba0c99ade5effbf7232c7f67e0f4f4d85f83ada7beca1` |
| `testdata/without/allow_manual_targets_sync.bazelproject` | `pluginTests/testData/projectview/without/allow_manual_targets_sync.bazelproject` | `e6f779e6b25e918e903d35f9cc95e026289475a1cb51fb0a35e576246a4000bf` |
| `testdata/without/bazelbinary.bazelproject` | `pluginTests/testData/projectview/without/bazelbinary.bazelproject` | `2de3bc9efb274a5683f69e7973dd3f527ccbb0f3060e553a7b1fd23a2e717201` |
| `testdata/without/buildflags.bazelproject` | `pluginTests/testData/projectview/without/buildflags.bazelproject` | `8ba637ae570ceaff1d6f873bd40d6bb3181eab07d2ab2f12c0419478160e9879` |
| `testdata/without/derive_targets_from_directories.bazelproject` | `pluginTests/testData/projectview/without/derive_targets_from_directories.bazelproject` | `91be7d31f69f6a4bc790a9cedb85c6b5084be00277f6997cfb696c08747cfa2b` |
| `testdata/without/directories.bazelproject` | `pluginTests/testData/projectview/without/directories.bazelproject` | `8cd153f9a9bb47d68d28538bb82d8c24f78f8b81227113cd4a53e482cf4e0031` |
| `testdata/without/importdepth.bazelproject` | `pluginTests/testData/projectview/without/importdepth.bazelproject` | `0fc14a07f254201a0f4b422df9954c6b4b70913c8e7de5308601546a6b8032b6` |
| `testdata/without/targets.bazelproject` | `pluginTests/testData/projectview/without/targets.bazelproject` | `31d05f7bc50a9ee478d1e8051c4419457978c6f469117a213292c6a443cddce4` |
