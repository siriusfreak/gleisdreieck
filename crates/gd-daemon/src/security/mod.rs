//! Path/label/pattern validation, Bazel argv policy, directory hardening (docs/DESIGN-v3-daemon.md §8.2–§8.4).
//! Owner: WP22. These checks are defence in depth against confused settings and buggy clients; the security
//! boundary is the private run directory, the 0600 socket and the peer-uid check (§8.1).

pub mod argv;
pub mod dirs;
pub mod validate;
