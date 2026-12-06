#!/usr/bin/env bash
# Push to GitHub with the gh CLI's token (bypasses the machine's global https->ssh rewrite and ~/.netrc credentials).
set -euo pipefail
AUTH=$(printf 'x-access-token:%s' "$(gh auth token)" | base64)
GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null git -c credential.helper= -c http.extraHeader="Authorization: Basic $AUTH" \
  push https://github.com/siriusfreak/gleisdreieck.git "${@:-main}"
