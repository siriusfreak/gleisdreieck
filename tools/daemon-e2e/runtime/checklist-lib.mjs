// checklist-lib.mjs — pure helpers of checklist.mjs (the §13.3 runtime checklist), tested by checklist-lib.test.mjs
// (`node --test`, also run from `cargo test -p daemon-e2e`).
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";

/** 16 lowercase hex digits of FNV-1a 64 over the UTF-8 bytes (= `gd_core::fnv1a64` + `hex16`, `gd_proto::paths::hash16`). */
export function hash16(s) {
  let h = 0xcbf29ce484222325n;
  for (const b of Buffer.from(s, "utf8")) {
    h ^= BigInt(b);
    h = (h * 0x100000001b3n) & 0xffffffffffffffffn;
  }
  return h.toString(16).padStart(16, "0");
}

/** `w12` of a canonical workspace root: the name of its socket and lock in the run directory (§3.2). */
export const hash12 = (ws) => hash16(ws).slice(0, 12);

const alive = (pid) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

/**
 * The live daemon lock of THIS workspace (`<runDir>/<w12>.lock`), or null. Locks of other roots in the same run
 * directory never count (a daemon of another root must not make an `ensure` or re-selection check pass).
 */
export function lockFor(runDir, ws) {
  const f = join(runDir, `${hash12(ws)}.lock`);
  if (!existsSync(f)) return null;
  try {
    const j = JSON.parse(readFileSync(f, "utf8"));
    return j.pid && alive(j.pid) ? j : null;
  } catch {
    return null;
  }
}

/** The daemon log of THIS workspace (`<cache>/gleisdreieck/ws/<w16>/log/daemon.log`, §3.2, §5.11). */
export const daemonLogPath = (userHome, ws) => join(userHome, ".cache/gleisdreieck/ws", hash16(ws), "log/daemon.log");

const isFile = (p) => {
  try {
    return statSync(p).isFile();
  } catch {
    return false;
  }
};

/**
 * A BUILD file of the workspace (relative path) for the editor phases: `java/BUILD`, `BUILD.bazel` or `BUILD` at the
 * root, else the first one found below. Only regular files: on a case-insensitive file system (APFS) `BUILD` also
 * names a `build/` directory.
 */
export function pickBuild(ws) {
  for (const c of ["java/BUILD", "BUILD.bazel", "BUILD"]) if (isFile(join(ws, c))) return c;
  const walk = (d, depth) => {
    let entries;
    try {
      entries = readdirSync(join(ws, d), { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    } catch {
      return null;
    }
    for (const n of entries) {
      if (n.name.startsWith(".") || n.name.startsWith("bazel-")) continue;
      const rel = d ? `${d}/${n.name}` : n.name;
      if (n.isFile() && (n.name === "BUILD.bazel" || n.name === "BUILD") && d) return rel;
    }
    for (const n of entries) {
      if (n.name.startsWith(".") || n.name.startsWith("bazel-") || !n.isDirectory() || depth >= 6) continue;
      const r = walk(d ? `${d}/${n.name}` : n.name, depth + 1);
      if (r) return r;
    }
    return null;
  };
  return walk("", 0);
}

/**
 * Host lines that report a crash or trap of the plugin instance (`crashed (1), restarting in 1s: timed out after
 * 500ms plugin=<id>`, a trap, the instance marked Failed).
 */
export const hostCrashes = (lines, pluginId) =>
  lines.filter((l) => l.includes(pluginId) && /crashed \(|restarting in|timed out after|\btrap|state.*Failed|Failed state/i.test(l));

/**
 * §13.3 items this setup cannot verify (reported as SKIP, never as PASS): item 1 needs the desktop client's
 * install-approval page (host mode has none: the client is the consent authority); item 8 needs an SSH host.
 */
export function notVerifiable({ hostMode = true, sshHost = null } = {}) {
  const out = [];
  if (hostMode) {
    out.push({
      item: 1,
      name: "1-approval-page",
      why: "host mode (`openidea-server --stdio`) has no install-approval page; only the package acceptance and the process: pin in grants.json are checked",
    });
  }
  if (!sshHost) out.push({ item: 8, name: "8-remote-ssh", why: "no SSH host configured (remote project over SSH)" });
  return out;
}

/**
 * The completion prefix of the editor rounds (gate round 2, G2-8): `//<package of the BUILD file>:`, completed only
 * from the index (`label.complete` in daemon mode, Target items). Neither `"//` (packages only, which the plugin's
 * daemon mode drops, and package files, which large projects no longer list) nor `":` (also answered from the
 * buffer's own rule names, so it is no sign of daemon service) works as the "service again" signal.
 */
export function completionPrefix(buildRel) {
  const i = buildRel.lastIndexOf("/");
  return `//${i < 0 ? "" : buildRel.slice(0, i)}:`;
}

/**
 * Completion items that come from the index: target labels under `prefix` with the index candidates' sort key
 * (`3_<label>`, gd-starlark-sema) or, when the host drops the sort key, a rule kind as detail. Package files (no rule
 * kind) and the buffer's own names never count.
 */
export function indexTargetItems(reply, prefix) {
  const items = Array.isArray(reply) ? reply : reply?.items ?? [];
  return items.filter((it) => {
    const label = it?.label ?? "";
    if (!label.startsWith(prefix)) return false;
    const sort = it.sortText ?? it.sort_text ?? it.sort;
    if (typeof sort === "string") return sort.startsWith("3_");
    return typeof it.detail === "string" && it.detail.length > 0;
  });
}

/**
 * A `.bazelproject` limiting the sync to `dirs` (gate round 2, G2-8: without one, a large workspace's default
 * `directories: .` makes the plugin refuse the sync, and `9-sync-ran` fails for a reason outside the checklist).
 */
export function scopeProjectView(dirs) {
  const list = dirs.map((d) => d.trim().replace(/^\/\//, "").replace(/\/+$/, "")).filter((d) => d.length > 0);
  if (!list.length) throw new Error("--scope: no directories");
  return `directories:\n${list.map((d) => `  ${d}\n`).join("")}derive_targets_from_directories: true\n`;
}
