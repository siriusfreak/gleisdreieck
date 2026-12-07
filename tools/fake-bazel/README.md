# fake-bazel — a scripted `bazel` for daemon tests (WP27b)

`tools/fake-bazel` builds a native executable named `bazel` that behaves like the Bazel client + server where the
daemon's process-level code can observe it: command lock, two output bases (`main`, `qob`), server start/restart,
heap, SIGINT, exit codes, console texts, streamed query output, BEP files and aspect info files
(docs/DESIGN-v3-daemon.md §12.1 WP27b, review issue E-16). It is driven by `FAKE_BAZEL_SCENARIO` and reads the
output of the scale generator (`cargo run -p xtask -- gen-scale`, WP27) or recorded transcripts
(`fixtures/recorded/**`). Nothing is compiled or analysed.

```sh
source scripts/env.sh
cargo build -p fake-bazel                       # → $CARGO_TARGET_DIR/debug/bazel
cargo run -p xtask -- gen-scale --out /tmp/g --targets 1000 --emit all
cd /tmp/g/workspace && FAKE_BAZEL_SCENARIO=$PWD/../../path/to/scenario.json $CARGO_TARGET_DIR/debug/bazel query //... --output=package
tools/fake-bazel/e2e.sh                         # the v2.1 gd-cli e2e against fake-bazel
cargo test -p fake-bazel                        # unit, integration and scenario self-tests
```

Daemon tests point the program `bazel` at the binary (absolute path, or put its directory first on `PATH`), set
`FAKE_BAZEL_SCENARIO` (a file path or inline JSON) and `FAKE_BAZEL_LOG`, and run in a generated workspace or a copy
of a fixture workspace. Use a fresh `--output_user_root` / scenario `output_user_root` (or `state_dir`) per test:
rule counters and replay usage are kept in the scenario state.

## Environment

| Variable | Meaning |
|---|---|
| `FAKE_BAZEL_SCENARIO` | Scenario: inline JSON (starts with `{`) or a path (relative paths inside resolve against the file's directory; `${VAR}` expands). Unset = empty scenario. |
| `FAKE_BAZEL_LOG` | Invocation log (JSON lines), overrides the scenario's `log`. |
| `FAKE_BAZEL_GENERATOR` | Generator directory when the scenario names none (else: the workspace's parent if it holds `query/packages.tsv`). |
| `USE_BAZEL_VERSION` | Version the fake claims (after the scenario's `version`, before `.bazelversion`; default 8.2.0). |
| `FAKE_BAZEL_NO_RELAY`, `FAKE_BAZEL_NO_PERL` | Debugging: run without the SIGINT relay / without the Perl step (below). |

## What is emulated

- **Workspace / output base.** Workspace = nearest ancestor of the cwd with `MODULE.bazel`, `REPO.bazel`,
  `WORKSPACE[.bazel]`. Startup options from `<ws>/.bazelrc` (`startup` lines, `import`, `try-import
  %workspace%/…`; not `~/.bazelrc`), `--bazelrc=`, then the command line. Output base = `--output_base`, else
  `<output_user_root>/<md5(canonical workspace)>` (Bazel's naming, checked against 8.2.0); `--output_user_root`
  defaults to the scenario's, else `$TMPDIR/fake-bazel-out`. An output base whose directory is named `qob`
  (scenario `qob_dir_name`) is the query lane.
- **Server** (`<output_base>/fake-bazel/server.json`): first command prints `Starting local Bazel server (V) and
  connecting to it...` (+ `server.start_ms`); changed server startup options (`--host_jvm_args`, … — not
  `--output_base`, `--noblock_for_lock`, `--max_idle_secs`, rc flags) restart it with Bazel's `WARNING: Running Bazel
  server needs to be killed, because the startup options are different.`; `--max_idle_secs` (default 10800) expiry;
  synthetic `server_pid` (changes per start); `shutdown`; `clean` (`--expunge` also stops the server); exits 33/37
  crash it.
- **Heap**: base `heap.base_mb` (64); every query record retains `heap.query_kb_per_record` (1.7 KB), every built
  target `heap.build_kb_per_target` (50 KB); `--notrack_incremental_state`/`--nokeep_state_after_build` reset to the
  base after the command; max = `--host_jvm_args=-Xmx…`, else `heap.max_mb` (8192); above it the command ends with
  exit 33 and the server crashes. Reported by `info used-heap-size-after-gc`, `used-heap-size`, `max-heap-size`,
  `committed-heap-size`, `peak-heap-size`.
- **Analysis cache**: analysis-affecting options (`analysis_affecting`, default `--define --copt … --config
  --platforms --action_env …` and every `--//…`/`--@…` flag) of `build`/`test`/`run`/`cquery`/`aquery` are compared
  with the server's previous ones; a change prints `WARNING: Build option --<name> has changed, discarding analysis
  cache (this can be expensive, see https://bazel.build/advanced/performance/iteration-speed).` and resets the heap.
- **Lock** `<output_base>/lock` (`flock`): `Another command (pid=N) is running. Waiting for it to complete on the
  server (server_pid=S)...` and wait, or with `--noblock_for_lock` `Another command (pid=N) is running. Exiting
  immediately.` + exit 9 (texts measured with 8.2.0). `server.linger_after_kill_ms` / rule `linger_after_kill_ms`:
  after the client is SIGKILLed the lock stays held that long (a holder process in its own process group shares the
  lock's open file description — U-6). Killing only the client pid makes the command end promptly (the "server"
  notices the dead client).
- **SIGINT** → `Bazel caught interrupt signal; cancelling pending invocation.`, `ERROR: <command> interrupted`
  (builds also `ERROR: Build did NOT complete successfully`), BEP closed with `INTERRUPTED`, exit `sigint.exit` (8)
  after `sigint.delay_ms` (200). Mechanism: `unsafe`/`signal(2)` is not allowed in this crate (check.sh), so the
  client `exec`s `perl -e '$SIG{INT}="DEFAULT"; exec …'` (resets a SIGINT that was ignored on entry, e.g. when started
  as a background job) → `/bin/sh` relay that traps SIGINT and runs the worker (this binary again) as an asynchronous
  list (SIGINT ignored there); the trap creates a cancel file the worker polls every 5 ms. The pid stays the client's
  (exec), the worker is in the same process group, so `kill(-pgid, …)` reaches both.
- **Lane assertions** (`lane_assertions`, default on): `build`/`test`/`run`/`coverage` in `qob`, and
  `--notrack_incremental_state`/`--nokeep_state_after_build` in any other output base, fail with exit 2 and
  `ERROR: fake-bazel: lane assertion: …` (§5.3.6, R-5, R-10).
- **query** (generator data): `--query_file` or residue; language subset: target patterns (`//...`, `//p/...`,
  `//p:all|*|all-targets`, `//p:name`, `//p`, `@repo//…`, `@@repo+//…`), `set()`, `kind(re, e)` (regex on
  `"<class> rule"`), `filter(re, e)`, `+ - ^ union except intersect`, parentheses; other functions → exit 2.
  Outputs `streamed_jsonproto` (the generator's bytes), `label`, `label_kind`, `package`; others → exit 2.
  `--relative_locations` off → absolute locations; `--consistent_labels` off → `//` labels;
  `--proto:output_rule_attrs` narrower than `INDEX_ATTRS` → attributes filtered byte-for-byte. Broken packages
  (`query/broken.txt`, `broken_packages`, rule `fail_packages`) and unknown packages/targets/repositories print
  Bazel 8.2.0's lines (identical to real Bazel on a generated workspace, order included); `--keep_going` → exit 3,
  else exit 7; syntax error → exit 2. `huge_records` inject over-long valid records. Pacing:
  `pacing.query_start_ms`, `query_chunk_records`, `query_chunk_ms`.
- **build** (generator data, `bep/sync.json` + `infos/`): patterns from the residue and `--target_pattern_file`
  (labels with or without `@@`, `//p:all`, `//p/...`, `-pattern`); per selected target its event group in file
  order; with `--aspects` the aspect events too and, children first, the named-set closure, each set's info files
  hard-linked (else copied) into the execution root before the set is written (`infos: "in-place"` instead points
  the URIs into the generator's `infos/` — faster for big T2 runs); `started`/`optionsParsed`/`pattern` header and
  `buildFinished`/`buildMetrics` (`lastMessage`) written with `id` first; flushed per chunk (`pacing.build_start_ms`,
  `build_chunk_targets`, `build_chunk_ms`) so a tailing reader sees complete lines. A target named explicitly that
  exists in the query data but has no events in `sync.json` (`manual`-tagged — the generator's `//...` build skips
  them, as Bazel's wildcards do —, a `config_setting`, any external `@repo//…` target, incl. `:all` / `...`) is built
  like real Bazel builds it: synthesised `targetConfigured`/`targetCompleted` events, with the named set holding its
  info file attached when the generator wrote one. Missing / broken targets → ERROR lines, exit 1; an unreadable
  `--target_pattern_file` → `ERROR: I/O error reading from <f>: …`, exit 2. Without generator data, and for `test`, `run`, `--nobuild`: a synthetic BEP (header + finish);
  `run --script_path` writes a script. `cquery`/`aquery`/`fetch`/`sync` succeed with no output; `mod` only via
  replay; unknown commands → `Command '<x>' not found.` exit 2. Builds create `bazel-bin`, `bazel-out`,
  `bazel-testlogs`, `bazel-<ws>` (not in `qob`; `convenience_symlinks: false` disables).
- **info**: every key of `run::INFO_KEYS` (paths of this output base, heap, `release <V>`, `server_pid`, …), one key
  → bare value, unknown key → `ERROR: unknown key: '<k>'` exit 2; scenario `info` overrides values.
- **version** / `--version`: Bazel's `Build label: <V>` block / `bazel <V>`.

## Scenario format

All fields optional (`deny_unknown_fields`: typos fail with exit 2).

| Field | Meaning |
|---|---|
| `description`, `serves` | Documentation (required for the files in `scenarios/` by the self-test). |
| `version` | Release the fake claims. |
| `generator` | `gen-scale --out` directory. |
| `output_user_root`, `state_dir`, `log` | Default output user root; scenario state (rule counters, replay usage, BEP index cache; default `<output_user_root>/fake-bazel-<hash of the scenario text>`); invocation log. |
| `time_scale` | Multiplier of every delay (pacing, start, delay, hold, linger, SIGINT delay, replay chunk timing). |
| `platform` | Configuration prefix (`darwin_arm64` → `darwin_arm64-fastbuild`). |
| `server` | `start_ms`, `linger_after_kill_ms`. |
| `pacing` | `query_start_ms`, `query_chunk_records`, `query_chunk_ms`, `build_start_ms`, `build_chunk_targets`, `build_chunk_ms`, `command_ms`. |
| `sigint` | `delay_ms` (200), `exit` (8). |
| `heap` | `base_mb`, `query_kb_per_record`, `build_kb_per_target`, `max_mb`. |
| `lane_assertions`, `qob_dir_name`, `analysis_affecting`, `infos`, `convenience_symlinks` | See above. |
| `broken_packages`, `huge_records` (`[{package, bytes, name?}]`), `info` (`{key: value}`) | Data overrides. |
| `replay` | `dirs`, `files`, `transcripts` (inline; `from` = transcript file to inherit chunks/exit/writes from; extension `patterns` = the invocation's target patterns must equal this set), `by_version` (`{V: {dirs, files}}` replacing the top-level lists for that version), `select` (`unused-first` default / `best-match`), `derive_action_stderr`. |
| `unmatched` | `generic` (default) or `error` (exit 2 for commands no transcript matches; `info`, `shutdown`, `clean` stay native). |
| `rules` | `[{name, when, then}]`, first firing rule applies (every matching rule counts its matches). |
| `selftest` | Steps checked by `tests/scenarios.rs` (format in that file). |

`when`: `command` (list), `lane` (`main`/`qob`), `args_contain` (substrings of options/residue), `startup_contain`,
`patterns_contain` (residue + `--query_file`/`--target_pattern_file` contents), `version`, `nth` (only the n-th
match), `times` (only the first n matches).
`then`: `exit`, `stdout`, `stderr` (default: Bazel's text for `exit`, `exits::default_text`), `stderr_start`,
`delay_ms` (after taking the lock), `hold_ms` (after the work, holding the lock), `work` (false = no output),
`stop_after` (units: records / targets, then fail with `exit`, default 1), `fail_packages`, `huge_records`,
`ignore_sigint`, `sigint_delay_ms`, `crash_server` (default for 33/37), `heap_mb`, `linger_after_kill_ms`, `pacing`.
A crash (33/37) leaves the BEP without `buildFinished`.

**Replay** plays a transcript (chunk timing × `time_scale`, recorded exit or `"killed"` = SIGKILL of the client
and worker), writing its `writes` (`abs` first, then `from_arg`) with `$WORKSPACE`, `$EXEC_ROOT`, `$OUTPUT_BASE`,
`$OUTPUT_USER_ROOT`, `$DATA` (directory of the BEP/query/pattern/script argument), `$HOME` replaced by this
invocation's paths. Candidates: `argv_prefix` matches the command-line arguments (with or without startup options)
element by element (equal, or the prefix element ends in `=` and the argument starts with it); score = `patterns`
match, prefix length, recorded `argv` elements present; ties → load order. `derive_action_stderr` writes the
`action.stderr` file of every failed `actionCompleted` of a replayed BEP from the console block after Bazel's
`ERROR: … (from target <label>)` line (stage-1 recordings did not keep those files). A replay covers one recorded
command as a whole (the BEP of a sharded daemon build is the whole recorded one).

**Invocation log**: per invocation a `start` and an `end` line: `pid`, `client_pid`, `argv`, `command`, `lane`,
`output_base`, `workspace`, `version`, `rule`, `t_ms`; at the end also `exit`, `duration_ms`, `units`, `source`
(`generator`, `generic`, `replay:<transcript>`, `rule`, `unmatched`, `unsupported`), and when they apply
`server_pid`, `server_started`, `lock` (`busy`), `lock_waited_ms`, `records`, `failed_packages`, `named_sets`,
`info_files`, `interrupted`, `client_gone`, `stopped_after`, `server_crashed`, `oom`, `discarded_analysis_cache`,
`lane_violation`, `replay_writes`, `io_error`.

## Scenario library (`scenarios/`)

Each file carries a `selftest`; `cargo test -p fake-bazel --test scenarios` runs all of them (MiniGen data or a
fixture copy) and checks that together they cover exits 0, 1, 2, 3, 4, 7, 8, 9, 33, 37, 39 and death by signal.

| Scenario | Exit paths | Serves |
|---|---|---|
| `t1-ok` | 0 (main `--noblock_for_lock`, `qob` with its options), 3 (package list with a broken package) | WP23 full/lazy/delta T1; WP22b P2 T1 shards |
| `t1-partial` | 3 (BUILD errors, `no such package`), 7 (same without `--keep_going`) | WP23 PKG_FAILED without halving |
| `t1-unattributable` | 7 and 2 without package names, then 0 on smaller shards | WP23 halving down to single packages |
| `t1-interrupt` | 8 after partial output (slow shard) | WP22b P1/P0 preempt a P2 T1 shard, SIGINT cancel; WP23 interrupted shard |
| `lock-held` | 9 (`--noblock_for_lock`), 0 in `qob`, 0 after waiting with the BUSY marker | WP22b exit-9 reroute/park, P0 waits; WP23 delta in `qob` while a terminal build holds main |
| `t1-oom-qob` | 33 in `qob` after 3 records, restart on retry, heap probe | WP23 §3.7 qob shutdown + retry; WP22b qob heap probes |
| `internal-error` | 37 on main, restart | WP23 §3.7; WP22b reaping |
| `t1-huge-lines` | 0 with a 3 MiB and a 65 MiB record | WP23 S-11 line policy |
| `t2-ok` | 0, paced BEP + infos | WP24b T2 shards, BEP tail, info pool; WP22b P2 T2 |
| `t2-oom` | 33 after 1 target (no `buildFinished`), then 0 | WP24b OOM halving |
| `t2-build-failure` | 1 (broken package, unknown target) | WP24b keep_going shard failures |
| `t2-interrupt` | 8 with `INTERRUPTED` BEP | WP22b P0 interrupts T2 after 5 s; WP24b requeue |
| `remote-cache-evicted` | 39 then 0 | WP22b exit-39 retry |
| `analysis-cache` | 0 with the "discarding analysis cache" warning | WP22b stderr scan; WP24b sync_flags rule |
| `heap-pressure` | 3/0 with growing heap, `shutdown` frees it, `qob` stays at base | WP22b heap policy |
| `lanes` | 2 (lane assertions), separate servers | WP22b qob/main option rules |
| `sigint-ignored` | killed (SIGKILL to the group after an ignored SIGINT) | WP22b SIGKILL after 5 s, orphan recovery |
| `client-killed-linger` | killed, then 0 after waiting for the lingering lock, same server pid | WP22b BUSY markers; WP24b kill -9 mid-T2 |
| `killed` | killed (signal death, no exit code) | WP22b runner reaping |
| `test-exits` | 3 (tests failed), 4 (no tests), 1 | WP24b user tests via the engine thread |
| `replay-bazel-{7.5.0,8.2.0,9.3.3}-{ws-minimal,ws-multilang}` | recorded exits (0, 1, 3) | WP24b parity with the v2.1 goldens |
| `e2e-ws-minimal`, `e2e-ws-multilang` | the v2.1 e2e (via `e2e.sh`) | WP27b acceptance |

## Limitations (deliberate)

- Generator data holds only rule targets: `//...` without `kind()` returns rules only (real Bazel also lists source
  and generated files); `--noproto:rule_inputs_and_outputs` / `--proto:default_values` are not modelled (the data
  has the T1 flags' shape); no `deps()`/`rdeps()`/`attr()` query functions; no `--output=streamed_proto` (WP29's
  encoder lives in gd-bazel-cli, which this crate does not depend on) and no binary BEP.
- No real analysis or compilation; `test` and non-aspect builds without data have synthetic BEPs.
- `~/.bazelrc` and command (non-`startup`) lines of rc files are ignored.
