//! `gd-hostio-std` (WP24a-2, docs/DESIGN-v3-daemon.md §5.9, §10.1): [`StdHostIo`], the native `std` implementation of
//! [`gd_engine::HostIo`], shared by `tools/gd-cli` (with [`StdLimits::host()`]) and the daemon's `DaemonHostIo` (with
//! [`StdLimits::native()`]). Moved from `tools/gd-cli/src/hostio.rs`; behaviour under `StdLimits::host()` is unchanged.
//!
//! `std::process` children with one reader thread per pipe feeding the buffers that [`gd_engine::HostIo::poll`]
//! drains, `std::fs` for project, external and data files, and a JSON file for plugin storage.
//!
//! It models the OpenIDEA host where the engine can observe a difference (verify-process-fs.md): capability checks
//! (`process:<program>`, `project.write`, `fs.read:<path>` grants; the data dir is always readable), per-stream poll
//! size on UTF-8 boundaries, tail mode keeping only the last unread bytes per stream, the lossless output cap (the
//! child is killed and later polls fail), the handle limit (exited but unreleased handles count), the exit delivered
//! only after both pipes are drained, kill = SIGKILL to the child's process group (the Bazel server is not in that
//! group and survives, U-6), the file-read limit, flat data-dir names and the result cap of `find_project_files`. The
//! numbers come from [`StdLimits`].
//!
//! For the daemon: [`StdHostIo::set_wake`] (reader threads wake the engine thread), [`StdHostIo::interrupt_group`]
//! (SIGINT to the process group; SIGKILL after [`INTERRUPT_GRACE`] if the handle is released before the child exits,
//! §5.3.4), [`StdHostIo::buffered_bytes`] (memory held per handle), lossless backpressure
//! ([`StdLimits::lossless_buffer_bytes`]). `StdHostIo` is `Send`. `StdHostIo` keeps the default
//! `HostIo::interrupt` (= `kill`); the daemon's `DaemonHostIo` maps `interrupt` to `interrupt_group`.
//!
//! Optional recording ([`StdHostIo::set_recording`]): every process run is kept with timestamped output events, its
//! exit, the files it produced (`--build_event_json_file`, `--script_path`), and every external file the engine read
//! afterwards — the raw material of `gd-cli record` (stage-2 FakeIo transcripts, docs/DESIGN.md §6.7).

#[cfg(target_family = "wasm")]
compile_error!("native only");

mod fs;
mod host;
mod limits;
mod pipe;

#[cfg(test)]
mod tests;

pub use fs::{glob_match, write_atomic};
pub use host::{EnvMode, ExternalRead, INTERRUPT_GRACE, OUTPUT_FLAGS, RecordedRun, StdHostIo, flag_value, wall_ms};
pub use limits::{
    HOST_LOSSLESS_MAX, HOST_LOSSLESS_MIN, HOST_MAX_ARG_BYTES, HOST_MAX_ARGS, HOST_MAX_HANDLES, HOST_MAX_READ_BYTES,
    HOST_MAX_WALK, HOST_POLL_BYTES, HOST_TAIL_BYTES, NATIVE_LOSSLESS_BUFFER_BYTES, NATIVE_TAIL_BYTES, StdLimits,
};
pub use pipe::{OutputEvent, Wake, incomplete_tail};

/// Pre-v3 names of the host constants (`tools/gd-cli/src/hostio.rs`).
pub const POLL_BYTES: usize = HOST_POLL_BYTES;
/// See [`POLL_BYTES`].
pub const TAIL_BYTES: usize = HOST_TAIL_BYTES;
/// See [`POLL_BYTES`].
pub const MAX_HANDLES: usize = HOST_MAX_HANDLES;
/// See [`POLL_BYTES`].
pub const MAX_READ_BYTES: u64 = HOST_MAX_READ_BYTES;
