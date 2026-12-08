#!/usr/bin/env node
// checklist.mjs — the §13.3 runtime checklist of docs/DESIGN-v3-daemon.md (WP31) on the REAL OpenIDEA nightly in host
// mode (`openidea-server --stdio`, docs/runtime-harness.md): our plugin (daemon client, WP25/WP26) and the daemon
// started by the plugin through the launcher (`process.start("gleisdreieck-daemon", ["ensure", …])`).
//
//   node tools/daemon-e2e/runtime/checklist.mjs --ws <workspace> --home <server home> --pkg <plugin package dir>
//        --bin <dir with gleisdreieck-daemon + gleisdreieckd> --user-home <short HOME> [--phases a,b,…]
//        [--out <report.json>] [--alt-launcher <file>] [--idle-s 330] [--stop-s 30] [--scope <dir>,<dir>…]
//        [--complete-prefix //<pkg>:]
//
// The server runs with HOME=<user-home> (so `ipc:~/.cache/gleisdreieck/run/*` and the daemon's run directory are
// private to the test) and PATH=<bin>:/opt/homebrew/bin:… (`process:gleisdreieck-daemon` pins the launcher there).
// --scope writes `<ws>/.bazelproject` (`directories:` + derive_targets_from_directories) for the run and restores the
// previous file afterwards; without a scope a large workspace's default `directories: .` makes the plugin refuse the
// sync (`9-sync-ran`). The "service" signal of the editor rounds is the number of index target items completing
// `srcs = ["//<pkg>:` (default: the package of the edited BUILD file), which only the index answers.
// Phases (default: all but `unpinned`, which needs its own server):
//   install    item 1: package with `ipc:` + `process:gleisdreieck-daemon` accepted; the pin recorded in grants.json
//   ensure     item 2: first BUILD file → the plugin's tick runs `ensure` → daemon detached (ppid 1, own group), the
//              launcher gone (the host killed its group), no plugin call blocked (provider round trips)
//   editor     item 9: completion / hover / diagnostics / gutters round trips with the daemon idle
//   sync       item 9: the same while the plugin's Sync (T2) runs; "late" = a provider round trip ≥ the host's 50 ms
//              soft deadline (`ide_plugin::Limits::edit_soft`), the only way a result is dropped (Settings › Plugins
//              "slow calls"; `plugin_list` is not available remotely). Item 9 counts the late results attributable to
//              the plugin or the daemon (gate G4-1, §13.3): the plugin's call time from the host's `prof` lines plus
//              the daemon's editor-class handler time from its `latency` windows reaches the deadline (an upper
//              bound; a call no window covers counts). The other late results are host-side stalls: reported
//              (`hostStalls`, every late call with its split), not counted
//   stop-cont  item 10: SIGSTOP the daemon while typing for --stop-s seconds: no trap, answers, no Failed; SIGCONT →
//              service again
//   reopen     item 3: close_project → daemon keeps running; open_project → reconnect on the first call, no re-index
//   upgrade    item 5: engine file replaced while a sync runs → re-exec at idle with the same pid, plugin reconnects
//   idle       item 4: no calls for --idle-s seconds (instance reclaimed) → the next action reconnects (same daemon)
//   pin        item 6: launcher replaced → host refuses the start → PinChanged notification text
//   unpinned   item 7: (own server) grant given before the launcher exists on PATH → Unpinned text; re-selecting the
//              grant (plugin_sync_packages again) → daemon mode
// Prints one line per check and writes a JSON report. Exit 1 when a check failed. Items this setup cannot verify (1:
// no approval page in host mode; 8: no SSH host) are printed as SKIP and listed under `notVerified`, never as PASS.
// Every phase also fails on a host crash/trap line of the plugin since the phase began (the host restarts a crashed
// instance, so a reconnect alone does not show it).
import { execFileSync, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = join(HERE, "../../..");
const { StdioHost } = await import(join(ROOT, "tools/runtime-e2e/lib/stdio-host.mjs"));
const { readManifest } = await import(join(ROOT, "tools/runtime-e2e/lib/package.mjs"));
const { attributeLate, completionPrefix, daemonLogPath, hostCrashes, indexTargetItems, lockFor, notVerifiable, parseDaemonLatency, parseProfLines, pickBuild, reindexLines, scopeProjectView } = await import(
  join(HERE, "checklist-lib.mjs")
);

const argv = process.argv.slice(2);
const opt = (n, d) => (argv.indexOf(`--${n}`) >= 0 ? argv[argv.indexOf(`--${n}`) + 1] : d);
// The physical path (macOS: /tmp -> /private/tmp): the daemon keys roots by the canonical workspace path, so a
// symlinked spelling here would make `status --project` report another root (NeverSynced) and the checks false-fail.
const wsArg = opt("ws");
const ws = wsArg && existsSync(wsArg) ? realpathSync(wsArg) : wsArg;
const home = opt("home");
const pkg = opt("pkg");
const bin = opt("bin");
const userHome = opt("user-home");
if (!ws || !home || !pkg || !bin || !userHome) {
  console.error("usage: checklist.mjs --ws <ws> --home <home> --pkg <pkg> --bin <bin> --user-home <dir> [--phases …]");
  process.exit(2);
}
const ALL = ["install", "ensure", "editor", "sync", "stop-cont", "reopen", "upgrade", "idle", "pin"];
const phases = (opt("phases") ?? ALL.join(",")).split(",");
const out = opt("out", join(home, "checklist.json"));
const server = opt("server", process.env.OPENIDEA_SERVER ?? `${process.env.HOME}/Downloads/openidea-nightly-20261205/openidea-server`);
const SOFT_MS = 50; // ide_plugin::Limits::default().edit_soft
const PLUGIN = readManifest(pkg).id;
const caps = readManifest(pkg).capabilities ?? {};
const granted = [...(caps.required ?? []), ...(caps.optional ?? [])];
const userPath = `${bin}:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin`;
const userEnv = {
  HOME: userHome,
  PATH: userPath,
  BAZELISK_HOME: process.env.BAZELISK_HOME ?? `${process.env.HOME}/Library/Caches/bazelisk`,
  GLEISDREIECK_ENGINE_CHECK_MS: opt("engine-check-ms", "2000"),
};

const report = { ws, home, userHome, phases, checks: [], numbers: {} };
const check = (name, ok, detail) => {
  report.checks.push({ name, ok: !!ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"} ${name}: ${typeof detail === "string" ? detail : JSON.stringify(detail)}`.slice(0, 600));
};
const num = (k, v) => (report.numbers[k] = v);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const pev = (e) => (e.method === "plugin" ? e.params?.event : undefined);

// ------------------------------------------------------------------------------------------------ daemon facts

const runDir = join(userHome, ".cache/gleisdreieck/run");
// The daemon of THIS root only (`run/<w12>.lock`): a daemon of another root must not make a check pass.
const lockInfo = () => lockFor(runDir, ws);
const alive = (pid) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};
const psRow = (pid) => {
  const r = spawnSync("ps", ["-o", "pid=,ppid=,pgid=,stat=,comm=", "-p", String(pid)], { encoding: "utf8" });
  const [p, ppid, pgid, stat, ...comm] = r.stdout.trim().split(/\s+/);
  return p ? { pid: +p, ppid: +ppid, pgid: +pgid, stat, comm: comm.join(" ") } : null;
};
const procs = (re) =>
  spawnSync("ps", ["-axo", "pid=,ppid=,pgid=,command="], { encoding: "utf8" })
    .stdout.split("\n")
    .filter((l) => re.test(l) && !/checklist\.mjs|ps -axo/.test(l));
/** `gleisdreieck-daemon status --project <ws>` (CLI client over the socket). */
function daemonStatus() {
  const r = spawnSync(join(bin, "gleisdreieck-daemon"), ["status", "--project", ws], { env: { ...process.env, ...userEnv }, encoding: "utf8", timeout: 10_000 });
  try {
    return JSON.parse(r.stdout.trim().split("\n").pop());
  } catch {
    return { ok: false, raw: r.stdout + r.stderr };
  }
}
/** Sessions other than the `status` CLI client itself (= the plugin's connection). */
const sessions = () => Math.max(0, (daemonStatus().status?.daemon?.sessions ?? 0) - 1);
const builtAt = () => daemonStatus().status?.index?.built_at_ms ?? 0;
const daemonLog = () => {
  const f = daemonLogPath(userHome, ws);
  return existsSync(f) ? readFileSync(f, "utf8") : "";
};
async function until(pred, ms, step = 200) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await pred();
    if (v) return v;
    if (Date.now() > end) return null;
    await sleep(step);
  }
}

// ------------------------------------------------------------------------------------------------ host + editor

function startHost(h0, extraEnv = {}) {
  execFileSync("bash", ["-c", `source "${ROOT}/scripts/runtime/common.sh"; gd_write_settings "$1"`, "_", h0]);
  const logFilter = process.env.OPENIDEA_LOG ?? "info,ide_plugin=debug,ide_host::plugins=debug";
  return new StdioHost({ server, home: h0, logFile: join(h0, "server.log"), trustedRoot: ws, logFilter, env: { ...userEnv, ...extraEnv } }).start();
}

// A BUILD file of the workspace with at least one rule (gutters, completion of labels); never the `build/` directory.
const BUILD = pickBuild(ws);
const PREFIX = opt("complete-prefix", BUILD ? completionPrefix(BUILD) : "//:");

class Editor {
  constructor(h) {
    this.h = h;
    this.rtts = [];
    this.calls = 0;
    this.failures = [];
    this.req = 50_000;
  }
  async open() {
    const path = join(ws, BUILD);
    this.doc = await this.h.invoke("doc_open", { path });
    // The window reports the focused editor (`editor-focused` event): this is how a window adopts the root.
    await this.h.invoke("plugin_set_active_file", {
      path,
      editor: { path, language: "starlark", selections: [{ start: { line: 0, col: 0 }, end: { line: 0, col: 0 } }], visibleLines: [0, 40] },
    });
    this.base = this.doc.text;
    this.text = this.doc.text;
    this.version = this.doc.version;
  }
  async timed(name, f) {
    const t = performance.now();
    try {
      const r = await f();
      this.rtts.push({ name, ms: performance.now() - t, at: Date.now() });
      return r;
    } catch (e) {
      this.rtts.push({ name, ms: performance.now() - t, at: Date.now() });
      // "no running language server supports hover" = no provider result (not a failure of the call).
      if (!/no running language server supports/.test(e.message)) this.failures.push(`${name}: ${e.message}`);
      return null;
    } finally {
      this.calls++;
    }
  }
  async edit(text) {
    const r = await this.timed("doc_edit", () =>
      this.h.invoke("doc_edit", { doc: this.doc.id, baseVersion: this.version, changes: { changes: [{ from: 0, to: this.text.length, insert: text }] } }),
    );
    this.text = text;
    this.version = typeof r === "number" ? r : r?.version ?? (await this.h.invoke("doc_snapshot", { doc: this.doc.id })).version;
  }
  /** One typing round: an edit (diagnostics), completion inside a label string, hover, gutters. */
  async round(i) {
    // A rule attribute with an open label string: completion asks the index (`label.complete` in daemon mode).
    const line = `    srcs = ["${PREFIX}`;
    await this.edit(`${this.base}\nfilegroup(\n    name = "typed_${i}",\n${line}`);
    const pos = { line: this.base.split("\n").length + 2, col: line.length };
    const c = await this.timed("lsp_completion", () => this.h.invoke("lsp_completion", { request: this.req++, doc: this.doc.id, pos, trigger: "/" }));
    // Only items answered by the index count as service (not package files, not the buffer's own names).
    this.lastCompletion = indexTargetItems(c, PREFIX).length;
    this.lastCompletionAll = (Array.isArray(c) ? c : c?.items ?? []).length;
    await this.timed("lsp_hover", () => this.h.invoke("lsp_hover", { request: this.req++, doc: this.doc.id, pos: { line: 1, col: 4 } }));
    await this.timed("plugin_language_visuals", () => this.h.invoke("plugin_language_visuals", { doc: this.doc.id }));
  }
  async reset() {
    await this.edit(this.base);
  }
  stats(from = 0) {
    const v = this.rtts.slice(from).map((x) => x.ms).sort((a, b) => a - b);
    const pct = (p) => (v.length ? v[Math.min(v.length - 1, Math.ceil((p / 100) * v.length) - 1)] : NaN);
    const slow = this.rtts.slice(from).filter((x) => x.ms >= SOFT_MS).map((x) => `${x.name} ${x.ms.toFixed(0)} ms`);
    // Only provider calls have the host's 50 ms soft deadline (a dropped result = a "slow call"); `doc_edit` is a
    // document command whose diagnostics run afterwards.
    const late = this.rtts.slice(from).filter((x) => x.ms >= SOFT_MS && x.name !== "doc_edit").length;
    return { calls: v.length, p50: +pct(50).toFixed(2), p99: +pct(99).toFixed(2), max: +(v[v.length - 1] ?? NaN).toFixed(2), late, slow: slow.slice(0, 8) };
  }
}

const crashedLines = (h, from = 0) => hostCrashes(h.stderr.slice(from), PLUGIN);

/**
 * Item 9 attribution of the late provider results since `from` (round trips) / `logMark` (host stderr lines): waits
 * (at most 75 s, only when something was late) until a plugin `prof` window and a daemon `latency` window cover the
 * last late call, then splits every late call into plugin + daemon time and the host's rest (`attributeLate`).
 */
async function lateAttribution(h, ed, from, logMark) {
  const rtts = ed.rtts.slice(from);
  const lastLate = Math.max(0, ...rtts.filter((r) => r.ms >= SOFT_MS).map((r) => r.at));
  const windows = () => ({ prof: parseProfLines(h.stderr.slice(logMark)), lat: parseDaemonLatency(daemonLog()) });
  if (lastLate > 0) {
    await until(() => {
      const w = windows();
      return w.prof.some((x) => x.end >= lastLate) && w.lat.some((x) => x.end >= lastLate);
    }, 75_000, 1000);
  }
  const w = windows();
  return attributeLate(rtts, w.prof, w.lat, { softMs: SOFT_MS });
}

// ------------------------------------------------------------------------------------------------ phases

async function main() {
  mkdirSync(home, { recursive: true });
  mkdirSync(userHome, { recursive: true, mode: 0o700 });
  for (const s of notVerifiable({ hostMode: true, sshHost: null })) {
    report.notVerified = [...(report.notVerified ?? []), s];
    console.log(`SKIP ${s.name}: ${s.why}`);
  }
  if (phases.includes("unpinned")) {
    await unpinned();
    return;
  }
  // A daemon of an earlier run would make `ensure` a no-op: stop it.
  spawnSync(join(bin, "gleisdreieck-daemon"), ["stop", "--project", ws], { env: { ...process.env, ...userEnv } });
  const h = startHost(home);
  try {
    report.server = await h.initialize();
    await h.openProject(ws);
    await h.syncLanguages(pkg);
    if (phases.includes("install")) {
      const s = await h.syncPackage(pkg, { granted });
      check("1-install", s.report.installed.includes(PLUGIN) && !s.report.failed.length, s.report);
      const grants = JSON.parse(readFileSync(join(home, "data/remote-plugins/grants.json"), "utf8"));
      const flat = JSON.stringify(grants);
      check("1-grants-recorded", flat.includes("ipc:~/.cache/gleisdreieck/run/*") && flat.includes(join(bin, "gleisdreieck-daemon")), {
        note: "host mode: the client is the consent authority (no approval page); the server pins process: to the PATH file",
        pinned: flat.match(/"[^"]*gleisdreieck-daemon[^"]*"/g)?.slice(0, 4),
      });
    } else {
      await h.syncPackage(pkg, { granted });
    }
    const ed = new Editor(h);
    if (phases.includes("ensure")) {
      const crashMark = h.stderr.length;
      const t0 = Date.now();
      await ed.open();
      // The plugin adopts the root on the first provider call; its tick timer runs `ensure`.
      let rounds = 0;
      const lock = await until(async () => {
        await ed.round(rounds++);
        return lockInfo();
      }, 20_000, 250);
      const connected = await until(async () => {
        await ed.round(rounds++);
        return sessions() > 0;
      }, 60_000, 250);
      num("ensure_to_connected_ms", Date.now() - t0);
      const row = lock && psRow(lock.pid);
      const launchers = procs(/gleisdreieck-daemon ensure/);
      check("2-ensure-detached", !!lock && row?.ppid === 1 && row?.pgid === lock.pid && launchers.length === 0, { lock, ps: row, launchersLeft: launchers });
      check("2-connected", !!connected, `daemon sessions ${sessions()} after ${Date.now() - t0} ms; ${rounds} typing rounds`);
      const st = ed.stats();
      const crashes = crashedLines(h, crashMark);
      check("2-no-call-blocked", st.late === 0 && ed.failures.length === 0 && crashes.length === 0, { ...st, failures: ed.failures.slice(0, 5), crashes: crashes.slice(0, 5) });
      report.daemonPid = lock?.pid;
      // Wait for the first index before the editor phases.
      if (connected) await until(async () => daemonStatus().status?.index?.t1_complete, 600_000, 1000);
      num("first_index_ms", Date.now() - t0);
    } else {
      await ed.open();
      await until(async () => (await ed.round(0), sessions() > 0), 60_000, 250);
    }
    if (phases.includes("editor")) {
      const crashMark = h.stderr.length;
      const from = ed.rtts.length;
      for (let i = 0; i < 40; i++) {
        await ed.round(1000 + i);
        await sleep(50);
      }
      const st = ed.stats(from);
      num("editor_idle", st);
      const att = await lateAttribution(h, ed, from, crashMark);
      num("editor_idle_late", att);
      const crashes = crashedLines(h, crashMark);
      check("9-editor-idle", att.attributable === 0 && ed.failures.length === 0 && crashes.length === 0, {
        attributable: att.attributable,
        hostStalls: att.hostStalls,
        ...st,
        lateCalls: att.calls.slice(0, 8),
        completionPrefix: PREFIX,
        lastCompletionIndexItems: ed.lastCompletion,
        lastCompletionItems: ed.lastCompletionAll,
        crashes: crashes.slice(0, 5),
      });
      await ed.reset();
    }
    if (phases.includes("sync")) {
      const crashMark = h.stderr.length;
      const mark = h.events.length;
      const sync = h.runCommand(PLUGIN, "sync").catch((e) => ({ error: e.message }));
      const from = ed.rtts.length;
      const t = Date.now();
      // Type while the T2 sync runs (the daemon's status reports a running sync job).
      let syncing = false;
      let i = 0;
      while (Date.now() - t < 900_000) {
        await ed.round(2000 + i++);
        const st = daemonStatus().status;
        if (st?.running?.kind === "sync" || st?.sync?.t === "Syncing") syncing = true;
        if (syncing && st && !st.running && st.sync?.t !== "Syncing") break;
        if (!syncing && Date.now() - t > 30_000) break;
        await sleep(100);
      }
      const res = await sync;
      const st = ed.stats(from);
      num("editor_during_sync", st);
      const synced = daemonStatus().status?.sync;
      check("9-sync-ran", syncing && synced?.t === "Synced", { command: res, sync: synced, seconds: (Date.now() - t) / 1000 });
      const att = await lateAttribution(h, ed, from, crashMark);
      num("editor_during_sync_late", att);
      const crashes = crashedLines(h, crashMark);
      check("9-zero-late-during-sync", att.attributable === 0 && crashes.length === 0, { attributable: att.attributable, hostStalls: att.hostStalls, ...st, lateCalls: att.calls.slice(0, 8), rounds: i, crashes: crashes.slice(0, 5), notifications: h.events.slice(mark).map(pev).filter((e) => e?.type === "notification").map((e) => e.title) });
      await ed.reset();
    }
    if (phases.includes("stop-cont")) {
      const crashMark = h.stderr.length;
      const pid = lockInfo()?.pid;
      const secs = +opt("stop-s", "30");
      const from = ed.rtts.length;
      process.kill(pid, "SIGSTOP");
      const t = Date.now();
      let i = 0;
      try {
        while (Date.now() - t < secs * 1000) {
          await ed.round(3000 + i++);
          await sleep(150);
        }
      } finally {
        process.kill(pid, "SIGCONT");
      }
      const st = ed.stats(from);
      num("editor_while_stopped", st);
      const crashes = crashedLines(h, crashMark);
      check("10-stopped-no-trap", ed.failures.length === 0 && crashes.length === 0 && st.late === 0, { ...st, rounds: i, crashes: crashes.slice(0, 5), failures: ed.failures.slice(0, 5) });
      // Service again: the plugin's connection still works (or reconnects), completion has items.
      const back = await until(async () => {
        await ed.round(3500 + i++);
        return sessions() > 0 && ed.lastCompletion > 0;
      }, 30_000, 300);
      check("10-cont-service", !!back, `sessions ${sessions()}, index completion items for ${PREFIX} ${ed.lastCompletion} (all ${ed.lastCompletionAll}), daemon pid ${lockInfo()?.pid} (was ${pid})`);
      await ed.reset();
    }
    if (phases.includes("reopen")) {
      const crashMark = h.stderr.length;
      const pid = lockInfo()?.pid;
      const built = builtAt();
      const logMark = daemonLog().length;
      await h.invoke("close_project", {});
      await sleep(3000);
      check("3-daemon-survives-close", alive(pid), `pid ${pid} alive ${alive(pid)}; sessions ${sessions()}`);
      const t = Date.now();
      await h.openProject(ws);
      const ed2 = new Editor(h);
      await ed2.open();
      let i = 0;
      const re = await until(async () => {
        await ed2.round(4000 + i++);
        return sessions() > 0;
      }, 30_000, 100);
      num("reopen_to_connected_ms", Date.now() - t);
      await sleep(3000);
      // `built_at_ms` alone can be 0 on both sides (vacuous): also require that the daemon log shows no repeated T1
      // work after the close: no main-repository T1 (shards or commit) and no second index of an external repository.
      // A first, lazy index of an external repository (`indexExternalRepos = onDemand`) is no re-index (post-release:
      // `@@rules_java+` on ws-multilang, first indexed right after the reopen); it is reported as `lazyExternal`.
      const log = daemonLog();
      const t1Lines = reindexLines(log.slice(0, logMark), log.slice(logMark));
      const lazyExternal = log.slice(logMark).split("\n").filter((l) => /index: full T1 @@/.test(l) && !t1Lines.includes(l));
      // The host restarts a crashed instance, which then reconnects: a reconnect alone does not prove the reopen was
      // clean (gate round 1: "timed out after 500ms" about 1 s after every reopen on R100k).
      const crashes = crashedLines(h, crashMark);
      check("3-reconnect-no-reindex", !!re && lockInfo()?.pid === pid && builtAt() === built && t1Lines.length === 0 && crashes.length === 0, {
        ms: Date.now() - t,
        rounds: i,
        pid: lockInfo()?.pid,
        builtAt: [built, builtAt()],
        t1Lines: t1Lines.slice(0, 4),
        lazyExternal: lazyExternal.slice(0, 4),
        crashes: crashes.slice(0, 5),
        slow: ed2.stats().slow,
      });
      Object.assign(ed, { doc: ed2.doc, base: ed2.base, text: ed2.text, version: ed2.version });
      await ed.reset().catch(() => {});
    }
    if (phases.includes("upgrade")) {
      const crashMark = h.stderr.length;
      const pid = lockInfo()?.pid;
      const engine = join(bin, "gleisdreieckd");
      const before = daemonLog().length;
      const sync = h.runCommand(PLUGIN, "sync").catch((e) => ({ error: e.message }));
      await until(async () => daemonStatus().status?.running, 30_000, 200);
      // A new engine file (new inode, same content): what an install of a newer release does.
      copyFileSync(engine, `${engine}.new`);
      renameSync(`${engine}.new`, engine);
      const t = Date.now();
      await sync;
      let i = 0;
      const restarted = await until(async () => /Restarting|re-exec|from-upgrade|serving/.test(daemonLog().slice(before)) && daemonLog().slice(before).includes("serving"), 240_000, 1000);
      const re = await until(async () => {
        await ed.round(5000 + i++);
        return sessions() > 0;
      }, 60_000, 250);
      const log = daemonLog().slice(before).split("\n").filter((l) => /serving|upgrade|exiting|Restarting/.test(l));
      const crashes = crashedLines(h, crashMark);
      check("5-upgrade-reexec-same-pid", !!restarted && !!re && lockInfo()?.pid === pid && crashes.length === 0, { pid: [pid, lockInfo()?.pid], seconds: (Date.now() - t) / 1000, log, crashes: crashes.slice(0, 5) });
    }
    if (phases.includes("idle")) {
      const pid = lockInfo()?.pid;
      const secs = +opt("idle-s", "330");
      const before = h.stderr.length;
      await sleep(secs * 1000);
      const t = Date.now();
      let i = 0;
      const re = await until(async () => {
        await ed.round(6000 + i++);
        return sessions() > 0 && ed.lastCompletion > 0;
      }, 30_000, 100);
      const reclaimed = h.stderr.slice(before).filter((l) => /reclaim|idle|activate/i.test(l) && l.includes(PLUGIN));
      const crashes = crashedLines(h, before);
      check("4-idle-reconnect", !!re && lockInfo()?.pid === pid && crashes.length === 0, {
        ms: Date.now() - t,
        rounds: i,
        pid: [pid, lockInfo()?.pid],
        completion: { prefix: PREFIX, indexItems: ed.lastCompletion, all: ed.lastCompletionAll },
        hostLog: reclaimed.slice(-4),
        crashes: crashes.slice(0, 5),
      });
    }
    if (phases.includes("pin")) {
      const launcher = join(bin, "gleisdreieck-daemon");
      const alt = opt("alt-launcher");
      spawnSync(launcher, ["stop", "--project", ws], { env: { ...process.env, ...userEnv } });
      await until(async () => !lockInfo(), 15_000, 200);
      const saved = `${launcher}.orig`;
      copyFileSync(launcher, saved);
      try {
        // Without --alt-launcher: the same launcher plus one byte (another file hash; the host refuses it before exec).
        if (alt) copyFileSync(alt, `${launcher}.new`);
        else writeFileSync(`${launcher}.new`, Buffer.concat([readFileSync(saved), Buffer.from([0])]), { mode: 0o755 });
        renameSync(`${launcher}.new`, launcher);
        const mark = h.events.length;
        await h.runCommand(PLUGIN, "daemon-connect").catch(() => {});
        let i = 0;
        const n = await until(async () => {
          await ed.round(7000 + i++);
          return h.events.slice(mark).map(pev).find((e) => e?.type === "notification" && /changed since you approved it/.test(e.title ?? ""));
        }, 60_000, 500);
        check("6-pin-changed", !!n && !lockInfo(), { notification: n && { title: n.title, body: n.body }, hostLog: h.pluginLog(PLUGIN).filter((l) => /changed since/.test(l)).slice(-2) });
      } finally {
        renameSync(saved, launcher);
      }
    }
  } finally {
    report.pluginLogTail = h.pluginLog(PLUGIN).slice(-40);
    await h.stop();
  }
}

// Item 7: the grant is selected before the launcher is on PATH (plugin first, daemon afterwards).
async function unpinned() {
  const late = join(dirname(bin), "bin-late");
  rmSync(late, { recursive: true, force: true });
  mkdirSync(late, { recursive: true });
  spawnSync(join(bin, "gleisdreieck-daemon"), ["stop", "--project", ws], { env: { ...process.env, ...userEnv } });
  const h = startHost(home, { PATH: `${late}:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin` });
  try {
    await h.initialize();
    await h.openProject(ws);
    await h.syncLanguages(pkg);
    const s = await h.syncPackage(pkg, { granted });
    check("7-installed-before-daemon", s.report.installed.includes(PLUGIN), s.report);
    // Now install the daemon (launcher + engine next to each other).
    for (const b of ["gleisdreieck-daemon", "gleisdreieckd"]) copyFileSync(join(bin, b), join(late, b));
    spawnSync("chmod", ["755", join(late, "gleisdreieck-daemon"), join(late, "gleisdreieckd")]);
    const ed = new Editor(h);
    await ed.open();
    const mark = h.events.length;
    let i = 0;
    const n = await until(async () => {
      await ed.round(8000 + i++);
      return h.events.slice(mark).map(pev).find((e) => e?.type === "notification" && /installed after you allowed it/.test(e.title ?? ""));
    }, 60_000, 500);
    check("7-unpinned-text", !!n, n ? { title: n.title, body: n.body, actions: n.actions?.map((a) => a.label ?? a.title) } : h.pluginLog(PLUGIN).slice(-8));
    // Re-selecting the grant: the client sends the package grants again (the window's "clear and select again").
    await h.syncPackage(pkg, { granted: granted.filter((g) => g !== "process:gleisdreieck-daemon") });
    await h.syncPackage(pkg, { granted });
    await h.runCommand(PLUGIN, "daemon-connect").catch(() => {});
    const ok = await until(async () => {
      await ed.round(8500 + i++);
      return lockInfo() && sessions() > 0;
    }, 90_000, 500);
    const crashes = crashedLines(h);
    check("7-reselect-fixes", !!ok && crashes.length === 0, { lock: lockInfo(), sessions: sessions(), crashes: crashes.slice(0, 5), grants: readFileSync(join(home, "data/remote-plugins/grants.json"), "utf8").match(/"[^"]*bin-late[^"]*"/g)?.slice(0, 3) });
  } finally {
    report.pluginLogTail = h.pluginLog(PLUGIN).slice(-40);
    await h.stop();
    spawnSync(join(late, "gleisdreieck-daemon"), ["stop", "--project", ws], { env: { ...process.env, ...userEnv } });
  }
}

// --scope: the sync scope of this run (restored afterwards).
const scope = opt("scope");
const pvPath = join(ws, ".bazelproject");
const pvSaved = scope && existsSync(pvPath) ? readFileSync(pvPath) : null;
if (scope) {
  writeFileSync(pvPath, scopeProjectView(scope.split(",")));
  report.scope = scope.split(",");
} else if (!existsSync(pvPath)) {
  console.log("NOTE no .bazelproject and no --scope: the sync scope is the whole workspace (large workspaces: refused)");
}
try {
  await main();
} catch (e) {
  check("harness", false, e.stack ?? String(e));
} finally {
  if (scope) {
    if (pvSaved) writeFileSync(pvPath, pvSaved);
    else rmSync(pvPath, { force: true });
  }
}
writeFileSync(out, JSON.stringify(report, null, 2));
const failed = report.checks.filter((c) => !c.ok).length;
console.log(`checklist: ${report.checks.length} checks, ${failed} failed, ${report.notVerified?.length ?? 0} not verifiable here → ${out}`);
process.exit(failed ? 1 : 0);
