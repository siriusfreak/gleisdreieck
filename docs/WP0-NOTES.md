# WP0 notes for the architect (iface-v1 candidate)

State: every crate and file WP0 owns per DESIGN.md §5.1 exists; `scripts/check.sh --all` is green; `scripts/build-plugin.sh`
produces `plugin/dist/plugin.wasm` (a WASI-P2 component exporting all 17 interfaces of §3.12, 0.33 MiB). The tag
`iface-v1` has **not** been created; the integrator tags the tree.

## Minimal fixes where the design did not compile or was silent

1. **Cargo 1.100 lints (`cargo::…`).** Cargo now warns by default about unused dependencies and about packages that do
   not inherit `[workspace.lints]`.
   - `[workspace.lints.cargo] unused_dependencies = "allow"` in the root `Cargo.toml`: WP0 declares the final
     `[dependencies]` up front (so `Cargo.lock` is final) and the stubs do not use them yet. **Flip back to `"warn"`**
     once the stubs are gone.
   - `tools/gd-cli` and `tools/xtask` (which deliberately do not inherit the panic lints, §2.2) get
     `[lints.cargo] missing_lints_inheritance = "allow"` and `unused_dependencies = "allow"`.
2. **Allow lines in shared crates.** §5.1 puts the stub allow line at the top of each `lib.rs`, but `lib.rs` of
   `gd-sync`, `gd-engine` and the plugin crate belongs to the integrator/13c while the modules belong to several packages.
   There the allow line is the first line of **each module file** instead, so every sub-package removes its own:
   `#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP`.
3. **Plugin stubs return empty results, not `todo!()`.** A panic aborts the instance and kills every Bazel child (D12),
   and 13c's week-1 walking skeleton must load. Plugin stub functions return `Vec::new()` / `None` / `Ok(action)` /
   `Err(Error::NotFound("… not implemented yet"))`; their allow line is `#![allow(unused_variables, dead_code)]`.
   `state.rs` carries `#[allow(dead_code)]` on the frozen structs (fields are read by 13a/13b/13c later).
4. **Normative signatures that trip clippy on a stub body**:
   - `gd_bep::diagnostics::dedup(d: &mut Vec<BuildDiag>)`: `#[allow(clippy::ptr_arg)]` (the real body removes elements).
   - `gd_bazel_cli::sync_build` has 8 parameters: `#[allow(clippy::too_many_arguments)]`.
   - Functions returning `impl Iterator` (`Builtins::all`, `flags::for_command`) cannot have a bare `todo!()` body
     (`!` is not an iterator); the stubs return `std::iter::from_fn(|| -> Option<…> { todo!() })`.
5. **`rustfmt.toml`** (new root file, WP0-owned): `max_width = 120`, `use_small_heuristics = "Max"`, matching the
   width of the design's signatures. `cargo fmt --check` is part of check.sh.
6. **`gd-engine` file split** (lib.rs = integrator: module declarations + re-exports):
   WP11a owns `hostio.rs` (`ProcId`, `Spawn`, `Exit`, `Chunk`, `IoError`, `HostIo`, `FIND_CAP`), `api.rs` (`Settings`,
   `JobId`, `JobKind`, `Request`, `Level`, `UiAction`, `DiagSet`, `FileDiags`, `Effect`, `Tick`, `ProjectState`,
   `SyncStatus`), `engine.rs` (`Engine`), `persist.rs`, `fake.rs`; WP11b owns `sync/**`; WP11c owns `build.rs`,
   `changes.rs`, `runconfigs.rs`, `model_write.rs` (empty modules today). All public items are re-exported at the crate
   root exactly as in §2.4.13. `lib.rs` also re-exports the dependency crates (`gd_engine::gd_bazel_cli`, …) because
   §2.3 says `tools/gd-cli` depends on "gd-engine (+ all it re-exports)".
   `gd-engine` has a self dev-dependency `gd-engine = { path = ".", features = ["fake"] }` so its own tests see `fake`.
7. **`gd-sync` file split**: one file per module of §2.4.10 (`aspect.rs`, `rulesets.rs` = WP8a; `info.rs`, `reduce.rs`,
   `paths.rs`, `graph.rs`, `scope.rs`, `snapshot.rs`, `index_from_graph.rs` = WP8b; `model.rs` = WP8c). The function
   `index_from_graph` lives in the private module `index_from_graph` and is re-exported at the crate root.
8. **xtask subcommand contract**: every subcommand file exposes `pub fn run(root: &Path, args: &[String]) ->
   Result<(), String>` (`root` = repository root, overridable with `GD_ROOT`). `gen_builtins.rs`, `gen_flags.rs`,
   `gen_pv_docs.rs` are placeholders returning "not implemented yet (WPn)". WP3 can reuse the SHA-256 of
   `check_third_party.rs` (`crate::check_third_party::{sha256, hex}`) instead of adding a hash crate.
   `xtask` also depends on `regex-lite` (WP5's `gen-flags` extracts `@Option` annotations with a regex).
9. **Extra dev-dependencies** declared now so the lock stays final: `serde_json` for `gd-label`, `gd-index`,
   `gd-projectview` (serde round-trip tests), `quick-xml` for `gd-model-writers` (WP9 parses its XML back), `toml` and
   `gd-engine/fake` for the plugin.

## Choices the design left open (now part of iface-v1 unless the architect objects)

- **gd-core semantics** (fully implemented, 18 tests): `TextRange::new` swaps inverted bounds. `LineIndex`: lines end
  after `\n`; `from_pos16` clamps a column past the content to the content end (before `\n`/`\r\n`), rounds a column inside
  a surrogate pair down; `to_pos16` rounds an offset down to a char boundary. `BazelVersion`: missing minor/patch = 0
  (`"7.4"` → 7.4.0), suffix stored without a leading `-`, `Ord` puts a pre-release before its release
  (`9.0.0rc2 < 9.0.0`), `at_least` ignores the suffix, `Display` prints `9.0.0-rc2` (round-trips). `paths::normalize` of
  an empty relative result is `"."`. `split_shell_words` follows POSIX quoting (single quotes literal; in double quotes
  only `\" \\ \$ \`` and backslash-newline are escapes); errors on unterminated quotes and a trailing backslash.
  `golden::assert_golden` resolves paths against `CARGO_MANIFEST_DIR` (cargo sets it for test processes); it uses
  `std::fs` and panics — a documented test-helper exception to the logic-crate policy.
- **Public items added** (allowed by §0.4): `gd_core`: `TextRange::{empty, is_empty, contains_range, as_usize}`,
  `Diag::new`, `BazelVersion::new` + `Display`, `MemVfs::{add_dir, remove}`, `Lcg::below`, `Default` for the editor result
  types, serde on `Pos16`/`Edit`/`Fix`/`Diag`. `gd_starlark_syntax`: `lexer::Op`, `ast::{DictEntry, CompClause, UnaryOp,
  BinOp}` and the fields of every expression struct. `gd_sync::info`: all sub-structs field by field from IA
  `ide_info.proto` @7a2dc9bd (incl. `JavaProvider`, `ScalaTargetInfo`, `PyIdeInfo`, `ExecutableInfo`, `TestInfo`,
  `Protobuf*`, `dependency_type` constants) and extra `TargetIdeInfo` fields `features`, `workspace_name`,
  `scala_target_info`, `py_ide_info`, `c_toolchain_ide_info`. `gd_sync::reduce`: `DepKind`, `DepSummary`, `JarSummary`,
  `JvmSummary`, `PySummary`, `GoSummary` and the `InfoSummary` fields (srcs are `paths::Place`, which therefore derives
  serde). `graph::TargetGraph::is_empty`, `snapshot::SNAPSHOT_VERSION`. `Display` for `LabelError`, `CliError`,
  `IoError`. Plugin: `lang::*` ids, `events::{WARM_TIMER, RA_TIMER, TICK_TIMER_PREFIX, adopt_invoking}`,
  `commands::{Owner, owner}`.
- **`ProjectView: Default`** is implemented (not derived) with the hirschgarten-sync.md §4.3 defaults
  (`import_depth = -1`, `target_shard_size = 1000`, rest off/empty); `gd_engine::Settings: Default` has the §3.9 values.
- **`gd_builtins::AVAILABLE_VERSIONS`** is filled with the 17 shipped versions (7.5.0 … 10.0.0, from
  `HG/intellij.bazel.core/resources/bazelSignatures/builtins/`). `gd_bazelrc::rc::COMMANDS` is `&[]` until WP5.
- **Adoption hook**: both frozen routers call `events::adopt_invoking(p, ctx)` (13c) before dispatching (§3.4 "on any
  command/event invoked from root r's window"). 13b's view/detail/search handlers should call it as well.
- **Editor dispatch**: `editor/mod.rs` (13a-1) holds the per-language `match` for every editor trait method and calls the
  per-language files; the signatures of `projectview.rs`, `bazelrc.rs`, `bazelversion.rs`, `format.rs` (13a-2) are fixed
  by that dispatch. Adding a kind for a 13a-2 language needs a coordinated edit of `editor/mod.rs`.
- **Settings schema**: §3.9 fixes keys, types, enums and defaults; WP0 wrote titles/descriptions and
  `maxRunConfigurations` `minimum: 10, maximum: 990` (from "integer (10–990)").
- **check-third-party** (`tools/xtask/src/check_third_party.rs`, module doc has the full rules): a `PROVENANCE.md`
  governs its directory tree; hash entries are rows of a table whose header has a `File`/`Path` column and a `SHA-256`
  column (hash of the file as committed, i.e. after patches), or `sha256sum` lines. Errors: missing listed file, hash
  mismatch, malformed hash. Unlisted files / directories without `PROVENANCE.md` are **warnings** (errors with
  `--strict`) so a package mid-copy does not break everyone's check; `LICENSE*`, `NOTICE*`, `README*`, `PATCHES.md`,
  `PROVENANCE.md`, `.gitkeep` are exempt. WP0.5's `third_party/intellij-aspect/PROVENANCE.md` already verifies (39 files,
  0 warnings).

## Open issues

1. `plugin/plugin.toml` (verbatim §3.8) references files that do not exist yet: `languages/*.toml`, `icons/*.svg`,
   `web/run-config.html`, `templates/*`, `mcp/*.schema.json`, `skills/bazel/SKILL.md` (13a/13b) and the shipped
   `plugin/LICENSE`/`plugin/NOTICE` copies (13c). The package is not installable until they land.
2. ~~NOTICE item 2 points at `third_party/intellij-aspect/common/third_party/LICENSE.protobuf`, which WP0.5 has not added
   yet.~~ Resolved: the file exists and is hash-listed in `third_party/intellij-aspect/PROVENANCE.md` (WP0 verifier).
3. `[workspace.lints.cargo] unused_dependencies = "allow"` must be flipped back to `"warn"` after the stubs are gone.
4. ~~`Engine::new()` is a `todo!()` stub.~~ Resolved: it returns `Self::default()` (WP0 verifier).
5. `scripts/perf.sh` passes `--nocapture` (so `perf_*` tests can print their measured value as §5.0 asks).
6. ~~**Before tagging `iface-v1`**: WP0.5 triggered the §5.1a exit rule (U-21 false, `fixtures/recorded/VERIFICATION.md`).
   The stubs still carry the aquery route as written in DESIGN.md (`gd_bazel_cli::{sync_aquery, aquery_out}`,
   `infoSource` value `aquery` in `plugin/settings.schema.json`, `graph::Roots::Query`). The architect updates
   DESIGN.md first; WP0 then removes those items so the tag does not freeze an out-of-scope interface.~~
   Resolved (architect, 2026-12-06, DESIGN.md v2.1 "WP0.5 exit rule applied"): DESIGN.md and the stubs no longer carry
   `sync_aquery`, `aquery_out`, `Roots::Query` or the `aquery` value of `infoSource` (schema, `gd-cli` doc, Cargo
   description, `HostIo` doc). `Cmd::Aquery` and `aquery_cpp_compile` stay (A24, Later). Also from the WP0.5 verdicts:
   new `BazelStatus::LockHeld` (exit 9, U-23) in DESIGN.md §2.4.8 and the stub. Nothing blocks the `iface-v1` tag
   from this side.
