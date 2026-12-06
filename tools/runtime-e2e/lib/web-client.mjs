// A second client of `openidea-server --web` next to the browser tab: the same WebSocket protocol
// the web frontend speaks (crates/ide-host/src/web_server/mod.rs: hello → ready, invoke → response,
// channel, event). Use a window label other than "main": a second "main" supersedes the tab.

export class WebClient {
  /** @param {{url: string, token?: string|null, window?: string}} o  url: http://127.0.0.1:<port>/ */
  constructor(o) {
    this.o = { window: "harness", ...o };
    this.nextId = 1;
    this.pending = new Map();
    this.events = [];
  }

  async connect(timeoutMs = 15_000) {
    const u = new URL("api/ws", this.o.url.endsWith("/") ? this.o.url : this.o.url + "/");
    u.protocol = u.protocol === "https:" ? "wss:" : "ws:";
    if (this.o.token) u.searchParams.set("token", this.o.token);
    this.ws = new WebSocket(u);
    await new Promise((resolve, reject) => {
      const t = setTimeout(() => reject(new Error(`no 'ready' from ${u.origin} within ${timeoutMs} ms`)), timeoutMs);
      this.ws.addEventListener("error", (e) => reject(new Error(`websocket: ${e.message ?? "error"}`)), { once: true });
      this.ws.addEventListener("open", () => this.ws.send(JSON.stringify({ type: "hello", window: this.o.window })));
      this.ws.addEventListener("message", (m) => {
        const msg = JSON.parse(String(m.data));
        if (msg.type === "ready") {
          clearTimeout(t);
          this.ready = msg;
          resolve(msg);
        } else if (msg.type === "response") {
          const p = this.pending.get(msg.id);
          if (!p) return;
          this.pending.delete(msg.id);
          if (msg.ok) p.resolve(msg.data ?? null);
          else p.reject(Object.assign(new Error(msg.error?.message ?? JSON.stringify(msg.error)), { ide: msg.error }));
        } else {
          this.events.push({ ...msg, at: Date.now() });
        }
      });
    });
    return this.ready;
  }

  invoke(cmd, args = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ type: "invoke", id, cmd, args }));
    });
  }

  close() {
    this.ws?.close();
  }
}
