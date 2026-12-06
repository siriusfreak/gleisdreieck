#!/usr/bin/env node
// smoke-web.mjs <home>: drives the web UI of a server started by scripts/runtime/start.sh.
// Checks: project tree, BUILD.bazel opens as Starlark (server answer + line comment "#"), Find
// Action, Problems view, Run console (via MCP run_command), Settings › Plugins; screenshots in
// target/runtime-shots/web-*.png. Prints a JSON report; exit 1 when a check failed.
import { launch, runtimeEnv } from "./lib/ide.mjs";
import { McpClient } from "./lib/mcp.mjs";
import { WebClient } from "./lib/web-client.mjs";

const home = process.argv[2];
if (!home) {
  console.error("usage: smoke-web.mjs <home>");
  process.exit(2);
}
const env = await runtimeEnv(home);
const report = { url: env.URL, workspace: env.WORKSPACE, checks: {}, shots: [] };
const check = (name, ok, detail) => (report.checks[name] = { ok: !!ok, detail });

const { browser, ide, page } = await launch({ url: env.URL, token: env.TOKEN });
try {
  report.shots.push(await ide.screenshot("01-project"));
  check("project-tree", (await page.getByRole("tree", { name: "Project" }).innerText()).includes("BUILD.bazel"));

  await ide.openFile("BUILD.bazel");
  report.shots.push(await ide.screenshot("02-build-bazel"));
  check("language-starlark (doc_open)", ide.languageOf("BUILD.bazel") === "starlark", ide.languageOf("BUILD.bazel"));
  const client = new WebClient({ url: env.URL, token: env.TOKEN });
  await client.connect();
  await client.invoke("open_project", { path: env.WORKSPACE });
  const langs = {};
  for (const f of ["BUILD.bazel", "defs.bzl", "MODULE.bazel", ".bazelrc", ".bazelversion"]) {
    langs[f] = (await client.invoke("doc_language", { path: `${env.WORKSPACE}/${f}`, firstLine: null })).language;
  }
  check("language-ids (doc_language)", langs["BUILD.bazel"] === "starlark" && langs[".bazelrc"] === "bazelrc", langs);

  // Line comment = the language's `line-comment = "#"`: plaintext has none.
  await ide.gotoLine(1);
  const before = (await ide.editorText()).split("\n")[0];
  await ide.runAction("Comment with Line Comment");
  await page.waitForTimeout(300);
  const after = (await ide.editorText()).split("\n")[0];
  // Toggle back (the IDE autosaves: never leave the fixture copy changed).
  await ide.runAction("Comment with Line Comment");
  await page.waitForTimeout(300);
  const restored = (await ide.editorText()).split("\n")[0];
  check("line-comment '#'", after === `#${before}` || after === `# ${before}`, { before, after, restored });

  const hl = await ide.highlights();
  check("editor-highlights-readable", hl.length > 0, hl[0]);
  check("gutter-markers-readable", Array.isArray(await ide.gutterMarkers()));

  const problems = await ide.problems("file");
  report.shots.push(await ide.screenshot("03-problems"));
  check("problems-view", Array.isArray(problems), problems);

  // MCP: tools, problems the tab reports, a run whose output lands in the Run tool window.
  const mcp = new McpClient({ home, project: env.WORKSPACE });
  await mcp.initialize();
  const tools = (await mcp.tools()).map((t) => t.name);
  check("mcp-tools", tools.includes("get_project_problems") && tools.includes("execute_run_configuration"), tools.length);
  const run = await mcp.call("run_command", { name: "smoke", command: "echo gd-runtime-harness-ok" });
  check("mcp-run_command", !run.isError && run.text.includes("gd-runtime-harness-ok"), run.text.slice(0, 300));
  report.stripesAfterRun = await ide.stripeButtons();
  try {
    const consoleText = await ide.runConsole({ contains: "gd-runtime-harness-ok" });
    report.shots.push(await ide.screenshot("04-run-console"));
    check("run-console", consoleText.includes("gd-runtime-harness-ok"), consoleText.slice(0, 300));
  } catch (e) {
    report.shots.push(await ide.screenshot("04-run-console-failed"));
    check("run-console", false, e.message);
  }

  const { aria } = await ide.pluginsPage();
  report.shots.push(await ide.screenshot("05-settings-plugins"));
  report.pluginsPage = aria.split("\n").slice(0, 60).join("\n");
  check("settings-plugins-page", aria.includes("Plugins"));
  await ide.escape();
  report.consoleErrors = ide.consoleErrors.slice(0, 20);
  client.close();
} catch (e) {
  report.error = String(e?.stack ?? e);
  report.shots.push(await ide.screenshot("99-error").catch(() => null));
} finally {
  await browser.close();
}
report.ok = !report.error && Object.values(report.checks).every((c) => c.ok);
console.log(JSON.stringify(report, null, 2));
process.exit(report.ok ? 0 : 1);
