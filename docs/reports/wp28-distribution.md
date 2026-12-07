# WP28: Distribution, acceptance report (2026-12-07)

Machine: the reference machine, an M1 Max running macOS 27.2. It is also the local "CI" (§16.6 item 2). Toolchain: Rust
1.100.0. Linux builds use zig 0.17.1 and cargo-zigbuild 0.24.1, installed by `scripts/release-daemon.sh tools` into
`~/.cache/gd-release-tools`. Docker 29.8 (linux/arm64 native, linux/amd64 emulated) ran the Linux checks.

Deliverables:

| File | What it does |
|---|---|
| `scripts/release-daemon.sh` | `launcher`, `daemon`, `verify-launcher` and `tools` commands |
| `packaging/install.sh` | POSIX sh installer |
| `packaging/homebrew/gleisdreieck-{launcher,daemon}.rb.in` | Homebrew formula templates |
| `packaging/service/{launchd.plist.in,systemd.service.in}` | service unit templates |
| `packaging/launcher-v1.sha256` | the launcher pin |
| `packaging/tests/run.sh` | fast offline tests |
| `packaging/tests/e2e.sh` | acceptance tests |
| `docs/daemon-install.md` | user documentation |

## How the acceptance ran

`packaging/tests/e2e.sh` makes a **throwaway git repository**, a snapshot of the working tree, with the tags
`launcher-v1`, `daemon-v0.1.0` and `daemon-v0.1.1`. The last one is a commit that bumps the workspace version. All
release, cargo and Homebrew checks build from these tags, so this checkout's git was never touched.

The steps, in order:

1. `prepare` and `release` for all four triples
2. `install`
3. `brew`
4. `cargo`
5. `linux` (install.sh in `debian:bullseye-slim`, glibc 2.31, arm64 and amd64)
6. `linux-cargo` (`rust:1.100.0-slim-bookworm`, arm64)
7. `service` (launchd, using the real `$HOME`)
8. a runtime check on the OpenIDEA nightly harness
9. `cleanup`

`packaging/tests/run.sh` holds 67 offline checks of install.sh, the templates and the formulas. All 67 pass.

## Acceptance by criterion

| §12.1 WP28 criterion (as amended by §16.6) | Result | Evidence |
|---|---|---|
| A tag produces the tarballs and `SHA256SUMS`. There are no attestations (§16.6). | **PASS** | `release-daemon.sh daemon --tag daemon-v0.1.0` and `--tag daemon-v0.1.1` each produce 4 tarballs, the 4 re-attached launcher assets, `install.sh`, `SHA256SUMS` (`shasum -c` ok) and `homebrew/*.rb`. Building the same tag twice gives an identical `SHA256SUMS` (deterministic ustar archives, `gzip -n`, fixed mtimes). Each engine build took 31–36 s. Tarball sizes: 0.88 MB (aarch64-darwin) to 1.0 MB (x86_64-linux). |
| The launcher in every release is the `launcher-v1` asset: sha256 equal, checked, never rebuilt. | **PASS** | `daemon` downloads or takes the launcher-v1 assets and verifies them against the pin before it builds anything. After packing, it extracts every tarball and compares `bin/gleisdreieck-daemon` with the pin again. A tampered asset is refused ("differs from the launcher-v1 pin"). The launcher also builds byte-reproducibly: from the tag in a different source directory and a different target directory, `SHA256SUMS` is identical for all 4 triples. |
| Release builds use `--remap-path-prefix`. | **PASS** | `$HOME`, `CARGO_HOME`, the sysroot, the target directory and the source directory are remapped. After every build, the script greps the binary for those paths and fails if one is found. The e2e greps the extracted tarballs again (16 checks, all PASS). |
| On macOS and Linux, `brew install`, `install.sh` and both `cargo install` commands each produce a working `gleisdreieck-daemon ensure`. | **PASS, except Homebrew on Linux (not run)** | `ensure` returned ok with the expected version in every case. macOS: install.sh (84 ms and 65 ms), Homebrew (233 ms and 340 ms), cargo (434 ms and 272 ms). Linux arm64 and amd64: install.sh. Linux arm64: both cargo commands. Linuxbrew was not tested: no Linux Homebrew environment here. The formulas carry `on_linux` blocks. |
| The launcher's blake3 is unchanged after `brew upgrade gleisdreieck-daemon`, after a second `cargo install` of a newer `daemon-v*` tag, and after `install.sh` of a newer engine. | **PASS** | No blake3 tool is available, so the check is stronger: the file is byte-identical (sha256) and its `dev:inode:mtime` is unchanged. In other words, the file was never rewritten, which implies the same blake3. This held for `brew upgrade` (and the launcher keg stays at version 1), for `cargo install --tag daemon-v0.1.1 gd-daemon` on macOS and Linux, and for `install.sh` 0.1.1 on macOS, Linux arm64 and Linux amd64. Replacing the engine under a running daemon keeps the daemon alive and answering. |
| `install.sh --service` units start the daemon, and the plugin connects with only the `ipc:` grant. | **PASS, with a workaround** (see open issue 1) | launchd agent: running, its parent is launchd, `status` answers over the socket. After `kill -9`, launchd restarted it (30 s throttle). After `gleisdreieck-daemon stop`, it stays down. `--uninstall-service` unloads and removes it. Runtime check on the OpenIDEA nightly in host mode, with the plugin built from this tree and the grants `project.read, events, storage, ipc:~/.cache/gleisdreieck/run/*` and **no `process:` grant**: *Bazel: Show Daemon Status* printed "daemon 0.1.0 (build …, pid 54251, proto 0.1) … 1 sessions". This needed an engine built with `--build-id gleisdreieck-plugin-0.1.0`. With the default build id, the plugin answers "This plugin needs a newer gleisdreieck-daemon" and falls back. systemd: the rendered unit and its quoting are unit-tested; the rendered unit on Debian was not checked with `systemd-analyze verify` (installing systemd failed in the container). |
| Apple Developer ID: `codesign -v` and `spctl -a` | **n/a** | §16.6 item 1: there is no Developer ID. The arm64 binaries carry the linker's ad-hoc signature (`codesign -v`: valid on disk). |
| `docs/daemon-install.md` starts with the install-order rule (§9.5). | **PASS** | The first paragraph is the rule, checked by `run.sh`. |

Overall e2e result: 74 PASS and 2 FAIL. The two failures:

1. The launcher formula's own `test do` failed once the engine became reachable (it expected `engine_missing`). I fixed
   the test and re-ran it with and without the engine: PASS.
2. The runtime check with the default build id fails. That is open issue 1, which belongs to WP22/WP25.

In the first round I also had to fix two problems in my own tests. Both re-ran green.

## Findings that changed the packaging

1. **Homebrew's `bin/` is group-writable** (`drwxrwxr-x sirius admin /opt/homebrew/bin`, the Homebrew default). The
   launcher rightly refuses engines in group-writable directories (§3.1), so lookup rule 1 never matches under
   Homebrew, and the first run gave `engine_missing`.
   - Fix, in packaging only (the launcher is frozen): the launcher formula creates
     `libexec/gleisdreieck/gleisdreieckd → $(brew --prefix)/opt/gleisdreieck-daemon/bin/gleisdreieckd` in its own keg.
     Rule 3 (`realpath(launcher)/../libexec/gleisdreieck/gleisdreieckd`) finds it. The `opt/` link follows upgrades, and
     the launcher keg never changes.
   - The design text "Homebrew via rule 1" (§3.1, §9.1) is therefore wrong for default Homebrew installs (architect).
2. **Homebrew tap trust** (Homebrew ≥ 6): `brew install tap/gleisdreieck-daemon` refuses to load the dependency
   `gleisdreieck-launcher` from an untrusted tap. The docs therefore name both formulas:
   `brew install gleisdreieck/tap/gleisdreieck-launcher gleisdreieck/tap/gleisdreieck-daemon`, or
   `brew trust gleisdreieck/tap` first.
3. **The glibc baseline is 2.30, not 2.17**, for the engine. Rust 1.100's std links `gettid`, so linking against 2.17
   fails. The launcher still links against glibc 2.17. The engine runs on Debian 11 (glibc 2.31) for both
   architectures.
4. **`rust-objcopy` in this toolchain cannot load `libLLVM.dylib`**, so `strip = true` silently leaves Mach-O debug
   maps with build paths in. For Apple targets, the script turns cargo's strip off and passes `-Wl,-S -Wl,-x` to ld64
   instead, which is deterministic. The leak check would catch a regression.
5. **Linux triples are `-gnu`**, not musl (musl's allocator is 28× slower at 8 threads,
   `wp27-scale-benchmarks.md` §4).

## Open issues (other owners)

1. **WP22/WP25, blocks daemon mode at runtime:** the plugin sends `build_id = "gleisdreieck-plugin-0.1.0"`
   (`plugin/src/daemon/bootstrap.rs:307`). The daemon's default `BUILD_ID` is `"0.1.0"` (`config.rs:15`). Under proto
   0.x, `dispatch.rs:383-391` rejects every plugin `hello` unless the engine is built with `GD_BUILD_ID` equal to the
   plugin's string. Reproduced on the runtime harness. `release-daemon.sh --build-id` exists as a stopgap. The integrator
   should make both sides derive the same id.
2. **WP22:** `ensure` right after `stop` returns `starting` in 6 of 20 tries, because the stopping daemon keeps the lock
   for about 2 s after it closes its connections. This is within the design (`starting` means retry), and the e2e
   retries the same way the plugin does. `stop` could wait until the lock is released.
3. **WP22:** the daemon log shows `conn 2: closed: first request was not hello` when the plugin reconnects after a
   daemon restart (runtime harness). This is worth a look by WP25/WP22.
4. **WP19:** `scripts/check.sh` does not run `packaging/tests/run.sh` (about 5 s, offline).
5. **Integrator:** publish `launcher-v1` once from the pinned source with
   `release-daemon.sh launcher --tag launcher-v1`. The pin `packaging/launcher-v1.sha256` was made from the current
   tree and checked as reproducible. Then publish the tap repository `gleisdreieck/homebrew-tap`.

## Independent verification (verify-wp28, 2026-12-07)

Re-run from scratch on this machine (4 triples, `e2e.sh prepare release install brew service linux cargo linux-cargo`):
every check PASS. Committed pin `packaging/launcher-v1.sha256` = launcher rebuilt from the current tree (all 4 triples).
Engine builds ~30 s per triple (4 triples, warm deps: 119 s). `ensure`: install.sh 98/103 ms, Homebrew 246/154 ms,
cargo 587/308 ms; launchd restart after `kill -9`: 30 s (ThrottleInterval). `systemd-analyze verify` of the rendered
unit (Debian bookworm, arm64): ok. `packaging/tests/run.sh`: 73 checks.

Defects found and fixed in WP28 files:
1. `install.sh` under `umask 002` (Debian/Ubuntu user-private groups) created `~/.local/bin` 0775; the launcher then
   refuses the engine (§3.1) and every `ensure` returns `engine_missing` (reproduced in Docker with the real launcher).
   Now the directory is created under `umask 022`, and an existing group/other-writable one owned by the user is
   tightened with `chmod go-w` (refused with a message when not owned by the user). Tests added.
2. systemd `Environment=` does no `$` expansion, but the PATH was quoted with `$` → `$$` (a `$` in PATH became `$$`).
   Separate quoting for `Environment=` (only `%` doubled). Test added.
3. Tarball mtimes depended on the builder's time zone (`touch -t` reads local time, the value was formatted in UTC):
   releases were not reproducible across time zones. Now `TZ=UTC0`; the e2e determinism check builds the second copy
   with `TZ=America/New_York` (verified identical `SHA256SUMS`).
4. `install.sh` downloads now also refuse redirects to non-HTTPS URLs (`curl --proto-redir '=https'`).
