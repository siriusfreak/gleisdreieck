#!/usr/bin/env bash
# perf-daemon.sh — v3 daemon benchmarks and acceptance numbers (docs/DESIGN-v3-daemon.md §1.4 as re-baselined in
# v3.2, §17; §12.1 WP27, §12.3; §16.6: "CI" criteria run locally on this machine, which is also the reference machine).
#
# Prints every §1.4 metric with its kind (CI/Ref), bound (ours/Bazel/FS), budget, measured value and status, and exits
# non-zero on a miss. Measurement rules of §1.4: (1) the run starts with a quiet-machine check (1-minute load average
# <= 2, no busy Bazel server; otherwise Ref misses are reported as LOADED, not counted); (2) daemon memory is the macOS
# physical footprint, RSS next to it at 1.25x the budget (Linux: RSS); (3) the daemon share of a full T1 comes from the
# daemon log (`--daemon`).
#
#   scripts/perf-daemon.sh [options]
#     --scale S          R100k (default) | R1M | R5M | <targets>
#     --mode ci|ref      assertion mode: ci = 3x budget (default up to R100k), ref = 1x (default above)
#     --profile P        realistic (default; bare at R5M) | bare           (generator profile, §12.3)
#     --emit E           generator --emit list (default: workspace,query-ndjson; query-ndjson at R5M)
#     --seed N           generator seed (default 1)
#     --work DIR         scratch directory (default /tmp/gd-perf-daemon); generated workspaces are cached there
#     --regen            regenerate even if a cached workspace with the same parameters exists
#     --quiet-wait S     wait up to S seconds for a quiet machine before starting (default 0: just record it)
#     --bazel            Bazel-side numbers: T1 query lower bounds (main and qob lanes), the R-3 main-server tax and the
#                        T1 decoding CPU (every shard's output piped through the daemon's decoder, WP29)
#     --lanes L          lanes for --bazel (default main,qob)
#     --format F         T1 output format for --bazel: proto (default; the daemon's) | json
#     --watchfs          with --bazel: also run the main lane with --watchfs (INFO, §17.4; ids *_watchfs)
#     --shard-packages N packages per T1 shard for --bazel (default 3000, §5.4.2)
#     --daemon           start gleisdreieckd (temp HOME) and run the RPC latency suite, memory (footprint + RSS), idle
#                        CPU, ensure times and the daemon share of the first T1 (from its log); then restart it on
#                        its index and measure index open and steady memory in the fresh process (`bench steady`);
#                        the daemon log is copied to <work>/daemon-<scale>.log (found by the workspace's state-dir
#                        hash: one --work HOME can hold the state of several scales)
#     --load-sync        with --daemon: also measure editor latency during a sync: daemon side from the
#                        `status.daemon.latency` window (the §1.4 row) and the client round trip (INFO upper bound);
#                        then, on the restarted daemon after `bench steady`, `bench jobs`: T3 one file, the P0 waits
#                        behind T1 and T2 work, and the memory peak scenario (re-index + T2)
#     --no-jobs          with --load-sync: skip `bench jobs`
#     --settle-s S       idle settle period before every steady-memory sample (default 60; bench STEADY_SETTLE_S)
#     --shape-check      generator vs real `bazel query` of Bazel 7.5.0, 8.2.0, 9.3.3 on a 1 000-target workspace
#     --alloc-bench      musl vs glibc allocator workload in Docker (Linux aarch64 container)
#     --results FILE     merge extra results (repeatable): TSV id/scale/value/unit/note, or the JSON lines of the WP23
#                        harness (GD_PERF_OUT of crates/gd-daemon/tests/index/perf.rs; lane-less ids are mapped);
#                        several values of one row gate with the worst (largest) one, all values in the note
#     --report FILE      also write a Markdown report (for docs/reports/)
#     --strict           also fail on metrics without a verdict (pending, bound-ok, ub-over, loaded) and, in ref mode,
#                        without the quiet-machine check (release gate)
#     --keep-bazel       leave the benchmark Bazel servers running (default: shut down)
#   Env: BAZEL (default /opt/homebrew/bin/bazel), CARGO_TARGET_DIR, CARGO_FLAGS (default --offline).
#
# Measurement policies of the daemon rows (gate round 3, G3-5..G3-7):
#   ensure_cold/_running  `bench ensure`, right after the quiet check and the generator, before any Bazel step: warm
#                         FS cache (one `print-meta` exec first: the first exec of a freshly linked engine pays the
#                         macOS code-signature check, recorded as ensure_first_exec), then 5 cold starts with no
#                         daemon running and a fresh HOME each, 3 running ensures after each; medians gate, all values
#                         in the note. (`bench measure` is not used: its 100 ms `ps` sampling adds 150-250 ms.)
#   footprint/rss_steady  idle daemon after a settle period (--settle-s), averaged over 10 s with one idle client:
#                         (a) the long-lived daemon after its first T1 + suite, (b) after T2 with --load-sync, (c) a
#                         fresh daemon restarted on that index with the block cache warmed by the suite. The worst
#                         gates. WP23 harness steady values are INFO (`*_steady_harness`).
#   editor_under_load_p99 daemon side (dispatch -> reply written) from the `status.daemon.latency` window around T2.
#   index_open            `bench steady`: first root.open of the restarted daemon -> index served (client side).
#   t3_one_file_main, p0_wait_t1/_t2, footprint/rss_peak
#                         `bench jobs` (tools/daemon-e2e/src/jobs.rs) after the steady step, so its jobs do not touch
#                         the steady samples. The WP23 harness's memory values are its test process: INFO
#                         (`*_harness`, gate G4-6).
#   T3 rows (G5-1)        per lane of the T1: this script's daemon indexes on `main` (default queryServer), so it
#                         measures `t3_one_file_main`, gated at 1.5 s + the run's measured `main_tax` (--bazel; without
#                         it + the 3.0 s tax guard). `t3_one_file` (T1 on qob, plain 1.5 s) needs a daemon with
#                         queryServer = separate: `daemon-e2e bench jobs --steps t3 --t1-lane qob` against it. The
#                         restarted daemon has no cached S1-S6, so its first T3 also runs `bazel info`, the options
#                         probe and the `mod` commands: reported as `t3_one_file_prep` (INFO), not in the row.
#   p0_wait_t1/_t2        the blocker the P0 job waited for is the main-lane command whose `done` record precedes the
#                         P0 spawn in the job journal (G5-2); its end is the earlier bound of the journal reads.
#   memory                proc_pid_rusage (ri_phys_footprint, lifetime peak, resident size) through one python3
#                         reader; the `footprint` tool is only a fallback (it hung system-wide in gate round 4).
#
# Exit: 0 all measured metrics within budget; 1 a miss (or --strict and no verdict); 2 usage; 3 a step failed.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=/dev/null
[ -f "$ROOT/scripts/env.sh" ] && source "$ROOT/scripts/env.sh"
BAZEL="${BAZEL:-/opt/homebrew/bin/bazel}"
read -r -a FLAGS <<< "${CARGO_FLAGS:---offline}"
export CARGO_PROFILE_RELEASE_STRIP="${CARGO_PROFILE_RELEASE_STRIP:-false}"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"

SCALE="R100k" MODE="" PROFILE="" EMIT="" SEED=1 WORK="/tmp/gd-perf-daemon" REGEN=0 DO_BAZEL=0 LANES="main,qob"
SHARD=3000 DO_DAEMON=0 LOAD_SYNC=0 DO_JOBS=1 SETTLE_S=60 SHAPE=0 ALLOC=0 REPORT="" STRICT=0 KEEP_BAZEL=0 QUIET_WAIT=0 FORMAT=proto WATCHFS=0
EXTRA_RESULTS=()
usage() { sed -n '2,73p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
while (($#)); do
    case "$1" in
        --scale) SCALE="$2"; shift ;;
        --mode) MODE="$2"; shift ;;
        --profile) PROFILE="$2"; shift ;;
        --emit) EMIT="$2"; shift ;;
        --seed) SEED="$2"; shift ;;
        --work) WORK="$2"; shift ;;
        --regen) REGEN=1 ;;
        --bazel) DO_BAZEL=1 ;;
        --lanes) LANES="$2"; shift ;;
        --format) FORMAT="$2"; shift ;;
        --watchfs) WATCHFS=1 ;;
        --quiet-wait) QUIET_WAIT="$2"; shift ;;
        --shard-packages) SHARD="$2"; shift ;;
        --daemon) DO_DAEMON=1 ;;
        --load-sync) LOAD_SYNC=1 ;;
        --no-jobs) DO_JOBS=0 ;;
        --settle-s) SETTLE_S="$2"; shift ;;
        --shape-check) SHAPE=1 ;;
        --alloc-bench) ALLOC=1 ;;
        --results) EXTRA_RESULTS+=("$2"); shift ;;
        --report) REPORT="$2"; shift ;;
        --strict) STRICT=1 ;;
        --keep-bazel) KEEP_BAZEL=1 ;;
        -h|--help) usage ;;
        *) echo "perf-daemon: unknown option $1" >&2; usage ;;
    esac
    shift
done

case "$SCALE" in
    R100k|r100k) TARGETS=100000 ;;
    R1M|r1m) TARGETS=1000000 ;;
    R5M|r5m) TARGETS=5000000 ;;
    *[!0-9]*|"") echo "perf-daemon: bad --scale $SCALE" >&2; exit 2 ;;
    *) TARGETS="$SCALE" ;;
esac
if [ -z "$PROFILE" ]; then if [ "$TARGETS" -gt 1000000 ]; then PROFILE=bare; else PROFILE=realistic; fi; fi
if [ -z "$EMIT" ]; then if [ "$TARGETS" -gt 1000000 ]; then EMIT=query-ndjson; else EMIT=workspace,query-ndjson; fi; fi
if [ -z "$MODE" ]; then if [ "$TARGETS" -le 100000 ]; then MODE=ci; else MODE=ref; fi; fi

step() { printf '\n==> %s\n' "$*" >&2; }
die() { echo "perf-daemon: $*" >&2; exit 3; }

mkdir -p "$WORK"
WORK="$(cd "$WORK" && pwd)"
# One run per work directory (concurrent runs would share generated workspaces and Bazel servers).
LOCK="$WORK/.perf-daemon.lock"
if ! mkdir "$LOCK" 2>/dev/null; then
    echo "perf-daemon: another run holds $LOCK (remove it if that run is gone)" >&2
    exit 3
fi
trap 'rmdir "$LOCK" 2>/dev/null || true' EXIT
RESULTS="$WORK/results-$SCALE.tsv"
: > "$RESULTS"
OUR="$WORK/bazel-our"

step "build xtask, daemon-e2e and the T1 decoder sink (release)"
XTASK="$TARGET_DIR/release/xtask"
BENCH=("$TARGET_DIR/release/daemon-e2e" bench)
SINK="$TARGET_DIR/release/examples/t1_sink"
if ! cargo build "${FLAGS[@]}" -q --release -p xtask -p daemon-e2e >&2 \
    || ! cargo build "${FLAGS[@]}" -q --release -p gd-bazel-cli --example t1_sink >&2; then
    # Other packages may be mid-edit in a shared tree; previously built tools are good enough for a benchmark run.
    [ -x "$XTASK" ] && [ -x "${BENCH[0]}" ] || die "cargo build failed"
    echo "perf-daemon: cargo build failed; using the previously built $XTASK and ${BENCH[0]}" >&2
fi

# Rule 1: is the machine quiet at the start (before the generator and Bazel load it)?
step "quiet-machine check (rule 1)"
"${BENCH[@]}" quiet --scale "$SCALE" --out "$RESULTS" --wait-s "$QUIET_WAIT" >&2 || die "bench quiet failed"

# ---------------------------------------------------------------------------------------------------- generator
GEN_ARGS=(--targets "$TARGETS" --profile "$PROFILE" --seed "$SEED" --emit "$EMIT")
KEY="$(printf '%s ' "${GEN_ARGS[@]}" | shasum | cut -c1-10)"
GEN="$WORK/gen-$SCALE-$PROFILE-$KEY"
if [ "$REGEN" = 1 ] || [ ! -f "$GEN/manifest.json" ] || [ ! -f "$GEN/gen.tsv" ]; then
    step "generate $SCALE ($PROFILE, emit $EMIT) -> $GEN"
    rm -rf "$GEN"
    mkdir -p "$GEN"
    : > "$GEN/gen.tsv.tmp"
    # §17.2: the NDJSON alone and the realistic workspace (file creation on APFS) have separate guards.
    case ",$EMIT," in *,workspace,*) GEN_ID=gen_workspace_seconds ;; *) GEN_ID=gen_ndjson_seconds ;; esac
    "${BENCH[@]}" measure --id "$GEN_ID" --rss-id gen_peak_rss --scale "$SCALE" --out "$GEN/gen.tsv.tmp" \
        --note "xtask gen-scale ${GEN_ARGS[*]}" -- "$XTASK" gen-scale --out "$GEN" "${GEN_ARGS[@]}" --force \
        || die "generator failed"
    DISK_KB="$(du -sk "$GEN" | cut -f1)"
    FILES="$(sed -n 's/.*"workspace_files": \([0-9]*\).*/\1/p' "$GEN/manifest.json")"
    QBYTES="$(sed -n 's/.*"query_bytes": \([0-9]*\).*/\1/p' "$GEN/manifest.json")"
    printf 'gen_disk\t%s\t%s\tMB\tgenerator output on disk (du), %s workspace files\n' "$SCALE" \
        "$(awk -v k="$DISK_KB" 'BEGIN{printf "%.1f", k/1024}')" "${FILES:-0}" >> "$GEN/gen.tsv.tmp"
    printf 'gen_query_ndjson\t%s\t%s\tMB\tquery-ndjson bytes (streamed_jsonproto, INDEX_ATTRS)\n' "$SCALE" \
        "$(awk -v b="${QBYTES:-0}" 'BEGIN{printf "%.1f", b/1000000}')" >> "$GEN/gen.tsv.tmp"
    mv "$GEN/gen.tsv.tmp" "$GEN/gen.tsv"
else
    step "reuse generated $SCALE workspace $GEN"
fi
cat "$GEN/gen.tsv" >> "$RESULTS"

# ---------------------------------------------------------------------------------------------------- daemon build
# Built before any Bazel step: `ensure` is measured on the still quiet machine (G3-6).
ENGINE=""
if [ "$DO_DAEMON" = 1 ]; then
    step "daemon: build gleisdreieckd (profile daemon)"
    if cargo build "${FLAGS[@]}" -q --profile daemon -p gd-daemon >&2 2>/dev/null \
        || cargo build "${FLAGS[@]}" -q --release -p gd-daemon >&2; then
        ENGINE="$TARGET_DIR/daemon/gleisdreieckd"
        [ -x "$ENGINE" ] || ENGINE="$TARGET_DIR/release/gleisdreieckd"
    fi
    HOME_DIR="$WORK/home"
    WS="$GEN/workspace"
    [ -d "$WS" ] || die "--daemon needs a generated workspace"
    mkdir -p "$HOME_DIR"
    # The daemon runs Bazel in the workspace like the user's IDE: without this its main-lane server would use the
    # default output user root (/private/var/tmp/_bazel_$USER). The generator writes no .bazelrc; the import is
    # added once and points at the benchmark's root (the same one `--bazel` passes explicitly).
    echo "startup --output_user_root=$OUR" > "$WS/.perf-daemon.bazelrc"
    grep -qxF 'try-import %workspace%/.perf-daemon.bazelrc' "$WS/.bazelrc" 2>/dev/null \
        || printf '%s\n' 'try-import %workspace%/.perf-daemon.bazelrc' >> "$WS/.bazelrc"
    if [ -n "$ENGINE" ]; then
        step "daemon: ensure cold/running (warm FS cache, fresh HOMEs, before the Bazel steps)"
        # Short HOMEs: the socket path must fit (a HOME of at most 54 characters, §3.2).
        EHOMES="$(mktemp -d /tmp/gd-ensure.XXXXXX)"
        "${BENCH[@]}" ensure --engine "$ENGINE" --workspace "$WS" --homes "$EHOMES" \
            --scale "$SCALE" --out "$RESULTS" >&2 || echo "perf-daemon: bench ensure failed" >&2
        rm -rf "$EHOMES"
    fi
fi

# ---------------------------------------------------------------------------------------------------- shape check
SHAPE_FAIL=0
if [ "$SHAPE" = 1 ]; then
    for v in 7.5.0 8.2.0 9.3.3; do
        step "shape check: generator vs bazel $v"
        S="$WORK/shape-$v"
        "$XTASK" gen-scale --out "$S" --targets 1000 --profile realistic --huge-package 100 --ext-repos 3 \
            --ext-targets 60 --broken-packages 1 --seed 7 --bazel-version "$v" --emit workspace,query-ndjson --force >&2
        echo 'kind(rule, //...)' > "$S/q.txt"
        set +e
        (cd "$S/workspace" && USE_BAZEL_VERSION="$v" "$BAZEL" --output_user_root="$OUR" --nohome_rc --nosystem_rc \
            query --query_file="$S/q.txt" --keep_going --order_output=no --consistent_labels --relative_locations \
            --output=streamed_jsonproto \
            --proto:output_rule_attrs=name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,importpath,embed,generator_name,generator_function,data,outs,out \
            --proto:default_values=false --noproto:rule_inputs_and_outputs > "$S/bazel.ndjson" 2> "$S/bazel.err")
        rc=$?
        (cd "$S/workspace" && USE_BAZEL_VERSION="$v" "$BAZEL" --output_user_root="$OUR" --nohome_rc --nosystem_rc \
            query //... --keep_going --output=package > "$S/bazel.packages" 2>/dev/null)
        "$XTASK" gen-scale --compare "$S/query/main.ndjson" "$S/bazel.ndjson" > "$S/diff.txt" 2>&1
        drc=$?
        "$XTASK" gen-scale --compare-lines "$S/query/packages.txt" "$S/bazel.packages" >> "$S/diff.txt" 2>&1
        prc=$?
        set -e
        cat "$S/diff.txt" >&2
        [ "$rc" = 3 ] || { echo "  expected exit 3 (one broken package), got $rc" >&2; drc=1; }
        DIGEST="$("$XTASK" gen-scale --digest "$S/bazel.ndjson")"
        BYTES_SAME=0
        if cmp -s <(sed -E 's/"stringValue":"[0-9a-f]{64}"/"stringValue":"H"/' "$S/bazel.ndjson") \
                  <(sed -E 's/"stringValue":"[0-9a-f]{64}"/"stringValue":"H"/' "$S/query/main.ndjson"); then
            BYTES_SAME=1
        fi
        STATUS=$(( drc != 0 || prc != 0 ))
        printf 'shape_check_%s\t1000\t%s\tdiffs\tstructural diff vs bazel %s (0 = identical); digest %s; byte-identical except rule hash: %s\n' \
            "$v" "$STATUS" "$v" "$DIGEST" "$BYTES_SAME" >> "$RESULTS"
        [ "$STATUS" = 0 ] || SHAPE_FAIL=1
        (cd "$S/workspace" && USE_BAZEL_VERSION="$v" "$BAZEL" --output_user_root="$OUR" --nohome_rc --nosystem_rc \
            shutdown >/dev/null 2>&1) || true
    done
fi

# ---------------------------------------------------------------------------------------------------- Bazel side
if [ "$DO_BAZEL" = 1 ]; then
    [ -d "$GEN/workspace" ] || die "--bazel needs a generated workspace (--emit workspace,...)"
    step "Bazel-side T1 bounds, main-server tax (R-3) and T1 decoding CPU, lanes $LANES, $FORMAT"
    TAX=(tax --bazel "$BAZEL" --workspace "$GEN/workspace" --output-user-root "$OUR" \
        --packages "$GEN/query/packages.txt" --shard-packages "$SHARD" --lanes "$LANES" --work "$WORK/tax" \
        --format "$FORMAT" --scale "$SCALE" --out "$RESULTS")
    if [ -x "$SINK" ]; then TAX+=(--decoder "$SINK"); else echo "perf-daemon: no $SINK: t1_decode_cpu stays PENDING" >&2; fi
    TAX_RC=0
    "${BENCH[@]}" "${TAX[@]}" || TAX_RC=$?
    if [ "$WATCHFS" = 1 ] && [ "$TAX_RC" = 0 ] && [[ ",$LANES," == *,main,* ]]; then
        step "main lane with --watchfs (INFO, §17.4)"
        "${BENCH[@]}" tax --bazel "$BAZEL" --workspace "$GEN/workspace" --output-user-root "$OUR" \
            --packages "$GEN/query/packages.txt" --shard-packages "$SHARD" --lanes main --work "$WORK/tax" \
            --format "$FORMAT" --watchfs --scale "$SCALE" --out "$RESULTS" || TAX_RC=$?
    fi
    if [ "$KEEP_BAZEL" = 0 ]; then
        (cd "$GEN/workspace" && "$BAZEL" --output_user_root="$OUR" --nohome_rc --nosystem_rc shutdown >/dev/null 2>&1) || true
        (cd "$GEN/workspace" && "$BAZEL" --output_user_root="$OUR" --output_base="$OUR/qob" --nohome_rc --nosystem_rc \
            shutdown >/dev/null 2>&1) || true
    fi
    [ "$TAX_RC" = 0 ] || die "bench tax failed (exit $TAX_RC)"
fi

# ---------------------------------------------------------------------------------------------------- daemon
if [ "$DO_DAEMON" = 1 ]; then
    DAEMON_OK=0
    if [ -n "$ENGINE" ]; then
        # The benchmark daemon's own start is not timed: ensure_cold comes from `bench ensure` (`bench measure`
        # samples `ps` every 100 ms and adds 150-250 ms under load, which a 50-150 ms start cannot carry).
        env HOME="$HOME_DIR" "$ENGINE" ensure --project "$WS" --json --deadline-ms 3000 > "$WORK/ensure.json" 2>/dev/null || true
        if grep -q '"ok":true' "$WORK/ensure.json" 2>/dev/null; then
            DAEMON_OK=1
            SOCKET="$(sed -n 's/.*"socket":"\([^"]*\)".*/\1/p' "$WORK/ensure.json")"
            PID1="$(sed -n 's/.*"pid":\([0-9]*\).*/\1/p' "$WORK/ensure.json")"
            RPC=(rpc --socket "$SOCKET" --workspace "$WS" --ndjson "$GEN/query/main.ndjson" --scale "$SCALE" --out "$RESULTS"
                --settle-s "$SETTLE_S")
            [ "$LOAD_SYNC" = 1 ] && RPC+=(--load-sync)
            "${BENCH[@]}" "${RPC[@]}" || echo "perf-daemon: bench rpc failed" >&2
            # Steady memory in a fresh process (§1.4 "index open, idle, block cache warm"): restart on the index.
            env HOME="$HOME_DIR" "$ENGINE" stop --workspace "$WS" --force >/dev/null 2>&1 || true
            if [ -n "$PID1" ]; then
                for _ in $(seq 1 100); do kill -0 "$PID1" 2>/dev/null || break; sleep 0.1; done
            fi
            env HOME="$HOME_DIR" "$ENGINE" ensure --project "$WS" --json --deadline-ms 3000 > "$WORK/ensure2.json" 2>/dev/null || true
            PID2="$(sed -n 's/.*"pid":\([0-9]*\).*/\1/p' "$WORK/ensure2.json")"
            if grep -q '"ok":true' "$WORK/ensure2.json" && [ -n "$PID2" ] && [ "$PID2" != "$PID1" ]; then
                step "daemon: steady memory in a fresh daemon on the existing index (settle $SETTLE_S s)"
                "${BENCH[@]}" steady --socket "$SOCKET" --workspace "$WS" --ndjson "$GEN/query/main.ndjson" \
                    --scale "$SCALE" --out "$RESULTS" --settle-s "$SETTLE_S" || echo "perf-daemon: bench steady failed" >&2
                if [ "$LOAD_SYNC" = 1 ] && [ "$DO_JOBS" = 1 ]; then
                    step "daemon: T3 one file, P0 waits, memory peak (re-index + T2)"
                    "${BENCH[@]}" jobs --socket "$SOCKET" --workspace "$WS" --ndjson "$GEN/query/main.ndjson" \
                        --t1-lane main --scale "$SCALE" --out "$RESULTS" || echo "perf-daemon: bench jobs failed" >&2
                fi
            else
                echo "perf-daemon: no fresh daemon for the steady step: $(head -c 300 "$WORK/ensure2.json")" >&2
            fi
            env HOME="$HOME_DIR" "$ENGINE" stop --workspace "$WS" --force >/dev/null 2>&1 || true
            # This workspace's log only (`ws/<w16>/log/daemon.log`): the HOME is shared by every scale of this --work.
            "${BENCH[@]}" daemon-log --home "$HOME_DIR" --workspace "$WS" --out "$WORK/daemon-$SCALE.log" >&2 \
                || echo "perf-daemon: daemon log not copied" >&2
            if [ "$KEEP_BAZEL" = 0 ]; then
                (cd "$WS" && "$BAZEL" --output_user_root="$OUR" shutdown >/dev/null 2>&1) || true
            fi
        else
            echo "perf-daemon: gleisdreieckd ensure did not start a daemon: $(head -c 300 "$WORK/ensure.json" 2>/dev/null)" >&2
        fi
    fi
    [ "$DAEMON_OK" = 1 ] || echo "perf-daemon: daemon metrics stay PENDING (gleisdreieckd not available yet)" >&2
fi

# ---------------------------------------------------------------------------------------------------- allocator
if [ "$ALLOC" = 1 ]; then
    step "allocator benchmark: glibc vs musl (Docker, rust:1-slim)"
    command -v docker >/dev/null || die "--alloc-bench needs docker"
    AW="$WORK/alloc"
    mkdir -p "$AW"
    cat > "$AW/alloc.rs" <<'RUST'
// Daemon-like allocation workload (WP27 musl vs glibc benchmark): per thread, build label strings, split
// NDJSON-like lines, fill and sort vectors, hash maps of strings, then drop everything; repeated.
use std::collections::HashMap;
use std::time::Instant;
fn work(seed: u64, rounds: usize) -> usize {
    let mut x = seed;
    let mut total = 0;
    for _ in 0..rounds {
        let mut map: HashMap<String, Vec<u32>> = HashMap::new();
        let mut labels = Vec::new();
        for i in 0..20_000u64 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let label = format!("//services/payments/ledger/api/v2:target_{}_{}", i, x >> 50);
            let line = format!("{{\"name\":\"{label}\",\"deps\":[\"//a:b{}\",\"//c:d{}\",\"//e:f\"]}}", x >> 60, i % 7);
            let parts: Vec<String> = line.split(',').map(str::to_owned).collect();
            total += parts.len();
            map.entry(label.clone()).or_default().extend([i as u32, (x >> 40) as u32]);
            labels.push(label);
        }
        labels.sort();
        total += labels.len() + map.len();
    }
    total
}
fn main() {
    let threads: usize = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(8);
    let rounds: usize = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(10);
    let t = Instant::now();
    let hs: Vec<_> = (0..threads).map(|n| std::thread::spawn(move || work(n as u64 + 1, rounds))).collect();
    let sum: usize = hs.into_iter().map(|h| h.join().unwrap()).sum();
    println!("{:.3} {}", t.elapsed().as_secs_f64(), sum);
}
RUST
    ARCH="$(uname -m)"; case "$ARCH" in arm64|aarch64) ARCH=aarch64 ;; *) ARCH=x86_64 ;; esac
    docker run --rm -v "$AW:/w" -w /w rust:1-slim sh -c "
        rustup target add $ARCH-unknown-linux-musl >/dev/null 2>&1 &&
        rustc -O --edition 2021 -C codegen-units=1 alloc.rs -o alloc-gnu --target $ARCH-unknown-linux-gnu &&
        rustc -O --edition 2021 -C codegen-units=1 alloc.rs -o alloc-musl --target $ARCH-unknown-linux-musl &&
        for t in 1 8; do for b in gnu musl; do best=999; for r in 1 2 3; do
            s=\$(./alloc-\$b \$t 40 | cut -d' ' -f1); best=\$(echo \"\$s \$best\" | awk '{print (\$1<\$2)?\$1:\$2}'); done;
            echo \"\$b \$t \$best\"; done; done" > "$AW/out.txt" || die "docker allocator benchmark failed"
    cat "$AW/out.txt" >&2
    while read -r libc threads secs; do
        printf 'alloc_%s_%st\t%s\t%s\ts\tdaemon-like allocation workload, %s thread(s), best of 3, Linux %s container\n' \
            "$libc" "$threads" "$SCALE" "$secs" "$threads" "$ARCH" >> "$RESULTS"
    done < "$AW/out.txt"
    for t in 1 8; do
        g="$(awk -v t=$t '$1=="gnu" && $2==t {print $3}' "$AW/out.txt")"
        m="$(awk -v t=$t '$1=="musl" && $2==t {print $3}' "$AW/out.txt")"
        printf 'alloc_musl_over_gnu_%st\t%s\t%s\tx\tmusl time / glibc time (> 1 = musl slower)\n' "$t" "$SCALE" \
            "$(awk -v m="$m" -v g="$g" 'BEGIN{printf "%.2f", m/g}')" >> "$RESULTS"
    done
fi

# ---------------------------------------------------------------------------------------------------- report
step "report ($SCALE, mode $MODE)"
REPORT_ARGS=(report --scale "$TARGETS" --mode "$MODE")
[ "$STRICT" = 1 ] && REPORT_ARGS+=(--strict)
MD="$WORK/report-$SCALE.md"
REPORT_ARGS+=(--markdown-out "$MD" "$RESULTS")
for r in ${EXTRA_RESULTS[@]+"${EXTRA_RESULTS[@]}"}; do REPORT_ARGS+=("$r"); done
set +e
"${BENCH[@]}" "${REPORT_ARGS[@]}"
RC=$?
set -e
if [ -n "$REPORT" ]; then
    {
        echo "# perf-daemon report: $SCALE ($PROFILE profile, mode $MODE)"
        echo
        echo "Generated by \`scripts/perf-daemon.sh --scale $SCALE --profile $PROFILE --mode $MODE$( [ "$DO_BAZEL" = 1 ] && echo " --bazel --lanes $LANES --format $FORMAT")$( [ "$WATCHFS" = 1 ] && echo " --watchfs")$( [ "$SHAPE" = 1 ] && echo " --shape-check")$( [ "$ALLOC" = 1 ] && echo " --alloc-bench")$( [ "$DO_DAEMON" = 1 ] && echo " --daemon")\`"
        echo "on $(date -u '+%Y-%m-%d %H:%M UTC'); machine: $(sysctl -n machdep.cpu.brand_string 2>/dev/null || uname -m)," \
             "$(sysctl -n hw.ncpu 2>/dev/null || nproc) cores, $(( $(sysctl -n hw.memsize 2>/dev/null || echo 0) / 1073741824 )) GiB RAM," \
             "$(uname -sr); Bazel $(cat "$GEN/workspace/.bazelversion" 2>/dev/null || echo 8.2.0) via $BAZEL."
        echo
        echo "Generator parameters: \`${GEN_ARGS[*]}\`; manifest:"
        echo
        echo '```json'
        cat "$GEN/manifest.json"
        echo '```'
        echo
        cat "$MD"
    } > "$REPORT"
    echo "perf-daemon: report written to $REPORT" >&2
fi
if [ "$SHAPE_FAIL" = 1 ]; then
    echo "perf-daemon: shape check FAILED (generator output differs from real Bazel)" >&2
    exit 1
fi
exit "$RC"
