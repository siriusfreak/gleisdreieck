#!/usr/bin/env bash
# aspect-smoke.sh — live smoke test of the vendored intellij aspect (DESIGN.md §5.1a WP0.5 task 2; extended by WP8a).
#
# Copies a fixture workspace to a stable scratch dir, hand-materialises third_party/intellij-aspect into
# <copy>/.bazelbsp (a bash/awk port of IA sdk/lib/{deploy,loads,transformers,config}.kt @7a2dc9bd), runs
#   bazel build --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect --output_groups=intellij-info //...
# with the workspace's .bazelversion (8.2.0 for fixtures) under --output_user_root=/tmp/gd-e2e-bazel, and checks that
# every *.intellij-info.txt reported in the BEP output group is valid JSON (D9 patch) with a `key.label`.
#
# Usage: scripts/aspect-smoke.sh [options] [WORKSPACE]          (default WORKSPACE: fixtures/ws-minimal)
#   --rules R,R           rule sets to enable (IA `Rules` names: CC FOREIGN_CC PYTHON JAVA KOTLIN SCALA GO PROTO
#                         LEGACY_RULES_PROTO PLATFORMS); default: none (only run_info/test_info/extra_rules_info)
#   --builtin R,R         rule sets whose loads are stripped (builtin rules; implies --rules entry)
#   --map R=@@canonical   repo for a rule set, e.g. JAVA=@@rules_java+ (repeatable; implies --rules entry)
#   --attr-aspects a,b    attr_aspects of the generated aspect (default: walk all attributes)
#   --drop-no-ide         generate drop_no_ide = True
#   --work DIR            scratch copy (default /tmp/gd-e2e/aspect-smoke/<workspace name>)
#   --infos-out DIR       copy the produced info files (pretty-printed) to DIR
#   --materialize-only D  only write the materialised aspect into D/.bazelbsp and exit (no bazel); used by
#                         scripts/record-fixtures.sh (WP12a)
#   --targets "P ..."     target patterns (default: //...)
# Env: BAZEL (default /opt/homebrew/bin/bazel), GD_OUTPUT_USER_ROOT (default /tmp/gd-e2e-bazel).
# Exit: 0 = all info files valid JSON; 1 = invalid/none; 2 = usage; other = bazel exit code.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IA="$ROOT/third_party/intellij-aspect"
BAZEL="${BAZEL:-/opt/homebrew/bin/bazel}"
OUR="${GD_OUTPUT_USER_ROOT:-/tmp/gd-e2e-bazel}"
PREFIX=".bazelbsp"

RULES="" BUILTIN="" MAPS="" ATTR_ASPECTS="" DROP_NO_IDE=0 WORK="" INFOS_OUT="" MATERIALIZE_ONLY="" TARGETS="//..."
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
    -h|--help) sed -n '2,24p' "$0"; exit 0 ;;
    -*) echo "unknown option: $1" >&2; exit 2 ;;
    *) WS="$1"; shift ;;
  esac
done
WS="${WS:-$ROOT/fixtures/ws-minimal}"
WS="$(cd "$WS" && pwd)"

has_rule() { [[ ",$RULES," == *",$1,"* ]]; }
is_builtin() { [[ ",$BUILTIN," == *",$1,"* ]]; }
map_of() { local m; for m in $MAPS; do [[ "${m%%=*}" == "$1" ]] && { echo "${m#*=}"; return 0; }; done; return 1; }

# Rule set -> default repo name in IA loads (IA sdk/lib/aspectchoice.kt `Rules`).
ALL_RULES="CC FOREIGN_CC PYTHON JAVA KOTLIN SCALA GO PROTO LEGACY_RULES_PROTO PLATFORMS"
repo_of() {
  case "$1" in
    CC) echo "@rules_cc" ;; FOREIGN_CC) echo "@rules_foreign_cc" ;; PYTHON) echo "@rules_python" ;;
    JAVA) echo "@rules_java" ;; KOTLIN) echo "@rules_kotlin" ;; SCALA) echo "@rules_scala" ;; GO) echo "@rules_go" ;;
    PROTO) echo "@protobuf" ;; LEGACY_RULES_PROTO) echo "@rules_proto" ;; PLATFORMS) echo "@platforms" ;;
    *) echo "unknown rule set: $1" >&2; exit 2 ;;
  esac
}

# Modules of `aspect_ide` in order (IA config/BUILD = intellij/modules.bzl MODULES + rules_proto_info), file:rulesets.
IDE_MODULES="run_info: test_info: extra_rules_info: cc_info:CC foreign_cc_info:FOREIGN_CC cc_toolchain_info:CC
java_info:JAVA java_toolchain_info:JAVA java_common_info:JAVA,KOTLIN,SCALA jvm_info:JAVA,KOTLIN,SCALA kotlin_info:KOTLIN
scala_info:SCALA go_info:GO py_info:PYTHON python_info:PYTHON protobuf_info:PROTO proto_info:PROTO,LEGACY_RULES_PROTO
rules_proto_info:LEGACY_RULES_PROTO"
CC_DEBUG_MODULES="cc_debug_info:CC platform_info:PLATFORMS"

modules_for() { # IA definition.kt modulesFor: empty rulesets or any intersection
  local spec file sets r out=""
  for spec in $1; do
    file="${spec%%:*}"; sets="${spec#*:}"
    if [[ -z "$sets" ]]; then out="$out $file"; continue; fi
    for r in ${sets//,/ }; do if has_rule "$r"; then out="$out $file"; break; fi; done
  done
  echo "$out"
}

# Port of IA sdk/lib/loads.kt transformFile + the transformer list of deploy.kt deployAspectZip.
transform_file() { # $1 = source file; writes to stdout
  local map_args="" r m field_cc=0 field_py=0 field_java=0 scala="" platforms="" builtin_repos=""
  for r in $ALL_RULES; do
    if m="$(map_of "$r")"; then map_args="$map_args $(repo_of "$r")=$m"; fi
    if is_builtin "$r"; then builtin_repos="$builtin_repos $(repo_of "$r")"; fi
  done
  is_builtin CC && field_cc=1
  is_builtin PYTHON && field_py=1
  is_builtin JAVA && field_java=1
  scala="$(map_of SCALA || true)"
  if m="$(map_of PLATFORMS)"; then platforms="$m"; elif is_builtin PLATFORMS; then platforms="@@platforms"; fi
  awk -v prefix="$PREFIX" -v maps="$map_args" -v builtin="$builtin_repos" -v fcc="$field_cc" -v fpy="$field_py" \
      -v fjava="$field_java" -v scala="$scala" -v platforms="$platforms" '
    BEGIN {
      n = split(maps, mm, " "); for (i = 1; i <= n; i++) { split(mm[i], kv, "="); MAP[kv[1]] = kv[2] }
      n = split(builtin, bb, " "); for (i = 1; i <= n; i++) BUILTIN[bb[i]] = 1
      nl = 0; nx = 0
    }
    # LOAD_STATEMENT_RX = ^load\("([^"]+)",([^)]+)\)$
    match($0, /^load\("[^"]+",[^)]+\)$/) {
      body = substr($0, 7, length($0) - 7)            # strip load(" and trailing )
      q = index(body, "\""); module = substr(body, 1, q - 1); args = substr(body, q + 2)
      gsub(/^[ \t]+|[ \t]+$/, "", args)
      nl++; ARGS[nl] = args
      if (substr(module, 1, 1) == ":") { KIND[nl] = "rel"; PATH_[nl] = module; REPO[nl] = "" }
      else if (substr(module, 1, 2) == "//") { KIND[nl] = "abs"; PATH_[nl] = substr(module, 3); REPO[nl] = "" }
      else if (match(module, /^@[^\/]+\/\//)) {
        KIND[nl] = "ext"; REPO[nl] = substr(module, 1, RLENGTH - 2); PATH_[nl] = substr(module, RLENGTH + 1)
      } else { print "invalid module identifier: " module > "/dev/stderr"; exit 3 }
      next
    }
    { nx++; LINE[nx] = $0 }
    function prepend(text,   i) { for (i = nx; i >= 1; i--) LINE[i + 1] = LINE[i]; LINE[1] = text; nx++ }
    function field_load(name, repl,   i, hit) {      # TransformFieldLoad
      hit = 0
      for (i = 1; i <= nl; i++) if (!DEL[i] && KIND[i] == "ext" && index(ARGS[i], name) > 0) { DEL[i] = 1; hit = 1 }
      if (hit) prepend(name " = " repl)
    }
    END {
      for (i = 1; i <= nl; i++) {
        if (KIND[i] == "abs") PATH_[i] = prefix "/" PATH_[i]                         # TransformRelativePaths
        if (KIND[i] == "ext" && (REPO[i] in MAP)) REPO[i] = MAP[REPO[i]]            # TransformExternalRepositories
      }
      if (fcc) field_load("CC_TOOLCHAIN_TYPE", "Label(\"@bazel_tools//tools/cpp:toolchain_type\")")
      if (fpy) field_load("PYTHON_TOOLCHAIN_TYPE", "Label(\"@bazel_tools//tools/python:toolchain_type\")")
      if (fjava) field_load("JAVA_SEMANTICS", "struct(JAVA_TOOLCHAIN_TYPE = Label(\"@bazel_tools//tools/jdk:toolchain_type\"))")
      if (scala != "") {                                                             # TransformScalaToolchainType
        hit = 0; k = 0
        for (i = 1; i <= nx; i++) { if (index(LINE[i], "SCALA_TOOLCHAIN_TYPE = ") == 1) { hit = 1 } else { k++; T[k] = LINE[i] } }
        if (hit) { nx = k; for (i = 1; i <= k; i++) LINE[i] = T[i]; prepend("SCALA_TOOLCHAIN_TYPE = \"" scala "//scala:toolchain_type\"") }
      }
      if (platforms != "")                                                           # TransformPlatformsRepository
        for (i = 1; i <= nx; i++) if (LINE[i] ~ /^PLATFORM_[A-Za-z0-9_]+ = "@platforms\/\/[^"]+"/) sub(/@platforms/, platforms, LINE[i])
      for (i = 1; i <= nl; i++) if (KIND[i] == "ext" && (REPO[i] in BUILTIN)) DEL[i] = 1   # TransformBuiltinRules
      out = ""; first = 1
      for (i = 1; i <= nl; i++) {
        if (DEL[i]) continue
        r = (KIND[i] == "abs") ? "//" : (KIND[i] == "rel") ? "" : REPO[i] "//"
        out = out (first ? "" : "\n") "load(\"" r PATH_[i] "\", " ARGS[i] ")"; first = 0
      }
      printf "%s\n", out
      for (i = 1; i <= nx; i++) printf "%s%s", LINE[i], (i < nx ? "\n" : "")
    }' "$1"
}

gen_aspect_file() { # $1 = name, $2 = module specs (IA config.kt generateAspectFile)
  local mods m loads="" list="" attrs
  mods="$(modules_for "$2")"
  for m in $mods; do
    loads="${loads}load(\"//$PREFIX/modules:$m.bzl\", $m = \"module\")"$'\n'
    list="${list:+$list, }$m"
  done
  attrs="    modules = [$list],"$'\n'"    container = \"//$PREFIX/config:module_container\","
  if [[ -n "$ATTR_ASPECTS" ]]; then
    local a q=""; for a in ${ATTR_ASPECTS//,/ }; do q="${q:+$q, }\"$a\""; done
    attrs="$attrs"$'\n'"    attr_aspects = [$q],"
  fi
  ((DROP_NO_IDE)) && attrs="$attrs"$'\n'"    drop_no_ide = True,"
  printf '\n# generated by //sdk/lib/config.kt - do not edit\n\nload("//%s/intellij:aspect.bzl", "intellij_configure_aspect")\n%s\n\n%s = intellij_configure_aspect(\n%s\n)\n' \
    "$PREFIX" "${loads%$'\n'}" "$1" "$attrs"
}

materialize() { # $1 = workspace root (writes $1/.bazelbsp), $2 = bazel version
  # Staged, then synced with --checksum: unchanged files keep their mtime/content so Bazel's analysis cache survives
  # (IA config.kt writeFileIfContentDiffers).
  local final="$1/$PREFIX" stage dest f d
  stage="$(mktemp -d "${TMPDIR:-/tmp}/gd-aspect-stage.XXXXXX")"; dest="$stage/$PREFIX"
  mkdir -p "$dest/config"
  # archive_ide.zip = common/ intellij/ modules/ (*.bzl, common/third_party/*.bzl) + a generated BUILD per package
  for d in common intellij modules; do
    mkdir -p "$dest/$d"; printf '# generated BUILD file' > "$dest/$d/BUILD"
    while IFS= read -r f; do
      mkdir -p "$dest/$(dirname "$f")"
      transform_file "$IA/$f" > "$dest/$f"
    done < <(cd "$IA" && find "$d" -type f -name '*.bzl' | sort)
  done
  printf '# generated by //sdk/lib/config.kt - do not edit\n\nload("//%s/modules:module.bzl", "intellij_module")\n\nintellij_module.container(\n    name = "module_container",\n    visibility = ["//visibility:public"],\n)' \
    "$PREFIX" > "$dest/config/BUILD"
  local os; os="$(uname -s | tr '[:upper:]' '[:lower:]')"; [[ "$os" == darwin ]] && os="mac os x"
  printf '\n# generated by //sdk/lib/config.kt - do not edit\n\nconfig = struct(\n  bazel_version = "%s",\n  os = "%s",\n)\n' \
    "$2" "$os" > "$dest/config/config.bzl"
  gen_aspect_file intellij_aspect "$IDE_MODULES" > "$dest/config/aspect.bzl"
  gen_aspect_file intellij_cc_debug_aspect "$CC_DEBUG_MODULES" > "$dest/config/cc_debug_aspect.bzl"
  mkdir -p "$final"
  rsync -r --checksum --delete "$dest/" "$final/"   # no -t: identical files stay untouched (ctime)
  rm -rf "$stage"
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
exit "$bad"
