// HTTP client of window-daemon.mjs for the M2 run/test checks (docs/reports/runtime-m2-run.md).
export const PLUGIN = "gleisdreieck.bazel";

export class Client {
  constructor(port) {
    this.base = `http://127.0.0.1:${port}`;
  }
  async #post(path, body) {
    const r = await fetch(this.base + path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body ?? {}) });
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
  async result(id, timeoutMs = 600_000) {
    const end = Date.now() + timeoutMs;
    for (;;) {
      const r = await this.#get(`/result?id=${id}`);
      if (r.done) return r;
      if (Date.now() > end) throw new Error("result timeout");
      await sleep(250);
    }
  }
  async eventsSince(since) {
    return this.#get(`/events?since=${since}`);
  }
  async next() {
    return (await this.#get(`/events?since=999999999`)).next;
  }
  async wait(q) {
    const r = await this.#post("/wait", q);
    if (!r.ok) throw new Error(`wait ${JSON.stringify(q)}: ${r.error?.message}`);
    return r.event;
  }
  async log(since = 0, grep = "") {
    return this.#get(`/log?since=${since}&grep=${encodeURIComponent(grep)}`);
  }
  async runs() {
    return (await this.#get("/runs")).runs;
  }
  async run(n) {
    return (await this.#get(`/run?n=${n}`)).run;
  }
  async start(config, debug = false) {
    return this.#post("/start", { config, debug });
  }
  /** Waits until run n has exited and its parse/finish calls are done. */
  async runDone(n, timeoutMs = 900_000) {
    const end = Date.now() + timeoutMs;
    for (;;) {
      const rs = await this.runs();
      const r = rs[n];
      if (r && (r.done || r.startError)) return this.run(n);
      if (Date.now() > end) throw new Error(`run ${n} timeout`);
      await sleep(500);
    }
  }
  /** Waits for a new run (index ≥ count) to appear. */
  async newRun(count, timeoutMs = 120_000) {
    const end = Date.now() + timeoutMs;
    for (;;) {
      const rs = await this.runs();
      if (rs.length > count) return rs.length - 1;
      if (Date.now() > end) throw new Error("no new run");
      await sleep(250);
    }
  }
  runCommand(commandId, { arg = null, editor = null } = {}) {
    return this.invokeAsync("plugin_run_command", { pluginId: PLUGIN, commandId, arg, editor, paths: null, settingsScope: null, commandChain: null, request: null });
  }
  async prompt(since, timeoutMs = 60_000) {
    const ev = await this.wait({ method: "plugin", type: "promptRequested", since, timeoutMs });
    return ev.params.event;
  }
  answer(promptId, answer) {
    return this.invoke("plugin_answer_prompt", { promptId, answer });
  }
  async notificationsSince(since) {
    const { events } = await this.eventsSince(since);
    return events.filter((e) => e.params?.event?.type === "notification").map((e) => e.params.event);
  }
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Plain-text test tree for the report. */
export function renderTree(tree) {
  return tree
    .map((n) => (n.orphan ? `?? orphan ${JSON.stringify(n.orphan)}` : `${"  ".repeat(n.path.length - 1)}${n.kind === "suite" ? "▸" : "•"} ${n.path.at(-1)}  [${n.status ?? "—"}]${n.location ? `  @${n.location.path.split("/ws/")[1] ?? n.location.path}:${n.location.range.start.line + 1}` : ""}${n.message ? `  — ${String(n.message).split("\n")[0].slice(0, 100)}` : ""}`))
    .join("\n");
}
