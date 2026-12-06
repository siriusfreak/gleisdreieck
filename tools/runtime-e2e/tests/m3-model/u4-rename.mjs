#!/usr/bin/env node
// u4-rename.mjs <port> <ws>: U-4. Asks the IDE for Starlark renames (`lsp_rename`, which merges the plugin's
// `rename` provider with the IDE's own indexer-based rename) and checks the returned WorkspaceEdit for duplicate or
// overlapping edits per file. The edit is only computed here, not applied.
import { join } from "node:path";
import { Daemon } from "./client.mjs";

const [port, ws] = process.argv.slice(2);
const d = new Daemon(Number(port));
const cases = [
  // [file, 0-based line, col, newName, what]
  ["python/rules/rules.bzl", 111, 6, "_files_impl2", "private impl function (same file)"],
  ["python/rules/rules.bzl", 159, 2, "codegen_files_py2", "public rule (loaded by python/generated/BUILD)"],
  ["python/generated/BUILD", 11, 3, "codegen_files_py3", "the same rule from its call site in BUILD (line 12)"],
];
const out = [];
for (const [file, line, col, newName, what] of cases) {
  const doc = await d.open(join(ws, file));
  let r;
  try {
    r = await d.invoke("lsp_rename", { request: d.req++, doc: doc.id, pos: { line, col }, newName });
  } catch (e) {
    out.push({ what, error: e.message });
    continue;
  }
  const files = {};
  const edit = r.edit ?? {};
  const add = (path, e) => (files[path] ??= []).push(`${e.range.start.line}:${e.range.start.col}-${e.range.end.line}:${e.range.end.col}=${e.new_text ?? e.newText}`);
  for (const [k, v] of Object.entries(edit.changes ?? {})) for (const e of v) add(k, e);
  for (const f of edit.files ?? []) for (const e of f.edits ?? []) add(f.path, e);
  for (const dc of edit.documentChanges ?? edit.document_changes ?? []) for (const e of dc.edits ?? []) add(dc.path ?? dc.textDocument?.uri ?? dc.uri, e);
  const dup = Object.fromEntries(Object.entries(files).map(([k, v]) => [k, v.length - new Set(v).size]));
  out.push({ what, preview: r.preview ?? null, incomplete: r.incomplete, files, duplicates: dup });
}
console.log(JSON.stringify(out, null, 2));
