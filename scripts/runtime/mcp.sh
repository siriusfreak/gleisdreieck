#!/usr/bin/env bash
# mcp.sh <home> --list | <tool> [json-args]: calls the IDE's MCP server of the server running for
# <home> (start.sh or host-start.sh), for the project in <home>/runtime.env.
# e.g. mcp.sh /tmp/t1/home get_project_problems; mcp.sh /tmp/t1/home gleisdreieck_bazel__bazel_targets '{"kind":"test"}'
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"
[ $# -ge 2 ] || gd_die "usage: mcp.sh <home> --list | <tool> [json-args]"
home="$1"; shift
ws="$(sed -n 's/^WORKSPACE=//p' "$home/runtime.env")"
[ -n "$ws" ] || gd_die "$home/runtime.env has no WORKSPACE (start.sh/host-start.sh not run?)"
exec node "$GD_E2E/bin/mcp.mjs" "$home" "$ws" "$@"
