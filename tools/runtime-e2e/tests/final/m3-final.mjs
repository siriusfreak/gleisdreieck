#!/usr/bin/env node
// m3-final.mjs <port> <ws> <phase: model|settings|reopen>: final runtime re-check of DESIGN §6.6 item 4 (M3) and the
// regressions of docs/reports/runtime-m3-model.md F1–F8 against a running host daemon
// (scripts/runtime/host-start.sh <ws-multilang copy> <port> <home> all; jdtls + basedpyright installed in <home>).
//   model:    adoption (projectTreeExpanded) → first sync → files written (.project filter F3, .classpath F1/F8,
//             jdt prefs F1), notifications (gitignore offer F7, "Run Build and Sync" F4); jdtls goto into guava before
//             and after Build and Sync (F4/F6, M3); jdtls' .project edit then re-sync (F2); bazel-ide-out (F1);
//             gitignore-add (F5); U-13 (.classpath rewrite → projectRootsChanged); basedpyright imports; U-4 rename.
//   settings: apply-ide-settings (confirm prompt answered) → the patch file.
//   reopen:   (after a host restart on the same home) settings_get + U-11 formatter from the project file.
// Evidence → target/runtime-shots/final/m3-<phase>.json. Prints PASS/FAIL lines.
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Daemon, sleep } from "../m3-model/client.mjs";

const [port, ws, phase] = process.argv.slice(2);
if (!port || !ws || !phase) {
  console.error("usage: m3-final.mjs <port> <ws> <model|settings|reopen>");
  process.exit(2);
}
const ROOT = new URL("../../../../", import.meta.url).pathname;
const OUT = join(ROOT, "target/runtime-shots/final");
mkdirSync(OUT, { recursive: true });
const d = new Daemon(Number(port));
const R = { checks: {} };
const check = (name, ok, detail) => {
  R.checks[name] = { ok: !!ok, detail };
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail === undefined ? "" : ` — ${JSON.stringify(detail).slice(0, 300)}`}`);
};
const read = (rel) => (existsSync(join(ws, rel)) ? readFileSync(join(ws, rel), "utf8") : null);
const notes = async (since) => (await d.pluginEvents("notification", since)).map((n) => ({ level: n.level, title: n.title, body: n.body, actions: (n.actions ?? []).map((a) => a.command) }));
const bazelOut = async () => (await d.pluginEvents("outputChanged", 0)).filter((e) => e.channel === "Bazel").at(-1)?.text ?? "";
async function waitNote(since, re, ms = 900_000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    const n = (await notes(since)).find((x) => re.test(x.title));
    if (n) return n;
    await sleep(1000);
  }
  return null;
}
async function gotoJoiner(doc) {
  try {
    const locs = await d.goto(doc.id, 10, 12);
    return locs.map((l) => `${l.path ?? l.uri}:${l.range.start.line + 1}`);
  } catch (e) {
    return `error ${e.message}`;
  }
}
async function answerNextPrompt(since, answer, ms = 30_000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    const p = (await d.pluginEvents("promptRequested", since))[0];
    if (p) {
      await d.invoke("plugin_answer_prompt", { promptId: p.promptId, answer });
      return p;
    }
    await sleep(300);
  }
  return null;
}
async function syncAndWait(cmd) {
  // Only the first sync of a project notifies "Bazel sync finished": wait for the window status item to go through
  // a busy text and back to a settled one ("Bazel: synced", "… out of date", "… failed").
  const since = await d.next();
  const pend = await d.runAsync(cmd);
  const end = Date.now() + 900_000;
  let busy = false;
  let settled = null;
  while (Date.now() < end && !settled) {
    for (const e of await d.pluginEvents("windowStatusItemChanged", since)) {
      const t = e.item?.text ?? "";
      if (e.id !== "bazel") continue;
      if (/running|syncing|querying|reading|resolving|checking|writing|building/i.test(t)) busy = true;
      else if (busy && /synced|out of date|fail|error|cannot/i.test(t)) settled = t;
    }
    if (!settled) await sleep(1000);
  }
  await d.result(pend);
  await sleep(2000);
  return { status: settled, notes: await notes(since) };
}

if (phase === "model") {
  // 1. adoption + first sync
  const since0 = await d.next();
  await d.invoke("plugin_post_events", { events: [{ kind: "projectTreeExpanded", value: [ws] }] });
  const fin = await waitNote(since0, /Bazel sync finished/);
  await sleep(3000);
  const first = await notes(since0);
  R.firstSyncNotes = first;
  check("first-sync-finished", !!fin, fin?.title);
  const out1 = await bazelOut();
  R.firstSyncGraph = out1.match(/target graph: .*/g);
  check("F7-gitignore-action-offered", first.some((n) => /sync finished/.test(n.title) && n.actions.includes("gitignore-add")), first.find((n) => /sync finished/.test(n.title)));
  check("F4-build-and-sync-notification", first.some((n) => /Run Build and Sync to resolve libraries/.test(n.title) && n.actions.includes("sync-build")), first.map((n) => n.title));
  const project = read(".project");
  const classpath = read(".classpath");
  const prefs = read(".settings/org.eclipse.jdt.core.prefs");
  R.files = { project, classpath, prefs, pyright: read("pyrightconfig.json") };
  check("F3-project-filter-regexFilterMatcher", /org\.eclipse\.core\.resources\.regexFilterMatcher/.test(project ?? "") && !/multiFilter/.test(project ?? ""), project?.match(/<matcher>[\s\S]*?<\/matcher>/)?.[0]);
  check("F1-jdt-prefs-resource-copy-exclusion", /resourceCopyExclusionFilter=\*/.test(prefs ?? ""), prefs);
  check("F8-plain-JRE_CONTAINER", /path="org\.eclipse\.jdt\.launching\.JRE_CONTAINER"/.test(classpath ?? ""), classpath?.match(/<classpathentry kind="con"[^>]*>/)?.[0]);
  const libs = [...(classpath ?? "").matchAll(/kind="lib" path="([^"]+)"/g)].map((m) => m[1]);
  R.libsAfterSync = libs;
  check("U-12-libs-listed-after-default-sync", libs.length > 0, { libs: libs.length, existing: libs.filter((p) => existsSync(p)).length });

  // 2. jdtls: open Lib.java (starts jdtls), goto Joiner after the default sync
  const lib = await d.open(join(ws, "java/com/example/multilang/Lib.java"));
  let goto1 = [];
  for (let i = 0; i < 24; i++) {
    await sleep(5000);
    goto1 = await gotoJoiner(lib);
    if (Array.isArray(goto1) && goto1.length) break;
  }
  R.gotoJoinerAfterSync = goto1;
  // 3. Build and Sync → class jars; goto into guava sources
  const sb = await syncAndWait("sync-build");
  R.buildAndSyncNotes = sb.notes;
  const classpath2 = read(".classpath");
  const libs2 = [...(classpath2 ?? "").matchAll(/kind="lib" path="([^"]+)"/g)].map((m) => m[1]);
  R.libsAfterBuildAndSync = libs2;
  check("F6-class-jars-after-build-and-sync", libs2.length > 0 && !libs2.some((p) => /\/header_[^/]*\.jar$/.test(p)) && libs2.every((p) => existsSync(p)), { libs: libs2.length, header: libs2.filter((p) => /header_/.test(p)).length, missing: libs2.filter((p) => !existsSync(p)) });
  let goto2 = [];
  let vdoc = null;
  for (let i = 0; i < 24; i++) {
    await sleep(5000);
    goto2 = await gotoJoiner(lib);
    if (Array.isArray(goto2) && goto2.some((l) => /guava/.test(l))) break;
  }
  R.gotoJoinerAfterBuildAndSync = goto2;
  const jdt = Array.isArray(goto2) ? goto2.find((l) => /guava/.test(l)) : null;
  if (jdt) {
    try {
      const uri = jdt.replace(/:\d+$/, "");
      const v = await d.invoke("lsp_virtual_document", { uri });
      vdoc = { decompiled: v?.decompiled, lines: (v?.text ?? v?.content ?? "").split("\n").length, guavaHeader: /Guava Authors/.test(v?.text ?? v?.content ?? "") };
    } catch (e) {
      vdoc = { error: e.message };
    }
  }
  R.joinerSource = vdoc;
  // F8: which JDK jdtls compiles against (java.util.List of `join(List<String> parts)`).
  try {
    R.gotoJavaUtilList = (await d.goto(lib.id, 9, 29)).map((l) => `${l.path ?? l.uri}:${l.range.start.line + 1}`);
  } catch (e) {
    R.gotoJavaUtilList = `error ${e.message}`;
  }
  check("M3-goto-definition-into-guava-sources", !!jdt && (vdoc?.guavaHeader ?? true) && vdoc?.decompiled !== true, { jdt, vdoc });

  // 4. jdtls rewrote .project → the next sync must keep ownership (F2); bazel-ide-out is no package (F1)
  await sleep(5000);
  const projectNow = read(".project");
  R.projectAfterJdtls = projectNow;
  const s2 = await syncAndWait("sync");
  R.resyncNotes = s2.notes;
  R.resyncGraph = (await bazelOut()).match(/target graph: .*/g);
  check("F2-no-left-unchanged-warning-after-jdtls-edit", /__CREATED_BY_JAVA_LANGUAGE_SERVER__/.test(projectNow ?? "") ? !s2.notes.some((n) => /not updated/.test(n.title)) : null, { jdtlsFilterPresent: /__CREATED_BY_JAVA_LANGUAGE_SERVER__/.test(projectNow ?? ""), notes: s2.notes.map((n) => n.title) });
  const ideOut = existsSync(join(ws, "bazel-ide-out")) ? readdirSync(join(ws, "bazel-ide-out"), { recursive: true }) : [];
  R.bazelIdeOut = ideOut.slice(0, 40);
  const runCfgs = await d.invoke("run_configs", {}).catch(() => []);
  check("F1-bazel-ide-out-not-a-package", !ideOut.some((f) => /(^|\/)BUILD(\.bazel)?$/.test(f)) && !runCfgs.some((c) => /bazel-ide-out/.test(c.name)) && !/kind="src" path="bazel-ide-out"/.test(read(".classpath") ?? ""), { buildFiles: ideOut.filter((f) => /BUILD/.test(f)), cfgs: runCfgs.filter((c) => /bazel-ide-out/.test(c.name)).map((c) => c.name) });

  // 5. gitignore-add (F5)
  const gBefore = read(".gitignore");
  const sg = await d.next();
  await d.run("gitignore-add");
  await sleep(1500);
  const gAfter = read(".gitignore");
  R.gitignore = { before: gBefore, after: gAfter, notes: await notes(sg) };
  const block = (gAfter ?? "").split("# gleisdreieck (Bazel)")[1] ?? "";
  check("F5-gitignore-only-generated-dirs", /\/bazel-ide-out\//.test(gAfter ?? "") && !/\/\.classpath|\/\.project|\/pyrightconfig\.json/.test(block), block.trim());

  // 6. U-13 with our .gitignore block in place: .classpath delete + write-model → projectRootsChanged
  const u0 = await d.next();
  rmSync(join(ws, ".classpath"), { force: true });
  await sleep(6000);
  const u1 = await d.next();
  await d.run("write-model");
  await sleep(8000);
  const evs = (await d.events(u1)).map((e) => `${e.method} ${e.params?.event?.type ?? ""}`);
  R.u13 = { afterDelete: (await d.events(u0)).filter((e) => e.i < u1).map((e) => `${e.method} ${e.params?.event?.type ?? ""}`), afterWrite: evs, classpathExists: existsSync(join(ws, ".classpath")) };
  check("U-13-classpath-write-relists", R.u13.classpathExists && evs.some((e) => /projectRootsChanged/.test(e)), evs.filter((e) => !/task|diagnostics|languageServer|lspRefresh|indexState/.test(e)));

  // 7. basedpyright through pyrightconfig.json
  const main = await d.open(join(ws, "python/main/main.py"));
  await sleep(10000);
  const probes = [["my_lib2.util", 0, 14], ["packaging.version", 1, 16], ["urban.cities", 2, 13], ["artificial.plastics", 3, 18]];
  R.pyright = {};
  for (const [n, l, c] of probes) {
    try {
      R.pyright[n] = (await d.goto(main.id, l, c)).map((x) => `${x.path ?? x.uri}:${x.range.start.line + 1}`);
    } catch (e) {
      R.pyright[n] = `error ${e.message}`;
    }
  }
  check("M3-pyrightconfig-imports-resolve", Object.values(R.pyright).every((v) => Array.isArray(v) && v.length > 0), R.pyright);

  // 8. U-4: rename edits of plugin provider + indexer do not overlap
  const u4 = [];
  for (const [file, line, col, nn] of [["python/rules/rules.bzl", 111, 6, "_files_impl2"], ["python/rules/rules.bzl", 159, 2, "codegen_files_py2"], ["python/generated/BUILD", 11, 3, "codegen_files_py3"]]) {
    const doc = await d.open(join(ws, file));
    const r = await d.invoke("lsp_rename", { request: d.req++, doc: doc.id, pos: { line, col }, newName: nn }).catch((e) => ({ error: e.message }));
    const per = {};
    for (const f of r?.edit?.files ?? []) for (const e of f.edits ?? []) (per[f.path] ??= []).push([e.range.start.line, e.range.start.col, e.range.end.line, e.range.end.col]);
    let dup = 0;
    for (const v of Object.values(per)) {
      v.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
      for (let i = 1; i < v.length; i++) if (v[i][0] < v[i - 1][2] || (v[i][0] === v[i - 1][2] && v[i][1] < v[i - 1][3])) dup++;
    }
    u4.push({ file, nn, edits: Object.values(per).flat().length, overlaps: dup, error: r?.error });
  }
  R.u4 = u4;
  check("U-4-rename-no-double-edits", u4.every((x) => !x.error && x.edits > 0 && x.overlaps === 0), u4);
  R.pluginLog = (await d.log("plugin=gleisdreieck.bazel")).filter((l) => /WARN|ERROR/.test(l)).slice(-20);
} else if (phase === "settings") {
  const since = await d.next();
  const pend = await d.runAsync("apply-ide-settings");
  const p = await answerNextPrompt(since, []);
  await d.result(pend);
  await sleep(1500);
  R.prompt = p?.prompt;
  R.notes = await notes(since);
  R.patch = read(".openidea/settings.toml");
  check("M3-settings-patch-written", /\[projectStructure\]/.test(R.patch ?? "") && /pluginFormatters/.test(R.patch ?? ""), R.patch);
} else if (phase === "reopen") {
  await d.invoke("plugin_post_events", { events: [{ kind: "projectTreeExpanded", value: [ws] }] });
  await sleep(3000);
  const s = await d.invoke("settings_get", {});
  const pick = (o, path) => path.split(".").reduce((a, k) => (a == null ? a : a[k]), o);
  R.settings = Object.fromEntries(["projectStructure", "languages.java", "languages.python", "languages.pluginFormatters", "languageServers.gopls"].map((k) => [k, pick(s, k) ?? null]));
  check("M3-settings-active-after-reopen", !!R.settings.projectStructure?.excluded?.length && R.settings["languages.pluginFormatters"]?.starlark === "gleisdreieck.bazel", R.settings);
  const doc = await d.open(join(ws, "BUILD.bazel"));
  const snap = await d.invoke("doc_snapshot", { doc: doc.id });
  await d.invoke("doc_edit", { doc: doc.id, baseVersion: snap.version, changes: { changes: [{ from: snap.text.length, to: snap.text.length, insert: '\nfilegroup(name="zz",srcs=["b.txt","a.txt"])\n' }] } });
  const f = await d.invoke("lsp_format", { doc: doc.id, range: null, options: { tabSize: 4, insertSpaces: true } }).catch((e) => ({ error: e.message }));
  R.format = f;
  check("U-11-plugin-formatter-from-project-file", Array.isArray(f) && f.some((e) => /"a\.txt",\s*\n\s*"b\.txt"/.test(e.new_text ?? e.newText ?? "")), f);
  const s2 = await d.invoke("doc_snapshot", { doc: doc.id });
  await d.invoke("doc_edit", { doc: doc.id, baseVersion: s2.version, changes: { changes: [{ from: 0, to: s2.text.length, insert: snap.text }] } });
}
writeFileSync(join(OUT, `m3-${phase}${process.env.TAG ?? ""}.json`), JSON.stringify(R, null, 1));
process.exit(Object.values(R.checks).every((c) => c.ok || c.ok === null) ? 0 : 1);
