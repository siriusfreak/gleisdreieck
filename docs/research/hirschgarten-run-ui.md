# hirschgarten: run / test / debug / UI features (research notes)

Source studied: `/Users/sirius/repos/gleisdreieck/_ref/hirschgarten` (HEAD `4ca16fd5`, 2026-12-05).
All paths below are relative to that root unless absolute. Abbreviations:

- `core/` = `intellij.bazel.core/src/org/jetbrains/bazel/`
- `backend/` = `intellij.bazel.backend/src/org/jetbrains/bazel/`
- `commons/` = `intellij.bazel.commons/src/org/jetbrains/bazel/`
- `javacore/` = `java/intellij.bazel.java.core/src/`

Scope: run configurations, run/test/debug/coverage command lines, source->target->test-filter mapping,
gutters, BUILD-file line markers, tool window, actions, build console + BEP + diagnostics, settings,
notifications, status widget, onboarding/project open, bazelisk. Sync internals (aspects, workspace model)
are out of scope here except where actions trigger them.

Important architectural fact: in this version there is **no separate BSP server process** anymore. The "server"
(`BazelServerFacade`) is an in-process Kotlin facade (`backend/server/bsp/BazelServerFacadeImpl.kt`) that
directly spawns the `bazel` client. Every bazel invocation is built by `backend/bazelrunner/BazelCommand.kt` +
`BazelRunner.kt` and executed with a BEP file (see section 3). A Rust port can copy this design 1:1: build an
argv, spawn bazel in the workspace root, tail the BEP binary file, parse output.

---

## 0. TL;DR of exact command lines

`<bazel>` = `bazel_binary` from project view (resolved against workspace root) or, else, the first provider of
`org.jetbrains.bazel.bazelExecutableProvider` (bazel/bazelisk on login-shell `PATH`, else downloaded bazelisk; section 11).

Common option block that every *build-like* command (run/test/coverage/build/cquery/aquery/config) gets, in this order
(`backend/bazelrunner/BazelCommand.kt:95`, `BazelRunner.kt:123-158`, `BazelCommand.kt:102-111`):

```
--tool_tag=bazelbsp:3.2.0                                  # BazelFlag.toolTag(), Constants.NAME/VERSION
[command-specific options added by the builder lambda]
# non-PTY (registry bazel.use.pty=false):
--curses=no --color=yes --noprogress_in_terminal_title
# PTY (default, registry bazel.use.pty=true):
--curses=yes --color=yes
<build_flags from project view>                            # only when inheritWorkspaceOptions (run/test/coverage/build/cquery/aquery/config)
--build_event_binary_file=<tmp>/bazel-bep-output<rnd>      # ExecuteService.runWithBepServer -> command.useBes()
--build_event_binary_file_upload_mode=wait_for_upload_complete
--bes_outerr_buffer_size=10
```

Main workspace labels are rendered with an explicit main-repo `@`: `@//pkg:target`
(`commons/label/Label.kt:99,134`). Directory wildcard: `@//dir/...:all` (`AllPackagesBeneath` + `AllRuleTargets`).

| Feature | argv (after `<bazel>`) | Source |
|---|---|---|
| Run binary (Run executor, "Run with Bazel" = true) | `run <common> [--check_visibility=false] <user bazel flags> @//p:t [-- <program args>]` (also `--color=yes` once more right after tool_tag) | `backend/server/sync/ExecuteService.kt:163-190`, `BazelCommand.kt:113-143` |
| Test (Run executor) | `test --test_output=all <common> --build_event_binary_file_path_conversion=false --remote_download_regex=.*/test\.log --remote_download_regex=.*/test\.lcov --remote_download_regex=.*/test\.xml <BES flags> <user bazel flags> [--test_filter=<f>] --test_env=K=V... --test_arg=A... -- @//p:t1 @//p:t2 -@//excluded` | `ExecuteService.kt:192-231`, `BazelCommand.kt:180-207` |
| Coverage (Coverage executor) | `coverage --test_output=all <common> --combined_report=lcov ... --test_env=K=V <user bazel flags> [--test_filter=..] [--instrumentation_filter=<f>] --test_arg=A -- <targets>` (note: env before additional opts, unlike `test`) | `ExecuteService.kt:197-198`, `BazelCommand.kt:209-236` |
| Build target / Build module / gutter "Build" | `build <common> <debug_flags if debug> --keep_going --target_pattern_file=<tmp>/targets-<rnd>` (file has one label per line, excluded as `-label`) | `core/server/tasks/BuildTargetTask.kt:111-123`, `ExecuteService.kt:233-249`, `BazelCommand.kt:145-178` |
| JVM debug / JVM "Run with Bazel"=false / Go debug / C++ debug: build the launcher script | `run <common> --script_path=<tmp>/bazel-script-<rnd>[.bat] --test_sharding_strategy=disabled <debug_flags> [lang extras] <user bazel flags> @//p:t [-- <program args>]` then exec the script directly | `core/server/tasks/ScriptPathBuildTargetTask.kt:29-41`, `javacore/jvm/run/ScriptPathBeforeRunTaskProvider.kt` |
| Go debug extras | `--dynamic_mode=off --compilation_mode=dbg` | `golang/intellij.bazel.golang.core/src/debug/ScriptPathDebugBeforeRunTaskProvider.kt:64` |
| JVM debug, script args | `<script> --wrapper_script_flag=--debug=<port> --wrapper_script_flag=--jvm_flag=<agent opt>...` | `javacore/jvm/run/JvmRunHandler.kt:120-163` |
| Python debug | `build <common> <debug_flags> <python_debug_flags> <user bazel flags> --target_pattern_file=..` then launch the IDE's own Python debugger on the runfiles script | `python/intellij.bazel.python.common/src/run/PythonBspDebugRunner.kt:119-135` |
| Starlark (analysis) debug | `build <common> --nobuild --experimental_skylark_debug --experimental_skylark_debug_server_port=<port> --target_pattern_file=..` | `ExecuteService.kt:148-159` |
| Gazelle pre-sync hook | `run <common> @//:gazelle` (target from `gazelle_target`) | `golang/intellij.bazel.golang.backend/src/sync/RunGazelleTargetBeforeSyncHook.kt` |

`--java_debug` and `--jvmopt` are **NOT used** in this version (`BazelFlag.javaTestDebug()` exists but is dead;
JVM debugging goes through `--script_path` + `--wrapper_script_flag=--debug=PORT`).

Process environment of every bazel client invocation (`backend/bazelrunner/DefaultBazelProcessLauncher.kt:10-35`):
parent env type NONE; env = `TERM=xterm-256color` + login-interactive-shell env (`BazelEnvironmentService`, 5 s timeout,
fallback `System.getenv()`) + proxy env (`HTTP_PROXY/HTTPS_PROXY/NO_PROXY` upper+lower, only when the app setting
"Forward IDE proxy settings to Bazel" is on and the IDE proxy is a static HTTP proxy; `BazelProxyForwarding.kt`) +
for `bazel run` only: the run-config env vars (bazel run inherits the client env). cwd = workspace root.
PTY: `PtyCommandLine` 512x25, `redirectErrorStream=true` for run/test/coverage/build.

---

## 1. Run configuration type and data model

### 1.1 `BazelRunConfigurationType`
`core/run/config/BazelRunConfigurationType.kt` — id `"BazelRunConfigurationType"`, display name "Bazel",
description "Run a target with Bazel". Single factory. Registered via `<configurationType>` (core xml:253).

Second type: `StarlarkDebugConfigurationType` id `"RemoteStarlarkDebug"` ("Remote Starlark Debug"),
`core/debug/configuration/*`.

### 1.2 `BazelRunConfiguration` (`core/run/config/BazelRunConfiguration.kt`)
Fields:
- `targets: List<Label>` + `targetListString` (exact editor text). Parsing: `TargetListParser`
  (`core/run/config/TargetListParser.kt`): split on spaces only when followed by `[@repo]//` or `:` (regex
  ` +(?=(?:@{1,2}[^@/ ]*)?//|:)`), so target names may contain spaces.
- `doVisibilityCheck: Boolean` (default true; false for synthetic targets -> `--check_visibility=false`).
- `forcedHandlerProviderId: String?` — user override of the run handler ("Run handler" fragment,
  options "Choose automatically" or any provider with `canBeForced`).
- `handlerProvider` / `handler: BazelRunHandler` — language-specific behaviour, chosen by targets.

Validation (`checkConfigurationUnsafe`, l.68-88): every target with known info must be executable
(`kind.isExecutable` = canRun||canTest); need >=1 target; all targets must map to the *same* handler provider,
else error "does not support running multiple targets from different platforms".

Persistence (XML, l.180-284):
```xml
<configuration type="BazelRunConfigurationType" ...>
  <bsp-state handler-provider-id="JvmTestHandlerProvider" forced-handler-provider-id="..." check-visibility="true">
    <bsp-target>@//foo:bar_test</bsp-target>
    <handler-state testFilter="..." programArguments="..." debugPort="5005" runWithBazel="true" ...>
      <env key="K" value="V"/> ... <selectedOptions>...</selectedOptions>
    </handler-state>
  </bsp-state>
</configuration>
```
Suggested name = targets joined by space; gutter-created name = short label, or `"<short label> (<method>)"`
(`runconfig.name.and.location`).

### 1.3 Run handler providers (EP `org.jetbrains.bazel.runHandlerProvider`)
`core/run/RunHandlerProvider.kt`. Selection = first provider in EP order whose `canRun(project, targetInfos)` is true;
for non-imported labels `canRunNonImported`. Generic providers are `order="last"`.

| id | handler | canRun | state class | module |
|---|---|---|---|---|
| `JvmRunHandlerProvider` | `JvmRunHandler` | all targets JVM (java/kotlin/scala kinds) and not TEST | `JvmRunState` | java.core |
| `JvmTestHandlerProvider` | `JvmTestHandler` | all JVM and TEST | `JvmTestState` | java.core |
| `PythonBazelRunHandlerProvider` | `PythonBazelRunHandler` | python lang class & BINARY | `GenericRunState` | python.common |
| `PythonBazelTestHandlerProvider` | `PythonBazelTestHandler` | python & TEST | `GenericTestState` | python.common |
| `BazelGoRunHandlerProvider` | `BazelGoRunHandler` | go & BINARY | `GenericRunState` | golang.core |
| `BazelGoTestHandlerProvider` | `BazelGoTestHandler` | go & TEST | `GenericTestState` | golang.core |
| `CcRunHandler$Provider` / `CcTestHandler$Provider` | C/C++ | cc binary/test | | clion.core |
| `IntellijPluginRunHandlerProvider`, `IntellijDevLaunchRunHandlerProvider`, `JetBrainsTestSuiteHandlerProvider` | devkit-only | | | misc/devkit |
| `GenericRunHandlerProvider` (last) | `GenericBazelRunHandler` | single target with `ruleType == BINARY`; non-imported: single non-`:all` label | `GenericRunState` | core |
| `GenericTestHandlerProvider` (last) | `GenericBazelTestHandler` | all targets TEST; non-imported: always | `GenericTestState` | core |

Rule type guess for unknown kinds (`backend/sync/workspace/targetKind/TargetKindService.kt:64-83`):
`*_test`, `*test_suite(s)` -> TEST; `*_binary` -> BINARY; else LIBRARY.

### 1.4 Handler state = editor fragments (`core/run/state/*`)
Interfaces mixed into state objects and the fragments they produce:

| Interface | Field (XML attr) | Fragment / UI | Effect |
|---|---|---|---|
| `HasBazelParams` | `additionalBazelParams` | "Bazel flags" (`bazelParamsFragment`), warning "Adding Bazel flags may invalidate Bazel caches..." | appended as `additionalBazelOptions` (parsed with shell-like split, single quotes supported: `parseAsProgramArguments`, `core/run/commandLine/Utils.kt:9`) |
| `HasProgramArguments` | `programArguments` | "Program arguments" | `bazel run ... -- args` / `--test_arg=arg` |
| `HasEnv` | `<env key value>`, `isPassParentEnvs` | "Environment variables"; warning when non-empty and runWithBazel | run: client env; test/coverage: `--test_env=K=V`; build: `--action_env=K=V` |
| `HasTestFilter` | `testFilter` | "Test filter" text field | `--test_filter=<f>` or env `TESTBRIDGE_TEST_ONLY` for script_path runs |
| `HasCoverageInstrumentationFilter` | `coverageInstrumentationFilter` | group "Code Coverage with Bazel" -> "Instrumentation filter" (placeholder `^//my/package[/:]`) | `--instrumentation_filter=<f>` only for coverage |
| `HasRunWithBazel` (JVM only) | `runWithBazel` | checkbox "Run with Bazel" | false => `--script_path` mode for Run executor |
| `HasDebugPort` (JVM only) | `debugPort` (default 5005) | "Debug port" | JDWP port |
| `HasJavaVmOptions` | `javaVmOptions` | "VM options" | (fragment exists; JVM states currently don't add it) |
| `HasUseMobileInstall` | `useMobileInstall` | Android | `mobile-install` |

`runWithBazel` default = project view `run_config_run_with_bazel`, whose default is registry
`bazel.run.config.run.with.bazel` (default **true**) — `commons/languages/projectview/ProjectViewExtensions.kt:106`.

Generic run state fragments: bazel flags, program args, env (`GenericRunState`). Generic test state: + test filter +
coverage group (`GenericTestState`). JVM run: debug port, bazel flags, args, env, Run-with-Bazel. JVM test: + test filter + coverage.

### 1.5 Execution plumbing
- `BazelCommandLineStateBase` (`core/run/BazelCommandLineStateBase.kt`): on start, saves all files, brings
  run content to front, runs `runCommand(server, pid, handler)` in a coroutine; process handler is a fake
  `BazelProcessHandler` whose lifetime = coroutine (destroy = cancel coroutine; native PID taken from bazel client PID).
- Console: if PTY, a terminal console (`TerminalExecutionConsoleBuilder`), else normal console with ANSI decoding.
- Tests: `executeWithTestConsole` -> SM test runner console fed by TeamCity service messages (`##teamcity[...]`)
  produced from test.xml (section 3.4). `BazelTestProcessHandler.destroyProcessImpl` emits a fake
  `testSuiteStarted name='Run cancelled'` so the tree shows "Terminated" not "No tests".
- `withBuildConsoleTask` (l.102): the bazel run/test is also shown as a task in the **Build** tool window with
  `ShowConsole.ON_FAIL` and the compiler diagnostics go there (`BazelRunTaskListener` forwards `onDiagnostic` to the build console).
- Rerun failed tests: `BazelRerunFailedTestsAction` clones the config and sets a test filter computed by a
  `BazelTestRerunExtension` (JVM: `DefaultJvmTestRerunExtension`, Go, C++, devkit).

---

## 2. Run / Test / Debug / Coverage per language

### 2.1 Generic run (`bazel run`)
`core/run/commandLine/BazelRunCommandLineState.kt` -> `RunParams(target=single, checkVisibility, arguments,
environmentVariables, additionalBazelParams, pidDeferred)` -> `ExecuteService.run` (`ExecuteService.kt:163-190`):
```
<bazel> run --tool_tag=bazelbsp:3.2.0 --color=yes [--check_visibility=false] --curses=yes --color=yes \
  <build_flags> --build_event_binary_file=/tmp/bazel-bep-outputN --build_event_binary_file_upload_mode=wait_for_upload_complete \
  --bes_outerr_buffer_size=10 <additionalBazelParams> @//pkg:bin [-- arg1 arg2]
```
Only one target allowed (`bsp.run.error.cannotRun` otherwise). Output streamed to Run console.

### 2.2 Generic test (`bazel test`)
`core/run/commandLine/BazelTestCommandLineState.kt` -> `TestParams(targets, arguments, env, useCoverage =
executor.id=="Coverage", coverageInstrumentationFilter, testFilter, additionalBazelParams, streamTestOutput=false)`
-> `ExecuteService.test` (l.192-231). `--test_output=all` is put **first** in options (or `streamed` when
`streamTestOutput`, used by the JetBrains test runner only). Explicit test filter / instrumentation filter are added
*after* user bazel flags so they override them. Multiple targets allowed, including wildcards.

### 2.3 JVM (Java/Kotlin/Scala) — `javacore/jvm/run/*`
Two modes chosen by `RunWithScriptPathExtension.shouldRunWithScriptPath(executor, config)`
(`javacore/jvm/run/RunWithScriptPathExtension.kt`): requires exactly 1 non-wildcard target and any extension saying yes:
- `DefaultRunWithScriptPathExtension`: Run executor && `runWithBazel == false`.
- `DebugRunWithScriptPathExtension`: **always for Debug executor** (reasons: remote exec would open the debug port
  remotely; `--script_path` releases the bazel lock -> hotswap/`bazel build` in parallel; no attach timeout during compile).
- `CoverageRunWithScriptPathExtension` (java.coverage): Coverage executor with IntelliJ agent coverage when
  `runWithBazel == false`.
- `ProfilerRunWithScriptPathExtension` (java.profiler).

Mode A ("Run with Bazel"): plain `bazel run` / `bazel test` as 2.1/2.2. JVM tests use
`JvmTestRunnerExtension` (default: identity; devkit: JetBrains test runner with id-based tree).

Mode B (`--script_path`):
1. Before-run task `ScriptPathBeforeRunTaskProvider` (id `BuildScriptBeforeRunTaskProvider`) builds the script:
   `runBuildTargetTask(targets, isDebug = executor is Debug, ScriptPathBuildTargetTask(script, programArgs, bazelParams))`
   ->
   ```
   <bazel> run <common> --script_path=/tmp/bazel-script-XXXX --test_sharding_strategy=disabled \
       <debug_flags if debug> <additionalBazelParams> @//pkg:target [-- <program args>]
   ```
   (`core/server/tasks/ScriptPathBuildTargetTask.kt:22-41`; shown as a "Build" task in Build tool window.)
   Also `KotlinCoroutineLibraryFinderBeforeRunTaskProvider` runs first (finds kotlinx-coroutines jar for the
   coroutine debug agent when "Enable Kotlin coroutine debug" is on).
2. Execute the script directly (`RunWithScriptPath.kt:36-56`, `core/run/commandLine/Utils.kt:22-47`):
   - argv: `<script> <additionalScriptParameters>` where for JVM
     `getAdditionalJvmRunParameters` (`JvmRunHandler.kt:120-130`) =
     - Debug: `--wrapper_script_flag=--debug=<debugPort>` (java_stub_template turns it into
       `-agentlib:jdwp=transport=dt_socket,server=y,suspend=y,address=<port>`)
     - each debugger-agent VM option (async stacks agent, coroutine agent `-javaagent:...`) as
       `--wrapper_script_flag=--jvm_flag=<opt>`
     - each RunConfigurationExtension VM option (coverage agent, profiler) as `--wrapper_script_flag=--jvm_flag=<opt>`
     - JUnit5 `@Disabled` test clicked explicitly: gutter adds program arg
       `--wrapper_script_flag=--jvm_flag=-Djunit.jupiter.conditions.deactivate=<cond>` (`BazelJavaRunConfigurationProducer.kt:37`).
   - env: run-config env; parent env CONSOLE for binaries with passParentEnvs, NONE for tests (sandbox parity);
     test filter -> env `TESTBRIDGE_TEST_ONLY=<filter>` (Bazel test encyclopedia).
   - After exit: parse the script with `ExecutableInfo.fromBazelRunScript` to find `XML_OUTPUT_FILE` and report test.xml
     to the test tree (`RunWithScriptPath.kt:116-133`).
3. Debug attach (`BazelJvmDebugRunner`, `javacore/jvm/run/BazelJvmDebugRunner.kt`; `JvmDebuggableCommandLineState`):
   IDE connects as **socket client** to `localhost:<debugPort>` (`RemoteConnection(useSockets=true, "localhost", port, serverMode=false)`).
   The PID is reported only when the JVM becomes attachable or after 5 s (`runJvmCommandLine`, l.99-107).
   Debug requires exactly 1 target and handler `JvmRunHandler|JvmTestHandler`.

Hotswap: `BazelHotSwapManager` + `BazelHotSwapProjectTaskRunnerProvider` (after "Build", reload changed classes
during a debug session; setting "Enable HotSwap for Java/Kotlin"). Optional fast build (registry
`bazel.enable.jvm.fastbuild`) `BazelFastBuildProjectTaskRunner` compiles with javac directly.

### 2.4 Python — `python/intellij.bazel.python.common/src`
- Run: `bazel run` (2.1). Test: `bazel test` (2.2) with env transform
  (`PythonBazelTestHandler.addJunitXmlOptionsToEnvironment`, l.54-69): add
  `--test_env=PYTEST_ADDOPTS=--junitxml=${XML_OUTPUT_FILE} -o junit_family=xunit1` (the `${XML_OUTPUT_FILE}` is a literal
  string, Kotlin `$$"..."`), appended to an existing `PYTEST_ADDOPTS` unless it already contains `junitxml`.
- **No `--test_filter` for Python gutters.** Gutter on a test function adds a *program argument* which becomes `--test_arg=`:
  - unittest (`class X(unittest.TestCase)` or super-expression text `unittest.TestCase`/`TestCase`): `Class.method`
  - pytest: `<path relative to project root>::<func>` or `<path>::<Class>::<func>`
  (`PythonBazelRunUtils.kt:114-148`). So: `bazel test ... --test_arg=tests/foo_test.py::TestX::test_y -- @//tests:foo_test`.
- Gutter eligibility: test function name identifiers in files belonging to a python TEST target; `if __name__ == "__main__":`
  keyword in a file that is the *main file* of a py_binary/py_test (main = `main` attr resolved in execroot, or
  `<targetName>.py` when neither main nor main_module set) — `PythonBazelRunUtils.kt:33-81`.
- Debug (`PythonBspDebugRunner`, `PythonDebugCommandLineState`, `PythonDebugUtils`): **not debugpy**; it uses
  PyCharm's pydevd (`PyDebugRunner`). Steps:
  1. `bazel build <common> <debug_flags> <python_debug_flags> <additionalBazelParams> --target_pattern_file=...`
     (`python_debug_flags` is deprecated, merge into `debug_flags`).
  2. From synced target data (`PythonBuildTarget.runnerScript`, `mainFile`, `imports`, `targetArgs`) compute:
     runfiles root `<runnerScript>.runfiles/_main`; `PYTHONPATH = runfiles/_main : runfiles/_main/<imports...> : <all site-packages dirs under runfiles (depth<=4)> [: existing]`;
     python binary from runfiles venv (`python3`/`python` or interpreter name) or the module SDK;
     working dir `runfiles/_main/<package path>` (fallback runfiles/_main);
     env `BAZEL_TARGET, BAZEL_WORKSPACE=_main, BAZEL_TARGET_NAME, TEST_SRCDIR=<runfiles>, TEST_WORKSPACE=_main, PYTHONPATH, IDE_PROJECT_ROOTS`.
  3. Run the script (runner script if it's a python script (shebang contains `python`), else main file) with
     interpreter option `-X frozen_modules=off`, params = target `args` + run-config args, under the Python debugger;
     `BazelPyDebugPositionConverter` maps runfiles paths back to workspace sources (`findRealSourceFile`).
  For an OpenIDEA port: same preparation, but launch via `debugpy` (DAP) — `python -X frozen_modules=off -m debugpy --listen ... <script> args`.

### 2.5 Go — `golang/intellij.bazel.golang.core/src`
- Run: `bazel run`. Test: `bazel test` with env `GO_TEST_WRAP_TESTV=1` prepended (`BazelGoTestHandler.kt:33-35,94-101`)
  -> `--test_env=GO_TEST_WRAP_TESTV=1` (makes rules_go print `-test.v` style output).
- Test filter (`BazelGoRunConfigurationProducer.kt`): `^<escaped name>$` where name is `TestFoo` or nested
  `TestFoo/sub/subsub` (from `t.Run("sub", ...)` chain); escape set `\ . + * ? ( ) | [ ] { } ^ $`.
  Package context (file-level/package gutter) -> no filter. `func main` in main package -> run.
  Rerun failed: `^A$|^B$` (top-level names only, `BazelGoTestRerunExtension`).
- Debug (Delve): before-run `ScriptPathDebugBeforeRunTaskProvider` (only for Debug executor):
  `bazel run <common> --script_path=<tmp> --test_sharding_strategy=disabled <debug_flags> --dynamic_mode=off --compilation_mode=dbg <user bazel flags> @//pkg:t`
  then parse script (`ExecutableInfo`) -> binary, cwd, env. Launch with GoLand's `dlv` (headless) on that binary
  (`GoRunWithDebugCommandLineState`/`GoTestWithDebugCommandLineState`) with env from script + run-config env;
  tests also get `TESTBRIDGE_TEST_ONLY=<filter or .*>` and `GO_TEST_WRAP=0` (run tests in the debugged process).
  Path mapping `BazelDlvPosConverterFactory`.
- Coverage: `BazelGoCoverageReportParser` (Go coverage format) in addition to LCOV.

### 2.6 C/C++ (CLion modules)
- Run/test: `bazel run` / `bazel test`. Test filter formats from `BazelCcTestFrameworkSupport.createTestFilter`:
  GoogleTest `Suite.Test:Suite2.Test2` (colon-joined patterns), Catch2 `case1,case2` (sections not filterable).
- Debug: `bazel run <common> --script_path=<tmp>.sh --test_sharding_strategy=disabled [--aspects=<intellij_cc_debug_aspect> --output_groups=+intellij-info,+intellij-debug] <debug_flags> <user bazel flags> @//t`
  then GDB/LLDB on the binary from the script. Offers to write `--compilation_mode=dbg` into `build_flags` (`clion/.../run/debug/projectView.kt:36`).

### 2.7 Script parser (reusable, very useful for Rust): `core/utils/ExecutableInfo.kt`
`bazel run --script_path` writes:
```
#!/bin/bash
cd <execroot> && \
  exec env \
    -u <NAME> \
    <NAME>=<value> \
  <command> "$@"
```
(Windows: `@echo off` / `cd /d <dir>` / `SET N=` / `SET N=v` / `<command> %*`). Parse bash words (single quotes, backslash escapes).
If env has `TEST_SRCDIR` it's a test: command = `<test-setup.sh> <binary-runfile-path> args...`; binary =
`TEST_SRCDIR/<TEST_WORKSPACE>/<cmd[1]>` (or `../repo/...` external; via MANIFEST when `RUNFILES_MANIFEST_ONLY=1`);
resolve relative vars (`TEST_SRCDIR, TEST_TMPDIR, XML_OUTPUT_FILE, TEST_UNDECLARED_OUTPUTS_DIR, ..., RUNFILES_DIR, JAVA_RUNFILES, PYTHON_RUNFILES, HOME`) against execroot,
set `BAZEL_TEST=1`, `GTEST_TMP_DIR=$TEST_TMPDIR`, `PATH=.:$PATH`, drop `TEST_UNDECLARED_OUTPUTS_MANIFEST/ZIP/ANNOTATIONS`;
cwd = `TEST_SRCDIR/<workspace>` unless `RUNTEST_PRESERVE_CWD`; create TEST_TMPDIR etc. dirs before launch.

### 2.8 Coverage (`misc/intellij.bazel.coverage`, `java/intellij.bazel.java.coverage`)
- `BazelCoverageProgramRunner` (Coverage executor): runs `bazel coverage ... --combined_report=lcov`; BEP
  `TestResult.test_action_output` named `test.lcov` -> `onPublishCoverageReport(path)` -> copied to
  `<coverage dir>/<n>`; `BazelCoverageRunner` loads every file via `BazelCoverageReportParser` EP
  (LCOV parser last; Go parser), paths resolved relative to project root; per-line hits merged with `max`.
- Java alternative (`BazelJavaAgentCoverageEngine`): when single non-wildcard target and `runWithBazel=false`,
  IntelliJ coverage agent via `--script_path` + `--wrapper_script_flag=--jvm_flag=-javaagent:...`; default
  filter = test class package (`BazelJavaRunConfigurationExtension.extendCreatedConfiguration`).

### 2.9 Starlark debugger (`core/debug/**`)
Action "Starlark Debug" (`StarlarkDebugAction`) on a target -> temporary "Remote Starlark Debug" config ->
`StarlarkDebugRunner`: choose free port, run `bazel build --nobuild --experimental_skylark_debug
--experimental_skylark_debug_server_port=<port> <target>` in background, connect socket (registry
`bazel.starlark.debug.socket.attempts`=25 x `...interval`=400 ms), speak Bazel's `starlark_debugging.proto`
(length-delimited) — breakpoints type `StarlarkBreakpointType`, evaluator, stack frames.

### 2.10 Synthetic run targets (behind registry `bazel.run.synthetic.enable`, default false)
Run `main` of a class that is only in a *library* target: `SyntheticRunConfigurationProducer` + before-run
`GenerateSyntheticTargetRunTaskProvider` writes `.bazelbsp/synthetic_targets/<escaped orig label>/<escaped main class>/BUILD`:
```
load("@rules_java//java:defs.bzl", "java_binary")
java_binary(name = "synthetic_binary", main_class = "<fqcn>", runtime_deps = ["<orig label>"])
```
(`javacore/java/run/JavaSyntheticRunTargetTemplateGenerator.kt`; Kotlin analog) and runs `@//.bazelbsp/synthetic_targets/...:synthetic_binary`
(escape `[^A-Za-z0-9_]` -> `_`). Config name "`<label> (synthetic)`".

### 2.11 Build (Build Project / Build Module / Build Target)
- `BazelProjectTaskRunner` (`core/buildTask/BazelProjectTaskRunner.kt`) handles IDE "Build" of modules: targets from
  `TargetsToBuildProvider` EP (default: module's target label; Go/C++ providers), `runBuildTargetTask` ->
  `bazel build ... --keep_going --target_pattern_file=...`. Redo action reruns through ProjectTaskManager (hotswap).
- `BuildTargetAction` ("Build Target", icon Build tool window): if a module exists for the label, via ProjectTaskManager;
  else `runBuildTargetTask(listOf(label))`.
- After build, if hard links of outputs failed, VFS async refresh.

---

## 3. Build console, BEP parsing, problem reporting

### 3.1 Consoles (`core/ui/console/*`)
`ConsoleService` gives two `TaskConsole`s: `syncConsole` (on IntelliJ Sync view) and `buildConsole` (Build view).
A task: `startTask(taskId, title, message, cancelAction, redoAction, showConsole=ALWAYS|ON_FAIL|NEVER)`, subtasks,
`addMessage`, `addDiagnosticMessage(taskId, path, line, col, severity, message)`, `finishTask(status)`. Titles:
"Build"; messages "Building `<label>`...", "Building N targets...", "No targets to build. Skipping.".
Bazel stdout/stderr text of build/sync tasks goes to the task output (PTY-aware). `isBuildInProgress()` disables
sync actions while building.

### 3.2 BEP pipeline (`backend/server/bep/*`, `backend/server/sync/ExecuteService.kt:61-117`)
1. Temp file `bazel-bep-output*`; command gets `--build_event_binary_file=<file> --build_event_binary_file_upload_mode=wait_for_upload_complete --bes_outerr_buffer_size=10`
   (no `--build_event_publish_all_actions` to save memory).
2. `BepReader` tails the file concurrently: length-delimited `BuildEventStreamProtos.BuildEvent` messages, poll 10 ms,
   30 s timeout after bazel exits; records `started.server_pid` (used to kill the bazel *server* on cancel if registry
   `bazel.kill.server.on.cancel`).
3. `BepServer.handleBuildEventStreamProtosEvent` dispatch (l.113-131), custom handlers first (EP `bepEventHandlerProvider`):
   - `started`: reset, record bazel version, `isTest` if command is `test`/`coverage`.
   - `optionsParsed`: store cmdline.
   - `progress`: strip ANSI; `BuildProgressParser` turns stderr lines into progress text/fraction
     (regex `\[(?<progress>[.,0-9]+)\s*/\s*(?<total>[.,0-9]+)]\s*(?<details>.*)` and `Loading:`/`Analyzing:` phase lines,
     timestamp prefix `(hh:mm:ss) ` stripped). Also detects "analysis cache discarded" warnings (FUS).
   - `buildMetrics`: stored (action cache stats, analysis time).
   - `action` (ActionExecuted): read stderr (file URI or inline contents), strip ANSI, run `DiagnosticsService`
     parsers -> `onBuildPublishDiagnostics`. If action failed and nothing parsed -> generic error diagnostic
     "`<label>`: action failure for `<primary output>`\n<stderr>". In SYNC context errors are demoted to warnings.
   - `namedSetOfFiles`, `completed` (TargetComplete): store output groups per target (used for sync and `infoFiles`).
   - `aborted`: ignore NO_ANALYZE/NO_BUILD/SKIPPED; REMOTE_ENVIRONMENT_FAILURE/INCOMPLETE as warning; else error
     diagnostic "`<reason>: <label>`\n<description>"; description-less aborts grouped by root cause and emitted at finish;
     invalid user patterns in sync -> warning + hint to fix the project view.
   - `testResult` (only when isTest): `test.lcov` -> coverage report; cached `test.log` -> `onCachedTestLog`;
     `test.xml` -> `TestXmlParser.parseAndReport` (3.4); when nothing reported, one synthetic test node per target
     with status (PASSED/failed/ignored for NO_STATUS/INCOMPLETE/REMOTE_FAILURE/FAILED_TO_BUILD/TOOL_HALTED).
   - `finished`: `BazelStatus.fromExitCode`; non-success -> diagnostic "Build result: `<name> (<code>)`\n<failureDetail>";
     `onBuildTaskFinish`.
4. Paths in BEP files are resolved by `BazelPathsResolver` (`file://` URIs; `--build_event_binary_file_path_conversion=false` for tests).

### 3.3 Diagnostics parsers (`backend/server/diagnostics/*`)
`DiagnosticsParserImpl` applies, until a parser consumes lines: `CompilerDiagnosticParser`,
`IntelliJRunnerOutputParser`, `Scala3CompilerDiagnosticParser`, `AllCatchParser`. Command-line output mode uses
`BazelOutputMessageParser`. Dedup by (file, message, position).
- `CompilerDiagnosticParser` header regex: `^(<path>):(\d+)(?::(\d+))?: ([a-zA-Z ]+): (.*)$` (`path` =
  `(?:[a-zA-z]:[\/\\])?[^:\r\n]+`); following indented lines / caret `^` lines appended; column from caret if missing;
  level `warning` -> WARNING else ERROR. Covers javac, kotlinc, gcc/clang, go.
- `BazelOutputMessageParser`: `^(?:\(\d\d:\d\d:\d\d\)\s)?ERROR:\s*(.*)$` + continuation lines; location from
  `<path>:<line>:<col>: msg` or Starlark `File "<f>", line N, column M`.
Diagnostics are shown both in the Build view and as editor problems (published via task events).

### 3.4 Test results (`backend/run/testResults/TestXmlParser.kt`)
Parse JUnit XML (`<testsuites><testsuite><testcase>` with `error`/`failure`/`skipped`, `system-out`, `time`),
build a tree (suites split on `/`/`.` separators where appropriate, collapse single-child chains), emit TeamCity
service messages: `testSuiteStarted name locationHint`, `testStarted`, `testFailed message details type`,
`testIgnored`, `testStdOut/testStdErr`, `testFinished duration`, `testSuiteFinished`. Fallback parser for
incomplete suites (`IncompleteTestSuiteParser` EP, e.g. JUnit5 visual output). Location hints:
- Java/Kotlin: `java:suite://<fqcn with $ for nesting>` and `java:test://<fqcn>/<method>`
  (`javacore/testing/BazelJavaTestLocationHintProvider.kt:67-70`).
- Go: `gotest://<importpath>#<Test>/<sub>`.
- Default: `file://<path>:<line>` from testcase `file`/`line` attributes (pytest xunit1).
Rerun-failed reconstructs filters from these hints (JVM: `jvmTestFilterFromLocationUrl`, joined with `|`).

### 3.5 Console hyperlink filters
- `BazelBuildTargetConsoleFilter` (`core/ui/console/bazel/...`): finds labels `(@|@@repo)?//pkg:target` in any console
  line and links to the rule definition in the BUILD file.
- `AbsoluteAndRelativePathsConsoleFilter`: absolute and workspace-relative paths, optional `:line:col` or ` (line:col)`.

---

## 4. Mapping source file / element -> target -> test filter

### 4.1 File -> targets (`backend/target/TargetStorage.kt:150-163`)
- `getTargetsForFile(file)`: targets whose sources include the path (from sync).
- `getExecutableTargetsForFile(file)`: if any direct target is executable, those; else, for each direct (library)
  target, `ExecutableTargetsIndex.executableTargetsFor(label)`.
- Executable index (`backend/sync/workspace/snapshot/ExecutableTargetsComputer.kt`): reverse-dependency walk; a
  target that is itself executable maps to itself; else prefer direct dependents in the **same package** that are
  executable; else recurse through dependents, capped at **5** results (`MAX_EXECUTABLE_TARGET_IDS`).

### 4.2 Gutter flow (IntelliJ mechanics to reproduce)
- The platform's language plugins (JUnit, Kotlin, Python, Go, CIDR) draw the run gutter icons on test
  classes/methods/main; Bazel contributes `MultipleRunLocationsProvider` `BazelContainingTargetsLocationsProvider`
  (`core/ui/gutters/BazelContainingTargetsLocationsProvider.kt`) which turns each PSI location into one
  `BazelRunLocation(target, original)` **per candidate target** (direct targets + executable dependents filtered by
  `BazelEntryPointMatcher`), so the popup shows "Run 'target'" per target.
- `BazelEntryPointMatcher` (`javacore/java/ui/gutters/JvmEntryPointMatcher.kt`): for JVM, compares the element's
  enclosing class binary names with target `test_class`/`main_class` (or derived from path like rules_java/rules_kotlin
  do). YES/NO/UNSURE; if nothing says YES keep all.
- Producers (`BazelRunConfigurationProducer` subclasses) compute a `GutterAction(testFilter, programArguments, env,
  additionalLocationString)` and apply it to the handler state.
- Non-Bazel producers that would bypass bazel are suppressed in Bazel projects (`core/run/RunConfigurationProducersDisabler.kt`:
  Gradle, Application, AbstractJavaTestConfigurationProducer, Kotlin JUnit/Run, Python run/test/tox, Go, CMake, CIDR, Spring Boot, Ktor, Micronaut, Quarkus, Android...).

### 4.3 Test filter formats (exact)
| Language | Element | Filter (`--test_filter=`) | Source |
|---|---|---|---|
| Java/Kotlin/Scala | class | `com.foo.Outer.Inner` (`$` replaced by `.`) | `javacore/java/ui/gutters/BazelJavaRunConfigurationProducer.kt:61-73` |
| Java/Kotlin | method | `com.foo.FooTest.testBar$` (trailing `$` regex anchor) | same |
| Java main | main method/class | none (run) | same l.26 |
| Kotlin | uses `KotlinPsiHeuristics.getJvmName` for class, light method | same format | `kotlin/.../BazelKotlinRunConfigurationProducer.kt` |
| JVM rerun failed | n tests | `A.b$|C.d$|E` | `javacore/jvm/run/DefaultJvmTestRerunExtension.kt` |
| Go | `TestX`, subtest | `^TestX$`, `^TestX/sub$` (regex-escaped) | `golang/.../run/BazelGoRunConfigurationProducer.kt:62-92` |
| Python | test function | none; `--test_arg=<relpath>::[Class::]func` (pytest) or `Class.func` (unittest) | `python/.../run/PythonBazelRunUtils.kt:114-148` |
| GoogleTest | test(s) | `Suite.Test[:Suite.Test2]` | `clion/intellij.bazel.clion.test.google/...GoogleTestSupport` |
| Catch2 | test case(s) | `case1,case2` | `clion/intellij.bazel.clion.test.catch/...CatchTestSupport` |
| Directory (project tree) | dir | no filter; target `@//dir/...:all` ("Tests in 'dir'") | `core/ui/projectTree/action/BazelAllTestsInDirectoryRunConfigurationProducer.kt`, `backend/workspace/BazelRepoMappingUtils.kt:56` |

When run via `--script_path`, the filter is passed as env `TESTBRIDGE_TEST_ONLY` instead of the flag.

---

## 5. "Run with Bazel" line markers in BUILD files

`core/ui/gutters/StarlarkRunLineMarkerContributor.kt` (registered `runLineMarkerContributor language="Starlark"`):
- On the IDENTIFIER of a **top-level** call expression statement in a file whose name is a BUILD file
  (`BUILD`, `BUILD.bazel`) with a `name = "..."` argument.
- Label = `calculateLabel(project, file, name)` (package from file location / repo mapping).
- Kind: from synced target info, else guessed from the rule function name (`*_test`, `*_binary`, ...). Tags from info or the
  call's `tags` arg.
- Actions: always `BuildTargetAction` ("Build Target"); if executable: one action per registered executor
  (Run, Debug, Coverage, Profile...) via `getExecutorActions(BazelRunLocation(project, target))`
  (`ExecutorActionsUtil.kt`). Icon: Run (green arrow) if there's any run action, else Compile icon.
- These executor actions go through `BazelRunConfigurationFromTargetProducer` (empty GutterAction -> plain target config).
- Devkit monorepo variant `MonorepoStarlarkRunLineMarkerContributor`.

---

## 6. Bazel tool window (target tree)

Registration: `<toolWindow id="Bazel" anchor="right" canCloseContents="false" icon=BazelPluginIcons.bazelToolWindow
factoryClass=BazelAllTargetsWidgetFactory>` (core xml:287). Only for Bazel projects; force-shown once so the stripe
button appears. Also `registerBazelToolWindow` when linking a project later.

Content (`core/ui/widgets/tool/window/**`):
- Toolbar (`components/BazelToolWindowPanel.kt`): group `Bazel.ActionsToolbar` (Resync, Build-and-Resync) |
  Filter popup (`FilterActionGroup`: "Show all targets" / "Show runnable targets" (BINARY) / "Show testable targets" (TEST)) |
  "Open Bazel settings" | `Bazel.OpenProjectViewFile` ("Open project view file in editor").
- Search bar (`SearchBarPanel`): placeholder "Search targets (Ctrl/Cmd+F)", toggles Match case (Alt+C), Regex (Alt+X),
  "Display search results as a tree", clear; typing in the tree focuses search; Down moves to tree.
- Tree (`BuildTargetTree`): only targets of the **main workspace** (`isWorkspace(repoMapping)`), deduplicated,
  filter applied, search on full label and short label, sorted by short label. Tree mode: path = `[repoName] + package
  segments`, leaf name = target name (folder icon / Bazel icon); list mode: flat short labels. Matching nodes expanded
  and highlighted. Empty: "No targets to show" / "No matching targets found". Updates throttled 300 ms on target storage changes.
- Double-click target: TEST/BINARY -> create temp run config via preferred producer and Run; others -> Build.
- Context menu on target (`LoadedTargetsMouseListener.calculatePopupGroup`): Copy Target Label (Ctrl/Cmd+C, copies short
  label), Build Target, Run/Debug/Coverage/... executor actions, Jump to BUILD file (EditSource shortcut, F4),
  Starlark Debug.
- Context menu on directory node: "Resync Directory" (if resyncable) + executor actions on the PSI directory
  (=> "Run all tests in dir" via `BazelAllTestsInDirectoryRunConfigurationProducer`).

---

## 7. Actions (all registered in XML) and programmatic actions

### 7.1 `intellij.bazel.core.xml` `<actions>` (l.685-807)
| id | class | text (bundle) | placement / shortcut | behaviour |
|---|---|---|---|---|
| `Bazel.ResyncAction` | `action.registered.ResyncAction` | "Resync project" (`resync.action.text`), icon `/icons/resync.svg` | in group `Bazel.ActionsToolbar` | `ProjectSyncService.sync(Full(build=false, phased=false))`; disabled during sync/build |
| `Bazel.BuildAndResyncAction` | `BuildAndResyncAction` | "Generate sources and resync project", icon `/icons/buildAndResync.svg` | `Bazel.ActionsToolbar` | `sync(Full(build=true, phased=false))` |
| `Bazel.NewBazelPackageAction` | `NewBazelPackageAction` | "Bazel Package" / "Create a new Bazel package" | `NewGroup` after `NewDir` | popup for dir name (dots allowed), creates dirs + empty `BUILD.bazel`, opens it |
| `Bazel.ResyncFilesAction` | `sync.action.ResyncFilesAction$XmlRegistered` | "Resync File(s)" / "Resync Directory(ies)" / "Resync Selected Files and Directories", icon bazelReload | `ProjectViewPopupMenu` last, `EditorTabPopupMenu` last | `sync(Files(paths, build=false))` for selected dirs and BUILD files; needs trusted project |
| group `Bazel.ActionsToolbar` | — | — | used by tool window toolbar | Resync + BuildAndResync |
| (no id) | `settings.LoadProjectViewFileAction` | "Load Project View", icon `/icons/bazel.svg` | `EditorPopupMenu`, `ProjectViewPopupMenu` | on a `.bazelproject` that isn't the current one: close & reopen project with that project view |
| (no id) | `ui.widgets.CopyTargetIdAction` | "Copy Target Label" | `EditorPopupMenu`, `EditorTabPopupMenu`; shortcut `ctrl alt G` then `H` | in BUILD file on rule name/`name=` value: label of that rule; in a source file: label of its target (chooser popup if several) — copies short label |
| `Bazel.JumpToBuildFile` | `ui.widgets.BazelJumpToBuildFileAction$XmlRegistered` | "Jump to BUILD file" | `EditorPopupMenu`, `EditorTabPopupMenu`; `ctrl alt G`, `J` | target of current file (chooser if several) -> open BUILD file at the call whose `name` has longest common prefix with the target name |
| `Bazel.ImportExternalProject` | `flow.open.actions.LinkBazelProjectFromScriptAction` | "Load Bazel Project" | `ProjectViewPopupMenuSettingsGroup`, `EditorPopupMenu` | visible in non-Bazel projects on WORKSPACE/MODULE.bazel/`.bazelproject`; reopen as Bazel project |
| `Bazel.AddToProjectViewDirectoriesAction` | `...projectViewDirectories.AddToProjectViewDirectoriesAction` | "Add to {projectview} Directories Section" | via group `Bazel.ModifyProjectViewDirectories` in `ProjectViewPopupMenu` | edits `directories:` section of project view (adds `.` if empty, removes `-dir` if excluded) |
| `Bazel.ExcludeFromProjectViewDirectoriesAction` | `...ExcludeFromProjectViewDirectoriesAction` | "Exclude from {projectview} Directories Section" | same group | adds `-dir` |
| `Bazel.OpenProjectViewFile` | `action.registered.OpenProjectViewAction` | "Open project view file in editor" | tool window toolbar | refresh project tree, open `project.projectViewFile` |
| group `Bazel.ModifyProjectViewDirectories` | | | `ProjectViewPopupMenu` last | |
| `Bazel.RefreshBcrModules` | `languages.starlark.bazel.bzlmod.RefreshBcrModulesAction` | "Refresh BCR modules" (StarlarkBundle) | — | refetches Bazel Central Registry module list (completion in MODULE.bazel); balloon on success/failure |
| group `Bazel.DiagnosticTools` (in `HelpDiagnosticTools`) | | | | |
| `Bazel.ToggleBazelLogAction` | `ToggleBazelLogAction` | "Collect Bazel Logs" | Help > Diagnostic Tools | toggles registry `bazel.enable.log` |
| `Bazel.ShowBazelLogAction` | `ShowBazelLogAction` | "Show Bazel Log in Finder/Explorer" | Help > Diagnostic Tools | reveals `<IDE log dir>/bazel-logs/bazel.log` (each bazel argv + env, masked secrets) |

### 7.2 `intellij.bazel.clion.core.xml` `<actions resource-bundle="messages.BazelCLionCoreBundle">`
Group `Bazel.CLion.DebugActions`: `Bazel.CLion.DebugBazelConfiguration` ("Bazel Info: Configuration Data"),
`Bazel.CLion.DebugExcrootVFS` ("Bazel Info: Execroot VFS"), `Bazel.CLion.DebugOCResolveContext`
("Bazel Info: OC Resolve Context"), `Bazel.CLion.DebugTargetInfo` ("Bazel Info: Target").

No other module xml defines `<actions>`.

### 7.3 Programmatic (non-XML) actions
| class | text | where |
|---|---|---|
| `runnerAction.BuildTargetAction` | "Build Target" | BUILD gutter, tool window, status widget popup |
| `LineMarkerActionWrapper(ExecutorAction)` per executor | "Run 'X'", "Debug 'X'", "Run 'X' with Coverage", ... | same |
| `debug.actions.StarlarkDebugAction` | "Starlark Debug" | tool window, status widget |
| `ui.widgets.tool.window.actions.CopyTargetIdAction` | "Copy Target Label" | tool window, status widget |
| `BazelJumpToBuildFileAction.NonXmlRegistered` | "Jump to BUILD file" | tool window, status widget |
| `ResyncFilesAction.NonXmlRegistered` | "Resync Directory" | tool window dir node |
| `FilterActionGroup` + 3 toggles, settings action | | tool window toolbar |
| `BazelRerunFailedTestsAction` | Rerun Failed Tests | test console |
| `runnerAction.BaseRunnerAction` | executor text | (base for run-from-target actions) |
| Editor notification links | "Generate sources and resync project", "Open project view file in editor", "Resync file", "Resync project" | banners (section 9) |

---

## 8. Settings

### 8.1 Project settings page "Bazel" (`projectConfigurable id="bazel.project.settings" parentId="build.tools"`)
`core/ui/settings/BazelProjectSettingsPanel.kt` (`BazelProjectSettingsConfigurable`):
- "Project View Path:" read-only label (current project view) + comment "To open another project view as a project,
  right-click it in the Project tool window and select **Load Project View**".
- "Buildifier Executable Path:" file chooser; placeholder "Auto-detected: <path>" (`BuildifierUtil.detectBuildifierExecutable`);
  validation: absolute, no trailing space, exists, executable; revert button.
- "Run buildifier on file save" checkbox (default true).
- + configurables from EP `org.jetbrains.bazel.bazelGeneralSettingsProvider`.
State: `BazelProjectSettingsService` in workspace file (`buildifierExecutablePathUri`, `runBuildifierOnSave`).

**There is no "bazel binary path" setting in the UI.** The bazel executable comes from project view `bazel_binary:`
(relative to workspace root), else PATH/bazelisk (section 11).

Child page "Experimental Settings" (`bazel.experimental.project.settings`): providers of
`org.jetbrains.bazel.bazelExperimentalSettingsProvider`; JVM one (`BazelJVMExperimentalSettingsProvider`):
"Enable HotSwap for Java/Kotlin" (default true), "Enable Kotlin coroutine debug" (default true). State
`BazelJVMProjectSettingsService` (workspace file).

### 8.2 Application page "Advanced Settings" (`applicationConfigurable id="bazel.application.settings" parentId="bazel.project.settings"`)
`core/ui/settings/BazelApplicationSettingsPanel.kt`: "Updates Settings" > "Update Channel:" (Release/EAP/Nightly plugin repos);
"Proxy" > "Forward IDE proxy settings to Bazel" (+ status label, link "Configure IDE proxy…");
"Experimental Settings" > "Enable phased sync". State `BazelApplicationSettingsService`
(`updateChannel=RELEASE, enablePhasedSync=false, forwardProxySettings=false`).

### 8.3 Project view file (the main "settings" for a Bazel project)
Sections (keys in `commons/languages/projectview/ProjectViewExtensions.kt`, registered in
`intellij.bazel.projectview/src/.../ProjectViewSectionProvider.kt`):
`directories`, `targets`, `derive_targets_from_directories`, `build_flags` (added to every build/run/test),
`sync_flags`, `debug_flags` (added to debug builds), `python_debug_flags` (deprecated), `bazel_binary`,
`allow_manual_targets_sync`, `aspects_attrs`, `drop_no_ide`, `import_depth`, `enabled_rules`, `shard_sync`,
`target_shard_size` (1000), `sharding_approach`, `import_run_configurations` (XML run configs imported on sync;
Google-plugin `BlazeCommandRunConfigurationType` converted, `$PROJECT_DIR$/..` -> project root),
`gazelle_target`, `run_config_run_with_bazel`, `test_sources`, `dot_idea_directory_location`, `index`
(+ deprecated `index_all_files_in_directories`, `index_additional_files_in_directories`), `import`/`try_import`.

### 8.4 Registry keys (`intellij.bazel.commons.xml`) relevant to run/UI
`bazel.use.pty` (true), `bazel.run.config.run.with.bazel` (true), `bazel.kill.tree.on.cancel` (true),
`bazel.kill.server.on.cancel` (false), `bazel.enable.log` (false), `bazel.log.mask.secrets` (true),
`bazel.run.synthetic.enable` (false), `bazel.run.synthetic.disable.visibility.check` (false),
`bazel.highlight.unsynced.source.files` (true), `bazel.highlight.ignored.source.files` (true),
`bazel.project.auto.open.if.present` (false), `bazel.build.project.on.sync` (false), `bazel.enable.jvm.fastbuild` (false),
`bazel.starlark.debug.socket.attempts` (25), `bazel.starlark.debug.socket.interval` (400),
`bazel.query.on.file.events` (false), `bazel.hard.link.output.files` (true), plus sync-related ones.
CLion: `bazel.clion.enable` (true), `bazel.clion.deep.project.scan`, `bazel.clion.fallback.config`.

---

## 9. Notifications, banners, decorations

Notification groups (core xml): `Bazel` (STICKY_BALLOON), `BazelPlugin` (BALLOON; used by `BazelBalloonNotifier`
info/warn/error; e.g. Go debug script failures "go.debug.prepare.failed.*", BCR refresh), `BazelSlowPlugins` (BALLOON).

Editor notification banners:
- `BuildAndResyncOnUnresolvedImportNotificationsProvider`: warning "Unresolved imports detected" + link
  "Generate sources and resync project" (full sync with build) + close (per file). Only when not syncing, build-on-sync off,
  dependencies complete, smart mode, and an `UnresolvedImportChecker` (Java/Kotlin/C++) finds unresolved imports.
  Refreshed by a post-sync hook.
- `BazelSourceFileNotificationProvider` ("unsynced" source files): "The source file is not in the current sync scope,
  please modify the project view file or BUILD file to sync it." + "Open project view file in editor" + "Resync file"
  (sync `Files([file])`) or "Resync project".
  Condition `showAsUnsyncedSourceFile` (`core/ui/status/BazelFileStatusDecorator.kt`): file under project root, known
  language extension, not syncing, not ignored (`.bazelignore`), not excluded, not a resource root, targets loaded, and
  `getTargetsForFile(file)` empty.
Decorations: editor tab color (light `#FCEAEA` / dark `#5E3838`) and tab title suffix "(not in sync scope)" for
unsynced files; project-tree: unsynced -> grey italic suffix + background; `.bazelignore`d -> foreground `#9F6B00`;
directories containing BUILD/WORKSPACE/MODULE/.bazelversion files get the Bazel folder icon; current project view file
bold + " selected"; extra tree nodes "Excluded Directories" and "Unimported Directories" (`BazelTreeStructureProvider`).

---

## 10. Status bar widget

`statusBarWidgetFactory id="BazelFileTargetsWidget"` (`core/ui/widgets/fileTargets/BazelFileTargetsWidget.kt`),
display name "File Targets", enabled by default, only in Bazel projects.
- Text: short label of the **first** target containing the current editor file; tooltip "Check targets available for
  the file"; inactive (icon only, tooltip "Open a file to see available targets") when none.
- Click: popup titled "Targets Available For The File": a submenu per direct target, separator, a submenu per
  executable dependent target (from 4.1). Each submenu: Copy Target Label, separator, Build Target, executor actions
  (Run/Debug/...), separator, Jump to BUILD file, Starlark Debug.
- Refreshed on startup and after sync (`BazelFileTargetsWidgetSyncHook`).

Also: Search Everywhere contributor "Bazel" (`LabelSearchEverywhereContributor`) to find targets by label.

---

## 11. Bazel executable resolution and bazelisk download

`commons/workspace/BazelExecutableProvider.kt`: EP `org.jetbrains.bazel.bazelExecutableProvider`, first non-null wins,
else error "Failed to find bazel executable: 'bazel'/'bazelisk' is not on PATH and bazelisk could not be downloaded".
Order in `BazelRunner.create`: project view `bazel_binary` (resolved against workspace root) overrides everything.

`intellij.bazel.bazelisk/src/.../BazeliskDownloadingBazelExecutableProvider.kt` (only provider):
1. Unless a forced download is configured (`BazelApplicationContextService.forcedBazeliskDownload`, default `Off`),
   look up `bazel` then `bazelisk` in the **login interactive shell PATH** (`BazelEnvironmentService.findInPath`;
   directory order first; Windows only `<name>.exe`).
2. Else download Bazelisk **1.30.0** from
   `https://github.com/bazelbuild/bazelisk/releases/download/v1.30.0/bazelisk-<os>-<arch>[.exe]`
   (`os` in darwin/linux/windows, `arch` amd64/arm64) with **pinned SHA-256** (`commons/sync/environment/BazeliskDownload.kt:33-42`):
   - darwin-amd64 `a0e6468b0c6b812f782d8cbfb05824121f6980c0bd70aaa1774fb8272bb7b2ad`
   - darwin-arm64 `555d2ff912ccd336d0060bdb5251ef2f62629c6f8fbadb59005a45d5625793ec`
   - linux-amd64 `a248ae2b2b62b5baebb748f6fba7203bff1a27e5d01b55399a8406744cb539e8`
   - linux-arm64 `b2bcc040c213b44586b121bda6d983c35df121b917c3a7a66fb16f2fa0df1a4f`
   - windows-amd64.exe `5d14a31e9d8a363c48ba1900dbd56764d730835232eb0d113cce255856ffe3ef`
   - windows-arm64.exe `cb832b1d157e0dc5f89108da426f9c6fe087f5b15873e072480ec49cc5afe488`
3. Cache: `<IDE system dir>/bazel-plugin/bazelisk-1.30.0`; reused if checksum matches. Download to a temp file in that
   dir, 3 attempts with backoff 2 s * attempt, verify checksum, chmod +x, atomic move. Background progress
   "Downloading Bazelisk" with steps.

---

## 12. Onboarding / opening a project

- `BazelProjectOpenProcessor` (`core/flow/open/BazelProjectOpenProcessor.kt`): `canOpenProject(file)` = walking up from
  the file finds a workspace dir (unless dir has `.idea` and auto-open registry is off). Accepts opening via a dir,
  `MODULE.bazel`, `WORKSPACE`, `WORKSPACE.bazel`, `WORKSPACE.bzlmod`, `BUILD`, `BUILD.bazel`, `MODULE.bazel.lock`, or any
  `*.bazelproject`; other regular files are rejected (`findProjectFolderFromFile`, `core/flow/open/utils.kt:35-44`).
  Workspace file probe order: `MODULE.bazel`, `WORKSPACE`, `WORKSPACE.bazel`, `WORKSPACE.bzlmod`
  (`Constants.WORKSPACE_FILE_NAMES`). Stops at filesystem root and temp dir.
- Root normalization (`ResolvedProjectRoot.from`): real path (symlinks resolved, as Bazel does). "Project identity
  file" = the selected `.bazelproject` if non-default, else the workspace file (so reopening via different files reuses caches).
- Project view selection (`intellij.bazel.projectview/.../ProjectViewFileLocalizer.kt:35-93`):
  1. the opened file if it's `*.bazelproject`; 2. system property `bazel.project.view.file.path`;
  3. `<root>/.bazelproject`; 4. `<root>/projectview.bazelproject` (legacy);
  5. `<root>/.bazelbsp/.bazelproject`, created if missing from template `tools/intellij/.managed.bazelproject` if present
     else:
     ```
     # This project view file may be overwritten by the Bazel plugin.
     # To use it as default, place it in the Bazel module or workspace root directory.
     # For more options, see project view file documentation: https://www.jetbrains.com/help/idea/bazel-project-view.html

     derive_targets_from_directories: true
     directories: .
     ```
     (must stay inside root; `CREATE_NEW`, never overwrites).
- Open: `isNewProject=false`, no module created, project root = workspace; after open the project view is opened in an
  editor tab (not focused) and target caches warm up. `.idea` location customizable (`projectStorePathCustomizer`,
  project view `dot_idea_directory_location`); IML stored externally.
- `OpenBazelProjectAndSyncStartupActivity` (projectPreInit): optional auto-link when registry
  `bazel.project.auto.open.if.present`; ensure project view loaded; register root content; remove VCS mappings
  pointing into bazel output dirs.
- `BazelStartupActivity`: update widget, init services, and **auto-sync** if target storage empty, workspace model not
  loaded from cache, or `execroot` (from last `bazel info`) missing: `sync(Full(build = registry bazel.build.project.on.sync,
  phased = app setting enablePhasedSync))`.
- `BazelUnlinkedProjectAware` (external-system "Load Bazel project" banner in non-Bazel projects with workspace files);
  `LinkBazelProjectFromScriptAction`; `LoadProjectViewFileAction`; all use `closeAndReopenAsBazelProject`.
- `LegacyIjwbMigrationActivity`: migrates Google plugin (`.ijwb`) projects. `BazelTrustedProjectsLocator`.
- `BazelSymlinkExcludeStartupActivity` / `BazelDirectoryIndexExcludePolicy`: excludes `bazel-*` convenience symlinks
  (scan depth registry `bazel.symlink.scan.max.depth`=2).
- New project wizards: Java/Kotlin "Bazel" build system (`newProjectWizard.java.buildSystem`, `...kotlin.buildSystem`).

Sync scopes for actions (`core`/`backend` `sync/ProjectSyncScope.kt`): `Full(build, phased)`, `Targets(patterns, build)`,
`Files(files, build)` (may be demoted to full).

---

## 13. Extension points

### 13.1 IntelliJ (and other plugin) EPs used — all module XMLs (`<extensions defaultExtensionNs=...>`)
Generated by parsing every `*/resources/*.xml` with `<idea-plugin>` (test modules excluded):

`com.intellij.`: actionOnSave, activityTracker, additionalLibraryRootsProvider, additionalTextAttributes, annotator,
applicationConfigurable, applicationService, applicationSettings, attachSourcesProvider, colorSettingsPage,
commandLineInspectionProjectConfigurator, completion.confidence, completion.contributor, configurationType,
consoleFilterProvider, coverageEngine, coverageRunner, daemon.changeLocalityDetector, directoryIndexExcludePolicy,
directoryProjectConfigurator, documentationProvider, editorNotificationProvider, editorTabColorProvider,
editorTabTitleProvider, enterBetweenBracesDelegate, enterHandlerDelegate, execution.processHandlerPidProvider,
extendWordSelectionHandler, externalIconProvider, externalSystemUnlinkedProjectAware, fileBasedIndex, fileType,
findUsagesHandlerFactory, formattingService, java.createClassActionAvailabilityOverride, lang.braceMatcher,
lang.commenter, lang.elementManipulator, lang.fileViewProviderFactory, lang.findUsagesProvider, lang.foldingBuilder,
lang.inspectionSuppressor, lang.jvm.bytecodeAnalysisSuppressor, lang.parserDefinition, lang.psiStructureViewFactory,
lang.quoteHandler, lang.syntaxHighlighterFactory, langCodeStyleSettingsProvider, librarySourcesMismatchSuppressor,
lineIndentProvider, localInspection, lookup.charFilter, moduleRendererFactory, multiHostInjector,
multipleRunLocationsProvider, multiverse.codeInsightContextPresentationProvider, newProjectWizard.java.buildSystem,
newProjectWizard.kotlin.buildSystem, notificationGroup, obsoleteStorage, platform.backend.documentation.linkHandler,
platform.backend.documentation.lookupElementTargetProvider, platform.backend.documentation.psiTargetProvider,
platform.backend.documentation.targetProvider, platform.rpc.backend.remoteApi, postStartupActivity,
profiler.javaProfilerStarterExtension, programRunner, projectConfigurable, projectModelModifier, projectOpenProcessor,
projectPreInit, projectService, projectSettings, projectStorePathCustomizer, projectTaskRunner,
projectViewNodeDecorator, protobuf.fileResolveProvider, psi.clsCustomNavigationPolicy, psi.referenceContributor,
refactoring.moveHandler, referencesSearch, registryKey, renameInputValidator, renamePsiElementProcessor,
runConfigurationExtension, runConfigurationProducer, runConfigurationProducerSuppressor, runLineMarkerContributor,
search.optionContributor, searchEverywhere.itemsProviderFactory, searchEverywhereContributor,
statistics.collectorExtension, statistics.counterUsagesCollector, statistics.projectUsagesCollector,
statistics.validation.customValidationRule, statusBarWidgetFactory, stepsBeforeRunProvider, targetElementEvaluator,
toolWindow, toolWindowAllowlist, toolWindowExtractor, treeStructureProvider, trustedProjectsLocator, typedHandler,
usageTypeProvider, useScopeEnlarger, useScopeOptimizer, vcsRootErrorFilter, vfs.asyncListener,
watchRootExcludePolicy, workspaceModel.fileIndexContributor, xdebugger.breakpointType.
Listeners: `ExecutionListener` (`SyntheticRunExecutionListener`), `BulkFileListenerBackgroundable`
(`BazelFileEventListener`), `RunManagerListener` (C++), `RemoteClientSessionListener` (remote dev).

Other namespaces: `com.goide.` dlv.positionConverterFactory, importResolver, packageFactory, sdk.targetSdkVersionProvider;
`Pythonid.` canonicalPathProvider, importCandidateProvider, importResolver, pythonPackageManagerProvider;
`cidr.` debugger.debugProfilesEnabler, lang.compilerKindProvider, lang.followSymlinkRootsProvider,
projectModel.{deepProjectScanDisabler, fallbackConfigDisabler, ocWorkspaceStorageCustomizer, resolveConfigurationChooser, resolveConfigurationDisplayNameProvider};
`org.jetbrains.kotlin.` newKotlinFileActionAvailabilityOverride, projectConfigurator; `ByteCodeViewer.classFileFinder`;
`com.jetbrains.performancePlugin.commandProvider` (test automation only).

Run/UI-relevant registrations in core xml (line numbers in `intellij.bazel.core/resources/intellij.bazel.core.xml`):
runConfigurationProducer `BazelRunConfigurationFromTargetProducer` (195), `SyntheticRunConfigurationProducer` (196),
suppressor (197), `BazelAllTestsInDirectoryRunConfigurationProducer` (198), multipleRunLocationsProvider (199),
stepsBeforeRunProvider `GenerateSyntheticTargetRunTaskProvider` (200), configurationType (253), notificationGroups
(255, 299, 328), projectTaskRunner (268), statusBarWidgetFactory (277), toolWindow (287), consoleFilterProviders (295, 323),
editorNotificationProviders (304, 652), projectOpenProcessor (325), projectPreInit (326), runLineMarkerContributor (426),
projectConfigurable (617), applicationConfigurable (632), xdebugger.breakpointType + StarlarkDebugRunner (660-661),
searchEverywhereContributor (663), processHandlerPidProvider (670).

### 13.2 EPs defined by the plugin (`org.jetbrains.bazel.*`) — the plugin's internal SPI
core: runHandlerProvider, additionalProjectTaskRunnerProvider, targetsToBuildProvider, unresolvedImportChecker,
bazelExperimentalSettingsProvider, bazelGeneralSettingsProvider, bazelVersionResolver, starlarkGlobalFunctionProvider,
testLocatorProvider, bzlmodResolver, runConfigurationEditorCustomizer, syntheticRunTargetTemplateGenerator (language EP),
testRerunExtension, entryPointMatcher.
backend: bazelProcessLauncherProvider, bepEventHandlerProvider, testLocationHintProvider, projectSyncHook,
projectPreSyncHook, projectPostSyncHook, targetKindProvider, languagePlugin, syncWorkspaceImporterFactory,
indexableContentContributor, workspaceTypeContributor, bazelRuleSetProvider, incompleteTestSuiteParser.
commons: bazelExecutableProvider, languageClassProvider. projectview: projectViewSectionProvider.
java.core: hotSwapHook, starlarkClassParametersProvider, coroutinesHelper, runWithScriptPathExtension,
jvmTestRunnerExtension, jvmTestFilterExtension. java.coverage: fullyQualifiedNameProvider. java.sync: scalaSdkExtension,
kotlinFacetEntityUpdater. coverage: bazelCoverageClassNodeDecoratorPsiElementClassifier, bazelCoverageReportParser.
golang.backend: goPackageNavigationProvider. clion.core: ccTestSupport. devkit: jetBrainsTestRunnerDetector.
python.backend: python.synonymProvider.

In a Rust port these become internal traits/registries per language module (e.g. `trait RunHandler`, `trait
TestFilterProvider`, `trait TestLocationHint`, `trait CoverageParser`), not host EPs.

### 13.3 Module layout (`intellij.bazel.plugin/resources/META-INF/plugin.xml`)
Plugin id `org.jetbrains.bazel`, name "Bazel", category "Build Tools". Content modules: required
`intellij.bazel.backend, .projectview, .commons, .core, .bazelisk, intellij.libraries.bazel.aspect.sdk`;
embedded `.protobuf, .languages, .resource`; optional java.{common, core, coverage, sync, common.performancePlugin},
kotlin.{common, coverage, sync, projectWizard, common.performancePlugin}, clion.{common, core, frontend, shared,
test.catch, test.google}, golang.{common, backend, core}, python.{common, backend, common.performancePlugin},
misc: bytecodeViewer, coverage, coverage.performancePlugin, devkit, devkit.monorepo, protoedit, remoteDevelopment,
java.profiler, sh (shell injection into `genrule(cmd=...)`).

---

## 14. Porting notes for OpenIDEA (pointers, not exhaustive)

Relevant WIT in `/Users/sirius/repos/gleisdreieck/_ref/openidea/wit/`:
- Run configs: `run.wit` `interface execution-configurations` (`record execution-configuration {id,name,program,args,cwd,test,framework,env,debugger,output-mode}`; `debugger` variant `launch(lang)` / `attach-child`), `interface run` (`start`, `start-with-options` with `output-mode::pty`, `stop`, `upsert-configuration(run-config-draft)` for saved configs of `[[contributes.runConfigTypes]]` with free-form `params`), `interface run-configuration-completion` / `run-target-validation` in `exports.wit`.
  -> A Bazel config = program `<bazel>` + argv from section 0; `params` can store targets/testFilter/bazelFlags/runWithBazel.
- Test tree: `run.wit` `interface test-results` (`parse(config, chunk) -> list<test-event>` and `select-tests(config, tests) -> option<list<string>>`).
  -> Parse test.xml (found via BEP `TestResult`) or emit events from our own BEP tail; `select-tests` = rerun-failed filter rebuild (section 4.3).
- Gutters: `language-features.wit` `gutter-actions(doc) -> list<gutter-action{line, icon, tooltip, command, argument}>`, `code-lenses`; `providers.wit` `line-markers` (icon `run`).
  -> BUILD file markers (section 5) and test method markers with argument = JSON {target, filter}.
- Tool window: `views.wit` `view-provider.render/handle` with `body::tree(list<tree-item>)` and `view-event::{activate, select, expand, button,...}`; toolbar via buttons/commands.
- Status bar: `host.wit` `set-status-item-menu` / `set-window-status-item-menu` (file targets widget).
- Notifications: `host.wit` `notify(level,title,body,actions)` / `notify-project`; editor banners have no direct equivalent (use notification or decorations).
- Tree/file decorations: `decorations.wit` `set-file-note`, `set-file-icon(s)` (unsynced/ignored/BUILD-dir icons).
- Project tree extra nodes: `project-view.wit` `project-view-provider.modify-children`.
- Processes: `io.wit` `process.start-stream` / `run-captured` (spawn bazel, tail BEP file via `fs`), `views.open-terminal-session` for PTY-like output.
- Settings: `views.wit` `interface settings` (`get`, `open`) + manifest-declared settings.
- Debug: DAP-based (`debugger` variant); JVM = attach to JDWP port after running `--script_path` script with
  `--wrapper_script_flag=--debug=PORT`; Go = `dlv exec` on binary from script; Python = debugpy on runfiles script
  with env from 2.4; C++ = lldb-dap/gdb on binary from script.
