// rerun-session.mjs <port> <run-n> [outJson]: the Run tool window's Rerun button: the session's config again, unchanged
// (it keeps the `plugin.operation` param of the plugin's launch, as src/features/run/store.ts does).
import { writeFileSync } from "node:fs";
import { Client, renderTree } from "./client.mjs";
const [port, nArg, out] = process.argv.slice(2);
const c = new Client(Number(port));
const prev = await c.run(Number(nArg));
console.log("plugin.operation:", prev.config.params?.["plugin.operation"] ?? "(none)");
const st = await c.start(prev.config);
const r = await c.runDone(st.run.n);
console.log(`run #${r.n}: exit=${r.code} events=${r.testEvents.length} orphans=${r.tree.filter((t) => t.orphan).length}`);
console.log(renderTree(r.tree));
if (out) writeFileSync(out, JSON.stringify(r, null, 1));
