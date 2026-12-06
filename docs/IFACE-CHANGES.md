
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
