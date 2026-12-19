#!/usr/bin/env bash
# e2e-daemon.sh — daemon-mode end-to-end checks against real Bazel (docs/DESIGN-v3-daemon.md §12.1 WP31, §13; kind CI,
# run locally per §16.6 item 2). The v2.1 e2e goldens of fixtures/<ws>/expected/ (scripts/e2e.sh, gd-cli) are
# reproduced through the daemon's RPC: index (T1), run configurations, model files, aspect files, sync and build
# diagnostics; then the daemon is restarted and must serve the index from disk without a new full T1.
#
# For each fixture it copies the workspace to <work>/<ws> (the fixture itself is never touched), writes .e2e.bazelrc
# (`startup --output_user_root=<our>`, optional `common --repository_cache=…`), installs the launcher
# `gleisdreieck-daemon` and the engine `gleisdreieckd` side by side in <work>/bin (the launcher's lookup rule 1,
# §3.1), and starts the daemon the way the plugin does: `gleisdreieck-daemon ensure --project <ws> --json` with an
# isolated HOME (<work>/home, so the run directory ~/.cache/gleisdreieck/run/ is private). Then:
#
#   e2e      daemon-e2e e2e: first open (root.open, first full T1, index vs <expected>/query/index.json), Sync
#            (sync.start Full: model files, aspect files, run configurations, sync diagnostics vs <expected>/outputBase),
#            build of the fixture's broken targets (diagnostics vs <expected>/build/diagnostics.txt); ws-multilang:
#            completing `@rules_java//` indexes the fetched external repository implicitly and completes its packages
#            and targets (external_repo below)
#   reopen   `gleisdreieck-daemon stop`, `ensure` again, daemon-e2e reopen: index served at once, base unchanged (no
#            full T1), sync state, run configurations and model-file ownership survive (§13.3 item 3, U-30), and
#            `@rules_java//` completes at once without indexing the repository again
#   nested   (ws-multilang, 0.2.1) daemon-e2e nested: a project view below the root (team/ide/.bazelproject) chosen
#            during the session (root.update), in-IDE model files newer than the daemon's own records, recorded only
#            in the shared .bazelbsp/model-files.json: Sync writes the JVM model for the view; a workspace.json the
#            user then edits is kept (user_edited); the self-check names the view and fails loudly for a view without
#            JVM targets
#   scale    (with --gen) end-to-end Ref run on a generated workspace (`cargo xtask gen-scale … --emit
#            workspace,query-ndjson`): daemon-e2e scale — first full T1, Sync of the whole workspace with an
#            editor-class probe running, then the WP27 search/owners/lookup suite; results TSV for `daemon-e2e bench
#            report` (§12.1 WP31 Ref: "R100k end-to-end sync + search + owners")
#
# Usage: scripts/e2e-daemon.sh [options] [multilang|minimal|all]...       (default: multilang; none with --gen)
#   --only LIST           scenarios (comma list of e2e,reopen,nested)
#   --work DIR            scratch root (default /tmp/gd-e2e-daemon; HOME=<work>/home must stay ≤ 54 characters)
#   --output-user-root D  Bazel --output_user_root (default <work>/bazel)
#   --repository-cache D  Bazel --repository_cache for the copies (default: none; e.g. a clone of a warm cache)
#   --build-id ID         compile the engine with GD_BUILD_ID=ID (proto 0.x build-id check, gd_proto::BUILD_ID;
#                         a plugin built without GD_BUILD_ID sends the workspace version, as the default engine)
#   --timeout S           per-step timeout in seconds (default 900)
#   --keep                leave the daemon running afterwards (default: stop it)
#   --clean               afterwards `bazel clean --expunge` + `shutdown` in every copy (`shutdown` in the --gen
#                         workspace), then delete <work>
#   --no-cargo            do not build (use the binaries in <work>/bin and $CARGO_TARGET_DIR)
#   --gen DIR             generator output (DIR/workspace, DIR/query/main.ndjson): run the scale scenario on it
#   --scale NAME          scale label of the results (default R100k)
#   --results FILE        results TSV of the scale scenario (default <work>/out/scale-<NAME>.tsv)
#   --large-repo-targets N  largeRepoTargets sent with root.open in the scale scenario (default 10000000: the whole
#                         generated workspace is the sync scope, §1.4 "T2 full-scope sync of R100k")
# Env: BAZEL (default /opt/homebrew/bin/bazel; its directory goes first on the daemon's PATH), CARGO_TARGET_DIR,
#      CARGO_FLAGS (default --offline --locked), BAZELISK_HOME (default: the real user cache, so HOME=<work>/home does
#      not make bazelisk download Bazel again).
# Never runs Bazel < 7 (D11). Exit: 0 every scenario passed, 1 a scenario failed, 2 usage, 3 setup failed.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BAZEL="${BAZEL:-/opt/homebrew/bin/bazel}"
WORK="/tmp/gd-e2e-daemon"
OUR=""
REPO_CACHE=""
BUILD_ID=""
ONLY=""
TIMEOUT=900
KEEP=0
CLEAN=0
CARGO=1
GEN=""
SCALE="R100k"
RESULTS=""
LARGE=10000000
WSS=()

usage() { sed -n '2,46p' "$0" | sed 's/^# \{0,1\}//'; }
die() { echo "e2e-daemon: $*" >&2; exit 3; }
log() { printf '== %s\n' "$*" >&2; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --only) ONLY="${2:?}"; shift ;;
    --work) WORK="${2:?}"; shift ;;
    --output-user-root) OUR="${2:?}"; shift ;;
    --repository-cache) REPO_CACHE="${2:?}"; shift ;;
    --build-id) BUILD_ID="${2:?}"; shift ;;
    --timeout) TIMEOUT="${2:?}"; shift ;;
    --keep) KEEP=1 ;;
    --clean) CLEAN=1 ;;
    --no-cargo) CARGO=0 ;;
    --gen) GEN="${2:?}"; shift ;;
    --scale) SCALE="${2:?}"; shift ;;
    --results) RESULTS="${2:?}"; shift ;;
    --large-repo-targets) LARGE="${2:?}"; shift ;;
    -h|--help) usage; exit 0 ;;
    minimal|ws-minimal) WSS+=(ws-minimal) ;;
    multilang|ws-multilang) WSS+=(ws-multilang) ;;
    all) WSS+=(ws-multilang ws-minimal) ;;
    *) usage >&2; echo "e2e-daemon: unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done
[[ ${#WSS[@]} -gt 0 || -n "$GEN" ]] || WSS=(ws-multilang)
OUR="${OUR:-$WORK/bazel}"

# shellcheck source=/dev/null
[[ -f "$ROOT/scripts/env.sh" ]] && source "$ROOT/scripts/env.sh"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
REAL_HOME="$HOME"
E2E_HOME="$WORK/home"
BIN="$WORK/bin"
((${#E2E_HOME} <= 54)) || die "HOME=$E2E_HOME is longer than 54 characters (socket path limit, §3.2): use a shorter --work"
[[ -x "$BAZEL" ]] || die "no Bazel at $BAZEL (set BAZEL)"

# rustc strips the daemon profile's Mach-O binaries with rust-objcopy, which cannot load libLLVM.dylib in some toolchain
# installs ("stripping debug info with `rust-objcopy` failed"); the e2e binaries need no stripping.
export CARGO_PROFILE_DAEMON_STRIP="${CARGO_PROFILE_DAEMON_STRIP:-false}"
if ((CARGO)); then
  log "cargo build --profile daemon: gd-launcher, daemon-e2e, gleisdreieckd"
  # shellcheck disable=SC2086 # CARGO_FLAGS is a word list
  (cd "$ROOT" && env ${BUILD_ID:+GD_BUILD_ID="$BUILD_ID"} cargo build ${CARGO_FLAGS:---offline --locked} -q --profile daemon \
    -p gd-launcher -p daemon-e2e) || die "cargo build failed"
  # shellcheck disable=SC2086
  (cd "$ROOT" && env ${BUILD_ID:+GD_BUILD_ID="$BUILD_ID"} cargo build ${CARGO_FLAGS:---offline --locked} -q \
    --profile daemon -p gd-daemon) || die "cargo build of gleisdreieckd failed"
  mkdir -p "$BIN"
  install -m 0755 "$TARGET_DIR/daemon/gleisdreieck-daemon" "$BIN/gleisdreieck-daemon"
  install -m 0755 "$TARGET_DIR/daemon/gleisdreieckd" "$BIN/gleisdreieckd"
  install -m 0755 "$TARGET_DIR/daemon/daemon-e2e" "$BIN/daemon-e2e"
fi
for b in gleisdreieck-daemon gleisdreieckd daemon-e2e; do [[ -x "$BIN/$b" ]] || die "missing $BIN/$b (run without --no-cargo)"; done
mkdir -p "$E2E_HOME" "$OUR"
chmod 700 "$E2E_HOME"

# The daemon inherits this environment (ensure → serve): isolated HOME, the real bazelisk cache, Bazel on PATH.
if [[ -z "${BAZELISK_HOME:-}" ]]; then
  for c in "$REAL_HOME/Library/Caches/bazelisk" "$REAL_HOME/.cache/bazelisk"; do
    [[ -d "$c" ]] && { export BAZELISK_HOME="$c"; break; }
  done
fi
PATH="$(dirname "$BAZEL"):$PATH"
export PATH
launcher() { HOME="$E2E_HOME" "$BIN/gleisdreieck-daemon" "$@"; }

FAILURES=()
PASSED=()
wanted() { [[ -z "$ONLY" || ",$ONLY," == *",$1,"* ]]; }
pass() { PASSED+=("$1"); log "PASS $1"; }
fail() { FAILURES+=("$1"); log "FAIL $1${2:+: $2}"; }

# fresh_copy WS DEST: the fixture without generated files; the copy's MODULE.bazel.lock from an earlier run is kept
# (registry hashes, so module resolution works from the repository cache).
fresh_copy() {
  local ws="$1" dest="$2" lock="$2.MODULE.bazel.lock"
  mkdir -p "$dest"
  rm -f "$lock"; [[ -f "$dest/MODULE.bazel.lock" ]] && cp "$dest/MODULE.bazel.lock" "$lock"
  rsync -a --delete --delete-excluded --exclude '/bazel-*' --exclude '/.bazelbsp' --exclude '/.e2e.bazelrc' \
    --exclude '/expected' --exclude '/MODULE.bazel.lock' --exclude '/pyrightconfig.json' --exclude '/.project' \
    --exclude '/.classpath' --exclude '/.settings' "$ROOT/fixtures/$ws/" "$dest/"
  if [[ -f "$lock" ]]; then mv "$lock" "$dest/MODULE.bazel.lock"; fi
  bazelrc_import "$dest"
}

pinned() {
  local v; v="$(tr -d '[:space:]' < "$1/.bazelversion")"
  [[ "${v%%.*}" =~ ^[0-9]+$ && "${v%%.*}" -ge 7 ]] || die "$1: Bazel '$v' is not supported (D11: never 6.x)"
  echo "$v"
}

# An external repository of the fixture, by apparent name (empty: none checked).
external_repo() {
  case "$1" in
    ws-multilang) echo "rules_java" ;;
  esac
}

broken_targets() {
  case "$1" in
    ws-minimal) echo "//broken:fails,//broken:depends_on_failure" ;;
    ws-multilang) echo "//broken:java,//broken:kotlin,//broken:cpp,//broken:go" ;;
  esac
}

# ensure_daemon WS OUTFILE: starts (or finds) the daemon like the plugin; prints the socket path.
ensure_daemon() {
  local ws="$1" out="$2"
  for _ in 1 2 3 4 5; do
    launcher ensure --project "$ws" --client "e2e-daemon/1" --deadline-ms 3000 --json > "$out" 2>&1 || true
    if grep -q '"ok":true' "$out"; then
      sed -n 's/.*"socket":"\([^"]*\)".*/\1/p' "$out"
      return 0
    fi
    grep -q '"code":"starting"' "$out" || break
    sleep 0.3
  done
  echo "e2e-daemon: ensure failed: $(head -c 400 "$out")" >&2
  return 1
}

run_ws() {
  local ws="$1"
  local copy="$WORK/$ws" out="$WORK/out/$ws" exp="$ROOT/fixtures/$ws/expected"
  [[ -d "$exp" ]] || { fail "$ws" "no goldens in $exp"; return; }
  rm -rf "$out"; mkdir -p "$out"
  # A daemon left from an earlier run serves the old copy's state: stop it first.
  [[ -d "$copy" ]] && launcher stop --project "$copy" > /dev/null 2>&1 || true
  fresh_copy "$ws" "$copy"
  copy="$(cd "$copy" && pwd -P)"
  export USE_BAZEL_VERSION; USE_BAZEL_VERSION="$(pinned "$copy")"
  # A fresh state per run: the index and the root's sync state of an earlier run would make this a reopen.
  rm -rf "$E2E_HOME/.cache/gleisdreieck/ws"
  local socket rc ext
  ext="$(external_repo "$ws")"
  # A self-check report of 0.1.4 (no format marker, raw names): the daemon must delete it when the root opens.
  mkdir -p "$copy/.bazelbsp"
  printf '# gleisdreieck self-check\n\nmodule LegacyModuleName\n' > "$copy/.bazelbsp/self-check.txt"
  printf '# gleisdreieck self-check (full report, stays on this machine)\n' > "$copy/.bazelbsp/self-check.md"
  log "$ws: ensure (Bazel $USE_BAZEL_VERSION)"
  socket="$(ensure_daemon "$copy" "$out/ensure.json")" || { fail "$ws ensure" "$(head -c 300 "$out/ensure.json")"; return; }
  if wanted e2e; then
    log "$ws: daemon-e2e e2e"
    rc=0
    "$BIN/daemon-e2e" e2e --socket "$socket" --workspace "$copy" --golden "$exp" --out "$out/e2e" \
      --build "$(broken_targets "$ws")" --timeout-s "$TIMEOUT" ${ext:+--external "$ext"} 2>&1 \
      | tee "$out/e2e.log" || rc=$?
    if ((rc == 0)); then pass "$ws e2e"; else fail "$ws e2e" "daemon-e2e exit $rc (see $out/e2e.log)"; fi
    if [[ -e "$copy/.bazelbsp/self-check.txt" || -e "$copy/.bazelbsp/self-check.md" ]]; then
      fail "$ws legacy self-check report" "the 0.1.4 report in .bazelbsp/ was not deleted"
    else
      pass "$ws legacy self-check report deleted"
    fi
  fi
  if wanted reopen && [[ -f "$out/e2e/report.json" ]]; then
    log "$ws: restart the daemon and reopen"
    # A daemon with jobs running refuses a plain stop (Busy): retry, so that reopen really checks a restarted daemon.
    local tries=0
    until launcher stop --project "$copy" > "$out/stop.json" 2>&1 && grep -q '"stopped":true' "$out/stop.json"; do
      ((++tries < 60)) || { fail "$ws reopen" "the daemon did not stop: $(head -c 300 "$out/stop.json")"; return; }
      sleep 1
    done
    socket="$(ensure_daemon "$copy" "$out/ensure2.json")" || { fail "$ws reopen" "ensure after stop failed"; return; }
    grep -q '"started":true' "$out/ensure2.json" \
      || { fail "$ws reopen" "ensure after stop found the old daemon: $(head -c 300 "$out/ensure2.json")"; return; }
    rc=0
    "$BIN/daemon-e2e" reopen --socket "$socket" --workspace "$copy" --previous "$out/e2e/report.json" \
      --out "$out/reopen" ${ext:+--external "$ext"} 2>&1 | tee "$out/reopen.log" || rc=$?
    if ((rc == 0)); then pass "$ws reopen"; else fail "$ws reopen" "daemon-e2e exit $rc (see $out/reopen.log)"; fi
  fi
  if wanted nested && [[ "$ws" == ws-multilang ]]; then
    log "$ws: a project view below the root, chosen during the session (0.2.1)"
    socket="$(ensure_daemon "$copy" "$out/ensure3.json")" || { fail "$ws nested" "ensure failed"; return; }
    rc=0
    "$BIN/daemon-e2e" nested --socket "$socket" --workspace "$copy" --seed "$exp" --out "$out/nested" \
      --timeout-s "$TIMEOUT" 2>&1 | tee "$out/nested.log" || rc=$?
    if ((rc == 0)); then pass "$ws nested"; else fail "$ws nested" "daemon-e2e exit $rc (see $out/nested.log)"; fi
  fi
  if ((!KEEP)); then
    launcher stop --project "$copy" > /dev/null 2>&1 || true
  fi
}

# bazelrc_import WS: writes WS/.e2e.bazelrc (`startup --output_user_root=<our>`, optional repository cache) and makes
# WS/.bazelrc import it (appended once; the generator writes no .bazelrc, so without this the generated workspace's
# Bazel server would use the default output user root under /private/var/tmp/_bazel_$USER).
bazelrc_import() {
  local ws="$1" line='try-import %workspace%/.e2e.bazelrc'
  {
    echo "startup --output_user_root=$OUR"
    if [[ -n "$REPO_CACHE" ]]; then echo "common --repository_cache=$REPO_CACHE"; fi
  } > "$ws/.e2e.bazelrc"
  if ! grep -qxF "$line" "$ws/.bazelrc" 2> /dev/null; then
    printf '%s\n' "$line" >> "$ws/.bazelrc"
  fi
}

# run_scale: the scale scenario on the generated workspace $GEN/workspace (its .bazelrc is kept; the import of
# .e2e.bazelrc is added, so Bazel runs under --output_user_root=<our> like the fixture copies).
run_scale() {
  local ws out rc socket
  ws="$(cd "$GEN/workspace" && pwd -P)" || die "no workspace in $GEN"
  [[ -f "$GEN/query/main.ndjson" ]] || die "no $GEN/query/main.ndjson (generate with --emit workspace,query-ndjson)"
  bazelrc_import "$ws"
  out="$WORK/out/scale-$SCALE"
  RESULTS="${RESULTS:-$WORK/out/scale-$SCALE.tsv}"
  rm -rf "$out"; mkdir -p "$out"
  export USE_BAZEL_VERSION; USE_BAZEL_VERSION="$(pinned "$ws")"
  launcher stop --project "$ws" > /dev/null 2>&1 || true
  rm -rf "$E2E_HOME/.cache/gleisdreieck/ws"
  rm -rf "$ws/.bazelbsp"
  log "scale $SCALE: ensure (Bazel $USE_BAZEL_VERSION) on $ws"
  socket="$(ensure_daemon "$ws" "$out/ensure.json")" || { fail "scale $SCALE ensure" "$(head -c 300 "$out/ensure.json")"; return; }
  rc=0
  "$BIN/daemon-e2e" scale --socket "$socket" --workspace "$ws" --ndjson "$GEN/query/main.ndjson" --scale "$SCALE" \
    --out "$RESULTS" --large-repo-targets "$LARGE" --timeout-s "$TIMEOUT" 2>&1 | tee "$out/scale.log" || rc=$?
  if ((rc == 0)); then pass "scale $SCALE"; else fail "scale $SCALE" "daemon-e2e exit $rc (see $out/scale.log)"; fi
  cp "$E2E_HOME"/.cache/gleisdreieck/ws/*/log/daemon.log "$out/daemon.log" 2> /dev/null || true
  if ((!KEEP)); then
    launcher stop --project "$ws" > /dev/null 2>&1 || true
  fi
}

mkdir -p "$WORK/out"
for ws in "${WSS[@]+"${WSS[@]}"}"; do
  run_ws "$ws"
done
[[ -z "$GEN" ]] || run_scale

if ((CLEAN)); then
  for d in "$WORK"/ws-*; do
    [[ -d "$d" ]] || continue
    launcher stop --project "$d" > /dev/null 2>&1 || true
    log "clean --expunge in $d"
    (cd "$d" && USE_BAZEL_VERSION="$(pinned "$d")" "$BAZEL" clean --expunge > /dev/null 2>&1) || true
    (cd "$d" && USE_BAZEL_VERSION="$(pinned "$d")" "$BAZEL" shutdown > /dev/null 2>&1) || true
  done
  if [[ -n "$GEN" && -d "$GEN/workspace" ]]; then
    log "shutdown in $GEN/workspace"
    (cd "$GEN/workspace" && USE_BAZEL_VERSION="$(pinned "$GEN/workspace")" "$BAZEL" shutdown > /dev/null 2>&1) || true
  fi
  chmod -R u+w "$WORK" 2> /dev/null || true
  rm -rf "$WORK"
fi

echo
echo "e2e-daemon: ${#PASSED[@]} passed, ${#FAILURES[@]} failed"
for f in "${FAILURES[@]+"${FAILURES[@]}"}"; do echo "  FAILED: $f"; done
((${#FAILURES[@]} == 0)) || exit 1
