//! Starlark functions behind the trait delegations: syntax, providers, hover, diagnostics, semantic tokens, language
//! features, rename, injections, indexer (docs/DESIGN.md §4.7; 13a-1).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13a-1

use crate::state::Gleisdreieck;
use openidea_plugin::hover::Hover;
use openidea_plugin::indexing::{self, Edges};
use openidea_plugin::language_features::{DocumentLink, Highlight, Injection, SignatureHelp};
use openidea_plugin::providers::{CodeAction, CompletionItem, Document, PrepareRename};
use openidea_plugin::semantic_tokens::SemanticToken;
use openidea_plugin::syntax;
use openidea_plugin::{Diagnostic, Error, Location, Position, Range, TextEdit};

pub fn highlights(p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Token> {
    Vec::new()
}

pub fn outline(p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Symbol> {
    Vec::new()
}

pub fn folding(p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Fold> {
    Vec::new()
}

pub fn completion(p: &mut Gleisdreieck, doc: &Document, at: Position, trigger: Option<&str>) -> Vec<CompletionItem> {
    Vec::new()
}

pub fn code_actions(p: &mut Gleisdreieck, doc: &Document, selection: Range) -> Vec<CodeAction> {
    Vec::new()
}

pub fn resolve_code_action(p: &mut Gleisdreieck, doc: &Document, action: CodeAction) -> Result<CodeAction, Error> {
    Ok(action)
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

pub fn semantic_tokens(p: &mut Gleisdreieck, doc: &Document) -> Vec<SemanticToken> {
    Vec::new()
}

pub fn signature_help(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<SignatureHelp> {
    None
}

pub fn document_highlights(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Highlight> {
    Vec::new()
}

pub fn document_links(p: &mut Gleisdreieck, doc: &Document) -> Vec<DocumentLink> {
    Vec::new()
}

pub fn selection_ranges(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Range> {
    Vec::new()
}

pub fn prepare_rename(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<PrepareRename> {
    None
}

pub fn rename(
    p: &mut Gleisdreieck,
    doc: &Document,
    at: Position,
    new_name: &str,
) -> Result<Vec<(String, Vec<TextEdit>)>, Error> {
    Ok(Vec::new())
}

pub fn injections(p: &mut Gleisdreieck, doc: &Document) -> Vec<Injection> {
    Vec::new()
}

pub fn index(p: &mut Gleisdreieck, doc: &indexing::Document) -> Edges {
    Edges::default()
}
