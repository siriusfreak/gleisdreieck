#!/usr/bin/env bash
# Release wasm build of the plugin crate → plugin/dist/plugin.wasm, with a size report (docs/DESIGN.md §6.4).
# Budget: ≤ 12 MiB (builtins data dominates). Extra cargo flags via CARGO_FLAGS (e.g. CARGO_FLAGS=--offline).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=/dev/null
[ -f "$ROOT/scripts/env.sh" ] && source "$ROOT/scripts/env.sh"

BUDGET=$((12 * 1024 * 1024))
read -r -a FLAGS <<< "${CARGO_FLAGS:-}"

cargo build ${FLAGS[@]+"${FLAGS[@]}"} -p gleisdreieck --release --target wasm32-wasip2

TARGET_DIR="${CARGO_TARGET_DIR:-}"
if [ -z "$TARGET_DIR" ]; then
    TARGET_DIR="$(cargo metadata ${FLAGS[@]+"${FLAGS[@]}"} --no-deps --format-version 1 | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
fi
WASM="$TARGET_DIR/wasm32-wasip2/release/gleisdreieck.wasm"
[ -f "$WASM" ] || { echo "build-plugin.sh: $WASM not found" >&2; exit 1; }

mkdir -p plugin/dist
cp "$WASM" plugin/dist/plugin.wasm
SIZE=$(wc -c < plugin/dist/plugin.wasm | tr -d ' ')
awk -v s="$SIZE" -v b=$((BUDGET / 1048576)) 'BEGIN { printf "plugin/dist/plugin.wasm: %d bytes (%.2f MiB of %d MiB budget)\n", s, s / 1048576, b }'
if [ "$SIZE" -gt "$BUDGET" ]; then
    echo "build-plugin.sh: plugin.wasm exceeds the 12 MiB budget" >&2
    exit 1
fi
