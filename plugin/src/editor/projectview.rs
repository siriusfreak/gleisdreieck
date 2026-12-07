//! `.bazelproject` editor features (docs/DESIGN.md §4.9; 13a-2): glue between the SDK and `gd_projectview`.
//!
//! - highlights / outline: `gd_projectview::{highlights, outline}` (UTF-8 offsets, no host calls).
//! - completion: section names and values (`gd_projectview::completions`); targets come from the target index
//!   through the `IndexQuery` seam (fallback: ranked search; daemon mode: the editor's completion cache,
//!   `label.complete`, docs/DESIGN-v3-daemon.md §6.4), directories from the BUILD index's package directories plus
//!   the index's directories (`IndexQuery::complete` in `Directories` mode; hirschgarten offers the project's
//!   directories); after `import`/`try_import` the project's `*.bazelproject` files (hirschgarten
//!   `ImportCompletionProvider`, one `find_files`).
//! - hover, code actions: `gd_projectview::{hover, code_actions}`.
//! - diagnostics: `gd_projectview::diagnostics`, with path existence answered by at most [`common::MAX_PROBES`]
//!   budgeted host probes (an unknown answer never produces a "missing" problem).
//! - definition and document links: import paths and `import_run_configurations` files; target labels and patterns
//!   → their BUILD file (the target's line when the engine's index knows it).
//!
//! Project-view paths are project-root-relative; labels are workspace labels (`bazel info workspace`, else the
//! project root).

pub(crate) mod common;
#[cfg(test)]
#[allow(clippy::string_slice)]
pub(crate) mod tests;

use crate::convert::{self, Text};
use crate::daemon::backend::with_index;
use crate::state::Gleisdreieck;
use common::{HostCtx, file_location, label_location};
use gd_core::{LineIndex, TextRange, paths};
use gd_index::{CompleteMode, CompletionKind as IdxKind, PageReq, SearchFilter};
use gd_projectview::{PvContext, SectionDef, ValueType};
use gd_proto::CallClass;
use openidea_plugin::hover::Hover;
use openidea_plugin::language_features::DocumentLink;
use openidea_plugin::providers::{CodeAction, CompletionItem, CompletionKind, Document};
use openidea_plugin::syntax;
use openidea_plugin::{Diagnostic, Location, Position, Range};
use std::collections::BTreeSet;

/// Most `*.bazelproject` files offered after `import`.
const IMPORT_CANDIDATES: u32 = 500;
/// Most target labels / packages handed to the completion of one call.
const MAX_LABELS: usize = 5_000;
/// Most label items turned into document links.
const MAX_LABEL_LINKS: usize = 1_000;

fn to32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Syntax-provider highlights (§4.9): section keywords, `import`/`try_import`, comments, `-` exclusions, flags as
/// `attribute`, labels/paths as `string`.
pub fn highlights(_p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Token> {
    common::tokens(text, gd_projectview::highlights(text))
}

/// Structure view: one symbol per section (detail = the value of a scalar section).
pub fn outline(_p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Symbol> {
    gd_projectview::parse(text)
        .sections
        .into_iter()
        .map(|s| {
            let scalar = gd_projectview::sections().iter().find(|d| d.name == s.name).is_some_and(|d| !d.list);
            let detail = if scalar { s.items.first().map(|(v, _)| v.clone()) } else { None };
            syntax::Symbol {
                name: s.name,
                detail,
                kind: syntax::SymbolKind::Key,
                range: s.range.as_usize(),
                name_range: s.name_range.as_usize(),
                parent: None,
            }
        })
        .collect()
}

/// The definition of the section the line containing `offset` belongs to (the nearest column-0 `name:` line at or
/// above it; `None` above the first section, on an import line or for unknown sections).
fn section_at(text: &str, offset: usize) -> Option<&'static SectionDef> {
    let mut ls = text.get(..offset).and_then(|s| s.rfind('\n')).map_or(0, |i| i + 1);
    loop {
        let le = text.get(ls..).and_then(|r| r.find('\n')).map_or(text.len(), |i| ls + i);
        let line = text.get(ls..le).unwrap_or("").trim_start_matches('\u{feff}');
        if line.as_bytes().first().is_some_and(|c| !c.is_ascii_whitespace() && *c != b'#') {
            let name_len = line.find(|c: char| c == ':' || c.is_whitespace()).unwrap_or(line.len());
            if line.as_bytes().get(name_len) != Some(&b':') {
                return None;
            }
            let name = line.get(..name_len)?;
            return gd_projectview::sections().iter().find(|d| d.name == name);
        }
        if ls == 0 {
            return None;
        }
        ls = text.get(..ls - 1).and_then(|s| s.rfind('\n')).map_or(0, |i| i + 1);
    }
}

/// Synced, non-external target labels for a typed prefix (`//a` → labels starting with it; other text → labels
/// containing it; the host filters further). Fallback: the ranked search of the in-IDE index; daemon mode: label
/// completion from the editor cache (`//a/b` → its packages as `//a/b/...` patterns, `//a/b:` → its targets).
fn index_labels(p: &Gleisdreieck, ctx: &HostCtx, typed: &str) -> Vec<String> {
    let Some(root) = ctx.root.as_deref() else { return Vec::new() };
    let anchored = typed.starts_with('/') || typed.starts_with('@');
    if crate::daemon::is_daemon(p, root) {
        if typed.starts_with('@') {
            return Vec::new(); // external labels are never offered (as in v2.1)
        }
        let prefix =
            if typed.starts_with("//") { typed.to_string() } else { format!("//{}", typed.trim_start_matches('/')) };
        let items = with_index(p, root, CallClass::Editor, |q| {
            q.complete(&prefix, "", CompleteMode::Labels, MAX_LABELS).ready().map(|c| c.items).unwrap_or_default()
        });
        return items
            .into_iter()
            .map(|c| match c.kind {
                IdxKind::Package | IdxKind::Directory => format!("{}/...", c.text.trim_end_matches('/')),
                _ => c.text,
            })
            .collect();
    }
    let f = SearchFilter { repo: Some(String::new()), ..SearchFilter::default() };
    let limit = u32::try_from(MAX_LABELS).unwrap_or(u32::MAX);
    let hits = with_index(p, root, CallClass::Editor, |q| {
        q.search(typed, &f, &PageReq::first(limit)).ready().map(|pg| pg.items).unwrap_or_default()
    });
    let mut labels: Vec<String> = hits
        .into_iter()
        .map(|h| h.target.label)
        .filter(|l| if anchored { l.starts_with(typed) } else { l.contains(typed) })
        .take(MAX_LABELS)
        .collect();
    // v2.1 listed them in index (label) order.
    labels.sort();
    labels
}

/// Package directories (project-relative) as `//<dir>:__pkg__` labels for directory completion
/// (`gd_projectview::completions` turns their packages and parents into directory candidates): the BUILD index's
/// packages and the target index's directories (`IndexQuery::complete`, `Directories` mode), filtered by the typed
/// `//<prefix>`.
fn package_labels(p: &Gleisdreieck, ctx: &HostCtx, typed: &str) -> Vec<String> {
    let Some(root) = ctx.root.as_deref() else { return Vec::new() };
    let prefix = typed.strip_prefix("//").unwrap_or(typed);
    // Filtered while collecting: a monorepo has tens of thousands of packages and this runs on every keystroke.
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    let mut add = |rel: &str| {
        if !rel.is_empty() && rel.starts_with(prefix) && dirs.len() < MAX_LABELS {
            dirs.insert(rel.to_string());
        }
    };
    if let Some(ri) = p.build_index.get(root) {
        for (dir, _) in ri.packages() {
            if let Some(rel) = paths::strip_root(root, dir) {
                add(rel);
            }
        }
    }
    if let Some(ws) = ctx.ws_root.as_deref() {
        let ws_rel = paths::strip_root(root, ws);
        // Directories are workspace-relative: the project's own prefix inside the workspace leads the query.
        let ws_prefix = match ws_rel {
            Some(_) => prefix.to_string(),
            None => paths::strip_root(ws, root).map_or_else(|| prefix.to_string(), |r| paths::join(r, prefix)),
        };
        let found = with_index(p, root, CallClass::Editor, |q| {
            q.complete(&format!("//{ws_prefix}"), "", CompleteMode::Directories, MAX_LABELS)
                .ready()
                .map(|c| c.items)
                .unwrap_or_default()
        });
        for c in found {
            let pkg = c.text.trim_start_matches("//");
            match ws_rel {
                // The common case (workspace = project root or below it) without allocating per package.
                Some("") => add(pkg),
                _ => {
                    let abs = if pkg.is_empty() { ws.to_string() } else { paths::join(ws, pkg) };
                    if let Some(rel) = paths::strip_root(root, &abs) {
                        add(rel);
                    }
                }
            }
        }
    }
    dirs.into_iter().map(|d| format!("//{d}:__pkg__")).collect()
}

/// After `import ` / `try_import ` at column 0: the project's other `*.bazelproject` files (project-relative).
fn import_completion(ctx: &HostCtx, doc: &Document, t: &Text<'_>, off: usize) -> Option<Vec<CompletionItem>> {
    let text = doc.text.as_str();
    let ls = text.get(..off).and_then(|s| s.rfind('\n')).map_or(0, |i| i + 1);
    let before = text.get(ls..off)?.trim_start_matches('\u{feff}');
    let rest = before.strip_prefix("try_import").or_else(|| before.strip_prefix("import"))?;
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let typed = rest.trim_start();
    let start = off - typed.len();
    let root = ctx.root.as_deref()?;
    let own = paths::strip_root(root, &paths::normalize(&doc.path)).map(str::to_string);
    let replace = TextRange::new(to32(start), to32(off));
    let mut files: Vec<String> = ctx
        .find("**/*.bazelproject", IMPORT_CANDIDATES)
        .iter()
        .filter_map(|abs| paths::strip_root(root, abs).map(str::to_string))
        .filter(|rel| Some(rel) != own.as_ref())
        .collect();
    files.sort();
    files.dedup();
    Some(
        files
            .into_iter()
            .map(|rel| CompletionItem {
                label: rel.clone(),
                detail: None,
                kind: Some(CompletionKind::File),
                insert_text: rel,
                snippet: false,
                replace: Some(t.range(replace)),
                sort_text: None,
                filter_text: None,
                documentation: None,
                additional_edits: Vec::new(),
            })
            .collect(),
    )
}

/// Completion (§4.9): section names at column 0 (with `: `), values by section type, import paths.
pub fn completion(p: &mut Gleisdreieck, doc: &Document, at: Position, _trigger: Option<&str>) -> Vec<CompletionItem> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    let off = t.offset(at) as usize;
    let _m = crate::daemon::conn::meter::enter("pv_editor");
    let ctx = HostCtx::of(p, &doc.path);
    if let Some(items) = import_completion(&ctx, doc, &t, off) {
        return items;
    }
    let dir_mode = section_at(&doc.text, off).is_some_and(|d| d.ty == ValueType::ExcludablePath);
    let p: &Gleisdreieck = p;
    let labels = |typed: &str| if dir_mode { package_labels(p, &ctx, typed) } else { index_labels(p, &ctx, typed) };
    let exists = |path: &str| ctx.exists_or_unknown(path);
    let is_dir = |path: &str| ctx.is_dir(path);
    let pv = PvContext { exists: &exists, is_dir: &is_dir, target_labels: &labels };
    gd_projectview::completions(&doc.text, to32(off), &pv).iter().map(|c| convert::completion_item(&t, c)).collect()
}

/// Quick fixes for the problems intersecting the selection (merge duplicate sections, deprecated `index_*` → `index`,
/// `python_debug_flags` → `debug_flags`, suppressions).
pub fn code_actions(_p: &mut Gleisdreieck, doc: &Document, selection: Range) -> Vec<CodeAction> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    gd_projectview::code_actions(&doc.text, t.text_range(selection))
        .iter()
        .map(|f| convert::code_action(&t, &doc.path, f))
        .collect()
}

/// Whether `off` lies in `r` (both ends included: a caret right after a word still points at it).
fn touches(r: TextRange, off: u32) -> bool {
    r.start <= off && off <= r.end
}

/// Go to definition: an import path or `import_run_configurations` file → the file; a target label or pattern →
/// its BUILD file (the target's line when the engine's index knows it).
pub fn definition(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Location> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    let off = t.offset(at);
    let _m = crate::daemon::conn::meter::enter("pv_editor");
    let ctx = HostCtx::of(p, &doc.path);
    for (r, rel) in gd_projectview::document_links(&doc.text) {
        if touches(r, off) {
            return ctx.abs(&rel).map(|abs| file_location(&abs)).into_iter().collect();
        }
    }
    for s in gd_projectview::parse(&doc.text).sections {
        let Some(def) = gd_projectview::sections().iter().find(|d| d.name == s.name) else { continue };
        if !matches!(def.ty, ValueType::Label | ValueType::ExcludableLabel) {
            continue;
        }
        if let Some((item, _)) = s.items.iter().find(|(_, r)| touches(*r, off)) {
            let root = ctx.root.clone().unwrap_or_default();
            return with_index(p, &root, CallClass::Editor, |q| label_location(p, &ctx, q, item, true))
                .into_iter()
                .collect();
        }
    }
    Vec::new()
}

/// Hover: section docs (`BazelProjectViewBundle.properties`), flag help.
pub fn hover(_p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<Hover> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    gd_projectview::hover(&doc.text, t.offset(at)).map(|h| convert::hover(&t, h))
}

/// Diagnostics (problem ids of §2.4.6, `# suppress:` honoured).
pub fn diagnostics(p: &mut Gleisdreieck, doc: &Document) -> Vec<Diagnostic> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    let ctx = HostCtx::of(p, &doc.path);
    let exists = |path: &str| ctx.exists_or_unknown(path);
    let is_dir = |path: &str| ctx.is_dir(path);
    let labels = |_: &str| Vec::new();
    let pv = PvContext { exists: &exists, is_dir: &is_dir, target_labels: &labels };
    gd_projectview::diagnostics(&doc.text, &pv).iter().map(|d| convert::diagnostic(&t, d)).collect()
}

/// Ctrl-click links: import paths and `import_run_configurations` files; target labels whose BUILD file is known
/// without a host call (engine index, BUILD index).
pub fn document_links(p: &mut Gleisdreieck, doc: &Document) -> Vec<DocumentLink> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    let _m = crate::daemon::conn::meter::enter("pv_editor");
    let ctx = HostCtx::of(p, &doc.path);
    let mut out: Vec<DocumentLink> = gd_projectview::document_links(&doc.text)
        .into_iter()
        .filter_map(|(r, rel)| ctx.abs(&rel).map(|target| DocumentLink { range: t.range(r), target }))
        .collect();
    let root = ctx.root.clone().unwrap_or_default();
    let links = with_index(p, &root, CallClass::Editor, |q| {
        let mut links = Vec::new();
        let mut n = 0usize;
        for s in gd_projectview::parse(&doc.text).sections {
            let Some(def) = gd_projectview::sections().iter().find(|d| d.name == s.name) else { continue };
            if !matches!(def.ty, ValueType::Label | ValueType::ExcludableLabel) {
                continue;
            }
            for (item, r) in &s.items {
                if n >= MAX_LABEL_LINKS {
                    break;
                }
                n += 1;
                if let Some(loc) = label_location(p, &ctx, q, item, false) {
                    // The label without a leading `-` and trailing whitespace.
                    let lead = to32(item.len() - item.trim_start_matches('-').trim_start().len());
                    let range = TextRange::new((r.start + lead).min(r.end), r.end);
                    links.push(DocumentLink { range: t.range(range), target: loc.path });
                }
            }
        }
        links
    });
    out.extend(links);
    out.sort_by_key(|l| (l.range.start.line, l.range.start.character));
    out
}
