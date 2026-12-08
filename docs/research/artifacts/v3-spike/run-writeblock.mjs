// WP19 spike: how many bytes a plugin `ipc` write can put on the wire before it blocks when the peer never reads
// (the input to the §4.6 credit limit). Logs every 256-byte write; the blocked write runs to the 5 s command deadline.
//   node docs/research/artifacts/v3-spike/run-writeblock.mjs <work-dir>
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync, existsSync, unlinkSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { StdioHost } from "../../../../tools/runtime-e2e/lib/stdio-host.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const work = process.argv[2] ?? "/tmp/gd-v3-wp19/rt-wb";
const sock = join(homedir(), ".cache/gleisdreieck/run/spike-wb.sock");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
mkdirSync(join(work, "ws"), { recursive: true });
writeFileSync(join(work, "ws/MODULE.bazel"), 'module(name = "spike")\n');
const ws = execFileSync("realpath", [join(work, "ws")]).toString().trim();
if (existsSync(sock)) unlinkSync(sock);
const srv = spawn("python3", ["-I", join(here, "spike_server.py"), "--sock", sock], { stdio: "ignore", detached: true });
for (let i = 0; i < 100 && !existsSync(sock); i++) await sleep(20);
const h = new StdioHost({ server: `${process.env.HOME}/Downloads/openidea-nightly-20261205/openidea-server`, home: join(work, "home"), logFile: join(work, "server.log"), trustedRoot: ws }).start();
await h.initialize();
await h.openProject(ws);
await h.syncPackage(join(here, "plugin"), { granted: ["events", "storage", "ipc:~/.cache/gleisdreieck/run/*", "process:gd-spike-launcher"] });
const out = {};
for (const chunk of [256, 1024]) {
  const t = Date.now();
  const r = await h.runCommand("gdspike.ipc", "ipc", { arg: JSON.stringify({ op: "write-block", path: "~/.cache/gleisdreieck/run/spike-wb.sock", chunk, max_bytes: 1 << 20 }) }).then((x) => x, (e) => String(e.message));
  const lines = h.stderr.filter((l) => l.includes("write-block:"));
  const last = lines.filter((l) => l.includes(`write_us=`)).map((l) => /total=(\d+) write_us=(\d+)/.exec(l)).filter(Boolean);
  out[`chunk_${chunk}`] = { ms: Date.now() - t, result: r, writes_completed: last.length, last_total_before_block: last.length ? Number(last[last.length - 1][1]) + chunk : 0 };
  h.stderr.length = 0;
  await sleep(1500);
}
out.crash_lines = h.stderr.filter((l) => /crashed/.test(l));
await h.stop();
try { process.kill(-srv.pid, "SIGTERM"); } catch {}
if (existsSync(sock)) unlinkSync(sock);
console.log(JSON.stringify(out, null, 1));
