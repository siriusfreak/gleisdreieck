#!/usr/bin/env bash
# Release-mode timing tests (docs/DESIGN.md §5.0, §6.1): the #[ignore]d `perf_*` tests, one thread, 3× budget
# asserted, real value printed.
#
#   scripts/perf.sh            all packages
#   scripts/perf.sh <crate>…   the named packages
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck source=/dev/null
[ -f "$ROOT/scripts/env.sh" ] && source "$ROOT/scripts/env.sh"

read -r -a FLAGS <<< "${CARGO_FLAGS:-}"
# Native test binaries need no stripping; on this machine the toolchain's rust-objcopy cannot load libLLVM.dylib and
# every release test build would warn "stripping debug info with `rust-objcopy` failed".
export CARGO_PROFILE_RELEASE_STRIP="${CARGO_PROFILE_RELEASE_STRIP:-false}"
PKGS=()
if [ $# -eq 0 ]; then
    PKGS=(--workspace)
else
    for c in "$@"; do PKGS+=(-p "$c"); done
fi
cargo test ${FLAGS[@]+"${FLAGS[@]}"} --release "${PKGS[@]}" -- --ignored --test-threads=1 --nocapture perf_
