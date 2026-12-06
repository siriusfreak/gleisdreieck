//! `ExecutionConfigurations` export: reads `runconfigs-<h>.json` from plugin-dir or memory, never queries bazel
//! (docs/DESIGN.md §4.4.1; 13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::PluginExecutionConfiguration;

/// Ids last returned by the export, per root.
#[derive(Debug, Clone, Default)]
pub struct Exported {}

pub fn execution_configurations(p: &mut Gleisdreieck, project_root: &str) -> Vec<PluginExecutionConfiguration> {
    Vec::new()
}
