#!/usr/bin/env node
// u13-classpath-relist.mjs <port> <ws>: U-13. Removes .classpath, lets the IDE settle, runs the plugin's
// `write-model` (which writes .classpath again) and reports the window events that followed the write, in particular
// `projectRootsChanged` (the frontend's run-configuration list reloads on it: src/features/run/index.ts:1274).
import { rmSync, existsSync } from "node:fs";
import { join } from "node:path";
import { Daemon, sleep } from "./client.mjs";

const [port, ws] = process.argv.slice(2);
const d = new Daemon(Number(port));
const fmt = (evs) =>
  evs
    .filter((e) => !["task", "languageServer", "diagnostics", "indexState", "lspRefresh"].includes(e.params?.event?.type))
    .map((e) => `${e.i} ${e.method} ${e.params?.event?.type}${e.params?.event?.root ? ` root=${e.params.event.root}` : ""}`);
const start = await d.next();
rmSync(join(ws, ".classpath"), { force: true });
await sleep(8000);
const before = await d.next();
const afterDelete = fmt(await d.events(start));
await d.run("write-model");
await sleep(8000);
const evs = (await d.events(before)).filter((e) => e.params?.event?.type !== "task");
const summary = evs.map((e) => {
  const ev = e.params?.event ?? {};
  return `${e.i} ${e.method} ${ev.type}${ev.root ? ` root=${ev.root}` : ""}${ev.dirs ? ` dirs=${JSON.stringify(ev.dirs)}` : ""}${ev.title ? ` "${ev.title}: ${ev.body}"` : ""}`;
});
console.log(JSON.stringify({ afterDelete, classpathExists: existsSync(join(ws, ".classpath")), afterWrite: summary }, null, 2));
