#!/usr/bin/env bash
# window-start.sh <workspace> <port> <home> [grants]: like scripts/runtime/host-start.sh, but the daemon also plays
# the window's Run feature (window-daemon.mjs). Stop with scripts/runtime/stop.sh <home>.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)/scripts/runtime/common.sh"
[ $# -ge 3 ] || gd_die "usage: window-start.sh <workspace> <port> <home> [grants]"
ws="$(gd_abs "$1")"; port="$2"; mkdir -p "$3"; home="$(gd_abs "$3")"; grants="${4:-all}"
gd_check_port_free "$port"
gd_write_settings "$home"
: > "$home/server.log"; : > "$home/host.log"
OPENIDEA_LOG="${OPENIDEA_LOG:-info}" nohup node "$GD_E2E/tests/m2-run/window-daemon.mjs" --workspace "$ws" --port "$port" --home "$home" \
    --plugin "$GD_PLUGIN_DIR" --server "$OPENIDEA_SERVER" --grants "$grants" >>"$home/host.log" 2>&1 </dev/null &
pid=$!
echo "$pid" > "$home/host.pid"
gd_wait_http "http://127.0.0.1:$port/health" 90 "$pid" || { cat "$home/host.log" >&2; gd_die "not ready"; }
printf 'MODE=host\nURL=http://127.0.0.1:%s/\nPORT=%s\nPID=%s\nWORKSPACE=%s\nHOME_DIR=%s\nLOG=%s/server.log\n' "$port" "$port" "$pid" "$ws" "$home" "$home" > "$home/runtime.env"
curl -fsS "http://127.0.0.1:$port/health"; echo
