#!/usr/bin/env bash
# e2e.sh — end-to-end checks of gd-cli + gd-engine against real Bazel, no IDE (DESIGN.md §6.5; WP12b).
#
# For each fixture workspace it copies the workspace to a scratch dir (the fixture itself is never touched: a sync
# writes .bazelbsp/ and model files, and the gd-engine tests read the fixture tree), writes .e2e.bazelrc
# (`startup --output_user_root=$GD_OUTPUT_USER_ROOT`, imported by the fixture's .bazelrc via try-import) and runs:
#
#   sync-<s>   gd-cli sync <copy> --info-source <s> --out <work>/out/<ws>-<s>     for s in outputBase, query
#              (a first open on a fresh copy and fresh plugin state each time: quick sync, then full sync), then diffs
#              effects.jsonl, index.json, runconfigs.json, snapshot.json, meta.json, aspect.txt and files/ against
#              fixtures/<ws>/expected/<s>/
#   build      gd-cli build of the fixture's deliberately broken targets on the synced state: exit 1 expected;
#              diagnostics.txt and effects.jsonl against fixtures/<ws>/expected/build/
#   runconfigs gd-cli runconfigs on the synced state equals the sync's runconfigs.json
#   testparse  (ws-minimal) gd-cli testparse of the recorded 8.2.0 test transcripts against expected/testparse/
#   u6         (ws-minimal) U-6: a build of a 20 s genrule (added to the scratch copy only) is cancelled after 6 s
#              (SIGKILL to the client's process group); the next gd-cli build must show "waiting for another command",
#              succeed, and the Bazel server pid must be unchanged
#   u19        (--versions V,…) quick-sync query on other Bazel versions: `gd-cli sync --info-source query` index.json
#              must equal the 8.2.0 one (U-19: identical streamed_jsonproto output across versions)
#
# Usage: scripts/e2e.sh [options] [minimal|multilang|all]...        (default: minimal)
#   --update          rewrite fixtures/<ws>/expected/ from this run (review the diff before committing)
#   --offline         run Bazel with HTTP(S)_PROXY pointing at a closed local port (warm caches only; proves the run
#                     needs no network without changing Bazel options — `--repository_disable_download` would itself
#                     invalidate the cached module-extension results and make `mod graph` re-run rules_python's
#                     non-reproducible pip extension)
#   --versions V,…    also run the u19 scenario with these Bazel versions (≥ 7, e.g. 7.5.0,9.3.3)
#   --only LIST       run only these scenarios (comma list of sync-outputBase,sync-query,build,runconfigs,testparse,
#                     u6,u19)
#   --clean           afterwards `bazel clean --expunge` + `shutdown` in every scratch copy, then delete them
#   --work DIR        scratch root (default /tmp/gd-e2e/e2e)
#   --no-cargo        do not build gd-cli (use the existing binary)
#   --force-disk      run multilang even with < 5 GB free
# Env: BAZEL (default /opt/homebrew/bin/bazel), GD_OUTPUT_USER_ROOT (default /tmp/gd-e2e-bazel), CARGO_TARGET_DIR,
#      CARGO_FLAGS (default --offline --locked).
# Never runs Bazel < 7 (D11): the copy's .bazelversion is checked and exported as USE_BAZEL_VERSION.
# Exit: 0 all scenarios passed, 1 a scenario failed, 2 usage.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BAZEL="${BAZEL:-/opt/homebrew/bin/bazel}"
OUR="${GD_OUTPUT_USER_ROOT:-/tmp/gd-e2e-bazel}"
WORK="/tmp/gd-e2e/e2e"
UPDATE=0
OFFLINE=0
CLEAN=0
CARGO=1
FORCE_DISK=0
VERSIONS=""
ONLY=""
WSS=()

usage() { sed -n '2,36p' "$0"; }
die() { echo "e2e: $*" >&2; exit 2; }
log() { printf '== %s\n' "$*" >&2; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --update) UPDATE=1 ;;
    --offline) OFFLINE=1 ;;
    --clean) CLEAN=1 ;;
    --no-cargo) CARGO=0 ;;
    --force-disk) FORCE_DISK=1 ;;
    --versions) VERSIONS="${2:?}"; shift ;;
    --only) ONLY="${2:?}"; shift ;;
    --work) WORK="${2:?}"; shift ;;
    -h|--help) usage; exit 0 ;;
    minimal|ws-minimal) WSS+=(ws-minimal) ;;
    multilang|ws-multilang) WSS+=(ws-multilang) ;;
    all) WSS+=(ws-minimal ws-multilang) ;;
    *) usage >&2; die "unknown argument: $1" ;;
  esac
  shift
done
[[ ${#WSS[@]} -gt 0 ]] || WSS=(ws-minimal)

# shellcheck source=/dev/null
[[ -f "$ROOT/scripts/env.sh" ]] && source "$ROOT/scripts/env.sh"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
GD_CLI="$TARGET_DIR/debug/gd-cli"
if ((CARGO)); then
  log "cargo build -p gd-cli"
  # shellcheck disable=SC2086 # CARGO_FLAGS is a word list
  (cd "$ROOT" && cargo build ${CARGO_FLAGS:---offline --locked} -q -p gd-cli)
fi
[[ -x "$GD_CLI" ]] || die "gd-cli not built: $GD_CLI"
[[ -x "$BAZEL" ]] || die "no Bazel at $BAZEL (set BAZEL)"
export GD_BAZEL="$BAZEL"
if ((OFFLINE)); then
  export HTTP_PROXY=http://127.0.0.1:9 HTTPS_PROXY=http://127.0.0.1:9 http_proxy=http://127.0.0.1:9 \
    https_proxy=http://127.0.0.1:9 NO_PROXY='' no_proxy=''
fi

FAILURES=()
PASSED=()
wanted() { [[ -z "$ONLY" || ",$ONLY," == *",$1,"* ]]; }
pass() { PASSED+=("$1"); log "PASS $1"; }
fail() { FAILURES+=("$1"); log "FAIL $1${2:+: $2}"; }

# compare NAME EXPECTED_DIR ACTUAL_DIR: diff (or, with --update, replace) a golden directory.
compare() {
  local name="$1" exp="$2" act="$3"
  if ((UPDATE)); then
    mkdir -p "$exp"
    rsync -r --checksum --delete "$act/" "$exp/"
    log "updated $exp"
    pass "$name"
  elif [[ ! -d "$exp" ]]; then
    fail "$name" "no goldens in $exp (run with --update)"
  elif diff -ru "$exp" "$act" > "$act.diff" 2>&1; then
    pass "$name"
  else
    head -n 60 "$act.diff" >&2
    fail "$name" "outputs differ from $exp (full diff: $act.diff)"
  fi
}

# fresh_copy WS DEST [VERSION]: copy the fixture (no generated files), pin the version, write .e2e.bazelrc. The copy's
# own MODULE.bazel.lock (written by Bazel on the first run) is kept: it holds the registry file hashes, so later runs
# resolve modules from the repository cache without network (--offline).
fresh_copy() {
  local ws="$1" dest="$2" ver="${3:-}"
  mkdir -p "$dest"
  local lock="$dest.MODULE.bazel.lock"
  rm -f "$lock"; [[ -f "$dest/MODULE.bazel.lock" ]] && cp "$dest/MODULE.bazel.lock" "$lock"
  rsync -a --delete --delete-excluded --exclude '/bazel-*' --exclude '/.bazelbsp' --exclude '/.e2e.bazelrc' \
    --exclude '/expected' --exclude '/MODULE.bazel.lock' --exclude '/pyrightconfig.json' --exclude '/.project' \
    --exclude '/.classpath' "$ROOT/fixtures/$ws/" "$dest/"
  if [[ -f "$lock" ]]; then mv "$lock" "$dest/MODULE.bazel.lock"; fi
  [[ -n "$ver" ]] && printf '%s\n' "$ver" > "$dest/.bazelversion"
  {
    echo "startup --output_user_root=$OUR"
  } > "$dest/.e2e.bazelrc"
  return 0
}

# pinned DIR: the copy's Bazel version; refuses < 7 (D11).
pinned() {
  local v; v="$(tr -d '[:space:]' < "$1/.bazelversion")"
  [[ "${v%%.*}" =~ ^[0-9]+$ && "${v%%.*}" -ge 7 ]] || die "$1: Bazel '$v' is not supported (D11: never 6.x)"
  echo "$v"
}

# server_mode DIR: the Bazel server of a copy keeps the environment it was started with (the --offline proxy), so a
# server started in the other mode is shut down first; the mode is remembered next to the copy.
server_mode() {
  local dir="$1" want="online" have=""
  ((OFFLINE)) && want="offline"
  [[ -f "$dir.server-mode" ]] && have="$(cat "$dir.server-mode")"
  if [[ -f "$dir/.bazelversion" && "$have" != "$want" ]]; then
    bz "$dir" shutdown > /dev/null 2>&1 || true
  fi
  echo "$want" > "$dir.server-mode"
}

bz() { # DIR ARGS…: plain Bazel in a copy (server pid checks, cleanup)
  local dir="$1"; shift
  (cd "$dir" && USE_BAZEL_VERSION="$(pinned "$dir")" "$BAZEL" "$@")
}

# goldens of one sync output dir (the files the e2e compares).
golden_view() {
  local out="$1" view="$2"
  rm -rf "$view"; mkdir -p "$view"
  local f
  for f in effects.jsonl index.json runconfigs.json snapshot.json meta.json aspect.txt; do
    cp "$out/$f" "$view/$f"
  done
  [[ -d "$out/files" ]] && cp -R "$out/files" "$view/files"
  return 0
}

broken_targets() {
  case "$1" in
    ws-minimal) echo "//broken:fails //broken:depends_on_failure" ;;
    ws-multilang) echo "//broken:java //broken:kotlin //broken:cpp //broken:go" ;;
  esac
}

run_ws() {
  local ws="$1"
  local copy="$WORK/$ws" out="$WORK/out" exp="$ROOT/fixtures/$ws/expected"
  mkdir -p "$out"
  if [[ "$ws" == ws-multilang ]] && ((!FORCE_DISK)); then
    local free_kb; free_kb="$(df -Pk "$(dirname "$OUR")" | awk 'NR==2 {print $4}')"
    if ((free_kb < 5 * 1024 * 1024)); then
      fail "$ws" "less than 5 GB free on $(dirname "$OUR") (use --force-disk)"
      return
    fi
  fi
  local s rc
  server_mode "$copy"
  for s in outputBase query; do
    wanted "sync-$s" || continue
    fresh_copy "$ws" "$copy"
    export USE_BAZEL_VERSION; USE_BAZEL_VERSION="$(pinned "$copy")"
    log "$ws: gd-cli sync --info-source $s (Bazel $USE_BAZEL_VERSION)"
    rm -rf "$out/$ws-$s"
    rc=0; "$GD_CLI" sync "$copy" --info-source "$s" --out "$out/$ws-$s" || rc=$?
    if ((rc != 0)); then fail "$ws sync-$s" "gd-cli exit $rc"; continue; fi
    golden_view "$out/$ws-$s" "$out/$ws-$s.golden"
    compare "$ws sync-$s" "$exp/$s" "$out/$ws-$s.golden"
  done
  local state="$out/$ws-outputBase/state"
  if wanted build && [[ -d "$state" ]]; then
    log "$ws: gd-cli build $(broken_targets "$ws")"
    rm -rf "$out/$ws-build"
    local targets; read -r -a targets <<< "$(broken_targets "$ws")"
    rc=0; "$GD_CLI" build "$copy" "${targets[@]}" --state "$state" --out "$out/$ws-build" \
      > "$out/$ws-build.diagnostics" || rc=$?
    if ((rc != 1)); then
      fail "$ws build" "gd-cli exit $rc (expected 1: the targets are broken)"
    else
      mkdir -p "$out/$ws-build.golden"
      cp "$out/$ws-build.diagnostics" "$out/$ws-build.golden/diagnostics.txt"
      cp "$out/$ws-build/effects.jsonl" "$out/$ws-build.golden/effects.jsonl"
      if [[ ! -s "$out/$ws-build.golden/diagnostics.txt" ]]; then
        fail "$ws build" "no diagnostics"
      else
        compare "$ws build" "$exp/build" "$out/$ws-build.golden"
      fi
    fi
  fi
  if wanted runconfigs && [[ -d "$state" ]]; then
    rc=0; "$GD_CLI" runconfigs "$copy" --state "$state" --normalise > "$out/$ws-runconfigs.json" || rc=$?
    # The state dir differs from a fresh one only by its path, which is normalised to $STATE/$DATA in both.
    if ((rc == 0)) && diff -u "$out/$ws-outputBase/runconfigs.json" "$out/$ws-runconfigs.json" > "$out/$ws-runconfigs.diff"; then
      pass "$ws runconfigs"
    else
      cat "$out/$ws-runconfigs.diff" >&2 || true
      fail "$ws runconfigs" "exit $rc or differs from the sync's runconfigs.json"
    fi
  fi
  if [[ "$ws" == ws-minimal ]] && wanted testparse; then
    local rec="$ROOT/fixtures/recorded/bazel-8.2.0/ws-minimal" tp="$out/$ws-testparse" t name
    rm -rf "$tp"; mkdir -p "$tp"
    for t in "$rec"/transcripts/*-test.json; do
      name="$(basename "$t" .json)"
      "$GD_CLI" testparse "$t" > "$tp/$name.txt" 2> /dev/null || { fail "$ws testparse" "$name"; continue 2; }
    done
    compare "$ws testparse" "$exp/testparse" "$tp"
  fi
  if [[ "$ws" == ws-minimal ]] && wanted u6; then
    run_u6 "$ws" "$copy" "$out"
  fi
  if [[ -n "$VERSIONS" && "$ws" == ws-minimal ]] && wanted u19; then
    run_u19 "$ws" "$out"
  fi
}

# U-6: cancel a running build (SIGKILL to the client's process group) and check what the next job sees.
run_u6() {
  local ws="$1" copy="$2" out="$3"
  log "$ws: U-6 kill/lock scenario"
  mkdir -p "$copy/slow"
  cat > "$copy/slow/BUILD.bazel" <<'EOF'
# Added by scripts/e2e.sh to the scratch copy only (U-6 scenario).
genrule(
    name = "sleepy",
    outs = ["sleepy.txt"],
    cmd = "sleep 20; date > $@",
    tags = ["no-cache", "no-remote", "manual"],
)
EOF
  bz "$copy" clean > /dev/null 2>&1 || true
  local pid_before pid_after rc t0 t1
  pid_before="$(bz "$copy" info server_pid 2> /dev/null)"
  rm -rf "$out/u6-kill" "$out/u6-next"
  rc=0; "$GD_CLI" build "$copy" //slow:sleepy --cancel-after 6000 --out "$out/u6-kill" > /dev/null || rc=$?
  t0="$(date +%s)"
  local rc2=0; "$GD_CLI" build "$copy" //lib:all --out "$out/u6-next" > /dev/null || rc2=$?
  t1="$(date +%s)"
  pid_after="$(bz "$copy" info server_pid 2> /dev/null)"
  local why=""
  ((rc == 1)) || why+="cancelled build exit $rc (expected 1); "
  grep -q '"kind":"Build","ok":false' "$out/u6-kill/effects-all.jsonl" || why+="no failed Build job after cancel; "
  ((rc2 == 0)) || why+="next build exit $rc2; "
  grep -qi 'waiting for another command' "$out/u6-next/effects-all.jsonl" || why+="no 'waiting for another command' status; "
  grep -q '"kind":"Build","ok":true' "$out/u6-next/effects-all.jsonl" || why+="next build not ok; "
  [[ -n "$pid_before" && "$pid_before" == "$pid_after" ]] || why+="server pid changed ($pid_before → $pid_after); "
  printf 'U-6: server pid %s → %s; next build waited %ss; cancelled exit %s, next exit %s\n' \
    "$pid_before" "$pid_after" "$((t1 - t0))" "$rc" "$rc2" | tee "$out/u6.txt" >&2
  rm -rf "$copy/slow"
  if [[ -z "$why" ]]; then pass "$ws u6"; else fail "$ws u6" "$why"; fi
}

# U-19: the query-only index of other versions equals the 8.2.0 one.
run_u19() {
  local ws="$1" out="$2" v
  local base="$out/$ws-query/index.json"
  [[ -f "$base" ]] || { fail "$ws u19" "run sync-query first (no $base)"; return; }
  IFS=',' read -r -a vs <<< "$VERSIONS"
  for v in "${vs[@]}"; do
    local copy="$WORK/$ws-$v"
    server_mode "$copy"
    fresh_copy "$ws" "$copy" "$v"
    export USE_BAZEL_VERSION; USE_BAZEL_VERSION="$(pinned "$copy")"
    log "$ws: U-19 quick-sync index with Bazel $v"
    local rc=0; "$GD_CLI" sync "$copy" --info-source query --out "$out/$ws-query-$v" || rc=$?
    if ((rc != 0)); then fail "$ws u19 $v" "gd-cli exit $rc"; continue; fi
    if diff -u "$base" "$out/$ws-query-$v/index.json" > "$out/$ws-query-$v.diff"; then
      pass "$ws u19 $v"
    else
      head -n 40 "$out/$ws-query-$v.diff" >&2
      fail "$ws u19 $v" "index differs from 8.2.0"
    fi
  done
}

mkdir -p "$WORK"
for ws in "${WSS[@]}"; do
  run_ws "$ws"
done

if ((CLEAN)); then
  for d in "$WORK"/ws-*; do
    [[ -d "$d" ]] || continue
    log "clean --expunge in $d"
    bz "$d" clean --expunge > /dev/null 2>&1 || true
    bz "$d" shutdown > /dev/null 2>&1 || true
    rm -rf "$d"
  done
fi

echo
echo "e2e: ${#PASSED[@]} passed, ${#FAILURES[@]} failed"
for f in "${FAILURES[@]+"${FAILURES[@]}"}"; do echo "  FAILED: $f"; done
((${#FAILURES[@]} == 0))
