#!/usr/bin/env bash
# run.sh — the LSP probe harness in one command (docs/DESIGN-v4-lsp.md WP40): copies a fixture, starts
# gleisdreieck-daemon on it the way the plugin does (isolated HOME), syncs through the daemon's RPC
# (`daemon-e2e lsp`), configures Go, then drives the real language servers over stdio (lsp_probe.py) and prints
# pass/fail per probe.
#
# Usage: tools/lsp-probe/run.sh [options]
#   --fixture NAME     fixtures/NAME (default ws-proto); probes from tools/lsp-probe/probes/NAME.json
#   --probes FILE      probe file (default tools/lsp-probe/probes/<fixture>.json)
#   --servers LIST     servers to probe (default jdtls,kotlin-lsp,gopls; see lsp_probe.py for their env)
#   --steps LIST       daemon-e2e lsp steps before the probes (default sync,go; `sync` alone = zero-touch Go: gopls
#                      finds the shim the daemon installed into <work>/home/.local/bin)
#   --after LIST       daemon-e2e lsp steps after the probes (e.g. noop,rc=user.bazelrc=common --config=x)
#   --work DIR         scratch root (default /tmp/gd-lsp-probe; HOME=<work>/home must stay ≤ 54 characters)
#   --output-user-root D   Bazel --output_user_root (default <work>/bazel)
#   --keep             leave the daemon running
#   --clean            afterwards: bazel clean --expunge + shutdown in the copy, delete <work>
#   --no-cargo         use the binaries already in <work>/bin
# Env: JDTLS_HOME, KOTLIN_LSP_HOME, JDTLS_JAVA, GOPLS (lsp_probe.py); BAZEL (default /opt/homebrew/bin/bazel);
#      CARGO_TARGET_DIR, CARGO_FLAGS (default --offline --locked).
# Exit: 0 every probe and step passed, 1 something failed, 2 usage, 3 setup failed.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HERE="$ROOT/tools/lsp-probe"
BAZEL="${BAZEL:-/opt/homebrew/bin/bazel}"
PROBES="" FIXTURE=ws-proto SERVERS=jdtls,kotlin-lsp,gopls STEPS=sync,go AFTER="" WORK=/tmp/gd-lsp-probe OUR="" KEEP=0 CLEAN=0 CARGO=1
die() { echo "lsp-probe: $*" >&2; exit 3; }
log() { printf '== %s\n' "$*" >&2; }
while (($#)); do
  case "$1" in
    --fixture) FIXTURE="${2:?}"; shift ;;
    --servers) SERVERS="${2:?}"; shift ;;
    --probes) PROBES="${2:?}"; shift ;;
    --steps) STEPS="${2:?}"; shift ;;
    --after) AFTER="${2:?}"; shift ;;
    --work) WORK="${2:?}"; shift ;;
    --output-user-root) OUR="${2:?}"; shift ;;
    --keep) KEEP=1 ;;
    --clean) CLEAN=1 ;;
    --no-cargo) CARGO=0 ;;
    -h|--help) sed -n '2,25p' "$0"; exit 0 ;;
    *) echo "lsp-probe: unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
OUR="${OUR:-$WORK/bazel}"
PROBES="${PROBES:-$HERE/probes/$FIXTURE.json}"
[[ -f "$PROBES" ]] || die "no probes $PROBES"
[[ -d "$ROOT/fixtures/$FIXTURE" ]] || die "no fixture $FIXTURE"
# shellcheck source=/dev/null
[[ -f "$ROOT/scripts/env.sh" ]] && source "$ROOT/scripts/env.sh"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
BIN="$WORK/bin" E2E_HOME="$WORK/home" WS="$WORK/$FIXTURE" OUT="$WORK/out"
((${#E2E_HOME} <= 54)) || die "HOME=$E2E_HOME is longer than 54 characters (socket path limit)"
export CARGO_PROFILE_DAEMON_STRIP="${CARGO_PROFILE_DAEMON_STRIP:-false}"
if ((CARGO)); then
  log "cargo build --profile daemon (launcher, daemon-e2e, gleisdreieckd)"
  # shellcheck disable=SC2086
  (cd "$ROOT" && cargo build ${CARGO_FLAGS:---offline --locked} -q --profile daemon -p gd-launcher -p daemon-e2e \
    && cargo build ${CARGO_FLAGS:---offline --locked} -q --profile daemon -p gd-daemon) || die "cargo build failed"
  mkdir -p "$BIN"
  for b in gleisdreieck-daemon gleisdreieckd daemon-e2e; do install -m 0755 "$TARGET_DIR/daemon/$b" "$BIN/$b"; done
fi
mkdir -p "$E2E_HOME" "$OUR" "$OUT"
chmod 700 "$E2E_HOME"
REAL_HOME="$HOME"
if [[ -z "${BAZELISK_HOME:-}" ]]; then
  for c in "$REAL_HOME/Library/Caches/bazelisk" "$REAL_HOME/.cache/bazelisk"; do
    [[ -d "$c" ]] && { export BAZELISK_HOME="$c"; break; }
  done
fi
export PATH="$(dirname "$BAZEL"):$PATH"
launcher() { HOME="$E2E_HOME" "$BIN/gleisdreieck-daemon" "$@"; }

# A fresh copy (the copy's MODULE.bazel.lock is kept: registry hashes for offline module resolution).
[[ -d "$WS" ]] && launcher stop --project "$WS" > /dev/null 2>&1 || true
mkdir -p "$WS"
[[ -f "$WS/MODULE.bazel.lock" ]] && cp "$WS/MODULE.bazel.lock" "$WORK/lock.tmp"
rsync -a --delete --exclude '/bazel-*' "$ROOT/fixtures/$FIXTURE/" "$WS/"
[[ -f "$WORK/lock.tmp" ]] && mv "$WORK/lock.tmp" "$WS/MODULE.bazel.lock"
echo "startup --output_user_root=$OUR" > "$WS/.e2e.bazelrc"
WS="$(cd "$WS" && pwd -P)"
rm -rf "$E2E_HOME/.cache/gleisdreieck/ws"
export USE_BAZEL_VERSION; USE_BAZEL_VERSION="$(tr -d '[:space:]' < "$WS/.bazelversion")"

socket=""
for _ in 1 2 3 4 5 6 7 8 9 10; do
  launcher ensure --project "$WS" --client "lsp-probe/1" --deadline-ms 3000 --json > "$OUT/ensure.json" 2>&1 || true
  if grep -q '"ok":true' "$OUT/ensure.json"; then
    socket="$(sed -n 's/.*"socket":"\([^"]*\)".*/\1/p' "$OUT/ensure.json")"; break
  fi
  sleep 0.5
done
[[ -n "$socket" ]] || die "ensure failed: $(head -c 300 "$OUT/ensure.json")"

rc=0
log "daemon steps: $STEPS"
"$BIN/daemon-e2e" lsp --socket "$socket" --workspace "$WS" --steps "$STEPS" > "$OUT/steps.json" || rc=1
log "probes: $SERVERS"
GOPLS_PATH_PREPEND="$E2E_HOME/.local/bin" python3 "$HERE/lsp_probe.py" --workspace "$WS" --probes "$PROBES" --servers "$SERVERS" --out "$OUT/servers" || rc=1
if [[ -n "$AFTER" ]]; then
  log "daemon steps: $AFTER"
  "$BIN/daemon-e2e" lsp --socket "$socket" --workspace "$WS" --steps "$AFTER" > "$OUT/after.json" || rc=1
fi
for f in "$OUT/servers/gopackagesdriver.stderr" "$WS/.bazelbsp/gopackagesdriver.log"; do
  if [[ -f "$f" ]] && grep -q "discarding analysis cache" "$f"; then
    echo "FAIL  gopls: the packages driver discarded Bazel's analysis cache (see $f)"
    rc=1
  fi
done
((KEEP)) || launcher stop --project "$WS" > /dev/null 2>&1 || true
if ((CLEAN)); then
  (cd "$WS" && "$BAZEL" clean --expunge > /dev/null 2>&1 && "$BAZEL" shutdown > /dev/null 2>&1) || true
  rm -rf "$WORK"
fi
log "$( ((rc == 0)) && echo "all passed" || echo "FAILED" ) (reports in $OUT)"
exit "$rc"
