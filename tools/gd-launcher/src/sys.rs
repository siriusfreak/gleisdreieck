//! The launcher's only `unsafe` (docs/DESIGN-v3-daemon.md §3.1): the real uid for the ownership checks.

/// The real user id of this process.
pub fn getuid() -> u32 {
    // SAFETY: getuid(2) has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}
