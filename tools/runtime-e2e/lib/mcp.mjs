// The IDE's built-in MCP server (Settings › Agents › MCP Server), the second driving channel.
// start.sh / host-start.sh enable it in <home>/config/settings.toml on a free port; the running
// server writes <home>/data/mcp/server.json {address, port, token, pid, version}. Transport:
// `POST http://<address>:<port>/mcp`, `Authorization: Bearer <token>`, the project in the
// `x-openidea-project` header, JSON-RPC 2.0 bodies (crates/ide-mcp/src/server.rs). The stdio
// bridge `OPENIDEA_SERVER_HOME=<home> openidea-server --mcp-stdio --project <ws>` speaks the same
// to MCP clients that want stdio.

import { readFileSync } from "node:fs";
import { join } from "node:path";

export function discovery(home) {
  return JSON.parse(readFileSync(join(home, "data", "mcp", "server.json"), "utf8"));
}

export class McpClient {
  /** @param {{home?: string, address?: string, port?: number, token?: string, project: string}} o */
  constructor(o) {
    const d = o.port ? o : discovery(o.home);
    this.url = `http://${d.address ?? "127.0.0.1"}:${d.port}/mcp`;
    this.token = d.token;
    this.project = o.project;
    this.nextId = 1;
    this.session = null;
  }

  async rpc(method, params, { notify = false } = {}) {
    const body = { jsonrpc: "2.0", method, ...(params === undefined ? {} : { params }) };
    if (!notify) body.id = this.nextId++;
    const headers = {
      authorization: `Bearer ${this.token}`,
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
      "x-openidea-project": this.project,
    };
    if (this.session) headers["mcp-session-id"] = this.session;
    const res = await fetch(this.url, { method: "POST", headers, body: JSON.stringify(body) });
    const sid = res.headers.get("mcp-session-id");
    if (sid) this.session = sid;
    const text = await res.text();
    if (notify) return null;
    if (!res.ok) throw new Error(`MCP ${method}: HTTP ${res.status}: ${text.slice(0, 500)}`);
    // Either plain JSON or one SSE `data:` event.
    const json = text.trimStart().startsWith("{")
      ? JSON.parse(text)
      : JSON.parse(
          text
            .split("\n")
            .filter((l) => l.startsWith("data:"))
            .map((l) => l.slice(5))
            .join(""),
        );
    if (json.error) throw Object.assign(new Error(`MCP ${method}: ${json.error.message}`), { rpc: json.error });
    return json.result;
  }

  async initialize() {
    const r = await this.rpc("initialize", {
      protocolVersion: "2025-06-18",
      capabilities: {},
      clientInfo: { name: "gleisdreieck-runtime-e2e", version: "0" },
    });
    await this.rpc("notifications/initialized", undefined, { notify: true });
    return r;
  }

  async tools() {
    return (await this.rpc("tools/list", {})).tools;
  }

  /** Calls a tool; returns {isError, text, structured, raw}. */
  async call(name, args = {}) {
    const raw = await this.rpc("tools/call", { name, arguments: args });
    const text = (raw.content ?? []).filter((c) => c.type === "text").map((c) => c.text).join("\n");
    return { isError: !!raw.isError, text, structured: raw.structuredContent, raw };
  }
}
