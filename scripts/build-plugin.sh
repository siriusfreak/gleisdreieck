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

# No build-machine path may end up in the published package (panic locations of dependencies embed their source paths):
# remap the cargo home, the home directory and this checkout, like scripts/release-daemon.sh. Later prefixes win.
if [ -z "${CARGO_ENCODED_RUSTFLAGS:-}" ] && [ -z "${RUSTFLAGS:-}" ]; then
    RF="--remap-path-prefix=$HOME=/home"
    RF="$RF"$'\x1f'"--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
    RF="$RF"$'\x1f'"--remap-path-prefix=$ROOT=/gleisdreieck"
    export CARGO_ENCODED_RUSTFLAGS="$RF"
fi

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
for P in "$HOME/" "$ROOT/"; do
    if LC_ALL=C grep -a -F -q -- "$P" plugin/dist/plugin.wasm; then
        echo "build-plugin.sh: plugin.wasm embeds the build path $P (set no RUSTFLAGS, or remap it)" >&2
        exit 1
    fi
done
if [ "$SIZE" -gt "$BUDGET" ]; then
    echo "build-plugin.sh: plugin.wasm exceeds the 12 MiB budget" >&2
    exit 1
fi
