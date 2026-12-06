// The plugin package as the desktop would hand it to a server: files + digest (code plugins,
// `plugin_sync_packages`) and the resolved language definitions (`plugin_sync_languages`).

import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { blake3 } from "@noble/hashes/blake3";
import { parse as parseToml } from "smol-toml";

// Mirrors what a packaged plugin ships: everything except the Rust sources and build files of
// plugin/ (the host only needs the manifest, wasm and contributed assets).
const EXCLUDE_TOP = new Set(["src", "Cargo.toml", "target", "node_modules", ".openidea-plugin"]);

export function readManifest(dir) {
  return parseToml(readFileSync(join(dir, "plugin.toml"), "utf8"));
}

export function readPackage(dir, include) {
  const manifest = readManifest(dir);
  const id = manifest.id;
  if (!id) throw new Error(`${dir}/plugin.toml: no id`);
  const rels = [];
  const walk = (d) => {
    for (const name of readdirSync(d)) {
      const abs = join(d, name);
      const rel = relative(dir, abs).split(sep).join("/");
      if (!rel.includes("/") && EXCLUDE_TOP.has(name)) continue;
      if (name.startsWith(".")) continue;
      const st = statSync(abs);
      if (st.isDirectory()) walk(abs);
      else if (st.isFile() && (!include || include(rel))) rels.push(rel);
    }
  };
  walk(dir);
  const files = rels.map((rel) => ({ rel, data: readFileSync(join(dir, rel)) }));
  return { id, manifest, files, digest: packageDigest(files) };
}

// ide_extension::ledger::package_hash: blake3 over the sorted, deduplicated package-relative paths
// (Path ordering = component-wise) of `<path>\0<bytes>\0`, plugin.toml included.
export function packageDigest(files) {
  const all = [...files];
  if (!all.some((f) => f.rel === "plugin.toml")) throw new Error("plugin.toml missing");
  const cmp = (a, b) => {
    const x = a.split("/");
    const y = b.split("/");
    for (let i = 0; i < Math.min(x.length, y.length); i++) {
      const c = Buffer.compare(Buffer.from(x[i]), Buffer.from(y[i]));
      if (c) return c;
    }
    return x.length - y.length;
  };
  all.sort((a, b) => cmp(a.rel, b.rel));
  const h = blake3.create({});
  const zero = new Uint8Array([0]);
  for (const f of all) {
    h.update(new TextEncoder().encode(f.rel));
    h.update(zero);
    h.update(f.data);
    h.update(zero);
  }
  return Buffer.from(h.digest()).toString("hex");
}

/**
 * `[[contributes.languages]]` as `RemoteLanguage`s ({plugin, language: LanguageConfig, granted}).
 * `LanguageConfig` is serde kebab-case, so the TOML keys carry over unchanged. `granted`: the
 * `process:` programs the definition itself starts that were granted (none for ours: buildifier
 * runs through the code plugin's formatting provider).
 */
export function pluginLanguages(dir, grantedPrograms = []) {
  const manifest = readManifest(dir);
  const out = [];
  for (const entry of manifest.contributes?.languages ?? []) {
    const language = entry.path ? parseToml(readFileSync(join(dir, entry.path), "utf8")) : { ...entry };
    delete language.path;
    out.push({ plugin: manifest.id, language, granted: grantedPrograms });
  }
  return out;
}
