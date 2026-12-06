#!/usr/bin/env bash
# Definition-of-done checks (docs/DESIGN.md §5.0, §6.1).
#
#   scripts/check.sh [--all]     whole workspace: fmt, clippy native (all targets), clippy wasm32-wasip2 (all crates
#                                linked into the wasm), tests, xtask check-third-party
#   scripts/check.sh <crate>…    the same for the named packages (fmt is always workspace-wide and cheap)
#
# Extra cargo flags can be passed through CARGO_FLAGS (e.g. CARGO_FLAGS=--offline).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=/dev/null
[ -f "$ROOT/scripts/env.sh" ] && source "$ROOT/scripts/env.sh"

NATIVE_ONLY=(gd-cli xtask)
FLAGS=(${CARGO_FLAGS:-})

step() { printf '\n==> %s\n' "$*"; }
is_native_only() { local c; for c in "${NATIVE_ONLY[@]}"; do [ "$c" = "$1" ] && return 0; done; return 1; }

if [ $# -eq 0 ] || [ "$1" = "--all" ]; then
    step "cargo fmt --check"
    cargo fmt --all --check
    step "cargo clippy (native, all targets)"
    cargo clippy ${FLAGS[@]+"${FLAGS[@]}"} --workspace --all-targets -- -D warnings
    step "cargo clippy (wasm32-wasip2)"
    cargo clippy ${FLAGS[@]+"${FLAGS[@]}"} --workspace --exclude gd-cli --exclude xtask --target wasm32-wasip2 -- -D warnings
    step "cargo test"
    cargo test ${FLAGS[@]+"${FLAGS[@]}"} --workspace
    step "xtask check-third-party"
    cargo run ${FLAGS[@]+"${FLAGS[@]}"} -q -p xtask -- check-third-party
else
    PKGS=()
    WASM_PKGS=()
    for c in "$@"; do
        PKGS+=(-p "$c")
        is_native_only "$c" || WASM_PKGS+=(-p "$c")
    done
    step "cargo fmt --check"
    cargo fmt --all --check
    step "cargo clippy (native, all targets): $*"
    cargo clippy ${FLAGS[@]+"${FLAGS[@]}"} "${PKGS[@]}" --all-targets -- -D warnings
    if [ ${#WASM_PKGS[@]} -gt 0 ]; then
        step "cargo clippy (wasm32-wasip2)"
        cargo clippy ${FLAGS[@]+"${FLAGS[@]}"} "${WASM_PKGS[@]}" --target wasm32-wasip2 -- -D warnings
    fi
    step "cargo test: $*"
    cargo test ${FLAGS[@]+"${FLAGS[@]}"} "${PKGS[@]}"
fi
printf '\ncheck.sh: OK\n'
