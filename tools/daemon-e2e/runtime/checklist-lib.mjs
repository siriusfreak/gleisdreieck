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

// ------------------------------------------------------------------------------------------------ item 9 attribution
// §13.3 item 9 (gate G4-1): a late provider result (round trip ≥ the host's soft deadline) counts against the plugin
// and the daemon only when their own time could have made it late: the plugin's call time (the host's `prof` lines)
// plus the daemon's editor-class handler time (its `latency` windows) reaches the deadline. The rest of a late round
// trip is spent in the host (queueing, its own `doc_edit`/LSP work) and is reported as a host-side stall.

/** Host request → plugin calls it can run (the `prof` call names); a request not listed may run any call. */
export const PROVIDER_CALLS = {
  lsp_completion: ["completion"],
  lsp_hover: ["hover"],
  plugin_language_visuals: ["gutter_actions", "injections", "diagnostics"],
  doc_edit: ["diagnostics"],
};

const ANSI = /\x1b\[[0-9;]*m/g;

/**
 * The host's per-window plugin profile lines (`<plugin>: prof 10.2s calls [name:n=N,sum=S,max=M …] spans […]`,
 * `ide_plugin::wit_host` at debug): `{ start, end, calls: { name: { n, sum, max } } }`, times in ms since the epoch
 * (the line's UTC stamp is the window's end). `plugin` filters by the plugin's log name when given.
 */
export function parseProfLines(lines, plugin) {
  const out = [];
  for (const raw of lines) {
    const l = raw.replace(ANSI, "");
    const m = l.match(/^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z)\s.*?(\S+): prof ([\d.]+)s calls \[([^\]]*)\]/);
    if (!m || (plugin && m[2] !== plugin)) continue;
    const end = Date.parse(m[1]);
    const calls = {};
    for (const c of m[4].trim().split(/\s+/).filter(Boolean)) {
      const k = c.match(/^([\w.]+):n=(\d+),sum=([\d.]+),max=([\d.]+)$/);
      if (k) calls[k[1]] = { n: +k[2], sum: +k[3], max: +k[4] };
    }
    out.push({ start: end - Math.round(+m[3] * 1000), end, calls });
  }
  return out;
}

/**
 * The daemon's latency windows (`YYYY-MM-DD HH:MM:SS.mmm [n] latency (60 s): … editor n=… p99≤X >3ms=A >5ms=B; …`
 * followed by `  slow <method> <total> ms: …` lines; the stamp is UTC and ends the window): `{ start, end,
 * editorMaxMs }`, the editor-class handler time bound of the window: the slowest listed request, else 3 ms when no
 * editor request passed 3 ms (5 ms when none passed 5 ms), else the window's p99 bound; 0 without editor requests.
 */
export function parseDaemonLatency(text) {
  const out = [];
  let cur = null;
  for (const l of text.split("\n")) {
    const m = l.match(/^(\d{4}-\d\d-\d\d) (\d\d:\d\d:\d\d\.\d{3}) \[\d+\] latency \((\d+) s\): (.*)$/);
    if (m) {
      const end = Date.parse(`${m[1]}T${m[2]}Z`);
      const ed = m[4].match(/(?:^|; )editor n=(\d+) p50≤[\d.inf]+(?:ms)? p99≤([\d.]+|inf)(?:ms)? >3ms=(\d+) >5ms=(\d+)/);
      let bound = 0;
      if (ed) bound = +ed[3] === 0 ? 3 : +ed[4] === 0 ? 5 : ed[2] === "inf" ? Infinity : +ed[2];
      cur = { start: end - +m[3] * 1000, end, editorMaxMs: bound, slow: [] };
      out.push(cur);
      continue;
    }
    const s = cur && l.match(/^\s+slow (\S+) ([\d.]+) ms:/);
    if (s) {
      cur.slow.push({ method: s[1], ms: +s[2] });
      cur.editorMaxMs = Math.max(...cur.slow.map((x) => x.ms));
    } else if (!/^\s/.test(l)) {
      cur = null;
    }
  }
  return out;
}

/**
 * Attribution of late provider round trips (`rtts`: `{ name, ms, at }`, `at` = end of the call, ms since the epoch).
 * Per late call: `pluginMs` = the sum, over the plugin calls the request can run plus a tick (`handle_events`) it may
 * have queued behind, of the largest such call in the profile windows overlapping the round trip; `daemonMs` = the
 * largest editor-class handler time bound of the overlapping daemon windows. Attributable when `pluginMs + daemonMs ≥
 * softMs`, or when no profile or daemon window covers the call (unknown counts against us). `exclude` names calls that are not
 * provider results (`doc_edit`): they are reported, never counted.
 */
export function attributeLate(rtts, prof, lat, { softMs = 50, exclude = ["doc_edit"] } = {}) {
  const overl = (w, a, b) => w.start <= b && w.end >= a;
  const late = [];
  for (const r of rtts) {
    if (r.ms < softMs) continue;
    const a = (r.at ?? 0) - r.ms;
    const b = r.at ?? 0;
    const ws = prof.filter((w) => overl(w, a, b));
    const kinds = PROVIDER_CALLS[r.name];
    let pluginMs = 0;
    if (ws.length) {
      const names = new Set(kinds ? [...kinds, "handle_events"] : ws.flatMap((w) => Object.keys(w.calls)));
      for (const n of names) pluginMs += Math.max(0, ...ws.map((w) => w.calls[n]?.max ?? 0));
    }
    const dws = lat.filter((w) => overl(w, a, b));
    const daemonMs = Math.max(0, ...dws.map((w) => w.editorMaxMs));
    const provider = !exclude.includes(r.name);
    const unknown = ws.length === 0 ? "no plugin profile window" : dws.length === 0 ? "no daemon latency window" : "";
    const attributable = provider && (unknown !== "" || pluginMs + daemonMs >= softMs);
    late.push({
      name: r.name,
      ms: +r.ms.toFixed(1),
      at: new Date(b).toISOString(),
      pluginMs: +pluginMs.toFixed(1),
      daemonMs: +daemonMs.toFixed(2),
      provider,
      attributable,
      why: !provider ? "not a provider result" : unknown ? `${unknown} (unknown: counted)` : attributable ? "plugin + daemon ≥ deadline" : "host-side stall",
    });
  }
  return {
    late: late.filter((x) => x.provider).length,
    attributable: late.filter((x) => x.attributable).length,
    hostStalls: late.filter((x) => x.provider && !x.attributable).length,
    calls: late,
  };
}

/**
 * §13.3 item 3 ("reopen → reconnect, no re-index"): the index work in the daemon log after the close (`after`) that
 * repeats work done before it (`before`): a full T1 of the main repository (`//...`), a full T1 of an external
 * repository already indexed before (`@@repo//...`), and the shard lines of those runs. The first, lazy index of an
 * external repository (`indexExternalRepos = onDemand`: the reopened editor named `@repo`, or the output base became
 * known only now) is no re-index. Shard lines of a run that has not committed yet count (its repository is unknown).
 */
export function reindexLines(before, after) {
  const full = /index: full T1 (\S+) committed/;
  const done = new Set(before.split("\n").map((l) => l.match(full)?.[1]).filter(Boolean));
  const out = [];
  let shards = [];
  for (const l of after.split("\n")) {
    if (/index: shard /.test(l)) {
      shards.push(l);
      continue;
    }
    const m = l.match(full);
    if (!m) continue;
    if (m[1] === "//..." || done.has(m[1])) out.push(...shards, l);
    shards = [];
    done.add(m[1]);
  }
  return [...out, ...shards];
}
