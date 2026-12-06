// gutter-pick.mjs <port> <file-abs> <line1> <key>: gutter click → quick pick answer <key>; answers the window
// requests it causes (openEditConfigurations / upsertRunConfiguration) like the desktop and prints them.
import { Client, sleep } from "./client.mjs";
const [port, file, line1, key] = process.argv.slice(2);
const c = new Client(Number(port));
const doc = await c.invoke("doc_open", { path: file });
const vis = await c.invoke("plugin_language_visuals", { doc: doc.id });
const [, action] = vis.gutterActions.find(([, a]) => a.line === Number(line1) - 1);
const since = await c.next();
const editor = { path: file, language: doc.language, selections: [{ start: { line: action.line, col: 0 }, end: { line: action.line, col: 0 } }], visibleLines: [0, 60] };
const pending = await c.runCommand(action.command, { arg: action.argument, editor });
const prompt = await c.prompt(since, 10_000);
await c.answer(prompt.promptId, [key]);
let answered = 0;
for (let i = 0; i < 40; i++) {
  const { events } = await c.eventsSince(since);
  for (const e of events.filter((e) => e.params?.event?.type === "windowRequest" && e.params.event.request.kind !== "run")) {
    if (e.answered) continue;
    const r = e.params.event;
    console.log("windowRequest:", JSON.stringify(r.request).slice(0, 900));
    const value = r.request.kind === "upsertRunConfiguration" ? "bazel:saved-by-test" : null;
    try {
      console.log("  answer →", JSON.stringify(await c.invoke("plugin_answer_command", { requestId: r.requestId, answer: { kind: "value", value } })));
    } catch (err) {
      console.log("  answer error", err.message);
    }
    answered++;
  }
  const res = await (await fetch(`http://127.0.0.1:${port}/result?id=${pending}`)).json();
  if (res.done) {
    console.log("command result:", JSON.stringify(res));
    break;
  }
  await sleep(500);
}
await sleep(1000);
for (const n of await c.notificationsSince(since)) console.log("notification:", n.level, n.title, "-", n.body);
