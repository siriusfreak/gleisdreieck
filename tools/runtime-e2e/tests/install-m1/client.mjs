// Tiny client for tools/runtime-e2e/bin/host-daemon.mjs (scripts/runtime/host-start.sh).
export class Daemon {
  constructor(port) { this.base = `http://127.0.0.1:${port}`; this.req = 70000; }
  async post(path, body) {
    const r = await fetch(this.base + path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body ?? {}) });
    return r.json();
  }
  async get(path) { return (await fetch(this.base + path)).json(); }
  async call(cmd, args = {}) {
    const a = await this.post("/invoke", { cmd, args });
    if (!a.ok) { const e = new Error(`${cmd}: ${JSON.stringify(a.error)}`); e.ide = a.error; throw e; }
    return a.data;
  }
  async tryCall(cmd, args = {}) { try { return { ok: true, data: await this.call(cmd, args) }; } catch (e) { return { ok: false, error: e.ide ?? String(e) }; } }
  nextReq() { return this.req++; }
  async events(since = 0) { return this.get(`/events?since=${since}`); }
  async log(grep = "gleisdreieck", since = 0) { return this.get(`/log?since=${since}&grep=${encodeURIComponent(grep)}`); }
  async wait(o) { return this.post("/wait", o); }
}
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
// offset ↔ {line,col} (UTF-16 = JS string indices)
export function posOf(text, offset) { const pre = text.slice(0, offset); const line = pre.split("\n").length - 1; return { line, col: offset - (pre.lastIndexOf("\n") + 1) }; }
export function find(text, needle, delta = 0, nth = 0) { let i = -1; for (let k = 0; k <= nth; k++) { i = text.indexOf(needle, i + 1); if (i < 0) throw new Error(`not found: ${needle}`); } return posOf(text, i + delta); }
