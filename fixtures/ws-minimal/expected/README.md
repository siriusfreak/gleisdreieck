# e2e goldens of `ws-minimal` (WP12b, DESIGN.md §6.5)

Compared by `scripts/e2e.sh` (`gd-cli` + real Bazel 8.2.0 on a scratch copy of this workspace; recorded on macOS
arm64, so configuration directories read `darwin_arm64-fastbuild`). Regenerate with `scripts/e2e.sh --update
minimal` and review the diff.

| Directory | Scenario |
|---|---|
| `outputBase/`, `query/` | `gd-cli sync --info-source <s>`: first open (quick + full sync). `effects.jsonl` (engine log lines, statuses without progress counters), `index.json`, `runconfigs.json`, `snapshot.json` (`created_ms` zeroed), `meta.json` (timestamps zeroed), `aspect.txt` (`<path> <bytes> <fnv1a64>` of every file the sync wrote below `.bazelbsp/`), `files/<rel>.golden` (other generated files; the suffix keeps this tree free of BUILD files and real model files) |
| `build/` | `gd-cli build` of the deliberately broken targets on the synced state: `diagnostics.txt` (`path:line:col: severity: message`), `effects.jsonl` |
| `testparse/` | `gd-cli testparse` of every recorded 8.2.0 test transcript (`fixtures/recorded/bazel-8.2.0/ws-minimal/transcripts/*-test.json`) |
