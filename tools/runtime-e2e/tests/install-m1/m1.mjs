#!/usr/bin/env node
// m1.mjs <port> <workspace> [--phase pre|adopt|post|all]
//
// DESIGN.md §6.6 items 1 (install) and 2 (M1 editor) against a running host daemon
// (scripts/runtime/host-start.sh <ws-multilang copy> <port> <home> all). Talks to the daemon's JSON API only.
// Writes evidence to target/runtime-shots/install-m1/<phase>.json and prints a summary.
// Edits are made to unsaved documents (doc_edit) and reverted; nothing is saved to disk except where noted.
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Daemon, find, posOf, sleep } from "./client.mjs";

const [port, WS] = process.argv.slice(2);
const phase = process.argv.includes("--phase") ? process.argv[process.argv.indexOf("--phase") + 1] : "all";
if (!port || !WS) { console.error("usage: m1.mjs <port> <workspace> [--phase pre|adopt|post|all]"); process.exit(2); }
const ROOT = new URL("../../../../", import.meta.url).pathname;
const OUT = join(ROOT, "target/runtime-shots/install-m1");
mkdirSync(OUT, { recursive: true });
const PLUGIN = "gleisdreieck.bazel";
const SRC = `plugin-provider:${PLUGIN}`;
const d = new Daemon(port);
const R = {};
const rec = (name, data) => { R[name] = data; return data; };
const short = (x, n = 600) => { const s = JSON.stringify(x); return s && s.length > n ? s.slice(0, n) + "…" : s; };

// ---------------------------------------------------------------- helpers
const docs = new Map();
async function open(rel) {
  if (docs.has(rel)) return docs.get(rel);
  const doc = await d.call("doc_open", { path: join(WS, rel) });
  docs.set(rel, doc);
  return doc;
}
async function snapshot(doc) { return d.call("doc_snapshot", { doc: doc.id }); }
async function setText(doc, text) {
  const s = await snapshot(doc);
  await d.call("doc_edit", { doc: doc.id, baseVersion: s.version, changes: { changes: [{ from: 0, to: s.text.length, insert: text }] } });
  return snapshot(doc);
}
async function eventsSince(n) { return (await d.events(n)).events; }
async function mark() { return (await d.events(1e9)).next; }
async function diagnostics(path, since, timeoutMs = 8000, pred = () => true) {
  const deadline = Date.now() + timeoutMs;
  let last = null;
  while (Date.now() < deadline) {
    const evs = (await eventsSince(since)).filter((e) => e.params?.event?.type === "diagnostics" && e.params.event.source === SRC && e.params.event.path === path);
    if (evs.length) { last = evs[evs.length - 1].params.event.items; if (pred(last)) return last; }
    await sleep(250);
  }
  return last;
}
const fmtDiag = (items) => (items ?? []).map((x) => `${x.severity ?? "?"} L${(x.range?.start?.line ?? -1) + 1}:${x.range?.start?.col ?? x.range?.start?.character}${x.code ? ` [${x.code}]` : ""} ${x.message}`);
async function completion(doc, pos) {
  const r = await d.tryCall("lsp_completion", { request: d.nextReq(), doc: doc.id, pos, trigger: null });
  if (!r.ok) return { error: r.error };
  return { labels: (r.data.items ?? []).map((i) => i.label), items: r.data.items };
}
async function hover(doc, pos) {
  const r = await d.tryCall("lsp_hover", { request: d.nextReq(), doc: doc.id, pos });
  return r.ok ? r.data?.contents?.value ?? r.data : { error: r.error };
}
async function goto(doc, pos) {
  const r = await d.tryCall("lsp_goto", { doc: doc.id, pos, kind: "definition" });
  return r.ok ? r.data.map((l) => `${l.path?.replace(WS + "/", "") ?? l.uri}:${l.range.start.line + 1}:${l.range.start.col}-${l.range.end.line + 1}:${l.range.end.col}`) : { error: r.error };
}
function decodeSemantic(text, tokens) {
  // NB: the host's merged plugin tokens are ABSOLUTE [line, col, len, type, mods] (ide-host plugins/semantic_tokens.rs
  // `merge`), not LSP deltas.
  const lines = text.split("\n");
  const out = [];
  const types = tokens.tokenTypes ?? [];
  const mods = tokens.tokenModifiers ?? [];
  for (let i = 0; i < tokens.data.length; i += 5) {
    const [line, col, len, ty, md] = tokens.data.slice(i, i + 5);
    out.push(`${line + 1}:${col} ${JSON.stringify(lines[line]?.slice(col, col + len))} ${types[ty] ?? ty}${md ? "+" + mods.filter((_, b) => md & (1 << b)).join("+") : ""}`);
  }
  return out;
}
function decodeHighlights(text, h) {
  const out = [];
  for (let i = 0; i < h.data.length; i += 3) out.push(`${JSON.stringify(text.slice(h.data[i], h.data[i + 1]))}=${h.kinds[h.data[i + 2]]}`);
  return out;
}
async function pluginWarnings() {
  const l = await d.log(PLUGIN);
  return l.lines.filter((x) => /\b(WARN|ERROR)\b/.test(x));
}

// ---------------------------------------------------------------- 1. install
async function install() {
  const health = await d.get("/health");
  rec("install.package", health.install?.package);
  rec("install.languages", health.install?.languages);
  rec("install.granted", health.install?.granted);
  const evs = await eventsSince(0);
  rec("install.subscriptionsChanged", evs.filter((e) => e.params?.event?.type === "subscriptionsChanged").length);
  rec("install.consoleLinks", await d.tryCall("plugin_console_links", {}));
  rec("install.langIds", Object.fromEntries(await Promise.all(
    ["BUILD.bazel", "MODULE.bazel", "python/BUILD", "python/rules/rules.bzl", ".bazelproject", ".bazelrc", ".bazelversion", "go/BUILD"]
      .map(async (f) => [f, (await d.call("doc_language", { path: join(WS, f), firstLine: null })).language]))));
  rec("install.viewBeforeAdoption", short(await d.tryCall("plugin_view_render", { pluginId: PLUGIN, view: "targets", viewport: null, doc: null, editor: null }), 1500));
  rec("install.pluginWarnings", await pluginWarnings());
}

// ---------------------------------------------------------------- 2. M1 starlark
async function starlark(tag) {
  const py = await open("python/BUILD");
  const t = py.text;
  // diagnostics of every unmodified Starlark file of the fixture (false positives are defects)
  const clean = {};
  for (const f of ["BUILD.bazel", "MODULE.bazel", "python/BUILD", "python/main/BUILD", "python/generated/BUILD", "python/rules/rules.bzl", "python/libs/my_lib2/BUILD", "python/libs/my_lib/BUILD", "java/BUILD", "go/BUILD", "kotlin/BUILD", "cpp/BUILD", "broken/BUILD"]) {
    const since = 0;
    await open(f);
    clean[f] = fmtDiag(await diagnostics(join(WS, f), since, 6000));
  }
  rec(`${tag}.diagnostics.cleanFiles`, clean);

  // highlighting
  const hl = await d.call("doc_highlights", { doc: py.id });
  rec(`${tag}.highlight.syntax`, decodeHighlights(t, hl).slice(0, 40));
  const st = await d.call("lsp_semantic_tokens", { doc: py.id });
  rec(`${tag}.highlight.semantic`, decodeSemantic(t, st));
  rec(`${tag}.highlight.semanticLegend`, { types: st.tokenTypes ?? st.legend, mods: st.tokenModifiers });
  const rb = await open("python/rules/rules.bzl");
  rec(`${tag}.highlight.semantic.rules.bzl`, decodeSemantic(rb.text, await d.call("lsp_semantic_tokens", { doc: rb.id })).slice(0, 40));
  rec(`${tag}.highlight.syntax.rules.bzl`, decodeHighlights(rb.text, await d.call("doc_highlights", { doc: rb.id })).filter((x) => !/=(punctuation|operator|bracket)/.test(x)).slice(0, 60));

  // outline + folding
  rec(`${tag}.outline.python/BUILD`, (await d.call("doc_outline", { doc: py.id })).map((s) => `${s.kind} ${s.name} (${s.detail}) L${s.range.start.line + 1}`));
  rec(`${tag}.outline.rules.bzl`, (await d.call("doc_outline", { doc: rb.id })).map((s) => `${s.kind} ${s.name}${s.detail ? ` (${s.detail})` : ""} L${s.range.start.line + 1}`));
  rec(`${tag}.folding.python/BUILD`, (await d.call("doc_folding", { doc: py.id })).map((f) => `${f.kind} ${f.start_line + 1}-${f.end_line + 1}`));
  rec(`${tag}.folding.rules.bzl`, (await d.call("doc_folding", { doc: rb.id })).map((f) => `${f.kind} ${f.start_line + 1}-${f.end_line + 1}`));

  // completion — labels in the own package, cross-package, load paths/symbols, attributes, rules, visibility, files
  rec(`${tag}.completion.label.ownPackage`, (await completion(py, find(t, '":library"', 2))).labels);
  const main = await open("python/main/BUILD");
  rec(`${tag}.completion.label.crossPackage`, (await completion(main, find(main.text, '"//python/libs/my_lib2"', 1 + "//python/libs/".length))).labels);
  rec(`${tag}.completion.label.rootPrefix`, (await completion(main, find(main.text, '"//python/libs/my_lib2"', 3))).labels?.slice(0, 40));
  const gen = await open("python/generated/BUILD");
  rec(`${tag}.completion.loadPath`, (await completion(gen, find(gen.text, '"//python/rules:rules.bzl"', 1 + "//python/rules:".length))).labels);
  rec(`${tag}.completion.loadPath.pkg`, (await completion(gen, find(gen.text, '"//python/rules:rules.bzl"', 3))).labels?.slice(0, 40));
  rec(`${tag}.completion.loadSymbol`, (await completion(gen, find(gen.text, '"test_codegen_files_py"', 1))).labels);
  rec(`${tag}.completion.externalLoadPath`, (await completion(py, find(t, '"@rules_python//python:defs.bzl"', 1 + "@rules_python//".length))).labels?.slice(0, 40));

  // scratch edits in the (empty) root BUILD.bazel
  const root = await open("BUILD.bazel");
  const scratch = [
    '# scratch',
    'filegroup(',
    '    name = "fg",',
    '    srcs = ["R"],',
    '    ',
    ')',
    '',
    'genrule(',
    '    name = "gen",',
    '    outs = ["out.txt"],',
    '    cmd = "echo hi > $@",',
    '    visibility = ["//v"],',
    ')',
    '',
    'gl',
    '',
  ].join("\n");
  const s1 = await setText(root, scratch);
  const st1 = s1.text;
  rec(`${tag}.completion.attributes.filegroup`, (await completion(root, find(st1, '    \n)', 4))).labels);
  rec(`${tag}.completion.statement.rules`, (await completion(root, find(st1, "\ngl\n", 3))).labels?.slice(0, 80));
  const stmt = (await completion(root, find(st1, "\ngl\n", 3))).labels ?? [];
  rec(`${tag}.completion.statement.has`, Object.fromEntries(["glob", "filegroup", "genrule", "cc_library", "java_library", "py_binary", "load", "exports_files", "package", "select"].map((n) => [n, stmt.includes(n)])));
  rec(`${tag}.completion.srcsFiles`, (await completion(root, find(st1, '["R"]', 2))).labels?.slice(0, 40));
  rec(`${tag}.completion.visibility`, (await completion(root, find(st1, '["//v"]', 5))).labels?.slice(0, 40));
  // attribute completion on a loaded (rules_python) rule
  const pyAttr = t.replace('    srcs = ["lib.py"],\n)', '    srcs = ["lib.py"],\n    \n)');
  const s2 = await setText(py, pyAttr);
  rec(`${tag}.completion.attributes.py_library`, (await completion(py, find(s2.text, '["lib.py"],\n    \n', '["lib.py"],\n    '.length))).labels);
  await setText(py, t);
  // signature help
  rec(`${tag}.signatureHelp.filegroup`, short(await d.tryCall("lsp_signature_help", { doc: root.id, pos: find(st1, '"fg"', 1) }), 800));

  // hover
  rec(`${tag}.hover.genrule`, await hover(root, find(st1, "genrule(", 2)));
  rec(`${tag}.hover.filegroup.name-param`, await hover(root, find(st1, 'name = "fg"', 1)));
  rec(`${tag}.hover.select`, await hover(gen, find(gen.text, "select(", 2)));
  rec(`${tag}.hover.rule`, await hover(rb, find(rb.text, "= rule(", 3)));
  rec(`${tag}.hover.attr.bool`, await hover(rb, find(rb.text, "attr.bool", 6)));
  rec(`${tag}.hover.depset`, await hover(rb, find(rb.text, "depset(", 2)));
  rec(`${tag}.hover.userDef`, await hover(rb, find(rb.text, "implementation = _test_codegen_files_py_impl", 20)));
  rec(`${tag}.hover.label`, await hover(py, find(t, '":library"', 3)));
  rec(`${tag}.hover.crossLabel`, await hover(main, find(main.text, '"//python/libs/my_lib2"', 5)));
  rec(`${tag}.hover.loadedRule.py_test`, await hover(py, find(t, "py_test(", 2)));

  // go to definition
  rec(`${tag}.goto.label.ownPackage`, await goto(py, find(t, '":library"', 3)));
  rec(`${tag}.goto.label.crossPackage`, await goto(main, find(main.text, '"//python/libs/my_lib2"', 5)));
  rec(`${tag}.goto.label.generated`, await goto(main, find(main.text, '"//python/generated:generated_files_lib"', 25)));
  rec(`${tag}.goto.load.path`, await goto(gen, find(gen.text, '"//python/rules:rules.bzl"', 18)));
  rec(`${tag}.goto.load.symbol`, await goto(gen, find(gen.text, '"test_codegen_files_py"', 5)));
  rec(`${tag}.goto.call.loaded`, await goto(gen, find(gen.text, "test_codegen_directory_py(", 3)));
  rec(`${tag}.goto.identifier.bzl`, await goto(rb, find(rb.text, "implementation = _test_codegen_directory_py_impl", 20)));
  rec(`${tag}.goto.loadedAlias.bzl`, await goto(rb, find(rb.text, "RulesPythonPyInfo(", 3)));
  rec(`${tag}.goto.label.external`, await goto(py, find(t, '"@rules_python//python:defs.bzl"', 5)));
  rec(`${tag}.goto.label.srcFile`, await goto(py, find(t, '"bin.py"', 2)));
  rec(`${tag}.documentLinks.python/BUILD`, short(await d.tryCall("lsp_document_links", { doc: py.id }), 1500));

  // document highlights + selection ranges (extra)
  rec(`${tag}.documentHighlights`, short(await d.tryCall("lsp_document_highlights", { doc: rb.id, pos: find(rb.text, "output_files", 2) }), 600));

  // rename
  rec(`${tag}.rename.prepare.target`, await d.tryCall("lsp_prepare_rename", { doc: py.id, pos: find(t, 'name = "library"', 9) }));
  const ren1 = await d.tryCall("lsp_rename", { request: d.nextReq(), doc: py.id, pos: find(t, 'name = "library"', 9), newName: "library2" });
  rec(`${tag}.rename.target`, short(ren1, 3000));
  rec(`${tag}.rename.prepare.local`, await d.tryCall("lsp_prepare_rename", { doc: rb.id, pos: find(rb.text, "def setup_init_file", 6) }));
  rec(`${tag}.rename.local`, short(await d.tryCall("lsp_rename", { request: d.nextReq(), doc: rb.id, pos: find(rb.text, "def setup_init_file", 6), newName: "make_init" }), 3000));
  rec(`${tag}.rename.prepare.bzlSymbol`, await d.tryCall("lsp_prepare_rename", { doc: rb.id, pos: find(rb.text, "test_codegen_files_py = rule", 2) }));
  rec(`${tag}.rename.bzlSymbol`, short(await d.tryCall("lsp_rename", { request: d.nextReq(), doc: rb.id, pos: find(rb.text, "test_codegen_files_py = rule", 2), newName: "codegen_files_py" }), 3000));

  // diagnostics on an unsaved edit with known problems (root BUILD.bazel)
  const bad = [
    'filegroup(name = "a", srcs = glob(["nothing/*.xyz"], allow_empty = False))',
    'load("//python/rules:rules.bzl", "does_not_exist")',
    'filegroup(name = "b", bogus_attr = 1)',
    'undefined_symbol_xyz(name = "c")',
    'def f():',
    '    pass',
    'x = "unterminated',
    '',
  ].join("\n");
  let m = await mark();
  await setText(root, bad);
  rec(`${tag}.diagnostics.onEdit`, fmtDiag(await diagnostics(join(WS, "BUILD.bazel"), m, 10000, (it) => it.length > 0)));
  // syntax error recovery
  m = await mark();
  await setText(root, 'filegroup(\n    name = "a",\n    srcs = [\n)\n');
  rec(`${tag}.diagnostics.syntax`, fmtDiag(await diagnostics(join(WS, "BUILD.bazel"), m, 10000, (it) => it.length > 0)));
  // code actions on the glob/unknown-arg problems
  await setText(root, 'filegroup(name = "b", bogus_attr = 1)\n');
  await sleep(800);
  rec(`${tag}.codeActions.unknownArg`, short(await d.tryCall("lsp_code_actions", { doc: root.id, range: { start: { line: 0, col: 22 }, end: { line: 0, col: 32 } }, only: [] }), 1500));
  m = await mark();
  await setText(root, "# Root package of the ws-multilang fixture (intentionally without targets).\n");
  rec(`${tag}.diagnostics.afterRevert`, fmtDiag(await diagnostics(join(WS, "BUILD.bazel"), m, 6000, (it) => it.length === 0)));
}

// ---------------------------------------------------------------- 2b. .bazelproject / .bazelrc / .bazelversion
async function otherLanguages(tag) {
  const pv = await open(".bazelproject");
  const pvt = pv.text;
  rec(`${tag}.bazelproject.cleanDiagnostics`, fmtDiag(await diagnostics(join(WS, ".bazelproject"), 0, 6000)));
  rec(`${tag}.bazelproject.highlights`, decodeHighlights(pvt, await d.call("doc_highlights", { doc: pv.id })).slice(0, 40));
  rec(`${tag}.bazelproject.outline`, short(await d.tryCall("doc_outline", { doc: pv.id }), 800));
  const pvEdit = pvt + "\n\ntargets:\n  //py\n\n";
  const s = await setText(pv, pvEdit);
  rec(`${tag}.bazelproject.completion.section`, (await completion(pv, posOf(s.text, s.text.length))).labels);
  rec(`${tag}.bazelproject.completion.directories`, (await completion(pv, find(s.text, "  .\n", 2))).labels?.slice(0, 40));
  rec(`${tag}.bazelproject.completion.targets`, (await completion(pv, find(s.text, "  //py\n", 6))).labels?.slice(0, 40));
  rec(`${tag}.bazelproject.completion.boolean`, (await completion(pv, find(s.text, "derive_targets_from_directories: true", 33))).labels);
  rec(`${tag}.bazelproject.hover.section`, await hover(pv, find(s.text, "derive_targets_from_directories", 3)));
  rec(`${tag}.bazelproject.hover.import_depth`, await hover(pv, find(s.text, "import_depth", 3)));
  let m = await mark();
  await setText(pv, pvt + "\nunknown_section_xyz: 1\ndirectories:\n  no_such_dir\nderive_targets_from_directories: maybe\n");
  rec(`${tag}.bazelproject.diagnostics.onEdit`, fmtDiag(await diagnostics(join(WS, ".bazelproject"), m, 10000, (it) => it.length > 0)));
  await sleep(500);
  rec(`${tag}.bazelproject.codeActions`, short(await d.tryCall("lsp_code_actions", { doc: pv.id, range: { start: { line: 12, col: 0 }, end: { line: 13, col: 0 } }, only: [] }), 1200));
  await setText(pv, pvt);

  const rc = await open(".bazelrc");
  const rct = rc.text;
  rec(`${tag}.bazelrc.cleanDiagnostics`, fmtDiag(await diagnostics(join(WS, ".bazelrc"), 0, 6000)));
  rec(`${tag}.bazelrc.highlights`, decodeHighlights(rct, await d.call("doc_highlights", { doc: rc.id })).filter((x) => !x.endsWith("=comment")).slice(0, 40));
  const rcEdit = rct + "\nbu\nbuild --enable_pl\nbuild:ci --keep_going\ntest --config=\n";
  const s2 = await setText(rc, rcEdit);
  rec(`${tag}.bazelrc.completion.command`, (await completion(rc, find(s2.text, "\nbu\n", 3))).labels?.slice(0, 40));
  rec(`${tag}.bazelrc.completion.flag`, (await completion(rc, find(s2.text, "--enable_pl\n", "--enable_pl".length))).labels?.slice(0, 40));
  rec(`${tag}.bazelrc.completion.config`, (await completion(rc, find(s2.text, "--config=\n", "--config=".length))).labels?.slice(0, 40));
  rec(`${tag}.bazelrc.hover.flag`, await hover(rc, find(s2.text, "--enable_platform_specific_config", 5)));
  rec(`${tag}.bazelrc.documentLinks`, short(await d.tryCall("lsp_document_links", { doc: rc.id }), 800));
  rec(`${tag}.bazelrc.goto.tryImport`, await goto(rc, find(s2.text, "%workspace%/user.bazelrc", 15)));
  let m2 = await mark();
  await setText(rc, rct + "\nbuild --no_such_flag_xyz\nbuild --experimental_no_such\nfrobnicate --keep_going\n");
  rec(`${tag}.bazelrc.diagnostics.onEdit`, fmtDiag(await diagnostics(join(WS, ".bazelrc"), m2, 10000, (it) => it.length > 0)));
  await setText(rc, rct);

  const bv = await open(".bazelversion");
  rec(`${tag}.bazelversion.cleanDiagnostics`, fmtDiag(await diagnostics(join(WS, ".bazelversion"), 0, 6000)));
  rec(`${tag}.bazelversion.highlights`, decodeHighlights(bv.text, await d.call("doc_highlights", { doc: bv.id })));
  const s3 = await setText(bv, "");
  rec(`${tag}.bazelversion.completion`, (await completion(bv, { line: 0, col: 0 })).labels?.slice(0, 20));
  let m3 = await mark();
  await setText(bv, "not a version!!\n");
  rec(`${tag}.bazelversion.diagnostics.onEdit`, fmtDiag(await diagnostics(join(WS, ".bazelversion"), m3, 10000, (it) => it.length > 0)));
  await setText(bv, "8.2.0\n");
  void s3;
}

// ---------------------------------------------------------------- 2c. buildifier
async function formatting(tag) {
  const root = await open("BUILD.bazel");
  const ugly = 'filegroup(name="x",srcs=["b.txt","a.txt"],visibility=["//visibility:public"])\n';
  await setText(root, ugly);
  const f = await d.tryCall("lsp_format", { doc: root.id, range: null, options: { tabSize: 4, insertSpaces: true } });
  rec(`${tag}.format.BUILD`, short(f, 1500));
  const rb = await open("python/rules/rules.bzl");
  rec(`${tag}.format.rules.bzl`, short(await d.tryCall("lsp_format", { doc: rb.id, range: null, options: { tabSize: 4, insertSpaces: true } }), 1500));
  const mod = await open("MODULE.bazel");
  rec(`${tag}.format.MODULE.bazel`, short(await d.tryCall("lsp_format", { doc: mod.id, range: null, options: { tabSize: 4, insertSpaces: true } }), 1500));
  await setText(root, "# Root package of the ws-multilang fixture (intentionally without targets).\n");
  rec(`${tag}.format.pluginLog`, (await d.log("buildifier|format")).lines.slice(-10));
}

// ---------------------------------------------------------------- adoption + warm-up
async function adopt() {
  const m = await mark();
  const path = join(WS, "python/BUILD");
  await d.call("plugin_set_active_file", { path, editor: { path, language: "starlark", selections: [{ start: { line: 0, col: 0 }, end: { line: 0, col: 0 } }], visibleLines: [0, 40] } });
  await sleep(4000);
  const evs = (await eventsSince(m)).filter((e) => e.method === "plugin").map((e) => e.params.event);
  rec("adopt.pluginEvents", evs.map((e) => short(e, 400)));
  rec("adopt.statusItems", evs.filter((e) => /status/i.test(e.type)).map((e) => short(e, 800)));
  rec("adopt.notifications", evs.filter((e) => e.type === "notification").map((e) => short(e, 800)));
  rec("adopt.pluginWarnings", await pluginWarnings());
  rec("adopt.view", short(await d.tryCall("plugin_view_render", { pluginId: PLUGIN, view: "targets", viewport: null, doc: null, editor: null }), 1500));
}
async function waitSync() {
  const r = await d.wait({ type: "outputChanged", contains: "target graph:", timeoutMs: 900_000 });
  const out = (await eventsSince(0)).filter((e) => e.params?.event?.type === "outputChanged").map((e) => e.params.event);
  const last = out[out.length - 1];
  rec("sync.done", r.ok);
  rec("sync.outputTail", (last?.text ?? "").split("\n").filter((l) => l.startsWith("[gleisdreieck]")).slice(-20));
  rec("sync.view", short(await d.tryCall("plugin_view_render", { pluginId: PLUGIN, view: "targets", viewport: null, doc: null, editor: null }), 1500));
}

const t0 = Date.now();
try {
  if (phase === "pre" || phase === "all") { await install(); await starlark("pre"); await otherLanguages("pre"); await formatting("pre"); }
  if (phase === "adopt" || phase === "all") { await adopt(); }
  if (phase === "post" || phase === "all") { await waitSync(); await starlark("post"); rec("post.pluginWarnings", await pluginWarnings()); }
} catch (e) {
  rec("error", String(e?.stack ?? e));
}
rec("elapsedMs", Date.now() - t0);
writeFileSync(join(OUT, `${phase}.json`), JSON.stringify(R, null, 2));
console.log(JSON.stringify(R, null, 1));
