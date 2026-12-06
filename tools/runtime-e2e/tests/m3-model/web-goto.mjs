#!/usr/bin/env node
// web-goto.mjs <home>: Go to Declaration (Find Action) on guava's `Joiner` in Lib.java in the web UI; screenshot of
// the editor that opens (jdtls resolving the plugin-generated .classpath library + source attachment).
import { launch, runtimeEnv } from "../../lib/ide.mjs";
const env = await runtimeEnv(process.argv[2]);
const { browser, ide, page } = await launch({ url: env.URL, token: env.TOKEN, prefix: "m3" });
const out = {};
try {
  await ide.openFile("java/com/example/multilang/Lib.java");
  await page.waitForTimeout(30_000);
  // click inside `Joiner` on line 11 (`return Joiner.on(", ").join(parts);`), then ⌘B
  const line = page.locator(".cm-editor").first().locator(".cm-line").filter({ hasText: "return Joiner.on" }).first();
  const pos = await line.evaluate((el) => {
    const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    for (let n = walker.nextNode(); n; n = walker.nextNode()) {
      const i = n.textContent.indexOf("Joiner");
      if (i >= 0) {
        const r = document.createRange();
        r.setStart(n, i + 2);
        r.setEnd(n, i + 3);
        const b = r.getBoundingClientRect();
        return { x: b.x + b.width / 2, y: b.y + b.height / 2 };
      }
    }
    return null;
  });
  await page.mouse.click(pos.x, pos.y);
  await page.waitForTimeout(500);
  await page.keyboard.press(`${ide.mod}+B`);
  out.action = "click + Meta+B";
  await page.waitForTimeout(8000);
  out.tabs = await page.getByRole("tab").allInnerTexts();
  out.gotoCalls = ide.frames.filter((f) => f.dir === ">" && f.msg.type === "invoke" && /goto|definition|declaration/.test(f.msg.cmd)).map((f) => JSON.stringify(f.msg).slice(0, 300));
  const ids = new Set(ide.frames.filter((f) => f.dir === ">" && f.msg.cmd === "lsp_goto").map((f) => f.msg.id));
  out.gotoAnswers = ide.frames.filter((f) => f.dir === "<" && ids.has(f.msg.id)).map((f) => JSON.stringify(f.msg).slice(0, 400));
  out.diag = ide.events("diagnostics").filter((e) => /Lib.java|ws$/.test(e.path ?? "")).map((e) => `${e.path}: ${(e.items ?? []).map((i) => i.message).join(" | ")}`.slice(0, 400)).slice(-3);
  out.toasts = await page.getByRole("status").allInnerTexts().catch(() => []);
  out.editorHead = (await ide.editorText()).slice(0, 400);
  out.shot = await ide.screenshot("05-goto-guava-joiner");
} finally {
  await browser.close();
}
console.log(JSON.stringify(out, null, 2));
