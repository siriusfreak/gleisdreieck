#!/usr/bin/env node
// m2-sync.mjs <workspace> <home> [--skip-broken]
//
// DESIGN.md §6.6 item 3 (M2), sync part, against the REAL plugin host of the OpenIDEA nightly
// (`openidea-server --stdio`, lib/stdio-host.mjs; this script plays the desktop window "main").
// Use a fresh <home> and a fresh copy of fixtures/ws-multilang (scripts/runtime/copy-fixture.sh).
//
//  1. grants: install with the required capabilities only → onboarding notification "Bazel workspace
//     detected", "Bazel is not allowed to run" on sync, `open-permissions` opens the permission page;
//     status item `bazel` of the window (DESIGN §4.1 step 1) after a view render and an editor focus event.
//  2. grant everything (as Settings › Plugins would) → adoption starts quick + full sync (syncOnOpen=ifNeeded).
//  3. targets view: packages, expand, filter cycle, details, activate, context commands.
//  4. second, non-Bazel project in window "second": opened while a sync-build runs in "main", closed
//     before it ends → the sync finishes; no `bazel` status item in "second".
//  5. build of the broken manual targets → diagnostics on the sources (problems in the editor).
//  6. partial sync (`sync-path`), BUILD-file change with autoSync=notify → "out of date".
//  7. plugin MCP tools; build_line of the index before and after a partial sync.
// Window requests (`windowRequest`, e.g. upsertRunConfiguration) are answered at once like a window would.
// Prints a JSON report; exit 1 when a check failed. Server log: <home>/server.log.
import { realpathSync, readFileSync, mkdirSync, writeFileSync, appendFileSync } from "node:fs";
import { join } from "node:path";
import { execFileSync } from "node:child_process";
import { StdioHost } from "../../lib/stdio-host.mjs";
import { readManifest } from "../../lib/package.mjs";
import { McpClient } from "../../lib/mcp.mjs";

const argv = process.argv.slice(2);
const [wsArg, home] = argv.filter((a) => !a.startsWith("--"));
if (!wsArg || !home) {
  console.error("usage: m2-sync.mjs <workspace> <home> [--skip-broken]");
  process.exit(2);
}
const ROOT = new URL("../../../../", import.meta.url).pathname;
const ws = realpathSync(wsArg);
const pluginDir = join(ROOT, "plugin");
const server = process.env.OPENIDEA_SERVER ?? `${process.env.HOME}/Downloads/openidea-nightly-20261205/openidea-server`;
const manifest = readManifest(pluginDir);
const PLUGIN = manifest.id;
const caps = manifest.capabilities ?? {};
const evidenceDir = join(ROOT, "target", "runtime-shots", "m2-sync");
mkdirSync(evidenceDir, { recursive: true });
execFileSync("bash", ["-c", `source "${ROOT}scripts/runtime/common.sh"; gd_write_settings "$1"`, "_", home]);

const report = { workspace: ws, home, checks: {} };
const check = (name, ok, detail) => {
  report.checks[name] = { ok: !!ok, ...(detail === undefined ? {} : { detail }) };
  console.error(`${ok ? "PASS" : "FAIL"} ${name}`);
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const other = join(ws, "..", "other-nonbazel");

const h = new StdioHost({ server, home, logFile: join(home, "server.log"), trustedRoot: ws }).start();
const pev = (e) => (e.method === "plugin" ? e.params?.event : null);
const since = (mark) => h.events.slice(mark);
const statusItems = (mark, window) =>
  since(mark).filter((e) => pev(e)?.type === "windowStatusItemChanged" && (window === undefined || e.params.window === window));
const notifications = (mark) => since(mark).filter((e) => pev(e)?.type === "notification").map((e) => pev(e));
const waitStatus = (mark, re, ms = 600_000) =>
  h.waitEvent((e) => h.events.indexOf(e) >= mark && pev(e)?.type === "windowStatusItemChanged" && re.test(pev(e).item?.text ?? ""), ms);
const run = (commandId, arg = null, window = "main") =>
  h.invoke("plugin_run_command", { pluginId: PLUGIN, commandId, arg, editor: null, paths: null, settingsScope: null, commandChain: null, request: null }, window);
const render = (window = "main") => h.invoke("plugin_view_render", { pluginId: PLUGIN, view: "targets", viewport: null, doc: null, editor: null }, window);
const viewEvent = (event) => h.invoke("plugin_view_event", { pluginId: PLUGIN, view: "targets", event, doc: null, editor: null });
const bazelLog = () => h.outputChannel("Bazel");
const evidence = (name, data) => writeFileSync(join(evidenceDir, name), typeof data === "string" ? data : JSON.stringify(data, null, 2));

// The window's part for plugin window requests.
h.listeners.add((e) => {
  const ev = pev(e);
  if (ev?.type !== "windowRequest") return;
  const value = ev.request?.kind === "upsertRunConfiguration" ? `bz-${String(ev.request.draft?.name).replace(/[^a-z0-9]+/gi, "-")}` : null;
  h.invoke("plugin_answer_command", { requestId: ev.requestId, answer: { kind: "value", value } }, e.params.window ?? "main").catch(() => {});
});

try {
  await h.initialize();
  await h.openProject(ws);
  await h.syncLanguages(pluginDir);

  // 1. required grants only
  let mark = h.events.length;
  const inst = await h.syncPackage(pluginDir, { granted: caps.required ?? [] });
  check("install-required-only", inst.report.installed.includes(PLUGIN) && !inst.report.failed.length, inst.report);
  await sleep(2000);
  const v0 = await render();
  await h.invoke("plugin_post_events", { events: [{ kind: "editorFocused", value: join(ws, "java/BUILD") }], editor: { path: join(ws, "java/BUILD"), language: "starlark", selections: [], visibleLines: [0, 30] } });
  await sleep(1000);
  const detected = notifications(mark).find((n) => n.title === "Bazel workspace detected");
  check("onboarding-detected-notification", detected && detected.actions.some((a) => a.command === "open-permissions"), detected);
  check("first-open-status-item-shown", statusItems(mark, "main").some((e) => pev(e).id === "bazel" && pev(e).item), {
    statusItems: statusItems(mark).map((e) => pev(e)),
    log: h.pluginLog(PLUGIN).filter((l) => l.includes("status item")),
    view: v0.status,
  });
  mark = h.events.length;
  await run("sync");
  await sleep(500);
  const refused = notifications(mark).find((n) => n.title === "Bazel is not allowed to run");
  check("sync-without-grant-refused", !!refused && !bazelLog().includes("$ bazel"), refused);
  await run("open-permissions");
  await sleep(300);
  check("open-permissions", since(mark).some((e) => pev(e)?.type === "openSettings" && pev(e).permissions), null);

  // 2. grant all → quick + full sync on adoption
  mark = h.events.length;
  const inst2 = await h.syncPackage(pluginDir, { granted: [...(caps.required ?? []), ...(caps.optional ?? [])] });
  check("grant-all", !inst2.report.failed.length, inst2.report);
  await sleep(2000);
  await render();
  await waitStatus(mark, /^Bazel: synced/);
  const log1 = bazelLog();
  evidence("sync-first-open.log", log1);
  check("quick-sync", /quick sync: 25 targets/.test(log1), log1.match(/quick sync: .*/)?.[0]);
  check("full-sync-aspect", /sync build: \d+ info files \(Success\)/.test(log1) && /target graph: 58 targets, 45 imported/.test(log1), log1.match(/target graph: .*/)?.[0]);
  const fin = notifications(mark).find((n) => /^Bazel sync finished/.test(n.title));
  check("sync-finished-notification", !!fin, fin?.title);
  check("status-item-synced", statusItems(mark, "main").some((e) => /Bazel: synced/.test(pev(e).item?.text ?? "")), null);

  // 3. targets view
  const v1 = await render();
  const pkgs = v1.body.value.map((i) => i.key);
  check("view-packages", JSON.stringify(pkgs) === JSON.stringify(["p:cpp", "p:go", "p:java", "p:kotlin", "p:python"]), { status: v1.status, pkgs });
  await viewEvent({ kind: "expand", key: "p:java" });
  const v2 = await render();
  const javaKids = v2.body.value.filter((i) => i.parent === "p:java").map((i) => i.key);
  check("view-expand", javaKids.includes("tt://java:test") && javaKids.includes("tb://java:binary") && javaKids.includes("tl://java:library"), javaKids);
  const filters = [];
  for (let i = 0; i < 3; i++) {
    await viewEvent({ kind: "button", id: "filter" });
    filters.push((await render()).status);
  }
  check("view-filter-cycle", /runnable/.test(filters[0]) && /testable/.test(filters[1]) && /filter: all/.test(filters[2]), filters);
  const det = await h.invoke("plugin_service_detail", { pluginId: PLUGIN, view: "targets", key: "tt://java:test" });
  check("view-detail-tabs", det.map((t) => t.id).join(",") === "info,build,query,deps", det[0]?.body?.value);
  check("view-detail-build-line", /BUILD file: java\/BUILD:20/.test(det[0]?.body?.value ?? ""), det[0]?.body?.value);
  mark = h.events.length;
  await viewEvent({ kind: "activate", key: "tl://java:library" });
  const copied = await run("copy-label", "tt://java:test");
  await sleep(300);
  check("view-activate-jump", since(mark).some((e) => pev(e)?.type === "openLocation" && pev(e).path.endsWith("java/BUILD") && pev(e).line === 12), null);
  check("view-copy-label", copied === "//java:test" && since(mark).some((e) => pev(e)?.type === "copyToClipboard"), copied);
  const saved = await run("save-run-config", "tt://java:test").catch((e) => ({ error: e.message }));
  check("view-save-run-config", typeof saved === "string", saved);

  // 4. second (non-Bazel) project opened and closed while a sync runs
  mkdirSync(other, { recursive: true });
  writeFileSync(join(other, "main.py"), 'print("x")\n');
  mark = h.events.length;
  await run("sync-build");
  await waitStatus(mark, /^Bazel: syncing/, 300_000);
  await h.invoke("project_trust_set", { path: other, trusted: true, folder: true });
  await h.invoke("open_project", { path: other }, "second");
  const d2 = await h.invoke("doc_open", { path: join(other, "main.py") }, "second");
  await h.invoke("plugin_language_visuals", { doc: d2.id }, "second");
  const syncOther = await run("sync", null, "second").then(() => "ok", (e) => e.message);
  await h.invoke("close_project", {}, "second");
  const closedAt = Date.now();
  await waitStatus(mark, /^Bazel: (synced|sync failed|cancelled)/, 600_000);
  const endText = statusItems(mark, "main").map((e) => pev(e).item?.text).filter(Boolean).at(-1);
  check("sync-survives-second-project", endText === "Bazel: synced" && /sync build: \d+ info files \(Success\)/.test(bazelLog().split("intellij-info,intellij-build").at(-1) ?? ""), { endText, closedAt });
  check("second-window-sync-refused", /not a Bazel workspace/.test(syncOther), syncOther);
  const secondBazel = statusItems(mark, "second").filter((e) => pev(e).id === "bazel");
  check("status-item-only-in-bazel-window", secondBazel.length === 0, statusItems(mark, "second").map((e) => pev(e)));

  // 5. build with errors → problems in the editor
  if (!argv.includes("--skip-broken")) {
    await h.invoke("doc_open", { path: join(ws, "broken/java/Broken.java") });
    mark = h.events.length;
    await run("build-target", "//broken:java");
    await waitStatus(mark, /^Bazel: build (failed|OK)/, 300_000);
    const diags = since(mark).filter((e) => e.method === "event" && e.params?.event?.type === "diagnostics" && e.params.event.path?.endsWith("broken/java/Broken.java")).map((e) => e.params.event.items);
    const last = diags.at(-1) ?? [];
    check("build-errors-in-editor", last.length === 2 && last.every((d) => d.severity === "error") && last[0].range.start.line === 4, last.map((d) => `${d.range.start.line + 1}: ${d.message.split("\n")[0]}`));
  }

  // 6. partial sync and BUILD change
  mark = h.events.length;
  await run("sync-quick");
  await waitStatus(mark, /^Bazel: synced/, 300_000);
  const mcp = new McpClient({ home, project: ws });
  await mcp.initialize();
  const lineBefore = JSON.parse((await mcp.call("gleisdreieck_bazel__bazel_target_info", { label: "//java:test" })).text).build_line;
  mark = h.events.length;
  await run("sync-path", "p:go");
  await waitStatus(mark, /^Bazel: synced/, 300_000);
  const targetsFile = execFileSync("bash", ["-c", `cat "${home}"/data/remote-plugins/.data/${PLUGIN}/files/targets-*.txt`]).toString().trim();
  check("partial-sync", targetsFile === "//go/..." && /sync build: \d+ info files/.test(bazelLog()), targetsFile);
  const lineAfter = JSON.parse((await mcp.call("gleisdreieck_bazel__bazel_target_info", { label: "//java:test" })).text).build_line;
  check("index-build-line-kept-after-partial-sync", lineBefore === 20 && lineAfter === 20, { lineBefore, lineAfter });
  mark = h.events.length;
  appendFileSync(join(ws, "python/BUILD"), "\n# touched by m2-sync.mjs\n");
  await waitStatus(mark, /out of date/, 30_000).catch(() => null);
  check("build-change-out-of-date", statusItems(mark, "main").some((e) => /out of date/.test(pev(e).item?.text ?? "")), null);

  // 7. plugin MCP tools
  const tools = (await mcp.tools()).map((t) => t.name).filter((n) => n.startsWith("gleisdreieck_bazel__"));
  check("mcp-tools-listed", tools.length === 4, tools);
  const tests = JSON.parse((await mcp.call("gleisdreieck_bazel__bazel_targets", { kind: "test" })).text);
  check("mcp-bazel_targets", tests.length === 10 && tests.every((t) => /_test$/.test(t.kind)), tests.map((t) => t.label));
  const owners = JSON.parse((await mcp.call("gleisdreieck_bazel__bazel_owners", { path: "java/com/example/multilang/Lib.java" })).text);
  check("mcp-bazel_owners", owners.direct?.[0]?.label === "//java:library" && owners.executables?.length === 3, owners);
  const q = await mcp.call("gleisdreieck_bazel__bazel_query", { expression: "rdeps(//..., //java:library)" });
  check("mcp-bazel_query", !q.isError && /java_test rule \/\/java:test/.test(q.text), q.text);

  report.pluginWarnings = h.pluginLog(PLUGIN).filter((l) => /WARN|ERROR/.test(l));
} catch (e) {
  report.error = String(e?.stack ?? e);
} finally {
  evidence("m2-sync-events.json", h.events.map((e, i) => ({ i, ...e })));
  await h.stop();
}
const failed = Object.entries(report.checks).filter(([, c]) => !c.ok).map(([n]) => n);
report.failed = failed;
evidence("m2-sync-report.json", report);
console.log(JSON.stringify(report, null, 2));
process.exit(failed.length || report.error ? 1 : 0);
