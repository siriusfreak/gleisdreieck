# Java/Kotlin click-to-navigate does not work: every way the `.classpath` route fails

Read-only analysis of gleisdreieck 0.1.1 (HEAD `26dbe13`) and `_ref/openidea` (`6b0490c`, API 1.21).
Reported setup: bzlmod monorepo, about 1 000 targets in scope, Java, Kotlin and Go. macOS, with the Bazel output base
under `~/.cache/bazel` because of the user's own `--output_user_root`. In-IDE engine of v0.1.1, possibly without the
daemon. Repo paths are relative to the repo root. OpenIDEA paths start with `_ref/openidea/`.

Tags:
- **CODE**: read in our source or OpenIDEA's.
- **RUNTIME**: verified in `docs/runtime-verification.md`.
- **SERVER**: jdtls or kotlin-lsp behaviour. Not verified here.
- **UNVERIFIED**: plausible, but no run backs it.

---

## 0. TL;DR: the most likely causes for this user, in order

1. **No aspect sync, so the sync was query-only and no `.classpath` was written.** Two grants are behind this, and both
   are optional with risk **High** (`_ref/openidea/crates/ide-extension/src/capability.rs:120-130`). OpenIDEA does
   not grant High-risk capabilities by default.
   - `project.write`
   - `fs.read:~/.cache/bazel`

   Our manifest reason and the user guide both describe `fs.read:~/.cache/bazel` as the **Linux** grant
   (`plugin/plugin.toml:26`, `docs/user-guide.md:53`). A macOS user grants `/private/var/tmp` or nothing. Their
   output base `~/.cache/bazel/...` is then unreadable. `choose_route` returns `QueryOnly::NoRead`
   (`crates/gd-engine/src/sync/job.rs:929-962`), and S10 is skipped (`job.rs:2188-2193`). The only signs are:
   - an *Info*-level notification, shown once per session;
   - a status text, "Bazel: synced (query only)", with the reason in the tooltip.

   The user guide also understates what a missing `fs.read` costs: "Slower sync through query; fewer test details". In
   fact there is **no Java/Python model at all**.
2. **Kotlin navigation cannot work by design.** kotlin-lsp imports Gradle, Maven and AGP only (`languages/kotlin.toml:19`;
   the kotlin-lsp README fetched 2026-12-08 lists only "Gradle, including KMP", "Maven" and "AGP (experimental)").
   - We give jdtls the Kotlin *output jars* only.
   - Go to Definition **in `.kt` files** never works.
   - From Java *into* Kotlin, it lands in a decompiled class at best.
   - The user guide does not say this.
3. **The library jars don't exist.** The default sync is analysis-only (`buildOnSync = false`). It builds no jars, so
   `.classpath` lists jars that are missing. RUNTIME 4.2: 12 of 13 were missing on a fresh output base. jdtls then
   cannot resolve any library import until the user runs *Build and Sync*.
   - With a remote cache and Build without the Bytes, even earlier `bazel build`s leave no dependency jars on disk.
   - The hint is an Info notification, once per session, based on a sample of only 32 jars.
4. **jdtls never sees the file, or never reloads it.** Three ways:
   - The repo's own `.gitignore` lists `.project`, `.classpath` or `.settings/`. That is common in Java monorepos.
     OpenIDEA then drops their change events, both for the LSP watchers and for root re-detection (RUNTIME R13/R17).
   - jdtls was already running in "invisible project" mode before the first `.project` appeared (UNVERIFIED).
   - A `pom.xml`, `build.gradle` or `settings.gradle` in the tree takes over the import (SERVER; the host part is CODE).

The cheapest decisive test: run **Bazel: Regenerate Language Server Files** (`write-model`). Its notification names
the gate that blocks (§3, step 3).

---

## 1. The route and its gates (in-IDE engine)

```
open → quick sync (query) → full sync (S0–S11)
  S2 bazel info ─► choose_route:  project.write? infoSource≠query? stat(output_base) allowed?
                    └─ any "no" → QueryOnly snapshot (model = empty) ──────────────► S10 skipped
  S7 aspect build (intellij-info [+ intellij-build]) → BEP (≤ 16 MiB) → S8 read *.intellij-info.txt (fs.read)
  S8b package reads (≤ 2 000) → gd_sync::model::build_with → JvmModel (java = None if no imported JVM target)
  S9 commit snapshot
  S10 sync_writer: outcome≠QueryOnly ∧ (writeEclipseFiles ∨ writePyrightConfig) ∧ project.write
       → write_files(.project, .classpath, .settings/org.eclipse.jdt.core.prefs) if absent-or-ours
  S11 status; plugin: JobFinished → nudge jdtls (lsp:jdtls)
jdtls: root = outermost .project/pom/gradle marker; Eclipse importer reads .classpath; watcher reload
```

Code: `crates/gd-engine/src/sync/job.rs:929-962` (route), `:1631-1700` (BEP and status), `:1816-1831` (info reads),
`:1985-2037` (model), `:2188-2210` (S10); `crates/gd-engine/src/model_write.rs:183-321`;
`crates/gd-model-writers/src/lib.rs:181-250`; `plugin/src/effects.rs:489-502` (nudge).

---

## 2. Every condition, grouped

Columns:
- **Seen**: what the user can observe.
- **Sev**: severity for this user.
  - H: navigation broken everywhere.
  - M: navigation broken in a subset.
  - L: degraded.

### A. The model step never runs, or runs with an empty model

| # | Condition | Code | Seen | Sev |
|---|---|---|---|---|
| A1 | `project.write` not granted → `QueryOnly::NoWrite`. S10 also checks it again. | `sync/job.rs:930-940`, `:2192` | Info notification "Full Bazel sync needs write access" [Grant access], **once per session** (`engine/job.rs:248-252`). Status "Bazel: synced (query only)", tooltip "Info source: query (grant 'project.write' for the aspect sync)" (`job.rs:79`, `:2263`). | H |
| A2 | No `fs.read` grant covers `bazel info output_base` → `QueryOnly::NoRead(ob)`. The manifest can declare only fixed paths: `fs.read:~/.cache/bazel`, `fs.read:/private/var/tmp` (`plugin.toml:17-18`). OpenIDEA allows only **declared** capabilities to be granted (`_ref/openidea/crates/ide-host/src/plugins/mod.rs:1369-1371`). An `--output_user_root` outside both paths (e.g. `/Volumes/build/bazel`, `~/bazel-out`) can **never** be granted in-IDE (upstream #8406). For this user the path is covered, but labelled "Linux". | `job.rs:943-960`; `plugin/src/hostio.rs:308-316`; grant check `_ref/openidea/crates/ide-plugin/src/sandbox.rs:476-530` (canonicalises both sides, so `/var/tmp` vs `/private/var/tmp` and `~` are fine) | Info notification "Bazel sync needs read access to the output base" naming the actual path, but also "macOS /private/var/tmp, Linux ~/.cache/bazel", which points a macOS user at the wrong entry. Tooltip "Info source: query (grant 'fs.read' for <ob> to read aspect results)". | **H (most likely)** |
| A3 | Setting `infoSource = query`. | `job.rs:941-943` | Tooltip "Info source: query (setting infoSource)". No notification. | H |
| A4 | Only a quick sync ran. Quick syncs never reach S10. | `job.rs:1238-1240` | "Bazel: synced"-style status, no model. | H |
| A5 | The root is *large*: the plugin's BUILD glob reached `FIND_CAP` = 10 000 files. A monorepo can have that many BUILD files even when only about 1 000 targets are in scope. Then there is no automatic full sync, only the quick sync. | `crates/gd-engine/src/hostio.rs:124`, `limits.rs:73`, `engine.rs:412-430` | Tooltip line "Large repository (10,000+ BUILD files): no automatic full sync in in-IDE mode; install gleisdreieck-daemon…" (`engine.rs:850-857`). No notification. | H (until the user runs *Bazel: Sync Project*) |
| A6 | In-IDE guards: quick-sync query > 40 000 targets or > 96 MiB, or index JSON > 12 MiB → `TooLarge`. Nothing automatic runs afterwards, and the marker persists. The query scope is the project view, so this matters with `directories: .` on a monorepo. | `limits.rs:63-70`; `job.rs:629-648` | Warning "…too large for in-IDE mode" [Open project view]; status `TooLarge::STATUS`. | H |
| A7 | BEP JSON > 16 MiB → `bep_too_large`. No info files are read, so `model.java = None` and nothing is written. **Build and Sync** is more exposed: the `intellij-build` output group adds every jar to the BEP. That is the very action we recommend for A-missing-jars. | `limits.rs:62`; `job.rs:1644-1650`, `:2264-2272` | Warning "Build event file too large … Use `shard_sync: true`". Status "Bazel: synced (partial)". | H (size-dependent, UNVERIFIED for this repo) |
| A8 | The sync build fails without info files, OOM (exit 33), bad command line, lock held, cache eviction, or the BEP is incomplete. The previous snapshot is kept. | `job.rs:1660-1720` | "Bazel sync failed: …" | H on a first sync |
| A9 | `writeEclipseFiles = false`. | `model_write.rs:170-174`, `job.rs:2189` | Nothing at all. | H |
| A10 | No *imported workspace JVM target* (`is_jvm_module`) → `java = None`. For example, the project view lists only Go directories. | `crates/gd-sync/src/model.rs:406-410`, `:747-750` | Nothing. `write-model` says "The project has no Java, Kotlin or Python targets". | H |
| A11 | The project is untrusted (Restricted Mode), or neither `process:bazel` nor `process:bazelisk` is granted or resolvable (Dock-started IDE `PATH`). | `engine.rs:380-385`; user guide Troubleshooting | "Nothing happens on open". | H |
| A12 | The project root is **above** the Bazel workspace (MODULE.bazel in a subdirectory). The plugin does not detect it. | `engine.rs:812-822` | No Bazel status item. | H |
| A13 | Reopen with `syncOnOpen = ifNeeded` after a complete sync: no sync, so no rewrite. Harmless while the files are still there and still ours. | `engine.rs:386-395` | — | — |

### B. Files are written, but jdtls gets a model it can't use

| # | Condition | Code | Seen | Sev |
|---|---|---|---|---|
| B1 | **Library jars missing**: analysis-only sync uses `interface_jars[0]`. Those exist only if something built them. With a remote cache (`--remote_download_toplevel/minimal`, Bazel ≥ 7 default with a remote cache), dependency jars never land on disk. jdtls tolerates missing jars, but every library import stays unresolved (RUNTIME U-12). The check samples **32** jars and runs only when `!built`. A later `bazel clean` or output-base GC is never noticed. | `model.rs:646-653`; `job.rs:45`, `:2215-2245` | Info "Run Build and Sync to resolve libraries" [Build and Sync], once per session. Log "N of M checked library jars do not exist yet". | **H** |
| B2 | Ownership: an existing `.project`, `.classpath` or JDT prefs without our recorded hash is "User" (`lib.rs:255-260`). Automatic writes skip it. *Regenerate* replaces it only if it carries `GENERATED_MARK`, so a hand-written or older-tool file (bazel-eclipse, a colleague's Eclipse) **wins forever**. The recorded hash is lost if plugin storage is reset, which makes even our own file "User" until *Regenerate*. | `model_write.rs:244-258`, `:285-301` | Warning "Language-server files were not updated" [Regenerate], once per session. Log "language-server files left unchanged (edited outside the plugin)". | H |
| B3 | Write error (e.g. `.classpath` open with **unsaved edits**: the host's `check_unsaved`; or a path resolving out of the root). In S10 it is **only logged**: `sync_writer` returns log lines and never notifies. Contrast the explicit command, which notifies at `:562-569`. | `model_write.rs:226-228`, `:308-321` | Log "cannot write .classpath: …". **Silent.** | H (rare) |
| B4 | Project root **below** the workspace (opened `services/foo`; `MaybeInside`). `rebase_model` **drops source roots outside the project root** (`lib.rs:422-433`). Those targets are still *modules*: `import_depth` defaults to −1, which imports everything reachable (`crates/gd-projectview/src/lib.rs:158`, `crates/gd-sync/src/graph.rs:326-358`). So they are never added as libraries either (`model.rs:775-786` skips `module_labels`). **Every in-repo dependency outside the opened folder is unresolved.** | as cited | Nothing. | H for that layout |
| B5 | Prefix detection is a string comparison of `bazel info workspace` with the IDE root. It knows only the `/private/{tmp,var,etc}` alias (`crates/gd-engine/src/build.rs:58-74`). If the project is opened via a symlinked path (e.g. `~/src` → `/Volumes/work/src`) and the root lies below the workspace, the prefix becomes `""` and all relative paths are wrong. | as cited | Nothing. | M (layout-dependent) |
| B6 | **Wrong source roots.** A `rules_java` conventional root (`java/`, `javatests/`, `src/`, `testsrc/`, Maven layout) is taken **without reading the package** (`model.rs:264-270`, `:438-443`). A layout like `svc/src/server/Foo.java` with `package com.acme.svc.server` gets root `svc/src`, so jdtls sees the wrong FQN and the type is not found. Directories over the 2 000 package-read budget fall back to convention (`limits.rs` `package_reads_max`). The model's warnings about mismatches and guesses (`model.rs:581-596`) are **never logged or shown**: `ProjectModel.warnings` has no consumer outside the fake. | as cited | Nothing. jdtls marks "declared package does not match". | M |
| B7 | One flat Eclipse project for the whole scope (by design, `model.rs:1-8`). Duplicate FQNs across roots give "type already defined". Two versions of one library: the first in name order wins. Test-only deps are visible to main. | `lib.rs:181-250` | jdtls errors. | L–M |
| B8 | Generated sources (proto, AutoValue, Dagger, other APT) are never source folders. They arrive as `<label>_generated` and module output jars with the srcjar as `sourcepath`, so only after they are built. jdtls runs no annotation processing for this project. | `model.rs:677-697`, `:764-766` | Unresolved generated types until Build and Sync; then read-only `jdt://` documents. | M |
| B9 | JDK and level. `.classpath` names the default `JRE_CONTAINER`, which the IDE binds to its default or project JDK. The level comes from javacopts `-target/--release/-source` only (`model.rs:709-735`). A repo that sets the level with `--java_language_version` or the toolchain `source_version` gets **no** compliance in `.settings/org.eclipse.jdt.core.prefs` (`lib.rs:128-146`), so jdtls uses its default level (SERVER). The toolchain JDK reaches the IDE only through the explicit `apply-ide-settings` plus a reopen. | as cited | Syntax errors on newer language features. Navigation mostly survives. | L–M |
| B10 | Source attachments: `sourcepath = source_jars[0]` exists only when the repository rule fetched sources. `rules_jvm_external` defaults to `fetch_sources = False` (SERVER/ruleset). | `model.rs:663-670` | Navigation lands in Fernflower-decompiled classes (`languages/java.toml` `contentProvider`). | L |

### C. Host and jdtls side

| # | Condition | Code | Seen | Sev |
|---|---|---|---|---|
| C1 | **The user's `.gitignore` (or `.git/info/exclude`) ignores `.project`, `.classpath` or `.settings/`.** OpenIDEA's watcher puts ignored paths into `batch.ignored` (`_ref/openidea/crates/ide-vfs/src/watch.rs:1045-1076`). Only created, modified and removed paths go to LSP watchers (`_ref/openidea/crates/ide-host/src/project.rs:3009-3021`) and to root re-detection (`project.rs:749`). So jdtls never reloads after a sync, and a jdtls that started before the first write never learns of the `.project`. `gitignore-add` cleans only **our** block (`model_write.rs:459-488`). RUNTIME R13/R17 confirmed the effect for our own entries. The `lsp:jdtls` nudge (`java/projectConfigurationUpdate`) is the only bypass, and it is optional and High-risk. | as cited | Files exist and are correct, but jdtls behaves as if they don't. | **H (likely in Java monorepos)** |
| C2 | jdtls was already running before the first `.project` existed. With no root marker, the server root is the project root (`_ref/openidea/crates/ide-lsp/src/launch.rs:288-302`), and OpenIDEA configured an *invisible project* with `sourcePaths` (`_ref/openidea/crates/ide-workspace/src/roots/java.rs:5-18`). Whether jdtls switches to the Eclipse importer when a root `.project` appears later is **UNVERIFIED**: the M3 runs do not cover this order. The nudge targets the `.project` URI of a project jdtls has not imported. | as cited | Navigation only within open files and the JDK. Fixed by restarting the Java server or the IDE. | M–H (UNVERIFIED) |
| C3 | A `pom.xml` or `build.gradle(.kts)` **next to** the root `.classpath`: the host ignores `.classpath` (`_ref/openidea/crates/ide-workspace/src/roots/eclipse.rs:113-119`), and jdtls's Maven/Gradle importer most likely claims the folder (SERVER). `settings.gradle*` at the root is not in the host's check, but it is a jdtls marker (`languages/java.toml:35`). | as cited | Maven/Gradle import, or an import error. | H |
| C4 | **Nested** `pom.xml`/`build.gradle` anywhere in the monorepo (tools, legacy modules, vendored code). Maven and Gradle import are on (`languages/java.toml:72-73`). jdtls imports them as nested projects, and their files use *those* classpaths, not ours (SERVER). A Gradle import can also run for a long time (wrapper download) and delay everything. Before our `.project` exists, such a folder even gets its own server root (`launch.rs:288-302`). | as cited | Some subtrees navigate, others don't. Long "Importing projects". | M (UNVERIFIED) |
| C5 | jdtls is not installed. With `fallback` servers, `java-analyzer` or `kmp-lsp` serves `.java`, and whether they read Eclipse `.classpath` is unknown. | `languages/java.toml:33-95` | Install hint. | H |
| C6 | Without `lsp:jdtls`, the only reload path is file watching (fine unless C1). | `plugin/src/effects.rs:489-502` | — | L |

### D. Kotlin

| # | Condition | Code | Sev |
|---|---|---|---|
| D1 | kotlin-lsp, kotlin-language-server and kmp-lsp all use root markers `settings.gradle*`, `build.gradle*` and `pom.xml` only (`_ref/openidea/languages/kotlin.toml:19,29,38`). In a Bazel tree kotlin-lsp starts at the project root with nothing to import. There is no route (verify-project-model §f; DESIGN A23 "Host H1"). **Go to Definition in `.kt` files does not work.** | H (by design) |
| D2 | Java → Kotlin works only through Kotlin output jars on `.classpath` (`model.rs:677-697`: `non_java`). Those exist only after a build (B1), and the attached source jar holds `.kt` files that jdtls cannot map. So the result is a decompiled class, never the `.kt` source. | M |
| D3 | The Kotlin stdlib is added only from `@@rules_kotlin…//kotlin/compiler:kotlin-stdlib*`/`annotations` targets **present in the graph** (`model.rs:700-707`, `:788-794`). If the toolchain's stdlib is not reached by the aspect walk and not a Maven dep, `kotlin.*` types in Java-visible signatures stay unresolved. | L |
| D4 | `.kt` files inside Java source roots are ignored by jdtls (not Java-like). That is harmless, but it means "source roots present" proves nothing for Kotlin. | — |

### E. Daemon vs in-IDE

| Aspect | In-IDE (WASM) | Daemon (`gleisdreieckd`) |
|---|---|---|
| Output-base access | needs a declared `fs.read:` grant covering `output_base` (A2) | `fs.read:*` answered `true`, std::fs (`crates/gd-daemon/src/hostio.rs:203-206`): **A2 disappears** |
| `project.write` | host grant | consent forwarded in `RootOpen` (`t2.rs:1272` `may_write_project`) |
| When the aspect sync (model) runs | automatically on first open (quick + full), unless A5/A6 apply (`engine.rs:412-430`) | T2 only via `sync.start`. In the plugin, all `SyncMode::Full` requests come from commands (`plugin/src/daemon/mod.rs:836-866`; no daemon-side automatic T2 found). The scope guard refuses a missing view or `//...` when the index is larger than `largeRepoTargets` (`crates/gd-daemon/src/sync/scope.rs:204-221`). T3 per-file analysis (`analysisOnOpen = ask` default) merges and rewrites model files (`t3.rs:1-9`, `:510`). **So with the daemon, `.classpath` may not exist until *Bazel: Sync Project* or an accepted "analyse" offer.** |
| BEP | whole file ≤ 16 MiB (A7) | tailed, sharded (no A7) |
| Size guards | A5, A6 | `largeRepoTargets` closure guard |
| Package parsing | `parse_package` (no comment handling, whole file) | `package_decl` (comment-aware, 200 lines; `crates/gd-daemon/src/sync/model.rs:43`). Source roots can differ |
| Write errors | logged only (B3) | logged; `ModelWritten` reported to the plugin ledger |
| Fallback | `engine = auto`: local engine after a 30 s grace if the daemon does not come up (`plugin/src/daemon/bootstrap.rs:838`) | — |

---

## 3. User-facing diagnostic checklist

Ask the user to do these in order and report what each shows.

1. **Status item `bazel`**: hover it.
   - "Bazel: synced (query only)" + "Info source: query (grant 'project.write' …)": A1.
   - "… (grant 'fs.read' for /Users/…/.cache/bazel/… …)": A2. Grant `fs.read:~/.cache/bazel`, which also covers macOS.
   - "… (setting infoSource)": A3.
   - "Info source: output base (…)": the route is fine, so go on.
   - "Large repository (10,000+ BUILD files) …": A5. Run *Bazel: Sync Project* by hand.
   - "repository too large for in-IDE mode": A6. Narrow the `.bazelproject`.
   - "Bazel: synced (partial)": look for "Build event file too large" (A7) or build errors (A8).
2. **Settings › Plugins › Bazel (gleisdreieck) › Permissions**, or *Bazel: Grant Permissions…*. These must be on:
   - `project.write`
   - `fs.read:~/.cache/bazel` (despite the "Linux" label)
   - `lsp:jdtls`
   - `process:bazel` or `process:bazelisk`

   Check that `bazel info output_base` (in a terminal, in the repo) starts with `/Users/<you>/.cache/bazel`. If not,
   no in-IDE grant can cover it; use the daemon.
3. **Run *Bazel: Regenerate Language Server Files***. The notification identifies the gate:

   | Notification | Meaning |
   |---|---|
   | "Regenerate language-server files: permission needed" | A1 |
   | "Sync the project first" | no committed full sync (A4–A8) |
   | "No language-server files to write" + "only queried targets" | A1–A3 |
   | "No language-server files to write" + "no Java, Kotlin or Python targets" | A10 |
   | "Language-server files could not be written" | B3 |
   | "Kept your own .project/.classpath (not generated by the plugin…)" | B2 |
   | "Written: …" or "The files are up to date." | the model exists |
4. ***Bazel: Show Log*** after a *Bazel: Sync Project*. Look for these `[gleisdreieck]` lines:

   | Log line | Meaning |
   |---|---|
   | `info source: output base (<path>)` vs `Info source: query (…)` | which route the sync took |
   | `sync build: N info files (Success)` | N = 0 means A7/A8 |
   | `language-server files written: .project, .classpath, .settings/org.eclipse.jdt.core.prefs` | written |
   | `language-server files left unchanged (edited outside the plugin): …` | B2 |
   | `cannot write .classpath: …` | B3 |
   | `N of M checked library jars do not exist yet …` | B1 |
5. **Files at the project root.**
   - Does `.classpath` start with `<!-- generated by gleisdreieck (Bazel sync) - do not edit -->`?
   - Count the `kind="src"` entries. Are the expected package roots there (B4, B6)?
   - Take a few `kind="lib"` paths and run `ls -l` on them (B1).
   - Does `.settings/org.eclipse.jdt.core.prefs` have `compiler.compliance` (B9)?
   - Does `.project` have the javanature?
6. **Competing build files and ignore rules.** Run:
   - `git check-ignore -v .project .classpath .settings/org.eclipse.jdt.core.prefs`: any hit means C1.
   - `ls pom.xml build.gradle* settings.gradle*` at the root: any hit means C3.
   - `git ls-files '*pom.xml' '*build.gradle*' '*settings.gradle*' | head`: any hit means C4.
7. **jdtls state.** Is jdtls installed (Settings › Language Servers)? Do Java files show red unresolved imports for
   libraries only (B1), or for everything including same-repo classes (A, B4, B6, C1, C2)? Restart the Java language
   server, or the IDE, after the first successful write (C2).
8. **Kotlin**: no setup makes Go to Definition work in `.kt` files today (D1).
9. **Daemon?** Run *Bazel: Show Daemon Status*. In daemon mode, run *Bazel: Sync Project* explicitly once (E).

**Workaround for the reporter now**:
1. Grant `project.write`, `fs.read:~/.cache/bazel` and `lsp:jdtls`.
2. Run *Bazel: Sync Project*, then *Bazel: Build and Sync Project*.
3. Make sure `.project`, `.classpath` and `.settings/` are not ignored (C1).
4. Restart the Java language server.
5. Expect Java navigation only. Kotlin sources are not navigable.

---

## 4. Product fixes, ranked by impact

1. **Output-base grant guidance (A2), small.**
   - The `choose_route` notification should name the *one* declared grant that covers the canonical
     `output_base`, e.g. "Grant `fs.read:~/.cache/bazel` (your output base is under it)". If none covers it, say so
     plainly: "your `--output_user_root` is outside the paths this plugin may read: use gleisdreieck-daemon".
   - Reword the manifest reasons (`plugin.toml:26-27`) and `docs/user-guide.md:53` to say "Bazel output directories
     (default on Linux / with `--output_user_root=~/.cache/bazel` on any OS)".
   - Fix the "Without it" column: "no libraries, no `.classpath`/`pyrightconfig.json`, so Java/Python navigation
     only within open files".
2. **Make a skipped model step loud (A1–A3, A7, A9, B2, B3).**
   - When a full sync ends without writing `.classpath` for a project with JVM targets in the query index, raise a
     **Warning** (not Info, not once-per-session-only) naming the reason. Also make the status tooltip carry a
     permanent line, e.g. "Java model: not written (query-only sync)".
   - `sync_writer` should notify on `rep.errors` like `write_model` does (`model_write.rs:308-321` vs `:562-569`).
   - Log `ProjectModel.warnings` (B6).
3. **A "Diagnose Java navigation" item in *Bazel: Status…*.** It runs §3 steps 1–6 in code and prints the report to
   the Bazel log:
   - grants;
   - `outcome` and info source;
   - file presence, marker and ownership;
   - `.gitignore` hits (readable via `read_project_file`);
   - competing build files (`find_files`);
   - a full jar-existence pass;
   - whether kotlin targets exist (with the D1 explanation).
4. **Detect ignored language-server files (C1).** Check the root `.gitignore` for patterns matching `.project`,
   `.classpath` or `.settings`. When found:
   - warn;
   - offer to append negations (`!/.project`, `!/.classpath`, `!/.settings/org.eclipse.jdt.core.prefs`) in our
     block, where the last match wins;
   - in any case, strongly suggest `lsp:jdtls`, because its nudge works without watcher events.

   Verify at runtime that the nudge alone reloads an ignored `.classpath`.
5. **Jars available by default (B1, D2).** Check *all* library jars (cheap `stat`s, sliced over ticks), not 32. Keep a
   persistent status line "N libraries not built". Offer an "always Build and Sync" choice that sets `buildOnSync`.
   With a remote cache detected (`eff.remote_download_outputs`), state that dependency jars are not downloaded
   without Build and Sync.
6. **Kotlin expectation setting (D1).**
   - Add it to the user guide's Known limitations.
   - Show a one-time notice when a `.kt` file is focused in a Bazel root: "Kotlin code navigation needs Gradle/Maven
     import in kotlin-lsp; Bazel is not supported. Java → Kotlin resolves through built jars."
   - Push upstream H1 (#8400) and a kotlin-lsp JSON-workspace request.
7. **Project root below the workspace (B4).** In `rebase_model`, turn modules whose roots fall outside the project
   into `kind="lib"` entries (class or interface jar + source jar). `JvmModel` must then carry per-module jars, a
   gd-sync change. Alternatively use `.project` `<linkedResources>` (UNVERIFIED with jdtls). Also resolve symlinks
   before `package_prefix` (B5).
8. **Competing build files (C3/C4).**
   - Warn when the root has `pom.xml`, `build.gradle*` or `settings.gradle*`.
   - For nested ones, extend `apply-ide-settings` to add their directories to `[projectStructure] excluded`, which
     feeds `java.import.exclusions` (verify-project-model §a).
   - Verify jdtls nested-import behaviour at runtime.
9. **First write while jdtls runs (C2).** Verify at runtime. If jdtls stays in invisible mode, after the *first*
   `.project` creation show a notification [Restart Java language server]. That needs a host command or `ide.commands`;
   otherwise ask the user to reload.
10. **Daemon mode auto-sync (E).** Honour `syncOnOpen` for T2 when the guard passes, so `.classpath` appears without a
    manual sync. Recommend the daemon to users whose output root is outside the declared paths.
11. **Java level (B9).** Carry the toolchain `source_version`/`target_version` in the summaries (HG `JdkResolver`
    fallback, `model.rs:709`), so the JDT prefs always have a level.
12. **BEP size (A7).** Stream the BEP in-IDE (the daemon already tails it), or at least name the cause in the status,
    because an empty model after Build and Sync looks like success with "partial".

---

## 5. Not covered by runtime verification (M3 used fixtures/ws-multilang, fresh, small, Linux-style paths)

- macOS with the output base under `~/.cache/bazel` (A2 wording issue). The grant mechanics themselves are CODE-sound.
- A repo whose `.gitignore` ignores `.project`/`.classpath` (C1). Only our own block was tested.
- jdtls started before the first `.project` (C2); root or nested Maven/Gradle files (C3/C4).
- Kotlin navigation in either direction (D1/D2). Only Kotlin gutters were tested (RUNTIME 3.6).
- Project opened below the workspace root (B4/B5); remote cache / BwoB (B1); BEP > 16 MiB (A7).
- Daemon-mode `.classpath` timing (E).
