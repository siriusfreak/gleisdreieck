//! `.bazelproject` editor features (docs/DESIGN.md §4.9; 13a-2).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13a-2

use crate::state::Gleisdreieck;
use openidea_plugin::hover::Hover;
use openidea_plugin::language_features::DocumentLink;
use openidea_plugin::providers::{CodeAction, CompletionItem, Document};
use openidea_plugin::syntax;
use openidea_plugin::{Diagnostic, Location, Position, Range};

pub fn highlights(p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Token> {
    Vec::new()
}

pub fn outline(p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Symbol> {
    Vec::new()
}

pub fn completion(p: &mut Gleisdreieck, doc: &Document, at: Position, trigger: Option<&str>) -> Vec<CompletionItem> {
    Vec::new()
}

pub fn code_actions(p: &mut Gleisdreieck, doc: &Document, selection: Range) -> Vec<CodeAction> {
    Vec::new()
}

pub fn definition(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Location> {
    Vec::new()
}

pub fn hover(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<Hover> {
    None
}

pub fn diagnostics(p: &mut Gleisdreieck, doc: &Document) -> Vec<Diagnostic> {
    Vec::new()
}

pub fn document_links(p: &mut Gleisdreieck, doc: &Document) -> Vec<DocumentLink> {
    Vec::new()
}
