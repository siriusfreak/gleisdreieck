#!/usr/bin/env node
// python-imports.mjs <port> <ws>: basedpyright resolves python/main/main.py's imports through the generated
// pyrightconfig.json (Go to Definition on each import + the file's diagnostics). Prints a JSON report.
import { join } from "node:path";
import { Daemon, sleep } from "./client.mjs";

const [port, ws] = process.argv.slice(2);
const d = new Daemon(Number(port));
const path = join(ws, "python/main/main.py");
const since = await d.next();
const doc = await d.open(path);
await sleep(Number(process.env.WAIT_MS ?? 8000));
// import line → column inside the imported name (0-based)
const probes = [
  ["my_lib2.util (extraPaths python/libs)", 0, 14],
  ["bbb from my_lib2.util", 0, 26],
  ["packaging.version (pip site-packages)", 1, 16],
  ["Version from packaging.version", 1, 32],
  ["urban.cities (bazel-bin/python/generated/infrastructure)", 2, 13],
  ["print_cities", 2, 27],
  ["artificial.plastics (bazel-bin/python/generated/materials)", 3, 18],
  ["print_plastics", 3, 34],
];
const out = { doc: doc.id, language: doc.language, goto: {}, diagnostics: null };
for (const [name, line, col] of probes) {
  try {
    const locs = await d.goto(doc.id, line, col);
    out.goto[name] = locs.map((l) => `${l.path ?? l.uri}:${l.range.start.line + 1}`);
  } catch (e) {
    out.goto[name] = `error ${e.message}`;
  }
}
const diags = await d.diagnostics(path, 0);
out.diagnostics = diags.length ? diags[diags.length - 1].items.map((i) => `${i.severity} L${i.range.start.line + 1}: ${i.message}`) : "(no diagnostics event)";
console.log(JSON.stringify(out, null, 2));
