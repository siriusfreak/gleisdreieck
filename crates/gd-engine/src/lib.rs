//! Host-agnostic orchestration (docs/DESIGN.md §2.4.13). **All** side effects go through [`HostIo`]; the engine
//! returns [`Effect`]s for UI. The plugin implements `HostIo` with the SDK (§3.4); `tools/gd-cli` implements it with
//! `std`.
//!
//! This file (module declarations and re-exports) belongs to the integrator. WP11a owns `hostio.rs`, `api.rs`,
//! `engine.rs`, `persist.rs`, `fake.rs` (job runner, queue, persistence, recovery); WP11b owns `sync/**`; WP11c owns
//! `build.rs`, `changes.rs`, `runconfigs.rs`, `model_write.rs`. WP0 stubs carry a module-level allow line that the
//! owning WP removes.

mod api;
mod build;
mod changes;
mod engine;
mod go;
mod hostio;
mod limits;
mod model_write;
mod runconfigs;
mod sync;

pub mod persist;

#[cfg(feature = "fake")]
pub mod fake;

pub use api::{
    DiagSet, Effect, FileDiags, JobId, JobKind, Level, ProjectState, Request, Settings, SyncStatus, Tick, UiAction,
};
pub use engine::Engine;
pub use hostio::{Chunk, Exit, FIND_CAP, HostIo, IoError, ProcId, Spawn};
pub use limits::{Guard, Limits, TooLarge};
pub use model_write::{GoPlan, GoPlanError, JarCount, edited_model_files, jars_on_disk, stale_model_files};

// Re-exported for `tools/gd-cli` (which depends on gd-engine only).
pub use {gd_bazel_cli, gd_bep, gd_core, gd_index, gd_label, gd_model_writers, gd_projectview, gd_runtest, gd_sync};
