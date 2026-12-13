# java-analyzer: the project model it reads (WP48 spike)

Read 2026-12-13. Sources: `l0ng-ai/java-analyzer` at `835ee7f` (tag v0.3.26, cloned into `_ref/java-analyzer`; paths
below are relative to its `crates/`), and upstream OpenIDEA `main` at `8506cdc` (prefix `openidea:`). Verified with
the v0.3.26 macOS release binary (sha256 checked against the release's `.sha256`) on a smoke project and on
`fixtures/ws-proto` through `tools/lsp-probe`.

## Why

OpenIDEA `main` lists java-analyzer first in `languages/java.toml` and gives jdtls `fallback = true` (commit
`ea994abc26`): with java-analyzer installed, jdtls never starts and our `.classpath` is unused. java-analyzer imports
Maven, Gradle or its own `java-analyzer.toml`; it reads `.project`/`.classpath` only as a supplement to a Maven/PDE
import (`maven.rs:2456`, `:2643`).

## File and schema (`project-model/src/lib.rs`)

- Only `<root>/java-analyzer.toml` (`lib.rs:35`, `:278-293`); no walking up. The root is each LSP workspace folder (or
  `rootUri`). OpenIDEA roots the server at the outermost ancestor of the file, within the project, that holds one of
  `java-analyzer.toml, pom.xml, build.gradle(.kts), settings.gradle(.kts), build.xml, .project`
  (`openidea: ide-lsp/src/launch.rs` `find_root`): our root `.project` and `java-analyzer.toml` put it at the project
  root.
- A toml with at least one `[[module]]` wins over Maven/Gradle (`lib.rs:576-640`) and stops the nested-project scan.
- Unknown keys are ignored; a wrong **type** rejects the whole file (a showMessage, then a silent fallback to a plain
  import). `language_level` is an integer (`17`, not `"17"`).
- `[jdk] home` (absolute; not resolved against the root) is workspace-wide: there is **no per-module JDK**. Without it:
  the `jdkHome` init option, `JAVA_HOME` when its version equals the highest module level, then the lowest installed
  JDK at or above it (`project-model/src/jdk.rs:93-125`). A home needs `lib/modules` (or `rt.jar`) and `release`;
  `src.zip` at `lib/src.zip` or `src.zip`.
- Per module: `name`, `root` (default `.`), `sources`, `test_sources` (directories, walked for `*.java`, relative to
  `root`; a missing one is one warning popup each), `classpath` (jar files, directories *of jars*, `dir/*`,
  `dir/*.jar`; **no class directories**), `output`/`test_output` (runtime only; absent = it guesses `bin/`, `out/`, …),
  `language_level`, `preview`, `dependencies` (module names; transitive; **omitted = every other module**, quadratic).
- Library sources: only the sibling `<name>-sources.jar` next to the jar (`lib.rs:335-340`); rules_jvm_external stores
  them that way. At runtime `java-analyzer/attachSources` can attach others.
- `.kt` files are never parsed. Kotlin is visible only as compiled classes (jars, or `java-analyzer/replaceLibraries`,
  which OpenIDEA's Kotlin bridge also uses: a second sender would clobber its snapshot).
- A file in two modules' source roots belongs to the deepest root, first module on a tie (`base-db/src/project.rs`).

## Reload and status

- No reload method. With dynamic registration (OpenIDEA advertises it) the server registers a `**/java-analyzer.toml`
  watcher (`java-analyzer/src/global_state.rs:459-500`); OpenIDEA forwards the change (git-ignored files too since
  #9588). Re-import took ~0.5 s in the smoke test. OpenIDEA forces re-imports itself with a fake
  `didChangeWatchedFiles` (`openidea: ide-lsp/src/java_project.rs:75-95`).
- `java-analyzer/projectClasspath {uri}` (allowed through `lsp:java-analyzer`) answers, after the import,
  `{module, classPaths, outputDirs, jdkHome, jdkVersion, languageLevel, …}`: the module name tells whether our file
  was used. Import problems go out only as `window/showMessage` warnings.
- `initialize` should carry `locale: "en"`: without it the server's messages are Chinese.

## Scale

Shared jars are deduplicated by exact path with a linear scan, module dependency closures are materialised per
module: thousands of modules × hundreds of jars is quadratic. Hence **classpath worlds** (docs/DESIGN-v4-lsp.md §2.3):
the writer groups the kotlin-lsp modules by the set of rules_jvm_external repositories of their libraries plus the
Java level (modules without Maven jars join the largest world of their level), so the reference repository gets about
two modules. Jar paths are canonical absolute paths (no `..`).

## Install (how OpenIDEA does it)

GitHub release of `l0ng-ai/java-analyzer`, asset `java-analyzer-macos-aarch64.gz` (and linux/windows variants),
gunzipped to `<data>/ai.l0ng.openidea/tools/java-analyzer/bin/java-analyzer` (macOS data dir `~/Library/Application
Support`; `OPENIDEA_DATA_DIR` overrides). Launched by command name with no args, `initializationOptions =
{ newFileTemplate = false }`. The self-check looks there (and on `PATH`).

## Results on ws-proto (java-analyzer 0.3.26)

`java-analyzer.toml`: 2 worlds (`maven+maven_tc`, `maven_tc`), 10 source roots, 39 jars. Probes (all pass):
`projectClasspath` gives Client.java the `maven+maven_tc` world and JavaPart.java guava `-android` (not `-jre`);
Go to Definition into protoc and grpc-java code in `.bazelbsp/gensrc`, into guava sources (extracted to
`~/Library/Caches/java-analyzer/sources/`), across packages (`apt/user` → `apt`); 0 errors in Client.java and in
JavaPart.java (Java 21 switch patterns). Java → Kotlin resolves only through built jars (no `.kt` parsing).
