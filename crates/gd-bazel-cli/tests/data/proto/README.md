# WP29 fixtures: the same Bazel output as JSON and as binary protobuf

Owner: WP29 (docs/DESIGN-v3-daemon.md §12). Recorded by `record.sh` (do not edit by hand; re-run it):

| Path | What |
|---|---|
| `bazel-<v>/<ws>-<q>.{ndjson,bin}` | one query run twice by Bazel `<v>` (7.5.0, 8.2.0, 9.3.3): `--output=streamed_jsonproto` (`.ndjson`) and `--output=streamed_proto` (`.bin`); `MANIFEST.txt` has argv and exit code |
| `ws/` | fixture workspace `proto`: a Starlark rule with one attribute of every type, `select()` on scalar and list attributes, a macro (`generator_function`), genrule outputs, `package_group`, `environment_group`, non-ASCII strings |
| `record.sh` | the recorder (also writes `crates/gd-bep/tests/data/proto/`: binary + JSON BEP of single invocations) |
| `normalize.py` | host/user-name replacement for text and protobuf files (re-encodes lengths) |
| `t1-ref.sh` | Ref measurement of a full T1 in the `qob` lane, `streamed_proto` vs `streamed_jsonproto` (docs/reports/wp29-binary-decoders.md) |

Queries (`<q>`): `all` = `//...:*` with all attributes and default values (`--order_output=full`); `index` = the T1 shape
of §5.4.2 (`INDEX_ATTRS`, `--proto:default_values=false`, `--relative_locations`, `--order_output=no`: compared as sets);
`quick` = the v2.1 quick-sync shape. Workspaces (`<ws>`): `proto` (`ws/`) and `minimal` (`fixtures/ws-minimal`).
Observed: Bazel 7.5.0 prints non-ASCII BUILD strings double-encoded (Latin-1 internals), 8.2.0/9.3.3 as UTF-8 —
identically in both formats.
