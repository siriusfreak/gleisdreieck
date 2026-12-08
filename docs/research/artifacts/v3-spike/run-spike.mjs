// WP19 day-1 host spike driver (docs/reports/v3-spike.md): the real OpenIDEA nightly in host mode
// (`openidea-server --stdio`, tools/runtime-e2e/lib/stdio-host.mjs) with the spike plugin installed.
//
//   node docs/research/artifacts/v3-spike/run-spike.mjs <work-dir> [--idle-ms 330000]
//
// <work-dir> gets home/, ws/, bin/gd-spike-launcher. Sockets live in ~/.cache/gleisdreieck/run/spike-*.sock and are
// removed at the end. Prints one JSON object with every measurement.
import { spawn, execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, writeFileSync, existsSync, lstatSync, unlinkSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { StdioHost } from "../../../../tools/runtime-e2e/lib/stdio-host.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const work = process.argv[2] ?? "/tmp/gd-v3-wp19/rt";
const idleMs = Number(process.argv.includes("--idle-ms") ? process.argv[process.argv.indexOf("--idle-ms") + 1] : 330000);
const server = process.env.OPENIDEA_SERVER ?? `${process.env.HOME}/Downloads/openidea-nightly-20261205/openidea-server`;
const run = join(homedir(), ".cache/gleisdreieck/run");
const echoSock = join(run, "spike-echo.sock");
const aliasSock = join(run, "spike-alias.sock");
const daemonSock = join(run, "spike-daemon.sock");
const ID = "gdspike.ipc";
const GRANTS = ["events", "storage", "ipc:~/.cache/gleisdreieck/run/*", "process:gd-spike-launcher"];
const out = { started: new Date().toISOString() };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const ps = (pid) => { try { return execFileSync("ps", ["-o", "pid=,ppid=,pgid=,command=", "-p", String(pid)]).toString().trim(); } catch { return null; } };
// macOS ps has no session column: ask getsid/getpgid directly.
const sidPgid = (pid) => { try { return JSON.parse(execFileSync("python3", ["-I", "-c", `import os,json;print(json.dumps({"sid":os.getsid(${pid}),"pgid":os.getpgid(${pid})}))`]).toString()); } catch { return null; } };

mkdirSync(join(work, "bin"), { recursive: true });
mkdirSync(join(work, "ws"), { recursive: true });
writeFileSync(join(work, "ws/MODULE.bazel"), 'module(name = "spike")\n');
copyFileSync(join(here, "gd-spike-launcher"), join(work, "bin/gd-spike-launcher"));
execFileSync("chmod", ["+x", join(work, "bin/gd-spike-launcher")]);
const PATH = `${join(work, "bin")}:/opt/homebrew/bin:${process.env.PATH}`;
const env = { PATH, GD_SPIKE_SERVER: join(here, "spike_server.py") };
const ws = execFileSync("realpath", [join(work, "ws")]).toString().trim();

// existsSync follows symlinks: a dangling alias must be removed too.
const present = (p) => { try { lstatSync(p); return true; } catch { return false; } };

// The standalone echo server for the IPC probes (+ the alias symlink).
for (const s of [echoSock, aliasSock, daemonSock]) if (present(s)) unlinkSync(s);
const echo = spawn("python3", ["-I", join(here, "spike_server.py"), "--sock", echoSock, "--alias", aliasSock], { stdio: "ignore", detached: true });
for (let i = 0; i < 100 && !existsSync(echoSock); i++) await sleep(20);

function newHost(tag) {
  return new StdioHost({ server, home: join(work, "home"), logFile: join(work, `server-${tag}.log`), trustedRoot: ws, env, logFilter: "info,ide_plugin=debug" }).start();
}
async function boot(h) {
  await h.initialize();
  await h.openProject(ws);
  return h.syncPackage(here + "/plugin", { granted: GRANTS });
}
async function cmd(h, id, arg, timeoutMs = 30000) {
  const t = Date.now();
  try {
    const r = await Promise.race([h.runCommand(ID, id, { arg: arg ? JSON.stringify(arg) : null }), sleep(timeoutMs).then(() => { throw new Error("driver timeout"); })]);
    let v = r;
    try { v = JSON.parse(r); } catch {}
    return { ms: Date.now() - t, result: v };
  } catch (e) {
    return { ms: Date.now() - t, error: String(e.message ?? e) };
  }
}

let h = newHost("1");
out.install = (await boot(h)).report;
const tilde = (p) => "~/" + p.slice(homedir().length + 1);

// 1. IPC basics (connect/write/read with explicit timeouts) against the echo server.
out.echo_200B = await cmd(h, "ipc", { op: "echo", path: tilde(echoSock), bytes: 200, rounds: 200 });
out.echo_16KiB = await cmd(h, "ipc", { op: "echo", path: tilde(echoSock), bytes: 16384, rounds: 50 });
out.sink_256KiB = await cmd(h, "ipc", { op: "sink", path: tilde(echoSock), bytes: 262144, rounds: 5 });
out.sink_1MiB = await cmd(h, "ipc", { op: "sink", path: tilde(echoSock), bytes: 1048576, rounds: 5 });
out.echo_abs_path = await cmd(h, "ipc", { op: "echo", path: echoSock, bytes: 200, rounds: 20 });
out.alias_symlink = await cmd(h, "ipc", { op: "echo", path: tilde(aliasSock), bytes: 200, rounds: 20 });
out.connect_missing = await cmd(h, "ipc", { op: "echo", path: "~/.cache/gleisdreieck/run/spike-none.sock" });
out.connect_ungranted = await cmd(h, "ipc", { op: "echo", path: "/tmp/gd-v3-wp19-other.sock" });
out.empty_read = await cmd(h, "ipc", { op: "empty-read", path: tilde(echoSock), close_after_ms: 150 });

// 2. process.start of a detaching launcher from a timer, polled with wait(0) (U-37), then the daemon's survival.
out.launch_cmd = await cmd(h, "launch", { sock: tilde(daemonSock) });
let st;
for (let i = 0; i < 60; i++) {
  await sleep(250);
  st = await cmd(h, "status");
  if (st.result?.launch) break;
}
out.launch = st;
const polls = st.result?.launch?.polls ?? [];
const line = polls.map((p) => p.stdout).filter(Boolean).join("");
let launched = {};
try { launched = JSON.parse(line.trim().split("\n").pop()); } catch {}
const dpid = launched.pid;
out.daemon_ps_after_launch = dpid ? ps(dpid) : null;
out.daemon_sid_pgid = dpid ? sidPgid(dpid) : null;
await sleep(500);
out.daemon_alive_after_launcher_group_kill = dpid ? alive(dpid) : null;
out.echo_daemon_1 = await cmd(h, "ipc", { op: "echo", path: tilde(daemonSock), bytes: 200, rounds: 20 });

// 3. Window close: close_project (the host's window-close path: project_closed/forget_client + process kill),
//    then reopen.
out.close_project = await h.invoke("close_project", {}).then(() => "ok", (e) => String(e.message));
await sleep(1000);
out.daemon_alive_after_close_project = dpid ? alive(dpid) : null;
out.reopen = await h.openProject(ws).then(() => "ok", (e) => String(e.message));
out.echo_daemon_after_reopen = await cmd(h, "ipc", { op: "echo", path: tilde(daemonSock), bytes: 200, rounds: 20 });

// 4. Trap tests (H19): a write that blocks until the call deadline, an echo of one 256 KiB write (both sides block:
//    the peer cannot send its echo while the plugin is still writing), and a read whose timeout exceeds the budget.
//    A healthy call in between resets the host's crash counter; the restart backoff after crash 1 is 1 s.
const afterTrap = async (key) => { await sleep(1500); out[key] = await cmd(h, "status"); };
out.write_block = await cmd(h, "ipc", { op: "write-block", path: tilde(echoSock), chunk: 4096, max_bytes: 64 << 20 }, 60000);
await afterTrap("status_after_write_block");
out.echo_256KiB_one_write = await cmd(h, "ipc", { op: "echo", path: tilde(echoSock), bytes: 262144, rounds: 1 }, 60000);
await afterTrap("status_after_echo_deadlock");
out.read_past_deadline = await cmd(h, "ipc", { op: "read-past-deadline", path: tilde(echoSock), timeout_ms: 60000 }, 60000);
await afterTrap("status_after_read_trap");
out.echo_after_traps = await cmd(h, "ipc", { op: "echo", path: tilde(echoSock), bytes: 200, rounds: 20 });
out.trap_log = h.stderr.filter((l) => /trap|crash|deadline|Failed|failed|restart|write-block/i.test(l) && l.includes(ID)).slice(0, 60);

// 5. Idle reclaim (5 min without calls): the instance is dropped; the daemon must survive; the next call reconnects.
const tIdle = Date.now();
await sleep(idleMs);
out.idle_ms = Date.now() - tIdle;
out.daemon_alive_after_idle = dpid ? alive(dpid) : null;
out.status_after_idle = await cmd(h, "status");
out.echo_daemon_after_idle = await cmd(h, "ipc", { op: "echo", path: tilde(daemonSock), bytes: 200, rounds: 20 });
out.idle_log = h.stderr.filter((l) => /idle|reclaim|activate #/i.test(l)).slice(-20);

// 6. IDE exit: the whole openidea-server stops; the daemon must survive; a new server reconnects.
await h.stop();
await sleep(1000);
out.daemon_alive_after_server_exit = dpid ? alive(dpid) : null;
h = newHost("2");
await boot(h);
out.echo_daemon_after_server_restart = await cmd(h, "ipc", { op: "echo", path: tilde(daemonSock), bytes: 200, rounds: 20 });
out.status_after_server_restart = await cmd(h, "status");
await h.stop();

// Cleanup.
if (dpid && alive(dpid)) process.kill(dpid, "SIGTERM");
try { process.kill(-echo.pid, "SIGTERM"); } catch { try { echo.kill(); } catch {} }
for (const s of [echoSock, aliasSock, daemonSock]) if (present(s)) unlinkSync(s);
out.finished = new Date().toISOString();
console.log(JSON.stringify(out, null, 1));
