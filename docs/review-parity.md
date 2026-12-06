# Review of DESIGN.md: feature parity and Bazel correctness

Scope: `docs/DESIGN.md` compared with `docs/research/hirschgarten-{sync,run-ui,languages}.md`, the hirschgarten
sources (`_ref/hirschgarten`, HEAD 4ca16fd5) and intellij-aspect (`/tmp/hg-research/intellij-aspect` @7a2dc9bd).
`HG/` = `_ref/hirschgarten/`. Line numbers refer to DESIGN.md unless a file is named.
Severity: **blocker** means an MVP feature hangs or fails outright; **major** means wrong results in common setups;
**minor** means a parity gap or an edge case.

---

1. **[blocker] JVM test debugging hangs: `--java_debug` uses a fixed port, and our `--test_output=all` cancels its streaming.**
   - Evidence: DESIGN.md:1976 and 1060 (tests get `--java_debug`; `javaDebug.port = p` comes from the `javaDebugPort` setting, 1745); DESIGN.md:1958 (every `bz-t-*` config already carries `--test_output=<testOutput>`, default `all`). In `HG/intellij.bazel.projectview/src/org/jetbrains/bazel/languages/bazelrc/flags/KnownFlags.kt:12285-12290`, `--java_debug` expands to `--test_arg=--wrapper_script_flag=--debug --test_output=streamed --test_strategy=exclusive --test_timeout=9999 --nocache_test_results`. Bare `--debug` in the java stub means port **5005**.
   - What goes wrong:
     - Any `javaDebugPort` other than 5005 makes the IDE attach to the wrong port.
     - The config's explicit `--test_output=all` overrides the expansion's `streamed`. The JVM suspends with `suspend=y`, but its "Listening for transport dt_socket" banner sits in `test.log` and is printed only after the test ends. The test therefore never ends: it hangs until the 9999 s timeout.
     - On a sharded test every shard opens the same port.
     - hirschgarten avoids all of this by always using `--script_path` for Debug (hirschgarten-run-ui.md:189-190).
   - Fix (`gd_runtest::argv::debug_patch`):
     - **Tests:** remove every `--test_output=*` from the args. Do not use `--java_debug`. Instead add, before any `--`: `--test_arg=--wrapper_script_flag=--debug=<p> --test_output=streamed --test_strategy=exclusive --test_timeout=9999 --nocache_test_results --test_sharding_strategy=disabled`.
     - **Binaries:** insert `--wrapper_script_flag=--debug=<p>` immediately after `--` (create `--` if it is missing). This is HG `JvmRunHandler.kt:120-130`. A bare `--debug=<p>` works only as the very first program argument.
     - Change the U-8 text to match. Add a golden argv test asserting that `--test_output=all` is absent in debug mode.

2. **[major] Query expressions are built from unquoted target patterns and break on Bazel 8 canonical repo names.**
   - Evidence: DESIGN.md:547 (`query_expression` → `"a + b - c"`) and DESIGN.md:1828 (`kind(rule, <a> + <b> - <c>)`). hirschgarten quotes every pattern: `'"//a/..." + "//b:c" - "//x/..."'` (hirschgarten-sync.md:518).
   - What goes wrong:
     - `+` is the union operator in the query language. An unquoted `@@rules_foo+//...` (Bazel ≥ 8 canonical names), or a target name containing `+`, `=`, `,` and similar, is a syntax error, and the whole quick sync fails.
     - A project view whose first entry is an exclusion produces a leading `- //x/...`, which is also invalid.
   - Fix: `query_expression` emits `"<p1>" + "<p2>" - "<x1>"`. Each pattern is double-quoted, with `"` and `\` escaped. All includes come first and all excludes after them. An empty include set returns `Err`. Add golden tests with `@@rules_java+//...`, `//a:b+c`, and an exclusion listed first.

3. **[major] Rule-set detection never runs `mod show_repo` on the rule-set repositories, so the protobuf minimum version and renamed repos are missed.**
   - Evidence: DESIGN.md:1846 (S5 runs `show_repo` only for "external repos named in `targets`") and DESIGN.md:908 (`detect(…, show_repo)`). In `HG/intellij.bazel.backend/src/org/jetbrains/bazel/server/sync/ProjectResolver.kt:118-145`, hirschgarten runs `mod graph` to find the direct-dep rule sets, then `resolveModules` (`show_repo`) on **every one of them**. `BazelBspAspectsManager.kt:80-117` then matches the http_archive URL against the rule set's host URL and applies `versionMatch` (protobuf ≥ 27, hirschgarten-sync.md:262).
   - What goes wrong:
     - With protobuf < 27 the materialized `proto_info` module loads `@protobuf//bazel/common:*`, which does not exist in that version. The load fails, so the aspect fails and the **whole** sync fails.
     - A direct dep declared with `repo_name = "io_bazel_rules_go"`, or under some other alias, is matched only by URL.
   - Fix: in S5 (bzlmod), run `bazel mod graph --output=json`, take the direct deps (name, apparentName, version), then run `bazel mod show_repo [--output=streamed_jsonproto on ≥ 9] @@<canonical>…` for those that map to a known rule set. Pass the result to `rulesets::detect`. Implement HG `calculateRulesets` exactly: URL-prefix match first (top-level `strip_prefix` only), version gate, then the apparent name, then builtin. Add a WP8 acceptance case: protobuf 21 → PROTO dropped and LEGACY_RULES_PROTO or builtin used, with no `@protobuf//bazel` load in the golden output.

4. **[major] No supported Bazel version range is defined; the design keeps Bazel 6 paths that the rest of the pipeline cannot serve.**
   - Evidence: DESIGN.md:1831 (`Bazel < 7 → label_kind`) and 1829 (`--consistent_labels (≥ 7.1)`). `HG/intellij.bazel.commons/src/org/jetbrains/bazel/commons/BazelInfo.kt:70-74` sets `OLDEST_SUPPORTED_MAJOR = 7` and `MINIMAL_MINOR_VERSION = {7: 5, 8: 2}`, with a `deprecated()` warning. Other version requirements: `mod dump_repo_mapping` needs ≥ 7.1 (hirschgarten-sync.md:228); `--skip_incompatible_explicit_targets` and `--remote_download_regex` need ≥ 7. WP12 notes that only Bazel 6.1.0 is cached locally.
   - Fix:
     - Add to §0.1/Appendix A: supported = 7.5+, 8.2+ and 9.x, as in hirschgarten.
     - When `info.release` is older, show one warning notification that reproduces HG `deprecated()`. Sync still runs, but `BazelStatus::BadCommandLine` maps to the message "Bazel <v> is not supported".
     - Remove the `label_kind` fallback from MVP.
     - State explicitly that e2e must never run on the cached 6.1.0.

5. **[major] A project root below the workspace root breaks project-view semantics: `directories: .` syncs the entire workspace.**
   - Evidence: DESIGN.md:1797 (sub-root support with prefix `//<root rel to ws>/`), DESIGN.md:697 and 948 (`derived_patterns`/`sync_patterns` take no prefix), DESIGN.md:1843 (`.bazelignore` "at the root"). In HG, `directories` are workspace-relative and `.` maps to `//...` (`HG/intellij.bazel.commons/src/org/jetbrains/bazel/languages/projectview/ProjectViewTargets.kt`, `mapDirectoryToTarget`). hirschgarten's project root is always the workspace root.
   - What goes wrong: with the default template, `directories: .` becomes `//...`, which syncs and queries the whole monorepo instead of `//sub/...`. The `.bazelbsp` check reads the wrong `.bazelignore`.
   - Fix:
     - Add `package_prefix: &str` to `derived_patterns`/`sync_patterns` and to `edit_directories`. Project-view paths are project-root-relative: `.` maps to `//<prefix>...`, and `d` maps to `//<prefix>d/...`. Explicit `targets:` labels stay unchanged.
     - Check `.bazelignore` at `info.workspace`. If that file is unreadable because it lies above the root, skip the check and log it.
     - Add a WP8 test for the sub-root config, which already exists as golden config #3.

6. **[major] hirschgarten's JVM entry-point matching for gutters is missing, as is the Python main-file rule.**
   - Evidence: DESIGN.md:2051-2053 (candidates = owning test targets, else `executables_for_file`) and DESIGN.md:966. `HG/java/intellij.bazel.java.core/src/java/ui/gutters/JvmEntryPointMatcher.kt` compares the class under the caret, as a binary name, with each target's `test_class`/`main_class`. When those are unset it uses the class derived the rules_java way (`java_test`/`java_binary`) or the rules_kotlin way (`kt_jvm_test`). Targets that answer YES win; if none does, all are kept. For Python, the `__main__` gutter applies only in the *main file* of a py_binary/py_test (`main` attribute or `<name>.py`, `python/.../run/PythonBazelRunUtils.kt:33-81`).
   - What goes wrong: a common layout has one `java_test` per class, all with `srcs = glob(["*.java"])`. The gutter then offers N targets, and most of them report "No tests found" for the filter. Similarly, every `.py` file of a py_binary gets a Run gutter.
   - Fix:
     - Add `gd_runtest::detect::entry_class_matches(summary, fqcn) -> Option<bool>`: use `test_class`/`main_class` from `TargetSummary`, else derive with rules_java `_java_segments` (`java/`, `javatests/`, `src/main/java/` …) plus the target name. Filter candidates as hirschgarten does.
     - Add `main_file: Option<String>` to `TargetSummary`, from `python_target_info.main`, else `<name>.py`, and restrict the Python `Main` entry to it.
     - The data is already in the index, so this works with API 1.21 and belongs in MVP.

7. **[major] The aquery info source has no root targets, and its query dumps every FileWrite in the transitive closure.**
   - Evidence: DESIGN.md:1870-1878 (`mnemonic("FileWrite", deps(<expr>))`) and DESIGN.md:939 (`TargetGraph::new(infos, roots)` takes its roots from BEP `TargetCompleted`). The aquery route produces no BEP.
   - What goes wrong:
     - `roots` is empty, so `imported(import_depth)` imports nothing, or everything when depth < 0. The model differs from the outputBase route.
     - `FileWrite` also matches runfiles and repo manifests, launcher scripts, param-file-like writes and so on. The 128 MiB stream limit fills with data we discard.
   - Fix:
     - Use the expression `mnemonic("FileWrite", outputs(".*\.intellij-info\.txt", deps(<expr>)))`.
     - For aquery, roots = the rule labels from the quick-sync query restricted to the sync patterns. Make `roots` an explicit argument of the S8 step with two producers (BEP or query).
     - Drop `--output_groups` from the aquery argv; aquery ignores it.

8. **[major] The test.xml location is guessed and is often wrong; remote-cache users never get test.xml.**
   - Evidence: DESIGN.md:2000 reads `<testlogs>/<pkg>/<name>/test.xml`, where testlogs comes from `bazel info bazel-testlogs`, which runs **without** `build_flags` (DESIGN.md:756, hirschgarten-sync.md:119). DESIGN.md:1958 adds no download flags. hirschgarten passes `--remote_download_regex=.*/test\.log --remote_download_regex=.*/test\.xml --remote_download_regex=.*/test\.lcov` to every test run (hirschgarten-run-ui.md:51).
   - What goes wrong:
     - `bazel-testlogs` depends on the configuration. With `-c opt`, `--platforms` or `--config=…` in build_flags or `.bazelrc`, the directory is `bazel-out/<other-cfg>/testlogs`.
     - Sharded tests write `shard_N_of_M/test.xml`, and `--runs_per_test` writes `run_N_of_M/`.
     - External-repo tests live under `external/<repo>/`.
     - Under the default `--remote_download_outputs=toplevel` with a remote cache, cached `test.xml` files are not downloaded.
   - Fix:
     - During a run, read the run's own BEP JSON (`bep-run-<slot>.json`, in plugin-dir, needs no grant) every 2 s, and take `testResult.testActionOutput[name="test.xml"].uri` per (label, shard, run, attempt). Use path guessing only as the fallback.
     - Add the three `--remote_download_regex` flags to test configs on Bazel ≥ 7.
     - Add BEP `TestResult` to the WP10 acceptance tests.

9. **[major] Sync under `--remote_download_outputs=minimal` cannot read info files, and the user's `--build_tag_filters` is silently replaced.**
   - Evidence: DESIGN.md:1867 (the empty-build probe is "omitted in MVP"; `--build_tag_filters` "merges with an existing value from flags"). hirschgarten-sync.md:503 and 511: hirschgarten probes the effective options and forces `--remote_download_outputs=toplevel` when the effective value is `minimal`, and merges `--build_tag_filters=<existing>,-no-ide`.
   - What goes wrong:
     - Without the probe, a `.bazelrc` with `build --remote_download_minimal` means `*.intellij-info.txt` never reach disk. `read_external` fails and every target goes missing ("0 info files → keep previous snapshot").
     - A `.bazelrc` `--build_tag_filters=-integration` is overridden by our command-line `-no-ide`.
   - Fix:
     - Always append `--remote_download_regex=.*\.intellij-info\.txt$` to `sync_build` on Bazel ≥ 7. In WP12, verify that this does not discard the analysis cache.
     - For the tag filters, either run `bazel canonicalize-flags --for_command=build -- <build_flags>` once per session to read the effective `--build_tag_filters` value (cheap, needs no build), or document the override as a known gap.

10. **[minor] Exit code 3 has the wrong name and meaning for build and test.**
    - Evidence: DESIGN.md:785-787 (`PartialSuccess /* 3 */`, usable) and DESIGN.md:1834. In Bazel, 3 means "build OK but tests failed or timed out" for `test`/`coverage`, and "partial success" only for `query --keep_going`. hirschgarten-sync.md:533 maps it to SUCCESS only for sync.
    - Fix:
      - Split the variant into `TestsFailed` (3 for test/coverage) and `QueryPartial` (3 for query). `status_of(code, command)`.
      - The plugin-job test fallback (§4.4.3 step 4) must report 3 as "tests failed".
      - Map 36/37/38/45 to `Fatal`, and 39 (remote cache eviction) to "retry once".

11. **[minor] The Go subtest filter over-matches.**
    - Evidence: DESIGN.md:2053 (`^TestX/sub$`, copied from `HG/golang/.../run/BazelGoRunConfigurationProducer.kt:63`).
    - What goes wrong: `-test.run` splits on unbracketed `/` and matches each level separately. `^TestX/sub$` therefore becomes `^TestX` (which also matches `TestXY`) and `sub$` (which matches `foo_sub`). Go also rewrites spaces in subtest names to `_`.
    - Fix: anchor each level as `^TestX$/^sub$`, escape each level, and replace spaces with `_`. Rerun uses `^A$|^B$` for top-level tests and `^A$/^s$` for subtests.

12. **[minor] gtest filters for parameterized and typed tests are wrong.**
    - Evidence: DESIGN.md:2050-2053 scans `TEST_P` and emits `Suite.Name`. `HG/clion/intellij.bazel.clion.test.google/src/GoogleTestSupport.kt:47-53` uses CIDR's `pattern` per element, which includes the wildcards.
    - Fix: use `*/Suite.Name/*` for `TEST_P`, `Suite/*.Name` for `TYPED_TEST`, and `*/Suite/*.Name` for `TYPED_TEST_P`. Join with `:`.

13. **[minor] The quick-sync query is unfiltered, heavy, and returns labels in a non-canonical form.**
    - Evidence: DESIGN.md:1827-1833. hirschgarten phase 1 skips `manual` and `no-ide` targets unless `allow_manual_targets_sync` is set (hirschgarten-sync.md:698).
    - Fix:
      - Wrap the expression as `attr("tags", "^((?!manual|no-ide).)*$", kind(rule, …))` unless `allow_manual_targets_sync` (keep `no-ide` filtered always).
      - Exclude `//<prefix>.bazelbsp/...`.
      - Add `--proto:output_rule_attrs=name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,importpath,embed,generator_name --proto:default_values=false`. This keeps `location` (BUILD file plus line, useful for gutters and jump-to-BUILD) and keeps output far below 128 MiB.
      - With `--consistent_labels`, main-repo labels arrive as `@@//pkg:x`. Normalise them to the `//pkg:x` display form inside `TargetIndex::from_query`.

14. **[minor] The BUILD file path from the aspect is always `BUILD`.**
    - Evidence: DESIGN.md:956 and 961 (`build_file` in `TargetSummary::from_graph`). hirschgarten-sync.md:398: the aspect's `build_file_artifact_location` is always `<pkg>/BUILD`, even when the file is `BUILD.bazel`.
    - What goes wrong: jump-to-BUILD, Search Everywhere locations and the "BUILD" details tab open a nonexistent file.
    - Fix: in `from_graph`, resolve the directory with `gd_label::build_file_in(vfs, pkg_dir)`, or keep the query's `location` when it is present.

15. **[minor] Bazel version for editor features: no `.bazelversion` fallback, and the glob default ignores the semantics flag.**
    - Evidence: DESIGN.md:1333 (`select_version(release)` needs `bazel info`, i.e. a process grant and a trusted project). hirschgarten uses `orFromBazelVersionFile` (hirschgarten-sync.md:108). DESIGN.md:541 (`default_allow_empty` = major < 8) ignores `--incompatible_disallow_empty_glob` set in `.bazelrc`.
    - Fix:
      - Version = `info.release`, else `gd_bazelrc::version::parse(.bazelversion)` for `Semver`, else latest.
      - Add `disallow_empty_glob: Option<bool>` to `StarlarkSemantics` (parsed from `incompatible_disallow_empty_glob=`) and give it precedence.

16. **[minor] Post-aspect discovery of local repos is missing.**
    - Evidence: DESIGN.md:1846. hirschgarten's `extendRepoMapping` (hirschgarten-sync.md:233, step 9 at :715) runs `show_repo` on the canonical repos seen in info labels to find `local_path_override`/`local_repository` modules.
    - What goes wrong: without it, sources of local modules resolve to `output_base/external/<c>/…`. That path needs an fs grant, so `.classpath` and pyright paths point into the output base instead of the source tree.
    - Fix: add step S8a: collect canonical repos from info keys that are not in `local_repos`, run one batched `mod show_repo` (≤ 4000 names per hirschgarten), and add `Local` results to `RepoMapping.local_repos` before running `PathResolver`.

17. **[minor] Gaps in file-change classification and file environment.**
    - Evidence: DESIGN.md:1326-1328 and 1894-1898. hirschgarten does a full resync on `.bazeliskrc` too (hirschgarten-sync.md:691). Bazel ≥ 7.2 `include("//:x.MODULE.bazel")` segments are missing. DESIGN.md:564 maps `*.MODULE.bazel` to `Bzl`.
    - What goes wrong: a gazelle run in S3 rewrites BUILD files during our own sync and triggers an extra partial sync.
    - Fix:
      - Subscribe to `.bazeliskrc` and `**/*.MODULE.bazel` and classify them as full.
      - Map `*.MODULE.bazel` to `Env::Module`.
      - Ignore BUILD changes that arrive while a full sync of that root is between S3 and S9; the running sync already covers them.

18. **[minor] Bazel server-lock waits are not handled.**
    - Evidence: DESIGN.md:2218 (MCP `bazel_query` blocks for about 4.7 s) and DESIGN.md:2073 (details "Query" `ProcessLog`). The engine serialises its own jobs (DESIGN.md:1292), but Run-window commands and MCP calls bypass that queue.
    - What goes wrong: while a sync is running, the client prints "Another command (pid=…) is running. Waiting for it to complete on the server…". The MCP call always times out, and the details pane appears hung.
    - Fix:
      - Use the startup option `--noblock_for_lock` (placed *before* the command: `bazel --noblock_for_lock query …`) for MCP and the details query, and map its error to "Bazel is busy (sync/build running)".
      - In engine jobs, detect the "Another command" stderr line and set the status to "Bazel: waiting for another command".

19. **[minor] Some BEP failures produce no diagnostic.**
    - Evidence: DESIGN.md:1852 and 1938-1941 cover only `ActionCompleted` stderr plus the stream parser. hirschgarten also turns `aborted` events into diagnostics, as warnings in sync: invalid project-view patterns come with advice to fix the view. It also emits `"<label>: action failure for <primaryOutput>\n<stderr>"` when nothing parses (hirschgarten-sync.md:731-736).
    - Fix: in S11 and §4.3, map `Aborted` (ignoring NO_ANALYZE, NO_BUILD and SKIPPED) and unparsed failed actions to a diagnostic on the label's BUILD file at the `name` line. Map pattern errors during sync to a diagnostic on the matching `targets:`/`directories:` line of the project view.

20. **[minor] Console test-block parsing misses Bazel's shard, run and attempt variants.**
    - Evidence: DESIGN.md:868-869 and 1996-2001.
    - What Bazel actually prints:
      - headers such as `==================== Test output for //x:y (shard 2 of 4):` and `(run 1 of 3)`;
      - summary lines such as `FAILED in 2 out of 3 in 1.2s`, `FLAKY, failed in 1 out of 2 in …`, `FAILED TO BUILD`, `SKIPPED`, and `Stats over 4 runs: max = …` blocks.
    - Fix: extend `console::classify` with these variants (ANSI stripped first). Add recorded fixtures for a sharded test and a flaky test to the WP12 recording list.

21. **[minor] Saved Bazel run configs lack environment variables (hirschgarten `HasEnv`).**
    - Evidence: DESIGN.md:1448 and 1969 (params: mode, targets, bazelFlags, programArgs, testFilter, debugPort). In hirschgarten-run-ui.md:137, env becomes the client env for `run`, `--test_env=K=V` for test, and `--action_env=K=V` for build.
    - Fix: add an `env` param (KEY=VALUE lines) to `web/run-config.html` and `argv::Request` with exactly that mapping. Copy hirschgarten's warning that env changes on build/test can invalidate Bazel caches.
