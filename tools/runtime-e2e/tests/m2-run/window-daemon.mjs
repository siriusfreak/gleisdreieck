#!/usr/bin/env node
// window-daemon.mjs --workspace <ws> --port <http-port> --home <home> --plugin <dir> --server <bin> [--grants …]
//
// host-daemon.mjs (same JSON API: /health /invoke /result /events /wait /log /resync /stop) plus the
// part of the desktop WINDOW that runs plugin run configurations, so run/test/debug can be tested headlessly:
//
//   plugin event windowRequest {kind:"run", operation, config, debug}  (what `start_run` emits)
//     → run_start(config, onOutput) like `run.pluginStart` (src/features/run/index.ts)
//     → test configs with params.framework == "plugin": output lines → plugin_parse_test_results(config.id, chunk)
//       in ≤ 16000-char sequential batches (src/features/run/testing/plugin.ts PluginTestOutput)
//     → `__pluginJavaDebug` configs (debug): the first "Listening for transport dt_socket at address: N" is
//       recorded as the attach port, once per run (src/features/run/javaDebug.ts debugPluginJava)
//     → IdeEvent runExited → plugin_finish_operation(operation, code, false); plugin_answer_command(requestId)
//
//   GET  /runs                      [{n, runId, configId, name, isTest, debug, code, lines, testEvents}]
//   GET  /run?n=                    full record: config, output text, test events, attachPorts
//   POST /start {config, debug?}    start a run configuration as the user would (Run/Debug from the chooser)
//   POST /tree {n}                  the test tree of run n (rebuilt from the plugin's test events)
import { createServer } from "node:http";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { StdioHost } from "../../lib/stdio-host.mjs";
import { readManifest } from "../../lib/package.mjs";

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

// ---------------- window emulation: runs ----------------
const runs = []; // records
const byRunId = new Map();
const JDWP = /Listening for transport dt_socket at address:\s*(?:[\w.[\]:-]*:)?(\d+)\s*$/;

function javaDebugOf(config) {
  const raw = config.params?.__pluginJavaDebug;
  if (!raw) return null;
  try {
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

async function startRun(config, { operation = null, requestId = "", debug = false, origin = "user" } = {}) {
  const rec = {
    n: runs.length,
    origin,
    operation,
    requestId,
    debug,
    config,
    runId: null,
    startError: null,
    output: [],
    partial: "",
    lines: [],
    testEvents: [],
    parseCalls: 0,
    parseErrors: [],
    parseNull: 0,
    attachPorts: [],
    code: undefined,
    startedAt: Date.now(),
    exitedAt: null,
    finishAnswer: null,
  };
  runs.push(rec);
  const pluginTests = config.isTest && config.params?.framework === "plugin";
  const javaDebug = debug ? javaDebugOf(config) : null;
  rec.javaDebug = javaDebug;
  let buffer = "";
  let chain = Promise.resolve();
  let scheduled = null;
  const flush = () => {
    scheduled = null;
    while (buffer.length) {
      const chunk = buffer.slice(0, 16000);
      buffer = buffer.slice(chunk.length);
      chain = chain.then(async () => {
        rec.parseCalls++;
        try {
          const evs = await host.invoke("plugin_parse_test_results", { config: config.id, chunk });
          if (evs === null) rec.parseNull++;
          else rec.testEvents.push(...evs);
        } catch (e) {
          rec.parseErrors.push(e.rpc ?? { message: e.message });
        }
      });
    }
  };
  const onLine = (line) => {
    rec.lines.push(line);
    if (javaDebug) {
      const m = JDWP.exec(line.trim());
      if (m && rec.attachPorts.length === 0) rec.attachPorts.push(Number(m[1]));
      else if (m) rec.extraBanners = (rec.extraBanners ?? 0) + 1;
    }
    if (pluginTests) {
      buffer += `${line}\n`;
      if (!scheduled) scheduled = setTimeout(flush, 50);
    }
  };
  rec.flushAll = async () => {
    if (rec.partial) {
      onLine(rec.partial);
      rec.partial = "";
    }
    if (scheduled) clearTimeout(scheduled);
    flush();
    await chain;
  };
  const ch = host.channel((data) => {
    if (!data || typeof data.text !== "string") return;
    rec.output.push(data);
    if (data.kind === "system") return;
    const text = rec.partial + data.text.replace(/\r\n/g, "\n");
    const parts = text.split("\n");
    rec.partial = parts.pop();
    for (const l of parts) onLine(l);
  });
  try {
    const info = await host.invoke("run_start", { config, onOutput: ch, request: 900000 + rec.n });
    rec.runId = info.id;
    rec.info = info;
    byRunId.set(String(info.id), rec);
  } catch (e) {
    rec.startError = e.rpc ?? { message: e.message };
    if (operation) await host.invoke("plugin_finish_operation", { id: operation, status: null, stopped: false }).catch(() => {});
    if (requestId) await host.invoke("plugin_answer_command", { requestId, answer: { kind: "failed", value: String(e.message) } }).catch(() => {});
    return rec;
  }
  if (requestId) await host.invoke("plugin_answer_command", { requestId, answer: { kind: "value", value: null } }).catch(() => {});
  return rec;
}

host.listeners.add((ev) => {
  const pe = ev.method === "plugin" ? ev.params?.event : null;
  if (pe?.type === "windowRequest" && pe.request?.kind === "run") {
    void startRun(pe.request.config, { operation: pe.request.operation, requestId: pe.requestId, debug: pe.request.debug, origin: "plugin" });
    return;
  }
  const ie = ev.method === "event" ? ev.params?.event : null;
  if (ie?.type === "runExited") {
    const rec = byRunId.get(String(ie.run));
    if (!rec) return;
    rec.code = ie.code;
    rec.exitedAt = Date.now();
    void (async () => {
      await new Promise((r) => setTimeout(r, 300)); // late output chunks
      await rec.flushAll();
      if (rec.operation) {
        try {
          rec.finishAnswer = await host.invoke("plugin_finish_operation", { id: rec.operation, status: ie.code, stopped: false });
        } catch (e) {
          rec.finishAnswer = { error: e.rpc ?? e.message };
        }
      }
      rec.done = true;
    })();
  }
});

function summary(r) {
  return {
    n: r.n,
    origin: r.origin,
    runId: r.runId,
    configId: r.config.id,
    name: r.config.name,
    isTest: r.config.isTest,
    framework: r.config.params?.framework ?? null,
    debug: r.debug,
    code: r.code,
    done: !!r.done,
    startError: r.startError,
    lines: r.lines.length,
    testEvents: r.testEvents.length,
    parseCalls: r.parseCalls,
    parseNull: r.parseNull,
    parseErrors: r.parseErrors.length,
    attachPorts: r.attachPorts,
  };
}

/** Test tree like PluginTestEvents.map: display-name paths and results. */
function tree(r) {
  const paths = new Map();
  const nodes = new Map(); // key(path) → {path, id, status, location, messages}
  const out = [];
  for (const e of r.testEvents) {
    if (e.type === "suiteStarted" || e.type === "testStarted") {
      const path = [...(e.parent ? paths.get(e.parent) ?? ["<unknown parent " + e.parent + ">"] : []), e.name];
      paths.set(e.id, path);
      const k = JSON.stringify(path);
      if (!nodes.has(k)) {
        const n = { path, id: e.id, kind: e.type === "suiteStarted" ? "suite" : "test", status: null, location: e.location ?? null };
        nodes.set(k, n);
        out.push(n);
      }
      continue;
    }
    const path = paths.get(e.id);
    if (!path) {
      out.push({ orphan: e });
      continue;
    }
    const n = nodes.get(JSON.stringify(path));
    if (e.type === "passed" || e.type === "failed" || e.type === "skipped" || e.type === "suiteFinished" || e.type === "testFinished") {
      n.status = e.type;
      if (e.message) n.message = e.message;
      if (e.durationMs != null) n.durationMs = e.durationMs;
      if (e.location) n.location = e.location;
    }
  }
  return out;
}

// ---------------- HTTP ----------------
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
    if (req.method === "GET" && url.pathname === "/health") return send(200, { ok: true, version, workspace, plugin: pluginDir, install });
    if (req.method === "POST" && url.pathname === "/invoke") {
      const b = await readBody(req);
      if (b.async) {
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
    if (req.method === "GET" && url.pathname === "/runs") return send(200, { ok: true, runs: runs.map(summary) });
    if (req.method === "GET" && url.pathname === "/run") {
      const r = runs[Number(url.searchParams.get("n"))];
      if (!r) return send(200, { ok: false, error: { message: "no such run" } });
      const { flushAll, partial, ...rest } = r;
      return send(200, { ok: true, run: { ...rest, text: r.lines.join("\n"), tree: tree(r) } });
    }
    if (req.method === "POST" && url.pathname === "/start") {
      const b = await readBody(req);
      const r = await startRun(b.config, { debug: !!b.debug, origin: "user" });
      return send(200, { ok: !r.startError, run: summary(r) });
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
  console.error(`window daemon on http://127.0.0.1:${port}/`);
});
