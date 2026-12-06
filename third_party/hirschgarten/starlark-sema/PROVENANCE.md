# Provenance of third_party/hirschgarten/starlark-sema (WP4)

| Item | Value |
|---|---|
| Upstream | https://github.com/JetBrains/hirschgarten |
| Commit | `4ca16fd596039bd219c4b000f22984a6ba64b612` (the `_ref/hirschgarten` snapshot, DESIGN.md §0.4) |
| License | Apache-2.0 (`third_party/hirschgarten/LICENSE`) |
| Copied on | 2026-12-06 by WP4 (DESIGN.md §2.4.5, §5.2 WP4) |
| Patches | none |

## What is here

| Local path | Upstream | Kind |
|---|---|---|
| `testdata/files/{annotation,inspection,quickFixes,references,completion}/**` | `pluginTests/testData/starlark/{annotation,inspection,quickFixes,references,completion}/**` | verbatim copies (IntelliJ highlighting markup `<error descr=…>`, `<caret>`) |
| `testdata/{inspection,annotation,references}/<Class>.cases` | `pluginTests/test/org/jetbrains/bazel/languages/starlark/{inspection,annotation,references}/<Class>.kt` | **derived** (see below) |

The `.cases` files were generated once by a throw-away script (not kept) from the Kotlin test classes: for every
`@Test` function it records the files the test creates (`configureByText`, `addFileToProject`, `configureByFile`,
`copyFileToProject`, `verifyTargetOfReferenceAtCaret`) with the Kotlin string templates evaluated (`$val`,
`${StarlarkBundle.message(...)}` resolved against `intellij.bazel.languages/resources/messages/StarlarkBundle.properties`,
`MessageFormat` applied only when there are parameters, as IntelliJ's `BundleBase` does) and `trimIndent()` applied.
File texts are otherwise verbatim. Format: `#@@ case <test name>`, optional `#@@ version <bazel>`
(`runWithBazel7VersionSet`), `#@@ file <rel path>` / `#@@ main <rel path>` followed by the text, or
`#@@ file|main <rel path> <- <testdata file>`; `#@@ unsupported <reason>` marks tests the script could not express
(no `checkHighlighting`, editor typing, synthetic files); `#@@ end`. Classes whose tests are all unsupported are not kept (their cases are ported by hand in `tests/navigation.rs`). They are read by
`crates/gd-starlark-sema/tests/{hg_inspections,hg_references}.rs`.

## SHA-256 per file (as committed here)

```
1056eb354555c4aecca1ccdcf6d4297caa940c8360ccd8d79f462505fd6f484f  testdata/annotation/StarlarkGlobAnnotatorTest.cases
e1bb8d62fadd84fd10c6fe516b4a48e09296eaa640d075259cb51527c2b49de1  testdata/annotation/StarlarkLoadAnnotatorTest.cases
27e64fd48483deef38d88ed2c822d614e4b5db9c1ceaf18069697e52d515cfe0  testdata/annotation/StarlarkStringAnnotatorTest.cases
cda1d835e00daf8fff5dfc1927b623b52f323e8ccf941b41f7da205ea4ef3d7a  testdata/annotation/StarlarkUnusedDeclarationTest.cases
91102248613adb49c6d7dbfb00ff420555b7949040c32a31e1a702a6391edfb0  testdata/files/annotation/FunctionAnnotatorTestData.bzl
41e4d1f24889944934cdcfa04ac8ad47e32d0eac1314792fb5da49d8ee826305  testdata/files/annotation/PrivateFunctionNotLoadedTestData.bzl
4cf9cdb4f597a5b97440c5629795ba94622ec01dcbd2ac74af074f5865318599  testdata/files/annotation/PublicFunctionNotLoadedTestData.bzl
17d49c0907cd848ad6e7f4802cfdd4c163cf85121ed7b188ccb457a4f50e4916  testdata/files/annotation/StringAnnotatorTestData.bzl
271f0be348d4e40ca24a58d2971a7821658155af810869a31fcf67b897d558af  testdata/files/annotation/StringPrefixesAnnotatorTestData.bzl
40fe4e856608b7ed63cd02ed9a942625602eb6874bfcf7e393fe52eda2cf0ad1  testdata/files/annotation/TopLevelFunctionLoadedFromAnotherFileTestData.bzl
24259408461b944dc9ab88c697115fcdabef030134e119cbd71e93cdb3d4ea3b  testdata/files/annotation/TopLevelFunctionLoadedFromAnotherFileTestDataConsumer.bzl
c38a5dcd50add210e45c4c495aa21d652487134405fb48e50950ae75f30f330f  testdata/files/annotation/TopLevelTypesLoadedFromAnotherFileTestData.bzl
e6fe470694f4bb35cd86d0b10bcb1dcc689198d917c6635f63e3763bfe7fccaf  testdata/files/annotation/TopLevelTypesLoadedFromAnotherFileTestDataConsumer.bzl
1767457683bcb72e072251fd9b907ae77e44f185f11ab6cd4216de460af68bcc  testdata/files/annotation/TopLevelVariableLoadedFromAnotherFileTestData.bzl
a5485bacf259c8043b7a049128704c2de4865ec0a6cf94d76737eae987b941ad  testdata/files/annotation/TopLevelVariableLoadedFromAnotherFileTestDataConsumer.bzl
4726e7d7a3dfee090dce0c4183a8e67a9fbec44d91cd973be0573fdea9781a2a  testdata/files/annotation/UnusedComprehensionVariableTestData.bzl
31fb04d23ee32cf587ea221a545258ceac329c59257ae5398dec763e3793c41f  testdata/files/annotation/UnusedDeclarationTestData.bzl
6e81f9f32f843d304c874bbd2807df73a9bc8997673b671c080bd4f1bb462c62  testdata/files/annotation/UnusedForLoopVariableTestData.bzl
7b9c4b330cbd5ac7650ace29e8d6e47b762cb88eaccc7aebabc2c19e94052ee2  testdata/files/annotation/UnusedLocalDeclarationSyntheticFileTestData.bzl
fab489157eebd6acee2d6c566780decdedbcd612acef1b3b97ee806677d8696d  testdata/files/annotation/UnusedPublicDeclarationSyntheticFileTestData.bzl
d1e32fc2f13748d7cbcd3ac753f37f42f1d7e66112d60b372729a3540acc6ccf  testdata/files/annotation/UnusedReassignmentTestData.bzl
ecb5801179e0964119330bd0af9347301588d0c5326ab07b7bdfcc053658cd9b  testdata/files/annotation/UnusedTypeDeclarationTestData.bzl
0aebbddfb8890c99b40da8d496b83d24e7a7398d25452e56266e5483471d149d  testdata/files/annotation/UnusedTypeNamesTestData.bzl
fe8ec844be9a7681d924e47bfc579a323e028d67f2e014b5536e544c4ef0d3cd  testdata/files/completion/ArgumentCompletion.bzl
c6c31c222917ef503c140323e22747c677e966456bb560e714238e0ae3be353d  testdata/files/completion/LoadCompletionInFunction.bzl
15b7fec5830755630fbc0517c8971f9a9d3ba054c4e4b1a018ada8c850619fbc  testdata/files/completion/LoadCompletionInTopLevel.bzl
8a98be69040fb8acd4a66afa34dae8d9d61ff5685bd17dbe423a0b6f685c851a  testdata/files/completion/PassedArgumentCompletion.bzl
74fe048b2049a0048a9383efe3d7c448cc3cb68701b76fad1ef85da34e7addde  testdata/files/inspection/LoadPlacementCommentsTestData.bzl
37754a251cfdc2c2f6ce805a905fc685ecf1208e97d729faa2646a9662126d85  testdata/files/quickFixes/EmptyGlob.bzl
76269901f32701939abee2c27423bfbcb5e20238a24d180defe1dee705eeffce  testdata/files/quickFixes/EmptyGlob.bzl.after
209cf9b824133b104449a9579a320ecc3a66ec7503b8aa4618e36c8b3b355ab6  testdata/files/quickFixes/EmptyGlobNotAllowed.bzl
984e671434690c30e14cd7a466ac027eb1fe8e6f8e6558a0ab9c6313ae4c2389  testdata/files/quickFixes/EmptyGlobNotAllowed.bzl.after
e78b0d5b0eed2cfd49b6bdf3cf39f8b6e7592050f18961509f325ef5f25ebe09  testdata/files/quickFixes/NoArgsGlob.bzl
b443035cdef3aeb634fbc82fb6ccb32556210b1855616c9b6953f6cd61bd0ca7  testdata/files/quickFixes/NoArgsGlob.bzl.after
29168339f347ea512b53e47e1fde126dd6310af0675353007fa75d04a49fb1a5  testdata/files/quickFixes/UnresolvedGlob.bzl
053fffd414395313fcd586db7a4c85258e8b883f8de2025e1ad4ee4cd3df865e  testdata/files/quickFixes/UnresolvedGlob.bzl.after
3dcdbc632090939165ff5e2d3000e46626eee10fb87caa5a1230e65e468eeca8  testdata/files/references/ArgumentReference.bzl
a1b86b98fd6d91b7e85666054b55b1af4c6cf6f5103788955ecad263e28496d2  testdata/files/references/AssignmentReference.bzl
48e63dabd59b00e9849e01c899b256b00640ef9a40f15ed6701b0e6a3af43139  testdata/files/references/KeywordVariadicArgumentReference.bzl
5562de19f70471ffded6de1a3c4ee5b68c7ab1a736ad89ca07316fab803d86f2  testdata/files/references/ParenthesizedTupleAssignmentReference.bzl
0697c6f1b83495baa1a359c05d9b5dd4c89373ad892e91efb7d1e16656d84822  testdata/files/references/TupleAssignmentReference.bzl
f97747b794e156a5dbe351684719ad09c2b05fb22b3cbe58466aa301c0ff3b34  testdata/inspection/StarlarkAssignmentArityMismatchInspectionTest.cases
c46d7671d7e9b85931b79d0c9b2de201378bde8a3b2c3b228544cac88725e576  testdata/inspection/StarlarkBindingConflictInspectionTest.cases
23dead078d505fcfed2fb7de1cf65f7c7f1b8b42990097b6179dab6de8641a99  testdata/inspection/StarlarkControlFlowContextInspectionTest.cases
2e216edc471cda84d6ffe8caa332995d432bc33c76d5a89a26f8d244677e9055  testdata/inspection/StarlarkFunctionCallValidationInspectionTest.cases
a53b79fcb947e8033b0c703a27a44e3607f0f960cdba80d40bc2cf25588bf90b  testdata/inspection/StarlarkFunctionDeclarationInspectionTest.cases
d64852858f04f9ba8c0e4b8c82c78481d5a0fba37e25b8348e47e50b901a8e26  testdata/inspection/StarlarkFunctionParameterValidationInspectionTest.cases
ebf3ef2980a9d514e9a5bad9a7beaa658de4cfbac6bd65cc7be33306df9d588c  testdata/inspection/StarlarkInvalidAssignmentTargetInspectionTest.cases
ed35115c8454467d920b49dddd9dbbae836a78186a1bd0e82f22f49472a5cf6d  testdata/inspection/StarlarkInvalidDictKeyInspectionTest.cases
a1ecfc69692790494dc78ae5b91bc59ebf1984daf371464b2baedccac29072e2  testdata/inspection/StarlarkLoadParametersInspectionTest.cases
f6ac8995206158f8a7219396b7d767cf291ff08b11b04e48ece98656ed3074b4  testdata/inspection/StarlarkLoadPlacementInspectionTest.cases
fa9f2582e907af4b358a42e8697a9c239e87c4d115f62015601625812b3827ea  testdata/inspection/StarlarkLoadPrivateSymbolInspectionTest.cases
b672b00906388d8579a53d465a5d409faed28aa1fbbc398e8897581e0dc24c03  testdata/inspection/StarlarkStatementContainerPlacementInspectionTest.cases
c1bd489d832e42d638c79031643a59a78bc6574fa7ff23ffe5fe40d8b51b8042  testdata/inspection/StarlarkUnsupportedPythonSyntaxInspectionTest.cases
c5856f67ba7858777335e301617553210525a2c749793ebb7476234c9c9d5300  testdata/inspection/StarlarkVariableUsageInspectionTest.cases
3a086397d9463f7bda680eeb0e5dad7b048db3d5fc034f83c51fcb8fe2ab27bb  testdata/references/ModuleOverrideInsightTest.cases
b390099488aef263db9f76b2457186a9c8c4fd366c52f1a4f55b674fee131253  testdata/references/StarlarkScopeTest.cases
```
