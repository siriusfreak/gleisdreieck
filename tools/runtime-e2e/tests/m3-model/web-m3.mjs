#!/usr/bin/env node
// web-m3.mjs <home>: M3 evidence in the real web UI of a server started by scripts/runtime/start.sh on a
// ws-multilang copy that the plugin already synced in host mode (the generated files are on disk; the plugin itself
// does not run in web mode). Screenshots go to target/runtime-shots/m3-model/ (GD_SHOTS).
//   - .openidea/settings.toml, .gitignore, .classpath as written by the plugin
//   - jdtls: Go to Declaration on guava's Joiner in Lib.java opens Joiner.java from the source jar
//   - basedpyright: python/main/main.py has no unresolved imports (Problems)
//   - U-3: typing in a Starlark file (`u3_probe.bzl`, must exist and be empty): bracket auto-close, indent on Enter
// Prints a JSON report.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { launch, runtimeEnv } from "../../lib/ide.mjs";

const home = process.argv[2];
const env = await runtimeEnv(home);
const report = { checks: {}, shots: [] };
const { browser, ide, page } = await launch({ url: env.URL, token: env.TOKEN, prefix: "m3" });
const shot = async (n) => report.shots.push(await ide.screenshot(n));
const tabs = async () => page.getByRole("tab").allInnerTexts();
try {
  await shot("01-project-tree");

  for (const [n, f] of [["02-settings-toml", ".openidea/settings.toml"], ["03-gitignore", ".gitignore"], ["04-classpath", ".classpath"]]) {
    try {
      await ide.openFile(f);
      report.checks[f] = (await ide.editorText()).slice(0, 400);
    } catch (e) {
      report.checks[f] = `open failed: ${e.message.split("\n")[0]}`;
    }
    await shot(n);
  }

  // jdtls + .classpath: Go to Declaration into the guava source jar.
  await ide.openFile("java/com/example/multilang/Lib.java");
  await page.waitForTimeout(20_000); // jdtls import
  await ide.gotoLine(11, 14);
  await page.waitForTimeout(500);
  await page.keyboard.press(`${ide.mod}+B`);
  await page.waitForTimeout(6000);
  report.checks.tabsAfterGoto = await tabs();
  report.checks.gotoEditorHead = (await ide.editorText()).slice(0, 300);
  await shot("05-goto-guava-joiner");

  // basedpyright + pyrightconfig.json: no unresolved imports.
  await ide.openFile("python/main/main.py");
  await page.waitForTimeout(12_000);
  report.checks.mainPyProblems = await ide.problems("file");
  report.checks.mainPyLintRanges = (await ide.highlights()).flatMap((l) => l.spans.filter((s) => /cm-lintRange/.test(s.classes)).map((s) => `${l.line}:${s.text}`));
  await shot("06-main-py-problems");

  // U-3: editing behaviour of the plugin's Starlark language (no ui-mode).
  await ide.openFile("u3_probe.bzl");
  report.checks.u3Language = ide.languageOf("u3_probe.bzl");
  await page.locator(".cm-content").first().click();
  await page.keyboard.type("foo(");
  report.checks.u3AfterParen = await ide.editorText();
  await page.keyboard.press("Enter");
  await page.keyboard.type("x");
  report.checks.u3AfterEnter = await ide.editorText();
  await page.keyboard.press(`${ide.mod}+A`);
  await page.keyboard.press("Backspace");
  await page.keyboard.type('def f():');
  await page.keyboard.press("Enter");
  await page.keyboard.type("y");
  report.checks.u3DefEnter = await ide.editorText();
  await page.keyboard.press(`${ide.mod}+A`);
  await page.keyboard.press("Backspace");
  await page.keyboard.type('x = ["');
  report.checks.u3BracketQuote = await ide.editorText();
  await shot("07-u3-starlark-typing");
  await page.keyboard.press(`${ide.mod}+A`);
  await page.keyboard.press("Backspace");
  await page.waitForTimeout(1500);
  report.consoleErrors = ide.consoleErrors.slice(0, 10);
} catch (e) {
  report.error = String(e?.stack ?? e);
  await shot("99-error").catch(() => {});
} finally {
  await browser.close();
}
writeFileSync(join(home, "web-m3.json"), JSON.stringify(report, null, 2));
console.log(JSON.stringify(report, null, 2));
