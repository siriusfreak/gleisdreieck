//! (path, version) → `Rc<(text, Parse, Analysis, LineIndex, highlights)>`, LRU 64 (docs/DESIGN.md §3.1, §3.3; 13a-1).
#![allow(dead_code)] // WP0 stub: removed by 13a-1

/// Parsed open documents.
#[derive(Default)]
pub struct DocCache {}
