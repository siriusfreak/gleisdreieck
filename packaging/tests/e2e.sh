#!/usr/bin/env bash
# shellcheck disable=SC2016  # $… inside single quotes is literal on purpose (inner scripts, bash -c strings)
# packaging/tests/e2e.sh — end-to-end acceptance of the distribution (docs/DESIGN-v3-daemon.md §12.1 WP28, §16.6).
#
#   packaging/tests/e2e.sh [step…]      steps (default: prepare release install cargo brew service linux selfupdate):
#     prepare      snapshot the working tree into a throwaway git repository $W/repo with the tags launcher-v1,
#                  daemon-v$A and (after a version bump commit) daemon-v$B; this checkout's git is never touched
#     release      scripts/release-daemon.sh launcher --tag launcher-v1 (twice, in different directories: the
#                  launcher must be byte-reproducible), then daemon --tag daemon-v$A and daemon-v$B
#     install      install.sh A → ensure; install.sh B → ensure reports B, the launcher is byte-identical, same inode
#     cargo        cargo install --git file://$W/repo --tag launcher-v1 gd-launcher, --tag daemon-v$A gd-daemon →
#                  ensure; --tag daemon-v$B gd-daemon → launcher unchanged, ensure reports B
#     brew         a local tap gd-e2e/test with the rendered formulas: brew install gleisdreieck-daemon → ensure;
#                  brew upgrade gleisdreieck-daemon (B) → launcher unchanged; then uninstall + untap
#     service      install.sh --service (launchd on macOS) for a temp workspace: the agent serves it without any
#                  process: spawn by a client, restarts after a crash, stays down after `stop`; then removed
#     linux        install.sh in debian:bullseye-slim containers (arm64 native, amd64 emulated): A → ensure,
#                  B → launcher unchanged; the rendered systemd unit passes systemd-analyze verify
#     linux-cargo  the two cargo install commands in a rust:<toolchain>-slim container (arm64) → ensure
#     selfupdate   (0.2.2) `gleisdreieck-daemon self-update` end to end with debug builds (the only builds that accept
#                  the test download base): an install.sh layout with engine build "e2e-old" and a daemon serving a
#                  workspace; a fake release daemon-v9.9.9 (engine "e2e-new", the same launcher) signed with a throwaway
#                  key under a file:// base → `self-update --to 9.9.9` installs it, the running daemon re-execs into it
#                  (same pid, "after an upgrade"), ensure reconnects; then a tampered SHA256SUMS (verify_failed), a
#                  release with another launcher (launcher_mismatch) and a downgrade (downgrade_refused); release
#                  builds never read the test base (cfg(debug_assertions), unit-tested)
#     cleanup      removes $W, the tap, the Homebrew kegs and the services created here
#
# Env: GD_E2E_WORK (default /tmp/gd-v3-wp28/e2e; short, because $HOME of the ensure runs must be ≤ 54 characters),
#      GD_E2E_TRIPLES (release triples, default: the host triple), GD_E2E_A/GD_E2E_B (versions; default: the crate
#      version and that version with patch + 1), CARGO_TARGET_DIR (default $W/target).
# Results: $W/results.tsv (step, check, result, detail); exit 1 if any check failed.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=/dev/null
[ -f "$ROOT/scripts/env.sh" ] && source "$ROOT/scripts/env.sh"

W="${GD_E2E_WORK:-/tmp/gd-v3-wp28/e2e}"
mkdir -p "$W"
W="$(cd "$W" && pwd -P)"
REPO="$W/repo" REL="$W/rel" RESULTS="$W/results.tsv"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$W/target}"
HOST_TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
TRIPLES="${GD_E2E_TRIPLES:-$HOST_TRIPLE}"
TAP=gd-e2e/test
FAILED=0

log() { printf '\n==> %s\n' "$*" >&2; }
record() { # step check PASS|FAIL detail
    printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "${4:-}" >> "$RESULTS"
    printf '%-4s %-8s %s %s\n' "$3" "$1" "$2" "${4:+($4)}" >&2
    if [ "$3" != PASS ]; then FAILED=1; fi
}
expect() { # step check command… : records PASS when the command succeeds
    local step="$1" name="$2"; shift 2
    if "$@" >/dev/null 2>&1; then record "$step" "$name" PASS; else record "$step" "$name" FAIL "$*"; fi
}
sha() { shasum -a 256 "$1" | cut -d' ' -f1; }
ino() { stat -f '%d:%i:%m' "$1"; }
json_field() { python3 -I -c 'import json,sys; d=json.loads(sys.argv[1]); v=d.get(sys.argv[2]); print(json.dumps(v) if isinstance(v,(dict,list)) else v)' "$1" "$2"; }

versions() {
    A="${GD_E2E_A:-$(cd "$ROOT" && cargo pkgid --offline -p gd-daemon | sed 's/.*[#@]//')}"
    B="${GD_E2E_B:-$(echo "$A" | awk -F. '{ printf "%d.%d.%d", $1, $2, $3 + 1 }')}"
}

# A Bazel workspace for ensure; prints its path.
mkws() { mkdir -p "$1"; printf 'module(name = "e2e")\n' > "$1/MODULE.bazel"; (cd "$1" && pwd -P); }

# ensure_ok STEP LABEL LAUNCHER HOME WS VERSION: ensure starts a daemon reporting VERSION; then stop it.
ensure_ok() {
    local step="$1" label="$2" l="$3" h="$4" ws="$5" want="$6" out rc t0 t1
    mkdir -p "$h"
    t0="$(python3 -I -c 'import time; print(time.monotonic())')"
    # `starting` (exit 3) means "retry" (§3.3; e.g. a daemon stopped just before still holds the lock): retry like
    # the plugin does, at most 20 times.
    local n=0
    while :; do
        set +e
        out="$(env -i HOME="$h" PATH="/usr/bin:/bin:/opt/homebrew/bin" "$l" ensure --project "$ws" --json 2>&1)"
        rc=$?
        set -e
        case "$out" in *'"code":"starting"'*) [ $n -lt 20 ] || break; n=$((n + 1)); sleep 0.25; continue ;; esac
        break
    done
    t1="$(python3 -I -c 'import time; print(time.monotonic())')"
    local ms
    ms="$(python3 -I -c "print(round(($t1 - $t0) * 1000))")"
    if [ $rc = 0 ] && [ "$(json_field "$out" ok)" = True ] && [ "$(json_field "$out" version)" = "$want" ]; then
        record "$step" "$label: ensure ok, version $want" PASS "pid $(json_field "$out" pid), ${ms} ms, $n starting retries"
    else
        record "$step" "$label: ensure ok, version $want" FAIL "rc=$rc $out"
    fi
    env -i HOME="$h" PATH="/usr/bin:/bin" "$l" stop --project "$ws" >/dev/null 2>&1 || true
}

# ---------------------------------------------------------------------------------------------------------------------

step_prepare() {
    versions
    log "prepare: snapshot → $REPO (tags launcher-v1, daemon-v$A, daemon-v$B)"
    rm -rf "$REPO"; mkdir -p "$REPO"
    (cd "$ROOT" && git ls-files -co --exclude-standard -z | grep -zv '^_ref/' \
        | while IFS= read -r -d '' f; do [ -e "$f" ] && printf '%s\0' "$f"; done \
        | tar --null -T - -cf - ) | tar -xf - -C "$REPO"
    local g=(git -C "$REPO" -c user.name=wp28-e2e -c user.email=wp28-e2e@localhost -c commit.gpgsign=false)
    "${g[@]}" init -q -b main
    "${g[@]}" add -A
    "${g[@]}" commit -qm "snapshot $A"
    "${g[@]}" tag launcher-v1
    "${g[@]}" tag "daemon-v$A"
    # Version bump B (the workspace version; Cargo.lock follows for the workspace members only).
    python3 -I - "$REPO/Cargo.toml" "$A" "$B" <<'EOF'
import re, sys
p, a, b = sys.argv[1:]
s = open(p).read()
s2 = re.sub(r'(\[workspace\.package\][^\[]*?\nversion = ")' + re.escape(a) + '"', lambda m: m.group(1) + b + '"', s, count=1)
assert s2 != s, "workspace version not found"
open(p, "w").write(s2)
EOF
    (cd "$REPO" && CARGO_TARGET_DIR="$W/target-meta" cargo update --offline --workspace >/dev/null 2>&1)
    "${g[@]}" commit -qam "bump to $B"
    "${g[@]}" tag "daemon-v$B"
    record prepare "snapshot repo with tags" PASS "$("${g[@]}" tag | tr '\n' ' ')"
}

step_release() {
    versions
    log "release: launcher-v1 (twice) and daemon-v$A, daemon-v$B for $TRIPLES"
    # A throwaway signing pair (the release key stays out of tests).
    if [ ! -f "$W/sign/key.pem" ]; then
        mkdir -p "$W/sign"; "$ROOT/scripts/sign-sums.sh" keygen "$W/sign/key.pem" "$W/sign/key.pub" "e2e key" 2>/dev/null
    fi
    export GD_DAEMON_RELEASE_KEY="$W/sign/key.pem" GD_DAEMON_RELEASE_PUB="$W/sign/key.pub"
    local tr
    tr="$(echo "$TRIPLES" | tr ' ' ',')"
    rm -rf "$REL" "$W/rel2"
    "$ROOT/scripts/release-daemon.sh" launcher --git "$REPO" --tag launcher-v1 --triples "$tr" --out "$REL" --offline
    CARGO_TARGET_DIR="$W/target-repro" "$ROOT/scripts/release-daemon.sh" launcher --git "$REPO" --tag launcher-v1 \
        --triples "$tr" --out "$W/rel2" --offline
    expect release "launcher-v1 byte-reproducible (other source dir and target dir)" \
        cmp "$REL/launcher-v1/SHA256SUMS" "$W/rel2/launcher-v1/SHA256SUMS"
    local v
    for v in "$A" "$B"; do
        "$ROOT/scripts/release-daemon.sh" daemon --git "$REPO" --tag "daemon-v$v" --triples "$tr" --out "$REL" --offline \
            --launcher-dir "$REL/launcher-v1" --launcher-sums "$REL/launcher-v1/SHA256SUMS" \
            --base-url "file://$REL" --tap "$TAP" ${GD_E2E_BUILD_ID:+--build-id "$GD_E2E_BUILD_ID"}
        expect release "daemon-v$v: SHA256SUMS verifies" bash -c "cd '$REL/daemon-v$v' && shasum -a 256 -c SHA256SUMS"
        expect release "daemon-v$v: SHA256SUMS.sig verifies" "$ROOT/scripts/sign-sums.sh" verify "$W/sign/key.pub" \
            "$REL/daemon-v$v/SHA256SUMS"
        local t
        for t in $TRIPLES; do
            local x="$W/x-$v-$t"
            rm -rf "$x"; mkdir -p "$x"
            tar -xzf "$REL/daemon-v$v/gleisdreieck-daemon-$v-$t.tar.gz" -C "$x"
            local top="$x/gleisdreieck-daemon-$v-$t"
            expect release "daemon-v$v $t: tarball layout bin/{gleisdreieck-daemon,gleisdreieckd},LICENSE,NOTICE" \
                test -x "$top/bin/gleisdreieck-daemon" -a -x "$top/bin/gleisdreieckd" -a -f "$top/LICENSE" -a -f "$top/NOTICE"
            expect release "daemon-v$v $t: launcher = launcher-v1 asset" \
                cmp "$top/bin/gleisdreieck-daemon" "$REL/launcher-v1/gleisdreieck-daemon-launcher-$t"
            expect release "daemon-v$v $t: no build paths embedded" \
                bash -c "! LC_ALL=C grep -a -F -q -e '$HOME/' -e '$REPO/' -e '$W/' '$top/bin/gleisdreieckd' '$top/bin/gleisdreieck-daemon'"
        done
    done
    # The second build runs in another time zone: tarball mtimes must not depend on the builder's TZ.
    expect release "deterministic tarballs (same tag built twice, other TZ, gives the same SHA256SUMS)" bash -c "
        cp '$REL/daemon-v$A/SHA256SUMS' '$W/sums-a1' &&
        TZ=America/New_York '$ROOT/scripts/release-daemon.sh' daemon --git '$REPO' --tag 'daemon-v$A' --triples '$tr' --out '$W/rel3' --offline \
            --launcher-dir '$REL/launcher-v1' --launcher-sums '$REL/launcher-v1/SHA256SUMS' --base-url 'file://$REL' \
            --tap '$TAP' ${GD_E2E_BUILD_ID:+--build-id '$GD_E2E_BUILD_ID'} >/dev/null 2>&1 &&
        diff '$W/sums-a1' '$W/rel3/daemon-v$A/SHA256SUMS' &&
        cmp '$REL/daemon-v$A/SHA256SUMS.sig' '$W/rel3/daemon-v$A/SHA256SUMS.sig'"
    rm -rf "$W/rel3"
    # Negative: a tampered launcher asset is refused (never rebuilt, always verified).
    cp -R "$REL/launcher-v1" "$W/launcher-bad"
    printf 'x' >> "$W/launcher-bad/gleisdreieck-daemon-launcher-$HOST_TRIPLE"
    expect release "tampered launcher asset refused" bash -c "'$ROOT/scripts/release-daemon.sh' daemon --git '$REPO' \
        --tag 'daemon-v$A' --triples '$HOST_TRIPLE' --out '$W/rel4' --offline --launcher-dir '$W/launcher-bad' \
        --launcher-sums '$REL/launcher-v1/SHA256SUMS' 2>&1 | grep -q 'differs from the launcher-v1 pin'"
    rm -rf "$W/launcher-bad" "$W/rel4"
}

step_install() {
    versions
    log "install: install.sh $A then $B"
    local h="$W/hi" bin ws l_sha l_ino
    rm -rf "$h"; mkdir -p "$h"
    ws="$(mkws "$W/ws-install")"
    bin="$h/.local/bin"
    env -i HOME="$h" PATH="/usr/bin:/bin:/usr/sbin:/sbin" sh "$REL/daemon-v$A/install.sh" --from "$REL/daemon-v$A" >&2
    expect install "install.sh $A: launcher = launcher-v1 asset" cmp "$bin/gleisdreieck-daemon" "$REL/launcher-v1/gleisdreieck-daemon-launcher-$HOST_TRIPLE"
    ensure_ok install "install.sh $A" "$bin/gleisdreieck-daemon" "$h" "$ws" "$A"
    l_sha="$(sha "$bin/gleisdreieck-daemon")"; l_ino="$(ino "$bin/gleisdreieck-daemon")"
    env -i HOME="$h" PATH="/usr/bin:/bin:/usr/sbin:/sbin" sh "$REL/daemon-v$B/install.sh" --from "$REL/daemon-v$B" >&2
    expect install "install.sh $B: launcher hash unchanged" test "$(sha "$bin/gleisdreieck-daemon")" = "$l_sha"
    expect install "install.sh $B: launcher file untouched (dev:inode:mtime)" test "$(ino "$bin/gleisdreieck-daemon")" = "$l_ino"
    ensure_ok install "install.sh $B" "$bin/gleisdreieck-daemon" "$h" "$ws" "$B"
    # Upgrade under a running daemon: the daemon keeps running (its engine inode is replaced, §3.6).
    local out pid
    for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
        out="$(env -i HOME="$h" PATH=/usr/bin:/bin "$bin/gleisdreieck-daemon" ensure --project "$ws" --json 2>&1 || true)"
        case "$out" in *'"code":"starting"'*) sleep 0.25 ;; *) break ;; esac
    done
    pid="$(json_field "$out" pid 2>/dev/null || true)"
    expect install "ensure before the in-place upgrade ($out)" test -n "$pid" -a "$pid" != None
    env -i HOME="$h" PATH="/usr/bin:/bin:/usr/sbin:/sbin" sh "$REL/daemon-v$A/install.sh" --from "$REL/daemon-v$A" >/dev/null 2>&1
    expect install "engine replaced while the daemon runs: daemon still alive" kill -0 "${pid:-0}"
    out="$(env -i HOME="$h" PATH=/usr/bin:/bin "$bin/gleisdreieck-daemon" status --project "$ws" 2>&1 || true)"
    expect install "engine replaced while the daemon runs: status answers" test "$(json_field "$out" running)" = True
    env -i HOME="$h" PATH=/usr/bin:/bin "$bin/gleisdreieck-daemon" stop --project "$ws" >/dev/null 2>&1 || true
    env -i HOME="$h" PATH="/usr/bin:/bin:/usr/sbin:/sbin" sh "$REL/daemon-v$A/install.sh" --uninstall >/dev/null
    expect install "install.sh --uninstall" test ! -e "$bin/gleisdreieckd"
}

step_cargo() {
    versions
    log "cargo: cargo install --git file://$REPO (launcher-v1, daemon-v$A, daemon-v$B)"
    local root="$W/cargo" h="$W/hc" ws l_sha l_ino
    rm -rf "$root" "$h"; mkdir -p "$h"
    ws="$(mkws "$W/ws-cargo")"
    local ci=(cargo install --locked --git "file://$REPO" --root "$root")
    "${ci[@]}" --tag launcher-v1 gd-launcher >&2
    "${ci[@]}" --profile daemon --tag "daemon-v$A" gd-daemon >&2
    expect cargo "cargo: launcher and engine side by side" test -x "$root/bin/gleisdreieck-daemon" -a -x "$root/bin/gleisdreieckd"
    ensure_ok cargo "cargo install $A" "$root/bin/gleisdreieck-daemon" "$h" "$ws" "$A"
    l_sha="$(sha "$root/bin/gleisdreieck-daemon")"; l_ino="$(ino "$root/bin/gleisdreieck-daemon")"
    "${ci[@]}" --profile daemon --tag "daemon-v$B" gd-daemon >&2
    expect cargo "cargo install daemon-v$B: launcher hash unchanged" test "$(sha "$root/bin/gleisdreieck-daemon")" = "$l_sha"
    expect cargo "cargo install daemon-v$B: launcher file untouched (dev:inode:mtime)" test "$(ino "$root/bin/gleisdreieck-daemon")" = "$l_ino"
    ensure_ok cargo "cargo install $B" "$root/bin/gleisdreieck-daemon" "$h" "$ws" "$B"
}

brew_env() {
    export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_ANALYTICS=1 HOMEBREW_NO_ENV_HINTS=1
    export HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK=1
}

# The version of a formula's linked keg (`brew info --json=v2`), empty when none is linked.
brew_linked() {
    brew info --json=v2 "$1" 2>/dev/null \
        | python3 -I -c 'import json,sys; f=json.load(sys.stdin)["formulae"]; print((f[0].get("linked_keg") or "") if f else "")'
}

step_brew() {
    versions
    brew_env
    log "brew: local tap $TAP"
    local prefix tapdir h="$W/hb" ws l real l_sha l_ino
    prefix="$(brew --prefix)"
    if [ -e "$prefix/bin/gleisdreieck-daemon" ] || [ -e "$prefix/bin/gleisdreieckd" ]; then
        record brew "precondition: no gleisdreieck in $prefix/bin" FAIL "refusing to touch an existing install"
        return 0
    fi
    rm -rf "$h"; mkdir -p "$h"
    ws="$(mkws "$W/ws-brew")"
    brew untap "$TAP" >/dev/null 2>&1 || true
    brew tap-new --no-git "$TAP" >&2
    tapdir="$(brew --repository "$TAP")"
    mkdir -p "$tapdir/Formula"
    cp "$REL/daemon-v$A/homebrew/"*.rb "$tapdir/Formula/"
    # Homebrew >= 6 trusts only formulae named on the command line (Tap Trust), so both are named (docs).
    brew install "$TAP/gleisdreieck-launcher" "$TAP/gleisdreieck-daemon" >&2
    l="$prefix/bin/gleisdreieck-daemon"
    real="$(python3 -I -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$l")"
    expect brew "brew: launcher linked into $prefix/bin" test -L "$l"
    expect brew "brew: engine linked next to it" test -x "$prefix/bin/gleisdreieckd"
    expect brew "brew: installed launcher = launcher-v1 asset" cmp "$real" "$REL/launcher-v1/gleisdreieck-daemon-launcher-$HOST_TRIPLE"
    ensure_ok brew "brew install $A" "$l" "$h" "$ws" "$A"
    expect brew "brew test gleisdreieck-launcher" brew test "$TAP/gleisdreieck-launcher"
    expect brew "brew test gleisdreieck-daemon" brew test "$TAP/gleisdreieck-daemon"
    l_sha="$(sha "$real")"; l_ino="$(ino "$real")"
    cp "$REL/daemon-v$B/homebrew/gleisdreieck-daemon.rb" "$tapdir/Formula/"
    brew upgrade "$TAP/gleisdreieck-daemon" >&2
    # The linked keg, not `brew list --versions`: with HOMEBREW_NO_INSTALL_CLEANUP the old keg stays and both
    # versions are listed ("gleisdreieck-daemon 0.1.6 0.1.7").
    expect brew "brew upgrade: engine formula linked at $B" test "$(brew_linked "$TAP/gleisdreieck-daemon")" = "$B"
    expect brew "brew upgrade: engine opt link -> $B keg" test "$(basename "$(python3 -I -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$prefix/opt/gleisdreieck-daemon")")" = "$B"
    expect brew "brew upgrade: launcher keg untouched (linked version 1)" test "$(brew_linked "$TAP/gleisdreieck-launcher")" = 1
    expect brew "brew upgrade: launcher hash unchanged" test "$(sha "$(python3 -I -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$l")")" = "$l_sha"
    expect brew "brew upgrade: launcher file untouched (dev:inode:mtime)" test "$(ino "$real")" = "$l_ino"
    ensure_ok brew "brew upgrade $B" "$l" "$h" "$ws" "$B"
    brew uninstall --force "$TAP/gleisdreieck-daemon" "$TAP/gleisdreieck-launcher" >&2
    brew untap "$TAP" >&2
    brew untrust --formula "$TAP/gleisdreieck-launcher" "$TAP/gleisdreieck-daemon" >/dev/null 2>&1 || true
    expect brew "brew: uninstalled cleanly" test ! -e "$l"
}

step_service() {
    versions
    [ "$(uname -s)" = Darwin ] || { record service "launchd (macOS only)" FAIL "not macOS"; return 0; }
    log "service: install.sh --service (launchd) with the real HOME"
    local bin="$W/svc-bin" ws slug label uid st pid pid2 i had_cache=0 out
    [ -d "$HOME/.cache/gleisdreieck" ] && had_cache=1
    echo "$had_cache" > "$W/had-cache"
    ws="$(mkws "$W/svc-ws")"
    rm -rf "$bin"
    sh "$REL/daemon-v$A/install.sh" --from "$REL/daemon-v$A" --bin-dir "$bin" --service --workspace "$ws" >&2
    slug="$(printf '%s' "$ws" | shasum -a 256 | cut -c1-12)"
    label="org.gleisdreieck.daemon.$slug"; uid="$(id -u)"
    echo "$ws" > "$W/svc-workspace"
    expect service "plist written" test -f "$HOME/Library/LaunchAgents/$label.plist"
    pid="$(launchctl print "gui/$uid/$label" 2>/dev/null | awk '$1 == "pid" { print $3 }')"
    expect service "launchd agent running" test -n "$pid"
    expect service "daemon is a child of launchd (no IDE/launcher process involved)" test "$(ps -o ppid= -p "${pid:-1}" | tr -d ' ')" = 1
    out="$("$bin/gleisdreieck-daemon" status --project "$ws" 2>&1 || true)"
    expect service "status over the socket (client spawns nothing)" test "$(json_field "$out" running)" = True
    expect service "alias socket for the workspace root exists in ~/.cache/gleisdreieck/run" bash -c "ls '$HOME/.cache/gleisdreieck/run/' | grep -q '\\.sock\$'"
    # Crash → launchd restarts it (KeepAlive SuccessfulExit=false).
    kill -9 "$pid" 2>/dev/null || true
    pid2=""
    for i in $(seq 1 90); do
        pid2="$(launchctl print "gui/$uid/$label" 2>/dev/null | awk '$1 == "pid" { print $3 }')"
        if [ -n "$pid2" ] && [ "$pid2" != "$pid" ]; then break; fi
        sleep 1
    done
    expect service "restarted by launchd after kill -9 (pid $pid → ${pid2:-none}, ${i}s)" test -n "$pid2" -a "$pid2" != "$pid"
    for i in $(seq 1 50); do
        out="$("$bin/gleisdreieck-daemon" status --project "$ws" 2>&1 || true)"
        [ "$(json_field "$out" running 2>/dev/null)" = True ] && break
        sleep 0.2
    done
    expect service "serves again after the restart" test "$(json_field "$out" running)" = True
    # Graceful stop → exit 0 → not restarted.
    "$bin/gleisdreieck-daemon" stop --project "$ws" >/dev/null 2>&1 || true
    sleep 3
    st="$(launchctl print "gui/$uid/$label" 2>/dev/null | awk '$1 == "pid" { print $3 }')"
    expect service "stays stopped after 'gleisdreieck-daemon stop'" test -z "$st"
    if [ "${GD_E2E_KEEP_SERVICE:-0}" = 1 ]; then
        launchctl kickstart "gui/$uid/$label" >/dev/null 2>&1 || true
        log "service kept running for the runtime check (GD_E2E_KEEP_SERVICE=1): $label"
        return 0
    fi
    sh "$REL/daemon-v$A/install.sh" --bin-dir "$bin" --uninstall-service --workspace "$ws" >&2
    expect service "--uninstall-service unloads and removes the agent" bash -c "! launchctl print 'gui/$uid/$label' >/dev/null 2>&1 && test ! -e '$HOME/Library/LaunchAgents/$label.plist'"
}

step_linux() {
    versions
    log "linux: install.sh in debian:bullseye-slim (glibc 2.31)"
    command -v docker >/dev/null 2>&1 || { record linux "docker available" FAIL; return 0; }
    local plat triple out
    for plat in linux/arm64 linux/amd64; do
        case "$plat" in linux/arm64) triple=aarch64-unknown-linux-gnu ;; *) triple=x86_64-unknown-linux-gnu ;; esac
        if [ ! -f "$REL/daemon-v$A/gleisdreieck-daemon-$A-$triple.tar.gz" ]; then
            record linux "$plat" FAIL "no $triple tarball (set GD_E2E_TRIPLES)"; continue
        fi
        set +e
        out="$(docker run --rm --platform "$plat" -v "$REL:/rel:ro" -e A="$A" -e B="$B" debian:bullseye-slim sh -ec '
            export HOME=/root PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
            mkdir -p /ws && echo "module(name=\"e2e\")" > /ws/MODULE.bazel
            sh /rel/daemon-v$A/install.sh --from /rel/daemon-v$A >/dev/null
            l=$HOME/.local/bin/gleisdreieck-daemon
            echo "ENSURE_A $($l ensure --project /ws --json)"
            $l stop --project /ws >/dev/null
            echo "LSHA_A $(sha256sum $l | cut -d" " -f1) $(stat -c %i:%Y $l)"
            sh /rel/daemon-v$B/install.sh --from /rel/daemon-v$B >/dev/null
            echo "LSHA_B $(sha256sum $l | cut -d" " -f1) $(stat -c %i:%Y $l)"
            echo "ENSURE_B $($l ensure --project /ws --json)"
            $l stop --project /ws >/dev/null
            sh /rel/daemon-v$B/install.sh --print-service --workspace /ws > /tmp/u.service
            grep "^ExecStart=" /tmp/u.service | sed "s/^/UNIT /"
            if [ -n "${GD_E2E_SYSTEMD:-1}" ] && apt-get -qq update >/dev/null 2>&1 \
                && apt-get -qq install -y --no-install-recommends systemd >/dev/null 2>&1; then
                mkdir -p /root/.config/systemd/user && cp /tmp/u.service /root/.config/systemd/user/gd.service
                if systemd-analyze verify /root/.config/systemd/user/gd.service 2>&1 | grep -v "^$" | sed "s/^/VERIFY /"; then :; fi
                echo "VERIFY_DONE"
            fi
            echo "GLIBC $(ldd --version | head -1)"
        ' 2>&1)"
        set -e
        printf '%s\n' "$out" | sed "s#^#    [$plat] #" >&2
        local ea eb la lb
        ea="$(printf '%s\n' "$out" | sed -n 's/^ENSURE_A //p')"; eb="$(printf '%s\n' "$out" | sed -n 's/^ENSURE_B //p')"
        la="$(printf '%s\n' "$out" | sed -n 's/^LSHA_A //p')"; lb="$(printf '%s\n' "$out" | sed -n 's/^LSHA_B //p')"
        if [ -n "$ea" ] && [ "$(json_field "$ea" ok)" = True ] && [ "$(json_field "$ea" version)" = "$A" ]; then
            record linux "$plat: install.sh $A → ensure ok" PASS "pid $(json_field "$ea" pid)"
        else record linux "$plat: install.sh $A → ensure ok" FAIL "$ea"; fi
        if [ -n "$la" ] && [ "$la" = "$lb" ]; then record linux "$plat: install.sh $B: launcher unchanged" PASS "${la%% *}"
        else record linux "$plat: install.sh $B: launcher unchanged" FAIL "$la / $lb"; fi
        if [ -n "$eb" ] && [ "$(json_field "$eb" version)" = "$B" ]; then record linux "$plat: ensure after upgrade reports $B" PASS
        else record linux "$plat: ensure after upgrade reports $B" FAIL "$eb"; fi
        if printf '%s\n' "$out" | grep -q '^VERIFY_DONE'; then
            if printf '%s\n' "$out" | grep -q '^VERIFY '; then record linux "$plat: systemd-analyze verify" FAIL "$(printf '%s\n' "$out" | grep '^VERIFY ' | head -3 | tr '\n' ' ')"
            else record linux "$plat: systemd-analyze verify of the rendered unit" PASS; fi
        fi
    done
}

step_linux_cargo() {
    versions
    local tc img out
    tc="$(rustc -vV | sed -n 's/^release: //p')"
    img="rust:$tc-slim-bookworm"
    log "linux-cargo: $img (arm64)"
    set +e
    out="$(docker run --rm --platform linux/arm64 -v "$REPO:/src:ro" -e A="$A" -e B="$B" "$img" sh -ec '
        apt-get -qq update >/dev/null && apt-get -qq install -y --no-install-recommends git >/dev/null
        git config --global --add safe.directory "*"
        git clone -q --mirror /src /repo.git
        cargo install -q --locked --git file:///repo.git --tag launcher-v1 gd-launcher --root /inst
        cargo install -q --locked --profile daemon --git file:///repo.git --tag daemon-v$A gd-daemon --root /inst
        mkdir -p /ws && echo "module(name=\"e2e\")" > /ws/MODULE.bazel
        export HOME=/root
        echo "ENSURE_A $(/inst/bin/gleisdreieck-daemon ensure --project /ws --json)"
        /inst/bin/gleisdreieck-daemon stop --project /ws >/dev/null
        s1="$(sha256sum /inst/bin/gleisdreieck-daemon)"
        cargo install -q --locked --profile daemon --git file:///repo.git --tag daemon-v$B gd-daemon --root /inst
        s2="$(sha256sum /inst/bin/gleisdreieck-daemon)"
        [ "$s1" = "$s2" ] && echo "LAUNCHER_SAME ${s1%% *}"
        echo "ENSURE_B $(/inst/bin/gleisdreieck-daemon ensure --project /ws --json)"
    ' 2>&1)"
    set -e
    printf '%s\n' "$out" | tail -5 | sed 's/^/    /' >&2
    local ea eb
    ea="$(printf '%s\n' "$out" | sed -n 's/^ENSURE_A //p')"; eb="$(printf '%s\n' "$out" | sed -n 's/^ENSURE_B //p')"
    if [ -n "$ea" ] && [ "$(json_field "$ea" ok)" = True ]; then record linux-cargo "cargo install (Linux arm64) → ensure ok" PASS "version $(json_field "$ea" version)"
    else record linux-cargo "cargo install (Linux arm64) → ensure ok" FAIL "$(printf '%s\n' "$out" | tail -3 | tr '\n' ' ')"; fi
    if printf '%s\n' "$out" | grep -q '^LAUNCHER_SAME'; then record linux-cargo "second cargo install daemon-v$B: launcher unchanged" PASS
    else record linux-cargo "second cargo install daemon-v$B: launcher unchanged" FAIL; fi
    if [ -n "$eb" ] && [ "$(json_field "$eb" version)" = "$B" ]; then record linux-cargo "ensure after upgrade reports $B" PASS
    else record linux-cargo "ensure after upgrade reports $B" FAIL "$eb"; fi
}

step_selfupdate() {
    log "selfupdate: debug builds with two build ids"
    local d="$W/su" tgt="$W/su-target" eng_old eng_new lau ws h rel name stage out pid1 pid2 key pub
    rm -rf "$d"; mkdir -p "$d/bin" "$d/rel/daemon-v9.9.9" "$d/keys"
    chmod 0755 "$d" "$d/bin"
    (cd "$ROOT" && CARGO_TARGET_DIR="$tgt" GD_BUILD_ID=e2e-new cargo build --offline -q -p gd-daemon --bin gleisdreieckd) \
        || { record selfupdate "debug build (new)" FAIL; return; }
    cp "$tgt/debug/gleisdreieckd" "$d/engine-new"
    (cd "$ROOT" && CARGO_TARGET_DIR="$tgt" GD_BUILD_ID=e2e-old cargo build --offline -q -p gd-daemon --bin gleisdreieckd \
        && CARGO_TARGET_DIR="$tgt" cargo build --offline -q -p gd-launcher) || { record selfupdate "debug build (old)" FAIL; return; }
    cp "$tgt/debug/gleisdreieckd" "$d/bin/gleisdreieckd"
    cp "$tgt/debug/gleisdreieck-daemon" "$d/bin/gleisdreieck-daemon"
    chmod 0755 "$d/bin/"*
    eng_old="$(sha "$d/bin/gleisdreieckd")"; eng_new="$(sha "$d/engine-new")"; lau="$d/bin/gleisdreieck-daemon"
    [ "$eng_old" != "$eng_new" ] || { record selfupdate "two different engines" FAIL; return; }
    # The fake release (same layout as release-daemon.sh), signed with a throwaway key.
    key="$d/keys/test.pem"; pub="$d/keys/test.pub"
    "$ROOT/scripts/sign-sums.sh" keygen "$key" "$pub" "e2e throwaway key" 2>/dev/null
    rel="$d/rel/daemon-v9.9.9"
    mkrelease() { # $1 = launcher file to put into the tarball
        name="gleisdreieck-daemon-9.9.9-$HOST_TRIPLE"; stage="$d/stage/$name"
        rm -rf "$d/stage"; mkdir -p "$stage/bin"
        cp "$1" "$stage/bin/gleisdreieck-daemon"; cp "$d/engine-new" "$stage/bin/gleisdreieckd"
        cp "$ROOT/packaging/shim/gopackagesdriver" "$stage/bin/gopackagesdriver"
        (cd "$d/stage" && tar -czf "$rel/$name.tar.gz" "$name")
        (cd "$rel" && shasum -a 256 "$name.tar.gz" > SHA256SUMS)
        "$ROOT/scripts/sign-sums.sh" sign "$key" "$pub" "$rel/SHA256SUMS" 1 2>/dev/null
    }
    mkrelease "$lau"
    ws="$(mkws "$d/ws")"; h="$d/home"; mkdir -p "$h"
    su_env() { env -i HOME="$h" PATH="$d/bin:/usr/bin:/bin" GLEISDREIECK_ENGINE_CHECK_MS=300 \
        GD_TEST_SELF_UPDATE_BASE="file://$d/rel" GD_TEST_SELF_UPDATE_PUBKEY="$pub" "$@"; }
    out="$(su_env "$lau" ensure --project "$ws" --json 2>&1 || true)"
    pid1="$(json_field "$out" pid)"
    if [ "$(json_field "$out" ok)" = True ]; then record selfupdate "old engine serves the workspace" PASS "pid $pid1"
    else record selfupdate "old engine serves the workspace" FAIL "$out"; fi
    out="$(su_env "$lau" self-update --to 9.9.9 --check 2>&1 || true)"
    case "$out" in *'"status":"update_available"'*'"managed_by":"local"'*) record selfupdate "check: update_available, local layout" PASS ;;
        *) record selfupdate "check: update_available, local layout" FAIL "$out" ;; esac
    out="$(su_env "$lau" self-update --to 9.9.9 2>&1 || true)"
    case "$out" in *'"ok":true,"status":"updated"'*) record selfupdate "self-update installs the signed release" PASS ;;
        *) record selfupdate "self-update installs the signed release" FAIL "$out" ;; esac
    expect selfupdate "engine replaced, launcher untouched" test "$(sha "$d/bin/gleisdreieckd")" = "$eng_new" \
        -a "$(sha "$lau")" = "$(sha "$tgt/debug/gleisdreieck-daemon")"
    expect selfupdate "no temporary file left" test -z "$(find "$d/bin" -name '.*update*')"
    local log n=0
    log="$(find "$h/.cache/gleisdreieck/ws" -path '*/log/daemon.log' 2>/dev/null | head -1)"
    while [ $n -lt 60 ] && ! grep -q "after an upgrade" "$log" 2>/dev/null; do sleep 0.5; n=$((n + 1)); done
    if grep -q "after an upgrade" "$log" 2>/dev/null; then
        record selfupdate "running daemon re-execs into the new engine" PASS "$((n / 2)) s"
    else record selfupdate "running daemon re-execs into the new engine" FAIL "$log"; fi
    out="$(su_env "$lau" ensure --project "$ws" --json 2>&1 || true)"; pid2="$(json_field "$out" pid)"
    if [ "$(json_field "$out" ok)" = True ] && [ "$pid2" = "$pid1" ]; then record selfupdate "ensure reconnects (same pid)" PASS
    else record selfupdate "ensure reconnects (same pid)" FAIL "$out (was $pid1)"; fi
    case "$(su_env "$lau" print-meta 2>&1)" in *'"build_id":"e2e-new"'*) record selfupdate "print-meta: new build" PASS ;;
        *) record selfupdate "print-meta: new build" FAIL ;; esac
    su_env "$lau" stop --project "$ws" >/dev/null 2>&1 || true
    # Tampered SHA256SUMS: refused.
    cp "$d/bin/gleisdreieckd" "$d/engine-cur"
    printf '# x\n' >> "$rel/SHA256SUMS"
    cp "$d/engine-cur" "$d/bin/gleisdreieckd.keep"; cp "$tgt/debug/gleisdreieckd" "$d/bin/gleisdreieckd"
    out="$(su_env "$lau" self-update --to 9.9.9 2>&1 || true)"
    case "$out" in *'"status":"verify_failed"'*) record selfupdate "tampered SHA256SUMS: verify_failed" PASS ;;
        *) record selfupdate "tampered SHA256SUMS: verify_failed" FAIL "$out" ;; esac
    expect selfupdate "tampered: nothing installed" test "$(sha "$d/bin/gleisdreieckd")" = "$eng_old"
    # Another launcher in the release: stop, install.sh needed.
    printf 'not the launcher' > "$d/other-launcher"; mkrelease "$d/other-launcher"
    out="$(su_env "$lau" self-update --to 9.9.9 2>&1 || true)"
    case "$out" in *'"status":"launcher_mismatch"'*install.sh*) record selfupdate "other launcher: launcher_mismatch + install.sh" PASS ;;
        *) record selfupdate "other launcher: launcher_mismatch + install.sh" FAIL "$out" ;; esac
    out="$(su_env "$lau" self-update --to 0.0.1 2>&1 || true)"
    case "$out" in *'"status":"downgrade_refused"'*) record selfupdate "downgrade refused" PASS ;;
        *) record selfupdate "downgrade refused" FAIL "$out" ;; esac
    rm -f "$d/bin/gleisdreieckd.keep" "$d/engine-cur"
}

step_cleanup() {
    brew_env
    if brew --repository "$TAP" >/dev/null 2>&1 && [ -d "$(brew --repository "$TAP")" ]; then
        brew uninstall --force "$TAP/gleisdreieck-daemon" "$TAP/gleisdreieck-launcher" >/dev/null 2>&1 || true
        brew untap "$TAP" >/dev/null 2>&1 || true
    fi
    brew untrust --formula "$TAP/gleisdreieck-launcher" "$TAP/gleisdreieck-daemon" >/dev/null 2>&1 || true
    if [ -f "$W/svc-workspace" ]; then
        local ws slug
        ws="$(cat "$W/svc-workspace")"; slug="$(printf '%s' "$ws" | shasum -a 256 | cut -c1-12)"
        launchctl bootout "gui/$(id -u)/org.gleisdreieck.daemon.$slug" >/dev/null 2>&1 || true
        rm -f "$HOME/Library/LaunchAgents/org.gleisdreieck.daemon.$slug.plist"
        rm -rf "$HOME/Library/Logs/gleisdreieck-daemon"
        if [ "$(cat "$W/had-cache" 2>/dev/null || echo 1)" = 0 ]; then rm -rf "$HOME/.cache/gleisdreieck"; fi
    fi
    pkill -f "$W/" 2>/dev/null || true
    rm -rf "$W"
    log "cleanup done"
}

[ $# -gt 0 ] || set -- prepare release install cargo brew service linux selfupdate
: > "$RESULTS.new"; cat "$RESULTS" >> "$RESULTS.new" 2>/dev/null || true; mv "$RESULTS.new" "$RESULTS"
for s in "$@"; do
    case "$s" in
        prepare) step_prepare ;; release) step_release ;; install) step_install ;; cargo) step_cargo ;;
        brew) step_brew ;; service) step_service ;; linux) step_linux ;; linux-cargo) step_linux_cargo ;;
        selfupdate) step_selfupdate ;;
        cleanup) step_cleanup; exit 0 ;;
        *) echo "e2e.sh: unknown step $s" >&2; exit 2 ;;
    esac
done
echo
column -t -s $'\t' "$RESULTS" 2>/dev/null || cat "$RESULTS"
[ "$FAILED" = 0 ]
