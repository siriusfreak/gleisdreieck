#!/usr/bin/env bash
# release-daemon.sh — local release builds of gleisdreieck-daemon (docs/DESIGN-v3-daemon.md §9.1, §8.8, §16.6; WP28).
#
# There is no GitHub Actions pipeline (§16.6 item 2): releases are built on this machine and uploaded with `gh release`
# by the integrator only. This script never uploads, tags or commits anything; it prints the `gh` commands instead.
#
#   scripts/release-daemon.sh launcher [options]   the launcher assets, ONCE (launcher-v1, D21/E-13):
#                                                  gleisdreieck-daemon-launcher-<triple> + SHA256SUMS
#   scripts/release-daemon.sh daemon [options]     a daemon release daemon-v<ver>:
#                                                  gleisdreieck-daemon-<ver>-<triple>.tar.gz (bin/gleisdreieck-daemon =
#                                                  the launcher-v1 asset byte for byte, bin/gleisdreieckd, LICENSE,
#                                                  NOTICE), the re-attached launcher assets, install.sh, SHA256SUMS,
#                                                  SHA256SUMS.sig (0.2.2: Ed25519, minisign format, the daemon release
#                                                  key; `self-update` verifies it) and the rendered Homebrew formulas
#                                                  (homebrew/*.rb, for the tap repo)
#   scripts/release-daemon.sh verify-launcher DIR  checks DIR/gleisdreieck-daemon-launcher-* against the pin
#   scripts/release-daemon.sh tools                installs zig + cargo-zigbuild into $GD_RELEASE_TOOLS (Linux builds)
#
# Options:
#   --tag T              build from `git archive T` (daemon: T = daemon-v<ver>, which also sets --version; launcher:
#                        usually launcher-v1). Default: the working tree (prints a warning when it is dirty).
#   --ref R              like --tag for any git ref (no version inferred)
#   --git DIR            the git repository for --tag/--ref (default: this checkout)
#   --version V          daemon version (default: gd-daemon's Cargo version; must equal it, and the tag's version)
#   --triples A,B        default: aarch64-apple-darwin,x86_64-apple-darwin plus x86_64-unknown-linux-gnu,
#                        aarch64-unknown-linux-gnu when cargo-zigbuild and zig are available (else Linux = "build from
#                        source", §16.6)
#   --out DIR            output root (default: dist/ in this checkout; git-ignored). Results go to
#                        DIR/launcher-v1/ or DIR/daemon-v<ver>/
#   --launcher-dir DIR   daemon: take the launcher-v1 assets from DIR (default: `gh release download launcher-v1`)
#   --launcher-sums F    the launcher pin (default: packaging/launcher-v1.sha256 of the source being built)
#   --pin                launcher: write the pin file (packaging/launcher-v1.sha256 in this checkout) instead of
#                        requiring equality with it
#   --repo OWNER/NAME    GitHub repository of the releases (default: $GD_RELEASE_REPO or siriusfreak/gleisdreieck)
#   --tap OWNER/NAME     Homebrew tap of the rendered formulas (default: $GD_RELEASE_TAP or siriusfreak/tap)
#   --base-url URL       download base for the formulas (default: https://github.com/<repo>/releases/download);
#                        file:// URLs are fine for local tap tests
#   --offline            pass --offline to cargo (also: GD_RELEASE_OFFLINE=1)
#   --build-id ID        daemon: GD_BUILD_ID for the engine (proto 0.x compares it with the plugin's build id, §4.11;
#                        default: unset = the crate version)
#
# Env: GD_DAEMON_RELEASE_KEY (signing key, default ~/.config/gleisdreieck/daemon-release-key; never printed),
#      GD_DAEMON_RELEASE_PUB (its public key, default packaging/daemon-release-key.pub of the built source: the key
#      the engine compiles in; tests pass a throwaway pair),
#      CARGO_TARGET_DIR (default target/release-daemon), GD_RELEASE_TOOLS (default ~/.cache/gd-release-tools),
#      SOURCE_DATE_EPOCH (tarball mtimes; default: the commit time of the built ref or HEAD).
#
# Every binary is built with --remap-path-prefix (no checkout, home, cargo or target paths are embedded; checked after
# each build), the daemon with `--profile daemon` (§10.1), the launcher with `--release`. Linux binaries are -gnu (the
# musl allocator is 28x slower under threads, docs/reports/wp27-scale-benchmarks.md §4) built with cargo-zigbuild
# against glibc 2.17 (launcher) and 2.30 (engine; Rust 1.100's std links `gettid`, glibc >= 2.30).
#
# Exit: 0 ok, 1 a check failed, 2 usage.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=/dev/null
[ -f "$ROOT/scripts/env.sh" ] && source "$ROOT/scripts/env.sh"

MAC_TRIPLES="aarch64-apple-darwin x86_64-apple-darwin"
LINUX_TRIPLES="x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu"
LAUNCHER_GLIBC=2.17
ENGINE_GLIBC=2.30
MACOS_MIN=11.0
ZIG_VERSION=0.17.1
ZIGBUILD_VERSION=0.24.1
LAUNCHER_TAG=launcher-v1
LAUNCHER_ASSET=gleisdreieck-daemon-launcher
TOOLS="${GD_RELEASE_TOOLS:-$HOME/.cache/gd-release-tools}"

die() { echo "release-daemon: $*" >&2; exit 1; }
usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//' >&2; exit 2; }
note() { echo "==> $*" >&2; }

sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
# The hash of NAME in a SHA256SUMS file (empty when absent).
sum_of() { awk -v n="$2" '{ f=$2; sub(/^\*/, "", f); if (f == n) { print $1; exit } }' "$1"; }

[ $# -ge 1 ] || usage
CMD="$1"; shift

TAG="" REF="" GIT="$ROOT" VERSION="" TRIPLES="" OUT="$ROOT/dist" LAUNCHER_DIR="" LAUNCHER_SUMS="" PIN=0
REPO="${GD_RELEASE_REPO:-siriusfreak/gleisdreieck}" TAP="${GD_RELEASE_TAP:-siriusfreak/tap}" BASE_URL=""
OFFLINE="${GD_RELEASE_OFFLINE:-0}" VERIFY_DIR="" BUILD_ID=""
while [ $# -gt 0 ]; do
    case "$1" in
        --tag) TAG="${2:?}"; shift 2 ;;
        --ref) REF="${2:?}"; shift 2 ;;
        --git) GIT="${2:?}"; shift 2 ;;
        --version) VERSION="${2:?}"; shift 2 ;;
        --triples) TRIPLES="$(echo "${2:?}" | tr ',' ' ')"; shift 2 ;;
        --out) OUT="${2:?}"; shift 2 ;;
        --launcher-dir) LAUNCHER_DIR="${2:?}"; shift 2 ;;
        --launcher-sums) LAUNCHER_SUMS="${2:?}"; shift 2 ;;
        --pin) PIN=1; shift ;;
        --repo) REPO="${2:?}"; shift 2 ;;
        --tap) TAP="${2:?}"; shift 2 ;;
        --base-url) BASE_URL="${2:?}"; shift 2 ;;
        --offline) OFFLINE=1; shift ;;
        --build-id) BUILD_ID="${2:?}"; shift 2 ;;
        -h|--help) usage ;;
        -*) echo "release-daemon: unknown option $1" >&2; usage ;;
        *) if [ "$CMD" = verify-launcher ] && [ -z "$VERIFY_DIR" ]; then VERIFY_DIR="$1"; shift; else usage; fi ;;
    esac
done
[ -n "$BASE_URL" ] || BASE_URL="https://github.com/$REPO/releases/download"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"

# ---------------------------------------------------------------------------------------------------------------------
# Tools (Linux cross builds)

zigbuild_available() {
    PATH="$TOOLS/bin:$TOOLS/zig:$PATH" command -v cargo-zigbuild >/dev/null 2>&1 \
        && PATH="$TOOLS/bin:$TOOLS/zig:$PATH" command -v zig >/dev/null 2>&1
}

install_tools() {
    local os arch idx url sum
    os="$(uname -s)"; arch="$(uname -m)"
    [ "$os" = Darwin ] || die "tools: only macOS hosts are scripted (install zig and cargo-zigbuild yourself)"
    [ "$arch" = arm64 ] && arch=aarch64
    mkdir -p "$TOOLS/dl"
    if [ ! -x "$TOOLS/zig/zig" ]; then
        note "zig $ZIG_VERSION → $TOOLS/zig"
        idx="$TOOLS/dl/zig-index.json"
        curl -fsSL https://ziglang.org/download/index.json -o "$idx"
        url="$(python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1]))[sys.argv[2]][sys.argv[3]]; print(d["tarball"], d["shasum"])' \
            "$idx" "$ZIG_VERSION" "$arch-macos")"
        sum="${url#* }"; url="${url%% *}"
        curl -fsSL "$url" -o "$TOOLS/dl/zig.tar.xz"
        [ "$(sha256 "$TOOLS/dl/zig.tar.xz")" = "$sum" ] || die "zig download: sha256 mismatch"
        rm -rf "$TOOLS/zig"; mkdir -p "$TOOLS/zig"
        tar -xJf "$TOOLS/dl/zig.tar.xz" -C "$TOOLS/zig" --strip-components 1
        rm -f "$TOOLS/dl/zig.tar.xz" "$idx"
    fi
    if [ ! -x "$TOOLS/bin/cargo-zigbuild" ]; then
        note "cargo-zigbuild $ZIGBUILD_VERSION → $TOOLS/bin"
        CARGO_TARGET_DIR="$TOOLS/build" cargo install --locked cargo-zigbuild --version "$ZIGBUILD_VERSION" --root "$TOOLS"
        rm -rf "$TOOLS/build"
    fi
    note "rustup targets"
    # shellcheck disable=SC2086
    rustup target add --toolchain "$(rustc -vV | sed -n 's/^release: //p')-$(rustc -vV | sed -n 's/^host: //p')" \
        $MAC_TRIPLES $LINUX_TRIPLES
    "$TOOLS/zig/zig" version >/dev/null && "$TOOLS/bin/cargo-zigbuild" --version
}

# ---------------------------------------------------------------------------------------------------------------------
# Source, build, checks

WORK=""
cleanup() { if [ -n "$WORK" ]; then rm -rf "$WORK"; fi; }
trap cleanup EXIT

# Sets SRC (the source tree to build) and SDE (SOURCE_DATE_EPOCH).
prepare_source() {
    local ref="${TAG:-$REF}"
    WORK="$(mktemp -d "${TMPDIR:-/tmp}/gd-release.XXXXXX")"
    WORK="$(cd "$WORK" && pwd -P)"
    if [ -n "$ref" ]; then
        git -C "$GIT" rev-parse --verify --quiet "$ref^{commit}" >/dev/null || die "unknown git ref $ref in $GIT"
        mkdir -p "$WORK/src"
        git -C "$GIT" archive --format=tar "$ref" | tar -x -C "$WORK/src"
        SRC="$WORK/src"
        SDE="${SOURCE_DATE_EPOCH:-$(git -C "$GIT" log -1 --format=%ct "$ref")}"
        note "source: $ref ($(git -C "$GIT" rev-parse --short "$ref^{commit}")) from $GIT"
    else
        SRC="$ROOT"
        SDE="${SOURCE_DATE_EPOCH:-$(git -C "$ROOT" log -1 --format=%ct 2>/dev/null || date +%s)}"
        if [ -n "$(git -C "$ROOT" status --porcelain 2>/dev/null | head -1)" ]; then
            note "WARNING: building from a dirty working tree; real releases use --tag"
        fi
        note "source: working tree $ROOT"
    fi
}

# Default triples: macOS always; Linux when cargo-zigbuild is available.
resolve_triples() {
    if [ -z "$TRIPLES" ]; then
        TRIPLES="$MAC_TRIPLES"
        if zigbuild_available; then
            TRIPLES="$TRIPLES $LINUX_TRIPLES"
        else
            note "Linux artifacts are not built (cargo-zigbuild/zig missing; \`$0 tools\` installs them): Linux users build from source"
        fi
    fi
    local t
    for t in $TRIPLES; do
        case " $MAC_TRIPLES $LINUX_TRIPLES " in *" $t "*) ;; *) die "unsupported triple $t" ;; esac
    done
}

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target/release-daemon}"
mkdir -p "$TARGET_DIR"
TARGET_DIR="$(cd "$TARGET_DIR" && pwd -P)"

# build TRIPLE PACKAGE BIN PROFILE GLIBC → prints the path of the built binary.
build() {
    local triple="$1" pkg="$2" bin="$3" profile="$4" glibc="$5" cargo_home="${CARGO_HOME:-$HOME/.cargo}" sysroot
    local flags=() pdir out
    sysroot="$(rustc --print sysroot)"
    # Later prefixes win (rustc uses the last matching --remap-path-prefix), so the general ones come first.
    local rf="--remap-path-prefix=$HOME=/home"
    rf="$rf"$'\x1f'"--remap-path-prefix=$cargo_home=/cargo"
    rf="$rf"$'\x1f'"--remap-path-prefix=$sysroot=/rustc-sysroot"
    rf="$rf"$'\x1f'"--remap-path-prefix=$TARGET_DIR=/target"
    rf="$rf"$'\x1f'"--remap-path-prefix=$SRC=/gleisdreieck"
    flags=(--locked -p "$pkg" --bin "$bin")
    if [ "$OFFLINE" = 1 ]; then flags+=(--offline); fi
    if [ "$profile" = release ]; then flags+=(--release); pdir=release; else flags+=(--profile "$profile"); pdir="$profile"; fi
    case "$triple" in
        *-apple-darwin)
            # rustc strips Mach-O with rust-objcopy, which some toolchain installs lack (then the debug map with object
            # paths stays in): let ld64 drop debug info and local symbols instead (-S -x), deterministically.
            rf="$rf"$'\x1f''-Clink-arg=-Wl,-S'$'\x1f''-Clink-arg=-Wl,-x'
            (cd "$SRC" && CARGO_ENCODED_RUSTFLAGS="$rf" MACOSX_DEPLOYMENT_TARGET="$MACOS_MIN" CARGO_TARGET_DIR="$TARGET_DIR" \
                CARGO_PROFILE_RELEASE_STRIP=false CARGO_PROFILE_DAEMON_STRIP=false \
                cargo build "${flags[@]}" --target "$triple") >&2 ;;
        *-linux-gnu)
            zigbuild_available || die "cargo-zigbuild/zig missing for $triple (run: $0 tools)"
            (cd "$SRC" && PATH="$TOOLS/bin:$TOOLS/zig:$PATH" CARGO_ENCODED_RUSTFLAGS="$rf" CARGO_TARGET_DIR="$TARGET_DIR" \
                cargo zigbuild "${flags[@]}" --target "$triple.$glibc") >&2 ;;
    esac
    out="$TARGET_DIR/$triple/$pdir/$bin"
    [ -f "$out" ] || die "build of $bin for $triple produced no $out"
    check_no_paths "$out"
    echo "$out"
}

# No build-machine path may be embedded (§8.8, `--remap-path-prefix`).
check_no_paths() {
    local f="$1" p
    for p in "$HOME/" "$SRC/" "$TARGET_DIR/" "${CARGO_HOME:-$HOME/.cargo}/" "$(rustc --print sysroot)/"; do
        if LC_ALL=C grep -a -F -q -- "$p" "$f"; then
            die "$f embeds the build path $p (--remap-path-prefix did not cover it)"
        fi
    done
}

# The pin file of the source being built (or --launcher-sums).
pin_file() {
    if [ -n "$LAUNCHER_SUMS" ]; then echo "$LAUNCHER_SUMS"; else echo "$SRC/packaging/launcher-v1.sha256"; fi
}

# verify_launchers DIR PIN TRIPLES…: every launcher asset of TRIPLES exists in DIR and matches PIN.
verify_launchers() {
    local dir="$1" pin="$2" t want got; shift 2
    [ -f "$pin" ] || die "launcher pin $pin is missing: build launcher-v1 once with \`$0 launcher --pin\`, publish it, commit the pin"
    for t in "$@"; do
        [ -f "$dir/$LAUNCHER_ASSET-$t" ] || die "launcher asset $LAUNCHER_ASSET-$t missing in $dir"
        want="$(sum_of "$pin" "$LAUNCHER_ASSET-$t")"
        [ -n "$want" ] || die "the pin $pin has no entry for $LAUNCHER_ASSET-$t"
        got="$(sha256 "$dir/$LAUNCHER_ASSET-$t")"
        [ "$got" = "$want" ] || die "$LAUNCHER_ASSET-$t: sha256 $got differs from the launcher-v1 pin $want (never rebuild the launcher)"
        note "launcher $t: sha256 $got = launcher-v1 pin"
    done
}

host_triple() { rustc -vV | sed -n 's/^host: //p'; }

# The gd-daemon version of the source tree.
crate_version() { (cd "$SRC" && cargo pkgid --offline -p gd-daemon) | sed 's/.*[#@]//'; }

# ---------------------------------------------------------------------------------------------------------------------
# Commands

cmd_launcher() {
    local dest t bin pin
    prepare_source
    resolve_triples
    dest="$OUT/$LAUNCHER_TAG"
    rm -rf "$dest"; mkdir -p "$dest"
    for t in $TRIPLES; do
        note "launcher for $t"
        bin="$(build "$t" gd-launcher gleisdreieck-daemon release "$LAUNCHER_GLIBC")"
        cp "$bin" "$dest/$LAUNCHER_ASSET-$t"
        chmod 0755 "$dest/$LAUNCHER_ASSET-$t"
    done
    (cd "$dest" && shasum -a 256 "$LAUNCHER_ASSET"-* > SHA256SUMS)
    pin="$(pin_file)"
    if [ "$PIN" = 1 ]; then
        pin="$ROOT/packaging/launcher-v1.sha256"
        if [ -f "$pin" ]; then
            # Keep entries of triples not built now.
            awk -v d="$dest/SHA256SUMS" 'BEGIN { while ((getline l < d) > 0) { split(l, a, "  "); have[a[2]] = 1 } }
                { split($0, a, "  "); if (!(a[2] in have)) print }' "$pin" > "$WORK/pin.old"
        else
            : > "$WORK/pin.old"
        fi
        cat "$WORK/pin.old" "$dest/SHA256SUMS" | sort -k2 > "$pin"
        note "pinned → $pin"
    elif [ -f "$pin" ]; then
        # shellcheck disable=SC2086
        verify_launchers "$dest" "$pin" $TRIPLES
    else
        note "no pin yet ($pin): re-run with --pin when publishing launcher-v1"
    fi
    cat "$dest/SHA256SUMS"
    echo
    echo "Publish once (integrator):"
    echo "  gh release create $LAUNCHER_TAG --repo $REPO --latest=false --title 'gleisdreieck-daemon launcher v1' \\"
    echo "    --notes 'The launcher pinned by OpenIDEA (process:gleisdreieck-daemon). Never rebuilt.' \\"
    echo "    $dest/$LAUNCHER_ASSET-* $dest/SHA256SUMS"
}

cmd_daemon() {
    local ver crate dest stage t bin name ldir pin tgz got want hostt meta
    if [ -n "$TAG" ]; then
        case "$TAG" in daemon-v*) ;; *) die "--tag must be daemon-v<version>" ;; esac
        [ -z "$VERSION" ] || [ "$VERSION" = "${TAG#daemon-v}" ] || die "--version $VERSION does not match --tag $TAG"
        VERSION="${TAG#daemon-v}"
    fi
    prepare_source
    resolve_triples
    crate="$(crate_version)"
    ver="${VERSION:-$crate}"
    [ "$ver" = "$crate" ] || die "version $ver does not match gd-daemon's Cargo version $crate"
    dest="$OUT/daemon-v$ver"
    rm -rf "$dest"; mkdir -p "$dest/homebrew"

    # 1. The launcher-v1 assets: downloaded (or given) and sha256-verified against the pin; never rebuilt (E-13).
    pin="$(pin_file)"
    if [ -n "$LAUNCHER_DIR" ]; then
        ldir="$(cd "$LAUNCHER_DIR" && pwd)"
    else
        ldir="$WORK/launcher"; mkdir -p "$ldir"
        note "downloading $LAUNCHER_TAG from $REPO"
        gh release download "$LAUNCHER_TAG" --repo "$REPO" --dir "$ldir" --pattern "$LAUNCHER_ASSET-*" \
            || die "gh release download $LAUNCHER_TAG failed (use --launcher-dir for a local copy)"
    fi
    # shellcheck disable=SC2086
    verify_launchers "$ldir" "$pin" $TRIPLES

    # 2. The engine per triple; 3. the tarballs.
    hostt="$(host_triple)"
    for t in $TRIPLES; do
        note "engine for $t"
        if [ -n "$BUILD_ID" ]; then
            bin="$(GD_BUILD_ID="$BUILD_ID" build "$t" gd-daemon gleisdreieckd daemon "$ENGINE_GLIBC")"
        else
            bin="$(build "$t" gd-daemon gleisdreieckd daemon "$ENGINE_GLIBC")"
        fi
        if [ "$t" = "$hostt" ]; then
            meta="$("$bin" print-meta)"
            case "$meta" in *"\"version\":\"$ver\""*) ;; *) die "print-meta of the $t engine: $meta (expected version $ver)" ;; esac
        fi
        name="gleisdreieck-daemon-$ver-$t"
        stage="$WORK/stage/$name"
        rm -rf "$WORK/stage"; mkdir -p "$stage/bin"
        cp "$ldir/$LAUNCHER_ASSET-$t" "$stage/bin/gleisdreieck-daemon"
        cp "$bin" "$stage/bin/gleisdreieckd"
        cp "$SRC/packaging/shim/gopackagesdriver" "$stage/bin/gopackagesdriver"
        cp "$SRC/LICENSE" "$SRC/NOTICE" "$stage/"
        chmod 0755 "$stage" "$stage/bin" "$stage/bin/gleisdreieck-daemon" "$stage/bin/gleisdreieckd" \
            "$stage/bin/gopackagesdriver"
        chmod 0644 "$stage/LICENSE" "$stage/NOTICE"
        # Reproducible archive: fixed order, owner, mode and mtime; ustar (no xattrs/ACLs); gzip without a timestamp.
        # touch -t reads local time: format and apply in UTC, so the mtime is SDE whatever the builder's time zone.
        find "$stage" -exec env TZ=UTC0 touch -h -t "$(date -u -r "$SDE" +%Y%m%d%H%M.%S 2>/dev/null || date -u -d "@$SDE" +%Y%m%d%H%M.%S)" {} +
        tgz="$dest/$name.tar.gz"
        (cd "$WORK/stage" && COPYFILE_DISABLE=1 tar --format ustar --uid 0 --gid 0 --uname root --gname root \
            --no-recursion -cf - "$name" "$name/LICENSE" "$name/NOTICE" "$name/bin" "$name/bin/gleisdreieck-daemon" \
            "$name/bin/gleisdreieckd" "$name/bin/gopackagesdriver" | gzip -n -9 > "$tgz")
        # The launcher inside the tarball is the pinned asset (the §12.1 WP28 check).
        rm -rf "$WORK/x"; mkdir -p "$WORK/x"
        tar -xzf "$tgz" -C "$WORK/x"
        got="$(sha256 "$WORK/x/$name/bin/gleisdreieck-daemon")"
        want="$(sum_of "$pin" "$LAUNCHER_ASSET-$t")"
        [ "$got" = "$want" ] || die "$tgz: bin/gleisdreieck-daemon sha256 $got != launcher-v1 $want"
        cmp -s "$WORK/x/$name/bin/gleisdreieckd" "$bin" || die "$tgz: bin/gleisdreieckd differs from the build"
        note "$name.tar.gz: launcher = launcher-v1 ($got)"
        # Re-attach the launcher asset itself (§9.1).
        cp "$ldir/$LAUNCHER_ASSET-$t" "$dest/"
    done
    cp "$SRC/packaging/install.sh" "$dest/install.sh"
    chmod 0755 "$dest/install.sh"
    (cd "$dest" && shasum -a 256 ./*.tar.gz "$LAUNCHER_ASSET"-* install.sh | sed 's#  \./#  #' > SHA256SUMS)
    # The signature `self-update` checks against the key compiled into the engine (deterministic: Ed25519, SDE).
    local skey="${GD_DAEMON_RELEASE_KEY:-$HOME/.config/gleisdreieck/daemon-release-key}"
    local spub="${GD_DAEMON_RELEASE_PUB:-$SRC/packaging/daemon-release-key.pub}"
    [ -f "$skey" ] || die "no daemon release signing key $skey (GD_DAEMON_RELEASE_KEY)"
    "$SRC/scripts/sign-sums.sh" sign "$skey" "$spub" "$dest/SHA256SUMS" "$SDE" || die "signing SHA256SUMS failed"
    "$SRC/scripts/sign-sums.sh" verify "$spub" "$dest/SHA256SUMS" || die "SHA256SUMS.sig does not verify"

    # 4. Homebrew formulas for the tap repository (§9.1).
    render_formula "$SRC/packaging/homebrew/gleisdreieck-launcher.rb.in" "$dest/homebrew/gleisdreieck-launcher.rb" \
        launcher "$ver" "$pin"
    render_formula "$SRC/packaging/homebrew/gleisdreieck-daemon.rb.in" "$dest/homebrew/gleisdreieck-daemon.rb" \
        daemon "$ver" "$dest/SHA256SUMS"

    cat "$dest/SHA256SUMS"
    echo
    echo "Publish (integrator; tag daemon-v$ver must point at the built source):"
    echo "  gh release create daemon-v$ver --repo $REPO --title 'gleisdreieck-daemon $ver' --notes-file <notes> \\"
    echo "    $dest/*.tar.gz $dest/$LAUNCHER_ASSET-* $dest/install.sh $dest/SHA256SUMS $dest/SHA256SUMS.sig"
    echo "  then copy $dest/homebrew/*.rb into the tap $TAP (Formula/); gleisdreieck-launcher.rb only once."
}

# render_formula TEMPLATE OUT KIND VERSION SUMS: fills @VERSION@, @REPO@, @TAP@ and @PLATFORMS@ (one url/sha256 block
# per built triple; triples not built are left out, so the formula offers exactly what the release has).
render_formula() {
    local tpl="$1" out="$2" kind="$3" ver="$4" sums="$5" blocks="$WORK/platforms.rb" t os cpu file url sha
    : > "$blocks"
    for os in macos linux; do
        local any=0 body=""
        for cpu in arm intel; do
            for t in $TRIPLES; do
                case "$os/$cpu/$t" in
                    macos/arm/aarch64-apple-darwin|macos/intel/x86_64-apple-darwin|\
                    linux/arm/aarch64-unknown-linux-gnu|linux/intel/x86_64-unknown-linux-gnu) ;;
                    *) continue ;;
                esac
                if [ "$kind" = launcher ]; then
                    file="$LAUNCHER_ASSET-$t"; url="$BASE_URL/$LAUNCHER_TAG/$file"
                else
                    file="gleisdreieck-daemon-$ver-$t.tar.gz"; url="$BASE_URL/daemon-v$ver/$file"
                fi
                sha="$(sum_of "$sums" "$file")"
                [ -n "$sha" ] || die "no sha256 for $file in $sums"
                body="$body    on_$cpu do"$'\n'"      url \"$url\""$'\n'"      sha256 \"$sha\""$'\n'"    end"$'\n'
                any=1
            done
        done
        if [ $any = 1 ]; then printf '  on_%s do\n%s  end\n' "$os" "$body" >> "$blocks"; fi
    done
    awk -v ver="$ver" -v repo="$REPO" -v tap="$TAP" -v blocks="$blocks" '
        /@PLATFORMS@/ { while ((getline l < blocks) > 0) print l; next }
        { gsub(/@VERSION@/, ver); gsub(/@REPO@/, repo); gsub(/@TAP@/, tap); print }' "$tpl" > "$out"
    if grep -q '@[A-Z_]*@' "$out"; then die "unfilled placeholder in $out"; fi
    if command -v ruby >/dev/null 2>&1; then ruby -c "$out" >/dev/null || die "$out is not valid Ruby"; fi
}

cmd_verify_launcher() {
    [ -n "$VERIFY_DIR" ] || usage
    SRC="$ROOT"
    resolve_triples
    # shellcheck disable=SC2086
    verify_launchers "$VERIFY_DIR" "$(pin_file)" $TRIPLES
}

case "$CMD" in
    launcher) cmd_launcher ;;
    daemon) cmd_daemon ;;
    verify-launcher) cmd_verify_launcher ;;
    tools) install_tools ;;
    -h|--help|help) usage ;;
    *) echo "release-daemon: unknown command $CMD" >&2; usage ;;
esac
