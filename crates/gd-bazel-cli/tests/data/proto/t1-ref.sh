#!/usr/bin/env bash
# t1-ref.sh — WP29 Ref measurement: a full T1 index query in the `qob` lane (docs/DESIGN-v3-daemon.md §5.4.2, §5.3.6)
# with `--output=streamed_proto` vs `--output=streamed_jsonproto`, each shard's stdout decoded while Bazel streams it
# (examples/t1_sink.rs: the WP29 decoder vs the JSON path), the way the daemon's T1 reader consumes it. Store indexing
# (WP21/WP23) is not part of this number.
#
# Steps (per round and format, timed together = "T1 query + decode"):
#   1. authoritative package list: query //... --output=package --keep_going --order_output=no
#   2. shards of ≤ N packages: query --query_file=q-<n>.txt (kind(rule, set(//a:all …))) --keep_going
#      --order_output=no --consistent_labels --relative_locations --output=<fmt> --proto:output_rule_attrs=INDEX_ATTRS
#      --proto:default_values=false --noproto:rule_inputs_and_outputs --notrack_incremental_state
#      --nokeep_state_after_build, one at a time, stdout piped into t1_sink
# The qob server is started (and the first T1 run) before timing "warm" rounds; round 1 after `bazel shutdown` is cold.
#
# Usage: t1-ref.sh WORKSPACE [--rounds N] [--shard-packages N] [--formats "proto json"] [--out-json FILE]
# Env: BAZEL (default /opt/homebrew/bin/bazel), OUR (default /tmp/gd-v3-wp29/t1-our; deleted at the end),
#      SINK (default: built with `cargo build --profile daemon -p gd-bazel-cli --example t1_sink`).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../../../.." && pwd)"
WS="${1:?usage: t1-ref.sh WORKSPACE [--rounds N] [--shard-packages N] [--formats F] [--out-json FILE]}"
shift
ROUNDS=3
PER_SHARD=3000
FORMATS="proto json"
OUT_JSON=""
while (($#)); do
  case "$1" in
    --rounds) ROUNDS=$2; shift 2 ;;
    --shard-packages) PER_SHARD=$2; shift 2 ;;
    --formats) FORMATS=$2; shift 2 ;;
    --out-json) OUT_JSON=$2; shift 2 ;;
    *) echo "t1-ref.sh: unknown option $1" >&2; exit 2 ;;
  esac
done
BAZEL="${BAZEL:-/opt/homebrew/bin/bazel}"
OUR="${OUR:-/tmp/gd-v3-wp29/t1-our}"
QOB="$OUR/qob"
WORK="$OUR/work"
INDEX_ATTRS="name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,importpath,embed,generator_name,generator_function,data,outs,out"
if [ -z "${SINK:-}" ]; then
  # shellcheck source=/dev/null
  source "$ROOT/scripts/env.sh"
  CARGO_PROFILE_DAEMON_STRIP=false cargo build -q --profile daemon -p gd-bazel-cli --example t1_sink
  SINK="${CARGO_TARGET_DIR:-$ROOT/target}/daemon/examples/t1_sink"
fi
mkdir -p "$WORK"
STARTUP=(--output_user_root="$OUR" --nohome_rc --nosystem_rc --output_base="$QOB" --host_jvm_args=-Xmx8g
  --max_idle_secs=900)
bz() { (cd "$WS" && "$BAZEL" "${STARTUP[@]}" "$@"); }
now() { python3 -I -c 'import time; print(time.monotonic())'; }
log() { printf '== %s\n' "$*" >&2; }

log "starting the qob server (excluded, U-41)"
bz version >/dev/null 2>&1
log "package list"
t0=$(now)
bz query //... --output=package --keep_going --order_output=no --notrack_incremental_state \
  --nokeep_state_after_build >"$WORK/packages.txt" 2>"$WORK/err.txt" || [ $? -eq 3 ]
t1=$(now)
NPKG=$(wc -l <"$WORK/packages.txt" | tr -d ' ')
log "$NPKG packages ($(python3 -I -c "print(round($t1-$t0,2))") s)"
rm -f "$WORK"/q-*.txt
split -l "$PER_SHARD" "$WORK/packages.txt" "$WORK/pk-"
n=0
for f in "$WORK"/pk-*; do
  printf 'kind(rule, set(%s))\n' "$(sed 's|^\(.*\)$|//\1:all|' "$f" | tr '\n' ' ')" >"$WORK/q-$n.txt"
  rm -f "$f"
  n=$((n + 1))
done
NSHARDS=$n
log "$NSHARDS shards of ≤ $PER_SHARD packages"

results=()
run_t1() { # fmt round label
  local fmt=$1 round=$2 label=$3 out bazel_fmt
  if [ "$fmt" = proto ]; then bazel_fmt=streamed_proto; else bazel_fmt=streamed_jsonproto; fi
  local start end
  start=$(now)
  bz query //... --output=package --keep_going --order_output=no --notrack_incremental_state \
    --nokeep_state_after_build >/dev/null 2>&1 || true
  : >"$WORK/stats-$fmt-$round.ndjson"
  for ((i = 0; i < NSHARDS; i++)); do
    set +e
    bz query --query_file="$WORK/q-$i.txt" --keep_going --order_output=no --consistent_labels --relative_locations \
      --output=$bazel_fmt "--proto:output_rule_attrs=$INDEX_ATTRS" --proto:default_values=false \
      --noproto:rule_inputs_and_outputs --notrack_incremental_state --nokeep_state_after_build 2>>"$WORK/err.txt" |
      "$SINK" "$fmt" >>"$WORK/stats-$fmt-$round.ndjson"
    set -e
  done
  end=$(now)
  out=$(python3 -I - "$WORK/stats-$fmt-$round.ndjson" "$start" "$end" "$fmt" "$label" "$round" <<'EOF'
import json, sys
rows = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
s = lambda k: sum(r[k] for r in rows)
wall = float(sys.argv[3]) - float(sys.argv[2])
print(json.dumps({"format": sys.argv[4], "run": sys.argv[5], "round": int(sys.argv[6]), "wall_s": round(wall, 2),
                  "shards": len(rows), "bytes": s("bytes"), "targets": s("targets"), "invalid": s("invalid"),
                  "too_large": s("too_large"), "decode_s": round(s("decode_ms") / 1e3, 2),
                  "decode_mb_per_s": round(s("bytes") / 1e6 / max(s("decode_ms") / 1e3, 1e-9))}))
EOF
  )
  echo "$out"
  results+=("$out")
}

for ((r = 1; r <= ROUNDS; r++)); do
  for fmt in $FORMATS; do
    if [ "$r" -eq 1 ]; then
      bz shutdown >/dev/null 2>&1 || true
      bz version >/dev/null 2>&1
      run_t1 "$fmt" "$r" cold
    else
      run_t1 "$fmt" "$r" warm
    fi
  done
done
if [ -n "$OUT_JSON" ]; then printf '%s\n' "${results[@]}" >"$OUT_JSON"; fi
bz shutdown >/dev/null 2>&1 || true
chmod -R u+w "$OUR" 2>/dev/null || true
rm -rf "$OUR"
