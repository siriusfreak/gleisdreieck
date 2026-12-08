//! The only `unsafe` of the daemon (§5.1): `spawn_detached` (setsid + fd hygiene), uid, peer uid, signals, umask,
//! statfs, process start time, thread QoS, returning the allocator's reusable pages (`pages`). Owner: WP22.
//! Everything is re-exported with safe signatures.

#[cfg(unix)]
pub mod unix;

#[cfg(unix)]
pub use unix::*;

pub mod pages;
