// gutter-run.mjs <port> <file-abs> <line1> <answerKey|-> [outJson]: "clicks" the gutter action on 1-based <line1> of
// <file-abs>, answers the quick pick (if any) with <answerKey>, waits for the run the plugin starts and prints it.
import { writeFileSync } from "node:fs";
import { Client, renderTree, sleep } from "./client.mjs";
const [port, file, line1, key, out] = process.argv.slice(2);
const c = new Client(Number(port));
const doc = await c.invoke("doc_open", { path: file });
const vis = await c.invoke("plugin_language_visuals", { doc: doc.id });
const hit = vis.gutterActions.find(([, a]) => a.line === Number(line1) - 1);
if (!hit) throw new Error(`no gutter action on line ${line1}`);
const [, action] = hit;
console.log("gutter:", action.tooltip);
const since = await c.next();
const runsBefore = (await c.runs()).length;
const editor = { path: file, language: doc.language, selections: [{ start: { line: action.line, col: 0 }, end: { line: action.line, col: 0 } }], visibleLines: [0, 60] };
const pending = await c.runCommand(action.command, { arg: action.argument, editor });
let prompt = null;
try {
  prompt = await c.prompt(since, 8000);
} catch {}
if (prompt) {
  console.log("prompt:", prompt.prompt.title, "|", prompt.prompt.items.map((i) => `${i.key}=${i.label}`).join(" ; "));
  if (key !== "-") await c.answer(prompt.promptId, [key]);
}
const cmd = await c.result(pending);
console.log("command result:", JSON.stringify(cmd));
let n;
try {
  n = await c.newRun(runsBefore, 60_000);
} catch (e) {
  console.log("NO RUN STARTED by the window request");
  const notes = await c.notificationsSince(since);
  console.log("notifications:", JSON.stringify(notes, null, 1));
  process.exit(1);
}
const run = await c.runDone(n);
console.log(`run #${n}: ${run.config.id} "${run.config.name}" exit=${run.code} startError=${JSON.stringify(run.startError)} parseCalls=${run.parseCalls} null=${run.parseNull} errors=${JSON.stringify(run.parseErrors)} finish=${JSON.stringify(run.finishAnswer)}`);
console.log("argv:", run.config.command, run.config.args.join(" "));
console.log("tree:\n" + renderTree(run.tree));
await sleep(1500);
const notes = await c.notificationsSince(since);
for (const nn of notes) console.log("notification:", nn.level, nn.title, "-", nn.body);
if (out) writeFileSync(out, JSON.stringify({ action, prompt, cmd, run, notes }, null, 1));
