//! `SdkWorld`: `impl gd_starlark_sema::World` over the BUILD index, the parsed-file cache and the target index; documents
//! which questions are answered from caches (and return "unknown" on a miss) vs. the host (docs/DESIGN.md §3.1; 13a-1).
#![allow(dead_code)] // WP0 stub: removed by 13a-1

/// Parsed BUILD/.bzl files of other documents (LRU 256, invalidated by files-changed).
#[derive(Default)]
pub struct WorldCache {}
