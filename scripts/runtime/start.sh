#!/usr/bin/env bash
# start.sh <workspace> <port> <home>: the real OpenIDEA nightly in WEB mode, headless, for Playwright.
#
#   openidea-server --web --host 127.0.0.1 --port <port> --home <home> --web-dir <nightly dist>
#                   --project <workspace> --token <GD_WEB_TOKEN, default gd-<port>>
#
# then registers the plugin's languages (plugin_sync_languages) so BUILD.bazel opens as Starlark.
# NOTE: web mode of v0.1.58-nightly.20261205 starts NO code-plugin host (plugin_list is stubbed to
# []): the plugin's wasm never runs here. Plugin behaviour → host-start.sh (stdio host). See
# docs/runtime-harness.md.
#
# Leaves <home>/runtime.env (URL, TOKEN, PORT, PID, WORKSPACE, MCP_DISCOVERY), <home>/server.log,
# <home>/server.pid. Prints the URL with the token. Env: GD_WEB_TOKEN, GD_NO_LANGUAGES=1,
# OPENIDEA_LOG (default info), GD_PLUGIN_DIR.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"
[ $# -eq 3 ] || gd_die "usage: start.sh <workspace> <port> <home>"
ws="$(gd_abs "$1")"; port="$2"; mkdir -p "$3"; home="$(gd_abs "$3")"
[ -x "$OPENIDEA_SERVER" ] || gd_die "$OPENIDEA_SERVER missing: run scripts/runtime/setup.sh"
[ -f "$OPENIDEA_WEB_DIR/index.html" ] || gd_die "$OPENIDEA_WEB_DIR/index.html missing: run scripts/runtime/setup.sh"
if [ -f "$home/server.pid" ] && kill -0 "$(cat "$home/server.pid")" 2>/dev/null; then
    gd_die "a server of $home is running (pid $(cat "$home/server.pid")): scripts/runtime/stop.sh $home"
fi
gd_check_port_free "$port"
gd_write_settings "$home"
token="${GD_WEB_TOKEN:-gd-$port}"

: > "$home/server.log"
OPENIDEA_LOG="${OPENIDEA_LOG:-info}" nohup "$OPENIDEA_SERVER" --web --host 127.0.0.1 --port "$port" --home "$home" \
    --web-dir "$OPENIDEA_WEB_DIR" --project "$ws" --token "$token" >>"$home/server.log" 2>&1 </dev/null &
pid=$!
echo "$pid" > "$home/server.pid"
url="http://127.0.0.1:$port/"
if ! gd_wait_http "${url}api/health" 60 "$pid"; then
    tail -20 "$home/server.log" >&2
    gd_die "server did not become ready (log: $home/server.log)"
fi
cat > "$home/runtime.env" <<ENV
MODE=web
URL=$url
TOKEN=$token
PORT=$port
PID=$pid
WORKSPACE=$ws
HOME_DIR=$home
LOG=$home/server.log
MCP_DISCOVERY=$home/data/mcp/server.json
ENV
if [ "${GD_NO_LANGUAGES:-0}" != 1 ]; then
    gd_require_node_modules
    node "$GD_E2E/bin/web-sync-languages.mjs" "$url" "$token" "$GD_PLUGIN_DIR" "$ws" >"$home/languages.json" ||
        { cat "$home/languages.json" >&2; gd_die "plugin_sync_languages failed"; }
fi
echo "${url}?token=$token"
