# WP19 day-1 host spike (v3 daemon) — 2026-12-07

Scope (docs/DESIGN-v3-daemon.md §12.1 WP19, E-19): on the **real** OpenIDEA nightly (v0.1.58-nightly.20261205,
plugin API 1.21, `openidea-server --stdio` = host mode of `docs/runtime-harness.md`), a minimal plugin talks to a Python
server in `~/.cache/gleisdreieck/run/` and starts a detaching launcher with `process.start`; and, with Bazel 8.2.0 on the
synthetic 1 M workspace, the single-package query latency after one BUILD edit (U-45) and the main-server tax after a
full load (U-44 method). Machine: the reference machine of §16.6 item 2 (Apple Silicon, 10 cores, 64 GiB, macOS).

Everything is reproducible from `docs/research/artifacts/v3-spike/`:

| File | What |
|---|---|
| `plugin/` | spike plugin `gdspike.ipc` (Rust, `vendor/openidea-plugin`; grants `events storage ipc:~/.cache/gleisdreieck/run/* process:gd-spike-launcher`); build: `cargo build --release --target wasm32-wasip2` in that directory, copy the wasm to `plugin/dist/plugin.wasm` |
| `spike_server.py` | socket server; per connection one control line `MODE echo|sink|silent|close-after <ms>` |
| `gd-spike-launcher` | the §3.3 `ensure` shape without the lock: connect, else `fork` → child `setsid()` (no process group), fds 0/1 → /dev/null, 2 → log, close ≥ 3, `exec` the server; parent poll-connects every 20 ms ≤ 3 s, prints one JSON line |
| `run-spike.mjs` | Node driver (StdioHost): installs the spike, runs every probe below, prints JSON |
| `run-writeblock.mjs` | bytes a write puts on the wire before it blocks |
| `bazel-spike.py` | U-44/U-45 on a copy of the synthetic 1 M workspace with a private `--output_user_root` |
| `results/` | raw JSON of the runs quoted here (`ipc-spike-full.json`, `ipc-spike-quick.json`, `ipc-writeblock.json`, `bazel-spike.json`) + the plugin's log lines |

## 1. IPC from the plugin (host `ipc` interface)

All times are measured inside the wasm with `std::time::Instant` (WASI monotonic clock). "Full run" =
`results/ipc-spike-full.json`; the quick run (`ipc-spike-quick.json`, same probes, first command of a fresh server)
shows the cold-start outliers.

| Probe | Result |
|---|---|
| `connect` (`~/` form; absolute form; alias symlink `spike-alias.sock → spike-echo.sock`) | 38–100 µs warm (1.5 ms on the very first call after server start). The `~/.cache/gleisdreieck/run/*` grant also covers the absolute path. **Alias symlink connect works** (§3.2 aliases). |
| Echo 200 B × 200 (`write` + `read(timeout 50)` until complete) | p50 **11 µs**, p99 **23 µs**, max 189 µs (quick run: p50 35 µs, p99 1.2 ms, max 2.4 ms on the first command) |
| Echo 16 KiB × 50 | p50 27 µs, p99 115 µs; **2.02 reads per round** (one `read` returns ≤ 8 KiB with default buffers, U-35 confirmed in the host) |
| One 256 KiB / 1 MiB `write` to a peer that reads continuously | 0.27–0.36 ms / 1.1–1.2 ms (warm) |
| Missing socket | `connect` error `No such file or directory (os error 2)` after 28–55 µs, no trap |
| Ungranted path (`/tmp/…`) | `permission denied: ipc:/tmp/gd-v3-wp19-other.sock is not granted` after 5–8 µs |
| **Empty-read semantics** | no data: `read(timeout 20)` returns an empty vector after **22.0–22.1 ms** (timeout + ≈ 2 ms); a `read(timeout 300)` running while the peer closes returns empty **at the close** (136 ms); every later `read(20)`/`read(5)` returns empty in **1–6 µs**. A `write` after the peer closed fails at once with `Broken pipe (os error 32)` (12 µs), no trap. → EOF is not reported, but "empty in < 1 ms with timeout ≥ 5 ms" separates it from a timeout by 3–4 orders of magnitude (§6.0 rule 5 holds as written). |
| **Write to a peer that stops reading** (H19) | the write that no longer fits blocks: **8 192 B** went through in 256 B writes, **7 168 B** in 1 KiB writes (`ipc-writeblock.json`), the next write blocked until the 5 s command deadline → `plugin "gdspike.ipc" timed out after 5s`, host log `crashed (1), restarting in 1s`, calls within that second fail with `crashed and restarts in 1.0s`, then a new instance (`activate #n`). |
| **One 256 KiB write to an echoing peer** | deadlock → the same trap after 5 s: the peer's echo fills the plugin's receive buffer while the plugin is still inside `write`, the peer stops reading, the plugin's write blocks. |
| **`read` with a timeout beyond the call budget** | clamped to the remaining budget, then trapped exactly like the blocked write (5.0 s, `crashed (1)`). |
| Crash counter | each trap above was followed by a healthy call and logged `crashed (1)`: a healthy call resets the counter (`plugins/mod.rs:305`), so isolated traps never reach Failed. |

## 2. `process.start` of a detaching launcher from a timer (U-37) and survival (U-30)

| Step | Result |
|---|---|
| Command `launch` → `schedule("spike.launch", 250)` → timer calls `process.start("gd-spike-launcher", ["ensure", …])` | allowed from the timer; `process.start` took **0.56 ms** (1.4 ms in the quick run) |
| Polling with `child.wait(0)` from timer `spike.poll` (250 ms) | **19–48 µs** per poll; the launcher's JSON line and `status = 0` arrived on the first or second poll (launcher: 175–254 ms, Python start-up dominated) |
| Host group kill after the leader exits (`try_wait_process` → `kill(-pgid)`) | daemon alive: `ppid 1`, `getsid = getpgid = its own pid`; the launcher was a group leader in the host's session (`launcher_pgid = launcher_pid`, `sid` = the server's) |
| Window close: `close_project` on the only window, then `open_project` | daemon alive, echo p50 14 µs after reopen |
| **Idle reclaim**: 330 s without calls | the instance was dropped (`activate #5` on the next call, 5 min 30 s after the previous call); daemon alive; reconnect + echo on that first call (p50 25 µs) |
| IDE exit: the whole `openidea-server` stopped (stdin closed), a new server started on the same home | daemon alive; the new instance connected on its first call |

U-37 (runtime) and U-30 are **confirmed** for macOS host mode. Not covered: the desktop app's own window close (the
harness has no desktop window; `close_project` runs the same `project_closed`/`forget_client` + process-kill path,
`crates/ide-host/src/lib.rs:474-480`) and Linux (no Linux host here). U-36 (`EditorFocused` before the first provider
call) was not measured: host mode has no editor focus; left to WP31 (§13.3 item 9 on the web harness or the desktop).

## 3. Bazel 8.2.0 on the synthetic 1 M workspace (U-44 method, U-45)

`results/bazel-spike.json`; workspace = a copy of `/tmp/gd-scale/ws1m` (`gd-scale-tools/gen.py`, 50 000 packages × 20
targets, no globs, no source files); private `--output_user_root`, deleted afterwards. "Full load" =
`query 'kind(rule, //pkgs/...)' --output=label_kind --order_output=no` (1 000 000 lines). "One-package query" =
`query //pkgs/g000/p00001:all --output=label`.

| Measurement (main output base) | Before full load | After full load (heap 33 → 568 MB after GC; load 8.5 s) |
|---|---|---|
| One-package query | 0.067–0.078 s | **0.73–1.08 s** (≈ 12×) |
| `build --nobuild //pkgs/g000/p00001:t0` | 0.096–0.10 s | **0.98–1.11 s** (≈ 10×) |
| `info release` | 0.05–0.10 s | 0.07–0.10 s (unchanged) |
| Same one-package query with `--watchfs` (after one warm-up `--watchfs` command) | — | **0.16–0.20 s** |

U-45 — one BUILD edit (comment line, or a new target; 3 rounds), then the query:

| Server | Edited package | Another package, right after an edit | No edit |
|---|---|---|---|
| main, default flags | **0.86–0.90 s** | 0.86–0.87 s | 0.86–0.88 s |
| main, `--watchfs` | **0.16–0.18 s** | 0.16–0.17 s | 0.15–0.16 s |
| `qob` (`--output_base=…/qob`, `--notrack_incremental_state --nokeep_state_after_build`; load 12.0 s, heap 87 MB after GC) | **0.14–0.19 s** | 0.12–0.15 s | 0.12–0.15 s |

The edit itself costs nothing measurable: what a single-package query pays after a full load is the per-command
check of the whole retained graph (the R-3 tax), and `--watchfs` (FSEvents) removes most of it. The edited package
was re-read every time (line counts +1 after each target edit).

## 4. Consequences for §1.4 / §6.0 (for the architect, before the `iface-v3` freeze)

1. **§6.0 budgets stand.** A warm RPC round trip is ≈ 0.01–0.03 ms (p99 ≤ 0.12 ms, worst first call 2.4 ms), so the
   fixed 8 ms editor budget leaves > 5 ms for the daemon's 5 ms deadline; `process.start` (≤ 1.4 ms) and `wait(0)`
   (≤ 0.05 ms) fit the 10 ms tick budget.
2. **§4.6 credit stands, with the measured margin**: a write blocks after 7–8 KiB unread; `max_unacked = 4 KiB` is safe.
   The echo deadlock shows why the daemon must read continuously on its own thread (§4.6 "never applies backpressure
   by not reading") and why replies must never be written synchronously from the reading thread.
3. **§6.0 rule 5 stands**: timeout ≈ requested + 2 ms vs EOF ≤ 6 µs; a write after close errors at once (also a dead
   signal). Note for WP25: the first read of an idle connection that is closed mid-wait returns at the close, so the
   "two reads" confirmation costs < 0.1 ms.
4. **§1.4 "tax on the user's main Bazel server ≤ 50 ms" cannot hold with §16.6 item 4 (`qob` opt-in, default
   `main`)**: the R-3 method gives **+0.66–1.0 s** per query/build command after a full T1 on main (synthetic, no
   globs; real repositories are worse, U-44 on a real repo still open), **+0.09–0.13 s with `--watchfs`**, and ≈ 0
   with `qob`. Proposal: restate the row as "main (default): reported in the status tooltip and docs; `qob`: ≤ 50 ms",
   and let WP22b/WP23 evaluate `--watchfs` on the daemon's main-lane commands (check that alternating with user
   commands without `--watchfs` keeps the analysis cache and only costs one re-scan per toggle).
5. **U-45 / "T1 incremental, one BUILD file changed ≤ 1 s after debounce"**: met on main only marginally (0.86–0.90 s,
   synthetic, no globs) and comfortably with `--watchfs` (≤ 0.18 s) or `qob` (≤ 0.19 s). Keep the budget; make it a
   `qob`/`--watchfs` number and report the main-without-watchfs figure.
6. **Real monorepo for U-33/U-44** (§16.6 item 3): proposal `bazelbuild/bazel` at the 8.x release tag the workspace's
   `.bazelversion` names (Bazel 8.x, Bzlmod, real globs; one shallow clone; `bazel query //src/...` fetches
   only the module deps). Not measured by WP19 (needs a multi-GB fetch); `bazel-spike.py` is the method (its package
   constants must be replaced by real packages); WP31 runs it before the release gate.

## 5. §13.3 runtime checklist items the spike covers

| Item | Status |
|---|---|
| 1 Install-time approval shows `ipc:` / `process:` on the high-risk page | not testable in host mode (the client is the consent authority; no consent UI in this nightly's web mode); `plugin_sync_packages` accepted the manifest with both grants |
| 2 `ensure` via `process.start` from a tick; daemon detaches; survives the group kill | **pass** (§2) |
| 3 Close the window → daemon keeps running; reopen → reconnect | **pass** with `close_project` + `open_project` (§2); "no re-index" needs the real daemon (WP31) |
| 4 Idle > 5 min → next action reconnects | **pass**: instance rebuilt, daemon alive, first call connects (§2); resume token needs WP25 |
| 9 Zero late editor results on R1M | needs WP25 (the spike has no providers) |
| 10 Stalled daemon (SIGSTOP) while typing | the hazard is measured (§1: a write that does not fit the ≈ 8 KiB the peer has not read traps after the deadline; reads time out cleanly); the end-to-end check needs WP25's credit-limited client |
