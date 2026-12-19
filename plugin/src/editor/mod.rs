//! Editor features: per-language dispatch of the SDK editor traits, `on_files_changed`, editor commands
//! (docs/DESIGN.md §3.1). Owned by 13a-1; the per-language files `projectview.rs`, `bazelrc.rs`, `bazelversion.rs`,
//! `format.rs` belong to 13a-2. Every function returns an empty result for languages it does not serve.

/// `.bazelrc` (13a-2).
pub mod bazelrc;
/// `.bazelversion` (13a-2).
pub mod bazelversion;
/// buildifier formatting (13a-2).
pub mod format;
/// `.bazelproject` (13a-2).
pub mod projectview;
/// Starlark (13a-1).
pub mod starlark;

mod commands;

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

/// Syntax-provider highlights.
pub fn highlights(p: &mut Gleisdreieck, language: &str, text: &str) -> Vec<syntax::Token> {
    match language {
        STARLARK => starlark::highlights(p, text),
        BAZELPROJECT => projectview::highlights(p, text),
        BAZELRC => bazelrc::highlights(p, text),
        BAZELVERSION => bazelversion::highlights(p, text),
        _ => Vec::new(),
    }
}

/// Syntax-provider structure view.
pub fn outline(p: &mut Gleisdreieck, language: &str, text: &str) -> Vec<syntax::Symbol> {
    match language {
        STARLARK => starlark::outline(p, text),
        BAZELPROJECT => projectview::outline(p, text),
        _ => Vec::new(),
    }
}

/// Syntax-provider folds.
pub fn folding(p: &mut Gleisdreieck, language: &str, text: &str) -> Vec<syntax::Fold> {
    match language {
        STARLARK => starlark::folding(p, text),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- providers

/// Completion.
pub fn completion(p: &mut Gleisdreieck, doc: &Document, at: Position, trigger: Option<&str>) -> Vec<CompletionItem> {
    match doc.language.as_str() {
        STARLARK => starlark::completion(p, doc, at, trigger),
        BAZELPROJECT => projectview::completion(p, doc, at, trigger),
        BAZELRC => bazelrc::completion(p, doc, at, trigger),
        BAZELVERSION => bazelversion::completion(p, doc, at, trigger),
        _ => Vec::new(),
    }
}

/// Code actions (quick fixes).
pub fn code_actions(p: &mut Gleisdreieck, doc: &Document, selection: Range) -> Vec<CodeAction> {
    match doc.language.as_str() {
        STARLARK => starlark::code_actions(p, doc, selection),
        BAZELPROJECT => projectview::code_actions(p, doc, selection),
        BAZELRC => bazelrc::code_actions(p, doc, selection),
        _ => Vec::new(),
    }
}

/// Resolution of a code action returned without edits.
pub fn resolve_code_action(p: &mut Gleisdreieck, doc: &Document, action: CodeAction) -> Result<CodeAction, Error> {
    match doc.language.as_str() {
        STARLARK => starlark::resolve_code_action(p, doc, action),
        _ => Ok(action),
    }
}

/// Go to definition.
pub fn definition(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Location> {
    match doc.language.as_str() {
        STARLARK => starlark::definition(p, doc, at),
        BAZELPROJECT => projectview::definition(p, doc, at),
        BAZELRC => bazelrc::definition(p, doc, at),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- hover, diagnostics, semantic tokens

/// Hover.
pub fn hover(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<Hover> {
    match doc.language.as_str() {
        STARLARK => starlark::hover(p, doc, at),
        BAZELPROJECT => projectview::hover(p, doc, at),
        BAZELRC => bazelrc::hover(p, doc, at),
        _ => None,
    }
}

/// Diagnostics of an unsaved document.
pub fn diagnostics(p: &mut Gleisdreieck, doc: &Document) -> Vec<Diagnostic> {
    match doc.language.as_str() {
        STARLARK => starlark::diagnostics(p, doc),
        BAZELPROJECT => projectview::diagnostics(p, doc),
        BAZELRC => bazelrc::diagnostics(p, doc),
        BAZELVERSION => bazelversion::diagnostics(p, doc),
        _ => Vec::new(),
    }
}

/// Semantic tokens.
pub fn semantic_tokens(p: &mut Gleisdreieck, doc: &Document) -> Vec<SemanticToken> {
    match doc.language.as_str() {
        STARLARK => starlark::semantic_tokens(p, doc),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- language features (formatting: `format.rs`)

/// Signature help.
pub fn signature_help(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<SignatureHelp> {
    match doc.language.as_str() {
        STARLARK => starlark::signature_help(p, doc, at),
        _ => None,
    }
}

/// Occurrences of the symbol under the caret.
pub fn document_highlights(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Highlight> {
    match doc.language.as_str() {
        STARLARK => starlark::document_highlights(p, doc, at),
        _ => Vec::new(),
    }
}

/// Ctrl-click links.
pub fn document_links(p: &mut Gleisdreieck, doc: &Document) -> Vec<DocumentLink> {
    match doc.language.as_str() {
        STARLARK => starlark::document_links(p, doc),
        BAZELPROJECT => projectview::document_links(p, doc),
        BAZELRC => bazelrc::document_links(p, doc),
        _ => Vec::new(),
    }
}

/// Extend Selection ranges.
pub fn selection_ranges(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Range> {
    match doc.language.as_str() {
        STARLARK => starlark::selection_ranges(p, doc, at),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- rename, injections, indexer

/// The renameable element under the caret.
pub fn prepare_rename(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<PrepareRename> {
    match doc.language.as_str() {
        STARLARK => starlark::prepare_rename(p, doc, at),
        _ => None,
    }
}

/// Rename edits per file.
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

/// Embedded-language ranges.
pub fn injections(p: &mut Gleisdreieck, doc: &Document) -> Vec<Injection> {
    match doc.language.as_str() {
        STARLARK => starlark::injections(p, doc),
        _ => Vec::new(),
    }
}

/// Document indexer (§4.7.6; the manifest's `[[contributes.documentIndexers]]`: Starlark by extension and, since API
/// 1.24, the extensionless `BUILD` / `WORKSPACE` by name; `.bazelrc` files). The indexer document has no language id,
/// so the file name decides.
pub fn index(p: &mut Gleisdreieck, doc: &indexing::Document) -> Edges {
    let edges = if bazelrc::indexable(&doc.path) { bazelrc::index(&doc.text) } else { starlark::index(p, doc) };
    // Within the host's per-document rules and the project's budget (crate::navindex).
    crate::navindex::admit(p, &doc.path, &doc.text, edges)
}

// ---------------------------------------------------------------- events and commands

/// Cache invalidation before 13c's handler runs (§3.3): parsed files, probes and listings of the changed paths, the
/// BUILD index (created/removed BUILD files, markers, `.bzl` files) and, with a new generation, every probe/listing of
/// the project.
pub fn on_files_changed(p: &mut Gleisdreieck, fc: &FilesChanged) {
    let root = fc.project.as_deref().map(gd_core::paths::normalize);
    let abs = |path: &String| -> String {
        match &root {
            Some(r) if !path.starts_with('/') && !is_windows_abs(path) => gd_core::paths::join(r, path),
            _ => gd_core::paths::normalize(path),
        }
    };
    let created: Vec<String> = fc.created.iter().map(abs).collect();
    let modified: Vec<String> = fc.modified.iter().map(abs).collect();
    let removed: Vec<String> = fc.removed.iter().map(abs).collect();
    for path in created.iter().chain(&modified).chain(&removed) {
        p.world_cache.invalidate(path);
    }
    for path in &removed {
        p.docs.forget(path);
        p.nav_budget.forget(path);
    }
    p.build_index.files_changed(&created, &removed);
    if let Some(r) = &root {
        p.world_cache.sync_generation(r, fc.generation);
    }
}

fn is_windows_abs(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() > 2 && b.get(1) == Some(&b':') && matches!(b.get(2), Some(b'/' | b'\\'))
}

/// `pv-add-dir`, `pv-exclude-dir`, `new-package` (§3.1 routing; the handlers are in [`commands`]).
pub fn run_command(
    p: &mut Gleisdreieck,
    id: &str,
    ctx: &Invocation,
    arg: Option<&str>,
) -> Result<Option<String>, Error> {
    match id {
        "pv-add-dir" => commands::project_view_directory(p, ctx, arg, true),
        "pv-exclude-dir" => commands::project_view_directory(p, ctx, arg, false),
        "new-package" => commands::new_package(p, ctx, arg),
        _ => Err(Error::NotFound(format!("command {id}"))),
    }
}
