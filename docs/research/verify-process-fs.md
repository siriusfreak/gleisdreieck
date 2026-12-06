# Verified: process and filesystem sandbox details for running Bazel (API 1.21)

Checked against the source at `_ref/openidea` (commit 6b0490cc, `package openidea:plugin@1.21.0`).
Citations are `path:line`, relative to `_ref/openidea/`. **CONFIRMED** means I read the code path
end to end. **UNCONFIRMED** means I could not prove it from source; most of these are about Bazel's
own behaviour, not OpenIDEA's.

Abbreviations:
- `api.rs` = `crates/ide-host/src/plugins/api.rs`
- `mod.rs` = `crates/ide-host/src/plugins/mod.rs`
- `wit_host.rs` = `crates/ide-plugin/src/wit_host.rs`
- `sandbox.rs` = `crates/ide-plugin/src/sandbox.rs`
- `sdk` = `sdk/rust/openidea-plugin/src`

---

## 0. Corrections to the existing research notes

| Note claim | Reality (source) |
|---|---|
| `process.run` output is "4 MiB per stream (WIT) / 16 MiB (README)" | The WIT comment (`wit/io.wit:162`) is stale. The code caps `run`/`run-command` at **16 MiB** (`api.rs:308`). **stdout over the cap is an error. stderr over the cap is silently truncated** (`api.rs:3808-3818`). |
| "`start-stream` = lossless, no head truncation" | Only when you pass `Some(ProcessOptions)`. With `options = None`, `start_process_stream` uses **Tail mode, the same as `start`** (`api.rs:3924-3935`). Lossless mode also has a **lifetime** cap per stream: default **32 MiB** (`api.rs:314`), max 128 MiB. When a stream goes over the cap, the host **kills the process** and `poll`/`wait` return `failed` (`api.rs:553-579`, `489-495`, `640-642`). |
| "Inside an open task: 60 s, renewed by each report" (implying long blocking runs are OK) | A **blocking** `run`/`run-command`/`run-captured` gets its timeout **once**, when it starts: the call's remaining budget minus 250 ms (`wit_host.rs:2044-2047`, `2375`). The plugin cannot call `report` while it is blocked, so **one blocking run lasts at most ~60 s even inside a task**, and it is killed (`kill_tree`) on timeout (`api.rs:3778-3784`). Long builds must use `start`/`start-stream` plus a `wait`/`poll` loop or timers. |
| "tasks.begin … Dropping the task ends it" (implying it can live across calls) | **Tasks never outlive the call that began them.** The host ends every open task when the call returns (`crates/ide-plugin/src/runtime.rs:2637-2640`). A progress indicator that spans timer ticks has to be a status-bar item, or a new task in each tick. |
| "≤ 8 children per plugin" | The count is per plugin **across all windows and projects**. It counts **every unreleased handle, including processes that already exited**: the map entry only goes away when the `child` resource is dropped (`api.rs:3900-3907`, `4037-4042`). Blocking `run*` calls are not counted. |
| "`watch-paths`: each path needs an `fs.read:` grant" | Not for `fs.plugin-dir()` or the install dir. `watch_paths` resolves paths with `granted_file`, which adds these built-in read roots (`wit_host.rs:1941`, `457-461`, `475-480`). It still needs the `events` capability (`wit_host.rs:1925`). |
| Default `cwd` with no project = "plugin data dir" (= `fs.plugin-dir()`) | The no-project cwd is `<plugins>/.data/<id>` (`api.rs:1720-1724`). `fs.plugin-dir()` is `<plugins>/.data/<id>/files` (`api.rs:4267-4275`). They are different directories; the cwd is the parent of plugin-dir. |
| `process:` programs are resolved on "the PATH" | They are resolved at grant time against the **IDE process's `PATH`** (`mod.rs:580`, `3699-3706`). On macOS/Linux that `PATH` is the login-shell PATH, imported at startup and cached (`crates/ide-host/src/shell_env.rs:23-47`). The default is never overridden in production (`set_program_path` is only called from tests). |
| `fs.write-file` | **Does not create missing parent directories.** The parent must exist (`sandbox.rs:533-539`; `wit/fs.wit:47-49`). This also applies inside `plugin-dir`, and there is no mkdir API, so use flat file names there. `project.write-file`, by contrast, does `create_dir_all` (`wit_host.rs:1219-1224`). |
| Exit status | `process.output.status` is `none` when a signal ended the process (`api.rs:3819`, `status.code()`). In `child` chunks, a signal or `kill()` gives `status = Some(-1)` (`api.rs:469`, `610`, `629`). |
| (not in notes) Argument limits | At most **256 args, each ≤ 4096 bytes** (`wit_host.rs:391-392`, `2318-2320`). Large target lists need `--target_pattern_file=<plugin-dir file>`. |

Everything else in `openidea-plugin-api.md` §1.2, §2.5, §3.8, §3.18, §3.23 and §8 that I checked is
accurate.

---

## 1. Capability strings and program resolution

### 1.1 Syntax — CONFIRMED

`crates/ide-extension/src/capability.rs:383-388`:

```rust
"process" => {
    if arg.contains(['/', '\\']) && !std::path::Path::new(arg).is_absolute() {
        return Err(format!("{s:?}: use a program name or an absolute path"));
    }
    Ok(Self::Process(arg.to_owned()))
}
```

- `process:bazel`, `process:bazelisk` and `process:buildifier` are all valid: bare names.
  `process:/usr/local/bin/bazel` (absolute) is also valid. `process:tools/bazel` (relative with a
  slash) is refused.
- Matching is **exact string equality** (`covers` falls through to `self == wanted`,
  `capability.rs:207`). `Command.program` must be exactly the declared string. `process:bazel` does
  **not** allow running `bazelisk`.
- The capabilities are static manifest entries:

  ```toml
  [capabilities]
  required = ["project.read", "events"]
  optional = ["process:bazel", "process:bazelisk", "process:buildifier", "project.write"]
  ```

  Optional entries can be refused. Use `host::open_permissions()` (API 1.19, `wit/views.wit:231-235`;
  `sdk/host.rs:2078`) to send the user to Settings › Plugins.

### 1.2 Resolution and hash pinning — CONFIRMED

- **When:** at grant (consent) time, not on each call.
  - `record_consent` → `resolve_binary` (`mod.rs:3681-3706`).
  - Re-granting in Settings › Plugins → `mod.rs:1386-1393`.
- **How** (`crates/ide-extension/src/ledger.rs:452-480`):
  - An absolute name is taken as is if it is a file.
  - Otherwise each **absolute** `PATH` entry is searched (relative entries are skipped). The first
    executable wins.
  - The directory is canonicalized, but the **file name is kept**, so a `bazel` symlink to bazelisk
    stays `…/bin/bazel` and argv[0] dispatch keeps working (`ledger.rs:482-492`).
- **Pin:** `BinaryGrant { path, hash }`, where `hash` is blake3 of the file content, read through the
  link (`ledger.rs:506-510`).
- **Check before every start:** `approved_program_in_project` (`api.rs:1525-1542`) calls
  `ProgramPin::verify` (`crates/ide-language/src/lib.rs:316-325`).
  - Hash mismatch → `denied("… changed since it was approved; review the plugin's permissions in Settings › Plugins")`.
  - Not found at grant time → `failed("process:bazel: `bazel` was not found on PATH when this permission was allowed…")`.
    The user must clear and re-select the grant; restarting does not help (`api.rs:1534-1540`).
- **Consequences for Bazel:**
  - Upgrading bazelisk (e.g. `brew upgrade bazelisk`) changes the hash, so the user must re-approve.
  - Bazelisk downloading a new Bazel version does **not** affect the pin, because only the launcher
    is pinned. The same goes for `<ws>/tools/bazel` wrappers that the launcher runs.
  - The project-local `bazelw`/`./bazel` scripts hirschgarten can use cannot be granted portably: a
    relative path is refused, and an absolute path is machine-specific.
- **Custom path (user):** yes, either globally or per project. Tauri command `plugin_choose_program`
  (`crates/ide-host/src/plugins/commands.rs:316-327`) → `PluginHost::choose_program(id, capability, root: Option<&Path>, path: Option<&Path>)` (`mod.rs:1422-1460`).
  - `approve_program` requires an absolute executable file (`ledger.rs:434-441`).
  - A per-project pin (`project_pins`, keyed `(plugin, "process:bazel", project_root)`) wins over the
    global one (`api.rs:1526-1530`).
  - The plugin **cannot set the path programmatically**. A plugin setting `bazel.path` can only choose
    *which declared capability string* to use (e.g. `bazel` vs `bazelisk`).
- **Remote projects:** the server resolves and pins on its own machine (`plugins/README.md`,
  Capabilities section).

### 1.3 Trust

- The README says `process.run` works only in a trusted project (`plugins/README.md:1050`).
- **UNCONFIRMED at the call site:** `run_process_with_options` and `start_process_stream` themselves
  do not call `trusted()`. The gating happens at the IDE command layer (`#[command(trust = outside_restricted)]`,
  e.g. `crates/ide-host/src/plugins/views.rs:64-66`: "Restricted Mode still runs no plugin code").
- Treat it as: no process in Restricted Mode.

---

## 2. Process API (WIT `wit/io.wit:155-242`, host `wit_host.rs:2313-2494`, `api.rs:3705-4096`)

### 2.1 Functions (exact WIT)

```wit
run:          func(program: string, args: list<string>, cwd: option<borrow<project>>, stdin: option<string>) -> result<output, error>;
run-command:  func(cmd: command, cwd: option<borrow<project>>, stdin: option<string>) -> result<output, error>;              // 1.3
start:        func(cmd: command, cwd: option<borrow<project>>) -> result<child, error>;                                      // 1.3
run-captured: func(cmd: command, cwd: option<borrow<project>>, stdin: option<string>, options: option<process-options>) -> result<output, error>; // 1.15
start-stream: func(cmd: command, cwd: option<borrow<project>>, options: option<process-options>) -> result<child, error>;     // 1.15
resource child { poll(max-bytes: u32) -> result<chunk>; wait(timeout-ms: u32) -> result<chunk>;
                 write(text: string) -> result<_>; close-stdin() -> result<_>; kill() -> result<_>; }
record output  { status: option<s32>, stdout: string, stderr: string }
record chunk   { stdout: string, stderr: string, status: option<s32> }
record command { program: string, args: list<string>, env: list<tuple<string,string>> }
record process-options { max-output-bytes: option<u32>, buffer-bytes: option<u32> }
```

### 2.2 SDK (`sdk/host.rs:2099-2226`, `1883-1886`)

```rust
use openidea_plugin::host::{self, Child, Command, ProcessOptions};
use openidea_plugin::{Project, ProcessOutput, Error};

project.run_process("bazel", &args, None)                 // run in project root -> Result<ProcessOutput, Error>
host::run_process("bazel", &args, None)                   // run in <plugins>/.data/<id>
host::run_command(&Command::new("bazel").args(["info"]).env("FOO", "1"), Some(&project), None)
host::run_captured(&cmd, Some(&project), None, Some(ProcessOptions { max_output_bytes: Some(64 << 20), buffer_bytes: None }))
host::start(&cmd, Some(&project)) -> Result<Child, Error>          // Tail mode
host::start_stream(&cmd, Some(&project), Some(ProcessOptions{..})) -> Result<Child, Error>  // Lossless only with Some(..)
child.poll(max_bytes) / child.wait(timeout_ms) -> Result<Chunk{stdout, stderr, status}, Error>
child.write(&str) / child.close_stdin() / child.kill()
```

### 2.3 Output limits and modes — CONFIRMED

| API | Behaviour |
|---|---|
| `run`, `run-command` | Each stream is captured up to **16 MiB** (`MAX_OUTPUT`, `api.rs:308`). stdout over the cap → `failed("… stdout exceeded 16 MiB limit")`. stderr over the cap → silently truncated (`api.rs:3808-3818`). Decoded as lossy UTF-8. |
| `run-captured` | Cap = `max-output-bytes`, clamped to 1 KiB…128 MiB, default 16 MiB (`api.rs:3725-3728`, `310`). Either stream over the cap → `failed("… <stream> exceeded N MiB limit")` (`api.rs:3790-3807`). |
| `start`, or `start-stream(…, None)` | **Tail mode:** keeps the **last 1 MiB** per stream that has not been read (`MAX_PENDING`, `api.rs:328`, `580-591`). **No lifetime cap**, and the child never blocks. You lose data only if you poll too slowly. |
| `start-stream(…, Some(opts))` | **Lossless mode:** the reader pauses once `buffer-bytes` are unread (4 KiB…4 MiB, default 256 KiB), which blocks the child on its pipe (`api.rs:517-544`, `3926-3927`). **Lifetime** per-stream total cap `max-output-bytes` (1 MiB…128 MiB, default 32 MiB; `api.rs:3928-3931`, `314`). Going over it **kills the child** (`stop_overflowed`, `api.rs:489-495`), and every later `poll`/`wait` is `failed("process stdout exceeded N MiB limit")`. While a `wait` is in progress the buffer may grow up to `max_total` (`api.rs:522-536`). |
| `poll` / `wait` chunk | Each stream gives at most `min(max-bytes, 1 MiB)` per call (`wit_host.rs:397`, `2461`, `2469`). Partial UTF-8 is held back for the next read (`api.rs:654-690`). |

### 2.4 stdin, stderr, exit code, kill, cancellation — CONFIRMED

- **stdin:**
  - `run*`: `stdin: Some(text)` is written by a background thread and then closed. `None` means stdin
    is `/dev/null` (`api.rs:3738`, `3743-3748`).
  - `start*`: stdin is always piped (`api.rs:3918`). `child.write` takes at most **1 MiB per call**
    (`wit_host.rs:399`, `2473-2475`) and blocks up to the call's remaining budget. If the budget runs
    out or the call is cancelled, the process **is killed** (`api.rs:4008-4017`).
- **stderr:** always a separate pipe, never merged; there is no PTY in the `process` API. (A PTY only
  exists for run configurations / terminals with `outputMode = "pty"`.)
- **Exit code:**
  - `output.status = status.code()`, which is `None` on a signal (`api.rs:3819`).
  - `chunk.status` is `Some(code)`, or `Some(-1)` for a signal or kill. It only arrives with the
    *final* chunk, once both pipes have hit EOF and been drained (`api.rs:638-649`).
- **Kill:**
  - `child.kill()` sends **SIGKILL to the whole process group**: the child is spawned with
    `process_group(0)` (`crates/ide-core/src/process.rs:135-142`, `167-174`), then reaped, so the
    status is available right away (`api.rs:622-633`).
  - On Windows it runs `taskkill /T /F`.
  - There is **no SIGINT/SIGTERM option**.
  - Dropping the `Child` resource → `release_process` → kill (`wit_host.rs:362-366`; `api.rs:4037-4042`).
- **Normal exit also kills the leftover group:** `try_wait_process` runs `kill_tree` when the leader
  exits (`api.rs:694-716`).
  - **UNCONFIRMED (Bazel side):** the Bazel server daemonizes with `setsid()` on Unix, so it is
    outside the client's process group and survives both this and `kill()`. On Windows `taskkill /T`
    follows parent PIDs and *could* kill the server. Verify empirically.
  - **UNCONFIRMED:** whether SIGKILLing the Bazel client cancels the in-flight server command (Bazel
    normally notices that the client has gone). Plan for a follow-up command that may block on the
    server lock.
- **Cancellation:**
  - `run*` poll the call's cancel token every 10 ms and `kill_tree` on cancel or timeout
    (`api.rs:3774-3787`).
  - `wait` returns `cancelled` on cancel, but leaves the child running (`api.rs:4087-4089`).
  - A user cancelling a task (`cancel_task`, `api.rs:1282-1288`) fires the *call's* token
    (`task_begin` stores it, `api.rs:4098-4100`; `wit_host.rs:1969-1970`). That aborts a blocking
    `run` or `wait` in that call.

### 2.5 cwd — CONFIRMED

- `cwd: Some(project)` → that project's root (`ProjectRes.root`, `wit_host.rs:2341-2346`).
  `cwd: None` → `<plugins>/.data/<id>`, created if missing (`api.rs:1720-1724`).
- **No subdirectory cwd** for `process.*`. Bazel searches upward for `MODULE.bazel`/`WORKSPACE`, so
  a project opened *below* the workspace root works. A project root *above* the Bazel workspace does
  not; Bazel has no `-C`.
  - Workaround: run with the project returned by `host::project_of("<ws path>")` if that workspace is
    open as its own project.
  - Workaround: use run configurations. Their `cwd` may be a project-relative subdirectory, validated
    by `resolve_in_root` (`crates/ide-host/src/plugins/execution.rs:807-816`, `546-547`).

### 2.6 Environment — CONFIRMED

- The child environment is built like this (`api.rs:734-760`):
  1. the IDE process env (which already includes the login-shell `PATH`),
  2. plus host fixes, the project env (`ide_core::process::prepare` → `host_env`,
     `crates/ide-core/src/process.rs:28-38`, `842-860`), and login-shell vars,
  3. then `env_clear().envs(...)`.
- Plugin `env` entries may only **add new names**. A name that already exists anywhere in that
  snapshot (`PATH`, `JAVA_HOME`, `HOME`, `BAZELISK_*`, `USE_BAZEL_VERSION` if the user has it set) →
  `invalid("environment variable \"X\" already exists; only new variables may be added")`.
- Limits: ≤ 64 entries, name ≤ 256 B without `=`/NUL, value ≤ 4 KiB without NUL
  (`wit_host.rs:2321-2331`).
- Note: `prepare` runs **before** `current_dir`, so `host_env` sees `dir = None` (`api.rs:3731-3737`).
  Project-specific env overlays are probably not applied to plugin processes. (UNCONFIRMED end to
  end; it only matters if you rely on a project `.env`.)
- For Bazel, pass flags rather than env: `--action_env=K=V`, `--host_jvm_args`, startup options.

### 2.7 Concurrency

- `MAX_PROCESSES = 8` per plugin id (`api.rs:316`, `3900-3907`). This counts unreleased handles,
  **including exited ones**: drop the `Child` once you have seen its final status.
- The plugin instance is single-threaded and calls are queued (`crates/ide-plugin/src/actor.rs:1-13`).
  A call blocked in `run` or `wait` stalls every other call to the plugin (providers, views, events)
  in **all windows**.

---

## 3. Budgets, tasks, idle reclaim, timers

### 3.1 Limits — CONFIRMED (`crates/ide-plugin/src/types.rs:619-632`)

```rust
fuel: 5_000_000_000, timeout: 5s /*commands, events, activate*/, background: 60s /*after tasks.begin*/,
edit_soft: 50ms, edit_hard: 500ms, memory_bytes: 256 MiB, idle_timeout: Some(300s)
```

- Commands and event batches both get `limits.timeout` = 5 s (`runtime.rs:2405`, `2595`).
- `tasks.begin` extends the *current* call to `call_started + 60 s` (`wit_host.rs:1968-1975`).
- Each `report`/`is-cancelled` resets the deadline to `now + 60 s` and scales the fuel
  (`wit_host.rs:1979-2006`, `2025-2033`).
- `report` updates reach the UI at most about every 100 ms (`wit_host.rs:1993`).

### 3.2 Task lifetime — CONFIRMED

Tasks end when the call that began them returns (`runtime.rs:2637-2640`). You cannot keep a Task
across timer ticks. Options:
- (a) Show progress through `host::set_status_item(id, &StatusItem{text, tooltip, command})` /
  `set_window_status_item`, and update it each tick.
- (b) Begin a short task inside each tick. UX untested: it may flicker.

### 3.3 Idle reclaim — CONFIRMED

- `tick_at` reclaims an instance when it is `!is_busy() && idle_for() >= 300 s` (`mod.rs:2990-2992`).
  `idle_for` is the time since the last call **ended** (`actor.rs:118`, `370-373`).
- `reclaim` → `kill_processes(plugin)` (`mod.rs:3447-3468`; `api.rs:1270-1279`).
  **Running children do not keep the plugin alive.** A build started with `start` and not touched for
  5 min is SIGKILLed.
- Kept across reclaim:
  - subscriptions (`wit/events.wit:29-31`),
  - watches (`events.wit:91-93`),
  - timers (`events.wit:102-105`),
  - files under `plugin-dir`.
- Every timer or event delivery is a call, so it resets `idle_for`. **A polling timer (any period
  < 300 s) keeps the plugin alive for the whole build.**
- Runs started through `run.start` (Run tool window) are owned by `ide-run`. Reclaim only touches the
  plugin's `process` handles, so those runs survive.

### 3.4 Timers (`events.schedule`, API 1.21) — CONFIRMED

- WIT `wit/events.wit:98-108`. Host: `wit_host.rs:1898-1922`, `1963-1965`; `api.rs:3864-3883`.
- `after-ms` is 250 ms…24 h. The `id` is 1–128 bytes with no control characters. Re-using an id
  replaces that timer. At most 16 pending (`MAX_TIMERS`, `api.rs:318`).
- No capability and no subscription needed: due timers are queued directly as `WorkbenchEvent::Timer`
  (`mod.rs:2367-2386`) and delivered without the 2 s idle batching (`mod.rs:2526-2527`, `2544-2548`).
- Delivered in the window of the scheduling call. Dropped when that window closes (`mod.rs:2374`).
- SDK: `host::schedule(id, after_ms)`, `host::cancel_schedule(id)`. The event arrives as
  `Event::Timer(String)` in `Plugin::handle_events(&mut self, events: &[Event], ctx: &Invocation)`
  (`sdk/types.rs:608-634`; `sdk/lib.rs:379`).

### 3.5 Recommended pattern: long `bazel build` with BEP polling (copy-ready)

```rust
use openidea_plugin::host::{self, fs, Child, Command};
use openidea_plugin::{Event, Invocation, Error, StatusItem};

#[derive(Default)]
struct Bazel { build: Option<Build> }
struct Build { child: Child, bep: String, bep_len: usize }

const POLL: &str = "bazel-build-poll";

impl Bazel {
    fn start_build(&mut self, ctx: &Invocation, targets: &[String]) -> Result<(), Error> {
        let project = ctx.project().ok_or(Error::Invalid("no project".into()))?;
        let dir = fs::plugin_dir()?;                       // <plugins>/.data/<id>/files (exists, 0700)
        let bep = format!("{dir}/bep-build.json");         // flat name: fs has no mkdir
        let tpf = format!("{dir}/targets.txt");            // > 256 args? use a pattern file
        fs::write_file(&tpf, &targets.join("\n"))?;
        let cmd = Command::new("bazel").args([
            "build", "--color=no", "--curses=no",
            &format!("--build_event_json_file={bep}"),
            &format!("--target_pattern_file={tpf}"),
        ]);
        let child = host::start(&cmd, Some(&project))?;   // Tail mode: no lifetime cap, keeps last 1 MiB
        self.build = Some(Build { child, bep, bep_len: 0 });
        host::schedule(POLL, 500)?;                        // each tick is a call -> no idle reclaim
        Ok(())
    }

    fn tick(&mut self) {
        let Some(b) = self.build.as_mut() else { return };
        let chunk = match b.child.poll(1 << 20) {          // never blocks
            Ok(c) => c,
            Err(e) => { host::output_append("Bazel", &format!("\n{e}\n")).ok(); self.build = None; return; }
        };
        if !chunk.stderr.is_empty() { host::output_append("Bazel", &chunk.stderr).ok(); }
        if !chunk.stdout.is_empty() { host::output_append("Bazel", &chunk.stdout).ok(); }
        // Whole-file re-read; there is no offset read. Fails above 16 MiB.
        if let Ok(text) = fs::read_file(&b.bep) {
            for line in text[b.bep_len.min(text.len())..].lines() { /* parse BEP JSON event */ let _ = line; }
            b.bep_len = text.rfind('\n').map_or(b.bep_len, |i| i + 1);
        }
        host::set_status_item("bazel", &StatusItem { text: "Bazel: building…".into(), tooltip: None, command: None });
        match chunk.status {
            Some(code) => { host::remove_status_item("bazel"); let _ = code; self.build = None; } // drop Child -> frees slot
            None => { let _ = host::schedule(POLL, 500); }
        }
    }
}
// in impl Plugin: fn handle_events(&mut self, events: &[Event], _ctx: &Invocation) {
//     if events.iter().any(|e| matches!(e, Event::Timer(id) if id == POLL)) { self.tick(); } }
```

Alternative: watch the BEP file instead of polling it. `fs::write_file(&bep, "")` first, so that the
path exists, then call `host::watch_paths(&[&bep])` from the command. That needs `events`, but **no**
`fs.read` grant, because the file is inside plugin-dir. The file arrives as
`Event::WatchedFilesChanged` (debounced). You still need a timer at an interval below 300 s to
survive idle reclaim if the BEP goes quiet.

Alternative: block inside one command:

```rust
let task = host::begin_task("bazel build", true);
loop {
    let c = child.wait(1000)?;
    task.report(0, None, Some("…"));
    if task.is_cancelled() { child.kill()?; }
    if c.status.is_some() { break; }
}
```

Each `report` renews the 60 s budget. The cost is that the plugin is busy the whole time, so its
editor providers, views and other events stall in every window.

**BEP size caveat:** `fs.read-file` and `fs.read-bytes` read whole files only, ≤ 16 MiB
(`sandbox.rs:12`; `wit_host.rs:2813`, `2822-2831`). A file over that is `invalid`, not truncated.
Large builds' JSON BEP can exceed this. Mitigations (UNCONFIRMED effectiveness):
- `--build_event_json_file_path_conversion=false`;
- not `--build_event_publish_all_actions`;
- parse console output instead;
- split queries.

For big `query`/`aquery` output, prefer streaming through stdout with lossless `start_stream`
(`max_output_bytes` up to 128 MiB) and incremental parsing, e.g. `--output=streamed_jsonproto`
(Bazel side).

---

## 4. Filesystem

### 4.1 `project.read` / `project.write` (WIT `wit/workspace.wit:63-116`; host `wit_host.rs:1094-1226`) — CONFIRMED

- **Reads** (`read-file`, `read-bytes`, `stat`) go through `resolve_in_root` (`sandbox.rs:120-129`):
  1. join with the root,
  2. `canonicalize` (follows **all** symlinks),
  3. require `starts_with(real_root)`.
- So `<ws>/bazel-bin/...`, `bazel-out`, `bazel-<ws>` and `external/...` reached through the
  convenience symlinks are **refused** with `invalid("…: access outside the project root is not allowed")`
  (`wit_host.rs:1099-1104`). Even `stat("bazel-bin")` is refused, and there is no readlink API.
- `exists()` follows symlinks too, and returns `invalid` for these (`sandbox.rs:219-224`;
  `wit_host.rs:1133-1137`).
- `project.read-file`:
  - accepts strict UTF-8 only, ≤ 16 MiB (`sandbox.rs:380-390`);
  - unsaved editor text wins (`wit_host.rs:1106-1108`).
- `project.read-bytes` reads ≤ 16 MiB from disk.
- `find-files`:
  - uses the project index, otherwise an `ignore::WalkBuilder` walk;
  - does **not** follow symlinks (default);
  - skips gitignored files and `.git` (`api.rs:3402-3449`).
- **`project.write-file(path, text)`:**
  - requires `project.write` (high risk) and text ≤ 16 MiB;
  - `resolve_writable_in_root` follows links (including a dangling final link), must stay inside the
    root, and refuses anything reaching `.git` (`sandbox.rs:313-325`);
  - **creates missing parent directories** (`wit_host.rs:1219-1224`);
  - is atomic and keeps the file's encoding and BOM (a new file is UTF-8);
  - is `invalid` if an editor has unsaved changes for the file.
  - There is no bytes variant for project files.
- Writing `<ws>/.bazelbsp/aspects/core.bzl` works:

  ```rust
  const CORE_BZL: &str = include_str!("../aspects/core.bzl"); // embed; there is no API to get the install-dir path
  let project = ctx.project().ok_or("no project")?;
  project.write_file(".bazelbsp/aspects/core.bzl", CORE_BZL)?;   // relative to root; dirs created
  project.write_file(".bazelbsp/aspects/BUILD.bazel", "")?;
  ```

  SDK: `Project::{root, read_file, read_bytes, write_file, exists, stat, find_files}` at
  `sdk/host.rs:1787`, `1794`, `1802`, `1823`, `1830`, `1836`, `1868`.

  Expect your own write to come back as a `files-changed` event if you subscribe to `**/*.bzl`
  (UNCONFIRMED; filter it).

### 4.2 `fs.*` outside projects (WIT `wit/fs.wit:13-55`; host `wit_host.rs:2803-2883`; `sandbox.rs:415-530`) — CONFIRMED

- **Grant syntax:** `fs.read:<path>` / `fs.write:<path>`, where `<path>` is absolute or starts with
  `~` (`capability.rs:395-400`).
  - Only a leading `~`, `~/` or `~\` is expanded, from `HOME`/`USERPROFILE` (`sandbox.rs:415-430`).
  - **No globs, no env vars** (`$TMPDIR`/`$XDG_*` expansion exists only for `ipc:`), no setting
    references (`net:setting:<key>` has no fs equivalent).
- **Coverage:** component-wise `Path::starts_with` (`capability.rs:204-206`). `fs.read:/x/_bazel_`
  does **not** cover `/x/_bazel_alice`.
- Both the asked path and the grant are canonicalized before they are compared (`sandbox.rs:497-517`).
  Two consequences:
  1. `fs.read:/var/tmp` works on macOS (`/private/var/tmp`).
  2. **Reading through the `bazel-bin` symlink with `fs::read_file("<ws>/bazel-bin/foo")` works if a
     grant covers the real target.** The link is resolved first.
- A grant that covers a whole filesystem root (`/`, `C:\`) is refused (`sandbox.rs:520-526`).
- **No runtime grants.** Capabilities come only from the manifest, plus contribution-derived
  `process:` entries (`declared_extra`, `mod.rs:3219`). There is no WIT function to request
  `fs.read:<output_base>` after running `bazel info output_base`. The best you can do is declare
  *optional* grants for the default locations and call `host::open_permissions()`:
  - Linux: `fs.read:~/.cache/bazel` (default `--output_user_root` = `~/.cache/bazel/_bazel_$USER`).
  - macOS: `fs.read:/private/var/tmp` (default `/private/var/tmp/_bazel_$USER`). This is broad: the
    directory is shared.
  - Windows: the default is `C:\Users\<u>\_bazel_<u>`. With no `$USER`, only `fs.read:~` would cover
    it (the whole home). UNCONFIRMED UX.
  - A custom `--output_user_root` in `.bazelrc` is not coverable.
  - Suggested fallback (INFERENCE): get the data on stdout instead of reading output files, e.g.
    `bazel cquery … --output=starlark --starlark:file=<plugin-dir>/x.cquery` printing provider data,
    or BEP `important_output` + `--remote_download_*` style. Read files directly only when a grant
    exists.
- **Read caps:**
  - `fs.read-file` decodes like the editor does (any encoding), ≤ 16 MiB, unsaved editor text wins
    (`api.rs:4281-4291`).
  - `fs.read-bytes` ≤ 16 MiB: one byte over → `invalid("…: larger than 16 MiB")` (`wit_host.rs:2822-2831`).
  - `fs.read-dir` ≤ 4096 entries, sorted (`sandbox.rs:10`; `wit_host.rs:2857-2866`).
  - `fs.stat` returns `{kind, size, modified}`.
- **Plugin data dir:** `fs::plugin_dir()` = canonical `<plugins>/.data/<id>/files`, 0700
  (`api.rs:4267-4275`).
  - Read and write there with no grant (`wit_host.rs:457-480`).
  - Files are written atomically and owner-only (`api.rs:4312-4316`).
  - **Parent dirs must exist** (no mkdir).
  - It survives reclaim, reload and restarts, and is removed on uninstall.
  - Its paths may be passed as process args (`plugins/README.md:434-435`), e.g.
    `--build_event_json_file`, `--target_pattern_file`, `--starlark:file`, `--override_repository`
    targets.
- **Install dir:** readable without a grant (`wit_host.rs:480`), but no API returns its path. Embed
  assets with `include_str!`.
- SDK (`sdk/host.rs:2532-2590`): `fs::{plugin_dir, read_file, read_bytes, stat, read_dir, write_file, write_bytes}`.

### 4.3 File watching — CONFIRMED

- **In-project:** `host::subscribe_paths("files-changed", &["**/BUILD", "**/BUILD.bazel", "**/*.bzl", "MODULE.bazel", "WORKSPACE*", ".bazelrc", "**/*.bazelproject"])`
  - Globs (`event_paths.rs:30-73`):
    - project-relative globset patterns with `literal_separator(true)`, so `*` does not cross `/`
      (use `**/`);
    - ≤ 64 globs, each ≤ 1024 B;
    - no leading `/`, no `\`, `:` or `..`.
  - The path is canonicalized and matched relative to the real root (`event_paths.rs:69-73`).
  - Debounce: `host::subscribe_paths_with_options("files-changed", &SubscriptionOptions::new([...]).with_debounce_ms(500))`
    (`sdk/types.rs:590-606`).
    - `debounce_ms` ≤ 60000 (`api.rs:3834-3837`).
    - Delivery is forced after 5 s of continuous changes (`MAX_DEBOUNCE_WAIT`, `mod.rs:236`,
      `2532-2536`).
  - Needs `events`.
  - Event: `Event::FilesChanged(FilesChanged { project, generation, created, modified, removed })`,
    with absolute paths (`sdk/types.rs:580-588`).
- **Outside the project:** `host::watch_paths(&[...])` (API 1.18; `wit_host.rs:1924-1958`).
  - Up to 32 paths. Each must exist and be covered by `fs.read`, plugin-dir or the install dir after
    resolution.
  - In-project paths are `invalid`.
  - **Directories are watched non-recursively.**
  - Requires `events` and a call that serves a window's project (a command or event).
  - Replaces the previous set for that project.
  - Event: `Event::WatchedFilesChanged`.
  - Not available for remote projects.
  - Watching `bazel-out` trees recursively is therefore impossible. Watch specific files (e.g. the BEP
    file, or a marker file).

---

## 5. Quick API-version map (for `engines.openidea = "^1.21"`)

| API | Version |
|---|---|
| `run` | 1.0 |
| `run-command`, `start`, `project.write-file`, `fs.*`, `subscribe-paths` | 1.3 |
| `run-captured`, `start-stream` | 1.15 |
| `watch-paths`, `subscribe-paths-with-options`, `project.generation` | 1.18 |
| `settings.open-permissions` | 1.19 |
| `events.schedule` / `cancel-schedule` (`require_api(..., 21)`, `wit_host.rs:1899`) | 1.21 |
