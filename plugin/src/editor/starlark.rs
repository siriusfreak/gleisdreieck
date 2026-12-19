//! Starlark functions behind the trait delegations: syntax, providers, hover, diagnostics, semantic tokens, language
//! features, rename, injections, indexer (docs/DESIGN.md §4.7; 13a-1).
//!
//! Every function is O(document) plus cached lookups: the document is parsed and analysed once per version
//! ([`crate::doccache`]); everything about other files comes from an [`SdkWorld`] that spends at most
//! [`Budget::PROVIDER`] host calls (rename and its resolution: [`Budget::LONG`]). Before the warm-up loaded the
//! builtins and the BUILD index, providers answer without them (sema treats the empty builtins set and unknown file
//! answers as "unknown": no diagnostics depend on them).

mod rename;
#[cfg(test)]
#[allow(clippy::string_slice)]
mod tests;

use crate::convert::{self, Text};
use crate::doccache::DocEntry;
use crate::state::Gleisdreieck;
use crate::world::{Budget, Facts, HostFs, NullFs, ProjectFs, SdkWorld, Shared, empty_builtins};
use gd_core::{LineIndex, TextRange, paths};
use gd_starlark_sema::{self as sema, SemKind};
use gd_starlark_syntax::{folding, highlight, outline};
use openidea_plugin::hover::Hover;
use openidea_plugin::indexing::{self, Anchor, Edges};
use openidea_plugin::language_features::{DocumentLink, Highlight, Injection, SignatureHelp};
use openidea_plugin::providers::{CodeAction, CompletionItem, Document, PrepareRename};
use openidea_plugin::semantic_tokens::SemanticToken;
use openidea_plugin::syntax;
use openidea_plugin::{Diagnostic, Error, Location, Position, Range, TextEdit};

/// Language id of injected `genrule` commands (§4.7.9).
pub const SHELL_LANGUAGE: &str = "shellscript";

/// The host file access of a document: its project, or nothing.
pub(crate) fn host_fs(path: &str) -> Box<dyn HostFs> {
    match ProjectFs::of_path(path) {
        Some(fs) => Box::new(fs),
        None => Box::new(NullFs),
    }
}

/// Runs `f` with the parsed document and its world.
fn with_world<R>(
    p: &mut Gleisdreieck,
    doc: &Document,
    budget: Budget,
    f: impl FnOnce(&DocEntry, &SdkWorld<'_>, &dyn HostFs) -> R,
) -> R {
    let entry = p.docs.get(&doc.path, doc.version, &doc.text);
    let fs = host_fs(&doc.path);
    let Gleisdreieck { engine, docs, world_cache, build_index, builtins_version, .. } = p;
    let facts = Facts::of(engine, fs.root());
    let builtins = builtins_version.map_or_else(empty_builtins, gd_builtins::builtins);
    let shared = Shared { docs, build_index, cache: world_cache, builtins };
    let world = SdkWorld::new(&doc.path, entry.text(), facts, shared, fs.as_ref(), budget);
    f(&entry, &world, fs.as_ref())
}

fn text_of(e: &DocEntry) -> Text<'_> {
    Text::new(e.text(), &e.li)
}

// ------------------------------------------------------------------------------------------------- syntax provider

/// Lexical highlights (§4.7.1): sorted, non-overlapping, UTF-8 offsets.
pub fn highlights(_p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Token> {
    highlight::highlights(text).iter().map(convert::token).collect()
}

/// Structure view (§4.7.1): defs, type aliases, top-level assignments, BUILD rule targets (detail = rule kind).
pub fn outline(p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Symbol> {
    let e = p.docs.syntax(text);
    outline::outline(&e.src.1, e.kind, text).iter().enumerate().map(|(i, o)| convert::symbol(i, o)).collect()
}

/// Folding (§4.7.1).
pub fn folding(p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Fold> {
    let e = p.docs.syntax(text);
    folding::folds(&e.src.1, text, &e.li).iter().map(convert::fold).collect()
}

// --------------------------------------------------------------------------------------------------------- providers

/// Completion (§4.7.2).
pub fn completion(p: &mut Gleisdreieck, doc: &Document, at: Position, _trigger: Option<&str>) -> Vec<CompletionItem> {
    with_world(p, doc, Budget::PROVIDER, |e, w, _| {
        let t = text_of(e);
        let offset = t.offset(at);
        sema::completions(e.parse(), &e.analysis, w, offset).iter().map(|c| convert::completion_item(&t, c)).collect()
    })
}

/// Quick fixes for the diagnostics overlapping the selection (§4.7.5); edits are included (no resolution step).
pub fn code_actions(p: &mut Gleisdreieck, doc: &Document, selection: Range) -> Vec<CodeAction> {
    with_world(p, doc, Budget::PROVIDER, |e, w, _| {
        let t = text_of(e);
        let range = t.text_range(selection);
        sema::code_actions(e.parse(), &e.analysis, w, range)
            .iter()
            .map(|f| convert::code_action(&t, &doc.path, f))
            .collect()
    })
}

/// Code actions carry their edits; nothing to resolve.
pub fn resolve_code_action(_p: &mut Gleisdreieck, _doc: &Document, action: CodeAction) -> Result<CodeAction, Error> {
    Ok(action)
}

/// The range of `r` in the file `path`, converted with that file's text when the world knows it.
fn location(w: &SdkWorld<'_>, doc_path: &str, doc_text: &Text<'_>, path: &str, r: Option<TextRange>) -> Location {
    let Some(r) = r else { return Location { path: path.to_string(), range: Range::default() } };
    if paths::normalize(path) == paths::normalize(doc_path) {
        return Location { path: path.to_string(), range: doc_text.range(r) };
    }
    let range = match gd_starlark_sema::World::read_parsed(w, path) {
        Some(src) => {
            let li = LineIndex::new(&src.0);
            Text::new(&src.0, &li).range(r)
        }
        None => Range::default(),
    };
    Location { path: path.to_string(), range }
}

/// Go to definition (§4.7.3).
pub fn definition(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Location> {
    with_world(p, doc, Budget::PROVIDER, |e, w, _| {
        let t = text_of(e);
        let offset = t.offset(at);
        sema::definition(e.parse(), &e.analysis, w, offset)
            .into_iter()
            .map(|d| location(w, &doc.path, &t, &d.path, d.range))
            .collect()
    })
}

// ----------------------------------------------------------------------------------- hover, diagnostics, semantic

/// Hover (§4.7.3).
pub fn hover(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<Hover> {
    with_world(p, doc, Budget::PROVIDER, |e, w, _| {
        let t = text_of(e);
        let offset = t.offset(at);
        sema::hover(e.parse(), &e.analysis, w, offset).map(|h| convert::hover(&t, h))
    })
}

/// Syntax errors and inspections (§4.7.4); codes are the inspection ids.
pub fn diagnostics(p: &mut Gleisdreieck, doc: &Document) -> Vec<Diagnostic> {
    with_world(p, doc, Budget::PROVIDER, |e, w, _| {
        let t = text_of(e);
        sema::diagnostics(e.parse(), &e.analysis, w).iter().map(|d| convert::diagnostic(&t, d)).collect()
    })
}

/// Semantic tokens (§4.7.8): one token per line, SDK enums only.
pub fn semantic_tokens(p: &mut Gleisdreieck, doc: &Document) -> Vec<SemanticToken> {
    let e = p.docs.get(&doc.path, doc.version, &doc.text);
    let builtins = p.builtins_version.map(gd_builtins::builtins).filter(|b| !b.is_empty());
    let t = text_of(&e);
    let mut out = Vec::new();
    for (r, k) in sema::semantic_tokens(e.parse(), &e.analysis, e.kind) {
        let builtin = k == SemKind::BuildCallee && {
            let name = e.text().get(r.as_usize()).unwrap_or("");
            match builtins {
                Some(b) => b.get_any(name).is_some(),
                None => highlight::is_builtin_function(name),
            }
        };
        out.extend(convert::semantic_tokens(&t, r, k, builtin));
    }
    out
}

// --------------------------------------------------------------------------------------------- language features

/// Signature help (§4.7.3): builtins and user `def`s.
pub fn signature_help(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<SignatureHelp> {
    with_world(p, doc, Budget::PROVIDER, |e, w, _| {
        let offset = text_of(e).offset(at);
        sema::signature_help(e.parse(), &e.analysis, w, offset).map(|s| convert::signature_help(&s))
    })
}

/// Occurrences of the symbol under the caret (`write` for binding occurrences, else `read`).
pub fn document_highlights(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Highlight> {
    let e = p.docs.get(&doc.path, doc.version, &doc.text);
    let t = text_of(&e);
    let offset = t.offset(at);
    sema::document_highlights(e.parse(), &e.analysis, offset)
        .into_iter()
        .map(|(r, write)| Highlight { range: t.range(r), kind: if write { "write" } else { "read" }.to_string() })
        .collect()
}

/// Label strings that resolve to files (string contents; Ctrl-click opens the file).
pub fn document_links(p: &mut Gleisdreieck, doc: &Document) -> Vec<DocumentLink> {
    with_world(p, doc, Budget::PROVIDER, |e, w, _| {
        let t = text_of(e);
        sema::document_links(e.parse(), w)
            .into_iter()
            .map(|(r, target)| DocumentLink { range: t.range(r), target })
            .collect()
    })
}

/// Extend Selection: innermost → outermost (with the string-content step).
pub fn selection_ranges(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Range> {
    let e = p.docs.get(&doc.path, doc.version, &doc.text);
    let t = text_of(&e);
    let offset = t.offset(at);
    gd_starlark_syntax::selection_ranges(e.parse(), e.text(), offset).into_iter().map(|r| t.range(r)).collect()
}

// ---------------------------------------------------------------------------------- rename, injections, indexer

/// The renameable element under the caret (§4.7.7): locals, parameters, top-level symbols, load aliases, BUILD target
/// names. `None` elsewhere (lets other providers answer).
pub fn prepare_rename(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<PrepareRename> {
    let e = p.docs.get(&doc.path, doc.version, &doc.text);
    let t = text_of(&e);
    let offset = t.offset(at);
    sema::prepare_rename(e.parse(), &e.analysis, offset)
        .map(|(r, name)| PrepareRename { range: t.range(r), placeholder: Some(name) })
}

/// Rename (§4.7.7): in-file edits; label strings naming a renamed BUILD target in other files and `load()` strings of
/// files loading a renamed top-level `.bzl` symbol only when the host's index does not cover the project
/// ([`host_index_covers`]): otherwise the host renames them from the document indexer's anchors (API 1.24 indexes
/// BUILD/WORKSPACE too) and merges these in-file edits.
pub fn rename(
    p: &mut Gleisdreieck,
    doc: &Document,
    at: Position,
    new_name: &str,
) -> Result<Vec<(String, Vec<TextEdit>)>, Error> {
    let covered = host_fs(&doc.path).root().is_some_and(|r| host_index_covers(p, r));
    with_world(p, doc, Budget::LONG, |e, w, fs| rename::rename(e, w, fs, &doc.path, at, new_name, !covered))
}

/// Whether the host's document index holds every Starlark file of the root: the BUILD index is complete and the
/// project has at most `NavigationIndex` `MAX_FILES` (20 000, OpenIDEA 0.1.61) such files, within the plugin's own
/// budget, and no document got fewer anchors than it has (crate::navindex).
pub fn host_index_covers(p: &Gleisdreieck, root: &str) -> bool {
    p.build_index
        .get(root)
        .and_then(crate::buildindex::RootIndex::starlark_files)
        .is_some_and(|n| n <= HOST_INDEX_FILES.min(crate::navindex::FILE_BUDGET))
        && p.nav_budget.complete(root)
}

/// Files one plugin's index graph covers per project (OpenIDEA `plugins::navigation::MAX_FILES`).
pub const HOST_INDEX_FILES: usize = 20_000;

/// `genrule(cmd = …, cmd_bash = …)` string contents → `shellscript` (§4.7.9).
pub fn injections(p: &mut Gleisdreieck, doc: &Document) -> Vec<Injection> {
    let e = p.docs.get(&doc.path, doc.version, &doc.text);
    let t = text_of(&e);
    sema::injections(e.parse())
        .into_iter()
        .map(|r| Injection { range: t.range(r), language: SHELL_LANGUAGE.to_string() })
        .collect()
}

/// Whether the indexer document is a Starlark file (`*.bzl`, `*.bazel`, `*.bzlmod`, `*.star`, `*.sky`, and the
/// extensionless `BUILD` / `WORKSPACE` the host indexes by name since API 1.24; §4.7.6).
pub fn indexable(path: &str) -> bool {
    let name = paths::file_name(path);
    matches!(name, "BUILD" | "WORKSPACE")
        || [".bzl", ".bazel", ".bzlmod", ".star", ".sky"]
            .iter()
            .any(|ext| name.len() > ext.len() && name.ends_with(ext))
}

/// Document indexer (§4.7.6): O(file), no cross-file reads; keys from the file's own path and the BUILD index only.
/// The BUILD index of the file's project is loaded on first use (≤ 4 globs, once), so keys never depend on whether
/// the warm-up has run yet.
pub fn index(p: &mut Gleisdreieck, doc: &indexing::Document) -> Edges {
    // Too large or too dense to parse within the memory budget (the same rule as the document cache).
    if !indexable(&doc.path) || !crate::doccache::parsable(&doc.text) {
        return Edges::default();
    }
    let path = paths::normalize(&doc.path);
    let fs = host_fs(&path);
    let Some(root) = fs.root().map(str::to_string) else { return Edges::default() };
    let state = p.engine.project(&root);
    let ws = state.and_then(|s| s.workspace_root.clone()).map(|w| paths::normalize(&w)).unwrap_or_else(|| root.clone());
    let packages = state.map(|s| (ws.as_str(), &s.index));
    for _ in 0..crate::buildindex::GLOBS.len() + 1 {
        if p.build_index.warm_step(&root, fs.as_ref(), packages) {
            break;
        }
    }
    let parse = gd_starlark_syntax::parse(&doc.text);
    let kind = gd_starlark_syntax::file_kind(&path);
    let analysis = sema::analyze(&parse, kind);
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    let Gleisdreieck { engine, docs, world_cache, build_index, .. } = p;
    let facts = Facts { workspace_root: Some(&ws), ..Facts::of(engine, Some(&root)) };
    let shared = Shared { docs, build_index, cache: world_cache, builtins: empty_builtins() };
    let w = SdkWorld::new(&path, &doc.text, facts, shared, fs.as_ref(), Budget::NONE);
    let edges = sema::index_edges(&parse, &analysis, &w);
    let anchor = |(key, r): (String, TextRange)| Anchor { key, range: t.range(r) };
    Edges {
        definitions: edges.definitions.into_iter().map(anchor).collect(),
        references: edges.references.into_iter().map(anchor).collect(),
        aliases: Vec::new(),
        markers: Vec::new(),
    }
}
