#!/usr/bin/env node
// extras.mjs <port> <workspace>: injections (genrule cmd → shellscript), selection ranges, glob-empty quick fix,
// .bazelrc quick fixes, MCP-free. Unsaved edits of BUILD.bazel only (reverted). Evidence → target/runtime-shots/install-m1/extras.json
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { Daemon, find, sleep } from "./client.mjs";
const [port, WS] = process.argv.slice(2);
const OUT = new URL("../../../../target/runtime-shots/install-m1/extras.json", import.meta.url).pathname;
const d = new Daemon(port);
const R = {};
const doc = await d.call("doc_open", { path: join(WS, "BUILD.bazel") });
const orig = doc.text;
async function setText(text) { const s = await d.call("doc_snapshot", { doc: doc.id }); await d.call("doc_edit", { doc: doc.id, baseVersion: s.version, changes: { changes: [{ from: 0, to: s.text.length, insert: text }] } }); return d.call("doc_snapshot", { doc: doc.id }); }
const g = 'genrule(\n    name = "gen",\n    outs = ["out.txt"],\n    cmd = "echo hi > $@ && " + "cat $(location :x)",\n)\n\nfilegroup(\n    name = "fg",\n    srcs = glob(["nothing/*.xyz"]),\n)\n';
const s = await setText(g);
await sleep(600);
const vis = await d.tryCall("plugin_language_visuals", { doc: doc.id });
R.injections = JSON.stringify(vis).slice(0, 1500);
R.selectionRanges = JSON.stringify(await d.tryCall("doc_selection_ranges", { doc: doc.id, offset: s.text.indexOf("out.txt") + 2 })).slice(0, 1500);
const p = find(s.text, '"nothing/*.xyz"', 3);
R.globEmptyActions = JSON.stringify(await d.tryCall("lsp_code_actions", { doc: doc.id, range: { start: p, end: p }, only: [] })).slice(0, 1500);
await setText(orig);
const rc = await d.call("doc_open", { path: join(WS, ".bazelrc") });
const s2 = await d.call("doc_snapshot", { doc: rc.id });
await d.call("doc_edit", { doc: rc.id, baseVersion: s2.version, changes: { changes: [{ from: s2.text.length, to: s2.text.length, insert: "build --experimental_strict_action_env\n" }] } });
await sleep(800);
const line = s2.text.split("\n").length - 1;
R.bazelrcRenamedFlag = JSON.stringify(await d.tryCall("lsp_code_actions", { doc: rc.id, range: { start: { line, col: 8 }, end: { line, col: 8 } }, only: [] })).slice(0, 1500);
const s3 = await d.call("doc_snapshot", { doc: rc.id });
await d.call("doc_edit", { doc: rc.id, baseVersion: s3.version, changes: { changes: [{ from: 0, to: s3.text.length, insert: s2.text }] } });
writeFileSync(OUT, JSON.stringify(R, null, 2));
console.log(JSON.stringify(R, null, 1));
