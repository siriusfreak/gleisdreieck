// listed-run.mjs <port> <config-name> <times> [outPrefix]: runs a configuration from run_configs as the user would
// (Run in the chooser; the Rerun button repeats it), <times> times, and prints each run's test tree.
import { writeFileSync } from "node:fs";
import { Client, renderTree } from "./client.mjs";
const [port, name, times, out] = process.argv.slice(2);
const c = new Client(Number(port));
const config = (await c.invoke("run_configs")).find((x) => x.name === name);
if (!config) throw new Error(`no config named ${name}`);
for (let i = 0; i < Number(times); i++) {
  const st = await c.start(config);
  const r = await c.runDone(st.run.n);
  const orphans = r.tree.filter((t) => t.orphan).length;
  console.log(`#${i + 1} run ${r.n}: ${config.id} exit=${r.code} events=${r.testEvents.length} orphans=${orphans}`);
  console.log(renderTree(r.tree.filter((t) => !t.orphan)));
  if (out) writeFileSync(`${out}-${i + 1}.json`, JSON.stringify(r, null, 1));
}
