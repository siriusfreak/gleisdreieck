#!/usr/bin/env bash
# record.sh — WP29 recorder: the same Bazel output in its JSON and its binary form, for the record-identity tests of
# gd_bazel_cli::query_proto and gd_bep::proto (docs/DESIGN-v3-daemon.md §12 WP29, acceptance "record-identical to the
# JSON paths on recorded fixtures").
#
# For each Bazel version it runs, in scratch copies of the workspaces:
#   queries (each twice: --output=streamed_jsonproto → <name>.ndjson, --output=streamed_proto → <name>.bin)
#     <ws>-all     //...:*  all attributes, default values, rule inputs/outputs (every Target kind, every attribute type)
#     <ws>-index   kind(rule, //...) in the T1 shape of §5.4.2 (INDEX_ATTRS, default_values=false, relative locations)
#     <ws>-quick   the v2.1 quick-sync shape (QUICK_SYNC_ATTRS)
#     for <ws> = proto (tests/data/proto/ws: one attribute of every type, select(), macros, package/environment groups)
#     and minimal (fixtures/ws-minimal)
#   builds of fixtures/ws-minimal, each ONE invocation with both --build_event_json_file=<name>.json and
#   --build_event_binary_file=<name>.bin (so both files carry the same events): build-all, build-error, test (pass +
#   fail), test-sharded (runs_per_test=2), test-flaky, test-cached, test-timeout, sync (intellij aspect, output group
#   intellij-info, aspect materialised by scripts/aspect-smoke.sh --materialize-only)
# and writes
#   crates/gd-bazel-cli/tests/data/proto/bazel-<v>/<ws>-<name>.{ndjson,bin}
#   crates/gd-bep/tests/data/proto/bazel-<v>/<name>.{json,bin}
#   both dirs: MANIFEST.txt (argv and exit code per file)
#
# Privacy: Bazel runs the downloaded release binary copied to /tmp (no bazelisk, no paths below the user's home), with
# `env -i` (HOME in the scratch dir, USER/LOGNAME gd-user), --nohome_rc --nosystem_rc and a private output user root
# under /tmp/gd-v3-wp29, JAVA_HOME pointing nowhere. BEP still records the machine's host name and the login name
# (BUILD_HOST, BUILD_USER); normalize.py replaces them with gd-host / gd-user in both forms (re-encoding the protobuf
# lengths) and the script fails if the host name or the user name is left anywhere.
#
# Usage: record.sh [VERSION...]      (default: 7.5.0 8.2.0 9.3.3; each must be in the bazelisk download cache)
# Env: BAZELISK_CACHE (default ~/Library/Caches/bazelisk), WORK (default /tmp/gd-v3-wp29/record; deleted at the end).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../../../.." && pwd)"
CACHE="${BAZELISK_CACHE:-$HOME/Library/Caches/bazelisk}"
WORK="${WORK:-/tmp/gd-v3-wp29/record}"
VERSIONS=("$@")
[ ${#VERSIONS[@]} -gt 0 ] || VERSIONS=(7.5.0 8.2.0 9.3.3)
Q_OUT="$HERE"
B_OUT="$ROOT/crates/gd-bep/tests/data/proto"
QUICK_SYNC_ATTRS="name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,importpath,embed,generator_name"
INDEX_ATTRS="$QUICK_SYNC_ATTRS,generator_function,data,outs,out"
HOST="$(hostname)"
SHORT_HOST="${HOST%%.*}"
USER_NAME="$(id -un)"

log() { printf '== %s\n' "$*" >&2; }

rm -rf "$WORK"
mkdir -p "$WORK/home" "$WORK/bin"

for V in "${VERSIONS[@]}"; do
  meta="$CACHE/downloads/metadata/bazelbuild/bazel-$V-darwin-arm64"
  src="$CACHE/downloads/sha256/$(cat "$meta" 2>/dev/null)/bin/bazel"
  [ -f "$meta" ] && [ -x "$src" ] || { echo "record.sh: Bazel $V is not in $CACHE" >&2; exit 1; }
  BZ="$WORK/bin/bazel-$V"
  cp "$src" "$BZ"
  OUR="$WORK/our-$V"
  ENV=(env -i "HOME=$WORK/home" "USER=gd-user" "LOGNAME=gd-user" "LANG=en_US.UTF-8" "TMPDIR=/tmp"
    "JAVA_HOME=$WORK/no-jdk" "PATH=/usr/bin:/bin:/usr/sbin:/sbin")
  bz() { "${ENV[@]}" "$BZ" --output_user_root="$OUR" --nohome_rc --nosystem_rc --max_idle_secs=120 "$@"; }

  qdir="$Q_OUT/bazel-$V"
  bdir="$B_OUT/bazel-$V"
  rm -rf "$qdir" "$bdir"
  mkdir -p "$qdir" "$bdir"
  : >"$qdir/MANIFEST.txt"
  : >"$bdir/MANIFEST.txt"

  for wsname in proto minimal; do
    if [ "$wsname" = proto ]; then wsrc="$HERE/ws"; else wsrc="$ROOT/fixtures/ws-minimal"; fi
    ws="$WORK/ws-$V-$wsname"
    rm -rf "$ws"
    cp -R "$wsrc" "$ws"
    echo "$V" >"$ws/.bazelversion"
    rm -rf "$ws/expected" "$ws"/bazel-*
    cd "$ws"
    log "Bazel $V: queries on $wsname"
    for q in all index quick; do
      case $q in
        all) args=('//...:*' --order_output=full --consistent_labels) ;;
        index) args=('kind(rule, //...)' --keep_going --order_output=no --consistent_labels --relative_locations
          "--proto:output_rule_attrs=$INDEX_ATTRS" --proto:default_values=false --noproto:rule_inputs_and_outputs) ;;
        quick) args=('kind(rule, //...)' --keep_going --consistent_labels "--proto:output_rule_attrs=$QUICK_SYNC_ATTRS"
          --proto:default_values=false --noproto:rule_inputs_and_outputs) ;;
      esac
      for fmt in streamed_jsonproto streamed_proto; do
        if [ $fmt = streamed_proto ]; then ext=bin; else ext=ndjson; fi
        out="$qdir/$wsname-$q.$ext"
        set +e
        bz query "${args[@]}" "--output=$fmt" >"$out" 2>"$WORK/err.txt"
        rc=$?
        set -e
        printf '%s\texit=%s\tbazel query %s --output=%s\n' "$(basename "$out")" "$rc" "${args[*]}" "$fmt" \
          >>"$qdir/MANIFEST.txt"
        if [ $rc -ne 0 ] && [ $rc -ne 3 ]; then cat "$WORK/err.txt" >&2; exit 1; fi
      done
    done
    if [ "$wsname" = minimal ]; then
      log "Bazel $V: builds on $wsname (BEP JSON + binary)"
      rm -f /tmp/gd-ws-minimal-flaky.marker
      bep() {
        local name=$1
        shift
        set +e
        mkdir -p "$WORK/bep"
        bz "$@" --curses=no --color=no "--build_event_json_file=$WORK/bep/$name.json" \
          "--build_event_binary_file=$WORK/bep/$name.bin" >"$WORK/out.txt" 2>&1
        local rc=$?
        set -e
        mv "$WORK/bep/$name.json" "$WORK/bep/$name.bin" "$bdir/"
        printf '%s.{json,bin}\texit=%s\tbazel %s\n' "$name" "$rc" "$*" >>"$bdir/MANIFEST.txt"
        case $rc in 0 | 1 | 3) ;; *) cat "$WORK/out.txt" >&2; exit 1 ;; esac
      }
      bep build-all build --keep_going //...
      bep build-error build --keep_going //broken:fails //broken:depends_on_failure
      bep test test //tests:pass_test //tests:fail_test --test_output=errors --nocache_test_results
      bep test-cached test //tests:pass_test //tests:fail_test --test_output=errors
      bep test-sharded test //tests:sharded_test --runs_per_test=2 --nocache_test_results
      bep test-flaky test //tests:flaky_test --nocache_test_results
      bep test-timeout test //tests:timeout_test --test_timeout=2 --nocache_test_results
      "$ROOT/scripts/aspect-smoke.sh" --materialize-only "$ws" "$ws" >/dev/null
      printf '//...\n-//.bazelbsp/...\n' >"$WORK/targets.txt"
      bep sync build --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect --output_groups=intellij-info \
        --keep_going --norun_validations --build_tag_filters=-no-ide "--target_pattern_file=$WORK/targets.txt"
    fi
    bz shutdown
    cd /
  done
  chmod -R u+w "$OUR" 2>/dev/null || true
  rm -rf "$OUR"
  log "Bazel $V: normalising host and user names"
  python3 -I "$HERE/normalize.py" "$HOST" gd-host "$SHORT_HOST" gd-host "$USER_NAME" gd-user -- "$qdir"/* "$bdir"/*
  if grep -rlaF -e "$HOST" -e "$SHORT_HOST" -e "$USER_NAME" "$qdir" "$bdir"; then
    echo "record.sh: host or user name left in the files above" >&2
    exit 1
  fi
done
rm -rf "$WORK"
log "done"
