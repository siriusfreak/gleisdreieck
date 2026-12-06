#!/usr/bin/env node
// mcp.mjs <home> <project> --list | <tool> [json-args]
// Calls the built-in MCP server of a server started by scripts/runtime/start.sh or host-start.sh
// (discovery: <home>/data/mcp/server.json). Prints the tool's text result; exit 1 on isError.
import { McpClient } from "../lib/mcp.mjs";

const [home, project, tool, args] = process.argv.slice(2);
if (!tool) {
  console.error("usage: mcp.mjs <home> <project> --list | <tool> [json-args]");
  process.exit(2);
}
const m = new McpClient({ home, project });
await m.initialize();
if (tool === "--list") {
  for (const t of await m.tools()) console.log(`${t.name}\t${(t.description ?? "").split("\n")[0].slice(0, 120)}`);
  process.exit(0);
}
const r = await m.call(tool, args ? JSON.parse(args) : {});
console.log(r.text);
process.exit(r.isError ? 1 : 0);
