# Go without a setting: the `gopackagesdriver` shim (spike, 2026-12-13)

Question: can gopls in OpenIDEA use rules_go's packages driver right after a sync, with no settings file, no reopen
and no click? And why did a user's gopls report "packages.Load error: unexpected end of JSON input"?

## 1. gopls finds a driver on PATH

- `golang.org/x/tools/go/packages/external.go` `findExternalDriver` (x/tools v0.53.0, the one gopls 0.24 uses): with
  `GOPACKAGESDRIVER` unset in the load's environment it runs `exec.LookPath("gopackagesdriver")` with the **process**
  `PATH`; `GOPACKAGESDRIVER=off` disables drivers.
- `packages.go` `defaultDriver`: when the driver answers `{"NotHandled": true}`, go/packages falls back to `go list`
  (`callDriverOnChunks` maps a NotHandled chunk to the fallback). A driver **error** (exit status ≠ 0) is not a
  fallback: gopls shows it.
- gopls 0.24 `internal/cache/view.go:1043-1061` computes `EffectiveGOPACKAGESDRIVER` the same way (`opts.Env`, then
  the process env, then `LookPath`) once per folder, and with a driver picks `GoPackagesDriverView` (`view.go:910`):
  the initial load asks for `./...` and `builtin` from the folder (`load.go:102-110`, `view.go:695-702`).
- OpenIDEA starts every server with `PATH` = its process PATH (the login shell's), the shell PATH it read, then fixed
  per-user and system directories: `~/.cargo/bin`, `~/.local/bin`, `~/go/bin`, …, `/opt/homebrew/bin`,
  `/usr/local/go/bin`, `/usr/local/bin` (`ide-core/src/tool_path.rs` `search_dirs`, `ide-lsp/src/launch.rs:104`).
  So a program in `~/.local/bin` (install.sh) or `/opt/homebrew/bin` (Homebrew) is found even when the IDE was started
  from the Dock.

Hence `packaging/shim/gopackagesdriver`: walk up from `$PWD` (go/packages sets it to the load directory) to the
nearest directory with an executable `.bazelbsp/gopackagesdriver.sh` (exec it) or a workspace boundary
(`MODULE.bazel`, `REPO.bazel`, `WORKSPACE*`); else read stdin and print `{"NotHandled":true}`. A non-Bazel Go
module then behaves as without a driver, except that gopls uses its driver view type.

## 2. Measurements (gopls 0.24.0, rules_go 0.54.1, Bazel 8.2.0)

Fixture `fixtures/ws-go-mono` (shaped like the reference repo): `nebius.ai/nebo/pkg/util` lives in `libs/util`, an
external `github.com/google/go-cmp` comes from gazelle `go_deps`, `broken/` does not load.

| Setup | Result |
|---|---|
| no driver | both imports red: "could not import … (no required module provides package …)" |
| shim on PATH, no settings | module-internal and external definitions resolve, 0 errors |
| shim, `GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE=//...` | "Error loading workspace: packages.Load error: unexpected end of JSON input" |

First load (`./... builtin`): 42 s on a warm Bazel server, most of it building the driver itself; later
`file=` loads ~2 s.

## 3. "unexpected end of JSON input"

rules_go's driver prints `error: …` to stderr and **exits 0 with an empty stdout** on any error
(`go/tools/gopackagesdriver/main.go`: "we don't want [go list], so force a 0 exit code"); go/packages then fails to
decode the empty answer. Reproduced: with `GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE` set, `queryFromRequests` turns every
request that is not a `.go` file — `./...` and `builtin`, i.e. the whole initial load — into
`attr(importpath, "<request>", deps(<scope>))`, which matches nothing ("found no labels matching the requests").
0.1.3 set that scope from the project view. Other causes of the same symptom: a package below the root that does not
load (the driver's `bazel query` of `./...` fails as a whole), `bazel` missing from gopls' PATH, a Bazel error.

Fixes in the driver script (`gd_model_writers::go::driver_script`):
- never set a query scope (and unset the user's);
- translate `./...` from the project root into the synced Go packages (`.bazelbsp/go-packages`), `builtin` only above
  3000 packages;
- do not `exec` Bazel: keep stdout in a temp file, append Bazel's and the driver's stderr to
  `.bazelbsp/gopackagesdriver.log` (rotated at 1 MiB), write `.bazelbsp/gopackagesdriver.state`, and on an empty answer
  exit 1 with the driver's `error:` line, which gopls shows;
- flags containing white space stay out of rules_go's `strings.Fields`-split variables;
- find `bazel` or `bazelisk`, with a clear error when neither is on gopls' PATH.

Trade-off of not using `exec`: when gopls cancels a load it kills the script, and the Bazel client it started runs
to completion (holding Bazel's lock for that time) instead of being killed with it.

## 4. What still needs the host

- gopls started **before** the shim or the script existed keeps its view (the driver is looked up once per folder):
  one gopls restart. A plugin cannot restart a server (N4 in lsp-v4-openidea-control.md).
- When a foreign `gopackagesdriver` comes first, the fallback is `GOPACKAGESDRIVER` in `.openidea/settings.toml`,
  read only when a project opens (N7, l0ng-ai/openidea#9954).
