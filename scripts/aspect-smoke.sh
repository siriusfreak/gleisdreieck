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
#   --gensrc              also the companion aspect gd_gensrc.bzl (docs/DESIGN-v4-lsp.md §2.1, WP43): builds the
#                         gd-gensrc output group too, checks that every *.gd-gensrc.json record is valid JSON with a
#                         label and that its files exist, and (execution log) that no Javac/Turbine/KotlinCompile
#                         action ran in the target configuration (exec-configuration tools such as code generators
#                         are allowed)
#   --version V           run Bazel V instead of the workspace's .bazelversion (written into the copy)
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
GENSRC=0
VERSION_OVERRIDE=""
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
    --gensrc) GENSRC=1; shift ;;
    --version) VERSION_OVERRIDE="$2"; shift 2 ;;
    -h|--help) sed -n '2,35p' "$0"; exit 0 ;;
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
  ((GENSRC)) && args+=(--gensrc)
  gd_example materialize_aspect "${args[@]}"
}

VERSION="${VERSION_OVERRIDE:-$(tr -d '[:space:]' < "$WS/.bazelversion" 2>/dev/null || true)}"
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
[[ -n "$VERSION_OVERRIDE" ]] && printf '%s\n' "$VERSION_OVERRIDE" > "$WORK/.bazelversion"
export USE_BAZEL_VERSION="$VERSION"
materialize "$WORK" "$VERSION"
LABEL="//$PREFIX/config:aspect.bzl%intellij_aspect"
OGROUPS=intellij-info
EXTRA=()
if ((GENSRC)); then
  LABEL="$LABEL,//$PREFIX/gd:gd_gensrc.bzl%gd_gensrc_aspect"
  OGROUPS=intellij-info,gd-gensrc
  EXTRA=(--norun_validations "--execution_log_json_file=$WORK.exec.json")
  rm -f "$WORK.exec.json"
fi
BEP="$WORK.bep.json"   # outside the workspace: a changing root listing would invalidate globs
rm -f "$BEP"

echo "== bazel $VERSION: build --aspects=$LABEL --output_groups=$OGROUPS $TARGETS (in $WORK)"
set +e
# shellcheck disable=SC2086
(cd "$WORK" && "$BAZEL" --output_user_root="$OUR" build --aspects="$LABEL" --output_groups="$OGROUPS" \
  ${EXTRA[@]+"${EXTRA[@]}"} --keep_going --curses=no --color=no --noprogress_in_terminal_title --build_event_json_file="$BEP" \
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
if ((GENSRC)); then
  RECS=()
  while IFS= read -r f; do RECS+=("$f"); done < <(jq -r 'select(.namedSetOfFiles) | .namedSetOfFiles.files[]?
    | select(.name | endswith(".gd-gensrc.json")) | .uri' "$BEP" | sed 's#^file://##' | sort -u)
  nfiles=0
  EXEC="$(cd "$WORK" && "$BAZEL" --output_user_root="$OUR" info execution_root 2>/dev/null)"
  for f in ${RECS[@]+"${RECS[@]}"}; do
    if ! label="$(jq -er '.label' "$f" 2>/dev/null)"; then printf 'BAD  %s\n' "$f"; bad=1; continue; fi
    while IFS= read -r g; do
      nfiles=$((nfiles + 1))
      [[ -e "$EXEC/$g" ]] || { printf 'MISSING %s: %s\n' "$label" "$g"; bad=1; }
    done < <(jq -r '.files[]' "$f")
    printf 'ok   %-50s %s file(s)\n' "$label" "$(jq '.files | length' "$f")"
  done
  echo "== ${#RECS[@]} gensrc records, $nfiles generated files"
  compiles="$(python3 -c '
import json, sys
dec = json.JSONDecoder(); data = open(sys.argv[1]).read(); i = 0; n = 0
while i < len(data):
    while i < len(data) and data[i].isspace(): i += 1
    if i >= len(data): break
    o, i = dec.raw_decode(data, i)
    outs = [x.get("path", "") for x in o.get("actualOutputs", [])]
    if o.get("mnemonic") in ("Javac", "Turbine", "KotlinCompile") and not any("-exec" in p for p in outs):
        n += 1; print(o.get("mnemonic"), o.get("targetLabel"), file=sys.stderr)
print(n)' "$WORK.exec.json")"
  echo "== target-configuration Javac/Turbine/KotlinCompile actions: $compiles"
  ((compiles == 0)) || bad=1
fi
if ((PARSE_CHECK && !bad)); then
  gd_example parse_infos "${INFOS[@]}" | grep -v '^ok ' || bad=1
fi
exit "$bad"
