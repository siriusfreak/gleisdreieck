# WP27b — fake Bazel (`tools/fake-bazel`): acceptance and measurements (2026-12-07)

Machine: the reference machine (§16.6-2): Apple M1 Max, 10 cores, 64 GiB, APFS, macOS (Darwin 27.2). All criteria of
WP27b are kind **CI**, run locally (§16.6-2). Usage and format: [`tools/fake-bazel/README.md`](../../tools/fake-bazel/README.md).

## 1. Acceptance

| Criterion | Command | Result |
|---|---|---|
| Scenario files for every exit path used by WP22b/23/24b | `cargo test -p fake-bazel --test scenarios` | **pass**: 28 scenario files, each with `description`, `serves` and a self-test; together they cover exits 0, 1, 2, 3, 4, 7, 8, 9, 33, 37, 39 and death by signal, plus lock waits (BUSY marker), lane assertions, heap probes, the "discarding analysis cache" warning, over-long records, U-6 lock linger, and replays of `fixtures/recorded/bazel-{7.5.0,8.2.0,9.3.3}/{ws-minimal,ws-multilang}`. The harness was checked to fail on a wrong expectation. |
| The v2.1 gd-cli e2e scenarios pass against it where they do not need real compilation | `tools/fake-bazel/e2e.sh all` (runs the unchanged `scripts/e2e.sh` with `BAZEL=<fake bazel>`) | **pass, 12/12**: ws-minimal sync-outputBase, sync-query, build, runconfigs, testparse, **u6** (server pid unchanged, the next build shows "waiting for another command" and succeeds), **u19** 7.5.0 and 9.3.3; ws-multilang sync-outputBase¹, sync-query, build (compiler diagnostics with labels), runconfigs. |

¹ `meta.json` `written` holds `fnv1a64` hashes of `.classpath`/`pyrightconfig.json` *with their absolute paths*, so
it only matches at the recording's paths (`/tmp/gd-e2e/e2e`, `/tmp/gd-e2e-bazel`, owned by the real-Bazel e2e). The
wrapper runs in its own scratch dir and accepts exactly this difference after recomputing the expected hashes from
the (equal) normalised file contents with the recording's paths substituted: both hashes match (`PASS (paths)`).
Every other file, including `files/*.golden`, is byte-identical.

## 2. Fidelity against real Bazel 8.2.0 (generated 1 000-target realistic workspace, `--broken-packages 2`, 2 ext repos)

| Check | Result |
|---|---|
| Output base name (`<output_user_root>/<md5(workspace)>`) | identical (`3a5c6158…` for the same path) |
| T1 query `kind(rule, //...)`, T1 flags + `INDEX_ATTRS`, `--keep_going` | 969/969 records identical except `$rule_implementation_hash`; exit 3 both; `ERROR`/`WARNING` lines identical **including order** (recursive-pattern form) |
| `kind(rule, @ext_000//...)` | 20/20 identical, exit 0 |
| Shard `set(… //build/api/v2:all //no/such:all)` incl. a broken and a missing package | 131/131 identical, exit 3, error lines identical |
| Shard with `--proto:output_rule_attrs=name,deps` (attribute filtering) | identical bytes (key order kept) |
| `//... --output=package` | identical list |
| Lock texts (`--noblock_for_lock` exit 9, blocking wait), SIGINT text and exit 8, "discarding analysis cache", restart on startup-option change, `version`, `info` key formats | taken from real 8.2.0 runs of the same commands |

## 3. Cost of the fake (CI budgets run against it)

| Measurement | Release | Debug |
|---|---|---|
| Invocation overhead (`info release`, Perl + `/bin/sh` relay + worker), mean of 50 | 17 ms | 17 ms |
| SIGINT → exit 8 with `sigint.delay_ms = 0`, median / max of 10 | 38 / 54 ms | — |
| R100k realistic: `query 'kind(rule, //...)'` (99 971 records, 111 MB) | 0.31 s | 0.40 s |
| R100k: one T1 shard of 3 000 packages (80 003 records) | 0.50 s | 0.59 s |
| R100k: BEP index of `bep/sync.json` (179 MB, first build; cached afterwards as TSV, 15 MB) | 1.4 s | 9.9 s |
| R100k: one T2 shard of 1 000 targets, index cached, infos present | 0.09–0.14 s | 0.41–0.44 s |
| R100k full-scope T2, 99 shards × 1 000 targets, `infos: link` (hard-links 100 k info files) | 51 s | 100 s |
| R100k full-scope T2, 99 shards, `infos: in-place` (URIs into the generator's `infos/`) | **13 s** | 56 s |

For the WP24b CI number "R100k full-scope sync ≤ 60 s (asserted at 3×)" use the release fake with `infos:
"in-place"`: 13 s of the budget are the fake's. Generator: R100k `--emit all` 21 s, 28 MiB peak.

## 4. Design notes and deviations

- **SIGINT without `unsafe`** (check.sh forbids it outside `gd-daemon/src/sys` and the launcher): the client `exec`s
  Perl (resets an inherited SIG_IGN) → `/bin/sh` relay that traps SIGINT, runs the worker as an asynchronous list and
  signals it through a cancel file (5 ms poll). Pid and process group are the client's. Without `/usr/bin/perl` a
  client started with SIGINT ignored cannot be interrupted (documented).
- **U-6 linger**: a holder process in its own process group shares the lock's open file description and keeps it
  for `linger_after_kill_ms` after the client's death (detected through a broken heartbeat pipe). Killing only the
  client pid cancels the command (the worker watches its parent).
- **Replay extensions** (additive to the §6.7 format, only read by fake-bazel): inline transcripts with `from` and
  `patterns`; `derive_action_stderr` writes the action stderr files of failed builds from the console (stage-1
  recordings did not keep them; needed for label attribution of compiler diagnostics in the e2e `build` scenario).
- Not modelled: non-rule targets in `//...`, `deps()`/`rdeps()`/`attr()`, `--output=streamed_proto`, binary BEP,
  `~/.bazelrc`; real analysis/compilation.

## 5. Open issues

- `--output=streamed_proto` (WP29) needs a protobuf encoder; `gd_bazel_cli::query_proto::encode_target` exists but
  fake-bazel's dependency list (WP19, final) does not include gd-bazel-cli.
- Debug builds parse the 15 MB BEP index per T2 shard (0.4 s at R100k); perf runs should use the release binary.

## 6. Independent verification (2026-12-07, same machine)

Re-run by the WP27b verifier: `scripts/check.sh fake-bazel` **OK** (policy greps, fmt, clippy `-D warnings`, 22 unit +
22 integration tests); `cargo test -p fake-bazel --test scenarios` **pass** (a mutant scenario with a wrong expected
exit fails the harness); `tools/fake-bazel/e2e.sh all` **pass, 12/12** (multilang sync-outputBase via `PASS (paths)`).

| Measurement (release, R100k realistic, `--broken-packages 2 --ext-repos 2`) | Verifier |
|---|---|
| Invocation overhead (`info release`), mean of 50 | 17 ms |
| `query 'kind(rule, //...)'` T1 flags, 99 986 records, exit 3 (2 broken packages) | 0.14 s (warm) |
| SIGINT → exit 8 (`sigint.delay_ms = 0`), median / max of 10; SIGINT to the process group | 33 / 54 ms; 26 ms |
| SIGKILL to the client's process group | no survivors (relay + worker die) |
| Full-scope T2, 100 shards × ≤ 1 000 labels = **every** query label (incl. 991 `manual` + 1 `config_setting`), `infos: in-place` | 16.1 s, all shards exit 0 |
| Same, `infos: link` (cold output base) | 78.8 s (engineer: 51 s; I/O-bound, varies) |

**Defects found and fixed** (in `src/run.rs`, `src/bep.rs`; tests in `tests/generator.rs`, `src/bep.rs`):

1. *Wrong Bazel semantics, spurious T2 shard failures.* A build naming a target explicitly that has no top-level
   events in `sync.json` failed with `no such target` + exit 1 although the target exists: the 991 `manual`-tagged
   targets (the generator's `//...` build skips them, but real Bazel builds them when named — and the T2 scope is the
   closure, which contains them as deps), the `config_setting` `//tools:opt`, and every external `@repo//…` target
   (`@ext//p:x` was even looked up as package `@ext//p`; `@ext//p:all` / `@ext//...` silently built nothing). With the
   scope = all query labels, 50 of 100 R100k shards exited 1. Now such targets get synthesised
   `targetConfigured`/`targetCompleted` events (configuration id and aspect name as recorded) and their own named set
   (the set whose info file is `<pkg>/<n>.<name>.intellij-info.txt`, recorded in the index as `owner`; cache file
   renamed `bep-index-v2-…`). Wildcards still skip them; unknown targets/packages/repositories still fail with Bazel's
   texts.
2. *Silent empty build.* An unreadable `--target_pattern_file` built nothing and exited 0; now
   `ERROR: I/O error reading from <f>: …`, exit 2 (a daemon that deletes its shard file too early is caught).

**Remaining** (not defects of the CI scope ≤ R100k): the BEP index cache is re-parsed per invocation (15 MB at R100k,
≈ 150 MB at R1M — several seconds per T2 shard there); `expand` scans all indexed targets per `//p:all` / `//p/...`
pattern (fine for the daemon's explicit-label shards); `-k`, `--target_pattern_file` together with residue patterns,
and `--build_tag_filters` are not modelled.
