#!/usr/bin/env node
// auto-answer.mjs <port>: plays the window's part for plugin `windowRequest`s while a host-daemon
// (scripts/runtime/host-start.sh) runs: polls GET /events and answers each request at once with
// plugin_answer_command (a real window does that; unanswered requests time the plugin out after 5 s
// and the host restarts it). upsertRunConfiguration → the id "bz-<slug of the name>", others → null.
const port = Number(process.argv[2] ?? 9102);
const base = `http://127.0.0.1:${port}`;
let since = Number(process.argv[3] ?? 0);
const seen = new Set();
const slug = (s) => String(s ?? "").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
for (;;) {
  try {
    const r = await (await fetch(`${base}/events?since=${since}`)).json();
    since = r.next;
    for (const e of r.events) {
      const ev = e.params?.event;
      if (e.method !== "plugin" || ev?.type !== "windowRequest" || seen.has(ev.requestId)) continue;
      seen.add(ev.requestId);
      const value = ev.request?.kind === "upsertRunConfiguration" ? `bz-${slug(ev.request.draft?.name)}` : null;
      const body = { cmd: "plugin_answer_command", args: { requestId: ev.requestId, answer: { kind: "value", value } } };
      const a = await (await fetch(`${base}/invoke`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) })).json();
      console.log(JSON.stringify({ at: Date.now(), requestId: ev.requestId, kind: ev.request?.kind, value, answered: a }));
    }
  } catch (err) {
    console.error(String(err));
    if (String(err).includes("ECONNREFUSED")) process.exit(0);
  }
  await new Promise((res) => setTimeout(res, 100));
}
