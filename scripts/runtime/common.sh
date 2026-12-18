# shellcheck shell=bash
# Sourced by scripts/runtime/*.sh. Paths of the runtime harness (docs/runtime-harness.md).
GD_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# The OpenIDEA release the harness runs (0.2.0 needs plugin API 1.24: OpenIDEA 0.1.61, rpc protocol 5).
GD_NIGHTLY_TAG="${GD_NIGHTLY_TAG:-v0.1.61}"
GD_NIGHTLY_DIR="${GD_NIGHTLY_DIR:-$HOME/Downloads/openidea-server-0.1.61}"
# The stdio rpc protocol of that server (`ide_host::rpc::PROTOCOL_VERSION`; 4 for the 0.1.58 nightly).
export GD_RPC_PROTOCOL="${GD_RPC_PROTOCOL:-5}"
# The official release binary, gunzipped by setup.sh.
OPENIDEA_SERVER="${OPENIDEA_SERVER:-$GD_NIGHTLY_DIR/openidea-server}"
# The frontend of the same tag (web mode serves it), built by setup.sh.
GD_FRONTEND_SRC="${GD_FRONTEND_SRC:-$GD_ROOT/_ref/openidea-0.1.61}"
OPENIDEA_WEB_DIR="${OPENIDEA_WEB_DIR:-$GD_FRONTEND_SRC/dist}"
GD_E2E="$GD_ROOT/tools/runtime-e2e"
GD_PLUGIN_DIR="${GD_PLUGIN_DIR:-$GD_ROOT/plugin}"
GD_SHOTS="${GD_SHOTS:-$GD_ROOT/target/runtime-shots}"
# bazel/bazelisk/buildifier must be on PATH for `process:` grants to pin a program.
case ":$PATH:" in *:/opt/homebrew/bin:*) ;; *) PATH="/opt/homebrew/bin:$PATH" ;; esac
export PATH

gd_die() { echo "$(basename "$0"): $*" >&2; exit 1; }

gd_abs() { (cd "$1" 2>/dev/null && pwd -P) || gd_die "no such directory: $1"; }

# Waits until `curl $1` answers 200 (max $2 seconds); fails early when pid $3 exits.
gd_wait_http() {
    local url="$1" secs="${2:-60}" pid="${3:-}" i
    for ((i = 0; i < secs * 4; i++)); do
        if curl -fsS -o /dev/null --max-time 2 "$url" 2>/dev/null; then return 0; fi
        if [ -n "$pid" ] && ! kill -0 "$pid" 2>/dev/null; then return 2; fi
        sleep 0.25
    done
    return 1
}

gd_check_port_free() {
    if lsof -nP -iTCP:"$1" -sTCP:LISTEN >/dev/null 2>&1; then gd_die "port $1 is already in use"; fi
}

gd_require_node_modules() {
    [ -d "$GD_E2E/node_modules/playwright" ] && [ -d "$GD_E2E/node_modules/smol-toml" ] ||
        gd_die "tools/runtime-e2e has no node_modules: run scripts/runtime/setup.sh"
}

# <home>/config/settings.toml: the built-in MCP server on a free port (each tester its own; the
# port lands in <home>/data/mcp/server.json) without confirmation prompts. Kept if present.
gd_write_settings() {
    local home="$1"
    mkdir -p "$home/config" "$home/data"
    [ -f "$home/config/settings.toml" ] && return 0
    cat > "$home/config/settings.toml" <<'TOML'
# Written by gleisdreieck scripts/runtime (docs/runtime-harness.md).
[mcpServer]
enabled = true
address = "127.0.0.1"
fixedPort = false
fixedToken = false
runWithoutConfirmation = true
TOML
}
