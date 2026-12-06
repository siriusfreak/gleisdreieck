// debug.mjs <port> <saved|dynamic> <label> <debugPort> <bpClass:line> [outJson]
// JVM Debug of a Bazel configuration as the desktop does it (src/features/run/index.ts run.debugConfig):
//   run.prepare (plugin command, snapshot JSON with mode "debug") → patch {args, javaDebug, isTest, env}
//   → params.__pluginJavaDebug / __pluginDebug → run_start → first "Listening for transport dt_socket at address: N"
//   → attach. The IDE attaches java-debug there; this script attaches `jdb` instead (same JDWP port), sets a
//   breakpoint and checks that it is hit, then lets the VM finish.
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
import { Client, PLUGIN, renderTree, sleep } from "./client.mjs";

const [port, kind, label, debugPort, bp, out] = process.argv.slice(2);
const c = new Client(Number(port));
const ws = (await (await fetch(`http://127.0.0.1:${port}/health`)).json()).workspace;
let config;
if (kind === "saved") {
  config = {
    id: `bazel:dbg${debugPort}`,
    name: `Debug ${label} (port ${debugPort})`,
    kind: `plugin:${PLUGIN}:bazel`,
    command: "bazel",
    args: [],
    cwd: null,
    env: {},
    detected: false,
    isTest: true,
    debugAdapter: null,
    params: { mode: "test", targets: label, bazelFlags: "", programArgs: "", testFilter: "", env: "", debugPort },
  };
} else {
  const all = await c.invoke("run_configs");
  config = all.find((x) => x.name === `test ${label}` || x.name === `run ${label}`);
  if (!config) throw new Error(`no listed config for ${label}`);
}
const snap = {
  id: config.id, name: config.name, kind: config.kind, typeId: "bazel", command: config.command, args: [...config.args],
  cwd: config.cwd ?? null, env: { ...config.env }, params: { ...(config.params ?? {}) }, debugAdapter: config.debugAdapter ?? null,
  isTest: config.isTest, allowParallel: !!config.allowParallel, emulateTerminal: false, stopCommand: null,
  detected: config.detected, template: false, projectRoot: ws, mode: "debug",
};
const pend = await c.invokeAsync("plugin_run_command", { pluginId: PLUGIN, commandId: "run.prepare", arg: JSON.stringify(snap), editor: null, paths: [], settingsScope: null, commandChain: null, request: null });
const prep = await c.result(pend, 60_000);
console.log("run.prepare →", JSON.stringify(prep).slice(0, 1500));
if (!prep.ok || !prep.data) process.exit(1);
const patch = JSON.parse(prep.data);
const next = { ...config, params: { ...(config.params ?? {}) } };
if (patch.args) next.args = patch.args;
if (patch.command) next.command = patch.command;
if (typeof patch.isTest === "boolean") next.isTest = patch.isTest;
if (patch.env) next.env = { ...next.env, ...patch.env };
if (patch.javaDebug) next.params.__pluginJavaDebug = JSON.stringify({ host: "127.0.0.1", ...patch.javaDebug });
next.params.__pluginDebug = "1";
console.log("debug argv:", next.command, next.args.join(" "));
const st = await c.start(next, true);
if (!st.ok) {
  console.log("start failed:", JSON.stringify(st));
  process.exit(1);
}
const n = st.run.n;
// Wait for the JDWP banner.
let attachPort = null;
for (let i = 0; i < 600 && attachPort === null; i++) {
  const r = (await c.runs())[n];
  if (r.attachPorts.length) attachPort = r.attachPorts[0];
  else if (r.done) break;
  else await sleep(500);
}
console.log("JDWP banner port:", attachPort, "(requested", debugPort + ")");
const jdbLog = [];
let hit = null;
if (attachPort !== null) {
  const jdb = spawn("jdb", ["-attach", `127.0.0.1:${attachPort}`], { stdio: ["pipe", "pipe", "pipe"] });
  const onData = (d) => {
    const s = d.toString();
    jdbLog.push(s);
    if (!hit && /Breakpoint hit:/.test(s)) hit = s.trim().split("\n").find((l) => l.includes("Breakpoint hit")) ?? s.trim();
  };
  jdb.stdout.on("data", onData);
  jdb.stderr.on("data", onData);
  const send = (l) => jdb.stdin.write(l + "\n");
  await sleep(2500);
  send(`stop at ${bp}`);
  await sleep(800);
  send("cont");
  for (let i = 0; i < 120 && !hit; i++) await sleep(500);
  if (hit) {
    send("where");
    await sleep(800);
    send("locals");
    await sleep(800);
  }
  send("clear " + bp);
  await sleep(300);
  send("cont");
  await sleep(1500);
  send("exit");
  await sleep(500);
  jdb.kill();
}
console.log("breakpoint:", hit ?? "NOT HIT");
const run = await c.runDone(n, 300_000);
console.log(`run #${n}: exit=${run.code} extraBanners=${run.extraBanners ?? 0} testEvents=${run.testEvents.length}`);
if (run.tree.length) console.log("tree:\n" + renderTree(run.tree));
console.log("output (JDWP/summary lines):\n" + run.lines.filter((l) => /dt_socket|PASSED|FAILED|Executed|ERROR/.test(l)).join("\n"));
if (out) writeFileSync(out, JSON.stringify({ config, snap, prep, next, attachPort, hit, jdb: jdbLog.join(""), run }, null, 1));
