# Review: DESIGN-v3-daemon.md: host/API feasibility

Reviewed: `docs/DESIGN-v3-daemon.md` (v3.0, 1,750 lines), with `docs/research/verify-daemon-host.md` as its stated source.
Scope: every claim about `ipc`, starting and detaching processes, capabilities and pins, call budgets, and remote
projects, checked against the OpenIDEA sources in `_ref/openidea` (HEAD `6b0490cc`). The WIT files in
`_ref/openidea-nightly` (`593875be`) are identical, as is every host file cited below. Paths below are relative to
`_ref/openidea/` unless they start with `docs/`, `plugin/` or `/tmp/`.
Native probes (macOS 27.2, arm64; written in `/tmp/gd-review-probe/`, nothing in the repo):
- `setsid/`: a Rust `Command` that calls `process_group(0)` and also runs `setsid` in `pre_exec`.
- `sockread.py`: how many bytes one AF_UNIX read returns.

No code and no `_ref` files were changed.

## Verdict

- **Survival.** The design holds on Unix **once B1 is fixed**. The host only ever kills the launcher's own process group:
  - `crates/ide-core/src/process.rs:162-174` (`kill_tree`) and `:305-315` (`signal_group`, `kill(-pid)`);
  - `crates/ide-host/src/plugins/api.rs:694-706`, where the group is also killed when the leader exits;
  - `api.rs:1270` (`kill_processes`) and `api.rs:1074` (`forget_client`).

  Nothing reaches a process in its own session, and no code looks for detached children. As written, though, the
  `ensure` spawn fails on every attempt (B1).
- **Reachability.** It works in the simple case: socket under `~/`, one textual grant, `ensure` from a tick. Several
  common setups break:
  - the user installed the daemon after granting the permission (M5);
  - Homebrew, and upgrades through `cargo install --git` (M6);
  - shells that set `XDG_CACHE_HOME` (M7);
  - home directories shared between machines (M8);
  - a user-started daemon serving a project root that is a subdirectory (m4).
- **50 ms providers.** IPC itself is fast: about 19 µs per round trip (research), and the daemon answers in 3 ms or
  less. The design fails its own "≤ 25 ms even on a cache miss" target for two reasons:
  - The plugin has **one call queue**, and the design fills it with blocking IPC waits: task long-polls of up to 2 s,
    `ensure` of up to 4 s, search pages of 1.2 s, commands of 3 s and ticks of 150 ms (B2).
  - Its timeout rule cannot see the 50 ms soft deadline, which starts when the call is **queued** (M2).
- **IPC writes** can trap the plugin instance. Repeated traps mark the plugin Failed for the session, and editing goes
  with it (M3).

Severity counts: 2 blockers, 8 majors, 11 minors.

---

## Blockers

### B1. `ensure` cannot start the server: `process_group(0)` followed by `setsid` fails with EPERM. (blocker)
- **Claim.** DESIGN-v3 §3.3 step 4 (lines 206-207) builds the server command with
  `Command::new(current_exe())…process_group(0)` plus `pre_exec(setsid)`.
- **Evidence.**
  - Rust std calls `setpgid(0, pgroup)` **before** the `pre_exec` closures run
    (`~/.rustup/toolchains/stable-aarch64-apple-darwin/lib/rustlib/src/rust/library/std/src/sys/process/unix/unix.rs:347`
    versus `:388`). The child is then a process-group leader, and `setsid(2)` returns `EPERM` for a group leader.
  - The host documents the same rule. `crates/ide-core/src/process.rs:144-150` says "Use it in place of `own_group`: a
    group leader cannot start a session". The host's own daemon calls only `setsid` (`crates/ide-host/src/daemon.rs:187-193`).
  - Probe output: `process_group(0)+setsid: Err("Operation not permitted (os error 1)")`; `setsid only: Ok`.
  - With the `pre_exec` closure returning an error, as the design's `sys` wrapper would, `spawn()` fails every time.
    The `ensure` command then prints `start_timeout` or `lock_failed`, and every root falls back.
  - If the error were ignored instead, the server would stay in the host's session, which is also fragile.
- **Fix.**
  - In §3.3 step 4, drop `process_group(0)` and keep only `pre_exec(setsid)`; `setsid` already creates a new group.
    Treat a `setsid` failure as fatal.
  - Change the WP22 acceptance test so the host-kill emulation spawns `gleisdreieckd ensure` **through the real engine
    code path**. A re-implementation of `probe.py` in the test is not enough.
  - Add a unit test asserting `getsid(server) == server pid` and `getpgid(server) != launcher pid`.

### B2. The single instance queue: blocking IPC outside providers starves every editor provider. (blocker for the §1.4 plugin budgets)
- **Host facts.**
  - Calls are queued and never run concurrently in one instance (`plugins/README.md:3779-3780`).
  - "A provider call queued behind a long one is dropped at 50 ms like a slow one" (`plugins/README.md:1945-1949`).
  - The soft deadline is computed **at submission**: `actor.submit(Some(soft))` sets `give_up = now + soft`
    (`crates/ide-plugin/src/actor.rs:164`). A queued job past `give_up` is not run at all (`actor.rs:168-170`).
  - The provider path itself is in `crates/ide-host/src/plugins/providers.rs:454-466`.
  - Late answers are counted in `stats.slow_calls`, which Settings › Plugins shows (`providers.rs:529-531`).
  - A task (`tasks.begin`) is not a separate thread. It is the same call, extended to 60 s
    (`plugins/README.md:1023`, `wit/events.wit:112-113`).
- **Design spots that hold the instance** (any one of these, while it runs, drops every completion, hover, gutter and
  syntax call):

  | Design location | What blocks the instance |
  |---|---|
  | §6.5 (line 1202) | Long-polls `events.poll{wait_ms ≤ 2000}` inside `begin_task` for the **whole** sync. During a 60 s T2, every keystroke's provider call is dropped. |
  | §3.3 step 1, §7.2 | `ensure` through the blocking `run-command`: 4 s, or more (M4). |
  | §4.5 (lines 512-518) | Session 1000 ms, Command 3000 ms, Search 1200 ms × 4 pages, ticks of 150 ms every 500 ms while busy. |
  | §4.9 #31 | `bazel.query` with `timeout_ms ≤ 4500` (MCP). |

- **Consequence.** "Editor provider, cache miss ≤ 25 ms p99" (§1.4, line 100) and checklist item §13.3/8 ("no slow
  provider warnings") cannot hold while the daemon is busy, which is the normal state on 1M-target repositories.
- **Fix** (normative rule for `plugin/src/daemon/`): **outside a user-initiated command, no plugin call waits on IPC for
  more than 10 ms in total.**
  - Requests are written and the call returns. Replies are collected by the next tick or provider with
    `read(…, 0)`, or with a few milliseconds at most.
  - Never hold `begin_task` open across daemon waits. Show daemon job progress through the existing status item and
    `Status` events. If a host task is required, report and return within 10 ms per tick. A task must not stay open
    across ticks, because the handle ends with its call.
  - Ticks: at most 10 ms of work. Re-arm at 250 ms while replies are pending.
  - `ensure`: use `process.start` (non-blocking) and poll the child with `wait(0)` from ticks (M4).
  - Search: one RPC per `search(...)` call, read ≤ 300 ms (m6).
  - Only explicit user commands (`daemon-status`, `daemon-log`, `index-rebuild` …) may block, and for at most 1 s.
- **Acceptance.**
  - WP25: MockHost records the wall time of every non-editor entry point in daemon mode and asserts ≤ 10 ms with a
    `ScriptedPeer` that never answers.
  - WP31: zero late provider results (Settings › Plugins "late editor results") while a T2 sync runs on R100k.

---

## Major

### M2. The editor read-timeout rule cannot work as specified. (major)
- **Claim.** §4.5 (lines 505-508) and §6.4 (line 1191): `timeout = min(class.client_read_ms, budget_left − 150 ms)`,
  with `budget_left` "computed from the call class budget and the plugin clock at call entry".
- **Evidence.**
  - Provider calls run with the **hard** 500 ms as their store deadline: `f(rt, hard)` in `providers.rs:461`, and
    `Limits::edit_hard` in `crates/ide-plugin/src/types.rs:623-624`. So `remaining()` at entry is about 500 ms.
  - The **soft** 50 ms starts at submission, including queue time the plugin cannot see (`actor.rs:164`).
  - No WIT function exposes a deadline (`grep deadline|remaining wit/*.wit`, which is H24).
  - If `budget_left` is taken from 50 ms, then `50 − 150 < 2` and the plugin never reads, so every miss is `Pending`.
    If it is taken from 500 ms, a 20 ms read can land after the soft deadline whenever the call was queued for 30 ms or
    more, and the answer is dropped.
  - The plugin clock is `SystemTime` (`plugin/src/hostio.rs:133-137`). That is wall time, not monotonic, so the
    budget arithmetic breaks when NTP steps the clock.
- **Fix.**
  - Editor class: use a **fixed** read budget of ≤ 8 ms per provider call. The daemon targets p99 ≤ 3 ms (§1.4); set its
    server deadline `d` to 5 ms.
  - Other classes: `min(class_ms, remaining_estimate − 150 ms)`, where `remaining_estimate` comes from this per-entry
    table (the design currently reuses rough labels):

    | Entry point | Host budget |
    |---|---|
    | Providers | 500 ms hard; 50 ms soft from submission |
    | Run Anything suggest and run-config completion | 300 ms, including an interrupt at +50 ms (`crates/ide-host/src/plugins/mod.rs:1643, 1712, 1925-1931`) |
    | Search | 2 s **including queueing** (`crates/ide-host/src/plugins/search.rs:88, 134`; `plugins/README.md:4297`) |
    | Run-config export | 2 s from call start (`crates/ide-host/src/plugins/execution.rs:415-418`) |
    | Commands, events, timers | 5 s |
    | Tasks | 60 s, renewed by `report` |

  - Measure with `std::time::Instant` (WASI monotonic clock).

### M3. IPC `write` has no timeout and can trap the instance; a cancelled write corrupts the stream. (major)
- **Evidence.**
  - `write` takes no timeout (`wit/io.wit:251`). The host passes `remaining()` with no grace
    (`crates/ide-plugin/src/wit_host.rs:3399-3404`) to `write_all` (`crates/ide-host/src/plugins/ipc.rs:81-97`).
  - When the deadline is reached the epoch callback traps (`crates/ide-plugin/src/runtime.rs:1342-1349`). A trap counts
    as a crash. After 3 in a row the plugin is **Failed for the session**, fallback engine and Starlark editing included
    (`plugins/README.md:3780-3786`).
  - macOS AF_UNIX buffers are 8192 bytes (`sysctl net.local.stream.sendspace/recvspace`). So any write larger than
    about 8 to 16 KiB blocks until the daemon reads. That happens when the daemon is stopped (SIGSTOP, a debugger),
    swapping, or has a wedged reader thread.
  - §4.6 (lines 524-534) assumes the daemon always reads, and allows 256 KiB writes from timers.
  - Separately, `select!` drops `write_all` on cancellation or timeout (`ipc.rs:91-95`). A partly written frame then
    desynchronises the stream. §3.7 also marks the connection dead on *any* read/write error, which includes
    `cancelled` reads caused by ordinary typing (`actor.rs:291-299` calls `cancel_soft`). The result is a reconnect on
    every superseded completion.
- **Fix.**
  - **Credit-based flow control.** Every response header carries `rx`, the total bytes the daemon has consumed on the
    connection. The plugin keeps unacknowledged bytes ≤ 4 KiB and splits larger requests (`files.changed`,
    `build.start`) into ≤ 4 KiB writes, sent only while credit is available; the rest waits for the next tick. Then a
    write never blocks, whatever the daemon's state.
  - Any **write** error, including `cancelled`: close and reconnect, because a partial frame is possible.
  - A `cancelled` **read**: keep the connection.
  - Extend H19 to `write` and `connect`, either with a `timeout-ms` parameter or by returning a timeout instead of
    trapping.

### M4. `ensure` through blocking `run-command`: the worst case exceeds the budget, and a timeout is misread as a fallback reason. (major)
- **Evidence.**
  - Called from a 5 s tick, `io_timeout` = remaining − 250 ms (`wit_host.rs:2044-2047`).
  - §3.3 adds up waits that do not fit:

    | Step | Wait |
    |---|---|
    | 4: lock held by another `ensure` | up to 3 s |
    | then back to step 3, and step 5 waits for `ping` | up to 3 s |
    | §3.6 upgrade: shutdown wait, then a new start | up to 3 s + 3 s |

    That is 6 to 9 s against about 4.7 s available.
  - On timeout the host SIGKILLs the launcher's group and returns `failed` (`api.rs:3774-3786`). §7.2 maps "error code →
    Fallback(<code>)", so a slow first start, for example the macOS first-exec assessment of a new binary, turns into
    fallback mode.
  - Even when it succeeds, it blocks the instance (B2).
- **Fix.**
  - Start the launcher with `process.start`. The handle uses 1 of 8 slots briefly. On leader exit the host kills only the
    launcher's group (`api.rs:694-706`), and the server has its own session.
  - Poll `child.wait(0)` from ticks.
  - Cap `ensure`'s internal waits at ≤ 3 s in total, and print `{"ok":false,"code":"starting"}` when it is not ready.
  - In the plugin, treat a host timeout or kill, `start_timeout` and `starting` as "still Ensuring, connect again next
    tick". Only `no_workspace | path_too_long | unsafe_dir | crash_loop | incompatible | engine_missing` lead to fallback.
  - `ensure` then never runs inside a provider-sensitive window.

### M5. The normal install order leaves an unpinned grant that [Retry] can never fix. (major)
- **Evidence.**
  - `process:` grants are pinned to path and hash **at grant time** on PATH (`crates/ide-host/src/plugins/mod.rs:3699-3706`).
  - If the program is missing then, every start fails with `HostError::Failed` (not `Denied`): "`gleisdreieck-daemon`
    was not found on PATH when this permission was allowed. Restarting doesn't approve a program installed later … clear
    process:gleisdreieck-daemon in Settings › Plugins and select it again" (`api.rs:1532-1540`).
  - Users get the grant prompt when they install or update the plugin (`crates/ide-extension/src/ledger.rs:4-6`),
    usually *before* they install the daemon.
  - §9.5 step 5 says "After install, the user clicks [Retry] / runs `daemon-connect`". That fails permanently.
  - §6.2 `FallbackReason` has no matching case, and the `failed` error kind does not map to `NoProcessGrant` or
    `PinChanged`.
  - Remote projects behave differently and heal themselves: the server re-resolves unpinned programs on every sync
    (`crates/ide-host/src/plugins/remote.rs:116-131`).
- **Fix.**
  - Add `FallbackReason::Unpinned`, detected by the host text "was not found on PATH when this permission was allowed".
  - Message: "gleisdreieck-daemon was installed after you allowed it. Select 'process:gleisdreieck-daemon' again in
    Settings › Plugins." with [Open permissions] (`host::open_permissions`).
  - Mention the user-chosen executable option for installs that are not on PATH (`ledger.rs:432-441`).
  - Put "install the daemon first, then install or update the plugin" at the top of `docs/daemon-install.md`.
  - Add an upstream request (H25): re-resolve unpinned `process:` grants when the program appears, as remote already
    does, or return a distinct `not-pinned` error kind.

### M6. Engine lookup fails for the Homebrew layout, and `cargo install --git` re-pins the launcher on every upgrade. (major)
- **Evidence (Homebrew).**
  - The host spawns the pinned path with its parent directory canonicalised but **the file name as found**
    (`ledger.rs:475, 488`), for example `/opt/homebrew/bin/gleisdreieck-daemon`, which is a symlink into the keg.
  - §3.1 rules 2 and 3 resolve `realpath(launcher)`, which gives `…/Cellar/gleisdreieck-launcher/<v>/bin/`.
  - In the two-formula tap (§9.1), the engine lives in `…/Cellar/gleisdreieck-daemon/<v>/libexec/`, and Homebrew never
    links `libexec` into the prefix.
  - Result: `engine_missing` for every Homebrew user.
- **Evidence (`cargo install --git`).**
  - Cargo reinstalls when "the package version and source" change, and a git source includes the resolved commit. So
    "skips the launcher" (§9.1, lines 1370-1372) is wrong.
  - The rebuilt binary also embeds the checkout path (`~/.cargo/git/checkouts/<repo>-<hash>/<rev>/…`) in its panic
    locations, so its bytes and blake3 hash change.
  - The host then refuses it with "changed since it was approved" (`ledger.rs:391`). That defeats D21.
- **Fix.**
  - Lookup order:
    1. `<dir of argv0, final component not resolved>/gleisdreieckd`
    2. `<dir of argv0>/../opt/gleisdreieck-daemon/libexec/gleisdreieck/gleisdreieckd` (the Homebrew `opt` link)
    3. the current `realpath` rules
    4. `~/.local/share/…`
  - The daemon formula also installs `bin/gleisdreieckd`.
  - Cargo: document two commands, `cargo install --git … --tag launcher-v1 gd-launcher` (once) and
    `cargo install --git … --tag daemon-vX gd-daemon`. Build release artifacts with `--remap-path-prefix`.
  - WP28 acceptance: the launcher's blake3 is unchanged after `brew upgrade gleisdreieck-daemon`, after a second
    `cargo install` of a newer engine tag, and after `install.sh` of a newer engine.

### M7. Two daemons per workspace: the single-instance lock lives in a directory that depends on the environment. (major)
- **Evidence.**
  - §3.2 (lines 170-173): the run dir is fixed at `~/.cache/gleisdreieck/run/`, but the **state dir**, which holds
    `daemon.lock` (§3.4), honours `$GLEISDREIECK_STATE_DIR` and `$XDG_CACHE_HOME`.
  - A daemon started from a terminal with `XDG_CACHE_HOME` set, which is common on Linux, and one started by the IDE
    without it take **different** locks.
  - Both bind and `rename` onto the same `run/<w12>.sock`, and the last one wins. The result is two Bazel clients on
    one output base and two index writers.
  - The host's own daemon keeps the lock next to the socket (`crates/ide-host/src/daemon.rs:75-76`, `s-{key}.lock` in
    the run dir).
- **Fix.**
  - Put the lock at `run/<w12>.lock` in the fixed run dir.
  - Record the state dir in `daemon.json`. `ensure` and `serve` report `incompatible_state_dir` instead of starting a
    second daemon.

### M8. Home directories shared between machines (NFS, typical for SSH dev boxes): the socket and state collide across hosts. (major)
- **Evidence.**
  - The socket, alias and state paths are functions of `$HOME` and the workspace path only (§3.2).
  - On host B, a socket file created by host A refuses connections. `ensure` then "remove[s] a stale `<w12>.sock` (only
    now, under the lock)" (§3.3 step 4).
  - Whether `flock` works across hosts on NFS is U-31 (unverified), so the lock may not protect this.
  - Result: host A's daemon becomes unreachable (its socket was unlinked), A's clients start a second daemon, and the
    index directory is shared by daemons on two machines.
  - §3.9 says remote is "handled by the same code path", and this is exactly the remote case.
- **Fix.**
  - Before using `~/.cache`, check the filesystem with `statfs` (`MNT_LOCAL` on macOS; NFS/CIFS/FUSE magic on Linux).
  - On a non-local home: put the socket under a second optional grant `ipc:$XDG_RUNTIME_DIR/gleisdreieck/*` (per host,
    tmpfs; the plugin tries it first, and the host reports `XDG_RUNTIME_DIR is not set` cleanly), and the state under
    `/var/tmp/gleisdreieck-<uid>/`.
  - Always write a host id (`/etc/machine-id` or IOPlatformUUID) into `daemon.json`. Never unlink a socket whose
    `daemon.json` names another host.

### M9. The index goes stale for changes made while no IDE session is attached. (major)
- **Evidence.**
  - Change detection is the plugin's `files-changed` events, plus git and stat checks **at daemon start only** (§5.5.1).
  - `files-changed` covers only "paths in open projects" (`plugins/README.md:1647`).
  - The daemon stays alive for 30 min with no clients (§3.5). So "close the IDE → `git checkout` in a terminal →
    reopen within 30 min" serves an index for the wrong branch, with no `STALE` flags.
  - Large bursts, such as a checkout touching 10⁵ paths, arrive as one huge event that the plugin must then forward as
    50 `files.changed` RPCs (§6.5).
- **Fix.**
  - Run the startup reconciliation (recorded commit against `git rev-parse HEAD`, `status`, a stat sweep of BUILD and
    `.bzl` files) on the first `root.open` after a root had no session.
  - Subscribe to `vcs-changed` (`wit/events.wit:57`) and forward it as `files.changed{reconcile: true}`.
  - For any batch over 2,000 paths, send `reconcile` instead of the path list.

---

## Minor

### m1. No reconnect path is specified for the first call after the instance is rebuilt. (minor)
- **What drops the connection.** Connections die with the Store:
  - drop (`wit_host.rs:3375-3379`);
  - `clear_plugin` (`api.rs:1163-1172`);
  - idle reclaim after 300 s (`types.rs:626`);
  - interruption of a cancelled search or completion that overran its 50 ms grace (`actor.rs:300-311`,
    `crates/ide-host/src/plugins/mod.rs:1945-1948`);
  - crashes.
- **The gap.** The next call is often a provider. §7.2 bootstraps only "on adoption" from a tick or command, and the
  "ensure once per IDE session" flag (§3.6) lives in instance memory, which is lost.
- **Fix.**
  - `activate()` re-arms the root tick at 250 ms.
  - A provider with no connection may do `connect` plus a **pipelined** `hello{resume}` and `root.open` in a single
    write, with an 8 ms read. The local round trip is about 19 µs. Otherwise it returns *unknown*.
  - Keep the ensure-done marker in `host::storage` with the IDE process start time.

### m2. A dead connection cannot be detected the way §3.7 says. (minor)
- **Evidence.** `read` returns empty on EOF **and** on timeout (`wit/io.wit:253`; `ipc.rs:110-119`). After EOF every read
  returns empty at once. §3.7 "EOF on the connection" is therefore not observable.
- **Fix.** Treat the connection as dead when:
  - a write fails with `failed` (EPIPE); or
  - two reads with timeout ≥ 5 ms return empty in less than 1 ms; or
  - a `ping` gets no answer within 2 × its deadline when replies are overdue.

### m3. The temporary bind name breaks the stated path-length limit. (minor)
- **Evidence.** §3.3 `serve` binds `<w12>.sock.<pid>.tmp` (line 225), which is up to 12 bytes longer than
  `<w12>.sock`. With the final name limited to 100 bytes (`len(HOME) ≤ 58`), any `HOME` of 50-58 characters fails
  `bind` with ENAMETOOLONG on macOS (104-byte `sun_path`).
- **Fix.** Bind a short name such as `run/t-<pid>.sock` (≤ 17 characters, never longer than the final name), or apply the
  limit to the longest name used.

### m4. A user-started daemon is unreachable for project roots that differ from the canonical workspace root. (minor)
- **Evidence.**
  - §3.3 item 2 says "the plugin then needs only the `ipc:` grant". But `p12` aliases are created only by `ensure` /
    `root.alias` (§3.2, line 172).
  - Host matching is textual (`crates/ide-extension/src/capability.rs:272-302`).
  - So subdirectory project roots, symlinked checkouts, and `/tmp` versus `/private/tmp` on macOS never connect without
    a `process:` grant.
- **Fix.**
  - The plugin also tries the hash of the workspace root it finds by walking up its own root string (`project.read`
    `find_files` for `MODULE.bazel`/`WORKSPACE*`).
  - `serve --workspace X` creates aliases for both X as given and `realpath(X)`.
  - Document the remaining limitation.
  - Close U-38: the plugin passes its own string, so `ensure` must hash the raw `--project` argv, not the canonical path.

### m5. The consent mirror bypasses the host's `process:bazel` pin. (minor)
- **Evidence.**
  - The host checks path and hash before **every** start, and honours per-project user-chosen executables
    (`api.rs:1525-1541`; `ledger.rs:357-397`; `plugins/README.md:369-372`).
  - The daemon resolves `bazel` on its own inherited PATH (§8.3). A bazelisk that has been replaced, which the host
    would refuse, still runs in daemon mode, and project-specific executables are ignored.
- **Fix.**
  - State this in §8.1 and §8.5.
  - The daemon records the blake3 of the Bazel program per root at first use and shows a status warning, plus a
    [Restart daemon] action, when it changes.
  - Add the `bazelProgram` absolute path to `WireSettings`.

### m6. Search, export and MCP class numbers contradict the host budgets. (minor)
- **Evidence.**
  - Search gets 2 s **including queueing** and `limit` ≤ 200 (`search.rs:76, 88, 134`).
  - "≤ 1.2 s per page, ≤ 4 pages" (§1.4 line 103, §4.5 line 515) adds up to 4.8 s, and is unnecessary: 200 hits is
    about 30 KiB, one page.
  - On overrun the host cancels and, 50 ms later, **interrupts**, which drops the instance and every connection
    (`mod.rs:1925-1948`).
  - The run-config export likewise has 2 s (`execution.rs:415-418`).
  - MCP `bazel.query timeout_ms ≤ 4500` holds the instance for 4.5 s (B2).
- **Fix.**
  - Search: one RPC per call, read ≤ 300 ms.
  - Export: serve the cache file that ticks refresh in the background on `RunConfigsChanged`, plus at most one
    ≤ 500 ms RPC.
  - MCP queries: at most 3 s, as a job with polling.

### m7. U-40 is false: an async-filled gutter is not re-requested. (minor)
- **Evidence.**
  - The editor re-asks `line-markers` only on: doc change, save, the tab being shown again, marker icons changing, or
    `documentIndexesChanged` (`src/features/plugins/lineMarkerGutter.ts:180-205, 233-235`; `plugins/README.md:1937-1941`).
  - `documentIndexesChanged` is emitted only by `clear_plugin_navigation`
    (`crates/ide-host/src/plugins/navigation.rs:196-208`).
  - Nothing a plugin can call triggers a refresh. A miss on open therefore stays empty until the next edit.
- **Fix.**
  - The daemon answers `file.owners` synchronously from T0 or T1 (≤ 3 ms), and the provider does its single blocking
    RPC (≤ 8 ms, M2), so misses are rare.
  - Prefetch on `editor-focused`.
  - Rewrite U-40 as a known limitation, and add upstream H26: `editor.refresh-line-markers(path)`.

### m8. Launch environments that kill or restrict a detached daemon. (minor)
- **Linux.** systemd-logind `KillUserProcesses=yes` kills session processes, including `setsid` ones, at SSH logout.
  `openidea-server` shares this fate. The host already checks linger for its own services
  (`crates/ide-host/src/automations/boot.rs:298`).
- **macOS TCC.** A daemon started by a launchd unit (the U-30 fallback) is its own responsible process. A workspace under
  `~/Documents` or `~/Desktop` then fails the T0 walk with EPERM. An IDE-spawned daemon inherits the IDE's
  responsibility.
- **macOS Gatekeeper.** Browser-downloaded tarballs carry quarantine, and unsigned CLI binaries may be blocked or
  assessed slowly on first exec.
- **Fix.**
  - Document `loginctl enable-linger` or a `systemd-run --user` unit.
  - Map EPERM during the T0 walk to a clear status ("grant Full Disk Access / move repo").
  - Sign and notarize the macOS artifacts (WP28), or document `xattr -d com.apple.quarantine`.

### m9. Windows design gaps (WP30). (minor)
- `CREATE_BREAKAWAY_FROM_JOB` makes `CreateProcess` fail with ACCESS_DENIED when the IDE runs inside a job without
  breakaway permission. Retry without the flag.
- A named-pipe client gets `ERROR_PIPE_BUSY` when all instances are busy (`ipc.rs:53` opens once, with no
  `WaitNamedPipe`). The daemon must always keep one spare listening instance per pipe name.

### m10. Several unverified assumptions can be closed now. (minor)
- **U-35, confirmed.** By default one read returns ≤ 8 KiB on macOS (probe: 32 reads for a 256 KiB reply; 1 read with
  `SO_SNDBUF` = 1 MiB).
  - The daemon should set `SO_SNDBUF` ≥ 1 MiB on accepted sockets.
  - The plugin should pass `max_bytes` = the bytes the current frame still needs, because the host zero-allocates
    `min(max, 1 MiB)` per read (`ipc.rs:109`).
- **U-37, confirmed.** `process.*` checks only the capability: no window, interactive or trust gate
  (`wit_host.rs:2316-2338`).
- **U-30, confirmed by code** for host kills (all of them target `-pgid`). Only runtime confirmation remains.
- **U-40, false** (m7).

### m11. Frame and head-of-line costs on a single shared connection. (minor)
- **Evidence.**
  - The 8-byte header carries no request id (§4.1, lines 335-340). To skip a stale or unrelated frame, the plugin must
    run serde over the whole payload in wasm. Even `RawValue` scans all of it.
  - Editor calls start with `pump(0)` (§6.4, line 1195), which decodes whatever is buffered, such as a 128 KiB
    `buildfile.prefetch` reply or a 256 KiB `events.poll` page.
- **Fix.**
  - A 16-byte header with `id: u64`.
  - Editor-class pumps decode only their own id and frames ≤ 16 KiB, and leave the rest buffered for the tick.
  - The daemon writer sends editor-class replies first at frame boundaries.
  - Cap any unsolicited or prefetch reply at 64 KiB.

---

## Claims verified as correct (no change needed)

| Claim | Evidence |
|---|---|
| `ipc` is linked into every world, including providers | `wit_host.rs:65, 105, 145, 185, 225, 265, 305` |
| No window or trust gate on `ipc` | `wit_host.rs:3381-3418` |
| At most 8 connections per plugin; reads and writes up to 1 MiB each | `ipc.rs:41-46`, `wit_host.rs:3400-3409` |
| A read returns after one syscall | `ipc.rs:108-119` |
| `ipc:` paths: `~/` expanded from the host process's `HOME`; parent must match exactly; `*` only in the last segment | `capability.rs:236-302` |
| `.cache` is accepted (only `.` and `..` segments are refused) | `capability.rs:247` |
| IPC gets no unwind grace; `process` and `net` do | `wit_host.rs:2037-2048` |
| Timers fire from 250 ms up; at most 16 pending; scheduling needs no window | `wit_host.rs:1898-1915, 1962-1965`; `api.rs:3864-3876` |
| Idle reclaim after 300 s ends the instance and its handles | `crates/ide-host/src/plugins/mod.rs:2990-2992, 3448-3467` |
| Remote: plugins run on `openidea-server`; programs are pinned on the server, and unresolved ones are retried each sync | `plugins/README.md:3749-3762`; `remote.rs:1-7, 116-131` |
| Launcher pin check at spawn only; a running daemon is never re-checked | `api.rs:1525-1541` |
| No IPC wake-up event exists (WebSocket has `websocket-ready`, a precedent for H18) | `wit/events.wit:54` |
