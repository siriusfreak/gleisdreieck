#!/usr/bin/env node
// u5-restricted.mjs <ws> <home>: U-5. Opens <ws> in a stdio host WITHOUT OPENIDEA_TRUSTED_ROOT (Restricted Mode),
// installs the plugin with every grant, plays the window (project-tree-expanded, then the "sync" command) and
// reports what the plugin did: processes it could start, status item, notifications, Bazel output, log lines.
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { StdioHost } from "../../lib/stdio-host.mjs";
import { readManifest } from "../../lib/package.mjs";
import { sleep } from "./client.mjs";

const [ws, home] = process.argv.slice(2);
const root = join(dirname(fileURLToPath(import.meta.url)), "../../../..");
const pluginDir = join(root, "plugin");
const server = process.env.OPENIDEA_SERVER ?? `${process.env.HOME}/Downloads/openidea-nightly-20261205/openidea-server`;
const caps = readManifest(pluginDir).capabilities ?? {};
const granted = [...(caps.required ?? []), ...(caps.optional ?? [])];
const h = new StdioHost({ server, home, logFile: join(home, "server.log") }).start(); // no trustedRoot
const out = {};
try {
  await h.initialize();
  out.open = await h.openProject(ws);
  const step = (p) => p.then((v) => v, (e) => ({ error: e.message }));
  // Phase A (optional, U5_TRUST_FIRST=1): trust, install, adopt, then revoke trust before the sync.
  if (process.env.U5_TRUST_FIRST) out.trustSet = await step(h.invoke("project_trust_set", { path: ws, trusted: true, folder: false }));
  out.languages = await step(h.syncLanguages(pluginDir));
  out.install = await step(h.syncPackage(pluginDir, { granted }).then((r) => r.report));
  await sleep(2500);
  out.postEvents = await step(h.invoke("plugin_post_events", { events: [{ kind: "projectTreeExpanded", value: [ws] }], editor: null }));
  const doc = await step(h.invoke("doc_open", { path: join(ws, "BUILD.bazel") }));
  out.docLanguage = doc.language ?? doc;
  out.completionItems = await step(
    h.invoke("lsp_completion", { request: 9001, doc: doc.id, pos: { line: 0, col: 0 }, trigger: null }).then((c) => (c.items ?? c).length),
  );
  await sleep(8000);
  if (process.env.U5_TRUST_FIRST) out.trustRevoke = await step(h.invoke("project_trust_set", { path: ws, trusted: false, folder: false }));
  await sleep(1000);
  out.syncCommand = await h.runCommand("gleisdreieck.bazel", "sync").then(
    (v) => ({ ok: v }),
    (e) => ({ error: e.message }),
  );
  await sleep(10000);
  const pev = h.events.filter((e) => e.method === "plugin").map((e) => e.params?.event ?? {});
  out.status = pev.filter((e) => e.type === "windowStatusItemChanged").map((e) => `${e.item?.text} | ${e.item?.tooltip ?? ""}`);
  out.notifications = h.notifications().map((n) => `${n.level}: ${n.title} — ${n.body} [${(n.actions ?? []).map((a) => a.label).join(", ")}]`);
  out.bazelOutput = h.outputChannel("Bazel");
  out.log = h.pluginLog("gleisdreieck").slice(-15);
} finally {
  await h.stop();
}
console.log(JSON.stringify(out, null, 2));
