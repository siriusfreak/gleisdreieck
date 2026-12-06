#!/usr/bin/env bash
# stop.sh <home>: stops what start.sh / host-start.sh started for <home> (SIGTERM, then SIGKILL after 10 s)
# and the Bazel server of its workspace copy (every copy has its own output base under
# /private/var/tmp/_bazel_$USER; GD_KEEP_BAZEL=1 keeps it).
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"
[ $# -eq 1 ] || gd_die "usage: stop.sh <home>"
home="$1"
stopped=0
for f in server.pid host.pid; do
    [ -f "$home/$f" ] || continue
    pid="$(cat "$home/$f")"
    if kill -0 "$pid" 2>/dev/null; then
        kill -TERM "$pid" 2>/dev/null || true
        for ((i = 0; i < 40; i++)); do kill -0 "$pid" 2>/dev/null || break; sleep 0.25; done
        kill -0 "$pid" 2>/dev/null && kill -KILL "$pid" 2>/dev/null || true
        stopped=$((stopped + 1))
    fi
    rm -f "$home/$f"
done
ws="$(sed -n 's/^WORKSPACE=//p' "$home/runtime.env" 2>/dev/null || true)"
if [ "${GD_KEEP_BAZEL:-0}" != 1 ] && [ -n "$ws" ] && [ -d "$ws" ] && { [ -e "$ws/bazel-out" ] || [ -d "$ws/.bazelbsp" ]; }; then
    (cd "$ws" && bazel shutdown >/dev/null 2>&1) || true
fi
echo "stopped $stopped process(es) of $home"
