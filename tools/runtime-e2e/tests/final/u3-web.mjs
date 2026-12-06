#!/usr/bin/env node
// u3-web.mjs <home>: U-3 (editor behaviour of the plugin's Starlark language without `ui-mode`) in the real web UI
// of a server started by scripts/runtime/start.sh on a workspace containing an empty `u3_probe.bzl`. Same steps as
// tests/m3-model/web-m3.mjs. Prints a JSON report; screenshot → target/runtime-shots/final-u3-*.png.
import { launch, runtimeEnv } from "../../lib/ide.mjs";

const env = await runtimeEnv(process.argv[2]);
const report = { checks: {} };
const { browser, ide, page } = await launch({ url: env.URL, token: env.TOKEN, prefix: "final-u3" });
try {
  await ide.openFile("u3_probe.bzl");
  report.checks.language = ide.languageOf("u3_probe.bzl");
  await page.locator(".cm-content").first().click();
  await page.keyboard.type("foo(");
  report.checks.afterParen = await ide.editorText();
  await page.keyboard.press("Enter");
  await page.keyboard.type("x");
  report.checks.afterEnterInParens = await ide.editorText();
  await page.keyboard.press(`${ide.mod}+A`);
  await page.keyboard.press("Backspace");
  await page.keyboard.type("def f():");
  await page.keyboard.press("Enter");
  await page.keyboard.type("y");
  report.checks.defEnter = await ide.editorText();
  await page.keyboard.press(`${ide.mod}+A`);
  await page.keyboard.press("Backspace");
  await page.keyboard.type('x = ["');
  report.checks.bracketQuote = await ide.editorText();
  report.shot = await ide.screenshot("typing");
  await page.keyboard.press(`${ide.mod}+A`);
  await page.keyboard.press("Backspace");
  await page.waitForTimeout(1500);
} catch (e) {
  report.error = String(e?.stack ?? e);
} finally {
  await browser.close();
}
console.log(JSON.stringify(report, null, 2));
