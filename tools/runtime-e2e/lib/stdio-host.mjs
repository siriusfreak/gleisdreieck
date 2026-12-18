// Headless driver for the REAL OpenIDEA plugin host: `openidea-server --stdio`.
//
// Why: in v0.1.58-nightly.20261205 web mode (`openidea-server --web`) starts NO plugin host
// (`plugin_list` is stubbed to `[]`, every other plugin_* command answers "the plugin host has shut
// down"). The stdio mode is what the desktop app uses for remote development; it runs the desktop's
// code plugins next to the project (ide-host/src/plugins/remote_host.rs). This module plays the
// desktop's part of that protocol:
//
//   JSON-RPC 2.0 with `Content-Length` framing over the server's stdio (ide-host/src/rpc.rs)
//   → initialize {version: 4}
//   → invoke {window, cmd: "open_project", args: {path}}
//   → invoke {window, cmd: "plugin_sync_packages", args: {packages:[{id,digest,granted,enabled}], files:{id:[{path,data(base64)}]}}}
//      (the server installs the package with `install_from_dir` — the same validation as
//       Settings › Plugins › Install Plugin from Disk: manifest, contributions, SVG sanitiser,
//       component linking against the host's WIT — and records `granted` as the user's consent)
//   → invoke {window, cmd: <any project-host command>, args}
//   ← notifications: `event` (IdeEvent), `channel` (streamed values), `plugin` (PluginEvent)
//   ← requests:      `plugin_secret`, `plugin_secret_write`, `plugin_auth` (answered with null / error)
//
// Plugin `log` calls go to the server's stderr through `tracing` (`plugin=<id>` field); this class
// keeps all stderr lines in `this.stderr` and mirrors them to `logFile`.

import { spawn } from "node:child_process";
import { createWriteStream, mkdirSync } from "node:fs";
import { dirname } from "node:path";
import { pluginLanguages, readPackage } from "./package.mjs";

export { pluginLanguages, readPackage } from "./package.mjs";

// `ide_host::rpc::PROTOCOL_VERSION` of the server: 5 for OpenIDEA 0.1.61, 4 for the 0.1.58 nightly.
export const PROTOCOL_VERSION = Number(process.env.GD_RPC_PROTOCOL || 5);
export const WINDOW = "main";

export class StdioHost {
  /**
   * @param {object} o
   * @param {string} o.server   openidea-server binary
   * @param {string} o.home     OPENIDEA_SERVER_HOME (config/, data/; plugins go to data/remote-plugins)
   * @param {string} [o.logFile] stderr mirror
   * @param {string} [o.trustedRoot] OPENIDEA_TRUSTED_ROOT (project trust is required for plugins to act)
   * @param {string} [o.logFilter] OPENIDEA_LOG (default "info")
   * @param {Record<string,string>} [o.env]
   */
  constructor(o) {
    this.o = o;
    this.nextId = 1;
    this.pending = new Map();
    this.nextChannel = 1;
    this.channels = new Map();
    this.events = []; // {method, params, at}
    this.stderr = [];
    this.listeners = new Set();
    this.buf = Buffer.alloc(0);
  }

  start() {
    mkdirSync(this.o.home, { recursive: true });
    if (this.o.logFile) mkdirSync(dirname(this.o.logFile), { recursive: true });
    const env = {
      ...process.env,
      OPENIDEA_SERVER_HOME: this.o.home,
      OPENIDEA_LOG: this.o.logFilter ?? process.env.OPENIDEA_LOG ?? "info",
      ...(this.o.trustedRoot ? { OPENIDEA_TRUSTED_ROOT: this.o.trustedRoot } : {}),
      ...(this.o.env ?? {}),
    };
    this.proc = spawn(this.o.server, ["--stdio"], { env, stdio: ["pipe", "pipe", "pipe"] });
    const log = this.o.logFile ? createWriteStream(this.o.logFile, { flags: "a" }) : null;
    let partial = "";
    this.proc.stderr.on("data", (d) => {
      log?.write(d);
      partial += d.toString("utf8");
      const lines = partial.split("\n");
      partial = lines.pop();
      // eslint-disable-next-line no-control-regex
      for (const l of lines) this.stderr.push(l.replace(/\x1b\[[0-9;]*m/g, ""));
    });
    this.proc.stdout.on("data", (d) => this.#onData(d));
    this.exited = new Promise((resolve) =>
      this.proc.on("exit", (code, signal) => {
        for (const { reject } of this.pending.values()) reject(new Error(`openidea-server exited (${code ?? signal})`));
        this.pending.clear();
        resolve({ code, signal });
      }),
    );
    return this;
  }

  #send(msg) {
    const body = Buffer.from(JSON.stringify(msg), "utf8");
    this.proc.stdin.write(`Content-Length: ${body.length}\r\n\r\n`);
    this.proc.stdin.write(body);
  }

  #onData(chunk) {
    this.buf = Buffer.concat([this.buf, chunk]);
    for (;;) {
      const headerEnd = this.buf.indexOf("\r\n\r\n");
      if (headerEnd < 0) return;
      const header = this.buf.subarray(0, headerEnd).toString("ascii");
      const m = /Content-Length:\s*(\d+)/i.exec(header);
      if (!m) throw new Error(`bad frame header: ${header}`);
      const len = Number(m[1]);
      if (this.buf.length < headerEnd + 4 + len) return;
      const body = this.buf.subarray(headerEnd + 4, headerEnd + 4 + len).toString("utf8");
      this.buf = this.buf.subarray(headerEnd + 4 + len);
      this.#onMessage(JSON.parse(body));
    }
  }

  #onMessage(msg) {
    if (msg.id !== undefined && (msg.result !== undefined || msg.error !== undefined) && msg.method === undefined) {
      const p = this.pending.get(msg.id);
      if (!p) return;
      this.pending.delete(msg.id);
      if (msg.error) p.reject(Object.assign(new Error(msg.error.message ?? JSON.stringify(msg.error)), { rpc: msg.error }));
      else p.resolve(msg.result);
      return;
    }
    if (msg.method && msg.id !== undefined) {
      // Server → client request (plugin_secret, plugin_auth, …): no desktop here.
      const result = msg.method === "plugin_secret" ? null : undefined;
      if (result === undefined) this.#send({ jsonrpc: "2.0", id: msg.id, error: { code: -32601, message: `harness: ${msg.method} unsupported` } });
      else this.#send({ jsonrpc: "2.0", id: msg.id, result });
      this.events.push({ method: `request:${msg.method}`, params: msg.params, at: Date.now() });
      return;
    }
    if (msg.method === "channel") {
      const cb = this.channels.get(msg.params?.id);
      cb?.(msg.params?.data);
    }
    const ev = { method: msg.method, params: msg.params, at: Date.now() };
    this.events.push(ev);
    for (const l of this.listeners) l(ev);
  }

  request(method, params) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.#send({ jsonrpc: "2.0", id, method, params });
    });
  }

  /** A streaming argument (`{ "$channel": id }`); `onData` gets each value. */
  channel(onData) {
    const id = this.nextChannel++;
    this.channels.set(id, onData);
    return { $channel: id };
  }

  invoke(cmd, args = {}, window = WINDOW) {
    return this.request("invoke", { window, cmd, args });
  }

  initialize() {
    return this.request("initialize", { version: PROTOCOL_VERSION });
  }

  openProject(path) {
    return this.invoke("open_project", { path });
  }

  /** Installs (or re-installs) a plugin package directory with the given grants. */
  async syncPackage(dir, { granted = [], enabled = true, include } = {}) {
    const pkg = readPackage(dir, include);
    const packages = [{ id: pkg.id, digest: pkg.digest, granted, enabled }];
    const files = { [pkg.id]: pkg.files.map((f) => ({ path: f.rel, data: f.data.toString("base64") })) };
    return { id: pkg.id, digest: pkg.digest, report: await this.invoke("plugin_sync_packages", { packages, files }) };
  }

  /**
   * Registers the package's `[[contributes.languages]]` with the server's language registry
   * (`plugin_sync_languages`, what the desktop sends next to the packages). Without it the
   * server maps BUILD.bazel to `plaintext` and no `starlark` provider is ever asked.
   */
  syncLanguages(dir, grantedPrograms = []) {
    return this.invoke("plugin_sync_languages", { languages: pluginLanguages(dir, grantedPrograms) });
  }

  /**
   * Runs a plugin command (`plugin_run_command`). The promise settles when the command returns —
   * after any prompt it opens was answered (`answerPrompt`), so don't await it before answering.
   */
  runCommand(pluginId, commandId, { arg = null, editor = null, paths = null } = {}) {
    return this.invoke("plugin_run_command", { pluginId, commandId, arg, editor, paths, settingsScope: null, commandChain: null, request: null });
  }

  /** The next `promptRequested` plugin event (quick pick / input box) after event index `since`. */
  async nextPrompt(since = 0, timeoutMs = 30_000) {
    const ev = await this.waitEvent((e) => this.events.indexOf(e) >= since && e.method === "plugin" && e.params?.event?.type === "promptRequested", timeoutMs);
    return ev.params.event; // {pluginId, promptId, prompt: {kind, title, items:[{key,label}], …}}
  }

  /** Answers a prompt like the window would: `answer` = item keys (quick pick) or [text] (input); null cancels. */
  answerPrompt(promptId, answer) {
    return this.invoke("plugin_answer_prompt", { promptId, answer });
  }

  /** Latest full text of a plugin output channel (e.g. "Bazel", "Bazel Build"), or "". */
  outputChannel(channel) {
    for (let i = this.events.length - 1; i >= 0; i--) {
      const ev = this.events[i].params?.event;
      if (this.events[i].method === "plugin" && ev?.type === "outputChanged" && ev.channel === channel) return ev.text ?? "";
    }
    return "";
  }

  /** Plugin notifications so far ({level, title, body, actions}). */
  notifications() {
    return this.events.filter((e) => e.method === "plugin" && e.params?.event?.type === "notification").map((e) => e.params.event);
  }

  /** Removes every installed package (the desktop's "sync with none"). */
  unsyncAll() {
    return this.invoke("plugin_sync_packages", { packages: [], files: null });
  }

  /** Waits until `pred(event)` holds for a new or already received event. */
  waitEvent(pred, timeoutMs = 30_000) {
    const hit = this.events.find(pred);
    if (hit) return Promise.resolve(hit);
    return new Promise((resolve, reject) => {
      const t = setTimeout(() => {
        this.listeners.delete(l);
        reject(new Error("waitEvent timeout"));
      }, timeoutMs);
      const l = (ev) => {
        if (pred(ev)) {
          clearTimeout(t);
          this.listeners.delete(l);
          resolve(ev);
        }
      };
      this.listeners.add(l);
    });
  }

  /** stderr lines that mention the plugin id (tracing `plugin=<id>` and host warnings). */
  pluginLog(id) {
    return this.stderr.filter((l) => l.includes(id));
  }

  async stop() {
    if (!this.proc || this.proc.exitCode !== null) return;
    this.proc.stdin.end();
    const t = setTimeout(() => this.proc.kill("SIGTERM"), 5000);
    const t2 = setTimeout(() => this.proc.kill("SIGKILL"), 15000);
    await this.exited;
    clearTimeout(t);
    clearTimeout(t2);
  }
}

