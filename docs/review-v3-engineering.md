# Review: DESIGN-v3-daemon.md (v3.0): engineering plan

Reviewer focus: reuse of existing crates, migration risk, protocol versioning, testability (generator, fake Bazel),
packaging and distribution on 3 OSes, work-package independence and acceptance criteria, security of the socket and
of commands.
Date: 2026-12-06. Inputs checked: `docs/DESIGN-v3-daemon.md` (cited as `v3:<line>`), `docs/DESIGN.md` v2.1,
`docs/research/{verify-daemon-host,daemon-split-map,scale-millions}.md`, current code in `crates/`, `plugin/`,
`tools/`, the std source of the pinned toolchain, and `_ref/openidea` (read only). This review changes no code.

**Verdict.** The architecture is right: a native per-workspace daemon, a thin plugin, an index served from our own
store, and a fallback mode with guards. The plan cannot be executed as written, though:
- Two exactly specified mechanisms fail on first use: daemon start (#1) and the Homebrew layout (#2).
- The work packages have dependency cycles and files with no owner (#3).
- The protocol has no forward-compatibility rules (#9).
- Three host facts from `verify-daemon-host.md` were not carried into the design (#7, #8, #10).
- Several acceptance numbers have no machine to run them on and no fake Bazel to run them against (#16, #17).

Severity counts: **3 blocker, 21 major, 13 minor**.

---

## Blockers

### 1. `process_group(0)` + `pre_exec(setsid)` makes every daemon start fail with EPERM — blocker
- **Evidence:**
  - v3:206-207 specifies `Command::new(current_exe())…process_group(0), pre_exec(setsid)`.
  - In std, `do_exec` calls `setpgid(0, pgroup)` and only afterwards runs the `pre_exec` closures. See
    `~/.rustup/toolchains/stable-aarch64-apple-darwin/lib/rustlib/src/rust/library/std/src/sys/process/unix/unix.rs:346-351`
    (setpgid) and `:388` (closures).
  - After `setpgid(0,0)` the child is a process-group leader. POSIX `setsid()` then fails with `EPERM`, so `spawn()`
    returns an error, `ensure` always ends `start_timeout`/`crash_loop`, and the root falls back.
  - `Command::setsid` exists in std but is still unstable (`os/unix/process.rs:219`, `process_setsid`, #105376).
- **Fix:**
  - Drop `process_group(0)`. `setsid()` alone creates the new session and process group.
  - Spell out the order of the `pre_exec` closure in `gd-daemon::sys`: `setsid()`, then close fds ≥ 3. Also: no
    inherited `O_CLOEXEC`-less host fds. Use `close_range(3, ~0)` on Linux ≥ 5.9, otherwise loop to
    `sysconf(_SC_OPEN_MAX)`; macOS has no `close_range`. v3:208 says "all other fds closed (`O_CLOEXEC` everywhere)",
    but `O_CLOEXEC` only covers fds we open ourselves. A leaked host pipe fd keeps the host's `run-command` reader
    blocked, which verify-daemon-host §2.3 rule 2 calls an un-interruptible hang.
  - Add a WP22 unit test that spawns via `sys::spawn_detached` and asserts `getsid(child) == child`.

### 2. The Homebrew two-formula layout cannot be found by the launcher's lookup — blocker (for WP28/M6)
- **Evidence:**
  - Lookup rule 2 is `<dir of realpath(launcher)>/../libexec/gleisdreieck/gleisdreieckd` (v3:158). Rule 3 is the
    sibling of `realpath(launcher)` (v3:159).
  - With two formulas (v3:1368-1369), `realpath(/opt/homebrew/bin/gleisdreieck-daemon)` is
    `…/Cellar/gleisdreieck-launcher/<v>/bin/gleisdreieck-daemon`. Rule 2 therefore looks in the **launcher's** keg.
  - The engine sits in `…/Cellar/gleisdreieck-daemon/<v>/libexec/…`. Homebrew never links `libexec` into the
    prefix, so no rule finds the engine.
  - WP28's acceptance "`brew install` … produce a working `gleisdreieck-daemon ensure`" (v3:1635-1636) fails.
- **Fix:** add a lookup rule that does not depend on realpath, and test both layouts in WP28 CI.
  - Rule 2': `<dir of the launcher path as invoked (argv[0] if absolute, else current_exe without
    canonicalisation)>/../lib/gleisdreieck/gleisdreieckd`.
  - Have the daemon formula install the engine to `lib/gleisdreieck/gleisdreieckd`. Homebrew links `lib/` into the
    prefix, through the stable `opt/` symlink.
  - Alternatively, use `<prefix>/opt/gleisdreieck-daemon/libexec/gleisdreieck/gleisdreieckd`, with `<prefix>` derived
    from the invoked path.

### 3. Work packages have dependency cycles, contradictory ownership and unowned files — blocker (for planning)
- **Evidence:**
  - **WP23 ↔ WP24b.**
    - T1 shards are `gd_engine::Job`s run by the engine thread with P1/P2 priorities, preemption and the
      `--noblock_for_lock` requeue (v3:729-750).
    - `engine_thread.rs` and `sched.rs` belong to WP24b (v3:1594). WP23 "depends on WP21, WP22, WP24a" (v3:1575)
      but cannot run a T1 shard without them.
    - WP24b in turn depends on WP23 "(scheduler shared)" (v3:1595).
  - **WP21 ↔ WP23.**
    - gd-store must `impl gd_sync::affected::LoadGraph for Snapshot` (v3:1039).
    - The trait lives in `crates/gd-sync/src/affected.rs`, owned by WP23 (v3:1574). §5.5.2 is not in the `iface-v3`
      freeze list (§4, §5.6.7, §6.3, §11.2; v3:1537).
  - **`gd-index::query` has two owners.**
    - WP20 writes it "together with WP21's engineer" (v3:1543).
    - WP25 depends on "WP24a (`IndexQuery` in gd-index)" (v3:1606).
    - WP24a's task list does not mention it (v3:1587-1589). Nobody owns `impl IndexQuery for TargetIndex`.
  - **`plugin/src/world.rs`:** WP26 owns "RPC paths" (v3:1616), while the `World` caches of §6.4 belong to WP25
    (v3:1607).
  - **Unowned files:**
    - `plugin/src/state.rs`, `events.rs`, `effects.rs`, and `exports.rs` if a new export is needed. These are
      "integrator" files (v3:1137; v2.1 §3.1/§5.1), but v3 has no integrator package.
    - Root `Cargo.toml`/`Cargo.lock` (new members, `libc`).
    - `scripts/check.sh`: the no-TCP grep (v3:1301), native-only exclusions and new lints.
    - `docs/UPSTREAM.md` (H18–H24).
  - **iface-v3 stubs cross ownership:** freezing §11.2 (gd-engine) and §5.6.7 (gd-store) "by WP20" means WP20 writes
    stubs in files owned by WP24a and WP21.
- **Fix:**
  - Add **WP19 "v3 integrator"** (S, days 0–3). It writes every `iface-v3` stub, including `gd_sync::affected` types
    and `LoadGraph`, `gd_index::query` with `impl IndexQuery for TargetIndex`, `SyncBackend`, the `gd_store` API
    skeleton and `gd_proto::methods`. It also owns the root manifests/lockfile, `check.sh`, and the plugin
    `state.rs`/`events.rs`/`effects.rs` router edits.
  - Break WP23 ↔ WP24b by moving `sched.rs` (queue, priorities, preemption, lock and exit-9 handling) **and** a minimal
    engine-thread/process runner into WP22 or a new **WP22b "Bazel lane"**, on which both WP23 and WP24b depend.
    WP24b keeps T2/T3, heap policy, `SyncBackend` and model files.
  - Give `world.rs` to WP25 only. WP26 consumes the `World` API.
  - Redraw the §12.2 graph after these changes and check that it is acyclic.

---

## Major issues

### 4. Reusing gd-engine needs more API exposure and refactoring than §10.2 admits; `queryServer=separate` contradicts "one queue"
- **Evidence:**
  - `Job`, `JobCx`, `Step`, `BazelRun` and `ProjectUi` are `pub(crate)` (`crates/gd-engine/src/engine/job.rs:147`,
    `:23`, `:53`). `JobCx` exposes `pub(super) ui` and the engine's `Meta`/`ProjectState`.
  - v3 asks for "daemon-native jobs (T1 query shards, lazy package queries, T2 shards, T3 batches, heap probes,
    shutdown) implement `gd_engine::Job`" plus `submit_job(root, Box<dyn Job>, Priority)` (v3:729-732). That makes the
    engine's internal job model a public, cross-crate interface. §10.2 (v3:1448) does not list it.
  - It would be frozen while other engineers are changing these files (`sync/job.rs` alone is ≈ 2 035 lines,
    daemon-split-map §3).
  - `SyncBackend` "moves today's code paths behind the trait" (v3:1517). That is not additive; it is a refactor of S4,
    S8, S8b and S9 in `sync/job.rs` (daemon-split-map row "split", ≈ 40 % rewritten).
  - The engine runs one job per root (and per workspace with `serialize_roots`, v3:732). `queryServer=separate`
    (v3:763-768) needs a T1 shard on the query output base **concurrently** with a user build on the main output base,
    which a single engine queue cannot do.
  - WP24a is sized **M** but bundles 11 constants, guards, `SyncBackend`, `submit_job`, `detach_project`,
    `interrupt`, `BepTail`, the `StdHostIo` extraction, `export_from` and `batch_labels` (v3:1587-1589).
- **Fix:**
  - Keep `Job` private. The daemon's own scheduler (WP22b, #3) owns the Bazel lanes: one per output base, priorities
    and preemption. It runs **daemon-native** work (T1/T3/heap probes) directly with gd-bazel-cli/gd-bep/gd-sync pure
    functions.
  - gd-engine jobs (user build/test/command, v2.1 sync) reach Bazel only through `DaemonHostIo::spawn`. The scheduler
    admits that spawn as a P0 request on the main lane, and the engine's existing lock-wait handling covers the wait.
    That needs only `HostIo` (already public) and `Limits`.
  - Defer `SyncBackend` until T2 is actually built (M5). Either do T2 as daemon-native code, or extract the trait
    after v2.1 stops changing `sync/job.rs`.
  - Split WP24a:
    - 24a-1: `Limits` + §7.1 guards + `Outcome::TooLarge`. Ship first; this also helps v2.1 users today.
    - 24a-2: `gd-hostio-std` extraction.
    - 24a-3: `BepTail` / `batch_labels` / `export_from`.
  - Record every public-surface change in `docs/IFACE-CHANGES.md`, as v2.1 does.

### 5. The single-instance lock lives in an env-dependent directory while the socket path is fixed
- **Evidence:**
  - `daemon.lock` is in the state directory `$GLEISDREIECK_STATE_DIR` / `${XDG_CACHE_HOME:-~/.cache}/…/ws/<w16>/`
    (v3:173). The socket is always `~/.cache/gleisdreieck/run/<w12>.sock` (v3:170-171).
  - A daemon started by `ensure` from the IDE (login-shell env) and one started by the user with `serve` in a terminal
    with a different `XDG_CACHE_HOME`, or by a launchd unit, take **different** locks.
  - `serve` (v3:224-225) binds a temp name and `rename`s it over the live socket. Result: two daemons, one of them
    orphaned but still running Bazel and T1 on the same output base, and the socket hijacked. "The socket file is
    removed and re-created only by the lock holder" (v3:234) does not hold.
- **Fix:**
  - Put the lock next to the socket: `run/<w12>.lock`, in the fixed, hardened directory.
  - Store `state_dir` in the lock file's content. A second `serve` with a different state dir refuses with
    `already_running{pid,state_dir}`.
  - `serve` must also do `ensure` step 3 (connect + `hello`) before it binds.

### 6. The temporary socket name overflows `sun_path` below the advertised limit; the limit itself exceeds the host's guidance
- **Evidence:**
  - The limit check uses `len($HOME) + 42 ≤ 100` (v3:180).
  - The bind name `<w12>.sock.<pid>.tmp` (v3:225) adds up to 12 bytes (Linux `pid_max` 4 194 304 = 7 digits). On
    macOS (`sun_path` 104 incl. NUL) the bind fails for `len($HOME)` ≈ 50–58, a range the design accepts.
  - The failure then looks like `start_timeout` → `crash_loop`, with a misleading message.
  - verify-daemon-host §1.2 recommends **≤ 96 bytes**, matching the host's own margin.
- **Fix:**
  - The lock is held, so no pid is needed in the name: bind `run/<w12>.t`, which is shorter than the final name.
  - Use a limit of 96 for the longest name ever bound. Unit-test `paths::max_home_len()` on both OSes.
  - Change the §7.4 text "≈ 58 characters" to the computed value.

### 7. Crash detection relies on EOF, but the host's `read` returns the same empty vector for timeout and EOF
- **Evidence:**
  - v3:277: "Plugin: `read`/`write` error or EOF on the connection."
  - verify-daemon-host §1.4: "On timeout it returns an empty vector, indistinguishable from EOF."
  - With Editor reads of 20 ms, the plugin either treats every slow reply as a dead daemon (reconnect storms) or never
    notices a dead one, because reads just keep timing out.
- **Fix:** specify this in `conn.rs`.
  - (a) An empty read that returns in less than `min(timeout, 2 ms)` is presumed EOF. Confirm it with one `ping` write
    (EPIPE → dead).
  - (b) After N = 3 consecutive empty reads with requests pending past `d + 50 ms`, send `ping` from the next
    timer/command call. No reply within the Session class timeout → dead.
  - (c) A `write` error → dead.
  - Add MockHost/`ScriptedPeer` tests for "silent peer", "closed peer" and "slow peer" (WP25 acceptance).

### 8. Long-polling inside tasks blocks every editor provider (one call at a time per instance)
- **Evidence:**
  - v3:470-471, v3:518 and v3:1202-1203: tasks long-poll `events.poll{wait_ms ≤ 2000}` until 55 s.
  - verify-daemon-host §1.4: "One call at a time per plugin instance … A task that blocks in a long `read` delays every
    provider call."
  - v2.1 limits tasks to bounded, user-visible work (DESIGN.md:1509).
  - A sync shown with progress would make completion, diagnostics and gutters miss their 50 ms budget for up to 55 s,
    in exactly the large repositories v3 targets.
- **Fix:**
  - No long poll in plugin calls: `wait_ms = 0` always.
  - Show progress through the status item, re-armed by timer at 500 ms (as v2.1 B11 does), not `begin_task`.
  - Keep `wait_ms > 0` only for CLI/test sessions (`push`/`Cli` kind). Have the daemon reject `wait_ms > 0` from
    `ClientKind::Plugin`, so this cannot regress.

### 9. The protocol has no forward-compatibility rules; wire types are coupled to internal crates; 1.0 is frozen before implementation
- **Evidence:**
  - "Same major required … degrades per method (unknown method → `unknown_method`)" (v3:254-256). Nothing covers
    unknown **fields** or **enum variants**.
  - `Event`, `ErrorCode`, `Phase`, `JobKind`, `ChangeScope`, `Resolution`, `DirState` and `TreeKind` are plain serde
    enums (v3:398-400, 474-495, 629-643). A daemon at proto 1.1 that adds an `Event` variant makes an old plugin's
    `EventsPage` decode fail for the whole page. A new `ErrorCode` makes every error reply undecodable.
  - Wire types are borrowed from internal crates: `TargetWire.summary: TargetSummary` (gd-index), `ConfigSpec`
    (gd-runtest), `gd_bep::junit::Suites` (v3:627, 594, 675). Any field change in those crates silently changes the
    protocol. gd-index fields were already changed during v2.1 (docs/IFACE-CHANGES.md "WP2b-1").
  - `daemon.shutdown{reason: ShutdownReason}` (v3:569) is what a **new** `ensure` sends to an **old** daemon during
    upgrades (v3:262). It must never change, and nothing says so.
  - Proto "1.0" with 45 methods is frozen at day 3 (`iface-v3`, v3:1537), while params are still "(summary)".
  - No N−1 compatibility test exists. The plugin (marketplace auto-update) and the daemon (brew/cargo) update
    independently. The "plugin newer major" case sends 1M-target users to the fallback, which v3 itself says cannot
    serve them.
  - The `ensure` CLI argv and JSON (v3:187-188, 216-221) are a second, unversioned protocol.
- **Fix:**
  - Normative serde rules in `gd_proto` (lint test):
    - Every struct gets `#[serde(default)]`, and no `deny_unknown_fields`.
    - Every enum on the wire is either a string enum with an `Unknown(String)` / `#[serde(other)] Unknown` catch-all,
      or decoded per item from `RawValue`, skipping unknown kinds. `EventsPage.events: Vec<Box<RawValue>>`.
    - New variants and fields only in a minor version.
  - Freeze a **bootstrap subset** forever, independent of major: frame header, `hello`, `ping`, `daemon.shutdown`,
    and the `ensure` argv/JSON. The engine ignores unknown `--flags` in `ensure`.
  - Own every wire type in `gd-proto` (copies + `From` impls; gd-index keeps its internal types). Goldens in
    `fixtures/proto/1.0/` stay forever.
  - CI test: the current daemon serves all historical plugin goldens, and the current plugin decodes all historical
    daemon goldens.
  - Use proto **0.x** (exact match plus a `build_id` check) until the first daemon release, then declare 1.0.
  - Skew policy: the daemon serves majors N and N−1. `incompatible` never triggers for a plugin within one major of
    the daemon.

### 10. Onboarding breaks in the common order "plugin first, daemon later": a `process:` grant without a pin cannot be fixed by installing
- **Evidence:**
  - verify-daemon-host §2.1: "If the program was not on PATH at grant time, the grant has no pin. A later install does
    not fix that: 'clear {cap} in Settings › Plugins and select it again'."
  - Grants are asked at plugin install (v3:1383). Most users install the plugin first.
  - §9.5 step 5 ("After install, the user clicks [Retry]", v3:1412) and §7.4 have no case for this. The plugin will
    report `NotInstalled` or `NoProcessGrant` forever.
  - The same happens when `install.sh` puts the launcher in `~/.local/bin` after the grant was made against a brew
    launcher, or the reverse.
- **Fix:**
  - Add `FallbackReason::GrantWithoutPin`, detected from the host's denial text, with an exact §7.4 message: "Clear
    'process:gleisdreieck-daemon' in Settings › Plugins and select it again" plus [Open permissions].
  - In `docs/daemon-install.md`, document "install the daemon **before** the plugin, or re-select the grant".
  - Offer a no-`process:` path as first class: `install.sh --service` writes a launchd agent / systemd user unit
    running `gleisdreieck-daemon serve --workspace <dir>`, so only the unpinned `ipc:` grant is needed. #25 must be
    fixed for that path to work.
  - Add this flow to runtime checklist §13.3.

### 11. The consent mirror and argv policy are not a security boundary; the daemon runs a Bazel the user never approved
- **Evidence:**
  - In v2.1 the host pins `process:bazel`/`bazelisk` by path + blake3, and the user may choose a per-project
    executable (DESIGN.md:83, A2).
  - In daemon mode, Bazel is "resolved on the **daemon's** `PATH` at start, or the absolute path in `daemon.toml`"
    (v3:1312). That binary is never hash-checked against what the user approved, and a per-project choice in
    Settings › Plugins is silently ignored.
  - `trusted`/`grants`/`interactive` are client-reported (v3:442-444, 1325, 1331-1336). Any same-uid process with
    socket access can claim them.
  - `bazel.command` allows `run`, and any `--run_under=`, `--script_path=`, `--build_event_*_file=`,
    `--execution_log_*_file=`, `--override_repository=`. That is arbitrary execution and arbitrary file writes. The
    "argv policy" (v3:1320-1329) does not change this.
  - The host itself labels `ipc:` "equivalent to running arbitrary code" (verify-daemon-host §1.3).
  - §8.1 nevertheless lists "a client that the host would have restricted" as defended (v3:1297).
- **Fix:**
  - Rewrite §8.1 honestly: whoever can connect to the socket can run code as the user. The 0700 dir, 0600 socket and
    peer uid are the boundary; the consent mirror is a **cooperative** UX guard.
  - Use the mirror only to keep behaviour aligned with what the user enabled in the IDE.
  - Bazel binary: the daemon reports the resolved absolute path + blake3 in `hello`/`status`. The plugin shows it in
    the status tooltip and in a one-time notification when it differs from what the user selected.
  - `bazel_binary:` (A3) and any non-PATH program come only from `daemon.toml`, never from the repo or RPC.
  - Still filter path-taking flags in `extraBazelFlags` and `bazel.command`. Their output paths must lie under the
    workspace, output base or state dir. This is defence in depth against confused settings, not attackers.
  - Drop `interactive: true` as a "requirement" (v3:1325); it is self-asserted.

### 12. The launcher's engine lookup undoes the host's hash pin for anything that can write two user directories
- **Evidence:**
  - Rule 1 `$GLEISDREIECK_ENGINE` is honoured in release builds (v3:157). Rule 4 executes the highest-semver
    `~/.local/share/gleisdreieck/engines/<ver>/gleisdreieckd` (v3:160).
  - The host pins only the launcher (D21). Any writer of `~/.local/share/gleisdreieck/engines/`, such as another
    host plugin holding an `fs.write` grant there but no `process:` grant, gets native code execution through our
    approved launcher.
  - The ownership checks (v3:155-156) do not help against a same-uid writer.
  - Rule 4 also prefers a newer **major** engine that the plugin cannot speak to, over an installed compatible one
    (→ `Incompatible`).
- **Fix:**
  - Compile rule 1 only with `cfg(debug_assertions)`.
  - Make install.sh place the engine **next to the launcher** (`~/.local/libexec/gleisdreieck/gleisdreieckd`,
    found via rule 2'), and drop rule 4.
  - If several engines must coexist, the launcher selects `engines/proto<N>/` from the `--proto N` it already
    receives, with no semver scan.
  - Document in §8.8 that replacing the engine is equivalent to replacing the launcher.

### 13. `cargo install --git` reinstalls the launcher on every engine upgrade; "byte-identical launcher" by rebuilding is fragile
- **Evidence:**
  - v3:1370-1372 assumes cargo skips the launcher because its version is frozen. Cargo reinstalls a git package when
    the source revision changes (recorded in `.crates2.json`), and the rebuilt binary embeds the new checkout path
    (`~/.cargo/git/checkouts/<repo>/<rev>/…`) in panic locations and debug sections. The hash changes, and the host
    denies the start ("changed since it was approved").
  - WP28 requires the launcher to be "byte-identical across two engine releases (built from the frozen `launcher-v1`
    tag)" (v3:1634-1635). That holds only if the toolchain, `Cargo.lock` and runner image never change.
    `rust-toolchain.toml` will move past 1.100.0.
- **Fix:**
  - Separate commands: `cargo install --locked --git … --tag launcher-v1 gd-launcher` once, and
    `cargo install --locked --git … --tag daemon-vX gd-daemon` per upgrade.
  - The release workflow **downloads and re-attaches** the launcher artifact from the `launcher-v1` release and
    verifies its sha256, instead of rebuilding it.
  - WP28 acceptance: the sha256 of the launcher in release N equals that in `launcher-v1`.

### 14. macOS distribution: unsigned binaries from browser downloads will be blocked; Linux and Windows packaging gaps
- **Evidence:**
  - §8.8/§9.1 (v3:1352-1365) provide tarballs + `SHA256SUMS` + attestations but no Developer ID signing or
    notarization. A tarball downloaded with a browser carries `com.apple.quarantine`, which extraction propagates, and
    Gatekeeper blocks the first exec of a quarantined unsigned binary.
  - The harness itself has to strip quarantine from the nightly (docs/runtime-harness.md, setup step 1).
  - Linux musl: musl's allocator is known to be slow under multi-threaded allocation (query pool, info pool, indexer),
    and the §1.4 budgets were set without it.
  - Windows has no packaging story (winget/scoop/MSI) beyond a triple, which is fine for M7 but should say so.
- **Fix:**
  - The release workflow signs with Developer ID and notarizes (`notarytool`), and checks `codesign -v`/`spctl -a` in
    CI. Without an Apple account, document `install.sh` (curl does not quarantine) and `xattr -d` as the only
    supported macOS paths.
  - Benchmark musl vs. gnu (glibc 2.17 baseline) in WP27 before choosing. Use `*-linux-gnu` if musl misses §1.4.
  - Add "Windows packaging: TBD with WP30" to §9.1.

### 15. Ownership hashes of generated files are split between plugin storage (fallback) and daemon `storage.json`
- **Evidence:**
  - v2.1 writes a model file only "if absent, or if `fnv1a64(current) == meta.written[path]`" (DESIGN.md:2276).
    `meta` is in **plugin storage** `v1/p/<h>/meta` (DESIGN.md:1646).
  - v3 keeps the daemon's `meta` in `<state>/storage.json` (v3:1096-1097, 1495).
  - After the first Fallback → Daemon switch (§7.2, which v3 encourages, §7.3), every `.classpath`/`pyrightconfig.json`
    written in fallback has no daemon record. The daemon treats them as user-owned and never updates them.
  - A Daemon → Fallback switch has the same problem in reverse.
- **Fix:**
  - `RootOpen` carries the plugin's `written` map. The daemon merges it.
  - `ModelWritten{files}` carries `{path, hash}`, so the plugin updates `meta.written`.
  - Alternatively, move the ledger into the workspace (`.bazelbsp/written.json`), read by both modes.
  - Add a WP24b acceptance test: fallback write → switch → daemon rewrite succeeds, and the reverse.

### 16. No fake Bazel: the daemon's process-level behaviour can only be tested against real Bazel
- **Evidence:**
  - FakeIo replays (v3:1599, 1698-1699) work at the `HostIo` level of the engine. T1 shards, the lazy coalescer,
    preemption by SIGINT, `--noblock_for_lock` exit 9, exit 2/3/7/33/37 halving, the orphan journal, heap probes and
    live BEP tailing all run **native processes** through `DaemonHostIo`/`StdHostIo`.
  - WP24b says "OOM (exit 33 simulated by FakeIo)" (v3:1601-1602), but the T2 shard runner is daemon code.
  - Nothing in `tools/` or `scripts/` provides a fake `bazel` executable (grep finds none).
- **Fix:** add **WP27b `tools/fake-bazel`**, a native bin in the workspace driven by a scenario file
  (`FAKE_BAZEL_SCENARIO=<json>`).
  - `query --query_file` streams the generator's `query-ndjson` records for the requested packages.
  - `info` keys, and `build … --build_event_json_file` that writes the generator's BEP and info files incrementally.
  - A lock file emulating the server lock (blocks, or exit 9 with `--noblock_for_lock`).
  - Scripted exit codes per invocation and `ERROR: <pkg>/BUILD:` lines.
  - SIGINT → exit 8 after a delay; `shutdown`; `version`.
  - WP22/23/24b/31 run their lifecycle and scheduler acceptance against it in CI. Real Bazel stays for the
    `ws-multilang` e2e and for reference-machine performance.

### 17. Acceptance numbers have no machine and no CI to run on
- **Evidence:**
  - §1.4 is normative for a "10-core Apple Silicon or 8-core x86-64 Linux, 32 GiB RAM" (v3:69).
  - WP23 requires real Bazel on generated R1M (4 M source files, `--with-sources`) at 30 s warm / 60 s cold
    (v3:1579-1580). WP27 adds a "CI nightly job" and weekly R5M (v3:1626-1627).
  - The repository has no `.github/` at all. Hosted runners (4 vCPU / 16 GB Linux, 3-core / 7 GB macOS) cannot hold
    R1M with Bazel's 0.6–3 GB heap plus 4 M files on a 14 GB disk, nor meet the budgets.
  - "`perf_*` tests assert 3×, the nightly asserts 1×" (v3:1538) has no defined hardware for the 1×.
- **Fix:** split every criterion into two kinds.
  - **(a) CI-verifiable:** fake Bazel (#16), generator NDJSON, R100k at most, hosted runner, 3× budget.
  - **(b) Reference-machine:** a named self-hosted runner or a documented manual run with a recorded
    `scripts/perf-daemon.sh` report checked into `docs/reports/`, at 1×.
  - Milestone gates (M4/M5) name which kind they need.
  - Add the R1M/R5M disk and inode cost of the generated workspace to §12.3.

### 18. The design depends on ephemeral files in `/tmp`
- **Evidence:** WP22's acceptance ports `/tmp/gd-daemon-probe/probe.py` (v3:1566). The generator's aspect is "the `ide`
  aspect of `/tmp/gd-scale-tools/gen.py`" (v3:1676). Both exist today only in `/tmp`, which macOS cleans on reboot.
- **Fix:** before WP20 starts, copy them into the repository (`docs/research/artifacts/daemon-probe.py`,
  `docs/research/artifacts/scale-gen.py`, plus `bench.sh`/`bepstat.py`) and cite those paths.

### 19. "Once a runtime is available" is out of date; the riskiest host assumptions are left to the end
- **Evidence:**
  - The runtime harness already runs the real OpenIDEA nightly in host mode (`docs/runtime-harness.md`;
    `scripts/runtime/host-start.sh`, `tools/runtime-e2e`). Host mode is the `openidea-server` remote-host path that
    §3.9 relies on.
  - v3 still defers §13.3 to "once a runtime is available" (v3:1652, 1705) and puts U-30, U-35, U-36, U-37 and U-38
    under WP31, the last package on the critical path.
- **Fix:** add a **day-1 spike (WP19, S)** in host mode, before `iface-v3` is frozen:
  - a minimal plugin build doing `connect` / `write` / `read(timeout)` against a Python echo server in
    `~/.cache/gleisdreieck/run/`;
  - measure the empty-read semantics (#7) and the trap on deadline (H19);
  - confirm alias symlink `connect` and `run-command` of a detaching launcher from a timer (U-37);
  - check survival across window close and idle reclaim (U-30).
  - Record the results in `docs/reports/`.

### 20. The WP21 oracle test cannot pass: store ranking ≠ `TargetIndex::search` ranking
- **Evidence:**
  - WP21 demands the "search top-50 set" agree with `gd_index::TargetIndex` (v3:1555-1557).
  - `TargetIndex::search` ranks exact > name prefix > name substring > label prefix > label substring, then main repo
    first, shorter label, label order (`crates/gd-index/src/lib.rs:500-540`).
  - §5.6.6 ranks exact > prefix > word boundary > substring > subsequence, then a test/executable boost, then shorter
    label (v3:952-957).
  - The top-50 *sets* differ whenever more than 50 hits exist. Fallback and daemon would also rank differently for the
    same user.
- **Fix:**
  - Define one pure `gd_index::query::rank(query, label, name, flags) -> RankKey` with a total order (final tie-break:
    label bytes), used by both `TargetIndex` and gd-store.
  - Oracle test: exact equality of the ordered top-50 lists.

### 21. The CSR edge encoding cannot hold the specified edge kinds
- **Evidence:** `deps.csr / rdeps.csr` put "edge kind in the top 2 bits" (v3:898). `EdgeKind` has five variants
  `{Compile, Runtime, Data, Exports, Other}` (v3:647). Two bits also cap target ids at 2³⁰, which collides with overlay
  ids `0x4000_0000 + k` (v3:941) if they ever reach a CSR. This is in a portable, versioned format (D24).
- **Fix:**
  - Use 3 bits (ids < 2²⁹ = 536 M, enough for R5M ×100), or store kinds in a parallel `u8` array.
  - Make overlay ids a separate type (`enum NodeRef { Base(u32), Overlay(u32), Ext(u32) }`) and never store them in
    segment files.
  - Add a format test that round-trips every `EdgeKind` at the maximum id.

### 22. "One BUILD change → `IndexChanged` ≤ 1 s" at R1M is unmeasured, and the scheduler makes it unreachable under background work
- **Evidence:**
  - scale-millions §6.2: "after a BUILD edit, any `//...` query takes 1.6 s at **100 k**, because Bazel re-checks the
    tree". There is no measurement of a single-package query after an edit at 1 M, where the per-invocation
    file-system check covers ≈ 4 M files.
  - P1 deltas run only when no P0 waits, and do **not** preempt P2 (v3:738-744). A delta queued behind a full-T1
    shard (≤ 5 s) or a T2 shard (3–7 s, never preempted) misses 1 s by construction.
  - WP23 still asserts it (v3:1581-1582).
- **Fix:**
  - Add U-41: "single-package query latency after one BUILD edit at R1M, with/without `--watchfs`". Measure it in the
    WP19 spike or early WP23, and evaluate passing `--watchfs` on daemon commands.
  - Let P1 preempt P2 **T1** shards (idempotent, like P0).
  - Restate the budget as "≤ 1 s after debounce when no T2 shard is running; otherwise ≤ 1 s after the shard ends".

### 23. `ensure` timing exceeds the 4 s host budget on its own slow paths
- **Evidence:**
  - The host gives `ensure` at most `remaining − 250 ms`, and the design says ≤ 4 s (v3:188-190, 520).
  - The steps add up to more:
    - Lock contention: poll 3 s, then step 3 (v3:202-203).
    - Start: wait ≤ 3 s (v3:210).
    - Upgrade: shutdown wait ≤ 3 s + start ≤ 3 s (v3:262).
    - Worst case ≈ 6–9 s.
  - The host then kills the launcher's group. If the server has not yet completed `setsid`, it dies too.
  - The lock is released between "remove stale socket" and the server taking it (v3:204-205). That makes 20
    concurrent `ensure`s spawn up to 20 servers, which then race.
- **Fix:**
  - The plugin passes `--deadline-ms <remaining − 500>`. `ensure` splits that budget across its steps and answers
    `start_timeout{retry_ms}` early; the server keeps starting.
  - Pass the **locked fd** to the child (flock locks follow the open file description), so no unlocked gap exists. The
    child keeps it for its lifetime.
  - Do the upgrade restart asynchronously: send `shutdown{Upgrade, then_exec: true}` and let the old daemon exec the
    new engine itself, with `ensure` returning immediately.

### 24. Shared network home directories: two machines map one workspace path to one socket
- **Evidence:**
  - The socket and lock paths depend only on `$HOME` and the root path (v3:170-173). With an NFS home and the same
    checkout path on two dev hosts (common where 1M-target monorepos live), host B finds a socket whose listener is on
    host A. `connect` is refused, so B removes the "stale" socket under the lock.
  - NFSv4 locks may be cluster-wide: then B is stuck in `lock_failed`. If not, B unlinks A's live socket, and A's
    clients lose it.
  - U-31 only covers lock reliability.
- **Fix:**
  - Write `hostname` + boot id into the lock file and `daemon.json`. `ensure` on a different host answers
    `other_host{host}` → `FallbackReason::OtherHost`, with a message suggesting a local home or `serve` with a local
    `GLEISDREIECK_STATE_DIR`.
  - Never unlink a socket whose lock owner is another host.
  - Add a U-entry and test it with two containers sharing a volume.

---

## Minor issues

### 25. Aliases vanish when the daemon exits, so a user-started daemon is unreachable for sub-roots and non-canonical roots
- **Evidence:** aliases are created only via `root.alias` from `ensure` (v3:172, 201) and removed on exit (v3:247).
  §3.3 item 2 (v3:191-192) says a user-started `serve` needs only the `ipc:` grant. That holds only when the host's
  root string equals the canonical workspace root. macOS `/tmp` vs `/private/tmp` and symlinked checkouts break it.
- **Fix:** persist the served aliases in `<state>/aliases.json` and recreate them at `serve` start. Add
  `serve --alias <root>…`. Leave dangling aliases on exit; `connect` fails harmlessly.

### 26. "Last update wins" for index-affecting settings across sessions causes re-index thrash
- **Evidence:** v3:294-296. Settings that feed `query_flags_hash`/`attrs_hash`, such as `extra_flags` and
  `index_external_repos`, trigger a background full T1 when they change (§5.5.2). Two IDEs with different values
  alternate that full re-index indefinitely.
- **Fix:** classify settings as workspace-level (index-affecting: first session or `daemon.toml` wins; a conflict
  raises a `Notify` to the later session) or per-root/per-job (last wins).

### 27. Memory-cap arithmetic is inconsistent
- **Evidence:**
  - Connections: 32 × (4 MiB rx + 8 MiB tx) = 384 MiB, but the §5.8 table says "≤ 64 MiB … global cap" (v3:1083), and
    no global cap mechanism is specified in §4.6.
  - Outboxes: 4 MiB × 32 sessions = 128 MiB plus detached sessions for 10 min, but the table says ≤ 32 MiB (v3:1084).
- **Fix:** specify global byte budgets (a shared atomic counter: rx + tx ≤ 64 MiB, outboxes ≤ 32 MiB). Past the
  budget, the largest consumer is disconnected or overflowed first. Test it in WP22.

### 28. The `Method` trait has one `CLASS`/`MAX_REPLY`, but several methods have two
- **Evidence:** `const CLASS`, `const MAX_REPLY` (v3:402-410) versus #12 "Editor / Command … Brief 16 KiB, Full
  256 KiB", #14 and #20 (v3:571-580).
- **Fix:** split them into separate methods (`target.brief`/`target.full`, …), or make the class a per-call argument
  of `encode_request`, with `MAX_REPLY` taken from the class. Pick one before `iface-v3`.

### 29. The release profile is tuned for wasm size and abort, not for the daemon
- **Evidence:** `[profile.release] opt-level = "s"`, `panic = "abort"` (root `Cargo.toml`). §1.4 search and indexing
  budgets will be measured on size-optimised code. Any panic in std or a dependency, which the lints cannot see,
  aborts the daemon for all sessions and IDEs.
- **Fix:** add `[profile.daemon]` (`inherits = "release"`, `opt-level = 3`, `panic = "unwind"`). Use it in release CI
  and `cargo install --profile daemon`. Wrap request handlers and jobs in `catch_unwind` that returns `Internal`.

### 30. Orphan detection by `ps -o comm=` is unreliable
- **Evidence:** v3:278. Under bazelisk the client's `comm` is the downloaded binary name (`bazel-8.2.0-…`). Linux
  truncates `comm` to 15 bytes, and pids are reused.
- **Fix:** record `(pid, pgid, process start time)` (Linux `/proc/<pid>/stat` field 22; macOS
  `proc_pidinfo`/`ps -o lstart=`) and kill only on an exact match. Send SIGINT to the **pgid** only if the pgid leader
  still matches.

### 31. git invocations need two more hardening flags and a defined failure mode
- **Evidence:** v3:1315-1317. Repository config can set `diff.external` and textconv drivers. Recent git also refuses
  repositories owned by another uid ("dubious ownership").
- **Fix:** add `--no-ext-diff --no-textconv` to `diff`, plus `-c core.untrackedCache=false` and
  `GIT_TERMINAL_PROMPT=0`. Treat any non-zero exit as "no git", which leads to the stat sweep.

### 32. The generator lacks info files and is shape-checked against one Bazel version only
- **Evidence:** `--emit bep-json` writes the BEP but not the aspect output files the info pool reads (v3:1682-1683).
  The structural diff is against 8.2.0 only (v3:1629-1630), while D11 supports 7.5/8.2/9.x and
  `fixtures/recorded/bazel-{7.5.0,8.2.0,9.3.3}` already exist.
- **Fix:** add `--emit infos` (one JSON per target, matching the generator's aspect). Run the shape diff against all
  three recorded versions.

### 33. T0's package set will not match Bazel's
- **Evidence:** T0 skips `.bazelignore` and `REPO.bazel` ignores (v3:774-776). It does not read `--deleted_packages`
  from `.bazelrc`, or nested repository boundaries such as directories with their own `MODULE.bazel`/`WORKSPACE`.
  Shards containing such packages fail, get halved down to single packages (v3:805-807), and are flagged
  `PKG_FAILED`.
- **Fix:** have T0 apply `gd_bazelrc` `--deleted_packages` and stop at nested repository markers. Add both cases to
  the WP23 "equal to one unsharded `//...` query" test.

### 34. Environment is frozen at daemon start
- **Evidence:** "environment = inherited" (v3:209). The IDE passes its login-shell env, and the host has a "Reload
  Environment" action (`_ref/openidea/crates/ide-host/src/shell_env.rs:14`). A daemon started from a terminal
  inherits a different PATH/JAVA_HOME. Builds from the IDE and the terminal then invalidate each other's
  action-env-dependent cache entries, and a reload in the IDE never reaches the daemon.
- **Fix:** report `env_hash` + PATH in `status`. On `hello`, compare it with an env fingerprint the plugin can obtain;
  otherwise offer `daemon-restart` after a host environment reload. Document `daemon.toml [env]` overrides.

### 35. Windows (WP30): the plugin cannot authenticate the pipe server yet trusts its argv
- **Evidence:** v3:316-318 (H23). Run configurations (`ConfigSpec` argv) come from the daemon, and the plugin launches
  them with `start_run`. A squatted machine-global pipe on a multi-user Windows host would therefore give another user
  code execution in this user's session.
- **Fix:** gate WP30 on H23, or on the daemon writing a per-user secret to a user-ACL'd file that the plugin reads
  (`fs.read` grant) and that `hello` must echo. State this in §3.10.

### 36. Session resume ids are guessable
- **Evidence:** `Resume { session: u64, after }` (v3:432). Any same-uid client can attach to another IDE's detached
  outbox. This is low impact under the same-uid model, but it is cheap to fix.
- **Fix:** add a 128-bit random `resume_token` to `HelloReply` and require it in `Resume`.

### 37. The "39 call sites" figure is stale and not enforced
- **Evidence:** v3:1147 and daemon-split-map §4 cite 39. A grep of `plugin/src` for `engine.` / `run::index` now finds
  52 matching lines, and the code is still changing.
- **Fix:** replace the count with WP26's lint (no direct `ProjectState.index`/`engine.` reads outside
  `backend`/fallback modules). Apply it in WP25 as well, so new call sites cannot bypass `IndexQuery`.

---

## What to keep as is
- Socket-only transport, no TCP, the fixed flat run directory matching the host's textual grant rule, and peer-uid
  checks.
- Hand-rolled segments with `read_at` and no new heavy dependencies, plus failpoint-based crash tests for gd-store.
- The `BepTail` long-line skipper and the 60 MB single-line acceptance test.
- The `FrameDecoder` split-point property test and the `ScriptedPeer` + `Transport` seam (H22 workaround).
- Fallback guards that fail loudly, with exact user messages.

## Suggested order
1. Fix #1, #5, #6, #7, #8 and #21 in the document. They are cheap and decide whether anything works.
2. WP19 integrator + spike (#3, #18, #19), then freeze `iface-v3` with the #9 serde rules and the #20 rank function.
3. Re-plan the WP graph (#3, #4) and add WP27b fake Bazel (#16) and the two kinds of acceptance (#17).
4. Rework distribution (#2, #10, #12, #13, #14) before WP28 starts.
