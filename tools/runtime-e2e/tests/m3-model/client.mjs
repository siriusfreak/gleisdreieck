// Small client for a running host daemon (scripts/runtime/host-start.sh): M3 runtime checks.
// Usage from other scripts: import { Daemon } from "./client.mjs"; const d = new Daemon(9104);

export class Daemon {
  constructor(port) {
    this.base = `http://127.0.0.1:${port}`;
    this.req = 90_000;
  }
  async #post(path, body) {
    const r = await fetch(this.base + path, { method: "POST", body: JSON.stringify(body) });
    return r.json();
  }
  async #get(path) {
    return (await fetch(this.base + path)).json();
  }
  async invoke(cmd, args = {}) {
    const r = await this.#post("/invoke", { cmd, args });
    if (!r.ok) throw Object.assign(new Error(`${cmd}: ${JSON.stringify(r.error)}`), { rpc: r.error });
    return r.data;
  }
  async invokeAsync(cmd, args = {}) {
    return (await this.#post("/invoke", { cmd, args, async: true })).pending;
  }
  result(id) {
    return this.#get(`/result?id=${id}`);
  }
  async next() {
    return (await this.#get("/events?since=0")).next;
  }
  async events(since = 0) {
    return (await this.#get(`/events?since=${since}`)).events;
  }
  wait(q) {
    return this.#post("/wait", q);
  }
  async log(grep = "gleisdreieck") {
    return (await this.#get(`/log?grep=${encodeURIComponent(grep)}`)).lines;
  }
  goto(doc, line, col, kind = "definition") {
    return this.invoke("lsp_goto", { request: this.req++, doc, pos: { line, col }, kind });
  }
  hover(doc, line, col) {
    return this.invoke("lsp_hover", { request: this.req++, doc, pos: { line, col } });
  }
  open(path) {
    return this.invoke("doc_open", { path });
  }
  run(commandId, arg = null) {
    return this.invoke("plugin_run_command", {
      pluginId: "gleisdreieck.bazel",
      commandId,
      arg,
      editor: null,
      paths: null,
      settingsScope: null,
      commandChain: null,
      request: null,
    });
  }
  runAsync(commandId, arg = null) {
    return this.invokeAsync("plugin_run_command", {
      pluginId: "gleisdreieck.bazel",
      commandId,
      arg,
      editor: null,
      paths: null,
      settingsScope: null,
      commandChain: null,
      request: null,
    });
  }
  /** Plugin events of a type (notification, promptRequested, outputChanged, …) since an index. */
  async pluginEvents(type, since = 0) {
    return (await this.events(since)).filter((e) => e.method === "plugin" && e.params?.event?.type === type).map((e) => ({ i: e.i, ...e.params.event }));
  }
  /** IDE diagnostics events for a path since an index. */
  async diagnostics(path, since = 0) {
    return (await this.events(since))
      .filter((e) => e.method === "event" && e.params?.event?.type === "diagnostics" && (!path || e.params.event.path === path))
      .map((e) => ({ i: e.i, ...e.params.event }));
  }
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
