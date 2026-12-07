# shellcheck shell=bash
# Source this: puts the pinned Rust toolchain on PATH (the ~/.cargo/bin rustup proxies on this machine are broken).
export PATH="$HOME/.rustup/toolchains/1.100.0-aarch64-apple-darwin/bin:$PATH"
export CARGO_NET_GIT_FETCH_WITH_CLI=false
