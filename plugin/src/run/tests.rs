//! `TestResults`: one `TestStreamParser` per config id, `select_tests`, BEP test.xml map (docs/DESIGN.md §4.4.4; 13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::PluginTestEvent;

/// (config id, label, shard, run) → absolute test.xml from the run's BEP.
#[derive(Debug, Clone, Default)]
pub struct XmlMap {}

pub fn parse(p: &mut Gleisdreieck, config: &str, chunk: &str) -> Vec<PluginTestEvent> {
    Vec::new()
}

pub fn select_tests(p: &mut Gleisdreieck, config: &str, tests: &[Vec<String>]) -> Option<Vec<String>> {
    None
}
