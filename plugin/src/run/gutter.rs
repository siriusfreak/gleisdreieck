//! `gutter_actions` for `starlark` (BUILD targets) and source languages, and the `gutter` command
//! (docs/DESIGN.md §4.5; 13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::language_features::GutterAction;
use openidea_plugin::providers::Document;

pub fn actions(p: &mut Gleisdreieck, doc: &Document) -> Vec<GutterAction> {
    Vec::new()
}
