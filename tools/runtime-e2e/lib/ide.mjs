// Playwright helpers for the OpenIDEA web UI (`openidea-server --web`, scripts/runtime/start.sh).
//
// Selectors use what the nightly's DOM exposes reliably: ARIA roles/names (tree "Project",
// dialog "Search Everywhere", region "<tool window>", contentinfo "Status bar", role=log consoles),
// `data-stripe-button="<tool window id>"` on the tool-window stripe and CodeMirror 6 classes in the
// editor (`.cm-content`, `.cm-line`, `.cm-gutter`, `.cm-gutterElement`). CSS-module class names
// (`_stripeButton_fm7wz_328`) change between builds: never depend on them.
//
// REMEMBER: web mode of v0.1.58-nightly.20261205 runs no code plugins, so plugin-made UI
// (semantic highlighting, gutter run icons, the Bazel tool window, plugin problems) does not appear
// here. The helpers are generic; drive the plugin itself through lib/stdio-host.mjs or the host
// daemon (docs/runtime-harness.md).

import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { chromium } from "playwright";

export const SHOTS = process.env.GD_SHOTS ?? new URL("../../../target/runtime-shots/", import.meta.url).pathname;

/** Reads <home>/runtime.env written by start.sh. */
export async function runtimeEnv(home) {
  const { readFileSync } = await import("node:fs");
  const out = {};
  for (const line of readFileSync(join(home, "runtime.env"), "utf8").split("\n")) {
    const m = /^([A-Z_]+)=(.*)$/.exec(line);
    if (m) out[m[1]] = m[2];
  }
  return out;
}

/**
 * Launches headless Chromium and opens the IDE.
 * @param {{url: string, token?: string, viewport?: {width:number,height:number}, headless?: boolean, prefix?: string}} o
 */
export async function launch(o) {
  const browser = await chromium.launch({ headless: o.headless ?? true });
  const context = await browser.newContext({ viewport: o.viewport ?? { width: 1500, height: 950 } });
  const page = await context.newPage();
  const ide = new Ide(page, o);
  await ide.open();
  return { browser, context, page, ide };
}

export class Ide {
  constructor(page, o) {
    this.page = page;
    this.o = o;
    this.prefix = o.prefix ?? "web";
    this.frames = []; // WebSocket traffic of the tab: {dir, msg}
    this.consoleErrors = [];
    page.on("websocket", (ws) => {
      ws.on("framesent", (f) => this.#frame(">", f.payload));
      ws.on("framereceived", (f) => this.#frame("<", f.payload));
    });
    page.on("console", (m) => {
      if (m.type() === "error") this.consoleErrors.push(m.text());
    });
    page.on("pageerror", (e) => this.consoleErrors.push(String(e)));
  }

  #frame(dir, payload) {
    try {
      this.frames.push({ dir, msg: JSON.parse(String(payload)), at: Date.now() });
    } catch {
      /* binary */
    }
  }

  /** Meta on macOS (the frontend reads navigator.platform; headless Chromium on a Mac says MacIntel). */
  get mod() {
    return process.platform === "darwin" ? "Meta" : "Control";
  }

  async open() {
    const u = new URL(this.o.url);
    if (this.o.token) u.searchParams.set("token", this.o.token);
    await this.page.goto(u.toString());
    await this.waitForProject();
  }

  /** The Project tree shows the workspace root (level 1, first row). */
  async waitForProject(timeout = 60_000) {
    const tree = this.page.getByRole("tree", { name: "Project" });
    await tree.getByRole("treeitem").first().waitFor({ timeout });
    // Indexing finishes quickly for fixtures; give the first events a moment.
    await this.page.waitForTimeout(500);
  }

  /** Server answers the tab received for `cmd` (e.g. "doc_open"), newest last. */
  responses(cmd) {
    const ids = new Set(this.frames.filter((f) => f.dir === ">" && f.msg.type === "invoke" && f.msg.cmd === cmd).map((f) => f.msg.id));
    return this.frames.filter((f) => f.dir === "<" && f.msg.type === "response" && ids.has(f.msg.id)).map((f) => f.msg);
  }

  /** Language id the server gave the document at `path` when the tab opened it (doc_open), or null. */
  languageOf(path) {
    const hit = this.responses("doc_open").reverse().find((r) => r.ok && r.data?.path?.endsWith(path));
    return hit?.data?.language ?? null;
  }

  /** IdeEvents pushed to the tab (`{type:"event", event:{type,…}}`), optionally of one type. */
  events(type) {
    return this.frames.filter((f) => f.dir === "<" && f.msg.type === "event" && (!type || f.msg.event?.type === type)).map((f) => f.msg.event);
  }

  // ---------------------------------------------------------------- navigation

  /** Opens a project-relative path with Go to File (⇧⌘O), waits for its editor tab. */
  async openFile(relPath) {
    await this.focusWorkbench();
    await this.page.keyboard.press(`${this.mod}+Shift+O`);
    const box = this.page.getByRole("combobox", { name: "Search query" });
    await box.waitFor();
    await box.fill(relPath);
    const name = relPath.split("/").pop();
    const option = this.page.getByRole("option").filter({ hasText: name }).first();
    await option.waitFor({ timeout: 15_000 });
    await this.page.keyboard.press("Enter");
    await this.page.getByRole("textbox", { name: new RegExp(`Editor for .*${escapeRe(relPath)}$`) }).waitFor({ timeout: 15_000 });
    await this.page.waitForTimeout(300);
  }

  /** Opens a file by double-clicking its row in the Project tree (only rows already visible). */
  async openFromTree(name) {
    await this.page.getByRole("tree", { name: "Project" }).getByRole("treeitem", { name, exact: true }).first().dblclick();
    await this.page.locator(".cm-content").first().waitFor({ timeout: 15_000 });
  }

  async focusWorkbench() {
    const editor = this.page.locator(".cm-content").first();
    if (await editor.count()) await editor.click({ position: { x: 5, y: 5 } }).catch(() => {});
    else await this.page.getByRole("tree", { name: "Project" }).click().catch(() => {});
  }

  /**
   * Find Action (⇧⌘A) → types `name` → runs the option whose text starts with `name`.
   * Returns the option text, or throws with the offered options.
   */
  async runAction(name, { timeout = 10_000 } = {}) {
    await this.focusWorkbench();
    await this.page.keyboard.press(`${this.mod}+Shift+A`);
    const dlg = this.page.getByRole("dialog", { name: "Search Everywhere" });
    await dlg.waitFor();
    await dlg.getByRole("combobox", { name: "Search query" }).fill(name);
    const option = dlg.getByRole("option").filter({ hasText: new RegExp(`^${escapeRe(name)}`) }).first();
    try {
      await option.waitFor({ timeout });
    } catch (e) {
      const offered = await dlg.getByRole("option").allInnerTexts();
      await this.page.keyboard.press("Escape");
      throw new Error(`action "${name}" not offered; options: ${JSON.stringify(offered.slice(0, 10))}`);
    }
    const text = await option.innerText();
    await option.click();
    return text;
  }

  /** Search Everywhere (⇧⇧) with `query`; returns the option texts (optionally of one tab, e.g. "Files"). */
  async searchEverywhere(query, { tab } = {}) {
    await this.focusWorkbench();
    await this.page.getByRole("button", { name: "Search Everywhere" }).first().click();
    const dlg = this.page.getByRole("dialog", { name: "Search Everywhere" });
    await dlg.waitFor();
    if (tab) await dlg.getByRole("tab", { name: tab }).click();
    await dlg.getByRole("combobox", { name: "Search query" }).fill(query);
    await this.page.waitForTimeout(800);
    return dlg.getByRole("option").allInnerTexts();
  }

  async escape(times = 1) {
    for (let i = 0; i < times; i++) await this.page.keyboard.press("Escape");
  }

  // ---------------------------------------------------------------- editor

  /** The focused editor (`textbox "Editor for <path>"`). */
  editor(path) {
    return path
      ? this.page.getByRole("textbox", { name: new RegExp(`Editor for .*${escapeRe(path)}$`) })
      : this.page.locator(".cm-editor.cm-focused .cm-content, .cm-content").first();
  }

  /** Text of the rendered lines (CodeMirror renders only lines near the viewport: fine for fixtures). */
  async editorText() {
    const lines = await this.page.locator(".cm-editor").first().locator(".cm-line").evaluateAll((es) => es.map((e) => e.textContent));
    return lines.join("\n");
  }

  /**
   * Highlighting of rendered lines: [{line, spans:[{text, classes}]}] (0-based `line` = index among
   * rendered lines; use `firstVisibleLine()` to map). Classes are CodeMirror's/OpenIDEA's (syntax
   * `tok-*`/`ͼ…` theme classes, `cm-lintRange-*` for problems, plugin decoration classes).
   */
  async highlights() {
    return this.page
      .locator(".cm-editor")
      .first()
      .locator(".cm-line")
      .evaluateAll((es) =>
        es.map((e, line) => ({
          line,
          spans: [...e.querySelectorAll("span")].filter((s) => s.children.length === 0).map((s) => ({ text: s.textContent, classes: s.className })),
        })),
      );
  }

  /** Puts the caret at 1-based line/column via Go to Line (⌘L). */
  async gotoLine(line, column = 1) {
    await this.focusWorkbench();
    await this.page.keyboard.press(`${this.mod}+L`);
    await this.page.keyboard.type(`${line}:${column}`);
    await this.page.keyboard.press("Enter");
  }

  /**
   * Gutter markers (everything but line numbers/folding): [{line (1-based, from the line-number
   * gutter row at the same height), classes, label, gutter}].
   */
  async gutterMarkers() {
    return this.page
      .locator(".cm-editor")
      .first()
      .evaluate((ed) => {
        const numbers = [...ed.querySelectorAll(".cm-lineNumbers .cm-gutterElement")].filter((e) => e.style.visibility !== "hidden");
        const lineAt = (y) => {
          const n = numbers.find((e) => {
            const r = e.getBoundingClientRect();
            return y >= r.top && y < r.bottom;
          });
          return n ? Number(n.textContent) : null;
        };
        const out = [];
        for (const g of ed.querySelectorAll(".cm-gutter:not(.cm-lineNumbers):not(.cm-foldGutter)")) {
          for (const el of g.querySelectorAll(".cm-gutterElement")) {
            const marker = el.querySelector("[class],[title],[aria-label]");
            if (!marker && !el.textContent.trim()) continue;
            const r = el.getBoundingClientRect();
            out.push({
              line: lineAt(r.top + r.height / 2),
              gutter: g.className,
              classes: (marker ?? el).className?.toString?.() ?? "",
              label: (marker ?? el).getAttribute("aria-label") ?? (marker ?? el).getAttribute("title") ?? el.textContent.trim(),
            });
          }
        }
        return out;
      });
  }

  /** Clicks the `nth` gutter marker on 1-based `line` (a run icon opens its popup menu). */
  async clickGutter(line, nth = 0) {
    const markers = await this.gutterMarkers();
    const hits = markers.filter((m) => m.line === line);
    if (!hits[nth]) throw new Error(`no gutter marker #${nth} on line ${line}: ${JSON.stringify(markers)}`);
    const box = await this.page
      .locator(".cm-editor")
      .first()
      .evaluate(
        (ed, { line, nth }) => {
          const numbers = [...ed.querySelectorAll(".cm-lineNumbers .cm-gutterElement")].filter((e) => e.style.visibility !== "hidden");
          const n = numbers.find((e) => Number(e.textContent) === line);
          const r = n.getBoundingClientRect();
          const y = r.top + r.height / 2;
          const els = [];
          for (const g of ed.querySelectorAll(".cm-gutter:not(.cm-lineNumbers):not(.cm-foldGutter)"))
            for (const el of g.querySelectorAll(".cm-gutterElement")) {
              const b = el.getBoundingClientRect();
              if (y >= b.top && y < b.bottom && (el.querySelector("[class],[title],[aria-label]") || el.textContent.trim())) els.push(b);
            }
          const b = els[nth];
          return { x: b.left + b.width / 2, y: b.top + b.height / 2 };
        },
        { line, nth },
      );
    await this.page.mouse.click(box.x, box.y);
  }

  // ---------------------------------------------------------------- tool windows

  /** Stripe ids currently shown (project, commit, problems, terminal, …; plugin views when a host runs them). */
  async stripeButtons() {
    return this.page.locator("[data-stripe-button]").evaluateAll((es) => es.map((e) => e.getAttribute("data-stripe-button")));
  }

  /**
   * Opens a tool window by stripe id (e.g. "problems", "run") or, failing that, by its title
   * through Find Action (e.g. "Bazel"). Returns the region locator.
   */
  async openToolWindow(idOrTitle, title = idOrTitle) {
    const region = this.page.getByRole("region", { name: title, exact: true });
    if (await region.isVisible().catch(() => false)) return region;
    const stripe = this.page.locator(`[data-stripe-button="${idOrTitle}"]`);
    if (await stripe.count()) await stripe.first().click();
    else await this.runAction(title);
    await region.waitFor({ timeout: 10_000 });
    return region;
  }

  /** Problems tool window rows: scope "file" (current file) or "project" (Project Errors). */
  async problems(scope = "file") {
    const region = await this.openToolWindow("problems", "Problems");
    const tab = scope === "project" ? region.getByRole("tab", { name: "Project Errors" }) : region.getByRole("tab", { name: /^File/ });
    await tab.click();
    await this.page.waitForTimeout(500);
    const rows = await region.getByRole("treeitem").allInnerTexts();
    if (rows.length) return rows.map((r) => r.replace(/\s+/g, " ").trim());
    return [];
  }

  /**
   * Text of the visible console of the Run tool window (rows are virtualised: scroll for long output).
   * Waits until it is non-empty (or contains `contains`): output renders a moment after the tab opens.
   */
  async runConsole({ title = "Run", contains, timeout = 10_000 } = {}) {
    const region = await this.openToolWindow("run", title);
    const log = region.getByRole("log").first();
    await log.waitFor({ timeout });
    const until = Date.now() + timeout;
    let text = "";
    do {
      text = await log.innerText();
      if (contains ? text.includes(contains) : text.trim()) break;
      await this.page.waitForTimeout(200);
    } while (Date.now() < until);
    return text;
  }

  // ---------------------------------------------------------------- settings / plugins

  async openSettings(page) {
    await this.focusWorkbench();
    await this.page.keyboard.press(`${this.mod}+Comma`);
    const dlg = this.page.getByRole("dialog", { name: "Settings" });
    await dlg.waitFor();
    if (page) await dlg.getByRole("tree", { name: "Settings pages" }).getByRole("treeitem", { name: page, exact: true }).click();
    await this.page.waitForTimeout(500);
    return dlg;
  }

  /** Settings › Plugins: the dialog's accessibility snapshot (installed plugins, their status/errors). */
  async pluginsPage() {
    const dlg = await this.openSettings("Plugins");
    return { dlg, aria: await dlg.ariaSnapshot() };
  }

  /**
   * Grants capabilities of an installed plugin in Settings › Plugins (desktop-style UI: the plugin
   * row → its permissions → toggles named after the capability, then Apply/OK). Best effort: needs a
   * build whose web mode lists code plugins; the nightly's lists none. In the stdio host, pass
   * grants to host-start.sh / POST /resync instead.
   */
  async grantCapabilities(pluginName, caps) {
    const { dlg } = await this.pluginsPage();
    await dlg.getByText(pluginName, { exact: false }).first().click();
    for (const cap of caps) {
      const toggle = dlg.getByRole("checkbox", { name: new RegExp(escapeRe(cap)) }).or(dlg.getByRole("switch", { name: new RegExp(escapeRe(cap)) }));
      if (!(await toggle.first().isChecked())) await toggle.first().click();
    }
    const ok = dlg.getByRole("button", { name: /^(OK|Apply)$/ });
    if (await ok.count()) await ok.first().click();
  }

  /** Clicks the affirmative button of a visible capability/consent prompt, if any. Returns its text. */
  async approvePrompt(labels = /^(Allow|Grant|Approve|Trust|Allow once|Always allow|OK)$/) {
    const dialogs = this.page.getByRole("dialog").or(this.page.getByRole("alertdialog"));
    for (const d of await dialogs.all()) {
      const b = d.getByRole("button", { name: labels }).first();
      if (await b.isVisible().catch(() => false)) {
        const text = await b.innerText();
        await b.click();
        return text;
      }
    }
    return null;
  }

  /** Notification balloons/cards currently shown (texts). */
  async notifications() {
    return this.page.getByRole("alert").or(this.page.getByRole("status")).allInnerTexts();
  }

  /** Status bar texts. */
  async statusBar() {
    return this.page.getByRole("contentinfo", { name: "Status bar" }).innerText();
  }

  // ---------------------------------------------------------------- evidence

  async screenshot(name) {
    mkdirSync(SHOTS, { recursive: true });
    const path = join(SHOTS, `${this.prefix}-${name}.png`);
    await this.page.screenshot({ path });
    return path;
  }
}

function escapeRe(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}
