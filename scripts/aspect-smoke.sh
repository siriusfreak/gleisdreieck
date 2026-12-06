#!/usr/bin/env bash
# aspect-smoke.sh — live smoke test of the vendored intellij aspect (DESIGN.md §5.1a WP0.5 task 2; extended by WP8a:
# acceptance "A1 (live)").
#
# Copies a fixture workspace to a stable scratch dir, materialises third_party/intellij-aspect into <copy>/.bazelbsp
# with gd_sync::aspect::materialize (crates/gd-sync/examples/materialize_aspect.rs; files are written only when their
# content differs), runs
#   bazel build --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect --output_groups=intellij-info //...
# with the workspace's .bazelversion (8.2.0 for fixtures) under --output_user_root=/tmp/gd-e2e-bazel, and checks that
# every *.intellij-info.txt reported in the BEP output group is valid JSON (D9 patch) with a `key.label`; with
# --parse-check also that every info file parses with gd_sync::info::parse_json (WP8b).
#
# Usage: scripts/aspect-smoke.sh [options] [WORKSPACE]          (default WORKSPACE: fixtures/ws-minimal)
#   --rules R,R           rule sets to enable (IA `Rules` names: CC FOREIGN_CC PYTHON JAVA KOTLIN SCALA GO PROTO
#                         LEGACY_RULES_PROTO; PLATFORMS is ignored), loaded from their default repos (@rules_java …);
#                         default: none (only run_info/test_info/extra_rules_info)
#   --builtin R,R         rule sets whose loads are stripped (builtin rules; implies --rules entry)
#   --map R=@@canonical   repo for a rule set, e.g. JAVA=@@rules_java+ (repeatable; implies --rules entry)
#   --attr-aspects a,b    attr_aspects of the generated aspect (default: walk all attributes)
#   --drop-no-ide         generate drop_no_ide = True
#   --work DIR            scratch copy (default /tmp/gd-e2e/aspect-smoke/<workspace name>)
#   --infos-out DIR       copy the produced info files (pretty-printed) to DIR
#   --materialize-only D  only write the materialised aspect into D/.bazelbsp and exit (no bazel); used by
#                         scripts/record-fixtures.sh (WP12a)
#   --parse-check         also parse every info file with gd_sync::info::parse_json (needs WP8b's `info` module)
#   --targets "P ..."     target patterns (default: //...)
# Env: BAZEL (default /opt/homebrew/bin/bazel), GD_OUTPUT_USER_ROOT (default /tmp/gd-e2e-bazel), CARGO_FLAGS
# (default --offline; CARGO_TARGET_DIR is honoured).
# Exit: 0 = all info files valid; 1 = invalid/none; 2 = usage; other = bazel exit code.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BAZEL="${BAZEL:-/opt/homebrew/bin/bazel}"
OUR="${GD_OUTPUT_USER_ROOT:-/tmp/gd-e2e-bazel}"
PREFIX=".bazelbsp"

RULES="" BUILTIN="" MAPS="" ATTR_ASPECTS="" DROP_NO_IDE=0 WORK="" INFOS_OUT="" MATERIALIZE_ONLY="" TARGETS="//..."
PARSE_CHECK=0
WS=""
while (($#)); do
  case "$1" in
    --rules) RULES="$RULES,$2"; shift 2 ;;
    --builtin) BUILTIN="$BUILTIN,$2"; RULES="$RULES,$2"; shift 2 ;;
    --map) MAPS="$MAPS $2"; RULES="$RULES,${2%%=*}"; shift 2 ;;
    --attr-aspects) ATTR_ASPECTS="$2"; shift 2 ;;
    --drop-no-ide) DROP_NO_IDE=1; shift ;;
    --work) WORK="$2"; shift 2 ;;
    --infos-out) INFOS_OUT="$2"; shift 2 ;;
    --materialize-only) MATERIALIZE_ONLY="$2"; shift 2 ;;
    --targets) TARGETS="$2"; shift 2 ;;
    --parse-check) PARSE_CHECK=1; shift ;;
    -h|--help) sed -n '2,29p' "$0"; exit 0 ;;
    -*) echo "unknown option: $1" >&2; exit 2 ;;
    *) WS="$1"; shift ;;
  esac
done
WS="${WS:-$ROOT/fixtures/ws-minimal}"
WS="$(cd "$WS" && pwd)"

# shellcheck source=/dev/null
[[ -f "$ROOT/scripts/env.sh" ]] && source "$ROOT/scripts/env.sh"
read -r -a CARGO_ARGS <<< "${CARGO_FLAGS:---offline}"

gd_example() { # $1 = example name, rest = its arguments
  local ex="$1"; shift
  (cd "$ROOT" && cargo run -q "${CARGO_ARGS[@]}" -p gd-sync --example "$ex" -- "$@")
}

materialize() { # $1 = workspace root (writes $1/.bazelbsp), $2 = bazel version — gd_sync::aspect::materialize
  local args=(--workspace "$1" --bazel-version "$2" --dir "$PREFIX") m
  [[ -n "${RULES//,/}" ]] && args+=(--rules "$RULES")
  [[ -n "${BUILTIN//,/}" ]] && args+=(--builtin "$BUILTIN")
  for m in $MAPS; do args+=(--map "$m"); done
  [[ -n "$ATTR_ASPECTS" ]] && args+=(--attr-aspects "$ATTR_ASPECTS")
  ((DROP_NO_IDE)) && args+=(--drop-no-ide)
  gd_example materialize_aspect "${args[@]}"
}

VERSION="$(tr -d '[:space:]' < "$WS/.bazelversion" 2>/dev/null || true)"
[[ -n "$VERSION" ]] || { echo "no .bazelversion in $WS" >&2; exit 2; }

if [[ -n "$MATERIALIZE_ONLY" ]]; then
  materialize "$MATERIALIZE_ONLY" "$VERSION"
  echo "materialised aspect into $MATERIALIZE_ONLY/$PREFIX (bazel $VERSION, rules:${RULES:-none})"
  exit 0
fi

WORK="${WORK:-/tmp/gd-e2e/aspect-smoke/$(basename "$WS")}"
mkdir -p "$WORK"
rsync -rl --checksum --delete --exclude '/bazel-*' --exclude "/$PREFIX" --exclude '/.e2e.bazelrc' "$WS/" "$WORK/"
printf 'startup --output_user_root=%s\n' "$OUR" > "$WORK/.e2e.bazelrc"
materialize "$WORK" "$VERSION"
LABEL="//$PREFIX/config:aspect.bzl%intellij_aspect"
BEP="$WORK.bep.json"   # outside the workspace: a changing root listing would invalidate globs
rm -f "$BEP"

echo "== bazel $VERSION: build --aspects=$LABEL --output_groups=intellij-info $TARGETS (in $WORK)"
set +e
# shellcheck disable=SC2086
(cd "$WORK" && "$BAZEL" --output_user_root="$OUR" build --aspects="$LABEL" --output_groups=intellij-info \
  --keep_going --curses=no --color=no --noprogress_in_terminal_title --build_event_json_file="$BEP" \
  --build_event_json_file_upload_mode=wait_for_upload_complete -- $TARGETS)
rc=$?
set -e
if ((rc != 0)); then echo "FAIL: bazel exited $rc" >&2; exit "$rc"; fi

# Info files = BEP namedSetOfFiles entries of the intellij-info output group (file:// URIs).
INFOS=()   # bash 3.2 (macOS /bin/bash): no mapfile
while IFS= read -r f; do INFOS+=("$f"); done < <(jq -r 'select(.namedSetOfFiles) | .namedSetOfFiles.files[]?
  | select(.name | endswith(".intellij-info.txt")) | .uri' "$BEP" | sed 's#^file://##' | sort -u)
((${#INFOS[@]})) || { echo "FAIL: no *.intellij-info.txt in BEP" >&2; exit 1; }
[[ -n "$INFOS_OUT" ]] && { rm -rf "$INFOS_OUT"; mkdir -p "$INFOS_OUT"; }
bad=0
for f in "${INFOS[@]}"; do
  if label="$(jq -er '.key.label' "$f" 2>/dev/null)"; then
    printf 'ok   %-40s %s\n' "$label" "$(basename "$f")"
    [[ -n "$INFOS_OUT" ]] && jq -S . "$f" > "$INFOS_OUT/$(basename "$f" .intellij-info.txt).json"
  else
    printf 'BAD  %s\n' "$f"; head -c 300 "$f"; echo; bad=1
  fi
done
echo "== ${#INFOS[@]} info files, $( ((bad)) && echo 'INVALID JSON FOUND' || echo 'all valid JSON')"
if ((PARSE_CHECK && !bad)); then
  gd_example parse_infos "${INFOS[@]}" | grep -v '^ok ' || bad=1
fi
exit "$bad"
