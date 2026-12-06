#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Aspect-side index construction (WP8b); the index types live in `gd-index` (§2.4.10a).

use crate::graph;
use std::collections::BTreeSet;

/// build_file: the aspect always reports `<pkg>/BUILD`; the real name (BUILD vs BUILD.bazel) comes from
/// `build_file_in(ws-rel pkg dir)` (plugin: BuildIndex; gd-cli: fs) or the query `location` already in the index.
pub fn index_from_graph(
    g: &graph::TargetGraph,
    imported: &BTreeSet<String>,
    build_file_in: &dyn Fn(&str) -> Option<String>,
) -> gd_index::TargetIndex {
    todo!()
}
