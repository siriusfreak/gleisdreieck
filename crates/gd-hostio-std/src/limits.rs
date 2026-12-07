//! [`StdLimits`]: every host constant [`crate::StdHostIo`] enforces, in two presets.
//!
//! - [`StdLimits::host()`] emulates the OpenIDEA host wherever the engine can observe a difference
//!   (`docs/research/verify-process-fs.md`): 1 MiB per stream per poll, 1 MiB tail buffer, the lossless cap clamped to
//!   1 MiB…128 MiB, 8 process handles, 16 MiB file reads, 256 × 4 096-byte argv, 10 000 `find_project_files` results
//!   over at most 200 000 visited entries. `gd-cli` uses it: its e2e outputs are the plugin's.
//! - [`StdLimits::native()`] lifts those caps for the daemon (`docs/DESIGN-v3-daemon.md` §5.9: "no 8-handle / 16 MiB /
//!   10 000-result emulation"). The engine's own bounds (`gd_engine` `Limits`, WP24a-1) decide what is too large. Two
//!   memory bounds stay, because the daemon's transient budget is finite (§5.8): tail mode keeps at most 16 MiB of
//!   unread output per stream (it drops older bytes, as tail mode does by definition), and a lossless stream's reader
//!   pauses once 4 MiB are unread (backpressure on the child's pipe, the host's own lossless behaviour; no byte is lost).

/// Host-emulating per-stream poll size (`min(max_bytes, 1 MiB)`).
pub const HOST_POLL_BYTES: usize = 1 << 20;
/// Host tail mode keeps this much unread output per stream.
pub const HOST_TAIL_BYTES: usize = 1 << 20;
/// Host lossless cap range (`max-output-bytes`, clamped 1 MiB…128 MiB).
pub const HOST_LOSSLESS_MIN: u64 = 1 << 20;
/// See [`HOST_LOSSLESS_MIN`].
pub const HOST_LOSSLESS_MAX: u64 = 128 << 20;
/// Host process-handle limit (exited but unreleased handles count).
pub const HOST_MAX_HANDLES: usize = 8;
/// Host read limit for project and external files.
pub const HOST_MAX_READ_BYTES: u64 = 16 << 20;
/// Host argv limits (verify-process-fs §0).
pub const HOST_MAX_ARGS: usize = 256;
/// See [`HOST_MAX_ARGS`].
pub const HOST_MAX_ARG_BYTES: usize = 4096;
/// Entries one `find_project_files` walk visits at most (the host's `MAX_WALK` bound).
pub const HOST_MAX_WALK: usize = 200_000;

/// Native tail-mode buffer per stream (memory bound, not a host emulation).
pub const NATIVE_TAIL_BYTES: usize = 16 << 20;
/// Native lossless backpressure threshold per stream (memory bound; the host's largest `buffer-bytes`).
pub const NATIVE_LOSSLESS_BUFFER_BYTES: usize = 4 << 20;

/// Every limit [`crate::StdHostIo`] enforces (see the module docs). Fields are public so a caller can start from a
/// preset and adjust one bound (`StdLimits { max_handles: 32, ..StdLimits::native() }`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdLimits {
    /// Bytes per stream returned by one [`gd_engine::HostIo::poll`] (cut on a UTF-8 boundary).
    pub poll_bytes: usize,
    /// Tail mode (`Spawn::lossless == None`): unread bytes kept per stream; older bytes are dropped and counted.
    pub tail_bytes: usize,
    /// Lossless mode: the reader thread stops reading a stream once this many bytes are unread, which blocks the child
    /// on its pipe until a poll drains the buffer. `usize::MAX` = never pause (the old gd-cli shim).
    pub lossless_buffer_bytes: usize,
    /// Lower clamp of a spawn's lossless lifetime cap.
    pub lossless_min: u64,
    /// Upper clamp of a spawn's lossless lifetime cap.
    pub lossless_max: u64,
    /// Live (unreleased) process handles.
    pub max_handles: usize,
    /// Largest project/external/data file `read_*` returns.
    pub max_read_bytes: u64,
    /// Arguments per spawn.
    pub max_args: usize,
    /// Bytes per argument.
    pub max_arg_bytes: usize,
    /// Results of one `find_project_files` (the caller's `limit` is clamped to it).
    pub find_cap: u32,
    /// Directory entries one `find_project_files` walk visits at most.
    pub max_walk: usize,
}

impl StdLimits {
    /// The OpenIDEA host's limits (the gd-cli shim; byte-identical to the pre-v3 `tools/gd-cli/src/hostio.rs`, whose
    /// lossless cap the engine never asked outside 1 MiB…128 MiB).
    pub const fn host() -> Self {
        Self {
            poll_bytes: HOST_POLL_BYTES,
            tail_bytes: HOST_TAIL_BYTES,
            lossless_buffer_bytes: usize::MAX,
            lossless_min: HOST_LOSSLESS_MIN,
            lossless_max: HOST_LOSSLESS_MAX,
            max_handles: HOST_MAX_HANDLES,
            max_read_bytes: HOST_MAX_READ_BYTES,
            max_args: HOST_MAX_ARGS,
            max_arg_bytes: HOST_MAX_ARG_BYTES,
            find_cap: gd_engine::FIND_CAP,
            max_walk: HOST_MAX_WALK,
        }
    }

    /// The daemon's limits: host caps lifted; tail and lossless buffers bounded for memory (see the module docs).
    pub const fn native() -> Self {
        Self {
            poll_bytes: usize::MAX,
            tail_bytes: NATIVE_TAIL_BYTES,
            lossless_buffer_bytes: NATIVE_LOSSLESS_BUFFER_BYTES,
            lossless_min: 0,
            lossless_max: u64::MAX,
            max_handles: usize::MAX,
            max_read_bytes: u64::MAX,
            max_args: usize::MAX,
            max_arg_bytes: usize::MAX,
            find_cap: u32::MAX,
            max_walk: usize::MAX,
        }
    }

    /// The effective lifetime cap of a lossless spawn that asked for `requested` bytes per stream.
    pub fn lossless_cap(&self, requested: u32) -> u64 {
        u64::from(requested).clamp(self.lossless_min, self.lossless_max.max(self.lossless_min))
    }
}

impl Default for StdLimits {
    /// [`StdLimits::host()`]: the conservative preset.
    fn default() -> Self {
        Self::host()
    }
}
