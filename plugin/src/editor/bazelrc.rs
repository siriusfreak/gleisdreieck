//! `.bazelrc` editor features (docs/DESIGN.md §4.9; 13a-2): glue between the SDK and `gd_bazelrc::rc`.
//!
//! - highlights: `rc::highlights` (commands, `:config`, flags, values, imports, comments).
//! - completion: `rc::completions` (commands at line start, flags for the line's command, `--flag=` values); config
//!   names after `cmd:`, `--config=` and `--config ` come from this file and the files it imports (hirschgarten
//!   `BazelrcConfigDeclarationsProcessor`, which follows imports; here at most [`common::MAX_READS`] imported files
//!   are read per call).
//! - hover, diagnostics, code actions: `rc::{hover, diagnostics, code_actions}`.
//! - definition: an import path → the file (hirschgarten `BazelrcImportReference`); a config name (`build:ci`,
//!   `--config=ci`) → its `cmd:ci` declarations in this file and its imports.
//! - document links: `import` / `try-import` paths, `%workspace%` = the workspace root.
//! - document indexer (API 1.24 `filenames`: `.bazelrc`, `*.bazelrc`): `cmd:<config>` declarations and
//!   `--config=<config>` uses ([`rc::index_edges`]), so that the host answers Find Usages and Rename of a config
//!   across every rc file of the project.

#[cfg(test)]
#[allow(clippy::string_slice)]
mod tests;

use super::projectview::common::{self, HostCtx};
use crate::convert::{self, Text};
use crate::state::Gleisdreieck;
use gd_bazelrc::rc::{self, RcFile};
use gd_core::{LineIndex, TextRange, paths};
use openidea_plugin::hover::Hover;
use openidea_plugin::language_features::DocumentLink;
use openidea_plugin::providers::{CodeAction, CompletionItem, CompletionKind, Document};
use openidea_plugin::syntax;
use openidea_plugin::{Diagnostic, Location, Position, Range};
use std::collections::BTreeSet;

const CONFIG_FLAG: &str = "--config";

fn to32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Whether an indexer document is a `.bazelrc` (`.bazelrc`, `user.bazelrc`, …).
pub fn indexable(path: &str) -> bool {
    let name = paths::file_name(path);
    name == ".bazelrc" || (name.len() > ".bazelrc".len() && name.ends_with(".bazelrc"))
}

/// Document indexer: config declarations and uses (module docs). O(file).
pub fn index(text: &str) -> openidea_plugin::indexing::Edges {
    use openidea_plugin::indexing::{Anchor, Edges};
    if text.len() > crate::doccache::MAX_PARSE_BYTES {
        return Edges::default();
    }
    let rc = rc::parse(text);
    let (defs, refs) = rc::index_edges(&rc, text);
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    let anchor = |(key, r): (String, TextRange)| Anchor { key, range: t.range(r) };
    Edges {
        definitions: defs.into_iter().take(2048).map(anchor).collect(),
        references: refs.into_iter().take(2048).map(anchor).collect(),
        aliases: Vec::new(),
        markers: Vec::new(),
    }
}

/// Syntax-provider highlights (§4.9).
pub fn highlights(_p: &mut Gleisdreieck, text: &str) -> Vec<syntax::Token> {
    common::tokens(text, rc::highlights(text))
}

/// The directory of the document (relative imports resolve against it).
fn file_dir(path: &str) -> String {
    let path = paths::normalize(path);
    paths::parent(&path).unwrap_or("/").to_string()
}

/// The `(path range, absolute path)` of every import of `rc` (a file at `path`).
fn imports_of(ctx: &HostCtx, rc: &RcFile, path: &str) -> Vec<(TextRange, String)> {
    let dir = file_dir(path);
    let ws = ctx.ws_root.clone().unwrap_or_else(|| dir.clone());
    rc::import_targets(rc, &dir, &ws)
}

/// Parsed files imported by the document (breadth first, imports of imports included), read within the call's read
/// budget: `(absolute path, text, parse)`.
fn imported_files(ctx: &HostCtx, rc: &RcFile, path: &str) -> Vec<(String, String, RcFile)> {
    let own = paths::normalize(path);
    let mut seen: BTreeSet<String> = BTreeSet::from([own]);
    let mut queue: Vec<String> = imports_of(ctx, rc, path).into_iter().map(|(_, abs)| abs).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(abs) = queue.get(i).cloned() {
        i += 1;
        if !seen.insert(abs.clone()) {
            continue;
        }
        let Some(text) = ctx.read_small(&abs) else { continue };
        let parsed = rc::parse(&text);
        queue.extend(imports_of(ctx, &parsed, &abs).into_iter().map(|(_, a)| a));
        out.push((abs, text, parsed));
    }
    out
}

/// Config names declared in the document and the files it imports (sorted, distinct).
fn all_configs(ctx: &HostCtx, rc: &RcFile, path: &str) -> Vec<String> {
    let mut names: BTreeSet<String> = rc::declared_configs(rc).into_iter().collect();
    for (_, _, f) in imported_files(ctx, rc, path) {
        names.extend(rc::declared_configs(&f));
    }
    names.into_iter().collect()
}

/// The start of the whitespace-delimited word ending at `off`.
fn word_start(text: &str, off: usize) -> usize {
    let b = text.as_bytes();
    let mut i = off.min(b.len());
    while i > 0 && b.get(i - 1).is_some_and(|c| !c.is_ascii_whitespace()) {
        i -= 1;
    }
    i
}

/// Whether `off` is inside (or at the end of) a comment.
fn in_comment(text: &str, off: u32) -> bool {
    rc::highlights(text).iter().any(|(r, k)| *k == "comment" && r.start < off && off <= r.end)
}

/// The range of the value of `--config=<value>` / `--config <value>` flags (quotes excluded) with the value text.
fn config_values(text: &str, rc: &RcFile) -> Vec<(TextRange, String)> {
    let mut out = Vec::new();
    for f in rc.lines.iter().flat_map(|l| l.flags.iter()) {
        if f.name != CONFIG_FLAG || f.value.is_none() {
            continue;
        }
        let mut s = f.name_range.end as usize;
        let mut e = (f.range.end as usize).min(text.len());
        let b = text.as_bytes();
        while s < e && matches!(b.get(s), Some(b'=' | b' ' | b'\t' | b'\\' | b'\r' | b'\n' | b'"' | b'\'')) {
            s += 1;
        }
        while e > s && matches!(b.get(e - 1), Some(b'"' | b'\'' | b' ' | b'\t' | b'\r' | b'\n')) {
            e -= 1;
        }
        if let Some(v) = text.get(s..e)
            && !v.is_empty()
        {
            out.push((TextRange::new(to32(s), to32(e)), v.to_string()));
        }
    }
    out
}

/// `(range, name)` of every config declaration (`cmd:<name>`) of a file.
fn config_declarations(text: &str) -> Vec<(TextRange, String)> {
    rc::highlights(text)
        .into_iter()
        .filter(|(_, k)| *k == "label")
        .filter_map(|(r, _)| text.get(r.as_usize()).map(|n| (r, n.to_string())))
        .collect()
}

/// Whether the caret is where `rc::completions` offers config names: right after `cmd:` in the first word of a line.
fn at_config_position(text: &str, off: usize) -> bool {
    let ws = word_start(text, off);
    let line_start = text.get(..ws).map_or(0, |s| s.rfind('\n').map_or(0, |i| i + 1));
    let first_word = text.get(line_start..ws).is_some_and(|s| s.trim().is_empty());
    first_word && text.get(ws..off).is_some_and(|w| w.contains(':'))
}

/// The typed value when the word at `ws` is the separate value of `--config <value>` (the previous word on the same
/// line is `--config`, and the word itself is not a flag).
fn spaced_config_value<'a>(text: &str, ws: usize, word: &'a str) -> Option<&'a str> {
    if word.starts_with('-') || word.starts_with('"') || word.starts_with('\'') {
        return None;
    }
    let before = text.get(..ws)?.trim_end_matches([' ', '\t']);
    if before.len() == ws {
        return None;
    }
    let prev = before.get(word_start(before, before.len())..)?;
    (prev == CONFIG_FLAG).then_some(word)
}

/// Completion (§4.9): commands and `import`/`try-import` at line start, configs after `cmd:`, `--config=` and
/// `--config `, flags for the line's command, values of boolean/tri-state/enum flags.
pub fn completion(p: &mut Gleisdreieck, doc: &Document, at: Position, _trigger: Option<&str>) -> Vec<CompletionItem> {
    let text = doc.text.as_str();
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    let off = t.offset(at);
    let offu = off as usize;
    if !text.is_char_boundary(offu.min(text.len())) {
        return Vec::new();
    }
    let ws = word_start(text, offu);
    let word = text.get(ws..offu).unwrap_or("");
    // One parse on the common path (flags, commands): `rc::completions` parses and skips comments itself; the
    // document is parsed again here only for config names (which also read the imported files).
    if let Some(typed) = word.strip_prefix("--config=").or_else(|| spaced_config_value(text, ws, word)) {
        if in_comment(text, off) {
            return Vec::new();
        }
        let ctx = HostCtx::of(p, &doc.path);
        let start = offu - typed.len();
        let replace = t.range(TextRange::new(to32(start), off));
        return all_configs(&ctx, &rc::parse(text), &doc.path)
            .into_iter()
            .map(|name| CompletionItem {
                label: name.clone(),
                detail: Some("config".to_string()),
                kind: Some(CompletionKind::Value),
                insert_text: name,
                snippet: false,
                replace: Some(replace),
                sort_text: None,
                filter_text: None,
                documentation: None,
                additional_edits: Vec::new(),
            })
            .collect();
    }
    // Imported configs only where the crate offers configs (reads are budgeted).
    let imported = if at_config_position(text, offu) {
        all_configs(&HostCtx::of(p, &doc.path), &rc::parse(text), &doc.path)
    } else {
        Vec::new()
    };
    rc::completions(text, off, &imported).iter().map(|c| convert::completion_item(&t, c)).collect()
}

/// Quick fixes: delete a no-op flag, rename an old flag name.
pub fn code_actions(_p: &mut Gleisdreieck, doc: &Document, selection: Range) -> Vec<CodeAction> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    rc::code_actions(&doc.text, t.text_range(selection))
        .iter()
        .map(|f| convert::code_action(&t, &doc.path, f))
        .collect()
}

/// Whether `off` lies in `r` (both ends included).
fn touches(r: TextRange, off: u32) -> bool {
    r.start <= off && off <= r.end
}

/// Go to definition: import path → the imported file; config name → its declarations (this file first, then the
/// imported files read within the call's budget).
pub fn definition(p: &mut Gleisdreieck, doc: &Document, at: Position) -> Vec<Location> {
    let text = doc.text.as_str();
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    let off = t.offset(at);
    let ctx = HostCtx::of(p, &doc.path);
    let rcf = rc::parse(text);
    if let Some((_, abs)) = imports_of(&ctx, &rcf, &doc.path).into_iter().find(|(r, _)| touches(*r, off)) {
        return vec![common::file_location(&abs)];
    }
    let declarations = config_declarations(text);
    let (name, under_caret) = if let Some((r, n)) = declarations.iter().find(|(r, _)| touches(*r, off)) {
        (n.clone(), Some(*r))
    } else if let Some((_, n)) = config_values(text, &rcf).into_iter().find(|(r, _)| touches(*r, off)) {
        (n, None)
    } else {
        return Vec::new();
    };
    let mut out: Vec<Location> = declarations
        .iter()
        .filter(|(r, n)| *n == name && Some(*r) != under_caret)
        .map(|(r, _)| Location { path: doc.path.clone(), range: t.range(*r) })
        .collect();
    for (abs, other, _) in imported_files(&ctx, &rcf, &doc.path) {
        let oli = LineIndex::new(&other);
        let ot = Text::new(&other, &oli);
        out.extend(
            config_declarations(&other)
                .into_iter()
                .filter(|(_, n)| *n == name)
                .map(|(r, _)| Location { path: abs.clone(), range: ot.range(r) }),
        );
    }
    out
}

/// Hover: flag help (type, default, commands, tags), command and import keyword descriptions.
pub fn hover(_p: &mut Gleisdreieck, doc: &Document, at: Position) -> Option<Hover> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    rc::hover(&doc.text, t.offset(at)).map(|h| convert::hover(&t, h))
}

/// Diagnostics: syntax errors and the flag checks (unknown, undocumented, no-op, deprecated, old name, not applicable).
pub fn diagnostics(_p: &mut Gleisdreieck, doc: &Document) -> Vec<Diagnostic> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    rc::diagnostics(&rc::parse(&doc.text)).iter().map(|d| convert::diagnostic(&t, d)).collect()
}

/// `import` / `try-import` paths as links (absolute targets; `%workspace%` = the workspace root).
pub fn document_links(p: &mut Gleisdreieck, doc: &Document) -> Vec<DocumentLink> {
    let li = LineIndex::new(&doc.text);
    let t = Text::new(&doc.text, &li);
    let ctx = HostCtx::of(p, &doc.path);
    imports_of(&ctx, &rc::parse(&doc.text), &doc.path)
        .into_iter()
        .map(|(r, target)| DocumentLink { range: t.range(r), target })
        .collect()
}
