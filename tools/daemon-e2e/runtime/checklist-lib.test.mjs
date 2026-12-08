// node --test tools/daemon-e2e/runtime/checklist-lib.test.mjs — regression tests of the checklist harness helpers
// (release gate round 1, F-12/F-13/F-15/F-16; round 2, G2-8).
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  completionPrefix,
  daemonLogPath,
  hash12,
  hash16,
  hostCrashes,
  indexTargetItems,
  lockFor,
  notVerifiable,
  pickBuild,
  reindexLines,
  scopeProjectView,
} from "./checklist-lib.mjs";

const tmp = () => mkdtempSync(join(tmpdir(), "gd-checklist-"));

test("hash16/hash12 are gd_core fnv1a64 (FNV-1a 64 test vectors)", () => {
  assert.equal(hash16(""), "cbf29ce484222325");
  assert.equal(hash16("a"), "af63dc4c8601ec8c");
  assert.equal(hash16("foobar"), "85944171f73967e8");
  assert.equal(hash12("foobar"), "85944171f739");
});

test("F-15: BUILD is never the build/ directory (APFS is case-insensitive)", () => {
  const ws = tmp();
  try {
    mkdirSync(join(ws, "build/x"), { recursive: true });
    mkdirSync(join(ws, "ads/api"), { recursive: true });
    writeFileSync(join(ws, "ads/api/BUILD.bazel"), "java_library(name = 'a')\n");
    assert.equal(pickBuild(ws), "ads/api/BUILD.bazel");
    writeFileSync(join(ws, "BUILD.bazel"), "");
    assert.equal(pickBuild(ws), "BUILD.bazel");
  } finally {
    rmSync(ws, { recursive: true, force: true });
  }
});

test("F-13: only the lock of this workspace counts", () => {
  const run = tmp();
  try {
    const ws = "/private/tmp/ws-a";
    // Another root's live daemon (this process's pid is alive).
    writeFileSync(join(run, `${hash12("/private/tmp/ws-b")}.lock`), JSON.stringify({ pid: process.pid }));
    assert.equal(lockFor(run, ws), null);
    // Ours, but its process is gone.
    writeFileSync(join(run, `${hash12(ws)}.lock`), JSON.stringify({ pid: 2 ** 22 + 12345 }));
    assert.equal(lockFor(run, ws), null);
    writeFileSync(join(run, `${hash12(ws)}.lock`), JSON.stringify({ pid: process.pid, state_dir: "/s" }));
    assert.equal(lockFor(run, ws)?.pid, process.pid);
    writeFileSync(join(run, `${hash12(ws)}.lock`), "not json");
    assert.equal(lockFor(run, ws), null);
    assert.equal(daemonLogPath("/h", ws), `/h/.cache/gleisdreieck/ws/${hash16(ws)}/log/daemon.log`);
  } finally {
    rmSync(run, { recursive: true, force: true });
  }
});

test("F-12: the host's crash lines of the plugin are found", () => {
  const lines = [
    "2026-12-07T09:55:53.423834Z  WARN ide_host::plugins: crashed (1), restarting in 1s: timed out after 500ms plugin=gleisdreieck.bazel",
    "2026-12-07T09:55:54.0Z  INFO ide_host::plugins: started plugin=gleisdreieck.bazel",
    "2026-12-07T09:55:55.0Z  WARN ide_host::plugins: crashed (1), restarting in 1s: timed out after 500ms plugin=other.plugin",
    "2026-12-07T09:55:56.0Z  DEBUG ide_plugin: wasm trap: unreachable plugin=gleisdreieck.bazel",
  ];
  assert.deepEqual(hostCrashes(lines, "gleisdreieck.bazel"), [lines[0], lines[3]]);
  assert.deepEqual(hostCrashes(lines.slice(1, 3), "gleisdreieck.bazel"), []);
});

test("F-16: items 1 and 8 are reported as not verifiable here", () => {
  assert.deepEqual(notVerifiable().map((s) => s.item), [1, 8]);
  assert.deepEqual(notVerifiable({ hostMode: false, sshHost: "h" }), []);
});

test("G2-8: the service signal is index target items of //<pkg>:, not package files or buffer names", () => {
  assert.equal(completionPrefix("ads/api/BUILD.bazel"), "//ads/api:");
  assert.equal(completionPrefix("BUILD.bazel"), "//:");
  const p = "//ads/api:";
  const reply = {
    items: [
      { label: "//ads/api:Foo.java", kind: "file", sortText: "1_//ads/api:Foo.java" },
      { label: ":typed_1", kind: "value", detail: "filegroup", sortText: "2_:typed_1" },
      { label: "//ads/api:api", kind: "value", detail: "java_library", sortText: "3_//ads/api:api" },
      { label: "//ads/api:api_test", kind: "value", detail: "java_test", sortText: "3_//ads/api:api_test" },
      { label: "//ads", kind: "value", sortText: "3_//ads" },
    ],
  };
  assert.deepEqual(indexTargetItems(reply, p).map((i) => i.label), ["//ads/api:api", "//ads/api:api_test"]);
  // A host that drops the sort key: a rule kind as detail marks an index target; a bare array reply works too.
  const bare = [
    { label: "//ads/api:Foo.java", kind: "file" },
    { label: "//ads/api:api", kind: "value", detail: "java_library" },
  ];
  assert.deepEqual(indexTargetItems(bare, p).map((i) => i.label), ["//ads/api:api"]);
  assert.deepEqual(indexTargetItems(null, p), []);
  assert.deepEqual(indexTargetItems({ items: [] }, p), []);
});

test("G2-8: --scope writes a directories-only project view", () => {
  assert.equal(
    scopeProjectView(["ads/api", "//ads/backend/", " "]),
    "directories:\n  ads/api\n  ads/backend\nderive_targets_from_directories: true\n",
  );
  assert.throws(() => scopeProjectView([""]), /no directories/);
});

test("G4-1: item 9 counts only late results the plugin + daemon time can explain", async () => {
  const { attributeLate, parseDaemonLatency, parseProfLines } = await import("./checklist-lib.mjs");
  // Host lines as the nightly writes them (ANSI colours included), gate round 5 R1M run a during the sync.
  const prof = parseProfLines([
    "\x1b[2m2026-12-08T03:40:10.000000Z\x1b[0m \x1b[34mDEBUG\x1b[0m \x1b[2mide_plugin::wit_host\x1b[0m\x1b[2m:\x1b[0m gleisdreieck: prof 10.0s calls [handle_events:n=20,sum=60.1,max=9.8 completion:n=30,sum=120.0,max=21.2 hover:n=30,sum=20.0,max=1.5 gutter_actions:n=30,sum=30.0,max=2.0 injections:n=40,sum=8.0,max=0.9] spans [ev.tick:n=20,sum=40.0]",
    "2026-12-08T03:40:20.000000Z DEBUG ide_plugin::wit_host: gleisdreieck: prof 10.0s calls [handle_events:n=20,sum=30.0,max=24.0 completion:n=30,sum=90.0,max=30.0] spans []",
    "2026-12-08T03:40:20.000000Z DEBUG ide_plugin::wit_host: other: prof 10.0s calls [completion:n=1,sum=99,max=99] spans []",
    "2026-12-08T03:40:21.000000Z  INFO ide_dap: unrelated",
  ], "gleisdreieck");
  assert.equal(prof.length, 2);
  assert.deepEqual(prof[0].calls.completion, { n: 30, sum: 120, max: 21.2 });
  assert.equal(prof[0].end - prof[0].start, 10_000);
  const lat = parseDaemonLatency(
    [
      "2026-12-08 03:40:15.000 [30] latency (60 s): session n=4 p50≤0.20ms p99≤0.40ms >3ms=0 >5ms=0; editor n=900 p50≤0.05ms p99≤2.00ms >3ms=0 >5ms=0; command n=10 p50≤0.03ms p99≤6.00ms >3ms=2 >5ms=1",
      "2026-12-08 03:41:15.000 [31] latency (60 s): editor n=900 p50≤0.05ms p99≤2.00ms >3ms=2 >5ms=1",
      "  slow file.owners 27.81 ms: inbox 0.00 queue 0.00 run 24.00 write 3.81",
      "  slow label.resolve 4.10 ms: inbox 0.00 queue 0.00 run 4.00 write 0.10",
      "2026-12-08 03:41:16.000 [32] index: something else",
    ].join("\n"),
  );
  assert.equal(lat.length, 2);
  assert.equal(lat[0].editorMaxMs, 3, "no editor request over 3 ms");
  assert.equal(lat[1].editorMaxMs, 27.81, "the slowest listed request");
  const at = (iso) => Date.parse(iso);
  const rtts = [
    // Round 5's late completion: 63 ms, plugin ≤ 21.2 + 9.8 (a tick ahead of it), daemon ≤ 3 ms → host stall.
    { name: "lsp_completion", ms: 62.9, at: at("2026-12-08T03:40:05.000Z") },
    // Host-only document command: reported, never counted.
    { name: "doc_edit", ms: 56.0, at: at("2026-12-08T03:40:06.000Z") },
    // Second window: completion 30 + tick 24 ≥ 50 → attributable.
    { name: "lsp_completion", ms: 70.0, at: at("2026-12-08T03:40:18.000Z") },
    // After the last profile window: unknown, counted.
    { name: "lsp_hover", ms: 55.0, at: at("2026-12-08T03:40:40.000Z") },
    { name: "lsp_hover", ms: 12.0, at: at("2026-12-08T03:40:07.000Z") },
  ];
  const r = attributeLate(rtts, prof, lat, { softMs: 50 });
  assert.equal(r.late, 3, "provider round trips ≥ 50 ms");
  assert.equal(r.attributable, 2);
  assert.equal(r.hostStalls, 1);
  const [stall, edit, ours, unknown] = r.calls;
  assert.deepEqual([stall.pluginMs, stall.daemonMs, stall.attributable, stall.why], [31, 3, false, "host-side stall"]);
  assert.deepEqual([edit.provider, edit.attributable], [false, false]);
  assert.equal(ours.attributable, true);
  assert.ok(ours.pluginMs >= 54 && ours.daemonMs === 27.81, JSON.stringify(ours));
  assert.match(unknown.why, /no plugin profile window/);
  // No daemon window: unknown, counted.
  const r2 = attributeLate([rtts[0]], prof, [], { softMs: 50 });
  assert.equal(r2.attributable, 1);
  assert.match(r2.calls[0].why, /no daemon latency window/);
});

test("reindexLines: a first lazy external-repository index after reopening is no re-index (post-release, item 3)", () => {
  const ln = (t) => `2026-12-08 11:16:14.371 [10] index: ${t}`;
  const before = [ln("shard 0 attempt 1 (10 packages) exit Some(0) Final"), ln("full T1 //... committed as generation 3 in 160 ms")].join("\n");
  // ws-multilang: `@@rules_java+` was indexed for the first time after the reopen (the output base became known late).
  const lazy = ln("full T1 @@rules_java+//... committed as generation 4 in 119 ms (commit), 0 packages");
  assert.deepEqual(reindexLines(before, lazy), []);
  // The same repository indexed before the close and again after it is a re-index …
  assert.deepEqual(reindexLines(`${before}\n${lazy}`, lazy), [lazy]);
  // … as is a second index of a repository first indexed after the reopen, and any main-repository T1 with its shards.
  assert.deepEqual(reindexLines(before, `${lazy}\n${lazy}`), [lazy]);
  const shard = ln("shard 0 attempt 1 (10 packages) exit Some(0) Final");
  const main = ln("full T1 //... committed as generation 5");
  assert.deepEqual(reindexLines(before, [shard, main].join("\n")), [shard, main]);
  // Shards of a run still going: counted.
  assert.deepEqual(reindexLines(before, shard), [shard]);
  // Shards of a first external index: not counted.
  assert.deepEqual(reindexLines(before, [shard, ln("full T1 @@ext_000//... committed")].join("\n")), []);
});
