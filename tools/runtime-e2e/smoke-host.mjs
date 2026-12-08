#!/usr/bin/env node
// smoke-host.mjs <workspace> <home> [--sync] [--plugin <dir>] [--grants all|required|none|a,b]
//
// Runs the REAL plugin host of the OpenIDEA nightly (`openidea-server --stdio`) with our plugin and
// checks: package installed without errors, languages registered, BUILD.bazel → starlark, plugin
// activation without WARN/ERROR in its log, completion, semantic tokens, diagnostics (published by
// `plugin-provider:gleisdreieck.bazel`), the Bazel targets view, the plugin's MCP tools.
// --sync additionally runs "Bazel: Sync Project" (real bazel; ~30 s warm) and checks the targets view.
// Prints a JSON report; exit 1 when a check failed. Use a fresh <home> and a copy of a fixture
// (scripts/runtime/copy-fixture.sh). Server log: <home>/server.log.
import { realpathSync } from "node:fs";
import { join } from "node:path";
import { StdioHost } from "./lib/stdio-host.mjs";
import { readManifest } from "./lib/package.mjs";
import { McpClient } from "./lib/mcp.mjs";
import { execFileSync } from "node:child_process";

const argv = process.argv.slice(2);
const flag = (n) => argv.includes(`--${n}`);
const opt = (n, d) => (argv.indexOf(`--${n}`) >= 0 ? argv[argv.indexOf(`--${n}`) + 1] : d);
const [wsArg, home] = argv.filter((a, i) => !a.startsWith("--") && !argv[i - 1]?.match(/^--(plugin|grants|server)$/));
if (!wsArg || !home) {
  console.error("usage: smoke-host.mjs <workspace> <home> [--sync] [--plugin <dir>] [--grants …]");
  process.exit(2);
}
const ROOT = new URL("../../", import.meta.url).pathname;
const ws = realpathSync(wsArg);
const pluginDir = opt("plugin", join(ROOT, "plugin"));
const server = opt("server", process.env.OPENIDEA_SERVER ?? `${process.env.HOME}/Downloads/openidea-nightly-20261205/openidea-server`);
const manifest = readManifest(pluginDir);
const PLUGIN = manifest.id;
const grantsSpec = opt("grants", "all");
const caps = manifest.capabilities ?? {};
const granted =
  grantsSpec === "all" ? [...(caps.required ?? []), ...(caps.optional ?? [])] : grantsSpec === "required" ? caps.required ?? [] : grantsSpec === "none" ? [] : [...(caps.required ?? []), ...grantsSpec.split(",")];

// Settings: MCP on a free port (same as scripts/runtime/common.sh).
execFileSync("bash", ["-c", `source "${ROOT}scripts/runtime/common.sh"; gd_write_settings "$1"`, "_", home]);

const report = { workspace: ws, home, plugin: PLUGIN, granted, checks: {} };
const check = (name, ok, detail) => (report.checks[name] = { ok: !!ok, ...(detail === undefined ? {} : { detail }) });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const h = new StdioHost({ server, home, logFile: join(home, "server.log"), trustedRoot: ws }).start();
try {
  report.server = await h.initialize();
  await h.openProject(ws);
  const languages = await h.syncLanguages(pluginDir);
  check("languages-registered", languages.languages === (manifest.contributes?.languages ?? []).length && !languages.rejected.length, languages);
  const sync = await h.syncPackage(pluginDir, { granted });
  check("package-installed", sync.report.installed.includes(PLUGIN) && !sync.report.failed.length, sync.report);
  await sleep(2500); // activation: subscriptions, console links, warm-up timer

  const langs = {};
  for (const f of ["BUILD.bazel", "defs.bzl", "MODULE.bazel", ".bazelrc", ".bazelversion"]) {
    langs[f] = (await h.invoke("doc_language", { path: join(ws, f), firstLine: null })).language;
  }
  check("language-ids", langs["BUILD.bazel"] === "starlark" && langs["defs.bzl"] === "starlark" && langs[".bazelrc"] === "bazelrc", langs);

  const doc = await h.invoke("doc_open", { path: join(ws, "BUILD.bazel") });
  check("doc_open BUILD.bazel", doc.language === "starlark", doc.language);
  const completion = await h.invoke("lsp_completion", { request: 9001, doc: doc.id, pos: { line: 0, col: 0 }, trigger: null });
  check("completion", completion.items?.length > 0, `${completion.items?.length} items, first: ${completion.items?.[0]?.label}`);
  const tokens = await h.invoke("lsp_semantic_tokens", { doc: doc.id });
  check("semantic-tokens", tokens?.data?.length > 0, { count: (tokens?.data?.length ?? 0) / 5, types: tokens?.tokenTypes });
  const diag = await h
    .waitEvent((e) => e.params?.event?.type === "diagnostics" && e.params.event.source === `plugin-provider:${PLUGIN}`, 15_000)
    .catch(() => null);
  check("diagnostics-published", !!diag, diag?.params?.event?.items?.length);
  // An unsaved edit with problems (the file on disk stays as it is): the plugin re-publishes.
  const bad = '\nload("//:no_such_file.bzl", "nothing")\nundefined_symbol_xyz(name = "x")\n';
  const mark = h.events.length;
  await h.invoke("doc_edit", { doc: doc.id, baseVersion: doc.version, changes: { changes: [{ from: doc.text.length, to: doc.text.length, insert: bad }] } });
  const diag2 = await h
    .waitEvent((e) => h.events.indexOf(e) >= mark && e.params?.event?.type === "diagnostics" && e.params.event.source === `plugin-provider:${PLUGIN}` && e.params.event.items?.length > 0, 15_000)
    .catch(() => null);
  check("diagnostics-on-edit", !!diag2, diag2?.params?.event?.items?.map((d) => `${d.severity ?? ""} L${(d.range?.start?.line ?? -1) + 1}: ${d.message}`).slice(0, 6));
  const snap = await h.invoke("doc_snapshot", { doc: doc.id });
  await h.invoke("doc_edit", { doc: doc.id, baseVersion: snap.version, changes: { changes: [{ from: doc.text.length, to: doc.text.length + bad.length, insert: "" }] } });

  const view = await h.invoke("plugin_view_render", { pluginId: PLUGIN, view: "targets", viewport: null, doc: null, editor: null });
  check("targets-view-renders", !!view?.body, view?.status ?? view?.body?.kind);

  if (flag("sync")) {
    await h.invoke("plugin_run_command", {
      pluginId: PLUGIN, commandId: "sync", arg: null, editor: null, paths: null, settingsScope: null, commandChain: null, request: null,
    });
    const done = await h
      .waitEvent((e) => e.params?.event?.type === "outputChanged" && /target graph: \d+ targets|sync failed|sync aborted/.test(e.params.event.text ?? ""), 300_000)
      .catch(() => null);
    const text = done?.params?.event?.text ?? "";
    report.syncOutput = text.split("\n").filter((l) => l.startsWith("[gleisdreieck]")).slice(-12);
    const after = await h.invoke("plugin_view_render", { pluginId: PLUGIN, view: "targets", viewport: null, doc: null, editor: null });
    check("bazel-sync", /target graph: \d+ targets/.test(text), after?.status);
    check("targets-view-after-sync", (after?.body?.value?.length ?? 0) > 0, after?.body?.value?.map((n) => n.detail ?? n.label));
  }

  // MCP: the server's built-in tools plus the plugin's.
  try {
    const mcp = new McpClient({ home, project: ws });
    await mcp.initialize();
    const names = (await mcp.tools()).map((t) => t.name);
    const mine = names.filter((n) => n.startsWith(PLUGIN.replace(/\./g, "_") + "__"));
    check("mcp-plugin-tools", mine.length > 0, mine);
  } catch (e) {
    check("mcp-plugin-tools", false, e.message);
  }

  await sleep(500);
  const log = h.pluginLog(PLUGIN);
  report.pluginLog = log;
  const warnings = log.filter((l) => /\b(WARN|ERROR)\b/.test(l));
  check("plugin-log-clean", warnings.length === 0, warnings);
  report.notifications = h.events.filter((e) => e.method === "plugin" && /notif/i.test(e.params?.event?.type ?? "")).map((e) => e.params.event);
} catch (e) {
  report.error = String(e?.stack ?? e);
  report.stderrTail = h.stderr.slice(-30);
} finally {
  await h.stop();
}
report.ok = !report.error && Object.values(report.checks).every((c) => c.ok);
console.log(JSON.stringify(report, null, 2));
process.exit(report.ok ? 0 : 1);
