#!/bin/sh
# install.sh — installs gleisdreieck-daemon (docs/DESIGN-v3-daemon.md §9.1, §9.5; docs/daemon-install.md; WP28).
#
#   curl -fsSL https://github.com/siriusfreak/gleisdreieck/releases/latest/download/install.sh | sh
#   sh install.sh [options]
#
# Installs the launcher `gleisdreieck-daemon` and the engine `gleisdreieckd` side by side into ~/.local/bin (the
# launcher finds the engine next to itself), plus `gopackagesdriver`, the shim through which gopls finds the Bazel
# packages driver of a synced workspace without any IDE setting. The launcher is the file OpenIDEA pins by hash, so it is installed only
# when absent (or when it is an older official launcher); the engine is always brought to the release's version.
#
# Options:
#   --version V          daemon release to install (default: the newest daemon-v* release of --repo)
#   --from PATH          install from a local release: a directory with the tarballs and SHA256SUMS, or one
#                        gleisdreieck-daemon-<ver>-<triple>.tar.gz (checked against a SHA256SUMS next to it)
#   --bin-dir DIR        install directory (default: ~/.local/bin)
#   --repo OWNER/NAME    GitHub repository of the releases (default: siriusfreak/gleisdreieck)
#   --base-url URL       download base (default: https://github.com/<repo>/releases/download)
#   --target TRIPLE      platform (default: detected; aarch64/x86_64 apple-darwin or unknown-linux-gnu)
#   --force-launcher     replace an existing, different launcher (you must then approve it again in the IDE)
#   --add-to-path        when your login shell does not find the launcher (OpenIDEA resolves process: programs on the
#                        PATH of your login shell), append `export PATH="<bin-dir>:$PATH"` to your login profile
#                        (~/.zprofile for zsh; for bash the first of ~/.bash_profile, ~/.bash_login, ~/.profile
#                        that exists, as bash reads it; for fish `set -gx PATH …` in
#                        ~/.config/fish/conf.d/gleisdreieck.fish; else ~/.profile); once
#   --service            also install a per-user service for --workspace (launchd agent on macOS, systemd user unit
#                        on Linux) running `gleisdreieck-daemon serve`: the plugin then needs only the ipc: grant
#   --workspace DIR      the Bazel workspace of --service, --uninstall-service, --print-service
#   --alias DIR          another project root (a subdirectory you open in the IDE) served by the service; repeatable
#   --trust              service: index the workspace even before an IDE window opens it (serve --trust)
#   --no-start           service: write the unit file only
#   --print-service      print the unit for --workspace and exit (for hand-written units)
#   --uninstall-service  stop and remove the service of --workspace (the binaries stay)
#   --uninstall          remove gleisdreieck-daemon and gleisdreieckd from --bin-dir
#   --os darwin|linux    service flavour (default: this system; for --print-service)
#   -h, --help
#
# Exit: 0 ok, 1 error, 2 usage.
set -eu

REPO="${GLEISDREIECK_REPO:-siriusfreak/gleisdreieck}"
VERSION="${GLEISDREIECK_VERSION:-}"
BIN_DIR="${GLEISDREIECK_BIN_DIR:-$HOME/.local/bin}"
BASE_URL="" FROM="" TARGET="" FORCE_LAUNCHER=0 ADD_TO_PATH=0 SERVICE=0 WORKSPACE="" ALIASES="" TRUST=0 NO_START=0
PRINT_SERVICE=0 UNINSTALL_SERVICE=0 UNINSTALL=0 OS=""
LAUNCHER=gleisdreieck-daemon
ENGINE=gleisdreieckd
SHIM=gopackagesdriver
SHIM_MARKER="gleisdreieck-gopackagesdriver-shim"
LABEL_PREFIX=org.gleisdreieck.daemon
# sha256 of official launchers older than the one in this release (launcher-v1 has none). A launcher listed here is
# replaced; any other different launcher (cargo-built, hand-copied) is kept so that its IDE approval stays valid.
KNOWN_OLD_LAUNCHERS=""   # space-separated

say() { printf '%s\n' "$*"; }
warn() { printf 'install.sh: warning: %s\n' "$*" >&2; }
die() { printf 'install.sh: error: %s\n' "$*" >&2; exit 1; }
usage() { sed -n '2,/^set -eu/p' "$0" 2>/dev/null | sed '$d' | sed 's/^# \{0,1\}//' >&2; exit 2; }

while [ $# -gt 0 ]; do
    case "$1" in
        --version) VERSION="${2:?--version needs a value}"; VERSION="${VERSION#daemon-v}"; VERSION="${VERSION#v}"; shift 2 ;;
        --from) FROM="${2:?--from needs a path}"; shift 2 ;;
        --bin-dir) BIN_DIR="${2:?--bin-dir needs a value}"; shift 2 ;;
        --repo) REPO="${2:?--repo needs a value}"; shift 2 ;;
        --base-url) BASE_URL="${2:?--base-url needs a value}"; shift 2 ;;
        --target) TARGET="${2:?--target needs a value}"; shift 2 ;;
        --force-launcher) FORCE_LAUNCHER=1; shift ;;
        --add-to-path) ADD_TO_PATH=1; shift ;;
        --service) SERVICE=1; shift ;;
        --workspace) WORKSPACE="${2:?--workspace needs a directory}"; shift 2 ;;
        --alias) ALIASES="$ALIASES${2:?--alias needs a directory}
"; shift 2 ;;
        --trust) TRUST=1; shift ;;
        --no-start) NO_START=1; shift ;;
        --print-service) PRINT_SERVICE=1; shift ;;
        --uninstall-service) UNINSTALL_SERVICE=1; shift ;;
        --uninstall) UNINSTALL=1; shift ;;
        --os) OS="${2:?--os needs darwin or linux}"; shift 2 ;;
        -h|--help) usage ;;
        *) printf 'install.sh: unknown option %s\n' "$1" >&2; usage ;;
    esac
done
[ -n "$BASE_URL" ] || BASE_URL="https://github.com/$REPO/releases/download"
if [ -z "$OS" ]; then
    case "$(uname -s)" in
        Darwin) OS=darwin ;;
        Linux) OS=linux ;;
        *) die "unsupported system $(uname -s) (Windows: the plugin uses its in-IDE engine until the daemon supports it)" ;;
    esac
fi
case "$OS" in darwin|linux) ;; *) die "--os must be darwin or linux" ;; esac

# ---------------------------------------------------------------------------------------------------------------------
# Helpers

sha256_of() {
    if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d' ' -f1
    elif command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
    else die "neither shasum nor sha256sum is available"; fi
}

# The hash of NAME in a SHA256SUMS file (empty when absent).
sum_of() { awk -v n="$2" '{ f=$2; sub(/^\*/, "", f); if (f == n) { print $1; exit } }' "$1"; }

fetch() { # URL DEST
    case "$1" in
        https://*)
            if command -v curl >/dev/null 2>&1; then curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 -o "$2" "$1"
            elif command -v wget >/dev/null 2>&1; then wget -q --https-only -O "$2" "$1"
            else die "curl or wget is needed to download $1"; fi ;;
        *) curl -fsSL -o "$2" "$1" ;;
    esac
}

# Absolute, symlink-free path of an existing directory.
canon_dir() { (cd "$1" 2>/dev/null && pwd -P) || die "not a directory: $1"; }

detect_target() {
    os="$(uname -s)" arch="$(uname -m)"
    case "$arch" in arm64|aarch64) arch=aarch64 ;; x86_64|amd64) arch=x86_64 ;; *) die "unsupported CPU $arch" ;; esac
    case "$os" in
        Darwin)
            # A shell under Rosetta reports x86_64 on Apple Silicon; install the native engine anyway.
            if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
                arch=aarch64
            fi
            echo "$arch-apple-darwin" ;;
        Linux)
            if ldd --version 2>&1 | grep -qi musl; then
                die "musl-based Linux is not supported by the release binaries; build from source (docs/daemon-install.md)"
            fi
            echo "$arch-unknown-linux-gnu" ;;
        *) die "unsupported system $os" ;;
    esac
}

workspace_slug() { printf '%s' "$1" | (shasum -a 256 2>/dev/null || sha256sum) | cut -c1-12; }

xml_escape() { printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g'; }

# One systemd-quoted word for ExecStart=: "…" with \ " escaped, % → %%, $ → $$ (ExecStart= expands $VAR).
sd_quote() { printf '"%s"' "$(printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/%/%%/g' -e 's/\$/$$/g')"; }
# The same for Environment=, which expands % specifiers but not $ ("$" has no special meaning there).
sd_quote_env() { printf '"%s"' "$(printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/%/%%/g')"; }

# Replaces @KEY@ placeholders with $GD_<KEY> (literal, no escape processing) and the line "@ARGS@" with $GD_ARGS.
gd_fill() {
    awk '
    function rep(s, k, v,   i, out) {
        out = ""
        while ((i = index(s, k)) > 0) { out = out substr(s, 1, i - 1) v; s = substr(s, i + length(k)) }
        return out s
    }
    {
        if ($0 == "@ARGS@") { printf "%s", ENVIRON["GD_ARGS"]; next }
        line = $0
        line = rep(line, "@LABEL@", ENVIRON["GD_LABEL"]); line = rep(line, "@PATH@", ENVIRON["GD_PATH"])
        line = rep(line, "@LOG@", ENVIRON["GD_LOG"]); line = rep(line, "@SLUG@", ENVIRON["GD_SLUG"])
        line = rep(line, "@REPO@", ENVIRON["GD_REPO"]); line = rep(line, "@EXEC@", ENVIRON["GD_EXEC"])
        line = rep(line, "@PATHENV@", ENVIRON["GD_PATHENV"])
        print line
    }'
}

# The templates below are kept identical to packaging/service/*.in (checked by packaging/tests/run.sh).
launchd_template() {
cat <<'GD_TEMPLATE'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- gleisdreieck-daemon as a launchd user agent (docs/daemon-install.md); written by install.sh (service option). -->
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>@LABEL@</string>
  <key>ProgramArguments</key>
  <array>
@ARGS@
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>@PATH@</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ThrottleInterval</key>
  <integer>30</integer>
  <key>StandardOutPath</key>
  <string>@LOG@</string>
  <key>StandardErrorPath</key>
  <string>@LOG@</string>
</dict>
</plist>
GD_TEMPLATE
}

systemd_template() {
cat <<'GD_TEMPLATE'
# gleisdreieck-daemon as a systemd user unit (docs/daemon-install.md; written by install.sh --service).
# Remote dev boxes: `loginctl enable-linger $USER` keeps it running after logout.
[Unit]
Description=gleisdreieck-daemon (@SLUG@)
Documentation=https://github.com/@REPO@/blob/main/docs/daemon-install.md

[Service]
Type=simple
ExecStart=@EXEC@
Environment=@PATHENV@
Restart=on-failure
RestartSec=30

[Install]
WantedBy=default.target
GD_TEMPLATE
}

# ---------------------------------------------------------------------------------------------------------------------
# Service (no-process: path, §9.5 item 6)

# Sets WS (canonical workspace), SLUG, LABEL, UNIT_FILE, LOG_FILE.
service_names() {
    [ -n "$WORKSPACE" ] || die "--workspace DIR is required"
    WS="$(canon_dir "$WORKSPACE")"
    case "$WS" in *'
'*) die "workspace paths with newlines are not supported" ;; esac
    SLUG="$(workspace_slug "$WS")"
    LABEL="$LABEL_PREFIX.$SLUG"
    if [ "$OS" = darwin ]; then
        UNIT_FILE="$HOME/Library/LaunchAgents/$LABEL.plist"
        LOG_FILE="$HOME/Library/Logs/gleisdreieck-daemon/$SLUG.log"
    else
        UNIT_FILE="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/gleisdreieck-daemon-$SLUG.service"
        LOG_FILE=""
    fi
}

# The service argv (one per line): launcher serve --workspace WS --alias WS [--alias A]… --foreground --idle-exit 0.
service_argv() {
    printf '%s\n' "$BIN_DIR/$LAUNCHER" serve --workspace "$WS" --alias "$WS"
    printf '%s' "$ALIASES" | while IFS= read -r a; do
        [ -n "$a" ] || continue
        printf '%s\n' --alias "$a"
    done
    printf '%s\n' --foreground --idle-exit 0
    if [ "$TRUST" = 1 ]; then printf '%s\n' --trust; fi
}

# The service PATH: this shell's PATH with the install directory first (the daemon resolves bazel on it, §8.3).
service_path() {
    case ":$PATH:" in *":$BIN_DIR:"*) printf '%s' "$PATH" ;; *) printf '%s' "$BIN_DIR:$PATH" ;; esac
}

render_service() {
    GD_REPO="$REPO" GD_SLUG="$SLUG" GD_LABEL="$(xml_escape "$LABEL")" GD_LOG="$(xml_escape "$LOG_FILE")"
    if [ "$OS" = darwin ]; then
        GD_PATH="$(xml_escape "$(service_path)")"
        GD_ARGS="$(service_argv | while IFS= read -r a; do printf '    <string>%s</string>\n' "$(xml_escape "$a")"; done)
"
        export GD_REPO GD_SLUG GD_LABEL GD_LOG GD_PATH GD_ARGS
        launchd_template | gd_fill
    else
        GD_EXEC="$(service_argv | { first=1; while IFS= read -r a; do
            if [ $first = 1 ]; then first=0; else printf ' '; fi; sd_quote "$a"; done; })"
        GD_PATHENV="$(sd_quote_env "PATH=$(service_path)")"
        export GD_REPO GD_SLUG GD_EXEC GD_PATHENV
        systemd_template | gd_fill
    fi
}

# Waits up to 10 s for `status` to report a running daemon for WS.
wait_running() {
    i=0
    while [ $i -lt 50 ]; do
        case "$("$BIN_DIR/$LAUNCHER" status --project "$WS" </dev/null 2>/dev/null || true)" in
            *'"running":true'*) return 0 ;;
        esac
        sleep 0.2 2>/dev/null || sleep 1
        i=$((i + 1))
    done
    return 1
}

install_service() {
    service_names
    [ -x "$BIN_DIR/$LAUNCHER" ] || die "$BIN_DIR/$LAUNCHER is not installed"
    found=0
    for m in MODULE.bazel REPO.bazel WORKSPACE WORKSPACE.bazel WORKSPACE.bzlmod; do
        if [ -e "$WS/$m" ]; then found=1; fi
    done
    [ $found = 1 ] || warn "$WS has no MODULE.bazel/REPO.bazel/WORKSPACE file; the daemon serves Bazel workspace roots"
    mkdir -p "$(dirname "$UNIT_FILE")"
    tmp="$UNIT_FILE.tmp.$$"
    render_service > "$tmp"
    mv -f "$tmp" "$UNIT_FILE"
    say "Service unit: $UNIT_FILE"
    if [ "$NO_START" = 1 ]; then return 0; fi
    # A daemon started by the IDE (`ensure`) would make the service's `serve` exit with already_running.
    "$BIN_DIR/$LAUNCHER" stop --project "$WS" >/dev/null 2>&1 || true
    if [ "$OS" = darwin ]; then
        mkdir -p "$(dirname "$LOG_FILE")"
        uid="$(id -u)"
        launchctl bootout "gui/$uid/$LABEL" >/dev/null 2>&1 || true
        launchctl enable "gui/$uid/$LABEL" >/dev/null 2>&1 || true
        launchctl bootstrap "gui/$uid" "$UNIT_FILE" || die "launchctl bootstrap gui/$uid $UNIT_FILE failed"
    else
        command -v systemctl >/dev/null 2>&1 || die "systemctl not found; start '$BIN_DIR/$LAUNCHER serve --workspace $WS' another way"
        unit="$(basename "$UNIT_FILE")"
        systemctl --user daemon-reload
        systemctl --user enable "$unit" >/dev/null
        systemctl --user restart "$unit"
        if command -v loginctl >/dev/null 2>&1 \
            && [ "$(loginctl show-user "$(id -un)" --property=Linger --value 2>/dev/null || echo yes)" = no ]; then
            say "Note: run 'loginctl enable-linger $(id -un)' to keep the daemon running after you log out (SSH boxes)."
        fi
    fi
    if wait_running; then
        say "The daemon serves $WS. In the IDE only the ipc: grant is needed (no process:gleisdreieck-daemon)."
    else
        warn "the service did not answer within 10 s; see $( [ "$OS" = darwin ] && echo "$LOG_FILE" || echo "journalctl --user -u $(basename "$UNIT_FILE")" )"
        exit 1
    fi
}

uninstall_service() {
    service_names
    if [ "$OS" = darwin ]; then
        launchctl bootout "gui/$(id -u)/$LABEL" >/dev/null 2>&1 || true
    elif command -v systemctl >/dev/null 2>&1; then
        systemctl --user disable --now "$(basename "$UNIT_FILE")" >/dev/null 2>&1 || true
    fi
    if [ -e "$UNIT_FILE" ]; then rm -f "$UNIT_FILE"; say "Removed $UNIT_FILE"; else say "No service for $WS"; fi
    if [ "$OS" = linux ] && command -v systemctl >/dev/null 2>&1; then systemctl --user daemon-reload >/dev/null 2>&1 || true; fi
}

# ---------------------------------------------------------------------------------------------------------------------
# Binaries

# Atomically puts SRC at DEST (a new inode: a running daemon keeps its old engine until it re-execs, §3.6).
put() {
    tmp="$(dirname "$2")/.$(basename "$2").tmp.$$"
    cp "$1" "$tmp"
    chmod 0755 "$tmp"
    if [ "$OS" = darwin ]; then xattr -d com.apple.quarantine "$tmp" >/dev/null 2>&1 || true; fi
    mv -f "$tmp" "$2"
}

# The launcher only runs an engine whose directory is owned by the user (or root) and not group/world-writable
# (§3.1, §8.8). A directory made under umask 002 (user-private-group distributions) or an existing one with g+w
# would make every `ensure` fail with engine_missing: tighten it when it is ours, else refuse.
secure_bin_dir() {
    [ -n "$(find "$BIN_DIR" -prune \( -perm -020 -o -perm -002 \) 2>/dev/null)" ] || return 0
    if [ -n "$(find "$BIN_DIR" -prune -user "$(id -u)" 2>/dev/null)" ]; then
        chmod go-w "$BIN_DIR" || die "cannot remove group/other write permission from $BIN_DIR"
        say "Removed group/other write permission from $BIN_DIR (the launcher refuses engines in writable directories)"
    else
        die "$BIN_DIR is writable by other users and not owned by you; the launcher would refuse the engine there (use --bin-dir)"
    fi
}

# Sets TARBALL and SUMS (a SHA256SUMS that lists it), downloading when needed.
obtain_release() {
    name_prefix="gleisdreieck-daemon-"
    if [ -n "$FROM" ]; then
        if [ -d "$FROM" ]; then
            SUMS="$FROM/SHA256SUMS"
            [ -f "$SUMS" ] || die "$SUMS not found"
            if [ -z "$VERSION" ]; then
                VERSION="$(awk '{ f=$2; sub(/^\*/, "", f); print f }' "$SUMS" | sed -n "s/^${name_prefix}\(.*\)-$TARGET\.tar\.gz\$/\1/p" | head -1)"
                [ -n "$VERSION" ] || die "$SUMS lists no tarball for $TARGET"
            fi
            TARBALL="$FROM/$name_prefix$VERSION-$TARGET.tar.gz"
        else
            TARBALL="$FROM"
            SUMS="$(dirname "$FROM")/SHA256SUMS"
            [ -f "$SUMS" ] || die "$SUMS not found (needed to verify $FROM)"
            base="$(basename "$FROM")"
            case "$base" in "$name_prefix"*"-$TARGET.tar.gz") ;; *) die "$FROM is not a $TARGET release tarball" ;; esac
            v="${base#"$name_prefix"}"; v="${v%"-$TARGET.tar.gz"}"
            [ -z "$VERSION" ] || [ "$VERSION" = "$v" ] || die "$FROM is version $v, not $VERSION"
            VERSION="$v"
        fi
        [ -f "$TARBALL" ] || die "$TARBALL not found"
        return 0
    fi
    if [ -z "$VERSION" ]; then
        [ "$BASE_URL" = "https://github.com/$REPO/releases/download" ] || die "--version is required with --base-url"
        fetch "https://api.github.com/repos/$REPO/releases?per_page=50" "$WORK/releases.json" \
            || die "cannot list the releases of $REPO (use --version)"
        VERSION="$(tr ',' '\n' < "$WORK/releases.json" | sed -n 's/.*"tag_name": *"daemon-v\([^"]*\)".*/\1/p' | head -1)"
        [ -n "$VERSION" ] || die "no daemon-v* release found in $REPO"
    fi
    say "Downloading gleisdreieck-daemon $VERSION for $TARGET"
    SUMS="$WORK/SHA256SUMS"
    TARBALL="$WORK/$name_prefix$VERSION-$TARGET.tar.gz"
    fetch "$BASE_URL/daemon-v$VERSION/SHA256SUMS" "$SUMS" || die "download of SHA256SUMS of daemon-v$VERSION failed"
    fetch "$BASE_URL/daemon-v$VERSION/$(basename "$TARBALL")" "$TARBALL" \
        || die "download of $(basename "$TARBALL") failed (is $TARGET built for daemon-v$VERSION? else build from source)"
}

install_binaries() {
    [ -n "$TARGET" ] || TARGET="$(detect_target)"
    obtain_release
    name="$(basename "$TARBALL")"
    want="$(sum_of "$SUMS" "$name")"
    [ -n "$want" ] || die "$name is not listed in $SUMS"
    got="$(sha256_of "$TARBALL")"
    [ "$got" = "$want" ] || die "$name: sha256 $got does not match SHA256SUMS ($want)"
    mkdir -p "$WORK/x"
    tar -xzf "$TARBALL" -C "$WORK/x"
    top="$WORK/x/${name%.tar.gz}"
    [ -f "$top/bin/$LAUNCHER" ] && [ -f "$top/bin/$ENGINE" ] || die "$name does not contain bin/$LAUNCHER and bin/$ENGINE"
    (umask 022 && mkdir -p "$BIN_DIR") || die "cannot create $BIN_DIR"
    BIN_DIR="$(canon_dir "$BIN_DIR")"
    secure_bin_dir

    # Launcher: only when absent, identical, an older official launcher, or --force-launcher (§9.1, D21).
    new_l="$(sha256_of "$top/bin/$LAUNCHER")"
    dest_l="$BIN_DIR/$LAUNCHER"
    if [ ! -e "$dest_l" ] && [ ! -L "$dest_l" ]; then
        put "$top/bin/$LAUNCHER" "$dest_l"
        say "Installed the launcher $dest_l (sha256 $new_l)"
    else
        old_l="$(sha256_of "$dest_l" 2>/dev/null || echo none)"
        if [ "$old_l" = "$new_l" ]; then
            say "Launcher $dest_l is up to date (unchanged, your IDE approval stays valid)"
        elif [ "$FORCE_LAUNCHER" = 1 ] || case " $KNOWN_OLD_LAUNCHERS " in *" $old_l "*) true ;; *) false ;; esac; then
            put "$top/bin/$LAUNCHER" "$dest_l"
            say "Replaced the launcher $dest_l (sha256 $old_l -> $new_l)."
            say "OpenIDEA pins it by hash: approve 'process:gleisdreieck-daemon' again in Settings > Plugins."
        else
            warn "keeping the existing launcher $dest_l (sha256 $old_l, not this release's $new_l) so that its IDE approval stays valid; --force-launcher replaces it"
        fi
    fi

    # Engine: always the release's (unchanged when identical, so a running daemon does not restart for nothing).
    dest_e="$BIN_DIR/$ENGINE"
    if [ -f "$dest_e" ] && cmp -s "$top/bin/$ENGINE" "$dest_e"; then
        say "Engine $dest_e is already $VERSION"
    else
        put "$top/bin/$ENGINE" "$dest_e"
        say "Installed the engine $dest_e ($VERSION); running daemons switch to it when idle"
    fi

    # gopls' packages-driver shim (docs/daemon-install.md "Go"): gopls runs a `gopackagesdriver` it finds on PATH, which
    # hands Bazel workspaces synced by gleisdreieck to their .bazelbsp/gopackagesdriver.sh and everything else back
    # to `go list`. A different program of that name is never replaced.
    dest_g="$BIN_DIR/$SHIM"
    if [ -f "$dest_g" ] && ! grep -q "$SHIM_MARKER" "$dest_g" 2>/dev/null; then
        warn "keeping your own $dest_g (not gleisdreieck's); gopls runs it for every Go workspace"
    elif [ -f "$top/bin/$SHIM" ]; then
        if [ -f "$dest_g" ] && cmp -s "$top/bin/$SHIM" "$dest_g"; then
            say "gopls driver shim $dest_g is up to date"
        else
            put "$top/bin/$SHIM" "$dest_g"
            say "Installed the gopls driver shim $dest_g"
        fi
    elif "$dest_e" install-gopackagesdriver --bin-dir "$BIN_DIR" >/dev/null 2>&1; then
        say "Installed the gopls driver shim $dest_g"
    fi

    meta="$("$dest_l" print-meta 2>&1 || true)"
    case "$meta" in
        *'"ok":true'*) ;;
        *) die "the installed daemon does not run: $meta" ;;
    esac
    case "$meta" in *"\"version\":\"$VERSION\""*) ;; *) warn "print-meta reports $meta (expected version $VERSION)" ;; esac

    on_path="$(command -v "$LAUNCHER" 2>/dev/null || true)"
    case ":$PATH:" in
        *":$BIN_DIR:"*)
            if [ -n "$on_path" ] && [ "$on_path" != "$dest_l" ]; then
                warn "another $LAUNCHER comes first on PATH: $on_path (the IDE approves the one it finds on PATH)"
            fi ;;
    esac
    ide_path_hint "$dest_l"
    say ""
    say "Install gleisdreieck-daemon first, then install or update the plugin. If the plugin was installed first,"
    say "choose $dest_l for 'process:gleisdreieck-daemon' in Settings > Plugins (Choose executable...)"
    say "(docs/daemon-install.md)."
}

# The login shell's name (zsh, bash, fish, …).
login_shell_name() {
    basename "${SHELL:-/bin/sh}"
}

# The login profile --add-to-path writes to: the file the login shell reads (bash reads only the first of
# ~/.bash_profile, ~/.bash_login, ~/.profile that exists; fish reads every file in conf.d).
login_profile() {
    case "$(login_shell_name)" in
        zsh) printf '%s' "${ZDOTDIR:-$HOME}/.zprofile" ;;
        bash)
            for f in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do
                if [ -f "$f" ]; then printf '%s' "$f"; return 0; fi
            done
            printf '%s' "$HOME/.profile" ;;
        fish) printf '%s' "${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/gleisdreieck.fish" ;;
        *) printf '%s' "$HOME/.profile" ;;
    esac
}

# The line --add-to-path appends to the login profile (fish has no `export`).
path_line() {
    case "$(login_shell_name)" in
        fish) printf 'set -gx PATH "%s" %sPATH  # gleisdreieck install.sh' "$BIN_DIR" '$' ;;
        *) printf 'export PATH="%s:%sPATH"  # gleisdreieck install.sh' "$BIN_DIR" '$' ;;
    esac
}

# Prints what `command -v $LAUNCHER` finds in your login shell, the way OpenIDEA reads PATH (`$SHELL -ilc`, at most
# 10 s, no terminal); prints `?` when the shell cannot be asked.
login_shell_finds() {
    sh_bin="${SHELL:-}"
    if [ -z "$sh_bin" ] || [ ! -x "$sh_bin" ]; then printf '?'; return 0; fi
    out="$WORK/login-shell"
    : > "$out"
    case "$(login_shell_name)" in
        # fish: command substitution is `(…)` (`$(…)` only since fish 3.4).
        fish) query="printf '__GD__%s__GD__' (command -v $LAUNCHER 2>/dev/null)" ;;
        *) query="printf '__GD__%s__GD__' \"\$(command -v $LAUNCHER 2>/dev/null)\"" ;;
    esac
    "$sh_bin" -ilc "$query" </dev/null >"$out" 2>/dev/null &
    pid=$!
    n=0
    while kill -0 "$pid" 2>/dev/null; do
        n=$((n + 1))
        if [ "$n" -gt 100 ]; then kill "$pid" 2>/dev/null; printf '?'; return 0; fi
        sleep 0.1
    done
    wait "$pid" 2>/dev/null || true
    found="$(sed -n 's/.*__GD__\(.*\)__GD__.*/\1/p' "$out" | tail -1)"
    if grep -q '__GD__' "$out"; then printf '%s' "$found"; else printf '?'; fi
}

# OpenIDEA starts `process:` programs it found on the PATH of your login shell when you allowed the permission. A
# directory that only an interactive non-login rc file adds, or none at all, leaves the permission without a program
# (OpenIDEA's log: "process:gleisdreieck-daemon: gleisdreieck-daemon was not found on PATH") and the plugin uses its
# in-IDE engine. Checks that and says what to do; --add-to-path fixes the profile.
ide_path_hint() {
    dest="$1"
    found="$(login_shell_finds)"
    if [ -n "$found" ] && [ "$found" != "?" ] && [ -d "$(dirname "$found")" ]; then
        found="$(cd "$(dirname "$found")" && pwd -P)/$(basename "$found")"
    fi
    if [ "$found" = "$dest" ]; then
        say "Your login shell finds $dest: OpenIDEA does too (after its next start)."
        return 0
    fi
    if [ -n "$found" ] && [ "$found" != "?" ]; then
        warn "your login shell finds another $LAUNCHER first: $found (OpenIDEA approves that one)"
        return 0
    fi
    profile="$(login_profile)"
    line="$(path_line)"
    if [ "$found" = "?" ]; then
        say ""
        say "Could not ask your login shell (\$SHELL=${SHELL:-unset}) whether it finds $LAUNCHER."
    elif [ "$ADD_TO_PATH" = 1 ]; then
        if grep -qF "$line" "$profile" 2>/dev/null; then
            say "$profile already adds $BIN_DIR to PATH"
        else
            mkdir -p "$(dirname "$profile")"
            printf '\n%s\n' "$line" >> "$profile"
            say "Added $BIN_DIR to PATH in $profile"
        fi
        say "Quit and reopen OpenIDEA twice (it starts with the PATH it cached last time), or choose the file now:"
    else
        say ""
        say "OpenIDEA will not find $LAUNCHER: $BIN_DIR is not on the PATH of your login shell, which OpenIDEA uses"
        say "to resolve 'process:gleisdreieck-daemon' (adding it only to an interactive rc file such as ~/.zshrc"
        say "or ~/.bashrc, or to the rc file of another shell, is not enough)."
        say "Either run install.sh again with --add-to-path (adds to $profile:"
        say "  $line"
        say "then quit and reopen OpenIDEA twice), or choose the file once in OpenIDEA:"
    fi
    say "  Settings > Plugins > Bazel (gleisdreieck) > process:gleisdreieck-daemon > Choose executable... > $dest"
    say "then run 'Bazel: Connect to Daemon'."
}

uninstall_binaries() {
    for f in "$BIN_DIR/$LAUNCHER" "$BIN_DIR/$ENGINE"; do
        if [ -e "$f" ] || [ -L "$f" ]; then rm -f "$f"; say "Removed $f"; fi
    done
    if grep -q "$SHIM_MARKER" "$BIN_DIR/$SHIM" 2>/dev/null; then rm -f "$BIN_DIR/$SHIM"; say "Removed $BIN_DIR/$SHIM"; fi
    if [ "$OS" = darwin ]; then
        for p in "$HOME/Library/LaunchAgents/$LABEL_PREFIX".*.plist; do
            [ -e "$p" ] && warn "service left in place: $p (install.sh --uninstall-service --workspace <dir>)"
        done
    else
        for p in "${XDG_CONFIG_HOME:-$HOME/.config}"/systemd/user/gleisdreieck-daemon-*.service; do
            [ -e "$p" ] && warn "service left in place: $p (install.sh --uninstall-service --workspace <dir>)"
        done
    fi
    return 0
}

# ---------------------------------------------------------------------------------------------------------------------

# Everything runs from main, called on the last line, so that `curl … | sh` has read the whole script before any
# command runs (no child can consume the rest of it from stdin).
main() {
    WORK="$(mktemp -d "${TMPDIR:-/tmp}/gleisdreieck-install.XXXXXX")"
    trap 'rm -rf "$WORK"' EXIT
    trap 'exit 1' INT TERM
    if [ "$PRINT_SERVICE" = 1 ]; then
        BIN_DIR="$(mkdir -p "$BIN_DIR" && canon_dir "$BIN_DIR")"
        service_names
        render_service
        return 0
    fi
    if [ "$UNINSTALL_SERVICE" = 1 ]; then uninstall_service; return 0; fi
    if [ "$UNINSTALL" = 1 ]; then uninstall_binaries; return 0; fi
    install_binaries
    if [ "$SERVICE" = 1 ]; then install_service; fi
    return 0
}

main </dev/null
