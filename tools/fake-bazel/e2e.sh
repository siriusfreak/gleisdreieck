#!/usr/bin/env bash
# tools/fake-bazel/e2e.sh — the v2.1 gd-cli e2e (scripts/e2e.sh, unchanged) against fake-bazel instead of real Bazel
# (docs/DESIGN-v3-daemon.md §12.1 WP27b acceptance: "the v2.1 gd-cli e2e scenarios pass against it where they do not
# need real compilation").
#
# Builds gd-cli and fake-bazel, then runs scripts/e2e.sh once per workspace with BAZEL=<fake bazel> and
# FAKE_BAZEL_SCENARIO=tools/fake-bazel/scenarios/e2e-<ws>.json:
#   ws-minimal:   sync-outputBase, sync-query, build, runconfigs, testparse, u6, u19 (--versions 7.5.0,9.3.3)
#   ws-multilang: sync-outputBase, sync-query, build, runconfigs
# Every Bazel command is replayed from fixtures/recorded/** or emulated (U-6 lock/kill); nothing is compiled.
#
# Path-dependent goldens: meta.json `written` holds fnv1a64 hashes of the generated model files with their absolute
# paths (output base, workspace copy), so they only match a run at the recording's paths (/tmp/gd-e2e/e2e,
# /tmp/gd-e2e-bazel), which belong to the real-Bazel e2e. This script runs in its own scratch dir and, when the only
# differences of a sync scenario are such hashes, recomputes them from the normalised file contents with the
# recording's paths substituted; equal hashes count as a pass ("PASS (paths)").
#
# Usage: tools/fake-bazel/e2e.sh [minimal|multilang|all] [--work DIR] [--keep]
# Env: CARGO_TARGET_DIR, CARGO_FLAGS (default --offline --locked).
# Exit: 0 all passed, 1 a scenario failed, 2 usage.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
WORK="${TMPDIR:-/tmp}/fake-bazel-e2e"
KEEP=0
WSS=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    minimal) WSS+=(ws-minimal) ;;
    multilang) WSS+=(ws-multilang) ;;
    all) WSS+=(ws-minimal ws-multilang) ;;
    --work) WORK="${2:?}"; shift ;;
    --keep) KEEP=1 ;;
    -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
    *) echo "e2e.sh: unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
[[ ${#WSS[@]} -gt 0 ]] || WSS=(ws-minimal ws-multilang)

# shellcheck source=/dev/null
[[ -f "$ROOT/scripts/env.sh" ]] && source "$ROOT/scripts/env.sh"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
# shellcheck disable=SC2086 # CARGO_FLAGS is a word list
(cd "$ROOT" && cargo build ${CARGO_FLAGS:---offline --locked} -q -p gd-cli -p fake-bazel)
FAKE="$TARGET_DIR/debug/bazel"
[[ -x "$FAKE" ]] || { echo "e2e.sh: fake-bazel not built: $FAKE" >&2; exit 2; }

# verify_written WS SCENARIO: the diff of out/<ws>-<s>.golden touches only meta.json `written` hashes, and each
# expected hash equals fnv1a64 of the normalised file with the recording's paths substituted.
verify_written() {
  local ws="$1" s="$2" out="$WORK/$1/out"
  python3 -I - "$ROOT/fixtures/$ws/expected/$s" "$out/$ws-$s.golden" "$ws" <<'PY'
import json, os, subprocess, sys
exp_dir, act_dir, ws = sys.argv[1:4]
def fnv(b):
    h = 0xcbf29ce484222325
    for x in b:
        h = ((h ^ x) * 0x100000001b3) & 0xffffffffffffffff
    return "%016x" % h
diff = subprocess.run(["diff", "-r", exp_dir, act_dir], capture_output=True, text=True).stdout
changed = [l for l in diff.splitlines() if l.startswith(("<", ">"))]
if not changed or any('"' not in l or not l.split('"')[1] in json.load(open(os.path.join(exp_dir, "meta.json")))["written"] for l in changed) \
        or any(l.startswith("diff ") and "meta.json" not in l for l in diff.splitlines()) or "Only in" in diff:
    sys.exit(1)
ws_path = "/private/tmp/gd-e2e/e2e/" + ws
ob = "/private/tmp/gd-e2e-bazel/" + __import__("hashlib").md5(ws_path.encode()).hexdigest()
exp = json.load(open(os.path.join(exp_dir, "meta.json")))["written"]
act = json.load(open(os.path.join(act_dir, "meta.json")))["written"]
for rel, h in exp.items():
    if act.get(rel) == h:
        continue
    text = open(os.path.join(act_dir, "files", rel + ".golden")).read()
    text = text.replace("$EXEC_ROOT", ob + "/execroot/_main").replace("$OUTPUT_BASE", ob).replace("$WORKSPACE", ws_path)
    if fnv(text.encode()) != h:
        print("hash of %s differs beyond paths" % rel, file=sys.stderr)
        sys.exit(1)
PY
}

rm -rf "$WORK"
mkdir -p "$WORK"
rc=0
for ws in "${WSS[@]}"; do
  args=("${ws#ws-}" --no-cargo --force-disk --work "$WORK/$ws")
  if [[ "$ws" == ws-minimal ]]; then
    args+=(--versions "7.5.0,9.3.3")
  else
    args+=(--only "sync-outputBase,sync-query,build,runconfigs")
  fi
  echo "== fake-bazel e2e: $ws" >&2
  log="$WORK/$ws-e2e.log"
  BAZEL="$FAKE" \
    FAKE_BAZEL_SCENARIO="$ROOT/tools/fake-bazel/scenarios/e2e-$ws.json" \
    FAKE_BAZEL_LOG="$WORK/$ws-invocations.jsonl" \
    GD_OUTPUT_USER_ROOT="$WORK/our" \
    CARGO_TARGET_DIR="$TARGET_DIR" \
    "$ROOT/scripts/e2e.sh" "${args[@]}" 2>&1 | tee "$log" >&2 || true
  while IFS= read -r line; do
    name="${line#  FAILED: "$ws" }"
    if [[ "$name" == sync-* ]] && verify_written "$ws" "${name#sync-}"; then
      echo "== PASS (paths) $ws $name: only meta.json hashes of path-bearing files differ; equal with the recording's paths" >&2
    else
      echo "== FAIL $ws $name" >&2
      rc=1
    fi
  done < <(grep "^  FAILED: " "$log" || true)
  grep -q "^e2e: " "$log" || { echo "== FAIL $ws: scripts/e2e.sh did not finish" >&2; rc=1; }
done
echo "fake-bazel e2e: $([[ $rc == 0 ]] && echo PASS || echo FAIL)" >&2
if ((KEEP == 0 && rc == 0)); then rm -rf "$WORK"; fi
exit $rc
