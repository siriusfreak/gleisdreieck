#!/usr/bin/env node
// web-langs.mjs <home>: web UI (scripts/runtime/start.sh) — the plugin's languages as the window sees them: language
// of each Bazel file in doc_open, editor screenshot, Settings › Plugins. The nightly's web mode runs no plugin code, so
// no plugin highlighting/problems show here (docs/runtime-harness.md). Screenshots: target/runtime-shots/install-m1/web-*.png
import { launch, runtimeEnv } from "../../lib/ide.mjs";
const home = process.argv[2];
const env = await runtimeEnv(home);
const { browser, ide } = await launch({ url: env.URL, token: env.TOKEN, prefix: "install-m1/web" });
const R = { langs: {}, shots: [] };
try {
  await ide.waitForProject?.();
  R.shots.push(await ide.screenshot("01-project"));
  for (const [i, f] of ["python/BUILD", "python/rules/rules.bzl", "MODULE.bazel", ".bazelproject", ".bazelrc", ".bazelversion"].entries()) {
    try {
      await ide.openFile(f);
      await ide.page.waitForTimeout(500);
      R.langs[f] = ide.languageOf(f);
      R.shots.push(await ide.screenshot(`0${i + 2}-${f.replace(/[/.]/g, "_")}`));
    } catch (e) {
      R.langs[f] = `error: ${e.message.split("\n")[0]}`;
    }
  }
  R.statusBar = await ide.statusBar?.().catch((e) => String(e));
  R.consoleErrors = ide.consoleErrors?.slice(0, 10);
} finally {
  await browser.close();
}
console.log(JSON.stringify(R, null, 1));
