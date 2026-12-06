//! Editor features: per-language dispatch of the SDK editor traits, `on_files_changed`, editor commands
//! (docs/DESIGN.md §3.1). Owned by 13a-1; the per-language files `projectview.rs`, `bazelrc.rs`, `bazelversion.rs`,
//! `format.rs` belong to 13a-2. Every function returns an empty result for languages it does not serve.
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13a-1

pub mod bazelrc;
pub mod bazelversion;
pub mod format;
pub mod projectview;
pub mod starlark;

use crate::lang::{BAZELPROJECT, BAZELRC, BAZELVERSION, STARLARK};
use crate::state::Gleisdreieck;
use openidea_plugin::hover::Hover;
use openidea_plugin::indexing::{self, Edges};
use openidea_plugin::language_features::{DocumentLink, Highlight, Injection, SignatureHelp};
use openidea_plugin::providers::{CodeAction, CompletionItem, Document, PrepareRename};
use openidea_plugin::semantic_tokens::SemanticToken;
use openidea_plugin::syntax;
use openidea_plugin::{Diagnostic, Error, FilesChanged, Invocation, Location, Position, Range, TextEdit};

// ---------------------------------------------------------------- syntax provider

pub fn highlights(p: &mut Gleisdreieck, language: &str, text: &str) -> Vec<syntax::Token> {
    match language {
        STARLARK => starlark::highlights(p, text),
        BAZELPROJECT => projectview::highlights(p, text),
        BAZELRC => bazelrc::highlights(p, text),
        BAZELVERSION => bazelversion::highlights(p, text),
        _ => Vec::new(),
    }
}

pub fn outline(p: &mut Gleisdreieck, language: &str, text: &str) -> Vec<syntax::Symbol> {
    match language {
        STARLARK => starlark::outline(p, text),
        BAZELPROJECT => projectview::outline(p, text),
        _ => Vec::new(),
    }
}

pub fn folding(p: &mut Gleisdreieck, language: &str, text: &str) -> Vec<syntax::Fold> {
    match language {
        STARLARK => starlark::folding(p, text),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- providers

pub fn completion(p: &mut Gleisdreieck, doc: &Document, at: Position, trigger: Option<&str>) -> Vec<CompletionItem> {
    match doc.language.as_str() {
        STARLARK => starlark::completion(p, doc, at, trigger),
        BAZELPROJECT => projectview::completion(p, doc, at, trigger),
        BAZELRC => bazelrc::completion(p, doc, at, trigger),
        BAZELVERSION => bazelversion::completion(p, doc, at, trigger),
        _ => Vec::new(),
    }
}

pub fn code_actions(p: &mut Gleisdreieck, doc: &Document, selection: Range) -> Vec<CodeAction> {
    match doc.language.as_str() {
        STARLARK => starlark::code_actions(p, doc, selection),
        BAZELPROJECT => projectview::code_actions(p, doc, selection),
        BAZELRC => bazelrc::code_actions(p, doc, selection),
        _ => Vec::new(),
    }
}

pub fn resolve_code_action(p: &mut Gleisdreieck, doc: &Document, action: CodeAction) -> Result<CodeAction, Error> {
    match doc.language.as_str() {
        STARLARK => starlark::resolve_code_action(p, doc, action),
        _ => Ok(action),
    }
}

pub fn definition(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Location> {
    match doc.language.as_str() {
        STARLARK => starlark::definition(p, doc, at),
        BAZELPROJECT => projectview::definition(p, doc, at),
        BAZELRC => bazelrc::definition(p, doc, at),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- hover, diagnostics, semantic tokens

pub fn hover(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<Hover> {
    match doc.language.as_str() {
        STARLARK => starlark::hover(p, doc, at),
        BAZELPROJECT => projectview::hover(p, doc, at),
        BAZELRC => bazelrc::hover(p, doc, at),
        _ => None,
    }
}

pub fn diagnostics(p: &mut Gleisdreieck, doc: &Document) -> Vec<Diagnostic> {
    match doc.language.as_str() {
        STARLARK => starlark::diagnostics(p, doc),
        BAZELPROJECT => projectview::diagnostics(p, doc),
        BAZELRC => bazelrc::diagnostics(p, doc),
        BAZELVERSION => bazelversion::diagnostics(p, doc),
        _ => Vec::new(),
    }
}

pub fn semantic_tokens(p: &mut Gleisdreieck, doc: &Document) -> Vec<SemanticToken> {
    match doc.language.as_str() {
        STARLARK => starlark::semantic_tokens(p, doc),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- language features (formatting: `format.rs`)

pub fn signature_help(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<SignatureHelp> {
    match doc.language.as_str() {
        STARLARK => starlark::signature_help(p, doc, at),
        _ => None,
    }
}

pub fn document_highlights(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Highlight> {
    match doc.language.as_str() {
        STARLARK => starlark::document_highlights(p, doc, at),
        _ => Vec::new(),
    }
}

pub fn document_links(p: &mut Gleisdreieck, doc: &Document) -> Vec<DocumentLink> {
    match doc.language.as_str() {
        STARLARK => starlark::document_links(p, doc),
        BAZELPROJECT => projectview::document_links(p, doc),
        BAZELRC => bazelrc::document_links(p, doc),
        _ => Vec::new(),
    }
}

pub fn selection_ranges(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Range> {
    match doc.language.as_str() {
        STARLARK => starlark::selection_ranges(p, doc, at),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- rename, injections, indexer

pub fn prepare_rename(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<PrepareRename> {
    match doc.language.as_str() {
        STARLARK => starlark::prepare_rename(p, doc, at),
        _ => None,
    }
}

pub fn rename(
    p: &mut Gleisdreieck,
    doc: &Document,
    at: Position,
    new_name: &str,
) -> Result<Vec<(String, Vec<TextEdit>)>, Error> {
    match doc.language.as_str() {
        STARLARK => starlark::rename(p, doc, at, new_name),
        other => Err(Error::Invalid(format!("rename is not supported for {other}"))),
    }
}

pub fn injections(p: &mut Gleisdreieck, doc: &Document) -> Vec<Injection> {
    match doc.language.as_str() {
        STARLARK => starlark::injections(p, doc),
        _ => Vec::new(),
    }
}

/// Document indexer (`*.bzl`, `*.bazel`, `*.bzlmod`, `*.star`; §4.7.6). The indexer document has no language id.
pub fn index(p: &mut Gleisdreieck, doc: &indexing::Document) -> Edges {
    starlark::index(p, doc)
}

// ---------------------------------------------------------------- events and commands

/// Cache invalidation (DocCache, WorldCache, BuildIndex, glob results) before 13c's handler runs.
pub fn on_files_changed(p: &mut Gleisdreieck, fc: &FilesChanged) {}

/// `pv-add-dir`, `pv-exclude-dir`, `new-package`.
pub fn run_command(
    p: &mut Gleisdreieck,
    id: &str,
    ctx: &Invocation,
    arg: Option<&str>,
) -> Result<Option<String>, Error> {
    Err(Error::NotFound(format!("command {id} (not implemented yet)")))
}
