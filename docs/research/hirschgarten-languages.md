# hirschgarten: language support (Starlark, .bazelrc, .bazelversion, .bazelproject, bazelquery)

Research notes for porting the JetBrains Bazel plugin (hirschgarten) language features to an OpenIDEA
(Rust/WASM, WIT-defined) plugin.

- Source snapshot: `_ref/hirschgarten` at commit `4ca16fd596039bd219c4b000f22984a6ba64b612` (2026-12-05).
- OpenIDEA snapshot: `_ref/openidea` (WIT package `openidea:plugin@1.21.0`).
- All paths below are relative to `_ref/hirschgarten/` unless prefixed with `openidea:`.
- Abbreviations: `L/` = `intellij.bazel.languages/src/org/jetbrains/bazel/languages/`,
  `C/` = `intellij.bazel.core/src/org/jetbrains/bazel/`, `PV/` = `intellij.bazel.projectview/src/org/jetbrains/bazel/languages/`.
- License of the whole hirschgarten repo: Apache-2.0 (`LICENSE`). Code files say
  "Copyright JetBrains s.r.o. and contributors. Use of this source code is governed by the Apache 2.0 license".
  Some files are derived from Bazel / old Google Bazel plugin (Apache-2.0, "Copyright The Bazel Authors"),
  e.g. `C/languages/starlark/globbing/StarlarkGlob.kt`, `golang/.../StarlarkGoPackageNavigationProvider.kt`,
  `protobuf/src/proto/.../starlark_debugging.proto`.

---

## 0. TL;DR for implementers

1. Starlark is a hand-written JFlex lexer + a custom indent-tracking lexer + a Grammar-Kit BNF parser with heavy
   error recovery. There is **no tree-sitter** anywhere in hirschgarten. OpenIDEA bundles **no Starlark grammar**
   (no `tree-sitter-starlark` in `openidea:crates/ide-language/Cargo.toml`, no `languages/starlark.toml`).
   We must either (a) add a grammar to OpenIDEA core, or (b) parse inside the WASM plugin and export
   `syntax-provider` (world `plugin-syntax`), like `openidea:plugins/official/solidity` does. See section 29.
2. Most "smart" Starlark features are driven by **one data source**: JSON signature files of Bazel builtins
   (`intellij.bazel.core/resources/bazelSignatures/builtins/builtins@<ver>.json`, 17 versions 7.5.0..10.0.0,
   ~1.2-1.55 MB each) plus stardoc JSON for `rules_go` and `rules_kotlin`. Schema is trivial (section 7). These
   files are Apache-2.0 and can be copied verbatim. They power completion of rule/function names and attribute
   names, quick documentation, call-argument validation, environment checks (BUILD vs .bzl vs MODULE).
3. Label resolution (section 8) is a pure file-system algorithm plus a repo mapping
   (apparent name -> canonical name -> path) obtained from `bazel mod dump_repo_mapping ""` and
   `bazel mod show_repo`. External repos live at `<output_base>/external/<canonical>`.
4. Target-name completion inside string lists and visibility completion use the **synced target list** (all
   target labels from sync), not BUILD-file parsing. File completion (`srcs`, `hdrs`, `src`) walks the
   package directory, stopping at sub-packages.
5. Formatting = external `buildifier` binary (stdin -> stdout, `--type=build|bzl|module|workspace|repo|vendor`,
   cwd = workspace root). Run on save is a setting (default `true`).
6. Starlark debugger = Bazel's `--experimental_skylark_debug` protobuf-over-TCP protocol
   (`starlark_debugging.proto`, length-delimited messages). Maps poorly onto OpenIDEA today (WIT debuggers
   are only `dotnet|node|python|go|native` attach kinds, `openidea:wit/run.wit:75`); see section 23.
7. `.bazelrc` support relies on `PV/bazelrc/flags/KnownFlags.kt`: ~1035 Bazel flags as Kotlin annotations
   (name, oldName, help, valueHelp, defaultValue, effectTags, metadataTags, commands). No generator is checked
   in; regenerate for Rust from `bazel help flags-as-proto` (section 24).

---

## 1. Module map

| Module | Role |
|---|---|
| `intellij.bazel.languages/` | Lexers, parsers, PSI, highlighting, commenters, brace/quote matching, folding, indentation for Starlark, Bazelrc, BazelVersion, BazelQuery. Plugin XML: `intellij.bazel.languages/resources/intellij.bazel.languages.xml`. Generated code in `intellij.bazel.languages/gen/` (`_StarlarkLexer.java`, `_StarlarkParser.java`, `StarlarkTokenTypes.java`). |
| `intellij.bazel.core/` | All "smart" features: references, completion, docs, annotators, inspections, quick fixes, find usages, rename, structure view, formatting, indexes, bzlmod/BCR, debugger, run gutters. Registrations: `intellij.bazel.core/resources/intellij.bazel.core.xml` (lines ~347-672). Data: `intellij.bazel.core/resources/bazelSignatures/`. Messages: `intellij.bazel.core/resources/messages/BazelPluginBundle.properties`. Inspection descriptions: `intellij.bazel.core/resources/inspectionDescriptions/*.html`. |
| `intellij.bazel.projectview/` | `.bazelproject` language and the Bazel flag database `PV/bazelrc/flags/KnownFlags.kt` (17,932 lines), flag docs. XML: `intellij.bazel.projectview/resources/intellij.bazel.projectview.xml`. |
| `intellij.bazel.commons/` | `Label` model/parser (`intellij.bazel.commons/src/org/jetbrains/bazel/label/Label.kt`), `LabelValidator.kt`, `RepoMapping.kt`, `Constants.kt`, `StarlarkTypeSemantics.kt`, `BazelInfo.kt` (release parsing), buildifier detection. |
| `intellij.bazel.backend/` | Repo mapping computation (`server/bzlmod/RepoMapping.kt`, `bazelrunner/ModuleResolver.kt`), repo-mapping helpers used by language code (`workspace/BazelRepoMappingUtils.kt`, package `org.jetbrains.bazel.languages.starlark.repomapping`), `bazel info` parsing (`bazelrunner/BazelInfoResolver.kt`), target storage (`target/TargetStorage.kt`). |
| `tools/bazel_signatures/` | Offline generators for the signature JSON (builtins from a patched Bazel `ApiExporter`; stardoc for external rulesets). |
| `java/intellij.bazel.java.core/src/languages/starlark/` | Java class-name references/completion in Starlark strings. |
| `golang/intellij.bazel.golang.core/src/resolve/` | Go package -> BUILD target navigation. |
| `misc/intellij.bazel.sh/` | Shell injection into `genrule(cmd=...)`. |
| `pluginTests/test/.../languages/starlark/**`, `pluginTests/testData/starlark/**` (323 files) | Unit tests and golden data (parser, lexer, folding, completion, inspections, references, quick fixes). Good source of fixtures for a Rust port. |

---

## 2. File types, languages and "Bazel file kind"

### 2.1 Registered file types
From `intellij.bazel.languages/resources/intellij.bazel.languages.xml` and `intellij.bazel.projectview.xml`:

| Language | Extensions | File names / patterns |
|---|---|---|
| `Starlark` (`L/starlark/StarlarkLanguage.kt`) | `bzl`, `bazel`, `bzlmod`, `star` | `BUILD`, `WORKSPACE`; pattern `*.bzl.template` |
| `Bazelrc` | `bazelrc` | `.bazelrc` |
| `BazelVersion` | `bazelversion` | `.bazelversion` |
| `ProjectView` | `bazelproject` | — |
| `BazelQuery` | `bazelquery` | — |
| `BazelQueryFlags` | `bazelqueryflags` | — |

Note: extension `bazel` covers `BUILD.bazel`, `MODULE.bazel`, `WORKSPACE.bazel`, `REPO.bazel`, `VENDOR.bazel`;
`bzlmod` covers `WORKSPACE.bzlmod`.

`StarlarkViewProvider` (`L/starlark/psi/StarlarkViewProvider.kt`) forces PSI creation even for excluded dirs
(`bazel-out`, external repos) — important: external repos must be parseable for navigation.

### 2.2 `BazelFileType` (`L/starlark/bazel/BazelFileType.kt`)
Exact file-name map, default `EXTENSION`:
`BUILD.bazel|BUILD -> BUILD`, `MODULE.bazel -> MODULE`, `WORKSPACE.bazel|WORKSPACE -> WORKSPACE`,
`REPO.bazel -> REPO`, `VENDOR.bazel -> VENDOR`, anything else (`*.bzl`, `*.star`, `WORKSPACE.bzlmod`!) `-> EXTENSION`.

### 2.3 `Environment` (`C/languages/starlark/bazel/BazelGlobalFunctions.kt:16-35`)
Environments used to filter builtins: `BZL, BUILD, MODULE, REPO, VENDOR`.
`Environment.from(psi)`: `BUILD->BUILD`, `EXTENSION->BZL`, `MODULE|WORKSPACE->MODULE`, `REPO->REPO`, `VENDOR->VENDOR`.
Quirk: `StarlarkFunctionCallValidationInspection.validateEnvironment` (`C/languages/starlark/inspection/StarlarkFunctionCallValidationInspection.kt`)
maps WORKSPACE names to `BUILD` instead, and only `*.bzl` to `BZL` (a `.star` file gets no environment check).

### 2.4 Constants (`intellij.bazel.commons/src/org/jetbrains/bazel/commons/constants/Constants.kt:25-26`)
- `WORKSPACE_FILE_NAMES = [MODULE.bazel, WORKSPACE, WORKSPACE.bazel, WORKSPACE.bzlmod]` — repo-root markers.
- `BUILD_FILE_NAMES = [BUILD.bazel, BUILD]` — package markers, checked in that order (BUILD.bazel wins).

---

## 3. Starlark lexer

### 3.1 Base JFlex lexer — `L/starlark/lexer/Starlark.flex`
Token rules (copyable to a Rust hand-written lexer or `logos`):
- `INT = DECIMAL_LIT | OCTAL_LIT(0o..) | HEX_LIT(0x..) | 0`; `FLOAT = (d+.d*exp?) | (d+exp) | (.d+exp?)`.
- `IDENTIFIER = [^\d\W]\w*` (Unicode-aware).
- `COMMENT = "#"[^\r\n]*`.
- Strings: optional `r` prefix; `BYTES` with `b|br|rb`; single/double quote and triple-quote forms;
  **unterminated strings are still lexed as STRING** (closing quote optional) — the annotator reports them.
- `LINE_CONTINUATION = \\\n`; separate tokens `SPACE`, `TAB`, `LINE_BREAK`.
- Keywords: `and break continue def elif else for if in lambda load not or pass return None True False`.
- Python-reserved words lexed as keyword tokens so they can be reported:
  `as assert async await class del except finally from global import is nonlocal raise try while with yield`
  (`StarlarkTokenSets.RESERVED_KEYWORDS`, `L/starlark/elements/StarlarkTokenSets.kt:64`).
- `type` is a soft keyword: lexed as IDENTIFIER, parser converts to `TYPE_KEYWORD` (`StarlarkParserUtil.softTypeKeyword`).
- Operators include `** -> ... //= <<= >>= ~ & | ^` etc.
- Anything else -> `BAD_CHARACTER`.

### 3.2 Indent-aware lexer — `L/starlark/lexer/StarlarkIndentingLexer.kt` (+ `IndentStack.kt`, `PendingTokens.kt`)
Wraps the JFlex lexer and injects synthetic tokens: `STATEMENT_BREAK` (end of logical line), `INDENT`, `DEDENT`,
`INCONSISTENT_DEDENT`. Algorithm (class KDoc lines 11-26, helpers lines ~180-267):
- Line breaks inside open brackets do not end the logical line and do not count for indentation.
- Tab advances indent to next multiple of 8 (`nextTabStop`). Line continuation stops indent counting.
- **Bracket recovery** (`endsBrackets`): unclosed brackets are force-closed before the next line if
  (a) text ends, (b) next significant token is in `KEYWORDS_OUTSIDE_BRACKETS`
  (`break continue def elif load pass return ...`), or (c) the next line starts with an operand directly after an
  expression end (e.g. `x = f(a⏎y = 2`) and is not indented deeper than the line of the outermost open bracket
  (unless the logical line is a compound header `def/elif/else/for/if`).
- Closing bracket closes the nearest matching opener and everything inside it; unmatched closers close nothing.
- Must start at offset 0 (no incremental relexing); the plain `StarlarkHighlightingLexer` (= JFlex only) is used
  for syntax highlighting and the words index.

This is the main reason a naive tree-sitter-python-style grammar differs: hirschgarten has very forgiving recovery
for half-typed BUILD files.

---

## 4. Starlark parser and PSI

### 4.1 Grammar — `L/starlark/parser/Starlark.bnf` (441 lines, Grammar-Kit; spec link to bazelbuild/starlark spec.md)
Helper predicates in `L/starlark/parser/StarlarkParserUtil.kt` (`withoutBracketGroups`, `softTypeKeyword`,
`missingComma`, `statementExpected`, `indentExpected`, `statementEnd`, `expectColon`, `atLineStart`, `atSameLine`,
`unexpectedIndent`, `unexpectedStatementToken`). Error messages in
`intellij.bazel.languages/resources/messages/StarlarkBundle.properties` (`parser.*`).

Top-level structure:
- `starlark_file ::= file_item*`; statements: `if_statement`, `for_statement`, `function_declaration`, simple lines
  separated by `;`. Simple statements: `pass/break/continue/return/load/type_alias/expression_statement`.
- `expression_statement` upgrades to `assignment_statement`, `aug_assignment_statement` or
  `type_declaration_statement` (`x: T`, `x: T = v`) via `upper` rules.
- `load_statement ::= 'load' '(' filename_load_value (',' (named_load_value | string_load_value))* ')'`.
  `named_load_value ::= IDENTIFIER '=' STRING` (alias), `string_load_value ::= STRING`. A load with no symbols parses
  (inspection reports it).
- `function_declaration ::= 'def' IDENTIFIER type_parameter_list? parameter_list return_type_annotation? ':' suite`.
  Parameters: `mandatory`, `optional (x=default)`, `variadic (*args)`, `keyword_only_boundary (*)`,
  `keyword_variadic (**kwargs)`, each optionally type-annotated (`x: T`). Lambdas have no annotations.
- Type syntax (Bazel 9+ experimental): `type Alias[T] = expr`, `def f[T](x: list[T]) -> T:`.
- Expression precedence cascade (lowest -> highest): tuple (bare `a, b`) -> lambda / conditional `x if c else y`
  -> `or` -> `and` -> `not` -> comparisons (`== != <= >= < > in not in`, chained accepted and later reported)
  -> `|` -> `^` -> `&` -> `<< >>` -> `+ -` -> `* / // %` -> unary `+ - ~` -> `**` (accepted, reported as unsupported)
  -> postfix (`.name`, call `(...)`, subscription/slice `[...]`) -> atoms.
- Atoms: reference, int, float, string/bytes, `None/True/False`, parenthesized/tuple/generator (generator reported),
  list literal / list comprehension, dict literal / dict comprehension (`**d` accepted, reported), `...` (ellipsis,
  only valid in types).
- Call arguments: `argument_expression` (positional), `named_argument_expression` (`name = expr`),
  `star_argument_expression` (`*x` / `**x`).
- "Fake" node types created via `elementType`: `assignment_statement`, `aug_assignment_statement`,
  `type_declaration_statement`, `binary_expression`, `slice_expression`, `generator_expression`,
  `list_comp_expression`, `dict_comp_expression`.

### 4.2 PSI classes — `L/starlark/psi/**` (~70 classes)
Key ones and the helper methods the smart features use:
- `StarlarkFile` (`psi/StarlarkFile.kt`): `getBazelFileType()`, `isBuildFile()`, `getTargetRules()` (top-level
  expression-statement calls that are rule targets), `findTargetRule(name)` (cached map name -> first call with that
  `name`), `searchInLoads`, `searchInFunctionCalls`.
- `StarlarkCallExpression` (`psi/expressions/StarlarkCallExpression.kt`): a call is a **rule target** iff it has a
  `name = "<string literal>"` named argument AND the file is a BUILD file (`isRuleTarget()`). It then acts as a
  named element (name = value of `name`, name identifier = the string literal; rename edits the literal).
  `isBazelFileTopLevelCall()` = direct child of an expression statement at file top level in a BUILD or MODULE file.
  Helpers: `getCalledFunctionName()` (text of a plain reference callee), `getArgumentList()`, `getTags()`.
- `StarlarkStringLiteralExpression`: `getStringContents()` (unquoted, via `StarlarkQuote`),
  `getStringContentsOffset()`, `isRaw()`, `isTargetNameAttributeValue()`, `isUseExtensionArgument()`. It is a language
  injection host (escaper `StarlarkStringLiteralEscaper.kt`).
- Named elements: function declarations, parameters, type parameters, type aliases, `named_load_value`, and
  `StarlarkReferenceExpression` when it binds (assignment / for target).
- Binding analysis: `L/starlark/psi/StarlarkBindings.kt` — `boundNames()` destructures tuples/lists/parens/stars;
  `bindingSite()` returns the assignment/for/comprehension that binds a name; `_` never binds.

---

## 5. Syntax highlighting and color settings

### 5.1 Lexical highlighting — `L/starlark/highlighting/StarlarkSyntaxHighlighter.kt`
Token -> key map:
- KEYWORD: `def lambda if elif else for in return break continue pass load from or and not None True False`
  (note: other reserved words are NOT colored).
- SEMICOLON `;`, COMMA `,`, DOT `.`, PARENTHESES `( )`, BRACKETS `{ }` (note: `[ ]` are not mapped).
- NUMBER: INT, FLOAT. STRING: STRING, BYTES. IDENTIFIER, LINE_COMMENT.

Keys (`StarlarkHighlightingColors.kt`), all falling back to platform defaults:
`STARLARK_KEYWORD, STARLARK_STRING, STARLARK_NUMBER, STARLARK_COMMENT, STARLARK_SEMICOLON, STARLARK_COMMA,
STARLARK_DOT, STARLARK_PARENTHESES, STARLARK_BRACKETS, STARLARK_IDENTIFIER, STARLARK_FUNCTION_DECLARATION,
STARLARK_NAMED_ARGUMENT (no fallback), STARLARK_TYPE_PARAMETER`.

### 5.2 Semantic highlighting — `C/languages/starlark/highlighting/StarlarkSemanticHighlighting.kt`, applied by `C/languages/starlark/annotation/StarlarkFunctionAnnotator.kt`
- `type` soft keyword -> KEYWORD.
- `name` and `=` of a named argument (`name = value` inside a call) -> NAMED_ARGUMENT.
- Identifier of `def` -> FUNCTION_DECLARATION; type parameter declarations and their uses in types -> TYPE_PARAMETER.
- **Callee identifier of a top-level call in BUILD or MODULE.bazel** (`cc_library(...)`, `bazel_dep(...)`) ->
  FUNCTION_DECLARATION.

### 5.3 Color schemes — `intellij.bazel.languages/resources/colorSchemes/*.xml`
Only overrides: `STARLARK_NAMED_ARGUMENT` = `4A86E8` (Default), `467CDA` (Darcula), `56C1D6` (Dark / Islands Dark),
`00AAFF` (High contrast); `STARLARK_TYPE_PARAMETER` = `20999D` (Darcula).
Color settings page demo text in `L/starlark/highlighting/StarlarkColorSettingsPage.kt`.

OpenIDEA mapping: `syntax-provider.token.kind` (`openidea:wit/exports.wit:36-48`) supports `keyword, string, number,
comment, function, function-call, builtin, variable, property, attribute, operator, punctuation, ...`. Named argument
-> `property` or `attribute`; BUILD top-level callee -> `function-call`/`builtin`. Richer semantic tokens via
`semantic-tokens-provider.semantic-tokens` (`openidea:wit/semantic.wit:30`).

---

## 6. Editor basics

| Feature | Source | Behavior |
|---|---|---|
| Commenter | `L/starlark/commenter/StarlarkCommenter.kt` | Line prefix `"# "`, no block comments. |
| Brace matcher | `L/starlark/matching/StarlarkBraceMatcher.kt` | Pairs `()`, `[]`, `{}`; auto-pair allowed before whitespace, comment, `:`, `,`, closers, `{`, EOF. |
| Quote handler | `L/starlark/matching/StarlarkQuoteHandler.kt` | Auto-close quotes for STRING/BYTES tokens. |
| Folding | `L/starlark/folding/StarlarkFoldingBuilder.kt` | Folds every parenthesized expr `(...)`, list `[...]`, call `fn(name)` placeholder = `"<callee>(<name attr>)"`, e.g. `java_library(lib)`. Custom `# region` / `# endregion` comment folding, roots limited to file or one statement list. Note: dicts are NOT folded explicitly (placeholder `{...}` only as fallback). Tests: `pluginTests/testData/starlark/folding/*.bzl`. |
| Enter between braces | `L/starlark/indentation/StarlarkEnterBetweenBracesHandler.kt` | Also treats `[` `]` as a brace pair. |
| Line indent | `L/starlark/indentation/StarlarkLineIndentProvider.kt` | If previous significant token (skipping whitespace/comments) is an open bracket or `:`, new line indent = indent of that line + one indent unit (code-style INDENT_SIZE). Otherwise defer to default. |
| Extend selection | `C/languages/starlark/actions/StarlarkStringLiteralSelectioner.kt` | Adds "string contents without quotes" step. -> OpenIDEA `selection-ranges` (`openidea:wit/language-features.wit:99`). |

---

## 7. Builtin rule/function definitions (the key data asset)

### 7.1 Files (copy as-is; Apache-2.0)
- `intellij.bazel.core/resources/bazelSignatures/builtins/builtins@{7.5.0,7.6.0,7.7.0,8.0.0,8.1.0,8.2.0,8.3.0,8.4.0,8.4.1,8.5.0,8.6.0,9.0.0,9.0.1,9.1.0,9.2.0,9.3.0,10.0.0}.json`
  (1.2–1.55 MB each). Generated from the Bazel source tree's API exporter, so docs are Bazel's own (Apache-2.0).
- `intellij.bazel.core/resources/bazelSignatures/rules_go@v0.61.1.json` (7 rules: `go_binary, go_cross_binary,
  go_library, go_path, go_reset_target, go_source, go_test`).
- `intellij.bazel.core/resources/bazelSignatures/rules_kotlin@v2.4.0.json` (15: `define_kt_toolchain,
  kotlin_repositories, kt_compiler_plugin, kt_javac_options, kt_jvm_binary, kt_jvm_import, kt_jvm_library,
  kt_jvm_test, kt_kotlinc_options, kt_ksp_plugin, kt_plugin_cfg, kt_register_toolchains, ktlint_config,
  ktlint_fix, ktlint_test`). These come from rules_go / rules_kotlin stardoc (both Apache-2.0).

### 7.2 Schema (Kotlin: `BazelGlobalFunction` / `BazelGlobalFunctionParameter`, `C/languages/starlark/bazel/BazelGlobalFunctions.kt:37-67`)
```jsonc
[ {
  "name": "cc_library",                 // global symbol name
  "doc": "<html string>",               // optional, HTML (links are bazel.build-relative, e.g. /concepts/labels)
  "environment": ["BUILD"],             // subset of BZL, BUILD, MODULE, REPO, VENDOR
  "params": [ {
     "name": "srcs",                    // "*args"/"**kwargs" prefixed with * / ** for varargs
     "doc": "<html>",                   // optional
     "defaultValue": "[]",              // optional, Starlark source text
     "named": true, "positional": false, "required": false,
     "aliases": []                      // e.g. "applicable_licenses" for "package_metadata" (Bazel >= 8)
  } ],
  "returnType": "DefaultInfo"          // optional; absent/NoneType => statement-like function
} ]
```
builtins@9.3.0.json stats: 143 functions; environments: BUILD 100, BZL 53, MODULE 43, REPO 29, VENDOR 29;
1512 params. Includes native rules (`cc_*`, `java_*`, `py_*`, `sh_*`, `proto_library`, `genrule`, `filegroup`,
`alias`, `config_setting`, `platform`, `toolchain`, `test_suite`, ...), BUILD functions (`glob`, `select`,
`package`, `exports_files`, `licenses`, `package_group`, `subpackages`, `package_name`, `repository_name`, ...),
.bzl functions (`rule`, `aspect`, `provider`, `macro`, `struct`, `depset`, `transition`, `repository_rule`,
`module_extension`, `tag_class`, `subrule`, `exec_group`, `Label`, providers like `DefaultInfo`, `OutputGroupInfo`, ...),
Starlark core (`len, range, dict, list, str, int, sorted, zip, ...`), MODULE.bazel (`module, bazel_dep,
use_extension, use_repo, use_repo_rule, register_toolchains, *_override, inject_repo, override_repo, include`),
REPO/VENDOR (`repo`, `ignore_directories`, `pin`, `vendor`... ), plus a synthetic `load` entry.

**Not included:** methods/fields of types (`ctx.actions`, `native.*`, `repository_ctx`, `attr.*`, `str.format`...).
The generator only exports `globalList` entries that have a callable
(`tools/bazel_signatures/builtins/src/.../BazelBuiltinSignaturesGenerator.kt`, `toFunctionSignature`). A Rust port could
extend the same `builtin.pb` export to include types/members.

### 7.3 Version selection — `C/languages/starlark/bazel/BazelBuiltinFunctionProvider.kt`
Bazel release from last sync's `bazel info release`; before sync, from `.bazelversion` in project root; pick the
greatest shipped version `<=` project version; if older than all, earliest; if unknown, latest.
`BUILTIN_AVAILABLE_VERSIONS` list at the bottom of the file.

### 7.4 Merging providers (`StarlarkGlobalFunctionProvider` EP)
Three providers: builtins (versioned), stardoc (rules_go + rules_kotlin, always on), and
`StarlarkTypeCheckFunctionsProvider` (synthetic `cast(type, value)` and `isinstance(value, type)` with env BZL,
only offered when type syntax is enabled — `C/languages/starlark/bazel/StarlarkTypeCheckFunctions.kt`).
`BazelGlobalFunctions.all(at)` = flatten, filter by `Environment.from(at)` and type-check gating, then
`associateBy(name)` (last provider wins on duplicate names). `by(name, at, ignoreEnv)` returns first env-matching
match, or with `ignoreEnv=true` any match (used by validation to report "not available in X").

Note: there is **no** load-awareness — `kt_jvm_library` is offered/validated in any BUILD file even without
`load("@rules_kotlin//kotlin:jvm.bzl", ...)`; and a user-defined/loaded symbol shadows a builtin only in validation
(`StarlarkGlobalFunctionInfoProvider.resolvesToValidTarget`).

### 7.5 Generators (for regenerating; not needed at runtime)
- `tools/bazel_signatures/builtins/...BazelBuiltinSignaturesGenerator.kt`: clone bazelbuild/bazel at tag, cherry-pick
  `90cd5cce011a8b9d3815df798b7a2fa3f205664c` for 8.x, apply `tools/bazel_signatures/builtins/resources/patches/api-exporter-enhancements@{7.5.0,8.0.0,9.0.0,10.0.0}.patch`
  (adds `ApiContext` MODULE/VENDOR/REPO, `Param.is_positional/is_named`, empty doc blocks for undocumented rules),
  `bazelisk build //src/main/java/com/google/devtools/build/lib:gen_api_proto`, parse
  `bazel-bin/src/main/java/com/google/devtools/build/lib/builtin.pb` with `tools/bazel_signatures/builtins/proto/patched_builtin.proto`,
  add synthetic `load`, param aliases (`common/.../RuleParamAliases.kt`), `name` doc default
  ("A unique name for this target.").
- `tools/bazel_signatures/stardoc/...StardocSignaturesGenerator.kt`: generates `starlark_doc_extract` targets for
  given `.bzl` files in a cloned ruleset, builds them, merges rules, and appends common/test/binary attributes from
  `tools/bazel_signatures/common/.../RuleCommonParams.kt` (926 lines of HTML docs for `aspect_hints,
  compatible_with, deprecation, exec_compatible_with, exec_properties, features, restricted_to, tags,
  target_compatible_with, testonly, toolchains, visibility, package_metadata, args, env, size, timeout, flaky,
  shard_count, local, ...`; copied from Bazel docs templates, Apache-2.0). Exact command lines for rules_go and
  rules_kotlin are in the KDoc of `C/languages/starlark/bazel/BazelStardocFunctionProvider.kt`.
- Alternative for Rust: same JSON could be produced by `starlark_doc_extract` for any ruleset at sync time (Bazel 7+),
  which would make load-aware completion of arbitrary rulesets possible.

---

## 8. Labels and repository mapping

### 8.1 Label model and parser — `intellij.bazel.commons/src/org/jetbrains/bazel/label/Label.kt`
Types: `ResolvedLabel(repo, packagePath, target)`, `RelativeLabel(packagePath, target)`, `SyntheticLabel`.
Repo: `Main` (`@` / no repo), `Canonical` (`@@name`), `Apparent` (`@name`).
Package: `Package(segments)` or `AllPackagesBeneath(segments)` (`/...`).
Target: `SingleTarget(name)`, `AllRuleTargets` (`:all`, `:...`), `AllRuleTargetsAndFiles` (`:*`, `:all-targets`),
`AmbiguousEmptyTarget` (no colon).

`LabelParser.parseImpl` (lines 241-286), exact algorithm:
1. Trim, strip all leading `@` -> `normalized`.
2. `repoName = normalized.substringBefore("//", "")`; `pathAndName = normalized.substringAfter("//")`.
3. `packagePath = pathAndName.substringBefore(":")`;
   `targetName = pathAndName.substringAfter(":", default = last segment of packagePath)`.
4. Target name containing a space -> error (parseOrNull returns null).
5. Package segments = split `/`, drop empty; trailing `...` -> `AllPackagesBeneath`.
6. Target kind: `*`/`all-targets` -> AllRuleTargetsAndFiles, `all`/`...` -> AllRuleTargets, contains `:` ->
   SingleTarget, else AmbiguousEmptyTarget. Wildcard package + single target -> error.
7. If original string has no `//` -> `RelativeLabel`. Else repo: empty -> Main, starts with `@@` -> Canonical,
   else Apparent.

Consequences for string literals: `":foo"` -> Relative(pkg=[], SingleTarget foo); `"foo.cc"` ->
Relative(pkg=[foo.cc], Ambiguous); `"sub/x.txt"` -> Relative(pkg=[sub,x.txt], Ambiguous); `"sub:x"` ->
Relative(pkg=[sub], SingleTarget x); hirschgarten resolves it as target `x` of sub-package `sub` (Bazel itself
does not accept a package part in a relative label, so this is a lenient extension). `"@foo"` -> no `//` -> RelativeLabel (repo dropped!). Note
`"@repo"` shorthand for `@repo//:repo` is not supported.

`singleTarget()` (`intellij.bazel.backend/src/org/jetbrains/bazel/workspace/BazelRepoMappingUtils.kt:173-179`):
Ambiguous -> last package segment (`//foo/bar` == `//foo/bar:bar`).

Validation for rename: `LabelValidator.isTargetNameValid` regex
`[a-zA-Z0-9!%\-@^_"#$&'()*+,;<=>?\[\]{}|~/.]+` (`intellij.bazel.commons/src/org/jetbrains/bazel/label/LabelValidator.kt`).

Display: `toShortString` (`BazelRepoMappingUtils.kt:183-206`): canonical -> apparent if known; omit `@` for Main;
omit `:target` if Ambiguous or equal to last package segment.

### 8.2 Repo mapping data — `intellij.bazel.commons/src/org/jetbrains/bazel/commons/RepoMapping.kt`
`BzlmodRepoMapping(canonicalRepoNameToLocalPath, apparentRepoNameToCanonicalName, canonicalRepoNameToPath,
nonLocalCanonicalRepoNames)` or `RepoMappingDisabled` (WORKSPACE mode / failure). Fallbacks: apparent->canonical
`{"" -> ""}`, canonical->path `{"" -> workspaceRoot}`.

Computation (`intellij.bazel.backend/src/org/jetbrains/bazel/server/bzlmod/RepoMapping.kt`):
1. Only when bzlmod enabled (`bazel info starlark-semantics` contains `enable_bzlmod`, default major >= 7;
   `C/../bazelrunner/BazelInfoResolver.kt` `parseStarlarkSemantics`).
2. `bazel mod dump_repo_mapping ""` -> JSON line per requested canonical repo: apparent -> canonical for the root
   module (`intellij.bazel.backend/src/org/jetbrains/bazel/bazelrunner/ModuleResolver.kt:305-335`; needs Bazel >= 7.1).
   Additionally asks transitively for `rules_kotlin`/`rules_scala` repos to get `rules_java`.
3. Paths: `""` -> workspace root; local repos (from `bazel mod show_repo`, `ShowRepoResult.LocalRepository`) ->
   `workspaceRoot.resolve(localPath)`; everything else -> `<output_base>/external/<canonical>`
   (lines 130-146). Later extended for repos referenced by synced targets (`extendRepoMapping`, lines 170-217).

### 8.3 Repo root of a file
`findContainingBazelRepo(file)` (`BazelRepoMappingUtils.kt:32-37`): nearest ancestor dir containing a file named
`MODULE.bazel`, `WORKSPACE`, `WORKSPACE.bazel` or `WORKSPACE.bzlmod`. (REPO.bazel is not considered.) External repos
fetched by Bazel have such a marker (Bazel writes a `REPO.bazel`/`WORKSPACE` into each external repo; verify for
module repos).

`calculateLabel(project, buildFile, targetName?)` (lines 40-85): package dir relative to containing repo root;
repo = canonical name whose path equals the repo root (Main if `""`).

### 8.4 Resolution algorithm — `C/languages/starlark/references/LabelResolveUtils.kt`
`resolveLabel(project, label, containingFile, acceptOnlyFileTarget)` (lines 31-52):
1. **ResolvedLabel** (`//`, `@x//`, `@@x//`): `findReferredPackage` (152-168):
   convert to canonical (`toCanonicalLabel`: apparent -> canonical via mapping; unknown apparent => fail);
   if repo is Main and we have a containing file -> repo root = `findContainingBazelRepo(containingFile)` (so `//x`
   written inside an external repo resolves within that external repo); else repo root =
   `canonicalRepoNameToPath[canonical]`. Package dir = repoRoot / segments. BUILD file = `BUILD.bazel` or `BUILD` in it.
2. **RelativeLabel** (`resolveRelativePackageOrSourceFile`, 119-131): containing package = nearest ancestor dir of the
   containing file that has a BUILD file (`findContainingPackage`, 133-136); `referred = pkgDir / packagePath`.
   If `referred` is a regular file and target is Ambiguous -> that **source file**. If it's a directory with a
   BUILD file -> treat as BUILD file of that sub-package.
3. With a BUILD file:
   a. unless `acceptOnlyFileTarget` (true inside `load()`): `buildFile.findTargetRule(singleTarget.name)` ->
      the rule call PSI (target `name = "..."` literal).
   b. else/then: file `buildFileDir / targetName` (may contain `/`) -> PSI file (source file, .bzl).
   c. fallback: the BUILD file itself (macro-generated targets), unless `acceptOnlyFileTarget`.

`resolveFileTargetToVirtualFile` (61-80) — VFS-only variant used by indexes/inspections; returns only regular files
(tests: `pluginTests/test/.../references/ResolveFileTargetToVirtualFileTest.kt` — 11 cases: `//pkg:file.bzl` OK,
`//pkg:subdir` null, `//pkg:subdir/nested.bzl` OK, `//pkg/file.bzl` null, `:file.bzl` OK, `subdir` null,
`subdir/nested.bzl` OK, `//...` null, `//pkg:target` null unless a file named `target` exists).

Integration test with external repos: `integrationTests/test/org/jetbrains/bazel/tests/starlark/ExternalRepoResolveTest.kt`
on project `integrationTests/testProjects/starlarkResolveTest` (load from `@rules_kotlin//kotlin:jvm.bzl`, navigation
inside the external repo `//kotlin/internal:opts.bzl`, macro-generated targets fall back to BUILD file).

Not handled: `select()` keys get the generic label reference (fine); `@repo` shorthand; `Label("...")` in .bzl
resolves relative to the .bzl's package (same algorithm via containing file — OK); `package_group` packages;
labels with `$(location ...)`; WORKSPACE-mode external repos (no mapping -> only Main works).

### 8.5 bindToElement / file move — `BazelLabelReference.bindToElement` (lines 65-86)
When a referenced file is moved, recompute label = `@@canonical//package:relative/path` from the file's repo root and
nearest BUILD file, then `toShortString` (apparent form) and replace string contents. `handleElementRename`
(88-104) replaces only the file-name part after the last `/` (or after `:`).

---

## 9. References / go-to-definition (by syntactic position)

Dispatcher: `C/languages/starlark/references/StarlarkReferenceSupportImpl.kt:23-104`.

**Reference expressions (identifiers):**
| Position | Reference class | Resolves to |
|---|---|---|
| binding occurrence (`x = ...`, `for x in`) | `StarlarkLocalVariableReference(soft=true)` | Earlier binding of the same name in the same scope (re-assignment -> first assignment). |
| `_` | none | — |
| qualified `a.b` | `StarlarkQualifiedReferenceExpressionReference` | If `a` resolves to an assignment of `struct(...)` (or a named arg whose value is `struct(...)`), resolve `b` to the `b = ...` keyword argument (or further to what its value references). Completion offers struct field names. |
| callee of `glob(...)` | `StarlarkGlobReference` (poly) | All files matched by the glob (section 9.3). |
| callee of other call (not before `.`) | `StarlarkFunctionCallReference(soft)` | Scope lookup of the name (def / loaded symbol / variable). Special: `archive_override` / `git_override` resolve to the `bazel_dep(name = <module_name>)` call in the same file. |
| any other read | `StarlarkLocalVariableReference(soft=false)` | Scope lookup (section 10). |

**Arguments:** positional `StarlarkArgumentReference` (resolve null; completion of named params of user `def`);
named `StarlarkNamedArgumentReference` -> parameter of the resolved user function with that name, else its
`**kwargs`. Additionally a symbol reference `BazelGlobalFunctionArgumentReference` -> documentation symbol of the
builtin parameter (name or alias). Call expressions get `BazelGlobalFunctionReference` (doc symbol of the builtin).

**String literals** (in order):
1. Inside a list literal that is the value of `visibility =` or `default_visibility =` -> `StarlarkVisibilityReference`
   (never resolves; completion only).
2. Filename of `load(...)` -> `BazelLabelReference(soft)` with `acceptOnlyFileTarget = true` (resolves to the .bzl file).
3. Arguments of `use_extension("<label>", "<name>")`: first arg -> label reference to the .bzl; second ->
   `StarlarkLoadReference` (symbol inside that .bzl).
4. Symbol strings of `load(...)` (`"sym"` or `alias = "sym"`) -> `StarlarkLoadReference`: resolve loaded file, then
   top-level name lookup in that file (`SearchUtils.searchInFile(loadedFile, NameProcessor)`).
5. Every other string literal -> `BazelLabelReference(soft)` (`C/languages/starlark/references/BazelLabelReference.kt:44-200`).
   `resolve()` returns null when not a Bazel project or when the literal is the `name = "..."` argument; else
   `Label.parseOrNull(contents)` and `resolveLabel(...)` (section 8.4); `acceptOnlyFileTarget` = literal is inside
   any `load` statement.
6. Java module adds `StarlarkClassnameReference` for values of `classname, main_class, test_class, processor_class,
   genclass, tag_class` (`java/intellij.bazel.java.core/src/languages/starlark/bazel/StarlarkClassParametersProvider.kt`)
   -> JVM class (needs Java index; out of scope unless OpenIDEA exposes symbol search).

Go: `golang/.../resolve/StarlarkGoPackageNavigationProvider.kt` — Go import -> BUILD rule via `resolveLabel`.

### 9.3 Glob — `C/languages/starlark/globbing/StarlarkGlobCall.kt`, `StarlarkGlob.kt` (543 lines, port of Bazel UnixGlob, Apache-2.0)
- include = `include=` kwarg or first positional list; `exclude=`; `exclude_directories` (only literal `0` disables,
  default exclude dirs); `allow_empty` literal True/False, else default `true` if Bazel major < 8, else `false`.
- Base = BUILD file's directory; directory filter: do not descend into sub-packages (dirs with a BUILD file).
- Patterns: `*`, `?`, `**` as whole segment = recursive; no `[a-z]` ranges.
- Cached per call until PSI modification.

---

## 10. Name resolution / scoping — `C/languages/starlark/references/SearchUtils.kt`
Implements the Starlark spec's lexical scoping
(https://github.com/bazelbuild/starlark/blob/6dd78ee/spec.md#name-binding-and-variables):
- Scope roots: file, function (`def`/`lambda`). Parameter defaults and return annotations belong to the enclosing scope.
- `for` statement body is a scope root only when coming from inside its statement list; loop variables visible inside,
  or after the loop when the reference is textually after it.
- Comprehensions: first `for`'s iterable resolves in outer scope; later clauses in comprehension scope.
- File scope processes `load` bindings first, then all top-level statements in order (binding before use is not required
  for resolution — "referenced before assignment" is an inspection).
- Type expressions: separate namespace; type aliases are values only on Bazel >= 10 with type checking
  (`isStarlarkTypeAliasValue`).
- Processor stops at first match; `StarlarkResolveProcessor` follows `string_load_value` to the symbol in the loaded file.

There is **no global cross-file index of definitions**; cross-file navigation is only via `load()` and labels.

---

## 11. Completion

| Contributor (file in `C/languages/starlark/completion/`) | Trigger position | Items |
|---|---|---|
| `BazelGlobalFunctionCompletionContributor` | identifier that is not a binding, not after `.`, not in comment | All builtins/stardoc functions for the file's environment. In statement position (expression statement or callee of top-level-statement call): all; elsewhere: only functions with `returnType`. Insert: `name(<caret>)` (ParenthesesInsertHandler WITH_PARAMETERS); for `glob`, `exports_files`, `licenses`: `name([" <caret> "])`. |
| `StarlarkArgumentCompletionContributor` | identifier inside an argument list | If callee is a builtin: its params minus already-passed (by name/alias), priority 1.0. Insert for named params: `name = <caret>,`, or `name = ""/[]/{}` with caret inside when default is `''`, `""`, `[]`, `{}`. Else (user function): `name = ` items for its named parameters. |
| `StarlarkParamsCompletionContributor` | after `*` / `**` inside a `def` parameter list | `args` / `kwargs`. |
| `BazelDepCompletionContributor` | string inside `bazel_dep(name=...)` / `(version=...)` | BCR module names; versions (newest first) for the module named in `name` (section 22). |
| `StarlarkCompletionConfidence` | — | No auto-popup inside numeric literals. |
| Reference variants (`StarlarkLocalVariableReference.getVariants`) | identifiers | All names visible in scope (`StarlarkCompletionProcessor`: named elements + load symbols). |
| `StarlarkLoadReference.getVariants` | `load("...", "<caret>")` | Top-level names of the loaded file (quoted). |
| `BazelLabelReference.getVariants` (lines 54-63) | string literals | **File completion** when inside `srcs=[...]`, `hdrs=[...]` or `src="..."`: all non-BUILD files under the BUILD file's directory, recursively, skipping sub-packages and excluded dirs, as paths relative to the package. **Target completion** when string is inside any list literal: all synced target short labels (`targetStorage.allTargetShortLabels`). **load() filename / use_extension first arg**: all `.bzl` files in all known repos as short labels (`getCanonicalRepoNameToBzlFiles`, `C/languages/starlark/references/BazelBzlFileService.kt`, computed once per sync: walk every repo root, skip excluded roots and nested repo roots, label = `@@repo//pkg:relpath`). Lookup inserts `"label"` and removes a duplicate closing quote. |
| `StarlarkVisibilityReference.getVariants` | strings in `visibility`/`default_visibility` lists | `//visibility:public`, `//visibility:private` (priority 1), and for each synced target `T`: `T`, `T:__pkg__`, `T:__subpackages__` (sic — built from target labels, not packages). |
| Java: `StarlarkClassnameCompletionContributor` | class-name params | Packages/classes by FQN prefix. |

Gaps worth fixing in a port: target completion is not prefix/package aware (does not offer `:local` targets parsed
from the current BUILD file before sync); no completion of loaded symbol names from un-loaded rulesets; no member
completion (`ctx.`).

---

## 12. Documentation (hover / quick doc)
- Builtin function: `C/languages/starlark/documentation/BazelGlobalFunctionDocumentationTarget.kt` renders
  `<pre>name(p1, p2 = default, ...)</pre><hr/>{doc HTML}` with highlighting colors.
- Builtin parameter: param `doc` HTML only (`BazelGlobalFunctionArgumentDocumentationTarget.kt`).
- Rule target call (a BUILD target, or a label string resolving to one): `BazelRuleCallDocumentationTarget.kt` shows
  the whole call source as highlighted HTML; string literals that resolve to other rule targets become links
  (`psi_element://<label>` protocol, `StarlarkPsiToHtml.kt`) resolved by `BazelRuleCallDocumentationLinkHandler.kt`.
  Presentation location = BUILD file path relative to project.
- Bazelrc / projectview flags: `PV/bazelrc/documentation/BazelFlagDocumentationTarget.kt` (flag help, value help,
  default, commands, tags).
- Projectview sections: `PV/projectview/documentation/ProjectViewSectionDocumentationTargetProviders.kt`, text from
  `intellij.bazel.projectview/resources/messages/BazelProjectViewBundle.properties` keys
  `bazel.language.projectview.docs.<section>`.
- BazelQuery functions: `C/languages/bazelquery/documentation/BazelQueryFunctionDocumentationTarget.kt`.

OpenIDEA: `hover-provider.hover` (`openidea:wit/hover.wit:28`). Doc HTML in the JSON contains bazel.build-relative
links (`/concepts/labels`, `#common.tags`) — prefix with `https://bazel.build` when converting to Markdown.

---

## 13. Annotators (`C/languages/starlark/annotation/`)

| Annotator | Condition | Severity / message |
|---|---|---|
| `StarlarkStringAnnotator` (`.kt`, 48 lines) | String literal unterminated: triple-quoted with length < 6 or different 3-char ends; single-quoted with length 1, first != last, or odd count of backslashes before the last char | ERROR "Missing closing triple quote" / "Missing closing quote [x]" |
| `StarlarkLoadAnnotator` | Load symbol string whose file resolves to a Starlark file but symbol does not resolve | ERROR "Unresolved reference: x" |
| | Load filename resolving to a non-Starlark-parsed file because too large | INFO + help link |
| `StarlarkGlobAnnotator` | `glob(...)` resolves to empty set and empty not allowed | ERROR on callee "Glob expression resolves to an empty set of files", fix `allow_empty = True` |
| | an include pattern string matches nothing | WARNING on string, same fix |
| `StarlarkDeclarationAnnotator` (111 lines) | Unused declaration: function, variable, parameter (not `*args/**kwargs`), named load value, type alias, type parameter. Top-level names are "used" if any file loads them (`StarlarkLoadsIndex.isLoaded`); `_`-prefixed non-top-level names are exempt; reassignments count as unused only if the first binding is unreferenced. | WEAK_WARNING, grayed "{Kind} \"name\" is never used" |
| `StarlarkFunctionAnnotator` | semantic colors (section 5.2) | silent INFO |

---

## 14. Inspections (all `LocalInspectionTool`, group "Starlark"; files in `C/languages/starlark/inspection/`; descriptions in `intellij.bazel.core/resources/inspectionDescriptions/<ShortName>.html`; messages in `intellij.bazel.languages/resources/messages/StarlarkBundle.properties`)

| Inspection | What it reports (message keys `inspection.description.*`) |
|---|---|
| `StarlarkFunctionDeclarationInspection` | `def` in BUILD / WORKSPACE / MODULE files. |
| `StarlarkStatementContainerPlacementInspection` | `for`/`if` statements at top level (any file) or in BUILD/WORKSPACE (with tailored messages). |
| `StarlarkLoadPlacementInspection` | `load` in MODULE.bazel; `load` not at top level; in .bzl files `load` after another non-load statement (docstring allowed). BUILD/WORKSPACE exempt from the order rule. |
| `StarlarkLoadParametersInspection` | load without filename; without symbols; duplicate local name. |
| `StarlarkLoadPrivateSymbolInspection` | loading `_private` symbols. |
| `StarlarkLoadCycleInspection` (143 lines) | cyclic `.bzl` loads: project-wide graph from `StarlarkLoadEdgesIndex` (`.bzl` -> loaded `.bzl` labels), resolve with `resolveFileTargetToVirtualFile`, Tarjan SCC (`C/languages/starlark/utils/GraphUtils.kt`), flag load strings whose target is in the same cyclic component. |
| `StarlarkControlFlowContextInspection` | `break`/`continue` outside `for`; `return` outside function. |
| `StarlarkFunctionParameterValidationInspection` | duplicate param names; mandatory after optional; more than one `*args`; params after `**kwargs`; bare `*` not followed by keyword-only params. |
| `StarlarkFunctionCallValidationInspection` (204 lines) | Argument order (positional after named/`*`/`**`; `*` after `**`; multiple `**`; anything after `**kwargs`). Against signature (builtin JSON for top-level-file calls not shadowed by a resolvable symbol, else user `def`/lambda incl. loaded ones): unknown named param (unless `**kwargs`), duplicate/multiple values, positional-only param passed by name, too many positionals, missing required (skipped when `*x`/`**x` present). Environment availability ("Function 'x' is not available in BUILD. Available in: BZL"). `git_override`/`archive_override` without matching `bazel_dep`. Algorithm details in section 14.1. |
| `StarlarkVariableUsageInspection` (317 lines) | "Variable 'x' is not defined" (not bound in any scope, not a known builtin name, not resolvable); "{global/local/free} variable 'x' is referenced before the assignment" (offset-based per-scope first-assignment tables, also catches calls to functions using globals before the global is assigned). |
| `StarlarkBindingConflictInspection` (208 lines) | top-level re-declaration (`'x' redeclared at top level`) and cross-kind conflicts (load vs def vs assignment); excluded for BUILD and WORKSPACE files; quick fix "Show conflicting declarations" (navigate). |
| `StarlarkInvalidAssignmentTargetInspection` | assigning to non-assignables; augmented assignment to tuple/list. |
| `StarlarkAssignmentArityMismatchInspection` | `a, b = 1, 2, 3` literal arity mismatch. |
| `StarlarkRecursionInspection` | direct or mutual recursion among functions of the same file (call graph + SCC; Starlark forbids recursion). |
| `StarlarkCollectionMutationDuringIterationInspection` | mutating the collection being iterated by an enclosing `for`. |
| `StarlarkFrozenLoadedValueMutationInspection` | mutating a loaded (frozen) value: subscription assign, augmented assign, or mutating method (`append`, `update`, ... by static value kind, `C/languages/starlark/utils/StarlarkMutationUtils.kt`, `StarlarkStaticValueUtils.kt`). |
| `StarlarkInvalidDictKeyInspection` (181 lines) | duplicate literal keys; unhashable keys (list/dict literals). |
| `StarlarkUnsupportedPythonSyntaxInspection` | reserved Python keywords, `**` operator, chained comparisons, generator expressions, unpacking `*x`/`**d`. |
| `StarlarkInvalidTypeSyntaxInspection` | type alias not at top level; `...` outside type expr; duplicate type params; type annotation on aug-assign; annotation with non-single-identifier LHS; annotation not at first binding; `isinstance` unsupported; `cast`/`isinstance` argument shape; reserved names when types enabled. |
| `StarlarkUnavailableTypeSyntaxInspection` | type syntax used where unavailable: not a `.bzl`; Bazel < 9; `--experimental_starlark_type_syntax` off; path not in `--experimental_starlark_types_allowed_paths` (semantics from `bazel info starlark-semantics`, `intellij.bazel.commons/src/org/jetbrains/bazel/commons/StarlarkTypeSemantics.kt`, `C/languages/starlark/types/StarlarkTypeSyntax.kt`). |
| `BazelVersionInspection` (language BazelVersion) | newer Bazel release available; fix rewrites file (section 25). |

`StarlarkHighlightingSyncHook` re-runs highlighting of open Starlark files after each sync (inspections depend on sync data).

### 14.1 Call validation algorithm (port verbatim)
```
params := signature; positionalIter := params.filter(positional)
for arg in args:
  named(n):   p := params.find(name==n || n in aliases)
              if p==null && !any(kwargs): error "Cannot find a parameter with name: n"
              elif p.name in matched: error duplicate/multiple values
              elif !p.named: error "positional only"
              else matched += p.name (or kwargsFound if p==null)
              onlyKeywordsNow = true
  positional: if onlyKeywordsNow: skip
              if no expected: error "Too many positional arguments"
              matched += expected.name; if !expected.isVarArgs: advance
  *x / **x:   onlyKeywordsNow = true; mark unknown positional/keyword
missing := params.filter(required && !matched && !(kwargs && kwargsFound) && !(positional && unknownPositional) && !(named && unknownKeywords))
```

---

## 15. Quick fixes
- `C/languages/starlark/quickFixes/StarlarkGlobAllowEmptyQuickFix.kt`: insert `allow_empty = True` as last argument
  (adds `, ` / space as needed). Golden files: `pluginTests/testData/starlark/quickFixes/*.bzl{,.after}`.
- Bazelrc: `DeleteFlagUseFix` (remove NO_OP flag), `RenameFlagNameFix` (old name -> new name) in
  `C/languages/bazelrc/quickfix/`.
- BazelVersion: "Update version".
- ProjectView: `MergeIntoSectionQuickFix`, `ReplaceWithIndexQuickFix`, suppression comment actions.
- OpenIDEA: return as `code-action` with `edits` from `providers.code-actions` (`openidea:wit/providers.wit:75`).

---

## 16. Find usages, indexes, rename

### 16.1 Indexes (`C/languages/starlark/index/`)
- `StarlarkLoadsIndex` (`starlark.loads`): key = loaded symbol name, value = list of load filename labels (as written),
  for every Starlark file. `isLoaded(element, scope)`: some file loads `name` from a label that resolves (VFS) to the
  element's file.
- `StarlarkLoadEdgesIndex` (`starlark.load.edges`): for `.bzl` files only: file URL -> list of loaded `.bzl` labels.

### 16.2 Searchers
- `BazelTargetReferenceSearcher.kt`: for a rule target call, search BUILD files containing all words of
  `package segments + target name` in strings; for each string literal (except `name=` values) whose content contains
  the target name and whose reference resolves to the same call -> usage. Own BUILD file always searched.
- `StarlarkFileUsageSearcher.kt`: usages of any file: (1) Starlark files with the file name in a string, whose label
  resolves (file-only) to the file; (2) `glob()` calls in the nearest BUILD file whose matcher matches the file.
- `StarlarkStringUsageSearcher.kt`: named Starlark elements also searched as words in strings (load symbol strings).
- `StarlarkUseScopeOptimizer.kt`: restrict to defining file + files that load the element (via `StarlarkLoadsIndex`).
- `StarlarkFileUseScopeEnlarger.kt`: any non-Starlark file can be referenced from any Starlark file.
- Usage types: "Usage in load statement" vs "Usage in code" (`StarlarkUsageTypeProvider.kt`).
- Words scanner: identifiers, comments, strings via the highlighting lexer (`StarlarkFindUsagesProvider.kt`).

### 16.3 Rename (`C/languages/starlark/rename/`)
- Variables/functions/params: replace identifier; references in load strings rewritten by `StarlarkLoadReference.handleElementRename`.
- Rule target: renames the `name = "..."` literal (`StarlarkCallExpression.setName`), and every label string that
  resolved to it (`BazelLabelReference.handleElementRename` replaces the part after `:`/last `/`). Validator:
  `LabelValidator.isTargetNameValid`. Conflict: another target with the new name in the same BUILD file.
- Named-element conflicts: same name in same or enclosing scope, same namespace (value vs type).
- String content edits go through `StarlarkStringLiteralManipulator.kt` (re-escapes; raw strings stay raw when possible).
- File rename/move: label strings updated via `bindToElement` (section 8.5). Test: `RefactorFileWithReferencesTest.kt`.

OpenIDEA mapping: `document-indexer.index` (`openidea:wit/indexing.wit:9-63`) is a natural fit: emit `definitions`
keyed by canonical label (`@@repo//pkg:name` for `name = "..."` literals; `@@repo//pkg:path` for files at range 0..0;
`<bzl label>#<symbol>` for top-level .bzl symbols) and `references` keyed by resolved canonical labels of string
literals / load symbols. The host then provides Go to Declaration, Find Usages and Rename across files
(limits: 4,096 anchors per document). In-file scoping (locals) via `providers.definition`
(`openidea:wit/providers.wit:82`), `language-features.document-highlights`, and `rename-provider.rename`
(`openidea:wit/rename.wit:30-34`).

---

## 17. Structure view — `C/languages/starlark/structureView/StarlarkStructureViewFactory.kt`
Root = file; label shown as location for BUILD files (`//pkg`). Children, in file order: top-level `def`s,
top-level type aliases, all names bound by top-level assignments (destructured), and rule targets
(`name` as text, rule kind as gray location string, Bazel icon). Leaves only (no nesting). Alphabetical sorter
available. -> OpenIDEA `syntax-provider.outline` (`openidea:wit/exports.wit:51-63`) or `language-features.document-symbols`.

---

## 18. Formatting (buildifier)
- `C/languages/starlark/formatting/StarlarkFormattingService.kt` (AsyncDocumentFormattingService): only whole file.
  Requires trusted project and a buildifier path: setting `buildifierExecutablePath` if exists, else `buildifier`
  found on PATH (`intellij.bazel.commons/src/org/jetbrains/bazel/buildifier/BuildifierUtil.kt`,
  `intellij.bazel.commons/src/org/jetbrains/bazel/settings/bazel/BazelProjectSettings.kt:15-30`).
- Command: `<buildifier> --type=<build|bzl|module|workspace|repo|vendor>` (from `BazelFileType`), document text on
  stdin, cwd = project root (so `.buildifier-tables.json` is picked up). Exit 0 + non-empty stdout -> replace text;
  exit 0 + empty stdout -> "Document formatting has been ignored" hint; non-zero -> error with stderr.
- Format on save: `StarlarkFormattingActionOnSave.kt`, setting `runBuildifierOnSave` (default `true`).
- No built-in Starlark code formatter / code style beyond indentation.

OpenIDEA: either `languages/starlark.toml` `formatter = { tool = ... }` (see `openidea:languages/python.toml` line 3;
check what tools the host supports) or `language-features.format` (`openidea:wit/language-features.wit:89`) spawning
buildifier with a `process:` capability.

---

## 19. Run gutter markers — `C/ui/gutters/StarlarkRunLineMarkerContributor.kt`
On the callee identifier of each top-level call in a BUILD file that has a `name`: label = `calculateLabel(...)`;
actions: always "Build"; plus Run/Test/Debug when the target kind is executable (from synced target info, else guessed
from rule name via `TargetKindService.guessFromRuleName`). Icon: Execute if any run action, else Compile.
-> OpenIDEA `providers.line-markers` (icon `run`) / `language-features.gutter-actions`.

---

## 20. Language injection — `misc/intellij.bazel.sh/src/GenruleCommandShellInjector.kt`
Shell injected into `genrule(cmd = ..., cmd_bash = ...)`: value may be a string, `+` concatenation, `"sep".join([...])`,
or parenthesized; all literal parts joined into one injected shell document, other expressions replaced by a
placeholder. -> OpenIDEA `injections.injections` (`openidea:wit/injections.wit:15`).

---

## 21. Java / Go / other language hooks into Starlark
- Java/Kotlin class names in `main_class` etc. (section 9, 11).
- `BazelGoStrictDependenciesInspection` (golang module) — Go-side, not Starlark.
- Python: none Starlark-specific found.

---

## 22. bzlmod: Bazel Central Registry completion
- `C/languages/starlark/bazel/bzlmod/resolver/BazelCentralRegistryModuleResolver.kt`: module names =
  `GET https://api.github.com/repos/bazelbuild/bazel-central-registry/contents/modules` (entries with `type == "dir"`,
  sorted); versions = `GET .../modules/<name>/metadata.json` -> base64 `content` -> `{"versions": [...]}` reversed.
  Headers: `accept: application/vnd.github.v3+json`, `User-Agent: <product name>` (use a generic client name).
- Cache: `BazelModuleBcrCacheService.kt` (Caffeine in-memory + MVStore on disk `bzlmod/bcr-cache.mv`, expiring).
  Action "Refresh Modules from BCR" (`RefreshBcrModulesAction.kt`).
- Better alternative for a port: `https://bcr.bazel.build/modules/<name>/metadata.json` (static, no GitHub rate
  limit) — verify before use.

---

## 23. Starlark debugger (`C/debug/**`, overview `C/debug/StarlarkDebug.md`)
- Run config "Remote Starlark Debug" with a target label (`configuration/StarlarkDebugConfiguration.kt`, attribute
  `starlark_debug_target`).
- Start: pick free port; run `bazel build --nobuild --experimental_skylark_debug
  --experimental_skylark_debug_server_port=<port> <target>` (`intellij.bazel.backend/src/org/jetbrains/bazel/server/sync/ExecuteService.kt:148-159`,
  flags in `intellij.bazel.backend/src/org/jetbrains/bazel/bazelrunner/params/BazelFlag.kt:52-56`). Only the analysis
  phase is debuggable; may need `bazel clean` so analysis re-runs.
- Connect TCP `localhost:<port>` with retries (registry `bazel.starlark.debug.socket.attempts` / `.interval`,
  `intellij.bazel.commons/resources/intellij.bazel.commons.xml:66-71`). Bazel listens on all interfaces and accepts
  the first client unauthenticated (security note in StarlarkDebug.md).
- Protocol: `protobuf/src/proto/java/com/google/devtools/build/lib/starlarkdebug/proto/starlark_debugging.proto`
  (Apache-2.0, from Bazel). Messages are length-delimited (`writeDelimitedTo` / `parseDelimitedFrom`: varint length
  prefix). Requests carry `sequence_number`; responses echo it; async events (`ThreadPaused`, `ThreadContinued`,
  `Error`) handled in `connector/ThreadAwareEventHandler.kt`.
  Requests used (`connector/StarlarkDebugMessenger.kt`): `SetBreakpoints` (absolute path + 1-based line),
  `ListFrames(thread)`, `GetChildren(thread, value_id)`, `Evaluate(thread, statement)` (top frame only),
  `PauseThread(0 = all)`, `ContinueExecution(thread, stepping NONE/INTO/OVER/OUT)`, `StartDebugging`.
- Breakpoint type: Starlark line breakpoints in Starlark files (`platform/StarlarkBreakpointType.kt`).
- Rust port: `prost` + `tokio`/std TCP is easy; the blocker is OpenIDEA UI integration. Current WIT `run.wit`
  `debugger` variant only supports `dotnet|node|python|go|native` attach (`openidea:wit/run.wit:69-81`). Options: write a
  tiny DAP adapter (Starlark-debug-proto <-> DAP) and have OpenIDEA launch it if/when DAP adapters can be contributed
  (python.toml has a `[debugger] adapter = "debugpy"` section — check whether plugin language TOMLs can declare custom
  DAP adapters), or defer.

---

## 24. `.bazelrc` language

### 24.1 Lexer — `L/bazelrc/lexer/Bazelrc.flex` (stateful JFlex)
States: `YYINITIAL, IMPORT, CMD, CONFIG, CMD_DQ, CONFIG_DQ, CMD_SQ, CONFIG_SQ, FLAGS, VALUE, FLAG_DQ, VALUE_DQ, FLAG_SQ, VALUE_SQ`.
Tokens: `IMPORT` (`import`/`try-import`), `COMMENT` (`#...`, continues over `\`-newline), `COMMAND`, `COLON`,
`CONFIG` (after `:`), `FLAG` (`-...` up to `=`/space/quote), `EQ`, `VALUE`, quotes. `\\\r?\n` is a soft newline
everywhere. Negative target patterns `-//foo` / `-/foo` are VALUE, not FLAG.

### 24.2 Parser — `L/bazelrc/parser/Parsing.kt`
File = (IMPORT value | LINE)*; LINE = optional quote, COMMAND, optional `:` CONFIG, then FLAG elements
(`FLAG [= VALUE] VALUE*` until a newline). PSI: `BazelrcLine` (`command`, `config`), `BazelrcFlag`, `BazelrcImport`
(`L/bazelrc/psi/*.kt`).

### 24.3 Highlighting — `L/bazelrc/highlighting/*`
Keys: `BAZELRC_COMMAND`(keyword), `BAZELRC_IMPORT`, `BAZELRC_STRING`, `BAZELRC_NUMBER`, `BAZELRC_CONST`,
`BAZELRC_COMMENT`, `BAZELRC_IDENTIFIER`, `BAZELRC_UNKNOWN_FLAG`, `BAZELRC_UNDOCUMENTED_FLAG`,
`BAZELRC_DEPRECATED_FLAG`, `BAZELRC_NOOP_FLAG`. Commenter `#`.

### 24.4 Flag annotator — `C/languages/bazelrc/annotation/BazelrcFlagAnnotator.kt`
Skip `--` alone and Starlark flags `--//pkg:flag`, `--@repo//...`, `--no//...` (regex `^(--|--(?:no)?[@/].*)$`).
Lookup by exact text in `Flag.all()` (keys include `--name`, `--oldName`, and `--noname`/`--nooldName` for
Boolean/TriState). Then: unknown -> WARNING "Unknown flag"; HIDDEN metadata -> INFO "Undocumented flag";
NO_OP effect -> INFO + fix delete; DEPRECATED metadata (special case `watchfs` deprecated only under `startup`) ->
WARNING; old name used -> INFO + fix rename; command not `common` and not in `option.commands` -> INFO "not applicable
to command X". Note `--flag=value` handling: FLAG token excludes `=`.

### 24.5 Completion — `C/languages/bazelrc/completion/BazelrcCompletionContributor.kt`
- At line start: commands (hard-coded list with descriptions: `common, analyze-profile, aquery, build,
  canonicalize-flags, clean, coverage, cquery, dump, fetch, help, info, license, mobile-install, mod, print_action,
  query, run, shutdown, sync, test, vendor, version`) and `import`/`try-import`.
- After `cmd:`: config names declared in this file and transitively imported files
  (`BazelrcConfigDeclarationsProcessor.kt`).
- Flags: all known flags applicable to the line's command (filter by `option.commands`).
- Imports: file reference completion (`C/languages/bazelrc/references/BazelrcImportReference.kt`): `%workspace%` as
  first segment = project root; relative to the containing file's dir; suggests directories (not dot-dirs) and
  `*.bazelrc` files.

### 24.6 Flag database — `PV/bazelrc/flags/KnownFlags.kt` (+ `Annotations.kt`, `BazelFlag.kt`)
~1035 `@Option(...)` entries: `name, oldName, abbrev, help, valueHelp, defaultValue, effectTags[], metadataTags[],
allowMultiple, expandsTo[], commands[]` with a typed `Flag` subtype (`Boolean, TriState, Integer, Path, Double,
Duration, Str, Label, OneOf, Unknown`). Enums `OptionEffectTag` and `OptionMetadataTag` mirror Bazel's
`OptionFilters` proto. No generator is in the repo; the data matches `bazel help flags-as-proto` output
(base64 `FlagCollection` proto from `src/main/protobuf/bazel_flags.proto`: name, has_negative_flag, documentation,
commands, abbreviation, allows_multiple, effect_tags, metadata_tags, documentation_category, requires_value,
old_name, ...). For Rust: generate a JSON once per Bazel release (or at runtime from the user's Bazel) rather than
parsing the Kotlin file. Bazel help strings are Apache-2.0.
`BazelQueryCommonOptions.kt` (`C/languages/bazelquery/options/`) reuses it for query flags.

---

## 25. `.bazelversion`
- Language with a single PLAIN_TEXT leaf (`L/bazelversion/parser/BazelVersionParserDefinition.kt`).
- Literal grammar (`L/bazelversion/psi/BazelVersionLiteral.kt`): `[fork/]version` where version is `latest`,
  `latest-N`, `last_green`, `last_rc`, `rolling`, a SemVer, or other text (bazelisk syntax).
- `BazelVersionInspection` (`C/languages/bazelversion/inspection/BazelVersionInspection.kt`): if the latest release
  (from `https://api.github.com/repos/<fork or bazelbuild>/bazel/releases`,
  `C/languages/bazelversion/service/resolver/BazelGithubVersionResolver.kt`, cached) is greater than the pinned
  SemVer, warn "New Bazel version available: X" with fix replacing the whole file (fork prefix kept). Fetched in a
  post-sync hook (`BazelVersionFetchSyncHook.kt`).
- `.bazelversion` is also the pre-sync source of the Bazel version for builtins selection (section 7.3) and
  `glob` allow_empty default (section 9.3).

---

## 26. `.bazelproject` (project view) language
Spec/README: `PV/projectview/README.md` (307 lines, copyable user documentation).

### 26.1 Lexer — `PV/projectview/lexer/ProjectViewLexerBase.kt`
Hand-written, line-oriented: `NEWLINE`, `WHITESPACE`, `INDENT` (leading whitespace not followed by `#`/newline),
`COLON`, `COMMENT` (`#` only when no non-whitespace precedes it on the line), `IDENTIFIER`; keyword tokens
`IMPORT_KEYWORD` (`import`), `TRY_IMPORT_KEYWORD` (`try_import`), `SECTION_KEYWORD` (identifier at column 0 directly
followed by `:`).

### 26.2 Parser — `PV/projectview/parser/ProjectViewParser.kt`
Block = `SECTION_KEYWORD ':' [inline item] (NEWLINE INDENT item)*` | `import <path>` | `try_import <path>`.
Errors: "Indented lines must be items of a list section.", "A line cannot begin with a colon.",
"Unrecognized keyword: X"; recovery skips to the next line that starts a block.

### 26.3 Sections — `PV/projectview/ProjectViewSectionProvider.kt` (+ types in `ProjectViewSectionType.kt`)
`allow_manual_targets_sync` (bool), `bazel_binary` (existing path), `build_flags` (flags valid for `build`, list),
`debug_flags` (flags for `run`+`test`, list), `derive_targets_from_directories` (bool), `directories` (excludable
paths `-dir`, list, directory completion), `dot_idea_directory_location` (path inside project root),
`enabled_rules` (strings), `aspects_attrs` (strings), `drop_no_ide` (bool), `gazelle_target` (label),
`import_depth` (int), `import_run_configurations` (existing `.xml` files), `index` (glob strings),
`run_config_run_with_bazel` (bool), `shard_sync` (bool), `sharding_approach` (enum
`EXPAND_AND_SHARD|QUERY_AND_SHARD|SHARD_ONLY`, lowercased variants), `sync_flags` (flags for `build`),
`target_shard_size` (int), `targets` (excludable labels `-//...`, target completion).
Deprecated: `index_additional_files_in_directories`, `index_all_files_in_directories` (-> `index`, quick fix),
`python_debug_flags` (merge into `debug_flags`), `test_sources`.
Docs per section: `bazel.language.projectview.docs.*` in `intellij.bazel.projectview/resources/messages/BazelProjectViewBundle.properties`.

### 26.4 Checks/annotations — `PV/projectview/checker/*`, `annotation/ProjectViewProblemsAnnotator.kt`
Problem IDs: `unsupported_section`, `invalid_value`, `missing_path`, `unknown_flag`, `flag_not_allowed`,
`unresolved_import`, `deprecation`. Values checked per type (int/bool parse, enum variants, path exists / inside
root, flag known and allowed for the section's commands). Imports resolved relative to project root and must stay
inside it (`PV/projectview/imports/Import.kt`). Suppression comments: `# suppress: id1, id2 free text` above an
element, covering it up to a blank line (`checker/ProjectViewSuppression.kt`).

### 26.5 Completion, editing
Section names (`ProjectViewSectionCompletionContributor.kt`), section values via the type's provider: targets from
synced labels (`TargetCompletionProvider.kt`), flags (`FlagCompletionProvider.kt`, excludes already-present flags),
directories/files (`PathCompletionProviders.kt`), bool/enum variants. Auto-popup typed handler. Enter handler adds
2-space indentation after a section header (`formatting/ProjectViewEnterHandler.kt`). Commenter `#`.
Default template path `tools/intellij/.managed.bazelproject`, fallback template with
`derive_targets_from_directories: true` and `directories: .` (`PV/projectview/project/ProjectViewFileUtils.kt` — note
package `org.jetbrains.bazel.flow.open`).

---

## 27. BazelQuery / BazelQueryFlags languages (`L/bazelquery/**`, `C/languages/bazelquery/**`)
Mini-language for `bazel query` expressions (JFlex `L/bazelquery/lexer/BazelQuery.flex`, hand parser
`ParsingNoFlags.kt`/`ParsingFlags.kt`), used by an in-IDE query input. Completion of query functions with docs
(`C/languages/bazelquery/functions/BazelQueryFunction.kt`: `allpaths, allrdeps, attr, buildfiles, deps, filter, kind,
labels, loadfiles, rbuildfiles, rdeps, same_pkg_direct_rdeps, siblings, some, somepath, tests, visible`, ...), target
completion from synced targets, query flags from `KnownFlags`. Low priority for the port.

---

## 28. Reusable data files (copy candidates)

| File | Content | Size | License / origin |
|---|---|---|---|
| `intellij.bazel.core/resources/bazelSignatures/builtins/builtins@*.json` (17) | Builtin functions/rules with params, defaults, env, docs | 1.2–1.55 MB each | Apache-2.0; generated from Bazel sources (Apache-2.0) |
| `intellij.bazel.core/resources/bazelSignatures/rules_go@v0.61.1.json` | rules_go rule signatures | 215 KB | Apache-2.0 (rules_go Apache-2.0) |
| `intellij.bazel.core/resources/bazelSignatures/rules_kotlin@v2.4.0.json` | rules_kotlin rule signatures | 407 KB | Apache-2.0 (rules_kotlin Apache-2.0) |
| `tools/bazel_signatures/common/src/org/jetbrains/bazel/tools/generator/RuleCommonParams.kt` | Common/test/binary attribute docs (HTML) | 926 lines | Apache-2.0 (docs from Bazel) |
| `tools/bazel_signatures/builtins/resources/patches/*.patch`, `builtins/proto/patched_builtin.proto` | To regenerate builtins | — | Apache-2.0 |
| `intellij.bazel.projectview/src/.../bazelrc/flags/KnownFlags.kt` | ~1035 Bazel flags metadata | 17,932 lines | Apache-2.0 (help text from Bazel) — extract to JSON |
| `protobuf/src/proto/java/com/google/devtools/build/lib/starlarkdebug/proto/starlark_debugging.proto` | Debugger protocol | — | Apache-2.0 (Bazel Authors) |
| `C/languages/bazelquery/functions/BazelQueryFunction.kt` | Query function docs | 218 lines | Apache-2.0 |
| `PV/projectview/README.md`, `BazelProjectViewBundle.properties` | Project view section docs | — | Apache-2.0 |
| `intellij.bazel.languages/resources/messages/StarlarkBundle.properties` | All inspection/parser messages (English) | — | Apache-2.0 |
| `intellij.bazel.core/resources/inspectionDescriptions/*.html` | Inspection descriptions | 22 files | Apache-2.0 |
| `pluginTests/testData/starlark/**` | Golden test inputs/outputs | 323 files | Apache-2.0 |
| `L/starlark/parser/Starlark.bnf`, `L/starlark/lexer/Starlark.flex` | Grammar spec to port | 441 + 158 lines | Apache-2.0 |
| `C/languages/starlark/globbing/StarlarkGlob.kt` | Glob matcher | 543 lines | Apache-2.0 (Bazel Authors) |

When copying Apache-2.0 files, keep the license header/NOTICE attribution (hirschgarten has no top-level NOTICE
file; keep the `LICENSE` text and per-file copyright lines).

---

## 29. Parsing strategy for OpenIDEA (tree-sitter question)

Facts:
- hirschgarten uses no tree-sitter; its grammar is the BNF above.
- OpenIDEA core bundles ~45 tree-sitter grammars (`openidea:crates/ide-language/Cargo.toml:25-64`, tree-sitter 0.25,
  ABI <= 15) — **no Starlark**. Python is bundled (`tree-sitter-python 0.25.0`), but `languages/python.toml` maps only
  `.py/.pyi/.pyw` and `SConstruct/SConscript`; no language TOML matches BUILD/`*.bzl` (grep over `openidea:languages/`
  found no BUILD/bzl mapping).
- A plugin can contribute a language via `[[contributes.languages]] path = "languages/<x>.toml"`
  (`openidea:plugins/official/solidity/plugin.toml`) with `extensions`, `filenames`, `line-comment`, `indent`,
  `tree-sitter = "<name>"` (only for bundled grammars), `formatter`, `[[language-servers]]`.
- For languages without a built-in grammar a plugin exports `syntax-provider` (world `plugin-syntax`,
  `openidea:wit/plugin.wit:52-57`, `openidea:wit/exports.wit:33-75`): `highlights(language, text)`,
  `outline(...)`, `folding(...)` over the whole document, results in UTF-8 byte offsets; host side
  `openidea:crates/ide-language/src/syntax/external.rs`. Example: `openidea:plugins/official/solidity/src/lib.rs`
  (hand-written lexer, `register_plugin!(Solidity, syntax)`).

Options:
1. **Core grammar (host)**: add `tree-sitter-starlark` (tree-sitter-grammars org, MIT; derived from
   tree-sitter-python; has highlights/locals/tags queries — not verified locally) to `ide-language` and a
   `languages/starlark.toml` (`extensions = ["bzl","bazel","bzlmod","star"]`, `filenames = ["BUILD","WORKSPACE"]`,
   `line-comment = "#"`, indent 4). Gives fast host-side highlighting/folding/outline with no plugin work, but
   needs an OpenIDEA core change (out of plugin scope) and still needs a plugin-side parser for semantics.
2. **Plugin-side parser (recommended for semantics)**: the plugin needs a full AST anyway (labels, loads, call args,
   scopes) for completion/diagnostics/definition/indexing. Candidates:
   - Port hirschgarten's lexer + indent lexer + BNF to a hand-written Rust recursive-descent parser with the same
     recovery rules (sections 3–4). Pure Rust, compiles cleanly to `wasm32-wasip2`, error-tolerant, offsets exact.
     Test with `pluginTests/testData/starlark/parser/**` and `StarlarkParsing*Test.kt`.
   - `starlark_syntax` crate (facebook/starlark-rust, Apache-2.0; LALRPOP + logos): full Starlark/Bazel dialect
     with spans, pure Rust (wasm-friendly), but not error-recovering (fails on the first syntax error) — poor for
     half-typed code. (External knowledge, verify.)
   - tree-sitter inside WASM: tree-sitter runtime and grammar are C (plus a C external scanner for indentation);
     building for `wasm32-wasip2` needs a wasi-sdk/clang toolchain in the plugin build. Feasible but adds build
     complexity; would give incremental, error-tolerant CST.
   Using the plugin parser also for `syntax-provider` keeps one source of truth (no grammar needed in core).
3. **External LSP**: `starpls` (Rust, Apache-2.0, ships Bazel builtins from `builtin.pb`) or `bazel-lsp`
   (built on starlark-rust) can be declared as `[[language-servers]]` in the plugin's language TOML for a cheap
   first milestone (external knowledge, verify availability/licenses). Hirschgarten-specific features (sync-based
   target completion, BCR, buildifier, projectview, bazelrc) would still be plugin code.

Conclusion: a tree-sitter Starlark grammar is **not required**. It is only an optimization for host-side
highlighting; the plugin must ship its own parser for semantic features regardless.

### 29.1 WIT mapping cheat-sheet
| hirschgarten feature | OpenIDEA WIT |
|---|---|
| Lexical highlighting, outline, folding | `syntax-provider` (`exports.wit`) or bundled grammar |
| Semantic colors (named args, BUILD callees, type params) | `semantic-tokens-provider.semantic-tokens` (`semantic.wit:30`) |
| Completion (rules, attrs, labels, files, load, visibility, BCR) | `providers.completion` (`providers.wit:71`) |
| Go to definition (labels, loads, locals) | `providers.definition` (`providers.wit:82`) + `document-indexer` for cross-file |
| Find usages / rename across files | `document-indexer.index` edges (`indexing.wit:62`), `rename-provider` (`rename.wit:30-34`); host `references` query (`host.wit:273-274`) |
| Annotators + inspections | `diagnostics-provider.diagnostics` (`diagnostics.wit:21`) |
| Quick fixes | `providers.code-actions` / `resolve-code-action` (`providers.wit:75-81`) |
| Quick documentation | `hover-provider.hover` (`hover.wit:28`) |
| Signature info for builtins | `language-features.signature-help` (`language-features.wit:91`) |
| Buildifier | `language-features.format` (`language-features.wit:89`) or language TOML `formatter` |
| Run/build gutter | `providers.line-markers` (`providers.wit:83`) / `language-features.gutter-actions` |
| Extend selection | `language-features.selection-ranges` |
| Shell in genrule | `injections.injections` (`injections.wit:15`) |
| Structure view | `syntax-provider.outline` / `language-features.document-symbols` |
| Starlark debugger | no direct fit (section 23) |

Note the providers' latency budget: "a result later than ~50 ms is dropped, a call still running at 500 ms is
interrupted" (`openidea:wit/providers.wit:3-6`) — label resolution and builtin JSON parsing must be precomputed /
cached (parse the ~1.5 MB JSON once at activation; keep a per-file AST cache keyed by document version; keep the
repo mapping and synced target list in memory).

---

## 30. Quirks and gaps observed (do not blindly copy)
- WORKSPACE files: env `MODULE` in `Environment.from`, but `BUILD` in call validation; `WORKSPACE.bzlmod` is
  classified as `EXTENSION` by `BazelFileType`.
- `@repo` (no `//`) parses as a relative label; `"sub:x"` relative form resolves into sub-package `sub`.
- Builtins are not load-aware; rules_go/rules_kotlin signatures are offered in every project.
- Visibility completion builds `:__pkg__`/`:__subpackages__` from target labels, not package labels.
- `isFileCompletionLocation` only for `srcs`, `hdrs`, `src` (not `data`, `deps` with files, etc.).
- Target completion offers all synced targets regardless of prefix context; nothing before first sync.
- `BazelDepCompletionProvider.getModuleName` strips only double quotes.
- Bracket highlighting maps only `{}` to BRACKETS (not `[]`).
- Bazel `select()` keys / `config_setting` labels work only through the generic label reference.
- Repo root detection ignores `REPO.bazel`.
