#!/usr/bin/env node
// settings-probe.mjs <port>: the effective project settings the IDE uses (settings_get) for the keys the
// `apply-ide-settings` patch writes. Prints JSON.
import { Daemon } from "./client.mjs";
const d = new Daemon(Number(process.argv[2]));
const s = await d.invoke("settings_get", {});
const pick = (o, path) => path.split(".").reduce((a, k) => (a == null ? a : a[k]), o);
const out = {};
for (const k of [
  "projectStructure",
  "languages.java",
  "languages.python",
  "languages.pluginFormatters",
  "languageServers.gopls",
]) out[k] = pick(s, k) ?? null;
out.topKeys = Object.keys(s);
console.log(JSON.stringify(out, null, 2));
