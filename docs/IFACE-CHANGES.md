
## WP3 — gd-builtins (2026-12-06): additive only, no frozen signature changed

No item listed in DESIGN.md §2.4.4 was changed or removed. Additions (allowed by §0.4) that other packages may rely on:
- `Env::{ALL, as_str, parse}`; `EnvSet::{EMPTY, ALL, with, insert, is_empty, iter, from_names}` + `FromIterator<Env>`.
- `Param::{bare_name, has_name_or_alias, label}`; `Function::{param, from_raw}`. `Param::name` keeps the upstream
  `*`/`**` prefix of varargs/kwargs (as in HG); `Param::kind` is derived from it.
- `Builtins::{from_functions, version, iter, len, is_empty}` — `from_functions` builds hand-written sets for fakes
  (WP4 `TestWorld`).
- `type_check_functions()` — typed-Starlark `cast`/`isinstance` (HG `StarlarkTypeCheckFunctions`, `Origin::Synthetic`);
  deliberately **not** in `Builtins` because HG offers them only where typed Starlark is enabled (WP4 decides).
- `KNOWN_GLOBAL_VALUES` (non-callable globals used by `is_known_global`).
- `docs::summary`; `complete::{function_candidate, active_param, LIST_LITERAL_FUNCTIONS, ARGUMENT_SORT_PREFIX}`.
- `pub mod data` — raw HG schema (`RawFunction`, `RawParam`), merged-file format (`Merged*`, `merge`, `render_merged`),
  embedded data constants; shared with `xtask gen-builtins`.
- (WP3 verifier, 2026-12-06) `complete::param_ranges(&SignatureInfo) -> Vec<Option<(usize, usize)>>` — UTF-8 byte
  range of each parameter label inside the signature label, found sequentially. The plugin's signature-help glue must
  convert these to `ParameterLabel::Offsets` (UTF-16) instead of sending `ParameterLabel::Text`: the host resolves text
  labels to their first occurrence (`OI/crates/ide-host/src/plugins/language_features.rs`), which highlights the wrong
  parameter for ~15 builtins per version (`licenses` after `applicable_licenses`, `tags=[]`, `local`, `x`, …).

## WP2 / WP2b — gd-label, gd-index (2026-12-06)

**WP2b-1 (gd-index, interface change, additive field):** `TargetIndex` gains
`pub deps: BTreeMap<String, Vec<String>>` (label → direct dependency labels, display form) with
`#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]`. Reason: HG `ExecutableTargetsComputer` (the
`executables_for_file` semantics required by §2.4.10a: same-package preference, transitive dependents, cap 5) needs
dependency edges and `TargetSummary` has none. `TargetSummary` is unchanged (no struct-literal breakage);
`TargetIndex` cannot be built by struct literal outside the crate (private maps), so the new field breaks nobody.
Persisted indexes without `deps` still load. Producers: `from_query` fills it (`deps`, `runtime_deps`, `exports`,
`embed`, rule labels in `srcs`); **WP8b `index_from_graph` should fill it** from the graph's compile/runtime deps
(otherwise `executables_for_file` only finds direct executable owners). DESIGN.md §2.4.10a updated.
Clarification (no type change): `TargetSummary::build_line` is **1-based** (as in the query `location`).

Additive public items (no frozen signature changed):
- gd-label: `impl Display/FromStr for Label`, `Display for PackageSpec/TargetSpec`, `PackageSpec::segments`,
  `Label::is_wildcard`, `impl Error for LabelError`, `RepoMapping::repo_at(root, output_base) -> Option<String>`,
  `REPO_MARKER`, `Resolver::resolve_file` (HG `resolveFileTargetToVirtualFile`: regular files only),
  `glob::{validate_pattern, part_matches, try_expand}` (`try_expand` → `None` when a `Vfs` answer was unknown; use it
  for `World::glob`). `Resolver` now lives in a private module and is re-exported at the same path.
- gd-index: `MAX_EXECUTABLE_DEPENDENTS`, `DEP_ATTRS`, `display_label`, `langs_for_kind`, `lang_of_file`,
  `TargetSummary::{new, is_runnable, name, package}`, `TargetIndex::{deps_of, executables_for_target}`.

## WP11a — gd-engine core (2026-12-06): additive only, no frozen signature changed

No item listed in DESIGN.md §2.4.13 was changed or removed. Additions (allowed by §0.4):
- `persist`: `names::{bep_run(config_id), bep_run_adhoc(slot)}` (Appendix A names; `bep_run` equals
  `gd_runtest::ids::bep_file_for`), `BEP_SLOTS`; `Meta` (the `v1/p/<h>/meta` record, serde, unknown fields ignored:
  `root, last_sync_ms, outcome, bazel_release, execution_root, snapshot_version, snapshot_shards, written
  {rel path → hex16 fnv}, onboarding {flag → bool}, job_in_progress: Option<JobMarker{kind, title, started_ms}>}` with
  `new/parse/to_json/load/save/claims_snapshot/shards_present/forget_snapshot`); `SnapshotCommit` (enforces
  shards → index → runconfigs → meta; meta = commit point); `data_path`, `index_to_json`, `index_from_json`.
- `api`: `JobKind::name`, `UiAction::new`, `ProjectState::new`, `SyncStatus::status_text`.
- `fake` (feature): `FakeIo::{new, load_transcripts, push_transcript, load_errors, set_placeholder, substitute,
  advance, set_tick_ms, set_poll_cost_ms, tick, run_until_idle, set_capabilities, grant, revoke, set_trusted,
  fail_next_spawn, add_project_file, project_file, add_external_file, external_file, data_file, storage_value,
  write_log, spawned, live_handles[_of], max_live_handles[_of], killed, released, unmatched, unused_transcripts,
  dropped_bytes}`, `Transcript{,Chunk,Exit,Write}` (+ builders), `SpawnRecord`, `glob_match`, `FAKE_{WORKSPACE,
  OUTPUT_BASE,EXEC_ROOT,DATA}`.
- Transcript semantics fixed by FakeIo (§6.7 left them open): `after_ms` = delay since the **previous chunk** (the
  spawn for the first), as recorded by WP12a (sum of `after_ms` = run duration); prefix elements match exactly or,
  when ending in `=`, as a string prefix (all WP12a recordings match their own `argv` under this rule — test
  `fake::tests::recorded_transcripts_replay`); each transcript is used once, first match in file-name order; `writes`
  are applied when the exit is delivered; extra optional `text` (inline content) in writes.
- Crate-internal extension surface for WP11b/WP11c (not public): `engine::job::{Job, JobCx, Step, BazelRun, JobEnd,
  RunExit, BepRead, Abort}`, `Engine::push_job`, and `Engine::make_job` (each WP replaces its `Request` arms there).
- (WP11a verifier, 2026-12-06; semantics only, no signature change) `ProjectState::last_bep_dir` is the **directory**
  of the root's BEP files (the plugin data dir, set when the first job with a BEP file spawns) — the value for
  `gd_runtest::configs::Prefs::bep_dir`; `HostIo::now_ms` is wall-clock ms since the Unix epoch (it is persisted in
  `meta.last_sync_ms` and compared across sessions); FakeIo `after_ms` switched from absolute to relative (above).

## WP12a — fixtures and stage-1 recordings (2026-12-06): no Rust API; §6.7 format clarified, layout extended

No crate API is touched. The normative recording format of DESIGN.md §6.7 is kept; points it left open, as produced by
`scripts/record-fixtures.sh` (details in `fixtures/recorded/MANIFEST.md` and each `bazel-<ver>/<ws>/MANIFEST.md`):
- **Transcripts** (`transcripts/<NN>-<cmd>.json`) carry the §6.7 fields `argv_prefix`, `chunks`, `exit`, `writes` plus
  two extra fields FakeIo may ignore: `argv` (full argv after the program, normalised) and `duration_ms`.
  `argv_prefix` = `[command, second argument cut after "="]` (e.g. `["build", "--tool_tag="]`, `["mod",
  "dump_repo_mapping"]`, `["test", "//java:test"]`), matched element-wise as string prefixes. `chunks[].after_ms` =
  delay since the **previous chunk** (the spawn for the first); a final chunk with empty `stdout`/`stderr` carries the
  delay until exit. Chunks group ≤ 500 ms of output, ≤ 1 MiB per stream, never split a UTF-8 sequence. `exit` is an
  integer or `"killed"`. `writes[].abs` uses the placeholders (`$EXEC_ROOT/bazel-out/...`); besides the §6.7
  placeholders the files may contain `$OUTPUT_USER_ROOT` and `$DARWIN_USER_DIR` (install base, macOS temp root) —
  FakeIo needs to substitute only `$WORKSPACE`, `$OUTPUT_BASE`, `$EXEC_ROOT`, `$DATA`.
- **Layout additions** (consumers: WP6/WP7/WP8b/WP10/WP11): BEP files are `bep-{probe,sync,build,build-error}.json` and
  one `bep-test-<variant>.json` per test run (no single `bep-test.json`); test.xml files live under
  `testlogs/<variant>/<path below bazel-testlogs>` (e.g. `testlogs/cpp-sharded/cpp/test/shard_1_of_2/test.xml`)
  because a run produces several; extra samples `dump_repo_mapping-multi.txt`, `show_repo-all.{txt,ndjson}`,
  `query-expr.txt`, `targets.txt`, `build-error.txt`. Info files keep the aspect's basename (`<hash>.<name>.json`); a
  second file with the same basename (same label, other output directory) gets `@<bazel-out dir>` appended.
- (WP2 verifier, 2026-12-06; behaviour only, no signature change) `Resolver::{resolve, resolve_file}`: explicit
  `@//x` / `@@//x` now resolves in the **main** repository even when written inside an external repository (only
  `//x` stays in the containing repository); an apparent name while `RepoMapping::mode == RepoMode::Unknown`, or an
  unmapped external repository while `output_base` is `None`, gives `Resolved::Unknown` instead of `Unresolved`
  (callers must not flag such labels before `bazel info` / `dump_repo_mapping` have run); target names with `.`/`..`
  segments are `Unresolved`. `parse("@")` / `parse("@@")` are `LabelError::Invalid`.

## WP1 — gd-starlark-syntax (2026-12-06)

**WP1-1 (interface change, new enum variant):** `ast::BinOp::Pow` (`a ** b`). HG's grammar accepts `**` (power_tail)
so that `StarlarkUnsupportedPythonSyntaxInspection` can report it; without a variant the tree could not represent it.
Exhaustive `match`es on `BinOp` (none exist outside the crate today) must add the arm. `BinOp::as_str` added.
**WP1-2 (additive fields, allowed by §2.4.2 "WP1 may only add fields"):** `ast::DictEntry::double_star: bool` — `**d`
inside a dict literal (also reported by the unsupported-syntax inspection) is an entry with the operand in `key` and
`value: None`; `ast::AugAssignStmt::ty: Option<Expr>` — the annotation of `x: T += 1` (HG keeps it in the tree).
DESIGN.md §2.4.2 updated.

Semantics fixed by the implementation (no signature change):
- `AssignStmt::targets` has exactly **one** entry, the whole left side (a `Tuple` for `a, b = …`): Starlark has no
  chained assignment and HG reports `a = b = 1` as a syntax error. `x: T` on a plain name is `Stmt::TypeDecl`; on any
  other target (`a.b: T`, recovery cases) it is `Stmt::Assign { ty: Some, value: None }`. An annotation whose type is
  missing is `Expr::Error` (so `ty` is `Some` whenever a `:` was written).
- `(a, b)` is `Expr::Paren(Tuple)`; `()` is an empty `Tuple` (range includes the parentheses); a generator, list
  comprehension and dict comprehension replace the bracket node (HG "upper" rules). `Expr::unparen` strips parens.
- Statements of an unexpectedly indented block are flattened into the enclosing list after a `Stmt::Error`
  ("Unexpected indent"), as HG's private `unexpected_block`.
- Missing mandatory children are `Expr::Error` with an empty range at the end of the previous token (e.g.
  `Arg::Named::value`, `TypeDeclStmt::ty`); a missing `def` name is an `Ident` with an empty name.
- `Parse::tokens` are the **physical** (lossless) tokens; `lexer::logical` ends with one `Eof` token.
- Zero-length `SyntaxError`s sit at the end of the token before the missing element (IntelliJ placement).
- Parsing is total with bounded recursion: past 100 nested levels or a tree depth of 1000 (operator/postfix chains
  count) the rest of the text becomes one `Stmt::Error` "Code is nested too deeply".
- `query::BuildTarget::name_range` is the **content** range of the `name` literal (between the quotes, as the
  indexer keys of §4.7.6); `build_targets` includes dotted callees (`native.genrule`, `kind = "native.genrule"`),
  while `top_level_calls` keeps to plain-name callees as documented. `outline` rule targets use symbol kind
  `"struct"` (`outline::TARGET_SYMBOL_KIND`) and `name_range` = the whole `name` literal.

Additive public items: `lexer::{Kw::{as_str, is_reserved, from_word}, Op::{as_str, is_aug_assign},
TokenKind::{is_trivia, is_synthetic, is_open_bracket, is_close_bracket, debug_name}}`; `ast::{walk_stmt, walk_expr,
Stmt::range, Expr::{range, unparen, as_ident, as_str, dotted_name}, Arg::{range, value, name}, CompClause::range,
LoadSymbol::local_name}`; `query::NodeRef::range`; `outline::{bound_names, TARGET_SYMBOL_KIND}`;
`folding::FoldKind::as_sdk_str`; `highlight::is_builtin_function`.

## WP6 — gd-bazel-cli (2026-12-06): additive only, no frozen signature changed

No item listed in DESIGN.md §2.4.8 was changed or removed. Behaviour clarifications (DESIGN.md §2.4.8 comments updated):
- `options_probe` carries `sync_flags` **and** `build_flags` (order: `build --tool_tag --nobuild <sync_flags> --curses=no
  --color=no --noprogress_in_terminal_title <build_flags> <BEP>`), as HG's empty build does, so the probe sees the sync
  build's configuration (and does not change it).
- `sync_build`: `<existing>` build tag filters = last of `build_flags`, else `sync_flags`, else the probe; every
  `--build_tag_filters` (`=v` and two-argument form) is removed from `build_flags`/`sync_flags` because the merged value
  replaces it (a later `build_flags` value would otherwise drop `-no-ide`; HG has that bug). `--remote_download_outputs`
  effective value: flags (incl. `--remote_download_{minimal,toplevel,all}`), else the probe.
- Inline targets are always emitted after `--`; `mod_show_repo` sorts and deduplicates names (HG); `mod_dump_repo_mapping`
  keeps request order (output is zipped with it). `info`/`query`/`mod` builders carry no `Common` options (= recorded argv).
- `Common.color` applies to `build`, `run_label`, `cquery_files`, `aquery_cpp_compile`; sync build and probe always
  `--color=no` (Appendix A). Empty `tool_tag` / `bep_json` omit their flags.
- `status_of`: 3 → `TestsFailed` for test/coverage, `QueryPartial` for every other command; negative codes → `Killed`.

Additive public items:
- `Targets::spill(patterns, file) -> (Targets, Option<(path, contents)>)` + `MAX_INLINE_TARGETS = 200` (the pattern-file
  switch; > 200 → `PatternFile(file)` + file contents), `Invocation::{with_pattern_file, cmd}`, `Cmd::from_word`.
- `QueryOutput::as_str`, `BEP_UPLOAD_WAIT`, `FALLBACK_VERSION` (7.5.0, HG; used for version defaults when the release is
  unknown), `impl Error for CliError`.
- `mod_show_repo_batches(names, json)` + `SHOW_REPO_BATCH` (≤ 253 names per call, host argument limit).
- `is_expected_bazelbsp_skip(line, prefix)` (§4.2.1 expected `ERROR: Skipping '//<prefix>.bazelbsp/...'`),
  `is_busy_lock_line(line)` (`BUSY_LOCK_MARKERS`).
- `query_out::workspace_ruleset_names(stdout)` (HG `parseWorkspaceExternalRulesetNames` for `workspace_external_query`).
- `mod_out::bad_repo_from_stderr(stderr)` (HG `extractBadRepoFromError`, retry a `show_repo` batch without it),
  `mod_out::ShowRepo::canonical()`.

## WP5 — gd-projectview, gd-bazelrc (2026-12-06): additive only, no frozen signature changed

No item listed in DESIGN.md §2.4.6 / §2.4.7 was changed or removed. Clarified semantics of frozen items:
- `rc::COMMANDS`: the hirschgarten list (23 commands) **plus `startup`** (startup options are in the flag DB but missing
  from HG's completion list). `rc::RcImport::range` = the path token (keyword when the path is missing), `path` has
  surrounding quotes removed. `rc::RcFlag::name` is `""` for positional values (`//...`, `-//x`); `value` = raw text
  after `=`, or of the space-separated value tokens. `rc::diagnostics` also returns `rc.errors` (code `syntax`).
- `flags::lookup` additionally resolves single-letter abbreviations (`-c` → `compilation_mode`); hirschgarten reports
  `-c` as unknown. `flags::Flag::applies_to` treats `always` like `common`.
- `gd_projectview::PvContext::target_labels(prefix)` is called with the typed text (targets) or `//<typed dir>`
  (directories) and may return a superset. `PvContext::is_dir` is unused. `PvContext::exists` answers imports
  (normalised project-relative path) and `bazel_binary`/`import_run_configurations` (project-relative or absolute).
- `derived_patterns`: `has_build_file(dir)` must answer "a BUILD file at or below `dir`" (hirschgarten
  `hasBuildFileBeneath`); `None` keeps the excluded pattern.
- `Diag::code` values: `gd_projectview::codes::*` (the seven HG problem ids + `syntax`), `gd_bazelrc::rc::codes::*`,
  `gd_bazelrc::version::codes::*`.

Additive public items:
- `gd_bazelrc::psi` — a small `PsiBuilder` port (`Builder`, `Node`, `Child`, `NodeKind`, `Token`, `Marker`, `dump`,
  `LeafName`), shared with gd-projectview.
- `rc::{debug_tree, codes, Tk, Nk}`; `version::{highlights, codes}`.
- `flags::{all, by_name, expands_to, doc_markdown, short_help, FLAGS_JSON}`, `Flag::{is_negatable, has_effect,
  has_metadata, is_no_op, is_hidden, is_deprecated, applies_to, keys, title}`.
- `gd_projectview::{codes, debug_tree}`.

## WP8a — gd-sync `aspect`, `rulesets` (2026-12-06): additive only, no frozen signature changed

No item listed in DESIGN.md §2.4.10 (`aspect`, `rulesets`) was changed or removed. Clarified semantics of frozen items:
- `AspectConfig::dir` is where the files go (project-relative); the Bazel package of the aspect is
  `<package_prefix><dir>` (e.g. `dir = ".bazelbsp"`, `package_prefix = "sub/"` → `//sub/.bazelbsp/...`). `dir = ""`
  means `.bazelbsp`. `os` is Java's `os.name` of the machine Bazel runs on, written lower-cased (`common/actions.bzl` switches to
  `cmd.exe` actions when it starts with `windows`). Native tools may use `aspect::java_os_name(std::env::consts::OS)`;
  the wasm plugin must not (`consts::OS` is `wasi` there) and has to derive the host OS itself (e.g. from the shape of
  `bazel info output_base`: a drive letter → `windows`). [verifier note, WP8a review]
- `Binding` strings are the repository part of the rewritten `load()`: `Canonical("@@rules_java+")` (`"@@"` = main
  repository, when the project *is* the rule set), `Apparent("@io_bazel_rules_kotlin")`; a missing `@@`/`@` is added.
- `materialize` also writes `config/cc_debug_aspect.bzl` (IA `writeAspectConfig` writes both aspects); 43 files,
  sorted by path, each starting with `aspect::HEADER`. It applies HG's "Java is builtin on Bazel ≤ 7" itself, so a
  hand-made config behaves like HG `deployIntelliJAspect`.
- `rewrite_load_line` returns non-load lines unchanged; `None` also for builtin field loads (`CC_TOOLCHAIN_TYPE`,
  `PYTHON_TOOLCHAIN_TYPE`, `JAVA_SEMANTICS`) whose constant only `materialize` can inject.
- `rulesets::detect` input conventions (DESIGN.md §4.2.2 S5): bzlmod → `direct` = `parse_mod_graph_direct_deps`,
  `show_repo` = results for `repos_to_show(direct)` (others are ignored, as in HG); WORKSPACE → `direct` =
  `rulesets::workspace_deps(workspace_ruleset_names(..))`, `show_repo` unused; both enabled (Bazel 7 default:
  bzlmod + WORKSPACE) → `direct` = the graph deps followed by `workspace_deps(..)` (HG unions both name lists);
  non-empty `enabled_rules` replaces both. The root module's own name is read from `mapping` (apparent names mapped
  to `""`). `version = None` → HG fallback 7.5. `Detected::notes` = deprecation warnings (rules_proto).
- `rulesets::repos_to_show` returns `show_repo` arguments `@<apparent name>` (or the module name without
  `apparentName`), for direct deps whose module or apparent name is a known rule-set name.

Additive public items:
- `aspect::{DIR_NAME, HEADER, ASPECT_NAME, java_os_name}`, `RuleSet::{ALL, ia_name, from_ia_name, default_repo}`.
- `rulesets::workspace_deps(names) -> Vec<ModuleDep>`.
- Native examples (not part of the plugin): `cargo run -p gd-sync --example materialize_aspect` (used by
  `scripts/aspect-smoke.sh`) and `--example parse_infos` (`aspect-smoke.sh --parse-check`, needs WP8b `info`).

## WP4 — gd-starlark-sema (2026-12-06): additive only, no frozen signature changed

**WP4-1 (`World`, two provided methods with defaults — existing implementors keep compiling):**
- `fn document_text(&self) -> Option<&str> { None }` — the analysed document's text. `Parse` carries no text and
  `analyze`/`diagnostics` take none, but HG messages quote source text: "Missing closing quote [\"]" needs the quote
  character, "Cannot assign to 'f()'." the target text, and duplicate dict keys must be compared byte-exactly
  (`"\303\251"` == `"é"` but != `"\351"`, HG `StarlarkStringDecoder`). Without it sema falls back to `"` and to
  renderings of the tree. **13a-1: implement it** (the document text is at hand in every provider call).
- `fn file_label(&self, abs_path: &str) -> Option<String> { None }` — `@@<repo>//<pkg>:<rel/path>` of a file, derived
  only from its project-relative path and the plugin's `BuildIndex` (§4.7.6; HG `bindToElement`). `index_edges` needs
  the file's own package to build keys and must not read other files or the repo mapping; `rename` needs the canonical
  label of a renamed BUILD target (`TargetRename::canonical_label`) and `label_reference_edits` compares candidates by
  it. With `None`, `index_edges` returns no edges and `rename` plans no cross-file target rename (in-file edits still
  happen). **13a-1: implement it** (main repository: `@@//<pkg>:<rel>`; external files: apparent-name best effort).

Additive public items: `pub mod codes` (`codes::ALL` + one constant per diagnostic code of §4.7.4).

Semantics fixed by WP4 (no type change): `document_links` ranges are string **content** ranges; an empty
`Builtins` (before warm-up) counts as unknown (no `undefined-variable` / builtin `call-validation`);
`unused-declaration` diagnostics have `Severity::Hint` + `unnecessary`; `TargetHint::label` is inserted verbatim.

## WP10 — gd-runtest (2026-12-06): three small changes of the own frozen API, the rest additive

DESIGN.md §2.4.12 updated accordingly. No consumer existed yet (gd-engine/plugin only mention the paths).

**WP10-1 (`detect::EntryKind`, changed):** `Gtest { suite, name }` gains `kind: GtestKind` (new enum `Test, TestF,
TestP, TypedTest, TypedTestP`), and two variants `UnittestMethod { class, method }` / `UnittestClass { class }` are
added. Reason: `filter::for_entry` must pick `Suite.Name` / `*/Suite.Name/*` / `Suite/*.Name` / `*/Suite/*.Name`
(§4.5.2 correction 2) and HG passes `Class.method` for unittest but `path::Class::func` for pytest
(`PythonBazelRunUtils.kt`); the frozen variants carried neither fact. Struct literals of `Gtest` and exhaustive
matches over `EntryKind` must add the field/variants.

**WP10-2 (`configs::Prefs`, new field):** `pub version: Option<gd_core::BazelVersion>`. The §4.4.1 table adds
`--remote_download_regex` only for Bazel ≥ 7 and `export` had no version input. `Prefs` derives `Default`; build it
with `..Prefs::default()`. **WP11c:** pass `ProjectState`'s release.

**WP10-3 (`testtree::TargetLookup`, provided method — existing implementors keep compiling):**
`fn location(&mut self, label, suite: Option<&str>, case: Option<&str>, hint: Option<(&str, u32)>) -> Option<(String,
u32)> { None }` — §4.4.4 step 3 needs node locations ("line from a cached scan") and test.xml `file`/`line` hints;
the parser has neither the project root nor the index. Returned: absolute path inside the project root, 0-based
line. **13b: implement it** from the index (`build_file`/`build_line` for targets) and `detect::scan` +
`detect::locate` for suites/cases; only answer paths inside the project root (the host rejects the whole batch
otherwise). Clarification: `test_xml(label, shard, run)` uses 1-based shard/run as BEP and the console headers do
(`(1, 1)` = unsharded single run); for flaky targets answer the newest attempt.

Id scheme extension (no type change): a case without a suite is `C:<label>::<case>` (parent `T:<label>`); a Go test
with subtests is the suite `S:<label>:TestX` with cases `sub`, `sub/deeper`.

Additive public items:
- `ids::{MAX_ID_LEN, kind_of}`.
- `detect::{GtestKind, EntryKind::{is_test, display_name}, entry_point_class, candidates (the whole §4.5.2
  candidate rule over a TargetIndex), locate (tree node → scanned line)}`.
- `filter::{FilterArgs::{flags, is_empty}, PYTEST_JUNITXML, merge_env (HG PYTEST_ADDOPTS merge), go_filter,
  jvm_filter, gtest_pattern}`; `for_entry`/`for_rerun` put `lang_env(lang)` into `test_env` of test entries.
- `argv::{Mode::{command, parse}, TestOutput::{as_str, parse}, Request::new, TEST_DOWNLOAD_REGEXES,
  ACTION_ENV_WARNING, process_env (run → client env), extra_args (start_run extras not already in the config
  args), parse_target_list (HG TargetListParser)}`.
- `configs::{MAX_ENTRIES, MAX_NAME_UTF16, MAX_ARGS, MAX_ARG_BYTES, is_valid, for_target, adhoc}`.
- `testtree::{TestEvent::id, target_id, suite_id, case_id, MAX_NODES}`.
- `script::ExecutableInfo::{env_var, test_xml, dirs_to_create}`.

Behaviour notes for consumers: `argv::args` follows the §4.4.1 table (no `--tool_tag`, like the WP12a recordings),
honours `Common::color`, de-duplicates `--test_env`, puts negative patterns after a final `--`, and applies
`debug_patch` when `Request::debug` is set. `parse_run_script` returns an error for manifest-only runfiles (the
binary must be looked up in `<TEST_SRCDIR>/MANIFEST`, which a pure function cannot read).

WP10 verification (no type change): one `TestStreamParser::feed`/`finish` call starts test.xml reads only up to
≈ 512 KiB of XML / ≈ 1.5 MiB of events; further reads (e.g. the summary lines of a large `--test_output=errors` run,
which arrive in one chunk) are queued and done at the start of the next call. Target statuses are never delayed.
**13b:** keep feeding chunks to the run's parser until the run ends; `finish` drains what the budget allows.

## WP8b — gd-sync `info`, `reduce`, `paths`, `graph`, `scope`, `snapshot`, `index_from_graph` (2026-12-06)

No frozen function signature changed. Two struct changes (additive fields, all `#[serde(default)]` so persisted
records without them still load; struct literals outside the crate must add them or use `..Default::default()` —
none exist today). DESIGN.md §2.4.10 updated.
- **WP8b-1 (`reduce`, additive fields):** `InfoSummary::generator_name: Option<String>` (HG `WorkspaceTargetGraphBuilder`
  links a macro-generated target to an alias root, BAZEL-3048); `PySummary::{interpreter: Option<String>,
  generated_sources: Vec<String>}` (HG Python SDK and generated-only targets, needed by `model` for `PyModel.interpreter`
  and generated roots); `GoSummary::{embed: Vec<String>, goroot: Option<String>}` (a `go_test` inherits its import path
  through `embed`; `GoModel.goroot` = two dirs above `sdk_home_path`). **Semantics:** `JvmSummary::javac_opts` keeps
  only the language-level options (`-source`/`-target`/`--release` + value, `=value` forms, `--enable-preview`;
  `reduce::language_level_opts`) — the model only derives the Java level from them, and the ≈ 15 rules_java default
  options per JVM target cost ~20 MiB per 50 000 targets (D12).
- **WP8b-2 (`snapshot`, additive field):** `SyncSnapshot::roots: Vec<String>` (graph roots). `merge` unites them so the
  engine can rebuild `TargetGraph` and `imported` over merged summaries after a partial sync (HG merges `rootTargets`).

Semantics fixed by the implementation (no signature change):
- `paths::PathResolver::resolve` follows HG `BazelPathsResolver.resolve` order; local repos (`external/<r>`, `../<r>`)
  map to `Place::Workspace` when inside the workspace, else `Place::Absolute`; Bazel-7-style `external/<r>/…` sources
  and the sibling layout `../<r>` give `Place::External`. `exec_path` returns an **absolute** path (`external/…` below the
  output base, everything else below the execution root).
- `info::parse_json` tolerates `null` (treated as absent) and requires a non-empty `key.label`. `parse_textproto` knows
  repeated fields by name (IA schema), `env`-style maps and enum value names.
- `graph::TargetGraph` is keyed by display-form label: infos of one label (target + exec configuration, or two output
  directories) are merged (target configuration primary, deps/srcs united). `imported(depth < 0)` follows **all** dep
  kinds (HG `runtimeDependencies = maxDepth < 0`). `unknown_repos` also skips repos already in
  `canonical_to_path` (the engine should record non-local `show_repo` results there, like HG
  `nonLocalCanonicalRepoNames`), `bazel_tools`, and returns nothing in WORKSPACE mode.
- `scope::classify` takes **workspace-relative** paths (trailing `/` = directory) and implements HG's "sync these
  files" scope: sources map to `//<owning pkg>:all`. For §4.2.5 `files-changed`, WP11c should filter with the new
  `scope::file_kind` first (a plain source edit must not trigger a partial sync). `shard` = HG `shardTargetsToBatches`
  (repo/package grouping, soft size clamped to 1..=10 000, every exclude in every shard).
- `index_from_graph` indexes the **imported** targets only; `deps` = compile/exported/runtime edges (no toolchain/tool);
  `build_file` only from `build_file_in` (`None` when unknown, so the query `location` wins in `TargetIndex::merge`).
- Snapshot shard format: shard 0 `{"kind":"header","header":{…,"summary_count":N}}`, then
  `{"kind":"summaries","start":i,"items":[…]}`; a single summary larger than `max_bytes` gets its own (oversized)
  shard; `ShardReader` rejects other versions, missing/duplicate headers and out-of-order shards.

Additive public items: `info::{JavaProvider, TestInfo, ExecutableInfo, ProtobufTargetInfo, …}` typed mirrors (already in
iface-v1) are used with `serde_json::from_value`; `paths::{Place::{workspace_rel, to_abs}, PathResolver::from_info}`;
`reduce::{DepKind::{from_type, is_compile}, InfoSummary::{is_test, is_runnable, name, package_path},
language_level_opts}`; `graph::TargetGraph::{iter, roots, rdeps, into_parts}`; `scope::{FileKind, file_kind,
MAX_TARGET_SHARD_SIZE}`; `snapshot::MAX_SHARD_BYTES`.

**Open issue for the architect (D12 memory acceptance):** the synthetic 50 000-target pipeline
(`crates/gd-sync/tests/memory.rs`) peaks at ~182 MiB natively: ~100 MiB for the gd-sync part (summaries 88 MiB, graph,
imported set, shards) plus **~81 MiB retained by the `gd_index::TargetIndex`** built by `index_from_graph` (WP2b's
representation: per-target strings, `deps` map with label copies, `by_file`/`by_label` maps with key copies). The
128 MiB budget of §2.4.10 therefore cannot be met by gd-sync alone; the test asserts ≤ 128 MiB for the gd-sync part
and ≤ 200 MiB combined (regression guard). Options: an interned/indexed `TargetIndex`, boxing the language parts of
`InfoSummary` (−8 MiB), or re-budgeting (wasm32 halves pointer-sized fields, so linear memory use is lower than the
native measurement). The engine also keeps the quick-sync index alive during S8b, which this test does not model.

## WP13a-1 — plugin Starlark editor (2026-12-06): no frozen item changed; plugin-internal API for 13c, deviations

No frozen part of the plugin crate (`exports.rs`, the `Gleisdreieck`/`ProjectUi` structs, the routers) and no field
type name (`DocCache`, `WorldCache`, `BuildIndex`) changed; the `editor::*` dispatch signatures are unchanged
(13a-2's per-language functions keep the WP0 signatures). Additive, for other plugin packages:
- **13c warm-up:** `buildindex::warm(p, root) -> bool` — one step of the root's BUILD index (first step merges
  `engine.project(root).index` packages, then one `find_files` glob per call: `**/BUILD`, `**/*.bazel`,
  `**/WORKSPACE*`, `**/*.bzl`; ≤ 4 calls). Call it from `gd.warm` per Bazel root until `true` (§3.6). Not calling it
  only makes editor answers "unknown" (no wrong diagnostics); the document indexer loads it on first use itself.
- `editor::on_files_changed` (already routed by `events.rs`) also handles relative paths (joined with
  `FilesChanged::project`) and drops per-generation probe/listing caches when `FilesChanged::generation` moves.
- `world::{SdkWorld, Facts, Shared, Budget, HostFs, ProjectFs, NullFs, WorldCache, file_label, empty_builtins,
  parse_bazelversion}`, `doccache::{DocEntry, SyntaxEntry, guess_kind}`, `buildindex::{RootIndex, Known, GLOBS}`,
  `convert::Text` + converters (UTF-16 signature-help parameter offsets via `gd_builtins::complete::param_ranges`).
- `editor::run_command` implements `pv-add-dir`/`pv-exclude-dir` (§4.9: `gd_projectview::edit_directories` on the
  active view — setting `projectViewFile`, else storage `persist::keys::pv`, else `gd_projectview::locate`; a missing
  view is created from the template) and `new-package` (HG `NewBazelPackageAction`: input → `<dir>/<name>/BUILD.bazel`).

Deviations from DESIGN.md (behaviour only):
- §3.3 `BuildIndex` sources: four globs (above) instead of two, to also know workspace/repo markers and `.bzl` files
  (repository-root search and `load()` path completion without probes); a truncated glob makes only its category
  unknown.
- §4.7.6 indexer: on the first `index()` call of a project whose BUILD index is not loaded yet, the indexer runs the
  ≤ 4 globs itself (listings, no file reads), so keys never depend on whether the warm-up ran first.
- `World::is_loaded_elsewhere` answers `true` (unknown): there is no budget-safe project-wide loads index, so
  public top-level `.bzl` names are never reported as unused (HG reports those loaded nowhere).
- `World::glob` / `package_files` use `Project::find_files("<pkg>/**")` (≤ 5 000 files, cached per project
  generation); the host skips ignored files, so a glob matching only git-ignored files may be reported empty.
- Rename of a public top-level `.bzl` symbol also edits loaders: `load(m, "old")` → `load(m, old = "new")`,
  `load(m, x = "old")` → `load(m, x = "new")` (§4.7.7 "load-symbol renames update load() strings").

### WP13a-1 verifier fixes (2026-12-06; plugin-internal only, no frozen item)
- `world::Budget` gains `bytes` (text bytes a call may read and parse: provider 2 MiB, rename 16 MiB, indexer 0);
  `world::MAX_READ_BYTES` 4 MiB → 1 MiB (a 4 MiB parse is ≈ 0.4 s in wasm, two of them exceed the 500 ms hard
  limit); `WorldCache` is also capped at `world::CACHE_BYTES` (16 MiB of text), `WorldCache::bytes()` added.
- `world::escape_glob`: package listings escape globset metacharacters of the package path.
- `World::glob` answers unknown for an empty result whose include pattern has a literal directory that exists but has
  no listed files (git-ignored output directories; avoids false `glob-empty` errors).
- `BuildIndex` keeps a plain `BUILD` next to a `BUILD.bazel` (removing the latter keeps the package) and a removed
  directory drops everything below it; `DocCache` keys documents by the normalised path.

## WP8c / WP9 — gd-sync `model`, gd-model-writers (2026-12-06): additive only, no frozen signature changed

No item listed in DESIGN.md §2.4.10 `model` or §2.4.11 was changed or removed. Additions (allowed by §0.4):
- gd-sync `model`: `ModelOptions { package_prefix, built }` + `build_with(inputs, packages, &ModelOptions)` (`build` =
  `build_with` with defaults). `package_prefix` maps the project view's `directories:`/`test_sources:` (project-relative)
  into the workspace; `built` selects the class jar (`binary_jars[0]`) after "Build and Sync", otherwise the interface jar
  (`interface_jars[0]`), each falling back to the other (§4.2.6, [U-12]). `ModelInputs` has no room for either without a
  breaking field addition. **WP11b should call `build_with`** with the sync's prefix and `SyncScope` build flag.
- gd-sync `model`: `parse_package(text, chained)` (HG `JvmPackageNameParser`; the engine may pass either the package
  name or the raw file text as the `packages` map value — text is parsed), `java_root_index` (HG
  `BazelConventionalRoots.javaRootIndex`, Maven roots extended by `kotlin`/`scala` per §4.2.6), `MAX_PACKAGE_READS`
  (= 2 000; `package_reads_needed` is capped and returns one representative file per ambiguous directory),
  `PYRIGHT_DEFAULT_EXCLUDE`, `KOTLIN_STDLIB_LIBRARY_NAME`.
- Clarifications (doc only, no type change): all model paths are workspace-relative (or absolute); `excluded_dirs` are
  workspace-relative; `SourceRoot.excluding` holds Eclipse patterns relative to the root with a trailing `/`
  (`"src/main/java/"`); `PyModel.exclude` = `PYRIGHT_DEFAULT_EXCLUDE` + excluded dirs.
- gd-model-writers: `jre_container_name(level)` (`"8"` → `JavaSE-1.8`, `"21"` → `JavaSE-21`), `recommended_settings(model,
  workspace_name, package_prefix)` (the §4.2.6 `apply-ide-settings` values), `project_rel` + `rebase_model(model,
  package_prefix)` (project root below the workspace root: call before the writers), `GITIGNORE_HEADER`,
  `GITIGNORE_ENTRIES`, `DEFAULT_OUTPUT_DIR`. `RecommendedSettings`/`settings_toml_patch` live in a private module and are
  re-exported at the same paths.
- Behaviour notes: `pyright_config` writes **strict** JSON without a marker (the host reads `pyrightconfig.json` with
  `serde_json` for `stubPath`, `OI/crates/ide-host/src/ops/python_stubs.rs`); ownership is by hash only.
  `settings_toml_patch` never writes `files.exclude` (so the "repeat its defaults" rule never triggers).
- [U-11] verified by reading: `languages.pluginFormatters` is `BTreeMap<String, String>` in
  `OI/crates/ide-core/src/settings.rs` (`LanguagesSettings`), not restricted for the project layer
  (`ide-workspace/src/settings.rs` `USER_ONLY`), and used by `ide-host/src/formatter.rs:804` → kept in the patch.

## WP8c / WP9 verifier fixes (2026-12-06): behaviour only, no signature changed
- `eclipse_classpath`: test source roots no longer get `output="<out>/test"` (the verify-project-model §b template).
  JDT rejects the whole classpath when a custom output is nested in the default output and not every source entry has a
  custom output ("Cannot nest output folder … inside output folder …"); test classes now share the default output.
- `model::build_with`: nested-root exclusion is computed by walking ancestors (was pairwise, 2.3 s natively for 20 000
  Maven-layout modules; now ≈ 20 ms). The Kotlin stdlib is also found under WORKSPACE (`@@io_bazel_rules_kotlin//…`).

## WP11b — gd-engine `sync/**` (2026-12-06): no public API change

No item of DESIGN.md §2.4.13 was changed or removed and no public item was added. Crate-internal seams and
behaviour that other packages rely on:
- **Engine wiring (engine.rs, the arms WP11a reserved for WP11b):** `Engine::make_job(r, &SessionRef)` maps
  `QuickSync`/`Sync`/`SyncPatterns` to `sync::SyncJob` (`sync::job_for`); `SyncPatterns` with no include or an
  unparsable pattern is refused by `submit`. Each `Project` holds a `sync::SessionRef` (`Rc<RefCell<SyncSession>>`:
  options-probe result keyed by `.bazelrc` + project-view flags, last complete quick-sync query, last aspect
  configuration + repo mapping for partial syncs, `in_build_window`). `Engine::sync_session(root)` (crate-internal)
  exposes it — **WP11c:** `in_build_window` is true while a full sync is between S3 and S9 (ignore BUILD changes,
  §4.2.5); set `ProjectState::info = None` when `MODULE.bazel`/`WORKSPACE*`/`.bazelversion` change, because syncs
  reuse the session's `bazel info` (a re-open `ifNeeded` check always runs a fresh one).
- **First open:** `open_project` now always queues `QuickSync` then `Sync` for a never-synced root; without
  `project.write` the full sync ends as `Outcome::QueryOnly` (one "grant project.write" notification) and commits a
  snapshot without summaries. Re-open with `ifNeeded` after a complete sync queues the internal if-needed job (`bazel
  info`; full sync only if `execution_root`/`release` differ from `meta`).
- **S10 seam for WP11c:** `sync::ModelWriter = fn(&mut JobCx, &ProjectModel) -> Vec<String>` passed to
  `SyncJob::new` (`job_for` passes `None` today); called after the commit when the outcome is not `QueryOnly`,
  `project.write` is granted and `writeEclipseFiles || writePyrightConfig`.
- **S9 run configurations:** `sync::commit::runconfigs_json` (`gd_runtest::configs::export` with Run-window flags,
  project-view flags, `extraBazelFlags`, `v1/p/<h>/recent` as JSON array or lines, BEP dir = data dir, release) writes
  `runconfigs-<h>.json` with every index (quick sync and commit). WP11c may move it into `runconfigs.rs`.
- **`gd_sync::model` stand-in:** while `model::{package_reads_needed, build}` are WP0 stubs (WP8c), engine tests grant
  the capability `"gd-test:fake-model"` (honoured only under `cfg(test)` / feature `fake`) to use a small stand-in.
- **Semantics fixed:** the sync's `meta.onboarding` flags are `first-sync-notified`, `formatter-hint` (once per project,
  not per install: there is no global storage key) and `unsupported-bazel-<version>`; Sync diagnostics are published
  once per sync job (`replace: true`: view problems, query pattern errors, S11 build failures as warnings);
  `BUILD`-file names for `index_from_graph` come from the query `location`s in the index. A full sync drops index
  entries that neither its complete query nor the aspect produced (deleted targets). D12: from 20 000 graph targets the
  query index is parked as JSON during S8b–S9 (editor lookups see an empty index for those ticks) and restored at
  the commit or on any ending; `Effect::FileNotes` is not produced by syncs (the engine does not know open editors).
- **Verifier amendments (WP11b review, 2026-12-06):** a full sync (`Sync`, or an `ifNeeded` check that turns into one)
  re-runs `bazel info` unless the session's last one is < 60 s old (HG `executeSyncPipeline` resolves it at every
  sync; the first open's quick → full pair still runs it once); quick and partial syncs keep reusing the session's
  info (`SyncSession::info_at_ms`). A sync build that exits successfully but whose BEP is unreadable or has no
  `finished` event fails and keeps the previous snapshot (it used to commit an empty snapshot as `Complete`). S11
  reads at most 8 MiB of action stderr in total (else the stream parser's diagnostics are used).

## WP11c — gd-engine `build.rs`, `changes.rs`, `runconfigs.rs`, `model_write.rs` (2026-12-06): additive only

No item of DESIGN.md §2.4.13 was changed or removed. Public additions (DESIGN.md §2.4.13 updated):
- `Engine::ide_settings_preview(&self, io, root) -> Result<Option<String>, String>` — the exact `+`/`-` line diff that
  `Request::ApplyIdeSettings` would make to `.openidea/settings.toml` (for the plugin's `host::confirm`, §4.2.6);
  `Ok(None)` = nothing to change; `Err` = the file is not patchable (invalid TOML / conflicting types). Spawn-free.
- `Engine::refresh_run_configs(&self, io, root, s) -> Tick` — rewrites `runconfigs-<h>.json` from the in-memory
  index when its content changes (settings `extraBazelFlags`/`testOutput`/`maxRunConfigurations`, MRU, view) and then
  emits `RunConfigsChanged`. **13b/13c:** call it after `settings-changed` and after writing `v1/p/<h>/recent`. The
  engine also refreshes by itself at an idle `tick` when those settings changed.

Semantics other packages rely on (no type change):
- **Ticks of idle roots.** `files_changed` and `tick` may return `next_tick_ms = Some(..)` for a root with no job:
  the automatic partial sync's 2 s debounce (`autoSync = partial`) and the 10 s "Bazel: build OK (…)" status. **13c**
  must arm `gd.tick.<h>` whenever `next_tick_ms` is `Some`, also from `files_changed` (§3.4's loop already does this
  for ticks).
- **`files_changed` (§4.2.5)** classifies with `gd_sync::scope::file_kind`; out-of-date marks that arrive while a
  sync is queued/running are applied when it ends. `MODULE.bazel`, `WORKSPACE*`, `.bazelversion`, `.bazeliskrc` and
  `*.bazelrc` changes also drop `ProjectState::info` once the root is idle (the next sync/build re-runs `bazel info`,
  as WP11b asked). `Effect::FileNotes` lists changed files that exist and that no index target covers — every such
  file, not only open editors: **the plugin filters to open editors**.
- **`Request::Build`** = `<bazel> build --tool_tag … --keep_going --curses=no --color=no --noprogress_in_terminal_title
  <build_flags> <extraBazelFlags> --build_event_json_file=<data>/bep-<h>-<slot>.json
  --build_event_json_file_upload_mode=wait_for_upload_complete --target_pattern_file=<data>/targets-<h>.txt`
  (one `bazel info` first when the session has none); an empty pattern list (or excludes only) is refused by
  `submit`. Output on channel "Bazel Build" (the engine cannot clear a channel: **13c** clears "Bazel Build" when it
  submits a `Build`). Every `DiagSet::Build` publication is a complete replacement (`replace: true`), live while the
  build runs and once more at its end (empty = cleared); cancel keeps the last live set.
- **`Request::Command { diagnostics: true }`** runs as a WP11c job (stream diagnostics → `DiagSet::Build`, summary
  notification "… tests passed / tests failed / no tests"); `diagnostics: false` keeps WP11a's plain command job.
- **Model requests** (`WriteModel`, `ApplyIdeSettings`, `AddGitignore`) are `JobKind::ModelWrite` jobs: no Bazel
  process, no trust/program grant needed, queued FIFO behind the root's running job; they need `project.write`
  (else a [Grant access] notification). `WriteModel` (command `write-model`, also the action "Regenerate" of the
  S10 notification about user-owned files) reads the model from the committed snapshot's header shard
  (`snap-<h>-0.json`), merges a user-owned `pyrightconfig.json` (`merge_pyright`) and replaces a user-modified
  `.project`/`.classpath` only when it still carries `GENERATED_MARK`; S10 itself never touches user-owned files.
- **S10 wiring:** `sync::job_for` / `sync::if_needed_job` now pass `model_write::SYNC_WRITER` (2-line edit in WP11b's
  `sync/mod.rs`); `sync::commit::runconfigs_json` delegates to `runconfigs::export_json` (one implementation, as
  WP11b suggested). `Engine::make_job`/`tick`/`files_changed` (engine.rs, the arms WP11a reserved) call into
  `build`, `model_write`, `changes`; WP11a's test asserting "WriteModel not implemented" now asserts that an empty
  build is refused.

## WP12b — gd-cli, e2e, stage-2 recording (2026-12-06): no library API touched

`gd-cli` is a binary; no frozen Rust item of any crate changed. CLI-level changes to DESIGN.md §2.4.14 (updated there):
- `gd-cli record` writes into `fixtures/recorded/bazel-<ver>/<ws>/stage2/` instead of overwriting the stage-1 files in
  `bazel-<ver>/<ws>/` (WP11/WP6/WP7/WP10 tests and goldens read those). Extra files: `session.json` (requests after the
  first open), `effects.jsonl` (e2e golden form). Transcripts keep the §6.7 schema; `argv_prefix` is the full argv
  with values holding placeholders, the root hash or the plugin version cut after `=` (stricter than stage 1's
  two-element prefix, so the replay detects any argv change).
- Common flags (`--state`, `--bazel-bin`, `--startup`, `--grant`, `--revoke`, `--setting`, `--timeout`,
  `--cancel-after`, `--untrusted`, `--verbose`, `--any-bazel`) and the `sync --out` file set (see §2.4.14).
- §6.5 deviation: `scripts/e2e.sh` writes `.e2e.bazelrc` into a scratch copy of the fixture, never into
  `fixtures/<ws>/` (a sync writes `.bazelbsp/` and model files, which would change the gd-engine scenario tests that
  load the fixture tree, e.g. "first quick sync before `.bazelbsp/` exists"). Goldens: `fixtures/<ws>/expected/`
  (generated files stored as `<rel>.golden`, so the fixture never gains BUILD files or a second `pyrightconfig.json`).
- Dev-dependency `gd-engine` with feature `fake` in `tools/gd-cli/Cargo.toml` (no Cargo.lock change).

## WP13b — plugin run/test/UI glue (2026-12-06): no frozen item changed; plugin-internal API for 13c

No frozen part of the plugin crate (`exports.rs`, the `Gleisdreieck`/`ProjectUi` structs, the routers) changed. The
13b-owned field types keep their names (`ui::targets::TreeState`, `run::tests::XmlMap`, `run::launch::Pending`,
`run::configs::Exported`); `Pending` now derives only `Default` (it holds `gd_bep` stream parsers). Additive, for 13c:
- **Status effects:** `ui::status::show_status(p, root, text, tooltip)` — sets the window item `bazel` with the §4.6
  menu (`bazel_menu`) and the view badge (`badge_for`: "!" for out of date/failed, cleared on synced). Call it from
  `effects::apply` for every `Status` effect shown in a call bound to that root's window.
- **Root tick:** `run::launch::poll_live(p, root) -> bool` — re-reads (≤ every 2 s) the BEP files of live `bz-*`
  runs of the root for test.xml locations (§3.6 `RunStarted`…`RunExited`); returns whether a run of the root is
  still live, i.e. whether `gd.tick.<h>` must stay armed. 13b also calls it from `run-output` events.
- **Project close:** `p.pending.forget_root(root)`, `p.exported.forget(root)`, `p.ui.forget(root)`.
- **Engine submissions from 13b** (Run Anything `query`, the §4.4.3 step-4 fallback job, MRU re-export) go through
  `run::launch::submit(p, ctx, root, req)` / `push_recent`, which use `crate::hostio::SdkHostIo::default()`, pass the
  tick's effects to `effects::apply` and arm `gd.tick.<h>` (`run::launch::arm_tick`). 13c: keep `SdkHostIo:
  Default` (process handles must therefore live outside the struct, e.g. a thread-local registry), or change these
  two call sites.
- 13b routes to 13c commands: `build-target <label>` (gutter/targets "Build"), `sync`, `sync-build`,
  `open-project-view` (view toolbar, Run Anything `sync`, status pick), and `adopt_invoking` from render/handle/
  detail/search.
- Helpers in `run/mod.rs`: `short_config_id`, `full_config_id`, `ctx_root`, `root_for_path`, `settings`, `program`,
  `program_for`, `index`, `workspace_root`, `ws_rel`, `abs_in_root`, `common`, `norm_label`, `label_arg`, `now_ms`.

Behaviour fixed by the implementation (no type change):
- Run Anything fallback (`RA_VIA_TIMER = false`): the notification action is the declared command `run-target` with
  argument `{"runAnything": <line without "bazel">, "root": …}` (no new command id was needed).
- Test tree: a config's parser is replaced at each plugin launch and at `run-started` of user-started runs; the
  parser is `finish`ed at the `Executed N out of M tests` line (Bazel prints `INFO: Build completed` *before* the
  summary lines), and a later chunk with `INFO: Invocation ID:` / `Starting local Bazel server` restarts it.
- `run-exited`: compiler diagnostics of the run's failed actions (BEP `action_diagnostics`, stderr files need an
  `fs.read` grant) replace `DiagSet::Build`; when failed actions exist but none was readable the set is left alone.
- `run.prepare` also sets `command` to the granted program (bazelisk when only it is granted) for saved configs, and
  `env` for saved `run` configs; debug of a target the index does not know is refused with "sync first".

## gd-model-writers runtime fixes (2026-12-06): additive, plus a changed recommendation for `EclipseOpts`
- New: `JDT_CORE_PREFS` (`".settings/org.eclipse.jdt.core.prefs"`) and `eclipse_jdt_core_prefs(java_level:
  Option<&str>) -> String`, a byte-stable file carrying `GENERATED_MARK`. It sets
  `builder.resourceCopyExclusionFilter=*`, so JDT copies no `BUILD`/`.kt`/… into `bazel-ide-out/` (otherwise that
  folder becomes a Bazel package). It also sets compliance/source/target/`release` from the level.
  **gd-engine must write it** next to `.project`/`.classpath`, under the same ownership rules, and pass
  `EclipseOpts { jre_container: None, .. }`. The plain `JRE_CONTAINER` is the default runtime, which the IDE sets to the
  project JDK.
- New: `BAZEL_SYMLINK_FILTER`. `eclipse_project` now uses `org.eclipse.core.resources.regexFilterMatcher` with
  `bazel-(?!ide-out$).*`. The `org.eclipse.ui.ide.multiFilter` matcher does not exist in headless jdtls.
- `eclipse_classpath` skips source roots at or below the output directory.

## Final fixes (2026-12-06): additive only, no frozen signature changed
- gd-starlark-sema: `World::disallow_empty_glob(&self) -> Option<bool>` (provided method, default `None`):
  `incompatible_disallow_empty_glob` of `bazel info starlark-semantics`. `glob-empty` passes it to
  `gd_label::glob::default_allow_empty`, so an explicit flag wins over the Bazel-version default. The plugin's
  `SdkWorld` answers it from `Facts::disallow_empty_glob` (filled from the engine's `ProjectState.info.semantics`).
- gd-engine: `persist::keys::{PREFIX, diags, notes}`: `v1/p/<h>/diags` and `v1/p/<h>/notes`, the plugin's stored
  build diagnostics and "not in Bazel sync" notes (so a re-instantiated plugin can clear what an earlier instance
  published). Written and read only by the plugin (`plugin/src/effects.rs`).

## WP24a-2 — `gd-hostio-std` (2026-12-07): new crate; gd-cli's `StdHostIo` moved, no gd-engine change

New native-only crate `crates/gd-hostio-std` (DESIGN-v3-daemon §5.9, §10.1). `tools/gd-cli/src/hostio.rs` is removed;
gd-cli imports the same items from `gd_hostio_std` and builds its host with `StdHostIo::with_limits(state,
StdLimits::host())` (behaviour unchanged; e2e outputs byte-identical). Public surface:
- Moved unchanged: `StdHostIo` (`new`, `grant`, `revoke`, `capabilities`, `set_trusted`, `set_program`, `set_startup`,
  `set_env`, `set_recording`, `runs`, `reads`, `project_writes`, `spawned`, `live_handles`, `dropped_bytes`,
  `data_path`, `shutdown`, `impl HostIo`, `Drop`), `EnvMode`, `RecordedRun`, `ExternalRead`, `OutputEvent`,
  `OUTPUT_FLAGS`, `POLL_BYTES`, `TAIL_BYTES`, `MAX_HANDLES`, `MAX_READ_BYTES`, `wall_ms`, `flag_value`,
  `write_atomic`, `glob_match`; `incomplete_tail` is now `pub` (was `pub(crate)`, used by `gd-cli record`).
- New: `StdLimits { poll_bytes, tail_bytes, lossless_buffer_bytes, lossless_min, lossless_max, max_handles,
  max_read_bytes, max_args, max_arg_bytes, find_cap, max_walk }` with `host()` (= the old shim's constants; `Default`)
  and `native()` (every host cap lifted; memory bounds kept: tail 16 MiB per stream, lossless reader pauses at 4 MiB
  unread = backpressure, nothing lost), `lossless_cap(requested)`; `HOST_*`/`NATIVE_*` constants.
  `StdHostIo::new(state)` = `with_limits(state, StdLimits::host())`.
- New for the daemon (WP24b `DaemonHostIo`): `StdHostIo::{with_limits, limits, set_wake(Option<Wake>), buffered_bytes,
  pid, interrupt_group, set_interrupt_grace, reaping}`, `type Wake = Arc<dyn Fn(ProcId) + Send + Sync>` (called from
  reader threads on output and EOF; must not block), `INTERRUPT_GRACE` (5 s, §5.3.4). `interrupt_group` = SIGINT to
  the process group; when the handle is then released while the child runs (the engine releases right after
  `HostIo::interrupt`), a background reaper lets it finish, drains its pipes, and sends SIGKILL to the group after the
  grace; `shutdown` ends every grace at once. `StdHostIo` does **not** override `HostIo::interrupt` (default `kill`,
  WP24a-1), so gd-cli keeps SIGKILL on cancel (U-6 e2e); `DaemonHostIo::interrupt` should call `interrupt_group`.
  `StdHostIo: Send`.
- Behaviour notes (unobservable through `HostIo`): host mode clamps a spawn's lossless cap to 1 MiB…128 MiB as the
  real host does (the engine asks 64/128 MiB, so nothing changes); after `release` the reader threads keep draining to
  EOF but discard the bytes (they used to buffer them).
- Verifier fixes (2026-12-07, unobservable through `HostIo`): stream buffers are ring buffers (`VecDeque`), so a full
  16 MiB native tail no longer moves 16 MiB per pipe read (unpolled tail stream 177 → ~4 400 MiB/s); a
  `lossless_buffer_bytes` below 4 is raised to 4 (a 1–3-byte bound could stall on an incomplete UTF-8 sequence);
  `find_project_files` keeps only the `limit` smallest matches while walking (memory bounded by `limit`, same result).

## WP24a-3 — `gd_bep::tail`, `gd_sync::scope::batch_labels`, `gd_runtest::configs::export_from` (2026-12-07): additive
No existing public item changed or removed; `configs::export` keeps its signature and result (now a wrapper).
- **gd-bep** new module `tail` (DESIGN-v3 §5.7): `BepTail::{new(skip_kinds, max_line), native(), feed(bytes, out),
  end_of_stream(out), offset(), invalid_lines(), is_finished(), buffer_capacity()}`, `TailItem::{Event, Skipped,
  TooLarge, Finished}`, `SKIP_KINDS`, `NATIVE_MAX_LINE` (64 MiB), `WASM_MAX_LINE` (1 MiB), `HEAD_BYTES` (256),
  `id_kind(head) -> Option<String>`. **Deviation from §5.7**: `TailItem::Event` carries the typed `gd_bep::BepEvent`
  (same decoder as `BepReader`, no `serde_json::Value` tree, D12) instead of `serde_json::Value`; info-file paths come
  from `Payload::NamedSet`/`TargetCompleted`. Additions: `end_of_stream` (a last line without `'\n'` after Bazel
  exited), `invalid_lines`, `is_finished`, `buffer_capacity` (memory held by the partial-line buffer). Lines of a
  skipped kind are never buffered beyond the 256-byte head (also `progress`: user builds that need progress text pass
  a skip list without it). `Finished` follows the event with `lastMessage: true`.
- **gd-sync** `scope::{batch_labels, LabelBatcher, label_repo_and_package}` (module file `scope/batch.rs`):
  `batch_labels<L: AsRef<str>>(labels: impl IntoIterator<Item = (L, u64 /* topological rank */)>, soft_size) ->
  Vec<Vec<L>>` (HG `calculateTargetBatches`; a constant rank = HG exactly). `LabelBatcher::new(iter)` +
  `next_batch(soft_size) -> Option<Vec<L>>` hands out one batch at a time with a per-call size (adaptive shard size,
  §5.4.3), `remaining()`. Rank semantics: lower = dependencies; a package's rank is the highest rank of its targets;
  packages of a repository go in (rank, label) order, the next batch comes from the repository whose next package has
  the lowest rank. Duplicate labels are kept once (lowest rank). Soft size is clamped to `1..=MAX_TARGET_SHARD_SIZE`
  (HG rejects 0; no panics here).
- **gd-runtest** `configs::export_from<I: IntoIterator>(targets: I, common, prefs, limit) -> Vec<ConfigSpec>` where
  `I::Item: Borrow<TargetSummary>` (owned summaries as in §10.2, or references): bounded top-k, equal to the first
  `3 + min(limit, prefs.max)` entries of the v2.1 export (≤ `MAX_ENTRIES` in total). New
  `configs::export_from_tiered(targets, common, prefs, limit, tier: &dyn Fn(&TargetSummary) -> u32)` for §5.10 "scope
  first": order = recent entries, then by tier, then tests before binaries, label, iteration order.

## WP24a-1 — gd-engine `Limits`, §7.1 guards, `TooLarge`, `HostIo::interrupt` (2026-12-07): additive only

No public item changed or removed; v2.1 behaviour is unchanged under `Limits::host()` (= `Engine::new()`/`default()`)
except where the §7.1 guards trip (all v2.1 goldens, FakeIo scenarios, plugin tests and gd-cli e2e unchanged).
- **`gd_engine::Limits`** (`crates/gd-engine/src/limits.rs`, `Copy`, pub fields, build variants with
  `Limits { x, ..Limits::host() }`): `slice_ms`, `max_live_handles`, `bep_max_bytes`, `max_lossless_bytes`,
  `query_max_bytes`, `data_max_bytes`, `max_stdout`, `infos_per_tick`, `package_reads_max`, `park_index_targets` (the
  former private constants `SLICE_MS`, `MAX_LIVE_HANDLES`, `BEP_MAX_BYTES`, `MAX_LOSSLESS_BYTES`, `QUERY_MAX_BYTES`,
  `DATA_MAX_BYTES`, `MAX_STDOUT`, `INFOS_PER_TICK`, `PACKAGE_READS_MAX`, `PARK_INDEX_TARGETS`, same host values) and the
  guards `max_index_targets` (40 000), `max_query_bytes` (96 MiB), `max_index_json_bytes` (12 MiB), `large_build_files`
  (= `FIND_CAP`, 10 000). `Limits::host()` (= `Default`), `Limits::native()` (no host caps, no guards, no index
  parking; slice stays 200 ms; BEP whole-file reads up to 1 GiB; 16 handles). Helpers `check_targets`,
  `check_query_bytes`, `check_index_json` (counting serialiser that stops right after the limit; ≈ 8 ms at 12 MiB in
  release), `is_large`. `FIND_CAP` stays where it was (hostio.rs).
- **`Engine::with_limits(Limits) -> Engine`**, `Engine::limits() -> &Limits`.
- **`HostIo::interrupt(&mut self, ProcId) -> Result<(), IoError>`**, default = `kill` (no implementor has to change).
  The engine calls it for a **user cancel** only (`Request::Cancel`); `close_project`, poll failures and guard stops
  still `kill`. Contract: the engine releases the handle right after `interrupt` without waiting for the exit, so an
  implementation whose interrupt does not end the process at once (the daemon's SIGINT, §5.3.4) must escalate to
  SIGKILL after its grace period and reap the child itself (WP24b `DaemonHostIo`).
- **Outcome `TooLarge`** (§7.1; deviation in form, not in behaviour): `gd_engine::TooLarge { guard: Guard, limit: u64,
  seen: u64 }` + `gd_engine::Guard { Targets, QueryBytes, IndexJson, Unknown }` (serde snake_case, `#[serde(other)]`
  catch-all) with `reason()`, `body()`, `Display`, consts `TooLarge::STATUS` ("Bazel: repository too large for in-IDE
  mode"), `TooLarge::ROW` (targets-view row text of §7.1), `TooLarge::TITLE` ("Large Bazel repository"). It is **not**
  a variant of `gd_sync::snapshot::Outcome` (that type is the *committed* outcome persisted in snapshots; a `TooLarge`
  sync commits nothing, and gd-sync is not this package's). A `TooLarge` sync ends `JobFinished { ok: false }`,
  `ProjectState::status = SyncStatus::Failed(reason)` (`SyncStatus` unchanged; `status_text()` still says "sync
  failed" — the engine's resting status shows `TooLarge::STATUS` while `ProjectState::too_large` is set), one
  `Notify { title: TooLarge::TITLE, body: reason + "install gleisdreieck-daemon … or narrow the project view",
  actions: [Open project view, Show log] }` once per session (WP25 may suppress/replace it with its daemon-aware §7.4
  variant), queued quick/full syncs of the root are dropped (`JobFinished { ok: false }` after the stopped job's).
- **`ProjectState`** new pub fields `too_large: Option<TooLarge>` and `large_build_files: Option<u32>`, plus
  `ProjectState::is_large()` (the §7.4 "large repo" condition). `ProjectState` is only built via `ProjectState::new`
  anywhere in the tree, so no literal breaks.
- **`persist::Meta`** new fields `too_large: Option<TooLarge>`, `large_build_files: Option<u32>`, both
  `skip_serializing_if = "Option::is_none"` (records without them are byte-identical to v2.1; older readers ignore
  them). Preload copies them into `ProjectState`.
- **Guards** (host limits): S4 counts query stdout bytes and parsed targets in `on_output`; over a guard it stops
  reading, drops the partial accumulator and asks the runner to kill the query (new crate-internal
  `JobCx::stop_run`); the previous index is kept in memory and on disk. Index JSON is checked before it replaces the
  in-memory index (quick merge: the query index alone), before `index-<h>*.json` is written (quick sync) and before the
  S9 commit writes index parts (full/partial sync; nothing is committed, the meta is unchanged except the marker; the
  in-memory index of that session is then the new one, as with the existing commit-write failures). A quick or full
  sync that passes clears the marker; a partial sync keeps it.
- **`Engine::note_build_files(io, root, count: u32) -> Tick`** (new): the plugin reports the size of its BUILD-file glob
  (`plugin/src/buildindex.rs`; a result of exactly `FIND_CAP` means "at least"). `count ≥ large_build_files` marks the
  root large (persisted in meta, status tooltip "Large repository (10,000+ BUILD files): no automatic full sync in
  in-IDE mode; …"); fewer clears it. **Not wired in the plugin yet** (plugin files are not WP24a-1's): WP25/WP19
  should call it after the BuildIndex globs ran.
- **Auto-sync policy**: `open_project` starts no automatic sync while `too_large` is set (also not the `ifNeeded`
  check), and for a large root only the guarded first-open quick sync (no automatic full sync). Manual syncs are always
  accepted.
- Test-only: `crates/gd-engine/tests/sync_memory.rs` runs its 50 000-target memory measurement with the guards lifted
  (`Limits { max_index_targets: usize::MAX, …, ..Limits::host() }`); new `perf_sync_memory_50k_guarded`.

## WP19 — v3 integrator: `iface-v3` stubs, root Cargo, check.sh (2026-12-07)

The `iface-v3` candidate (docs/DESIGN-v3-daemon.md §12, §4.11 "Freeze"): every stub below compiles natively and for
wasm32-wasip2 where applicable; `todo!()` bodies carry a module/crate-level allow line that the owning WP removes. The
git tag `iface-v3` is **not** created by WP19 (no git writes); the integrator tags the tree.

**New crates / skeletons** (root `Cargo.toml` members + `[workspace.dependencies]`: `gd-proto`, `gd-store`,
`gd-hostio-std`, `libc = "0.2"` (0.2.191, already in the registry cache), `memchr = "2"`; `[profile.daemon]` =
`inherits = "release"`, `opt-level = 3`, `panic = "unwind"`):
- `crates/gd-proto` (WP20): `frame` (constants, `FrameKind` + `from_u8`, `FLAG_EDITOR`, `Header`, `Frame`, `FrameError`,
  `encode`, `FrameDecoder` — bodies `todo!()`), envelopes (`PROTO` = 0.1, `ProtoVersion`, `WireRequest`, `WireResponse`,
  `RpcError`, `ErrorCode`), `CallClass` + `ClassBudget` (`budget()` **implemented**: the §4.5 table), `ProtoError`,
  `encode_request`/`decode_reply` (`todo!()`), `methods` (`Method`, `MethodInfo`, `ALL` = the 50 methods of §4.9 with
  class, `MAX_REPLY` and the bootstrap flag; `for_each_method!` callback macro, kept equal to `ALL` by a test), `types`
  and `events` (every wire type of §4.3/§4.4/§4.9/§4.10), `paths` (`hash12`, `socket_candidates`, `max_home_len` —
  `todo!()`; constants `RUN_DIR_REL`, `IPC_GRANT`, `IPC_GRANT_XDG`, `MAX_SOCKET_PATH = 96`), `convert` (empty), feature
  `testkit`. `serde_json` with feature `raw_value`.
- `crates/gd-store` (WP21): the §5.6.7 API verbatim with `todo!()` bodies (`FORMAT = 2`, `StoreConfig`,
  `CompactionPolicy` + `Default`, `StoreError`, `TargetId`, `PkgId`, `PackageRecord`, `PkgState`, `TargetRecord`
  (`from_query`), `T0Data`, `ManifestMeta`, `BaseMeta`, `BuildResume`, `Store`, `BaseBuilder`, `PackageDelta`,
  `DeltaEntry`, `IndexCounts`, `Direction`, `ScopeBits`, `Snapshot` + `impl LoadGraph for Snapshot`, feature
  `failpoints` with `testing::FailPoint`). `CancelToken` is **implemented** (`new`, `with_deadline`, `cancel`, `check`
  → `Cancelled`/`Deadline`). `CompleteMode` is a re-export of `gd_index::CompleteMode` (one enum for both seams).
- `crates/gd-daemon` (WP22/22b/23/24b): `[lib]` + `[[bin]] gleisdreieckd`; `lib.rs` (integrator) declares the §5.1
  modules (`config`, `engine_thread`, `hostio`, `index`, `lanes`, `lifecycle`, `query::handlers`, `runs`, `security`,
  `server`, `sync`, `sys::unix`) as empty files naming their owner; `#![deny(unsafe_code)]` with `#[allow(unsafe_code)]`
  on `sys` only; final `[dependencies]` incl. `gd-hostio-std` and `libc` (cfg(unix)).
- `tools/gd-launcher` (bin `gleisdreieck-daemon`, std + libc), `tools/fake-bazel` (bin `bazel`), `tools/daemon-e2e`:
  skeleton `main.rs` that prints a clean error (the launcher prints the frozen `ensure` JSON line with
  `engine_missing`, exit 3) and final `[dependencies]`.

**gd-index `query` (§4.10, §6.3; WP19 writes all of it, E-3)**: the listed types (`TargetFlags`, `TargetBrief`,
`Resolution`, `DirState`, `Owners`, `Completion(s)`, `CompletionKind`, `CompleteMode`, `KindFilter`, `SearchFilter`,
`SearchHit`, `NodeKey`, `TreeNode`, `TreeKind`, `TreeFilter`, `PageReq`, `Page`, `EdgeRow`, `EdgeKind`, `EdgeMask`,
`Lookup`), trait `IndexQuery`, re-exported at the crate root. `impl IndexQuery for TargetIndex` **and for
`&TargetIndex`** (the plugin borrows `ProjectState.index`) is implemented and tested (13 tests); semantics: always
`Ready`, generation 0, decimal offset cursors (`PageReq.limit = 0` → 500), `dir_state` answers `Unknown` instead of
`Missing` (the index cannot see the file system), `resolve` answers `Missing` only for a plain name in an indexed
package that is no target, no source and not prefixed by a target name (file-like names stay `Unknown`), `complete(Bzl)`
→ empty and `complete: false`, `deps_of` rows have `EdgeKind::Other` (the v2.1 index stores no edge kinds),
`tree_children` reproduces the v2.1 view keys and order (`""` = top level; targets before sub-nodes), `scope_only` is
ignored. Additions beyond the listing: `TargetFlags::{with, of_summary}`, `TargetBrief::{of_summary, name}`,
`KindFilter::keeps`, `PageReq::{DEFAULT_LIMIT, first, effective_limit}`, `EdgeKind::{ALL, bit, of_attr}`,
`EdgeMask::{ALL, contains}` (+ `Default` = all), `Lookup::{ready, map}`, `Page: Default`. `query::rank` stays WP21's.

**gd-sync `affected` (§5.5.2)**: `Change`, `ChangeKind`, `LoadGraph`, `Affected`, `FullReason`, `Context` as listed;
new `Truncated { at_least }` (the design used the name without fields) and a public in-memory `MemLoadGraph` (tests,
fixtures; tested). `affected_packages` is `todo!()` (WP23). gd-sync gains the dependency `gd-bazelrc`.

**gd-bazelrc `options` (new; type by WP19, bodies WP23)**: `Options { entries: Vec<RcOption> }`, `RcOption { command,
config, value }`, `Options::{from_files, loading_relevant_diff, deleted_packages}` (`todo!()`), re-exported as
`gd_bazelrc::Options` (the name §5.5.2 uses).

**Deviations from the design text (shape only):**
1. `gen` is a reserved keyword in edition 2024. Every field the design calls `gen` is `generation` in Rust with
   `#[serde(rename = "gen")]` on the wire: `gd_index::Page`, `gd_proto::{HelloReply, RootState, IndexStats, Page,
   BuildFileFacts}`, `Event::{IndexChanged, RunConfigsChanged}`, `gd_store::BuildResume`.
2. Data-carrying wire enums are internally tagged `"t"` with **struct** variants and a unit `Unknown` catch-all
   (§4.11): serde cannot internally tag newtype-of-primitive variants. Hence `Phase::Degraded { reason }`,
   `ChangeScope::{All, Packages { packages }, Unknown}`, `KindFilterWire::Kind { kind }`, `ReindexScope::{Packages {
   packages }, ExternalRepo { repo }}`, `ScopeFrom::{OpenFiles { files }, Dirs { dirs }}`, `SyncStatusWire::Failed {
   msg }`, `RevealTarget::{Label, File, Package}` (the design left `RevealTarget` open). String enums are snake_case.
3. Wire copies carry flags as plain `u16`, node keys as `String`, edge masks as `u8`; mirrored types are named `…Wire`
   (`TargetBriefWire`, `ResolutionWire`, `DirStateWire`, `OwnersWire`, `CompletionsWire`, `SearchHitWire`,
   `TreeNodeWire`, `EdgeRowWire`, `TargetSummaryWire`, `ConfigSpecWire`, `TestSuiteWire`/`SuitesWire`, `BuildDiagWire`,
   `SeverityWire`); `Page<T>`/`PageReq` keep their names in gd-proto. `Outcome` (wire) = sync outcomes + `TooLarge`,
   `Cancelled`, `Failed { msg }`. `JobKind` (wire) adds the daemon kinds `Index`, `Analysis`, `Query`.
4. Method types whose name would clash with their params/reply type get an `M` suffix: `HelloM`, `RootOpenM`,
   `EventsPollM`, `IndexStatsM`, `ModelWriteM`; the others are the CamelCase of the method name (`TargetSearch`,
   `FileOwners`, …). Params structs are named `<Method>Params`; `NoParams` = `{}`; `ping` replies `Pong { now_ms }`;
   `()` replies are JSON `null`. `analysis.enable`'s "`files | labels`" is two lists; `build.start`'s
   "`patterns | stage_id`" is `patterns` + `stage_id: Option<u64>`.
5. gd-store also depends on gd-bazel-cli, gd-sync, serde and serde_json (§10.1 listed gd-core/gd-label/gd-index/memchr,
   but the §5.6.7 API itself names `gd_bazel_cli::query_out::QueryTarget`, `gd_sync::reduce::InfoSummary` and
   `gd_sync::affected::LoadGraph`; MANIFEST is JSON). `scope_iter` takes `gd_label::patterns::TargetPattern`.
6. "`gd_store` bodies `todo!()` behind a feature": the bodies are plain `todo!()` under the crate allow line, without
   a cargo feature (a feature gate would hide the API from gd-daemon and the WP25/WP23 code written against it).

**Plugin (router edits, §6.2, §10.2)**: `state.rs` gains `Mode` (`Default` = `Probing`), `FallbackReason`,
`UpdateSide`, `ProjectUi::{mode, daemon: Option<daemon::RootLink>}`, `Gleisdreieck::daemons: BTreeMap<String,
daemon::Client>`. New module `plugin/src/daemon/mod.rs` (WP25 owns it from now on) with the hook API the routers call:
`is_daemon`, `on_activate`, `on_adopt`, `on_tick -> Option<u32>`, `submit`, `on_files_changed`, `on_project_closed`,
`on_settings_changed`; all no-ops (`submit` errors), so behaviour is v2.1 until WP25 lands (no root reaches
`Mode::Daemon`). `events.rs` calls them from `activate`, `adopt`, `on_tick_timer` (daemon client first; a `Daemon`
root skips the engine tick; next tick = min of both), `submit`, `on_files_changed`, `on_project_closed` and
`on_settings_changed` (a `Daemon` root skips the local run-config refresh). `effects.rs` and `exports.rs` need no change
for the stubs (WP25/WP26 convert daemon events back to `gd_engine::Effect` and reuse `effects::apply`). The plugin
depends on `gd-proto` (dev: `gd-proto/testkit`).

**`scripts/check.sh`**: native-only list = gd-cli, xtask, gd-hostio-std, gd-store, gd-daemon, gd-launcher, fake-bazel,
daemon-e2e (excluded from the wasm clippy run in both modes); new always-on "v3 policy greps": no
`TcpStream|TcpListener|UdpSocket|std::net::|ToSocketAddrs|WebSocket|host::net_` in the daemon crates, tools and
`plugin/src` (D14), and `unsafe` only in `crates/gd-daemon/src/sys/` and `tools/gd-launcher/src/sys.rs` (allocators
under `tests/` are exempt).

**Verifier fixes (2026-12-07, `impl IndexQuery for TargetIndex` only, no signature change)**: `resolve` treats a
label without target part as Bazel does (`//a/b` = `//a/b:b`): `Target` when that target is indexed, else `Package`
as before; `search` normalises `@@//x`/`@//x` queries like `TargetIndex::search`, so `score`/`matched` agree with the
v2.1 rank that orders the hits (order unchanged).

## WP27 — scale generator and benchmarks (2026-12-07): new tools, two additive dispatcher hooks

No `iface-v3` type changed. New interfaces other packages consume:

1. **Dispatcher hooks (additive edits outside the package's files, needed to make the tools reachable)**:
   `tools/xtask/src/main.rs` registers `gen-scale` (`mod gen_scale;` + one `SUBCOMMANDS` row; WP0/integrator file);
   `tools/daemon-e2e/src/main.rs` gets `mod bench;` and dispatches `daemon-e2e bench …` to `bench::cli` before the
   WP31 skeleton message (WP31 keeps owning `main.rs`; please keep the two lines when filling it in). There is no
   `cargo xtask` alias in the repository: the command is `cargo run -p xtask -- gen-scale …`.
2. **`gen-scale` output layout** (for WP27b fake-bazel, WP21/WP23 benches; see the module doc of
   `tools/xtask/src/gen_scale.rs`): `<out>/workspace/` (the Bazel workspace), `<out>/query/main.ndjson` (exactly what
   `bazel query 'kind(rule, //...)'` prints with the §5.4.2 T1 flags and `INDEX_ATTRS`, globally sorted by label like
   Bazel; byte-identical to Bazel 7.5.0/8.2.0/9.3.3 except the `$rule_implementation_hash` value),
   `query/packages.tsv` (`path \t byte offset \t byte length \t records` slices of `main.ndjson`, for per-package
   streaming), `query/packages.txt` (= `bazel query //... --output=package`: packages with targets only, so the empty
   `tools/bzl/l<k>` packages and broken packages are absent), `query/broken.txt`, `query/ext/ext_<r>.ndjson` (records
   of `@@ext_<r>+//…`, locations relative to the repo), `bep/sync.json` (aspect-build BEP with `$EXEC_ROOT`
   placeholders, namedSet ids = global target ordinals, `fileSets` → deps' sets), `infos/bazel-out/darwin_arm64-
   fastbuild/bin/<pkg>/<hash>.<name>.intellij-info.txt` (file names use the patched aspect's `_target_hash`; content
   equals the real aspect's output for bin/test targets), `manifest.json` (deterministic counts). `--bazel-version 7.x`
   switches canonical external names to `~`. Broken packages fail with `name 'UNDEFINED_SOURCES' is not defined`
   (query exit 3). The huge package is `bulk(n = N, prefix = "gen", chain = 100)` → targets `gen_<k>`.
3. **`daemon-e2e bench`** (`tools/daemon-e2e/src/bench.rs`): subcommands `budgets | report | measure | rss | tax | rpc
   | closure`; results file = TSV `id \t scale \t value \t unit \t note`, ids = `bench::BUDGETS[*].id` (every §1.4 row,
   plus `gen_seconds`/`gen_peak_rss`), `<id>:bound` for lower bounds (Bazel-only T1 time, RSS during the first T1), any
   other id is reported as "other measurements". Packages that measure §1.4 numbers themselves (WP21/22/22b/23/24b/25/26
   perf tests) can append rows in this format and pass the file to `scripts/perf-daemon.sh --results <file>`. The RPC
   suite speaks the frozen §4.1 framing directly and builds every params object from the `gd_proto` wire types;
   `bench::RpcClient` is the seam for a typed client once WP20 has one.

## WP20 — protocol crate `gd-proto` (2026-12-07): bodies, additive API, two semantic clarifications

No method, class, `MAX_REPLY`, wire field or wire name changed; every `iface-v3` signature is kept. Goldens of proto 0.1
are in `fixtures/proto/0.1/` (regenerate with `GD_PROTO_BLESS=1 cargo test -p gd-proto goldens`, then review the diff).

**Semantics (decided by WP20, normative for WP22/WP25):**
1. `MAX_REPLY` and the request's `x` bound the serialised **reply `r`**, not the whole response payload. The envelope
   (`{"g","ag","e","r":…}`) adds at most `REPLY_ENVELOPE_MAX` = 96 bytes (otherwise the 64-byte `()` replies could not
   carry 20-digit generations). `encode_reply` enforces `reply_limit(MAX_REPLY, x)` (`x = 0` or `x > MAX_REPLY` →
   `MAX_REPLY`) and fails with `ProtoError::TooLarge { len, limit }` leaving `out` unchanged. (Verifier fix: serialisation is bounded and stops at the limit, so `len` = `limit + 1`; a limit above
   `MAX_PAYLOAD` stops there with `ProtoError::Frame(TooLarge)`.)
2. Every field of a struct variant of a tagged wire enum (`Event`, `Phase`, `SyncMode`, …) is `#[serde(default)]`
   (§4.11 applied to variants; the JSON shape is unchanged, decoding is more lenient). The serde lint test enforces it.
3. `FrameDecoder::need()` = bytes still missing of the **first incomplete** frame (complete frames waiting for
   `next_frame` are skipped), `HEADER_LEN − n` without a full header, `HEADER_LEN` at a frame boundary or on a malformed
   header — never 0. `take_id(id)` matches `Response` frames only (ack/event ids live in other number spaces); it stashes
   at most `STASH_MAX` = 1.25 MiB and then answers `Ok(None)` leaving the rest buffered (no error, no loss); the stash
   keeps only the newest `Ack`. `FrameDecoder::default()` = `new(MAX_FRAME)` (was a derived default with limit 0).
4. `decode_reply`: an absent or `null` `r` decodes as JSON `null` (so `()` and `Option<_>` replies work; serde reads
   `"r":null` as `None`); other reply types → `ProtoError::Empty`.

**Additions** (all in gd-proto): `frame::{MAX_PAYLOAD, FLAG_COMPRESSED, STASH_MAX, encode_ack, Header::{to_bytes,
parse}, Frame::wire_len, FrameDecoder::{stashed, last_ack, clear}}`, `Display`/`Error` for `FrameError`/`ProtoError`;
`ProtoError::TooLarge`; `RpcError::{new, retry}`; `ReplyMeta {g, ag, e}` + `ReplyMeta::of`; `REPLY_ENVELOPE_MAX`,
`reply_limit`, `server_deadline_ms`, `reply_flags`; client side `encode_request` (body), `encode_request_named`,
`decode_response`, `decode_reply` (body), `decode_reply_payload`; server side `decode_request`, `decode_params`,
`encode_reply`, `encode_reply_raw`, `encode_error`, `encode_event`. `events::{EventFrame::to_raw, Event::tag,
DecodedEvents, decode_events}` (item-by-item decoding, unknown/malformed items counted and skipped, `max_seq` covers
skipped items); `EventsPage: Clone`. `paths::{hash16, socket_name, lock_name, temp_bind_name, run_dir, xdg_run_dir,
in_run_dir, socket_path_fits, max_run_dir_len, StateDirEnv, state_dir, registry_path, config_path}` + constants
(`RUN_DIR_TILDE`, `XDG_RUN_DIR_VAR`, `SOCKET_SUFFIX`, `LOCK_SUFFIX`, `TEMP_BIND_SUFFIX`, `LONGEST_SOCKET_NAME`, …);
`max_home_len()` = 54, `max_run_dir_len()` = 78. New module `ensure` (the frozen bootstrap line as types:
`EnsureLine` with optional `host`/`state_dir`/`limit` extras, `EnsureCode` + `leads_to_fallback()`, `argv()`,
`LAUNCHER`, `DEADLINE_MS`, `LINE_MAX`, exit codes) — the launcher keeps printing its literal line. New module `compat`
(`params_roundtrip`/`reply_roundtrip` by method name, `check_request`, `check_reply`, `check_event`,
`check_events_page`, `with_unknown_fields`) for daemon/plugin golden replays. `convert`: `From` both ways for every
wire copy of gd-index / gd-runtest / gd-bep / gd-core types incl. `Page<T>`↔`gd_index::Page<U>`; helpers `lang_name`,
`lang_of`, `source_name`, `source_of`, `edge_mask_wire`/`edge_mask_of` (`0` = all), `suites_wire`/`suites_of`;
wire `Unknown` → the weakest internal claim (`Resolution::Unknown`, `DirState::Unknown`, `EdgeKind::Other`,
`TreeKind::Other`, `KindFilter::Any`, `CompleteMode::Labels`, `CompletionKind::Target`, `Severity::Info`).

**`testkit` (feature, for WP22/WP25 tests)**: `ScriptedPeer` (host `ipc` connection semantics: `read(max, timeout)` →
≤ `max_read_chunk` (8 KiB) bytes, empty on timeout and on EOF (EOF without waiting), `write` > 1 MiB → `Invalid`,
broken pipe after close, `close` → later `NotFound`; scripted daemon: acks per frame and every 2 KiB, `hello` first,
built-ins for `hello`/`ping`/`events.poll` (outbox via `queue_event`)/`daemon.shutdown`/`root.open|update`, the reply
type's default for other catalogue methods, `unknown_method` otherwise; `on`, `on_typed::<M>`, `fallback`, `silence`;
`Script::{Default, Reply, Error, Silence, Close, Raw, Delayed, Split}` + `.after(ms)`/`.split(at, ms)`; faults:
`set_reading(false)` (credit stall; writes beyond `rx_capacity` = 8 KiB count as `blocked_writes` and fail "IPC write
timed out" — where the real host would trap), `set_auto_ack`, `close_now`/`close_after`, `cancel_next_write(n)`
(partial frame on the wire), `cancel_next_read`, `inject*`; `Clock::Virtual` (default, waits advance a counter) or
`Clock::Real`; `PeerStats` incl. `waited_ms`, `max_wait_ms`, `timeouts`, `eof_reads`, `max_unacked` (bytes written
beyond the newest ack the client has read)). `ScriptedNet` (`listen`/`unlisten`/`alias`/`connect`, ≤ 8 open
connections, ENOENT/ECONNREFUSED texts). `IpcError` mirrors the host `error` variant. `samples` (one value of every
params/reply/event type) and `goldens` (`root`, `versions`, `load`, `load_extra`, `current`, `bless`).

## WP29 — binary decoders `gd_bazel_cli::query_proto`, `gd_bep::proto` (2026-12-07): additive only

No existing item changed. Two module declarations were added to files WP29 does not own (one line each, nothing
else touched): `pub mod query_proto;` in `crates/gd-bazel-cli/src/lib.rs` and `pub mod proto;` in
`crates/gd-bep/src/lib.rs`. No dependency added (Cargo.toml/Cargo.lock untouched); wasm-safe, no I/O.

**`gd_bazel_cli::query_proto`** (`bazel query --output=streamed_proto`, varint-delimited `build.proto` `Target`s):
- `decode_target(&[u8]) -> Result<QueryTarget, CliError>` — record-identical to
  `query_out::parse_streamed_jsonproto_line` on the JSON form of the same record (same error cases: no `type`, no body
  for the type, no/empty name; `$`-attributes dropped; later duplicate attributes win; `Attribute.Discriminator`
  numbers mapped to the same `AttrValue`s, `int32` sign-extended).
- `decode_target_view(&[u8]) -> Result<TargetView<'_>, CliError>` — borrowed, allocation-free: `TargetView {kind,
  label, rule_class, location}` + `attrs() -> Attrs` (iterator of `Result<AttrView, CliError>`: `name`, `ty`,
  `int_value`, `string_value`, `boolean_value`, `type_name()`, `strings() -> StringList`, `value() -> AttrValue`),
  `to_target()`, `record_len()`. Intended for the T1 indexer (WP23) at millions of records.
- `StreamedProtoReader` (`new(max_record)`, `native()` = 64 MiB, `feed(&[u8], &mut Vec<ProtoItem>)`,
  `feed_views(&[u8], &mut dyn FnMut(ProtoRecord<'_>))`, `finish`/`finish_views`, counters `offset`, `targets`,
  `invalid`, `too_large`, `ignored_bytes`, `is_broken`): frames stdout chunks split anywhere; records > `max_record`
  are skipped unbuffered as `TooLarge { label, bytes }` (label from the first `LABEL_HEAD_BYTES` = 4 KiB, for
  `PKG_FAILED(too_large)`, §5.4.2 S-11); undecodable records → `Invalid { error, bytes }`, stream continues; a length
  prefix that is not a varint loses the framing (`is_broken`, rest ignored and counted).
- `ProtoItem` / `ProtoRecord` (`Target`, `Invalid`, `TooLarge`), `parse_streamed_proto(&[u8]) -> Vec<ProtoItem>`,
  `peek_label`, `attr_type_name`, `NATIVE_MAX_RECORD`, `LABEL_HEAD_BYTES`.
- `encode_target(&QueryTarget, &mut Vec<u8>)` — writes one framed record that decodes back to the same `QueryTarget`
  (for test doubles, e.g. fake-bazel `--output=streamed_proto`).
- Not added (owner decides): a `QueryOutput::StreamedProto` variant (lib.rs, WP6/WP23) and the switch of the T1
  builder `index_query` to `--output=streamed_proto` (WP23).

**`gd_bep::proto`** (`--build_event_binary_file`, varint-delimited `BuildEvent`s):
- `decode_event(&[u8]) -> Option<BepEvent>` — the same `BepEvent` the JSON decoder yields for the JSON form of the
  event (proto3 defaults treated as absent like JSON omits them; enums by number mapped as the JSON decoder maps
  numeric enums; `Duration` converted through its JSON decimal text so milliseconds round identically; `bytes` lossily
  decoded like the JSON path after base64). Unknown `BuildEventId` variants → `Payload::Other("id<N>")`.
- `BepProtoTail` — the binary twin of `tail::BepTail`: same `new(skip_kinds, max_line)` / `native()`, `feed`,
  `end_of_stream`, `offset`, `is_finished`, `buffer_capacity`, and the same `TailItem`s; skipped kinds are recognised
  from the id at the head and never buffered; `lastMessage` is still seen on skipped/too-large events (top-level
  fields are walked while streaming). Counters `invalid_events`, `ignored_bytes`. `TailItem::{Skipped, TooLarge}.bytes`
  is the message length (the JSON tail reports the line length).
- `decode_all(&[u8]) -> Vec<BepEvent>` (whole file, nothing skipped), `id_kind(head) -> Option<String>`,
  `id_kind_name(field) -> Option<&'static str>`.
- Behaviour note for consumers: Bazel writes the JSON and the binary file of one invocation through separate
  transports — same events, **different interleaving** (BEP only orders a child after its parent). Nothing may rely
  on the relative order of sibling events in either file.

## WP22 — daemon core and launcher (2026-12-07): new crate APIs, no gd-proto or Cargo change

No frozen (`iface-v3`) item changed; `crates/gd-proto/**`, `Cargo.toml`/`Cargo.lock` and `lib.rs` of gd-daemon are
untouched. Everything below is new public API of `gd-daemon` (WP22 modules) for WP22b/WP23/WP24b/WP31, plus the
launcher ↔ engine contract.

**Launcher ↔ engine (frozen with `launcher-v1`)**: the launcher `exec`s the engine with the same argv and sets
`GLEISDREIECK_LAUNCHER=<launcher path as invoked>`; the engine re-execs through it on upgrades (§3.6). Debug launchers
only: `$GLEISDREIECK_ENGINE` (absolute, tried last). The `engine_missing` line is the only protocol text it prints.

**Engine CLI** (`gleisdreieckd`): `ensure` (frozen argv of `gd_proto::ensure::argv`, plus `--force`; unknown flags are
ignored, `--flag=value` accepted), `serve --workspace <dir> [--alias <root>]… [--idle-exit <min>] [--trust]
[--foreground]` (internal: `--from-ensure --lock-fd 3 --from-upgrade`), `stop --project <root> [--force]`, `status
--project <root>`, `index --project <root>` (= `sync.start{Reindex{All}}`), `print-meta`. One JSON line each; exit 0 /
2 usage / 3 error. `serve` failures print an `EnsureLine` (`already_running{pid,state_dir}`, `other_host{host}`,
`unsafe_dir`, `lock_failed`, …).
Environment knobs (test/advanced, honoured in all builds): `GLEISDREIECK_HOST_ID` (injected host id),
`GLEISDREIECK_IDLE_EXIT_MS` (idle period in ms; `0` = never), `GLEISDREIECK_ENGINE_CHECK_MS` (engine-change check
period, default 60 000), `GLEISDREIECK_STATE_DIR` (§3.2). Children never inherit `GLEISDREIECK_ENGINE`/
`GLEISDREIECK_LAUNCHER` (`config::STRIPPED_ENV`).

**`daemon.toml`** (`config::DaemonToml`, subset parser, unknown keys logged): top level `bazel` (absolute),
`qob_heap_mib`, `disk_budget_gb` (default 10), `block_cache_mib`, `trust_all_from_cli`, `idle_exit_min`; `[env]`
(string values, applied to the daemon's environment); `[settings]` workspace-level overrides `extra_flags`,
`index_external_repos`, `query_server`, `large_repo_targets` (win over every session, §3.8).

**Server seams** (`gd_daemon::server`):
- `HandlerTable::register::<M: Method, F>(Fn(&RequestCx, M::Params) -> Result<M::Reply, RpcError>)`: runs on the query
  pool inside `catch_unwind` (panic → `internal` with a log id); params that do not decode → `bad_params`; a reply over
  `min(MAX_REPLY, x)` → `too_large`. `RequestCx { id, method, session, reply_limit, token: Arc<gd_store::CancelToken>,
  deadline }` + `computed_on(g, ag)`, `cursors()`, `root(root) -> Option<RootConsent>`, `state()`.
  `table::store_error(StoreError) -> RpcError`. Built in (not in the table): `hello`, `ping`, `root.open|update|close|
  alias`, `cancel`, `daemon.shutdown`, `events.poll`. Default handlers registered unless a package registers its own:
  `status` (base + `Extension::fill_status`), `index.stats` (= `status.index`), `daemon.log`.
- **Semantics**: a catalogue method nobody registered → `unknown_method` ("not available in this daemon build");
  read methods registered by the `query::handlers` skeleton answer `not_ready{phase}` (retry 500 ms) until a snapshot is
  installed, then `unknown_method` until WP21/WP23 fill `query::handlers::body`.
- `Extension` (all default no-ops, called on the dispatcher thread, must be quick): `busy()` (idle exit and upgrade wait
  for `false`), `on_root_open(session, &RootOpen, previous, &mut RootState)`, `on_root_closed(session, root, last)`,
  `on_session_detached(session)`, `fill_status(root, &mut WorkspaceStatus)`, `shutdown()`.
- `Hub` (clone, any thread): `emit(Route::{All, Root(r), Session(s)}, root, Event)`, `workspace(ev)`, `root(r, ev)`,
  `session(s, root, ev)`; outbox coalescing/budgets per §4.4.
- `DaemonState`: `info()`, `status()/set_status(StatusLine)`, `generation()/set_generation`,
  `aspect_generation()/set_aspect_generation`, `upgrade_pending()`, `workspace_settings()`, `base_status()`.
- `RootRegistry` (consent mirror, §8.5): `consent(session, root)`, `of_root(root)`, `roots()`,
  `background_allowed(trust_all)`; `RootConsent::{may_run_bazel, may_write_project}`.
- `cursors::CursorTable::{pin, take, drop_session, sweep}` (TTL 60 s, ≤ 8 distinct snapshots, LRU);
  `query::handlers::{QueryContext::{new, install, snapshot, not_ready}, resume, finish_page, READ_METHODS, register}`.
- `Server::{start, hub, roots, state, control, busy, stats, flush, stop, shutdown_extensions, conn_bytes, panics}`,
  `Limits` (all §4.6/§8.7 bounds), `PeerCheck` (stub-able peer uid), `client::Client` (blocking client for CLI/tests).
- Wiring: `lifecycle::serve::{ServeHooks::{wire, started}, WireCx, Wired, Running}`; `main.rs::Wiring` is where
  WP22b/WP23/WP24b add their handlers and extensions (one line each, through the integrator).

**Lifecycle helpers for other packages**: `lifecycle::journal::{Journal::{open, spawned, done}, JournalEntry, recover,
unfinished}` (WP22b's runner writes the records; recovery runs at every `serve` start), `lifecycle::registry::{Registry,
Entry, git_common_dir}` (worktree seeding, WP23), `lifecycle::log::line` (returns the line id), `lifecycle::write_atomic`.

**Security helpers** (`security::{argv, validate, dirs}`): `argv::{check_user_flags, check_command, check_lane(LaneKind,
…), check_query_expression, pattern_args → PatternArgs::{Inline, File}, is_startup_option, git_argv(GitCmd, …),
GIT_ENV, is_commit}` and constants `COMMANDS`, `QOB_COMMANDS`, `QOB_ONLY_OPTIONS`; `validate::{ws_rel, label, pattern,
patterns, root_in_workspace, abs_under, direct_child}`; `dirs::{check_private, ensure_private, ensure_private_chain,
state_private_root}`.

**sys** (the only `unsafe`): `spawn_detached(&mut Command, &File)` (setsid → `_exit(70)` on failure; lock on fd 3;
every other inherited fd ≥ 4 made close-on-exec; the lock is placed on fd 3 in the parent when free, so std's exec-error
pipe never is fd 3), `exec_keeping_lock`, `file_from_inherited_fd`, `peer_uid`, `set_sndbuf`, `umask`, `kill`,
`kill_group` (refuses pgid ≤ 1), `pid_alive`, `process_start_time` (zombies → `None`), `process_cpu_ns`, `rss_bytes`,
`set_background_qos`, `is_network_fs`, `host_id`, `boot_id`, `getsid`, `getpgid`, `set_cloexec`, `redirect_stderr`.

## WP25 — plugin daemon client (2026-12-07): `plugin/src/daemon/**`, `world.rs`, manifest/settings/commands deltas

No `iface-v3` signature changed: the WP19 hook API (`is_daemon`, `on_activate`, `on_adopt`, `on_tick`, `submit`,
`on_files_changed`, `on_project_closed`, `on_settings_changed`) is kept; `Client`/`RootLink` got their bodies.
- **Modules** (all `pub` under `crate::daemon`): `sys` (the `Transport`/`EnsureChild`/`Net` seams over `host::ipc_connect`
  and `host::start`, `set_net`/`set_now_ms` test seams, `mono_us`), `conn` (`DaemonConn`, `IpcBudget`, `meter`, `Dead`,
  `ReadOutcome`; credit `DEFAULT_MAX_UNACKED` 4 KiB, never below `MIN_MAX_UNACKED` 2 KiB = the daemon's partial-frame ack
  interval), `client` (`Client` = `Rc<RefCell<Core>>` handle, `Core::{send, call, collect, collect_with, take, completed,
  check_health, should_poll, pending_fill, abandon, disconnect, attach}`, `Purpose`, `CallError`, `decode_payload`),
  `bootstrap` (`RootLink`, `EngineSetting`, `V3Settings`/`read_v3_settings`, `select`, `try_connect`, `start_ensure`,
  `poll_ensure`, `reason_of`, `compatible`, `to_daemon`, `to_fallback`, `on_dead`, backoffs), `cache` (`Caches`, `PkgLru`,
  `FillKey`, `CompleteKey`, `res_key`, `EditorCall`, `lookup` = the §6.4 algorithm, `prefetch`), `events` (`to_effects`,
  `apply_page`, `record_written`, `written_of`), `remote_index` (`RemoteIndex: IndexQuery`), `backend`
  (`with_index(p, root, class, f)`, `with_remote`), `messages` (§7.4 texts, `cmd::*` ids), `commands` (`handles`, `run`).
  Also `daemon::{Route, route_for, register_route, unregister_route, ws_root_of, want_tick, engine_tooltip,
  next_delay, pump, status_menu, chunk_by_bytes}`.
- **`world.rs`**: `Facts` lost `Copy` (it is still `Clone`) and gained `remote: Option<daemon::Route>`; `Facts::of`
  fills it for daemon-mode roots (thread-local route table, so editor code needs no access to the plugin state) and
  then leaves `index` empty. New `RemoteWorld` (one per editor call: 8 ms budget, one blocking RPC). In daemon mode the
  world answers `is_dir`/`is_file` from `package.lookup` directory states (and `label.resolve` for names inside a
  package), `target_labels` from `label.complete`, `resolve_label` falls back to `label.resolve` when the file-system
  view is unknown (`Missing` → `Unresolved`), and opening a BUILD/.bzl file sends one `buildfile.prefetch`.
- **Semantics decided here**: (1) Editor caches also keep the daemon's `Unknown` answers (until the package changes),
  so a provider call does not spend its one blocking RPC re-asking. (2) A request's overdue clock (§6.0 rule 5) starts
  when its last byte is written, not when it is queued (a credit stall is not unresponsiveness). (3) A ticking client
  sends `events.poll` when `e > last_seen` **or** ≥ 1 s after its last poll (an idle connection learns about events and
  EOF only that way). (4) `submit` (all callers are commands) waits ≤ 1 s for the job id, else returns `Ok(None)` and the
  tick reports errors. (5) `daemon-stop` keeps the root on the local engine until `daemon-connect`. (6) `on_activate`
  restores only persisted daemon roots that are still open (storage key `v3/daemon/roots`; resume tokens
  `v3/daemon/<w12>/resume`).
- **Edits outside WP25's files (hook lines only; integrator please review)**: `plugin/src/commands.rs` `core()`: one
  `if crate::daemon::commands::handles(..) { return crate::daemon::commands::run(..) }` before `bazel_root` (routes the
  §9.4 commands and `sync-cancel` of daemon roots); `plugin/src/lib.rs` and `plugin/src/manifest_lint.rs`: the settings
  key count/list now includes the 8 §9.3 keys. `plugin/plugin.toml`: optional grants `ipc:~/.cache/gleisdreieck/run/*`,
  `ipc:$XDG_RUNTIME_DIR/gleisdreieck/*`, `process:gleisdreieck-daemon` with the §9.2 reasons; commands `daemon-status`,
  `daemon-connect`, `daemon-restart`, `daemon-stop`, `daemon-log`, `enable-analysis`, `index-rebuild`, `suggest-scope`,
  `daemon-install-help`, `daemon-keep-in-ide`. `plugin/settings.schema.json`: `engine`, `daemonIdleExitMinutes`,
  `largeRepoTargets`, `targetShardSize`, `analysisOnOpen`, `allowBazelShutdown`, `indexExternalRepos`, `queryServer`
  (`auto` = `main`; `qob` opt-in per §16.6).
- **Still needed from other packages**: `ui::status::bazel_menu` should append `daemon::status_menu(p, root)` (§9.4
  "Engine: …"/"Restart daemon"); the `IndexQuery` lint (`daemon/backend/tests.rs`) is a ratchet with the current direct
  reads of `buildindex.rs`, `commands.rs`, `editor/*`, `effects.rs`, `run/*`, `ui/targets.rs` (WP26 moves the UI/run ones
  behind `backend::with_index`); the `EditorFocused` prefetch trigger and the `RootState.src_exts` file subscription need
  router edits (`events.rs`, `ui/status.rs`); `Engine::note_build_files` (WP24a-1) is still not called by the plugin.

## WP21 — store `gd-store` and `gd_index::query::rank` (2026-12-07): additive API, documented semantics

No `iface-v3` signature changed; every body of the §5.6.7 skeleton is implemented. Additions and the semantics other
packages rely on:

1. **`gd_index::query::rank`** (shared ranking, E-20): `normalize_query(q) -> String` (v2.1 normalisation: trim,
   `@@//`/`@//` → `//`, lowercase); `rank(q_normalized, label, name, repo) -> Option<RankKey<'_>>` — `Option` because a
   non-match has no key (§5.6.6 wrote `-> RankKey`); `RankKey { class, external, len, label: &str }` with derived `Ord`
   = the v2.1 order (len 0 for the empty query); helpers `rank_class`, `match_range`, `ci_find`. `TargetIndex::search`
   now sorts by `RankKey`; a test compares it with the verbatim v2.1 body on 60 random indexes × 14 queries.
2. **`gd_store` additive API**: `StoreConfig::new(dir)` (≤ 1 M defaults); `Store::meta()`, `Store::overlay_bytes()`;
   `BaseBuilder::resume_point()`; `Snapshot::label(id)`, `Snapshot::node_id(label)` (a target **or** the ext node of
   a label indexed targets depend on — `target_id` returns targets only), `Snapshot::scope_bits(patterns) -> ScopeBits`
   (`ScopeBits::{contains, generation, len, is_empty}`; the §5.6.7 API passes `ScopeBits` but had no constructor),
   `Snapshot::resident_bytes()`, `Snapshot::clear_cache()`; free functions `gd_store::build_file_of_location(location,
   ws)` (for `PackageRecord::build_file`) and `gd_store::normalize_path`; feature `failpoints`:
   `testing::{all, arm, disarm, take_seen}` next to `FailPoint`.
3. **`TargetRecord::from_query`**: rules only; flags `TEST`/`EXECUTABLE` (v2.1 `guess_kind`), `MANUAL`/`NO_IDE` (tags),
   `TESTONLY`, `EXTERNAL`; `srcs` = repository-relative paths of the `srcs` labels of the target's own repository
   (a rule label in `srcs` is kept as a path — v2.1 `TargetIndex::from_query` turns those into deps, which needs the
   whole query); `deps` = labels of `deps`, `runtime_deps`, `exports`, `embed` (→ `Other`), `data`; `main` = the
   repository-relative path of the `main` label; `line` from `location`. `build_file` is the caller's
   (`build_file_of_location`).
4. **Ids** (valid within one snapshot): base `b` = `[off_b, off_b + N_b + E_b)` (targets then ext labels), overlay
   targets `0x8000_0000 | k`, overlay-only ext labels `0xC000_0000 | k`; overlay-only packages `PkgId(0x8000_0000 | k)`.
   `brief` of an ext node: empty kind, `EXTERNAL` for other repositories.
5. **Reads**: `search` — decimal offset cursor (`next`), `limit = 0` → 50, `total = None` when the 1–2-byte prefix pass
   answered (S-19), `in_scope_only` is the caller's (no scope parameter), score = rank class, `matched` = v2.1 range.
   `executables_for_file` — v2.1 semantics: every runnable owner (not capped), else dependents capped at `limit`;
   `data` edges are not dependents (v2.1 `DEP_ATTRS`). `closure_size`/`closure_topo` follow `deps`/`runtime_deps`/
   `exports` (the aspect's edges); the count includes the roots and ext nodes; `closure_topo` returns targets only.
   `children` — v2.1 keys; external bases as `r:<repo>` at the top level and `p:@@repo//pkg` / `d:@@repo//dir` below;
   a package page lists **499** targets + `m:<pkg>#<cursor>` so the "more…" node fits the 500-item page; T0 (`HINT`)
   packages show for the `Any` filter. `resolve` never answers `Output`: `TargetRecord` has no `outs` (open issue for
   the architect; such labels answer `Unknown`, never a wrong `Missing`).
6. **Writes**: `apply` turns a `Replace` with more than `patch_threshold_targets` targets into a patch diffed by
   `(name, fnv1a64(canonical record))` against the package as the earlier entries of the same batch left it; the log
   stores package fields with it. A fresh `begin_base(_, None)` deletes older `build-*` directories of that repository.
   Records of a `(shard, attempt)` count only when `shard_done` ran in the same builder session (a resumed builder that
   re-runs an interrupted attempt with the same number does not pick up the partial records). Compaction folds every
   repository with overlay entries.
7. **On-disk** (format 2): `PkgRow` keeps the 40-byte layout; its `name_block` slot holds the string id of a BUILD path
   that is not `<pkg>/BUILD[.bazel]`, `loads_off` the load count. MANIFEST gains `overlay` (log file name), `stale_gen`
   and `dir_seq`. Extra base files: `kinds.seg` (rule classes, u16 ids), `rhash.seg` (record hashes for patches),
   `files.bidx`/`files.ids`, `deps.off`/`rdeps.off`, `base.json` (counts).

## WP27b — fake Bazel `tools/fake-bazel` (2026-12-07): new test tool, no crate API or Cargo change

No `iface-v3` type, no other crate and no Cargo file changed (`tools/fake-bazel/Cargo.toml` and `Cargo.lock` are
WP19's skeleton; the crate uses only gd-core, serde, serde_json). Interfaces other packages consume (WP22b, WP23,
WP24b, WP31), documented in `tools/fake-bazel/README.md`:

1. **Binary `bazel`** (`cargo build -p fake-bazel` → `$CARGO_TARGET_DIR/<profile>/bazel`; integration tests of the
   crate use `env!("CARGO_BIN_EXE_bazel")`). Emulates the client + server per output base: server start/restart
   (startup-option identity, `--max_idle_secs`), synthetic `server_pid`, heap model and exit 33, analysis-cache key
   and Bazel's "discarding analysis cache" warning, `<output_base>/lock` (`flock`; wait message / `--noblock_for_lock`
   exit 9, texts of 8.2.0), SIGINT → exit 8, lane assertions (exit 2) for the `qob` output base (directory name
   `qob`), `query` and `build` over `gen-scale` output, `info`, `version`, `shutdown`, `clean`, transcript replay.
   Output bases are named like Bazel (`<output_user_root>/<md5(workspace)>`); the default output user root is
   `$TMPDIR/fake-bazel-out`.
2. **Environment**: `FAKE_BAZEL_SCENARIO` (inline JSON or a path), `FAKE_BAZEL_LOG` (JSON-lines invocation log: one
   `start` and one `end` record per invocation), `FAKE_BAZEL_GENERATOR`, `USE_BAZEL_VERSION`.
3. **Scenario format** (`deny_unknown_fields`): `version`, `generator`, `output_user_root`, `state_dir`, `log`,
   `time_scale`, `platform`, `server`, `pacing`, `sigint`, `heap`, `lane_assertions`, `qob_dir_name`,
   `analysis_affecting`, `broken_packages`, `huge_records`, `info`, `infos`, `replay` (`dirs`, `files`, `transcripts`
   with `from` and the extension `patterns`, `by_version`, `select`, `derive_action_stderr`), `unmatched`, `rules`
   (`when` {command, lane, args_contain, startup_contain, patterns_contain, version, nth, times} / `then` {exit,
   stdout, stderr, stderr_start, delay_ms, hold_ms, work, stop_after, fail_packages, huge_records, ignore_sigint,
   sigint_delay_ms, crash_server, heap_mb, linger_after_kill_ms, pacing}), `selftest`.
4. **Scenario library** `tools/fake-bazel/scenarios/*.json` (28 files, one per exit path / recording, each with a
   self-test run by `cargo test -p fake-bazel --test scenarios`; table in the README).
5. **`tools/fake-bazel/e2e.sh`**: runs the unchanged `scripts/e2e.sh` with `BAZEL=<fake bazel>`.

Transcript format: the §6.7 format FakeIo reads, plus two additive fields only fake-bazel uses (`patterns`, `from` on
inline transcripts); recorded files are read unchanged.

## WP28 — distribution (2026-12-07): release script, packaging, install docs; no crate API or Cargo change

No Rust source, `Cargo.toml` or `Cargo.lock` changed. New files: `scripts/release-daemon.sh` (replaces the
`.github/workflows/release-daemon.yml` of §12.1 per §16.6 item 2), `packaging/install.sh`,
`packaging/homebrew/gleisdreieck-{launcher,daemon}.rb.in`, `packaging/service/{launchd.plist.in,systemd.service.in}`,
`packaging/launcher-v1.sha256` (the launcher pin), `packaging/tests/{run.sh,e2e.sh}`, `docs/daemon-install.md`,
`docs/reports/wp28-distribution.md`. Interfaces other packages and the integrator consume:

1. **Release artifacts** (§9.1): `gleisdreieck-daemon-<ver>-<triple>.tar.gz` with the top directory
   `gleisdreieck-daemon-<ver>-<triple>/` containing `bin/gleisdreieck-daemon` (the launcher-v1 asset, byte for byte),
   `bin/gleisdreieckd`, `LICENSE`, `NOTICE`; the launcher assets `gleisdreieck-daemon-launcher-<triple>` re-attached;
   `install.sh`; `SHA256SUMS`. Triples: `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`,
   `aarch64-unknown-linux-gnu`. Linux engine baseline **glibc 2.30** (not 2.17 as in §9.1: Rust 1.100's std links
   `gettid`); the launcher stays at glibc 2.17. No attestations (§16.6).
2. **Launcher pin** `packaging/launcher-v1.sha256` (SHA256SUMS format, one line per triple): `release-daemon.sh daemon`
   refuses launcher assets that differ from it; `release-daemon.sh launcher` refuses a rebuild that differs unless
   `--pin`. Changing the launcher source before `launcher-v1` is published therefore requires a deliberate re-pin.
3. **Release version** = gd-daemon's Cargo version = the `daemon-v<ver>` tag (checked). `--build-id ID` sets
   `GD_BUILD_ID` for the engine (proto 0.x build-id check, §4.11).
4. **Service units** written by `install.sh --service`: launchd label `org.gleisdreieck.daemon.<id>` /
   systemd unit `gleisdreieck-daemon-<id>.service`, `<id>` = first 12 hex of sha256(canonical workspace path); argv
   `gleisdreieck-daemon serve --workspace W --alias W [--alias A]… --foreground --idle-exit 0 [--trust]` (uses the
   existing WP22 `serve` flags); PATH = the installing shell's PATH with the bin dir first.
5. **Homebrew** formulas (tap default `gleisdreieck/tap`): `gleisdreieck-launcher` (version "1", installs the launcher
   asset as `bin/gleisdreieck-daemon`) and `gleisdreieck-daemon` (depends on it, installs only `bin/gleisdreieckd`).
6. The docs URL the plugin opens (`plugin/src/daemon/messages.rs` `INSTALL_URL`, WP25) now exists:
   `docs/daemon-install.md`.

## WP22b — Bazel lanes `gd_daemon::lanes`, `gd_bazel_cli::{startup, flags}` (2026-12-07): additive only

No `iface-v3` type changed; no Cargo file or `Cargo.lock` changed. Two module declarations were added to a file WP22b
does not own (one line each, nothing else touched): `pub mod flags;` and `pub mod startup;` in
`crates/gd-bazel-cli/src/lib.rs`. Report: `docs/reports/wp22b-lanes.md`.

**`gd_bazel_cli::startup`** (pure, wasm-safe): `Lane {Main, Qob}`; `QobStartup {output_base, heap_mib, max_idle_secs,
priority}` + `new`/`options()` (`--output_base=<state>/qob --max_idle_secs=600 --host_jvm_args=-Xmx<m>m` + the
background priority); `QobPriority {Normal, MacosUtility, LinuxBatch}` (`--macos_qos_class=utility` /
`--batch_cpu_scheduling --io_nice_level=7`, `for_host()`); `LaneOptions {lane, qob, noblock}`;
`for_lane(Invocation, &LaneOptions) -> Result<Invocation, LaneError>` (the lane-aware builder: composes the lane's
startup options, drops builder `--noblock_for_lock` and adds it when asked, appends `QOB_COMMAND_OPTIONS` to `qob`
queries before a `--`); `check(Lane, &Invocation)` (the §5.3.6 assertions); `LaneError`; `heap_probe()` (`info
used-heap-size-after-gc max-heap-size server_pid`), `shutdown()`, `parse_heap(&str) -> HeapProbe {used_mb, max_mb,
server_pid}` (+ `ratio()`), `lock_holder(line) -> Option<u32>`; constants `NOBLOCK_FOR_LOCK`, `QOB_COMMAND_OPTIONS`,
`QOB_COMMANDS` (= `query`, `info`, `shutdown`), `QOB_MAX_IDLE_SECS`. WP23's `index_query` should build its T1 command
with the existing builders and leave the lane options to `for_lane` (the lanes call it for every command).

**`gd_bazel_cli::flags`**: `analysis_neutral(flag) -> bool` (the §5.3.5 allowlist plus test-filter, UI, BEP/BES,
remote-download and `--jobs` flags; `--config` is never neutral), `non_neutral(&[String]) -> Vec<String>` (for
WP24b's T3 `analysisOnOpen` rule), `discarding_analysis_cache(line) -> Option<Vec<String>>` (flags named by Bazel's
warning).

**`gd_daemon::lanes`** (for WP23, WP24b and the integrator):
- `Lanes::start(LanesConfig, Arc<dyn EventSink>)` / `start_with_clock(.., Arc<dyn Clock>)`;
  `submit(JobSpec, Box<dyn JobBody>) -> JobId`; `admit(JobSpec, wake) -> Ticket` (the `DaemonHostIo` hook: P0 on
  main; `Ticket::{job, admitted, wait_admitted, cancelled, spawned(pid), release}`, drop = release; spawn only once
  admitted, report the pid so `job.cancel` can SIGINT the process group and the journal covers it);
  `cancel(job)`, `cancel_root(root, interactive_only)`, `heap_reply(restart)`, `set_query_server`,
  `set_allow_shutdown`, `busy()`, `jobs(root) -> Vec<JobInfo>` (`job.list`), `snapshot() -> LanesSnapshot`,
  `wait_idle`, `shutdown()` (also on drop).
- `JobSpec {kind, title, priority: Prio{P0,P1,P2}, class: JobClass{Plain, T1Shard, T2Shard}, lane:
  LaneChoice{Main, Index}, root, session, reroute_to_qob, fail_on_lock, probe_heap_after}` (+ `JobSpec::new`).
  `Index` = `qob` when `queryServer = separate`, else main. `fail_on_lock` = MCP `bazel.query` (exit 9 is the answer).
- `trait JobBody: Send { command(&AttemptCx) -> Result<Invocation, String>; stdout(&[u8]); stderr_line(&str);
  finished(&AttemptEnd) -> After; program() -> Option<PathBuf> }`. `command` is called once per attempt (attempts
  restart after preemption, reroute, park and the exit-39 retry; `AttemptCx {job, attempt, lane, workspace,
  state_dir}`); `finished` is called after every attempt with `AttemptEnd {job, attempt, lane, code, status,
  disposition: Disposition{Final, Requeued, Rerouted, Parked{retry_in}, Retry39}, cancelled, preempted, wall, error,
  stderr_tail}`; only `Final` (and not cancelled) honours `After::{Done, Again}`. A job cancelled before it ran gets
  one `finished` with `attempt: 0, cancelled: true`. Partial output of a non-final attempt is void (WP23's attempt
  tags).
- `EventSink` (`emit(Audience{All, Root, Session{session, root}}, Event)`), `NullSink`, `HubSink::new(state)` +
  `set_hub(hub)`; `LanesExtension {lanes, state}` (`server::Extension`: busy, untrusted root → cancel its jobs, last
  close → cancel its P0 jobs, `allowBazelShutdown`/`queryServer` from `root.open`, `fill_status`, shutdown);
  `Wiring::start(&WireCx) -> Wiring {lanes, sink}` + `extension()`; `LanesConfig {workspace, state_dir, program, env,
  qob_heap_mib, query_server, allow_shutdown, policy: Policy, journal}` (`new`, `for_daemon(ws, state, &DaemonToml,
  path)`, `qob_startup()`); `resolve_program(toml_bazel, BazelProgramSetting, path)`; `fill_status`.
- Modules `clock` (`Clock`, `RealClock`, `ScaledClock`, `ManualClock`), `sched` (the pure state machine `Sched`,
  `Policy`, `Action`, `Exit`, `Work`, `ShutdownWhy`, `heap_notify`, `HEAP_ACTION_COMMAND = "daemon-bazel-restart"`,
  `HEAP_NOTIFY_KEY = "bazel-heap"`), `runner` (`spawn`, `SpawnReq`, `Sink`, `Report`, `RunHandle`, `StderrNote`,
  `write_private`), `lane` (`compose`, `qob_dir`), `heap` (`qob_heap_mib`, `total_ram_bytes`, `Buffer`).
- Job ids are allocated by the lanes from 1; internal maintenance jobs (heap probes, server shutdowns) use ids near
  `u64::MAX` and are not listed. Journal records: `job` = the run id (unique per process), `lane` = `main`/`qob`.

Requests to other packages: **integrator** — the three wiring lines in `main.rs` (see `Wiring`); **WP25** — the heap
notification's buttons call the plugin command `daemon-bazel-restart` (no arg = restart → `bazel.command{args:
["shutdown"]}`; arg `"no"` = dismiss); **WP22** — `security::argv::QOB_COMMANDS` lacks `shutdown` (the lanes exempt
it; consider adding it) and a `sys::total_memory_bytes()` for the macOS `qob` heap default.

## WP26 — plugin UI over RPC (2026-12-07): `ui/{targets,search,mcp}.rs`, `run/{anything,configs,gutter,launch,tests}.rs`, `editor/projectview.rs`

No `iface-v3` signature changed and no crate outside the plugin was touched; no dependency added (Cargo.lock
unchanged). Additions and semantics other packages rely on:
- **New module `crate::run::launch::remote`** (`plugin/src/run/launch/remote.rs`, WP26): daemon-mode helpers of the
  UI/run modules — `is_daemon`, `client(p, root)` (ready client of a daemon-mode root), `ws_root`/`ws_rel`/`abs_in_root`
  (the daemon's workspace root from the route; `run::workspace_root` only knows the closed local engine), `runs_dir`
  (`hello.daemon.runs_dir`), `call::<M>`, `gather(core, ids, limit_ms) -> (arrived, spent_us)` (pipelined requests,
  flushes queued bytes between ≤ 5 ms reads), `Inflight` (a request sent with `Purpose::Wait` whose reply a later call
  claims; dies with its connection: written-offset check + 30 s TTL), `Polled`, `collect_now`, `summary_of_brief`.
  Test-only `remote::testkit` (daemon-mode plugin over a `ScriptedPeer`, a "mirror" peer answering every index method
  from a `TargetIndex` through its `IndexQuery`, a synthetic 5 M-target tree peer).
- **Tick hook**: `run::launch::poll_live(p, root)` (already called by the root tick in `events.rs`) now also runs
  `ui::targets::on_tick` (late `tree.children` pages → `refresh_view`), `run::configs::on_tick` (background refresh of
  `runconfigs-<h>.json` from `runconfigs.list`, one page per tick, when `g` moved (≥ 10 s apart) or after
  `configs::invalidate`) and the `run.bep_poll` steps of daemon-mode runs; its return value means "something of the
  root is still in progress" (keeps the tick armed at `LIVE_RUN_TICK_MS`). Because the plugin cannot observe
  `RunConfigsChanged` (`effects.rs` ignores it), the index generation is the refresh trigger.
- **Targets view**: `TreeState`/`RootTree` keep a per-root page cache (≤ 20 000 items of expanded nodes) keyed by `g`
  (daemon) or a fingerprint of the fallback sync status + target count; `RootTree::{scope_only, loading,
  cached_items}`; new keys `!:<node>` (error row), `…:<node>` ("Loading…" row), `+:<node>#<pages>` (continuation of a
  child list longer than one page); `m:<pkg>#<n>` ("more…" from the store) expands in place. `target_info(t, deps)`
  now takes the dependency count; `tree_items` is gone (the fallback renders through `IndexQuery::tree_children`).
  Daemon toolbar adds `scope` (default on above `largeRepoTargets`). Daemon "Deps" tab = text from `graph.edges`.
- **Run BEP in daemon mode**: ad-hoc runs write `<runs_dir>/<root hash>-adhoc-<slot>.json`, exported per-target
  configs `<runs_dir>/<root hash>-<hex16(fnv1a64(id))>.json` (`launch::remote_config_bep`; per-root like the v2.1
  data-dir names). `PendingRun.remote: Option<RemoteBep>`. Test results arrive parsed (`XmlMap::insert_inline`,
  `XmlMap::inline`, ≤ 4 096 kept) and are rendered back to JUnit XML for the unchanged parser (`run::tests::suites_xml`,
  round-trip tested against `gd_bep::junit::parse`). Compiler diagnostics of a daemon-mode run are published at
  `run-exited` (one last ≤ 10 ms poll); pages arriving later bring only test results.
- **MCP**: new tool `bazel_rdeps {label, depth 1–3, limit ≤ 500}` → `[{label, depth, kind, via}]` (daemon:
  `graph.edges{Rdeps}`, either row orientation accepted; fallback: reverse edges of the in-IDE index). Schema file
  `plugin/mcp/bazel_rdeps.schema.json` (new). `bazel_query` in daemon mode = `bazel.query` (≤ 3 s, `cancel` on
  timeout); the other tools keep their v2.1 JSON shapes (tested byte-for-byte against a mirror daemon).
- **Integrator, please** (files not WP26's): (1) `plugin/plugin.toml`: add
  `[[contributes.mcpTools]] name = "bazel_rdeps"`, description "List the Bazel targets that depend on a target (from
  the IDE's index).", `inputSchema = "mcp/bazel_rdeps.schema.json"`, `readOnly = true`, `destructive = false`, and the
  schema to `manifest_lint.rs`'s layout list; (2) lower the `daemon/backend/tests.rs` ratchet: `editor/projectview.rs`
  4 → 0, `editor/projectview/common.rs` 2 → 0, `run/launch.rs` 3 → 1, `ui/targets.rs` 4 → 2 (the new WP26 lint
  `ui::targets::tests::ui_and_run_modules_read_the_index_through_the_seam` covers WP26's files); (3) the remaining
  direct fallback-index reads in `ui/commands.rs`, `ui/status.rs`, `run/commands.rs`, `run/prepare.rs`, `commands.rs`
  and `run/mod.rs` (`run::index`, `run::target`, `kind_of_label`, `workspace_root`) answer nothing in daemon mode
  (jump-to-build, target actions, `run.prepare`, coverage of the BUILD index) — they should move to
  `daemon::backend::with_index` / `run::launch::remote::ws_root` (owners: 13b/13c/integrator).

## WP23 — indexer T0/T1 `gd_daemon::index`, read-handler bodies, `affected` rules (2026-12-07): additive

No frozen (`iface-v3`) signature changed; no dependency added (Cargo.toml/Cargo.lock untouched). One module line
added to a file WP23 does not own: `pub mod index_query;` in `crates/gd-bazel-cli/src/lib.rs` (plus two additive
`QueryOutput` variants there, below). Report: `docs/reports/wp23-indexer.md`.

**`gd_sync::affected`**: `affected_packages` has its §5.5.2 rules (module doc). New public items:
`changed_repos(before, after) -> Result<BTreeSet<String>, ()>` (per-repository `MODULE.bazel.lock` diff: extension
repositories by apparent name and the Bazel 7/8 canonical spellings, registry modules by `registryFileHashes`) and
`TOO_MANY_MIN = 100` (semantics change, documented: `TooManyPackages` needs > 20 % **and** > 100 affected packages, so a
tiny repository never re-indexes everything for one edit).

**`gd_bazelrc::Options`**: bodies of `from_files` (one `RcOption` per flag, `--name=value` normalised),
`loading_relevant_diff` (`--deleted_packages`, `--package_path`, `--enable_bzlmod`, `--enable_workspace`, `--repo_env`,
`--incompatible_*` under `common`/`always`/`build`/`query`, `--noX` = `X=false`; returns `--name`s, sorted) and
`deleted_packages` (main repository only, `//`/`@@//` stripped, in order, deduplicated).

**`gd_bazel_cli`**: `QueryOutput::{StreamedProto, Package}` (additive variants; no exhaustive match outside the crate).
New module `index_query`: `INDEX_ATTRS`, `MAX_SHARD_PACKAGES` (3 000), `MAX_LAZY_PACKAGES` (200), `IndexFormat {Json,
Proto}`, `index_query(query_file, expression: Option<&str>, IndexFormat) -> Invocation` (the §5.4.2 flags; the
expression goes into `Invocation::pattern_file`; lane options are added by `startup::for_lane`, which refuses the
`qob` options on main — unit test `qob_options_never_with_the_main_output_base`), `package_list_query(pattern)`,
`parse_package_list`, `index_expression(repo, packages)` (`kind(rule, set(//a:all …))`, words quoted when needed),
`package_of_error(line, workspace)` (S-14 attribution), `shard_packages`.

**`gd_daemon::index`** (new; WP23): `Indexer::{start(IndexConfig, Arc<Lanes>, Arc<QueryContext>, Option<Arc<DaemonState>>,
Arc<dyn EventSink>), set_gate, set_external_repos, touch, files_changed, reindex(Reindex), root_opened, flush, busy,
shutdown, shared, config, sync_start}`; `IndexConfig` (paths, format — `streamed_proto` by default, env
`GLEISDREIECK_T1_FORMAT=json` for fake-bazel —, shard/lazy/delta sizes, debounces, settle, reconcile period,
`auto_full`, `git`, `seed`); `Reindex {All, Packages, Repo, Quick}`; `IxShared` / `IxStatus`; `SeqGen` (`query_seq` =
max(previous + 1, µs since the epoch)); `attrs_hash()`; `index_stats(&Snapshot, &IxStatus) -> gd_proto::IndexStats`;
`previous_targets`, `dir_bytes`. Submodules: `scan` (total Starlark scanner: loads, hint calls, string literals,
`load_label`), `t0_walk` (`walk`, `WalkConfig`, `WalkResult`, `read_bazelrc_chain`, `parse_bazelignore`,
`parse_ignore_directories`, `glob_match`, `T0State` (persisted `t0/state.json`, its reverse load map, `canon_label`),
`T0Graph: LoadGraph`), `records` (`RecordReader` streaming/buffered over JSON or proto with the 64 MiB line policy,
`PkgTargets`, `ErrScan`, `split_label`), `t1_full` (`T1Job` = `jobs/t1.json`, `LOCAL_SHARD`), `t1_delta`, `changes`
(`PATHSPECS`, `is_index_file`, `diff_walk`, `parse_status_z`, `parse_names_z`, `fsmonitor_is_hook`,
`fsmonitor_builtin`, `run_git`, `find_git`; reconciliation uses `git status` without pathspecs only under the builtin
fsmonitor, else `git diff` + a stat sweep — U-43 measured false, see the report), `extrepo`, `seed` (`seed_if_missing`, `copy_index`, `find_source`), `rpc` (`register` for
`files.changed`, `index.repo`, `sync.start` (T1 modes), `IndexExtension`, `extension(ix)`, `Wiring::{start,
register, extension, started}`). Files on disk: `<state>/t0/state.json`, `<state>/t0/MODULE.bazel.lock`,
`<state>/jobs/t1.json`, `<state>/shards/{q,d}-*.txt` (deleted after each query).

**`gd_daemon::query::handlers`** (WP22 skeleton; bodies by WP23 in place of WP21/WP23): every read method of §4.9 is
answered from the snapshot (the generic `body::<M>` placeholder is gone). New: `QueryContext::set_touch(f)` (the
lazy-fill seam; the indexer installs it) and `GraphCursor` (pinned `graph.edges` rows). Semantics: `target.info` has
no `generator` (the store's read API does not expose it); `file.owners.in_scope` is `false` (no per-root scope bits
yet); `tree.children` ignores `scope_only` for the same reason; `tree.reveal` answers `p:`/`d:` ancestor keys
(`r:<repo>` first for external repositories); `graph.edges` keeps the BFS frontier in the pinned cursor and expands
only what each page needs (≤ 100 000 visited, `truncated`; `total` only on the last page; verifier fix, S-20);
`buildfile.prefetch` reads the file (≤ 4 MiB) and resolves its label-like string literals (≤ 2 000) and loads.
Paged replies (`package.targets`, `target.search[_quick]`, `tree.children`, `graph.edges`) stop at the request's reply
limit (`cx.reply_limit`; a smaller page with a cursor instead of `TooLarge`), and `file.owners` trims trailing
executables/owners to fit it (verifier fix). Also new (verifier): `index::extrepo::is_repo_name`,
`index::t1_full::PENDING_STOPPED`.

**Integrator, please** (`main.rs`, one line each, after the lanes' `Wiring::start`): keep the `QueryContext` in an
`Arc` and pass it to `index::rpc::Wiring::start(cx, w.lanes.clone(), query.clone(), w.sink.clone())`, then
`ix.register(&mut table)`, `extensions.push(ix.extension())`, and in `started` `ix.started(running)`. WP24b: when you
register `sync.start`, forward `Quick`/`Reindex` to `Indexer::sync_start` (it returns `None` for the analysis modes).

## WP24b — daemon sync T2/T3, builds, runs `gd_daemon::{sync, engine_thread, hostio, runs}` (2026-12-07): additive

No frozen (`iface-v3`) signature changed; no other crate, no Cargo file and no `Cargo.lock` touched. All code is in
WP24b's files (`crates/gd-daemon/src/{engine_thread.rs, hostio.rs, runs.rs, sync/**}`, tests in
`crates/gd-daemon/tests/sync/`). Report: `docs/reports/wp24b-sync.md`.

**Methods served** (registered by `sync::Wiring::register`): `sync.start` (`Full`/`Paths`/`Patterns` = T2; `Quick` /
`Reindex` forwarded to the indexer via `Wiring::set_t1` / `Wiring::forward_t1_to(Arc<index::Indexer>)`, else
`unknown_method`), `analysis.enable`, `analysis.hint`, `build.stage`, `build.start`, `bazel.command`, `job.list`,
`job.cancel`, `job.output`, `runconfigs.list`, `runconfigs.for_target`, `run.bep_poll`, `output.read`, `model.write`,
`model.ide_settings_preview`, `model.apply_ide_settings`, `model.add_gitignore`, `model.files`, `diagnostics.get`,
`scope.suggest`. Semantics decided here:
1. **Job ids**: daemon jobs (engine builds/commands, T2, T3, model writes) get wire ids from 2³² up (`sync::jobs::FIRST_ID`),
   so they never collide with the lanes' ids; `job.list` = these plus the lanes' jobs no daemon job owns (WP23's T1,
   MCP); `job.cancel` of a lanes job that belongs to a daemon job cancels the daemon job. `job.output` pages an
   8 MiB ring per job (`eof` once finished); the last 64 finished jobs stay readable.
2. **[Sync anyway]** without a protocol change: after the closure guard fired for a root, an *interactive* `sync.start`
   of the same scope within 10 min (`t2::GUARD_OVERRIDE`) starts; the notification's action is the plugin command
   `sync`. Automatic (non-interactive) syncs never pass the guard. The guard also fires for a missing / `//...` view only
   when the whole index exceeds `largeRepoTargets` (a small repository may sync `//...`).
3. **[Resume]** = the plugin command `sync` (`sync-build` for Build and Sync): a full sync of the same scope key continues
   at the next shard (`jobs/t2-<h16>.{json,done,sum,roots}`). The notification "Sync interrupted at shard k/n" is sent
   on the first `root.open` of the root per daemon run (`key: "t2-resume"`).
4. **T2 shards**: ≤ 5 000 scope targets = one shard with the project view's patterns (the v2.1 argv); above, label
   shards (HG batches, dependency-first by `closure_topo`), adaptive size (start `targetShardSize`, else the view's
   `target_shard_size` with `shard_sync`, else 1 000; then toward 5 s, clamp 100–10 000). Scope = `scope_iter` minus
   `no-ide` targets and minus `manual` ones not named explicitly (tests with `allow_manual_targets_sync`), so labels
   equal Bazel's wildcard expansion; external patterns the index lacks are passed verbatim.
5. **`AnalysisReady`** per committed shard / T3 batch: `files` = workspace-relative sources of the batch (≤ 1 000;
   empty = "many"); T3 lists the requested files.
6. **`analysisOnOpen`** is parsed by WP24b (`sync::flags::setting`): `off`/`never`, `ask` (default), `auto`/`always`.
   (`config::DaemonSettings` maps `off` to `Auto`; WP22 please align.) The `sync_flags` rule uses the view's
   `sync_flags` plus the setting `syncFlags`.
7. **`run.bep_poll`** is stateless: `next` = offset after the last complete line read; a file shorter than `after`
   restarts at 0; `path` must be directly under `<state>/runs` (`runs::runs_dir`); results stop at ≈ 192 KiB per page.
8. **Ownership ledger** (E-15) lives in `<state>/sync/<h16>/meta.json` (`RootMeta::written`, root-relative path →
   fnv1a64), not in `storage.json` (that is `StdHostIo`'s plugin-storage emulation for the engine). `RootOpen.written`
   is merged on every `root.open`: a new path is taken over; for a path both sides recorded, the hash matching the file
   on disk wins. `ModelWritten` lists every file that is ours after a write (written or unchanged).
9. Per-root files: `<state>/sync/<h16>/{meta.json, model.json (ProjectModel + prefix + built + workspace),
   summaries.txt, roots.txt}`; BEP files `<state>/bep/{t2,t3,probe}-<h16>.json` (deleted after their commit), pattern
   files `<state>/shards/{t2-<h16>-<k>,t3-<h16>}.txt`.

**Public API** (`gd_daemon`): `sync::{Wiring::{start, for_daemon, register, extension, started, set_t1, forward_t1_to,
stop}, T1Start, IndexAccess {snapshot, put_aspect}, LocalIndex::{new, with_store}, SyncConfig, Ctx, RootMeta,
RootEntry, TOOL_TAG, group_thousands, plural, action}`; modules `sync::{bazel (one command through the lanes with a
tailed BEP: Command, run, Run, BepSink, BepFollower, classify_error), diags, flags, infos_pool, jobs, model, prep (S1–S6:
Prepared, PrepCx, prepare, show_repos), repos, runconfigs, scope, shards (Plan, ResumeFiles), t2 (start, Request,
Mode, aspect_build, finish_sync, write_model_files, unknown_repos_of), t3 (T3Handle, enable, hint, owners_for), view}`;
`engine_thread::{EngineHandle::{start, submit, send, stop}, Msg, engine_settings, wire_kind, wire_level, wire_diags}`;
`hostio::{DaemonHostIo, Consent, SpawnCx, Wake}`; `runs::{runs_dir, ensure_runs_dir, bep_poll, output_read}`.

**Integrator / other packages, please**:
- `main.rs` (one line each, after the lanes and the indexer): `let s = sync::Wiring::for_daemon(cx, w.lanes.clone(),
  index_access)?; s.forward_t1_to(ix.indexer.clone()); s.register(&mut table); extensions.push(s.extension());` and in
  `started` `s.started(running)`. Register WP24b's table entries **after** WP23's (WP24b's `sync.start` replaces the
  indexer's and forwards the T1 modes).
- **WP23**: the store writer is the indexer's thread, so T2/T3 need `Indexer::put_aspect(Vec<InfoSummary>) ->
  Result<u64, String>` (run `Store::put_aspect` on that thread, then `QueryContext::install`) and
  `impl gd_daemon::sync::IndexAccess for Indexer` (`snapshot` = the query context's snapshot). Until then only
  `LocalIndex` (tests) can take aspect commits.
- **WP22**: `DaemonInfo.runs_dir` (in `hello`) must be `gd_daemon::runs::runs_dir(state_dir)` — the plugin builds run
  BEP paths from it (WP26) and `run.bep_poll` accepts only files directly below it; it is empty today.

## WP31 — integration and runtime (2026-12-07): new tool code and scripts, one new example; no crate API or Cargo change

No `iface-v3` signature changed; no Cargo file and no `Cargo.lock` touched; no other package's file edited. Report:
`docs/reports/wp31-integration.md`.

- **`tools/daemon-e2e`** (WP31 owns everything but `src/bench.rs`): `main.rs` keeps WP27's `mod bench;` and the
  `bench` dispatch and adds `e2e`, `reopen`, `scale`; new modules `rpc` (`Session`: typed calls over `bench::FrameClient`,
  `events.poll{wait_ms: 0}` paging, `wait_job`, `wait_t1`, `all_pages`; `plugin_root_open` = the v2.1 default settings
  the plugin sends), `golden` (pure comparison helpers: placeholders, project-view scope, `index.json` from
  `target.info` + `graph.edges`, run configurations, diagnostics in gd-cli's format, `aspect.txt`), `e2e`, `scale`.
  `runtime/checklist.mjs` drives the §13.3 checklist on the real nightly (imports `tools/runtime-e2e/lib`, unchanged).
- **`scripts/e2e-daemon.sh`** (new): fixture copy, launcher + engine installed side by side, isolated `HOME`, `ensure`
  like the plugin, `daemon-e2e e2e`/`reopen`; `--gen` runs `daemon-e2e scale` on a generated workspace.
- **`crates/gd-daemon/examples/gleisdreieckd_wired.rs`** (new file, WP31): `src/main.rs` registers only the query
  handlers, so the production `gleisdreieckd` never indexes, syncs or builds. The example is `main.rs` plus exactly the
  wiring lines WP22b/WP23/WP24b asked the integrator for (lanes → indexer → sync, `forward_t1_to`, `started` hooks) and
  an `IndexAccess` adapter whose `put_aspect` returns an error (WP23 has no `impl IndexAccess for Indexer`).
  **Integrator, please**: copy its `Wiring` into `main.rs` and delete the example; **WP23, please**: implement
  `Indexer::put_aspect` / `IndexAccess for Indexer` (then the adapter is that impl).
- Semantics other packages rely on when they read the e2e: the daemon's index is compared with the v2.1 *query*
  golden over the project-view scope (`directories:`; `manual`/`no-ide` targets excluded, like v2.1's `//dir/...`
  scope) with `graph.edges{kinds: compile|runtime|exports|other}` (v2.1 `DEP_ATTRS`; `data` edges exist only in the
  daemon); run configurations must equal the golden as the in-scope prefix (§4.9 #35 "scope first"), anything after
  it must be out of scope.

## v3 integrator (2026-12-07): WP31 blockers

- **`crates/gd-daemon/src/main.rs`**: the production `Wiring` now starts every package (WP22 query handlers, WP22b
  lanes, WP23 indexer, WP24b sync/builds/runs; `forward_t1_to`, `started` hooks). `examples/gleisdreieckd_wired.rs`
  is deleted; `scripts/e2e-daemon.sh` builds and installs the real `gleisdreieckd` (`--engine` is gone).
- **WP23 (`index/mod.rs`)**: `impl gd_daemon::sync::IndexAccess for Indexer` (additive): `snapshot` = the query
  context's snapshot; `put_aspect` is a new `Msg::PutAspect` handled on the indexer thread (`Store::put_aspect`, then
  `install(None)`); it blocks the caller (the sync's thread) until the commit is done and fails only once the indexer
  has stopped.
- **gd-proto (additive)**: `gd_proto::BUILD_ID` (`GD_BUILD_ID` at compile time when non-empty, else the workspace
  version) and `gd_proto::build_id_compatible(proto, client, daemon)` (proto 0.x: empty or equal; ≥ 1.0: always).
  The plugin sends `gd_proto::BUILD_ID` (was `gleisdreieck-plugin-<version>`); `gd_daemon::config::BUILD_ID` is
  `gd_proto::BUILD_ID` and `dispatch.rs` uses the function. A plugin and a daemon built from one tree always match.
- **`scripts/check.sh`**: the TCP policy grep allows `std::net::Shutdown` (`UnixStream::shutdown`); any other
  `std::net::` path, `TcpStream`/`TcpListener`/`UdpSocket`/WebSocket stays forbidden.

## v3 round-1 fixer "runtest" (2026-12-07): gd-runtest / gd-engine

- **gd-runtest (additive)**: `configs::v21_scope_tags_allowed(tags, allow_manual) -> bool`, v2.1's sync-query tag
  filter `attr("tags", "^((?!manual|no-ide).)*$", …)` (substring match over the tag list; only `no-ide` when
  `allow_manual_targets_sync`; a tag with a Java line terminator fails too). **WP24b, please**: use it in
  `sync/runconfigs.rs` `export` so the scope tier is `in_scope && v21_scope_tags_allowed(..)` (manual/no-ide tests
  currently land in tier 0).
- **gd-engine (behaviour)**: `resting_status` no longer hides a later, different `SyncStatus::Failed` behind the
  `TooLarge` status: it shows "Bazel: sync failed" with that message and the marker's reason on the next tooltip line
  (the marker and its no-auto-sync rule stay). The marker's own failure still shows the `TooLarge::STATUS` text.

## v3 round-1 fixer "daemon-core" (2026-12-07): gd-proto / gd-daemon server, lifecycle, sys

- **gd-proto (behaviour + additive)**: `WireLimits` no longer derives `Default`; `Default` (and every field a peer
  omits) is the new `WireLimits::PROTOCOL` (`max_frame` 1 MiB, `max_inflight` 16, `max_files_changed` 2000,
  `max_unacked` 4096), never 0. New `frame::MAX_UNACKED` (4096), `frame::ACK_EVERY` (2048) and
  `WireLimits::effective_max_unacked()` (0 → 4096, else clamped to `[2048, 4096]`). **Plugin (WP25), please**:
  use `reply.limits.effective_max_unacked()` in `set_max_unacked` (it clamps only from below today).
  `FrameDecoder::default()` already accepted `MAX_FRAME`; a test now pins it.
- **gd-daemon server (behaviour)**: the query pool queues editor-class requests ahead of every queued non-editor
  request; the request path (connection reader/writer, dispatcher, pool) runs at `QOS_CLASS_USER_INITIATED` on macOS
  (`sys::set_interactive_qos`, S-18). `status{root}` resolves `root` to the spelling a session opened
  (`RootRegistry::known_root`: exact, else same canonical path, else the canonical path). An accepted connection
  whose peer already hung up (macOS `EINVAL` from `setsockopt`) is dropped without a "connection setup" log line.
- **gd-daemon CLI**: `status`/`index --project P` send the canonical path of `P`.

## v3 round-1 fixer "daemon-sync" (2026-12-07): gd-daemon sync / lanes

- **`runconfigs.list` (behaviour)**: the project-scope tier is `in_scope && gd_runtest::configs::v21_scope_tags_allowed
  (tags, allow_manual_targets_sync)` (`manual`/`no-ide` tests rank after the scope, as v2.1 never listed them). The
  scope of a root without a sync in this daemon run is derived from its project view (was: no scope tier). The top-k
  export runs on a per-root background thread (background QoS, cancelled by newer inputs, checked every 1 024
  targets); a call waits ≤ 300 ms and otherwise answers `NotReady` with `retry_ms` 250 (the plugin's tick refetches).
- **T2 driver thread** (`gd-t2`) runs at background QoS like the info pool (S-18).
- **T2/T3 aspect commits (behaviour)**: infos of one label in a commit batch are merged as v2.1 merges them
  (`sync::t2::merge_same_label` over `gd_sync::graph::TargetGraph`: target-configuration info primary, `executable`
  or-ed, deps/srcs united) and a label an earlier shard of the same sync committed is merged with that record. The
  store keeps the last record per label, so a tool also built in the exec configuration (`//tools:stamp`) lost its
  `executable_info` depending on BEP order (ws-minimal from a warm cache).

## v3 round-2 fixer "daemon-core" (2026-12-07): editor latency (gate F-2), gd-proto / gd-daemon server, sys

- **gd-proto (additive)**: `DaemonHealth.latency: Vec<ClassLatency>` (`status.daemon.latency`, omitted when empty;
  not in `root.open`/`root.update` replies): per call class with requests, the daemon-side latency since start,
  from the dispatcher taking a request to its reply written ("dispatch → written", §1.4, §17.3): `count`,
  `p50_us`/`p99_us`/`max_us`, `over_3ms`/`over_5ms`, `buckets` over the new `LATENCY_BOUNDS_US` (trailing zeros left
  out) and p99/max per stage (`inbox` frame read → dispatcher, outside the total; `queue`; `run`; `write`). Helpers
  `latency_bucket`, `latency_percentile_us`, `latency_diff` (a window between two readings). Goldens 0.1 re-blessed
  (`status*`, `root.open`, `root.update`: the sample carries one editor entry). **Tools (WP27/WP31, please)**:
  `daemon-e2e scale`/`bench` can report the daemon-side editor p99 of the T2 window by diffing `buckets` before and
  after the sync; the daemon log has a `latency (60 s): …` line per minute with the slowest editor requests and their
  stages.
- **gd-daemon server (behaviour)**: editor fast path. An editor-class request of an attached session whose server
  deadline is ≤ `conn::FAST_PATH_MAX_DEADLINE_MS` (20 ms; the class default is 5) runs on the connection's reader
  thread (no dispatcher, no pool), unless a session-changing built-in of the same connection (`hello`, `root.*`,
  `daemon.shutdown`) is still with the dispatcher. The deadline counts from the frame's receipt. Its reply (and any
  pending `Ack`) is written by the answering thread with a non-blocking `send`; the rest goes to the writer thread
  first. Reader threads run at `QOS_CLASS_USER_INTERACTIVE` on macOS (`sys::set_editor_qos`); the dispatcher, pool
  and writers stay at `USER_INITIATED`. Editor requests with a longer explicit deadline keep the pool path.
  Cancelling a fast-path request is moot (it runs before the reader reads the `cancel`).
- **gd-daemon sys**: `send_nowait(stream, buf)` (`MSG_DONTWAIT`, `MSG_NOSIGNAL` on Linux), `set_editor_qos()`.

## A22 Go packages driver (after 0.1.1): gd-sync, gd-model-writers, gd-engine, gd-proto, gd-daemon, plugin

- **gd-sync (additive)**: `model::GoDriver { rules_go, bazel: Option<String> }` and `ProjectModel::go_driver:
  Option<GoDriver>` (`serde(default)`, omitted when `None`: snapshots/`model.json` of 0.1.1 still load; snapshot version
  unchanged). `rulesets::rules_go_repo(mapping, direct)`, `rulesets::go_driver(uses_go, rules_go, bazel_binary,
  workspace)`, `rulesets::is_go_kind`.
- **gd-model-writers**: `recommended_settings(m, workspace_name, package_prefix, project_root)` (new parameter: the
  absolute driver path); gopls `directoryFilters` now also contain `-.bazelbsp` and are set when `go_driver` is set;
  `RecommendedSettings::go_only()`; `settings_toml_patch` keeps a user's own `GOPACKAGESDRIVER`. New module `go`
  (script text, `configured_driver`, `go_setup` state machine, `script_update`, constants).
- **gd-engine (additive)**: `Engine::go_configure_plan(io, root) -> Result<GoPlan, GoPlanError>`; S10 runs the Go
  step after the onboarding notifications (new notification, `meta.onboarding["go-driver-prompted"]`);
  `gitignore-add` may add `/.openidea/settings.toml`. `fake::FakeIo::remove_project_file`.
- **gd-proto (additive)**: method #47 `model.configure_go` (`Job`, `RootRef` → `WriteReport`, 16 KiB); `ALL` has 51
  methods. A 0.1.1 daemon answers `UnknownMethod`; the plugin then asks to update the daemon. Goldens: only the two
  new files `fixtures/proto/0.1/{requests,replies}/model.configure_go.json` (no existing golden changed).
- **gd-daemon**: `Prepared::rules_go`; `finish_sync` sets `go_driver`, keeps the script current (mode 0755) and
  notifies once (`onboarding["go-driver-prompted"]`, key `go-driver`); `model.apply_ide_settings` also writes the
  script; `model::{write_go_driver, go_after_sync, configure_go}`.
- **plugin**: command `go-configure` (Tools menu), optional capability `process:/bin/chmod`; `apply-ide-settings`
  previews through `model.ide_settings_preview` in daemon mode (was the in-IDE engine's model, which a daemon-mode
  root does not have).
- **Goldens**: `fixtures/ws-multilang/expected/outputBase/{snapshot.json, meta.json, effects.jsonl}` gain the driver,
  the flag and the notification.
