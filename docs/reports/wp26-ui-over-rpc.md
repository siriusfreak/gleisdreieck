# WP26 — Plugin UI over RPC: acceptance report (2026-12-07)

Machine: Apple M1 Max (the reference machine, docs/DESIGN-v3-daemon.md §16.6 item 2), toolchain 1.100.0, native
measurements (wasm runs 3–5× slower, v2.1 §3.2). All criteria are of kind **CI**: MockHost + `ScriptedPeer`
(virtual clock: every IPC wait is measured exactly by the client's per-entry-point meter).

Commands:

```
source scripts/env.sh; export CARGO_TARGET_DIR=$PWD/target/wp26
CARGO_FLAGS=--offline scripts/check.sh gleisdreieck                  # policy greps, fmt, clippy native + wasm, tests
cargo test --offline --release -p gleisdreieck --lib -- --ignored --test-threads=1 perf_targets_view --nocapture
```

`check.sh gleisdreieck`: OK — 424 tests passed (9 ignored = `perf_*`), plus the memory tests.

## Acceptance

| Criterion | Test(s) | Result |
|---|---|---|
| `IndexQuery` lint extended to the UI modules (no `targets.iter()` / unpaged `packages()` outside the fallback) | `ui::targets::tests::ui_and_run_modules_read_the_index_through_the_seam` (WP26 files; remaining fallback-only reads listed with reasons) + WP25's `index_reads_go_through_the_backend` (counts went down: projectview 4→0, common 2→0, launch 3→1, targets 4→2) | PASS |
| Targets view render with a 5 M-target peer ≤ 20 ms plugin side per expansion | `perf_targets_view_expansion_at_five_million_targets` (31 expansions: dirs, sub-dirs, packages, the 100 000-target package and its "more…" page; render time minus the scripted daemon's handler time) | PASS — p50 0.31–0.39 ms, worst 1.6–6.3 ms (3 runs); 2 751 items cached |
| … only visible nodes fetched | `expansions_of_a_five_million_target_workspace_fetch_only_the_visible_nodes` (5 `tree.children` + 2 `package.targets` for 4 expansions) | PASS |
| Search: one RPC, ≤ 300 ms | `ui::search::tests::daemon::*` — 1 `target.search` per call; silent daemon: 300 ms (299.x ms measured), next search `cancel`s the previous id | PASS |
| Export served from the cache file within 2 s with a silent peer | `run::configs::tests::daemon::the_export_is_served_from_the_cache_file_with_a_silent_daemon` (0 RPCs, < 1 ms IPC wait); missing file: one `runconfigs.list` ≤ 500 ms (silent: 500 ms, then the 3 ad-hoc entries); tick refresh writes all pages | PASS |
| MCP tools return identical JSON shapes as v2.1 | `ui::mcp::tests::daemon::tools_return_the_same_json_in_both_modes` (9 calls, byte-identical JSON against a mirror daemon serving the same index); `bazel_query` via `bazel.query` (≤ 3 s, exit 9/`Busy` → v2.1 busy text, timeout → v2.1 text + `cancel`); `bazel_rdeps` | PASS |
| §6.6 Deps tab via `graph.edges`, Info via `target.info` | `daemon_details_use_target_info_and_graph_edges` | PASS |
| §6.6 "Loading…" row, tick refreshes | `late_pages_render_loading_and_the_tick_refreshes` (render 1 s, tick 0 ms wait, `refresh_view`, page served from the late reply) | PASS |
| §6.6 paged view, scope filter, "more…" nodes | `big_packages_page_with_more_nodes_expanded_in_place`, `long_child_lists_continue_page_by_page`, `scope_only_defaults_on_for_large_indexes_and_toggles`, `the_daemon_tree_matches_the_fallback_tree` | PASS |
| §6.6 test BEP via `run.bep_poll` from ticks | `daemon_runs_write_their_bep_in_the_run_directory_and_ticks_poll_it`, `the_test_tree_reads_daemon_results_with_one_poll_per_call` (passing JUnit cases only in test.xml appear; expected/actual of a failure), `daemon_suites_round_trip_through_junit_xml` | PASS |
| §6.0 IPC budgets of WP26 entry points (silent daemon) | view/detail ≤ 1 s, search ≤ 300 ms, Run Anything / run-config completion ≤ 150 ms, export ≤ 500 ms, MCP ≤ 1 s (`bazel_query` ≤ 3 s), gutter / `.bazelproject` providers / test-tree `parse` ≤ 8 ms with ≤ 1 blocking RPC, ticks (`view_tick`, `configs_tick`, `bep_poll`) 0 ms of waiting, `run-exited` ≤ 10 ms | PASS |

Fallback (in-IDE engine) behaviour is unchanged: every v2.1 test of these modules passes unmodified except the one
that called the removed `tree_items` (rewritten through `render`). The fallback view now renders through
`IndexQuery::tree_children` with a page cache: `perf_targets_view_fallback_at_the_in_ide_guard` (40 000 targets,
13 expanded nodes) — first render after an index change 99–124 ms, re-render 49–75 µs (v2.1 recomputed the whole
tree on every render). The first-render cost is `TargetIndex`'s `tree_children` (a full scan per expanded node);
an index-side package map would cut it (gd-index is not WP26's crate).

## Notes

- No Bazel and no daemon process were started (all CI criteria run against scripted peers); nothing to shut down.
- `target/wp26` is deleted after the run.

## Independent verification (2026-12-07)

Re-run on the same machine (Apple M1 Max, native): `check.sh gleisdreieck` green before the fixes (424 tests); after the
fixes the plugin is fmt-clean, clippy native + wasm32 report nothing in `plugin/`, and `cargo test -p gleisdreieck`
passes 430 tests (+6 regression tests, 9 `perf_*` ignored). The workspace-wide `cargo fmt --check` and `-D warnings` of
check.sh currently fail only in other packages' in-progress files (`gd-bazel-cli`, `gd-bazelrc`, `gd-daemon`,
`gd-sync`). `perf_targets_view_expansion_at_five_million_targets` (release, 4 runs): p50 258–397 µs, worst
1.45–1.61 ms (≤ 20 ms); fallback first render 86–91 ms, cached 46–52 µs.

Defects found and fixed (WP26 files only):
- `run/gutter.rs`: the BUILD-file gutter's wait loop spun forever when reads returned at once without data (daemon
  EOF, cancelled read, full stash): no budget was spent, so the host deadline would trap the instance. Now stops
  after 3 such reads (`a_daemon_that_closes_mid_call_does_not_spin_the_provider`).
- `run/launch/remote.rs`: `Inflight` told connections apart only by the stream offset, but ids and offsets restart
  on every connection, so after a reconnect an old request claimed the new connection's reply with the same id, or
  abandoned the new request. It now also records a tag of the connection's handshake (`conn_tag`) and abandons only on
  its own connection (`an_old_request_never_claims_or_abandons_a_new_connection_s_request_with_the_same_id`).
- `run/launch.rs`: a `run.bep_poll` still in flight when the 30 s after-exit window closed was never claimed, so its
  reply stayed in the client stash for good (a full stash stops all reads). A rerun of the same BEP file within the
  window also let the old run read the new file from its old offset into the same test tree. Polls in flight are now
  claimed after the window, and a newer run of the same file stops the old one
  (`run::launch::tests::daemon_bep::*`).
- `ui/targets.rs`: a render that left a page in flight, or got a busy/not-ready page, did not arm the root's tick, so
  with an idle tick the "Loading…" row stayed. Render now arms it, and the tick refreshes the view after a transient
  failure (`a_late_or_busy_page_arms_the_root_tick_which_refreshes_the_view`).
- `run/tests.rs`: `suites_xml` wrote a literal CR in text, which the XML parser turns from CR LF into LF; it is now
  written as `&#13;` (`daemon_suites_with_control_characters_and_crlf_round_trip`).

Still open: a resume with an identical `hello` (same daemon, session, generation and event seq) cannot be told apart
from the previous connection without a connection serial in `daemon::client::Core` (WP25 file). The export arms no tick
when its cache file is missing, so every export makes one RPC (≤ 500 ms) until some tick writes the file.
