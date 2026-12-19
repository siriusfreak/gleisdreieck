#!/usr/bin/env bash
# sign-sums.sh — Ed25519 signatures of a daemon release's SHA256SUMS in minisign's format (0.2.2, `self-update`;
# docs/DESIGN-v3-daemon.md "Self-update"), made with OpenSSL ≥ 3 so that no signing tool has to be installed. The engine
# verifies them with the `minisign-verify` crate against the public key compiled into it
# (packaging/daemon-release-key.pub).
#
#   scripts/sign-sums.sh keygen KEY PUB [COMMENT]     new key pair: KEY (PEM, mode 0600, never printed) and PUB
#                                                     (minisign public key file, committable)
#   scripts/sign-sums.sh sign KEY PUB FILE [EPOCH]    writes FILE.sig (prehashed "ED" signature; the trusted comment
#                                                     carries EPOCH, default $SOURCE_DATE_EPOCH or 0, so a rebuild of
#                                                     the same FILE gives the same .sig — Ed25519 is deterministic)
#   scripts/sign-sums.sh verify PUB FILE              checks FILE.sig with OpenSSL (the engine's check is the real one)
#
# Env: OPENSSL (default: Homebrew's openssl@3, else `openssl`).
set -euo pipefail

OPENSSL="${OPENSSL:-}"
if [ -z "$OPENSSL" ]; then
    for c in /opt/homebrew/opt/openssl@3/bin/openssl /usr/local/opt/openssl@3/bin/openssl openssl; do
        if command -v "$c" >/dev/null 2>&1; then OPENSSL="$c"; break; fi
    done
fi
die() { echo "sign-sums: $*" >&2; exit 1; }
"$OPENSSL" version 2>/dev/null | grep -qE '^OpenSSL [3-9]' || die "OpenSSL >= 3 needed (set OPENSSL)"

b64() { "$OPENSSL" base64 -A; }
unb64() { "$OPENSSL" base64 -d -A; }
# The raw 32-byte public key of a PEM private key.
raw_pub() { "$OPENSSL" pkey -in "$1" -pubout -outform DER | tail -c 32; }
# The base64 key line of a minisign public key file.
pub_line() { sed -n '2p' "$1" | tr -d '\r\n'; }

cmd="${1:-}"; shift || true
case "$cmd" in
    keygen)
        key="${1:?KEY}" pub="${2:?PUB}" comment="${3:-gleisdreieck-daemon release key}"
        [ ! -e "$key" ] || die "$key exists (never overwrite a release key)"
        tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
        (umask 077 && "$OPENSSL" genpkey -algorithm ed25519 -out "$key")
        chmod 0600 "$key"
        "$OPENSSL" rand 8 > "$tmp/id"
        { printf 'Ed'; cat "$tmp/id"; raw_pub "$key"; } > "$tmp/pk"
        [ "$(wc -c < "$tmp/pk" | tr -d ' ')" = 42 ] || die "unexpected public key size"
        { printf 'untrusted comment: %s\n' "$comment"; b64 < "$tmp/pk"; echo; } > "$pub"
        echo "sign-sums: key pair written (private key $key, mode 0600; public key $pub)" >&2
        ;;
    sign)
        key="${1:?KEY}" pub="${2:?PUB}" file="${3:?FILE}" epoch="${4:-${SOURCE_DATE_EPOCH:-0}}"
        [ -f "$key" ] || die "no private key $key"
        tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
        pub_line "$pub" | unb64 > "$tmp/pk"
        [ "$(head -c 2 "$tmp/pk")" = Ed ] || die "$pub is not an Ed25519 minisign public key"
        tail -c 32 "$tmp/pk" > "$tmp/pk.raw"
        raw_pub "$key" > "$tmp/own.raw"
        cmp -s "$tmp/pk.raw" "$tmp/own.raw" || die "$key does not belong to $pub"
        head -c 10 "$tmp/pk" | tail -c 8 > "$tmp/id"
        "$OPENSSL" dgst -blake2b512 -binary "$file" > "$tmp/h"
        "$OPENSSL" pkeyutl -sign -rawin -inkey "$key" -in "$tmp/h" -out "$tmp/sig"
        printf 'timestamp:%s\tfile:%s\tprehashed' "$epoch" "$(basename "$file")" > "$tmp/tc"
        cat "$tmp/sig" "$tmp/tc" > "$tmp/global.in"
        "$OPENSSL" pkeyutl -sign -rawin -inkey "$key" -in "$tmp/global.in" -out "$tmp/global"
        {
            echo "untrusted comment: signature from gleisdreieck-daemon release key"
            { printf 'ED'; cat "$tmp/id" "$tmp/sig"; } | b64; echo
            printf 'trusted comment: '; cat "$tmp/tc"; echo
            b64 < "$tmp/global"; echo
        } > "$file.sig"
        ;;
    verify)
        pub="${1:?PUB}" file="${2:?FILE}"
        tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
        pub_line "$pub" | unb64 > "$tmp/pk"
        # DER SubjectPublicKeyInfo of an Ed25519 key: fixed 12-byte prefix + the 32 raw bytes.
        { printf '\x30\x2a\x30\x05\x06\x03\x2b\x65\x70\x03\x21\x00'; tail -c 32 "$tmp/pk"; } > "$tmp/pk.der"
        sed -n '2p' "$file.sig" | tr -d '\r\n' | unb64 > "$tmp/blob"
        [ "$(head -c 2 "$tmp/blob")" = ED ] || die "not a prehashed signature"
        tail -c 64 "$tmp/blob" > "$tmp/sig"
        "$OPENSSL" dgst -blake2b512 -binary "$file" > "$tmp/h"
        "$OPENSSL" pkeyutl -verify -pubin -keyform DER -inkey "$tmp/pk.der" -rawin -in "$tmp/h" -sigfile "$tmp/sig" >/dev/null \
            || die "bad signature of $file"
        echo "sign-sums: $file.sig verified" >&2
        ;;
    *) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2 ;;
esac
