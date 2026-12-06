// rerun-failed.mjs <port> <run-n> [outJson]: "Rerun Failed Tests" of run n like src/features/run/testing/rerun.ts:
// failed leaves of the tree (display-name paths) → plugin_select_tests(config.id, paths) → run {...config, args}.
import { writeFileSync } from "node:fs";
import { Client, renderTree } from "./client.mjs";
const [port, nArg, out, mode] = process.argv.slice(2);
// mode "strip": drop the launch's `plugin.operation` param (what a user-started listed config looks like);
// default: keep it, as the desktop's rerunFailedConfig does ({...session.config, args, name}).
const c = new Client(Number(port));
const run = await c.run(Number(nArg));
const nodes = run.tree.filter((t) => !t.orphan);
const key = (p) => JSON.stringify(p);
const children = (n) => nodes.filter((m) => m.path.length === n.path.length + 1 && key(m.path.slice(0, -1)) === key(n.path));
const status = (n) => n.status ?? (children(n).some((m) => status(m) === "failed") ? "failed" : null);
const failed = [];
const visit = (n) => {
  const fc = children(n).filter((m) => status(m) === "failed");
  if (fc.length === 0) {
    if (n.status === "failed") failed.push(n.path);
    return;
  }
  fc.forEach(visit);
};
nodes.filter((n) => n.path.length === 1).forEach(visit);
console.log("failed paths:", JSON.stringify(failed));
const args = await c.invoke("plugin_select_tests", { config: run.config.id, tests: failed });
console.log("select_tests →", JSON.stringify(args));
if (!args) process.exit(1);
const before = (await c.runs()).length;
const params = { ...run.config.params };
if (mode === "strip") delete params["plugin.operation"];
console.log("plugin.operation param:", params["plugin.operation"] ?? "(none)");
const st = await c.start({ ...run.config, params, args, name: `Rerun Failed Tests (${run.config.name})`, detected: true, env: { ...run.config.env } });
if (!st.ok) {
  console.log("start failed", JSON.stringify(st));
  process.exit(1);
}
const r = await c.runDone(st.run.n);
console.log(`run #${r.n}: exit=${r.code} parseCalls=${r.parseCalls} errors=${JSON.stringify(r.parseErrors)}`);
console.log("argv:", r.config.command, r.config.args.join(" "));
console.log("tree:\n" + renderTree(r.tree));
console.log("tail:\n" + r.lines.slice(-6).join("\n"));
if (out) writeFileSync(out, JSON.stringify({ failed, args, run: r }, null, 1));
