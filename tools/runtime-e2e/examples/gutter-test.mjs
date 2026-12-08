#!/usr/bin/env node
// examples/gutter-test.mjs <workspace> <home>: a template for plugin end-to-end tests on the stdio host.
// Sync → open tests/BUILD.bazel → the plugin's gutter actions (plugin_language_visuals) → "click"
// the one of //tests:pass_test (plugin_run_command "gutter") → answer its quick pick with "test"
// → wait for the plugin's "tests passed" notification. Needs bazel (ws-minimal pins 8.2.0).
import { realpathSync } from "node:fs";
import { join } from "node:path";
import { StdioHost } from "../lib/stdio-host.mjs";
import { readManifest } from "../lib/package.mjs";

const [wsArg, home] = process.argv.slice(2);
const ws = realpathSync(wsArg);
const PLUGIN_DIR = new URL("../../../plugin", import.meta.url).pathname;
const m = readManifest(PLUGIN_DIR);
const h = new StdioHost({
  server: process.env.OPENIDEA_SERVER ?? `${process.env.HOME}/Downloads/openidea-nightly-20261205/openidea-server`,
  home, logFile: join(home, "server.log"), trustedRoot: ws,
}).start();
try {
  await h.initialize();
  await h.openProject(ws);
  await h.syncLanguages(PLUGIN_DIR);
  await h.syncPackage(PLUGIN_DIR, { granted: [...m.capabilities.required, ...m.capabilities.optional] });

  await h.runCommand(m.id, "sync");
  await h.waitEvent((e) => /target graph: \d+ targets/.test(e.params?.event?.text ?? ""), 300_000);

  const path = join(ws, "tests/BUILD.bazel");
  const doc = await h.invoke("doc_open", { path });
  const visuals = await h.invoke("plugin_language_visuals", { doc: doc.id });
  const [, action] = visuals.gutterActions.find(([, a]) => a.tooltip === "Test //tests:pass_test");
  console.log("gutter:", action.line, action.tooltip, action.icon);

  const since = h.events.length;
  const editor = { path, language: "starlark", selections: [{ start: { line: action.line, col: 0 }, end: { line: action.line, col: 0 } }], visibleLines: [0, 40] };
  const done = h.runCommand(m.id, action.command, { arg: action.argument, editor });
  const prompt = await h.nextPrompt(since);
  console.log("prompt:", prompt.prompt.title, prompt.prompt.items.map((i) => i.key).join(","));
  await h.answerPrompt(prompt.promptId, ["test"]);
  await done;
  const passed = await h.waitEvent((e) => e.params?.event?.type === "notification" && /tests passed/.test(e.params.event.title ?? ""), 300_000);
  console.log("notification:", passed.params.event.title, "-", passed.params.event.body);
  console.log(h.outputChannel("Bazel Build").split("\n").filter((l) => /PASSED|Executed/.test(l)).join("\n"));
} finally {
  await h.stop();
}
