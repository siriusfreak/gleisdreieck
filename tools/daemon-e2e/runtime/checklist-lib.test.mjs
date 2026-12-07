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
