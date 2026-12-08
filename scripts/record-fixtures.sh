#!/usr/bin/env bash
# record-fixtures.sh — stage-1 recorder of real Bazel outputs (DESIGN.md §5.2 WP12a, normative layout §6.7).
#
# For each fixture workspace and Bazel version it copies the workspace to a scratch dir, runs the commands of a full
# sync exactly as the plugin issues them (info, options probe, quick-sync query, mod dump_repo_mapping / graph /
# show_repo, aspect build with the hand-materialised aspect of scripts/aspect-smoke.sh) followed by builds, build
# errors, per-language test runs and `bazel run --script_path`, and writes
#
#   fixtures/recorded/bazel-<ver>/<ws>/
#     MANIFEST.md                generated: exact argv, exit code, duration and outputs of every command, normalisation
#     info.txt semantics.txt dump_repo_mapping*.txt show_repo*.{txt,ndjson} mod_graph.json query.ndjson targets.txt
#     infos/*.json               aspect info files (raw json.encode output, D9)
#     bep-<name>.json            BEP JSON of every command that wrote one (probe, sync, build, build-error, test-<v>)
#     test-output/<v>.txt        merged console (stdout+stderr in arrival order) of `bazel test --test_output=all`
#     testlogs/<v>/<rel>         every test.xml named by that run's BEP (<rel> = path below bazel-testlogs)
#     run-scripts/<name>.sh      `bazel run --script_path` scripts
#     transcripts/<NN>-<cmd>.json   FakeIo replay transcripts (format below)
#
# Every text file is normalised: $EXEC_ROOT, $OUTPUT_BASE, $OUTPUT_USER_ROOT, $DATA (the stand-in for the plugin data
# dir that holds BEP/pattern/query files), $WORKSPACE (scratch copy of the workspace), $HOME and $DARWIN_USER_DIR, each in
# both the /private/tmp and /tmp spelling (macOS realpath); the host name becomes gd-host, the user name gd-user. Recording never uses Bazel 6.x
# (D11): versions < 7 are refused and `bazel info release` is checked against the requested version.
#
# Transcript format (§6.7): {"argv_prefix": [cmd, second arg cut after "="], "argv": [...full argv after the program,
# startup options excluded...], "chunks": [{"stdout", "stderr", "after_ms"}], "exit": <code> | "killed",
# "duration_ms": N, "writes": [{"from_arg": "--flag", "file": "rel"} | {"abs": "$PLACEHOLDER/...", "file": "rel"}]}.
# Chunks group the output that arrived within 500 ms windows (≤ 1 MiB per stream, UTF-8 boundaries kept);
# `after_ms` = milliseconds since the previous chunk (the spawn for the first one); a trailing empty chunk carries the
# delay between the last output and the process exit.
#
# Usage: scripts/record-fixtures.sh [options] [ws-minimal|ws-multilang|PATH]...      (default: ws-minimal ws-multilang)
#   --versions V[,V]   Bazel versions (default: the workspace's .bazelversion, i.e. 8.2.0); 6.x is refused
#   --profile P        full (default): sync sequence + query/mod samples + builds + tests + run scripts;
#                      core: sync sequence + query/mod samples only (used for the optional 7.x/9.x recordings)
#   --out DIR          output root (default fixtures/recorded)
#   --work DIR         scratch root (default /tmp/gd-e2e/record); per run <work>/<ver>/<ws> and <ws>.data
#   --tool-tag T       --tool_tag value (default gleisdreieck:<plugin/plugin.toml version>)
#   --no-clean         skip the unrecorded `bazel clean` + `shutdown` before the first command (default: outputs and
#                      action cache are cleared and the server is stopped, so 01-info starts a server like a first
#                      open and builds/compiles really run; external repositories stay cached)
#   --expunge          `bazel clean --expunge` + `shutdown` in every scratch copy when done (frees the output base)
#   --keep-going       continue with the next workspace/version when one fails
#   --check            no recording: validate the tree under --out (transcript schema, `writes` targets, info/BEP
#                      JSON, `bazel info release` = directory version ≥ 7, MANIFEST.md present, no host paths, ≤ 5 MiB)
#   --self-test        no Bazel: test the capture helper (chunks, UTF-8 carry, 1 MiB cap, kill) and normalisation
# Env: BAZEL (default /opt/homebrew/bin/bazel), GD_OUTPUT_USER_ROOT (default /tmp/gd-e2e-bazel).
# Needs: bash ≥ 3.2, perl (core JSON::PP, IPC::Open3), jq, rsync, sed. Exit: 0 ok, 1 failure, 2 usage.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BAZEL="${BAZEL:-/opt/homebrew/bin/bazel}"
OUR="${GD_OUTPUT_USER_ROOT:-/tmp/gd-e2e-bazel}"
OUT_ROOT="$ROOT/fixtures/recorded"
WORK_ROOT="/tmp/gd-e2e/record"
VERSIONS=""
PROFILE="full"
EXPUNGE=0
KEEP_GOING=0
CLEAN=1
MODE=record
PLUGIN_VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/plugin/plugin.toml" | head -n1)"
TOOL_TAG="gleisdreieck:${PLUGIN_VERSION:-0.0.0}"
QUICK_SYNC_ATTRS="name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,importpath,embed,generator_name"
BUCKET_MS=500
# Recorder-only startup options (not part of the recorded argv): contained output root, no user/system rc files.
STARTUP=(--output_user_root="$OUR" --nohome_rc --nosystem_rc)
# Bazel copies the whole client environment into BEP (`--client_env`), so it runs with a minimal, anonymous one.
CLEAN_ENV=(env -i "HOME=$HOME" "USER=gd-user" "LOGNAME=gd-user" "LANG=en_US.UTF-8" "TMPDIR=/tmp"
  "PATH=$(dirname "$BAZEL"):/usr/bin:/bin:/usr/sbin:/sbin")

usage() { sed -n '2,47p' "$0"; }
die() { echo "record-fixtures: $*" >&2; exit 1; }
log() { printf '== %s\n' "$*" >&2; }

WSS=()
while (($#)); do
  case "$1" in
    --versions) VERSIONS="${2//,/ }"; shift 2 ;;
    --profile) PROFILE="$2"; shift 2 ;;
    --out) OUT_ROOT="$2"; shift 2 ;;
    --work) WORK_ROOT="$2"; shift 2 ;;
    --tool-tag) TOOL_TAG="$2"; shift 2 ;;
    --expunge) EXPUNGE=1; shift ;;
    --no-clean) CLEAN=0; shift ;;
    --keep-going) KEEP_GOING=1; shift ;;
    --check) MODE=check; shift ;;
    --self-test) MODE=selftest; shift ;;
    -h|--help) usage; exit 0 ;;
    -*) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
    *) WSS+=("$1"); shift ;;
  esac
done
case "$PROFILE" in full|core) ;; *) echo "--profile must be full or core" >&2; exit 2 ;; esac
((${#WSS[@]})) || WSS=(ws-minimal ws-multilang)
for tool in perl jq rsync sed; do command -v "$tool" >/dev/null || die "missing tool: $tool"; done

# ---------------------------------------------------------------------------------------------------------------------
# Capture helper: runs a command, records stdout/stderr/merged console and a transcript skeleton with timed chunks.
CAPTURE_PL="$(mktemp "${TMPDIR:-/tmp}/gd-record-capture.XXXXXX")"
trap 'rm -f "$CAPTURE_PL"' EXIT
cat > "$CAPTURE_PL" <<'PERL'
use strict;
use warnings;
use IPC::Open3 qw(open3);
use IO::Select;
use Symbol qw(gensym);
use Time::HiRes qw(time);
use JSON::PP;
use Encode qw(decode);

# usage: capture.pl <prefix> <bucket_ms> <argv_json> -- <program> <args...>
my ($prefix, $bucket_ms, $argv_json, $sep, @cmd) = @ARGV;
die "usage" unless defined $sep && $sep eq '--' && @cmd;
my $max_chunk = 1024 * 1024;
my $t0 = time;
my $err = gensym;
my $pid = open3(my $in, my $out, $err, @cmd);
close $in;
open my $fo, '>:raw', "$prefix.stdout" or die;
open my $fe, '>:raw', "$prefix.stderr" or die;
open my $fa, '>:raw', "$prefix.console" or die;
my $sel = IO::Select->new($out, $err);
my @events;    # [ms, 0|1, bytes]
while ($sel->count) {
    for my $fh ($sel->can_read) {
        my $n = sysread($fh, my $buf, 65536);
        if (!$n) { $sel->remove($fh); next; }
        my $ms = int((time - $t0) * 1000);
        my $s  = ($fh == $out) ? 0 : 1;
        print { $s ? $fe : $fo } $buf;
        print $fa $buf;
        push @events, [$ms, $s, $buf];
    }
}
waitpid($pid, 0);
my $status = $?;
my $end_ms = int((time - $t0) * 1000);
close $fo; close $fe; close $fa;

# Split off an incomplete trailing UTF-8 sequence (carried over to the next chunk).
sub split_utf8 {
    my ($b) = @_;
    my $len = length $b;
    for my $back (1 .. 3) {
        last if $back > $len;
        my $c = ord(substr($b, $len - $back, 1));
        next if ($c & 0xC0) == 0x80;    # continuation byte: look further back
        if ($c >= 0xC0) {
            my $need = $c >= 0xF0 ? 4 : $c >= 0xE0 ? 3 : 2;
            return (substr($b, 0, $len - $back), substr($b, $len - $back)) if $need > $back;
        }
        last;
    }
    return ($b, '');
}

my @chunks;
my ($start, $last_ms, $prev_emit) = (undef, 0, 0);
my @buf   = ('', '');
my @carry = ('', '');
my $flush = sub {
    my ($final) = @_;
    my @txt;
    for my $s (0, 1) {
        my ($ok, $rest) = $final ? ($carry[$s] . $buf[$s], '') : split_utf8($carry[$s] . $buf[$s]);
        $carry[$s] = $rest;
        $txt[$s] = decode('UTF-8', $ok);    # malformed bytes become U+FFFD
        $buf[$s] = '';
    }
    return if $txt[0] eq '' && $txt[1] eq '';
    push @chunks, { stdout => $txt[0], stderr => $txt[1], after_ms => $last_ms - $prev_emit };
    $prev_emit = $last_ms;
};
for my $e (@events) {
    my ($ms, $s, $b) = @$e;
    if (defined $start && ($ms - $start >= $bucket_ms || length($buf[$s]) + length($b) > $max_chunk)) {
        $flush->(0);
        undef $start;
    }
    while (length($b) > $max_chunk) {    # a single huge read: cut into ≤ 1 MiB pieces
        $buf[$s] .= substr($b, 0, $max_chunk, '');
        $last_ms = $ms;
        $flush->(0);
    }
    $start = $ms unless defined $start;
    $buf[$s] .= $b;
    $last_ms = $ms;
}
$flush->(1);
if ($end_ms - $prev_emit > 0) {
    push @chunks, { stdout => '', stderr => '', after_ms => $end_ms - $prev_emit };
}
my $exit = ($status & 127) ? 'killed' : ($status >> 8);
my $argv = JSON::PP->new->decode($argv_json);
my @prefix = ($argv->[0] // '');
if (defined $argv->[1]) {
    my $second = $argv->[1];
    $second =~ s/=.*\z/=/s;
    push @prefix, $second;
}
my $doc = {
    argv_prefix => \@prefix,
    argv        => $argv,
    chunks      => \@chunks,
    exit        => $exit,
    duration_ms => $end_ms,
    writes      => [],
};
open my $ft, '>:raw', "$prefix.transcript.json" or die;
print $ft JSON::PP->new->utf8->canonical->pretty->encode($doc);
close $ft;
print "$exit\n";
PERL

# ---------------------------------------------------------------------------------------------------------------------
# Per-run state (set by record_one): WS_COPY, DATA, STAGE, VER, VER_MAJOR, MANIFEST_ROWS, NN
json_array() { jq -cn '$ARGS.positional' --args -- "$@"; }

# rec NAME [--bep REL] [--script REL] -- ARGS... : run `bazel ARGS` in WS_COPY; sets RC; writes transcript NN-NAME.
# --bep REL: the command writes --build_event_json_file; the BEP is copied to REL (from_arg write).
# --script REL: the command writes --script_path; copied to REL (from_arg write).
rec() {
  local name="$1"; shift
  local bep="" script=""
  while [[ "$1" != "--" ]]; do
    case "$1" in
      --bep) bep="$2"; shift 2 ;;
      --script) script="$2"; shift 2 ;;
      *) die "rec: bad option $1" ;;
    esac
  done
  shift
  NN=$((NN + 1))
  local id; id="$(printf '%02d' "$NN")-$name"
  local raw="$STAGE/.raw/$id"
  mkdir -p "$STAGE/.raw" "$STAGE/transcripts"
  log "[$VER $(basename "$WS_COPY")] $id: bazel $*"
  RC="$(cd "$WS_COPY" && perl "$CAPTURE_PL" "$raw" "$BUCKET_MS" "$(json_array "$@")" -- \
    "${CLEAN_ENV[@]}" "USE_BAZEL_VERSION=$VER" "$BAZEL" "${STARTUP[@]}" "$@")"
  local writes="[]" arg
  if [[ -n "$bep" ]]; then
    for arg in "$@"; do
      if [[ "$arg" == --build_event_json_file=* ]]; then
        if [[ -f "${arg#*=}" ]]; then
          cp "${arg#*=}" "$STAGE/$bep"
          writes="$(jq -c --arg f "$bep" '. + [{from_arg: "--build_event_json_file", file: $f}]' <<<"$writes")"
        fi
      fi
    done
  fi
  if [[ -n "$script" ]]; then
    for arg in "$@"; do
      if [[ "$arg" == --script_path=* && -f "${arg#*=}" ]]; then
        mkdir -p "$(dirname "$STAGE/$script")"
        cp "${arg#*=}" "$STAGE/$script"
        writes="$(jq -c --arg f "$script" '. + [{from_arg: "--script_path", file: $f}]' <<<"$writes")"
      fi
    done
  fi
  jq --argjson w "$writes" '.writes += $w' "$raw.transcript.json" > "$STAGE/transcripts/$id.json"
  CUR_TRANSCRIPT="$STAGE/transcripts/$id.json"
  CUR_RAW="$raw"
  local dur; dur="$(jq -r .duration_ms "$raw.transcript.json")"
  local outs="${bep:+$bep }${script:+$script }" shown
  shown="$(jq -rn '$ARGS.positional | map(if test("^[A-Za-z0-9_@%+=:,./-]+$") then . else @sh end) | join(" ")' \
    --args -- "$@")"
  MANIFEST_ROWS+=("| \`transcripts/$id.json\` | \`bazel $shown\` | $RC | ${dur} ms | ${outs% } |")
}

# add_write ABS REL: record that the current command produced file ABS, copied to REL.
add_write() {
  mkdir -p "$(dirname "$STAGE/$2")"
  cp "$1" "$STAGE/$2"
  jq --arg a "$1" --arg f "$2" '.writes += [{abs: $a, file: $f}]' "$CUR_TRANSCRIPT" > "$CUR_TRANSCRIPT.tmp"
  mv "$CUR_TRANSCRIPT.tmp" "$CUR_TRANSCRIPT"
}

note() { NOTES+=("$*"); }
out_note() { local f="$1"; shift; OUT_NOTES+=("| \`$f\` | $* |"); }

# Files of a BEP JSON: info files of the build, test.xml of every test result. Output: absolute paths.
bep_info_files() {
  jq -r 'select(.namedSetOfFiles) | .namedSetOfFiles.files[]? | select(.name | endswith(".intellij-info.txt")) | .uri' \
    "$1" | sed 's#^file://##' | sort -u
}
bep_test_xmls() {
  jq -r 'select(.testResult) | .testResult.testActionOutput[]? | select(.name == "test.xml") | .uri' "$1" \
    | sed 's#^file://##' | sort -u
}

# ---------------------------------------------------------------------------------------------------------------------
sync_sequence() {
  local multilang="$1"
  local info_keys=(release execution_root output_base workspace bazel-bin bazel-testlogs output_path starlark-semantics)
  rec info -- info "${info_keys[@]}"
  [[ "$RC" == 0 ]] || die "bazel info failed (exit $RC)"
  cp "$CUR_RAW.stdout" "$STAGE/info.txt"
  out_note info.txt "stdout of \`bazel info ${info_keys[*]}\`"
  local release; release="$(sed -n 's/^release: release //p' "$CUR_RAW.stdout")"
  [[ "$release" == "$VER" ]] || die "bazel reported release '$release', expected $VER"
  sed -n 's/^starlark-semantics: //p' "$CUR_RAW.stdout" > "$STAGE/semantics.txt"
  out_note semantics.txt "value of the \`starlark-semantics:\` line of info.txt"
  EXEC_ROOT="$(sed -n 's/^execution_root: //p' "$CUR_RAW.stdout")"
  OUTPUT_BASE="$(sed -n 's/^output_base: //p' "$CUR_RAW.stdout")"

  # S2b options probe (U-22).
  rec build --bep bep-probe.json -- build "--tool_tag=$TOOL_TAG" --nobuild --curses=no --color=no \
    --noprogress_in_terminal_title "--build_event_json_file=$DATA/bep-probe.json" \
    --build_event_json_file_upload_mode=wait_for_upload_complete
  out_note bep-probe.json "options probe BEP (\`optionsParsed.cmdLine\`), exit $RC"

  # S4 quick sync before the aspect exists: `Skipping '//.bazelbsp/...'` + exit 3 (U-19, §4.2.1).
  local patterns_expr='"//..."'
  if ((multilang)); then patterns_expr='"//..." - "//broken/..."'; fi
  printf 'attr("tags", "^((?!manual|no-ide).)*$", kind(rule, %s)) - "//.bazelbsp/..."\n' "$patterns_expr" \
    > "$DATA/query.txt"
  cp "$DATA/query.txt" "$STAGE/query-expr.txt"
  out_note query-expr.txt "quick-sync expression file passed with \`--query_file\`"
  rm -rf "$WS_COPY/.bazelbsp"
  local qargs=(query "--query_file=$DATA/query.txt" --output=streamed_jsonproto --keep_going --consistent_labels
    "--proto:output_rule_attrs=$QUICK_SYNC_ATTRS" --proto:default_values=false --noproto:rule_inputs_and_outputs)
  rec query -- "${qargs[@]}"
  note "Transcript $(printf '%02d' "$NN") is the first quick sync, before \`.bazelbsp/\` exists: exit $RC; its \`ERROR: Skipping '//.bazelbsp/...'\` line is expected (§4.2.1)."

  # S5 repo mapping and rule-set inputs (bzlmod).
  rec mod -- mod dump_repo_mapping ""
  cp "$CUR_RAW.stdout" "$STAGE/dump_repo_mapping.txt"
  out_note dump_repo_mapping.txt "\`mod dump_repo_mapping \"\"\` (one JSON object per requested repo)"
  local mapping="$CUR_RAW.stdout"
  rec mod -- mod graph --output=json
  cp "$CUR_RAW.stdout" "$STAGE/mod_graph.json"
  out_note mod_graph.json "\`mod graph --output=json\`"

  # Rule-set repos among the root module's direct deps (HG BazelRuleSetProvider names), as canonical names.
  local rs_names=() map_args=() n canon rs
  for n in rules_java:JAVA rules_kotlin:KOTLIN rules_python:PYTHON rules_go:GO rules_cc:CC; do
    canon="$(jq -r --arg k "${n%%:*}" '.[$k] // empty' "$mapping" | head -n1)"
    rs="${n#*:}"
    if [[ -n "$canon" ]] && jq -e --arg k "${n%%:*}" '.dependencies[]? | select(.apparentName == $k or .name == $k)' \
        "$STAGE/mod_graph.json" >/dev/null; then
      rs_names+=("@@$canon")
      map_args+=(--map "$rs=@@$canon")
    fi
  done
  if ((${#rs_names[@]})); then
    if ((VER_MAJOR >= 9)); then
      rec mod -- mod show_repo --output=streamed_jsonproto "${rs_names[@]}"
      cp "$CUR_RAW.stdout" "$STAGE/show_repo.ndjson"
      out_note show_repo.ndjson "\`mod show_repo --output=streamed_jsonproto\` of the rule-set repos"
    else
      rec mod -- mod show_repo "${rs_names[@]}"
      cp "$CUR_RAW.stdout" "$STAGE/show_repo.txt"
      out_note show_repo.txt "\`mod show_repo\` (text stanzas) of the rule-set repos"
    fi
  fi

  # S6 materialise (hand port of IA sdk/lib, scripts/aspect-smoke.sh), canonical bindings for every rule set found.
  "$ROOT/scripts/aspect-smoke.sh" ${map_args[@]+"${map_args[@]}"} --materialize-only "$WS_COPY" "$WS_COPY" >&2
  note "Aspect materialised by \`scripts/aspect-smoke.sh --materialize-only\` with ${map_args[*]:-no rule sets}."

  # S7 sync build (§4.2.3 outputBase route; no build_tag_filters in rc files → only -no-ide).
  printf '%s\n' "//..." > "$DATA/targets.txt"
  if ((multilang)); then printf '%s\n' "-//broken/..." >> "$DATA/targets.txt"; fi
  cp "$DATA/targets.txt" "$STAGE/targets.txt"
  out_note targets.txt "\`--target_pattern_file\` of the sync build"
  rec build --bep bep-sync.json -- build "--tool_tag=$TOOL_TAG" \
    --aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect --output_groups=intellij-info --keep_going \
    --norun_validations --skip_incompatible_explicit_targets --build_tag_filters=-no-ide --curses=no --color=no \
    --noprogress_in_terminal_title '--remote_download_regex=.*\.intellij-info\.txt$' \
    "--build_event_json_file=$DATA/bep-sync.json" --build_event_json_file_upload_mode=wait_for_upload_complete \
    "--target_pattern_file=$DATA/targets.txt"
  # A failing sync is recorded as is (e.g. rule sets too old for the Bazel version); `--keep_going` still names the
  # info files of every target that analysed.
  [[ "$RC" == 0 ]] || note "**The sync build (transcript $(printf '%02d' "$NN")) failed with exit $RC**; see its stderr."
  out_note bep-sync.json "aspect sync build BEP, exit $RC"
  local f base count=0
  while IFS= read -r f; do
    base="$(basename "$f" .intellij-info.txt)"
    # Same basename twice (one label in two output directories/configurations): suffix the bazel-out directory.
    if [[ -e "$STAGE/infos/$base.json" ]]; then
      base="$base@$(sed -n 's#.*/bazel-out/\([^/]*\)/.*#\1#p' <<<"$f")"
      [[ -e "$STAGE/infos/$base.json" ]] && die "info file name collision: $base"
    fi
    add_write "$f" "infos/$base.json"
    count=$((count + 1))
  done < <(bep_info_files "$STAGE/bep-sync.json")
  ((count)) || note "The sync build named no info files."
  out_note "infos/*.json" "$count aspect info files named by bep-sync.json (raw bytes, one JSON object per file)"
  SYNC_LAST="$NN"
}

# rec_test VARIANT [FLAG... | --cached] -- LABELS...  (argv of an exported bz-t config, §4.4.1, + --nocache_test_results
# unless --cached); writes test-output/VARIANT.txt, bep-test-VARIANT.json and testlogs/VARIANT/.
rec_test() {
  local variant="$1"; shift
  local extra=()
  while [[ "$1" != "--" ]]; do extra+=("$1"); shift; done
  shift
  local nocache=(--nocache_test_results)
  local e; for e in ${extra[@]+"${extra[@]}"}; do [[ "$e" == "--cached" ]] && nocache=(); done
  local flags=()
  for e in ${extra[@]+"${extra[@]}"}; do [[ "$e" == "--cached" ]] || flags+=("$e"); done
  rec test --bep "bep-test-$variant.json" -- test "$@" "--build_event_json_file=$DATA/bep-test-$variant.json" \
    --test_output=all --curses=no --color=yes ${flags[@]+"${flags[@]}"} \
    '--remote_download_regex=.*/test\.log' '--remote_download_regex=.*/test\.xml' \
    '--remote_download_regex=.*/test\.lcov' ${nocache[@]+"${nocache[@]}"}
  mkdir -p "$STAGE/test-output"
  cp "$CUR_RAW.console" "$STAGE/test-output/$variant.txt"
  local f n=0
  if [[ -f "$STAGE/bep-test-$variant.json" ]]; then
    while IFS= read -r f; do
      [[ -f "$f" ]] || continue
      add_write "$f" "testlogs/$variant/${f#*/testlogs/}"
      n=$((n + 1))
    done < <(bep_test_xmls "$STAGE/bep-test-$variant.json")
  fi
  out_note "test-output/$variant.txt" "\`bazel test $* --test_output=all\` merged console, exit $RC; $n test.xml in testlogs/$variant/"
}

rec_run_script() { # NAME LABEL [FLAGS...]
  local name="$1" label="$2"; shift 2
  rec run --script "run-scripts/$name.sh" -- run "--script_path=$DATA/run-$name.sh" --curses=no --color=no "$@" "$label"
  if [[ -f "$STAGE/run-scripts/$name.sh" ]]; then
    out_note "run-scripts/$name.sh" "\`bazel run --script_path\` of \`$label\`${1:+ with $*}, exit $RC"
  else
    note "Transcript $(printf '%02d' "$NN") (\`run --script_path\` of \`$label\`${1:+ with $*}) wrote no script: exit $RC."
  fi
}

# Query and mod samples after the sync sequence (both profiles).
extras_query_mod() {
  # Quick sync after materialisation (clean exit 0): the normative query.ndjson.
  rec query -- query "--query_file=$DATA/query.txt" --output=streamed_jsonproto --keep_going --consistent_labels \
    "--proto:output_rule_attrs=$QUICK_SYNC_ATTRS" --proto:default_values=false --noproto:rule_inputs_and_outputs
  cp "$CUR_RAW.stdout" "$STAGE/query.ndjson"
  out_note query.ndjson "quick-sync query output with \`.bazelbsp/\` present, exit $RC"
  # Multi-repo dump_repo_mapping (zip of one JSON object per requested repo, WP6).
  local canon_all=()
  while IFS= read -r c; do canon_all+=("$c"); done < <(jq -r '[.[]] | map(select(. != "")) | unique | .[]' \
    "$STAGE/dump_repo_mapping.txt" | head -n 3)
  rec mod -- mod dump_repo_mapping "" ${canon_all[@]+"${canon_all[@]}"}
  cp "$CUR_RAW.stdout" "$STAGE/dump_repo_mapping-multi.txt"
  out_note dump_repo_mapping-multi.txt "\`mod dump_repo_mapping \"\" ${canon_all[*]:-}\`"
  # show_repo of every repo visible from the main repo (local, http_archive and extension repos).
  local all=()
  while IFS= read -r c; do all+=("@@$c"); done < <(jq -r '[.[]] | map(select(. != "")) | unique | .[]' \
    "$STAGE/dump_repo_mapping.txt")
  if ((${#all[@]})); then
    rec mod -- mod show_repo "${all[@]}"
    cp "$CUR_RAW.stdout" "$STAGE/show_repo-all.txt"
    out_note show_repo-all.txt "\`mod show_repo\` (text) of all repos visible from the main repo, exit $RC"
    if ((VER_MAJOR >= 9)); then
      rec mod -- mod show_repo --output=streamed_jsonproto "${all[@]}"
      cp "$CUR_RAW.stdout" "$STAGE/show_repo-all.ndjson"
      out_note show_repo-all.ndjson "\`mod show_repo --output=streamed_jsonproto\` of the same repos, exit $RC"
    fi
  fi
}

# The daemon's T1 package list (`index_query::package_list_query`) of an external repository and of the main
# repository, with and without `--consistent_labels` (Bazel prints apparent `@name//pkg` without it). Recorded last so
# that the numbers of the other transcripts stay put.
extras_package_lists() {
  local pl=(query --output=package --keep_going --order_output=no)
  rec query -- "${pl[@]}" -- @rules_java//...
  cp "$CUR_RAW.stdout" "$STAGE/package_list-rules_java.txt"
  out_note package_list-rules_java.txt "stdout of \`${pl[*]} -- @rules_java//...\` (apparent \`@rules_java//pkg\`), exit $RC"
  rec query -- "${pl[@]}" --consistent_labels -- @rules_java//...
  cp "$CUR_RAW.stdout" "$STAGE/package_list-rules_java-consistent.txt"
  out_note package_list-rules_java-consistent.txt "the same with \`--consistent_labels\` (canonical names), exit $RC"
  rec query -- "${pl[@]}" --consistent_labels -- //...
  cp "$CUR_RAW.stdout" "$STAGE/package_list-main-consistent.txt"
  out_note package_list-main-consistent.txt "\`${pl[*]} --consistent_labels -- //...\` (\`@@//pkg\`), exit $RC"
}

extras_build() {
  local multilang="$1"
  # Plain build of the project (build action of §4.3).
  local pats=(//...)
  if ((multilang)); then pats=(-- //... -//broken/...); fi
  rec build --bep bep-build.json -- build "--tool_tag=$TOOL_TAG" --keep_going --curses=no --color=no \
    --noprogress_in_terminal_title "--build_event_json_file=$DATA/bep-build.json" \
    --build_event_json_file_upload_mode=wait_for_upload_complete "${pats[@]}"
  out_note bep-build.json "build of the project, exit $RC"
}

rec_build_error() { # LABELS...
  rec build --bep bep-build-error.json -- build "--tool_tag=$TOOL_TAG" --keep_going --curses=no --color=no \
    --noprogress_in_terminal_title "--build_event_json_file=$DATA/bep-build-error.json" \
    --build_event_json_file_upload_mode=wait_for_upload_complete "$@"
  cp "$CUR_RAW.console" "$STAGE/build-error.txt"
  out_note bep-build-error.json "build of deliberately broken targets ($*), exit $RC"
  out_note build-error.txt "merged console of that build (compiler diagnostics samples)"
}

plan_ws_minimal() {
  sync_sequence 0
  extras_query_mod
  [[ "$PROFILE" == full ]] || return 0
  extras_build 0
  rec_build_error //broken:fails //broken:depends_on_failure
  rm -f /tmp/gd-ws-minimal-flaky.marker
  rec_test custom -- //tests:pass_test //tests:fail_test
  rec_test custom-sharded --runs_per_test=2 -- //tests:sharded_test
  rm -f /tmp/gd-ws-minimal-flaky.marker
  rec_test custom-flaky -- //tests:flaky_test
  rm -f /tmp/gd-ws-minimal-flaky.marker
  rec_test custom-timeout --test_timeout=2 -- //tests:timeout_test
  rec_test custom-skipped --skip_incompatible_explicit_targets -- //tests:skipped_test
  rec_test custom-failed-to-build --keep_going -- //tests:broken_dep_test //tests:pass_test
  rec_test custom-cached --cached -- //tests:pass_test //tests:fail_test
  rec_test custom-all -- //tests:all
  rm -f /tmp/gd-ws-minimal-flaky.marker
  rec_run_script tools-hello //tools:hello
  rec_run_script tools-stamp //tools:stamp
  rec_run_script tests-pass_test //tests:pass_test
}

plan_ws_multilang() {
  sync_sequence 1
  extras_query_mod
  [[ "$PROFILE" == full ]] || { extras_package_lists; return 0; }
  extras_build 1
  rec_build_error //broken:java //broken:kotlin //broken:cpp //broken:go
  rec_test java -- //java:test //java:failing_test
  rec_test kotlin -- //kotlin:test
  rec_test python -- //python:test //python:failing_test //python:pytest_test
  rec_test go -- //go:test //go:failing_test
  rec_test go-testv --test_env=GO_TEST_WRAP_TESTV=1 -- //go:test //go:failing_test
  rec_test cpp -- //cpp:failing_test
  rec_test cpp-sharded -- //cpp:test
  rec_test cpp-failed-to-build --keep_going -- //broken:cpp_test //cpp:failing_test
  rec_run_script java-binary //java:binary
  rec_run_script java-test //java:test
  rec_run_script kotlin-binary //kotlin:binary
  rec_run_script python-main //python/main:main
  rec_run_script go-binary //go:binary
  rec_run_script go-test //go:test
  rec_run_script cpp-binary //cpp:binary
  rec_run_script cpp-test //cpp:test --test_sharding_strategy=disabled
  rec_run_script cpp-test-sharded //cpp:test
  extras_package_lists
}

plan_generic() {
  sync_sequence 0
  extras_query_mod
  [[ "$PROFILE" == full ]] || return 0
  extras_build 0
}

# ---------------------------------------------------------------------------------------------------------------------
# Replace host paths by placeholders in every text file of the stage (most specific first; the /private/tmp spelling
# before /tmp, which is a substring of it), then the host name and the user name (whole words).
# shellcheck disable=SC2016 # the placeholders are literal `$NAME` strings
normalise_stage() {
  local pairs=() real
  add_sub() { # PATH PLACEHOLDER
    local path="$1" ph="$2"
    [[ -n "$path" ]] || return 0
    case "$path" in
      /private/*) pairs+=("$path" "$ph" "${path#/private}" "$ph") ;;
      /tmp/*|/var/*) pairs+=("/private$path" "$ph" "$path" "$ph") ;;
      *) pairs+=("$path" "$ph") ;;
    esac
  }
  add_sub "$EXEC_ROOT" '$EXEC_ROOT'
  add_sub "$OUTPUT_BASE" '$OUTPUT_BASE'
  real="$(cd "$OUR" && pwd -P)"
  add_sub "$real" '$OUTPUT_USER_ROOT'
  add_sub "$OUR" '$OUTPUT_USER_ROOT'
  add_sub "$DATA" '$DATA'
  add_sub "$WS_COPY" '$WORKSPACE'
  add_sub "$HOME" '$HOME'
  # macOS per-user temp/cache root (Bazel 9's launcher passes DARWIN_USER_{TEMP,CACHE}_DIR as --client_env).
  local darwin_tmp; darwin_tmp="$(getconf DARWIN_USER_TEMP_DIR 2>/dev/null || true)"
  if [[ -n "$darwin_tmp" ]]; then add_sub "$(dirname "$darwin_tmp")" '$DARWIN_USER_DIR'; fi
  find "$STAGE" -type f -not -path "$STAGE/.raw/*" -print0 | GD_HOST="$(hostname)" GD_HOST_SHORT="$(hostname -s)" GD_USER="$(id -un)" \
    xargs -0 perl -pi -e '
      BEGIN { @p = splice(@ARGV, 0, '"${#pairs[@]}"'); }
      for (my $i = 0; $i < @p; $i += 2) { my ($f, $t) = @p[$i, $i + 1]; s/\Q$f\E/$t/g; }
      s/(?<![\w.-])\Q$ENV{GD_HOST}\E(?![\w-])/gd-host/g if length $ENV{GD_HOST};
      s/(?<![\w.-])\Q$ENV{GD_HOST_SHORT}\E(?![\w-])/gd-host/g if length $ENV{GD_HOST_SHORT};
      s/(?<![\w.-])\Q$ENV{GD_USER}\E(?![\w-])/gd-user/g if length $ENV{GD_USER};
    ' "${pairs[@]}"
}

write_manifest() {
  local ws_name="$1" src="$2"
  {
    echo "# Recorded fixtures — Bazel $VER, $ws_name"
    echo
    echo "Generated by \`scripts/record-fixtures.sh --versions $VER --profile $PROFILE $ws_name\` (WP12a, DESIGN.md §6.7)"
    echo "on $(date -u +%Y-%m-%d) ($(uname -s) $(uname -m)). Source workspace: \`$src\` (copied to a scratch dir"
    echo "before every run; \`.bazelversion\` = $VER). Do not edit by hand; re-run the script instead."
    echo
    echo "## Normalisation"
    echo "Host paths in every file (transcripts, BEP, info files, scripts, consoles) are replaced, most specific first,"
    echo "in both the \`/private/tmp\` and \`/tmp\` spelling: \`\$EXEC_ROOT\` (\`bazel info execution_root\`),"
    echo "\`\$OUTPUT_BASE\`, \`\$OUTPUT_USER_ROOT\` (\`--output_user_root\`, holds the install base), \`\$DATA\` (stand-in"
    echo "for the plugin data dir holding BEP, pattern and query files), \`\$WORKSPACE\` (the scratch copy), \`\$HOME\` and"
    echo "\`\$DARWIN_USER_DIR\` (macOS per-user temp/cache root, \`getconf DARWIN_USER_TEMP_DIR\`/..);"
    echo "the machine's host name becomes \`gd-host\` and the user name \`gd-user\`. Bazel ran with \`env -i\` and only"
    echo "HOME, USER=gd-user, LOGNAME=gd-user, LANG, TMPDIR=/tmp, PATH and USE_BAZEL_VERSION (BEP copies the client"
    echo "environment), with the startup options \`--output_user_root=\$OUTPUT_USER_ROOT --nohome_rc --nosystem_rc\`."
    echo "Nothing else is rewritten: timestamps, pids, durations, hashes and configuration ids are real."
    echo "BEP \`file://\` URIs therefore read \`file://\$EXEC_ROOT/...\`; FakeIo substitutes the placeholders."
    echo
    echo "## Transcripts"
    echo "One JSON file per command in execution order (\`NN\`); 01–$(printf '%02d' "$SYNC_LAST") are the full-sync sequence of DESIGN.md"
    echo "§4.2.2 (info → options probe → quick-sync query → mod dump_repo_mapping/graph/show_repo → aspect build), the"
    echo "rest are later commands. Fields: \`argv_prefix\` (command word and second argument cut after \`=\`), \`argv\`"
    echo "(full argv after the program; the recorder's startup options are not part of it),"
    echo "\`chunks\` (output grouped per ${BUCKET_MS} ms; \`after_ms\` = delay since the previous chunk or the spawn; a final"
    echo "empty chunk carries the delay until exit), \`exit\`, \`duration_ms\`, \`writes\` (files the process produced,"
    echo "\`from_arg\` = path given by that flag, \`abs\` = absolute path; \`file\` = copy in this directory)."
    echo
    if ((CLEAN)); then
      echo "- Before transcript 01 the recorder ran \`bazel clean\` and \`bazel shutdown\` (not recorded): 01 starts the"
      echo "  server and every action really runs (external repositories come from the warm repository cache)."
    fi
    for n in ${NOTES[@]+"${NOTES[@]}"}; do echo "- $n"; done
    echo
    echo "## Commands"
    echo "| Transcript | Command (normalised argv) | Exit | Duration | Outputs |"
    echo "|---|---|---|---|---|"
    for r in "${MANIFEST_ROWS[@]}"; do echo "$r"; done
    echo
    echo "## Files"
    echo "| File | Content |"
    echo "|---|---|"
    for r in "${OUT_NOTES[@]}"; do echo "$r"; done
    echo
    echo "Sizes: $(du -sk "$STAGE" | cut -f1) KiB total before trimming; trimmed files are listed above."
  } > "$STAGE/MANIFEST.md"
}

record_one() { # WS-ARG VERSION
  local arg="$1" src ws_name
  case "$arg" in
    ws-minimal|ws-multilang) src="$ROOT/fixtures/$arg" ;;
    *) src="$arg" ;;
  esac
  [[ -d "$src" ]] || die "no such workspace: $arg"
  src="$(cd "$src" && pwd)"
  ws_name="$(basename "$src")"
  VER="$2"
  [[ -n "$VER" ]] || VER="$(tr -d '[:space:]' < "$src/.bazelversion")"
  VER_MAJOR="${VER%%.*}"
  [[ "$VER_MAJOR" =~ ^[0-9]+$ ]] || die "bad Bazel version: $VER"
  ((VER_MAJOR >= 7)) || die "Bazel $VER is not supported (D11: 7.5+, 8.2+, 9.x; never record with 6.x)"

  WS_COPY="$WORK_ROOT/$VER/$ws_name"
  DATA="$WORK_ROOT/$VER/$ws_name.data"
  STAGE="$WORK_ROOT/$VER/$ws_name.rec"
  mkdir -p "$WS_COPY"
  rsync -rl --checksum --delete --exclude '/bazel-*' --exclude '/.bazelbsp' --exclude '/.e2e.bazelrc' \
    --exclude '/MODULE.bazel.lock' "$src/" "$WS_COPY/"
  [[ -f "$src/MODULE.bazel.lock" && "$VER" == "$(tr -d '[:space:]' < "$src/.bazelversion")" ]] \
    && cp "$src/MODULE.bazel.lock" "$WS_COPY/MODULE.bazel.lock"
  printf '%s\n' "$VER" > "$WS_COPY/.bazelversion"
  printf 'startup --output_user_root=%s\n' "$OUR" > "$WS_COPY/.e2e.bazelrc"
  rm -rf "$DATA" "$STAGE"; mkdir -p "$DATA" "$STAGE"
  if ((CLEAN)) && [[ -d "$WS_COPY" ]]; then
    (cd "$WS_COPY" && "${CLEAN_ENV[@]}" "USE_BAZEL_VERSION=$VER" "$BAZEL" "${STARTUP[@]}" clean >/dev/null 2>&1 \
      && "${CLEAN_ENV[@]}" "USE_BAZEL_VERSION=$VER" "$BAZEL" "${STARTUP[@]}" shutdown >/dev/null 2>&1) || true
  fi
  NN=0; SYNC_LAST=0; MANIFEST_ROWS=(); OUT_NOTES=(); NOTES=(); EXEC_ROOT=""; OUTPUT_BASE=""

  case "$ws_name" in
    ws-minimal) plan_ws_minimal ;;
    ws-multilang) plan_ws_multilang ;;
    *) plan_generic ;;
  esac

  rm -rf "$STAGE/.raw"
  write_manifest "$ws_name" "${src#"$ROOT"/}"
  normalise_stage
  local dest="$OUT_ROOT/bazel-$VER/$ws_name"
  mkdir -p "$dest"
  rsync -r --checksum --delete "$STAGE/" "$dest/"
  log "wrote $dest ($(du -sh "$dest" | cut -f1))"
  if ((EXPUNGE)); then
    (cd "$WS_COPY" && "${CLEAN_ENV[@]}" "USE_BAZEL_VERSION=$VER" "$BAZEL" "${STARTUP[@]}" clean --expunge \
      >/dev/null 2>&1 && "${CLEAN_ENV[@]}" "USE_BAZEL_VERSION=$VER" "$BAZEL" "${STARTUP[@]}" shutdown >/dev/null 2>&1) \
      || true
  fi
}

# ---------------------------------------------------------------------------------------------------------------------
CHECK_ERRORS=0
check_err() { echo "check: $*" >&2; CHECK_ERRORS=$((CHECK_ERRORS + 1)); }

# Validates a recorded tree (acceptance of WP12a: layout, schema, normalisation, size, never Bazel 6).
check_tree() {
  local root="$1" d t f ver rel total n_dirs=0 n_tr=0 n_info=0 n_bep=0
  [[ -d "$root" ]] || die "no such directory: $root"
  total="$(find "$root" -type f -exec cat {} + | wc -c | tr -d ' ')"
  ((total <= 5 * 1024 * 1024)) || check_err "total size $total bytes > 5 MiB"
  for d in "$root"/bazel-*/*/; do
    [[ -d "$d" ]] || continue
    d="${d%/}"; n_dirs=$((n_dirs + 1))
    ver="$(basename "$(dirname "$d")")"; ver="${ver#bazel-}"
    [[ "${ver%%.*}" =~ ^[0-9]+$ && "${ver%%.*}" -ge 7 ]] || check_err "$d: unsupported Bazel version $ver (D11)"
    [[ -f "$d/MANIFEST.md" ]] || check_err "$d: MANIFEST.md missing"
    rel="$(sed -n 's/^release: release //p' "$d/info.txt" 2>/dev/null || true)"
    [[ "$rel" == "$ver" ]] || check_err "$d/info.txt: release '$rel' != $ver"
    for t in "$d"/transcripts/*.json; do
      [[ -f "$t" ]] || { check_err "$d: no transcripts"; break; }
      n_tr=$((n_tr + 1))
      jq -e '. as $t | ($t.argv_prefix | type == "array" and length >= 1 and all(type == "string"))
        and ($t.argv | type == "array")
        and ([range(0; $t.argv_prefix | length) as $i | ($t.argv[$i] // "") | startswith($t.argv_prefix[$i])] | all)
        and (.chunks | type == "array" and all(.[]; (.stdout | type == "string") and (.stderr | type == "string")
          and (.stdout | length) <= 1048576 and (.stderr | length) <= 1048576
          and (.after_ms | type == "number" and . >= 0)))
        and ((.exit | type == "number") or .exit == "killed")
        and (.writes | type == "array" and all(.[]; (.file | type == "string")
          and ((.from_arg | type == "string") or (.abs | type == "string" and startswith("$")))))' \
        "$t" >/dev/null 2>&1 || check_err "$t: transcript schema"
      while IFS= read -r f; do
        [[ -f "$d/$f" ]] || check_err "$t: written file $f missing"
      done < <(jq -r '.writes[]?.file' "$t" 2>/dev/null)
    done
    for f in "$d"/infos/*.json; do
      [[ -f "$f" ]] || continue
      n_info=$((n_info + 1))
      jq -e '.key.label | type == "string"' "$f" >/dev/null 2>&1 || check_err "$f: not an info file"
    done
    for f in "$d"/bep-*.json; do
      [[ -f "$f" ]] || continue
      n_bep=$((n_bep + 1))
      jq -e 'has("id")' "$f" >/dev/null 2>&1 || check_err "$f: not BEP NDJSON"
      # D11: the Bazel that wrote the BEP is the directory's version (never 6.x).
      rel="$(jq -r 'select(.started) | .started.buildToolVersion' "$f" 2>/dev/null | head -n1)"
      [[ "$rel" == "$ver" ]] || check_err "$f: started.buildToolVersion '$rel' != $ver"
    done
  done
  ((n_dirs)) || check_err "$root: no bazel-<ver>/<ws> directories"
  [[ -d "$root/bazel-8.2.0/ws-minimal" && -d "$root/bazel-8.2.0/ws-multilang" ]] \
    || check_err "$root: the mandatory 8.2.0 recordings are missing"
  local leaks
  leaks="$(grep -rlE '/private/(tmp|var)/|/Users/|/home/[a-z]|/var/folders/' "$root" --exclude=VERIFICATION.md || true)"
  [[ -z "$leaks" ]] || check_err "unnormalised host paths in: $(tr '\n' ' ' <<<"$leaks")"
  leaks="$(grep -rlw -e "$(id -un)" "$root" --exclude=VERIFICATION.md || true)"
  [[ -z "$leaks" ]] || check_err "user name in: $(tr '\n' ' ' <<<"$leaks")"
  leaks="$(grep -rlwF -e "$(hostname -s)" "$root" --exclude=VERIFICATION.md || true)"
  [[ -z "$leaks" ]] || check_err "host name in: $(tr '\n' ' ' <<<"$leaks")"
  echo "check: $n_dirs recording dirs, $n_tr transcripts, $n_info info files, $n_bep BEP files, $total bytes," \
    "$CHECK_ERRORS error(s)"
  ((CHECK_ERRORS == 0))
}

self_test() {
  local tmp out t fails=0
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/gd-record-selftest.XXXXXX")"
  st_fail() { echo "self-test FAILED: $*" >&2; fails=$((fails + 1)); }
  # 1. chunks, stream separation, a UTF-8 sequence split across two 500 ms windows, exit code, argv_prefix
  out="$(perl "$CAPTURE_PL" "$tmp/a" "$BUCKET_MS" '["build","--tool_tag=x","//..."]' -- /bin/sh -c \
    'printf "out1\n"; printf "err1\n" >&2; sleep 0.7; printf "\303"; sleep 0.7; printf "\251\n"; exit 3')"
  t="$tmp/a.transcript.json"
  [[ "$out" == 3 ]] || st_fail "exit code: $out"
  [[ "$(jq -r '[.chunks[].stdout] | join("")' "$t")" == "$(printf 'out1\n\303\251')" ]] || st_fail "stdout join"
  [[ "$(jq -r '[.chunks[].stderr] | join("")' "$t")" == "err1" ]] || st_fail "stderr join"
  jq -e '[.chunks[] | select(.stdout != "" or .stderr != "")] | length >= 2' "$t" >/dev/null || st_fail "no time split"
  jq -e 'all(.chunks[]; .stdout | test("\uFFFD") | not)' "$t" >/dev/null || st_fail "UTF-8 sequence broken"
  jq -e '([.chunks[].after_ms] | add) == .duration_ms' "$t" >/dev/null || st_fail "after_ms do not add up"
  jq -e '.argv_prefix == ["build", "--tool_tag="] and .writes == []' "$t" >/dev/null || st_fail "argv_prefix"
  cmp -s "$tmp/a.stdout" <(printf 'out1\n\303\251\n') || st_fail "raw stdout file"
  [[ "$(wc -c < "$tmp/a.console" | tr -d ' ')" == 13 ]] || st_fail "console size"
  # 2. output larger than 1 MiB in one window is cut into ≤ 1 MiB chunks
  perl "$CAPTURE_PL" "$tmp/b" "$BUCKET_MS" '["query"]' -- /bin/sh -c 'head -c 2500000 /dev/zero | tr "\0" a' >/dev/null
  jq -e '([.chunks[].stdout | length] | add) == 2500000 and all(.chunks[]; (.stdout | length) <= 1048576)' \
    "$tmp/b.transcript.json" >/dev/null || st_fail "1 MiB cap"
  jq -e '.argv_prefix == ["query"] and .exit == 0' "$tmp/b.transcript.json" >/dev/null || st_fail "single-word argv"
  # 3. killed by a signal
  out="$(perl "$CAPTURE_PL" "$tmp/c" "$BUCKET_MS" '["info"]' -- /bin/sh -c 'kill -9 $$')"
  if ! [[ "$out" == killed ]] || ! jq -e '.exit == "killed"' "$tmp/c.transcript.json" >/dev/null; then
    st_fail "killed: $out"
  fi
  # 4. normalisation: /private spelling first, $DATA before $WORKSPACE, host and user names
  STAGE="$tmp/stage"; mkdir -p "$STAGE" "$tmp/our"
  OUR="$tmp/our"; EXEC_ROOT="/tmp/gdst/ob/execroot/_main"; OUTPUT_BASE="/tmp/gdst/ob"
  WS_COPY="/tmp/gdst/ws-minimal"; DATA="/tmp/gdst/ws-minimal.data"
  printf '%s\n' "/private/tmp/gdst/ws-minimal.data/bep.json /tmp/gdst/ws-minimal/BUILD /private/tmp/gdst/ob/execroot/_main/x" \
    "/tmp/gdst/ob/external/y $HOME/z BUILD_HOST=$(hostname) BUILD_USER=$(id -un) $tmp/our/install" > "$STAGE/f.txt"
  # host name only as a whole word (no rewrite inside longer identifiers)
  printf "x%sx host=%s.\n" "$(hostname -s)" "$(hostname -s)" > "$STAGE/g.txt"
  normalise_stage
  # shellcheck disable=SC2016 # literal placeholders
  [[ "$(cat "$STAGE/f.txt")" == "$(printf '%s\n' '$DATA/bep.json $WORKSPACE/BUILD $EXEC_ROOT/x' \
    '$OUTPUT_BASE/external/y $HOME/z BUILD_HOST=gd-host BUILD_USER=gd-user $OUTPUT_USER_ROOT/install')" ]] \
    || st_fail "normalisation: $(cat "$STAGE/f.txt")"
  [[ "$(cat "$STAGE/g.txt")" == "x$(hostname -s)x host=gd-host." ]] || st_fail "host name boundaries: $(cat "$STAGE/g.txt")"
  rm -rf "$tmp"
  ((fails == 0)) && echo "self-test: ok"
  ((fails == 0))
}

case "$MODE" in
  check) check_tree "$OUT_ROOT"; exit $? ;;
  selftest) self_test; exit $? ;;
esac

status=0
for ws in "${WSS[@]}"; do
  if [[ -n "$VERSIONS" ]]; then vers="$VERSIONS"; else vers="-"; fi
  for v in $vers; do
    [[ "$v" == "-" ]] && v=""
    if ((KEEP_GOING)); then
      (record_one "$ws" "$v") || { echo "record-fixtures: $ws ${v:-default} failed" >&2; status=1; }
    else
      record_one "$ws" "$v"
    fi
  done
done
exit "$status"
