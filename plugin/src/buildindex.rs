//! Plugin-owned package/BUILD index: quick-sync packages + `find_files` + files-changed (docs/DESIGN.md §3.3; 13a-1).
#![allow(dead_code)] // WP0 stub: removed by 13a-1

/// Per root: package dirs + BUILD file paths; partial when `find_files` hit `FIND_CAP`.
#[derive(Default)]
pub struct BuildIndex {}
