//! Window status items `bazel` and `bazel-file`, view badge (docs/DESIGN.md §4.6; 13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::Invocation;

/// `EditorFocused(path)`: update the `bazel-file` window status item from `TargetIndex::targets_for_file`.
pub fn on_editor_focused(p: &mut Gleisdreieck, path: Option<&str>, ctx: &Invocation) {}
