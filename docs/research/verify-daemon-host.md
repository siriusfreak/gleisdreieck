# Verification: host facts behind the native `gleisdreieck-daemon` design

Scope: every OpenIDEA host behaviour that the "thin WASM plugin + native per-workspace daemon over
`ipc:`" design depends on. Source: `_ref/openidea` (HEAD `6b0490cc`, 2026-12-06). The files cited
here (`io.wit`, `ipc.rs`, `capability.rs`, `ledger.rs`, `api.rs`, `wit_host.rs`, `ide-core/process.rs`)
are byte-identical in `_ref/openidea-nightly`. Only `plugins/README.md` differs between the two.

Verdict labels:
- **CONFIRMED**: read in the code.
- **EMPIRICAL**: reproduced natively on this Mac (macOS, Python 3.15 emulation of the host's spawn/kill
  sequence; script in `/tmp/gd-daemon-probe/probe.py`).
- **INFERRED**: follows from code, but not exercised end to end in the IDE.
- **UNVERIFIED**: no evidence in the tree.

---

## 0. TL;DR

| # | Question | Answer |
|---|---|---|
| 1 | `ipc:` path forms | Absolute `/…`, `~/…`, `$TMPDIR/…`, `$XDG_RUNTIME_DIR/…`, or `\\.\pipe\…`. A `*` is allowed **only in the last segment**. The parent directory must match **exactly** (no recursion, no directory grants). Matching is textual after env expansion, with no symlink canonicalisation. Never TCP. |
| 1 | Risk / prompt | **High** ("equivalent to running arbitrary code on the project machine"). It is asked for once, at install or update, on the separate high-risk page. There is no runtime prompt. Needs `engines.openidea ^1.4`. |
| 1 | Limits | At most 8 connections per plugin. Up to 1 MiB per `read`/`write`. Each op is bounded by the **remaining call budget**. IPC gets **no 250 ms unwind grace** (process/net do). |
| 1 | 50 ms provider round trip | **Yes.** A native Unix-socket RTT is about 19 µs (EMPIRICAL). The host adds one `block_on` per op. Provider calls run under a 500 ms hard deadline, and results after 50 ms are dropped. A 5–20 ms round trip fits. |
| 1 | Remote / SSH | WASM runs **on `openidea-server`**. The socket is on the **project machine**. `~`/`$TMPDIR` expand from the **server process's** env. |
| 1 | Windows | Named pipes only (`\\.\pipe\…`). On Windows a `~/…` socket path cannot work: `connect` opens a named pipe. |
| 2 | `process:` pin | Resolved **once at grant time** on the IDE's PATH, then pinned by absolute path + **blake3** of the file. The hash is re-checked before **every** start. Upgrading the binary means "confirm again". On remote projects the program is pinned on the **server's** PATH. |
| 2 | Kill mechanism | Unix: `SIGKILL` to the **process group** (`kill(-pid)`). Children are spawned with `process_group(0)`, not `setsid`. Windows: `taskkill /T /F` from the tracked pid, with a parent-pid tree walk. **No job object for plugin processes.** It fires on handle drop, `kill`, timeout/cancel, window close, idle reclaim, plugin stop, **and as soon as the leader exits**. |
| 2 | Can a daemon detach? | **Yes on Unix** (EMPIRICAL). Use `fork → setsid → (fork) → daemon`, redirect fds 0/1/2 away from the host pipes, and have the launcher wait until the socket is up. Windows: INFERRED yes (break the parent chain), not tested. |
| 2 | Pipes | The daemon **must not keep the inherited stdout/stderr**. Otherwise `run` blocks forever in `join()` after the leader exits, and `child.wait` never reports a status (EMPIRICAL + code). |
| 3 | Call sites | `ipc` is imported in every world (commands, events, timers, providers, run-config hooks, syntax). It needs no window, no interactive context and no trust check. The only gate is the capability and the budget. |
| 3 | Push from daemon | **No IPC readiness event exists.** The plugin must poll: timers (≥ 250 ms), or reads inside a task. Alternative push channel: a loopback `ws://` WebSocket (`net:127.0.0.1`, medium risk), which raises `websocket-ready` wakeups. |
| 4 | Daemon file watching | Nothing in the host forbids it. On Linux, the daemon and the IDE draw from the **same per-user inotify budget**. When it runs out, the IDE falls back to 2 s polling. |
| 5 | Daemon-written files | The host picks them up exactly like `project.write` output. Both are plain disk writes seen by the OS watcher: `.classpath` re-detects roots, `pyrightconfig.json` is forwarded to the LSP, `.bazelbsp` has no consumer. The daemon loses `project.write`'s unsaved-buffer and `.git` guards. |
| 6 | Policy | Nothing refuses or flags a detached helper. `process:`/`ipc:` are documented as "arbitrary code". The host's own `openidea-server` uses the exact same setsid + Unix socket + flock pattern. A daemon binary **cannot ship inside the `.oiplugin`**: packages hold only referenced files, and unpacking drops the exec bit. |

---

## 1. `ipc:` capability

### 1.1 WIT surface — CONFIRMED
- `wit/io.wit:244-260`:
  - "Local sockets on the project machine, including the server for remote projects. Requires
    `ipc:<path>`; host-expanded `~/`, `$TMPDIR/`, `$XDG_RUNTIME_DIR/` and Windows `\\.\pipe\name` are
    accepted. API 1.4."
  - `connection.write` (≤ 1 MiB, "subject to the current call's budget and cancellation").
  - `read(max-bytes, timeout-ms)` ("Reads up to 1 MiB; empty on EOF or timeout. Zero timeout only checks").
  - `close`.
  - `connect(name)` ("absolute Unix socket or Windows named pipe; never TCP").
  - "At most eight per plugin; dropping closes it, as does stopping the plugin."
- README duplicates: `plugins/README.md:382` (table, **high**), `:1029` (SDK row: "Runs on the project
  server in remote projects"), `:2348` (`engines.openidea = "^1.4"`), `:2390-2395`.

### 1.2 Accepted path forms and matching — CONFIRMED (`crates/ide-extension/src/capability.rs`)
- Syntax, `validate_ipc_name` (`:235-256`):
  - The name must start with `/`, `~/`, `$TMPDIR/`, `$XDG_RUNTIME_DIR/` or `\\.\pipe\`.
  - It must not contain NUL or `?`, must be ≤ 4096 bytes, and its last segment must be non-empty.
  - It must have no `.`/`..` segment.
  - `*` is allowed **only in the last segment**, and only in a grant (`pattern=true`). `connect` names may not contain `*`.
  - Error text: "ipc: use an absolute socket path or \\\\.\\pipe\\name; only the last grant segment may contain '*'".
- Expansion, `expand_ipc_name` (`:258-270`):
  - `~/`→`$HOME`, `$TMPDIR/`→`$TMPDIR`, `$XDG_RUNTIME_DIR/`→`$XDG_RUNTIME_DIR`, read with
    `std::env::var` **in the host process**.
  - An unset variable is an error ("TMPDIR is not set"), not a fallback.
  - No shell is involved.
- Matching, `ipc_matches` (`:272-302`):
  - Both the grant and the requested name are expanded, then split at the **last** separator.
  - The parent parts must be **string-equal** (`parent != other → false`). Only the last segment is
    glob-matched, with `*` = any run of characters.
  - Consequences:
    - Prefix/directory grants do not exist. `ipc:~/.cache/gd/*` covers `~/.cache/gd/x.sock` but not
      `~/.cache/gd/ws1/x.sock`.
    - Per-workspace sockets must be **flat files in one fixed directory**, e.g. `~/.cache/gleisdreieck/run/<hash>.sock`.
    - There is no canonicalisation. On macOS, `/tmp/x` and `/private/tmp/x` are different names. Use one
      spelling in both the manifest and `connect`.
    - The tests confirm all of this: `:580-593`. `ipc:/tmp/*/socket`, `ipc:/tmp/`, `ipc:relative` and
      `ipc:/tmp/../socket` are rejected, and `/tmp/discord-ipc-dir/evil-socket` is not covered by
      `/tmp/discord-ipc-*-socket`.
- Parsing: `"ipc" =>` at `:379-382`. Display: `:329`. Describe: `:176-178`.
- Host entry, `crates/ide-plugin/src/wit_host.rs:3380-3396`: validate the unexpanded name (no `*`), then
  `require(Capability::Ipc(name))` (grant covers name), then expand, then `ipc_connect` with timeout
  `self.remaining()`.
- **Practical guidance:**
  - `$TMPDIR` is usually **unset on Linux**. `$XDG_RUNTIME_DIR` is unset in many SSH/container sessions,
    where both the grant check and `connect` fail.
  - `~/` is the only prefix that is reliably present on macOS and Linux, local and remote. Declare one
    grant: `ipc:~/.cache/gleisdreieck/run/*`. Add `ipc:\\.\pipe\gleisdreieck-*` for Windows.
  - Keep the expanded path **≤ 96 bytes**. The host's own daemon uses this margin because of
    `sun_path` = 104 bytes on macOS and 108 on Linux (`crates/ide-host/src/daemon.rs:28-29`; its
    fallback is `/tmp/openidea-<uid>`, `:77-85`). A second fallback grant on `/tmp` would have to be a
    flat pattern (`ipc:/tmp/gleisdreieck-*`), and `/tmp` is open to name squatting.

### 1.3 Risk and prompts — CONFIRMED
- `Ipc(_)` → `Risk::High` (`capability.rs:120-131`).
- High = "Separate dialog: 'equivalent to running arbitrary code on this machine'" (`:91-92`).
- Description: "Connect to local socket {path} — equivalent to running arbitrary code on the project
  machine" (`:176-178`).
- The manifest must target API ≥ 1.4 for `ipc:` (`crates/ide-extension/src/manifest.rs:410-416`).
- When it is asked:
  - Once, when installing, or when an update adds it. Updates that add no capability are silent:
    `crates/ide-extension/src/ledger.rs:4-6`.
  - There is **no runtime prompt**. The `net:ask`-style flow exists only for `net:`.
  - Declared under `optional`, it can be refused or revoked without breaking the rest of the plugin
    (README `:351-356`, `:390-395`). The small-repo in-WASM fallback can key off `denied`.

### 1.4 Connection limits, sizes, timeouts, budgets — CONFIRMED (`crates/ide-host/src/plugins/ipc.rs`)
- **8 connections per plugin** (`:40-47`). The ninth fails with `invalid` "at most eight IPC
  connections per plugin". The count is per plugin id, not per window.
- `connect` (`:48-61`):
  - Unix: `tokio::net::UnixStream::connect(name)`. Windows: `named_pipe::ClientOptions::new().open(name)`.
  - Bounded by `timeout` (= remaining call budget) and the cancel token.
- `write` (`:81-97`): `write_all` under `timeout(remaining)`. The 1 MiB cap is checked in
  `wit_host.rs:3399-3405`.
- `read` (`:98-122`):
  - One `read()` syscall, up to `min(max, 1 MiB)` bytes. It returns what arrived; it does **not** fill the buffer.
  - It races cancel, connection-closed, data and `sleep(timeout)`. On timeout it returns an empty
    vector, indistinguishable from EOF. Message framing is the daemon protocol's job.
  - The timeout is `min(timeout-ms, remaining())` (`wit_host.rs:3406-3409`).
- **Budget interplay:**
  - Host calls do not burn wasm fuel; fuel counts wasm instructions only. They do consume wall clock.
  - `remaining()` = call deadline − now (`wit_host.rs:2035-2039`). The epoch callback traps the
    instance as soon as `now ≥ deadline` (`crates/ide-plugin/src/runtime.rs:1342-1351`).
  - `process.run*` and `net` use `io_timeout()` = remaining − 250 ms grace (`wit_host.rs:2041-2047`,
    `2019`). **IPC does not.** It passes `remaining()` straight through.
  - Consequence: a `read(…, big)` or a blocked `write` that runs to the deadline returns, and then the
    instance is **trapped**. That counts as a crash, with backoff, and Failed after 3 in a row
    (README `:3780-3786`).
  - Always pass explicit read timeouts that leave headroom.
- **50 ms providers:**
  - Edit-path calls are submitted with `soft = 50 ms` and run under `hard = 500 ms`
    (`crates/ide-plugin/src/types.rs:619-633`; `crates/ide-host/src/plugins/providers.rs:454-465`;
    `mod.rs:2014-2018`).
  - A result arriving after 50 ms is dropped, but the call keeps running, and the plugin's single
    call queue stays blocked behind it (README `:3773-3780`).
  - A native Unix-socket echo of 200 bytes took **18.8 µs** per round trip (EMPIRICAL).
  - Therefore a provider can afford `write` + `read(…, ~30 ms)` against a daemon that answers from its
    index in 5–20 ms. Keep responses small: JSON decode runs in wasm and costs fuel and time.
- **One call at a time per plugin instance** (README `:3778-3779`). A task that blocks in a long
  `read` delays every provider call. Long daemon operations must be polled: short reads inside a task
  plus `task.report` to renew the 60 s budget, or timers.

### 1.5 Lifetime of connections — CONFIRMED / INFERRED
- Connections close on resource drop (`ConnectionRes::drop` → `ipc_close`, `wit_host.rs:3370-3379`)
  and on plugin stop or failure (`clear_plugin` → `connections.clear(plugin)`,
  `crates/ide-host/src/plugins/api.rs:1163-1172`; `ipc.rs:128-136`).
- They are **not** tied to a window. `forget_client` (`api.rs:1074-1108`) touches processes, timers
  and prompts, not `connections`.
- Idle reclaim (5 min, README `:346-349`; `mod.rs:2987-2992`, `3447-3468`) drops the actor. Its
  thread owns the Store (`crates/ide-plugin/src/actor.rs:377-394`), so the resources and the
  connections go with it. INFERRED: reclaim itself only calls `kill_processes`. The daemon must expect
  clients to disappear and reconnect at any time.

### 1.6 Remote / SSH / WSL / container projects — CONFIRMED
- `crates/ide-host/src/plugins/remote_host.rs:1-12`: "Wasm runs where the project is, so
  `openidea-server` hosts the desktop's code plugins". The grants travel with the sync.
- README `:3749-3762`: "Plugin code runs where the project is… `process:` programs are resolved on
  its `PATH`".
- README `:2393`: "A remote project's connection runs on the server".
- Therefore:
  - The socket, the daemon and Bazel all live on the project machine.
  - `~`/`$TMPDIR` expand from the env of the **`openidea-server` daemon process**, which a plugin-spawned
    daemon inherits via `prepare()`/`host_env`.
  - The `process:` pin is made on the server (`crates/ide-host/src/plugins/remote.rs:1-7`, `:122`).
    The daemon binary must be on the remote PATH when the grants are synced.
  - Note: `openidea-server` itself survives desktop window close (`daemon.rs:1-8`). Plugin instances
    there follow the same reclaim rules.

### 1.7 Windows named pipes — CONFIRMED (code), not run
- `\\.\pipe\name`: validated `capability.rs:237,242`. The connect path is at `ipc.rs:52-53`.
- The pipe namespace is machine-global. The daemon must create the pipe with an ACL for the current
  user only. The host does no peer or ownership checking, and neither can the plugin.

---

## 2. Spawning the daemon

### 2.1 `process:<program>` pinning — CONFIRMED
- Parse (`capability.rs:383-388`): a bare program name or an absolute path; relative paths with `/`
  are rejected.
- At grant time:
  - `resolve_binary` → `ledger::resolve_program(program, PATH)` (`crates/ide-host/src/plugins/mod.rs:3699-3706`).
    It uses only absolute PATH entries, canonicalises the directory and keeps the file name, so
    multicall shims still work (`ledger.rs:443-490`).
  - It then records `BinaryGrant { path, hash: blake3 }` (`ledger.rs:37-41`, `506-510`; stored at
    `mod.rs:3681-3696`).
  - If the program was not on PATH at grant time, the grant has no pin. A later install does not fix
    that: "clear {cap} in Settings › Plugins and select it again" (`api.rs:1525-1541`).
- On every start, `approved_program_in_project` → `pin.verify()`, which re-hashes the file.
  - A changed file gives `denied` "changed since it was approved for {cap}; confirm the plugin's
    permissions again" (`ledger.rs:380-397`).
  - A per-project or user-chosen executable (Settings › Plugins) overrides the global pin
    (`ledger.rs:357-378`, `approve_program` `:432-441`; README `:2417-2423`).
- **Upgrade = re-approval.** Every `cargo install`/brew upgrade of `gleisdreieck-daemon` breaks spawning
  until the user re-confirms.
  - Mitigation (allowed by the host, but call it out to users): pin a tiny, rarely-changing launcher
    (`gleisdreieck-daemon` = launcher) that execs a versioned engine binary. Only the launcher file is
    hashed.
- The pin is checked only at spawn. A running daemon is never re-checked.

### 2.2 How the host spawns and kills — CONFIRMED
- Spawn:
  - `run`/`run-command`/`run-captured`: `prepare()` + `own_group()` (`api.rs:3730-3742`).
  - `start`/`start-stream`: same (`api.rs:3908-3922`).
  - `own_group` = `CommandExt::process_group(0)` on Unix and a no-op elsewhere
    (`crates/ide-core/src/process.rs:132-142`). It is **not** `own_session`/`setsid`, which exists at
    `:144-160` but is not used for plugin processes.
  - stdin/stdout/stderr are always piped for `start` (`api.rs:3916-3920`).
- Kill = `ide_core::process::kill_tree` (`process.rs:162-174`):
  - Unix: `signal_group` → `libc::kill(-pid, SIGKILL)` (`:305-315`), i.e. the **original process
    group only**.
  - Windows: `taskkill_tree_of(pid)` (`:328-345`) → `taskkill /T /F /PID` plus a wait. The tree comes
    from a Toolhelp snapshot of `(pid, ppid)`, counting only children created after their parent
    (`descendants_with`, `:581-597`).
  - Job objects (`windows_job`, `:660+`) are used by runs, DAP and DB tunnels, **not** by plugin processes.
- When the kill fires:
  - `child.kill()` (`api.rs:622-633`).
  - Handle drop → `release_process` (`wit_host.rs:362-366`; `api.rs:4037-4042`).
  - `run*` on timeout or cancel (`api.rs:3773-3786`).
  - Window close for processes started with that window as client (`forget_client`, `api.rs:1091-1105`;
    `io.wit:227-230`).
  - Idle reclaim (`mod.rs:3447-3468` → `kill_processes`, `api.rs:1270-1279`).
  - Plugin stop or failure (`clear_plugin`, `api.rs:1170`).
  - **And whenever the leader exits**: `try_wait_process` sees the exit (`waitid … NOWAIT`), then runs
    `kill_tree` before reaping (`api.rs:694-716`).
- The host does no PID tracking of grandchildren, no `PR_SET_PDEATHSIG`, and no app-wide group kill.
  A grep finds no `PDEATHSIG`/`killpg(0)` anywhere.

### 2.3 Can a daemon detach and survive? — EMPIRICAL (Unix), INFERRED (Windows)
- Emulation (`/tmp/gd-daemon-probe/probe.py`): `Popen(process_group=0)` with piped stdio,
  the launcher exits, then `kill(-pid, SIGKILL)`, matching `try_wait_process`.

  | Launcher variant | stdout EOF for host reader | Daemon alive after group SIGKILL |
  |---|---|---|
  | fork → `setsid` → fork; daemon `dup2(/dev/null)` on 0/1/2 | yes | **yes** (socket RTT 18.8 µs) |
  | same, but daemon keeps inherited stdio | **no (reader blocks)** | yes |
  | plain fork, no `setsid` | yes | **no (killed)** |

- Rules for the launcher (`gleisdreieck-daemon ensure --workspace <root>`):
  1. Move to a new session (`setsid`), which also creates a new process group. A double fork is
     optional on Unix but harmless.
  2. Redirect fds 0/1/2 to `/dev/null` or a log file, and close every other inherited fd.
     - With `run*`, after the leader exits the host `join()`s the reader threads, which read to EOF
       (`api.rs:3788`). This wait has no timeout. Host calls cannot be interrupted by the epoch, so a
       daemon holding the pipe hangs that plugin call.
     - With `start`, the final chunk with `status` only comes once the readers finish (`api.rs:638-649`; `io.wit:186-196`).
  3. The launcher **must not exit before the daemon has called `setsid`**. Otherwise the leader-exit
     group kill reaches the child. Wait for the socket to accept, like `openidea-server --attach`
     (`daemon.rs:180-200`, `STARTUP_TIMEOUT` 15 s).
  4. `chdir` away from the project root (the cwd is the project root, `api.rs:1720-1724`). Note that
     the env holds only what the plugin added, plus the host env.
- Launch with `process.run-command` (blocking, no handle slot, `io_timeout` = budget − 250 ms) from a
  command or inside a task.
  - `start` costs one of the 8 process slots until the handle is dropped (`api.rs:3895-3903`).
  - The host would kill the daemon when the handle is dropped, but only the launcher's group dies,
    and the daemon has left it.
- Windows (INFERRED):
  - `taskkill /T` and `descendants_with` walk live parent links from the tracked pid. A daemon whose
    parent (an intermediate process) has already exited is not found.
  - Use `CreateProcess(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)` from
    an intermediate that exits before the launcher.
  - No job object constrains plugin children, unless the IDE itself runs inside an outer job.
    UNVERIFIED at runtime.
- Host precedent: `crates/ide-host/src/daemon.rs`. `openidea-server` is a per-project daemon that the
  attach shim spawns with `setsid`, stdio null and log on stderr (`:183-193`). It uses a deterministic
  socket path from a blake3 of the project path (`:64-95`), a private 0700 directory and a 0600
  socket (`:96-120`, `:386`), `flock`, and idle exit (`EMPTY_IDLE_EXIT` 30 s, `:32-33`). This is
  the same architecture, so copy its hardening.

### 2.4 Alternatives for starting the daemon — CONFIRMED (surface), INFERRED (lifecycle)
- **Language-server declaration:**
  - A plugin language's `language-servers` command is a derived optional `process:` grant (README `:390-395`).
  - LSP servers are spawned with `own_group` + `kill_on_drop` (`crates/ide-jsonrpc/src/lib.rs:441-442`),
    so they die with the IDE's server lifecycle. A thin "LSP shim" that attaches to or starts the
    setsid daemon survives the same way as above.
  - Bonus: `lsp:<server>` (high, API 1.9) gives `language_server_request/notify` for custom methods.
    Limits: ≤ 1 MiB params, the call budget, **trusted projects only**, and `not-found` when the
    server is not running (README `:1137-1168`).
  - That is a second RPC path, and it also gives host-managed restart. It does not replace `ipc:`
    for providers (one extra hop through the IDE's LSP client).
- **Terminal** (`views.open-terminal`, README `:1057`) or a Run configuration (`run.start`, `:1060`):
  - Both run the approved `process:` program.
  - Runs use job objects on Windows and group kill on Unix, so a non-detached daemon dies with the
    tab or run.
  - Only useful as a manual or debug launch path.
- The user can also start the daemon outside the IDE (CLI, launchd/systemd user unit). The plugin
  then only needs `ipc:`, with no `process:` grant.

---

## 3. Calling the daemon from every plugin entry point — CONFIRMED
- The `ipc` interface is linked into every generated world: the main `plugin` world and each optional
  provider world (`wit_host.rs:17-33`, `36-70` with `"openidea:plugin/ipc"` at `:65`, repeated at
  `:105, 145, 185, 225, 265, 305`; `wit/plugin.wit:31`).
- `connect`/`read`/`write` call neither `require_window()` nor `require_interactive()`
  (`wit_host.rs:609-624` vs `3380-3418`), and do no trust check. They work equally from commands,
  events, timers (`events.schedule`, 250 ms – 24 h, ≤ 16 pending, `wit_host.rs:1898-1915, 1964-1965`;
  `events.wit:98-106`), `on-schedule`, providers (50/500 ms), run-configuration hooks and tasks.
- Plugins do not run at all in Restricted Mode (`mod.rs:3036-3041`; `views.rs:63-65`).
- Push: there is **no IPC event** (no `ipc` in `events.wit`), so the daemon cannot wake the plugin
  over the socket.
  - Option A: timers plus short polling reads.
  - Option B: a loopback WebSocket.
    - `net:127.0.0.1` (medium) allows plaintext `ws://` only on loopback (`websocket.rs:274-297`;
      README `:1771-1783`).
    - Frames raise `websocket-ready` events, which activate the plugin (README `:1641`).
    - TCP loopback is reachable by every local user, so the daemon must require a token. Use a file
      under the 0700 run dir that the plugin reads through `fs.read:`, or pass it in the ipc handshake.

---

## 4. File watching
- The daemon can watch natively; no host feature interferes.
- The IDE watcher (`crates/ide-vfs/src/watch.rs:1-11, 27-31, 46-51`):
  - macOS and Windows: one recursive native watch.
  - **Linux: one inotify watch per non-excluded directory.**
  - When watches run out it falls back to **polling every 2 s**.
- In a monorepo with millions of targets on Linux, a second per-directory inotify watcher in the
  daemon competes for the same `fs.inotify.max_user_watches`. It can push the IDE into polling mode,
  and the reverse also happens.
- Recommendations:
  - Use Watchman / `git fsmonitor` in the daemon if available.
  - Or watch only `BUILD*`, `*.bzl`, `MODULE.bazel` and `WORKSPACE*` directories.
  - Or forward the plugin's `files-changed` events (debounced, `events` capability, README `:1647`).
- `events.watch-paths` (API 1.18) is a host watch for paths outside the project. It is optional and
  does not conflict.
- `bazel-*` symlink trees are not followed by the IDE indexer (see `verify-project-model.md`, "Excluding `bazel-*`").

## 5. Daemon writing project files
- `project.write` is a plain disk write: `check_unsaved` → `ide_vfs::save_text`, atomic, keeps the
  encoding (`api.rs:4300-4320`). There is no special notification, so the host sees it through the
  same OS watcher as any external writer.
  - Debounce is 100 ms, max 1 s (`watch.rs:27-29`).
  - Unmodified open documents follow disk changes; autosave never overwrites a newer disk file
    (`crates/ide-host/src/ops/doc.rs:101-102`).
- Live pickup is therefore the same for daemon writes (CONFIRMED):
  - `.classpath` is in `BUILD_FILES` (`crates/ide-workspace/src/roots/detect.rs:121-137`). A change
    re-runs root detection live (`crates/ide-host/src/project.rs:748-779`).
  - LSP `workspace/didChangeWatchedFiles` is forwarded to the servers that registered globs, which
    covers jdtls `.classpath` and pyright `**/pyrightconfig.json` (`crates/ide-lsp/src/lib.rs:3579-3692`,
    `crates/ide-lsp/src/file_watch.rs:1-2`).
  - `.bazelbsp`: nothing in the host reads it. Only `.bsp/`/`buildServer.json` for sourcekit is
    looked at (`crates/ide-host/src/ops/xcode_bsp.rs:41, 91`).
  - `.openidea/settings.toml` is **not** re-read live (`verify-project-model.md` §a.2).
- What the daemon loses compared with `project.write`:
  - The refusal while the editor has unsaved changes (`api.rs:4359-4367`).
  - The ban on writing inside `.git` (README `:416-419`).
  - The 16 MiB cap.
  - The daemon must take care not to clobber a dirty buffer of e.g. `pyrightconfig.json`. Merge, or
    skip when the file was user-authored.
- Remote: the daemon writes on the project machine, and the server-side watcher sees it.

## 6. Policy: anything that refuses or flags this pattern?
- No code detects detached children, orphaned processes or socket servers (grep for
  `orphan|detach|outlive|survive` in `plugins/`). The host even comments "Both pipes closed: the
  program is done (or detached them)" (`api.rs:1606`).
- `process:` and `ipc:` are explicitly "equivalent to running arbitrary code" (high risk, separate
  dialog; README `:351-356, 374, 382`). The install page shows the exact program and socket. That is
  the whole policy.
- `io.wit:198-201` ("Dropping the handle kills it… so a plugin cannot leak one") and README `:346-349`
  ("Keep nothing in memory you can't rebuild") describe intent for **handles**. They are not a
  prohibition. A detached daemon escapes the host's cleanup by design, so the daemon needs its own
  idle exit and per-workspace lock.
- Distribution:
  - A package contains only the manifest, the files its declarations reference, the component and
    licences (`crates/ide-extension/src/package.rs:1-6`; `crates/ide-host/src/plugins/market.rs:515-525`).
  - Unpacking uses `std::fs::write`, so the exec bit is lost, and links are refused (`package.rs:197-258`, `:228-229`).
  - `resolve_program`/`approve_program` require an executable file (`ledger.rs:432-441, 493-504`).
  - **The daemon must be installed separately** (release download, `cargo install`, brew) and found
    on PATH at grant time, or chosen in Settings › Plugins.
  - The community registry's own rules live in an external repo (README `:4094-4108`,
    `l0ng-ai/openidea-plugins`). UNVERIFIED here.
- Trust: `run_process` is documented as "a trusted project" only (README `:1050`). Plugin code does
  not run in Restricted Mode. `ipc` has no extra trust gate.

## 7. Design consequences (for DESIGN.md v3)
1. Manifest:
   - `required`: `project.read`, `storage`, `events`.
   - `optional`: `ipc:~/.cache/gleisdreieck/run/*`, `ipc:\\.\pipe\gleisdreieck-*`,
     `process:gleisdreieck-daemon` (launcher).
   - If either `ipc:` or `process:` is denied, fall back to the in-WASM engine.
2. Socket = `~/.cache/gleisdreieck/run/<blake3(root)[..16]>.sock` (≤ 96 bytes), 0700 directory.
   - The plugin passes the `~/…` form. The daemon expands `$HOME` itself; the plugin cannot read env.
3. Bootstrap:
   - `connect`; on `failed`, `run-command gleisdreieck-daemon ensure --workspace <root>` inside a task.
   - The launcher daemonises (setsid, stdio → log), waits for the socket, then exits 0.
   - Then `connect` again.
4. Protocol:
   - Length-prefixed frames. `read` returns partial data and treats an empty result as both timeout and EOF.
   - Request ids, plus a cancel message, because wasm calls are serial.
   - Every read carries an explicit timeout below the remaining budget: providers ≤ 30 ms, commands
     ≤ 4 s, tasks ≤ 55 s plus `report`.
5. Paging: no response over 1 MiB per read. Use query and paging RPCs, never "send me the index".
6. Push: progress and BEP streaming come from polling inside tasks, or from timers at 250 ms+. Use a
   token-authenticated loopback WebSocket only if latency demands it.
7. Remote: the same code path. The daemon must be installed on the remote PATH before the grant sync.
8. Daemon hardening, copied from `crates/ide-host/src/daemon.rs`: `flock`, owner check, 0600 socket,
   idle exit, and a version handshake so that a re-pinned launcher can replace an old engine.
