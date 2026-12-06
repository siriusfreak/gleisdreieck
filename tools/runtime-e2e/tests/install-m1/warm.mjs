#!/usr/bin/env node
// warm.mjs <port> <workspace> <tag>: warm-up and adoption (DESIGN §3.6) on a freshly started host.
// 1. before any window-bound plugin call: providers (builtins hover, label completion) — answered from the client-less
//    `gd.warm` warm-up — and no Bazel output yet (U-14: no process before adoption);
// 2. adoption through an `editor-focused` event (plugin_set_active_file), the way a window adopts;
// 3. status item / notifications / plugin WARNs after adoption. Evidence → target/runtime-shots/install-m1/warm-<tag>.json
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { Daemon, find, sleep } from "./client.mjs";
const [port, WS, tag = "run"] = process.argv.slice(2);
const OUT = new URL(`../../../../target/runtime-shots/install-m1/warm-${tag}.json`, import.meta.url).pathname;
const d = new Daemon(port);
const R = {};
const pevents = async (since) => (await d.events(since)).events.filter((e) => e.method === "plugin").map((e) => e.params.event);
await sleep(3000);
const main = await d.call("doc_open", { path: join(WS, "python/main/BUILD") });
const c = await d.call("lsp_completion", { request: 1, doc: main.id, pos: find(main.text, '"//python/libs/my_lib2"', 15), trigger: null });
R.preAdoption_crossPackageCompletion = c.items.map((i) => i.label);
const sig = await d.tryCall("lsp_hover", { request: 2, doc: main.id, pos: find(main.text, "py_binary(", 2) });
R.preAdoption_hoverLoadedRule = sig.ok ? sig.data?.contents?.value?.slice(0, 200) : sig.error;
const gen = await d.call("doc_open", { path: join(WS, "python/generated/BUILD") });
const h = await d.tryCall("lsp_hover", { request: 3, doc: gen.id, pos: find(gen.text, "select(", 2) });
R.preAdoption_hoverBuiltinSelect = h.ok ? h.data?.contents?.value?.slice(0, 200) : h.error;
const pv = await d.call("doc_open", { path: join(WS, ".bazelproject") });
const s = await d.call("doc_snapshot", { doc: pv.id });
await d.call("doc_edit", { doc: pv.id, baseVersion: s.version, changes: { changes: [{ from: s.text.length, to: s.text.length, insert: "\ntargets:\n  //py\n" }] } });
const s2 = await d.call("doc_snapshot", { doc: pv.id });
const pc = await d.call("lsp_completion", { request: 4, doc: pv.id, pos: find(s2.text, "  //py\n", 6), trigger: null });
R.preAdoption_projectViewTargets = pc.items.map((i) => i.label);
await d.call("doc_edit", { doc: pv.id, baseVersion: s2.version, changes: { changes: [{ from: 0, to: s2.text.length, insert: s.text }] } });
const before = await pevents(0);
R.preAdoption_pluginEvents = before.map((e) => e.type);
R.preAdoption_bazelOutput = before.filter((e) => e.type === "outputChanged").length;
R.preAdoption_log = (await d.log("gleisdreieck")).lines;
const mark = (await d.events(1e9)).next;
const path = join(WS, "python/BUILD");
await d.call("plugin_set_active_file", { path, editor: { path, language: "starlark", selections: [{ start: { line: 0, col: 0 }, end: { line: 0, col: 0 } }], visibleLines: [0, 40] } });
await sleep(6000);
const after = await pevents(mark);
R.adoption_statusItems = after.filter((e) => e.type === "windowStatusItemChanged").map((e) => `${e.id}: ${e.item?.text ?? null}`);
R.adoption_context = after.filter((e) => e.type === "contextChanged").map((e) => `${e.key}=${e.value}`);
R.adoption_notifications = after.filter((e) => e.type === "notification").map((e) => `${e.level}: ${e.title} — ${e.body}`);
R.adoption_bazelOutputHead = (after.filter((e) => e.type === "outputChanged").pop()?.text ?? "").split("\n").filter((l) => l.startsWith("[gleisdreieck]")).slice(0, 8);
R.adoption_log = (await d.log("gleisdreieck")).lines;
const v = await d.tryCall("plugin_view_render", { pluginId: "gleisdreieck.bazel", view: "targets", viewport: null, doc: null, editor: null });
R.adoption_viewStatus = v.ok ? v.data.status : v.error;
writeFileSync(OUT, JSON.stringify(R, null, 2));
console.log(JSON.stringify(R, null, 1));
