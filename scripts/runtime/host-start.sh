#!/usr/bin/env bash
# host-start.sh <workspace> <port> <home> [grants]: the REAL plugin host of the OpenIDEA nightly
# (`openidea-server --stdio`, the server desktop windows use for remote projects) with our plugin
# installed, driven by tools/runtime-e2e/bin/host-daemon.mjs, which answers a JSON API on
# 127.0.0.1:<port> (host-call.sh). This is where the plugin's wasm actually runs headlessly.
#
# [grants]: all (default: required + every optional capability of plugin.toml), required, none, or
# a comma list (added to the required ones). Build the plugin first: scripts/build-plugin.sh.
# Leaves <home>/runtime.env, <home>/host.pid, <home>/server.log (server stderr = plugin logs),
# <home>/host.log (daemon). MCP is on (<home>/data/mcp/server.json). Stop: stop.sh <home>.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"
[ $# -ge 3 ] && [ $# -le 4 ] || gd_die "usage: host-start.sh <workspace> <port> <home> [grants]"
ws="$(gd_abs "$1")"; port="$2"; mkdir -p "$3"; home="$(gd_abs "$3")"; grants="${4:-all}"
[ -x "$OPENIDEA_SERVER" ] || gd_die "$OPENIDEA_SERVER missing: run scripts/runtime/setup.sh"
[ -f "$GD_PLUGIN_DIR/dist/plugin.wasm" ] || gd_die "$GD_PLUGIN_DIR/dist/plugin.wasm missing: run scripts/build-plugin.sh"
gd_require_node_modules
if [ -f "$home/host.pid" ] && kill -0 "$(cat "$home/host.pid")" 2>/dev/null; then
    gd_die "a host of $home is running (pid $(cat "$home/host.pid")): scripts/runtime/stop.sh $home"
fi
gd_check_port_free "$port"
gd_write_settings "$home"
: > "$home/server.log"
: > "$home/host.log"
OPENIDEA_LOG="${OPENIDEA_LOG:-info}" nohup node "$GD_E2E/bin/host-daemon.mjs" --workspace "$ws" --port "$port" --home "$home" \
    --plugin "$GD_PLUGIN_DIR" --server "$OPENIDEA_SERVER" --grants "$grants" >>"$home/host.log" 2>&1 </dev/null &
pid=$!
echo "$pid" > "$home/host.pid"
if ! gd_wait_http "http://127.0.0.1:$port/health" 90 "$pid"; then
    cat "$home/host.log" >&2
    gd_die "host did not become ready (logs: $home/host.log, $home/server.log)"
fi
cat > "$home/runtime.env" <<ENV
MODE=host
URL=http://127.0.0.1:$port/
PORT=$port
PID=$pid
WORKSPACE=$ws
HOME_DIR=$home
LOG=$home/server.log
MCP_DISCOVERY=$home/data/mcp/server.json
ENV
curl -fsS "http://127.0.0.1:$port/health"
echo
