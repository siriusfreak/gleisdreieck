// run-anything.mjs <port> <line> [outJson]: Run Anything "bazel …": suggestions for prefixes of <line>, then
// plugin_run_anything_run(prefix "bazel", line) and the run (or job) it leads to.
import { writeFileSync } from "node:fs";
import { Client, PLUGIN, renderTree, sleep } from "./client.mjs";
const [port, line, out] = process.argv.slice(2);
const c = new Client(Number(port));
const sugg = {};
for (const text of ["bazel", "bazel ", "bazel te", "bazel test ", "bazel test //py", "bazel test //python:f", "bazel query //ja"]) {
  try {
    const items = await c.invoke("plugin_run_anything_suggest", { pluginId: PLUGIN, prefix: "bazel", text });
    sugg[text] = items;
    console.log(`suggest ${JSON.stringify(text)} → ${items.length}: ${items.slice(0, 8).map((i) => i.label ?? i.text ?? JSON.stringify(i)).join(" | ")}`);
  } catch (e) {
    console.log(`suggest ${JSON.stringify(text)} → ERROR ${e.message}`);
  }
}
const since = await c.next();
const before = (await c.runs()).length;
const ok = await c.invoke("plugin_run_anything_run", { pluginId: PLUGIN, prefix: "bazel", line });
console.log("run →", ok);
let run = null;
try {
  const n = await c.newRun(before, 30_000);
  run = await c.runDone(n);
  console.log(`run #${n}: ${run.config.id} "${run.config.name}" exit=${run.code} startError=${JSON.stringify(run.startError)}`);
  console.log("argv:", run.config.command, run.config.args.join(" "));
  if (run.tree.length) console.log("tree:\n" + renderTree(run.tree));
  console.log("tail:\n" + run.lines.slice(-4).join("\n"));
} catch (e) {
  console.log("no run started:", e.message);
}
await sleep(2000);
const { events } = await c.eventsSince(since);
const notes = events.filter((e) => e.params?.event?.type === "notification").map((e) => e.params.event);
for (const n of notes) console.log("notification:", n.level, n.title, "-", n.body);
const outputs = events.filter((e) => e.params?.event?.type === "outputChanged");
if (outputs.length) console.log("output channel", outputs.at(-1).params.event.channel, "tail:\n" + outputs.at(-1).params.event.text.split("\n").slice(-8).join("\n"));
if (out) writeFileSync(out, JSON.stringify({ sugg, ok, run, notes, lastOutput: outputs.at(-1)?.params?.event ?? null }, null, 1));
