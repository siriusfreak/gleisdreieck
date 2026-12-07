#!/usr/bin/env bash
# Definition-of-done checks (docs/DESIGN.md §5.0, §6.1; v3: docs/DESIGN-v3-daemon.md §10.1, §12).
#
#   scripts/check.sh [--all]     whole workspace: v3 policy greps, fmt, clippy native (all targets), clippy
#                                wasm32-wasip2 (every crate except the native-only ones), tests, xtask check-third-party
#   scripts/check.sh <crate>…    the same for the named packages (fmt and the policy greps are always workspace-wide
#                                and cheap)
#
# v3 policy greps (D14, §10.1; no Rust lint covers them):
#   - no TCP/UDP/WebSocket in the daemon, its protocol, store, launcher, tools and the plugin (the daemon transport is
#     a Unix domain socket only; never TCP, no loopback WebSocket, no other listener). `std::net::Shutdown` is
#     allowed: `UnixStream::shutdown` takes it; any other `std::net::` path is not;
#   - `unsafe` only in crates/gd-daemon/src/sys/ and tools/gd-launcher/src/sys.rs (test-only allocators under
#     tests/ are exempt).
#
# Extra cargo flags can be passed through CARGO_FLAGS (e.g. CARGO_FLAGS=--offline).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=/dev/null
[ -f "$ROOT/scripts/env.sh" ] && source "$ROOT/scripts/env.sh"

# Never linked into the wasm (each starts with `compile_error!("native only")` or is a host tool).
NATIVE_ONLY=(gd-cli xtask gd-hostio-std gd-store gd-daemon gd-launcher fake-bazel daemon-e2e)
read -r -a FLAGS <<< "${CARGO_FLAGS:-}"

step() { printf '\n==> %s\n' "$*"; }
is_native_only() { local c; for c in "${NATIVE_ONLY[@]}"; do [ "$c" = "$1" ] && return 0; done; return 1; }

# v3 policy greps (see the header). Prints offending lines and fails.
policy() {
    local bad=0 hits
    local tcp_dirs=() d
    for d in crates/gd-daemon crates/gd-proto crates/gd-store crates/gd-hostio-std tools/gd-launcher tools/fake-bazel \
        tools/daemon-e2e plugin/src; do
        [ -d "$d" ] && tcp_dirs+=("$d")
    done
    if [ ${#tcp_dirs[@]} -gt 0 ]; then
        hits=$(grep -rnE --include='*.rs' \
            'TcpStream|TcpListener|UdpSocket|std::net::([^S]|S[^h]|Sh[^u]|$)|ToSocketAddrs|[Ww]eb[Ss]ocket|host::net_' \
            "${tcp_dirs[@]}" \
            | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' || true)
        if [ -n "$hits" ]; then
            printf 'check.sh: TCP/WebSocket use is forbidden in the daemon and the plugin (D14):\n%s\n' "$hits"
            bad=1
        fi
    fi
    hits=$(grep -rnE --include='*.rs' '(^|[^_[:alnum:]])unsafe[[:space:]]*(\{|fn|impl|extern|trait)' \
        crates/*/src tools/*/src plugin/src 2>/dev/null \
        | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' \
        | grep -vE '^(crates/gd-daemon/src/sys/|tools/gd-launcher/src/sys\.rs:)' || true)
    if [ -n "$hits" ]; then
        printf 'check.sh: %s outside crates/gd-daemon/src/sys/ and tools/gd-launcher/src/sys.rs:\n%s\n' "\`unsafe\`" "$hits"
        bad=1
    fi
    return $bad
}

WASM_EXCLUDES=()
for c in "${NATIVE_ONLY[@]}"; do WASM_EXCLUDES+=(--exclude "$c"); done

step "v3 policy greps (no TCP, unsafe only in sys/)"
policy

if [ $# -eq 0 ] || [ "$1" = "--all" ]; then
    step "cargo fmt --check"
    cargo fmt --all --check
    step "cargo clippy (native, all targets)"
    cargo clippy ${FLAGS[@]+"${FLAGS[@]}"} --workspace --all-targets -- -D warnings
    step "cargo clippy (wasm32-wasip2)"
    cargo clippy ${FLAGS[@]+"${FLAGS[@]}"} --workspace "${WASM_EXCLUDES[@]}" --target wasm32-wasip2 -- -D warnings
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
    # Only the named packages: another package's unformatted work in progress must not fail this package's check.
    step "cargo fmt --check: $*"
    cargo fmt "${PKGS[@]}" --check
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
