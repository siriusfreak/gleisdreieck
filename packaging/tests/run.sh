#!/usr/bin/env bash
# shellcheck disable=SC2016  # $… inside single quotes is literal on purpose (inner scripts, bash -c strings)
# packaging/tests/run.sh — fast, offline tests of the distribution files (WP28; docs/DESIGN-v3-daemon.md §9.1, §9.5).
#
#   packaging/tests/run.sh            install.sh against fake releases (shell-script launcher/engine), service unit
#                                     rendering and escaping, template sync, Homebrew templates, shellcheck
#
# The end-to-end acceptance with real binaries, Homebrew, cargo install and launchd is packaging/tests/e2e.sh.
# Exit: 0 all passed, 1 a failure.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
INSTALL="$ROOT/packaging/install.sh"
T="$(mktemp -d "${TMPDIR:-/tmp}/gd-pkg-test.XXXXXX")"
T="$(cd "$T" && pwd -P)"
trap 'rm -rf "$T"' EXIT

PASS=0 FAIL=0
ok() { PASS=$((PASS + 1)); printf 'ok   %s\n' "$1"; }
bad() { FAIL=$((FAIL + 1)); printf 'FAIL %s\n' "$1"; [ $# -gt 1 ] && printf '     %s\n' "${@:2}"; return 0; }
check() { local name="$1"; shift; if "$@"; then ok "$name"; else bad "$name"; fi; }
sha() { shasum -a 256 "$1" | cut -d' ' -f1; }
inode() { stat -f %i "$1" 2>/dev/null || stat -c %i "$1"; }

if [ "$(uname -m)" = arm64 ] || [ "$(uname -m)" = aarch64 ]; then HOST_TRIPLE=aarch64; else HOST_TRIPLE=x86_64; fi
if [ "$(uname -s)" = Darwin ]; then HOST_TRIPLE="$HOST_TRIPLE-apple-darwin"; else HOST_TRIPLE="$HOST_TRIPLE-unknown-linux-gnu"; fi

# fake_release DIR VERSION [LAUNCHER_TAG]: a release directory with one tarball for the host triple and SHA256SUMS.
# The fake launcher execs the engine next to it (like the real one); the fake engine answers print-meta/status/stop.
fake_release() {
    local dir="$1" ver="$2" ltag="${3:-v1}" name="gleisdreieck-daemon-$2-$HOST_TRIPLE"
    local s="$T/stage-$ver-$ltag/$name"
    rm -rf "$T/stage-$ver-$ltag"; mkdir -p "$s/bin" "$dir"
    printf '#!/bin/sh\n# launcher %s\nexec "$(dirname "$0")/gleisdreieckd" "$@"\n' "$ltag" > "$s/bin/gleisdreieck-daemon"
    cat > "$s/bin/gleisdreieckd" <<EOF
#!/bin/sh
case "\$1" in
  print-meta) echo '{"ok":true,"version":"$ver","build_id":"$ver"}' ;;
  status) echo '{"ok":true,"running":true}' ;;
  *) echo '{"ok":true}' ;;
esac
EOF
    cp "$ROOT/packaging/shim/gopackagesdriver" "$s/bin/gopackagesdriver"
    chmod 0755 "$s/bin/"*
    echo LICENSE > "$s/LICENSE"; echo NOTICE > "$s/NOTICE"
    (cd "$T/stage-$ver-$ltag" && COPYFILE_DISABLE=1 tar -czf "$dir/$name.tar.gz" "$name")
    (cd "$dir" && shasum -a 256 ./*.tar.gz | sed 's#  \./#  #' > SHA256SUMS)
}

run_install() { # HOME-dir, args… → stdout+stderr in $OUT, status in $RC
    local home="$1"; shift
    set +e
    OUT="$(env -i HOME="$home" PATH="/usr/bin:/bin:/usr/sbin:/sbin" TMPDIR="$T" sh "$INSTALL" "$@" 2>&1)"
    RC=$?
    set -e
}

# ---------------------------------------------------------------------------------------------------------------------
echo "== static checks"

if command -v shellcheck >/dev/null 2>&1; then
    check "shellcheck install.sh (POSIX sh)" shellcheck -s sh "$INSTALL"
    check "shellcheck release-daemon.sh" shellcheck "$ROOT/scripts/release-daemon.sh"
    check "shellcheck tests" shellcheck "$ROOT/packaging/tests/run.sh" "$ROOT/packaging/tests/e2e.sh"
else
    echo "skip shellcheck (not installed)"
fi
check "install.sh parses with sh -n" sh -n "$INSTALL"
if [ -x /bin/dash ] || command -v dash >/dev/null 2>&1; then check "install.sh parses with dash -n" dash -n "$INSTALL"; fi

# The heredoc templates in install.sh equal packaging/service/*.in byte for byte.
extract() { awk -v fn="$1() {" '$0 == fn { getline; f = 1; next } f && $0 == "GD_TEMPLATE" { exit } f { print }' "$INSTALL"; }
check "launchd template in sync" diff <(extract launchd_template) "$ROOT/packaging/service/launchd.plist.in"
check "systemd template in sync" diff <(extract systemd_template) "$ROOT/packaging/service/systemd.service.in"
check "templates are ASCII" bash -c "! LC_ALL=C grep -n '[^ -~]' '$ROOT'/packaging/service/*.in '$ROOT'/packaging/homebrew/*.rb.in"

# Homebrew templates: every placeholder is one the renderer fills; valid Ruby once filled.
for f in "$ROOT"/packaging/homebrew/*.rb.in; do
    extra="$(grep -o '@[A-Z_]*@' "$f" | sort -u | grep -v -x -e '@VERSION@' -e '@REPO@' -e '@TAP@' -e '@PLATFORMS@' || true)"
    check "$(basename "$f"): known placeholders only" test -z "$extra"
    if command -v ruby >/dev/null 2>&1; then
        sed -e 's/@VERSION@/1.2.3/g' -e 's#@REPO@#o/r#g' -e 's#@TAP@#o/tap#g' \
            -e 's#^@PLATFORMS@$#  url "file:///x"\n  sha256 "0"#' "$f" > "$T/f.rb"
        check "$(basename "$f"): valid Ruby" ruby -c "$T/f.rb" >/dev/null
    fi
done
check "launcher formula never bumps its version" grep -q '^  version "1"$' "$ROOT/packaging/homebrew/gleisdreieck-launcher.rb.in"
check "launcher formula links libexec/gleisdreieck/gleisdreieckd to opt/gleisdreieck-daemon (lookup rule 3)" grep -q 'ln_sf HOMEBREW_PREFIX/"opt/gleisdreieck-daemon/bin/gleisdreieckd", libexec/"gleisdreieck/gleisdreieckd"' "$ROOT/packaging/homebrew/gleisdreieck-launcher.rb.in"
check "daemon formula installs the engine and the gopls shim, never the launcher" test "$(grep 'bin.install' "$ROOT/packaging/homebrew/gleisdreieck-daemon.rb.in" | tr -s ' ')" = ' bin.install "bin/gleisdreieckd"
 bin.install "bin/gopackagesdriver" if File.exist?("bin/gopackagesdriver")'
check "release tarball carries the shim" grep -q 'cp "$SRC/packaging/shim/gopackagesdriver" "$stage/bin/gopackagesdriver"' "$ROOT/scripts/release-daemon.sh"

check "install doc starts with the install-order rule" bash -c "sed -n '1,8p' '$ROOT/docs/daemon-install.md' | tr '\n' ' ' | grep -q 'Install gleisdreieck-daemon first, then install or update the plugin'"

# ---------------------------------------------------------------------------------------------------------------------
echo "== install.sh: binaries"

H="$T/home1"; mkdir -p "$H"
fake_release "$T/r1" 0.1.0
run_install "$H" --from "$T/r1"
check "fresh install succeeds" test "$RC" = 0
check "launcher installed" test -x "$H/.local/bin/gleisdreieck-daemon"
check "engine installed" test -x "$H/.local/bin/gleisdreieckd"
check "gopls shim installed, byte-identical" cmp -s "$H/.local/bin/gopackagesdriver" "$ROOT/packaging/shim/gopackagesdriver"
check "gopls shim executable" test -x "$H/.local/bin/gopackagesdriver"
check "launcher byte-identical to the release" cmp -s "$H/.local/bin/gleisdreieck-daemon" "$T/stage-0.1.0-v1/gleisdreieck-daemon-0.1.0-$HOST_TRIPLE/bin/gleisdreieck-daemon"
# env -i: bash as sh takes $SHELL from the password database, dash leaves it unset.
check "login-shell hint" grep -E -q 'Could not ask your login shell|OpenIDEA will not find gleisdreieck-daemon' <<<"$OUT"
check "Choose executable hint printed" grep -q "Choose executable... > $H/.local/bin/gleisdreieck-daemon" <<<"$OUT"
check "install-order rule printed" grep -q 'Install gleisdreieck-daemon first' <<<"$OUT"
# OpenIDEA resolves process: programs on the PATH of the login shell ($SHELL -ilc). The user's 0.2.0 log: "process:
# gleisdreieck-daemon: gleisdreieck-daemon was not found on PATH" with ~/.local/bin only in an rc file the login shell
# did not read. install.sh asks the login shell like OpenIDEA does, and --add-to-path fixes the login profile once.
run_login() { # HOME-dir, args…
    local home="$1"; shift
    set +e
    OUT="$(env -i HOME="$home" SHELL=/bin/sh PATH="/usr/bin:/bin:/usr/sbin:/sbin" TMPDIR="$T" sh "$INSTALL" "$@" 2>&1)"
    RC=$?
    set -e
}
HL="$T/home-login"; mkdir -p "$HL"
run_login "$HL" --from "$T/r1"
check "login shell: not found → explained" grep -q 'OpenIDEA will not find gleisdreieck-daemon' <<<"$OUT"
check "login shell: --add-to-path offered for ~/.profile" grep -q "run install.sh again with --add-to-path (adds to $HL/.profile" <<<"$OUT"
check "login shell: nothing written without --add-to-path" test ! -e "$HL/.profile"
run_login "$HL" --from "$T/r1" --add-to-path
check "--add-to-path appends the export once" test "$(grep -c 'gleisdreieck install.sh' "$HL/.profile" 2>/dev/null)" = 1
check "--add-to-path says to restart OpenIDEA" grep -q 'Quit and reopen OpenIDEA twice' <<<"$OUT"
run_login "$HL" --from "$T/r1" --add-to-path
check "login shell: found after --add-to-path" grep -q "Your login shell finds $HL/.local/bin/gleisdreieck-daemon" <<<"$OUT"
check "--add-to-path is idempotent" test "$(grep -c 'gleisdreieck install.sh' "$HL/.profile")" = 1
# bash reads only the first of ~/.bash_profile, ~/.bash_login, ~/.profile: with ~/.bash_login (and no
# ~/.bash_profile) --add-to-path must write there, not to ~/.profile, which bash would then not read.
run_login_as() { # shell, HOME-dir, args…
    local shell="$1" home="$2"; shift 2
    set +e
    OUT="$(env -i HOME="$home" SHELL="$shell" PATH="/usr/bin:/bin:/usr/sbin:/sbin" TMPDIR="$T" sh "$INSTALL" "$@" 2>&1)"
    RC=$?
    set -e
}
HB="$T/home-bash-login"; mkdir -p "$HB"; printf '# mine\n' > "$HB/.bash_login"
run_login_as /bin/bash "$HB" --from "$T/r1"
check "bash with ~/.bash_login: offered for ~/.bash_login" grep -q "adds to $HB/.bash_login" <<<"$OUT"
run_login_as /bin/bash "$HB" --from "$T/r1" --add-to-path
check "bash with ~/.bash_login: written there" test "$(grep -c 'gleisdreieck install.sh' "$HB/.bash_login")" = 1
check "bash with ~/.bash_login: no ~/.profile" test ! -e "$HB/.profile"
run_login_as /bin/bash "$HB" --from "$T/r1"
check "bash with ~/.bash_login: found by the login shell" grep -q "Your login shell finds $HB/.local/bin/gleisdreieck-daemon" <<<"$OUT"
# fish: no `export`, no ~/.profile; a conf.d snippet with `set -gx PATH`. A stand-in fish (sh) that reads conf.d like
# fish and understands the `(command -v …)` substitution install.sh sends it.
mkdir -p "$T/fishbin"
cat > "$T/fishbin/fish" <<'FISH'
#!/bin/sh
for f in "${XDG_CONFIG_HOME:-$HOME/.config}"/fish/conf.d/*.fish; do
    [ -f "$f" ] || continue
    d="$(sed -n 's/^set -gx PATH "\(.*\)" \$PATH.*/\1/p' "$f")"
    [ -n "$d" ] && PATH="$d:$PATH"
done
export PATH
eval "$(printf '%s' "$2" | sed 's/(command -v \([^)]*\))/"$(command -v \1)"/')"
FISH
chmod +x "$T/fishbin/fish"
HF="$T/home-fish"; mkdir -p "$HF"
run_login_as "$T/fishbin/fish" "$HF" --from "$T/r1"
check "fish: offered for conf.d" grep -q "adds to $HF/.config/fish/conf.d/gleisdreieck.fish" <<<"$OUT"
check "fish: the line is fish syntax" grep -q "set -gx PATH \"$HF/.local/bin\" \$PATH" <<<"$OUT"
run_login_as "$T/fishbin/fish" "$HF" --from "$T/r1" --add-to-path
check "fish: conf.d snippet written" test "$(grep -c 'gleisdreieck install.sh' "$HF/.config/fish/conf.d/gleisdreieck.fish")" = 1
check "fish: no ~/.profile" test ! -e "$HF/.profile"
run_login_as "$T/fishbin/fish" "$HF" --from "$T/r1"
check "fish: found by the login shell" grep -q "Your login shell finds $HF/.local/bin/gleisdreieck-daemon" <<<"$OUT"
# A slow login shell (rc files that hang) does not hang install.sh: at most ~10 s, then "could not ask".
printf 'sleep 30\n' > "$T/home-slow.profile"
HS="$T/home-slow"; mkdir -p "$HS"; cp "$T/home-slow.profile" "$HS/.profile"
start_s=$(date +%s)
run_login "$HS" --from "$T/r1"
check "slow login shell: gives up within 15 s" test $(( $(date +%s) - start_s )) -lt 15
check "slow login shell: says it could not ask" grep -q 'Could not ask your login shell' <<<"$OUT"

L_SHA="$(sha "$H/.local/bin/gleisdreieck-daemon")" L_INO="$(inode "$H/.local/bin/gleisdreieck-daemon")"
E_INO="$(inode "$H/.local/bin/gleisdreieckd")"

run_install "$H" --from "$T/r1"
check "reinstall: launcher up to date" grep -q 'is up to date' <<<"$OUT"
check "reinstall: engine untouched (no needless daemon restart)" test "$(inode "$H/.local/bin/gleisdreieckd")" = "$E_INO"

fake_release "$T/r2" 0.2.0
run_install "$H" --from "$T/r2"
check "upgrade succeeds" test "$RC" = 0
check "upgrade: engine replaced by a new inode" test "$(inode "$H/.local/bin/gleisdreieckd")" != "$E_INO"
check "upgrade: engine is 0.2.0" grep -q '"version":"0.2.0"' <<<"$("$H/.local/bin/gleisdreieckd" print-meta)"
check "upgrade: launcher hash unchanged" test "$(sha "$H/.local/bin/gleisdreieck-daemon")" = "$L_SHA"
check "upgrade: launcher inode unchanged (never rewritten)" test "$(inode "$H/.local/bin/gleisdreieck-daemon")" = "$L_INO"

# A gopackagesdriver of the user's own is never replaced.
H5="$T/home5"; mkdir -p "$H5/.local/bin"
printf '#!/bin/sh\necho mine\n' > "$H5/.local/bin/gopackagesdriver"; chmod 0755 "$H5/.local/bin/gopackagesdriver"
run_install "$H5" --from "$T/r1"
check "own gopackagesdriver kept" grep -q 'echo mine' "$H5/.local/bin/gopackagesdriver"
check "own gopackagesdriver: warned" grep -q 'keeping your own' <<<"$OUT"

# A different launcher (cargo-built, hand-copied) is kept unless --force-launcher.
H2="$T/home2"; mkdir -p "$H2/.local/bin"
printf '#!/bin/sh\n# cargo-built launcher\nexec "$(dirname "$0")/gleisdreieckd" "$@"\n' > "$H2/.local/bin/gleisdreieck-daemon"
chmod 0755 "$H2/.local/bin/gleisdreieck-daemon"
OWN="$(sha "$H2/.local/bin/gleisdreieck-daemon")"
run_install "$H2" --from "$T/r1"
check "different launcher: install succeeds" test "$RC" = 0
check "different launcher: kept" test "$(sha "$H2/.local/bin/gleisdreieck-daemon")" = "$OWN"
check "different launcher: warning" grep -q 'keeping the existing launcher' <<<"$OUT"
check "different launcher: engine installed" test -x "$H2/.local/bin/gleisdreieckd"
run_install "$H2" --from "$T/r1" --force-launcher
check "--force-launcher replaces it" test "$(sha "$H2/.local/bin/gleisdreieck-daemon")" = "$L_SHA"
check "--force-launcher prints the re-approval note" grep -q 'approve .process:gleisdreieck-daemon. again' <<<"$OUT"

# A launcher symlink (e.g. into another install) counts as present.
H3="$T/home3"; mkdir -p "$H3/.local/bin"
ln -s "$H2/.local/bin/gleisdreieck-daemon" "$H3/.local/bin/gleisdreieck-daemon"
run_install "$H3" --from "$T/r1"
check "symlinked identical launcher left alone" test -L "$H3/.local/bin/gleisdreieck-daemon"

# Checksums and inputs.
H4="$T/home4"; mkdir -p "$H4"
cp -R "$T/r1" "$T/r1bad"
printf 'x' >> "$T/r1bad/gleisdreieck-daemon-0.1.0-$HOST_TRIPLE.tar.gz"
run_install "$H4" --from "$T/r1bad"
check "checksum mismatch rejected" test "$RC" = 1
check "checksum mismatch: message" grep -q 'does not match SHA256SUMS' <<<"$OUT"
check "checksum mismatch: nothing installed" test ! -e "$H4/.local/bin/gleisdreieckd"
run_install "$H4" --from "$T/r1/gleisdreieck-daemon-0.1.0-$HOST_TRIPLE.tar.gz" --bin-dir "$H4/my bin"
check "--from tarball + --bin-dir with a space" test "$RC" = 0 -a -x "$H4/my bin/gleisdreieckd"
run_install "$H4" --from "$T/r1/gleisdreieck-daemon-0.1.0-$HOST_TRIPLE.tar.gz" --version 9.9.9
check "--from tarball with another --version rejected" test "$RC" = 1
run_install "$H4" --from "$T/r1" --target riscv64-unknown-linux-gnu
check "missing triple rejected" grep -q 'lists no tarball for riscv64' <<<"$OUT"
run_install "$H4" --base-url "file://$T/nowhere" --version 0.1.0
check "download failure reported" grep -q 'download of SHA256SUMS of daemon-v0.1.0 failed' <<<"$OUT"
mkdir -p "$T/mirror/daemon-v0.1.0" && cp "$T/r1"/* "$T/mirror/daemon-v0.1.0/"
H5="$T/home5"; mkdir -p "$H5"
run_install "$H5" --base-url "file://$T/mirror" --version daemon-v0.1.0
check "download from --base-url (file://) with --version daemon-v…" test "$RC" = 0 -a -x "$H5/.local/bin/gleisdreieckd"
run_install "$H5" --base-url "file://$T/mirror"
check "--base-url without --version rejected" grep -q -- '--version is required' <<<"$OUT"
run_install "$H5" --bogus
check "unknown option → exit 2" test "$RC" = 2

# Engine that does not run → error.
fake_release "$T/r3" 0.3.0
H6="$T/home6"; mkdir -p "$H6"
(cd "$T/stage-0.3.0-v1" && printf '#!/bin/sh\nexit 1\n' > "gleisdreieck-daemon-0.3.0-$HOST_TRIPLE/bin/gleisdreieckd" \
    && COPYFILE_DISABLE=1 tar -czf "$T/r3/gleisdreieck-daemon-0.3.0-$HOST_TRIPLE.tar.gz" "gleisdreieck-daemon-0.3.0-$HOST_TRIPLE")
(cd "$T/r3" && shasum -a 256 ./*.tar.gz | sed 's#  \./#  #' > SHA256SUMS)
run_install "$H6" --from "$T/r3"
check "broken engine detected" grep -q 'does not run' <<<"$OUT"

# umask 002 (user-private-group distributions) / an existing g+w directory: the launcher would refuse the engine
# there (§3.1), so install.sh must leave the directory without group/other write permission.
perm_bits() { stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"; }
H9="$T/home9"; mkdir -p "$H9"
set +e
OUT="$(env -i HOME="$H9" PATH="/usr/bin:/bin:/usr/sbin:/sbin" TMPDIR="$T" sh -c 'umask 002; exec sh "$1" --from "$2"' sh "$INSTALL" "$T/r1" 2>&1)"; RC=$?
set -e
check "umask 002: install succeeds" test "$RC" = 0
check "umask 002: bin dir created 0755" test "$(perm_bits "$H9/.local/bin")" = 755
H10="$T/home10"; mkdir -p "$H10/.local/bin"; chmod 0775 "$H10/.local/bin"
run_install "$H10" --from "$T/r1"
check "existing g+w bin dir: install succeeds" test "$RC" = 0
check "existing g+w bin dir: tightened to 0755" test "$(perm_bits "$H10/.local/bin")" = 755
check "existing g+w bin dir: says so" grep -q 'Removed group/other write permission' <<<"$OUT"

run_install "$H" --uninstall
check "--uninstall removes both binaries" test ! -e "$H/.local/bin/gleisdreieck-daemon" -a ! -e "$H/.local/bin/gleisdreieckd"
check "--uninstall removes the gopls shim" test ! -e "$H/.local/bin/gopackagesdriver"

# ---------------------------------------------------------------------------------------------------------------------
echo "== install.sh: service units"

WS="$T/my ws & \"q\" <x> 100%\$HOME"
mkdir -p "$WS" "$T/alias dir"
touch "$WS/MODULE.bazel"
WSC="$(cd "$WS" && pwd -P)"
H7="$T/home7"; mkdir -p "$H7"
run_install "$H7" --print-service --os darwin --workspace "$WS" --alias "$T/alias dir" --trust
check "launchd: rendered" test "$RC" = 0
printf '%s\n' "$OUT" > "$T/unit.plist"
check "launchd: plutil -lint" plutil -lint -s "$T/unit.plist"
if command -v plutil >/dev/null 2>&1; then
    plutil -convert json -o "$T/unit.json" "$T/unit.plist"
    got="$(python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print("\n".join(d["ProgramArguments"])); print(d["Label"]); print(d["KeepAlive"]["SuccessfulExit"], d["RunAtLoad"])' "$T/unit.json")"
    want="$H7/.local/bin/gleisdreieck-daemon
serve
--workspace
$WSC
--alias
$WSC
--alias
$T/alias dir
--foreground
--idle-exit
0
--trust"
    check "launchd: ProgramArguments survive XML escaping exactly" test "$(printf '%s' "$got" | sed '$d' | sed '$d')" = "$want"
    check "launchd: label org.gleisdreieck.daemon.<12 hex>" grep -qE '^org\.gleisdreieck\.daemon\.[0-9a-f]{12}$' <<<"$(printf '%s' "$got" | tail -2 | head -1)"
    check "launchd: restart only on failure, run at load" test "$(printf '%s' "$got" | tail -1)" = "False True"
    check "launchd: PATH has the bin dir first" python3 -I -c 'import json,sys; p=json.load(open(sys.argv[1]))["EnvironmentVariables"]["PATH"]; sys.exit(0 if p.startswith(sys.argv[2]+":") else 1)' "$T/unit.json" "$H7/.local/bin"
fi

run_install "$H7" --print-service --os linux --workspace "$WS"
check "systemd: rendered" test "$RC" = 0
exec_line="$(grep '^ExecStart=' <<<"$OUT")"
q() { printf '"%s"' "$(printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/%/%%/g' -e 's/\$/$$/g')"; }
want_exec="ExecStart=$(q "$H7/.local/bin/gleisdreieck-daemon") \"serve\" \"--workspace\" $(q "$WSC") \"--alias\" $(q "$WSC") \"--foreground\" \"--idle-exit\" \"0\""
check "systemd: ExecStart quoted (\" \\\\ %% \$\$)" test "$exec_line" = "$want_exec"
check "systemd: % and \$ escaped" grep -q '100%%\$\$HOME' <<<"$exec_line"
check "systemd: Restart=on-failure" grep -qx 'Restart=on-failure' <<<"$OUT"
check "systemd: Environment PATH quoted" grep -q '^Environment="PATH=' <<<"$OUT"
check "systemd: WantedBy=default.target" grep -qx 'WantedBy=default.target' <<<"$OUT"
# Environment= expands % specifiers but not $: a $ in PATH stays single there (ExecStart= doubles it).
set +e
OUT="$(env -i HOME="$H7" PATH='/usr/bin:/bin:/opt/a$b%c' TMPDIR="$T" sh "$INSTALL" --print-service --os linux --workspace "$WS" 2>&1)"
set -e
check "systemd: Environment= keeps \$ single, doubles %" grep -qF '/opt/a$b%%c"' <<<"$(grep '^Environment=' <<<"$OUT")"
run_install "$H7" --print-service --os linux --workspace "$WS"
same_slug() { [ "$(grep -o 'gleisdreieck-daemon ([0-9a-f]*)' <<<"$OUT")" = "gleisdreieck-daemon ($(printf '%s' "$WSC" | shasum -a 256 | cut -c1-12))" ]; }
check "systemd: slug = sha256(canonical workspace)[:12]" same_slug

# --service --no-start writes the unit (after installing the binaries) and --uninstall-service removes it.
fake_release "$T/r4" 0.1.0
H8="$T/home8"; mkdir -p "$H8"
run_install "$H8" --from "$T/r4" --service --no-start --workspace "$WS" --os darwin
SLUG="$(printf '%s' "$WSC" | shasum -a 256 | cut -c1-12)"
check "--service --no-start: plist written" test -f "$H8/Library/LaunchAgents/org.gleisdreieck.daemon.$SLUG.plist"
run_install "$H8" --uninstall
check "--uninstall warns about a remaining service" grep -q 'service left in place' <<<"$OUT"
run_install "$H8" --uninstall-service --workspace "$WS" --os darwin
check "--uninstall-service removes the plist" test ! -e "$H8/Library/LaunchAgents/org.gleisdreieck.daemon.$SLUG.plist"
run_install "$H8" --from "$T/r4" --service --no-start --workspace "$WS" --os linux
check "--service --no-start (linux): unit written" test -f "$H8/.config/systemd/user/gleisdreieck-daemon-$SLUG.service"
run_install "$H8" --service --workspace "$T/does-not-exist" --from "$T/r4" --no-start
check "--service with a missing workspace fails" test "$RC" = 1
run_install "$H8" --print-service
check "--print-service without --workspace fails" grep -q -- '--workspace DIR is required' <<<"$OUT"

echo
echo "passed $PASS, failed $FAIL"
[ "$FAIL" = 0 ]
