# Changelog

All notable changes to gleisdreieck. Versions follow [semver](https://semver.org/). Release tags: `v<version>` (the
OpenIDEA plugin `gleisdreieck.bazel`), `daemon-v<version>` (gleisdreieck-daemon) and `launcher-v1` (the daemon's
launcher, released once and never rebuilt).

## 0.2.2 — 2026-12-19

Plugin `gleisdreieck.bazel` 0.2.2 and gleisdreieck-daemon 0.2.2 (launcher-v1 unchanged). Requires OpenIDEA 0.1.61 or
later. **Java and Kotlin navigation after a plain Sync** ("one kick", no *Build and Sync*), from a user's TeamCity-plugin
monorepo (bzlmod, pinned `maven` and `maven_teamcity`), where `java-analyzer.toml` had 1 world and 1 jar, Project
Structure 4 of ~450 libraries and "32 of 32 checked library jars do not exist":

- **Maven libraries resolve without a build.** With a lock file (`maven_install.json`), rules_jvm_external's hub copies
  every artifact out of its own `http_file` repository; the model listed those copies and their `header_`/`processed_`
  jars, which exist only after a build. Every library (and its `-sources.jar`) now points at the download in
  `<output_base>/external/<…>/file/v1/<group>/<artifact>/<version>/` that the sync's analysis fetches (unpinned layouts
  as before). A download that is still missing is fetched (`bazel fetch --repo=@@…`, Bazel ≥ 7.1) by the daemon.
- **Library jars of workspace targets are built by the sync** (new setting `libraryJars`, default `auto`): after the
  analysis, the sync builds only the compile jars (Java header jars, Kotlin ABI jars) and source jars of the library
  targets the language servers need — targets beyond `import_depth` or outside the project view, and Kotlin modules
  that Java code uses — through the companion aspect's new `gd-compile-jars` output group (at most 2 000 targets,
  cancellable with the sync, progress in the status bar), then rewrites the language-server files. Both engines.
- **No file lists a jar that does not exist.** `.classpath`, `workspace.json`, `java-analyzer.toml` and the Project
  Structure contribution get only existing jars (a language server never retries an unresolved entry); the log says
  how many were left out. Self-checks: new `JARS_MISSING` (FAIL, per file: jars listed / missing, plus the model's
  jars left out) with the exact fix.
- **java-analyzer.toml: one world per Maven repository again** for pinned repositories (the world comes from the
  `jvm_import` label; the downloads are shared between hubs), and every world lists the output jars of the Kotlin
  modules its Java code uses (java-analyzer does not read `.kt`).
- **The in-IDE engine writes `java-analyzer.toml`** (it never did; a stale daemon-written file stayed on disk and the
  self-check called it OK), from the same model and under the same ownership rules as the daemon. The in-IDE
  self-check reports model files the last sync did not write ("model files stale") and missing jars.
- **Plugin/daemon version mismatch is a warning with both versions** ("plugin 0.2.2, daemon 0.2.0"), never "OK engine
  … (incompatible gleisdreieck-daemon ?)", in the status, a notification and the self-check; the in-IDE engine serves
  the project meanwhile. A newer daemon says to update the plugin.
- **The daemon updates itself** (new setting `daemonUpdate` = `ask` (default) | `auto` | `never`; command *Bazel:
  Update Daemon*): *Update now* / *Always update automatically* / *Not now*. The plugin runs `gleisdreieck-daemon
  self-update --to <plugin version>` through the approved launcher; the engine downloads its release from the
  project's GitHub releases with the system curl, verifies the Ed25519 signature of `SHA256SUMS` (new
  `SHA256SUMS.sig`, key compiled into the engine) and the tarball's SHA-256, refuses downgrades, and replaces only
  `gleisdreieckd` (and the gopls shim) of an install.sh layout, atomically; Homebrew and cargo installs get their
  command instead, a release with another launcher stops ("re-run install.sh"). Running daemons switch when idle and
  the plugin reconnects. Daemons 0.2.0/0.2.1 cannot update themselves: the notification offers the one-time install.sh
  command (or `brew upgrade siriusfreak/tap/gleisdreieck-daemon`).
- Self-check coverage skips files under `.bazelbsp/`, `bazel-*` and `bazel-ide-out/` (generated, nobody's sources).
- New fixture `fixtures/ws-tc` (Kotlin + Java modules, two pinned Maven repositories, one with source jars, libraries
  outside the view) with real-server probes (`tools/lsp-probe/probes/ws-tc.json`: kotlin-lsp, jdtls, java-analyzer —
  22 of 22 after a plain Sync; 18 of 21 failed before).

## 0.2.1 — 2026-12-19

Plugin `gleisdreieck.bazel` 0.2.1 and gleisdreieck-daemon 0.2.1 (launcher-v1 unchanged). Requires OpenIDEA 0.1.61 or
later, like 0.2.0. **Upgrade the plugin and the daemon together.** Fixes from a user's IDE log of a large bzlmod
monorepo:

- **Document index within OpenIDEA's limits.** OpenIDEA keeps at most 200 000 anchors and 20 000 files per plugin and
  project and skipped every further BUILD file with a warning (54 412 "navigation association limit reached" lines in
  one day): Find Usages and Rename across BUILD files missed most of the repository. The indexer now emits label
  strings only (`//…`, `@…`, `:…`, and plain names of targets defined in the same BUILD file; no source file names,
  checksums or URLs: about a quarter fewer anchors) and keeps a per-project budget of 160 000 anchors and 18 000
  files: the project view's directories, `.bzl` and workspace files get all of it, other files at most half; beyond
  that a file gets its definitions only, then nothing. The IDE log gets one line per project. Rename edits label
  strings itself again when the index does not hold every file.
- **No more "invalid navigation anchors".** A `.bzl` file with thousands of symbols (a third-party list of archives)
  produced more than the 4 096 anchors OpenIDEA accepts per file, so the whole file was rejected on every indexing
  pass. At most 2 048 now (definitions first, a quarter kept for its loads), keys of at most 1 024 bytes, no
  duplicates, and every anchor is checked against OpenIDEA's rules (UTF-16 columns, CRLF, line bounds) before it is
  returned.
- **"OpenIDEA did not find gleisdreieck-daemon".** OpenIDEA resolves `process:gleisdreieck-daemon` once, when you allow
  it, on the PATH of your login shell (as cached at its previous start). When the daemon was not on that PATH
  (`~/.local/bin` only in an rc file, or installed after the grant), the plugin silently used its in-IDE engine. It now
  says so once per project, with the fix: Settings › Plugins › Bazel (gleisdreieck) › `process:gleisdreieck-daemon` ›
  *Choose executable…* › `~/.local/bin/gleisdreieck-daemon`, then *Bazel: Connect to Daemon*.
- **Every Bazel command answers.** *Bazel: Run Self-Check* and *Language Support Status* without the daemon run the
  checks the plugin can do in the IDE (engine, permissions, last sync, model files, Project Structure, document index,
  the focused file's targets, language servers), print them to the Bazel output and notify with a summary and what
  needs the daemon. Right after opening, commands decide the engine first instead of failing with "not connected to
  gleisdreieck-daemon". Daemon-only commands (*Show Daemon Log*, *Rebuild Index*, *Suggest Scope*, *Enable Analysis*,
  *Build generated sources*) explain why there is no daemon and what to do.
- **Project Structure JDK.** With the new optional permission `build.read` (low risk; OpenIDEA describes it as "Read
  the project's resolved Maven and Gradle dependencies", the plugin calls only `build.sdks("jdk")`, the IDE's JDKs) a
  module gets a JDK the IDE lists with the major version of Bazel's Java toolchain (`remotejdk25_…` → a listed JDK 25,
  the active one first) instead of being refused. Without it, or without a match, the module JDK is left to the IDE;
  the refusal is logged once per session, not on every sync.
- **install.sh** asks your login shell whether it finds `gleisdreieck-daemon`, as OpenIDEA does, and prints what to do
  when it does not; `--add-to-path` appends `export PATH="$HOME/.local/bin:$PATH"` to `~/.zprofile` (bash: the
  first of `~/.bash_profile`, `~/.bash_login`, `~/.profile` that exists, as bash reads it; fish: `set -gx PATH …` in
  `~/.config/fish/conf.d/gleisdreieck.fish`). Homebrew caveats name *Choose executable…*. docs/daemon-install.md has a
  troubleshooting section for "was not found on PATH".
- docs/UPSTREAM.md: S1 drafted (document index limits too low for monorepos, one warning per skipped document).
- **Daemon mode writes the Java/Kotlin model again, and an edited file stays yours.** After switching from the
  in-IDE engine to the daemon, a Sync left the in-IDE engine's `.classpath` and `workspace.json` (and wrote no
  `java-analyzer.toml`): the daemon had no record of those writes, so it took them for the user's, and Java and Kotlin
  navigation followed a stale model. Both engines now record every language-server file they write in
  `.bazelbsp/model-files.json` too, next to their own records (plugin storage, daemon state), and read it before
  writing, so a switch in either direction keeps the records. One rule for `.project`, `.classpath`,
  `.settings/org.eclipse.jdt.core.prefs`, `java-analyzer.toml`, `workspace.json` and `pyrightconfig.json`: written
  when absent or exactly what the plugin last wrote; with no record at all, only when the file carries the full
  "generated by gleisdreieck (Bazel sync) - do not edit" mark (`workspace.json`: the shape of the plugin's file); **a
  file you edited after the plugin wrote it is kept** by every sync, which says so in the Bazel log, a notification
  and the self-check (reason `user_edited`, also in the in-IDE self-check) — delete it or run *Bazel: Regenerate
  Language Server Files* to hand it back. The daemon records why a sync left a language-server file unwritten
  (`no_jvm_targets_in_scope`, `user_edited`, `user_owned`, `write_eclipse_off`, `no_project_write`, `write_error`)
  and the self-check fails with `MODEL_NOT_WRITTEN_BY_LAST_SYNC` and that reason. kotlin-lsp gets
  `intellij/reloadWorkspace` after every rewrite of `workspace.json`, not once per session.
- **"Bazel: Use This Project View" works in daemon mode** (it only stored the choice, which the daemon read at the
  next IDE start): the plugin sends the new view to the daemon (`root.update`) and starts a sync at once, in either
  engine. Invoked from Search Everywhere or the command palette without a `.bazelproject` selected it offers the
  project's views; also in the editor tab's menu. The self-check names the view (`PV_SETTING`, `PV_CHOSEN`,
  `PV_DEFAULT`). The daemon offers the first sync when it takes over a project synced only by the in-IDE engine.
- **Interrupt the Bazel command you are queued behind.** "queued behind another Bazel command (pid N)" now comes
  with a notification naming that command, and *Bazel: Cancel Running Bazel Command* offers to interrupt it when it
  is not the daemon's own (a terminal, gopls' packages driver; a command the daemon started through `bazelisk`, whose
  Bazel client is bazelisk's child, counts as the daemon's own and is cancelled as its job): after a confirmation showing its pid, running time
  and command line, the daemon sends it Ctrl-C (SIGINT) — only to a live `bazel` client of yours that holds the lock
  of this output base; Bazel's server keeps running (new protocol methods `bazel.lock`, `bazel.interrupt`).
- **No "too many requests to the daemon" errors.** Requests abandoned while the daemon was busy (a long Bazel command)
  no longer hold slots forever; a full queue is drained and retried once; a Bazel job the busy daemon cannot take is
  queued and sent on the next ticks; commands say "gleisdreieck-daemon is busy" instead of failing.
- **Go packages driver:** retries once when Bazel was interrupted rather than failed (exit 255/37, a restarted or
  terminated server, "Another command is running") and logs Bazel's reason (the user's gopls run failed with "bazel
  build failed: exit status 255" while a sync ran).
- **Self-check:** coverage of a non-source file (project view, BUILD, `.bzl`, docs) is SKIP with its kind, not
  `NO_OWNING_TARGET`; "no sync with the daemon yet; files are from the in-IDE engine (age)" instead of
  `SYNC_NEVER_RAN` next to "up to date" (the status line now says "Language servers: no sync yet"); the shareable
  report maps Project Structure to its own line (`roots`, `excluded`, `libraries`, `modules`, `jdk=ide|module`) and a
  jdtls that is not running to `not_running` (both were `outcome=error`); the headless kotlin-lsp check runs with a
  private cache directory and reports SKIP `SERVER_CACHE_IN_USE` when the IDE's kotlin-lsp holds the cache (no
  "Reinstall the server"); reports carry a run line (plugin and daemon versions; the run time becomes "ran N min
  ago" when copied), and *Copy report* asks before copying a report older than 5 minutes.

## 0.2.0 — 2026-12-18

Plugin `gleisdreieck.bazel` 0.2.0 and gleisdreieck-daemon 0.2.0 (launcher-v1 unchanged). **Requires OpenIDEA 0.1.61
or later** (plugin API 1.24, `engines.openidea = "^1.24"`). On OpenIDEA 0.1.58–0.1.60 the plugin registry keeps
offering 0.1.6, the last release for plugin API 1.21. **Upgrade the plugin and the daemon together**
(`brew upgrade gleisdreieck-daemon` or `install.sh` again).

- **Project Structure from the Bazel model** (new optional permission `project.structure`, OpenIDEA's
  `project-structure.set`). After every sync, and when the project opens, the plugin gives OpenIDEA the source, test
  and resource folders (generated sources in `.bazelbsp/gensrc` included), the excluded folders (`bazel-bin`,
  `bazel-out`, `bazel-testlogs`, `bazel-<workspace>`, `bazel-ide-out`, the aspect folders in `.bazelbsp/`, the
  project view's `-dir` exclusions), Bazel's jars with their source jars as libraries (they appear by target label
  under *External Libraries*), and one module per classpath world with its Java level, dependencies and JDK (the
  Bazel toolchain's JDK only when the IDE lists it; otherwise the IDE's JDK). OpenIDEA keeps it in memory, never
  writes it to `.openidea/settings.toml`, puts your own Project Structure first, and removes it when the plugin is
  disabled or uninstalled. Without the permission nothing changes. The model is handed over in
  `.bazelbsp/project-structure.json` (written by the in-IDE engine and by the daemon).
- **The language-server files stay** where a server does not read OpenIDEA's Project Structure: `.project`,
  `.classpath` and the JDT preferences for jdtls (per-root test flags, source attachments, output folder),
  `java-analyzer.toml` for java-analyzer (classpath worlds; its new last module `openidea-project-structure` is an
  empty sink for the flat library list OpenIDEA sends java-analyzer, so worlds keep their own versions),
  `workspace.json` for kotlin-lsp and `pyrightconfig.json`. With the in-IDE engine (no `java-analyzer.toml`)
  java-analyzer now gets Bazel's jars from Project Structure, so Go to Definition into library sources works there.
  Details: docs/DESIGN-v4-lsp.md §2.9.
- **Find Usages and Rename across BUILD files.** The document indexer now also covers the extensionless `BUILD` and
  `WORKSPACE` files and `.sky` (OpenIDEA's `filenames` for document indexers), so Find Usages of a target, a `.bzl`
  symbol or a `.bzl` file lists its uses in every BUILD file, and Rename changes them all. Rename of a Starlark symbol
  now leaves the other files to OpenIDEA's index (the plugin's own bounded search remains for projects with more than
  20 000 Starlark files).
- **`.bazelrc` configs:** Find Usages and Rename of a config name (`build:ci`) cover its `--config=ci` uses in every
  rc file of the project (`.bazelrc`, `*.bazelrc`).
- **macOS without the daemon: `fs.read:/private/var/tmp` is back** (optional). Bazel's default output base on macOS
  (`/private/var/tmp/_bazel_$USER`) can be granted again, so the in-IDE engine builds the Java, Kotlin and Python
  model there without moving the output user root. 0.1.6 had dropped it because OpenIDEA 0.1.60 and older reject an
  absolute POSIX path in a manifest on Windows ([#4](https://github.com/siriusfreak/gleisdreieck/issues/4));
  OpenIDEA 0.1.61, which 0.2.0 requires, accepts absolute paths of any OS on every OS (on Windows and Linux the grant
  covers nothing). `process:chmod` stays a program name (found on `PATH` and pinned with its hash when granted).
- Self-check: the grant list includes `project.structure`; a nudge line reports what was applied (counts only).
- Packaging test: the Homebrew upgrade check reads the linked keg's version (`brew info --json=v2`) instead of
  `brew list --versions`, which lists the old keg too.
- docs/UPSTREAM.md: R1 (syntax-provider highlights never re-requested) is filed as
  [l0ng-ai/openidea#11157](https://github.com/l0ng-ai/openidea/issues/11157).
- Runtime harness: OpenIDEA 0.1.61 (`openidea-server`, rpc protocol 5).

## 0.1.6 — 2026-12-18

Plugin `gleisdreieck.bazel` 0.1.6 and gleisdreieck-daemon 0.1.6 (launcher-v1 unchanged): Windows and remote (WSL,
SSH) fixes. **Upgrade the plugin and the daemon together** (`brew upgrade gleisdreieck-daemon` or `install.sh` again).
Still OpenIDEA 0.1.58 or later (plugin API 1.21).

- **The package installs on Windows** ([#4](https://github.com/siriusfreak/gleisdreieck/issues/4)). OpenIDEA 0.1.60
  and older check `fs.read:`/`process:` paths with the rules of the OS that installs the package, so on Windows the
  absolute macOS paths `fs.read:/private/var/tmp` and `process:/bin/chmod` made the whole manifest invalid (`use an
  absolute path (or ~/…)`), also for a WSL or SSH project, whose plugins run on Linux (the desktop checks the package
  first). The manifest now declares only `~`-relative paths and program names: `fs.read:/private/var/tmp` is gone and
  `process:/bin/chmod` is `process:chmod` (found on `PATH`, approved again on first use). A test checks every
  capability against a replica of the host's parser with Unix and Windows path rules, for 0.1.58–0.1.60 and 0.1.61+.
- **macOS without the daemon:** Bazel's default output base `/private/var/tmp/_bazel_$USER` is no longer covered by a
  grant, so a sync with the in-IDE engine is query-only there (the sync says so). Install gleisdreieck-daemon (it
  reads any output base), or move the output user root under `~/.cache/bazel` (`startup
  --output_user_root=/Users/<you>/.cache/bazel` in `~/.bazelrc`; Bazel then starts with a new output base). Linux,
  WSL and SSH machines (default `~/.cache/bazel`) are unchanged.
- **Starlark is coloured in WSL and SSH windows** ([#2](https://github.com/siriusfreak/gleisdreieck/issues/2)).
  The colours came only from the plugin's syntax provider, which the editor asks once per open, edit or language
  change; in a remote window a file opened before the desktop finished installing the plugin on the server got an
  empty answer and was never asked again (reproduced with `openidea-server` 0.1.60/0.1.61; reported upstream as a
  draft, docs/UPSTREAM.md R1). Starlark now uses the editor's Python mode (`ui-mode = "Python"`), which colours it in
  the window itself; the plugin's semantic colours (rules, builtins, macros, parameters, loaded symbols) still apply
  on top. `.bazelrc`, `.bazelproject` and `.bazelversion` keep the plugin's own colours.

## 0.1.5 — 2026-12-14

Plugin `gleisdreieck.bazel` 0.1.5 and gleisdreieck-daemon 0.1.5 (launcher-v1 unchanged): the changes the OpenIDEA
plugin registry asked for in its review of the 0.1.4 listing. **Upgrade the plugin and the daemon together** (as
before: `brew upgrade gleisdreieck-daemon` or `install.sh` again).

- **Self-check: the copied report no longer carries names.** *Copy report* (`.bazelbsp/self-check.txt`) is built only
  from an allow-list: the fixed check names and hints, a status code per check (`GO_DRIVER_EMPTY_OUTPUT`,
  `KT_FILE_NOT_IN_MODULE`, `SERVER_FILE_HAS_ERRORS`, …), numbers (counts, sizes, durations, exit codes), yes/no facts,
  public tool versions (digits only) and hashed paths. In 0.1.4 it was the full report passed through a redactor that
  hashed paths but kept other words, so a Java module name (`module PaymentsBackend`) or a diagnostic (`cannot find
  symbol LedgerEntry`) could reach a public bug report. Diagnostics, server messages, the driver's stderr and module,
  symbol, target, repository and file names now stay in *Open report* (`.bazelbsp/self-check.md`, local). A test feeds
  sentinel names into every free-text input of every check and asserts none reaches the copied text. The plugin's
  "copied" notice says what the text contains.
- **Self-check: an old report is never copied.** Both reports now start with a format marker line
  (`# gleisdreieck self-check: shareable report, format 2`). *Copy report* copies only a file with that first line;
  a `.bazelbsp/self-check.txt` written by 0.1.4 (with names) or any other file is refused with an offer to run the
  self-check again. The daemon deletes unmarked (0.1.4) reports when the project opens and when a sync starts.
- **Self-check: salted path hashes.** Paths in the copied report are hashed (SipHash-2-4) with a random key created
  once in the daemon's state directory (`selfcheck-salt`, never in a report): stable across runs on your machine, but
  a guessed path cannot be confirmed from its hash.
- **Go:** the automatic `.openidea/settings.toml` write (a Go sync with the daemon when gopls would not find the
  `gopackagesdriver` shim and no driver is configured) no longer replaces a `GOROOT` of your own; a `GOPACKAGESDRIVER`
  of your own was already kept.
- **Docs and permission texts:** the README lists every capability of `plugin.toml` with its risk, including
  `lsp:java-analyzer` and `lsp:gopls` (a status probe only: one `gleisdreieck/probe` notification, no request that
  reads or changes files), `lsp:kotlin-lsp` and `process:/bin/chmod`, plus a table of every file the plugin writes,
  when, and what it never overwrites. The `project.write` reason in the IDE names the automatic settings write and its
  trigger; the `lsp:java-analyzer` reason no longer claims a module lookup the plugin does not do. *Apply Recommended
  IDE Settings* is named next to *Configure Go* wherever it writes the Go keys, the driver script or runs `chmod`; the
  docs say that a deleted `GOPACKAGESDRIVER` is written again by a later sync without a notice (and how to keep it
  out), list `.settings/org.eclipse.jdt.core.prefs` and the `/.openidea/settings.toml` `.gitignore` entry, and that
  `GLEISDREIECK_GOPACKAGESDRIVER=off` disables the shim when it runs but does not prevent its install.

## 0.1.4 — 2026-12-13

Plugin `gleisdreieck.bazel` 0.1.4 and gleisdreieck-daemon 0.1.4 (launcher-v1 unchanged): language support without
extra steps: open the project, sync, and Go, Java and Kotlin navigation work.

**Upgrade the plugin and the daemon together.** The daemon accepts only a plugin of its own version (proto 0.x build id
check): plugin 0.1.4 with daemon 0.1.3 (or the reverse) falls back to the in-IDE engine with "This plugin needs a newer
gleisdreieck-daemon". `brew upgrade gleisdreieck-daemon` or running `install.sh` again updates the daemon (and installs
the `gopackagesdriver` shim); the launcher does not change, so OpenIDEA does not ask to approve
`process:gleisdreieck-daemon` again.

- **Go:** gopls looks for `gopackagesdriver` only when it starts: if gopls was already running when you updated,
  **restart it once** (reopen the project). After that, no *Configure Go* and no reopen are needed.
- **Kotlin, known host limitation:** a `pom.xml`/`build.gradle*` in a directory above the Kotlin sources (for example a
  TeamCity plugin with its own `pom.xml`) makes OpenIDEA start kotlin-lsp there, where it does not see the Bazel model
  (`workspace.json`). The sync reports it (state `blocked`); rename or remove those build files, or exclude their
  directories, until OpenIDEA accepts `workspace.json` as a kotlin-lsp root marker
  ([l0ng-ai/openidea#9997](https://github.com/l0ng-ai/openidea/issues/9997)).

- **Go without Configure Go or a reopen** (gleisdreieck-daemon): the daemon release ships `gopackagesdriver`, a shim
  that gopls finds on `PATH` and that runs a synced workspace's `.bazelbsp/gopackagesdriver.sh` (other Go projects
  fall back to `go list`). Every sync writes the script; the daemon installs the shim into `~/.local/bin` if gopls
  would not find it. A gopls started before the first sync needs one restart (a notice says so with `lsp:gopls`).
- **Go: "packages.Load error: unexpected end of JSON input" fixed.** The driver no longer sets a query scope (rules_go
  then answered gopls' first load with nothing), loads the synced Go packages instead of every package below the root,
  logs to `.bazelbsp/gopackagesdriver.log` and reports the driver's real error to gopls and in the status tooltip.
- **Java on java-analyzer** (OpenIDEA's default Java server on recent builds): the sync writes `java-analyzer.toml`
  with one module per classpath world (per `rules_jvm_external` repository set and Java level), generated sources,
  Maven sources and the Bazel JDK. `.classpath` stays for jdtls.
- **Bazel: Run Self-Check** tests the setup on the focused file (model coverage, the Go driver run like gopls,
  java-analyzer/kotlin-lsp started headless) and copies a short, privacy-safe report. **Bazel: Language Support
  Status** is the quick form.
- **Kotlin:** a `pom.xml`/`build.gradle*` in a subdirectory makes OpenIDEA start kotlin-lsp there, without
  `workspace.json`; the sync now reports it (state `blocked`).
- Packaging: `icons/test.svg`, `icons/package.svg` and the `bazel_rdeps` MCP tool were missing from the 0.1.3 package.
- New optional grants `lsp:java-analyzer` and `lsp:gopls` (status checks only).

## 0.1.3 — 2026-12-13

Plugin `gleisdreieck.bazel` 0.1.3 and gleisdreieck-daemon 0.1.3 (launcher-v1 unchanged): milestone M-A of
docs/DESIGN-v4-lsp.md — the language servers see the same Bazel configuration as the sync, and generated sources
without a build.

**Upgrade the plugin and the daemon together.** The daemon accepts only a plugin of its own version (proto 0.x build id
check): plugin 0.1.3 with daemon 0.1.2 (or the reverse) falls back to the in-IDE engine with "This plugin needs a newer
gleisdreieck-daemon". `brew upgrade gleisdreieck-daemon` or running `install.sh` again updates the daemon; the
launcher does not change, so OpenIDEA does not ask to approve `process:gleisdreieck-daemon` again.

- **Generated proto/gRPC (and genrule) sources need the daemon:** the in-IDE engine does not build them.
- **Go:** the packages driver's new flags (and `GOROOT`) reach gopls only when it starts: after the first sync with
  0.1.3, **reopen the project once** (until OpenIDEA can restart a language server with a new environment,
  [l0ng-ai/openidea#9954](https://github.com/l0ng-ai/openidea/issues/9954)).
- The first sync after the upgrade rewrites the language-server files (0.1.x models count as stale).

- **Generated code without a build** (gleisdreieck-daemon): the sync also builds protoc/grpc/genrule output (companion
  aspect `gd_gensrc`, output group `gd-gensrc`; no javac or kotlinc for your targets) and unpacks it into
  `.bazelbsp/gensrc/`, listed as generated source roots in `.classpath` and `workspace.json`. Setting
  `generatedSources` (`auto`/`off`). *Build generated sources* for annotation-processor/KSP output of the targets of an
  opened file.
- **One recorded configuration:** every sync records its effective Bazel options; `.bazelbsp/flags` holds the sync's
  flags for helpers; an rc-file or lockfile change that changes the options marks the language-server files
  `stale(options)` in the status (one `bazel build --nobuild`). Old models (0.1.x) count as stale.
- **Go:** the packages driver runs Bazel with the sync's flags (and `GOTAGS`), the project view's directories as query
  scope; *Configure Go* also sets `GOROOT` to the Bazel Go SDK.
- **Kotlin:** compiler plugins from Maven point at the downloaded jar, `apiVersion`/`languageVersion` come from the
  Kotlin toolchain, `javaSettings` carries the Java level, the standard library comes from the toolchain.
- **Java:** the language level falls back to the Java toolchain's `source_version` (`--java_language_version`).
- Tools: `tools/lsp-probe` (real language servers against a synced fixture), fixtures `ws-proto`, `ws-proto-mini`.

## 0.1.2 — 2026-12-09

Plugin `gleisdreieck.bazel` 0.1.2 and gleisdreieck-daemon 0.1.2 (launcher-v1 unchanged): Go and Kotlin navigation,
Java model fixes.

**Upgrade the plugin and the daemon together.** The daemon accepts only a plugin of its own version (proto 0.x build id
check): plugin 0.1.2 with daemon 0.1.1 (or the reverse) falls back to the in-IDE engine with "This plugin needs a newer
gleisdreieck-daemon". `brew upgrade gleisdreieck-daemon` or running `install.sh` again updates the daemon; the
launcher does not change, so OpenIDEA does not ask to approve `process:gleisdreieck-daemon` again.

- **Go:** after *Configure Go* (offered once after a sync), **reopen the project once**: gopls reads `GOPACKAGESDRIVER`
  only when it starts.
- **Kotlin:** Go to Definition needs JetBrains' kotlin-lsp, which reads the `workspace.json` the sync now writes.
- **Java:** jdtls 1.63 and later needs a **Java 25 runtime** for OpenIDEA to launch it (the project itself can still
  target an older Java). If Java files say "No language server available", open Settings › Languages & Frameworks ›
  Language Servers and read jdtls' status: "jdtls needs JDK 25 or newer" means no Java 25 was found. Install a JDK 25,
  or pick one in Settings › Languages & Frameworks › Java › Language Server › JDK.

### Added
- Go navigation in rules_go workspaces (DESIGN.md A22): gopls now gets rules_go's packages driver, so *Go to
  Declaration*, completion and diagnostics work across Bazel Go packages (they failed with "Cannot find declaration to
  go to" and red files). After a sync that finds rules_go or `go_*` targets while `GOPACKAGESDRIVER` is not set, one
  notification offers **Configure Go** (also *Bazel: Configure Go Packages Driver (gopls)* in the Tools menu): it
  writes `.bazelbsp/gopackagesdriver.sh` (`bazel run @rules_go//go/tools/gopackagesdriver` with rules_go's repository
  name in your workspace, e.g. `io_bazel_rules_go`, and the project view's `bazel_binary`), sets `GOPACKAGESDRIVER` and
  gopls `directoryFilters` in `.openidea/settings.toml` (keeping your settings and your own driver), and asks you to
  reopen the project. *Apply Recommended IDE Settings* includes the same keys. Syncs keep the script current when
  rules_go's repository name changes. See the user guide's Go section.
- The script must be executable: gleisdreieck-daemon writes it with mode 0755; the in-IDE engine runs `/bin/chmod`
  when you grant the new optional permission `process:/bin/chmod`, and otherwise shows the `chmod` command to run.
- *Add Generated Files to .gitignore* also lists `/.openidea/settings.toml` once it holds this machine's driver path.
- Kotlin navigation (DESIGN.md A23): Go to Definition in `.kt` files did nothing, because kotlin-lsp had no project
  model in a Bazel tree. The sync now writes `workspace.json` at the project root for kotlin-lsp (JetBrains Kotlin
  LSP) when the project has Kotlin targets: one module per source directory with its dependencies, test modules with
  `associates` (so `internal` is visible), the downloaded Maven jars with their sources, rules_kotlin's standard
  library, the Bazel toolchain JDK and the Kotlin compiler settings. A user-owned `workspace.json` (for example Nx's)
  is never overwritten. New optional permission `lsp:kotlin-lsp`: after the first sync the plugin asks a running
  kotlin-lsp to read the file. Both engines (in-IDE and daemon).
- A `.java` or `.kt` file the language servers cannot see gets a notification with the reason: its directory is not
  in the project view (*Add to project view*), the project view excludes it with `-dir` (*Remove exclusion*, also when
  a target owns the file; before, such files got no notification), or the project view covers it but no target has
  it in `srcs` (then the notification says so instead of offering *Add to project view*, which could not help).
- With `lsp:jdtls`/`lsp:kotlin-lsp` granted, the plugin tells you when jdtls or kotlin-lsp does not start for the
  project, and where to install it (jdtls 1.63+ needs JDK 25).
- After a sync the plugin warns when `.gitignore` ignores `.project`, `.classpath`, `.settings/` or
  `pyrightconfig.json` (the IDE then never reports their changes, so jdtls/pyright keep the old model) and offers
  *Stop ignoring them* (new command *Bazel: Stop Ignoring Language Server Files in .gitignore*, which appends `!/…`
  lines). It also warns about `pom.xml`, `build.gradle*`, `settings.gradle*` and `.idea/modules.xml`, which make the
  servers import another build.

### Fixed
- `.classpath`: a target in a directory the project view excludes (`-dir`), or outside the opened directory, vanished
  (no source folder and no jar), so code depending on it was unresolved; it is now a library. Test targets' own
  output jars are no longer listed. Maven libraries point at the downloaded jar (exists after the repository fetch)
  instead of Bazel's `header_`/`processed_` copies, which exist only after a build. With two versions of one artifact
  (two `rules_jvm_external` repositories) the version most modules depend on comes first (jdtls uses the first one;
  it was the alphabetically first repository); the sync log names the conflicts. Kotlin targets' output jars stay:
  they are jdtls' only view of Kotlin classes.
- The `fs.read` grant texts said `~/.cache/bazel` was for Linux. It is the grant for any output base under
  `~/.cache/bazel` (also macOS with `--output_user_root`). The sync's warning now names the grant that covers your
  output base, or says that none does and suggests gleisdreieck-daemon.
- A sync that ends without writing the language-server files (query-only sync, settings off, no `project.write`, a
  file open with unsaved changes) now warns with the reason and keeps it in the status tooltip; write errors were only
  logged. The model's remarks (version conflicts, guessed source roots) are logged as `model: …`.

### Changed
- Daemon protocol: new method `model.configure_go` (additive). Update plugin and daemon together; with an older daemon
  *Configure Go* asks you to update it.
- *Apply Recommended IDE Settings* in daemon mode previews the daemon's settings change (it showed the in-IDE
  engine's, which has no model in daemon mode).

## 0.1.1 — 2026-12-08

Plugin `gleisdreieck.bazel` 0.1.1 and gleisdreieck-daemon 0.1.1 (launcher-v1 unchanged). Bug fixes only.

**Upgrade both together.** Until protocol 1.0 the daemon accepts only a plugin of its own version (proto 0.x build
id check): plugin 0.1.1 with daemon 0.1.0 (or the reverse) falls back to the in-IDE engine with "This plugin needs a
newer gleisdreieck-daemon". Update the daemon with `brew upgrade gleisdreieck-daemon` or by running `install.sh`
again; the launcher does not change, so OpenIDEA does not ask to approve `process:gleisdreieck-daemon` again.

### Fixed
- Sync (plugin and daemon): a full sync could hang for minutes at `bazel mod graph --output=json` (Bazel resolving the
  whole module graph, e.g. waiting on a module registry). The root module's direct dependencies are now read from
  `MODULE.bazel` (including `include()`d files) with the Starlark parser, without Bazel or network; `mod graph` is only
  a fallback, limited to 45 s. All metadata Bazel calls of the sync have time limits with a fallback (`bazel info`,
  options probe, `mod dump_repo_mapping`, `mod show_repo`, `query //external:*`), reported in the log and the status
  tooltip; repeated identical Bazel progress lines are collapsed in the sync console.
- Plugin: with `process:gleisdreieck-daemon` granted but the daemon not installed, *Bazel: Sync* right after opening
  failed with "not connected to gleisdreieck-daemon". Commands now decide at once (the host's start error says the
  program is missing) and run in-IDE; a job submitted while `ensure` still runs is queued until the decision.
- Plugin: "gleisdreieck-daemon was installed after you allowed it" only when a daemon was seen before; otherwise the
  daemon counts as not installed (silent on small repositories, [Install instructions] on large ones and on
  *Connect to daemon*). A removed approved program is "not installed", not "may not be started".
- Daemon: `gleisdreieckd --version` / `-V` prints the engine version (was a usage error).
- Daemon: a `MODULE.bazel.lock` written by Bazel during the first index (workspaces without one) no longer makes the
  next reconciliation re-query packages and re-index external repositories; an indexed external repository is indexed
  again only when Bazel fetched it again (its marker file changed).
- Daemon: external repositories were indexed with 0 packages (Bazel 7.5–9.3 print a visible repository's packages
  by apparent name, `@rules_java//pkg`, unless `--consistent_labels` is given). The package list now passes it, and
  labels typed with an apparent name (`@rules_java//java:x`) resolve, complete (`@rul` offers `@rules_java//`) and
  select sync scope through the root module's repository mapping, which is kept across daemon restarts. On Bazel 9,
  repositories served from the repo contents cache (no marker file) now count as fetched, so they index on demand.

## 0.1.0 — 2026-12-08

First release. Plugin `gleisdreieck.bazel` 0.1.0 (OpenIDEA 0.1.58 or later, plugin API `^1.21`) and
gleisdreieck-daemon 0.1.0 with launcher-v1.

### Plugin
- **Project import**: quick sync (`bazel query`) followed by a full sync with the IntelliJ aspect: targets, libraries,
  source roots, generated sources, Python paths, test data. Partial sync of selected or changed packages, sync on open
  when needed, interrupted-sync recovery, Bazel 7 and 8 (Bzlmod and `WORKSPACE`).
- **Project view** (`.bazelproject`): located like hirschgarten does, created on first sync, editing support
  (completion, diagnostics, hover, links), commands to add or exclude directories.
- **Language-server files**: Eclipse `.project`/`.classpath` for jdtls (Java/Kotlin) and `pyrightconfig.json`.
- **Targets tool window** and **Search Everywhere › Bazel Targets**.
- **Run/test/debug**: detected run configurations for test and binary targets, the **Bazel** run-configuration type,
  a test tree from Bazel's output and `test.xml`, JVM debugging over JDWP, Run Anything (`bazel …`), gutters in BUILD
  and source files, argument completion.
- **Build**: build target / file / packages / project view; compiler errors as editor problems (BEP and Run output).
- **Editing**: Starlark (completion, definition across `load()` and external repositories, hover docs for built-ins,
  diagnostics, signature help, rename, links, highlights, selection ranges, buildifier formatting, injections),
  `.bazelrc` (commands, configs, flags), `.bazelversion`.
- **Daemon mode** (optional): with gleisdreieck-daemon reachable, indexing, syncs, builds, target search and the targets
  view run in the daemon; large-repo mode with an explicit scope above `largeRepoTargets`, *Suggest Project View
  Scope*, *Analyse Current File*, daemon status/restart/stop/log commands, onboarding for the `process:` grant
  (`Unpinned`/`PinChanged` guidance). Falls back to the in-IDE engine when the daemon is not available.
- Editor providers in daemon mode answer from caches; a BUILD-file gutter makes at most one bounded daemon round trip
  per file and fetches the rest in the background (release-gate finding G4-1).

### gleisdreieck-daemon 0.1.0
- One daemon per Bazel workspace, shared by every IDE window and the command line; Unix-socket RPC only (no TCP).
- On-disk target index (open in milliseconds after a restart), file-system walk, sharded `bazel query` indexing,
  incremental updates on BUILD/`.bzl` changes, reconciliation after downtime, target search, owners and label lookups.
- Sharded aspect syncs with priorities, cancellation and resume; builds with diagnostics; run configurations and
  model files for the plugin.
- `queryServer`: `main` (default, your Bazel server) or `separate` (a second Bazel server; no extra cost for your own
  commands). See [`docs/user-guide.md`](docs/user-guide.md#query-server-qob-and-the-main-lane-cost) for the measured
  trade-off.
- Disk budget, idle exit, engine upgrade in place (same pid), crash-loop protection, optional login service
  (`install.sh --service`).
- Distribution: `install.sh`, Homebrew tap `siriusfreak/tap`, `cargo install`. Release binaries for macOS (arm64,
  x86-64; not Apple-signed) and Linux (x86-64, ARM64, glibc 2.30+).

### Known limitations
See [`docs/user-guide.md` › Known limitations](docs/user-guide.md#known-limitations) and
[`docs/UPSTREAM.md`](docs/UPSTREAM.md) (OpenIDEA issues #8400–#8416, #8438–#8446). The v3 release gate
([`docs/reports/v3-release-gate.md`](docs/reports/v3-release-gate.md), round 6) left two open items at 1 M targets
under heavy load: the daemon-side editor-request p99 during a sync on the `main` lane (1 of 4 runs 1.34 % over 3 ms)
and one late editor result in 1 of 3 runs (addressed by the G4-1 gutter change above, not yet re-measured in the IDE).
