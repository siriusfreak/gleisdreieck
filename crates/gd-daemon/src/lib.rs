//! `gleisdreieckd` — the per-workspace daemon (docs/DESIGN-v3-daemon.md §3, §5). One daemon per canonical Bazel
//! workspace; std threads and channels only (D20); Bazel is the only program it runs besides a fixed read-only `git`
//! argv set (§8.3).
//!
//! This file (module declarations) belongs to the integrator (WP19); each package owns its modules (§5.1):
//! WP22 `config`, `sys`, `server`, `lifecycle`, `security`, `query` (skeleton); WP22b `lanes`; WP23 `index`;
//! WP24b `engine_thread`, `hostio`, `sync`, `runs`; WP21/WP23 the `query::handlers` bodies.
//! `unsafe` is allowed only in `sys` (§10.1).

#![deny(unsafe_code)]

#[cfg(target_family = "wasm")]
compile_error!("native only");

pub mod config;
pub mod engine_thread;
pub mod go_shim;
pub mod hostio;
pub mod index;
pub mod lanes;
pub mod lifecycle;
pub mod query;
pub mod runs;
pub mod security;
pub mod server;
pub mod sync;
#[allow(unsafe_code)]
pub mod sys;
