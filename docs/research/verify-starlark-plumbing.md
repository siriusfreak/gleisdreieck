# VERIFIED: contributing Starlark / Bazel languages from an OpenIDEA plugin

Scope: how the gleisdreieck plugin (API 1.21) contributes Starlark (`BUILD`, `BUILD.bazel`, `WORKSPACE`,
`WORKSPACE.bazel`, `MODULE.bazel`, `*.bzl`, `*.star`, `*.bazel`), `.bazelrc`, `.bazelproject` and `.bazelversion`,
and which editor features are available for those languages.

Every claim below was checked against the source in `_ref/openidea` (API `openidea:plugin@1.21.0`,
`crates/ide-extension/src/manifest.rs:37` `ENGINE_VERSION = "1.21.0"`). Paths are relative to `_ref/openidea/`
unless they start with `docs/research/`.
Labels:
- **CONFIRMED**: read in code.
- **CONFIRMED (run)**: also run through the scratch verifier described in §9.
- **UNCONFIRMED**: not provable from these sources (external tools or runtime behaviour).

---

## 0. Short answers

| Question | Answer |
|---|---|
| Language definition schema | `LanguageConfig` (`crates/ide-language/src/lib.rs:37-82`). It has `id`, `name`, `extensions`, `filenames` (exact names or `*`/`?` patterns), `first-line` (regex), `line-comment`, `block-comment`, `indent{tab-size,insert-spaces}`, `ui-mode`, `framework-ui-modes`, `framework-files`, `tree-sitter`, `language-servers`, `debugger`, `formatter`, `scratch-template` and `rainbow-brackets`. There are **no** `brackets`, auto-closing-pair or indent-rule keys. Unknown keys are **silently ignored**: there is no `deny_unknown_fields`, so a typo is not reported. CONFIRMED |
| Extensionless `BUILD` / `WORKSPACE` | Detected through `filenames = ["BUILD", "WORKSPACE"]`, an exact, case-sensitive match (`registry.rs:443`). CONFIRMED (run) |
| `BUILD.bazel`, `MODULE.bazel`, … | Detected through `extensions = ["bazel"]`. The detector tries the text after **every** dot (`registry.rs:464-471`). CONFIRMED (run) |
| `.bazelrc`, `.bazelproject`, `.bazelversion` | `extensions = ["bazelrc"]` matches `.bazelrc` itself (the text after the leading dot) and also `user.bazelrc`. CONFIRMED (run) |
| Syntax provider | Optional export `syntax-provider` (`wit/exports.wit:33-75`, world `plugin-syntax`, `wit/plugin.wit:52-56`). In Rust: `register_plugin!(T, syntax)` plus `impl SyntaxProvider`. The host routes calls to the plugin that **owns** the language id (`crates/ide-host/src/plugins/mod.rs:1995`). CONFIRMED |
| `ui-mode` vs syntax-provider highlights | **Mutually exclusive.** If the language has a `ui-mode` that resolves to a CodeMirror mode, the UI **never asks** the backend for highlights, so `highlights()` is dead code. `outline` and `folding` are still used (`src/editor/core/model/document.ts:718`). CONFIRMED |
| `tree-sitter = "python"` in a plugin language | **Ignored.** The grammar map is built only from built-in definitions (`syntax/mod.rs:107-109`, `ide-host/src/lib.rs:351`). CONFIRMED |
| Editor providers | Any of the 25 `ProviderKind`s (`crates/ide-host/src/plugins/providers.rs:36-62`), declared under `[[contributes.providers]] kinds/languages` with the language id `"starlark"`. There is **no `references` kind**. CONFIRMED (run) |
| Indexing `BUILD` with a document indexer | **Not possible.** Matching uses `Path::extension()` with exact string equality (`navigation.rs:283-292`, `:383-384`, `:419-421`; `index_ops.rs:123`; `ide-index/src/lib.rs:274`). `BUILD`, `WORKSPACE` and all dotfiles have no extension. Workaround: §5. CONFIRMED (run) |
| buildifier as formatter | **Only** through the plugin `formatting` kind (`language-features.format`) plus `process.run("buildifier", …, stdin)`. The language-TOML `formatter` field accepts only the built-in tools. The plugin formatter is used **only after the user selects it** (`languages.pluginFormatters[starlark]`, `crates/ide-host/src/formatter.rs:803-833`). CONFIRMED |
| Language server (starpls) | `[[language-servers]]` in the language TOML. Each `command` becomes an optional `process:<cmd>` capability. A server whose program is not granted is dropped (`plugin_point.rs:78-100, 157-167`). Plugin providers coexist with it: completion, definition and hover are merged, document symbols and signature help only fill gaps. CONFIRMED (code + docs); starpls's CLI arguments are UNCONFIRMED |

---

## 1. The language definition file (`languages/<id>.toml`)

### 1.1 Schema (CONFIRMED, `crates/ide-language/src/lib.rs`)

- `LanguageConfig` (`lib.rs:37-82`): `#[serde(rename_all = "kebab-case")]`, **no `deny_unknown_fields`**.
  - Only `id` and `name` are required.
  - Snake_case keys (`line_comment`) and invented keys (`brackets`, `auto-close`, `indent-rules`, `word-pattern`)
    are dropped without any error.
- `indent` is `IndentConfig { tab-size: u32, insert-spaces: bool }` (`lib.rs:141-146`). Both keys are required when the
  table is present (`docs/en/languages/adding.mdx`, field table).
  - There are no indent rules. Indentation behaviour comes from the CodeMirror mode, when there is one.
- Comments:
  - `line-comment = "#"` and `block-comment = ["open", "close"]` drive Comment Line/Block (copied into `LanguageInfo`,
    `lib.rs:373-391`).
  - Folding of comment runs uses the same tokens (`syntax/mod.rs:138-143`, `CommentTokens::from(cfg)`).
- Brackets: there is no key.
  - `[rainbow-brackets] angle/tags` (`lib.rs:84-96`) names nodes of the **ui-mode Lezer grammar**, so it is useless
    without a `ui-mode`.
- `ui-mode` is **not validated** for plugin definitions.
  - `validate_definition` (`plugin_point.rs:142-154`) checks only that `id` and `name` are non-empty, the id charset
    `[A-Za-z0-9._+-]` with at most 64 characters, and that `first-line` compiles with `regex_lite`.
  - The UI_MODES list check is a unit test for built-ins only (`registry.rs:580`, `:1556`).
- `tree-sitter`: parsed but ignored for plugin languages (§2.3).
- `formatter = { tool, parser, range }` (`lib.rs:98-106`) is only usable with the built-in tool enum
  (`crates/ide-core/src/settings.rs:1787-1794`): Prettier, Oxfmt, Biome, Dprint, Ruff or Black.
  - There is **no buildifier**, and nothing validates `tool` at install time.
  - `external_tool` (`ide-host/src/formatter.rs:324-354`) only knows those tools.

### 1.2 Detection algorithm (CONFIRMED, `crates/ide-language/src/registry.rs:434-487`)

Detection runs in this order:
1. Override File Type (user).
2. `by_name` exact `file_name` (case-sensitive HashMap, `:443`).
3. `name_globs`: `filenames` entries that contain `*` or `?`. User patterns come first, then longest-first (`:200-241`,
   `:446`). `wildcard_match` (`:545-567`): `*` matches any run, `?` matches one character.
4. Framework files.
5. Extensions: the file name is lower-cased, then for **each** dot the remainder is looked up (`:464-471`). So
   `BUILD.bazel` tries `bazel`, `.bazelrc` tries `bazelrc`, and `a.bzl.template` tries `bzl.template` then `template`.
6. User hashbangs, then the `first-line` regex.
7. `plaintext`.

Plugin restrictions (`registry.rs:336-349`):
- A plugin language whose `id` equals a built-in or user language is skipped as a whole.
- Plugin `extensions` and `filenames` that a built-in already claims are removed one by one.
- **No built-in claims** `bzl`, `bazel`, `bzlmod`, `star`, `sky`, `bazelrc`, `bazelproject`, `bazelversion`, `BUILD`
  or `WORKSPACE`: a grep of `languages/*.toml` for `bazel|bzl|BUILD|WORKSPACE|starlark` only finds comments and
  root-marker text. The only built-in glob filenames are `Dockerfile.*`, `Containerfile.*`, `*.Dockerfile` and
  `.env.*`, so none of them collides.

### 1.3 Copy-ready definitions (CONFIRMED (run): parse, validate and detect as shown in §9)

`languages/starlark.toml`
```toml
id = "starlark"
name = "Starlark"
# `bazel` covers BUILD.bazel, MODULE.bazel, WORKSPACE.bazel, REPO.bazel, VENDOR.bazel;
# `bzlmod` covers WORKSPACE.bzlmod.
extensions = ["bzl", "bazel", "bzlmod", "star", "sky"]
# Exact (case-sensitive) names, plus a `*`/`?` pattern.
filenames = ["BUILD", "WORKSPACE", "*.bzl.template"]
line-comment = "#"
indent = { tab-size = 4, insert-spaces = true }
# No `ui-mode`: the UI then asks the backend for highlights, which come from this
# plugin's syntax-provider. (With `ui-mode = "Python"` the provider's highlights are never requested.)
scratch-template = "load(\"@rules_cc//cc:defs.bzl\", \"cc_library\")\n\n$END$\n"

[[language-servers]]
name = "starpls"
command = "starpls"
args = ["server"]                      # UNCONFIRMED: starpls CLI, verify with `starpls --help`
root-markers = ["MODULE.bazel", "WORKSPACE.bazel", "WORKSPACE", "REPO.bazel"]
install-hint = "Install starpls (https://github.com/withered-magic/starpls/releases) and put it on PATH"

[[language-servers]]
name = "bazel-lsp"
command = "bazel-lsp"                  # UNCONFIRMED: binary name / no args
root-markers = ["MODULE.bazel", "WORKSPACE.bazel", "WORKSPACE", "REPO.bazel"]
fallback = true                        # only used while starpls is missing (lib.rs:199-203)
install-hint = "Install bazel-lsp (https://github.com/cameron-martin/bazel-lsp/releases) and put it on PATH"
```

`languages/bazelrc.toml`
```toml
id = "bazelrc"
name = "Bazel RC"
# Matches `.bazelrc` (detection takes the text after any dot), `user.bazelrc`, `ci.bazelrc`.
extensions = ["bazelrc"]
filenames = [".bazelrc"]
line-comment = "#"
indent = { tab-size = 4, insert-spaces = true }
```

`languages/bazelproject.toml`
```toml
id = "bazelproject"
name = "Bazel Project View"
extensions = ["bazelproject"]
filenames = [".bazelproject"]
line-comment = "#"
indent = { tab-size = 2, insert-spaces = true }
```

`languages/bazelversion.toml`
```toml
id = "bazelversion"
name = "Bazel Version"
extensions = ["bazelversion"]
filenames = [".bazelversion"]
```

Notes:
- `filenames = [".bazelrc"]` duplicates what `extensions` already does. It is harmless and makes Settings › File
  Types show the name.
- Optional cheap fallback if the plugin ships no syntax-provider highlighting yet: `ui-mode = "Python"` for
  Starlark, and `"Shell"` or `"Properties files"` for bazelrc (both are in UI_MODES, `registry.rs:580-720`).
  - This gives instant Lezer highlighting plus Python indentation.
  - It **disables** syntax-provider highlights for that language (§2.2).
  - Semantic tokens (§3) still layer on top.
- There is no `.bazelignore` built-in. It could be added to a tiny language, or left as plain text.

---

## 2. Syntax provider (highlighting, structure, folding)

### 2.1 WIT and SDK (CONFIRMED)

`wit/exports.wit:37-75` (verbatim types):
```wit
interface syntax-provider {
    record token { start: u32, end: u32, kind: string }          // UTF-8 byte offsets into `text`
    record symbol { name: string, detail: option<string>, kind: string,
                    start: u32, end: u32, name-start: u32, name-end: u32, parent: option<u32> }
    record fold { start-line: u32, end-line: u32, kind: string } // 0-based lines; region|comment|imports
    highlights: func(language: string, text: string) -> list<token>;
    outline: func(language: string, text: string) -> list<symbol>;
    folding: func(language: string, text: string) -> list<fold>;
}
```

Worlds:
- `plugin-syntax = plugin + export syntax-provider` (`wit/plugin.wit:52-56`).
- The export-only world `syntax` (`plugin.wit:116-118`) is what the SDK generates and merges into the component.

Highlight kinds (`exports.wit:38-43`; SDK `src/syntax.rs:13-68`): keyword, string, string-special, escape, regexp,
atom, number, constant, comment, doc-comment, function, function-call, builtin, type, namespace, variable,
self-variable, property, attribute, macro, label, tag, operator, punctuation.

Symbol kinds (SDK `syntax.rs:80-131`): module, namespace, package, class, interface, struct, enum, enum-member, trait,
function, method, constructor, field, property, variable, constant, type-parameter, type-alias, macro, event,
operator, key.
- The host converts them kebab → camel into `ide_core::SymbolKind` (`syntax/external.rs:91-108`). Unknown kinds
  become `Unknown`.

SDK usage, as in `plugins/official/solidity/src/lib.rs:6-33`:
```rust
use openidea_plugin::syntax::{Fold, FoldKind, Highlight, Symbol, SymbolKind, SyntaxProvider, Token, bracket_folds};
use openidea_plugin::{Error, Invocation, Plugin, register_plugin};

#[derive(Default)]
pub struct Bazel;

impl Plugin for Bazel {
    fn run_command(&mut self, id: &str, _ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, Error> {
        Err(Error::NotFound(format!("command {id}")))
    }
}

impl SyntaxProvider for Bazel {
    // `language` is the id from OUR definition: "starlark" | "bazelrc" | "bazelproject" | "bazelversion".
    fn highlights(&mut self, language: &str, text: &str) -> Vec<Token> {
        match language { "starlark" => starlark::highlights(text), "bazelrc" => bazelrc::highlights(text), _ => vec![] }
    }
    fn outline(&mut self, language: &str, text: &str) -> Vec<Symbol> {   // Symbol{name, detail, kind, range, name_range, parent: Option<usize>}
        if language == "starlark" { starlark::outline(text) } else { vec![] }
    }
    fn folding(&mut self, language: &str, text: &str) -> Vec<Fold> {      // bracket_folds(text, b'(', b')', &string_and_comment_ranges)
        if language == "starlark" { starlark::folding(text) } else { vec![] }
    }
}

register_plugin!(Bazel, syntax /*, providers, hover, diagnostics, language_features, semantic_tokens, inlay_hints, rename, indexing */);
```
Macro: `sdk/rust/openidea-plugin/src/lib.rs:383-399`. The `syntax` arm is at `:465-493`. `bracket_folds` is at
`syntax.rs:179-205`.

### 2.2 How the host uses it (CONFIRMED)

- Routing: `PluginHost::syntax_call` (`crates/ide-host/src/plugins/mod.rs:1990-2020`).
  - It uses `self.languages.owner_of(language)?`. Only the plugin that **contributes** the language id is asked, and
    one component serves all four languages.
  - It activates the plugin itself (`ensure_active`, `:2007`), so `activation = ["on-language:…"]` is optional for
    syntax. Solidity and the docs (`language-features.mdx:340`) add it anyway.
  - It skips plugins known to have no syntax export (`:2001-2004`, `:2011`).
  - Budget: 50 ms soft (result dropped), 500 ms hard (interrupt) (`ide-plugin/src/types.rs:625-626`).
- Validation:
  - Highlights (`crates/ide-language/src/syntax/external.rs:72-89`): sorted by the host, unknown kinds dropped,
    overlaps and empty ranges dropped, offsets clamped to char boundaries and converted to UTF-16.
  - Outline (`:110-142`): a parent index must point to an earlier symbol, otherwise the symbol becomes a root.
  - Folds (`:144-…`): `start < end <= last line`.
- Precedence in the syntax cache (`syntax/cache.rs`):
  - outline: tree-sitter → web → **external** → builtin (`:209`)
  - folding: tree-sitter → **external** → web → custom (`:226`)
  - highlights: tree-sitter → **external** (`:244`)

  A plugin language has no tree-sitter grammar, so the external provider always wins.
- UI gate for highlights (`src/editor/core/model/document.ts:718`):
  `!this.desc || GRAMMAR_SUPPLEMENTED.has(lang) ? backend.highlights(doc) : null`.
  - `this.desc = findLanguageDescription(uiMode, path)` (`:334`, `:534`).
  - `findLanguageDescription` (`src/editor/core/cm/languages.ts:461-475`) returns `null` when `uiMode` is null and
    language infos are loaded (`:472`).
  - Consequence: **no `ui-mode` → syntax-provider highlights are used**. With a `ui-mode` they are not.
  - Backend highlights arrive on the background refresh (`REFRESH_DELAY = 450` ms, first refresh `scheduleRefresh(0)`
    on open, `document.ts:148`, `:390`), so they are not "instant".
- Structure view (`crates/ide-host/src/ops/doc/commands.rs:133-171`) tries, in order:
  1. The LSP `documentSymbol`.
  2. If that is empty, plugin `document-symbols` (kind).
  3. Otherwise the syntax cache, that is the syntax-provider outline.

  So when starpls answers `documentSymbol`, the syntax-provider outline is not shown.
- Folding (`commands.rs:183-210`): syntax-cache folds (provider) plus plugin `folding` kind folds, sorted and deduped.

### 2.3 `tree-sitter` for plugin languages: does not work (CONFIRMED)

- `Syntax::new()` builds its grammar map from `LanguageRegistry::load(None).all()`, the **built-ins only**, with no
  plugin overlay attached (`crates/ide-language/src/syntax/mod.rs:107-109`).
- `with_languages` maps `cfg.tree_sitter` to a grammar (`:114-136`).
- The host's single instance: `crates/ide-host/src/lib.rs:350-352`; the desktop: `src-tauri/src/state.rs:63`.
- A plugin's `tree-sitter = "python"` is therefore ignored. Grammar names also act as language ids (`:124-125`), but
  `python` is a built-in id and cannot be taken.

---

## 3. Editor providers available to a plugin language

### 3.1 Declaration and validation (CONFIRMED, `crates/ide-host/src/plugins/providers.rs`)

```toml
[[contributes.providers]]
kinds = ["completion", "definition", ...]   # ProviderKind, kebab-case (providers.rs:36-62)
languages = ["starlark"]                    # 1–64 ids, charset [A-Za-z0-9-_.+#] or "*" (providers.rs:269-278)
```

Validation in `prepare` (`:219-292`):
- `wasm` is required.
- `kinds` must be non-empty, and there must be 1 to 64 languages.
- API gates:
  - semantic-tokens, diagnostics, hover, inlay-hints: ≥ 1.3
  - formatting, signature-help, document-highlights, document-links, code-lenses, selection-ranges, folding, colors,
    document-symbols, implementation, type-definition, gutter-actions, hover-actions, injections: ≥ 1.4
  - hover-actions: ≥ 1.14
  - syntax-decorations: ≥ 1.20, and it **requires `editor.read`**
  - rename: ≥ 1.21
- `Decl` is `deny_unknown_fields`, so only `kinds` and `languages` are accepted.

Dispatch is per (kind, language): `matching()` (`:153-166`) takes the first declaration per plugin.

**Declare only kinds you actually export.** A missing export answers `the plugin does not export …`
(`ide-plugin/src/runtime.rs:1088-1090`). The call is recorded as failed (`providers.rs:535`, `record_call(…, !e.is_failure(), …)`),
and `Limits.max_failures = 3` (`ide-plugin/src/types.rs:630`). Whether repeated failures disable the plugin is
UNCONFIRMED; avoid the situation.

### 3.2 Kinds, exports and how they coexist with an LSP (CONFIRMED in WIT and docs `docs/en/plugins/guides/language-features.mdx`)

| Feature | Kind | Export (WIT) / `register_plugin!` name | LSP coexistence |
|---|---|---|---|
| Completion | `completion` | `providers.completion` (`wit/providers.wit:71`) → `providers`; incomplete lists: `completion-list-provider` (`completion-list.wit:17`) → `completion_list`; lazy resolve `completion-resolve.wit:42-43` → `completion_resolve` | items **join** the server's list (docs :113) |
| Go to declaration | `definition` | `providers.definition` (`providers.wit:82`) | **merged** with the server's (docs :129-130) |
| Find usages | — (no kind) | document-indexer graph (§5) or the LSP; plugin can query LSP via `language-servers.references` (`code.semantics`, 1.21) | — |
| Rename | `rename` (1.21) | `rename-provider.prepare-rename/rename` (`wit/rename.wit:30,34`) → `rename` | `none` from prepare lets LSP/others answer; runs "alongside any native language server" (`rename.wit:28-33`) |
| Hover | `hover` | `hover-provider.hover` (`hover.wit:28`) → `hover` | shown **below** the server's hover (docs :194-197) |
| Diagnostics | `diagnostics` | `diagnostics-provider.diagnostics` (`diagnostics.wit:21`) → `diagnostics`; or push via host `diagnostics.publish` | added to the server's |
| Code actions / quick fixes | `code-actions` | `providers.code-actions/resolve-code-action` (`providers.wit:75,81`) or `file-actions` (`file-actions.wit:74,79`) | added |
| Formatting | `formatting` | `language-features.format` (`language-features.wit:89`) → `language_features`; 5 s budget | **only if the user picks the plugin** under Settings › Editor › Code Style › Formatter › Plugin Formatters (§6) |
| Signature help | `signature-help` | `language-features.wit:91` | used only when the server returns none (docs :227) |
| Document symbols | `document-symbols` | `language-features.wit:107` | only when the server returns none (`commands.rs:136-143`) |
| Folding | `folding` | `language-features.wit:101` | merged with syntax folds (`commands.rs:191-209`) |
| Selection ranges | `selection-ranges` | `language-features.wit:99` | Extend Selection |
| Doc highlights / links | `document-highlights`, `document-links` | `language-features.wit:93,95` | appended / Ctrl-click (labels → files) |
| Code lenses | `code-lenses` | `language-features.wit:97` | beside the server's lenses; click runs a declared plugin command |
| Gutter: navigate | `line-markers` | `providers.line-markers` (`providers.wit:83`) | navigation only (`target`) |
| Gutter: run ▶ | `gutter-actions` | `language-features.gutter-actions` (`language-features.wit:113`) | click runs a declared plugin command with an argument (e.g. a label) |
| Hover actions | `hover-actions` (1.14) | `hover-actions.wit:28` → `hover_actions` | left-edge buttons |
| Semantic tokens | `semantic-tokens` | `semantic-tokens-provider` (`semantic.wit:30`) → `semantic_tokens` | join the server's and **win where they overlap** (docs :188); work with or without `ui-mode` |
| Inlay hints | `inlay-hints` | `inlay.wit:38` → `inlay_hints` | added |
| Embedded shell in `genrule(cmd=…)` | `injections` | `injections.wit:15` → `injections` | — |

Other points:
- Providers need no activation entry: the "code loads on first call" (docs :31-32).
- Provider budget: 50 ms soft and 500 ms hard (`providers.wit:3-6`).
- Providers get `document{path, language, version, text}` with UTF-16 positions. Syntax-provider offsets, by
  contrast, are UTF-8 byte offsets.
- "A missing or unavailable language server lets plugin results through" (docs :264).

### 3.3 Activation events (CONFIRMED, `crates/ide-extension/src/manifest.rs:113-205`)

| Event | Meaning |
|---|---|
| `on-startup-finished` | shortly after the workbench is ready |
| `on-command:<id or *>` | one of the plugin's commands runs |
| `on-language:<id>` | a file of that language opens |
| `on-file:<glob>` | a file matching the project-relative glob opens |
| `on-view:<id>` | one of the plugin's views is shown |
| `on-schedule:<secs≥60>` | periodically |
| `on-event:<kind>` | a workbench event (kinds `:168-191`) |

- `activation` requires `wasm` (`:458-460`).
- `on-language:starlark` uses the plugin language id. It is optional for syntax and provider calls (§2.2, §3.2).
  It is useful when `activate()` must subscribe to events early (`files-changed`) or warm caches (the builtins JSON).

---

## 4. Language server (starpls / bazel-lsp)

All points below are CONFIRMED:
- Declaration: `[[language-servers]]` in the language TOML (`LanguageServerConfig`, `lib.rs:158-265`).
- Capability:
  - `required_capabilities` (`plugin_point.rs:157-167`) derives `process:<command>` for each server and debugger.
  - The install preview adds derived capabilities as **optional** (`ide-host/src/plugins/mod.rs:1032-1036`).
  - Refusing one keeps the language working without that server.
- Pinning: `PluginLanguages::effective` (`plugin_point.rs:78-100`) keeps only the servers whose program is granted and
  pins them to the approved file plus its blake3 hash. `ProgramPin::verify` runs before every start (`lib.rs:316-326`).
- Coexistence knobs:
  - `fallback = true`: the server is used only while the earlier ones are missing.
  - `features = [...]` (valid names: `crates/ide-lsp/src/caps.rs:310-338`) limits what a server is used for. Example:
    `features = ["completion","hover","definition","references","document-symbol","rename","diagnostics"]` leaves
    formatting and semantic tokens to the plugin.
  - Also available: `replaces`, `files` (globs), `language-id` (the LSP languageId; it defaults to the language id
    `starlark`).
- Custom LSP requests from the plugin need `lsp:<server>` (API ≥ 1.9). Semantic queries (`definition`, `references`,
  `hover-info`, …) through `language-servers.*` need `code.semantics` (API 1.21).
- UNCONFIRMED (external):
  - starpls is started as `starpls server`.
  - bazel-lsp needs no args.
  - The languageId those servers expect. If one insists on `bazel` or `starlark`, set `language-id`.

---

## 5. Document indexer and extensionless files

### 5.1 Exact matching code (CONFIRMED)

- Declaration: `[[contributes.documentIndexers]] extensions = [...]`.
  - `navigation.rs:747-751` (`deny_unknown_fields`); prepare `:784-799`.
  - Requires `wasm`, 1 to 32 entries, each 1 to 32 **ASCII alphanumeric** bytes (no dots).
  - Only **one** indexer per plugin.
  - Derives `project.read`.
- Discovery: `index_ops.rs:45,55` → `ProjectIndex::files_with_extensions` (`crates/ide-index/src/lib.rs:266-278`):
  ```rust
  .filter(|f| f.path.extension().and_then(|e| e.to_str()).is_some_and(|e| extensions.iter().any(|x| x == e)))
  ```
- Per-file indexing: `index_ops.rs:123`, `navigation.rs:283-292` (single snapshot) and `navigation.rs:383-384, 419-421`
  (batch). All use the same `path.extension() == ext`, which is exact and case-sensitive.
- Results of `Path::extension()` (CONFIRMED (run)):

  | File | `Path::extension()` | Indexable |
  |---|---|---|
  | `BUILD`, `WORKSPACE`, `.bazelrc`, `.bazelproject`, `.bazelversion` | `None` | **no** |
  | `tmpl.bzl.template` | `template` | no (unless `template` is declared) |
  | `BUILD.bazel`, `MODULE.bazel`, `WORKSPACE.bazel`, `REPO.bazel` | `bazel` | yes |
  | `WORKSPACE.bzlmod` | `bzlmod` | yes |
  | `*.bzl` | `bzl` | yes |
  | `*.star` | `star` | yes |

### 5.2 Workaround

1. Keep the indexer for `["bzl", "bazel", "bzlmod", "star"]`. It covers `BUILD.bazel`, `MODULE.bazel` and all `.bzl`
   files, so Find Usages and Rename work through the indexer graph for those files.
2. For extensionless `BUILD` and `WORKSPACE`, keep a **plugin-owned index** in memory:
   - Build it in `activate()` or in a background task: `workspace` `project.find-files("**/BUILD", limit)` and
     `"**/WORKSPACE"` (`wit/workspace.wit:98-101`), then `project.read-file`.
   - Keep it current with `events.subscribe-paths("files-changed", ["**/BUILD", "**/BUILD.bazel", …])` (`events.wit:75`).
   - Answer from it through `definition` (providers), `rename` (rename-provider, which returns cross-file edits),
     `hover`, `completion` and `document-links`.
3. Find Usages: there is no plugin "references" kind, so usages *inside* extensionless `BUILD` files cannot enter
   Find Usages through the plugin.
   - Options: the LSP (starpls `references`, if supported, UNCONFIRMED); a Search Everywhere category (`search`); a
     plugin view; or recommending `BUILD.bazel`.
   - Asking the IDE core to match `filenames` in `documentIndexers` would be the real fix (HOST CHANGE).

---

## 6. buildifier as formatter

- The language-TOML `formatter` field cannot run it. `ExternalFormatter` is a closed enum
  (`crates/ide-core/src/settings.rs:1787-1794`), and `external_tool` (`ide-host/src/formatter.rs:324-354`) only knows
  those tools. CONFIRMED.
  - `docs/research/hirschgarten-languages.md:913` ("or language TOML `formatter`") is **wrong**.
- What works (CONFIRMED):
  1. Declare kind `formatting` for `starlark` and implement `LanguageFeatures::format` (`language-features.wit:89`,
     5 s command budget).
  2. In it, call `process::run("buildifier", ["--type=build"|"bzl"|"module"|"workspace", "--path=<rel path>"], cwd, Some(text))`.
     - Signature: `wit/io.wit:222`. stdin is piped (`ide-host/src/plugins/api.rs:3738-3746`).
     - `cwd = None` runs in the plugin data directory (`spawn_dir`, `api.rs:3730`).
     - The program must be granted (`process:buildifier`, checked per call: `ide-plugin/src/wit_host.rs:2316-2317`).
  3. Diff the output into `text-edit`s. Edits must be valid and must not overlap (docs :266-267).
- Selection (CONFIRMED): `provider_edits` (`ide-host/src/formatter.rs:791-833`) uses the plugin **only** when
  `settings.languages.plugin_formatters["starlark"] == "<plugin id>"`.
  - The user picks it under Settings › Editor › Code Style › Formatter › Plugin Formatters.
  - Otherwise formatting goes to the LSP (`can_format`, `:946-947`) or does nothing.
  - Format-on-save follows `editor.formatOnSave` (`:806-808`).
- UNCONFIRMED:
  - Whether a project `.openidea/settings.toml` with `[languages.pluginFormatters] starlark = "gleisdreieck.bazel"`
    is honoured. Settings are layered defaults → global → project (`settings.rs:1-2`), but per-key scope was not
    verified.
  - Whether buildifier honours `--path` with stdin as in hirschgarten (external tool).
- Alternative: let the LSP format, if starpls or bazel-lsp implements `textDocument/formatting` (UNCONFIRMED).

---

## 7. Copy-ready `plugin.toml` (CONFIRMED (run) against the real `ide_extension::Manifest::parse` + verbatim point checks)

```toml
id = "gleisdreieck.bazel"
name = "Bazel"
version = "0.1.0"
description = "Bazel support: Starlark (BUILD, WORKSPACE, MODULE.bazel, .bzl), .bazelrc, .bazelproject and .bazelversion."
authors = ["gleisdreieck contributors"]
license = "Apache-2.0"
categories = ["languages", "frameworks", "tools"]
engines.openidea = "^1.21"
wasm = "dist/plugin.wasm"
# Optional: syntax-provider and editor-provider calls load the component on demand anyway.
activation = ["on-language:starlark", "on-language:bazelrc", "on-language:bazelproject", "on-language:bazelversion"]

[capabilities]
required = ["project.read"]
optional = ["process:buildifier", "process:bazel"]

[capabilities.reasons]
"process:buildifier" = "Formats BUILD and .bzl files with buildifier (Reformat Code once selected as the Starlark plugin formatter)."
"process:bazel" = "Runs bazel query/mod to resolve labels and external repositories."

[[contributes.languages]]
path = "languages/starlark.toml"

[[contributes.languages]]
path = "languages/bazelrc.toml"

[[contributes.languages]]
path = "languages/bazelproject.toml"

[[contributes.languages]]
path = "languages/bazelversion.toml"

# Declare ONLY kinds whose export the component really has (see §3.1).
[[contributes.providers]]
kinds = ["completion", "definition", "code-actions", "hover", "diagnostics", "semantic-tokens", "inlay-hints", "formatting", "signature-help", "document-links", "gutter-actions", "rename"]
languages = ["starlark"]

[[contributes.providers]]
kinds = ["completion", "hover", "diagnostics", "code-actions"]
languages = ["bazelrc", "bazelproject", "bazelversion"]

[[contributes.documentIndexers]]
extensions = ["bzl", "bazel", "bzlmod", "star"]
```

The matching Rust registration for the kinds above:
```rust
register_plugin!(Bazel, syntax, providers, hover, diagnostics, semantic_tokens, inlay_hints, language_features, rename, indexing);
```
- `providers` covers completion, definition and code-actions.
- `language_features` covers formatting, signature-help, document-links and gutter-actions.
- Add `completion_list` if label completion needs `incomplete`.

Manifest rules checked (CONFIRMED, `manifest.rs`):
- Top level is `deny_unknown_fields` (`:207-252`).
- Plugin id: `.`-separated `[a-z0-9_-]` parts, at most 64 characters (`:628-637`).
- `version` is semver. `engines.openidea` must match `1.21.0` (`:366-378`).
- `capabilities.reasons`:
  - needs API ≥ 1.19;
  - each key must be under `required` or `optional`, or derived from a contribution;
  - each reason is 1 to 500 characters (`:389-405`).
- `categories`: at most 3 from `languages, themes, icon-themes, linters, vcs, ai, frameworks, tools, other`. Unknown
  ones are only warned about (`:43-46`).
- Unknown `contributes.<point>` keys are skipped with a warning, not an error (`ide-extension/src/registry.rs:232-264`).
- `[[contributes.languages]]` takes only `path` (`deny_unknown_fields`, `plugin_point.rs:127-132`). The file is read
  from the package and parsed with `parse_definition` (`:135-139`). A parse error fails install and check with
  `languages/<file>: invalid language definition: …`.

What the real `openidea-plugin check` adds on top, and why the scratch verifier could not run it:
- `check` (`crates/ide-host/src/bin/openidea-plugin/main.rs:362-414`) calls `PluginHost::preview_install` →
  `validate_package` (`ide-host/src/plugins/mod.rs:3065-3082`).
- That step also requires `dist/plugin.wasm` to **exist and compile** as a component of a compatible API version.
- `check` lives in `ide-host`, which was deliberately not built. Run it on the real package once it is built.

---

## 8. Corrections to the existing research notes

1. `docs/research/openidea-plugin-api.md` §10 "Syntax highlighting options" 1 and 2, and
   `openidea-host-internals.md` §1.4 "Recommended Starlark language TOML" (`ui-mode = "Python"`):
   - `ui-mode` and syntax-provider **highlights** are mutually exclusive (`document.ts:718`).
   - With `ui-mode = "Python"`, `SyntaxProvider::highlights` is never called; outline and folding still are.
   - Choose one. Recommendation: no `ui-mode` plus a syntax-provider lexer, as Solidity does, plus semantic tokens.
2. `openidea-plugin-patterns.md` "Starlark sketch" lists `tree-sitter = "python"`. It is **ignored** for plugin
   languages, now CONFIRMED (§2.3) rather than "likely".
3. `hirschgarten-languages.md:913`: buildifier "or language TOML `formatter`" is **wrong**. Only the plugin
   `formatting` kind works, and it must be selected in settings (§6).
4. `openidea-plugin-api.md:811` [INFERENCE] "BUILD can't be indexed" is CONFIRMED. The notes missed that **dotfiles**
   (`.bazelrc`, `.bazelproject`, `.bazelversion`) also have no `Path::extension()`, that extensions must be ASCII
   alphanumeric (no `bzl.template`), and that there is only one indexer per plugin.
5. The language TOML has no bracket, auto-closing or indent-rule keys. Unknown keys are **silently ignored** and
   `ui-mode` is **not validated** for plugin languages, so `check` will not catch typos there. This is new.
6. `.bazelrc` can be matched by `extensions = ["bazelrc"]`. Detection strips at every dot, including the leading one,
   so `user.bazelrc` is covered too. The notes only proposed `filenames`.
7. Activation: "Add `activation = ["on-language:starlark"]`" is optional. Syntax and provider calls activate the plugin
   on demand (`mod.rs:2007`; docs :31-32).
8. Structure view precedence: LSP `documentSymbol` beats plugin `document-symbols`, which beats the syntax-provider
   outline (`commands.rs:133-171`). With starpls running, the plugin outline is hidden unless starpls returns nothing,
   or unless `document-symbol` is left out of starpls's `features`.
9. `openidea-plugin-api.md:1059-1060` "plugin formatter takes precedence over automatic formatters" is true only
   **after** the user selects it per language. Nothing selects it automatically (`formatter.rs:803-805`).

---

## 9. How this was verified

- A scratch crate in `/tmp/gd-verify/verifier`, outside the repo, now deleted, depended **by path** on the real
  `crates/ide-extension`. It called `Manifest::load`, `needs_api` and `declarations` on the package in §7.
- It also contained verbatim copies of:
  - the `LanguageConfig` serde struct and `validate_definition` (ide-language);
  - the providers `Decl`, kinds and checks (ide-host);
  - the documentIndexers checks (ide-host);
  - detection steps 2, 3 and 5 of `registry.rs` (`by_name`, `name_globs` with `wildcard_match`, the per-dot
    extension loop).
- Output (abridged):

```
manifest OK: gleisdreieck.bazel 0.1.0 engine=^1.21 activation=[on-language:starlark, …]
providers OK: [completion, definition, code-actions, hover, diagnostics, semantic-tokens, inlay-hints, formatting, signature-help, document-links, gutter-actions, rename] for [starlark]
providers OK: [completion, hover, diagnostics, code-actions] for [bazelrc, bazelproject, bazelversion]
documentIndexers OK: [bzl, bazel, bzlmod, star]
language OK: languages/starlark.toml / bazelrc.toml / bazelproject.toml / bazelversion.toml
BUILD -> starlark (ext "" indexer=false)        BUILD.bazel -> starlark (ext "bazel" indexer=true)
WORKSPACE -> starlark (indexer=false)           WORKSPACE.bzlmod -> starlark (ext "bzlmod" indexer=true)
MODULE.bazel / REPO.bazel -> starlark (indexer=true)   defs.bzl, x.star -> starlark (indexer=true)
tmpl.bzl.template -> starlark (ext "template" indexer=false)
.bazelrc -> bazelrc (ext "" indexer=false)      user.bazelrc -> bazelrc
.bazelproject -> bazelproject                   .bazelversion -> bazelversion
build -> plaintext                              BUILD.txt -> plaintext
```

- Not run:
  - the real `openidea-plugin check`, which needs ide-host and a built wasm;
  - the UI and runtime: actual highlight rendering, starpls behaviour, buildifier flags.
