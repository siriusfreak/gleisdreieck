# gleisdreieck user guide

gleisdreieck adds Bazel support to [OpenIDEA](https://github.com/l0ng-ai/openidea): project sync with the IntelliJ
aspect, a Bazel targets tool window, run/test/debug with a test tree, run gutters in BUILD files, build problems in the
editor, and editing support for Starlark (`BUILD`, `.bzl`, `MODULE.bazel`), `.bazelproject`, `.bazelrc` and
`.bazelversion`. It is a port of JetBrains' [hirschgarten](https://github.com/JetBrains/hirschgarten) Bazel plugin.

It has two parts:

- **The plugin** `gleisdreieck.bazel` (WebAssembly, runs inside OpenIDEA). This is all you need for small and medium
  repositories.
- **gleisdreieck-daemon** (optional, a native program you install separately). It indexes very large repositories
  outside the IDE. See [Large repositories](#large-repositories-gleisdreieck-daemon).

Contents: [Requirements](#requirements) · [Install the plugin](#install-the-plugin) ·
[Permissions](#permissions-to-approve) · [Project view](#the-project-view-bazelproject) · [Sync](#sync) ·
[Run, test, debug](#run-test-and-debug) · [Go](#go-gopls-and-rules_go) · [Editing](#editing-bazel-files) ·
[Large repositories](#large-repositories-gleisdreieck-daemon) · [Query server](#query-server-qob-and-the-main-lane-cost) ·
[Settings](#settings) · [Known limitations](#known-limitations) · [Troubleshooting](#troubleshooting)

## Requirements

| | |
|---|---|
| OpenIDEA | **0.1.61 or later** (stable channel; plugin API 1.24). On OpenIDEA 0.1.58–0.1.60, Settings › Plugins offers gleisdreieck 0.1.6, the last release for plugin API 1.21 |
| Bazel | 7.x or 8.x (Bazel 8.2 is what we test with); `bazel` or `bazelisk` on the `PATH` the IDE sees |
| Platforms | the plugin runs wherever OpenIDEA runs. The daemon: macOS 11+ (Apple silicon, Intel) and Linux x86-64/ARM64 with glibc 2.30+; other systems build it from source. Windows: in-IDE engine only |

Open the **Bazel workspace directory** (the one with `MODULE.bazel` or `WORKSPACE`) as the project. A project opened
below the workspace root works too; a project that contains the workspace in a subdirectory does not.

## Install the plugin

**If you want the daemon, install it first** ([below](#large-repositories-gleisdreieck-daemon)), then the plugin. The
reason is that OpenIDEA pins a `process:` permission to the program's file at the moment you approve it.

1. Settings › Plugins › Available: search for **Bazel (gleisdreieck)** and install it.
2. Or download `gleisdreieck.bazel-<version>.oiplugin` from the
   [GitHub releases](https://github.com/siriusfreak/gleisdreieck/releases) and use Settings › Plugins ›
   *Install Plugin from Package File…*. The package is signed by the publisher `gleisdreieck`; the install page says so.
3. Approve the permissions you want (next section). You can change them later in Settings › Plugins, or with the
   command *Bazel: Grant Permissions…*.

## Permissions to approve

Required (low risk): `project.read`, `events`, `storage`. Everything else is optional; a feature whose permission is
missing tells you which one it needs and offers [Grant access].

| Permission | Why | Without it |
|---|---|---|
| `process:bazel` / `process:bazelisk` | Runs Bazel for sync, build, test and run. Grant the one you use. | Editing only (no sync, no runs) |
| `project.write` | Writes the IntelliJ aspect and helper files into `.bazelbsp/` (including `project-structure.json`, what `project.structure` hands to the IDE), the default project view, and the language-server files (`.project`, `.classpath`, `.settings/org.eclipse.jdt.core.prefs`, `java-analyzer.toml`, `workspace.json`, `pyrightconfig.json`; never a file of yours or one you edited after it wrote it, see [Who owns the generated files](#who-owns-the-generated-files)). With gleisdreieck-daemon, a Go sync also writes `GOPACKAGESDRIVER`, `GOROOT` and gopls `directoryFilters` into `.openidea/settings.toml` by itself when gopls would not find the `gopackagesdriver` shim and no driver is configured, and writes them again, without a notice, if you delete them ([Go](#go-gopls-and-rules_go)); values you set are never overwritten. Everything else only when you click an action: `.gitignore` entries (including `/.openidea/settings.toml` once it holds this machine's driver path), *Configure Go* and *Apply Recommended IDE Settings* (settings and the Go driver script), new BUILD files, project view edits. The complete list: [README, Files it writes](../README.md#files-it-writes) | Sync uses `bazel query` only: targets, but no `.classpath`, `workspace.json` or `pyrightconfig.json`, so Java, Kotlin and Python navigation works only within open files |
| `project.structure` | Gives OpenIDEA's Project Structure the Bazel model after every sync: source/test/resource folders, excluded folders (`bazel-*`, `.bazelbsp` internals, project-view exclusions), Bazel's jars with sources as libraries (*External Libraries*), one module per classpath world with its Java level ([Java and Kotlin](#java-and-kotlin)). Kept in memory by OpenIDEA, never written to `.openidea/settings.toml`; your own Project Structure wins; removed when the plugin is disabled or uninstalled | The generated files are the only model: no Bazel libraries under *External Libraries*, `bazel-*` folders are not excluded from search, java-analyzer without `java-analyzer.toml` (no daemon) sees no jars |
| `fs.read:~/.cache/bazel`, `fs.read:/private/var/tmp` (macOS) — each covers only an output base under that directory ([below](#which-fsread-grant)) | Reads sync results, test reports and compiler messages from Bazel's output base | Sync uses `bazel query` only: no Java, Kotlin or Python model (as above), fewer test details |
| `run.output` | Turns compiler errors in the Run window into editor problems | Errors only in the Run window |
| `editor.read` | Finds the target under the caret (Copy Label, Jump to BUILD, Build/Target actions) | Those actions ask for a target |
| `clipboard` | Copy Target Label, *Copy Self-Check Report* | — |
| `process:buildifier` | Formats Starlark files with buildifier (after selecting the plugin formatter) | No formatting |
| `lsp:jdtls` | Reloads the Java language server after a sync; tells you when jdtls is not running | Reload it yourself |
| `lsp:kotlin-lsp` | Makes kotlin-lsp read `workspace.json` after the first sync; tells you when it is not running | Restart the Kotlin language server once after the first sync |
| `lsp:java-analyzer` | Status check only: one `gleisdreieck/probe` notification (which no server implements) tells whether java-analyzer runs, for *Language Support Status*, the self-check and the "not running" notice; no request that reads or changes files | Everything works; the status says "unknown" (java-analyzer re-reads `java-analyzer.toml` by itself) |
| `lsp:gopls` | Status check only, the same probe: tells you when gopls started before the Go packages driver existed (then it needs one restart) | Go works; you miss that notice |
| `ipc:~/.cache/gleisdreieck/run/*` | Talks to gleisdreieck-daemon | In-IDE engine only |
| `ipc:$XDG_RUNTIME_DIR/gleisdreieck/*` | The same, on Linux machines whose home is on a network filesystem | — |
| `process:gleisdreieck-daemon` | Starts the daemon when it is not running | Start it yourself or run it as a service |
| `build.read` | OpenIDEA shows it as "Read the project's resolved Maven and Gradle dependencies" (the whole `build.*` read API); the plugin calls only `build.sdks("jdk")`, which lists the JDKs OpenIDEA knows, so that Project Structure gives modules a listed JDK of the Bazel Java toolchain's version (since 0.2.1) | When the toolchain's JDK (for example `remotejdk25_macos_aarch64`) is not one the IDE lists, the module JDK is left to the IDE |
| `process:chmod` | Makes the Go packages driver script executable when you click *Configure Go* or confirm *Apply Recommended IDE Settings* in a Go workspace, without the daemon ([Go](#go-gopls-and-rules_go)) | You run the `chmod` command the notification shows |

The `ipc:` and `process:gleisdreieck-daemon` permissions are harmless when the daemon is not installed.

### Which `fs.read` grant

Run `bazel info output_base` in the repository (in a WSL or SSH project: on that machine, where the plugin runs).
With [gleisdreieck-daemon](#large-repositories-gleisdreieck-daemon) no grant is needed: it reads any output base
itself. Without it:

| Output base starts with | Grant |
|---|---|
| `~/.cache/bazel/` (Linux default, also in WSL; macOS with `startup --output_user_root=/Users/<you>/.cache/bazel` in `~/.bazelrc`) | `fs.read:~/.cache/bazel` |
| `/private/var/tmp/` (macOS default) | `fs.read:/private/var/tmp` (macOS only; it grants nothing on Linux or Windows) |
| anything else (another `--output_user_root` or `--output_base`) | none can cover it: install the daemon, which reads it directly |

0.1.6 did not declare `fs.read:/private/var/tmp`: OpenIDEA 0.1.60 and older reject an absolute POSIX path in a
manifest on Windows (also for a WSL or SSH project, whose plugins run on Linux), so 0.1.5 did not install there
([#4](https://github.com/siriusfreak/gleisdreieck/issues/4)). 0.2.0 requires OpenIDEA 0.1.61, which accepts absolute
paths of any OS on every OS, and declares it again (optional; the plugin asks for it only when your output base is
there).

When the grant is missing, the sync warns "Bazel sync cannot read the output base" and names the grant to approve, or
says that none matches. The status item then reads *Bazel: synced (query only)*.

## The project view (`.bazelproject`)

The project view decides which part of the repository the IDE imports. The plugin looks for it in this order: the
setting `projectViewFile`, `.bazelproject`, `projectview.bazelproject`, `.bazelbsp/.bazelproject`. If none exists and
`project.write` is granted, the first sync creates `.bazelbsp/.bazelproject` (from `tools/intellij/.managed.bazelproject`
when the repository has one). Commands: *Bazel: Open Project View File*, *Use This Project View*, *Add to Project View
Directories*, *Exclude from Project View Directories*.

```
directories:
  services/payments
  libs/common
  -libs/common/legacy        # excluded

targets:
  //services/payments/...

derive_targets_from_directories: true
build_flags:
  --config=dev
```

The editor completes and checks the section names, directories and labels, and shows documentation on hover.

## Sync

- On open, the plugin runs a **quick sync** (`bazel query`: targets and packages, a few seconds), then a **full sync**
  (a build with the IntelliJ aspect: libraries, source roots, generated sources, Python paths, test data) when
  `project.write` is granted. `syncOnOpen = ifNeeded` (default) skips the full sync when nothing relevant changed.
- *Bazel: Sync Project* runs a full sync; *Build and Sync Project* also builds the IDE output group; *Sync Selected
  Packages* syncs only the packages you pick; *Refresh Target List (query)* only re-runs the query.
- `autoSync` (default `notify`) tells you when BUILD files changed; `partial` syncs the changed packages by itself.
- Progress and Bazel's output are in the **Bazel** output channel (*Bazel: Show Log*). *Cancel Running Bazel Command*
  stops the current command.
- After the first sync, a notification offers *Apply Recommended IDE Settings* and *Add Generated Files to
  .gitignore* (`.bazelbsp/`, `bazel-ide-out/`, `workspace.json`, and `.openidea/settings.toml` once it holds this
  machine's absolute Go driver path). In a Go workspace a second one offers *Configure Go*
  ([Go](#go-gopls-and-rules_go)).
- When a full sync ends without writing the language-server files, a warning says why (a missing grant, the settings
  `writeEclipseFiles`/`writePyrightConfig`, a file open with unsaved changes), and the status tooltip keeps the reason.

## Java and Kotlin

The plugin gives the language servers a project model; it does not run them. Install them in Settings › Languages &
Frameworks › Language Servers:

- **jdtls** (Java) reads the generated Eclipse files `.project`, `.classpath` and `.settings/org.eclipse.jdt.core.prefs`.
  jdtls 1.63 and later needs a **JDK 25** to start (the project can still target an older Java); with an older JDK
  its status in Language Servers says "jdtls needs JDK 25 or newer" and Java files report "No language server
  available". Install a JDK 25, or pick one in Settings › Languages & Frameworks › Java › Language Server › JDK.
- **java-analyzer** (OpenIDEA's own Java server, the default on recent builds; jdtls is then only a fallback) reads the
  generated `java-analyzer.toml` (both engines since 0.2.2). It holds one module per *classpath world*: the targets
  grouped by the `rules_jvm_external` repositories of their libraries (`maven`, `maven_teamcity`, …) and Java level,
  so each world resolves its own artifact versions. Source roots include `.bazelbsp/gensrc`; Maven jars get their
  `-sources.jar` (rules_jvm_external keeps it next to the jar); the JDK is the Bazel Java toolchain's. java-analyzer
  re-imports the file by itself after every sync. It does not read `.kt` files: Java code sees Kotlin classes through
  the Kotlin modules' output jars, which every world of a Java module that uses them lists and the sync builds
  (*Library jars after a plain Sync* below).
- **kotlin-lsp** (JetBrains Kotlin LSP) reads the generated `workspace.json`, written when the project has Kotlin
  targets. Other Kotlin servers (kotlin-language-server, kmp-lsp) cannot read it.

**OpenIDEA's Project Structure** (OpenIDEA 0.1.61+, permission `project.structure`): after every sync the plugin
also gives the IDE the model directly — source, test and resource folders, excluded folders, libraries and modules —
so the Project view marks the source folders, search and the index skip `bazel-out` and the other symlinks,
*External Libraries* lists every Bazel jar by its target label with its sources jar, and IDE-started Java runs get
the jars. One module per classpath world carries the Java level (and the Bazel JDK when the IDE lists it, else the
project JDK). It is not written to any file of yours: OpenIDEA keeps it in memory and drops it when you disable the
plugin. The language servers keep reading the files below, because jdtls with a `.project`, java-analyzer with
`java-analyzer.toml` and kotlin-lsp do not take their model from Project Structure (java-analyzer without
`java-analyzer.toml`, that is without the daemon, does take the jars from it). Your own Project Structure settings
(a folder you marked or unmarked, a library of the same name) always win.

Both files are written at the project root after every full sync (and by *Bazel: Regenerate Language Server Files*),
under the rule of [Who owns the generated files](#who-owns-the-generated-files). What they contain:

| | `.classpath` (jdtls, one Eclipse project) | `workspace.json` (kotlin-lsp, one module per source directory) |
|---|---|---|
| Your code | a source folder per source root (`src/main/java`, `java/`, …) | a module per group of targets that share a source root, with module dependencies |
| Kotlin targets | their output jar (jdtls reads no `.kt`; Go to Definition from Java lands in the `.kt` inside the sources jar) | their sources |
| Tests | test source folders; test targets' own jars are left out | test modules; `associates` make `internal` declarations visible |
| Maven jars | the downloaded jar (exists after the repository fetch, without a build) with its sources jar when the repository fetched one (`fetch_sources = True`) | the same |
| Two versions of one artifact (e.g. `@maven` and `@maven_teamcity` guava) | both, the version most modules depend on first (jdtls uses the first one); the sync log lists the conflicts | each module gets its own targets' versions |
| JDK | the IDE's project JDK; the language level from the Bazel toolchain | the Bazel Java toolchain's JDK |

**Library jars after a plain Sync** (0.2.2, setting `libraryJars`, default `auto`, both engines). A sync analyses
targets without compiling them, so some jars the servers need do not exist at first: the compile jars of workspace
targets that are libraries here (beyond `import_depth`, outside the project view's directories, or a Kotlin module
that Java code uses). After the analysis the sync therefore builds only those jars — Java header jars (turbine, no
javac), Kotlin ABI jars, their source jars — for at most 2 000 targets, with progress in the status bar and
cancellable with the sync, then writes the language-server files again; with the daemon it also fetches Maven
downloads that are missing (`bazel fetch --repo`, Bazel 7.1+). Maven libraries use the downloaded jar and
`-sources.jar` (also for pinned `maven_install.json` repositories), which exist after the sync without any build. No
file ever lists a jar that does not exist (a server would never pick it up later); the sync log says how many were
left out, and the self-check fails with `JARS_MISSING` and the fix when a file lists a missing jar (for example
after `bazel clean`): sync again. `libraryJars = off` lists only the jars that already exist (*Build and Sync* builds
the rest).

Notes:

- Files only reach the servers through the **project view** and a target's `srcs`. When you open a `.java` or `.kt`
  file the servers cannot see, a notification says why: its directory is not in `directories:` (*Add to project
  view*); the project view excludes it with `-dir` (*Remove exclusion*); or the project view covers it but no Bazel
  target has the file in its `srcs` (add it to a target in the BUILD file and sync; the plugin has no command that
  writes targets). A target in a directory the project view excludes, or below `import_depth`, or outside the opened
  directory, is a library (its jar) instead of source.
- Open the directory that holds `MODULE.bazel`. A project opened below it loses the source roots outside it.
- If `.gitignore` lists `.project`, `.classpath` or `.settings/`, the IDE does not report their changes and jdtls keeps
  the old model; the plugin warns and *Stop ignoring them* adds `!/…` lines. `workspace.json` may stay ignored:
  kotlin-lsp watches it itself.
- A `pom.xml`, `build.gradle*`, `settings.gradle*` or `.idea/modules.xml` makes the servers import that build instead,
  for its directory (at the root: for everything). The plugin warns about them. A build file **in a subdirectory** (a
  TeamCity plugin with its own `pom.xml`) no longer hides `workspace.json` from kotlin-lsp on OpenIDEA 0.1.61+: the
  root `workspace.json` is one of kotlin-lsp's root markers there, and the outermost marker wins. (On older
  OpenIDEA builds kotlin-lsp started in that directory; the sync reported it as "Kotlin: some modules are outside
  kotlin-lsp's Bazel model".)
- kotlin-lsp keeps its index under `~/Library/Caches/JetBrains/IntelliJServer` (macOS); the first import of a large
  project takes a while and several GB of memory.

### Who owns the generated files

The language-server files (`.project`, `.classpath`, `.settings/org.eclipse.jdt.core.prefs`, `java-analyzer.toml`,
`workspace.json`, `pyrightconfig.json`) follow one rule, in the in-IDE engine and in gleisdreieck-daemon alike:

- **Written** when the file is absent, or when it is exactly what the plugin last wrote. The plugin records a hash of
  every file it writes: in its storage (in-IDE engine), in the daemon's state, and in `.bazelbsp/model-files.json`,
  which both engines read and update. Switching between the in-IDE engine and the daemon therefore keeps the record of
  the files the other one wrote.
- **Adopted** only when no record exists at all (a cleared `.bazelbsp/`, files of an older version) and the file
  carries the plugin's full `generated by gleisdreieck (Bazel sync) - do not edit` mark. `workspace.json` cannot hold
  a comment: there the mark is the shape of the plugin's file (its top-level keys and the `bazel-jdk` SDK or the
  Kotlin standard library entry). The log says "rewritten although no ownership record was found".
- **Kept when you edited it** after the plugin wrote it (a record exists and the file differs), whether or not the
  mark is still there. Every sync then leaves it alone and says so in the Bazel log ("kept because they were edited
  after the plugin wrote them"), in a notification and in the self-check (`MODEL_NOT_WRITTEN_BY_LAST_SYNC`,
  reason `user_edited`; without the daemon: "model files edited"). **To hand it back, delete the file or run *Bazel:
  Regenerate Language Server Files*.**
- **Yours** when it has neither a record nor the mark (your own `pyrightconfig.json`, an Nx `workspace.json`): never
  replaced. *Regenerate* merges the project paths into a `pyrightconfig.json` of yours and keeps your keys; rename or
  delete another file of yours to have it generated.

### Generated code (protobuf, grpc, annotation processors)

With gleisdreieck-daemon, the sync also builds the generated code of the synced targets (setting `generatedSources`,
default `auto`): protoc and its plugins (`java_proto_library`, `java_grpc_library`, grpc-kotlin), genrule outputs used
as sources — never javac or kotlinc for your targets. The daemon unpacks it into `.bazelbsp/gensrc/jvm/<hash>/`
(a copy, so `bazel clean` does not remove it) and lists each directory as a generated source root in `.classpath` and
`workspace.json`, so `FooProto.newBuilder()` and `FooGrpc.newStub()` resolve without *Build and Sync*. The first such
sync may compile protoc and the grpc plugins from source, which takes minutes once.

- Annotation-processor and KSP output (AutoValue, Dagger, …) needs javac/kotlinc. When you open a file whose target
  or direct dependency lacks it, a notification names the targets and offers *Build generated sources*, which builds
  exactly those and updates the language-server files.
- A target with more than 20 000 generated files (or past 200 MB in total) is not unpacked and keeps its built jar;
  the status lists it as `incomplete(gensrc)`.
- Without the daemon (in-IDE engine) generated code is not unpacked; the status says `daemon-required`.
- Runtimes the generated code compiles against are taken from your dependencies. If they are built from source in
  another module (grpc-java and protobuf from the BCR override `@maven//:io_grpc_*` and
  `@maven//:com_google_protobuf_protobuf_java`), their classes exist only after a build.

### When Bazel options change

The status tooltip ends with the language-server state, e.g. `Language servers: up to date`. Every sync records its
effective Bazel options (the `.bazelrc` chain, `--config`, project-view flags, `MODULE.bazel.lock`). After an edit of
`.bazelrc`, `user.bazelrc` or the lockfile the daemon runs one options check (`bazel build --nobuild`); if the options
differ, the status says *Bazel: language servers out of date* with the changed flags, and a notification offers *Sync*.

## Run, test and debug

- **Targets tool window** (right side, *Bazel*): the targets of the project view by package, with build/test/run actions
  and *Copy Label*. **Search Everywhere › Bazel Targets** finds any target.
- **Gutters**: ▶ next to each target in BUILD files, and a Bazel marker in source files (Java, Kotlin, Scala, Python,
  Go, C/C++) that belong to a synced target, with Build/Test/Run/Debug and *Save as Run Configuration*.
- **Run configurations**: every test and binary target is listed as a detected configuration (`bz-t-…`, `bz-r-…`,
  up to `maxRunConfigurations`). The **Bazel** configuration type lets you save your own: mode, targets, Bazel flags,
  program arguments, test filter, environment, debug port.
- **Test tree**: test runs show a tree of test cases from Bazel's output and `test.xml`, with links to failures.
- **Debug**: Java/Kotlin targets debug with JDWP: select the configuration and press **Debug**; the IDE attaches when
  Bazel prints the "Listening for transport" line (port `javaDebugPort`, default 5005). Gutters cannot start a debug
  session; their *Debug…* entry opens the configuration so you can press Debug.
- **Run Anything**: type `bazel build //foo:bar`, `bazel test …`, `bazel run …`, `bazel query …` or `bazel sync`.
- **Build**: *Build Target…*, *Build Targets of Current File*, *Build Selected Packages*, *Build Project View Targets*.
  Compiler errors appear in the Problems view and in the editor.

## Go (gopls and rules_go)

In a rules_go workspace gopls cannot load packages on its own: import paths need not match directories and external
modules come from Bazel, so without help every non-stdlib import is red. gopls needs rules_go's **packages driver**.
With gleisdreieck-daemon 0.1.4 this needs **no click, no setting and no reopen**:

1. install.sh and Homebrew install `gopackagesdriver` next to the daemon (`~/.local/bin` or `$(brew --prefix)/bin`),
   and every sync of a Go workspace installs or refreshes it in `~/.local/bin` when gopls would not find it. gopls (all
   go/packages tools) runs a program of that name found on `PATH` when `GOPACKAGESDRIVER` is unset, and OpenIDEA starts
   language servers with `~/.local/bin` and `/opt/homebrew/bin` on the search path.
2. That shim looks for a Bazel workspace synced by gleisdreieck from the directory gopls runs it in (walking up to the
   nearest `MODULE.bazel`/`WORKSPACE`). There it runs the workspace's `.bazelbsp/gopackagesdriver.sh`; anywhere else it
   answers "not handled" and gopls uses `go list` as before (your other Go projects are unaffected).
   `GLEISDREIECK_GOPACKAGESDRIVER=off` in the environment gopls runs with makes an installed shim answer "not handled"
   everywhere; it does not stop the install, and no option does (install.sh, Homebrew and a Go sync install it; a
   program of your own named `gopackagesdriver` earlier on `PATH` is never replaced).
3. Every sync of a Go workspace writes `.bazelbsp/gopackagesdriver.sh` (executable) and `.bazelbsp/go-packages` (the
   synced Go packages). The script runs `bazel run <the sync's flags> @rules_go//go/tools/gopackagesdriver` (with
   `bazel_binary` of the project view when set), reading `.bazelbsp/flags` each time, so gopls sees the sync's
   configuration (`//go:build` tags via `GOTAGS`, `select()`) and Bazel keeps its analysis cache.
4. gopls' first load (`./...` from the project root) is answered for the synced Go packages only: rules_go would
   otherwise query every package below the root, which fails as a whole on one package that does not load. Above 3000
   packages it loads only `builtin`, and gopls loads each file's package when you open it. The first load also builds
   the driver: about a minute; the Bazel status tooltip shows "gopls is loading packages through Bazel".

When something fails, the script logs Bazel's output to `.bazelbsp/gopackagesdriver.log` (rotated at 1 MB), records
the last run in `.bazelbsp/gopackagesdriver.state`, and gives gopls the driver's own error instead of an empty answer
(gopls used to show only "packages.Load error: unexpected end of JSON input"). The status tooltip shows the last
error; *Bazel: Run Self-Check* runs the driver exactly like gopls and reports it.

**When a setting is still needed (automatic write).** If gopls would not find the shim (another program named
`gopackagesdriver` comes first on `PATH`, which is never replaced, or the shim could not be installed) and no
`GOPACKAGESDRIVER` is configured, a sync with gleisdreieck-daemon writes `.openidea/settings.toml` itself (with
`project.write` granted) and shows a "reopen the project once" notice the first time: OpenIDEA reads that file only
when a project opens. It writes `[languages.go.modules.env] GOPACKAGESDRIVER = "<root>/.bazelbsp/gopackagesdriver.sh"`,
`GOROOT` (the Bazel Go SDK, when the sync knows it) and appends `-bazel-bin`, `-bazel-out`, `-bazel-testlogs`,
`-bazel-<workspace>`, `-.bazelbsp` and the project view's excluded directories to
`[languageServers.gopls.settings] directoryFilters`. Values you set are never overwritten: a `GOPACKAGESDRIVER` or
`GOROOT` of your own (in `[languages.go.modules.env]` or `[languageServers.gopls.env]`) is kept, your
`directoryFilters` entries stay, other keys and comments are preserved, and a file that does not parse is not
touched. Later syncs leave the file alone while a driver is configured; if you delete the `GOPACKAGESDRIVER` key, the
next such sync writes it again **without a notice** (the notice is shown once per project). To keep it out, set
`GOPACKAGESDRIVER = "off"` (gopls then uses `go list`) or a driver of your own, or do not grant `project.write`.
*Apply Recommended IDE Settings* includes the same Go keys in the diff it shows; without the daemon, confirming it also
writes the driver script and makes it executable (`process:chmod`).
*Bazel: Configure Go Packages Driver (gopls)* writes the same settings by hand.

**gopls started before the driver existed** (a project opened before the first sync, or before the daemon update)
keeps the packages it loaded with `go list`: restart gopls once from the language-server status (or reopen the
project). Later syncs need no restart; a changed `build_flags` reaches already loaded packages after a restart.

rules_go's own variables pass through unchanged (set them in `[languages.go.modules.env]` or the IDE's environment):
`GOPACKAGESDRIVER_BAZEL`, `GOPACKAGESDRIVER_BAZEL_FLAGS` (startup flags), `GOPACKAGESDRIVER_BAZEL_QUERY_FLAGS`,
`GOPACKAGESDRIVER_BAZEL_BUILD_FLAGS`. `GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE` is ignored: with it rules_go turns `./...`
and `builtin` into queries that match nothing. Every gopls request runs Bazel, so it waits while a sync or build
holds Bazel's lock.

Without gleisdreieck-daemon (in-IDE engine) the old flow applies: one notification with [Configure Go], which writes
the script and the settings (making the script executable needs the optional `process:chmod` grant, or the
`chmod 755 …` command it shows), then reopen the project.

## Editing Bazel files

Starlark files get syntax highlighting, completion of rules, attributes, labels and `load()` symbols, go to definition
(across `load()` and into external repositories after a sync), hover documentation for built-in rules and functions,
diagnostics, signature help, rename, links for labels, and formatting through buildifier. **Find Usages** and
**Rename** of a target, a `.bzl` symbol or a `.bzl` file work across all Starlark files, including the extensionless
`BUILD` and `WORKSPACE` (OpenIDEA indexes them in the background, OpenIDEA 0.1.61+); in a project with more than
20 000 Starlark files the IDE's index is partial and rename falls back to a search of at most 300 files.
`.bazelrc` files get completion and documentation of commands, `--config` names and flags, and Find Usages / Rename of
a config name (`build:ci` and every `--config=ci` in the project's rc files); `.bazelversion` gets version checks. *Bazel: Open Label…*, *Jump to BUILD File* and *New Bazel Package…* help with navigation.

## Large repositories (gleisdreieck-daemon)

For repositories with hundreds of thousands to millions of targets, install **gleisdreieck-daemon**. It keeps an
on-disk index outside the IDE, runs syncs in shards, and answers target searches in milliseconds; one daemon serves
every IDE window of a workspace. Install it **before** the plugin:

```sh
# macOS and Linux
curl -fsSL https://github.com/siriusfreak/gleisdreieck/releases/latest/download/install.sh | sh
# or Homebrew
brew install siriusfreak/tap/gleisdreieck-launcher siriusfreak/tap/gleisdreieck-daemon
```

Full instructions, Cargo builds, running it as a login service (then the plugin needs no `process:` permission),
remote projects and troubleshooting: [`daemon-install.md`](daemon-install.md).

With the setting `engine = auto` (default) the plugin uses the daemon whenever it is reachable and its in-IDE engine
otherwise; the status bar tooltip says which (`Engine: daemon 0.2.1 (pid …)`). Commands: *Show Daemon Status*,
*Connect to Daemon*, *Restart Daemon*, *Stop Daemon*, *Show Daemon Log*, *Rebuild Target Index*.

**Large-repo mode.** When the estimated analysis closure of the project view is above `largeRepoTargets` (default
100 000 targets), a full aspect sync needs an explicit scope in the project view (`directories:`/`targets:`), and the
targets view shows the project scope by default. *Bazel: Suggest Project View Scope* proposes one (opened as an unsaved
document for you to review). Target search and the index still cover the whole repository. For a file outside the
synced scope, *Bazel: Analyse Current File* analyses just that file's targets (`analysisOnOpen`: `off`, `ask`
(default), `auto`).

## Query server (`qob`) and the main-lane cost

The daemon indexes the repository with `bazel query`. Setting **`queryServer`**:

- `main` (the default; `auto` means `main`): the daemon uses **your** Bazel server. No second Bazel process, no second
  copy of external repositories. The cost: after a full index your Bazel server keeps every package loaded, and Bazel
  re-checks all of them, and every file their globs match, before **each** later command in that workspace: your
  terminal builds, IDE builds and tests, and the daemon's own updates. The cost lasts until the Bazel server restarts.
- `separate` ("qob", query output base): a second Bazel server with its own output base under the daemon's state
  directory. Your commands pay nothing; the price is a second JVM while indexing (heap `qob_heap_mib`, by default the
  smaller of 25 % of RAM and 8 GiB; it exits 10 minutes after the last query), repository rules running a second time
  (downloads are shared through the repository cache) and more disk.

Measured on synthetic benchmark repositories (Apple M1 Max, Bazel 8.2.0; release-gate round 6):

| | `main` (default) | `separate` (qob) |
|---|---|---|
| Extra time per Bazel command after a full index, 100 000 targets | about +0.12 s | none |
| Same, 1 000 000 targets, 3.8 million source files | **+2.2 to +2.4 s** | none (−3 to +16 ms, noise) |
| Full index, 1 000 000 targets | 62–84 s | 41–52 s |
| Index updated after you save a BUILD file | about 2.6 s | about 0.25 s |
| Analyse one file outside the scope | about 3.1 s | about 0.8 s |

The cost grows with the number of source files, so real repositories can be slower. **Use `separate` in repositories
above about 200 000 targets if your own Bazel commands feel slower after indexing.** Set it in the plugin settings or
for the whole workspace in `~/.config/gleisdreieck/daemon.toml` (`[settings] query_server = "separate"`). If you stay on
`main`, `common --watchfs` in your `.bazelrc` reduces the cost in our smaller tests (not yet measured at 1 M targets).

## Settings

Settings › Plugins › Bazel (gleisdreieck), or *Bazel: Settings*. The most useful ones:

| Key | Default | Meaning |
|---|---|---|
| `bazelProgram` | `auto` | `bazel`, `bazelisk`, or the first one granted |
| `syncOnOpen` | `ifNeeded` | `ifNeeded`, `always`, `never` |
| `infoSource` | `auto` | how aspect results are read: from the output base (needs the `fs.read:` grant) or through `bazel query` |
| `autoSync` | `notify` | `off`, `notify`, `partial` |
| `buildOnSync` | `false` | add the IDE build output group to every sync |
| `generatedSources` | `auto` | with gleisdreieck-daemon: build generated code (protoc, grpc, genrules) during sync and unpack it into `.bazelbsp/gensrc/` as source roots; `off` = built jars only |
| `libraryJars` | `auto` | after the analysis, build the compile jars of library targets the Java/Kotlin servers need and fetch missing Maven downloads ([above](#java-and-kotlin)); `off` = only jars that exist |
| `daemonUpdate` | `ask` | when gleisdreieck-daemon is older than the plugin: `ask`, `auto` (update without asking), `never` (warn only); see the README's "What the daemon update downloads" |
| `extraBazelFlags` | `[]` | appended to your build/test/run commands |
| `testOutput` | `all` | `--test_output` of test configurations |
| `javaDebugPort` | `5005` | JDWP port for Debug |
| `projectViewFile` | empty | project-relative path of the project view |
| `engine` | `auto` | `auto`, `daemon`, `inIde` |
| `largeRepoTargets` | `100000` | large-repo mode threshold (analysis closure) |
| `analysisOnOpen` | `ask` | analyse files outside the scope: `off`, `ask`, `auto` |
| `queryServer` | `auto` | `main` or `separate` ([above](#query-server-qob-and-the-main-lane-cost)) |
| `allowBazelShutdown` | `ask` | may the daemon shut down your Bazel server when its heap is nearly full |
| `daemonIdleExitMinutes` | `30` | the daemon exits after this long without IDE windows and jobs |

## Known limitations

Most limitations need changes in OpenIDEA's plugin API. They are filed upstream; the full list is in
[`UPSTREAM.md`](UPSTREAM.md).

- **Project structure**: set through OpenIDEA's API since 0.2.0 (permission `project.structure`), but the language
  servers still read the generated files (see [Java and Kotlin](#java-and-kotlin)). OpenIDEA sends java-analyzer the
  libraries as one flat list; with `java-analyzer.toml` an empty module absorbs it so each classpath world keeps its
  own versions. *External Libraries* also shows a `.classpath` group next to the per-library entries. The module
  JDK is the Bazel toolchain's only when OpenIDEA lists that JDK.
- **Java and Kotlin**: jdtls sees one flat project, so with two versions of a library only one wins in Java files, and
  Go to Definition from Java into Kotlin opens the read-only `.kt` inside the target's sources jar. kotlin-lsp's
  `workspace.json` import is a JetBrains format they call temporary; a later kotlin-lsp may change or drop it.
- **Debug** works for JVM targets only, and not from gutters
  ([#8403](https://github.com/l0ng-ai/openidea/issues/8403), [#8413](https://github.com/l0ng-ai/openidea/issues/8413)).
- **Run configurations** may be stale until the IDE re-lists them, for example after a sync
  ([#8404](https://github.com/l0ng-ai/openidea/issues/8404)); saved configurations of the Bazel type have no test tree or
  Rerun Failed ([#8415](https://github.com/l0ng-ai/openidea/issues/8415)).
- **The IDE's own ▶ gutter** on Java/Kotlin/Python/Go tests still runs the IDE's runner, not Bazel; the Bazel marker
  appears next to it ([#8411](https://github.com/l0ng-ai/openidea/issues/8411)). After a sync, a corrected Bazel marker
  appears on the next edit or focus of the file ([#8446](https://github.com/l0ng-ai/openidea/issues/8446)).
- **Find Usages** of Starlark locals inside one file, indentation rules for Starlark
  ([#8408](https://github.com/l0ng-ai/openidea/issues/8408), [#8402](https://github.com/l0ng-ai/openidea/issues/8402)).
  Cross-file Find Usages needs OpenIDEA's background index; it covers at most 20 000 Starlark files per project.
- **Coverage** is not shown in the Coverage tool window ([#8412](https://github.com/l0ng-ai/openidea/issues/8412)).
- **Output directory access** uses a broad `fs.read:` grant, because a plugin cannot ask for the path Bazel reports at
  runtime ([#8406](https://github.com/l0ng-ai/openidea/issues/8406)).
- **Long syncs and several windows**: progress cannot span calls, and processes belong to the window that started them
  ([#8405](https://github.com/l0ng-ai/openidea/issues/8405), [#8416](https://github.com/l0ng-ai/openidea/issues/8416)).
- **Daemon installation** is manual the first time (no plugin-provided downloads, [#8407](https://github.com/l0ng-ai/openidea/issues/8407));
  from 0.2.2 the installed daemon updates itself when the plugin asks (`daemonUpdate`).
  If you install the daemon after the plugin, re-select `process:gleisdreieck-daemon` in Settings › Plugins
  ([#8445](https://github.com/l0ng-ai/openidea/issues/8445)); a replaced launcher must be approved again
  ([#8440](https://github.com/l0ng-ai/openidea/issues/8440)). Windows has no daemon yet
  ([#8443](https://github.com/l0ng-ai/openidea/issues/8443)).
- **Daemon responsiveness**: the plugin polls the daemon from timers because a plugin cannot wait for socket data
  ([#8438](https://github.com/l0ng-ai/openidea/issues/8438), [#8439](https://github.com/l0ng-ai/openidea/issues/8439),
  [#8444](https://github.com/l0ng-ai/openidea/issues/8444)). On 1 M-target repositories under heavy Bazel load, an
  editor request can occasionally take longer than 50 ms during a sync.
- The daemon binaries are **not signed by Apple**; use `install.sh` or Homebrew on macOS (see
  [`daemon-install.md`](daemon-install.md)).

## Self-check and Language Support Status

*Bazel: Run Self-Check* (Tools menu; needs gleisdreieck-daemon) tests the setup with what is installed, on the file in
the focused editor. Each check says PASS, FAIL, SKIP or INFO, how long it took, and what to do:

- environment: plugin and daemon versions, Bazel, the grants, which language servers run (with `lsp:<server>`);
- the last sync and every language-server file (`.classpath`, `workspace.json`, `java-analyzer.toml`, the Go files):
  size, age, counts (modules, libraries, source roots);
- library jars (0.2.2): per file, how many of the jars it lists do not exist, and how many of the model's library jars
  the last sync left out because they did not exist — `JARS_MISSING` (FAIL) with the fix (sync again; with
  `libraryJars = off` *Build and Sync*). The in-IDE self-check also reports it, and "model files stale" for a
  language-server file the last sync did not write;
- the focused file: its Bazel targets, which `.classpath` source folder, `workspace.json` module and
  `java-analyzer.toml` module contain it, where OpenIDEA starts kotlin-lsp for it, and for Go whether its package was
  synced;
- Go: which `gopackagesdriver` gopls finds, its last run, and the driver run exactly like gopls (`./... builtin` and
  `file=<the file>`): exit code, answer size, packages, error;
- java-analyzer and kotlin-lsp from the IDE's tools directory, started headless on the project (kotlin-lsp with its
  own state directory, so the IDE's server is not disturbed): errors in the file, Go to Definition of its first
  non-JDK import, problems the server reported while importing;
- the plugin's reload requests (kotlin-lsp `reloadWorkspace`, jdtls) and their answers.

The result is a notification with *Open report* and *Copy report*:

- *Open report* (`.bazelbsp/self-check.md`) stays on your machine and has everything: file, module, symbol and target
  names, the servers' diagnostics and messages, the driver's stderr.
- *Copy report* (`.bazelbsp/self-check.txt`, at most 20 KB) is meant for a public bug report and is built only from an
  allow-list: the fixed check names and fix hints, a status code per check (`GO_DRIVER_EMPTY_OUTPUT`,
  `KT_FILE_NOT_IN_MODULE`, `SERVER_FILE_HAS_ERRORS`, …), numbers (counts, sizes, durations, exit codes), yes/no
  facts, versions of public tools (digits only) and hashed paths (`file=#1a2b3c4d.java`). Diagnostics, server
  messages, stderr and module, symbol, target, repository and file names never go into it. Paths are hashed with a
  random key created once in the daemon's state directory (`selfcheck-salt`, never in the report): the same path gives
  the same hash on every run on your machine, but nobody can confirm a guessed path from its hash. Read it before you
  paste it anyway.
- *Copy report* copies only a file whose first line is the shareable format's marker
  (`# gleisdreieck self-check: shareable report, format 2`). A report written by 0.1.4 (which could carry names) or
  any other file is refused with an offer to run the self-check again, and the daemon deletes such old reports when
  the project opens or a sync starts.

Run it again after a fix to confirm it.

*Bazel: Language Support Status* is the quick form: only the files and their state, no Bazel run and no servers.

## Troubleshooting

- **First**: run *Bazel: Run Self-Check* with the problem file focused, and attach *Copy report* to a bug report.

- **Nothing happens on open**: check that the project root has `MODULE.bazel`/`WORKSPACE`, and that `process:bazel` or
  `process:bazelisk` is granted (*Bazel: Grant Permissions…*). *Bazel: Status…* shows the state.
- **"bazel not found"**: the IDE's `PATH` may differ from your shell's (an IDE started from the Dock on macOS). Choose
  the program file for the permission in Settings › Plugins.
- **Go: "Cannot find declaration to go to", Go files red**: sync, then restart gopls once if it was running before
  ([Go](#go-gopls-and-rules_go)). "Error loading workspace": the status tooltip and `.bazelbsp/gopackagesdriver.log`
  have the driver's error; the self-check runs the driver like gopls.
- **Java/Kotlin: Go to Definition does nothing, or "No language server available"**: check, in order: the status
  tooltip (query-only sync? which grant is missing, [above](#which-fsread-grant)); Settings › Languages & Frameworks ›
  Language Servers (is jdtls or kotlin-lsp installed and running? jdtls needs JDK 25); *Bazel: Regenerate Language
  Server Files* (its notification names the blocker); the sync log lines `language-server files …` and `model: …`.
  With `lsp:jdtls`/`lsp:kotlin-lsp` granted, the plugin tells you when a server does not start.
- **Bazel's output and the plugin's log**: *Bazel: Show Log*; the daemon's log: *Bazel: Show Daemon Log*.
- **Daemon problems**: [`daemon-install.md` › Troubleshooting](daemon-install.md#troubleshooting).
- Bugs and feature requests: [GitHub issues](https://github.com/siriusfreak/gleisdreieck/issues).
