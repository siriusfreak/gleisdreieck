#!/usr/bin/env node
// u2-run-anything.mjs <port> [line]: U-2. Runs a Run Anything line through the plugin (`plugin_run_anything_run`,
// what the window's Run Anything popup sends) and reports what followed: the run the plugin started from its
// `gd.ra` timer (window events / plugin events) and the plugin log. Default line: `bazel test //java:test`.
import { Daemon, sleep } from "./client.mjs";

const [port, line = "bazel test //java:test"] = process.argv.slice(2);
const d = new Daemon(Number(port));
const since = await d.next();
const accepted = await d.invoke("plugin_run_anything_run", { pluginId: "gleisdreieck.bazel", prefix: "bazel", line });
let evs = [];
for (let i = 0; i < 60; i++) {
  await sleep(2000);
  evs = await d.events(since);
  if (evs.some((e) => /runExited|"exited"|RunExited/.test(JSON.stringify(e.params ?? {})))) break;
}
const interesting = evs
  .filter((e) => !["task", "languageServer", "diagnostics", "indexState", "lspRefresh", "outputChanged"].includes(e.params?.event?.type))
  .map((e) => `${e.i} ${e.method} ${JSON.stringify(e.params).slice(0, 260)}`);
console.log(JSON.stringify({ line, accepted, events: interesting, log: (await d.log()).slice(-5) }, null, 2));
