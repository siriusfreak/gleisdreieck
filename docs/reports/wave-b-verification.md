## wp1
### verifier
WP1 verdict: **PASS.** I found no defects that needed a fix, so I changed no files. A bug that would be a crash or a hang on real input did not turn up, but there are three low-risk issues listed at the end.

**DoD checks**
- PASS: `scripts/check.sh gd-starlark-syntax` (with `--offline --locked`) is fully green now, including the workspace-wide `cargo fmt --all --check` step that failed for the engineer. Native and wasm32-wasip2 clippy are clean, and tests are 45 passed, 2 ignored (the timing tests).
- PASS: the stub allow-line is gone, there is no `unsafe`, and every public item is documented (`-W missing_docs` gives nothing for this crate).
- PASS: `xtask check-third-party --strict` gives 0 errors and 0 warnings across 314 checked files.
- PASS: `gd-starlark-sema` builds against the new API. I could not check the plugin crate because another package, `gd-bazel-cli`, currently fails to compile ("lifetime may not live long enough"). No code outside this crate uses `BinOp::Pow`, `DictEntry` or `AugAssignStmt` directly.

**Acceptance criteria**
1. PASS: in the five error-free folders, error presence matches hirschgarten's golden files, top-level statement counts match, and the whole tree shape matches.
2. PASS: the recovery inputs report an error wherever hirschgarten does and none where it doesn't, and statement kinds and tree shape match. The two exceptions the engineer explained also hold: untrimmed, `UnexpectedIndent` reports "Unexpected indent".
3. PASS: the 10,000 mutations and the extreme-nesting tests run on a 1 MiB stack. I added 20,000 random inputs built from bracket, quote, keyword, CRLF, BOM and Unicode pieces. On those, every range from every function stayed inside the text and on character boundaries, there was no panic or hang, and selection ranges always contain the caret.
4. PASS: highlights never overlap and use only kind strings that exist in the SDK. Outline symbol kinds and fold kinds are valid SDK names too.
5. PASS: every fold in hirschgarten's folding test data is produced, and `# region` markers pair up within one statement list.
6. PASS: `scripts/perf.sh` measured parse at 2.94 ms against a 20 ms budget, and highlights, outline, folds, build targets and selection at 1.04 ms or less each, against 10 ms. On adversarial inputs up to 1 MB nearly every path stays under 31 ms (native release).

**Spot checks against hirschgarten source** (all faithful): the lexer rules in `Starlark.flex` (numbers, prefixed strings, triple quotes, line continuation), the indent lexer and indent stack (bracket recovery, inconsistent dedent), operator precedence and chained comparison as in `Starlark.bnf`, the `BazelFileType` file-name map, the structure view and `isRuleTarget`, and the folding builder (it also folds parenthesized expressions). I also confirmed the 63 lexer test cases.

**Remaining issues (not fixed)**
- **Nesting limit is lower than reported.** The report says 100 nested levels, but brackets abort at 50 levels and `[{` pairs at 25. Statement blocks abort at 51 and `+`/`.` chains at about 1,000 terms. Past the limit, the rest of the file becomes one "Code is nested too deeply" error. This is fine for real code, but the documented limit should be corrected.
- **Memory on 1 MiB of garbage.** One megabyte of `,` or `:` produces 1M error statements and 1M errors, using about 400 MB native. The wasm sandbox allows 256 MiB, so this could crash the plugin. Realistic large files are fine: a 3 MiB generated `go_repository` file used 44 MB and parsed in 25 ms. A cap on error count, here or in the plugin, would close this.
- **Minor.**
  - `# region` pairing compares every marker with every block, so 20,000 markers with 10,000 defs took 153 ms. Realistic files are unaffected.
  - A UTF-8 BOM at the start of a file gives a "BAD_CHARACTER" error. Bazel likely rejects it too.
  - The value of `b"\xff"` is stored as the character U+00FF, because `StrLit.value` is a `String` and cannot hold raw bytes.

My scratch crate and `/Users/sirius/repos/gleisdreieck/target/verify-wp1` are deleted; nothing was committed.

## wp2
### verifier
WP2/WP2b verdict: **PASS**, except `scripts/check.sh` itself, which fails at the workspace-wide `cargo fmt --all --check` because of other packages' files, not WP2's. When I ran it the failures were in gd-bep (`progress.rs`, `diagnostics.rs`, `junit.rs`, `lcov.rs`) and an unresolved `folding` module in gd-starlark-syntax. That differs from the engineer's report, which blamed gd-engine. Every step scoped to `gd-label` and `gd-index` passes after my fixes.

**Checks (run with `--offline --locked` and target dir `target/verify-wp2`)**
- `cargo fmt -p gd-label -p gd-index --check`: PASS
- clippy native `--all-targets -D warnings`: PASS
- clippy `--target wasm32-wasip2 -D warnings`: PASS
- `cargo test`: PASS, gd-label 26 tests (was 25), gd-index 11 tests plus 1 ignored perf test
- perf (release, `--ignored`): `finish` takes 59 ms for 50k targets against a 200 ms budget; one search takes 6 ms
- No `todo!`, stub allow-line or `unsafe` left in either crate.

**WP2 criteria (all PASS)**
- All 12 HG `ResolveFileTargetToVirtualFileTest` cases, checked against the HG source.
- Parse table has at least 40 cases, including `@@repo//...:all`, `@@rules_java+//...`, `-//x/...`, `:foo`, `sub:x`, `@foo` and spaces.
- External repos resolve via `canonical_to_path` and the output_base fallback; `//x` inside an external repo stays in that repo.
- Unknown `Vfs` answers give `Resolved::Unknown`.
- Glob tests cover `**`, `*`, `?`, excludes, the sub-package cut and directories excluded by default.
- Query-expression goldens cover quoting, includes first, and an error when there are only excludes.

**WP2b criteria (all PASS)**
- Hand-written NDJSON test covers `@@//` normalisation, `location` → BUILD file and line, and `main` / `<name>.py`.
- Merge precedence is tested in both directions; executables follow HG semantics (same-package preference, cap 5); search ranking and serde round trip are tested.
- I also ran `from_query` once on all six recorded `query.ndjson` files (Bazel 7.5, 8.2 and 9.3; ws-minimal and ws-multilang). Labels, kinds, languages, sources, BUILD file and line, deps and the executables per file were all correct. I did not keep this as a test because those fixtures are not committed yet (WP12a).

**Bugs I found and fixed (`crates/gd-label/src/{resolve.rs,glob.rs,lib.rs,tests.rs}`)**
1. An explicit `@//x` or `@@//x` written inside an external repo resolved in that repo. Bazel means the main repo; only `//x` stays local (HG has the same bug).
2. Labels were marked `Unresolved` when repo information simply wasn't available yet. This affected apparent names while the repo mode is `Unknown`, and unmapped external repos while `output_base` is `None`. Editor checks would have flagged every external label at startup. They now give `Unknown`.
3. Target names containing `..` resolved to files outside the package (`//pkg:../BUILD.bazel`). Names with `.` or `..` segments are now `Unresolved`.
4. `parse("@")` and `parse("@@")` were accepted as empty relative labels and resolved to the package's BUILD file; they are now `Invalid`.
5. Glob repeated work through `**`, and it multiplied with each extra `**` segment: `**/**/**/*.kt` over 15 nested directories made 6,584 `list_dir` calls, which risks the 500 ms editor limit. Each state is now visited once, at most 60 calls; a regression test fails without the fix.
- I extended the mutation test to cover `resolve`, `resolve_file` and `try_expand`. These are behaviour changes only; they are documented in the gd-label crate docs and logged in `docs/IFACE-CHANGES.md`.

**Remaining issues (not fixed)**
- `query_expression` escapes `"` and `\` inside quotes, as DESIGN.md §2.4.3 requires. As far as I know, Bazel's query lexer does not support escapes, so a target name containing `"` would break the query. This needs the architect's decision on the design.
- `Label::to_canonical_string` cannot tell `@@//x` from `//x`, because the frozen `Repo` enum has no variant for it. `//x` gets `from_repo`, and so does `@@//x`.
- `executables_for_file` caps the total across all owning targets at 5; HG caps per owner. This matches the design's "≤ 5".
- WP8b's `index_from_graph` must fill `TargetIndex.deps`, as the engineer said.

`target/verify-wp2` and my temporary files have been deleted.

## wp3
### verifier
**WP3 verification: PASS** for every acceptance criterion, after 3 fixes. The whole `scripts/check.sh gd-builtins xtask` still does not go green, because its workspace-wide `cargo fmt --all --check` fails on other packages' files (WP3 is clean). First it failed on `gd-engine/src/engine/tests.rs` missing, later on formatting in `gd-bep/src/diagnostics.rs`. I ran each other step myself in `target/verify-wp3`, which I have since deleted.

| Criterion | Result | Evidence |
|---|---|---|
| fmt | PASS | `cargo fmt -p gd-builtins --check` and `rustfmt --check` on `gen_builtins.rs` |
| clippy native + wasm | PASS | `-p gd-builtins -p xtask --all-targets`, and `--target wasm32-wasip2`, both with `-D warnings` |
| tests | PASS | 18 unit, 11 data, 7 golden and 5 xtask tests |
| Data < 6 MiB | PASS | 815,238 + 215,280 + 406,693 bytes, about 1.4 MiB |
| Every version matches the raw file | PASS | `every_version_round_trips_against_the_raw_files` over 17 versions; stardoc copies are byte-identical. 9.3.0 has 143 functions in its raw file, plus 7 rules_go and 15 rules_kotlin = 165 |
| Fallback: recorded hashes vs PROVENANCE | PASS | `provenance_lists_the_recorded_input_hashes`; `gen-builtins --check` exit 0; `check-third-party` has 0 errors (one warning, in WP1's area) |
| Version table (7.4, 8.3.2, 11.0, None) | PASS | unit test; selection logic matches HG's `BazelBuiltinFunctionProvider` |
| Completion goldens for BUILD, MODULE, .bzl; `glob(["$0"])` | PASS | `tests/goldens/*` |
| Perf ≤ 150 ms | PASS | 8.1 ms on first call (release); BUILD completion 3.0 ms |
| Heap ≤ 40 MB | PASS | Measured with `/usr/bin/time -l`: about 6.1 MB peak against a 1.2 MB empty baseline, so about 5 MB for 9.3.0. This replaces the engineer's estimate-only check. |
| Stub allow-line removed; no `unsafe`, `todo!` or unwraps in library code | PASS | grep |

The code matches HG in environment filtering, statement versus expression filtering, insert rules for function names and arguments, alias handling, provider order, synthetic `load`, and the exact file-name map (`*.MODULE.bazel` → Module, as the design and WP1 say). The data has no duplicate names, so HG's last-one-wins in `all()` makes no difference.

**Bugs found and fixed (WP3-owned files only):**
1. **Signature help highlights the wrong parameter.** The host matches a text parameter label to its *first* occurrence in the signature (`OI/crates/ide-host/src/plugins/language_features.rs:398`). This is wrong for about 15 builtins per version, 75 across the data (e.g. `licenses`, `tags=[]`, `local`, `values={}`). I added `complete::param_ranges(&SignatureInfo)`, which finds each label in order, with a unit test and a data test over all versions. It is logged in the WP3 section of `/Users/sirius/repos/gleisdreieck/docs/IFACE-CHANGES.md`, and the `signature()` doc comment now points to it.
2. **Markdown underscores.** Underscores at word boundaries were not escaped, so `__init__.py` (in `py_binary`'s docs) rendered as bold "init". `docs.rs` `escape_md` now escapes `_` only at word boundaries; test added.
3. **Known globals.** Added `CcSharedLibraryInfo`, `DebugPackageInfo`, `FeatureFlagInfo` and `TemplateVariableInfo` to `KNOWN_GLOBAL_VALUES`. They are Bazel global providers missing from the data and the list, so they could have been reported as unknown names.

**Remaining issues (not fixed):**
- The plugin's `signature_help` glue (`plugin/src/editor/starlark.rs`, not yet written) must send `ParameterLabel::Offsets` built from `param_ranges`, converted to UTF-16, not `ParameterLabel::Text`. That is for the integrator / WP11.
- The rules_go and rules_kotlin docs mix Markdown and HTML. Blank lines and `***Note:***` are flattened into one paragraph, and multi-line `<code>` examples become one long inline span. HG renders them as HTML, so this matches HG but reads poorly.
- `scripts/check.sh` fmt step: needs the gd-engine and gd-bep owners to fix their files.

## wp7
### verifier
WP7 verdict: PASS. `gd-bep` meets every acceptance criterion; I found and fixed 2 bugs. `scripts/check.sh gd-bep` itself still fails at its first step, the workspace-wide `cargo fmt --all --check`. When I ran it again at the end, that step tripped on files owned by other packages (`crates/gd-bazel-cli/src/{builders,lib,query_out,tests}.rs`, `tools/xtask/src/gen_flags.rs`), so the script stopped there. An earlier run before my edits got through every step. After the edits I ran each remaining step for `gd-bep` by hand, all with `--offline --locked`:
- `cargo fmt -p gd-bep --check`, `cargo clippy --all-targets -D warnings` and `cargo clippy --target wasm32-wasip2 -D warnings` are clean.
- `cargo test -p gd-bep`: 112 passed, 0 failed.
- `scripts/perf.sh gd-bep`: the 16 MiB event file takes 38 ms; 1 MiB of stderr takes 48 ms in the stream parser.
- `cargo check -p gd-engine` still compiles. No public item from iface-v1 was removed or changed, and the stub allow-line is gone.

**Acceptance criteria:**
- **Recorded event files: PASS.** The 12 WP7 recordings decode fully and give the same events in random chunks. I added `tests/fixtures_recorded.rs`, which does the same for all 32 WP0.5 recordings under `fixtures/recorded` (Bazel 7.5.0, 8.2.0 and 9.3.3): no invalid lines, everything read, last message seen, chunked equals whole, and the model answers are consistent.
- **`output_group_files("intellij-info")`: PASS.** It returns exactly the 8 files on `bep-sync.json`; the hand-written sample covers nested and shared file sets.
- **`test_xml_locations`: PASS.** All 4 locations for 2 shards × 2 runs, and flaky attempts 1–3, match the real Bazel layout.
- **`failure_notes`: PASS.** NO_ANALYZE, NO_BUILD and SKIPPED are skipped, checked on real and hand-written streams against hirschgarten's `BepServer`.
- **Compiler parsers: PASS.** javac, kotlinc, clang, gcc, Go, rustc and scalac match their JSON goldens. I compared the logic line by line with hirschgarten's `CompilerDiagnosticParser` and the other parsers it uses.
- **Console classification: PASS** on the sharded, flaky and FAILED TO BUILD transcripts. **JUnit: PASS** on JUnit4, rules_go, gtest, pytest xunit1 and Bazel's fallback XML. **Mutation tests: PASS**, one each for the event reader and model, JUnit, console, the compiler and Bazel message parsers, and LCOV.
- **Robustness:** I also ran 20,000 random inputs through every parser in a debug build. Nothing panicked, and the stream parser gave the same output however the input was chunked.

**Bugs fixed** (in `crates/gd-bep/src/diagnostics.rs`, with tests in `diagnostics_tests.rs` and `src/tests.rs`):
1. **A failed action could vanish with no report.** `has_compiler_diagnostics` counted diagnostics in generated `bazel-out/…` files, which `parse_compiler_output` then drops (DESIGN §4.3). So when a failed action's only errors were in generated files (for example protobuf output), `failure_notes_with` left out the note and `action_diagnostics` returned nothing. It now ignores paths that are dropped for any root (relative `bazel-out`, `/proc/self/cwd/bazel-out`, `…/execroot/<ws>/bazel-out`), so such actions keep their note with the stderr text.
2. **External-repo diagnostics pointed at a different path than the rest of the plugin uses.** `map_path("external/…")` resolved against the execroot, which only holds symlinks there. `file_path` and the project model (`repo_path`'s fallback to `output_base/external`) use the output base. It now uses the output base when it can be worked out from the execroot, and falls back to the execroot otherwise.

I also removed the empty `tests/data/bazel-stderr` directory.

**Remaining issues** (none block WP7):
- The workspace-wide fmt step in `check.sh` needs the owners of `gd-bazel-cli` and `xtask` to run `cargo fmt` on their crates.
- `failure_notes()` without a reader still always adds a note for a failed action whose stderr is a file. The engine, which doesn't use this yet, should call `failure_notes_with(reader)`.
- TIMEOUT and SKIPPED summary lines are covered only by hand-written lines in the `gd-bep` tests, but WP0.5 recordings for those cases exist (`bep-test-custom-timeout.json`, `bep-test-custom-skipped.json`) and now decode cleanly.
- There is no LCOV file recorded from Bazel; LCOV is tested only on inline samples.
- A trailing line without a newline is taken as soon as it is a complete JSON object. That is correct, because no shorter prefix of an event line is itself valid JSON.

The private target directory `target/verify-wp7` and my scratch files have been deleted.

## wp12a
### verifier
WP12a passes on every criterion. I found one real defect in the recorder and two gaps in its checks, fixed all three, and documented one Bazel 7.5.0 behaviour the engineer had missed. The engineer's claims held up when I re-ran everything.

**Acceptance, re-run by me**
- `scripts/check.sh`: does not apply, because WP12a owns no crate. Instead:
  - `xtask check-third-party --strict`: 314 files verified, 0 errors.
  - `shellcheck` and `--self-test` are clean.
  - FakeIo's `recorded_transcripts_replay` test in gd-engine passes on all 91 transcripts.
- **Size and MANIFEST.md: PASS.** `--check` reports 6 directories, 91 transcripts, 146 info files, 32 BEP files and 2,729,833 bytes (5 MiB is the limit). There are no host-path leaks and every recording directory has a MANIFEST.md.
- **The 8.2.0 recordings are reproducible: PASS.** I re-recorded both workspaces with 8.2.0 into a scratch directory. Every exit code is the same (`03-query`=3, `29-run`=2 and so on) and the file lists match. `query.ndjson`, `info.txt`, `dump_repo_mapping`, `mod_graph.json`, the info files and the run scripts are byte-identical after normalisation.
- **Files cited by the WP6/WP7/WP8b/WP10 acceptance criteria exist: PASS.** I checked every path in the `MANIFEST.md` index, including the gtest, rules_go, pytest-xunit1 and Bazel JUnit XML files. For the TIMEOUT, SKIPPED and FAILED TO BUILD samples I also confirmed the summary lines, and for flaky and sharded runs that the test.xml count matches the BEP.
- **Never recorded with 6.1.0: PASS.** Each directory's `info.txt` release and each BEP's `started.buildToolVersion` match its directory version.
- **Follow-ups in VERIFICATION.md: PASS.**
  - Go with `GO_TEST_WRAP_TESTV=1` shows passing cases in both the text and the XML.
  - The TIMEOUT and SKIPPED samples are recorded.
  - U-19: I re-diffed the multilang query output myself. 7.5.0 and 8.2.0 are identical once `~` is mapped to `+`. On 9.3.3 the 18 targets that load are identical to 8.2.0; the 7 missing ones are all Kotlin and Go.
  - The WP8b duplicate key `(label, 00000f1)` in two output directories is confirmed.
- **The extended `ws-minimal` fixture:** `aspect-smoke.sh` produces 9 info files, all valid JSON. Every required rule kind is present.

**Fixed in `scripts/record-fixtures.sh`**
1. **Host-name replacement could corrupt recordings.** It matched the host name anywhere, even inside longer words, so a short host name would have rewritten unrelated text. It now matches whole words only, like the user-name rule, and the self-test covers this.
2. **`--check` now verifies the Bazel version in each BEP.** It compares each file's `started.buildToolVersion` with the directory version, not just `info.txt`.
3. **`--check` now flags a leaked host name.** Before, it only looked for user names and host paths.

**Documented, not fixed (VERIFICATION.md and the MANIFEST.md index)**
- On Bazel 7.5.0, `mod dump_repo_mapping ""` also lists WORKSPACE repos such as `android_gmaven_r8`. If a batched `mod show_repo` names any of them, the whole call fails with exit 2 and prints nothing. As a result `bazel-7.5.0/*/show_repo-all.txt` is empty. This matters for WP6 and WP11b, whose sync steps send `show_repo` as one batched call.

**Remaining issues**
- The engineer's open issues stand: the 9.3.3 multilang sync fails, and the gcc, rustc and no-`apparentName` samples are still hand-written.
- `DESIGN.md` §6.7 still needs the integrator to add the extra fields and layout changes logged in `docs/IFACE-CHANGES.md`.
- `ws-multilang` has no `MODULE.bazel.lock` because it is gitignored. Re-recording was deterministic anyway.

I deleted my target directory and scratch directories and expunged the output bases I created.

Files changed:
- /Users/sirius/repos/gleisdreieck/scripts/record-fixtures.sh
- /Users/sirius/repos/gleisdreieck/fixtures/recorded/VERIFICATION.md
- /Users/sirius/repos/gleisdreieck/fixtures/recorded/MANIFEST.md

## wp11a
### verifier
**WP11a verification: PASS on every acceptance criterion and on the gd-engine checks. The full `scripts/check.sh gd-engine` still exits 1, only because of formatting in another package.** Its workspace-wide `cargo fmt --all --check` fails on unformatted files in `crates/gd-starlark-syntax/src/**`, which belongs to WP1. I ran the remaining steps scoped to gd-engine: `cargo fmt -p gd-engine --check`, native clippy (all targets), wasm32-wasip2 clippy and `cargo test -p gd-engine` all pass, now with 62 tests. The stub allow-lines are gone and there is no `unsafe`.

**Acceptance (I re-ran each one with FakeIo):**
- At most one Bazel process per root, FIFO — PASS (`one_bazel_process_per_root_fifo`: the per-root peak is 1 and spawns follow the order and timing of the previous exits).
- At most 4 live handles — PASS (`never_more_than_four_live_handles`: 6 roots, peak exactly 4, and the "waiting for a free process slot" status appears).
- Every handle released after exit — PASS (every scenario checks spawned = released, including failures, kills, cancels, poll errors and the exit-39 retry).
- `close_project` kills only that root — PASS (`close_project_kills_only_that_root`).
- 20 MiB lossless output drained in ≤ 10 ticks — PASS (2 ticks; the time-slice test confirms the 200 ms bound).
- Golden JSONL for a trivial `Request::Command` — PASS (`tests/golden/command_trivial.jsonl`). It now also passes with the real gd-bep progress/phase parsers and `TargetIndex::finish`.

**Bugs found and fixed (all in WP11a's own files):**
1. **FakeIo replayed the real recordings with the wrong timing.** It read `after_ms` as time since the spawn, but WP12a records it as the delay since the previous chunk; in every recording the delays add up to `duration_ms`. FakeIo now uses the relative meaning. New test `recorded_transcripts_replay` loads every `fixtures/recorded/bazel-*/*/transcripts` directory, matches each file by its recorded argv, and checks duration, exit code and file writes.
2. **The first job could wipe the saved project record.** If a job started before warm-up or `open_project` had loaded it, it saved an empty record. That erased the last sync, the list of files we wrote, and the onboarding flags. The engine now loads the record before the first job of a root starts. New test: `first_job_without_preload_keeps_the_stored_meta`.
3. **`ProjectState.last_bep_dir` held a file path.** It now holds the directory (the plugin data dir), which is what `gd_runtest::configs::Prefs.bep_dir` expects.
4. **`HostIo::now_ms` was documented as monotonic.** It is saved as the last sync time and compared across sessions, so the doc now says wall-clock milliseconds since the Unix epoch. Only the comment changed, not the signature.
5. Lossless output caps above 128 MiB are now clamped to the host limit, with a test.
6. The notification rate-limit maps now drop entries older than 60 s, so they stay small over a long session, with a test.

`docs/IFACE-CHANGES.md` (the WP11a entry) records items 1, 3 and 4. No frozen signature changed. My target dir is deleted.

**Remaining issues, none fixable inside WP11a:**
- gd-bazel-cli is still a stub. Program choice and the exit-code table therefore use test stand-ins in the engine tests, so the real versions of those two functions are untested.
- Sync, Build and the model requests return "not implemented yet" until WP11b and WP11c replace their arms in `make_job`. `Command { diagnostics: true }` is ignored for now.
- The design is inconsistent about the synced status: §4.1 says "Bazel: synced <age>", §4.6 says "Bazel: synced". The engine follows §4.6 and puts the age in the tooltip. The architect should pick one.
- A tick can hold up to 64 MiB per stream of output text when a lossless run also echoes stdout to the channel. No current job does that, but it is a risk under the 256 MiB memory limit.

Files: `/Users/sirius/repos/gleisdreieck/crates/gd-engine/src/{engine.rs,fake.rs,api.rs,hostio.rs,engine/tests.rs}`, `/Users/sirius/repos/gleisdreieck/docs/IFACE-CHANGES.md`

## wp5
### verifier
WP5: PASS (with my fixes). Every acceptance criterion passes. The literal `scripts/check.sh gd-bazelrc gd-projectview xtask` still stops at its first step, the workspace-wide `cargo fmt --all --check`. That is caused by other packages' missing files (`gd-starlark-sema/src/complete.rs`, `gd-sync/src/aspect/tests.rs`), not WP5, so I ran the remaining steps myself.

**Checks** (`--offline --locked`, target dir `target/verify-wp5`, now deleted)
- fmt (WP5 crates only), clippy native with all targets, and clippy wasm32-wasip2: clean. No `todo!`, no `unsafe`; the stub allow-lines are gone.
- Tests: gd-bazelrc 29+2, gd-projectview 30+2, xtask 12, all passing.
- `gen-flags --check` and `gen-pv-docs --check`: OK. `check-third-party`: 0 errors. The `--strict` run now fails only on WP4's `third_party/hirschgarten/starlark-sema`, which has no PROVENANCE.md yet.
- Perf: flag database loads in 2.1 ms. Mean editor call is 0.67 ms for `.bazelrc` and 0.19 ms for `.bazelproject`, against the 10 ms budget.
- The frozen public API matches `iface-v1`; only additions.

**Acceptance criteria**
- **PASS** — all 48 hirschgarten `testData/projectview` files: the copy is byte-identical. The hand-written expectations were checked with imports both as written and root-relative. Parser trees match all goldens.
- **PASS** — import cycles and outside-root imports. I also probed a two-file cycle and a repeated import: both behave like hirschgarten, which merges the same import twice.
- **PASS** — `derived_patterns` against the §4.3 table, including the error when there are only excludes, includes first, `sub/` turning `.` into `//sub/...`, and excludes without a BUILD file being dropped.
- **PASS** — `edit_directories`. I compared it line by hirschgarten line with the Add/Exclude actions.
- **PASS** — `.bazelrc` parser on all 5 `parser/` goldens. The lexer matches `Bazelrc.flex` rule order and longest-match behaviour.
- **PASS** — flag database: 1032 flags, matching the 1032 `@Option` entries in `KnownFlags.kt`. Type counts, old names (63), abbreviations (7) and expansions (19) all agree. Lookups work for `--nofoo`, `--foo=bar` and old names.
- **PASS** — diagnostics for unknown, no-op, deprecated and old-name flags, with fixes.
- **PASS** — mutation tests for both parsers. I also ran my own 3000-case fuzz per language, calling every editor function at every offset: no panics.

**Bugs found and fixed**
1. **Project-view checks were quadratic.** Every problem rebuilt the list of all top-level blocks. A 20k-item file took 1.36 s for diagnostics and load; it now takes 12 ms. The fix computes this once per file and stores it with each problem (`check.rs`, `edit.rs`).
2. **Code actions over a large selection were quadratic.** Each "Suppress" fix copied and diffed the whole text. With a whole-file range on 20k problems that took 8.6 s; each fix is now a single direct insertion and the call takes 16 ms (`edit.rs`).
3. **`edit_directories(text, ".", true)` added `.` twice** when `directories` was empty or missing. Hirschgarten has the same bug; it now adds one `.`. Tests added.
4. **`.bazelrc` completion offered commands or flags inside comments**, for example after `#` or `build --a # `. It now returns nothing there. Tests added.

**Remaining issues** (not fixed; parity with hirschgarten or documented)
- `ProjectView.directories` holds the raw section and stays empty when the file has none. Hirschgarten's `[.]` default exists only inside `derived_patterns`, so WP8 consumers must apply `.` themselves.
- Like hirschgarten, a quoted flag such as `build "--copt=-O2"` gives a "Command expected" syntax error, although Bazel accepts it.
- The open issues in the engineer's report stand: no file-path completion because `PvContext` has no directory listing, and absolute import paths count as outside the root.

Files changed:
- `/Users/sirius/repos/gleisdreieck/crates/gd-projectview/src/check.rs`
- `/Users/sirius/repos/gleisdreieck/crates/gd-projectview/src/edit.rs`
- `/Users/sirius/repos/gleisdreieck/crates/gd-projectview/src/tests.rs`
- `/Users/sirius/repos/gleisdreieck/crates/gd-bazelrc/src/rc.rs`
- `/Users/sirius/repos/gleisdreieck/crates/gd-bazelrc/src/rc/tests.rs`

## wp6
### verifier
**WP6 (`gd-bazel-cli`) review: PASS on every crate-scoped criterion. `scripts/check.sh gd-bazel-cli` itself still FAILS at its first step, which formats the whole workspace.**

**Checks (run with `--offline --locked` and `target/verify-wp6`, which I deleted afterwards):**
- `scripts/check.sh gd-bazel-cli`: FAIL at `cargo fmt --all --check`. The diffs are all in other packages' files: `gd-bazelrc` (psi.rs, rc/tests.rs, version.rs), `gd-projectview` (check.rs, complete.rs, model.rs, syntax.rs, tests.rs) and `tools/xtask/src/gen_flags.rs`.
- The crate-scoped steps all PASS: `cargo fmt -p gd-bazel-cli --check`, native clippy `--all-targets -D warnings`, wasm32-wasip2 clippy `-D warnings`, and `cargo test -p gd-bazel-cli` (35+1+8+17 = 61 tests). `gd-index` tests also pass against the crate.
- The stub allow-line and every `todo!()` are gone, there is no `unsafe`, `Cargo.toml` dependencies are unchanged, and the API changes are additive and logged in `docs/IFACE-CHANGES.md`.

**Acceptance criteria:**
- **Golden argv:** PASS. `tests/golden/argv.txt` covers every builder: probe and sync with `sync_flags`/`build_flags`, the tag-filter merge from flags or the probe, `--remote_download_regex` only from 7, `toplevel` when the value is `minimal`, `--build_manual_tests`, the 201/250-target pattern-file spill, and `--noblock_for_lock` before `query`.
- **Recorded argv:** PASS. The builders reproduce the recorded argv of all 6 recordings, and the sweep over `fixtures/recorded` also passes.
- **`status_of` table:** PASS. It covers 3 for test/coverage vs other commands, 9, 39, 36/37/38/45, and None or negative codes.
- **Info/semantics:** PASS on the recorded 7.5.0, 8.2.0 and 9.3.3 outputs. The version texts, defaults and autoload stripping match HG's `BazelInfo.kt` and `BazelInfoResolver.kt` line by line.
- **`bazel mod` parsers:** PASS for the `dump_repo_mapping` zip, `show_repo` text (7.5/8.2/9.x builtin stanza) and JSON, and mod graph direct deps without `apparentName`.
- **Query lines:** PASS on the WP0.5 shape; `$`-attributes are ignored. Mutation tests cover every parser.
- **Real Bazel 8.2.0 (my own run on a scratch copy of `ws-minimal`):**
  - The probe with `sync_flags` and the sync-build flag set (including `--target_pattern_file` with an exclude, and `toplevel`) both exit 0.
  - `--noblock_for_lock query` exits 0.
  - BEP `cmdLine` lists `--remote_download_minimal` and then `--remote_download_outputs=minimal`; `parse_effective_options` handles both.
  - I suspected TRISTATE attributes would parse wrongly. They don't: Bazel also emits `intValue` (-1, 0 or 1), which the parser reads.
  - The scratch output base is expunged and removed.

**Code review:** I compared the code with HG's `BazelBspAspectsManager`, `ModuleResolver`/`ModuleOutputParser`, `BazelExternalRulesetsQuery` and `BazelStatus`. I found no correctness bugs. Parsers are total, with no slicing or unwraps, and their output is bounded by the input.

**Fixed (in my package's files):**
- A broken rustdoc link in `crates/gd-bazel-cli/src/builders.rs` (``[`Invocation::spill_targets`]`` now points to `Targets::spill`).
- The undocumented fields of the public `ShowRepo` variants in `crates/gd-bazel-cli/src/mod_out.rs`.
- After both edits, fmt, both clippy runs, the tests and rustdoc are clean.

**Remaining issues (not fixed):**
1. `check.sh` stays red until the other packages run `cargo fmt -p` on their own crates.
2. `sync_build` and `build` do not switch to a pattern file by themselves, because the frozen signatures take no file path. Callers must use `Targets::spill`; otherwise 201–~240 inline targets are passed through. The engine design always uses `--target_pattern_file`, so this is a contract note for WP11.
3. The sync-build tag filter sits before `build_flags`, as the §4.2.3 order requires. A `--config=X` in `build_flags` that sets `--build_tag_filters` through `.bazelrc` therefore still overrides `-no-ide`. HG has the same gap.
4. `validate` does not reject NUL bytes in arguments; `CliError` has no variant for it.
5. `status_of(Some(3), Cmd::Run)` returns `QueryPartial`, so a run program's own exit 3 counts as usable.
6. The `aquery_cpp_compile` argv is a placeholder until A24.

## wp4
### verifier
WP4 verdict: PASS on all seven acceptance criteria and on the definition of done, except that `scripts/check.sh gd-starlark-sema` still exits 1. It fails only at its workspace-wide `cargo fmt --all --check`, on other packages' files (`gd-sync/src/{graph,info,paths,reduce,...}`, `gd-runtest/tests/zz_probe.rs`); none of the diffs are in `gd-starlark-sema`. I ran the remaining steps for the crate myself, before and after my fixes: `cargo fmt -p` is clean, clippy is clean natively (all targets) and on wasm32-wasip2 with `-D warnings`, and all tests pass. The stub allow-line is gone, there is no `unsafe`, check-third-party reports 0 errors and 0 warnings, and IFACE-CHANGES and DESIGN §2.4.5 match the code.

**Criteria**
1. Inspections: PASS. `tests/inspection_matrix.rs` asserts at least 3 positive and 2 negative cases per code. Running HG's test data through `hg_inspections` passes 19/19.
2. Call validation: PASS. I compared `calls.rs` with HG's `validateAgainstSignature`, `validateOrder` and `validateEnvironment`; the port is faithful.
3. Definition: PASS. `tests/navigation.rs` covers all 11 HG `ResolveFileTargetToVirtualFileTest` label forms and the `ExternalRepoResolveTest` scenarios. The HG scope test runs at least 65 cases.
4. Unknown `World` answers: PASS (a dedicated test, plus an empty-builtins test).
5. Completion goldens: PASS. The six files under `fixtures/editor/starlark-sema/completion/` include a rule's `name = "$0"`.
6. Perf: PASS. `scripts/perf.sh` in release: slowest is 2.36 ms (`.bzl` diagnostics) against a 10 ms budget.
7. Mutation test: PASS. 2,000 mutated inputs on a 1 MiB stack, no panic. My own extra probes also passed: deep targets nested 3,000 deep (parens, lists, tuples, for-loop and comprehension targets, nested tuple dict keys, augmented assignment, star) and realistic BUILD, `.bzl`, MODULE.bazel and WORKSPACE files with real 8.2.0 builtins, which gave no false-positive diagnostics.

**Bugs found and fixed** (all in `crates/gd-starlark-sema/`)
- **Quadratic duplicate-dict-key check** (`src/diag.rs`): every key was compared with every earlier key. On a 20,000-entry generated dict this took 723 ms native release, which is over the 500 ms editor limit even before wasm slowdown. Keys are now hashed in a canonical form (`1 == 1.0`, `-0.0 == 0`), which brings it to about 10 ms. Regression tests were added in `tests/inspection_matrix.rs`.
- **Per-literal tree walks in whole-file scans** (`src/util.rs`, `src/nav.rs`, `src/index.rs`, `src/rename.rs`): `document_links` and `index_edges` re-walked the tree from the top for every string literal, and call validation used linear statement scans. A new one-pass `arg_string_contexts`, binary-search statement lookups and hash sets replace them. At 20,000 lines, diagnostics went from 32 to 9 ms, `code_actions` from 32 to 9 ms, and `document_links` from 94 to 20 ms.
- **Wrong index key in external-repo files** (`src/index.rs`): `@//x` and `@@//x` were keyed to the file's own repository instead of the main one. A unit test was added.
- **Doc comment** on `SemKind::BuildCallee` (`src/lib.rs`): it claimed WORKSPACE files; HG covers BUILD and MODULE only.

My probe test file is deleted and `target/verify-wp4` is removed.

**Remaining issues** (not fixed)
- The `check.sh` fmt failure above belongs to other packages.
- The engineer's stated open items still stand: typed Starlark and the "Later" inspections are not implemented, and the mutation test takes about 25–32 s in debug.
- Minor: `index_edges` also keys strings like `copts = ["-O2"]` or `tags = ["manual"]` as labels. This produces junk keys but no wrong navigation.
- Minor: per-pattern empty-glob warnings are only checked for include patterns. HG also warns on exclude patterns, which looks like an HG bug, but the engineer's notes don't mention this difference.
- With the default `file_label` (`None`), index edges and cross-file target renames are not produced; this is documented, and the plugin work (13a-1) has to implement it.

## wp8a
### verifier
WP8a is a partial pass. The code is correct against IA and HG apart from one bug in a helper tool, which I fixed. One acceptance item, the `parse_json` part of A1, cannot run until WP8b implements `parse_json` (it is still a `todo!()` stub). `scripts/check.sh gd-sync` itself fails, at its workspace-wide `cargo fmt --all --check` step. The failing files belong to another package (`gd-starlark-sema/tests/common/mod.rs` and `tests/hg_references.rs`), not WP8a.

**Criteria (all re-run in `target/verify-wp8a`, which I deleted afterwards)**

| Criterion | Result | Evidence |
|---|---|---|
| fmt for gd-sync | PASS | `cargo fmt -p gd-sync --check` is clean |
| Native clippy, `--all-targets -D warnings` | PASS | |
| wasm32-wasip2 clippy | PASS | |
| `cargo test -p gd-sync` | PASS | 38 tests pass |
| Stub allow-line, `todo!`, `unsafe` | PASS | none left in `aspect.rs` / `rulesets.rs`; no new dependencies (`regex-lite` was already declared) |
| Goldens for the three §2.4.10 configs | PASS | each golden also checks the paths, the header, that every load stays inside the allowed repos, and that output is deterministic; Bazel 7.5 golden has no `@protobuf//bazel` load |
| Load-rewrite table | PASS | each case cites an IA `loads.kt`/`transformers.kt`/`deploy.kt` line; I compared parse/write, the six transformers and their order, `config.kt` and the module tables against IA @7a2dc9bd |
| Rule-set table | PASS | protobuf 21 is dropped on Bazel 8 and builtin on 7.5; `io_bazel_rules_go` is matched by URL; the rule-set definitions match the HG providers line by line; the recorded 7.5.0/8.2.0/9.3.3 test runs all three versions rather than skipping |
| A1 live, `materialize()` + Bazel 8.2.0 on ws-minimal | PASS | 9 info files, all valid JSON; the second run wrote 0 files; with `--drop-no-ide --attr-aspects` 8 files. Extra runs: ws-multilang with five rule sets gave 60 valid files; Bazel 7.5.0 with builtin JAVA/PYTHON/PROTO/CC gave 9 |
| A1 live, every info file parses with `info::parse_json` | FAIL (blocked) | `--parse-check` panics in `info.rs:243` (`todo!()`); the script correctly exits 1 |

**Bug found and fixed**
- In `crates/gd-sync/examples/materialize_aspect.rs`, the cleanup of stale files took its root from the raw `--dir` value. With `--dir ""` (which `materialize` treats as `.bazelbsp`), it deleted files under the user's own `<ws>/{common,intellij,modules,config}`. It now takes the root from `materialize()`'s own output and never uses the workspace root. I checked that a decoy `common/user.txt` survives and a stale `.bazelbsp/modules/stale.bzl` is still removed.

**Doc fixes in the WP8a entry of `docs/IFACE-CHANGES.md`**
- **`AspectConfig::os`:** the entry told the engine to use `java_os_name(std::env::consts::OS)`. In the wasm plugin that value is `wasi`. The aspect's `common/actions.bzl` switches to `cmd.exe` actions when the OS starts with "windows", so on a Windows host this would pick the wrong actions. The note now says the engine has to work out the host OS itself; the OpenIDEA SDK has no call that returns it.
- **Bazel 7 with both bzlmod and WORKSPACE enabled:** HG combines both lists of rule-set names. I added a note to pass the `mod graph` direct deps followed by `workspace_deps(..)`; `detect` handles that mix correctly.

**Remaining issues (not fixed)**
1. The `parse_json` part of A1 needs a re-run of `scripts/aspect-smoke.sh --parse-check` once WP8b lands.
2. Workspace fmt in `gd-starlark-sema` tests, owned by another package.
3. `repos_to_show` only looks up direct deps whose names are known rule sets; HG looks up every name. A renamed fork hosted at a rule-set URL is therefore not detected by URL. The design allows this.
4. DESIGN §7 says generated files have our header "followed by the original header". IA's rewrite moves the `load()` lines above the license block, so the order is our header, then the loads, then the original header. The license text is kept, so I left it.
5. `record-fixtures.sh` (WP12a) still describes the aspect as hand-materialised in its comments.

## wp8b
### verifier
WP8b verdict: **FAIL**, on one criterion only. The 50k-target memory run peaks at 182.2 MiB against the 128 MiB budget in DESIGN §2.4.10. That needs an architect decision. Every other criterion passes. I found no real bugs in the WP8b logic; the only fix I made was missing docs.

**Criteria** (all with `--offline --locked`):
- **`scripts/check.sh gd-sync`: FAIL, not because of gd-sync.** It stops at the workspace-wide `cargo fmt --all --check`. First run: `plugin/src/world/tests.rs` does not exist. Later run: formatting diffs in `plugin/src/buildindex.rs` (WP13). I ran the remaining steps by hand:
  - `cargo fmt -p gd-sync --check`: pass.
  - Native clippy `--all-targets -D warnings`: pass.
  - wasm32-wasip2 clippy: pass.
  - `cargo test -p gd-sync`: 91 unit tests, plus memory 1, recorded_sync 3 and reduce_golden 6, all pass.
  - `gd-engine`, `gd-model-writers` and `gd-cli` still compile.
- **`imported` BFS:** PASS. Unit tests cover depth 0/1/n/−1, exported deps, `Roots::Bep`, cycles and shortest depth. I compared it line by line with HG `findAllTargetsAtDepth`: same compile and exported predicate, and all dep kinds when depth < 0. The alias-root linking matches HG BAZEL-3048.
- **`reduce` goldens:** PASS for Java, Kotlin, Python, Go, C++ and generic targets, from recorded 8.2.0 infos.
- **`parse_json`:** PASS for absent fields, enum value 0, one label in two configurations, and nulls.
- **Mutation tests:** PASS for JSON, textproto and snapshot shards. I also probed 100k-deep nesting in JSON and textproto: it returns an error, no panic.
- **Shard round trip at 1 MiB:** PASS.
- **Re-run against `fixtures/recorded`:** PASS (recorded_sync, at least 140 infos, pipeline on 5 recordings).
- **Perf** (budget 200 ms each, `perf.sh` asserts 3×): PASS.
  - At load average 22: `TargetGraph::new` 273 ms, `index_from_graph` 272 ms. Both are over the nominal budget but under the 600 ms the script asserts.
  - Re-run at load 7: `TargetGraph::new` 60 ms, `imported` 21 ms, `index_from_graph` 132–138 ms, `TargetIndex::finish` 86–94 ms, `next_shard` 13 ms, 300 infos per tick 5 ms.
- **Memory (≤ 128 MiB for 50k targets): FAIL.** Measured: summaries 88 MiB, plus graph and imported set up to 99.4 MiB, plus 81.3 MiB held by the `gd_index::TargetIndex`, for a 182.2 MiB peak. The peak comes from the graph and the index being alive together, which the S8b order (index, then model) requires. Getting under budget inside gd-sync would mean changing frozen types (jar and path representation, used by WP8c), so I did not attempt it. Note that `tests/memory.rs` passes only because it checks the gd-sync part against 128 MiB and the combined total against 200 MiB.

**Review:** I checked paths against HG `BazelPathsResolver`, `executables_for` against HG `ExecutableTargetsComputer`, `shard` against HG `shardTargetsToBatches`, and textproto's repeated-field list against IA `ide_info.proto`/`common.proto` at 7a2dc9bd (identical, no name collisions). I also checked the in-place stable sort, the CSR edges, the snapshot merge and shard limits, and the `wasm` build. There is no `unsafe` and no stub allow-line in library code.

**Fixed:** `crates/gd-sync/src/info.rs` was missing docs on 95 public fields and constants of the proto mirror, which breaks the "public items documented" rule. I added one-line docs; `-W missing_docs` is now clean for WP8b's modules, and all checks above were re-run green.

**Remaining issues:**
1. **Memory budget:** architect decision needed — a more compact `TargetIndex` (WP2b) or a new budget. Not yet measured: the model step (WP8c is still a stub) and the quick-sync index the engine holds during S8b, both of which push the peak higher.
2. **`unknown_repos`** looks at dependency labels too, where HG only looks at target labels. That means extra `show_repo` names but no wrong result.
3. **`unknown_repos` also skips repos already in `canonical_to_path`.** If the engine (WP11) fills `canonical_to_path` for every repo, as HG's `canonicalRepoNameToPath` does, local modules would never be discovered. WP11 needs to follow the contract logged in `IFACE-CHANGES.md`.
4. **`scope::file_kind`** ignores any top-level directory starting with `bazel-`, so a real package named that way would be missed. Minor.
5. **Workspace fmt failure** in `plugin/src` belongs to WP13.

The private target dir `target/verify-wp8b` and my scratch files are deleted.

## wp10
### verifier
**WP10 verification (gd-runtest): PASS overall, after fixing 3 bugs.** `scripts/check.sh gd-runtest` still fails, but only at its first step: `cargo fmt --all --check` finds unformatted files in other packages' crates. Every one is in gd-sync (`graph.rs`, `info.rs`, `reduce.rs`, `scope.rs`, `snapshot.rs`, their `tests.rs`, and `tests/*`). The engineer blamed a missing `graph/tests.rs`; that file now exists, so the cause has moved, but it is still not this crate. I ran the remaining steps by hand with `--offline --locked` and `target/verify-wp10`, which I have since deleted:

- `cargo fmt -p gd-runtest --check`: OK.
- clippy native `--all-targets -D warnings`: OK.
- clippy wasm32-wasip2 `-D warnings`: OK.
- `cargo test -p gd-runtest`: 69 passed, 2 `perf_` ignored. The perf tests also pass in release (worst chunk 0.7 ms against a 50 ms budget; scans 2.4 ms against 10 ms).
- `cargo check -p gd-engine`: OK.
- No stub allow-line, `todo!` or `unsafe`; dependencies unchanged.

**Acceptance criteria:**
- **IDs** (10,000 `Lcg` labels): PASS.
- **Scanner goldens** for Java, Kotlin, Go, Python and gtest: PASS.
- **`filter_candidates`** (glob → one target; py_binary `Main` only in the main file): PASS.
- **Filter formats** plus the two corrections: PASS. I checked them against the hirschgarten sources (JVM `A.b$`, gtest `*/S.N/*` and the other forms, Go per-level anchors).
- **Debug argv golden** (no `--test_output=all`, no `--java_debug`): PASS.
- **Recorded transcripts:** PASS. 16 variants, sharded, flaky and so on, with and without test.xml, fed whole or in chunks.
- **U-15 caveats** (Java cases only from XML, generic XML never replaces text cases, flaky attempts numbered, `GO_TEST_WRAP_TESTV`): PASS.
- **`select_tests`** for JVM, Go, Python and gtest: PASS.
- **Script parser:** PASS. It matches `ExecutableInfo.kt` line by line.
- **Live check:** I ran the exported test argv and the debug flags with real Bazel 8.2.0 on a scratch copy of ws-minimal (`--test_output=errors`, sharded). Bazel accepted the flags and the parsed tree was correct. I expunged that output base afterwards.

**Bugs found and fixed:**
1. **Kotlin scanner** (`src/detect/jvm.rs`): `companion object {` and `object {` skipped the `{`, so the scanner lost track of brace depth and closed the enclosing class too early. Any later nested test class then got the wrong name (`com.x.N` instead of `com.x.A$N`), which breaks gutter target matching. Regression test added in `src/tests.rs`.
2. **Time and size limits in `src/testtree.rs`:** with `--test_output=errors`/`summary` or a debug run, all summary lines arrive in one chunk, and each read a test.xml of up to 1 MiB in the same call. I measured 20 targets: 428 ms native and about 12 MB of events in one call. That breaks the host's 4 MiB event limit (the whole run falls back to built-in parsing) and, in wasm, likely the 500 ms hard limit, whose trap kills Bazel. Now each call reads only about 512 KiB of XML and produces about 1.5 MiB of events. Further reads wait in a queue for the next call, target statuses are never delayed, and a delayed generic XML still adds its message to the failed target. Two tests added in `tests/testtree.rs`, and a note for 13b appended to `docs/IFACE-CHANGES.md`.
3. **Go parser memory** (`src/testtree/text/go.rs`): it holds a whole block until the block ends, with no total limit. Capped at 8 MiB of output and 50,000 tests per block.

**Remaining issues (not fixed):**
- A single 1 MiB test.xml of tiny cases can still produce about 3.2 MB of events in one call. That is under the 4 MiB limit, but close.
- Reads that are still queued when the output stops are lost unless 13b feeds more chunks or calls `finish`.
- `select_tests` for a whole target keeps an earlier `--test_arg=` from the config's base args, which can leave a previous pytest selection in place.
- A unittest rerun uses `module.Class.method` when tests live in an imported module; hirschgarten uses `Class.method`.
- A Kotlin `main` inside an `object` is matched as the `<File>Kt` class.
- A gtest case that crashes mid-run gets no case status; only the target is marked failed.
- The gd-sync fmt failure above belongs to that package's owner.

## wp8c9
### verifier
**Overall: FAIL on the definition of done, because of another package. Every WP8c/WP9 acceptance criterion passes.** I found and fixed 3 bugs in the package's own files; a few runtime questions remain.

**Checks** (`--offline --locked`, private target dir `target/verify-wp8c9`, now deleted)
- **`scripts/check.sh gd-sync gd-model-writers`: FAIL.** It stops at the workspace-wide `cargo fmt --all --check`. The diffs and missing module files are all in other packages: `crates/gd-engine/src/sync/*` and `tests/sync_memory.rs`, and `plugin/src/editor/bazelrc/tests.rs`, which does not exist.
- **The rest, run by hand: PASS.**
  - `cargo fmt -p gd-sync -p gd-model-writers --check` is clean.
  - Clippy native (all targets) and wasm32-wasip2 are clean with `-D warnings`.
  - Tests: gd-sync 130 unit tests plus the integration tests, gd-model-writers 24; all pass.
  - The stub allow-lines are removed, and there is no `todo!` or `unsafe` in library code.
- **`scripts/perf.sh gd-sync gd-model-writers`: PASS.** `perf_model_build` takes 117 ms for 50,000 targets (budget 200 ms), and every WP8b perf test passes.

**Acceptance**
- **WP8c, hand-written ws-multilang set: PASS.** It gives the `java` root, a test-only `javatests` root, the nested root excluded from its parent (`app` excludes `src/main/java/`), guava with its source jar, and the Python extra paths. Ambiguous roots resolve from the package map, and by convention with one warning when the map is empty.
- **Real recordings (Bazel 7.5, 8.2, 9.3): PASS.** I dumped the full 8.2 model and checked it by hand: roots `java` and `kotlin`, Maven jars with source jars, the Kotlin jars and standard library, Java level 11, the JDK, Python `site-packages` and interpreter, and the Go import path.
- **WP9: PASS.** The `.project` and `.classpath` output parses back with quick-xml and matches the goldens. All six `settings.toml` cases give the expected text; invalid TOML and conflicting value types return an error and nothing is written. The pyright merge keeps the user's keys, and the mutation test finds no panics.

**Bugs found and fixed**
1. **Source-root nesting was quadratic** (`crates/gd-sync/src/model.rs`). It compared every root with every other root: 20,000 modules with `src/main/java` layouts took 2.3 s natively, with a real risk of hitting the wasm fuel limit. It now walks each path's parent directories instead and takes about 19 ms. I added regression tests for the 20,000-module case and for an excluded directory sitting between two roots.
2. **`.classpath` test roots made the classpath invalid** (`crates/gd-model-writers/src/lib.rs`). Test roots had `output="bazel-ide-out/test"`, inside the default output `bazel-ide-out`. From memory of Eclipse's classpath validator (not checked against its source here), it rejects an output folder nested inside the default one unless every source entry has its own output ("Cannot nest output folder … inside output folder …"). I removed the custom output; test classes now share the default output. Tests and the golden are updated. The `output=` came from the template in `verify-project-model.md` §b, which is marked unverified there.
3. **Kotlin standard library not found under WORKSPACE.** It is now also matched under the WORKSPACE repository name `@@io_bazel_rules_kotlin//…`, with a test.

I also documented that `recommended_settings`' `workspace_name` must be the workspace directory's name (used for the `bazel-<name>` link), not `_main`. All of this is logged in `docs/IFACE-CHANGES.md`; no signatures changed.

**Remaining issues** (none could be settled without running jdtls)
- Whether jdtls copes with the `.project` `bazel-*` filter also hiding its own output folder `bazel-ide-out`.
- Whether jdtls accepts library jars that do not exist yet (U-12).
- Under "Build and Sync" (class jars), Maven jars point to `processed_*.jar`, which may not exist until a build.
- WP11b must call `build_with`, then `rebase_model`, and pass the workspace directory's name to `recommended_settings`.
- When the project root is below the workspace root, `rebase_model` drops a source root that lies above the project root.

Changed files:
- `/Users/sirius/repos/gleisdreieck/crates/gd-sync/src/model.rs`
- `/Users/sirius/repos/gleisdreieck/crates/gd-sync/src/model/tests.rs`
- `/Users/sirius/repos/gleisdreieck/crates/gd-model-writers/src/lib.rs`
- `/Users/sirius/repos/gleisdreieck/crates/gd-model-writers/src/settings.rs`
- `/Users/sirius/repos/gleisdreieck/crates/gd-model-writers/src/tests.rs`
- `/Users/sirius/repos/gleisdreieck/crates/gd-model-writers/tests/data/eclipse/classpath.xml`
- `/Users/sirius/repos/gleisdreieck/docs/IFACE-CHANGES.md`

## wp11b
### verifier
WP11b verdict: FAIL on the memory budget only, which needs an architect decision. Every other acceptance criterion passes, and I fixed three bugs in `sync/**`.

**Checks I ran:** `scripts/check.sh gd-engine` passes. The workspace-wide `cargo fmt --all --check` is clean now, so the engineer's fmt blocker no longer applies. Clippy passes natively with all targets, for wasm32-wasip2, and for wasm with `fake`. `cargo test -p gd-engine`: 121 unit + 1 integration test pass. gd-cli and the plugin still compile, and there is no `unsafe` in the library.

**Acceptance (scenario tests and golden files):**
- PASS: first open without grants (`sync_open_no_grants.jsonl`).
- PASS: first open with grants, quick then full, replaying the recorded Bazel 8.2.0 session. Files are written in commit order: shards, index, runconfigs, meta.
- PASS: exit 1 with info files ends partial; a fatal error keeps the previous snapshot byte for byte.
- PASS: cancel mid-build; the next job after a cancel shows "waiting for another command" with no failure.
- PASS: partial sync merge, interrupted-job recovery, unsupported-version warning (once), project below the workspace root (`//sub/.bazelbsp` aspect label, `//sub/...` patterns).
- PASS: no `project.write`, and `infoSource=auto` without output-base read access, both end query-only with one grant notification.
- PASS: first quick sync before `.bazelbsp/` exists: exit 3 is a success with no diagnostic.
- Bazel flags match §4.2.1 and §4.2.3.
- **FAIL: memory.** `scripts/perf.sh gd-engine` peaks at **249.5 MiB** against the 128 MiB budget, and 112 MiB is still held after the sync.
  - The test only fails above 272 MiB, which is why it reports "ok".
  - Peak is during S8b: summaries (~95 MiB) + aspect index (~85 MiB) + the query index kept as JSON (~30 MiB). The query index (~77 MiB) also stays in memory through all of S8.
  - About 20 MiB is the test host holding the build event file (BEP) text in memory; a real host keeps it on disk.

**Bugs found and fixed (all in `crates/gd-engine/src/sync/`):**
1. `job.rs` `build_done`: a sync build that exited 0 with an unreadable BEP, or one without a `finished` event, saved an empty snapshot marked Complete. That replaced the previous snapshot, and the next re-open would not resync. It now fails and keeps the previous sync. New test: `unreadable_bep_keeps_previous_snapshot`.
2. `job.rs` S2: full syncs reused `bazel info` for the whole session. After a `.bazelversion` change the aspect was generated and meta recorded for the wrong release. hirschgarten runs `bazel info` on every sync (`ProjectSyncTask.kt:328`). A full sync now re-runs it unless the last one is under 60 s old, so first open still runs it once. Quick and partial syncs still reuse it. I added `SyncSession::info_at_ms` and updated four tests plus `sync_fatal.jsonl`.
3. `diags.rs` S11: up to 64 action stderr files of up to 16 MiB each could be held in memory at once. The total is now capped at 8 MiB; beyond that it uses the stderr stream diagnostics. New test added.
4. Minor, `job.rs` `os_of`: the OS was guessed from the output-base path, so macOS with `--output_user_root=/tmp/...` (the e2e setup) was reported as linux. It now reads the platform from the `bazel-bin` path. Unit test added.

I appended these changes under WP11b in `docs/IFACE-CHANGES.md`. The private target directory is deleted.

**Remaining issues:**
- **Memory budget:** your call, same as the WP8b finding. One cheaper step: re-read `index-<h>.json` from disk instead of keeping the query index as JSON in memory (~−30 MiB). It still would not reach 128 MiB.
- **Untested in a real host:** the model step uses a test stand-in until WP8c lands. S10 (language-server files) is not connected yet; that is WP11c's job.
- **Deviations reported by the engineer, which I confirm:**
  - no `FileNotes` from syncs;
  - no "Open .bazelignore" notification action;
  - the buildifier formatter hint shows once per project instead of once per install;
  - the 20 000+ target index parking means editor lookups see an empty index for a few ticks.
- **Tick length:** the S8b index and S9 index-merge steps cannot be split across ticks; each takes 140–190 ms natively. Run under wasm they may exceed the ~200 ms tick target (CPU time, not the fuel limit).
- **Process:** WP11b edited WP11a-owned files (`engine.rs` sync arms, `engine/tests.rs`). The changes are crate-internal and logged; I did not change them.
- **WP11c follow-ups:** clear the session's `bazel info` when `MODULE.bazel`, `WORKSPACE` or `.bazelversion` change; use `in_build_window` to ignore BUILD-file changes during a sync.

## wp11c
### verifier
**WP11c verification: PASS overall.** I found and fixed 5 bugs in the package's own files. `scripts/check.sh gd-engine` was green before my fixes (175 tests plus the integration test) and is green after them (179 tests plus the integration test). The wasm32 clippy with `--features fake` passes, and gd-cli and the plugin (wasm32) still compile.

**Criteria**
- **BUILD change, `autoSync=notify` and `partial`**: PASS. Covered by `changes::tests::build_change_with_notify_marks_out_of_date` and `..._partial_is_debounced_and_coalesced` (2 s debounce, coalesced, ignored between S3 and S9).
- **Compiler errors replaced on the next build**: PASS. The recorded 8.2.0 broken build puts javac, kotlinc, clang and go errors on the right lines (golden `build_compiler_errors.jsonl`), live updates replace the set, and the next build clears it.
- **Failure notes as diagnostics**: PASS, after fix 1 below.
- **Exit 39 retried once**: PASS. The same command runs again; a second 39 gives an error with [Retry] and [Show log].
- **Model-write ownership (ours / user / absent)**: PASS, after fix 2 below.
- **Live Bazel 8.2.0 on a scratch copy of ws-minimal**: PASS. The §4.3 command line and a pattern file with a `-//tests/...` line exit 0. A failing build of `//broken:fails` exits 1 and the error points at `BUILD.bazel:5:8`, the rule-call line, while the `name` line is 6. I expunged and deleted the scratch copy.

**Bugs found and fixed**
1. **Failure notes landed on the rule-call line, not the `name` line §4.3 requires.** `build.rs` now has `name_line()`, which finds `name = "x"` after the call line, or anywhere in the package's BUILD file for targets the index doesn't know. It falls back to the call line, and reads at most 32 BUILD files per build. New test: `failure_notes_use_the_name_line`.
2. **The explicit merge could silently lose user settings.** "Regenerate" recorded the hash of a merged user `pyrightconfig.json`, so the next automatic sync treated it as ours and rewrote it, dropping keys like `typeCheckingMode`. A merged file now stays user-owned (`model_write.rs`), and the test asserts this.
3. **Edits to the default project view were ignored.** The default view lives at `.bazelbsp/.bazelproject`, and everything under `.bazelbsp/` was ignored. Imports whose names don't end in `.bazelproject` were also missed. `changes::classify` now uses the loaded view's files and the `projectViewFile` setting. The sync creating the default file (text still equal to the template) is not counted as a change. New test: `default_view_and_imports_are_project_view_files`.
4. **Run configs could lose flags after a restart.** When the session had no view or `bazel info` yet, the refresh (after a settings change or an MRU update) dropped the project-view `build_flags` and the version-gated `--remote_download_regex` flags. `runconfigs::refresh` now loads the view read-only and falls back to the Bazel release recorded by the last sync. New test.
5. **Deleting a BUILD file with `autoSync=partial` would have started a failing partial sync.** It queued a partial sync of a package that no longer exists, which ends in "sync failed". A deleted BUILD file now only marks the project out of date. New test: `deleted_build_files_mark_out_of_date`.

Files changed: `crates/gd-engine/src/{build.rs,changes.rs,runconfigs.rs,model_write.rs}` and `crates/gd-engine/src/{build,changes,model_write}/tests.rs`. No API or dependency changes.

**Remaining issues (not fixed)**
- These are still open from the engineer's report:
  - There is no effect for clearing an output channel or for the jdtls `java/projectConfigurationUpdate` nudge; both are left to 13c.
  - `FileNotes` list every uncovered file, so the plugin has to filter them to open editors.
  - The comment in `engine/command.rs` is out of date; that file belongs to WP11a.
  - The 249.5 MiB perf peak is still WP11b's issue; I did not re-run `scripts/perf.sh`.
- `build::build_location` duplicates `sync/diags.rs::build_location` (WP11b), and the sync's S11 warnings still use the rule-call line rather than the `name` line.
- After "Regenerate", a merged `pyrightconfig.json` triggers the "not updated" notice once per session on later syncs. That is what the ownership rule requires.
- My `cargo fmt -p gd-engine` run touched no other package's files (fmt was already clean). The private target dir has been deleted.

## wp13a1
### verifier
**WP13a-1 verification: PASS overall.** I fixed six defects in the package's own files; a few issues remain, listed below.

**Criteria**
- **Definition of done: PASS.** Before my changes, `scripts/check.sh gleisdreieck` was green (63 tests). After my changes the full script stops at its workspace-wide `cargo fmt --check`. That is because another engineer's `crates/gd-engine/src/sync/` is half-written (`sync/tests.rs` is missing and `job.rs` fails clippy), not because of the plugin. So I ran the same steps for this crate alone, and all are green:
  - `cargo fmt -p gleisdreieck --check`
  - clippy `--no-deps`, native all-targets and wasm32-wasip2, with `-D warnings`
  - `cargo test -p gleisdreieck`: 69 passed
  - There is no `unsafe`, `todo!()` or stub allow-line in the 13a-1 files.
- **Providers on sample documents under 10 ms native release: PASS.** `scripts/perf.sh gleisdreieck` passes. The worst call is document links on the 830-target BUILD at 4.9 ms; on the fixtures every call is under 0.2 ms.
- **Providers before warm-up, without builtins and without panics: PASS.** This is covered by the before-warm-up test and the mutation test, both of which pass.
- **Language TOML: PASS.** It matches the verified snippet in `verify-starlark-plumbing.md` §1.3, minus the language servers.
- **Release wasm size: not re-run.** The build is 13c's criterion and needs `gd-engine` to compile.

**Bugs found and fixed** (in `world.rs`, `world/tests.rs`, `buildindex.rs`, `doccache.rs`)
1. **Provider calls could exceed the 500 ms hard limit, and the file cache had no memory cap.** Files up to 4 MiB were parsed in editor calls: about 85 ms native per file, roughly 0.3–0.4 s in wasm. Two reads per call can go past 500 ms, and that rebuilds the instance and kills all Bazel jobs. The 256-entry cache also had no byte limit. Now:
   - The largest file an editor call reads and parses is 1 MiB.
   - Each call has a byte allowance: 2 MiB for providers, 16 MiB for rename, 0 for the indexer.
   - The parsed-file cache holds at most 16 MiB of text.
2. **Package paths were not escaped in file listings.** The `find_files("<pkg>/**")` pattern used the package path as-is, so a path containing `[ ] { } * ?` could list the wrong files or fail. The new `escape_glob` fixes this.
3. **False `glob-empty` errors on git-ignored directories.** The host's file search skips ignored files, so `glob(["gen/*.h"])` over an ignored `gen/` looked empty. Under Bazel 8's default (`allow_empty` false) that is an error diagnostic. Now, if a pattern's fixed directory exists but nothing under it is listed, the result is "unknown" and no diagnostic is shown.
4. **Deleting `BUILD.bazel` dropped the package even when a plain `BUILD` stayed.** Once the index was complete, the package was then reported as definitely having no BUILD file. Fixed.
5. **Deleting a directory left its packages, markers and `.bzl` files in the index.** The host may report only the directory, so it now forgets everything below it.
6. **Smaller fixes:**
   - Workspace-marker lookups used to scan every marker; they are now a few set lookups.
   - The document cache now uses normalised paths, the same form the world and file-change handling look documents up by.

There are six new or updated tests covering these fixes. I appended a "verifier fixes" note to `docs/IFACE-CHANGES.md`; nothing frozen changed.

**Remaining issues** (not fixed)
- The indexer's first call runs up to four project-wide file searches. That fits the indexer's call limit but goes against §4.7.6's "O(file)" rule.
- An empty glob over ignored files directly in the package directory (no subdirectory in the pattern) can still be reported as empty.
- When the host's signature help gets no active parameter from us, it highlights the first one.
- The known open items stand: duplicate edits with the host's rename (U-4, WP14), index keys depending on the engine knowing the workspace root, 13c still has to call `buildindex::warm`, and `is_loaded_elsewhere` always answers `true`.

I deleted my private target directory `target/verify-wp13a1`.

## wp13a2
### verifier
WP13a-2 verification: PASS, after three fixes. buildifier formatting is still checked only against a mock, so [U-10] remains open.

**Criteria (re-run myself)**
- **Definition of done: PASS.** `CARGO_FLAGS="--offline --locked" scripts/check.sh gleisdreieck` passed fmt, native and wasm32-wasip2 clippy, and 111 tests: the engineer's 109 plus my 2. There is no `unsafe` and no `todo!()`, and the stub allow-lines are gone.
- **buildifier formatting via `on_process`: PASS (mock only).** The command line matches §4.8: `--path=<ws-rel> --type=auto`, run in the project root, with one retry using the type from the file name. Edits are minimal, use UTF-16 columns and never split a CRLF pair. Exit codes and the missing grant are handled as the design says.
- **Providers under 10 ms native release: PASS.** `scripts/perf.sh gleisdreieck`: worst `.bazelrc` call 2.2 ms on fixtures and 7.5 ms on the synthetic 2000-line file; worst `.bazelproject` call 2.2 ms.
- **Providers before warm-up, without panics: PASS.** The tests use a fresh plugin state, and the mutation tests cover all providers on mutated fixtures and odd inputs.
- **Language files: PASS.** `plugin/languages/{bazelrc,bazelproject,bazelversion}.toml` match the verified snippets in `verify-starlark-plumbing.md` §1.3, with no `ui-mode` and no formatter. All providers are wired in `editor/mod.rs` and `exports.rs`.

**Bugs found and fixed (owned files only)**
1. **Wrong version offered in `.bazelversion` completion** (`plugin/src/editor/bazelversion.rs`). The Bazel release of the last sync was always written as `X.Y.Z-<suffix>`.
   - A release candidate came out as `9.0.0-rc2`, but bazelisk only downloads `9.0.0rc2`.
   - A packaged build came out as `8.2.1-homebrew`, which cannot be downloaded at all.
   - Now rc versions have no dash, rolling releases keep `-pre.…`, and other suffixes are dropped. New test: `the_synced_release_is_spelled_the_way_bazelisk_downloads_it`.
2. **Misleading "Grant access" notification** (`plugin/src/editor/format.rs`). Any refusal from the host showed it, including "project is not trusted" in Restricted Mode, where granting access does not help. It also used up the one-time flag, so a real missing grant later went unreported. Now only a refusal naming `process:buildifier` notifies; anything else is just returned. New test in `format/tests.rs`: `another_refusal_is_returned_without_the_grant_notification`.
3. **Slow directory completion on large repos** (`plugin/src/editor/projectview.rs`, `package_labels`). It copied every package of both indexes into a set on each keystroke, which could exceed the 10 ms budget in a monorepo. It now filters by the typed prefix, caps the set while collecting, and avoids per-package allocations in the common case.

**Remaining issues (not fixed)**
- **[U-10] is unverified.** No buildifier is installed here; the retry only triggers when stderr mentions "type" together with "auto" or "usage". Check in WP14.
- **`.bazelproject` import completion scans the project.** It calls `find_files("**/*.bazelproject", 500)` inside a provider. If the host has no project index, that is a full directory walk, which on a huge repo could hit the 500 ms hard limit and kill running Bazel jobs. Caching it would need state outside the frozen state struct.
- **More file checks than §3.3 allows.** Up to 8 existence checks per call, where §3.3 allows 2 for falling back past the BUILD index; the 8 are cheap stat calls used for project-view import paths. Also, files are read in full (up to 16 MiB) before being dropped for exceeding the 1 MiB limit; 13a-1 does the same.
- **Minor gaps.** `--config <name>` with a space instead of `=` is not completed, and `.buildifier.json` lookup when the project root differs from the workspace root is unverified.
- **The engineer's own deviations are acceptable.** The once-only notification flag in a `thread_local`, reading at most 2 imported `.bazelrc` files, and the extra features need no IFACE-CHANGES entry: the new public items are plugin-internal.

The temporary target directory `target/verify-wp13a2` has been deleted.

## wp13b
### verifier
WP13b verdict: **PASS after 3 fixes.** One of them was a critical bug the tests did not catch: every exported `bz-*` run would have failed.

**Checks** (target dir `target/verify-wp13b`, now deleted)
- `scripts/check.sh gleisdreieck`: FAIL at its first step, the workspace-wide `cargo fmt --all --check`. The only diff is in `tools/gd-cli/src/replay_tests.rs`, which is WP12b's file. I ran the other steps by hand:
  - `cargo fmt -p gleisdreieck --check`: OK
  - clippy native (all targets) and clippy wasm32-wasip2: clean
  - `cargo test -p gleisdreieck`: 193 passed, 0 failed (192 before plus my new test)
- No `todo!`, stub allow-lines or `unsafe` left in `run/**` or `ui/**`.

**Acceptance (§5.3, 13b), MockHost tests**
- Export returns only valid ids, nothing without a Bazel program grant, bazelisk when only it is granted: PASS
- `run.prepare` debug and run replies: PASS, but only after fix 1. The old tests faked `typeId:""`.
- Gutters on a BUILD file and a Java test file (one target per class): PASS
- Targets view render, expand and filter; details tabs including the busy message: PASS
- Search: PASS
- Run Anything timer path and fallback path: PASS
- MCP query busy message, both while a job runs and on exit 9: PASS
- Gutter speed: not shown by wall-clock timing. The release `perf_gutters` test FAILED on wall time (worst call 15–177 ms) because the machine was at load average about 40 on 10 cores. Measured by CPU time instead, the whole test process uses 0.06–0.07 s user time for setup plus 10 calls, so each call stays under about 7 ms against the 10 ms budget. Re-run on a quiet machine to confirm.

**Bugs found and fixed** (only in 13b's files)
1. **`plugin/src/run/prepare.rs`, critical.** The host always sends `typeId = "bazel"` (the declared type), including for exported configs matched by `matchConfigPrefix` (`OI/src/features/plugins/views/runConfigForm.tsx:368`). The code used `typeId != "bazel"` to spot exported configs, so every `bz-*` run went down the saved-config path with empty `params` and failed with "no Bazel targets". `run.prepare` also runs for the plugin's own `start_run`, so that path failed too. It now uses `kind` (`"plugin"` means exported). I changed the test snapshots to match what the real host sends.
2. **`plugin/src/run/launch.rs`, functional.** `run-exited` deleted the run record, so rerunning selected tests of an ad-hoc run after it ended returned `None`. Finished runs are now kept (not live, BEP state dropped; `MAX_PENDING` still bounds them). A rerun's `run-started` for a `bz-adhoc-*` config now copies the root, argv and BEP file of the newest run of that config; the BEP path now comes from `--build_event_json_file=`. New test: `ended_adhoc_runs_can_be_rerun_and_reruns_inherit_their_context`.
3. **`plugin/src/ui/mcp.rs`, hardening.** A `bazel_query` expression starting with `-` would have been read by Bazel as an option. It is now refused before Bazel runs; test added.

**Remaining issues (not fixed)**
- The workspace fmt failure in WP12b's file blocks `check.sh`.
- The gutter speed criterion needs re-running on an unloaded machine.
- A run's BEP file is reused between runs. If Bazel fails before rewriting it, the previous run's results can be read again. Low impact.
- The `run-output` diagnostic streams are dropped only on `run-exited`, so they have no cap if exit events are lost.
- 13c's host I/O and `effects::apply` are still stubs. Run Anything `query`, the last launch fallback (a plugin job) and the run-configuration refresh after the recent-targets list changes will not work until 13c wires them. 13c also needs to call `show_status` and `poll_live` and the per-root forget calls (listed under WP13b in `/Users/sirius/repos/gleisdreieck/docs/IFACE-CHANGES.md`).
- Still to check at runtime (WP14): the Run Anything timer path (U-2), whether a run event's id matches the id `start_run` returns, and whether the debugger attaches only once per run.

The working tree also shows the engineer's uncommitted speed fix in `plugin/src/run/gutter.rs` and `plugin/src/run/gutter/tests.rs`. I reviewed it and it is correct, since scan entries come out sorted by line.

## wp13c
### verifier
WP13c verification: **PASS** overall. I found 3 bugs, fixed them in 13c-owned files and added regression tests. The checks below were re-run after the fixes.

**Criteria**
1. **`scripts/check.sh gleisdreieck`**: PASS. fmt, native clippy and wasm32 clippy are clean; 262 tests pass, 5 ignored (259 before my 3 new tests). No WP0 allow-lines or `todo!` left in the 13c files.
2. **Wasm build (acc. 1)**: PASS. `scripts/build-plugin.sh` gives 5,798,853 bytes (5.53 MiB of the 12 MiB budget).
3. **Manifest lint (acc. 2, §6.3)**: PASS, 10 tests.
   - The keybinding check is a verbatim copy of `validate_binding` in `ui_points.rs:397-421`.
   - `plugin/LICENSE` and `plugin/NOTICE` are byte-identical to the root copies (checked with `cmp`).
   - Icons, web page, templates, the 4 MCP schemas and `skills/bazel/SKILL.md` are all present.
   - Every core command declared in `plugin.toml` has a handler.
4. **MockHost tests (acc. 3)**: PASS. I read the tests: the argv assertion compares against what the engine spawns under FakeIo, and "ProjectClosed kills only that root's jobs" really checks per-root handles and timers.
5. **Real manifest parser (acc. 4, optional)**: PASS, contrary to the report. Building a throwaway crate against `_ref/openidea/crates/ide-extension` with a fresh offline lockfile works. The real `Manifest::load` accepts `plugin/`, and the real `validate_when` and `validate_item_id` pass all 15 `when` clauses and 38 ids. The host-side contribution checks (`ide-host`) were not run.
6. **U-5 claim**: confirmed. `process.start` only checks the capability, the program pin and the process count; it has no trust check. The 250 ms minimum timer delay is confirmed in the SDK mock.

**Bugs found and fixed**
1. **`events.rs`, ticks that were never armed**: the fallback re-arm only fired while the engine was `busy`. If a change arrived in another window, a debounced auto partial sync (or the "Build OK" revert) never started. Also, a timer the host dropped left `tick_armed` set forever. Added per-root tracking: ticks that could not be armed are remembered, and a timer more than 15 s overdue counts as lost; the next call from the root's own window re-arms both. Tests: `a_debounced_partial_sync_from_another_window_is_armed_by_the_roots_next_call`, `a_tick_timer_the_host_dropped_is_re_armed_once_overdue`.
2. **`events.rs` and `state.rs`, warm-up could stop for good**: `gd.warm`, once re-armed from a window, is dropped when that window's project closes. The builtins then never load for the session. `Warmup` now records when the timer is due, and an overdue one is re-armed from the next window-bound call. Test: `a_warm_up_timer_dropped_with_a_closed_window_is_re_armed_from_another_window`.
3. **`commands.rs`, build log wiped**: starting a second build while a job was running cleared the "Bazel Build" channel, erasing the running job's log. It is now cleared only when nothing is running or queued. The regression check is in `builds_clear_and_reveal_the_build_channel`.

No frozen API changed, so nothing was added to `IFACE-CHANGES.md`. My private target dir is deleted; `plugin/dist/plugin.wasm` was rebuilt (that path is gitignored).

**Remaining issues (not fixed)**
- **13b's `run::launch::arm_tick` / `submit`**: these arm `gd.tick.<h>` without checking that the call comes from the root's window. That breaks the §3.4 rule; it belongs to 13b.
- **Diagnostic columns**: they are not converted to UTF-16, and a diagnostic without a column marks the whole line. The engineer already listed this.
- **Settings change from another window**: a settings change from a window whose project is not adopted overwrites `global_settings` with that window's resolved values. This is minor; every root re-reads its settings when adopted.
- **Adoption while closing**: if a project closes before any other event arrives from its window, the `ProjectClosed` event still adopts it first (`open_project`, possibly a "workspace detected" notice).
- **Still need a running IDE (WP14)**: U-5, U-14, U-24 and U-25.

## wp12b
### verifier
Verdict: WP12b passes. Every acceptance criterion and `scripts/check.sh gd-cli` passed when I ran them myself. I found 5 small bugs in gd-cli and fixed them. All the fixes are in gd-cli's own files and no public API changed.

**Criteria** (`CARGO_FLAGS="--offline --locked"`, my own target dir):

| Criterion | Result | Evidence |
|---|---|---|
| `scripts/check.sh gd-cli` | PASS | Passed before my edits (40 tests) and after them (41). The workspace-wide fmt step the engineer reported as failing passes now. |
| e2e minimal, offline | PASS, 8/8 | `scripts/e2e.sh --offline --versions 7.5.0,9.3.3 minimal`: both syncs, build, runconfigs, testparse, U-6 (server pid unchanged, next build waited 26 s), U-19 on 7.5.0 and 9.3.3. After my fixes the offline run without `--versions` gave 6/6. |
| e2e multilang (127 GB free) | PASS, 4/4 | `scripts/e2e.sh multilang` |
| U-6, U-15, U-19 in `VERIFICATION.md` | PASS | The "WP12b re-confirmations" section has all three, and the U-6 and U-19 results match my live runs. |
| Other checks | PASS | gd-engine 179 tests; `scripts/record-fixtures.sh --check` 0 errors (3.55 MB); the stage-2 replay test passes; a wasm32-wasip2 build stops with "native only" as intended. |

**Bugs fixed**
1. **File search limit** (`hostio.rs`): when the 200,000-entry walk limit was hit, the result was returned without the `limit`/10,000 cap. It is now capped, and a new test covers it.
2. **Unreadable output** (`hostio.rs` `take_text`, `record.rs` `utf8_take`): an invalid byte earlier in a chunk turned a multi-byte character split across chunks into garbage. Both now hold back an incomplete character at the end of a chunk. Tests added.
3. **Killing on release** (`hostio.rs`): releasing a handle that was still running killed only the direct child, which could leave a bazelisk-spawned Bazel client running. It now kills the whole process group, the same way `kill` does.
4. **Setting names** (`session.rs`): `--setting` rejected the documented §3.9 names `writeEclipseFiles`, `writePyrightConfig` and `unsyncedFileNotes`. They are now accepted, the old short names still work, and a test covers it.
5. **`--setting buildOnSync=true` ignored** (`sync.rs`): it was silently overwritten whenever `--build` was absent. `--build` now only adds to it.

**Remaining issues (not fixed)**
- **Cached sharded tests (WP10):** the output has no "(shard i of n)", so shard 1's test.xml is read twice and shard 2's never (`stage2/transcripts/11-test.json`).
- **Skipped test config (WP11c/WP10):** the exported run configuration for `//tests:skipped_test` fails with exit 1 because run configurations lack `--skip_incompatible_explicit_targets`.
- **Offline needs a lockfile:** offline runs depend on the `MODULE.bazel.lock` from the first online run. With `--repository_disable_download`, `bazel mod graph` fails; the sync still completes.
- **Memory budget:** the WP11b result of 249.5 MiB still needs the architect's decision.
- **Minor gd-cli differences from the host, left as is:**
  - The duration normaliser (`normalise::durations`) also swallows words after a duration, up to the next punctuation. Current goldens are not affected.
  - `StdHostIo` does not enforce the host's "only new environment variable names" rule.
  - The file search does not honour `.gitignore`. The host does inside git repos, so it would skip `.bazelbsp/`; the e2e scratch copies are not git repos, so the results are the same.
- Scratch data is still in `/tmp/gd-e2e` and `/tmp/gd-e2e-bazel`; `scripts/e2e.sh --clean` removes it. My target dir `target/verify-wp12b` is deleted.

Files changed:
- `/Users/sirius/repos/gleisdreieck/tools/gd-cli/src/hostio.rs`
- `/Users/sirius/repos/gleisdreieck/tools/gd-cli/src/record.rs`
- `/Users/sirius/repos/gleisdreieck/tools/gd-cli/src/session.rs`
- `/Users/sirius/repos/gleisdreieck/tools/gd-cli/src/sync.rs`