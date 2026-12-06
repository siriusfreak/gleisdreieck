#!/usr/bin/env node
// web-sync-languages.mjs <url> <token|-> <plugin-dir> <workspace>: registers the plugin's languages with a
// web-mode server (`plugin_sync_languages`). Web mode runs no code plugins in this nightly, but with
// the languages BUILD.bazel opens as Starlark (status bar, comment toggling, indentation).
import { WebClient } from "../lib/web-client.mjs";
import { pluginLanguages } from "../lib/package.mjs";

const [url, token, dir, workspace] = process.argv.slice(2);
if (!workspace) {
  console.error("usage: web-sync-languages.mjs <url> <token|-> <plugin-dir> <workspace>");
  process.exit(2);
}
const c = new WebClient({ url, token: token === "-" ? null : token });
await c.connect();
// `plugin_sync_languages` is a trusted command: the calling window needs a (trusted) project.
await c.invoke("open_project", { path: workspace });
const report = await c.invoke("plugin_sync_languages", { languages: pluginLanguages(dir) });
console.log(JSON.stringify(report));
c.close();
process.exit(report.rejected?.length ? 1 : 0);
