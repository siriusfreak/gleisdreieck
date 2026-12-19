# Installing gleisdreieck-daemon

**Install gleisdreieck-daemon first, then install or update the plugin. If you installed the plugin first, re-select
'process:gleisdreieck-daemon' in Settings › Plugins after installing the daemon.**

Why: OpenIDEA pins a `process:` permission to the program's path **and file hash at the moment you grant it**. A grant
made while `gleisdreieck-daemon` was not on your `PATH` pins nothing, and installing the daemon later does not fix that
grant by itself. Clicking [Retry] cannot fix it either; only selecting the permission again can. Remote projects
(OpenIDEA server over SSH) fix themselves on the next sync.

gleisdreieck-daemon is an optional helper process for **large Bazel repositories** (hundreds of thousands to millions
of targets). It indexes the repository outside the IDE, runs syncs and builds, and answers target searches. Without it,
the plugin uses its in-IDE engine, which is fine for small and medium repositories. There is one daemon per Bazel
workspace. Every IDE window, IDE instance and command-line client of that workspace shares it.

Contents: [What gets installed](#what-gets-installed) · [Install](#install) · [Connect the IDE](#connect-the-ide) ·
[Check that it works](#check-that-it-works) · [Upgrade](#upgrade) · [Run it as a service](#run-it-as-a-service-no-processgleisdreieck-daemon-permission) ·
[Remote projects](#remote-projects-ssh) · [Configuration](#configuration) · [Separate query server](#separate-query-server-queryserver) ·
[Files](#files-and-directories) · [Troubleshooting](#troubleshooting) · [Uninstall](#uninstall) · [Release builds](#release-builds-maintainers)

## What gets installed

Three files, always in the **same directory**:

| File | What it is | Changes |
|---|---|---|
| `gleisdreieck-daemon` | The small **launcher**. This is the program OpenIDEA starts and pins by hash. It finds `gleisdreieckd` next to itself and runs it. | Practically never. It is released once as `launcher-v1`. Every release ships the same bytes. |
| `gleisdreieckd` | The **engine**: index, Bazel orchestration, RPC server. | Every release. Replacing it never requires approving anything again. |
| `gopackagesdriver` (since 0.1.4) | A 30-line shell script. gopls runs a program of this name found on `PATH` when `GOPACKAGESDRIVER` is not set; in a Bazel workspace synced by gleisdreieck it runs that workspace's `.bazelbsp/gopackagesdriver.sh`, elsewhere it answers "not handled" and gopls uses `go list` ([user guide › Go](user-guide.md#go-gopls-and-rules_go)). | When its text changes. An existing `gopackagesdriver` that is not gleisdreieck's is never replaced. The daemon also installs it into `~/.local/bin` after a Go sync if gopls would not find it; `gleisdreieck-daemon install-gopackagesdriver [--bin-dir D]` does it by hand. `GLEISDREIECK_GOPACKAGESDRIVER=off` in gopls' environment only disables it when it runs (it answers "not handled" and gopls uses `go list`); it does not prevent the install. There is no option that prevents it: install.sh, Homebrew and a Go sync always install it (a sync only when gopls would find no `gopackagesdriver`); only a program of your own named `gopackagesdriver` earlier on the language servers' `PATH` is never replaced (a Go sync then writes `GOPACKAGESDRIVER` into `.openidea/settings.toml` instead, unless one is set). |

Supported platforms:

| Platform | Release binaries |
|---|---|
| macOS 11 or later, Apple silicon and Intel | `aarch64-apple-darwin`, `x86_64-apple-darwin` |
| Linux with glibc 2.30 or later (Ubuntu 20.04+, Debian 11+, RHEL/Rocky 9+), x86-64 and ARM64 | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` |
| Other Linux (musl, older glibc, other CPUs) | none; [build from source with cargo](#cargo) |
| Windows | not yet. The plugin uses its in-IDE engine. |

The binaries are not signed or notarized by Apple. Use `install.sh` or Homebrew on macOS: neither marks the files as
downloaded from the internet. If you download a tarball **with a browser**, macOS quarantines it and refuses to run it.
Remove the mark with `xattr -d com.apple.quarantine gleisdreieck-daemon gleisdreieckd`, or `install.sh --from` the
tarball, which does this for you.

## Install

Use **one** of the three ways below.

### install.sh (recommended on macOS and Linux)

```sh
curl -fsSL https://github.com/siriusfreak/gleisdreieck/releases/latest/download/install.sh | sh
```

What it does:

- Downloads the tarball for your platform and its `SHA256SUMS`, then verifies the checksum.
- Installs `gleisdreieck-daemon` and `gleisdreieckd` into `~/.local/bin`. The launcher is installed only if it is not
  there yet, so your IDE approval stays valid. The engine is always brought to the release's version.
- Prints a hint if `~/.local/bin` is not on your `PATH`.

Useful options (`sh install.sh --help` lists all of them):

| Option | Effect |
|---|---|
| `--version 0.1.0` | install that release instead of the newest one |
| `--bin-dir DIR` | install somewhere else than `~/.local/bin` |
| `--from DIR` or `--from FILE.tar.gz` | install from a downloaded release (offline). The `SHA256SUMS` file must be next to the tarball. |
| `--service --workspace DIR` | also start the daemon as a login service for that workspace ([below](#run-it-as-a-service-no-processgleisdreieck-daemon-permission)) |
| `--force-launcher` | replace an existing launcher that differs from the release's. You then have to approve it again in the IDE. |
| `--uninstall` | remove both files |

Make sure `~/.local/bin` is on the `PATH` that **the IDE** sees. On macOS, an IDE started from the Dock may not read
your shell profile. If OpenIDEA cannot find `gleisdreieck-daemon`, choose the file
`~/.local/bin/gleisdreieck-daemon` for the permission in Settings › Plugins.

### Homebrew (macOS and Linux)

```sh
brew install siriusfreak/tap/gleisdreieck-launcher siriusfreak/tap/gleisdreieck-daemon
```

Name both formulas. Homebrew's tap trust only trusts the formulas named on the command line, so
`brew install siriusfreak/tap/gleisdreieck-daemon` alone stops with "Refusing to load formula
siriusfreak/tap/gleisdreieck-launcher from untrusted tap". `brew trust siriusfreak/tap` also works.

This installs two formulas:

- `gleisdreieck-launcher` installs the launcher-v1 binary as `gleisdreieck-daemon`. It is practically never updated.
- `gleisdreieck-daemon` installs the engine `gleisdreieckd`.

Homebrew links both into `$(brew --prefix)/bin`, for example `/opt/homebrew/bin`. Homebrew makes that directory
writable for the `admin` group, and the launcher refuses to run an engine from a directory that others can write to.
So the launcher formula finds the engine through its own keg instead
(`libexec/gleisdreieck/gleisdreieckd → $(brew --prefix)/opt/gleisdreieck-daemon/bin/gleisdreieckd`).
`brew upgrade gleisdreieck-daemon` replaces only the engine. The file OpenIDEA pinned does not change.

### Cargo

Use this way to build from source, for example on Linux systems without release binaries. Run **two commands with
fixed tags**:

```sh
# once, ever: the launcher
cargo install --locked --git https://github.com/siriusfreak/gleisdreieck --tag launcher-v1 gd-launcher
# now and for every upgrade (use the newest daemon-v* tag)
cargo install --locked --profile daemon --git https://github.com/siriusfreak/gleisdreieck --tag daemon-v0.2.1 gd-daemon
```

Both programs land in `~/.cargo/bin`. A launcher built with cargo has its own hash, which is fine: OpenIDEA pins
whatever you approve. It stays valid as long as you **do not run the first command again**. Do not combine the two
commands into one: cargo would rebuild the launcher on every upgrade and change its hash. Building needs Rust 1.100 or
later, and `--profile daemon` matters: the default `release` profile makes a smaller, slower daemon that aborts on
internal errors.

## Connect the IDE

1. Install or update the plugin **after** installing the daemon (see the rule at the top).
2. On install or update, OpenIDEA asks for the plugin's high-risk permissions. For the daemon these are:
   - `ipc:~/.cache/gleisdreieck/run/*`: talk to the daemon over its private socket. This is required for daemon mode.
   - `process:gleisdreieck-daemon`: start the daemon when it is not running yet. You do not need it if the daemon runs
     [as a service](#run-it-as-a-service-no-processgleisdreieck-daemon-permission).
   - `ipc:$XDG_RUNTIME_DIR/gleisdreieck/*`: needed only on Linux machines whose home directory is on a network
     filesystem.
3. Open the Bazel project. The status bar tooltip shows `Engine: daemon <version> (pid …)` once it is connected.

The plugin decides per project root with the setting **Engine** (`engine`). `auto` is the default and uses the daemon
whenever it is reachable. `daemon` always uses the daemon, `inIde` never does. Command palette entries: *Bazel: Show Daemon
Status*, *Restart Daemon*, *Stop Daemon*, *Show Daemon Log*, *How to Install gleisdreieck-daemon*.

If you allowed `process:gleisdreieck-daemon` but OpenIDEA did not find the program on its PATH at that moment, the
plugin uses its in-IDE engine and says **"OpenIDEA did not find gleisdreieck-daemon"** once per project, with the way to
choose the file ([Troubleshooting](#gleisdreieck-daemon-was-not-found-on-path-openideas-log-bazel-runs-in-the-ide)).
OpenIDEA cannot tell a daemon that is not installed from one it did not find, so the notification covers both; when the
plugin has seen a daemon on this machine before it says **"gleisdreieck-daemon was installed after you allowed it"**
instead. Without the permission and without a daemon, the in-IDE engine is used without a message (the status bar
tooltip says why; large repositories get a notification with [Install instructions]). Commands that only the daemon
runs (*Show Daemon Log*, *Rebuild Index*, …) say so in a notification, and *Bazel: Run Self-Check* runs the checks it
can in the IDE (written to the Bazel output). If
**"gleisdreieck-daemon changed since you approved it"** appears, the launcher file was replaced. Confirm it again in
Settings › Plugins. This happens only after `--force-launcher`, a new launcher major version, or re-running the cargo
launcher command.

## Check that it works

From a terminal, in any directory of your Bazel workspace:

```sh
gleisdreieck-daemon ensure --project "$PWD" --json   # starts the daemon if needed; prints {"ok":true,"socket":…,"pid":…}
gleisdreieck-daemon status --project "$PWD"          # {"ok":true,"running":true,…}
gleisdreieck-daemon print-meta                       # version, build id, protocol, index format
gleisdreieck-daemon --version                        # the same as one line of text (engines newer than 0.1.0)
gleisdreieck-daemon stop --project "$PWD"            # graceful stop (the IDE starts it again when needed)
```

Every command except `--version` prints one JSON line. The exit codes are 0 for ok, 2 for a usage error and 3 for an
error, with a `"code"` explained in [Troubleshooting](#troubleshooting).

## Upgrade

| Installed with | Upgrade with |
|---|---|
| install.sh | from 0.2.2: the plugin does it (*Update now*, setting `daemonUpdate`, *Bazel: Update Daemon*), or `gleisdreieck-daemon self-update --to <version>` in a terminal; or run `install.sh` again |
| Homebrew | `brew upgrade gleisdreieck-daemon` |
| cargo | the **second** cargo command with the new `daemon-v*` tag only |

A running daemon notices the new engine within a minute. At its next idle moment it restarts itself with the new
engine, keeping the same process id, and the IDE reconnects by itself. Nothing has to be approved again, because the
launcher does not change.

While the versions are 0.x, the daemon accepts only the plugin of its own version (for example plugin 0.2.2 with
daemon 0.2.2). With mismatched versions the plugin uses its in-IDE engine and warns with both versions ("plugin 0.2.2,
daemon 0.2.0"). When the daemon is older it offers to update it (setting `daemonUpdate`: `ask`, `auto`, `never`).

`gleisdreieck-daemon self-update --to <version> [--check] [--allow-downgrade]` (0.2.2+) downloads
`gleisdreieck-daemon-<version>-<triple>.tar.gz`, `SHA256SUMS` and `SHA256SUMS.sig` from
`https://github.com/siriusfreak/gleisdreieck/releases/download/daemon-v<version>/` with the system `curl`, verifies the
signature (Ed25519, minisign format, the release key compiled into the engine, `packaging/daemon-release-key.pub`) and
the tarball's SHA-256, and replaces `gleisdreieckd` (and gleisdreieck's `gopackagesdriver` shim) next to the launcher
atomically. It prints one JSON line (`status` `updated`, `up_to_date`, `update_available` with `--check`, `managed`,
`downgrade_refused`, `launcher_mismatch`, `unsafe_dir`, `unsupported_layout`, `download_failed`, `verify_failed`,
`install_failed`) and logs it to `~/.cache/gleisdreieck/self-update.log`. It only changes the install.sh layout
(launcher and engine side by side, a directory only you can write); for Homebrew and cargo installs it prints the
command to run, and it never replaces the launcher. Daemons 0.2.0 and 0.2.1 have no `self-update`; update them once
with `curl -fsSL https://github.com/siriusfreak/gleisdreieck/releases/download/daemon-v0.2.2/install.sh | sh -s --
--version 0.2.2` (or `brew upgrade siriusfreak/tap/gleisdreieck-daemon`).

## Run it as a service (no process:gleisdreieck-daemon permission)

Instead of letting the IDE start the daemon, you can run it as a per-user login service for a workspace. The plugin
then only needs the `ipc:` permission:

```sh
sh install.sh --service --workspace ~/src/monorepo                     # with the install
sh install.sh --service --workspace ~/src/monorepo --alias ~/src/monorepo/java   # also serve a sub-root you open
```

- **macOS**: writes a launchd agent `~/Library/LaunchAgents/org.gleisdreieck.daemon.<id>.plist` and loads it. The log
  is `~/Library/Logs/gleisdreieck-daemon/<id>.log`.
- **Linux**: writes a systemd user unit `~/.config/systemd/user/gleisdreieck-daemon-<id>.service`, then enables and
  starts it.

`<id>` is the first 12 hex digits of the SHA-256 of the canonical workspace path.

The service runs `gleisdreieck-daemon serve --workspace <dir> --alias <dir> --foreground --idle-exit 0` with the `PATH`
of the shell that ran `install.sh`. The daemon finds `bazel` or `bazelisk` on that `PATH`. A crashed daemon is
restarted after 30 s, and `gleisdreieck-daemon stop` stops it until the next login. Add `--trust` to index the workspace
before any IDE window opens it. To print the unit without installing anything, for example to write your own, use
`sh install.sh --print-service --workspace DIR`. Remove the service with
`sh install.sh --uninstall-service --workspace DIR`.

Caveats:

- **macOS privacy (TCC)**: a launchd agent may not read `~/Documents`, `~/Desktop` or iCloud Drive. Keep workspaces
  served by a service elsewhere, for example `~/src`, or give the launcher Full Disk Access. The daemon reports blocked
  directories in its status.
- **Linux, SSH and remote dev boxes**: with `KillUserProcesses=yes` (systemd-logind), logging out kills user processes,
  including a daemon the IDE started. Run `loginctl enable-linger $USER` so that user services keep running.
- If the IDE already started a daemon for the workspace, `install.sh --service` stops it first, so that the service can
  take over. The IDE reconnects by itself.

## Remote projects (SSH)

When OpenIDEA opens a project on another machine, the plugin, the daemon and Bazel all run **on that machine**. Install
the daemon there, so that `gleisdreieck-daemon` is on the server user's `PATH`. The socket lives under that user's
`~/.cache/gleisdreieck/run/`. On Linux, if that home directory is on NFS/CIFS/AFS/FUSE, the socket lives in
`$XDG_RUNTIME_DIR/gleisdreieck/` and the index in `/var/tmp/gleisdreieck-<uid>/`.

## Configuration

Optional: `~/.config/gleisdreieck/daemon.toml`. The daemon never writes it, ignores unknown keys, and reads it at start,
so run *Bazel: Restart Daemon* after editing it.

```toml
bazel = "/opt/bazel/bin/bazelisk"   # absolute Bazel program (otherwise bazel/bazelisk from the daemon's PATH)
disk_budget_gb = 10                 # index, aspect data, BEP files and the query output base; warning at 80 %
qob_heap_mib = 4096                 # heap of the separate query server (queryServer = separate)
block_cache_mib = 64                # index block cache
idle_exit_min = 30                  # exit after this long without IDE windows and jobs
trust_all_from_cli = false          # allow background indexing without an IDE session

[env]                               # environment overrides for Bazel and git started by the daemon
JAVA_HOME = "/opt/jdk"

[settings]                          # workspace-level indexing settings; win over every IDE window
query_server = "separate"
large_repo_targets = 100000
extra_flags = ["--config=ci"]
```

The daemon keeps the environment it was started with. After changing your shell environment (for example `PATH` or
`JAVA_HOME`), use *Bazel: Restart Daemon* or the `[env]` table above. *Reload Environment* in the IDE does not reach a
running daemon.

## Separate query server (`queryServer`)

By default (`queryServer = auto`, which means `main`), the daemon indexes with **your** Bazel server, the one your
builds use. That needs no second Bazel process and no second copy of external repositories. The cost: after a full
index, your Bazel server keeps every package of the repository loaded, and Bazel checks all of them (and every file
their globs match) before **each** command. So every Bazel command in that workspace starts later. This includes your
terminal builds, IDE builds and tests, and the daemon's own index updates. The delay lasts until the Bazel server
restarts (`bazel shutdown`, or its idle timeout) and comes back after the next full index.

Measured on the synthetic benchmark repositories (Apple M1 Max, Bazel 8.2.0; `docs/DESIGN-v3-daemon.md` §17.4):

| | `main` (default) | `separate` |
|---|---|---|
| Extra time per Bazel command after a full index, 100 000 targets | about 0.1 s | none |
| Same, 1 000 000 targets (3.8 million source files) | **about 2.5 s** | none |
| Full index, 1 000 000 targets | 78–99 s | 46–56 s |
| Index updated after you save a BUILD file | about 2.5 s | about 0.3 s |
| Extra memory | about 1.7 GB more heap in your Bazel server | a second Bazel server while indexing; it exits 10 minutes after the last index query |

The delay grows with the number of source files, so real repositories can be slower.

With `queryServer = separate`, set in the plugin settings or in `daemon.toml` `[settings] query_server`, indexing runs
on a second Bazel server with its own output base under the daemon's state directory. Your builds then pay nothing,
and index updates are faster. The price is a second JVM while indexing (heap capped by `qob_heap_mib`, by default the
smaller of 25 % of RAM and 8 GiB), repository rules running a second time for external repositories (downloads are
shared through the repository cache), and more disk, counted against `disk_budget_gb`. **Use it in large repositories
(more than about 200 000 targets) if your own Bazel commands feel slower after indexing.**

If you stay on `main`, Bazel's own `--watchfs` option (file-system events instead of scanning) removed most of the
delay in our synthetic test without globs (from 0.7–1.0 s to about 0.1 s). It is not yet measured on the larger
benchmark. Put it in your workspace or user `.bazelrc` as `common --watchfs`, so that your commands and the daemon's
commands use the same setting. Commands that switch between with and without it make Bazel re-scan. See Bazel's
documentation for the option's limits on your platform. The daemon never adds it on its own.

## Files and directories

| Path | Contents |
|---|---|
| `~/.cache/gleisdreieck/run/` | sockets and lock files, private (0700). Must not be a symlink. |
| `~/.cache/gleisdreieck/ws/<id>/` | per-workspace state: `index/`, `log/daemon.log`, `jobs/`, `qob/` … (`$XDG_CACHE_HOME` and `$GLEISDREIECK_STATE_DIR` move it) |
| `~/.cache/gleisdreieck/daemons.json` | running daemons (used to pick which one exits first when several are idle) |
| `~/.config/gleisdreieck/daemon.toml` | optional configuration |

Deleting a workspace's state directory while its daemon is stopped forces a full re-index.

## Troubleshooting

`ensure` and the IDE report these codes (`gleisdreieck-daemon ensure --project DIR --json` shows them directly):

| Code | Meaning and fix |
|---|---|
| `engine_missing` | `gleisdreieckd` is not next to the launcher, or it is writable by other users or owned by someone else. Reinstall, or fix the permissions (`chmod 755`). |
| `path_too_long` | Your home directory path is too long for a local socket. The limit is 54 characters for `$HOME`. Use a shorter home directory, or keep the in-IDE engine. |
| `unsafe_dir` | `~/.cache/gleisdreieck/run` (or a parent created by us) is not a private directory of yours. Run `chmod 700 ~/.cache/gleisdreieck ~/.cache/gleisdreieck/run`, or delete them. |
| `crash_loop` | The daemon stopped unexpectedly 3 times in 10 minutes. See *Bazel: Show Daemon Log* (`~/.cache/gleisdreieck/ws/<id>/log/daemon.log`), then *Bazel: Restart Daemon*. |
| `other_host` | Another machine sharing your home directory runs the daemon for this workspace. Set `GLEISDREIECK_STATE_DIR` to a local directory, or use a local home. |
| `already_running` | A daemon started with a different cache directory (`XDG_CACHE_HOME`/`GLEISDREIECK_STATE_DIR`) serves the workspace. Stop it with `gleisdreieck-daemon stop --project DIR`. |
| `no_workspace` | No `MODULE.bazel`, `REPO.bazel` or `WORKSPACE*` file above the project directory. |
| `incompatible` | The plugin and the daemon are too far apart in version. Update the side the IDE names. |
| `starting` | The daemon is still starting. The IDE retries by itself. |

### "gleisdreieck-daemon was not found on PATH" (OpenIDEA's log), Bazel runs in the IDE

OpenIDEA resolves a `process:` permission **once, when you allow it**, on the PATH of your **login shell**
(`$SHELL -ilc`, read when OpenIDEA starts; the desktop app starts with the PATH it cached at its previous start and
refreshes the cache in the background, so a PATH change reaches it only at the second start). When the program is not
on that PATH at that moment, the permission is granted without a program, and installing the daemon later does not
change that. The plugin then shows **"OpenIDEA did not find gleisdreieck-daemon"** (since 0.2.1; once per project, and
again on *Bazel: Connect to Daemon*). Typical causes: `~/.local/bin` (install.sh) is added to PATH only in a file the
login shell does not read, OpenIDEA was started before the install, or the plugin was installed before the daemon.

Fix it once in OpenIDEA, without restarting: **Settings › Plugins › Bazel (gleisdreieck) › `process:gleisdreieck-daemon`
› Choose executable…** and select `~/.local/bin/gleisdreieck-daemon` (install.sh) or
`/opt/homebrew/bin/gleisdreieck-daemon` (Homebrew), then run *Bazel: Connect to Daemon*. Or put the directory on your
login shell's PATH (`install.sh --add-to-path` appends `export PATH="$HOME/.local/bin:$PATH"` to `~/.zprofile`; for
bash to the first of `~/.bash_profile`, `~/.bash_login`, `~/.profile` that exists, the one bash reads; for fish it
writes `set -gx PATH "$HOME/.local/bin" $PATH` to `~/.config/fish/conf.d/gleisdreieck.fish`), quit and reopen OpenIDEA twice, and click *Reset executable* next to the
permission. install.sh checks your login shell the way OpenIDEA does and prints which of these you need.

## Uninstall

```sh
sh install.sh --uninstall-service --workspace DIR    # for each service you installed
sh install.sh --uninstall                            # install.sh installs
brew uninstall gleisdreieck-daemon gleisdreieck-launcher && brew untap siriusfreak/tap
cargo uninstall gd-daemon gd-launcher
rm -rf ~/.cache/gleisdreieck                         # indexes and logs (stop the daemons first)
```

## Release builds (maintainers)

Releases are built locally with `scripts/release-daemon.sh`. There is no CI pipeline. Only the integrator uploads,
with `gh release`.

1. **Once:** `scripts/release-daemon.sh launcher --tag launcher-v1` builds `gleisdreieck-daemon-launcher-<triple>` and
   `SHA256SUMS` and checks them against the pin `packaging/launcher-v1.sha256`. The build is byte-reproducible for the
   same source and toolchain. The integrator publishes them as the `launcher-v1` release. The launcher is never built
   again for a daemon release.
2. **Every release:** tag `daemon-v<version>` (the version must equal gd-daemon's Cargo version), then
   `scripts/release-daemon.sh daemon --tag daemon-v<version>`. The script:
   - downloads the `launcher-v1` assets and verifies them against the pin;
   - builds `gleisdreieckd` with `--profile daemon` and `--remap-path-prefix`, then checks that no build path is
     embedded;
   - packs `gleisdreieck-daemon-<version>-<triple>.tar.gz` deterministically and checks that each tarball's
     `bin/gleisdreieck-daemon` has the launcher-v1 hash;
   - writes `SHA256SUMS` and renders `homebrew/gleisdreieck-{launcher,daemon}.rb` for the tap.

   Upload the tarballs, the launcher assets, `install.sh` and `SHA256SUMS`, as the script prints.
3. Linux binaries need `cargo-zigbuild` and zig (`scripts/release-daemon.sh tools` installs both into
   `~/.cache/gd-release-tools`). Without them, the release has macOS binaries only and Linux users build from source.

Tests: `packaging/tests/run.sh` (fast, offline) and `packaging/tests/e2e.sh` (real builds, install.sh, cargo install,
Homebrew, launchd; see `docs/reports/wp28-distribution.md`).
