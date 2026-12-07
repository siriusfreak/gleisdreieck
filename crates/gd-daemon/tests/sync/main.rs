//! WP24b acceptance (docs/DESIGN-v3-daemon.md §12.1 WP24b): daemon-native T2/T3, user builds through the engine
//! thread, model files across modes, against `fake-bazel` (WP27b).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod engine;
mod parity;
mod perf;
mod real;
mod support;
mod t2;
