#!/usr/bin/env python3
"""WP19 spike, Bazel part (docs/reports/v3-spike.md): U-45 (single-package query latency after one BUILD edit at
R1M) and the U-44 method (per-command tax on the main server after a full load; R-3 of review-v3-scale.md),
on the synthetic 1 M workspace (gen.py: 50 000 packages x 20 targets, no globs, no source files).

    python3 -I bazel-spike.py <ws1m copy> <output_user_root> > result.json

Uses a private --output_user_root; shuts every server down at the end (the caller deletes the root).
"""
import json, os, subprocess, sys, time

WS, OUR = sys.argv[1], sys.argv[2]
BAZEL = os.environ.get("BAZEL", "/opt/homebrew/bin/bazel")
PKG = "pkgs/g123/p12345"
OTHER = "pkgs/g321/p32109"
SMALL = "//pkgs/g000/p00001"
res = {"ws": WS, "bazel": BAZEL}


def bz(args, startup=(), check=True):
    cmd = [BAZEL, f"--output_user_root={OUR}", *startup, *args]
    t = time.perf_counter()
    p = subprocess.run(cmd, cwd=WS, capture_output=True, text=True)
    dt = round(time.perf_counter() - t, 3)
    if check and p.returncode != 0:
        sys.stderr.write(f"FAILED {cmd}: {p.stderr[-2000:]}\n")
    return dt, p


def times(n, args, startup=()):
    return [bz(args, startup)[0] for _ in range(n)]


def heap(startup=()):
    _, p = bz(["info", "used-heap-size-after-gc", "used-heap-size"], startup)
    return p.stdout.strip().replace("\n", "; ")


edit_no = 0


def edit(pkg, kind):
    """kind = comment (content hash changes, same targets) | target (adds a target)."""
    global edit_no
    edit_no += 1
    path = os.path.join(WS, pkg, "BUILD.bazel")
    with open(path, "a") as f:
        if kind == "comment":
            f.write(f"# spike edit {edit_no}\n")
        else:
            f.write(f'lib(name="spike_{edit_no}", srcs=[], deps=[], tags=["x"])\n')


def u45(label, startup=(), extra=()):
    """One BUILD edit, then the one-package query of the edited package (3x, alternating edit kinds), plus the same
    query of an unedited package right after an edit elsewhere."""
    rows = []
    for kind in ["comment", "target", "comment"]:
        edit(PKG, kind)
        dt, p = bz(["query", f"//{PKG}:all", "--output=label", *extra], startup)
        rows.append({"edit": kind, "edited_pkg_query_s": dt, "lines": len(p.stdout.splitlines())})
        edit(PKG, "comment")
        dt2, _ = bz(["query", f"//{OTHER}:all", "--output=label", *extra], startup)
        rows[-1]["other_pkg_query_after_edit_s"] = dt2
    nochange = times(3, ["query", f"//{PKG}:all", "--output=label", *extra], startup)
    res[label] = {"rows": rows, "no_edit_query_s": nochange}


# --- main output base, default flags (what `queryServer = main`, the §16.6 default, means) -----------------------
res["release"] = bz(["info", "release"])[1].stdout.strip()
res["main_cold_start_info_s"] = bz(["info", "release"])[0]
res["R1_one_pkg_query_before_load_s"] = times(5, ["query", f"{SMALL}:all", "--output=label"])
res["info_before_load_s"] = times(3, ["info", "release"])
res["build_nobuild_before_load_s"] = times(3, ["build", "--nobuild", f"{SMALL}:t0"])
res["heap_before_load"] = heap()
dt, p = bz(["query", "kind(rule, //pkgs/...)", "--output=label_kind", "--order_output=no"])
res["R2_full_load_s"] = dt
res["R2_full_load_lines"] = len(p.stdout.splitlines())
res["heap_after_load"] = heap()
res["R3_one_pkg_query_after_load_s"] = times(5, ["query", f"{SMALL}:all", "--output=label"])
res["info_after_load_s"] = times(3, ["info", "release"])
res["build_nobuild_after_load_s"] = times(3, ["build", "--nobuild", f"{SMALL}:t0"])
u45("U45_main")
# `--watchfs` (FSEvents on macOS): one warm-up invocation, then the same edits.
times(2, ["query", f"{SMALL}:all", "--output=label", "--watchfs"])
res["R3_watchfs_one_pkg_query_after_load_s"] = times(5, ["query", f"{SMALL}:all", "--output=label", "--watchfs"])
u45("U45_main_watchfs", extra=("--watchfs",))
res["heap_end_main"] = heap()
bz(["shutdown"])

# --- separate query output base (`qob`, opt-in) with the §5.3.6 flags ---------------------------------------------
QOB = ("--output_base=" + os.path.join(OUR, "qob"),)
QF = ("--notrack_incremental_state", "--nokeep_state_after_build")
res["qob_cold_start_info_s"] = bz(["info", "release"], QOB)[0]
dt, p = bz(["query", "kind(rule, //pkgs/...)", "--output=label_kind", "--order_output=no", *QF], QOB)
res["qob_full_load_s"] = dt
res["qob_heap_after_load"] = heap(QOB)
res["qob_one_pkg_query_after_load_s"] = times(5, ["query", f"{SMALL}:all", "--output=label", *QF], QOB)
u45("U45_qob", startup=QOB, extra=QF)
bz(["shutdown"], QOB)
print(json.dumps(res, indent=1))
