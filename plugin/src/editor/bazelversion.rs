//! `.bazelversion` editor features (docs/DESIGN.md §4.9; 13a-2).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13a-2

use crate::state::Gleisdreieck;
use openidea_plugin::providers::{CompletionItem, Document};
use openidea_plugin::syntax;
use openidea_plugin::{Diagnostic, Position};

pub fn highlights(p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Token> {
    Vec::new()
}

pub fn completion(p: &mut Gleisdreieck, doc: &Document, at: Position, trigger: Option<&str>) -> Vec<CompletionItem> {
    Vec::new()
}

pub fn diagnostics(p: &mut Gleisdreieck, doc: &Document) -> Vec<Diagnostic> {
    Vec::new()
}
