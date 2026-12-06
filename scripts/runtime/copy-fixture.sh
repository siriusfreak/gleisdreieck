#!/usr/bin/env bash
# copy-fixture.sh <fixture> <dest>: a private, writable copy of a fixture workspace for one tester.
# <fixture>: a name under fixtures/ (ws-minimal, ws-multilang, …) or a path. <dest> must not exist
# (or be empty). Prints the physical path of the copy (/tmp → /private/tmp on macOS: the IDE reports
# physical paths).
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"
[ $# -eq 2 ] || gd_die "usage: copy-fixture.sh <fixture> <dest>"
src="$1"; dest="$2"
[ -d "$src" ] || src="$GD_ROOT/fixtures/$1"
[ -d "$src" ] || gd_die "no fixture $1"
if [ -e "$dest" ] && [ -n "$(ls -A "$dest" 2>/dev/null)" ]; then gd_die "$dest exists and is not empty"; fi
mkdir -p "$dest"
# -p keeps mtimes; no symlinks are followed out of the fixture.
cp -Rp "$src/." "$dest/"
# Bazel convenience symlinks of a fixture that was built in place point into another output base.
find "$dest" -maxdepth 1 -type l -name "bazel-*" -delete
gd_abs "$dest"
