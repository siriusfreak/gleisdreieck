// render-evidence.mjs <evidenceDir> <shotsDir>: renders the host-mode evidence (JSON written by the m2-run scripts)
// as simple HTML pages and screenshots them with Playwright. These are NOT screenshots of the IDE UI (web mode of
// this nightly runs no plugin); they show the data the window received from the plugin.
import { readFileSync, existsSync } from "node:fs";
import { join } from "node:path";
import { chromium } from "playwright";
import { renderTree } from "./client.mjs";
const [dir, shots] = process.argv.slice(2);
const J = (f) => (existsSync(join(dir, f)) ? JSON.parse(readFileSync(join(dir, f), "utf8")) : null);
const esc = (s) => String(s).replace(/[&<>]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;" })[c]);
const strip = (s) => s.replace(/\x1b\[[0-9;]*[A-Za-z]/g, "");
const page = (title, body) => `<html><body style="font:13px Menlo,monospace;background:#1e1f22;color:#dfe1e5;padding:16px;width:1300px">
<div style="color:#888">gleisdreieck M2 run/test — host-mode evidence (openidea-server --stdio, v0.1.58-nightly.20261205); rendered by tools/runtime-e2e/tests/m2-run/render-evidence.mjs, not the IDE UI</div>
<h2 style="font-family:sans-serif">${esc(title)}</h2>${body}</body></html>`;
const pre = (s) => `<pre style="background:#2b2d30;padding:10px;white-space:pre-wrap">${esc(s)}</pre>`;
const runBlock = (label, f) => {
  const d = J(f);
  if (!d) return "";
  const r = d.run ?? d;
  return `<h3>${esc(label)}</h3>` + pre(`${r.config.name}  [${r.config.id}]  exit=${r.code}\n$ ${r.config.command} ${r.config.args.join(" ")}\n\n${renderTree(r.tree)}`);
};
const pages = [];
const rc = J("run_configs.json");
pages.push(["01-run-configurations", "Run configurations listed (run_configs)", pre(rc.data.map((c) => `${c.id.padEnd(48)} ${c.name.padEnd(30)} test=${c.isTest} framework=${c.params?.framework ?? "-"}`).join("\n"))]);
pages.push(["02-gutters", "Gutter actions (plugin_language_visuals)", pre(readFileSync(join(dir, "gutters.txt"), "utf8").replace(/ \| gutter \{.*$/gm, ""))]);
pages.push(["03-tree-java-python", "Test trees: gutter ▶ → quick pick “test” / source gutters",
  runBlock("BUILD gutter //java:failing_test (bazel info known)", "gutter-java-failing-2.json") +
  runBlock("FAIL: first run after IDE restart (passing case missing)", "restart2-java-failing.json") +
  runBlock("Java source gutter LibTest", "gutter-java-libtest.json") +
  runBlock("Python source gutter FailingTest", "gutter-py-failing.json") +
  runBlock("BUILD gutter //python:pytest_test", "gutter-pytest.json")]);
pages.push(["04-tree-go-kotlin", "Test trees: Go, Kotlin", runBlock("BUILD gutter //go:failing_test", "gutter-go-failing.json") + runBlock("Kotlin source gutter `greets by name`", "gutter-kotlin-method.json")]);
pages.push(["05-rerun-failed", "Rerun failed tests (plugin_select_tests)",
  runBlock("FAIL: Rerun Failed as the desktop does it (config keeps plugin.operation) — orphan events", "rerun-java-keep.json") +
  runBlock("Rerun Failed when the host emits run-started (no stale plugin.operation)", "rerun-java-strip.json") +
  runBlock("Go: rerun failed subtest", "rerun-go-strip.json")]);
const dbg = J("debug-saved-5123.json");
pages.push(["06-jvm-debug", "JVM debug, custom port 5123 (saved Bazel config) — jdb attached at the banner port",
  pre(`run.prepare → ${dbg.prep.data}\n\n$ ${dbg.next.command} ${dbg.next.args.join(" ")}\n\n` + dbg.run.lines.filter((l) => /dt_socket|FAILED|Executed/.test(l)).map(strip).join("\n")) + pre(dbg.jdb.split("\n").slice(0, 16).join("\n"))]);
const ra = J("ra-test.json");
pages.push(["07-run-anything", "Run Anything “bazel …”", pre(Object.entries(ra.sugg).map(([k, v]) => `suggest ${JSON.stringify(k)} → ${v.map((i) => i.label).join(" | ")}`).join("\n")) + runBlock("bazel test //python:test", "ra-test.json") + runBlock("bazel run //java:binary", "ra-run.json")]);
const cl = J("console-links.json");
pages.push(["08-console-links", "Console links (plugin_console_links) clicked on real console lines",
  pre(cl.rules.map((r) => `${r.command}  ${r.pattern}`).join("\n")) + pre(cl.results.map((r) => `${r.ok ? "OK " : "ERR"} ${r.text.padEnd(38)} → ${r.opened.map((o) => `${o.type} ${o.path}:${o.line + 1}`).join(", ") || r.error}`).join("\n"))]);
const browser = await chromium.launch();
const p = await browser.newPage({ viewport: { width: 1340, height: 900 } });
for (const [name, title, body] of pages) {
  await p.setContent(page(title, body));
  await p.screenshot({ path: join(shots, `m2-run-${name}.png`), fullPage: true });
  console.log(join(shots, `m2-run-${name}.png`));
}
await browser.close();
