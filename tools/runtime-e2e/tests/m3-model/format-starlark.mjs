#!/usr/bin/env node
// format-starlark.mjs <port> <ws>: U-11. Edits BUILD.bazel in memory (a badly formatted call), runs the IDE's
// Format Document (`lsp_format`) and reports which formatter answered: buildifier through the plugin
// (`[languages.pluginFormatters] starlark = "gleisdreieck.bazel"`) or something else. The edit is undone.
import { join } from "node:path";
import { Daemon, sleep } from "./client.mjs";

const [port, ws] = process.argv.slice(2);
const d = new Daemon(Number(port));
const path = join(ws, "BUILD.bazel");
const doc = await d.open(path);
const bad = '\nfilegroup(name="gd_fmt_probe",srcs=[ "b","a" ])\n';
const end = doc.text.length;
await d.invoke("doc_edit", { doc: doc.id, baseVersion: doc.version, changes: { changes: [{ from: end, to: end, insert: bad }] } });
await sleep(500);
const logBefore = (await d.log("buildifier|format")).length;
let edits, error = null;
try {
  edits = await d.invoke("lsp_format", { doc: doc.id, range: null, options: { tabSize: 4, insertSpaces: true } });
} catch (e) {
  error = e.message;
}
const log = (await d.log("buildifier|format")).slice(logBefore);
const snap = await d.invoke("doc_snapshot", { doc: doc.id });
// undo our probe (the IDE autosaves otherwise)
await d.invoke("doc_edit", { doc: doc.id, baseVersion: snap.version, changes: { changes: [{ from: end, to: end + bad.length, insert: "" }] } });
console.log(JSON.stringify({ error, edits, log }, null, 2));
