# Upstream requests (OpenIDEA host changes)

Host changes from DESIGN.md §1.4, filed on 2026-12-06 as feature requests on
[l0ng-ai/openidea](https://github.com/l0ng-ai/openidea) (one request per issue, per upstream CONTRIBUTING).
Implementation PRs follow once maintainers label an issue `planned`.

| Id | Issue | Title |
|---|---|---|
| H1 | [#8400](https://github.com/l0ng-ai/openidea/issues/8400) | Plugin API: let a plugin supply the project's Project Structure (roots, excluded folders, libraries, module JDK) and apply it without a reopen |
| H2 | [#8401](https://github.com/l0ng-ai/openidea/issues/8401) | Plugin API: let [[contributes.documentIndexers]] match files by name (BUILD, Dockerfile, .bazelrc), not only by extension |
| H3 | [#8402](https://github.com/l0ng-ai/openidea/issues/8402) | Plugin API: indentation and quote-pairing rules for plugin languages in languages/<id>.toml |
| H4 | [#8403](https://github.com/l0ng-ai/openidea/issues/8403) | Plugin API: run.start with debug = true should prepare and attach like the Debug button |
| H5 | [#8404](https://github.com/l0ng-ai/openidea/issues/8404) | Plugin API: let a plugin ask the IDE to re-list its dynamic run configurations |
| H6 | [#8405](https://github.com/l0ng-ai/openidea/issues/8405) | Plugin API: a progress task that outlives the call that began it |
| H7 | [#8406](https://github.com/l0ng-ai/openidea/issues/8406) | Plugin API: let the user approve an fs.read grant for a path the plugin finds at runtime (fs.read:ask) |
| H8 | [#8407](https://github.com/l0ng-ai/openidea/issues/8407) | Plugin API: hash-pinned downloads for programs a plugin runs (`process:<program>`) |
| H9 | [#8408](https://github.com/l0ng-ai/openidea/issues/8408) | Plugin API: references-provider for Find Usages on names a plugin can't index ahead of time |
| H10 | [#8409](https://github.com/l0ng-ai/openidea/issues/8409) | Plugin API: notices with command actions above a file's text editor (editor banners) |
| H11 | [#8410](https://github.com/l0ng-ai/openidea/issues/8410) | Plugin API: read a byte range of a file (fs.read-range) to follow files over 16 MiB |
| H12 | [#8411](https://github.com/l0ng-ai/openidea/issues/8411) | Plugin API: let a plugin answer the built-in run gutter and Run Context for source files |
| H13 | [#8412](https://github.com/l0ng-ai/openidea/issues/8412) | Plugin API: show a plugin-produced coverage report in the Coverage tool window |
| H14 | [#8413](https://github.com/l0ng-ai/openidea/issues/8413) | Plugin API: debug adapters implemented inside the plugin for plugin languages |
| H15 | [#8414](https://github.com/l0ng-ai/openidea/issues/8414) | Plugin API: `hidden = true` for `[[contributes.commands]]` (runnable, but not listed in Search Everywhere or Keymap) |
| H16 | [#8415](https://github.com/l0ng-ai/openidea/issues/8415) | Plugin API: test tree and Rerun Failed for saved configurations of a plugin's runConfigTypes |
| H17 | [#8416](https://github.com/l0ng-ai/openidea/issues/8416) | Plugin API: timers and child processes owned by a project, not by the calling window |

## v3 daemon (filed 2026-12-07, from DESIGN-v3-daemon.md §14)

| Id | Issue | Title |
|---|---|---|
| H18 | [#8438](https://github.com/l0ng-ai/openidea/issues/8438) | Plugin API: wake the plugin when an IPC connection has data to read (ipc-readable) |
| H19 | [#8439](https://github.com/l0ng-ai/openidea/issues/8439) | Plugin API: IPC connect/read/write should return a timeout to the plugin instead of trapping it, and write should take a timeout |
| H20 | [#8440](https://github.com/l0ng-ai/openidea/issues/8440) | Plugins: re-approve a changed `process:` program in place instead of refusing it until the grant is reset |
| H21 | [#8441](https://github.com/l0ng-ai/openidea/issues/8441) | Plugin API: helper processes that the host starts, keeps running and restarts for a plugin ([[contributes.helpers]]) |
| H22 | [#8442](https://github.com/l0ng-ai/openidea/issues/8442) | SDK: scriptable IPC peers and host-equivalent `ipc:` grant matching in MockHost |
| H23 | [#8443](https://github.com/l0ng-ai/openidea/issues/8443) | Plugin API: connection.peer() to tell which OS user serves an ipc: socket or named pipe |
| H24 | [#8444](https://github.com/l0ng-ai/openidea/issues/8444) | Plugin API: let a plugin read how much time its current call has left (answer deadline and interrupt deadline) |
| H25 | [#8445](https://github.com/l0ng-ai/openidea/issues/8445) | Plugin API: recover a `process:` grant that was allowed before its program was installed (report the state, approve in one step) |
| H26 | [#8446](https://github.com/l0ng-ai/openidea/issues/8446) | Plugin API: let a plugin ask open editors for its line markers again (editor.refresh-line-markers) |

Runtime evidence for these requests (WP19 day-1 spike on the v0.1.58 nightly, 2026-12-07; [`docs/reports/v3-spike.md`](reports/v3-spike.md)):
H19 — an IPC `write` to a peer that stops reading blocks after ≈ 7–8 KiB and runs to the call deadline, and a `read`
whose timeout exceeds the budget is clamped to it; both end in "timed out after 5s" → "crashed (1), restarting in 1s"
(instance dropped), while a `write` after the peer closed returns `Broken pipe` at once. H18/H24 — `read` returns an
empty vector both after the timeout (20 ms → 21–22 ms) and, immediately (1–6 µs), after the peer closed. H21 — a
`setsid` child of a launcher started with `process.start` from a timer survives the host's group kill on leader exit,
`close_project`, idle reclaim and the server's exit.

## Draft pull requests (opened 2026-12-13)

Host changes we implemented ourselves after the maintainers accepted the issues (`planned`). Plugin API ones open API 1.24
(1.23 shipped with OpenIDEA 0.1.60); #9995 and #9998 share the version-bump commit.

| Issue | Pull request | Change |
|---|---|---|
| N7 [#9954](https://github.com/l0ng-ai/openidea/issues/9954) | [#9991](https://github.com/l0ng-ai/openidea/pull/9991) | The project watcher reloads `.openidea/settings.toml` and applies changed keys as Settings does (no WIT change) |
| H1 [#8400](https://github.com/l0ng-ai/openidea/issues/8400) | [#9995](https://github.com/l0ng-ai/openidea/pull/9995) | `project-structure.set` under `project.structure` (API 1.24): in-memory roots, excludes, libraries, module JDKs, module `dependencies` (added by the maintainers). **Merged; in OpenIDEA 0.1.61; used by gleisdreieck 0.2.0** |
| H2 [#8401](https://github.com/l0ng-ai/openidea/issues/8401) | [#9998](https://github.com/l0ng-ai/openidea/pull/9998) | `filenames` in `[[contributes.documentIndexers]]` (API 1.24): `BUILD`, `WORKSPACE`, `.bazelrc`, globs. **Merged; in OpenIDEA 0.1.61; used by gleisdreieck 0.2.0** |
| N8 [#9997](https://github.com/l0ng-ai/openidea/issues/9997) | [#9999](https://github.com/l0ng-ai/openidea/pull/9999) (closed; fixed by the maintainers' [#10052](https://github.com/l0ng-ai/openidea/pull/10052)) | `workspace.json` as a kotlin-lsp root marker (`languages/kotlin.toml`). **In OpenIDEA 0.1.61** |

Follow-ups seen while adopting them (not filed yet): java-analyzer receives Project Structure libraries as one flat
list attached to the module at the project root (`java-analyzer/replaceLibraries`), not per module from module
`dependencies` (gleisdreieck works around it with an empty sink module in `java-analyzer.toml`); External Libraries
lists the `.classpath` group next to the contributed libraries; the document-index graph holds at most 20 000 files
per plugin and project.

## v4 LSP (filed 2026-12-13, from DESIGN-v4-lsp.md)

| Id | Issue | Title |
|---|---|---|
| N7 | [#9954](https://github.com/l0ng-ai/openidea/issues/9954) | Settings: apply external changes to .openidea/settings.toml without a reopen |
| N8 | [#9997](https://github.com/l0ng-ai/openidea/issues/9997) | Kotlin: add workspace.json to kotlin-lsp's root markers |

### Drafted, not filed yet (from the 0.1.4 zero-touch work)

| Id | Title | Why |
|---|---|---|
| N9 | Settings: let `[languageServers.<built-in>] rootMarkers` override the definition's markers | Today `rootMarkers` is read only for custom servers (`ide-sdk/src/apply.rs` `custom_server`), so a user cannot fix N8 (#9997) themselves. |
| N4 | (drafted in DESIGN-v4-lsp.md §3.2) restart a running built-in server | gopls looks up its packages driver once per folder; a gopls started before the first sync keeps `go list` until restarted. |

## 0.1.6 (drafted 2026-12-18, not filed)

| Id | Title | Why |
|---|---|---|
| R1 | Editor: plugin `syntax-provider` highlights are never re-requested once a call came back empty (remote windows: a file opened before the server has the plugin stays uncoloured) | gleisdreieck#2. Worked around in 0.1.6 with `ui-mode = "Python"` for Starlark. Draft below. |
| R2 | (fixed upstream in 0.1.61: `is_absolute_on_any_platform`) a manifest with an absolute POSIX `fs.read:`/`process:` path is invalid on Windows | gleisdreieck#4; 0.1.58–0.1.60 desktops on Windows reject the package, also for WSL/SSH projects. Nothing to file; the plugin declares no absolute paths since 0.1.6. |

### R1 draft

**Title:** Editor: plugin syntax-provider highlights are never re-requested after an empty answer (remote windows stay uncoloured)

**What happens.** A plugin language without `ui-mode` is coloured only by the plugin's `syntax-provider`
(`src/editor/core/model/document.ts` `refresh()`: `!this.desc || … ? backend.highlights(this.doc) : null`). The
editor asks `doc_highlights` only on open, on an edit, on a language change and on `resume`
(`document.ts` `remember`, `setLanguage`, edit paths, `resume`). On the host, `PluginHost::syntax_call`
(`crates/ide-host/src/plugins/mod.rs`) answers `None` when the owner plugin is not installed/usable yet, or when the
call misses `Limits::edit_soft` (50 ms, `crates/ide-plugin/src/types.rs`), e.g. behind a cold start after the
300 s idle reclaim; `SyntaxCache::highlights` then returns an empty `SyntaxHighlights` (`None` is not memoised). The
editor keeps that empty answer until the next edit: nothing re-asks when the plugin becomes available.

In a remote window this is the normal order: `remote_dev.rs` connects, the window restores its tabs and asks
`doc_highlights`, then `sync_plugin_languages` and `sync_plugin_packages` upload and install the plugin on the
server. Every restored tab stays plain text. Choosing the same language again in *Override File Type* does not help
(`setLanguage` returns early when the language is unchanged).

**Reproduce (headless, `openidea-server --stdio`, 0.1.60 and 0.1.61, macOS and Linux/Debian 12):** `initialize`,
`open_project`, `plugin_sync_languages` (a plugin language without `ui-mode`), `doc_open BUILD.bazel` →
`doc_highlights` = `{"data":[]}`; `plugin_sync_packages` → the same `doc_highlights` (same version) = 1224 tokens.
A window that asked before the install never asks again. Reported by a user on Windows 11 + WSL2 (0.1.60), whose
Starlark files (detected, plugin icon, plugin running: it wrote its sync files) showed no colours at all.

**Expected.** Re-run `refresh()` for open documents of a language when its syntax provider becomes available
(plugin installed/activated on the project host, e.g. on the `plugins changed` event), and/or when a
`doc_highlights` answer was empty because the provider did not answer (a flag in `SyntaxHighlights`, or retry once
after the soft deadline).
