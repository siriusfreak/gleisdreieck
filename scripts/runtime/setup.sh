#!/usr/bin/env bash
# setup.sh: one-time, idempotent preparation of the runtime harness (docs/runtime-harness.md):
#   1. openidea-server: gunzip the official v0.1.58-nightly.20261205 macOS arm64 asset next to it,
#      chmod +x, drop the quarantine attribute;
#   2. frontend for web mode: git worktree _ref/openidea-nightly at the tag, `pnpm install
#      --frozen-lockfile && pnpm build` there (frontend only, no Rust) unless dist/index.html exists;
#   3. tools/runtime-e2e: npm ci + Playwright's Chromium (headless shell).
# Env: GD_REBUILD_FRONTEND=1 forces step 2's build.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

if [ ! -x "$OPENIDEA_SERVER" ]; then
    gz="$GD_NIGHTLY_DIR/openidea-server-macos-aarch64.gz"
    [ -f "$gz" ] || gd_die "$gz missing (download the release asset of $GD_NIGHTLY_TAG)"
    if [ -f "$gz.sha256" ]; then
        (cd "$GD_NIGHTLY_DIR" && shasum -a 256 -c "$(basename "$gz").sha256") || gd_die "checksum mismatch"
    fi
    gunzip -c "$gz" > "$OPENIDEA_SERVER.tmp"
    chmod +x "$OPENIDEA_SERVER.tmp"
    mv "$OPENIDEA_SERVER.tmp" "$OPENIDEA_SERVER"
fi
xattr -d com.apple.quarantine "$OPENIDEA_SERVER" 2>/dev/null || true
"$OPENIDEA_SERVER" --version

if [ ! -d "$GD_FRONTEND_SRC" ]; then
    GIT_CONFIG_GLOBAL=/dev/null git -C "$GD_ROOT/_ref/openidea" worktree add "$GD_FRONTEND_SRC" "$GD_NIGHTLY_TAG"
fi
[ "$(git -C "$GD_FRONTEND_SRC" describe --tags)" = "$GD_NIGHTLY_TAG" ] || gd_die "$GD_FRONTEND_SRC is not at $GD_NIGHTLY_TAG"
if [ "${GD_REBUILD_FRONTEND:-0}" = 1 ] || [ ! -f "$OPENIDEA_WEB_DIR/index.html" ]; then
    # mise.toml pins node 22 / pnpm 11; the build works with the node on PATH too.
    (cd "$GD_FRONTEND_SRC" && (command -v pnpm >/dev/null && pnpm --version >/dev/null 2>&1 || corepack enable) &&
        pnpm install --frozen-lockfile && pnpm build)
fi
echo "frontend: $OPENIDEA_WEB_DIR"

(cd "$GD_E2E" && npm ci --no-audit --no-fund && npx playwright install chromium)
echo "setup done"
