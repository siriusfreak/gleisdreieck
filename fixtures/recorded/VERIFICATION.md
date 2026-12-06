# VERIFICATION — verdicts for the unverified assumptions (Appendix B of DESIGN.md)

Written by **WP0.5** (2026-12-06, DESIGN.md §5.1a). WP12a/WP12b append re-confirmations below their own headings.
Machine: macOS 26 (Darwin 27.2.0), arm64, bazelisk `/opt/homebrew/bin/bazel`; every Bazel call used
`--output_user_root=/tmp/gd-e2e-bazel` (wrapper `bz` = `exec /opt/homebrew/bin/bazel --output_user_root=/tmp/gd-e2e-bazel "$@"`).
Bazel versions: **8.2.0** (fixture pin) unless stated; 7.5.0 and 9.3.3 only where a verdict is about versions.
Bazel 6.1.0 was never used (D11). Outputs below are trimmed (`…`); absolute output-base paths shortened to `$OB`.

| Id | Verdict | One-line result |
|---|---|---|
| Aspect smoke | **PASS** | vendored IA + D9 patch, hand-materialised: every `*.intellij-info.txt` is valid JSON on 7.5.0 / 8.2.0 / 9.3.3 (ws-minimal) and 8.2.0 (Java workspace) |
| U-1 | **TRUE** (8.2.0) | `aquery --aspects=… --include_file_write_contents` lists the aspect's FileWrite actions of transitive deps (data dep, exec-config tool) with full contents |
| U-21 | **FALSE** | `aquery --output=streamed_jsonproto` does not exist on 8.2.0 nor 9.3.3 (`Invalid output format`) |
| → exit rule | **TRIGGERED** | U-21 false ⇒ A10b, `sync_aquery`, `aquery_out`, `infoSource = aquery` and the two aquery scenarios of WP11b leave scope; `auto` = outputBase → query. **Applied in DESIGN.md v2.1.** |
| U-22 | **TRUE** (both parts) | `build --nobuild` without targets exits 0 and writes BEP `optionsParsed` incl. rc-expanded options; adding `--remote_download_regex` keeps the analysis cache |
| U-23 | **TRUE** | `--noblock_for_lock` exits **9** in 64 ms with `Another command (pid=N) is running. Exiting immediately.`; same server pid, holder unaffected |
| U-6 | **PARTIAL** | server survives SIGKILL of the client process group, **but the in-flight command is not cancelled**: it runs to completion and the next command blocks until then (23 s here) |
| U-8 | **TRUE** | test and binary both print `Listening for transport dt_socket at address: <p>`; JVM resumes after a debugger detaches |
| U-15 | **TRUE, with per-language caveats** | console block/summary markers incl. shard/run/flaky/cached/NO STATUS/FAILED TO BUILD observed; test.xml in BEP for every test; content quality differs per language (table below) |
| U-19 | **TRUE** | quick-sync `query --output=streamed_jsonproto` output is identical on 7.5.0, 8.2.0, 9.3.3 (after removing `location` and the rule hash); `--proto:output_rule_attrs` honoured |

Note on the "three Bazel commands each at most" budget: U-22 used five (two extra are a cache-hit baseline and a
positive control that proves the "cache kept" observation is meaningful); U-15 used more because it covers six
languages. Every other verdict stayed within three.

---

## Aspect smoke (WP0.5 task 2) — PASS

Vendored tree: `third_party/intellij-aspect/` (IA @`7a2dc9bd`, D9 patch; `PATCHES.md`, `PROVENANCE.md`).
Script: `scripts/aspect-smoke.sh` (bash/awk port of IA `sdk/lib/{deploy,loads,transformers,config}.kt`; default
rule sets none → modules `run_info, test_info, extra_rules_info`).

```
$ scripts/aspect-smoke.sh            # = fixtures/ws-minimal, Bazel 8.2.0 from .bazelversion
== bazel 8.2.0: build --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect --output_groups=intellij-info //... (in /tmp/gd-e2e/aspect-smoke/ws-minimal)
INFO: Analyzed 15 targets (15 packages loaded, 40 targets configured).
INFO: Build completed successfully, 9 total actions
ok   //lib:words                              1586866677.words.intellij-info.txt
ok   //lib:upper                              612038030.upper.intellij-info.txt
ok   //tests:pass_test                        1464792058.pass_test.intellij-info.txt
ok   //tests:sharded_test                     148690694.sharded_test.intellij-info.txt
ok   //tests:noide_test                       1493207031.noide_test.intellij-info.txt
ok   //tests:flaky_test                       581045761.flaky_test.intellij-info.txt
ok   //tools:stamp                            1872231567.stamp.intellij-info.txt
ok   //tools:stamp                            75280208.stamp.intellij-info.txt
== 8 info files, all valid JSON
$ echo $?
0
```
A re-run reports `Analyzed 15 targets (0 packages loaded, 0 targets configured)`: the materialisation rewrites only
changed files (IA `writeFileIfContentDiffers`), so the analysis cache is kept.

Same script, other versions/workspaces (all exit 0, "all valid JSON"):
- `scripts/aspect-smoke.sh /tmp/gd-wp05/ws-minimal-7.5.0` (copy with `.bazelversion` 7.5.0): 8 info files.
- `scripts/aspect-smoke.sh /tmp/gd-wp05/ws-minimal-9.3.3`: 10 info files (9.x additionally reports
  `@@bazel_tools//tools/test:collect_coverage` and `@@rules_shell+//shell/runfiles:runfiles_impl`, reached through
  implicit test attributes).
- `scripts/aspect-smoke.sh /tmp/gd-wp05/ws-java --map JAVA=@@rules_java+` (scratch: rules_java 8.11.0,
  java_library/java_binary/java_test + JUnit via `http_jar`): 8 info files incl. `//:CalcTest`
  (`java_common`, `java_provider`, `jvm_target_info.test_class = "com.example.CalcTest"`, `test_info`,
  `executable_info`), `@@rules_java+//toolchains:current_java_toolchain` (`java_toolchain_info`),
  `@@+_repo_rules+junit//jar:jar`. So `json.encode` handles every value the Java modules emit.

Example (raw file, one line, 549 bytes; `bazel-bin/lib/612038030.upper.intellij-info.txt`):
```json
{"build_file_artifact_location":{"is_external":false,"is_source":true,"relative_path":"lib/BUILD","root_path":""},"deps":[{"dependency_type":4,"target":{"aspect_ids":[],"configuration":"00000f2","label":"//tools:stamp"}}],"env":{},"env_inherit":[],"extra_rule":{"is_extra":true},"features":[],"generator_name":"","key":{"aspect_ids":[],"configuration":"00000f1","label":"//lib:upper"},"kind":"genrule","srcs":[{"is_external":false,"is_source":true,"relative_path":"lib/words.txt","root_path":""}],"tags":[],"testonly":false,"workspace_name":"_main"}
```
Observations for WP8b (`gd_sync::info`): fields whose value is `None` are **absent** (not `null`), e.g.
`executable_info.runfiles_manifest` of a filegroup; enum `dependency_type` 0 (compile) is absent, 4 = TOOL; the
exec configuration is `00000f2`; non-language targets get an info file only through `run_info` (any executable incl.
a single-file `filegroup`), `test_info` (`*_test`) or `extra_rules_info` (`genrule`, `sh_*`). A non-executable
custom rule (`greeting`) and `test_suite`/`alias`/`config_setting` produce none.
Labels: the aspect writes `//pkg:name` for the main repo and `@@canonical//…` for external repos.
Reproduce the pretty-printed JSON with `--infos-out DIR`.

---

## U-1 / U-21 — aquery as an info source — U-1 TRUE, U-21 FALSE ⇒ exit rule triggered

Workspace: materialised `/tmp/gd-e2e/aspect-smoke/ws-minimal` (8.2.0) and `…/ws-minimal-9.3.3` (9.3.3).
Expression: `mnemonic("FileWrite", outputs(".*\.intellij-info\.txt", deps(//tests:pass_test)))`;
`//tests:pass_test` → `data` `//lib:upper` → `tools` `//tools:stamp` (exec config).

1. `bz aquery --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect --output=streamed_jsonproto --include_file_write_contents --include_commandline=false --keep_going '<expr>'` (8.2.0)
   ```
   ERROR: Invalid output format 'streamed_jsonproto'. Valid values are: proto, streamed_proto, textproto, jsonproto, text, summary
   exit 2
   ```
2. Same with `--output=jsonproto` (8.2.0) → exit 0, 4 821 bytes, keys `actions, artifacts, aspectDescriptors,
   configuration, pathFragments, ruleClasses, targets`:
   ```
   aspectDescriptors: [{"id":1,"name":"//.bazelbsp/config:aspect.bzl%intellij_aspect"}]
   targets: //tests:pass_test, //lib:upper, //tools:stamp
   actions[0]: {"targetId":1,"aspectDescriptorIds":[1],"mnemonic":"FileWrite","configurationId":1,"outputIds":[1],
                "primaryOutputId":1,"fileContents":"{\"build_file_artifact_location\":{\"is_external\":false,\"is_sou…"}
   fileContents parsed → key.label/configuration: //tests:pass_test 00000f1 | //lib:upper 00000f1 | //tools:stamp 00000f2
   ```
   ⇒ **U-1 TRUE**: transitive deps (incl. a `data` dep and an exec-config tool) appear with complete JSON contents.
3. Command 1 on **9.3.3** → `ERROR: Invalid output format 'streamed_jsonproto'. Valid values are: proto,
   streamed_proto, textproto, jsonproto, text, commands, summary` (exit 2).

⇒ **U-21 FALSE** on all supported versions: 8.2.0 and 9.3.3 above; 7.5.0 was added by the independent verification
below (`ERROR: Invalid output format 'streamed_jsonproto'. Valid values are: proto, streamed_proto, textproto,
jsonproto, text, summary`). Only the whole-document `jsonproto` (one JSON document, rejected by the design because of the
256 MiB cap, D12/F4) and the binary `streamed_proto` (length-delimited protobuf; would need a protobuf decoder, not
in the §2.2 dependency list) can stream.

**Exit rule (§5.1a):** U-21 is false ⇒ remove from scope **before implementation**: A10b, `sync_aquery`, `aquery_out`
(`FileWriteStream`), the `aquery` value of `infoSource` (`auto` = outputBase → query), the two aquery scenarios of
WP11b, `aquery_filewrites.ndjson` in §6.7, `Roots::Query` usage for the aquery route. The architect updates DESIGN.md.

---

## U-22 — `--nobuild` options probe; `--remote_download_regex` vs analysis cache — TRUE

Setup in the materialised ws-minimal copy: `user.bazelrc` with `build --build_tag_filters=-slow`, imported from
`.bazelrc` via `try-import %workspace%/user.bazelrc`. `A` = `--aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect
--output_groups=intellij-info --keep_going --curses=no --color=no --noprogress_in_terminal_title`.
```
== bz build A //...                                  INFO: Analyzed 15 targets (0 packages loaded, 0 targets configured).
== bz build A //...  (again)                         INFO: Analyzed 15 targets (0 packages loaded, 0 targets configured).
== bz build --nobuild --curses=no --color=no --build_event_json_file=$L/u22-probe-bep.json --build_event_json_file_upload_mode=wait_for_upload_complete
   rc=0
   WARNING: Usage: bazel build <options> <targets>.
   INFO: Analyzed 0 targets (0 packages loaded, 0 targets configured).
== bz build A '--remote_download_regex=.*\.intellij-info\.txt$' //...
                                                     INFO: Analyzed 15 targets (0 packages loaded, 0 targets configured).
== control: bz build A --define=gd_probe=1 //...
   WARNING: Build option --define has changed, discarding analysis cache (this can be expensive, …).
   INFO: Analyzed 15 targets (0 packages loaded, 33 targets configured).
```
Probe BEP (`u22-probe-bep.json`) events: `started, unstructuredCommandLine, structuredCommandLine ×3,
optionsParsed, workspace, pattern, progress ×3, buildMetadata, configuration, workspaceStatus, buildFinished,
buildMetrics, buildToolLogs`. `optionsParsed`:
```json
{"cmdLine":["--build_tag_filters=-slow","--nobuild","--curses=no","--color=no","--build_event_json_file=…","--build_event_json_file_upload_mode=wait_for_upload_complete"],
 "explicitCmdLine":["--nobuild","--curses=no","--color=no","--build_event_json_file=…","--build_event_json_file_upload_mode=wait_for_upload_complete"],
 "explicitStartupOptions":["--output_user_root=/tmp/gd-e2e-bazel"], "startupOptions":[…], "invocationPolicy":{}}
```
⇒ the rc value appears in `cmdLine` and not in `explicitCmdLine` (that difference identifies rc-provided options).
The probe itself does not discard the cache either (the following build configured 0 targets). Exit code 0 despite
the usage warning.

---

## U-23 — `--noblock_for_lock` — TRUE

Holder: `bz build //slow:sleepy` (scratch genrule `sleep 20`, `no-cache`) in the background; after 6 s:
```
server pid before: 64956
== bazel --noblock_for_lock query //lib:all   (while //slow:sleepy builds)
rc=9 elapsed=.064s
Another command (pid=67809) is running. Exiting immediately.
server pid during: 64956 (alive: yes)
holder rc=0            INFO: Elapsed time: 20.609s … Build completed successfully
== bazel --noblock_for_lock info server_pid   (idle)
64956
server pid after: 64956
```
⇒ fails fast with exit code **9** (lock held) and the message above; passing the startup option does **not**
restart the server (pid unchanged, holder build not interrupted); when idle it behaves normally.

---

## U-6 — SIGKILL of the client process group — PARTIAL

Victim: `perl -e 'setpgrp(0,0); exec @ARGV' bz build //slow:sleepy` (genrule `sleep 30`), killed with
`kill -9 -- -<pgid>` after 6 s (same as the host's `child.kill()`: SIGKILL to the process group).
```
server pid before: 64956
victim pgid: 67908 (client pid 67908); running: sleep 30 pid 67914
victim killed (rc=137)
server alive after kill: yes
== timeout 30 bazel info server_pid
rc=0 elapsed=23.129s
Another command (pid=67908) is running. Waiting for it to complete on the server (server_pid=64956)...
64956
genrule 'sleep 30' still running: no
== timeout 60 bazel build //slow:sleepy (re-run after the kill)
INFO: Build completed successfully, 1 total action          elapsed=.106s
server pid after: 64956
```
`$OB/java.log` contains no cancel/interrupt entry for the killed command.
⇒ **Survives: yes** (bazelisk execs the client, so the pgid kill reaches the real client; the server is outside the
group). **"Next command does not hang": only partly** — the server keeps executing the orphaned command to
completion (its outputs are kept: the re-run was a cache hit) and the next command waits for the lock with the
message `Another command (pid=N) is running. Waiting for it to complete on the server (server_pid=M)...`.
Consequences for WP6/WP11: after `kill()` expect the next job to block for up to the remaining duration of the
killed command; recognise that stderr line as a busy marker (status "Bazel: waiting for another command"); the
Appendix B fallback (30 s watchdog + notification) must **not** treat this as a hang/failure. There is no way to
cancel the orphan from the plugin (no SIGINT in the host API, verify-process-fs §2.4).

---

## U-8 — JDWP banner — TRUE

Scratch workspace `/tmp/gd-wp05/ws-java` (rules_java 8.11.0, local JDK 21 runtime; compile toolchain uses
`remotejdk21_macos_aarch64`). A tiny client connects, does the `JDWP-Handshake` and disconnects.
```
$ bz test //:CalcTest --test_arg=--wrapper_script_flag=--debug=5005 --test_output=streamed --test_strategy=exclusive --test_timeout=9999 --nocache_test_results --test_sharding_strategy=disabled
WARNING: Streamed test output requested. All tests will be run locally, without sharding, one at a time
Listening for transport dt_socket at address: 5005                 ← after ~2 s, JVM suspended
ERROR: transport error 202: recv error: Connection reset by peer   ← our client detached
Listening for transport dt_socket at address: 5005                 ← agent re-listens, VM resumed
JUnit4 Test Runner
..stdout from addsNegative
OK (2 tests)
//:CalcTest                                                              PASSED in 2.5s
rc=0
$ bz run //:Main -- --wrapper_script_flag=--debug=5006 a b
INFO: Running command line: bazel-bin/Main <args omitted>
Listening for transport dt_socket at address: 5006
Listening for transport dt_socket at address: 5006
sum=5 args=a,b                                                      ← wrapper flag consumed, program args intact
rc=0
```
⇒ both banners appear on the console (stdout of the client) with the requested port; with `--test_output=streamed`
there is no `Test output for` block (as §4.4.5 states). The banner may appear **twice** (second after a detach), so
the attach trigger must fire once per session.

---

## U-15 — console markers and test.xml per language — TRUE with caveats

Commands (8.2.0):
- ws-minimal copy: `bz test --test_output=all --build_event_json_file=… //tests:pass_test //tests:fail_test //tests:sharded_test //tests:flaky_test` (rc 3);
  `bz test --test_output=all --runs_per_test=2 //tests:pass_test` (rc 0); `bz test --test_output=errors //tests:pass_test //tests:sharded_test` (cached, rc 0).
- Java: `bz test --test_output=all --build_event_json_file=… //:CalcTest //:FailingTest` in `/tmp/gd-wp05/ws-java` (rc 3; a first
  attempt failed to compile because of an Error Prone check, which gave the NO STATUS / FAILED TO BUILD sample).
- Python/Go/C++: `bz test --test_output=all --build_event_json_file=… //...` in scratch `/tmp/gd-wp05/ws-langs`
  (rules_python 1.4.1 + Python 3.12, rules_go 0.54.1 + Go SDK 1.24.5, rules_cc 0.1.1, googletest 1.17.0) (rc 3).

Markers observed (verbatim, column padding trimmed):
```
INFO: From Testing //tests:sharded_test (shard 1 of 2):
==================== Test output for //tests:sharded_test (shard 1 of 2):
…
================================================================================
==================== Test output for //tests:pass_test (run 2 of 2):
FAIL: //tests:fail_test (Exit 1) (see $OB/execroot/_main/bazel-out/darwin_arm64-fastbuild/testlogs/tests/fail_test/test.log)
FAIL: //tests:flaky_test (Exit 1) (see …/testlogs/tests/flaky_test/test_attempts/attempt_1.log)
FLAKY: //tests:flaky_test (Summary)
==================== Test output for //tests:flaky_test:     ← twice (attempt 1 and 2), no attempt marker in the header
//tests:pass_test        PASSED in 0.3s
//tests:fail_test        FAILED in 0.4s
  $OB/…/testlogs/tests/fail_test/test.log
//tests:sharded_test     PASSED in 0.4s
  Stats over 2 runs: max = 0.4s, min = 0.4s, avg = 0.4s, dev = 0.0s     ← also printed for shards, not only runs_per_test
//tests:flaky_test       FLAKY, failed in 1 out of 2 in 0.4s
  Stats over 2 runs: …
//tests:pass_test        (cached) PASSED in 0.3s
//:CalcTest              NO STATUS
//:FailingTest           FAILED TO BUILD
Executed 4 out of 4 tests: 3 tests pass and 1 fails locally.
```
BEP `testResult` events carry `run`/`shard`/`attempt` ids and `testActionOutput` `test.log` + `test.xml` for **every**
result (incl. each flaky attempt: `…/flaky_test/test_attempts/attempt_1.xml` and `…/flaky_test/test.xml`; shards:
`…/sharded_test/shard_2_of_2/test.xml`). Not observed: `TIMEOUT`, `SKIPPED` (no fixture for them yet → WP12a).

| Language | Console text in the `Test output for` block | test.xml |
|---|---|---|
| custom/sh-like (`script_test`) | whatever the script prints | Bazel-generated fallback: one `<testcase name="tests/fail_test.sh">` with `<error message="exited with error code 1">`, test.log in `system-out` |
| Java (JUnit4, Bazel `TestRunner`) | `JUnit4 Test Runner`, **dots only** (`..E`), then `There was 1 failure: 1) fails(com.example.FailingTest)` + stack, `Tests run: 2,  Failures: 1` / `OK (2 tests)` — **passing test names are not printed** | real JUnit XML: `<testsuite name='com.example.FailingTest' tests='2' failures='1'>`, one `<testcase>` per method |
| C++ (gtest) | full `[ RUN      ]` / `[       OK ]` / `[  FAILED  ]` lines incl. `Vals/P.Positive/0` (TEST_P) | real gtest XML (`file=`, `line=` per testcase) |
| Go (rules_go) | **no `-test.v`**: only `--- FAIL: TestAdd (0.00s)` / `    --- FAIL: TestAdd/big_one` (space → `_`) and `FAIL`; passing tests invisible | rules_go XML derived from that output: only the **failing** `TestAdd`, `TestAdd/big_one` (passing `TestOther`, `TestAdd/small` missing) |
| Python (`py_test` + unittest) | as printed by the test (`unittest.main(verbosity=2)` here: `test_add (__main__.CalcTest.test_add) ... ok`) | Bazel-generated fallback (one testcase per target), no per-case data |

⇒ the marker grammar of §4.4.4 holds. Caveats for WP7/WP10: (1) Java text gives no per-case passes — the tree needs
test.xml; (2) Go needs `--test_arg=-test.v` to see passing cases in text **and** in rules_go's test.xml; (3) Python
has per-case data only from the test's own verbose output (no JUnit XML unless the test writes one);
(4) flaky attempts repeat the same header — count blocks per label to number attempts.

---

## U-19 — `query --output=streamed_jsonproto` across versions — TRUE

Same command in three ws-minimal copies (7.5.0, 8.2.0, 9.3.3), expression file
`attr("tags", "^((?!manual|no-ide).)*$", kind(rule, "//...")) - "//.bazelbsp/..."`:
```
bz query --query_file=quick-sync-query.txt --output=streamed_jsonproto --keep_going --consistent_labels \
  --proto:output_rule_attrs=name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,importpath,embed,generator_name \
  --proto:default_values=false --noproto:rule_inputs_and_outputs
7.5.0 rc=0 lines=14 | 8.2.0 rc=0 lines=14 | 9.3.3 rc=0 lines=14
```
Union of JSON paths, identical for all three:
`type, rule.name, rule.ruleClass, rule.location, rule.attribute[].{name,type,stringValue,stringListValue[],explicitlySpecified,nodep}`.
After `del(.rule.location)` and blanking the `$rule_implementation_hash` value, the three outputs are byte-identical
(`diff` empty). Line sample (8.2.0):
```json
{"type":"RULE","rule":{"name":"@@//:all_docs","ruleClass":"filegroup","location":"/private/tmp/gd-e2e/aspect-smoke/ws-minimal/BUILD.bazel:20:10",
 "attribute":[{"name":"name","type":"STRING","stringValue":"all_docs","explicitlySpecified":true,"nodep":false},
              {"name":"srcs","type":"LABEL_LIST","stringListValue":["@@//:README.md","@@//:root_greeting"],"explicitlySpecified":true,"nodep":false}]}}
```
Notes for WP6: only listed attributes are emitted (plus `$rule_implementation_hash` for Starlark rules, which
`--proto:output_rule_attrs` does not suppress); `ruleInput`/`ruleOutput` absent; labels `@@//…` with
`--consistent_labels`; unset attributes absent (`default_values=false`); `manual` and `no-ide` targets filtered;
`location` is absolute (`/private/tmp/…` — macOS realpath). Rule kinds with Java/Python/Go attributes were not part
of this comparison (ws-minimal only) — WP12a re-confirms on ws-multilang.

---

## Independent verification of WP0.5 (2026-12-06)

A second engineer re-ran every check from scratch copies (`/tmp/gd-verify/…`, own output bases under
`/tmp/gd-e2e-bazel`, all expunged afterwards) instead of reusing the logs above. Results:
- **Vendoring**: `diff -r` against `/tmp/hg-research/intellij-aspect` (HEAD `7a2dc9bd`, tree `f90c9416`, clean) shows
  only the D9 hunks in `common/ide_info.bzl` and the omitted upstream `BUILD`/`config/{BUILD,config.bzl,extension.bzl}`;
  every SHA-256 in `PROVENANCE.md` matches; `cargo run -p xtask -- check-third-party --strict` → 39 verified files,
  0 errors, 0 warnings. Fixes applied by the verifier (DESIGN.md §7): added
  `common/third_party/LICENSE.protobuf` and the `# Modified by gleisdreieck contributors, 2026: …` line in
  `common/ide_info.bzl` (PATCHES.md/PROVENANCE.md updated).
- **Aspect smoke** (8.2.0, fresh `--work`): exit 0, 8 info files; all 8 files found under `bazel-out/` also parse with
  Python's `json.load`; a second run reports `0 targets configured`; `/bin/bash` 3.2 and `shellcheck` clean;
  `--materialize-only` with `--map JAVA=@@rules_java+ --builtin CC,PYTHON` produces loads/constants matching IA
  `deploy.kt` (field loads before `TransformBuiltinRules`). `fixtures/ws-minimal` builds with
  `--repository_disable_download` once the repository cache is warm (it is "offline" only in that sense: Bazel's
  implicit modules `rules_cc`, `rules_java`, `protobuf`, … still come from the BCR on a cold cache).
- **U-1 TRUE / U-21 FALSE**: same `jsonproto` result (4 821 bytes, contents of `//tests:pass_test`,
  `//lib:upper` `00000f1`, `//tools:stamp` `00000f2`); `streamed_jsonproto` rejected by 7.5.0, 8.2.0 and 9.3.3.
- **U-22 TRUE**: probe exit 0, `cmdLine` has the rc `--build_tag_filters=-slow`, `explicitCmdLine` does not;
  `--remote_download_regex` run: `0 targets configured`; `--define` control: "discarding analysis cache".
- **U-23 TRUE**: exit 9 in 0.07 s, `Another command (pid=N) is running. Exiting immediately.`; server pid unchanged,
  holder build exit 0.
- **U-6 PARTIAL**: after `kill -9 -- -<pgid>` the server lives; `bazel info server_pid` waited 24.3 s with
  `Another command (pid=N) is running. Waiting for it to complete on the server (server_pid=M)...`; re-run was a
  cache hit.
- **U-8 TRUE**: test (`--debug=5015`) and run (`--debug=5016`) banners seen, twice each after the handshake/detach;
  `OK (2 tests)`, `sum=5 args=a,b`.
- **U-15 TRUE with caveats**: same markers (shard/run headers, `FLAKY: … (Summary)`, two identical flaky headers,
  `Stats over 2 runs` for shards); BEP has `test.log`+`test.xml` for each result incl. attempt 2; Java dots-only text
  + per-method JUnit XML; Go XML lists only the failing `TestAdd`, `TestAdd/big_one`; Python XML is the generic
  single testcase; gtest `[ RUN ]`/`[ OK ]` lines.
- **U-19 TRUE**: normalised outputs of 7.5.0/8.2.0/9.3.3 byte-identical (14 lines). New observation for WP6/WP11:
  in a workspace **without** `.bazelbsp/` (first quick sync before any aspect deployment) the `- "//.bazelbsp/..."`
  term makes every version print `ERROR: Skipping '//.bazelbsp/...': no targets found beneath '.bazelbsp'` and exit
  **3** (results complete). Quick sync must treat that line as expected, not as a project-view pattern error
  (§4.2.1 maps pattern errors to `targets:` diagnostics), or omit the term while `.bazelbsp/` does not exist.

---

## Environment / reproduction
- Logs of every command: `/tmp/gd-wp05/logs/` (not committed; scratch). Spike drivers: `/tmp/gd-wp05/bin/{u6,u8,u15-minimal,u22,u23}.sh`.
- `fixtures/ws-minimal` (v0, WP0.5 → WP12a): genrule with `tools`, filegroup, alias, config_setting + select, custom
  rule + macro, executable custom test rule (pass, fail/manual, sharded, flaky/local, no-ide), test_suite.
- Disk after the spikes (servers shut down, scratch Java/multi-language output bases expunged): `/tmp/gd-e2e-bazel`
  = **1.1 GB** (install bases 7.5.0/8.2.0/9.3.3 532 MB, repository cache 491 MB — includes rules_java, remotejdk21,
  java_tools, rules_python + CPython 3.12, rules_go + Go 1.24.5, googletest; reusable by ws-multilang — ws-minimal
  output base 104 MB). bazelisk cache `~/Library/Caches/bazelisk` = 211 MB (6.1.0, 7.5.0, 8.2.0, 9.3.3).

---

## WP12a follow-ups (stage-1 recordings, 2026-12-06)

Recorder: `scripts/record-fixtures.sh` (index: `fixtures/recorded/MANIFEST.md`; argv/exit/duration of every command in
`bazel-<ver>/<ws>/MANIFEST.md`). Bazel 8.2.0 (full profile) on the completed `fixtures/ws-minimal` and the new
`fixtures/ws-multilang`; 7.5.0 and 9.3.3 core profile. Bazel ran under `env -i` with an anonymous environment and
`--nohome_rc --nosystem_rc` (BEP copies the whole client environment into `--client_env` options — anything that
records BEP for fixtures must sanitise it). Test runs use the argv of an exported `bz-t-*` config (§4.4.1:
`--test_output=all --curses=no --color=yes` + three `--remote_download_regex`) plus `--nocache_test_results`.

| Item | Verdict | Result |
|---|---|---|
| Go with `--test_env=GO_TEST_WRAP_TESTV=1` | **TRUE: passing cases visible in text and XML** | `test-output/go-testv.txt`: `=== RUN` / `--- PASS: TestAdd/small` / `--- PASS: TestOther` / `=== NAME  TestAdd` lines for every case; rules_go test.xml lists **all** cases incl. passing subtests (`testlogs/go-testv/go/test/test.xml`: `TestAdd`, `TestAdd/big_one`, `TestAdd/small`, `TestOther`). Without it (`go.txt`): a passing target prints only `PASS` and its test.xml is `<testsuites></testsuites>` (empty, not just "failing only"); a failing one prints `--- FAIL` lines and its XML has only the failing cases. ⇒ `filter::lang_env(Go)` = `GO_TEST_WRAP_TESTV=1` works; no `--test_arg=-test.v` fallback needed. Changing `--test_env` discards the analysis cache (`WARNING: Build option --test_env has changed`). |
| TIMEOUT sample | **recorded** | `ws-minimal/test-output/custom-timeout.txt` (`//tests:timeout_test`, `--test_timeout=2`): `TIMEOUT: //tests:timeout_test (Summary)` + test.log path on stderr, then the `Test output for` block ending in `-- Test timed out at <date> UTC --`, summary `//tests:timeout_test   TIMEOUT in 2.1s`, `Executed 1 out of 1 test: 1 fails locally.`, exit 3. BEP `testResult.status` / `testSummary.overallStatus` = `TIMEOUT`; the generic test.xml has `<error message="exited with error code 142">`. |
| SKIPPED sample | **recorded** | `ws-minimal/test-output/custom-skipped.txt` (`//tests:skipped_test`, incompatible via `//:feature_unavailable`, explicit target + `--skip_incompatible_explicit_targets`): `Target //tests:skipped_test was skipped`, summary `//tests:skipped_test   SKIPPED`, `Executed 0 out of 1 test: 1 was skipped.`, exit 0; BEP: `aborted.reason = SKIPPED` ("Target //tests:skipped_test build was skipped.") on its `targetCompleted` id, **no** `testResult`/`testSummary`. In `//...`/`//tests:all` runs the same line appears (`custom-all.txt`). |
| FAILED TO BUILD (re-confirmed) | **recorded** | `custom-failed-to-build.txt`, `ws-multilang/test-output/cpp-failed-to-build.txt`: summary `FAILED TO BUILD`, exit 1; BEP has a `targetCompleted` without `success` and **no** `testSummary` for that label. |
| `(cached)` + `--test_output=all` | observed | `custom-cached.txt`: a cached passing test still prints its `Test output for` block, summary `(cached) PASSED`; the failing test is re-run (failures are not cached). |
| U-19 re-run on ws-multilang | **TRUE (7.5.0 = 8.2.0); 9.3.3 identical where it loads** | Quick-sync query (`query-expr.txt`) on 7.5.0 and 8.2.0: 25 lines each; after `del(.rule.location)` and blanking `$rule_implementation_hash` the outputs are identical except the canonical-repo separator inside label values (`@@rules_jvm_external~~maven~maven//:junit_junit` on 7.5 vs `@@rules_jvm_external++maven+maven//…` on 8.2; `sed 's/~/+/g'` makes them byte-identical). Attributes seen: `name, srcs, deps, embed, importpath, imports, main, main_class, test_class, generator_name` (+ hash); `generator_name` is present for rules_java/rules_cc/rules_python/rules_go rules and **absent** for `kt_jvm_*` and plain Starlark rules (`test_codegen_*_py`). On 9.3.3 the fixture's rule versions (pinned for 8.2.0) do not load in `kotlin/` (rules_kotlin 2.1.3: `name 'JavaPluginInfo' is not defined`) and `go/` (rules_go 0.54.1: `The CcInfo symbol has been removed`): exit 3 with 18 lines, each byte-identical (normalised) to the 8.2.0 line of the same label. ⇒ no per-version adapters (unchanged verdict). |

Further observations for the consumers:
- **WP8b** — the same label can appear twice with the **same** configuration id: `@@rules_cc+//cc/private/bazel7:optional_current_cc_toolchain`
  has two info files, both `key.configuration = "00000f1"`, under `bazel-out/darwin_arm64-fastbuild/` and
  `bazel-out/darwin_arm64-fastbuild-ST-3c676e537ed5/` (`ws-multilang/infos/1978985020.optional_current_cc_toolchain{,@darwin_arm64-fastbuild}.json`);
  (label, configuration) is therefore not a unique key — dedupe on (label, configuration, file) or merge.
  External jars arrive as `jvm_import` infos of `@@rules_jvm_external++maven+maven//:…` with `java_common.jars` incl.
  source jars (`fetch_sources = True`); pip packages as `py_library` `@@rules_python++pip+pip_312_<name>//:pkg`.
- **WP11b** — a rule set that does not load breaks the whole aspect: on 9.3.3 ws-multilang the materialised aspect loads
  `@@rules_kotlin+`/`@@rules_go+` and the sync build fails with exit 1 and **zero** info files despite
  `--keep_going` (`bazel-9.3.3/ws-multilang/transcripts/07-build.json`) — the "fatal failure keeps the previous
  snapshot" scenario. With Bazel 9, MVS also raises `rules_java` to 9.1.0 (`show_repo.ndjson`).
- **WP6** — `mod show_repo --output=streamed_jsonproto` is rejected by 8.2.0 (`Not a valid output format … (should be
  text, json or graph)`); on 9.3.3 it prints **nothing** for the builtin `@@bazel_tools`, whose text stanza on 9.3.3 is
  `Builtin or overridden repo located at: <path>` (8.2.0: a `local_repository(...)` stanza). `mod graph --output=json`
  has `apparentName` on 7.5.0/8.2.0/9.3.3.
- **WP6/WP11b** (verifier) — on **7.5.0** `mod dump_repo_mapping ""` also lists WORKSPACE-suffix repos
  (`android_gmaven_r8`, `local_config_cc`, `remotejdk*`, … mapped to themselves), and `mod show_repo` rejects any of
  them with `ERROR: In repo argument @@android_gmaven_r8: no such repo.`, **exit 2 and empty stdout for the whole
  batch** (`bazel-7.5.0/{ws-minimal,ws-multilang}/transcripts/{09,10}-mod.json`; their `show_repo-all.txt` is empty).
  8.2.0/9.3.3 do not list such repos. A batched `show_repo` (S5 rule sets, S8a unknown repos) must therefore only name
  bzlmod repos (e.g. from `mod graph` / BEP labels), or fall back to per-name calls when the batch exits 2.
- **WP10** — `bazel run` of a sharded test fails: `ERROR: 'run' only works with tests with one shard
  ('--test_sharding_strategy=disabled' is okay) and without --runs_per_test`, exit 2
  (`ws-multilang/transcripts/29-run.json`); with `--test_sharding_strategy=disabled` it works (`run-scripts/cpp-test.sh`).
  Kotlin backtick names reach the JUnit XML verbatim (`<testcase name='fails on purpose' classname='com.example.kotlin.LibTest'>`);
  pytest xunit1 XML carries `file`/`line` per case and `<skipped type="pytest.skip">`.
- **WP7** — the clang `#warning` and errors, javac (`file:line: error:` + caret lines), kotlinc (`file:line:col: error:`,
  printed twice: once by the worker and once in a `SEVERE: Compilation failure` block) and go (`file:line:col:` without
  severity) samples are in `ws-multilang/build-error.txt`; the C++ toolchain adds a libc++ availability `#warning` from the
  macOS SDK to every external C++ compile (`bep-build.json`, real-world noise).

---

## WP12b re-confirmations (gd-cli + engine against real Bazel, 2026-12-06)

Driver: `tools/gd-cli` (`StdHostIo` + `gd_engine::Engine`, real sleeps between ticks; kill = SIGKILL to the client's
process group, as the host does) and `scripts/e2e.sh` (scratch copies under `/tmp/gd-e2e/e2e/`, output root
`/tmp/gd-e2e-bazel`). Bazel 8.2.0 unless stated; 6.x never used (gd-cli refuses a pinned version < 7). Stage-2
recordings of the same sessions: `bazel-8.2.0/{ws-minimal,ws-multilang}/stage2/` (see their `MANIFEST.md`).

| Id | Verdict | One-line result |
|---|---|---|
| U-6 | **PARTIAL (re-confirmed through the engine)** | `scripts/e2e.sh minimal` scenario `u6`: `gd-cli build //slow:sleepy` (genrule `sleep 20`, fresh input every run) cancelled after 6 s → job `ok=false`, status "Bazel: cancelled"; the next `gd-cli build //lib:all` (a new process, new engine) shows **"Bazel: waiting for another command"** while its `bazel info` waits (`Another command (pid=N) is running. Waiting for it to complete on the server (server_pid=M)...`), then succeeds; server pid unchanged; the next job took ≈ 25 s (the orphan ran to completion). No failure, no hang report. |
| U-15 | **TRUE with the WP0.5 caveats; one new parser gap** | The exported per-target test configurations (§4.4.1 argv) run live as engine jobs and replayed through `gd-cli testparse` give per-case trees for all languages: gtest incl. `TYPED_TEST`/`TEST_P` (`Vals/AddParam` › `Positive/0`), Go with subtests and passing cases (`GO_TEST_WRAP_TESTV=1` from the config), JUnit4/Kotlin from test.xml (`fails on purpose`), unittest and pytest (incl. `[skipped: skipped on purpose]`, parametrised ids); test.xml located through the run's BEP. **New:** a **cached** sharded test prints its shard blocks as `==================== Test output for //tests:sharded_test:` **without** `(shard i of n)` (`ws-minimal/stage2/transcripts/11-test.json`), so `TestStreamParser` counts them as two attempts of shard 1 and reads shard 1's test.xml twice (shard 2's never) — WP10 follow-up. Also: the exported config of an incompatible test (`//tests:skipped_test`) fails with exit 1 (no `--skip_incompatible_explicit_targets` in run configs). |
| U-19 | **TRUE (end to end)** | `scripts/e2e.sh --versions 7.5.0,9.3.3 minimal` (scenario `u19`): `gd-cli sync --info-source query` on 7.5.0 and 9.3.3 produces an `index.json` byte-identical to 8.2.0's (labels, kinds, `build_line`s, srcs, tags, deps); the first quick sync's `Skipping '//.bazelbsp/...'` + exit 3 is treated as expected on every version. |

Other observations:
- **Offline e2e** (`scripts/e2e.sh --offline minimal`: Bazel runs with `HTTP(S)_PROXY` on a closed port) passes once
  the copy has the `MODULE.bazel.lock` Bazel wrote on the first online run: without a lockfile, module resolution
  fetches registry `MODULE.bazel` files (`Failed to fetch registry file https://bcr.bazel.build/…: Connection
  refused`, `bazel info` exit 2); with it, registry files come from the repository cache. Adding
  `common --repository_disable_download` instead changes the options, re-evaluates module extensions and makes
  `bazel mod graph` fail (exit 2) on rules_python's non-reproducible `pip_internal` extension (pypi metadata). The
  engine treats that `mod graph` failure as non-fatal (the sync stays Complete). A Bazel server keeps the proxy
  environment it was started with: e2e.sh restarts a copy's server when switching between online and offline runs.
- **Stage-2 replay**: the stage-2 transcripts (engine-issued argv, real `materialize()`, 43 aspect files, rule sets
  `[JAVA, PYTHON]` on ws-minimal) replay through `FakeIo` with the same e2e-form effects as the live session
  (`tools/gd-cli` test `stage2_recordings_replay_through_the_engine`).
- **Live build diagnostics** (ws-multilang `//broken:{java,kotlin,cpp,go}`): javac, kotlinc, clang and go errors on
  the right lines, plus one BUILD-file diagnostic per failed action from the `ERROR: …BUILD:l:c: … failed` console
  line (`fixtures/ws-multilang/expected/build/diagnostics.txt`); ws-minimal's genrule failure lands on
  `broken/BUILD.bazel:5:8` (rule-call line, as the console reports it).
