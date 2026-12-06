//! Run Anything `bazel …` (timer path and fallback behind [`RA_VIA_TIMER`]) and run-configuration argument completion
//! (docs/DESIGN.md §4.4.6, §4.4.7; 13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::{Invocation, RunAnythingItem, RunConfigurationCompletionItem};

/// `true`: `run()` schedules `gd.ra` and starts the run from the timer event [U-2]; `false`: notification-action
/// fallback.
pub const RA_VIA_TIMER: bool = true;

pub fn suggest(p: &mut Gleisdreieck, project: &str, prefix: &str, text: &str) -> Vec<RunAnythingItem> {
    Vec::new()
}

pub fn run(p: &mut Gleisdreieck, project: &str, prefix: &str, line: &str) -> bool {
    false
}

/// `Timer("gd.ra")`.
pub fn on_timer(p: &mut Gleisdreieck, ctx: &Invocation) {}

pub fn complete(
    p: &mut Gleisdreieck,
    project: &str,
    config: &str,
    field: &str,
    text: &str,
    caret: u32,
) -> Vec<RunConfigurationCompletionItem> {
    Vec::new()
}
