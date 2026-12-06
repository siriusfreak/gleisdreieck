#!/usr/bin/env node
// host-daemon.mjs --workspace <ws> --port <http-port> --home <home> [--plugin <dir>]
//                 [--grants all|required|none|<cap,cap,…>] [--server <openidea-server>]
//
// Runs the REAL code-plugin host of the OpenIDEA nightly (`openidea-server --stdio`, see
// lib/stdio-host.mjs), plays the desktop's part (open the project, sync the plugin's languages and
// package with the given grants) and serves a small JSON API on 127.0.0.1:<port> so shell scripts
// and tests can drive it while it stays up:
//
//   GET  /health                         {ok, version, workspace, plugin, install}
//   POST /invoke  {cmd, args, window?}   {ok, data} | {ok:false, error}   (any project-host command)
//   POST /invoke  {cmd, args, async:true} {ok, pending:id} → GET /result?id=  (commands that open a prompt)
//   GET  /events?since=N                 {next, events:[{i, method, params, at}]}
//   POST /wait    {method?, type?, contains?, since?, timeoutMs?}  {ok, event}
//   GET  /log?since=N&grep=RE            {next, lines}   (server stderr; plugin logs carry plugin=<id>)
//   POST /resync  {grants?}              re-reads the plugin dir (after scripts/build-plugin.sh) and syncs it again
//   POST /stop                           stops the server and exits
//
// docs/runtime-harness.md has the commands; scripts/runtime/host-start.sh starts this in the background.
import { createServer } from "node:http";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { StdioHost } from "../lib/stdio-host.mjs";
import { readManifest } from "../lib/package.mjs";

const argv = process.argv.slice(2);
const opt = (name, dflt) => {
  const i = argv.indexOf(`--${name}`);
  return i >= 0 ? argv[i + 1] : dflt;
};
const workspace = opt("workspace");
const port = Number(opt("port"));
const home = opt("home");
const pluginDir = opt("plugin");
const server = opt("server");
const grantsArg = opt("grants", "all");
if (!workspace || !port || !home || !pluginDir || !server) {
  console.error("usage: host-daemon.mjs --workspace <ws> --port <port> --home <home> --plugin <dir> --server <bin> [--grants …]");
  process.exit(2);
}

/** `all`: required + optional of the manifest (a user who clicked every Grant); `required`; `none`; or a list. */
function resolveGrants(spec) {
  const caps = readManifest(pluginDir).capabilities ?? {};
  const required = caps.required ?? [];
  if (spec === "all") return [...required, ...(caps.optional ?? [])];
  if (spec === "required") return required;
  if (spec === "none") return [];
  return [...new Set([...required, ...spec.split(",").map((s) => s.trim()).filter(Boolean)])];
}

const host = new StdioHost({ server, home, logFile: join(home, "server.log"), trustedRoot: workspace }).start();
let install = null;
let nextAsync = 1;
const asyncResults = new Map();
let version = null;

async function syncPlugin(spec) {
  const granted = resolveGrants(spec);
  const languages = await host.syncLanguages(pluginDir);
  const pkg = await host.syncPackage(pluginDir, { granted });
  install = { granted, languages, package: pkg.report, digest: pkg.digest };
  return install;
}

const readBody = (req) =>
  new Promise((resolve, reject) => {
    let s = "";
    req.on("data", (d) => (s += d));
    req.on("end", () => {
      try {
        resolve(s ? JSON.parse(s) : {});
      } catch (e) {
        reject(e);
      }
    });
  });

const matches = (ev, q) =>
  (!q.method || ev.method === q.method) &&
  (!q.type || ev.params?.event?.type === q.type) &&
  (!q.contains || JSON.stringify(ev.params ?? null).includes(q.contains));

const http = createServer(async (req, res) => {
  const url = new URL(req.url, "http://x");
  const send = (code, obj) => {
    res.writeHead(code, { "content-type": "application/json" });
    res.end(JSON.stringify(obj));
  };
  try {
    if (req.method === "GET" && url.pathname === "/health") {
      return send(200, { ok: true, version, workspace, plugin: pluginDir, install });
    }
    if (req.method === "POST" && url.pathname === "/invoke") {
      const b = await readBody(req);
      if (b.async) {
        // Commands that wait for the user (a plugin prompt) return at once: poll GET /result?id=.
        const id = nextAsync++;
        asyncResults.set(id, { done: false });
        host.invoke(b.cmd, b.args ?? {}, b.window).then(
          (data) => asyncResults.set(id, { done: true, ok: true, data }),
          (e) => asyncResults.set(id, { done: true, ok: false, error: e.rpc ?? { message: e.message } }),
        );
        return send(200, { ok: true, pending: id });
      }
      try {
        return send(200, { ok: true, data: await host.invoke(b.cmd, b.args ?? {}, b.window) });
      } catch (e) {
        return send(200, { ok: false, error: e.rpc ?? { message: e.message } });
      }
    }
    if (req.method === "GET" && url.pathname === "/result") {
      const r = asyncResults.get(Number(url.searchParams.get("id")));
      return send(200, r ?? { ok: false, error: { message: "no such pending call" } });
    }
    if (req.method === "GET" && url.pathname === "/events") {
      const since = Number(url.searchParams.get("since") ?? 0);
      const events = host.events.slice(since).map((e, k) => ({ i: since + k, ...e }));
      return send(200, { next: host.events.length, events });
    }
    if (req.method === "POST" && url.pathname === "/wait") {
      const q = await readBody(req);
      const since = q.since ?? 0;
      const hit = host.events.slice(since).find((e) => matches(e, q));
      if (hit) return send(200, { ok: true, event: hit });
      try {
        const ev = await host.waitEvent((e) => matches(e, q) && host.events.indexOf(e) >= since, q.timeoutMs ?? 30_000);
        return send(200, { ok: true, event: ev });
      } catch (e) {
        return send(200, { ok: false, error: { message: e.message } });
      }
    }
    if (req.method === "GET" && url.pathname === "/log") {
      const since = Number(url.searchParams.get("since") ?? 0);
      const re = url.searchParams.get("grep") ? new RegExp(url.searchParams.get("grep")) : null;
      const lines = host.stderr.slice(since).filter((l) => !re || re.test(l));
      return send(200, { next: host.stderr.length, lines });
    }
    if (req.method === "POST" && url.pathname === "/resync") {
      const b = await readBody(req);
      return send(200, { ok: true, install: await syncPlugin(b.grants ?? grantsArg) });
    }
    if (req.method === "POST" && url.pathname === "/stop") {
      send(200, { ok: true });
      await shutdown(0);
      return;
    }
    send(404, { ok: false, error: { message: `no route ${req.method} ${url.pathname}` } });
  } catch (e) {
    send(500, { ok: false, error: { message: String(e?.stack ?? e) } });
  }
});

let stopping = false;
async function shutdown(code) {
  if (stopping) return;
  stopping = true;
  http.close();
  await host.stop().catch(() => {});
  process.exit(code);
}
process.on("SIGTERM", () => shutdown(0));
process.on("SIGINT", () => shutdown(0));
host.exited.then(({ code, signal }) => {
  if (!stopping) {
    console.error(`openidea-server exited (${code ?? signal})`);
    process.exit(1);
  }
});

try {
  version = await host.initialize();
  await host.openProject(workspace);
  const r = await syncPlugin(grantsArg);
  console.error(`plugin sync: ${JSON.stringify(r.package)} languages: ${JSON.stringify(r.languages)}`);
} catch (e) {
  console.error(`host start failed: ${e.message}`);
  await shutdown(1);
}
http.listen(port, "127.0.0.1", () => {
  writeFileSync(join(home, "host.json"), JSON.stringify({ port, pid: process.pid, workspace }) + "\n");
  console.error(`host daemon on http://127.0.0.1:${port}/`);
});
