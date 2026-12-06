// console-links.mjs <port> [outJson]: the plugin's console link rules (plugin_console_links) applied like
// src/ui/consoleRules.ts evaluateLinks to the real console lines of the runs so far (ANSI stripped, as the console
// renders text), then "clicks" distinct matches like src/features/run/ConsoleView.tsx
// (plugin command <rule.command> with {"text","line","argument"}) and reports where the editor was sent.
import { writeFileSync } from "node:fs";
import { Client, PLUGIN, sleep } from "./client.mjs";
const [port, out] = process.argv.slice(2);
const c = new Client(Number(port));
const rules = (await c.invoke("plugin_console_links"))[PLUGIN].filter((r) => r.enabled).map((r) => ({ ...r, re: new RegExp(r.pattern, r.ignoreCase ? "gi" : "g") }));
const runs = await c.runs();
const strip = (s) => s.replace(/\x1b\[[0-9;]*[A-Za-z]/g, "");
const matches = new Map(); // text → {line, rule}
for (const r of runs) {
  const run = await c.run(r.n);
  for (const raw of run.lines) {
    const line = strip(raw);
    const found = [];
    for (const rule of rules) {
      rule.re.lastIndex = 0;
      for (let m = rule.re.exec(line); m; m = rule.re.exec(line)) {
        const s = m.index, e = s + m[0].length;
        if (!found.some((f) => s < f.e && f.s < e)) found.push({ s, e, text: m[0], rule });
      }
    }
    for (const f of found) if (!matches.has(f.text)) matches.set(f.text, { line, rule: f.rule.pattern, command: f.rule.command });
  }
}
console.log(`rules: ${rules.length}; distinct matched texts: ${matches.size}`);
const results = [];
for (const [text, m] of [...matches].slice(0, 14)) {
  const since = await c.next();
  const arg = JSON.stringify({ text, line: m.line, argument: null });
  const pend = await c.runCommand(m.command, { arg });
  const res = await c.result(pend, 20_000);
  await sleep(300);
  const { events } = await c.eventsSince(since);
  const opened = events.filter((e) => /open|reveal|location/i.test(e.params?.event?.type ?? "")).map((e) => e.params.event);
  const r = { text, line: m.line.slice(0, 140), ok: res.ok, error: res.error?.message ?? null, opened };
  results.push(r);
  console.log(`${res.ok ? "OK " : "ERR"} ${text.padEnd(28)} → ${opened.map((o) => `${o.type} ${(o.path ?? "").split("/ws/")[1] ?? o.path}:${(o.line ?? o.selection?.start?.line ?? -1) + 1}`).join(", ") || (res.error?.message ?? "(nothing)")}   [line: ${m.line.slice(0, 80)}]`);
}
if (out) writeFileSync(out, JSON.stringify({ rules: rules.map(({ re, ...r }) => r), results }, null, 1));
